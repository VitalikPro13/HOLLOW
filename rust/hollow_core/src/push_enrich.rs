//! C-ABI entry point for the iOS Notification Service Extension (Tier B).
//!
//! The NSE runs in a separate ~24 MB process when the app is force-killed. Raw C
//! ABI, not flutter_rust_bridge: Swift declares the prototypes in a bridging header
//! and links the same `libhollow_core.a` the Runner already force-loads.

use std::ffi::{c_char, CStr, CString};
use std::ptr;
use std::time::Duration;

use crate::crypto::OlmManager;

/// Free a string returned by [`hollow_push_fetch_and_decrypt`].
///
/// # Safety
/// `ptr` must be a pointer previously returned by [`hollow_push_fetch_and_decrypt`], or
/// NULL. Must not be called twice on the same pointer.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_push_string_free(ptr: *mut c_char) {
    if !ptr.is_null() {
        unsafe { drop(CString::from_raw(ptr)) };
    }
}

/// iOS NSE entry point: connect to OUR relay, fetch the buffered ciphertext for
/// `sender_peer_id`, decrypt it, and return the message text(s) as JSON.
///
/// The APNs push carries NO content (only `{wake, sender}`), so Apple never sees
/// message data; this is the same `node::fetch` pipeline Dart's Tier-2 fetch uses,
/// invoked here because iOS does not wake the Dart isolate when the app is
/// force-killed. Persisting the advanced session is single-writer-safe only
/// because the NSE is then the SOLE process holding it, so the Swift side MUST
/// check the App-Group heartbeat before calling.
///
/// Inputs (NUL-terminated UTF-8): `data_dir` must hold `messages.db` and the identity
/// file, `license_key` may be "", `timeout_secs` should be ~15 of the NSE's ~30 s, and
/// `server_room` is "" for a DM wake or the server_id of a CHANNEL wake, which
/// decrypts via MLS instead of Olm.
///
/// Returns a heap C string holding a JSON array (possibly `[]`), or NULL on hard
/// failure. Entries carry `{"text","message_id","timestamp","has_image"}` plus, for
/// channel wakes, the channel, whether it mentions us and names resolved from the
/// local DB. A channel wake that could not read everything ends with one
/// `{"server_id","unread":true}`. Caller frees it.
///
/// # Safety
/// All string pointers must be valid NUL-terminated C strings for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_push_fetch_and_decrypt(
    data_dir: *const c_char,
    relay_domain: *const c_char,
    sender_peer_id: *const c_char,
    license_key: *const c_char,
    timeout_secs: u32,
    server_room: *const c_char,
) -> *mut c_char {
    crate::crash_dumps::keep_secrets_out();
    crate::open_files::raise_soft_limit();
    // The extension's own process, so the app never gets it.
    crate::storage::messages::use_lean_page_cache();
    let (data_dir, relay_domain, sender, license, server_room) = unsafe {
        let data_dir = match cstr(data_dir) {
            Some(s) if !s.is_empty() => s,
            _ => return ptr::null_mut(),
        };
        let relay_domain = cstr(relay_domain).unwrap_or_default();
        let sender = match cstr(sender_peer_id) {
            Some(s) if !s.is_empty() => s,
            _ => return ptr::null_mut(),
        };
        let license = cstr(license_key).filter(|s| !s.is_empty());
        let server_room = cstr(server_room).filter(|s| !s.is_empty());
        (data_dir, relay_domain, sender, license, server_room)
    };

    match fetch_and_decrypt(
        &data_dir,
        &relay_domain,
        &sender,
        license.as_deref(),
        timeout_secs,
        server_room.as_deref(),
    ) {
        Ok(json) => CString::new(json).map(|c| c.into_raw()).unwrap_or(ptr::null_mut()),
        Err(_) => ptr::null_mut(),
    }
}

/// `hollow_push_server_hidden`: the phone hides the server as age-restricted.
pub const SERVER_HIDDEN: i32 = 1;
/// `hollow_push_server_hidden`: the phone shows the server.
pub const SERVER_SHOWN: i32 = 0;
/// `hollow_push_server_hidden`: what this judgement needs could not be read.
pub const SERVER_UNKNOWN: i32 = -1;

