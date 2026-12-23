use std::collections::{HashMap, HashSet};

use tokio::sync::mpsc;

use crate::crypto::{CryptoStore, MlsManager, OlmManager};
use crate::crdt::server_state::ServerState;
use crate::storage::ChannelInsert;
use crate::storage::messages::{AddOutcome, StampLimit};
use super::crypto_handler::{
    link_preview_digest, sign_message, sign_message_versioned,
    verify_message_signature, verify_message_signature_v2, PkCache, SignedExtras,
    peer_is_reachable, send_mls_broadcast_topic, send_encrypted_message,
    send_message_to_peer,
};
use super::types::*;

/// Owned v2-signature extras loaded from an EXISTING message row. Edit and
/// delete signatures bind the same structural fields as the original message, so
/// SIGN sites load them from the signer's row and live VERIFY sites reconstruct
/// them from the receiver's row: both ends agree by construction. A missing row
/// degrades to mid-only extras, which fails unless the signer saw no row either.
#[derive(Clone)]
pub(crate) struct RowExtras {
    pub text: Option<String>,
    /// The row's own date (never its edit's).
    pub timestamp: Option<i64>,
    pub reply_to: Option<String>,
    pub file_id: Option<String>,
    pub order_us: Option<i64>,
    pub lp_digest: Option<String>,
    pub album: Option<String>,
    pub blob_pin: Option<String>,
    pub ext: Option<crate::node::signed_ext::SignedExt>,
}

impl RowExtras {
    pub(crate) fn load_channel(store: &crate::storage::MessageStore, mid: &str) -> Self {
        Self::from_row(store.get_channel_message_sig_row(mid))
    }

    pub(crate) fn load_dm(store: &crate::storage::MessageStore, mid: &str) -> Self {
        Self::from_row(store.get_dm_message_sig_row(mid))
    }

    fn from_row(row: Option<crate::storage::messages::MessageSigRow>) -> Self {
        let Some(r) = row else {
            return Self { text: None, timestamp: None, reply_to: None, file_id: None, order_us: None, lp_digest: None, album: None, blob_pin: None, ext: None };
        };
        Self {
            lp_digest: r.link_preview.as_ref().map(link_preview_digest),
            text: Some(r.text),
            timestamp: Some(r.timestamp),
            reply_to: r.reply_to_mid,
            file_id: r.file_id,
            order_us: r.order_us,
            album: r.album_id,
            blob_pin: r.blob_pin,
            ext: r.ext,
        }
    }

    pub(crate) fn as_signed<'a>(&'a self, mid: &'a str) -> SignedExtras<'a> {
        SignedExtras {
            mid: Some(mid),
            reply_to: self.reply_to.as_deref(),
            file_id: self.file_id.as_deref(),
            order_us: self.order_us,
            lp_digest: self.lp_digest.as_deref(),
            album: self.album.as_deref(),
            blob_pin: self.blob_pin.as_deref(),
            ext: self.ext.as_ref(),
        }
    }
}

// ── Deletion propagation through sync (0.8.4) ────────────────────────
//
// `hidden_at` on a sync item is honored ONLY with the author's own deletion
// signature riding next to it. REJECT-ABSENT: a bare hidden flag is a
// forge-a-deletion and censorship primitive, so it is DROPPED, and there is
// deliberately no tolerate-absent fallback, because tolerating absence reopens
// the gap via omit-the-sig. The cost is that ancient unsigned deletions no
// longer propagate. Deletes are SELF-ONLY, so the author is derived from the
// RECEIVER'S ROW, never from item fields the responder controls.

/// Outbound half: the `(hidden_at, hidden_sig, hidden_pk)` triple for a sync item
/// built from row `mid`. Prefers the proof's own `deleted_at` over a drifted row
/// `hidden_at`, so the served pair is always the one the author signed. A hidden
/// row with no signed proof is served bare, and receivers drop the flag.
pub(crate) fn deletion_proof_fields(
    store: &crate::storage::MessageStore,
    hidden_at: Option<i64>,
    mid: Option<&str>,
) -> (Option<i64>, Option<String>, Option<String>) {
    let (Some(_), Some(mid)) = (hidden_at, mid) else {
        return (hidden_at, None, None);
    };
    match store.load_deletion_proof(mid) {
        Some((ts, sig, pk)) => (Some(ts), Some(sig), Some(pk)),
        None => (hidden_at, None, None),
    }
}

/// Inbound half (channel): verify and apply one sync-carried deletion. The proof
/// is checked against OUR row (author = row sender resolved to master, extras and
/// text from the row), then stored for onward propagation. Returns true when the
/// row was NEWLY hidden; false = rejected, already hidden, or no such row.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_verified_channel_deletion(
    store: &crate::storage::MessageStore,
    sid: &str,
    cid: &str,
    mid: &str,
    hidden_ts: i64,
    hidden_sig: Option<&str>,
    hidden_pk: Option<&str>,
    pk_cache: &mut PkCache,
) -> bool {
    let already_hidden = store.get_channel_message_hidden_at(mid).is_some();
    // Converged (hidden + proof on file): quiet no-op. An already-hidden row
    // MISSING its proof still runs the verify below, so a valid proof is adopted.
    if already_hidden && store.load_deletion_proof(mid).is_some() {
        return false;
    }
    let (Some(sig), Some(pk)) = (hidden_sig, hidden_pk) else {
        if !already_hidden {
            hollow_log!("[HOLLOW-SECURITY] REJECTED synced deletion of {mid} in {sid}/{cid} — hidden_at without a deletion proof");
        }
        return false;
    };
    // Deletes are SELF-ONLY: only the row's AUTHOR can have signed it.
    let Some(sender) = store.get_channel_message_sender(mid) else {
        return false;
    };
    let signer = super::resolver::resolve(&sender);
    let row = RowExtras::load_channel(store, mid);
    let current_text = row.text.clone().unwrap_or_default();
    if !verify_message_signature_v2(
        &signer, Some(sig), Some(pk), "ch-delete", &format!("{sid}:{cid}"),
        hidden_ts, &row.as_signed(mid), &current_text, pk_cache,
    ) {
        if !already_hidden {
            hollow_log!("[HOLLOW-SECURITY] REJECTED synced deletion of {mid} in {sid}/{cid} (signer {signer}) — deletion signature INVALID");
        }
        return false;
    }
    // Synced: judged by our clock now, so a date refused live lands once it has passed.
    let landed = store.set_channel_message_hidden_verified(mid, hidden_ts, sig, pk, StampLimit::stored_now());
    landed == Ok(true) && !already_hidden
}

/// Inbound half (DM): like [`apply_verified_channel_deletion`], but signer and
/// context come from the ROW's direction. `is_mine` comes from OUR row: taking it
/// from the item's `mine` flag would let a friend "delete" OUR message with THEIR
/// OWN valid signature. Signer = the deleter's master, context = the other party.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_verified_dm_deletion(
    store: &crate::storage::MessageStore,
    local_master: &str,
    mid: &str,
    hidden_ts: i64,
    hidden_sig: Option<&str>,
    hidden_pk: Option<&str>,
    pk_cache: &mut PkCache,
) -> bool {
    let already_hidden = store.get_dm_message_hidden_at(mid).is_some();
    if already_hidden && store.load_deletion_proof(mid).is_some() {
        return false;
    }
    let (Some(sig), Some(pk)) = (hidden_sig, hidden_pk) else {
        if !already_hidden {
            hollow_log!("[HOLLOW-SECURITY] REJECTED synced DM deletion of {mid} — hidden_at without a deletion proof");
        }
        return false;
    };
    let Some(is_mine) = store.get_dm_message_is_mine(mid) else {
        return false;
    };
    let row_peer = super::resolver::resolve(
        &store.get_dm_message_peer(mid).unwrap_or_default(),
    );
    let (signer, ctx) = if is_mine {
        // We authored + deleted it; we signed ctx = the conversation peer.
        (local_master.to_string(), row_peer)
    } else {
        // The peer authored + deleted it; they signed ctx = us.
        (row_peer, local_master.to_string())
    };
    let row = RowExtras::load_dm(store, mid);
    let current_text = row.text.clone().unwrap_or_default();
    if !verify_message_signature_v2(
        &signer, Some(sig), Some(pk), "dm-delete", &ctx,
        hidden_ts, &row.as_signed(mid), &current_text, pk_cache,
    ) {
        if !already_hidden {
            hollow_log!("[HOLLOW-SECURITY] REJECTED synced DM deletion of {mid} (signer {signer}) — deletion signature INVALID");
        }
        return false;
    }
    let landed = store.set_dm_message_hidden_verified(mid, hidden_ts, sig, pk, StampLimit::stored_now());
    landed == Ok(true) && !already_hidden
}

// ── 1. SendMessage (DM) ──────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_send_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    // THIS device's keypair — signs the Olm KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    text: String,
    message_id: String,
    reply_to_mid: Option<String>,
    link_preview: Option<LinkPreviewRef>,
    // What our profile audience gives the recipient, asked only when our DM has removals
    // to carry: they ride only where our roster may go (F2).
    audience: &(dyn Fn(&crate::storage::MessageStore) -> super::social::Audience + Sync),
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] SendMessage received for {peer_id_str} mid={message_id}");

    let local_peer = local_peer_str.to_string();
    // Lamport-bumped send stamp (chat_clock.rs), strictly after every message this
    // device has seen, so clock skew cannot sort our reply above the message it
    // answers. The ms `ts` is signed; `order_us` is not, but rides the wire.
    let dm_order_us = crate::chat_clock::next_send_stamp_us();
    let dm_timestamp = dm_order_us / 1000;
    // The v2 signature binds the structured fields exactly as they ride the
    // envelope below, so the receiver reconstructs them from what it persists.
    let lp_digest = link_preview.as_ref().map(link_preview_digest);
    let (blob_pin, msg_ext) = super::signed_ext::new_send_v4(&message_id);
    let extras = SignedExtras {
        mid: Some(&message_id),
        reply_to: reply_to_mid.as_deref(),
        file_id: None,
        order_us: Some(dm_order_us),
        lp_digest: lp_digest.as_deref(),
        album: None,
        blob_pin: blob_pin.as_deref(),
        ext: msg_ext.as_ref(),
    };
    let (sig, pk) = sign_message_versioned(
        bundle_keypair, pub_key_b64, "dm", &peer_id_str, &local_peer,
        dm_timestamp, &extras, &text,
    );
    let recipient_master = super::resolver::resolve(&peer_id_str);
    let rd = super::roster_reach::for_dm(&local_peer, &recipient_master, audience, db_path, db_passphrase);
    let build_dm = |convo: Option<String>| MessageEnvelope::DirectMessage {
        inner: Box::new(DirectMessagePayload {
            text: text.clone(),
            ts: dm_timestamp,
            sig: sig.clone(),
            pk: pk.clone(),
            mid: Some(message_id.clone()),
            reply_to: reply_to_mid.clone(),
            file_id: None,
            link_preview: link_preview.clone(),
            convo,
            order_us: Some(dm_order_us),
            album: None,
            rd: rd.clone(),
            blob_pin: blob_pin.clone().map(Box::new),
            msg_ext: msg_ext.clone().map(Box::new),
        }),
    };
    let envelope_json = serde_json::to_string(&build_dm(None))
        .unwrap_or_else(|_| text.clone());
    // Sibling self-echo variant carries the recipient master as the conversation
    // key, so our other device files it under the right thread (not under us).
    let sibling_envelope_json = serde_json::to_string(&build_dm(Some(recipient_master.clone())))
        .unwrap_or_else(|_| text.clone());

    // Same Rust-generated timestamp as sent, so DM sync timestamps agree.
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            let _ = store.insert_dm(
                &local_peer, &peer_id_str, &text, true, dm_timestamp,
                sig.as_deref(), pk.as_deref(), Some(&message_id),
                reply_to_mid.as_deref(), None, Some(dm_order_us), None,
                crate::storage::messages::RowV4::of(&extras),
            );
            if let Some(lp) = &link_preview {
                if let Ok(lp_json) = serde_json::to_string(lp) {
                    let _ = store.update_link_preview(&message_id, &lp_json);
                }
            }
        }
    }

    // ── Multi-device fan-out (Phase 6, Step 3) ──────────────────────────
    // `peer_id_str` is the recipient's MASTER (what the friend list keys on), but
    // Olm sessions, `pending_messages` and room membership are keyed by DEVICE, so
    // encrypting to the bare master would hit no session. An empty device set
    // falls back to the master id, which is the pre-multi-device behaviour.
    //
    // We ALSO fan out to our OWN other online devices, so a DM typed on one device
    // appears live on the sibling; the local insert above already keyed the
    // sending device's UI on the master.
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        Some(&sibling_envelope_json),
        db_path, db_passphrase,
    ).await;

    // Hydrate the optimistic Dart entry with sig/pk so the
    // Message Proof dialog shows VERIFIED without a restart.
    let _ = event_tx.send(NetworkEvent::MessageSent {
        to_peer: peer_id_str.clone(),
        message_id: message_id.clone(),
        timestamp: dm_timestamp,
        signature: sig.clone(),
        public_key: pk.clone(),
    }).await;
}

/// Expand a recipient MASTER id into its device set (plus our own siblings for
/// self fan-out) and deliver one already-signed DM envelope to each. A recipient
/// with no ingested device list resolves to an empty set and the master id is used
/// as-is. Used by every DM send path: message, edit, delete, reactions.
///
/// `pending_messages` is keyed per DEVICE, so a queued envelope drains to the
/// right device. The caller owns the local DB write and UI event, both master-keyed.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn fan_out_dm_envelope(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    local_peer_str: &str,
    // THIS device's identity — signs the KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    recipient_master: &str,
    envelope_json: &str,
    // For DirectMessage sends, a variant with `convo` set to `recipient_master`,
    // delivered to OUR OWN siblings so they file the echo under the right
    // conversation. `None` for edit/delete/reaction, which resolve it by mid.
    sibling_envelope_json: Option<&str>,
    db_path: &str,
    db_passphrase: &str,
) {
    // The recipient's devices always get the plain envelope. The target set is the
    // persisted device list UNION the devices CURRENTLY in the DM room that resolve
    // to this master: the live room is authoritative, because a stale or
    // ghost-polluted list would deliver only to a dead id and skip the connected
    // device ("first message lost, peer shows offline").
    let dm_room = dm_room_code(local_peer_str, recipient_master);
    // Self-DM ("Saved messages"): the recipient IS us, so there is no other party
    // and the recipient-branch fallback would queue a dead envelope under the bare
    // master forever. Our own siblings still get their copy below.
    let self_dm = super::resolver::same_identity(local_peer_str, recipient_master);
    let recipient_devices = if self_dm {
        Vec::new()
    } else {
        collect_target_devices(
            ws_room_peers, Some(olm), &dm_room, recipient_master, recipient_master, /*exclude*/ None,
        )
    };
    if !self_dm
        && super::roster_reach::hold_for_stale_roster(
            ws_cmd_tx, cmd_tx, ws_room_peers, device_peer_id, recipient_master, &recipient_devices, &dm_room,
            db_path, db_passphrase,
            || super::roster_reach::HeldDm::Envelope {
                envelope_json: envelope_json.to_string(),
                sibling_json: sibling_envelope_json.map(str::to_string),
            },
        ) == super::roster_reach::Gate::Held
    {
        return;
    }
    // A storage node offer names an endpoint: only devices the roster counts get it (S3).
    let recipient_devices = super::node_offer_wire::offer_envelope_audience(
        envelope_json, recipient_master, recipient_devices, db_path, db_passphrase,
    );
    for device_peer in &recipient_devices {
        send_dm_to_device(
            olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
            pending_messages, key_request_in_flight,
            device_keypair, device_peer_id,
            device_peer, envelope_json, &dm_room, /*is_sibling*/ false,
        ).await;
    }

    // Our own siblings get the convo-tagged variant when one is supplied, same
    // live-union logic, excluding THIS device (never echo to ourselves).
    let own_master = super::resolver::resolve(local_peer_str);
    let sibling_json = sibling_envelope_json.unwrap_or(envelope_json);
    // Offline siblings included (#90): backfill alone needs the two devices, or
    // the friend, online at the same time.
    let mut siblings: HashSet<String> = collect_target_devices(
        ws_room_peers, Some(olm), &dm_room, &own_master, "", /*exclude*/ Some(device_peer_id),
    ).into_iter().collect();
    // ALSO union peers in our `inbox:{master}` room. A freshly-linked sibling joins
    // the inbox room immediately but may not have joined this DM room yet when we
    // send our FIRST message, so the DM-room union alone misses it and the echo
    // goes to a stale ghost id from the stored device list.
    let inbox_room = format!("inbox:{own_master}");
    if let Some(peers) = ws_room_peers.get(&inbox_room) {
        for p in peers {
            if p != device_peer_id && super::resolver::resolve(p) == own_master {
                siblings.insert(p.clone());
            }
        }
    }
    siblings.remove(&own_master);
    let siblings = super::node_offer_wire::offer_envelope_audience(
        sibling_json, &own_master, siblings.into_iter().collect(), db_path, db_passphrase,
    );
    for sibling in &siblings {
        if recipient_devices.contains(sibling) {
            continue;
        }
        send_dm_to_device(
            olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
            pending_messages, key_request_in_flight,
            device_keypair, device_peer_id,
            sibling, sibling_json, &dm_room, /*is_sibling*/ true,
        ).await;
    }
}

/// Log the devices a DM that a stale roster held goes to once released: the one fan-out
/// whose targets a roster trade may have changed.
pub(crate) fn log_released_fan_out(
    olm: &OlmManager,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_peer_str: &str,
    recipient_master: &str,
) {
    let dm_room = dm_room_code(local_peer_str, recipient_master);
    let devices = collect_target_devices(ws_room_peers, Some(olm), &dm_room, recipient_master, recipient_master, None);
    hollow_log!("[HOLLOW-DM] Held DM fan-out to {recipient_master}: {}", devices.join(", "));
}

/// Build the set of device peer_ids to fan a DM out to for one master identity.
///
/// LIVENESS-FILTERED: a stored device id is targeted ONLY if it is reachable, so
/// it has an Olm session OR is currently in a room. A device list accumulates dead
/// ghost ids across re-link cycles (union-merge never prunes), and without this
/// filter the fan-out either room-sends to them, firing a spurious push and unread
/// on the receiver, or queues a KeyRequest forever. A genuinely offline REAL
/// device has a persisted session and still passes.
///
/// The set is UNIONed with every peer currently in `dm_room` that resolves to
/// `master`, because the live room is always authoritative. `fallback_self` is
/// returned only when the whole set is empty (single-device recipient); pass "" to
/// skip it, which is what self fan-out needs. `exclude` drops our own device.
fn collect_target_devices(
    ws_room_peers: &HashMap<String, HashSet<String>>,
    // When Some, also include OFFLINE-but-real devices: a device in the resolver's
    // signed-list view that we hold an Olm session with, so a fully-quit phone
    // gets a relay-buffered copy. None = live-only.
    olm: Option<&OlmManager>,
    dm_room: &str,
    master: &str,
    fallback_self: &str,
    exclude: Option<&str>,
) -> Vec<String> {
    // Stored devices CURRENTLY IN A ROOM. Room presence is the unambiguous liveness
    // test that drops dead ghosts: `has_session` is NOT liveness, since a ghost has
    // a stale persisted session, and it only qualifies the OFFLINE set below.
    let mut set: HashSet<String> = super::resolver::devices_for(master)
        .into_iter()
        .filter(|d| super::crypto_handler::ws_room_for_peer(ws_room_peers, d).is_some())
        .collect();
    // Offline-but-real devices (Step 9A) — see `offline_session_devices`.
    if let Some(olm) = olm {
        set.extend(offline_session_devices(olm, ws_room_peers, master));
    }
    // Union: peers physically in the DM room that resolve to this master (always
    // included — live presence trumps the stored list, and is reachable by definition).
    set.extend(room_peers_of_master(ws_room_peers, dm_room, master));
    if let Some(ex) = exclude {
        set.remove(ex);
    }
    // Never target the bare master (no device authenticates as it) — except the
    // single-device fallback below, where master == device id by definition.
    set.remove(master);
    if set.is_empty() && !fallback_self.is_empty() {
        return vec![fallback_self.to_string()];
    }
    set.into_iter().collect()
}

/// Offline-but-real devices of one master: a known device NOT in a room that we DO
/// hold an Olm session with. `devices_for` reflects the signed device list minus
/// revoked tombstones, and intersecting with `has_session` drops never-contacted
/// ghosts. These take `send_dm_to_device`'s session+offline branch, so the relay
/// buffers under the device id and pushes its token, and the quit phone's
/// background fetch decrypts the preview. Also the target predicate for the
/// channel-push offline fan-out.
fn offline_session_devices(
    olm: &OlmManager,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    master: &str,
) -> Vec<String> {
    super::resolver::devices_for(master)
        .into_iter()
        .filter(|d| {
            super::crypto_handler::ws_room_for_peer(ws_room_peers, d).is_none()
                && olm.has_session(d)
        })
        .collect()
}

/// Peers currently present in `room` whose identity resolves to `master`.
fn room_peers_of_master(
    ws_room_peers: &HashMap<String, HashSet<String>>,
    room: &str,
    master: &str,
) -> Vec<String> {
    let Some(peers) = ws_room_peers.get(room) else {
        return Vec::new();
    };
    peers
        .iter()
        .filter(|p| super::resolver::resolve(p) == master)
        .cloned()
        .collect()
}

/// Send one already-signed DM envelope to ONE concrete device peer_id: the
/// per-device half of `handle_send_message`, so the master-to-devices loop runs it
/// once per target. `device_peer` is always a real device id (or the master id for
/// a single-device recipient), never a master no device authenticates as.
///
/// Three branches: session + online encrypts and delivers now; session + offline
/// encrypts to the DM room as a push trigger and queues for reconnect; no session
/// queues and fires a KeyRequest.
#[allow(clippy::too_many_arguments)]
async fn send_dm_to_device(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    // THIS device's identity — signs the KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    device_peer: &str,
    envelope_json: &str,
    dm_room: &str,
    // True when `device_peer` is one of OUR OWN siblings rather than the genuine
    // recipient. Online, a sibling is reached through the inbox room instead of
    // the DM room.
    is_sibling: bool,
) {
    // EXACT-device reachability, not the identity-wide `peer_is_reachable`: in a
    // fan-out device A may be online while sibling B is offline, and the
    // identity-wide check would send B's copy down the online path, where
    // `ws_room_for_peer` finds no room for B and DROPS it with no buffering.
    let device_online = super::crypto_handler::ws_room_for_peer(ws_room_peers, device_peer).is_some();

    if !olm.has_session(device_peer) {
        // No session with this device — queue the signed envelope. Drained when
        // the device reconnects (PeerJoined/RoomMembers/KeyBundle).
        queue_dm_key_request(
            ws_cmd_tx, ws_room_peers, pending_messages, key_request_in_flight,
            device_keypair, device_peer_id, device_peer, envelope_json, device_online,
        );
        return;
    }
    if device_online && !is_sibling {
        send_dm_online_recipient(
            olm, crypto_store, event_tx, ws_cmd_tx, pending_messages,
            device_peer, envelope_json, dm_room,
        ).await;
    } else if is_sibling && device_online {
        // Our OWN sibling, online: never the DM room, which it may have left;
        // `ws_room_for_peer` picks our own room or inbox for our devices.
        send_encrypted_message(
            olm, crypto_store, device_peer, envelope_json,
            event_tx, ws_cmd_tx, ws_room_peers,
        ).await;
        queue_pending_envelope(pending_messages, device_peer, envelope_json);
    } else {
        // Offline: the relay buffers the copy and replays it when the device joins
        // the DM room. For a genuine recipient that deposit is also the push
        // trigger; an offline SIBLING's phone lists our devices on the relay's
        // `~dm` no-push filter, so our own message never wakes it.
        send_dm_offline_recipient(olm, crypto_store, ws_cmd_tx, device_peer, envelope_json, dm_room);
        // Also queue for when this device comes back online (push may fail).
        queue_pending_envelope(pending_messages, device_peer, envelope_json);
    }
}

/// Genuine recipient device, online: encrypt into the DETERMINISTIC DM room the
/// caller computed, NOT a `ws_room_for_peer` lookup. When the recipient's device
/// is co-present in more than one of our rooms, the first-match lookup can pick a
/// room they have since left, and the relay then buffers the frame against a room
/// they never rejoin: the one-way DM bug, where sends "succeed" but never arrive.
/// Every device of the FRIEND is a member of dm_room.
///
/// Siblings never take this path: they meet in inbox:{our_master} instead.
#[allow(clippy::too_many_arguments)]
async fn send_dm_online_recipient(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    device_peer: &str,
    envelope_json: &str,
    dm_room: &str,
) {
    match encrypt_dm_wire(olm, crypto_store, device_peer, envelope_json, /*log_prekey*/ true) {
        Ok(frame) => {
            let _ = ws_cmd_tx.send(frame.direct(dm_room.to_string()));
        }
        Err(e) => {
            let _ = event_tx
                .send(NetworkEvent::MessageSendFailed {
                    to_peer: device_peer.to_string(),
                    error: format!("Encryption failed: {e}"),
                })
                .await;
        }
    }
    // ALSO queue for re-delivery on the next session (re)establishment.
    // The relay never ACKs a direct message, and a session we believe is confirmed
    // can be silently dead on the PEER's side, which is acute right after a device
    // link. A DM encrypted on that doomed ratchet is undecryptable and, without
    // this queue, lost forever. The re-key path, PeerJoined and KeyBundle all drain
    // it on a FRESH session, and the receiver dedups by `message_id`. Capped per
    // device, so a long-lived healthy session cannot grow it unbounded.
    const RETRY_QUEUE_CAP: usize = 20;
    let q = pending_messages.entry(device_peer.to_string()).or_default();
    q.push(envelope_json.to_string());
    if q.len() > RETRY_QUEUE_CAP {
        let overflow = q.len() - RETRY_QUEUE_CAP;
        q.drain(0..overflow);
    }
    super::olm_lane::bound_queue(pending_messages, device_peer);
}

/// Session exists but the recipient device is offline: encrypt and send to the DM
/// room anyway, so the relay sees the target is absent and triggers a push. The
/// room is the MASTER-pair room the caller computed and must NOT be recomputed
/// from `device_peer`, which would key the room on a device id.
fn send_dm_offline_recipient(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    device_peer: &str,
    envelope_json: &str,
    dm_room: &str,
) {
    match encrypt_dm_wire(olm, crypto_store, device_peer, envelope_json, /*log_prekey*/ false) {
        Ok(frame) => {
            let _ = ws_cmd_tx.send(frame.direct(dm_room.to_string()));
            hollow_log!("[HOLLOW-PUSH] Sent encrypted DM to offline {device_peer} via DM room (push trigger)");
        }
        Err(e) => {
            hollow_log!("[HOLLOW-PUSH] Encrypt for offline {device_peer} failed: {e}");
        }
    }
}

/// Encrypt one signed DM envelope to one device's Olm session as a frame bound to the
/// save of the ratcheted session (encrypt failure leaves the stored session untouched).
fn encrypt_dm_wire(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    device_peer: &str,
    envelope_json: &str,
    log_prekey: bool,
) -> Result<super::crypto_handler::OlmFrame, String> {
    let (msg_type, ciphertext) = super::olm_lane::encrypt_in_turn(olm, device_peer, envelope_json.as_bytes())
        .map_err(|e| e.to_string())?;
    if log_prekey && msg_type == 0 {
        hollow_log!("[HOLLOW-CRYPTO] Sending PreKey (type 0) to {device_peer}");
    }
    Ok(super::crypto_handler::olm_frame(olm, crypto_store, device_peer, msg_type, &ciphertext, envelope_json))
}

/// Queue one signed envelope under a DEVICE id for silent re-delivery on that
/// device's next session (re)establishment / reconnect drain.
fn queue_pending_envelope(
    pending_messages: &mut HashMap<String, Vec<String>>,
    device_peer: &str,
    envelope_json: &str,
) {
    pending_messages
        .entry(device_peer.to_string())
        .or_default()
        .push(envelope_json.to_string());
    super::olm_lane::bound_queue(pending_messages, device_peer);
}

/// What waits in the resend queue for `device`, taken out of it, after the frames that
/// were due earlier with no room to it (`olm_lane::take_held`). A blocked identity's
/// copies are dropped instead: nothing written before a block reaches it after, even
/// when its device shows up before the node hears of the block.
pub(crate) fn take_queued(pending_messages: &mut HashMap<String, Vec<String>>, device: &str) -> Option<Vec<String>> {
    let mut queued = super::olm_lane::take_held(device);
    queued.extend(pending_messages.remove(device).unwrap_or_default());
    if queued.is_empty() {
        return None;
    }
    if super::blocklist::is_blocked(device) {
        hollow_log!("[HOLLOW-FRIENDS] Dropped {} queued message(s) for blocked {device}", queued.len());
        return None;
    }
    Some(queued)
}

/// Drop every resend queue a blocked identity's device holds.
pub(crate) fn drop_blocked_queues(pending_messages: &mut HashMap<String, Vec<String>>) {
    pending_messages.retain(|device, _| !super::blocklist::is_blocked(device));
}

/// No Olm session with this device — queue the signed envelope (drained on
/// PeerJoined/RoomMembers/KeyBundle) and fire a throttled KeyRequest.
#[allow(clippy::too_many_arguments)]
fn queue_dm_key_request(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    // THIS device's identity — signs the KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    device_peer: &str,
    envelope_json: &str,
    device_online: bool,
) {
    queue_pending_envelope(pending_messages, device_peer, envelope_json);

    let req_fresh = key_request_in_flight
        .get(device_peer)
        .is_some_and(|t| t.elapsed() < std::time::Duration::from_secs(10));
    if !req_fresh {
        hollow_log!("[HOLLOW-SWARM] No session for {device_peer}, sending KeyRequest");
        // Only mark in-flight if we actually sent it — exact-device presence
        // gates the send, so don't strand the timestamp on an offline device.
        if device_online {
            send_message_to_peer(
                ws_cmd_tx, ws_room_peers,
                device_peer,
                super::crypto_handler::signed_key_request(
                    device_keypair, device_peer_id, device_peer,
                ),
            );
            key_request_in_flight.insert(device_peer.to_string(), std::time::Instant::now());
        }
    }
}

// ── 2. SendChannelMessage ────────────────────────────────────────────

