//! Minimal background fetch node for FCM/APNs push notification Tier 2.
//!
//! Connects invisibly and joins ONE room: the DM room for the sender (Olm), or
//! the SERVER room for a channel wake (MLS group ciphertext fanned out per
//! offline member). No CRDT, no gossip.

use crate::storage::{ChannelInsert, KeptPool};
use std::time::Duration;

use base64::Engine;
use futures_util::{SinkExt, StreamExt};
use tokio_tungstenite::tungstenite::Message;

use crate::crypto::{CryptoStore, MlsManager, OlmManager};
#[allow(unused_imports)]
use crate::hollow_log;
use crate::node::crypto_handler::{
    check_backfill_signature, persist_crypto_state, persist_mls_state,
    persist_olm_read, PkCache,
};
use crate::node::slow_mode::{album_of, pushed_too_soon, window_ms, Post};
use crate::node::types::{
    ChannelMessagePayload, DirectMessagePayload, FileHeaderPayload, HavenMessage, LinkPreviewRef,
    MessageEnvelope,
};
use crate::node::ws_client;

/// A message fetched during background push processing.
#[cfg_attr(test, derive(Debug))]
pub(crate) struct FetchedDm {
    pub from_peer: String,
    pub text: String,
    pub timestamp: i64,
    pub message_id: String,
    /// On-disk path to an inlined image written for this message (by message_id),
    /// for the notification's BigPicture preview. None for text-only messages.
    pub image_path: Option<String>,
    /// Set for channel messages (channel wake): the server this message belongs to.
    pub server_id: Option<String>,
    /// Set for channel messages (channel wake): the channel this message belongs to.
    pub channel_id: Option<String>,
    /// Channel posts only: WE read a mention of us in the decrypted text. The
    /// sender's push flag is never trusted for this.
    pub mentions_me: bool,
    /// This device held the row before this copy arrived: the app showed it, or an
    /// earlier wake did, so it never banners again.
    pub held: bool,
    /// A frame that may be a new message the fetch could not read (no session opens
    /// it, a stale MLS epoch, a file seen only by its header, a socket that broke):
    /// no text, and the banner stays the loud generic one.
    pub unread: bool,
}

impl FetchedDm {
    fn unread(from: &str, server_id: Option<String>, channel_id: Option<String>) -> Self {
        FetchedDm {
            from_peer: from.to_string(),
            text: String::new(),
            timestamp: 0,
            message_id: String::new(),
            image_path: None,
            server_id,
            channel_id,
            mentions_me: false,
            held: false,
            unread: true,
        }
    }

    /// Under its message id, so its caption read in the same fetch takes its place.
    fn named(mut self, mid: Option<&str>) -> Self {
        self.message_id = mid.unwrap_or_default().to_string();
        self
    }
}

/// What a push process shows for a fetch: the messages it read, or an error when it
/// read none and saw something that may be new (the caller keeps its loud generic
/// banner). An empty `Ok` is the one answer meaning nothing new. A channel wake that
/// read some and not others ends in ONE `unread` entry with a server and no channel:
/// the relay pushes no second time for them, so the banner has to say there is more.
pub(crate) fn banner_answer(items: Vec<FetchedDm>) -> Result<Vec<FetchedDm>, String> {
    let (unread, mut shown): (Vec<_>, Vec<_>) = items.into_iter().partition(|m| m.unread);
    if shown.is_empty() && !unread.is_empty() {
        return Err(format!("{} frame(s) may be new and could not be read", unread.len()));
    }
    if let Some(server_id) = unread.into_iter().find_map(|m| m.server_id) {
        shown.push(FetchedDm::unread("", Some(server_id), None));
    }
    Ok(shown)
}

/// Run a one-shot fetch: connect invisibly, join one room, collect messages.
///
/// `server_room` Some = a CHANNEL wake (MLS), None = a DM
/// wake. `peer_id` is the DEVICE the socket AUTHENTICATES as: the relay keyed
/// this device's push token and offline buffer by it. `local_master` is this
/// identity's MASTER, and the DM room is derived from it plus the sender's
/// master, never the device id, or the fetch joins the wrong room.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn run_fetch(
    relay_domain: &str,
    peer_id: &str,
    local_master: &str,
    keypair_proto: &[u8],
    pub_key_b64: &str,
    license_key: Option<&str>,
    sender_peer_id: &str,
    server_room: Option<&str>,
    timeout: Duration,
    olm: &mut OlmManager,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    db_path: &str,
    db_passphrase: &str,
) -> Result<Vec<FetchedDm>, String> {
    let relay_domain = fetch_relay_domain(relay_domain, db_path, db_passphrase)
        .inspect_err(|_| hollow_log!("[HOLLOW-FETCH] This install's relay is unreadable, nothing fetched"))?;
    #[cfg(debug_assertions)]
    if let Some(why) = crate::node::fleet_relay_guard::fetch_refusal(&relay_domain, db_path) {
        hollow_log!("[HOLLOW-FETCH] {why}");
        return Err(why);
    }
    let relay_url = format!("wss://{relay_domain}/ws");
    // The push payload names the server; one we are not a member of is never
    // joined, or the payload steers our socket into any room (J4). An empty answer
    // says the wake holds nothing (the iOS extension then shows nothing), so a store
    // that will not read is an error, never "not a member".
    if let Some(sid) = server_room {
        let state = stored_server_state(db_path, db_passphrase, sid)
            .inspect_err(|_| hollow_log!("[HOLLOW-FETCH] The server's stored state is unreadable, nothing fetched"))?;
        if state.is_none_or(|s| !s.members.contains_key(local_master)) {
            hollow_log!("[HOLLOW-FETCH] Channel wake for a server we are not a member of, nothing fetched");
            return Ok(Vec::new());
        }
        if wake_age_hidden(db_path, db_passphrase, sid)
            .inspect_err(|_| hollow_log!("[HOLLOW-FETCH] The age gate is unreadable, nothing fetched"))?
        {
            hollow_log!("[HOLLOW-FETCH] Channel wake for a server this phone hides as age-restricted, nothing fetched");
            return Ok(Vec::new());
        }
    }
    let (room, mut wake) = match server_room {
        Some(sid) => (sid.to_string(), Wake::channel(sid)),
        None => {
            let store = crate::storage::MessageStore::open(db_path, db_passphrase)?;
            let Some(room) = dm_wake_room(&store, local_master, sender_peer_id)? else {
                hollow_log!(
                    "[HOLLOW-FETCH] DM wake from someone who is {}, nothing fetched",
                    if crate::node::blocklist::is_blocked(sender_peer_id) { "blocked" } else { "not a friend" }
                );
                return Ok(Vec::new());
            };
            (room, Wake::for_dm_sender(sender_peer_id))
        }
    };

    // AUTO-DOWNLOAD GATE (#41): this headless process never receives Dart's
    // `set_auto_download_config` (the FCM isolate is a fresh process), so the
    // persisted settings are loaded directly; the process-global default is
    // permissive and would write inline images the live node would have gated.
    load_auto_download_conf_from_settings(db_path, db_passphrase);

    hollow_log!(
        "[HOLLOW-FETCH] Connecting to {relay_url} (fetch mode) for {} room {room}",
        if server_room.is_some() { "server" } else { "DM" }
    );

    let ws_stream = match ws_client::connect_and_auth(
        &relay_url, peer_id, keypair_proto, pub_key_b64, license_key, true,
    )
    .await
    {
        Ok(stream) => stream,
        // The relay's operator refuses this account or network: nothing to fetch, and
        // nothing worth a retry or an alarm from a background wake.
        // Whatever the wake was for stays unread: the banner stays loud.
        Err(ws_client::ConnectError::Denied(_)) => {
            hollow_log!("[HOLLOW-FETCH] The relay does not accept this device now, nothing fetched");
            return Ok(vec![FetchedDm::unread(sender_peer_id, server_room.map(String::from), None)]);
        }
        Err(e) => return Err(e.to_string()),
    };

    let (mut write, mut read) = ws_stream.split();

    write
        .send(Message::Text(ws_client::plain_join_text(&room).into()))
        .await
        .map_err(|e| format!("Failed to join room: {e}"))?;
    let mut join = JoinAnswer::new();
    write.send(join.ping()).await.map_err(|e| format!("Failed to ask after the join: {e}"))?;

    hollow_log!("[HOLLOW-FETCH] Joined room, waiting for messages (timeout: {}s)", timeout.as_secs());
    let mut posts_stored = Vec::new();

    let mut messages: Vec<FetchedDm> = Vec::new();
    let deadline = tokio::time::Instant::now() + timeout;
    let mut end = FetchEnd::Broken;

    loop {
        let Some(wait) = next_wait(&messages, deadline, join.answered()) else {
            hollow_log!("[HOLLOW-FETCH] Timeout reached, returning {} messages", messages.len());
            end = FetchEnd::Quiet;
            break;
        };

        let msg = match next_ws_frame(&mut read, wait, messages.len()).await {
            Ok(msg) => msg,
            Err(quiet) => {
                end = if quiet { FetchEnd::Quiet } else { FetchEnd::Broken };
                break;
            }
        };

        match msg {
            Message::Text(text) => {
                if handle_kill_frame(
                    &text, &mut write, peer_id, local_master, db_path, db_passphrase,
                ).await {
                    // The identity is gone; there is nothing left to fetch into.
                    break;
                }
                join.refused |= handle_text_frame(&text, &room);
            }
            Message::Pong(payload) => join.on_pong(&payload),
            Message::Binary(data) => {
                handle_binary_frame(
                    &data, &mut wake, olm, mls, &mut posts_stored, crypto_store, db_path,
                    db_passphrase, peer_id, local_master, &mut messages,
                );
            }
            _ => {}
        }
    }

    let _ = write.close().await;
    if !read_the_room(join.answered(), end) {
        hollow_log!(
            "[HOLLOW-FETCH] The fetch did not read the room to its end (answered {}, {end:?})",
            join.answered()
        );
        messages.push(FetchedDm::unread(sender_peer_id, server_room.map(String::from), None));
    }

    // Single-writer-safe: the fetch only runs when the full node is NOT running
    // (Android guard / iOS app-active heartbeat).
    save_posts_read(mls, &posts_stored, crypto_store, db_path, db_passphrase);

    let mut merged = merge_fetched_messages(messages);
    if server_room.is_some() {
        merged = filter_by_notification_level(merged, db_path, db_passphrase);
    }

    hollow_log!("[HOLLOW-FETCH] Fetch complete, returning {} messages", merged.len());
    Ok(merged)
}

/// The app setting Dart's relay picker saves (`relay_domain_provider.dart`).
pub(crate) const RELAY_DOMAIN_KEY: &str = "relay_domain";
const OFFICIAL_RELAY: &str = "relay.anonlisten.com";

/// The relay a fetch dials: the one given, else the one this install uses. Only a
/// database that reads and holds no choice means the official relay; any read error
/// refuses the fetch, never dialing a relay this install may not use.
pub(crate) fn fetch_relay_domain(given: &str, db_path: &str, db_passphrase: &str) -> Result<String, String> {
    if !given.is_empty() {
        return Ok(given.to_string());
    }
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase)?;
    let chosen = store.load_setting(RELAY_DOMAIN_KEY)?;
    Ok(chosen.map(|d| d.trim().to_string()).filter(|d| !d.is_empty()).unwrap_or_else(|| OFFICIAL_RELAY.to_string()))
}

/// Compute the single room the fetch joins: the server room for a channel
/// wake, or the MASTER-paired DM room for a DM wake.
/// The DM room a wake naming `sender` may join: ours with our own identity, or with an
/// accepted friend we have not blocked. Anyone else is a stranger or a forged wake, and
/// a live node that joined would show itself there and start a key exchange (A-T12).
/// Masters on both ends: the resolver is warm in every process that calls this.
pub(crate) fn dm_wake_room(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sender: &str,
) -> Result<Option<String>, String> {
    let master = crate::node::resolver::resolve(sender);
    if crate::node::blocklist::is_blocked(sender) {
        return Ok(None);
    }
    let ours = master == local_master;
    // A friend list that will not read is no stranger.
    let friend = ours || store.get_friend_status(&master)?.as_deref() == Some("accepted");
    Ok(friend.then(|| crate::node::types::dm_room_code(local_master, &master)))
}

// After the first message the relay replays its whole buffer back-to-back, so a
// short idle window drains the burst and returns PROMPTLY: the notification
// cannot render until run_fetch returns. An outstanding inlined image holds the
// connection to the full deadline instead, so images are never cut off.
const IDLE_AFTER_FIRST: Duration = Duration::from_millis(1200);

// With nothing read yet, a close the relay's memory sweep sends right behind the
// Pong (it refused a replayed frame) must still land before we call the wake
// quiet: the sweep runs each second, so allow it and network jitter.
const IDLE_ANSWERED_EMPTY: Duration = Duration::from_millis(2500);

/// How long to wait for the next WS frame, or `None` once the overall deadline
/// has been reached.
///
/// The deadline caps the wait for the relay's answer to the join, which comes after
/// everything it held for us; after that only IDLE_AFTER_FIRST (a sender still
/// online), unless a companion image is still outstanding.
fn next_wait(messages: &[FetchedDm], deadline: tokio::time::Instant, answered: bool) -> Option<Duration> {
    let outstanding_image = {
        let have_image = messages.iter().any(|m| m.image_path.is_some());
        let want_image = messages.iter().any(|m| m.text.starts_with("[file:"));
        want_image && !have_image
    };
    let until_deadline = deadline.saturating_duration_since(tokio::time::Instant::now());
    if until_deadline.is_zero() {
        return None;
    }
    Some(if !answered || outstanding_image {
        until_deadline
    } else if messages.is_empty() {
        IDLE_ANSWERED_EMPTY.min(until_deadline)
    } else {
        IDLE_AFTER_FIRST.min(until_deadline)
    })
}

/// Every frame the relay held for the room was read: it answered the join, and the
/// socket then went quiet rather than breaking.
fn read_the_room(answered: bool, end: FetchEnd) -> bool {
    answered && end == FetchEnd::Quiet
}

/// Whether the relay answered our join. A fetch socket is told nothing about the room
/// (no `members`, on every relay version), so a Ping sent right behind the join stands
/// in: the relay handles the join, its replay written, before it reads the next frame,
/// so its Pong comes after every frame it held for us. A refused join is no answer.
struct JoinAnswer {
    ping: [u8; 16],
    ponged: bool,
    refused: bool,
}

impl JoinAnswer {
    fn new() -> Self {
        let mut ping = [0u8; 16];
        let _ = getrandom::fill(&mut ping);
        JoinAnswer { ping, ponged: false, refused: false }
    }

    fn ping(&self) -> Message {
        Message::Ping(self.ping.to_vec().into())
    }

    fn on_pong(&mut self, payload: &[u8]) {
        self.ponged |= payload == self.ping;
    }

    fn answered(&self) -> bool {
        self.ponged && !self.refused
    }
}

/// How a fetch's read loop ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum FetchEnd {
    /// The wait or the deadline ran out with the socket still up.
    Quiet,
    /// A read error, a close, or a wipe: frames may have been left unread.
    Broken,
}

/// Wait up to `wait` for the next WS frame. `Err(true)` when the wait elapsed,
/// `Err(false)` when the read errored or the connection closed; either ends
/// collection (`collected` is only used for the log line).
async fn next_ws_frame<S>(read: &mut S, wait: Duration, collected: usize) -> Result<Message, bool>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    match tokio::time::timeout(wait, read.next()).await {
        Ok(Some(Ok(Message::Close(_)))) => {
            hollow_log!("[HOLLOW-FETCH] WS close frame received");
            Err(false)
        }
        Ok(Some(Ok(msg))) => Ok(msg),
        Ok(Some(Err(e))) => {
            hollow_log!("[HOLLOW-FETCH] WS read error: {e}");
            Err(false)
        }
        Ok(None) => {
            hollow_log!("[HOLLOW-FETCH] WS connection closed");
            Err(false)
        }
        Err(_) => {
            hollow_log!("[HOLLOW-FETCH] Wait elapsed, returning {} messages", collected);
            Err(true)
        }
    }
}

/// What the fetch node tells the relay once an order has wiped this install: every
/// order parked for it is done, and its push token is dead, so a phone whose app
/// may never open again stops being woken for an identity that is gone.
fn after_wipe_frames() -> [serde_json::Value; 2] {
    [
        crate::node::ws_client::kill_ack_frame(None),
        serde_json::json!({ "type": "unregister_push_token" }),
    ]
}

/// Handle a relay text frame: room control messages plus the legacy
/// text-direct DM path.
#[allow(clippy::too_many_arguments)]
/// The relay's parked destruction order, on the push isolate's socket.
///
/// Same rules as the full node minus the relaunch: this process has no window to
/// send back to Welcome, and the marker makes the next real launch finish the job.
/// Returns true when the wipe ran.
async fn handle_kill_frame(
    text: &str,
    write: &mut (impl futures_util::SinkExt<Message> + Unpin),
    device_peer_id: &str,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else { return false };
    if value.get("type").and_then(|v| v.as_str()) != Some("kill_signal") {
        return false;
    }
    let blob = value.get("blob").and_then(|v| v.as_str()).unwrap_or("");
    // A bare ack clears every order parked for this device, so it follows only a
    // wipe; turning one away names that one by issuer and stamp, or a junk deposit
    // takes a genuine order sharing its stamp down with it.
    let ack_this = match value.get("issued_at_ms").and_then(|v| v.as_i64()) {
        Some(issued_at_ms) => {
            let issuer = value.get("issuer").and_then(|v| v.as_str()).unwrap_or("").to_string();
            let signal = crate::node::ws_client::KillSignalId { issuer, issued_at_ms };
            crate::node::ws_client::kill_ack_frame(Some(&signal)).to_string()
        }
        None => String::new(),
    };

    let Some(order) = crate::node::destroy::decode_kill_blob(blob) else {
        if !ack_this.is_empty() {
            let _ = write.send(Message::Text(ack_this.into())).await;
        }
        return false;
    };
    match crate::node::destroy::judge_own_order(
        &order, local_master, device_peer_id, db_path, db_passphrase,
    ) {
        crate::node::destroy::Verdict::Apply => {
            if let Ok(root) = crate::identity::data_dir() {
                let _ = crate::api::wipe::destroy_data_root(&root);
            }
            for frame in after_wipe_frames() {
                let _ = write.send(Message::Text(frame.to_string().into())).await;
            }
            true
        }
        crate::node::destroy::Verdict::RejectPermanent(reason) => {
            hollow_log!("[HOLLOW-DESTROY] Fetch node refused a destruction order: {reason}");
            if !ack_this.is_empty() {
                let _ = write.send(Message::Text(ack_this.into())).await;
            }
            false
        }
        crate::node::destroy::Verdict::RejectTransient(reason) => {
            hollow_log!("[HOLLOW-DESTROY] Fetch node could not judge a destruction order: {reason}");
            false
        }
    }
}

/// True when the relay refuses our join of `room` (a denied room, or a join error): what
/// it holds there was never read.
fn handle_text_frame(text: &str, room: &str) -> bool {
    let Ok(server_msg) = serde_json::from_str::<serde_json::Value>(text) else { return false };
    match server_msg.get("type").and_then(|v| v.as_str()).unwrap_or("") {
        "room_denied" if server_msg.get("room").and_then(|v| v.as_str()) == Some(room) => {
            hollow_log!("[HOLLOW-FETCH] The relay does not carry this room, nothing read");
            true
        }
        "error" => {
            hollow_log!("[HOLLOW-FETCH] The relay refused the join, nothing read");
            true
        }
        _ => false,
    }
}

/// Handle a relay binary frame.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_binary_frame(
    data: &[u8],
    wake: &mut Wake,
    olm: &mut OlmManager,
    mls: &mut Option<MlsManager>,
    posts_stored: &mut Vec<PostRead>,
    crypto_store: &CryptoStore,
    db_path: &str,
    db_passphrase: &str,
    peer_id: &str,
    local_master: &str,
    messages: &mut Vec<FetchedDm>,
) {
    // Relay frames (payload = HavenMessage JSON):
    //   0x06 [room\0][sender\0][payload]          — direct (live or offline-buffer replay)
    //   0x05 [room\0][sender\0][payload]          — room broadcast (live)
    //   0x08 [room\0][topic\0][sender\0][payload] — topic broadcast (live)
    // A DM wake only cares about 0x06 (Olm ciphertext). A channel wake reads
    // channel payloads from all three: the buffered 0x09 fan-out replays as
    // 0x06, while messages sent live during the window arrive as 0x05/0x08.
    let parsed = match data.first() {
        Some(0x06) => split_relay_frame(&data[1..], false).map(|f| (true, f)),
        Some(0x05) => split_relay_frame(&data[1..], false).map(|f| (false, f)),
        Some(0x08) => split_relay_frame(&data[1..], true).map(|f| (false, f)),
        _ => None,
    };
    let payload = parsed.and_then(|(direct, (room, from, frame))| {
        if from == peer_id {
            return None;
        }
        if crate::node::resolver::is_bare_master(&from) {
            hollow_log!("[HOLLOW-FETCH] Dropped a frame from {from}: a master id its roster does not count is no device");
            return None;
        }
        let delivery = if direct {
            crate::node::frame_auth::Delivery::Direct { device: peer_id, master: local_master }
        } else {
            crate::node::frame_auth::Delivery::Room
        };
        match crate::node::frame_auth::open(frame, &from, &room, delivery, crate::node::frame_auth::now_ms()) {
            Ok(opened) => Some((from, room, frame, String::from_utf8_lossy(opened.body).to_string(), opened.ts_ms)),
            Err(refusal) => {
                hollow_log!("[HOLLOW-FETCH] Dropped a frame from {from}: {refusal:?}");
                None
            }
        }
    });
    if let Some((from, room, frame, payload, sealed_at)) = payload {
        if let Some(sid) = wake.server.clone() {
            if let Some(entry) = try_process_channel_msg(
                &payload, mls, posts_stored, db_path, db_passphrase, local_master,
            ) {
                messages.push(entry);
            } else if data[0] == 0x06
                && channel_wake_keeps(&from, &payload, wake, db_path, db_passphrase)
                && !crate::node::fetch_keep::keep(db_path, db_passphrase, KeptPool::Server, &sid, &from, &room, frame, None)
            {
                hollow_log!("[HOLLOW-FETCH] A frame from {from} in {sid} could not be kept for the app");
            }
        } else if data[0] == 0x06 {
            let (dm, keep, new_session) = try_decrypt_dm(
                &from, &payload, sealed_at, olm, crypto_store, db_path, db_passphrase, peer_id, local_master,
            );
            let keep = match keep {
                Keep::No => Keep::No,
                keep if dm_sender_placed(&from, local_master, wake.peer.as_deref()) => keep,
                keep => {
                    hollow_log!(
                        "[HOLLOW-FETCH] Not keeping a frame from {from}: neither side's roster counts it{}",
                        if matches!(keep, Keep::Opened { .. }) { "; it was read, so its key is spent" } else { "" },
                    );
                    Keep::No
                }
            };
            let scope = wake.peer.clone().unwrap_or_default();
            let opened = match keep {
                Keep::No => false,
                Keep::Raw | Keep::Unread => {
                    if !crate::node::fetch_keep::keep(db_path, db_passphrase, KeptPool::Dm, &scope, &from, &room, frame, None) {
                        hollow_log!("[HOLLOW-FETCH] A frame from {from} could not be kept for the app");
                    }
                    if matches!(keep, Keep::Unread) {
                        messages.push(FetchedDm::unread(&crate::node::resolver::resolve(&from), None, None));
                    }
                    false
                }
                Keep::Opened { body, plaintext } => {
                    if !crate::node::fetch_keep::keep(
                        db_path, db_passphrase, KeptPool::Dm, &scope, &from, &room, frame, Some((body.as_str(), plaintext)),
                    ) {
                        hollow_log!("[HOLLOW-FETCH] A frame from {from} was read and could not be kept for the app; its key is spent");
                    }
                    true
                }
            };
            // The session saves come after the keep, so no crash leaves a key spent on
            // disk and its frame gone.
            if new_session {
                persist_crypto_state(olm, crypto_store, &from);
            }
            if let Some(dm) = dm {
                persist_olm_read(olm, crypto_store, &from, sealed_at);
                messages.push(dm);
            } else if opened {
                persist_olm_read(olm, crypto_store, &from, sealed_at);
            }
        }
    }
    // Other binary frames (file transfers) — ignore.
}

/// What one fetch woke for, read once for all its frames.
pub(crate) struct Wake {
    /// A channel wake: the server.
    server: Option<String>,
    /// A DM wake: the master at the room's other end (ours for our own room).
    peer: Option<String>,
    /// The server's stored state, read at the first frame that asks.
    state: Option<Option<crate::crdt::server_state::ServerState>>,
}

impl Wake {
    pub(crate) fn channel(server_id: &str) -> Self {
        Wake { server: Some(server_id.to_string()), peer: None, state: None }
    }

    pub(crate) fn dm(peer_master: &str) -> Self {
        Wake { server: None, peer: Some(peer_master.to_string()), state: None }
    }

    /// A DM wake named by `sender`, a device or a master: the room's other end is its master.
    fn for_dm_sender(sender: &str) -> Self {
        Wake::dm(&crate::node::resolver::resolve(sender))
    }

    fn server_state(&mut self, db_path: &str, db_passphrase: &str) -> Option<&crate::crdt::server_state::ServerState> {
        let sid = self.server.as_deref()?;
        self.state.get_or_insert_with(|| stored_server_state(db_path, db_passphrase, sid).ok().flatten()).as_ref()
    }
}

/// A DM-room frame is kept for the app only from a device the roster counts for one of
/// the room's two masters: ours or the friend's. Any other key is a fresh share for
/// whoever mints it, and a bare master id is no device.
fn dm_sender_placed(from: &str, local_master: &str, peer: Option<&str>) -> bool {
    crate::node::resolver::is_device_of(from, local_master) || peer.is_some_and(|m| crate::node::resolver::is_device_of(from, m))
}

/// What the app gets of a DM-room frame the fetch read but does not handle (HOL-SEC-244):
/// the relay has deleted its copy.
enum Keep {
    No,
    /// The frame as it came: the app reads it as if from the relay.
    Raw,
    /// As `Raw`, and it may be a message nobody has read yet.
    Unread,
    /// An Olm frame the fetch decrypted: its plaintext, since the key is spent.
    Opened { body: String, plaintext: Vec<u8> },
}

/// A FileHeader and its companion text DM can arrive as TWO entries sharing one
/// message_id. Keep ONE entry per mid, preferring the real caption text but
/// always carrying the image_path; a captionless image keeps its own entry. A
/// message this device held before the fetch is dropped: only a copy that is the
/// first of its id here banners.
fn merge_fetched_messages(messages: Vec<FetchedDm>) -> Vec<FetchedDm> {
    let image_paths = collect_image_paths(&messages);
    let mut order: Vec<String> = Vec::new();
    let mut by_mid: std::collections::HashMap<String, FetchedDm> =
        std::collections::HashMap::new();
    let mut no_mid: Vec<FetchedDm> = Vec::new();
    for mut m in messages.into_iter() {
        // Attach the image path to whatever entry references this mid.
        if m.image_path.is_none() && !m.message_id.is_empty() {
            if let Some(path) = image_paths.get(&m.message_id) {
                m.image_path = Some(path.clone());
            }
        }
        if m.message_id.is_empty() {
            no_mid.push(m);
            continue;
        }
        match by_mid.get_mut(&m.message_id) {
            None => {
                order.push(m.message_id.clone());
                by_mid.insert(m.message_id.clone(), m);
            }
            Some(existing) => merge_duplicate_entry(existing, m),
        }
    }
    let mut merged: Vec<FetchedDm> = Vec::with_capacity(order.len() + no_mid.len());
    for mid in order {
        if let Some(m) = by_mid.remove(&mid) {
            merged.push(m);
        }
    }
    merged.extend(no_mid);
    merged.retain(|m| !m.held);
    merged
}

/// Map of message_id → image_path for every entry that delivered image bytes.
fn collect_image_paths(messages: &[FetchedDm]) -> std::collections::HashMap<String, String> {
    let mut image_paths: std::collections::HashMap<String, String> =
        std::collections::HashMap::new();
    for m in messages {
        if let Some(p) = &m.image_path {
            if !m.message_id.is_empty() {
                image_paths.insert(m.message_id.clone(), p.clone());
            }
        }
    }
    image_paths
}

/// Merge a second entry sharing the same mid: prefer the real caption over the
/// "[file:...]" sentinel and keep the image_path from whichever had it.
fn merge_duplicate_entry(existing: &mut FetchedDm, m: FetchedDm) {
    let img = existing.image_path.clone().or_else(|| m.image_path.clone());
    let held = existing.held && m.held;
    let unread = existing.unread && m.unread;
    if (existing.unread && !m.unread) || (existing.text.starts_with("[file:") && !m.text.starts_with("[file:")) {
        *existing = m;
    }
    existing.image_path = img;
    existing.held = held;
    existing.unread = unread;
}

/// Split a relay frame body (after its type byte) into `(room, sender, payload)`:
/// `[room\0][sender\0][payload]`, or `[room\0][topic\0][sender\0][payload]` for a topic.
fn split_relay_frame(body: &[u8], topic: bool) -> Option<(String, String, &[u8])> {
    let room_end = body.iter().position(|&b| b == 0)?;
    let room = String::from_utf8_lossy(&body[..room_end]).to_string();
    let mut rest = &body[room_end + 1..];
    if topic {
        let topic_end = rest.iter().position(|&b| b == 0)?;
        rest = &rest[topic_end + 1..];
    }
    let sender_end = rest.iter().position(|&b| b == 0)?;
    let sender = String::from_utf8_lossy(&rest[..sender_end]).to_string();
    Some((room, sender, &rest[sender_end + 1..]))
}

