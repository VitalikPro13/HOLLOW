use std::collections::HashMap;

use base64::Engine;
use tokio::sync::mpsc;

use crate::crdt::server_state::ServerState;
use crate::crypto::{MlsManager, OlmManager, CryptoStore};
use crate::identity::native_identity::NativeKeypair;
use super::crypto_handler::{
    send_mls_broadcast,
    send_encrypted_message, send_encrypted_message_in_room,
    send_message_to_peer, send_raw_to_identity,
};
use super::types::*;

// ── WebRtcPeerConnected ──────────────────────────────────────────────

pub(crate) fn handle_webrtc_peer_connected(
    peer_id: String,
    webrtc_peers: &mut std::collections::HashSet<String>,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
) {
    hollow_log!("[HOLLOW-WEBRTC] Data channel ready for {peer_id}");
    webrtc_peers.insert(peer_id.clone());
    // Update gossip peer scores: mark connected.
    for overlay in gossip_overlays.values_mut() {
        if let Some(score) = overlay.peer_scores.get_mut(&peer_id) {
            score.mark_connected();
        }
    }
}

// ── WebRtcPeerDisconnected ───────────────────────────────────────────

pub(crate) fn handle_webrtc_peer_disconnected(
    peer_id: String,
    webrtc_peers: &mut std::collections::HashSet<String>,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
) {
    hollow_log!("[HOLLOW-WEBRTC] Data channel closed for {peer_id}");
    webrtc_peers.remove(&peer_id);
    // Update gossip peer scores: mark disconnected.
    for overlay in gossip_overlays.values_mut() {
        if let Some(score) = overlay.peer_scores.get_mut(&peer_id) {
            score.mark_disconnected();
        }
    }
}

/// Whether we open, or answer, a general data channel with `peer`: our own
/// device, an accepted friend, or someone we share a server with. Its ICE
/// candidates carry our addresses, so a stranger who merely got into a room with
/// us (our inbox is open to anyone) never gets one (J1). Share links keep their
/// own lane and are not gated here. The event loop uses the `_off_loop` form.
#[cfg(test)]
pub(crate) fn data_channel_peer_allowed(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    data_channel_peer_known(server_states, local_master, peer).unwrap_or_else(|| {
        super::social::holds_accepted_friend(db_path, db_passphrase, &super::resolver::resolve(peer))
    })
}

/// [`data_channel_peer_allowed`] for the event loop, which must not open the store
/// itself: the friend row is read on the blocking pool.
pub(crate) async fn data_channel_peer_allowed_off_loop(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    if let Some(known) = data_channel_peer_known(server_states, local_master, peer) {
        return known;
    }
    let (db, pass, master) = (db_path.to_string(), db_passphrase.to_string(), super::resolver::resolve(peer));
    tokio::task::spawn_blocking(move || super::social::holds_accepted_friend(&db, &pass, &master))
        .await
        .unwrap_or(false)
}

/// The answer the in-memory state gives, `None` when only the friend row can tell.
pub(crate) fn data_channel_peer_known(
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    peer: &str,
) -> Option<bool> {
    if super::resolver::same_identity(peer, local_master) {
        return Some(true);
    }
    if super::blocklist::is_blocked(peer) {
        return Some(false);
    }
    server_states
        .values()
        .any(|s| !s.is_deleted() && s.seats_peer(peer) && s.seats_peer(local_master))
        .then_some(true)
}

// ── WebRtcSendSignal ─────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_webrtc_send_signal(
    peer_id: String,
    signal_type: String,
    payload: String,
    conn_id: String,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if signal_type == "offer"
        && !data_channel_peer_allowed_off_loop(server_states, local_master, &peer_id, db_path, db_passphrase).await
    {
        hollow_log!("[HOLLOW-WEBRTC] Not dialling {peer_id}: no friendship or shared server");
        return;
    }
    // HOL-SEC-237: the general lane to a non-friend is relay-only (Share keeps its
    // own STUN-only rules).
    let payload = if matches!(signal_type.as_str(), "offer" | "answer" | "ice") {
        let Some(p) = super::ice_privacy::outgoing(payload, &peer_id, local_master, db_path, db_passphrase).await else {
            return;
        };
        p
    } else {
        payload
    };
    let msg = match signal_type.as_str() {
        "offer" => HavenMessage::RtcOffer { sdp: payload, conn_id },
        "answer" => HavenMessage::RtcAnswer { sdp: payload, conn_id },
        "ice" => {
            // Parse ICE candidate JSON payload.
            if let Ok(ice) = serde_json::from_str::<serde_json::Value>(&payload) {
                HavenMessage::RtcIceCandidate {
                    candidate: ice["candidate"].as_str().unwrap_or("").to_string(),
                    sdp_mid: ice["sdpMid"].as_str().unwrap_or("").to_string(),
                    sdp_mline_index: ice["sdpMLineIndex"].as_u64().unwrap_or(0) as u32,
                    conn_id,
                }
            } else {
                hollow_log!("[HOLLOW-WEBRTC] Failed to parse ICE payload");
                return;
            }
        }
        _ => {
            hollow_log!("[HOLLOW-WEBRTC] Unknown signal type: {signal_type}");
            return;
        }
    };
    // Multi-device: `peer_id` may be the conversation MASTER, which no socket
    // authenticates as, so the signal would be silently dropped and the data
    // channel never forms. Target ONE concrete online device, NOT a fan-out: a
    // duplicate offer to several devices creates competing peer connections for a
    // single `conn_id`. Deterministic (lowest device id), so both sides agree.
    let target = pick_online_device(ws_room_peers, &peer_id);
    send_message_to_peer(ws_cmd_tx, ws_room_peers, &target, msg);
}

/// Pick ONE concrete online device for an identity addressed by `peer_id` (which
/// may be a master id), so a `conn_id`-keyed signal the UI addressed by master
/// reaches a real device instead of being dropped.
///
/// CRITICAL: if `peer_id` is ALREADY a live device id, return it UNCHANGED. That
/// is what keeps an ANSWER and its ICE flowing back to the EXACT device that sent
/// the offer; re-picking a sibling would break the `conn_id` negotiation. The
/// master-to-device pick applies only to an OUTBOUND offer, deterministically.
fn pick_online_device(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_id: &str,
) -> String {
    // Already a live device → use it as-is (answer/ICE back to the exact peer).
    if ws_room_peers.values().any(|peers| peers.contains(peer_id)) {
        return peer_id.to_string();
    }
    let mut devices = super::crypto_handler::online_devices_for(ws_room_peers, peer_id);
    if devices.is_empty() {
        return peer_id.to_string();
    }
    devices.sort();
    devices.into_iter().next().unwrap_or_else(|| peer_id.to_string())
}

// ── CallSendSignal ───────────────────────────────────────────────────