pub(crate) async fn handle_send_channel_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    server_id: String,
    channel_id: String,
    text: String,
    message_id: String,
    reply_to_mid: Option<String>,
    link_preview: Option<LinkPreviewRef>,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] SendChannelMessage for channel {channel_id} in server {server_id} mid={message_id}");

    let server = match server_states.get(&server_id) {
        Some(s) => s,
        None => {
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!("Unknown server {server_id}"),
            }).await;
            return;
        }
    };

    // Posting permission + moderation trio gates (mute / media-only / slow mode).
    // Receivers drop violations too — these are the cooperative-client fast-fail path.
    if let Some(message) = channel_send_gate_error(
        server, local_peer_str, &server_id, &channel_id, db_path, db_passphrase,
    ).await {
        let _ = event_tx.send(NetworkEvent::Error { message }).await;
        return;
    }

    let local_peer = local_peer_str.to_string();

    // Lamport-bumped send stamp — see the DM send / chat_clock.rs.
    let order_us = crate::chat_clock::next_send_stamp_us();
    let timestamp = order_us / 1000;

    // The v2 signature binds the structured fields the envelope carries:
    // mid/reply_to/link_preview/order_us.
    let lp_digest = link_preview.as_ref().map(link_preview_digest);
    let (blob_pin, msg_ext) = super::signed_ext::new_send_v4(&message_id);
    let extras = SignedExtras {
        mid: Some(&message_id),
        reply_to: reply_to_mid.as_deref(),
        file_id: None,
        order_us: Some(order_us),
        lp_digest: lp_digest.as_deref(),
        album: None,
        blob_pin: blob_pin.as_deref(),
        ext: msg_ext.as_ref(),
    };
    let (sig, pk) = sign_message_versioned(
        bundle_keypair, pub_key_b64, "ch", &format!("{}:{}", server_id, channel_id),
        &local_peer, timestamp, &extras, &text,
    );
    let dev = super::post_proof::sign(device_keypair, &super::post_proof::Version {
        sid: &server_id, cid: &channel_id, sender: &local_peer, ts: timestamp, edited_at: None, text: &text, x: &extras,
    });

    // Wire bytes as broadcast to the room, re-delivered to OFFLINE members via
    // targeted 0x09 frames. The MLS ciphertext is decryptable by any member, so one
    // encryption serves both paths. None on the legacy Olm
    // fan-out, where pairwise sessions cannot pre-encrypt without burning ratchets.
    let offline_wire_bytes: Option<OfflineCopy> = {
        let envelope = MessageEnvelope::ChannelMessage {
            inner: Box::new(ChannelMessagePayload {
                sid: server_id.clone(),
                cid: channel_id.clone(),
                text: text.clone(),
                ts: timestamp,
                sig: sig.clone(),
                pk: pk.clone(),
                mid: Some(message_id.clone()),
                reply_to: reply_to_mid.clone(),
                file_id: None,
                link_preview: link_preview.clone(),
                order_us: Some(order_us),
                album: None,
                dev: dev.clone(),
                blob_pin: blob_pin.clone().map(Box::new),
                msg_ext: msg_ext.clone().map(Box::new),
            }),
        };
        broadcast_channel_envelope(
            olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
            server, local_peer_str, &server_id, &channel_id, &envelope,
            "Encrypt failed, falling back to Olm", /*bootstrap_subgroup*/ true,
        ).await
    };

    // Replied-to message's author (MASTER id, from our own store) — shared by
    // the room hint and the offline push fan-out so mentions-only receivers can
    // gate on "reply to ME", not "reply to anyone" (#42). One store open.
    let reply_author: Option<String> = reply_to_mid.as_deref().and_then(|mid| {
        crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|s| s.get_channel_message_sender(mid))
    });
    let mentions = super::mentions::PostMentions::read(server, &text, reply_author.clone(), || {
        super::mentions::stored_profile_names(db_path, db_passphrase)
    });

    // The notification hint reaches every member, subscribed to the channel or not:
    // over MLS to the whole room, plus an Olm copy to the devices that hold no leaf.
    {
        let restricted = server.channel_uses_subgroup(&channel_id);
        let group = restricted.then_some(channel_id.as_str());
        if mls.as_ref().is_some_and(|m| m.has_group(&group.map_or_else(|| server_id.clone(), |c| crate::crypto::subgroup_id(&server_id, c)))) {
            let envelope = MessageEnvelope::ChannelHint {
                sid: server_id.clone(),
                cid: channel_id.clone(),
                mid: message_id.clone(),
                has_everyone: mentions.everyone,
                mentioned_names: mentions.names.clone(),
                reply_to_sender: reply_author.clone(),
            };
            if let Err(e) = super::crypto_handler::send_mls_broadcast_in(
                mls.as_mut().unwrap(), ws_cmd_tx, &server_id, group, &envelope, crypto_store, Some(server),
            ) {
                hollow_log!("[HOLLOW-MLS] Channel hint broadcast failed: {e}");
            }
        }
        let leafless = match group {
            Some(cid) => super::crypto_handler::leafless_member_devices_where(
                mls, &crate::crypto::subgroup_id(&server_id, cid), server, ws_room_peers, local_peer_str,
                |m| server.can_see_channel(m, cid),
            ),
            None => super::crypto_handler::leafless_member_devices(
                mls, &server_id, server, ws_room_peers, local_peer_str,
            ),
        };
        let hint = HavenMessage::ChannelNotificationHint {
            server_id: server_id.clone(),
            channel_id: channel_id.clone(),
            message_id: message_id.clone(),
            has_everyone: mentions.everyone,
            mentioned_names: mentions.names.clone(),
            is_reply: reply_to_mid.is_some(),
            reply_to_sender: reply_author.clone(),
        };
        if let Some(json) = super::olm_lane::carried_json(&hint) {
            for dev in &leafless {
                super::olm_lane::carry_json(ws_cmd_tx, dev, None, json.clone(), super::olm_lane::NoSession::Drop);
            }
        }
    }

    // ── Offline-member push fan-out (channel push notifications) ─────────
    queue_offline_channel_push(
        olm, ws_cmd_tx, ws_room_peers, server, local_peer_str,
        &server_id, &channel_id, &mentions, &offline_wire_bytes,
    );

    // Persist locally with same timestamp as sent.
    persist_sent_channel_message(
        &server_id, &channel_id, &local_peer, &text, timestamp,
        sig.as_deref(), pk.as_deref(), &message_id,
        reply_to_mid.as_deref(), order_us, &link_preview, dev.as_deref(),
        crate::storage::messages::RowV4::of(&extras),
        db_path, db_passphrase,
    );

    // Hydrate the optimistic Dart entry with sig/pk so the
    // Message Proof dialog shows VERIFIED without a restart.
    let _ = event_tx.send(NetworkEvent::ChannelMessageSent {
        server_id: server_id.clone(),
        channel_id: channel_id.clone(),
        message_id: message_id.clone(),
        timestamp,
        signature: sig.clone(),
        public_key: pk.clone(),
    }).await;
}

/// Cooperative-client fast-fail gates for a channel send: posting permission plus
/// the moderation trio. Receivers drop violations too. Returns the user-facing
/// error for the FIRST failed gate. Async, because the slow-mode check reads the
/// store on the blocking pool (SQLCipher key derivation must not stall the loop).
async fn channel_send_gate_error(
    server: &ServerState,
    local_peer_str: &str,
    server_id: &str,
    channel_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    if !server.can_post_in_channel(local_peer_str, channel_id) {
        return Some("You don't have permission to post in this channel".to_string());
    }
    if let Some(message) = change_send_error(server, local_peer_str, channel_id) {
        return Some(message);
    }
    if server.is_channel_media_only(channel_id) {
        // Standalone text is rejected; captions ride the file send path.
        return Some("This is a media-only channel. Attach an image, GIF, or video".to_string());
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;
    slow_mode_wait_error(
        server, local_peer_str, server_id, channel_id,
        now_ms, db_path, db_passphrase,
    ).await
}

/// Send-side mute and closed-chat gate, the send twin of `live_channel_change_refusal`:
/// `Some(error)` when we are muted on this server or `channel_id`'s chat is off.
/// Shared by the new-message, edit, card and add-reaction paths. Deletes and
/// reaction removals are deliberately NOT gated, because removing your own content
/// is always allowed, and slow mode never applies to them.
pub(crate) fn change_send_error(server: &ServerState, local_peer_str: &str, channel_id: &str) -> Option<String> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if server.is_muted(local_peer_str, now_ms) {
        return Some("You are muted on this server".to_string());
    }
    if !server.channel_chat_open(channel_id) {
        return Some("Text chat is off in this voice room".to_string());
    }
    None
}

/// Slow-mode half of the send gates: an error when our own latest message in the
/// channel is still inside the window. The Mod+ exemption short-circuits BEFORE
/// any store access; the open and query hop onto the blocking pool.
async fn slow_mode_wait_error(
    server: &ServerState,
    local_peer_str: &str,
    server_id: &str,
    channel_id: &str,
    now_ms: i64,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    let slow = server.channel_slow_mode(channel_id);
    if slow == 0 || server.bypasses_slow_mode(local_peer_str) {
        return None;
    }
    let last_ts = latest_own_channel_ts_blocking(server_id, channel_id, db_path, db_passphrase).await?;
    let next_allowed = last_ts + (slow as i64) * 1000;
    if now_ms < next_allowed {
        let wait_s = ((next_allowed - now_ms) + 999) / 1000;
        return Some(format!("Slow mode is on. Wait {wait_s}s before sending again"));
    }
    None
}

/// Our own latest message ts in a channel, read on the blocking pool with owned
/// captures: the store is created and dropped inside the closure, because a
/// rusqlite `Connection` is !Sync and must never be held across an await. A
/// store-open failure returns `None`, so the gate allows.
pub(crate) async fn latest_own_channel_ts_blocking(
    server_id: &str,
    channel_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Option<i64> {
    let sid = server_id.to_string();
    let cid = channel_id.to_string();
    let path = db_path.to_string();
    let pass = db_passphrase.to_string();
    tokio::task::spawn_blocking(move || {
        let store = crate::storage::MessageStore::lease(&path, &pass).ok()?;
        store.latest_own_channel_ts(&sid, &cid)
    })
    .await
    .ok()
    .flatten()
}

/// A channel post's wire bytes for the offline 0x09 copies, with the MLS save they
/// wait on.
type OfflineCopy = (Vec<u8>, Option<crate::crypto::MlsSaved>);

/// Broadcast one channel envelope to the server. MLS path: encrypt once
/// into a single WS topic broadcast; restricted channels encrypt under their own
/// per-channel subgroup. Olm per-device fan-out is the fallback on MLS failure and
/// the pre-bootstrap path. Returns the MLS wire bytes for the offline 0x09 fan-out
/// when the MLS broadcast succeeded. `bootstrap_subgroup` also kicks off subgroup
/// bootstrap on the no-group path, because a client that only edits or reacts must
/// still escape the Olm fallback. Shared driver for send, edit, delete and both
/// reaction ops.
#[allow(clippy::too_many_arguments)]
async fn broadcast_channel_envelope(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server: &ServerState,
    local_peer_str: &str,
    server_id: &str,
    channel_id: &str,
    envelope: &MessageEnvelope,
    mls_fail_log: &str,
    bootstrap_subgroup: bool,
) -> Option<OfflineCopy> {
    let use_subgroup = server.channel_uses_subgroup(channel_id);
    let group_key = if use_subgroup {
        crate::crypto::subgroup_id(server_id, channel_id)
    } else {
        server_id.to_string()
    };
    let use_mls = mls.as_ref().is_some_and(|m| m.has_group(&group_key));
    if use_mls {
        let ring = super::ring_auth::topic(server, channel_id);
        match send_mls_broadcast_topic(mls.as_mut().unwrap(), ws_cmd_tx, server_id, channel_id, &ring, use_subgroup, envelope, crypto_store, Some(server)) {
            Ok((wire_bytes, saved)) => return Some((wire_bytes, Some(saved))),
            Err(e) => {
                hollow_log!("[HOLLOW-MLS] {mls_fail_log}: {e}");
                let envelope_json = serde_json::to_string(envelope).unwrap_or_default();
                olm_fanout_channel_envelope(
                    olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
                    server, channel_id, use_subgroup, &envelope_json,
                ).await;
            }
        }
        return None;
    }
    // Subgroup not bootstrapped (or a legacy server with no MLS group): Olm fan-out
    // to qualifying members, and for a restricted channel send our KeyPackage to
    // the subgroup coordinator so future messages can use it.
    if bootstrap_subgroup && use_subgroup {
        if let Some(mls_mgr) = mls.as_mut() {
            super::crypto_handler::request_subgroup_bootstrap_once(
                mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers, server,
                server_id, channel_id, local_peer_str, mls_bootstrap_requested,
            );
        }
    }
    let envelope_json = serde_json::to_string(envelope).unwrap_or_default();
    olm_fanout_channel_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
        server, channel_id, use_subgroup, &envelope_json,
    ).await;
    None
}

/// Olm fan-out of one channel envelope JSON to every qualifying server member.
/// Olm is per-device: encrypt to EACH online device of the member, our own siblings
/// included (our device is never in `ws_room_peers`). Subgroup channels only fan to
/// members who can see the channel.
#[allow(clippy::too_many_arguments)]
async fn olm_fanout_channel_envelope(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server: &ServerState,
    channel_id: &str,
    use_subgroup: bool,
    envelope_json: &str,
) {
    for member_peer_str in server.members.keys() {
        // Subgroup: only fan to members who qualify for the channel.
        if use_subgroup && !server.can_see_channel(member_peer_str, channel_id) { continue; }
        for dev in crate::node::crypto_handler::online_devices_for(ws_room_peers, member_peer_str) {
            send_encrypted_message(
                olm, crypto_store,
                &dev, envelope_json,
                event_tx,
                ws_cmd_tx, ws_room_peers,
            ).await;
        }
    }
}

/// Offline-member push fan-out. Room and topic broadcasts only reach ONLINE peers,
/// so each offline member gets one targeted 0x09 frame: the same wire bytes the
/// room received, plus the channel and a per-target mention flag the relay filters
/// against that member's registered prefs. The relay never learns server
/// membership, because the SENDER picks the targets from its CRDT. Sync, and may
/// open the `MessageStore` for the reply-author lookup.
#[allow(clippy::too_many_arguments)]
fn queue_offline_channel_push(
    olm: &OlmManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    server: &ServerState,
    local_peer_str: &str,
    server_id: &str,
    channel_id: &str,
    mentions: &super::mentions::PostMentions,
    offline_wire_bytes: &Option<OfflineCopy>,
) {
    // `server.members` is MASTER-keyed (Step 6). Pick masters who are NOT
    // reachable by ANY of their devices, and who aren't us.
    let offline_members: Vec<&String> = server.members.keys()
        .filter(|p| {
            !super::resolver::same_identity(p, local_peer_str)
                && !peer_is_reachable(ws_room_peers, p)
                // Restricted channel (Option B): only members who can see the
                // channel get the ciphertext + push (others can't decrypt it).
                && server.can_see_channel(p, channel_id)
        })
        .collect();
    if offline_members.is_empty() {
        return;
    }
    hollow_log!(
        "[HOLLOW-PUSH] Channel push fan-out: {} offline member(s) for {}/{}",
        offline_members.len(), server_id, channel_id
    );
    let data = match offline_wire_bytes {
        Some((data, _)) => data.clone(),
        // No group to encrypt with: a post nobody can read still leaves a frame, because
        // a woken phone that finds the room empty shows nothing.
        None => serde_json::to_vec(&HavenMessage::MlsChannelMessage {
            server_id: server_id.to_string(),
            body: String::new(),
            channel_id: server.channel_uses_subgroup(channel_id).then(|| channel_id.to_string()),
        })
        .unwrap_or_default(),
    };
    for member in offline_members {
        let mentioned = mentions.include(member);
        // Expand the offline MASTER member into its real DEVICE ids: the relay
        // keys the push token and offline buffer by DEVICE, so targeting the bare
        // master buffers under an id no device authenticates as. The predicate
        // mirrors `offline_session_devices`. A single-device member falls back to
        // the master id, which IS that member's device id.
        let mut targets = offline_session_devices(olm, ws_room_peers, member);
        if targets.is_empty() {
            targets.push(member.clone());
        }
        for target in targets {
            let frame = super::ws_client::WsCommand::SendChannelDirect {
                room_code: server_id.to_string(),
                target_peer: target,
                channel_id: channel_id.to_string(),
                mention: mentioned,
                data: data.clone(),
            };
            let _ = ws_cmd_tx.send(match offline_wire_bytes {
                Some((_, Some(saved))) => super::ws_client::WsCommand::AfterMlsSave { saved: saved.clone(), frame: Box::new(frame) },
                _ => frame,
            });
        }
    }
}

/// Persist our own outgoing channel message locally with the same signed
/// timestamp we sent (no Dart DateTime.now() mismatch). Sync — owns the store.
#[allow(clippy::too_many_arguments)]
fn persist_sent_channel_message(
    server_id: &str,
    channel_id: &str,
    local_peer: &str,
    text: &str,
    timestamp: i64,
    sig: Option<&str>,
    pk: Option<&str>,
    message_id: &str,
    reply_to_mid: Option<&str>,
    order_us: i64,
    link_preview: &Option<LinkPreviewRef>,
    dev: Option<&crate::crdt::operations::DevProof>,
    v4: crate::storage::messages::RowV4<'_>,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return;
    };
    let stored = store.insert_channel_message(
        server_id, channel_id, local_peer, text, true, timestamp,
        sig, pk, Some(message_id),
        reply_to_mid, None, Some(order_us), None, v4,
    );
    if let (Ok(1), Some(dev)) = (stored, dev) {
        let _ = store.set_channel_post_proof(message_id, dev);
    }
    if let Some(lp) = link_preview {
        if let Ok(lp_json) = serde_json::to_string(lp) {
            let _ = store.update_channel_link_preview(message_id, &lp_json);
        }
    }
}

// ── 3. EditChannelMessage ────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_edit_channel_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: String,
    channel_id: String,
    message_id: String,
    new_text: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] EditChannelMessage {message_id} in {server_id}/{channel_id}");

    let server = match server_states.get(&server_id) {
        Some(s) => s,
        None => {
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!("Unknown server {server_id}"),
            }).await;
            return;
        }
    };

    // Moderation gate: mute blocks edits exactly like the new-message send gate,
    // and receivers drop a muted member's edits too. Deletes stay allowed, and
    // slow mode / media-only do not apply to edits.
    if let Some(message) = change_send_error(server, local_peer_str, &channel_id) {
        let _ = event_tx.send(NetworkEvent::Error { message }).await;
        return;
    }

    let local_peer = local_peer_str.to_string();
    let edit_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // Sign the edit over the EDIT timestamp and new text, binding the row's
    // structural fields so receivers verify against the same extras their own row
    // carries. Updated in the same open, which preserves the old text.
    let mut sig = None;
    let mut pk = None;
    let mut edev = None;
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            let row = RowExtras::load_channel(&store, &message_id);
            let extras = row.as_signed(&message_id);
            (sig, pk) = sign_message_versioned(
                bundle_keypair, pub_key_b64, "ch",
                &format!("{}:{}", server_id, channel_id),
                &local_peer, edit_timestamp, &extras, &new_text,
            );
            edev = row.timestamp.and_then(|ts| super::post_proof::sign(device_keypair, &super::post_proof::Version {
                sid: &server_id, cid: &channel_id, sender: &local_peer, ts, edited_at: Some(edit_timestamp), text: &new_text, x: &extras,
            }));
            let _ = store.edit_channel_message(
                &message_id, &new_text, edit_timestamp,
                sig.as_deref(), pk.as_deref(), edev.as_deref(), StampLimit::stored_now(),
            );
        }
    }

    let envelope = MessageEnvelope::EditMessage {
        mid: message_id.clone(),
        text: new_text.clone(),
        ts: edit_timestamp,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: Some(server_id.clone()),
        cid: Some(channel_id.clone()),
        dev: edev.clone(),
    };
    broadcast_channel_envelope(
        olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
        server, local_peer_str, &server_id, &channel_id, &envelope,
        "Edit encrypt failed, falling back to Olm", /*bootstrap_subgroup*/ true,
    ).await;

    let _ = event_tx.send(NetworkEvent::ChannelMessageEdited {
        server_id,
        channel_id,
        message_id,
        new_text,
        edited_at: edit_timestamp,
        signature: sig,
        public_key: pk,
    }).await;
}

// ── 4. EditDmMessage ─────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_edit_dm_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    frame_budget: &mut super::frame_budget::FrameBudget,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    // THIS device's keypair — signs the Olm KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    message_id: String,
    new_text: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] EditDmMessage {message_id} for {peer_id_str}");

    let local_peer = local_peer_str.to_string();
    let edit_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // Sign the edit over the EDIT timestamp and new text, binding the full row
    // rather than just the mid: that is what keeps `rewrite_pending_dm_edits`
    // verifying, since the queued envelope keeps the original
    // mid/reply_to/order_us/link_preview the receiver verifies against.
    let mut sig = None;
    let mut pk = None;
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            let row = RowExtras::load_dm(&store, &message_id);
            (sig, pk) = sign_message_versioned(
                bundle_keypair, pub_key_b64, "dm", &peer_id_str,
                &local_peer, edit_timestamp, &row.as_signed(&message_id), &new_text,
            );
            let _ = store.edit_dm_message(
                &message_id, &new_text, edit_timestamp,
                sig.as_deref(), pk.as_deref(), StampLimit::stored_now(),
            );
        }
    }

    // Update any queued pending message so a later drain sends the edited text.
    // The original was queued PER DEVICE, under device ids rather than the master,
    // so scan every queue.
    rewrite_pending_dm_edits(
        pending_messages.values_mut().flatten().chain(frame_budget.entries_mut()),
        &message_id, &new_text, edit_timestamp, &sig, &pk,
    );

    let envelope = MessageEnvelope::EditMessage {
        mid: message_id.clone(),
        text: new_text.clone(),
        ts: edit_timestamp,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: None,
        cid: None,
        dev: None,
    };
    let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();

    // Deliver the edit to every device of the recipient and our own siblings. A
    // device with no session yet gets the edited conversation via backfill.
    let recipient_master = super::resolver::resolve(&peer_id_str);
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        None, // edit/delete/reaction: sibling resolves convo by mid on receive
        db_path, db_passphrase,
    ).await;

    // Include sig/pk so the in-memory message matches the canonical payload. The
    // DM thread key is the peer's MASTER id (no-op single-device).
    let _ = event_tx.send(NetworkEvent::DmMessageEdited {
        peer_id: super::resolver::resolve(&peer_id_str),
        message_id,
        new_text,
        edited_at: edit_timestamp,
        signature: sig,
        public_key: pk,
    }).await;
}

/// Rewrite every queued copy of an edited DM, in every per-device pending queue and
/// every copy waiting in the frame budget, so a later drain sends the edited text.
fn rewrite_pending_dm_edits<'a>(
    entries: impl Iterator<Item = &'a mut String>,
    message_id: &str,
    new_text: &str,
    edit_timestamp: i64,
    sig: &Option<String>,
    pk: &Option<String>,
) {
    for entry in entries {
        rewrite_pending_entry_if_edited(entry, message_id, new_text, edit_timestamp, sig, pk);
    }
}

/// Replace ONE queued envelope's text in place when it is the DirectMessage
/// being edited. Preserves the original `order_us` (ordering unchanged on edit).
fn rewrite_pending_entry_if_edited(
    entry: &mut String,
    message_id: &str,
    new_text: &str,
    edit_timestamp: i64,
    sig: &Option<String>,
    pk: &Option<String>,
) {
    let Ok(env) = serde_json::from_str::<MessageEnvelope>(entry) else {
        return;
    };
    let MessageEnvelope::DirectMessage { inner } = env else {
        return;
    };
    if inner.mid.as_deref() != Some(message_id) {
        return;
    }
    let updated = MessageEnvelope::DirectMessage {
        inner: Box::new(DirectMessagePayload {
            text: new_text.to_string(),
            ts: edit_timestamp,
            sig: sig.clone(),
            pk: pk.clone(),
            mid: inner.mid.clone(),
            reply_to: inner.reply_to.clone(),
            file_id: inner.file_id.clone(),
            link_preview: inner.link_preview.clone(),
            convo: inner.convo.clone(),
            order_us: inner.order_us, // preserve original ordering on edit
            album: inner.album.clone(),
            rd: inner.rd.clone(),
            blob_pin: inner.blob_pin.clone(),
            msg_ext: inner.msg_ext.clone(),
        }),
    };
    if let Ok(json) = serde_json::to_string(&updated) {
        *entry = json;
        hollow_log!("[HOLLOW-SWARM] Updated pending message {message_id} with edited text");
    }
}

// ── 4b. AttachChannelLinkPreview / AttachDmLinkPreview (issue #45) ───
//
// A card that arrives AFTER its message was sent: the compose box fetches OG
// metadata while the user types, and sending before it landed used to bin it.
//
// Emphatically NOT an edit: the text is untouched, `edited_at` stays null and no
// "(edited)" badge appears. What it shares with an edit is the signature
// obligation, because the v2 payload binds `lp_digest`, so every attach re-signs
// the WHOLE payload with the new digest and ships that signature with the card.

/// The re-signature for an attach, plus the row facts the caller needs to
/// broadcast it. `None` = the row is missing, so there is nothing to attach.
struct AttachSig {
    /// The timestamp the signature binds: the row's `edited_at` when it has one,
    /// else its original `timestamp`. Must match what every verifier reconstructs,
    /// or the row goes unverified the moment a card lands on it.
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
}

/// Re-sign message `mid` for a preview change. `msg_type`/`context` are the same
/// discriminators the original send used, and `row` is the CURRENT row, so the
/// only thing that moves is the link-preview digest.
#[allow(clippy::too_many_arguments)]
fn sign_attached_preview(
    row: &crate::storage::messages::MessageSigRow,
    preview: Option<&LinkPreviewRef>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    msg_type: &str,
    context: &str,
    signer: &str,
    mid: &str,
) -> AttachSig {
    let lp_digest = preview.map(link_preview_digest);
    let extras = SignedExtras {
        mid: Some(mid),
        reply_to: row.reply_to_mid.as_deref(),
        file_id: row.file_id.as_deref(),
        order_us: row.order_us,
        lp_digest: lp_digest.as_deref(),
        album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
    };
    let ts = row.edited_at.unwrap_or(row.timestamp);
    let (sig, pk) = sign_message_versioned(
        bundle_keypair, pub_key_b64, msg_type, context, signer, ts, &extras, &row.text,
    );
    AttachSig { ts, sig, pk }
}

/// The stamp our own card lands under: strictly after the row's last card or edit, so
/// the author's newest card always replaces the one before it on its own row, even
/// within one millisecond or over a sibling's card stamped ahead of our clock.
fn local_card_stamp(floor: Option<i64>) -> i64 {
    super::frame_auth::now_ms().max(floor.unwrap_or(0).saturating_add(1))
}

/// Our device's proof of a reaction our master adds or removes on a channel post.
#[allow(clippy::too_many_arguments)]
fn reaction_proof(device: &crate::identity::native_identity::NativeKeypair, sid: &str, cid: &str, master: &str, mid: &str, emoji: &str, at: i64, add: bool) -> Option<Box<crate::crdt::operations::DevProof>> {
    let master = super::resolver::resolve(master);
    super::post_proof::sign_change(device, &super::post_proof::Change {
        sid, cid, signer: &master, mid, at, kind: super::post_proof::ChangeKind::React { emoji, add },
    })
}

/// Serialize a preview for the `link_preview_json` column. `None` clears it.
fn preview_column(preview: Option<&LinkPreviewRef>) -> Option<String> {
    preview.and_then(|lp| serde_json::to_string(lp).ok())
}

/// The conversation a change names, and the principal its signature proves.
pub(crate) enum RowScope<'a> {
    /// `signer` = the change's verified author.
    Channel { sid: &'a str, cid: &'a str, signer: &'a str },
    /// `convo` = the conversation master; `is_mine` = OUR direction for the change,
    /// which already picked the signer it verified against.
    Dm { convo: &'a str, is_mine: bool },
}

/// Whether a verified change, synced or live, may land on the row its `mid`
/// names. A signature proves who wrote the CHANGE, never that the row it lands on
/// is theirs, so an existing row changes only when it sits in the change's channel
/// or conversation and its author is the change's signer. `true` when there is no
/// row.
///
/// A channel row's author is its sender collapsed to the master, or the key its
/// stored signature names: a row wedged under an unresolvable device id still
/// carries its author's key, which is what lets the sender repair converge it.
pub(crate) fn change_may_touch_row(
    store: &crate::storage::MessageStore,
    scope: &RowScope<'_>,
    mid: Option<&str>,
) -> bool {
    let Some(mid) = mid else { return true };
    let allowed = match *scope {
        RowScope::Channel { sid, cid, signer } => {
            let Some(row) = store.get_channel_message_owner(mid) else { return true };
            channel_owner_allows(&row, sid, cid, signer)
        }
        RowScope::Dm { convo, is_mine } => {
            let Some(row_is_mine) = store.get_dm_message_is_mine(mid) else { return true };
            let row_convo = store.get_dm_message_peer(mid).unwrap_or_default();
            row_is_mine == is_mine && super::resolver::resolve(&row_convo) == convo
        }
    };
    if !allowed {
        hollow_log!("[HOLLOW-SECURITY] REJECTED change to {mid}: the row belongs to another author or conversation");
    }
    allowed
}

/// Whether a live copy of `mid` that stored nothing may still reach the screen as a
/// duplicate: only when a row IS held under it and is this message's (its channel or
/// conversation and author). A different author's copy of a held id, or a refused
/// one, shows nothing (HOL-SEC-300).
pub(crate) fn held_copy_may_show(
    store: &crate::storage::MessageStore,
    scope: &RowScope<'_>,
    mid: Option<&str>,
) -> bool {
    let Some(mid) = mid else { return false };
    match *scope {
        RowScope::Channel { sid, cid, signer } => store
            .get_channel_message_owner(mid)
            .is_some_and(|row| channel_owner_allows(&row, sid, cid, signer)),
        RowScope::Dm { convo, is_mine } => {
            store.get_dm_message_is_mine(mid) == Some(is_mine)
                && store.get_dm_message_peer(mid).is_some_and(|p| super::resolver::resolve(&p) == convo)
        }
    }
}

/// The channel arm of [`change_may_touch_row`] over a row's owner, wherever the row
/// lives: the store, or the node's copy of a row shown from another member's page.
pub(crate) fn channel_owner_allows(owner: &crate::storage::messages::ChannelRowOwner, sid: &str, cid: &str, signer: &str) -> bool {
    owner.server_id == sid
        && owner.channel_id == cid
        && (super::resolver::same_identity(&owner.sender_id, signer)
            || owner.public_key.as_deref().and_then(peer_id_of_public_key).as_deref()
                == Some(super::resolver::resolve(signer).as_str()))
}

/// A live channel change, as its envelope names it.
pub(crate) struct LiveChange<'a> {
    pub sid: &'a str,
    pub cid: &'a str,
    /// The change's author (a master).
    pub signer: &'a str,
    pub mid: &'a str,
    pub ts: i64,
    pub sig: Option<&'a str>,
    pub pk: Option<&'a str>,
    pub dev: Option<&'a crate::crdt::operations::DevProof>,
    pub limit: StampLimit,
}