/// Process a channel-wake payload: an MLS-encrypted channel message. Any other
/// frame, a removed public channel's plaintext post included, stores nothing.
///
/// A stale-epoch decrypt failure (a member missed a commit while offline) is
/// logged and skipped: the banner falls back to a content-free line and the app
/// self-heals on next open.
fn try_process_channel_msg(
    data: &str,
    mls: &mut Option<MlsManager>,
    posts_stored: &mut Vec<PostRead>,
    db_path: &str,
    db_passphrase: &str,
    local_master: &str,
) -> Option<FetchedDm> {
    let haven: HavenMessage = serde_json::from_str(data).ok()?;

    match haven {
        HavenMessage::MlsChannelMessage { server_id, body, channel_id } => {
            if !super::mls_authority::names_a_group(&server_id, channel_id.as_deref()) {
                hollow_log!("[HOLLOW-SECURITY] REJECTED push MLS frame: its server or channel id names no group");
                return None;
            }
            // A post this device cannot open may be new: the banner stays loud.
            let unread = || Some(FetchedDm::unread(&server_id, Some(server_id.clone()), channel_id.clone()));
            let Ok(ciphertext) = OlmManager::decode_base64(&body) else { return unread() };
            if post_was_read(db_path, db_passphrase, &ciphertext) {
                hollow_log!("[HOLLOW-FETCH] A copy of a channel post this phone already read, nothing new");
                return None;
            }
            let Some(mls_mgr) = mls.as_mut() else { return unread() };
            // Restricted channel (Option B): decrypt under the per-channel subgroup.
            let group_key = match &channel_id {
                Some(cid) => crate::crypto::subgroup_id(&server_id, cid),
                None => server_id.clone(),
            };
            if !mls_mgr.has_group(&group_key) {
                hollow_log!("[HOLLOW-FETCH] No MLS group for {group_key} — skip (app syncs later)");
                return unread();
            }
            let (plaintext, sender) = match mls_mgr.decrypt(&group_key, &ciphertext) {
                Ok(r) => r,
                Err(e) => {
                    hollow_log!("[HOLLOW-FETCH] MLS decrypt failed (stale epoch?): {e} — app self-heals via sync");
                    return unread();
                }
            };
            let envelope_str = String::from_utf8_lossy(&plaintext);
            // A newer sender's new kind: this build cannot tell a post from anything else.
            let Ok(envelope) = serde_json::from_str::<MessageEnvelope>(&envelope_str) else { return unread() };
            let state = stored_server_state(db_path, db_passphrase, &server_id).ok().flatten();
            let restricted = |cid: &str| state.as_ref().is_some_and(|s| s.channel_uses_subgroup(cid));
            if !crate::node::crypto_handler::mls_envelope_fits_group(
                &envelope, &server_id, channel_id.as_deref(), restricted,
            ) {
                hollow_log!("[HOLLOW-SECURITY] REJECTED push envelope in {group_key}: it names another server, channel or a DM");
                // Wrong only because our stored state gives the channel a group of its own:
                // it may have been opened to everyone while this phone slept. Not stored and
                // not shown, but no proof that nothing is new either.
                let (MessageEnvelope::ChannelMessage { inner }, Some(state)) = (&envelope, state.as_ref()) else {
                    return None;
                };
                let held = inner.mid.as_deref().is_some_and(|mid| {
                    crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| s.channel_message_exists(mid))
                });
                let muted = state.is_muted(&sender.master, crate::node::frame_auth::now_ms().unsigned_abs());
                if held
                    || muted
                    || crate::node::resolver::disowns(&sender.master, &sender.device)
                    || !crate::node::crypto_handler::mls_envelope_fits_group(
                        &envelope, &server_id, channel_id.as_deref(), |_| false,
                    )
                {
                    return None;
                }
                let mentions_me = fetched_post_mentions(
                    state, local_master, &inner.text, inner.reply_to.as_deref(), db_path, db_passphrase,
                );
                return unplaced_post(state, &server_id, &inner.cid, &sender.master, mentions_me, db_path, db_passphrase);
            }
            match envelope {
                MessageEnvelope::ChannelMessage { inner } => {
                    let ChannelMessagePayload {
                        sid, cid, text, ts, sig, pk, mid, reply_to, file_id,
                        link_preview, order_us, album, dev, blob_pin, msg_ext,
                    } = *inner;
                    // Conference chat is live-only — it must never be persisted
                    // by a push-fetch either (mirrors the live-ingest guard).
                    if crate::node::conference::is_conference_sid(&sid) {
                        return None;
                    }
                    // HOL-SEC-241: no well-formed id, no row and no banner.
                    if !crate::storage::messages::is_row_message_id(mid.as_deref()) {
                        return None;
                    }
                    // The leaf proves the sender's master: the message is signed by
                    // and attributed to it, so the row is master-keyed like the live one,
                    // and like the live one a device its roster does not admit is nobody.
                    if crate::node::resolver::disowns(&sender.master, &sender.device) {
                        return None;
                    }
                    let sender_master = sender.master.clone();
                    // Reject a present-but-invalid signature (defence in depth
                    // behind MLS group membership) — see fetch_channel_sig_rejected.
                    let lp_digest = link_preview.as_ref()
                        .map(crate::node::crypto_handler::link_preview_digest);
                    let extras = crate::node::crypto_handler::SignedExtras {
                        mid: mid.as_deref(),
                        reply_to: reply_to.as_deref(),
                        file_id: file_id.as_deref(),
                        order_us,
                        lp_digest: lp_digest.as_deref(),
                        album: album.as_deref(), blob_pin: blob_pin.as_deref().map(String::as_str), ext: msg_ext.as_deref(),
                    };
                    if fetch_channel_sig_rejected(
                        &sender_master, &sid, &cid, ts, &text, sig.as_deref(), pk.as_deref(),
                        &extras,
                    ) {
                        return None;
                    }
                    // Held when the wake was judged, so it only failed to read now.
                    let Some(state) = state.as_ref() else { return unread() };
                    // A channel made since this phone last synced: whether we may see it
                    // is not known here, so the post is unread, never refused.
                    if !state.channels.contains_key(&cid) {
                        return unread();
                    }
                    if fetch_post_refused(
                        state, &sender_master, &sid, &cid, file_id.is_some(),
                        &Post { mid: mid.as_deref(), ts, album: album_of(file_id.as_deref(), album.as_deref()) },
                        db_path, db_passphrase,
                    ) {
                        return None;
                    }
                    if crate::node::mid_commit::live_legacy_held_back(mid.as_deref(), local_master, || {
                        crate::storage::MessageStore::lease(db_path, db_passphrase)
                            .is_ok_and(|s| mid.as_deref().is_some_and(|m| s.channel_message_exists(m)))
                    }) {
                        return None;
                    }
                    // Cleared history, and a copy refused for its id or for not being the
                    // message held under it (HOL-SEC-300), show no banner.
                    let inserted = insert_channel_row(
                        db_path, db_passphrase, &sid, &cid, &sender_master, &text, ts,
                        sig.as_deref(), pk.as_deref(), mid.as_deref(), reply_to.as_deref(),
                        file_id.as_deref(), order_us, album.as_deref(), crate::storage::messages::RowV4::of(&extras), link_preview.as_ref(), dev.as_deref(),
                    );
                    if matches!(inserted, Some(ChannelInsert::Cleared | ChannelInsert::Refused)) {
                        return None;
                    }
                    if note_post_read(db_path, db_passphrase, mid.as_deref(), &ciphertext) {
                        posts_stored.push(PostRead { group: group_key, ciphertext });
                    }
                    let mentions_me = fetched_post_mentions(
                        state, local_master, &text, reply_to.as_deref(), db_path, db_passphrase,
                    );
                    let held = inserted == Some(ChannelInsert::Duplicate);
                    // Hidden on this device as NSFW: stored, and nothing new to tell. A switch
                    // that will not read keeps the wake loud and names nothing.
                    let hidden = crate::storage::MessageStore::lease(db_path, db_passphrase).ok().and_then(|store| {
                        super::age_gate::channel_hidden_verdict(&store, super::age_gate::Platform::current(), state, &cid)
                    });
                    if hidden == Some(true) {
                        return None;
                    }
                    // Our stored state hides the channel, its sender's does not, and a
                    // sleeping phone's is the older one (a grant renewed meanwhile).
                    if hidden.is_none() || !state.can_see_channel(local_master, &cid) {
                        return if held {
                            None
                        } else {
                            unplaced_post(state, &sid, &cid, &sender_master, mentions_me, db_path, db_passphrase)
                        };
                    }
                    banner_worthy(&sender_master).then_some(FetchedDm {
                        from_peer: sender_master,
                        text,
                        timestamp: ts,
                        message_id: mid.unwrap_or_default(),
                        image_path: None,
                        server_id: Some(sid),
                        channel_id: Some(cid),
                        mentions_me,
                        held,
                        unread: false,
                    })
                }
                // Edits/deletes/reactions while offline are reconciled by the
                // full app's channel sync — not notification-worthy here.
                _ => None,
            }
        }
        _ => None,
    }
}

/// Whether the post `mid` is stored here.
pub(crate) fn post_stored(db_path: &str, db_passphrase: &str, mid: Option<&str>) -> bool {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .is_ok_and(|store| mid.is_some_and(|mid| store.channel_message_exists(mid)))
}

/// Remember `ciphertext` as read once its post `mid` is stored here, so a wake that finds
/// only the relay's copy of it has nothing new. Tells whether the post is stored. Written
/// here at once: the app's twin goes through its CryptoStore (`note_post_read`).
fn note_post_read(db_path: &str, db_passphrase: &str, mid: Option<&str>, ciphertext: &[u8]) -> bool {
    if !post_stored(db_path, db_passphrase, mid) {
        return false;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return false };
    if let Err(e) = store.note_channel_post_read(ciphertext) {
        hollow_log!("[HOLLOW-FETCH] Could not note a channel post as read: {e}");
    }
    true
}

/// Whether this phone stored a post from this exact ciphertext, live or in an earlier
/// fetch. A used-up message key is no such proof: a damaged copy uses it up unread.
fn post_was_read(db_path: &str, db_passphrase: &str, ciphertext: &[u8]) -> bool {
    crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|store| store.channel_post_was_read(ciphertext))
}

/// An MLS post the fetch stored: the one kind of frame whose read it saves.
pub(crate) struct PostRead {
    group: String,
    ciphertext: Vec<u8>,
}

/// Save what the fetch read of the group state: only the posts it stored (HOL-SEC-249).
/// `mls` decrypted every frame to see what it was, so its state is dropped unsaved and
/// a copy fresh from disk reads the stored posts again and is saved. Any other frame's
/// message key stays unspent for the app, which reads the same ciphertext from the
/// channel's ring or its resumed session: no epoch moves and nothing is merged, so no
/// past epoch is kept either. A post's key is spent once its row is stored, as before.
pub(crate) fn save_posts_read(
    mls: &mut Option<MlsManager>,
    posts: &[PostRead],
    crypto_store: &CryptoStore,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(read) = mls.take() else { return };
    if posts.is_empty() {
        return;
    }
    let groups = read.group_ids();
    drop(read);
    let saved = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .and_then(|store| MlsManager::load_groups(&store, &groups));
    let mut saved = match saved {
        Ok(Some(saved)) => saved,
        Ok(None) => return,
        Err(e) => {
            hollow_log!("[HOLLOW-FETCH] Could not reload the MLS state to save the posts read: {e}");
            return;
        }
    };
    for post in posts {
        if let Err(e) = saved.decrypt(&post.group, &post.ciphertext) {
            hollow_log!("[HOLLOW-FETCH] A stored post did not read again in {}: {e}", post.group);
        }
    }
    persist_mls_state(&saved, crypto_store);
}

/// Whether a push wake's sender may be named in a content-free fallback banner.
/// Anyone who knows our device id can make the relay wake us, so an empty wake
/// from a stranger, a blocked or a revoked device shows nothing (K3). A channel
/// wake needs a member of that server, a DM wake a friend, one of our own
/// devices, or someone we share a server with. The trust sets must be warm.
pub(crate) fn push_sender_known(
    store: &crate::storage::MessageStore,
    local_master: &str,
    sender: &str,
    server_id: Option<&str>,
) -> bool {
    if crate::node::blocklist::is_blocked(sender) || crate::node::resolver::is_revoked(sender) {
        return false;
    }
    let master = crate::node::resolver::resolve(sender);
    let both_members = |json: &str| {
        serde_json::from_str::<crate::crdt::server_state::ServerState>(json).is_ok_and(|s| {
            !s.is_deleted() && s.members.contains_key(&master) && s.members.contains_key(local_master)
        })
    };
    if let Some(sid) = server_id {
        return store.load_server_state(sid).ok().flatten().is_some_and(|j| both_members(&j));
    }
    master == local_master
        || store.get_friend_status(&master).ok().flatten().as_deref() == Some("accepted")
        || store.load_all_servers().is_ok_and(|all| all.iter().any(|(_, j)| both_members(j)))
}

/// A new post this phone opened in a channel its stored state does not let it show: the
/// wake stays loud and hands nothing of the post over, not even which channel it is in.
/// Its author and the channel's level are judged here, where they are still known.
fn unplaced_post(
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: &str,
    sender_master: &str,
    mentions_me: bool,
    db_path: &str,
    db_passphrase: &str,
) -> Option<FetchedDm> {
    let level = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .map_or_else(|_| "all".to_string(), |store| channel_notification_level(&store, Some(state), server_id, channel_id));
    (banner_worthy(sender_master) && level_shows(&level, mentions_me))
        .then(|| FetchedDm::unread(sender_master, Some(server_id.to_string()), None))
}

/// A blocked member's post is stored like the live node stores it, where the UI
/// hides it, but it never becomes a banner.
fn banner_worthy(sender_master: &str) -> bool {
    !crate::node::blocklist::is_blocked(sender_master)
}

/// Our own reading of a fetched post: does it mention us. Judged against the co-member
/// names this phone holds, so a longer name it never learned leaves the mention standing.
fn fetched_post_mentions(
    state: &crate::crdt::server_state::ServerState,
    local_master: &str,
    text: &str,
    reply_to: Option<&str>,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    if reply_to.is_none() && !text.contains('@') {
        return false;
    }
    let store = crate::storage::MessageStore::open(db_path, db_passphrase).ok();
    let reply_author = reply_to.and_then(|m| store.as_ref()?.get_channel_message_sender(m));
    crate::node::mentions::PostMentions::read(state, text, reply_author, || {
        store.as_ref().and_then(|s| s.profile_display_names().ok()).unwrap_or_default()
    })
    .include(local_master)
}

/// The channel wake's banners follow OUR per-channel level, judged on the
/// decrypted posts: "nothing" drops a channel, "mentions" keeps only posts that
/// mention us. The relay's mention flag decided only whether to wake us.
fn filter_by_notification_level(
    messages: Vec<FetchedDm>,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<FetchedDm> {
    // Unjudged, everything shows: dropping it would read as nothing new.
    let Ok(store) = crate::storage::MessageStore::open(db_path, db_passphrase) else {
        return messages;
    };
    let mut states: std::collections::HashMap<String, Option<crate::crdt::server_state::ServerState>> = std::collections::HashMap::new();
    let mut levels: std::collections::HashMap<(String, String), String> = std::collections::HashMap::new();
    messages
        .into_iter()
        .filter(|m| {
            let (Some(sid), Some(cid)) = (&m.server_id, &m.channel_id) else { return true };
            let level = levels
                .entry((sid.clone(), cid.clone()))
                .or_insert_with(|| {
                    let state = states.entry(sid.clone()).or_insert_with(|| {
                        store.load_server_state(sid).ok().flatten().and_then(|json| serde_json::from_str(&json).ok())
                    });
                    channel_notification_level(&store, state.as_ref(), sid, cid)
                });
            // What could not be read may mention us.
            level_shows(level, m.mentions_me || m.unread)
        })
        .collect()
}

/// Whether a channel set to `level` shows a post that mentions us, or may.
fn level_shows(level: &str, may_mention: bool) -> bool {
    match level {
        "nothing" => false,
        "mentions" => may_mention,
        _ => true,
    }
}

/// Effective local level: the channel's own setting, else the server's, else the
/// never-set default "mentions" (as Dart's `defaultServerLevel`; a stored "default"
/// means never set). A setting that will not read is "all": unjudged, everything
/// shows, since a filtered-out post reads as nothing new. A channel `state` marks NSFW and
/// this device hides is "nothing" whatever was chosen; the stored choice stays as it is, so
/// nothing of the hiding reaches the push filters the relay gets.
pub(crate) fn channel_notification_level(
    store: &crate::storage::MessageStore,
    state: Option<&crate::crdt::server_state::ServerState>,
    server_id: &str,
    channel_id: &str,
) -> String {
    let platform = super::age_gate::Platform::current();
    if state.is_some_and(|s| super::age_gate::channel_hidden_verdict(store, platform, s, channel_id) == Some(true)) {
        return "nothing".to_string();
    }
    let level = |key: String| -> Result<Option<String>, String> {
        Ok(store.load_setting(&key)?.filter(|v| v == "all" || v == "mentions" || v == "nothing"))
    };
    let chosen = level(format!("notif:{server_id}:{channel_id}")).and_then(|own| match own {
        Some(own) => Ok(Some(own)),
        None => level(format!("notif:{server_id}")),
    });
    match chosen {
        Ok(Some(level)) => level,
        Ok(None) => "mentions".to_string(),
        Err(_) => "all".to_string(),
    }
}

/// Whether this phone hides `server_id` as age-restricted; `Err` when what that needs
/// will not read.
fn wake_age_hidden(db_path: &str, db_passphrase: &str, server_id: &str) -> Result<bool, String> {
    let platform = super::age_gate::Platform::current();
    if platform == super::age_gate::Platform::Desktop {
        return Ok(false);
    }
    let store = crate::storage::MessageStore::open(db_path, db_passphrase)?;
    super::age_gate::server_hidden_verdict(&store, platform, server_id).ok_or_else(|| "the age gate is unreadable".to_owned())
}

/// Our stored view of a server (the fetch node runs no CRDT of its own): `Ok(None)` when
/// we hold none, `Err` when the store or the state will not read.
fn stored_server_state(
    db_path: &str,
    db_passphrase: &str,
    server_id: &str,
) -> Result<Option<crate::crdt::server_state::ServerState>, String> {
    let store = crate::storage::MessageStore::open(db_path, db_passphrase)?;
    let Some(json) = store.load_server_state(server_id)? else { return Ok(None) };
    serde_json::from_str(&json).map(Some).map_err(|e| format!("stored server state: {e}"))
}

/// Stored MLS bytes a channel wake loads at most: its server's group, then the groups of
/// the restricted channels this device may see, smallest first, while they fit. A post in
/// a channel left out reads as unread (the generic banner). Measured (x2-push), a load
/// costs 1.7 to 2.4 times its stored bytes in memory, and the iPhone extension dies at ~24 MB.
#[cfg(target_os = "ios")]
pub(crate) const WAKE_MLS_BYTES: usize = 4 << 20;
#[cfg(not(target_os = "ios"))]
pub(crate) const WAKE_MLS_BYTES: usize = 24 << 20;

/// A server's own group past this many stored bytes is not loaded at all: its posts read
/// as unread, where loading it would kill the iPhone extension. iOS: about 1.5k members;
/// measured (x2-push round 3) a group at the cap costs about 12 MB, 18 MB while a late
/// frame opens one of its past epochs, beside the extension's ~3 MB.
#[cfg(target_os = "ios")]
pub(crate) const WAKE_SERVER_MLS_BYTES: usize = 5 << 20;
#[cfg(not(target_os = "ios"))]
pub(crate) const WAKE_SERVER_MLS_BYTES: usize = 64 << 20;

/// The MLS state a channel wake reads `server_id`'s posts with, for both push processes
/// (Android's fetch and the iPhone extension): the server's group and, within the
/// budget, the own group of each channel the stored state restricts and lets
/// `local_master` see. A post anywhere else ends in the same nameless banner either way.
/// Whether a post read here may be shown is judged per post. `None` when this install
/// holds no MLS identity, or the server's group is too large to load here.
pub(crate) fn channel_wake_mls(
    store: &crate::storage::MessageStore,
    server_id: &str,
    local_master: &str,
) -> Result<Option<MlsManager>, String> {
    let mut seen = Vec::new();
    // A state that will not read leaves the server's group alone: a restricted channel's
    // posts are then unread, which still alerts.
    if let Ok(Some(json)) = store.load_server_state(server_id)
        && let Ok(state) = serde_json::from_str::<crate::crdt::server_state::ServerState>(&json)
    {
        seen = state
            .subgroup_channel_ids()
            .iter()
            .filter(|cid| state.can_see_channel(local_master, cid))
            .map(|cid| crate::crypto::subgroup_id(server_id, cid))
            .collect();
    }
    let Some(channels) = within_wake_budget(store, server_id, seen, WAKE_SERVER_MLS_BYTES, WAKE_MLS_BYTES) else {
        hollow_log!("[HOLLOW-FETCH] The server's MLS group is too large for a push fetch, its posts stay unread");
        return Ok(None);
    };
    MlsManager::load_groups(store, &[vec![server_id.to_string()], channels].concat())
}

/// The channel groups that fit in `budget` stored bytes beside `server_id`'s, smallest
/// first, never one this device does not hold; none when their sizes will not read.
/// `None` when the server's own group is past `server_cap`.
fn within_wake_budget(
    store: &crate::storage::MessageStore,
    server_id: &str,
    channel_groups: Vec<String>,
    server_cap: usize,
    budget: usize,
) -> Option<Vec<String>> {
    let mut all = channel_groups.clone();
    all.push(server_id.to_string());
    let Ok(bytes) = MlsManager::stored_group_bytes(store, &all) else { return Some(Vec::new()) };
    let mut used = bytes.get(server_id).copied().unwrap_or(0);
    if used > server_cap {
        return None;
    }
    let mut held: Vec<(usize, String)> =
        channel_groups.into_iter().filter_map(|g| bytes.get(&g).map(|&n| (n, g))).collect();
    held.sort();
    Some(
        held.into_iter()
            .take_while(|(n, _)| {
                used += n;
                used <= budget
            })
            .map(|(_, g)| g)
            .collect(),
    )
}

/// A direct frame in a channel wake that is not a post: the app gets it if it is durable
/// and from a member we have not blocked whose device no roster removed. Posts come
/// again from the channel's ring.
fn channel_wake_keeps(from: &str, payload: &str, wake: &mut Wake, db_path: &str, db_passphrase: &str) -> bool {
    let Ok(msg) = serde_json::from_str::<HavenMessage>(payload) else { return false };
    if matches!(msg, HavenMessage::MlsChannelMessage { .. })
        || !crate::node::fetch_keep::durable(&msg)
        || crate::node::blocklist::is_blocked(from)
        || crate::node::resolver::is_revoked(from)
    {
        return false;
    }
    wake.server_state(db_path, db_passphrase).is_some_and(|s| s.is_member(&crate::node::resolver::resolve(from)))
}

/// The live node's post gate (member, visibility, posting, mute, media-only, slow
/// mode) for a push-fetched channel post: true = drop.
#[allow(clippy::too_many_arguments)]
fn fetch_post_refused(
    state: &crate::crdt::server_state::ServerState,
    sender_master: &str,
    sid: &str,
    cid: &str,
    has_file: bool,
    post: &Post,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    // HOL-SEC-286: a server our kept leave waits on takes in nothing new.
    if crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|store| super::settled_out::leave_pending_in(&store, sid)) {
        hollow_log!("[HOLLOW-FETCH] DROPPED push channel post in {sid}/{cid}: our leave of the server waits for its restore");
        return true;
    }
    if let Some(reason) = crate::node::message_ops::live_channel_post_refusal(
        state, sender_master, cid, has_file, now_ms,
    ) {
        hollow_log!("[HOLLOW-FETCH] DROPPED push channel post from {sender_master} in {sid}/{cid}: {reason}");
        return true;
    }
    let slow = window_ms(state, sender_master, cid).is_some_and(|window| {
        crate::storage::MessageStore::open(db_path, db_passphrase)
            .is_ok_and(|store| pushed_too_soon(&store, sid, cid, sender_master, post, window))
    });
    if slow {
        hollow_log!("[HOLLOW-FETCH] DROPPED push slow-mode violation from {sender_master} in {cid}");
    }
    slow
}

/// True when a push-fetched channel message must NOT be stored: only a VERIFYING
/// signature is accepted, absent included (the 0.8.5 backfill rule).
///
/// Both sync and the app dedup by `message_id`, so an unchecked row would never
/// be re-verified. For MLS this is defence in depth behind group membership.
#[allow(clippy::too_many_arguments)]
fn fetch_channel_sig_rejected(
    sender_master: &str,
    sid: &str,
    cid: &str,
    ts: i64,
    text: &str,
    sig: Option<&str>,
    pk: Option<&str>,
    extras: &crate::node::crypto_handler::SignedExtras,
) -> bool {
    let mut pk_cache = PkCache::new();
    let verdict = check_backfill_signature(
        sender_master, "ch", &format!("{sid}:{cid}"),
        ts, None, extras, text, sig, pk, &mut pk_cache,
    );
    if !verdict.is_acceptable() {
        hollow_log!(
            "[HOLLOW-FETCH] REJECTED push channel message in {sid}/{cid} claiming sender {sender_master} — {}",
            verdict.reject_reason()
        );
        return true;
    }
    false
}

/// Insert a fetched channel message row, deduplicated by message_id: the same
/// message may arrive again via channel sync when the full app opens. The row keeps
/// `dev` only when it proves this post.
/// `order_us` is the SENDER's Lamport stamp, persisted faithfully because the v2
/// signature binds it; a local default would store a row that fails re-serving.
#[allow(clippy::too_many_arguments)]
fn insert_channel_row(
    db_path: &str,
    db_passphrase: &str,
    server_id: &str,
    channel_id: &str,
    sender: &str,
    text: &str,
    ts: i64,
    sig: Option<&str>,
    pk: Option<&str>,
    mid: Option<&str>,
    reply_to: Option<&str>,
    file_id: Option<&str>,
    order_us: Option<i64>,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    link_preview: Option<&LinkPreviewRef>,
    dev: Option<&crate::crdt::operations::DevProof>,
) -> Option<ChannelInsert> {
    let store = crate::storage::MessageStore::open(db_path, db_passphrase).ok()?;
    // History this device cleared shows no banner either.
    if store.channel_floor_refuses(server_id, channel_id, ts, mid) {
        return Some(ChannelInsert::Cleared);
    }
    {
        let exists = mid.map(|m| store.channel_message_exists(m)).unwrap_or(false);
        hollow_log!(
            "[HOLLOW-FETCH] insert channel msg {}/{} from={} mid={:?} exists={}",
            server_id, channel_id, sender, mid, exists
        );
        if !exists {
            let x = crate::node::crypto_handler::SignedExtras { mid, reply_to, file_id, order_us, lp_digest: None, album, blob_pin: v4.blob_pin, ext: v4.ext };
            let version = crate::node::post_proof::Version { sid: server_id, cid: channel_id, sender, ts, edited_at: None, text, x: &x };
            let proof = dev.filter(|dev| crate::node::post_proof::proven(Some(dev), &version).is_some());
            // One commit: a post never stands without its proof, and a wake pays one sync.
            let judged = store.in_one_write(|| {
                let judged = store.insert_channel_message_judged(
                    server_id, channel_id, sender, text, false, ts, sig, pk, mid,
                    reply_to, file_id, order_us, album, v4,
                )?;
                if let (ChannelInsert::Stored, Some(message_id)) = (judged, mid) {
                    if let Some(dev) = proof {
                        store.set_channel_post_proof(message_id, dev)?;
                    }
                    // Persist the preview too: dedup by mid means the full app never
                    // re-ingests this row, so a dropped card is lost forever.
                    if let Some(lp_json) = link_preview.and_then(|lp| serde_json::to_string(lp).ok()) {
                        store.update_channel_link_preview(message_id, &lp_json)?;
                    }
                }
                Ok(judged)
            });
            match judged {
                Ok(ChannelInsert::Refused) => return Some(ChannelInsert::Refused),
                // A full disk refuses nothing: shown as it was read, and kept by nobody.
                Err(_) => return None,
                Ok(ChannelInsert::Cleared) => return Some(ChannelInsert::Cleared),
                Ok(ChannelInsert::Stored) => return Some(ChannelInsert::Stored),
                Ok(ChannelInsert::Duplicate) => {}
            }
        }
    }
    let scope = crate::node::message_ops::RowScope::Channel { sid: server_id, cid: channel_id, signer: sender };
    Some(if crate::node::message_ops::held_copy_may_show(&store, &scope, mid) {
        ChannelInsert::Duplicate
    } else {
        ChannelInsert::Refused
    })
}

/// Attempt to decrypt a single incoming WS message as a DM.
#[allow(clippy::too_many_arguments)]
fn try_decrypt_dm(
    from: &str,
    data: &str,
    sealed_at: i64,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    db_path: &str,
    db_passphrase: &str,
    local_peer_id: &str,
    // OUR master id — the recipient half of the DM signing context. `local_peer_id`
    // is THIS device (used only for the own-sibling self-check); the signature is
    // over the master, so the two are distinct on a linked device.
    local_master: &str,
) -> (Option<FetchedDm>, Keep, bool) {
    let haven: HavenMessage = match serde_json::from_str(data) {
        Ok(h) => h,
        Err(e) => {
            hollow_log!("[HOLLOW-FETCH] Buffered DM frame from {from} ({} B) failed HavenMessage parse — dropped: {e}", data.len());
            return (None, Keep::No, false);
        }
    };
    let raw = if crate::node::fetch_keep::durable(&haven) && !crate::node::resolver::is_revoked(from) { Keep::Raw } else { Keep::No };

    // PHANTOM-CHAT GUARD, as live: a device removed (a DM earlier in this fetch may have
    // carried its removal) gets nothing decrypted, stored, shown or kept. Its roster
    // statements still count: they verify alone.
    if crate::node::resolver::is_revoked(from) && !matches!(haven, HavenMessage::RosterNotice { .. }) {
        hollow_log!("[HOLLOW-REVOKE] Fetch dropped a frame from removed device {from}");
        return (None, Keep::No, false);
    }

    // DEFENSE: never process an envelope from OUR OWN identity (a sibling
    // self-echo). This inserter hardcodes `is_mine=false` and files under
    // `resolve(from)`, so the row would land in the wrong thread and the
    // mid-keyed dedup would then block the correct copy from ever landing.
    if crate::node::resolver::same_identity(from, local_peer_id) {
        hollow_log!("[HOLLOW-FETCH] Skipping own-sibling envelope from {from}");
        return (None, raw, false);
    }

    // Olm decrypt is keyed by the SENDER DEVICE id, since sessions are
    // per-device, but rows and the surfaced conversation key on the MASTER, so a
    // multi-device sender's messages land in the one thread.
    let convo = crate::node::resolver::resolve(from);

    // BLOCK GUARD: relay-buffered replays from a blocked identity are dropped
    // exactly like live traffic.
    if crate::node::blocklist::is_blocked(from) {
        return (None, Keep::No, false);
    }
    match haven {
        HavenMessage::Encrypted {
            message_type,
            body,
            identity_key,
            identity_sig,
            identity_pk,
        } => {
            let ciphertext = match OlmManager::decode_base64(&body) {
                Ok(b) => b,
                Err(e) => {
                    hollow_log!("[HOLLOW-FETCH] Encrypted body from {from}: base64 decode failed — dropped: {e}");
                    return (None, Keep::No, false);
                }
            };

            // Unread here, its key is unspent: the app's own session judges it.
            let (plaintext, new_session) = match olm_decrypt_payload(
                from, message_type, identity_key.as_deref(),
                identity_sig.as_deref(), identity_pk.as_deref(),
                &ciphertext, olm, local_peer_id,
            ) {
                Ok(opened) => opened,
                Err(Unread::Refused) => return (None, Keep::No, false),
                // At or before this device's read mark it is a replay (AR-19), nothing new.
                Err(Unread::Failed) if olm.read_past(from, sealed_at) || olm.already_decrypted(from, &ciphertext) => {
                    return (None, Keep::Raw, false);
                }
                Err(Unread::Failed) => return (None, Keep::Unread, false),
            };
            // The app loads this session later and never sees the PreKey, so the
            // key-change notice is recorded here or not at all.
            if let (0, Some(key), Ok(store)) = (
                message_type,
                identity_key.as_deref(),
                crate::storage::MessageStore::open(db_path, db_passphrase),
            ) {
                crate::node::security_alerts::pin_olm_identity_key(&store, local_master, &convo, from, key);
            }

            let text = String::from_utf8_lossy(&plaintext).to_string();
            let envelope = serde_json::from_str::<MessageEnvelope>(&text);
            // Anything acted on however late that the fetch does not show goes to the app
            // with the plaintext; the live-only would be stale by the time it replays.
            let lasting = envelope.as_ref().is_ok_and(|env| !env.live_only());
            let shown = match envelope {
                Ok(MessageEnvelope::DirectMessage { inner }) => {
                    handle_direct_message(from, &convo, local_master, local_peer_id, *inner, db_path, db_passphrase)
                }
                Ok(MessageEnvelope::EditMessage { mid, text: new_text, ts, sig, pk, .. }) => {
                    handle_edit_message(&convo, local_master, mid, new_text, ts, sig, pk, db_path, db_passphrase)
                }
                Ok(MessageEnvelope::LinkPreviewSet { mid, lp, ts, sig, pk, sid, .. })
                    if sid.is_none() =>
                {
                    handle_link_preview_set(
                        &convo, local_master, mid, lp, ts, sig, pk, sealed_at, db_path, db_passphrase,
                    )
                }
                // A DM header with a blob ref: a card the fetch landed (an offline image) binds
                // its ref here through the live gate, against the sealed sender device; a header
                // it did not land is kept for the app, whose live arm lands and binds it
                // (HOL-SEC-244 replay). A shown or refused header is never kept: its inline
                // bytes would fill the sender's share of the DM budget.
                Ok(MessageEnvelope::FileHeader { inner }) if inner.sid.is_none() && inner.blob.is_some() => 'blob: {
                    let passes = crate::storage::MessageStore::lease(db_path, db_passphrase)
                        .is_ok_and(|store| !file_header_refused_in_fetch(&convo, local_master, &inner, &store));
                    if !passes {
                        break 'blob None;
                    }
                    let (fid, size, blob) = (inner.fid.clone(), inner.size, inner.blob.clone());
                    let shown = handle_file_header(&convo, local_master, *inner, db_path, db_passphrase);
                    let landed = crate::storage::MessageStore::lease(db_path, db_passphrase)
                        .ok()
                        .filter(|store| store.get_file_metadata(&fid).ok().flatten().is_some());
                    let Some(store) = landed else {
                        return (shown, Keep::Opened { body, plaintext }, new_session);
                    };
                    crate::node::blob_ref::ingest_header(&store, local_master, from, &fid, None, size, &blob, true);
                    shown
                }
                Ok(MessageEnvelope::FileHeader { inner }) => {
                    handle_file_header(&convo, local_master, *inner, db_path, db_passphrase)
                }
                // A roster trade the app would answer (AR-29): its key is spent here, so
                // keep what verifies and leave the answer to the app.
                Ok(MessageEnvelope::Carried { msg, .. }) if matches!(*msg, HavenMessage::RosterSync { .. }) => {
                    if let HavenMessage::RosterSync { roster, reply, .. } = *msg {
                        persist_olm_read(olm, crypto_store, from, sealed_at);
                        crate::node::roster_reach::fetch_roster(
                            db_path, db_passphrase, local_master, local_peer_id, from, roster, reply,
                        );
                    }
                    None
                }
                // The relay hands the fetch this room's buffer once: a storage node offer or
                // choice it dropped would never reach the app (F1). Kept through the app's own
                // gates; the app answers at its next start.
                Ok(MessageEnvelope::Carried { msg, at_ms })
                    if matches!(*msg, HavenMessage::NodeOffer { .. } | HavenMessage::NodeChoice { .. }) =>
                {
                    persist_olm_read(olm, crypto_store, from, sealed_at);
                    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
                        crate::node::node_offer_wire::fetch_keep(&store, local_master, from, &msg, at_ms.min(sealed_at));
                    }
                    None
                }
                // A newer sender's new kind may be a message this build cannot show.
                Err(e) => {
                    hollow_log!("[HOLLOW-FETCH] Decrypted envelope from {from} failed MessageEnvelope parse ({} B), left unread: {e}", text.len());
                    Some(FetchedDm::unread(&convo, None, None))
                }
                Ok(_) => return (None, if lasting { Keep::Opened { body, plaintext } } else { Keep::No }, new_session),
            };
            (shown, Keep::No, new_session)
        }
        HavenMessage::RosterNotice { roster } => {
            crate::node::roster_reach::fetch_roster(
                db_path, db_passphrase, local_master, local_peer_id, from, roster, false,
            );
            (None, Keep::No, false)
        }
        _ => (None, raw, false),
    }
}