/// Send one 1:1 call signal, Olm-encrypted, to the device(s) it belongs to.
///
/// SECURITY (TRANSPORT-1): a bare `HavenMessage::Call*` frame let the relay read
/// the call's AES-128-GCM SFrame media key out of the invite, read every SDP and
/// ICE candidate, and inject a forged CallAccept carrying a key it chose. The
/// signal rides `MessageEnvelope::CallSignal` inside Olm now, and the receive side
/// rejects any Call* that arrives in the clear.
///
/// No session means no send: a call signal is NEVER worth a plaintext fallback.
/// Boxed in its own frame: the event loop sits near the bottom of the Windows
/// debug worker stack, and the per-target scrub made this future larger.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_call_send_signal<'a>(
    peer_id: String,
    signal_type: String,
    payload: String,
    call_book: &'a mut super::call_book::CallBook,
    olm: &'a mut OlmManager,
    crypto_store: &'a CryptoStore,
    event_tx: &'a mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &'a tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &'a HashMap<String, std::collections::HashSet<String>>,
    key_request_in_flight: &'a mut HashMap<String, std::time::Instant>,
    // THIS device's identity — signs the KeyRequest.
    device_keypair: &'a NativeKeypair,
    device_peer_id: &'a str,
    // OUR master id — one half of the deterministic DM room code.
    local_master: &'a str,
    db_path: &'a str,
    db_passphrase: &'a str,
) -> super::swarm::BoxedStep<'a> {
    Box::pin(call_send_signal(
        peer_id, signal_type, payload, call_book, olm, crypto_store, event_tx, ws_cmd_tx,
        ws_room_peers, key_request_in_flight, device_keypair, device_peer_id, local_master,
        db_path, db_passphrase,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn call_send_signal(
    peer_id: String,
    signal_type: String,
    payload: String,
    call_book: &mut super::call_book::CallBook,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    device_keypair: &NativeKeypair,
    device_peer_id: &str,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let Some(msg) = build_call_signal(&signal_type, payload.clone()) else { return; };
    match &msg {
        HavenMessage::CallAccept { call_id, .. } => call_book.note_answer(call_id, true),
        HavenMessage::CallEnd { call_id } | HavenMessage::CallReject { call_id } | HavenMessage::CallBusy { call_id } => {
            call_book.note_answer(call_id, false);
        }
        _ => {}
    }
    let targets = call_targets(call_book, ws_room_peers, &peer_id, &msg);
    if targets.is_empty() {
        hollow_log!("[HOLLOW-CALL] {signal_type} for {peer_id} not sent: nobody has taken the call yet");
    }
    for target in targets {
        // HOL-SEC-237: a relay-only leg's signals name no direct address of ours.
        // Dart addresses an outgoing call by the friend's MASTER, which is never
        // trusted (G1), so the leg is judged as the device the call book sends it
        // to; a target the book did not place is judged as what Dart addressed.
        let judged = if target.placed { &target.device } else { &peer_id };
        let Some(kept) = super::ice_privacy::outgoing(payload.clone(), judged, local_master, db_path, db_passphrase).await else {
            continue;
        };
        let Some(msg) = build_call_signal(&signal_type, kept) else { continue };
        send_call_signal_to(
            &target.device, &signal_type, &peer_id, &msg, olm, crypto_store, event_tx, ws_cmd_tx,
            ws_room_peers, key_request_in_flight, device_keypair, device_peer_id, local_master,
        ).await;
    }
}

/// One device a call signal of ours goes to.
struct CallTarget {
    device: String,
    /// The call book put it there (it rang, answered, or rang us), so the leg
    /// is with this device; otherwise it is only a pick for the addressed id.
    placed: bool,
}

impl CallTarget {
    fn placed(device: impl Into<String>) -> Self {
        Self { device: device.into(), placed: true }
    }

    fn picked(device: impl Into<String>) -> Self {
        Self { device: device.into(), placed: false }
    }
}

/// The devices one of our call signals goes to. The UI addresses an outgoing
/// call by the friend's MASTER, which no socket authenticates as: the invite
/// rings EVERY online device of theirs, and once one accepts, everything else
/// about that call goes to it alone. A signal already addressed to a live device
/// (an answer back to the caller) goes there unchanged.
fn call_targets(
    book: &mut super::call_book::CallBook,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_id: &str,
    msg: &HavenMessage,
) -> Vec<CallTarget> {
    if let HavenMessage::CallInvite { call_id, .. } = msg {
        let mut devices = super::crypto_handler::online_devices_for(ws_room_peers, peer_id);
        if devices.is_empty() {
            return vec![CallTarget::picked(peer_id)];
        }
        devices.sort();
        book.start_ring(call_id, &super::resolver::resolve(peer_id), &devices);
        return devices.into_iter().map(CallTarget::placed).collect();
    }
    if ws_room_peers.values().any(|peers| peers.contains(peer_id)) {
        return vec![CallTarget::picked(peer_id)];
    }
    let hangup = matches!(msg, HavenMessage::CallEnd { .. });
    if let Some(call_id) = call_id_of(msg).filter(|c| book.is_ring(c)) {
        let targets = match book.answered_device(call_id) {
            Some(device) => vec![device.to_string()],
            None if hangup => book.rung_devices(call_id),
            None => Vec::new(),
        };
        if hangup {
            book.forget(call_id);
        }
        return targets.into_iter().map(CallTarget::placed).collect();
    }
    if let Some(call_id) = call_id_of(msg)
        && let Some(caller) = book.caller_device(call_id).map(str::to_string)
    {
        if matches!(msg, HavenMessage::CallEnd { .. } | HavenMessage::CallReject { .. } | HavenMessage::CallBusy { .. }) {
            book.forget_incoming(call_id);
        }
        return vec![CallTarget::placed(caller)];
    }
    if let Some(device) = book.answered_device_for_master(&super::resolver::resolve(peer_id)) {
        return vec![CallTarget::placed(device)];
    }
    vec![CallTarget::picked(pick_online_device(ws_room_peers, peer_id))]
}

/// The call a signal is about, when it names one.
fn call_id_of(msg: &HavenMessage) -> Option<&str> {
    let id = match msg {
        HavenMessage::CallInvite { call_id, .. }
        | HavenMessage::CallAccept { call_id, .. }
        | HavenMessage::CallReject { call_id }
        | HavenMessage::CallEnd { call_id }
        | HavenMessage::CallBusy { call_id }
        | HavenMessage::CallMediaRestart { call_id }
        | HavenMessage::CallAnsweredElsewhere { call_id }
        | HavenMessage::CallSdpOffer { call_id, .. }
        | HavenMessage::CallSdpAnswer { call_id, .. }
        | HavenMessage::CallIceCandidate { call_id, .. }
        | HavenMessage::CallVideoState { call_id, .. }
        | HavenMessage::CallAudioState { call_id, .. }
        | HavenMessage::CallScreenState { call_id, .. }
        | HavenMessage::CallScreenOffer { call_id, .. }
        | HavenMessage::CallScreenAnswer { call_id, .. }
        | HavenMessage::CallScreenIce { call_id, .. }
        | HavenMessage::CallScreenWatch { call_id, .. }
        | HavenMessage::CallRecordingState { call_id, .. } => call_id,
        _ => return None,
    };
    (!id.is_empty()).then_some(id.as_str())
}

#[allow(clippy::too_many_arguments)]
async fn send_call_signal_to(
    target: &str,
    signal_type: &str,
    addressed: &str,
    msg: &HavenMessage,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    device_keypair: &NativeKeypair,
    device_peer_id: &str,
    local_master: &str,
) {
    // Observability: the outgoing call path used to be fully silent, so an invite
    // aimed at a stale-presence peer vanished with no trace anywhere. Log the
    // resolved target for LOW-VOLUME control signals; sdp/ice floods stay quiet.
    let reachable = ws_room_peers.values().any(|ps| ps.contains(target));
    let control = matches!(
        signal_type,
        "invite" | "accept" | "reject" | "end" | "busy" | "media_restart"
            | "recording_start" | "recording_stop"
    );
    if control || !reachable {
        hollow_log!(
            "[HOLLOW-CALL] Send {signal_type} for {addressed} -> device {target} ({})",
            if reachable { "in-room" } else { "UNREACHABLE — will be dropped" }
        );
    }

    if !olm.has_session(target) {
        // NO plaintext fallback — the whole point of the fix.
        hollow_log!(
            "[HOLLOW-CALL] No Olm session with {target} — call signal {signal_type} DROPPED, requesting key bundle"
        );
        request_key_bundle_throttled(
            ws_cmd_tx, ws_room_peers, key_request_in_flight,
            device_keypair, device_peer_id, target, reachable,
        );
        return;
    }

    let envelope = MessageEnvelope::CallSignal { signal: Box::new(msg.clone()) };
    let Ok(json) = serde_json::to_string(&envelope) else {
        hollow_log!("[HOLLOW-CALL] Failed to serialize {signal_type} envelope — dropped");
        return;
    };

    // Route into the DETERMINISTIC DM room, not a first-match lookup: the callee
    // device is typically co-present in several rooms, and picking one it has since
    // left buffers the frame against a room it never rejoins. Both sides are in it.
    let dm_room = dm_room_code(local_master, &super::resolver::resolve(target));
    let in_dm_room = ws_room_peers.get(&dm_room).is_some_and(|p| p.contains(target));
    if in_dm_room {
        send_encrypted_message_in_room(
            olm, crypto_store, target, &dm_room, &json, event_tx, ws_cmd_tx,
        ).await;
    } else {
        // Not in the DM room (a conference guest, a forwarder-only peer, a
        // device mid-rejoin). Delivering through whatever room we do share
        // beats dropping the call.
        hollow_log!(
            "[HOLLOW-CALL] {target} not in DM room {dm_room} — falling back to first-match room"
        );
        send_encrypted_message(
            olm, crypto_store, target, &json, event_tx, ws_cmd_tx, ws_room_peers,
        ).await;
    }
}

/// A call signal the NODE decides to send (busy, answered elsewhere, the end of a
/// ring another device declined), queued on the Olm lane in program order.
fn carry_call_signal(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_master: &str,
    device: &str,
    msg: HavenMessage,
) {
    let Ok(json) = serde_json::to_string(&MessageEnvelope::CallSignal { signal: Box::new(msg) }) else { return };
    let dm_room = dm_room_code(local_master, &super::resolver::resolve(device));
    let room = ws_room_peers.get(&dm_room).is_some_and(|p| p.contains(device)).then_some(dm_room);
    super::olm_lane::carry_json(ws_cmd_tx, device, room.as_deref(), json, super::olm_lane::NoSession::Drop);
}

/// Ask `target` for a fresh key bundle, at most once per `KEY_REQUEST_THROTTLE`.
/// Mirrors `message_ops::queue_dm_key_request` minus the queueing: a call signal is
/// live control traffic, so a stale one replayed later is worse than nothing.
fn request_key_bundle_throttled(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    device_keypair: &NativeKeypair,
    device_peer_id: &str,
    target: &str,
    target_online: bool,
) {
    const KEY_REQUEST_THROTTLE: std::time::Duration = std::time::Duration::from_secs(10);
    let fresh = key_request_in_flight
        .get(target)
        .is_some_and(|t| t.elapsed() < KEY_REQUEST_THROTTLE);
    if fresh || !target_online {
        return;
    }
    send_message_to_peer(
        ws_cmd_tx, ws_room_peers, target,
        super::crypto_handler::signed_key_request(device_keypair, device_peer_id, target),
    );
    key_request_in_flight.insert(target.to_string(), std::time::Instant::now());
}

/// JSON string field with the signal-payload convention: missing → "".
fn jstr(v: &serde_json::Value, key: &str) -> String {
    v[key].as_str().unwrap_or("").to_string()
}

/// Build the outbound 1:1 call-signal message. Signal types are WHITELISTED —
/// an unknown type logs and yields `None` (dropped by design); a known
/// JSON-carrying type with an unparseable payload also yields `None`.
fn build_call_signal(signal_type: &str, payload: String) -> Option<HavenMessage> {
    match signal_type {
        "invite" => Some(build_call_invite(payload)),
        "accept" => Some(build_call_accept(payload)),
        "reject" => Some(HavenMessage::CallReject { call_id: payload }),
        "end" => Some(HavenMessage::CallEnd { call_id: payload }),
        "busy" => Some(HavenMessage::CallBusy { call_id: payload }),
        // Bare call id, like reject/end/busy — NOT a JSON payload, so it
        // belongs here and not in build_call_json_signal.
        "media_restart" => Some(HavenMessage::CallMediaRestart { call_id: payload }),
        _ => build_call_json_signal(signal_type, &payload),
    }
}

/// CallInvite: JSON payload preferred, bare call-id string as legacy fallback.
fn build_call_invite(payload: String) -> HavenMessage {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&payload) {
        HavenMessage::CallInvite {
            call_id: jstr(&v, "call_id"),
            video: v["video"].as_bool().unwrap_or(false),
            sframe_key: jstr(&v, "sframe_key"),
        }
    } else {
        HavenMessage::CallInvite { call_id: payload, video: false, sframe_key: String::new() }
    }
}

/// CallAccept: JSON payload preferred, bare call-id string as legacy fallback.
fn build_call_accept(payload: String) -> HavenMessage {
    if let Ok(v) = serde_json::from_str::<serde_json::Value>(&payload) {
        HavenMessage::CallAccept {
            call_id: v["call_id"].as_str().unwrap_or(&payload).to_string(),
            sframe_key: jstr(&v, "sframe_key"),
        }
    } else {
        HavenMessage::CallAccept { call_id: payload, sframe_key: String::new() }
    }
}

/// Call signal types whose payload MUST be valid JSON (no legacy fallback).
/// Unknown types log "Unknown call signal type"; a known type with a bad payload
/// logs a parse failure, so an unknown type never reports one.
fn build_call_json_signal(signal_type: &str, payload: &str) -> Option<HavenMessage> {
    let parsed = serde_json::from_str::<serde_json::Value>(payload).ok();
    let msg = match signal_type {
        "sdp_offer" => parsed.map(|v| HavenMessage::CallSdpOffer {
            call_id: jstr(&v, "call_id"),
            sdp: jstr(&v, "sdp"),
        }),
        "sdp_answer" => parsed.map(|v| HavenMessage::CallSdpAnswer {
            call_id: jstr(&v, "call_id"),
            sdp: jstr(&v, "sdp"),
        }),
        "ice" => parsed.map(|v| HavenMessage::CallIceCandidate {
            call_id: jstr(&v, "call_id"),
            candidate: jstr(&v, "candidate"),
            sdp_mid: jstr(&v, "sdpMid"),
            sdp_mline_index: v["sdpMLineIndex"].as_u64().unwrap_or(0) as u32,
        }),
        "video_state" => parsed.map(|v| HavenMessage::CallVideoState {
            call_id: jstr(&v, "call_id"),
            enabled: v["enabled"].as_bool().unwrap_or(false),
        }),
        "audio_state" => parsed.map(|v| HavenMessage::CallAudioState {
            call_id: jstr(&v, "call_id"),
            muted: v["muted"].as_bool().unwrap_or(false),
            deafened: v["deafened"].as_bool().unwrap_or(false),
        }),
        "screen_state" => parsed.map(|v| HavenMessage::CallScreenState {
            call_id: jstr(&v, "call_id"),
            enabled: v["enabled"].as_bool().unwrap_or(false),
            quality: v["quality"].as_str().map(|s| s.to_string()),
        }),
        "screen_offer" => parsed.map(|v| HavenMessage::CallScreenOffer {
            call_id: jstr(&v, "call_id"),
            sdp: jstr(&v, "sdp"),
        }),
        "screen_answer" => parsed.map(|v| HavenMessage::CallScreenAnswer {
            call_id: jstr(&v, "call_id"),
            sdp: jstr(&v, "sdp"),
        }),
        "screen_ice" => parsed.map(|v| HavenMessage::CallScreenIce {
            call_id: jstr(&v, "call_id"),
            candidate: jstr(&v, "candidate"),
            sdp_mid: jstr(&v, "sdpMid"),
            sdp_mline_index: v["sdpMLineIndex"].as_u64().unwrap_or(0) as u32,
            role: jstr(&v, "role"),
        }),
        "screen_watch" => parsed.map(|v| HavenMessage::CallScreenWatch {
            call_id: jstr(&v, "call_id"),
            want: v["want"].as_bool().unwrap_or(false),
            viewer_width: v["viewer_width"].as_u64().unwrap_or(0) as u32,
            viewer_height: v["viewer_height"].as_u64().unwrap_or(0) as u32,
        }),
        "recording_start" | "recording_stop" => parsed.map(|v| HavenMessage::CallRecordingState {
            call_id: jstr(&v, "call_id"),
            recording: v["recording"].as_bool().unwrap_or(signal_type == "recording_start"),
        }),
        _ => {
            hollow_log!("[HOLLOW-CALL] Unknown call signal type: {signal_type}");
            return None;
        }
    };
    if msg.is_none() {
        // Historic log labels: "ice" reported as "ICE", every other type by name.
        let label = if signal_type == "ice" { "ICE" } else { signal_type };
        hollow_log!("[HOLLOW-CALL] Failed to parse {label} payload");
    }
    msg
}

// ── CallSignal (receive) ─────────────────────────────────────────────

/// Handle one DECRYPTED 1:1 call signal and hand it to Dart as a
/// `NetworkEvent::CallSignal`.
///
/// `peer_str` is the sender DEVICE the Olm session authenticated. `signal` is
/// WHITELISTED again on the way out: anything but the 17 `Call*` variants inside a
/// `CallSignal` envelope is smuggling another message type past its own gate.
/// Whether `peer` may ring us: our own device, or an accepted friend who is not
/// blocked. The app only offers calls between friends, so this holds a modified
/// client to the same rule.
fn call_invite_allowed(local_master: &str, peer: &str, db_path: &str, db_passphrase: &str) -> bool {
    if super::resolver::same_identity(peer, local_master) {
        return true;
    }
    if super::blocklist::is_blocked(peer) {
        return false;
    }
    let master = super::resolver::resolve(peer);
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|st| st.get_friend_status(&master).ok().flatten())
        .as_deref()
        == Some("accepted")
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_call_signal_message(
    peer_str: &str,
    master_peer_str: &str,
    signal: HavenMessage,
    call_book: &mut super::call_book::CallBook,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    db_path: &str,
    db_passphrase: &str,
) {
    if !call_signal_admitted(&signal, peer_str, master_peer_str, call_book, ws_cmd_tx, ws_room_peers) {
        return;
    }
    // One emit helper so every arm below is just its payload shape.
    macro_rules! emit {
        ($kind:expr, $payload:expr) => {{
            let _ = event_tx.send(NetworkEvent::CallSignal {
                peer_id: peer_str.to_string(),
                signal_type: $kind.to_string(),
                payload: $payload,
            }).await;
        }};
    }

    match signal {
        HavenMessage::CallInvite { call_id, video, sframe_key } => {
            // Only an accepted friend or our own device rings us; anyone else,
            // a blocked friend included, is dropped here, which kills the whole
            // call flow (M2). Strangers talk in voice channels.
            if !call_invite_allowed(master_peer_str, peer_str, db_path, db_passphrase) {
                hollow_log!("[HOLLOW-CALL] Dropped CallInvite from {peer_str}: not a friend");
                return;
            }
            // One call at a time for the whole identity.
            match call_book.invite_verdict(&super::resolver::resolve(peer_str)) {
                super::call_book::InviteVerdict::Ring => {}
                super::call_book::InviteVerdict::LeaveToSibling => {
                    hollow_log!("[HOLLOW-CALL] CallInvite from {peer_str} call={call_id} left to our device in a call or room");
                    return;
                }
                super::call_book::InviteVerdict::Busy => {
                    hollow_log!("[HOLLOW-CALL] Busy elsewhere, answering CallInvite from {peer_str} call={call_id} busy");
                    carry_call_signal(ws_cmd_tx, ws_room_peers, master_peer_str, peer_str,
                        HavenMessage::CallBusy { call_id: call_id.clone() });
                    emit!("invite_busy", serde_json::json!({ "call_id": call_id, "video": video }).to_string());
                    return;
                }
            }
            if !call_book.note_incoming(&call_id, peer_str) {
                hollow_log!("[HOLLOW-CALL] Dropped CallInvite from {peer_str} call={call_id}: another device holds that call");
                return;
            }
            // SECURITY (Phase 6.25): Don't log sframe_key length/presence.
            hollow_log!("[HOLLOW-CALL] CallInvite from {peer_str} call={call_id} video={video} key_len={}", sframe_key.len());
            emit!("invite", serde_json::json!({
                "call_id": call_id,
                "video": video,
                "sframe_key": sframe_key,
            }).to_string());
        }
        HavenMessage::CallAccept { call_id, sframe_key } => {
            hollow_log!("[HOLLOW-CALL] CallAccept from {peer_str} call={call_id}");
            emit!("accept", serde_json::json!({
                "call_id": call_id,
                "sframe_key": sframe_key,
            }).to_string());
        }
        HavenMessage::CallReject { call_id } => {
            hollow_log!("[HOLLOW-CALL] CallReject from {peer_str} call={call_id}");
            emit!("reject", call_id);
        }
        HavenMessage::CallEnd { call_id } => {
            hollow_log!("[HOLLOW-CALL] CallEnd from {peer_str} call={call_id}");
            emit!("end", call_id);
        }
        HavenMessage::CallBusy { call_id } => {
            hollow_log!("[HOLLOW-CALL] CallBusy from {peer_str} call={call_id}");
            emit!("busy", call_id);
        }
        HavenMessage::CallMediaRestart { call_id } => {
            hollow_log!("[HOLLOW-CALL] CallMediaRestart from {peer_str} call={call_id}");
            emit!("media_restart", call_id);
        }
        HavenMessage::CallAnsweredElsewhere { call_id } => {
            hollow_log!("[HOLLOW-CALL] CallAnsweredElsewhere from {peer_str} call={call_id}");
            emit!("answered_elsewhere", call_id);
        }
        HavenMessage::CallSdpOffer { call_id, sdp } => {
            // SECURITY (Phase 6.25): SDP size limit.
            match super::sdp_gate::refusal(&sdp) {
                None => {}
                Some(super::sdp_gate::SdpRefusal::TooLarge) => {
                    hollow_log!("[HOLLOW-SECURITY] BLOCKED CallSdpOffer — size {} exceeds limit from {peer_str}", sdp.len());
                    return;
                }
                Some(why) => {
                    // Dart rebuilds the media session (rate-limited), as for a lost link.
                    hollow_log!("[HOLLOW-SECURITY] BLOCKED CallSdpOffer from {peer_str} call={call_id}: {why}");
                    emit!("sdp_over_cap", serde_json::json!({"call_id": call_id, "of": "sdp_offer"}).to_string());
                    return;
                }
            }
            hollow_log!("[HOLLOW-CALL] CallSdpOffer from {peer_str} call={call_id}");
            emit!("sdp_offer", serde_json::json!({
                "call_id": call_id,
                "sdp": sdp,
            }).to_string());
        }
        HavenMessage::CallSdpAnswer { call_id, sdp } => {
            match super::sdp_gate::refusal(&sdp) {
                None => {}
                Some(super::sdp_gate::SdpRefusal::TooLarge) => {
                    hollow_log!("[HOLLOW-SECURITY] BLOCKED CallSdpAnswer — size {} exceeds limit from {peer_str}", sdp.len());
                    return;
                }
                Some(why) => {
                    // Dart rebuilds the media session (rate-limited), as for a lost link.
                    hollow_log!("[HOLLOW-SECURITY] BLOCKED CallSdpAnswer from {peer_str} call={call_id}: {why}");
                    emit!("sdp_over_cap", serde_json::json!({"call_id": call_id, "of": "sdp_answer"}).to_string());
                    return;
                }
            }
            hollow_log!("[HOLLOW-CALL] CallSdpAnswer from {peer_str} call={call_id}");
            emit!("sdp_answer", serde_json::json!({
                "call_id": call_id,
                "sdp": sdp,
            }).to_string());
        }
        HavenMessage::CallIceCandidate { call_id, candidate, sdp_mid, sdp_mline_index } => {
            hollow_log!("[HOLLOW-CALL] CallIceCandidate from {peer_str} call={call_id}");
            emit!("ice", serde_json::json!({
                "call_id": call_id,
                "candidate": candidate,
                "sdpMid": sdp_mid,
                "sdpMLineIndex": sdp_mline_index,
            }).to_string());
        }
        HavenMessage::CallVideoState { call_id, enabled } => {
            hollow_log!("[HOLLOW-CALL] CallVideoState from {peer_str} call={call_id} enabled={enabled}");
            emit!("video_state", serde_json::json!({
                "call_id": call_id,
                "enabled": enabled,
            }).to_string());
        }
        HavenMessage::CallAudioState { call_id, muted, deafened } => {
            hollow_log!("[HOLLOW-CALL] CallAudioState from {peer_str} call={call_id} muted={muted} deafened={deafened}");
            emit!("audio_state", serde_json::json!({
                "call_id": call_id,
                "muted": muted,
                "deafened": deafened,
            }).to_string());
        }
        HavenMessage::CallScreenState { call_id, enabled, quality } => {
            hollow_log!("[HOLLOW-CALL] CallScreenState from {peer_str} call={call_id} enabled={enabled} quality={quality:?}");
            let mut json = serde_json::json!({
                "call_id": call_id,
                "enabled": enabled,
            });
            if let Some(q) = &quality {
                json["quality"] = serde_json::Value::String(q.clone());
            }
            emit!("screen_state", json.to_string());
        }
        HavenMessage::CallScreenOffer { call_id, sdp } => {
            if let Some(why) = super::sdp_gate::refusal(&sdp) {
                hollow_log!("[HOLLOW-SECURITY] BLOCKED CallScreenOffer from {peer_str}: {why}");
                return;
            }
            hollow_log!("[HOLLOW-CALL] CallScreenOffer from {peer_str} call={call_id}");
            emit!("screen_offer", serde_json::json!({
                "call_id": call_id,
                "sdp": sdp,
            }).to_string());
        }
        HavenMessage::CallScreenAnswer { call_id, sdp } => {
            if let Some(why) = super::sdp_gate::refusal(&sdp) {
                hollow_log!("[HOLLOW-SECURITY] BLOCKED CallScreenAnswer from {peer_str}: {why}");
                return;
            }
            hollow_log!("[HOLLOW-CALL] CallScreenAnswer from {peer_str} call={call_id}");
            emit!("screen_answer", serde_json::json!({
                "call_id": call_id,
                "sdp": sdp,
            }).to_string());
        }
        HavenMessage::CallScreenIce { call_id, candidate, sdp_mid, sdp_mline_index, role } => {
            hollow_log!("[HOLLOW-CALL] CallScreenIce from {peer_str} call={call_id} role={role}");
            emit!("screen_ice", serde_json::json!({
                "call_id": call_id,
                "candidate": candidate,
                "sdpMid": sdp_mid,
                "sdpMLineIndex": sdp_mline_index,
                "role": role,
            }).to_string());
        }
        HavenMessage::CallScreenWatch { call_id, want, viewer_width, viewer_height } => {
            hollow_log!("[HOLLOW-CALL] CallScreenWatch from {peer_str} call={call_id} want={want} viewer={viewer_width}x{viewer_height}");
            emit!("screen_watch", serde_json::json!({
                "call_id": call_id,
                "want": want,
                "viewer_width": viewer_width,
                "viewer_height": viewer_height,
            }).to_string());
        }
        HavenMessage::CallRecordingState { call_id, recording } => {
            hollow_log!("[HOLLOW-CALL] CallRecordingState from {peer_str} call={call_id} recording={recording}");
            emit!(
                if recording { "recording_start" } else { "recording_stop" },
                serde_json::json!({
                    "call_id": call_id,
                    "recording": recording,
                }).to_string()
            );
        }
        other => {
            // Externally visible variant name only — never the contents.
            let kind = serde_json::to_value(&other)
                .ok()
                .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(|s| s.to_string()))
                .unwrap_or_else(|| "?".into());
            hollow_log!("[HOLLOW-SECURITY] REJECTED non-call message {kind} smuggled inside a call signal envelope from {peer_str}");
        }
    }
}