/// Every gate a LIVE channel delete passes against the row it names, for a row this
/// device keeps and for one it only shows (T5b): the row is the signer's in that
/// channel, `ch-delete` verifies over the row's current text and signed fields, the
/// device gate takes it and its date is inside the limit.
pub(crate) fn judge_live_delete(state: &ServerState, owner: &crate::storage::messages::ChannelRowOwner, row: &RowExtras, c: &LiveChange<'_>) -> bool {
    if !channel_owner_allows(owner, c.sid, c.cid, c.signer) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED change to {}: the row belongs to another author or conversation", c.mid);
        return false;
    }
    // SECURITY: a LIVE delete must carry a signature that verifies: an unauthenticated
    // delete is a censorship primitive. A receiver whose text lags rejects and converges
    // via sync.
    let ctx = format!("{}:{}", c.sid, c.cid);
    let current_text = row.text.clone().unwrap_or_default();
    if !verify_message_signature_v2(c.signer, c.sig, c.pk, "ch-delete", &ctx, c.ts, &row.as_signed(c.mid), &current_text, &mut PkCache::new()) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED channel delete of {} from {} — signature verification FAILED", c.mid, c.signer);
        return false;
    }
    let change = super::post_proof::Change { sid: c.sid, cid: c.cid, signer: c.signer, mid: c.mid, at: c.ts, kind: super::post_proof::ChangeKind::Delete };
    if super::post_proof::change_refused(state, &change, row.timestamp.unwrap_or(c.ts), c.dev, "live") {
        return false;
    }
    c.limit.allows(c.ts)
}

/// Every gate a LIVE channel edit passes against the row it names, after
/// `live_change_dropped` (which the caller runs before any lookup): the row is the
/// signer's in that channel, `ch` verifies over the new text and the row's signed
/// fields, the device gate takes it, its date is inside the limit and newer than the
/// row's last edit. `Some` = applies, with the device proof it proved (if any).
#[allow(clippy::too_many_arguments)]
pub(crate) fn judge_live_edit(
    state: &ServerState,
    owner: &crate::storage::messages::ChannelRowOwner,
    row: &RowExtras,
    last_edit: Option<i64>,
    c: &LiveChange<'_>,
    new_text: &str,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
) -> Option<Option<Box<crate::crdt::operations::DevProof>>> {
    if !channel_owner_allows(owner, c.sid, c.cid, c.signer) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED change to {}: the row belongs to another author or conversation", c.mid);
        return None;
    }
    // SECURITY: a LIVE edit must carry a signature that verifies. The row-ownership check
    // above trusts the transport-reported sender. The extras come from OUR row, matching
    // what the editor's signature bound.
    let ctx = format!("{}:{}", c.sid, c.cid);
    let extras = row.as_signed(c.mid);
    if !verify_message_signature_v2(c.signer, c.sig, c.pk, "ch", &ctx, c.ts, &extras, new_text, &mut PkCache::new()) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED channel edit of {} from {} — signature verification FAILED", c.mid, c.signer);
        return None;
    }
    let version = super::post_proof::Version {
        sid: c.sid, cid: c.cid, sender: c.signer, ts: row.timestamp.unwrap_or(c.ts), edited_at: Some(c.ts), text: new_text, x: &extras,
    };
    if super::post_proof::refused(state, &version, dev.as_deref(), "live") {
        return None;
    }
    if !c.limit.allows(c.ts) || !crate::storage::messages::edit_supersedes(last_edit, c.ts) {
        return None;
    }
    Some(super::post_proof::verified(dev, &version))
}

/// Who must have signed a LIVE change to an existing DM row, under which context,
/// and the conversation the row is filed under.
pub(crate) struct LiveDmChange {
    pub signer: String,
    pub ctx: String,
    pub convo: String,
}

/// The [`LiveDmChange`] for DM row `mid` arriving from device `sender`. `None` =
/// no such row, or not the sender's to change: a friend changes only its own
/// messages in its conversation with us, and our own sibling only ours.
pub(crate) fn live_dm_change(
    store: &crate::storage::MessageStore,
    mid: &str,
    sender: &str,
    local_master: &str,
) -> Option<LiveDmChange> {
    let convo = super::resolver::resolve(&store.get_dm_message_peer(mid)?);
    let from_sibling = super::resolver::same_identity(sender, local_master);
    if super::resolver::is_disowned_own_id(sender, local_master) {
        return None;
    }
    // A blocked identity's edits, cards and deletions are dropped like its messages.
    if !from_sibling && super::blocklist::is_blocked(sender) {
        return None;
    }
    let named = if from_sibling { convo.clone() } else { super::resolver::resolve(sender) };
    if !change_may_touch_row(store, &RowScope::Dm { convo: &named, is_mine: from_sibling }, Some(mid)) {
        return None;
    }
    Some(if from_sibling {
        LiveDmChange { signer: local_master.to_string(), ctx: convo.clone(), convo }
    } else {
        LiveDmChange { signer: convo.clone(), ctx: local_master.to_string(), convo }
    })
}

/// Whether a LIVE channel reaction may attach to `mid`: only to a row we hold in
/// the channel it names. A reaction that outruns its row is dropped; sync carries
/// it with the row.
pub(crate) fn channel_reaction_target_ok(
    store: &crate::storage::MessageStore,
    mid: &str,
    sid: &str,
    cid: &str,
) -> bool {
    let ok = store
        .get_channel_message_owner(mid)
        .is_some_and(|row| row.server_id == sid && row.channel_id == cid);
    if !ok {
        hollow_log!("[HOLLOW-SECURITY] REJECTED reaction on {mid}: no such row in {sid}/{cid}");
    }
    ok
}

/// Whether a DM reaction from `reactor`, live or synced, may attach to `mid`: only to a row of
/// the reactor's conversation with us, in either direction, or to any DM row when
/// the reactor is our own sibling.
pub(crate) fn dm_reaction_target_ok(
    store: &crate::storage::MessageStore,
    mid: &str,
    reactor: &str,
    local_master: &str,
) -> bool {
    // A channel post sharing the id is never a DM target (HOL-SEC-252): the reaction
    // tables are keyed by id alone.
    let ok = !super::resolver::is_disowned_own_id(reactor, local_master)
        && !store.channel_message_exists(mid)
        && store.get_dm_message_peer(mid).is_some_and(|peer| {
            super::resolver::same_identity(reactor, local_master)
                || (super::resolver::same_identity(&peer, reactor) && !super::blocklist::is_blocked(reactor))
        });
    if !ok {
        hollow_log!("[HOLLOW-SECURITY] REJECTED DM reaction on {mid} from {reactor}: not a row of that conversation");
    }
    ok
}

pub(crate) fn peer_id_of_public_key(pk_b64: &str) -> Option<String> {
    use base64::Engine as _;
    let bytes = base64::engine::general_purpose::STANDARD.decode(pk_b64).ok()?;
    crate::identity::native_identity::NativeKeypair::peer_id_from_pubkey_protobuf(&bytes)
}

/// An empty reply, file or album slot is absent, as every signature reads it.
pub(crate) fn signed_slot(s: Option<&str>) -> Option<&str> {
    s.filter(|v| !v.is_empty())
}

/// The date a held row verifies under: its edit's, else its post's. A signature that
/// lands on the row without changing its words must cover exactly this date.
pub(crate) fn row_signed_at(row: &crate::storage::messages::MessageSigRow) -> i64 {
    row.edited_at.unwrap_or(row.timestamp)
}

/// Whether a verified copy of DM `x.mid` speaks for the row we hold: there is none, or
/// the copy names every slot the row holds ([`dm_copy_names_row`]). A copy naming
/// another is another version of the message, so neither its edit, its card nor its
/// signature reaches the row (HOL-SEC-242).
pub(crate) fn copy_names_held_dm_row(store: &crate::storage::MessageStore, x: &SignedExtras<'_>) -> bool {
    x.mid.and_then(|m| store.get_dm_message_sig_row(m)).is_none_or(|row| dm_copy_names_row(x, &row))
}

/// The DM twin of channel sync's `item_matches_row`, less the post date: a DM edited
/// while it waited in a queue reaches its receiver dated at the edit
/// (`rewrite_pending_entry_if_edited`), and no device proof binds a DM's post date.
/// Each write that keeps the row's words judges the date itself ([`row_signed_at`]).
pub(crate) fn dm_copy_names_row(x: &SignedExtras<'_>, row: &crate::storage::messages::MessageSigRow) -> bool {
    signed_slot(row.reply_to_mid.as_deref()) == signed_slot(x.reply_to)
        && signed_slot(row.file_id.as_deref()) == signed_slot(x.file_id)
        && row.order_us == x.order_us
        && signed_slot(row.album_id.as_deref()) == signed_slot(x.album)
        && crate::storage::messages::RowV4::of(x).held_by(row)
}

/// Mark DM row `mid` edited at `edit_ts` for an edit that brought no new words. Only a
/// row already holding that edit's signature takes it (a drained edit); on any other
/// the mark would leave the row verifying under none of its fields.
/// Returns whether the row took the mark; a stamp past `limit` is refused.
pub(crate) fn stamp_same_words_dm_edit(store: &crate::storage::MessageStore, mid: &str, edit_ts: i64, sig: Option<&str>, limit: StampLimit) -> bool {
    sig.is_some()
        && store.get_dm_message_sig_row(mid).is_some_and(|row| row.signature.as_deref() == sig)
        && store.set_dm_message_edited_at(mid, edit_ts, limit) == Ok(true)
}

/// Land the card riding a VERIFIED sync item on its row.
///
/// Backfill used to carry only `lp_digest`, so a peer offline when a card was
/// attached received a message whose signature bound a preview it had no copy of,
/// and re-serving that row computed `lp_digest = None`, which every downstream
/// peer then rejected as forged.
///
/// Card and signature are written TOGETHER because the pair is inseparable: a card
/// grafted on without the signature covering it is exactly the row that used to
/// break. Guarded on the item's text and `signed_at` (the date its signature covers)
/// matching the row's, since that signature speaks only for the version it was made
/// over. Returns true when the card landed.
#[allow(clippy::too_many_arguments)]
pub(crate) fn apply_synced_link_preview(
    store: &crate::storage::MessageStore,
    is_channel: bool,
    mid: &str,
    item_text: &str,
    signed_at: i64,
    lp: &LinkPreviewRef,
    sig: Option<&str>,
    pk: Option<&str>,
) -> bool {
    let row = if is_channel {
        store.get_channel_message_sig_row(mid)
    } else {
        store.get_dm_message_sig_row(mid)
    };
    let Some(row) = row else { return false };
    if row.text != item_text || row_signed_at(&row) != signed_at {
        return false;
    }
    // Already exactly this card (the common case on every re-sync) — skip the
    // write and the event rather than repaint for nothing.
    if row.link_preview.as_ref() == Some(lp) {
        return false;
    }
    let Some(lp_json) = preview_column(Some(lp)) else { return false };
    let applied = if is_channel {
        store.update_channel_link_preview_and_sig(mid, Some(&lp_json), sig, pk, None, StampLimit::stored_now())
    } else {
        store.update_link_preview_and_sig(mid, Some(&lp_json), sig, pk, None, StampLimit::stored_now())
    };
    matches!(applied, Ok(true))
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_attach_channel_link_preview(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: String,
    channel_id: String,
    message_id: String,
    preview: Option<Box<LinkPreviewRef>>,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] AttachChannelLinkPreview {message_id} in {server_id}/{channel_id}");

    let Some(server) = server_states.get(&server_id) else {
        let _ = event_tx.send(NetworkEvent::Error {
            message: format!("Unknown server {server_id}"),
        }).await;
        return;
    };

    // Muted members can't author content through this path either — same gate
    // the edit handler applies, for the same reason.
    if let Some(message) = change_send_error(server, local_peer_str, &channel_id) {
        let _ = event_tx.send(NetworkEvent::Error { message }).await;
        return;
    }

    let lp = preview.as_deref();
    let lp_json = preview_column(lp);
    let ctx = format!("{server_id}:{channel_id}");

    let mut attached: Option<(AttachSig, Option<Box<super::types::CardProof>>)> = None;
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        // Local-author op: we may only re-sign our OWN row. Remote ingest has its
        // own check; this stops a UI bug minting a signature over somebody else's.
        let sender = store.get_channel_message_sender(&message_id);
        let author_is_us = sender
            .as_deref()
            .map(|s| super::resolver::same_identity(s, local_peer_str))
            .unwrap_or(false);
        if !author_is_us {
            hollow_log!("[HOLLOW-LP] Refusing to attach preview to {message_id} — not ours (sender {sender:?})");
            return;
        }
        let Some(row) = store.get_channel_message_sig_row(&message_id) else {
            return;
        };
        let signed = sign_attached_preview(
            &row, lp, bundle_keypair, pub_key_b64, "ch", &ctx,
            &super::resolver::resolve(local_peer_str), &message_id,
        );
        let at = local_card_stamp(store.channel_card_floor(&message_id));
        let digest = lp.map(link_preview_digest).unwrap_or_default();
        let author = super::resolver::resolve(local_peer_str);
        let change = super::post_proof::Change {
            sid: &server_id, cid: &channel_id, signer: &author, mid: &message_id, at, kind: super::post_proof::ChangeKind::Card { lp_digest: &digest },
        };
        let cdev = super::post_proof::sign_card(device_keypair, &change);
        let _ = store.update_channel_link_preview_and_sig(
            &message_id, lp_json.as_deref(), signed.sig.as_deref(), signed.pk.as_deref(), Some(at), StampLimit::stored_now(),
        );
        let _ = store.set_channel_card_proof(&message_id, cdev.as_deref());
        attached = Some((signed, cdev));
    }
    let Some((signed, cdev)) = attached else { return };

    let envelope = MessageEnvelope::LinkPreviewSet {
        mid: message_id.clone(),
        lp: preview.clone(),
        ts: signed.ts,
        sig: signed.sig.clone(),
        pk: signed.pk.clone(),
        sid: Some(server_id.clone()),
        cid: Some(channel_id.clone()),
        dev: cdev.clone(),
    };
    broadcast_channel_envelope(
        olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
        server, local_peer_str, &server_id, &channel_id, &envelope,
        "Link preview attach encrypt failed, falling back to Olm",
        /*bootstrap_subgroup*/ true,
    ).await;

    let _ = event_tx.send(NetworkEvent::ChannelLinkPreviewUpdated {
        server_id,
        channel_id,
        message_id,
        preview: preview.map(|b| *b),
    }).await;
}

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_attach_dm_link_preview(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    frame_budget: &mut super::frame_budget::FrameBudget,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    message_id: String,
    preview: Option<Box<LinkPreviewRef>>,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] AttachDmLinkPreview {message_id} for {peer_id_str}");

    let lp = preview.as_deref();
    let lp_json = preview_column(lp);

    let mut attached: Option<AttachSig> = None;
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        // Local-author op — the row has to be one WE sent.
        if store.get_dm_message_is_mine(&message_id) != Some(true) {
            hollow_log!("[HOLLOW-LP] Refusing to attach preview to DM {message_id} — not ours");
            return;
        }
        let Some(row) = store.get_dm_message_sig_row(&message_id) else {
            return;
        };
        let signed = sign_attached_preview(
            &row, lp, bundle_keypair, pub_key_b64, "dm", &peer_id_str,
            &super::resolver::resolve(local_peer_str), &message_id,
        );
        let _ = store.update_link_preview_and_sig(
            &message_id, lp_json.as_deref(), signed.sig.as_deref(), signed.pk.as_deref(),
            Some(local_card_stamp(store.dm_card_floor(&message_id))),
            StampLimit::stored_now(),
        );
        attached = Some(signed);
    }
    let Some(signed) = attached else { return };

    // The recipient may still be offline with the ORIGINAL message queued. Rewrite
    // that envelope in place rather than letting a bare `lp_set` chase a message
    // they have not received: on reconnect they get ONE message with its card.
    rewrite_pending_dm_preview(
        pending_messages.values_mut().flatten().chain(frame_budget.entries_mut()),
        &message_id, lp, &signed.sig, &signed.pk,
    );

    let envelope = MessageEnvelope::LinkPreviewSet {
        mid: message_id.clone(),
        lp: preview.clone(),
        ts: signed.ts,
        sig: signed.sig.clone(),
        pk: signed.pk.clone(),
        sid: None,
        cid: None,
        dev: None,
    };
    let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();

    // Fans to the recipient's devices AND our own siblings, so the card lands
    // on the copy sitting on our phone too.
    let recipient_master = super::resolver::resolve(&peer_id_str);
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        None, // siblings resolve the convo by mid on receive, same as edits
        db_path, db_passphrase,
    ).await;

    let _ = event_tx.send(NetworkEvent::DmLinkPreviewUpdated {
        peer_id: recipient_master,
        message_id,
        preview: preview.map(|b| *b),
    }).await;
}

/// Rewrite every queued copy of a DM whose preview just landed, wherever
/// [`rewrite_pending_dm_edits`] looks: the queued message keeps its text and gains
/// the card plus the signature covering it.
fn rewrite_pending_dm_preview<'a>(
    entries: impl Iterator<Item = &'a mut String>,
    message_id: &str,
    preview: Option<&LinkPreviewRef>,
    sig: &Option<String>,
    pk: &Option<String>,
) {
    for entry in entries {
        let Ok(MessageEnvelope::DirectMessage { inner }) =
            serde_json::from_str::<MessageEnvelope>(entry)
        else {
            continue;
        };
        if inner.mid.as_deref() != Some(message_id) {
            continue;
        }
        let updated = MessageEnvelope::DirectMessage {
            inner: Box::new(DirectMessagePayload {
                link_preview: preview.cloned(),
                sig: sig.clone(),
                pk: pk.clone(),
                ..*inner
            }),
        };
        if let Ok(json) = serde_json::to_string(&updated) {
            *entry = json;
            hollow_log!("[HOLLOW-LP] Updated pending DM {message_id} with its late preview");
        }
    }
}

// ── 5. DeleteChannelMessage ──────────────────────────────────────────

pub(crate) async fn handle_delete_channel_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: String,
    channel_id: String,
    message_id: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] DeleteChannelMessage {message_id} in {server_id}/{channel_id}");

    let server = match server_states.get(&server_id) {
        Some(s) => s,
        None => {
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!("Unknown server {server_id}"),
            }).await;
            return;
        }
    };

    let local_peer = local_peer_str.to_string();
    let delete_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // Sign the deletion with the text at deletion time, under the "ch-delete" type
    // so a delete signature cannot be replayed as a send signature; v2 also binds
    // the row's structural fields, since a v1 delete signature was replayable onto
    // any same-text message in the channel. Text from DB, so the archive verifies.
    let mut sig = None;
    let mut pk = None;
    let author = super::resolver::resolve(local_peer_str);
    let change = super::post_proof::Change {
        sid: &server_id, cid: &channel_id, signer: &author, mid: &message_id, at: delete_timestamp, kind: super::post_proof::ChangeKind::Delete,
    };
    let cdev = super::post_proof::sign_change(device_keypair, &change);
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            let row = RowExtras::load_channel(&store, &message_id);
            let current_text = row.text.clone().unwrap_or_default();
            (sig, pk) = sign_message_versioned(
                bundle_keypair, pub_key_b64, "ch-delete",
                &format!("{}:{}", server_id, channel_id),
                &local_peer, delete_timestamp, &row.as_signed(&message_id), &current_text,
            );
            // Hide in local DB (preserves text in message_deletions table).
            let _ = store.hide_channel_message(
                &message_id, delete_timestamp,
                sig.as_deref(), pk.as_deref(), StampLimit::stored_now(),
            );
            if let Some(dev) = cdev.as_deref() {
                let _ = store.set_deletion_dev(&message_id, dev);
            }
        }
    }

    let envelope = MessageEnvelope::DeleteMessage {
        mid: message_id.clone(),
        ts: delete_timestamp,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: Some(server_id.clone()),
        cid: Some(channel_id.clone()),
        dev: cdev.clone(),
    };
    broadcast_channel_envelope(
        olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
        server, local_peer_str, &server_id, &channel_id, &envelope,
        "Delete encrypt failed, falling back to Olm", /*bootstrap_subgroup*/ true,
    ).await;

    let _ = event_tx.send(NetworkEvent::ChannelMessageDeleted {
        server_id,
        channel_id,
        message_id,
        deleted_at: delete_timestamp,
    }).await;
}

// ── 6. DeleteDmMessage ───────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_delete_dm_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    // THIS device's keypair — signs the Olm KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    message_id: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] DeleteDmMessage {message_id} for {peer_id_str}");

    let local_peer = local_peer_str.to_string();
    let delete_timestamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64;

    // Sign the deletion with the text at deletion time. "dm-delete" is distinct
    // from "dm" to prevent replay; v2 also binds the row's structural fields.
    let mut sig = None;
    let mut pk = None;
    let mut never_sent = false;
    {
        if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
            never_sent = store.large_send_end(&message_id).unwrap_or(false);
            let row = RowExtras::load_dm(&store, &message_id);
            let current_text = row.text.clone().unwrap_or_default();
            (sig, pk) = sign_message_versioned(
                bundle_keypair, pub_key_b64, "dm-delete", &peer_id_str,
                &local_peer, delete_timestamp, &row.as_signed(&message_id), &current_text,
            );
            let _ = store.hide_dm_message(
                &message_id, delete_timestamp,
                sig.as_deref(), pk.as_deref(), StampLimit::stored_now(),
            );
        }
    }

    // A large send ended before its post: nobody has it, so nobody is told to delete it.
    if never_sent {
        let _ = event_tx.send(NetworkEvent::DmMessageDeleted {
            peer_id: super::resolver::resolve(&peer_id_str),
            message_id,
            deleted_at: delete_timestamp,
        }).await;
        return;
    }

    let envelope = MessageEnvelope::DeleteMessage {
        mid: message_id.clone(),
        ts: delete_timestamp,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: None,
        cid: None,
        dev: None,
    };
    let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();

    // Multi-device fan-out (Step 3): deliver the deletion to every device of the
    // recipient + our own siblings (offline devices get it buffered/queued).
    let recipient_master = super::resolver::resolve(&peer_id_str);
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        None, // edit/delete/reaction: sibling resolves convo by mid on receive
        db_path, db_passphrase,
    ).await;

    // The DM thread key is the peer's MASTER id (no-op single-device).
    let _ = event_tx.send(NetworkEvent::DmMessageDeleted {
        peer_id: super::resolver::resolve(&peer_id_str),
        message_id,
        deleted_at: delete_timestamp,
    }).await;
}

// ── 7. AddChannelReaction ────────────────────────────────────────────

pub(crate) async fn handle_add_channel_reaction(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: String,
    channel_id: String,
    message_id: String,
    emoji: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] AddChannelReaction {emoji} on {message_id} in {server_id}/{channel_id}");

    let server = match server_states.get(&server_id) {
        Some(s) => s,
        None => {
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!("Unknown server {server_id}"),
            }).await;
            return;
        }
    };

    // Moderation gate: mute blocks adding reactions, like the new-message send
    // gate. Removals stay allowed, and slow mode does not apply to reactions.
    if let Some(message) = change_send_error(server, local_peer_str, &channel_id) {
        let _ = event_tx.send(NetworkEvent::Error { message }).await;
        return;
    }

    let local_peer = local_peer_str.to_string();
    let (reaction_ts, sig, pk, displaced) = {
        let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
        let reaction_ts = reaction_stamp(store.as_deref(), &message_id, &emoji, &local_peer);
        let signing_payload = format!("reaction:{}:{}:{}", message_id, emoji, reaction_ts);
        let (sig, pk) = sign_message(bundle_keypair, pub_key_b64, &signing_payload);
        let displaced = store.and_then(|store| match store.add_reaction(
            &message_id, &emoji, &local_peer, reaction_ts,
            sig.as_deref(), pk.as_deref(), StampLimit::stored_now(),
        ) {
            Ok(AddOutcome::Added { displaced }) => displaced,
            _ => None,
        });
        (reaction_ts, sig, pk, displaced)
    };
    let cdev = reaction_proof(device_keypair, &server_id, &channel_id, &local_peer, &message_id, &emoji, reaction_ts, true);
    if let (Some(dev), Ok(store)) = (cdev.as_deref(), crate::storage::MessageStore::lease(db_path, db_passphrase)) {
        let _ = store.set_reaction_dev(&message_id, &emoji, &local_peer, reaction_ts, dev);
    }

    let envelope = MessageEnvelope::AddReaction {
        mid: message_id.clone(),
        emoji: emoji.clone(),
        ts: reaction_ts,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: Some(server_id.clone()),
        cid: Some(channel_id.clone()),
        dev: cdev.clone(),
    };
    broadcast_channel_envelope(
        olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
        server, local_peer_str, &server_id, &channel_id, &envelope,
        "Reaction encrypt failed, falling back to Olm", /*bootstrap_subgroup*/ true,
    ).await;

    if let Some(gone) = displaced {
        let _ = event_tx.send(NetworkEvent::ChannelReactionRemoved {
            server_id: server_id.clone(),
            channel_id: channel_id.clone(),
            message_id: message_id.clone(),
            emoji: gone,
            reactor: local_peer.clone(),
            removed_at: reaction_ts,
        }).await;
    }
    let _ = event_tx.send(NetworkEvent::ChannelReactionAdded {
        server_id,
        channel_id,
        message_id,
        emoji,
        reactor: local_peer,
        added_at: reaction_ts,
    }).await;
}

// ── 8. AddDmReaction ─────────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_add_dm_reaction(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    // THIS device's keypair — signs the Olm KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    message_id: String,
    emoji: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] AddDmReaction {emoji} on {message_id} for {peer_id_str}");

    let local_peer = local_peer_str.to_string();

    // Multi-device: attribute our own reaction to our MASTER id so it lands under
    // the same identity on our other devices (no-op single-device).
    let reactor_master = super::resolver::resolve(&local_peer);

    let (reaction_ts, sig, pk, displaced) = {
        let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
        let reaction_ts = reaction_stamp(store.as_deref(), &message_id, &emoji, &reactor_master);
        let signing_payload = format!("reaction:{}:{}:{}", message_id, emoji, reaction_ts);
        let (sig, pk) = sign_message(bundle_keypair, pub_key_b64, &signing_payload);
        let displaced = store.and_then(|store| match store.add_reaction(
            &message_id, &emoji, &reactor_master, reaction_ts,
            sig.as_deref(), pk.as_deref(), StampLimit::stored_now(),
        ) {
            Ok(AddOutcome::Added { displaced }) => displaced,
            _ => None,
        });
        (reaction_ts, sig, pk, displaced)
    };

    let envelope = MessageEnvelope::AddReaction {
        mid: message_id.clone(),
        emoji: emoji.clone(),
        ts: reaction_ts,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: None,
        cid: None,
        dev: None,
    };
    let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();

    // Multi-device fan-out (Step 3): every device of the recipient + our siblings.
    let recipient_master = super::resolver::resolve(&peer_id_str);
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        None, // edit/delete/reaction: sibling resolves convo by mid on receive
        db_path, db_passphrase,
    ).await;

    if let Some(gone) = displaced {
        let _ = event_tx.send(NetworkEvent::DmReactionRemoved {
            peer_id: super::resolver::resolve(&peer_id_str),
            message_id: message_id.clone(),
            emoji: gone,
            reactor: reactor_master.clone(),
            removed_at: reaction_ts,
        }).await;
    }
    let _ = event_tx.send(NetworkEvent::DmReactionAdded {
        peer_id: super::resolver::resolve(&peer_id_str),
        message_id,
        emoji,
        reactor: reactor_master,
        added_at: reaction_ts,
    }).await;
}

/// The signed time of our own reaction change: reactions and removals are ordered
/// by it, so it outranks the row even when a sibling with a faster clock made it.
fn reaction_stamp(store: Option<&crate::storage::MessageStore>, mid: &str, emoji: &str, reactor: &str) -> i64 {
    store.map_or_else(super::frame_auth::now_ms, |s| s.next_reaction_stamp(mid, emoji, reactor))
}

// ── 9. RemoveChannelReaction ─────────────────────────────────────────

pub(crate) async fn handle_remove_channel_reaction(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    server_id: String,
    channel_id: String,
    message_id: String,
    emoji: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] RemoveChannelReaction {emoji} on {message_id} in {server_id}/{channel_id}");

    let server = match server_states.get(&server_id) {
        Some(s) => s,
        None => {
            let _ = event_tx.send(NetworkEvent::Error {
                message: format!("Unknown server {server_id}"),
            }).await;
            return;
        }
    };

    let local_peer = local_peer_str.to_string();
    let (remove_ts, sig, pk, cdev) = {
        let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
        let remove_ts = reaction_stamp(store.as_deref(), &message_id, &emoji, &local_peer);
        let signing_payload = format!("unreaction:{}:{}:{}", message_id, emoji, remove_ts);
        let (sig, pk) = sign_message(bundle_keypair, pub_key_b64, &signing_payload);
        let cdev = reaction_proof(device_keypair, &server_id, &channel_id, &local_peer, &message_id, &emoji, remove_ts, false);
        if let Some(store) = store {
            let _ = store.remove_reaction(
                &message_id, &emoji, &local_peer, remove_ts,
                sig.as_deref(), pk.as_deref(), cdev.as_deref(), StampLimit::stored_now(),
            );
        }
        (remove_ts, sig, pk, cdev)
    };

    let envelope = MessageEnvelope::RemoveReaction {
        mid: message_id.clone(),
        emoji: emoji.clone(),
        ts: remove_ts,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: Some(server_id.clone()),
        cid: Some(channel_id.clone()),
        dev: cdev.clone(),
    };
    broadcast_channel_envelope(
        olm, crypto_store, mls, mls_bootstrap_requested, event_tx, ws_cmd_tx, ws_room_peers,
        server, local_peer_str, &server_id, &channel_id, &envelope,
        "Remove reaction encrypt failed, Olm fallback", /*bootstrap_subgroup*/ true,
    ).await;

    let _ = event_tx.send(NetworkEvent::ChannelReactionRemoved {
        server_id,
        channel_id,
        message_id,
        emoji,
        reactor: local_peer,
        removed_at: remove_ts,
    }).await;
}

// ── 10. RemoveDmReaction ─────────────────────────────────────────────