/// Why an Olm body went unread in the fetch.
enum Unread {
    /// What the app refuses too: no identity key, or one its device did not sign.
    Refused,
    /// No session of ours opened it, and its key is still unspent.
    Failed,
}

/// Decrypt an Olm-encrypted DM body. Sessions are keyed by the SENDER DEVICE
/// id (`from`). Says why (logged) when it reads nothing; with the plaintext, whether a
/// PreKey made or switched the session, which the caller saves once it kept the frame.
#[allow(clippy::too_many_arguments)]
fn olm_decrypt_payload(
    from: &str,
    message_type: usize,
    identity_key: Option<&str>,
    identity_sig: Option<&str>,
    identity_pk: Option<&str>,
    ciphertext: &[u8],
    olm: &mut OlmManager,
    local_device: &str,
) -> Result<(Vec<u8>, bool), Unread> {
    if message_type == 0 {
        // PreKeyMessage
        let their_identity = match identity_key {
            Some(k) => k,
            None => {
                hollow_log!("[HOLLOW-FETCH] PreKey from {from} missing identity_key — dropped");
                return Err(Unread::Refused);
            }
        };
        // Same gate as the live node, and here it matters twice: a session built
        // in this isolate is persisted and loaded by the app afterwards.
        if !crate::node::crypto_handler::verify_olm_identity(from, their_identity, identity_sig, identity_pk) {
            hollow_log!("[HOLLOW-SECURITY] REJECTED PreKey from {from} in fetch: identity key not signed by that device");
            return Err(Unread::Refused);
        }
        match olm.open_prekey(from, their_identity, ciphertext, local_device) {
            Ok(opened) => Ok((opened.plaintext, opened.created || opened.switched)),
            Err(e) => {
                hollow_log!("[HOLLOW-FETCH] PreKey from {from} undecryptable: {e}");
                Err(Unread::Failed)
            }
        }
    } else {
        match olm.decrypt(from, message_type, ciphertext) {
            Ok(opened) => Ok((opened.plaintext, false)),
            Err(e) => {
                hollow_log!("[HOLLOW-FETCH] Decrypt failed for {from}: {e}");
                Err(Unread::Failed)
            }
        }
    }
}

/// True when an unverified signature on a push-fetched DM (or edit) must be
/// rejected: `Valid` or the row is not stored, absent included (0.8.5).
///
/// Inbound-only, since own-sibling echoes are dropped in `try_decrypt_dm`, so
/// the signer is always the friend's MASTER. The DM is Olm-authenticated
/// already; this is defence in depth and keeps push consistent with live.
#[allow(clippy::too_many_arguments)]
fn fetch_dm_sig_rejected(
    convo: &str,
    local_master: &str,
    ts: i64,
    text: &str,
    sig: Option<&str>,
    pk: Option<&str>,
    extras: &crate::node::crypto_handler::SignedExtras,
) -> bool {
    let mut pk_cache = PkCache::new();
    // ts already IS the edit timestamp for an edit envelope (the send side signs
    // over it), so edited_at stays None and the payload uses ts directly.
    let verdict = check_backfill_signature(
        convo, "dm", local_master, ts, None, extras, text, sig, pk, &mut pk_cache,
    );
    if !verdict.is_acceptable() {
        hollow_log!(
            "[HOLLOW-FETCH] REJECTED push DM from {convo} — {} (ts={ts})",
            verdict.reject_reason()
        );
        return true;
    }
    false
}

/// Handle a decrypted DirectMessage envelope: persist the row (dedup by
/// message_id) and surface it for the notification.
fn handle_direct_message(
    from: &str,
    convo: &str,
    local_master: &str,
    local_peer_id: &str,
    inner: DirectMessagePayload,
    db_path: &str,
    db_passphrase: &str,
) -> Option<FetchedDm> {
    let DirectMessagePayload {
        text: msg_text,
        ts,
        mid,
        reply_to,
        file_id,
        sig,
        pk,
        link_preview,
        order_us,
        album,
        rd,
        blob_pin,
        msg_ext,
        ..
    } = inner;

    // The v2 extras come from the wire fields persisted below.
    let lp_digest = link_preview.as_ref()
        .map(crate::node::crypto_handler::link_preview_digest);
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: mid.as_deref(),
        reply_to: reply_to.as_deref(),
        file_id: file_id.as_deref(),
        order_us,
        lp_digest: lp_digest.as_deref(),
        album: album.as_deref(), blob_pin: blob_pin.as_deref().map(String::as_str), ext: msg_ext.as_deref(),
    };
    // HOL-SEC-253: a DM is kept only under a well-formed id, before any write.
    if !crate::storage::messages::is_row_message_id(mid.as_deref()) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED a fetched DM from {convo}: no well-formed message id");
        return None;
    }
    if fetch_dm_sig_rejected(convo, local_master, ts, &msg_text, sig.as_deref(), pk.as_deref(), &extras) {
        return None;
    }
    if crate::node::mid_commit::live_legacy_held_back(mid.as_deref(), local_master, || {
        crate::storage::MessageStore::lease(db_path, db_passphrase)
            .is_ok_and(|s| mid.as_deref().is_some_and(|m| s.dm_message_exists(m)))
    }) {
        return None;
    }

    let fresh = crate::storage::MessageStore::open(db_path, db_passphrase)
        .is_ok_and(|store| crate::node::roster_reach::first_signed_copy(&store, mid.as_deref()));
    let persisted = persist_direct_message(
        local_master, from, convo, &msg_text, ts, mid.as_deref(), reply_to.as_deref(), file_id.as_deref(),
        order_us, album.as_deref(), crate::storage::messages::RowV4::of(&extras), sig.as_deref(), pk.as_deref(), link_preview.as_ref(),
        db_path, db_passphrase,
    );
    if fresh && let Ok(store) = crate::storage::MessageStore::open(db_path, db_passphrase) {
        // The carried removals land first, so the digests below are judged after them.
        crate::node::roster_reach::fetch_carried(
            &store, db_path, db_passphrase, local_master, local_peer_id, from, convo, rd.as_ref(),
        );
        crate::node::roster_reach::fetch_on_dm(&store, local_master, from, convo, ts, rd.as_ref());
    }
    if persisted == Persisted::Refused {
        return None;
    }

    Some(FetchedDm {
        from_peer: convo.to_string(),
        text: msg_text,
        timestamp: ts,
        message_id: mid.unwrap_or_default(),
        image_path: None,
        server_id: None,
        channel_id: None,
        mentions_me: false,
        held: persisted == Persisted::Held,
        unread: false,
    })
}

/// What [`persist_direct_message`] did with a fetched DM copy.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Persisted {
    /// Not the message this device holds under that id, or the store failed.
    Refused,
    /// The first copy here: a new row.
    New,
    /// The row was already here, and this copy is that message.
    Held,
}

/// Persist to DB so the full node does not re-fetch. Dedup by message_id (a
/// replayed buffered message may also be pulled later by DM-sync): a copy of a
/// row already here only completes it (a caption over its image's sentinel).
#[allow(clippy::too_many_arguments)]
fn persist_direct_message(
    local_master: &str,
    from: &str,
    convo: &str,
    msg_text: &str,
    ts: i64,
    mid: Option<&str>,
    reply_to: Option<&str>,
    file_id: Option<&str>,
    // The SENDER's Lamport stamp from the wire — persisted faithfully because
    // the v2 signature binds it (a ts*1000 default would wedge later re-serves).
    order_us: Option<i64>,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    sig: Option<&str>,
    pk: Option<&str>,
    link_preview: Option<&LinkPreviewRef>,
    db_path: &str,
    db_passphrase: &str,
) -> Persisted {
    let mut persisted = Persisted::Refused;
    if let Ok(store) =
        crate::storage::MessageStore::open(db_path, db_passphrase)
    {
        let scope = crate::node::message_ops::RowScope::Dm { convo, is_mine: false };
        let already_exists = mid
            .map(|m| store.dm_message_exists(m))
            .unwrap_or(false);
        hollow_log!(
            "[HOLLOW-FETCH] insert DM from={} convo={} mid={:?} ts={} exists={} text_len={}",
            from, convo, mid, ts, already_exists, msg_text.len()
        );
        // A copy of a held id counts only when the held row is this message (HOL-SEC-300).
        let held = || if crate::node::message_ops::held_copy_may_show(&store, &scope, mid) { Persisted::Held } else { Persisted::Refused };
        persisted = if already_exists {
            held()
        } else {
            let landed = store.in_one_write(|| {
                let row = store.insert_dm(local_master, convo, msg_text, false, ts, sig, pk, mid, reply_to, file_id, order_us, album, v4)?;
                if row > 0
                    && let (Some(lp), Some(message_id)) = (link_preview, mid)
                    && let Ok(lp_json) = serde_json::to_string(lp)
                {
                    store.update_link_preview(message_id, &lp_json)?;
                }
                Ok(row)
            });
            match landed {
                Ok(0) => held(),
                Ok(_) => Persisted::New,
                Err(_) => Persisted::Refused,
            }
        };
        if persisted == Persisted::Refused {
            crate::node::mid_commit::note_refused_copy(convo, mid.unwrap_or_default(), "not the message this device holds under that id");
            return persisted;
        }
        if already_exists && !msg_text.starts_with("[file:") {
            // Row already exists: the inlined-image FileHeader for this mid won
            // the INSERT OR IGNORE and stored an unsigned "[file:<id>]" sentinel.
            // This is the real CAPTION, so promote the sentinel text AND its
            // sig/pk, or the captioned image renders as "Unsigned". Only the
            // sender's own row, and only one holding every other field the caption
            // signs, at the date it signs: the signature says nothing about anyone
            // else's or another version.
            let copy = crate::node::crypto_handler::SignedExtras {
                mid, reply_to, file_id, order_us, lp_digest: None, album, blob_pin: v4.blob_pin, ext: v4.ext,
            };
            if let Some(message_id) = mid.filter(|m| {
                crate::node::message_ops::change_may_touch_row(&store, &scope, Some(m))
                    && store.get_dm_message_sig_row(m).is_some_and(|row| {
                        crate::node::message_ops::dm_copy_names_row(&copy, &row)
                            && crate::node::message_ops::row_signed_at(&row) == ts
                    })
            }) {
                let _ = store.promote_file_sentinel_to_caption(
                    message_id,
                    msg_text,
                    sig,
                    pk,
                );
            }
        }
    }
    persisted
}

/// Apply a late link preview (#45) while the app is backgrounded.
///
/// The fetch node has to handle this or the card is lost for good: preview bytes
/// never ride sync backfill, only `lp_digest` does. Returns `None`, because a
/// card landing on a message the user already has is not a new notification.
#[allow(clippy::too_many_arguments)]
fn handle_link_preview_set(
    convo: &str,
    local_master: &str,
    mid: String,
    lp: Option<Box<crate::node::LinkPreviewRef>>,
    _wire_ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sealed_at: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Option<FetchedDm> {
    let store = crate::storage::MessageStore::open(db_path, db_passphrase).ok()?;
    // Only the sender's own message in its conversation with us can gain a card
    // here; own-sibling envelopes never reach this node.
    crate::node::message_ops::live_dm_change(&store, &mid, convo, local_master)?;
    let row = store.get_dm_message_sig_row(&mid)?;

    // Same gate as the live path: verify over OUR row's text, extras and date with
    // the NEW digest, and reject rather than log.
    let lp_digest = lp.as_deref().map(crate::node::crypto_handler::link_preview_digest);
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(&mid),
        reply_to: row.reply_to_mid.as_deref(),
        file_id: row.file_id.as_deref(),
        order_us: row.order_us,
        lp_digest: lp_digest.as_deref(),
        album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
    };
    if fetch_dm_sig_rejected(
        convo, local_master, crate::node::message_ops::row_signed_at(&row), &row.text, sig.as_deref(), pk.as_deref(), &extras,
    ) {
        return None;
    }

    let lp_json = lp.as_deref().and_then(|c| serde_json::to_string(c).ok());
    let applied = store
        .update_link_preview_and_sig(&mid, lp_json.as_deref(), sig.as_deref(), pk.as_deref(), Some(sealed_at), crate::storage::messages::StampLimit::stored_now())
        .unwrap_or(false);
    hollow_log!("[HOLLOW-FETCH] link preview mid={mid} applied={applied}");
    None
}

/// Handle a decrypted EditMessage envelope. An edit to an offline peer is
/// buffered and pushed too; applying it by message_id keeps the DB consistent
/// with the sender and stops the edit appearing as a second message later.
#[allow(clippy::too_many_arguments)]
fn handle_edit_message(
    convo: &str,
    local_master: &str,
    mid: String,
    new_text: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<FetchedDm> {
    // Only the sender's own message in its conversation with us; an edit that
    // arrives before its original is left to DM-sync, matching the live handler.
    let store = crate::storage::MessageStore::open(db_path, db_passphrase).ok()?;
    crate::node::message_ops::live_dm_change(&store, &mid, convo, local_master)?;
    // Reject a tampered edit before it overwrites the stored row. The v2 edit
    // signature binds the ORIGINAL row's structural fields, so they are
    // reconstructed from our stored row.
    let row_extras = store.get_dm_message_sig_row(&mid);
    let lp_digest = row_extras.as_ref()
        .and_then(|r| r.link_preview.as_ref())
        .map(crate::node::crypto_handler::link_preview_digest);
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(&mid),
        reply_to: row_extras.as_ref().and_then(|r| r.reply_to_mid.as_deref()),
        file_id: row_extras.as_ref().and_then(|r| r.file_id.as_deref()),
        order_us: row_extras.as_ref().and_then(|r| r.order_us),
        lp_digest: lp_digest.as_deref(),
        album: row_extras.as_ref().and_then(|r| r.album_id.as_deref()),
        blob_pin: row_extras.as_ref().and_then(|r| r.blob_pin.as_deref()),
        ext: row_extras.as_ref().and_then(|r| r.ext.as_ref()),
    };
    if fetch_dm_sig_rejected(convo, local_master, ts, &new_text, sig.as_deref(), pk.as_deref(), &extras) {
        return None;
    }
    let applied = store
        .edit_dm_message(&mid, &new_text, ts, sig.as_deref(), pk.as_deref(), crate::storage::messages::StampLimit::stored_now())
        .unwrap_or(false);
    hollow_log!(
        "[HOLLOW-FETCH] edit DM mid={mid} ts={ts} applied={applied} text_len={}",
        new_text.len()
    );
    if !applied {
        // Same text as the row (a drained edit): the badge shows, on that row only.
        crate::node::message_ops::stamp_same_words_dm_edit(&store, &mid, ts, sig.as_deref(), crate::storage::messages::StampLimit::stored_now());
    }
    Some(FetchedDm {
        from_peer: convo.to_string(),
        text: new_text,
        timestamp: ts,
        message_id: mid,
        image_path: None,
        server_id: None,
        channel_id: None,
        mentions_me: false,
        held: false,
        unread: false,
    })
}

/// The live header gate: a DM header only, within the size limit (an unasked node-backed card
/// past it), from the owner of any card we already hold, as its file id commits and naming a
/// message of this conversation. Logs why when it refuses.
fn file_header_refused_in_fetch(convo: &str, local_master: &str, p: &FileHeaderPayload, store: &crate::storage::MessageStore) -> bool {
    if p.sid.is_some() {
        return true;
    }
    if let Some(reason) = crate::node::file_handler::header_size_refused(
        &std::collections::HashMap::new(), None, p.size,
        crate::node::blob_ref::node_backed(&p.blob, p.sid.as_deref(), p.size),
        p.inline_bytes.as_ref().map_or(0, String::len), false,
    ) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED FileHeader for {} from {convo} in fetch (size {}): {reason}", p.fid, p.size);
        return true;
    }
    if let Some(reason) = crate::node::file_handler::file_header_refused(
        store, &std::collections::HashMap::new(), &p.fid, None, None, convo, false,
    ).or_else(|| crate::node::file_commit::header_claim_refused(
        &p.fid, p.author.as_deref(), p.mid.as_deref(), p.size, p.sha256.as_deref(),
        &p.name, &p.ext, p.vthumb.as_ref(), convo, false,
    )).or_else(|| {
        let card_author = crate::node::file_commit::header_card_author(&p.fid, p.author.as_deref(), convo);
        let context = crate::node::file_commit::header_card_context(None, None, &card_author, local_master);
        crate::node::file_commit::card_mid_refused(p.mid.as_deref(), &card_author, context.as_deref())
    }) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED FileHeader for {} from {convo} in fetch: {reason}", p.fid);
        return true;
    }
    false
}

/// Handle a decrypted FileHeader envelope. An offline image DM inlines its
/// AES-encrypted bytes here, so decrypting and writing them with COMPLETE
/// metadata is what makes the message render as a real image with no live
/// stream. Returns None: the FileHeader is not itself notifiable, its companion
/// text DM under the same mid is.
fn handle_file_header(
    convo: &str,
    local_master: &str,
    p: FileHeaderPayload,
    db_path: &str,
    db_passphrase: &str,
) -> Option<FetchedDm> {
    let held;
    {
        let store = crate::storage::MessageStore::open(db_path, db_passphrase).ok()?;
        if file_header_refused_in_fetch(convo, local_master, &p, &store) || crate::node::file_handler::file_bytes_on_disk(&store, &p.fid) {
            return None;
        }
        held = p.mid.as_deref().is_some_and(|m| store.dm_message_exists(m));
    }
    if p.inline_bytes.is_some() && p.aes_key.is_some() && p.aes_nonce.is_some() {
        // AUTO-DOWNLOAD GATE (#41): honour the same config as the live node.
        // Gated keeps the sentinel row and metadata, so the card renders with a
        // manual Download button, but never writes the bytes.
        let auto_ok = crate::node::file_handler::auto_download_allows(
            p.size, &p.name, &p.ext, &format!("dm:{convo}"), p.voice,
        );
        if !auto_ok {
            let msg_text = format!("[file:{}]", p.fid);
            persist_inline_image(convo, local_master, &p, &msg_text, db_path, db_passphrase);
            hollow_log!(
                "[HOLLOW-FETCH] Auto-download gate dropped inline image bytes for {} (dm:{convo}) — message kept",
                p.fid
            );
            return Some(FetchedDm {
                from_peer: convo.to_string(),
                text: msg_text,
                timestamp: p.ts,
                message_id: p.mid.clone().unwrap_or_default(),
                image_path: None,
                server_id: None,
                channel_id: None,
                mentions_me: false,
                held,
                unread: false,
            });
        }
    }
    if let (Some(b64), Some(key_hex), Some(nonce_hex)) =
        (p.inline_bytes.as_ref(), p.aes_key.as_ref(), p.aes_nonce.as_ref())
    {
        let decoded = decrypt_inline_image(b64, key_hex, nonce_hex);
        // SECURITY (FILE-1): the path below is built from two raw wire strings,
        // and an absolute `fid` makes `Path::join` discard the base directory. A
        // header whose id or extension is not the shape we mint writes nothing.
        if !crate::node::file_transfer::is_wire_file_id(&p.fid)
            || !crate::node::file_transfer::is_wire_ext(&p.ext)
        {
            hollow_log!(
                "[HOLLOW-SECURITY] REJECTED inline FileHeader from {convo}: bad file id or extension"
            );
            return None;
        }
        if let Some(plaintext) = decoded {
            // The companion text DM is sent through a room lookup that fails for an
            // OFFLINE peer, so the fetch often gets ONLY this FileHeader. Insert the
            // MESSAGE row here (INSERT OR IGNORE) or the image lands on disk with
            // nothing referencing it; the card goes first so the bytes are judged by it.
            let msg_text = format!("[file:{}]", p.fid);
            persist_inline_image(convo, local_master, &p, &msg_text, db_path, db_passphrase);
            let refusal = match crate::storage::MessageStore::open(db_path, db_passphrase) {
                Ok(store) => crate::node::file_commit::completion_refused(&store, &p.fid, &plaintext),
                Err(_) => Some("the store could not be opened"),
            };
            if let Some(reason) = refusal {
                hollow_log!("[HOLLOW-SECURITY] REJECTED inline bytes for {} from {convo} in fetch: {reason}", p.fid);
                return None;
            }
            let files_dir = crate::node::file_transfer::files_dir();
            let _ = std::fs::create_dir_all(&files_dir);
            let disk_path = crate::node::file_transfer::final_file_path(&p.fid, &p.ext);
            if crate::node::at_rest::write_all(&disk_path, &plaintext).is_ok() {
                let disk_str = disk_path.to_string_lossy().to_string();
                if let Ok(store) = crate::storage::MessageStore::open(db_path, db_passphrase) {
                    let _ = store.mark_file_complete(&p.fid, &disk_str);
                }
                hollow_log!(
                    "[HOLLOW-FETCH] wrote inline image {} ({} bytes) -> {}",
                    p.fid, plaintext.len(), crate::log::redact_file(&disk_str)
                );
                // A REAL image message: run_fetch keeps it and merges the
                // image_path onto the companion text DM by mid.
                return Some(FetchedDm {
                    from_peer: convo.to_string(),
                    text: msg_text,
                    timestamp: p.ts,
                    message_id: p.mid.clone().unwrap_or_default(),
                    image_path: Some(disk_str),
                    server_id: None,
                    channel_id: None,
                    mentions_me: false,
                    held,
                    unread: false,
                });
            }
        }
    }
    // A file seen only by its header (no inline bytes, or bytes that did not open).
    (!held).then(|| FetchedDm::unread(convo, None, None).named(p.mid.as_deref()))
}

/// Load the auto-download config from the persisted settings table so the fetch
/// node's gate matches the live node's (#41). Absent or malformed settings fall
/// back to the same defaults the Dart providers use.
fn load_auto_download_conf_from_settings(db_path: &str, db_passphrase: &str) {
    let Ok(store) = crate::storage::MessageStore::open(db_path, db_passphrase) else {
        return;
    };
    let stored = store.load_setting("auto_download_threshold_mb").ok().flatten();
    let threshold = crate::node::file_handler::auto_download_mb_from_setting(stored.as_deref());
    let overrides = store
        .load_setting("auto_download_overrides")
        .ok()
        .flatten()
        .and_then(|s| serde_json::from_str::<std::collections::HashMap<String, bool>>(&s).ok())
        .unwrap_or_default();
    hollow_log!(
        "[HOLLOW-FETCH] Auto-download config loaded: {threshold} MB, {} override(s)",
        overrides.len()
    );
    crate::node::file_handler::set_auto_download_conf(threshold, overrides);
}

/// Base64-decode + AES-decrypt the inlined image bytes from a FileHeader.
fn decrypt_inline_image(b64: &str, key_hex: &str, nonce_hex: &str) -> Option<Vec<u8>> {
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .ok()
        .and_then(|ct| {
            let key = hex::decode(key_hex).ok()?;
            let nonce = hex::decode(nonce_hex).ok()?;
            if key.len() != 32 || nonce.len() != 12 {
                return None;
            }
            let mut k = [0u8; 32];
            let mut n = [0u8; 12];
            k.copy_from_slice(&key);
            n.copy_from_slice(&nonce);
            crate::vault::pipeline::aes_decrypt(&ct, &k, &n).ok()
        })
}

/// Persist the message row + file metadata for an inlined image FileHeader. The
/// bytes are the caller's: gated ones never land, others only past the file's gate.
fn persist_inline_image(
    convo: &str,
    local_master: &str,
    p: &FileHeaderPayload,
    msg_text: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if let Ok(store) =
        crate::storage::MessageStore::open(db_path, db_passphrase)
    {
        // SECURITY (backfill rule, 0.8.5): the header's sig is the MESSAGE
        // signature over the sentinel text, so the row is stored ONLY when it
        // VERIFIES. A CAPTIONED image's header legitimately fails here and its
        // companion caption DM creates the row. `order_us` from the header.
        let extras = crate::node::crypto_handler::SignedExtras {
            mid: p.mid.as_deref(),
            reply_to: None,
            file_id: Some(&p.fid),
            order_us: p.order_us,
            lp_digest: None,
            album: p.album.as_deref(), blob_pin: p.blob_pin.as_deref().map(String::as_str), ext: p.msg_ext.as_deref(),
        };
        let sentinel_sig_ok = check_backfill_signature(
            convo, "dm", local_master, p.ts, None, &extras, msg_text,
            p.sig.as_deref(), p.pk.as_deref(), &mut PkCache::new(),
        ).is_acceptable();
        if sentinel_sig_ok
            && crate::storage::messages::is_row_message_id(p.mid.as_deref())
            && !crate::node::mid_commit::live_legacy_held_back(p.mid.as_deref(), local_master, || false)
            && !p.mid.as_deref()
                .map(|m| store.dm_message_exists(m))
                .unwrap_or(false)
        {
            let _ = store.insert_dm(
                local_master, convo, msg_text, false, p.ts,
                p.sig.as_deref(), p.pk.as_deref(),
                p.mid.as_deref(), None, Some(&p.fid), p.order_us, p.album.as_deref(), crate::storage::messages::RowV4::of(&extras),
            );
        }
        // context_id + sender_id key on the MASTER so the file lands under the
        // same thread as its message row. Owner guard (0.8.5), see
        // `file_handler::file_meta_write_allowed`.
        if crate::node::file_handler::file_meta_write_allowed(&store, &p.fid, convo) {
            let thumb =
                crate::node::file_handler::accept_header_thumb(p.thumb.clone(), p.img, &p.mime);
            let _ = store.insert_file_metadata(
                &p.fid, &p.name, &p.ext, &p.mime,
                p.size, 0, p.img, p.w, p.h,
                p.mid.as_deref(), "dm", convo,
                convo, false, p.ts,
                p.vthumb.as_ref(), thumb.as_deref(), p.sha256.as_deref(),
            );
        }
    }
}