/// The caller's half of ringing every device: the first accept takes the call
/// and the others are told; a later accept, or anything else from a device that
/// did not take it, is answered or dropped here so one call never gets two peer
/// connections. A decline or busy from any rung device ends the ring for all.
fn call_signal_admitted(
    signal: &HavenMessage,
    peer_str: &str,
    local_master: &str,
    book: &mut super::call_book::CallBook,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    use super::call_book::{AcceptVerdict, EndVerdict};
    let Some(call_id) = call_id_of(signal).map(str::to_string) else { return true };
    let tell = |device: &str, msg: HavenMessage| carry_call_signal(ws_cmd_tx, ws_room_peers, local_master, device, msg);
    match signal {
        HavenMessage::CallAccept { .. } => match book.accept(&call_id, peer_str) {
            AcceptVerdict::Won { others } => {
                for device in &others {
                    tell(device, HavenMessage::CallAnsweredElsewhere { call_id: call_id.clone() });
                }
                true
            }
            AcceptVerdict::Late => {
                hollow_log!("[HOLLOW-CALL] Refused a late accept from {peer_str} call={call_id}: another device answered");
                tell(peer_str, HavenMessage::CallAnsweredElsewhere { call_id });
                false
            }
            AcceptVerdict::Again | AcceptVerdict::Unknown => true,
        },
        HavenMessage::CallReject { .. } | HavenMessage::CallBusy { .. } | HavenMessage::CallEnd { .. } => {
            match book.ended_by(&call_id, peer_str) {
                EndVerdict::Ends { others } => {
                    for device in &others {
                        tell(device, HavenMessage::CallEnd { call_id: call_id.clone() });
                    }
                    true
                }
                EndVerdict::Ignored => {
                    hollow_log!("[HOLLOW-CALL] Ignored {} from {peer_str} call={call_id}: not the device in the call", signal.wire_kind());
                    false
                }
                EndVerdict::Unknown => forget_if_ours(book, &call_id, peer_str),
            }
        }
        HavenMessage::CallAnsweredElsewhere { .. } => forget_if_ours(book, &call_id, peer_str),
        HavenMessage::CallInvite { .. } => true,
        // A caller's media signals wait for our accept; its mute badge may come
        // while we still ring. The call screen refuses them too (HOL-SEC-312).
        _ if book.not_accepted(&call_id) && !matches!(signal, HavenMessage::CallAudioState { .. }) => {
            hollow_log!("[HOLLOW-SECURITY] Dropped {} from {peer_str} call={call_id}: we are not in that call", signal.wire_kind());
            false
        }
        _ => {
            let ok = book.is_call_device(&call_id, peer_str);
            if !ok {
                hollow_log!("[HOLLOW-CALL] Dropped {} from {peer_str} call={call_id}: another device took the call", signal.wire_kind());
            }
            ok
        }
    }
}

/// An end of a call that rang us counts only from the device that rang, and
/// closes that call's routing.
fn forget_if_ours(book: &mut super::call_book::CallBook, call_id: &str, peer_str: &str) -> bool {
    let ours = book.is_call_device(call_id, peer_str);
    if ours {
        book.forget_incoming(call_id);
    }
    ours
}

// ── VoiceChannelJoin ─────────────────────────────────────────────────

pub(crate) async fn handle_voice_channel_join(
    server_id: String,
    channel_id: String,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &NativeKeypair,
    crypto_store: &CryptoStore,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    mls_epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    local_peer_str: &str,
    device_peer_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    hollow_log!("[HOLLOW-VC] Join voice channel {channel_id} in server {server_id}");

    // Restricted channel guard: a member whose role does not satisfy the visibility
    // tier must not JOIN at all (the UI hides it, a modified client could try).
    // Reject before announcing the join or touching SFrame; `can_see_channel`
    // collapses device to master.
    let restricted = server_states
        .get(&server_id)
        .is_some_and(|s| s.channel_uses_subgroup(&channel_id));
    if restricted {
        let allowed = server_states
            .get(&server_id)
            .is_some_and(|s| s.can_see_channel(local_peer_str, &channel_id));
        if !allowed {
            hollow_log!("[HOLLOW-VC] Rejecting join to restricted channel {channel_id} — not permitted");
            return;
        }
    }

    // MLS broadcast + always the Olm twin: voice joins must arrive even at stale MLS epochs.
    let envelope = MessageEnvelope::VoiceChannelJoin {
        sid: server_id.clone(),
        cid: channel_id.clone(),
    };
    let plain = HavenMessage::VoiceChannelJoin {
        server_id: server_id.clone(), channel_id: channel_id.clone(),
    };
    broadcast_vc_presence(
        mls, ws_cmd_tx, ws_room_peers, server_states, crypto_store,
        &server_id, &channel_id, local_peer_str, &envelope, &plain,
    );
    // Track participant. SELF is keyed by our ROUTABLE DEVICE id, exactly like
    // every remote entry: a master-form self-entry is the self-ghost bug, where
    // Dart's device-keyed self-skip missed it and dialed our own master.
    let vc_key = format!("{}:{}", server_id, channel_id);
    voice_channel_participants.entry(vc_key.clone()).or_default()
        .insert(device_peer_id.to_string());
    // Emit current MLS epoch key BEFORE the join event — Dart caches it,
    // then applies it after creating the VoiceChannelService.
    emit_vc_sframe_key(
        mls, crypto_store, ws_cmd_tx, ws_room_peers, server_states,
        &server_id, &channel_id, restricted, local_peer_str,
        mls_epoch_hint_cooldown, event_tx,
    ).await;
    let _ = event_tx.send(NetworkEvent::VoiceChannelJoined {
        server_id: server_id.clone(), channel_id: channel_id.clone(),
        peer_id: device_peer_id.to_string(), is_self: true,
    }).await;
    check_voice_mode_transition(
        &vc_key, &server_id, &channel_id,
        voice_channel_participants, voice_channel_gossip_mode,
        gossip_overlays, device_peer_id, event_tx,
    ).await;
}

/// Carry a `HavenMessage` inside Olm to every online device of every server member
/// who can see `channel_id`, except ourselves (D4: who sits in a restricted voice
/// channel is for its viewers only).
fn carry_to_viewers(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    state: &ServerState,
    channel_id: &str,
    local_peer_str: &str,
    msg: &HavenMessage,
    no_session: super::olm_lane::NoSession,
) {
    if let Some(json) = super::olm_lane::carried_json(msg) {
        let viewers = state.members.keys().filter(|m| state.can_see_channel(m, channel_id));
        super::olm_lane::carry_to_identities(ws_cmd_tx, ws_room_peers, viewers, local_peer_str, &json, no_session);
    }
}

/// The MLS copy of a voice signal: a restricted channel's rides its own subgroup, which
/// only its viewers hold, never the server-wide group. Nothing when we hold no such group.
fn send_vc_mls(
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_states: &HashMap<String, ServerState>,
    crypto_store: &CryptoStore,
    server_id: &str,
    channel_id: &str,
    envelope: &MessageEnvelope,
) {
    let Some(mgr) = mls.as_mut() else { return };
    let restricted = server_states
        .get(server_id)
        .is_some_and(|s| s.channel_uses_subgroup(channel_id))
        .then_some(channel_id);
    let group = match restricted {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    if mgr.has_group(&group) {
        let _ = super::crypto_handler::send_mls_broadcast_in(mgr, ws_cmd_tx, server_id, restricted, envelope, crypto_store, server_states.get(server_id));
    }
}

/// Announce voice-channel presence (join/leave): MLS broadcast when the server
/// group is held, PLUS always the Olm member fan-out, because voice presence must
/// arrive even at stale MLS epochs.
///
/// The REFERENCE SHAPE for every VC signal: MLS plus an UNCONDITIONAL Olm twin,
/// never `if !mls_sent`. Our own encrypt succeeding measures the wrong end of the
/// wire, since a reachable member may hold no leaf or sit at a skewed epoch.
#[allow(clippy::too_many_arguments)]
fn broadcast_vc_presence(
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    crypto_store: &CryptoStore,
    server_id: &str,
    channel_id: &str,
    local_peer_str: &str,
    envelope: &MessageEnvelope,
    plain: &HavenMessage,
) {
    send_vc_mls(mls, ws_cmd_tx, server_states, crypto_store, server_id, channel_id, envelope);
    if let Some(state) = server_states.get(server_id) {
        carry_to_viewers(ws_cmd_tx, ws_room_peers, state, channel_id, local_peer_str, plain, super::olm_lane::NoSession::Queue);
    }
}

/// Emit the current SFrame key for a voice channel we just joined.
///
/// For a RESTRICTED voice channel the key comes from the channel's own MLS
/// SUBGROUP, not the server-wide group, so a non-qualifying member cannot derive
/// it, and the event carries `channel_id` so Dart routes it to that cryptor.
///
/// CAUTION: the subgroup may not exist on our side yet. Falling back to the
/// server-group key would defeat the isolation, so we pull ourselves into the
/// subgroup instead and the resulting Welcome delivers the key.
#[allow(clippy::too_many_arguments)]
async fn emit_vc_sframe_key(
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    channel_id: &str,
    restricted: bool,
    local_peer_str: &str,
    mls_epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    let group_key = if restricted {
        crate::crypto::subgroup_id(server_id, channel_id)
    } else {
        server_id.to_string()
    };
    let emit_cid = if restricted { Some(channel_id.to_string()) } else { None };
    match mls.as_mut() {
        Some(mls_mgr) => {
            let has_group = mls_mgr.has_group(&group_key);
            hollow_log!("[HOLLOW-VC-SFRAME] MLS exists, has_group({group_key})={has_group}");
            if has_group {
                export_and_emit_sframe(mls_mgr, &group_key, server_id, emit_cid, event_tx).await;
                // Join-order SFrame race: a held group can be silently STALE (we
                // missed the unbuffered commit broadcasts), and the export above
                // would emit a key nobody else uses. Ask the authority; a stale
                // epoch comes back as an MlsCommitCatchup replay within ~1 RTT.
                if let Some(state) = server_states.get(server_id) {
                    super::crypto_handler::send_epoch_probe(
                        mls_mgr, ws_cmd_tx, ws_room_peers, state,
                        server_id, if restricted { Some(channel_id) } else { None },
                        local_peer_str, mls_epoch_hint_cooldown,
                    );
                }
            } else if restricted {
                // We qualify (join guard passed) but don't hold the subgroup yet.
                // Pull our KeyPackage to the subgroup coordinator; the Welcome it
                // sends back fires MlsEpochChanged with our channel_id.
                if let Some(state) = server_states.get(server_id) {
                    hollow_log!("[HOLLOW-VC-SFRAME] Subgroup {group_key} not held — requesting bootstrap");
                    super::crypto_handler::request_subgroup_bootstrap(
                        mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers,
                        state, server_id, channel_id, local_peer_str,
                    );
                }
            } else if !super::conference::is_conference_sid(server_id) {
                // No SERVER group either: every other participant encrypts with a
                // key we cannot derive, so their audio plays as ciphertext. Pull
                // ourselves in via the owner; the Welcome fires MlsEpochChanged.
                if let Some(state) = server_states.get(server_id) {
                    hollow_log!("[HOLLOW-VC-SFRAME] Server group {group_key} not held — requesting bootstrap");
                    super::crypto_handler::request_server_group_bootstrap(
                        mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers,
                        state, server_id, local_peer_str,
                    );
                }
            }
        }
        None => hollow_log!("[HOLLOW-VC-SFRAME] MLS is None — no SFrame key"),
    }
}

/// Export the SFrame secret from a held MLS group and emit `MlsEpochChanged`.
async fn export_and_emit_sframe(
    mls_mgr: &mut MlsManager,
    group_key: &str,
    server_id: &str,
    emit_cid: Option<String>,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    match mls_mgr.export_secret(group_key, "sframe", b"", 32) {
        Ok(sframe_key) => {
            let epoch = mls_mgr.epoch(group_key).unwrap_or(0);
            hollow_log!("[HOLLOW-VC-SFRAME] Emitting SFrame key for {group_key} epoch {epoch}");
            let _ = event_tx.send(NetworkEvent::MlsEpochChanged {
                server_id: server_id.to_string(), epoch, sframe_key,
                channel_id: emit_cid,
            }).await;
        }
        Err(e) => hollow_log!("[HOLLOW-VC-SFRAME] export_secret FAILED: {e}"),
    }
}

// ── VoiceSframeHeal (issue #27) ──────────────────────────────────────

/// SFrame heal request from Dart: the voice cryptors report sustained decrypt
/// failures against `peer_id`, so our key material and theirs disagree.
///
/// Non-escalated: re-export and re-emit the current epoch key (covering a lost
/// `MlsEpochChanged` on the Dart side), or request a bootstrap when we hold no
/// group at all.
///
/// Escalated (Dart applies a 60s cooldown) converges a genuinely forked group by a
/// repair: if we are NOT the authority, we hand it a fresh KeyPackage and keep our
/// group until its Welcome replaces it; if we ARE, we ask the failing peer for one.
/// Conferences only ever re-emit, because the conf group IS our admission.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_voice_sframe_heal(
    server_id: String,
    channel_id: String,
    peer_id: String,
    escalate: bool,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    mls_epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    crypto_store: &CryptoStore,
    local_peer_str: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    let Some(mls_mgr) = mls.as_mut() else {
        hollow_log!("[HOLLOW-VC-SFRAME] HEAL: MLS is None — nothing to heal");
        return;
    };
    let is_conf = super::conference::is_conference_sid(&server_id);
    let restricted = !is_conf && server_states
        .get(&server_id)
        .is_some_and(|s| s.channel_uses_subgroup(&channel_id));
    let group_key = if restricted {
        crate::crypto::subgroup_id(&server_id, &channel_id)
    } else {
        server_id.clone()
    };
    let emit_cid = if restricted { Some(channel_id.clone()) } else { None };
    hollow_log!("[HOLLOW-VC-SFRAME] HEAL request for {group_key} (escalate={escalate})");

    // Always start with the cheap fix: re-emit whatever key we currently hold
    // (idempotent on the Dart side), or pull ourselves into the group. A held but
    // INACTIVE group cannot export, so treat it as group-less.
    let mut group_usable = mls_mgr.has_group(&group_key);
    if group_usable && !mls_mgr.is_active(&group_key) {
        hollow_log!("[HOLLOW-VC-SFRAME] HEAL: group {group_key} held but INACTIVE (evicted) — dropping");
        mls_mgr.remove_group(&group_key);
        super::crypto_handler::persist_mls_state(mls_mgr, crypto_store);
        group_usable = false;
    }
    if group_usable {
        export_and_emit_sframe(mls_mgr, &group_key, &server_id, emit_cid.clone(), event_tx).await;
        // Join-order SFrame race: sustained failures with a held group are often a
        // silently-stale epoch, so the re-emit above is a no-op. Probe the
        // authority; a stale epoch replies with an MlsCommitCatchup within ~1 RTT.
        if let Some(state) = server_states.get(&server_id) {
            super::crypto_handler::send_epoch_probe(
                mls_mgr, ws_cmd_tx, ws_room_peers, state,
                &server_id, if restricted { Some(&channel_id) } else { None },
                local_peer_str, mls_epoch_hint_cooldown,
            );
        }
    } else if let Some(state) = server_states.get(&server_id) {
        if !mls_bootstrap_requested.get(&group_key)
            .is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT)
        {
            let asked = if restricted {
                super::crypto_handler::request_subgroup_bootstrap(
                    mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers,
                    state, &server_id, &channel_id, local_peer_str,
                )
            } else {
                super::crypto_handler::request_server_group_bootstrap(
                    mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers, state, &server_id, local_peer_str,
                )
            };
            // Stamped only when an ask went out, so a moment with nobody to ask
            // does not hold the next one back for the whole timeout.
            if asked {
                mls_bootstrap_requested.insert(group_key.clone(), std::time::Instant::now());
            }
        }
        return; // no group — nothing further to escalate with
    }

    if !escalate { return; }
    if is_conf {
        hollow_log!("[HOLLOW-VC-SFRAME] HEAL: conference {server_id} — re-emit only");
        return;
    }
    let Some(state) = server_states.get(&server_id) else { return };

    // Who is the authority for this group?
    let authority: Option<String> = if restricted {
        super::crypto_handler::elect_subgroup_coordinator(
            state, &channel_id, local_peer_str, ws_room_peers, &super::standing::rule(mls_mgr, state, &group_key))
    } else {
        state.members.keys().find(|m| {
            state.roles.get(*m)
                .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
                .unwrap_or(false)
        }).cloned()
    };
    let we_are_authority = authority.as_deref()
        .is_some_and(|a| super::resolver::same_identity(a, local_peer_str));

    if we_are_authority {
        // Repair the failing peer: each fresh KeyPackage it answers with replaces
        // that device's leaf in one commit, and the Welcome brings it to our epoch.
        let peer_master = super::resolver::resolve(&peer_id);
        let data = serde_json::to_vec(&super::crypto_handler::key_package_request(mls_mgr, state, &server_id, emit_cid.as_deref()))
            .unwrap_or_default();
        send_raw_to_identity(ws_cmd_tx, ws_room_peers, &peer_master, data);
        hollow_log!("[HOLLOW-VC-SFRAME] HEAL (authority): requested a KeyPackage from {peer_master} to repair its leaf in {group_key}");
    } else if let Some(authority) = authority {
        // Defer to the authority's view of the group: ask it for a repair and keep
        // our group until the repair's Welcome replaces it. Cooldown-guarded.
        if mls_bootstrap_requested.get(&group_key)
            .is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT)
        {
            hollow_log!("[HOLLOW-VC-SFRAME] HEAL: repair for {group_key} already in flight");
            return;
        }
        match super::crypto_handler::mint_group_key_package(mls_mgr, crypto_store, &group_key, false) {
            Ok(kp_bytes) => {
                let msg = HavenMessage::MlsKeyPackage {
                    server_id: server_id.clone(),
                    key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
                    channel_id: emit_cid,
                };
                let sent = super::crypto_handler::carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, &authority, &msg);
                if sent > 0 {
                    mls_bootstrap_requested.insert(group_key.clone(), std::time::Instant::now());
                    hollow_log!("[HOLLOW-VC-SFRAME] HEAL: asked {authority} to repair our leaf in {group_key}");
                }
            }
            Err(e) => hollow_log!("[HOLLOW-VC-SFRAME] HEAL: KeyPackage gen failed: {e}"),
        }
    } else {
        hollow_log!("[HOLLOW-VC-SFRAME] HEAL: no reachable authority for {group_key}");
    }
}

