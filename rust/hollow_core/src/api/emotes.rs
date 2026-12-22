//! Custom emotes — import/processing, personal set, server sets, and the
//! FrankerFaceZ browse tab.
//!
//! PRIVACY MODEL: FFZ is a catalog touched ONLY at authoring time and ONLY through
//! our website's write-through cache, which holds the single upstream identity, so
//! users never contact FFZ. A picked emote is re-processed into a content-addressed
//! Hollow WebP blob and replicates purely P2P, so viewers never make an HTTP request
//! for any emote, and `ffz_import_emote` refuses any URL that is not on our own CDN.

use flutter_rust_bridge::frb;
use sha2::{Digest, Sha256};

use super::network::{get_http_runtime, get_node, get_runtime};
use super::storage::get_store;
use crate::node;
use crate::node::upload_gate::{self, UploadKind};

/// Base URL of the Hollow website's cached FFZ endpoint.
const FFZ_ENDPOINT: &str = "https://hollow.anonlisten.com/ffz/search.php";
/// FFZ emote images must come from here and nowhere else.
pub(crate) const FFZ_IMAGE_BASE: &str = "https://hollow.anonlisten.com/ffz/emotes/";
/// Endpoint response-schema version (keep in sync with SEARCH_VER in ffz/search.php).
const FFZ_SCHEMA_VER: &str = "2";

/// A processed, locally cached emote blob (content-addressed).
pub struct ProcessedEmote {
    pub hash: String,
    pub animated: bool,
}

/// One entry of the user's personal (global) emote set.
pub struct PersonalEmote {
    pub name: String,
    pub hash: String,
    pub animated: bool,
    /// "upload" | "ffz:<id>" — provenance only, never fetched at display time.
    pub source: String,
}

/// One custom emote of a server's emote set (CRDT-replicated metadata).
pub struct ServerEmote {
    pub name: String,
    pub hash: String,
    pub animated: bool,
}

/// One FFZ search/browse row (authoring-time only). `image_url` points at
/// OUR CDN cache, never at FFZ.
pub struct FfzEmote {
    pub id: i64,
    pub name: String,
    pub owner: String,
    pub animated: bool,
    pub image_url: String,
    pub usage_count: i64,
}

fn normalize_name(name: &str) -> String {
    name.trim().to_lowercase()
}

/// Wire token for an emote, as inserted into message text / reactions.
#[frb(sync)]
pub fn emote_token(name: String, hash: String) -> String {
    format!("[e:{}:{}]", normalize_name(&name), hash)
}

// ── Local processing + blob cache ─────────────────────────────────────

/// Process image bytes (PNG/JPG/WebP/GIF) into an emote blob and cache it locally.
/// Caller then registers it via [add_personal_emote] or [add_server_emote].
///
/// The bytes pass the upload gates first (size, header, the pure-Rust decode), so the
/// transcoder's own decoders never parse a file nobody checked.
#[frb]
pub fn process_and_store_emote(raw_bytes: Vec<u8>) -> Result<ProcessedEmote, String> {
    store_emote_source(&raw_bytes)
}

/// [process_and_store_emote] for a picked file, refused by its size before it is read.
#[frb]
pub fn process_and_store_emote_file(path: String) -> Result<ProcessedEmote, String> {
    let raw = upload_gate::read_source(&path, UploadKind::Emote)?;
    store_emote_source(&raw)
}

fn store_emote_source(raw: &[u8]) -> Result<ProcessedEmote, String> {
    upload_gate::judge_source(raw, UploadKind::Emote)?;
    let (bytes, animated) = crate::node::image_convert::process_emote_image(raw)
        .map_err(|e| upload_gate::transcode_failed(UploadKind::Emote, &e))?;
    let hash = hex::encode(Sha256::digest(&bytes));
    let store = get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    ms.save_emote_blob(&hash, &bytes, animated)?;
    Ok(ProcessedEmote { hash, animated })
}

/// Cached rail bytes for a hash: None = not cached yet (trigger [request_emotes] and
/// re-read on `EmoteAssetsReceived`); empty = refused by the image check, so show the
/// fallback and never pull it.
#[frb]
pub fn get_emote_bytes(hash: String) -> Result<Option<Vec<u8>>, String> {
    crate::node::image_gate::rail_blob_shown(&hash)
}

/// Pull emote bytes we don't have from the network: `server_id` asks one
/// online member of that server's room, `peer_hint` asks a DM sender's
/// devices. Fire-and-forget; results arrive as `EmoteAssetsReceived`.
#[frb]
pub fn request_emotes(
    hashes: Vec<String>,
    server_id: Option<String>,
    peer_hint: Option<String>,
) -> Result<(), String> {
    request_asset_kind(hashes, node::assets::AssetKind::Emote, server_id, peer_hint)
}