/// The push fetch node's own frame readers (fuzzing and its replay tests).
#[cfg(any(fuzzing, test))]
pub(crate) fn fuzz_frames(body: &[u8]) {
    let _ = split_relay_frame(body, false);
    let _ = split_relay_frame(body, true);
    handle_text_frame(&String::from_utf8_lossy(body), "");
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::{link_preview_digest, sign_message_versioned, SignedExtras};

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    /// After a wipe the relay hears both: the bare ack and the push token's end.
    #[test]
    fn a_wipe_in_the_fetch_node_drops_the_push_token() {
        let frames = after_wipe_frames();
        assert!(frames.iter().any(|f| f["type"] == "unregister_push_token"));
        let ack = frames.iter().find(|f| f["type"] == "kill_ack").expect("the ack");
        assert!(ack.get("issuer").is_none(), "only a wipe sends the bare ack");
    }

    #[tokio::test]
    async fn a_junk_kill_deposit_is_acked_alone() {
        let mut sink: Vec<Message> = Vec::new();
        let junk = serde_json::json!({ "type": "kill_signal", "blob": "not-an-order", "issued_at_ms": 42, "issuer": "12D3KooWJunk" })
            .to_string();
        let wiped = handle_kill_frame(&junk, &mut sink, "device", "master", "no-db", "no-pass").await;
        assert!(!wiped);
        let sent: Vec<String> = sink
            .into_iter()
            .filter_map(|m| if let Message::Text(t) = m { Some(t.to_string()) } else { None })
            .collect();
        assert_eq!(sent.len(), 1, "one ack, for the junk signal only: {sent:?}");
        let ack: serde_json::Value = serde_json::from_str(&sent[0]).unwrap();
        assert_eq!(ack["issued_at_ms"], 42, "a bare ack would clear every order parked for us");
        assert_eq!(ack["issuer"], "12D3KooWJunk", "a stamp alone cannot tell the junk from an order sharing it");
    }

    fn pk_b64(k: &NativeKeypair) -> String {
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    fn card() -> LinkPreviewRef {
        LinkPreviewRef {
            url: "https://evil.example/".to_string(), title: "Login".to_string(),
            description: String::new(), domain: "evil.example".to_string(),
            site_name: String::new(), thumb_webp_b64: None, thumb_w: None, thumb_h: None, rich: None,
        }
    }

    /// B4, B7, B8 on the push path: a friend's validly signed edit, card or caption
    /// lands only on its own row in its conversation with us, never on another
    /// conversation's row or on one of ours.
    #[test]
    fn authz_push_dm_change_touches_only_the_senders_own_rows() {
        let _g = crate::node::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let open = || crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (alice, bob, mallory) = (kp(161), kp(162), kp(163));
        let (a, b, m) = (alice.peer_id(), bob.peer_id(), mallory.peer_id());
        {
            let store = open();
            store.insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
            store.insert(&b, "to bob", true, 1_100, None, None, Some("a1"), None, None, Some(1_100_000), None, crate::storage::messages::RowV4::NONE).unwrap();
            store.insert(&b, "[file:f1]", false, 1_200, None, None, Some("f1"), None, Some("f1"), Some(1_200_000), None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        let text = |mid: &str| open().get_dm_message_sig_row(mid).unwrap().text;

        let edit = |k: &NativeKeypair, mid: &str, new: &str| {
            let row = crate::node::message_ops::RowExtras::load_dm(&open(), mid);
            let (sig, pk) = sign_message_versioned(
                k, &pk_b64(k), "dm", &a, &k.peer_id(), 5_000, &row.as_signed(mid), new,
            );
            handle_edit_message(&k.peer_id(), &a, mid.into(), new.into(), 5_000, sig, pk, &path, &pass)
        };
        assert!(edit(&mallory, "b1", "send money").is_none());
        assert!(edit(&bob, "a1", "words in our mouth").is_none());
        assert_eq!(text("b1"), "from bob");
        assert_eq!(text("a1"), "to bob");

        let attach = |k: &NativeKeypair, mid: &str| {
            let row = open().get_dm_message_sig_row(mid).unwrap();
            let digest = link_preview_digest(&card());
            let extras = SignedExtras {
                mid: Some(mid), reply_to: row.reply_to_mid.as_deref(), file_id: row.file_id.as_deref(),
                order_us: row.order_us, lp_digest: Some(&digest), album: row.album_id.as_deref(), blob_pin: None, ext: None
            };
            let ts = row.edited_at.unwrap_or(row.timestamp);
            let (sig, pk) = sign_message_versioned(k, &pk_b64(k), "dm", &a, &k.peer_id(), ts, &extras, &row.text);
            let sealed_at = crate::node::frame_auth::now_ms();
            handle_link_preview_set(&k.peer_id(), &a, mid.into(), Some(Box::new(card())), ts, sig, pk, sealed_at, &path, &pass);
        };
        attach(&mallory, "b1");
        assert_eq!(open().get_dm_message_sig_row("b1").unwrap().link_preview, None);

        persist_direct_message(
            "", &m, &m, "invoice attached", 1_300, Some("f1"), None, Some("f1"), Some(1_300_000), None, crate::storage::messages::RowV4::NONE,
            None, None, None, &path, &pass,
        );
        assert_eq!(text("f1"), "[file:f1]");

        // The row's own author still goes through on every path.
        assert!(edit(&bob, "b1", "from bob, edited").is_some());
        assert_eq!(text("b1"), "from bob, edited");
        attach(&bob, "b1");
        assert_eq!(open().get_dm_message_sig_row("b1").unwrap().link_preview, Some(card()));
        persist_direct_message(
            "", &b, &b, "the photo", 1_200, Some("f1"), None, Some("f1"), Some(1_200_000), None, crate::storage::messages::RowV4::NONE,
            None, None, None, &path, &pass,
        );
        assert_eq!(text("f1"), "the photo");
    }

    fn temp_store() -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        (tmp, path, pass)
    }

    fn server_with(sid: &str, members: &[(&str, &str)]) -> crate::crdt::server_state::ServerState {
        let mut state = crate::crdt::server_state::ServerState::new(sid.into(), "s".into(), members[0].0.into());
        for (id, name) in members {
            state.members.insert((*id).into(), crate::crdt::server_state::MemberInfo {
                peer_id: (*id).into(),
                display_name: (*name).into(),
            });
        }
        state
    }

    /// HOL-SEC-286: the push process stores no post of a server whose leave waits on its
    /// restore, though the sender may post there.
    #[test]
    fn a_kept_leave_server_takes_no_pushed_post() {
        let (_tmp, path, pass) = temp_store();
        let owner = kp(191).peer_id();
        let sid = "a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0";
        let state = server_with(sid, &[(&owner, "o")]);
        let cid = state.channels.keys().next().cloned().expect("the founder's channel");
        let post = Post { mid: None, ts: crate::crdt::hlc::wall_clock_ms() as i64, album: None };
        assert!(!fetch_post_refused(&state, &owner, sid, &cid, false, &post, &path, &pass), "precondition: the owner may post");
        crate::storage::MessageStore::open(&path, &pass).unwrap().save_setting(&format!("leave_pending:{sid}"), "1").unwrap();
        assert!(fetch_post_refused(&state, &owner, sid, &cid, false, &post, &path, &pass), "a kept leave's server took a pushed post");
    }

    /// A-T06: the push process holds a DM header to the same send limit as the live
    /// node, before it decodes or writes anything.
    #[test]
    fn fetch_refuses_a_dm_header_over_the_send_limit() {
        let _g = crate::node::resolver::test_lock();
        let (tmp, path, pass) = temp_store();
        // The image is sealed through the process-global key ring, which would
        // otherwise load the REAL identity from the real data directory.
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()) };
        crate::node::at_rest::reset_for_test();
        crate::node::at_rest::init(&path, &pass).expect("key ring");
        let me = kp(197).peer_id();
        let bob = kp(198).peer_id();
        let enc = crate::vault::pipeline::aes_encrypt(b"a small image").unwrap();
        let header = |fid: &str, size: u64| -> FileHeaderPayload {
            serde_json::from_value(serde_json::json!({
                "fid": fid, "name": "a.png", "ext": "png", "mime": "image/png", "size": size,
                "chunks": 0, "img": true, "ts": 1_000,
                "aes_key": hex::encode(enc.key), "aes_nonce": hex::encode(enc.nonce),
                "inline_bytes": base64::engine::general_purpose::STANDARD.encode(&enc.ciphertext),
            }))
            .unwrap()
        };
        let landed = |fid: &str| {
            let disk = crate::node::file_transfer::final_file_path(fid, "png");
            let written = disk.exists();
            let _ = std::fs::remove_file(&disk);
            let row = crate::storage::MessageStore::open(&path, &pass).unwrap().get_file_metadata(fid).unwrap();
            written || row.is_some()
        };

        let over = crate::node::file_transfer::generate_file_id();
        let fetched = handle_file_header(&bob, &me, header(&over, crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1), &path, &pass);
        let wrote = landed(&over);
        assert!(fetched.is_none() && !wrote, "A-T06: the push process took a DM header over the send limit");

        let within = crate::node::file_transfer::generate_file_id();
        let fetched = handle_file_header(&bob, &me, header(&within, 13), &path, &pass);
        let wrote = landed(&within);
        assert!(fetched.is_some_and(|f| f.image_path.is_some()) && wrote, "a header within the limit no longer lands");

        // t18: nothing is on screen in the push process, so a server channel's header
        // (even one carrying inline bytes) leaves neither bytes nor a card.
        let channel = crate::node::file_transfer::generate_file_id();
        let mut in_channel = header(&channel, 13);
        in_channel.sid = Some("a-server".to_string());
        in_channel.cid = Some("a-server-general".to_string());
        let fetched = handle_file_header(&bob, &me, in_channel, &path, &pass);
        let wrote = landed(&channel);
        assert!(fetched.is_none() && !wrote, "the push process kept a channel file's bytes");
    }

    /// HOL-SEC-035 (K1). The push fetch node and the iOS extension are fresh
    /// processes that never loaded the block list, so a blocked sender's DM was
    /// stored and shown by the push path while the app dropped it.
    #[test]
    fn authz_a_fresh_push_process_knows_our_blocks() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let bob = kp(171).peer_id();
        store.block_peer(&bob).unwrap();

        crate::node::resolver::warm_from_store(&store);
        assert!(
            crate::node::blocklist::is_blocked(&bob),
            "HOL-SEC-035: a fresh push process did not know the block list",
        );
        assert!(!banner_worthy(&bob), "a blocked member's post never becomes a banner");

        let src = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .unwrap()
                .replace("\r\n", "\n")
        };
        let fetch_node = src("src/api/network.rs");
        let start = fetch_node.find("pub fn start_fetch_node(").unwrap();
        assert!(fetch_node[start..].split("\n}\n").next().unwrap().contains("warm_from_store("));
        let nse = src("src/push_enrich.rs");
        let start = nse.find("fn fetch_and_decrypt(").unwrap();
        assert!(nse[start..].split("\n}\n").next().unwrap().contains("warm_from_store("));
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::clear_all();
    }

    /// HOL-SEC-035 (K2). A session first built by the push path was loaded by the
    /// app later, so the PreKey that carried a changed key was never seen by the
    /// live pin and the key change never raised its notice.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_key_change_first_seen_by_push_is_recorded() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let (alice, bob) = (kp(172), kp(173));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        crate::storage::MessageStore::open(&path, &pass).unwrap().set_olm_key_pin(&b, "an older key").unwrap();

        let mut alice_olm = OlmManager::new();
        let otk = alice_olm.generate_one_time_key();
        let mut bob_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut bob_olm, &bob);
        bob_olm.create_outbound_session(&a, &alice_olm.identity_key_base64(), &otk).unwrap();
        let extras = SignedExtras { mid: Some("k2"), order_us: Some(1_000_000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &extras, "hi");
        let envelope = serde_json::to_string(&MessageEnvelope::DirectMessage {
            inner: Box::new(DirectMessagePayload {
                text: "hi".into(), ts: 1_000, sig, pk, mid: Some("k2".into()), reply_to: None,
                file_id: None, link_preview: None, convo: None, order_us: Some(1_000_000), album: None,
                rd: None, blob_pin: None, msg_ext: None
            }),
        })
        .unwrap();
        let (message_type, ciphertext) = bob_olm.encrypt(&a, envelope.as_bytes()).unwrap();
        assert_eq!(message_type, 0, "the first message is a PreKey");
        let frame = serde_json::to_string(
            &crate::node::crypto_handler::encrypted_frame(&bob_olm, message_type, &ciphertext),
        )
        .unwrap();

        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        assert!(try_decrypt_dm(&b, &frame, crate::node::frame_auth::now_ms(), &mut alice_olm, &crypto_store, &path, &pass, &a, &a).0.is_some());
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert!(
            store.get_security_alerts().unwrap().iter().any(|al| {
                al.kind == crate::node::security_alerts::KIND_KEY_CHANGED && al.peer_id == b
            }),
            "HOL-SEC-035: a key change first seen by the push path raised no notice",
        );
        assert_eq!(store.get_olm_key_pin(&b).unwrap(), Some(bob_olm.identity_key_base64()));
        crate::node::resolver::clear_all();
    }

    /// AR-19. The push fetch spends message keys of the sessions the app loads next, so
    /// it moves the read mark too: else the app takes the relay's next copy of that
    /// frame for news and re-keys.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_push_fetched_dm_moves_the_olm_read_mark() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let (alice, bob) = (kp(177), kp(178));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let mut alice_olm = OlmManager::new();
        let otk = alice_olm.generate_one_time_key();
        let mut bob_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut bob_olm, &bob);
        bob_olm.create_outbound_session(&a, &alice_olm.identity_key_base64(), &otk).unwrap();
        let extras = SignedExtras { mid: Some("mark"), order_us: Some(1_000_000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &extras, "hi");
        let envelope = serde_json::to_string(&MessageEnvelope::DirectMessage {
            inner: Box::new(DirectMessagePayload {
                text: "hi".into(), ts: 1_000, sig, pk, mid: Some("mark".into()), reply_to: None,
                file_id: None, link_preview: None, convo: None, order_us: Some(1_000_000), album: None,
                rd: None, blob_pin: None, msg_ext: None
            }),
        })
        .unwrap();
        let (message_type, ciphertext) = bob_olm.encrypt(&a, envelope.as_bytes()).unwrap();
        let body = serde_json::to_vec(
            &crate::node::crypto_handler::encrypted_frame(&bob_olm, message_type, &ciphertext),
        )
        .unwrap();
        let room = "a-dm-room";
        let sealed_ms = crate::node::frame_auth::now_ms() - 60_000;
        let mut data = vec![0x06];
        data.extend_from_slice(format!("{room}\0{b}\0").as_bytes());
        data.extend_from_slice(&crate::node::frame_auth::seal_at(&bob, room, &a, sealed_ms, [7; 16], &body));

        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let mut messages = Vec::new();
        handle_binary_frame(&data, &mut Wake::dm(&b), &mut alice_olm, &mut None, &mut Vec::new(), &crypto_store, &path, &pass, &a, &a, &mut messages);
        assert_eq!(messages.len(), 1, "the DM must open");
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let mut marks = Vec::new();
        for _ in 0..100 {
            marks = store.load_olm_read_marks().unwrap();
            if !marks.is_empty() {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        }
        assert_eq!(marks, vec![(b.clone(), sealed_ms)], "the push fetch left the read mark behind");
        crate::node::resolver::clear_all();
    }

    /// AR-29 (b3-fix H1): the identity Bob (master `bm`, devices `b1`, `b2`) as Alice's
    /// store holds it, plus an Olm session `b1` -> Alice for frames from `b1`.
    struct B3Push {
        _tmp: crate::test_tmp::TestDir,
        path: String,
        pass: String,
        a: String,
        a_dev: String,
        a2: NativeKeypair,
        own: crate::identity::roster::Roster,
        bm: NativeKeypair,
        b1: NativeKeypair,
        b2: NativeKeypair,
        roster: crate::identity::roster::Roster,
        alice_olm: OlmManager,
        b1_olm: OlmManager,
    }

    fn b3_push() -> B3Push {
        use crate::identity::roster::{self, Roster};
        let (_tmp, path, pass) = temp_store();
        let (alice, alice_dev, bm, brec, b1, b2) = (kp(191), kp(192), kp(193), kp(194), kp(195), kp(196));
        let (a, a_dev) = (alice.peer_id(), alice_dev.peer_id());
        let (arec, a2) = (kp(197), kp(198));
        crate::node::resolver::seed_self(&a, &[a_dev.clone(), a2.peer_id()]);
        let now = crate::node::roster_book::now_ms();
        let mut own = Roster::new(&a);
        for d in [&alice_dev, &a2] {
            own.add_consent(roster::sign_consent(d, &a));
        }
        let keep = [a_dev.clone(), a2.peer_id()];
        own.add_phrase_statement(&roster::r_pub_of(&arec), Some(roster::sign_recovery(&alice, &arec, now - 60_000, &keep, false)), None)
            .unwrap();
        let mut r = Roster::new(&bm.peer_id());
        for d in [&b1, &b2] {
            r.add_consent(roster::sign_consent(d, &bm.peer_id()));
        }
        let keep = [b1.peer_id(), b2.peer_id()];
        r.add_phrase_statement(&roster::r_pub_of(&brec), Some(roster::sign_recovery(&bm, &brec, now - 60_000, &keep, false)), None)
            .unwrap();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        crate::node::roster_book::merge_for_test(&store, &own, &a, &a_dev);
        let own = crate::node::roster_book::load(&store, &a).expect("our own roster");
        crate::node::roster_book::merge_for_test(&store, &r, &a, &a_dev);
        assert!(crate::node::resolver::is_device_of(&b2.peer_id(), &bm.peer_id()), "precondition: Alice counts b2");
        let mut alice_olm = OlmManager::new();
        let otk = alice_olm.generate_one_time_key();
        let mut b1_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut b1_olm, &b1);
        b1_olm.create_outbound_session(&a_dev, &alice_olm.identity_key_base64(), &otk).unwrap();
        B3Push { _tmp, path, pass, a, a_dev, a2, own, bm, b1, b2, roster: r.verified(now), alice_olm, b1_olm }
    }

    impl B3Push {
        /// `envelope` from `b1`, read by the push fetch as Alice.
        fn fetch(&mut self, envelope: &MessageEnvelope) -> Option<FetchedDm> {
            self.read(envelope).0
        }

        /// [`Self::fetch`], with what it leaves for the app.
        fn read(&mut self, envelope: &MessageEnvelope) -> (Option<FetchedDm>, Keep) {
            self.read_text(&serde_json::to_string(envelope).unwrap())
        }

        /// Any plaintext from `b1`, read by the push fetch as Alice.
        fn read_text(&mut self, json: &str) -> (Option<FetchedDm>, Keep) {
            let (message_type, ciphertext) = self.b1_olm.encrypt(&self.a_dev, json.as_bytes()).unwrap();
            let frame = serde_json::to_string(
                &crate::node::crypto_handler::encrypted_frame(&self.b1_olm, message_type, &ciphertext),
            )
            .unwrap();
            let crypto_store = CryptoStore::open(self.path.clone(), self.pass.clone()).unwrap();
            let (path, pass, a, a_dev) = (self.path.clone(), self.pass.clone(), self.a.clone(), self.a_dev.clone());
            let (shown, keep, _) = try_decrypt_dm(
                &self.b1.peer_id(), &frame, crate::node::frame_auth::now_ms(), &mut self.alice_olm, &crypto_store,
                &path, &pass, &a_dev, &a,
            );
            (shown, keep)
        }

        fn store(&self) -> crate::storage::MessageStore {
            crate::storage::MessageStore::open(&self.path, &self.pass).unwrap()
        }

        fn dm(&self, mid: &str, rd: Option<crate::node::types::RosterDigests>) -> MessageEnvelope {
            self.dm_at(mid, 1_000, rd)
        }

        fn dm_at(&self, mid: &str, ts: i64, rd: Option<crate::node::types::RosterDigests>) -> MessageEnvelope {
            let order_us = ts * 1_000;
            let extras = SignedExtras { mid: Some(mid), order_us: Some(order_us), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&self.bm, &pk_b64(&self.bm), "dm", &self.a, &self.bm.peer_id(), ts, &extras, "hi");
            MessageEnvelope::DirectMessage {
                inner: Box::new(DirectMessagePayload {
                    text: "hi".into(), ts, sig, pk, mid: Some(mid.into()), reply_to: None,
                    file_id: None, link_preview: None, convo: None, order_us: Some(order_us), album: None, rd, blob_pin: None, msg_ext: None
                }),
            }
        }
    }

    /// HOL-SEC-244: an envelope the fetch decrypts but does not show leaves its plaintext
    /// for the app only when the app would still act on it that late.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec244_the_fetch_keeps_a_durable_envelope_it_does_not_show() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        match push.read(&MessageEnvelope::SessionAck) {
            (None, Keep::Opened { body, plaintext }) => {
                assert!(!body.is_empty());
                assert!(matches!(serde_json::from_slice(&plaintext), Ok(MessageEnvelope::SessionAck)));
            }
            _ => panic!("a durable envelope the fetch does not show is kept with its plaintext"),
        }
        let typing = MessageEnvelope::Typing { sid: "s".into(), cid: "c".into() };
        assert!(matches!(push.read(&typing), (None, Keep::No)), "a live-only envelope is never kept");
        let dm = push.dm("s244-dm", None);
        assert!(matches!(push.read(&dm), (Some(_), Keep::No)), "a DM the fetch shows is not kept again");
    }

    /// Review S5: a friend's blob-backed photo posts the fetch already showed (card and
    /// inline bytes landed) are not kept for the app, so they never fill that friend's share
    /// of the DM budget and evict its earlier kept deletion.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn s5rev_a_friends_photo_posts_never_evict_its_kept_deletion() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let b1 = push.b1.clone();
        let room = "s5rev-dm-room";
        let olm_frame = |push: &mut B3Push, env: &MessageEnvelope| -> HavenMessage {
            let json = serde_json::to_string(env).unwrap();
            let (mt, ct) = push.b1_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
            crate::node::crypto_handler::encrypted_frame(&push.b1_olm, mt, &ct)
        };
        let deletion = MessageEnvelope::DeleteMessage { mid: "s5rev-old".into(), ts: 5, sig: None, pk: None, sid: None, cid: None, dev: None };
        let msg = olm_frame(&mut push, &deletion);
        let kept_deletion = sec244_feed(&mut push, room, None, &b1, &msg);
        assert_eq!(push.store().fetch_kept_for(room, crate::node::frame_auth::now_ms()).unwrap().len(), 1, "premise: the deletion is kept");
        let (_, sealed) = crate::node::blob_send::seal_for_send(b"x", true);
        let node = crate::node::node_offer::NodeAddr { key: "cd".repeat(32), endpoint: "https://n.example".into() };
        let r = crate::node::blob_send::blob_ref_for(&sealed.unwrap(), &node).unwrap();
        let b = push.bm.peer_id();
        for i in 0..9u32 {
            let plain = vec![i as u8; 300_000];
            let (mid, sha) = (format!("s5rev-img-{i}"), crate::node::file_commit::sha256_hex(&plain));
            let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
                author: &b, mid: &mid, size: plain.len() as u64, sha256: &sha, name: "p.webp", ext: "webp", vthumb: None,
            });
            // The last one names its committed id without the commitment: refused, so not kept either.
            let honest = i < 8;
            let enc = crate::vault::pipeline::aes_encrypt(&plain).unwrap();
            let header = crate::node::types::FileHeaderPayload {
                fid: fid.clone(), name: "p.webp".into(), ext: "webp".into(), mime: "image/webp".into(), size: plain.len() as u64,
                chunks: 0, img: true, w: None, h: None, mid: Some(mid), sid: None, cid: None, ts: 2_000, sig: None,
                pk: None, aes_key: Some(hex::encode(enc.key)), aes_nonce: Some(hex::encode(enc.nonce)), target: None, vthumb: None,
                blob: Some(Box::new(r.clone())), order_us: Some(2_000_000), album: None,
                inline_bytes: Some(base64::engine::general_purpose::STANDARD.encode(&enc.ciphertext)),
                thumb: None, voice: false, author: honest.then(|| b.clone()), sha256: honest.then_some(sha),
                meta_dev: None, blob_pin: None, msg_ext: None,
            };
            let msg = olm_frame(&mut push, &MessageEnvelope::FileHeader { inner: Box::new(header) });
            sec244_feed(&mut push, room, None, &b1, &msg);
            assert_eq!(push.store().get_file_metadata(&fid).unwrap().is_some(), honest, "premise: the fetch landed photo {i} or refused it");
        }
        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        assert!(kept.iter().any(|k| k.frame == kept_deletion), "the friend's photo posts evicted its kept deletion");
        assert_eq!(kept.len(), 1, "a header the fetch showed or refused is kept for the app too");
    }

    /// e16-catchup: a large file only a storage node holds reaches a sleeping phone as its
    /// header alone. The fetch keeps it for the app and says something unread came (0.15.2's
    /// rule: an empty answer shows no banner at all), until the phone holds its row; one past
    /// the limit with no usable ref is refused, unshown and unkept.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn e16cu_a_node_only_header_in_the_fetch_is_unread_and_kept_for_the_app() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let b = push.bm.peer_id();
        let size = crate::node::file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
        let (_, sealed) = crate::node::blob_send::seal_for_send(b"x", true);
        let node = crate::node::node_offer::NodeAddr { key: "cd".repeat(32), endpoint: "https://n.example".into() };
        let mut r = serde_json::to_value(crate::node::blob_send::blob_ref_for(&sealed.unwrap(), &node).unwrap()).unwrap();
        r["size"] = serde_json::json!(size);
        let (mid, sha) = ("e16cu-big-0123456789abcdef0123456", "5a".repeat(32));
        let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
            author: &b, mid, size, sha256: &sha, name: "film.mkv", ext: "mkv", vthumb: None,
        });
        let header = |blob: Option<&serde_json::Value>| {
            let mut h = serde_json::json!({
                "fid": fid, "name": "film.mkv", "ext": "mkv", "mime": "video/x-matroska", "size": size, "chunks": 0,
                "ts": 1_000, "mid": mid, "author": b, "sha256": sha,
            });
            if let Some(blob) = blob {
                h["blob"] = blob.clone();
            }
            MessageEnvelope::FileHeader { inner: Box::new(serde_json::from_value(h).unwrap()) }
        };
        match push.read(&header(Some(&r))) {
            (Some(unread), Keep::Opened { plaintext, .. }) if unread.unread && unread.message_id == mid => {
                assert!(matches!(serde_json::from_slice(&plaintext), Ok(MessageEnvelope::FileHeader { inner }) if inner.blob.is_some()));
            }
            _ => panic!("a node-only header is kept for the app and said unread"),
        }
        assert!(matches!(push.read(&header(None)), (None, Keep::No)), "past the limit with no ref: refused");
        push.store()
            .insert(&b, "[file:x]", false, 1_000, None, None, Some(mid), None, Some(&fid), Some(1_000_000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
        assert!(matches!(push.read(&header(Some(&r))), (None, Keep::Opened { .. })), "its row is held: nothing new, still the app's to land");
    }

    /// S5 fix round: an offline image the fetch landed binds its blob ref in the fetch, through
    /// the live gate (the sealed sender device, the author's v4 row), and leaves the app nothing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn s5rev_the_fetch_binds_the_ref_of_an_image_it_landed() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let (b1, bm) = (push.b1.clone(), push.bm.clone());
        let b = bm.peer_id();
        let room = "s5rev-dm-bind";
        let plain = b"an offline photo, blob-backed".repeat(64);
        let (mid, name, ext) = ("s5rev-bind-0123456789abcdef0123", "p.webp", "webp");
        let sha = crate::node::file_commit::sha256_hex(&plain);
        let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
            author: &b, mid, size: plain.len() as u64, sha256: &sha, name, ext, vthumb: None,
        });
        let (_, sealed) = crate::node::blob_send::seal_for_send(&plain, true);
        let node = crate::node::node_offer::NodeAddr { key: "cd".repeat(32), endpoint: "https://n.example".into() };
        let r = crate::node::blob_send::blob_ref_for(&sealed.unwrap(), &node).unwrap();
        let pin = r.pin().unwrap();
        let text = format!("[file:{fid}]");
        let x = SignedExtras { mid: Some(mid), file_id: Some(&fid), order_us: Some(2_000_000), blob_pin: Some(&pin), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bm, &pk_b64(&bm), "dm", &push.a, &b, 2_000, &x, &text);
        let enc = crate::vault::pipeline::aes_encrypt(&plain).unwrap();
        let header = crate::node::types::FileHeaderPayload {
            fid: fid.clone(), name: name.into(), ext: ext.into(), mime: "image/webp".into(), size: plain.len() as u64, chunks: 0,
            img: true, w: None, h: None, mid: Some(mid.into()), sid: None, cid: None, ts: 2_000, sig, pk,
            aes_key: Some(hex::encode(enc.key)), aes_nonce: Some(hex::encode(enc.nonce)), target: None, vthumb: None,
            blob: Some(Box::new(r.clone())), order_us: Some(2_000_000), album: None,
            inline_bytes: Some(base64::engine::general_purpose::STANDARD.encode(&enc.ciphertext)), thumb: None, voice: false,
            author: Some(b.clone()), sha256: Some(sha), meta_dev: None, blob_pin: Some(Box::new(pin.clone())), msg_ext: None,
        };
        let json = serde_json::to_string(&MessageEnvelope::FileHeader { inner: Box::new(header) }).unwrap();
        let (mt, ct) = push.b1_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        let msg = crate::node::crypto_handler::encrypted_frame(&push.b1_olm, mt, &ct);
        sec244_feed(&mut push, room, None, &b1, &msg);
        let store = push.store();
        assert!(store.get_file_metadata(&fid).unwrap().is_some(), "premise: the fetch landed the card");
        assert_eq!(store.get_dm_message_sig_row(mid).and_then(|row| row.blob_pin), Some(pin), "premise: the author's v4 row");
        assert_eq!(crate::node::blob_ref::bound_blob(&store, &push.a, &fid), Some(r), "the fetch binds the ref");
        assert!(store.fetch_kept_for(room, crate::node::frame_auth::now_ms()).unwrap().is_empty(), "and keeps nothing for the app");
    }

    /// `msg` sealed by `b1` for Alice's device in `room`, handed to the push fetch as the
    /// relay replays a direct frame. Returns the sealed frame.
    fn sec244_feed(push: &mut B3Push, room: &str, server_room: Option<&str>, from: &NativeKeypair, msg: &HavenMessage) -> Vec<u8> {
        let sealed = crate::node::frame_auth::seal(from, room, &push.a_dev, &serde_json::to_vec(msg).unwrap());
        let mut data = vec![0x06];
        data.extend_from_slice(format!("{room}\0{}\0", from.peer_id()).as_bytes());
        data.extend_from_slice(&sealed);
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
        let mut wake = server_room.map_or_else(|| Wake::dm(&push.bm.peer_id()), Wake::channel);
        handle_binary_frame(
            &data, &mut wake, &mut push.alice_olm, &mut None, &mut Vec::new(), &crypto_store, &path, &pass, &a_dev, &a,
            &mut Vec::new(),
        );
        sealed
    }

    /// HOL-SEC-244: a frame the fetch cannot read or does not handle, but the app would
    /// still act on, is kept as it came; what the app refuses, or acts on only while
    /// fresh, is not.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec244_the_fetch_keeps_an_unread_durable_frame_as_it_came() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let b1 = push.b1.clone();
        let room = "sec244-dm-room";
        let removal = HavenMessage::FriendRemove { at: None };
        let unread = HavenMessage::Encrypted {
            message_type: 1, body: "AAAAAAAA".into(), identity_key: None, identity_sig: None, identity_pk: None,
        };
        let kept_removal = sec244_feed(&mut push, room, None, &b1, &removal);
        let kept_unread = sec244_feed(&mut push, room, None, &b1, &unread);
        sec244_feed(&mut push, room, None, &b1, &HavenMessage::KeyRequest { to: None, ts: None, sig: None, pk: None });
        let refused = HavenMessage::Encrypted {
            message_type: 0, body: "AAAAAAAA".into(), identity_key: None, identity_sig: None, identity_pk: None,
        };
        sec244_feed(&mut push, room, None, &b1, &refused);
        crate::node::blocklist::block(&push.bm.peer_id());
        sec244_feed(&mut push, room, None, &b1, &HavenMessage::FriendRemove { at: Some(7) });
        crate::node::blocklist::clear_for_test();

        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        let frames: Vec<&[u8]> = kept.iter().map(|k| k.frame.as_slice()).collect();
        assert_eq!(frames, [kept_removal.as_slice(), kept_unread.as_slice()], "kept: a durable plaintext frame and an Olm frame no session read");
        assert!(kept.iter().all(|k| k.opened.is_none() && k.device == push.b1.peer_id() && k.room == room));
    }

    /// HOL-SEC-244: a channel wake keeps a member's direct that is not a post; posts come
    /// again from the channel's ring, and a stranger's frame is never kept.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec244_a_channel_wake_keeps_a_members_direct_but_never_a_post() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let sid = "srv-sec244";
        let (a, bm) = (push.a.clone(), push.bm.peer_id());
        let state = server_with(sid, &[(a.as_str(), "a"), (bm.as_str(), "b")]);
        push.store().save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
        let b1 = push.b1.clone();
        let stranger = kp(131);
        let removal = HavenMessage::FriendRemove { at: None };
        let kept_removal = sec244_feed(&mut push, sid, Some(sid), &b1, &removal);
        let post = HavenMessage::MlsChannelMessage { server_id: sid.into(), body: "AAAAAAAA".into(), channel_id: None };
        sec244_feed(&mut push, sid, Some(sid), &b1, &post);
        sec244_feed(&mut push, sid, Some(sid), &stranger, &removal);
        crate::node::blocklist::block(&bm);
        sec244_feed(&mut push, sid, Some(sid), &b1, &HavenMessage::FriendRemove { at: Some(9) });
        crate::node::blocklist::clear_for_test();
        let kept = push.store().take_fetch_kept(sid, crate::node::frame_auth::now_ms()).unwrap();
        assert!(kept.iter().all(|k| k.scope == sid && k.pool == KeptPool::Server), "charged to the server's room");
        assert_eq!(kept.iter().map(|k| k.frame.clone()).collect::<Vec<_>>(), [kept_removal]);
    }

    /// Review HOL-SEC-244 (SHOULD-2): a DM wake keeps a frame from a device that is
    /// neither ours nor the friend's; each such key is a fresh fair share of its own.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn rev244_a_dm_wake_keeps_nothing_from_a_device_no_side_counts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let room = "rev244-dm-room";
        let throwaway = kp(141);
        sec244_feed(&mut push, room, None, &throwaway, &HavenMessage::FriendRemove { at: None });
        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        assert!(kept.is_empty(), "a DM wake kept a frame from {}, a device neither side counts", throwaway.peer_id());
        // Control: the friend's own device and ours are kept.
        let (b2, a2) = (push.b2.clone(), push.a2.clone());
        let theirs = sec244_feed(&mut push, room, None, &b2, &HavenMessage::FriendRemove { at: Some(3) });
        let ours = sec244_feed(&mut push, room, None, &a2, &HavenMessage::FriendRemove { at: Some(4) });
        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        let bm = push.bm.peer_id();
        assert!(kept.iter().all(|k| k.scope == bm && k.pool == KeptPool::Dm), "charged to the friend's room");
        assert_eq!(kept.into_iter().map(|k| k.frame).collect::<Vec<_>>(), [theirs, ours]);
    }

    /// HOL-SEC-244 review (SHOULD-2): a wake named by a friend's device keeps by that
    /// friend's master, so all its counted devices place.
    #[test]
    fn sec244_a_dm_wake_is_for_the_senders_master() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let push = b3_push();
        assert_eq!(Wake::for_dm_sender(&push.b1.peer_id()).peer, Some(push.bm.peer_id()));
        crate::node::resolver::clear_all();
    }

    /// Review HOL-SEC-244 (SHOULD-3): the wiki and gate table say a removed device's frame
    /// is never kept; only the Olm arm checked it, so its plaintext frames were kept.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn rev244_a_removed_devices_frame_is_never_kept() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let room = "rev244-dm-room2";
        let (b1, bm) = (push.b1.clone(), push.bm.peer_id());
        // A confirmed session, so b1's next DM is a normal Olm message no PreKey check sees.
        let before = push.dm("rev244-before", None);
        assert!(push.fetch(&before).is_some(), "precondition: b1's DM opens");
        let (t, ct) = push.alice_olm.encrypt(&b1.peer_id(), b"ack").unwrap();
        push.b1_olm.decrypt(&push.a_dev, t, &ct).unwrap();
        // Removed, yet still resolving to its master (each layer alone: placement passes).
        crate::node::resolver::mark_revoked(&[b1.peer_id()]);
        crate::node::resolver::update(&b1.peer_id(), &bm);
        assert!(crate::node::resolver::is_revoked(&b1.peer_id()));
        sec244_feed(&mut push, room, None, &b1, &HavenMessage::FriendRemove { at: None });
        let dm = push.dm_at("rev244-removed-dm", 2_000, None);
        let json = serde_json::to_string(&dm).unwrap();
        let (t, _) = push.b1_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        assert_eq!(t, 1, "precondition: a normal Olm message");
        let dm = push.dm_at("rev244-removed-dm2", 3_000, None);
        assert!(push.fetch(&dm).is_none(), "a removed device's DM was read");
        crate::node::resolver::unmark_revoked(&[b1.peer_id()]);
        // Our own removed device's roster statement is heard, never kept.
        let (a2, own, a) = (push.a2.clone(), push.own.clone(), push.a.clone());
        crate::node::resolver::mark_revoked(&[a2.peer_id()]);
        crate::node::resolver::update(&a2.peer_id(), &a);
        sec244_feed(&mut push, room, None, &a2, &HavenMessage::RosterNotice { roster: own });
        crate::node::resolver::unmark_revoked(&[a2.peer_id()]);
        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        assert!(kept.is_empty(), "a removed device's frame was kept");
    }

    /// HOL-SEC-244 review (SHOULD-3): a channel wake keeps nothing from a member's device
    /// some roster removed, the same frame from a counted device being kept.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec244_a_channel_wake_keeps_nothing_from_a_removed_device() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let sid = "srv-sec244-rev";
        let (a, bm) = (push.a.clone(), push.bm.peer_id());
        let state = server_with(sid, &[(a.as_str(), "a"), (bm.as_str(), "b")]);
        push.store().save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
        let (b1, b2) = (push.b1.clone(), push.b2.clone());
        crate::node::resolver::mark_revoked(&[b2.peer_id()]);
        crate::node::resolver::update(&b2.peer_id(), &bm);
        sec244_feed(&mut push, sid, Some(sid), &b2, &HavenMessage::FriendRemove { at: None });
        crate::node::resolver::unmark_revoked(&[b2.peer_id()]);
        let kept = sec244_feed(&mut push, sid, Some(sid), &b1, &HavenMessage::FriendRemove { at: Some(5) });
        let held = push.store().take_fetch_kept(sid, crate::node::frame_auth::now_ms()).unwrap();
        assert_eq!(held.into_iter().map(|k| k.frame).collect::<Vec<_>>(), [kept], "a removed device's frame was kept");
    }

    /// HOL-SEC-244 review (NIT-4): reading a PreKey saves no session by itself; the
    /// session the fetch made is saved by the caller once the frame is kept.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec244_a_prekey_session_is_saved_only_after_its_frame_is_kept() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let b1 = |push: &B3Push| push.b1.peer_id();
        let mut push = b3_push();
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let json = serde_json::to_string(&MessageEnvelope::SessionAck).unwrap();
        let (message_type, ciphertext) = push.b1_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        assert_eq!(message_type, 0, "precondition: the first frame is a PreKey");
        let frame = serde_json::to_string(&crate::node::crypto_handler::encrypted_frame(&push.b1_olm, message_type, &ciphertext)).unwrap();
        let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
        let (_, keep, new_session) = try_decrypt_dm(
            &b1(&push), &frame, crate::node::frame_auth::now_ms(), &mut push.alice_olm, &crypto_store, &path, &pass, &a_dev, &a,
        );
        assert!(matches!(keep, Keep::Opened { .. }) && new_session);
        assert!(crypto_store.flushed(Duration::from_secs(10)).await);
        assert!(push.store().load_olm_session(&b1(&push)).unwrap().is_none(), "the read saved the session before any keep");

        let room = "sec244-prekey-room";
        let mut push = b3_push();
        sec244_prekey_through_the_fetch(&mut push, room, &MessageEnvelope::SessionAck).await;
        let kept = push.store().fetch_kept_for(room, crate::node::frame_auth::now_ms()).unwrap();
        assert!(kept.len() == 1 && kept[0].opened.is_some(), "the read frame is kept with its plaintext");
        assert!(push.store().load_olm_session(&b1(&push)).unwrap().is_some(), "the session the PreKey made is saved");
        assert!(
            push.store().load_olm_read_marks().unwrap().iter().any(|(p, _)| *p == b1(&push)),
            "the read mark of a kept frame is saved",
        );

        // Neither shown nor kept: the session the PreKey made is saved all the same.
        let mut push = b3_push();
        sec244_prekey_through_the_fetch(&mut push, room, &MessageEnvelope::Typing { sid: "s".into(), cid: "c".into() }).await;
        assert!(push.store().fetch_kept_for(room, crate::node::frame_auth::now_ms()).unwrap().is_empty());
        assert!(push.store().load_olm_session(&b1(&push)).unwrap().is_some(), "the session a PreKey made is saved, kept or not");
    }

    /// `envelope` as `b1`'s first (PreKey) frame to Alice, through the push fetch's whole
    /// frame handling in `room`, its saves landed.
    async fn sec244_prekey_through_the_fetch(push: &mut B3Push, room: &str, envelope: &MessageEnvelope) {
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let json = serde_json::to_string(envelope).unwrap();
        let (message_type, ciphertext) = push.b1_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        assert_eq!(message_type, 0, "precondition: the first frame is a PreKey");
        let body = serde_json::to_vec(&crate::node::crypto_handler::encrypted_frame(&push.b1_olm, message_type, &ciphertext)).unwrap();
        let mut data = vec![0x06];
        data.extend_from_slice(format!("{room}\0{}\0", push.b1.peer_id()).as_bytes());
        data.extend_from_slice(&crate::node::frame_auth::seal(&push.b1, room, &push.a_dev, &body));
        let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
        handle_binary_frame(
            &data, &mut Wake::dm(&push.bm.peer_id()), &mut push.alice_olm, &mut None, &mut Vec::new(), &crypto_store,
            &path, &pass, &a_dev, &a, &mut Vec::new(),
        );
        assert!(crypto_store.flushed(Duration::from_secs(10)).await);
    }

    /// The push fetch spends the Olm key of a roster trade, so it keeps the removal the
    /// trade carries at once and leaves the answer to the app.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn b3_fix_the_push_fetch_keeps_a_removal_a_roster_trade_carries() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let mut removed = push.roster.clone();
        let base = removed.base();
        removed.add_removal(crate::identity::roster::sign_removal(&push.b1, &push.bm.peer_id(), &base, &push.b2.peer_id(), &[]));
        let sync = MessageEnvelope::Carried {
            msg: Box::new(HavenMessage::RosterSync { roster: removed, reply: true, waiting: false }),
            at_ms: crate::node::frame_auth::now_ms(),
        };
        assert!(push.fetch(&sync).is_none(), "a roster trade is no notification");
        let b2 = push.b2.peer_id();
        assert!(crate::node::resolver::is_revoked(&b2), "the fetch must keep the removal it decrypted");
        assert!(push.store().get_all_revoked_devices().unwrap().contains(&b2), "and store it for the app");
        assert_eq!(
            push.store().take_roster_asks_due(),
            [(push.bm.peer_id(), push.b1.peer_id())],
            "the answer b1 asked for waits for the app",
        );

        // Our own roster: only the node acts on it (it alone tells this device it was
        // removed), so the fetch keeps none of it and notes an ask instead.
        let own = push.own.clone();
        let mut own_removed = own.clone();
        let base = own_removed.base();
        own_removed.add_removal(crate::identity::roster::sign_removal(&push.a2, &push.a, &base, &push.a_dev, &[]));
        crate::node::roster_reach::fetch_roster(&push.path, &push.pass, &push.a, &push.a_dev, &push.b1.peer_id(), own_removed, false);
        assert_eq!(crate::node::roster_book::load(&push.store(), &push.a), Some(own), "the fetch changed our own roster");
        assert_eq!(push.store().take_roster_asks_due(), [(push.a.clone(), push.b1.peer_id())]);
        crate::node::resolver::clear_all();
    }

    /// A DM the push fetch reads carries the sender's roster digest: one that differs
    /// notes an ask for the app, one that matches stamps the sender's slot, and a DM
    /// read before does neither.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn b3_fix_the_push_fetch_reads_a_dms_roster_digest() {
        use crate::node::types::RosterDigests;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let (bm, b1) = (push.bm.peer_id(), push.b1.peer_id());
        let held = push.roster.digest();
        let differs = || Some(RosterDigests { own: Some("ab".repeat(16)), peer: None, rm: Vec::new() });

        assert!(push.fetch(&push.dm("b3p-1", differs())).is_some(), "precondition: the DM opens");
        assert_eq!(push.store().take_roster_asks_due(), [(bm.clone(), b1.clone())], "a digest that differs notes an ask");
        assert!(push.fetch(&push.dm("b3p-1", differs())).is_some());
        assert!(push.store().take_roster_asks_due().is_empty(), "a DM read before notes nothing");

        assert_eq!(push.store().roster_confirmed_at(&bm, &b1), Some(0), "a digest that differs voids b1's slot");
        let matches = || Some(RosterDigests { own: Some(held.clone()), peer: None, rm: Vec::new() });
        assert!(push.fetch(&push.dm_at("b3p-0", 500, matches())).is_some());
        assert_eq!(push.store().roster_confirmed_at(&bm, &b1), Some(0), "a DM b1 sent before the one that differed confirms nothing");
        assert!(push.fetch(&push.dm_at("b3p-2", 2_000, matches())).is_some());
        assert!(push.store().roster_confirmed_at(&bm, &b1).is_some_and(|at| at > 0), "a digest that matches stamps b1's slot");
        assert_eq!(push.store().roster_confirmed_at(&bm, &push.b2.peer_id()), None, "and no other");
        crate::node::resolver::clear_all();
    }

    /// F2 (review M3). A DM the push fetch reads carries b1's removal of b2: the fetch
    /// keeps it, and a DM from b2 later in the same fetch is dropped before it is
    /// decrypted (no session opened, no one-time key spent), as live drops a removed
    /// device's DM. Layered: the signed-device check refuses its PreKey frame too.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn g13c_the_push_fetch_drops_a_dm_from_a_device_a_carry_just_removed() {
        use crate::node::types::RosterDigests;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let mut b2_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut b2_olm, &push.b2);
        let otk = push.alice_olm.generate_one_time_key();
        b2_olm.create_outbound_session(&push.a_dev, &push.alice_olm.identity_key_base64(), &otk).unwrap();
        let mut from_b2 = |push: &mut B3Push, mid: &str| {
            let json = serde_json::to_string(&push.dm(mid, None)).unwrap();
            let (message_type, ciphertext) = b2_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
            let frame = serde_json::to_string(&crate::node::crypto_handler::encrypted_frame(&b2_olm, message_type, &ciphertext)).unwrap();
            let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
            let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
            try_decrypt_dm(&push.b2.peer_id(), &frame, crate::node::frame_auth::now_ms(), &mut push.alice_olm, &crypto_store, &path, &pass, &a_dev, &a).0
        };
        let base = push.roster.base();
        let rm = vec![crate::identity::roster::sign_removal(&push.b1, &push.bm.peer_id(), &base, &push.b2.peer_id(), &[])];
        let carry = push.dm("g13c-f-1", Some(RosterDigests { own: None, peer: None, rm }));
        assert!(push.fetch(&carry).is_some(), "precondition: the carrying DM opens");
        let b2 = push.b2.peer_id();
        assert!(crate::node::resolver::is_revoked(&b2), "the fetch did not keep the carried removal");
        assert!(push.store().roster_dirty(&push.bm.peer_id()), "the running app was not told to re-read");

        assert!(from_b2(&mut push, "g13c-f-2").is_none(), "the fetch read a DM from a device just removed");
        assert!(push.store().get_dm_message_sig_row("g13c-f-2").is_none(), "and stored it");
        assert!(!push.alice_olm.has_session(&b2), "the fetch decrypted a removed device's frame before dropping it");

        // Control: the same session's next frame opens once b2 counts again.
        crate::node::resolver::unmark_revoked(std::slice::from_ref(&b2));
        crate::node::resolver::update_many(&push.bm.peer_id(), [b2.as_str()]);
        assert!(from_b2(&mut push, "g13c-f-3").is_some(), "control: b2's frame opens while it is a member");
        crate::node::resolver::clear_all();
    }

    /// HOL-SEC-035 (K3). Anyone who knows a device id can make the relay wake it,
    /// and an empty wake used to put up a banner naming the sender.
    #[test]
    fn authz_an_empty_wake_names_only_a_sender_we_know() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let me = kp(174).peer_id();
        let (friend, member, stranger, blocked) =
            (kp(175).peer_id(), kp(176).peer_id(), kp(177).peer_id(), kp(178).peer_id());
        store.save_friend(&friend, "accepted", "outgoing", 1).unwrap();
        store.save_friend(&blocked, "accepted", "outgoing", 1).unwrap();
        let state = server_with("srv-k3", &[(&me, "me"), (&member, "m")]);
        store.save_server_state("srv-k3", &serde_json::to_string(&state).unwrap()).unwrap();
        store.block_peer(&blocked).unwrap();
        crate::node::resolver::warm_from_store(&store);

        assert!(push_sender_known(&store, &me, &friend, None));
        assert!(push_sender_known(&store, &me, &member, None), "we share a server");
        assert!(push_sender_known(&store, &me, &member, Some("srv-k3")));
        assert!(!push_sender_known(&store, &me, &stranger, None), "HOL-SEC-035: a stranger's wake named them");
        assert!(!push_sender_known(&store, &me, &friend, Some("srv-k3")), "a channel wake needs a member");
        assert!(!push_sender_known(&store, &me, &blocked, None));

        let src = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/src/core/services/push_notification_service.dart"),
        )
        .unwrap()
        .replace("\r\n", "\n");
        for fallback in ["Future<void> _showDmFallbackIfNeeded(", "Future<void> _showChannelWakeFallback({"] {
            let start = src.find(fallback).unwrap();
            assert!(
                src[start..].split("\n}\n").next().unwrap().contains("_pushSenderKnown("),
                "{fallback} names a sender nobody vouched for",
            );
        }
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::clear_all();
    }

    /// HOL-SEC-035 (C14). The relay flag "mentions you" is set by the sender, and a
    /// mentions-only channel showed every post of a wake whose flag was set. The
    /// woken device now judges each post's mention itself.
    #[test]
    fn authz_a_mentions_only_channel_shows_only_mentions_we_read() {
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let me = kp(179).peer_id();
        let other = kp(180).peer_id();
        let state = server_with("srv-c14", &[(&me, "Alice"), (&other, "Bob")]);
        store.save_server_state("srv-c14", &serde_json::to_string(&state).unwrap()).unwrap();
        store.save_setting("notif:srv-c14", "all").unwrap();
        store.save_setting("notif:srv-c14:quiet", "mentions").unwrap();
        store.save_setting("notif:srv-c14:muted", "nothing").unwrap();
        let post = |cid: &str, mid: &str, text: &str| FetchedDm {
            from_peer: other.clone(),
            text: text.into(),
            timestamp: 1,
            message_id: mid.into(),
            image_path: None,
            server_id: Some("srv-c14".into()),
            channel_id: Some(cid.into()),
            mentions_me: fetched_post_mentions(&state, &me, text, None, &path, &pass),
            held: false,
            unread: false,
        };
        let kept: Vec<String> = filter_by_notification_level(
            vec![
                post("quiet", "q1", "spam for everyone who reads the banner"),
                post("quiet", "q2", "@Alice look at this"),
                post("quiet", "q3", "@everyone meeting"),
                post("muted", "m1", "@Alice even here"),
                post("open", "o1", "plain chatter"),
            ],
            &path,
            &pass,
        )
        .into_iter()
        .map(|m| m.message_id)
        .collect();
        assert_eq!(
            kept,
            vec!["q2", "q3", "o1"],
            "HOL-SEC-035: a mentions-only channel showed a post that does not mention us",
        );
    }

    /// lg-push35: a mentions-only channel banners a post naming us as the composer writes
    /// it: our profile name, spaces included, any case, punctuation after it. The server
    /// state holds a short id for every member (the owner too), never that name.
    #[test]
    fn a_mention_by_our_profile_name_banners_in_a_mentions_only_channel() {
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let me = kp(181).peer_id();
        let other = kp(182).peer_id();
        let mut state = crate::crdt::server_state::ServerState::new("srv-p35".into(), "s".into(), me.clone());
        state.members.insert(other.clone(), crate::crdt::server_state::MemberInfo {
            peer_id: other.clone(),
            display_name: crate::node::join_verdict::admission_name(&other),
        });
        assert!(state.members[&me].display_name.ends_with("..."), "the owner is named by a short id");
        store.save_server_state("srv-p35", &serde_json::to_string(&state).unwrap()).unwrap();
        store.save_setting("notif:srv-p35:quiet", "mentions").unwrap();
        store.save_profile(&me, "Vitalik Pro", "", "", 1, None, None, "", None, None, None, None, None, None, None).unwrap();
        let post = |mid: &str, text: &str| FetchedDm {
            from_peer: other.clone(),
            text: text.into(),
            timestamp: 1,
            message_id: mid.into(),
            image_path: None,
            server_id: Some("srv-p35".into()),
            channel_id: Some("quiet".into()),
            mentions_me: fetched_post_mentions(&state, &me, text, None, &path, &pass),
            held: false,
            unread: false,
        };
        let kept: Vec<String> = filter_by_notification_level(
            vec![
                post("p1", "hey @Vitalik Pro, look"),
                post("p2", "@vitalik pro"),
                post("p3", "@Vitalik Professional is someone else"),
                post("p4", "Vitalik Pro without the at"),
                post("p5", "mail me at x@Vitalik Pro"),
            ],
            &path,
            &pass,
        )
        .into_iter()
        .map(|m| m.message_id)
        .collect();
        assert_eq!(kept, vec!["p1", "p2"], "a mention by our profile name did not banner (or a non-mention did)");

        // "Vitalik Pro Max" is another member once this phone holds their profile; before
        // that the post may be about us, and a banner too many beats a missed one.
        let reads = |text: &str, reply: Option<&str>| fetched_post_mentions(&state, &me, text, reply, &path, &pass);
        assert!(reads("@Vitalik Pro Max hi", None), "a longer name this phone never learned took our mention");
        store.save_profile(&other, "Vitalik Pro Max", "", "", 1, None, None, "", None, None, None, None, None, None, None).unwrap();
        assert!(!reads("@Vitalik Pro Max hi", None), "a mention of a member whose name begins with ours bannered");
        assert!(reads("@Vitalik Pro hi", None));

        let opens = || crate::storage::messages::OPENS_ON_THIS_THREAD.with(|n| n.get());
        let before = opens();
        assert!(!reads("Vitalik Pro, a plain post", None));
        assert_eq!(opens(), before, "a post that can mention nobody opened the store");
    }

    /// t18: a server whose level was never set shows banners for mentions only, as its
    /// settings say; one set to "all" shows every post.
    #[test]
    fn t18_a_server_never_set_banners_mentions_only() {
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert_eq!(channel_notification_level(&store, None, "srv-unset", "c"), "mentions");
        store.save_setting("notif:srv-reset", "default").unwrap();
        assert_eq!(channel_notification_level(&store, None, "srv-reset", "c"), "mentions");
        store.save_setting("notif:srv-all", "all").unwrap();
        assert_eq!(channel_notification_level(&store, None, "srv-all", "c"), "all");
        store.save_setting("notif:srv-unset:loud", "all").unwrap();
        assert_eq!(channel_notification_level(&store, None, "srv-unset", "loud"), "all");
        // A level that will not read filters nothing: a dropped post reads as nothing new.
        store.conn_for_test().execute_batch("DROP TABLE app_settings").unwrap();
        assert_eq!(channel_notification_level(&store, None, "srv-unset", "c"), "all");
    }

    /// J4. The push payload names the server room, and a server we are not a
    /// member of must never be joined on its say-so.
    #[tokio::test]
    async fn a_channel_wake_for_a_server_we_do_not_hold_joins_nothing() {
        let (_tmp, path, pass) = temp_store();
        let me = kp(181);
        let mut olm = OlmManager::new();
        let mut mls = None;
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let proto = me.to_protobuf_encoding().unwrap();
        let fetched = run_fetch(
            "127.0.0.1:9", &me.peer_id(), &me.peer_id(), &proto, &pk_b64(&me), None,
            &kp(182).peer_id(), Some("a-server-we-never-joined"), Duration::from_secs(2),
            &mut olm, &mut mls, &crypto_store, &path, &pass,
        )
        .await;
        assert!(
            matches!(fetched.as_deref(), Ok([])),
            "a wake for a foreign server tried to connect: {:?}",
            fetched.err(),
        );
    }

    /// A phone that hides an age-restricted server fetches nothing for its wake, so no
    /// banner names it or shows its posts.
    #[tokio::test]
    async fn agegate_a_wake_for_a_hidden_server_fetches_nothing() {
        let (_tmp, path, pass) = temp_store();
        let me = kp(183);
        let sid = "srv-adult";
        let mut state = server_with(sid, &[(&me.peer_id(), "me")]);
        state.settings.insert(
            "is_nsfw".into(),
            crate::crdt::admin_lww::AdminLwwReg::new("true".into(), crate::crdt::hlc::HlcTimestamp::zero(""), 0),
        );
        crate::storage::MessageStore::open(&path, &pass).unwrap()
            .save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
        crate::node::age_gate::set_test_platform(Some(crate::node::age_gate::Platform::Ios));
        let mut olm = OlmManager::new();
        let mut mls = None;
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let proto = me.to_protobuf_encoding().unwrap();
        let fetched = run_fetch(
            "127.0.0.1:9", &me.peer_id(), &me.peer_id(), &proto, &pk_b64(&me), None,
            &kp(184).peer_id(), Some(sid), Duration::from_secs(2),
            &mut olm, &mut mls, &crypto_store, &path, &pass,
        )
        .await;
        crate::node::age_gate::set_test_platform(None);
        assert!(
            matches!(fetched.as_deref(), Ok([])),
            "a wake for a hidden server tried to connect: {:?}",
            fetched.err(),
        );
    }

    /// An empty answer tells the iOS extension the wake holds nothing, so it shows
    /// nothing: a server state or age gate this install cannot read is an error (the
    /// generic banner), never "not a member" or "hidden".
    #[tokio::test]
    async fn a_channel_wake_it_cannot_judge_is_an_error_not_an_empty_answer() {
        let me = kp(185);
        let proto = me.to_protobuf_encoding().unwrap();
        let fetch = |path: String, pass: String, sid: &'static str| {
            let proto = proto.clone();
            let me = kp(185);
            async move {
                let mut olm = OlmManager::new();
                let mut mls = None;
                let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
                crate::node::age_gate::set_test_platform(Some(crate::node::age_gate::Platform::Ios));
                let out = run_fetch(
                    "127.0.0.1:9", &me.peer_id(), &me.peer_id(), &proto, &pk_b64(&me), None,
                    &kp(186).peer_id(), Some(sid), Duration::from_secs(2),
                    &mut olm, &mut mls, &crypto_store, &path, &pass,
                )
                .await;
                crate::node::age_gate::set_test_platform(None);
                out
            }
        };

        let (_a, path, pass) = temp_store();
        crate::storage::MessageStore::open(&path, &pass).unwrap().save_server_state("srv-broken", "not a server").unwrap();
        let out = fetch(path, pass, "srv-broken").await;
        assert!(out.is_err(), "an unreadable server state read as not a member: {:?}", out.map(|v| v.len()));

        let (_b, path, pass) = temp_store();
        let state = server_with("srv-gate", &[(&me.peer_id(), "me")]);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.save_server_state("srv-gate", &serde_json::to_string(&state).unwrap()).unwrap();
        store.save_setting(crate::node::age_gate::PHONES_KEY, "{broken").unwrap();
        drop(store);
        let out = fetch(path, pass, "srv-gate").await;
        assert!(out.is_err(), "an unreadable age gate read as hidden: {:?}", out.map(|v| v.len()));
    }

    /// A-T12. A DM wake names its sender, and only our own identity or an accepted,
    /// unblocked friend is worth a room: anyone else is a stranger or a forged wake.
    #[tokio::test]
    async fn a_dm_wake_from_a_stranger_joins_nothing() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = temp_store();
        let me = kp(181);
        let mut olm = OlmManager::new();
        let mut mls = None;
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let proto = me.to_protobuf_encoding().unwrap();
        let fetched = run_fetch(
            "127.0.0.1:9", &me.peer_id(), &me.peer_id(), &proto, &pk_b64(&me), None,
            &kp(182).peer_id(), None, Duration::from_secs(2),
            &mut olm, &mut mls, &crypto_store, &path, &pass,
        )
        .await;
        assert!(
            matches!(fetched.as_deref(), Ok([])),
            "a stranger's DM wake tried to connect: {:?}",
            fetched.err(),
        );
    }

    /// A-T12. Who a DM wake may put us in a room with, the live node's nudge included.
    #[test]
    fn a_dm_wake_names_only_ourselves_or_a_friend() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (me, friend, pending, blocked) = (kp(191).peer_id(), kp(192).peer_id(), kp(193).peer_id(), kp(194).peer_id());
        store.save_friend(&friend, "accepted", "outgoing", 1).unwrap();
        store.save_friend(&pending, "pending", "incoming", 1).unwrap();
        store.save_friend(&blocked, "accepted", "outgoing", 1).unwrap();
        crate::node::blocklist::block(&blocked);
        let friend_dev = kp(195).peer_id();
        crate::node::resolver::update_many(&friend, [friend_dev.as_str()]);

        let room = |sender: &str| dm_wake_room(&store, &me, sender).unwrap();
        assert_eq!(room(&friend), Some(crate::node::types::dm_room_code(&me, &friend)));
        assert_eq!(room(&friend_dev), Some(crate::node::types::dm_room_code(&me, &friend)), "a friend's device");
        assert_eq!(room(&me), Some(crate::node::types::dm_room_code(&me, &me)), "our own identity");
        assert_eq!(room(&kp(196).peer_id()), None, "a stranger");
        assert_eq!(room(&pending), None, "a request we never accepted");
        assert_eq!(room(&blocked), None, "a blocked friend");
        // The iOS extension shows nothing for an empty answer: a friend list that will
        // not read must not pass for a stranger.
        store.conn_for_test().execute_batch("DROP TABLE friends").unwrap();
        assert!(dm_wake_room(&store, &me, &friend).is_err(), "an unreadable friend list read as a stranger");
        assert_eq!(dm_wake_room(&store, &me, &blocked), Ok(None), "a blocked sender needs no read");

        let api = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/network.rs")).unwrap();
        let start = api.find("pub fn nudge_live_dm_fetch(").expect("nudge_live_dm_fetch");
        let body = &api[start..start + api[start..].find("NodeCommand::JoinRoom").expect("its join")];
        assert!(body.contains("fetch::dm_wake_room("), "the live node's DM nudge joins a room for any wake");
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::clear_all();
    }

    /// lg-push35: the iOS extension is one process across many wakes and never hears the
    /// app's unblock; each wake warms from the store, which must lift a block it warmed
    /// before, or that friend's DMs read as "nothing new" (no banner) until iOS ends it.
    #[test]
    fn a_push_process_that_warmed_a_block_takes_its_lifting_from_the_store() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (me, friend) = (kp(197).peer_id(), kp(198).peer_id());
        store.save_friend(&friend, "accepted", "outgoing", 1).unwrap();
        let room = Some(crate::node::types::dm_room_code(&me, &friend));

        store.block_peer(&friend).unwrap();
        crate::node::resolver::warm_from_store(&store);
        assert_eq!(dm_wake_room(&store, &me, &friend), Ok(None), "a wake while blocked");
        // The app lifts the block in its own process; this one reads only the store.
        store.unblock_peer(&friend).unwrap();
        crate::node::resolver::warm_from_store(&store);
        assert_eq!(dm_wake_room(&store, &me, &friend), Ok(room.clone()), "a lifted block kept refusing the friend's wakes");
        assert!(push_sender_known(&store, &me, &friend, None), "a lifted block kept the friend unnamed");
        store.block_peer(&friend).unwrap();
        crate::node::resolver::warm_from_store(&store);
        assert_eq!(dm_wake_room(&store, &me, &friend), Ok(None), "a block made again was not warmed");
        crate::node::blocklist::clear_for_test();
        crate::node::resolver::clear_all();
    }

    /// lg-push35: a device its owner's recovery brought back is heard again by the iOS
    /// extension that warmed its removal, as a lifted block is; a removal still stored,
    /// and every mark of an unreadable store, stands.
    #[test]
    fn a_push_process_that_warmed_a_removal_takes_its_recovery_from_the_store() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let wake = || {
            crate::node::resolver::warm_from_store(&store);
            crate::node::resolver::take_revoked_from(&store);
        };
        let (friend, device, gone) = (kp(194).peer_id(), kp(195).peer_id(), kp(196).peer_id());
        store.record_revoked_devices(&friend, &[device.clone(), gone.clone()]).unwrap();
        wake();
        assert!(crate::node::resolver::is_revoked(&device), "a wake while removed");
        // The app follows the friend's recovery in its own process.
        store.clear_revoked_devices(&friend, std::slice::from_ref(&device)).unwrap();
        wake();
        assert!(!crate::node::resolver::is_revoked(&device), "a device brought back stayed refused in the push process");
        assert!(crate::node::resolver::is_revoked_by(&friend, &gone), "a removal that stands was lifted");

        rusqlite::Connection::open(&path).unwrap()
            .execute_batch(&format!("PRAGMA key = \"x'{pass}'\"; DROP TABLE revoked_marks;"))
            .unwrap();
        crate::node::resolver::take_revoked_from(&store);
        assert!(crate::node::resolver::is_revoked(&gone), "marks that would not read were dropped");
        crate::node::resolver::clear_all();

        let nse = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/push_enrich.rs"))
            .unwrap()
            .replace("\r\n", "\n");
        let body = nse[nse.find("fn fetch_and_decrypt(").unwrap()..].split("\n}\n").next().unwrap();
        assert!(
            body.find("warm_from_store(").unwrap() < body.find("take_revoked_from(").expect("the extension keeps old marks"),
            "the marks are replaced before the warm adds to them",
        );
    }

    /// C11 on the push path: a DM is stored exactly as signed or not at all. The
    /// 4,000-byte clamp cut a full composer of Cyrillic in half, and the clipped
    /// row then failed its signature on every device it was served to.
    #[test]
    fn push_dm_is_stored_whole_or_dropped_never_clipped() {
        let _g = crate::node::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (alice, bob) = (kp(164), kp(165));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let push = |mid: &str, text: &str| {
            let extras = SignedExtras { mid: Some(mid), order_us: Some(1_000_000), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &extras, text);
            let inner = DirectMessagePayload {
                text: text.into(), ts: 1_000, sig, pk, mid: Some(mid.into()), reply_to: None,
                file_id: None, link_preview: None, convo: None, order_us: Some(1_000_000), album: None,
                rd: None, blob_pin: None, msg_ext: None
            };
            handle_direct_message(&b, &b, &a, "a-dev", inner, &path, &pass)
        };
        let stored = |mid: &str| {
            crate::storage::MessageStore::open(&path, &pass).unwrap().get_dm_message_sig_row(mid).map(|r| r.text)
        };

        let long = "я".repeat(4_000);
        assert_eq!(push("long", &long).map(|f| f.text).as_ref(), Some(&long));
        assert_eq!(stored("long").as_ref(), Some(&long));

        let over = "x".repeat(crate::node::crypto_handler::MAX_MESSAGE_BYTES + 1);
        assert!(push("over", &over).is_none());
        assert_eq!(stored("over"), None);
    }

    /// A-T02. A session the push process builds is the one the app loads later, so a
    /// PreKey whose identity key its sending device did not sign opens nothing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_push_prekey_opens_only_with_its_senders_own_proof() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let (alice, bob, carol) = (kp(174), kp(175), kp(176));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let mut alice_olm = OlmManager::new();
        let otk = alice_olm.generate_one_time_key();
        let mut bob_olm = OlmManager::new();
        bob_olm.create_outbound_session(&a, &alice_olm.identity_key_base64(), &otk).unwrap();
        let extras = SignedExtras { mid: Some("t02"), order_us: Some(1_000_000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &extras, "hi");
        let envelope = serde_json::to_string(&MessageEnvelope::DirectMessage {
            inner: Box::new(DirectMessagePayload {
                text: "hi".into(), ts: 1_000, sig, pk, mid: Some("t02".into()), reply_to: None,
                file_id: None, link_preview: None, convo: None, order_us: Some(1_000_000), album: None,
                rd: None, blob_pin: None, msg_ext: None
            }),
        })
        .unwrap();
        let (message_type, ciphertext) = bob_olm.encrypt(&a, envelope.as_bytes()).unwrap();
        assert_eq!(message_type, 0, "the first message is a PreKey");
        let key = bob_olm.identity_key_base64();
        let frame = |proof: (Option<String>, Option<String>)| {
            serde_json::to_string(&HavenMessage::Encrypted {
                message_type,
                body: OlmManager::encode_base64(&ciphertext),
                identity_key: Some(key.clone()),
                identity_sig: proof.0,
                identity_pk: proof.1,
            })
            .unwrap()
        };
        let payload = crate::node::crypto_handler::olm_identity_signing_payload(&b, &key);
        let by = |k: &NativeKeypair| crate::node::crypto_handler::sign_message(k, &pk_b64(k), &payload);

        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let now = crate::node::frame_auth::now_ms();
        for (proof, what) in [((None, None), "no proof"), (by(&carol), "another device's proof")] {
            assert!(
                try_decrypt_dm(&b, &frame(proof), now, &mut alice_olm, &crypto_store, &path, &pass, &a, &a).0.is_none(),
                "a push PreKey with {what} was opened",
            );
            assert!(!alice_olm.has_session(&b), "a push PreKey with {what} built a session");
        }
        assert!(
            try_decrypt_dm(&b, &frame(by(&bob)), now, &mut alice_olm, &crypto_store, &path, &pass, &a, &a).0.is_some(),
            "the sender's own proof opens the same PreKey",
        );
        crate::node::resolver::clear_all();
    }

    /// Section 13 in the push fetch: a fetched post keeps its device proof only when the
    /// proof is for this post, its words included, so the rows it serves back later never
    /// carry a proof that proves nothing.
    #[test]
    fn a_fetched_post_keeps_only_a_proof_that_proves_it() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (author, me, device) = (kp(181), kp(182), kp(183));
        let (a, m) = (author.peer_id(), me.peer_id());
        let sid = "srv-b15-fetch";
        let state = server_with(sid, &[(&a, "Ann"), (&m, "Me")]);
        let cid = state.channels.keys().next().expect("the founder's channel").clone();
        let fetched = |mid: &str, proof_text: &str| {
            let ts = crate::node::frame_auth::now_ms();
            let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "ch", &format!("{sid}:{cid}"), &a, ts, &extras, "hello");
            let version = crate::node::post_proof::Version { sid, cid: &cid, sender: &a, ts, edited_at: None, text: proof_text, x: &extras };
            let dev = crate::node::post_proof::sign(&device, &version);
            let _ = insert_channel_row(
                &path, &pass, sid, &cid, &a, "hello", ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None,
                Some(ts * 1000), None, crate::storage::messages::RowV4::NONE, None, dev.as_deref(),
            );
            assert!(store.channel_message_exists(mid), "the fetch stores the post");
            store.channel_post_proofs(&[mid]).get(mid).map(|d| d.device.clone())
        };
        assert_eq!(fetched("b15-proven", "hello"), Some(device.peer_id()), "the post's own proof is kept");
        assert_eq!(fetched("b15-other", "other words"), None, "a proof for other words is kept");
        crate::node::resolver::clear_all();
    }

    /// HOL-SEC-241: a channel post with no message id has no key to deduplicate it by,
    /// so every path refuses it before it writes or shows anything: live (the Olm and
    /// MLS arms share one handler), a sync page and the push fetch's MLS arm. The store
    /// refuses the row as well, so each case also checks what its path alone would leave
    /// behind: an event, an item vouching for a page, a banner. Each case has an honest
    /// control that does land.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_channel_post_without_a_message_id_is_stored_by_no_path() {
        use crate::crypto::mls_manager_test_keys::{bound, keypair};
        use crate::node::types::SyncMessageItem;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        // The author is the master of `bound(1, 2)`, we the master of `bound(3, 4)`.
        let (author, me) = (keypair(1), keypair(3));
        let (a, m) = (author.peer_id(), me.peer_id());
        let sid = "ab".repeat(16);
        let mut state = server_with(&sid, &[(&a, "Ann"), (&m, "Me")]);
        let cid = state.channels.keys().next().expect("the founder's channel").clone();
        state.channels.get_mut(&cid).unwrap().is_public = true;
        store.save_server_state(&sid, &serde_json::to_string(&state).unwrap()).unwrap();
        let (context, author_pk) = (format!("{sid}:{cid}"), pk_b64(&author));
        let signed = |mid: Option<&str>, ts: i64| {
            let extras = SignedExtras { mid, order_us: Some(ts * 1000), ..SignedExtras::default() };
            sign_message_versioned(&author, &author_pk, "ch", &context, &a, ts, &extras, "hello")
        };
        let rows = || store.count_channel_messages(&sid, &cid);
        let mut stamp = crate::node::frame_auth::now_ms() - 60_000;
        let mut next_ts = || {
            stamp += 10;
            stamp
        };
        let mut leaks: Vec<&'static str> = Vec::new();
        let mut check = |path: &'static str, landed: bool, honest_landed: bool, before: u32, after: u32| {
            assert!(honest_landed, "{path}: control, the honest post did not land");
            if landed || after != before {
                leaks.push(path);
            }
        };

        // Live, as every transport's arm hands it in.
        let (tx, mut rx) = tokio::sync::mpsc::channel(16);
        let live = async |mid: Option<&str>, ts: i64| {
            let (sig, pk) = signed(mid, ts);
            crate::node::message_ops::handle_envelope_channel_message(
                &tx, &me, Some(&state), &mut crate::node::message_ops::SlowModeClock::default(), &m, a.clone(), sid.clone(),
                cid.clone(), "hello".into(), ts, sig, pk, mid.map(String::from), None, None, None, Some(ts * 1000), None,
                None, (None, None), &path, &pass,
            )
            .await;
        };
        live(Some("sec241-live"), next_ts()).await;
        let honest = rx.try_recv().is_ok();
        let before = rows();
        live(None, next_ts()).await;
        live(Some(""), next_ts()).await;
        check("live", rx.try_recv().is_ok(), honest, before, rows());

        // A sync page: the item lands nowhere and vouches for nothing.
        let item = |mid: Option<&str>, ts: i64| -> SyncMessageItem {
            let (sig, pk) = signed(mid, ts);
            serde_json::from_value(serde_json::json!({ "s": a, "t": "hello", "ts": ts, "mid": mid, "order_us": ts * 1000, "sig": sig, "pk": pk }))
                .unwrap()
        };
        let synced = |it: &SyncMessageItem| {
            crate::node::sync_handler::ingest_synced_channel_item_judged(&store, &sid, &cid, it, &m, &mut PkCache::new()).2
        };
        let honest = synced(&item(Some("sec241-sync"), next_ts()));
        let before = rows();
        let id_less = item(None, next_ts());
        let landed = synced(&id_less) | synced(&id_less) | synced(&item(Some(""), next_ts()));
        check("sync", landed, honest, before, rows());

        // The push fetch's MLS arm, from the author's leaf in the server's group.
        let (mut sender, _) = bound(1, 2);
        sender.create_group(&sid).unwrap();
        let (receiver, receiver_dev) = bound(3, 4);
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let package = crate::node::crypto_handler::mint_key_package(&receiver, &crypto_store).unwrap();
        let welcome = sender.add_members_batch(&sid, &[(receiver_dev, package)]).unwrap().1;
        sender.merge_pending_commit(&sid).unwrap();
        let mut mls = Some(receiver);
        mls.as_mut().unwrap().join_from_welcome(&sid, &welcome).unwrap();
        let mut mls_post = |mid: Option<&str>, ts: i64| {
            let (sig, pk) = signed(mid, ts);
            let envelope = MessageEnvelope::ChannelMessage {
                inner: Box::new(ChannelMessagePayload {
                    sid: sid.clone(), cid: cid.clone(), text: "hello".into(), ts, sig, pk, mid: mid.map(String::from),
                    reply_to: None, file_id: None, link_preview: None, order_us: Some(ts * 1000), album: None, dev: None,
                    blob_pin: None, msg_ext: None,
                }),
            };
            let body = sender.encrypt(&sid, serde_json::to_string(&envelope).unwrap().as_bytes()).unwrap();
            let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
                server_id: sid.clone(),
                body: base64::engine::general_purpose::STANDARD.encode(body),
                channel_id: None,
            })
            .unwrap();
            try_process_channel_msg(&frame, &mut mls, &mut Vec::new(), &path, &pass, &m).is_some()
        };
        let honest = mls_post(Some("sec241-mls"), next_ts());
        let before = rows();
        let landed = mls_post(None, next_ts()) | mls_post(Some(""), next_ts());
        check("push mls", landed, honest, before, rows());

        assert!(leaks.is_empty(), "an id-less channel post landed through {leaks:?}");
        crate::node::resolver::clear_all();
    }

    /// In slow mode the push process keeps an album whole, in any order, as the live node
    /// does, and still refuses a new post behind it and a text that names the album.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_pushed_album_is_one_post_in_slow_mode() {
        use crate::crypto::mls_manager_test_keys::{bound, keypair};
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (author, me, owner) = (keypair(1), keypair(3), kp(192).peer_id());
        let (a, m) = (author.peer_id(), me.peer_id());
        let sid = "cd".repeat(16);
        let mut state = server_with(&sid, &[(&owner, "Owner"), (&a, "Ann"), (&m, "Me")]);
        let cid = state.channels.keys().next().expect("the founder's channel").clone();
        state.channels.get_mut(&cid).unwrap().slow_mode = 300;
        store.save_server_state(&sid, &serde_json::to_string(&state).unwrap()).unwrap();
        let (context, author_pk) = (format!("{sid}:{cid}"), pk_b64(&author));

        let (mut sender, _) = bound(1, 2);
        sender.create_group(&sid).unwrap();
        let (receiver, receiver_dev) = bound(3, 4);
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let package = crate::node::crypto_handler::mint_key_package(&receiver, &crypto_store).unwrap();
        let welcome = sender.add_members_batch(&sid, &[(receiver_dev, package)]).unwrap().1;
        sender.merge_pending_commit(&sid).unwrap();
        let mut mls = Some(receiver);
        mls.as_mut().unwrap().join_from_welcome(&sid, &welcome).unwrap();

        let t = crate::node::frame_auth::now_ms() - 5_000;
        let album = "11111111-1111-4111-8111-111111111111";
        let mut kept = |mid: &str, ts: i64, file_id: Option<&str>, album: Option<&str>| {
            let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), file_id, album, ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&author, &author_pk, "ch", &context, &a, ts, &extras, "hello");
            let envelope = MessageEnvelope::ChannelMessage {
                inner: Box::new(ChannelMessagePayload {
                    sid: sid.clone(), cid: cid.clone(), text: "hello".into(), ts, sig, pk, mid: Some(mid.into()),
                    reply_to: None, file_id: file_id.map(String::from), link_preview: None, order_us: Some(ts * 1000),
                    album: album.map(String::from), dev: None, blob_pin: None, msg_ext: None,
                }),
            };
            let body = sender.encrypt(&sid, serde_json::to_string(&envelope).unwrap().as_bytes()).unwrap();
            let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
                server_id: sid.clone(),
                body: base64::engine::general_purpose::STANDARD.encode(body),
                channel_id: None,
            })
            .unwrap();
            let _ = try_process_channel_msg(&frame, &mut mls, &mut Vec::new(), &path, &pass, &m);
            store.channel_message_exists(mid)
        };
        assert!(kept("p2", t + 10, Some("f2"), Some(album)));
        assert!(kept("p1", t, Some("f1"), Some(album)), "a wake dropped a file of an album it already read from");
        assert!(kept("p3", t + 20, Some("f3"), Some(album)));
        assert!(!kept("text", t + 30, None, Some(album)), "a text rode in on an album");
        assert!(!kept("next", t + 40, Some("f4"), None), "a new post inside the window");
        crate::node::resolver::clear_all();
    }

    /// A push process never heard Dart's `set_relay_url`: an empty relay (the NSE, a
    /// cold Android fetch process) means the relay this install uses, from its own
    /// database, never the official one (a self-hosted install's wakes must not knock there).
    #[tokio::test]
    async fn w4_iospush_a_fetch_with_no_relay_given_dials_the_installs_own_relay() {
        let (_tmp, path, pass) = temp_store();
        let me = kp(185);
        let sid = "srv-own-relay";
        let state = server_with(sid, &[(&me.peer_id(), "me")]);
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let own = listener.local_addr().unwrap().to_string();
        {
            let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
            store.save_server_state(sid, &serde_json::to_string(&state).unwrap()).unwrap();
            store.save_setting(RELAY_DOMAIN_KEY, &own).unwrap();
        }
        let mut olm = OlmManager::new();
        let mut mls = None;
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let proto = me.to_protobuf_encoding().unwrap();
        let (id, pk, sender) = (me.peer_id(), pk_b64(&me), kp(186).peer_id());
        let fetch = run_fetch(
            "", &id, &id, &proto, &pk, None,
            &sender, Some(sid), Duration::from_secs(2),
            &mut olm, &mut mls, &crypto_store, &path, &pass,
        );
        let dialed = tokio::time::timeout(Duration::from_secs(3), listener.accept());
        let (_fetched, dialed) = tokio::join!(fetch, dialed);
        assert!(matches!(dialed, Ok(Ok(_))), "the fetch never dialed the relay this install uses");
        assert_eq!(fetch_relay_domain("relay.example.org", &path, &pass).as_deref(), Ok("relay.example.org"), "a relay given wins");
    }

    /// Under the fleet's marker beside the database, a push fetch never dials the official
    /// relay, which is what an unstamped fleet phone's wake would otherwise reach.
    #[tokio::test]
    #[cfg(debug_assertions)]
    async fn a_fleet_fetch_refuses_the_official_relay_before_it_dials() {
        let (_tmp, path, pass) = temp_store();
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        let dir = std::path::Path::new(&path).parent().unwrap();
        std::fs::write(dir.join(crate::node::fleet_relay_guard::MARKER), "on\n").unwrap();
        let me = kp(187);
        let mut olm = OlmManager::new();
        let mut mls = None;
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let proto = me.to_protobuf_encoding().unwrap();
        let (id, pk, sender) = (me.peer_id(), pk_b64(&me), kp(188).peer_id());
        // A name under the official suffix that no relay answers, so even a broken guard
        // reaches nothing of production's.
        let fetched = run_fetch(
            "fleet-guard-probe.invalid.anonlisten.com", &id, &id, &proto, &pk, None,
            &sender, None, Duration::from_secs(2),
            &mut olm, &mut mls, &crypto_store, &path, &pass,
        )
        .await;
        assert!(fetched.as_ref().is_err_and(|e| e.contains("PRODUCTION RELAY GUARD")), "{:?}", fetched.map(|v| v.len()));
    }

    /// Only a database that reads and holds no choice means the official relay: one that
    /// cannot be read refuses the fetch (review LOW-6).
    #[test]
    fn w4_iospush_an_unreadable_relay_choice_refuses_the_fetch() {
        let (_tmp, path, pass) = temp_store();
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert_eq!(fetch_relay_domain("", &path, &pass).as_deref(), Ok(OFFICIAL_RELAY), "no choice saved");
        assert!(fetch_relay_domain("", &path, &"cd".repeat(32)).is_err(), "an unreadable database dialed a relay");
    }

    // a17-pushpres
    /// A wake whose relay copy is a DM this device already holds (the app read it
    /// live; a session's unacked ring handed over to the offline buffer) shows no
    /// banner, while two copies inside one fetch still show once.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a17_a_push_never_banners_a_dm_this_device_already_holds() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let first = push.fetch(&push.dm("a17-held", None)).expect("a new DM opens");
        assert_eq!(merge_fetched_messages(vec![first]).len(), 1, "a new DM banners");

        let again = push.fetch(&push.dm("a17-held", None));
        let banners = merge_fetched_messages(again.into_iter().collect());
        assert!(banners.is_empty(), "a DM this device already held bannered again");

        let fresh = push.fetch(&push.dm("a17-twice", None)).expect("a new DM opens");
        let copy = push.fetch(&push.dm("a17-twice", None));
        let banners = merge_fetched_messages(std::iter::once(fresh).chain(copy).collect());
        assert_eq!(banners.len(), 1, "two copies in one fetch banner once");
        crate::node::resolver::clear_all();
    }

    /// An image's header and its caption share one id: whichever wrote the row in
    /// this fetch, the pair banners once, with the caption and the picture.
    #[test]
    fn a17_an_image_and_its_caption_from_one_fetch_banner_once() {
        let entry = |text: &str, image: Option<&str>, held: bool| FetchedDm {
            from_peer: "b".into(),
            text: text.into(),
            timestamp: 1,
            message_id: "a17-img".into(),
            image_path: image.map(String::from),
            server_id: None,
            channel_id: None,
            mentions_me: false,
            held,
            unread: false,
        };
        for (first, second) in [
            (entry("[file:f1]", Some("p"), false), entry("the photo", None, true)),
            (entry("the photo", None, false), entry("[file:f1]", Some("p"), true)),
        ] {
            let banners = merge_fetched_messages(vec![first, second]);
            assert_eq!(banners.len(), 1, "the pair from one fetch must banner once");
            assert_eq!((banners[0].text.as_str(), banners[0].image_path.as_deref()), ("the photo", Some("p")));
        }
        let held = merge_fetched_messages(vec![entry("[file:f1]", Some("p"), true), entry("the photo", None, true)]);
        assert!(held.is_empty(), "a pair this device already held bannered");
        // A file seen first only by its header, then its caption: the caption shows.
        let header_only = FetchedDm::unread("b", None, None).named(Some("a17-img"));
        let banners = merge_fetched_messages(vec![header_only, entry("the photo", None, false)]);
        assert_eq!(banners.len(), 1);
        assert!(!banners[0].unread && banners[0].text == "the photo", "the caption read beside its header stayed unread");
    }

    // rev-a17: a real DM the fetch cannot open must not read as "nothing new".
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn rev_a17_a_real_dm_the_fetch_cannot_open_is_not_nothing_new() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        // Bob's second device opens a session on a one-time key this phone never minted
        // (a session crossing, a stale key list): a real DM the fetch cannot read.
        let mut b2_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut b2_olm, &push.b2);
        let stray_otk = OlmManager::new().generate_one_time_key();
        b2_olm.create_outbound_session(&push.a_dev, &push.alice_olm.identity_key_base64(), &stray_otk).unwrap();
        let json = serde_json::to_string(&push.dm("rev-a17-unread", None)).unwrap();
        let (message_type, ciphertext) = b2_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        let msg = crate::node::crypto_handler::encrypted_frame(&b2_olm, message_type, &ciphertext);
        let room = "rev-a17-dm-room";
        let sealed = crate::node::frame_auth::seal(&push.b2, room, &push.a_dev, &serde_json::to_vec(&msg).unwrap());
        let mut data = vec![0x06];
        data.extend_from_slice(format!("{room}\0{}\0", push.b2.peer_id()).as_bytes());
        data.extend_from_slice(&sealed);
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
        let mut wake = Wake::dm(&push.bm.peer_id());
        let mut messages = Vec::new();
        handle_binary_frame(
            &data, &mut wake, &mut push.alice_olm, &mut None, &mut Vec::new(), &crypto_store, &path, &pass, &a_dev, &a,
            &mut messages,
        );
        let kept = push.store().take_fetch_kept(room, crate::node::frame_auth::now_ms()).unwrap();
        assert_eq!(kept.len(), 1, "precondition: the unread DM was kept for the app");
        let answer = merge_fetched_messages(messages);
        assert!(
            !answer.is_empty(),
            "a real DM the fetch could not open answered `[]`, which the NSE files as a quiet 'nothing new' entry and Android posts nothing for"
        );
        crate::node::resolver::clear_all();
    }

    // rev-a17 (Vitalik's sequence): a video read in the chat, the app swiped away, then
    // a wake whose relay copies are that video's caption DM, its FileHeader and a
    // file-transfer frame: nothing banners. A NEW video's caption still does.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn rev_a17_a_watched_video_replayed_after_a_swipe_banners_nothing() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let video_dm = |push: &B3Push, mid: &str, fid: &str| {
            let (ts, order_us) = (1_000, 1_000_000);
            let extras = SignedExtras { mid: Some(mid), file_id: Some(fid), order_us: Some(order_us), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&push.bm, &pk_b64(&push.bm), "dm", &push.a, &push.bm.peer_id(), ts, &extras, "watch this");
            MessageEnvelope::DirectMessage {
                inner: Box::new(DirectMessagePayload {
                    text: "watch this".into(), ts, sig, pk, mid: Some(mid.into()), reply_to: None,
                    file_id: Some(fid.into()), link_preview: None, convo: None, order_us: Some(order_us), album: None, rd: None,
                    blob_pin: None, msg_ext: None,
                }),
            }
        };
        let header = |push: &B3Push, mid: &str, fid: &str| MessageEnvelope::FileHeader {
            inner: Box::new(serde_json::from_value(serde_json::json!({
                "fid": fid, "name": "clip.mp4", "ext": "mp4", "mime": "video/mp4", "size": 4_000_000, "chunks": 62,
                "ts": 1_000, "mid": mid, "author": push.bm.peer_id(),
            })).unwrap()),
        };
        // The live app stored the video's message while the person watched it.
        let live = push.fetch(&video_dm(&push, "rev-a17-vid", "rev-a17-f1")).expect("the video's message lands");
        assert!(!live.held);

        // After the swipe the relay hands the device copies of what it already has.
        let mut wake = Vec::new();
        wake.extend(push.fetch(&video_dm(&push, "rev-a17-vid", "rev-a17-f1")));
        wake.extend(push.fetch(&header(&push, "rev-a17-vid", "rev-a17-f1")));
        wake.extend(push.fetch(&MessageEnvelope::SessionAck));
        assert!(merge_fetched_messages(wake).is_empty(), "a video already watched bannered again");

        // A new video behind the same kind of wake still banners once.
        let mut fresh = Vec::new();
        fresh.extend(push.fetch(&header(&push, "rev-a17-vid2", "rev-a17-f2")));
        fresh.extend(push.fetch(&video_dm(&push, "rev-a17-vid2", "rev-a17-f2")));
        assert_eq!(merge_fetched_messages(fresh).len(), 1, "a new video must banner");

        // A new video whose caption DM has not reached the relay yet: only its header.
        let header_only = push.fetch(&header(&push, "rev-a17-vid3", "rev-a17-f3"));
        assert!(
            !merge_fetched_messages(header_only.into_iter().collect()).is_empty(),
            "a NEW video seen only by its header answered `[]`: the NSE files it as 'nothing new'"
        );
        crate::node::resolver::clear_all();
    }

    /// What a push process shows: an empty answer only when nothing is new; a fetch
    /// that read nothing but saw something it could not read is an error, so the
    /// caller keeps its loud banner; anything read is shown without the unread marks.
    #[test]
    fn a17_only_an_empty_answer_means_nothing_new() {
        let read = |mid: &str| FetchedDm {
            from_peer: "b".into(), text: "hi".into(), timestamp: 1, message_id: mid.into(), image_path: None,
            server_id: None, channel_id: None, mentions_me: false, held: false, unread: false,
        };
        assert!(banner_answer(Vec::new()).is_ok_and(|a| a.is_empty()), "nothing at all is nothing new");
        assert!(banner_answer(vec![FetchedDm::unread("b", None, None)]).is_err(), "an unread frame read as nothing new");
        let mixed = banner_answer(vec![FetchedDm::unread("b", None, None), read("m1")]).expect("something was read");
        assert_eq!(mixed.iter().map(|m| m.message_id.as_str()).collect::<Vec<_>>(), vec!["m1"]);
    }

    /// Only a fetch the relay answered and that then went quiet read the room to its
    /// end; a broken socket or a join never answered may have left a message behind.
    #[test]
    fn a17_a_fetch_that_did_not_read_the_room_to_its_end_is_not_nothing_new() {
        assert!(read_the_room(true, FetchEnd::Quiet));
        assert!(!read_the_room(true, FetchEnd::Broken));
        assert!(!read_the_room(false, FetchEnd::Quiet));
    }

    /// What a relay sends a fetch socket: no `members` (it is told nothing about the
    /// room), the frames it held, then the Pong to the Ping behind our join. Only that
    /// Pong answers the join; a refusal of the join undoes it.
    #[test]
    fn a17r3_the_pong_behind_the_join_is_the_relays_answer() {
        let pong = |j: &JoinAnswer| match j.ping() {
            Message::Ping(p) => p.to_vec(),
            other => panic!("the join's question is a Ping, not {other:?}"),
        };
        let mut join = JoinAnswer::new();
        assert!(!join.answered(), "a join nobody answered");
        join.on_pong(b"someone else's");
        assert!(!join.answered(), "a Pong to another Ping answered the join");
        let ours = pong(&join);
        join.on_pong(&ours);
        assert!(join.answered(), "the relay's Pong behind its replay did not count as the join's answer");
        assert_ne!(ours, pong(&JoinAnswer::new()), "two fetches ask with one payload");

        assert!(!handle_text_frame(r#"{"type":"members","room":"r1","peers":[]}"#, "r1"));
        assert!(!handle_text_frame(r#"{"type":"room_denied","room":"r2"}"#, "r1"), "another room's refusal");
        assert!(handle_text_frame(r#"{"type":"room_denied","room":"r1"}"#, "r1"));
        assert!(handle_text_frame(r#"{"type":"error","error":"Too many rooms"}"#, "r1"));
        join.refused = true;
        assert!(!join.answered(), "a refused join read the room");
    }

    /// A DM this build opens but cannot read (a newer sender's new kind) may be a
    /// message: it marks the answer unread, never nothing new.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a17r3_a_dm_this_build_cannot_parse_is_not_nothing_new() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let (shown, _) = push.read_text(r#"{"type":"AKindFromANewerBuild","text":"hi"}"#);
        assert!(shown.is_some_and(|m| m.unread), "a DM this build could not parse answered nothing new");
        crate::node::resolver::clear_all();
    }

    /// A channel wake whose settings cannot be read now (a busy or locked database) shows
    /// what it read rather than nothing.
    #[test]
    fn a17r3_a_channel_wake_whose_settings_will_not_open_keeps_what_it_read() {
        let (_tmp, path, pass) = temp_store();
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        let post = FetchedDm {
            text: "hello".into(),
            message_id: "m1".into(),
            unread: false,
            ..FetchedDm::unread("b", Some("srv".into()), Some("ch".into()))
        };
        let unread = FetchedDm::unread("b", Some("srv".into()), Some("ch".into()));
        let kept = filter_by_notification_level(vec![post, unread], &path, &"cd".repeat(32));
        assert_eq!(kept.len(), 2, "an unreadable settings store dropped the wake's posts");
    }

    /// A post that opens in a group we hold but that this build cannot read (a body that
    /// is no base64, a newer sender's new kind) may be new: unread, never nothing new.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a17r3_a_post_this_build_cannot_parse_is_not_nothing_new() {
        use crate::crypto::mls_manager_test_keys::bound;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let (_tmp, path, pass) = temp_store();
        let sid = "ab".repeat(16);
        let (mut sender, _) = bound(1, 2);
        sender.create_group(&sid).unwrap();
        let (receiver, receiver_dev) = bound(3, 4);
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let package = crate::node::crypto_handler::mint_key_package(&receiver, &crypto_store).unwrap();
        let welcome = sender.add_members_batch(&sid, &[(receiver_dev, package)]).unwrap().1;
        sender.merge_pending_commit(&sid).unwrap();
        let mut mls = Some(receiver);
        mls.as_mut().unwrap().join_from_welcome(&sid, &welcome).unwrap();
        let me = kp(3).peer_id();
        let frame = |body: String| {
            serde_json::to_string(&HavenMessage::MlsChannelMessage { server_id: sid.clone(), body, channel_id: None }).unwrap()
        };
        let newer = sender.encrypt(&sid, br#"{"type":"AKindFromANewerBuild"}"#).unwrap();
        let newer = base64::engine::general_purpose::STANDARD.encode(newer);
        let read = try_process_channel_msg(&frame(newer), &mut mls, &mut Vec::new(), &path, &pass, &me);
        assert!(read.is_some_and(|m| m.unread), "a post this build could not parse answered nothing new");
        let junk = try_process_channel_msg(&frame("not base64 !".into()), &mut mls, &mut Vec::new(), &path, &pass, &me);
        assert!(junk.is_some_and(|m| m.unread), "a post whose body did not decode answered nothing new");
        crate::node::resolver::clear_all();
    }

    /// The fetch asks right behind its join, and the Pong it reads is the join's answer:
    /// without either every fetch reads as unread (the R2-1 bug), and no unit sees it.
    #[test]
    fn a17r3_the_fetch_asks_right_behind_its_join() {
        let code = include_str!("fetch.rs").replace("\r\n", "\n");
        let body = &code[code.find("pub(crate) async fn run_fetch(").unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        let join = body.find("plain_join_text(&room)").expect("the fetch joins");
        let ask = body.find("write.send(join.ping())").expect("the fetch asks behind its join");
        let read = body.find("loop {").expect("the read loop");
        assert!(join < ask && ask < read, "the Ping must follow the join, before anything is read");
        assert!(body.contains("Message::Pong(payload) => join.on_pong(&payload)"), "the read loop drops the Pong");
        assert!(body.contains("read_the_room(join.answered(), end)"), "the verdict ignores the join's answer");
    }

    /// Once the relay answered the join, all it held was read: only a short wait for a
    /// sender still online, never the whole deadline for a first message.
    #[test]
    fn a17r3_an_answered_join_waits_only_for_stragglers() {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(18);
        assert!(next_wait(&[], deadline, false).unwrap() > Duration::from_secs(10), "an unanswered join waits for its answer");
        let empty = next_wait(&[], deadline, true).unwrap();
        assert!(empty <= IDLE_ANSWERED_EMPTY, "an answered join with nothing held waited on");
        assert!(empty > IDLE_AFTER_FIRST + Duration::from_millis(1000), "a quiet answer gives the relay's 1 s sweep and jitter time to close a refused socket");
        let caption = FetchedDm { text: "[file:f1]".into(), ..FetchedDm::unread("b", None, None) };
        assert!(next_wait(&[caption], deadline, true).unwrap() > Duration::from_secs(10), "an image still on its way");
    }

    /// Over a real WebSocket: a Ping written right behind the join comes back as a Pong
    /// AFTER every frame the server wrote while handling the join, as the relay does
    /// (test_relay_live.cpp `fetch_pong_after_replay` proves the relay's half).
    #[tokio::test]
    async fn a17r3_the_pong_comes_back_after_what_the_join_replayed() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let relay = tokio::spawn(async move {
            let (tcp, _) = listener.accept().await.unwrap();
            let ws = tokio_tungstenite::accept_async(tcp).await.unwrap();
            let (mut w, mut r) = ws.split();
            assert!(matches!(r.next().await, Some(Ok(Message::Text(_)))), "the join comes first");
            for n in 0..3u8 {
                w.send(Message::Binary(vec![0x06, n].into())).await.unwrap();
            }
            // Reading answers the Ping (tungstenite replies by itself, as uWS does).
            while let Some(Ok(_)) = r.next().await {}
        });
        let (ws, _) = tokio_tungstenite::connect_async(format!("ws://{addr}")).await.unwrap();
        let (mut write, mut read) = ws.split();
        write.send(Message::Text(ws_client::plain_join_text("r1").into())).await.unwrap();
        let mut join = JoinAnswer::new();
        write.send(join.ping()).await.unwrap();
        let mut before_answer = 0;
        let end = loop {
            match next_ws_frame(&mut read, Duration::from_secs(2), 0).await {
                Ok(Message::Binary(_)) if !join.answered() => before_answer += 1,
                Ok(Message::Pong(p)) => join.on_pong(&p),
                Ok(_) => {}
                Err(quiet) => break if quiet { FetchEnd::Quiet } else { FetchEnd::Broken },
            }
        };
        assert!(join.answered(), "the Pong never came back through the fetch's reader");
        assert_eq!(before_answer, 3, "the Pong overtook what the join replayed");
        assert!(read_the_room(join.answered(), end));
        relay.abort();
    }

    /// A mentions-only channel shows only mentions it read, but a post it could not
    /// read may be one: that keeps the loud banner.
    #[test]
    fn a17_a_mentions_only_channel_keeps_what_it_could_not_read() {
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.save_setting("notif:srv-a17", "mentions").unwrap();
        store.save_setting("notif:srv-a17:muted", "nothing").unwrap();
        let unread = |cid: &str| FetchedDm::unread("b", Some("srv-a17".into()), Some(cid.into()));
        let kept = filter_by_notification_level(vec![unread("quiet"), unread("muted")], &path, &pass);
        assert_eq!(kept.len(), 1, "an unread post in a mentions-only channel went quiet, or a muted one alerted");
        assert_eq!(kept[0].channel_id.as_deref(), Some("quiet"));
    }

    /// A post the fetch cannot open (no group here, or an epoch it has not reached)
    /// may be new: it marks the answer unread rather than nothing new.
    #[test]
    fn a17_a_post_the_fetch_cannot_open_is_not_nothing_new() {
        let (_tmp, path, pass) = temp_store();
        let sid = "cd".repeat(16);
        let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
            server_id: sid.clone(),
            body: base64::engine::general_purpose::STANDARD.encode(b"not for this epoch"),
            channel_id: None,
        })
        .unwrap();
        let me = kp(3).peer_id();
        let no_mls = try_process_channel_msg(&frame, &mut None, &mut Vec::new(), &path, &pass, &me);
        assert!(no_mls.is_some_and(|m| m.unread), "a post no MLS state here opens answered nothing new");
        let (empty, _) = crate::crypto::mls_manager_test_keys::bound(3, 4);
        let no_group = try_process_channel_msg(&frame, &mut Some(empty), &mut Vec::new(), &path, &pass, &me);
        assert!(no_group.is_some_and(|m| m.unread), "a post for a group not held here answered nothing new");
    }

    /// An Olm frame that fails at or before the sender's read mark is a replay of
    /// something this device already read (AR-19): nothing new.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a17_a_replay_the_read_mark_covers_is_nothing_new() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = b3_push();
        let mut b2_olm = OlmManager::new();
        crate::node::crypto_handler::bind_olm_identity(&mut b2_olm, &push.b2);
        let stray_otk = OlmManager::new().generate_one_time_key();
        b2_olm.create_outbound_session(&push.a_dev, &push.alice_olm.identity_key_base64(), &stray_otk).unwrap();
        let json = serde_json::to_string(&push.dm("a17-replay", None)).unwrap();
        let (message_type, ciphertext) = b2_olm.encrypt(&push.a_dev, json.as_bytes()).unwrap();
        let msg = crate::node::crypto_handler::encrypted_frame(&b2_olm, message_type, &ciphertext);
        let room = "a17-replay-room";
        let sealed = crate::node::frame_auth::seal(&push.b2, room, &push.a_dev, &serde_json::to_vec(&msg).unwrap());
        let mut data = vec![0x06];
        data.extend_from_slice(format!("{room}\0{}\0", push.b2.peer_id()).as_bytes());
        data.extend_from_slice(&sealed);
        push.alice_olm.note_read(&push.b2.peer_id(), crate::node::frame_auth::now_ms() + 60_000);
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let (path, pass, a, a_dev) = (push.path.clone(), push.pass.clone(), push.a.clone(), push.a_dev.clone());
        let mut messages = Vec::new();
        handle_binary_frame(
            &data, &mut Wake::dm(&push.bm.peer_id()), &mut push.alice_olm, &mut None, &mut Vec::new(), &crypto_store,
            &path, &pass, &a_dev, &a, &mut messages,
        );
        assert!(messages.is_empty(), "a replay the read mark covers marked the answer unread");
        crate::node::resolver::clear_all();
    }

    /// A channel post this device already holds shows no banner from a later wake.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a17_a_push_never_banners_a_post_this_device_already_holds() {
        use crate::crypto::mls_manager_test_keys::{bound, keypair};
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let (_tmp, path, pass) = temp_store();
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (author, me) = (keypair(1), keypair(3));
        let (a, m) = (author.peer_id(), me.peer_id());
        let sid = "cd".repeat(16);
        let state = server_with(&sid, &[(&a, "Ann"), (&m, "Me")]);
        let cid = state.channels.keys().next().expect("the founder's channel").clone();
        store.save_server_state(&sid, &serde_json::to_string(&state).unwrap()).unwrap();
        store.save_setting(&format!("notif:{sid}"), "all").unwrap();
        let (mut sender, _) = bound(1, 2);
        sender.create_group(&sid).unwrap();
        let (receiver, receiver_dev) = bound(3, 4);
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let package = crate::node::crypto_handler::mint_key_package(&receiver, &crypto_store).unwrap();
        let welcome = sender.add_members_batch(&sid, &[(receiver_dev, package)]).unwrap().1;
        sender.merge_pending_commit(&sid).unwrap();
        let mut mls = Some(receiver);
        mls.as_mut().unwrap().join_from_welcome(&sid, &welcome).unwrap();
        let ts = crate::node::frame_auth::now_ms() - 60_000;
        let extras = SignedExtras { mid: Some("a17-post"), order_us: Some(ts * 1000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "ch", &format!("{sid}:{cid}"), &a, ts, &extras, "hello");
        let envelope = serde_json::to_string(&MessageEnvelope::ChannelMessage {
            inner: Box::new(ChannelMessagePayload {
                sid: sid.clone(), cid: cid.clone(), text: "hello".into(), ts, sig, pk, mid: Some("a17-post".into()),
                reply_to: None, file_id: None, link_preview: None, order_us: Some(ts * 1000), album: None, dev: None,
                blob_pin: None, msg_ext: None,
            }),
        })
        .unwrap();
        let mut post = || {
            let body = sender.encrypt(&sid, envelope.as_bytes()).unwrap();
            let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
                server_id: sid.clone(),
                body: base64::engine::general_purpose::STANDARD.encode(body),
                channel_id: None,
            })
            .unwrap();
            try_process_channel_msg(&frame, &mut mls, &mut Vec::new(), &path, &pass, &m)
        };
        let first = post().expect("a new post opens");
        assert_eq!(merge_fetched_messages(vec![first]).len(), 1, "a new post banners");
        let again = post();
        assert!(merge_fetched_messages(again.into_iter().collect()).is_empty(), "a post this device already held bannered again");
        crate::node::resolver::clear_all();
    }
}

// lg-push2
#[cfg(test)]
mod lgpush2_replays {
    use super::*;
    use crate::crypto::mls_manager_test_keys::{bound, keypair};
    use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};

    /// A phone in a server whose channel wakes it answers, and the member who posts there.
    struct ChannelPush {
        _tmp: crate::test_tmp::TestDir,
        path: String,
        pass: String,
        sid: String,
        cid: String,
        author: String,
        me: String,
        sender: MlsManager,
        mls: Option<MlsManager>,
        /// The channel whose own group the posts ride, if it has one.
        subgroup: Option<String>,
    }

    impl ChannelPush {
        fn new() -> Self {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("push.db").to_string_lossy().into_owned();
            let pass = "ab".repeat(32);
            let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
            let (author, me) = (keypair(1).peer_id(), keypair(3).peer_id());
            let sid = "ef".repeat(16);
            let mut state = crate::crdt::server_state::ServerState::new(sid.clone(), "Srv".into(), author.clone());
            for (id, name) in [(&author, "Ann"), (&me, "Me")] {
                state.members.insert(id.clone(), crate::crdt::server_state::MemberInfo { peer_id: id.clone(), display_name: name.into() });
            }
            let cid = state.channels.keys().next().expect("the founder's channel").clone();
            store.save_server_state(&sid, &serde_json::to_string(&state).unwrap()).unwrap();
            store.save_setting(&format!("notif:{sid}"), "all").unwrap();
            let (mut sender, _) = bound(1, 2);
            sender.create_group(&sid).unwrap();
            let (receiver, receiver_dev) = bound(3, 4);
            let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
            let package = crate::node::crypto_handler::mint_key_package(&receiver, &crypto_store).unwrap();
            let welcome = sender.add_members_batch(&sid, &[(receiver_dev, package)]).unwrap().1;
            sender.merge_pending_commit(&sid).unwrap();
            let mut mls = Some(receiver);
            mls.as_mut().unwrap().join_from_welcome(&sid, &welcome).unwrap();
            ChannelPush { _tmp: tmp, path, pass, sid, cid, author, me, sender, mls, subgroup: None }
        }

        fn group(&self) -> String {
            self.subgroup.as_ref().map_or_else(|| self.sid.clone(), |cid| crate::crypto::subgroup_id(&self.sid, cid))
        }

        /// The channel is restricted: its posts ride a group of its own, which both hold.
        fn restrict(&mut self) {
            self.subgroup = Some(self.cid.clone());
            let group = self.group();
            self.sender.create_group(&group).unwrap();
            let receiver = self.mls.as_mut().unwrap();
            let crypto_store = CryptoStore::open(self.path.clone(), self.pass.clone()).unwrap();
            let package = crate::node::crypto_handler::mint_key_package(receiver, &crypto_store).unwrap();
            let welcome = self.sender.add_members_batch(&group, &[(bound(3, 4).1, package)]).unwrap().1;
            self.sender.merge_pending_commit(&group).unwrap();
            receiver.join_from_welcome(&group, &welcome).unwrap();
        }

        /// A new post's MLS ciphertext.
        fn post(&mut self, mid: &str) -> Vec<u8> {
            self.post_text(mid, "hello")
        }

        fn post_text(&mut self, mid: &str, text: &str) -> Vec<u8> {
            let envelope = self.envelope(mid, text);
            self.seal(&envelope)
        }

        /// Another ciphertext of the same post each time.
        fn seal(&mut self, envelope: &str) -> Vec<u8> {
            let group = self.group();
            self.sender.encrypt(&group, envelope.as_bytes()).unwrap()
        }

        fn envelope(&self, mid: &str, text: &str) -> String {
            let ts = crate::node::frame_auth::now_ms() - 60_000;
            let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), ..SignedExtras::default() };
            let pk = base64::engine::general_purpose::STANDARD.encode(keypair(1).public_key_protobuf());
            let context = format!("{}:{}", self.sid, self.cid);
            let (sig, pk) = sign_message_versioned(&keypair(1), &pk, "ch", &context, &self.author, ts, &extras, text);
            let envelope = MessageEnvelope::ChannelMessage {
                inner: Box::new(ChannelMessagePayload {
                    sid: self.sid.clone(), cid: self.cid.clone(), text: text.into(), ts, sig, pk, mid: Some(mid.into()),
                    reply_to: None, file_id: None, link_preview: None, order_us: Some(ts * 1000), album: None, dev: None,
                    blob_pin: None, msg_ext: None,
                }),
            };
            serde_json::to_string(&envelope).unwrap()
        }

        fn read(&mut self, ciphertext: &[u8]) -> Option<FetchedDm> {
            let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
                server_id: self.sid.clone(),
                body: base64::engine::general_purpose::STANDARD.encode(ciphertext),
                channel_id: self.subgroup.clone(),
            })
            .unwrap();
            try_process_channel_msg(&frame, &mut self.mls, &mut Vec::new(), &self.path, &self.pass, &self.me)
        }

        /// What the phone gets to show for a wake that reads `ciphertexts`.
        fn answer(&mut self, ciphertexts: &[&[u8]]) -> Result<Vec<FetchedDm>, String> {
            let read: Vec<FetchedDm> = ciphertexts.iter().filter_map(|c| self.read(c)).collect();
            banner_answer(filter_by_notification_level(merge_fetched_messages(read), &self.path, &self.pass))
        }

        fn wake(&mut self, ciphertexts: &[&[u8]]) -> Result<usize, String> {
            self.answer(ciphertexts).map(|shown| shown.len())
        }

        /// What this phone has stored of the server, changed.
        fn edit(&self, change: impl FnOnce(&mut crate::crdt::server_state::ServerState, &str)) {
            let store = crate::storage::MessageStore::open(&self.path, &self.pass).unwrap();
            let json = store.load_server_state(&self.sid).unwrap().unwrap();
            let mut state: crate::crdt::server_state::ServerState = serde_json::from_str(&json).unwrap();
            change(&mut state, &self.cid);
            store.save_server_state(&self.sid, &serde_json::to_string(&state).unwrap()).unwrap();
        }

        /// The stored state says only admins see the channel, and we are none, but hold
        /// a grant until `until_ms`.
        fn admins_only_with_grant(&self, until_ms: i64) {
            self.edit(|state, cid| {
                state.channels.get_mut(cid).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
                let until = crate::crdt::admin_lww::AdminLwwReg::new(until_ms as u64, crate::crdt::hlc::HlcTimestamp::zero(""), 0);
                state.channel_grants.entry(cid.to_string()).or_default().insert(self.me.clone(), until);
            });
        }

        fn holds(&self, mid: &str) -> bool {
            crate::storage::MessageStore::open(&self.path, &self.pass).unwrap().channel_message_exists(mid)
        }
    }

    /// The relay can hand a phone the copy of a post it already read: the wake holds
    /// nothing new, so no banner, not the loud generic one.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn lgpush2_a_wake_with_only_a_post_this_phone_read_is_nothing_new() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let post = push.post("lgpush2-read");
        assert_eq!(push.wake(&[&post]), Ok(1), "a new post banners");
        assert_eq!(push.wake(&[&post]), Ok(0), "the same post again alerted");
        assert!(push.wake(&[&post, b"not for this epoch"]).is_err(), "an unread frame hid behind a read one");
        // Nor once the group is gone from this phone: the post was read all the same.
        push.mls = None;
        assert_eq!(push.wake(&[&post]), Ok(0), "the same post alerted once its group was gone");
        crate::node::resolver::clear_all();
    }

    /// A used-up message key is no proof the post was read: a damaged copy uses it up
    /// before its content is checked, and a member can do that to a post not sent yet.
    /// The real post then still alerts, in the same wake and in a later one.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn lgpush2_a_post_whose_key_a_damaged_copy_used_up_still_alerts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let post = push.post("lgpush2-burned");
        let mut damaged = post.clone();
        *damaged.last_mut().unwrap() ^= 1;
        assert!(push.wake(&[&damaged, &post]).is_err(), "a damaged copy hid the real post behind it");
        let sid = push.sid.clone();
        assert!(
            matches!(push.mls.as_mut().unwrap().decrypt_fresh(&sid, &post), Ok(crate::crypto::Decrypted::Replay)),
            "precondition: the damaged copy used the key up",
        );
        assert!(push.wake(&[&post]).is_err(), "a post nobody read went silent in a later wake");
        crate::node::resolver::clear_all();
    }

    /// A post this phone did not store (a mute, a catch-up that brings it instead) was
    /// not read: its copy still alerts.
    #[test]
    fn lgpush2_only_a_stored_post_counts_as_read() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("push.db").to_string_lossy().into_owned(), "ab".repeat(32));
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert!(!note_post_read(&path, &pass, Some("lgpush2-absent"), b"post"));
        assert!(!note_post_read(&path, &pass, None, b"post"));
        assert!(!post_was_read(&path, &pass, b"post"), "a post with no row here counts as read");
    }

    /// A post this phone opens but cannot judge, since the server's state will not read,
    /// may be new.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn lgpush2_a_post_with_no_readable_server_state_still_alerts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let post = push.post("lgpush2-state");
        crate::storage::MessageStore::open(&push.path, &push.pass).unwrap().save_server_state(&push.sid, "{").unwrap();
        assert!(push.wake(&[&post]).is_err(), "a post behind an unreadable server state read as nothing new");
        crate::node::resolver::clear_all();
    }

    /// The offline copy of a post its sender had no group to encrypt with cannot be
    /// read by anybody: the woken phone keeps its loud banner.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn lgpush2_the_copy_of_a_post_sent_without_a_group_still_alerts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        assert!(push.wake(&[b""]).is_err(), "a post without a readable copy read as nothing new");
        push.mls = None;
        assert!(push.wake(&[b""]).is_err(), "a post without a readable copy read as nothing new on a phone with no group");
        crate::node::resolver::clear_all();
    }

    /// The server's stored state with `owner` as its owner and the author a plain member.
    fn plain_member(push: &ChannelPush, change: impl FnOnce(&mut crate::crdt::server_state::ServerState)) -> String {
        let owner = keypair(5).peer_id();
        let mut state = crate::crdt::server_state::ServerState::new(push.sid.clone(), "Srv".into(), owner.clone());
        for (id, name) in [(&owner, "Own"), (&push.author, "Ann"), (&push.me, "Me")] {
            state.members.insert(id.clone(), crate::crdt::server_state::MemberInfo { peer_id: id.clone(), display_name: name.into() });
        }
        let cid = state.channels.keys().next().unwrap().clone();
        change(&mut state);
        crate::storage::MessageStore::open(&push.path, &push.pass).unwrap()
            .save_server_state(&push.sid, &serde_json::to_string(&state).unwrap()).unwrap();
        cid
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn lgpush2_a_members_post_in_a_known_channel_banners() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.cid = plain_member(&push, |_| {});
        let post = push.post("p2-known");
        assert_eq!(push.wake(&[&post]), Ok(1));
        crate::node::resolver::clear_all();
    }

    /// A post our leaf opens in a channel the stored state hides from us: that state may be
    /// the older of the two (a grant renewed while the phone slept), so the wake stays
    /// loud, but nothing of the post or its channel is handed over to be shown.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w2push_a_post_in_a_channel_we_may_not_see_alerts_and_names_nothing() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.restrict();
        push.admins_only_with_grant(crate::node::frame_auth::now_ms() + 3_600_000);
        let seen = push.post("w2push-seen");
        assert_eq!(push.wake(&[&seen]), Ok(1), "a grant in force alerts");
        push.admins_only_with_grant(crate::node::frame_auth::now_ms() - 1_000);
        let hidden = push.post("w2push-hidden");
        assert!(push.wake(&[&hidden]).is_err(), "a post its sender says we may see read as nothing new, or was shown");
        assert!(push.holds("w2push-hidden"), "the row is stored as the live node stores it");
        assert_eq!(push.wake(&[&hidden]), Ok(0), "a ciphertext this phone read alerted again");
        let post = push.envelope("w2push-hidden-twice", "hello");
        let (first, second) = (push.seal(&post), push.seal(&post));
        assert!(push.wake(&[&first]).is_err());
        assert_eq!(push.wake(&[&second]), Ok(0), "a post this phone holds alerted again");

        // Beside a post of a channel we see: told, and nothing says where it is.
        let frame = |push: &ChannelPush, mid: &str| FetchedDm { message_id: mid.into(), unread: false, ..FetchedDm::unread("b", Some(push.sid.clone()), Some("seen".into())) };
        let again = push.post("w2push-hidden-2");
        let read = push.read(&again).expect("still loud");
        assert!(read.unread && read.channel_id.is_none() && read.text.is_empty() && read.message_id.is_empty(), "{read:?}");
        let told = banner_answer(vec![frame(&push, "m1"), read]).unwrap();
        assert!(told.iter().all(|m| m.channel_id.as_deref() != Some(push.cid.as_str())));

        // Its level is judged on the post we read, as for any other.
        let store = crate::storage::MessageStore::open(&push.path, &push.pass).unwrap();
        store.save_setting(&format!("notif:{}", push.sid), "mentions").unwrap();
        let chatter = push.post("w2push-hidden-chatter");
        assert_eq!(push.wake(&[&chatter]), Ok(0), "a mentions-only channel alerted for no mention");
        let call = push.post_text("w2push-hidden-call", "@everyone come here");
        assert!(push.wake(&[&call]).is_err(), "a mention went silent");
        store.save_setting(&format!("notif:{}", push.sid), "nothing").unwrap();
        let muted = push.post_text("w2push-hidden-muted", "@everyone come here");
        assert_eq!(push.wake(&[&muted]), Ok(0), "a muted channel alerted");
        crate::node::resolver::clear_all();
    }

    /// A channel opened to everyone while the phone slept: its posts come in the server's
    /// group, which the stored state says is the wrong one. Never stored, never shown, and
    /// never read as nothing new.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w2push_a_post_in_a_group_that_does_not_fit_its_channel_alerts_and_is_not_kept() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.admins_only_with_grant(crate::node::frame_auth::now_ms() + 3_600_000);
        let opened = push.post("w2push-opened");
        let read = push.read(&opened).expect("read as nothing new");
        assert!(read.unread && read.channel_id.is_none() && read.text.is_empty() && read.message_id.is_empty(), "{read:?}");
        assert!(!push.holds("w2push-opened"), "a post whose group does not fit its channel was stored");

        // One the phone already holds is nothing new.
        let store = crate::storage::MessageStore::open(&push.path, &push.pass).unwrap();
        let mid = "w2push-opened-held";
        let held = push.post(mid);
        store.insert_channel_message(&push.sid, &push.cid, &push.author, "hello", false, 1, None, None, Some(mid), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert_eq!(push.wake(&[&held]), Ok(0), "a post this phone holds alerted");

        // Its level and its author still count.
        store.save_setting(&format!("notif:{}", push.sid), "mentions").unwrap();
        let chatter = push.post("w2push-opened-chatter");
        assert_eq!(push.wake(&[&chatter]), Ok(0), "a mentions-only channel alerted for no mention");
        store.save_setting(&format!("notif:{}", push.sid), "all").unwrap();
        push.edit(|state, _| {
            let until = crate::crdt::admin_lww::AdminLwwReg::new(u64::MAX, crate::crdt::hlc::HlcTimestamp::zero(""), 0);
            state.muted_members.insert(keypair(1).peer_id(), until);
        });
        let muted = push.post("w2push-opened-muted");
        assert_eq!(push.wake(&[&muted]), Ok(0), "a muted member's post alerted");
        push.edit(|state, _| state.muted_members.clear());
        crate::node::blocklist::block(&push.author);
        let blocked = push.post("w2push-opened-blocked");
        let shown = push.wake(&[&blocked]);
        crate::node::blocklist::clear_for_test();
        assert_eq!(shown, Ok(0), "a blocked member's post alerted");
        crate::node::resolver::update_many(&push.author, ["another-device"]);
        let stolen = push.post("w2push-opened-stolen");
        assert_eq!(push.wake(&[&stolen]), Ok(0), "a post from a device its author's roster does not name alerted");
        crate::node::resolver::clear_all();

        // Any other frame in the wrong place stays refused: a channel's own group carries
        // no other channel's posts.
        push.restrict();
        let other = std::mem::replace(&mut push.cid, "cd".repeat(16));
        let stray = push.post("w2push-stray");
        push.cid = other;
        assert_eq!(push.wake(&[&stray]), Ok(0), "a post in another channel's group alerted");
        crate::node::resolver::clear_all();
    }

    /// One readable post beside one the phone could not read: the relay pushes no second
    /// time for either, so the caller hears of both, the unread one without a channel.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w2push_an_unread_post_beside_a_readable_one_is_told() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let post = push.post("w2push-beside");
        let shown = push.answer(&[&post, b"another channel", b"a stale epoch"]).expect("one was read");
        assert_eq!(shown.len(), 2, "the post, and one word of the rest: {shown:?}");
        assert_eq!(shown[0].message_id, "w2push-beside");
        assert!(!shown[0].unread);
        assert!(shown[1].unread && shown[1].channel_id.is_none(), "{:?}", shown[1]);
        assert_eq!(shown[1].server_id.as_deref(), Some(push.sid.as_str()));
        crate::node::resolver::clear_all();
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn lgpush2_a_post_in_a_channel_made_while_the_phone_was_away_still_alerts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        plain_member(&push, |_| {});
        push.cid = "cd".repeat(16);
        let post = push.post("p2-new-channel");
        let shown = push.wake(&[&post]);
        assert_ne!(shown, Ok(0), "a new post in a channel this phone has not learned reads as nothing new");
        crate::node::resolver::clear_all();
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn lgpush2_a_post_the_store_would_not_take_still_alerts() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let post = push.post("p2-disk-full");
        let raw = rusqlite::Connection::open(&push.path).unwrap();
        raw.execute_batch(&format!(
            "PRAGMA key = \"x'{}'\"; CREATE TRIGGER full_disk BEFORE INSERT ON channel_messages BEGIN SELECT RAISE(FAIL, 'database or disk is full'); END;",
            push.pass
        )).unwrap();
        let shown = push.wake(&[&post]);
        assert_ne!(shown, Ok(0), "a new post the store failed to take reads as nothing new");
        crate::node::resolver::clear_all();
    }

    /// x2-push: a push process loads its MLS state from disk, as the app saved it. The
    /// iPhone extension loaded only the server's group, so every post of a restricted
    /// channel read as unread there ("more waiting"), even in one this person may see.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn x2push_a_push_process_reads_a_restricted_channel_it_may_see() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.restrict();
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let saved = crate::node::crypto_handler::persist_mls_state_awaited(push.mls.as_ref().unwrap(), &crypto_store)
            .settled(Duration::from_secs(10))
            .await;
        assert_eq!(saved, crate::crypto::Saved::Stored);
        let loaded = |push: &ChannelPush| {
            let store = crate::storage::MessageStore::open(&push.path, &push.pass).unwrap();
            channel_wake_mls(&store, &push.sid, &push.me).unwrap().expect("the identity the app saved")
        };

        // The server's own group still reads.
        let restricted = push.subgroup.take();
        push.mls = Some(loaded(&push));
        let open = push.post_text("x2push-open", "lunch at noon");
        let shown = push.answer(&[&open]).expect("a post in the server's group read as unread");
        assert_eq!(shown.len(), 1, "{shown:?}");
        push.subgroup = restricted;

        push.admins_only_with_grant(crate::node::frame_auth::now_ms() + 3_600_000);
        push.mls = Some(loaded(&push));

        let post = push.post_text("x2push-restricted", "the plan for friday");
        let shown = push.answer(&[&post]).expect("a post this phone may see read as unread");
        assert_eq!(shown.len(), 1, "{shown:?}");
        assert!(!shown[0].unread, "{:?}", shown[0]);
        assert_eq!(shown[0].channel_id.as_deref(), Some(push.cid.as_str()));
        assert_eq!(shown[0].text, "the plan for friday");
        assert!(push.holds("x2push-restricted"));

        // The grant ran out while the phone slept: the group is not loaded, and the post
        // ends in the generic banner, naming nothing.
        push.admins_only_with_grant(crate::node::frame_auth::now_ms() - 1_000);
        push.mls = Some(loaded(&push));
        assert!(!push.mls.as_ref().unwrap().has_group(&push.group()), "a channel this phone may not see was loaded");
        let hidden = push.post_text("x2push-lost", "the plan for saturday");
        assert!(push.answer(&[&hidden]).is_err(), "a post in a channel this phone may not see was read");
        assert!(!push.holds("x2push-lost"));
        crate::node::resolver::clear_all();
    }

    /// x2-push part 2: a channel wake holds no other server's group, and a stored state
    /// that will not read leaves the server's group alone.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn x2push_a_channel_wake_loads_no_other_servers_group() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.restrict();
        push.admins_only_with_grant(crate::node::frame_auth::now_ms() + 3_600_000);
        let other = "0f".repeat(16);
        push.sender.create_group(&other).unwrap();
        let crypto_store = CryptoStore::open(push.path.clone(), push.pass.clone()).unwrap();
        let receiver = push.mls.as_mut().unwrap();
        let package = crate::node::crypto_handler::mint_key_package(receiver, &crypto_store).unwrap();
        let welcome = push.sender.add_members_batch(&other, &[(bound(3, 4).1, package)]).unwrap().1;
        push.sender.merge_pending_commit(&other).unwrap();
        receiver.join_from_welcome(&other, &welcome).unwrap();
        let saved = crate::node::crypto_handler::persist_mls_state_awaited(receiver, &crypto_store)
            .settled(Duration::from_secs(10))
            .await;
        assert_eq!(saved, crate::crypto::Saved::Stored);
        let store = crate::storage::MessageStore::open(&push.path, &push.pass).unwrap();

        let wake = channel_wake_mls(&store, &push.sid, &push.me).unwrap().unwrap();
        assert!(wake.has_group(&push.sid) && wake.has_group(&push.group()));
        assert!(!wake.has_group(&other) && !wake.holds_rows_of(&other), "a channel wake loaded another server's group");

        // Its posts still read, and saving the one stored leaves the other server alone.
        let other_rows = |store: &crate::storage::MessageStore| {
            let mut rows: Vec<_> = store.load_mls_rows().unwrap().into_iter().map(|(s, k, v)| (s, k, v.to_vec())).collect();
            rows.retain(|(s, k, _)| s.ends_with(&other) || crate::crypto::mls_storage::live_row_group(k).as_deref() == Some(other.as_bytes()));
            rows.sort();
            rows
        };
        let before = other_rows(&store);
        push.mls = Some(wake);
        let post = push.post_text("x2push-scoped", "only this server");
        let mut posts = Vec::new();
        let frame = serde_json::to_string(&HavenMessage::MlsChannelMessage {
            server_id: push.sid.clone(),
            body: base64::engine::general_purpose::STANDARD.encode(&post),
            channel_id: push.subgroup.clone(),
        })
        .unwrap();
        let read = try_process_channel_msg(&frame, &mut push.mls, &mut posts, &push.path, &push.pass, &push.me).expect("read");
        assert_eq!(read.text, "only this server");
        save_posts_read(&mut push.mls, &posts, &crypto_store, &push.path, &push.pass);
        assert!(crypto_store.flushed(Duration::from_secs(10)).await);
        assert_eq!(other_rows(&store), before, "a channel wake's save touched another server's group");
        let mut app = MlsManager::load_from(&store, &[push.sid.clone(), push.group(), other.clone()]).unwrap().unwrap();
        let ct = push.sender.encrypt(&other, b"still here").unwrap();
        assert!(app.decrypt(&other, &ct).is_ok(), "the other server's group no longer reads");

        // A stored state that will not read: the server's group alone, its posts unread.
        store.save_server_state(&push.sid, "{").unwrap();
        let wake = channel_wake_mls(&store, &push.sid, &push.me).unwrap().unwrap();
        assert!(wake.has_group(&push.sid) && !wake.has_group(&push.group()) && !wake.holds_rows_of(&push.group()));
        crate::node::resolver::clear_all();
    }

    /// x2-push F1: the channel groups a wake loads fit a budget beside the server's,
    /// smallest first; one this device does not hold is never counted.
    #[test]
    fn x2push_channel_groups_past_the_budget_are_left_out() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("budget.db").to_string_lossy().into_owned(), "ab".repeat(32));
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (mut phone, _) = bound(3, 4);
        let sid = "ab".repeat(16);
        let group = |c: &str| crate::crypto::subgroup_id(&sid, c);
        phone.create_group(&sid).unwrap();
        for (c, extra) in [("aa", 1u8), ("bb", 3), ("cc", 6)] {
            phone.create_group(&group(c)).unwrap();
            for i in 0..extra {
                let (joiner, dev) = bound(40 + 2 * i, 41 + 2 * i);
                crate::crypto::mls_manager_test_keys::seat(&mut phone, &group(c), &joiner, &dev);
            }
        }
        store.save_mls_state(&phone.take_whole_save().unwrap()).unwrap();
        let all = [sid.clone(), group("aa"), group("bb"), group("cc"), group("dd")];
        let bytes = MlsManager::stored_group_bytes(&store, &all).unwrap();
        assert!(!bytes.contains_key(&group("dd")), "a group stored nowhere has a size");
        let stored: usize = store.load_mls_rows().unwrap().iter().map(|(_, k, v)| k.len() + v.len()).sum();
        assert!(bytes.values().sum::<usize>() <= stored && bytes[&group("aa")] < bytes[&group("bb")] && bytes[&group("bb")] < bytes[&group("cc")]);
        // Past epochs count too.
        let past_aa: usize = store
            .load_mls_rows()
            .unwrap()
            .iter()
            .filter(|(s, _, _)| crate::crypto::mls_storage::parse_past_scope(s).is_some_and(|(g, _)| g == group("aa")))
            .map(|(_, k, v)| k.len() + v.len())
            .sum();
        assert!(past_aa > 0);
        let live_aa: usize = store
            .load_mls_rows()
            .unwrap()
            .iter()
            .filter(|(s, k, _)| s.is_empty() && crate::crypto::mls_storage::live_row_group(k).as_deref() == Some(group("aa").as_bytes()))
            .map(|(_, k, v)| k.len() + v.len())
            .sum();
        assert_eq!(bytes[&group("aa")], live_aa + past_aa);

        let asked = vec![group("cc"), group("dd"), group("aa"), group("bb")];
        let fits = |budget: usize| within_wake_budget(&store, &sid, asked.clone(), usize::MAX, budget).unwrap();
        let (s, a, b, c) = (bytes[&sid], bytes[&group("aa")], bytes[&group("bb")], bytes[&group("cc")]);
        assert_eq!(fits(s + a + b + c), vec![group("aa"), group("bb"), group("cc")]);
        assert_eq!(fits(s + a + b + c - 1), vec![group("aa"), group("bb")]);
        assert_eq!(fits(s + a), vec![group("aa")]);
        assert!(fits(s + a - 1).is_empty());
        assert!(fits(0).is_empty(), "a server's group past the budget left room for its channels");
        // The server's own group past what this process can hold: nothing loads.
        assert_eq!(within_wake_budget(&store, &sid, asked.clone(), s, usize::MAX).map(|g| g.len()), Some(3));
        assert_eq!(within_wake_budget(&store, &sid, asked.clone(), s - 1, usize::MAX), None, "a group too large to hold was loaded");
    }

    /// Android's fetch loaded the channel groups and the iPhone extension did not: both
    /// now load them one way.
    #[test]
    fn x2push_both_push_processes_load_a_channel_wakes_groups_one_way() {
        let src = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .unwrap()
                .replace("\r\n", "\n")
        };
        for (file, entry) in [("src/api/network.rs", "pub fn start_fetch_node("), ("src/push_enrich.rs", "fn fetch_and_decrypt(")] {
            let code = src(file);
            let body = code[code.find(entry).unwrap()..].split("\n}\n").next().unwrap();
            assert!(body.contains("channel_wake_mls("), "{file} loads its own groups");
            assert!(!body.contains("MlsManager::load_from("), "{file} loads its own groups");
        }
        // The reload that saves the posts read takes the same groups alone (part 2).
        let code = src("src/node/fetch.rs");
        for entry in ["pub(crate) fn save_posts_read(", "pub(crate) fn channel_wake_mls("] {
            let body = code[code.find(entry).unwrap()..].split("\n}\n").next().unwrap();
            assert!(body.contains("MlsManager::load_groups("), "{entry} loads every server's rows");
            assert!(!body.contains("load_from("), "{entry} loads every server's rows");
        }
    }

    // #137: channels marked NSFW

    fn mark_nsfw(push: &ChannelPush) {
        push.edit(|state, cid| {
            let reg = crate::crdt::admin_lww::AdminLwwReg::new("true".into(), crate::crdt::hlc::HlcTimestamp::zero(""), 0);
            state.settings.insert(crate::crdt::limits::nsfw_key(cid), reg);
        });
    }

    /// A post, a mention too, in a channel this device hides is stored and tells nothing
    /// new, whatever the channel's level; a post beside it from the same wake still banners.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn nsfwch_a_hidden_channels_post_is_stored_and_told_to_nobody() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        let general = push.cid.clone();
        push.edit(|state, cid| {
            let mut info = state.channels[cid].clone();
            info.channel_id = "adult".into();
            state.channels.insert("adult".into(), info);
        });
        push.cid = "adult".into();
        mark_nsfw(&push);
        let plain = push.post("nsfw-1");
        assert!(push.read(&plain).is_none(), "the fetch handed a hidden channel's post on");
        assert!(push.holds("nsfw-1"), "the post was dropped: the switch would open on a hole");
        let at_us = push.post_text("nsfw-2", "@everyone look");
        assert_eq!(push.wake(&[&at_us]), Ok(0), "a mention in a hidden channel");
        let again = push.post("nsfw-3");
        push.cid = general.clone();
        let other = push.post("plain-1");
        let shown = push.answer(&[&again, &other]).expect("an answer");
        assert_eq!(shown.iter().map(|m| m.channel_id.clone().unwrap()).collect::<Vec<_>>(), vec![general]);
        // The switch on: the channel is like any other.
        crate::storage::MessageStore::open(&push.path, &push.pass).unwrap()
            .save_setting(crate::node::age_gate::SHOW_CHANNELS_KEY, "true").unwrap();
        push.cid = "adult".into();
        let now = push.post("nsfw-4");
        assert_eq!(push.wake(&[&now]), Ok(1), "control: shown once the person asks for it");
        crate::node::resolver::clear_all();
    }

    /// A hidden channel with a group of its own, whose post this wake could not open: the
    /// frame names the channel, so the level says nothing for it too.
    #[tokio::test]
    async fn nsfwch_an_unread_post_of_a_hidden_channel_is_nothing_new() {
        let mut push = ChannelPush::new();
        push.edit(|state, cid| state.channels.get_mut(cid).unwrap().visibility_labels = vec!["l".into()]);
        push.subgroup = Some(push.cid.clone());
        assert!(push.wake(&[b"not a frame".as_slice()]).is_err(), "control: an unread post is loud");
        mark_nsfw(&push);
        assert_eq!(push.wake(&[b"not a frame".as_slice()]), Ok(0));
    }

    /// A post in a hidden channel that reached this phone under the wrong group (a channel
    /// opened to everyone while it slept) is judged by the channel's level like any other.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn nsfwch_an_unplaced_post_of_a_hidden_channel_is_nothing_new() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        push.edit(|state, cid| state.channels.get_mut(cid).unwrap().visibility_labels = vec!["l".into()]);
        let post = push.post("unplaced-1");
        assert!(push.read(&post).is_some_and(|m| m.unread), "control: a post nobody can place is loud");
        mark_nsfw(&push);
        let post = push.post("unplaced-2");
        assert!(push.read(&post).is_none(), "a hidden channel's post raised a banner");
        crate::node::resolver::clear_all();
    }

    /// The switch would not read: the wake stays loud and hands over neither the post nor
    /// the channel it is in.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn nsfwch_a_switch_that_will_not_read_gives_the_nameless_banner() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let mut push = ChannelPush::new();
        mark_nsfw(&push);
        crate::storage::MessageStore::open(&push.path, &push.pass).unwrap()
            .conn_for_test().execute_batch("DROP TABLE app_settings").unwrap();
        let post = push.post("nsfw-u");
        let read = push.read(&post).expect("silence for a post nobody judged");
        assert!(read.unread && read.channel_id.is_none() && read.text.is_empty(), "the nameless entry names the channel: {read:?}");
        crate::node::resolver::clear_all();
    }

    /// The level both push processes judge by, with the stored choice left as it is.
    #[tokio::test]
    async fn nsfwch_a_hidden_channels_level_is_nothing_and_its_choice_stays() {
        let push = ChannelPush::new();
        mark_nsfw(&push);
        let store = crate::storage::MessageStore::open(&push.path, &push.pass).unwrap();
        let key = format!("notif:{}:{}", push.sid, push.cid);
        store.save_setting(&key, "all").unwrap();
        let state: crate::crdt::server_state::ServerState =
            serde_json::from_str(&store.load_server_state(&push.sid).unwrap().unwrap()).unwrap();
        let level = || channel_notification_level(&store, Some(&state), &push.sid, &push.cid);
        assert_eq!(level(), "nothing");
        assert_eq!(store.load_setting(&key).unwrap().as_deref(), Some("all"), "the hiding was written into the choice the relay gets");
        store.save_setting(crate::node::age_gate::SHOW_CHANNELS_KEY, "true").unwrap();
        assert_eq!(level(), "all");
    }
}