/// iOS NSE: whether this phone hides `server_id` as age-restricted, so a channel wake
/// for it must show nothing that names it or leads to it: [`SERVER_HIDDEN`],
/// [`SERVER_SHOWN`], or [`SERVER_UNKNOWN`] when anything it needs could not be read.
/// Only a definite hidden lets the extension show nothing at all; anything but shown
/// still names nothing.
///
/// # Safety
/// Both pointers must be valid NUL-terminated C strings for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_push_server_hidden(data_dir: *const c_char, server_id: *const c_char) -> i32 {
    crate::crash_dumps::keep_secrets_out();
    crate::open_files::raise_soft_limit();
    crate::storage::messages::use_lean_page_cache();
    let (Some(dir), Some(sid)) = (unsafe { cstr(data_dir) }, unsafe { cstr(server_id) }) else {
        return SERVER_UNKNOWN;
    };
    let verdict = judge_server(&dir, &sid, |store, sid| {
        crate::node::age_gate::server_hidden_verdict(store, crate::node::age_gate::Platform::current(), sid)
    });
    match verdict.flatten() {
        Some(true) => SERVER_HIDDEN,
        Some(false) => SERVER_SHOWN,
        None => SERVER_UNKNOWN,
    }
}

/// iOS NSE: whether a channel wake whose posts were not read must still name
/// nothing, because `server_id` is flagged 18+ or not yet known not to be. 1 = name
/// nothing, 0 = the generic channel banner; anything unreadable names nothing.
///
/// # Safety
/// Both pointers must be valid NUL-terminated C strings for the call.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_push_server_age_restricted(data_dir: *const c_char, server_id: *const c_char) -> i32 {
    crate::crash_dumps::keep_secrets_out();
    crate::open_files::raise_soft_limit();
    let (Some(dir), Some(sid)) = (unsafe { cstr(data_dir) }, unsafe { cstr(server_id) }) else {
        return 1;
    };
    i32::from(judge_server(&dir, &sid, crate::node::age_gate::server_age_restricted_in).unwrap_or(true))
}

/// `judge` on this install's database; `None` when there is nothing to judge with.
fn judge_server<T>(
    data_dir: &str,
    server_id: &str,
    judge: impl Fn(&crate::storage::MessageStore, &str) -> T,
) -> Option<T> {
    if data_dir.is_empty() || server_id.is_empty() {
        return None;
    }
    crate::identity::set_data_dir(data_dir.to_string()).ok()?;
    if !crate::log::holds_identity(std::path::Path::new(data_dir)) {
        return None;
    }
    let id = crate::identity::load_existing_identity().ok()??;
    let master_proto = id.keypair.to_protobuf_encoding().ok()?;
    let passphrase = hex::encode(&master_proto[..32.min(master_proto.len())]);
    let db_path = std::path::Path::new(data_dir).join("messages.db");
    let store = crate::storage::MessageStore::open(db_path.to_str()?, &passphrase).ok()?;
    Some(judge(&store, server_id))
}

/// The longest userInfo the extension hands over: FCM and APNs carry at most 4 KB.
const MAX_FIELDS_JSON: usize = 16 * 1024;

/// `hollow_push_open_wake` status: the wake opened (the result is its JSON).
pub const WAKE_OPENED: i32 = 0;
/// `hollow_push_open_wake` status: the wake is known to hold nothing for this install
/// (not sealed to it, altered or replayed).
pub const WAKE_REFUSED: i32 = 1;
/// `hollow_push_open_wake` status: this install could not judge the wake (its key file
/// or replay record unreadable, as on an iPhone not yet unlocked since it started, or a
/// wake of ours outside the time window).
pub const WAKE_UNREADABLE: i32 = 2;

