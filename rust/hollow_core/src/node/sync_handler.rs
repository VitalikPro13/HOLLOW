use std::collections::HashMap;
use std::time::Duration;

use base64::Engine;
use tokio::sync::mpsc;

use crate::crdt::operations::{CrdtPayload, Permission};
use crate::crdt::server_state::ServerState;
use crate::crypto::{CryptoStore, MlsManager, OlmManager};
use super::crdt_store::CrdtStore;
use super::crypto_handler::{
    send_mls_broadcast,
    persist_mls_state, online_devices_for,
    BackfillSig, PkCache,
};
use super::types::*;

/// Multi-device: fan pre-serialized bytes to EVERY online device of EVERY server
/// member except our own identity. Members are master-keyed and a master has no
/// socket, so a direct `send_message_to_peer(master)` is dropped: every
/// member-broadcast loop must go through this.
/// Only the members [`ServerState::may_hand`] lets take `op` (HOL-SEC-234).
fn carry_to_members(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    state: &ServerState,
    local_peer_str: &str,
    op: &crate::crdt::operations::CrdtOp,
    msg: &HavenMessage,
) {
    let Some(json) = super::olm_lane::carried_json(msg) else { return };
    let members = state.members.keys().filter(|m| state.may_hand(op, m));
    super::olm_lane::carry_to_identities(ws_cmd_tx, ws_room_peers, members, local_peer_str, &json, super::olm_lane::NoSession::Queue);
}

/// Multi-device: fan pre-serialized bytes to our OWN online sibling devices,
/// EXCLUDING the acting device (`local_device_id`).
///
/// The remaining-member broadcast skips the actor's own identity, so a moderation
/// or leave op, and the MLS leaf-removal commit behind it, never reaches a
/// person's OTHER devices. The acting device is excluded because it already
/// applied the change and because re-feeding a node its OWN MLS commit fails
/// `process_commit` and self-drops the group. Returns the sibling count reached.
pub(crate) fn fan_to_own_siblings(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    local_device_id: &str,
    data: Vec<u8>,
) -> usize {
    let mut sent = 0;
    for dev in online_devices_for(ws_room_peers, local_peer_str) {
        if dev == local_device_id { continue; } // never re-feed the acting device
        if let Some(room) = super::crypto_handler::ws_room_for_peer(ws_room_peers, &dev) {
            let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendDirect {
                room_code: room,
                target_peer: dev.clone(),
                data: data.clone(),
                quiet: false,
            });
            sent += 1;
        }
    }
    sent
}

/// Carry a `CrdtOpBroadcast` to every member device and to our own online siblings
/// inside Olm: the path that does not depend on anyone's MLS epoch, and the author's
/// guarantee, since no receiver forwards an op on over the relay.
///
/// The WebRTC mesh gets it too when the server's overlay has live data channels; it is
/// a faster path, never the only one (`reports/shipped/relay-and-sync/LARGE_SERVER_SCALING_2026.md`),
/// and never one for an op that `carries_secret`. Such an op reaches only the members
/// [`ServerState::may_hand`] lets take it (HOL-SEC-234).
#[allow(clippy::too_many_arguments)]
fn broadcast_crdt_op_to_members(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    state: &ServerState,
    local_peer_str: &str,
    local_device_id: &str,
    op: &crate::crdt::operations::CrdtOp,
    op_json: &str,
) {
    super::gossip_relay::prune_overlay(gossip_overlays, event_tx, state);
    super::gossip_relay::flood_crdt_op(gossip_overlays, event_tx, state, op, op_json, None);
    let msg = HavenMessage::CrdtOpBroadcast { server_id: state.server_id.clone(), op_json: op_json.to_string() };
    carry_to_members(ws_cmd_tx, ws_room_peers, state, local_peer_str, op, &msg);
    super::olm_lane::carry_to_own_siblings(
        ws_cmd_tx, ws_room_peers, local_peer_str, local_device_id, &msg, super::olm_lane::NoSession::Queue,
    );
}

/// Multi-device: all MLS-credential ids belonging to one identity, the master plus
/// every known device id. Used to remove EVERY leaf of a kicked or banned human in
/// one commit, since a leaf may be an offline device.
fn identity_credential_ids(master: &str) -> Vec<String> {
    let m = super::resolver::resolve(master); // normalize if a device id slipped in
    let mut ids = super::resolver::devices_for(&m);
    ids.push(m);
    ids
}

// ── Shared authoring / broadcast plumbing ─────────────────────────────
//
// Nearly every handler in this file authors one CRDT op and pushes it out the
// same way; the helpers below hold that shape ONCE.

/// Emit the standard permission-denied `Error` event. Returns `true` so
/// handlers can `return deny(...).await` straight out.
async fn deny(event_tx: &EventTx, message: &str) -> bool {
    let _ = event_tx.send(NetworkEvent::Error {
        message: message.to_string(),
    }).await;
    true
}

/// Author one CRDT op: create, judge by the SAME rule every receiver runs
/// (`op_allowed`), apply locally, persist (op log + snapshot). `None` = our own
/// rules refuse it, and nothing was applied or stored.
fn author_op(
    state: &mut ServerState,
    crdt_store: &CrdtStore,
    server_id: &str,
    payload: CrdtPayload,
) -> Option<crate::crdt::operations::CrdtOp> {
    let op = state.author_checked(payload)?;
    crdt_store.insert_op(op.clone());
    crdt_store.save_state_snapshot(server_id.to_string(), state);
    Some(op)
}

/// Broadcast an authored op MLS-first, then ALWAYS also as the Olm-carried
/// `CrdtOpBroadcast` twin (idempotent: op_log dedups and receivers re-validate). A
/// receiver at a skewed epoch drops the MLS copy silently with no recovery.
#[allow(clippy::too_many_arguments)]
pub(crate) fn broadcast_op_mls_first(
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    state: &ServerState,
    local_peer_str: &str,
    server_id: &str,
    op: &crate::crdt::operations::CrdtOp,
    crypto_store: &CryptoStore,
) {
    let Ok(op_json) = serde_json::to_string(op) else { return };
    let rides_mls = mls.as_ref().is_some_and(|m| m.has_group(server_id) && (!op.payload.carries_secret() || secret_may_ride_mls(m, server_id, state)));
    if rides_mls {
        #[cfg(test)]
        super::lock_keeper::note_door_send(server_id, &op.payload, mls.as_ref().map(|m| m.group_members(server_id)).unwrap_or_default());
        let envelope = MessageEnvelope::CrdtOp { sid: server_id.to_string(), op_json: op_json.clone() };
        match send_mls_broadcast(mls.as_mut().unwrap(), ws_cmd_tx, server_id, &envelope, crypto_store, Some(state)) {
            Err(e) => {
                hollow_log!("[HOLLOW-MLS] CrdtOp broadcast failed, the Olm twin still goes: {e}");
            }
            #[cfg(test)]
            Ok(()) if op.payload.carries_secret() => note_secret_send(server_id, mls.as_ref().map(|m| m.group_members(server_id)).unwrap_or_default()),
            Ok(()) => {}
        }
    }
    // The room peer lists never hold this device, so skipping it needs no device id.
    broadcast_crdt_op_to_members(ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, "", op, &op_json);
}

/// The leaves of every group a secret (`carries_secret`) went out under, per server.
#[cfg(test)]
static SECRET_SENDS: std::sync::Mutex<Vec<(String, Vec<String>)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
fn note_secret_send(server_id: &str, leaves: Vec<String>) {
    SECRET_SENDS.lock().unwrap_or_else(|p| p.into_inner()).push((server_id.to_string(), leaves));
}

/// How many secret sends were noted so far: a mark for [`secret_reached_leaf_since`].
#[cfg(test)]
pub(crate) fn secret_sends_mark() -> usize {
    SECRET_SENDS.lock().unwrap_or_else(|p| p.into_inner()).len()
}

/// Whether a secret of `server_id` went out over MLS, since `mark`, under a tree listing `leaf`.
#[cfg(test)]
pub(crate) fn secret_reached_leaf_since(mark: usize, server_id: &str, leaf: &str) -> bool {
    SECRET_SENDS.lock().unwrap_or_else(|p| p.into_inner()).iter().skip(mark).any(|(s, leaves)| s == server_id && leaves.iter().any(|l| l == leaf))
}

/// HOL-SEC-234: a secret rides MLS only while every leaf of the group (ours too) is bound, no
/// roster refuses it, and its master holds a seat in the FOLD and may take secrets
/// (`takes_secrets`). `seats_only_members` also counts a seat a recovery hold keeps, and
/// during a part A hold the fold itself still seats the members a settling may drop; the
/// Olm twin reaches the members that may take it meanwhile.
fn secret_may_ride_mls(mls: &MlsManager, server_id: &str, state: &ServerState) -> bool {
    mls.group_leaves(server_id).iter().all(|leaf| {
        leaf.bound().is_some_and(|l| {
            !super::mls_authority::refused(l) && state.members.contains_key(&l.master) && !state.is_banned(&l.master) && state.takes_secrets(&l.master)
        })
    })
}

/// Carry an op with no MLS copy to all members AND to our OWN online sibling
/// devices (the master-keyed member broadcast skips our identity, so without the
/// fan our other devices only converge on restart / next sync).
#[allow(clippy::too_many_arguments)]
fn broadcast_op_with_fan(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    state: &ServerState,
    local_peer_str: &str,
    local_device_id: &str,
    op: &crate::crdt::operations::CrdtOp,
) {
    let Ok(op_json) = serde_json::to_string(op) else { return };
    broadcast_crdt_op_to_members(ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, local_device_id, op, &op_json);
}

/// Permission gate for [`author_broadcast_op`], evaluated against the acting
/// (local) peer inside the server-state borrow.
enum OpGate<'a> {
    /// `state.has_permission(local, bits)`.
    Perm(u32),
    /// `state.can_mute(local, target)`.
    CanMute(&'a str),
    /// MANAGE_ROLES and the actor outranks the named target role.
    ManageRolesOutranking(&'a str),
    /// The target is the local peer itself, or fall back to `Perm(bits)`.
    SelfOrPerm(&'a str, u32),
    /// `state.setting_change_allowed(local, key, value)`, the ingest rule.
    Setting(&'a str, &'a str),
    /// The local peer is the server's owner.
    Owner,
    /// No gate (e.g. changing our own storage pledge).
    Always,
}

fn gate_allows(state: &ServerState, local_peer: &str, gate: &OpGate<'_>) -> bool {
    use crate::crdt::operations::MemberRole;
    match gate {
        OpGate::Perm(bits) => state.has_permission(local_peer, *bits),
        OpGate::CanMute(target) => state.can_mute(local_peer, target),
        OpGate::ManageRolesOutranking(role_name) => {
            let target = MemberRole::from_str(role_name);
            state.has_permission(local_peer, Permission::MANAGE_ROLES)
                && state.get_role(local_peer).outranks(&target)
        }
        OpGate::SelfOrPerm(target, bits) => {
            *target == local_peer || state.has_permission(local_peer, *bits)
        }
        OpGate::Setting(key, value) => state.setting_change_allowed(local_peer, key, value),
        OpGate::Owner => state.current_owner().as_deref() == Some(local_peer),
        OpGate::Always => true,
    }
}

/// How [`author_broadcast_op`] pushes the authored op out, carrying exactly
/// the state that route needs.
enum OpBroadcast<'a> {
    /// MLS broadcast when the server group exists, plus the Olm twin.
    MlsFirst { mls: &'a mut Option<MlsManager>, crypto_store: &'a CryptoStore },
    /// Olm only (no MLS copy) + own-sibling fan.
    WithFan { local_device_id: &'a str },
}

/// Shared driver for locally-authored server CRDT ops: permission gate, author
/// (create, apply, persist), emit the prebuilt UI event, broadcast.
///
/// `denied_msg` = the user-facing `Error` on a failed gate (`None` = silent deny).
/// Returns `true` when the gate denied, so callers `continue`.
#[allow(clippy::too_many_arguments)]
async fn author_broadcast_op(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: &str,
    gate: OpGate<'_>,
    denied_msg: Option<&str>,
    payload: CrdtPayload,
    log_label: &str,
    event: NetworkEvent,
    broadcast: OpBroadcast<'_>,
    crdt_store: &CrdtStore,
) -> bool {
    let Some(state) = server_states.get_mut(server_id) else { return false };
    if !gate_allows(state, local_peer_str, &gate) {
        hollow_log!("[HOLLOW-CRDT] Permission denied: {log_label} in {server_id}");
        if let Some(msg) = denied_msg {
            return deny(event_tx, msg).await;
        }
        return true;
    }
    hollow_log!("[HOLLOW-CRDT] {log_label} in {server_id}");
    let Some(op) = author_op(state, crdt_store, server_id, payload) else {
        return match denied_msg {
            Some(msg) => deny(event_tx, msg).await,
            None => true,
        };
    };
    let _ = event_tx.send(event).await;
    match broadcast {
        OpBroadcast::MlsFirst { mls, crypto_store } => broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store,
        ),
        OpBroadcast::WithFan { local_device_id } => broadcast_op_with_fan(
            ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, local_device_id, &op,
        ),
    }
    false
}

// ── Owner checkpoints (design E) ─────────────────────────────────────

/// Author every checkpoint we owe as an owner: once per existing server to move it
/// onto the fold, and a compaction one when an anchored log grows long. Broadcast
/// like any op; members rebase on it and drop the rows it overwrote.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn author_due_checkpoints(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    crdt_resync: &super::crdt_resync::CrdtResync,
) {
    let now = crate::crdt::hlc::wall_clock_ms();
    for s in server_states.values_mut().filter(|s| !s.refold_answers.is_empty()) {
        if s.settle_refold_answers() {
            keep_refold_answers(crdt_store, s);
        }
    }
    let due: Vec<String> = server_states
        .iter()
        .filter(|(id, s)| {
            s.checkpoint_due(local_peer_str, now)
                && !crdt_resync.witness.is_restoring(id)
                && s.checkpoint_witnessed(local_peer_str, &crdt_resync.op_sync.witnesses(id))
        })
        .map(|(id, _)| id.clone())
        .collect();
    for server_id in due {
        let legacy = server_states.get(&server_id)
            .is_some_and(|s| s.anchor() == crate::crdt::server_state::Anchor::Legacy);
        let past_authors: Vec<String> = if legacy {
            let mut authors: Vec<String> = crdt_store.channel_authors(server_id.clone()).await
                .iter()
                .map(|a| super::resolver::resolve(a))
                .collect();
            authors.sort();
            authors.dedup();
            authors
        } else {
            Vec::new()
        };
        let Some(state) = server_states.get_mut(&server_id) else { continue };
        let refolded_before = state.base.as_ref().map(|b| b.state.cp_refolded.clone()).unwrap_or_default();
        let Some((op, ingested)) = state.author_due_checkpoint(local_peer_str, &past_authors, now) else {
            hollow_log!("[HOLLOW-CRDT] Could not checkpoint {server_id}; next try in an hour");
            if state.checkpoint_overflows(local_peer_str, &past_authors, now)
                && super::join_verdict::owner_notice_due("checkpoint_too_large", &server_id, now)
            {
                let _ = event_tx.send(NetworkEvent::CheckpointTooLarge { server_id: server_id.clone() }).await;
            }
            continue;
        };
        let refolded = state.base.as_ref().is_some_and(|b| b.state.cp_refolded != refolded_before);
        hollow_log!("[HOLLOW-CRDT] Checkpointed {server_id} ({} ops kept)", state.op_log.len());
        crdt_store.persist(ingested.delta(&server_id));
        crdt_store.save_state_snapshot(server_id.clone(), state);
        broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
        );
        if refolded {
            let _ = event_tx.send(NetworkEvent::ServerUpdated { server_id: server_id.clone() }).await;
        }
    }
}

/// Store the owner's re-fold answers a checkpoint does not carry yet (section 8.3,
/// "Confirm"), so a restart before the next checkpoint keeps them.
pub(crate) fn keep_refold_answers(crdt_store: &CrdtStore, state: &ServerState) {
    let key = crate::crdt::refold_write::ANSWERS_BLOB.to_string();
    match state.refold_answers_json() {
        Some(json) => crdt_store.save_blob(state.server_id.clone(), key, json),
        None => crdt_store.delete_blob(state.server_id.clone(), key),
    }
}

/// Writer rule a counts only digest rounds WE asked: where our checkpoint is due and not
/// yet witnessed, ask the online members a round of our own.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_checkpoint_witnesses(
    server_states: &ServerStates,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    frame_budget: &mut super::frame_budget::FrameBudget,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    local_peer_str: &str,
    device_peer_id: &str,
    now: std::time::Instant,
) {
    let now_ms = crate::crdt::hlc::wall_clock_ms();
    for (sid, state) in server_states {
        if !state.checkpoint_due(local_peer_str, now_ms)
            || state.checkpoint_witnessed(local_peer_str, &crdt_resync.op_sync.witnesses(sid))
        {
            continue;
        }
        for device in crdt_resync.op_sync.witness_round(state, ws_room_peers.get(sid), local_peer_str, now) {
            let ask = crdt_resync.sync_ask(state, &device, None, None);
            super::frame_budget::pace_carried(frame_budget, ws_cmd_tx, device_peer_id, &device, &ask);
        }
    }
}

/// Set a join key on every live server we own that has none: one founded before
/// 0.12, or one whose key never reached this device. Without it no invite can be
/// made and no one can ask to join.
#[allow(clippy::too_many_arguments)]
pub(crate) fn author_missing_join_keys(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_peer_id: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    caught_up: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
) {
    let missing: Vec<String> = server_states
        .iter()
        .filter(|(_, s)| !s.is_deleted() && s.join_secret().is_none() && s.current_owner().as_deref() == Some(local_peer_str))
        .map(|(id, _)| id.clone())
        .filter(|id| {
            sets_missing_join_key(id, caught_up, pending_server_joins, crdt_resync, server_states, ws_room_peers, local_peer_str, device_peer_id)
        })
        .collect();
    for server_id in missing {
        let Some(state) = server_states.get_mut(&server_id) else { continue };
        let Some(secret) = super::sealed_box::new_secret() else { continue };
        let secret = crate::crdt::operations::JoinSecret(hex::encode(secret.as_slice()));
        let Some(op) = author_op(state, crdt_store, &server_id, CrdtPayload::JoinKeySet { secret }) else {
            continue;
        };
        hollow_log!("[HOLLOW-CRDT] Set the join key of {server_id}");
        broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
        );
    }
}

/// Name the home relay (`home_relay`) of every live server we own that has none: the
/// relay we dial, by the same device and moment that sets a missing join key.
#[allow(clippy::too_many_arguments)]
pub(crate) fn author_home_relays(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_peer_id: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    caught_up: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
) {
    let due: Vec<(String, String)> = server_states
        .iter()
        .filter(|(_, s)| !s.is_deleted() && s.current_owner().as_deref() == Some(local_peer_str))
        .filter_map(|(id, s)| super::home_relay::missing_home(s).map(|home| (id.clone(), home)))
        .filter(|(id, _)| {
            sets_missing_join_key(id, caught_up, pending_server_joins, crdt_resync, server_states, ws_room_peers, local_peer_str, device_peer_id)
        })
        .collect();
    for (server_id, home) in due {
        let Some(state) = server_states.get_mut(&server_id) else { continue };
        let payload = CrdtPayload::ServerSettingChanged { key: crate::crdt::server_state::HOME_RELAY_KEY.to_string(), value: home.clone() };
        let Some(op) = author_op(state, crdt_store, &server_id, payload) else { continue };
        hollow_log!("[HOLLOW-CRDT] {server_id} lives on {home}");
        broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
        );
    }
}

/// Harness: owners whose devices never set a missing join key, so a test sees which key
/// the settling's own key rule leaves.
#[cfg(test)]
pub(crate) static MISSING_KEY_OFF: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Whether this device sets a server's missing join key now. A second key is an invite
/// reset, so only a device that knows none exists sets one ([`our_caught_up_device`]).
#[allow(clippy::too_many_arguments)]
fn sets_missing_join_key(
    server_id: &str,
    join_hold: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
    server_states: &ServerStates,
    ws_room_peers: &WsRoomPeers,
    local_master: &str,
    local_device: &str,
) -> bool {
    #[cfg(test)]
    if MISSING_KEY_OFF.lock().unwrap_or_else(|e| e.into_inner()).contains(local_master) {
        return false;
    }
    our_caught_up_device(server_id, join_hold, pending_server_joins, crdt_resync, server_states, ws_room_peers, local_master, local_device)
}

/// Whether this device is the one of ours that writes a once-only fix to a server now:
/// the lowest of our devices the relay shows us in the room, with no join or whole-log
/// fetch under way, once this connection's catch-up there finished or no other member is
/// there. Never while we are away: the relay hides us from our siblings too, so an
/// on-screen higher one also thinks it is the lowest.
#[allow(clippy::too_many_arguments)]
pub(crate) fn our_caught_up_device(
    server_id: &str,
    join_hold: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
    server_states: &ServerStates,
    ws_room_peers: &WsRoomPeers,
    local_master: &str,
    local_device: &str,
) -> bool {
    let lower_sibling = ws_room_peers.get(server_id).is_some_and(|peers| {
        peers.iter().any(|d| {
            d.as_str() < local_device && super::resolver::is_device_of(d, local_master) && !super::resolver::is_revoked(d)
        })
    });
    !lower_sibling && caught_up_on_screen(server_id, join_hold, pending_server_joins, crdt_resync, server_states, ws_room_peers, local_device)
}

/// Whether this app is on screen and caught up in `server_id`.
pub(crate) fn caught_up_on_screen(
    server_id: &str,
    join_hold: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
    server_states: &ServerStates,
    ws_room_peers: &WsRoomPeers,
    local_device: &str,
) -> bool {
    if super::ws_client::backgrounded() || pending_server_joins.contains_key(server_id) || crdt_resync.whole_log_due(server_id) {
        return false;
    }
    let others: Vec<String> = super::join_hold::visible_members(server_id, server_states, ws_room_peers)
        .into_iter()
        .filter(|d| d != local_device)
        .collect();
    join_hold.caught_up(server_id, &others)
}

/// Harness: identities whose devices never close a channel 0.14 members serve as public.
#[cfg(test)]
pub(crate) static PUBLIC_CLOSE_OFF: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

/// Public closes our own rules refused, each retried after a delay that doubles, so a
/// refusal costs a signature and a log line now and then, not every tick.
#[derive(Default)]
pub(crate) struct PublicCloseBackoff(HashMap<(String, String), (u64, u64)>);

impl PublicCloseBackoff {
    const FIRST_MS: u64 = 30_000;
    const MAX_MS: u64 = 60 * 60 * 1000;

    fn ready(&self, server_id: &str, channel_id: &str, now_ms: u64) -> bool {
        self.0.get(&(server_id.to_string(), channel_id.to_string())).is_none_or(|(at, _)| now_ms >= *at)
    }

    fn refused(&mut self, server_id: &str, channel_id: &str, now_ms: u64) {
        let e = self.0.entry((server_id.to_string(), channel_id.to_string())).or_insert((0, 0));
        e.1 = if e.1 == 0 { Self::FIRST_MS } else { e.1.saturating_mul(2).min(Self::MAX_MS) };
        e.0 = now_ms.saturating_add(e.1);
    }

    fn closed(&mut self, server_id: &str, channel_id: &str) {
        self.0.remove(&(server_id.to_string(), channel_id.to_string()));
    }

    /// Run `author` unless a refusal still waits out its delay, and note how it went.
    fn attempt<T>(&mut self, server_id: &str, channel_id: &str, now_ms: u64, author: impl FnOnce() -> Option<T>) -> Option<T> {
        if !self.ready(server_id, channel_id, now_ms) {
            return None;
        }
        let out = author();
        if out.is_some() {
            self.closed(server_id, channel_id);
        } else {
            self.refused(server_id, channel_id, now_ms);
        }
        out
    }

    /// Only channels still named in servers we hold keep an entry.
    fn keep_named(&mut self, named: &[(String, Vec<String>)]) {
        self.0.retain(|(s, c), _| named.iter().any(|(id, chs)| id == s && chs.contains(c)));
    }
}

/// Public channels are removed, but a 0.14 member keeps serving a channel its fold holds
/// as public to guests in the clear, new members' posts and files included. Close each
/// such channel with the op 0.14 replicas apply: every identity that may manage the
/// server's channels writes it through its one caught-up on-screen device, with no
/// election, since the first by standing may be on 0.14 and never write it. The close
/// folded here is the stamp: once per identity per opening it answers.
#[allow(clippy::too_many_arguments)]
pub(crate) fn author_public_closes(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_peer_id: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    caught_up: &super::join_hold::JoinHold,
    pending_server_joins: &HashMap<String, PendingJoin>,
    crdt_resync: &super::crdt_resync::CrdtResync,
    backoff: &mut PublicCloseBackoff,
) {
    #[cfg(test)]
    if PUBLIC_CLOSE_OFF.lock().unwrap_or_else(|e| e.into_inner()).contains(local_peer_str) {
        return;
    }
    let now = crate::crdt::hlc::wall_clock_ms();
    let our_device = |id: &str| {
        our_caught_up_device(id, caught_up, pending_server_joins, crdt_resync, server_states, ws_room_peers, local_peer_str, device_peer_id)
    };
    let named = public_closes_named(server_states, local_peer_str, our_device);
    backoff.keep_named(&named);
    for (server_id, channels) in named {
        let Some(state) = server_states.get_mut(&server_id) else { continue };
        for channel_id in channels {
            let payload = CrdtPayload::ChannelPublicChanged { channel_id: channel_id.clone(), is_public: false };
            let Some(op) = backoff.attempt(&server_id, &channel_id, now, || author_op(state, crdt_store, &server_id, payload)) else {
                continue;
            };
            hollow_log!("[HOLLOW-CRDT] Closed {server_id}/{channel_id}, which 0.14 members still served as public");
            broadcast_op_mls_first(
                mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
            );
        }
    }
}

/// The servers whose named channels this device closes now: we may manage their channels
/// and `our_device` says this is our device that writes there. Naming scans the held
/// log, so it runs only for servers both filters pass.
fn public_closes_named(
    server_states: &ServerStates,
    local_master: &str,
    our_device: impl Fn(&str) -> bool,
) -> Vec<(String, Vec<String>)> {
    server_states
        .iter()
        .filter(|(id, s)| {
            !s.is_deleted() && !super::conference::is_conference_sid(id) && s.has_permission(local_master, Permission::MANAGE_CHANNELS)
        })
        .filter(|(id, _)| our_device(id))
        .map(|(id, s)| (id.clone(), s.channels_old_clients_serve()))
        .filter(|(_, channels)| !channels.is_empty())
        .collect()
}

// ── Shared member-removal plumbing (kick / ban / leave) ───────────────

/// Every OTHER member (master-keyed), collected BEFORE `apply_op` removes the
/// target from `state.members`.
fn other_member_targets(state: &ServerState, local_peer: &str) -> Vec<String> {
    state.members.keys().filter(|m| m.as_str() != local_peer).cloned().collect()
}

/// Fan a member-removal CRDT op to the remaining members (collected before the
/// removal applied) and to our OWN online siblings, which the master-keyed member
/// list excludes. `skip` = the removed identity, which gets the op inside a
/// `MemberKickBroadcast` instead ([`carry_kick_notice`]).
#[allow(clippy::too_many_arguments)]
fn broadcast_removal_op(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    targets: &[String],
    skip: Option<&str>,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: &str,
    op: &crate::crdt::operations::CrdtOp,
) {
    let Ok(op_json) = serde_json::to_string(op) else { return };
    let msg = HavenMessage::CrdtOpBroadcast { server_id: server_id.to_string(), op_json };
    let Some(json) = super::olm_lane::carried_json(&msg) else { return };
    super::olm_lane::carry_to_identities(
        ws_cmd_tx, ws_room_peers, targets.iter().filter(|m| skip != Some(m.as_str())),
        local_peer_str, &json, super::olm_lane::NoSession::Queue,
    );
    // A removal drops the server on our own devices at once, the hidden ones included.
    super::olm_lane::carry_to_every_own_device(ws_cmd_tx, ws_room_peers, local_peer_str, local_device_id, &msg);
}

/// Tell every online device of the removed `identity` with the removal op itself:
/// a device leaves only once its own fold drops it, never on a bare notice.
fn carry_kick_notice(
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    server_id: &str,
    identity: &str,
    op: &crate::crdt::operations::CrdtOp,
) {
    let Ok(op_json) = serde_json::to_string(op) else { return };
    let msg = HavenMessage::MemberKickBroadcast { server_id: server_id.to_string(), op_json };
    if let Some(json) = super::olm_lane::carried_json(&msg) {
        super::olm_lane::carry_to_identity(ws_cmd_tx, ws_room_peers, identity, &json, super::olm_lane::NoSession::Queue);
    }
}

/// Remove EVERY MLS leaf of `identity` from the server group (epoch rotation for
/// forward secrecy) and broadcast the commit: ONE room broadcast replaces the
/// per-identity fan-out and the sibling fan. A kicked identity's devices receive
/// it but cannot rejoin, because the MlsKeyPackage non-member check rejects their
/// re-bootstrap. Kick and ban pass `emit_epoch_event` for SFrame rotation;
/// self-removal on leave passes `drop_group_on_err`.
#[allow(clippy::too_many_arguments)]
async fn mls_remove_identity_and_broadcast(
    mls_mgr: &mut MlsManager,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    crypto_store: &CryptoStore,
    server_id: &str,
    identity: &str,
    emit_epoch_event: bool,
    drop_group_on_err: bool,
    rate_exempt: bool,
    log_ok: &str,
) {
    if !mls_mgr.has_group(server_id) { return; }
    let id_set = identity_credential_ids(identity);
    let owned: Vec<&str> = id_set.iter().map(|s| s.as_str()).collect();
    match mls_mgr.remove_identity_leaves_as(server_id, &owned, rate_exempt) {
        Ok(commit_bytes) => match mls_mgr.merge_pending_commit(server_id) {
            Ok(()) => {
                persist_mls_state(mls_mgr, crypto_store);
                if emit_epoch_event {
                    if let Ok(sframe_key) = mls_mgr.export_secret(server_id, "sframe", b"", 32) {
                        let epoch = mls_mgr.epoch(server_id).unwrap_or(0);
                        let _ = event_tx.send(NetworkEvent::MlsEpochChanged {
                            server_id: server_id.to_string(), epoch, sframe_key,
                            channel_id: None,
                        }).await;
                    }
                }
                let commit_b64 = base64::engine::general_purpose::STANDARD.encode(&commit_bytes);
                let commit_epoch = mls_mgr.epoch(server_id).ok();
                crate::node::crypto_handler::broadcast_mls_commit(
                    mls_mgr, ws_cmd_tx, server_id, None, commit_b64,
                    commit_epoch,
                );
                hollow_log!("[HOLLOW-MLS] {log_ok}");
            }
            Err(e) => hollow_log!("[HOLLOW-MLS] Failed to merge remove commit: {e}"),
        },
        Err(e) => {
            hollow_log!("[HOLLOW-MLS] Failed to remove identity from MLS group: {e}");
            if drop_group_on_err {
                mls_mgr.remove_group(server_id);
                persist_mls_state(mls_mgr, crypto_store);
            }
        }
    }
}

// ── Shared channel-sync response plumbing ─────────────────────────────

// ── Link previews in backfill (issue #45 follow-up) ──────────────────
//
// A card's thumbnail is tens of kilobytes and a sync page holds up to 200
// messages, so a link-heavy channel could mint a multi-megabyte batch.
//
// The answer is NOT to strip cards past some limit: a stripped card never comes
// back, which is exactly the bug that made previews vanish for anyone offline.
// The PAGE is cut short instead, because pages are already the wire's unit of
// flow control, so a short page costs one round trip and still delivers the card.

/// Link-preview bytes one sync batch may carry before its page is cut short.
pub(crate) const SYNC_PREVIEW_BUDGET_BYTES: usize = 2 * 1_024 * 1_024;

/// Messages a page always carries before the byte budget may end it.
///
/// This floor is what keeps pagination LIVE, and it is not a tuning knob. A
/// requester re-asks from its own watermark and two of the three watermark
/// queries are INCLUSIVE, so the first rows of every later page are rows it
/// already has. Cut a page short enough and it contains nothing but that overlap:
/// the watermark never moves and the identical page comes back forever. This many
/// messages means a stall needs ~50 sitting exactly on their sender's watermark.
const MIN_ITEMS_BEFORE_TRUNCATION: usize = 50;

/// A packed sync page: the items, plus whether the preview budget ended it
/// early. `truncated` MUST reach the responder's `has_more`, or the messages
/// left behind wait for whatever triggers the next sync.
pub(crate) struct SyncPage<T> {
    pub items: Vec<T>,
    pub truncated: bool,
}

/// Spends [`SYNC_PREVIEW_BUDGET_BYTES`] across one batch.
pub(crate) struct PreviewBudget {
    remaining: usize,
}

impl PreviewBudget {
    pub(crate) fn new() -> Self {
        Self { remaining: SYNC_PREVIEW_BUDGET_BYTES }
    }

    /// Charge one preview to the budget. `false` = it does not fit, and the caller
    /// must END the page there rather than pack the message card-less. Below
    /// [`MIN_ITEMS_BEFORE_TRUNCATION`] the answer is always yes, which is what
    /// guarantees the page outruns the requester's inclusive watermark.
    pub(crate) fn fits(&mut self, lp: &LinkPreviewRef, packed: usize) -> bool {
        let cost = preview_wire_cost(lp);
        if packed < MIN_ITEMS_BEFORE_TRUNCATION {
            self.remaining = self.remaining.saturating_sub(cost);
            return true;
        }
        match self.remaining.checked_sub(cost) {
            Some(left) => {
                self.remaining = left;
                true
            }
            None => false,
        }
    }
}

/// Rough serialized size of a preview. The thumbnail dominates by orders of
/// magnitude; the text fields are capped at 200/400 chars by the fetcher.
fn preview_wire_cost(lp: &LinkPreviewRef) -> usize {
    lp.thumb_webp_b64.as_ref().map_or(0, String::len)
        + lp.url.len()
        + lp.title.len()
        + lp.description.len()
        + lp.domain.len()
        + lp.site_name.len()
}

/// JSON one sync page may carry. An Olm answer travels as base64 (4/3), so this is a
/// 32 MiB frame: half the relay's 64 MiB `maxPayloadLength`, with room for the Olm,
/// carry and seal wrappers (a few hundred bytes) many times over. Only planted heavy
/// rows reach it: an honest page of 200 posts is ~100 KiB, of cards ~12 MiB.
pub(crate) const SYNC_PAGE_WIRE_BYTES: usize = 24 * 1024 * 1024;

/// What a page's envelope adds around its items (ids, counts, flags).
const PAGE_ENVELOPE_SLACK: usize = 4 * 1024;

/// Serialized length of `value`, counted without building the string.
pub(crate) fn json_len<T: serde::Serialize + ?Sized>(value: &T) -> usize {
    struct Count(usize);
    impl std::io::Write for Count {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            self.0 += buf.len();
            Ok(buf.len())
        }
        fn flush(&mut self) -> std::io::Result<()> {
            Ok(())
        }
    }
    let mut count = Count(0);
    let _ = serde_json::to_writer(&mut count, value);
    count.0
}

/// An item of a sync page: the reactions are the one part that may be left behind.
pub(crate) trait PageItem: serde::Serialize {
    fn reactions_mut(&mut self) -> &mut Vec<SyncReactionItem>;
    /// Signature checks the receiver spends on it (HOL-SEC-255).
    fn checks(&self) -> usize;
}

impl PageItem for SyncMessageItem {
    fn reactions_mut(&mut self) -> &mut Vec<SyncReactionItem> {
        &mut self.reactions
    }
    fn checks(&self) -> usize {
        item_checks(self)
    }
}

impl PageItem for DmSyncItem {
    fn reactions_mut(&mut self) -> &mut Vec<SyncReactionItem> {
        &mut self.reactions
    }
    fn checks(&self) -> usize {
        1 + self.reactions.len() + self.unreacts.len()
    }
}

/// Cut a packed page (items in wire order) to `budget` bytes of JSON and to the
/// receiver's [`PAGE_VERIFY_BUDGET`] checks, keeping the end the page's next ask does not
/// reach again: the oldest items, or the newest when `keep_newest` (the receiver spends
/// its budget in that same order, so an honest page is never cut there). The kept end's
/// first item always rides, so every page moves its walk on; when that one item alone
/// passes a budget its reactions are cut to fit (every row reached the store under the
/// body and card caps, so only reactions grow a row that far). True when an item was
/// left out.
pub(crate) fn fit_page<T: PageItem>(items: &mut Vec<T>, budget: usize, keep_newest: bool) -> bool {
    let n = items.len();
    let mut used = PAGE_ENVELOPE_SLACK;
    let mut checks = 0;
    let mut kept = 0;
    while kept < n {
        let i = if keep_newest { n - 1 - kept } else { kept };
        let len = json_len(&items[i]) + 1;
        let cost = items[i].checks();
        if used + len > budget || checks + cost > PAGE_VERIFY_BUDGET {
            if kept == 0 {
                trim_reactions(&mut items[i], budget.saturating_sub(used));
                let room = PAGE_VERIFY_BUDGET.saturating_sub(items[i].checks() - items[i].reactions_mut().len());
                items[i].reactions_mut().truncate(room);
                kept = 1;
            }
            break;
        }
        used += len;
        checks += cost;
        kept += 1;
    }
    if kept == n {
        return false;
    }
    hollow_log!("[HOLLOW-SYNC] Page past {budget} bytes after {kept} of {n} item(s): cutting it short (has_more)");
    if keep_newest {
        items.drain(..n - kept);
    } else {
        items.truncate(kept);
    }
    true
}

/// Keep the reactions (stored order) that fit `room` bytes with the rest of the item.
fn trim_reactions<T: PageItem>(item: &mut T, room: usize) {
    let reactions = std::mem::take(item.reactions_mut());
    let total = reactions.len();
    let mut used = json_len(&*item) + 16;
    for r in reactions {
        let len = json_len(&r) + 1;
        if used + len > room {
            break;
        }
        used += len;
        item.reactions_mut().push(r);
    }
    hollow_log!("[HOLLOW-SYNC] A lone item passed the page budget: {} of {total} reaction(s) ride", item.reactions_mut().len());
}

/// Which rows of a page (oldest first) the preview budget lets through, and whether it
/// cut any: spent from the oldest row, or from the newest when `keep_newest`, keeping
/// that end.
fn preview_cut(
    messages: &[crate::storage::messages::StoredChannelMessage],
    keep_newest: bool,
) -> (std::ops::Range<usize>, bool) {
    let n = messages.len();
    let mut budget = PreviewBudget::new();
    let order: Box<dyn Iterator<Item = usize>> = if keep_newest { Box::new((0..n).rev()) } else { Box::new(0..n) };
    for (packed, i) in order.enumerate() {
        let Some(lp) = &messages[i].link_preview else { continue };
        if budget.fits(lp, packed) {
            continue;
        }
        hollow_log!("[HOLLOW-SYNC] Preview budget spent after {packed} item(s) — cutting the page short (has_more)");
        return (if keep_newest { i + 1..n } else { 0..i }, true);
    }
    (0..n, false)
}

/// Pack stored channel messages into wire `SyncMessageItem`s, joining in each
/// message's reactions and file metadata via two batch queries, and cut the page to
/// its preview and wire budgets. Shared by every channel-sync responder.
pub(crate) fn channel_sync_items(
    store: &crate::storage::MessageStore,
    messages: &[crate::storage::messages::StoredChannelMessage],
) -> SyncPage<SyncMessageItem> {
    channel_page_items(store, messages, false)
}

/// [`channel_sync_items`], keeping the newest rows when `keep_newest` (a page whose next
/// ask is below it).
fn channel_page_items(
    store: &crate::storage::MessageStore,
    messages: &[crate::storage::messages::StoredChannelMessage],
    keep_newest: bool,
) -> SyncPage<SyncMessageItem> {
    let (kept, preview_cut_short) = preview_cut(messages, keep_newest);
    let messages = &messages[kept];
    let mut items = channel_items(store, messages);
    let truncated = fit_page(&mut items, SYNC_PAGE_WIRE_BYTES, keep_newest) || preview_cut_short;
    SyncPage { items, truncated }
}

/// Wire items for stored channel rows, every one of them, with their reactions, file
/// metadata and proofs.
pub(crate) fn channel_items(
    store: &crate::storage::MessageStore,
    messages: &[crate::storage::messages::StoredChannelMessage],
) -> Vec<SyncMessageItem> {
    let msg_ids: Vec<String> = messages.iter().filter_map(|m| m.message_id.clone()).collect();
    let reactions_map = store.load_reactions_for_sync(&msg_ids).unwrap_or_default();
    let mut unreacts_map = store.load_unreacts_for_sync(&msg_ids).unwrap_or_default();
    let file_ids: Vec<&str> = messages.iter().filter_map(|m| m.file_id.as_deref()).collect();
    let file_meta_map = store.get_file_metadata_batch(&file_ids).unwrap_or_default();
    let mids: Vec<&str> = msg_ids.iter().map(String::as_str).collect();
    let proofs = store.channel_post_proofs(&mids);

    // The page is cut where a card no longer fits, never packed with the card dropped
    // (see the budget note above).
    let mut items: Vec<SyncMessageItem> = Vec::with_capacity(messages.len());
    for m in messages {
        let reactions = m.message_id.as_ref()
            .and_then(|mid| reactions_map.get(mid))
            .map(|rs| rs.iter().map(|(e, p, ts, sig, pk)| SyncReactionItem {
                e: e.clone(), p: p.clone(), ts: *ts, sig: sig.clone(), pk: pk.clone(), dev: None,
            }).collect())
            .unwrap_or_default();
        let file_meta = m.file_id.as_ref().and_then(|fid| {
            file_meta_map.get(fid.as_str()).map(|f| SyncFileMetaItem::from_stored(f, f.sender_id.clone()))
        });
        // Deletion proof rides with the hidden flag (REJECT-ABSENT on apply).
        let (hidden_at, hidden_sig, hidden_pk) = super::message_ops::deletion_proof_fields(
            store, m.hidden_at, m.message_id.as_deref(),
        );
        items.push(SyncMessageItem {
            s: m.sender_id.clone(),
            t: m.text.clone(),
            ts: m.timestamp,
            sig: m.signature.clone(),
            pk: m.public_key.clone(),
            mid: m.message_id.clone(),
            edited_at: m.edited_at,
            reply_to: m.reply_to_mid.clone(),
            file_id: m.file_id.clone(),
            file_meta,
            hidden_at,
            hidden_sig,
            hidden_pk,
            order_us: m.order_us,
            lp_digest: m.link_preview.as_ref()
                .map(super::crypto_handler::link_preview_digest),
            album: m.album_id.clone(),
            lp: m.link_preview.clone().map(Box::new),
            reactions,
            dev: m.message_id.as_ref().and_then(|mid| proofs.get(mid)).cloned().map(Box::new),
            hidden_dev: None,
            lp_dev: None, blob_pin: m.blob_pin.clone().map(Box::new), msg_ext: m.ext.clone().map(Box::new),
            unreacts: m.message_id.as_ref().and_then(|mid| unreacts_map.remove(mid)).unwrap_or_default(),
        });
    }
    attach_change_proofs(store, &mut items);
    items
}

/// Pack stored DM messages into wire `DmSyncItem`s, joining each message's
/// reactions, removals and file metadata in batch queries, and cut the page to its
/// preview and wire budgets (oldest kept: every DM page's next ask starts at its end).
/// Shared by every DM page: the friend responder's since, gap and change pages and the
/// sibling backfill's.
///
/// Only what belongs to the row's conversation rides it: reactions and removals by its
/// two parties (`local_master` and the row's conversation, review D-T2), the file card
/// filed under that conversation and message (HOL-SEC-251), and no row whose id a
/// channel post holds (HOL-SEC-252).
pub(crate) fn dm_sync_items(
    store: &crate::storage::MessageStore,
    messages: &[crate::storage::messages::StoredMessage],
    local_master: &str,
) -> SyncPage<DmSyncItem> {
    dm_sync_items_for(store, messages, local_master, None)
}

/// [`dm_sync_items`] for one requesting device: a card carries its blob ref only where
/// `blob_ref::serve_for` admits that device.
pub(crate) fn dm_sync_items_for(
    store: &crate::storage::MessageStore,
    messages: &[crate::storage::messages::StoredMessage],
    local_master: &str,
    to_device: Option<&str>,
) -> SyncPage<DmSyncItem> {
    let messages: Vec<&crate::storage::messages::StoredMessage> = messages
        .iter()
        .filter(|m| m.message_id.as_deref().is_none_or(|mid| !store.channel_message_exists(mid)))
        .collect();
    let msg_ids: Vec<String> = messages.iter().filter_map(|m| m.message_id.clone()).collect();
    let reactions_map = store.load_reactions_for_sync(&msg_ids).unwrap_or_default();
    let keyed: Vec<(&str, &str)> = messages
        .iter()
        .filter_map(|m| m.message_id.as_deref().map(|mid| (mid, m.peer_id.as_str())))
        .collect();
    let mut unreacts_map = store.load_dm_unreacts_for_sync(&keyed, local_master).unwrap_or_default();
    let file_ids: Vec<&str> = messages.iter().filter_map(|m| m.file_id.as_deref()).collect();
    let file_meta_map = store.get_file_metadata_batch(&file_ids).unwrap_or_default();

    let mut budget = PreviewBudget::new();
    let mut items: Vec<DmSyncItem> = Vec::with_capacity(messages.len());
    let mut truncated = false;

    for m in messages {
        // Budget spent → END the page (the caller flags `has_more`), never
        // pack a message without the card it was signed with. See
        // `SYNC_PREVIEW_BUDGET_BYTES`.
        if let Some(lp) = &m.link_preview
            && !budget.fits(lp, items.len())
        {
            hollow_log!(
                "[HOLLOW-SYNC] Preview budget spent after {} DM(s) — cutting the page short (has_more)",
                items.len()
            );
            truncated = true;
            break;
        }
        let party = |p: &str| p == m.peer_id || p == local_master;
        let reactions = m.message_id.as_ref()
            .and_then(|mid| reactions_map.get(mid))
            .map(|rs| rs.iter().filter(|(_, p, _, _, _)| party(p)).map(|(e, p, ts, sig, pk)| SyncReactionItem {
                e: e.clone(), p: p.clone(), ts: *ts, sig: sig.clone(), pk: pk.clone(), dev: None,
            }).collect())
            .unwrap_or_default();
        let file_meta = m.file_id.as_ref().and_then(|fid| {
            file_meta_map
                .get(fid.as_str())
                .filter(|f| f.context_type == "dm" && f.context_id == m.peer_id && f.message_id.is_some() && f.message_id == m.message_id)
                .map(|f| {
                    let mut card = SyncFileMetaItem::from_stored(f, f.sender_id.clone());
                    card.blob = to_device.and_then(|d| super::blob_ref::serve_for(store, local_master, f, m, d));
                    card
                })
        });
        // Deletion proof rides with the hidden flag (REJECT-ABSENT on apply).
        let (hidden_at, hidden_sig, hidden_pk) = super::message_ops::deletion_proof_fields(
            store, m.hidden_at, m.message_id.as_deref(),
        );
        items.push(DmSyncItem {
            t: m.text.clone(),
            ts: m.timestamp,
            mine: m.is_mine,
            sig: m.signature.clone(),
            pk: m.public_key.clone(),
            mid: m.message_id.clone(),
            edited_at: m.edited_at,
            reply_to: m.reply_to_mid.clone(),
            file_id: m.file_id.clone(),
            file_meta,
            hidden_at,
            hidden_sig,
            hidden_pk,
            order_us: m.order_us,
            lp_digest: m.link_preview.as_ref().map(super::crypto_handler::link_preview_digest),
            album: m.album_id.clone(),
            lp: m.link_preview.clone().map(Box::new),
            reactions, blob_pin: m.blob_pin.clone().map(Box::new), msg_ext: m.ext.clone().map(Box::new),
            unreacts: m.message_id.as_ref().and_then(|mid| unreacts_map.remove(mid)).unwrap_or_default(),
        });
    }
    let truncated = fit_page(&mut items, SYNC_PAGE_WIRE_BYTES, false) || truncated;
    SyncPage { items, truncated }
}

/// Serve each change riding a page with the device proof its row keeps.
pub(crate) fn attach_change_proofs(store: &crate::storage::MessageStore, items: &mut [SyncMessageItem]) {
    let mids: Vec<&str> = items.iter().filter_map(|i| i.mid.as_deref()).collect();
    let fids: Vec<&str> = items.iter().filter_map(|i| i.file_meta.as_ref().map(|f| f.fid.as_str())).collect();
    let mut proofs = store.change_proofs(&mids, &fids);
    for item in items.iter_mut() {
        let Some(mid) = item.mid.clone() else { continue };
        if item.hidden_at.is_some() {
            item.hidden_dev = proofs.deletions.remove(&mid).map(Box::new);
        }
        if item.lp.is_some() {
            item.lp_dev = proofs.cards.remove(&mid).map(Box::new);
        }
        for r in &mut item.reactions {
            r.dev = proofs.reactions.remove(&(mid.clone(), r.e.clone(), r.p.clone())).map(Box::new);
        }
        if let Some(fm) = item.file_meta.as_mut() {
            fm.dev = proofs.files.get(&fm.fid).cloned().map(Box::new);
        }
    }
}

/// The ChannelSyncRequest for everything we may be missing in one channel:
/// per-sender watermarks plus the digest of what we hold behind them. A
/// pagination follow-up passes `with_gap = false`, since the first page already
/// carried the rows behind the watermarks. `from_row` names where we vouch from, so
/// a sender the ask does not name is not served from the channel's start.
pub(crate) fn channel_sync_request(
    store: &crate::storage::MessageStore,
    server_id: &str,
    channel_id: &str,
    with_gap: bool,
) -> HavenMessage {
    HavenMessage::ChannelSyncRequest {
        server_id: server_id.to_string(),
        channel_id: channel_id.to_string(),
        // Every field from the rows we vouch for: a cleared device asks as one whose
        // history begins at its oldest row past the floor, never naming the floor.
        since_timestamp: store.channel_ask_since(server_id, channel_id),
        sender_timestamps: store.get_per_sender_timestamps(server_id, channel_id).unwrap_or_default(),
        gap: if with_gap { store.channel_gap_anchor(server_id, channel_id) } else { None },
        partial_ok: true,
        until: None,
        newest_first: false,
        limit: None,
        from_row: catch_up_ask_from_row(store, server_id, channel_id),
        until_mid: None,
        after_mid: None,
        ask: None,
        gap_after: None,
        changes: None,
        changes_after: None, mids: None,
    }
}

/// The `from_row` a catch-up names; index reads only, so the event loop records it.
/// A cleared device asks as it would have without the clear: a first page never names
/// where the clear lies (AR-39); a device lacking older history names X. A window
/// binding above the clear names X like any device lacking older history.
pub(crate) fn catch_up_ask_from_row(store: &crate::storage::MessageStore, server_id: &str, channel_id: &str) -> Option<i64> {
    if store.channel_floor(server_id, channel_id).is_some() && !store.window_binds(server_id, channel_id) {
        None
    } else {
        catch_up_from_row(store, server_id, channel_id)
    }
}

/// Where a catch-up wants rows from: the row this device vouches from (a clear counted
/// as held asks from the oldest row it took), `None` for a device lacking nothing. A hole
/// holding no row at or above its top asks from there: an eager one from its mark (what
/// came since the join), any other from its top (a return's, before the fill lands a
/// row), never a walk from the channel's start.
fn catch_up_from_row(store: &crate::storage::MessageStore, server_id: &str, channel_id: &str) -> Option<i64> {
    match store.channel_page_start(server_id, channel_id) {
        Some(i64::MAX) => {
            let hole = store.channel_hole(server_id, channel_id);
            let top = hole.as_ref().and_then(|h| h.top_mark());
            match store.window_mark(server_id, channel_id) {
                // A window that dropped every row asks from its mark, never the channel's start.
                Some(kept) => {
                    let now = super::types::now_ms();
                    let w = store.history_window_days().map(|d| crate::storage::messages::window_bound(now, d) - crate::storage::messages::KEEP_GRACE_MS);
                    Some(kept.max(w.unwrap_or(i64::MIN)).max(top.unwrap_or(i64::MIN)))
                }
                None => top.or_else(|| hole.filter(|h| h.eager()).and_then(|h| h.live_from)),
            }
        }
        held => held,
    }
}

/// A channel sync ask carrying our nonce.
pub(crate) fn with_ask(mut msg: HavenMessage, nonce: u64) -> HavenMessage {
    if let HavenMessage::ChannelSyncRequest { ask, .. } = &mut msg {
        *ask = Some(nonce);
    }
    msg
}

/// A descending ask: the newest `limit` rows of the channel strictly below `below`
/// (none = the newest), down to the hole's stretch floor when it has one (N1).
pub(crate) fn channel_desc_request(
    store: &crate::storage::MessageStore,
    server_id: &str,
    channel_id: &str,
    below: Option<(i64, Option<String>)>,
    limit: u16,
    nonce: u64,
) -> HavenMessage {
    // Never below what this device keeps: its window or the server's retention arm.
    let floor = store
        .channel_hole(server_id, channel_id)
        .map_or(i64::MIN, |h| h.from)
        .max(store.keep_floor(server_id, super::types::now_ms()).unwrap_or(i64::MIN));
    let (until, until_mid) = match below {
        Some((ts, mid)) => (Some(ts), mid),
        None => (None, None),
    };
    HavenMessage::ChannelSyncRequest {
        server_id: server_id.to_string(),
        channel_id: channel_id.to_string(),
        since_timestamp: floor.saturating_sub(1),
        sender_timestamps: HashMap::new(),
        gap: None,
        partial_ok: true,
        until,
        newest_first: true,
        limit: Some(limit),
        from_row: None,
        until_mid,
        after_mid: None,
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None, mids: None,
    }
}

/// Where an ascending page ended, read before anything in it is filtered out: the next
/// page continues strictly after the newest (timestamp, id) the responder served. A first
/// page (asked from watermarks) continues from its newest millisecond inclusive (`""`),
/// as rows of it may not all have fit.
pub(crate) fn asc_page_end(items: &[SyncMessageItem], keyset: bool) -> Option<(i64, String)> {
    let newest = items.iter().filter_map(|m| m.mid.as_ref().map(|mid| (m.ts, mid.clone()))).max()?;
    Some(if keyset { newest } else { (newest.0, String::new()) })
}

/// The first served row of a descending page: the cursor of the page below it.
pub(crate) fn desc_page_next(items: &[SyncMessageItem]) -> Option<(i64, String)> {
    items.iter().filter_map(|m| m.mid.as_ref().map(|mid| (m.ts, mid.clone()))).min()
}

/// The next page of a catch-up: every row strictly after `after` in (timestamp, id)
/// order, from where we vouch. Our watermarks are no cursor here: a post that arrived
/// while paging moves its sender past rows not served yet. An `old_app` (0.14-interop)
/// reads no cursor id and serves strictly after `since`, so it is asked as 0.14 asked:
/// every sender we hold from the cursor's millisecond on, inclusive.
pub(crate) fn channel_next_page_request(
    store: &crate::storage::MessageStore,
    server_id: &str,
    channel_id: &str,
    after: (i64, String),
    nonce: u64,
    old_app: bool,
) -> HavenMessage {
    let sender_timestamps = if old_app {
        store.get_per_sender_timestamps(server_id, channel_id).unwrap_or_default().into_keys().map(|sender| (sender, after.0)).collect()
    } else {
        HashMap::new()
    };
    HavenMessage::ChannelSyncRequest {
        server_id: server_id.to_string(),
        channel_id: channel_id.to_string(),
        since_timestamp: if old_app && sender_timestamps.is_empty() { after.0.saturating_sub(1) } else { after.0 },
        sender_timestamps,
        gap: None,
        partial_ok: true,
        until: None,
        newest_first: false,
        limit: None,
        // Named only where it cuts the page: a cleared device past it asks as it would
        // have without the clear (AR-39).
        from_row: catch_up_from_row(store, server_id, channel_id).filter(|x| *x > after.0),
        until_mid: None,
        after_mid: (!old_app).then_some(after.1),
        ask: Some(nonce),
        gap_after: None,
        changes: None,
        changes_after: None, mids: None,
    }
}

/// Rows in one channel sync page; a newest-first ask may ask for fewer.
pub(crate) const CHANNEL_PAGE_ROWS: usize = 200;

/// The fewest rows a newest-first ask is served per page.
const NEWEST_FIRST_MIN_ROWS: usize = 20;

/// How a channel sync ask wants its page cut: oldest first from its watermarks (the
/// default, every catch-up), or the newest rows of its stretch first, below the cursor
/// (`until`, `until_mid`) when it names one.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageShape {
    pub(crate) newest_first: bool,
    pub(crate) limit: Option<u16>,
    pub(crate) from_row: Option<i64>,
    pub(crate) until_mid: Option<String>,
    /// An ascending next page's keyset cursor id (with `since`).
    pub(crate) after_mid: Option<String>,
    /// The asker's nonce, echoed on the page; never part of what the page holds.
    pub(crate) ask: Option<u64>,
    /// Continue the differing gap days strictly after this cursor.
    pub(crate) gap_after: Option<RowCursor>,
    /// The asker's change digest (HOL-SEC-245).
    pub(crate) changes: Option<GapDigest>,
    /// Continue the differing change days strictly after this cursor.
    pub(crate) changes_after: Option<RowCursor>,
    /// Not from the wire: the responder's compare budget refused this asker's change
    /// digest, so the page carries no change compare.
    pub(crate) changes_refused: bool,
    /// Pinned posts asked by id (T5b).
    pub(crate) mids: Option<Vec<String>>,
}

impl PageShape {
    /// Rows per page: a newest-first ask's limit, clamped; ascending pages stay at
    /// [`CHANNEL_PAGE_ROWS`], whose inclusive watermarks need the full page to move on.
    pub(crate) fn rows(&self) -> usize {
        match (self.newest_first, self.limit) {
            (true, Some(limit)) => usize::from(limit).clamp(NEWEST_FIRST_MIN_ROWS, CHANNEL_PAGE_ROWS),
            _ => CHANNEL_PAGE_ROWS,
        }
    }

    /// The first row a newest-first ask wants: past `since`, at or past `from_row`.
    fn asked_from(&self, since: i64) -> i64 {
        since.saturating_add(1).max(self.from_row.unwrap_or(i64::MIN))
    }

    /// A cursor id names a row only in a message id's shape; empty is the lowest id.
    fn cursor_well_formed(&self) -> bool {
        let ok = |m: Option<&str>| m.is_none_or(|m| m.is_empty() || super::crypto_handler::is_signed_id_shape(m));
        ok(self.until_mid.as_deref()) && ok(self.after_mid.as_deref())
    }

    /// A continuation of a compare (a gap or change cursor): it serves no tail rows.
    pub(crate) fn continuation(&self) -> bool {
        self.gap_after.is_some() || self.changes_after.is_some()
    }

    /// For the swarm's log line: the shape without the peer's cursor string.
    pub(crate) fn describe(&self) -> String {
        format!(
            "newest_first={} limit={:?} from_row={:?} cursor_id={} keyset={} changes={} continuation={} mids={}",
            self.newest_first, self.limit, self.from_row, self.until_mid.is_some(), self.after_mid.is_some(),
            self.changes.is_some(), self.continuation(), self.mids.as_ref().map_or(0, Vec::len)
        )
    }
}

/// What tells two channel sync asks apart for the responder's de-dup: a repeat of one
/// ask is answered once, the ask for the next page is answered too. Only what shapes
/// the page counts, so equivalent asks share a key.
pub(crate) fn channel_sync_ask_key(
    since_timestamp: i64,
    sender_timestamps: &HashMap<String, i64>,
    gap: Option<&GapDigest>,
    until: Option<i64>,
    shape: &PageShape,
) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    if let Some(mids) = &shape.mids {
        // Two by-id asks for different posts are two asks.
        let mut sorted: Vec<&String> = mids.iter().collect();
        sorted.sort();
        "by_id".hash(&mut hasher);
        sorted.hash(&mut hasher);
    }
    if shape.newest_first {
        "newest_first".hash(&mut hasher);
        shape.asked_from(since_timestamp).hash(&mut hasher);
        until.hash(&mut hasher);
        until.and(shape.until_mid.as_deref()).hash(&mut hasher);
        shape.rows().hash(&mut hasher);
        return hasher.finish();
    }
    let mut senders: Vec<(&String, &i64)> = sender_timestamps.iter().collect();
    senders.sort();
    since_timestamp.hash(&mut hasher);
    senders.hash(&mut hasher);
    serde_json::to_string(&gap).unwrap_or_default().hash(&mut hasher);
    until.hash(&mut hasher);
    shape.from_row.hash(&mut hasher);
    shape.after_mid.hash(&mut hasher);
    shape.gap_after.hash(&mut hasher);
    serde_json::to_string(&shape.changes).unwrap_or_default().hash(&mut hasher);
    shape.changes_after.hash(&mut hasher);
    hasher.finish()
}

/// Where the next page of a DM sync starts: at the page's own end, never at our newest
/// row, which a DM that arrived while paging moves past rows the responder has not
/// served yet. `strict` = the next ask is `both_directions`, served by the
/// `timestamp >` query, so it starts one millisecond early to keep the rows that share
/// the page's last timestamp. `None` when that ask would serve this whole page again
/// (one millisecond fills it, or edits keep it qualifying): paging stops there and the
/// next catch-up takes the rest.
pub(crate) fn dm_next_page_since(items: &[DmSyncItem], strict: bool) -> Option<i64> {
    let last = items.iter().map(|m| m.ts).max()?;
    let since = if strict { last - 1 } else { last };
    let served_again = |m: &DmSyncItem| {
        (if strict { m.ts > since } else { m.ts >= since })
            || m.edited_at.max(m.hidden_at).is_some_and(|at| at >= since)
    };
    (!items.iter().all(served_again)).then_some(since)
}

/// `channel_sync_sent` key prefix of a DM catch-up ask back we sent (#152).
pub(crate) const DM_ASKED_BACK: &str = "dm_asked_back:";
/// One ask back per (device, ask) in this window.
pub(crate) const DM_ASK_BACK_GAP: Duration = Duration::from_secs(60);
/// Asks back one device gets in [`DM_ASK_BACK_GAP`], whatever its asks say (HOL-SEC-259).
pub(crate) const DM_ASK_BACKS_PER_GAP: usize = 3;

/// Whether to ask `device` back for its DM rows after answering its catch-up ask; records
/// the ask back when yes. A friend back in a fresh session (a restart, another relay)
/// only asks, and we may have missed its leave and return (hidden, suspended, a silent
/// drop), so what it wrote away from us reaches us only through an ask of ours.
///
/// Keyed by the device AND its ask (watermark, direction, gap digest): a new session
/// holding new rows asks with a new anchor and is asked back at once, while two
/// friends answering each other stop as soon as their rows, and so their anchors,
/// stop changing. A device-only key blocked a friend's return within the minute. Each
/// ask back credits the device with pages, so a device varying its asks still gets at
/// most [`DM_ASK_BACKS_PER_GAP`] a window.
pub(crate) fn should_ask_dm_back(
    asked: &mut HashMap<String, std::time::Instant>,
    device: &str,
    since: i64,
    both_directions: bool,
    gap: Option<&GapDigest>,
) -> bool {
    use std::hash::{Hash, Hasher};
    let mut h = std::collections::hash_map::DefaultHasher::new();
    (since, both_directions, gap.map(|g| serde_json::to_string(g).unwrap_or_default())).hash(&mut h);
    let key = format!("{DM_ASKED_BACK}{device}:{:016x}", h.finish());
    let live = |asked: &HashMap<String, std::time::Instant>, k: &str| asked.get(k).is_some_and(|at| at.elapsed() < DM_ASK_BACK_GAP);
    if live(asked, &key) {
        return false;
    }
    let Some(slot) = (0..DM_ASK_BACKS_PER_GAP).map(|i| format!("{DM_ASKED_BACK}{device}#{i}")).find(|k| !live(asked, k)) else {
        return false;
    };
    let now = std::time::Instant::now();
    asked.insert(key, now);
    asked.insert(slot, now);
    true
}

/// `channel_sync_sent` key prefix of a DM page we asked for.
const DM_PAGE_ASKED: &str = "dm_page:";
/// How long a page we asked for counts as asked: two overlapping asks bring the same
/// page twice, and one conversation must not page twice side by side.
const DM_PAGE_REPEAT_WINDOW: Duration = Duration::from_secs(10);

/// Whether `peer` was asked for this page of `convo` moments ago; records the ask
/// when it was not.
pub(crate) fn dm_page_asked(
    asked: &mut HashMap<String, std::time::Instant>,
    peer: &str,
    convo: &str,
    since: i64,
) -> bool {
    let key = format!("{DM_PAGE_ASKED}{peer}:{convo}:{since}");
    if asked.get(&key).is_some_and(|at| at.elapsed() < DM_PAGE_REPEAT_WINDOW) {
        return true;
    }
    asked.insert(key, std::time::Instant::now());
    false
}

/// No page `peer` was asked for counts as asked any more: our rate limit dropped frames of
/// its, those answers perhaps among them, and the repair's first page ends where such an
/// ask began.
pub(crate) fn forget_dm_pages_asked(asked: &mut HashMap<String, std::time::Instant>, peer: &str) {
    let of_peer = format!("{DM_PAGE_ASKED}{peer}:");
    asked.retain(|key, _| !key.starts_with(&of_peer));
}

/// The same for every device: answers under way on a lost relay session never come.
pub(crate) fn forget_all_dm_pages_asked(asked: &mut HashMap<String, std::time::Instant>) {
    asked.retain(|key, _| !key.starts_with(DM_PAGE_ASKED));
}

/// What a sibling backfill names a conversation it wants nothing more of: no row is
/// newer than it.
const NOTHING_NEWER: i64 = i64::MAX;

/// The next page of one conversation of a sibling backfill. The responder serves
/// every conversation an ask leaves out from its start, so every other one we hold is
/// named past its end: one page must not fetch every other conversation again.
pub(crate) fn sibling_next_page_request(
    store: &crate::storage::MessageStore,
    convo: &str,
    since: i64,
) -> HavenMessage {
    sibling_next_page_request_from(&store.get_dm_peer_ids(), convo, since)
}

/// [`sibling_next_page_request`] from the conversations we hold, read before.
pub(crate) fn sibling_next_page_request_from(held: &[String], convo: &str, since: i64) -> HavenMessage {
    let mut per_convo_since: Vec<(String, i64)> = held
        .iter()
        .filter(|held| held.as_str() != convo)
        .map(|held| (held.clone(), NOTHING_NEWER))
        .collect();
    per_convo_since.push((convo.to_string(), since));
    HavenMessage::DmSiblingSyncRequest {
        per_convo_since, gaps: HashMap::new(), changes: HashMap::new(), changes_after: HashMap::new(), gap_after: HashMap::new(), ask: None,
        tails: false, limit: None, desc: HashMap::new(),
        refs: Vec::new(),
    }
}

/// What one channel sync answer serves, after the holder's own history bounds it.
struct Served<'a> {
    since: i64,
    marks: std::borrow::Cow<'a, HashMap<String, i64>>,
    gap: Option<GapDigest>,
    held_from: Option<i64>,
    /// Bounded to the stretch this holder vouches for: no ask names a row below it.
    bounded: bool,
}

/// Build one page (at most 200 messages) of a channel-sync response: per-sender
/// watermarks when the requester sent them, a legacy single timestamp otherwise,
/// then pack and stamp `total`/`has_more`. Returns the envelope and item count.
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_channel_sync_batch(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    since_timestamp: i64,
    sender_timestamps: &HashMap<String, i64>,
    // What the requester holds behind its watermarks. The rows it is missing
    // there join this page and are never paginated: whatever does not fit is
    // still missing at the next sync and is served then.
    gap: Option<&GapDigest>,
    partial_ok: bool,
    until: Option<i64>,
    shape: PageShape,
) -> Result<(MessageEnvelope, usize), String> {
    // A keyset cursor walks one direction only, and never a bounded stretch.
    if shape.after_mid.is_some() && (shape.newest_first || until.is_some()) {
        return Err("a keyset cursor on a newest-first or bounded ask".to_string());
    }
    if shape.continuation() && (shape.newest_first || until.is_some() || shape.after_mid.is_some()) {
        return Err("a compare cursor on a newest-first, bounded or keyset ask".to_string());
    }
    let compare_cursor_ok = |c: Option<&RowCursor>| c.is_none_or(|c| c.mid.is_empty() || super::crypto_handler::is_signed_id_shape(&c.mid));
    if !compare_cursor_ok(shape.gap_after.as_ref()) || !compare_cursor_ok(shape.changes_after.as_ref()) {
        return Err("a compare cursor that names no message id".to_string());
    }
    if let Some(mids) = shape.mids.as_deref() {
        let only_ids = since_timestamp == i64::MAX
            && sender_timestamps.is_empty()
            && gap.is_none()
            && partial_ok
            && until.is_none()
            && shape == PageShape { ask: shape.ask, mids: shape.mids.clone(), ..PageShape::default() };
        if !only_ids {
            return Err("a by-id ask that asks something else too".to_string());
        }
        return pinned_page(store, sid, cid, mids, shape.ask);
    }
    if shape.newest_first {
        return newest_first_page(store, sid, cid, since_timestamp, until, &shape);
    }
    if shape.after_mid.is_some() {
        return keyset_page(store, sid, cid, since_timestamp, &shape);
    }
    // A row the asker holds: nothing below it is served, to a sender it names or not.
    let bounded;
    let (since_timestamp, sender_timestamps, gap) = match shape.from_row {
        None => (since_timestamp, sender_timestamps, gap.cloned()),
        Some(row) => {
            bounded = store.channel_marks_from(sid, cid, row, since_timestamp, sender_timestamps)?;
            let gap = gap.filter(|g| g.until > row).map(|g| GapDigest { from: g.from.max(row), ..g.clone() });
            (since_timestamp.max(row.saturating_sub(1)), &bounded, gap)
        }
    };
    let gap = gap.as_ref();
    let held_now = store.channel_held_from(sid, cid);
    let served = match held_now {
        None => Served { since: since_timestamp, marks: std::borrow::Cow::Borrowed(sender_timestamps), gap: gap.cloned(), held_from: None, bounded: false },
        Some(held) => {
            let reaches = store.channel_ask_reaches_below(sid, cid, held, since_timestamp, sender_timestamps, gap.map(|g| g.from));
            // An older asker would move its watermarks past what we lack: no rows and more
            // to come (`Page::Stuck`), so it asks another holder now.
            if reaches && !partial_ok {
                let below = MessageEnvelope::ChannelSyncBatch {
                    sid: sid.to_string(),
                    cid: cid.to_string(),
                    messages: Vec::new(),
                    total: 0,
                    has_more: Some(true),
                    target: None,
                    held_from: None,
                    newest_first: false,
                    ask: shape.ask,
                    gap_seen: None,
                    changes_seen: None,
                };
                return Ok((below, 0));
            }
            // Only the stretch we vouch for, whatever we hold below it: every holder lacking
            // part of the channel serves alike, so the page tells no clear from a late join.
            Served {
                since: since_timestamp.max(held.saturating_sub(1)),
                marks: std::borrow::Cow::Owned(store.channel_marks_from(sid, cid, held, since_timestamp, sender_timestamps)?),
                gap: gap.filter(|g| g.until > held).map(|g| GapDigest { from: g.from.max(held), ..g.clone() }),
                held_from: reaches.then_some(held),
                bounded: true,
            }
        }
    };
    let (since_timestamp, sender_timestamps, gap) = (served.since, served.marks.as_ref(), served.gap.as_ref());
    // A continuation serves only the compares it continues.
    let continuation = shape.continuation();
    let empty_bound = continuation || (served.bounded && sender_timestamps.is_empty());
    // One row past the page says whether more follow, without counting what is left:
    // a count on every page made a long first sync quadratic.
    let (mut messages, per_sender_more) = if empty_bound {
        (Vec::new(), false)
    } else if !sender_timestamps.is_empty() {
        let mut rows = store.get_channel_messages_since_per_sender(sid, cid, sender_timestamps, 201)?;
        let more = rows.len() > 200;
        rows.truncate(200);
        (rows, more)
    } else {
        (store.get_channel_messages_since(sid, cid, since_timestamp, 200)?, false)
    };
    // Rows come oldest first: one at or past `until` ends the stretch asked for.
    let past_until = until.is_some_and(|u| messages.iter().any(|m| m.timestamp >= u));
    messages.retain(|m| until.is_none_or(|u| m.timestamp < u));
    let tail_len = messages.len();
    // A page cut by its limit takes no gap or change row past its end: the next pages
    // serve every sender from that end, and a row past it would move the requester's
    // next page over tail rows it has not had.
    let tail_end = if tail_len >= 200 { messages.last().map(|m| m.timestamp) } else { None };
    let fits_tail = |m: &crate::storage::messages::StoredChannelMessage| {
        tail_end.is_none_or(|end| m.timestamp <= end) && until.is_none_or(|u| m.timestamp < u)
    };
    // Echoes only to an asker that names its ask: a 0.14 app reads none.
    let echoes = shape.ask.is_some();
    let mut gap_pick: Option<Compared> = None;
    if let Some(gap) = gap {
        // `None` = the span was refused: not compared, never "nothing differs". A failed
        // read fails the page.
        if let Some((rows, cut)) = store.get_channel_gap_rows(sid, cid, gap, shape.gap_after.as_ref(), CHANNEL_PAGE_ROWS)? {
            let fallback = shape.gap_after.clone().unwrap_or(RowCursor { ts: gap.from, mid: String::new() });
            gap_pick = Some(Compared::pick(&mut messages, rows, cut, &fits_tail, fallback));
        }
    }
    let mut change_pick: Option<(Compared, Vec<GapDay>)> = None;
    if let Some(theirs) = shape.changes.as_ref().filter(|_| echoes && !shape.changes_refused) {
        // Only where we vouch for everything the asker digests, only from keys already
        // computed (never here: S6), and never past twice the asker's scan cap. A digest
        // also covering the asker's kept rows below its `from_row` is compared from there
        // only by a holder from there, or one only its server's retention bounds.
        let kept = theirs.rows_from.filter(|k| shape.from_row.is_some_and(|r| *k < r));
        let (vouches, digest_from, rows_from) = match kept {
            Some(k) => (
                held_now.is_none_or(|h| h <= k) || store.keeps_all_but_retention_from(sid, cid, k, super::types::now_ms()),
                Some(k),
                k,
            ),
            None => (
                held_now.is_none_or(|h| shape.from_row.is_some_and(|r| h <= r)),
                shape.from_row,
                shape.from_row.unwrap_or(i64::MIN).max(held_now.unwrap_or(i64::MIN)),
            ),
        };
        if crate::storage::messages::gap_span_ok(theirs) && vouches && store.change_keys_ready(sid, cid) {
            use crate::storage::messages::{differing_change_days, CHANGE_PAGE_ROWS, CHANGE_SCAN_MAX};
            if let Some(ours) = store.channel_change_digest(sid, cid, digest_from, theirs.from, theirs.until, 2 * CHANGE_SCAN_MAX)? {
                let days = differing_change_days(&ours, theirs);
                let page = store.channel_change_rows(sid, cid, &days, (theirs.from, theirs.until), rows_from, shape.changes_after.as_ref(), CHANGE_PAGE_ROWS)?;
                let fallback = shape.changes_after.clone().unwrap_or(RowCursor { ts: theirs.from, mid: String::new() });
                let echo_days = ours.days.iter().filter(|d| days.contains(&d.d)).copied().collect();
                change_pick = Some((Compared::pick(&mut messages, page.rows, page.cut, &fits_tail, fallback), echo_days));
            }
        }
    }
    if messages.len() > tail_len {
        messages.sort_by(|a, b| (a.timestamp, a.message_id.as_deref()).cmp(&(b.timestamp, b.message_id.as_deref())));
    }
    let gap_len = (messages.len() - tail_len) as u32;
    let SyncPage { items, truncated } = channel_sync_items(store, &messages);
    let rode: std::collections::HashSet<&str> = items.iter().filter_map(|i| i.mid.as_deref()).collect();
    let gap_seen = gap_pick.filter(|_| echoes).map(|c| Box::new(GapEcho { more: c.more(&rode) }));
    let changes_seen = change_pick.map(|(c, days)| Box::new(ChangeEcho { days, more: c.more(&rode) }));
    // `total` only drives the asker's progress line, so the ask for a next page (every
    // sender from where the last page ended) counts just this page.
    let next_page = gap.is_none() && sender_timestamps.values().all(|ts| *ts == since_timestamp);
    let tail_total = if empty_bound {
        0
    } else if sender_timestamps.is_empty() {
        store.count_channel_messages_since(sid, cid, since_timestamp)
            .unwrap_or(tail_len as u32)
    } else if next_page {
        tail_len as u32
    } else {
        store.count_channel_messages_since_per_sender(sid, cid, sender_timestamps)
            .unwrap_or(tail_len as u32)
    };
    let total = tail_total + gap_len;
    // `truncated` = the preview budget ended the page before the query did, so
    // there is definitely more to serve even though the page is short.
    let more_rows = !past_until
        && if sender_timestamps.is_empty() { tail_len >= 200 && tail_total > 200 } else { per_sender_more };
    // A continuation's rest rides its echo cursors, never a next tail page.
    let has_more = if !continuation && (truncated || more_rows) {
        Some(true)
    } else {
        None
    };
    let count = items.len();
    Ok((MessageEnvelope::ChannelSyncBatch {
        sid: sid.to_string(),
        cid: cid.to_string(),
        messages: items,
        total,
        has_more,
        target: None,
        held_from: served.held_from,
        newest_first: false,
        ask: shape.ask,
        gap_seen,
        changes_seen,
    }, count))
}

/// [`build_channel_sync_batch`] on a blocking thread: the page and its compares are store
/// scans (up to twice `CHANGE_SCAN_MAX` keyed rows) the event loop never runs. `None`
/// when the store does not open or the ask is refused.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn build_channel_sync_batch_off_loop(
    db_path: &str,
    db_passphrase: &str,
    sid: String,
    cid: String,
    since_timestamp: i64,
    sender_timestamps: HashMap<String, i64>,
    gap: Option<GapDigest>,
    partial_ok: bool,
    until: Option<i64>,
    shape: PageShape,
    // The asker may read the channel and it has no subgroup: its cards go with the
    // vault manifests their creators sent us.
    hand_manifests: bool,
    // The asker is another device of ours.
    asker_is_ours: bool,
) -> Option<(MessageEnvelope, usize)> {
    let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
    tokio::task::spawn_blocking(move || {
        let store = crate::storage::MessageStore::lease(&path, &pass).ok()?;
        let (mut envelope, count) = build_channel_sync_batch(&store, &sid, &cid, since_timestamp, &sender_timestamps, gap.as_ref(), partial_ok, until, shape).ok()?;
        // The manifests ride inside the page's wire budget, never past it.
        let room = SYNC_PAGE_WIRE_BYTES.saturating_sub(json_len(&envelope));
        if hand_manifests && let MessageEnvelope::ChannelSyncBatch { messages, .. } = &mut envelope {
            super::vault_ops::attach_handed_manifests(&store, &path, &pass, &sid, &cid, messages, room, asker_is_ours);
        }
        Some((envelope, count))
    })
    .await
    .ok()
    .flatten()
}

/// The rows one compare (gap or change) selected for a page, in (timestamp, id) order,
/// and whether any of them was left out before packing (its limit, the tail's end).
pub(crate) struct Compared {
    picked: Vec<(i64, String)>,
    cut: bool,
    fallback: RowCursor,
}

impl Compared {
    /// Add `rows` the page does not carry yet to `messages`, keeping only those inside
    /// the tail's end; a row left out cuts the compare.
    pub(crate) fn pick(
        messages: &mut Vec<crate::storage::messages::StoredChannelMessage>,
        rows: Vec<crate::storage::messages::StoredChannelMessage>,
        mut cut: bool,
        fits_tail: &dyn Fn(&crate::storage::messages::StoredChannelMessage) -> bool,
        fallback: RowCursor,
    ) -> Self {
        let mut picked = Vec::new();
        for m in rows {
            let Some(mid) = m.message_id.clone() else { continue };
            if !fits_tail(&m) {
                // Ordered, so everything after it is past the end too.
                cut = true;
                break;
            }
            picked.push((m.timestamp, mid.clone()));
            if !messages.iter().any(|h| h.message_id.as_deref() == Some(mid.as_str())) {
                messages.push(m);
            }
        }
        Compared { picked, cut, fallback }
    }

    /// Where the compare continues: `None` when every selected row rode the packed
    /// page, else strictly after the last one that rode (the packers cut a suffix).
    pub(crate) fn more(&self, rode: &std::collections::HashSet<&str>) -> Option<RowCursor> {
        let kept = self.picked.iter().take_while(|(_, mid)| rode.contains(mid.as_str())).count();
        if !self.cut && kept == self.picked.len() {
            return None;
        }
        Some(match kept.checked_sub(1).map(|i| &self.picked[i]) {
            Some((ts, mid)) => RowCursor { ts: *ts, mid: mid.clone() },
            None => self.fallback.clone(),
        })
    }
}

/// The newest rows of the stretch `[max(since + 1, from_row), until)` a newest-first ask
/// names, strictly below its cursor (`until`, `until_mid`), from where this holder vouches
/// (`channel_held_from`), oldest first inside the page; hidden rows ride as on every
/// member page (HOL-SEC-194). The next page asks below this one's first item, so a page
/// may end at any row. `held_from` rides only the page that reached it, so "more below",
/// "ask another holder below X" and "the stretch starts here" never meet on one page.
fn newest_first_page(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    since: i64,
    until: Option<i64>,
    shape: &PageShape,
) -> Result<(MessageEnvelope, usize), String> {
    if !shape.cursor_well_formed() {
        return Err("a newest-first cursor that names no message id".to_string());
    }
    let asked_from = shape.asked_from(since);
    let held = store.channel_held_from(sid, cid);
    let floor = held.map_or(asked_from, |x| asked_from.max(x));
    let below = until.map(|ts| (ts, shape.until_mid.as_deref()));
    // The text and card a row carries never serialize smaller, so the read stops no
    // earlier than the wire cut would.
    let read_cost = |m: &crate::storage::messages::StoredChannelMessage| m.text.len() + m.link_preview.as_ref().map_or(0, preview_wire_cost);
    let page = store.channel_page_before(sid, cid, floor, below, shape.rows(), SYNC_PAGE_WIRE_BYTES, &read_cost)?;
    let SyncPage { items, truncated } = channel_page_items(store, &page.rows, true);
    let more = truncated || page.more_below;
    let count = items.len();
    Ok((MessageEnvelope::ChannelSyncBatch {
        sid: sid.to_string(),
        cid: cid.to_string(),
        messages: items,
        // Only this page: a count of the stretch would cost more the deeper it reaches.
        total: count as u32,
        has_more: more.then_some(true),
        target: None,
        held_from: held.filter(|x| !more && asked_from < *x),
        newest_first: true,
        ask: shape.ask,
        gap_seen: None,
        changes_seen: None,
    }, count))
}

/// An ascending next page by its keyset cursor: the rows strictly after (since,
/// after_mid) in (timestamp, message id) order, from where this holder vouches and
/// from the asker's `from_row`, so any millisecond, however crowded, pages through.
/// `held_from` = the ask reached below where we vouch.
/// Ids a by-id ask names at most.
pub(crate) const PINNED_ASK_MAX: usize = 32;

/// Whether every id of a by-id ask is a row id, none repeats and there are at most
/// [`PINNED_ASK_MAX`]: checked before any lookup, the whole ask refused otherwise.
pub(crate) fn pinned_ids_well_formed(mids: &[String]) -> bool {
    let mut seen = std::collections::HashSet::new();
    !mids.is_empty()
        && mids.len() <= PINNED_ASK_MAX
        && mids.iter().all(|m| crate::storage::messages::is_row_message_id(Some(m.as_str())) && seen.insert(m.as_str()))
}

/// The by-id page (T5b): the named rows of THIS channel this holder serves (from where it
/// vouches, as every page), through the one item builder. A page its budgets cut says
/// more, so the asker asks the same holder for the rest.
fn pinned_page(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    mids: &[String],
    ask: Option<u64>,
) -> Result<(MessageEnvelope, usize), String> {
    if !pinned_ids_well_formed(mids) {
        return Err("a by-id ask naming a malformed, repeated or extra id".to_string());
    }
    let from = store.channel_held_from(sid, cid).unwrap_or(i64::MIN);
    let rows = store.channel_rows_by_ids(sid, cid, mids, from)?;
    let SyncPage { items, truncated } = channel_page_items(store, &rows, false);
    let count = items.len();
    Ok((MessageEnvelope::ChannelSyncBatch {
        sid: sid.to_string(),
        cid: cid.to_string(),
        messages: items,
        total: count as u32,
        has_more: Some(truncated),
        target: None,
        held_from: None,
        newest_first: false,
        ask,
        gap_seen: None,
        changes_seen: None,
    }, count))
}

fn keyset_page(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    since: i64,
    shape: &PageShape,
) -> Result<(MessageEnvelope, usize), String> {
    if !shape.cursor_well_formed() {
        return Err("a keyset cursor that names no message id".to_string());
    }
    let held = store.channel_held_from(sid, cid);
    let floor = held.unwrap_or(i64::MIN).max(shape.from_row.unwrap_or(i64::MIN));
    let after = (since, shape.after_mid.as_deref().unwrap_or(""));
    let read_cost = |m: &crate::storage::messages::StoredChannelMessage| m.text.len() + m.link_preview.as_ref().map_or(0, preview_wire_cost);
    let page = store.channel_page_after(sid, cid, floor, after, CHANNEL_PAGE_ROWS, SYNC_PAGE_WIRE_BYTES, &read_cost)?;
    let SyncPage { items, truncated } = channel_page_items(store, &page.rows, false);
    let more = truncated || page.more_below;
    let count = items.len();
    Ok((MessageEnvelope::ChannelSyncBatch {
        sid: sid.to_string(),
        cid: cid.to_string(),
        messages: items,
        total: count as u32,
        has_more: more.then_some(true),
        target: None,
        held_from: held.filter(|x| since < *x),
        newest_first: false,
        ask: shape.ask,
        gap_seen: None,
        changes_seen: None,
    }, count))
}

// ── 1. CreateServer ───────────────────────────────────────────────────

pub(crate) async fn handle_create_server(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    r_pub: Option<&str>,
    store_at: (&str, &str),
    local_peer_str: &str,
    device_peer_id: &str,
    name: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) {
    if !crate::crdt::limits::valid_text(&name, crate::crdt::limits::MAX_SERVER_NAME_CHARS) {
        deny(event_tx, "A server name is 1 to 100 characters").await;
        return;
    }
    // A self-certifying id: our master key and the founding op's nonce hash to it,
    // so any joiner can prove who owns the server without trusting who answers.
    let pk_b64 = base64::engine::general_purpose::STANDARD.encode(bundle_keypair.public_key_protobuf());
    let founder = crate::crdt::server_state::Founder { device_peer_id, device: Some(device_keypair), r_pub };
    let (mut state, founding) = ServerState::found_on(name.clone(), local_peer_str.to_string(), founder, bundle_keypair.clone(), pk_b64);
    super::authority_view::install(&mut state, store_at.0, store_at.1);
    let server_id = state.server_id.clone();
    hollow_log!("[HOLLOW-CRDT] Creating server {server_id}");
    crdt_store.insert_op(founding);
    crdt_store.save_state_snapshot(server_id.clone(), &state);
    // Its founder holds all there is of it.
    super::age_gate::note_settled_at(store_at.0, store_at.1, &server_id);
    super::room_bounds::send_founded(ws_cmd_tx, &state, local_peer_str);

    server_states.insert(server_id.clone(), state);

    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: server_id.clone(),
    });

    // Register the room's catch-up rings straight away: the JOIN ring is registered
    // by MEMBERS on behalf of people who are not members yet, so until it exists a
    // stranger's parked request is dropped rather than buffered. Doing it here makes
    // a server joinable-while-empty from the instant it is created.
    if let Some(state) = server_states.get(&server_id) {
        register_relay_catchup(ws_cmd_tx, state, &server_id, bundle_keypair);
    }

    // Auto-pledge default storage (512 MB) for the owner
    if let Some(state) = server_states.get_mut(&server_id) {
        let default_pledge = 512u64 * 1024 * 1024;
        let _ = author_op(state, crdt_store, &server_id, CrdtPayload::StoragePledgeChanged {
            peer_id: local_peer_str.to_string(),
            pledge_bytes: default_pledge,
        });
        // Before any invite can be made: every invite carries the join key.
        if let Some(secret) = super::sealed_box::new_secret() {
            let secret = crate::crdt::operations::JoinSecret(hex::encode(secret.as_slice()));
            let _ = author_op(state, crdt_store, &server_id, CrdtPayload::JoinKeySet { secret });
        }
        // And names the relay the server lives on.
        if let Some(home) = super::home_relay::missing_home(state) {
            let key = crate::crdt::server_state::HOME_RELAY_KEY.to_string();
            let _ = author_op(state, crdt_store, &server_id, CrdtPayload::ServerSettingChanged { key, value: home });
        }
    }
    if let Some(mls_mgr) = mls {
        match mls_mgr.create_group(&server_id) {
            Ok(()) => persist_mls_state(mls_mgr, crypto_store),
            Err(e) => hollow_log!("[HOLLOW-MLS] Failed to create MLS group: {e}"),
        }
    }

    let _ = event_tx.send(NetworkEvent::ServerCreated {
        server_id: server_id.clone(),
        name,
    }).await;
    // Our online siblings hear of it from `author_join_lock_op`, once its first join
    // lock is on the relay: a sibling's join asked before then finds no lock.
}

// ── Relay offline catch-up registration ──────────────────────────────

/// Register this server's text channels with the relay's per-channel offline ring
/// when the CRDT `relay_catchup_secs` setting is on. Additive and refresh-only: it
/// NEVER clears here, because a member holding a stale CRDT must not wipe a buffer
/// everyone else relies on. Clearing happens only at the Owner/Admin toggle site.
pub(crate) fn register_relay_catchup(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    state: &ServerState,
    server_id: &str,
    master: &crate::identity::native_identity::NativeKeypair,
) {
    let secs = state.relay_catchup_secs();
    // A tombstoned shell is never joined again: its join ring would only replay old answers.
    if secs <= 0 || state.is_deleted() {
        return;
    }
    let mut channels: Vec<String> = state
        .channels
        .values()
        .filter(|c| matches!(c.channel_type, crate::crdt::server_state::ChannelType::Text))
        .map(|c| c.channel_id.clone())
        .collect();
    // The join ring. ALWAYS registered alongside the text channels, because a parked
    // join is deposited by somebody who is not a member yet and can therefore never
    // register the ring itself. That also keeps the list non-empty, so a server with
    // only voice channels still gets its join ring.
    //
    // `relay_catchup_secs == 0` (the owner turned catch-up off) means no ring at
    // all, so a parked join degrades to "pending until co-presence".
    channels.push(super::types::JOIN_TOPIC.to_string());
    let channels: Vec<String> = channels.iter().map(|c| super::ring_auth::topic(state, c)).collect();
    hollow_log!("[HOLLOW-TOPIC] Registering relay catch-up rings for {server_id}: {} channel(s) + the join ring, retention {secs}s", channels.len() - 1);
    // Signed when we hold the lock's change key; unsigned it only keeps the rings
    // the owner, an admin or a mod made from idling out.
    let auth = super::lock_keeper::sign_ring_control(server_id, state, master, secs, false, &channels);
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SetTopicBuffer {
        room_code: server_id.to_string(),
        channels,
        retention_secs: secs,
        clear: false,
        auth,
    });
}

/// Age window (seconds) for a relay topic catch-up request: how far back the relay
/// replays ring frames per channel. Derived from the local watermark plus a
/// 30-minute overlap, because frames older than what we hold are undecryptable
/// (MLS consumed those generations) and were pure SecretReuse noise. 0 = no
/// watermark, so replay the whole retention window.
///
/// Batched over the server and answered on the `CrdtStore` actor's long-lived
/// connection: the per-channel form opened a TRANSIENT `MessageStore` on the event
/// loop, which on iOS is what got the process killed for holding an App Group lock
/// across a suspend (`EXC_CRASH 0xdead10cc`). Pairs come back in `channel_ids` order.
pub(crate) async fn catchup_watermark_ages(
    crdt_store: &CrdtStore,
    server_id: &str,
    channel_ids: Vec<String>,
) -> Vec<(String, i64)> {
    const LOOKBACK_SECS: i64 = 1800;
    if channel_ids.is_empty() {
        return Vec::new();
    }
    let watermarks = crdt_store
        .channel_watermarks(server_id.to_string(), channel_ids.clone())
        .await;
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    channel_ids
        .into_iter()
        .map(|cid| {
            let age = match watermarks.get(&cid) {
                Some(&ts_ms) if ts_ms > 0 => {
                    ((now_ms - ts_ms) / 1000 + LOOKBACK_SECS).max(LOOKBACK_SECS)
                }
                _ => 0,
            };
            (cid, age)
        })
        .collect()
}

/// Ask the relay to replay every Text channel ring in `room` this connection has
/// not pulled yet, for the channels we can actually see.
///
/// ONE definition, called from two places that need identical behaviour: the
/// connect-time sweep in the `RoomMembers` arm, and again after the Welcome that
/// ends a parked join. The second call exists because a returning parked joiner
/// can process `RoomMembers` BEFORE its buffered `SyncResponse` lands, and because
/// any channel frame that replayed before the leaf formed failed to decrypt. Dedup
/// is by message_id. `relay_catchup_done` is the per-connection "already pulled"
/// set, and the caller must clear the room's entries before a re-issue.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn request_channel_catchups(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crdt_store: &CrdtStore,
    state: Option<&ServerState>,
    room: &str,
    local_peer: &str,
    master: &crate::identity::native_identity::NativeKeypair,
    relay_catchup_done: &mut std::collections::HashSet<(String, String)>,
    tag: &str,
) {
    // Gather the channel list and DROP the borrow before crossing the await:
    // the watermark lookup is answered on the CrdtStore actor's long-lived
    // connection, never by opening a SQLCipher handle per channel here.
    let owner = state.and_then(|s| s.anchor_owner());
    let fresh_channels: Vec<String> = match state {
        // A tombstoned shell has no channel anyone still posts to.
        Some(state) if state.relay_catchup_secs() > 0 && !state.is_deleted() => {
            register_relay_catchup(ws_cmd_tx, state, room, master);
            state
                .channels
                .values()
                .filter(|ch| {
                    matches!(ch.channel_type, crate::crdt::server_state::ChannelType::Text)
                        && state.can_see_channel(local_peer, &ch.channel_id)
                })
                .map(|ch| ch.channel_id.clone())
                .filter(|cid| relay_catchup_done.insert((room.to_string(), cid.clone())))
                .collect()
        }
        _ => Vec::new(),
    };
    if fresh_channels.is_empty() {
        return;
    }
    let ages = catchup_watermark_ages(crdt_store, room, fresh_channels).await;
    for (cid, max_age_secs) in ages {
        hollow_log!("[HOLLOW-TOPIC] Catch-up request ({tag}) {room}/{cid} max_age={max_age_secs}s");
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::TopicCatchup {
            room_code: room.to_string(),
            channel_id: super::ring_auth::ring_topic(room, owner.as_deref(), &cid),
            max_age_secs,
            end: false,
        });
    }
}

/// Ask the relay to replay a server room's join ring once per session: a member
/// collects parked asks and the answers to them, a joiner the answer addressed to it.
/// No `max_age`: a join has no watermark, and an old ask is exactly the one wanted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_join_ring_catchup(
    ws_cmd_tx: &WsCmdTx,
    server_states: &ServerStates,
    pending_server_joins: &HashMap<String, PendingJoin>,
    join_hold: &mut super::join_hold::JoinHold,
    relay_catchup_done: &mut std::collections::HashSet<(String, String)>,
    room: &str,
    hidden: bool,
    tag: &str,
) {
    let held = server_states.get(room).filter(|s| !s.is_deleted());
    let member = held.is_some();
    if member {
        join_hold.joined(room, hidden);
    }
    let ring_wanted = held.is_some_and(|s| s.relay_catchup_secs() > 0)
        || pending_server_joins.contains_key(room);
    if !ring_wanted || hidden || !relay_catchup_done.insert((room.to_string(), JOIN_TOPIC.to_string())) {
        return;
    }
    hollow_log!("[HOLLOW-TOPIC] Join-ring catch-up request ({tag}) for {room}");
    let owner = server_states
        .get(room)
        .and_then(|s| s.anchor_owner())
        .or_else(|| pending_server_joins.get(room).and_then(|p| p.owner_pin.clone()));
    let topic = super::ring_auth::ring_topic(room, owner.as_deref(), JOIN_TOPIC);
    // A member judges the parked asks of the replay only after its end.
    if member {
        join_hold.ring_asked(room, &topic);
    }
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::TopicCatchup {
        room_code: room.to_string(),
        channel_id: topic,
        max_age_secs: 0,
        end: member,
    });
}

/// A resumed relay session whose ring overflowed while we were away
/// (`Resumed { gap: true }`, RESUMABLE_SESSIONS_PLAN.md 9.8). What fell out comes back
/// through the catch-ups a fresh session runs (topic rings, server sync, DM gap
/// digests), without a single join. A dropped frame may have been a removal, so every
/// server judges join asks again as a member back from away (HOL-SEC-121).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn repair_after_gap(
    ws_cmd_tx: &WsCmdTx,
    crdt_store: &CrdtStore,
    server_states: &ServerStates,
    ws_room_peers: &WsRoomPeers,
    pending_server_joins: &HashMap<String, PendingJoin>,
    relay_catchup_done: &mut std::collections::HashSet<(String, String)>,
    join_hold: &mut super::join_hold::JoinHold,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    hidden: &(dyn Fn(&str) -> bool + Sync),
    sync_coordinator: &mut SyncCoordinator,
    budget: &mut super::frame_budget::FrameBudget,
    mls: Option<&MlsManager>,
    master: &crate::identity::native_identity::NativeKeypair,
    local_peer: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    relay_catchup_done.clear();
    join_hold.went_away(server_states);
    crdt_resync.op_sync.went_away();
    let rooms: std::collections::BTreeSet<String> =
        server_states.keys().chain(pending_server_joins.keys()).cloned().collect();
    for room in &rooms {
        let hidden = hidden(room);
        if !hidden {
            request_channel_catchups(
                ws_cmd_tx, crdt_store, server_states.get(room), room, local_peer, master, relay_catchup_done, "gap",
            )
            .await;
        }
        request_join_ring_catchup(
            ws_cmd_tx, server_states, pending_server_joins, join_hold, relay_catchup_done, room, hidden, "gap",
        );
    }

    // Whom to ask: the member devices each server room shows us, and the friends' devices
    // in our DM rooms.
    let mut server_peers: Vec<(String, String)> = Vec::new();
    for (sid, state) in server_states {
        if state.is_deleted() || !state.keeps_peer(local_peer) {
            continue;
        }
        for device in ws_room_peers.get(sid).into_iter().flatten() {
            if state.keeps_peer(device) {
                server_peers.push((sid.clone(), device.clone()));
            }
        }
    }
    let mut dm_peers: Vec<String> = ws_room_peers
        .iter()
        .flat_map(|(room, peers)| {
            peers.iter().filter(move |d| *room == dm_room_code(local_peer, &super::resolver::resolve(d)))
        })
        .cloned()
        .collect();
    dm_peers.sort();
    dm_peers.dedup();

    ask_peers_to_fill(
        ws_cmd_tx, server_states, crdt_resync, &server_peers, &dm_peers, join_hold.ask(), Some(sync_coordinator), budget, mls,
        local_peer, db_path, db_passphrase,
    )
    .await;
    hollow_log!(
        "[HOLLOW-SYNC] Gap repair after a resume: {} room(s), {} server peer(s), {} DM peer(s)",
        rooms.len(), server_peers.len(), dm_peers.len(),
    );
}

/// A peer our inbound rate limit dropped frames from, back inside its bucket: ask it
/// again for what those frames may have carried, its channels aside (`drop_repair`
/// asks for those in turn). A stranger shares no DM room or server with us and is asked nothing. Returns
/// (servers asked about, whether its DM history was).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn repair_after_drops(
    peer: &str,
    ws_cmd_tx: &WsCmdTx,
    server_states: &ServerStates,
    ws_room_peers: &WsRoomPeers,
    join_hold: &super::join_hold::JoinHold,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    budget: &mut super::frame_budget::FrameBudget,
    mls: Option<&MlsManager>,
    local_peer: &str,
    db_path: &str,
    db_passphrase: &str,
) -> (usize, bool) {
    let in_room = |room: &str| ws_room_peers.get(room).is_some_and(|peers| peers.contains(peer));
    let server_peers: Vec<(String, String)> = server_states
        .iter()
        .filter(|(sid, state)| !state.is_deleted() && state.keeps_peer(local_peer) && state.keeps_peer(peer) && in_room(sid))
        .map(|(sid, _)| (sid.clone(), peer.to_string()))
        .collect();
    let dm_peers: Vec<String> = in_room(&dm_room_code(local_peer, &super::resolver::resolve(peer)))
        .then(|| peer.to_string())
        .into_iter()
        .collect();
    // No server counts a device whose roster we never got, and that roster may be what
    // the bucket dropped: a device sitting in a room of a server we hold is asked for
    // its profile, which carries it. Once placed, the asks below reach it next time.
    let unplaced = super::drop_repair::unplaced(peer);
    let held_room = server_states
        .iter()
        .find(|(sid, state)| !state.is_deleted() && state.is_member(local_peer) && in_room(sid))
        .map(|(sid, _)| sid.clone());
    if unplaced && let Some(room) = held_room {
        hollow_log!("[HOLLOW-SECURITY] {peer} sits in a server room we hold and we cannot place it: asked its profile");
        super::olm_lane::carry(ws_cmd_tx, peer, Some(&room), &HavenMessage::ProfileRequest, super::olm_lane::NoSession::Queue);
    }
    ask_peers_to_fill(
        ws_cmd_tx, server_states, crdt_resync, &server_peers, &dm_peers, join_hold.ask(), None, budget, mls,
        local_peer, db_path, db_passphrase,
    )
    .await;
    (server_peers.len(), !dm_peers.is_empty())
}

/// Ask each `(server, member device)` for a server sync and its channels, and each
/// friend device for a DM sync behind a gap digest: what fell out comes back from the
/// peers that hold it. The server asks are paced: one per server we share. `rounds` =
/// who asks for the channels (`None` when the caller does).
#[allow(clippy::too_many_arguments)]
async fn ask_peers_to_fill(
    ws_cmd_tx: &WsCmdTx,
    server_states: &ServerStates,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    server_peers: &[(String, String)],
    dm_peers: &[String],
    nonce: u64,
    mut rounds: Option<&mut SyncCoordinator>,
    budget: &mut super::frame_budget::FrameBudget,
    mls: Option<&MlsManager>,
    local_peer: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    let channels: Vec<(String, Vec<String>)> = server_peers
        .iter()
        .map(|(sid, _)| sid.clone())
        .collect::<std::collections::BTreeSet<_>>()
        .into_iter()
        .filter_map(|sid| server_states.get(&sid).map(|s| (sid, s.channels.keys().cloned().collect())))
        .collect();
    let multi_device = !super::resolver::devices_for(local_peer).is_empty();
    let convos: Vec<(String, String)> = dm_peers.iter().map(|d| (d.clone(), super::resolver::resolve(d))).collect();
    let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
    let (channel_ts, anchors) = tokio::task::spawn_blocking(move || {
        let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) else {
            return (HashMap::new(), Vec::new());
        };
        let channel_ts: HashMap<String, Vec<(String, i64)>> = channels
            .into_iter()
            .map(|(sid, cids)| {
                let ts = cids
                    .into_iter()
                    .map(|cid| {
                        let at = store.get_latest_channel_timestamp(&sid, &cid).unwrap_or(None).unwrap_or(0);
                        (cid, at)
                    })
                    .collect();
                (sid, ts)
            })
            .collect();
        let now = std::time::Instant::now();
        // The book is locked per step, never around a digest read (review F2).
        let mut book = super::dm_change_asks::BookAt(&path);
        let anchors: Vec<(String, HavenMessage)> = convos
            .iter()
            .filter_map(|(device, convo)| super::dm_sync::dm_sync_request(&store, &mut book, device, convo, multi_device, now).map(|ask| (device.clone(), ask)))
            .collect();
        (channel_ts, anchors)
    })
    .await
    .unwrap_or_default();

    for (sid, device) in server_peers {
        let Some(state) = server_states.get(sid) else { continue };
        let ask = crdt_resync.sync_ask(state, device, Some(nonce), mls.and_then(|m| m.epoch(sid).ok()));
        super::frame_budget::pace_carried(budget, ws_cmd_tx, local_peer, device, &ask);
        if let Some(rounds) = rounds.as_deref_mut() {
            rounds.register_owed(sid, device, channel_ts.get(sid).cloned().unwrap_or_default());
        }
    }
    for (device, ask) in anchors {
        super::olm_lane::carry(ws_cmd_tx, &device, None, &ask, super::olm_lane::NoSession::Drop);
    }
}

// ── 2. CreateChannel ──────────────────────────────────────────────────

pub(crate) async fn handle_create_channel(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    name: String,
    category: Option<String>,
    channel_type: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // Returns true if the caller should `continue` (skip to next iteration).
    if let Some(state) = server_states.get_mut(&server_id) {
        let local_peer = local_peer_str.to_string();
        if !state.has_permission(&local_peer, Permission::MANAGE_CHANNELS) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot create channel in {server_id}");
            let _ = event_tx.send(NetworkEvent::Error {
                message: "Permission denied: cannot manage channels".to_string(),
            }).await;
            return true;
        }
        // The id came in with the command: the caller already handed it to the
        // UI (see `api::crdt::create_channel`), so minting another one here
        // would leave the layout pointing at a channel that never exists.
        hollow_log!("[HOLLOW-CRDT] Creating channel {channel_id} in server {server_id}");

        let Some(op) = author_op(state, crdt_store, &server_id, CrdtPayload::ChannelAdded {
            channel_id: channel_id.clone(),
            name: name.clone(),
            category: category.clone(),
            channel_type: channel_type.clone(),
        }) else {
            return deny(event_tx, "Permission denied: cannot manage channels").await;
        };

        let _ = event_tx.send(NetworkEvent::ChannelAdded {
            server_id: server_id.clone(),
            channel_id,
            name,
            channel_type,
        }).await;

        broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
        );

        // Relay offline catch-up: a new channel must be in the relay's
        // registration or its messages never buffer. The creator is online
        // right now, so their refresh covers everyone.
        register_relay_catchup(ws_cmd_tx, state, &server_id, bundle_keypair);
    } else {
        let _ = event_tx.send(NetworkEvent::Error {
            message: format!("[CRDT] Server {server_id} not found"),
        }).await;
    }
    false
}

// ── 3. RemoveChannel ──────────────────────────────────────────────────

pub(crate) async fn handle_remove_channel(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelRemoved { channel_id: channel_id.clone() },
        &format!("Removing channel {channel_id}"),
        NetworkEvent::ChannelRemoved { server_id: server_id.clone(), channel_id: channel_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await {
        return true;
    }

    // Option B: tear down the channel's MLS subgroup locally if it had one.
    if server_states.contains_key(&server_id)
        && let Some(mls_mgr) = mls.as_mut()
    {
        let group_key = crate::crypto::subgroup_id(&server_id, &channel_id);
        if mls_mgr.has_group(&group_key) {
            hollow_log!("[HOLLOW-MLS] Channel removed — dropping subgroup {group_key}");
            mls_mgr.remove_group(&group_key);
            crate::node::crypto_handler::persist_mls_state(mls_mgr, crypto_store);
        }
    }
    false
}

// ── 4. RenameServer ───────────────────────────────────────────────────

pub(crate) async fn handle_rename_server(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    new_name: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_SERVER),
        Some("Permission denied: cannot manage server"),
        CrdtPayload::ServerRenamed { new_name: new_name.clone() },
        &format!("Renaming server to '{new_name}'"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 4b. ResetInviteLink ───────────────────────────────────────────────

/// What our invite reset did (HOL-SEC-235).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum InviteReset {
    /// The new key stands and admits.
    Done,
    /// Held until our clock passes the owner's cut (ms): a key set before then would wait.
    Pending(u64),
}

/// Resets held for our clock, by server id: in RAM only, so a restart drops them.
pub(crate) type PendingInviteResets = HashMap<String, u64>;

/// Longest a reset is held for our clock: a recovery is dated at most 10 min ahead of the
/// device that took it, so a wait past this means our own clock is wrong.
const INVITE_RESET_HOLD_MAX_MS: u64 = crate::identity::roster::MAX_FUTURE_SKEW_MS as u64 + 60_000;

pub(crate) const INVITE_RESET_OWNER_ONLY: &str = "Only the owner can reset the invite link";
const INVITE_RESET_FAILED: &str = "Couldn't reset the invite link. Try again.";
const INVITE_RESET_STILL_PAUSED: &str = "Your invite links are still paused. Try resetting the link again in a few minutes.";
const INVITE_RESET_CLOCK: &str = "This device's clock is too far behind to reset the invite link. Check its date and time.";

/// The owner's invite reset: a new join key, so every invite link made before it stops
/// working; the fold makes the lock due to move at once, as a kick does. A key is never
/// set where it would still wait (`ServerState::invite_reset_due_ms`): such a reset is
/// held in `pending` and set by [`reset_due_invite_links`] once our clock passes the cut.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_reset_invite_link(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    pending: &mut PendingInviteResets,
    wall: u64,
) -> Result<InviteReset, &'static str> {
    pending.remove(&server_id);
    let Some(state) = server_states.get(&server_id) else { return Err(INVITE_RESET_FAILED) };
    if !gate_allows(state, local_peer_str, &OpGate::Owner) {
        return Err(INVITE_RESET_OWNER_ONLY);
    }
    if let Some(due) = state.invite_reset_due_ms(wall) {
        if due > wall.saturating_add(INVITE_RESET_HOLD_MAX_MS) {
            return Err(INVITE_RESET_CLOCK);
        }
        hollow_log!("[HOLLOW-CRDT] Invite reset in {server_id} held until our clock passes the owner's cut");
        pending.insert(server_id, due);
        return Ok(InviteReset::Pending(due));
    }
    let Some(secret) = super::sealed_box::new_secret() else { return Err(INVITE_RESET_FAILED) };
    let secret = crate::crdt::operations::JoinSecret(hex::encode(secret.as_slice()));
    let refused = author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Owner,
        None,
        CrdtPayload::JoinKeySet { secret },
        "Resetting the invite link",
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await;
    if refused {
        return Err(INVITE_RESET_FAILED);
    }
    if server_states.get(&server_id).is_none_or(|s| crate::api::crdt::invite_paused_for(s, local_peer_str)) {
        return Err(INVITE_RESET_STILL_PAUSED);
    }
    Ok(InviteReset::Done)
}

/// Sets every held invite reset whose time has come (see [`handle_reset_invite_link`]);
/// the `ServerUpdated` of the key tells the UI the pause lifted, and a UI hearing
/// nothing says so once its own wait runs out.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reset_due_invite_links(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    pending: &mut PendingInviteResets,
    wall: u64,
) {
    let due: Vec<String> = pending.iter().filter(|(_, at)| **at <= wall).map(|(sid, _)| sid.clone()).collect();
    for server_id in due {
        let sid = server_id.clone();
        let out = handle_reset_invite_link(
            server_states, mls, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            server_id, crypto_store, crdt_store, pending, wall,
        ).await;
        if let Err(why) = out {
            hollow_log!("[HOLLOW-CRDT] Held invite reset in {sid} not set: {why}");
        }
    }
}

// ── 5. RenameChannel ──────────────────────────────────────────────────

pub(crate) async fn handle_rename_channel(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    new_name: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelRenamed { channel_id: channel_id.clone(), new_name: new_name.clone() },
        &format!("Renaming channel {channel_id} to '{new_name}'"),
        NetworkEvent::ChannelRenamed { server_id: server_id.clone(), channel_id, new_name },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 6. UpdateServerSetting ────────────────────────────────────────────

pub(crate) async fn handle_update_server_setting(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    key: String,
    value: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) {
    // The same rule every RECEIVER enforces. Without it an unauthorized FFI call
    // applies the op locally, the network rejects it, and our state diverges.
    let denied = if key.starts_with("retention_") {
        "Only the server owner can change how long things are kept"
    } else if key == crate::crdt::server_state::VOICE_TEXT_CHAT_KEY {
        "Permission denied: cannot manage channels"
    } else {
        "Permission denied: changing server settings needs the Manage Server permission"
    };
    if author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Setting(&key, &value),
        Some(denied),
        CrdtPayload::ServerSettingChanged { key: key.clone(), value: value.clone() },
        &format!("Updating setting '{key}'='{value}'"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await {
        return;
    }

    // Relay offline catch-up toggle: (de)register the relay-side ring
    // buffers immediately. Other members refresh on their own next
    // connect; only THIS authoritative toggle site may clear.
    if key == "relay_catchup_secs" {
        if let Some(state) = server_states.get(&server_id) {
            if state.relay_catchup_secs() > 0 {
                register_relay_catchup(ws_cmd_tx, state, &server_id, bundle_keypair);
            } else {
                let auth = super::lock_keeper::sign_ring_control(&server_id, state, bundle_keypair, 0, true, &[]);
                let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SetTopicBuffer {
                    room_code: server_id.clone(),
                    channels: Vec::new(),
                    retention_secs: 0,
                    clear: true,
                    auth,
                });
            }
        }
    }
}

// ── 7. DeleteServer ───────────────────────────────────────────────────

pub(crate) async fn handle_delete_server(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // Only owner can delete a server.
    if let Some(state) = server_states.get(&server_id) {
        let local_peer = local_peer_str.to_string();
        if !state.has_permission(&local_peer, Permission::MANAGE_SERVER) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot delete server {server_id}");
            let _ = event_tx.send(NetworkEvent::Error {
                message: "Permission denied: only the owner can delete the server".to_string(),
            }).await;
            return true;
        }
    }

    hollow_log!("[HOLLOW-CRDT] Deleting server {server_id} (tombstone)");

    // A replicable `ServerDeleted` tombstone op rather than the old missable
    // one-shot broadcast: online members get it via normal gossip, and an OFFLINE
    // member reconciles it on reconnect through SyncRequest/SyncResponse, because
    // the owner RETAINS the tombstone shell and op_log to serve it.
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    let Some(state) = server_states.get_mut(&server_id) else { return false; };
    // Capture the membership BEFORE the tombstone is applied: `ServerDeleted`
    // DRAINS `members` as part of apply, so anything that reads `state.members`
    // afterwards to decide who to tell is iterating an empty map.
    let member_targets: Vec<String> = state
        .members
        .keys()
        .filter(|m| !super::resolver::same_identity(m, local_peer_str))
        .cloned()
        .collect();
    let op = state.create_op(CrdtPayload::ServerDeleted { deleted_at: now_ms });
    let op_json = serde_json::to_string(&op).ok();
    // The MLS copy goes out before the tombstone drains the members it may reach.
    if let Some(op_json) = &op_json
        && mls.as_ref().is_some_and(|m| m.has_group(&server_id))
    {
        let envelope = MessageEnvelope::CrdtOp { sid: server_id.clone(), op_json: op_json.clone() };
        if let Err(e) = send_mls_broadcast(mls.as_mut().unwrap(), ws_cmd_tx, &server_id, &envelope, crypto_store, Some(&*state)) {
            hollow_log!("[HOLLOW-MLS] ServerDeleted MLS broadcast failed: {e}");
        }
    }
    let _ = state.apply_op(&op); // marks shell `deleted`, drains membership, keeps op_log

    // Persist the tombstone shell + the op (op_log is skip_serializing → the op MUST be
    // persisted via insert_op or the owner stops serving it after restart).
    crdt_store.insert_op(op.clone());
    crdt_store.save_state_snapshot(server_id.clone(), state);

    // Fan the tombstone op to remaining members AND to our OWN siblings, which the
    // master-keyed member broadcast excludes.
    //
    // The Olm twin goes out UNCONDITIONALLY, alongside the MLS copy. Sending
    // it only `if !mls_sent` measures the WRONG end of the wire: a member can be
    // perfectly reachable and still unable to read an MLS frame, holding no leaf
    // yet or sitting at a skewed epoch, and neither is visible from here
    // (`feedback_owner_coordinator_mls_recovery`). Duplication is free, because
    // `ServerDeleted` ingest is owner-author validated and `apply_op` is idempotent.
    if let Some(op_json) = op_json {
        let msg = HavenMessage::CrdtOpBroadcast { server_id: server_id.clone(), op_json };
        if let Some(json) = super::olm_lane::carried_json(&msg) {
            super::olm_lane::carry_to_identities(
                ws_cmd_tx, ws_room_peers, member_targets.iter(), local_peer_str, &json,
                super::olm_lane::NoSession::Queue,
            );
        }
        // Siblings get the op directly too: it covers the no-other-member-online case.
        super::olm_lane::carry_to_own_siblings(
            ws_cmd_tx, ws_room_peers, local_peer_str, local_device_id, &msg, super::olm_lane::NoSession::Queue,
        );
    }

    // Tear down our LOCAL MLS group (we're leaving the server) but KEEP the CRDT
    // tombstone shell + signaling registration so we keep serving the tombstone to
    // reconnecting peers. (We no longer hard-delete the server_states entry / DB row.)
    if let Some(mls_mgr) = mls {
        mls_mgr.remove_group(&server_id);
        persist_mls_state(mls_mgr, crypto_store);
    }

    let _ = event_tx.send(NetworkEvent::ServerDeleted {
        server_id,
    }).await;
    false
}

// ── 8. JoinServer ─────────────────────────────────────────────────────

/// Keep the row of a join the user made. One another device of ours announced gets
/// none: a row outlives this run, and boot turns it into a master-signed ask. A join
/// our leave waits on keeps a [`LEAVING_ROW`], whatever `state` the caller names.
pub(crate) fn save_pending_join(crdt_store: &CrdtStore, server_id: &str, pending: &PendingJoin, state: &str, reason: &str) {
    if pending.from_sibling || pending.reentry {
        return;
    }
    let (state, reason) = match &pending.leaving {
        Some(wait) if wait.answered => (LEAVING_ANSWERED_ROW, ""),
        Some(_) => (LEAVING_ROW, ""),
        None => (state, reason),
    };
    crdt_store.upsert_pending_join(pending_join_row(server_id, pending, state, reason));
}

/// The row state of a join our leave waits on: boot rebuilds it to take the answer
/// and leave, and no tile shows it (`PendingJoinRow::shows_tile`).
pub(crate) const LEAVING_ROW: &str = crate::storage::messages::LEAVING_JOIN_STATE;
/// [`LEAVING_ROW`] once an answer came in (`LeaveWait::answered`).
pub(crate) const LEAVING_ANSWERED_ROW: &str = crate::storage::messages::LEAVING_ANSWERED_JOIN_STATE;

/// An answer to a join our leave waits on is held: the row says so, for a restart.
pub(crate) fn note_answer_while_leaving(crdt_store: &CrdtStore, server_id: &str, pending: &mut PendingJoin) {
    if let Some(wait) = pending.leaving.as_mut().filter(|w| !w.answered) {
        wait.answered = true;
        save_pending_join(crdt_store, server_id, pending, LEAVING_ANSWERED_ROW, "");
    }
}

/// The persisted twin of a live [`PendingJoin`], for the CrdtStore actor.
pub(crate) fn pending_join_row(
    server_id: &str,
    pending: &PendingJoin,
    state: &str,
    reason: &str,
) -> crate::storage::messages::PendingJoinRow {
    crate::storage::messages::PendingJoinRow {
        server_id: server_id.to_string(),
        requested_at: pending.requested_at,
        nsfw_confirmed: pending.nsfw_confirmed,
        twitch_proof_json: pending.twitch_proof_json.clone(),
        state: state.to_string(),
        reason: reason.to_string(),
        last_deposited_at: pending.last_deposited_at,
        // Only used on INSERT: the upsert preserves the original on conflict,
        // so a repeat request keeps saying when the user first asked.
        created_at: pending.requested_at,
        // The private half lives in the MLS store, which survives a restart on its
        // own; this is the public half the ring copy carries, and it has to survive
        // with it or a restarted joiner deposits a DIFFERENT package.
        key_package: pending.key_package.clone(),
        owner_pin: pending.owner_pin.clone(),
        join_key: pending.join_key.clone(),
        reply_secret: pending.reply_secret.as_ref().map(|r| r.to_stored()),
        left_at: pending.leaving.as_ref().map_or(0, |w| w.at_ms),
        next_ask_at: if pending.leaving.is_some() { 0 } else { pending.next_ask_at },
        wait_step: i64::from(pending.wait_step),
    }
}

/// Write the parked copy of a request into the server room's `~join` ring, sealed
/// to the server's join key like every copy.
///
/// Rung 2: the ring copy carries the LEAF as well as the membership, so the member
/// that admits it can add us to the MLS group in the same batch.
pub(crate) fn deposit_parked_join(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    our_device: &str,
    pending: &PendingJoin,
) -> bool {
    if pending.leaving.is_some() {
        return false;
    }
    let Some(data) = super::join_lane::request_frame(server_id, our_device, pending, true) else {
        hollow_log!("[HOLLOW-CRDT] No verified join lock for {server_id} yet: nothing deposited in the join ring");
        return false;
    };
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendToRoomTopic {
        room_code: server_id.to_string(),
        topic: super::ring_auth::ring_topic(server_id, pending.owner_pin.as_deref(), super::types::JOIN_TOPIC),
        data,
    });
    hollow_log!(
        "[HOLLOW-CRDT] Deposited parked join for {server_id} (nonce {}) into the join ring",
        pending.requested_at
    );
    true
}

/// Publish a member's answer to a join into the room's `~join` ring.
///
/// Two copies: one sealed to our newest door and the invite key tells the OTHER
/// members the join is resolved (with the admitting op), so a member returning later
/// does not re-serve it; a refusal also goes sealed to the joiner, who may not be here.
pub(crate) fn publish_join_resolution(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    answer: &super::join_lane::Answer<'_>,
    admitted: bool,
    reason: &str,
    op_json: Option<String>,
) {
    let resolved = |op_json| HavenMessage::ServerJoinResolved {
        server_id: answer.server_id.to_string(),
        joiner_master: answer.joiner_master.to_string(),
        requested_at: answer.requested_at,
        admitted,
        reason: reason.to_string(),
        op_json,
    };
    let for_members = answer.sealed_to_members(&resolved(op_json));
    let for_joiner = (!admitted).then(|| answer.sealed_to_joiner(&resolved(None))).flatten();
    for data in [for_members, for_joiner].into_iter().flatten() {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendToRoomTopic {
            room_code: answer.server_id.to_string(),
            topic: answer.join_ring.clone(),
            data,
        });
    }
    hollow_log!("[HOLLOW-CRDT] Published join resolution for {} on {} (admitted {admitted})", answer.joiner_master, answer.server_id);
}

/// The refusal of an ask its joiner withdrew (`ServerJoinWithdrawn`).
pub(crate) const JOIN_WITHDRAWN: &str = "join_withdrawn";

/// A joiner's own withdrawal of its ask, opened from a join box, live or out of the
/// ring: noted in RAM only (`join_withdrawals`), never written, so withdrawals a
/// stranger signs for identities it mints cost no op. An ask it spends that reaches us
/// later is refused and recorded then ([`refuse_withdrawn_ask`]).
pub(crate) fn handle_join_withdrawn(
    server_states: &ServerStates,
    local_peer_str: &str,
    from: &str,
    server_id: &str,
    joiner: &str,
    withdrawal: Box<crate::crdt::operations::JoinWithdrawal>,
) {
    let Some(state) = server_states.get(server_id) else { return };
    if state.is_deleted()
        || !state.is_member(local_peer_str)
        || super::resolver::same_identity(joiner, local_peer_str)
        || state.is_member(joiner)
    {
        return;
    }
    if super::resolver::is_revoked(from) || !withdrawal.verifies(server_id, joiner) {
        hollow_log!("[HOLLOW-SECURITY] Ignoring a join withdrawal from {from} for {joiner} on {server_id}: a revoked sender or not the joiner's own signature");
        return;
    }
    hollow_log!("[HOLLOW-CRDT] {joiner} withdrew its ask for {server_id} (nonce {}): noted", withdrawal.at);
    super::join_withdrawals::note(server_id, joiner, from, withdrawal);
}

/// The withdrawal we noted (`join_withdrawals`) that spends `joiner`'s ask made at
/// `ask_at`, sealed from `ask_sender`, counted only from a sender
/// [`withdrawal_sender_counts`] binds. Kept out of the request handler's frame.
#[inline(never)]
pub(crate) fn withdrawal_noted(
    server_id: &str,
    joiner: &str,
    ask_at: i64,
    roster: Option<&crate::identity::roster::Roster>,
    ask_sender: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Option<Box<crate::crdt::operations::JoinWithdrawal>> {
    super::join_withdrawals::covering(server_id, joiner, ask_at, |sender| {
        withdrawal_sender_counts(sender, joiner, roster, ask_sender, db_path, db_passphrase)
    })
}

/// Whether a withdrawal noted from `sender` counts for an ask of `joiner` carrying
/// `roster` and sealed from `ask_sender`: from a device nobody revoked that the ask's own
/// roster counts, or, for an ask with none (an older client, a roster too big to carry),
/// the very device that sealed the ask. A removed device keeps the master key and can
/// sign one; the resolver never places a stranger's device.
pub(crate) fn withdrawal_sender_counts(
    sender: &str,
    joiner: &str,
    roster: Option<&crate::identity::roster::Roster>,
    ask_sender: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    !super::resolver::is_revoked(sender)
        && match roster {
            Some(list) => list.master == joiner && super::roster_book::carried_member(list, sender, db_path, db_passphrase),
            None => sender == ask_sender,
        }
}

/// Refuse an ask its joiner withdrew (`withdrawal`, a note its roster binds), and,
/// where we may kick the joiner, record the withdrawal as a `JoinWithdrawn` op, so no
/// member admits that ask after this. A member without kick rights refuses only: its
/// record would count for nothing in the fold.
#[allow(clippy::too_many_arguments)]
#[inline(never)]
pub(crate) fn refuse_withdrawn_ask(
    state: &mut ServerState,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    answer: &super::join_lane::Answer<'_>,
    withdrawal: Box<crate::crdt::operations::JoinWithdrawal>,
    catchup_secs: i64,
) {
    let (server_id, joiner, at) = (answer.server_id, answer.joiner_master, withdrawal.at);
    hollow_log!("[HOLLOW-CRDT] Refusing {joiner}'s ask for {server_id} (nonce {}): withdrawn at {at}", answer.requested_at);
    send_join_rejection(ws_cmd_tx, answer, JOIN_WITHDRAWN, true, catchup_secs);
    if state.ask_withdrawn(joiner, at) || !state.can_kick(local_peer_str, joiner) {
        return;
    }
    let Some(op) = author_op(state, crdt_store, server_id, CrdtPayload::JoinWithdrawn { joiner: joiner.to_string(), withdrawal }) else {
        hollow_log!("[HOLLOW-CRDT] Not recording {joiner}'s withdrawal for {server_id}: the rules refuse it here");
        return;
    };
    hollow_log!("[HOLLOW-CRDT] Recorded {joiner}'s withdrawal for {server_id} (nonce {at})");
    broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store);
}

/// Drop the MLS KeyPackage a join will now never use.
///
/// The package's private half sits in the MLS store from the moment it is minted
/// until a Welcome consumes it, so a join ending in a refusal or a discard would
/// leave that material in the persisted storage blob for the life of the install.
/// Best effort: a package we cannot parse is one we did not write.
///
/// Called LAST, after the row and the events: it writes the whole MLS storage blob
/// through the crypto store, on the same SQLCipher file the pending-join row uses.
fn discard_join_key_package(
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    server_id: &str,
    key_package_b64: Option<&str>,
) {
    let Some(kp_b64) = key_package_b64 else { return };
    let Some(mls_mgr) = mls.as_mut() else { return };
    let Ok(kp) = base64::engine::general_purpose::STANDARD.decode(kp_b64) else {
        hollow_log!("[HOLLOW-MLS] Join KeyPackage for {server_id} is not valid base64, nothing to discard");
        return;
    };
    match mls_mgr.discard_key_package(&kp) {
        Ok(()) => {
            super::crypto_handler::persist_mls_state(mls_mgr, crypto_store);
            hollow_log!("[HOLLOW-MLS] Discarded the unused join KeyPackage for {server_id}");
        }
        Err(e) => hollow_log!("[HOLLOW-MLS] Could not discard the join KeyPackage for {server_id}: {e}"),
    }
}

/// The refusal a join gets when it has no join key to seal to: an invite from
/// before the join lane, or a pasted bare server id.
pub(crate) const INVITE_OUTDATED: &str = "invite_outdated";

/// A refusal that is really a QUESTION: the member is asking the joiner for
/// something (NSFW consent, a Twitch proof) and the next request will carry it.
///
/// Handled differently at both ends. The member never writes one into the `~join`
/// ring (a question parked in a TTL buffer is re-served for days), and the joiner
/// never keeps a row for one (a persisted tile pops the same dialog every boot).
pub(crate) fn is_interactive_reason(reason: &str) -> bool {
    reason.starts_with("nsfw_confirm:") || reason.starts_with("twitch_required:")
}

/// ONE place where a refusal lands on the joiner, whichever leg carried it.
///
/// A refusal never ends the join: a member removed a moment ago, or one whose client
/// was changed, can send one, so the ask stays open (row, room, ring copy) and a real
/// admission still completes it. The tile shows the reason until the user discards it.
/// A question (NSFW consent, a Twitch proof) goes to the user once; their answer asks
/// again with it, their cancel discards the ask, and meanwhile it stays open but does
/// not park.
pub(crate) async fn handle_join_refused(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    crdt_store: &CrdtStore,
    server_id: String,
    reason: String,
) {
    let Some(pending) = pending_server_joins.get_mut(&server_id) else { return };
    // A member answered: whatever its word, the server is not over its day's room for us.
    pending.clear_wait();
    // Nobody asked: a dialog, toast or tile would be for a server the user may have left.
    if pending.unasked() {
        hollow_log!("[HOLLOW-CRDT] Join for {server_id} that our other device announced refused: {reason}");
        return;
    }
    if is_interactive_reason(&reason) {
        // Once per ask: every member that reads it asks the same question.
        if !pending.asked {
            hollow_log!("[HOLLOW-CRDT] Join for {server_id} needs an answer from the user: {reason}");
            pending.asked = true;
            let _ = event_tx.send(NetworkEvent::TwitchJoinRejected { server_id, reason }).await;
        }
        return;
    }
    if pending.refused.as_deref() == Some(reason.as_str()) {
        return;
    }
    hollow_log!("[HOLLOW-CRDT] Join for {server_id} refused: {reason}; the ask stays open for a real admission");
    pending.refused = Some(reason.clone());
    let (state, _) = tile_state(pending);
    save_pending_join(crdt_store, &server_id, pending, state, &reason);
    // A join inside its LIVE window keeps today's surfaces: the user is standing in
    // front of the dialog they triggered. A PARKED one is answered hours later with
    // nobody watching, so the tile is the only surface and a toast would be noise.
    if !pending.parked {
        let _ = event_tx.send(NetworkEvent::TwitchJoinRejected {
            server_id: server_id.clone(),
            reason: reason.clone(),
        }).await;
    }
    let _ = event_tx.send(NetworkEvent::PendingJoinUpdated {
        server_id,
        state: "rejected".to_string(),
        reason,
    }).await;
}

/// Refuse a join, by both legs.
///
/// The targeted leg goes to the DETERMINISTIC server room rather than through a
/// presence lookup, so the relay buffers it for an absent joiner and replays it.
///
/// INTERACTIVE reasons are deliberately NOT written into the ring: they are
/// questions, and one parked in a TTL ring re-opens the same dialog for days.
pub(crate) fn send_join_rejection(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    answer: &super::join_lane::Answer<'_>,
    reason: &str,
    settles: bool,
    catchup_secs: i64,
) {
    answer.reply(ws_cmd_tx, &HavenMessage::ServerJoinRejected {
        server_id: answer.server_id.to_string(),
        reason: reason.to_string(),
        requested_at: answer.requested_at,
    });
    // A refusal that leaves the ask open (a question, `rejoin_limit` from a member below
    // staff) writes no resolution: members reading the ring would skip the parked copy
    // that staff may still admit.
    let interactive = is_interactive_reason(reason);
    if answer.requested_at != 0 && settles && !interactive && catchup_secs > 0 {
        publish_join_resolution(ws_cmd_tx, answer, false, reason, None);
    }
}

/// A new join ask's stamp: now, or just past our own last leave of the server while our
/// clock is still behind that leave's stamp (a co-member's clock ahead carries our HLC,
/// and so the leave, past our wall). Members refuse an ask sealed and stamped no later
/// than the leave. Capped at the drift bound the leave itself was held to.
pub(crate) fn ask_stamp(left_at: Option<u64>) -> i64 {
    let now = super::types::now_ms();
    let past_leave = left_at.map_or(now, |left| i64::try_from(left).unwrap_or(i64::MAX).saturating_add(1));
    now.max(past_leave.min(now.saturating_add(crate::crdt::hlc::MAX_DRIFT_MS as i64)))
}

/// Whether a join may start for `server_id`, logging a refusal: it becomes a room, a
/// pending row and an MLS group key, so only a server's own id shape.
pub(crate) fn joinable_server_id(server_id: &str) -> bool {
    let ok = crate::crdt::anchor::valid_server_id(server_id);
    if !ok {
        hollow_log!("[HOLLOW-SECURITY] Not joining {server_id:?}: it is no server id");
    }
    ok
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_join_server(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    server_id: String,
    twitch_proof_json: Option<String>,
    nsfw_confirmed: bool,
    owner_pin: Option<String>,
    // The invite's join key: every copy of the request is sealed to it.
    join_key: String,
    crdt_store: &CrdtStore,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    mls: &Option<MlsManager>,
    crypto_store: &CryptoStore,
    // The KeyPackage and reply key a persisted row already holds ("request again").
    // Reused rather than re-minted, so a re-ask does not orphan what the ring copy
    // already names.
    stored_key_package: Option<String>,
    stored_reply_secret: Option<String>,
    // The leave of ours this ask names and the one it is stamped past (`LeaveBook::ask_floor`).
    ask_floor: super::leave_book::AskFloor,
    db_path: &str,
    db_passphrase: &str,
) {
    if !joinable_server_id(&server_id) {
        return;
    }
    hollow_log!("[HOLLOW-CRDT] Joining server {server_id}");
    // A phone that hides age-restricted servers never consents to one, and knows
    // nothing yet of what this server is.
    let nsfw_confirmed = super::age_gate::join_consent_at(db_path, db_passphrase, &server_id, nsfw_confirmed);
    super::age_gate::unsettle_at(db_path, db_passphrase, &server_id);
    // The request NONCE. Every answer names it, so an answer replayed out of a
    // three-day ring can never resolve the join the user made afterwards.
    let requested_at = ask_stamp(ask_floor.past_ms);
    let Some(ask) = crate::crdt::operations::JoinAsk::sign_rejoin(
        &server_id, requested_at, Some(&join_key), ask_floor.follows.as_ref(), super::types::now_ms(), master_keypair,
    ) else {
        hollow_log!("[HOLLOW-CRDT] Join of {server_id} refused here: its invite's join key is no key");
        return;
    };
    // Our own signed device list, built ONCE and cached for the re-sends. A member
    // serving this from the ring has never been online with us, so it is the only
    // thing that attributes the request to our MASTER rather than to this device.
    let device_list = super::roster_book::join_roster(&master_keypair.peer_id(), device_peer_id, db_path, db_passphrase);
    // The KeyPackage this join will be added with. Minted ONCE per row: a re-ask
    // refreshes the nonce and keeps the package, because the ring may already hold
    // a copy naming it. `mint_key_package` persists the private half immediately,
    // which is what keeps it usable days and one restart later.
    // A self-certifying id pins its own owner; a pin on one would only be noise.
    let owner_pin = owner_pin
        .filter(|_| !crate::crdt::anchor::is_genesis_id(&server_id))
        .or_else(|| pending_server_joins.get(&server_id).and_then(|p| p.owner_pin.clone()));
    // Only a Legacy server seats a joiner from its ring copy, and every door holder reads
    // that copy: a self-certifying id or an owner pin (a checkpoint anchor) carries none.
    let legacy_possible = !crate::crdt::anchor::is_genesis_id(&server_id) && owner_pin.is_none();
    let key_package = stored_key_package.or_else(|| {
        pending_server_joins
            .get(&server_id)
            .and_then(|p| p.key_package.clone())
    }).filter(|_| legacy_possible).or_else(|| {
        if !legacy_possible {
            return None;
        }
        let mls = mls.as_ref()?;
        match super::crypto_handler::mint_group_key_package(mls, crypto_store, &server_id, true) {
            Ok(kp) => Some(base64::engine::general_purpose::STANDARD.encode(kp)),
            Err(e) => {
                hollow_log!("[HOLLOW-MLS] Join KeyPackage mint failed for {server_id}: {e}");
                None
            }
        }
    });
    let reply_secret = stored_reply_secret
        .as_deref()
        .and_then(super::join_lane::ReplySecret::from_stored)
        .or_else(|| pending_server_joins.get(&server_id).and_then(|p| p.reply_secret.clone()))
        .or_else(super::join_lane::ReplySecret::new);
    // Who is asking rides inside the sealed request, so no member needs an Olm
    // session with a stranger to learn a name.
    let card = super::profile_card::own_card(master_keypair, db_path, db_passphrase);
    let avatar_b64 = card
        .as_ref()
        .and_then(|c| super::profile_card::own_avatar(&c.master, db_path, db_passphrase))
        .filter(|b| b.len() <= JOIN_AVATAR_MAX_BYTES)
        .map(|b| base64::engine::general_purpose::STANDARD.encode(b))
        .unwrap_or_default();
    let mut pending = PendingJoin {
        twitch_proof_json: twitch_proof_json.clone(),
        nsfw_confirmed,
        requested_at,
        parked: false,
        last_deposited_at: 0,
        device_list,
        key_package,
        owner_pin,
        ask: Some(ask),
        join_key: Some(join_key),
        reply_secret,
        // A lock read a moment ago for this same join still holds.
        lock: pending_server_joins.get(&server_id).and_then(|p| p.lock.clone()).filter(|l| l.fresh()),
        card,
        avatar_b64,
        follows_leave: ask_floor.follows,
        opened_at: requested_at,
        ..Default::default()
    };
    pending.sign_withdrawal(&server_id, master_keypair);
    // Persist BEFORE anything can go wrong: a crash inside the 15s live window
    // still leaves a row the boot path picks up, and a join that completes
    // deletes it.
    save_pending_join(crdt_store, &server_id, &pending, "pending", "");

    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::JoinRoom {
        room_code: server_id.clone(),
    });

    // Every copy is sealed to the door the relay's lock names: with none read yet,
    // the answer to the ask sends them.
    if pending.lock.is_some() {
        if let Some(room_peers) = ws_room_peers.get(&server_id) {
            for peer in room_peers.iter() {
                if super::join_lane::send_request(ws_cmd_tx, &server_id, device_peer_id, &mut pending, peer) {
                    hollow_log!("[HOLLOW-CRDT] Sent join request to {peer} for {server_id}");
                }
            }
        }
    } else {
        request_join_lock(ws_cmd_tx, &server_id, &mut pending);
    }
    pending_server_joins.insert(server_id.clone(), pending);
    // If no peers found yet, the PeerJoined/RoomMembers handler
    // will pick up pending_server_joins and send the request then.

    // Members serve a join through their elected coordinator, and that election
    // reads each member's OWN presence view, so a coordinator whose socket has just
    // died can be elected by everyone and answer for nobody. The re-send a window
    // later is served by every member, degrading to the old fan-out instead of a failure.
    arm_join_retry(cmd_tx, &server_id, requested_at, JOIN_RETRY_WINDOW);

    // Both windows. The short one parks only when the relay has told us the room is
    // empty; the long one is the authority for everything else. Either is a no-op
    // once the join has completed or been discarded.
    for (window, only_if_empty) in [
        (JOIN_EMPTY_ROOM_WINDOW, true),
        (JOIN_LIVE_WINDOW, false),
    ] {
        let timeout_cmd_tx = cmd_tx.clone();
        let timeout_sid = server_id.clone();
        tokio::spawn(async move {
            tokio::time::sleep(window).await;
            let _ = timeout_cmd_tx.send(NodeCommand::CheckPendingJoinTimeout {
                server_id: timeout_sid,
                only_if_empty,
                opened_at: requested_at,
            }).await;
        });
    }
}

/// Largest avatar a live join request carries; a bigger one arrives once we are in.
const JOIN_AVATAR_MAX_BYTES: usize = 256 * 1024;

/// How long members get to serve an ask before it goes out again, counted from the
/// first copy that went out.
const JOIN_RETRY_WINDOW: Duration = Duration::from_secs(4);

/// Look at the ask opened at `opened_at` again after `after` ([`handle_retry_pending_join`]).
fn arm_join_retry(cmd_tx: &mpsc::Sender<NodeCommand>, server_id: &str, opened_at: i64, after: Duration) {
    let cmd_tx = cmd_tx.clone();
    let server_id = server_id.to_string();
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let _ = cmd_tx.send(NodeCommand::RetryPendingJoin { server_id, opened_at }).await;
    });
}

/// Between two asks for the lock of a server we are joining, unless an answer waits.
const JOIN_LOCK_ASK_GAP: Duration = Duration::from_secs(1);
/// Unanswered asks we keep track of.
const MAX_LOCK_ASKS: usize = 32;

/// The row state a pending join's tile shows: a refusal keeps its reason.
pub(crate) fn tile_state(pending: &PendingJoin) -> (&'static str, String) {
    match &pending.refused {
        Some(reason) => ("rejected", reason.clone()),
        None => ("pending", String::new()),
    }
}

/// Ask the relay for the join lock of a server we are joining.
pub(crate) fn request_join_lock(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    pending: &mut PendingJoin,
) {
    if pending.lock_asked_at.is_some_and(|t| t.elapsed() < JOIN_LOCK_ASK_GAP) {
        return;
    }
    ask_join_lock(ws_cmd_tx, server_id, pending);
}

fn ask_join_lock(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    pending: &mut PendingJoin,
) {
    // A sync re-entry never reads a lock: the door it would open is the cut-off device's.
    if pending.sync_reentry() {
        return;
    }
    let now = std::time::Instant::now();
    pending.lock_asked_at = Some(now);
    if pending.lock_asks.len() >= MAX_LOCK_ASKS {
        pending.lock_asks.pop_front();
    }
    pending.lock_asks.push_back(now);
    let owner = pending.owner_pin.clone().unwrap_or_default();
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LockGet { locks: vec![(server_id.to_string(), owner)] });
}

/// An answer to our join counts only against a read of the lock asked after it
/// arrived: that read reflects every removal before it, so an answer from the door
/// of someone removed by then is never taken. Returns false when it is not kept.
pub(crate) fn hold_join_answer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    pending: &mut PendingJoin,
    held: HeldAnswer,
) -> bool {
    if pending.held.len() >= MAX_HELD_ANSWERS && !make_room_for_answer(&mut pending.held, &held.from) {
        return false;
    }
    pending.held.push(held);
    ask_join_lock(ws_cmd_tx, server_id, pending);
    true
}

/// A full hold gives up the oldest answer of the sender holding the most, counting the
/// newcomer, whose own share loses on a tie: anyone can send these before any read
/// judges them, so one flooding sender only ever pushes out its own. False when the
/// newcomer would be the only one of its share and so is the one refused.
fn make_room_for_answer(held: &mut Vec<HeldAnswer>, from: &str) -> bool {
    let share = |who: &str| held.iter().filter(|h| h.from == who).count();
    let mine = share(from) + 1;
    let heaviest = held.iter().map(|h| h.from.as_str()).filter(|w| *w != from).max_by_key(|w| share(w));
    let loser = match heaviest {
        Some(other) if share(other) > mine => other.to_string(),
        _ if mine > 1 => from.to_string(),
        _ => return false,
    };
    let Some(oldest) = held.iter().position(|h| h.from == loser) else { return false };
    held.remove(oldest);
    true
}

/// The relay's lock for a server we are joining: verified back to the owner the id
/// or the invite names, it is what every copy is sealed to and the oldest door an
/// answer may come from. The first one we read sends the copies that waited for it.
/// Returns the answers that waited for it, to be judged again.
pub(crate) fn handle_join_lock_chain(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    crdt_store: &CrdtStore,
    our_device: &str,
    server_id: &str,
    links: Vec<super::join_lock::LockLink>,
    hidden: bool,
) -> Vec<HeldAnswer> {
    let Some(pending) = pending_server_joins.get_mut(server_id) else { return Vec::new() };
    let asked = pending.lock_asks.pop_front();
    if super::join_lock::verify_chain(server_id, &links, pending.owner_pin.as_deref()).is_none() {
        hollow_log!("[HOLLOW-CRDT] No join lock for {server_id} we can verify yet ({} link(s) on the relay); waiting for a member to put it back", links.len());
        return Vec::new();
    }
    let first = pending.lock.is_none();
    pending.lock = Some(super::join_lock::VerifiedLock { links, checked_at: std::time::Instant::now() });
    // A wait that ran out asks once, on the read it asked for; otherwise only the first
    // read sends, and not inside a wait.
    let live = std::mem::take(&mut pending.live_reask);
    let asks = live || (first && !pending.waits_to_ask(super::types::now_ms()));
    if asks && !pending.stops_asking() {
        // A locked room hides its members from a joiner: ask the whole room.
        if hidden && super::join_lane::send_request_to_room(ws_cmd_tx, server_id, our_device, pending) {
            hollow_log!("[HOLLOW-CRDT] Sent our join request for {server_id} to the whole room");
        }
        for peer in ws_room_peers.get(server_id).into_iter().flatten() {
            if super::join_lane::send_request(ws_cmd_tx, server_id, our_device, pending, peer) {
                hollow_log!("[HOLLOW-CRDT] Sent join request to {peer} for {server_id}");
            }
        }
    }
    if pending.parked && pending.last_deposited_at == 0 && deposit_parked_join(ws_cmd_tx, server_id, our_device, pending) {
        pending.last_deposited_at = super::types::now_ms();
        let (state, reason) = tile_state(pending);
        save_pending_join(crdt_store, server_id, pending, state, &reason);
    }
    let Some(asked) = asked else { return Vec::new() };
    let (ready, waiting) = std::mem::take(&mut pending.held).into_iter().partition(|h| h.arrived_at <= asked);
    pending.held = waiting;
    ready
}

/// How often a join with no lock yet, or with answers waiting on one, asks again.
const JOIN_LOCK_REASK: Duration = Duration::from_secs(15);

/// Joins still missing a lock, or holding answers for one, ask the relay again: a
/// member coming back puts the chain back, and a held answer waits on the reply.
pub(crate) fn reask_join_locks(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) {
    for (server_id, pending) in pending_server_joins.iter_mut() {
        // A join our leave waits on asks nobody, so it reads the lock only to judge.
        let waiting = (pending.lock.is_none() && pending.leaving.is_none()) || !pending.held.is_empty();
        if waiting && pending.lock_asked_at.is_none_or(|t| t.elapsed() >= JOIN_LOCK_REASK) {
            request_join_lock(ws_cmd_tx, server_id, pending);
        }
    }
}

/// A parked join's live asks wait (HOL-SEC-264): one with no wait running starts one, and
/// one whose wait ran out asks once more under a new nonce, live only, once the lock read
/// it asks for comes back. No ring copy and no `reasked_for`: the ring keeps its copy and
/// the stale-door re-ask stays once per lock.
pub(crate) fn ask_waiting_joins_again(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crdt_store: &CrdtStore,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    now_ms: i64,
) {
    for (server_id, pending) in pending_server_joins.iter_mut() {
        // A refused tile asks as it did before any wait; a question waits for the user.
        if !pending.parked || pending.refused.is_some() || pending.stops_asking() || pending.unasked() {
            continue;
        }
        if pending.next_ask_at == 0 {
            pending.start_wait(now_ms);
        } else if now_ms >= pending.next_ask_at {
            hollow_log!("[HOLLOW-CRDT] Our wait to join {server_id} ran out; asking once more");
            pending.ask_again(server_id, now_ms, master_keypair);
            pending.live_reask = true;
            pending.start_wait(now_ms.saturating_add(JOIN_LIVE_WINDOW.as_millis() as i64));
            ask_join_lock(ws_cmd_tx, server_id, pending);
        } else {
            continue;
        }
        save_pending_join(crdt_store, server_id, pending, "pending", "");
    }
}

/// An answer to our join came from a door older than the relay's newest: from a
/// member who answered just before the lock moved, or from someone it moved to shut
/// out. Ask again, once per lock, sealed to the newest door under a new nonce, so a
/// member answers from that door (one that already admitted us sends our state).
/// A join our leave waits on asks once more in all, and only on an answer that
/// `admits` us: a member may count us, and only that answer lets the leave reach it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reask_join(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    crdt_store: &CrdtStore,
    server_id: &str,
    our_device: &str,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    pending: &mut PendingJoin,
    hidden: bool,
    admits: bool,
) {
    let Some(tip) = pending.lock.as_ref().and_then(|l| l.newest()).map(|l| l.n) else { return };
    // An answer came, if from an older door: the waits start over.
    pending.clear_wait();
    let for_leave = admits && pending.leaving.as_ref().is_some_and(|w| !w.reasked);
    if (pending.stops_asking() && !for_leave) || pending.reasked_for == Some(tip) {
        return;
    }
    hollow_log!("[HOLLOW-CRDT] Asking again to join {server_id} from join lock {tip}");
    pending.reasked_for = Some(tip);
    if let Some(wait) = pending.leaving.as_mut() {
        wait.reasked = true;
    }
    pending.ask_again(server_id, super::types::now_ms(), master_keypair);
    if hidden {
        super::join_lane::send_request_to_room(ws_cmd_tx, server_id, our_device, pending);
    }
    for peer in ws_room_peers.get(server_id).into_iter().flatten() {
        super::join_lane::send_request(ws_cmd_tx, server_id, our_device, pending, peer);
    }
    if pending.parked && deposit_parked_join(ws_cmd_tx, server_id, our_device, pending) {
        pending.last_deposited_at = super::types::now_ms();
    }
    let (state, reason) = tile_state(pending);
    save_pending_join(crdt_store, server_id, pending, state, &reason);
}

/// A device came into the room of a server we are joining: ask it, or first read the
/// lock, which a member coming back may just have put back on the relay.
pub(crate) fn send_pending_request(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    our_device: &str,
    pending: &mut PendingJoin,
    target: &str,
) {
    if pending.stops_asking() || pending.waits_to_ask(super::types::now_ms()) {
        return;
    }
    if super::join_lane::send_request(ws_cmd_tx, server_id, our_device, pending, target) {
        hollow_log!("[HOLLOW-CRDT] Sent pending join request to {target} for {server_id}");
    } else {
        request_join_lock(ws_cmd_tx, server_id, pending);
    }
}

/// What becomes of a sealed answer to our join.
pub(crate) enum JoinAnswer {
    Open(Box<HavenMessage>),
    /// From a door older than the relay's newest: see `reask_join`. `admits` when its
    /// box opens to a sync answer, which only an admission sends.
    Stale { admits: bool },
    Dropped,
}

/// An answer held until a read of the lock asked after it arrived: it counts only
/// from the newest door that read shows. One from an older door is from someone
/// that door no longer admits, or from a member who answered just before the lock
/// moved; it is never read, only a reason to ask again.
pub(crate) fn judge_join_answer(pending: &PendingJoin, server_id: &str, our_device: &str, held: &HeldAnswer) -> JoinAnswer {
    let (Some(reply), Some(tip)) = (pending.reply_secret.as_ref(), pending.lock.as_ref().and_then(|l| l.newest())) else {
        return JoinAnswer::Dropped;
    };
    let open_with = |door: [u8; 32]| {
        super::join_lane::open_for_joiner(reply, &door, server_id, &held.from, our_device, held.n, &held.eph, &held.ct)
    };
    if held.n == tip.n {
        return tip.door_key().and_then(open_with).map_or(JoinAnswer::Dropped, |msg| JoinAnswer::Open(Box::new(msg)));
    }
    let from_its_door = if held.n < tip.n { super::sealed_box::key_from_text(&held.door).and_then(open_with) } else { None };
    let Some(msg) = from_its_door else {
        return JoinAnswer::Dropped;
    };
    hollow_log!("[HOLLOW-SECURITY] Dropped an answer to our join of {server_id} from {} sealed from door {}, the relay's newest is {}", held.from, held.n, tip.n);
    JoinAnswer::Stale { admits: matches!(msg, HavenMessage::SyncResponse { .. }) }
}

/// What a join about to complete leaves behind for `recent_join_answer`.
pub(crate) fn recent_join_of(pending: &PendingJoin) -> Option<RecentJoin> {
    Some(RecentJoin {
        reply: pending.reply_secret.clone()?,
        door: pending.lock.as_ref()?.newest()?.clone(),
        until: std::time::Instant::now() + RECENT_JOIN_WINDOW,
    })
}

/// After an answer to our join was dispatched: when it completed the join, keep
/// taking that join's answers for a while.
pub(crate) fn note_completed_join(
    recent: &mut HashMap<String, RecentJoin>,
    pending_server_joins: &HashMap<String, PendingJoin>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    server_id: &str,
    joining: Option<RecentJoin>,
) {
    let Some(joining) = joining else { return };
    if !pending_server_joins.contains_key(server_id) && server_states.get(server_id).is_some_and(|s| s.is_member(local_peer_str)) {
        recent.insert(server_id.to_string(), joining);
    }
}

/// Write a join lock op and send it to every member and our own other devices.
#[allow(clippy::too_many_arguments)]
pub(crate) fn author_join_lock_op(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    local_device_id: &str,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    server_id: &str,
    payload: CrdtPayload,
) {
    let Some(state) = server_states.get_mut(server_id) else { return };
    let first_lock = !state.join_lock.has_lock();
    let Some(op) = author_op(state, crdt_store, server_id, payload) else {
        hollow_log!("[HOLLOW-CRDT] A join lock op for {server_id} did not pass our own rules");
        return;
    };
    broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store);
    // A new server's siblings are in no room of it yet, so this is how they learn it
    // exists.
    if first_lock && state.join_lock.has_lock() {
        announce_server_to_own_devices(ws_cmd_tx, local_peer_str, local_device_id, server_id, state);
    }
}

/// Tell every other device our roster counts about a server we belong to, offline ones
/// included: pinned to our inbox, an absent device gets it from the relay's buffer when
/// it next joins, with neither this device nor any member online by then.
pub(crate) fn announce_server_to_own_devices(
    ws_cmd_tx: &WsCmdTx,
    local_master: &str,
    local_device: &str,
    server_id: &str,
    state: &ServerState,
) -> usize {
    // A shell kept after our leave would have the sibling re-add our identity; the
    // recovery hold (8.8 class 3) keeps announcing.
    if state.is_deleted() || !state.keeps_peer(local_master) {
        return 0;
    }
    let own_inbox = format!("inbox:{local_master}");
    let announce = HavenMessage::SiblingServerAnnounce {
        server_id: server_id.to_string(),
        owner: state.anchor_owner(),
        join_key: state.join_public_text(),
        fresh: true,
    };
    let devices: Vec<String> = super::resolver::devices_for(local_master)
        .into_iter()
        .filter(|d| d != local_device && !super::resolver::is_revoked(d))
        .collect();
    for device in &devices {
        super::olm_lane::carry(ws_cmd_tx, device, Some(&own_inbox), &announce, super::olm_lane::NoSession::Queue);
    }
    if !devices.is_empty() {
        hollow_log!("[HOLLOW-CRDT] Announced server {server_id} to {} sibling device(s), online or not", devices.len());
    }
    devices.len()
}

/// Ask each device our roster counts that the relay did not list in our inbox as we
/// came back for its state. One sitting in its session's grace still lists us when it
/// resumes, so it never sees us arrive: the ask waits in its session and it answers.
/// A late ask is dropped as stale. Returns how many were asked.
pub(crate) fn ask_absent_siblings(
    ws_cmd_tx: &WsCmdTx,
    local_master: &str,
    local_device: &str,
    present: &std::collections::HashSet<String>,
) -> usize {
    let own_inbox = format!("inbox:{local_master}");
    let devices: Vec<String> = super::resolver::devices_for(local_master)
        .into_iter()
        .filter(|d| d != local_device && d != local_master && !present.contains(d) && !super::resolver::is_revoked(d))
        .collect();
    for device in &devices {
        super::olm_lane::carry(
            ws_cmd_tx, device, Some(&own_inbox), &HavenMessage::SiblingStateSyncRequest, super::olm_lane::NoSession::Drop,
        );
    }
    if !devices.is_empty() {
        hollow_log!("[HOLLOW-SYNC] Back in our inbox: asked {} absent sibling device(s) for their state", devices.len());
    }
    devices.len()
}

/// A sync answer to a join that completed a moment ago, from the door we verified:
/// a real admission arriving after a stale one merges into it.
pub(crate) fn recent_join_answer(
    recent: &mut HashMap<String, RecentJoin>,
    server_id: &str,
    our_device: &str,
    held: &HeldAnswer,
) -> Option<HavenMessage> {
    let now = std::time::Instant::now();
    recent.retain(|_, r| r.until > now);
    let join = recent.get(server_id).filter(|r| r.door.n == held.n)?;
    let msg = super::join_lane::open_for_joiner(
        &join.reply, &join.door.door_key()?, server_id, &held.from, our_device, held.n, &held.eph, &held.ct,
    )?;
    matches!(msg, HavenMessage::SyncResponse { .. }).then_some(msg)
}

// ── 8b. RetryPendingJoin ──────────────────────────────────────────────

/// Re-send a still-pending `ServerJoinRequest` to every peer in the server room, a
/// window after its first copy went out. Members gate the FIRST request to their
/// elected coordinator; a repeat inside their retry window is served by all of them,
/// so this is what rescues a join whose elected coordinator turned out to be gone.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_retry_pending_join(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    our_device: &str,
    server_id: String,
    opened_at: i64,
    hidden: bool,
) {
    let Some(pending) = pending_server_joins.get_mut(&server_id) else { return };
    if pending.opened_at != opened_at || pending.stops_asking() || pending.waits_to_ask(super::types::now_ms()) {
        return;
    }
    let waited = pending.first_sent_at.map_or(Duration::ZERO, |t| t.elapsed());
    if waited < JOIN_RETRY_WINDOW {
        // A parked join has no timer: a member coming back serves it.
        if !pending.parked {
            arm_join_retry(cmd_tx, &server_id, opened_at, JOIN_RETRY_WINDOW - waited);
        }
        return;
    }
    let room_peers = ws_room_peers.get(&server_id);
    hollow_log!(
        "[HOLLOW-CRDT] Join for {server_id} still pending after the coordinator window — re-asking {} peer(s){}",
        room_peers.map_or(0, |p| p.len()),
        if hidden { " and the room that hides them" } else { "" },
    );
    // A locked room shows a joiner none of its members, so the room is asked instead.
    if hidden {
        super::join_lane::send_request_to_room(ws_cmd_tx, &server_id, our_device, pending);
    }
    for peer in room_peers.into_iter().flatten() {
        super::join_lane::send_request(ws_cmd_tx, &server_id, our_device, pending, peer);
    }
}

// ── 9. ChangeRole ─────────────────────────────────────────────────────

pub(crate) async fn handle_change_role(
    server_states: &mut HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    gossip_overlays: &mut HashMap<String, super::gossip::GossipOverlay>,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    peer_id: String,
    new_role: String,
    crdt_store: &CrdtStore,
) -> bool {
    if let Some(state) = server_states.get_mut(&server_id) {
        let local_peer = local_peer_str.to_string();
        let new_member_role = crate::crdt::operations::MemberRole::from_str(&new_role);

        if !state.can_change_role(&local_peer, &peer_id, &new_member_role) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot change {peer_id} to {new_role} in {server_id}");
            return deny(event_tx, &format!("Permission denied: cannot change role to {new_role}")).await;
        }

        hollow_log!("[HOLLOW-CRDT] Changing role of {peer_id} to {new_role} in {server_id}");
        // The payload priority is wire-compat metadata for old clients that merge
        // priority-first; current merge is pure HLC LWW, so demotions land because
        // the op is later, and `can_change_role` carries the authority.
        let author_role = state.get_role(&local_peer);
        let Some(op) = author_op(state, crdt_store, &server_id, CrdtPayload::RoleChanged {
            peer_id: peer_id.clone(),
            role: new_member_role,
            priority: author_role.priority(),
        }) else {
            return deny(event_tx, &format!("Permission denied: cannot change role to {new_role}")).await;
        };

        let _ = event_tx.send(NetworkEvent::RoleChanged {
            server_id: server_id.clone(),
            peer_id: peer_id.clone(),
            new_role: new_role.clone(),
        }).await;

        // Role-change has no MLS copy, and the member broadcast skips our
        // identity, so the helper also fans to our OWN siblings.
        broadcast_op_with_fan(
            ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, local_device_id, &op,
        );
    }
    false
}

// ── 10. KickMember ────────────────────────────────────────────────────

pub(crate) async fn handle_kick_member(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    olm: &mut OlmManager,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    peer_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if let Some(state) = server_states.get_mut(&server_id) {
        if !state.can_kick(local_peer_str, &peer_id) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot kick {peer_id} from {server_id}");
            return deny(event_tx, "Permission denied: cannot kick this member").await;
        }

        hollow_log!("[HOLLOW-CRDT] Kicking member {peer_id} from {server_id}");
        // Collect broadcast targets BEFORE apply_op removes the member.
        let targets = other_member_targets(state, local_peer_str);
        let Some(op) = author_op(state, crdt_store, &server_id, CrdtPayload::MemberRemoved {
            peer_id: peer_id.clone(),
            seen: None,
        }) else {
            return deny(event_tx, "Permission denied: cannot kick this member").await;
        };

        let _ = event_tx.send(NetworkEvent::MemberLeft {
            server_id: server_id.clone(),
            peer_id: peer_id.clone(),
        }).await;

        // Kicked peer is skipped — it gets MemberKickBroadcast instead.
        broadcast_removal_op(
            ws_cmd_tx, ws_room_peers, &targets, Some(&peer_id),
            local_peer_str, local_device_id, &server_id, &op,
        );
        carry_kick_notice(ws_cmd_tx, ws_room_peers, &server_id, &peer_id, &op);

        if let Some(mls_mgr) = mls {
            mls_remove_identity_and_broadcast(
                mls_mgr, event_tx, ws_cmd_tx, crypto_store, &server_id, &peer_id,
                true, false, crate::node::crypto_handler::is_anchor_owner(state, local_peer_str),
                &format!("Removed all leaves of {peer_id} from MLS group, epoch rotated"),
            ).await;

            // Option B: also drop the kicked identity from every restricted-channel
            // subgroup so it loses access there too (not just the server group).
            let target_master = super::resolver::resolve(&peer_id);
            crate::node::crypto_handler::remove_identity_from_subgroups(
                mls_mgr, event_tx, ws_cmd_tx, crypto_store,
                state, &server_id, &target_master, local_peer_str,
            ).await;
        }
    }
    false
}

// ── 10a. RevokeDevice (Step 7) ────────────────────────────────────────

/// Revoke one of OUR OWN devices (manual, lost or stolen). Bumps our master-signed
/// device list with the target tombstoned, re-broadcasts it so friends stop
/// encrypting to the revoked device, and returns every removed device id (the target
/// first) so the caller drops their Olm sessions and MLS leaves. `None` when rejected.
/// Our roster changed: hand it first to each device in `first` on the relay lane (a
/// removed device has no session left, and an approved one may have none yet), then
/// announce it to every peer we share a room with.
#[allow(clippy::too_many_arguments)]
pub(crate) fn announce_roster_change(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    device_peer_id: &str,
    is_invisible: bool,
    first: &[String],
    db_path: &str,
    db_passphrase: &str,
) {
    if let Some(roster) = super::roster_book::own_roster(local_peer_str, db_path, db_passphrase) {
        for target in first {
            super::crypto_handler::send_message_to_peer(
                ws_cmd_tx, ws_room_peers, target,
                HavenMessage::RosterNotice { roster: roster.clone() },
            );
        }
        // Every co-member hears it in each server room, so a member who is no contact
        // learns the change before folding anything the removed device writes.
        if let Ok(data) = serde_json::to_vec(&HavenMessage::RosterNotice { roster }) {
            super::roster_book::notice_into_server_rooms(ws_cmd_tx, &data, server_states.keys());
        }
    }
    // The relay hears it too, so a device this change removed loses our inbox now.
    super::roster_book::show_relay(ws_cmd_tx, local_peer_str, db_path, db_passphrase);
    let peers: Vec<String> = ws_room_peers.values().flat_map(|p| p.iter().cloned()).collect();
    let mut told: std::collections::HashSet<String> = std::collections::HashSet::new();
    for pid in peers {
        if pid == local_peer_str || pid == device_peer_id || first.contains(&pid) || !told.insert(pid.clone()) {
            continue;
        }
        super::social::send_own_profile_to_peer(
            ws_cmd_tx, ws_room_peers, server_states,
            local_peer_str, master_keypair, &pid,
            is_invisible, db_path, db_passphrase,
        );
    }
}

/// This device removes `target_device` from our roster, or refuses its pending join,
/// signed into our roster here only: the settling and its marks leave before the
/// removal does (section 8.3 steps 3 to 5), through [`publish_revocation`].
#[allow(clippy::too_many_arguments)]
pub(crate) async fn revoke_device_locally(
    event_tx: &mpsc::Sender<NetworkEvent>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    target_device: &str,
    mode: super::roster_book::RemoveMode,
    with_dependents: bool,
    db_path: &str,
    db_passphrase: &str,
) -> Option<Vec<String>> {
    match super::roster_book::remove(master_keypair, device_keypair, target_device, mode, with_dependents, db_path, db_passphrase) {
        Ok((_, _, gone)) => Some(gone),
        Err(e) => {
            let _ = event_tx.send(NetworkEvent::Error { message: e }).await;
            None
        }
    }
}

/// Publish a removal [`revoke_device_locally`] signed; the removed devices learn it
/// first, while the relay still routes to them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn publish_revocation(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    master_peer_str: &str,
    local_peer_str: &str,
    device_peer_id: &str,
    is_invisible: bool,
    gone: &[String],
    db_path: &str,
    db_passphrase: &str,
) {
    announce_roster_change(
        ws_cmd_tx, ws_room_peers, server_states, master_keypair, local_peer_str,
        device_peer_id, is_invisible, gone, db_path, db_passphrase,
    );
    let _ = event_tx.send(NetworkEvent::DeviceListUpdated {
        master_peer_id: master_peer_str.to_string(),
    }).await;
}

/// Section 8.2 on the remover, before a retire's removal is published: every server we
/// hold (or `only` that one) gets the `DeviceRetired` ops naming what that device wrote
/// there and we folded, so its history keeps counting once the removal reaches a member.
#[allow(clippy::too_many_arguments)]
pub(crate) fn retire_device_ops(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device: &str,
    only: Option<&str>,
    posts_of: &dyn Fn(&str) -> Option<i64>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) {
    for (server_id, state) in server_states.iter_mut() {
        if only.is_some_and(|s| s != server_id)
            || super::conference::is_conference_sid(server_id)
            || state.is_deleted()
            || !state.is_member(local_peer_str)
        {
            continue;
        }
        for payload in state.retire_payloads(local_peer_str, device, posts_of(server_id)) {
            let Some(op) = author_op(state, crdt_store, server_id, payload) else {
                hollow_log!("[HOLLOW-CRDT] Our own rules refuse the retire of {device} in {server_id}");
                break;
            };
            broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store);
        }
        if state.current_owner().as_deref() == Some(local_peer_str) {
            co_sign_marks(state, mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, local_peer_str, device_keypair, server_id, device, None, crypto_store, crdt_store);
        }
    }
}

/// Section 8.5: our device co-signs the settle marks a removed device signed, so they
/// keep counting once it does not.
#[allow(clippy::too_many_arguments)]
fn co_sign_marks(
    state: &mut ServerState,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: &str,
    removed: &str,
    before: Option<(u64, &crate::crdt::settle::SeenAt)>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) {
    for stamp in state.co_sign_stamps(removed, &device_keypair.peer_id(), before) {
        let Some((op, ingested)) = state.author_settle_sign(&stamp, device_keypair) else { continue };
        crdt_store.persist(ingested.delta(server_id));
        crdt_store.save_state_snapshot(server_id.to_string(), state);
        broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store);
    }
}

/// Section 8.3 after a lost-or-stolen removal of `dropped` (the device and the vouchees
/// removed with it) as of `t_ms`: every server we own past the cut gets a settling from
/// its restore point, every other one our retires naming what those devices did that we
/// stored before T. `before` holds each server's view from before the removal. Returns
/// each settling with the members it brought back (`floor::FloorDesk::note_settled`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn settle_lost_devices(
    server_states: &mut ServerStates,
    before: &HashMap<String, std::sync::Arc<crate::crdt::authority::AuthorityView>>,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    dropped: &[String],
    t_ms: u64,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    db_path: &str,
    db_passphrase: &str,
) -> Vec<(String, std::collections::BTreeSet<String>, Vec<crate::crdt::operations::CrdtOp>)> {
    let mut settled = Vec::new();
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return settled };
    let roster = store.load_roster(local_peer_str).ok().flatten();
    for (server_id, state) in server_states.iter_mut() {
        if !state.cut || super::conference::is_conference_sid(server_id) || state.is_deleted() || !state.is_member(local_peer_str) {
            continue;
        }
        let Some(view) = before.get(server_id) else { continue };
        let owner = state.current_owner().as_deref() == Some(local_peer_str);
        // HOL-SEC-216: our records start at or after T, so they cannot tell what the
        // lost device did before it. Nothing is written; a server we own restores from
        // members' witnesses instead.
        if !super::restore_flow::records_reach_t(&store, state, t_ms as i64) {
            hollow_log!("[HOLLOW-CRDT] {server_id} first held here after T: not settled from our records");
            if owner {
                super::restore_flow::note_lost_restore(&store, state, local_peer_str, t_ms as i64);
            }
            continue;
        }
        let t_ms = state.lost_t(t_ms);
        let seen = store.op_seen_ms(server_id).unwrap_or_default();
        let mut ops = Vec::new();
        if owner {
            for device in dropped {
                co_sign_marks(
                    state, mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, local_peer_str, device_keypair, server_id, device,
                    Some((t_ms, &seen)), crypto_store, crdt_store,
                );
            }
            let Some(roster) = roster.clone() else { continue };
            let keys_after_ms = super::roster_book::keys_after_ms(&store, &roster, dropped);
            let settling = crate::crdt::settle::Settling { before: view.clone(), dropped, t_ms, seen: &seen, roster, home: super::ws_client::relay_home(), keys_after_ms };
            let counted = super::floor::counted_members(state);
            let written = write_settling(state, server_id, &settling, local_peer_str, device_keypair, crdt_store);
            settled.push((server_id.clone(), super::floor::settled_newcomers(&counted, state, local_peer_str), written.clone()));
            ops.extend(written);
        } else {
            for device in dropped {
                for payload in state.lost_retire_payloads(local_peer_str, device, t_ms, &seen) {
                    match author_op(state, crdt_store, server_id, payload) {
                        Some(op) => ops.push(op),
                        None => hollow_log!("[HOLLOW-CRDT] Our own rules refuse the retire of {device} in {server_id}"),
                    }
                }
            }
        }
        for op in &ops {
            broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, op, crypto_store);
        }
    }
    settled
}

/// Our settling of `server_id` as our new base, persisted; the ops to publish.
fn write_settling(
    state: &mut ServerState,
    server_id: &str,
    settling: &crate::crdt::settle::Settling<'_>,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    crdt_store: &CrdtStore,
) -> Vec<crate::crdt::operations::CrdtOp> {
    let Some((settled, ingested)) = state.author_settling(local_peer_str, settling, device_keypair) else {
        hollow_log!("[HOLLOW-CRDT] Could not settle {server_id} after the removal");
        return Vec::new();
    };
    for i in &ingested {
        crdt_store.persist(i.delta(server_id));
    }
    crdt_store.save_state_snapshot(server_id.to_string(), state);
    settled
}

/// Section 8.3, two settlings at once: on a server we own where a counted sibling's
/// settling off our base's line drops a device ours does not, one settling for both, a
/// child of the winner. `tried` keeps each rival set to one attempt.
#[allow(clippy::too_many_arguments)]
pub(crate) fn merge_rival_settlings(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    event_tx: &EventTx,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    db_path: &str,
    db_passphrase: &str,
    tried: &mut std::collections::HashSet<String>,
) {
    for (server_id, state) in server_states.iter_mut() {
        if !state.cut || super::conference::is_conference_sid(server_id) || state.is_deleted() || state.current_owner().as_deref() != Some(local_peer_str) {
            continue;
        }
        let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
        let Some((dropped, t_ms)) = rival_merge_due(state, &store) else { continue };
        let ids: Vec<String> = state.rival_settles.iter().map(|st| st.id()).collect();
        if !tried.insert(format!("{server_id}:{}", ids.join(","))) {
            continue;
        }
        if tried.len() > 256 {
            tried.clear();
        }
        let Some(roster) = store.load_roster(local_peer_str).ok().flatten() else { return };
        let seen = store.op_seen_ms(server_id).unwrap_or_default();
        let before = state.view_counting(local_peer_str, &dropped);
        let keys_after_ms = super::roster_book::keys_after_ms(&store, &roster, &dropped);
        let settling = crate::crdt::settle::Settling { before, dropped: &dropped, t_ms, seen: &seen, roster, home: super::ws_client::relay_home(), keys_after_ms };
        for op in write_settling(state, server_id, &settling, local_peer_str, device_keypair, crdt_store) {
            broadcast_op_mls_first(mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, server_id, &op, crypto_store);
        }
    }
}

/// The rival settlings `state` owes a merge of, while this device held the server before
/// their T: a sibling that did merges, our records cannot (HOL-SEC-216).
fn rival_merge_due(state: &ServerState, store: &crate::storage::MessageStore) -> Option<(Vec<String>, u64)> {
    let (dropped, t_ms) = state.merged_settling()?;
    super::restore_flow::held_before(store, state, t_ms as i64).then_some((dropped, t_ms))
}

/// Section 8.2 step 1 (M4): before a retire, ask member identities of every server we hold
/// past the cut (and the retiring device itself, which holds its own ops); returns per
/// server how many identities other than ours were asked.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_retire_round(
    server_states: &ServerStates,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    frame_budget: &mut super::frame_budget::FrameBudget,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    local_peer_str: &str,
    device_peer_id: &str,
    retiring: &str,
    lost_t_ms: Option<u64>,
) -> Vec<(String, usize)> {
    let mut asked = Vec::new();
    for (server_id, state) in server_states {
        if !state.cut || super::conference::is_conference_sid(server_id) || state.is_deleted() || !state.is_member(local_peer_str) {
            continue;
        }
        let mut room: Vec<&String> = ws_room_peers.get(server_id).into_iter().flatten().filter(|d| state.is_member(d)).collect();
        room.sort();
        let mut identities: Vec<String> = Vec::new();
        let mut devices: Vec<&String> = Vec::new();
        for d in room {
            // A retiring device hands over what only it holds; a lost one is never asked.
            if d == retiring {
                if lost_t_ms.is_none() {
                    devices.push(d);
                }
                continue;
            }
            let identity = super::resolver::resolve(d);
            if super::resolver::same_identity(d, local_peer_str) || identities.contains(&identity) || identities.len() >= super::retire_round::ASKED {
                continue;
            }
            identities.push(identity);
            devices.push(d);
        }
        // Section 8.3 step 1: a lost removal's asks name the restore point R as their base,
        // so answerers send what R does not dominate.
        let restore = lost_t_ms.and_then(|t| state.restore_for(t));
        for device in devices {
            let ask = match &restore {
                Some(r) => crdt_resync.sync_ask_on_base(state, device, None, r, Default::default()),
                None => crdt_resync.sync_ask(state, device, None, None),
            };
            super::frame_budget::pace_carried(frame_budget, ws_cmd_tx, device_peer_id, device, &ask);
        }
        asked.push((server_id.clone(), identities.len()));
    }
    asked
}

// ── 10a2. ResetDeviceLists (full sibling teardown) ───────────────────

/// This device removes every other device and pending join, and each learns it
/// first. Returns the removed ids, or `None` when we were already the only one.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_reset_device_lists(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    master_peer_str: &str,
    local_peer_str: &str,
    device_peer_id: &str,
    is_invisible: bool,
    db_path: &str,
    db_passphrase: &str,
) -> Option<Vec<String>> {
    let removed = match super::roster_book::remove_all_others(
        master_keypair, device_keypair, db_path, db_passphrase,
    ) {
        Ok((_, _, removed)) => removed,
        Err(_) => {
            // Nothing to remove: still refresh the UI so it reflects the clean state.
            let _ = event_tx.send(NetworkEvent::DeviceListUpdated {
                master_peer_id: master_peer_str.to_string(),
            }).await;
            return None;
        }
    };
    announce_roster_change(
        ws_cmd_tx, ws_room_peers, server_states, master_keypair, local_peer_str,
        device_peer_id, is_invisible, &removed, db_path, db_passphrase,
    );
    let _ = event_tx.send(NetworkEvent::DeviceListUpdated {
        master_peer_id: master_peer_str.to_string(),
    }).await;
    Some(removed)
}

/// This device vouches for a device asking to join (a restored backup), which learns
/// it first.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_approve_device(
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    device_peer_id: &str,
    is_invisible: bool,
    target_device: String,
    db_path: &str,
    db_passphrase: &str,
) {
    if let Err(e) = super::roster_book::vouch(
        master_keypair, device_keypair, &target_device, db_path, db_passphrase,
    ) {
        let _ = event_tx.send(NetworkEvent::Error { message: e }).await;
        return;
    }
    announce_roster_change(
        ws_cmd_tx, ws_room_peers, server_states, master_keypair, local_peer_str,
        device_peer_id, is_invisible, std::slice::from_ref(&target_device), db_path, db_passphrase,
    );
    let _ = event_tx.send(NetworkEvent::DeviceListUpdated {
        master_peer_id: local_peer_str.to_string(),
    }).await;
}

// ── 10b. LeaveServer ─────────────────────────────────────────────────

/// Whether our leave of a server we hold drops it here with no op: our fold no longer
/// counts us (a recovery's settling dropped us, or with a hold open the owner said so,
/// HOL-SEC-286), so our own rules refuse any leave op (only a member authors), and nobody
/// can be told. Asked only where no join of ours may still land
/// ([`leave_waits_for_join`]). A member, one a hold's kept ops seat included, always
/// writes its signed leave.
pub(crate) fn leaves_without_op(state: &ServerState, local_master: &str) -> bool {
    !state.is_member(local_master)
}

/// How our own app lists a server we hold.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum OwnListing {
    Member,
    /// We held a membership here that our own fold no longer counts: a recovery's
    /// settling dropped us (the owner told us, HOL-SEC-286, or our fold says so with no
    /// hold open). Listed with a Leave.
    HeldOut,
    /// HOL-SEC-286: a recovery hold keeps our seat while our fold does not count us on
    /// its own; we wait to learn whether the settling keeps us. No posting; a Leave is kept.
    Restoring,
    Hidden,
}

/// The local rows [`own_listing`] reads besides the state (HOL-SEC-286).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub(crate) struct ListingMarks {
    /// An owner's notice that the settling dropped us marks this hold.
    pub(crate) settled_out: bool,
    /// Our leave waits for the hold's outcome (a kept leave).
    pub(crate) leave_pending: bool,
}

/// We held a membership in `state` that our own fold no longer counts: the state a
/// recovery started from listed us, a rebuild refused our own admission, or our record's
/// last event admits us. A declined join's batch, which never admitted us, holds none.
pub(crate) fn held_membership(state: &ServerState, local_master: &str) -> bool {
    state.recovery.as_ref().is_some_and(|r| r.pre.is_member(local_master))
        || state.refused_own_admission(local_master)
        || matches!(state.events_of(local_master).last(), Some(crate::crdt::members::MemberEvent::Admit { .. }))
}

/// [`OwnListing`] of `server_id` for `local_master`. `joining`: a join of ours is pending,
/// whose fold lacks us until its admission folds (its tile stands in for the server).
pub(crate) fn own_listing(server_id: &str, state: &ServerState, local_master: &str, joining: bool, marks: ListingMarks) -> OwnListing {
    if state.is_deleted() {
        return OwnListing::Hidden;
    }
    // A kept leave hides the server at once, a part A member's too.
    if marks.leave_pending {
        return OwnListing::Hidden;
    }
    if marks.settled_out {
        return OwnListing::HeldOut;
    }
    // A state with no members yet is a fresh one mid-bootstrap.
    if state.members.is_empty() || state.is_member(local_master) {
        return OwnListing::Member;
    }
    // A meeting is no listed server, and a Legacy one has no recovery to settle.
    if joining
        || super::conference::is_conference_sid(server_id)
        || state.anchor() == crate::crdt::server_state::Anchor::Legacy
    {
        return OwnListing::Hidden;
    }
    // A removal of us the recovery may still undo (R33-11) has its own banner and Leave.
    if state.recovery.as_ref().is_some_and(|r| r.shell.is_some()) {
        return OwnListing::Member;
    }
    // The hold keeps our seat: a settling that keeps us and one that drops us look the
    // same here until the owner says (HOL-SEC-286).
    if state.in_recovery() && state.recovery_hold(None, local_master) != crate::crdt::hold::Hold::Out {
        return OwnListing::Restoring;
    }
    // The silent re-ask (M2) is about to readmit us: hidden until it does, as before.
    if state.may_reask_admission(local_master) {
        return OwnListing::Hidden;
    }
    if held_membership(state, local_master) { OwnListing::HeldOut } else { OwnListing::Hidden }
}

/// Whether a join we gave up takes `state` with it: our app would list nothing of it
/// once the join is gone (a batch that folded while the join was pending, a skeleton
/// with no members yet). A counted member, a server listed held out or restoring, and a
/// kept leave stay.
pub(crate) fn discard_drops_state(server_id: &str, state: &ServerState, local_master: &str, marks: ListingMarks) -> bool {
    !marks.leave_pending && (state.members.is_empty() || own_listing(server_id, state, local_master, false, marks) == OwnListing::Hidden)
}

/// [`own_listing`] of every server the event loop holds, a pending join of ours judged as
/// joining.
pub(crate) fn own_listings(
    server_states: &HashMap<String, ServerState>,
    pending_server_joins: &HashMap<String, PendingJoin>,
    local_master: &str,
    desk: &super::settled_out::Desk,
) -> Vec<(String, OwnListing)> {
    server_states
        .iter()
        .map(|(sid, state)| {
            (sid.clone(), own_listing(sid, state, local_master, pending_server_joins.contains_key(sid), desk.marks(sid, state, local_master)))
        })
        .collect()
}

/// TEST-ONLY: our own rules refuse our next leave op, as an over-share author's would.
#[cfg(test)]
pub(crate) static REFUSE_OUR_LEAVE: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

fn own_leave_refused_for_test() -> bool {
    #[cfg(test)]
    if REFUSE_OUR_LEAVE.load(std::sync::atomic::Ordering::Relaxed) {
        return true;
    }
    false
}

/// How long a leave keeps the state and groups a join it met adopted, waiting for that
/// join to land. Past [`JOIN_LIVE_WINDOW`] in tests too, so a join the user left
/// reaches its park point.
pub(crate) const LEAVE_WAITS_FOR_JOIN: Duration = Duration::from_secs(if cfg!(test) { 20 } else { 90 });

/// How long a join our leave waits on stays for its answer (quiet once
/// [`LEAVE_WAITS_FOR_JOIN`] is over): our ask can sit in the relay's offline buffer for
/// a member that went away, and the answer in ours, each at most the relay's longest
/// retention (7 days). Past both, nothing the relay holds can still admit us.
pub(crate) const LEAVING_JOIN_KEEPS: Duration = Duration::from_secs(14 * 24 * 3600);

/// Whether a join our leave waits on is past [`LEAVING_JOIN_KEEPS`] at `now_ms`.
pub(crate) fn leaving_join_expired(left_at_ms: i64, now_ms: i64) -> bool {
    now_ms.saturating_sub(left_at_ms) >= LEAVING_JOIN_KEEPS.as_millis() as i64
}

/// Whether our leave must wait for `pending` to land: a member may already count us
/// (our ask went out live, an answer waits for its lock read, a state we adopted lists
/// us, or a re-entry a friend named us in), and only a member's signed leave ends that,
/// while our own fold refuses any leave op until the admission folds here. A parked ask
/// nobody answered yet, one never sent and a sibling's announce end at once.
pub(crate) fn leave_waits_for_join(pending: &PendingJoin, adopted: bool) -> bool {
    !pending.from_sibling
        && (adopted || pending.reentry || !pending.held.is_empty() || (pending.first_sent_at.is_some() && !pending.parked))
}

/// Our own leave ends a join of ours still pending for the server, as a discard does:
/// no join of ours may outlive our leave. The room is left to the leave, whose book
/// may still need it. The row goes even with no join left: a landed one keeps its
/// `leaving` row until this leave.
#[allow(clippy::too_many_arguments)]
async fn end_join_for_our_leave(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    shared_joins: &mut super::shared_servers::Joins,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    our_device: &str,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    server_id: &str,
) {
    shared_joins.forget(server_id);
    crdt_store.delete_pending_join(server_id.to_string());
    let Some(mut pending) = pending_server_joins.remove(server_id) else { return };
    hollow_log!("[HOLLOW-CRDT] Our leave of {server_id} ends the join of ours still pending");
    // A member coming back may still read our ask out of the ring: it is withdrawn.
    super::join_lane::withdraw(ws_cmd_tx, server_id, our_device, &mut pending);
    if pending.leaving.is_none() {
        let _ = event_tx.send(NetworkEvent::PendingJoinUpdated {
            server_id: server_id.to_string(),
            state: "discarded".to_string(),
            reason: String::new(),
        }).await;
    }
    discard_join_key_package(mls, crypto_store, server_id, pending.key_package.as_deref());
}

/// Joins our leave waits on, once [`LEAVE_WAITS_FOR_JOIN`] is over. One whose adopted
/// state counts us leaves as a member now. Any other stays quiet for its answer,
/// holding no state or group it adopted, but its row and room, until
/// [`LEAVING_JOIN_KEEPS`]: then it ends, with its room unless a leave book needs it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn end_joins_our_leave_outwaited(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    server_states: &mut HashMap<String, ServerState>,
    shared_joins: &mut super::shared_servers::Joins,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    leave_book: &mut super::leave_book::LeaveBook,
    local_master: &str,
    our_device: &str,
) {
    let now_ms = super::types::now_ms();
    let (mut due, mut expired) = (Vec::new(), Vec::new());
    for (sid, wait) in pending_server_joins.iter().filter_map(|(sid, p)| Some((sid, p.leaving.as_ref()?))) {
        if leaving_join_expired(wait.at_ms, now_ms) {
            expired.push(sid.clone());
        } else if !wait.outwaited && wait.since.elapsed() >= LEAVE_WAITS_FOR_JOIN {
            due.push(sid.clone());
        }
    }
    for sid in due {
        if server_states.get(&sid).is_some_and(|s| s.is_member(local_master)) {
            hollow_log!("[HOLLOW-CRDT] The state the join our leave of {sid} waited on adopted counts us: leaving it as a member");
            pending_server_joins.remove(&sid);
            leave_book.leave_on_landing(&sid);
            continue;
        }
        hollow_log!("[HOLLOW-CRDT] The join our leave of {sid} waited on has not landed: it waits quietly for its answer");
        if let Some(wait) = pending_server_joins.get_mut(&sid).and_then(|p| p.leaving.as_mut()) {
            wait.outwaited = true;
        }
        drop_adopted_state(server_states, mls, event_tx, crypto_store, crdt_store, &sid).await;
    }
    for sid in expired {
        hollow_log!("[HOLLOW-CRDT] The join our leave of {sid} waited on never landed: ending it");
        end_join_for_our_leave(pending_server_joins, shared_joins, event_tx, ws_cmd_tx, our_device, mls, crypto_store, crdt_store, &sid).await;
        drop_adopted_state(server_states, mls, event_tx, crypto_store, crdt_store, &sid).await;
        if !leave_book.holds_room(&sid) {
            let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: sid.clone() });
            super::relay_denial::forget(&sid);
        }
    }
}

/// The state a join our leave waits on adopted, with its groups, here and stored: the
/// room stays for the answer.
async fn drop_adopted_state(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    sid: &str,
) {
    let Some(state) = server_states.remove(sid) else { return };
    if let Some(mls_mgr) = mls {
        mls_mgr.remove_group(sid);
        for cid in state.subgroup_channel_ids() {
            mls_mgr.remove_group(&crate::crypto::subgroup_id(sid, &cid));
        }
        persist_mls_state(mls_mgr, crypto_store);
    }
    crdt_store.delete_server(sid.to_string());
    let _ = event_tx.send(NetworkEvent::ServerDeleted { server_id: sid.to_string() }).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_leave_server(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    leave_book: &mut super::leave_book::LeaveBook,
    door: Option<(u64, zeroize::Zeroizing<[u8; 32]>)>,
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    shared_joins: &mut super::shared_servers::Joins,
) -> bool {
    // The owner is fixed for the server's life, so the only way out is a delete.
    if server_states.get(&server_id).is_some_and(|s| s.get_role(local_peer_str) == crate::crdt::operations::MemberRole::Owner) {
        hollow_log!("[HOLLOW-CRDT] Owner cannot leave server {server_id}");
        return deny(event_tx, "You own this server, so you can't leave it, only delete it.").await;
    }
    let member = server_states.get(&server_id).is_some_and(|s| s.is_member(local_peer_str));
    let adopted = server_states.contains_key(&server_id);
    if !member
        && let Some(pending) = pending_server_joins.get_mut(&server_id).filter(|p| leave_waits_for_join(p, adopted))
    {
        // No join of ours may outlive our leave, and a member may count us already: the
        // join lands quietly and the leave runs then (`leave_book.leave_on_landing`). Its
        // row stays as `leaving`, so a restart still takes the answer; its KeyPackage
        // goes, since no group of a server we left may seat us.
        if pending.leaving.is_none() {
            hollow_log!("[HOLLOW-CRDT] Our leave of {server_id} waits for the join it met to land");
            let mut wait = LeaveWait::new(super::types::now_ms());
            wait.answered = !pending.held.is_empty();
            pending.leaving = Some(wait);
            pending.clear_wait();
            // A member that has not admitted us yet never will; one that has, the leave answers.
            super::join_lane::withdraw(ws_cmd_tx, &server_id, local_device_id, pending);
            shared_joins.forget(&server_id);
            discard_join_key_package(mls, crypto_store, &server_id, pending.key_package.take().as_deref());
            save_pending_join(crdt_store, &server_id, pending, LEAVING_ROW, "");
            let _ = event_tx.send(NetworkEvent::PendingJoinUpdated {
                server_id: server_id.clone(),
                state: "discarded".to_string(),
                reason: String::new(),
            }).await;
        }
        return true;
    }
    if let Some(state) = server_states.get_mut(&server_id) {
        if leaves_without_op(state, local_peer_str) {
            hollow_log!("[HOLLOW-CRDT] Our fold of {server_id} no longer counts us: dropping it here without a leave op");
            end_join_for_our_leave(pending_server_joins, shared_joins, event_tx, ws_cmd_tx, local_device_id, mls, crypto_store, crdt_store, &server_id).await;
            if let Some(mls_mgr) = mls {
                mls_mgr.remove_group(&server_id);
                for cid in state.subgroup_channel_ids() {
                    mls_mgr.remove_group(&crate::crypto::subgroup_id(&server_id, &cid));
                }
                persist_mls_state(mls_mgr, crypto_store);
            }
            return drop_left_server(server_states, event_tx, ws_cmd_tx, crdt_store, leave_book, server_id).await;
        }

        hollow_log!("[HOLLOW-CRDT] Leaving server {server_id}");
        // Collect broadcast targets BEFORE apply_op removes us.
        let targets = other_member_targets(state, local_peer_str);
        state.witness_own_ask(local_peer_str);
        let authored = if own_leave_refused_for_test() {
            None
        } else {
            author_op(state, crdt_store, &server_id, CrdtPayload::MemberRemoved {
                peer_id: local_peer_str.to_string(),
                seen: None,
            })
        };
        let Some(op) = authored else {
            return deny(event_tx, "You can't leave this server right now").await;
        };
        end_join_for_our_leave(pending_server_joins, shared_joins, event_tx, ws_cmd_tx, local_device_id, mls, crypto_store, crdt_store, &server_id).await;

        // Leaving is an identity-level action: our own devices drop the server on it
        // at once. The members get it from the leave book, which keeps the op, the room
        // and its door until the owner holds it: until then the server counts us.
        if let Ok(op_json) = serde_json::to_string(&op) {
            let msg = HavenMessage::CrdtOpBroadcast { server_id: server_id.clone(), op_json };
            super::olm_lane::carry_to_every_own_device(ws_cmd_tx, ws_room_peers, local_peer_str, local_device_id, &msg);
        }
        let opened = super::leave_book::opened_by(Some(state), local_peer_str);
        if let Some(dropped) = leave_book.begin(&server_id, &op, state.anchor_owner(), targets, door, local_device_id, opened) {
            let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: dropped });
        }

        // MLS: remove ALL of OUR leaves from the group (this device + any sibling
        // device's leaf — leaving the server means none of our devices stay).
        if let Some(mls_mgr) = mls {
            mls_remove_identity_and_broadcast(
                mls_mgr, event_tx, ws_cmd_tx, crypto_store, &server_id, local_peer_str,
                false, true, crate::node::crypto_handler::is_anchor_owner(state, local_peer_str),
                &format!("Left MLS group for {server_id}"),
            ).await;

            // Option B: drop every restricted-channel subgroup locally too. We're
            // leaving the whole server, so we discard the keys; remaining members
            // sweep our now-stale leaves on their next reconcile/KeyPackage.
            for cid in state.subgroup_channel_ids() {
                let gk = crate::crypto::subgroup_id(&server_id, &cid);
                if mls_mgr.has_group(&gk) {
                    mls_mgr.remove_group(&gk);
                }
            }
            persist_mls_state(mls_mgr, crypto_store);
        }
    } else {
        end_join_for_our_leave(pending_server_joins, shared_joins, event_tx, ws_cmd_tx, local_device_id, mls, crypto_store, crdt_store, &server_id).await;
    }

    drop_left_server(server_states, event_tx, ws_cmd_tx, crdt_store, leave_book, server_id).await
}

/// The local half of a leave: the state, its room (unless a leave still to hand on keeps
/// it) and its stored rows go, and the UI drops the server.
async fn drop_left_server(
    server_states: &mut HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crdt_store: &CrdtStore,
    leave_book: &super::leave_book::LeaveBook,
    server_id: String,
) -> bool {
    server_states.remove(&server_id);
    if !leave_book.holds_room(&server_id) {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom {
            room_code: server_id.clone(),
        });
    }
    crdt_store.delete_server(server_id.clone());

    let _ = event_tx.send(NetworkEvent::ServerDeleted {
        server_id,
    }).await;
    false
}

// ── 10c. BanMember ──────────────────────────────────────────────────

pub(crate) async fn handle_ban_member(
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    peer_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if let Some(state) = server_states.get_mut(&server_id) {
        if !state.can_ban(local_peer_str, &peer_id) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot ban {peer_id} from {server_id}");
            return deny(event_tx, "Permission denied: cannot ban this member").await;
        }

        hollow_log!("[HOLLOW-CRDT] Banning member {peer_id} from {server_id}");
        // Collect broadcast targets BEFORE apply_op removes the member.
        let targets = other_member_targets(state, local_peer_str);
        let Some(op) = author_op(state, crdt_store, &server_id, CrdtPayload::MemberBanned {
            peer_id: peer_id.clone(),
            seen: None,
        }) else {
            return deny(event_tx, "Permission denied: cannot ban this member").await;
        };

        let _ = event_tx.send(NetworkEvent::MemberLeft {
            server_id: server_id.clone(),
            peer_id: peer_id.clone(),
        }).await;

        // Banned peer is skipped — it gets MemberKickBroadcast instead.
        broadcast_removal_op(
            ws_cmd_tx, ws_room_peers, &targets, Some(&peer_id),
            local_peer_str, local_device_id, &server_id, &op,
        );
        carry_kick_notice(ws_cmd_tx, ws_room_peers, &server_id, &peer_id, &op);

        if let Some(mls_mgr) = mls {
            mls_remove_identity_and_broadcast(
                mls_mgr, event_tx, ws_cmd_tx, crypto_store, &server_id, &peer_id,
                true, false, crate::node::crypto_handler::is_anchor_owner(state, local_peer_str),
                &format!("Removed all leaves of banned {peer_id} from MLS group"),
            ).await;

            // Option B: also drop the banned identity from every restricted-channel subgroup.
            let target_master = super::resolver::resolve(&peer_id);
            crate::node::crypto_handler::remove_identity_from_subgroups(
                mls_mgr, event_tx, ws_cmd_tx, crypto_store,
                state, &server_id, &target_master, local_peer_str,
            ).await;
        }
    }
    false
}

// ── 10d. UnbanMember ────────────────────────────────────────────────

pub(crate) async fn handle_unban_member(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    peer_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::KICK_MEMBERS),
        Some("Permission denied: cannot unban members"),
        CrdtPayload::MemberUnbanned { peer_id: peer_id.clone() },
        &format!("Unbanning member {peer_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 10d-bis. Moderation trio: mute / slow mode / media-only ──────────

/// Server-wide mute (read-only member). `expires_at` = epoch ms, u64::MAX = permanent.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_mute_member(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    peer_id: String,
    expires_at: u64,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // Mutes are master-keyed (multi-device): normalize if a device id slipped in.
    let target_master = super::resolver::resolve(&peer_id);
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::CanMute(&target_master),
        Some("Permission denied: cannot mute this member"),
        CrdtPayload::MemberMuted { peer_id: target_master.clone(), expires_at },
        &format!("Muting member {target_master} until {expires_at}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_unmute_member(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    peer_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    let target_master = super::resolver::resolve(&peer_id);
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::KICK_MEMBERS),
        Some("Permission denied: cannot unmute members"),
        CrdtPayload::MemberUnmuted { peer_id: target_master.clone() },
        &format!("Unmuting member {target_master}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_set_channel_slow_mode(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    seconds: u32,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelSlowModeChanged { channel_id: channel_id.clone(), seconds },
        &format!("Setting slow_mode={seconds}s on {channel_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_set_channel_media_only(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    media_only: bool,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelMediaOnlyChanged { channel_id: channel_id.clone(), media_only },
        &format!("Setting media_only={media_only} on {channel_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

/// Mark a channel NSFW, or lift the mark (#137). Boxed in this frame: the event loop's own
/// has no room left for one more authoring future in a Windows debug build.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_set_channel_nsfw<'a>(
    server_states: &'a mut ServerStates,
    mls: &'a mut Option<MlsManager>,
    event_tx: &'a EventTx,
    ws_cmd_tx: &'a WsCmdTx,
    ws_room_peers: &'a WsRoomPeers,
    gossip_overlays: &'a mut GossipOverlays,
    local_peer_str: &'a str,
    server_id: String,
    channel_id: String,
    nsfw: bool,
    crypto_store: &'a CryptoStore,
    crdt_store: &'a CrdtStore,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(async move {
        author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::ChannelNsfwChanged { channel_id: channel_id.clone(), nsfw },
            &format!("Setting nsfw={nsfw} on {channel_id}"),
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await
    })
}

/// Name the server's AFK voice room, or none (#109). Boxed as [`handle_set_channel_nsfw`] is.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_set_server_afk_voice<'a>(
    server_states: &'a mut ServerStates,
    mls: &'a mut Option<MlsManager>,
    event_tx: &'a EventTx,
    ws_cmd_tx: &'a WsCmdTx,
    ws_room_peers: &'a WsRoomPeers,
    gossip_overlays: &'a mut GossipOverlays,
    local_peer_str: &'a str,
    server_id: String,
    channel_id: String,
    minutes: u32,
    crypto_store: &'a CryptoStore,
    crdt_store: &'a CrdtStore,
) -> std::pin::Pin<Box<dyn std::future::Future<Output = bool> + Send + 'a>> {
    Box::pin(async move {
        let log = format!("Setting the AFK voice room to {channel_id:?} after {minutes} minutes");
        author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::VoiceAfkChanged { channel_id, minutes },
            &log,
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await
    })
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_set_channel_voice_chat(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    mode: crate::crdt::server_state::VoiceChat,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelVoiceChatChanged { channel_id: channel_id.clone(), mode },
        &format!("Setting voice_chat={mode:?} on {channel_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 10e. Label operations ────────────────────────────────────────────

pub(crate) async fn handle_label_op(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    payload: CrdtPayload,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // Self-assign/unassign: any member can toggle their own COSMETIC labels, also one
    // on a channel's gate (staff made that channel opt-in). Access labels (and unknown
    // label ids) require MANAGE_ROLES even on yourself: having one is staff's word on
    // who gets in, so self-assignment would be privilege escalation. Shared rule with
    // op_allowed via `can_self_toggle_label`, so the gates cannot drift.
    let is_self_toggle = match &payload {
        CrdtPayload::LabelAssigned { label_id, peer_id }
        | CrdtPayload::LabelUnassigned { label_id, peer_id } => server_states
            .get(&server_id)
            .is_some_and(|s| s.can_self_toggle_label(local_peer_str, peer_id, label_id)),
        _ => false,
    };
    let gate = if is_self_toggle { OpGate::Always } else { OpGate::Perm(Permission::MANAGE_ROLES) };
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        gate,
        Some("Permission denied: cannot manage labels"),
        payload,
        "Applying label op",
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 10e2. Custom emote + sticker operations ─────────────────────────

/// Author an EmojiAdded/EmojiRemoved or StickerAdded/StickerRemoved op. Mirrors
/// [handle_label_op]. The BYTES never ride the CRDT: the caller stored them in the
/// local asset blob cache and members pull them on demand via EmoteRequest.
///
/// Both families share `Permission::MANAGE_EMOTES`, which is why one handler serves them.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_emote_op(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    payload: CrdtPayload,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if let Some(state) = server_states.get_mut(&server_id) {
        if !state.has_permission(local_peer_str, Permission::MANAGE_EMOTES) {
            hollow_log!("[HOLLOW-CRDT] Permission denied: cannot manage emotes in {server_id}");
            return deny(event_tx, "Permission denied: cannot manage emotes").await;
        }

        if let CrdtPayload::EmojiAdded { name, hash, .. } = &payload {
            if !crate::crdt::valid_emote_name(name) || !crate::crdt::valid_emote_hash(hash) {
                return deny(event_tx, "Invalid emote name").await;
            }
            if !state.emotes.contains_key(name)
                && state.emotes.len() >= crate::crdt::server_state::MAX_SERVER_EMOTES
            {
                return deny(event_tx, &format!(
                    "Emote limit reached ({} per server)",
                    crate::crdt::server_state::MAX_SERVER_EMOTES
                )).await;
            }
        }

        if let CrdtPayload::StickerAdded { hash, name, pack, w, h, .. } = &payload {
            if !crate::crdt::valid_emote_hash(hash)
                || !crate::crdt::server_state::valid_sticker_label(name)
                || !crate::crdt::server_state::valid_sticker_label(pack)
                || !(1..=4096).contains(w)
                || !(1..=4096).contains(h)
            {
                return deny(event_tx, "Invalid sticker").await;
            }
            if !state.stickers.contains_key(hash)
                && state.stickers.len() >= crate::crdt::server_state::MAX_SERVER_STICKERS
            {
                return deny(event_tx, &format!(
                    "Sticker limit reached ({} per server)",
                    crate::crdt::server_state::MAX_SERVER_STICKERS
                )).await;
            }
        }

        let Some(op) = author_op(state, crdt_store, &server_id, payload) else {
            return deny(event_tx, "Permission denied: cannot manage emotes").await;
        };

        let _ = event_tx.send(NetworkEvent::ServerUpdated {
            server_id: server_id.clone(),
        }).await;

        broadcast_op_mls_first(
            mls, ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, &server_id, &op, crypto_store,
        );
    }
    false
}

// ── 10f. SetChannelVisibility ───────────────────────────────────────

pub(crate) async fn handle_set_channel_visibility(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    visibility: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelVisibilityChanged { channel_id: channel_id.clone(), visibility: visibility.clone() },
        &format!("Setting channel {channel_id} visibility to {visibility}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await {
        return true;
    }

    // Picking a plain tier on a label-gated channel also clears the label gate (the
    // UI presents them as ONE selector, and a stale label list would keep gating on
    // new clients). Authored second, so HLC-later wins everywhere.
    let had_labels = server_states
        .get(&server_id)
        .and_then(|s| s.channels.get(&channel_id))
        .is_some_and(|ch| !ch.visibility_labels.is_empty());
    if had_labels {
        if author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: channel_id.clone(), labels: Vec::new() },
            &format!("Clearing channel {channel_id} visibility label gate"),
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await {
            return true;
        }
    }

    // Per-channel MLS subgroup: if the channel is no longer restricted, tear its
    // subgroup down locally and messages revert to the server-wide group. Becoming
    // restricted is handled by the swarm reconciler, which owns the batch queues.
    if let Some(state) = server_states.get(&server_id)
        && !state.channel_uses_subgroup(&channel_id)
        && let Some(mls_mgr) = mls.as_mut()
    {
        let group_key = crate::crypto::subgroup_id(&server_id, &channel_id);
        if mls_mgr.has_group(&group_key) {
            hollow_log!("[HOLLOW-MLS] Channel {channel_id} no longer restricted — removing subgroup {group_key}");
            mls_mgr.remove_group(&group_key);
            crate::node::crypto_handler::persist_mls_state(mls_mgr, crypto_store);
        }
    }
    false
}

// ── 10f. SetChannelPosting ──────────────────────────────────────────

pub(crate) async fn handle_set_channel_posting(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    posting: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    if author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelPostingChanged { channel_id: channel_id.clone(), posting: posting.clone() },
        &format!("Setting channel {channel_id} posting to {posting}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await {
        return true;
    }

    // Same one-selector rule as visibility: a plain posting tier clears any
    // posting label gate.
    let had_labels = server_states
        .get(&server_id)
        .and_then(|s| s.channels.get(&channel_id))
        .is_some_and(|ch| !ch.posting_labels.is_empty());
    if had_labels {
        return author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::ChannelPostingLabelsChanged { channel_id: channel_id.clone(), labels: Vec::new() },
            &format!("Clearing channel {channel_id} posting label gate"),
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await;
    }
    false
}

// ── 10f-1b. Label-gated access + temporary grants (issue #32) ────────

/// Set (or clear, empty vec) the visibility label gate. When the gate turns ON a
/// plain `ChannelVisibilityChanged{"admin"}` stamp is authored FIRST: clients that
/// predate the labels op drop it but honor the stamp, so the channel fails closed
/// rather than open. Both ops come from our HLC in sequence, so replicas converge.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_set_channel_visibility_labels(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    labels: Vec<String>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    let needs_admin_stamp = !labels.is_empty()
        && server_states
            .get(&server_id)
            .and_then(|s| s.channels.get(&channel_id))
            .is_some_and(|ch| ch.visibility != crate::crdt::server_state::ChannelVisibility::AdminPlus);
    if needs_admin_stamp {
        if author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::ChannelVisibilityChanged { channel_id: channel_id.clone(), visibility: "admin".to_string() },
            &format!("Stamping channel {channel_id} visibility to admin (label-gate fallback)"),
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await {
            return true; // gate denied — abort before the labels op
        }
    }

    if author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: channel_id.clone(), labels: labels.clone() },
        &format!("Setting channel {channel_id} visibility labels ({} entries)", labels.len()),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await {
        return true;
    }

    // Defensive teardown mirror of handle_set_channel_visibility: if the
    // channel ended up fully unrestricted (labels cleared while the tier is
    // Everyone), drop its subgroup locally.
    if let Some(state) = server_states.get(&server_id)
        && !state.channel_uses_subgroup(&channel_id)
        && let Some(mls_mgr) = mls.as_mut()
    {
        let group_key = crate::crypto::subgroup_id(&server_id, &channel_id);
        if mls_mgr.has_group(&group_key) {
            hollow_log!("[HOLLOW-MLS] Channel {channel_id} no longer restricted — removing subgroup {group_key}");
            mls_mgr.remove_group(&group_key);
            crate::node::crypto_handler::persist_mls_state(mls_mgr, crypto_store);
        }
    }
    false
}

/// Set (or clear) the posting label gate. Same old-client stamp pairing as the
/// visibility twin, because old clients enforce posting send-side and would
/// otherwise let anyone post into a label-gated channel. Posting never subgroups.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_set_channel_posting_labels(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    labels: Vec<String>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    let needs_admin_stamp = !labels.is_empty()
        && server_states
            .get(&server_id)
            .and_then(|s| s.channels.get(&channel_id))
            .is_some_and(|ch| ch.posting != crate::crdt::server_state::ChannelPosting::AdminPlus);
    if needs_admin_stamp {
        if author_broadcast_op(
            server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
            &server_id,
            OpGate::Perm(Permission::MANAGE_CHANNELS),
            Some("Permission denied: cannot manage channels"),
            CrdtPayload::ChannelPostingChanged { channel_id: channel_id.clone(), posting: "admin".to_string() },
            &format!("Stamping channel {channel_id} posting to admin (label-gate fallback)"),
            NetworkEvent::ServerUpdated { server_id: server_id.clone() },
            OpBroadcast::MlsFirst { mls, crypto_store },
            crdt_store,
        ).await {
            return true;
        }
    }

    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelPostingLabelsChanged { channel_id: channel_id.clone(), labels: labels.clone() },
        &format!("Setting channel {channel_id} posting labels ({} entries)", labels.len()),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

/// Grant a member time-boxed access to one channel. Authoring-side friendly
/// validation (channel exists, target is a member) is STRICTER than ingest —
/// the safe asymmetry (looser-than-ingest would fork).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_grant_channel_access(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    peer_id: String,
    expires_at: u64,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // The fold judges a grant on the identity's own id, never a device's (HOL-SEC-260).
    let peer_id = crate::crdt::resolve_identity(&peer_id);
    if let Some(state) = server_states.get(&server_id) {
        if !state.channels.contains_key(&channel_id) {
            return deny(event_tx, "Channel not found").await;
        }
        if !state.is_member(&peer_id) {
            return deny(event_tx, "Not a member of this server").await;
        }
    }
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelGrantSet { channel_id: channel_id.clone(), peer_id, expires_at },
        &format!("Granting temporary access to channel {channel_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_revoke_channel_access(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    peer_id: String,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    let peer_id = crate::crdt::resolve_identity(&peer_id);
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        Some("Permission denied: cannot manage channels"),
        CrdtPayload::ChannelGrantRevoked { channel_id: channel_id.clone(), peer_id },
        &format!("Revoking temporary access to channel {channel_id}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 10g. ChangeRolePermissions ──────────────────────────────────────

pub(crate) async fn handle_change_role_permissions(
    server_states: &mut ServerStates,
    mls: &mut Option<MlsManager>,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    server_id: String,
    role: String,
    permissions: u32,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
) -> bool {
    // Must have MANAGE_ROLES and can only edit roles below own rank.
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::ManageRolesOutranking(&role),
        Some(&format!("Permission denied: cannot change {role} permissions")),
        CrdtPayload::RolePermissionsChanged { role: role.clone(), permissions },
        &format!("Changing {role} permissions to {permissions}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::MlsFirst { mls, crypto_store },
        crdt_store,
    ).await
}

// ── 11. SetNickname ───────────────────────────────────────────────────

pub(crate) async fn handle_set_nickname(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    peer_id: String,
    nickname: String,
    crdt_store: &CrdtStore,
) -> bool {
    // Members can set their own nickname. Admins+ can set others'.
    // Event = MemberJoined so Dart refreshes the member list.
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::SelfOrPerm(&peer_id, Permission::MANAGE_ROLES),
        None,
        CrdtPayload::NicknameChanged { peer_id: peer_id.clone(), nickname: nickname.clone() },
        &format!("Setting nickname for {peer_id} to '{nickname}'"),
        NetworkEvent::MemberJoined { server_id: server_id.clone(), peer_id: peer_id.clone() },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await
}

// ── 11b. SetTwitchUsername ─────────────────────────────────────────────

pub(crate) async fn handle_set_twitch_username(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    peer_id: String,
    twitch_username: String,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::SelfOrPerm(&peer_id, Permission::MANAGE_ROLES),
        None,
        CrdtPayload::TwitchUsernameChanged { peer_id: peer_id.clone(), twitch_username: twitch_username.clone() },
        &format!("Setting twitch username for {peer_id}"),
        NetworkEvent::MemberJoined { server_id: server_id.clone(), peer_id: peer_id.clone() },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await
}

// ── 12. RequestChannelSync ────────────────────────────────────────────

pub(crate) async fn handle_request_channel_sync(
    server_states: &HashMap<String, ServerState>,
    _event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    channel_sync_sent: &mut HashMap<String, std::time::Instant>,
    channel_asks: &mut super::channel_asks::ChannelAsks,
    frame_budget: &mut super::frame_budget::FrameBudget,
    device_peer_id: &str,
    server_id: String,
    channel_id: String,
    _crdt_store: &CrdtStore,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let _ = bundle_keypair;
    // The open channel's tail and scroll-up page go first (history_fill); its catch-up
    // goes now, unless the channel must be taken from the top.
    channel_asks.history.open(&server_id, &channel_id);
    let dedup_key = format!("{server_id}:{channel_id}");
    if channel_sync_sent.get(&dedup_key).is_some_and(|t| t.elapsed() < Duration::from_secs(5)) {
        return true;
    }
    channel_sync_sent.insert(dedup_key, std::time::Instant::now());
    if let Some(state) = server_states.get(&server_id)
        && let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase)
        && catch_up_wanted(&store, channel_asks, &server_id, &channel_id)
    {
        let holders = super::channel_asks::holders(ws_room_peers, state, local_peer_str, &channel_id);
        if let Some(holder) = channel_asks.start(&server_id, &channel_id, &holders, std::time::Instant::now()) {
            let mut via = Via::Paced(frame_budget, device_peer_id);
            send_catch_up(channel_asks, &store, ws_cmd_tx, &mut via, &server_id, &channel_id, &holder, super::channel_asks::Slot::Catch);
        }
    }
    false
}

/// Ask a channel again for live posts held back under a pre-0.15 id (HOL-SEC-300),
/// however recently it synced: their scope's queue already spaces these a minute apart.
#[allow(clippy::too_many_arguments)]
pub(crate) fn catch_up_held_back(
    server_states: &HashMap<String, ServerState>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    channel_asks: &mut super::channel_asks::ChannelAsks,
    frame_budget: &mut super::frame_budget::FrameBudget,
    device_peer_id: &str,
    server_id: &str,
    channel_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Some(state) = server_states.get(server_id) else { return true };
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return false };
    let holders = super::channel_asks::holders(ws_room_peers, state, local_peer_str, channel_id);
    let Some(holder) = channel_asks.start_catch_up(server_id, channel_id, &holders, std::time::Instant::now()) else { return false };
    let mut via = Via::Paced(frame_budget, device_peer_id);
    send_catch_up(channel_asks, &store, ws_cmd_tx, &mut via, server_id, channel_id, &holder, super::channel_asks::Slot::Catch)
}

/// How an ask leaves: carried at once, or paced to the holder's bucket (a sweep or a
/// catch-up round can ask one holder for many channels).
pub(crate) enum Via<'a> {
    Carry,
    Paced(&'a mut super::frame_budget::FrameBudget, &'a str),
}

impl Via<'_> {
    pub(crate) fn is_paced(&self) -> bool {
        matches!(self, Via::Paced(..))
    }
}

pub(crate) fn send_via(ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>, via: &mut Via, device: &str, msg: &HavenMessage) {
    match via {
        Via::Carry => super::olm_lane::carry(ws_cmd_tx, device, None, msg, super::olm_lane::NoSession::Queue),
        Via::Paced(budget, own) => super::frame_budget::pace_carried(budget, ws_cmd_tx, own, device, msg),
    }
}

/// Whether this device must take a channel from the top (its newest page first): no
/// floor, no confirmed start, and an eager hole nobody claimed, or nothing held at all.
pub(crate) fn needs_tail(store: &crate::storage::MessageStore, server_id: &str, channel_id: &str) -> bool {
    // A window mark: what it dropped is gone on purpose; the catch-up asks from the mark.
    if store.channel_floor(server_id, channel_id).is_some()
        || store.channel_start_confirmed(server_id, channel_id)
        || store.window_mark(server_id, channel_id).is_some()
    {
        return false;
    }
    match store.channel_hole(server_id, channel_id) {
        Some(hole) => hole.eager() && hole.claimed_by.is_none(),
        None => !store.channel_holds_rows(server_id, channel_id).unwrap_or(true),
    }
}

/// Whether a catch-up (ascending, from our watermarks) may be asked for a channel: never
/// for one taken from the top, as from nothing it would walk the whole history oldest
/// first (the deleted ascending join), unless its tail ended this session (the channel
/// was empty or its start claimed): then a catch-up brings only what came since. An
/// eager hole whose tail was answered (a claim, or nobody whole to ask) catches up too:
/// it asks only from where it began (`catch_up_from_row`), so posts we missed since the
/// join still come when no holder can give us the top.
pub(crate) fn catch_up_wanted(store: &crate::storage::MessageStore, asks: &super::channel_asks::ChannelAsks, server_id: &str, channel_id: &str) -> bool {
    if !needs_tail(store, server_id, channel_id) || asks.history.tail_ended(server_id, channel_id) {
        return true;
    }
    let answered = asks.history.is_settled(server_id, channel_id) || asks.claim_of(server_id, channel_id).is_some();
    answered && store.channel_hole(server_id, channel_id).is_some_and(|h| h.eager() && h.live_from.is_some())
}

/// Ask `device` for what we miss in a channel since our watermarks, recorded in the
/// asked-set first: an ask whose answer we could not judge never goes out. The ask goes
/// once a blocking job has built it ([`change_digests_step`]): its watermarks, gap digest
/// and change digest are store scans, never run on the event loop. `_ws_cmd_tx`: the
/// job's turn of the loop sends it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_catch_up(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut Via,
    server_id: &str,
    channel_id: &str,
    device: &str,
    slot: super::channel_asks::Slot,
) -> bool {
    send_catch_up_for(asks, store, ws_cmd_tx, via, server_id, channel_id, device, slot, None)
}

/// [`send_catch_up`], for the rows of `lost` only when there is one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_catch_up_for(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    _ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut Via,
    server_id: &str,
    channel_id: &str,
    device: &str,
    slot: super::channel_asks::Slot,
    lost: Option<super::channel_asks::LostRows>,
) -> bool {
    use super::channel_asks::{DeferredAsk, Shape, Slot};
    if !catch_up_wanted(store, asks, server_id, channel_id) || asks.compare.deferred_full() {
        if slot == Slot::Catch {
            asks.drop_catch(server_id, channel_id);
        }
        return false;
    }
    let now = std::time::Instant::now();
    let from_row = catch_up_ask_from_row(store, server_id, channel_id);
    let changes = change_wanted(asks, store, server_id, channel_id);
    let shape = Shape::Asc { after: None, from_row, walk: false };
    let Some(nonce) = asks.record(server_id, channel_id, device, slot, shape, None, now) else {
        if slot == Slot::Catch {
            asks.drop_catch(server_id, channel_id);
        }
        return false;
    };
    asks.compare.begin_chain(device, server_id, channel_id);
    hollow_log!("[HOLLOW-SYNC] Asking {device} to catch up channel {channel_id} in {server_id}");
    let deferred = DeferredAsk {
        nonce,
        device: device.to_string(),
        sid: server_id.to_string(),
        cid: channel_id.to_string(),
        from_row,
        cont: None,
        changes,
        paced: via.is_paced(),
        lost,
    };
    if asks.compare.defer(deferred).is_err() {
        asks.abandon(nonce);
        return false;
    }
    true
}

/// One background batch of channel change keys (HOL-SEC-245): never on the event loop
/// (it hashes), never two at once, the channel a catch-up wanted first. A wanted channel
/// whose keys are ready leaves the list.
pub(crate) fn refresh_change_keys_step(
    asks: &mut super::channel_asks::ChannelAsks,
    busy: &std::sync::Arc<std::sync::atomic::AtomicBool>,
    db_path: &str,
    db_passphrase: &str,
    local_master: &str,
) {
    use std::sync::atomic::Ordering;
    if busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let wanted = asks.compare.first_wanted();
    if let Some(key) = wanted.as_ref()
        && crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| s.change_keys_ready(&key.0, &key.1))
    {
        asks.compare.wanted_done(key);
    }
    let wanted = asks.compare.first_wanted();
    // DM conversations with parked work come first on the DM side (HOL-SEC-247).
    let dm_first = super::dm_change_asks::with(db_path, |dm| dm.first_wanted());
    if let Some(c) = dm_first.as_ref()
        && crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| s.dm_change_keys_ready(c))
    {
        super::dm_change_asks::with(db_path, |dm| dm.wanted_done(c));
    }
    let dm_wanted = super::dm_change_asks::with(db_path, |dm| dm.first_wanted());
    let (path, pass, busy, local) = (db_path.to_string(), db_passphrase.to_string(), busy.clone(), local_master.to_string());
    tokio::task::spawn_blocking(move || {
        if let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) {
            // One shared budget: the side with a wanted key goes first.
            let batch = crate::storage::messages::REFRESH_BATCH;
            let first = wanted.as_ref().map(|(s, c)| (s.as_str(), c.as_str()));
            let dm_first = dm_wanted.is_some() && wanted.is_none();
            let dm_done = if dm_first { store.refresh_dm_change_keys(batch / 2, dm_wanted.as_deref(), &local).unwrap_or(0) } else { 0 };
            let done = match store.refresh_change_keys(batch - dm_done, first) {
                Ok(n) => n,
                Err(e) => {
                    hollow_log!("[HOLLOW-SYNC] Change keys not refreshed: {e}");
                    0
                }
            };
            let left = batch.saturating_sub(done + dm_done);
            if left > 0
                && let Err(e) = store.refresh_dm_change_keys(left, dm_wanted.as_deref(), &local)
            {
                hollow_log!("[HOLLOW-SYNC] DM change keys not refreshed: {e}");
            }
        }
        busy.store(false, Ordering::Release);
    });
}

/// N3 at start, once the resolver is warm, off the event loop: reactions an older build
/// stored under a reactor's device id move to its master.
pub(crate) fn rekey_reactors_step(db_path: &str, db_passphrase: &str) {
    let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
    tokio::task::spawn_blocking(move || {
        if let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) {
            match store.rekey_reactors(&super::resolver::resolve) {
                Ok(0) => {}
                Ok(n) => hollow_log!("[HOLLOW-SYNC] Moved the reactions of {n} device ids to their masters"),
                Err(e) => hollow_log!("[HOLLOW-SYNC] {e}"),
            }
        }
    });
}

/// A server's message retention as its CRDT settings state it: `Some((since_ms, days))`
/// while it keeps less than everything, `None` for permanent or a value this build cannot
/// read. `retention_messages_since` is in SECONDS.
pub(crate) fn server_retention_policy(state: &crate::crdt::server_state::ServerState) -> Option<(i64, u32)> {
    let policy = state.settings.get("retention_messages").map(|r| r.read().clone())?;
    let days = crate::vault::adaptive::parse_retention_days(&policy)?;
    let since_s = state.settings.get("retention_messages_since").and_then(|r| r.read().parse::<i64>().ok()).unwrap_or(0);
    Some((since_s.saturating_mul(1000), days))
}

/// Each server's retention policy as the keep step mirrors it.
pub(crate) type KeepServers = Vec<(String, Option<(i64, u32)>)>;

/// One keep step at a time; a step asked for while one runs makes that one run again,
/// with the newest server list (a narrowed window then prunes at once, never at the next
/// tick, and a retention change heard meanwhile is not mirrored stale).
#[derive(Default)]
pub(crate) struct KeepPruneGate {
    busy: std::sync::atomic::AtomicBool,
    again: std::sync::atomic::AtomicBool,
    servers: std::sync::Mutex<KeepServers>,
}

impl KeepPruneGate {
    /// Whether this caller runs the step; if not, the one running passes again.
    pub(crate) fn enter(&self, servers: KeepServers) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        *self.servers.lock().unwrap_or_else(|e| e.into_inner()) = servers;
        self.again.store(true, SeqCst);
        !self.busy.swap(true, SeqCst)
    }

    /// A pass begins, with the newest list a step was asked with.
    pub(crate) fn pass_start(&self) -> KeepServers {
        self.again.store(false, std::sync::atomic::Ordering::SeqCst);
        self.servers.lock().unwrap_or_else(|e| e.into_inner()).clone()
    }

    /// After a pass: whether to pass again (a step was asked for meanwhile).
    pub(crate) fn pass_done(&self) -> bool {
        use std::sync::atomic::Ordering::SeqCst;
        self.busy.store(false, SeqCst);
        self.again.load(SeqCst) && !self.busy.swap(true, SeqCst)
    }
}

/// The maintenance tick's keep step (T4), off the event loop: note each server's first
/// sight on 0.15, mirror its retention, prune what retention and this device's window no
/// longer keep, and unlink the pruned rows' downloads. The channels that lost rows go to
/// Dart (`ChannelHistoryPruned`), which holds some of them in memory.
pub(crate) fn keep_prune_step(
    servers: KeepServers,
    gate: &std::sync::Arc<KeepPruneGate>,
    db_path: &str,
    db_passphrase: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
) {
    if !gate.enter(servers) {
        return;
    }
    let (path, pass, gate, tx) = (db_path.to_string(), db_passphrase.to_string(), gate.clone(), event_tx.clone());
    tokio::task::spawn_blocking(move || loop {
        let channels = keep_prune_once(&gate.pass_start(), &path, &pass);
        if !channels.is_empty() {
            let _ = tx.blocking_send(NetworkEvent::ChannelHistoryPruned { channels });
        }
        if !gate.pass_done() {
            break;
        }
    });
}

/// One pass of [`keep_prune_step`]: the channels it took rows from, an entry per prune,
/// a prune that failed partway included.
fn keep_prune_once(servers: &[(String, Option<(i64, u32)>)], path: &str, pass: &str) -> Vec<crate::storage::messages::PrunedChannel> {
    keep_prune_once_in(servers, path, pass, &mut crate::storage::messages::PacedTurns::new(&mut std::thread::sleep))
}

/// [`keep_prune_once`], its prunes taking the write lock in one `turns`.
pub(crate) fn keep_prune_once_in(
    servers: &[(String, Option<(i64, u32)>)],
    path: &str,
    pass: &str,
    turns: &mut crate::storage::messages::PacedTurns,
) -> Vec<crate::storage::messages::PrunedChannel> {
    let Ok(store) = crate::storage::MessageStore::lease(path, pass) else { return Vec::new() };
    let peer_now = crate::storage::messages::peer_now();
    let now = super::types::now_ms();
    let mut pruned = Vec::new();
    for (sid, policy) in servers {
        let _ = store.note_retention_seen(sid, now);
        if let Err(e) = store.set_server_retention(sid, *policy) {
            hollow_log!("[HOLLOW-RETENTION] {e}");
            continue;
        }
        let done = what_it_took(store.prune_retention_in(sid, now, peer_now, turns), "[HOLLOW-RETENTION]");
        if done.messages > 0 {
            hollow_log!("[HOLLOW-RETENTION] Pruned {} channel messages of {sid}", done.messages);
        }
        pruned.push(done);
    }
    let done = what_it_took(store.prune_below_window_in(now, peer_now, turns), "[HOLLOW-STORAGE]");
    if done.messages > 0 {
        hollow_log!("[HOLLOW-STORAGE] Pruned {} channel messages below the history window", done.messages);
    }
    pruned.push(done);
    // Each finished prune names every file still to unlink, so the last list is the
    // newest; one that failed partway names none (the next prune does).
    if let Some(done) = pruned.iter().rev().find(|d| !d.files.is_empty()) {
        let (_, settled) = crate::api::storage::unlink_cleared_files(done);
        let _ = store.forget_cleared_files(&settled);
    }
    pruned.into_iter().flat_map(|d| d.channels).collect()
}

/// What a prune took, one that failed partway included (its error is logged).
fn what_it_took(
    done: Result<crate::storage::messages::ClearedHistory, crate::storage::messages::PartialPrune>,
    tag: &str,
) -> crate::storage::messages::ClearedHistory {
    done.unwrap_or_else(|p| {
        hollow_log!("{tag} {}", p.error);
        p.done
    })
}

/// Whether our catch-up of `sid/cid` asks for a change compare (HOL-SEC-245), read on
/// the event loop: not while our keys are not ready (the refresher takes the channel
/// first; never an inline refresh), never from a cleared device (AR-39: a digest of what
/// it holds would tell where the clear lies). The build judges it again.
pub(crate) fn change_wanted(asks: &mut super::channel_asks::ChannelAsks, store: &crate::storage::MessageStore, sid: &str, cid: &str) -> bool {
    // A cleared device sends none (AR-39) unless its window binds above the clear.
    if store.channel_floor(sid, cid).is_some() && !store.window_binds(sid, cid) {
        return false;
    }
    if !store.change_keys_ready(sid, cid) {
        asks.compare.want_keys(sid, cid);
        return false;
    }
    true
}

/// Our change digest of an ask naming `from_row`: a scan of up to `CHANGE_SCAN_MAX` keyed
/// rows (twice past the cap), so only ever on a blocking thread. Judged as it is built,
/// as a clear may have landed since the ask was recorded (AR-39); it names the kept rows
/// it covers below `from_row`.
pub(crate) fn change_digest_of(store: &crate::storage::MessageStore, sid: &str, cid: &str, from_row: Option<i64>) -> Option<GapDigest> {
    if store.channel_floor(sid, cid).is_some() && !store.window_binds(sid, cid) {
        return None;
    }
    if !store.change_keys_ready(sid, cid) {
        return None;
    }
    let kept = store.kept_rows_from(sid, cid, from_row);
    let mut digest = store.channel_change_ask(sid, cid, kept.or(from_row), super::types::now_ms()).ok().flatten()?;
    digest.rows_from = kept;
    Some(digest)
}

/// Put `digest` on an ask to `device`, with every day it settled with us sent as its own
/// entry; what the ask compares, for its page.
#[allow(clippy::too_many_arguments)]
fn finish_changes(
    asks: &mut super::channel_asks::ChannelAsks,
    sid: &str,
    cid: &str,
    device: &str,
    from_row: Option<i64>,
    gap: Option<&GapDigest>,
    digest: GapDigest,
    changes: &mut Option<Box<GapDigest>>,
    cont: bool,
    now: std::time::Instant,
) -> super::channel_asks::CheckAsk {
    let gap_ok = gap.is_some_and(crate::storage::messages::gap_span_ok);
    let rows_from = gap.map_or(i64::MIN, |g| g.from).max(digest.from).max(from_row.unwrap_or(i64::MIN));
    let mut sent = digest.clone();
    asks.compare.apply_settled(device, sid, cid, &mut sent, now);
    *changes = Some(Box::new(sent));
    super::channel_asks::CheckAsk { rows_from, gap_ok, changes: digest, cont }
}

/// TEST-ONLY: [`change_wanted`], the digest and [`finish_changes`] inline, as one call.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn attach_changes(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    device: &str,
    from_row: Option<i64>,
    gap: Option<&GapDigest>,
    changes: &mut Option<Box<GapDigest>>,
    cont: bool,
    now: std::time::Instant,
) -> Option<super::channel_asks::CheckAsk> {
    if !change_wanted(asks, store, sid, cid) {
        return None;
    }
    let digest = change_digest_of(store, sid, cid, from_row)?;
    Some(finish_changes(asks, sid, cid, device, from_row, gap, digest, changes, cont, now))
}

/// A deferred ask as its job built it: the request (nonce set) and its change digest.
pub(crate) struct BuiltAsk {
    pub(crate) request: HavenMessage,
    pub(crate) digest: Option<GapDigest>,
    /// A first ask's own rows, for the turn to newest first (A2).
    pub(crate) held: Option<super::channel_asks::Held>,
    /// HOL-SEC-300: the swept ids this holder is also asked for, by id.
    pub(crate) reask: Vec<String>,
}

/// The deferred asks, each built on a blocking thread (`None` = nothing to send).
pub(crate) type DigestsDone = Vec<(super::channel_asks::DeferredAsk, Option<BuiltAsk>)>;

/// A2: a first catch-up page offering more than this many rows we do not hold turns the
/// channel newest first (T8: below it an ascending catch-up shows the newest rows within
/// about 2 s, and the device stays a whole holder).
pub(crate) const RETURN_TAIL_MISSING: u32 = 2_000;

/// How many of the rows an ascending first ask names this device already holds, counted
/// as a responder counts its `total` (the lookback re-serves our own recent rows), and
/// where its newest watermark starts. A store scan: blocking threads only.
pub(crate) fn held_in_ask(store: &crate::storage::MessageStore, request: &HavenMessage) -> Option<super::channel_asks::Held> {
    let HavenMessage::ChannelSyncRequest { server_id, channel_id, since_timestamp, sender_timestamps, from_row, newest_first: false, after_mid: None, until: None, .. } = request else {
        return None;
    };
    let (since, marks) = match from_row {
        Some(row) => (
            (*since_timestamp).max(row.saturating_sub(1)),
            store.channel_marks_from(server_id, channel_id, *row, *since_timestamp, sender_timestamps).ok()?,
        ),
        None => (*since_timestamp, sender_timestamps.clone()),
    };
    let rows = if marks.is_empty() {
        store.count_channel_messages_since(server_id, channel_id, since).ok()?
    } else {
        store.count_channel_messages_since_per_sender(server_id, channel_id, &marks).ok()?
    };
    let unnamed = since.saturating_add(1);
    let from = marks.values().max().copied().unwrap_or(unnamed);
    let lowest = marks.values().min().copied().unwrap_or(unnamed);
    Some(super::channel_asks::Held { rows, from, lowest })
}

/// Build a deferred ask from the store as it stands now, as the ask would have been
/// built at send time. A clear landing while it builds (the floor moved under it) builds
/// it again, once; `between` runs between the two floor reads (a test seam).
pub(crate) fn build_deferred_with(store: &crate::storage::MessageStore, d: &super::channel_asks::DeferredAsk, mut between: impl FnMut()) -> Option<BuiltAsk> {
    for _ in 0..2 {
        let floor = store.channel_floor(&d.sid, &d.cid);
        let built = build_deferred_once(store, d);
        between();
        if store.channel_floor(&d.sid, &d.cid) == floor {
            return built;
        }
    }
    None
}

fn build_deferred_once(store: &crate::storage::MessageStore, d: &super::channel_asks::DeferredAsk) -> Option<BuiltAsk> {
    let with_gap = d.cont.as_ref().is_none_or(|c| c.gap_cursor.is_some()) && d.lost.as_ref().is_none_or(|l| l.gap);
    let mut request = with_ask(channel_sync_request(store, &d.sid, &d.cid, with_gap), d.nonce);
    if let Some(lost) = &d.lost {
        only_lost_rows(store, &d.sid, &d.cid, lost, &mut request);
    }
    let HavenMessage::ChannelSyncRequest { from_row, gap, gap_after, .. } = &mut request else { return None };
    let digest = if d.changes { change_digest_of(store, &d.sid, &d.cid, *from_row) } else { None };
    if let Some(c) = &d.cont {
        *gap_after = c.gap_cursor.clone().filter(|_| gap.is_some()).map(Box::new);
        // A continuation with no compare left to continue is not sent.
        if gap_after.is_none() && (digest.is_none() || c.change_cursor.is_none()) {
            return None;
        }
    }
    let held = if d.cont.is_none() { held_in_ask(store, &request) } else { None };
    let reask = if d.cont.is_none() { store.take_mid_reask("ch", &d.sid, &d.cid, &d.device, super::types::now_ms()).unwrap_or_default() } else { Vec::new() };
    Some(BuiltAsk { request, digest, held, reask })
}

/// Rows dated this close before the oldest lost frame's seal are asked for again though held:
/// in a burst seals run `SEAL_LEAD_MS` ahead of the clock and a post waits to be sealed, so
/// one of them may be later than the first lost post.
const LOST_SLACK_MS: i64 = 1_000;
/// With no row from before the lost frames: how long before its seal the first may be dated.
const LOST_FIRST_MS: i64 = 120_000;

/// Cut a first catch-up's marks down to what `lost` names: what one person lost is one
/// stretch (`frame_hold`), so it starts at the newest row held from before it. Everybody
/// else is asked from their newest row we hold: a whole server repairing one sender's burst
/// would else be served everyone's last half hour with it, once per member.
fn only_lost_rows(store: &crate::storage::MessageStore, sid: &str, cid: &str, lost: &super::channel_asks::LostRows, request: &mut HavenMessage) {
    let HavenMessage::ChannelSyncRequest { sender_timestamps, .. } = request else { return };
    // With nothing of the author held, only the usual ask reaches down to its first post.
    let Some(newest) = store.newest_per_sender(sid, cid).ok().filter(|n| n.keys().any(|s| super::resolver::same_identity(s, &lost.author))) else { return };
    for (sender, mark) in sender_timestamps.iter_mut() {
        let Some(last) = newest.get(sender) else { continue };
        if !super::resolver::same_identity(sender, &lost.author) {
            // A mark is the first row served.
            *mark = last.saturating_add(1);
        } else if let Some(sealed) = lost.sealed_ms {
            let before = store.newest_channel_row_by(sid, cid, sender, sealed.saturating_sub(LOST_SLACK_MS));
            *mark = before.unwrap_or(sealed.saturating_sub(LOST_FIRST_MS)).max(0);
        }
    }
}

/// The catch-up asks waiting for their build (HOL-SEC-245), never built on the event
/// loop: sends the asks a finished job built, then hands the next batch to a blocking
/// thread (one at a time). Called at every turn of the event loop.
#[allow(clippy::too_many_arguments)]
pub(crate) fn change_digests_step(
    asks: &mut super::channel_asks::ChannelAsks,
    done_rx: &mut tokio::sync::mpsc::UnboundedReceiver<DigestsDone>,
    done_tx: &tokio::sync::mpsc::UnboundedSender<DigestsDone>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    budget: &mut super::frame_budget::FrameBudget,
    own_device: &str,
    db_path: &str,
    db_passphrase: &str,
    readable: &dyn Fn(&str, &str) -> bool,
) {
    while let Ok(done) = done_rx.try_recv() {
        asks.compare.digests_done();
        finish_change_digests(asks, done, ws_cmd_tx, budget, own_device, readable);
    }
    let now = std::time::Instant::now();
    let Some(batch) = asks.compare.take_deferred(now) else { return };
    let (path, pass, tx) = (db_path.to_string(), db_passphrase.to_string(), done_tx.clone());
    tokio::task::spawn_blocking(move || {
        let store = crate::storage::MessageStore::lease(&path, &pass).ok();
        let done: DigestsDone = batch
            .into_iter()
            .map(|d| {
                let built = store.as_ref().and_then(|store| build_deferred_with(store, &d, || {}));
                (d, built)
            })
            .collect();
        let _ = tx.send(done);
    });
}

/// Each built ask, its check recorded, sent the way it was asked. One whose record is
/// gone (swept, the channel left) is not sent; one that built nothing gives up its
/// record and its slot.
pub(crate) fn finish_change_digests(
    asks: &mut super::channel_asks::ChannelAsks,
    done: DigestsDone,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    budget: &mut super::frame_budget::FrameBudget,
    own_device: &str,
    readable: &dyn Fn(&str, &str) -> bool,
) {
    let now = std::time::Instant::now();
    for (d, built) in done {
        if !asks.is_asked(d.nonce) {
            continue;
        }
        let Some(BuiltAsk { mut request, digest, held, reask }) = built else {
            asks.abandon(d.nonce);
            continue;
        };
        let HavenMessage::ChannelSyncRequest { server_id, channel_id, from_row, gap, changes, changes_after, .. } = &mut request else {
            asks.abandon(d.nonce);
            continue;
        };
        if *from_row != d.from_row {
            asks.reshape_from_row(d.nonce, *from_row);
        }
        if let Some(held) = held {
            asks.set_held(d.nonce, held);
        }
        if let Some(digest) = digest {
            let cont = d.cont.is_some();
            // A repair compares one sender's rows: it never vouches for the channel.
            let compared = gap.as_ref().filter(|_| d.lost.is_none());
            let check = finish_changes(asks, server_id, channel_id, &d.device, *from_row, compared, digest, changes, cont, now);
            asks.set_check(d.nonce, check);
            if let Some(c) = &d.cont {
                *changes_after = c.change_cursor.clone().map(Box::new);
            }
        }
        let mut via = if d.paced { Via::Paced(&mut *budget, own_device) } else { Via::Carry };
        send_via(ws_cmd_tx, &mut via, &d.device, &request);
        if readable(&d.sid, &d.cid) {
            reask_by_id(asks, ws_cmd_tx, &mut via, &d, &reask, now);
        }
    }
}

/// A by-id page lands only where we hold the channel whole: a row below that point would
/// make us vouch for what lies between (unreadable: nothing lands).
pub(crate) fn keep_where_held_whole(store: &crate::storage::MessageStore, sid: &str, cid: &str, items: &mut Vec<SyncMessageItem>) {
    let mark = store.held_arm(sid, cid).map_or(Some(i64::MAX), |arm| arm.map(|(mark, _)| mark));
    items.retain(|m| mark.is_none_or(|mark| m.ts >= mark));
}

/// HOL-SEC-300: ask the catch-up's holder for the posts the id sweep removed, by id. A
/// 0.14 app reads no ids and would answer an empty page that takes another ask's place,
/// so one is never asked; the post's own author minted an m1 id, so it runs 0.15 or later.
pub(crate) fn reask_by_id(
    asks: &mut super::channel_asks::ChannelAsks,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut Via,
    d: &super::channel_asks::DeferredAsk,
    ids: &[String],
    now: std::time::Instant,
) {
    use super::channel_asks::{Shape, Slot};
    if ids.is_empty() || asks.is_legacy(&d.device) {
        return;
    }
    for chunk in ids.chunks(PINNED_ASK_MAX) {
        let shape = Shape::Ids { ids: chunk.to_vec() };
        let Some(nonce) = asks.record(&d.sid, &d.cid, &d.device, Slot::Aside, shape, None, now) else { return };
        hollow_log!("[HOLLOW-SYNC] Asking {} again for {} posts of {} the message id sweep removed", d.device, chunk.len(), d.cid);
        send_via(ws_cmd_tx, via, &d.device, &super::history_peek::pinned_request(&d.sid, &d.cid, chunk, nonce));
    }
}

/// The next continuation of `device`'s compares of `sid/cid`, when its pages said they
/// continue: fresh digests from the parked cursors, no tail rows. Recorded in the
/// asked-set like any ask, at most `CHAIN_MAX` per catch-up, and built and sent by the
/// deferred job.
fn continuation_ask(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    device: &str,
    chain: &super::channel_asks::Asked,
    now: std::time::Instant,
) {
    use super::channel_asks::{ContParts, DeferredAsk, Shape, Slot};
    if asks.compare.deferred_full() {
        return;
    }
    let Some((gap_cursor, change_cursor)) = asks.compare.take_parked(device, sid, cid) else { return };
    let changes = change_cursor.is_some() && change_wanted(asks, store, sid, cid);
    if gap_cursor.is_none() && !changes {
        return;
    }
    let from_row = catch_up_ask_from_row(store, sid, cid);
    let Some(nonce) = asks.record(sid, cid, device, Slot::Catch, Shape::Asc { after: None, from_row, walk: false }, Some(chain), now) else { return };
    // Recorded with or without a change compare: its echoes still settle and park.
    asks.set_check(nonce, super::channel_asks::CheckAsk {
        rows_from: i64::MAX,
        gap_ok: false,
        changes: GapDigest::default(),
        cont: true,
    });
    hollow_log!("[HOLLOW-SYNC] Asking {device} to continue its compare of {cid} in {sid}");
    let cont = ContParts { gap_cursor, change_cursor: change_cursor.filter(|_| changes) };
    let deferred = DeferredAsk { nonce, device: device.to_string(), sid: sid.to_string(), cid: cid.to_string(), from_row, cont: Some(cont), changes, paced: false, lost: None };
    if asks.compare.defer(deferred).is_err() {
        asks.abandon(nonce);
    }
}

/// Ask `device` for a descending page of a channel below `below` (none = the newest).
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_desc(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut Via,
    server_id: &str,
    channel_id: &str,
    device: &str,
    kind: super::channel_asks::DescKind,
    below: Option<(i64, String)>,
    contiguous: bool,
) -> bool {
    match desc_ask(asks, store, server_id, channel_id, device, kind, below, contiguous) {
        Some(msg) => {
            send_via(ws_cmd_tx, via, device, &msg);
            true
        }
        None => false,
    }
}

/// A descending ask of `device`, recorded in the asked-set; `None` when it cannot be.
#[allow(clippy::too_many_arguments)]
fn desc_ask(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    server_id: &str,
    channel_id: &str,
    device: &str,
    kind: super::channel_asks::DescKind,
    below: Option<(i64, String)>,
    contiguous: bool,
) -> Option<HavenMessage> {
    use super::channel_asks::{DescKind, Shape, Slot};
    let hole = store.channel_hole(server_id, channel_id);
    let floor = store.channel_floor(server_id, channel_id);
    let (held_nothing, held_oldest) = if kind == DescKind::Tail {
        match &hole {
            None => {
                let oldest = store.channel_oldest_row(server_id, channel_id, i64::MIN);
                (oldest.is_none() && floor.is_none(), oldest.map(|o| o.0))
            }
            Some(h) if h.eager() => (false, store.channel_held_from(server_id, channel_id).filter(|x| *x != i64::MAX)),
            Some(_) => (false, None),
        }
    } else {
        (false, None)
    };
    let limit = match kind {
        DescKind::Fill => super::history_fill::FILL_LIMIT,
        DescKind::Tail | DescKind::Up | DescKind::Confirm => super::history_fill::TAIL_LIMIT,
    };
    let shape = Shape::Desc { below: below.clone(), kind, contiguous, held_nothing, held_oldest, limit };
    let chain = asks.fill_chain(server_id, channel_id).filter(|c| c.device == device && kind != DescKind::Tail);
    let nonce = asks.record(server_id, channel_id, device, Slot::Fill, shape, chain.as_ref(), std::time::Instant::now())?;
    hollow_log!("[HOLLOW-SYNC] Asking {device} for older history of {channel_id} in {server_id} ({kind:?})");
    let cursor = below.map(|(ts, mid)| (ts, Some(mid).filter(|m| !m.is_empty())));
    Some(channel_desc_request(store, server_id, channel_id, cursor, limit, nonce))
}

/// One ask the scheduler wants, made: whom to ask is decided here (`channel_asks`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn dispatch_fill_ask(
    asks: &mut super::channel_asks::ChannelAsks,
    store: &crate::storage::MessageStore,
    state: &ServerState,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    via: &mut Via,
    ask: super::history_fill::FillAsk,
    now: std::time::Instant,
) {
    use super::channel_asks::{DescKind, Slot};
    use super::history_fill::Want;
    let super::history_fill::FillAsk { sid, cid, want } = ask;
    let holders = super::channel_asks::holders(ws_room_peers, state, local_peer_str, &cid);
    let sig = room_sig(ws_room_peers, &sid);
    match want {
        Want::Tail => {
            if !needs_tail(store, &sid, &cid) {
                return;
            }
            let prefer = asks
                .history
                .preferred(&sid)
                .and_then(|(device, _)| holders.iter().find(|h| h.device == device).cloned());
            match asks.start_fill(&sid, &cid, DescKind::Tail, None, &holders, prefer.as_ref(), &[], now) {
                Some(device) => {
                    send_desc(asks, store, ws_cmd_tx, via, &sid, &cid, &device, DescKind::Tail, None, true);
                }
                // 0.14-interop (L3): only old apps can answer.
                None if super::legacy_014::start_walk(asks, store, ws_cmd_tx, via, &sid, &cid, &holders, now) => {
                    asks.history.settle(&sid, &cid, None);
                }
                None if asks.fill_kind(&sid, &cid).is_none() => {
                    asks.history.settle(&sid, &cid, Some(sig));
                    catch_since_join(asks, store, &sid, &cid);
                }
                None => {}
            }
        }
        Want::Up | Want::Fill => {
            let Some(hole) = store.channel_hole(&sid, &cid).filter(|h| !h.eager() && h.claimed_by.is_none()) else { return };
            let top = hole.top().map(|(ts, mid)| (ts, mid.unwrap_or_default()));
            let kind = if want == Want::Up { DescKind::Up } else { DescKind::Fill };
            let Some(device) = asks.start_fill(&sid, &cid, kind, top.clone(), &holders, None, &[], now) else { return };
            let (below, contiguous) = asks.fill_next(&sid, &cid).unwrap_or((top, true));
            send_desc(asks, store, ws_cmd_tx, via, &sid, &cid, &device, kind, below, contiguous);
        }
        Want::Confirm => {
            let rank = |masters: Vec<String>| super::standing::rank_masters(state, masters);
            let Some(claim) = asks.claim_of(&sid, &cid).cloned() else { return };
            let Some(confirmer) = asks.confirmer(&sid, &cid, &holders, &rank, now) else { return };
            asks.end_fill(&sid, &cid);
            asks.claim_tried(&sid, &cid, &confirmer.master);
            let exclude = vec![claim.by.clone()];
            if let Some(device) = asks.start_fill(&sid, &cid, DescKind::Confirm, claim.top.clone(), &holders, Some(&confirmer), &exclude, now) {
                send_desc(asks, store, ws_cmd_tx, via, &sid, &cid, &device, DescKind::Confirm, claim.top, true);
            }
        }
        Want::CatchBut(but) => {
            let sent = asks
                .start_catch_up_but(&sid, &cid, &holders, &but, now)
                .is_some_and(|device| send_catch_up(asks, store, ws_cmd_tx, via, &sid, &cid, &device, Slot::Catch));
            if !sent {
                hollow_log!("[HOLLOW-SYNC] No second member online to check the tail of {cid}: it stands on one holder's word");
                asks.history.catch_unsent(&sid, &cid);
            }
        }
        Want::CatchFrom(device) => {
            // Only our own sibling is ever owed (the Welcome site); gone or no longer a
            // reader, the next session's sync covers it.
            let ok = super::resolver::same_identity(&device, local_peer_str)
                && !super::resolver::is_bare_master(&device)
                && super::channel_asks::reachable(ws_room_peers, &device)
                && super::crypto_handler::sync_partner(Some(state), &device, Some(&cid));
            if ok && asks.start_from(&sid, &cid, &device, local_peer_str, now) {
                send_catch_up(asks, store, ws_cmd_tx, via, &sid, &cid, &device, Slot::Catch);
            }
        }
    }
}

/// A Welcome from our own sibling: it holds what it sent before our leaf, yet no tail or
/// S1 ask ever reaches our own identity, so each channel we may read that it did not
/// just catch up owes one catch-up from it, once the tail no longer waits.
pub(crate) fn owe_own_welcomer(
    asks: &mut super::channel_asks::ChannelAsks,
    state: &ServerState,
    server_id: &str,
    welcomer: &str,
    local_master: &str,
    channels: &[String],
    sent: &std::collections::HashSet<String>,
) {
    if !super::resolver::same_identity(welcomer, local_master) || super::conference::is_conference_sid(server_id) {
        return;
    }
    for cid in channels.iter().filter(|c| !sent.contains(*c) && fill_visible(state, server_id, local_master, c)) {
        asks.history.owe_welcomer(server_id, cid, welcomer);
    }
}

/// A tail ended with nobody whole to ask while its hole is still eager: one catch-up of
/// what came since the join (posts sent before our MLS leaf reached us), from anyone.
pub(crate) fn catch_since_join(asks: &mut super::channel_asks::ChannelAsks, store: &crate::storage::MessageStore, server_id: &str, channel_id: &str) {
    if store.channel_hole(server_id, channel_id).is_some_and(|h| h.eager() && h.live_from.is_some()) {
        asks.history.catch_after_tail(server_id, channel_id, &[]);
    }
}

/// The clock skew a peer's stamp may carry, as a mark's margin.
fn max_drift_ms() -> i64 {
    i64::try_from(crate::crdt::hlc::MAX_DRIFT_MS).unwrap_or(i64::MAX)
}

/// Whether we may read a channel's history: a member who can see it, never a meeting
/// (its chat lives in RAM). History of anything else is never asked for.
pub(crate) fn fill_visible(state: &ServerState, server_id: &str, local_master: &str, channel_id: &str) -> bool {
    !super::conference::is_conference_sid(server_id)
        && state.is_member(local_master)
        && super::crypto_handler::channel_readable_by(state, local_master, channel_id)
}

/// A server's channels as `history_fill` needs them, in the server's channel order.
pub(crate) fn fill_views(
    store: &crate::storage::MessageStore,
    state: &ServerState,
    server_id: &str,
    local_master: &str,
) -> Vec<super::history_fill::ChannelView> {
    let mut order: Vec<String> = state
        .channel_layout
        .iter()
        .filter_map(|item| match item {
            crate::crdt::server_state::ChannelLayoutItem::Channel { channel_id } if state.channels.contains_key(channel_id) => Some(channel_id.clone()),
            _ => None,
        })
        .collect();
    let mut rest: Vec<String> = state.channels.keys().filter(|c| !order.contains(c)).cloned().collect();
    rest.sort();
    order.extend(rest);
    order
        .into_iter()
        .map(|cid| {
            let visible = fill_visible(state, server_id, local_master, &cid);
            let hole = store.channel_hole(server_id, &cid);
            super::history_fill::ChannelView {
                tail: visible && needs_tail(store, server_id, &cid),
                hole: visible && hole.is_some_and(|h| !h.eager() && h.claimed_by.is_none()),
                visible,
                cid,
            }
        })
        .collect()
}

/// A channel whose start one identity claimed (S3): (channel, claimant, the top).
pub(crate) type ClaimedHole = (String, String, Option<(i64, String)>);

pub(crate) fn claimed_holes(store: &crate::storage::MessageStore, state: &ServerState, server_id: &str) -> Vec<ClaimedHole> {
    state
        .channels
        .keys()
        .filter_map(|cid| {
            let hole = store.channel_hole(server_id, cid)?;
            let by = hole.claimed_by.clone()?;
            Some((cid.clone(), by, hole.top().map(|(ts, mid)| (ts, mid.unwrap_or_default()))))
        })
        .collect()
}

/// A fingerprint of who is in a server's room now: a tail that found nobody to ask is
/// tried again once it changes.
pub(crate) fn room_sig(ws_room_peers: &HashMap<String, std::collections::HashSet<String>>, server_id: &str) -> u64 {
    use std::hash::{Hash, Hasher};
    let mut peers: Vec<&String> = ws_room_peers.get(server_id).map(|p| p.iter().collect()).unwrap_or_default();
    peers.sort_unstable();
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    peers.hash(&mut hasher);
    hasher.finish()
}

/// Whether a server has the channel a page names: an owner passes the read check for
/// any id, a channel that does not exist included.
pub(crate) fn channel_known(state: Option<&ServerState>, cid: &str) -> bool {
    state.is_some_and(|s| s.channels.contains_key(cid))
}

/// A holder's answer to `request`, built exactly as the swarm's responder builds it.
#[cfg(test)]
pub(crate) fn answer_request(holder: &crate::storage::MessageStore, request: &HavenMessage) -> MessageEnvelope {
    let HavenMessage::ChannelSyncRequest { server_id, channel_id, since_timestamp, sender_timestamps, gap, partial_ok, until, newest_first, limit, from_row, until_mid, after_mid, ask, gap_after, changes, changes_after, mids } = request.clone() else {
        panic!("a channel sync request")
    };
    let shape = PageShape { newest_first, limit, from_row, until_mid, after_mid, ask, gap_after: gap_after.map(|c| *c), changes: changes.map(|c| *c), changes_after: changes_after.map(|c| *c), changes_refused: false, mids };
    build_channel_sync_batch(holder, &server_id, &channel_id, since_timestamp, &sender_timestamps, gap.as_ref(), partial_ok, until, shape).expect("a page").0
}

/// How the asker takes an ascending page (`ChannelAsks::hear_asc`), for tests: `Last`
/// ends the ask, `Next` follows the same holder, `Stuck` moves to another.
#[cfg(test)]
#[derive(Debug, PartialEq, Eq)]
pub(crate) enum AscPage {
    Last,
    Next,
    Stuck,
}

#[cfg(test)]
impl AscPage {
    pub(crate) fn of(has_more: Option<bool>, held_from: Option<i64>, items: &[SyncMessageItem]) -> Self {
        match (has_more == Some(true), held_from) {
            (true, _) if asc_page_end(items, true).is_some() => AscPage::Next,
            (true, _) | (false, Some(_)) => AscPage::Stuck,
            (false, None) => AscPage::Last,
        }
    }
}

/// A channel sync page as it arrived.
pub(crate) struct IncomingPage {
    pub(crate) messages: Vec<SyncMessageItem>,
    pub(crate) total: u32,
    pub(crate) has_more: Option<bool>,
    pub(crate) held_from: Option<i64>,
    pub(crate) ask: Option<u64>,
    pub(crate) gap_seen: Option<Box<GapEcho>>,
    pub(crate) changes_seen: Option<Box<ChangeEcho>>,
    /// The batch's echo of a newest-first ask: a peek's page must answer its direction.
    pub(crate) newest_first: bool,
}

/// What a landed page asks of the swarm: events to emit (after the commit), the next
/// ask to send, the progress line and whether a catch-up chain ended.
#[derive(Default)]
pub(crate) struct PageLanded {
    pub(crate) new_count: u32,
    pub(crate) events: Vec<NetworkEvent>,
    pub(crate) next: Option<(String, HavenMessage)>,
    /// A catch-up's line: (received, total, older).
    pub(crate) progress: Option<(u32, u32, bool)>,
    /// A newest-first page's "Loading older messages" line.
    pub(crate) fill: Option<super::history_fill::FillLine>,
    /// An ascending chain ended: emit its completion now (descending pages complete in
    /// batches, `HistoryFill::flush`).
    pub(crate) completed: bool,
    /// Vault manifests the page's accepted rows handed over with their cards, (file id,
    /// post, manifest JSON), judged against our stored cards by
    /// `vault_ops::hear_handed_manifests`.
    pub(crate) handed: Vec<(String, String, String)>,
    /// The page's transaction failed, so none of its rows are here.
    pub(crate) dropped: bool,
}

/// Reactions one synced item may carry into the verifier (HOL-SEC-255): the store keeps
/// at most the three latest per reactor, and a server's MLS group holds at most 512
/// members, so an honest item rarely nears it.
pub(crate) const ITEM_REACTIONS_MAX: usize = 3 * 512;
/// Signature checks one channel page may cost us (its items, reactions and removals),
/// judged inline on the event loop. A responder packs its pages under it (`fit_page`);
/// a page past it ends at the last item that fits and the rest is asked again.
pub(crate) const PAGE_VERIFY_BUDGET: usize = 4_096;
/// Items one channel page may carry: an honest page holds at most a tail, a gap and a
/// change page; more is refused whole.
pub(crate) const PAGE_ITEMS_MAX: usize = 2_048;

/// What [`cap_page_changes`] did to a page.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct PageCap {
    /// An item carried more reactions or removals than its own caps allow: the surplus
    /// was dropped unjudged (no honest item carries that many).
    pub(crate) trimmed: bool,
    /// The page passed its verify budget: the items past it, in walk order, were dropped
    /// whole (an honest responder packs under the budget, `fit_page`).
    pub(crate) cut: bool,
}

impl PageCap {
    pub(crate) fn any(&self) -> bool {
        self.trimmed || self.cut
    }
}

/// What one item costs the verifier: its own signature, each reaction and removal.
pub(crate) fn item_checks(item: &SyncMessageItem) -> usize {
    1 + item.reactions.len() + item.unreacts.len()
}

/// Bound what a page makes us verify BEFORE any check runs (HOL-SEC-255): per item, at
/// most three reactions per reactor spelling and [`ITEM_REACTIONS_MAX`] in all (in the
/// sender's order, as its byte trim keeps them), at most [`UNREACTS_MAX`] removals; per
/// page, [`PAGE_VERIFY_BUDGET`] checks, spent in walk order (oldest first, newest first
/// for a descending page). An item that does not fit ends the page there: it and every
/// item past it are dropped whole, so nothing lands without all its changes and the walk
/// goes on from the last item kept.
///
/// [`UNREACTS_MAX`]: crate::storage::messages::UNREACTS_MAX
pub(crate) fn cap_page_changes(items: &mut Vec<SyncMessageItem>, newest_first: bool) -> PageCap {
    let per = crate::storage::messages::REACTIONS_PER_REACTOR;
    let mut cap = PageCap::default();
    for item in items.iter_mut() {
        let before = item.reactions.len() + item.unreacts.len();
        let mut seen: HashMap<String, usize> = HashMap::new();
        item.reactions.retain(|r| {
            let n = seen.entry(r.p.clone()).or_default();
            *n += 1;
            *n <= per
        });
        item.reactions.truncate(ITEM_REACTIONS_MAX);
        item.unreacts.truncate(crate::storage::messages::UNREACTS_MAX);
        cap.trimmed |= item.reactions.len() + item.unreacts.len() < before;
    }
    let mut order: Vec<usize> = (0..items.len()).collect();
    order.sort_by(|&a, &b| {
        let (a, b) = ((items[a].ts, items[a].mid.as_deref()), (items[b].ts, items[b].mid.as_deref()));
        if newest_first { b.cmp(&a) } else { a.cmp(&b) }
    });
    let mut left = PAGE_VERIFY_BUDGET;
    let mut keep = vec![false; items.len()];
    for i in order {
        let cost = item_checks(&items[i]);
        if cost > left {
            cap.cut = true;
            break;
        }
        left -= cost;
        keep[i] = true;
    }
    if cap.cut {
        let mut keep = keep.into_iter();
        items.retain(|_| keep.next().unwrap_or(false));
    }
    if cap.any() {
        hollow_log!("[HOLLOW-SECURITY] A channel page carried more than we judge: the surplus was dropped unjudged ({cap:?})");
    }
    cap
}

/// Whether every served item lies where its ask asked: past an ascending keyset cursor
/// and its `from_row` (down to `kept_from` when its change compare covers kept rows below
/// it), strictly below a descending cursor, and every keyed item names an id. A page
/// reaching outside its ask lands nothing.
/// A change compare over our kept rows (below the ask's `from_row`, down to `kept_from`)
/// lands only changes to rows we hold there: any other row it names is dropped unseen.
pub(crate) fn drop_unheld_kept(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    shape: &super::channel_asks::Shape,
    kept_from: Option<i64>,
    items: &mut Vec<SyncMessageItem>,
) {
    if let (Some(k), super::channel_asks::Shape::Asc { from_row: Some(r), .. }) = (kept_from, shape) {
        items.retain(|m| m.ts >= *r || m.ts < k || store.channel_holds_message(sid, cid, m.mid.as_deref()));
    }
}

pub(crate) fn page_fits_ask(shape: &super::channel_asks::Shape, items: &[SyncMessageItem], kept_from: Option<i64>) -> bool {
    use super::channel_asks::Shape;
    fn keyed(m: &SyncMessageItem) -> Option<(i64, &str)> {
        m.mid.as_deref().map(|mid| (m.ts, mid))
    }
    match shape {
        Shape::Asc { after, from_row, .. } => items.iter().all(|m| {
            from_row.is_none_or(|r| m.ts >= kept_from.map_or(r, |k| k.min(r)))
                && after.as_ref().is_none_or(|(ts, mid)| keyed(m).is_some_and(|k| k > (*ts, mid.as_str())))
        }),
        Shape::Desc { below, .. } => items
            .iter()
            .all(|m| keyed(m).is_some_and(|k| below.as_ref().is_none_or(|(ts, mid)| k < (*ts, mid.as_str())))),
        Shape::Ids { ids, .. } => items.iter().all(|m| m.mid.as_ref().is_some_and(|mid| ids.contains(mid))),
    }
}

/// Whether `from` may backfill `cid` into our history: a device of a current member who
/// can read it, never a revoked key (a removed device another roster still counts
/// resolves to that member again, HOL-SEC-243) and never a bare master id. Stricter than
/// [`super::crypto_handler::channel_readable_by`]: a guest reads history, never writes it.
pub(crate) fn page_sender_allowed(state: Option<&ServerState>, from: &str, cid: &str) -> bool {
    super::crypto_handler::sync_partner(state, from, Some(cid)) && !super::resolver::is_bare_master(from)
}

/// Who created a channel, as our CRDT state folded it (never a field from a page): the
/// author of the `ChannelAdded` op that made it as it stands, or for the #general a
/// founding seeds (no op adds it), the server's owner. `None` when we hold no such op
/// (it sits in a snapshot base) or that identity is no longer a member: a creator who
/// left, was kicked, banned or removed confirms nothing (the start-confirmation rule,
/// `channel_asks::confirms`).
pub(crate) fn channel_creator(state: &ServerState, cid: &str) -> Option<String> {
    use crate::crdt::operations::CrdtPayload;
    let created = state.stamps.channels.get(cid).and_then(|s| s.created.clone());
    let added = created.as_ref().and_then(|at| {
        state
            .every_held()
            .find(|op| op.hlc == *at && matches!(&op.payload, CrdtPayload::ChannelAdded { channel_id, .. } if channel_id == cid))
            .map(|op| op.author.clone())
    });
    let seeded = || {
        let general = format!("{}-general", &state.server_id[..8.min(state.server_id.len())]);
        (cid == general).then(|| state.current_owner()).flatten()
    };
    // Not once that identity has left, been kicked or banned: its membership now must
    // reach back to when the channel was made.
    let unbroken = |m: &String| {
        let Some(at) = created.as_ref() else { return true };
        state
            .member_record
            .get(m)
            .and_then(|spans| spans.last())
            .filter(|span| span.until_ms == u64::MAX)
            .is_some_and(|span| span.from_hlc.as_ref().map_or(span.from_ms <= at.physical_ms, |from| from <= at))
    };
    added.or_else(seeded).filter(|m| state.is_member(m) && !state.is_banned(m) && unbroken(m))
}

/// Whether THIS device made the channel: the creator is our identity (a member since, as
/// `channel_creator` judges) and the device proof of the op that made it (the
/// `ChannelAdded`, or the founding for a seeded #general) names this device's key. Only
/// then does holding nothing of it mean holding it whole; a sibling, or anyone holding a
/// proof-less op, holds nothing it can vouch for (B2).
pub(crate) fn channel_made_here(state: &ServerState, cid: &str, local_master: &str) -> bool {
    use crate::crdt::operations::CrdtPayload;
    let Some(device) = state.device_signer().map(|k| k.peer_id()) else { return false };
    if channel_creator(state, cid).as_deref() != Some(local_master) {
        return false;
    }
    let general = format!("{}-general", &state.server_id[..8.min(state.server_id.len())]);
    let created = state.stamps.channels.get(cid).and_then(|s| s.created.clone());
    let made = |op: &&crate::crdt::operations::CrdtOp| match &op.payload {
        CrdtPayload::ChannelAdded { channel_id, .. } => channel_id == cid && created.as_ref() == Some(&op.hlc),
        CrdtPayload::ServerCreated { .. } => cid == general && created.is_none(),
        _ => false,
    };
    state.every_held().filter(|op| op.author == local_master).find(made).and_then(|op| op.proven_device()) == Some(device.as_str())
}

/// Land a channel sync page from `from`: every page is judged by the ask it names (its
/// nonce) and must lie inside that ask; one from a device that is not a sync partner
/// now (a removed, revoked or bare master key) or that names no ask of ours lands
/// nothing (HOL-SEC-243, the asked-set). Descending pages move the hole (only by rows
/// that landed, only down) and make start claims; ascending ones catch up.
#[allow(clippy::too_many_arguments)]
pub(crate) fn receive_channel_page(
    store: &crate::storage::MessageStore,
    asks: &mut super::channel_asks::ChannelAsks,
    state: Option<&ServerState>,
    sid: &str,
    cid: &str,
    from: &str,
    local_peer: &str,
    mut page: IncomingPage,
    on_screen: bool,
) -> Option<PageLanded> {
    use super::channel_asks::{DescPage, Shape};
    let now = std::time::Instant::now();
    if !page_sender_allowed(state, from, cid) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a sync page of {cid} from {from}: not a member device who may read it");
        return None;
    }
    if !channel_known(state, cid) {
        return None;
    }
    if !state.is_some_and(|s| fill_visible(s, sid, local_peer, cid)) {
        hollow_log!("[HOLLOW-SYNC] Dropped a sync page of {cid}: we may no longer read it");
        return None;
    }
    // A peek (T5) has its own asked-set: its page is shown from memory, never stored,
    // and a fill, tail or catch-up nonce never names one.
    if let Some(nonce) = page.ask
        && let Some(peek) = asks.peeks.take(sid, cid, from, nonce, now)
    {
        asks.peeks.note_named(from);
        return Some(super::history_peek::land(store, state, asks, peek, page));
    }
    let legacy = page.ask.is_none();
    let taken = match page.ask {
        Some(nonce) => asks.take(sid, cid, from, nonce, now),
        None => super::legacy_014::take(asks, sid, cid, from, now),
    };
    if !legacy && taken.is_some() {
        asks.peeks.note_named(from);
    }
    let Some(taken) = taken else {
        hollow_log!("[HOLLOW-SYNC] Dropped a page of {cid} from {from}: it answers no ask of ours");
        return None;
    };
    if legacy {
        // 0.14-interop (L1): an old app ignores from_row and the keyset cursor.
        super::legacy_014::trim_to_ask(&taken.asked.shape, &mut page.messages);
    }
    let kept_from = taken.asked.check.as_ref().and_then(|c| c.changes.rows_from);
    drop_unheld_kept(store, sid, cid, &taken.asked.shape, kept_from, &mut page.messages);
    let fits = page_fits_ask(&taken.asked.shape, &page.messages, kept_from)
        && !matches!(&taken.asked.shape, Shape::Desc { held_oldest: Some(o), kind: super::channel_asks::DescKind::Tail, .. }
            if page.messages.iter().map(|m| m.ts).max().is_some_and(|newest| newest < *o));
    let fits = fits && page.messages.len() <= PAGE_ITEMS_MAX;
    if !fits {
        hollow_log!("[HOLLOW-SECURITY] Dropped a page of {cid} from {from}: it reaches outside what we asked");
        if matches!(taken.asked.shape, Shape::Desc { .. }) {
            asks.hear_desc(&taken, &DescPage::HandOn, now);
        }
        return None;
    }
    let cap = cap_page_changes(&mut page.messages, matches!(taken.asked.shape, Shape::Desc { .. }));
    if cap.cut {
        // Only a page no honest member sends: what it left out is asked again from the
        // last item kept, by this holder (a full page) or the next.
        page.has_more = Some(true);
    }
    match taken.asked.shape.clone() {
        Shape::Asc { after, from_row, walk } => {
            let served = page.messages.len();
            // 0.14-interop: an old app's next page starts at the cursor's millisecond, as
            // its order inside one is not ours; a page that moved no cursor is not followed.
            let old_app = asks.is_legacy(from);
            let next = asc_page_end(&page.messages, after.is_some() && !old_app).filter(|n| after.as_ref().is_none_or(|a| n > a));
            let judged = taken.asked.check.is_some();
            let (mut landed, mut landing) = land_rows(store, state, sid, cid, &mut page.messages, local_peer, judged);
            if cap.any() {
                // What we dropped unjudged may differ: never a settle, never a check.
                landing = Landing::default();
            }
            // A dropped page is one its holder did not give: the next holder is asked from
            // where our rows end, never this one from past what was lost.
            let served = if landed.dropped { 0 } else { served };
            let has_more = page.has_more == Some(true) || landed.dropped;
            let heard = asks.hear_asc(&taken, served, has_more, page.held_from, next, now);
            if let Some(check) = taken.asked.check.as_ref() {
                let our_device = state.and_then(|s| s.device_signer()).map(|k| k.peer_id());
                hear_compares(store, asks, sid, cid, from, local_peer, our_device.as_deref(), &page, check, after.is_none() && !legacy, &landing, now);
            }
            // A2: back from a long absence, the rest comes newest first, never this
            // holder's next ascending page.
            let held = taken.asked.held.filter(|_| {
                heard.follow.is_some() && !heard.continued && !legacy && !old_app && !walk && taken.asked.slot == super::channel_asks::Slot::Catch
            });
            if let Some(held) = held
                && let Some((page_end, _)) = heard.follow.as_ref()
                && page.total.saturating_sub(held.rows) > RETURN_TAIL_MISSING
                && let Some(first) = turn_to_newest(store, asks, sid, cid, from, held, *page_end, page.total, now)
            {
                landed.next = first;
                // The page's own line, as any first page's; its rows complete with the
                // fill's first pages, so the line stays until the newest rows land.
                landed.progress = Some((page.messages.len() as u32, page.total, false));
                asks.history.landed(sid, landed.new_count, super::history_fill::Urgency::Background, now);
                return Some(landed);
            }
            if let Some(after) = heard.follow {
                let shape = Shape::Asc { after: Some(after.clone()), from_row, walk };
                if let Some(nonce) = asks.record(sid, cid, from, taken.asked.slot, shape, Some(&taken.asked), now) {
                    landed.next = Some((from.to_string(), channel_next_page_request(store, sid, cid, after, nonce, old_app)));
                }
            } else if !old_app {
                continuation_ask(asks, store, sid, cid, from, &taken.asked, now);
            }
            if walk && !has_more && page.held_from.is_none() {
                super::legacy_014::finish_walk(store, sid, cid, &super::resolver::resolve(from));
            }
            // The progress line adds up every page, so only a chain's first page brings
            // what is left to sync.
            let total = if heard.continued { 0 } else { page.total };
            if total > 0 || (heard.continued && served > 0) {
                landed.progress = Some((page.messages.len() as u32, total, false));
            }
            if !has_more && taken.asked.slot == super::channel_asks::Slot::Catch {
                store.answered_mid_reask("ch", sid, cid);
            }
            landed.completed = !has_more;
            Some(landed)
        }
        Shape::Ids { .. } => {
            asks.end_aside(&taken);
            keep_where_held_whole(store, sid, cid, &mut page.messages);
            let (mut landed, _) = land_rows(store, state, sid, cid, &mut page.messages, local_peer, false);
            store.answered_mid_reask("ch", sid, cid);
            landed.completed = true;
            Some(landed)
        }
        Shape::Desc { kind, contiguous, held_nothing, limit, .. } => {
            use super::channel_asks::DescKind;
            let served = page.messages.len();
            let first = desc_page_next(&page.messages);
            let full = cap.cut
                || served >= usize::from(limit)
                || page.messages.iter().map(|m| json_len(m) + 1).sum::<usize>() >= SYNC_PAGE_WIRE_BYTES / 2;
            super::crypto_handler::backfill_filter(state, cid, &mut page.messages);
            // A page with nothing more below says where its millisecond ends: the hole's top
            // then lies at a millisecond's edge, as a cleared holder's would (AR-39).
            let end_from = desc_end_from(page.has_more, page.held_from);
            let held_nothing = held_nothing && kind == DescKind::Tail;
            // A start claimed of a tail sent while we held nothing still needs a hole to
            // claim: what lands later (live, or a confirm's rows) vouches only from then.
            // Not for a channel THIS device made: holding nothing of it, it holds it whole,
            // and the creator's word must stay a full holder's (a founder's).
            let starts = page.has_more != Some(true) && page.held_from.is_none() && contiguous;
            let ours = state.is_some_and(|s| channel_made_here(s, cid, local_peer));
            let eager_from = (held_nothing && starts && !ours).then(|| taken.asked.sent_ms().saturating_sub(max_drift_ms()));
            let before = store.channel_hole(sid, cid);
            let returning = before.as_ref().is_some_and(|h| h.returned);
            let (new_count, events, bottom, handed) = land_desc_rows(store, sid, cid, &page.messages, local_peer, contiguous, held_nothing, end_from, eager_from);
            let outcome = match (page.has_more == Some(true), page.held_from) {
                (true, _) => match first {
                    Some(next) if full => DescPage::More(next),
                    _ => DescPage::HandOn,
                },
                (false, Some(_)) => DescPage::Short,
                (false, None) if contiguous => DescPage::Start,
                (false, None) => DescPage::HandOn,
            };
            asks.hear_desc(&taken, &outcome, now);
            let by = super::resolver::resolve(from);
            let hole = store.channel_hole(sid, cid);
            let top = hole.as_ref().and_then(|h| h.top()).map(|(ts, mid)| (ts, mid.unwrap_or_default()));
            if kind == DescKind::Confirm && bottom.is_some() {
                // Rows below the claimed top: the claim was wrong.
                asks.end_claim(sid, cid);
                let _ = store.unclaim_channel_hole(sid, cid);
                asks.history.dirty(sid);
            } else if outcome == DescPage::Start
                && let Some(keep) = store.keep_floor(sid, super::types::now_ms())
                && hole.as_ref().is_none_or(|h| keep >= h.from)
            {
                // The walk reached what this device keeps (its window or the server's
                // retention), not the channel's start: the hole goes into the mark, never a
                // claim.
                let _ = store.absorb_at_keep_floor(sid, cid, keep);
                asks.end_fill(sid, cid);
                asks.history.dirty(sid);
            } else if outcome == DescPage::Start && hole.as_ref().is_some_and(|h| h.from > 0) {
                // N1: an old hole's stretch reached its floor: below it the channel is held.
                // A floor at 0 (pre-T2 holes, a scrubbed copy's) is the channel's start,
                // claimed like any other (S1).
                let _ = store.close_channel_hole(sid, cid);
                asks.end_fill(sid, cid);
                asks.history.dirty(sid);
            } else if outcome == DescPage::Start && (hole.is_some() || held_nothing || kind == DescKind::Confirm) {
                let creator = state.and_then(|s| channel_creator(s, cid));
                match asks.claim(sid, cid, &by, top.clone(), creator.as_deref(), now) {
                    super::channel_asks::ClaimStep::Confirmed(how, witnesses) => {
                        confirm_start(store, asks, sid, cid, how, &witnesses, top.as_ref());
                    }
                    super::channel_asks::ClaimStep::NeedConfirm => asks.history.dirty(sid),
                }
            }
            if returning && !store.channel_hole_open(sid, cid) {
                // A2: the return's compares (gaps, changes) stopped at its turn, as nothing
                // below the top was vouched for; whole again, one catch-up compares afresh.
                asks.history.catch_after_tail(sid, cid, &[]);
            }
            if kind == DescKind::Tail && (bottom.is_some() || outcome == DescPage::Start) && hole.is_some() {
                // S1-2, and an empty start claimed while the hole is eager: what came since
                // the join, from a person other than the claimant.
                asks.history.catch_after_tail(sid, cid, std::slice::from_ref(&by));
            }
            let urgency = match kind {
                DescKind::Up => super::history_fill::Urgency::Now,
                _ if on_screen => super::history_fill::Urgency::Now,
                DescKind::Tail => super::history_fill::Urgency::Tail,
                DescKind::Fill | DescKind::Confirm => super::history_fill::Urgency::Background,
            };
            asks.history.landed(sid, new_count, urgency, now);
            let below = store.channel_hole(sid, cid).map(|h| h.below);
            let fill = asks.history.line_page(sid, cid, page.messages.len(), new_count, below, || fill_span(store, state, sid, cid, before.as_ref()), now);
            Some(PageLanded { new_count, events, next: None, progress: None, fill, completed: false, handed, dropped: false })
        }
    }
}

/// The event a fill line goes to Dart as.
pub(crate) fn fill_line_event(sid: &str, cid: &str, line: super::history_fill::FillLine) -> NetworkEvent {
    NetworkEvent::MessageSyncProgress {
        server_id: sid.to_string(),
        channel_id: cid.to_string(),
        received_count: line.rows,
        total_count: 0,
        older: true,
        reached: line.reached,
        done: line.done,
    }
}

/// Where a fill line's span runs: from our clock (for every hole, so a line begun again
/// after a stall or restart agrees with the last one) down to the highest point the fill
/// stops at: the hole's floor, what this device keeps, or the channel's birth. Display
/// only: a channel stamp a member forged moves nothing but this line.
fn fill_span(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    sid: &str,
    cid: &str,
    hole: Option<&crate::storage::messages::ChannelHole>,
) -> (i64, Option<i64>) {
    let now = super::types::now_ms();
    let floor = hole.map(|h| h.from).filter(|from| *from > 0);
    let born = state.and_then(|s| channel_born_ms(s, cid));
    (now, [floor, store.keep_floor(sid, now), born].into_iter().flatten().max())
}

/// When the channel was made: its add's clock, or for the #general a server is founded
/// with (no add of its own), the founding. Any other channel without an add stamp has no
/// known birth.
fn channel_born_ms(state: &ServerState, cid: &str) -> Option<i64> {
    use crate::crdt::operations::CrdtPayload;
    let added = state.stamps.channels.get(cid).and_then(|s| s.created.as_ref());
    let head = state.server_id.get(..8).unwrap_or(&state.server_id);
    let seeded = cid.strip_prefix(head) == Some("-general");
    let founded = || {
        seeded.then(|| state.op_log.first().filter(|op| matches!(op.payload, CrdtPayload::ServerCreated { .. })).map(|op| &op.hlc)).flatten()
    };
    added.or_else(founded).and_then(|hlc| i64::try_from(hlc.physical_ms).ok())
}

/// A2: a member back from a long absence takes the channel newest first. A hole opens from
/// where the first page ended (the cursor its next page would have taken), held within the
/// catch-up's own marks, up to our clock, so the device vouches only from the top until
/// the fill comes down (decision 4). The holder that answered gets the first descending
/// ask (or the fill's own holder, if one is under way); the scheduler fills the rest.
/// `None` = not turned (a clear, a hole already open, a page ending below our lowest
/// mark); `Some(None)` = turned, the scheduler asks.
#[allow(clippy::too_many_arguments)]
fn turn_to_newest(
    store: &crate::storage::MessageStore,
    asks: &mut super::channel_asks::ChannelAsks,
    sid: &str,
    cid: &str,
    from: &str,
    held: super::channel_asks::Held,
    page_end: i64,
    total: u32,
    now: std::time::Instant,
) -> Option<Option<(String, HavenMessage)>> {
    use super::channel_asks::{DescKind, Holder, Standing};
    // Below the page's end every sender's rows came on it; above it, any sender's may be
    // missing, however fresh our newest row. A page ending below our lowest mark leaves
    // rows under the floor nothing would ask: no turn, the ascending chain goes on.
    let floor = page_end.min(held.from);
    if floor < held.lowest {
        return None;
    }
    let top = super::types::now_ms();
    if !store.open_return_hole(sid, cid, floor, top).unwrap_or(false) {
        return None;
    }
    hollow_log!(
        "[HOLLOW-SYNC] {cid} in {sid}: {} rows missed, taken newest first",
        total.saturating_sub(held.rows)
    );
    asks.end_catch_up(sid, cid, from, now);
    asks.history.dirty(sid);
    let holder = Holder { device: from.to_string(), master: super::resolver::resolve(from), standing: Standing::Established };
    let top = Some((top, String::new()));
    let device = asks.start_fill(sid, cid, DescKind::Up, top, std::slice::from_ref(&holder), None, &[], now);
    Some(device.and_then(|device| desc_ask(asks, store, sid, cid, &device, DescKind::Up, None, true).map(|ask| (device, ask))))
}

/// A start confirmed (by the channel's creator or two identities): the hole closes and
/// the device knows it holds the channel whole, so it answers as a full holder.
pub(crate) fn confirm_start(
    store: &crate::storage::MessageStore,
    asks: &mut super::channel_asks::ChannelAsks,
    sid: &str,
    cid: &str,
    how: super::channel_asks::Confirmation,
    witnesses: &[String],
    top: Option<&(i64, String)>,
) {
    use crate::storage::messages::{KNOWN_CREATOR, KNOWN_START2};
    let source = match how {
        super::channel_asks::Confirmation::Creator => KNOWN_CREATOR,
        super::channel_asks::Confirmation::Two => KNOWN_START2,
    };
    hollow_log!("[HOLLOW-SYNC] Where {cid} starts is confirmed ({source}): its history here is whole");
    let top = top.map(|(ts, mid)| (*ts, mid.as_str()));
    let _ = store.confirm_channel_start_by(sid, cid, source, witnesses, top, super::types::now_ms());
    asks.end_fill(sid, cid);
    asks.end_claim(sid, cid);
    asks.history.settle(sid, cid, None);
}

/// How an ascending page landed, for the settle and the check (S4).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Landing {
    /// No row inserted, and no held row's change key or sender moved: our own gates'
    /// refusals allowed (they would repeat).
    pub(crate) applied_nothing: bool,
    /// `applied_nothing`, nothing dropped or stripped by our gates, and committed.
    pub(crate) quiet: bool,
}

/// Open a page's transaction. A page that gets none lands nothing: row by row, each would
/// hold the event loop for its own wait and disk sync. The next catch-up brings it.
fn page_begins(store: &crate::storage::MessageStore, cid: &str) -> bool {
    store.begin_transaction().inspect_err(|e| hollow_log!("[HOLLOW-SYNC] Dropped a page of {cid}: {e}")).is_ok()
}

/// Land an ascending page's rows in one transaction (one fsync, not one per row).
/// `judged` = the ask compared, so the landing reports what it applied (each held
/// row's change key is computed before and after: at most a page of rows).
fn land_rows(
    store: &crate::storage::MessageStore,
    state: Option<&ServerState>,
    sid: &str,
    cid: &str,
    messages: &mut Vec<SyncMessageItem>,
    local_peer: &str,
    judged: bool,
) -> (PageLanded, Landing) {
    let filtered = super::crypto_handler::backfill_filter(state, cid, messages);
    let mids: Vec<&str> = if judged { messages.iter().filter_map(|m| m.mid.as_deref()).collect() } else { Vec::new() };
    let limit = crate::node::frame_auth::stored_stamp_limit(super::types::now_ms());
    let before = judged.then(|| store.change_snapshot(&mids, limit));
    let dropped = || (PageLanded { dropped: true, ..PageLanded::default() }, Landing::default());
    if !page_begins(store, cid) {
        return dropped();
    }
    let mut pk_cache = PkCache::new();
    let (mut new_count, mut events, mut refused, mut handed) = (0u32, Vec::new(), false, Vec::new());
    for msg in messages.iter() {
        let (inserted, item_events, accepted) = ingest_synced_channel_item_judged(store, sid, cid, msg, local_peer, &mut pk_cache);
        new_count += inserted;
        refused |= !accepted;
        events.extend(item_events);
        handed.extend(accepted.then(|| handed_manifest(msg)).flatten());
    }
    if let Err(e) = store.commit_transaction() {
        hollow_log!("[HOLLOW-SYNC] Dropped a page of {cid}: {e}");
        let _ = store.rollback_transaction();
        return dropped();
    }
    let applied_nothing = new_count == 0 && before.is_some_and(|b| b.is_ok_and(|b| store.change_snapshot(&mids, limit).is_ok_and(|a| a == b)));
    let landing = Landing { applied_nothing, quiet: applied_nothing && !filtered && !refused };
    (PageLanded { new_count, events, handed, ..PageLanded::default() }, landing)
}

/// The vault manifest a row ingest accepted hands over with its own card, as (file id,
/// post, JSON).
fn handed_manifest(msg: &SyncMessageItem) -> Option<(String, String, String)> {
    let fm = msg.file_meta.as_ref()?;
    let vm = fm.vm.as_deref().filter(|vm| vm.len() <= super::vault_ops::HANDED_MANIFEST_MAX)?;
    (msg.file_id.as_deref() == Some(fm.fid.as_str())).then_some(())?;
    Some((fm.fid.clone(), msg.mid.clone()?, vm.clone()))
}

/// What a catch-up page's echoes mean here (HOL-SEC-245): a whole change compare that
/// applied nothing settles its days with that device; a cut one parks its cursors for
/// one continuation; and a first page that compared rows AND changes whole and landed
/// quiet stamps the channel's check record (the archive's line, nothing else).
#[allow(clippy::too_many_arguments)]
pub(crate) fn hear_compares(
    store: &crate::storage::MessageStore,
    asks: &mut super::channel_asks::ChannelAsks,
    sid: &str,
    cid: &str,
    from: &str,
    local_peer: &str,
    our_device: Option<&str>,
    page: &IncomingPage,
    check: &super::channel_asks::CheckAsk,
    first_named: bool,
    landing: &Landing,
    now: std::time::Instant,
) {
    // An echo that does not answer what we sent is read as none: its days are never
    // settled, its cursor never parked, and the page never stamps.
    let cursor_ok = |c: &Option<RowCursor>| c.as_ref().is_none_or(|c| c.mid.is_empty() || super::crypto_handler::is_signed_id_shape(&c.mid));
    let gap_seen = page.gap_seen.as_deref().filter(|g| cursor_ok(&g.more));
    let changes_seen = page
        .changes_seen
        .as_deref()
        .filter(|e| cursor_ok(&e.more) && super::channel_asks::echo_fits(&check.changes, &e.days));
    if (page.gap_seen.is_some() && gap_seen.is_none()) || (page.changes_seen.is_some() && changes_seen.is_none()) {
        hollow_log!("[HOLLOW-SECURITY] {from}'s compare echo of {cid} answers no digest we sent: read as none");
    }
    if let Some(echo) = changes_seen.filter(|e| e.more.is_none())
        && landing.applied_nothing
    {
        asks.compare.settle(from, sid, cid, &check.changes, &echo.days, now);
    }
    let gap_more = gap_seen.and_then(|g| g.more.clone());
    let change_more = changes_seen.and_then(|c| c.more.clone());
    if gap_more.is_some() || change_more.is_some() {
        asks.compare.park(from, sid, cid, gap_more, change_more);
    }
    let whole = first_named
        && !check.cont
        && check.gap_ok
        && page.has_more.is_none()
        && page.held_from.is_none()
        && gap_seen == Some(&GapEcho { more: None })
        && changes_seen.is_some_and(|c| c.more.is_none())
        && landing.quiet
        && !super::resolver::same_identity(from, local_peer);
    if !whole {
        return;
    }
    let Some(device) = our_device else { return };
    let witness = super::resolver::resolve(from);
    match store.note_channel_check(sid, cid, check.rows_from, check.changes.until, &witness, device) {
        Ok(()) => hollow_log!("[HOLLOW-SYNC] {cid} in {sid} matched {witness}'s copy: check noted"),
        Err(e) => hollow_log!("[HOLLOW-SYNC] Could not note the check of {cid}: {e}"),
    }
}

/// Where a descending page with nothing more below is whole from: the holder's
/// `held_from` (a partial holder whose own top lies inside a millisecond vouches from
/// the next one), or every row when it vouches from the start; `None` while more lies
/// below.
fn desc_end_from(has_more: Option<bool>, held_from: Option<i64>) -> Option<i64> {
    (has_more != Some(true)).then(|| held_from.unwrap_or(i64::MIN))
}

/// Land a descending page's rows and move the hole in the same transaction, before any
/// watermark can move: only by the oldest row ingest ACCEPTED (a forged or filtered row
/// places nothing), only down, only on a contiguous chain. A page landing no row opens
/// an eager hole vouching from `eager_from` when given. Returns that row.
#[allow(clippy::too_many_arguments)]
fn land_desc_rows(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    messages: &[SyncMessageItem],
    local_peer: &str,
    contiguous: bool,
    held_nothing: bool,
    end_from: Option<i64>,
    eager_from: Option<i64>,
) -> (u32, Vec<NetworkEvent>, Option<(i64, String)>, Vec<(String, String, String)>) {
    if !page_begins(store, cid) {
        return (0, Vec::new(), None, Vec::new());
    }
    let mut pk_cache = PkCache::new();
    let (mut new_count, mut events, mut bottom): (u32, Vec<NetworkEvent>, Option<(i64, String)>) = (0, Vec::new(), None);
    let mut handed = Vec::new();
    for msg in messages {
        let (inserted, item_events, accepted) = ingest_synced_channel_item_judged(store, sid, cid, msg, local_peer, &mut pk_cache);
        new_count += inserted;
        events.extend(item_events);
        handed.extend(accepted.then(|| handed_manifest(msg)).flatten());
        if let (true, Some(mid)) = (accepted, msg.mid.as_ref()) {
            let row = (msg.ts, mid.clone());
            if bottom.as_ref().is_none_or(|b| row < *b) {
                bottom = Some(row);
            }
        }
    }
    let whole_ms = |ts: i64| end_from.is_some_and(|from| ts >= from);
    let top = bottom.as_ref().map(|(ts, mid)| (*ts, if whole_ms(*ts) { "" } else { mid.as_str() }));
    let noted = match (bottom.is_none(), eager_from) {
        (true, Some(live_from)) => store.open_top_holes(sid, &[cid.to_string()], i64::MIN, live_from).map(|_| None),
        _ => store.note_top_page(sid, cid, contiguous, held_nothing, top),
    };
    match noted.and_then(|_| store.commit_transaction()) {
        Ok(()) => (new_count, events, bottom, handed),
        Err(e) => {
            hollow_log!("[HOLLOW-SYNC] Dropped a page of {cid}: {e}");
            let _ = store.rollback_transaction();
            (0, Vec::new(), None, Vec::new())
        }
    }
}

// ── 13. UpdateChannelLayout ───────────────────────────────────────────

pub(crate) async fn handle_update_channel_layout(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    layout_json: String,
    crdt_store: &CrdtStore,
) -> bool {
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        None,
        CrdtPayload::ChannelLayoutUpdated { layout_json: layout_json.clone() },
        &format!("Updating channel layout, layout_json={layout_json}"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await
}

// ── 14. PinMessage ────────────────────────────────────────────────────

pub(crate) async fn handle_pin_message(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    channel_id: String,
    message_id: String,
    post_author: Option<String>,
    crdt_store: &CrdtStore,
) -> bool {
    let stop = author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        None,
        CrdtPayload::MessagePinned { channel_id: channel_id.clone(), message_id: message_id.clone() },
        &format!("Pinning message {message_id} in channel {channel_id}"),
        NetworkEvent::MessagePinned { server_id: server_id.clone(), channel_id: channel_id.clone(), message_id: message_id.clone() },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await;
    // The companion binds the post's author to the pin just made, by its clock (T5b F1):
    // only for our own pin that stands, never when the pin was refused.
    let Some(author) = post_author else { return stop };
    let Some(state) = server_states.get_mut(&server_id) else { return stop };
    let pin = state.stamps.pins.get(&channel_id).and_then(|x| x.get(&message_id)).cloned();
    let ours = state.pin_author(&channel_id, &message_id).is_some_and(|p| p == local_peer_str);
    let (Some(pin), true) = (pin, ours && state.pin_post_author(&channel_id, &message_id).is_none()) else { return stop };
    let payload = CrdtPayload::PinnedPostAuthor { channel_id, message_id, pin, author };
    if let Some(op) = author_op(state, crdt_store, &server_id, payload) {
        let _ = event_tx.send(NetworkEvent::ServerUpdated { server_id: server_id.clone() }).await;
        broadcast_op_with_fan(ws_cmd_tx, ws_room_peers, gossip_overlays, event_tx, state, local_peer_str, local_device_id, &op);
    }
    stop
}

// ── 15. UnpinMessage ──────────────────────────────────────────────────

pub(crate) async fn handle_unpin_message(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    channel_id: String,
    message_id: String,
    crdt_store: &CrdtStore,
) -> bool {
    // Payload hoisted (unlike the pin twin) so the two functions don't form
    // one long identical token run for Sonar's copy-paste detector.
    let unpin_payload = CrdtPayload::MessageUnpinned {
        channel_id: channel_id.clone(),
        message_id: message_id.clone(),
    };
    author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Perm(Permission::MANAGE_CHANNELS),
        None,
        unpin_payload,
        &format!("Unpinning message {message_id} in channel {channel_id}"),
        NetworkEvent::MessageUnpinned { server_id: server_id.clone(), channel_id, message_id },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await
}

// ── 16. SetStoragePledge ──────────────────────────────────────────────

pub(crate) async fn handle_set_storage_pledge(
    server_states: &mut ServerStates,
    event_tx: &EventTx,
    ws_cmd_tx: &WsCmdTx,
    ws_room_peers: &WsRoomPeers,
    gossip_overlays: &mut GossipOverlays,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    pledge_bytes: u64,
    crdt_store: &CrdtStore,
) {
    let _ = author_broadcast_op(
        server_states, event_tx, ws_cmd_tx, ws_room_peers, gossip_overlays, local_peer_str,
        &server_id,
        OpGate::Always,
        None,
        CrdtPayload::StoragePledgeChanged { peer_id: local_peer_str.to_string(), pledge_bytes },
        &format!("Setting storage pledge to {pledge_bytes} bytes"),
        NetworkEvent::ServerUpdated { server_id: server_id.clone() },
        OpBroadcast::WithFan { local_device_id },
        crdt_store,
    ).await;
}

// ── 17. CheckPendingJoinTimeout: a window elapsed, so PARK ───────────

/// How long a join waits for a member who is THERE.
///
/// The coordinator election, its 4s retry, a full state snapshot and the whole op
/// log all have to cross the wire inside this, and a member one round trip from
/// answering is the normal case, so parking under it would front a live join.
pub(crate) const JOIN_LIVE_WINDOW: Duration = Duration::from_secs(15);

/// How long a join waits when the relay has already answered the question.
///
/// Two windows exist because "nobody answered" has two very different causes. A
/// room with somebody in it needs [`JOIN_LIVE_WINDOW`]; a room the relay described
/// as EMPTY needs nothing. Saying so early costs nothing, because parking is not a
/// failure: the request goes into the `~join` ring and a member still completes it.
pub(crate) const JOIN_EMPTY_ROOM_WINDOW: Duration = Duration::from_secs(3);

/// Nobody answered inside the window, which is not a failure any more.
///
/// The request is marked parked and deposited into the server room's `~join` ring.
/// We STAY IN THE ROOM, because that is how both legs of the answer reach us
/// later: buffered targeted frames replay on a room join, and the ring catch-up is
/// gated on room membership.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_check_pending_join_timeout(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    local_device_id: &str,
    server_id: String,
    only_if_empty: bool,
    opened_at: i64,
    crdt_store: &CrdtStore,
) {
    // Already gone = the join completed or was discarded; already parked = a
    // stale timer from an earlier attempt. Both are no-ops.
    let Some(pending) = pending_server_joins.get_mut(&server_id) else { return };
    // A window armed for an earlier ask to this server is not this ask's to end.
    if pending.opened_at != opened_at {
        return;
    }
    // A member is asking the user something: it is here, and the answer asks again. A join
    // the user left never parks: a ring copy would outlive the wait its leave gives it.
    if pending.parked || pending.stops_asking() {
        return;
    }
    if only_if_empty {
        // The short window speaks only for a room the relay has actually described
        // to us. An entry appears the moment `RoomMembers` answers our join (an
        // empty room included) and is dropped on disconnect, so NO entry means we
        // have not looked yet rather than that nobody is there.
        //
        // OUR OWN ids are filtered here rather than trusted to be absent: the
        // `PeerJoined` site inserts whatever id the relay named, and a room the
        // socket joins twice makes the relay announce US to ourselves, so the room
        // reads as occupied by nobody but us.
        let known_empty = ws_room_peers.get(&server_id).is_some_and(|peers| {
            peers.iter().all(|p| p == local_peer_str || p == local_device_id)
        });
        if !known_empty {
            return;
        }
        hollow_log!("[HOLLOW-CRDT] Nobody is in the room for {server_id}; parking the join after the short window");
    } else {
        hollow_log!("[HOLLOW-CRDT] No answer within the live window for {server_id} — parking the join");
    }
    pending.parked = true;
    // Unanswered: the next live copy waits (HOL-SEC-264); the ring copy is the one that stays.
    pending.start_wait(super::types::now_ms());
    // With no verified lock yet the copy goes when one arrives (`handle_join_lock_chain`).
    if deposit_parked_join(ws_cmd_tx, &server_id, local_device_id, pending) {
        pending.last_deposited_at = super::types::now_ms();
    }
    // A refused join parks too, for a real admission, but its tile keeps the reason.
    let (state, reason) = tile_state(pending);
    save_pending_join(crdt_store, &server_id, pending, state, &reason);
    if pending.refused.is_none() {
        let _ = event_tx.send(NetworkEvent::ServerJoinParked {
            server_id,
        }).await;
    }
}

// ── 17a. A join our identity left before it completed ────────────────

/// End a join another device of ours announced, for a server our identity has since
/// left: no join of ours may outlive our own leave. A state the join adopted goes with
/// it; the room stays only while a leave of this device still needs it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn end_join_we_left(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    server_states: &mut HashMap<String, ServerState>,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    crdt_store: &CrdtStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    keep_room: bool,
    server_id: &str,
) {
    let Some(pending) = pending_server_joins.remove(server_id) else { return };
    hollow_log!("[HOLLOW-CRDT] Our identity left {server_id}: ending the join our other device announced");
    if server_states.remove(server_id).is_some() {
        crdt_store.delete_server(server_id.to_string());
    }
    if !keep_room {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom { room_code: server_id.to_string() });
    }
    discard_join_key_package(mls, crypto_store, server_id, pending.key_package.as_deref());
}

// ── 17b. DiscardPendingJoin (user action) ─────────────────────────────

/// The user gave up on a pending or rejected tile.
///
/// Our signed withdrawal of the ask goes into the ring and live, so no member admits
/// it after; what makes the discard stick here is local: no row, so no boot rejoin of
/// that room, so a late admission's buffered snapshot is never collected. A state the
/// join folded that our fold does not count us in goes too, with its stored rows
/// ([`discard_drops_state`]), or it would outlive the join as a server we never had.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_discard_pending_join(
    pending_server_joins: &mut HashMap<String, PendingJoin>,
    server_states: &mut HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    our_device: &str,
    mls: &mut Option<MlsManager>,
    crypto_store: &CryptoStore,
    server_id: String,
    crdt_store: &CrdtStore,
    local_master: &str,
) {
    hollow_log!("[HOLLOW-CRDT] Discarding pending join for {server_id}");
    super::relay_denial::forget(&server_id);
    let mut pending = pending_server_joins.remove(&server_id);
    // Before the room goes: the ring copy cannot be recalled, but every member that
    // reads it after the withdrawal refuses it.
    if let Some(p) = pending.as_mut() {
        super::join_lane::withdraw(ws_cmd_tx, &server_id, our_device, p);
    }
    let spent = pending.and_then(|p| p.key_package);
    crdt_store.delete_pending_join(server_id.clone());
    if server_states.get(&server_id).is_some_and(|s| discard_drops_state(&server_id, s, local_master, ListingMarks::default()))
        && let Some(state) = server_states.remove(&server_id)
    {
        hollow_log!("[HOLLOW-CRDT] The given-up join of {server_id} never made us a member: dropping its state");
        if let Some(mls_mgr) = mls.as_mut() {
            mls_mgr.remove_group(&server_id);
            for cid in state.subgroup_channel_ids() {
                mls_mgr.remove_group(&crate::crypto::subgroup_id(&server_id, &cid));
            }
            persist_mls_state(mls_mgr, crypto_store);
        }
        crdt_store.delete_server(server_id.clone());
    }
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::LeaveRoom {
        room_code: server_id.clone(),
    });
    let _ = event_tx.send(NetworkEvent::PendingJoinUpdated {
        server_id: server_id.clone(),
        state: "discarded".to_string(),
        reason: String::new(),
    }).await;
    discard_join_key_package(mls, crypto_store, &server_id, spent.as_deref());
}

/// Handle `MessageEnvelope::CrdtOp` (MLS path) — permission-checked CRDT op application.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_crdt_op(
    server_states: &mut ServerStates,
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &EventTx,
    sid: String,
    op_json: String,
    crdt_store: &CrdtStore,
    carrier: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    us: &str,
) {
    let Some(state) = server_states.get_mut(&sid) else { return };
    let Some(op) = super::crdt_resync::read_live_op(crdt_resync, Some(state), &sid, &op_json) else { return };
    // The ONE ingest (ServerState::ingest_remote): the author's
    // signature, the clock bound, then the shared permission matrix. It
    // validates op.author (the creator), never the transport sender.
    let ingested = state.ingest_remote(std::slice::from_ref(&op));
    // A live op the base decides but its parent did not is kept as a dormant row only.
    crdt_store.persist(ingested.delta(&sid));
    crdt_resync.want_rosters(state, &ingested.wanted, carrier, ws_room_peers.get(&sid), us, std::time::Instant::now());
    if ingested.admitted.is_empty() && !ingested.rebuilt {
        return;
    }
    let op_is_new = ingested.admitted.iter().any(|o| o.author == op.author && o.hlc == op.hlc);
    crdt_store.save_state_snapshot(sid.clone(), state);
    if ingested.rebuilt {
        let _ = event_tx.send(NetworkEvent::ServerUpdated { server_id: sid.clone() }).await;
    }
    if op_is_new {
        emit_crdt_apply_event(event_tx, &sid, &op).await;
    }
}

/// Emit the UI event matching a freshly-applied remote CRDT op (MLS ingest
/// path — the plaintext twin in swarm.rs has extra self-eviction/MLS teardown
/// duties, so it keeps its own richer match).
async fn emit_crdt_apply_event(
    event_tx: &EventTx,
    sid: &str,
    op: &crate::crdt::operations::CrdtOp,
) {
    let sid = sid.to_string();
    {
        match &op.payload {
            CrdtPayload::ChannelAdded { channel_id, name, channel_type, .. } => {
                let _ = event_tx.send(NetworkEvent::ChannelAdded {
                    server_id: sid.clone(), channel_id: channel_id.clone(), name: name.clone(), channel_type: channel_type.clone(),
                }).await;
            }
            CrdtPayload::ChannelRemoved { channel_id } => {
                let _ = event_tx.send(NetworkEvent::ChannelRemoved {
                    server_id: sid.clone(), channel_id: channel_id.clone(),
                }).await;
            }
            CrdtPayload::MemberAdded { peer_id, .. } => {
                let _ = event_tx.send(NetworkEvent::MemberJoined {
                    server_id: sid.clone(), peer_id: peer_id.clone(),
                }).await;
            }
            CrdtPayload::MemberRemoved { peer_id, .. } => {
                let _ = event_tx.send(NetworkEvent::MemberLeft {
                    server_id: sid.clone(), peer_id: peer_id.clone(),
                }).await;
            }
            CrdtPayload::ServerDeleted { .. } => {
                // Owner tombstoned the server. The shell is retained to serve our
                // offline peers; the UI drops the server. MLS group teardown is the
                // plaintext path's job, since this handler has no mls handle.
                let _ = event_tx.send(NetworkEvent::ServerDeleted {
                    server_id: sid.clone(),
                }).await;
            }
            CrdtPayload::RoleChanged { peer_id, role, .. } => {
                let _ = event_tx.send(NetworkEvent::RoleChanged {
                    server_id: sid.clone(), peer_id: peer_id.clone(), new_role: role.as_str().to_string(),
                }).await;
            }
            // Refused by `op_allowed` since public channels went; never applied.
            CrdtPayload::ChannelPublicChanged { .. } => {
                let _ = event_tx.send(NetworkEvent::ServerUpdated {
                    server_id: sid.clone(),
                }).await;
            }
            CrdtPayload::ServerSettingChanged { .. }
            | CrdtPayload::JoinKeySet { .. }
            | CrdtPayload::JoinLock { .. }
            | CrdtPayload::ServerCheckpoint { .. }
            | CrdtPayload::ServerRenamed { .. }
            | CrdtPayload::RolePermissionsChanged { .. }
            | CrdtPayload::MemberBanned { .. }
            | CrdtPayload::MemberUnbanned { .. }
            | CrdtPayload::MemberMuted { .. }
            | CrdtPayload::MemberUnmuted { .. }
            | CrdtPayload::ChannelVisibilityChanged { .. }
            | CrdtPayload::ChannelPostingChanged { .. }
            | CrdtPayload::ChannelSlowModeChanged { .. }
            | CrdtPayload::ChannelMediaOnlyChanged { .. }
            | CrdtPayload::ChannelNsfwChanged { .. }
            | CrdtPayload::VoiceAfkChanged { .. }
            | CrdtPayload::ChannelVoiceChatChanged { .. }
            | CrdtPayload::ChannelVisibilityLabelsChanged { .. }
            | CrdtPayload::ChannelPostingLabelsChanged { .. }
            | CrdtPayload::ChannelGrantSet { .. }
            | CrdtPayload::ChannelGrantRevoked { .. }
            | CrdtPayload::LabelCreated { .. }
            | CrdtPayload::LabelDeleted { .. }
            | CrdtPayload::LabelUpdated { .. }
            | CrdtPayload::LabelAssigned { .. }
            | CrdtPayload::LabelUnassigned { .. }
            | CrdtPayload::EmojiAdded { .. }
            | CrdtPayload::EmojiRemoved { .. }
            | CrdtPayload::StickerAdded { .. }
            | CrdtPayload::StickerRemoved { .. }
            | CrdtPayload::DeviceRetired { .. }
            | CrdtPayload::SettleSign { .. }
            | CrdtPayload::FloorMark { .. }
            | CrdtPayload::JoinWithdrawn { .. }
            | CrdtPayload::PinnedPostAuthor { .. } => {
                let _ = event_tx.send(NetworkEvent::ServerUpdated {
                    server_id: sid.clone(),
                }).await;
            }
            _ => {
                let _ = event_tx.send(NetworkEvent::SyncCompleted {
                    server_id: sid.clone(), ops_applied: 1,
                }).await;
            }
        }
    }
}

/// [`ingest_synced_channel_item_judged`] without the verdict, for tests.
#[cfg(test)]
pub(crate) fn ingest_synced_channel_item(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    msg: &SyncMessageItem,
    local_peer: &str,
    pk_cache: &mut PkCache,
) -> (u32, Vec<NetworkEvent>) {
    let (inserted, events, _) = ingest_synced_channel_item_judged(store, sid, cid, msg, local_peer, pk_cache);
    (inserted, events)
}

/// One `ChannelSyncBatch` item: verify, guard the row it names, then insert or update
/// it with everything riding it. Returns (1 when a NEW row was inserted, else 0; the
/// events to emit; whether the item passed every gate, a row we already held included:
/// only such a row may say where a page vouches from). Synchronous because holding a
/// `&MessageStore` across an await would un-Send the caller's future.
pub(crate) fn ingest_synced_channel_item_judged(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    msg: &SyncMessageItem,
    local_peer: &str,
    pk_cache: &mut PkCache,
) -> (u32, Vec<NetworkEvent>, bool) {
    // HOL-SEC-241: an item without a well-formed id names no row, so neither it nor
    // anything riding it lands, and it vouches for nothing.
    if !crate::storage::messages::is_row_message_id(msg.mid.as_deref()) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced channel item in {sid}/{cid} from {}: no well-formed message id", msg.s);
        return (0, Vec::new(), false);
    }
    let sig_check = verify_sync_item_sig(msg, sid, cid, pk_cache);
    // SECURITY: only a VERIFYING signature gets stored, and the whole item is
    // dropped (text, edit, file metadata, reactions and the hidden flag all ride
    // it). Unsigned is refused too as of 0.8.5: the item names its own sender,
    // so omitting the signature was an impersonation primitive.
    if !sig_check.is_acceptable() {
        hollow_log!(
            "[HOLLOW-SECURITY] REJECTED synced channel message in {sid}/{cid} claiming sender {} — {} (mid={:?}, ts={})",
            msg.s, sig_check.reject_reason(), msg.mid, msg.ts
        );
        return (0, Vec::new(), false);
    }
    let scope = super::message_ops::RowScope::Channel { sid, cid, signer: &msg.s };
    if !super::message_ops::change_may_touch_row(store, &scope, msg.mid.as_deref()) {
        return (0, Vec::new(), false);
    }
    // History this device cleared: neither the row nor anything riding it (file
    // header, reactions, hidden flag, card) is stored or shown again.
    if store.channel_floor_refuses(sid, cid, msg.ts, msg.mid.as_deref()) {
        return (0, Vec::new(), false);
    }
    // A post's date and slots never change: an item naming a post we hold with others
    // speaks for no version of it, and the gate judged it (and all riding it) at a
    // date the row does not hold (section 13).
    if let Some(row) = msg.mid.as_deref().and_then(|mid| store.get_channel_message_sig_row(mid))
        && !item_matches_row(msg, &row)
    {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced item for {:?} in {sid}/{cid}: its date or slots differ from the post we hold", msg.mid);
        return (0, Vec::new(), false);
    }
    let sig_verified = sig_check == BackfillSig::Valid;
    // Multi-device: a message authored by ANY of our own devices is ours.
    let is_mine = super::resolver::same_identity(&msg.s, local_peer);
    let held = msg.mid.as_deref().is_some_and(|mid| store.channel_message_exists(mid));
    let (inserted, mut events) = upsert_synced_channel_message(store, sid, cid, msg, is_mine, sig_verified);
    events.extend(apply_sync_item_extras(store, sid, cid, msg, is_mine, held, pk_cache));
    (inserted, events, true)
}

/// Verify one synced item's signature (cached pubkey parse) under the backfill
/// rule: `Valid` or the item is dropped. An edited row is verified against its EDIT
/// signature rather than skipped.
pub(crate) fn verify_sync_item_sig(
    msg: &SyncMessageItem,
    sid: &str,
    cid: &str,
    pk_cache: &mut PkCache,
) -> BackfillSig {
    // Recomputed from the shipped card when there is one — that is what makes
    // the preview signature-covered. See `crypto_handler::backfill_lp_digest`.
    let lp_digest = super::crypto_handler::backfill_lp_digest(
        msg.lp.as_deref(), msg.lp_digest.as_deref(),
    );
    let extras = super::crypto_handler::SignedExtras {
        mid: msg.mid.as_deref(),
        reply_to: msg.reply_to.as_deref(),
        file_id: msg.file_id.as_deref(),
        order_us: msg.order_us,
        lp_digest: lp_digest.as_deref(),
        album: msg.album.as_deref(), blob_pin: msg.blob_pin.as_deref().map(String::as_str), ext: msg.msg_ext.as_deref(),
    };
    super::crypto_handler::check_backfill_signature(
        &msg.s, "ch", &format!("{sid}:{cid}"),
        msg.ts, msg.edited_at, &extras, &msg.t,
        msg.sig.as_deref(), msg.pk.as_deref(), pk_cache,
    )
}

/// Insert / edit / repair one synced channel message row, and land the link
/// preview riding it. Returns (1 when a NEW row was inserted — feeds the sync
/// counter, else 0; the events to emit).
fn upsert_synced_channel_message(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    msg: &SyncMessageItem,
    is_mine: bool,
    sig_verified: bool,
) -> (u32, Vec<NetworkEvent>) {
    let already_exists = msg.mid.as_ref()
        .map(|mid| store.channel_message_exists(mid))
        .unwrap_or(false);

    let mut inserted = 0u32;
    let mut events = Vec::new();

    if !already_exists {
        if let Ok(1) = store.insert_channel_message(
            sid, cid, &msg.s, &msg.t, is_mine, msg.ts,
            msg.sig.as_deref(), msg.pk.as_deref(), msg.mid.as_deref(),
            msg.reply_to.as_deref(), msg.file_id.as_deref(), msg.order_us,
            msg.album.as_deref(), crate::storage::messages::RowV4::new(msg.blob_pin.as_deref().map(String::as_str), msg.msg_ext.as_deref()),
        ) {
            if let (Some(dev), Some(mid)) = (super::post_proof::item_proof(sid, cid, msg), &msg.mid) {
                let _ = store.set_channel_post_proof(mid, dev);
            }
            // If the synced message was already edited, stamp edited_at directly.
            // edit_channel_message would skip it (old_text == new_text).
            if let (Some(edit_ts), Some(mid)) = (msg.edited_at, &msg.mid) {
                let _ = store.set_channel_message_edited_at(mid, edit_ts);
            }
            inserted = 1;
        }
    } else if let (Some(edit_ts), Some(mid)) = (msg.edited_at, &msg.mid)
        && same_words_same_card(store, mid, msg)
    {
        if store.edit_channel_message(
            mid, &msg.t, edit_ts,
            msg.sig.as_deref(),
            msg.pk.as_deref(),
            super::post_proof::item_proof(sid, cid, msg),
            crate::storage::messages::StampLimit::stored_now(),
        ).unwrap_or(false) {
            events.push(NetworkEvent::ChannelMessageEdited {
                server_id: sid.to_string(),
                channel_id: cid.to_string(),
                message_id: mid.clone(),
                new_text: msg.t.clone(),
                edited_at: edit_ts,
                signature: msg.sig.clone(),
                public_key: msg.pk.clone(),
            });
        }
    } else if sig_verified {
        repair_wedged_sender(store, msg, is_mine);
    }
    if already_exists {
        adopt_post_proof(store, sid, cid, msg);
    }

    // The card the item's signature covers. Deliberately runs on EVERY branch: a
    // fresh insert, a row that reached us card-less by another path, and an edited
    // row alike should end up holding it. `sig_verified` because a card is content.
    if sig_verified
        && let (Some(lp), Some(mid)) = (msg.lp.as_deref(), &msg.mid)
        && apply_synced_channel_card(store, sid, cid, mid, msg, lp)
    {
        events.push(NetworkEvent::ChannelLinkPreviewUpdated {
            server_id: sid.to_string(),
            channel_id: cid.to_string(),
            message_id: mid.clone(),
            preview: Some(lp.clone()),
        });
    }

    (inserted, events)
}

/// An edit that keeps the held words dates the row only when its signature covers the
/// card the row holds: else the row would keep a signature over a card it lacks.
fn same_words_same_card(store: &crate::storage::MessageStore, mid: &str, msg: &SyncMessageItem) -> bool {
    let Some(row) = store.get_channel_message_sig_row(mid) else { return false };
    if row.text != msg.t {
        return true;
    }
    let held = row.link_preview.as_ref().map(super::crypto_handler::link_preview_digest);
    held == super::crypto_handler::backfill_lp_digest(msg.lp.as_deref(), msg.lp_digest.as_deref())
}

/// A held row with no proof takes the item's when it proves the version the row holds
/// (its date and slots match: `item_matches_row`).
fn adopt_post_proof(store: &crate::storage::MessageStore, sid: &str, cid: &str, msg: &SyncMessageItem) {
    let (Some(mid), Some(dev)) = (msg.mid.as_deref(), super::post_proof::item_proof(sid, cid, msg)) else { return };
    if store.get_channel_message_sig_row(mid).is_some_and(|r| r.text == msg.t && r.edited_at == msg.edited_at) {
        let _ = store.set_channel_post_proof(mid, dev);
    }
}

/// Whether a synced item names the post `row` holds: the same date, slots and v4 fields.
/// The post date stays: a channel post's device proof binds it.
fn item_matches_row(msg: &SyncMessageItem, row: &crate::storage::messages::MessageSigRow) -> bool {
    use super::message_ops::signed_slot as slot;
    row.timestamp == msg.ts
        && slot(row.reply_to_mid.as_deref()) == slot(msg.reply_to.as_deref())
        && slot(row.file_id.as_deref()) == slot(msg.file_id.as_deref())
        && row.order_us == msg.order_us
        && slot(row.album_id.as_deref()) == slot(msg.album.as_deref())
        && crate::storage::messages::RowV4::new(msg.blob_pin.as_deref().map(String::as_str), msg.msg_ext.as_deref()).held_by(row)
}

/// Land the card a verified item carries on channel row `mid`: within its bounds,
/// for the text the row holds and the date it verifies under (the date the item's
/// signature covers), and only when newer than the row's card or edit (the date its
/// proof signs). A card without a proof never replaces one a proof holds.
fn apply_synced_channel_card(store: &crate::storage::MessageStore, sid: &str, cid: &str, mid: &str, msg: &SyncMessageItem, lp: &crate::node::LinkPreviewRef) -> bool {
    if !super::link_preview::card_within_bounds(lp) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced card for {mid} in {sid}/{cid}: over its bounds");
        return false;
    }
    let Some(row) = store.get_channel_message_sig_row(mid) else { return false };
    if row.text != msg.t
        || super::message_ops::row_signed_at(&row) != msg.edited_at.unwrap_or(msg.ts)
        || row.link_preview.as_ref() == Some(lp)
    {
        return false;
    }
    let proof = super::post_proof::item_card_proof(sid, cid, msg);
    if proof.is_none() && store.change_proofs(&[mid], &[]).cards.contains_key(mid) {
        return false;
    }
    let Some(lp_json) = serde_json::to_string(lp).ok() else { return false };
    let applied = store.update_channel_link_preview_and_sig(mid, Some(&lp_json), msg.sig.as_deref(), msg.pk.as_deref(), proof.map(|p| p.at), crate::storage::messages::StampLimit::stored_now());
    if !matches!(applied, Ok(true)) {
        return false;
    }
    let _ = store.set_channel_card_proof(mid, proof);
    true
}

/// Multi-device self-heal: the row already exists but may have been stored under a
/// sender DEVICE id with signature material that no longer verifies here. THIS
/// synced copy's signature verified, proving sender and text, so a row attributed
/// to a different sender is repaired to the verified one. INSERT OR IGNORE blocked
/// re-inserting the good copy, so this UPDATE is the only path to converge, and it
/// is safe because the verify also binds the PeerId to the pubkey.
///
/// Not announced with a fake edit event, which would mark the row "(edited)"; the
/// corrected sender renders on the next channel open.
fn repair_wedged_sender(
    store: &crate::storage::MessageStore,
    msg: &SyncMessageItem,
    is_mine: bool,
) {
    let Some(mid) = &msg.mid else { return };
    // The signature speaks only for the version it was made over.
    let holds_this_version = store.get_channel_message_sig_row(mid).is_some_and(|row| {
        row.text == msg.t && super::message_ops::row_signed_at(&row) == msg.edited_at.unwrap_or(msg.ts)
    });
    if !holds_this_version {
        return;
    }
    let stored_sender = store.get_channel_message_sender(mid);
    if stored_sender.as_deref() != Some(msg.s.as_str()) {
        if let Ok(true) = store.repair_channel_message_sender(
            mid, &msg.s, is_mine,
            msg.sig.as_deref(), msg.pk.as_deref(),
        ) {
            hollow_log!(
                "[HOLLOW-SYNC] Repaired channel msg {mid} sender {stored_sender:?} → {} (verified)", msg.s
            );
        }
    }
}

/// Hidden-flag, file metadata, and reactions riding one synced channel item.
/// Returns the events to emit (kept synchronous — see the caller's !Sync note).
fn apply_sync_item_extras(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    msg: &SyncMessageItem,
    is_mine: bool,
    held: bool,
    pk_cache: &mut PkCache,
) -> Vec<NetworkEvent> {
    let mut events = Vec::new();
    // Hidden flag: honored ONLY with the author's own deletion proof
    // (REJECT-ABSENT, 0.8.4) — see `message_ops::apply_verified_channel_deletion`.
    if let (Some(hidden_ts), Some(mid)) = (msg.hidden_at, &msg.mid) {
        let newly_hidden = super::message_ops::apply_verified_channel_deletion(
            store, sid, cid, mid, hidden_ts,
            msg.hidden_sig.as_deref(), msg.hidden_pk.as_deref(), pk_cache,
        );
        if let Some(dev) = super::post_proof::item_deletion_proof(sid, cid, msg)
            && store.load_deletion_proof(mid).is_some_and(|(at, _, _)| at == hidden_ts)
        {
            let _ = store.set_deletion_dev(mid, dev);
        }
        if newly_hidden {
            events.push(NetworkEvent::ChannelMessageDeleted {
                server_id: sid.to_string(),
                channel_id: cid.to_string(),
                message_id: mid.clone(),
                deleted_at: hidden_ts,
            });
        }
    }
    let file_proof = super::post_proof::item_file_proof(sid, cid, msg);
    if let Some(fm) = super::file_handler::synced_file_meta(
        store, msg.file_meta.as_ref(), msg.file_id.as_deref(), msg.mid.as_deref(), &msg.s, &format!("{sid}:{cid}"),
    ).filter(|fm| !super::file_handler::meta_swap_refused(store, &fm.fid, file_proof.is_some())) {
        let ctx_id = format!("{sid}:{cid}");
        let thumb = super::file_handler::accept_header_thumb(fm.thumb.clone(), fm.img, &fm.mime);
        let _ = store.insert_file_metadata(
            &fm.fid, &fm.name, &fm.ext, &fm.mime,
            fm.size, 0, fm.img, fm.w, fm.h,
            msg.mid.as_deref(), "channel", &ctx_id,
            &msg.s, is_mine, fm.ts,
            fm.vthumb.as_ref(), thumb.as_deref(), fm.sha256.as_deref(),
        );
        super::file_handler::keep_meta_proof(store, &fm.fid, &super::post_proof::sync_meta_digest(fm), file_proof);
        events.push(NetworkEvent::FileHeaderReceived {
            file_id: fm.fid.clone(), file_name: fm.name.clone(),
            size_bytes: fm.size, is_image: fm.img,
            width: fm.w, height: fm.h,
            message_id: msg.mid.clone().unwrap_or_default(),
            sender_id: msg.s.clone(),
            server_id: sid.to_string(), channel_id: cid.to_string(),
            video_thumb: fm.vthumb.clone(),
            thumb_b64: thumb,
        });
    }
    if let Some(mid) = &msg.mid {
        let landed = apply_synced_reactions(store, sid, cid, mid, msg);
        // A row new here shows with its reactions when the page's completion reloads it.
        if held {
            events.extend(landed);
        }
    }
    events
}

/// The removals, then the adds, riding one synced channel item, each signed by its
/// reactor's MASTER and stored under it (never the device spelling the item names),
/// with the events the live arms emit for what landed (a displaced reaction included).
/// Removals beyond `UNREACTS_MAX` are left unread, as no copy serves them.
fn apply_synced_reactions(store: &crate::storage::MessageStore, sid: &str, cid: &str, mid: &str, msg: &SyncMessageItem) -> Vec<NetworkEvent> {
    use crate::storage::messages::{AddOutcome, StampLimit};
    let mut events = Vec::new();
    let removed = |events: &mut Vec<NetworkEvent>, emoji: String, reactor: &str, at: i64| {
        events.push(NetworkEvent::ChannelReactionRemoved {
            server_id: sid.to_string(), channel_id: cid.to_string(), message_id: mid.to_string(),
            emoji, reactor: reactor.to_string(), removed_at: at,
        });
    };
    // Before the adds, so a re-add after a removal lands in order.
    for r in msg.unreacts.iter().take(crate::storage::messages::UNREACTS_MAX) {
        if !super::message_ops::sync_unreaction_accepted(mid, r) {
            continue;
        }
        let reactor = super::resolver::resolve(&r.p);
        let dev = super::post_proof::item_unreact_proof(sid, cid, mid, r);
        if store.remove_reaction(mid, &r.e, &reactor, r.ts, r.sig.as_deref(), r.pk.as_deref(), dev, StampLimit::stored_now()) == Ok(true) {
            removed(&mut events, r.e.clone(), &reactor, r.ts);
        }
    }
    for r in &msg.reactions {
        // Each reaction names its own reactor, so it needs its own signature
        // check: the item-level backfill verdict covers only the message.
        if !super::message_ops::sync_reaction_accepted(mid, r) {
            continue;
        }
        let reactor = super::resolver::resolve(&r.p);
        let outcome = store.add_reaction(mid, &r.e, &reactor, r.ts, r.sig.as_deref(), r.pk.as_deref(), StampLimit::stored_now());
        let Ok(outcome) = outcome else { continue };
        if !outcome.landed() {
            continue;
        }
        if let Some(dev) = super::post_proof::item_reaction_proof(sid, cid, mid, r) {
            let _ = store.set_reaction_dev(mid, &r.e, &reactor, r.ts, dev);
        }
        if let AddOutcome::Added { displaced: Some(gone) } = outcome {
            removed(&mut events, gone, &reactor, r.ts);
        }
        events.push(NetworkEvent::ChannelReactionAdded {
            server_id: sid.to_string(), channel_id: cid.to_string(), message_id: mid.to_string(),
            emoji: r.e.clone(), reactor, added_at: r.ts,
        });
    }
    events
}

#[cfg(test)]
mod tests {
    /// R-CR-19: a leave drops a held server with no op only where our fold no longer
    /// counts us; a member is never dropped silently. A join of ours that may still land
    /// makes the leave wait for it instead (`a_leave_waits_only_for_a_join_that_may_land`).
    #[test]
    fn a_leave_drops_without_an_op_only_where_our_fold_does_not_count_us() {
        use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, MEMBER, MEMBER_PHONE, MEMBER_RECOVERY, OWNER};
        use crate::crdt::testkeys::keys;
        let held = member_of(&world(), MEMBER, MEMBER_PHONE, false);
        let mut dropped = held.clone();
        hears_of_recovery(&mut dropped);
        let (member, owner, stranger) = (keys(MEMBER).1, keys(OWNER).1, keys(MEMBER_RECOVERY).1);
        assert!(held.is_member(&member) && !dropped.is_member(&member) && dropped.keeps_peer(&member), "precondition: the recovery's fold drops the member, its hold keeps it");
        assert!(leaves_without_op(&dropped, &member), "the dropped member's leave cannot be an op");
        assert!(!leaves_without_op(&held, &member), "a member writes its signed leave");
        assert!(!leaves_without_op(&dropped, &owner), "the owner is always a member");
        assert!(leaves_without_op(&held, &stranger), "a joiner whose admission has not folded cannot author a leave");
        // HOL-SEC-286: with the hold open the leave waits for the outcome (kept); a member
        // counted on its own, or with no hold open, is judged as before.
        use super::super::settled_out::keeps_leave;
        assert!(keeps_leave(Some(&dropped), &member), "a hold open, our fold not counting us: the leave is kept");
        assert!(!keeps_leave(Some(&held), &member), "no hold open: a member's signed leave");
        assert!(!keeps_leave(Some(&dropped), &owner), "the owner is counted on its own");
        let mut closed = dropped.clone();
        closed.recovery = None;
        assert!(!keeps_leave(Some(&closed), &member) && leaves_without_op(&closed, &member), "the hold ended with us out: dropped with no op");
    }

    /// R-CR-19: a leave waits only for a join a member may count us by; a parked ask
    /// nobody answered, one never sent and a sibling's announce end at once.
    #[test]
    fn a_leave_waits_only_for_a_join_that_may_land() {
        use super::{leave_waits_for_join, HeldAnswer, PendingJoin};
        let sent = PendingJoin { first_sent_at: Some(std::time::Instant::now()), ..Default::default() };
        let held = HeldAnswer {
            arrived_at: std::time::Instant::now(), from: String::new(), eph: String::new(), ct: String::new(),
            n: 0, door: String::new(), frame_ts: 0, frame_nonce: [0; crate::node::frame_auth::NONCE_LEN],
        };
        assert!(leave_waits_for_join(&sent, false), "an ask out live may be admitted");
        assert!(!leave_waits_for_join(&PendingJoin::default(), false), "an ask never sent admits nobody");
        assert!(leave_waits_for_join(&PendingJoin::default(), true), "a state the join adopted may list us");
        let parked = PendingJoin { parked: true, ..sent.clone() };
        assert!(!leave_waits_for_join(&parked, false), "a parked ask nobody answered ends at once");
        assert!(leave_waits_for_join(&PendingJoin { held: vec![held], ..parked }, false), "an answer waiting for its lock read lands");
        assert!(leave_waits_for_join(&PendingJoin { reentry: true, ..Default::default() }, false), "a re-entry lands only on a state that lists us");
        assert!(!leave_waits_for_join(&PendingJoin { from_sibling: true, ..sent }, true), "a sibling's announce signs no ask of ours");
    }

    fn answer_from(from: &str) -> HeldAnswer {
        HeldAnswer {
            arrived_at: std::time::Instant::now(), from: from.to_string(), eph: String::new(), ct: String::new(),
            n: 0, door: String::new(), frame_ts: 0, frame_nonce: [0; crate::node::frame_auth::NONCE_LEN],
        }
    }

    /// A full hold of answers to our join: one flooding sender only ever pushes out its
    /// own, never the answer of another; a newcomer that would be one of many single
    /// senders is the one refused.
    #[test]
    fn a_flooding_sender_never_pushes_another_senders_answer_out_of_the_hold() {
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut pending = PendingJoin::default();
        for _ in 0..MAX_HELD_ANSWERS {
            assert!(hold_join_answer(&tx, "s", &mut pending, answer_from("flood")), "precondition: the hold fills");
        }
        assert!(hold_join_answer(&tx, "s", &mut pending, answer_from("member")), "a member's answer is refused by a full hold of one sender's");
        for _ in 0..3 * MAX_HELD_ANSWERS {
            assert!(hold_join_answer(&tx, "s", &mut pending, answer_from("flood")), "the flooder rotates its own share");
        }
        assert_eq!(pending.held.len(), MAX_HELD_ANSWERS, "the hold grew past its bound");
        assert!(pending.held.iter().any(|h| h.from == "member"), "the flooder pushed the member's answer out");

        let mut singles = PendingJoin::default();
        for i in 0..MAX_HELD_ANSWERS {
            assert!(hold_join_answer(&tx, "s", &mut singles, answer_from(&format!("one{i}"))), "precondition: the hold fills");
        }
        assert!(!hold_join_answer(&tx, "s", &mut singles, answer_from("late")), "a newcomer pushed out an equal share");
        assert!(singles.held.iter().any(|h| h.from == "one0"), "the oldest single answer went");
    }

    /// The stores and channels a leave needs, in `dir`.
    fn leave_kit(dir: &std::path::Path) -> (CrdtStore, CryptoStore, super::super::leave_book::LeaveBook) {
        let db = |n: &str| dir.join(n).to_string_lossy().to_string();
        let crdt = CrdtStore::open(db("crdt.db"), "kit".into()).expect("crdt store");
        let crypto = CryptoStore::open(db("crypto.db"), "kit".into()).expect("crypto store");
        let book = super::super::leave_book::LeaveBook::load(&db("book.db"), "kit");
        (crdt, crypto, book)
    }

    /// R-CR-19: a leave that waits on a join keeps it as a `leaving` row (so a restart
    /// still takes the answer) and takes its KeyPackage out of the MLS store at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_leave_that_waits_keeps_a_leaving_row_and_no_key_package() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let (crdt, crypto, mut book) = leave_kit(dir.path());
        let (event_tx, _events) = mpsc::channel(16);
        let (ws_tx, _ws) = tokio::sync::mpsc::unbounded_channel();
        let (kp, me, _) = crate::crdt::testkeys::keys(7);
        let mut mls = Some(MlsManager::new(&kp, &kp).expect("mls"));
        let package = super::super::crypto_handler::mint_group_key_package(mls.as_ref().unwrap(), &crypto, &"ab".repeat(20), true).expect("a KeyPackage");
        assert!(mls.as_ref().unwrap().holds_key_package(&package), "precondition: the store holds the KeyPackage");
        let sid = "ab".repeat(20);
        let mut joins = HashMap::from([(sid.clone(), PendingJoin {
            requested_at: 5,
            first_sent_at: Some(std::time::Instant::now()),
            key_package: Some(base64::engine::general_purpose::STANDARD.encode(&package)),
            join_key: Some("k".into()),
            reply_secret: super::super::join_lane::ReplySecret::new(),
            ..Default::default()
        })]);
        let mut shared = super::super::shared_servers::Joins::default();
        handle_leave_server(
            &mut HashMap::new(), &mut mls, &event_tx, &ws_tx, &HashMap::new(), &kp, &me, "dev", sid.clone(),
            &crypto, &crdt, &mut book, None, &mut joins, &mut shared,
        ).await;
        crdt.committed().await;
        assert!(joins.get(&sid).is_some_and(|p| p.leaving.is_some()), "precondition: the leave waits on the join");
        assert!(!mls.as_ref().unwrap().holds_key_package(&package), "a leave that waits kept the join's KeyPackage");
        let row = crdt.load_pending_join(sid.clone()).await;
        assert!(row.as_ref().is_some_and(|r| r.is_leaving() && !r.shows_tile() && r.left_at > 0 && r.reply_secret.is_some()), "the waiting join kept no leaving row: {:?}", row.map(|r| r.state));
    }

    /// R-CR-19: past the wait, a join whose adopted state counts us leaves as a member
    /// now; any other drops what it adopted and stays, quiet, for its answer.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn an_outwaited_join_leaves_as_a_member_only_where_its_state_counts_us() {
        use crate::crdt::hold::tests::{member_of, world, MEMBER, MEMBER_PHONE};
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let (crdt, crypto, mut book) = leave_kit(dir.path());
        let (event_tx, _events) = mpsc::channel(16);
        let (ws_tx, _ws) = tokio::sync::mpsc::unbounded_channel();
        let me = crate::crdt::testkeys::keys(MEMBER).1;
        let counts = member_of(&world(), MEMBER, MEMBER_PHONE, false);
        let lists_not = ServerState::new("out".into(), "Out".into(), crate::crdt::testkeys::keys(9).1);
        assert!(counts.is_member(&me) && !lists_not.is_member(&me), "precondition: one state counts us, one does not");
        let past = || {
            let mut wait = LeaveWait::new(super::super::types::now_ms());
            wait.since = std::time::Instant::now().checked_sub(LEAVE_WAITS_FOR_JOIN + Duration::from_secs(1)).expect("an instant");
            Some(wait)
        };
        let mut states = HashMap::from([("in".to_string(), counts), ("out".to_string(), lists_not)]);
        let mut joins = HashMap::from([
            ("in".to_string(), PendingJoin { leaving: past(), ..Default::default() }),
            ("out".to_string(), PendingJoin { leaving: past(), ..Default::default() }),
        ]);
        let mut shared = super::super::shared_servers::Joins::default();
        let mut mls = None;
        end_joins_our_leave_outwaited(&mut joins, &mut states, &mut shared, &mut mls, &event_tx, &ws_tx, &crypto, &crdt, &mut book, &me, "dev").await;
        assert!(!joins.contains_key("in") && states.contains_key("in"), "an outwaited join whose state counts us did not turn into a member's leave");
        assert_eq!(book.take_landed(|_| true), vec!["in".to_string()], "no leave owed for the state that counts us");
        assert!(joins.get("out").and_then(|p| p.leaving.as_ref()).is_some_and(|w| w.outwaited), "an outwaited join that nobody counts us in ended or stayed loud");
        assert!(!states.contains_key("out"), "an outwaited join kept the state it adopted");
    }

    /// HOL-SEC-271: a withdrawal heard is only noted, never written, and only when it is
    /// the joiner's own, from a sender nobody revoked, for a joiner not in.
    #[tokio::test(flavor = "current_thread")]
    async fn t7w_a_heard_withdrawal_is_only_noted_and_only_when_it_is_the_joiners_own() {
        super::super::join_stash::with_join_stash(async {
            let (state, owner) = crate::crdt::testkeys::owned_state("s7w", "S", 70);
            assert!(state.is_member(&owner), "precondition: the owner is a member");
            let states: ServerStates = HashMap::from([("s7w".to_string(), state)]);
            let key = super::super::sealed_box::key_to_text(&[9; 32]);
            let (j, jid, _) = crate::crdt::testkeys::keys(71);
            let (m, _, _) = crate::crdt::testkeys::keys(72);
            let sign = |kp: &crate::identity::native_identity::NativeKeypair| Box::new(crate::crdt::operations::JoinWithdrawal::sign("s7w", 10, &key, kp).unwrap());
            let noted = || super::super::join_withdrawals::covering("s7w", &jid, 10, |_| true).is_some();
            handle_join_withdrawn(&states, &owner, "t7w-dev-m", "s7w", &jid, sign(&m));
            assert!(!noted(), "a withdrawal someone else signed was noted");
            let revoked = "t7w-dev-revoked".to_string();
            super::super::resolver::mark_revoked(std::slice::from_ref(&revoked));
            handle_join_withdrawn(&states, &owner, &revoked, "s7w", &jid, sign(&j));
            assert!(!noted(), "a withdrawal from a revoked sender was noted");
            handle_join_withdrawn(&states, &owner, "t7w-dev-j", "s7w", &jid, sign(&j));
            assert!(noted(), "the joiner's own withdrawal was not noted");
            assert!(states["s7w"].op_log.is_empty() && !states["s7w"].ask_withdrawn(&jid, 10), "hearing a withdrawal wrote something");
        })
        .await;
    }

    /// HOL-SEC-271: a noted withdrawal counts for an ask only from a device the ask's own
    /// roster counts, or with no roster the device that sealed the ask, and nobody revoked.
    #[test]
    fn t7w_a_withdrawal_counts_only_from_a_device_the_asks_roster_counts() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let db = dir.path().join("w.db").to_string_lossy().to_string();
        let pass = "ab".repeat(32);
        drop(crate::storage::MessageStore::open(&db, &pass).expect("store"));
        let kp = |b: u8| crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[b; 32]);
        let (master, inside, outside, other) = (kp(0x7a), kp(0x7b), kp(0x7c), kp(0x7d));
        let roster = crate::identity::roster::Roster::legacy_for_test(&master, &[&inside]);
        let (j, d) = (master.peer_id(), inside.peer_id());
        let o = outside.peer_id();
        assert!(withdrawal_sender_counts(&d, &j, Some(&roster), &o, &db, &pass), "the joiner's own device");
        assert!(!withdrawal_sender_counts(&o, &j, Some(&roster), &o, &db, &pass), "a device the ask's roster does not count, though it sealed the ask");
        assert!(!withdrawal_sender_counts(&d, &other.peer_id(), Some(&roster), &d, &db, &pass), "a roster of another identity");
        // No roster: the device that sealed the ask, a stranger's device the resolver never met.
        assert!(withdrawal_sender_counts(&o, &j, None, &o, &db, &pass), "an ask with no roster: the device that sealed it");
        assert!(!withdrawal_sender_counts(&other.peer_id(), &j, None, &o, &db, &pass), "an ask with no roster: another device");
        super::super::resolver::mark_revoked(std::slice::from_ref(&o));
        assert!(!withdrawal_sender_counts(&o, &j, None, &o, &db, &pass), "an ask with no roster: its revoked sealer");
        super::super::resolver::mark_revoked(std::slice::from_ref(&d));
        assert!(!withdrawal_sender_counts(&d, &j, Some(&roster), &o, &db, &pass), "a revoked device");
    }

    /// HOL-SEC-271: a leaving join that ends at its bound withdraws its ask sealed as our
    /// own device, so a member opens it; never under a sender nobody is.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn t7w_an_expired_leaving_join_withdraws_as_our_own_device() {
        use super::super::sealed_box;
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let (crdt, crypto, mut book) = leave_kit(dir.path());
        let (event_tx, _events) = mpsc::channel(16);
        let (ws_tx, mut ws) = tokio::sync::mpsc::unbounded_channel();
        let (kp, me, _) = crate::crdt::testkeys::keys(7);
        let (invite_s, door_s) = (sealed_box::new_secret().unwrap(), sealed_box::new_secret().unwrap());
        let sid = "cd".repeat(20);
        let mut wait = LeaveWait::new(super::super::types::now_ms() - LEAVING_JOIN_KEEPS.as_millis() as i64 - 1);
        wait.outwaited = true;
        let link = super::super::join_lock::LockLink {
            n: 1, door: sealed_box::key_to_text(&sealed_box::public_of(&door_s)), change: String::new(), sig: String::new(),
            owner: None, nonce: None, dev: None,
        };
        let mut pending = PendingJoin {
            requested_at: 5,
            join_key: Some(sealed_box::key_to_text(&sealed_box::public_of(&invite_s))),
            lock: Some(super::super::join_lock::VerifiedLock { links: vec![link], checked_at: std::time::Instant::now() }),
            leaving: Some(wait),
            ..Default::default()
        };
        pending.sign_withdrawal(&sid, &kp);
        let mut joins = HashMap::from([(sid.clone(), pending)]);
        let (mut states, mut shared, mut mls) = (HashMap::new(), super::super::shared_servers::Joins::default(), None);
        end_joins_our_leave_outwaited(&mut joins, &mut states, &mut shared, &mut mls, &event_tx, &ws_tx, &crypto, &crdt, &mut book, &me, "our-dev").await;
        assert!(!joins.contains_key(&sid), "precondition: the leaving join ended at its bound");
        let mut opened = Vec::new();
        while let Ok(cmd) = ws.try_recv() {
            if let super::super::ws_client::WsCommand::SendToRoomTopic { data, .. } | super::super::ws_client::WsCommand::SendToRoom { data, .. } = cmd
                && let Ok(HavenMessage::JoinSealed { eph, ct, n, .. }) = serde_json::from_slice::<HavenMessage>(&data)
            {
                opened.push(super::super::join_lane::open_for_members(&invite_s, std::slice::from_ref(&door_s), &sid, "our-dev", n, &eph, &ct));
            }
        }
        assert_eq!(opened.len(), 2, "the withdrawal goes into the ring and live");
        assert!(
            opened.iter().all(|m| matches!(m, Some(HavenMessage::ServerJoinWithdrawn { withdrawal, .. }) if withdrawal.at == 5)),
            "a withdrawal sealed under a sender other than our device: no member opens it",
        );
    }

    /// R-CR-19: a join our leave waits on asks again once in all, and only on an answer
    /// from a moved door that admits us.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_leaving_join_asks_again_once_and_only_for_an_admission() {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let db = dir.path().join("reask.db").to_string_lossy().to_string();
        let store = CrdtStore::open(db, "reask".into()).expect("crdt store");
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let master = crate::crdt::testkeys::keys(7).0;
        let lock = |n| super::super::join_lock::VerifiedLock {
            links: vec![super::super::join_lock::LockLink {
                n, door: String::new(), change: String::new(), sig: String::new(), owner: None, nonce: None, dev: None,
            }],
            checked_at: std::time::Instant::now(),
        };
        let mut p = PendingJoin { requested_at: 1, lock: Some(lock(1)), leaving: Some(LeaveWait::new(1)), ..Default::default() };
        let reask = |p: &mut PendingJoin, admits| reask_join(&tx, &HashMap::new(), &store, "s", "dev", &master, p, false, admits);
        reask(&mut p, false);
        assert_eq!(p.requested_at, 1, "a leaving join asked again on an answer that admits nobody");
        reask(&mut p, true);
        assert!(p.requested_at > 1, "an admission from a moved door gets the leaving join no new ask");
        let once = p.requested_at;
        p.lock = Some(lock(2));
        reask(&mut p, true);
        assert_eq!(p.requested_at, once, "a leaving join asked again twice");
        let mut kept = PendingJoin { requested_at: 1, lock: Some(lock(1)), ..Default::default() };
        reask(&mut kept, false);
        assert!(kept.requested_at > 1, "control: a join nobody left asks again on any answer from a moved door");
    }

    /// R-CR-19 residual: only a member a recovery's settling dropped, with no join of ours
    /// pending, is listed as held out; a counted member, one the hold still keeps, a
    /// joiner, a meeting, a Legacy and a deleted server never are.
    #[test]
    fn only_a_member_the_settling_dropped_is_listed_held_out() {
        use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, MEMBER, MEMBER_PHONE, OWNER};
        use crate::crdt::testkeys::keys;
        use OwnListing::{HeldOut, Hidden, Member, Restoring};
        let held = member_of(&world(), MEMBER, MEMBER_PHONE, false);
        let mut dropped = held.clone();
        hears_of_recovery(&mut dropped);
        let (member, owner) = (keys(MEMBER).1, keys(OWNER).1);
        let sid = held.server_id.clone();
        assert!(!dropped.is_member(&member) && dropped.keeps_peer(&member), "precondition: the fold drops the member, its own hold keeps it");
        assert_eq!(own_listing(&sid, &dropped, &member, false, ListingMarks::default()), Restoring, "HOL-SEC-286: during the hold we wait to learn the outcome");
        let told = ListingMarks { settled_out: true, leave_pending: false };
        assert_eq!(own_listing(&sid, &dropped, &member, false, told), HeldOut, "the owner told us the settling dropped us");
        let leaving = ListingMarks { settled_out: false, leave_pending: true };
        assert_eq!(own_listing(&sid, &dropped, &member, false, leaving), Hidden, "a kept leave hides the server at once");
        assert_eq!(own_listing(&sid, &held, &member, false, leaving), Hidden, "a kept leave hides a part A member's server too");
        assert!(!discard_drops_state(&sid, &dropped, &member, leaving), "a kept leave keeps the state until the outcome");
        assert!(!discard_drops_state(&sid, &dropped, &member, ListingMarks::default()), "a restoring server is kept");
        assert!(super::super::settled_out::keeps_leave(Some(&dropped), &member), "HOL-SEC-286: its Leave is kept while the hold is open");
        let mut settled = dropped.clone();
        settled.recovery = None;
        let admits_last = matches!(settled.events_of(&member).last(), Some(crate::crdt::members::MemberEvent::Admit { .. }));
        assert_eq!(own_listing(&sid, &settled, &member, false, ListingMarks::default()), if admits_last { HeldOut } else { Hidden }, "the hold closed");
        assert_eq!(own_listing(&sid, &dropped, &member, true, ListingMarks::default()), Hidden, "a join of ours pending: its tile stands in");
        assert_eq!(own_listing(&sid, &held, &member, false, ListingMarks::default()), Member, "a counted member");
        assert_eq!(own_listing(&sid, &held, &member, true, ListingMarks::default()), Member, "a counted member asking again stays listed");
        assert_eq!(own_listing(&sid, &dropped, &owner, false, ListingMarks::default()), Member, "the owner is always counted");
        let mut shell = dropped.clone();
        let mut r = (**shell.recovery.as_ref().expect("the hold")).clone();
        r.shell = Some(owner.clone());
        shell.recovery = Some(std::sync::Arc::new(r));
        assert_eq!(own_listing(&sid, &shell, &member, false, ListingMarks::default()), Member, "a removal the recovery may undo keeps its own banner");
        assert_eq!(own_listing("conf:m", &dropped, &member, false, ListingMarks::default()), Hidden, "a meeting is no listed server");
        let mut fresh = dropped.clone();
        fresh.members.clear();
        assert_eq!(own_listing(&sid, &fresh, &member, false, ListingMarks::default()), Member, "a state mid-bootstrap has no members yet");
        let mut gone = dropped.clone();
        gone.deleted = true;
        assert_eq!(own_listing(&sid, &gone, &member, false, ListingMarks::default()), Hidden, "a deleted server");
        let legacy = crate::crdt::server_state::ServerState::new("legacy".into(), "l".into(), owner.clone());
        assert_eq!(legacy.anchor(), crate::crdt::server_state::Anchor::Legacy, "precondition");
        assert_eq!(own_listing("legacy", &legacy, &member, false, ListingMarks::default()), Hidden, "a Legacy server keeps hiding a membership it lacks");
        let states: HashMap<String, ServerState> = [(sid.clone(), dropped.clone())].into_iter().collect();
        assert!(held_membership(&dropped, &member), "the state the recovery started from lists the member");
        let mut pending = HashMap::new();
        assert_eq!(own_listings(&states, &pending, &member, &Default::default()), vec![(sid.clone(), Restoring)], "the event loop's answer");
        pending.insert(sid.clone(), PendingJoin::default());
        assert_eq!(own_listings(&states, &pending, &member, &Default::default()), vec![(sid.clone(), Hidden)], "a join of ours the loop holds");
    }

    /// R-CR-19: only a membership we held is listed held out. A state that never admitted
    /// us (a declined join's batch) is hidden, and so is a refused admission of ours the
    /// silent re-ask is about to ask again for; during a recovery that refusal is held out.
    #[test]
    fn a_state_that_never_admitted_us_is_never_listed_held_out() {
        use crate::crdt::fold::RowKind;
        use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, MEMBER, MEMBER_PHONE, STRANGER};
        use crate::crdt::operations::CrdtPayload as P;
        use crate::crdt::testkeys::keys;
        use OwnListing::{Hidden, Restoring};
        let w = world();
        let held = member_of(&w, MEMBER, MEMBER_PHONE, false);
        let sid = held.server_id.clone();
        let (member, stranger) = (keys(MEMBER).1, keys(STRANGER).1);
        assert!(!held.is_member(&stranger) && !held.members.is_empty(), "precondition: a server whose fold never had us");
        assert!(!held_membership(&held, &stranger));
        assert_eq!(own_listing(&sid, &held, &stranger, false, ListingMarks::default()), Hidden, "a declined join's batch is no server of ours");
        assert!(discard_drops_state(&sid, &held, &stranger, ListingMarks::default()), "and a given-up join takes it along");
        let mut skeleton = held.clone();
        skeleton.members.clear();
        assert!(discard_drops_state(&sid, &skeleton, &stranger, ListingMarks::default()), "a skeleton the join made goes too");
        assert!(!discard_drops_state(&sid, &held, &member, ListingMarks::default()), "a member asking again keeps its server");

        let mut stepped = held.clone();
        hears_of_recovery(&mut stepped);
        assert!(!stepped.is_member(&member), "precondition: the hold drops the member's seat from its fold");
        let ours = w.log.iter().find(|o| matches!(&o.payload, P::MemberAdded { peer_id, .. } if *peer_id == member)).cloned().expect("the member's admission");
        let mut parked = stepped.clone();
        parked.stored.push((ours.clone(), RowKind::Parked(u64::MAX)));
        let mut refused = parked.clone();
        refused.recovery = None;
        assert!(refused.may_reask_admission(&member), "precondition: the silent re-ask is due");
        assert_eq!(own_listing(&sid, &refused, &member, false, ListingMarks::default()), Hidden, "the re-ask readmits us; nothing to leave");
        assert!(discard_drops_state(&sid, &refused, &member, ListingMarks::default()), "a given-up re-ask takes the server along");
        // Each source of a membership we held counts alone.
        let mut unseated = held.clone();
        unseated.members.remove(&member);
        // A record whose last event admits us (a base member has none of its own).
        let admit = crate::crdt::members::MemberEvent::Admit { at: ours.hlc.clone(), by: String::new(), ask: 1, name: String::new() };
        unseated.member_events.insert(member.clone(), vec![admit]);
        assert!(matches!(unseated.events_of(&member).last(), Some(crate::crdt::members::MemberEvent::Admit { .. })), "precondition: our record still admits us");
        assert!(unseated.recovery.is_none() && !unseated.refused_own_admission(&member), "precondition: nothing else says we held a seat");
        assert!(held_membership(&unseated, &member), "our record's last event admits us");
        let mut only_refused = refused.clone();
        only_refused.member_events = Default::default();
        only_refused.member_record = Default::default();
        assert!(!matches!(only_refused.events_of(&member).last(), Some(crate::crdt::members::MemberEvent::Admit { .. })), "precondition: no admitting event");
        assert!(held_membership(&only_refused, &member), "a refused admission of ours");
        let mut only_pre = stepped.clone();
        only_pre.member_events = Default::default();
        only_pre.member_record = Default::default();
        assert!(!only_pre.refused_own_admission(&member), "precondition: no refusal");
        assert!(held_membership(&only_pre, &member), "the state the recovery started from lists us");
        assert!(parked.refused_own_admission(&member) && !parked.may_reask_admission(&member), "precondition: no re-ask in a recovery");
        assert_eq!(own_listing(&sid, &parked, &member, false, ListingMarks::default()), Restoring, "a refusal the recovery keeps from a re-ask waits for the outcome");
        assert!(!discard_drops_state(&sid, &parked, &member, ListingMarks::default()), "a restoring server waits for its own Leave");
    }

    use super::*;

    fn store() -> crate::storage::MessageStore {
        crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
    }

    /// HOL-SEC-216: a rival merge is written from this device's records only when they
    /// reach back before the merged T (2,000 here).
    #[test]
    fn a_rival_merge_never_runs_on_a_server_held_only_after_t() {
        let mut phone = crate::crdt::settle::tests::rival_world();
        assert!(rival_merge_due(&phone, &store()).is_some(), "control: first folded at 1,000, before T");
        for at in std::sync::Arc::make_mut(&mut phone.first_folds).values_mut() {
            *at = 2_500;
        }
        assert!(phone.merged_settling().is_some(), "precondition: the rivalry stands");
        assert_eq!(rival_merge_due(&phone, &store()), None);
    }

    fn dm_item(ts: i64, edited_at: Option<i64>) -> DmSyncItem {
        serde_json::from_value(serde_json::json!({ "t": "x", "ts": ts, "mine": true, "edited_at": edited_at })).unwrap()
    }

    fn channel_item(sender: &str, ts: i64) -> SyncMessageItem {
        serde_json::from_value(serde_json::json!({ "s": sender, "t": "x", "ts": ts })).unwrap()
    }

    fn channel_row(store: &crate::storage::MessageStore, sender: &str, ts: i64, mid: &str) {
        store
            .insert_channel_message("srv", "ch", sender, "x", false, ts, Some("sig"), Some("pk"), Some(mid), None, None, None, None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }

    /// A rejoin's ask goes just past our own leave while our clock is behind it, never
    /// further than the drift bound the leave itself was held to.
    #[test]
    fn a_rejoin_is_stamped_past_our_own_leave_within_the_drift_bound() {
        let now = super::super::types::now_ms();
        assert!((now..now + 1_000).contains(&super::ask_stamp(None)), "no leave held: now");
        assert!((now..now + 1_000).contains(&super::ask_stamp(Some(5))), "an old leave: now");
        let ahead = now as u64 + 120_000;
        assert_eq!(super::ask_stamp(Some(ahead)), ahead as i64 + 1, "just past a leave stamped ahead");
        let bound = now + crate::crdt::hlc::MAX_DRIFT_MS as i64;
        assert!((bound..bound + 1_000).contains(&super::ask_stamp(Some(u64::MAX))), "never past the drift bound");
    }

    #[test]
    fn a_dm_page_continues_from_its_own_end() {
        let page: Vec<DmSyncItem> = [10, 11, 12, 12].into_iter().map(|ts| dm_item(ts, None)).collect();
        assert_eq!(dm_next_page_since(&page, false), Some(12), "`>=` keeps the rows sharing the last timestamp");
        assert_eq!(dm_next_page_since(&page, true), Some(11), "`>` starts a millisecond early to keep them");
        assert_eq!(dm_next_page_since(&[], true), None);
    }

    #[test]
    fn a_dm_page_its_next_ask_would_serve_again_stops_paging() {
        let one_ms: Vec<DmSyncItem> = (0..200).map(|_| dm_item(50, None)).collect();
        assert_eq!(dm_next_page_since(&one_ms, false), None, "one millisecond fills the page");
        assert_eq!(dm_next_page_since(&one_ms, true), None, "one millisecond fills the page");
        let edited_since: Vec<DmSyncItem> = (1..=5).map(|ts| dm_item(ts, Some(100))).collect();
        assert_eq!(dm_next_page_since(&edited_since, false), None, "rows edited after the page's end qualify again");
        let mut one_left: Vec<DmSyncItem> = (1..=5).map(|ts| dm_item(ts, Some(100))).collect();
        one_left[0] = dm_item(1, Some(2));
        assert_eq!(dm_next_page_since(&one_left, false), Some(5), "a row the next ask leaves out is progress");
    }

    #[test]
    fn a_repeated_dm_page_is_asked_once_per_window() {
        let mut asked = HashMap::new();
        assert!(!dm_page_asked(&mut asked, "dev", "convo", 7));
        assert!(dm_page_asked(&mut asked, "dev", "convo", 7), "the same page again");
        assert!(!dm_page_asked(&mut asked, "dev", "convo", 8), "the next page");
        assert!(!dm_page_asked(&mut asked, "dev", "other", 7), "another conversation");
    }

    #[test]
    fn a_repair_forgets_the_dm_pages_asked_of_that_device_alone() {
        let mut asked = HashMap::new();
        for (peer, convo) in [("dev", "convo"), ("dev", "other"), ("dev2", "convo")] {
            assert!(!dm_page_asked(&mut asked, peer, convo, 7));
        }
        assert!(should_ask_dm_back(&mut asked, "dev", 7, false, None));
        forget_dm_pages_asked(&mut asked, "dev");
        assert!(!dm_page_asked(&mut asked, "dev", "convo", 7) && !dm_page_asked(&mut asked, "dev", "other", 7), "its pages may be asked again");
        assert!(dm_page_asked(&mut asked, "dev2", "convo", 7), "another device's stay asked");
        assert!(!should_ask_dm_back(&mut asked, "dev", 7, false, None), "the bound on asks back stands");
        forget_all_dm_pages_asked(&mut asked);
        assert!(!dm_page_asked(&mut asked, "dev2", "convo", 7), "a lost session forgets every device's");
        assert!(!should_ask_dm_back(&mut asked, "dev", 7, false, None), "and leaves that bound too");
    }

    #[test]
    fn a_sibling_page_names_every_other_conversation_past_its_end() {
        let store = store();
        for convo in ["a", "b", "c"] {
            store.insert(convo, "x", true, 1, None, None, Some(&format!("m-{convo}")), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        let HavenMessage::DmSiblingSyncRequest { per_convo_since, gaps, .. } = sibling_next_page_request(&store, "b", 5) else {
            panic!("a sibling ask");
        };
        let mut named = per_convo_since;
        named.sort();
        assert_eq!(named, vec![("a".into(), NOTHING_NEWER), ("b".into(), 5), ("c".into(), NOTHING_NEWER)]);
        assert!(gaps.is_empty());
        assert!(store.get_dm_messages_for_sibling("a", NOTHING_NEWER, 200).unwrap().is_empty(), "nothing is newer");
    }

    #[test]
    fn an_ascending_page_ends_at_its_newest_row() {
        let keyed = |sender: &str, ts: i64| -> SyncMessageItem {
            serde_json::from_value(serde_json::json!({ "s": sender, "t": "x", "ts": ts, "mid": format!("m{sender}{ts}") })).unwrap()
        };
        assert!(asc_page_end(&[], false).is_none());
        assert!(asc_page_end(&[channel_item("x", 8)], true).is_none(), "a row without an id is no cursor");
        let page = [keyed("x", 8), keyed("y", 9)];
        // A first page continues inside its newest millisecond: rows of it may not all fit.
        assert_eq!(asc_page_end(&page, false), Some((9, String::new())));
        // A keyset page continues strictly after its newest (timestamp, id).
        let (ts, mid) = asc_page_end(&page, true).expect("an end");
        assert_eq!(ts, 9);
        assert_eq!(Some(mid), page[1].mid.clone());
        let one_ms: Vec<SyncMessageItem> = (0..200).map(|i| keyed(&format!("s{i}"), 9)).collect();
        assert!(asc_page_end(&one_ms, true).is_some(), "one crowded millisecond still has a cursor");
    }

    #[test]
    fn the_next_channel_page_continues_after_the_page_end_by_its_keyset() {
        let store = store();
        channel_row(&store, "known", 3, "m1");
        // A live post far newer than the page: its sender's watermark is no cursor.
        channel_row(&store, "live", 10_000_000, "m2");
        let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, after_mid, ask, newest_first, .. } =
            channel_next_page_request(&store, "srv", "ch", (6, "m6".into()), 42, false)
        else {
            panic!("a channel ask");
        };
        assert_eq!((since_timestamp, after_mid.as_deref(), ask, newest_first), (6, Some("m6"), Some(42), false));
        assert!(sender_timestamps.is_empty(), "a keyset page names no sender");
        assert!(gap.is_none(), "the first page carried the digest");
    }

    #[test]
    fn a_repeated_channel_ask_keys_the_same_and_the_next_page_does_not() {
        let first = HashMap::from([("a".to_string(), 1), ("b".to_string(), 2)]);
        let same = HashMap::from([("b".to_string(), 2), ("a".to_string(), 1)]);
        let next = HashMap::from([("a".to_string(), 5), ("b".to_string(), 5)]);
        let gap = GapDigest { rows_from: None, from: 1, until: 2, days: Vec::new() };
        assert_eq!(channel_sync_ask_key(0, &first, None, None, &PageShape::default()), channel_sync_ask_key(0, &same, None, None, &PageShape::default()));
        assert_ne!(channel_sync_ask_key(0, &first, None, None, &PageShape::default()), channel_sync_ask_key(0, &next, None, None, &PageShape::default()));
        assert_ne!(channel_sync_ask_key(0, &first, None, None, &PageShape::default()), channel_sync_ask_key(0, &first, Some(&gap), None, &PageShape::default()));
        assert_ne!(channel_sync_ask_key(0, &first, None, None, &PageShape::default()), channel_sync_ask_key(1, &first, None, None, &PageShape::default()));
    }

    #[test]
    fn a_page_cut_by_its_limit_takes_no_gap_row_past_its_end() {
        const DAY: i64 = 24 * 60 * 60 * 1000;
        let base = 400 * DAY;
        let store = store();
        for i in 0..250 {
            channel_row(&store, "tail", base + i, &format!("t{i}"));
        }
        // Behind their sender's watermark, so only the digest serves them: one before the
        // tail's first page ends, one after it, a day apart from the tail's own day.
        channel_row(&store, "behind", base - 10, "before-end");
        channel_row(&store, "behind", base + DAY + 300, "past-end");
        channel_row(&store, "behind", base + 5 * DAY, "watermark");
        let watermarks = HashMap::from([("tail".to_string(), base), ("behind".to_string(), base + 5 * DAY)]);
        // The requester holds the tail's day and lacks the two days around it.
        let mut theirs = store.channel_gap_anchor("srv", "ch").expect("a digest window");
        theirs.days.retain(|day| day.d == base / DAY);
        assert_eq!(theirs.days.len(), 1);
        let mids = |envelope: MessageEnvelope| -> Vec<String> {
            let MessageEnvelope::ChannelSyncBatch { messages, has_more, .. } = envelope else { panic!("a batch") };
            assert_eq!(has_more, Some(true));
            messages.into_iter().filter_map(|m| m.mid).collect()
        };
        let (page, _) = build_channel_sync_batch(&store, "srv", "ch", 0, &watermarks, Some(&theirs), false, None, Default::default()).unwrap();
        let page = mids(page);
        assert!(page.contains(&"before-end".to_string()), "a gap row inside the page stays");
        assert!(!page.contains(&"past-end".to_string()), "a gap row past the page's end waits for the next page");
        assert_eq!(page.iter().filter(|m| m.starts_with('t')).count(), 200);
    }

    /// A next-page ask (every sender from where the last page ended) is served without
    /// counting the rest of the history; any other ask still gets the full count, and
    /// both say whether more follow exactly as a count would.
    #[test]
    fn a_next_page_is_served_without_counting_what_is_left() {
        let store = store();
        for i in 0..450 {
            channel_row(&store, if i % 3 == 0 { "a" } else { "b" }, 1_000 + i, &format!("r{i}"));
        }
        let batch = |since: i64, wm: &HashMap<String, i64>| {
            let (env, _) = build_channel_sync_batch(&store, "srv", "ch", since, wm, None, false, None, Default::default()).unwrap();
            let MessageEnvelope::ChannelSyncBatch { messages, total, has_more, .. } = env else { panic!("a batch") };
            (messages.len(), total, has_more, messages.iter().map(|m| m.ts).max().unwrap_or(0))
        };
        let (n, total, more, end) = batch(0, &HashMap::new());
        assert_eq!((n, total, more), (200, 450, Some(true)), "a first page counts everything");
        let next = |end: i64| HashMap::from([("a".to_string(), end), ("b".to_string(), end)]);
        let (n, total, more, end) = batch(end, &next(end));
        assert_eq!((n, total, more), (200, 200, Some(true)), "a next page counts itself only");
        let (n, total, more, _) = batch(end, &next(end));
        assert_eq!((n, total, more), (52, 52, None), "the last page says so");
        let catch_up = HashMap::from([("a".to_string(), 1_100), ("b".to_string(), 1_300)]);
        let (n, total, more, _) = batch(1_449, &catch_up);
        assert_eq!((n, more), (200, Some(true)));
        assert_eq!(total, store.count_channel_messages_since_per_sender("srv", "ch", &catch_up).unwrap(), "a catch-up is counted");
        let (n, _, more, _) = batch(1_449, &HashMap::from([("a".to_string(), 2_000), ("b".to_string(), 1_150)]));
        assert_eq!((n, more), (200, None), "exactly 200 rows left is one page");
        let (_, _, more, _) = batch(1_449, &HashMap::from([("a".to_string(), 2_000), ("b".to_string(), 1_149)]));
        assert_eq!(more, Some(true), "201 is two");
    }

    /// A second join key is an invite reset, so the missing-key sweep sets one only on the
    /// lowest of the owner's devices in the room, caught up there, nothing under way.
    #[test]
    fn only_the_lowest_caught_up_owner_device_sets_a_missing_join_key() {
        use crate::identity::native_identity::NativeKeypair;
        let id = |b: u8| NativeKeypair::from_secret_bytes(&[b; 32]).peer_id();
        let (master, member) = (id(211), id(214));
        let (mut lo, mut hi) = (id(212), id(213));
        if hi < lo {
            std::mem::swap(&mut lo, &mut hi);
        }
        crate::crdt::set_identity_resolver(super::super::resolver::resolve);
        super::super::resolver::seed_self(&master, &[lo.clone(), hi.clone()]);
        let mut state = ServerState::new("srv".into(), "S".into(), master.clone());
        state.members.insert(member.clone(), crate::crdt::server_state::MemberInfo { peer_id: member.clone(), display_name: "m".into() });
        let states: ServerStates = HashMap::from([("srv".to_string(), state)]);
        let mut hold = super::super::join_hold::JoinHold::default();
        hold.went_away(&states);
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let mut pending: HashMap<String, PendingJoin> = HashMap::new();
        let room = |peers: &[&String]| -> WsRoomPeers { HashMap::from([("srv".to_string(), peers.iter().map(|p| (*p).clone()).collect())]) };
        let sets = |hold: &super::super::join_hold::JoinHold, resync: &super::super::crdt_resync::CrdtResync, pending: &HashMap<String, PendingJoin>, peers: &WsRoomPeers, device: &str| {
            sets_missing_join_key("srv", hold, pending, resync, &states, peers, &master, device)
        };

        assert!(!sets(&hold, &resync, &pending, &room(&[]), &lo), "the room is not shown yet");
        hold.joined("srv", false);
        assert!(sets(&hold, &resync, &pending, &room(&[]), &lo), "nobody else is there");
        assert!(!sets(&hold, &resync, &pending, &room(&[&member]), &lo), "a member is, and has not answered");
        assert!(!sets(&hold, &resync, &pending, &room(&[&hi]), &lo), "our sibling is, and has not answered");
        assert!(!sets(&hold, &resync, &pending, &room(&[&lo]), &hi), "a lower device of ours sets it");
        hold.synced(Some(("srv".into(), master.clone())));
        assert!(sets(&hold, &resync, &pending, &room(&[&hi, &member]), &lo), "caught up, our lowest device");
        assert!(!sets(&hold, &resync, &pending, &room(&[&lo, &member]), &hi), "never the higher one");
        pending.insert("srv".into(), PendingJoin::default());
        assert!(!sets(&hold, &resync, &pending, &room(&[]), &lo), "a join is under way");
        pending.clear();
        resync.mark_due_for_test("srv");
        assert!(!sets(&hold, &resync, &pending, &room(&[]), &lo), "a whole-log fetch is due");
    }

    /// The relay hides a backgrounded device from every presence list, its siblings'
    /// too, while it still sees them: an away lower owner device and an on-screen higher
    /// one would both think they are the lowest, and two first keys fold as a reset.
    #[test]
    fn an_away_owner_device_sets_no_missing_join_key() {
        use crate::identity::native_identity::NativeKeypair;
        let id = |b: u8| NativeKeypair::from_secret_bytes(&[b; 32]).peer_id();
        let (master, member) = (id(221), id(224));
        let (mut lo, mut hi) = (id(222), id(223));
        if hi < lo {
            std::mem::swap(&mut lo, &mut hi);
        }
        crate::crdt::set_identity_resolver(super::super::resolver::resolve);
        super::super::resolver::seed_self(&master, &[lo.clone(), hi.clone()]);
        let mut state = ServerState::new("srv".into(), "S".into(), master.clone());
        state.members.insert(member.clone(), crate::crdt::server_state::MemberInfo { peer_id: member.clone(), display_name: "m".into() });
        let states: ServerStates = HashMap::from([("srv".to_string(), state)]);
        let resync = super::super::crdt_resync::CrdtResync::for_test();
        let pending: HashMap<String, PendingJoin> = HashMap::new();
        let room = |peers: &[&String]| -> WsRoomPeers { HashMap::from([("srv".to_string(), peers.iter().map(|p| (*p).clone()).collect())]) };
        let mut hold = super::super::join_hold::JoinHold::default();
        hold.went_away(&states);
        hold.joined("srv", false);
        hold.synced(Some(("srv".into(), member.clone())));
        let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
        let sets_as = |away: bool, peers: &WsRoomPeers, device: &str| {
            let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(away));
            rt.block_on(super::super::ws_client::with_test_away(flag, async {
                sets_missing_join_key("srv", &hold, &pending, &resync, &states, peers, &master, device)
            }))
        };
        assert!(!sets_as(true, &room(&[&hi, &member]), &lo), "the away lower device set a key");
        assert!(sets_as(false, &room(&[&member]), &hi), "the on-screen device the relay shows alone sets it");
        assert!(!sets_as(true, &room(&[]), &lo), "an away owner alone set a key");
        assert!(sets_as(false, &room(&[&hi, &member]), &lo), "back on screen, the lowest device sets it");
    }
}

#[cfg(test)]
mod g13_twin_tests {
    use super::*;
    use crate::crdt::testkeys::keys;

    /// The author's carried twin goes over the relay to every member device even when the
    /// mesh took the op: no receiver hands it on.
    #[test]
    fn broadcast_twin_goes_over_the_relay_even_when_the_mesh_took_it() {
        let (kp, owner, pk) = keys(1);
        let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
        let sid = state.server_id.clone();
        let member = keys(2).1;
        let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
        let rooms: WsRoomPeers = HashMap::from([(sid.clone(), std::collections::HashSet::from([member.clone()]))]);
        let mut overlay = super::super::gossip::GossipOverlay::new(sid.clone());
        overlay.add_known_peer(&member);
        overlay.peer_scores.get_mut(&member).expect("scored").mark_connected();
        let mut overlays: GossipOverlays = HashMap::from([(sid.clone(), overlay)]);
        let (event_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let op = state.create_op(CrdtPayload::ServerRenamed { new_name: "r".into() });
        broadcast_crdt_op_to_members(&ws_tx, &rooms, &mut overlays, &event_tx, &state, &owner, "our-device", &op, "{}");
        assert!(matches!(events.try_recv(), Ok(NetworkEvent::GossipRelayOp { .. })), "the mesh took the op");
        let mut carried_to = Vec::new();
        while let Ok(cmd) = ws_rx.try_recv() {
            if let super::super::ws_client::WsCommand::Carry { device, .. } = cmd {
                carried_to.push(device);
            }
        }
        assert_eq!(carried_to, [member], "the member got no carried twin over the relay");
    }

    // a16-sec234c
    /// HOL-SEC-234: the author takes a neighbour its fold no longer keeps (kicked, banned,
    /// dropped by a settling) out of the overlay before it floods; the rest of the mesh
    /// still gets the op.
    #[test]
    fn the_author_prunes_a_neighbour_its_fold_no_longer_keeps_before_it_floods() {
        let (kp, owner, pk) = keys(1);
        let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
        let sid = state.server_id.clone();
        let member = keys(2).1;
        let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
        let gone = keys(3).1;
        let mut overlay = super::super::gossip::GossipOverlay::new(sid.clone());
        for p in [&member, &gone] {
            overlay.add_known_peer(p);
            overlay.peer_scores.get_mut(p).expect("scored").mark_connected();
        }
        assert!(overlay.neighbors.contains(&gone), "precondition: the stranger is a neighbour");
        let mut overlays: GossipOverlays = HashMap::from([(sid.clone(), overlay)]);
        let (event_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let op = state.create_op(CrdtPayload::ServerRenamed { new_name: "r".into() });
        broadcast_crdt_op_to_members(&ws_tx, &HashMap::new(), &mut overlays, &event_tx, &state, &owner, "our-device", &op, "{}");
        let evs: Vec<NetworkEvent> = std::iter::from_fn(|| events.try_recv().ok()).collect();
        let flooded: Vec<&Vec<String>> = evs.iter().filter_map(|e| match e { NetworkEvent::GossipRelayOp { targets, .. } => Some(targets), _ => None }).collect();
        assert_eq!(flooded, [&vec![member.clone()]], "the flood reached {flooded:?}");
        assert!(!overlays[&sid].known_peers.contains(&gone), "the stranger stayed in the overlay");
    }
}

// w2-c round 2
// w3-gp1
#[cfg(test)]
mod w3_gp1 {
    use super::{build_channel_sync_batch, channel_sync_request};
    use crate::node::crypto_handler::{channel_readable_by, sync_partner};
    use crate::node::types::{HavenMessage, MessageEnvelope};

    /// A channel an old client left flagged public serves a stranger nothing: neither
    /// its sync page nor, through `channel_readable_by`, its files (public channels
    /// are removed).
    #[test]
    fn t7_a_channel_left_flagged_public_serves_a_stranger_nothing() {
        let _g = crate::node::resolver::test_lock();
        let mut s = crate::crdt::server_state::ServerState::new("srv".into(), "S".into(), "gp1-owner".into());
        let general = s.channels.keys().next().cloned().expect("a founding channel");
        s.channels.get_mut(&general).unwrap().is_public = true;
        assert!(!channel_readable_by(&s, "gp1-stranger", &general), "a stranger reads a channel flagged public");
        assert!(channel_readable_by(&s, "gp1-owner", &general), "control: a member reads it");
        assert!(!sync_partner(Some(&s), "gp1-stranger", Some(&general)), "a stranger is served the member page");
        assert!(sync_partner(Some(&s), "gp1-owner", Some(&general)));
        assert!(!sync_partner(None, "gp1-owner", Some(&general)), "a server we do not hold");
    }

    /// A member refused before we could place it holds nothing from us, so its next ask
    /// gets the old deleted row back with its text.
    #[test]
    fn a_member_once_refused_gets_its_old_evidence_on_the_retry() {
        const DAY: i64 = 86_400_000;
        let open = || crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let (holder, asker) = (open(), open());
        for (mid, ts) in [("old-kept", 10 * DAY), ("old-gone", 10 * DAY + 5), ("new-kept", 100 * DAY)] {
            holder.insert_channel_message("srv", "ch", "al", &format!("t-{mid}"), false, ts, Some("sig"), Some("pk"), Some(mid), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        holder.set_channel_message_hidden("old-gone", 11 * DAY).unwrap();
        let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, .. } = channel_sync_request(&asker, "srv", "ch", true) else { panic!("an ask") };
        let (env, _) = build_channel_sync_batch(&holder, "srv", "ch", since_timestamp, &sender_timestamps, gap.as_ref(), false, None, Default::default()).unwrap();
        let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!("a batch") };
        assert!(
            messages.iter().any(|m| m.mid.as_deref() == Some("old-gone") && m.t == "t-old-gone" && m.hidden_at.is_some()),
            "the member's old evidence is missing",
        );
    }
}

// w3-ar39
#[cfg(test)]
mod w3_ar39 {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::SignedExtras;
    use crate::storage::MessageStore;

    const KEY: &str = "abababababababababababababababababababababababababababababababab";
    const T: i64 = 1_000_000_000_000;

    fn store(tmp: &std::path::Path, name: &str) -> MessageStore {
        MessageStore::open(tmp.join(name).to_str().unwrap(), KEY).unwrap()
    }

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    /// A row as its author signed it.
    fn signed(k: &NativeKeypair, mid: &str, ts: i64) -> SyncMessageItem {
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None };
        let (sig, pk) = super::super::crypto_handler::sign_message_versioned(k, &pk, "ch", "srv:ch", &k.peer_id(), ts, &extras, mid);
        serde_json::from_value(serde_json::json!({
            "s": k.peer_id(), "t": mid, "ts": ts, "mid": mid, "sig": sig, "pk": pk, "order_us": ts * 1000,
        }))
        .unwrap()
    }

    fn put(store: &MessageStore, m: &SyncMessageItem) {
        store
            .insert_channel_message("srv", "ch", &m.s, &m.t, false, m.ts, m.sig.as_deref(), m.pk.as_deref(), m.mid.as_deref(), None, None, m.order_us, None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }

    fn post(store: &MessageStore, sender: &str, mid: &str, ts: i64) {
        store.insert_channel_message("srv", "ch", sender, mid, false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    }

    fn rows_of(env: &MessageEnvelope) -> (usize, Option<bool>, Option<i64>) {
        let MessageEnvelope::ChannelSyncBatch { messages, has_more, held_from, .. } = env else { panic!("a batch") };
        (messages.len(), *has_more, *held_from)
    }

    fn joiner_page(holder: &MessageStore, partial_ok: bool) -> MessageEnvelope {
        build_channel_sync_batch(holder, "srv", "ch", -1, &HashMap::new(), None, partial_ok, None, Default::default()).unwrap().0
    }

    /// `asker` asks `holder` for a catch-up and lands its first page as the swarm does
    /// (a legacy server's founder judges nothing, so the gates pass every author).
    fn land_asc(asker: &MessageStore, holder: &MessageStore) -> (PageLanded, Option<i64>) {
        let state = ServerState::new("srv".into(), "srv".into(), "owner".into());
        let MessageEnvelope::ChannelSyncBatch { mut messages, held_from, .. } = answer_request(holder, &channel_sync_request(asker, "srv", "ch", true)) else { panic!() };
        (land_rows(asker, Some(&state), "srv", "ch", &mut messages, "us", false).0, held_from)
    }

    /// A1, N4: the vault manifests an ascending page hands over with its cards reach the
    /// swarm's hearing (`PageLanded.handed`) only from rows ingest accepted, each with its
    /// own card and post; one over the cap never does.
    #[test]
    fn x2v_an_ascending_page_passes_its_handed_manifests_on() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let j = store(tmp.path(), "j.db");
        let state = ServerState::new("srv".into(), "srv".into(), "owner".into());
        let alice = kp(11);
        let carded = |mid: &str, ts: i64, vm: String| -> SyncMessageItem {
            let bytes = mid.as_bytes();
            let sha = super::super::file_commit::sha256_hex(bytes);
            let fid = super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
                author: &alice.peer_id(), mid, size: bytes.len() as u64, sha256: &sha, name: "a.pdf", ext: "pdf", vthumb: None,
            });
            let pk = base64::engine::general_purpose::STANDARD.encode(alice.public_key_protobuf());
            let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: Some(&fid), order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None };
            let (sig, pk) = super::super::crypto_handler::sign_message_versioned(&alice, &pk, "ch", "srv:ch", &alice.peer_id(), ts, &extras, mid);
            serde_json::from_value(serde_json::json!({
                "s": alice.peer_id(), "t": mid, "ts": ts, "mid": mid, "sig": sig, "pk": pk, "order_us": ts * 1000, "file_id": fid,
                "file_meta": { "fid": fid, "name": "a.pdf", "ext": "pdf", "mime": "application/pdf", "size": bytes.len(), "img": false,
                               "ts": ts, "sender": alice.peer_id(), "mid": mid, "sha256": sha, "vm": vm },
            }))
            .unwrap()
        };
        let big = "x".repeat(super::super::vault_ops::HANDED_MANIFEST_MAX + 1);
        let mut forged = carded("m3", T + 3, "{}".into());
        forged.t = "tampered".into();
        let mut messages = vec![carded("m1", T + 1, "{}".into()), carded("m2", T + 2, big), forged];
        let fid = messages[0].file_id.clone().unwrap();
        let (landed, _) = land_rows(&j, Some(&state), "srv", "ch", &mut messages, "us", false);
        assert_eq!(landed.new_count, 2, "SETUP two rows land, the forged one does not");
        assert_eq!(landed.handed, vec![(fid, "m1".to_string(), "{}".to_string())], "a refused row or an oversized manifest was handed on");
    }

    /// Of a page we asked for, only a row ingest accepted says where our history starts:
    /// a forged row below the first real one never moves the hole down to it.
    #[test]
    fn ar39_only_rows_ingest_accepted_place_a_hole() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let j = store(tmp.path(), "j.db");
        let alice = kp(11);
        let real = signed(&alice, "real", T + 900);
        let mut forged = signed(&alice, "forged", T + 500);
        forged.t = "tampered".into();
        assert_eq!(j.open_top_holes("srv", &["ch".into()], T, T).unwrap(), vec!["ch".to_string()]);
        let (landed, _, bottom, _) = land_desc_rows(&j, "srv", "ch", &[real, forged], "us", true, false, None, None);
        assert_eq!(landed, 1);
        assert_eq!(bottom, Some((T + 900, "real".into())));
        let hole = j.channel_hole("srv", "ch").expect("the hole stays");
        assert_eq!((hole.below, hole.below_mid.as_deref()), (T + 900, Some("real")), "a forged row placed the hole");
    }

    /// AR-39 uniformity: a page with nothing more below (the holder's end, or where it
    /// vouches from) leaves the hole's top at its bottom row's millisecond edge, so the
    /// device vouches from that row as a cleared holder would; a page with more below keeps
    /// the composite top (rows of that millisecond below the cursor may still be missing).
    #[test]
    fn an_end_page_puts_the_top_at_a_milliseconds_edge() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let alice = kp(11);
        for (end_from, mid, from) in [(None, Some("p"), T + 950), (Some(i64::MIN), None, T + 900), (Some(T + 900), None, T + 900), (Some(T + 901), Some("p"), T + 950)] {
            let j = store(tmp.path(), &format!("j{from}{}.db", end_from.unwrap_or(0)));
            j.open_top_holes("srv", &["ch".into()], T, T).unwrap();
            land_desc_rows(&j, "srv", "ch", &[signed(&alice, "p", T + 900), signed(&alice, "q", T + 950)], "us", true, false, end_from, None);
            let hole = j.channel_hole("srv", "ch").expect("the hole stays");
            assert_eq!((hole.below, hole.below_mid.as_deref().filter(|m| !m.is_empty())), (T + 900, mid), "end_from {end_from:?}");
            assert_eq!(j.channel_held_from("srv", "ch"), Some(from), "end_from {end_from:?}");
        }
    }

    /// A short page from a partial holder whose own top lies inside a millisecond: its
    /// bottom row in that millisecond keeps the composite top (rows of it below that row
    /// may still be missing); a page reaching the start puts the top at the edge.
    #[test]
    fn a_short_page_inside_a_millisecond_keeps_the_composite_top() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let alice = kp(11);
        for (held_from, mid) in [(Some(T + 901), Some("q")), (None, None)] {
            let j = store(tmp.path(), &format!("short{}.db", held_from.unwrap_or(0)));
            j.open_top_holes("srv", &["ch".into()], T, T).unwrap();
            let end_from = desc_end_from(None, held_from);
            land_desc_rows(&j, "srv", "ch", &[signed(&alice, "q", T + 900), signed(&alice, "r", T + 950)], "us", true, false, end_from, None);
            let hole = j.channel_hole("srv", "ch").expect("the hole stays");
            assert_eq!((hole.below, hole.below_mid.as_deref().filter(|m| !m.is_empty())), (T + 900, mid), "held_from {held_from:?}");
        }
        assert_eq!(desc_end_from(Some(true), Some(T)), None, "a page with more below says where it is whole from");
    }

    /// A channel the server does not have (an owner may send one) is never landed.
    #[test]
    fn ar39_a_made_up_channel_is_not_known() {
        let state = ServerState::new("srv".into(), "srv".into(), "owner".into());
        let general = state.channels.keys().next().cloned().expect("a founding channel");
        assert!(!channel_known(Some(&state), "ch") && !channel_known(None, &general));
        assert!(channel_known(Some(&state), &general));
    }

    /// K was online for everything up to the clear and lacks nothing, then catches up the
    /// posts after it from the holder that cleared: it keeps serving its whole history to
    /// every asker, exactly as before, and opens no hole.
    #[test]
    fn ar39_a_full_holder_catching_up_from_a_cleared_one_keeps_serving_its_history() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (o, k, base) = (store(tmp.path(), "o.db"), store(tmp.path(), "k.db"), store(tmp.path(), "base.db"));
        for i in 0..100 {
            for s in [&o, &k, &base] {
                post(s, "alice", &format!("h{i}"), T + i * 10);
            }
        }
        o.clear_channel_history(T + 2_000).unwrap();
        let (p1, p2) = (signed(&kp(21), "p1", T + 400_000), signed(&kp(22), "p2", T + 400_100));
        put(&o, &p1);
        put(&o, &p2);
        put(&base, &p1);
        put(&base, &p2);
        let (landed, held) = land_asc(&k, &o);
        assert_eq!((landed.new_count, held), (2, Some(T + 400_000)), "precondition: a partial page");
        assert!(k.channel_hole("srv", "ch").is_none(), "a full holder opened a hole");
        assert_eq!(k.channel_held_from("srv", "ch"), None);
        for partial_ok in [true, false] {
            let (ours, theirs) = (joiner_page(&k, partial_ok), joiner_page(&base, partial_ok));
            assert_eq!(rows_of(&ours).0, 102);
            assert_eq!(serde_json::to_string(&ours).unwrap(), serde_json::to_string(&theirs).unwrap(), "it answers an asker unlike a full holder (partial_ok {partial_ok})");
        }
    }

    const DAY: i64 = 86_400_000;

    fn mids_served(env: &MessageEnvelope) -> Vec<String> {
        let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!("a batch") };
        messages.iter().filter_map(|m| m.mid.clone()).collect()
    }

    fn catch_up_page(asker: &MessageStore, holder: &MessageStore) -> MessageEnvelope {
        let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, partial_ok, until, .. } = channel_sync_request(asker, "srv", "ch", true) else { panic!() };
        build_channel_sync_batch(holder, "srv", "ch", since_timestamp, &sender_timestamps, gap.as_ref(), partial_ok, until, Default::default()).unwrap().0
    }

    /// A device that cleared a channel and was away takes the posts made after its clear
    /// that it missed, older than the first one it then received, and none of what it
    /// cleared is served again.
    #[test]
    fn ar39_a_cleared_device_back_from_away_takes_the_posts_it_missed() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (o, a) = (store(tmp.path(), "o.db"), store(tmp.path(), "a.db"));
        for s in [&o, &a] {
            for i in 0..20 {
                post(s, "alice", &format!("h{i}"), T + i * 1_000);
            }
        }
        a.clear_channel_history(T + DAY).unwrap();
        let missed: Vec<String> = (0..5).flat_map(|i| [format!("m{i}"), format!("b{i}")]).collect();
        for i in 0..5 {
            post(&o, "alice", &format!("m{i}"), T + 3 * DAY + i * 1_000);
            post(&o, "bob", &format!("b{i}"), T + 3 * DAY + 500 + i * 1_000);
        }
        for s in [&o, &a] {
            post(s, "alice", "p", T + 5 * DAY);
            post(s, "bob", "pb", T + 5 * DAY + 1);
        }
        let served = mids_served(&catch_up_page(&a, &o));
        assert!(missed.iter().all(|m| served.contains(m)), "the posts it missed after its clear were not served: {served:?}");
        assert!(!served.iter().any(|m| m.starts_with('h')), "what it cleared was served again: {served:?}");
    }

    /// A device that cleared a channel and holds nothing of it since lands a partial page
    /// and opens no hole: its floor is its line, and its asks count what it cleared.
    #[test]
    fn ar39_a_cleared_device_opens_no_hole() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (o, a) = (store(tmp.path(), "o.db"), store(tmp.path(), "a.db"));
        for s in [&o, &a] {
            post(s, "alice", "old", T);
            s.clear_channel_history(T + 1).unwrap();
        }
        put(&o, &signed(&kp(31), "p1", T + 400_000));
        let (landed, held) = land_asc(&a, &o);
        assert_eq!((landed.new_count, held), (1, Some(T + 400_000)), "precondition: a partial page landed");
        assert!(a.channel_hole("srv", "ch").is_none() && !a.channel_history_begins_later("srv", "ch"), "a cleared device opened a hole");
    }

    /// A cleared device asks exactly as it would have without the clear: its since, sender
    /// marks and gap digest count what it cleared as held, so no ask shows a clear or where
    /// it lies, whether or not it received anything since.
    #[test]
    fn ar39_a_cleared_device_asks_as_it_would_have_without_the_clear() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (a, b) = (store(tmp.path(), "a.db"), store(tmp.path(), "b.db"));
        let floor = T + 20 * DAY;
        for s in [&a, &b] {
            // From before the digest window on, as a history the device holds from its start.
            for i in 0..70 {
                post(s, "alice", &format!("old{i}"), floor - 35 * DAY + i * DAY / 2);
            }
            // On the window's first day, before the window's own start.
            post(s, "alice", "first-day", floor - 30 * DAY - 3_600_000);
            post(s, "carol", "c-old", floor - 40 * 60_000);
            // Within the lookback of the newest row, below where a later ask's digest ends.
            post(s, "erin", "e-near", floor - 25 * 60_000);
            // Within the lookback of the newest row, where the digest of a later ask ends.
            for i in 0..5 {
                post(s, "dave", &format!("near{i}"), floor - i * 60_000);
            }
        }
        a.clear_channel_history(floor + 60_000).unwrap();
        assert_eq!((a.channel_floor("srv", "ch"), a.count_all_channel_messages().unwrap()), (Some(floor), 0), "precondition: a cleared all of it");
        let ask = |s: &MessageStore| serde_json::to_value(channel_sync_request(s, "srv", "ch", true)).unwrap();
        assert_eq!(ask(&a), ask(&b), "a cleared device holding nothing since asks unlike the device it was");
        // A slow clock's post after the clear, stamped below the floor, lands and is named.
        for s in [&a, &b] {
            post(s, "gwen", "slow", floor - 60_000);
        }
        assert_eq!(a.count_all_channel_messages().unwrap(), 1, "precondition: the slow post landed");
        for s in [&a, &b] {
            post(s, "alice", "p1", floor + 10 * 60_000);
            post(s, "bob", "p2", floor + 12 * 60_000);
        }
        assert_eq!(ask(&a), ask(&b), "a cleared device asks unlike the device it was");
        let HavenMessage::ChannelSyncRequest { gap, .. } = channel_sync_request(&a, "srv", "ch", true) else { panic!() };
        assert!(gap.is_some_and(|g| g.until < floor && g.from < floor - 29 * DAY), "the digest does not reach below its first new post");
        let end = || asc_page_end(&[item("erin", floor - DAY), item("erin", floor - DAY + 5)], true).unwrap();
        let next = |s: &MessageStore| serde_json::to_value(channel_next_page_request(s, "srv", "ch", end(), 7, false)).unwrap();
        assert_eq!(next(&a), next(&b), "a cleared device's next page differs from the device it was");
    }

    /// A copy of a cleared device asks for its hole up to its oldest row past the floor,
    /// which is a row it serves, never the floor.
    #[test]
    fn ar39_a_copys_hole_ask_names_a_row_not_the_floor() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let a = store(tmp.path(), "a.db");
        for i in 0..4 {
            post(&a, "alice", &format!("old{i}"), T + 1_000 * (i + 1));
        }
        a.clear_channel_history(T + 900_000).unwrap();
        let floor = a.channel_floor("srv", "ch").unwrap();
        post(&a, "alice", "p1", T + 2_000_000);
        a.scrub_device_secrets().unwrap();
        let top = a.channel_hole("srv", "ch").and_then(|h| h.top()).expect("a hole below a row");
        let HavenMessage::ChannelSyncRequest { until, until_mid, newest_first, sender_timestamps, .. } = channel_desc_request(&a, "srv", "ch", Some(top), 100, 1) else { panic!("a hole ask") };
        assert_eq!(until, Some(T + 2_000_000), "the copy's hole ask names until {until:?}, the floor is {floor}");
        assert!(newest_first && until_mid.is_none() && sender_timestamps.is_empty());
    }

    fn item(sender: &str, ts: i64) -> SyncMessageItem {
        serde_json::from_value(serde_json::json!({ "s": sender, "t": "x", "ts": ts, "mid": format!("m{ts}") })).unwrap()
    }


    /// A page whose transaction could not begin lands nothing (as `dmh_tests` for DMs).
    #[test]
    fn a_page_that_could_not_begin_lands_nothing() {
        use crate::storage::{power_cut::hold_the_write_lock, store_pool::meter::commits_on_this_thread};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let j = store(tmp.path(), "j.db");
        let path = j.db_path().unwrap();
        let state = ServerState::new("srv".into(), "srv".into(), "owner".into());
        let page = || (0..12).map(|i| signed(&kp(11), &format!("m{i:02}"), T + i)).collect::<Vec<_>>();
        let rows = || j.get_channel_messages_since("srv", "ch", i64::MIN, 50).unwrap().len();
        j.conn_execute_for_test("PRAGMA busy_timeout = 100;");
        let before = commits_on_this_thread();
        let busy = hold_the_write_lock(&path, KEY, 250);
        let (landed, landing) = land_rows(&j, Some(&state), "srv", "ch", &mut page(), "us", true);
        busy.join().unwrap();
        assert_eq!((rows(), commits_on_this_thread() - before, landed.new_count, landed.events.len()), (0, 0, 0, 0), "rows, commits, told");
        assert_eq!(landing, Landing::default(), "a page that did not land settled a compare");
        let busy = hold_the_write_lock(&path, KEY, 250);
        let (count, events, bottom, _) = land_desc_rows(&j, "srv", "ch", &page(), "us", true, false, None, None);
        busy.join().unwrap();
        assert_eq!((rows(), commits_on_this_thread() - before, count, events.len(), bottom), (0, 0, 0, 0, None), "rows, commits, told, newest first");
        assert_eq!(land_rows(&j, Some(&state), "srv", "ch", &mut page(), "us", false).0.new_count, 12, "the same page lands once the database is free");
    }
}

#[cfg(test)]
mod roster_ask_tests {
    use super::*;

    /// Lead decision 1: a refused post's roster is asked of a member device of ANOTHER
    /// identity, never the author's own (its master key could mint the roster), never a
    /// stranger or us, once per pace, and never for a non-member or ourselves.
    #[test]
    fn lead_c_a_refused_posts_roster_is_never_asked_of_its_author() {
        let _g = crate::node::resolver::test_lock();
        let (state, _, member) = crate::crdt::verdict::tests::uncounted_member_op();
        let sid = state.server_id.clone();
        let owner = state.anchor_owner().expect("anchored");
        let us = "0-lead-c-local-master";
        crate::node::resolver::seed_self(&member, &["0-lead-c-author-device".to_string()]);
        let room: std::collections::HashSet<String> =
            ["0-lead-c-author-device".to_string(), owner.clone(), "0-lead-c-stranger".into(), us.into()].into();
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let now = std::time::Instant::now();
        let wanted: std::collections::BTreeSet<(String, String)> =
            [(member.clone(), "c".to_string()), (us.to_string(), "c".to_string()), ("0-lead-c-stranger".to_string(), "c".to_string())].into();
        resync.want_post_rosters(&state, &wanted, Some(&room), us, now);
        resync.want_post_rosters(&state, &wanted, Some(&room), us, now);
        let asks = resync.take_roster_asks();
        crate::node::resolver::forget_for_test("0-lead-c-author-device");
        let to: Vec<&str> = asks.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(to, [owner.as_str()], "one member device of another identity, once");
        let HavenMessage::SyncRequest { server_id, x, .. } = &asks[0].1 else { panic!("a sync ask") };
        assert_eq!(server_id, &sid);
        assert_eq!(x.as_ref().map(|x| x.rosters_wanted.clone()), Some(vec![member]));
    }

    /// A mark that arrives over MLS tells the app to read the server again (`ServerUpdated`),
    /// not that a catch-up ended (#137).
    #[tokio::test]
    async fn nsfwch_a_live_mark_over_mls_says_the_server_changed() {
        let (kp, owner, pk) = crate::crdt::testkeys::keys(1);
        let (mut theirs, _) = crate::crdt::server_state::ServerState::found("S".into(), owner.clone(), kp, pk);
        let ours = theirs.clone();
        let (sid, cid) = (theirs.server_id.clone(), theirs.channels.keys().next().unwrap().clone());
        let op = theirs.author_checked(CrdtPayload::ChannelNsfwChanged { channel_id: cid.clone(), nsfw: true }).unwrap();
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let crdt_store = CrdtStore::open(dir.path().join("c.db").to_string_lossy().to_string(), "ab".repeat(32)).expect("store");
        let mut states: ServerStates = HashMap::from([(sid.clone(), ours)]);
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(64);
        handle_envelope_crdt_op(
            &mut states, &mut resync, &crate::crdt::testkeys::keys(40).0, &event_tx, sid.clone(), serde_json::to_string(&op).unwrap(),
            &crdt_store, &owner, &HashMap::new(), "us",
        )
        .await;
        assert!(states[&sid].is_channel_nsfw(&cid));
        assert!(matches!(event_rx.try_recv(), Ok(NetworkEvent::ServerUpdated { server_id }) if server_id == sid));
        // The other block, for the Olm twin and the catch-up, names the mark too.
        let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
        let arm = &swarm[swarm.find("                CrdtPayload::ChannelNsfwChanged { .. } => {").expect("swarm.rs names the mark")..];
        assert!(arm[..arm.find("\n                }\n").expect("the arm ends")].contains("NetworkEvent::ServerUpdated"));
    }

    /// The AFK voice room (#109) too, and it lands on the op's own word.
    #[tokio::test]
    async fn afkroom_a_live_word_over_mls_says_the_server_changed() {
        let (kp, owner, pk) = crate::crdt::testkeys::keys(1);
        let (mut theirs, _) = crate::crdt::server_state::ServerState::found("S".into(), owner.clone(), kp, pk);
        let sid = theirs.server_id.clone();
        let made = CrdtPayload::ChannelAdded { channel_id: "v1".into(), name: "v1".into(), category: None, channel_type: "voice".into() };
        assert!(theirs.author_checked(made).is_some(), "precondition: the room is there");
        let ours = theirs.clone();
        let op = theirs.author_checked(CrdtPayload::VoiceAfkChanged { channel_id: "v1".into(), minutes: 5 }).unwrap();
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let crdt_store = CrdtStore::open(dir.path().join("c.db").to_string_lossy().to_string(), "ab".repeat(32)).expect("store");
        let mut states: ServerStates = HashMap::from([(sid.clone(), ours)]);
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(64);
        handle_envelope_crdt_op(
            &mut states, &mut resync, &crate::crdt::testkeys::keys(40).0, &event_tx, sid.clone(), serde_json::to_string(&op).unwrap(),
            &crdt_store, &owner, &HashMap::new(), "us",
        )
        .await;
        assert_eq!(states[&sid].afk_voice(), Some(("v1".to_string(), 5)));
        assert!(matches!(event_rx.try_recv(), Ok(NetworkEvent::ServerUpdated { server_id }) if server_id == sid));
        let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
        let arm = &swarm[swarm.find("                CrdtPayload::VoiceAfkChanged { .. } => {").expect("swarm.rs names the AFK room")..];
        assert!(arm[..arm.find("\n                }\n").expect("the arm ends")].contains("NetworkEvent::ServerUpdated"));
    }

    /// A live MLS op whose device the view does not count asks its carrier and one other
    /// member device for its author's roster (section 9, "Fetch on Uncounted"), once.
    #[tokio::test]
    async fn an_uncounted_live_op_asks_its_carrier_and_another_member_for_the_roster() {
        let (state, nick, member) = crate::crdt::verdict::tests::uncounted_member_op();
        let sid = state.server_id.clone();
        let owner = state.anchor_owner().expect("anchored");
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let crdt_store = CrdtStore::open(dir.path().join("c.db").to_string_lossy().to_string(), "ab".repeat(32)).expect("store");
        let mut states: ServerStates = HashMap::from([(sid.clone(), state)]);
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(64);
        let carrier = "uncounted-carrier-device".to_string();
        let room: HashMap<String, std::collections::HashSet<String>> =
            HashMap::from([(sid.clone(), [carrier.clone(), owner.clone(), "0-stranger-device".into(), "0-uncounted-local-master".into()].into())]);
        let json = serde_json::to_string(&nick).unwrap();
        for _ in 0..2 {
            handle_envelope_crdt_op(
                &mut states, &mut resync, &crate::crdt::testkeys::keys(40).0, &event_tx, sid.clone(), json.clone(),
                &crdt_store, &carrier, &room, "0-uncounted-local-master",
            )
            .await;
        }
        let asks = resync.take_roster_asks();
        let to: Vec<&str> = asks.iter().map(|(d, _)| d.as_str()).collect();
        assert_eq!(to, [carrier.as_str(), owner.as_str()], "the carrier and one member device (never a stranger or us), once per ten minutes");
        for (_, ask) in &asks {
            let HavenMessage::SyncRequest { server_id, x, .. } = ask else { panic!("a sync ask") };
            assert_eq!(server_id, &sid);
            assert_eq!(x.as_ref().map(|x| x.rosters_wanted.clone()), Some(vec![member.clone()]));
        }
    }
}

// t1-history-sync
#[cfg(test)]
mod t1 {
    use super::*;
    use crate::storage::MessageStore;

    const T: i64 = 1_000_000_000_000;
    /// The relay's maxPayloadLength; an Olm answer is base64 of the JSON.
    const RELAY_FRAME: usize = 64 * 1024 * 1024;

    fn open() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).unwrap()
    }

    fn post(store: &MessageStore, sender: &str, mid: &str, ts: i64) {
        store.insert_channel_message("srv", "ch", sender, mid, false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    }

    fn desc(limit: Option<u16>) -> PageShape {
        PageShape { newest_first: true, limit, ..PageShape::default() }
    }

    struct Got {
        ts: Vec<i64>,
        mids: Vec<String>,
        has_more: Option<bool>,
        held_from: Option<i64>,
        newest_first: bool,
        total: u32,
        wire: usize,
    }

    impl Got {
        /// The cursor of the page below this one: its oldest row.
        fn below(&self) -> (Option<i64>, Option<String>) {
            (self.ts.first().copied(), self.mids.first().cloned())
        }
    }

    fn page(store: &MessageStore, since: i64, until: Option<i64>, shape: PageShape) -> Got {
        let (env, count) = build_channel_sync_batch(store, "srv", "ch", since, &HashMap::new(), None, true, until, shape).unwrap();
        let wire = serde_json::to_string(&env).unwrap().len();
        let MessageEnvelope::ChannelSyncBatch { messages, has_more, held_from, newest_first, total, .. } = env else { panic!("a batch") };
        assert_eq!(count, messages.len());
        Got {
            ts: messages.iter().map(|m| m.ts).collect(),
            mids: messages.iter().filter_map(|m| m.mid.clone()).collect(),
            has_more,
            held_from,
            newest_first,
            total,
            wire,
        }
    }

    /// One newest-first page below the cursor (`until`, `until_mid`).
    fn below(store: &MessageStore, cursor: (Option<i64>, Option<String>), limit: u16) -> Got {
        page(store, -1, cursor.0, PageShape { until_mid: cursor.1, ..desc(Some(limit)) })
    }

    /// Walk a channel newest-first to its start, by each page's cursor; every page fits
    /// one relay frame. The served (ts, mid) pairs, newest page first.
    fn walk(store: &MessageStore, limit: u16) -> Vec<(i64, String)> {
        let mut cursor = (None, None);
        let mut seen = Vec::new();
        for _ in 0..10_000 {
            let got = below(store, cursor.clone(), limit);
            assert!(got.wire <= SYNC_PAGE_WIRE_BYTES && got.wire * 4 / 3 <= RELAY_FRAME / 2, "a page of {} JSON bytes", got.wire);
            assert!(got.ts.windows(2).all(|w| w[0] <= w[1]), "oldest first inside the page");
            let mut rows: Vec<(i64, String)> = got.ts.iter().copied().zip(got.mids.iter().cloned()).collect();
            rows.reverse();
            seen.extend(rows);
            if got.has_more != Some(true) {
                return seen;
            }
            assert!(!got.ts.is_empty(), "a page with more to come and no row below {cursor:?}");
            cursor = got.below();
        }
        panic!("the walk never ended");
    }

    /// A newest-first ask gets the stretch's newest rows, oldest first inside the page, and
    /// walks down page by page to the stretch's start, which says so with neither flag.
    #[test]
    fn desc_pages_walk_down_from_the_newest_row() {
        let s = open();
        for i in 0..500 {
            post(&s, &format!("a{}", i % 7), &format!("m{i:03}"), T + i);
        }
        let top = page(&s, -1, None, desc(Some(100)));
        assert_eq!(top.ts, (T + 400..T + 500).collect::<Vec<_>>());
        assert_eq!((top.has_more, top.held_from, top.newest_first, top.total), (Some(true), None, true, 100));
        let next = below(&s, top.below(), 100);
        assert_eq!(next.ts, (T + 300..T + 400).collect::<Vec<_>>());
        let last = page(&s, -1, Some(T + 100), desc(Some(100)));
        assert_eq!(last.ts, (T..T + 100).collect::<Vec<_>>());
        assert_eq!((last.has_more, last.held_from), (None, None), "the channel's start");
        let stretch = page(&s, T + 49, Some(T + 100), desc(Some(100)));
        assert_eq!(stretch.ts, (T + 50..T + 100).collect::<Vec<_>>());
        assert_eq!((stretch.has_more, stretch.held_from), (None, None), "the stretch's start");
        // Ascending asks are answered exactly as before.
        let asc = page(&s, -1, None, PageShape::default());
        assert_eq!(asc.ts, (T..T + 200).collect::<Vec<_>>());
        assert!(!asc.newest_first);
    }

    /// Finding 1: a page may end inside one crowded millisecond, and the next page, below
    /// its (timestamp, message id) cursor, takes the rest of that millisecond: every row
    /// once, none skipped, at any limit.
    #[test]
    fn desc_page_walks_one_crowded_millisecond_by_its_cursor() {
        let s = open();
        for i in 0..10 {
            post(&s, "al", &format!("old{i}"), T + i);
        }
        for i in 0..300 {
            post(&s, &format!("a{}", i % 5), &format!("tie{i:03}"), T + 100);
        }
        for i in 0..15 {
            post(&s, "al", &format!("new{i:02}"), T + 200 + i);
        }
        let mut all: Vec<(i64, String)> = Vec::new();
        for i in 0..10 {
            all.push((T + i, format!("old{i}")));
        }
        for i in 0..300 {
            all.push((T + 100, format!("tie{i:03}")));
        }
        for i in 0..15 {
            all.push((T + 200 + i, format!("new{i:02}")));
        }
        all.sort();
        all.reverse();
        for limit in [20, 37, 100, 200] {
            assert_eq!(walk(&s, limit), all, "limit {limit}");
        }
        // The page that ends inside the millisecond says more follows, and a cursor at its
        // last row starts the next page right below that row.
        let top = below(&s, (None, None), 20);
        assert_eq!(top.ts.iter().filter(|t| **t == T + 100).count(), 5, "the page ends at its limit, inside the millisecond");
        assert_eq!(top.has_more, Some(true));
        let next = below(&s, top.below(), 20);
        assert_eq!(next.mids.last().map(String::as_str), Some("tie294"));
        // A cursor naming the timestamp alone is strictly below it, as before.
        let ts_only = below(&s, (Some(T + 100), None), 20);
        assert_eq!(ts_only.ts, (T..T + 10).collect::<Vec<_>>());
        // The empty id is the lowest of its millisecond: nothing at it is skipped.
        assert_eq!(below(&s, (Some(T + 100), Some(String::new())), 20).ts, ts_only.ts);
    }

    /// A cursor that names no message id gets no page; the empty id and ids of the shape
    /// the signing checks allow are answered.
    #[test]
    fn a_malformed_cursor_gets_no_page() {
        let s = open();
        post(&s, "al", "m1", T);
        for bad in ["a:b", "with space", &"x".repeat(65), "é"] {
            let shape = PageShape { until_mid: Some(bad.to_string()), ..desc(Some(20)) };
            assert!(build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, Some(T + 1), shape).is_err(), "{bad:?} was answered");
        }
        for good in ["", "m1", "0123-abcd_EF"] {
            let shape = PageShape { until_mid: Some(good.to_string()), ..desc(Some(20)) };
            assert!(build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, Some(T + 1), shape).is_ok(), "{good:?} was refused");
        }
        // An ascending ask never reads the cursor.
        let shape = PageShape { until_mid: Some("a:b".to_string()), ..PageShape::default() };
        assert!(build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, None, shape).is_ok());
    }

    /// Hidden rows ride a newest-first page as on every member page (HOL-SEC-194).
    #[test]
    fn desc_page_carries_deleted_rows() {
        let s = open();
        for i in 0..30 {
            post(&s, "al", &format!("m{i:02}"), T + i);
        }
        s.set_channel_message_hidden("m29", T + 100).unwrap();
        let got = page(&s, -1, None, desc(Some(20)));
        assert!(got.mids.contains(&"m29".to_string()), "a deleted row was left out");
    }

    #[test]
    fn desc_limit_is_clamped() {
        let s = open();
        for i in 0..300 {
            post(&s, "al", &format!("m{i:03}"), T + i);
        }
        for (limit, rows) in [(Some(1), 20), (Some(19), 20), (Some(20), 20), (Some(100), 100), (Some(200), 200), (Some(201), 200), (Some(u16::MAX), 200), (None, 200)] {
            assert_eq!(page(&s, -1, None, desc(limit)).ts.len(), rows, "limit {limit:?}");
        }
        assert_eq!(PageShape { limit: Some(20), ..PageShape::default() }.rows(), CHANNEL_PAGE_ROWS, "ascending pages stay whole");
    }

    /// Finding 4: the de-dup key describes the page that will be served, so equivalent
    /// asks share one and different pages never do.
    #[test]
    fn ask_key_hashes_the_effective_shape() {
        let marks = HashMap::from([("a".to_string(), 1)]);
        let other = HashMap::from([("b".to_string(), 9)]);
        let gap = GapDigest { rows_from: None, from: 1, until: 2, days: Vec::new() };
        let key = |since: i64, m: &HashMap<String, i64>, g: Option<&GapDigest>, until: Option<i64>, shape: PageShape| channel_sync_ask_key(since, m, g, until, &shape);
        let cur = |mid: &str| PageShape { until_mid: Some(mid.to_string()), ..desc(Some(100)) };
        let asc = PageShape::default();
        // Equivalent newest-first asks: the limit as clamped, marks and gap unread.
        assert_eq!(key(0, &marks, None, None, desc(Some(1))), key(0, &marks, None, None, desc(Some(20))));
        assert_eq!(key(0, &marks, None, None, desc(Some(500))), key(0, &marks, None, None, desc(None)));
        assert_eq!(key(0, &marks, None, Some(9), cur("m1")), key(0, &other, Some(&gap), Some(9), cur("m1")));
        assert_eq!(key(4, &marks, None, None, PageShape { from_row: Some(3), ..desc(None) }), key(4, &marks, None, None, desc(None)), "from_row below since changes nothing");
        assert_eq!(key(0, &marks, None, None, cur("m1")), key(0, &marks, None, None, desc(Some(100))), "a cursor id without until is no cursor");
        // Equivalent ascending asks: the limit and cursor id unread.
        assert_eq!(key(0, &marks, None, None, PageShape { limit: Some(30), until_mid: Some("x".into()), ..asc.clone() }), key(0, &marks, None, None, asc.clone()));
        // Different pages.
        let pages = [
            key(0, &marks, None, None, asc.clone()),
            key(0, &marks, None, None, desc(None)),
            key(0, &marks, None, None, desc(Some(100))),
            key(0, &marks, None, Some(9), desc(Some(100))),
            key(0, &marks, None, Some(9), cur("m1")),
            key(0, &marks, None, Some(9), cur("m2")),
            key(0, &marks, None, Some(10), cur("m1")),
            key(5, &marks, None, None, desc(None)),
            key(0, &marks, None, None, PageShape { from_row: Some(7), ..desc(None) }),
            key(0, &marks, None, None, PageShape { from_row: Some(7), ..asc.clone() }),
            key(0, &other, None, None, asc.clone()),
            key(0, &marks, Some(&gap), None, asc.clone()),
            key(0, &marks, None, Some(9), asc.clone()),
            key(1, &marks, None, None, asc.clone()),
        ];
        for (i, a) in pages.iter().enumerate() {
            for (j, b) in pages.iter().enumerate().skip(i + 1) {
                assert_ne!(a, b, "asks {i} and {j} de-dup against each other");
            }
        }
    }

    /// An ascending catch-up naming one sender gets no row below `from_row` of any sender,
    /// the unnamed ones included, where without it the unnamed one is served in full.
    #[test]
    fn from_row_bounds_unnamed_senders() {
        let s = open();
        for i in 0..10 {
            post(&s, "named", &format!("n{i}"), T + i);
            post(&s, "unnamed", &format!("u{i}"), T + i);
        }
        let ask = |marks: &HashMap<String, i64>, since: i64, from_row: Option<i64>| {
            let shape = PageShape { from_row, ..PageShape::default() };
            let (env, _) = build_channel_sync_batch(&s, "srv", "ch", since, marks, None, true, None, shape).unwrap();
            let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!() };
            messages.into_iter().map(|m| (m.s, m.ts)).collect::<Vec<_>>()
        };
        let named_low = HashMap::from([("named".to_string(), T + 5)]);
        assert!(ask(&named_low, T + 5, None).contains(&("unnamed".into(), T)), "precondition: today an unnamed sender is served in full");
        let bounded = ask(&named_low, T + 5, Some(T + 7));
        assert!(!bounded.is_empty());
        assert!(bounded.iter().all(|(_, ts)| *ts >= T + 7), "a row below from_row: {bounded:?}");
        assert!(bounded.iter().any(|(s, _)| s == "unnamed"), "the unnamed sender is still served from it");
        // A sender named below it, and an ask naming none, are bounded alike.
        let named_lower = HashMap::from([("named".to_string(), T)]);
        assert!(ask(&named_lower, T, Some(T + 7)).iter().all(|(_, ts)| *ts >= T + 7));
        assert!(ask(&HashMap::new(), -1, Some(T + 7)).iter().all(|(_, ts)| *ts >= T + 7));
        // On a newest-first ask it bounds the stretch's start.
        let got = page(&s, -1, None, PageShape { from_row: Some(T + 7), ..desc(Some(100)) });
        assert_eq!(got.ts.iter().min(), Some(&(T + 7)));
        assert_eq!(got.has_more, None);
    }

    fn card(bytes: usize) -> String {
        serde_json::json!({ "url": "https://example.com", "thumb_webp_b64": "A".repeat(bytes) }).to_string()
    }

    /// The preview budget cuts a newest-first page at its OLDEST end, so the page stays a
    /// contiguous top slice; the cut may land inside a millisecond, and the next page below
    /// the cursor takes the rest of it.
    #[test]
    fn preview_budget_cuts_a_desc_page_at_its_bottom() {
        let s = open();
        // Two rows per millisecond, each with a 40 KB card: 2 MiB lets about 52 through.
        let mut all = Vec::new();
        for i in 0..150 {
            let (mid, ts) = (format!("m{i:03}"), T + i / 2);
            post(&s, "al", &mid, ts);
            s.update_channel_link_preview(&mid, &card(40 * 1024)).unwrap();
            all.push((ts, mid));
        }
        let got = page(&s, -1, None, desc(Some(200)));
        assert_eq!(got.has_more, Some(true), "a cut page says more follows");
        assert_eq!(got.held_from, None);
        assert!(got.ts.len() < 150 && got.ts.len() >= 50, "{} rows", got.ts.len());
        assert_eq!(*got.ts.last().unwrap(), T + 74, "the newest row was cut");
        let mut top: Vec<(i64, String)> = all.clone();
        top.sort();
        assert_eq!(got.mids, top[150 - got.mids.len()..].iter().map(|(_, m)| m.clone()).collect::<Vec<_>>(), "not a contiguous top slice");
        all.sort();
        all.reverse();
        assert_eq!(walk(&s, 200), all, "the walk lost or repeated a row at a seam");
        // An ascending page still keeps its oldest rows.
        let asc = page(&s, -1, None, PageShape::default());
        assert_eq!(asc.ts[0], T);
        assert_eq!(asc.has_more, Some(true));
    }

    /// A partial holder (a clear's floor, a hole, both) serves a newest-first ask only down
    /// to its X and says so on the page that reached it, never on a page with more below.
    #[test]
    fn desc_page_from_a_partial_holder_stops_at_x() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        // Floor: held rows up to T + 990 and cleared them, then the newer rows arrived.
        let cleared = MessageStore::open(tmp.path().join("cleared.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        for i in 0..100 {
            post(&cleared, &format!("a{}", i % 3), &format!("m{i:03}"), T + i * 10);
        }
        cleared.clear_channel_history(T + 995).unwrap();
        for i in 0..300 {
            post(&cleared, &format!("a{}", i % 3), &format!("m{i:03}"), T + i * 10);
        }
        assert_eq!(cleared.channel_held_from("srv", "ch"), Some(T + 1_000), "precondition: X past the floor");
        // Hole: a holder vouching only from T + 1500 on, though it also holds older rows.
        let holed = MessageStore::open(tmp.path().join("holed.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        for i in 0..300 {
            post(&holed, &format!("a{}", i % 3), &format!("m{i:03}"), T + i * 10);
        }
        holed.conn_for_test().execute("INSERT INTO channel_sync_holes (server_id, channel_id, below, all_from) VALUES ('srv', 'ch', ?1, 0)", [T + 1_500]).unwrap();
        for (store, x) in [(&cleared, cleared.channel_held_from("srv", "ch").unwrap()), (&holed, T + 1_500)] {
            assert_eq!(store.channel_held_from("srv", "ch"), Some(x));
            let mut cursor = (None, None);
            let mut seen = Vec::new();
            loop {
                let got = below(store, cursor.clone(), 40);
                assert!(got.ts.iter().all(|t| *t >= x), "a row below X {x}");
                seen.extend(got.ts.clone());
                if got.has_more == Some(true) {
                    assert_eq!(got.held_from, None, "held_from on a page with more below");
                    cursor = got.below();
                    continue;
                }
                assert_eq!(got.held_from, Some(x), "the page reaching X must say so");
                break;
            }
            seen.sort();
            assert_eq!(seen, (0..300).map(|i| T + i * 10).filter(|t| *t >= x).collect::<Vec<_>>());
            // A stretch wholly above X is a full answer; one wholly below it says X at once.
            let above = page(store, x + 100, None, desc(Some(200)));
            assert_eq!((above.has_more, above.held_from), (None, None));
            let below_x = page(store, -1, Some(x), desc(Some(200)));
            assert_eq!((below_x.ts.len(), below_x.has_more, below_x.held_from), (0, None, Some(x)));
        }
        // Holding nothing of the channel at or past the mark: no rows, X = i64::MAX.
        let empty = MessageStore::open(tmp.path().join("e.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        empty.conn_for_test().execute("INSERT INTO channel_sync_holes (server_id, channel_id, below, all_from) VALUES ('srv', 'ch', ?1, 0)", [T]).unwrap();
        let none = page(&empty, -1, None, desc(None));
        assert_eq!((none.ts.len(), none.has_more, none.held_from), (0, None, Some(i64::MAX)));
    }

    /// A newest-first page is answered by the new branch, never as an ascending page that
    /// happens to name the same stretch; the wire keeps old asks byte-identical.
    #[test]
    fn newest_first_fields_ride_only_when_set() {
        let s = open();
        let ask = channel_sync_request(&s, "srv", "ch", true);
        let wire = serde_json::to_string(&ask).unwrap();
        for field in ["newest_first", "\"limit\"", "from_row", "until_mid"] {
            assert!(!wire.contains(field), "{field} on an ascending ask: {wire}");
        }
        let HavenMessage::ChannelSyncRequest { newest_first, limit, from_row, until_mid, .. } = serde_json::from_str(&wire).unwrap() else { panic!() };
        assert_eq!((newest_first, limit, from_row, until_mid), (false, None, None, None));
        let desc_wire = r#"{"type":"ch_sync_req","server_id":"srv","channel_id":"ch","since_timestamp":-1,"until":9,"newest_first":true,"limit":100,"from_row":7,"until_mid":"m1"}"#;
        let HavenMessage::ChannelSyncRequest { newest_first, limit, from_row, until_mid, .. } = serde_json::from_str(desc_wire).unwrap() else { panic!() };
        assert_eq!((newest_first, limit, from_row, until_mid.as_deref()), (true, Some(100), Some(7), Some("m1")));
        let (env, _) = build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, None, PageShape::default()).unwrap();
        assert!(!serde_json::to_string(&env).unwrap().contains("newest_first"));
        let (env, _) = build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, None, desc(None)).unwrap();
        assert!(serde_json::to_string(&env).unwrap().contains("\"newest_first\":true"));
    }

    /// One landing site: the Olm arm hands every page to `receive_channel_page`, which
    /// judges it by the ask it names; a page over MLS lands nothing (N2).
    #[test]
    fn channel_pages_land_only_through_the_asked_set() {
        let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
        let olm = swarm.find("Ok(MessageEnvelope::ChannelSyncBatch {").expect("the Olm arm");
        let olm_end = olm + swarm[olm..].find("Ok(MessageEnvelope::DirectMessage").expect("the next arm");
        assert!(swarm[olm..olm_end].contains("receive_channel_page("), "the Olm arm lands pages its own way");
        let mls = swarm.find(" MessageEnvelope::ChannelSyncBatch { .. } => {").expect("the MLS arm");
        let mls_end = mls + swarm[mls..].find("\n                            }\n").expect("its end");
        let mls_arm = &swarm[mls..mls_end];
        assert!(!mls_arm.contains("ingest") && !mls_arm.contains("land") && !mls_arm.contains("receive_channel_page("), "the MLS arm lands pages");
        assert_eq!(swarm.matches("receive_channel_page(").count(), 1, "a second landing site");
        let me = include_str!("sync_handler.rs").replace("\r\n", "\n");
        let body = &me[me.find("pub(crate) fn receive_channel_page(").expect("the receiver")..];
        let body = &body[..body.find("\n}\n").expect("its end")];
        for gate in ["page_sender_allowed(", "channel_known(", "asks.take(", "legacy_014::take(", "page_fits_ask(", "backfill_filter(", "land_rows("] {
            assert!(body.contains(gate), "receive_channel_page skips {gate}");
        }
        let asc = &me[me.find("fn land_rows(").expect("the ascending landing")..];
        assert!(asc[..asc.find("\n}\n").unwrap()].contains("backfill_filter("), "ascending pages skip the author filter");
        let gate = &me[me.find("pub(crate) fn page_sender_allowed(").expect("the gate")..];
        let gate = &gate[..gate.find("\n}\n").unwrap()];
        assert!(gate.contains("sync_partner(") && gate.contains("!super::resolver::is_bare_master("), "the sender gate lost a check");
    }

    fn react(store: &MessageStore, mid: &str, n: usize, sig_bytes: usize) {
        let sig = "s".repeat(sig_bytes);
        store.begin_transaction().unwrap();
        for i in 0..n {
            store
                .conn_for_test()
                .execute(
                    "INSERT INTO message_reactions (message_id, emoji, peer_id, added_at, signature, public_key) VALUES (?1, ?2, ?3, ?4, ?5, 'pk')",
                    rusqlite::params![mid, format!("e{i}"), format!("p{i:06}"), T + i as i64, sig],
                )
                .unwrap();
        }
        store.commit_transaction().unwrap();
    }

    /// Finding 2 (HOL-SEC-240): reactions count toward a page's wire size, so a page of
    /// heavily reacted rows is cut to one frame, and the walk below it serves every row.
    #[test]
    fn reactions_count_toward_the_wire_budget() {
        let s = open();
        let mut all = Vec::new();
        for i in 0..40 {
            let mid = format!("m{i:02}");
            post(&s, "al", &mid, T + i);
            react(&s, &mid, 100, 10_000);
            all.push((T + i, mid));
        }
        let got = page(&s, -1, None, desc(Some(200)));
        assert!(got.wire <= SYNC_PAGE_WIRE_BYTES, "a page of {} JSON bytes", got.wire);
        assert!(got.ts.len() < 40, "the page was not cut: {} rows", got.ts.len());
        assert_eq!(got.has_more, Some(true));
        all.reverse();
        assert_eq!(walk(&s, 200), all);
        // The same on an ascending page.
        let asc = page(&s, -1, None, PageShape::default());
        assert!(asc.wire <= SYNC_PAGE_WIRE_BYTES && asc.ts.len() < 40 && asc.has_more == Some(true), "{} bytes", asc.wire);
    }

    /// A row too big for any page by itself (its reactions alone pass the budget) rides
    /// alone with the reactions that fit, and the walk goes on below it.
    #[test]
    fn t1f_a_row_past_the_page_budget_rides_alone() {
        let s = open();
        post(&s, "al", "older", T - 1);
        post(&s, "al", "flooded", T);
        react(&s, "flooded", 3_000, 10_000);
        let got = page(&s, -1, None, desc(Some(200)));
        assert_eq!(got.mids, vec!["flooded".to_string()]);
        assert_eq!(got.has_more, Some(true));
        assert!(got.wire <= SYNC_PAGE_WIRE_BYTES, "a page of {} JSON bytes", got.wire);
        let (env, _) = build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, None, desc(Some(200))).unwrap();
        let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!() };
        let kept = messages[0].reactions.len();
        assert!(kept > 1_000 && kept < 3_000, "{kept} reactions rode");
        let next = below(&s, got.below(), 200);
        assert_eq!((next.mids, next.has_more), (vec!["older".to_string()], None));
        // Ascending: the row still rides, so the page is never empty.
        let asc = page(&s, T - 1, None, PageShape::default());
        assert_eq!(asc.mids, vec!["flooded".to_string()]);
        assert!(asc.wire <= SYNC_PAGE_WIRE_BYTES);
    }

    /// Finding 2 for DM pages: a page of rows at the body cap in control characters is cut
    /// to the wire budget, keeps its oldest rows, and says more follows.
    #[test]
    fn a_dm_page_fits_the_wire_budget() {
        let s = open();
        let text = "\u{1}".repeat(crate::node::crypto_handler::MAX_MESSAGE_BYTES);
        s.begin_transaction().unwrap();
        for i in 0..200 {
            s.insert("bob", &text, true, T + i, None, None, Some(&format!("d{i:03}")), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        s.commit_transaction().unwrap();
        let rows = s.get_dm_messages_since("bob", 0, 200).unwrap();
        assert_eq!(rows.len(), 200);
        let SyncPage { items, truncated } = dm_sync_items(&s, &rows, "");
        let wire = serde_json::to_string(&MessageEnvelope::DmSyncBatch { messages: items.clone(), has_more: Some(true), changes_seen: None, gap_seen: None, ask: None, newest_first: false, held_from: None, total: None }).unwrap().len();
        assert!(truncated, "a {wire}-byte page was not cut");
        assert!(wire <= SYNC_PAGE_WIRE_BYTES, "a DM page of {wire} JSON bytes");
        assert_eq!(items[0].ts, T, "the oldest rows are kept");
        assert!(items.windows(2).all(|w| w[1].ts == w[0].ts + 1), "not a contiguous slice");
    }

    /// The cut counts each item's commas and the envelope around the items: a page cut
    /// to a budget a hair over its items still fits once wrapped.
    #[test]
    fn fit_page_counts_the_envelope_and_commas() {
        let item = |i: i64| SyncMessageItem { s: "al".into(), t: "x".repeat(3_000), ts: T + i, mid: Some(format!("m{i}")), ..serde_json::from_str(r#"{"s":"","t":"","ts":0}"#).unwrap() };
        let items: Vec<SyncMessageItem> = (0..10).map(item).collect();
        let lens: Vec<usize> = items.iter().map(json_len).collect();
        assert_eq!(lens[0], serde_json::to_string(&items[0]).unwrap().len(), "json_len counts the serialized bytes");
        // Room for three items with their commas, but not for the envelope too.
        let budget = lens[..3].iter().sum::<usize>() + 3 + 64;
        let mut cut = items.clone();
        assert!(fit_page(&mut cut, budget, false));
        let env = MessageEnvelope::ChannelSyncBatch { sid: "srv".into(), cid: "ch".into(), messages: cut.clone(), total: 0, has_more: Some(true), target: None, held_from: None, newest_first: false, ask: None, gap_seen: None, changes_seen: None, };
        assert!(serde_json::to_string(&env).unwrap().len() <= budget, "{} items do not fit {budget} bytes once wrapped", cut.len());
        // With the envelope's room the commas still count: ten items need ten of them.
        let exact = PAGE_ENVELOPE_SLACK + lens.iter().sum::<usize>() + lens.len();
        let mut all = items.clone();
        assert!(!fit_page(&mut all, exact, false), "a page that fits was cut");
        let mut short = items.clone();
        assert!(fit_page(&mut short, exact - 1, false), "the commas were not counted");
        assert_eq!(short.len(), 9);
        let mut newest = items.clone();
        assert!(fit_page(&mut newest, exact - 1, true));
        assert_eq!(newest.first().map(|m| m.ts), Some(T + 1), "keep_newest drops the oldest");
    }

    /// The swarm arms use the page packers: every DM page goes through `dm_sync_items`;
    /// the responder passes the ask's cursor id into the shape.
    #[test]
    fn the_swarm_arms_cut_every_page() {
        let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
        // Every DM page (since, gap, change; friend and sibling) is packed by `dm_sync_items_for`
        // for the asking device, so a card carries its blob ref only where `serve_for` admits it.
        let dm = include_str!("dm_sync.rs");
        // Seven: the four of 0.15, the two newest-first pages (0.15.1), packed by
        // `dm_history::desc_page`, and a sibling's storage-node ref page (0.16).
        assert_eq!(dm.matches("MessageEnvelope::DmSyncBatch {").count() + dm.matches("MessageEnvelope::DmSiblingSyncBatch {").count(), 7, "a DM page built outside the packers");
        assert!(dm.matches("super::sync_handler::dm_sync_items_for(store, ").count() >= 3, "a DM page skips the wire cut");
        assert!(!dm.contains("super::sync_handler::dm_sync_items(store, "), "a DM page packed without its asker");
        // Every packer names the asking device, so `serve_for` judges each page's refs for it.
        assert_eq!(
            dm.matches("super::sync_handler::dm_sync_items_for(store, ").count(),
            dm.matches("local_master, Some(asker));").count(),
            "a DM page packed for no device",
        );
        assert!(
            include_str!("dm_history.rs").contains("super::sync_handler::dm_sync_items_for(store, &read.rows, local_master, Some(asker))"),
            "a newest-first DM page skips the wire cut or is packed for no device",
        );
        assert!(!swarm.contains("MessageEnvelope::DmSyncBatch { messages:"), "swarm.rs builds a DM page itself");
        assert!(swarm.contains("let shape = super::sync_handler::PageShape { newest_first, limit, from_row, until_mid, after_mid, ask, gap_after: gap_after.map(|c| *c), changes: changes.map(|c| *c), changes_after: changes_after.map(|c| *c), changes_refused: false, mids };"), "the cursor id never reaches the responder");
    }
}

// t1 hostile review (B/t1-review): the findings' proofs, adapted to the composite cursor.
#[cfg(test)]
mod t1rev {
    use super::*;
    use crate::storage::MessageStore;

    const T: i64 = 1_000_000_000_000;
    /// The relay's maxPayloadLength; an Olm answer is base64 of the JSON, so the JSON
    /// must stay under three quarters of it before any seal overhead.
    const RELAY_FRAME: usize = 64 * 1024 * 1024;

    fn open() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).unwrap()
    }

    fn post(store: &MessageStore, mid: &str, text: &str, ts: i64) {
        store.insert_channel_message("srv", "ch", "al", text, false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    }

    fn desc(limit: u16, until_mid: Option<String>) -> PageShape {
        PageShape { newest_first: true, limit: Some(limit), until_mid, ..PageShape::default() }
    }

    /// Walk newest-first by each page's (timestamp, message id) cursor; every page must fit
    /// one relay frame. The mids served, newest first.
    fn walk(s: &MessageStore, limit: u16) -> Vec<String> {
        let (mut until, mut until_mid) = (None, None);
        let mut seen = Vec::new();
        for _ in 0..1_000 {
            let (env, _) = build_channel_sync_batch(s, "srv", "ch", -1, &HashMap::new(), None, true, until, desc(limit, until_mid.clone())).unwrap();
            let wire = serde_json::to_string(&env).unwrap().len();
            assert!(wire * 4 / 3 < RELAY_FRAME, "a newest-first page of {wire} JSON bytes (about {} base64) passes the relay's 64 MiB frame", wire * 4 / 3);
            let MessageEnvelope::ChannelSyncBatch { messages, has_more, .. } = env else { panic!() };
            seen.extend(messages.iter().rev().filter_map(|m| m.mid.clone()));
            if has_more != Some(true) {
                return seen;
            }
            let Some(bottom) = messages.first() else {
                panic!("Stuck below {until:?}/{until_mid:?}: no rows and more to come");
            };
            (until, until_mid) = (Some(bottom.ts), bottom.mid.clone());
        }
        panic!("the walk never ended");
    }

    /// Every newest-first page fits one relay frame once serialized, even when one
    /// millisecond holds rows whose text escapes to six bytes a character.
    #[test]
    fn t1rev_a_closed_millisecond_page_fits_one_relay_frame() {
        let s = open();
        s.begin_transaction().unwrap();
        post(&s, "top", "x", T + 1);
        let text = "\u{1}".repeat(crate::node::crypto_handler::MAX_MESSAGE_BYTES);
        for i in 0..200 {
            post(&s, &format!("tie{i:04}"), &text, T);
        }
        s.commit_transaction().unwrap();
        let seen = walk(&s, 200);
        assert_eq!(seen.len(), 201, "the walk lost or repeated a row");
        assert_eq!(seen[0], "top");
    }

    /// Pre-existing, for comparison: an ascending page of 200 rows at the body cap.
    #[test]
    fn t1rev_preexisting_an_ascending_page_fits_one_relay_frame() {
        let s = open();
        s.begin_transaction().unwrap();
        let text = "\u{1}".repeat(crate::node::crypto_handler::MAX_MESSAGE_BYTES);
        for i in 0..200 {
            post(&s, &format!("m{i:03}"), &text, T + i);
        }
        s.commit_transaction().unwrap();
        let (env, count) = build_channel_sync_batch(&s, "srv", "ch", -1, &HashMap::new(), None, true, None, PageShape::default()).unwrap();
        assert!(count > 0 && count < 200, "{count} rows");
        let wire = serde_json::to_string(&env).unwrap().len();
        assert!(wire * 4 / 3 < RELAY_FRAME, "an ascending page of {wire} JSON bytes passes the relay's 64 MiB frame");
        let MessageEnvelope::ChannelSyncBatch { has_more, .. } = env else { panic!() };
        assert_eq!(has_more, Some(true), "a cut page must say more follows");
    }

    /// One member's 260 posts stamped at one past millisecond (about 17 MB) must not make
    /// every holder's history below it unreachable to a newest-first walk.
    #[test]
    fn t1rev_one_heavy_millisecond_never_hides_the_history_below_it() {
        let s = open();
        s.begin_transaction().unwrap();
        for i in 0..10 {
            post(&s, &format!("old{i}"), "old", T + i);
        }
        let text = "a".repeat(crate::node::crypto_handler::MAX_MESSAGE_BYTES);
        for i in 0..260 {
            post(&s, &format!("heavy{i:03}"), &text, T + 1_000);
        }
        for i in 0..5 {
            post(&s, &format!("new{i}"), "new", T + 2_000 + i);
        }
        s.commit_transaction().unwrap();
        let seen = walk(&s, 100);
        assert!(seen.contains(&"old0".to_string()), "the walk never reached the oldest row");
        assert_eq!(seen.len(), 275);
    }
}

// w1 review: a synced item names the held post only if its v4 fields match too.
#[cfg(test)]
mod w1_review_tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::{sign_message_versioned, verify_message_signature_v2, SignedExtras};
    use crate::node::signed_ext::SignedExt;
    use crate::storage::messages::RowV4;

    fn row_verifies(store: &crate::storage::MessageStore, signer: &str, mid: &str) -> bool {
        let r = store.get_channel_message_sig_row(mid).unwrap();
        let x = SignedExtras {
            mid: Some(mid), reply_to: r.reply_to_mid.as_deref(), file_id: r.file_id.as_deref(), order_us: r.order_us,
            lp_digest: None, album: r.album_id.as_deref(), blob_pin: r.blob_pin.as_deref(), ext: r.ext.as_ref(),
        };
        verify_message_signature_v2(signer, r.signature.as_deref(), r.public_key.as_deref(), "ch", "srv:ch",
            r.edited_at.unwrap_or(r.timestamp), &x, &r.text, &mut PkCache::new())
    }

    /// The held row carries pin P (or map M); a synced edit of the same mid whose
    /// signature binds a different pin (or map) is another version of the post and
    /// must be refused, as `item_matches_row` refuses one with another file or album.
    #[test]
    fn w1_review_a_synced_edit_with_another_pin_or_map_is_not_the_held_post() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(tmp.path().join("m.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let k = NativeKeypair::from_secret_bytes(&[77; 32]);
        let a = k.peer_id();
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        let fid = "f1".repeat(32);
        let (pin, other_pin) = ("ab".repeat(32), "cd".repeat(32));
        let (map, other_map) = (SignedExt::from_pairs([("k", "v")]), SignedExt::from_pairs([("k", "w")]));
        let ts = 1_000i64;
        for (mid, held, item) in [
            ("w1r-pin", (Some(pin.as_str()), None), (Some(other_pin.as_str()), None)),
            ("w1r-map", (None, Some(&map)), (None, Some(&other_map))),
        ] {
            let text = format!("[file:{fid}]");
            let x = SignedExtras { mid: Some(mid), file_id: Some(&fid), order_us: Some(ts * 1000), blob_pin: held.0, ext: held.1, ..Default::default() };
            let (sig, spk) = sign_message_versioned(&k, &pk, "ch", "srv:ch", &a, ts, &x, &text);
            store.insert_channel_message("srv", "ch", &a, &text, false, ts, sig.as_deref(), spk.as_deref(), Some(mid), None, Some(&fid), Some(ts * 1000), None, RowV4::of(&x)).unwrap();
            assert!(row_verifies(&store, &a, mid), "precondition: the held v4 row verifies");

            let y = SignedExtras { blob_pin: item.0, ext: item.1, ..x };
            let (esig, epk) = sign_message_versioned(&k, &pk, "ch", "srv:ch", &a, 2_000, &y, "edited");
            let synced = SyncMessageItem {
                s: a.clone(), t: "edited".into(), ts, sig: esig, pk: epk, mid: Some(mid.into()), edited_at: Some(2_000),
                reply_to: None, file_id: Some(fid.clone()), file_meta: None, hidden_at: None, hidden_sig: None, hidden_pk: None,
                order_us: Some(ts * 1000), lp_digest: None, album: None, lp: None, dev: None, reactions: Vec::new(), hidden_dev: None,
                lp_dev: None, blob_pin: item.0.map(|p| Box::new(p.to_owned())), msg_ext: item.1.map(|m| Box::new(m.clone())), unreacts: Vec::new(), };
            let (_, _, accepted) = ingest_synced_channel_item_judged(&store, "srv", "ch", &synced, "someone-else", &mut PkCache::new());
            assert!(row_verifies(&store, &a, mid), "{mid}: the held row must still verify under its own fields");
            assert!(!accepted, "{mid}: an item binding other v4 fields is another version of the post");
        }
        crate::node::resolver::clear_all();
    }
}

// w1 fix round: a row stores no empty pin.
#[cfg(test)]
mod w1_fix_tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};

    /// A synced item whose wire pin is "" verifies as v2 (an empty pin is absent) and
    /// lands as a row holding no pin, as every other insert stores it.
    #[test]
    fn w1_an_empty_pin_is_stored_as_none() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(tmp.path().join("m.db").to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let k = NativeKeypair::from_secret_bytes(&[78; 32]);
        let a = k.peer_id();
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        let x = SignedExtras { mid: Some("w1-empty"), order_us: Some(1_000_000), blob_pin: Some(""), ..Default::default() };
        assert_eq!(crate::node::crypto_handler::signature_version(&x), 2, "an empty pin is absent");
        let (sig, spk) = sign_message_versioned(&k, &pk, "ch", "srv:ch", &a, 1_000, &x, "hi");
        let item = SyncMessageItem {
            s: a.clone(), t: "hi".into(), ts: 1_000, sig, pk: spk, mid: Some("w1-empty".into()), edited_at: None,
            reply_to: None, file_id: None, file_meta: None, hidden_at: None, hidden_sig: None, hidden_pk: None,
            order_us: Some(1_000_000), lp_digest: None, album: None, lp: None, dev: None, reactions: Vec::new(), hidden_dev: None,
            lp_dev: None, blob_pin: Some(Box::new(String::new())), msg_ext: None, unreacts: Vec::new(), };
        let (inserted, _, accepted) = ingest_synced_channel_item_judged(&store, "srv", "ch", &item, "someone-else", &mut PkCache::new());
        assert!(accepted && inserted == 1, "the v2 item lands");
        assert_eq!(store.get_channel_message_sig_row("w1-empty").unwrap().blob_pin, None, "no empty pin is stored");
        crate::node::resolver::clear_all();
    }
}

// e15-w1-merge: the page cut counts the v4 fields W1 added to every item.
#[cfg(test)]
mod w1m_tests {
    use super::*;
    use crate::node::signed_ext::{SignedExt, MAX_EXT_ENTRIES, MAX_EXT_VALUE};

    fn ext() -> Box<SignedExt> {
        Box::new(SignedExt::from_pairs((0..MAX_EXT_ENTRIES).map(|i| (format!("k{i:02}"), "v".repeat(MAX_EXT_VALUE)))))
    }

    /// A budget that holds three bare items holds fewer once each carries a pin and a
    /// full map: the cut measures what goes on the wire, not the text alone.
    #[test]
    fn w1m_fit_page_counts_the_pin_and_the_map() {
        let bare = |i: i64| SyncMessageItem { s: "al".into(), t: "x".repeat(3_000), ts: i, mid: Some(format!("m{i}")), ..serde_json::from_str(r#"{"s":"","t":"","ts":0}"#).unwrap() };
        let budget = PAGE_ENVELOPE_SLACK + (0..3).map(|i| json_len(&bare(i)) + 1).sum::<usize>();
        let mut plain: Vec<SyncMessageItem> = (0..10).map(bare).collect();
        assert!(fit_page(&mut plain, budget, false));
        assert_eq!(plain.len(), 3);
        let mut v4: Vec<SyncMessageItem> = (0..10)
            .map(|i| SyncMessageItem { blob_pin: Some(Box::new("ab".repeat(32))), msg_ext: Some(ext()), ..bare(i) })
            .collect();
        assert!(fit_page(&mut v4, budget, false));
        assert!(v4.len() < 3, "{} v4 items kept in a budget for three bare ones", v4.len());
        assert!(PAGE_ENVELOPE_SLACK + v4.iter().map(|m| json_len(m) + 1).sum::<usize>() <= budget || v4.len() == 1);

        let dm = |i: i64| DmSyncItem { t: "x".repeat(3_000), ts: i, mid: Some(format!("d{i}")), ..serde_json::from_str(r#"{"t":"","ts":0,"mine":false}"#).unwrap() };
        let budget = PAGE_ENVELOPE_SLACK + (0..3).map(|i| json_len(&dm(i)) + 1).sum::<usize>();
        let mut v4: Vec<DmSyncItem> = (0..10)
            .map(|i| DmSyncItem { blob_pin: Some(Box::new("ab".repeat(32))), msg_ext: Some(ext()), ..dm(i) })
            .collect();
        assert!(fit_page(&mut v4, budget, false));
        assert!(v4.len() < 3, "{} v4 DM items kept in a budget for three bare ones", v4.len());
    }
}

// e15-sec242: a copy of a held message names the whole row and the date its signature covers.
#[cfg(test)]
mod sec242_tests {
    use super::*;
    use crate::storage::MessageStore;

    const T: i64 = 1_000_000_000_000;

    fn author(seed: u8) -> (crate::identity::native_identity::NativeKeypair, String) {
        use base64::Engine as _;
        let k = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[seed; 32]);
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        (k, pk)
    }

    /// `k`'s channel post `mid` at `ts` as its holder serves it: edited at `edited_at`
    /// when given, carrying the card its signature binds.
    fn item(k: &crate::identity::native_identity::NativeKeypair, pk: &str, mid: &str, ts: i64, edited_at: Option<i64>, text: &str, lp: Option<&crate::node::LinkPreviewRef>) -> SyncMessageItem {
        let digest = lp.map(crate::node::crypto_handler::link_preview_digest);
        let x = crate::node::crypto_handler::SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), lp_digest: digest.as_deref(), ..Default::default() };
        let (sig, pk) = crate::node::crypto_handler::sign_message_versioned(k, pk, "ch", "srv:ch", &k.peer_id(), edited_at.unwrap_or(ts), &x, text);
        let mut it: SyncMessageItem = serde_json::from_value(serde_json::json!({ "s": k.peer_id(), "t": text, "ts": ts, "mid": mid, "order_us": ts * 1000 })).unwrap();
        (it.sig, it.pk, it.edited_at, it.lp) = (sig, pk, edited_at, lp.map(|c| Box::new(c.clone())));
        it
    }

    fn verifies(row: &crate::storage::messages::MessageSigRow, mid: &str, signer: &str) -> bool {
        let lp = row.link_preview.as_ref().map(crate::node::crypto_handler::link_preview_digest);
        let x = crate::node::crypto_handler::SignedExtras {
            mid: Some(mid), reply_to: row.reply_to_mid.as_deref(), file_id: row.file_id.as_deref(), order_us: row.order_us,
            lp_digest: lp.as_deref(), album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
        };
        crate::node::crypto_handler::verify_message_signature_v2(signer, row.signature.as_deref(), row.public_key.as_deref(), "ch", "srv:ch",
            row.edited_at.unwrap_or(row.timestamp), &x, &row.text, &mut PkCache::new())
    }

    fn card(title: &str) -> crate::node::LinkPreviewRef {
        serde_json::from_value(serde_json::json!({ "url": "https://example.com/c", "title": title, "domain": "example.com" })).unwrap()
    }

    /// A held channel post and its honest copies meet when one end stores an empty
    /// reply, file or album slot and the other none, as the signature reads them.
    #[test]
    fn legacy_channel_rows_meet_their_honest_copies() {
        let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let fid = "f1".repeat(32);
        for mid in ["blank-row", "none-row"] {
            s.insert_channel_message("srv", "ch", "al", mid, false, T, None, None, Some(mid), None, None, Some(T * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        s.conn_for_test().execute("UPDATE channel_messages SET reply_to_mid = '', file_id = '', album_id = '' WHERE message_id = 'blank-row'", []).unwrap();
        let copy = |mid: &str, blank: bool| -> SyncMessageItem {
            let slot = if blank { serde_json::json!("") } else { serde_json::Value::Null };
            serde_json::from_value(serde_json::json!({ "s": "al", "t": mid, "ts": T, "mid": mid, "order_us": T * 1000, "reply_to": slot, "file_id": slot, "album": slot })).unwrap()
        };
        let row = |mid: &str| s.get_channel_message_sig_row(mid).unwrap();
        assert!(item_matches_row(&copy("blank-row", false), &row("blank-row")), "a row's \"\" slots meet a copy's none");
        assert!(item_matches_row(&copy("none-row", true), &row("none-row")), "a row's none meets a copy's \"\"");
        assert!(item_matches_row(&copy("none-row", false), &row("none-row")));
        let mut filed = copy("blank-row", false);
        filed.file_id = Some(fid);
        assert!(!item_matches_row(&filed, &row("blank-row")), "a real slot still differs");
    }

    /// A synced card lands only when the date its signature covers is the date the
    /// held post verifies under, proof or none: a stale copy of an edited post never
    /// moves its signature onto it, and a copy naming another edit date with the same
    /// words leaves the post as it was. The author's card over the edit's date lands.
    #[test]
    fn sec242_a_synced_channel_card_signed_over_another_date_never_lands() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let (k, pk) = author(248);
        let a = k.peer_id();
        let mut cache = PkCache::new();
        let ingest = |m: &SyncMessageItem, cache: &mut PkCache| ingest_synced_channel_item(&s, "srv", "ch", m, "us", cache);
        ingest(&item(&k, &pk, "cc", T, None, "words", None), &mut cache);
        ingest(&item(&k, &pk, "cc", T, Some(T + 10), "edited", None), &mut cache);
        let held = s.get_channel_message_sig_row("cc").unwrap();
        assert_eq!((held.text.as_str(), held.edited_at), ("edited", Some(T + 10)));
        assert!(verifies(&held, "cc", &a), "precondition");

        for (what, edited_at) in [("the post's date", None), ("another edit date", Some(T + 20))] {
            ingest(&item(&k, &pk, "cc", T, edited_at, "edited", Some(&card(what))), &mut cache);
            let row = s.get_channel_message_sig_row("cc").unwrap();
            assert_eq!((row.link_preview.as_ref(), row.edited_at, &row.signature), (None, Some(T + 10), &held.signature), "a card signed over {what} moved onto the post");
            assert!(verifies(&row, "cc", &a), "{what}: the post still verifies");
        }

        let honest = card("honest");
        ingest(&item(&k, &pk, "cc", T, Some(T + 10), "edited", Some(&honest)), &mut cache);
        let row = s.get_channel_message_sig_row("cc").unwrap();
        assert_eq!(row.link_preview.as_ref(), Some(&honest), "the author's card over the edit's date lands");
        assert!(verifies(&row, "cc", &a));
        crate::node::resolver::clear_all();
    }

    /// A post stored under its author's device id takes a verified copy's sender and
    /// signature only when the copy is the version it holds: a stale copy of an
    /// edited post never moves the post's signature onto the edit.
    #[test]
    fn sec242_a_wedged_row_repair_takes_only_its_own_version() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let (k, pk) = author(249);
        let a = k.peer_id();
        let mut cache = PkCache::new();
        let post = item(&k, &pk, "wd-edited", T, None, "words", None);
        let edit = item(&k, &pk, "wd-edited", T, Some(T + 10), "edited", None);
        let plain = item(&k, &pk, "wd-plain", T + 1, None, "plain", None);
        for m in [&post, &plain] {
            s.insert_channel_message("srv", "ch", "a-device", &m.t, false, m.ts, m.sig.as_deref(), m.pk.as_deref(), m.mid.as_deref(), None, None, m.order_us, None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        assert_eq!(s.edit_channel_message("wd-edited", "edited", T + 10, edit.sig.as_deref(), edit.pk.as_deref(), None, crate::storage::messages::StampLimit::stored_now()), Ok(true));

        ingest_synced_channel_item(&s, "srv", "ch", &post, "us", &mut cache);
        let row = s.get_channel_message_sig_row("wd-edited").unwrap();
        assert_eq!(row.signature, edit.sig, "a stale copy's signature moved onto the edited post");
        assert!(verifies(&row, "wd-edited", &a));

        ingest_synced_channel_item(&s, "srv", "ch", &plain, "us", &mut cache);
        assert_eq!(s.get_channel_message_sender("wd-plain").as_deref(), Some(a.as_str()), "the copy of the version it holds repairs the sender");
        assert!(verifies(&s.get_channel_message_sig_row("wd-plain").unwrap(), "wd-plain", &a));
        crate::node::resolver::clear_all();
    }

    /// A signed channel post keeps exactly the ordering stamp its signature binds: one
    /// signed without a stamp is stored without one, so it verifies and re-serves as
    /// signed. An unsigned post still takes the ordering default.
    #[test]
    fn a_signed_stampless_channel_post_keeps_its_stamp_absent() {
        let s = MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let (k, pk) = author(250);
        let a = k.peer_id();
        let x = crate::node::crypto_handler::SignedExtras { mid: Some("ns-post"), ..Default::default() };
        let (sig, spk) = crate::node::crypto_handler::sign_message_versioned(&k, &pk, "ch", "srv:ch", &a, T, &x, "words");
        s.insert_channel_message("srv", "ch", &a, "words", false, T, sig.as_deref(), spk.as_deref(), Some("ns-post"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        let row = s.get_channel_message_sig_row("ns-post").unwrap();
        assert_eq!(row.order_us, None, "a stamp-less signed post kept a stamp it never signed");
        assert!(verifies(&row, "ns-post", &a), "the stamp-less signed post verifies");

        s.insert_channel_message("srv", "ch", &a, "unsigned", false, T + 1, None, None, Some("ns-unsigned"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert_eq!(s.get_channel_message_sig_row("ns-unsigned").unwrap().order_us, Some((T + 1) * 1000), "an unsigned post keeps the ordering default");
    }
}

#[cfg(test)]
mod t2 {
    use super::*;
    use crate::crdt::server_state::ServerState;
    use crate::node::channel_asks::{DescKind, Shape};
    use crate::node::resolver;
    use crate::storage::MessageStore;

    fn open() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
    }

    fn post(store: &MessageStore, mid: &str, ts: i64) {
        store.insert_channel_message("srv", "ch", "alice", "x", false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    }

    fn keyset_ask(store: &MessageStore, after: (i64, &str), nonce: u64) -> HavenMessage {
        channel_next_page_request(store, "srv", "ch", (after.0, after.1.to_string()), nonce, false)
    }

    fn page(env: &MessageEnvelope) -> (Vec<String>, Option<bool>, Option<i64>, Option<u64>) {
        let MessageEnvelope::ChannelSyncBatch { messages, has_more, held_from, ask, .. } = env else { panic!("a batch") };
        (messages.iter().filter_map(|m| m.mid.clone()).collect(), *has_more, *held_from, *ask)
    }

    fn item(ts: i64, mid: &str) -> SyncMessageItem {
        serde_json::from_value(serde_json::json!({ "s": "a", "t": "x", "ts": ts, "mid": mid })).unwrap()
    }

    /// 300 rows in one millisecond: the keyset walk serves each exactly once and ends.
    #[test]
    fn asc_keyset_walks_a_crowded_millisecond() {
        let s = open();
        for i in 0..300 {
            post(&s, &format!("m{i:03}"), 5_000);
        }
        let holder = open();
        for i in 0..300 {
            post(&holder, &format!("m{i:03}"), 5_000);
        }
        let mut seen = Vec::new();
        let mut env = answer_request(&holder, &channel_sync_request(&open(), "srv", "ch", true));
        loop {
            let (mids, more, _, _) = page(&env);
            seen.extend(mids.clone());
            if more != Some(true) {
                break;
            }
            let end = asc_page_end(&match &env { MessageEnvelope::ChannelSyncBatch { messages, .. } => messages.clone(), _ => unreachable!() }, true).unwrap();
            env = answer_request(&holder, &keyset_ask(&s, (end.0, &end.1), 1));
            assert!(seen.len() <= 300, "the walk re-served rows");
        }
        seen.sort();
        seen.dedup();
        assert_eq!(seen.len(), 300, "rows of a crowded millisecond were lost");
    }

    /// A keyset page serves strictly after its cursor, never below `from_row` nor below
    /// where the holder vouches from.
    #[test]
    fn asc_keyset_respects_x_and_from_row() {
        let holder = open();
        for (i, ts) in [100, 200, 200, 300, 400].into_iter().enumerate() {
            post(&holder, &format!("m{i}"), ts);
        }
        let ask = |after: (i64, &str), from_row: Option<i64>| {
            let mut msg = keyset_ask(&open(), after, 9);
            if let HavenMessage::ChannelSyncRequest { from_row: f, .. } = &mut msg {
                *f = from_row;
            }
            page(&answer_request(&holder, &msg)).0
        };
        assert_eq!(ask((200, "m1"), None), vec!["m2", "m3", "m4"], "strictly after (200, m1)");
        assert_eq!(ask((0, ""), Some(300)), vec!["m3", "m4"], "below from_row");
        holder.open_top_holes("srv", &["ch".into()], 0, 0).unwrap();
        holder.note_top_page("srv", "ch", true, false, Some((300, "m3"))).unwrap();
        assert_eq!(holder.channel_held_from("srv", "ch"), Some(400));
        let (mids, _, held, _) = page(&answer_request(&holder, &keyset_ask(&open(), (0, ""), 9)));
        assert_eq!((mids, held), (vec!["m4".to_string()], Some(400)), "a holder lacking older rows served past where it vouches");
    }

    /// N4: a keyset cursor never rides a newest-first or bounded ask, and names a message
    /// id or nothing; such asks get no page.
    #[test]
    fn after_mid_with_newest_first_or_until_or_a_bad_id_gets_no_page() {
        let holder = open();
        post(&holder, "m1", 100);
        let shape = |after: &str, newest_first: bool| PageShape { newest_first, limit: Some(50), after_mid: Some(after.into()), ..PageShape::default() };
        let build = |shape: PageShape, until: Option<i64>| build_channel_sync_batch(&holder, "srv", "ch", 0, &HashMap::new(), None, true, until, shape);
        assert!(build(shape("m1", true), None).is_err(), "newest_first with a keyset cursor");
        assert!(build(shape("m1", false), Some(500)).is_err(), "until with a keyset cursor");
        assert!(build(shape("not an id!", false), None).is_err(), "a malformed cursor id");
        assert!(build(shape(&"x".repeat(65), false), None).is_err(), "an oversized cursor id");
        assert!(build(shape("m0", false), None).is_ok());
    }

    #[test]
    fn the_page_echoes_the_ask_nonce_and_the_key_ignores_it() {
        let holder = open();
        post(&holder, "m1", 100);
        for msg in [
            with_ask(channel_sync_request(&open(), "srv", "ch", true), 77),
            channel_desc_request(&holder, "srv", "ch", None, 50, 77),
            keyset_ask(&open(), (0, ""), 77),
        ] {
            assert_eq!(page(&answer_request(&holder, &msg)).3, Some(77), "a page lost its ask's nonce");
        }
        assert_eq!(page(&answer_request(&holder, &channel_sync_request(&open(), "srv", "ch", true))).3, None);
        let key = |after: Option<&str>, ask: Option<u64>| {
            let shape = PageShape { after_mid: after.map(str::to_string), ask, ..PageShape::default() };
            channel_sync_ask_key(5, &HashMap::new(), None, None, &shape)
        };
        assert_ne!(key(Some("a"), None), key(Some("b"), None), "two keyset pages de-duped as one");
        assert_eq!(key(Some("a"), Some(1)), key(Some("a"), Some(2)), "a re-ask's nonce defeats the de-dup");
    }

    /// N4: a keyset page cut by the wire budget says more follows.
    #[test]
    fn keyset_cut_says_more() {
        let holder = open();
        let big = "y".repeat(SYNC_PAGE_WIRE_BYTES / 8);
        for i in 0..20 {
            holder.insert_channel_message("srv", "ch", "alice", &big, false, 100 + i, None, None, Some(&format!("m{i:02}")), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        let (mids, more, _, _) = page(&answer_request(&holder, &keyset_ask(&open(), (0, ""), 1)));
        assert!(mids.len() < 20 && more == Some(true), "a cut keyset page said it was the last ({} rows)", mids.len());
    }

    /// Every served item lies inside its ask: past an ascending cursor and `from_row`,
    /// strictly below a descending cursor, and keyed by an id where the shape needs one.
    #[test]
    fn page_fits_ask_per_shape() {
        let asc = |after: Option<(i64, &str)>, from_row: Option<i64>| Shape::Asc { after: after.map(|(t, m)| (t, m.to_string())), from_row, walk: false };
        let desc = |below: Option<(i64, &str)>| Shape::Desc { below: below.map(|(t, m)| (t, m.to_string())), kind: DescKind::Fill, contiguous: true, held_nothing: false, held_oldest: None, limit: 100 };
        assert!(page_fits_ask(&asc(None, None), &[item(1, "a")], None));
        assert!(page_fits_ask(&asc(Some((5, "b")), None), &[item(5, "c"), item(6, "a")], None));
        assert!(!page_fits_ask(&asc(Some((5, "b")), None), &[item(5, "b")], None), "the cursor row itself");
        assert!(!page_fits_ask(&asc(Some((5, "b")), None), &[item(5, "a")], None), "below the cursor in its millisecond");
        assert!(!page_fits_ask(&asc(None, Some(10)), &[item(9, "z")], None), "below from_row");
        let mut unkeyed = item(6, "a");
        unkeyed.mid = None;
        assert!(!page_fits_ask(&asc(Some((5, "b")), None), std::slice::from_ref(&unkeyed), None), "an id-less row past a keyset cursor");
        assert!(page_fits_ask(&desc(Some((5, "b"))), &[item(5, "a"), item(4, "z")], None));
        assert!(!page_fits_ask(&desc(Some((5, "b"))), &[item(5, "b")], None), "the descending cursor row");
        assert!(!page_fits_ask(&desc(Some((5, "b"))), &[item(6, "a")], None), "above the descending cursor");
        assert!(!page_fits_ask(&desc(None), &[unkeyed], None), "an id-less row on a descending page");
    }

    /// Q1: 0.14.x reads every 0.15 ask and page (it ignores fields it does not know), and
    /// 0.15 reads 0.14's: the structs below are 0.14.x's shapes, frozen.
    #[test]
    fn frozen_014_shapes_read_every_new_request_and_batch() {
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct OldRequest {
            server_id: String,
            channel_id: String,
            since_timestamp: i64,
            #[serde(default)]
            sender_timestamps: HashMap<String, i64>,
            #[serde(default)]
            gap: Option<GapDigest>,
            #[serde(default)]
            partial_ok: bool,
            #[serde(default)]
            until: Option<i64>,
        }
        #[derive(serde::Deserialize)]
        #[allow(dead_code)]
        struct OldBatch {
            sid: String,
            cid: String,
            messages: Vec<serde_json::Value>,
            #[serde(default)]
            total: u32,
            #[serde(default)]
            has_more: Option<bool>,
            #[serde(default)]
            held_from: Option<i64>,
        }
        let holder = open();
        post(&holder, "m1", 100);
        let asks = [
            with_ask(channel_sync_request(&holder, "srv", "ch", true), 3),
            channel_desc_request(&holder, "srv", "ch", Some((200, Some("m9".into()))), 100, 4),
            keyset_ask(&holder, (50, "m0"), 5),
        ];
        for msg in &asks {
            let json = serde_json::to_value(msg).unwrap();
            let old: OldRequest = serde_json::from_value(json.clone()).expect("0.14 reads a 0.15 ask");
            assert_eq!((old.server_id.as_str(), old.channel_id.as_str()), ("srv", "ch"));
            let env = answer_request(&holder, msg);
            let old: OldBatch = serde_json::from_value(serde_json::to_value(&env).unwrap()).expect("0.14 reads a 0.15 page");
            assert_eq!(old.sid, "srv");
        }
        // 0.14's own ask and page parse here with every new field at its default.
        let old_ask = r#"{"type":"ch_sync_req","server_id":"srv","channel_id":"ch","since_timestamp":0,"partial_ok":true}"#;
        let HavenMessage::ChannelSyncRequest { after_mid, ask, newest_first, .. } = serde_json::from_str(old_ask).unwrap() else { panic!() };
        assert_eq!((after_mid, ask, newest_first), (None, None, false));
        let old_page = r#"{"t":"ch_sync","sid":"srv","cid":"ch","messages":[],"total":0}"#;
        let MessageEnvelope::ChannelSyncBatch { ask, .. } = serde_json::from_str(old_page).unwrap() else { panic!() };
        assert_eq!(ask, None);
        // An ask without a nonce, or a cursor, never carries the field on the wire.
        let plain = serde_json::to_string(&channel_sync_request(&holder, "srv", "ch", true)).unwrap();
        assert!(!plain.contains("\"ask\"") && !plain.contains("after_mid"), "{plain}");
    }

    fn server_with_member() -> (ServerState, String, String) {
        use crate::crdt::operations::{CrdtPayload, JoinAsk};
        use crate::crdt::testkeys::keys;
        let (kp, owner, pk) = keys(1);
        let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
        let sid = state.server_id.clone();
        let member = keys(2).1;
        let ask = JoinAsk::sign(&sid, 1, &keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
        (state, owner, member)
    }

    /// HOL-SEC-243: a key one roster removed while another member's roster still counts
    /// it resolves to that member again; its sync pages must still land nowhere.
    #[test]
    fn pre_channel_backfill_gate_refuses_a_key_another_roster_removed() {
        let _g = resolver::test_lock();
        let (state, _owner, member) = server_with_member();
        let general = format!("{}-general", &state.server_id[..8]);
        let device = "t2-hs243-device".to_string();
        resolver::update_many(&member, [device.as_str()]);
        resolver::mark_revoked_by("t2-hs243-remover", std::slice::from_ref(&device));
        // The counting roster's next fold links it again.
        resolver::update_many(&member, [device.as_str()]);
        assert!(resolver::is_revoked(&device) && resolver::resolve(&device) == member, "precondition");
        let allowed = super::page_sender_allowed(Some(&state), &device, &general);
        resolver::unmark_revoked(std::slice::from_ref(&device));
        resolver::forget(&device);
        assert!(!allowed, "a page from a removed key landed");
    }

    /// Session A's conditions on the two `went_away` lines: only in the `SessionLost`
    /// arm, never on `Suspended` (it keeps everything) nor a resumed session's gap; neither
    /// can send (no sender reaches them), so reconnect work stays outside the arm.
    #[test]
    fn session_lost_forgets_sync_gating_state_and_nothing_else_does() {
        let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
        let arm = |name: &str| {
            let at = swarm.find(&format!("                    WsEvent::{name} ")).expect("the arm");
            let rest = &swarm[at + 30..];
            rest[..rest.find("WsEvent::").unwrap_or(rest.len())].to_string()
        };
        let lost = arm("SessionLost");
        assert!(lost.contains("sync_coordinator.went_away();") && lost.contains("channel_asks.went_away("), "SessionLost forgets the dead session's sync gating");
        let calls = |text: &str| text.contains("sync_coordinator.went_away") || text.contains("channel_asks.went_away");
        assert!(!calls(&arm("Suspended")), "a suspended session lost its sync gating");
        assert!(!calls(&arm("Resumed")), "a resumed session lost its sync gating");
        let me = include_str!("sync_handler.rs").replace("\r\n", "\n");
        let gap = &me[me.find("pub(crate) async fn repair_after_gap(").expect("the gap repair")..];
        assert!(!gap[..gap.find("\n}\n").unwrap()].contains("sync_coordinator.went_away"), "the gap repair forgets sync gating");
        let asks = include_str!("channel_asks.rs");
        assert!(asks.contains("pub(crate) fn went_away(&mut self, now: Instant) {"), "ChannelAsks::went_away takes a sender");
        let types = include_str!("types.rs").replace("\r\n", "\n");
        assert!(types.contains("pub(crate) fn went_away(&mut self) {\n        self.pending.clear();\n    }"), "SyncCoordinator::went_away does more than forget");
    }

    /// A channel taken from the top catches up only once its tail was answered (a claim,
    /// or nobody whole to ask), and then asks only from its eager hole's mark (what came
    /// since the join), never the walk from the start; a hole the tail lowered catches up
    /// as any partial holder does.
    #[test]
    fn an_eager_hole_catches_up_only_after_its_tail_and_only_since_the_join() {
        use super::super::channel_asks::ChannelAsks;
        let s = open();
        assert_eq!(s.open_top_holes("srv", &["ch".into()], 1_000, 1_000).unwrap(), vec!["ch".to_string()]);
        let mut asks = ChannelAsks::with_seed(3);
        assert!(!catch_up_wanted(&s, &asks, "srv", "ch"), "a catch-up raced the tail");
        asks.claim("srv", "ch", "m1", None, None, std::time::Instant::now());
        assert!(catch_up_wanted(&s, &asks, "srv", "ch"), "a pending claim kept the posts since the join away");
        let mut nobody = ChannelAsks::with_seed(4);
        nobody.history.settle("srv", "ch", Some(7));
        assert!(catch_up_wanted(&s, &nobody, "srv", "ch"), "a tail with nobody whole kept the posts since the join away");
        let HavenMessage::ChannelSyncRequest { from_row, .. } = channel_sync_request(&s, "srv", "ch", true) else { panic!() };
        assert_eq!(from_row, Some(1_000), "an eager hole holding nothing asked from the channel's start");
        let mut sink = ChannelAsks::with_seed(5);
        catch_since_join(&mut sink, &s, "srv", "ch");
        let now = std::time::Instant::now();
        let ready = |_: &str| true;
        let no = |_: &str, _: &str| false;
        let sig = |_: &str| 0u64;
        let wanted = sink.history.tick(&super::super::history_fill::Tick {
            now, mobile: false, backgrounded: false, ready: &ready, on_screen: &no, catch_in_flight: &no,
            fill_in_flight: &no, tail_in_flight: &no, claim_pending: &no, holders_sig: &sig,
        });
        assert!(wanted.iter().any(|a| a.want == super::super::history_fill::Want::CatchBut(Vec::new())), "a tail that ended with nobody owed no catch-up: {wanted:?}");
    }

    /// "Creator counts" reads the creator from the folded state alone (no page field
    /// names one): the author of the add that made the channel, the owner for the #general
    /// a founding seeds, nobody for a channel we hold no add of, and nobody once that
    /// identity is no longer a member.
    #[test]
    fn the_channel_creator_comes_from_the_folded_state_and_must_still_be_a_member() {
        use crate::crdt::operations::CrdtPayload;
        let (mut state, owner, member) = server_with_member();
        let general = format!("{}-general", &state.server_id[..8]);
        assert_eq!(super::channel_creator(&state, &general), Some(owner.clone()), "the founder made #general");
        let mut add = state.create_op(CrdtPayload::ChannelAdded { channel_id: "made".into(), name: "made".into(), category: None, channel_type: String::new() });
        add.author = member.clone();
        state.apply_op(&add).unwrap();
        assert_eq!(super::channel_creator(&state, "made"), Some(member.clone()));
        assert_eq!(super::channel_creator(&state, "unknown"), None, "a channel we hold no add of has a creator");
        // Removed and made again: the creator is whoever made it as it stands.
        let mut first = state.create_op(CrdtPayload::ChannelAdded { channel_id: "again".into(), name: "again".into(), category: None, channel_type: String::new() });
        first.author = member.clone();
        state.apply_op(&first).unwrap();
        let removed = state.create_op(CrdtPayload::ChannelRemoved { channel_id: "again".into() });
        state.apply_op(&removed).unwrap();
        let again = state.create_op(CrdtPayload::ChannelAdded { channel_id: "again".into(), name: "again".into(), category: None, channel_type: String::new() });
        assert_eq!(again.author, owner, "precondition: the owner makes it again");
        state.apply_op(&again).unwrap();
        assert_eq!(super::channel_creator(&state, "again"), Some(owner.clone()), "a channel made again names its first maker");
        let mut left = state.create_op(CrdtPayload::MemberRemoved { peer_id: member.clone(), seen: None });
        left.author = member.clone();
        state.apply_op(&left).unwrap();
        assert!(!state.is_member(&member), "precondition: the creator left");
        assert_eq!(super::channel_creator(&state, "made"), None, "a creator who left still confirms");
        // N4: "not once that identity has left": admitted again, it still confirms nothing.
        std::thread::sleep(std::time::Duration::from_millis(5));
        let ask = crate::crdt::operations::JoinAsk::sign(&state.server_id, crate::node::types::now_ms(), &crate::crdt::testkeys::keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits the creator again");
        assert!(state.is_member(&member), "precondition: the creator is back");
        assert_eq!(super::channel_creator(&state, "made"), None, "a creator back after a leave confirms alone again");
        assert_eq!(super::channel_creator(&state, &general), Some(owner.clone()), "the founder's #general");
    }

    fn tick_now(history: &mut crate::node::history_fill::HistoryFill) -> Vec<crate::node::history_fill::FillAsk> {
        let ready = |_: &str| true;
        let no = |_: &str, _: &str| false;
        let sig = |_: &str| 0u64;
        history.tick(&crate::node::history_fill::Tick {
            now: std::time::Instant::now(), mobile: false, backgrounded: false, ready: &ready, on_screen: &no, catch_in_flight: &no,
            fill_in_flight: &no, tail_in_flight: &no, claim_pending: &no, holders_sig: &sig,
        })
    }

    /// An eager hole without its mark (no `live_from`; this build opens none) never
    /// catches up: from no mark a catch-up would walk the channel from its start.
    #[test]
    fn an_eager_hole_without_its_mark_never_catches_up() {
        use crate::node::channel_asks::ChannelAsks;
        let s = open();
        s.open_top_holes("srv", &["ch".into()], 1_000, 1_000).unwrap();
        s.conn_execute_for_test("UPDATE channel_sync_holes SET live_from = NULL");
        assert!(s.channel_hole("srv", "ch").is_some_and(|h| h.eager() && h.live_from.is_none()), "precondition");
        let mut nobody = ChannelAsks::with_seed(6);
        nobody.history.settle("srv", "ch", Some(7));
        assert!(!catch_up_wanted(&s, &nobody, "srv", "ch"), "a mark-less eager hole caught up after a tail with nobody");
        let mut claimed = ChannelAsks::with_seed(7);
        claimed.claim("srv", "ch", "m1", None, None, std::time::Instant::now());
        assert!(!catch_up_wanted(&s, &claimed, "srv", "ch"), "a mark-less eager hole caught up after a claim");
        let mut sink = ChannelAsks::with_seed(8);
        catch_since_join(&mut sink, &s, "srv", "ch");
        assert!(tick_now(&mut sink.history).is_empty(), "a mark-less eager hole owed a catch-up");
    }

    /// The tail of an eager hole with nobody online to ask still owes one catch-up of what
    /// came since the join (posts sent before our leaf reached us), from anyone.
    #[test]
    fn a_tail_with_nobody_to_ask_owes_a_catch_up_since_the_join() {
        use crate::node::channel_asks::ChannelAsks;
        use crate::node::history_fill::{FillAsk, Want};
        let (state, owner, _member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        assert_eq!(s.open_top_holes(&sid, std::slice::from_ref(&general), 1_000, 1_000).unwrap(), vec![general.clone()]);
        let mut asks = ChannelAsks::with_seed(11);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::Tail };
        dispatch_fill_ask(&mut asks, &s, &state, &HashMap::new(), &owner, &tx, &mut Via::Carry, ask, std::time::Instant::now());
        assert!(asks.history.is_settled(&sid, &general), "precondition: a tail with nobody to ask is settled");
        let wanted = tick_now(&mut asks.history);
        assert!(wanted.iter().any(|a| a.cid == general && a.want == Want::CatchBut(Vec::new())), "a tail with nobody owed no catch-up: {wanted:?}");
    }

    /// t14c: a Welcome from our own sibling owes its catch-up for each channel we may
    /// read that it did not just catch up; another identity's Welcome owes nothing (its
    /// device is asked for tails and by S1).
    #[test]
    fn only_our_own_siblings_welcome_owes_a_catch_up() {
        use crate::crdt::operations::CrdtPayload;
        use crate::node::channel_asks::ChannelAsks;
        use crate::node::history_fill::Want;
        let _g = resolver::test_lock();
        let (mut state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        state.author_checked(CrdtPayload::ChannelAdded { channel_id: "other".into(), name: "o".into(), category: None, channel_type: String::new() }).unwrap();
        state.author_checked(CrdtPayload::ChannelAdded { channel_id: "caught".into(), name: "c".into(), category: None, channel_type: String::new() }).unwrap();
        let sibling = "t2-welcomer-sibling".to_string();
        resolver::update_many(&member, [sibling.as_str()]);
        let channels = vec![general.clone(), "other".to_string(), "caught".to_string(), "nope".to_string()];
        let sent: std::collections::HashSet<String> = ["caught".to_string()].into();
        let owed = |welcomer: &str| {
            let mut asks = ChannelAsks::with_seed(22);
            let views = ["other", "caught", "nope"].iter().map(|c| crate::node::history_fill::ChannelView { cid: c.to_string(), visible: true, tail: false, hole: false });
            asks.history.scan(&sid, std::iter::once(crate::node::history_fill::ChannelView { cid: general.clone(), visible: true, tail: false, hole: false }).chain(views).collect(), std::time::Instant::now());
            super::owe_own_welcomer(&mut asks, &state, &sid, welcomer, &member, &channels, &sent);
            let mut got: Vec<(String, Want)> = tick_now(&mut asks.history).into_iter().map(|a| (a.cid, a.want)).collect();
            got.sort_by(|a, b| a.0.cmp(&b.0));
            got
        };
        let want = |c: &str| (c.to_string(), Want::CatchFrom(sibling.clone()));
        assert_eq!(owed(&sibling), vec![want(&general), want("other")], "our sibling's Welcome owes each readable channel it did not just catch up");
        assert!(owed(&owner).is_empty(), "another identity's Welcome owed a catch-up");
    }

    /// t14c: the owed catch-up of the sibling whose Welcome let us in goes only to a
    /// device of our own identity in the room that may read the channel; never to a
    /// device of another identity (that one is asked by S1 under its rules).
    #[test]
    fn the_welcoming_siblings_catch_up_goes_only_to_our_own_device() {
        use crate::node::channel_asks::ChannelAsks;
        use crate::node::history_fill::{FillAsk, Want};
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let sibling = "t2-welcoming-sibling".to_string();
        resolver::update_many(&owner, [sibling.as_str()]);
        let s = open();
        s.insert_channel_message(&sid, &general, &member, "x", false, 5_000, None, None, Some("held-1"), None, None, Some(5_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
        let mut room: HashMap<String, std::collections::HashSet<String>> = HashMap::new();
        room.insert(sid.clone(), [member.clone()].into());
        let mut asks = ChannelAsks::with_seed(21);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut send = |asks: &mut ChannelAsks, room: &HashMap<String, std::collections::HashSet<String>>, device: &str| {
            let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::CatchFrom(device.to_string()) };
            dispatch_fill_ask(asks, &s, &state, room, &owner, &tx, &mut Via::Carry, ask, std::time::Instant::now());
            let mut to = Vec::new();
            while let Ok(crate::node::ws_client::WsCommand::Carry { device, .. }) = rx.try_recv() {
                to.push(device);
            }
            // An ask waiting for its change digest goes to the device it names.
            to.extend(asks.compare.take_deferred_devices_for_test());
            to
        };
        assert!(send(&mut asks, &room, &member).is_empty(), "another identity's device was asked as our welcomer");
        assert!(send(&mut asks, &room, &sibling).is_empty(), "a sibling out of the room was asked");
        room.get_mut(&sid).unwrap().insert(sibling.clone());
        // A catch-up from the member just ended: that member may lack what our sibling
        // sent before our leaf, so it holds the sibling's ask back for nothing.
        let now = std::time::Instant::now();
        let holder = crate::node::channel_asks::Holder { device: member.clone(), master: member.clone(), standing: crate::node::channel_asks::Standing::Established };
        asks.start_catch_up(&sid, &general, std::slice::from_ref(&holder), now).expect("the member is asked");
        let shape = Shape::Asc { after: None, from_row: None, walk: false };
        let nonce = asks.record(&sid, &general, &member, crate::node::channel_asks::Slot::Catch, shape, None, now).expect("recorded");
        let page = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
        receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false).expect("the member's answer");
        assert!(asks.catch_ups().is_empty(), "precondition: the member's catch-up ended");
        assert_eq!(send(&mut asks, &room, &sibling), vec![sibling.clone()], "the welcoming sibling owed no catch-up");
    }

    /// An empty start claimed while the hole is still eager (the claimant says there is
    /// nothing, we hold nothing from before the join): what came since the join is still
    /// owed, from a person other than the claimant.
    #[test]
    fn an_empty_start_on_an_eager_hole_owes_a_catch_up_from_someone_else() {
        use crate::node::channel_asks::{ChannelAsks, Slot};
        use crate::node::history_fill::Want;
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        s.open_top_holes(&sid, std::slice::from_ref(&general), 1_000, 1_000).unwrap();
        let mut asks = ChannelAsks::with_seed(12);
        let shape = Shape::Desc { below: None, kind: DescKind::Tail, contiguous: true, held_nothing: false, held_oldest: None, limit: 50 };
        let nonce = asks.record(&sid, &general, &member, Slot::Fill, shape, None, std::time::Instant::now()).expect("recorded");
        let page = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
        let landed = receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false);
        assert!(landed.is_some(), "the answer to our own ask landed nowhere");
        assert!(asks.claim_of(&sid, &general).is_some_and(|c| c.by == member), "precondition: the empty start is the member's claim");
        let wanted = tick_now(&mut asks.history);
        assert!(wanted.iter().any(|a| a.want == Want::CatchBut(vec![member.clone()])), "an empty start owed no catch-up: {wanted:?}");
    }

    /// A bare master id (one its held roster does not count as a device) backfills
    /// nothing, though it resolves to a member.
    #[test]
    fn pre_channel_backfill_gate_refuses_a_bare_master() {
        let _g = resolver::test_lock();
        let (state, _owner, member) = server_with_member();
        let general = format!("{}-general", &state.server_id[..8]);
        assert!(super::page_sender_allowed(Some(&state), &member, &general), "precondition: a member id with no roster held may");
        resolver::note_roster(&member);
        let allowed = super::page_sender_allowed(Some(&state), &member, &general);
        resolver::forget_for_test(&member);
        assert!(!allowed, "a page from a bare master id landed");
    }

    /// N3: a page that says more lies below but is neither full nor cut by size hands
    /// the fill on; a holder dripping thin pages is never followed down.
    #[test]
    fn a_thin_has_more_page_hands_the_fill_on() {
        use crate::node::channel_asks::{ChannelAsks, Holder, Slot, Standing};
        use crate::node::history_fill::FILL_LIMIT;
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        let now = std::time::Instant::now();
        let holder = Holder { device: member.clone(), master: member.clone(), standing: Standing::Established };
        let top = Some((9_000, "m9".to_string()));
        for (rows, followed) in [(1usize, false), (usize::from(FILL_LIMIT), true)] {
            let mut asks = ChannelAsks::with_seed(13);
            let picked = asks.start_fill(&sid, &general, DescKind::Fill, top.clone(), std::slice::from_ref(&holder), Some(&holder), &[], now);
            assert_eq!(picked.as_deref(), Some(member.as_str()), "precondition: the member holds the fill");
            let shape = Shape::Desc { below: top.clone(), kind: DescKind::Fill, contiguous: true, held_nothing: false, held_oldest: None, limit: FILL_LIMIT };
            let nonce = asks.record(&sid, &general, &member, Slot::Fill, shape, None, now).expect("recorded");
            let messages = (0..rows).map(|i| item(8_000 - i64::try_from(i).unwrap(), &format!("r{i:04}"))).collect();
            let page = IncomingPage { newest_first: false, messages, total: 0, has_more: Some(true), held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
            receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false);
            assert_eq!(asks.fill_next(&sid, &general).is_some(), followed, "{rows} rows with more below");
        }
    }

    /// S1: a tail asked while we hold rows of the channel must reach them: a page whose
    /// newest row is older than our oldest held one lands nothing.
    #[test]
    fn a_tail_page_below_everything_we_hold_lands_nothing() {
        use crate::node::channel_asks::{ChannelAsks, Slot};
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        for (newest, lands) in [(4_999, false), (5_000, true)] {
            let mut asks = ChannelAsks::with_seed(14);
            let shape = Shape::Desc { below: None, kind: DescKind::Tail, contiguous: true, held_nothing: false, held_oldest: Some(5_000), limit: 100 };
            let nonce = asks.record(&sid, &general, &member, Slot::Fill, shape, None, std::time::Instant::now()).expect("recorded");
            let page = IncomingPage { newest_first: false, messages: vec![item(newest, "n1"), item(newest - 10, "n0")], total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
            let landed = receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false);
            assert_eq!(landed.is_some(), lands, "a tail page whose newest row is at {newest}");
        }
    }

    /// S1: a hole whose stretch reaches the channel's start (all_from 0 or NULL: every
    /// hole from before T2, and the hole a scrubbed copy is given for what its clear took)
    /// closes only as an eager one does: one non-creator member's empty start is a claim.
    #[test]
    fn a_hole_from_the_channels_start_closes_only_on_a_confirmed_claim() {
        use crate::node::channel_asks::{ChannelAsks, Holder, Slot, Standing};
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let now_ms = crate::node::types::now_ms();
        let pre_t2 = |s: &MessageStore| {
            s.conn_execute_for_test(&format!("INSERT INTO channel_sync_holes (server_id, channel_id, below) VALUES ('{sid}', '{general}', {})", now_ms - 1_000));
        };
        let scrubbed = |s: &MessageStore| {
            s.insert_channel_message(&sid, &general, "alice", "x", false, now_ms - 9_000, None, None, Some("before-clear"), None, None, Some((now_ms - 9_000) * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
            s.clear_channel_history(now_ms - 5_000).unwrap();
            s.insert_channel_message(&sid, &general, "alice", "x", false, now_ms - 1_000, None, None, Some("after-clear"), None, None, Some((now_ms - 1_000) * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
            s.scrub_device_secrets().unwrap();
        };
        for (name, make) in [("pre-T2", &pre_t2 as &dyn Fn(&MessageStore)), ("scrubbed", &scrubbed)] {
            let s = open();
            make(&s);
            let hole = s.channel_hole(&sid, &general).unwrap_or_else(|| panic!("precondition: a {name} hole"));
            assert!(hole.from <= 0 && !hole.eager(), "precondition: a {name} hole reaching the start: {hole:?}");
            let mut asks = ChannelAsks::with_seed(15);
            let now = std::time::Instant::now();
            let top = hole.top().map(|(ts, mid)| (ts, mid.unwrap_or_default()));
            let holder = Holder { device: member.clone(), master: member.clone(), standing: Standing::Established };
            asks.start_fill(&sid, &general, DescKind::Fill, top.clone(), std::slice::from_ref(&holder), Some(&holder), &[], now).expect("the member holds the fill");
            let shape = Shape::Desc { below: top, kind: DescKind::Fill, contiguous: true, held_nothing: false, held_oldest: None, limit: 50 };
            let nonce = asks.record(&sid, &general, &member, Slot::Fill, shape, None, now).expect("recorded");
            let page = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
            receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false).expect("our fill's answer");
            assert!(s.channel_hole(&sid, &general).is_some(), "one non-creator member closed a {name} hole alone");
            assert!(asks.claim_of(&sid, &general).is_some_and(|c| c.by == member), "a {name} hole's empty start is no claim");
        }
    }

    /// S3 (0.14-interop): an old app reads no cursor id, so each next page asks from the
    /// last page's millisecond on and the rows of it the old app serves again are kept
    /// (its order inside a millisecond is not ours); a page moving no cursor ends there.
    #[test]
    fn an_old_apps_next_page_starts_at_the_cursors_millisecond() {
        use crate::node::channel_asks::{ChannelAsks, Holder, Slot, Standing};
        let _g = resolver::test_lock();
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        let mut asks = ChannelAsks::with_seed(16);
        let now = std::time::Instant::now();
        let holder = Holder { device: member.clone(), master: member.clone(), standing: Standing::Established };
        asks.start_catch_up(&sid, &general, std::slice::from_ref(&holder), now).expect("the member is asked");
        asks.record(&sid, &general, &member, Slot::Catch, Shape::Asc { after: None, from_row: None, walk: false }, None, now).expect("recorded");
        let mut serve = |items: Vec<SyncMessageItem>| {
            let page = IncomingPage { newest_first: false, messages: items, total: 0, has_more: Some(true), held_from: None, ask: None, gap_seen: None, changes_seen: None };
            receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &owner, page, false).expect("an old app's page")
        };
        let base = i64::try_from(state.member_since(&member).expect("the member's span")).unwrap() + 1;
        let by = |ts: i64, mid: &str| {
            serde_json::from_value::<SyncMessageItem>(serde_json::json!({ "s": member, "t": "x", "ts": base + ts, "mid": mid })).unwrap()
        };
        let item = by;
        let mut first: Vec<SyncMessageItem> = (0..199).map(|i| item(1_000 + i, &format!("a{i:03}"))).collect();
        first.push(item(5_000, "z9"));
        let asked = |landed: &PageLanded| match &landed.next {
            Some((_, HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, after_mid, .. })) => {
                Some((*since_timestamp, sender_timestamps.values().all(|ts| *ts == since_timestamp + 1), after_mid.clone()))
            }
            _ => None,
        };
        let landed = serve(first);
        assert_eq!(asked(&landed), Some((base + 4_999, true, None)), "an old app was asked strictly after the cursor's millisecond");
        // It serves that millisecond again, in its own order, and goes on.
        let landed = serve(vec![item(5_000, "z9"), item(5_000, "z1"), item(6_000, "y9")]);
        assert_eq!(landed.progress.map(|p| p.0), Some(3), "rows of the cursor's millisecond were left out");
        assert_eq!(asked(&landed), Some((base + 5_999, true, None)));
        let landed = serve(vec![item(6_000, "y5"), item(6_000, "y9"), item(7_000, "x1")]);
        assert_eq!(landed.progress.map(|p| p.0), Some(3), "rows of a keyset cursor's millisecond below its id were left out");
        // A page that moves no cursor: nothing more from this holder.
        let landed = serve(vec![item(7_000, "x1"), item(7_000, "x2")]);
        assert!(landed.next.is_none(), "an old app's page that moved no cursor was followed");
    }

    /// N5: a page lands only while we may still read the channel; one already on its way
    /// when we lost the channel lands nothing.
    #[test]
    fn a_page_lands_only_while_we_may_still_read_the_channel() {
        use crate::crdt::operations::{CrdtPayload, JoinAsk};
        use crate::node::channel_asks::{ChannelAsks, Slot};
        let _g = resolver::test_lock();
        let (mut state, _owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let us = crate::crdt::testkeys::keys(3).1;
        let ask = JoinAsk::sign(&sid, 1, &crate::crdt::testkeys::keys(3).0);
        state.author_checked(CrdtPayload::MemberAdded { peer_id: us.clone(), display_name: "u".into(), follow: None, ask: Some(ask) }).expect("the owner admits us");
        let s = open();
        let mut asks = ChannelAsks::with_seed(17);
        let land = |state: &ServerState, asks: &mut ChannelAsks| {
            let shape = Shape::Asc { after: None, from_row: None, walk: false };
            let nonce = asks.record(&sid, &general, &member, Slot::Aside, shape, None, std::time::Instant::now()).expect("recorded");
            let page = IncomingPage { newest_first: false, messages: vec![item(5_000, "p1")], total: 1, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
            receive_channel_page(&s, asks, Some(state), &sid, &general, &member, &us, page, false).is_some()
        };
        assert!(land(&state, &mut asks), "precondition: a member's page lands");
        state.author_checked(CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None }).expect("the owner kicks us");
        assert!(!land(&state, &mut asks), "a page landed after we lost the channel");
    }

    /// A founder's state as its founding device holds it: every op carries that device's
    /// proof (the founding, and a channel `made` on it).
    fn founded_on_a_device() -> (ServerState, String, String) {
        use crate::crdt::operations::{CrdtPayload, JoinAsk};
        use crate::crdt::server_state::Founder;
        use crate::crdt::testkeys::keys;
        let (kp, owner, pk) = keys(1);
        let (phone_kp, phone, _) = keys(5);
        let (mut state, _) = ServerState::found_on("S".into(), owner.clone(), Founder { device_peer_id: &phone, device: Some(&phone_kp), r_pub: None }, kp, pk);
        let sid = state.server_id.clone();
        let member = keys(2).1;
        let ask = JoinAsk::sign(&sid, 1, &keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
        state
            .author_checked(CrdtPayload::ChannelAdded { channel_id: "made".into(), name: "made".into(), category: None, channel_type: String::new() })
            .expect("the owner adds a channel");
        (state, owner, member)
    }

    /// The empty Start a stale member gives a held-nothing tail of `cid`; returns the store.
    fn empty_start_to(state: &ServerState, cid: &str, from: &str, local: &str, seed: u64) -> crate::storage::MessageStore {
        use crate::node::channel_asks::{ChannelAsks, Slot};
        let sid = state.server_id.clone();
        let s = open();
        let mut asks = ChannelAsks::with_seed(seed);
        let shape = Shape::Desc { below: None, kind: DescKind::Tail, contiguous: true, held_nothing: true, held_oldest: None, limit: 50 };
        let nonce = asks.record(&sid, cid, from, Slot::Fill, shape, None, std::time::Instant::now()).expect("recorded");
        let page = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
        receive_channel_page(&s, &mut asks, Some(state), &sid, cid, from, local, page, false).expect("our tail's answer");
        s
    }

    /// B2's eager hole is never opened on a channel THIS device made (the founding's
    /// #general, a channel it added): holding nothing of it, it holds it whole, and a
    /// founder that answered Short for its own channels could confirm no joiner (the
    /// creator's word). Anyone else's channel takes the hole (`rev_t2_tests::rev_a_*`,
    /// `rev_e_*`), and so does a sibling of the creator (below).
    #[test]
    fn an_empty_start_on_our_own_channel_opens_no_hole() {
        let _g = resolver::test_lock();
        let (state, owner, member) = founded_on_a_device();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        for cid in [general.as_str(), "made"] {
            assert_eq!(super::channel_creator(&state, cid).as_deref(), Some(owner.as_str()), "precondition: we made {cid}");
            assert!(super::channel_made_here(&state, cid, &owner), "precondition: this device made {cid}");
            let s = empty_start_to(&state, cid, &member, &owner, 18);
            assert!(s.channel_hole(&sid, cid).is_none(), "the creating device took {cid} from the top");
            assert_eq!(s.channel_held_from(&sid, cid), None, "the creating device answers {cid} as a full holder no more");
        }
    }

    /// Lead's B2 decision: only the device that made a channel is spared the hole. A
    /// sibling of the creator holding nothing of it, told "empty" by a stale member, gets
    /// the eager hole like anyone else, and a live post later never makes it a full holder.
    /// A proof-less making op (a master-only signer) spares nobody either.
    #[test]
    fn an_empty_start_to_the_creators_empty_sibling_opens_a_hole() {
        let _g = resolver::test_lock();
        let (founder, owner, member) = founded_on_a_device();
        let sid = founder.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let mut sibling = founder.clone();
        sibling.set_device_signer(crate::crdt::testkeys::keys(6).0);
        let (mut legacy, legacy_owner, legacy_member) = server_with_member();
        legacy.set_device_signer(crate::crdt::testkeys::keys(5).0);
        let legacy_general = format!("{}-general", &legacy.server_id[..8]);
        let cases = [(&sibling, general.as_str(), &owner, &member), (&sibling, "made", &owner, &member), (&legacy, legacy_general.as_str(), &legacy_owner, &legacy_member)];
        for (n, (state, cid, local, from)) in cases.into_iter().enumerate() {
            let sid = state.server_id.clone();
            assert_eq!(super::channel_creator(state, cid).as_deref(), Some(local.as_str()), "precondition {n}: our identity made {cid}");
            assert!(!super::channel_made_here(state, cid, local), "case {n}: this device did not make {cid}");
            let sent = crate::node::types::now_ms();
            let s = empty_start_to(state, cid, from, local, 40 + n as u64);
            let live_from = s.channel_hole(&sid, cid).and_then(|h| h.live_from).unwrap_or_else(|| panic!("case {n}: no eager hole on {cid}"));
            s.insert_channel_message(&sid, cid, "alice", "x", false, sent + 1_000, None, None, Some("live-1"), None, None, Some((sent + 1_000) * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
            assert!(live_from <= sent, "case {n}: the mark is after the tail");
            assert_eq!(s.channel_held_from(&sid, cid), Some(sent + 1_000), "case {n}: a live post made {cid} look held whole");
        }
    }

    /// `channel_made_here` is the device AND the identity: a member's own device made
    /// "u-made" and holds it, until that identity leaves; admitted again, that device no
    /// longer counts as having held it since (it may have missed posts while out).
    #[test]
    fn a_channel_is_made_here_only_by_its_device_while_its_identity_stays() {
        use crate::crdt::operations::{CrdtPayload, JoinAsk};
        use crate::crdt::testkeys::keys;
        let (state, owner, member) = server_with_member();
        let (mkp, _, mpk) = keys(2);
        let (dkp, dev, _) = keys(7);
        let mut ours = state.clone();
        ours.set_hlc(crate::crdt::hlc::Hlc::for_device(member.clone(), &dev));
        ours.set_signer(mkp, mpk);
        ours.set_device_signer(dkp);
        let add = ours.create_op(CrdtPayload::ChannelAdded { channel_id: "u-made".into(), name: "u".into(), category: None, channel_type: String::new() });
        assert_eq!(add.proven_device(), Some(dev.as_str()), "precondition: the add carries our device's proof");
        ours.apply_op(&add).unwrap();
        assert!(super::channel_made_here(&ours, "u-made", &member), "the member's own device made it");
        assert!(!super::channel_made_here(&ours, "u-made", &owner), "another identity made it here");
        let mut left = ours.create_op(CrdtPayload::MemberRemoved { peer_id: member.clone(), seen: None });
        left.author = member.clone();
        ours.apply_op(&left).unwrap();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let ask = JoinAsk::sign(&ours.server_id, crate::node::types::now_ms(), &keys(2).0);
        let mut back = ours.create_op(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) });
        back.author = owner.clone();
        ours.apply_op(&back).unwrap();
        assert!(ours.is_member(&member), "precondition: the member is back");
        assert!(!super::channel_made_here(&ours, "u-made", &member), "a device whose identity left still holds its channel whole");
    }

    /// B2: the eager hole an empty start gives a tail sent while we held nothing vouches
    /// only from when that tail went out (less the clock skew): a row older than that,
    /// landed by anything since, is no row we know we hold from its time on.
    #[test]
    fn an_empty_start_of_a_held_nothing_tail_vouches_only_from_the_tail() {
        use crate::node::channel_asks::{ChannelAsks, Slot};
        let _g = resolver::test_lock();
        let (state, _owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let us = crate::crdt::testkeys::keys(3).1;
        let mut state = state;
        let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &crate::crdt::testkeys::keys(3).0);
        state
            .author_checked(crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: us.clone(), display_name: "u".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits us");
        let s = open();
        let mut asks = ChannelAsks::with_seed(19);
        let sent = crate::node::types::now_ms();
        let shape = Shape::Desc { below: None, kind: DescKind::Tail, contiguous: true, held_nothing: true, held_oldest: None, limit: 50 };
        let nonce = asks.record(&sid, &general, &member, Slot::Fill, shape, None, std::time::Instant::now()).expect("recorded");
        let page = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
        receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &us, page, false).expect("our tail's answer");
        let live_from = s.channel_hole(&sid, &general).and_then(|h| h.live_from).expect("an eager hole with its mark");
        let drift = i64::try_from(crate::crdt::hlc::MAX_DRIFT_MS).unwrap();
        assert!((sent - drift - 1_000..=sent - drift + 1_000).contains(&live_from), "the mark is not the tail's time less the skew: {live_from} vs {sent}");
        let row = |mid: &str, ts: i64| s.insert_channel_message(&sid, &general, "alice", "x", false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
        row("old", sent - drift - 60_000);
        row("new", sent + 1_000);
        assert_eq!(s.channel_held_from(&sid, &general), Some(sent + 1_000), "a row from before the tail was vouched for");
    }

    // e15-fillbar
    /// A fill line's span runs from our clock down to the highest point the fill stops at:
    /// the hole's floor, the keep window, the channel's birth.
    #[test]
    fn a_fill_lines_span_ends_at_the_highest_known_floor() {
        use crate::crdt::operations::CrdtPayload;
        let (mut state, _owner, _member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let s = open();
        let founded = channel_born_ms(&state, &general).expect("a seeded #general is born with its server");
        let (top, bottom) = fill_span(&s, Some(&state), &sid, &general, None);
        assert!(top >= founded && bottom == Some(founded), "no hole: ({top}, {bottom:?}) against the founding {founded}");

        std::thread::sleep(std::time::Duration::from_millis(5));
        state
            .author_checked(CrdtPayload::ChannelAdded { channel_id: "later".into(), name: "later".into(), category: None, channel_type: "text".into() })
            .expect("the owner adds a channel");
        let added = state.stamps.channels.get("later").and_then(|c| c.created.as_ref()).map(|h| h.physical_ms as i64);
        assert!(added.is_some_and(|at| at > founded), "precondition: the add is dated after the founding");
        assert_eq!(fill_span(&s, Some(&state), &sid, "later", None).1, added, "a channel added later is born at its add");

        assert!(s.open_return_hole(&sid, &general, founded + 1_000, founded + 5_000).unwrap());
        let hole = s.channel_hole(&sid, &general);
        let before = super::super::types::now_ms();
        let (top, bottom) = fill_span(&s, Some(&state), &sid, &general, hole.as_ref());
        assert!(top >= before, "a returning hole's span starts at its own top {top}, not our clock {before}");
        assert_eq!(bottom, Some(founded + 1_000), "the hole's floor above the birth");

        assert!(s.open_return_hole(&sid, "old", 1_000, 2_000).unwrap());
        let old = s.channel_hole(&sid, "old");
        assert_eq!(fill_span(&s, None, &sid, "old", old.as_ref()).1, Some(1_000), "the floor alone");
        s.set_history_window(Some(7), super::super::types::now_ms()).expect("a window");
        let keep = s.keep_floor(&sid, super::super::types::now_ms()).expect("a keep floor");
        let (_, bottom) = fill_span(&s, None, &sid, "old", old.as_ref());
        assert!(bottom.is_some_and(|b| b >= keep - 1_000 && b > 1_000), "the keep window above the floor: {bottom:?} vs {keep}");
        assert_eq!(fill_span(&s, None, &sid, "none", None).1.map(|b| b > 1_000), Some(true), "only the window known");
    }

    /// Only the #general a server is founded with is born at the founding; any other
    /// channel lacking an add stamp has no known birth.
    #[test]
    fn only_the_seeded_general_is_born_at_the_founding() {
        let (state, _owner, _member) = server_with_member();
        let sid = state.server_id.clone();
        assert!(channel_born_ms(&state, &format!("{}-general", &sid[..8])).is_some(), "precondition: #general has a birth");
        assert_eq!(channel_born_ms(&state, "unstamped"), None, "a channel with no add took the founding");
        assert_eq!(channel_born_ms(&state, &format!("{}-generalx", &sid[..8])), None, "a look-alike id took the founding");
        assert_eq!(channel_born_ms(&state, "general"), None, "a bare name took the founding");
        assert_eq!(fill_span(&open(), Some(&state), &sid, "unstamped", None).1, None, "no floor at all: no bar");
    }

    /// A fill line begun again (a stall, a restart) on a hole that is not eager never shows
    /// less than the line before it: both measure from our clock.
    #[test]
    fn a_fill_line_begun_again_never_shows_less() {
        let (state, _owner, _member) = server_with_member();
        let sid = state.server_id.clone();
        let s = open();
        let now = super::super::types::now_ms();
        let (floor, top) = (now - 100_000, now - 40_000);
        assert!(s.open_return_hole(&sid, "c", floor, top).unwrap());
        let span = |h: &crate::storage::messages::ChannelHole| fill_span(&s, None, &sid, "c", Some(h));
        let t0 = std::time::Instant::now();
        let mut fill = super::super::history_fill::HistoryFill::default();
        let hole = s.channel_hole(&sid, "c").expect("a hole");
        let first = fill.line_page(&sid, "c", 10, 10, Some(top - 20_000), || span(&hole), t0).and_then(|l| l.reached).expect("a bar");
        assert!(first > 0.55, "the part above the hole's top counts as reached: {first}");
        // The fill came down to `top - 20_000` before it stalled: the hole's top is there now.
        assert!(s.open_return_hole(&sid, "c2", floor, top - 20_000).unwrap());
        let moved = s.channel_hole(&sid, "c2").expect("a hole");
        let mut restarted = super::super::history_fill::HistoryFill::default();
        std::thread::sleep(std::time::Duration::from_millis(5));
        let again = restarted.line_page(&sid, "c", 10, 0, Some(top - 20_000), || span(&moved), t0).and_then(|l| l.reached).expect("a bar");
        assert!(again >= first, "the bar went back from {first} to {again} after the line began again");
    }
}

// a16-sec234
#[cfg(test)]
mod sec234_tests {
    use super::*;
    use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, MEMBER, MEMBER_PHONE, MOD, MOD_PHONE};
    use crate::crdt::testkeys::keys;

    fn mls_sends(rx: &mut tokio::sync::mpsc::UnboundedReceiver<super::super::ws_client::WsCommand>) -> usize {
        std::iter::from_fn(|| rx.try_recv().ok()).filter(|cmd| matches!(cmd, super::super::ws_client::WsCommand::AfterMlsSave { .. })).count()
    }

    /// HOL-SEC-234: during a recovery the hold keeps the seat of a member the coming
    /// settling may drop (MOD here: the fold no longer counts it), so `seats_only_members`
    /// lets an ordinary op ride MLS to its leaf. The join key, a door and a checkpoint go
    /// over MLS only under a tree whose every other leaf the FOLD seats; the Olm twin
    /// reaches the fold's members meanwhile.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_secret_rides_mls_only_under_a_tree_the_fold_seats() {
        let _g = crate::node::resolver::test_lock();
        let w = world();
        let seated = member_of(&w, MEMBER, MEMBER_PHONE, true);
        // A replica that cannot sign writes no floor mark, so its fold steps back.
        let mut held = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut held);
        let (sid, m) = (held.server_id.clone(), keys(MOD).1);
        assert!(seated.is_member(&m) && !held.is_member(&m) && held.keeps_peer(&m), "precondition: the recovery's fold drops MOD, its hold keeps it");
        let mut ours = MlsManager::new(&keys(MEMBER_PHONE).0, &keys(MEMBER).0).unwrap();
        ours.create_group(&sid).unwrap();
        let theirs = MlsManager::new(&keys(MOD_PHONE).0, &keys(MOD).0).unwrap();
        crate::crypto::mls_manager_test_keys::seat(&mut ours, &sid, &theirs, &keys(MOD_PHONE).1);
        assert!(super::super::crypto_handler::unseated_leaves_in(&ours, &sid, &held).is_empty(), "precondition: the hold keeps MOD's leaf seated");
        assert!(secret_may_ride_mls(&ours, &sid, &seated) && !secret_may_ride_mls(&ours, &sid, &held));
        let mut author = seated.clone();
        let renamed = author.create_op(CrdtPayload::ServerRenamed { new_name: "r".into() });
        let key = author.create_op(CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([3u8; 32])) });
        let checkpoint = author.create_op(CrdtPayload::ServerCheckpoint { state: "{}".into(), covers: held.checkpoint_covers() });
        let mut banned = seated.clone();
        banned.banned_members.insert(m.clone(), crate::crdt::admin_lww::AdminLwwReg::new(true, renamed.hlc.clone(), 0));
        assert!(!secret_may_ride_mls(&ours, &sid, &banned), "a banned master's leaf");
        let mut left = seated.clone();
        left.members.remove(&m);
        assert!(!left.in_recovery() && !secret_may_ride_mls(&ours, &sid, &left), "a leaf of a master the fold no longer seats");
        super::super::resolver::mark_revoked(std::slice::from_ref(&keys(MOD_PHONE).1));
        let revoked = secret_may_ride_mls(&ours, &sid, &seated);
        super::super::resolver::unmark_revoked(std::slice::from_ref(&keys(MOD_PHONE).1));
        assert!(!revoked, "a revoked device's leaf");
        let mut legacy = MlsManager::new_legacy(&keys(MEMBER).1);
        legacy.create_group(&sid).unwrap();
        assert!(!secret_may_ride_mls(&legacy, &sid, &seated), "an unbound leaf, ours included");
        // Part A: the fold itself still seats MOD, whom the new view never admitted.
        let (part_a, _, _, _) = crate::crdt::hold::tests::hold_with_a_reset();
        let mut ours_a = MlsManager::new(&keys(MEMBER_PHONE).0, &keys(MEMBER).0).unwrap();
        ours_a.create_group(&part_a.server_id).unwrap();
        crate::crypto::mls_manager_test_keys::seat(&mut ours_a, &part_a.server_id, &theirs, &keys(MOD_PHONE).1);
        assert!(part_a.is_member(&m) && !secret_may_ride_mls(&ours_a, &part_a.server_id, &part_a), "a fold seat the new view never admitted");

        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("crypto.db").to_string_lossy().into_owned();
        let pass = "5e".repeat(32);
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        let crypto_store = CryptoStore::open(path, pass).unwrap();
        let mut mls = Some(ours);
        let (event_tx, mut events) = tokio::sync::mpsc::channel(8);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms: WsRoomPeers = HashMap::new();
        let mut overlay = super::super::gossip::GossipOverlay::new(sid.clone());
        overlay.add_known_peer(&m);
        overlay.peer_scores.get_mut(&m).expect("scored").mark_connected();
        let mut overlays: GossipOverlays = HashMap::from([(sid.clone(), overlay)]);
        let me = keys(MEMBER).1;
        let mut sent = |state: &ServerState, op: &crate::crdt::operations::CrdtOp| {
            broadcast_op_mls_first(&mut mls, &ws_tx, &rooms, &mut overlays, &event_tx, state, &me, &sid, op, &crypto_store);
            mls_sends(&mut ws_rx)
        };
        assert_eq!(sent(&held, &renamed), 1, "control: an ordinary op rides MLS to the seat the hold keeps");
        assert_eq!(sent(&held, &key), 0, "the join key rode MLS to a leaf the fold drops");
        assert_eq!(sent(&held, &checkpoint), 0, "a checkpoint rode MLS to a leaf the fold drops");
        assert_eq!(sent(&seated, &key), 1, "control: the key rides MLS where the fold seats every leaf");
        let flooded = std::iter::from_fn(|| events.try_recv().ok()).filter(|ev| matches!(ev, NetworkEvent::GossipRelayOp { .. })).count();
        assert_eq!(flooded, 1, "only the ordinary op floods the mesh, whose neighbours a drop does not prune");
    }

    /// HOL-SEC-234: the floor's carry to the members KEEP holds (the fold no longer seats
    /// them) hands them a checkpoint this replica held before the hold, never the join key
    /// or a checkpoint set since; ordinary ops go too.
    #[test]
    fn the_floor_carry_hands_a_member_only_the_hold_keeps_no_secret_set_since() {
        let _g = crate::node::resolver::test_lock();
        let w = world();
        let mut held = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut held);
        let m = keys(MOD).1;
        assert!(!held.is_member(&m) && held.keeps_peer(&m), "precondition: KEEP holds MOD, the fold does not");
        // A replica that cannot sign mints nothing: a signing one's ops.
        let mut author = member_of(&w, MEMBER, MEMBER_PHONE, true);
        let key = author.create_op(CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([5u8; 32])) });
        let ordinary = author.create_op(CrdtPayload::ServerRenamed { new_name: "r".into() });
        let mut fresh = w.cp1.clone();
        fresh.hlc.physical_ms += 1;
        let rooms: WsRoomPeers = HashMap::from([(held.server_id.clone(), std::collections::HashSet::from([m.clone()]))]);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut carries = |op: &crate::crdt::operations::CrdtOp| {
            super::super::floor::carry_marks_to_keep(&held, std::slice::from_ref(op), &ws_tx, &rooms, &keys(MEMBER).1);
            std::iter::from_fn(|| ws_rx.try_recv().ok()).filter(|c| matches!(c, super::super::ws_client::WsCommand::Carry { device, .. } if *device == m)).count()
        };
        assert_eq!(carries(&w.cp1), 1, "control: the checkpoint held before the hold");
        assert_eq!(carries(&ordinary), 1, "control: an ordinary op");
        assert_eq!(carries(&key), 0, "the join key reached a member only KEEP holds");
        assert_eq!(carries(&fresh), 0, "a checkpoint set since reached a member only KEEP holds");
    }

    /// HOL-SEC-234: under part A's hold the fold seats MOD, whom the new view never
    /// admitted: the carried twin of the join key reaches only the members the view admitted
    /// (the laptop's newcomer), the twin of an ordinary op every member.
    #[test]
    fn during_a_hold_the_olm_twin_of_a_secret_reaches_only_a_member_the_view_admitted() {
        use crate::crdt::hold::tests::{hold_with_a_reset, NEWCOMER};
        let _g = crate::node::resolver::test_lock();
        let (m, _, key, rename) = hold_with_a_reset();
        let (moderator, newcomer) = (keys(MOD).1, keys(NEWCOMER).1);
        assert!(m.is_member(&moderator) && m.is_member(&newcomer), "precondition: the fold seats both");
        let rooms: WsRoomPeers = HashMap::from([(m.server_id.clone(), std::collections::HashSet::from([moderator.clone(), newcomer.clone()]))]);
        let mut overlays: GossipOverlays = HashMap::new();
        let (event_tx, _events) = tokio::sync::mpsc::channel(8);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut carried = |op: &crate::crdt::operations::CrdtOp| {
            broadcast_crdt_op_to_members(&ws_tx, &rooms, &mut overlays, &event_tx, &m, &keys(MEMBER).1, "our-device", op, "{}");
            let mut to: Vec<String> = std::iter::from_fn(|| ws_rx.try_recv().ok())
                .filter_map(|cmd| match cmd {
                    super::super::ws_client::WsCommand::Carry { device, .. } => Some(device),
                    _ => None,
                })
                .collect();
            to.sort();
            to
        };
        assert_eq!(carried(&key), vec![newcomer.clone()], "the key's twin reached a member only the hold counts");
        let mut both = vec![moderator, newcomer];
        both.sort();
        assert_eq!(carried(&rename), both, "control: an ordinary op's twin reaches every member");
    }

    /// HOL-SEC-235 (review, finding 2): under an owner cut dated ahead of our clock a reset
    /// sets no key (it would wait for ever, and every tap would set another), is held and
    /// says when the new link starts working; once our clock passes the cut the held reset
    /// sets the key, which admits. Nobody but the owner gets that far.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_invite_reset_under_a_cut_dated_ahead_sets_its_key_once_our_clock_passes() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_removed, with_owner_cut, LAPTOP, MEMBER, OWNER, PHONE};
        let _g = crate::node::resolver::test_lock();
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let _ = laptop.author_checked(CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([5u8; 32])) }).unwrap();
        let (sid, owner) = (laptop.server_id.clone(), keys(OWNER).1);
        let wall = crate::crdt::hlc::wall_clock_ms();
        let ahead = wall + 9 * 60 * 1000;
        with_owner_cut(&mut laptop, Some(ahead as i64));
        assert!(crate::api::crdt::invite_paused_for(&laptop, &owner), "precondition: paused");
        let mut far = laptop.clone();
        with_owner_cut(&mut far, Some((wall + 20 * 60 * 1000) as i64));
        let mut states: ServerStates = HashMap::from([(sid.clone(), laptop), ("far".to_string(), far)]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("reset.db").to_string_lossy().into_owned();
        let pass = "5e".repeat(32);
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        let crypto_store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let crdt_store = CrdtStore::open(path, pass).unwrap();
        let mut mls = None;
        let (event_tx, mut events) = tokio::sync::mpsc::channel(64);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms: WsRoomPeers = HashMap::new();
        let mut overlays: GossipOverlays = HashMap::new();
        let mut pending = PendingInviteResets::new();
        let keys_set = |states: &ServerStates| states[&sid].op_log.iter().filter(|o| matches!(o.payload, CrdtPayload::JoinKeySet { .. })).count();
        let before = keys_set(&states);
        macro_rules! reset {
            ($me:expr, $sid:expr, $wall:expr) => {
                handle_reset_invite_link(&mut states, &mut mls, &event_tx, &ws_tx, &rooms, &mut overlays, $me, $sid.to_string(), &crypto_store, &crdt_store, &mut pending, $wall).await
            };
        }
        assert_eq!(reset!(&keys(MEMBER).1, sid, wall), Err(INVITE_RESET_OWNER_ONLY));
        assert!(pending.is_empty() && keys_set(&states) == before, "a member's reset is refused, nothing held");
        assert_eq!(reset!(&owner, sid, wall), Ok(InviteReset::Pending(ahead + 1)), "held until our clock passes the cut");
        assert_eq!(reset!(&owner, sid, wall), Ok(InviteReset::Pending(ahead + 1)), "a second tap is held the same");
        assert_eq!(keys_set(&states), before, "no key that would wait is set");
        assert_eq!(pending.get(&sid), Some(&(ahead + 1)));
        assert_eq!(reset!(&owner, "far", wall), Err(INVITE_RESET_CLOCK), "a cut further ahead than any recovery may be dated");
        assert!(!pending.contains_key("far"));
        reset_due_invite_links(&mut states, &mut mls, &event_tx, &ws_tx, &rooms, &mut overlays, &owner, &crypto_store, &crdt_store, &mut pending, ahead).await;
        assert!(keys_set(&states) == before && pending.contains_key(&sid), "at the cut itself the reset stays held");
        let state = states.get_mut(&sid).unwrap();
        state.set_hlc(crate::crdt::hlc::Hlc::for_device_at(owner.clone(), &keys(LAPTOP).1, ahead + 1));
        while events.try_recv().is_ok() {}
        reset_due_invite_links(&mut states, &mut mls, &event_tx, &ws_tx, &rooms, &mut overlays, &owner, &crypto_store, &crdt_store, &mut pending, ahead + 1).await;
        assert_eq!(keys_set(&states), before + 1, "the held reset sets one key once our clock passes the cut");
        assert!(pending.is_empty() && !crate::api::crdt::invite_paused_for(&states[&sid], &owner), "and the pause lifts");
        let told = std::iter::from_fn(|| events.try_recv().ok()).any(|ev| matches!(ev, NetworkEvent::ServerUpdated { server_id } if server_id == sid));
        assert!(told, "the UI hears the pause lift");
        assert_eq!(reset!(&owner, sid, ahead + 2), Ok(InviteReset::Done), "a reset past the cut sets its key at once");
        assert_eq!(keys_set(&states), before + 2);
        // A device the owner's roster no longer counts cannot set a key that admits anyone.
        let (mut phone, mut plog) = baseless_world();
        plog.push(phone.author_checked(CrdtPayload::JoinKeySet { secret: crate::crdt::operations::JoinSecret(hex::encode([9u8; 32])) }).unwrap());
        let mut lost = baseless_replica(&plog, OWNER, PHONE, true);
        lost.authority = view_removed();
        assert!(crate::api::crdt::invite_paused_for(&lost, &owner), "precondition: the removed phone's key is paused");
        states.insert("lost".into(), lost);
        assert_eq!(reset!(&owner, "lost", wall), Err(INVITE_RESET_FAILED), "never told done while the pause stands");
    }
}

#[cfg(test)]
mod t7_public_close_tests {
    use super::*;
    use crate::crdt::operations::MemberRole;

    fn add(s: &mut ServerState, id: &str, role: MemberRole) {
        let op = s.create_op(CrdtPayload::MemberAdded { peer_id: id.to_string(), display_name: "m".into(), follow: None, ask: None });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::RoleChanged { peer_id: id.to_string(), role, priority: 3 });
        s.apply_op(&op).unwrap();
    }

    /// One server whose channels a 0.14 replica holds public (the flag a pre-update state kept).
    fn flagged(sid: &str, seed: u8) -> (ServerStates, String) {
        let (mut s, owner) = crate::crdt::testkeys::owned_state(sid, "L", seed);
        for ch in s.channels.values_mut().filter(|c| c.channel_type == crate::crdt::server_state::ChannelType::Text) {
            ch.is_public = true;
        }
        assert!(!s.channels_old_clients_serve().is_empty(), "precondition: a channel is named");
        (std::iter::once((sid.to_string(), s)).collect(), owner)
    }

    /// F1: only a member who may manage channels closes, whatever role it holds, and
    /// one whose role lost the right never does.
    #[test]
    fn t7_b_only_a_member_who_may_manage_channels_closes() {
        let (mut states, owner) = flagged("s-lead", 61);
        let (admin, moder) = (crate::crdt::testkeys::keys(62).1, crate::crdt::testkeys::keys(63).1);
        let s = states.get_mut("s-lead").unwrap();
        add(s, &admin, MemberRole::Admin);
        add(s, &moder, MemberRole::Moderator);
        // The owner moved the right from admins to moderators.
        for (role, permissions) in [
            ("admin", Permission::READ_MESSAGES | Permission::SEND_MESSAGES),
            ("moderator", Permission::MANAGE_CHANNELS | Permission::READ_MESSAGES | Permission::SEND_MESSAGES),
        ] {
            let op = s.create_op(CrdtPayload::RolePermissionsChanged { role: role.into(), permissions });
            s.apply_op(&op).unwrap();
        }
        let named = |me: &str| !public_closes_named(&states, me, |_| true).is_empty();
        assert!(named(&moder), "a moderator who may manage channels does not close");
        assert!(!named(&admin), "an admin whose role lost the right closes");
        assert!(named(&owner), "the owner does not close");
        assert!(public_closes_named(&states, &owner, |_| false).is_empty(), "a device that is not ours to write closes");
    }

    /// F2: no election. An upgraded admin closes while the owner, first by standing, is
    /// online on 0.14 and never writes the close.
    #[test]
    fn review2_an_online_member_that_never_closes_holds_up_the_close() {
        let (mut states, _owner) = flagged("s-lead2", 71);
        let admin = crate::crdt::testkeys::keys(72).1;
        add(states.get_mut("s-lead2").unwrap(), &admin, MemberRole::Admin);
        assert!(states["s-lead2"].has_permission(&admin, Permission::MANAGE_CHANNELS), "precondition: admins may manage channels");
        let named = public_closes_named(&states, &admin, |_| true);
        assert_eq!(named.len(), 1, "REVIEW2-D: an upgraded admin defers to an online owner that never writes the close");
    }

    /// A close our own rules refuse waits a growing delay, and a success forgets it.
    #[test]
    fn t7_b_a_refused_close_backs_off() {
        let mut b = PublicCloseBackoff::default();
        assert!(b.ready("s", "c", 0), "a first close waits");
        b.refused("s", "c", 1_000);
        assert!(!b.ready("s", "c", 1_000 + PublicCloseBackoff::FIRST_MS - 1), "a refused close is retried on the next tick");
        assert!(b.ready("s", "c", 1_000 + PublicCloseBackoff::FIRST_MS), "a refused close is never retried");
        b.refused("s", "c", 100_000);
        assert!(!b.ready("s", "c", 100_000 + 2 * PublicCloseBackoff::FIRST_MS - 1), "the delay does not grow");
        for _ in 0..40 {
            b.refused("s", "c", 0);
        }
        assert!(b.ready("s", "c", PublicCloseBackoff::MAX_MS), "the delay has no cap");
        assert!(b.ready("s", "other", 0), "one channel's refusal holds up another");
        b.keep_named(&[("s".to_string(), vec!["other".to_string()])]);
        assert!(b.0.is_empty(), "an entry outlives its channel being named");
        b.refused("s", "c", 0);
        b.closed("s", "c");
        assert!(b.ready("s", "c", 0), "a success keeps the delay");

        // What the closer runs: a refusal is not tried again inside its delay, a success resets it.
        let mut b = PublicCloseBackoff::default();
        let mut tries = 0;
        assert_eq!(b.attempt("s", "c", 0, || { tries += 1; None::<()> }), None);
        assert_eq!(b.attempt("s", "c", 2_000, || { tries += 1; None::<()> }), None);
        assert_eq!(tries, 1, "a refused close is signed again on the next tick");
        assert_eq!(b.attempt("s", "c", PublicCloseBackoff::FIRST_MS, || Some(())), Some(()), "a due close is not tried");
        assert!(b.0.is_empty(), "a success keeps the delay");
    }
}

/// HOL-SEC-264, the joiner's wait (DESIGN sections 41, 49).
#[cfg(test)]
mod sec264_wait_tests {
    use super::super::sealed_box;
    use super::super::ws_client::WsCommand;
    use super::*;

    struct Kit {
        _dir: crate::test_tmp::TestDir,
        crdt: CrdtStore,
        tx: tokio::sync::mpsc::UnboundedSender<WsCommand>,
        rx: tokio::sync::mpsc::UnboundedReceiver<WsCommand>,
        master: crate::identity::native_identity::NativeKeypair,
        sid: String,
        lock: super::super::join_lock::VerifiedLock,
    }

    fn kit() -> Kit {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let crdt = CrdtStore::open(dir.path().join("w.db").to_string_lossy().to_string(), "wait".into()).expect("crdt store");
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        // A self-certifying server and its owner's first lock, as the relay holds it.
        let owner = crate::crdt::testkeys::keys(65).0;
        let nonce = "00112233445566778899aabbccddeeff";
        let sid = crate::crdt::anchor::derive_server_id(&owner.peer_id(), nonce);
        let base = super::super::join_lock::mint_owner_base(&sid, 1, &owner, Some(nonce), &crate::crdt::testkeys::keys(66).0).expect("lock");
        let lock = super::super::join_lock::VerifiedLock { links: vec![base.link], checked_at: std::time::Instant::now() };
        assert!(super::super::join_lock::verify_chain(&sid, &lock.links, None).is_some(), "precondition: the lock verifies");
        Kit { _dir: dir, crdt, tx, rx, master: crate::crdt::testkeys::keys(64).0, sid, lock }
    }

    /// A parked join of ours whose live window ended, its ring copy already deposited.
    fn parked(k: &Kit) -> PendingJoin {
        let invite = sealed_box::new_secret().expect("invite");
        let mut p = PendingJoin {
            requested_at: 5,
            opened_at: 5,
            parked: true,
            last_deposited_at: 1,
            join_key: Some(sealed_box::key_to_text(&sealed_box::public_of(&invite))),
            reply_secret: super::super::join_lane::ReplySecret::new(),
            lock: Some(k.lock.clone()),
            ..Default::default()
        };
        p.ask_again(&k.sid, 5, &k.master);
        p
    }

    /// Every ask and withdrawal copy the node sent: (live, ring).
    fn sent(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>) -> (usize, usize) {
        let (mut live, mut ring) = (0, 0);
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                WsCommand::SendDirect { .. } | WsCommand::SendToRoom { .. } => live += 1,
                WsCommand::SendToRoomTopic { .. } => ring += 1,
                _ => {}
            }
        }
        (live, ring)
    }

    fn lock_reads(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>) -> usize {
        let mut n = 0;
        while let Ok(cmd) = rx.try_recv() {
            n += usize::from(matches!(cmd, WsCommand::LockGet { .. }));
        }
        n
    }

    #[test]
    fn the_wait_doubles_from_15_minutes_to_6_hours_with_full_jitter() {
        use crate::crdt::limits::{join_wait_cap_ms, join_wait_ms, JOIN_WAIT_MAX_STEP};
        let min = 60 * 1000;
        let caps: Vec<u64> = (0..=JOIN_WAIT_MAX_STEP + 2).map(|s| join_wait_cap_ms(s) / min).collect();
        assert_eq!(caps, vec![15, 30, 60, 120, 240, 360, 360, 360]);
        for step in 0..=JOIN_WAIT_MAX_STEP {
            assert_eq!(join_wait_ms(step, 0), 0, "full jitter starts at no wait");
            assert_eq!(join_wait_ms(step, join_wait_cap_ms(step)), join_wait_cap_ms(step), "the cap itself is a draw");
            assert!(join_wait_ms(step, u64::MAX) <= join_wait_cap_ms(step), "a draw past the cap");
        }
        let mut p = PendingJoin::default();
        for want in [1, 2, 3, 4, 5, 5] {
            let cap = join_wait_cap_ms(p.wait_step);
            p.start_wait(1_000);
            assert!(p.next_ask_at >= 1_000 && p.next_ask_at <= 1_000 + cap as i64, "a wait past its cap");
            assert_eq!(p.wait_step, want, "each unanswered wait steps once, up to the cap");
        }
    }

    /// Condition 6: a parked join sends no live ask on any path while it waits; the
    /// reconnect's first lock read deposits nothing new and asks nobody.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_reconnect_during_the_wait_sends_no_ask() {
        let mut k = kit();
        let (ev_tx, _ev) = mpsc::channel(8);
        let peers: HashMap<String, std::collections::HashSet<String>> =
            HashMap::from([(k.sid.clone(), std::collections::HashSet::from(["member-dev".to_string()]))]);
        let mut p = parked(&k);
        p.parked = false;
        p.first_sent_at = Some(std::time::Instant::now() - JOIN_RETRY_WINDOW);
        let mut joins = HashMap::from([(k.sid.clone(), p)]);
        handle_check_pending_join_timeout(&mut joins, &ev_tx, &k.tx, &HashMap::new(), "me", "me-dev", k.sid.clone(), false, 5, &k.crdt).await;
        let p = joins.get_mut(&k.sid).unwrap();
        assert!(p.parked && p.waits_to_ask(super::super::types::now_ms()), "an unanswered live window starts no wait");
        sent(&mut k.rx);
        send_pending_request(&k.tx, &k.sid, "me-dev", p, "member-dev");
        assert_eq!(sent(&mut k.rx), (0, 0), "a member coming into the room was asked inside the wait");
        let (cmd_tx, _cmd_rx) = mpsc::channel(8);
        handle_retry_pending_join(&mut joins, &k.tx, &peers, &cmd_tx, "me-dev", k.sid.clone(), 5, true);
        assert_eq!(sent(&mut k.rx), (0, 0), "the coordinator retry asked inside the wait");
        let links = joins[&k.sid].lock.clone().unwrap().links;
        joins.get_mut(&k.sid).unwrap().lock = None;
        handle_join_lock_chain(&mut joins, &k.tx, &peers, &k.crdt, "me-dev", &k.sid, links.clone(), true);
        assert_eq!(sent(&mut k.rx), (0, 0), "the reconnect's first lock read asked inside the wait");
        // Control: once the wait is over the same read asks the room and its member.
        let p = joins.get_mut(&k.sid).unwrap();
        p.next_ask_at = super::super::types::now_ms() - 1;
        p.lock = None;
        handle_join_lock_chain(&mut joins, &k.tx, &peers, &k.crdt, "me-dev", &k.sid, links, true);
        assert_eq!(sent(&mut k.rx), (2, 0), "control: a first read with no wait running asks");
        send_pending_request(&k.tx, &k.sid, "me-dev", joins.get_mut(&k.sid).unwrap(), "member-dev");
        assert_eq!(sent(&mut k.rx), (1, 0), "control: a member coming in is asked once no wait runs");
    }

    /// Condition 6: the wait is in the row, so a restart keeps it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn the_wait_survives_a_restart() {
        let k = kit();
        let mut p = parked(&k);
        p.start_wait(1_000);
        p.start_wait(1_000);
        let at = p.next_ask_at;
        save_pending_join(&k.crdt, &k.sid, &p, "pending", "");
        let row = k.crdt.load_pending_join(k.sid.clone()).await.expect("the row");
        assert_eq!((row.next_ask_at, row.wait_step), (at, 2), "the row lost the wait");
        p.leaving = Some(LeaveWait::new(2_000));
        let row = pending_join_row(&k.sid, &p, LEAVING_ROW, "");
        assert_eq!(row.next_ask_at, 0, "a leaving row carries a wait");
    }

    /// Conditions 1 and 6, section 49: a wait that runs out reads the lock, then asks once
    /// live under a new nonce with a withdrawal signed for it; no ring copy, no
    /// `reasked_for`, and the next wait is longer. A second wait under the same lock asks again.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_waiting_join_reasks_through_the_lock_without_a_ring_deposit() {
        let mut k = kit();
        let peers: HashMap<String, std::collections::HashSet<String>> =
            HashMap::from([(k.sid.clone(), std::collections::HashSet::from(["member-dev".to_string()]))]);
        let mut joins = HashMap::from([(k.sid.clone(), parked(&k))]);
        let now = super::super::types::now_ms();
        ask_waiting_joins_again(&mut joins, &k.tx, &k.crdt, &k.master, now);
        assert!(joins[&k.sid].next_ask_at > 0 && lock_reads(&mut k.rx) == 0, "a parked join with no wait running starts one, asking nothing");
        for round in 1..=2 {
            let before = joins[&k.sid].clone();
            let due = joins[&k.sid].next_ask_at.max(now) + 1;
            ask_waiting_joins_again(&mut joins, &k.tx, &k.crdt, &k.master, due);
            let p = &joins[&k.sid];
            assert_eq!(lock_reads(&mut k.rx), 1, "round {round}: the re-ask did not read the lock first");
            assert!(p.requested_at > before.requested_at, "round {round}: the re-ask kept its old nonce");
            assert_eq!(p.withdrawal.as_ref().map(|w| w.at), Some(p.requested_at), "round {round}: the withdrawal names an older nonce");
            assert_eq!(p.reasked_for, None, "round {round}: the re-ask spent the stale-door re-ask");
            assert!(p.wait_step > before.wait_step && p.next_ask_at > due, "round {round}: no next wait");
            let links = p.lock.clone().unwrap().links;
            handle_join_lock_chain(&mut joins, &k.tx, &peers, &k.crdt, "me-dev", &k.sid, links.clone(), false);
            assert_eq!(sent(&mut k.rx), (1, 0), "round {round}: the re-ask went other than once, live");
            handle_join_lock_chain(&mut joins, &k.tx, &peers, &k.crdt, "me-dev", &k.sid, links, false);
            assert_eq!(sent(&mut k.rx), (0, 0), "round {round}: one wait's end asked twice");
        }
    }

    /// Section 49: a give-up while waiting withdraws at once; a leaving row never waits and
    /// its owed ask still goes.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_give_up_while_waiting_withdraws_at_once_and_a_leaving_row_never_waits() {
        let mut k = kit();
        let mut p = parked(&k);
        p.next_ask_at = super::super::types::now_ms() + 3_600_000;
        assert!(super::super::join_lane::withdraw(&k.tx, &k.sid, "me-dev", &mut p), "the withdrawal waited for the wait");
        assert_eq!(sent(&mut k.rx), (1, 1), "the withdrawal goes into the ring and live");
        let mut leaving = parked(&k);
        let mut wait = LeaveWait::new(1);
        wait.ask_on_lock = true;
        leaving.leaving = Some(wait);
        leaving.next_ask_at = super::super::types::now_ms() + 3_600_000;
        assert!(!leaving.waits_to_ask(super::super::types::now_ms()), "a leaving join waits");
        leaving.next_ask_at = 0;
        leaving.start_wait(1);
        assert_eq!(leaving.next_ask_at, 0, "a leaving join started a wait");
        send_pending_request(&k.tx, &k.sid, "me-dev", &mut leaving, "member-dev");
        assert_eq!(sent(&mut k.rx), (1, 0), "the leave's owed ask waited");
        let mut joins = HashMap::from([(k.sid.clone(), leaving)]);
        ask_waiting_joins_again(&mut joins, &k.tx, &k.crdt, &k.master, i64::MAX);
        assert_eq!(joins[&k.sid].next_ask_at, 0, "the tick gave a leaving join a wait");
        // A sibling's announce and a re-entry sign no ask of ours: they never wait.
        for unasked in [PendingJoin { from_sibling: true, ..parked(&k) }, PendingJoin { reentry: true, ..parked(&k) }] {
            let mut p = unasked;
            p.start_wait(1);
            p.next_ask_at = i64::MAX;
            assert!(!p.waits_to_ask(0) && !p.waits_to_ask(i64::MAX - 1), "a join that signs no ask waited");
        }
    }

    /// Dec 5 span cap: a member below staff refuses an over-cap rejoin with `rejoin_limit`
    /// but leaves the ask open, so it writes no ring resolution: members reading the ring
    /// would skip the parked copy a moderator or the owner may still admit.
    #[test]
    fn a_refusal_that_leaves_the_ask_open_writes_no_ring_resolution() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let secret = sealed_box::new_secret().expect("door");
        let door = sealed_box::public_of(&secret);
        let invite = sealed_box::public_of(&sealed_box::new_secret().expect("invite"));
        let reply = sealed_box::key_to_text(&sealed_box::public_of(&sealed_box::new_secret().expect("reply")));
        let answer = super::super::join_lane::Answer {
            server_id: "srv",
            our_device: "me-dev",
            door: Some((1, door, secret)),
            invite: Some(invite),
            joiner_device: "joiner-dev",
            joiner_master: "joiner",
            reply_key: &reply,
            requested_at: 7,
            join_ring: "~join".into(),
        };
        let sent = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>| {
            let (mut live, mut ring) = (0, 0);
            while let Ok(cmd) = rx.try_recv() {
                match cmd {
                    WsCommand::SendDirect { .. } => live += 1,
                    WsCommand::SendToRoomTopic { .. } => ring += 1,
                    _ => {}
                }
            }
            (live, ring)
        };
        send_join_rejection(&tx, &answer, super::super::join_verdict::REJOIN_LIMIT, false, 60);
        assert_eq!(sent(&mut rx), (1, 0), "a refusal that leaves the ask open resolved it in the ring");
        send_join_rejection(&tx, &answer, "banned", true, 60);
        assert_eq!(sent(&mut rx), (1, 2), "control: a settling refusal resolves the ask for members and the joiner");
    }

    /// A recovered owner device's keyed re-entry (F5) is never starved by the wait: an
    /// unanswered live window parks it with no wait, the tick gives it none, and the next
    /// member to arrive is asked at once.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_restore_reentry_is_never_starved_by_the_wait() {
        let mut k = kit();
        let (ev_tx, _ev) = mpsc::channel(8);
        let mut p = PendingJoin { reentry: true, ..parked(&k) };
        p.parked = false;
        p.first_sent_at = Some(std::time::Instant::now() - JOIN_RETRY_WINDOW);
        let mut joins = HashMap::from([(k.sid.clone(), p)]);
        handle_check_pending_join_timeout(&mut joins, &ev_tx, &k.tx, &HashMap::new(), "me", "me-dev", k.sid.clone(), false, 5, &k.crdt).await;
        assert!(joins[&k.sid].parked, "precondition: the live window ended unanswered");
        assert_eq!(joins[&k.sid].next_ask_at, 0, "the park gave a re-entry a wait");
        ask_waiting_joins_again(&mut joins, &k.tx, &k.crdt, &k.master, i64::MAX);
        assert_eq!(joins[&k.sid].next_ask_at, 0, "the tick gave a re-entry a wait");
        sent(&mut k.rx);
        send_pending_request(&k.tx, &k.sid, "me-dev", joins.get_mut(&k.sid).unwrap(), "member-dev");
        assert_eq!(sent(&mut k.rx), (1, 0), "a member arriving after the park was not asked");
    }

    /// Section 49: any real answer (a refusal, an answer from an older door) starts the
    /// waits over.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_real_answer_clears_the_wait() {
        let k = kit();
        let (ev_tx, _ev) = mpsc::channel(8);
        let mut p = parked(&k);
        p.start_wait(super::super::types::now_ms());
        p.start_wait(super::super::types::now_ms());
        let mut joins = HashMap::from([(k.sid.clone(), p.clone())]);
        handle_join_refused(&mut joins, &ev_tx, &k.crdt, k.sid.clone(), "banned".into()).await;
        assert_eq!((joins[&k.sid].next_ask_at, joins[&k.sid].wait_step), (0, 0), "a refusal kept the wait");
        reask_join(&k.tx, &HashMap::new(), &k.crdt, &k.sid, "me-dev", &k.master, &mut p, false, false);
        assert_eq!((p.next_ask_at, p.wait_step), (0, 0), "an answer from an older door kept the wait");
    }
}