// x2-push: what a channel wake's MLS load costs in memory
#[cfg(test)]
mod x2push_footprint {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;

    fn key(domain: u8, index: u32) -> NativeKeypair {
        let mut secret = [0u8; 32];
        secret[0] = domain;
        secret[1..5].copy_from_slice(&index.to_be_bytes());
        for (i, slot) in secret.iter_mut().enumerate().skip(5) {
            *slot = (i as u8).wrapping_mul(29).wrapping_add(domain).wrapping_add(index as u8);
        }
        NativeKeypair::from_secret_bytes(&secret)
    }

    fn env(name: &str, default: usize) -> usize {
        std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
    }

    /// This process's memory as iOS counts it against the extension (phys_footprint), now
    /// and at its highest, in bytes.
    #[cfg(target_os = "macos")]
    fn footprint() -> (u64, u64) {
        let mut info: libc::rusage_info_v4 = unsafe { std::mem::zeroed() };
        let rc = unsafe { libc::proc_pid_rusage(std::process::id() as i32, libc::RUSAGE_INFO_V4, (&mut info as *mut libc::rusage_info_v4).cast()) };
        assert_eq!(rc, 0);
        (info.ri_phys_footprint, info.ri_lifetime_max_phys_footprint)
    }
    #[cfg(not(target_os = "macos"))]
    fn footprint() -> (u64, u64) {
        (0, 0)
    }