// ── VoiceChannelLeave ────────────────────────────────────────────────

pub(crate) async fn handle_voice_channel_leave(
    server_id: String,
    channel_id: String,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &NativeKeypair,
    crypto_store: &CryptoStore,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    local_peer_str: &str,
    device_peer_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    hollow_log!("[HOLLOW-VC] Leave voice channel {channel_id} in server {server_id}");
    // MLS broadcast + always the Olm twin: voice leaves must arrive even at stale MLS epochs.
    let envelope = MessageEnvelope::VoiceChannelLeave {
        sid: server_id.clone(),
        cid: channel_id.clone(),
    };
    let plain = HavenMessage::VoiceChannelLeave {
        server_id: server_id.clone(), channel_id: channel_id.clone(),
    };
    broadcast_vc_presence(
        mls, ws_cmd_tx, ws_room_peers, server_states, crypto_store,
        &server_id, &channel_id, local_peer_str, &envelope, &plain,
    );
    // Untrack participant (self entry is DEVICE-keyed; the master remove is a
    // belt against any legacy master-form entry surviving in RAM).
    let vc_key = format!("{}:{}", server_id, channel_id);
    if let Some(participants) = voice_channel_participants.get_mut(&vc_key) {
        participants.remove(device_peer_id);
        participants.remove(local_peer_str);
        if participants.is_empty() {
            voice_channel_participants.remove(&vc_key);
            voice_channel_gossip_mode.remove(&vc_key);
        }
    }
    let _ = event_tx.send(NetworkEvent::VoiceChannelLeft {
        server_id: server_id.clone(), channel_id: channel_id.clone(),
        peer_id: device_peer_id.to_string(), is_self: true,
    }).await;
    check_voice_mode_transition(
        &vc_key, &server_id, &channel_id,
        voice_channel_participants, voice_channel_gossip_mode,
        gossip_overlays, device_peer_id, event_tx,
    ).await;
}

// ── Auto-leave on lost visibility ────────────────────────────────────

/// After a role, visibility, kick, ban or delete op applies, leave any voice
/// channel we are IN but can no longer SEE. Mirrors the text-channel UI eviction
/// for the active call: a participant who loses access must drop it, and the
/// SFrame key rotates for the rest via the subgroup removal that already ran.
/// Runs on the affected node itself, so it works regardless of which screen is
/// focused. Boxed: it is awaited from the swarm's largest futures.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn auto_leave_invisible_voice_channels(
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &NativeKeypair,
    crypto_store: &CryptoStore,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    local_peer_str: &str,
    device_peer_id: &str,
    server_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    Box::pin(auto_leave_invisible_voice_channels_inner(
        mls, ws_cmd_tx, ws_room_peers, server_states, bundle_keypair, crypto_store,
        voice_channel_participants, voice_channel_gossip_mode, gossip_overlays,
        local_peer_str, device_peer_id, server_id, event_tx,
    ))
    .await;
}

#[allow(clippy::too_many_arguments)]
async fn auto_leave_invisible_voice_channels_inner(
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &NativeKeypair,
    crypto_store: &CryptoStore,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    local_peer_str: &str,
    device_peer_id: &str,
    server_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    // Which voice channels of THIS server are we currently a participant in?
    // Our self-entry is DEVICE-keyed (master accepted as a legacy belt).
    let prefix = format!("{server_id}:");
    let leaving: Vec<String> = voice_channel_participants
        .iter()
        .filter(|(vc_key, members)| {
            vc_key.starts_with(&prefix)
                && (members.contains(device_peer_id) || members.contains(local_peer_str))
        })
        .filter_map(|(vc_key, _)| vc_key.strip_prefix(&prefix).map(|c| c.to_string()))
        .filter(|cid| {
            // Leave if we were removed from the server entirely (kick, ban, or the
            // owner's delete, which drains every member), its state is already torn
            // down, or a restricted channel's visibility now excludes us. Both
            // checks collapse device to master.
            // During a recovery (8.8 class 3) the hold keeps us and the pre-trigger
            // state judges a channel the stepped-back state lacks.
            server_states.get(server_id).is_none_or(|s| {
                let judged = s.liveness_state(local_peer_str);
                !s.keeps_peer(local_peer_str)
                    || (judged.channel_uses_subgroup(cid) && !judged.can_see_channel(local_peer_str, cid))
            })
        })
        .collect();

    for cid in leaving {
        hollow_log!("[HOLLOW-VC] Auto-leaving voice channel {cid} in {server_id}: we can no longer be in it");
        handle_voice_channel_leave(
            server_id.to_string(), cid,
            mls, ws_cmd_tx, ws_room_peers,
            server_states, bundle_keypair, crypto_store,
            voice_channel_participants, voice_channel_gossip_mode,
            gossip_overlays, local_peer_str, device_peer_id, event_tx,
        ).await;
    }
}

// ── Seats that lost their authority ──────────────────────────────────

const SEAT_SWEEP_EVERY: std::time::Duration = std::time::Duration::from_millis(500);

/// Paces [`unseat_unqualified`] at the loop head, so a seat outlives whatever takes it
/// away (anyone's op, ours included, a grant running out, a roster) by one beat.
#[derive(Default)]
pub(crate) struct SeatSweep(Option<std::time::Instant>);

impl SeatSweep {
    pub(crate) fn due(&mut self) -> bool {
        if self.0.is_some_and(|t| t.elapsed() < SEAT_SWEEP_EVERY) {
            return false;
        }
        self.0 = Some(std::time::Instant::now());
        true
    }
}

/// The (server, channel, device, reason) of each seat in our servers' voice calls that
/// [`voice_join_refusal`] would refuse now. Our own seat leaves through
/// [`auto_leave_invisible_voice_channels`]; a meeting's seats are judged by its group.
pub(crate) fn unqualified_seats(
    server_states: &HashMap<String, ServerState>,
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
) -> Vec<(String, String, String, &'static str)> {
    let mut gone = Vec::new();
    for (vc_key, devices) in voice_channel_participants {
        if super::conference::is_conference_sid(vc_key) {
            continue;
        }
        let Some((sid, cid)) = vc_key.split_once(':') else { continue };
        let Some(state) = server_states.get(sid) else { continue };
        for device in devices.iter().filter(|d| *d != local_peer_str && *d != device_peer_id) {
            if let Some(reason) = seat_refusal(Some(state), device, cid, crate::crdt::hold::Hold::Keep) {
                gone.push((sid.to_string(), cid.to_string(), device.clone(), reason));
            }
        }
    }
    gone
}

/// Each seat [`unqualified_seats`] names leaves the call on our side as if its device
/// had left, so Dart closes its peer, cryptors and share audio: a removed member's
/// client may ignore its removal, and its old SFrame keys stay in every key ring.
pub(crate) async fn unseat_unqualified(
    server_states: &HashMap<String, ServerState>,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    device_peer_id: &str,
) {
    let gone = unqualified_seats(server_states, voice_channel_participants, local_peer_str, device_peer_id);
    for (sid, cid, device, reason) in gone {
        hollow_log!("[HOLLOW-SECURITY] {device} loses its seat in voice channel {cid} of {sid}: {reason}");
        Box::pin(handle_envelope_voice_channel_leave(
            voice_channel_participants, voice_channel_gossip_mode, gossip_overlays, event_tx,
            local_peer_str, device_peer_id, device, sid, cid,
        ))
        .await;
    }
}

// ── VoiceChannelSendSignal ───────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_voice_channel_send_signal(
    server_id: String,
    channel_id: String,
    peer_id: String,
    signal_type: String,
    payload: String,
    mls: &mut Option<MlsManager>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &NativeKeypair,
    local_peer_str: &str,
    device_peer_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    db_path: &str,
    db_passphrase: &str,
) {
    // BELT: a targeted VC signal aimed at OURSELVES, in either id form, is always
    // an upstream bug, so drop it loudly instead of flooding MessageSendFailed per
    // trickled ICE candidate. Sibling devices have DISTINCT ids and are unaffected.
    if peer_id == local_peer_str || peer_id == device_peer_id {
        hollow_log!("[HOLLOW-VC] DROPPED self-targeted {signal_type} for vc {channel_id} (target={peer_id}) — upstream bug, not sending");
        return;
    }
    hollow_log!("[HOLLOW-VC] Send signal {signal_type} to {peer_id} in vc {channel_id}");
    // HOL-SEC-237: each leg in the room picks its own policy, a non-friend's is
    // relay-only. Broadcast state signals name no peer and carry no address.
    let payload = if peer_id.is_empty() {
        payload
    } else {
        let Some(p) = super::ice_privacy::outgoing(payload, &peer_id, local_peer_str, db_path, db_passphrase).await else {
            return;
        };
        p
    };
    let Some(envelope) = build_vc_signal_envelope(&signal_type, &server_id, &channel_id, &payload) else {
        return;
    };
    // Broadcast state signals (audio/screen/camera state) → MLS broadcast + plaintext fallback.
    // Targeted SDP/ICE signals → MLS targeted + Olm fallback (IPs are sensitive).
    let is_broadcast = matches!(
        signal_type.as_str(),
        "audio_state" | "screen_state" | "camera_state" | "recording_start" | "recording_stop"
    );
    if is_broadcast {
        broadcast_vc_state_signal(
            &signal_type, &payload, &envelope,
            mls, crypto_store, ws_cmd_tx, ws_room_peers, server_states,
            &server_id, &channel_id, local_peer_str,
        );
    } else {
        // Targeted SDP/ICE: Olm encrypted + SendDirect. A seat met moments ago may not
        // be keyed yet: its signals wait for the session in order and start the exchange,
        // so a call's first offer is not lost.
        let env_json = serde_json::to_string(&envelope).unwrap_or_default();
        if olm.has_session(&peer_id) {
            super::crypto_handler::send_encrypted_message_in_room(
                olm, crypto_store, &peer_id, &server_id, &env_json, event_tx, ws_cmd_tx,
            ).await;
        } else {
            super::olm_lane::carry_json(ws_cmd_tx, &peer_id, Some(&server_id), env_json, super::olm_lane::NoSession::Queue);
        }
    }
}

/// A watch's refused forwarder, kept only when it is shaped like a peer id: it is
/// peer input on the way in and Dart compares it to its branch ids.
fn refused_forwarder(id: String) -> String {
    if crate::crdt::peer_id_shape(&id) { id } else { String::new() }
}

/// Build the outbound voice-channel signal envelope. Signal types are WHITELISTED:
/// an unknown type logs and yields `None`, and a known type with an unparseable
/// payload silently yields `None`.
fn build_vc_signal_envelope(
    signal_type: &str,
    server_id: &str,
    channel_id: &str,
    payload: &str,
) -> Option<MessageEnvelope> {
    let sid = server_id.to_string();
    let cid = channel_id.to_string();
    let parsed = serde_json::from_str::<serde_json::Value>(payload).ok();
    match signal_type {
        "sdp_offer" => parsed.map(|v| MessageEnvelope::VoiceChannelSdpOffer {
            sid, cid, sdp: jstr(&v, "sdp"), target: None,
        }),
        "sdp_answer" => parsed.map(|v| MessageEnvelope::VoiceChannelSdpAnswer {
            sid, cid, sdp: jstr(&v, "sdp"), target: None,
        }),
        "ice" => parsed.map(|v| MessageEnvelope::VoiceChannelIce {
            sid, cid,
            candidate: jstr(&v, "candidate"),
            sdp_mid: jstr(&v, "sdpMid"),
            sdp_mline_index: v["sdpMLineIndex"].as_u64().unwrap_or(0) as u32,
            target: None,
        }),
        "audio_state" => parsed.map(|v| MessageEnvelope::VoiceChannelAudioState {
            sid, cid,
            muted: v["muted"].as_bool().unwrap_or(false),
            deafened: v["deafened"].as_bool().unwrap_or(false),
            target: None,
        }),
        "screen_offer" => parsed.map(|v| MessageEnvelope::VoiceChannelScreenOffer {
            origin: parse_stream_origin(&v),
            sid, cid, sdp: jstr(&v, "sdp"), target: None,
        }),
        "screen_answer" => parsed.map(|v| MessageEnvelope::VoiceChannelScreenAnswer {
            origin: parse_stream_origin(&v),
            sid, cid, sdp: jstr(&v, "sdp"), target: None,
        }),
        "screen_ice" => parsed.map(|v| MessageEnvelope::VoiceChannelScreenIce {
            origin: parse_stream_origin(&v),
            sid, cid,
            candidate: jstr(&v, "candidate"),
            sdp_mid: jstr(&v, "sdpMid"),
            sdp_mline_index: v["sdpMLineIndex"].as_u64().unwrap_or(0) as u32,
            role: jstr(&v, "role"),
            target: None,
        }),
        "screen_state" => parsed.map(|v| MessageEnvelope::VoiceChannelScreenState {
            sid, cid,
            enabled: v["enabled"].as_bool().unwrap_or(false),
            target: None,
            quality: v["quality"].as_str().map(|s| s.to_string()),
        }),
        "screen_watch" => parsed.map(|v| MessageEnvelope::VoiceChannelScreenWatch {
            sid, cid,
            want: v["want"].as_bool().unwrap_or(false),
            viewer_width: v["viewer_width"].as_u64().unwrap_or(0) as u32,
            viewer_height: v["viewer_height"].as_u64().unwrap_or(0) as u32,
            route: jstr(&v, "route"),
            fwd_capable: v["fwd_capable"].as_bool().unwrap_or(false),
            relay_private: v["relay_private"].as_bool().unwrap_or(false),
            fwd_simulcast: v["fwd_simulcast"].as_bool().unwrap_or(false),
            fwd_feed: v["fwd_feed"].as_bool().unwrap_or(false),
            refused: refused_forwarder(jstr(&v, "refused")),
            target: None,
        }),
        "screen_assign" => parsed.and_then(|v| {
            // Assignment is meaningless without an origin — refuse to build.
            let origin = parse_stream_origin(&v)?;
            Some(MessageEnvelope::VoiceChannelScreenAssign {
                sid, cid,
                origin,
                forwarder: jstr(&v, "forwarder"),
                feed_target: jstr(&v, "feed_target"),
                target: None,
            })
        }),
        "screen_feed_state" => parsed.and_then(|v| {
            // Like the assign, meaningless without the stream it refers to.
            let origin = parse_stream_origin(&v)?;
            Some(MessageEnvelope::VoiceChannelScreenFeedState {
                sid, cid,
                origin,
                forwarder: jstr(&v, "forwarder"),
                up: v["up"].as_bool().unwrap_or(false),
                target: None,
            })
        }),
        "reneg_offer" => parsed.map(|v| MessageEnvelope::VoiceChannelRenegOffer {
            sid, cid, sdp: jstr(&v, "sdp"),
            ice_restart: v["ice_restart"].as_bool().unwrap_or(false),
            target: None,
        }),
        "reneg_answer" => parsed.map(|v| MessageEnvelope::VoiceChannelRenegAnswer {
            sid, cid, sdp: jstr(&v, "sdp"), target: None,
        }),
        // Payload-free: the sid/cid ride the envelope and the sender IS the
        // leg being complained about, so there is nothing else to carry.
        "leg_restart" => Some(MessageEnvelope::VoiceChannelLegRestart {
            sid, cid, target: None,
        }),
        "fwd_want" => parsed.map(|v| MessageEnvelope::VoiceChannelFwdWant {
            sid, cid,
            origins: fwd_want_origins(&v["origins"]),
            target: None,
        }),
        "camera_state" => parsed.map(|v| MessageEnvelope::VoiceChannelCameraState {
            sid, cid,
            enabled: v["enabled"].as_bool().unwrap_or(false),
            target: None,
        }),
        "recording_start" | "recording_stop" => parsed.map(|v| MessageEnvelope::VoiceChannelRecordingState {
            sid, cid,
            recording: v["recording"].as_bool().unwrap_or(signal_type == "recording_start"),
            target: None,
        }),
        _ => {
            hollow_log!("[HOLLOW-VC] Unknown signal type: {signal_type}");
            None
        }
    }
}

/// Parse the optional `origin` sub-object from a Dart signal payload
/// (media forwarding step 2). Absent or malformed ⇒ `None` (old behavior:
/// the delivering sender is the originator).
fn parse_stream_origin(v: &serde_json::Value) -> Option<Box<StreamOrigin>> {
    let o = v.get("origin")?;
    if !o.is_object() {
        return None;
    }
    Some(Box::new(StreamOrigin {
        peer: jstr(o, "peer"),
        kind: jstr(o, "kind"),
        stream: jstr(o, "stream"),
    }))
}

/// Spoof guard: an inbound origin is acceptable only when it names the
/// authenticated delivering sender (offer, or their own outgoing-role ICE) or
/// ourselves (answer, or incoming-role ICE echoing OUR share). Anything else is an
/// attribution spoof and the whole signal is DROPPED, never logged and continued:
/// the SFrame group key is shared, so a spoofed origin would render the spoofer's
/// pixels attributed to the victim. Forwarder legs ride the `fwd_*` namespace.
///
/// Comparisons go through the resolver, because one master is many device ids and
/// the ids here arrive in either form; a cross-identity spoof still collapses.
fn inbound_origin_ok(
    origin: &Option<Box<StreamOrigin>>,
    sender_peer_id: &str,
    local_peer_str: &str,
) -> bool {
    match origin {
        None => true,
        Some(o) => {
            super::resolver::same_identity(&o.peer, sender_peer_id)
                || super::resolver::same_identity(&o.peer, local_peer_str)
        }
    }
}