/// Pull asset bytes of any kind (`emote | banner | sticker | gif`). The kind
/// sizes the per-blob cap enforced on receipt — it is recorded locally at
/// request time and never trusted from the wire. Fire-and-forget; results
/// arrive as `EmoteAssetsReceived`.
#[frb]
pub fn request_assets(
    hashes: Vec<String>,
    kind: String,
    server_id: Option<String>,
    peer_hint: Option<String>,
) -> Result<(), String> {
    let kind = node::assets::AssetKind::from_db_kind(&kind)
        .ok_or_else(|| format!("Unknown asset kind: {kind}"))?;
    request_asset_kind(hashes, kind, server_id, peer_hint)
}

fn request_asset_kind(
    hashes: Vec<String>,
    kind: node::assets::AssetKind,
    server_id: Option<String>,
    peer_hint: Option<String>,
) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::RequestEmotes { hashes, kind, server_id, peer_hint }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

// ── Personal (global) emote set ───────────────────────────────────────

/// Best-effort fan of personal emote rows to our own other devices. A node that
/// is not running simply misses this delta; the full set goes out again the next
/// time a sibling is verified.
fn sync_personal_emotes_to_siblings(entries: Vec<node::PersonalEmoteEntry>) {
    let node = get_node();
    let Ok(guard) = node.lock() else { return };
    let Some(cmd_tx) = guard.as_ref().map(|n| n.cmd_tx.clone()) else { return };
    drop(guard);
    let rt = get_runtime();
    let _ = rt.block_on(cmd_tx.send(node::NodeCommand::SyncPersonalEmotes { emotes: entries }));
}

#[frb]
pub fn add_personal_emote(
    name: String,
    hash: String,
    animated: bool,
    source: String,
) -> Result<(), String> {
    let name = normalize_name(&name);
    if !crate::crdt::valid_emote_name(&name) {
        return Err("Emote names are 2-24 characters: a-z, 0-9, _".into());
    }
    if !crate::crdt::valid_emote_hash(&hash) {
        return Err("Invalid emote hash".into());
    }
    let added_at = {
        let store = get_store();
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        ms.add_personal_emote(&name, &hash, animated, &source)?
    };
    sync_personal_emotes_to_siblings(vec![node::PersonalEmoteEntry {
        name,
        hash,
        animated,
        source,
        added_at,
    }]);
    Ok(())
}

#[frb]
pub fn remove_personal_emote(name: String) -> Result<(), String> {
    let name = normalize_name(&name);
    let removed_at = {
        let store = get_store();
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        ms.remove_personal_emote(&name)?
    };
    if let Some(added_at) = removed_at {
        sync_personal_emotes_to_siblings(vec![node::PersonalEmoteEntry {
            name,
            hash: String::new(),
            animated: false,
            source: String::new(),
            added_at,
        }]);
    }
    Ok(())
}

#[frb]
pub fn list_personal_emotes() -> Result<Vec<PersonalEmote>, String> {
    let store = get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    Ok(ms
        .list_personal_emotes()?
        .into_iter()
        .map(|(name, hash, animated, source)| PersonalEmote { name, hash, animated, source })
        .collect())
}

// ── Server emote sets (CRDT) ──────────────────────────────────────────

/// The custom emote set of a server (replicated metadata; bytes pulled
/// separately by hash).
#[frb]
pub fn get_server_emotes(server_id: String) -> Result<Vec<ServerEmote>, String> {
    let store = get_store();
    let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let ms = guard.as_ref().ok_or("Message store is not open")?;
    let state_json = ms
        .load_server_state(&server_id)?
        .ok_or("Server not found")?;
    let state = serde_json::from_str::<crate::crdt::server_state::ServerState>(&state_json)
        .map_err(|e| format!("Failed to parse server state: {e}"))?;
    Ok(state
        .emotes_list()
        .into_iter()
        .map(|e| ServerEmote {
            name: e.name.clone(),
            hash: e.hash.clone(),
            animated: e.animated,
        })
        .collect())
}