/// iOS NSE: the wake a push carries, as a JSON object of strings (`type`, `sender`,
/// `server`, `channel`, `mention`), or NULL when the push must name nobody. Once this
/// install registered its wake key set, only a fresh block sealed to it counts, once
/// (AR-26). `status` (may be NULL) receives [`WAKE_OPENED`], [`WAKE_REFUSED`] or
/// [`WAKE_UNREADABLE`]: the extension shows nothing only for a refused wake.
///
/// `fields_json` is a JSON object of the push's userInfo string fields. Free the
/// result with [`hollow_push_string_free`].
///
/// # Safety
/// Both strings must be valid NUL-terminated C strings for the call; `status` must be
/// NULL or point to a writable `int32_t`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn hollow_push_open_wake(
    data_dir: *const c_char,
    fields_json: *const c_char,
    status: *mut i32,
) -> *mut c_char {
    crate::crash_dumps::keep_secrets_out();
    crate::open_files::raise_soft_limit();
    crate::storage::messages::use_lean_page_cache();
    let verdict = match (unsafe { cstr(data_dir) }, unsafe { cstr(fields_json) }) {
        (Some(dir), Some(fields)) => open_wake_json(&dir, &fields),
        _ => Err(WAKE_UNREADABLE),
    };
    let (code, out) = match verdict.and_then(|json| CString::new(json).map_err(|_| WAKE_UNREADABLE)) {
        Ok(json) => (WAKE_OPENED, json.into_raw()),
        Err(code) => (code, ptr::null_mut()),
    };
    if !status.is_null() {
        unsafe { *status = code };
    }
    out
}

/// The opened wake's JSON, else the status that says why there is none.
fn open_wake_json(data_dir: &str, fields_json: &str) -> Result<String, i32> {
    use crate::crypto::push_seal::WakeVerdict;
    if data_dir.is_empty() {
        return Err(WAKE_UNREADABLE);
    }
    // Longer than anything APNs carries: no push of ours.
    if fields_json.len() > MAX_FIELDS_JSON {
        return Err(WAKE_REFUSED);
    }
    let Ok(serde_json::Value::Object(obj)) = serde_json::from_str(fields_json) else {
        return Err(WAKE_UNREADABLE);
    };
    let fields = obj.into_iter().filter_map(|(k, v)| v.as_str().map(|s| (k, s.to_owned()))).collect();
    match crate::crypto::push_seal::judge_wake(
        std::path::Path::new(data_dir),
        &fields,
        crate::crypto::push_seal::Reader::Extension,
    ) {
        WakeVerdict::Opened(wake) => serde_json::to_string(&wake).map_err(|_| WAKE_UNREADABLE),
        WakeVerdict::Refused => Err(WAKE_REFUSED),
        WakeVerdict::Unreadable => Err(WAKE_UNREADABLE),
    }
}