#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_remove_dm_reaction(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<NodeCommand>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
    key_request_in_flight: &mut HashMap<String, std::time::Instant>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    // THIS device's keypair — signs the Olm KeyRequest (Fix B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    peer_id_str: String,
    message_id: String,
    emoji: String,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-SWARM] RemoveDmReaction {emoji} on {message_id} for {peer_id_str}");

    let local_peer = local_peer_str.to_string();

    // Multi-device: our own reaction is keyed by our MASTER id (see AddDmReaction).
    let reactor_master = super::resolver::resolve(&local_peer);

    let (remove_ts, sig, pk) = {
        let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok();
        let remove_ts = reaction_stamp(store.as_deref(), &message_id, &emoji, &reactor_master);
        let signing_payload = format!("unreaction:{}:{}:{}", message_id, emoji, remove_ts);
        let (sig, pk) = sign_message(bundle_keypair, pub_key_b64, &signing_payload);
        if let Some(store) = store {
            let _ = store.remove_reaction(
                &message_id, &emoji, &reactor_master, remove_ts,
                sig.as_deref(), pk.as_deref(), None, StampLimit::stored_now(),
            );
        }
        (remove_ts, sig, pk)
    };

    let envelope = MessageEnvelope::RemoveReaction {
        mid: message_id.clone(),
        emoji: emoji.clone(),
        ts: remove_ts,
        sig: sig.clone(),
        pk: pk.clone(),
        sid: None,
        cid: None,
        dev: None,
    };
    let envelope_json = serde_json::to_string(&envelope).unwrap_or_default();

    // Multi-device fan-out (Step 3): every device of the recipient + our siblings.
    let recipient_master = super::resolver::resolve(&peer_id_str);
    fan_out_dm_envelope(
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        pending_messages, key_request_in_flight,
        local_peer_str, device_keypair, device_peer_id, &recipient_master, &envelope_json,
        None, // edit/delete/reaction: sibling resolves convo by mid on receive
        db_path, db_passphrase,
    ).await;

    let _ = event_tx.send(NetworkEvent::DmReactionRemoved {
        peer_id: super::resolver::resolve(&peer_id_str),
        message_id,
        emoji,
        reactor: reactor_master,
        removed_at: remove_ts,
    }).await;
}

/// Handle `MessageEnvelope::ChannelMessage` (MLS-decrypted path).
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_channel_message(
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    server_state: Option<&ServerState>,
    slow_mode_clock: &mut SlowModeClock,
    local_peer: &str,
    sender_peer_id: String,
    sid: String,
    cid: String,
    text: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    mid: Option<String>,
    reply_to: Option<String>,
    file_id: Option<String>,
    link_preview: Option<LinkPreviewRef>,
    order_us: Option<i64>,
    album: Option<String>,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    v4: (Option<super::types::BoxedPin>, Option<super::types::BoxedExt>),
    db_path: &str,
    db_passphrase: &str,
) {
    // SECURITY: conference chat NEVER rides the channel pipeline, it has its own
    // RAM-only path. A modified client sending a ChannelMessage envelope under a
    // conf group would PERSIST it, so drop it here regardless of signature.
    if super::conference::is_conference_sid(&sid) {
        hollow_log!("[HOLLOW-SECURITY] Dropped ChannelMessage envelope for conference sid {sid}");
        return;
    }
    // HOL-SEC-241: an honest post always carries an id, and one without has no key
    // to deduplicate it by, so nothing about it is stored or shown.
    if !crate::storage::messages::is_row_message_id(mid.as_deref()) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a channel post from {sender_peer_id} without a well-formed message id");
        return;
    }
    // No state, no judge: a post for a server we hold no state for is never kept (HOL-SEC-272).
    let Some(state) = server_state else {
        hollow_log!("[HOLLOW-SECURITY] Dropped a channel post for {sid}, a server we hold no state for");
        return;
    };

    // SECURITY: a missing OR invalid signature is rejected, mirroring the direct
    // twin in swarm.rs. Covers the MLS and Olm paths alike. The v2 extras
    // come from the same wire fields persisted below.
    let lp_digest = link_preview.as_ref().map(link_preview_digest);
    let extras = SignedExtras {
        mid: mid.as_deref(),
        reply_to: reply_to.as_deref(),
        file_id: file_id.as_deref(),
        order_us,
        lp_digest: lp_digest.as_deref(),
        album: album.as_deref(),
        blob_pin: v4.0.as_deref().map(String::as_str),
        ext: v4.1.as_deref(),
    };
    if channel_sig_rejected(
        &sender_peer_id, &sid, &cid, ts, &text, sig.as_deref(), pk.as_deref(), &extras,
    ) {
        return;
    }
    let version = super::post_proof::Version { sid: &sid, cid: &cid, sender: &sender_peer_id, ts, edited_at: None, text: &text, x: &extras };
    if super::post_proof::refused(state, &version, dev.as_deref(), "live") {
        return;
    }
    let dev = super::post_proof::verified(dev, &version);

    // Multi-device: a message from ANY of our own devices is ours.
    let is_mine = super::resolver::same_identity(&sender_peer_id, local_peer);

    // Moderation trio (receive-side): drop LIVE messages that violate the
    // channel's rules — see `live_channel_moderation_drop`.
    if live_channel_moderation_drop(
        state, slow_mode_clock, &sender_peer_id, &sid, &cid, mid.as_deref(),
        file_id.is_some(), ts, db_path, db_passphrase,
    ).await {
        return;
    }

    if super::mid_commit::live_legacy_held_back(mid.as_deref(), local_peer, || {
        crate::storage::MessageStore::lease(db_path, db_passphrase)
            .is_ok_and(|s| mid.as_deref().is_some_and(|m| s.channel_message_exists(m)))
    }) {
        hollow_log!("[HOLLOW-SECURITY] Held back a live post under a pre-0.15 id in {sid}/{cid}: it lands by catch-up");
        super::mid_commit::queue_catch_up(local_peer, super::mid_commit::CatchUp::Channel { sid, cid });
        return;
    }
    let Some((stored, reply_author)) = persist_incoming_channel_message(
        &sid, &cid, &sender_peer_id, &text, is_mine, ts,
        sig.as_deref(), pk.as_deref(), mid.as_deref(),
        reply_to.as_deref(), file_id.as_deref(), order_us, album.as_deref(),
        crate::storage::messages::RowV4::of(&extras),
        &link_preview, dev.as_deref(), db_path, db_passphrase,
    ) else {
        // Store-open failure — the message is silently gone otherwise; log
        // channel + sender context (never content) so the drop is diagnosable.
        hollow_log!(
            "[HOLLOW-SWARM] DROPPED incoming channel message in {sid}/{cid} from {sender_peer_id} (mid={mid:?}) — MessageStore::open failed"
        );
        return;
    };
    // History this device cleared (a relay replay, a slow clock) never shows.
    if stored == ChannelInsert::Cleared {
        hollow_log!("[HOLLOW-STORAGE] cleared history from {sender_peer_id} in {sid}/{cid} not shown (mid={mid:?})");
        return;
    }
    // Neither does a copy refused for its id or for not being the message held under it.
    if stored == ChannelInsert::Refused {
        return;
    }
    // Otherwise ALWAYS emit: a ChannelSyncBatch racing this live message inserts the
    // row first without emitting, and suppressing the live event too left an open
    // pane stale until re-entry. Dart dedups by mid and skips unread on `duplicate`.
    let mentions_me = !is_mine && super::mentions::PostMentions::read(state, &text, reply_author, || {
        super::mentions::stored_profile_names(db_path, db_passphrase)
    }).include(local_peer);
    let _ = event_tx.send(NetworkEvent::ChannelMessageReceived {
        server_id: sid,
        channel_id: cid,
        from_peer: sender_peer_id,
        text,
        timestamp: ts,
        message_id: mid.unwrap_or_default(),
        reply_to_mid: reply_to.unwrap_or_default(),
        link_preview,
        signature: sig,
        public_key: pk,
        album_id: album.map(Box::new),
        mentions_me,
        duplicate: stored == ChannelInsert::Duplicate,
        is_own: is_mine,
    }).await;
}

/// SECURITY: true = drop this LIVE channel message.
///
/// A signature is REQUIRED, not merely checked when present: an
/// `if sig.is_none() { return false }` early-out IS the bypass, because stripping
/// `sig`/`pk` then skips verification entirely.
///
/// On MLS channels it is defence in depth behind group membership. Sync backfill
/// applies the same rule (`REQUIRE_SIGNED_BACKFILL`); the live-enforce /
/// backfill-tolerate split survives ONLY for the moderation trio, because a mute
/// may legitimately postdate the history being synced.
#[allow(clippy::too_many_arguments)]
fn channel_sig_rejected(
    sender_peer_id: &str,
    sid: &str,
    cid: &str,
    ts: i64,
    text: &str,
    sig: Option<&str>,
    pk: Option<&str>,
    extras: &SignedExtras,
) -> bool {
    // v2 only (0.8.5) — the wire's structured fields are covered.
    if !verify_message_signature_v2(
        sender_peer_id, sig, pk, "ch", &format!("{}:{}", sid, cid),
        ts, extras, text, &mut PkCache::new(),
    ) {
        hollow_log!(
            "[HOLLOW-SECURITY] REJECTED ChannelMessage (MLS) from {sender_peer_id} — signature verification FAILED"
        );
        return true;
    }
    false
}

/// Why a LIVE post by `sender` (a MASTER) into `cid` must be dropped, judged by OUR
/// state, or `None`: the sender must be a current member who can see and post in
/// that channel, not muted, with a file where the channel is media-only. Every
/// transport asks, so a modified client cannot pick the one that skips a rule. Sync
/// backfill never does: history may predate a role, mute or channel change.
pub(crate) fn live_channel_post_refusal(
    state: &ServerState,
    sender: &str,
    cid: &str,
    has_file: bool,
    now_ms: u64,
) -> Option<&'static str> {
    if let Some(reason) = live_channel_change_refusal(state, sender, cid, now_ms) {
        Some(reason)
    } else if !state.can_post_in_channel_at(sender, cid, now_ms) {
        Some("may not post in the channel")
    } else if state.is_channel_media_only(cid) && !has_file {
        Some("text in a media-only channel")
    } else {
        None
    }
}

/// Why a LIVE edit, card or reaction by `sender` (a MASTER) on a row in `cid` must
/// be dropped, judged by OUR state, or `None`: the sender must still be a member who
/// can see the channel, is not muted, and the channel's chat is open (a voice room's
/// can be off, #107). The first rungs of the post ladder; deletes and unreactions
/// never ask, nor does sync backfill.
pub(crate) fn live_channel_change_refusal(
    state: &ServerState,
    sender: &str,
    cid: &str,
    now_ms: u64,
) -> Option<&'static str> {
    if !state.is_member(sender) {
        Some("not a member")
    } else if !state.can_see_channel_at(sender, cid, now_ms) {
        Some("cannot see the channel")
    } else if state.is_muted(sender, now_ms) {
        Some("muted")
    } else if !state.channel_chat_open(cid) {
        Some("text chat is off in this voice room")
    } else {
        None
    }
}

/// When each sender's last FRESH post in a slow-mode channel reached us, by our
/// own clock, keyed (server, channel, sender master), with its message id so a
/// second copy of the same post is not a violation. A post dated inside the
/// window is fresh; an older one is a replay (relay ring, reconnect) and is judged
/// by its signed `ts` against stored history instead.
#[derive(Default)]
pub(crate) struct SlowModeClock(HashMap<(String, String, String), (std::time::Instant, Option<String>)>);

/// The slow-mode window in ms that `sender` is held to in `cid`, if any.
pub(crate) fn slow_mode_window_ms(state: &ServerState, sender: &str, cid: &str) -> Option<i64> {
    let slow = state.channel_slow_mode(cid);
    (slow > 0 && !state.bypasses_slow_mode(sender)).then_some(slow as i64 * 1000)
}

/// Receive-side gate for one LIVE channel message: true = drop. Async: the
/// slow-mode check reads the store off-loop.
#[allow(clippy::too_many_arguments)]
async fn live_channel_moderation_drop(
    state: &ServerState,
    slow_mode_clock: &mut SlowModeClock,
    sender_peer_id: &str,
    sid: &str,
    cid: &str,
    mid: Option<&str>,
    has_file: bool,
    ts: i64,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    // HOL-SEC-286: a server our kept leave waits on takes in nothing new.
    if super::settled_out::kept_leave(sid) {
        hollow_log!("[HOLLOW-MOD] DROPPED channel message from {sender_peer_id} in {sid}/{cid}: our leave of the server waits for its restore");
        return true;
    }
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if let Some(reason) = live_channel_post_refusal(state, sender_peer_id, cid, has_file, now_ms) {
        hollow_log!("[HOLLOW-MOD] DROPPED channel message from {sender_peer_id} in {sid}/{cid}: {reason}");
        return true;
    }
    if let Some(window_ms) = slow_mode_window_ms(state, sender_peer_id, cid) {
        let key = (sid.to_string(), cid.to_string(), sender_peer_id.to_string());
        let fresh = ts >= now_ms as i64 - window_ms;
        let window = std::time::Duration::from_millis(window_ms as u64);
        if fresh && slow_mode_clock.0.get(&key).is_some_and(|(at, last_mid)| {
            at.elapsed() < window && (mid.is_none() || last_mid.as_deref() != mid)
        }) {
            hollow_log!("[HOLLOW-MOD] DROPPED slow-mode violation from {sender_peer_id} in {cid} (by our clock)");
            return true;
        }
        // Open and query on the blocking pool with owned captures: the store lives
        // entirely inside the closure. Open failure = allow, as before.
        let (sid_o, cid_o) = (sid.to_string(), cid.to_string());
        let sender = sender_peer_id.to_string();
        let (path, pass) = (db_path.to_string(), db_passphrase.to_string());
        let violation = tokio::task::spawn_blocking(move || {
            crate::storage::MessageStore::lease(&path, &pass)
                .map(|store| store.channel_sender_has_msg_in_range(&sid_o, &cid_o, &sender, ts - window_ms, ts))
                .unwrap_or(false)
        }).await.unwrap_or(false);
        if violation {
            hollow_log!("[HOLLOW-MOD] DROPPED slow-mode violation from {sender_peer_id} in {cid}");
            return true;
        }
        if fresh {
            slow_mode_clock.0.insert(key, (std::time::Instant::now(), mid.map(str::to_owned)));
        }
    }
    false
}

/// Whether a live channel signal from `sender` (a MASTER), typing or an unread
/// hint, is taken in: the sender may post in `cid` and we may see it, so nobody
/// outside the channel fakes activity there and nobody is told about a channel
/// they cannot open.
pub(crate) fn channel_signal_accepted(
    state: &ServerState,
    sender: &str,
    local_master: &str,
    cid: &str,
    now_ms: u64,
) -> bool {
    live_channel_post_refusal(state, sender, cid, true, now_ms).is_none()
        && state.can_see_channel(local_master, cid)
}

/// True = drop an Olm channel change (edit, card, delete, reaction) for a server we
/// hold no state for: one we never joined or have left keeps its rows as history, and
/// its posts are refused the same way.
pub(crate) fn olm_change_for_unknown_server(
    server_states: &HashMap<String, ServerState>,
    sid: Option<&str>,
    action: &str,
) -> bool {
    let unknown = sid.is_some_and(|s| !server_states.contains_key(s));
    if unknown {
        hollow_log!("[HOLLOW-SECURITY] REJECTED {action} for unknown server {}", sid.unwrap_or_default());
    }
    unknown
}

/// The state a live channel change is judged by. None = we hold none for its server
/// (never joined, or left with its rows kept as history) and the change is dropped,
/// as a post is: nothing could judge it (HOL-SEC-272).
fn live_change_state<'a>(server_state: Option<&'a ServerState>, sid: &str, action: &str) -> Option<&'a ServerState> {
    if server_state.is_none() {
        hollow_log!("[HOLLOW-SECURITY] Dropped a live {action} for {sid}, a server we hold no state for");
    }
    server_state
}

/// [`live_change_state`] for an MLS arm: holding a server's group proves nothing
/// without its state.
pub(crate) fn mls_change_state<'a>(
    server_states: &'a HashMap<String, ServerState>,
    sid: Option<&str>,
    action: &str,
) -> Option<&'a ServerState> {
    live_change_state(sid.and_then(|s| server_states.get(s)), sid.unwrap_or_default(), action)
}

/// LIVE gate shared by the edit, card and add-reaction handlers: true = drop, by
/// [`live_channel_change_refusal`] on the server the frame names, where the handler
/// then requires the row to sit. Deletes and reaction removals stay allowed.
fn live_change_dropped(state: &ServerState, sender: &str, cid: &str, action: &str) -> bool {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    let Some(reason) = live_channel_change_refusal(state, sender, cid, now_ms) else { return false; };
    hollow_log!("[HOLLOW-MOD] DROPPED {action} from {sender} in {cid}: {reason}");
    true
}

/// Persist one incoming channel message. Dedup is by message id (pre-check here,
/// unique index in the schema), so identical-text posts in one millisecond persist
/// as distinct messages. `None` when the store could not be opened, and the caller
/// then emits nothing. Sync, and owns the store.
#[allow(clippy::too_many_arguments)]
fn persist_incoming_channel_message(
    sid: &str,
    cid: &str,
    sender_peer_id: &str,
    text: &str,
    is_mine: bool,
    ts: i64,
    sig: Option<&str>,
    pk: Option<&str>,
    mid: Option<&str>,
    reply_to: Option<&str>,
    file_id: Option<&str>,
    order_us: Option<i64>,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    link_preview: &Option<LinkPreviewRef>,
    dev: Option<&crate::crdt::operations::DevProof>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<(ChannelInsert, Option<String>)> {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
    if store.channel_floor_refuses(sid, cid, ts, mid) {
        return Some((ChannelInsert::Cleared, None));
    }
    // Replied-to message's author (MASTER id), so the event's `mentions_me` lets
    // mentions-only gate on "reply to ME" (#42). Same store open; absent = None.
    let reply_author = reply_to.and_then(|m| store.get_channel_message_sender(m));
    let already = mid
        .map(|m| store.channel_message_exists(m))
        .unwrap_or(false);
    let stored = if already {
        ChannelInsert::Duplicate
    } else {
        store.insert_channel_message_judged(
            sid, cid, sender_peer_id, text, is_mine, ts,
            sig, pk, mid, reply_to, file_id, order_us, album, v4,
        ).unwrap_or(ChannelInsert::Refused)
    };
    // A copy of a held id counts as a duplicate only when the held row is this message
    // (HOL-SEC-300): anyone else's copy is refused, never shown.
    let scope = RowScope::Channel { sid, cid, signer: sender_peer_id };
    let stored = if stored == ChannelInsert::Duplicate && !held_copy_may_show(&store, &scope, mid) {
        ChannelInsert::Refused
    } else {
        stored
    };
    if stored == ChannelInsert::Refused {
        super::mid_commit::note_refused_copy(&format!("{sid}/{cid}"), mid.unwrap_or_default(), "not the message this device holds under that id");
    }
    // A duplicate still gives a proof-less row the proof of the version it holds.
    let held_as_sent = |m: &str| {
        store.get_channel_message_sig_row(m).is_some_and(|r| {
            r.edited_at.is_none() && r.text == text && r.timestamp == ts && r.reply_to_mid.as_deref() == reply_to
                && r.file_id.as_deref() == file_id && r.order_us == order_us && r.album_id.as_deref() == album
                && r.blob_pin.as_deref() == v4.blob_pin && r.ext.as_ref() == v4.ext
        })
    };
    if let (Some(dev), Some(message_id)) = (dev, mid)
        && (stored == ChannelInsert::Stored || stored == ChannelInsert::Duplicate && held_as_sent(message_id))
    {
        let _ = store.set_channel_post_proof(message_id, dev);
    }
    if stored == ChannelInsert::Stored
        && let (Some(lp), Some(message_id)) = (link_preview.as_ref(), mid)
        && super::link_preview::card_within_bounds(lp)
        && let Ok(lp_json) = serde_json::to_string(lp)
    {
        let _ = store.update_channel_link_preview(message_id, &lp_json);
    }
    Some((stored, reply_author))
}

/// Handle a LIVE channel `MessageEnvelope::EditMessage` from any transport;
/// `peer_str` is the editor's MASTER.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_edit_message(
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    server_state: Option<&ServerState>,
    peer_str: &str,
    mid: String,
    new_text: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    limit: StampLimit,
    peeked: super::history_peek::PeekedRows<'_>,
    db_path: &str,
    db_passphrase: &str,
) {
    // The row must sit where the edit says, or the gate below would read a server
    // the sender picked.
    let (Some(s), Some(c)) = (sid.as_deref(), cid.as_deref()) else { return };
    let Some(state) = live_change_state(server_state, s, "edit") else { return };
    // LIVE only: a modified client cannot author through the edit path once removed,
    // out of the channel's sight, or muted.
    if live_change_dropped(state, peer_str, c, "edit") {
        return;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let change = LiveChange { sid: s, cid: c, signer: peer_str, mid: &mid, ts, sig: sig.as_deref(), pk: pk.as_deref(), dev: None, limit };
    if store.get_channel_message_sender(&mid).is_none() {
        // No row here: perhaps one shown from another member's page (T5b), never stored.
        let event = super::history_peek::live_edit(peeked, &store, state, &change, &new_text, dev);
        drop(store);
        if let Some(event) = event {
            let _ = event_tx.send(event).await;
        }
        return;
    }
    let Some(owner) = store.get_channel_message_owner(&mid) else { return };
    let row = RowExtras::load_channel(&store, &mid);
    let Some(dev) = judge_live_edit(state, &owner, &row, store.get_channel_message_edited_at(&mid), &change, &new_text, dev) else {
        return;
    };
    let edit_applied = store.edit_channel_message(
        &mid, &new_text, ts,
        sig.as_deref(), pk.as_deref(), dev.as_deref(), limit,
    ) == Ok(true);
    drop(store);
    if edit_applied && let (Some(s_id), Some(c_id)) = (sid, cid) {
        let _ = event_tx.send(NetworkEvent::ChannelMessageEdited {
            server_id: s_id,
            channel_id: c_id,
            message_id: mid,
            new_text,
            edited_at: ts,
            signature: sig,
            public_key: pk,
        }).await;
    }
}

/// Handle `MessageEnvelope::LinkPreviewSet` (issue #45). One handler for every ingest path, because the rule is the
/// same everywhere: the card only lands if the AUTHOR signed it.
///
/// `peer_str` is the transport sender (a DEVICE id on the DM path); `sid` present
/// = channel message, absent = DM. The card lands only on the sender's own row in
/// the place the envelope names, and only if `sealed_at` (when its frame was sealed)
/// is later than the card it replaces. Applying the same card twice is a quiet
/// no-op, so a duplicated frame or a re-broadcast costs nothing.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_link_preview_set(
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_state: Option<&ServerState>,
    peer_str: &str,
    local_master: &str,
    mid: String,
    lp: Option<Box<LinkPreviewRef>>,
    _wire_ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    dev: Option<Box<super::types::CardProof>>,
    sealed_at: i64,
    db_path: &str,
    db_passphrase: &str,
) {
    // A DM card names no server and carries no state.
    let state = match sid.as_deref() {
        Some(s) => match live_change_state(server_state, s, "link preview") {
            Some(state) => Some(state),
            None => return,
        },
        None => None,
    };
    // LIVE: a card is authored content too, so it takes the edit gate.
    if let (Some(state), Some(c)) = (state, cid.as_deref())
        && live_change_dropped(state, &super::resolver::resolve(peer_str), c, "link preview")
    {
        return;
    }

    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else {
        return;
    };
    let is_channel = sid.is_some();

    // Who must have signed this, and under what context. Both are derived
    // from OUR row, never from fields the sender controls.
    let (signer, ctx, convo_peer) = if let (Some(s), Some(c)) = (sid.as_deref(), cid.as_deref()) {
        if !store.channel_message_exists(&mid) {
            // Row not synced yet — the sync batch will bring the card with it.
            return;
        }
        let author = super::resolver::resolve(peer_str);
        if !change_may_touch_row(&store, &RowScope::Channel { sid: s, cid: c, signer: &author }, Some(&mid)) {
            return;
        }
        (author, format!("{s}:{c}"), String::new())
    } else if is_channel {
        return;
    } else {
        let Some(change) = live_dm_change(&store, &mid, peer_str, local_master) else { return };
        (change.signer, change.ctx, change.convo)
    };

    let Some(row) = (if is_channel {
        store.get_channel_message_sig_row(&mid)
    } else {
        store.get_dm_message_sig_row(&mid)
    }) else {
        return;
    };

    // SECURITY: the signature must verify over the row we hold with the NEW digest
    // folded in, at the date the row verifies under (never the frame's). That is what
    // stops a sender pasting a card of its choosing onto someone else's message, and it
    // REJECTS; there is no accept path.
    let lp_digest = lp.as_deref().map(link_preview_digest);
    let extras = SignedExtras {
        mid: Some(&mid),
        reply_to: row.reply_to_mid.as_deref(),
        file_id: row.file_id.as_deref(),
        order_us: row.order_us,
        lp_digest: lp_digest.as_deref(),
        album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
    };
    let msg_type = if is_channel { "ch" } else { "dm" };
    if !verify_message_signature_v2(
        &signer, sig.as_deref(), pk.as_deref(), msg_type, &ctx,
        row_signed_at(&row), &extras, &row.text, &mut PkCache::new(),
    ) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED link preview for {mid} from {peer_str} (signer {signer}) — signature verification FAILED");
        return;
    }
    if lp.as_deref().is_some_and(|c| !super::link_preview::card_within_bounds(c)) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED link preview for {mid} from {peer_str}: the card is over its bounds");
        return;
    }
    // A channel card is the author's change, judged at the latest of its post's date,
    // the date its device signed and when its frame was sealed.
    let mut card_dev = None;
    if let (Some(s), Some(c), Some(state)) = (sid.as_deref(), cid.as_deref(), state) {
        let digest = lp_digest.clone().unwrap_or_default();
        let at = dev.as_deref().map_or(sealed_at, |d| d.at);
        let change = super::post_proof::Change { sid: s, cid: c, signer: &signer, mid: &mid, at, kind: super::post_proof::ChangeKind::Card { lp_digest: &digest } };
        let proof = dev.as_deref().map(super::types::CardProof::proof);
        if super::post_proof::change_refused(state, &change, row.timestamp.max(sealed_at), proof.as_ref(), "live") {
            return;
        }
        card_dev = dev.filter(|_| super::post_proof::change_proven(proof.as_ref(), &change).is_some());
    }

    let lp_json = preview_column(lp.as_deref());
    let applied = if is_channel {
        store.update_channel_link_preview_and_sig(
            &mid, lp_json.as_deref(), sig.as_deref(), pk.as_deref(), Some(sealed_at), StampLimit::live(sealed_at),
        )
    } else {
        store.update_link_preview_and_sig(
            &mid, lp_json.as_deref(), sig.as_deref(), pk.as_deref(), Some(sealed_at), StampLimit::live(sealed_at),
        )
    };
    if !matches!(applied, Ok(true)) {
        return;
    }
    if is_channel {
        let _ = store.set_channel_card_proof(&mid, card_dev.as_deref());
    }

    let preview = lp.map(|b| *b);
    if let (Some(server_id), Some(channel_id)) = (sid, cid) {
        let _ = event_tx.send(NetworkEvent::ChannelLinkPreviewUpdated {
            server_id, channel_id, message_id: mid, preview,
        }).await;
    } else {
        let _ = event_tx.send(NetworkEvent::DmLinkPreviewUpdated {
            peer_id: convo_peer, message_id: mid, preview,
        }).await;
    }
}

/// Handle a LIVE channel `MessageEnvelope::DeleteMessage` from any transport;
/// `sender_peer_id` is the deleter's MASTER.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_delete_message(
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    server_state: Option<&ServerState>,
    sender_peer_id: &str,
    mid: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    limit: StampLimit,
    peeked: super::history_peek::PeekedRows<'_>,
    db_path: &str,
    db_passphrase: &str,
) {
    let (Some(s), Some(c)) = (sid.as_deref(), cid.as_deref()) else { return };
    let Some(state) = live_change_state(server_state, s, "delete") else { return };
    // Dart hears of a delete only once every check below passed: no store, no event.
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let change = LiveChange { sid: s, cid: c, signer: sender_peer_id, mid: &mid, ts, sig: sig.as_deref(), pk: pk.as_deref(), dev: dev.as_deref(), limit };
    if !store.channel_message_exists(&mid) {
        // No row here: perhaps one shown from another member's page (T5b), never stored.
        let event = super::history_peek::live_delete(peeked, &store, state, &change);
        drop(store);
        if let Some(event) = event {
            let _ = event_tx.send(event).await;
        }
        return;
    }
    let Some(owner) = store.get_channel_message_owner(&mid) else { return };
    let row = RowExtras::load_channel(&store, &mid);
    if !judge_live_delete(state, &owner, &row, &change) {
        return;
    }
    if store.hide_channel_message(&mid, ts, sig.as_deref(), pk.as_deref(), limit) != Ok(true) {
        return;
    }
    if let Some(dev) = dev.as_deref().filter(|d| {
        let proved = super::post_proof::Change { sid: s, cid: c, signer: sender_peer_id, mid: &mid, at: ts, kind: super::post_proof::ChangeKind::Delete };
        super::post_proof::change_proven(Some(d), &proved).is_some()
    }) {
        let _ = store.set_deletion_dev(&mid, dev);
    }
    drop(store);
    if let (Some(s_id), Some(c_id)) = (sid, cid) {
        let _ = event_tx.send(NetworkEvent::ChannelMessageDeleted {
            server_id: s_id,
            channel_id: c_id,
            message_id: mid,
            deleted_at: ts,
        }).await;
    }
}

/// Handle a LIVE DM `MessageEnvelope::EditMessage` (Olm; MLS carries no DMs).
/// `sender` is the transport DEVICE, a friend's or our own sibling's.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_dm_edit(
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender: &str,
    local_master: &str,
    mid: String,
    new_text: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    limit: StampLimit,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let Some(change) = live_dm_change(&store, &mid, sender, local_master) else {
        hollow_log!("[HOLLOW-EDIT] Rejected: {sender} may not edit DM {mid}");
        return;
    };
    let row = RowExtras::load_dm(&store, &mid);
    if !verify_message_signature_v2(
        &change.signer, sig.as_deref(), pk.as_deref(), "dm", &change.ctx,
        ts, &row.as_signed(&mid), &new_text, &mut PkCache::new(),
    ) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED DM edit of {mid} from {sender} (signer {}) — signature verification FAILED", change.signer);
        return;
    }
    if store.edit_dm_message(&mid, &new_text, ts, sig.as_deref(), pk.as_deref(), limit) != Ok(true) {
        return;
    }
    // Carries sig/pk so the receiver's Proof dialog verifies the edit's signature,
    // not the original's.
    let _ = event_tx.send(NetworkEvent::DmMessageEdited {
        peer_id: change.convo,
        message_id: mid,
        new_text,
        edited_at: ts,
        signature: sig,
        public_key: pk,
    }).await;
}