/// Add/replace a custom server emote (MANAGE_EMOTES, Admin+ by default).
/// The blob must already be cached locally (via [process_and_store_emote]
/// or [ffz_import_emote]) so this node can serve members' pull requests.
#[frb]
pub fn add_server_emote(
    server_id: String,
    name: String,
    hash: String,
    animated: bool,
) -> Result<(), String> {
    let name = normalize_name(&name);
    if !crate::crdt::valid_emote_name(&name) {
        return Err("Emote names are 2-24 characters: a-z, 0-9, _".into());
    }
    if !crate::crdt::valid_emote_hash(&hash) {
        return Err("Invalid emote hash".into());
    }
    {
        let store = get_store();
        let guard = store.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
        let ms = guard.as_ref().ok_or("Message store is not open")?;
        if !ms.has_emote_blob(&hash)? {
            return Err("Emote image is not cached locally".into());
        }
    }
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::AddServerEmote { server_id, name, hash, animated }))
        .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

#[frb]
pub fn remove_server_emote(server_id: String, name: String) -> Result<(), String> {
    let node = get_node();
    let guard = node.lock().map_err(|e| format!("Lock poisoned: {e}"))?;
    let cmd_tx = guard.as_ref().ok_or("Node is not running")?.cmd_tx.clone();
    drop(guard);
    let rt = get_runtime();
    rt.block_on(cmd_tx.send(node::NodeCommand::RemoveServerEmote {
        server_id,
        name: normalize_name(&name),
    }))
    .map_err(|e| format!("Failed to send command: {e}"))?;
    Ok(())
}

// ── FrankerFaceZ browse (authoring-time, via OUR website only) ────────

fn parse_ffz_rows(items: &[serde_json::Value]) -> Vec<FfzEmote> {
    items
        .iter()
        .filter_map(|v| {
            Some(FfzEmote {
                id: v.get("id")?.as_i64()?,
                name: v.get("name")?.as_str()?.to_string(),
                owner: v
                    .get("owner")
                    .and_then(|o| o.as_str())
                    .unwrap_or_default()
                    .to_string(),
                animated: v.get("animated").and_then(|a| a.as_bool()).unwrap_or(false),
                image_url: v
                    .get("url")
                    .and_then(|u| u.as_str())
                    .filter(|u| super::catalog::url_under(u, FFZ_IMAGE_BASE))?
                    .to_string(),
                usage_count: v.get("usage").and_then(|u| u.as_i64()).unwrap_or(0),
            })
        })
        .collect()
}

fn ffz_query(params: Vec<(&'static str, String)>) -> Result<Vec<FfzEmote>, String> {
    let rt = get_http_runtime()?;
    rt.block_on(async move {
        let client = super::catalog::catalog_client()?;
        let resp = client
            .post(FFZ_ENDPOINT)
            .form(&params)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("Emote search failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Emote search failed: HTTP {}", resp.status()));
        }
        let items: Vec<serde_json::Value> = resp
            .json()
            .await
            .map_err(|e| format!("Emote search returned invalid JSON: {e}"))?;
        Ok(parse_ffz_rows(&items))
    })
}

/// Search FFZ emotes via the website's write-through cache. Authoring only.
#[frb]
pub fn ffz_search(query: String) -> Result<Vec<FfzEmote>, String> {
    let q = query.trim().to_string();
    if q.is_empty() {
        return Ok(vec![]);
    }
    ffz_query(vec![("q", q), ("v", FFZ_SCHEMA_VER.to_string())])
}

/// The FFZ global emote sets (cached server-side; effectively static).
#[frb]
pub fn ffz_global() -> Result<Vec<FfzEmote>, String> {
    ffz_query(vec![("global", "1".to_string()), ("v", FFZ_SCHEMA_VER.to_string())])
}

/// Hand-curated popular emotes — the FFZ tab's default (empty-search) view.
/// The list itself lives server-side in search.php; an older proxy without
/// the mode answers `[]`, and the caller falls back to [ffz_global].
#[frb]
pub fn ffz_curated() -> Result<Vec<FfzEmote>, String> {
    ffz_query(vec![("curated", "1".to_string()), ("v", FFZ_SCHEMA_VER.to_string())])
}