/// Pure-Rust core of the NSE fetch path: like `api::network::start_fetch_node` but with
/// an explicit `data_dir` (the App Group container) and its own single-threaded
/// runtime, since the extension process has no Dart isolate.
fn fetch_and_decrypt(
    data_dir: &str,
    relay_domain: &str,
    sender_peer_id: &str,
    license_key: Option<&str>,
    timeout_secs: u32,
    server_room: Option<&str>,
) -> Result<String, String> {
    use base64::Engine;

    // Route data-dir-dependent paths (identity file, log) at the App Group copy
    // BEFORE the log opens, or it lands in the extension's own container, where no
    // wipe can reach it. A wiped install writes nothing at all.
    if cfg!(target_os = "ios")
        && let Some(base) = dirs::data_dir()
    {
        let _ = std::fs::remove_file(base.join("hollow").join("hollow_debug.log"));
    }
    crate::identity::set_data_dir(data_dir.to_string())?;
    // "[]" means nothing new: every answer that read nothing is an error (NULL).
    if !crate::log::holds_identity(std::path::Path::new(data_dir)) {
        return Err("no identity".to_string());
    }
    crate::log::init();

    // Existing identity only — NEVER generate in the NSE (wrong peer_id + wrong
    // DB passphrase would yield an empty DB / undecryptable session).
    let id = match crate::identity::load_existing_identity()? {
        Some(id) => id,
        None => return Err("no identity".to_string()),
    };
    // DB passphrase is MASTER-derived (a device-derived one opens an empty DB) while
    // WS auth is the DEVICE key, because the relay keyed this device's push token
    // and offline buffer by its device id.
    let master_proto = id
        .keypair
        .to_protobuf_encoding()
        .map_err(|e| format!("encode keypair: {e}"))?;
    let passphrase = hex::encode(&master_proto[..32.min(master_proto.len())]);
    let proto = id
        .device_keypair
        .to_protobuf_encoding()
        .map_err(|e| format!("encode device keypair: {e}"))?;

    let db_path = std::path::Path::new(data_dir)
        .join("messages.db")
        .to_str()
        .ok_or("bad db path")?
        .to_string();

    let mut olm = {
        let store = crate::storage::MessageStore::open(&db_path, &passphrase)?;
        match OlmManager::load(&store)? {
            Some(olm) => olm,
            None => return Err("no Olm account".to_string()),
        }
    };

    let pub_key_b64 = base64::engine::general_purpose::STANDARD
        .encode(id.device_keypair.public_key_protobuf());
    let peer_id = id.device_keypair.peer_id();
    let local_master = id.keypair.peer_id();

    // Warm the resolver from persisted device links so the MASTER-paired DM room
    // + conversation key resolve correctly (single-device → self-map no-op).
    if let Ok(store) = crate::storage::MessageStore::open(&db_path, &passphrase) {
        crate::node::resolver::warm_from_store(&store);
        crate::node::resolver::take_revoked_from(&store);
    }
    crate::node::resolver::seed_self(&local_master, std::slice::from_ref(&peer_id));
    crate::node::dm_room::register(&id.keypair);

    // Empty: `run_fetch` dials the relay this install uses.
    let relay = relay_domain;

    // Channel wake: failure degrades to a content-free line, synced on next open.
    let mut mls: Option<crate::crypto::MlsManager> = match server_room {
        Some(room) => {
            let store = crate::storage::MessageStore::open(&db_path, &passphrase)?;
            crate::node::fetch::channel_wake_mls(&store, room, &local_master).unwrap_or_else(|_| {
                crate::hollow_log!("[HOLLOW-FETCH] MLS restore failed, content-free fallback");
                None
            })
        }
        None => None,
    };

    // Own runtime — the NSE process has no global app runtime. current_thread keeps
    // the memory footprint minimal (the 24 MB NSE cap is the binding constraint).
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| format!("tokio build: {e}"))?;

    let crypto_store = rt.block_on(async {
        crate::crypto::CryptoStore::open(db_path.clone(), passphrase.clone())
    })?;

    let results = rt.block_on(crate::node::fetch::run_fetch(
        relay,
        &peer_id,
        &local_master,
        &proto,
        &pub_key_b64,
        license_key,
        sender_peer_id,
        server_room,
        Duration::from_secs(timeout_secs as u64),
        &mut olm,
        &mut mls,
        &crypto_store,
        &db_path,
        &passphrase,
    ))?;

    // Persist final account state (consumed one-time keys), whatever the answer.
    if let Ok(account_json) = olm.account_pickle_json() {
        crypto_store.save_account(account_json);
    }
    let results = crate::node::fetch::banner_answer(results)?;

    // Channel wakes render "Server • #channel" and "Name: text", so resolve those
    // names on-device rather than paying extra round-trips.
    let mut server_names: std::collections::HashMap<String, ServerNames> = std::collections::HashMap::new();
    let mut sender_names: std::collections::HashMap<String, String> = std::collections::HashMap::new();
    if server_room.is_some() && !results.is_empty() {
        if let Ok(store) = crate::storage::MessageStore::open(&db_path, &passphrase) {
            for dm in &results {
                if let Some(sid) = &dm.server_id {
                    if !server_names.contains_key(sid) {
                        if let Ok(Some(json)) = store.load_server_state(sid) {
                            if let Ok(state) =
                                serde_json::from_str::<crate::crdt::server_state::ServerState>(&json)
                            {
                                let channels = state
                                    .channels
                                    .iter()
                                    .map(|(id, c)| (id.clone(), c.name.clone()))
                                    .collect();
                                server_names.insert(sid.clone(), (state.name.read().clone(), channels));
                            }
                        }
                    }
                }
                if !sender_names.contains_key(&dm.from_peer) {
                    if let Ok(Some(p)) = store.load_profile_light(&dm.from_peer) {
                        sender_names.insert(dm.from_peer.clone(), p.display_name);
                    }
                }
            }
        }
    }

    let items = results.iter().map(|dm| banner_item(dm, &server_names, &sender_names)).collect();
    Ok(serde_json::Value::Array(items).to_string())
}