/// The `origin` sub-object appended to an outgoing `VoiceChannelSignal`
/// payload handed to Dart.
fn origin_json_value(o: &StreamOrigin) -> serde_json::Value {
    serde_json::json!({"peer": o.peer, "kind": o.kind, "stream": o.stream})
}

/// Broadcast a VC state signal (audio, screen, camera): MLS broadcast when the
/// server group is held, PLUS always the Olm member fan-out, the same shape as
/// `broadcast_vc_presence`.
///
/// Running the Olm leg only `if !mls_sent` measures the wrong end of the
/// wire: a member with no leaf or at a skewed epoch is perfectly reachable and
/// simply cannot read the frame, so its tile kept showing somebody unmuted who
/// had muted minutes before. These signals are small, idempotent, last-writer-wins.
#[allow(clippy::too_many_arguments)]
fn broadcast_vc_state_signal(
    signal_type: &str,
    payload: &str,
    envelope: &MessageEnvelope,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    channel_id: &str,
    local_peer_str: &str,
) {
    send_vc_mls(mls, ws_cmd_tx, server_states, crypto_store, server_id, channel_id, envelope);
    // UNCONDITIONAL Olm twin, exactly like `broadcast_vc_presence`. A state that
    // cannot go now is stale by the time a session exists.
    if let Some(msg) = build_vc_state_twin(signal_type, server_id, channel_id, payload)
        && let Some(state) = server_states.get(server_id)
    {
        carry_to_viewers(ws_cmd_tx, ws_room_peers, state, channel_id, local_peer_str, &msg, super::olm_lane::NoSession::Drop);
    }
}

/// The Olm twin of a broadcast VC state signal, sent alongside the MLS copy on
/// every broadcast, not only when our own encrypt fails: a receiver with no leaf is
/// invisible from the sender. Non-state types yield `None`.
fn build_vc_state_twin(
    signal_type: &str,
    server_id: &str,
    channel_id: &str,
    payload: &str,
) -> Option<HavenMessage> {
    let parsed = serde_json::from_str::<serde_json::Value>(payload).ok();
    match signal_type {
        "audio_state" => parsed.map(|v| HavenMessage::VoiceChannelAudioState {
            server_id: server_id.to_string(), channel_id: channel_id.to_string(),
            muted: v["muted"].as_bool().unwrap_or(false),
            deafened: v["deafened"].as_bool().unwrap_or(false),
        }),
        "screen_state" => parsed.map(|v| HavenMessage::VoiceChannelScreenState {
            server_id: server_id.to_string(), channel_id: channel_id.to_string(),
            enabled: v["enabled"].as_bool().unwrap_or(false),
            quality: v["quality"].as_str().map(|s| s.to_string()),
        }),
        "camera_state" => parsed.map(|v| HavenMessage::VoiceChannelCameraState {
            server_id: server_id.to_string(), channel_id: channel_id.to_string(),
            enabled: v["enabled"].as_bool().unwrap_or(false),
        }),
        "recording_start" | "recording_stop" => parsed.map(|v| HavenMessage::VoiceChannelRecordingState {
            server_id: server_id.to_string(), channel_id: channel_id.to_string(),
            recording: v["recording"].as_bool().unwrap_or(signal_type == "recording_start"),
        }),
        _ => None,
    }
}

// ── WebRtcPingReport ─────────────────────────────────────────────────

pub(crate) fn handle_webrtc_ping_report(
    peer_id: String,
    rtt_ms: u32,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
) {
    // Update peer score with latest RTT measurement.
    for overlay in gossip_overlays.values_mut() {
        if let Some(score) = overlay.peer_scores.get_mut(&peer_id) {
            score.update_latency(rtt_ms);
        }
    }
}

// ── WebRtcRouteReport ────────────────────────────────────────────────

/// Tier 3 (reachability-aware overlay): record the ICE route class Dart measured
/// for a live connection. Direct peers score above TURN-relayed ones in
/// `PeerScore::composite`, so the rotation drifts the mesh off the relay.
pub(crate) fn handle_webrtc_route_report(
    peer_id: String,
    is_direct: bool,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
) {
    for overlay in gossip_overlays.values_mut() {
        if let Some(score) = overlay.peer_scores.get_mut(&peer_id) {
            score.is_direct = Some(is_direct);
        }
    }
}

// ── check_voice_mode_transition ──────────────────────────────────────

/// A debug build's gossip override, for fleets too small to reach gossip.
#[derive(Clone, Copy)]
struct GossipKnob {
    at: usize,
    chain: bool,
}

/// Debug builds only: `<data dir>/debug_voice_gossip_at` holds the participant count
/// gossip starts at, optionally followed by `chain` (each device's neighbours are
/// the ids beside it in sorted order, so the ends hear each other only forwarded).
#[cfg(debug_assertions)]
fn debug_gossip_knob() -> Option<GossipKnob> {
    let text = std::fs::read_to_string(crate::identity::data_dir().ok()?.join("debug_voice_gossip_at")).ok()?;
    let mut words = text.split_whitespace();
    let at = words.next()?.parse::<usize>().ok()?.max(2);
    Some(GossipKnob { at, chain: words.next() == Some("chain") })
}

#[cfg(not(debug_assertions))]
fn debug_gossip_knob() -> Option<GossipKnob> {
    None
}

/// The ids beside ours in the sorted participant list.
fn chain_neighbors(participants: &std::collections::HashSet<String>, us: &str) -> Vec<String> {
    let mut sorted: Vec<&String> = participants.iter().collect();
    sorted.sort();
    let Some(at) = sorted.iter().position(|p| p.as_str() == us) else { return Vec::new() };
    [at.checked_sub(1), Some(at + 1)]
        .into_iter()
        .flatten()
        .filter_map(|i| sorted.get(i).map(|p| p.to_string()))
        .collect()
}

/// Check if a voice channel should transition between mesh and gossip mode.
/// Mesh up to 16 participants, gossip from 17 (see `VOICE_GOSSIP_THRESHOLD_UP`).
pub(crate) async fn check_voice_mode_transition(
    vc_key: &str,
    server_id: &str,
    channel_id: &str,
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    // OUR routable DEVICE id — the participant set is device-keyed (self
    // included), so self-exclusion from gossip neighbors must compare it.
    local_device_str: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    let count = voice_channel_participants
        .get(vc_key)
        .map(|p| p.len())
        .unwrap_or(0);
    let currently_gossip = *voice_channel_gossip_mode.get(vc_key).unwrap_or(&false);
    let knob = debug_gossip_knob();
    let up = knob.map_or(super::gossip::VOICE_GOSSIP_THRESHOLD_UP, |k| k.at);
    let down = super::gossip::VOICE_GOSSIP_THRESHOLD_DOWN.min(up);

    let should_gossip = if currently_gossip {
        // Hysteresis: stay in gossip until below threshold_down.
        count >= down
    } else {
        count >= up
    };

    if should_gossip != currently_gossip {
        voice_channel_gossip_mode.insert(vc_key.to_string(), should_gossip);

        if should_gossip {
            // Switching to gossip mode — compute voice gossip neighbors.
            let participants = voice_channel_participants
                .get(vc_key)
                .cloned()
                .unwrap_or_default();
            let gossip_neighbors = if knob.is_some_and(|k| k.chain) {
                chain_neighbors(&participants, local_device_str)
            } else if let Some(overlay) = gossip_overlays.get(server_id) {
                overlay.get_voice_gossip_neighbors(&participants, local_device_str)
            } else {
                // No gossip overlay — fall back to first 12 participants.
                participants.iter()
                    .filter(|p| p.as_str() != local_device_str)
                    .take(super::gossip::MAX_GOSSIP_NEIGHBORS)
                    .cloned()
                    .collect()
            };

            hollow_log!(
                "[HOLLOW-VC] Mode transition: mesh → gossip ({count} participants, {} gossip neighbors)",
                gossip_neighbors.len()
            );
            let _ = event_tx.send(NetworkEvent::VoiceChannelModeChanged {
                server_id: server_id.to_string(),
                channel_id: channel_id.to_string(),
                mode: "gossip".to_string(),
                gossip_neighbors,
            }).await;
        } else {
            hollow_log!("[HOLLOW-VC] Mode transition: gossip → mesh ({count} participants)");
            let _ = event_tx.send(NetworkEvent::VoiceChannelModeChanged {
                server_id: server_id.to_string(),
                channel_id: channel_id.to_string(),
                mode: "mesh".to_string(),
                gossip_neighbors: vec![],
            }).await;
        }
    }
}

/// Whether an envelope is VC signaling, which every lane charges to [`vc_rate_check`].
pub(crate) fn is_vc_signal(envelope: &MessageEnvelope) -> bool {
    matches!(
        envelope,
        MessageEnvelope::VoiceChannelJoin { .. }
            | MessageEnvelope::VoiceChannelLeave { .. }
            | MessageEnvelope::VoiceChannelSdpOffer { .. }
            | MessageEnvelope::VoiceChannelSdpAnswer { .. }
            | MessageEnvelope::VoiceChannelIce { .. }
            | MessageEnvelope::VoiceChannelAudioState { .. }
            | MessageEnvelope::VoiceChannelScreenOffer { .. }
            | MessageEnvelope::VoiceChannelScreenAnswer { .. }
            | MessageEnvelope::VoiceChannelScreenIce { .. }
            | MessageEnvelope::VoiceChannelScreenState { .. }
            | MessageEnvelope::VoiceChannelScreenWatch { .. }
            | MessageEnvelope::VoiceChannelScreenAssign { .. }
            | MessageEnvelope::VoiceChannelScreenFeedState { .. }
            | MessageEnvelope::VoiceChannelRenegOffer { .. }
            | MessageEnvelope::VoiceChannelRenegAnswer { .. }
            | MessageEnvelope::VoiceChannelLegRestart { .. }
            | MessageEnvelope::VoiceChannelFwdWant { .. }
            | MessageEnvelope::VoiceChannelCameraState { .. }
            | MessageEnvelope::VoiceChannelRecordingState { .. }
    )
}

/// Senders whose VC bucket stops refilling, so a test can count its tokens exactly.
#[cfg(test)]
static PAUSED_VC_REFILLS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// TEST-ONLY: stop or restart the refill of `sender`'s VC bucket on every node.
#[cfg(test)]
pub(crate) fn pause_vc_refill(sender: &str, paused: bool) {
    let mut senders = PAUSED_VC_REFILLS.lock().unwrap_or_else(|e| e.into_inner());
    senders.retain(|s| s != sender);
    if paused {
        senders.push(sender.to_string());
    }
}

/// Whether `sender`'s VC bucket is held at its level; never, outside tests.
fn vc_refill_paused(sender: &str) -> bool {
    #[cfg(test)]
    {
        PAUSED_VC_REFILLS.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|s| s == sender)
    }
    #[cfg(not(test))]
    {
        let _ = sender;
        false
    }
}

/// Rate-limit gate for VC signaling envelopes (token bucket per peer).
/// Returns `true` if the call is allowed, `false` if rate-limited.
pub(crate) fn vc_rate_check(
    vc_signal_rate_tokens: &mut HashMap<String, (u32, std::time::Instant)>,
    sender_peer_id: &str,
) -> bool {
    // Evict stale entries (>10 min idle) to prevent unbounded growth.
    if vc_signal_rate_tokens.len() > 16 {
        let cutoff = std::time::Duration::from_secs(600);
        vc_signal_rate_tokens.retain(|_, (_, last)| last.elapsed() < cutoff);
    }

    let entry = vc_signal_rate_tokens
        .entry(sender_peer_id.to_string())
        .or_insert((VC_SIGNAL_RATE_BURST, std::time::Instant::now()));
    let (tokens, last_refill) = entry;
    let elapsed = last_refill.elapsed().as_secs_f64();
    let refill = if vc_refill_paused(sender_peer_id) { 0 } else { (elapsed * VC_SIGNAL_RATE_REFILL as f64) as u32 };
    if refill > 0 {
        *tokens = (*tokens + refill).min(VC_SIGNAL_RATE_BURST);
        *last_refill = std::time::Instant::now();
    }
    if *tokens == 0 {
        hollow_log!("[HOLLOW-SECURITY] VC signal rate limited for {sender_peer_id} — dropping");
        false
    } else {
        *tokens -= 1;
        true
    }
}

/// Whether `peer_id` may learn that we sit in `cid` of `room`. A server room: a member
/// who can see the channel (J3; no state = nobody). A meeting: a device seated in its
/// group, never a knocker in the waiting room (the group is the membership).
fn may_hear_our_seat(
    server_states: &HashMap<String, ServerState>,
    mls: Option<&MlsManager>,
    room: &str,
    cid: &str,
    peer_id: &str,
) -> bool {
    if super::conference::is_conference_sid(room) {
        return mls.is_some_and(|m| super::conference::seated(&m.group_leaves(room), peer_id));
    }
    server_states
        .get(room)
        .is_some_and(|s| s.is_member(peer_id) && s.can_see_channel(peer_id, cid))
}

/// The voice channels of `room` we sit in. A key is `"{room}:{channel}"`; a meeting's
/// room itself holds a colon (`conf:{id}`), so the room is stripped as a prefix.
fn our_seats_in<'a>(
    voice_channel_participants: &'a HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &'a str,
    device_peer_id: &'a str,
    room: &'a str,
) -> impl Iterator<Item = &'a str> + 'a {
    voice_channel_participants.iter().filter_map(move |(vc_key, vc_peers)| {
        if !vc_peers.contains(device_peer_id) && !vc_peers.contains(local_peer_str) {
            return None;
        }
        vc_key.strip_prefix(room)?.strip_prefix(':')
    })
}

/// Tells `peer_id`, a device that is behind on us (it just came into `room`, or the
/// relay's fresh `members` lists it as new), which voice channels of `room` we sit in.
/// Until it hears this it refuses every VC signal from us. One plaintext join carried
/// in Olm, idempotent at the receiver: a device just back likely holds a stale MLS
/// epoch. Nothing while our session is hidden (frozen view).
#[allow(clippy::too_many_arguments)]
pub(crate) fn reannounce_voice_seats(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    mls: Option<&MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_peer_str: &str,
    device_peer_id: &str,
    room: &str,
    peer_id: &str,
    why: &str,
) {
    if super::ws_client::backgrounded() {
        return;
    }
    for vc_cid in our_seats_in(voice_channel_participants, local_peer_str, device_peer_id, room) {
        if !may_hear_our_seat(server_states, mls, room, vc_cid, peer_id) {
            continue;
        }
        hollow_log!("[HOLLOW-VC] Re-announcing our presence in {vc_cid} to {peer_id} ({why})");
        // The room is KNOWN here, so send into it directly rather than through
        // `ws_room_for_peer` (first-match is the silent one-way-loss trap).
        super::olm_lane::carry(
            ws_cmd_tx, peer_id, Some(room),
            &HavenMessage::VoiceChannelJoin {
                server_id: room.to_string(),
                channel_id: vc_cid.to_string(),
            },
            super::olm_lane::NoSession::Queue,
        );
    }
}

/// Says our voice seats in `room` again to the whole room after OUR session resumed:
/// the relay told the room we left when our socket went, and every device there
/// dropped our seat. Called with the relay's fresh `members` (`room_set`), never the
/// list we kept through the drop, so a device that left meanwhile is not handed a
/// buffered frame and a push wake. The stayers are current, so it is the original
/// join's shape: MLS (a restricted channel's subgroup, D4), and an Olm copy only to
/// listed viewer devices that hold no leaf (one listed in another room only is not
/// here). A meeting: its group alone. The caller keeps the debt while our session is
/// hidden. Returns the devices sent an Olm copy.
#[allow(clippy::too_many_arguments)]
pub(crate) fn announce_seats_to_room(
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_states: &HashMap<String, ServerState>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    room: &str,
    room_set: &std::collections::HashSet<String>,
) -> std::collections::HashSet<String> {
    let mut carried = std::collections::HashSet::new();
    let seats: Vec<String> = our_seats_in(voice_channel_participants, local_peer_str, device_peer_id, room)
        .map(str::to_string)
        .collect();
    for cid in seats {
        let envelope = MessageEnvelope::VoiceChannelJoin { sid: room.to_string(), cid: cid.clone() };
        if super::conference::is_conference_sid(room) {
            if let Some(m) = mls.as_mut().filter(|m| m.has_group(room)) {
                let _ = super::crypto_handler::send_mls_broadcast(m, ws_cmd_tx, room, &envelope, crypto_store, None);
            }
            hollow_log!("[HOLLOW-VC] Re-announcing our presence in {cid} to the meeting (our session resumed)");
            continue;
        }
        let Some(state) = server_states.get(room) else { continue };
        send_vc_mls(mls, ws_cmd_tx, server_states, crypto_store, room, &cid, &envelope);
        let group = if state.channel_uses_subgroup(&cid) {
            crate::crypto::subgroup_id(room, &cid)
        } else {
            room.to_string()
        };
        let leafless = super::crypto_handler::leafless_member_devices_where(
            mls, &group, state, ws_room_peers, local_peer_str, |m| state.can_see_channel(m, &cid),
        );
        let plain = HavenMessage::VoiceChannelJoin { server_id: room.to_string(), channel_id: cid.clone() };
        for dev in leafless.into_iter().filter(|d| room_set.contains(d)) {
            super::olm_lane::carry(ws_cmd_tx, &dev, Some(room), &plain, super::olm_lane::NoSession::Queue);
            carried.insert(dev);
        }
        hollow_log!("[HOLLOW-VC] Re-announcing our presence in {cid} to the room (our session resumed)");
    }
    carried
}