/// Download an FFZ emote image FROM OUR CDN (authoring-time only), process
/// it into a Hollow emote blob, and cache it. The allowlist is the privacy
/// boundary — this can never be abused as a generic fetcher.
#[frb]
pub fn ffz_import_emote(image_url: String) -> Result<ProcessedEmote, String> {
    if !super::catalog::url_under(&image_url, FFZ_IMAGE_BASE) {
        return Err("Emote URL is not on the Hollow CDN".into());
    }
    let rt = get_http_runtime()?;
    let raw = rt.block_on(async move {
        let client = super::catalog::catalog_client()?;
        let resp = client
            .get(&image_url)
            .timeout(std::time::Duration::from_secs(20))
            .send()
            .await
            .map_err(|e| format!("Emote download failed: {e}"))?;
        if !resp.status().is_success() {
            return Err(format!("Emote download failed: HTTP {}", resp.status()));
        }
        let bytes = resp
            .bytes()
            .await
            .map_err(|e| format!("Emote download failed: {e}"))?;
        if bytes.len() > 2_000_000 {
            return Err("Emote download too large".into());
        }
        Ok(bytes.to_vec())
    })?;
    process_and_store_emote(raw)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Dart cannot open a generic rail pull of stream overlay images: the rail has no
    /// such kind, they move only through the gated overlay answer.
    #[test]
    fn the_generic_pull_refuses_the_overlay_kind() {
        let hashes = || vec!["a".repeat(64)];
        assert_eq!(request_assets(hashes(), "overlay".into(), None, None), Err("Unknown asset kind: overlay".into()));
        let emote = request_assets(hashes(), "emote".into(), None, None);
        assert!(!emote.is_err_and(|e| e.starts_with("Unknown asset kind")), "CONTROL: the emote kind is known");
    }

    #[test]
    fn emote_token_shape() {
        let h = "a".repeat(64);
        assert_eq!(emote_token("Pog".into(), h.clone()), format!("[e:pog:{h}]"));
    }

    #[test]
    fn ffz_rows_drop_non_cdn_urls() {
        let items: Vec<serde_json::Value> = serde_json::from_str(&format!(
            r#"[
                {{"id":1,"name":"Pog","owner":"x","animated":false,"url":"{FFZ_IMAGE_BASE}1.png","usage":5}},
                {{"id":2,"name":"Evil","owner":"y","animated":false,"url":"https://evil.example/2.png","usage":9}}
            ]"#
        ))
        .unwrap();
        let rows = parse_ffz_rows(&items);
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, 1);
    }

    // a18-packs fix round: picked emote files pass the upload gates

    fn emote_store() -> std::sync::MutexGuard<'static, ()> {
        let lock = crate::api::storage::store_test_lock();
        crate::api::storage::set_test_store(
            crate::storage::MessageStore::open(":memory:", &"cd".repeat(32)).unwrap(),
        );
        lock
    }

    #[test]
    fn an_emote_file_over_25_mb_is_refused_before_it_is_read() {
        let _s = emote_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let path = work.path().join("huge.png");
        std::fs::File::create(&path).unwrap().set_len(upload_gate::MAX_SOURCE_BYTES + 1).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            // Unreadable, so only its size can refuse it.
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o000)).unwrap();
        }
        let err = process_and_store_emote_file(path.to_string_lossy().into_owned()).err().unwrap();
        assert!(err.contains("over 25 MB"), "{err}");
        let err = process_and_store_emote(vec![0u8; (upload_gate::MAX_SOURCE_BYTES + 1) as usize]).err().unwrap();
        assert!(err.contains("over 25 MB"), "the bytes path holds the same cap: {err}");
    }

    #[test]
    fn an_emote_upload_the_check_refuses_never_reaches_the_transcoder() {
        let _s = emote_store();
        let long = crate::api::own_gifs::tests::gif(301, 8);
        let err = process_and_store_emote(long).err().unwrap();
        assert!(err.contains("more than 300 frames"), "{err}");
        // The emote path decodes a GIF whole at its own size.
        let big = upload_gate::tests::sparse_gif(1600, 20);
        let err = process_and_store_emote(big).err().unwrap();
        assert!(err.contains("too many frames for its size"), "{err}");
        let mut junk = b"\x89PNG\r\n\x1a\n".to_vec();
        junk.extend_from_slice(&[0u8; 64]);
        let err = process_and_store_emote(junk).err().unwrap();
        assert!(err.contains("can't read that file"), "{err}");
    }

    #[test]
    fn a_picked_emote_file_is_converted_and_stored() {
        let _s = emote_store();
        let work = crate::test_tmp::tempdir().unwrap();
        let path = work.path().join("pog.gif");
        std::fs::write(&path, crate::api::own_gifs::tests::gif(4, 96)).unwrap();
        let got = process_and_store_emote_file(path.to_string_lossy().into_owned()).unwrap();
        assert!(got.animated);
        let store = get_store();
        let guard = store.lock().unwrap();
        let (bytes, kind) = guard.as_ref().unwrap().load_asset_blob(&got.hash).unwrap().unwrap();
        assert_eq!(kind, "emote");
        assert_eq!(crate::node::image_convert::webp_header_dimensions(&bytes), Some((64, 64)));
    }
}