/// A server's name and its channels' names.
type ServerNames = (String, std::collections::HashMap<String, String>);

/// One fetched message as the extension reads it. Built by hand so no Serialize derive
/// crosses the C boundary; serde_json escapes.
fn banner_item(
    dm: &crate::node::fetch::FetchedDm,
    server_names: &std::collections::HashMap<String, ServerNames>,
    sender_names: &std::collections::HashMap<String, String>,
) -> serde_json::Value {
    if dm.unread {
        return serde_json::json!({ "server_id": dm.server_id, "unread": true });
    }
    let mut obj = serde_json::json!({
        // Emote tokens are unreadable hashes in a plain-text banner.
        "text": crate::node::emotes::emote_tokens_to_shortcodes(&dm.text),
        "message_id": dm.message_id,
        "timestamp": dm.timestamp,
        "has_image": dm.image_path.is_some(),
    });
    if let (Some(sid), Some(cid)) = (&dm.server_id, &dm.channel_id) {
        obj["server_id"] = sid.as_str().into();
        obj["channel_id"] = cid.as_str().into();
        obj["mentions_me"] = dm.mentions_me.into();
        if let Some((sname, channels)) = server_names.get(sid) {
            obj["server_name"] = sname.as_str().into();
            if let Some(cname) = channels.get(cid) {
                obj["channel_name"] = cname.as_str().into();
            }
        }
        if let Some(name) = sender_names.get(&dm.from_peer) {
            obj["sender_name"] = name.as_str().into();
        }
    }
    obj
}

/// Convert a C string pointer to an owned Rust String. None if null or not UTF-8.
unsafe fn cstr(p: *const c_char) -> Option<String> {
    if p.is_null() {
        return None;
    }
    unsafe { CStr::from_ptr(p) }.to_str().ok().map(|s| s.to_string())
}

/// The extension's wake reader (fuzzing and its replay tests).
#[cfg(any(fuzzing, test))]
pub(crate) fn fuzz_open_wake(data_dir: &str, fields_json: &str) -> Option<String> {
    open_wake_json(data_dir, fields_json).ok()
}

#[cfg(test)]
mod tests {
    use std::ffi::{CStr, CString};