    const PASS: &str = "abababababababababababababababababababababababababababababababab";

    /// A member of server A (the one woken, `HOLLOW_X2_A` members) with `HOLLOW_X2_R`
    /// restricted channels of `HOLLOW_X2_M` members it may see, and of `HOLLOW_X2_OTHER`
    /// other servers of `HOLLOW_X2_OTHER_M` members each.
    fn build(dir: &std::path::Path) {
        crate::crypto::mls_storage::verify::set(false);
        let (a, r, m) = (env("HOLLOW_X2_A", 200), env("HOLLOW_X2_R", 40), env("HOLLOW_X2_M", 30));
        let (others, other_m) = (env("HOLLOW_X2_OTHER", 3), env("HOLLOW_X2_OTHER_M", 1000));
        let pool_size = [a, m, other_m].into_iter().max().unwrap();
        let t = std::time::Instant::now();
        let pool: Vec<(String, Vec<u8>)> = (0..pool_size as u32)
            .map(|i| {
                let device = key(2, i);
                (device.peer_id(), crate::crypto::mls_manager_test_keys::filler_key_package(&device, &key(1, i)))
            })
            .collect();
        println!("[x2foot] {} filler key packages in {:.1}s", pool.len(), t.elapsed().as_secs_f64());
        let (me_master, me_device) = (key(3, 0), key(4, 0));
        let mut phone = MlsManager::new(&me_device, &me_master).unwrap();
        let grow = |phone: &mut MlsManager, group: &str, members: usize| {
            phone.create_group(group).unwrap();
            for chunk in pool[..members.saturating_sub(1)].chunks(500) {
                phone.add_members_batch(group, chunk).unwrap();
                phone.merge_pending_commit(group).unwrap();
            }
        };
        let sid = "aa".repeat(16);
        grow(&mut phone, &sid, a);
        // A frame of the epoch before the last one, so a load can open a past epoch.
        let late = phone.encrypt(&sid, b"late").unwrap();
        phone.add_members_batch(&sid, &pool[a - 1..a]).unwrap();
        phone.merge_pending_commit(&sid).unwrap();
        std::fs::write(dir.join("late.bin"), late).unwrap();
        let mut state = crate::crdt::server_state::ServerState::new(sid.clone(), "A".into(), me_master.peer_id());
        let founder = state.channels.values().next().unwrap().clone();
        for i in 0..r {
            let cid = format!("{:08x}-{:08x}", i, i);
            let mut ch = founder.clone();
            ch.channel_id = cid.clone();
            ch.name = format!("staff-{i}");
            ch.visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
            state.channels.insert(cid.clone(), ch);
            grow(&mut phone, &crate::crypto::subgroup_id(&sid, &cid), m);
        }
        for o in 0..others {
            grow(&mut phone, &format!("{:032x}", o + 1), other_m);
        }
        let db = dir.join("messages.db").to_string_lossy().into_owned();
        let store = crate::storage::MessageStore::open(&db, PASS).unwrap();
        store.save_server_state(&sid, &serde_json::to_string(&state).unwrap()).unwrap();
        store.save_mls_state(&phone.take_whole_save().unwrap()).unwrap();
        println!(
            "[x2foot] fixture A={a} R={r} M={m} other={others}x{other_m} built in {:.1}s, stored MLS {} KB",
            t.elapsed().as_secs_f64(),
            store.mls_row_sizes().unwrap().iter().map(|(_, k, n)| k.len() + n).sum::<usize>() / 1024,
        );
    }