/// Whether we sit in a voice channel of `room` (a resume then owes the room our seat).
pub(crate) fn holds_seat_in(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
    room: &str,
) -> bool {
    our_seats_in(voice_channel_participants, local_peer_str, device_peer_id, room).next().is_some()
}

/// Helper: check VC participant membership.
fn is_vc_participant(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    vc_key: &str,
    sender_peer_id: &str,
) -> bool {
    voice_channel_participants.get(vc_key)
        .map(|p| p.contains(sender_peer_id))
        .unwrap_or(false)
}

/// Handle `MessageEnvelope::VoiceChannelJoin` (MLS path).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_join(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    server_states: &HashMap<String, ServerState>,
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    device_peer_id: &str,
    sender_peer_id: String,
    sid: String,
    cid: String,
) {
    // Self-echo guard: match BOTH our id forms (an echo carries our DEVICE id;
    // the master compare alone would admit it as a remote participant).
    if sender_peer_id == local_peer_str || sender_peer_id == device_peer_id { return; }
    // Conferences are virtual servers with no CRDT state, so the group is the
    // membership: a seat in it now, since a past epoch still decrypts for a device
    // a commit already took out. Channel is always the synthetic "main".
    let refusal = if super::conference::is_conference_sid(&sid) {
        if !super::conference::seated(&mls.group_leaves(&sid), &sender_peer_id) {
            Some("no seat in the meeting group")
        } else {
            (cid != super::conference::CONF_CHANNEL).then_some("not the meeting channel")
        }
    } else {
        voice_join_refusal(server_states.get(&sid), &sender_peer_id, &cid)
    };
    if let Some(reason) = refusal {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VoiceChannelJoin from {sender_peer_id} for {sid}/{cid}: {reason}");
        return;
    }
    hollow_log!("[HOLLOW-VC] {sender_peer_id} joined voice channel {cid} in {sid}");
    let vc_key = format!("{sid}:{cid}");
    // Conference participant sync: a freshly-admitted member's join is the FIRST
    // thing existing participants hear from them, and there is no CRDT or room
    // history to learn the pre-existing roster from. Reply with our own join over
    // the meeting's group, which their join just proved they read.
    if super::conference::is_conference_sid(&sid)
        && voice_channel_participants
            .get(&vc_key)
            .is_some_and(|p| p.contains(device_peer_id) || p.contains(local_peer_str))
    {
        let ours = MessageEnvelope::VoiceChannelJoin { sid: sid.clone(), cid: cid.clone() };
        if let Err(e) = send_mls_broadcast(mls, ws_cmd_tx, &sid, &ours, crypto_store, None) {
            hollow_log!("[HOLLOW-VC] Meeting roster reply to {sender_peer_id} failed: {e}");
        }
    }
    voice_channel_participants.entry(vc_key.clone()).or_default()
        .insert(sender_peer_id.clone());
    let _ = event_tx.send(NetworkEvent::VoiceChannelJoined {
        server_id: sid.clone(), channel_id: cid.clone(),
        peer_id: sender_peer_id, is_self: false,
    }).await;
    check_voice_mode_transition(
        &vc_key, &sid, &cid,
        voice_channel_participants, voice_channel_gossip_mode,
        gossip_overlays, device_peer_id, event_tx,
    ).await;
}

/// Why `sender` (a device) may not sit in voice channel `cid` of a server, or
/// `None`: a member who can see the channel, and it is a voice channel. Meetings
/// hold no server state and are judged by their group instead.
pub(crate) fn voice_join_refusal(
    state: Option<&ServerState>,
    sender: &str,
    cid: &str,
) -> Option<&'static str> {
    seat_refusal(state, sender, cid, crate::crdt::hold::Hold::Seat)
}

/// [`voice_join_refusal`] at a hold `level` (8.8 class 3): during a recovery an existing
/// seat needs KEEP and a join SEAT, judged in the pre-trigger state.
fn seat_refusal(
    state: Option<&ServerState>,
    sender: &str,
    cid: &str,
    level: crate::crdt::hold::Hold,
) -> Option<&'static str> {
    let Some(state) = state else { return Some("a server we do not hold") };
    if super::resolver::is_revoked(sender) || super::resolver::is_bare_master(sender) {
        return Some("a device its roster does not count");
    }
    let master = super::resolver::resolve(sender);
    let Some(state) = state.judged_for(&master, level) else { return Some("not a member") };
    if !state.channels.get(cid).is_some_and(|ch| ch.channel_type == crate::crdt::server_state::ChannelType::Voice) {
        Some("not a voice channel")
    } else if !state.can_see_channel(&master, cid) {
        Some("cannot see the channel")
    } else {
        None
    }
}

/// Handle `MessageEnvelope::VoiceChannelLeave` (MLS path).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_leave(
    voice_channel_participants: &mut HashMap<String, std::collections::HashSet<String>>,
    voice_channel_gossip_mode: &mut HashMap<String, bool>,
    gossip_overlays: &HashMap<String, super::gossip::GossipOverlay>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    device_peer_id: &str,
    sender_peer_id: String,
    sid: String,
    cid: String,
) {
    // Self-echo guard: both id forms (see the join twin).
    if sender_peer_id == local_peer_str || sender_peer_id == device_peer_id { return; }
    hollow_log!("[HOLLOW-VC] {sender_peer_id} left voice channel {cid} in {sid}");
    let vc_key = format!("{sid}:{cid}");
    if let Some(participants) = voice_channel_participants.get_mut(&vc_key) {
        participants.remove(&sender_peer_id);
        if participants.is_empty() {
            voice_channel_participants.remove(&vc_key);
            voice_channel_gossip_mode.remove(&vc_key);
        }
    }
    let _ = event_tx.send(NetworkEvent::VoiceChannelLeft {
        server_id: sid.clone(), channel_id: cid.clone(),
        peer_id: sender_peer_id, is_self: false,
    }).await;
    check_voice_mode_transition(
        &vc_key, &sid, &cid,
        voice_channel_participants, voice_channel_gossip_mode,
        gossip_overlays, device_peer_id, event_tx,
    ).await;
}

/// Helper: emit a VoiceChannelSignal event with sdp-size and participant guards.
async fn emit_vc_sdp_signal(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    sdp: String,
    signal_type: &'static str,
    log_label: &'static str,
    ice_restart: bool,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} from non-participant {sender_peer_id} in {cid}");
        return;
    }
    match super::sdp_gate::refusal(&sdp) {
        None => {}
        Some(super::sdp_gate::SdpRefusal::TooLarge) => {
            hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} — size {} exceeds limit from {sender_peer_id}", sdp.len());
            return;
        }
        Some(why) => {
            // A 0.14.x peer grows a section per mic re-capture and never stops one:
            // Dart answers with a fresh leg (rate-limited there), never silence.
            hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} from {sender_peer_id} in {cid}: {why}");
            let payload = serde_json::json!({"of": signal_type}).to_string();
            let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
                server_id: sid, channel_id: cid, peer_id: sender_peer_id,
                signal_type: "sdp_over_cap".to_string(), payload,
            }).await;
            return;
        }
    }
    hollow_log!("[HOLLOW-VC] {log_label} from {sender_peer_id} in vc {cid}{}",
        if ice_restart { " (ice restart)" } else { "" });
    let payload = serde_json::json!({"sdp": sdp, "ice_restart": ice_restart}).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: signal_type.to_string(), payload,
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_sdp_offer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String,
) {
    emit_vc_sdp_signal(voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp, "sdp_offer", "SDP offer", false).await;
}

pub(crate) async fn handle_envelope_voice_channel_sdp_answer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String,
) {
    emit_vc_sdp_signal(voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp, "sdp_answer", "SDP answer", false).await;
}

/// Screen-share twin of `emit_vc_sdp_signal`: same participant + size guards
/// plus the media-forwarding step-2 origin spoof guard; forwards `origin` to
/// Dart in the payload when present.
#[allow(clippy::too_many_arguments)]
async fn emit_vc_screen_sdp_signal(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    sdp: String,
    origin: Option<Box<StreamOrigin>>,
    local_peer_str: &str,
    signal_type: &'static str,
    log_label: &'static str,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} from non-participant {sender_peer_id} in {cid}");
        return;
    }
    if let Some(why) = super::sdp_gate::refusal(&sdp) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} from {sender_peer_id} in {cid}: {why}");
        return;
    }
    if !inbound_origin_ok(&origin, &sender_peer_id, local_peer_str) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC {log_label} — spoofed origin from {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] {log_label} from {sender_peer_id} in vc {cid}");
    let mut json = serde_json::json!({"sdp": sdp});
    if let Some(o) = &origin {
        json["origin"] = origin_json_value(o);
    }
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: signal_type.to_string(), payload: json.to_string(),
    }).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_screen_offer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String,
    origin: Option<Box<StreamOrigin>>, local_peer_str: &str,
) {
    emit_vc_screen_sdp_signal(
        voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp,
        origin, local_peer_str, "screen_offer", "Screen offer",
    ).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_screen_answer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String,
    origin: Option<Box<StreamOrigin>>, local_peer_str: &str,
) {
    emit_vc_screen_sdp_signal(
        voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp,
        origin, local_peer_str, "screen_answer", "Screen answer",
    ).await;
}

pub(crate) async fn handle_envelope_voice_channel_reneg_offer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String, ice_restart: bool,
) {
    emit_vc_sdp_signal(voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp, "reneg_offer", "Reneg offer", ice_restart).await;
}

/// A peer whose side of the mesh cannot dial (the glare rule gives the offer
/// to the lower id) is asking US to rebuild the leg between us.
pub(crate) async fn handle_envelope_voice_channel_leg_restart(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC leg restart from non-participant {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] Leg restart requested by {sender_peer_id} in {cid}");
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "leg_restart".to_string(), payload: "{}".to_string(),
    }).await;
}

/// The most origins one want names: a leg forwards at most what it hears.
const MAX_FWD_WANT_ORIGINS: usize = 64;

/// A want's origins as the wire gives them: strings of a peer id's length, at most
/// [`MAX_FWD_WANT_ORIGINS`].
fn fwd_want_origins(v: &serde_json::Value) -> Vec<String> {
    v.as_array()
        .map(|a| {
            a.iter()
                .filter_map(|o| o.as_str())
                .filter(|o| !o.is_empty() && o.len() <= 64 && o.bytes().all(|b| b.is_ascii_alphanumeric()))
                .take(MAX_FWD_WANT_ORIGINS)
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

/// A participant's want reaches the app naming only other participants of that
/// call: a leg is never asked to forward a stranger, or the asker to itself.
pub(crate) async fn handle_envelope_voice_channel_fwd_want(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, origins: Vec<String>,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC forward want from non-participant {sender_peer_id} in {cid}");
        return;
    }
    let mut origins: Vec<String> = origins
        .into_iter()
        .filter(|o| *o != sender_peer_id && is_vc_participant(voice_channel_participants, &vc_key, o))
        .take(MAX_FWD_WANT_ORIGINS)
        .collect();
    origins.sort();
    origins.dedup();
    let payload = serde_json::json!({ "origins": origins }).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "fwd_want".to_string(), payload,
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_reneg_answer(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String, sid: String, cid: String, sdp: String,
) {
    emit_vc_sdp_signal(voice_channel_participants, event_tx, sender_peer_id, sid, cid, sdp, "reneg_answer", "Reneg answer", false).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_ice(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    candidate: String,
    sdp_mid: String,
    sdp_mline_index: u32,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC ICE from non-participant {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] ICE candidate from {sender_peer_id} in vc {cid}");
    let payload = serde_json::json!({
        "candidate": candidate,
        "sdpMid": sdp_mid,
        "sdpMLineIndex": sdp_mline_index,
    }).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "ice".to_string(), payload,
    }).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_screen_ice(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    candidate: String,
    sdp_mid: String,
    sdp_mline_index: u32,
    role: String,
    origin: Option<Box<StreamOrigin>>,
    local_peer_str: &str,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen ICE from non-participant {sender_peer_id} in {cid}");
        return;
    }
    if !inbound_origin_ok(&origin, &sender_peer_id, local_peer_str) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen ICE — spoofed origin from {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] Screen ICE from {sender_peer_id} in vc {cid} role={role}");
    let mut json = serde_json::json!({
        "candidate": candidate,
        "sdpMid": sdp_mid,
        "sdpMLineIndex": sdp_mline_index,
        "role": role,
    });
    if let Some(o) = &origin {
        json["origin"] = origin_json_value(o);
    }
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "screen_ice".to_string(), payload: json.to_string(),
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_audio_state(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    muted: bool,
    deafened: bool,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC audio state from non-participant {sender_peer_id} in {cid}");
        return;
    }
    let payload = serde_json::json!({"muted": muted, "deafened": deafened}).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "audio_state".to_string(), payload,
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_screen_state(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    enabled: bool,
    quality: Option<String>,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen state from non-participant {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] Screen state from {sender_peer_id}: enabled={enabled} quality={quality:?}");
    let mut json = serde_json::json!({"enabled": enabled});
    if let Some(q) = &quality {
        json["quality"] = serde_json::Value::String(q.clone());
    }
    let payload = json.to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "screen_state".to_string(), payload,
    }).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_screen_watch(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    want: bool,
    viewer_width: u32,
    viewer_height: u32,
    route: String,
    fwd_capable: bool,
    relay_private: bool,
    fwd_simulcast: bool,
    fwd_feed: bool,
    refused: String,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen watch from non-participant {sender_peer_id} in {cid}");
        return;
    }
    let refused = refused_forwarder(refused);
    hollow_log!("[HOLLOW-VC] Screen watch from {sender_peer_id}: want={want} viewer={viewer_width}x{viewer_height} route={route} fwd_capable={fwd_capable} relay_private={relay_private} fwd_simulcast={fwd_simulcast} fwd_feed={fwd_feed} refusal={}", !refused.is_empty());
    // Only the fields Dart reads, named one by one: whatever else a peer's watch
    // carried (an old client's `relay_with` list) never reaches the sharer.
    let mut payload = serde_json::json!({
        "want": want,
        "viewer_width": viewer_width,
        "viewer_height": viewer_height,
        "route": route,
        "fwd_capable": fwd_capable,
        "relay_private": relay_private,
        "fwd_simulcast": fwd_simulcast,
        "fwd_feed": fwd_feed,
    });
    if !refused.is_empty() {
        payload["refused"] = serde_json::Value::String(refused);
    }
    let payload = payload.to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "screen_watch".to_string(), payload,
    }).await;
}

/// Sharer to viewer forwarder assignment. The same participant gate as every VC
/// signal, plus an origin that names the authenticated sender assigning viewers to
/// ITS OWN stream, or it could steer a viewer to attach to a stream attributed to
/// a victim.
pub(crate) async fn handle_envelope_voice_channel_screen_assign(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    origin: Box<StreamOrigin>,
    forwarder: String,
    feed_target: String,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen assign from non-participant {sender_peer_id} in {cid}");
        return;
    }
    // Only the originator assigns viewers to its stream. The shared guard's "or
    // ourselves" arm let any participant re-point our view of our own sibling's
    // share at a forwarder it chose (M3).
    if !super::resolver::same_identity(&origin.peer, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC screen assign from {sender_peer_id} — spoofed origin");
        return;
    }
    let payload = serde_json::json!({
        "origin": origin_json_value(&origin),
        "forwarder": forwarder,
        "feed_target": feed_target,
    }).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "screen_assign".to_string(), payload,
    }).await;
}

/// Feeder election: a delegated feeder reports whether its leg into another
/// forwarder is up, so the owner knows when it may stop supplying that forwarder
/// itself (make-before-break handover).
///
/// Gated exactly like the assign it answers: VC participant, plus an origin that
/// names ourselves, since the direction is feeder to OWNER.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_voice_channel_screen_feed_state(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    origin: Box<StreamOrigin>,
    forwarder: String,
    up: bool,
    local_peer_str: &str,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC feed state from non-participant {sender_peer_id} in {cid}");
        return;
    }
    if !super::resolver::same_identity(&origin.peer, local_peer_str) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC feed state from {sender_peer_id} — it names a stream that is not ours");
        return;
    }
    let payload = serde_json::json!({
        "origin": origin_json_value(&origin),
        "forwarder": forwarder,
        "up": up,
    }).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "screen_feed_state".to_string(), payload,
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_camera_state(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    enabled: bool,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC camera state from non-participant {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] Camera state from {sender_peer_id}: enabled={enabled}");
    let payload = serde_json::json!({"enabled": enabled}).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: "camera_state".to_string(), payload,
    }).await;
}