    /// x2-push: the extension's entry makes every connection of its process lean (SQLite's
    /// 8 MB page cache stayed in its memory), and Android's fetch node, which can share the
    /// app's process, never does. In a child process, so no other test's opens change.
    #[test]
    fn x2push_only_the_extension_entry_makes_its_process_connections_lean() {
        const NAME: &str = "push_enrich::tests::x2push_only_the_extension_entry_makes_its_process_connections_lean";
        let cache = || {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("lean.db").to_string_lossy().into_owned();
            let store = crate::storage::MessageStore::open(&path, &"ab".repeat(32)).unwrap();
            store.query_i64_for_test("PRAGMA cache_size")
        };
        if std::env::var("HOLLOW_X2_LEAN_CHILD").is_ok() {
            assert_eq!(cache(), -8000, "the cache was lean before the entry ran");
            let out = unsafe { super::hollow_push_fetch_and_decrypt(std::ptr::null(), std::ptr::null(), std::ptr::null(), std::ptr::null(), 1, std::ptr::null()) };
            assert!(out.is_null());
            assert_eq!(cache(), -crate::storage::messages::LEAN_PAGE_CACHE_KIB, "the extension's entry left the page cache at 8 MB");
            return;
        }
        let out = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", NAME, "--nocapture", "--test-threads=1"])
            .env("HOLLOW_X2_LEAN_CHILD", "1")
            .output()
            .unwrap();
        let stdout = String::from_utf8_lossy(&out.stdout);
        assert!(out.status.success() && stdout.contains("1 passed"), "child: {stdout}\n{}", String::from_utf8_lossy(&out.stderr));
        assert_eq!(cache(), -8000, "this process's opens went lean");

        let code = include_str!("api/network.rs").replace("\r\n", "\n");
        let body = &code[code.find("pub fn start_fetch_node(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        assert!(!body.contains("use_lean_page_cache"), "Android's fetch node shrank the app process's page cache");
        let fetch = include_str!("node/fetch.rs").replace("\r\n", "\n");
        let product = &fetch[..fetch.find("\n#[cfg(test)]\nmod ").unwrap()];
        assert!(!product.contains("use_lean_page_cache"), "the shared fetch code shrank the app process's page cache");
    }

    /// The extension saves the Olm account a fetch moved on before an answer that read
    /// nothing returns early (consumed one-time keys must never be minted again).
    #[test]
    fn a17r3_the_extension_saves_the_account_before_any_early_answer() {
        let code = include_str!("push_enrich.rs").replace("\r\n", "\n");
        let body = &code[code.find("fn fetch_and_decrypt(").unwrap()..];
        let save = body.find("crypto_store.save_account(").expect("the account is saved");
        let answer = body.find("banner_answer(results)?").expect("the answer is judged");
        assert!(save < answer, "an unread answer returns before the account is saved");
    }

    /// The banner leads with a mention wherever it is and names the other channels
    /// (`ChannelBanner`), from what each entry says of itself.
    #[test]
    fn w2push_a_channel_entry_says_where_it_is_and_whether_it_mentions_us() {
        let post = |channel: Option<&str>, mentions_me: bool| crate::node::fetch::FetchedDm {
            from_peer: "ann".into(),
            text: "hi".into(),
            timestamp: 7,
            message_id: "m".into(),
            image_path: None,
            server_id: channel.map(|_| "s1".into()),
            channel_id: channel.map(Into::into),
            mentions_me,
            held: false,
            unread: false,
        };
        let servers = [("s1".to_string(), ("Crew".to_string(), [("c1".to_string(), "general".to_string())].into()))].into();
        let senders = [("ann".to_string(), "Ann".to_string())].into();
        let item = |p| super::banner_item(&p, &servers, &senders);
        assert_eq!(
            item(post(Some("c1"), true)),
            serde_json::json!({
                "text": "hi", "message_id": "m", "timestamp": 7, "has_image": false, "server_id": "s1",
                "channel_id": "c1", "mentions_me": true, "server_name": "Crew", "channel_name": "general",
                "sender_name": "Ann",
            }),
        );
        assert_eq!(item(post(Some("c1"), false))["mentions_me"], false);
        assert_eq!(item(post(Some("c9"), true)).get("channel_name"), None, "a channel with no name here names none");
        assert_eq!(item(post(None, true)).get("mentions_me"), None, "a DM says nothing of channels");
        // What the fetch could not read, or may not name: where it is stays unsaid.
        let mut unread = post(Some("c1"), true);
        unread.unread = true;
        assert_eq!(item(unread), serde_json::json!({"server_id": "s1", "unread": true}));
    }

    /// The extension's entry point opens the sidecar's sealed wake and refuses a plain
    /// one once the install holds its key set, and says which: it shows nothing only
    /// for a refused wake, the generic alert for one it could not judge.
    #[test]
    fn nse_open_wake_opens_sealed_and_refuses_plain() {
        use super::{WAKE_OPENED, WAKE_REFUSED, WAKE_UNREADABLE};
        let open_in = |dir: &std::path::Path, fields: &str| {
            let root = CString::new(dir.to_str().unwrap()).unwrap();
            let fields = CString::new(fields).unwrap();
            let mut status = -7;
            let out = unsafe { super::hollow_push_open_wake(root.as_ptr(), fields.as_ptr(), &mut status) };
            if out.is_null() {
                return (status, None);
            }
            let json = unsafe { CStr::from_ptr(out) }.to_str().unwrap().to_owned();
            unsafe { super::hollow_push_string_free(out) };
            (status, Some(serde_json::from_str::<serde_json::Value>(&json).unwrap()))
        };
        let dir = crate::crypto::push_seal::fixture_root_for_test();
        let open = |fields: &str| open_in(dir.path(), fields);
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
        let wake = serde_json::json!({"type": "channel_wake", "sender": "d1", "server": "s1", "channel": "c1", "mention": "1"});
        let mut inner = wake.clone();
        inner["ts"] = now.into();
        let mut user_info = serde_json::json!({"sealed": crate::crypto::push_seal::seal_to_fixture_for_test(&inner.to_string())});
        // What FCM adds beside the data block on iOS.
        user_info["gcm.message_id"] = "1700000000000000".into();
        user_info["aps"] = serde_json::json!({"alert": {"title": "Hollow"}, "mutable-content": 1});
        assert_eq!(open(&user_info.to_string()), (WAKE_OPENED, Some(wake)));
        assert_eq!(open(&user_info.to_string()), (WAKE_REFUSED, None), "the extension acts on a blob once");
        assert_eq!(open(r#"{"type":"wake","sender":"12D3KooWAbc"}"#), (WAKE_REFUSED, None));
        assert_eq!(open(&format!(r#"{{"sealed":"{}"}}"#, "A".repeat(super::MAX_FIELDS_JSON))), (WAKE_REFUSED, None));
        assert_eq!(open("not json"), (WAKE_UNREADABLE, None), "the extension's own handover broke");

        // A key file it cannot read (an iPhone not unlocked since it started): no proof.
        let locked = crate::test_tmp::tempdir().unwrap();
        std::fs::create_dir(locked.path().join(crate::crypto::push_seal::KEY_FILE)).unwrap();
        let mut fresh = inner.clone();
        fresh["sender"] = "d2".into();
        let blob = serde_json::json!({"sealed": crate::crypto::push_seal::seal_to_fixture_for_test(&fresh.to_string())});
        assert_eq!(open_in(locked.path(), &blob.to_string()), (WAKE_UNREADABLE, None));
        let empty = CString::new("").unwrap();
        let mut status = -7;
        assert!(unsafe { super::hollow_push_open_wake(empty.as_ptr(), empty.as_ptr(), &mut status) }.is_null());
        assert_eq!(status, WAKE_UNREADABLE, "no data folder to judge with");
        assert!(unsafe { super::hollow_push_open_wake(std::ptr::null(), std::ptr::null(), std::ptr::null_mut()) }.is_null());
    }

    /// The extension asks Rust before it names a server: a closed iPhone hides an 18+
    /// server's wake and shows a clean one's. Sets the process data folder, so it runs
    /// only in a process of its own (nextest).
    #[test]
    fn agegate_the_nse_hides_only_an_age_restricted_servers_wake() {
        if std::env::var_os("NEXTEST").is_none() {
            return;
        }
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        let dir = crate::test_tmp::tempdir().unwrap();
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[41u8; 32]);
        let proto = kp.to_protobuf_encoding().unwrap();
        std::fs::write(dir.path().join("identity.key"), &proto).unwrap();
        let pass = hex::encode(&proto[..32]);
        let db = dir.path().join("messages.db");
        let store = crate::storage::MessageStore::open(db.to_str().unwrap(), &pass).unwrap();
        crate::node::age_gate::init_settled(&store, ["clean"].into_iter());
        for (sid, nsfw) in [("adult", "true"), ("clean", "false")] {
            let mut state = crate::crdt::server_state::ServerState::new(sid.into(), sid.into(), kp.peer_id());
            state.settings.insert("is_nsfw".into(), AdminLwwReg::new(nsfw.into(), HlcTimestamp::zero(""), 0));
            store.save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
        }
        drop(store);
        let root = CString::new(dir.path().to_str().unwrap()).unwrap();
        let hidden = |sid: &str| unsafe { super::hollow_push_server_hidden(root.as_ptr(), CString::new(sid).unwrap().as_ptr()) };
        crate::node::age_gate::set_test_platform(Some(crate::node::age_gate::Platform::Ios));
        let (adult, clean) = (hidden("adult"), hidden("clean"));
        crate::node::age_gate::set_test_platform(None);
        assert_eq!((adult, clean), (super::SERVER_HIDDEN, super::SERVER_SHOWN), "the NSE named an 18+ server or hid a clean one");
        crate::node::age_gate::set_test_platform(Some(crate::node::age_gate::Platform::Ios));
        let not_held = hidden("not-held");
        crate::node::age_gate::set_test_platform(None);
        assert_eq!(not_held, super::SERVER_HIDDEN, "a server this install does not hold");
        let restricted = |sid: &str| unsafe {
            super::hollow_push_server_age_restricted(root.as_ptr(), CString::new(sid).unwrap().as_ptr())
        };
        assert_eq!(
            (restricted("adult"), restricted("clean"), restricted("unknown")),
            (1, 0, 1),
            "an unread 18+ wake named its server, or a clean one lost its banner",
        );

        // What it cannot read is no proof the server is hidden: the extension keeps a
        // neutral banner then, never nothing (and still names nothing).
        let store = crate::storage::MessageStore::open(db.to_str().unwrap(), &pass).unwrap();
        store.save_server_state("broken", "not a server").unwrap();
        drop(store);
        crate::node::age_gate::set_test_platform(Some(crate::node::age_gate::Platform::Ios));
        let broken = hidden("broken");
        let no_server = hidden("");
        crate::node::age_gate::set_test_platform(None);
        assert_eq!((broken, no_server), (super::SERVER_UNKNOWN, super::SERVER_UNKNOWN));
        assert_eq!(restricted("broken"), 1, "an unreadable state still names nothing");
        let bare = crate::test_tmp::tempdir().unwrap();
        let bare_root = CString::new(bare.path().to_str().unwrap()).unwrap();
        let sid = CString::new("adult").unwrap();
        assert_eq!(unsafe { super::hollow_push_server_hidden(bare_root.as_ptr(), sid.as_ptr()) }, super::SERVER_UNKNOWN, "no identity");
        assert_eq!(unsafe { super::hollow_push_server_hidden(std::ptr::null(), sid.as_ptr()) }, super::SERVER_UNKNOWN);
    }

    /// The extension's fetch as a process of its own, for a simulator, where a pushed
    /// notification never starts the extension (`xcrun simctl push` skips it): spawned
    /// inside the simulator against the app's data dir, it leaves what it read next to the
    /// data. `HOLLOW_NSE_SERVER_NAME` makes it a channel wake for the server of that name.
    #[test]
    #[ignore]
    fn extension_fetch_stand_in() {
        let (Ok(dir), Ok(sender)) = (std::env::var("HOLLOW_NSE_DATA_DIR"), std::env::var("HOLLOW_NSE_SENDER")) else {
            return;
        };
        let server = std::env::var("HOLLOW_NSE_SERVER_NAME").ok().map(|name| {
            crate::identity::set_data_dir(dir.clone()).expect("the data dir");
            let id = crate::identity::load_existing_identity().expect("the identity").expect("an identity");
            let proto = id.keypair.to_protobuf_encoding().expect("the master key");
            let pass = hex::encode(&proto[..32]);
            let db = std::path::Path::new(&dir).join("messages.db");
            let store = crate::storage::MessageStore::open(db.to_str().unwrap(), &pass).expect("the store");
            let servers = store.load_all_servers().expect("the servers");
            servers
                .into_iter()
                .find(|(_, json)| {
                    serde_json::from_str::<crate::crdt::server_state::ServerState>(json).is_ok_and(|s| s.name.read() == &name)
                })
                .map(|(sid, _)| sid)
                .expect("no server of that name")
        });
        // "" dials the relay this install uses, as the extension does.
        let summary = match super::fetch_and_decrypt(&dir, "", &sender, None, 18, server.as_deref()) {
            Ok(json) => format!("ok {json}"),
            Err(e) => format!("failed: {e}"),
        };
        std::fs::write(std::path::Path::new(&dir).join("extension_stand_in.txt"), summary).expect("write the summary");
    }
}