/// Handle a LIVE DM `MessageEnvelope::DeleteMessage` (Olm; MLS carries no DMs).
/// `sender` is the transport DEVICE, a friend's or our own sibling's.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_dm_delete(
    event_tx: &mpsc::Sender<NetworkEvent>,
    sender: &str,
    local_master: &str,
    mid: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    limit: StampLimit,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let Some(change) = live_dm_change(&store, &mid, sender, local_master) else {
        hollow_log!("[HOLLOW-SECURITY] REJECTED DeleteMessage (DM) from {sender}: may not delete {mid}");
        return;
    };
    // SECURITY: an unauthenticated delete is a censorship primitive; "dm-delete"
    // signs the row's CURRENT text and structural fields.
    let row = RowExtras::load_dm(&store, &mid);
    let current_text = row.text.clone().unwrap_or_default();
    if !verify_message_signature_v2(
        &change.signer, sig.as_deref(), pk.as_deref(), "dm-delete", &change.ctx,
        ts, &row.as_signed(&mid), &current_text, &mut PkCache::new(),
    ) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED DM delete of {mid} from {sender} (signer {}) — signature verification FAILED", change.signer);
        return;
    }
    if store.hide_dm_message(&mid, ts, sig.as_deref(), pk.as_deref(), limit) != Ok(true) {
        return;
    }
    let _ = event_tx.send(NetworkEvent::DmMessageDeleted {
        peer_id: change.convo,
        message_id: mid,
        deleted_at: ts,
    }).await;
}

/// Handle a LIVE channel `MessageEnvelope::AddReaction` from any transport;
/// `peer_str` is the reactor's MASTER. A DM-shaped reaction (no `sid`) is dropped:
/// DM reactions ride Olm only.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_add_reaction(
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    server_state: Option<&ServerState>,
    peer_str: &str,
    mid: String,
    emoji: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    limit: StampLimit,
    db_path: &str,
    db_passphrase: &str,
) {
    // Choke-point validation for EVERY inbound add path: a short Unicode emoji or
    // a well-formed custom emote token, nothing else reaches the DB.
    if !super::emotes::valid_reaction_emoji(&emoji) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED reaction from {peer_str} — invalid emoji string ({} bytes)", emoji.len());
        return;
    }
    let (Some(s_id), Some(c_id)) = (sid, cid) else { return };
    let Some(state) = live_change_state(server_state, &s_id, "reaction") else { return };
    // LIVE only, mirroring the post gate; reaction REMOVALS stay allowed.
    if live_change_dropped(state, peer_str, &c_id, "reaction") {
        return;
    }
    // SECURITY: a LIVE reaction must carry a signature that verifies, or an unsigned
    // reaction is attributable to anyone. The payload has its own grammar, so no v2 is needed.
    if reaction_sig_rejected(peer_str, "reaction", &mid, &emoji, ts, sig.as_deref(), pk.as_deref()) {
        return;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    if !channel_reaction_target_ok(&store, &mid, &s_id, &c_id) {
        return;
    }
    let change = super::post_proof::Change {
        sid: &s_id, cid: &c_id, signer: peer_str, mid: &mid, at: ts, kind: super::post_proof::ChangeKind::React { emoji: &emoji, add: true },
    };
    let post_ts = store.get_channel_message_sig_row(&mid).map_or(ts, |r| r.timestamp);
    if super::post_proof::change_refused(state, &change, post_ts, dev.as_deref(), "live") {
        return;
    }
    let dev = dev.filter(|d| super::post_proof::change_proven(Some(d), &change).is_some());
    // A refused add (a replay older than its own removal, older than the reactor's
    // three latest, a stamp past its frame's) shows nothing either.
    let displaced = match store.add_reaction(&mid, &emoji, peer_str, ts, sig.as_deref(), pk.as_deref(), limit) {
        Ok(AddOutcome::Added { displaced }) => displaced,
        Ok(AddOutcome::Replaced) => None,
        _ => return,
    };
    if let Some(dev) = dev.as_deref() {
        let _ = store.set_reaction_dev(&mid, &emoji, peer_str, ts, dev);
    }
    drop(store);
    if let Some(gone) = displaced {
        let _ = event_tx.send(NetworkEvent::ChannelReactionRemoved {
            server_id: s_id.clone(),
            channel_id: c_id.clone(),
            message_id: mid.clone(),
            emoji: gone,
            reactor: peer_str.to_string(),
            removed_at: ts,
        }).await;
    }
    let _ = event_tx.send(NetworkEvent::ChannelReactionAdded {
        server_id: s_id,
        channel_id: c_id,
        message_id: mid,
        emoji,
        reactor: peer_str.to_string(),
        added_at: ts,
    }).await;
}

/// SECURITY: `true` = this SYNCED reaction may be stored. Reactions riding a sync
/// batch used to be inserted unverified: the item-level backfill check covers the
/// MESSAGE, not the reaction rows hanging off it, and each names its own reactor,
/// so a responder could attribute
/// any reaction to any member. Same grammar and signer rule as the live path,
/// `reaction:{mid}:{emoji}:{ts}` signed by the reactor's MASTER; sync items only
/// carry ADDITIONS. Absent is refused alongside invalid.
pub(crate) fn sync_reaction_accepted(mid: &str, r: &super::types::SyncReactionItem) -> bool {
    sync_reaction_signed(mid, r, "reaction")
}

/// [`sync_reaction_accepted`] for a synced removal (`SyncMessageItem::unreacts`):
/// `unreaction:{mid}:{emoji}:{ts}` signed by the reactor's MASTER.
pub(crate) fn sync_unreaction_accepted(mid: &str, r: &super::types::SyncReactionItem) -> bool {
    sync_reaction_signed(mid, r, "unreaction")
}

fn sync_reaction_signed(mid: &str, r: &super::types::SyncReactionItem, kind: &str) -> bool {
    let reactor = super::resolver::resolve(&r.p);
    let payload = format!("{kind}:{}:{}:{}", mid, r.e, r.ts);
    if verify_message_signature(&reactor, r.sig.as_deref(), r.pk.as_deref(), &payload) {
        return true;
    }
    hollow_log!(
        "[HOLLOW-SECURITY] REJECTED synced {kind} on {mid} claiming reactor {reactor} — {}",
        if r.sig.is_none() && r.pk.is_none() { "NO signature" } else { "signature INVALID" }
    );
    false
}

/// Store the reactions riding one backfilled DM row: each signed by its reactor, who
/// must be one of the two parties of the row's conversation.
#[cfg(test)]
pub(crate) fn store_synced_dm_reactions(
    store: &crate::storage::MessageStore,
    mid: &str,
    reactions: &[super::types::SyncReactionItem],
    local_master: &str,
) {
    let convo = store.get_dm_message_peer(mid).unwrap_or_default();
    let _ = land_synced_dm_reactions(store, &convo, mid, reactions, &[], local_master, StampLimit::stored_now());
}

/// Whether a SYNCED DM reaction (or removal) by `reactor`, a master as every copy stores
/// it, may land on `mid`: a DM row (never one whose id a channel post holds, HOL-SEC-252)
/// whose conversation is the reactor, not blocked, or our own master. Unlike the live
/// gate this never meets a transport id, so our own master is a party here, not a bare
/// id (G1 is about frames).
pub(crate) fn dm_synced_reactor_ok(store: &crate::storage::MessageStore, mid: &str, reactor: &str, local_master: &str) -> bool {
    let ok = !store.channel_message_exists(mid)
        && store.get_dm_message_peer(mid).is_some_and(|peer| {
            reactor == local_master || (reactor == peer && !super::blocklist::is_blocked(reactor))
        });
    if !ok {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced DM reaction on {mid} by {reactor}: not a party of that conversation");
    }
    ok
}

/// Land the removals, then the adds, riding one backfilled DM row of `convo`
/// (HOL-SEC-247): each signed by its reactor's master, who must be one of the two
/// parties (`dm_synced_reactor_ok`, which also refuses a channel post's id), dated
/// within `limit`. Returns the events of what changed, a displaced reaction included.
pub(crate) fn land_synced_dm_reactions(
    store: &crate::storage::MessageStore,
    convo: &str,
    mid: &str,
    reactions: &[super::types::SyncReactionItem],
    unreacts: &[super::types::SyncReactionItem],
    local_master: &str,
    limit: StampLimit,
) -> Vec<NetworkEvent> {
    let mut events = Vec::new();
    let removed = |events: &mut Vec<NetworkEvent>, emoji: String, reactor: &str, at: i64| {
        events.push(NetworkEvent::DmReactionRemoved {
            peer_id: convo.to_string(), message_id: mid.to_string(), emoji, reactor: reactor.to_string(), removed_at: at,
        });
    };
    // Before the adds, so a re-add after a removal lands in order.
    for r in unreacts {
        let reactor = super::resolver::resolve(&r.p);
        if !sync_unreaction_accepted(mid, r) || !dm_synced_reactor_ok(store, mid, &reactor, local_master) {
            continue;
        }
        if store.remove_reaction(mid, &r.e, &reactor, r.ts, r.sig.as_deref(), r.pk.as_deref(), None, limit) == Ok(true) {
            removed(&mut events, r.e.clone(), &reactor, r.ts);
        }
    }
    for r in reactions {
        let reactor = super::resolver::resolve(&r.p);
        if !sync_reaction_accepted(mid, r) || !dm_synced_reactor_ok(store, mid, &reactor, local_master) {
            continue;
        }
        let Ok(outcome) = store.add_reaction(mid, &r.e, &reactor, r.ts, r.sig.as_deref(), r.pk.as_deref(), limit) else { continue };
        if !outcome.landed() {
            continue;
        }
        if let AddOutcome::Added { displaced: Some(gone) } = outcome {
            removed(&mut events, gone, &reactor, r.ts);
        }
        events.push(NetworkEvent::DmReactionAdded {
            peer_id: convo.to_string(), message_id: mid.to_string(), emoji: r.e.clone(), reactor, added_at: r.ts,
        });
    }
    events
}

/// SECURITY: true = drop this LIVE reaction add or remove, signature missing or
/// invalid. Reactions sign `{kind}:{mid}:{emoji}:{ts}`, which already binds the
/// message id, so a valid signature cannot be replayed onto another message or
/// emoji. Sync-batch reactions go through [`sync_reaction_accepted`] instead.
pub(crate) fn reaction_sig_rejected(
    reactor: &str,
    kind: &str,
    mid: &str,
    emoji: &str,
    ts: i64,
    sig: Option<&str>,
    pk: Option<&str>,
) -> bool {
    let payload = format!("{kind}:{mid}:{emoji}:{ts}");
    if !verify_message_signature(reactor, sig, pk, &payload) {
        hollow_log!(
            "[HOLLOW-SECURITY] REJECTED {kind} on {mid} claiming reactor {reactor} — signature verification FAILED"
        );
        return true;
    }
    false
}