pub(crate) async fn handle_envelope_voice_channel_recording_state(
    voice_channel_participants: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender_peer_id: String,
    sid: String,
    cid: String,
    recording: bool,
) {
    let vc_key = format!("{sid}:{cid}");
    if !is_vc_participant(voice_channel_participants, &vc_key, &sender_peer_id) {
        hollow_log!("[HOLLOW-SECURITY] BLOCKED VC recording state from non-participant {sender_peer_id} in {cid}");
        return;
    }
    hollow_log!("[HOLLOW-VC] Recording state from {sender_peer_id}: recording={recording}");
    let payload = serde_json::json!({"recording": recording}).to_string();
    let _ = event_tx.send(NetworkEvent::VoiceChannelSignal {
        server_id: sid, channel_id: cid, peer_id: sender_peer_id,
        signal_type: if recording { "recording_start" } else { "recording_stop" }.to_string(),
        payload,
    }).await;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn origin(peer: &str) -> Box<StreamOrigin> {
        Box::new(StreamOrigin { peer: peer.into(), kind: "screen".into(), stream: "abcd1234".into() })
    }

    /// HOL-SEC-237 (Option A): what our own watch hands the node leaves without any
    /// list of relayed members, and its refusal only when it names a peer.
    #[test]
    fn an_outgoing_watch_carries_no_relay_list_and_only_a_peer_shaped_refusal() {
        let fwd = "12D3KooWFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwd";
        let payload = serde_json::json!({
            "want": true, "route": "direct_failed",
            "relay_with": ["12D3KooWAliceAliceAliceAliceAliceAliceAlice"],
            "refused": fwd,
        });
        let env = build_vc_signal_envelope("screen_watch", "s", "c", &payload.to_string()).unwrap();
        let wire = serde_json::to_value(&env).unwrap();
        assert!(wire.get("relay_with").is_none(), "{wire}");
        assert!(!wire.to_string().contains("Alice"), "{wire}");
        assert_eq!(wire["refused"], fwd);

        let payload = serde_json::json!({"want": true, "route": "direct_failed", "refused": "not a peer"});
        let env = build_vc_signal_envelope("screen_watch", "s", "c", &payload.to_string()).unwrap();
        assert!(serde_json::to_value(&env).unwrap().get("refused").is_none());
    }

    /// Both swarm arms (Olm and MLS) hand the watch's refusal on; no current
    /// sender puts a targeted watch on MLS, so only this guard sees that arm.
    #[test]
    fn both_swarm_arms_pass_a_watchs_refusal_on() {
        let swarm = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs"),
        )
        .expect("read swarm.rs");
        let arms: Vec<&str> = swarm
            .split("handle_envelope_voice_channel_screen_watch(")
            .skip(1)
            .map(|rest| &rest[..rest.find(").await;").expect("end of call")])
            .collect();
        assert_eq!(arms.len(), 2, "the Olm and the MLS arm");
        for args in arms {
            assert!(args.trim_end().ends_with("fwd_feed, refused,"), "an arm drops the refusal: {args}");
        }
    }

    /// A peer's watch is judged again on receipt: a refusal that names no peer
    /// never reaches the sharer's Dart, one that does arrives alone.
    #[tokio::test]
    async fn a_received_watch_hands_dart_only_a_peer_shaped_refusal() {
        let participants = HashMap::from([(
            "srv:vc".to_string(),
            std::collections::HashSet::from(["viewer-dev".to_string()]),
        )]);
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(8);
        let fwd = "12D3KooWFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwdFwd";
        let mut heard = Vec::new();
        for refused in ["not a peer", fwd] {
            handle_envelope_voice_channel_screen_watch(
                &participants, &tx, "viewer-dev".into(), "srv".into(), "vc".into(), true,
                0, 0, "direct_failed".into(), false, false, false, false, refused.into(),
            ).await;
            match rx.try_recv() {
                Ok(NetworkEvent::VoiceChannelSignal { payload, .. }) => {
                    heard.push(serde_json::from_str::<serde_json::Value>(&payload).unwrap());
                }
                _ => panic!("the watch must reach Dart"),
            }
        }
        assert!(heard[0].get("refused").is_none(), "{}", heard[0]);
        assert_eq!(heard[1]["refused"], fwd);
    }

    /// Section 2 item 8c. Both lanes charge the VC bucket through `is_vc_signal`, so
    /// a new VoiceChannel* envelope it does not name would go unlimited.
    #[test]
    fn is_vc_signal_covers_every_voice_channel_envelope() {
        let read = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .expect("read node source")
                .replace("\r\n", "\n")
        };
        let types = read("src/node/types.rs");
        let start = types.find("enum MessageEnvelope {").expect("MessageEnvelope");
        let end = start + types[start..].find("\n}\n").expect("end of MessageEnvelope");
        let variants: Vec<&str> = types[start..end]
            .lines()
            .filter_map(|l| l.trim_start().split([' ', '{', ',']).next())
            .filter(|name| name.starts_with("VoiceChannel"))
            .collect();
        assert!(variants.len() >= 18, "found only {variants:?}");

        let vh = read("src/node/voice_handler.rs");
        let vh = &vh[..vh.find("#[cfg(test)]\nmod tests").expect("test module")];
        let at = vh.find("pub(crate) fn is_vc_signal(").expect("voice_handler.rs has no is_vc_signal");
        let body = &vh[at..at + vh[at..].find("\n}\n").expect("end of is_vc_signal")];
        for name in variants {
            assert!(body.contains(&format!("::{name} {{")), "{name} is missing from is_vc_signal");
        }
    }

    /// HOL-SEC-040 (J1, J2, J3, J6). Anyone who joined a room with us (our inbox is
    /// open to anyone, a server room to anyone with its id) got a data channel from
    /// us, whose ICE candidates carry our addresses, and a non-member became a
    /// gossip neighbour and learned which voice channel we sat in.
    #[test]
    fn authz_room_presence_alone_opens_no_channel_to_us() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("j1.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let (me, sibling, friend, member, stranger, blocked) =
            ("me", "me-dev", "friend", "member", "stranger", "blocked-member");
        super::super::resolver::seed_self(me, &[sibling.to_string()]);
        {
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            store.save_friend(friend, "accepted", "outgoing", 1).unwrap();
        }
        let mut state = ServerState::new("srv".into(), "s".into(), me.into());
        for id in [member, blocked] {
            state.members.insert(id.into(), crate::crdt::server_state::MemberInfo {
                peer_id: id.into(), display_name: id.into(),
            });
        }
        let states = HashMap::from([("srv".to_string(), state)]);
        super::super::blocklist::block(blocked);
        let allowed = |p: &str| data_channel_peer_allowed(&states, me, p, &db, &pass);

        assert!(allowed(sibling) && allowed(friend) && allowed(member));
        assert!(!allowed(stranger), "HOL-SEC-040: a stranger in one of our rooms got a data channel");
        assert!(!allowed(blocked));
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        for p in [sibling, friend, member, stranger, blocked] {
            let off_loop = rt.block_on(data_channel_peer_allowed_off_loop(&states, me, p, &db, &pass));
            assert_eq!(off_loop, allowed(p), "the event loop's gate disagrees about {p}");
        }

        let swarm = std::fs::read_to_string(
            std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs"),
        )
        .unwrap()
        .replace("\r\n", "\n");
        let rtc = swarm.find("        HavenMessage::RtcOffer { sdp, conn_id } => {").unwrap();
        assert!(swarm[rtc..rtc + 1200].contains("data_channel_peer_allowed_off_loop("), "an inbound offer skips the gate");
        let exchange = swarm.find("HavenMessage::PeerExchange { server_id, peers } => {").unwrap();
        assert!(swarm[exchange..exchange + 1500].contains("is_member(p)"), "J6: a neighbour's list names non-members");
        assert_eq!(
            swarm.matches("overlay.add_known_peer(").count(),
            2,
            "a new gossip feed must gate on membership like the two below",
        );
        let joined = swarm.find("let Some(new_neighbor) = overlay.add_known_peer(&peer_id)").unwrap();
        assert!(swarm[joined - 500..joined].contains("is_member(&peer_id)"), "J2: a room joiner becomes a neighbour");
        let listed = swarm.find("overlay.add_known_peer(pid);").unwrap();
        assert!(swarm[listed - 200..listed].contains("state.is_member(pid)"), "J2: a listed room peer becomes a neighbour");
        let send = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/voice_handler.rs"))
            .unwrap()
            .replace("\r\n", "\n");
        let reannounce = send.find("Re-announcing our presence in {vc_cid}").unwrap();
        assert!(send[reannounce - 400..reannounce].contains("may_hear_our_seat("), "J3: a seat announce skips its gate");
        let gate = send.find("fn may_hear_our_seat(").unwrap();
        assert!(send[gate..gate + 700].contains("s.is_member(peer_id) && s.can_see_channel(peer_id, cid)"), "J3");
        assert!(send[gate..gate + 700].contains("conference::seated("), "a meeting seat reaches only seated devices");
        assert_eq!(swarm.matches("Re-announcing our presence").count(), 0, "a seat announce skips the J3 helper");
        let dial = send.find("pub(crate) async fn handle_webrtc_send_signal(").unwrap();
        assert!(send[dial..dial + 1200].contains("data_channel_peer_allowed_off_loop("), "an outbound dial skips the gate");
        super::super::blocklist::clear_for_test();
        super::super::resolver::clear_all();
    }

    /// A meeting seat is said again to a device seated in the meeting's group, never to
    /// one that only knocks (no server state to judge it: the group is the membership).
    #[test]
    fn a_meeting_seat_is_reannounced_only_to_a_seated_device() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let room = "conf:abcdef0123456789";
        let seated = HashMap::from([(
            format!("{room}:{}", super::super::conference::CONF_CHANNEL),
            std::collections::HashSet::from(["me".to_string()]),
        )]);
        let states: HashMap<String, ServerState> = HashMap::new();
        let (dev, master) = (NativeKeypair::from_secret_bytes(&[0x51; 32]), NativeKeypair::from_secret_bytes(&[0x52; 32]));
        let mut mgr = MlsManager::new(&dev, &master).unwrap();
        mgr.create_group(room).unwrap();
        let member = dev.peer_id();
        assert!(super::super::conference::seated(&mgr.group_leaves(room), &member), "fixture: our device holds the group's leaf");
        let sent = |mls: Option<&MlsManager>, to: &str| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            reannounce_voice_seats(&seated, &states, mls, &tx, "me", "me", room, to, "test");
            let mut n = 0;
            while let Ok(cmd) = rx.try_recv() {
                if let super::super::ws_client::WsCommand::Carry { json, room: r, .. } = cmd {
                    assert_eq!(r.as_deref(), Some(room), "sent into the meeting's room");
                    assert!(json.contains(room), "names the meeting, not a key split at its first colon");
                    n += 1;
                }
            }
            n
        };
        assert_eq!(sent(Some(&mgr), &member), 1, "a seated meeting device hears our seat");
        assert_eq!(sent(Some(&mgr), "knocker"), 0, "a knocker in the waiting room learns nothing");
        assert_eq!(sent(None, &member), 0, "no group held: nobody is judged seated");
        super::super::resolver::clear_all();
    }

    /// A seat re-announce (a peer back in the room, our own session resumed) names only
    /// a channel we sit in, of that room, to a member who may see it (J3).
    #[test]
    fn a_seat_reannounce_names_only_our_seats_to_who_may_see_them() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        use crate::crdt::operations::MemberRole;
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (me, admin, member) = ("me", "admin", "member");
        let mut state = ServerState::new("srv".into(), "s".into(), me.into());
        let cid = state.channels.keys().next().unwrap().clone();
        state.channels.get_mut(&cid).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        for id in [admin, member] {
            state.members.insert(id.into(), crate::crdt::server_state::MemberInfo { peer_id: id.into(), display_name: id.into() });
        }
        state.roles.insert(admin.into(), AdminLwwReg::new(MemberRole::Admin, HlcTimestamp::zero(me), 3));
        let states = HashMap::from([("srv".to_string(), state)]);
        let seated = HashMap::from([(format!("srv:{cid}"), std::collections::HashSet::from([me.to_string()]))]);
        let elsewhere = HashMap::from([(format!("srv:{cid}"), std::collections::HashSet::from([admin.to_string()]))]);
        let announced = |seats: &HashMap<String, std::collections::HashSet<String>>, room: &str, to: &str| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            reannounce_voice_seats(seats, &states, None, &tx, me, me, room, to, "test");
            let mut n = 0;
            while let Ok(cmd) = rx.try_recv() {
                if let super::super::ws_client::WsCommand::Carry { device, room: r, .. } = cmd {
                    assert_eq!((device.as_str(), r.as_deref()), (to, Some(room)), "sent into the room it was heard in");
                    n += 1;
                }
            }
            n
        };
        assert_eq!(announced(&seated, "srv", admin), 1, "a member who sees the channel hears our seat");
        assert_eq!(announced(&seated, "srv", member), 0, "J3: a member who cannot see the channel learns nothing");
        assert_eq!(announced(&seated, "other", admin), 0, "another room's peer hears nothing of this server");
        assert_eq!(announced(&elsewhere, "srv", admin), 0, "a channel we do not sit in is never announced");
        let stateless = HashMap::from([(format!("gone:{cid}"), std::collections::HashSet::from([me.to_string()]))]);
        assert_eq!(announced(&stateless, "gone", admin), 0, "a room with no server state judges nobody a member");
        let hidden = tokio::runtime::Builder::new_current_thread().build().unwrap().block_on(
            super::super::ws_client::with_test_away(std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true)), async {
                announced(&seated, "srv", admin)
            }),
        );
        assert_eq!(hidden, 0, "a hidden session says no seat (frozen view)");
        super::super::resolver::clear_all();
    }

    /// D4: who sits in a restricted voice channel, and their mute state, reaches only
    /// the members who can see it: the Olm twin goes to them alone, and the MLS copy
    /// rides the channel's own subgroup, never the server-wide group.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn restricted_voice_presence_reaches_only_its_viewers() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        use crate::crdt::operations::MemberRole;
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (me, admin, member) = ("me", "admin", "member");
        let mut state = ServerState::new("srv".into(), "s".into(), me.into());
        let cid = state.channels.keys().next().unwrap().clone();
        state.channels.get_mut(&cid).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        for id in [admin, member] {
            state.members.insert(id.into(), crate::crdt::server_state::MemberInfo { peer_id: id.into(), display_name: id.into() });
        }
        state.roles.insert(admin.into(), AdminLwwReg::new(MemberRole::Admin, HlcTimestamp::zero(me), 3));
        let states = HashMap::from([("srv".to_string(), state)]);
        let rooms = HashMap::from([("srv".to_string(), std::collections::HashSet::from([admin.to_string(), member.to_string()]))]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("d4.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let crypto_store = CryptoStore::open(db, pass).unwrap();
        let (dev, master) = (NativeKeypair::from_secret_bytes(&[0x41; 32]), NativeKeypair::from_secret_bytes(&[0x42; 32]));
        let mut mgr = MlsManager::new(&dev, &master).unwrap();
        mgr.create_group("srv").unwrap();
        mgr.create_group(&crate::crypto::subgroup_id("srv", &cid)).unwrap();
        let mut mls = Some(mgr);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let join = MessageEnvelope::VoiceChannelJoin { sid: "srv".into(), cid: cid.clone() };
        let plain = HavenMessage::VoiceChannelJoin { server_id: "srv".into(), channel_id: cid.clone() };
        broadcast_vc_presence(&mut mls, &tx, &rooms, &states, &crypto_store, "srv", &cid, me, &join, &plain);
        let muted = MessageEnvelope::VoiceChannelAudioState { sid: "srv".into(), cid: cid.clone(), muted: true, deafened: false, target: None };
        broadcast_vc_state_signal(
            "audio_state", r#"{"muted":true,"deafened":false}"#, &muted, &mut mls, &crypto_store, &tx, &rooms, &states,
            "srv", &cid, me,
        );

        let (mut carried, mut groups) = (Vec::new(), Vec::new());
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                super::super::ws_client::WsCommand::Carry { device, .. } => carried.push(device),
                super::super::ws_client::WsCommand::AfterMlsSave { frame, .. } => {
                    if let super::super::ws_client::WsCommand::SendToRoom { data, .. } = *frame
                        && let Ok(HavenMessage::MlsChannelMessage { channel_id, .. }) = serde_json::from_slice(&data)
                    {
                        groups.push(channel_id);
                    }
                }
                _ => {}
            }
        }
        carried.sort();
        assert_eq!(carried, vec![admin.to_string(), admin.to_string()], "a member who cannot see the channel was told");
        assert_eq!(groups, vec![Some(cid.clone()), Some(cid.clone())], "the server-wide group carried a restricted channel's presence");
        super::super::resolver::clear_all();
    }

    /// After our session resumed, our seat goes to the room the relay lists NOW: MLS in a
    /// restricted channel's own subgroup, Olm only to listed leafless viewers (D4), never to
    /// a viewer the fresh list no longer holds though a stale list elsewhere still does.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_resumed_seat_reaches_only_listed_viewers_in_their_subgroup() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        use crate::crdt::operations::MemberRole;
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (me, admin, gone, member) = ("me", "admin", "gone", "member");
        let mut state = ServerState::new("srv".into(), "s".into(), me.into());
        let cid = state.channels.keys().next().unwrap().clone();
        state.channels.get_mut(&cid).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        for id in [admin, gone, member] {
            state.members.insert(id.into(), crate::crdt::server_state::MemberInfo { peer_id: id.into(), display_name: id.into() });
        }
        for id in [admin, gone] {
            state.roles.insert(id.into(), AdminLwwReg::new(MemberRole::Admin, HlcTimestamp::zero(me), 3));
        }
        let states = HashMap::from([("srv".to_string(), state)]);
        let fresh = std::collections::HashSet::from([admin.to_string(), member.to_string()]);
        let rooms = HashMap::from([
            ("srv".to_string(), fresh.clone()),
            ("dm".to_string(), std::collections::HashSet::from([gone.to_string()])),
        ]);
        let seats = HashMap::from([(format!("srv:{cid}"), std::collections::HashSet::from([me.to_string()]))]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("resume.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let crypto_store = CryptoStore::open(db, pass).unwrap();
        let (dev, master) = (NativeKeypair::from_secret_bytes(&[0x61; 32]), NativeKeypair::from_secret_bytes(&[0x62; 32]));
        let mut mgr = MlsManager::new(&dev, &master).unwrap();
        mgr.create_group("srv").unwrap();
        mgr.create_group(&crate::crypto::subgroup_id("srv", &cid)).unwrap();
        let mut mls = Some(mgr);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        let told = announce_seats_to_room(&mut mls, &crypto_store, &tx, &states, &rooms, &seats, me, me, "srv", &fresh);
        let (mut carried, mut groups) = (Vec::new(), Vec::new());
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                super::super::ws_client::WsCommand::Carry { device, room, .. } => {
                    assert_eq!(room.as_deref(), Some("srv"), "carried into the server's room");
                    carried.push(device);
                }
                super::super::ws_client::WsCommand::AfterMlsSave { frame, .. } => {
                    if let super::super::ws_client::WsCommand::SendToRoom { data, .. } = *frame
                        && let Ok(HavenMessage::MlsChannelMessage { channel_id, .. }) = serde_json::from_slice(&data)
                    {
                        groups.push(channel_id);
                    }
                }
                _ => {}
            }
        }
        assert_eq!(carried, vec![admin.to_string()], "a device the fresh list lacks, or one who cannot see the channel, was told");
        assert_eq!(told, std::collections::HashSet::from([admin.to_string()]), "reports whom it carried to");
        assert_eq!(groups, vec![Some(cid.clone())], "the seat rode the server-wide group, not the channel's subgroup");
        super::super::resolver::clear_all();
    }

    /// HOL-SEC-037 (M2). The app only calls friends, but anyone with an Olm session
    /// (a stranger who shared a room with us) could make a modified client ring us.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_only_a_friend_or_our_own_device_rings_us() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("m2.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let (me, sibling, friend, stranger, blocked) = ("me", "me-dev", "friend", "stranger", "blocked");
        super::super::resolver::seed_self(me, &[sibling.to_string()]);
        {
            let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
            store.save_friend(friend, "accepted", "outgoing", 1).unwrap();
            store.save_friend(blocked, "accepted", "outgoing", 1).unwrap();
        }
        super::super::blocklist::block(blocked);
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(8);
        let invite = || HavenMessage::CallInvite {
            call_id: "c1".into(), video: false, sframe_key: "k".into(),
        };
        let rings = |from: &'static str| {
            let (tx, db, pass) = (tx.clone(), db.clone(), pass.clone());
            async move {
                let (ws_cmd_tx, _ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
                let mut book = super::super::call_book::CallBook::default();
                handle_call_signal_message(
                    from, me, invite(), &mut book, &ws_cmd_tx, &HashMap::new(), &tx, &db, &pass,
                ).await;
            }
        };
        rings(stranger).await;
        assert!(rx.try_recv().is_err(), "HOL-SEC-037: a stranger rang us");
        rings(blocked).await;
        assert!(rx.try_recv().is_err(), "a blocked friend rang us");
        rings(friend).await;
        assert!(rx.try_recv().is_ok(), "a friend rings");
        rings(sibling).await;
        assert!(rx.try_recv().is_ok(), "our own device rings");
        super::super::blocklist::clear_for_test();
        super::super::resolver::clear_all();
    }

    /// HOL-SEC-037 (M3). The origin guard also took an origin naming ourselves, so
    /// any participant could assign viewers to our own sibling's share and point
    /// our view of it at a forwarder of its choosing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_share_is_assigned_by_its_originator_and_reported_to_its_owner() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (me, sibling, mallory) = ("me-master", "me-sibling", "mallory");
        super::super::resolver::seed_self(me, &[sibling.to_string()]);
        let participants = HashMap::from([(
            "s:c".to_string(),
            std::collections::HashSet::from([mallory.to_string(), sibling.to_string()]),
        )]);
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(8);
        let assign = |from: &str, of: &str| {
            handle_envelope_voice_channel_screen_assign(
                &participants, &tx, from.into(), "s".into(), "c".into(), origin(of),
                "fwd".into(), String::new(),
            )
        };
        assign(mallory, sibling).await;
        assert!(rx.try_recv().is_err(), "HOL-SEC-037: a participant assigned viewers to our sibling's share");
        assign(sibling, sibling).await;
        assert!(rx.try_recv().is_ok(), "the originator assigns its own viewers");

        let report = |of: &str| {
            handle_envelope_voice_channel_screen_feed_state(
                &participants, &tx, mallory.into(), "s".into(), "c".into(), origin(of),
                "fwd".into(), true, me,
            )
        };
        report(mallory).await;
        assert!(rx.try_recv().is_err(), "a feeder reports on OUR stream, to us");
        report(sibling).await;
        assert!(rx.try_recv().is_ok());
        super::super::resolver::clear_all();
    }

    /// A member outside the call, or anyone the relay hands a group frame for, can
    /// neither negotiate a leg with us nor paint a participant's state: every group
    /// VC signal counts only from a participant of that channel.
    #[tokio::test]
    async fn authz_a_vc_signal_counts_only_from_a_participant_of_that_call() {
        let (sid, cid, me) = ("srv", "vc", "me-dev");
        let participants = HashMap::from([(
            format!("{sid}:{cid}"),
            std::collections::HashSet::from(["inside-dev".to_string()]),
        )]);
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(64);
        let mut heard = Vec::new();
        for sender in ["outside-dev", "inside-dev"] {
            let at = || (sender.to_string(), sid.to_string(), cid.to_string());
            let p = &participants;
            let (s, i, c) = at();
            handle_envelope_voice_channel_sdp_offer(p, &tx, s, i, c, "v=0".into()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_sdp_answer(p, &tx, s, i, c, "v=0".into()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_reneg_offer(p, &tx, s, i, c, "v=0".into(), false).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_reneg_answer(p, &tx, s, i, c, "v=0".into()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_ice(p, &tx, s, i, c, "candidate:1".into(), "0".into(), 0).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_offer(p, &tx, s, i, c, "v=0".into(), None, me).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_answer(p, &tx, s, i, c, "v=0".into(), None, me).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_ice(p, &tx, s, i, c, "candidate:1".into(), "0".into(), 0, "sender".into(), None, me).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_watch(p, &tx, s, i, c, true, 1280, 720, "direct".into(), false, false, false, false, String::new()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_leg_restart(p, &tx, s, i, c).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_fwd_want(p, &tx, s, i, c, vec![]).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_audio_state(p, &tx, s, i, c, true, false).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_state(p, &tx, s, i, c, true, None).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_camera_state(p, &tx, s, i, c, true).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_recording_state(p, &tx, s, i, c, true).await;
            while let Ok(ev) = rx.try_recv() {
                if let NetworkEvent::VoiceChannelSignal { peer_id, signal_type, .. } = ev {
                    heard.push((peer_id, signal_type));
                }
            }
        }
        let outside: Vec<&String> = heard.iter().filter(|(p, _)| p != "inside-dev").map(|(_, t)| t).collect();
        assert!(outside.is_empty(), "signals from outside the call reached the app: {outside:?}");
        assert_eq!(heard.len(), 15, "every signal from the participant arrives: {heard:?}");
    }

    /// A forward want names only other participants of that call: a leg is never
    /// asked to forward a stranger's voice, or the asker's own back to it.
    #[tokio::test]
    async fn a_forward_want_names_only_other_participants() {
        let participants = HashMap::from([(
            "srv:vc".to_string(),
            std::collections::HashSet::from(["asker".to_string(), "carol".to_string(), "dave".to_string()]),
        )]);
        let wire = serde_json::json!(["dave", "carol", "asker", "stranger", "a b", 7, "carol"]);
        let origins = fwd_want_origins(&wire);
        assert!(!origins.iter().any(|o| o == "a b"), "an origin that is no peer id survived the wire: {origins:?}");
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(4);
        handle_envelope_voice_channel_fwd_want(&participants, &tx, "asker".into(), "srv".into(), "vc".into(), origins).await;
        let Ok(NetworkEvent::VoiceChannelSignal { payload, signal_type, .. }) = rx.try_recv() else {
            panic!("the want never reached the app");
        };
        assert_eq!(signal_type, "fwd_want");
        assert_eq!(payload, serde_json::json!({ "origins": ["carol", "dave"] }).to_string());
        let many = serde_json::Value::Array((0..200).map(|i| serde_json::json!(format!("p{i}"))).collect());
        assert_eq!(fwd_want_origins(&many).len(), MAX_FWD_WANT_ORIGINS);
    }

    /// 0.14: gossip mode forwards nothing, so a member hears only its overlay
    /// neighbours there. A channel stays a full mesh while everyone fits the
    /// app's voice leg cap (us plus 15 legs), a late joiner included.
    #[tokio::test]
    async fn a_voice_channel_stays_a_full_mesh_up_to_sixteen_people() {
        let key = "srv:vc";
        let ids: Vec<String> = (0..17).map(|i| format!("p{i:02}")).collect();
        let overlays: HashMap<String, super::super::gossip::GossipOverlay> = HashMap::new();
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(8);
        let mut mode = HashMap::new();
        for n in 1..=16 {
            let p = HashMap::from([(key.to_string(), ids[..n].iter().cloned().collect())]);
            check_voice_mode_transition(key, "srv", "vc", &p, &mut mode, &overlays, "p00", &tx).await;
            assert!(rx.try_recv().is_err(), "{n} people left the full mesh");
        }
        let mut late = HashMap::new();
        let p = HashMap::from([(key.to_string(), ids[..16].iter().cloned().collect())]);
        check_voice_mode_transition(key, "srv", "vc", &p, &mut late, &overlays, "p15", &tx).await;
        assert!(rx.try_recv().is_err(), "the 16th joiner's own node turned gossip");
        let all = HashMap::from([(key.to_string(), ids.iter().cloned().collect())]);
        check_voice_mode_transition(key, "srv", "vc", &all, &mut mode, &overlays, "p00", &tx).await;
        let Ok(NetworkEvent::VoiceChannelModeChanged { mode: m, .. }) = rx.try_recv() else {
            panic!("a 17th person never turned gossip");
        };
        assert_eq!(m, "gossip");
        check_voice_mode_transition(key, "srv", "vc", &p, &mut mode, &overlays, "p00", &tx).await;
        let Ok(NetworkEvent::VoiceChannelModeChanged { mode: m, .. }) = rx.try_recv() else {
            panic!("back at 16 people the channel stayed in gossip");
        };
        assert_eq!(m, "mesh");
    }

    /// HOL-SEC-274. Every section of an applied offer is a transceiver for the leg's
    /// life, so an offer past the section cap never reaches a peer connection. A
    /// voice leg and a DM call hear `sdp_over_cap` instead (the app answers with a
    /// fresh leg, which is how a 0.14.x peer that grew a section per mic re-capture
    /// keeps its voice); a share leg hears nothing; a non-participant nothing at all.
    #[tokio::test]
    async fn an_sdp_over_the_section_cap_never_reaches_a_peer_connection() {
        use super::super::sdp_gate::{offer_with_sections, MAX_SDP_LIVE_SECTIONS};
        let (sid, cid, me) = ("srv", "vc", "me-dev");
        let participants = HashMap::from([(
            format!("{sid}:{cid}"),
            std::collections::HashSet::from(["inside-dev".to_string()]),
        )]);
        let (tx, mut rx) = mpsc::channel::<NetworkEvent>(64);
        let fits = offer_with_sections(MAX_SDP_LIVE_SECTIONS, 0);
        let over = offer_with_sections(MAX_SDP_LIVE_SECTIONS + 1, 0);
        let heard = |rx: &mut mpsc::Receiver<NetworkEvent>| -> Vec<(String, serde_json::Value)> {
            let mut out = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                match ev {
                    NetworkEvent::VoiceChannelSignal { signal_type, payload, .. }
                    | NetworkEvent::CallSignal { signal_type, payload, .. } => {
                        out.push((signal_type, serde_json::from_str(&payload).unwrap()));
                    }
                    _ => {}
                }
            }
            out
        };
        for (sender, sdp) in [("outside-dev", &over), ("inside-dev", &over), ("inside-dev", &fits)] {
            let p = &participants;
            let at = || (sender.to_string(), sid.to_string(), cid.to_string());
            let (s, i, c) = at();
            handle_envelope_voice_channel_sdp_offer(p, &tx, s, i, c, sdp.clone()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_sdp_answer(p, &tx, s, i, c, sdp.clone()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_reneg_offer(p, &tx, s, i, c, sdp.clone(), false).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_reneg_answer(p, &tx, s, i, c, sdp.clone()).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_offer(p, &tx, s, i, c, sdp.clone(), None, me).await;
            let (s, i, c) = at();
            handle_envelope_voice_channel_screen_answer(p, &tx, s, i, c, sdp.clone(), None, me).await;
            let got = heard(&mut rx);
            match (sender, sdp == &over) {
                ("outside-dev", _) => assert!(got.is_empty(), "a non-participant was heard: {got:?}"),
                (_, true) => {
                    let kinds: Vec<_> = got.iter().map(|(t, v)| (t.as_str(), v["of"].as_str().unwrap_or(""))).collect();
                    assert_eq!(kinds, vec![
                        ("sdp_over_cap", "sdp_offer"), ("sdp_over_cap", "sdp_answer"),
                        ("sdp_over_cap", "reneg_offer"), ("sdp_over_cap", "reneg_answer"),
                    ], "an over-cap SDP reached Dart, or a share leg asked for a rebuild");
                    assert!(got.iter().all(|(_, v)| v.get("sdp").is_none()), "the refused SDP rode along");
                }
                (_, false) => {
                    let kinds: Vec<_> = got.iter().map(|(t, _)| t.as_str()).collect();
                    assert_eq!(kinds, vec!["sdp_offer", "sdp_answer", "reneg_offer", "reneg_answer", "screen_offer", "screen_answer"]);
                }
            }
        }

        let (ws_cmd_tx, _ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut book = super::super::call_book::CallBook::default();
        for (sdp, want) in [(&over, Some("sdp_over_cap")), (&fits, Some("sdp_offer"))] {
            for (msg, kind) in [
                (HavenMessage::CallSdpOffer { call_id: "c1".into(), sdp: sdp.clone() }, "sdp_offer"),
                (HavenMessage::CallSdpAnswer { call_id: "c1".into(), sdp: sdp.clone() }, "sdp_answer"),
                (HavenMessage::CallScreenOffer { call_id: "c1".into(), sdp: sdp.clone() }, "screen_offer"),
                (HavenMessage::CallScreenAnswer { call_id: "c1".into(), sdp: sdp.clone() }, "screen_answer"),
            ] {
                handle_call_signal_message("friend-dev", "me", msg, &mut book, &ws_cmd_tx, &HashMap::new(), &tx, "", "").await;
                let got = heard(&mut rx);
                let screen = kind.starts_with("screen");
                match (want, screen) {
                    (Some("sdp_over_cap"), true) => assert!(got.is_empty(), "an over-cap share SDP reached Dart: {got:?}"),
                    (Some("sdp_over_cap"), false) => {
                        assert_eq!(got.len(), 1);
                        assert_eq!(got[0].0, "sdp_over_cap");
                        assert_eq!(got[0].1["call_id"], "c1");
                        assert_eq!(got[0].1["of"], kind);
                        assert!(got[0].1.get("sdp").is_none());
                    }
                    _ => {
                        assert_eq!(got.len(), 1);
                        assert_eq!(got[0].0, kind);
                    }
                }
            }
        }
    }

    /// HOL-SEC-274: every arm that hands a peer's SDP on judges it through the one gate.
    #[test]
    fn every_inbound_sdp_arm_asks_the_section_gate() {
        let read = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join(f))
                .expect("read node source")
                .replace("\r\n", "\n")
        };
        let swarm = read("src/node/swarm.rs");
        for arm in [
            "HavenMessage::RtcOffer { sdp, conn_id } => {",
            "HavenMessage::RtcAnswer { sdp, conn_id } => {",
            "Ok(MessageEnvelope::FwdIngestAnswer { origin, sdp }) => {",
            "Ok(MessageEnvelope::FwdEgressOffer { origin, sdp }) => {",
        ] {
            let at = swarm.find(arm).unwrap_or_else(|| panic!("{arm} moved"));
            assert!(swarm[at..at + 400].contains("sdp_gate::refusal(&sdp)"), "{arm} skips the gate");
        }
        for (variant, handler) in [
            ("VoiceChannelSdpOffer", "handle_envelope_voice_channel_sdp_offer("),
            ("VoiceChannelSdpAnswer", "handle_envelope_voice_channel_sdp_answer("),
            ("VoiceChannelRenegOffer", "handle_envelope_voice_channel_reneg_offer("),
            ("VoiceChannelRenegAnswer", "handle_envelope_voice_channel_reneg_answer("),
        ] {
            let mut from = 0;
            let mut arms = 0;
            while let Some(at) = swarm[from..].find(&format!("MessageEnvelope::{variant} {{ sid, cid, sdp")) {
                let at = from + at;
                arms += 1;
                assert!(swarm[at..at + 300].contains(handler), "a {variant} arm skips the shared gate");
                from = at + 1;
            }
            assert!(arms >= 2, "{variant}: expected the MLS and the Olm arm, found {arms}");
        }
        let engine = read("src/forwarder/engine.rs");
        for arm in ["MessageEnvelope::FwdIngestOffer { origin, sdp } => {", "MessageEnvelope::FwdEgressAnswer { origin, sdp } => {"] {
            let at = engine.find(arm).unwrap_or_else(|| panic!("{arm} moved"));
            assert!(engine[at..at + 200].contains("sdp_gate::refusal(&sdp)"), "{arm} skips the gate");
        }
        let vh = read("src/node/voice_handler.rs");
        let vh = &vh[..vh.find("#[cfg(test)]\nmod tests").unwrap()];
        assert!(!vh.contains("sdp.len() >"), "an SDP arm judges size alone");
    }
}