    /// One load in this process, as `mode` does it (`HOLLOW_X2_LEAN`: as the extension's
    /// entry leaves its process).
    fn measure(dir: &str, mode: &str) {
        crate::crypto::mls_storage::verify::set(false);
        if std::env::var("HOLLOW_X2_LEAN").is_ok() {
            crate::storage::messages::use_lean_page_cache();
        }
        let db = std::path::Path::new(dir).join("messages.db").to_string_lossy().into_owned();
        let store = crate::storage::MessageStore::open(&db, PASS).unwrap();
        let sid = "aa".repeat(16);
        let me = key(3, 0).peer_id();
        let state: crate::crdt::server_state::ServerState =
            serde_json::from_str(&store.load_server_state(&sid).unwrap().unwrap()).unwrap();
        let subgroups: Vec<String> =
            state.subgroup_channel_ids().iter().map(|c| crate::crypto::subgroup_id(&sid, c)).collect();
        let (before, _) = footprint();
        let t = std::time::Instant::now();
        let all: Vec<String> = [vec![sid.clone()], subgroups.clone()].concat();
        if mode == "rows_sc" {
            store.conn_execute_for_test("PRAGMA cache_size = -256;");
        }
        if mode == "sizes" || mode.starts_with("rows") {
            let held = if mode == "sizes" {
                store.mls_row_sizes().unwrap().len()
            } else {
                let wanted: std::collections::HashSet<&[u8]> = all.iter().map(|g| g.as_bytes()).collect();
                let (rows, _) = store
                    .load_mls_rows_where(|scope, key| {
                        scope.is_empty()
                            && crate::crypto::mls_storage::live_row_group(key).is_none_or(|g| wanted.contains(g.as_slice()))
                    })
                    .unwrap();
                rows.iter().map(|(_, k, v)| k.len() + v.len()).sum::<usize>() / 1024
            };
            let (after, peak) = footprint();
            drop(store);
            let (closed, _) = footprint();
            println!(
                "[x2foot] mode={mode} held={held} before_kb={} after_kb={} peak_kb={} store_closed_kb={}",
                before / 1024,
                after / 1024,
                peak / 1024,
                closed / 1024
            );
            return;
        }
        let mgr = match mode {
            // 0.15.2's iPhone extension: the server's group, every live row.
            "main" => MlsManager::load_from(&store, std::slice::from_ref(&sid)),
            // Round 1: every restricted channel's group too.
            "round1" => MlsManager::load_from(&store, &[vec![sid.clone()], subgroups.clone()].concat()),
            // Every channel group, only their rows: footprint against stored bytes.
            "scoped_all" => MlsManager::load_groups(&store, &[vec![sid.clone()], subgroups.clone()].concat()),
            // This change with the iPhone's budgets, wherever it runs.
            "ios" | "ios_late" => {
                let channels = within_wake_budget(&store, &sid, subgroups.clone(), 5 << 20, 4 << 20).unwrap();
                MlsManager::load_groups(&store, &[vec![sid.clone()], channels].concat())
            }
            _ => channel_wake_mls(&store, &sid, &me),
        }
        .unwrap()
        .unwrap();
        let mut mgr = mgr;
        if mode == "ios_late" {
            // The phone's own frame: its past epoch unpacks before the read refuses it.
            let late = std::fs::read(std::path::Path::new(dir).join("late.bin")).unwrap();
            let read = mgr.decrypt_fresh(&sid, &late).map(|_| ()).map_err(|e| e.to_string());
            println!("[x2foot] late frame: {read:?}, past epochs {:?}", mgr.past_epochs(&sid));
        }
        let secs = t.elapsed().as_secs_f64();
        let (after, peak) = footprint();
        let groups = mgr.group_ids();
        let stored: usize = MlsManager::stored_group_bytes(&store, &groups).unwrap().values().sum();
        println!(
            "[x2foot] mode={mode} groups={} stored_groups_kb={} live_store_kb={} before_kb={} after_kb={} peak_kb={} load_s={secs:.2}",
            groups.len(),
            stored / 1024,
            mgr.store_bytes_for_test() / 1024,
            before / 1024,
            after / 1024,
            peak / 1024,
        );
    }