/// Handle a LIVE channel `MessageEnvelope::RemoveReaction` from any transport;
/// `peer_str` is the reactor's MASTER, and only its own reaction goes.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_remove_reaction(
    event_tx: &mpsc::Sender<NetworkEvent>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    server_state: Option<&ServerState>,
    peer_str: &str,
    mid: String,
    emoji: String,
    ts: i64,
    sig: Option<String>,
    pk: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    limit: StampLimit,
    db_path: &str,
    db_passphrase: &str,
) {
    let (Some(s_id), Some(c_id)) = (sid, cid) else { return };
    let Some(state) = live_change_state(server_state, &s_id, "reaction removal") else { return };
    // SECURITY: same rule as the add path — see `reaction_sig_rejected`.
    if reaction_sig_rejected(peer_str, "unreaction", &mid, &emoji, ts, sig.as_deref(), pk.as_deref()) {
        return;
    }
    let change = super::post_proof::Change {
        sid: &s_id, cid: &c_id, signer: peer_str, mid: &mid, at: ts, kind: super::post_proof::ChangeKind::React { emoji: &emoji, add: false },
    };
    let removed = crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|store| {
        let post_ts = store.get_channel_message_sig_row(&mid).map_or(ts, |r| r.timestamp);
        let proven = dev.as_deref().filter(|d| super::post_proof::change_proven(Some(d), &change).is_some());
        !super::post_proof::change_refused(state, &change, post_ts, dev.as_deref(), "live")
            && store.remove_reaction(&mid, &emoji, peer_str, ts, sig.as_deref(), pk.as_deref(), proven, limit) == Ok(true)
    });
    if !removed {
        return;
    }
    let _ = event_tx.send(NetworkEvent::ChannelReactionRemoved {
        server_id: s_id,
        channel_id: c_id,
        message_id: mid,
        emoji,
        reactor: peer_str.to_string(),
        removed_at: ts,
    }).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;

    /// The offline 0x09 copy of an MLS post waits on the post's save, as the room
    /// frame does; a copy with no save to wait on goes at once.
    #[test]
    fn an_offline_copy_of_an_mls_post_waits_on_its_save() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let olm = OlmManager::new();
        let mut state = ServerState::new("srv".into(), "s".into(), "me".into());
        let cid = state.channels.keys().next().unwrap().clone();
        state.members.insert("away".into(), crate::crdt::server_state::MemberInfo { peer_id: "away".into(), display_name: "away".into() });
        let peers = HashMap::new();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mls_copy = Some((b"mls".to_vec(), Some(crate::crypto::MlsSaved::failed(1))));
        queue_offline_channel_push(&olm, &tx, &peers, &state, "me", "srv", &cid, &Default::default(), &mls_copy);
        let cmd = rx.try_recv().expect("a copy for the offline member");
        assert!(
            matches!(&cmd, super::super::ws_client::WsCommand::AfterMlsSave { frame, .. } if matches!(**frame, super::super::ws_client::WsCommand::SendChannelDirect { .. })),
            "an MLS copy skipped the save wait: {cmd:?}"
        );
        queue_offline_channel_push(&olm, &tx, &peers, &state, "me", "srv", &cid, &Default::default(), &Some((b"plain".to_vec(), None)));
        assert!(matches!(rx.try_recv(), Ok(super::super::ws_client::WsCommand::SendChannelDirect { .. })));
        crate::node::resolver::clear_for_test();
    }

    /// A post its sender had no group to encrypt with still leaves the offline member a
    /// frame: an empty room reads as nothing new on the woken phone, and stays silent.
    #[test]
    fn lgpush2_a_post_without_a_group_leaves_its_offline_member_a_frame() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let olm = OlmManager::new();
        let mut state = ServerState::new("srv".into(), "s".into(), "me".into());
        let cid = state.channels.keys().next().unwrap().clone();
        state.members.insert("away".into(), crate::crdt::server_state::MemberInfo { peer_id: "away".into(), display_name: "away".into() });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        queue_offline_channel_push(&olm, &tx, &HashMap::new(), &state, "me", "srv", &cid, &Default::default(), &None);
        let Ok(super::super::ws_client::WsCommand::SendChannelDirect { data, .. }) = rx.try_recv() else { panic!("a push for the offline member") };
        assert!(
            matches!(
                serde_json::from_slice(&data),
                Ok(HavenMessage::MlsChannelMessage { server_id, body, channel_id: None }) if server_id == "srv" && body.is_empty()
            ),
            "the offline member's phone finds nothing in the room",
        );
        crate::node::resolver::clear_for_test();
    }

    // ── Deletion propagation through sync (0.8.4) — REJECT-ABSENT ──────
    //
    // Unit twins of the multi-node harness deletion tests: the apply helpers
    // against a real store, mirroring crypto_handler's v2 tamper tests.

    fn mem_store() -> crate::storage::MessageStore {
        crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).expect("open store")
    }

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &NativeKeypair) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    /// Sign a channel deletion exactly like `handle_delete_channel_message`:
    /// "ch-delete" over the row's structural extras + current text.
    #[allow(clippy::too_many_arguments)]
    fn sign_channel_delete(
        store: &crate::storage::MessageStore,
        signer_kp: &NativeKeypair,
        signer_pk_b64: &str,
        sender: &str,
        sid: &str,
        cid: &str,
        mid: &str,
        ts: i64,
    ) -> (Option<String>, Option<String>) {
        let row = RowExtras::load_channel(store, mid);
        let text = row.text.clone().unwrap_or_default();
        sign_message_versioned(
            signer_kp, signer_pk_b64, "ch-delete", &format!("{sid}:{cid}"),
            sender, ts, &row.as_signed(mid), &text,
        )
    }

    /// REJECT-ABSENT at the apply site: absent proof → dropped; a non-author
    /// proof → dropped (pk↔author binding); tampered ts → dropped; the
    /// author's real proof → hidden AND the proof stored for onward serving.
    #[test]
    fn synced_channel_deletion_requires_author_proof() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let author = kp(231);
        let author_id = author.peer_id();
        let author_pk = pk_b64(&author);
        let (sid, cid, mid) = ("srv-1", "chan-1", "mid-del-1");
        store.insert_channel_message(
            sid, cid, &author_id, "to be deleted", false, 1_000,
            None, None, Some(mid), None, None, Some(1_000_000),
            None, crate::storage::messages::RowV4::NONE
        ).unwrap();
        let mut cache = PkCache::new();

        // Absent proof (legacy responder or omit-the-sig attack) → dropped.
        assert!(!apply_verified_channel_deletion(
            &store, sid, cid, mid, 2_000, None, None, &mut cache,
        ));
        assert_eq!(store.get_channel_message_hidden_at(mid), None, "absent proof must not hide");

        // Forged proof: a NON-AUTHOR signs the correct payload with their own
        // key — the pk↔author binding rejects it (the censorship attack).
        let evil = kp(232);
        let evil_pk = pk_b64(&evil);
        let (esig, epk) = sign_channel_delete(&store, &evil, &evil_pk, &author_id, sid, cid, mid, 2_000);
        assert!(!apply_verified_channel_deletion(
            &store, sid, cid, mid, 2_000, esig.as_deref(), epk.as_deref(), &mut cache,
        ));
        assert_eq!(store.get_channel_message_hidden_at(mid), None, "a non-author proof must not hide");

        // The author's real proof — but served with a shifted timestamp → dropped.
        let (sig, pk) = sign_channel_delete(&store, &author, &author_pk, &author_id, sid, cid, mid, 2_000);
        assert!(!apply_verified_channel_deletion(
            &store, sid, cid, mid, 2_001, sig.as_deref(), pk.as_deref(), &mut cache,
        ));

        // The real proof with its real timestamp → newly hidden + proof stored.
        assert!(apply_verified_channel_deletion(
            &store, sid, cid, mid, 2_000, sig.as_deref(), pk.as_deref(), &mut cache,
        ));
        assert_eq!(store.get_channel_message_hidden_at(mid), Some(2_000));
        let (pts, psig, ppk) = store.load_deletion_proof(mid)
            .expect("proof stored so THIS node can re-serve the deletion");
        assert_eq!(pts, 2_000);
        assert_eq!(Some(psig.as_str()), sig.as_deref());
        assert_eq!(Some(ppk.as_str()), pk.as_deref());

        // Sync overlap re-apply: converged → quiet no-op (no fresh event).
        assert!(!apply_verified_channel_deletion(
            &store, sid, cid, mid, 2_000, sig.as_deref(), pk.as_deref(), &mut cache,
        ));
    }

    /// DM deletions bind to the ROW's direction: the signer derives from OUR
    /// is_mine, so a friend cannot censor OUR message with their own valid key.
    #[test]
    fn synced_dm_deletion_binds_author_direction() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let us = kp(233);
        let them = kp(234);
        let (us_id, them_id) = (us.peer_id(), them.peer_id());
        let (us_pk, them_pk) = (pk_b64(&us), pk_b64(&them));
        let mut cache = PkCache::new();

        // THEIR message (our is_mine=false): their proof (ctx = us) hides it.
        store.insert(&them_id, "their message", false, 1_000, None, None, Some("dm-1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        let row = RowExtras::load_dm(&store, "dm-1");
        let (sig, pk) = sign_message_versioned(
            &them, &them_pk, "dm-delete", &us_id, &them_id, 2_000,
            &row.as_signed("dm-1"), &row.text.clone().unwrap_or_default(),
        );
        assert!(apply_verified_dm_deletion(
            &store, &us_id, "dm-1", 2_000, sig.as_deref(), pk.as_deref(), &mut cache,
        ));
        assert_eq!(store.get_dm_message_hidden_at("dm-1"), Some(2_000));

        // OUR message (is_mine=true): the friend signs a "deletion" of it with
        // their own key, and the row says WE authored it, so it must be rejected.
        store.insert(&them_id, "our message", true, 3_000, None, None, Some("dm-2"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        let row2 = RowExtras::load_dm(&store, "dm-2");
        let text2 = row2.text.clone().unwrap_or_default();
        let (esig, epk) = sign_message_versioned(
            &them, &them_pk, "dm-delete", &us_id, &them_id, 4_000,
            &row2.as_signed("dm-2"), &text2,
        );
        assert!(!apply_verified_dm_deletion(
            &store, &us_id, "dm-2", 4_000, esig.as_deref(), epk.as_deref(), &mut cache,
        ));
        assert_eq!(store.get_dm_message_hidden_at("dm-2"), None, "a friend must not delete OUR message");

        // Our own proof (signer = us, ctx = the convo peer) does hide it.
        let (sig2, pk2) = sign_message_versioned(
            &us, &us_pk, "dm-delete", &them_id, &us_id, 4_000,
            &row2.as_signed("dm-2"), &text2,
        );
        assert!(apply_verified_dm_deletion(
            &store, &us_id, "dm-2", 4_000, sig2.as_deref(), pk2.as_deref(), &mut cache,
        ));
        assert_eq!(store.get_dm_message_hidden_at("dm-2"), Some(4_000));
    }

    /// Outbound builder: a signed deletion is served as (proof ts, sig, pk);
    /// a legacy bare-hidden row is served with NO proof (receivers drop it);
    /// a visible row is untouched.
    #[test]
    fn deletion_proof_fields_serves_only_signed_proofs() {
        let store = mem_store();
        store.insert_channel_message("s", "c", "peer-a", "signed del", false, 1_000, None, None, Some("m-signed"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.insert_channel_message("s", "c", "peer-a", "legacy del", false, 1_100, None, None, Some("m-legacy"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.hide_channel_message("m-signed", 2_000, Some("SIG"), Some("PK"), crate::storage::messages::StampLimit::stored_now()).unwrap();
        store.set_channel_message_hidden("m-legacy", 2_100).unwrap();

        assert_eq!(
            deletion_proof_fields(&store, Some(2_000), Some("m-signed")),
            (Some(2_000), Some("SIG".to_string()), Some("PK".to_string())),
        );
        assert_eq!(
            deletion_proof_fields(&store, Some(2_100), Some("m-legacy")),
            (Some(2_100), None, None),
        );
        assert_eq!(deletion_proof_fields(&store, None, Some("m-signed")), (None, None, None));
    }

    // ── 0.8.5: sync-batch reactions ────────────

    fn reaction_item(
        signer: Option<&NativeKeypair>,
        reactor: &str,
        mid: &str,
        emoji: &str,
        ts: i64,
    ) -> crate::node::types::SyncReactionItem {
        let (sig, pk) = match signer {
            Some(k) => sign_message(k, &pk_b64(k), &format!("reaction:{mid}:{emoji}:{ts}")),
            None => (None, None),
        };
        crate::node::types::SyncReactionItem { dev: None,
            e: emoji.to_string(), p: reactor.to_string(), ts, sig, pk,
        }
    }

    /// Issue #45 follow-up: a card riding a sync batch is covered by the SAME
    /// signature that covers the text, because the digest is recomputed from the
    /// shipped preview rather than trusted from the wire's `lp_digest`.
    ///
    /// That ordering is the security property: backfill carries thumbnail bytes a
    /// peer will render, so a swap that kept the author's digest would phish.
    #[test]
    fn synced_link_preview_is_covered_by_the_item_signature() {
        let _g = crate::node::resolver::test_lock();
        let author = kp(242);
        let author_id = author.peer_id();
        let (sid, cid) = ("srv-lp", "chan-lp");
        let (mid, text, ts) = ("lp-item-1", "look https://example.com/x", 7_000i64);

        let card = LinkPreviewRef {
            url: "https://example.com/x".to_string(),
            title: "Real Title".to_string(),
            description: "real body".to_string(),
            domain: "example.com".to_string(),
            site_name: "Example".to_string(),
            thumb_webp_b64: Some("UkVBTA".to_string()),
            thumb_w: Some(800),
            thumb_h: Some(450),
            rich: None,
        };
        let digest = link_preview_digest(&card);
        let extras = SignedExtras {
            mid: Some(mid), reply_to: None, file_id: None,
            order_us: Some(ts * 1000), lp_digest: Some(&digest),
            album: None, blob_pin: None, ext: None
        };
        let (sig, pk) = sign_message_versioned(
            &author, &pk_b64(&author), "ch", &format!("{sid}:{cid}"),
            &author_id, ts, &extras, text,
        );

        // The responder ships card + digest together, as every packer does.
        let item = crate::node::types::SyncMessageItem { hidden_dev: None, lp_dev: None,
            s: author_id.clone(),
            t: text.to_string(),
            ts,
            sig,
            pk,
            mid: Some(mid.to_string()),
            edited_at: None,
            reply_to: None,
            file_id: None,
            file_meta: None,
            hidden_at: None,
            hidden_sig: None,
            hidden_pk: None,
            order_us: Some(ts * 1000),
            lp_digest: Some(digest.clone()),
            lp: Some(Box::new(card.clone())),
            reactions: Vec::new(),
            dev: None,
            album: None, blob_pin: None, msg_ext: None, unreacts: Vec::new(), };

        let verdict = |it: &crate::node::types::SyncMessageItem| {
            let d = crate::node::crypto_handler::backfill_lp_digest(
                it.lp.as_deref(), it.lp_digest.as_deref(),
            );
            let extras = SignedExtras {
                mid: it.mid.as_deref(), reply_to: it.reply_to.as_deref(),
                file_id: it.file_id.as_deref(), order_us: it.order_us,
                lp_digest: d.as_deref(),
                album: None, blob_pin: None, ext: None
            };
            crate::node::crypto_handler::check_backfill_signature(
                &it.s, "ch", &format!("{sid}:{cid}"),
                it.ts, it.edited_at, &extras, &it.t,
                it.sig.as_deref(), it.pk.as_deref(), &mut PkCache::new(),
            )
        };

        assert_eq!(
            verdict(&item),
            crate::node::crypto_handler::BackfillSig::Valid,
            "an intact card must verify — this is what carries previews to a peer \
             that was offline",
        );

        // A responder swaps the card and updates `lp_digest` to match, the best a
        // tamperer can do; recomputing means the author's signature misses it.
        let mut phish = item.clone();
        let evil = LinkPreviewRef {
            title: "Free crypto, click here".to_string(),
            thumb_webp_b64: Some("RVZJTA".to_string()),
            ..card.clone()
        };
        phish.lp_digest = Some(link_preview_digest(&evil));
        phish.lp = Some(Box::new(evil));
        assert_eq!(
            verdict(&phish),
            crate::node::crypto_handler::BackfillSig::Forged,
            "a swapped card must REJECT the whole item, not land as a preview",
        );

        // Keeping the author's digest while shipping someone else's card is the
        // same attack from the other side, and must fail the same way.
        let mut grafted = item.clone();
        grafted.lp = Some(Box::new(LinkPreviewRef {
            title: "Also not the real title".to_string(),
            ..card.clone()
        }));
        assert_eq!(
            verdict(&grafted),
            crate::node::crypto_handler::BackfillSig::Forged,
            "the wire's lp_digest must not be able to vouch for a different card",
        );

        // Digest-only, no card: a responder whose row arrived before previews rode
        // backfill. Still verifies, stores card-less, which is the behaviour every
        // peer had before this change, and the reason `lp_digest` stays on the wire.
        let mut legacy = item.clone();
        legacy.lp = None;
        assert_eq!(
            verdict(&legacy),
            crate::node::crypto_handler::BackfillSig::Valid,
            "a digest-only item from an older responder must still verify",
        );
    }

    /// Reactions riding a sync batch carry their OWN reactor id, so the
    /// item-level backfill verdict does not cover them. Each one must verify
    /// against `reaction:{mid}:{emoji}:{ts}` signed by that reactor.
    #[test]
    fn synced_reaction_requires_its_own_signature() {
        let _g = crate::node::resolver::test_lock();
        let alice = kp(240);
        let mallory = kp(241);
        let (alice_id, mallory_id) = (alice.peer_id(), mallory.peer_id());
        let mid = "r-mid-1";

        // Alice's genuine reaction.
        assert!(sync_reaction_accepted(
            mid, &reaction_item(Some(&alice), &alice_id, mid, "👍", 900),
        ));

        // Unsigned — the shape that used to be inserted verbatim.
        assert!(
            !sync_reaction_accepted(mid, &reaction_item(None, &alice_id, mid, "👍", 900)),
            "an unsigned synced reaction must not be stored",
        );

        // Mallory signs, but the item claims Alice reacted: the pk->claimed
        // reactor binding inside the verify rejects it.
        let mut impersonation = reaction_item(Some(&mallory), &mallory_id, mid, "💀", 901);
        impersonation.p = alice_id.clone();
        assert!(
            !sync_reaction_accepted(mid, &impersonation),
            "a reaction must not be attributable to someone who did not sign it",
        );

        // A real signature replayed onto a DIFFERENT message: the payload binds
        // the mid, so it cannot be moved.
        let real = reaction_item(Some(&alice), &alice_id, mid, "👍", 900);
        assert!(
            !sync_reaction_accepted("some-other-mid", &real),
            "a reaction signature must not replay onto another message",
        );

        // Emoji and timestamp are bound too.
        let mut swapped = reaction_item(Some(&alice), &alice_id, mid, "👍", 900);
        swapped.e = "🤡".to_string();
        assert!(!sync_reaction_accepted(mid, &swapped));
        let mut restamped = reaction_item(Some(&alice), &alice_id, mid, "👍", 900);
        restamped.ts = 5_000;
        assert!(!sync_reaction_accepted(mid, &restamped));
    }

    // ── Sync items never rewrite a row they do not own (HOL-SEC-004) ──────

    /// A channel sync item signed by `k` as its own author.
    fn own_channel_item(
        k: &NativeKeypair, sid: &str, cid: &str, mid: &str, text: &str, ts: i64,
        edited_at: Option<i64>, file_id: Option<&str>, lp: Option<&LinkPreviewRef>,
    ) -> crate::node::types::SyncMessageItem {
        let digest = lp.map(link_preview_digest);
        let extras = SignedExtras {
            mid: Some(mid), reply_to: None, file_id,
            order_us: Some(ts * 1000), lp_digest: digest.as_deref(), album: None, blob_pin: None, ext: None
        };
        let (sig, pk) = sign_message_versioned(
            k, &pk_b64(k), "ch", &format!("{sid}:{cid}"), &k.peer_id(),
            edited_at.unwrap_or(ts), &extras, text,
        );
        crate::node::types::SyncMessageItem { hidden_dev: None, lp_dev: None,
            s: k.peer_id(), t: text.to_string(), ts, sig, pk,
            mid: Some(mid.to_string()), edited_at, reply_to: None,
            file_id: file_id.map(str::to_string), file_meta: None,
            hidden_at: None, hidden_sig: None, hidden_pk: None,
            order_us: Some(ts * 1000), lp_digest: digest, lp: lp.map(|c| Box::new(c.clone())),
            reactions: Vec::new(), album: None, dev: None, blob_pin: None, msg_ext: None, unreacts: Vec::new(), }
    }

    fn file_meta_for(fid: &str, sender: &str, name: &str) -> crate::node::types::SyncFileMetaItem {
        crate::node::types::SyncFileMetaItem { dev: None, blob: None, vm: None,
            fid: fid.to_string(), name: name.to_string(), ext: "pdf".to_string(),
            mime: "application/pdf".to_string(), size: 10, img: false, w: None, h: None,
            mid: None, ts: 1_000, sender: sender.to_string(), vthumb: None, thumb: None, sha256: None,
        }
    }

    #[test]
    fn authz_synced_channel_item_cannot_rewrite_another_authors_row() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (bob, mallory, alice) = (kp(101), kp(102), kp(103));
        let (sid, cid, mid, text) = ("srv-b1", "chan-b1", "bob-msg-1", "meet at noon");
        let ingest = |item: &crate::node::types::SyncMessageItem| {
            crate::node::sync_handler::ingest_synced_channel_item(
                &store, sid, cid, item, &alice.peer_id(), &mut PkCache::new(),
            )
        };

        let bobs = own_channel_item(&bob, sid, cid, mid, text, 1_000, None, Some("bob-file"), None);
        let mut with_card = bobs.clone();
        with_card.file_meta = Some(file_meta_for("bob-file", &bob.peer_id(), "photo.pdf"));
        assert_eq!(ingest(&with_card).0, 1, "Bob's own item inserts his row");

        // Re-attribution, with a self-signed deletion riding the same item.
        let mut claim = own_channel_item(&mallory, sid, cid, mid, text, 1_000, None, None, None);
        let (hsig, hpk) = sign_channel_delete(
            &store, &mallory, &pk_b64(&mallory), &mallory.peer_id(), sid, cid, mid, 2_000,
        );
        (claim.hidden_at, claim.hidden_sig, claim.hidden_pk) = (Some(2_000), hsig, hpk);
        ingest(&claim);
        assert_eq!(store.get_channel_message_sender(mid).as_deref(), Some(bob.peer_id().as_str()));
        assert_eq!(store.get_channel_message_hidden_at(mid), None);

        // Text rewrite under Bob's name, and a card grafted onto his text.
        ingest(&own_channel_item(&mallory, sid, cid, mid, "send money", 1_000, Some(3_000), None, None));
        let card = LinkPreviewRef {
            url: "https://evil.example/".to_string(), title: "Login".to_string(),
            description: String::new(), domain: "evil.example".to_string(),
            site_name: String::new(), thumb_webp_b64: None, thumb_w: None, thumb_h: None, rich: None,
        };
        ingest(&own_channel_item(&mallory, sid, cid, mid, text, 1_000, Some(3_000), None, Some(&card)));
        let row = store.get_channel_message_sig_row(mid).expect("row");
        assert_eq!(row.text, text);
        assert_eq!(row.link_preview, None);

        // Mallory's own message relabelling Bob's file card.
        let mut relabel = own_channel_item(&mallory, sid, cid, "mal-1", "hi", 1_500, None, Some("bob-file"), None);
        relabel.file_meta = Some(file_meta_for("bob-file", &bob.peer_id(), "invoice.pdf"));
        ingest(&relabel);
        let mut smuggled = own_channel_item(&mallory, sid, cid, "mal-2", "hi", 1_600, None, None, None);
        smuggled.file_meta = Some(file_meta_for("bob-file", &bob.peer_id(), "invoice.pdf"));
        ingest(&smuggled);
        assert_eq!(store.get_file_metadata("bob-file").unwrap().unwrap().file_name, "photo.pdf");

        // Bob's own edit signed for ANOTHER channel does not land on this row.
        let elsewhere = own_channel_item(&bob, sid, "chan-other", mid, "moved", 1_000, Some(4_000), None, None);
        crate::node::sync_handler::ingest_synced_channel_item(
            &store, sid, "chan-other", &elsewhere, &alice.peer_id(), &mut PkCache::new(),
        );
        assert_eq!(store.get_channel_message_sig_row(mid).unwrap().text, text);

        // The author's own edit of the post as held (its slots) still applies.
        ingest(&own_channel_item(&bob, sid, cid, mid, "meet at one", 1_000, Some(5_000), Some("bob-file"), None));
        assert_eq!(store.get_channel_message_sig_row(mid).unwrap().text, "meet at one");
    }

    /// C-OLM-01: a member serving another member's message cannot move a colon-led
    /// chunk of its text into the preview slot, not onto a row we hold and not as a
    /// fresh row; the genuine copy still lands.
    #[test]
    fn authz_a_synced_item_cannot_move_text_into_another_slot() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (bob, alice) = (kp(131), kp(132));
        let (sid, cid, mid) = ("srv-c1", "chan-c1", "0123456789abcdef0123456789abcdef");
        let text = "Do not click this: https://x.example";
        let ingest = |item: &crate::node::types::SyncMessageItem| {
            crate::node::sync_handler::ingest_synced_channel_item(
                &store, sid, cid, item, &alice.peer_id(), &mut PkCache::new(),
            )
        };
        let genuine = own_channel_item(&bob, sid, cid, mid, text, 1_000, None, None, None);
        let mut resplit = genuine.clone();
        resplit.t = " https://x.example".to_string();
        resplit.lp_digest = Some(":Do not click this".to_string());

        assert_eq!(ingest(&resplit).0, 0, "a fresh row must not land from the re-split");
        assert!(store.get_channel_message_sig_row(mid).is_none());
        assert_eq!(ingest(&genuine).0, 1, "the genuine copy still lands");

        let mut as_edit = resplit.clone();
        as_edit.edited_at = Some(1_000);
        ingest(&as_edit);
        assert_eq!(store.get_channel_message_sig_row(mid).unwrap().text, text, "the held row keeps its text");
    }

    /// The wedged-row heal still converges: a row stored under an unresolvable
    /// device id keeps its author's key, and the author's verified copy repairs it.
    #[test]
    fn synced_channel_item_still_repairs_a_row_wedged_under_a_device_id() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (bob, ghost) = (kp(111), kp(112));
        let (sid, cid, mid) = ("srv-w", "chan-w", "wedged-1");
        let item = own_channel_item(&bob, sid, cid, mid, "hello", 1_000, None, None, None);
        store.insert_channel_message(
            sid, cid, &ghost.peer_id(), "hello", false, 1_000,
            item.sig.as_deref(), item.pk.as_deref(), Some(mid), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE
        ).unwrap();
        crate::node::sync_handler::ingest_synced_channel_item(
            &store, sid, cid, &item, &kp(113).peer_id(), &mut PkCache::new(),
        );
        assert_eq!(store.get_channel_message_sender(mid).as_deref(), Some(bob.peer_id().as_str()));
    }

    #[test]
    fn authz_synced_dm_item_touches_only_its_own_conversation_and_direction() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (bob, mallory) = (kp(121).peer_id(), kp(122).peer_id());
        store.insert(&bob, "from bob", false, 1_000, None, None, Some("dm-b"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.insert(&bob, "to bob", true, 1_100, None, None, Some("dm-a"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        let may = |convo: &str, is_mine: bool, mid: &str| change_may_touch_row(
            &store, &RowScope::Dm { convo, is_mine }, Some(mid),
        );
        assert!(!may(&mallory, false, "dm-b"), "another conversation's row");
        assert!(!may(&bob, true, "dm-b"), "Bob's row claimed as ours");
        assert!(!may(&bob, false, "dm-a"), "our row claimed as Bob's");
        assert!(may(&bob, false, "dm-b"));
        assert!(may(&bob, true, "dm-a"));
        assert!(may(&mallory, false, "not-stored-yet"));
    }
    // ── Live row changes (B3..B8, the live half of HOL-SEC-004) ──────────
    //
    // The live handlers open the DB by path, so these run on a temp file.

    fn file_db() -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("live.db").to_string_lossy().into_owned();
        (tmp, path, "ab".repeat(32))
    }

    fn open(path: &str, pass: &str) -> crate::storage::MessageStore {
        crate::storage::MessageStore::open(path, pass).expect("open store")
    }

    fn evil_card() -> LinkPreviewRef {
        LinkPreviewRef {
            url: "https://evil.example/".to_string(), title: "Login".to_string(),
            description: String::new(), domain: "evil.example".to_string(),
            site_name: String::new(), thumb_webp_b64: None, thumb_w: None, thumb_h: None, rich: None,
        }
    }

    /// Sign `msg_type` over the stored row's extras as `k`, the way a sender does.
    #[allow(clippy::too_many_arguments)]
    fn row_sig(
        path: &str, pass: &str, is_channel: bool, k: &NativeKeypair,
        msg_type: &str, ctx: &str, mid: &str, ts: i64, text: &str,
    ) -> (Option<String>, Option<String>) {
        let store = open(path, pass);
        let row = if is_channel { RowExtras::load_channel(&store, mid) } else { RowExtras::load_dm(&store, mid) };
        sign_message_versioned(k, &pk_b64(k), msg_type, ctx, &k.peer_id(), ts, &row.as_signed(mid), text)
    }

    /// A card attach signed by `k` over the stored row, as `sign_attached_preview` does.
    fn card_sig(
        path: &str, pass: &str, is_channel: bool, k: &NativeKeypair, ctx: &str, mid: &str,
    ) -> AttachSig {
        let store = open(path, pass);
        let row = if is_channel { store.get_channel_message_sig_row(mid) } else { store.get_dm_message_sig_row(mid) };
        let msg_type = if is_channel { "ch" } else { "dm" };
        sign_attached_preview(&row.unwrap(), Some(&evil_card()), k, &pk_b64(k), msg_type, ctx, &k.peer_id(), mid)
    }

    #[allow(clippy::too_many_arguments)]
    async fn live_dm_edit(path: &str, pass: &str, k: &NativeKeypair, local: &str, ctx: &str, mid: &str, text: &str) {
        let (sig, pk) = row_sig(path, pass, false, k, "dm", ctx, mid, 5_000, text);
        let (tx, _rx) = mpsc::channel(16);
        handle_envelope_dm_edit(&tx, &k.peer_id(), local, mid.into(), text.into(), 5_000, sig, pk, crate::storage::messages::StampLimit::stored_now(), path, pass).await;
    }

    async fn live_dm_delete(path: &str, pass: &str, k: &NativeKeypair, local: &str, ctx: &str, mid: &str) {
        let current = open(path, pass).get_dm_message_sig_row(mid).unwrap().text;
        let (sig, pk) = row_sig(path, pass, false, k, "dm-delete", ctx, mid, 6_000, &current);
        let (tx, _rx) = mpsc::channel(16);
        handle_envelope_dm_delete(&tx, &k.peer_id(), local, mid.into(), 6_000, sig, pk, crate::storage::messages::StampLimit::stored_now(), path, pass).await;
    }

    #[allow(clippy::too_many_arguments)]
    async fn live_card(
        path: &str, pass: &str, k: &NativeKeypair, local: &str, ctx: &str, mid: &str,
        place: Option<(&str, &str)>, state: Option<&ServerState>,
    ) {
        let att = card_sig(path, pass, place.is_some(), k, ctx, mid);
        let (tx, _rx) = mpsc::channel(16);
        handle_envelope_link_preview_set(
            &tx, state, &k.peer_id(), local, mid.into(), Some(Box::new(evil_card())),
            att.ts, att.sig, att.pk,
            place.map(|p| p.0.to_string()), place.map(|p| p.1.to_string()), None,
            crate::node::frame_auth::now_ms(), path, pass,
        ).await;
    }

    /// B3, B5, B7: a live DM edit, deletion or card lands only on the sender's own
    /// row in its conversation with us, and our sibling's only on our own row. Each
    /// refused change is validly signed by the device that sends it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_live_dm_change_touches_only_the_senders_own_rows() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (alice, bob, mallory) = (kp(131), kp(132), kp(133));
        let (a, b) = (alice.peer_id(), bob.peer_id());
        {
            let store = open(&path, &pass);
            store.insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
            store.insert(&b, "to bob", true, 1_100, None, None, Some("a1"), None, None, Some(1_100_000), None, crate::storage::messages::RowV4::NONE).unwrap();
        }
        let row = |mid: &str| open(&path, &pass).get_dm_message_sig_row(mid).unwrap();

        live_dm_edit(&path, &pass, &mallory, &a, &a, "b1", "send money").await;
        live_dm_edit(&path, &pass, &bob, &a, &a, "a1", "words in our mouth").await;
        live_dm_edit(&path, &pass, &alice, &a, &b, "b1", "sibling rewrites bob").await;
        assert_eq!(row("b1").text, "from bob");
        assert_eq!(row("a1").text, "to bob");

        live_dm_delete(&path, &pass, &mallory, &a, &a, "b1").await;
        live_dm_delete(&path, &pass, &bob, &a, &a, "a1").await;
        assert_eq!(open(&path, &pass).get_dm_message_hidden_at("b1"), None);
        assert_eq!(open(&path, &pass).get_dm_message_hidden_at("a1"), None);

        live_card(&path, &pass, &mallory, &a, &a, "b1", None, None).await;
        assert_eq!(row("b1").link_preview, None);

        // The row's own author, and our sibling on our own row, still go through.
        live_card(&path, &pass, &bob, &a, &a, "b1", None, None).await;
        assert_eq!(row("b1").link_preview, Some(evil_card()));
        live_dm_edit(&path, &pass, &bob, &a, &a, "b1", "from bob, edited").await;
        live_dm_edit(&path, &pass, &alice, &a, &b, "a1", "to bob, edited").await;
        assert_eq!(row("b1").text, "from bob, edited");
        assert_eq!(row("a1").text, "to bob, edited");
        live_dm_delete(&path, &pass, &bob, &a, &a, "b1").await;
        assert!(open(&path, &pass).get_dm_message_hidden_at("b1").is_some());
    }

    /// B6: a DM reaction attaches only to a row of the reactor's conversation with
    /// us (either direction), or anywhere in our DMs for our own sibling; never to a
    /// channel message or a missing row.
    #[test]
    fn authz_dm_reaction_lands_only_in_the_reactors_conversation() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (a, b, m) = (kp(141).peer_id(), kp(142).peer_id(), kp(143).peer_id());
        store.insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.insert(&b, "to bob", true, 1_100, None, None, Some("a1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.insert_channel_message("srv", "chan", &b, "hi", false, 1_200, None, None, Some("c1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert!(!dm_reaction_target_ok(&store, "b1", &m, &a), "another conversation's row");
        assert!(!dm_reaction_target_ok(&store, "c1", &b, &a), "a channel message");
        assert!(!dm_reaction_target_ok(&store, "gone", &b, &a), "no row");
        assert!(dm_reaction_target_ok(&store, "b1", &b, &a));
        assert!(dm_reaction_target_ok(&store, "a1", &b, &a));
        assert!(dm_reaction_target_ok(&store, "b1", &a, &a), "our sibling");
    }

    /// HOL-SEC-036 (L3). A block dropped new DMs, but a blocked friend's edits,
    /// cards, deletions and reactions on the rows already in our DMs still landed.
    #[test]
    fn authz_a_blocked_friend_changes_nothing_in_our_dms() {
        let _g = crate::node::resolver::test_lock();
        crate::node::blocklist::clear_for_test();
        let store = mem_store();
        let (a, b) = (kp(144).peer_id(), kp(145).peer_id());
        store.insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.insert(&b, "to bob", true, 1_100, None, None, Some("a1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        assert!(live_dm_change(&store, "b1", &b, &a).is_some());
        assert!(dm_reaction_target_ok(&store, "b1", &b, &a));

        crate::node::blocklist::block(&b);
        assert!(
            live_dm_change(&store, "b1", &b, &a).is_none(),
            "HOL-SEC-036: a blocked friend edited, carded or deleted a row in our DMs",
        );
        assert!(
            !dm_reaction_target_ok(&store, "b1", &b, &a),
            "HOL-SEC-036: a blocked friend reacted in our DMs",
        );
        assert!(live_dm_change(&store, "a1", &a, &a).is_some(), "our own sibling is never blocked");
        crate::node::blocklist::clear_for_test();
    }

    /// A device of ours the roster removed, linked or not, edits, deletes, cards and
    /// reacts on no DM row; nor does the bare master. Each kept link judged alone.
    #[test]
    fn authz_a_removed_device_changes_no_own_dm_row() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let store = mem_store();
        let (a, b, gone, sib) = (kp(146).peer_id(), kp(147).peer_id(), kp(148).peer_id(), kp(149).peer_id());
        store.insert(&b, "to bob", true, 1_100, None, None, Some("a1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        crate::node::resolver::seed_self(&a, &[gone.clone(), sib.clone()]);
        assert!(live_dm_change(&store, "a1", &gone, &a).is_some(), "control: a sibling changes our row");
        assert!(dm_reaction_target_ok(&store, "a1", &gone, &a), "control: a sibling reacts");
        crate::node::resolver::mark_revoked(std::slice::from_ref(&gone));
        crate::node::resolver::seed_self(&a, std::slice::from_ref(&gone));
        assert!(live_dm_change(&store, "a1", &gone, &a).is_none(), "a removed device changed our DM row");
        assert!(!dm_reaction_target_ok(&store, "a1", &gone, &a), "a removed device reacted on our DM row");
        crate::node::resolver::note_roster(&a);
        assert!(live_dm_change(&store, "a1", &a, &a).is_none(), "the bare master changed our DM row");
        assert!(!dm_reaction_target_ok(&store, "a1", &a, &a), "the bare master reacted on our DM row");
        assert!(live_dm_change(&store, "a1", &sib, &a).is_some(), "control: a sibling still counts");
        crate::node::resolver::clear_for_test();
    }

    /// A live channel edit, deletion, card or reaction must name the channel its
    /// row sits in. Naming another one passed with the author's own signature for
    /// that context, and left the mute gate reading a server the sender picked.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_live_channel_change_must_name_the_rows_own_channel() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (alice, bob, mallory) = (kp(151), kp(152), kp(153));
        let (a, b, m) = (alice.peer_id(), bob.peer_id(), mallory.peer_id());
        let (sid, cid) = ("srv-a", "chan-a");
        open(&path, &pass).insert_channel_message(
            sid, cid, &b, "hello", false, 1_000, None, None, Some("c1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE
        ).unwrap();
        let text = || open(&path, &pass).get_channel_message_sig_row("c1").unwrap().text;
        let (tx, _rx) = mpsc::channel(64);
        let named = |place: Option<(&str, &str)>| {
            (place.map(|p| p.0.to_string()), place.map(|p| p.1.to_string()))
        };
        // Both servers held, bob and mallory members of each: only the row's place counts.
        let states: HashMap<String, ServerState> = [sid, "srv-b"].into_iter()
            .map(|s| (s.to_string(), test_members_state(s, &[cid, "chan-b"], &[&b, &m])))
            .collect();
        let judged = |place: Option<(&str, &str)>| place.and_then(|(s, _)| states.get(s));

        for place in [Some(("srv-b", "chan-b")), Some((sid, "chan-b")), None] {
            let ctx = place.map(|(s, c)| format!("{s}:{c}")).unwrap_or_else(|| ":".to_string());
            let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", &ctx, "c1", 5_000, "moved");
            let (s, c) = named(place);
            handle_envelope_edit_message(&tx, &bob, judged(place), &b, "c1".into(), "moved".into(), 5_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;
        }
        assert_eq!(text(), "hello");

        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch-delete", "srv-b:chan-b", "c1", 6_000, "hello");
        let (s, c) = named(Some(("srv-b", "chan-b")));
        handle_envelope_delete_message(&tx, &bob, judged(Some(("srv-b", "chan-b"))), &b, "c1".into(), 6_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;
        assert_eq!(open(&path, &pass).get_channel_message_hidden_at("c1"), None);

        live_card(&path, &pass, &bob, &a, "srv-b:chan-b", "c1", Some(("srv-b", "chan-b")), judged(Some(("srv-b", "chan-b")))).await;
        assert_eq!(open(&path, &pass).get_channel_message_sig_row("c1").unwrap().link_preview, None);

        for (place, emoji) in [(Some(("srv-b", "chan-b")), "elsewhere"), (None, "as a DM"), (Some((sid, cid)), "here")] {
            let (sig, pk) = sign_message(&mallory, &pk_b64(&mallory), &format!("reaction:c1:{emoji}:7000"));
            let (s, c) = named(place);
            handle_envelope_add_reaction(&tx, &mallory, judged(place), &m, "c1".into(), emoji.into(), 7_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;
        }
        let reactions = open(&path, &pass).load_reactions_for_messages(&["c1".to_string()]).unwrap();
        assert_eq!(reactions.get("c1"), Some(&vec![("here".to_string(), m.clone(), 7_000)]));

        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", &format!("{sid}:{cid}"), "c1", 5_000, "hello again");
        let (s, c) = named(Some((sid, cid)));
        handle_envelope_edit_message(&tx, &bob, judged(Some((sid, cid))), &b, "c1".into(), "hello again".into(), 5_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;
        assert_eq!(text(), "hello again");
    }

    /// Phase B re-check A-CH04, A-CH05. Dart hears of a channel delete or reaction
    /// only once it was checked and stored: a delete whose store will not open, and a
    /// replayed add older than its reactor's own removal, show nothing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_channel_change_reaches_dart_only_once_stored() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (bob, mallory) = (kp(154), kp(155));
        let (b, m) = (bob.peer_id(), mallory.peer_id());
        let (sid, cid) = ("srv-a", "chan-a");
        open(&path, &pass).insert_channel_message(
            sid, cid, &b, "hello", false, 1_000, None, None, Some("c1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE
        ).unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let place = || (Some(sid.to_string()), Some(cid.to_string()));
        let state = test_members_state(sid, &[cid], &[&b, &m]);
        let held = Some(&state);

        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch-delete", &format!("{sid}:{cid}"), "c1", 6_000, "hello");
        let (s, c) = place();
        let unopenable = format!("{path}-gone/no/such.db");
        handle_envelope_delete_message(&tx, &bob, held, &b, "c1".into(), 6_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &unopenable, &pass).await;
        assert!(rx.try_recv().is_err(), "a delete nobody could check reached Dart");

        let react = |kind: &str, ts: i64| sign_message(&mallory, &pk_b64(&mallory), &format!("{kind}:c1:here:{ts}"));
        let (sig, pk) = react("reaction", 7_000);
        let (s, c) = place();
        handle_envelope_add_reaction(&tx, &mallory, held, &m, "c1".into(), "here".into(), 7_000, sig.clone(), pk.clone(), s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;
        let (usig, upk) = react("unreaction", 8_000);
        let (s, c) = place();
        handle_envelope_remove_reaction(&tx, &mallory, held, &m, "c1".into(), "here".into(), 8_000, usig, upk, s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;
        let (s, c) = place();
        handle_envelope_add_reaction(&tx, &mallory, held, &m, "c1".into(), "here".into(), 7_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;

        let mut added = 0;
        while let Ok(ev) = rx.try_recv() {
            if matches!(ev, NetworkEvent::ChannelReactionAdded { .. }) {
                added += 1;
            }
        }
        assert_eq!(added, 1, "a replayed reaction the store refused still reached Dart");
        assert!(!open(&path, &pass).load_reactions_for_messages(&["c1".to_string()]).unwrap().contains_key("c1"));
    }

    /// Phase B re-check A-CH05. Over Olm, a change for a server we hold no state for
    /// (never joined, or left with its rows kept) is refused before any handler, as
    /// its posts are; every Olm change arm asks.
    #[test]
    fn authz_olm_channel_changes_need_a_server_we_hold() {
        let held: HashMap<String, ServerState> =
            HashMap::from([("srv-a".to_string(), crate::crdt::testkeys::owned_state("srv-a", "A", 191).0)]);
        assert!(olm_change_for_unknown_server(&held, Some("srv-gone"), "edit"));
        assert!(!olm_change_for_unknown_server(&held, Some("srv-a"), "edit"));
        assert!(!olm_change_for_unknown_server(&held, None, "edit"), "a DM change has no server");

        let swarm = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs"))
            .expect("read swarm.rs")
            .replace("\r\n", "\n");
        for (arm, handler) in [
            ("Ok(MessageEnvelope::EditMessage {", "handle_envelope_edit_message("),
            ("Ok(MessageEnvelope::LinkPreviewSet {", "handle_envelope_link_preview_set("),
            ("Ok(MessageEnvelope::DeleteMessage {", "handle_envelope_delete_message("),
            ("Ok(MessageEnvelope::AddReaction {", "handle_envelope_add_reaction("),
            ("Ok(MessageEnvelope::RemoveReaction {", "handle_envelope_remove_reaction("),
        ] {
            let start = swarm.find(arm).unwrap_or_else(|| panic!("missing {arm}"));
            let body = &swarm[start..start + swarm[start..].find(handler).unwrap_or_else(|| panic!("{arm}: no {handler}"))];
            assert!(body.contains("olm_change_for_unknown_server("), "{arm} takes a change for a server we do not hold");
        }
        // HOL-SEC-272: so does every MLS change arm, holding the group being no state.
        for (arm, handler) in [
            ("MessageEnvelope::EditMessage { mid, text: new_text, ts, sig, pk, sid, cid, dev } => {", "handle_envelope_edit_message("),
            ("MessageEnvelope::LinkPreviewSet { mid, lp, ts, sig, pk, sid, cid, dev } => {", "handle_envelope_link_preview_set("),
            ("MessageEnvelope::DeleteMessage { mid, ts, sig, pk, sid, cid, dev } => {", "handle_envelope_delete_message("),
            ("MessageEnvelope::AddReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {", "handle_envelope_add_reaction("),
            ("MessageEnvelope::RemoveReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {", "handle_envelope_remove_reaction("),
        ] {
            let start = swarm.find(&format!("                            {arm}")).unwrap_or_else(|| panic!("missing MLS {arm}"));
            let body = &swarm[start..start + swarm[start..].find(").await;").unwrap_or_else(|| panic!("{arm}: no {handler}"))];
            assert!(
                body.contains("let Some(state) = message_ops::mls_change_state(server_states, sid.as_deref(),")
                    && body.contains(handler) && body.contains("Some(state), "),
                "MLS {arm} takes a change for a server we hold no state for",
            );
        }
    }

    /// C1, C4, C5 at handler level: the Olm and MLS arms both run this ingest
    /// with our state, so a validly signed post from a stranger, or into a channel the
    /// member may not post in, is never stored.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_live_channel_post_is_judged_by_our_state() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv-c", "C", 171);
        let (member, stranger, us) = (kp(181), kp(182), kp(183));
        for id in [member.peer_id(), us.peer_id()] {
            let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
                peer_id: id, display_name: "m".into(),
                follow: None,
                ask: None,
            });
            state.apply_op(&op).unwrap();
        }
        for (cid, posting) in [("general", "everyone"), ("news", "admin")] {
            let op = state.create_op(crate::crdt::operations::CrdtPayload::ChannelAdded {
                channel_id: cid.into(), name: cid.into(), category: None, channel_type: "text".into(),
            });
            state.apply_op(&op).unwrap();
            let op = state.create_op(crate::crdt::operations::CrdtPayload::ChannelPostingChanged {
                channel_id: cid.into(), posting: posting.into(),
            });
            state.apply_op(&op).unwrap();
        }
        let (tx, _rx) = mpsc::channel(16);
        let local = us.peer_id();
        for (k, cid, mid) in [
            (&stranger, "general", "from-stranger"),
            (&member, "news", "into-admin-only"),
            (&member, "general", "fine"),
        ] {
            let extras = SignedExtras {
                mid: Some(mid), reply_to: None, file_id: None, order_us: Some(1_000_000),
                lp_digest: None, album: None, blob_pin: None, ext: None
            };
            let (sig, pk) = sign_message_versioned(
                k, &pk_b64(k), "ch", &format!("srv-c:{cid}"), &k.peer_id(), 1_000, &extras, "hello",
            );
            handle_envelope_channel_message(
                &tx, k, Some(&state), &mut SlowModeClock::default(), &local, k.peer_id(), "srv-c".into(), cid.into(),
                "hello".into(), 1_000, sig, pk, Some(mid.into()), None, None, None, Some(1_000_000), None, None, Default::default(),
                &path, &pass,
            ).await;
        }
        let store = open(&path, &pass);
        assert!(!store.channel_message_exists("from-stranger"));
        assert!(!store.channel_message_exists("into-admin-only"));
        assert!(store.channel_message_exists("fine"));
    }

    /// HOL-SEC-272: a node holding the group but no state for the server judges a post
    /// by nothing, so a validly signed post from someone who is not a member, into a
    /// channel nobody created, must be neither stored nor shown.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn review_t7_an_mls_post_for_a_server_we_hold_no_state_for_is_not_stored() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (stranger, us) = (kp(191), kp(192));
        let (tx, mut rx) = mpsc::channel(16);
        let extras = SignedExtras {
            mid: Some("no-state-post"), reply_to: None, file_id: None, order_us: Some(1_000_000),
            lp_digest: None, album: None, blob_pin: None, ext: None,
        };
        let (sig, pk) = sign_message_versioned(
            &stranger, &pk_b64(&stranger), "ch", "srv-gone:any", &stranger.peer_id(), 1_000, &extras, "hello",
        );
        handle_envelope_channel_message(
            &tx, &stranger, None, &mut SlowModeClock::default(), &us.peer_id(), stranger.peer_id(),
            "srv-gone".into(), "any".into(), "hello".into(), 1_000, sig, pk, Some("no-state-post".into()),
            None, None, None, Some(1_000_000), None, None, (None, None), &path, &pass,
        ).await;
        let store = open(&path, &pass);
        let emitted = matches!(rx.try_recv(), Ok(NetworkEvent::ChannelMessageReceived { .. }));
        assert!(
            !store.channel_message_exists("no-state-post") && !emitted,
            "a post for a server we hold no state for was stored={} emitted={emitted}",
            store.channel_message_exists("no-state-post"),
        );
    }

    // ── Section 2 items 5 and 6: live changes need a member who can see the channel ──

    /// "srv-r" with bob and us as members, "general" open to all and "staff" for
    /// admins only, bob's row "r1" in general and the owner's row "r2" in staff.
    fn change_fixture(path: &str, pass: &str, bob: &NativeKeypair, us: &NativeKeypair) -> ServerState {
        use crate::crdt::operations::CrdtPayload;
        let (mut state, owner) = crate::crdt::testkeys::owned_state("srv-r", "R", 221);
        for op in [
            CrdtPayload::MemberAdded { peer_id: bob.peer_id(), display_name: "b".into(), follow: None, ask: None },
            CrdtPayload::MemberAdded { peer_id: us.peer_id(), display_name: "a".into(), follow: None, ask: None },
            CrdtPayload::ChannelAdded {
                channel_id: "general".into(), name: "general".into(), category: None, channel_type: "text".into(),
            },
            CrdtPayload::ChannelAdded {
                channel_id: "staff".into(), name: "staff".into(), category: None, channel_type: "text".into(),
            },
            CrdtPayload::ChannelVisibilityChanged { channel_id: "staff".into(), visibility: "admin".into() },
        ] {
            let op = state.create_op(op);
            state.apply_op(&op).unwrap();
        }
        let store = open(path, pass);
        for (cid, author, mid) in [("general", bob.peer_id(), "r1"), ("staff", owner, "r2")] {
            store.insert_channel_message(
                "srv-r", cid, &author, "hello", false, 1_000, None, None, Some(mid), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE
            ).unwrap();
        }
        state
    }

    /// Section 2 item 5: a live edit or card on an author's own post needs an author
    /// who is still a member, as a new post does. The same edit lands while it is one.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_removed_author_no_longer_edits_or_recards_live() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (bob, us) = (kp(224), kp(225));
        let b = bob.peer_id();
        let mut state = change_fixture(&path, &pass, &bob, &us);
        let (tx, _rx) = mpsc::channel(16);
        let row = || open(&path, &pass).get_channel_message_sig_row("r1").unwrap();
        let place = || (Some("srv-r".to_string()), Some("general".to_string()));

        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", "srv-r:general", "r1", 5_000, "edited as a member");
        let (s, c) = place();
        handle_envelope_edit_message(&tx, &us, Some(&state), &b, "r1".into(), "edited as a member".into(), 5_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;
        assert_eq!(row().text, "edited as a member");

        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberRemoved { peer_id: b.clone(), seen: None });
        state.apply_op(&op).unwrap();
        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", "srv-r:general", "r1", 6_000, "edited once removed");
        let (s, c) = place();
        handle_envelope_edit_message(&tx, &us, Some(&state), &b, "r1".into(), "edited once removed".into(), 6_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;
        assert_eq!(row().text, "edited as a member", "a removed author rewrote its post live");

        let att = card_sig(&path, &pass, true, &bob, "srv-r:general", "r1");
        let (s, c) = place();
        handle_envelope_link_preview_set(
            &tx, Some(&state), &b, &us.peer_id(), "r1".into(), Some(Box::new(evil_card())),
            att.ts, att.sig, att.pk, s, c, None, crate::node::frame_auth::now_ms(), &path, &pass,
        ).await;
        assert_eq!(row().link_preview, None, "a removed author re-carded its post live");
    }

    /// Section 2 item 6: a live reaction needs a reactor who can see the channel, on
    /// every transport and not only where the channel's subgroup keeps it out.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_reaction_needs_a_reactor_who_can_see_the_channel() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (bob, us) = (kp(226), kp(227));
        let b = bob.peer_id();
        let state = change_fixture(&path, &pass, &bob, &us);
        let (tx, _rx) = mpsc::channel(16);
        for (cid, mid) in [("staff", "r2"), ("general", "r1")] {
            let (sig, pk) = sign_message(&bob, &pk_b64(&bob), &format!("reaction:{mid}:\u{1F44D}:7000"));
            handle_envelope_add_reaction(
                &tx, &us, Some(&state), &b, mid.into(), "\u{1F44D}".into(), 7_000, sig, pk,
                Some("srv-r".into()), Some(cid.into()), None, crate::storage::messages::StampLimit::stored_now(), &path, &pass,
            ).await;
        }
        let reactions = open(&path, &pass).load_reactions_for_messages(&["r1".to_string(), "r2".to_string()]).unwrap();
        assert!(reactions.contains_key("r1"), "a reaction in a channel bob can see lands");
        assert!(!reactions.contains_key("r2"), "a member reacted in a channel it cannot see");
    }

    /// HOL-SEC-272: with no state for the server a live change has nothing to be judged
    /// by, so an edit, card, deletion, reaction, reaction removal or file card the author
    /// validly signed is dropped. The same changes land once we hold the server.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_a_live_change_for_a_server_we_hold_no_state_for_is_dropped() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (bob, us) = (kp(241), kp(242));
        let b = bob.peer_id();
        let (sid, cid) = ("srv-n", "general");
        let ctx = format!("{sid}:{cid}");
        let state = test_member_state(sid, cid, &b);
        open(&path, &pass).insert_channel_message(
            sid, cid, &b, "hello", false, 1_000, None, None, Some("n1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE,
        ).unwrap();
        open(&path, &pass).add_reaction("n1", "held", &b, 1_500, None, None, crate::storage::messages::StampLimit::stored_now()).unwrap();
        let (tx, mut rx) = mpsc::channel(64);
        let place = || (Some(sid.to_string()), Some(cid.to_string()));
        let row = || open(&path, &pass).get_channel_message_sig_row("n1").unwrap();
        let emojis = || -> Vec<String> {
            open(&path, &pass).load_reactions_for_messages(&["n1".to_string()]).unwrap()
                .remove("n1").unwrap_or_default().into_iter().map(|(e, _, _)| e).collect()
        };
        let react = |kind: &str, emoji: &str, ts: i64| sign_message(&bob, &pk_b64(&bob), &format!("{kind}:n1:{emoji}:{ts}"));
        let file_card = |states: &HashMap<String, ServerState>| crate::node::file_handler::header_meta_judged(
            &open(&path, &pass), states, Some(((sid, cid), "n1")), &b, 1_000, "d", None, None,
        );

        for held in [None, Some(&state)] {
            let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", &ctx, "n1", 5_000, "edited");
            let (s, c) = place();
            handle_envelope_edit_message(&tx, &us, held, &b, "n1".into(), "edited".into(), 5_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;

            let att = card_sig(&path, &pass, true, &bob, &ctx, "n1");
            let (s, c) = place();
            handle_envelope_link_preview_set(
                &tx, held, &b, &us.peer_id(), "n1".into(), Some(Box::new(evil_card())),
                att.ts, att.sig, att.pk, s, c, None, crate::node::frame_auth::now_ms(), &path, &pass,
            ).await;

            let (sig, pk) = react("reaction", "added", 7_000);
            let (s, c) = place();
            handle_envelope_add_reaction(&tx, &us, held, &b, "n1".into(), "added".into(), 7_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;

            let (sig, pk) = react("unreaction", "held", 8_000);
            let (s, c) = place();
            handle_envelope_remove_reaction(&tx, &us, held, &b, "n1".into(), "held".into(), 8_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), &path, &pass).await;

            let current = row().text;
            let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch-delete", &ctx, "n1", 9_000, &current);
            let (s, c) = place();
            handle_envelope_delete_message(&tx, &us, held, &b, "n1".into(), 9_000, sig, pk, s, c, None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass).await;

            let mut shown = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                shown.push(match ev {
                    NetworkEvent::ChannelMessageEdited { .. } => "edit",
                    NetworkEvent::ChannelLinkPreviewUpdated { .. } => "card",
                    NetworkEvent::ChannelReactionAdded { .. } => "reaction",
                    NetworkEvent::ChannelReactionRemoved { .. } => "removal",
                    NetworkEvent::ChannelMessageDeleted { .. } => "deletion",
                    _ => "other",
                });
            }
            let r = row();
            let hidden = open(&path, &pass).get_channel_message_hidden_at("n1").is_some();
            let states: HashMap<String, ServerState> = held.map(|s| (sid.to_string(), s.clone())).into_iter().collect();
            let card_ok = file_card(&states).is_ok();
            if held.is_none() {
                assert!(
                    r.text == "hello" && r.link_preview.is_none() && emojis() == ["held"] && !hidden && !card_ok && shown.is_empty(),
                    "with no state: edited={} carded={} reactions={:?} deleted={hidden} file card={card_ok} shown={shown:?}",
                    r.text != "hello", r.link_preview.is_some(), emojis(),
                );
            } else {
                assert!(
                    r.text == "edited" && r.link_preview.is_some() && emojis() == ["added"] && hidden && card_ok && shown.len() == 5,
                    "control with the server held: edited={} carded={} reactions={:?} deleted={hidden} file card={card_ok} shown={shown:?}",
                    r.text == "edited", r.link_preview.is_some(), emojis(),
                );
            }
        }
    }

    /// Section 2 item 6: a reaction riding a backfilled DM row counts only from one of
    /// the conversation's two parties, however validly a third one signed it.
    #[test]
    fn authz_a_synced_dm_reaction_comes_only_from_a_party() {
        let _g = crate::node::resolver::test_lock();
        let store = mem_store();
        let (alice, bob, mallory) = (kp(231), kp(232), kp(233));
        let (a, b, m) = (alice.peer_id(), bob.peer_id(), mallory.peer_id());
        store.insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        let items: Vec<_> = [(&alice, &a), (&bob, &b), (&mallory, &m)]
            .into_iter()
            .map(|(k, id)| reaction_item(Some(k), id, "b1", "\u{1F44D}", 2_000))
            .collect();
        store_synced_dm_reactions(&store, "b1", &items, &a);
        let reactors: Vec<String> = store
            .load_reactions_for_messages(&["b1".to_string()])
            .unwrap()
            .remove("b1")
            .unwrap_or_default()
            .into_iter()
            .map(|(_, reactor, _)| reactor)
            .collect();
        assert!(reactors.contains(&a) && reactors.contains(&b), "both parties' reactions land");
        assert!(!reactors.contains(&m), "a third party's reaction rode a DM backfill in");
    }

    /// C7: slow mode judges a fresh post by our own clock, so spacing future stamps
    /// no longer gets a burst through, while a post replayed from the relay ring
    /// long after it was written still lands, and so does a second copy of one.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn slow_mode_judges_fresh_posts_by_our_clock() {
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv-f", "F", 211);
        let (bob, us) = (kp(214), kp(215));
        let (b, a) = (bob.peer_id(), us.peer_id());
        for op in [
            crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: b.clone(), display_name: "b".into(), follow: None, ask: None, },
            crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: a.clone(), display_name: "a".into(), follow: None, ask: None, },
            crate::crdt::operations::CrdtPayload::ChannelAdded {
                channel_id: "general".into(), name: "general".into(), category: None, channel_type: "text".into(),
            },
            crate::crdt::operations::CrdtPayload::ChannelSlowModeChanged { channel_id: "general".into(), seconds: 60 },
        ] {
            let op = state.create_op(op);
            state.apply_op(&op).unwrap();
        }
        let (tx, _rx) = mpsc::channel(16);
        let mut clock = SlowModeClock::default();
        let now = crate::node::types::now_ms();
        for (mid, ts) in [("first", now), ("spaced", now + 61_000), ("first", now), ("replayed", now - 600_000)] {
            let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "ch", "srv-f:general", &b, ts, &extras, mid);
            handle_envelope_channel_message(
                &tx, &us, Some(&state), &mut clock, &a, b.clone(), "srv-f".into(), "general".into(),
                mid.into(), ts, sig, pk, Some(mid.into()), None, None, None, Some(ts * 1000), None, None, Default::default(),
                &path, &pass,
            ).await;
        }
        let store = open(&path, &pass);
        assert!(store.channel_message_exists("first"));
        assert!(!store.channel_message_exists("spaced"), "a second fresh post inside the window, by our clock");
        assert!(store.channel_message_exists("replayed"), "an old post replayed later is judged by its own stamp");
    }

    /// C11: a body over the size limit is dropped whole on the live post, live edit
    /// and sync paths, never clipped. A full composer of Cyrillic (8,000 bytes) is
    /// stored exactly as sent; the old 4,000-byte clamp cut it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn oversized_message_is_dropped_whole_on_every_path() {
        use crate::node::crypto_handler::MAX_MESSAGE_BYTES;
        let _g = crate::node::resolver::test_lock();
        let (_tmp, path, pass) = file_db();
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv-d", "D", 191);
        let (bob, us) = (kp(194), kp(195));
        let (b, a) = (bob.peer_id(), us.peer_id());
        for op in [
            crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: b.clone(), display_name: "b".into(), follow: None, ask: None, },
            crate::crdt::operations::CrdtPayload::MemberAdded { peer_id: a.clone(), display_name: "a".into(), follow: None, ask: None, },
            crate::crdt::operations::CrdtPayload::ChannelAdded {
                channel_id: "general".into(), name: "general".into(), category: None, channel_type: "text".into(),
            },
        ] {
            let op = state.create_op(op);
            state.apply_op(&op).unwrap();
        }
        let (tx, _rx) = mpsc::channel(16);
        let long = "я".repeat(4_000);
        let over = "x".repeat(MAX_MESSAGE_BYTES + 1);
        let channel_text = |mid: &str| open(&path, &pass).get_channel_message_sig_row(mid).map(|r| r.text);

        for (mid, text) in [("fits", &long), ("too-big", &over)] {
            let extras = SignedExtras { mid: Some(mid), order_us: Some(1_000_000), ..SignedExtras::default() };
            let (sig, pk) = sign_message_versioned(&bob, &pk_b64(&bob), "ch", "srv-d:general", &b, 1_000, &extras, text);
            handle_envelope_channel_message(
                &tx, &us, Some(&state), &mut SlowModeClock::default(), &a, b.clone(), "srv-d".into(), "general".into(),
                text.clone(), 1_000, sig, pk, Some(mid.into()), None, None, None, Some(1_000_000), None, None, Default::default(),
                &path, &pass,
            ).await;
        }
        assert_eq!(channel_text("fits").as_ref(), Some(&long));
        assert_eq!(channel_text("too-big"), None);

        let (sig, pk) = row_sig(&path, &pass, true, &bob, "ch", "srv-d:general", "fits", 5_000, &over);
        handle_envelope_edit_message(
            &tx, &us, Some(&state), &b, "fits".into(), over.clone(), 5_000, sig, pk,
            Some("srv-d".into()), Some("general".into()), None, crate::storage::messages::StampLimit::stored_now(), None, &path, &pass,
        ).await;
        assert_eq!(channel_text("fits").as_ref(), Some(&long), "an oversized edit leaves the row alone");

        open(&path, &pass).insert(&b, "from bob", false, 1_000, None, None, Some("b1"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
        live_dm_edit(&path, &pass, &bob, &a, &a, "b1", &over).await;
        assert_eq!(open(&path, &pass).get_dm_message_sig_row("b1").unwrap().text, "from bob");

        let mut cache = PkCache::new();
        let store = open(&path, &pass);
        for (mid, text, stored) in [("synced-big", &over, 0), ("synced-long", &long, 1)] {
            let item = own_channel_item(&bob, "srv-d", "general", mid, text, 2_000, None, None, None);
            let (inserted, _) = super::super::sync_handler::ingest_synced_channel_item(
                &store, "srv-d", "general", &item, &a, &mut cache,
            );
            assert_eq!(inserted, stored, "{mid}");
        }
        assert_eq!(channel_text("synced-long").as_ref(), Some(&long));
        assert_eq!(channel_text("synced-big"), None);
    }
}

/// A channel's new-post hint, from either lane: surfaced only for a post the sender
/// may make in a channel we may see, and never for our own identity's post.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn deliver_channel_hint(
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &HashMap<String, ServerState>,
    local_peer_str: &str,
    sender_device: &str,
    server_id: String,
    channel_id: String,
    message_id: String,
    has_everyone: bool,
    mentioned_names: Vec<String>,
    reply_to_sender: Option<String>,
    db_path: &str,
    db_passphrase: &str,
) {
    // Our own siblings get the hint too, and a hint for our own post counted it
    // unread on every other device (#80).
    if super::resolver::same_identity(sender_device, local_peer_str) {
        return;
    }
    let Some(state) = server_states.get(&server_id).filter(|state| {
        channel_signal_accepted(
            state, &super::resolver::resolve(sender_device), local_peer_str, &channel_id,
            crate::crdt::hlc::wall_clock_ms(),
        )
    }) else {
        return;
    };
    // Reply-to-ME only: a bare "is a reply" fired the mentions-only level on every
    // reply to anyone (#42).
    let reply_to_own = reply_to_sender
        .as_deref()
        .is_some_and(|s| super::resolver::same_identity(s, local_peer_str));
    let mentions_me = has_everyone || reply_to_own || (!mentioned_names.is_empty() && {
        let own_name = crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|s| s.load_profile_light(local_peer_str).ok().flatten())
            .map(|p| p.display_name);
        super::mentions::hint_names_member(state, local_peer_str, &mentioned_names, own_name.as_deref())
    });
    let _ = event_tx.send(NetworkEvent::ChannelNotificationHint {
        server_id, channel_id, from_peer: sender_device.to_string(),
        message_id, mentions_me,
    }).await;
}

/// A server `sid` with a text channel `cid` everyone may post in and `member` in it: the
/// least state a live post is judged against (a post for a server with no state drops).
#[cfg(test)]
pub(crate) fn test_member_state(sid: &str, cid: &str, member: &str) -> ServerState {
    test_members_state(sid, &[cid], &[member])
}

/// [`test_member_state`] with several text channels and members.
#[cfg(test)]
pub(crate) fn test_members_state(sid: &str, cids: &[&str], members: &[&str]) -> ServerState {
    use crate::crdt::operations::CrdtPayload;
    let (mut state, _owner) = crate::crdt::testkeys::owned_state(sid, "S", 250);
    let members = members.iter().map(|m| CrdtPayload::MemberAdded { peer_id: (*m).into(), display_name: "m".into(), follow: None, ask: None });
    let channels = cids.iter().map(|c| CrdtPayload::ChannelAdded { channel_id: (*c).into(), name: (*c).into(), category: None, channel_type: "text".into() });
    for payload in members.chain(channels).collect::<Vec<_>>() {
        let op = state.create_op(payload);
        state.apply_op(&op).unwrap();
    }
    state
}

// w2-c
#[cfg(test)]
mod w2c_cleared {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;

    const SKEW: i64 = crate::crdt::hlc::MAX_DRIFT_MS as i64;

    async fn deliver(tx: &mpsc::Sender<NetworkEvent>, k: &NativeKeypair, local: &str, mid: &str, ts: i64, path: &str, pass: &str) {
        use base64::Engine as _;
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None };
        let (sig, pk) = sign_message_versioned(k, &pk, "ch", "srv:ch", &k.peer_id(), ts, &extras, "hello");
        let state = super::test_member_state("srv", "ch", &k.peer_id());
        handle_envelope_channel_message(
            tx, k, Some(&state), &mut SlowModeClock::default(), local, k.peer_id(), "srv".into(), "ch".into(),
            "hello".into(), ts, sig, pk, Some(mid.into()), None, None, None, Some(ts * 1000), None, None, Default::default(), path, pass,
        ).await;
    }

    /// History this device cleared, delivered live again (the relay ring replays the
    /// half hour before a reconnect), reaches no pane: no event at all, not even a
    /// duplicate one, which Dart would append. A post after the clear still shows.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w2c_cleared_history_reaches_no_pane() {
        let _g = crate::node::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("m.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (alice, us) = (NativeKeypair::from_secret_bytes(&[31; 32]), NativeKeypair::from_secret_bytes(&[32; 32]));
        let t = 10 * SKEW;
        {
            let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
            store.insert_channel_message("srv", "ch", &alice.peer_id(), "hello", false, t, None, None, Some("m1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
            store.clear_channel_history(t + 5_000).unwrap();
        }
        let (tx, mut rx) = mpsc::channel(16);
        let local = us.peer_id();
        deliver(&tx, &alice, &local, "m1", t, &path, &pass).await;
        deliver(&tx, &alice, &local, "m0", t - SKEW, &path, &pass).await;
        assert!(rx.try_recv().is_err(), "cleared history reached the pane");
        // A row a clear cut short has still to delete shows no more than a refused one.
        crate::storage::MessageStore::open(&path, &pass).unwrap().conn_for_test().execute(
            "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id) VALUES ('srv', 'ch', ?1, 'hello', 0, ?2, 'left')",
            rusqlite::params![alice.peer_id(), t - 2 * SKEW],
        ).unwrap();
        deliver(&tx, &alice, &local, "left", t - 2 * SKEW, &path, &pass).await;
        assert!(rx.try_recv().is_err(), "a row still to be cleared reached the pane");
        deliver(&tx, &alice, &local, "m2", t + 10, &path, &pass).await;
        let shown = rx.try_recv().expect("a post after the clear did not show");
        assert!(matches!(shown, NetworkEvent::ChannelMessageReceived { ref message_id, duplicate: false, .. } if message_id == "m2"));
    }

    /// Every arm that shows a header or a push banner asks the floor first: the Olm
    /// header arm and both push channel arms (the MLS header arm has its own test).
    #[test]
    fn w2c_cleared_history_gates_stay_wired() {
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let read = |f: &str| std::fs::read_to_string(node.join(f)).expect("read node source").replace("\r\n", "\n");
        let (swarm, fetch) = (read("swarm.rs"), read("fetch.rs"));
        let arm = |src: &str, from: &str, to: &str| {
            let start = src.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = src[start..].find(to).unwrap_or_else(|| panic!("missing {to}"));
            src[start..start + end].to_string()
        };
        let olm = arm(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {", "insert_file_metadata(");
        assert!(olm.contains("channel_floor_refuses("), "swarm.rs: the Olm header arm stores cleared history's files");
        assert_eq!(
            fetch.matches("Some(ChannelInsert::Cleared | ChannelInsert::Refused)) {\n").count(), 1,
            "fetch.rs: a push channel arm shows a banner for cleared history",
        );
        let api = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("api").join("network.rs");
        let start = std::fs::read_to_string(api).expect("read network.rs");
        assert!(start.contains("super::storage::finish_interrupted_clear(&store);"), "network.rs: a clear cut short never finishes");
    }
}

// w1: a DM queued for an offline friend keeps its v4 fields through every rewrite.
#[cfg(test)]
mod w1_pending_tests {
    use super::*;
    use crate::node::signed_ext::SignedExt;

    fn queued(pin: &str, map: &SignedExt) -> String {
        serde_json::to_string(&MessageEnvelope::DirectMessage {
            inner: Box::new(DirectMessagePayload {
                text: "[file:f]".into(), ts: 1, sig: Some("s".into()), pk: Some("p".into()), mid: Some("w1-q".into()),
                reply_to: None, file_id: Some("f".into()), link_preview: None, convo: None, order_us: Some(1_000),
                album: None, rd: None, blob_pin: Some(Box::new(pin.into())), msg_ext: Some(Box::new(map.clone())),
            }),
        })
        .unwrap()
    }

    fn fields(entry: &str) -> (Option<String>, Option<SignedExt>, String) {
        let Ok(MessageEnvelope::DirectMessage { inner }) = serde_json::from_str::<MessageEnvelope>(entry) else { panic!("a DM") };
        (inner.blob_pin.map(|p| *p), inner.msg_ext.map(|e| *e), inner.text)
    }

    /// A rewrite that dropped them would ship a v4 signature over v2 fields, and every
    /// receiver would drop the edit or card.
    #[test]
    fn w1_queued_edit_and_card_rewrites_keep_the_pin_and_map() {
        let (pin, map) = ("ab".repeat(32), SignedExt::from_pairs([("k", "v")]));
        let mut entry = queued(&pin, &map);
        rewrite_pending_entry_if_edited(&mut entry, "w1-q", "edited", 2, &Some("s2".into()), &Some("p".into()));
        assert_eq!(fields(&entry), (Some(pin.clone()), Some(map.clone()), "edited".into()));
        let mut entries = [queued(&pin, &map)];
        rewrite_pending_dm_preview(entries.iter_mut(), "w1-q", None, &Some("s3".into()), &Some("p".into()));
        assert_eq!(fields(&entries[0]), (Some(pin), Some(map), "[file:f]".into()));
    }

}

// w1 fix round: the live card and the guest's deletion check on v4 posts.
#[cfg(test)]
mod w1_fix_tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;
    use crate::node::signed_ext::SignedExt;
    use crate::storage::messages::RowV4;
    use base64::Engine as _;

    fn pk_b64(k: &NativeKeypair) -> String {
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    fn card() -> LinkPreviewRef {
        LinkPreviewRef {
            url: "https://example.com/".into(), title: "T".into(), description: String::new(), domain: "example.com".into(),
            site_name: String::new(), thumb_webp_b64: None, thumb_w: None, thumb_h: None, rich: None,
        }
    }

    /// The author re-signs its v4 post for a card (`sign_attached_preview`, over the
    /// row's pin and map) and a member holding the post takes it live: the card lands
    /// and the row verifies with it. A card signed over the row with its pin left out
    /// is refused.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w1_a_live_card_on_a_v4_channel_post_lands_and_verifies() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (author_path, member_path) = (tmp.path().join("a.db").to_string_lossy().into_owned(), tmp.path().join("m.db").to_string_lossy().into_owned());
        let pass = "ab".repeat(32);
        let author = NativeKeypair::from_secret_bytes(&[231; 32]);
        let a = author.peer_id();
        let (pin, fid, map) = ("ab".repeat(32), "f1".repeat(32), SignedExt::from_pairs([("k", "v")]));
        let text = format!("[file:{fid}]");
        let x = SignedExtras { mid: Some("w1-card"), file_id: Some(&fid), order_us: Some(1_000_000), blob_pin: Some(&pin), ext: Some(&map), ..Default::default() };
        let (sig, spk) = sign_message_versioned(&author, &pk_b64(&author), "ch", "srv:ch", &a, 1_000, &x, &text);
        for path in [&author_path, &member_path] {
            crate::storage::MessageStore::open(path, &pass).unwrap()
                .insert_channel_message("srv", "ch", &a, &text, false, 1_000, sig.as_deref(), spk.as_deref(), Some("w1-card"), None, Some(&fid), Some(1_000_000), None, RowV4::of(&x))
                .unwrap();
        }
        let held = crate::storage::MessageStore::open(&author_path, &pass).unwrap().get_channel_message_sig_row("w1-card").unwrap();
        let lp = card();
        let state = test_member_state("srv", "ch", &a);
        let st = &state;
        let deliver = |att: AttachSig| {
            let (tx, _rx) = tokio::sync::mpsc::channel(8);
            let (member_path, pass, a, lp) = (member_path.clone(), pass.clone(), a.clone(), lp.clone());
            async move {
                handle_envelope_link_preview_set(
                    &tx, Some(st), &a, "local-member", "w1-card".into(), Some(Box::new(lp)), att.ts, att.sig, att.pk,
                    Some("srv".into()), Some("ch".into()), None, super::super::frame_auth::now_ms(), &member_path, &pass,
                )
                .await;
            }
        };

        let unpinned = crate::storage::messages::MessageSigRow { blob_pin: None, ..crate::storage::MessageStore::open(&author_path, &pass).unwrap().get_channel_message_sig_row("w1-card").unwrap() };
        deliver(sign_attached_preview(&unpinned, Some(&lp), &author, &pk_b64(&author), "ch", "srv:ch", &a, "w1-card")).await;
        let member = crate::storage::MessageStore::open(&member_path, &pass).unwrap();
        assert_eq!(member.get_channel_message_sig_row("w1-card").unwrap().link_preview, None, "a card signed without the row's pin");

        deliver(sign_attached_preview(&held, Some(&lp), &author, &pk_b64(&author), "ch", "srv:ch", &a, "w1-card")).await;
        let row = member.get_channel_message_sig_row("w1-card").unwrap();
        assert_eq!(row.link_preview.as_ref(), Some(&lp), "the author's card on its v4 post lands live");
        let digest = link_preview_digest(&lp);
        let rx = SignedExtras { lp_digest: Some(&digest), ..x };
        assert!(
            verify_message_signature_v2(&a, row.signature.as_deref(), row.public_key.as_deref(), "ch", "srv:ch", row.edited_at.unwrap_or(row.timestamp), &rx, &row.text, &mut PkCache::new()),
            "the carded v4 row verifies"
        );
        assert_eq!((row.blob_pin.as_deref(), row.ext.as_ref()), (Some(pin.as_str()), Some(&map)));
        super::super::resolver::clear_all();
    }

}

// e15-sec242: a copy of a held DM names every field the row holds, or nothing of it lands.
#[cfg(test)]
mod sec242_tests {
    use super::*;
    use crate::node::signed_ext::SignedExt;
    use crate::storage::messages::RowV4;
    use crate::storage::MessageStore;

    const TS: i64 = 1_700_000_000_000;
    const ALBUM: &str = "1e4f0c2a-0000-4000-8000-00000000a242";

    fn open() -> MessageStore {
        MessageStore::open(":memory:", &"ab".repeat(32)).unwrap()
    }

    fn fid() -> String {
        "f1".repeat(32)
    }

    /// Every slot a held DM row holds, one at a time: a copy naming another value, or
    /// none, or naming one the row does not hold, does not speak for the row. (The date
    /// is judged by each write that keeps the words: `sec242_a_signature_lands_only_over_the_rows_date`.)
    #[test]
    fn a_dm_copy_names_the_held_row_only_with_every_signed_field() {
        let s = open();
        let (f, other_f) = (fid(), "f2".repeat(32));
        s.insert("al", "words", false, TS, Some("sig"), Some("pk"), Some("m1"), Some("parent"), Some(&f), Some(TS * 1000), Some(ALBUM), RowV4::NONE).unwrap();
        let held = SignedExtras { mid: Some("m1"), reply_to: Some("parent"), file_id: Some(&f), order_us: Some(TS * 1000), album: Some(ALBUM), ..Default::default() };
        assert!(copy_names_held_dm_row(&s, &held), "the honest copy");
        assert!(copy_names_held_dm_row(&s, &SignedExtras { lp_digest: Some(&"ab".repeat(32)), ..held }), "a card is a change, never a slot");
        let other_album = "1e4f0c2a-0000-4000-8000-00000000b242";
        let pin = "cd".repeat(32);
        let map = SignedExt::from_pairs([("k", "v")]);
        for (what, x) in [
            ("reply", SignedExtras { reply_to: Some("other"), ..held }),
            ("reply dropped", SignedExtras { reply_to: None, ..held }),
            ("file", SignedExtras { file_id: Some(&other_f), ..held }),
            ("file dropped", SignedExtras { file_id: Some(""), ..held }),
            ("stamp", SignedExtras { order_us: Some(TS * 1000 + 1), ..held }),
            ("stamp dropped", SignedExtras { order_us: None, ..held }),
            ("album", SignedExtras { album: Some(other_album), ..held }),
            ("album dropped", SignedExtras { album: None, ..held }),
            ("pin added", SignedExtras { blob_pin: Some(&pin), ..held }),
            ("map added", SignedExtras { ext: Some(&map), ..held }),
        ] {
            assert!(!copy_names_held_dm_row(&s, &x), "{what}: a copy naming another field spoke for the held row");
        }
        assert!(copy_names_held_dm_row(&s, &SignedExtras { mid: Some("m2"), ..held }), "a message we do not hold is no held row's copy");
        assert!(copy_names_held_dm_row(&s, &SignedExtras { mid: None, ..held }), "nor is a copy without a mid");
    }

    /// The row shapes older builds and other paths stored meet their honest re-served
    /// copies: v2 and v3 rows, a row stored before `order_us` existed, slots stored as ""
    /// (read as none, as the signature reads them), an image's sentinel row and its
    /// caption, and a v4 row. Each copy is the item a responder holding the row serves
    /// (`dm_sync_items`), read back as the sync arms read it.
    #[test]
    fn legacy_dm_rows_meet_their_honest_copies() {
        let s = open();
        let f = fid();
        let pin = "ab".repeat(32);
        let map = SignedExt::from_pairs([("k", "v")]);
        s.insert("al", "v2", true, TS, None, None, Some("v2"), Some("parent"), None, Some(TS * 1000), None, RowV4::NONE).unwrap();
        s.insert("al", "v3", true, TS + 1, None, None, Some("v3"), None, Some(&f), Some((TS + 1) * 1000), Some(ALBUM), RowV4::NONE).unwrap();
        s.insert("al", "old", true, TS + 2, None, None, Some("pre-order"), None, None, None, None, RowV4::NONE).unwrap();
        s.insert("al", "empty", true, TS + 3, None, None, Some("empty-slots"), None, None, Some((TS + 3) * 1000), None, RowV4::NONE).unwrap();
        let sentinel = format!("[file:{f}]");
        s.insert("al", &sentinel, true, TS + 4, None, None, Some("sentinel"), None, Some(&f), Some((TS + 4) * 1000), Some(ALBUM), RowV4::NONE).unwrap();
        s.insert("al", "v4", true, TS + 5, None, None, Some("v4"), None, Some(&f), Some((TS + 5) * 1000), None, RowV4::new(Some(&pin), Some(&map))).unwrap();
        // What a build before the column, or a path writing "" slots, left on disk.
        s.conn_for_test().execute("UPDATE messages SET order_us = NULL WHERE message_id = 'pre-order'", []).unwrap();
        s.conn_for_test().execute("UPDATE messages SET reply_to_mid = '', file_id = '', album_id = '' WHERE message_id = 'empty-slots'", []).unwrap();
        assert_eq!(s.get_dm_message_sig_row("pre-order").unwrap().order_us, None);
        assert_eq!(s.get_dm_message_sig_row("empty-slots").unwrap().reply_to_mid.as_deref(), Some(""));

        let rows = s.get_dm_messages_since("al", 0, 50).unwrap();
        let page = crate::node::sync_handler::dm_sync_items(&s, &rows, "");
        assert_eq!(page.items.len(), 6);
        for item in &page.items {
            let x = SignedExtras {
                mid: item.mid.as_deref(), reply_to: item.reply_to.as_deref(), file_id: item.file_id.as_deref(), order_us: item.order_us,
                lp_digest: None, album: item.album.as_deref(), blob_pin: item.blob_pin.as_deref().map(String::as_str), ext: item.msg_ext.as_deref(),
            };
            assert!(copy_names_held_dm_row(&s, &x), "{:?}: the honest re-served copy no longer names its row", item.mid);
        }
        // The same copies as a peer holding them as none (or "") serves them.
        let none = SignedExtras { mid: Some("empty-slots"), order_us: Some((TS + 3) * 1000), ..Default::default() };
        assert!(copy_names_held_dm_row(&s, &none), "a row's \"\" slots meet a copy's none");
        let blank = SignedExtras { mid: Some("v2"), reply_to: Some("parent"), file_id: Some(""), order_us: Some(TS * 1000), album: Some(""), ..Default::default() };
        assert!(copy_names_held_dm_row(&s, &blank), "a row's none meets a copy's \"\"");
        // The caption of the sentinel's image binds the same date, file, stamp and album.
        let caption = SignedExtras { mid: Some("sentinel"), file_id: Some(&f), order_us: Some((TS + 4) * 1000), album: Some(ALBUM), ..Default::default() };
        assert!(copy_names_held_dm_row(&s, &caption), "the caption names the sentinel row");
        // A row stored before `order_us` takes only a copy binding none: a stamp it never
        // held would leave it verifying under neither.
        let stamped = SignedExtras { mid: Some("pre-order"), order_us: Some((TS + 2) * 1000), ..Default::default() };
        assert!(!copy_names_held_dm_row(&s, &stamped));
    }

    /// A synced card lands only when the date its copy's signature covers is the date
    /// the held row verifies under, checked after any edit applied; an edit mark with
    /// no new words lands only on a row already holding that edit's signature.
    #[test]
    fn sec242_a_signature_lands_only_over_the_rows_date() {
        let s = open();
        let (k, pk) = author(80);
        let a = k.peer_id();
        let x = SignedExtras { mid: Some("dt"), order_us: Some(TS * 1000), ..Default::default() };
        let (sig, spk) = sign_message_versioned(&k, &pk, "dm", "us", &a, TS, &x, "words");
        s.insert("al", "words", false, TS, sig.as_deref(), spk.as_deref(), Some("dt"), None, None, Some(TS * 1000), None, RowV4::NONE).unwrap();
        let lp: LinkPreviewRef = serde_json::from_value(serde_json::json!({ "url": "https://example.com/dt", "title": "dt", "domain": "example.com" })).unwrap();
        let d = link_preview_digest(&lp);
        let carded = SignedExtras { lp_digest: Some(&d), ..x };
        let card_at = |at: i64| sign_message_versioned(&k, &pk, "dm", "us", &a, at, &carded, "words");

        let (csig, cpk) = card_at(TS + 1);
        assert!(!apply_synced_link_preview(&s, false, "dt", "words", TS + 1, &lp, csig.as_deref(), cpk.as_deref()), "a card signed over another date");
        let (sig2, _) = sign_message_versioned(&k, &pk, "dm", "us", &a, TS + 5, &x, "words");
        stamp_same_words_dm_edit(&s, "dt", TS + 5, sig2.as_deref(), StampLimit::stored_now());
        let row = s.get_dm_message_sig_row("dt").unwrap();
        assert_eq!((row.edited_at, row.link_preview.as_ref()), (None, None), "neither a card nor an edit mark over another date lands");
        assert!(verifies(&row, "dt", "dm", "us", &a));

        let (csig, cpk) = card_at(TS);
        assert!(apply_synced_link_preview(&s, false, "dt", "words", TS, &lp, csig.as_deref(), cpk.as_deref()), "the card over the row's date lands");
        assert!(verifies(&s.get_dm_message_sig_row("dt").unwrap(), "dt", "dm", "us", &a));
        // A drained edit: the row came as the edit itself, so its own signature marks it.
        let row = s.get_dm_message_sig_row("dt").unwrap();
        stamp_same_words_dm_edit(&s, "dt", TS, row.signature.as_deref(), StampLimit::stored_now());
        let row = s.get_dm_message_sig_row("dt").unwrap();
        assert_eq!(row.edited_at, Some(TS), "the row's own signature marks it edited");
        assert!(verifies(&row, "dt", "dm", "us", &a));
    }

    fn author(seed: u8) -> (crate::identity::native_identity::NativeKeypair, String) {
        use base64::Engine as _;
        let k = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[seed; 32]);
        let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
        (k, pk)
    }

    /// Whether `row` verifies under its own fields as `signer`'s `ty` message in `ctx`.
    fn verifies(row: &crate::storage::messages::MessageSigRow, mid: &str, ty: &str, ctx: &str, signer: &str) -> bool {
        let lp = row.link_preview.as_ref().map(link_preview_digest);
        let x = SignedExtras {
            mid: Some(mid), reply_to: row.reply_to_mid.as_deref(), file_id: row.file_id.as_deref(), order_us: row.order_us,
            lp_digest: lp.as_deref(), album: row.album_id.as_deref(), blob_pin: row.blob_pin.as_deref(), ext: row.ext.as_ref(),
        };
        verify_message_signature_v2(signer, row.signature.as_deref(), row.public_key.as_deref(), ty, ctx,
            row.edited_at.unwrap_or(row.timestamp), &x, &row.text, &mut PkCache::new())
    }

    /// An edit made while the DM still sat in a pending queue rewrites the queued copy
    /// (`rewrite_pending_entry_if_edited`): it leaves with ts = the edit's date and the
    /// edit's signature, and the receiver stores that. The author's own row keeps the
    /// post date with the edit's as `edited_at`, which is what `dm_sync_items` serves.
    /// Both hold the same signature over the same words and slots.
    #[test]
    fn sec242_a_drained_edit_meets_the_authors_copy() {
        let s = open();
        let (author, pk) = author(77);
        let edit_at = TS + 5_000;
        let x = SignedExtras { mid: Some("rv-drain"), order_us: Some(TS * 1000), ..Default::default() };
        let (sig, pk) = sign_message_versioned(&author, &pk, "dm", "us", &author.peer_id(), edit_at, &x, "fixed words");
        s.insert("al", "fixed words", false, edit_at, sig.as_deref(), pk.as_deref(), Some("rv-drain"), None, None, Some(TS * 1000), None, RowV4::NONE).unwrap();
        assert!(copy_names_held_dm_row(&s, &x), "the author's own copy of a drained edit no longer names the row it is");
    }

    /// A mid-less row that takes a verified copy with other words keeps the words it
    /// held as an edit and shows as edited; its verify date stays the date the copy's
    /// signature covers, so it still verifies. The same words are no edit.
    #[test]
    fn reconcile_keeps_replaced_words_as_an_edit() {
        let s = open();
        let (author, pk) = author(78);
        let a = author.peer_id();
        s.insert("al", "old words", false, TS, None, None, None, None, None, None, None, RowV4::NONE).unwrap();
        s.insert("al", "same words", false, TS + 1, None, None, None, None, None, None, None, RowV4::NONE).unwrap();
        let x = SignedExtras { mid: Some("rc-new"), order_us: Some(TS * 1000), ..Default::default() };
        let (sig, spk) = sign_message_versioned(&author, &pk, "dm", "us", &a, TS, &x, "new words");
        assert_eq!(s.reconcile_dm_by_timestamp("", "al", false, "new words", TS, None, sig.as_deref(), spk.as_deref(), &x), Ok(true));
        let row = s.get_dm_message_sig_row("rc-new").unwrap();
        assert_eq!((row.text.as_str(), row.edited_at), ("new words", Some(TS)), "the replaced words show as an edit");
        assert!(verifies(&row, "rc-new", "dm", "us", &a), "the reconciled row verifies");
        let kept: (String, String) = s.conn_for_test()
            .query_row("SELECT old_text, new_text FROM message_edits WHERE message_id = 'rc-new'", [], |r| Ok((r.get(0)?, r.get(1)?)))
            .expect("the replaced words are kept");
        assert_eq!(kept, ("old words".to_string(), "new words".to_string()));

        let y = SignedExtras { mid: Some("rc-same"), order_us: Some((TS + 1) * 1000), ..Default::default() };
        let (sig, spk) = sign_message_versioned(&author, &pk, "dm", "us", &a, TS + 1, &y, "same words");
        assert_eq!(s.reconcile_dm_by_timestamp("", "al", false, "same words", TS + 1, None, sig.as_deref(), spk.as_deref(), &y), Ok(true));
        let row = s.get_dm_message_sig_row("rc-same").unwrap();
        assert_eq!(row.edited_at, None, "the same words are no edit");
        assert!(verifies(&row, "rc-same", "dm", "us", &a));
    }

    /// A signed row keeps exactly the ordering stamp its signature binds: a copy
    /// signed without one is stored without one, by insert and by reconcile alike, so
    /// it verifies and re-serves as signed. An unsigned row still takes the default.
    #[test]
    fn reconcile_keeps_a_stampless_items_stamp_absent() {
        let s = open();
        let (author, pk) = author(79);
        let a = author.peer_id();
        let bare = |mid: &'static str| SignedExtras { mid: Some(mid), ..Default::default() };
        let (sig, spk) = sign_message_versioned(&author, &pk, "dm", "us", &a, TS, &bare("ns-ins"), "words");
        s.insert("al", "words", false, TS, sig.as_deref(), spk.as_deref(), Some("ns-ins"), None, None, None, None, RowV4::NONE).unwrap();
        let row = s.get_dm_message_sig_row("ns-ins").unwrap();
        assert_eq!(row.order_us, None, "insert kept a stamp-less signed copy's stamp absent");
        assert!(verifies(&row, "ns-ins", "dm", "us", &a));

        s.insert("al", "legacy", false, TS + 1, None, None, None, None, None, None, None, RowV4::NONE).unwrap();
        let (sig, spk) = sign_message_versioned(&author, &pk, "dm", "us", &a, TS + 1, &bare("ns-rec"), "legacy");
        assert_eq!(s.reconcile_dm_by_timestamp("", "al", false, "legacy", TS + 1, None, sig.as_deref(), spk.as_deref(), &bare("ns-rec")), Ok(true));
        let row = s.get_dm_message_sig_row("ns-rec").unwrap();
        assert_eq!(row.order_us, None, "reconcile kept a stamp-less signed copy's stamp absent");
        assert!(verifies(&row, "ns-rec", "dm", "us", &a));

        s.insert("al", "unsigned", false, TS + 2, None, None, Some("ns-unsigned"), None, None, None, None, RowV4::NONE).unwrap();
        assert_eq!(s.get_dm_message_sig_row("ns-unsigned").unwrap().order_us, Some((TS + 2) * 1000), "an unsigned row keeps the ordering default");
    }

    /// A live card verifies over the date the row holds, never the frame's: the
    /// author's card on an edited row lands whatever date its frame names, and a card
    /// signed over the post's date from before the edit never lands (DM and channel).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn sec242_a_live_card_verifies_over_the_rows_date() {
        let _g = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::blocklist::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("m.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (author, pk) = author(233);
        let a = author.peer_id();
        let us = author_peer(234);
        let s = MessageStore::open(&path, &pass).unwrap();
        let lp: LinkPreviewRef = serde_json::from_value(serde_json::json!({ "url": "https://example.com/lc", "title": "lc", "domain": "example.com" })).unwrap();
        for (channel, mid) in [(false, "lc-dm"), (true, "lc-ch")] {
            let (ty, ctx) = if channel { ("ch", "srv:ch") } else { ("dm", us.as_str()) };
            let x = SignedExtras { mid: Some(mid), order_us: Some(TS * 1000), ..Default::default() };
            let (sig, spk) = sign_message_versioned(&author, &pk, ty, ctx, &a, TS, &x, "words");
            let (esig, epk) = sign_message_versioned(&author, &pk, ty, ctx, &a, TS + 10, &x, "edited");
            if channel {
                s.insert_channel_message("srv", "ch", &a, "words", false, TS, sig.as_deref(), spk.as_deref(), Some(mid), None, None, Some(TS * 1000), None, RowV4::NONE).unwrap();
                assert_eq!(s.edit_channel_message(mid, "edited", TS + 10, esig.as_deref(), epk.as_deref(), None, crate::storage::messages::StampLimit::stored_now()), Ok(true));
            } else {
                s.insert(&a, "words", false, TS, sig.as_deref(), spk.as_deref(), Some(mid), None, None, Some(TS * 1000), None, RowV4::NONE).unwrap();
                assert_eq!(s.edit_dm_message(mid, "edited", TS + 10, esig.as_deref(), epk.as_deref(), crate::storage::messages::StampLimit::stored_now()), Ok(true));
            }
            let row = || if channel { s.get_channel_message_sig_row(mid).unwrap() } else { s.get_dm_message_sig_row(mid).unwrap() };
            let deliver = |wire_ts: i64, att: (Option<String>, Option<String>)| {
                let (tx, _rx) = tokio::sync::mpsc::channel(8);
                let (path, pass, a, us, lp) = (path.clone(), pass.clone(), a.clone(), us.clone(), lp.clone());
                let (sid, cid) = if channel { (Some("srv".to_string()), Some("ch".to_string())) } else { (None, None) };
                async move {
                    let state = test_member_state("srv", "ch", &a);
                    handle_envelope_link_preview_set(&tx, Some(&state), &a, &us, mid.into(), Some(Box::new(lp)), wire_ts, att.0, att.1,
                        sid, cid, None, super::super::frame_auth::now_ms(), &path, &pass).await;
                }
            };
            let digest = link_preview_digest(&lp);
            let carded = SignedExtras { lp_digest: Some(&digest), ..x };
            // Signed over the post's date, as a copy of the unedited post would be.
            deliver(TS, sign_message_versioned(&author, &pk, ty, ctx, &a, TS, &carded, "edited")).await;
            let held = row();
            assert_eq!(held.link_preview, None, "{ty}: a card signed over another date than the row's landed");
            assert!(verifies(&held, mid, ty, ctx, &a), "{ty}: the row still verifies");
            // The author's card, over the row's date, under a frame naming the post date.
            let att = sign_attached_preview(&held, Some(&lp), &author, &pk, ty, ctx, &a, mid);
            assert_eq!(att.ts, TS + 10);
            deliver(TS, (att.sig, att.pk)).await;
            let carded = row();
            assert_eq!(carded.link_preview.as_ref(), Some(&lp), "{ty}: the author's card over the row's date lands");
            assert!(verifies(&carded, mid, ty, ctx, &a), "{ty}: the carded row verifies");
        }
        super::super::resolver::clear_all();
    }

    fn author_peer(seed: u8) -> String {
        author(seed).0.peer_id()
    }
}

// e15-t5b
#[cfg(test)]
mod t5b_live_changes {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;

    fn kp(seed: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &NativeKeypair) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    const SID: &str = "srv-t5b";
    const CID: &str = "chan-t5b";

    fn extras(mid: &str) -> SignedExtras<'_> {
        SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(1_000_000), lp_digest: None, album: None, blob_pin: None, ext: None }
    }

    fn sig(k: &NativeKeypair, kind: &str, mid: &str, at: i64, text: &str) -> (Option<String>, Option<String>) {
        sign_message_versioned(k, &pk_b64(k), kind, &format!("{SID}:{CID}"), &k.peer_id(), at, &extras(mid), text)
    }

    /// A store holding `mid` by `k`, as the one insert keeps it.
    fn with_row(k: &NativeKeypair, mid: &str) -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("t5b.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (s, p) = sig(k, "ch", mid, 1_000, "hello");
        crate::storage::MessageStore::open(&path, &pass)
            .unwrap()
            .insert_channel_message(SID, CID, &k.peer_id(), "hello", false, 1_000, s.as_deref(), p.as_deref(), Some(mid), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
        (tmp, path, pass)
    }

    fn empty_db() -> (crate::test_tmp::TestDir, String, String) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("t5b-empty.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        (tmp, path, pass)
    }

    /// A peeked copy of `mid` by `k` (what `land` keeps).
    fn shown(k: &NativeKeypair, mid: &str, text: &str) -> crate::node::history_peek::ShownCache {
        let item: SyncMessageItem = serde_json::from_value(serde_json::json!({
            "s": k.peer_id(), "t": text, "ts": 1_000, "mid": mid, "order_us": 1_000_000, "pk": pk_b64(k),
        }))
        .unwrap();
        let mut cache = crate::node::history_peek::ShownCache::default();
        cache.land(mid, crate::node::history_peek::Shown::of_item(SID, CID, &item));
        cache
    }

    /// A server we own, holding the channel, with `member` in it.
    fn state(us: u8, member: &NativeKeypair) -> (ServerState, String) {
        let (mut state, owner) = crate::crdt::testkeys::owned_state(SID, "T", us);
        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
            peer_id: member.peer_id(), display_name: "m".into(), follow: None, ask: None,
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(crate::crdt::operations::CrdtPayload::ChannelAdded {
            channel_id: CID.into(), name: "t".into(), category: None, channel_type: "text".into(),
        });
        state.apply_op(&op).unwrap();
        (state, owner)
    }

    fn place() -> (Option<String>, Option<String>) {
        (Some(SID.to_string()), Some(CID.to_string()))
    }

    fn hidden(path: &str, pass: &str, mid: &str) -> bool {
        crate::storage::MessageStore::open(path, pass).unwrap().get_channel_message_hidden_at(mid).is_some()
    }

    /// A kept row's live delete runs `judge_live_delete`: another author, a signature over
    /// other text and a date past the frame's limit are refused; the author's lands.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn t5b_a_kept_rows_live_delete_runs_the_shared_judge() {
        let _g = crate::node::resolver::test_lock();
        let (bob, mallory) = (kp(171), kp(172));
        let (_tmp, path, pass) = with_row(&bob, "k1");
        // HOL-SEC-272: a live change is judged by the server's state, both authors members.
        let st = test_members_state(SID, &[CID], &[&bob.peer_id(), &mallory.peer_id()]);
        let (tx, mut rx) = mpsc::channel(16);
        let at = crate::node::types::now_ms();
        let live = StampLimit::live(at);
        let (s, p) = sig(&mallory, "ch-delete", "k1", at, "hello");
        let (sid, cid) = place();
        handle_envelope_delete_message(&tx, &mallory, Some(&st), &mallory.peer_id(), "k1".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        let (s, p) = sig(&bob, "ch-delete", "k1", at, "other words");
        let (sid, cid) = place();
        handle_envelope_delete_message(&tx, &bob, Some(&st), &bob.peer_id(), "k1".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        let (s, p) = sig(&bob, "ch-delete", "k1", at, "hello");
        let (sid, cid) = place();
        handle_envelope_delete_message(&tx, &bob, Some(&st), &bob.peer_id(), "k1".into(), at, s, p, sid, cid, None, StampLimit::live(at - 3_600_000), None, &path, &pass).await;
        assert!(!hidden(&path, &pass, "k1") && rx.try_recv().is_err(), "a refused delete hid a kept row");
        let (s, p) = sig(&bob, "ch-delete", "k1", at, "hello");
        let (sid, cid) = place();
        handle_envelope_delete_message(&tx, &bob, Some(&st), &bob.peer_id(), "k1".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        assert!(hidden(&path, &pass, "k1"), "the author's delete of a kept row was refused");
        assert!(matches!(rx.try_recv(), Ok(NetworkEvent::ChannelMessageDeleted { .. })));
    }

    /// A kept row's live edit runs `judge_live_edit`: another author and a signature over
    /// other text are refused, the author's lands, an older one after it does not.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn t5b_a_kept_rows_live_edit_runs_the_shared_judge() {
        let _g = crate::node::resolver::test_lock();
        let (bob, mallory) = (kp(173), kp(174));
        let (_tmp, path, pass) = with_row(&bob, "k2");
        // HOL-SEC-272: a live change is judged by the server's state, both authors members.
        let st = test_members_state(SID, &[CID], &[&bob.peer_id(), &mallory.peer_id()]);
        let (tx, _rx) = mpsc::channel(16);
        let text = || crate::storage::MessageStore::open(&path, &pass).unwrap().get_channel_message_sig_row("k2").unwrap().text;
        let at = crate::node::types::now_ms();
        let live = StampLimit::live(at);
        let (s, p) = sig(&mallory, "ch", "k2", at, "mine now");
        let (sid, cid) = place();
        handle_envelope_edit_message(&tx, &mallory, Some(&st), &mallory.peer_id(), "k2".into(), "mine now".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        let (s, p) = sig(&bob, "ch", "k2", at, "signed words");
        let (sid, cid) = place();
        handle_envelope_edit_message(&tx, &bob, Some(&st), &bob.peer_id(), "k2".into(), "shown words".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        assert_eq!(text(), "hello", "a refused edit changed a kept row");
        let (s, p) = sig(&bob, "ch", "k2", at, "fixed");
        let (sid, cid) = place();
        handle_envelope_edit_message(&tx, &bob, Some(&st), &bob.peer_id(), "k2".into(), "fixed".into(), at, s, p, sid, cid, None, live, None, &path, &pass).await;
        assert_eq!(text(), "fixed");
        let (s, p) = sig(&bob, "ch", "k2", at - 10, "older");
        let (sid, cid) = place();
        handle_envelope_edit_message(&tx, &bob, Some(&st), &bob.peer_id(), "k2".into(), "older".into(), at - 10, s, p, sid, cid, None, live, None, &path, &pass).await;
        assert_eq!(text(), "fixed", "an older edit replaced a newer one");
    }

    /// A row the store holds always takes the store path: a change refused there never
    /// falls through to a peeked copy sharing its id (one another member squats).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn t5b_a_row_in_the_store_never_takes_the_peek_path() {
        let _g = crate::node::resolver::test_lock();
        let (bob, mallory) = (kp(175), kp(176));
        let (_tmp, path, pass) = with_row(&bob, "k3");
        let (state, owner) = state(177, &mallory);
        let mut cache = shown(&mallory, "k3", "squatted");
        let (tx, mut rx) = mpsc::channel(16);
        let at = crate::node::types::now_ms();
        let (s, p) = sig(&mallory, "ch-delete", "k3", at, "squatted");
        let (sid, cid) = place();
        let peeked = Some(crate::node::history_peek::Peeked { shown: &mut cache, local_master: &owner });
        handle_envelope_delete_message(&tx, &mallory, Some(&state), &mallory.peer_id(), "k3".into(), at, s, p, sid, cid, None, StampLimit::live(at), peeked, &path, &pass).await;
        let (s, p) = sig(&mallory, "ch", "k3", at, "edited");
        let (sid, cid) = place();
        let peeked = Some(crate::node::history_peek::Peeked { shown: &mut cache, local_master: &owner });
        handle_envelope_edit_message(&tx, &mallory, Some(&state), &mallory.peer_id(), "k3".into(), "edited".into(), at, s, p, sid, cid, None, StampLimit::live(at), peeked, &path, &pass).await;
        assert!(rx.try_recv().is_err(), "a change refused on the kept row reached Dart through the peeked copy");
        assert!(cache.get(SID, CID, "k3").is_some_and(|r| r.extras.text.as_deref() == Some("squatted")));
        assert!(!hidden(&path, &pass, "k3"));
    }

    /// With no row in the store, the handlers judge a peeked copy and tell Dart through
    /// the peek event only, writing nothing.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn t5b_handlers_judge_a_peeked_copy_when_the_store_has_no_row() {
        let _g = crate::node::resolver::test_lock();
        let bob = kp(178);
        let (_tmp, path, pass) = empty_db();
        let (state, owner) = state(179, &bob);
        let mut cache = shown(&bob, "k4", "hello");
        let (tx, mut rx) = mpsc::channel(16);
        let at = crate::node::types::now_ms();
        let (s, p) = sig(&bob, "ch", "k4", at, "edited");
        let (sid, cid) = place();
        let peeked = Some(crate::node::history_peek::Peeked { shown: &mut cache, local_master: &owner });
        handle_envelope_edit_message(&tx, &bob, Some(&state), &bob.peer_id(), "k4".into(), "edited".into(), at, s, p, sid, cid, None, StampLimit::live(at), peeked, &path, &pass).await;
        assert!(matches!(rx.try_recv(), Ok(NetworkEvent::ChannelPeekedChanged(_))), "a verified edit of a peeked row was not told");
        let (s, p) = sig(&bob, "ch-delete", "k4", at + 1, "edited");
        let (sid, cid) = place();
        let peeked = Some(crate::node::history_peek::Peeked { shown: &mut cache, local_master: &owner });
        handle_envelope_delete_message(&tx, &bob, Some(&state), &bob.peer_id(), "k4".into(), at + 1, s, p, sid, cid, None, StampLimit::live(at + 1), peeked, &path, &pass).await;
        assert!(matches!(rx.try_recv(), Ok(NetworkEvent::ChannelPeekedChanged(_))), "a verified delete of a peeked row was not told");
        assert!(cache.get(SID, CID, "k4").is_none());
        let s = crate::storage::MessageStore::open(&path, &pass).unwrap();
        assert!(!s.channel_message_exists("k4"), "a peeked row reached the store");
    }
}

#[cfg(test)]
mod hs286_tests {
    use super::*;

    /// HOL-SEC-286: a server whose leave waits on its restore stores no live post, though
    /// the sender may post there.
    #[tokio::test]
    async fn a_kept_leave_server_takes_no_live_post() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("live.db").to_string_lossy().into_owned();
        let pass = "ac".repeat(32);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        let owner = "12D3KooWOwnerOwnerOwnerOwnerOwnerOwnerOwnerOwnerOwn".to_string();
        let sid = "a1b2c3d4e5f6a7b8c9d0a1b2c3d4e5f6a7b8c9d0";
        let state = ServerState::new(sid.into(), "s".into(), owner.clone());
        let cid = state.channels.keys().next().cloned().expect("the founder's channel");
        let ts = crate::crdt::hlc::wall_clock_ms() as i64;
        super::super::settled_out::with_kept_leaves(async {
            let mut clock = SlowModeClock::default();
            assert!(
                !live_channel_moderation_drop(&state, &mut clock, &owner, sid, &cid, Some("m1"), false, ts, &path, &pass).await,
                "precondition: the owner may post",
            );
            assert!(super::super::settled_out::Desk::default().keep_leave(&store, sid));
            assert!(
                live_channel_moderation_drop(&state, &mut clock, &owner, sid, &cid, Some("m2"), false, ts, &path, &pass).await,
                "a kept leave's server took a live post",
            );
        })
        .await;
    }

    /// x2-hs286: a device's resend queue stays bounded whichever path fills it.
    #[test]
    fn queued_envelopes_are_capped_per_device() {
        let mut pending = HashMap::new();
        for i in 0..super::super::olm_lane::QUEUE_CAP + 5 {
            queue_pending_envelope(&mut pending, "d", &format!("e{i}"));
        }
        assert_eq!(pending["d"].len(), super::super::olm_lane::QUEUE_CAP);
        assert_eq!(pending["d"][0], "e5", "the oldest went first");
    }
}