    /// Measurement, not a check: builds the fixture, then loads it in a fresh process per
    /// mode so each reads its own peak. `HOLLOW_X2_FOOT_KEEP=<dir>` keeps the fixture.
    #[test]
    #[ignore = "measurement: builds large MLS groups; run with --ignored --nocapture on a Mac"]
    fn x2push_footprint_probe() {
        if let (Ok(dir), Ok(mode)) = (std::env::var("HOLLOW_X2_FOOT_DIR"), std::env::var("HOLLOW_X2_FOOT_MODE")) {
            return measure(&dir, &mode);
        }
        let tmp = crate::test_tmp::tempdir().unwrap();
        let dir = std::env::var("HOLLOW_X2_FOOT_KEEP").map(std::path::PathBuf::from).unwrap_or_else(|_| tmp.path().to_path_buf());
        std::fs::create_dir_all(&dir).unwrap();
        if !dir.join("messages.db").exists() {
            build(&dir);
        }
        let modes = std::env::var("HOLLOW_X2_MODES").unwrap_or_else(|_| "main,round1,scoped_all,now".into());
        for mode in modes.split(',') {
            let out = std::process::Command::new(std::env::current_exe().unwrap())
                .args(["--exact", "node::fetch::x2push_footprint::x2push_footprint_probe", "--ignored", "--nocapture", "--test-threads=1"])
                .env("HOLLOW_X2_FOOT_DIR", &dir)
                .env("HOLLOW_X2_FOOT_MODE", mode)
                .output()
                .unwrap();
            let text = String::from_utf8_lossy(&out.stdout);
            for line in text.lines().filter_map(|l| l.find("[x2foot]").map(|at| &l[at..])) {
                println!("{line}");
            }
            assert!(out.status.success(), "{mode}: {}", String::from_utf8_lossy(&out.stderr));
        }
    }
}

// w2-c
#[cfg(test)]
mod w2c_cleared {
    use super::*;

    /// The push fetch tells cleared history from a duplicate, so its banner never
    /// shows for a message this device cleared.
    #[test]
    fn w2c_a_push_never_brings_back_cleared_history() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("p.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let t = 10 * crate::crdt::hlc::MAX_DRIFT_MS as i64;
        {
            let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
            store.insert_channel_message("srv", "ch", "alice", "a", false, t, None, None, Some("m1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
            store.clear_channel_history(t + 5_000).unwrap();
        }
        let row = |mid: &str, ts: i64| insert_channel_row(&path, &pass, "srv", "ch", "alice", "a", ts, None, None, Some(mid), None, None, None, None, crate::storage::messages::RowV4::NONE, None, None);
        assert_eq!(row("m1", t), Some(ChannelInsert::Cleared), "a cleared message came back by push");
        assert_eq!(row("m2", t + 10), Some(ChannelInsert::Stored));
        assert_eq!(row("m2", t + 10), Some(ChannelInsert::Duplicate));
    }

}

// w1: the push fetch (and the NSE, which runs it) keeps and re-verifies v4 messages.
#[cfg(test)]
mod w1_fetch_tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::{link_preview_digest, sign_message_versioned, signature_version, verify_message_signature_v2, PkCache, SignedExtras};
    use crate::node::signed_ext::SignedExt;

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &NativeKeypair) -> String {
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    fn pin() -> String {
        crate::node::crypto_handler::blob_pin(&[7; 16], &"b10b".repeat(16), 4_096)
    }

    fn fid() -> String {
        "f1".repeat(32)
    }

    fn row_verifies(row: &crate::storage::messages::MessageSigRow, mid: &str, signer: &str, ty: &str, ctx: &str) -> bool {
        let lp = row.link_preview.as_ref().map(link_preview_digest);
        let x = SignedExtras {
            mid: Some(mid), reply_to: row.reply_to_mid.as_deref(), file_id: row.file_id.as_deref(), order_us: row.order_us,
            lp_digest: lp.as_deref(), album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
        };
        signature_version(&x) == 4
            && verify_message_signature_v2(signer, row.signature.as_deref(), row.public_key.as_deref(), ty, ctx,
                row.edited_at.unwrap_or(row.timestamp), &x, &row.text, &mut PkCache::new())
    }

    /// A v4 DM (pin + map) lands with both and re-verifies; the same signature with
    /// the pin stripped lands nowhere. Then its author's edit and link card, each
    /// signed over the row's v4 extras, apply on the push path too.
    #[test]
    fn w1_push_fetch_keeps_a_v4_dm_its_edit_and_card_and_drops_a_stripped_copy() {
        let _g = crate::node::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let open = || crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (alice, bob) = (kp(201), kp(202));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let (pin, f, map) = (pin(), fid(), SignedExt::from_pairs([("future_field", "x")]));
        let text = format!("[file:{f}]");
        let extras = SignedExtras {
            mid: Some("w1-dm"), file_id: Some(&f), order_us: Some(1_000_000), blob_pin: Some(&pin), ext: Some(&map), ..SignedExtras::default()
        };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &extras, &text);
        let payload = |mid: &str, keep_pin: bool| DirectMessagePayload {
            text: text.clone(), ts: 1_000, sig: sig.clone(), pk: pk.clone(), mid: Some(mid.into()), reply_to: None,
            file_id: Some(f.clone()), link_preview: None, convo: None, order_us: Some(1_000_000), album: None, rd: None,
            blob_pin: keep_pin.then(|| Box::new(pin.clone())), msg_ext: Some(Box::new(map.clone())),
        };
        assert!(handle_direct_message(&b, &b, &a, "a-dev", payload("w1-dm", true), &path, &pass).is_some());
        let row = open().get_dm_message_sig_row("w1-dm").expect("the v4 DM is stored");
        assert_eq!((row.blob_pin.as_deref(), row.ext.as_ref()), (Some(pin.as_str()), Some(&map)));
        assert!(row_verifies(&row, "w1-dm", &b, "dm", &a), "the stored row re-verifies under v4");

        // The stripped copy is signed for its own mid, so no stored row stands in for it.
        let mut stripped = payload("w1-dm-stripped", false);
        let x2 = SignedExtras { mid: Some("w1-dm-stripped"), ..extras };
        (stripped.sig, stripped.pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 1_000, &x2, &text);
        assert!(handle_direct_message(&b, &b, &a, "a-dev", stripped, &path, &pass).is_none());
        assert!(open().get_dm_message_sig_row("w1-dm-stripped").is_none(), "a pin stripped from a v4 DM drops it whole");

        let rowx = crate::node::message_ops::RowExtras::load_dm(&open(), "w1-dm");
        let (es, ep) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 5_000, &rowx.as_signed("w1-dm"), "caption now");
        assert!(handle_edit_message(&b, &a, "w1-dm".into(), "caption now".into(), 5_000, es, ep, &path, &pass).is_some());
        let row = open().get_dm_message_sig_row("w1-dm").unwrap();
        assert_eq!(row.text, "caption now");
        assert!(row_verifies(&row, "w1-dm", &b, "dm", &a), "the edited row verifies under its v4 edit signature");

        let lp = LinkPreviewRef {
            url: "https://example.com/".into(), title: "T".into(), description: String::new(), domain: "example.com".into(),
            site_name: String::new(), thumb_webp_b64: None, thumb_w: None, thumb_h: None, rich: None,
        };
        let digest = link_preview_digest(&lp);
        let rowx = crate::node::message_ops::RowExtras::load_dm(&open(), "w1-dm");
        let carded = SignedExtras { lp_digest: Some(&digest), ..rowx.as_signed("w1-dm") };
        let (cs, cp) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 5_000, &carded, "caption now");
        handle_link_preview_set(&b, &a, "w1-dm".into(), Some(Box::new(lp.clone())), 5_000, cs, cp, crate::node::frame_auth::now_ms(), &path, &pass);
        let row = open().get_dm_message_sig_row("w1-dm").unwrap();
        assert_eq!(row.link_preview, Some(lp), "a card signed over the v4 row lands");
        assert!(row_verifies(&row, "w1-dm", &b, "dm", &a));
    }

    /// An offline image's header builds the row (the captionless sentinel): the
    /// header carries the message's v4 fields, so the row keeps and re-verifies them.
    #[test]
    fn w1_push_fetch_offline_image_row_keeps_the_headers_v4_fields() {
        let _g = crate::node::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (alice, bob) = (kp(203), kp(204));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let (pin, f) = (pin(), fid());
        let text = format!("[file:{f}]");
        let x = SignedExtras { mid: Some("w1-img"), file_id: Some(&f), order_us: Some(2_000_000), blob_pin: Some(&pin), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 2_000, &x, &text);
        let header = |blob_pin: Option<String>| FileHeaderPayload {
            fid: f.clone(), name: "p.webp".into(), ext: "webp".into(), mime: "image/webp".into(), size: 10, chunks: 0,
            img: true, w: None, h: None, mid: Some("w1-img".into()), sid: None, cid: None, ts: 2_000, sig: sig.clone(),
            pk: pk.clone(), aes_key: None, aes_nonce: None, target: None, vthumb: None, blob: None,
            order_us: Some(2_000_000), album: None, inline_bytes: None, thumb: None, voice: false, author: None,
            sha256: None, meta_dev: None, blob_pin: blob_pin.map(Box::new), msg_ext: None,
        };
        persist_inline_image(&b, &a, &header(None), &text, &path, &pass);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert!(store.get_dm_message_sig_row("w1-img").is_none(), "a header with the pin stripped builds no row");
        persist_inline_image(&b, &a, &header(Some(pin.clone())), &text, &path, &pass);
        let row = store.get_dm_message_sig_row("w1-img").expect("the sentinel row");
        assert_eq!(row.blob_pin.as_deref(), Some(pin.as_str()));
        assert!(row_verifies(&row, "w1-img", &b, "dm", &a));
    }

    /// A wire pin of "" is absent: the message verifies as v2 and its row holds no pin.
    #[test]
    fn w1_an_empty_pin_is_stored_as_none() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let (author, me) = (kp(207), kp(208));
        let (a, m) = (author.peer_id(), me.peer_id());

        let x = SignedExtras { mid: Some("w1-dm-empty"), order_us: Some(1_000_000), blob_pin: Some(""), ..SignedExtras::default() };
        assert_eq!(signature_version(&x), 2, "an empty pin is absent");
        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "dm", &m, &a, 1_000, &x, "hi");
        let dm = DirectMessagePayload {
            text: "hi".into(), ts: 1_000, sig, pk, mid: Some("w1-dm-empty".into()), reply_to: None, file_id: None,
            link_preview: None, convo: None, order_us: Some(1_000_000), album: None, rd: None,
            blob_pin: Some(Box::new(String::new())), msg_ext: None,
        };
        assert!(handle_direct_message(&a, &a, &m, "m-dev", dm, &path, &pass).is_some());
        assert_eq!(store.get_dm_message_sig_row("w1-dm-empty").expect("the DM lands").blob_pin, None, "push DM");

        crate::node::resolver::clear_all();
    }

    /// The caption of an offline image promotes the header's sentinel row only when it
    /// binds the pin and map that row holds: a caption signed over another pin is
    /// another version of the message and leaves the row as it was.
    #[test]
    fn w1_a_caption_with_another_pin_never_promotes_the_sentinel() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (alice, bob) = (kp(209), kp(210));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let (held_pin, other_pin, f) = (pin(), "0d".repeat(32), fid());
        let sentinel = format!("[file:{f}]");
        let x = SignedExtras { mid: Some("w1-cap"), file_id: Some(&f), order_us: Some(2_000_000), blob_pin: Some(&held_pin), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 2_000, &x, &sentinel);
        let header = FileHeaderPayload {
            fid: f.clone(), name: "p.webp".into(), ext: "webp".into(), mime: "image/webp".into(), size: 10, chunks: 0,
            img: true, w: None, h: None, mid: Some("w1-cap".into()), sid: None, cid: None, ts: 2_000, sig, pk,
            aes_key: None, aes_nonce: None, target: None, vthumb: None, blob: None,
            order_us: Some(2_000_000), album: None, inline_bytes: None, thumb: None, voice: false, author: None,
            sha256: None, meta_dev: None, blob_pin: Some(Box::new(held_pin.clone())), msg_ext: None,
        };
        persist_inline_image(&b, &a, &header, &sentinel, &path, &pass);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert_eq!(store.get_dm_message_sig_row("w1-cap").expect("the sentinel row").text, sentinel);

        let caption = |p: &str| {
            let x = SignedExtras { blob_pin: Some(p), ..x };
            let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 2_000, &x, "the caption");
            DirectMessagePayload {
                text: "the caption".into(), ts: 2_000, sig, pk, mid: Some("w1-cap".into()), reply_to: None,
                file_id: Some(f.clone()), link_preview: None, convo: None, order_us: Some(2_000_000), album: None, rd: None,
                blob_pin: Some(Box::new(p.to_owned())), msg_ext: None,
            }
        };
        let _ = handle_direct_message(&b, &b, &a, "a-dev", caption(&other_pin), &path, &pass);
        let row = store.get_dm_message_sig_row("w1-cap").unwrap();
        assert_eq!(row.text, sentinel, "a caption binding another pin never promotes the sentinel");
        assert!(row_verifies(&row, "w1-cap", &b, "dm", &a), "the row still verifies under its own fields");

        let _ = handle_direct_message(&b, &b, &a, "a-dev", caption(&held_pin), &path, &pass);
        let row = store.get_dm_message_sig_row("w1-cap").unwrap();
        assert_eq!(row.text, "the caption", "the caption binding the row's pin promotes it");
        assert!(row_verifies(&row, "w1-cap", &b, "dm", &a));
        crate::node::resolver::clear_all();
    }
}

// e15-sec242: a held DM row takes a copy's signature only when the copy names every field it holds.
#[cfg(test)]
mod sec242_fetch_tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::{sign_message_versioned, verify_message_signature_v2, PkCache, SignedExtras};

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &NativeKeypair) -> String {
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    /// Whether `row` verifies under its own fields, as a re-serve or a proof check reads it.
    fn row_verifies(row: &crate::storage::messages::MessageSigRow, mid: &str, signer: &str, ctx: &str) -> bool {
        let lp = row.link_preview.as_ref().map(crate::node::crypto_handler::link_preview_digest);
        let x = SignedExtras {
            mid: Some(mid), reply_to: row.reply_to_mid.as_deref(), file_id: row.file_id.as_deref(), order_us: row.order_us,
            lp_digest: lp.as_deref(), album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
        };
        verify_message_signature_v2(signer, row.signature.as_deref(), row.public_key.as_deref(), "dm", ctx,
            row.edited_at.unwrap_or(row.timestamp), &x, &row.text, &mut PkCache::new())
    }

    /// The push fetch twin of the sync arms: a caption promotes an offline image's
    /// sentinel row only when it names the row's date, reply, file, stamp and album. A
    /// caption naming any other is another version of the message and leaves the row
    /// verifying as it was; the honest caption (its empty reply slot read as none, as
    /// the signature reads it) still promotes it.
    #[test]
    fn a_caption_naming_another_file_or_stamp_never_promotes_the_sentinel() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("push.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (alice, bob) = (kp(242), kp(243));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        let (f, other_f) = ("f1".repeat(32), "f2".repeat(32));
        let (album, other_album) = ("1e4f0c2a-0000-4000-8000-00000000a242", "1e4f0c2a-0000-4000-8000-00000000b242");
        let sentinel = format!("[file:{f}]");
        let x = SignedExtras { mid: Some("s242-cap"), file_id: Some(&f), order_us: Some(2_000_000), album: Some(album), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, 2_000, &x, &sentinel);
        let header = FileHeaderPayload {
            fid: f.clone(), name: "p.webp".into(), ext: "webp".into(), mime: "image/webp".into(), size: 10, chunks: 0,
            img: true, w: None, h: None, mid: Some("s242-cap".into()), sid: None, cid: None, ts: 2_000, sig, pk,
            aes_key: None, aes_nonce: None, target: None, vthumb: None, blob: None,
            order_us: Some(2_000_000), album: Some(album.into()), inline_bytes: None, thumb: None, voice: false, author: None,
            sha256: None, meta_dev: None, blob_pin: None, msg_ext: None,
        };
        persist_inline_image(&b, &a, &header, &sentinel, &path, &pass);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let held = store.get_dm_message_sig_row("s242-cap").expect("the sentinel row");
        assert_eq!(held.text, sentinel);
        assert!(row_verifies(&held, "s242-cap", &b, &a), "precondition: the sentinel row verifies");

        // (what differs, ts, reply_to, file_id, order_us, album)
        type Case<'a> = (&'a str, i64, Option<&'a str>, Option<&'a str>, Option<i64>, Option<&'a str>);
        let caption = |(_, ts, reply_to, file_id, order_us, album): Case| {
            let x = SignedExtras { mid: Some("s242-cap"), reply_to, file_id, order_us, album, ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "dm", &a, &b, ts, &x, "the caption");
            DirectMessagePayload {
                text: "the caption".into(), ts, sig, pk, mid: Some("s242-cap".into()), reply_to: reply_to.map(Into::into),
                file_id: file_id.map(Into::into), link_preview: None, convo: None, order_us, album: album.map(Into::into), rd: None,
                blob_pin: None, msg_ext: None,
            }
        };
        let honest: Case = ("nothing", 2_000, Some(""), Some(&f), Some(2_000_000), Some(album));
        let cases: [Case; 8] = [
            ("date", 2_001, None, Some(&f), Some(2_000_000), Some(album)),
            ("reply", 2_000, Some("s242-parent"), Some(&f), Some(2_000_000), Some(album)),
            ("file", 2_000, None, Some(&other_f), Some(2_000_000), Some(album)),
            ("file dropped", 2_000, None, None, Some(2_000_000), Some(album)),
            ("stamp", 2_000, None, Some(&f), Some(2_000_001), Some(album)),
            ("stamp dropped", 2_000, None, Some(&f), None, Some(album)),
            ("album", 2_000, None, Some(&f), Some(2_000_000), Some(other_album)),
            ("album dropped", 2_000, None, Some(&f), Some(2_000_000), None),
        ];
        for case in cases {
            let _ = handle_direct_message(&b, &b, &a, "a-dev", caption(case), &path, &pass);
            let row = store.get_dm_message_sig_row("s242-cap").unwrap();
            assert_eq!(row.text, sentinel, "{}: a caption naming another promoted the sentinel", case.0);
            assert_eq!(row.signature, held.signature, "{}: the row kept its signature", case.0);
            assert!(row_verifies(&row, "s242-cap", &b, &a), "{}: the row still verifies under its own fields", case.0);
        }

        let _ = handle_direct_message(&b, &b, &a, "a-dev", caption(honest), &path, &pass);
        let row = store.get_dm_message_sig_row("s242-cap").unwrap();
        assert_eq!(row.text, "the caption", "the honest caption promotes the sentinel");
        assert!(row_verifies(&row, "s242-cap", &b, &a));
        crate::node::resolver::clear_all();
    }

    fn setup(tag: &str) -> (crate::test_tmp::TestDir, String, String, NativeKeypair, String, String) {
        crate::node::resolver::clear_all();
        crate::node::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join(format!("{tag}.db")).to_string_lossy().into_owned();
        let (us, author) = (kp(246), kp(247));
        let (a, b) = (us.peer_id(), author.peer_id());
        (tmp, path, "ab".repeat(32), author, a, b)
    }

    /// A held DM by `author` in its conversation with `a`, posted at `ts` with `text`.
    fn held(store: &crate::storage::MessageStore, author: &NativeKeypair, a: &str, b: &str, mid: &str, ts: i64, text: &str) {
        let x = SignedExtras { mid: Some(mid), order_us: Some(2_000_000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(author, &pk_b64(author), "dm", a, b, ts, &x, text);
        store.insert(b, text, false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(2_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
        assert!(row_verifies(&store.get_dm_message_sig_row(mid).unwrap(), mid, b, a), "precondition");
    }

    fn card(title: &str) -> LinkPreviewRef {
        serde_json::from_value(serde_json::json!({ "url": "https://example.com/r", "title": title, "domain": "example.com" })).unwrap()
    }

    /// A pushed card verifies over the date the row holds, never the frame's: one signed
    /// over another date never lands, the author's lands whatever date the frame names.
    #[test]
    fn sec242_a_pushed_card_signed_over_another_date_never_lands() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass, author, a, b) = setup("card");
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        held(&store, &author, &a, &b, "rv-card", 2_000, "words");
        let lp = card("r");
        let d = crate::node::crypto_handler::link_preview_digest(&lp);
        let x = SignedExtras { mid: Some("rv-card"), order_us: Some(2_000_000), lp_digest: Some(&d), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "dm", &a, &b, 2_500, &x, "words");
        let _ = handle_link_preview_set(&b, &a, "rv-card".into(), Some(Box::new(lp.clone())), 2_500, sig, pk, crate::node::types::now_ms(), &path, &pass);
        let row = store.get_dm_message_sig_row("rv-card").unwrap();
        assert!(row_verifies(&row, "rv-card", &b, &a), "a pushed card signed over another date left the row verifying under none of its fields (card {:?})", row.link_preview.map(|c| c.title));

        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "dm", &a, &b, 2_000, &x, "words");
        let _ = handle_link_preview_set(&b, &a, "rv-card".into(), Some(Box::new(lp.clone())), 2_500, sig, pk, crate::node::types::now_ms(), &path, &pass);
        let row = store.get_dm_message_sig_row("rv-card").unwrap();
        assert_eq!(row.link_preview.as_ref(), Some(&lp), "the author's card over the row's date lands under a frame naming another");
        assert!(row_verifies(&row, "rv-card", &b, &a));
        crate::node::resolver::clear_all();
    }

    /// A pushed edit with the row's own words stamps `edited_at` only on a row that
    /// already holds that edit's signature (a drained edit); on any other row the
    /// stamp would leave it verifying under none of its fields.
    #[test]
    fn sec242_a_pushed_same_words_edit_never_breaks_the_row() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass, author, a, b) = setup("edit");
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        held(&store, &author, &a, &b, "rv-edit", 2_000, "words");
        let x = SignedExtras { mid: Some("rv-edit"), order_us: Some(2_000_000), ..SignedExtras::default() };
        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "dm", &a, &b, 2_700, &x, "words");
        let _ = handle_edit_message(&b, &a, "rv-edit".into(), "words".into(), 2_700, sig, pk, &path, &pass);
        let row = store.get_dm_message_sig_row("rv-edit").unwrap();
        assert!(row_verifies(&row, "rv-edit", &b, &a), "a same-words pushed edit left the row verifying under none of its fields (edited_at {:?})", row.edited_at);

        // The drained shape: the row came as the edit itself (its date, its signature).
        held(&store, &author, &a, &b, "rv-drained", 2_700, "words");
        let x = SignedExtras { mid: Some("rv-drained"), ..x };
        let (sig, pk) = sign_message_versioned(&author, &pk_b64(&author), "dm", &a, &b, 2_700, &x, "words");
        let _ = handle_edit_message(&b, &a, "rv-drained".into(), "words".into(), 2_700, sig, pk, &path, &pass);
        let row = store.get_dm_message_sig_row("rv-drained").unwrap();
        assert_eq!(row.edited_at, Some(2_700), "the drained edit shows as edited");
        assert!(row_verifies(&row, "rv-drained", &b, &a));
        crate::node::resolver::clear_all();
    }
}
