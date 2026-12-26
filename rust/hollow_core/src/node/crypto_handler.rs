use std::collections::HashMap;
use std::sync::{OnceLock, Mutex};
use std::time::Instant;

use base64::Engine;
use tokio::sync::mpsc;

use crate::crypto::{CryptoStore, MlsManager, OlmManager};
use super::types::*;

/// Per-sibling cooldown for multi-device DM backfill requests (Step 5.1).
/// Sibling detection fires from TWO independent paths and re-fires on reconnect,
/// so one appearance would otherwise cost the responder several full sweeps.
static SIBLING_BACKFILL_LAST: OnceLock<Mutex<HashMap<String, Instant>>> = OnceLock::new();
const SIBLING_BACKFILL_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(15);

#[cfg(test)]
pub(crate) fn reset_sibling_backfill_cooldown() {
    if let Some(map) = SIBLING_BACKFILL_LAST.get() {
        map.lock().unwrap_or_else(|p| p.into_inner()).clear();
    }
}

/// Send a `DmSiblingSyncRequest` to a sibling device, throttled per-sibling so the
/// two detection paths and reconnect re-fires collapse into one request.
pub(crate) fn request_sibling_dm_backfill(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    sibling_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    {
        let map = SIBLING_BACKFILL_LAST.get_or_init(|| Mutex::new(HashMap::new()));
        let mut guard = match map.lock() {
            Ok(g) => g,
            Err(p) => p.into_inner(), // poison-safe
        };
        if let Some(last) = guard.get(sibling_peer_id) {
            if last.elapsed() < SIBLING_BACKFILL_COOLDOWN {
                return; // within cooldown — the recent request still covers us
            }
        }
        guard.insert(sibling_peer_id.to_string(), Instant::now());
    }

    let (ws_cmd_tx, sibling, path, pass) = (ws_cmd_tx.clone(), sibling_peer_id.to_string(), db_path.to_string(), db_passphrase.to_string());
    let build = move || {
        let Ok(store) = crate::storage::MessageStore::lease(&path, &pass) else { return };
        let ask = super::dm_sync::dm_sibling_sync_request(&store, &mut super::dm_change_asks::BookAt(&path), &sibling, Instant::now());
        if let HavenMessage::DmSiblingSyncRequest { per_convo_since, gaps, changes, refs, .. } = &ask {
            hollow_log!(
                "[HOLLOW-SYNC] Requesting sibling DM backfill from {sibling} ({} known convo(s), {} gap digest(s), {} change digest(s), {} post(s) without their ref)",
                per_convo_since.len(), gaps.len(), changes.len(), refs.len()
            );
        }
        super::olm_lane::carry(&ws_cmd_tx, &sibling, None, &ask, super::olm_lane::NoSession::Queue);
    };
    // Up to 128 change digests are store scans: never on the event loop (review F2).
    match tokio::runtime::Handle::try_current() {
        Ok(rt) => drop(rt.spawn_blocking(build)),
        Err(_) => build(),
    }
}

/// Send a sibling every read pointer we hold (#80). Sibling detection has TWO
/// paths (the inbox join-proof and the device-list ingest), so this fires from
/// both, like the DM backfill request. One transient store open on a one-shot
/// handshake path. Returns the marker count.
pub(crate) fn send_read_markers_to_sibling(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    sibling_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> usize {
    let markers: Vec<ReadMarker> = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .map(|s| s.read_markers_snapshot())
        .unwrap_or_default()
        .into_iter()
        .map(|(key, message_id, ts)| ReadMarker { key, message_id, ts })
        .collect();
    if markers.is_empty() { return 0; }
    let n = markers.len();
    hollow_log!("[HOLLOW-UNREAD] Sending {n} read marker(s) to sibling {sibling_peer_id}");
    super::olm_lane::carry(
        ws_cmd_tx, sibling_peer_id, None,
        &HavenMessage::ReadMarkers { markers },
        super::olm_lane::NoSession::Queue,
    );
    n
}

/// Our accepted friends as the sibling lane carries them: each request's stamp and our
/// accept of it where that sorts later.
pub(crate) fn accepted_friend_entries(db_path: &str, db_passphrase: &str) -> Vec<FriendListEntry> {
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return Vec::new() };
    let accept_of = super::social::accepts_here(&store);
    store
        .load_friends(Some("accepted"))
        .unwrap_or_default()
        .into_iter()
        .map(|(peer_id, status, direction, requested_at, _updated)| FriendListEntry {
            accepted_at: accept_of(&peer_id, requested_at),
            peer_id, status, direction, requested_at, roster: None,
        })
        .collect()
}

/// Send a sibling our friend list: accepted friends and the friendships we ended.
/// Returns how many entries it held.
pub(crate) fn send_friend_list_to_sibling(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    sibling: &str,
    db_path: &str,
    db_passphrase: &str,
) -> usize {
    let mut friends = accepted_friend_entries(db_path, db_passphrase);
    let (removed, blocks) = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .map(|store| {
            for f in &mut friends {
                f.roster = super::roster_book::load(&store, &f.peer_id);
            }
            newest_rosters_first(&store, &mut friends);
            (super::social::friend_removals(&store), super::social::block_entries(&store))
        })
        .unwrap_or_default();
    let entries = friends.len() + removed.len() + blocks.len();
    if entries > 0 {
        hollow_log!(
            "[HOLLOW-MULTIDEV] Sharing {} friends, {} removals and {} blocks with sibling {sibling}",
            friends.len(),
            removed.len(),
            blocks.len()
        );
        for msg in friend_list_frames(friends, removed, blocks) {
            super::olm_lane::carry(ws_cmd_tx, sibling, None, &msg, super::olm_lane::NoSession::Queue);
        }
    }
    entries
}

/// Friends whose roster changed last first, so the rosters a sibling most likely lacks
/// ride the first frame.
pub(crate) fn newest_rosters_first(store: &crate::storage::MessageStore, friends: &mut [FriendListEntry]) {
    friends.sort_by_cached_key(|f| std::cmp::Reverse(store.roster_updated_at(&f.peer_id)));
}

/// Bytes of friend entries, rosters included, one friend list frame carries.
pub(crate) const FRIEND_LIST_FRAME_BUDGET: usize = 512 * 1024;

/// Our friend list as frames of at most [`FRIEND_LIST_FRAME_BUDGET`] each, in the order
/// `friends` come (newest-changed roster first). Removals and blocks ride the first
/// frame: they must land before any friendship a later frame would bring back.
pub(crate) fn friend_list_frames(
    friends: Vec<FriendListEntry>,
    removed: Vec<FriendRemoval>,
    blocks: Vec<BlockEntry>,
) -> Vec<HavenMessage> {
    let mut chunks: Vec<Vec<FriendListEntry>> = vec![Vec::new()];
    let mut bytes = 0;
    for friend in friends {
        let size = serde_json::to_vec(&friend).map_or(0, |b| b.len());
        if bytes + size > FRIEND_LIST_FRAME_BUDGET && chunks.last().is_some_and(|c| !c.is_empty()) {
            chunks.push(Vec::new());
            bytes = 0;
        }
        bytes += size;
        if let Some(chunk) = chunks.last_mut() {
            chunk.push(friend);
        }
    }
    let mut first = Some((removed, blocks));
    chunks
        .into_iter()
        .map(|friends| {
            let (removed, blocks) = first.take().unwrap_or_default();
            HavenMessage::FriendListSync { friends, removed, blocks }
        })
        .collect()
}

/// What a sibling that just proved itself gets, from either detection path (the
/// inbox proof and the device-list ingest): our friends, a pull of theirs, a DM
/// backfill request and our read markers. Every piece is idempotent on arrival.
pub(crate) fn share_state_with_sibling(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    sibling: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    use super::olm_lane::{carry, NoSession};
    send_friend_list_to_sibling(ws_cmd_tx, sibling, db_path, db_passphrase);
    carry(ws_cmd_tx, sibling, None, &HavenMessage::FriendListRequest, NoSession::Queue);
    request_sibling_dm_backfill(ws_cmd_tx, sibling, db_path, db_passphrase);
    send_read_markers_to_sibling(ws_cmd_tx, sibling, db_path, db_passphrase);
}

// -- Per-message Ed25519 signing helpers (v2 only since 0.8.5) --
//
// The retired v1 payload covered the TEXT only, so reply_to, file_id,
// link_preview, order_us and mid sat outside the signature and could be
// rewritten on an otherwise-valid message. v2 folds them in, and there is no
// v1 fallback: accepting a weaker payload lets the attacker pick the format.
// Edit and delete signatures bind the SAME extras, from the signer's own row.

/// The retired v1 payload builder, `#[cfg(test)]` so production code cannot
/// reach it: tests mint a v1 signature only to assert that it is REJECTED.
#[cfg(test)]
pub(crate) fn message_signing_payload(
    msg_type: &str,
    context: &str,
    sender: &str,
    ts: i64,
    text: &str,
) -> String {
    format!("hollow-msg:{msg_type}:{context}:{sender}:{ts}:{text}")
}

/// SHA-256 (hex) of the phishing-relevant link-preview fields, each
/// length-prefixed so no two distinct field sets can collide. Folded into the
/// v2 payload so a tamperer cannot rewrite a preview's title, description or
/// image on an otherwise-valid message. A sync item may carry the digest alone.
pub(crate) fn link_preview_digest(lp: &LinkPreviewRef) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    for field in [&lp.url, &lp.title, &lp.description, &lp.domain, &lp.site_name] {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    // The thumbnail IS the phishing surface — bind its bytes too (present flag
    // first so `None` can't be forged into an empty-string thumbnail).
    match &lp.thumb_webp_b64 {
        Some(t) => {
            h.update([1u8]);
            h.update((t.len() as u64).to_le_bytes());
            h.update(t.as_bytes());
        }
        None => h.update([0u8]),
    }

    // Rich-card fields (issue #45) are bound too; `video_w/h` and `thumb_w/h` stay
    // OUT because lying about a layout integer buys only a wrong aspect ratio.
    // Absent fields contribute no bytes and the presence mask is appended only when
    // at least one IS present, so rows on disk keep the digest they were signed with.
    let empty = crate::node::RichCard::default();
    let r = lp.rich.as_deref().unwrap_or(&empty);
    let rich = [&r.kind, &r.author, &r.video_url];
    let mask = rich
        .iter()
        .enumerate()
        .fold(0u8, |m, (i, f)| if f.is_some() { m | (1 << i) } else { m });
    if mask != 0 {
        for field in rich.into_iter().flatten() {
            h.update((field.len() as u64).to_le_bytes());
            h.update(field.as_bytes());
        }
        h.update([mask]);
    }

    hex::encode(h.finalize())
}

/// The link-preview digest a SYNC ITEM's signature must be checked against.
///
/// The full card wins over a bare `lp_digest`, and that ordering IS the security
/// property: recomputing from the bytes we are about to store means the
/// signature covers exactly those bytes, so a responder that swaps in a phishing
/// card produces a digest the author never signed. A digest-only item is
/// legitimate and stores card-less.
pub(crate) fn backfill_lp_digest(
    lp: Option<&LinkPreviewRef>,
    lp_digest: Option<&str>,
) -> Option<String> {
    match lp {
        Some(lp) => Some(link_preview_digest(lp)),
        None => lp_digest.map(str::to_owned),
    }
}

/// The structured fields a v2 signature binds, alongside type/context/sender/
/// ts/text. All `Option` because older wire payloads omit them; an absent field
/// and an empty-string field are payload-equivalent (both serialize as "").
/// `lp_digest` is the hex [`link_preview_digest`].
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct SignedExtras<'a> {
    pub mid: Option<&'a str>,
    pub reply_to: Option<&'a str>,
    pub file_id: Option<&'a str>,
    pub order_us: Option<i64>,
    pub lp_digest: Option<&'a str>,
    /// Album grouping id; `Some("")` is treated as absent.
    pub album: Option<&'a str>,
    /// The storage-node blob commitment ([`blob_pin`]); `Some("")` is treated as absent.
    pub blob_pin: Option<&'a str>,
    /// The signed extension map; an empty one is absent.
    pub ext: Option<&'a crate::node::signed_ext::SignedExt>,
}

impl SignedExtras<'_> {
    /// The album id that selects the v3 payload, with empty normalised to none.
    fn album(&self) -> Option<&str> {
        self.album.filter(|a| !a.is_empty())
    }

    fn blob_pin(&self) -> Option<&str> {
        self.blob_pin.filter(|p| !p.is_empty())
    }

    fn ext(&self) -> Option<&crate::node::signed_ext::SignedExt> {
        self.ext.filter(|e| !e.is_empty())
    }

    /// Whether every slot that sits before `text` in the payload has its shape. A
    /// colon in any of them would let a holder move text across a field boundary
    /// and keep the author's signature valid, so neither side signs or accepts one.
    pub(crate) fn well_formed(&self) -> bool {
        let id_ok = |v: Option<&str>| v.is_none_or(|s| s.is_empty() || is_signed_id_shape(s));
        id_ok(self.mid)
            && id_ok(self.reply_to)
            && id_ok(self.file_id)
            && self.lp_digest.is_none_or(|d| d.is_empty() || is_lp_digest_shape(d))
            && self.album().is_none_or(is_album_id_shape)
            && self.blob_pin().is_none_or(|p| {
                is_hex64(p)
                    && self.mid.is_some_and(|m| !m.is_empty())
                    && self.file_id.is_some_and(crate::node::file_commit::is_committed_id)
            })
            && self.ext().is_none_or(|e| e.canonical())
    }

    /// Bytes the v4 body rule counts besides the text.
    fn ext_bytes(&self) -> usize {
        self.ext().map_or(0, |e| e.byte_len())
    }
}

/// Which payload a message signs: 4 when it carries a blob pin or a non-empty
/// extension map, else 3 when it carries an album, else 2. The ONE selector, so
/// signer, verifier and the proof view can never disagree.
pub(crate) fn signature_version(extras: &SignedExtras) -> u8 {
    if extras.blob_pin().is_some() || extras.ext().is_some() {
        4
    } else if extras.album().is_some() {
        3
    } else {
        2
    }
}

/// The commitment a message signs for a storage-node blob: SHA-256 over
/// `"hollow-blob-pin1" || salt || u64_le(len id) || id || u64_le(8) || u64_le(size)`,
/// lowercase hex. The salt rides only in the key-carrying BlobRef, so someone who
/// learns a blob id elsewhere cannot test a post or an archive for it.
#[cfg_attr(not(test), allow(dead_code))] // phase 1 compares a BlobRef against it
pub(crate) fn blob_pin(salt: &[u8; 16], id: &str, size: u64) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"hollow-blob-pin1");
    h.update(salt);
    h.update((id.len() as u64).to_le_bytes());
    h.update(id.as_bytes());
    h.update(8u64.to_le_bytes());
    h.update(size.to_le_bytes());
    hex::encode(h.finalize())
}

/// The v4 extras digest: lowercase hex SHA-256 over every PRESENT field as
/// `u64_le(len name) || name || u64_le(len value) || value`, sorted by name bytes.
/// Typed names: `album, blob, file_id, lp, order_us, reply_to` (strings present iff
/// non-empty, integers in decimal, `lp` the [`link_preview_digest`], `blob` the
/// [`blob_pin`]), plus every extension entry under its own name. Callers check
/// [`SignedExtras::well_formed`] first, which keeps extension names off the typed
/// ones and the map canonical, so sorting here never reorders a map that verifies.
pub(crate) fn extras_digest(extras: &SignedExtras) -> String {
    digest_v4(extras, true)
}

/// [`extras_digest`] without `lp`: what a v4 device proof binds, since a link card
/// attached later changes `lp` and carries its own proof.
pub(crate) fn dev_extras_digest(extras: &SignedExtras) -> String {
    digest_v4(extras, false)
}

fn digest_v4(x: &SignedExtras, with_lp: bool) -> String {
    use sha2::{Digest, Sha256};
    let order_us = x.order_us.map(|n| n.to_string());
    let typed = [
        ("album", x.album()),
        ("blob", x.blob_pin()),
        ("file_id", x.file_id.filter(|s| !s.is_empty())),
        ("lp", x.lp_digest.filter(|s| !s.is_empty() && with_lp)),
        ("order_us", order_us.as_deref()),
        ("reply_to", x.reply_to.filter(|s| !s.is_empty())),
    ];
    let mut pairs: Vec<(&str, &str)> = typed.into_iter().filter_map(|(n, v)| v.map(|v| (n, v))).collect();
    if let Some(e) = x.ext() {
        pairs.extend(e.entries().iter().map(|(n, v)| (n.as_str(), v.as_str())));
    }
    pairs.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    let mut h = Sha256::new();
    for (name, value) in pairs {
        h.update((name.len() as u64).to_le_bytes());
        h.update(name.as_bytes());
        h.update((value.len() as u64).to_le_bytes());
        h.update(value.as_bytes());
    }
    hex::encode(h.finalize())
}

fn is_hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// True for a message or file id as a signed payload carries it: 1 to 64 of
/// `[A-Za-z0-9_-]`. Message ids and older file ids are 32 hex, committed file ids 64.
pub(crate) fn is_signed_id_shape(s: &str) -> bool {
    (1..=64).contains(&s.len())
        && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// True for a [`link_preview_digest`]: 64 lowercase hex.
fn is_lp_digest_shape(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// True for a hyphenated UUID (8-4-4-4-12 hex digits, either case). The album
/// slot sits before `text` in the v3 payload, so anything else (a colon above
/// all) would make the layout ambiguous.
pub(crate) fn is_album_id_shape(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() == 36
        && b.iter().enumerate().all(|(i, c)| match i {
            8 | 13 | 18 | 23 => *c == b'-',
            _ => c.is_ascii_hexdigit(),
        })
}

/// Canonical signing payload. v2 without an album, byte-identical to 0.8.5:
///   hollow-msg2:{type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp}:{text}
/// v3 when the message belongs to an album:
///   hollow-msg3:{type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp}:{album}:{text}
/// Every field before `text` is colon-free ([`SignedExtras::well_formed`], held by
/// signer and verifier alike), so `text` stays LAST and the layout is unambiguous.
/// The two prefixes differ, so stripping or adding an album can never keep a
/// signature valid.
/// v4 when the message carries a blob pin or extension map ([`signature_version`]):
///   hollow-msg4:{type}:{context}:{sender}:{ts}:{mid}:{extras_digest}:{text}
/// where [`extras_digest`] binds every optional field, so later fields need no new
/// version. Its prefix differs too, so no signature moves between v2, v3 and v4.
pub(crate) fn message_signing_payload_v2(
    msg_type: &str,
    context: &str,
    sender: &str,
    ts: i64,
    extras: &SignedExtras,
    text: &str,
) -> String {
    let mid = extras.mid.unwrap_or("");
    let reply_to = extras.reply_to.unwrap_or("");
    let file_id = extras.file_id.unwrap_or("");
    let order_us = extras.order_us.map(|n| n.to_string()).unwrap_or_default();
    let lp = extras.lp_digest.unwrap_or("");
    if signature_version(extras) == 4 {
        let digest = extras_digest(extras);
        return format!("hollow-msg4:{msg_type}:{context}:{sender}:{ts}:{mid}:{digest}:{text}");
    }
    match extras.album() {
        Some(album) => format!(
            "hollow-msg3:{msg_type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp}:{album}:{text}"
        ),
        None => format!(
            "hollow-msg2:{msg_type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp}:{text}"
        ),
    }
}

/// Whether a post, edit or card's m1 id was minted for another author or context
/// than the one signing it (HOL-SEC-300). Signer and verifier both ask, so neither
/// side signs or keeps a message under someone else's id. Deletions are exempt: a
/// moderator signs those, and the row gate judges the deleter.
pub(crate) fn mid_names_another(msg_type: &str, context: &str, signer: &str, extras: &SignedExtras) -> bool {
    use crate::node::mid_commit;
    #[cfg(test)]
    if L1_ID_CHECK_SKIPPED.lock().unwrap_or_else(|p| p.into_inner()).contains(signer) {
        return false;
    }
    mid_commit::binds_author(msg_type)
        && extras.mid.is_some_and(|m| !m.is_empty() && mid_commit::refused(m, signer, context))
}

/// Test only: signers whose ids this check passes, so a test can prove the store
/// layer refuses on its own (a modified app that signs anything).
#[cfg(test)]
static L1_ID_CHECK_SKIPPED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> = std::sync::LazyLock::new(Default::default);

#[cfg(test)]
pub(crate) fn skip_l1_id_check_for(signer: &str) {
    L1_ID_CHECK_SKIPPED.lock().unwrap_or_else(|p| p.into_inner()).insert(signer.to_string());
}

/// Sign a message over the canonical payload (v3 iff the extras carry an album).
/// Every sign site in the crate goes through here.
pub(crate) fn sign_message_versioned(
    keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    msg_type: &str,
    context: &str,
    sender: &str,
    ts: i64,
    extras: &SignedExtras,
    text: &str,
) -> (Option<String>, Option<String>) {
    if !extras.well_formed() {
        hollow_log!("[HOLLOW-SECURITY] Refused to sign a {msg_type} message with a malformed id or preview digest");
        return (None, None);
    }
    if mid_names_another(msg_type, context, sender, extras) {
        hollow_log!("[HOLLOW-SECURITY] Refused to sign a {msg_type} message under an id minted for another author or conversation");
        return (None, None);
    }
    if extras.ext().is_some() && !message_body_fits_with(text, extras) {
        hollow_log!("[HOLLOW-SECURITY] Refused to sign a {msg_type} message over the {MAX_MESSAGE_BYTES}-byte limit");
        return (None, None);
    }
    let payload = message_signing_payload_v2(msg_type, context, sender, ts, extras, text);
    sign_message(keypair, pub_key_b64, &payload)
}

/// Verify a message signature against the canonical payload: v3 when the
/// received extras carry an album, v2 otherwise, never both.
///
/// There is deliberately no v1 fallback: it would be a downgrade oracle, since
/// the attacker rather than the sender picks which payload is checked. Malformed
/// extras fail ([`SignedExtras::well_formed`]), and so do a body over
/// [`MAX_MESSAGE_BYTES`] and a stamp past [`message_ts_fits`], which makes this the
/// one place every signed receive path enforces all three.
/// Reuses `pk_cache` across a batch; a missing signature returns false.
#[allow(clippy::too_many_arguments)]
pub(crate) fn verify_message_signature_v2(
    sender_peer_str: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
    msg_type: &str,
    context: &str,
    ts: i64,
    extras: &SignedExtras,
    text: &str,
    pk_cache: &mut PkCache,
) -> bool {
    if !extras.well_formed() {
        hollow_log!("[HOLLOW-SECURITY] Dropped a {msg_type} message with a malformed id or preview digest");
        return false;
    }
    if mid_names_another(msg_type, context, sender_peer_str, extras) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a {msg_type} message whose id names another author");
        return false;
    }
    if !message_body_fits_with(text, extras) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a {msg_type} message of {} bytes, over the {MAX_MESSAGE_BYTES}-byte limit", text.len() + extras.ext_bytes());
        return false;
    }
    if !message_ts_fits(ts) {
        hollow_log!("[HOLLOW-SECURITY] Dropped a {msg_type} message dated {ts}, more than {MAX_FUTURE_SKEW_MS} ms past our clock");
        return false;
    }
    let payload = message_signing_payload_v2(msg_type, context, sender_peer_str, ts, extras, text);
    verify_message_signature_cached(sender_peer_str, sig_b64, pk_b64, &payload, pk_cache)
}

// -- Signed profiles (0.8.5, every field since 0.12) --
//
// Attribution used to come from the TRANSPORT, which `ProfileRelay` breaks: it
// carries an attacker-chosen `source_peer_id` gated only by an `updated_at` the
// same attacker picks, so `updated_at: i64::MAX` overwrote a victim's name and
// avatar permanently. The owner signs, relayers forward, receivers verify.
//
// Every field a receiver stores is signed, blobs by CONTENT HASH, so one signature
// covers the light hashes-only announce and the blob-carrying relay alike (N1).

/// Every field of a profile its owner signs, as it rides the wire.
#[derive(Clone, Copy, Default)]
pub(crate) struct ProfileFields<'a> {
    pub display_name: &'a str,
    pub status: &'a str,
    pub about_me: &'a str,
    pub twitch_username: &'a str,
    pub avatar_hash: &'a str,
    pub banner_hash: &'a str,
    pub showcase_board: &'a str,
    pub showcase_assets_hash: &'a str,
    pub avatar_frame: &'a str,
    pub avatar_anim: &'a str,
    pub banner_anim: &'a str,
}

/// Length-prefix every field into one digest: free text may hold any character, so
/// a joined payload would let one field's content impersonate the next boundary.
fn fields_digest(updated_at: i64, fields: &[&str]) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(updated_at.to_le_bytes());
    for field in fields {
        h.update((field.len() as u64).to_le_bytes());
        h.update(field.as_bytes());
    }
    hex::encode(h.finalize())
}

/// Canonical payload for a profile signature.
pub(crate) fn profile_signing_payload(peer_id: &str, updated_at: i64, f: &ProfileFields) -> String {
    let digest = fields_digest(updated_at, &[
        peer_id, f.display_name, f.status, f.about_me, f.twitch_username, f.avatar_hash,
        f.banner_hash, f.showcase_board, f.showcase_assets_hash, f.avatar_frame,
        f.avatar_anim, f.banner_anim,
    ]);
    format!("hollow-profile2:{digest}")
}

/// Sign our own profile with the MASTER keypair: profiles are a per-identity
/// artifact and every receiver keys them on the master.
pub(crate) fn sign_profile(
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    peer_id: &str,
    updated_at: i64,
    fields: &ProfileFields,
) -> (Option<String>, Option<String>) {
    let pub_b64 = base64::engine::general_purpose::STANDARD.encode(master_keypair.public_key_protobuf());
    sign_message(master_keypair, &pub_b64, &profile_signing_payload(peer_id, updated_at, fields))
}

/// `true` = this profile is authentic for `peer_id`. REQUIRED at every ingest path
/// (absent is refused): "no signature" is the cheapest way to be a forwarder with
/// nothing to prove.
pub(crate) fn verify_profile_signature(
    peer_id: &str,
    updated_at: i64,
    fields: &ProfileFields,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
) -> bool {
    verify_message_signature(peer_id, sig_b64, pk_b64, &profile_signing_payload(peer_id, updated_at, fields))
}

/// Canonical payload for a profile CARD: the name and avatar anyone we are not
/// close to sees (A28), signed apart from the profile so it verifies without it.
pub(crate) fn card_signing_payload(master: &str, updated_at: i64, display_name: &str, avatar_hash: &str) -> String {
    format!("hollow-card1:{}", fields_digest(updated_at, &[master, display_name, avatar_hash]))
}

// -- The support-credentials field signature (2026-09-03) --
//
// `support_creds` sits OUTSIDE `profile_signing_payload` on purpose: every entry
// already binds the identity with a blind signature, so folding the field in
// would break the profile signature against every shipped client for nothing.
//
// That covers forgery and misses DENIAL: on the plaintext `ProfileUpdate`
// fallback a relay can rewrite the field to `""` and the profile signature still
// verifies. So the field carries its OWN master signature over
// `(master, updated_at, field)`, REQUIRED and covering `Some("")`. A baseline
// learned from the network is worthless against an attacker present for it.

/// Sign OUR `support_creds` field. `None` only when the field is absent,
/// which is what an announce carrying no credentials at all sends.
pub(crate) fn sign_support_creds(
    master_keypair: &crate::identity::native_identity::NativeKeypair,
    master_peer_id: &str,
    updated_at: i64,
    support_creds: Option<&str>,
) -> Option<String> {
    let field = support_creds?;
    let message = super::support_creds::support_creds_sig_message(master_peer_id, updated_at, field);
    let sig = master_keypair.sign(&message);
    Some(base64::engine::general_purpose::STANDARD.encode(&sig))
}

/// `true` = this `support_creds` field really is the one `master_peer_id`
/// published at `updated_at`.
///
/// REJECTS, never logs-and-continues: the caller treats `false` as "the field is
/// ABSENT" and preserves what is stored. `pk_b64` is re-derived here.
pub(crate) fn verify_support_creds_sig(
    master_peer_id: &str,
    updated_at: i64,
    support_creds: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
) -> bool {
    use crate::identity::native_identity::NativeKeypair;

    let (Some(sig), Some(pk)) = (sig_b64, pk_b64) else {
        return false;
    };
    let b64 = base64::engine::general_purpose::STANDARD;
    let (Ok(pk_bytes), Ok(sig_bytes)) = (b64.decode(pk), b64.decode(sig)) else {
        return false;
    };
    // Bind the key to the master the field claims to come from: a real signature
    // by somebody else is not a signature by this identity.
    let Some(derived) = NativeKeypair::peer_id_from_pubkey_protobuf(&pk_bytes) else {
        return false;
    };
    if derived != master_peer_id {
        return false;
    }
    let message = super::support_creds::support_creds_sig_message(master_peer_id, updated_at, support_creds);
    NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, &message).unwrap_or(false)
}

// -- Authenticated Olm key exchange (root of trust, Fix A/B) --

/// How far a key-exchange timestamp may drift from local time before the frame
/// is treated as a replay. Generous enough for real clock skew, short enough
/// that a captured bundle is useless after a rotation.
pub(crate) const KEY_EXCHANGE_SKEW_SECS: i64 = 300;

/// Canonical payload for signing an Olm `KeyBundle`.
///
/// Format:
/// "hollow-keybundle:{sender_device}:{recipient_device}:{identity_key}:{one_time_key}:{ts}"
///
/// Every segment earns its place: `sender_device` binds the signature to the
/// peer_id the frame claims, linking the relay-supplied Curve25519 keys to the
/// Ed25519 identity the relay cannot forge; `recipient_device` blocks reflection
/// at a third party; both keys block re-pairing with substituted keys.
pub(crate) fn key_bundle_signing_payload(
    sender_device: &str,
    recipient_device: &str,
    identity_key: &str,
    one_time_key: &str,
    ts: i64,
) -> String {
    format!(
        "hollow-keybundle:{sender_device}:{recipient_device}:{identity_key}:{one_time_key}:{ts}"
    )
}

/// Canonical payload for signing an Olm `KeyRequest`.
///
/// Format: "hollow-keyrequest:{sender_device}:{recipient_device}:{ts}"
///
/// SECURITY: a KeyRequest makes the receiver TEAR DOWN a working Olm session, so
/// an unauthenticated one is a remote session-reset primitive against any peer.
pub(crate) fn key_request_signing_payload(
    sender_device: &str,
    recipient_device: &str,
    ts: i64,
) -> String {
    format!("hollow-keyrequest:{sender_device}:{recipient_device}:{ts}")
}

/// Current unix seconds, for key-exchange freshness stamps.
pub(crate) fn key_exchange_now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

/// Build a DEVICE-signed `KeyRequest` addressed to `to_device`.
///
/// The DEVICE keypair signs, not the master: the receiver knows us by our device
/// peer_id, so the signature is self-verifying with no resolver lookup, and the
/// master-to-device authorization is the separate `verify_device_list` link.
pub(crate) fn signed_key_request(
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    to_device: &str,
) -> HavenMessage {
    let ts = key_exchange_now();
    let payload = key_request_signing_payload(device_peer_id, to_device, ts);
    let pub_b64 = base64::engine::general_purpose::STANDARD
        .encode(device_keypair.public_key_protobuf());
    let (sig, pk) = sign_message(device_keypair, &pub_b64, &payload);
    HavenMessage::KeyRequest {
        to: Some(to_device.to_string()),
        ts: Some(ts),
        sig,
        pk,
    }
}

/// Build a DEVICE-signed `KeyBundle` addressed to `to_device`.
/// See [`signed_key_request`] for why the DEVICE key signs.
pub(crate) fn signed_key_bundle(
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    to_device: &str,
    identity_key: String,
    one_time_key: String,
) -> HavenMessage {
    let ts = key_exchange_now();
    let payload = key_bundle_signing_payload(
        device_peer_id, to_device, &identity_key, &one_time_key, ts,
    );
    let pub_b64 = base64::engine::general_purpose::STANDARD
        .encode(device_keypair.public_key_protobuf());
    let (sig, pk) = sign_message(device_keypair, &pub_b64, &payload);
    HavenMessage::KeyBundle {
        identity_key,
        one_time_key,
        to: Some(to_device.to_string()),
        ts: Some(ts),
        sig,
        pk,
    }
}

/// Outcome of checking an inbound key-exchange frame's authentication.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum KeyExchangeAuth {
    /// Signature present and fully valid.
    Verified,
    /// No signature at all, from a client older than the rollout. Refused now that
    /// [`REQUIRE_SIGNED_KEY_EXCHANGE`] is set.
    Unsigned,
    /// Signature present but wrong, stale, or addressed elsewhere. ALWAYS
    /// refused — no legitimate client produces this.
    Invalid,
}

/// Phase 2 of the signed-key-exchange rollout, LIVE since 2026-07-23: unsigned
/// key exchange is refused outright, closing the key-substitution attack.
///
/// Shipped straight to enforcement rather than soaking a tolerant phase: the fix
/// lives in a PUBLIC repo, and publishing the hole while it is still exploitable
/// is worse than the cost, which is that an un-updated client cannot complete
/// NEW key exchange (live sessions unaffected, self-heals on update).
pub(crate) const REQUIRE_SIGNED_KEY_EXCHANGE: bool = true;

/// Verify the authentication on an inbound key-exchange frame.
///
/// `expected_recipient` is our OWN device peer_id. `payload` must be rebuilt by
/// the caller from the frame's own fields so a tampered field cannot verify.
pub(crate) fn verify_key_exchange(
    sender_device: &str,
    expected_recipient: &str,
    to: Option<&str>,
    ts: Option<i64>,
    sig: Option<&str>,
    pk: Option<&str>,
    payload: &str,
) -> KeyExchangeAuth {
    if sig.is_none() && pk.is_none() {
        return KeyExchangeAuth::Unsigned;
    }

    // Addressed to us? Blocks reflecting a bundle at a third party.
    match to {
        Some(t) if t == expected_recipient => {}
        _ => return KeyExchangeAuth::Invalid,
    }

    // Fresh? Blocks replaying a captured bundle after a key rotation.
    match ts {
        Some(t) if key_exchange_now().abs_diff(t) <= KEY_EXCHANGE_SKEW_SECS as u64 => {}
        _ => return KeyExchangeAuth::Invalid,
    }

    // Signed by the device it claims to come from: `verify_message_signature`
    // re-derives the peer_id from `pk` and refuses a mismatch.
    if !verify_message_signature(sender_device, sig, pk, payload) {
        return KeyExchangeAuth::Invalid;
    }

    KeyExchangeAuth::Verified
}

/// True when an inbound key-exchange frame from `sender_device` must be refused
/// because that device is not in the signed device list of the master it maps to.
///
/// A signature alone proves only that SOME device produced the bundle: without
/// this, a hostile relay could mint a keypair, sign with it and establish a
/// session in the victim's name. An unknown device resolves to itself and is
/// allowed through: first contact, where `sender_device` IS the out-of-band
/// master. Rests on [`device_list_binds_sender`] for a set attackers cannot write.
pub(crate) fn key_exchange_device_unauthorized(sender_device: &str) -> bool {
    // A revoked device resolves to itself once forgotten, and a master id always
    // does: either would read as first contact.
    if super::resolver::is_revoked(sender_device) || super::resolver::is_bare_master(sender_device) {
        return true;
    }
    let master = super::resolver::resolve(sender_device);
    if master == sender_device {
        // Unknown device, or a single-device peer: nothing to cross-check.
        return false;
    }
    // Known master → the device MUST appear in its verified list.
    !super::resolver::devices_for(&master)
        .iter()
        .any(|d| d == sender_device)
}

/// Canonical payload binding a device to its Olm Curve25519 identity key.
///
/// Format: "hollow-olm-identity:{sender_device}:{identity_key}"
///
/// The signed `KeyBundle` covers the RESPONDER's keys only; a PreKey names the
/// INITIATOR's key, and the receiver builds its inbound session on it. No recipient
/// or timestamp: it is a standing fact about the device, and a replayed copy is
/// useless without the key's private half.
pub(crate) fn olm_identity_signing_payload(sender_device: &str, identity_key: &str) -> String {
    format!("hollow-olm-identity:{sender_device}:{identity_key}")
}

/// Sign this device's Olm identity key into `olm`, which then attaches the proof to
/// every PreKey it builds through [`encrypted_frame`].
pub(crate) fn bind_olm_identity(
    olm: &mut OlmManager,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
) {
    let payload = olm_identity_signing_payload(&device_keypair.peer_id(), &olm.identity_key_base64());
    let pub_b64 = base64::engine::general_purpose::STANDARD.encode(device_keypair.public_key_protobuf());
    if let (Some(sig), Some(pk)) = sign_message(device_keypair, &pub_b64, &payload) {
        olm.set_identity_proof(sig, pk);
    }
}

/// Whether a PreKey's `identity_key` provably belongs to `sender_device`: signed by
/// that device, and that device in its master's signed list. Absent is a refusal.
/// Must pass BEFORE any session is created or torn down for the frame.
pub(crate) fn verify_olm_identity(
    sender_device: &str,
    identity_key: &str,
    sig: Option<&str>,
    pk: Option<&str>,
) -> bool {
    let payload = olm_identity_signing_payload(sender_device, identity_key);
    verify_message_signature(sender_device, sig, pk, &payload)
        && !key_exchange_device_unauthorized(sender_device)
}

/// The wire frame for one Olm ciphertext. A PreKey carries our identity key and
/// its device proof; a normal message carries neither.
pub(crate) fn encrypted_frame(olm: &OlmManager, message_type: usize, ciphertext: &[u8]) -> HavenMessage {
    let (identity_key, identity_sig, identity_pk) = if message_type == 0 {
        let proof = olm.identity_proof().cloned();
        if proof.is_none() {
            hollow_log!("[HOLLOW-SECURITY] PreKey built with no identity proof; the receiver will refuse it");
        }
        let (sig, pk) = proof.unzip();
        (Some(olm.identity_key_base64()), sig, pk)
    } else {
        (None, None, None)
    };
    HavenMessage::Encrypted {
        message_type,
        body: OlmManager::encode_base64(ciphertext),
        identity_key,
        identity_sig,
        identity_pk,
    }
}

/// An Olm frame bound to the save of the session state that produced it: it leaves
/// the process only once that save is on disk (AR-30), so no restart can encrypt
/// again from a chain step a frame on the wire already used.
pub(crate) struct OlmFrame {
    data: Vec<u8>,
    saved: crate::crypto::SessionSaved,
    device: String,
    plaintext: String,
}

/// The wire frame for a ciphertext `olm` just made for `device` from `plaintext`, with
/// the save of the session that made it queued. Node code builds every Olm frame here.
/// Never inlined: the session pickle it builds would sit in every caller's stack frame,
/// the swarm's deepest arms included.
#[inline(never)]
pub(crate) fn olm_frame(
    olm: &OlmManager,
    crypto_store: &CryptoStore,
    device: &str,
    message_type: usize,
    ciphertext: &[u8],
    plaintext: &str,
) -> OlmFrame {
    let saved = match olm.session_save(device) {
        Ok(Some((pickle, version))) => crypto_store.save_session_awaited(device.to_string(), pickle, version),
        Ok(None) | Err(_) => crate::crypto::SessionSaved::failed(),
    };
    let frame = OlmFrame {
        data: serde_json::to_vec(&encrypted_frame(olm, message_type, ciphertext)).unwrap_or_default(),
        saved,
        device: device.to_string(),
        plaintext: plaintext.to_string(),
    };
    #[cfg(test)]
    super::test_harness::label_carried_frame(&frame.data, plaintext);
    frame
}

impl OlmFrame {
    pub(crate) fn wire_len(&self) -> usize {
        self.data.len()
    }

    /// Sent to the device through `room`.
    pub(crate) fn direct(self, room_code: String) -> super::ws_client::WsCommand {
        self.direct_as(room_code, false)
    }

    /// [`Self::direct`]; `quiet` = a live-only carry no relay parks or wakes a phone for.
    pub(crate) fn direct_as(self, room_code: String, quiet: bool) -> super::ws_client::WsCommand {
        let target_peer = self.device.clone();
        self.after_save(|data| super::ws_client::WsCommand::SendDirect { room_code, target_peer, data, quiet })
    }

    /// Sent to the device through `room` as an inlined image (0x08).
    pub(crate) fn direct_image(self, room_code: String) -> super::ws_client::WsCommand {
        let target_peer = self.device.clone();
        self.after_save(|data| super::ws_client::WsCommand::SendDirectImage { room_code, target_peer, data })
    }

    fn after_save(self, send: impl FnOnce(Vec<u8>) -> super::ws_client::WsCommand) -> super::ws_client::WsCommand {
        super::ws_client::WsCommand::AfterSave {
            saved: self.saved,
            frame: Box::new(send(self.data)),
            device: self.device,
            plaintext: self.plaintext,
        }
    }
}

/// Whether another process can save sessions while this node holds them in memory: the
/// iOS extension, while the app sits suspended. Android's fetch node never runs beside
/// a live node, and the desktops have none.
const SESSIONS_SHARED_WITH_ANOTHER_PROCESS: bool = cfg!(any(target_os = "ios", test));

/// Ask the store for every session another process moved past ours, and its read marks,
/// for `olm` to take at its next change: the iOS extension decrypts and saves while the
/// app sits suspended, and the app must not encrypt on a copy the store has since left
/// behind. Run when the relay session comes back; the event loop never waits for it.
pub(crate) fn ask_for_newer_olm_sessions(olm: &mut OlmManager, crypto_store: &CryptoStore) {
    if SESSIONS_SHARED_WITH_ANOTHER_PROCESS {
        olm.expect_newer(crypto_store.ask_newer(olm.session_versions()));
    }
}

// -- Carried Olm key exchange (async friending) --

/// How long a bundle CARRIED inside a friend request stays usable.
///
/// Deliberately NOT [`KEY_EXCHANGE_SKEW_SECS`]: a carried bundle sits in the
/// relay's mailbox until the recipient next boots, which may be days. Replay is
/// stopped instead by the one-time key being single-use, and the two rules stay
/// in SEPARATE functions so loosening this one never widens the live window.
pub(crate) const MAX_CARRIED_BUNDLE_AGE_SECS: i64 = 7 * 24 * 3600;

/// Canonical payload for signing a [`CarriedBundle`].
///
/// Format:
/// "hollow-carried-keybundle:{sender_device}:{recipient_master}:{identity_key}:{one_time_key}:{ts}"
///
/// The PREFIX differs from [`key_bundle_signing_payload`] and segment three
/// names a MASTER, so a carried bundle can never verify as a live one (or the
/// reverse) even if an attacker reflects the bytes.
pub(crate) fn carried_bundle_signing_payload(
    sender_device: &str,
    recipient_master: &str,
    identity_key: &str,
    one_time_key: &str,
    ts: i64,
) -> String {
    format!(
        "hollow-carried-keybundle:{sender_device}:{recipient_master}:{identity_key}:{one_time_key}:{ts}"
    )
}

/// Build a DEVICE-signed [`CarriedBundle`] addressed to a recipient MASTER.
/// Mirrors [`signed_key_bundle`], but for the carried domain.
pub(crate) fn signed_carried_bundle(
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    device_peer_id: &str,
    to_master: &str,
    identity_key: String,
    one_time_key: String,
) -> CarriedBundle {
    let ts = key_exchange_now();
    let payload = carried_bundle_signing_payload(
        device_peer_id, to_master, &identity_key, &one_time_key, ts,
    );
    let pub_b64 = base64::engine::general_purpose::STANDARD
        .encode(device_keypair.public_key_protobuf());
    let sig = device_keypair.sign(payload.as_bytes());
    CarriedBundle {
        identity_key,
        one_time_key,
        to_master: to_master.to_string(),
        ts,
        sig_b64: base64::engine::general_purpose::STANDARD.encode(sig),
        device_pk_b64: pub_b64,
    }
}

/// The sender DEVICE peer_id a [`CarriedBundle`] claims, derived from its own
/// public key. `None` when the key does not decode to a peer_id at all.
pub(crate) fn carried_bundle_sender_device(b: &CarriedBundle) -> Option<String> {
    use base64::engine::general_purpose::STANDARD as B64;
    use crate::identity::native_identity::NativeKeypair;
    let pk_bytes = B64.decode(&b.device_pk_b64).ok()?;
    NativeKeypair::peer_id_from_pubkey_protobuf(&pk_bytes)
}

/// Verify a [`CarriedBundle`] that arrived inside a friend request.
///
/// REJECTS (returns false), never logs-and-continues. Gate order mirrors the live
/// path: the signature verifies under a key that derives to the device the
/// payload names; that device is a member of the sender's roster; it is
/// addressed to OUR master; and it is fresh.
pub(crate) fn verify_carried_bundle(
    our_master: &str,
    sender_roster: &crate::identity::roster::Roster,
    b: &CarriedBundle,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    // 1. Signature, bound to the device its own public key derives to.
    let Some(sender_device) = carried_bundle_sender_device(b) else {
        return false;
    };
    let payload = carried_bundle_signing_payload(
        &sender_device, &b.to_master, &b.identity_key, &b.one_time_key, b.ts,
    );
    if !verify_message_signature(
        &sender_device,
        Some(b.sig_b64.as_str()),
        Some(b.device_pk_b64.as_str()),
        &payload,
    ) {
        return false;
    }

    // 2. That device must be a member of the roster it came with, judged against the
    // roster we already hold for that master.
    if !super::roster_book::carried_member(sender_roster, &sender_device, db_path, db_passphrase) {
        return false;
    }

    // 3. Addressed to US (our MASTER, not a device).
    if b.to_master != our_master {
        return false;
    }

    // 4. Freshness — the CARRIED rule, not the live one.
    let now = key_exchange_now();
    if now.saturating_sub(b.ts) > MAX_CARRIED_BUNDLE_AGE_SECS {
        return false;
    }
    if b.ts - now > KEY_EXCHANGE_SKEW_SECS {
        return false;
    }

    true
}

// -- Multi-device signed device list (Phase 6) --

/// Canonical payload for signing a device list.
/// Format:
/// "hollow-devices:{master_peer_id}:{version}:{sorted_device_csv}:{sorted_revoked_csv}".
/// Both arrays MUST be sorted before calling so the payload is deterministic.
/// The trailing revoked segment is present even when empty, so one signature
/// covers adds AND removes under one version; a pre-Step-7 4-segment signature
/// will not verify here, which is safe because lists are verified on receipt.
/// Kept for the 0.11 lists the upgrade reads.
#[cfg(test)]
pub(crate) fn device_list_signing_payload(
    master_peer_id: &str,
    version: u64,
    devices: &[String],
    revoked: &[String],
) -> String {
    format!(
        "hollow-devices:{master_peer_id}:{version}:{}:{}",
        devices.join(","),
        revoked.join(",")
    )
}

/// Build a master-signed [`SignedDeviceList`]. Both arrays are sorted and deduped
/// internally so the signed payload is canonical, and any id in `revoked` is
/// removed from `devices`: a revoked id can never coexist as an active device.
#[cfg(test)]
pub(crate) fn build_signed_device_list(
    master: &crate::identity::native_identity::NativeKeypair,
    version: u64,
    mut devices: Vec<String>,
    mut revoked: Vec<String>,
) -> SignedDeviceList {
    use base64::engine::general_purpose::STANDARD as B64;
    revoked.sort();
    revoked.dedup();
    devices.retain(|d| !revoked.iter().any(|r| r == d));
    devices.sort();
    devices.dedup();
    let master_peer_id = master.peer_id();
    let payload = device_list_signing_payload(&master_peer_id, version, &devices, &revoked);
    let sig = master.sign(payload.as_bytes());
    SignedDeviceList {
        master_pubkey_b64: B64.encode(master.public_key_protobuf()),
        master_peer_id,
        devices,
        revoked,
        version,
        sig_b64: B64.encode(sig),
    }
}

/// Verify a [`SignedDeviceList`]: the master pubkey must derive to the claimed
/// `master_peer_id`, and the signature must validate over the canonical payload.
/// Nothing outside tests reads one any more; this checks the 0.11 lists tests build.
#[cfg(test)]
pub(crate) fn verify_device_list(list: &SignedDeviceList) -> bool {
    use base64::engine::general_purpose::STANDARD as B64;
    use crate::identity::native_identity::NativeKeypair;

    let Ok(pk_bytes) = B64.decode(&list.master_pubkey_b64) else {
        return false;
    };
    // Bind pubkey → claimed master peer_id.
    match NativeKeypair::peer_id_from_pubkey_protobuf(&pk_bytes) {
        Some(derived) if derived == list.master_peer_id => {}
        _ => return false,
    }
    let Ok(sig_bytes) = B64.decode(&list.sig_b64) else {
        return false;
    };
    // Verify over sorted copies so an attacker cannot reorder or strip either
    // array after signing.
    let mut devices = list.devices.clone();
    devices.sort();
    let mut revoked = list.revoked.clone();
    revoked.sort();
    let payload =
        device_list_signing_payload(&list.master_peer_id, list.version, &devices, &revoked);
    NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, payload.as_bytes())
        .unwrap_or(false)
}

// -- Destruction orders (Part 2, scope (c); design ID-1) --

/// Canonical payload every signature on a [`DestroyIdentity`] covers.
/// "hollow-destroy2:{master}:{issued_at_ms}:{sorted csv targets}:{notify_friends}".
/// `targets` MUST be sorted before calling so the payload is deterministic.
pub(crate) fn destroy_identity_signing_payload(
    master_peer_id: &str,
    issued_at_ms: i64,
    targets: &[String],
    notify_friends: bool,
) -> String {
    format!(
        "hollow-destroy2:{master_peer_id}:{issued_at_ms}:{}:{notify_friends}",
        targets.join(",")
    )
}

/// The phrase's permission for `device` to order its identity destroyed.
pub(crate) fn destroy_delegation_payload(master_peer_id: &str, r_pub: &str, device: &str, at_ms: i64) -> String {
    format!("hollow-id1-destroy-delegate:{master_peer_id}:{r_pub}:{device}:{at_ms}")
}

/// A destruction order signed by the master and, when the phrase was typed, by the
/// recovery key. `targets` is sorted and deduped here; empty = every device.
pub(crate) fn build_destroy_identity(
    master: &crate::identity::native_identity::NativeKeypair,
    recovery: Option<&crate::identity::native_identity::NativeKeypair>,
    issued_at_ms: i64,
    mut targets: Vec<String>,
    notify_friends: bool,
) -> DestroyIdentity {
    use base64::engine::general_purpose::STANDARD as B64;
    targets.sort();
    targets.dedup();
    let master_peer_id = master.peer_id();
    let payload =
        destroy_identity_signing_payload(&master_peer_id, issued_at_ms, &targets, notify_friends);
    let (r_pub, sig_r) = match recovery {
        Some(r) => (crate::identity::roster::r_pub_of(r), B64.encode(r.sign(payload.as_bytes()))),
        None => (String::new(), String::new()),
    };
    DestroyIdentity {
        master_pubkey_b64: B64.encode(master.public_key_protobuf()),
        master_peer_id,
        issued_at_ms,
        targets,
        notify_friends,
        sig_b64: B64.encode(master.sign(payload.as_bytes())),
        r_pub,
        sig_r,
        delegation: None,
    }
}

/// The phrase's permission for `device`, without the order signature.
pub(crate) fn sign_destroy_delegation(
    master: &crate::identity::native_identity::NativeKeypair,
    recovery: &crate::identity::native_identity::NativeKeypair,
    device: &str,
    at_ms: i64,
) -> DestroyDelegation {
    use base64::engine::general_purpose::STANDARD as B64;
    let r_pub = crate::identity::roster::r_pub_of(recovery);
    let payload = destroy_delegation_payload(&master.peer_id(), &r_pub, device, at_ms);
    DestroyDelegation {
        device: device.to_string(),
        at_ms,
        r_pub,
        sig_r: B64.encode(recovery.sign(payload.as_bytes())),
        device_sig: String::new(),
    }
}

/// An order this device signs under the phrase's permission for it.
pub(crate) fn build_delegated_destroy(
    master: &crate::identity::native_identity::NativeKeypair,
    device: &crate::identity::native_identity::NativeKeypair,
    mut delegation: DestroyDelegation,
    issued_at_ms: i64,
    notify_friends: bool,
) -> DestroyIdentity {
    use base64::engine::general_purpose::STANDARD as B64;
    let mut order = build_destroy_identity(master, None, issued_at_ms, Vec::new(), notify_friends);
    let payload = destroy_identity_signing_payload(
        &order.master_peer_id, order.issued_at_ms, &order.targets, order.notify_friends,
    );
    delegation.device_sig = B64.encode(device.sign(payload.as_bytes()));
    order.delegation = Some(delegation);
    order
}

/// Whether the master signed this order: it names the identity. Authority is
/// [`destroy_order_authorised`]'s question.
pub(crate) fn verify_destroy_identity(order: &DestroyIdentity) -> bool {
    use base64::engine::general_purpose::STANDARD as B64;
    use crate::identity::native_identity::NativeKeypair;

    // Targets join with ',' in the payload, so only a peer id may stand in one: else
    // ["A","B"] re-signs as ["A,B"], an order that names nobody, and [] as [""].
    if !order.targets.iter().all(|t| crate::crypto::safety_number::pubkey_from_peer_id(t).is_some()) {
        return false;
    }
    let Ok(pk_bytes) = B64.decode(&order.master_pubkey_b64) else {
        return false;
    };
    match NativeKeypair::peer_id_from_pubkey_protobuf(&pk_bytes) {
        Some(derived) if derived == order.master_peer_id => {}
        _ => return false,
    }
    let Ok(sig_bytes) = B64.decode(&order.sig_b64) else {
        return false;
    };
    NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, destroy_payload_of(order).as_bytes())
        .unwrap_or(false)
}

fn destroy_payload_of(order: &DestroyIdentity) -> String {
    // Sorted copy, so an attacker cannot reorder the targets after signing.
    let mut targets = order.targets.clone();
    targets.sort();
    destroy_identity_signing_payload(
        &order.master_peer_id, order.issued_at_ms, &targets, order.notify_friends,
    )
}

fn verify_raw(pubkey: &[u8; 32], payload: &str, sig_b64: &str) -> bool {
    use base64::engine::general_purpose::STANDARD as B64;
    let Ok(sig) = B64.decode(sig_b64) else { return false };
    let Ok(sig) = <[u8; 64]>::try_from(sig.as_slice()) else { return false };
    let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(pubkey) else { return false };
    vk.verify_strict(payload.as_bytes(), &ed25519_dalek::Signature::from_bytes(&sig)).is_ok()
}

fn r_key(r_pub: &str) -> Option<[u8; 32]> {
    use base64::engine::general_purpose::STANDARD as B64;
    <[u8; 32]>::try_from(B64.decode(r_pub).ok()?.as_slice()).ok()
}

/// Whether an order the master signed is backed by the identity's authority: the
/// phrase itself under `pinned_r`, or a member device holding the phrase's
/// permission. An identity with no recovery key yet (`pinned_r` empty) has only the
/// master, whose signature [`verify_destroy_identity`] already checked.
pub(crate) fn destroy_order_authorised(
    order: &DestroyIdentity,
    pinned_r: &str,
    members: &crate::identity::roster::RosterState,
) -> bool {
    if pinned_r.is_empty() {
        return true;
    }
    let Some(rk) = r_key(pinned_r) else { return false };
    let payload = destroy_payload_of(order);
    if order.r_pub == pinned_r && verify_raw(&rk, &payload, &order.sig_r) {
        return true;
    }
    let Some(d) = order.delegation.as_ref() else { return false };
    let Some(dk) = crate::crypto::safety_number::pubkey_from_peer_id(&d.device) else {
        return false;
    };
    d.r_pub == pinned_r
        && members.is_member(&d.device)
        && verify_raw(
            &rk,
            &destroy_delegation_payload(&order.master_peer_id, &d.r_pub, &d.device, d.at_ms),
            &d.sig_r,
        )
        && verify_raw(&dk, &payload, &d.device_sig)
}

/// Protocol ceiling, in BYTES, of one message body (post, edit, caption, meeting
/// line). The composer caps CHARACTERS (4,000); this bounds what those expand to,
/// emote tokens and combining marks included. Dart's `kMaxMessageBytes` is the
/// same number.
pub(crate) const MAX_MESSAGE_BYTES: usize = 64 * 1024;

/// True when a message body fits [`MAX_MESSAGE_BYTES`]. A longer one is DROPPED
/// whole on every path, never clipped: a clipped row no longer matches its
/// signature, so it would fail on every device we serve it to.
pub(crate) fn message_body_fits(text: &str) -> bool {
    text.len() <= MAX_MESSAGE_BYTES
}

/// [`message_body_fits`] counting a v4 extension map's names and values with the text.
pub(crate) fn message_body_fits_with(text: &str, extras: &SignedExtras) -> bool {
    text.len().saturating_add(extras.ext_bytes()) <= MAX_MESSAGE_BYTES
}

/// How far past our clock a message may be dated. Relay auth no longer bounds clocks
/// (issue #72); the app warns a device past 240 s off the relay, long before this.
pub(crate) const MAX_FUTURE_SKEW_MS: i64 = 10 * 60 * 1000;

/// True when `ts` is not dated past our clock by more than [`MAX_FUTURE_SKEW_MS`].
/// A future-dated message sorts below every later one until its time comes, and
/// spacing future stamps was a way round slow mode.
pub(crate) fn message_ts_fits(ts: i64) -> bool {
    ts <= super::types::now_ms().saturating_add(MAX_FUTURE_SKEW_MS)
}

/// The longest prefix of `s` that is at most `max` bytes and ends on a character
/// boundary. The ONE way to cut a remote string: a byte slice through a multi-byte
/// character panics, and on the event loop that panic takes the node down.
pub(crate) fn clip_bytes(s: &str, max: usize) -> &str {
    if s.len() <= max {
        return s;
    }
    let mut end = max;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    &s[..end]
}

/// Sign a message payload with the local keypair, returning `(sig_b64, pk_b64)`.
pub(crate) fn sign_message(
    keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    payload: &str,
) -> (Option<String>, Option<String>) {
    let sig = keypair.sign(payload.as_bytes());
    let sig_b64 = base64::engine::general_purpose::STANDARD.encode(&sig);
    (Some(sig_b64), Some(pub_key_b64.to_string()))
}

/// Verify an Ed25519 signature on a message.
/// Checks: public key decodes, PeerId matches sender, signature is valid.
pub(crate) fn verify_message_signature(
    sender_peer_str: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
    payload: &str,
) -> bool {
    use crate::identity::native_identity::NativeKeypair;

    let (sig, pk) = match (sig_b64, pk_b64) {
        (Some(s), Some(p)) => (s, p),
        _ => return false,
    };

    let Ok(pk_bytes) = base64::engine::general_purpose::STANDARD.decode(pk) else {
        return false;
    };

    // Bind the public key to the claimed sender. ONE canonical derivation: the
    // hand-rolled copy that used to live here checked a weaker protobuf header.
    let Some(derived_pid) = NativeKeypair::peer_id_from_pubkey_protobuf(&pk_bytes) else {
        return false;
    };
    if derived_pid != sender_peer_str {
        return false;
    }

    let Ok(sig_bytes) = base64::engine::general_purpose::STANDARD.decode(sig) else {
        return false;
    };
    NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, payload.as_bytes())
        .unwrap_or(false)
}

/// Decoded-public-key cache for ONE sync batch: `pk_b64 → (pk_bytes, peer_id
/// DERIVED from those bytes)`.
///
/// SECURITY: the derived peer_id is cached ALONGSIDE the bytes on purpose. An
/// earlier version cached only the bytes and re-checked the binding on the
/// cache-MISS path, so item 2 could claim sender B while shipping A's key and
/// A's real signature. Keep the comparison on the HIT path.
pub(crate) type PkCache = HashMap<String, (Vec<u8>, String)>;

/// Batch-optimized [`verify_message_signature`]: caches the base64 decode and
/// the PeerId derivation, never the pk-to-sender decision.
pub(crate) fn verify_message_signature_cached(
    sender_peer_str: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
    payload: &str,
    pk_cache: &mut PkCache,
) -> bool {
    use crate::identity::native_identity::NativeKeypair;

    let (sig, pk) = match (sig_b64, pk_b64) {
        (Some(s), Some(p)) => (s, p),
        _ => return false,
    };

    if !pk_cache.contains_key(pk) {
        let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(pk) else {
            return false;
        };
        let Some(derived_pid) = NativeKeypair::peer_id_from_pubkey_protobuf(&bytes) else {
            return false;
        };
        pk_cache.insert(pk.to_string(), (bytes, derived_pid));
    }
    let Some((pk_bytes, derived_pid)) = pk_cache.get(pk) else {
        return false;
    };

    // SECURITY: the pk→claimed-sender binding is re-checked on EVERY call, hit
    // or miss. See [`PkCache`] for what skipping it on a hit made possible.
    if derived_pid != sender_peer_str {
        return false;
    }

    let Ok(sig_bytes) = base64::engine::general_purpose::STANDARD.decode(sig) else {
        return false;
    };
    NativeKeypair::verify_peer_signature(pk_bytes, &sig_bytes, payload.as_bytes())
        .unwrap_or(false)
}

/// Backfill enforcement switch (0.8.5). `true` = a sync/fetch item is stored
/// ONLY when its signature is present AND verifies; `Valid` is the only
/// acceptable verdict.
///
/// Tolerating `Absent`, so history predating per-message signing kept
/// replicating, was a message-INJECTION primitive: a hostile responder only had
/// to OMIT the signature, and the channel item names its own sender, so the
/// injection could impersonate any member. Pre-signing rows still display.
pub(crate) const REQUIRE_SIGNED_BACKFILL: bool = true;

/// Outcome of checking the signature on a BACKFILLED (sync) message item.
///
/// `Absent` and `Forged` are both refused, but stay DISTINCT variants: the log
/// line is the only way to tell "an old peer served pre-signing history" from
/// "someone is injecting messages at us".
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum BackfillSig {
    /// No signature material at all: pre-signing history, or an injection that
    /// omitted the signature. Refused; see [`REQUIRE_SIGNED_BACKFILL`].
    Absent,
    /// Signature present and it verifies against the claimed sender.
    Valid,
    /// Signature present and it does NOT verify. REJECT the item — a wrong
    /// signature is not legacy data, it is tampering.
    Forged,
    /// The body is over [`MAX_MESSAGE_BYTES`]. Refused whatever it carries.
    Oversized,
    /// Dated past [`message_ts_fits`]. Refused whatever it carries.
    FutureDated,
}

impl BackfillSig {
    /// The ONE gate every backfill/fetch call site reads, so the enforcement rule
    /// is greppable and can only change in one place.
    pub(crate) fn is_acceptable(self) -> bool {
        match self {
            BackfillSig::Valid => true,
            BackfillSig::Forged | BackfillSig::Oversized | BackfillSig::FutureDated => false,
            BackfillSig::Absent => !REQUIRE_SIGNED_BACKFILL,
        }
    }

    /// Short reason for the rejection log, so support can tell an old peer
    /// from an attack at a glance.
    pub(crate) fn reject_reason(self) -> &'static str {
        match self {
            BackfillSig::Absent => "NO signature (pre-signing history, or stripped in transit)",
            BackfillSig::Forged => "signature present but INVALID",
            BackfillSig::Oversized => "body over the message size limit",
            BackfillSig::FutureDated => "dated more than 10 minutes past our clock",
            BackfillSig::Valid => "accepted",
        }
    }
}

/// Apply the backfill signature rule to one sync item.
///
/// Callers MUST gate on [`BackfillSig::is_acceptable`], never on
/// `== BackfillSig::Forged`: only `Valid` is stored, and an ABSENT signature (an
/// injection primitive) is refused as firmly as a PRESENT-but-invalid one.
///
/// `edited_at` selects the timestamp the signature was really made over: an edit
/// is re-signed over the EDIT timestamp and the NEW text, so verifying an edited
/// row against its original `ts` fails every one of them. That is why edits used
/// to skip verification, and why setting `edited_at` was a way around it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn check_backfill_signature(
    signer: &str,
    msg_type: &str,
    context: &str,
    ts: i64,
    edited_at: Option<i64>,
    extras: &SignedExtras,
    text: &str,
    sig_b64: Option<&str>,
    pk_b64: Option<&str>,
    pk_cache: &mut PkCache,
) -> BackfillSig {
    if !message_body_fits(text) {
        return BackfillSig::Oversized;
    }
    if !message_ts_fits(ts) || edited_at.is_some_and(|e| !message_ts_fits(e)) {
        return BackfillSig::FutureDated;
    }
    if sig_b64.is_none() && pk_b64.is_none() {
        return BackfillSig::Absent;
    }
    let signed_ts = edited_at.unwrap_or(ts);
    if verify_message_signature_v2(
        signer, sig_b64, pk_b64, msg_type, context, signed_ts, extras, text, pk_cache,
    ) {
        BackfillSig::Valid
    } else {
        BackfillSig::Forged
    }
}

/// Persist what changed in the MLS state via the CryptoStore actor.
pub(crate) fn persist_mls_state(mls: &MlsManager, crypto_store: &crate::crypto::CryptoStore) {
    let _ = persist_mls_state_awaited(mls, crypto_store);
}

/// [`persist_mls_state`], and hear when the save is on disk: a frame encrypted from
/// this state leaves only then (AR-30), so a crash never sends from a ratchet step a
/// frame on the wire already used.
pub(crate) fn persist_mls_state_awaited(mls: &MlsManager, crypto_store: &crate::crypto::CryptoStore) -> crate::crypto::MlsSaved {
    let save = if crypto_store.take_mls_resync() { mls.take_whole_save() } else { mls.take_save() };
    match save {
        Ok(save) => crypto_store.save_mls(save),
        Err(e) => {
            hollow_log!("[HOLLOW-MLS] Failed to build the MLS save: {e}");
            crate::crypto::MlsSaved::failed(mls.taken())
        }
    }
}

/// The save the sealing stage waits on after save number `after` did not land: a whole
/// save taken since that has not failed, else a new one, so a burst of frames behind
/// one failure costs one whole save.
pub(crate) fn mls_save_again(mls: &MlsManager, crypto_store: &crate::crypto::CryptoStore, after: u64) -> crate::crypto::MlsSaved {
    crypto_store.whole_save_after(after).unwrap_or_else(|| {
        crypto_store.want_mls_resync();
        persist_mls_state_awaited(mls, crypto_store)
    })
}

/// Mint a KeyPackage AND persist the MLS state that holds its private half.
///
/// [`MlsManager::generate_key_package`] writes the private init and leaf keys to
/// in-RAM storage only, so a restart before some UNRELATED persist drops the
/// private half while the public KeyPackage is already on the wire: every
/// Welcome built from it then fails forever with `NoMatchingKeyPackage`, and a
/// parked join makes that window days long by design.
///
/// With [`mint_group_key_package`], the ONLY call sites of `generate_key_package*`
/// in `node/`, guarded by a source scan in `key_package_mints_persist_mls_state`.
/// The package names no group, so it is for a meeting's knock alone.
pub(crate) fn mint_key_package(
    mls: &MlsManager,
    crypto_store: &crate::crypto::CryptoStore,
) -> Result<Vec<u8>, String> {
    let kp_bytes = mls.generate_key_package()?;
    persist_mls_state(mls, crypto_store);
    Ok(kp_bytes)
}

/// [`mint_key_package`] for a server group or subgroup: the package names
/// `group_key` and its mint time, without which no receiver counts it as a repair of
/// our leaf. `parked` keeps it past the usual expiry, for a join Welcomed days later.
pub(crate) fn mint_group_key_package(
    mls: &MlsManager,
    crypto_store: &crate::crypto::CryptoStore,
    group_key: &str,
    parked: bool,
) -> Result<Vec<u8>, String> {
    let kp_bytes = mls.generate_key_package_for(group_key, parked)?;
    persist_mls_state(mls, crypto_store);
    Ok(kp_bytes)
}

/// Check if a peer is reachable via WS relay.
///
/// The relay reports DEVICE peer_ids, but callers often ask about a MASTER id,
/// so a master counts as reachable when ANY of its devices is in a room. The
/// exact-membership fast path keeps single-device callers free of resolver cost.
pub(crate) fn peer_is_reachable(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
) -> bool {
    if ws_room_peers.values().any(|peers| peers.contains(peer_str)) {
        return true;
    }
    // Slow path. There must be NO `resolve(peer) == peer -> false` early return
    // here: it fires for every bare MASTER id and would make a friend or member
    // with online devices permanently "unreachable", silently disabling coordinator
    // election, MLS recovery targeting, subgroup bootstrap and push classification.
    let target_master = super::resolver::resolve(peer_str);
    ws_room_peers.values().any(|peers| {
        peers.iter().any(|p| super::resolver::resolve(p) == target_master)
    })
}

/// The single concrete DEVICE id to address when a caller holds a (possibly
/// master) peer id and needs ONE socket-addressable target. The exact id wins
/// when it is itself in a room; otherwise the deterministic lowest online device
/// of the identity. `None` when nothing is online: reachable implies `Some`.
pub(crate) fn preferred_online_device(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
) -> Option<String> {
    if ws_room_peers.values().any(|peers| peers.contains(peer_str)) {
        return Some(peer_str.to_string());
    }
    let mut devices = online_devices_for(ws_room_peers, peer_str);
    devices.sort();
    devices.into_iter().next()
}

/// The LIVE device peer_ids (currently in some WS room) belonging to the same
/// identity as `peer_str`, which may be a master id (the friend-list/UI key, no
/// socket authenticates as it) or a device id.
///
/// Used by every TARGETED send the UI addresses by master id (call signaling,
/// WebRTC offer/answer/ICE, file requests): without it those sends hit the bare
/// master and are silently dropped. An empty vec means nothing is online.
pub(crate) fn online_devices_for(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
) -> Vec<String> {
    let master = super::resolver::resolve(peer_str);
    let mut set: std::collections::HashSet<String> = std::collections::HashSet::new();
    let mut master_is_socket = false;
    for peers in ws_room_peers.values() {
        for p in peers {
            if p == peer_str || super::resolver::resolve(p) == master {
                if *p == master {
                    // Room membership is socket-authenticated, so a master id appearing IN a
                    // room is a LEGACY single-device identity (device == master).
                    master_is_socket = true;
                }
                set.insert(p.clone());
            }
        }
    }
    // Never include a bare master no socket authenticates as (those sends are
    // silently dropped), but KEEP it when it IS a live socket: otherwise legacy
    // identities get an empty vec and callers without a raw-id fallback skip them.
    if !master_is_socket {
        set.remove(&master);
    }
    set.into_iter().collect()
}

/// Online member DEVICES that cannot read an MLS frame for `group_key` because
/// they hold no leaf in OUR copy of the group. Excludes our own identity.
///
/// This is the COMPLEMENT rule for encrypted content and ephemeral signals.
/// "Send the fallback only when OUR OWN encrypt failed" measures the wrong end
/// of the wire: a member can be reachable and still leaf-less (a parked join
/// completes its CRDT half BEFORE the leaf forms) or sit at a skewed epoch.
pub(crate) fn leafless_member_devices(
    mls: &Option<MlsManager>,
    group_key: &str,
    state: &crate::crdt::server_state::ServerState,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer: &str,
) -> Vec<String> {
    leafless_member_devices_where(mls, group_key, state, ws_room_peers, local_peer, |_| true)
}

/// [`leafless_member_devices`] with an extra per-MASTER predicate, so a caller
/// working on a per-channel SUBGROUP can drop members who do not qualify for the
/// channel at all: a non-qualifier must never receive the content.
pub(crate) fn leafless_member_devices_where(
    mls: &Option<MlsManager>,
    group_key: &str,
    state: &crate::crdt::server_state::ServerState,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer: &str,
    member_allowed: impl Fn(&str) -> bool,
) -> Vec<String> {
    // Computed ONCE, not per device: `group_members` walks every leaf. A group that
    // still seats someone we removed carries no send at all (`seats_only_members`).
    let (holds_group, leaves) = match mls.as_ref() {
        Some(m) if m.has_group(group_key) && unseated_leaves_in(m, group_key, state).is_empty() => {
            let set: std::collections::HashSet<String> =
                m.group_members(group_key).into_iter().collect();
            (true, set)
        }
        // No MLS at all, or we do not hold this group: nobody can read our
        // (non-existent) frame, so every online member device is leaf-less.
        _ => (false, std::collections::HashSet::new()),
    };

    let mut out: Vec<String> = Vec::new();
    let mut seen: std::collections::HashSet<String> = std::collections::HashSet::new();
    for member in state.members.keys() {
        if super::resolver::same_identity(member, local_peer) { continue; }
        if !member_allowed(member) { continue; }
        for dev in online_devices_for(ws_room_peers, member) {
            if holds_group && leaves.contains(&dev) { continue; }
            if seen.insert(dev.clone()) {
                out.push(dev);
            }
        }
    }
    out
}

/// Whether `requester_peer_id` may READ `channel_id`'s stored content in
/// `state`: its message history, its file headers (which carry the file's AES
/// key) and its bytes.
///
/// The per-channel MLS subgroup only protects LIVE traffic, and backfill was the
/// bypass: a plain Member could read an Admin-only channel's whole history and
/// download its files. Every serving path asks this first.
///
/// MEMBERSHIP IS THE FIRST RUNG. `can_see_channel` alone is not a gate: an
/// unknown peer's role resolves to plain `Member`, so a stranger in the server's
/// WS room would pass the ladder for every `Everyone` channel. There is no
/// exception: the public channels that once let strangers read are removed, and a
/// flag an old client left set opens nothing.
pub(crate) fn channel_readable_by(
    state: &crate::crdt::server_state::ServerState,
    requester_peer_id: &str,
    channel_id: &str,
) -> bool {
    let master = super::resolver::resolve(requester_peer_id);
    state.is_member(&master) && state.can_see_channel(&master, channel_id)
}

/// Whether `peer` may be asked to sync what we hold of a server, one channel of it or
/// its op log, or be served a channel's sync page: a device of a current member who can
/// read that channel. Our request names what we hold, and a frame that fails to decrypt
/// can come from anyone in the room; a page carries deleted rows' text.
pub(crate) fn sync_partner(
    state: Option<&crate::crdt::server_state::ServerState>,
    peer: &str,
    channel: Option<&str>,
) -> bool {
    let master = super::resolver::resolve(peer);
    !super::resolver::is_revoked(peer)
        && state.is_some_and(|s| s.is_member(&master) && channel.is_none_or(|c| s.can_see_channel(&master, c)))
}

/// Whom the sync requests an MLS commit or Welcome triggers go to, with the master its
/// channel reads are judged by: the leaf that made it when its certified master is a
/// current member whose roster does not refuse it (a joiner cannot place co-members'
/// devices yet), else the device that delivered it when that is a [`sync_partner`].
/// Anyone can re-seal a member's commit or Welcome, and the requests name what we hold.
pub(crate) fn mls_sync_partner<'a>(
    state: Option<&crate::crdt::server_state::ServerState>,
    leaf: Option<&'a crate::crypto::LeafIdentity>,
    frame_sender: Option<&'a str>,
) -> Option<(&'a str, String)> {
    let state = state?;
    if let Some(leaf) = leaf.filter(|l| state.is_member(&l.master) && !super::mls_authority::refused(l)) {
        return Some((leaf.device.as_str(), leaf.master.clone()));
    }
    frame_sender
        .filter(|d| sync_partner(Some(state), d, None))
        .map(|d| (d, super::resolver::resolve(d)))
}

/// E4: backfill never brings in a post whose author (master) was not a member when
/// it was written, going by the membership record. A legacy-anchored server has no
/// record to prove it by yet and is not judged.
pub(crate) fn backfill_author_allowed(
    state: Option<&crate::crdt::server_state::ServerState>,
    author: &str,
    ts_ms: i64,
) -> bool {
    let Some(state) = state else { return false };
    if state.anchor() == crate::crdt::server_state::Anchor::Legacy {
        return true;
    }
    let master = super::resolver::resolve(author);
    let allowed = state.was_member_at(&master, ts_ms.max(0) as u64);
    if !allowed {
        hollow_log!("[HOLLOW-SECURITY] REJECTED backfilled post in {} by {master}: not a member when it was written", state.server_id);
    }
    allowed
}

/// E4 over one backfilled page of channel `cid`: a post stays only if its author was a
/// member when it was written and section 13's device gate takes it, and a reaction or
/// a removal riding it only if its reactor was one at its own time. Returns whether it
/// dropped or stripped anything (our verdict: the landing is not quiet).
pub(crate) fn backfill_filter(
    state: Option<&crate::crdt::server_state::ServerState>,
    cid: &str,
    messages: &mut Vec<SyncMessageItem>,
) -> bool {
    let before = messages.len();
    messages.retain(|m| backfill_author_allowed(state, &m.s, m.ts));
    let mut touched = messages.len() != before;
    if let Some(s) = state {
        touched |= super::post_proof::filter_page(state, &s.server_id, cid, messages, "backfilled");
    }
    for m in messages.iter_mut() {
        let held = (m.reactions.len(), m.unreacts.len());
        m.reactions.retain(|r| backfill_author_allowed(state, &r.p, r.ts));
        m.unreacts.retain(|r| backfill_author_allowed(state, &r.p, r.ts));
        touched |= held != (m.reactions.len(), m.unreacts.len());
    }
    touched
}

/// Collapse online MLS leaf credential ids (device ids, or master ids for legacy
/// leaves) into the sorted, deduped set of distinct MASTER identities that are
/// online; `local_peer` always counts. Coordinator elections use it so a human
/// with N leaves counts ONCE and the election is stable per identity.
fn online_master_identities(
    mls_members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Vec<String> {
    let mut masters: Vec<String> = mls_members
        .iter()
        .filter(|p| p.as_str() == local_peer || peer_is_reachable(ws_room_peers, p))
        .map(|p| super::resolver::resolve(p))
        .collect();
    // `local_peer` is the master and always counts as online: it may not appear in
    // `mls_members` when our own leaf is device-credentialed.
    masters.push(local_peer.to_string());
    masters.sort();
    masters.dedup();
    masters
}

/// Deterministic MLS coordinator: the lowest MASTER identity among online MLS
/// group members, so one human is one candidate. Only group members participate,
/// so a non-member can never become coordinator.
pub(crate) fn elect_coordinator(
    mls_members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let masters = online_master_identities(mls_members, local_peer, ws_room_peers);
    masters.into_iter().next()
}

/// Server-group MLS coordinator with OWNER PREFERENCE: when the owner is online,
/// holds a leaf and is not the excluded sender, it is the sole committer for
/// server-group adds. This keeps epochs LINEAR: a non-owner committer can add a
/// member and then fail to fan the Commit to another leaf, which then diverges
/// permanently with no retry. Falls back to [`elect_coordinator`]. An owner our probes
/// found silent ([`Rule::silent`]) holds no copy to commit from, so it stands nowhere
/// in the election: deferring to it left the group's changes waiting on its next ask.
pub(crate) fn elect_server_coordinator(
    server: &crate::crdt::server_state::ServerState,
    mls_members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    rule: &Rule,
) -> Option<String> {
    let owner = server.members.keys().find(|m| {
        server.roles.get(*m)
            .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
            .unwrap_or(false)
    });
    if let Some(owner) = owner.filter(|o| o.as_str() != local_peer && rule.silent(o)) {
        let rest: Vec<String> = mls_members.iter().filter(|p| !super::resolver::same_identity(p, owner)).cloned().collect();
        return elect_by_rule(server, rule, &rest, local_peer, ws_room_peers);
    }
    if let Some(owner) = owner {
        let owner_online = owner.as_str() == local_peer || peer_is_reachable(ws_room_peers, owner);
        // The owner must be a candidate of THIS election: it holds a leaf and is not
        // the excluded sender.
        let owner_is_candidate = mls_members.iter().any(|p| super::resolver::same_identity(p, owner)) && rule.admits(owner, local_peer, ws_room_peers);
        if owner_online && owner_is_candidate {
            return Some(owner.clone());
        }
    }
    elect_by_rule(server, rule, mls_members, local_peer, ws_room_peers)
}

/// Who answers a join ask: the server election under [`super::standing::join_rule`], so
/// an owner our probes found silent (it holds no MLS copy) still answers joins itself.
pub(crate) fn join_coordinator(
    mls: Option<&MlsManager>,
    server: &crate::crdt::server_state::ServerState,
    candidates: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let rule = mls.map(|m| super::standing::join_rule(m, server, &server.server_id)).unwrap_or_default();
    elect_server_coordinator(server, candidates, local_peer, ws_room_peers, &rule)
}

/// [`elect_coordinator`] under the old rule; under standing the first online candidate
/// holding a leaf in our tree, by standing.
pub(crate) fn elect_by_rule(
    server: &crate::crdt::server_state::ServerState,
    rule: &Rule,
    mls_members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    if !rule.on() {
        return elect_coordinator(mls_members, local_peer, ws_room_peers);
    }
    let masters = online_master_identities(mls_members, local_peer, ws_room_peers);
    super::standing::first_by_standing(server, masters.into_iter().filter(|m| rule.admits(m, local_peer, ws_room_peers)))
}

/// The first of `candidates` (masters) that is online, `local_peer` counting only when
/// it is one of them: by standing under `rule`, else the lowest id.
fn first_online_candidate(
    state: &crate::crdt::server_state::ServerState,
    rule: &Rule,
    candidates: impl IntoIterator<Item = String>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let online: Vec<String> = candidates
        .into_iter()
        .filter(|m| rule.admits(m, local_peer, ws_room_peers) && (m.as_str() == local_peer || peer_is_reachable(ws_room_peers, m)))
        .collect();
    if rule.on() {
        super::standing::first_by_standing(state, online)
    } else {
        online.into_iter().min()
    }
}

/// Where a member sends its server-group bootstrap/recovery KeyPackage: the
/// OWNER when online (it always holds the group), else the lowest online master
/// among CRDT members. Pairs with [`elect_server_coordinator`] so the owner is
/// both committer and recovery target, closing the 3+-member recovery deadlock.
pub(crate) fn old_bootstrap_target(
    server: &crate::crdt::server_state::ServerState,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let owner = server.members.keys().find(|m| {
        server.roles.get(*m)
            .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
            .unwrap_or(false)
    });
    if let Some(owner) = owner {
        if owner.as_str() != local_peer && peer_is_reachable(ws_room_peers, owner) {
            return Some(owner.clone());
        }
    }
    let members: Vec<String> = server.members.keys().cloned().collect();
    elect_coordinator(&members, local_peer, ws_room_peers).filter(|c| c != local_peer)
}

/// The device that acts for `master` in a fork: its lowest-id online device. By
/// presence alone, so two devices already on different forks agree which one it is.
fn acting_device(
    master: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    online_devices_for(ws_room_peers, master)
        .into_iter()
        .filter(|d| super::resolver::is_device_of(d, master) && !super::resolver::is_revoked(d))
        .min()
}

/// Whether this device commits for our identity in `group_key`: no lower-id online
/// device of ours holds a leaf there as we see it, leaving out `skip` (devices being
/// re-added). Every device of an identity hears what is sent to it, and two of them
/// committing at one epoch fork the group; one without the group cannot commit.
pub(crate) fn we_commit_for_our_identity(
    mls: &MlsManager,
    group_key: &str,
    local_master: &str,
    local_device: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    skip: &[String],
) -> bool {
    lower_committing_sibling(mls, group_key, local_master, local_device, ws_room_peers, skip).is_none()
}

/// The device of ours that commits in `group_key` in our place (see
/// [`we_commit_for_our_identity`]): the lowest such one, so what we were sent to commit
/// can be handed to it.
pub(crate) fn lower_committing_sibling(
    mls: &MlsManager,
    group_key: &str,
    local_master: &str,
    local_device: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    skip: &[String],
) -> Option<String> {
    mls.group_leaves(group_key)
        .iter()
        .map(|leaf| (leaf.id(), leaf))
        .filter(|(id, leaf)| {
            *id < local_device
                && leaf.bound().is_none_or(|b| b.master == local_master)
                && !skip.iter().any(|s| s == id)
                && super::resolver::is_device_of(id, local_master)
                && !super::resolver::is_revoked(id)
                && ws_room_peers.values().any(|peers| peers.contains(*id))
        })
        .map(|(id, _)| id.to_string())
        .min()
}

/// Whether we commit a newcomer's add or a revoked device's removal in a server group:
/// under the old rule the raw lowest online master, under standing the server coordinator.
pub(crate) fn is_mls_coordinator(
    mls: &MlsManager,
    server_id: &str,
    state: Option<&crate::crdt::server_state::ServerState>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    if !mls.has_group(server_id) {
        return false;
    }
    let members = mls.group_members(server_id);
    let rule = state.map(|s| super::standing::rule(mls, s, server_id)).unwrap_or_default();
    match (state, rule.on()) {
        (Some(state), true) => elect_server_coordinator(state, &members, local_peer, ws_room_peers, &rule).as_deref() == Some(local_peer),
        _ => rule.may_lead() && elect_coordinator(&members, local_peer, ws_room_peers).as_deref() == Some(local_peer),
    }
}

/// Vault coordinator: 2nd-lowest online MASTER identity (distributes work away
/// from the MLS coordinator). Falls back to lowest if only one identity is online.
/// While the app is away our identity counts only through a sibling the others see.
pub(crate) fn elect_vault_coordinator(
    mls_members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let mut masters = online_master_identities(mls_members, local_peer, ws_room_peers);
    if super::ws_client::backgrounded() && !peer_is_reachable(ws_room_peers, local_peer) {
        masters.retain(|m| m != local_peer);
    }
    if masters.is_empty() {
        return None;
    }
    if masters.len() >= 2 {
        Some(masters[1].clone())
    } else {
        Some(masters[0].clone())
    }
}

/// Whether this device runs the vault's repair: never while the app is away, when a
/// sibling the others see acts for our identity, or someone else for the server.
pub(crate) fn is_vault_coordinator(
    mls: &MlsManager,
    server_id: &str,
    state: &crate::crdt::server_state::ServerState,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    if !mls.has_group(server_id) || super::ws_client::backgrounded() || super::relay_denial::denied(server_id) {
        return false;
    }
    let members = mls.group_members(server_id);
    let rule = super::standing::rule(mls, state, server_id);
    if !rule.on() {
        return rule.may_lead() && elect_vault_coordinator(&members, local_peer, ws_room_peers).as_deref() == Some(local_peer);
    }
    // Under standing: the second online leaf holder by standing, the first when alone.
    let online = online_master_identities(&members, local_peer, ws_room_peers).into_iter().filter(|m| rule.admits(m, local_peer, ws_room_peers));
    let ranked = super::standing::rank_masters(state, online);
    ranked.get(1).or(ranked.first()).is_some_and(|m| m == local_peer)
}

/// How long a session that came back is read before this device commits again: the
/// commits made while it was gone arrive in the resume's replay.
pub(crate) const MLS_TURN_SETTLE: std::time::Duration = std::time::Duration::from_secs(2);

/// When this device may commit in MLS. While the app is away (plan decision 6) or its
/// socket is down, nobody counts it online, yet its own frozen view of presence can
/// still name it the committer: it commits nothing then and keeps what it queued.
#[derive(Default)]
pub(crate) struct MlsTurn {
    /// When the session last came back; `None` while the socket is down.
    live_since: Option<tokio::time::Instant>,
    /// Away or down since the last settle.
    returning: bool,
}

impl MlsTurn {
    /// `Resumed` or `Connected` (true); `Suspended` or `SessionLost` (false).
    pub(crate) fn on_session(&mut self, live: bool) {
        self.live_since = live.then(tokio::time::Instant::now);
        self.returning |= !live;
    }

    /// Whether this device may commit right now, between ticks: in the foreground,
    /// its socket up and settled. Changes nothing.
    pub(crate) fn live(&self) -> bool {
        !super::ws_client::backgrounded()
            && self.live_since.is_some_and(|t| !self.returning || t.elapsed() >= MLS_TURN_SETTLE)
    }

    /// Asked once per batch tick: whether this tick may commit.
    pub(crate) fn take(&mut self) -> bool {
        if super::ws_client::backgrounded() {
            self.returning = true;
            return false;
        }
        let Some(live_since) = self.live_since else { return false };
        if self.returning {
            if live_since.elapsed() < MLS_TURN_SETTLE {
                return false;
            }
            self.returning = false;
        }
        true
    }
}

/// Elect the coordinator for a per-channel MLS subgroup. A subgroup may not
/// exist yet on any node, so candidates come from the CRDT: the members who
/// QUALIFY for the channel and are online, lowest master wins. `None` when
/// nobody (including us) qualifies online.
pub(crate) fn elect_subgroup_coordinator(
    server: &crate::crdt::server_state::ServerState,
    channel_id: &str,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    rule: &Rule,
) -> Option<String> {
    // Prefer the OWNER when online: it always qualifies and is a globally agreed
    // choice from the CRDT, so two nodes cannot each elect themselves and fork the
    // subgroup under one id.
    let owner = server.members.keys().find(|m| {
        server.roles.get(*m)
            .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
            .unwrap_or(false)
    });
    // An owner our probes found silent holds no copy of the subgroup to commit from.
    let silent_owner = owner.filter(|o| o.as_str() != local_peer && rule.silent(o));
    if let Some(owner) = owner.filter(|_| silent_owner.is_none())
        && (owner.as_str() == local_peer || peer_is_reachable(ws_room_peers, owner))
        && rule.admits(owner, local_peer, ws_room_peers)
    {
        return Some(owner.clone());
    }
    if rule.on() {
        let qualifying = server.members.keys().filter(|m| server.can_see_channel(m, channel_id) && Some(*m) != silent_owner).cloned();
        return first_online_candidate(server, rule, qualifying, local_peer, ws_room_peers);
    }
    let mut masters: Vec<String> = server.members.keys()
        .filter(|m| server.can_see_channel(m, channel_id))
        .filter(|m| m.as_str() == local_peer || peer_is_reachable(ws_room_peers, m))
        .cloned()
        .collect();
    masters.sort();
    masters.dedup();
    masters.into_iter().next()
}

/// Send our KeyPackage to a restricted channel's subgroup coordinator so we can
/// be added to (or bootstrap) the subgroup. When our identity coordinates it, to our
/// other online devices instead: one of them holds it, or our asks are how they agree
/// which of them founds it. No-op when nobody is there to ask. The `channel_id` tag
/// is what makes the receiver add us to the SUBGROUP rather than the server group.
/// True when a KeyPackage reached a device.
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_subgroup_bootstrap(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: &str,
    local_peer: &str,
) -> bool {
    let rule = super::standing::rule(mls, server, &crate::crypto::subgroup_id(server_id, channel_id));
    let Some(coordinator) = elect_subgroup_coordinator(server, channel_id, local_peer, ws_room_peers, &rule) else {
        return false;
    };
    let ours = coordinator == local_peer;
    let local_device = mls.credential_identity();
    let siblings: Vec<String> = if ours {
        online_devices_for(ws_room_peers, local_peer).into_iter().filter(|d| *d != local_device).collect()
    } else {
        Vec::new()
    };
    if ours && siblings.is_empty() {
        return false;
    }
    let kp_bytes = match mint_group_key_package(mls, crypto_store, &crate::crypto::subgroup_id(server_id, channel_id), false) {
        Ok(kp) => kp,
        Err(e) => { hollow_log!("[HOLLOW-MLS] subgroup KP gen failed: {e}"); return false; }
    };
    let msg = HavenMessage::MlsKeyPackage {
        server_id: server_id.to_string(),
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id: Some(channel_id.to_string()),
    };
    let sent = if ours {
        siblings.iter().filter(|dev| carry_key_package(ws_cmd_tx, ws_room_peers, dev, &msg)).count()
    } else {
        carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, &coordinator, &msg)
    };
    if sent > 0 {
        hollow_log!("[HOLLOW-MLS] Sent subgroup KeyPackage to coordinator {coordinator} for {server_id}#{channel_id} ({sent} device(s))");
    }
    sent > 0
}

/// [`request_subgroup_bootstrap`] for a send into a restricted channel we hold no copy
/// of, at most once per `MLS_BOOTSTRAP_TIMEOUT` with every other ask for that subgroup:
/// a second package to the coordinator would swap the leaf the first one just seated.
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_subgroup_bootstrap_once(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: &str,
    local_peer: &str,
    bootstrap_requested: &mut HashMap<String, std::time::Instant>,
) -> bool {
    let group_key = crate::crypto::subgroup_id(server_id, channel_id);
    if bootstrap_requested.get(&group_key).is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT) {
        return false;
    }
    let asked = request_subgroup_bootstrap(mls, crypto_store, ws_cmd_tx, ws_room_peers, server, server_id, channel_id, local_peer);
    if asked {
        bootstrap_requested.insert(group_key, std::time::Instant::now());
    }
    asked
}

/// A coordinator's pull for a subgroup while our own ask for it is under
/// `MLS_BOOTSTRAP_TIMEOUT` old gets nothing new: the package we sent seats us, and a
/// second would cost the coordinator an eviction and a re-add.
pub(crate) fn own_subgroup_ask_in_flight(
    bootstrap_requested: &HashMap<String, std::time::Instant>,
    group_key: &str,
    channel_id: Option<&str>,
) -> bool {
    channel_id.is_some() && bootstrap_requested.get(group_key).is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT)
}

/// The batch tick's subgroup chores. A subgroup founded on a KeyPackage pulls in
/// everyone else who qualifies, as [`reconcile_subgroups_for_server`] does when it
/// founds one, and every subgroup we commit for keeps pulling in qualifiers it does not
/// seat ([`pull_unseated_qualifiers`]). And each restricted channel's subgroup we can see, hold no copy of, and
/// our identity coordinates asks our other devices for a leaf once per
/// `MLS_BOOTSTRAP_TIMEOUT`: only one of them can seat us, and with no post to prompt an
/// ask they would never learn that none of them holds it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn tend_own_subgroups(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    pending_mls_key_packages: &mut HashMap<String, Vec<(String, Vec<u8>)>>,
    pending_mls_removals: &mut HashMap<String, Vec<String>>,
    welcome_grace: &HashMap<String, std::time::Instant>,
    bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    local_peer: &str,
) {
    for group_key in mls.take_founded_subgroups() {
        let (server_id, Some(cid)) = crate::crypto::split_group_key(&group_key) else { continue };
        let Some(state) = server_states.get(&server_id) else { continue };
        reconcile_subgroups_for_server(
            mls, ws_cmd_tx, ws_room_peers, pending_mls_key_packages, pending_mls_removals,
            state, &server_id, local_peer, Some(&cid),
        );
    }
    pull_unseated_qualifiers(mls, ws_cmd_tx, ws_room_peers, server_states, pending_mls_key_packages, local_peer);
    for (server_id, state) in server_states {
        if state.is_deleted() || super::conference::is_conference_sid(server_id) || !state.members.contains_key(local_peer) {
            continue;
        }
        for cid in state.subgroup_channel_ids() {
            let group_key = crate::crypto::subgroup_id(server_id, &cid);
            let asked_lately = bootstrap_requested
                .get(&group_key)
                .is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT);
            if mls.has_group(&group_key)
                || welcome_grace.contains_key(&group_key)
                || !state.can_see_channel(local_peer, &cid)
                || elect_subgroup_coordinator(state, &cid, local_peer, ws_room_peers, &super::standing::rule(mls, state, &group_key)).as_deref() != Some(local_peer)
            {
                continue;
            }
            // Another device of ours may hold it: our asks settle which of us founds it.
            if !super::mls_authority::may_found_group(mls, &group_key, local_peer, ws_room_peers) {
                if !asked_lately && request_subgroup_bootstrap(mls, crypto_store, ws_cmd_tx, ws_room_peers, state, server_id, &cid, local_peer) {
                    bootstrap_requested.insert(group_key, std::time::Instant::now());
                }
                continue;
            }
            // We would found it, so the members first: one of them may hold it (ask first).
            if founding_waits_on_members(mls, state, &group_key, local_peer, ws_room_peers) {
                // A sibling ask stamps `asked_lately` too: a walk not begun starts at once.
                let walk_due = !asked_lately || mls.lead.walk_asked(&group_key).is_empty() || mls.lead.walk_step_due(&group_key);
                if walk_due
                    && walk_subgroup_ask(mls, crypto_store, ws_cmd_tx, ws_room_peers, state, server_id, &cid, local_peer)
                {
                    bootstrap_requested.insert(group_key, std::time::Instant::now());
                }
                continue;
            }
            reconcile_subgroups_for_server(
                mls, ws_cmd_tx, ws_room_peers, pending_mls_key_packages, pending_mls_removals,
                state, server_id, local_peer, Some(&cid),
            );
        }
    }
}

/// A member holding its server group but no copy of a restricted channel's subgroup it
/// may read asks that subgroup's coordinator for a leaf itself, once the copy has been
/// missing for [`super::standing::LOST_COPY_GRACE`] and then once per
/// `MLS_BOOTSTRAP_TIMEOUT`. A device that lost its MLS state but kept its id still has a
/// leaf there, so the committer counts it seated and never pulls it, and in a quiet
/// channel no post would prompt the ask. Not off our MLS turn (`live`), nor for a device
/// our roster refuses. A subgroup our identity coordinates is [`tend_own_subgroups`]';
/// an owner device founds a copy on our package only once its settling is done (F5 3.3).
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_for_lost_subgroups(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    welcome_grace: &HashMap<String, std::time::Instant>,
    bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    local_master: &str,
    local_device: &str,
    live: bool,
) {
    let ourselves = crate::crypto::LeafIdentity { device: local_device.to_string(), master: local_master.to_string() };
    let mut lost: Vec<(String, String)> = Vec::new();
    if live && !super::mls_authority::refused(&ourselves) {
        for (server_id, state) in server_states {
            if state.is_deleted()
                || super::conference::is_conference_sid(server_id)
                || state.is_banned(local_master)
                || !mls.is_active(server_id)
            {
                continue;
            }
            for cid in state.subgroup_channel_ids() {
                let group_key = crate::crypto::subgroup_id(server_id, &cid);
                if mls.seat(&group_key) == crate::crypto::Seat::Missing
                    && !welcome_grace.contains_key(&group_key)
                    && channel_readable_by(state, local_master, &cid)
                {
                    lost.push((server_id.clone(), cid));
                }
            }
        }
    }
    let groups: Vec<String> = lost.iter().map(|(sid, cid)| crate::crypto::subgroup_id(sid, cid)).collect();
    let due = mls.lead.lost_copies_at(&groups, std::time::Instant::now());
    for (server_id, cid) in lost {
        let group_key = crate::crypto::subgroup_id(&server_id, &cid);
        let recent = |t: &std::time::Instant| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT;
        // A package we handed out for it lately (a committer's pull) is a seat under way.
        if !due.contains(&group_key)
            || bootstrap_requested.get(&group_key).is_some_and(recent)
            || mls.key_request_answered(&group_key).is_some_and(|(_, t)| recent(&t))
        {
            continue;
        }
        let Some(state) = server_states.get(&server_id) else { continue };
        let rule = super::standing::rule(mls, state, &group_key);
        let Some(coordinator) = elect_subgroup_coordinator(state, &cid, local_master, ws_room_peers, &rule) else { continue };
        if super::resolver::same_identity(&coordinator, local_master) {
            continue;
        }
        if request_subgroup_bootstrap(mls, crypto_store, ws_cmd_tx, ws_room_peers, state, &server_id, &cid, local_master) {
            hollow_log!("[HOLLOW-MLS] No copy of {group_key}, which we may read: asked its coordinator {coordinator} for a leaf");
            bootstrap_requested.insert(group_key, std::time::Instant::now());
        }
    }
}

/// Our own command just made `channel_id` restricted (`was_restricted` read before it):
/// nobody holds its subgroup yet, so its founding needs no ask first.
pub(crate) fn note_fresh_restriction(
    mls: &MlsManager,
    was_restricted: bool,
    state: &crate::crdt::server_state::ServerState,
    channel_id: &str,
) {
    if !was_restricted && state.channel_uses_subgroup(channel_id) {
        mls.lead.note_fresh_subgroup(&crate::crypto::subgroup_id(&state.server_id, channel_id));
    }
}

/// The online members who could seat us in `group_key` (a subgroup: those who may see
/// its channel), by standing, each with its online devices: whom a device holding no
/// copy asks before it founds one.
fn founding_targets(
    state: &crate::crdt::server_state::ServerState,
    group_key: &str,
    local_master: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Vec<(String, Vec<String>)> {
    let (_, channel) = crate::crypto::split_group_key(group_key);
    let view = match &channel {
        Some(_) => super::standing::WalkView::default(),
        None => walk_view(state, ws_room_peers),
    };
    view.order(state, local_master, ws_room_peers)
        .into_iter()
        .filter(|m| !state.is_banned(m) && channel.as_deref().is_none_or(|cid| state.can_see_channel(m, cid)))
        .map(|m| {
            let devices: Vec<String> = view
                .devices(&m, ws_room_peers)
                .into_iter()
                .filter(|d| super::resolver::is_device_of(d, &m) || channel.is_none())
                .filter(|d| !super::resolver::is_revoked(d))
                .collect();
            (m, devices)
        })
        // A member online on no device we count cannot seat us.
        .filter(|(_, devices)| !devices.is_empty())
        .collect()
}

/// Whether a device holding no copy of `group_key` must still ask the members before it
/// founds one (ask first, Vitalii Nov 26): a member may hold it, and a second copy forks
/// the group. Always until this relay session listed the server room: an empty view
/// then says nothing about who is online. Off in a Legacy server (no walk there) and for
/// a subgroup our own fresh restriction made (nobody can hold it yet).
pub(crate) fn founding_waits_on_members(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    group_key: &str,
    local_master: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    if !mls.lead.room_listed(&state.server_id) {
        return true;
    }
    if state.anchor() == crate::crdt::server_state::Anchor::Legacy || mls.lead.fresh_subgroup(group_key) {
        return false;
    }
    let order = mls.lead.unseatless(group_key, &founding_targets(state, group_key, local_master, ws_room_peers));
    !mls.lead.nobody_seats(group_key, &order)
}

/// Send our KeyPackage for a restricted channel's subgroup to the members of our walk
/// ([`founding_targets`]): a device that would found the subgroup asks first. One pass
/// sends one package to every target, [`super::standing::WALK_FANOUT`] per tick, and
/// waits on their answers before the next pass mints a fresh one. True when a
/// KeyPackage reached a device.
#[allow(clippy::too_many_arguments)]
fn walk_subgroup_ask(
    mls: &MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: &str,
    local_master: &str,
) -> bool {
    let group_key = crate::crypto::subgroup_id(server_id, channel_id);
    // A Welcome before our settling seats members our view drops, as in the server group.
    if leaf_ask_waits_for_settling(state, local_master) {
        return false;
    }
    let span = super::standing::membership_span(state, local_master);
    mls.lead.settle_walk(&group_key, span);
    let targets = founding_targets(state, &group_key, local_master, ws_room_peers);
    if !mls.lead.walk_pending(&group_key) {
        // A new pass only once the last one heard from every target, or waited on it.
        let restart = !mls.lead.walk_asked(&group_key).is_empty();
        if targets.is_empty() || (restart && !mls.lead.walk_may_begin_pass(&group_key)) {
            return false;
        }
        let kept = if restart { None } else { mls.lead.walk_package(&group_key) };
        let kp_bytes = match kept {
            Some(kp) => kp,
            None => match mint_group_key_package(mls, crypto_store, &group_key, false) {
                Ok(kp) => kp,
                Err(e) => { hollow_log!("[HOLLOW-MLS] subgroup KP gen failed: {e}"); return false; }
            },
        };
        mls.lead.begin_walk_pass(&group_key, targets.iter().map(|(m, _)| m.clone()).collect(), kp_bytes, span);
    }
    let Some((chunk, kp_bytes)) = mls.lead.next_walk_targets(&group_key, super::standing::WALK_FANOUT) else { return false };
    let msg = HavenMessage::MlsKeyPackage {
        server_id: server_id.to_string(),
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id: Some(channel_id.to_string()),
    };
    let mut any = false;
    for target in chunk {
        let devices = targets.iter().find(|(m, _)| *m == target).map(|(_, d)| d.clone()).unwrap_or_default();
        let reached: Vec<String> = devices.into_iter().filter(|dev| carry_key_package(ws_cmd_tx, ws_room_peers, dev, &msg)).collect();
        any |= !reached.is_empty();
        if !reached.is_empty() {
            hollow_log!("[HOLLOW-MLS] Asked {target} for a leaf in {group_key} before founding it");
        }
        mls.lead.note_walk_reach(&group_key, &target, reached);
    }
    any
}

/// Each subgroup we hold and commit for asks every online member that may see its
/// channel and holds no leaf there for a KeyPackage, once per `MLS_BOOTSTRAP_TIMEOUT`
/// each. A member's device that came after the change making it qualify (a restored or
/// newly linked owner device) asks only its siblings, and no op prompts our
/// [`reconcile_subgroups_for_server`], so nothing else would ever seat it.
fn pull_unseated_qualifiers(
    mls: &MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    pending_mls_key_packages: &HashMap<String, Vec<(String, Vec<u8>)>>,
    local_peer: &str,
) {
    if super::ws_client::backgrounded() {
        return;
    }
    for group_key in mls.group_ids() {
        let (server_id, Some(cid)) = crate::crypto::split_group_key(&group_key) else { continue };
        let Some(state) = server_states.get(&server_id) else { continue };
        if state.is_deleted()
            || super::conference::is_conference_sid(&server_id)
            || !mls.is_active(&group_key)
            || !state.channel_uses_subgroup(&cid)
            || subgroup_committer(mls, state, &cid, local_peer, ws_room_peers).as_deref() != Some(local_peer)
        {
            continue;
        }
        let seated: std::collections::HashSet<String> = mls.group_leaves(&group_key).iter().filter_map(|l| l.bound().map(|b| b.master.clone())).collect();
        let queued: std::collections::HashSet<String> = pending_mls_key_packages
            .get(&group_key)
            .map(|v| v.iter().map(|(p, _)| super::resolver::resolve(p)).collect())
            .unwrap_or_default();
        for member in state.members.keys() {
            if super::resolver::same_identity(member, local_peer)
                || seated.contains(member)
                || queued.contains(member)
                || state.is_banned(member)
                || !state.can_see_channel(member, &cid)
                || !peer_is_reachable(ws_room_peers, member)
                || !mls.lead.pull_due(&group_key, member)
            {
                continue;
            }
            let data = serde_json::to_vec(&key_package_request(mls, state, &server_id, Some(&cid))).unwrap_or_default();
            let sent = send_raw_to_identity(ws_cmd_tx, ws_room_peers, member, data);
            if sent > 0 {
                hollow_log!("[HOLLOW-MLS] {group_key} seats no leaf of {member}, who may see it: asked for a KeyPackage ({sent} device(s))");
            }
        }
    }
}

/// Send our KeyPackage to the server OWNER so we can be re-added to the
/// SERVER-WIDE MLS group. No-op when WE are the owner or the owner is offline:
/// only a group HOLDER can add us and the owner is the authority, so there is no
/// useful fallback. Returns true when a KeyPackage actually went out.
pub(crate) fn request_server_group_bootstrap(
    mls: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_peer: &str,
) -> bool {
    let owner = server.members.keys().find(|m| {
        server.roles.get(*m)
            .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
            .unwrap_or(false)
    });
    let Some(owner) = owner else { return false };
    if super::resolver::same_identity(owner, local_peer) { return false; }
    if !peer_is_reachable(ws_room_peers, owner) { return false; }
    let kp_bytes = match mint_group_key_package(mls, crypto_store, server_id, false) {
        Ok(kp) => kp,
        Err(e) => { hollow_log!("[HOLLOW-MLS] server-group KP gen failed: {e}"); return false; }
    };
    let msg = HavenMessage::MlsKeyPackage {
        server_id: server_id.to_string(),
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id: None,
    };
    let sent = carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, owner, &msg);
    if sent > 0 {
        hollow_log!("[HOLLOW-MLS] Sent server-group KeyPackage to owner {owner} for {server_id} ({sent} device(s))");
    }
    sent > 0
}

/// The member a leafless ask of ours goes to next, and whether it starts a new pass. A
/// Legacy server keeps the old single target (the owner, else the lowest online
/// member); any other walks the members by standing, one target per ask (design
/// g13w2-f §4.3).
pub(crate) fn leaf_ask_target(
    mls: &MlsManager,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_master: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<(String, bool)> {
    let view = walk_view(server, ws_room_peers);
    leaf_ask_target_in(mls, server, server_id, local_master, ws_room_peers, &view)
}

/// What the server's view adds to the resolver for a leafless walk; nothing for Legacy.
fn walk_view(
    server: &crate::crdt::server_state::ServerState,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> super::standing::WalkView {
    if server.anchor() == crate::crdt::server_state::Anchor::Legacy {
        return super::standing::WalkView::default();
    }
    super::standing::WalkView::of(server, ws_room_peers)
}

fn leaf_ask_target_in(
    mls: &MlsManager,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_master: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    view: &super::standing::WalkView,
) -> Option<(String, bool)> {
    if server.anchor() == crate::crdt::server_state::Anchor::Legacy {
        let old = old_bootstrap_target(server, local_master, ws_room_peers).filter(|t| !super::resolver::same_identity(t, local_master));
        return old.map(|t| (t, true));
    }
    mls.lead.settle_walk(server_id, super::standing::membership_span(server, local_master));
    let order = view.order(server, local_master, ws_room_peers);
    super::standing::next_walk_target(&order, &mls.lead.walk_asked(server_id))
}

/// Whether our identity owns `server` and our own recovery still owes it its settling
/// (PHRASE_RESTORE_F5 3.3): members keep seats our view drops until then (8.8), so a
/// leaf they seat us in names a member we would refuse to join beside, and each re-ask
/// would cost an epoch. A leafless device of ours asks no member until it settles.
/// It also holds our answers to KeyPackage requests and our founding of the group on
/// any KeyPackage, a sibling's too. Never a meeting: no fold settles there.
pub(crate) fn leaf_ask_waits_for_settling(server: &crate::crdt::server_state::ServerState, local_master: &str) -> bool {
    !super::conference::is_conference_sid(&server.server_id)
        && server.current_owner().as_deref() == Some(local_master)
        && server.settle_owed(local_master)
}

/// Send our server-group KeyPackage to the next member of the walk. Outside a Legacy
/// server every target of one pass gets the same package, so two of them can never seat
/// us twice; a new pass mints a fresh one. True when a KeyPackage reached a device.
#[allow(clippy::too_many_arguments)]
pub(crate) fn walk_leaf_ask(
    mls: &MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_master: &str,
    minted: Option<Vec<u8>>,
) -> bool {
    use super::roster_check::Confirm;
    let view = walk_view(server, ws_room_peers);
    let legacy = server.anchor() == crate::crdt::server_state::Anchor::Legacy;
    let span = super::standing::membership_span(server, local_master);
    let mut minted = minted;
    // A package minted for our join waits for the walk rather than being dropped.
    let park = |minted: &mut Option<Vec<u8>>| {
        if let Some(kp) = minted.take().filter(|_| !legacy) {
            mls.lead.keep_walk_package(server_id, kp, span);
        }
    };
    if leaf_ask_waits_for_settling(server, local_master) {
        park(&mut minted);
        return false;
    }
    // A target the relay's copy does not confirm counts as asked and the next one is
    // tried, within one pass.
    for _ in 0..=server.members.len() {
        let Some((target, restart)) = leaf_ask_target_in(mls, server, server_id, local_master, ws_room_peers, &view) else {
            park(&mut minted);
            return false;
        };
        let devices = if legacy { online_devices_for(ws_room_peers, &target) } else { view.devices(&target, ws_room_peers) };
        if devices.is_empty() {
            park(&mut minted);
            return false;
        }
        // Before the pass window and any mint, so a target we wait on spends neither.
        let confirmed = match super::roster_check::confirm(ws_cmd_tx, ws_room_peers, server_id, &target, &devices) {
            Confirm::Wait => {
                park(&mut minted);
                return false;
            }
            Confirm::Skip => Vec::new(),
            Confirm::Ready => devices.into_iter().filter(|d| relay_confirmed(server_id, d)).collect(),
        };
        if confirmed.is_empty() {
            park(&mut minted);
            if legacy || restart {
                return false;
            }
            mls.lead.skip_walk_target(server_id, &target, span);
            continue;
        }
        if restart && !legacy && !mls.lead.walk_may_restart(server_id) {
            park(&mut minted);
            return false;
        }
        let kept = if legacy || restart { None } else { mls.lead.walk_package(server_id) };
        let kp_bytes = match kept.or(minted.take()) {
            Some(kp) => kp,
            None => match mint_group_key_package(mls, crypto_store, server_id, false) {
                Ok(kp) => kp,
                Err(e) => { hollow_log!("[HOLLOW-MLS] server-group KP gen failed: {e}"); return false; }
            },
        };
        let msg = HavenMessage::MlsKeyPackage {
            server_id: server_id.to_string(),
            key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
            channel_id: None,
        };
        let reached: Vec<String> = confirmed.into_iter().filter(|dev| carry_key_package(ws_cmd_tx, ws_room_peers, dev, &msg)).collect();
        if reached.is_empty() {
            return false;
        }
        if !legacy {
            mls.lead.note_walk_ask(server_id, &target, reached, kp_bytes, restart, span);
        }
        hollow_log!("[HOLLOW-MLS] Asked {target} for a leaf in {server_id}");
        return true;
    }
    false
}

/// Ask for a leaf in a server group we hold no copy of: our own siblings when the owner
/// is our identity (they re-add a sibling), else the next member of the walk
/// ([`walk_leaf_ask`]). True when a KeyPackage reached a device.
#[allow(clippy::too_many_arguments)]
pub(crate) fn request_server_leaf(
    mls: &MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_master: &str,
    local_device: &str,
) -> bool {
    let owner_is_us = server.members.keys().any(|m| {
        super::resolver::same_identity(m, local_master)
            && server.roles.get(m).is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
    });
    if !owner_is_us {
        return walk_leaf_ask(mls, crypto_store, ws_cmd_tx, ws_room_peers, server, server_id, local_master, None);
    }
    let targets: Vec<String> = online_devices_for(ws_room_peers, local_master).into_iter().filter(|d| d != local_device).collect();
    // Our online siblings all asked us, so none holds it, and we are the one that would
    // found it: the members first (ask first).
    let we_would_found = !targets.is_empty() && super::mls_authority::may_found_group(mls, server_id, local_master, ws_room_peers);
    if targets.is_empty() || (we_would_found && server.anchor() != crate::crdt::server_state::Anchor::Legacy) {
        // An owner device with no sibling online walks the members like anyone else: the
        // room-join paths no longer hand its package to whoever joined. A Legacy server
        // keeps that room-join send instead.
        if server.anchor() != crate::crdt::server_state::Anchor::Legacy {
            return walk_leaf_ask(mls, crypto_store, ws_cmd_tx, ws_room_peers, server, server_id, local_master, None);
        }
        return false;
    }
    // Our siblings seat us now, on the ordinary re-ask: a walk left stepping (a Cannot
    // heard while none was online) would bring us back here, and mint, every tick.
    mls.lead.end_walk(server_id);
    let kp_bytes = match mint_group_key_package(mls, crypto_store, server_id, false) {
        Ok(kp) => kp,
        Err(e) => { hollow_log!("[HOLLOW-MLS] server-group KP gen failed: {e}"); return false; }
    };
    let msg = HavenMessage::MlsKeyPackage {
        server_id: server_id.to_string(),
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id: None,
    };
    let sent = targets.iter().filter(|dev| carry_key_package(ws_cmd_tx, ws_room_peers, dev, &msg)).count();
    if sent > 0 {
        hollow_log!("[HOLLOW-MLS] Asked {targets:?} for a leaf in {server_id}");
    }
    sent > 0
}

/// Send the KeyPackage a just-admitted member mints for its first leaf: to our
/// own other devices when our identity owns the server (one of them holds the group,
/// or they settle which founds it), else to the bootstrap target, else to the member
/// that answered our join. True when the batch tick must not ask again: a second
/// package in other hands gets this device seated twice at one epoch, a fork.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_join_leaf_ask(
    mls: &MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_master: &str,
    local_device: &str,
    responder: &str,
    kp_bytes: Vec<u8>,
) -> bool {
    let msg = HavenMessage::MlsKeyPackage {
        server_id: server_id.to_string(),
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id: None,
    };
    let owner_is_us = server.members.keys().any(|m| {
        super::resolver::same_identity(m, local_master)
            && server.roles.get(m).is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
    });
    let siblings: Vec<String> = if owner_is_us {
        online_devices_for(ws_room_peers, local_master).into_iter().filter(|d| d != local_device).collect()
    } else {
        Vec::new()
    };
    if !siblings.is_empty() {
        for dev in &siblings {
            carry_key_package(ws_cmd_tx, ws_room_peers, dev, &msg);
        }
        hollow_log!("[HOLLOW-MLS] Sent bootstrap KeyPackage to our own devices {siblings:?} for {server_id}");
        return true;
    }
    if walk_leaf_ask(mls, crypto_store, ws_cmd_tx, ws_room_peers, server, server_id, local_master, Some(kp_bytes)) {
        return true;
    }
    // Outside a Legacy server only the walk hands out our package (a member answering our
    // join is not thereby who seats us); the batch tick walks once the room shows members.
    if server.anchor() != crate::crdt::server_state::Anchor::Legacy && !super::resolver::same_identity(responder, local_master) {
        return false;
    }
    let reached = carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, responder, &msg);
    hollow_log!("[HOLLOW-MLS] Sent bootstrap KeyPackage to join responder {responder} for {server_id} (no bootstrap target yet)");
    // Unstamped for anyone else, so the message-triggered rescue can still ask.
    reached > 0 && super::resolver::same_identity(responder, local_master)
}

/// Reconcile per-channel MLS subgroup membership against the CRDT after a
/// lifecycle event (role or visibility change, channel create/delete, kick, ban,
/// leave), for every restricted channel or just `only_channel`.
///
/// REMOVALS run directly (we hold the leaf credentials) and drop all of a
/// human's leaves at once. ADDITIONS are pull-based, because we lack the new
/// member's KeyPackage. Only the subgroup coordinator acts, idempotently under
/// races; a channel that stops being restricted is torn down elsewhere.
#[allow(clippy::too_many_arguments)]
pub(crate) fn reconcile_subgroups_for_server(
    mls: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    pending_mls_key_packages: &mut HashMap<String, Vec<(String, Vec<u8>)>>,
    pending_mls_removals: &mut HashMap<String, Vec<String>>,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    local_peer: &str,
    only_channel: Option<&str>,
) {
    let channels: Vec<String> = match only_channel {
        Some(cid) if server.channel_uses_subgroup(cid) => vec![cid.to_string()],
        Some(_) => return, // not (or no longer) a restricted channel
        None => server.subgroup_channel_ids(),
    };

    for cid in channels {
        let group_key = crate::crypto::subgroup_id(server_id, &cid);
        let coord = subgroup_committer(mls, server, &cid, local_peer, ws_room_peers);
        if coord.as_deref() != Some(local_peer) { continue; }

        // The coordinator must hold the group to commit. Create it lazily (we are
        // its founding member). If we ourselves don't qualify we can't be coord.
        if !server.can_see_channel(local_peer, &cid) { continue; }
        if !mls.has_group(&group_key) {
            // One made while the app is away would be a group the others never see.
            if super::ws_client::backgrounded() { continue; }
            // Our identity coordinates, and another device of ours may hold the subgroup:
            // a second copy would fork it. Our asks settle which device founds it.
            if !super::mls_authority::may_found_group(mls, &group_key, local_peer, ws_room_peers) {
                hollow_log!("[HOLLOW-MLS] reconcile: no copy of {group_key} here and a device of ours may hold it, not founding one");
                continue;
            }
            if founding_waits_on_members(mls, server, &group_key, local_peer, ws_room_peers) {
                hollow_log!("[HOLLOW-MLS] reconcile: no copy of {group_key} here, asking the members before founding one");
                continue;
            }
            mls.lead.take_fresh_subgroup(&group_key);
            if let Err(e) = mls.create_group(&group_key) {
                hollow_log!("[HOLLOW-MLS] reconcile: failed to create subgroup {group_key}: {e}");
                continue;
            }
            hollow_log!("[HOLLOW-MLS] reconcile: created subgroup {group_key}");
            super::mls_authority::queue_held_packages(mls, server, &group_key, pending_mls_key_packages);
        }

        // REMOVALS: leaves whose certified master is gone or no longer qualifies, and
        // leaves that prove no identity at all.
        let leaves = mls.group_leaves(&group_key);
        let rules = super::mls_authority::GroupRules::Server { state: server, channel: Some(&cid) };
        for leaf in super::mls_authority::stale_leaves(&leaves, local_peer, &rules) {
            hollow_log!("[HOLLOW-MLS] reconcile: queue remove {leaf} from {group_key} (no longer qualifies)");
            pending_mls_removals.entry(group_key.clone()).or_default().push(leaf);
        }

        // ADDITIONS: online qualifying members with no bound leaf yet. We cannot add
        // without their KeyPackage, so pull it; dedup against this round's queue.
        let current_leaf_masters: std::collections::HashSet<String> = leaves
            .iter()
            .filter_map(|l| l.bound().map(|b| b.master.clone()))
            .collect();
        let already_queued: std::collections::HashSet<String> = pending_mls_key_packages
            .get(&group_key)
            .map(|v| v.iter().map(|(p, _)| super::resolver::resolve(p)).collect())
            .unwrap_or_default();
        for member in server.members.keys() {
            if super::resolver::same_identity(member, local_peer) { continue; }
            if !server.can_see_channel(member, &cid) { continue; }
            if current_leaf_masters.contains(member) { continue; }
            if already_queued.contains(member) { continue; }
            if !peer_is_reachable(ws_room_peers, member) { continue; } // offline → pulls itself later
            let data = serde_json::to_vec(&key_package_request(mls, server, server_id, Some(&cid))).unwrap_or_default();
            let sent = send_raw_to_identity(ws_cmd_tx, ws_room_peers, member, data);
            if sent > 0 {
                hollow_log!("[HOLLOW-MLS] reconcile: requested KeyPackage from {member} for {group_key} ({sent} device(s))");
            }
        }
    }
}

/// Who commits for a restricted channel's subgroup. The OWNER when online: it ALWAYS
/// qualifies and is agreed from the CRDT, whereas the leaf-holder heuristic disagrees
/// across nodes, so two masters could fork the group under one id. Owner offline: the
/// lowest online master who qualifies AND holds a leaf.
fn subgroup_committer(
    mls: &MlsManager,
    server: &crate::crdt::server_state::ServerState,
    cid: &str,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> Option<String> {
    let rule = super::standing::rule(mls, server, &crate::crypto::subgroup_id(&server.server_id, cid));
    if rule.on() {
        return elect_subgroup_coordinator(server, cid, local_peer, ws_room_peers, &rule);
    }
    let owner = server.members.keys().find(|m| {
        server.roles.get(*m)
            .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
            .unwrap_or(false)
    });
    if owner.is_some_and(|o| o.as_str() == local_peer || peer_is_reachable(ws_room_peers, o)) {
        return owner.cloned();
    }
    let leaf_masters: std::collections::HashSet<String> = mls.group_members(&crate::crypto::subgroup_id(&server.server_id, cid))
        .iter().map(|l| super::resolver::resolve(l)).collect();
    let mut holders: Vec<String> = server.members.keys()
        .filter(|mm| server.can_see_channel(mm, cid))
        .filter(|mm| mm.as_str() == local_peer || peer_is_reachable(ws_room_peers, mm))
        .filter(|mm| leaf_masters.contains(*mm))
        .cloned()
        .collect();
    holders.sort();
    holders.into_iter().next()
        .or_else(|| elect_subgroup_coordinator(server, cid, local_peer, ws_room_peers, &rule))
}

/// The groups the batch tick commits for now, in key order: none off our turn; a
/// group a turn blocks or the relay's refusal froze is left out, so its queued
/// removals and KeyPackages stay where they are for a later tick (the lift).
pub(crate) fn batch_commit_groups(
    removals: &HashMap<String, Vec<String>>,
    key_packages: &HashMap<String, Vec<(String, Vec<u8>)>>,
    our_turn: bool,
    mls_mgr: &mut MlsManager,
    mut turn_blocks: impl FnMut(&mut MlsManager, &str) -> bool,
) -> Vec<String> {
    if !our_turn {
        return Vec::new();
    }
    let mut groups: Vec<String> = removals.keys().chain(key_packages.keys()).cloned().collect();
    groups.sort();
    groups.dedup();
    groups.retain(|g| !turn_blocks(mls_mgr, g));
    groups.retain(|g| !mls_mgr.is_frozen(g));
    groups
}

/// Every group we hold that still seats someone our view removed, which no send
/// reaches until the removal is in: its committer queues the removal, anyone else asks
/// for the commit it may have missed (a relay can withhold the one broadcast).
#[allow(clippy::too_many_arguments)]
pub(crate) fn sweep_unseated_leaves(
    mls: &MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    pending_mls_removals: &mut HashMap<String, Vec<String>>,
    epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    local_peer: &str,
) {
    for group_key in mls.group_ids() {
        let (server_id, channel) = crate::crypto::split_group_key(&group_key);
        let Some(state) = server_states.get(&server_id) else { continue };
        if super::conference::is_conference_sid(&server_id) || !mls.is_active(&group_key) {
            continue;
        }
        let unseated = unseated_leaves_in(mls, &group_key, state);
        if unseated.is_empty() {
            continue;
        }
        let committer = match &channel {
            Some(cid) => subgroup_committer(mls, state, cid, local_peer, ws_room_peers),
            None => {
                let seated: Vec<String> = mls.group_members(&group_key).into_iter().filter(|l| !unseated.contains(l)).collect();
                let rule = super::standing::rule(mls, state, &group_key);
                elect_server_coordinator(state, &seated, local_peer, ws_room_peers, &rule).filter(|_| rule.may_lead())
            }
        };
        if committer.as_deref() != Some(local_peer) {
            send_epoch_probe(mls, ws_cmd_tx, ws_room_peers, state, &server_id, channel.as_deref(), local_peer, epoch_hint_cooldown);
            continue;
        }
        let queue = pending_mls_removals.entry(group_key.clone()).or_default();
        for leaf in unseated {
            if !queue.contains(&leaf) {
                hollow_log!("[HOLLOW-MLS] Queuing {leaf} for removal from {group_key}: our view no longer seats it");
                queue.push(leaf);
            }
        }
    }
}

/// While our elections pass over an owner our probes found silent, keep probing it
/// (throttled like every probe): once a device of it installs a copy it echoes, and the
/// lead goes back to it before it and we commit at one epoch.
pub(crate) fn probe_silent_owners(
    mls: &MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    local_peer: &str,
) {
    for group_key in mls.group_ids() {
        let (server_id, channel) = crate::crypto::split_group_key(&group_key);
        let Some(state) = server_states.get(&server_id) else { continue };
        if super::conference::is_conference_sid(&server_id) || !mls.is_active(&group_key) {
            continue;
        }
        let owner = crdt_owner(state);
        let rule = super::standing::rule(mls, state, &group_key);
        let Ok(epoch) = mls.epoch(&group_key) else { continue };
        // A silence ended by a frame showing the owner's fork of our epoch still needs
        // the probe: only a probe lets the owner judge the fork and repair one copy.
        let Some(owner) = owner.filter(|o| {
            *o != local_peer
                && (rule.silent(o) || mls.lead.forked_with(&group_key, epoch, o))
                && peer_is_reachable(ws_room_peers, o)
        }) else { continue };
        // Straight to the owner: a subgroup's catch-up election passes over it now.
        let cd_key = format!("{group_key}|owner-probe");
        if epoch_hint_cooldown.get(&cd_key).is_some_and(|t| t.elapsed() < EPOCH_HINT_COOLDOWN) {
            continue;
        }
        let data = serde_json::to_vec(&HavenMessage::MlsEpochProbe {
            server_id: server_id.clone(),
            channel_id: channel.clone(),
            epoch,
            epoch_auth: mls.epoch_auth_digest(&group_key),
            answer: false,
            standing: rule.on(),
        }).unwrap_or_default();
        if send_raw_to_identity(ws_cmd_tx, ws_room_peers, owner, data) > 0 {
            epoch_hint_cooldown.insert(cd_key, std::time::Instant::now());
            mls.lead.note_owner(&group_key, owner);
            mls.lead.note_probe(&group_key, owner, rule.on());
        }
    }
}

/// Remove every leaf of `target_master`'s identity from ALL of a server's
/// per-channel MLS subgroups, one commit per subgroup. Used by kick/ban/leave so
/// a removed human loses access to restricted channels, not just the server-wide
/// group. No-op for subgroups we do not hold or where the target has no leaf.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn remove_identity_from_subgroups(
    mls: &mut MlsManager,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crypto_store: &CryptoStore,
    server: &crate::crdt::server_state::ServerState,
    server_id: &str,
    target_master: &str,
    local_master: &str,
) {
    // credential ids of the removed human = {master} ∪ all known devices.
    let id_set: Vec<String> = {
        let mut v = super::resolver::devices_for(target_master);
        v.push(target_master.to_string());
        v
    };
    for cid in server.subgroup_channel_ids() {
        let group_key = crate::crypto::subgroup_id(server_id, &cid);
        if !mls.has_group(&group_key) { continue; }
        let present: Vec<&str> = {
            let leaves = mls.group_members(&group_key);
            id_set.iter()
                .filter(|c| leaves.iter().any(|l| l == *c))
                .map(|s| s.as_str())
                .collect()
        };
        if present.is_empty() { continue; }

        match mls.remove_identity_leaves_as(&group_key, &present, is_anchor_owner(server, local_master)) {
            Ok(commit_bytes) => {
                if let Err(e) = mls.merge_pending_commit(&group_key) {
                    hollow_log!("[HOLLOW-MLS] subgroup remove merge failed for {group_key}: {e}");
                    continue;
                }
                persist_mls_state(mls, crypto_store);
                if let Ok(sframe_key) = mls.export_secret(&group_key, "sframe", b"", 32) {
                    let epoch = mls.epoch(&group_key).unwrap_or(0);
                    let _ = event_tx.send(NetworkEvent::MlsEpochChanged {
                        server_id: server_id.to_string(), epoch, sframe_key,
                        channel_id: Some(cid.clone()),
                    }).await;
                }
                let commit_b64 = base64::engine::general_purpose::STANDARD.encode(&commit_bytes);
                // Tier 1: single room broadcast (covers qualifying members AND our
                // siblings); non-qualifiers ignore it via has_group on receive.
                let commit_epoch = mls.epoch(&group_key).ok();
                broadcast_mls_commit(
                    mls, ws_cmd_tx, server_id, Some(cid.clone()), commit_b64,
                    commit_epoch,
                );
                hollow_log!("[HOLLOW-MLS] Removed {target_master}'s leaves from subgroup {group_key}");
            }
            Err(e) => hollow_log!("[HOLLOW-MLS] subgroup remove failed for {group_key}: {e}"),
        }
    }
}

/// Find a WS room containing the given peer. One of our own devices is found in the
/// rooms every device of ours holds, our own room then our inbox: any other room it
/// shares with us is a first match that may be one it just left, where the relay
/// buffers the frame for a rejoin that never comes.
pub(crate) fn ws_room_for_peer(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
) -> Option<String> {
    let shows = |room: &str| ws_room_peers.get(room).is_some_and(|peers| peers.contains(peer_str));
    let master = super::resolver::resolve(peer_str);
    if master != peer_str && super::dm_room::is_local(&master) {
        let own = [super::roster_book::own_room(&master), format!("inbox:{master}")];
        if let Some(room) = own.into_iter().find(|room| shows(room)) {
            return Some(room);
        }
    }
    ws_room_peers.iter().find(|(_, peers)| peers.contains(peer_str)).map(|(room, _)| room.clone())
}

/// Where a frame for `peer_str` goes: a room that shows it to us, else the room a peer
/// the relay hides from us last spoke from (a joiner a locked room hides). Never
/// a sign that the peer is online: only sends use it.
pub(crate) fn send_room_for_peer(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
) -> Option<String> {
    ws_room_for_peer(ws_room_peers, peer_str).or_else(|| super::door_room::heard_room(peer_str))
}

/// Leaves of `group_key` that `state` no longer seats ([`super::mls_authority::unseated`]),
/// which a member that missed their removal commit still holds. Legacy unbound leaves
/// are left to the repair sweep.
pub(crate) fn unseated_leaves_in(
    mls: &MlsManager,
    group_key: &str,
    state: &crate::crdt::server_state::ServerState,
) -> Vec<String> {
    let (_, channel) = crate::crypto::split_group_key(group_key);
    let rules = super::mls_authority::GroupRules::Server { state, channel: channel.as_deref() };
    mls.other_bound_leaves(group_key)
        .iter()
        .filter(|leaf| super::mls_authority::unseated(leaf, &rules))
        .map(|leaf| leaf.device.clone())
        .collect()
}

/// A send under `group_key` may reach only members `seats` counts: a relay can
/// withhold the one removal commit from us while the carried op still tells us. On
/// `Err` the caller's Olm path reaches the current members instead. A meeting has
/// no CRDT and passes `None`.
fn seats_only_members(
    mls: &MlsManager,
    server_id: &str,
    group_key: &str,
    seats: Option<&crate::crdt::server_state::ServerState>,
) -> Result<(), String> {
    if super::conference::is_conference_sid(server_id) {
        return Ok(());
    }
    let state = seats.ok_or_else(|| format!("no view of who {server_id} seats"))?;
    match unseated_leaves_in(mls, group_key, state).first() {
        Some(leaf) => Err(format!("{group_key} still seats {leaf}, whom our view no longer counts")),
        None => Ok(()),
    }
}

/// MLS-encrypt an envelope and broadcast to the server room via WS relay: one
/// encrypt, one send, the relay fans out. `Err(reason)` lets the caller fall back.
pub(crate) fn send_mls_broadcast(
    mls: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    envelope: &MessageEnvelope,
    crypto_store: &CryptoStore,
    seats: Option<&crate::crdt::server_state::ServerState>,
) -> Result<(), String> {
    send_mls_broadcast_in(mls, ws_cmd_tx, server_id, None, envelope, crypto_store, seats)
}

/// [`send_mls_broadcast`] under `channel`'s subgroup when `Some`: still one frame to
/// the whole room, which only the subgroup's members can read.
pub(crate) fn send_mls_broadcast_in(
    mls: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    channel: Option<&str>,
    envelope: &MessageEnvelope,
    crypto_store: &CryptoStore,
    seats: Option<&crate::crdt::server_state::ServerState>,
) -> Result<(), String> {
    let group_key = match channel {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    seats_only_members(mls, server_id, &group_key, seats)?;
    let json = serde_json::to_string(envelope).map_err(|e| format!("serialize: {e}"))?;
    let ciphertext = mls.encrypt(&group_key, json.as_bytes()).map_err(|e| format!("encrypt: {e}"))?;
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(&ciphertext);
    // MLS rule: persist on encrypt, and the frame waits for the save. A regressed SEND
    // ratchet re-uses generations receivers already consumed, so every live message
    // then fails with SecretTreeError(TooDistantInThePast) on the other side. A 2s
    // debounce here wedged live channel messages from mobile senders exactly that way;
    // do not retry it.
    let saved = persist_mls_state_awaited(mls, crypto_store);
    let msg = HavenMessage::MlsChannelMessage {
        server_id: server_id.to_string(),
        body: body_b64,
        channel_id: channel.map(str::to_string),
    };
    let data = serde_json::to_vec(&msg).map_err(|e| format!("serialize msg: {e}"))?;
    #[cfg(test)]
    super::test_harness::g1_probe::note_inner(&data, &json);
    let frame = super::ws_client::WsCommand::SendToRoom { room_code: server_id.to_string(), data };
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::AfterMlsSave { saved, frame: Box::new(frame) });
    Ok(())
}

/// Whether an envelope decrypted under `server_id`'s group may be acted on;
/// `group_channel` is the subgroup's channel, `None` for the server-wide group, and
/// `restricted` says whether a channel uses a subgroup in our state. Decryption
/// proves only that a member of THAT group sent it, so the envelope must name that
/// server, a subgroup carries only its own channel, and a restricted channel's
/// message content arrives only through its subgroup. DM-shaped envelopes never
/// ride a group.
pub(crate) fn mls_envelope_fits_group(
    envelope: &MessageEnvelope,
    server_id: &str,
    group_channel: Option<&str>,
    restricted: impl Fn(&str) -> bool,
) -> bool {
    match envelope.place() {
        EnvelopePlace::Anywhere => true,
        EnvelopePlace::Direct => false,
        EnvelopePlace::Server { sid, cid } => {
            sid == server_id
                && match (group_channel, cid) {
                    (Some(group_cid), cid) => cid == Some(group_cid),
                    (None, Some(cid)) => !(envelope.is_channel_content() && restricted(cid)),
                    (None, None) => true,
                }
        }
    }
}

/// MLS-encrypt an envelope and broadcast to peers subscribed to `topic`; others
/// pick it up when they sync the channel.
///
/// Returns the serialized wire bytes so callers can re-deliver the SAME
/// ciphertext to offline members over 0x09: an MLS application message is
/// decryptable by every member, so one encryption serves both paths. Each copy
/// waits on the returned save, as the room frame does.
///
/// `use_subgroup` encrypts under the per-channel subgroup and stamps
/// `channel_id` so the receiver decrypts under the same one. `ring` is the relay
/// topic (`ring_auth::topic`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_mls_broadcast_topic(
    mls: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    channel: &str,
    ring: &str,
    use_subgroup: bool,
    envelope: &MessageEnvelope,
    crypto_store: &CryptoStore,
    seats: Option<&crate::crdt::server_state::ServerState>,
) -> Result<(Vec<u8>, crate::crypto::MlsSaved), String> {
    let group_key = if use_subgroup {
        crate::crypto::subgroup_id(server_id, channel)
    } else {
        server_id.to_string()
    };
    seats_only_members(mls, server_id, &group_key, seats)?;
    let channel_id = if use_subgroup { Some(channel.to_string()) } else { None };
    let json = serde_json::to_string(envelope).map_err(|e| format!("serialize: {e}"))?;
    let ciphertext = mls.encrypt(&group_key, json.as_bytes()).map_err(|e| format!("encrypt: {e}"))?;
    let body_b64 = base64::engine::general_purpose::STANDARD.encode(&ciphertext);
    // MLS rule: persist on encrypt, the frame waits for the save (see
    // send_mls_broadcast_in for the full why).
    let saved = persist_mls_state_awaited(mls, crypto_store);
    let msg = HavenMessage::MlsChannelMessage {
        server_id: server_id.to_string(),
        body: body_b64,
        channel_id,
    };
    let data = serde_json::to_vec(&msg).map_err(|e| format!("serialize msg: {e}"))?;
    #[cfg(test)]
    super::test_harness::g1_probe::note_inner(&data, &json);
    hollow_log!("[HOLLOW-TOPIC] Broadcast room={server_id} topic={ring} group={group_key} ({} bytes)", data.len());
    let frame = super::ws_client::WsCommand::SendToRoomTopic {
        room_code: server_id.to_string(),
        topic: ring.to_string(),
        data: data.clone(),
    };
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::AfterMlsSave { saved: saved.clone(), frame: Box::new(frame) });
    Ok((data, saved))
}

/// Encrypt and send a message to a peer via WS relay: into the room its parked carry
/// pinned while we are still in it, else a room that reaches the device. Returns `true`
/// once the frame is handed to the relay sender; `false` when encryption failed or no
/// room reaches the device, in which case a frame to a device we hold a session with
/// that still means something late (not live-only, not an answer the device asks
/// again for) waits, unencrypted, for its next queue drain (`olm_lane::hold_unrouted`).
pub(crate) async fn send_encrypted_message(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    peer_id_str: &str,
    text: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    // Routed before encrypting: a frame with nowhere to go spends no message key. A pin
    // to a room we have left is dropped: the relay refuses a sender outside the room.
    let route = super::olm_lane::take_pin(peer_id_str, text)
        .filter(|(room, _)| ws_room_peers.contains_key(room))
        .or_else(|| send_room_for_peer(ws_room_peers, peer_id_str).map(|room| (room, false)));
    if route.is_none() && olm.has_session(peer_id_str) {
        let envelope = serde_json::from_str::<MessageEnvelope>(text).ok();
        let keeps = envelope.is_some_and(|env| !env.live_only() && !env.answers_an_ask())
            && !super::resolver::is_bare_master(peer_id_str);
        if keeps && super::olm_lane::hold_unrouted(peer_id_str, text) {
            hollow_log!("[HOLLOW-CRYPTO] No room to {peer_id_str} yet: its frame waits for the next drain");
        } else {
            hollow_log!("[HOLLOW-CRYPTO] No room to {peer_id_str}: a frame not sent (live-only, an answer, or nowhere to keep it)");
        }
        return false;
    }
    match super::olm_lane::encrypt_in_turn(olm, peer_id_str, text.as_bytes()) {
        Ok((msg_type, ciphertext)) => {
            if msg_type == 0 {
                hollow_log!("[HOLLOW-CRYPTO] Sending PreKey (type 0) to {peer_id_str}");
            }

            let frame = olm_frame(olm, crypto_store, peer_id_str, msg_type, &ciphertext, text);
            let Some((room, quiet)) = route else {
                hollow_log!("[HOLLOW-CRYPTO] Encrypted message for {peer_id_str} but peer unreachable — not delivered");
                return false;
            };
            let _ = ws_cmd_tx.send(frame.direct_as(room, quiet));
            true
        }
        Err(e) => {
            let _ = event_tx
                .send(NetworkEvent::MessageSendFailed {
                    to_peer: peer_id_str.to_string(),
                    error: format!("Encryption failed: {e}"),
                })
                .await;
            false
        }
    }
}

/// Like [`send_encrypted_message`], but sends into an EXPLICIT room instead of a
/// `ws_room_for_peer` first-match lookup.
///
/// A recipient co-present in several of our rooms makes the first match a coin
/// toss, and a room they have since left buffers the frame against one they
/// never rejoin. DM traffic routes by the deterministic `dm_room_code`.
pub(crate) async fn send_encrypted_message_in_room(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    peer_id_str: &str,
    room_code: &str,
    text: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) -> bool {
    match super::olm_lane::encrypt_in_turn(olm, peer_id_str, text.as_bytes()) {
        Ok((msg_type, ciphertext)) => {
            let frame = olm_frame(olm, crypto_store, peer_id_str, msg_type, &ciphertext, text);
            let _ = ws_cmd_tx.send(frame.direct(room_code.to_string()));
            true
        }
        Err(e) => {
            let _ = event_tx
                .send(NetworkEvent::MessageSendFailed {
                    to_peer: peer_id_str.to_string(),
                    error: format!("Encryption failed: {e}"),
                })
                .await;
            false
        }
    }
}

/// Like [`send_encrypted_message`], but routes through `SendDirectImage` (0x08)
/// so the relay buffers it under the per-peer IMAGE cap when the recipient is
/// offline, letting the FCM fetch node render a small inlined image.
///
/// CRITICAL: the caller passes the explicit `dm_room`, NOT a `ws_room_for_peer`
/// lookup. An OFFLINE peer is in no known room, so a lookup returns None and the
/// message is dropped; the deterministic DM room is what the relay buffers on.
pub(crate) async fn send_encrypted_image_to_peer(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    peer_id_str: &str,
    dm_room: String,
    text: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) -> bool {
    match super::olm_lane::encrypt_in_turn(olm, peer_id_str, text.as_bytes()) {
        Ok((msg_type, ciphertext)) => {
            let frame = olm_frame(olm, crypto_store, peer_id_str, msg_type, &ciphertext, text);
            let _ = ws_cmd_tx.send(frame.direct_image(dm_room));
            true
        }
        Err(e) => {
            let _ = event_tx
                .send(NetworkEvent::MessageSendFailed {
                    to_peer: peer_id_str.to_string(),
                    error: format!("Encryption failed: {e}"),
                })
                .await;
            false
        }
    }
}

/// Send an Olm-encrypted TEXT DM to an explicit DM room (0x04), skipping the
/// reachability check [`send_encrypted_message`] does.
///
/// Used for the CAPTION of an offline image DM: the recipient is in no known
/// room, but the relay still buffers a 0x04 frame under the TEXT cap. The
/// caption shares its `message_id` with the inlined-image FileHeader so the
/// fetch node merges them.
pub(crate) async fn send_encrypted_text_to_peer(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    peer_id_str: &str,
    dm_room: String,
    text: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) -> bool {
    send_encrypted_message_in_room(
        olm, crypto_store, peer_id_str, &dm_room, text, event_tx, ws_cmd_tx,
    )
    .await
}

/// Persist both account and session state to DB (fire-and-forget).
/// Use for session creation/destruction events where account state changes.
pub(crate) fn persist_crypto_state(olm: &OlmManager, crypto_store: &CryptoStore, peer_id: &str) {
    if let Ok(account_json) = olm.account_pickle_json() {
        crypto_store.save_account(account_json);
    }
    persist_olm_session(olm, crypto_store, peer_id);
}

/// Persist only the session ratchet state (skip account pickle), fire-and-forget, for
/// a change no frame waits on: a decrypt. An encrypt saves through [`olm_frame`].
pub(crate) fn persist_olm_session(olm: &OlmManager, crypto_store: &CryptoStore, peer_id: &str) {
    if let Ok(Some((session_json, version))) = olm.session_save(peer_id) {
        crypto_store.save_session(peer_id.to_string(), session_json, version);
    }
}

/// Persist the session that decrypted a frame from `peer_id` sealed at `sealed_ms`,
/// then the read mark, in that order through one queue: a crash between can leave the
/// mark behind its session, where a replay only re-keys as before, never ahead of it.
pub(crate) fn persist_olm_read(olm: &mut OlmManager, crypto_store: &CryptoStore, peer_id: &str, sealed_ms: i64) {
    persist_olm_session(olm, crypto_store, peer_id);
    if olm.note_read(peer_id, sealed_ms) {
        crypto_store.save_read_mark(peer_id.to_string(), sealed_ms);
    }
}

/// Send a HavenMessage to a specific peer via the WS relay.
/// Silently drops the message if the peer is not reachable.
pub(crate) fn send_message_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
    msg: HavenMessage,
) {
    if let Some(room) = send_room_for_peer(ws_room_peers, peer_str) {
        let json = serde_json::to_string(&msg).unwrap_or_default();
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendDirect {
            room_code: room,
            target_peer: peer_str.to_string(),
            data: json.into_bytes(),
            quiet: false,
        });
    } else {
        // Peer unreachable: the message is dropped (upper layers own retry), but NEVER
        // silently. This branch is where "call or message to a stale-presence peer
        // vanished with no trace" dies, and without this line the logs hold zero
        // evidence. Externally-tagged serde: the variant name is the object's one key.
        let kind = serde_json::to_value(&msg)
            .ok()
            .and_then(|v| match v {
                serde_json::Value::Object(o) => o.keys().next().cloned(),
                serde_json::Value::String(s) => Some(s),
                _ => None,
            })
            .unwrap_or_else(|| "?".into());
        hollow_log!("[HOLLOW-SEND] DROPPED {kind} to {peer_str} — not in any WS room");
    }
}

/// Like [`send_message_to_peer`] but routes into an EXPLICIT room (the
/// deterministic `dm_room_code`), not a first-match lookup: a recipient device
/// co-present in several rooms could otherwise have the frame buffered against
/// one it never rejoins. Every device of the recipient is in the DM room.
pub(crate) fn send_message_to_peer_in_room(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    room_code: &str,
    peer_str: &str,
    msg: HavenMessage,
) {
    let json = serde_json::to_string(&msg).unwrap_or_default();
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendDirect {
        room_code: room_code.to_string(),
        target_peer: peer_str.to_string(),
        data: json.into_bytes(),
        quiet: false,
    });
}

/// Send a KeyPackage to `peer` and to every other online device of its identity:
/// whichever device asked, only the identity's [`acting_device`] commits it.
pub(crate) fn send_key_package_to_identity_of(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
    msg: &HavenMessage,
) {
    for dev in online_devices_for(ws_room_peers, peer_str) {
        if dev != peer_str {
            carry_key_package(ws_cmd_tx, ws_room_peers, &dev, msg);
        }
    }
    carry_key_package(ws_cmd_tx, ws_room_peers, peer_str, msg);
}

/// Send a KeyPackage frame (`MlsKeyPackage`, its forward or its ack) to one device we
/// can reach, inside Olm: whoever reads a package can seat its device in a group of
/// its own (standing residual R6). The one way node code sends one.
pub(crate) fn carry_key_package(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    device: &str,
    msg: &HavenMessage,
) -> bool {
    if send_room_for_peer(ws_room_peers, device).is_none() {
        return false;
    }
    if let Some(server) = key_package_server(msg) {
        match super::roster_check::gate(server, device) {
            super::roster_check::Gate::Pass => {}
            super::roster_check::Gate::Refuse => return false,
            // On its way once the relay's copy counts the device; dropped otherwise.
            super::roster_check::Gate::Hold => {
                let master = want_judged(server, device);
                super::roster_check::hold(server, &master, device, msg.clone());
                return true;
            }
        }
    }
    super::olm_lane::carry(ws_cmd_tx, device, None, msg, super::olm_lane::NoSession::Queue);
    true
}

/// Ask the relay about `device`'s identity for `server`; returns that identity.
fn want_judged(server: &str, device: &str) -> String {
    let master = super::resolver::resolve(device);
    super::roster_check::want(server, &master, vec![device.to_string()]);
    master
}

/// The server a KeyPackage is for; none for an ack, which carries no package.
fn key_package_server(msg: &HavenMessage) -> Option<&str> {
    match msg {
        HavenMessage::MlsKeyPackage { server_id, .. } | HavenMessage::MlsKeyPackageForward { server_id, .. } => Some(server_id),
        _ => None,
    }
}

/// Whether the relay's copy of `device`'s roster, merged with ours, lets a KeyPackage
/// for `server` reach it (design ROSTER-CHECK); one not yet judged is asked about.
fn relay_confirmed(server: &str, device: &str) -> bool {
    if super::roster_check::allows(server, device) {
        return true;
    }
    want_judged(server, device);
    false
}

/// [`carry_key_package`] to every online device of `identity` (a master or a device),
/// the KeyPackage counterpart of [`send_raw_to_identity`]. Returns how many there were.
pub(crate) fn carry_key_package_to_identity(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    identity: &str,
    msg: &HavenMessage,
) -> usize {
    key_package_devices(ws_room_peers, identity, key_package_server(msg))
        .iter()
        .filter(|dev| carry_key_package(ws_cmd_tx, ws_room_peers, dev, msg))
        .count()
}

/// The devices [`carry_key_package_to_identity`] sends to: checked before a mint, since
/// a package that reaches nobody is minted again on the next tick.
pub(crate) fn key_package_devices(
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    identity: &str,
    server: Option<&str>,
) -> Vec<String> {
    let mut devices = online_devices_for(ws_room_peers, identity);
    if devices.is_empty() && ws_room_for_peer(ws_room_peers, identity).is_some() {
        devices.push(identity.to_string());
    }
    devices.retain(|d| {
        send_room_for_peer(ws_room_peers, d).is_some()
            && server.is_none_or(|s| super::roster_check::gate(s, d) != super::roster_check::Gate::Refuse)
    });
    devices
}

/// Send pre-serialized bytes to a specific peer via the WS relay.
/// Use in broadcast loops to serialize once and send the same bytes to each peer.
pub(crate) fn send_raw_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    peer_str: &str,
    data: Vec<u8>,
) {
    if let Some(room) = ws_room_for_peer(ws_room_peers, peer_str) {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendDirect {
            room_code: room,
            target_peer: peer_str.to_string(),
            data,
            quiet: false,
        });
    }
}

/// Broadcast an MLS Commit to the ENTIRE server WS room in ONE 0x03 frame.
///
/// Commit bytes are byte-identical for every recipient, so the per-device
/// `SendDirect` loop was O(N) coordinator upload per membership change.
/// Over-delivery is harmless: receivers without the group ignore it, receivers
/// already at the commit's epoch skip it, and a removed identity is refused by
/// the MlsKeyPackage non-member check.
pub(crate) fn broadcast_mls_commit(
    mls: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    channel_id: Option<String>,
    commit_b64: String,
    epoch: Option<u64>,
) {
    // Feed the catch-up ring FIRST: a 0x03 broadcast is unrecoverable for any
    // member not in the room at this instant, and the cache is what lets us replay
    // it later instead of repairing with more commits.
    let group_key = match &channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    debug_assert_eq!(epoch, mls.epoch(&group_key).ok(), "broadcast_mls_commit before the commit merged");
    mls.cache_commit(&group_key, commit_b64.clone());
    send_commit_frame(ws_cmd_tx, server_id, channel_id, commit_b64, epoch);
}

/// The room broadcast of one commit, uncached: for a committer relaying a member's
/// commit before it merges (it caches after).
pub(crate) fn send_commit_frame(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    server_id: &str,
    channel_id: Option<String>,
    commit_b64: String,
    epoch: Option<u64>,
) {
    let data = serde_json::to_vec(&HavenMessage::MlsCommit {
        server_id: server_id.to_string(),
        commit: commit_b64,
        channel_id,
        epoch,
    })
    .unwrap_or_default();
    let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendToRoom {
        room_code: server_id.to_string(),
        data,
    });
}

/// Outcome of applying one MlsCommit frame (broadcast or catch-up replay).
pub(crate) enum CommitApplyOutcome {
    /// Processed and merged (epoch advanced, `MlsEpochChanged` emitted) — or
    /// merged-then-evicted with no recovery owed (a kick or a ban).
    Applied,
    /// Processed and merged, and the commit removed OUR OWN leaf while we are
    /// still a member: a repair. The group is dropped and the caller arms the
    /// Welcome grace, already elapsed unless `welcome_due` (the commit re-added us
    /// with a KeyPackage we hold, so its Welcome can be opened).
    Evicted { welcome_due: bool },
    /// Skipped: we're already at/past the frame's epoch.
    Skipped,
    /// We don't hold this group — nothing to do.
    NoGroup,
    /// Kept for a retry: our CRDT view may be behind the committer's.
    Held,
    /// Breaks a rule outright; discarded.
    Refused,
    /// Did not process. The group stays as it was and an epoch probe asks whether
    /// we are behind: anyone can send a frame that fails.
    Failed,
    /// Processed before and never merged (held past its bound, dropped at the held
    /// cap, held when the app closed, or refused): its key is spent, so it can never
    /// apply. Probed as for `Failed`. From our catch-up responder it asks a repair,
    /// throttled to one a minute: a refusal's repair heals a group that only lagged
    /// our view, and its Welcome is refused where the refused leaf is still in it.
    Spent,
}

/// How long an evicted device waits for the repair's Welcome before asking for a
/// leaf itself. The removal can reach it a moment before the Welcome that puts it
/// back, and asking then mints a KeyPackage the next tick turns into another
/// repair. Two batch intervals plus slack.
pub(crate) const MLS_WELCOME_GRACE: std::time::Duration = std::time::Duration::from_secs(6);

/// When the Welcome grace after an eviction starts: now, or already over when no
/// Welcome we could open is coming.
pub(crate) fn welcome_grace_start(welcome_due: bool) -> std::time::Instant {
    let now = std::time::Instant::now();
    // Not `Since::LongAgo`: `asked_for_leaf` reads a grace entry inside ASKED_WINDOW as "recently asked".
    if welcome_due { now } else { super::types::earlier_by(now, MLS_WELCOME_GRACE) }
}

/// The server's owner master, by its role in our CRDT.
fn crdt_owner(state: &crate::crdt::server_state::ServerState) -> Option<&String> {
    state.members.keys().find(|m| {
        state.roles.get(*m).is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
    })
}

/// A skipped commit frame (broadcast or catch-up) into `epoch` that is not the commit we
/// merged there: the owner's copy forked from ours ([`probe_silent_owners`] keeps probing
/// an owner that sent one into the epoch we still hold).
/// Only a device our copy certifies as the owner's may set the one fork slot: any room
/// device can send a skipped frame, and the owner is the only master ever probed for it.
pub(crate) fn note_fork_on_skip(
    mls: &MlsManager,
    state: Option<&crate::crdt::server_state::ServerState>,
    group_key: &str,
    epoch: u64,
    commit_b64: &str,
    frame_sender: &str,
) {
    let Some(owner) = state.and_then(crdt_owner) else { return };
    let owners_leaf = mls.group_leaves(group_key).iter().any(|l| l.bound().is_some_and(|b| b.device == frame_sender && b.master == *owner));
    if !owners_leaf {
        return;
    }
    let ours = mls.cached_commits_after(group_key, epoch.saturating_sub(1), epoch).and_then(|c| c.into_iter().find(|(e, _)| *e == epoch));
    if ours.is_some_and(|(_, c)| c != commit_b64) {
        mls.lead.note_fork(group_key, epoch, owner);
    }
}

/// Apply one MlsCommit frame. Shared by the `MlsCommit` broadcast arm and the
/// `MlsCommitCatchup` replay loop so both get identical validation and recovery
/// BY CONSTRUCTION. `frame_sender` is the device the relay says sent the frame.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_mls_commit_frame(
    mls_mgr: &mut MlsManager,
    crypto_store: &CryptoStore,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    // g13-s1a: the CRDT sync ask a held commit sends goes through the shared builder.
    crdt_resync: &mut super::crdt_resync::CrdtResync,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    frame_sender: &str,
    server_id: &str,
    commit_b64: &str,
    channel_id: &Option<String>,
    wire_epoch: Option<u64>,
) -> CommitApplyOutcome {
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };

    // We may receive a Commit for a subgroup we're not part of (we don't
    // qualify for the channel) — ignore it rather than self-drop.
    if !mls_mgr.has_group(&group_key) {
        hollow_log!("[HOLLOW-MLS] Ignoring Commit for group we don't hold: {group_key}");
        return CommitApplyOutcome::NoGroup;
    }
    // Epoch guard: commits arrive as a room broadcast, so they also reach fresh
    // joiners already at the post-commit epoch and duplicate deliveries.
    let already_applied = wire_epoch
        .is_some_and(|we| mls_mgr.epoch(&group_key).is_ok_and(|own| own >= we));
    if already_applied {
        let we = wire_epoch.unwrap_or(0);
        hollow_log!("[HOLLOW-MLS] Skipping commit for {group_key} at epoch {we} — already at/past it");
        note_fork_on_skip(mls_mgr, server_states.get(server_id), &group_key, we, commit_b64, frame_sender);
        return CommitApplyOutcome::Skipped;
    }
    let commit_bytes = match base64::engine::general_purpose::STANDARD.decode(commit_b64) {
        Ok(b) => b,
        Err(e) => {
            hollow_log!("[HOLLOW-MLS] Base64 decode Commit failed: {e}");
            return CommitApplyOutcome::Failed;
        }
    };

    let meeting_host = mls_mgr.pinned_committer(&group_key).map(str::to_string);
    let mut committer = None;
    let judged = mls_mgr.process_commit_judged(&group_key, &commit_bytes, |facts| {
        committer = facts.committer.as_ref().and_then(crate::crypto::LeafView::bound).cloned();
        super::mls_authority::judge_commit(
            server_states, server_id, channel_id.as_deref(), meeting_host.as_deref(), facts,
        )
    });
    match judged {
        // The merge fed the catch-up ring at the epoch it produced, never at `wire_epoch`.
        Ok(crate::crypto::Verdict::Accept) => {
            after_commit_merged(
                mls_mgr, crypto_store, server_states, mls_bootstrap_requested, event_tx,
                local_peer_str, server_id, &group_key, channel_id,
            ).await
        }
        Ok(crate::crypto::Verdict::Hold(reason)) => {
            // Processing spent the commit's key, so persist the ratchet as for any receive.
            persist_mls_state(mls_mgr, crypto_store);
            hollow_log!("[HOLLOW-MLS] Holding commit for {group_key} from {frame_sender}: {reason}");
            // The committer's view is ahead of ours: pull its ops so the batch tick's
            // retry can pass.
            let state = server_states.get(server_id);
            if let (Some(state), Some((partner, _))) = (state, mls_sync_partner(state, committer.as_ref(), Some(frame_sender))) {
                // No epoch hint, we already hold its commit. (g13-s1a: the shared sync ask.)
                let ask = crdt_resync.sync_ask(state, partner, None, None);
                super::olm_lane::carry(ws_cmd_tx, partner, None, &ask, super::olm_lane::NoSession::Queue);
            }
            CommitApplyOutcome::Held
        }
        Ok(crate::crypto::Verdict::Refuse(reason)) => {
            persist_mls_state(mls_mgr, crypto_store);
            hollow_log!("[HOLLOW-SECURITY] REFUSED commit for {group_key} from {frame_sender}: {reason}");
            CommitApplyOutcome::Refused
        }
        Err(e) => {
            hollow_log!("[HOLLOW-MLS] Failed to process commit for {group_key} from {frame_sender}: {e}");
            if let Some(state) = server_states.get(server_id) {
                send_epoch_probe(
                    mls_mgr, ws_cmd_tx, ws_room_peers, state, server_id,
                    channel_id.as_deref(), local_peer_str, epoch_hint_cooldown,
                );
            }
            match e {
                crate::crypto::CommitError::Spent => CommitApplyOutcome::Spent,
                crate::crypto::CommitError::Other(_) => CommitApplyOutcome::Failed,
            }
        }
    }
}

/// Everything owed after a received commit merged: persist, and either handle our
/// own eviction or emit the new epoch's SFrame key.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn after_commit_merged(
    mls_mgr: &mut MlsManager,
    crypto_store: &CryptoStore,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    server_id: &str,
    group_key: &str,
    channel_id: &Option<String>,
) -> CommitApplyOutcome {
    persist_mls_state(mls_mgr, crypto_store);
    hollow_log!("[HOLLOW-MLS] Processed commit for {group_key}");

    // EVICTION CHECK: a commit that removed OUR OWN leaf merges cleanly but leaves
    // the group INACTIVE, so export and encrypt fail forever while has_group stays
    // true, silently wedging SFrame. Still a CRDT member means a repair, so drop the
    // dead group and let the Welcome re-key us.
    if !mls_mgr.is_active(group_key) {
        hollow_log!("[HOLLOW-MLS] Commit EVICTED us from {group_key} — dropping inactive group");
        let welcome_due = mls_mgr.take_eviction_welcome(group_key);
        mls_mgr.remove_group(group_key);
        persist_mls_state(mls_mgr, crypto_store);
        let still_member = server_states.get(server_id).is_some_and(|s| {
            s.members.keys().any(|m| super::resolver::same_identity(m, local_peer_str))
        });
        if !still_member {
            // A kick or a ban. There is no Welcome coming and we are not
            // entitled to one; the dropped group is the whole response.
            return CommitApplyOutcome::Applied;
        }
        if !welcome_due {
            // Re-added with a KeyPackage we no longer hold (or not re-added): no
            // Welcome we can open is coming, so the next tick asks at once.
            hollow_log!("[HOLLOW-MLS] Commit evicted us from {group_key} with no Welcome we can open; asking again");
            return CommitApplyOutcome::Evicted { welcome_due };
        }
        // A repair. Its Welcome is on its way, so asking for a leaf here answers a
        // question already being answered and restarts the loop. Stamp the throttle
        // WITHOUT sending, which alone silences the opportunistic sends.
        mls_bootstrap_requested.insert(group_key.to_string(), std::time::Instant::now());
        hollow_log!(
            "[HOLLOW-MLS] Commit evicted us from {group_key}; holding {}s for a Welcome before re-bootstrapping",
            MLS_WELCOME_GRACE.as_secs(),
        );
        return CommitApplyOutcome::Evicted { welcome_due };
    }

    // Emit epoch change for SFrame key rotation. For a subgroup
    // (restricted voice channel), route it to that channel's cryptor.
    if let Ok(sframe_key) = mls_mgr.export_secret(group_key, "sframe", b"", 32) {
        let epoch = mls_mgr.epoch(group_key).unwrap_or(0);
        let _ = event_tx.send(NetworkEvent::MlsEpochChanged {
            server_id: server_id.to_string(), epoch, sframe_key,
            channel_id: channel_id.clone(),
        }).await;
    }
    CommitApplyOutcome::Applied
}

/// Ask a repair wherever our own leaf is unbound (from before leaves were bound): a
/// fresh KeyPackage to the group authority, whose remove + re-add replaces it, or, as
/// the authority, to our catch-up responder (to a sibling of ours when a lower device
/// of ours commits). Throttled per group by the bootstrap stamp, which also makes the
/// repair's Welcome asked-for.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_unbound_leaves(
    mls_mgr: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    local_peer_str: &str,
    local_device: &str,
) {
    for group_key in mls_mgr.unbound_own_groups() {
        if mls_bootstrap_requested
            .get(&group_key)
            .is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT)
        {
            continue;
        }
        let (server_id, channel_id) = crate::crypto::split_group_key(&group_key);
        let Some(state) = server_states.get(&server_id) else { continue };
        let lead = responder_view(mls_mgr, state, &server_id, channel_id.as_deref());
        let authority = group_authority(state, channel_id.as_deref(), local_peer_str, ws_room_peers, &lead);
        let we_are_authority =
            authority.as_deref().is_some_and(|a| super::resolver::same_identity(a, local_peer_str));
        // A device that asked its sibling once and is still unbound asks the responder.
        let we_act = mls_bootstrap_requested.contains_key(&group_key)
            || we_commit_for_our_identity(mls_mgr, &group_key, local_peer_str, local_device, ws_room_peers, &[]);
        let target = if !we_are_authority {
            authority
        } else if we_act {
            epoch_catchup_responder(state, channel_id.as_deref(), local_peer_str, ws_room_peers, local_peer_str, &lead)
        } else {
            Some(local_peer_str.to_string())
        };
        let Some(target) = target else { continue };
        let Ok(kp_bytes) = mint_group_key_package(mls_mgr, crypto_store, &group_key, false) else { continue };
        let msg = HavenMessage::MlsKeyPackage {
            server_id: server_id.clone(),
            key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
            channel_id: channel_id.clone(),
        };
        if carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, &target, &msg) > 0 {
            mls_mgr.lead.note_repair_invite(&group_key, &target);
            mls_bootstrap_requested.insert(group_key.clone(), std::time::Instant::now());
            hollow_log!("[HOLLOW-MLS] Asked {target} to repair our unbound leaf in {group_key}");
        }
    }
    ask_repair_of_stale_leaves(mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers, server_states, mls_bootstrap_requested, local_peer_str, local_device);
}

/// Per group, the masters we already asked this run to repair our leaf from before the
/// tally, in the order asked.
static STALE_ASKED: std::sync::Mutex<std::collections::BTreeMap<String, Vec<String>>> = std::sync::Mutex::new(std::collections::BTreeMap::new());

/// Where our next stale-leaf repair ask goes: the group's authority first, then every
/// other online member by standing, each once per run, so an authority that cannot hear a
/// carried KeyPackage (a 0.12.2 device) never ends the asking. `None` once all were asked.
fn next_stale_ask_target(authority: Option<String>, by_standing: Vec<String>, asked: &[String]) -> Option<String> {
    let order: Vec<String> = authority.iter().cloned().chain(by_standing.into_iter().filter(|m| Some(m) != authority.as_ref())).collect();
    super::standing::next_walk_target(&order, asked).and_then(|(target, restart)| (!restart).then_some(target))
}

/// Ask a member to repair our bound leaf that predates the tally into one that declares
/// it, so every leaf of the group carries a tally the rate cap can judge. The
/// group's authority first; with no Welcome within the bootstrap timeout, the next member
/// by standing, each once per run. As the authority we refresh it ourselves (the turn tick).
#[allow(clippy::too_many_arguments)]
fn ask_repair_of_stale_leaves(
    mls_mgr: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    local_peer_str: &str,
    local_device: &str,
) {
    if super::standing::knobs::on(super::standing::knobs::Knob::OldLeaf, local_device) {
        return;
    }
    for group_key in mls_mgr.group_ids() {
        let stale = mls_mgr
            .leaf_records(&group_key)
            .iter()
            .any(|r| r.identity.as_ref().is_some_and(|i| i.device == local_device) && !r.declares);
        let (server_id, channel_id) = crate::crypto::split_group_key(&group_key);
        let Some(state) = server_states.get(&server_id) else { continue };
        if !stale
            || super::conference::is_conference_sid(&server_id)
            || state.anchor() == crate::crdt::server_state::Anchor::Legacy
            || mls_bootstrap_requested.get(&group_key).is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT)
        {
            continue;
        }
        let asked_key = format!("{local_device}|{group_key}");
        let asked = STALE_ASKED.lock().map(|a| a.get(&asked_key).cloned().unwrap_or_default()).unwrap_or_default();
        let lead = responder_view(mls_mgr, state, &server_id, channel_id.as_deref());
        let authority = group_authority(state, channel_id.as_deref(), local_peer_str, ws_room_peers, &lead);
        // As the authority we refresh our own leaf; nobody else is asked.
        if authority.as_deref().is_some_and(|a| super::resolver::same_identity(a, local_peer_str)) {
            continue;
        }
        let holders: Vec<String> = mls_mgr.group_leaves(&group_key).iter().filter_map(|l| l.bound().map(|b| b.master.clone())).collect();
        let by_standing = super::standing::walk_order(state, local_peer_str, ws_room_peers)
            .into_iter()
            .filter(|m| !lead.excludes(m) && holders.iter().any(|h| h == m))
            .collect();
        let Some(target) = next_stale_ask_target(authority, by_standing, &asked) else { continue };
        if key_package_devices(ws_room_peers, &target, Some(&server_id)).is_empty() {
            continue;
        }
        let Ok(kp_bytes) = mint_group_key_package(mls_mgr, crypto_store, &group_key, false) else { continue };
        let msg = HavenMessage::MlsKeyPackage {
            server_id: server_id.clone(),
            key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
            channel_id: channel_id.clone(),
        };
        if carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, &target, &msg) > 0 {
            mls_mgr.lead.note_repair_invite(&group_key, &target);
            mls_bootstrap_requested.insert(group_key.clone(), std::time::Instant::now());
            if let Ok(mut a) = STALE_ASKED.lock() {
                a.entry(asked_key).or_default().push(target.clone());
            }
            hollow_log!("[HOLLOW-MLS] Asked {target} to repair our leaf from before the tally in {group_key}");
        }
    }
}

/// Ask for a repair of our leaf in `group_key`: a fresh KeyPackage to the member our
/// own election names to answer our catch-up, whose remove + re-add carries us to the
/// current epoch in one Welcome. Stamps the bootstrap throttle, which makes that
/// Welcome asked-for; false when nobody was reached or the throttle still runs.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_leaf_repair(
    mls_mgr: &MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    state: &crate::crdt::server_state::ServerState,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    group_key: &str,
    local_peer_str: &str,
) -> bool {
    if mls_bootstrap_requested.get(group_key).is_some_and(|t| t.elapsed() < super::swarm::MLS_BOOTSTRAP_TIMEOUT) {
        return false;
    }
    let (server_id, channel_id) = crate::crypto::split_group_key(group_key);
    // Checked before minting: an ask that cannot be sent would mint again on every tick.
    let entitled = !super::conference::is_conference_sid(&server_id)
        && state.members.contains_key(local_peer_str)
        && !state.is_banned(local_peer_str)
        && channel_id.as_deref().is_none_or(|cid| state.can_see_channel(local_peer_str, cid));
    if !entitled || mls_mgr.welcome_waits(group_key) {
        return false;
    }
    let lead = responder_view(mls_mgr, state, &server_id, channel_id.as_deref());
    let Some(target) = epoch_catchup_responder(state, channel_id.as_deref(), local_peer_str, ws_room_peers, local_peer_str, &lead) else {
        return false;
    };
    if preferred_online_device(ws_room_peers, &target).is_none() {
        return false;
    }
    let Ok(kp_bytes) = mint_group_key_package(mls_mgr, crypto_store, group_key, false) else { return false };
    let msg = HavenMessage::MlsKeyPackage {
        server_id,
        key_package: base64::engine::general_purpose::STANDARD.encode(&kp_bytes),
        channel_id,
    };
    if carry_key_package_to_identity(ws_cmd_tx, ws_room_peers, &target, &msg) == 0 {
        return false;
    }
    mls_mgr.lead.note_repair_invite(group_key, &target);
    mls_bootstrap_requested.insert(group_key.to_string(), std::time::Instant::now());
    hollow_log!("[HOLLOW-MLS] Asked {target} to repair our leaf in {group_key}");
    true
}

/// After a catch-up frame at our next epoch came back [`CommitApplyOutcome::Spent`]:
/// the group moved past a commit we processed and never merged, which no catch-up can
/// ever bring, so ask one repair of our leaf. It needs nothing kept in RAM, so it holds
/// after a restart and once the kept facts have lapsed. It counts only from the member
/// our own election names to answer our catch-up (the one the repair asks, who may ask
/// for our KeyPackage anyway), and never while a held commit of ours may still merge.
/// The repair's Welcome is judged as any other.
#[allow(clippy::too_many_arguments)]
pub(crate) fn repair_after_spent_catchup(
    mls_mgr: &mut MlsManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    mls_bootstrap_requested: &mut HashMap<String, std::time::Instant>,
    server_id: &str,
    channel_id: Option<&str>,
    frame_sender: &str,
    local_peer_str: &str,
) -> bool {
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    let Some(state) = server_states.get(server_id) else { return false };
    if mls_mgr.holds_commit(&group_key) {
        return false;
    }
    let lead = responder_view(mls_mgr, state, server_id, channel_id);
    let responder = epoch_catchup_responder(state, channel_id, local_peer_str, ws_room_peers, local_peer_str, &lead);
    if !responder.is_some_and(|r| super::resolver::same_identity(&r, frame_sender)) {
        hollow_log!("[HOLLOW-MLS] A spent commit for {group_key} came from {frame_sender}, not our catch-up responder; no repair");
        return false;
    }
    if !ask_leaf_repair(
        mls_mgr, crypto_store, ws_cmd_tx, ws_room_peers, state, mls_bootstrap_requested, &group_key, local_peer_str,
    ) {
        return false;
    }
    hollow_log!("[HOLLOW-MLS] {group_key} moved past a commit we spent unmerged; asked for a repair");
    mls_mgr.clear_lapsed(&group_key);
    true
}

/// Per-(group, peer) cooldown for epoch-hint service and self-probes — bounds
/// hint-triggered work against floods and request loops.
pub(crate) const EPOCH_HINT_COOLDOWN: std::time::Duration = std::time::Duration::from_secs(10);

/// Whether `master` is the server's anchored owner (design E: fixed, never a role
/// some op could hand out), the one master the epoch-rate rule exempts.
pub(crate) fn is_anchor_owner(state: &crate::crdt::server_state::ServerState, master: &str) -> bool {
    state.anchor_owner().as_deref() == Some(master)
}

pub(crate) use super::standing::Rule;

/// What a replica's elections of a group's responder read besides presence: the rule,
/// the masters the tree shows unfit, and the silent responders we skip.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lead {
    pub unfit: std::collections::HashSet<String>,
    pub rule: Rule,
    pub skipped: std::collections::HashSet<String>,
}

impl Lead {
    fn excludes(&self, master: &str) -> bool {
        self.unfit.contains(master) || self.skipped.contains(master)
    }
}

/// The [`Lead`] for answering a group: masters our copy shows unfit to answer for it
/// (catch-up, repairs) at their cap (in a Legacy server also those whose every leaf
/// lacks the tally), and under standing the responder we found silent.
pub(crate) fn responder_view(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: Option<&str>,
) -> Lead {
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    let rule = super::standing::rule(mls, state, &group_key);
    let skipped = if rule.on() { mls.lead.skipped(&group_key) } else { Default::default() };
    let duty = if rule.on() && !super::standing::knobs::old_014(mls) { crate::crypto::mls_rate::Duty::Answer } else { crate::crypto::mls_rate::Duty::AnswerLegacy };
    Lead { unfit: mls.unfit_masters(&group_key, duty, |m| is_anchor_owner(state, m)), rule, skipped }
}

/// `elected` unless the tree shows it unfit to commit, then the first fit online
/// master (the lowest, or by standing under it; we always count as online, so our own
/// election never names us unfit); with nobody fit, `elected` stands.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fit_coordinator(
    elected: Option<String>,
    members: &[String],
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    unfit: &std::collections::HashSet<String>,
    state: &crate::crdt::server_state::ServerState,
    rule: &Rule,
) -> Option<String> {
    let elected = elected?;
    if !unfit.iter().any(|m| super::resolver::same_identity(m, &elected)) {
        return Some(elected);
    }
    let fit = online_master_identities(members, local_peer, ws_room_peers)
        .into_iter()
        .filter(|m| !unfit.iter().any(|u| super::resolver::same_identity(u, m)));
    if rule.on() {
        super::standing::first_by_standing(state, fit.filter(|m| rule.admits(m, local_peer, ws_room_peers))).or(Some(elected))
    } else {
        fit.into_iter().next().or(Some(elected))
    }
}

/// Masters our copy of the group shows unfit to commit for it: at their cap.
pub(crate) fn unfit_committers(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    group_key: &str,
) -> std::collections::HashSet<String> {
    mls.unfit_masters(group_key, crate::crypto::mls_rate::Duty::Commit, |m| is_anchor_owner(state, m))
}

/// The authority for an MLS group key: the subgroup coordinator for a restricted
/// channel; for the server-wide group the OWNER when online-or-us, else the
/// lowest online master so epoch catch-up still has a live responder. May return
/// US, so callers same_identity-check for the am-I-authority decision.
fn group_authority(
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    lead: &Lead,
) -> Option<String> {
    match channel_id {
        Some(cid) => elect_subgroup_coordinator(state, cid, local_peer, ws_room_peers, &lead.rule).filter(|c| !lead.excludes(c)),
        None => {
            let owner = state.members.keys().find(|m| {
                state.roles.get(*m)
                    .map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner)
                    .unwrap_or(false)
            });
            if let Some(owner) = owner
                && (owner.as_str() == local_peer || peer_is_reachable(ws_room_peers, owner))
                && lead.rule.admits(owner, local_peer, ws_room_peers)
            {
                return Some(owner.clone());
            }
            if lead.rule.on() {
                let candidates = state.members.keys().filter(|m| !lead.excludes(m)).cloned();
                return first_online_candidate(state, &lead.rule, candidates, local_peer, ws_room_peers);
            }
            let members: Vec<String> = state.members.keys().filter(|m| !lead.unfit.contains(*m)).cloned().collect();
            elect_coordinator(&members, local_peer, ws_room_peers).filter(|c| !lead.unfit.contains(c))
        }
    }
}

/// H1b: whether a device holding no copy of the group answers `requester`'s KeyPackage
/// request (a KeyPackage is what a Welcome into the requester's own group needs). A
/// Legacy server keeps the old rule, anyone; otherwise the server group only from the
/// owner or a master at or above our walk target by standing, a subgroup only from those
/// its election names (the owner, its coordinator, our responder there).
pub(crate) fn leafless_may_answer_request(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    requester: &str,
) -> bool {
    if state.anchor() == crate::crdt::server_state::Anchor::Legacy {
        return true;
    }
    match channel_id {
        None => {
            // A member's Welcome before our settling would seat a leaf our view drops.
            if leaf_ask_waits_for_settling(state, local_peer) {
                return false;
            }
            mls.lead.settle_walk(server_id, super::standing::membership_span(state, local_peer));
            let target = mls
                .lead
                .walk_target(server_id)
                .or_else(|| leaf_ask_target(mls, state, server_id, local_peer, ws_room_peers).map(|(t, _)| t));
            super::standing::leafless_may_answer(state, requester, target.as_deref())
        }
        // A subgroup's Welcome before our settling seats members our view drops just the same.
        Some(_) if leaf_ask_waits_for_settling(state, local_peer) => false,
        Some(cid) => {
            let lead = responder_view(mls, state, server_id, Some(cid));
            may_repair_our_leaf(state, Some(cid), local_peer, ws_room_peers, requester, &lead)
        }
    }
}

/// Whether `requester` may repair our leaf in a group we hold: the owner, the member
/// our own election names to answer our catch-up, or the subgroup's coordinator. A
/// KeyPackage handed to anyone else could Welcome us into a group of their making.
pub(crate) fn may_repair_our_leaf(
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    requester: &str,
    lead: &Lead,
) -> bool {
    let is_owner = state.roles.get(requester)
        .is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner);
    // A Legacy view of a tree that would be on cannot rank leaders until the owner's
    // checkpoint rebases it, so only the owner repairs it meanwhile.
    if !lead.rule.may_lead() {
        return is_owner;
    }
    let named = |elected: Option<String>| elected.is_some_and(|e| super::resolver::same_identity(&e, requester));
    is_owner
        || named(epoch_catchup_responder(state, channel_id, local_peer, ws_room_peers, local_peer, lead))
        || channel_id.is_some_and(|cid| {
            named(elect_subgroup_coordinator(state, cid, local_peer, ws_room_peers, &lead.rule).filter(|c| !lead.excludes(c)))
        })
}

/// [`may_repair_our_leaf`] for a leaf we hold, the KeyPackage request gate (HOL-SEC-209):
/// the owner and the subgroup's coordinator as before, our catch-up responder only
/// within `ASKED_WINDOW` after this device invited it ([`LeadBook::note_repair_invite`])
/// and, when the request states the requester's copy (`view`, every 0.15 requester), only
/// where that copy says ours needs the repair ([`stated_copy_needs_our_repair`]). Unasked,
/// the leader's responder would take its KeyPackage and Welcome it into a copy of its own
/// making, which the fork rule then keeps for everyone.
///
/// [`LeadBook::note_repair_invite`]: super::standing::LeadBook::note_repair_invite
#[allow(clippy::too_many_arguments)]
pub(crate) fn may_repair_held_leaf(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    requester: &str,
    lead: &Lead,
    view: Option<&EpochView>,
) -> bool {
    if !may_repair_our_leaf(state, channel_id, local_peer, ws_room_peers, requester, lead) {
        return false;
    }
    if super::standing::knobs::old_014(mls) {
        return true;
    }
    let is_owner = state.roles.get(requester).is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner);
    let coordinator = lead.rule.may_lead()
        && channel_id.is_some_and(|cid| {
            elect_subgroup_coordinator(state, cid, local_peer, ws_room_peers, &lead.rule)
                .filter(|c| !lead.excludes(c))
                .is_some_and(|c| super::resolver::same_identity(&c, requester))
        });
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(&state.server_id, cid),
        None => state.server_id.clone(),
    };
    if is_owner || coordinator {
        return true;
    }
    mls.lead.repair_invited(&group_key, requester)
        && view.is_none_or(|v| stated_copy_needs_our_repair(mls, state, channel_id, local_peer, ws_room_peers, &lead.rule, v))
}

/// Whether a requester's stated copy of the group says ours needs its repair, as its
/// `handle_epoch_hint` would have judged our probe: it holds a later epoch, or one where
/// ours, as we had it then, differs and the fork rule keeps theirs. The copy that stays
/// can be behind ours when our side moved on after the fork; an epoch we no longer
/// remember proves nothing. A later epoch cannot be checked, so claiming one gets the
/// window rule.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stated_copy_needs_our_repair(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    rule: &Rule,
    view: &EpochView,
) -> bool {
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(&state.server_id, cid),
        None => state.server_id.clone(),
    };
    let Ok(ours) = mls.epoch(&group_key) else { return false };
    if view.epoch > ours {
        return true;
    }
    let Some(digest) = mls.epoch_auth_digest_at(&group_key, view.epoch) else { return false };
    view.epoch_auth != digest && !our_fork_stays(state, channel_id, local_peer, &mls.credential_identity(), ws_room_peers, rule, view.standing)
}

/// Of two copies of a group at one epoch, whether ours stays: across the gate flip the ON
/// side's, else the one the authority's acting device holds ([`is_authoritys_acting_device`]
/// seen from our side, where that device is this one).
fn our_fork_stays(
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    local_device: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    rule: &Rule,
    their_standing: bool,
) -> bool {
    if rule.on() != their_standing {
        return rule.on();
    }
    let authority = group_authority(state, channel_id, local_peer, ws_room_peers, &Lead { rule: rule.clone(), ..Default::default() });
    authority.is_some_and(|a| super::resolver::same_identity(&a, local_peer))
        && online_devices_for(ws_room_peers, local_peer)
            .iter()
            .filter(|d| d.as_str() != local_device && super::resolver::is_device_of(d, local_peer) && !super::resolver::is_revoked(d))
            .all(|d| d.as_str() > local_device)
}

/// Our copy of `group_key` as a KeyPackage request states it; `None` without a copy, or
/// on a device standing in for 0.14 in tests.
pub(crate) fn our_epoch_view(mls: &MlsManager, state: &crate::crdt::server_state::ServerState, group_key: &str) -> Option<EpochView> {
    if super::standing::knobs::old_014(mls) {
        return None;
    }
    Some(EpochView {
        epoch: mls.epoch(group_key).ok()?,
        epoch_auth: mls.epoch_auth_digest(group_key)?,
        standing: super::standing::rule(mls, state, group_key).on(),
    })
}

/// A request for `channel_id`'s group KeyPackage (the server group for `None`), stating
/// our copy of it.
pub(crate) fn key_package_request(
    mls: &MlsManager,
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: Option<&str>,
) -> HavenMessage {
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    HavenMessage::MlsKeyPackageRequest {
        server_id: server_id.to_string(),
        channel_id: channel_id.map(str::to_string),
        view: our_epoch_view(mls, state, &group_key),
    }
}

/// A carried `SyncRequest` with an epoch hint is on its way to `device`: the hint
/// invites its master's repair of our server-group leaf (HOL-SEC-209).
pub(crate) fn note_carried_epoch_hint(mls: &MlsManager, device: &str, json: &str) {
    if let Some(server_id) = carried_epoch_hint(json) {
        note_epoch_hint(mls, device, &server_id);
    }
}

/// [`note_carried_epoch_hint`] for an ask already known to carry a hint for `server_id`.
pub(crate) fn note_epoch_hint(mls: &MlsManager, device: &str, server_id: &str) {
    mls.lead.note_repair_invite(server_id, &super::resolver::resolve(device));
}

/// The server a carried envelope's epoch hint names, when it is a `SyncRequest` with one.
pub(crate) fn carried_epoch_hint(json: &str) -> Option<String> {
    if !json.contains("\"mls_epoch\":") {
        return None;
    }
    match serde_json::from_str::<MessageEnvelope>(json).ok()? {
        MessageEnvelope::Carried { msg, .. } => match *msg {
            HavenMessage::SyncRequest { server_id, mls_epoch: Some(_), .. } => Some(server_id),
            _ => None,
        },
        _ => None,
    }
}

/// Who answers an epoch catch-up for a group, given that `behind` is the peer
/// that needs one.
///
/// Normally [`group_authority`], but the authority CANNOT SERVE ITSELF, and for
/// the server group the authority is the owner: an owner that came back stale
/// deadlocked, its own probe bailing ("our epoch defines the group") while the
/// member holding the newer epoch refused to serve ("not the authority").
///
/// Excluding the peer that is behind fixes it symmetrically: asker and answerer
/// run the SAME election and land on one responder. Owner preference stays on
/// the COMMITTER (`feedback_owner_coordinator_mls_recovery`).
fn epoch_catchup_responder(
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    behind: &str,
    lead: &Lead,
) -> Option<String> {
    let authority = group_authority(state, channel_id, local_peer, ws_room_peers, lead);
    if let Some(a) = &authority
        && !super::resolver::same_identity(a, behind)
    {
        return authority;
    }
    // The authority IS the peer that is behind. Deterministic fallback: the lowest
    // online master among the rest (subgroup: among those who qualify), or the first by
    // standing among the rest holding a leaf.
    let candidates: Vec<String> = state
        .members
        .keys()
        .filter(|m| !super::resolver::same_identity(m, behind) && !lead.unfit.contains(*m))
        .filter(|m| match channel_id {
            Some(cid) => state.can_see_channel(m, cid),
            None => true,
        })
        .cloned()
        .collect();
    if lead.rule.on() {
        let candidates = candidates.into_iter().filter(|m| !lead.skipped.contains(m));
        return first_online_candidate(state, &lead.rule, candidates, local_peer, ws_room_peers);
    }
    // We always count as online, so when WE are the one behind the answer is the
    // lowest of the rest, never nobody because we sort first.
    online_master_identities(&candidates, local_peer, ws_room_peers)
        .into_iter()
        .find(|c| !super::resolver::same_identity(c, behind))
}

/// Commits per `MlsCommitCatchup` frame.
const CATCHUP_FRAME_COMMITS: usize = 4;

/// React to a peer's MLS epoch hint (`SyncRequest.mls_epoch` / `MlsEpochProbe`),
/// the detector for present-but-stale groups. They are otherwise invisible:
/// commits ride an unbuffered 0x03 broadcast, every other recovery trigger keys
/// on `has_group` or a missing leaf, and a voice-only channel has no ciphertext
/// to fail a decrypt.
///
///  * theirs < ours and WE are the responder: serve `MlsCommitCatchup` from the
///    commit cache, falling back to a repair when it cannot bridge.
///  * equal, but their epoch digest differs from ours: they hold a fork, repair.
///  * theirs > ours: probe the authority ourselves. Non-destructive BY DESIGN,
///    because an unauthenticated plaintext hint must never make us drop a group.
///  * otherwise, or no group / conference / non-member: no-op.
///
/// A repair only asks the member for a fresh KeyPackage; the removal of its old
/// leaf rides the same commit as the re-add, which receivers require.
#[allow(clippy::too_many_arguments)]
pub(crate) fn handle_epoch_hint(
    mls_mgr: &mut MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, crate::crdt::server_state::ServerState>,
    epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
    server_id: &str,
    channel_id: Option<&str>,
    their_epoch: u64,
    their_epoch_auth: Option<&str>,
    from_peer: &str,
    local_peer_str: &str,
    // True when this arrived as an `MlsEpochProbe` addressed to us, so we answer it
    // ourselves. Re-electing on a direct probe re-opens the deadlock from the other
    // side: the asker picks from ITS view, and a returning owner's CRDT is behind.
    direct_probe: bool,
    // The probe's `standing` bit: the prober's gate is on.
    their_standing: bool,
) {
    // Conferences re-emit only (heal rule): admission is Welcome-based, and a
    // conf group must never be dragged through hint-driven repair.
    if super::conference::is_conference_sid(server_id) {
        return;
    }
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    let Some(state) = server_states.get(server_id) else { return };
    if !mls_mgr.has_group(&group_key) {
        return; // group-less recovery is owned by the existing bootstrap paths
    }
    let Ok(own_epoch) = mls_mgr.epoch(&group_key) else { return };
    let from_master = super::resolver::resolve(from_peer);
    // Contact first: judged with the sender's silence still on, a silent owner's forked
    // echo names our own copy as the one that stays, and nothing repairs either fork.
    mls_mgr.lead.heard(&group_key, &from_master);
    let lead = responder_view(mls_mgr, state, server_id, channel_id);
    // A direct probe always gets one reply, even when we have nothing to serve or our
    // cooldown holds the costly answers back: only a missing reply counts as silence.
    let echo = |mls_mgr: &MlsManager, epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>| {
        if !direct_probe {
            return;
        }
        // Per prober DEVICE: each device of an identity runs its own silence clock, so a
        // sibling's echo leaves its own probe unanswered.
        let key = format!("{group_key}|{from_peer}|echo");
        if epoch_hint_cooldown.get(&key).is_some_and(|t| t.elapsed() < EPOCH_ECHO_GAP) {
            return;
        }
        epoch_hint_cooldown.insert(key, std::time::Instant::now());
        send_message_to_peer(
            ws_cmd_tx, ws_room_peers, from_peer,
            HavenMessage::MlsEpochProbe {
                server_id: server_id.to_string(),
                channel_id: channel_id.map(|c| c.to_string()),
                epoch: own_epoch,
                epoch_auth: mls_mgr.epoch_auth_digest(&group_key),
                answer: true,
                standing: lead.rule.on(),
            },
        );
    };

    // Membership gate: only members of this server get epoch SERVICE (during a
    // recovery, KEEP too: 8.8 class 3, R34-11).
    if !(state.members.keys().any(|m| super::resolver::same_identity(m, from_peer)) || state.keeps_peer(from_peer)) {
        hollow_log!("[HOLLOW-MLS] No epoch service for non-member {from_peer} for {group_key}");
        // A prober holding a bound leaf in our copy hears our echo all the same: it holds
        // this epoch's secrets already, and its silence clock must not count our copy out.
        if mls_mgr.group_leaves(&group_key).iter().any(|l| l.bound().is_some_and(|b| b.device == from_peer)) {
            echo(mls_mgr, epoch_hint_cooldown);
        }
        // ...but their hint may be the only evidence that WE are behind, and acting on
        // it costs one throttled probe to a peer we ALREADY trust. This is the
        // reconnect race: dropping it discarded the only heal trigger.
        if their_epoch > own_epoch {
            send_epoch_probe(
                mls_mgr, ws_cmd_tx, ws_room_peers, state,
                server_id, channel_id, local_peer_str, epoch_hint_cooldown,
            );
        }
        return;
    }

    // Our digest at THEIR epoch: a peer still at an epoch we passed can hold a fork of
    // it, and a catch-up from our cache could never apply there.
    let ours_then = if their_epoch <= own_epoch { mls_mgr.epoch_auth_digest_at(&group_key, their_epoch) } else { None };
    let forked = their_epoch_auth.is_some_and(|theirs| ours_then.as_deref().is_some_and(|ours| ours != theirs));
    if their_epoch < own_epoch || forked {
        // ONE responder, no room-wide echo, elected with the peer that is behind
        // excluded so a stale AUTHORITY still gets an answer. A direct probe skips it.
        let responder = epoch_catchup_responder(state, channel_id, local_peer_str, ws_room_peers, from_peer, &lead);
        if !direct_probe
            && !responder.as_deref().is_some_and(|r| super::resolver::same_identity(r, local_peer_str))
        {
            return;
        }
        // A Legacy view of a tree that would be on serves nothing.
        if !lead.rule.may_lead() {
            echo(mls_mgr, epoch_hint_cooldown);
            return;
        }
        // A hint without a digest cannot show a fork, so it must never hold back the
        // probe that can.
        let cd_key = match their_epoch_auth {
            Some(_) => format!("{group_key}|{from_master}"),
            None => format!("{group_key}|{from_master}|hint"),
        };
        if epoch_hint_cooldown.get(&cd_key).is_some_and(|t| t.elapsed() < EPOCH_HINT_COOLDOWN) {
            echo(mls_mgr, epoch_hint_cooldown);
            return;
        }
        epoch_hint_cooldown.insert(cd_key, std::time::Instant::now());

        let catchup = if forked { None } else { mls_mgr.cached_commits_after(&group_key, their_epoch, own_epoch) };
        match catchup {
            Some(commits) => {
                hollow_log!(
                    "[HOLLOW-MLS] Serving commit catch-up to {from_peer} for {group_key}: {} commit(s), epochs {}..={}",
                    commits.len(), their_epoch + 1, own_epoch
                );
                // A few commits per frame: a day of cadence in a big tree is megabytes.
                for chunk in commits.chunks(CATCHUP_FRAME_COMMITS) {
                    send_message_to_peer(
                        ws_cmd_tx, ws_room_peers, from_peer,
                        HavenMessage::MlsCommitCatchup {
                            server_id: server_id.to_string(),
                            channel_id: channel_id.map(|c| c.to_string()),
                            commits: chunk.to_vec(),
                        },
                    );
                }
            }
            None => {
                // Across the gate flip only OFF yields to ON: we cannot check an ON claim,
                // so an OFF replica never yields to one, and an ON replica repairs an OFF
                // prober onto its own fork.
                if forked && !lead.rule.on() && their_standing {
                    echo(mls_mgr, epoch_hint_cooldown);
                    return;
                }
                // Of two forks the one the authority's acting device holds stays, or two
                // sides would keep repairing each other onto their own.
                if forked
                    && lead.rule.on() == their_standing
                    && is_authoritys_acting_device(state, channel_id, local_peer_str, ws_room_peers, from_peer, &lead.rule)
                {
                    hollow_log!(
                        "[HOLLOW-MLS] {from_peer} holds the fork of {group_key} that stays (epoch {their_epoch}); asking it to repair ours"
                    );
                    // Stated at THEIR epoch, where the two forks differ, even when ours
                    // has moved on since.
                    send_message_to_peer(
                        ws_cmd_tx, ws_room_peers, from_peer,
                        HavenMessage::MlsEpochProbe {
                            server_id: server_id.to_string(),
                            channel_id: channel_id.map(|c| c.to_string()),
                            epoch: their_epoch,
                            epoch_auth: ours_then,
                            answer: false,
                            standing: lead.rule.on(),
                        },
                    );
                    mls_mgr.lead.note_repair_invite(&group_key, &from_master);
                    return;
                }
                // A fork, or the cache cannot bridge: repair them. Their fresh
                // KeyPackage replaces their leaf in one commit and its Welcome
                // carries them to our epoch.
                hollow_log!(
                    "[HOLLOW-MLS] Epoch hint from {from_peer} for {group_key} (theirs {their_epoch}, ours {own_epoch}, forked {forked}) — requesting a KeyPackage to repair"
                );
                send_message_to_peer(
                    ws_cmd_tx, ws_room_peers, from_peer,
                    key_package_request(mls_mgr, state, server_id, channel_id),
                );
            }
        }
    } else if their_epoch > own_epoch {
        send_epoch_probe(
            mls_mgr, ws_cmd_tx, ws_room_peers, state,
            server_id, channel_id, local_peer_str, epoch_hint_cooldown,
        );
        echo(mls_mgr, epoch_hint_cooldown);
    } else {
        echo(mls_mgr, epoch_hint_cooldown);
    }
}

/// The least spacing of our echoes to one prober in one group; an honest prober's own
/// throttle is [`EPOCH_HINT_COOLDOWN`].
const EPOCH_ECHO_GAP: std::time::Duration = std::time::Duration::from_secs(5);

/// Whether `device` is the [`acting_device`] of the group's authority, an identity
/// other than ours.
fn is_authoritys_acting_device(
    state: &crate::crdt::server_state::ServerState,
    channel_id: Option<&str>,
    local_peer: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    device: &str,
    rule: &Rule,
) -> bool {
    group_authority(state, channel_id, local_peer, ws_room_peers, &Lead { rule: rule.clone(), ..Default::default() })
        .filter(|a| !super::resolver::same_identity(a, local_peer))
        .and_then(|a| acting_device(&super::resolver::resolve(&a), ws_room_peers))
        .is_some_and(|d| d == device)
}

/// Probe the group authority with our current epoch ("am I behind?").
/// Fired at VC join, from SFrame heal step 2, and when a peer's hint says the
/// group moved past us. No-op when we ARE the authority, the authority is
/// unreachable, it's a conference, or the per-group cooldown is active; true when sent.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send_epoch_probe(
    mls_mgr: &MlsManager,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    state: &crate::crdt::server_state::ServerState,
    server_id: &str,
    channel_id: Option<&str>,
    local_peer_str: &str,
    epoch_hint_cooldown: &mut HashMap<String, std::time::Instant>,
) -> bool {
    if super::conference::is_conference_sid(server_id) {
        return false;
    }
    let group_key = match channel_id {
        Some(cid) => crate::crypto::subgroup_id(server_id, cid),
        None => server_id.to_string(),
    };
    let Ok(own_epoch) = mls_mgr.epoch(&group_key) else { return false };
    // WE would be the peer that is behind, so we are excluded from the election:
    // "we are the authority" says who COMMITS, never who holds the newest epoch,
    // and treating it as the latter left a returning owner with nobody to ask.
    let lead = responder_view(mls_mgr, state, server_id, channel_id);
    let Some(authority) =
        epoch_catchup_responder(state, channel_id, local_peer_str, ws_room_peers, local_peer_str, &lead)
    else {
        return false; // no other online member — nobody to ask
    };
    let cd_key = format!("{group_key}|probe");
    if epoch_hint_cooldown.get(&cd_key).is_some_and(|t| t.elapsed() < EPOCH_HINT_COOLDOWN) {
        return false;
    }
    epoch_hint_cooldown.insert(cd_key, std::time::Instant::now());
    let data = serde_json::to_vec(&HavenMessage::MlsEpochProbe {
        server_id: server_id.to_string(),
        channel_id: channel_id.map(|c| c.to_string()),
        epoch: own_epoch,
        epoch_auth: mls_mgr.epoch_auth_digest(&group_key),
        answer: false,
        standing: lead.rule.on(),
    }).unwrap_or_default();
    let sent = send_raw_to_identity(ws_cmd_tx, ws_room_peers, &authority, data);
    if sent > 0 {
        // Under standing every leaf holder echoes a probe, so only there does silence count.
        let probed = super::resolver::resolve(&authority);
        if state.current_owner().as_deref() == Some(probed.as_str()) {
            mls_mgr.lead.note_owner(&group_key, &probed);
        }
        mls_mgr.lead.note_probe(&group_key, &probed, lead.rule.on());
        mls_mgr.lead.note_repair_invite(&group_key, &probed);
        hollow_log!("[HOLLOW-MLS] Sent epoch probe (epoch {own_epoch}) to authority {authority} for {group_key}");
    }
    sent > 0
}

/// Send pre-serialized bytes to EVERY online device of an identity, returning
/// how many it reached.
///
/// Server members are keyed by MASTER, but no socket authenticates as the bare
/// master, so `send_raw_to_peer(master)` is silently dropped. A `member_id` that
/// is itself a live device id is reached directly.
pub(crate) fn send_raw_to_identity(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    member_id: &str,
    data: Vec<u8>,
) -> usize {
    let mut devices = online_devices_for(ws_room_peers, member_id);
    // online_devices_for excludes the bare master; if member_id is itself a live
    // device (no link known) include it directly.
    if devices.is_empty() && ws_room_for_peer(ws_room_peers, member_id).is_some() {
        devices.push(member_id.to_string());
    }
    let mut sent = 0;
    for dev in &devices {
        if let Some(room) = ws_room_for_peer(ws_room_peers, dev) {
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

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::{HashMap, HashSet};

    fn make_room_peers(rooms: &[(&str, &[&str])]) -> HashMap<String, HashSet<String>> {
        rooms.iter().map(|(room, peers)| {
            (room.to_string(), peers.iter().map(|p| p.to_string()).collect())
        }).collect()
    }

    #[test]
    fn our_own_device_is_reached_through_our_own_room_then_our_inbox() {
        use crate::identity::native_identity::NativeKeypair;
        let _g = super::super::resolver::test_lock();
        let master = NativeKeypair::from_secret_bytes(&[0xA7; 32]);
        let (m, sibling) = (master.peer_id(), NativeKeypair::from_secret_bytes(&[0xA8; 32]).peer_id());
        let stranger = NativeKeypair::from_secret_bytes(&[0xA9; 32]).peer_id();
        super::super::dm_room::register(&master);
        super::super::resolver::seed_self(&m, std::slice::from_ref(&sibling));
        let (own, inbox) = (super::super::roster_book::own_room(&m), format!("inbox:{m}"));
        let rooms = |extra: &[&str]| {
            let mut rooms: HashMap<String, HashSet<String>> =
                (0..40).map(|i| (format!("left-{i}"), HashSet::from([sibling.clone(), stranger.clone()]))).collect();
            for room in extra {
                rooms.insert(room.to_string(), HashSet::from([sibling.clone()]));
            }
            rooms
        };
        assert_eq!(ws_room_for_peer(&rooms(&[&inbox]), &sibling), Some(inbox.clone()));
        assert_eq!(ws_room_for_peer(&rooms(&[&inbox, &own]), &sibling), Some(own.clone()));
        assert!(ws_room_for_peer(&rooms(&[&inbox, &own]), &stranger).is_some_and(|r| r.starts_with("left-")));
        assert!(ws_room_for_peer(&rooms(&[]), &sibling).is_some_and(|r| r.starts_with("left-")), "no own room = any room");
    }

    /// Review M3: a master the tree shows unfit never repairs our leaf, even as the
    /// subgroup's elected coordinator.
    #[test]
    fn an_unfit_subgroup_coordinator_may_not_repair_our_leaf() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let mut state = ServerState::new("ur_srv".into(), "s".into(), "ur_owner".into());
        for m in ["ur_owner", "ua_flooder", "uz_local"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        let channel = state.channels.keys().next().unwrap().clone();
        let rooms = make_room_peers(&[("ur_srv", &["ua_flooder"])]);
        assert!(may_repair_our_leaf(&state, Some(&channel), "uz_local", &rooms, "ua_flooder", &Lead::default()));
        let unfit = Lead { unfit: ["ua_flooder".to_string()].into(), ..Default::default() };
        assert!(!may_repair_our_leaf(&state, Some(&channel), "uz_local", &rooms, "ua_flooder", &unfit));
    }

    /// HOL-SEC-209: a leaf we hold is repaired by our catch-up responder only within
    /// `ASKED_WINDOW` after this device invited that same master in that same group; the
    /// owner and the subgroup's coordinator need no invitation.
    #[test]
    fn a_responder_repairs_a_held_leaf_only_after_we_invited_it() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (mls, _) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        let mut state = ServerState::new("ur_srv".into(), "s".into(), "ur_owner".into());
        for m in ["ur_owner", "ua_resp", "uz_local", "um_other"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        let rooms = make_room_peers(&[("ur_srv", &["ua_resp", "um_other"])]);
        let lead = Lead::default();
        let held = |requester: &str| may_repair_held_leaf(&mls, &state, None, "uz_local", &rooms, requester, &lead, None);
        assert!(may_repair_our_leaf(&state, None, "uz_local", &rooms, "ua_resp", &lead), "precondition: our responder");
        assert!(!held("ua_resp"), "our responder, unasked");
        assert!(held("ur_owner"), "the owner needs no invitation");
        assert!(!held("um_other"), "never a member that is not our responder");
        mls.lead.note_repair_invite("ur_srv", "um_other");
        mls.lead.note_repair_invite("ur_srv#elsewhere", "ua_resp");
        assert!(!held("ua_resp"), "an invitation of another master, or in another group");
        mls.lead.note_repair_invite_at("ur_srv", "ua_resp", Instant::now() - super::super::mls_authority::ASKED_WINDOW - std::time::Duration::from_secs(1));
        assert!(!held("ua_resp"), "an invitation past its window");
        mls.lead.note_repair_invite("ur_srv", "ua_resp");
        assert!(held("ua_resp"), "invited within the window");
        assert!(!held("um_other"), "the invitation never makes a non-responder a repairer");
        // A subgroup's coordinator repairs our leaf there without an invitation.
        let channel = state.channels.keys().next().unwrap().clone();
        let only_resp = make_room_peers(&[("ur_srv", &["ua_resp"])]);
        assert!(may_repair_held_leaf(&mls, &state, Some(&channel), "uz_local", &only_resp, "ua_resp", &lead, None), "the coordinator");
        super::super::resolver::clear_all();
    }

    /// HOL-SEC-209: a request stating the requester's copy of the group is answered inside
    /// the window only where that copy says ours needs the repair: a later epoch, or one
    /// differing from ours as we had it at its epoch, ours or an earlier one, where ours is
    /// not the copy that stays. A copy equal to ours, behind it on our lineage, or at an
    /// epoch we forgot is refused even inside the window; a request stating nothing (a 0.14
    /// requester) keeps the window rule.
    #[test]
    fn a_stated_copy_decides_whether_our_responder_may_repair_a_held_leaf() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let (mut mls, device) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        mls.create_group("sv_srv").unwrap();
        crate::crypto::mls_manager_test_keys::advance(&mut mls, "sv_srv");
        let ours = mls.epoch("sv_srv").unwrap();
        let digest = mls.epoch_auth_digest("sv_srv").unwrap();
        assert!(ours >= 1, "precondition: an epoch with one before it");
        let mut state = ServerState::new("sv_srv".into(), "s".into(), "sv_owner".into());
        for m in ["sv_owner", "aa_local", "ua_resp", "um_other", "uz_local"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        // The owner offline: the authority is the lowest online master, `aa_local` when it
        // is us, else `ua_resp`; our responder is `ua_resp` either way.
        let rooms = make_room_peers(&[("sv_srv", &["ua_resp", "um_other"])]);
        let lead = Lead::default();
        let view = |epoch: u64, auth: &str, standing: bool| EpochView { epoch, epoch_auth: auth.to_string(), standing };
        let held = |local: &str, requester: &str, v: Option<&EpochView>, rooms: &HashMap<String, std::collections::HashSet<String>>| {
            may_repair_held_leaf(&mls, &state, None, local, rooms, requester, &lead, v)
        };
        let current = view(ours, &digest, false);
        for local in ["aa_local", "uz_local"] {
            assert!(may_repair_our_leaf(&state, None, local, &rooms, "ua_resp", &lead), "precondition: {local}'s responder");
        }
        assert!(!held("uz_local", "ua_resp", Some(&view(ours + 1, "x", false)), &rooms), "a later epoch, uninvited");
        mls.lead.note_repair_invite("sv_srv", "ua_resp");
        assert!(held("uz_local", "ua_resp", None, &rooms), "no statement: the window rule");
        assert!(!held("uz_local", "ua_resp", Some(&current), &rooms), "our own copy: refused inside the window");
        assert!(!held("aa_local", "ua_resp", Some(&current), &rooms), "our own copy, as the authority");
        assert!(held("aa_local", "ua_resp", Some(&view(ours + 1, "x", false)), &rooms), "we are behind");
        let before = mls.epoch_auth_digest_at("sv_srv", ours - 1).expect("precondition: our copy one epoch back");
        assert!(!held("uz_local", "ua_resp", Some(&view(ours - 1, &before, false)), &rooms), "behind ours on our lineage");
        assert!(held("uz_local", "ua_resp", Some(&view(ours - 1, "x", false)), &rooms), "behind ours on a fork that stays");
        assert!(!held("aa_local", "ua_resp", Some(&view(ours - 1, "x", false)), &rooms), "behind ours on a fork that yields");
        assert!(held("uz_local", "ua_resp", Some(&view(ours, "x", false)), &rooms), "a fork whose copy that stays is theirs");
        assert!(!held("aa_local", "ua_resp", Some(&view(ours, "x", false)), &rooms), "a fork whose copy that stays is ours");
        assert!(held("aa_local", "ua_resp", Some(&view(ours, "x", true)), &rooms), "across the flip our OFF copy yields");
        assert!(!held("aa_local", "um_other", Some(&view(ours + 1, "x", false)), &rooms), "never a member that is not our responder");
        assert!(held("aa_local", "sv_owner", Some(&current), &rooms), "the owner needs no statement of a need");
        // A lower online device of ours acts for us in a fork, so our copy is not the one
        // that stays.
        super::super::resolver::update_many("aa_local", ["0000sibling", device.as_str()]);
        let with_sibling = make_room_peers(&[("sv_srv", &["ua_resp", "um_other", "0000sibling"])]);
        assert!(held("aa_local", "ua_resp", Some(&view(ours, "x", false)), &with_sibling), "our lower sibling holds the copy that stays");
        assert!(!held("aa_local", "ua_resp", Some(&current), &with_sibling), "and our own copy is still refused");
        // An epoch we no longer remember proves nothing.
        let forgotten = ours - 1;
        for _ in 0..100 {
            if mls.epoch_auth_digest_at("sv_srv", forgotten).is_none() {
                break;
            }
            mls.self_update_commit("sv_srv");
        }
        assert_eq!(mls.epoch_auth_digest_at("sv_srv", forgotten), None, "precondition: an epoch we passed and forgot");
        mls.lead.note_repair_invite("sv_srv", "ua_resp");
        assert!(
            !may_repair_held_leaf(&mls, &state, None, "uz_local", &rooms, "ua_resp", &lead, Some(&view(forgotten, "x", false))),
            "a fork at an epoch we forgot",
        );
        super::super::resolver::clear_all();
    }

    /// HOL-SEC-209: a KeyPackage request states our copy of the group it names (its epoch
    /// and digest), nothing for a group we do not hold, and nothing from a device standing
    /// in for 0.14.
    #[test]
    fn a_key_package_request_states_our_copy_of_the_group() {
        use crate::crdt::server_state::ServerState;
        let (mut mls, device) = crate::crypto::mls_manager_test_keys::bound(201, 202);
        mls.create_group("kq_srv").unwrap();
        let state = ServerState::new("kq_srv".into(), "s".into(), "kq_owner".into());
        let view = |msg: HavenMessage| match msg {
            HavenMessage::MlsKeyPackageRequest { view, .. } => view,
            _ => unreachable!(),
        };
        let stated = view(key_package_request(&mls, &state, "kq_srv", None)).expect("our copy stated");
        assert_eq!(stated.epoch, mls.epoch("kq_srv").unwrap());
        assert_eq!(Some(stated.epoch_auth), mls.epoch_auth_digest("kq_srv"));
        assert_eq!(view(key_package_request(&mls, &state, "kq_srv", Some("nochan"))), None, "a group we do not hold");
        super::super::standing::knobs::set(super::super::standing::knobs::Knob::Rule014, &device, true);
        let old = view(key_package_request(&mls, &state, "kq_srv", None));
        super::super::standing::knobs::set(super::super::standing::knobs::Knob::Rule014, &device, false);
        assert_eq!(old, None, "0.14 states nothing");
    }

    /// HOL-SEC-209: a carried `SyncRequest` with an epoch hint invites the master of the
    /// device it goes to, for the server group; one without a hint, or another message,
    /// invites nobody.
    #[test]
    fn a_carried_epoch_hint_invites_the_masters_repair() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::resolver::update_many("hm_master", ["hm_device"]);
        let (mls, _) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        let carried = |msg: HavenMessage| serde_json::to_string(&MessageEnvelope::Carried { msg: Box::new(msg), at_ms: 0 }).unwrap();
        let ask = |mls_epoch: Option<u64>| HavenMessage::SyncRequest {
            server_id: "hm_srv".into(),
            state_vector_json: "{}".into(),
            mls_epoch,
            nonce: None,
            full: None,
            digest: None,
            x: None,
        };
        note_carried_epoch_hint(&mls, "hm_device", &carried(ask(None)));
        note_carried_epoch_hint(&mls, "hm_device", &carried(HavenMessage::MlsKeyPackageRequest { server_id: "hm_srv".into(), channel_id: None, view: None }));
        assert!(!mls.lead.repair_invited("hm_srv", "hm_master"), "no hint, no invitation");
        note_carried_epoch_hint(&mls, "hm_device", &carried(ask(Some(7))));
        assert!(mls.lead.repair_invited("hm_srv", "hm_master"), "the hint invites the device's master");
        assert!(!mls.lead.repair_invited("hm_srv#c", "hm_master"), "for the server group only");
        super::super::resolver::clear_all();
    }

    /// HOL-SEC-209: every KeyPackage request we send states our copy of the group, so a
    /// holder judges a repair of its leaf by that copy and not by the window alone. No
    /// send site builds one by hand, the subgroup pulls of a coordinator included.
    #[test]
    fn every_key_package_request_states_our_copy() {
        for (name, src) in [
            ("crypto_handler.rs", include_str!("crypto_handler.rs")),
            ("swarm.rs", include_str!("swarm.rs")),
            ("mls_authority.rs", include_str!("mls_authority.rs")),
            ("standing.rs", include_str!("standing.rs")),
        ] {
            let src = src.replace("\r\n", "\n");
            let live = src.split("\nmod tests {").next().unwrap();
            let mut built = 0;
            for (at, _) in live.match_indices("MlsKeyPackageRequest {") {
                let body = &live[at..at + live[at..].find('}').expect("the literal ends")];
                if body.contains("server_id:") {
                    built += 1;
                    assert!(body.contains("view: our_epoch_view("), "{name}: a KeyPackage request states no copy: {body}");
                }
            }
            assert_eq!(built, usize::from(name == "crypto_handler.rs"), "{name}: requests built outside key_package_request");
        }
    }

    #[test]
    fn coordinator_election_lowest_wins() {
        let members = vec!["peer_c".into(), "peer_a".into(), "peer_b".into()];
        let rooms = make_room_peers(&[("srv1", &["peer_a", "peer_b", "peer_c"])]);
        assert_eq!(elect_coordinator(&members, "peer_a", &rooms).as_deref(), Some("peer_a"));
        assert_eq!(elect_coordinator(&members, "peer_b", &rooms).as_deref(), Some("peer_a"));
        assert_eq!(elect_coordinator(&members, "peer_c", &rooms).as_deref(), Some("peer_a"));
    }

    #[test]
    fn coordinator_election_single_member() {
        let members = vec!["peer_x".into()];
        let rooms = HashMap::new(); // no room peers, but local peer is always "online"
        assert_eq!(elect_coordinator(&members, "peer_x", &rooms).as_deref(), Some("peer_x"));
    }

    #[test]
    fn coordinator_election_offline_skipped() {
        let members = vec!["peer_a".into(), "peer_b".into(), "peer_c".into()];
        let rooms = make_room_peers(&[("srv1", &["peer_b", "peer_c"])]);
        assert_eq!(elect_coordinator(&members, "peer_b", &rooms).as_deref(), Some("peer_b"));
        assert_eq!(elect_coordinator(&members, "peer_c", &rooms).as_deref(), Some("peer_b"));
        assert_eq!(elect_coordinator(&members, "peer_a", &rooms).as_deref(), Some("peer_a"));
    }

    #[test]
    fn coordinator_election_empty_members() {
        let members: Vec<String> = vec![];
        let rooms = HashMap::new();
        assert_eq!(elect_coordinator(&members, "peer_x", &rooms).as_deref(), Some("peer_x"));
    }

    #[test]
    fn coordinator_election_collapses_devices_to_master() {
        // Multi-device: master M1 has two online device leaves, M2 has one, and the
        // MLS group lists DEVICE ids. The election must count M1 once.
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::resolver::update("dev_m1_a", "master1");
        super::super::resolver::update("dev_m1_b", "master1");
        super::super::resolver::update("dev_m2", "master2");

        let members = vec!["dev_m1_a".into(), "dev_m1_b".into(), "dev_m2".into()];
        let rooms = make_room_peers(&[("srv1", &["dev_m1_a", "dev_m1_b", "dev_m2"])]);

        assert_eq!(elect_coordinator(&members, "master1", &rooms).as_deref(), Some("master1"));
        assert_eq!(elect_coordinator(&members, "master2", &rooms).as_deref(), Some("master1"));

        assert_eq!(elect_vault_coordinator(&members, "master1", &rooms).as_deref(), Some("master2"));

        super::super::resolver::clear_all();
    }

    /// `f` run by a node whose app has (or has not) left the screen.
    async fn as_node<T>(away: bool, f: impl FnOnce() -> T) -> T {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(away));
        super::super::ws_client::with_test_away(flag, async move { f() }).await
    }

    /// Plan decision 6: while the app is away the others see neither this device nor,
    /// unless a sibling of ours is online, our identity.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn an_away_device_is_never_the_vault_coordinator() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        super::super::resolver::update("vc_dev_m1", "vc_master1");
        super::super::resolver::update("vc_sibling", "vc_master2");
        let members: Vec<String> = vec!["vc_dev_m1".into(), "vc_dev_m2".into()];
        let alone = make_room_peers(&[("srv1", &["vc_dev_m1"])]);
        let with_sibling = make_room_peers(&[("srv1", &["vc_dev_m1", "vc_sibling"])]);
        let elect = |rooms: &HashMap<String, HashSet<String>>| elect_vault_coordinator(&members, "vc_master2", rooms);

        assert_eq!(as_node(false, || elect(&alone)).await.as_deref(), Some("vc_master2"));
        assert_eq!(as_node(true, || elect(&alone)).await.as_deref(), Some("vc_master1"), "away, we are online to nobody");
        assert_eq!(
            as_node(true, || elect(&with_sibling)).await.as_deref(),
            Some("vc_master2"),
            "away, our identity still counts through the sibling the others see",
        );

        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[41; 32]);
        let me = kp.peer_id();
        super::super::resolver::update("vc_my_sibling", &me);
        let mut mls = MlsManager::new(&kp, &kp).unwrap();
        mls.create_group("vc_srv").unwrap();
        let sibling = make_room_peers(&[("vc_srv", &["vc_my_sibling"])]);
        let anchored = crate::crdt::server_state::ServerState::skeleton("0123456789abcdef0123456789abcdef01234567".into());
        assert!(as_node(false, || is_vault_coordinator(&mls, "vc_srv", &anchored, &me, &sibling)).await);
        let legacy = crate::crdt::server_state::ServerState::skeleton("vc_srv".into());
        assert!(
            !as_node(false, || is_vault_coordinator(&mls, "vc_srv", &legacy, &me, &sibling)).await,
            "a Legacy view of an all-0.13 tree leads nothing",
        );
        assert!(
            !as_node(true, || is_vault_coordinator(&mls, "vc_srv", &anchored, &me, &sibling)).await,
            "our identity is the coordinator, and the sibling the others see acts for it",
        );
        super::super::resolver::clear_all();
    }

    /// A server the relay refuses gets no vault repair from us: the repair would send its
    /// shards through that relay.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn no_vault_repair_runs_for_a_server_the_relay_refuses() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[43; 32]);
        let me = kp.peer_id();
        super::super::resolver::update("vd_my_sibling", &me);
        let mut mls = MlsManager::new(&kp, &kp).unwrap();
        mls.create_group("vd_srv").unwrap();
        let rooms = make_room_peers(&[("vd_srv", &["vd_my_sibling"])]);
        let state = crate::crdt::server_state::ServerState::skeleton("0123456789abcdef0123456789abcdef01234567".into());
        let (mls, state, me, rooms) = (&mls, &state, &me, &rooms);
        let leads = move |deny: bool| {
            super::super::relay_denial::with_denials(as_node(false, move || {
                if deny {
                    super::super::relay_denial::current().deny("vd_srv", std::time::Instant::now());
                }
                is_vault_coordinator(mls, "vd_srv", state, me, rooms)
            }))
        };
        assert!(leads(false).await, "precondition: we run the vault's repair");
        assert!(!leads(true).await, "the vault's repair ran for a server the relay refuses");
        super::super::resolver::clear_all();
    }

    /// A subgroup made while the app is away would be a group the others never see.
    #[tokio::test]
    async fn an_away_owner_makes_no_subgroup() {
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
        let me = kp.peer_id();
        let mut state = crate::crdt::server_state::ServerState::new("sg_srv".into(), "s".into(), me.clone());
        for channel in state.channels.values_mut() {
            channel.visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        }
        let group = crate::crypto::subgroup_id("sg_srv", &state.subgroup_channel_ids()[0]);
        let mut mls = MlsManager::new(&kp, &kp).unwrap();
        mls.lead.list_room("sg_srv", true);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::new();
        let (mut key_packages, mut removals) = (HashMap::new(), HashMap::new());
        let mut reconcile = |mls: &mut MlsManager| {
            reconcile_subgroups_for_server(mls, &tx, &rooms, &mut key_packages, &mut removals, &state, "sg_srv", &me, None)
        };
        as_node(true, || reconcile(&mut mls)).await;
        assert!(!mls.has_group(&group), "away, the owner made the subgroup");
        as_node(false, || reconcile(&mut mls)).await;
        assert!(mls.has_group(&group), "on screen the owner makes it");
    }

    /// A device commits nothing while its app is away or its socket is down, and once
    /// its session is back it first reads the replay for a while.
    #[tokio::test]
    async fn an_away_device_takes_no_mls_turn_until_its_session_is_back_and_read() {
        let away = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let flag = away.clone();
        super::super::ws_client::with_test_away(away, async move {
            let set = |v: bool| flag.store(v, std::sync::atomic::Ordering::Relaxed);
            let settle = |turn: &mut MlsTurn| turn.live_since = turn.live_since.map(|t| t - MLS_TURN_SETTLE);
            let mut turn = MlsTurn::default();
            assert!(!turn.take(), "no session yet");
            turn.on_session(true);
            assert!(turn.take(), "a fresh node commits at once");

            set(true);
            assert!(!turn.take(), "away");
            settle(&mut turn);
            set(false);
            assert!(turn.take(), "back on screen, its socket up all along: every frame came live");

            set(true);
            assert!(!turn.take(), "away");
            turn.on_session(false);
            set(false);
            assert!(!turn.take(), "back on screen before the session resumed");
            turn.on_session(true);
            assert!(!turn.take(), "resumed: the replay is still being read");
            settle(&mut turn);
            assert!(turn.take(), "then the turn is back");

            turn.on_session(false);
            assert!(!turn.take(), "on screen with the socket down, nobody counts us either");
            turn.on_session(true);
            assert!(!turn.take(), "the resume's replay first");
            settle(&mut turn);
            assert!(turn.take());
        })
        .await;
    }

    #[test]
    fn master_with_online_device_is_reachable() {
        // Regression for the early-return bug: `resolve(master) == master` always, so
        // an early "resolve == self -> false" made every bare MASTER id unreachable
        // even with its device online, silently disabling coordinator election, MLS
        // recovery targeting and push classification. Hold the shared resolver lock.
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::update("pir_dev_a", "pir_master_a");
        let rooms = make_room_peers(&[("srvP", &["pir_dev_a"])]);

        assert!(peer_is_reachable(&rooms, "pir_master_a"));
        assert!(peer_is_reachable(&rooms, "pir_dev_a"));
        super::super::resolver::update("pir_dev_b", "pir_master_b");
        assert!(!peer_is_reachable(&rooms, "pir_master_b"));
        assert!(!peer_is_reachable(&rooms, "pir_stranger"));
    }

    #[test]
    fn preferred_online_device_picks_socket_addressable_id() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::update("pod_dev_1", "pod_master");
        super::super::resolver::update("pod_dev_2", "pod_master");
        let rooms = make_room_peers(&[("srvQ", &["pod_dev_2", "pod_dev_1"])]);

        assert_eq!(
            preferred_online_device(&rooms, "pod_master").as_deref(),
            Some("pod_dev_1")
        );
        assert_eq!(
            preferred_online_device(&rooms, "pod_dev_2").as_deref(),
            Some("pod_dev_2")
        );
        assert_eq!(preferred_online_device(&rooms, "pod_ghost_master"), None);
    }

    fn test_master() -> crate::identity::native_identity::NativeKeypair {
        let phrase = "abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon abandon about";
        let m: bip39::Mnemonic = phrase.parse().unwrap();
        crate::identity::native_identity::NativeKeypair::from_mnemonic(&m).unwrap()
    }

    // ── Authenticated Olm key exchange (root of trust, Fix A/B) ──────────
    //
    // These are the regression tests for the reported relay MITM: a hostile
    // relay substituting its own Curve25519 keys into the Olm handshake.

    fn kp(seed: u8) -> crate::identity::native_identity::NativeKeypair {
        crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    /// Unpack a `KeyBundle` into the tuple the verifier takes.
    fn unpack_bundle(
        m: &HavenMessage,
    ) -> (&str, &str, Option<&str>, Option<i64>, Option<&str>, Option<&str>) {
        match m {
            HavenMessage::KeyBundle { identity_key, one_time_key, to, ts, sig, pk } => (
                identity_key, one_time_key, to.as_deref(), *ts, sig.as_deref(), pk.as_deref(),
            ),
            _ => panic!("expected KeyBundle"),
        }
    }

    #[test]
    fn signed_key_bundle_verifies_for_intended_recipient() {
        let sender = kp(1);
        let (sender_id, recipient_id) = (sender.peer_id(), kp(2).peer_id());

        let msg = signed_key_bundle(
            &sender, &sender_id, &recipient_id, "IDKEY".into(), "OTKEY".into(),
        );
        let (ik, otk, to, ts, sig, pk) = unpack_bundle(&msg);
        let payload = key_bundle_signing_payload(
            &sender_id, &recipient_id, ik, otk, ts.unwrap(),
        );

        assert_eq!(
            verify_key_exchange(&sender_id, &recipient_id, to, ts, sig, pk, &payload),
            KeyExchangeAuth::Verified,
        );
    }

    /// THE REPORTED ATTACK. A hostile relay swaps the Curve25519 keys for its
    /// own so it can decrypt, re-encrypt, and forward. It cannot re-sign,
    /// because it does not hold the sender's Ed25519 device key.
    #[test]
    fn substituted_olm_keys_are_rejected() {
        let sender = kp(1);
        let (sender_id, recipient_id) = (sender.peer_id(), kp(2).peer_id());

        let msg = signed_key_bundle(
            &sender, &sender_id, &recipient_id, "REAL_IDKEY".into(), "REAL_OTKEY".into(),
        );
        let (_, _, to, ts, sig, pk) = unpack_bundle(&msg);

        let tampered = key_bundle_signing_payload(
            &sender_id, &recipient_id, "ATTACKER_IDKEY", "ATTACKER_OTKEY", ts.unwrap(),
        );
        assert_eq!(
            verify_key_exchange(&sender_id, &recipient_id, to, ts, sig, pk, &tampered),
            KeyExchangeAuth::Invalid,
            "substituted Olm keys must not verify",
        );
    }

    /// A relay re-signing with its OWN key must fail: the verifier re-derives the
    /// peer_id from `pk`, so it cannot both sign validly and claim the victim's id.
    #[test]
    fn bundle_signed_by_impostor_is_rejected() {
        let attacker = kp(9);
        let (victim_id, recipient_id) = (kp(1).peer_id(), kp(2).peer_id());

        let msg = signed_key_bundle(
            &attacker, &victim_id, &recipient_id, "ATTACKER_IDKEY".into(), "ATTACKER_OTKEY".into(),
        );
        let (ik, otk, to, ts, sig, pk) = unpack_bundle(&msg);
        let payload = key_bundle_signing_payload(&victim_id, &recipient_id, ik, otk, ts.unwrap());

        assert_eq!(
            verify_key_exchange(&victim_id, &recipient_id, to, ts, sig, pk, &payload),
            KeyExchangeAuth::Invalid,
            "a bundle signed by anyone but the claimed sender must be refused",
        );
    }

    /// A bundle addressed to someone else must not be accepted by us.
    #[test]
    fn bundle_reflected_at_third_party_is_rejected() {
        let sender = kp(1);
        let sender_id = sender.peer_id();
        let (intended, us) = (kp(2).peer_id(), kp(3).peer_id());

        let msg = signed_key_bundle(&sender, &sender_id, &intended, "IK".into(), "OTK".into());
        let (ik, otk, to, ts, sig, pk) = unpack_bundle(&msg);
        let payload = key_bundle_signing_payload(&sender_id, &intended, ik, otk, ts.unwrap());

        assert_eq!(
            verify_key_exchange(&sender_id, &us, to, ts, sig, pk, &payload),
            KeyExchangeAuth::Invalid,
            "a bundle addressed to another device must be refused",
        );
    }

    /// A bundle captured earlier must not be replayable after a rotation.
    #[test]
    fn stale_bundle_is_rejected() {
        let sender = kp(1);
        let (sender_id, recipient_id) = (sender.peer_id(), kp(2).peer_id());
        let stale_ts = key_exchange_now() - (KEY_EXCHANGE_SKEW_SECS + 60);

        let payload = key_bundle_signing_payload(
            &sender_id, &recipient_id, "IK", "OTK", stale_ts,
        );
        let pub_b64 = base64::engine::general_purpose::STANDARD
            .encode(sender.public_key_protobuf());
        let (sig, pk) = sign_message(&sender, &pub_b64, &payload);

        assert_eq!(
            verify_key_exchange(
                &sender_id, &recipient_id, Some(&recipient_id), Some(stale_ts),
                sig.as_deref(), pk.as_deref(), &payload,
            ),
            KeyExchangeAuth::Invalid,
            "an expired bundle must be refused even though its signature is valid",
        );
    }

    /// C-OLM-04: the stamp is the sender's to choose and is read before the
    /// signature, so the extremes are refused instead of overflowing the clock check.
    #[test]
    fn a_key_exchange_stamped_at_the_i64_extremes_is_refused() {
        let (sender_id, recipient_id) = (kp(1).peer_id(), kp(2).peer_id());
        let now = key_exchange_now();
        for ts in [i64::MIN, i64::MAX, now - i64::MAX, now.wrapping_sub(i64::MIN)] {
            assert_eq!(
                verify_key_exchange(&sender_id, &recipient_id, Some(&recipient_id), Some(ts), Some("x"), Some("y"), "p"),
                KeyExchangeAuth::Invalid,
                "stamp {ts}",
            );
        }
    }

    /// A pre-rollout client sends no signature at all. Distinguished from
    /// Invalid so phase 1 can tolerate it while phase 2 refuses it.
    #[test]
    fn unsigned_bundle_is_reported_as_unsigned() {
        let recipient_id = kp(2).peer_id();
        assert_eq!(
            verify_key_exchange(&kp(1).peer_id(), &recipient_id, None, None, None, None, "x"),
            KeyExchangeAuth::Unsigned,
        );
    }

    /// A bare `{"type":"key_request"}` from a pre-rollout client must still
    /// deserialize, or phase 1 would break key exchange with every old client.
    #[test]
    fn legacy_unsigned_key_frames_still_deserialize() {
        match serde_json::from_str::<HavenMessage>(r#"{"type":"key_request"}"#).unwrap() {
            HavenMessage::KeyRequest { to, ts, sig, pk } => {
                assert!(to.is_none() && ts.is_none() && sig.is_none() && pk.is_none());
            }
            other => panic!("expected KeyRequest, got {other:?}"),
        }
        let legacy = r#"{"type":"key_bundle","identity_key":"a","one_time_key":"b"}"#;
        match serde_json::from_str::<HavenMessage>(legacy).unwrap() {
            HavenMessage::KeyBundle { identity_key, one_time_key, sig, .. } => {
                assert_eq!((identity_key.as_str(), one_time_key.as_str()), ("a", "b"));
                assert!(sig.is_none());
            }
            other => panic!("expected KeyBundle, got {other:?}"),
        }
    }

    /// The signed form must remain readable by a pre-rollout client, which
    /// deserializes into a variant that has no `sig`/`pk` fields.
    #[test]
    fn signed_key_request_is_forward_compatible() {
        let sender = kp(1);
        let msg = signed_key_request(&sender, &sender.peer_id(), &kp(2).peer_id());
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""type":"key_request""#));
        assert!(json.contains(r#""sig":"#) && json.contains(r#""to":"#));
    }

    /// A signature alone proves only that SOME device sent the bundle. A device
    /// that maps to a known master must appear in that master's SIGNED list, or
    /// a relay could mint a keypair and speak in the victim's name.
    #[test]
    fn key_exchange_rejects_device_outside_signed_list() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();

        let master_id = kp(1).peer_id();
        let real_device = kp(2).peer_id();
        let rogue_device = kp(9).peer_id();

        super::super::resolver::update(&real_device, &master_id);

        assert!(!key_exchange_device_unauthorized(&real_device),
            "a device in the master's list must be allowed");
        assert!(!key_exchange_device_unauthorized(&rogue_device),
            "an entirely unknown device resolves to itself (single-device / first \
             contact) and is gated by the signature alone");

        super::super::resolver::update(&rogue_device, &master_id);
        super::super::resolver::forget(&rogue_device);
        super::super::resolver::update(&real_device, &master_id);
        assert!(!key_exchange_device_unauthorized(&real_device));

        super::super::resolver::clear_all();
    }

    #[test]
    fn device_list_sign_verify_roundtrip() {
        let master = test_master();
        let list = build_signed_device_list(
            &master,
            1,
            vec!["12D3KooWdevA".into(), "12D3KooWdevB".into()],
            vec![],
        );
        assert_eq!(list.master_peer_id, master.peer_id());
        assert!(verify_device_list(&list));
    }

    #[test]
    fn device_list_devices_are_sorted_and_deduped() {
        let master = test_master();
        let list = build_signed_device_list(
            &master,
            3,
            vec!["zzz".into(), "aaa".into(), "aaa".into(), "mmm".into()],
            vec![],
        );
        assert_eq!(list.devices, vec!["aaa", "mmm", "zzz"]);
        assert!(verify_device_list(&list));
    }

    #[test]
    fn device_list_tampered_devices_fail() {
        let master = test_master();
        let mut list = build_signed_device_list(&master, 1, vec!["aaa".into()], vec![]);
        // Inject a device the master never signed.
        list.devices.push("evil".into());
        assert!(!verify_device_list(&list), "tampered device list must not verify");
    }

    #[test]
    fn device_list_wrong_master_peer_id_fails() {
        let master = test_master();
        let mut list = build_signed_device_list(&master, 1, vec!["aaa".into()], vec![]);
        // Claim a different identity than the pubkey derives to.
        list.master_peer_id = "12D3KooWnotme".into();
        assert!(!verify_device_list(&list));
    }

    #[test]
    fn device_list_bumped_version_changes_signature() {
        let master = test_master();
        let v1 = build_signed_device_list(&master, 1, vec!["aaa".into()], vec![]);
        let v2 = build_signed_device_list(&master, 2, vec!["aaa".into()], vec![]);
        assert_ne!(v1.sig_b64, v2.sig_b64, "version is part of the signed payload");
        assert!(verify_device_list(&v1));
        assert!(verify_device_list(&v2));
    }

    // ---- Step 7: revocation tombstones ----

    #[test]
    fn revoked_device_removed_from_devices_and_signed() {
        let master = test_master();
        let list = build_signed_device_list(
            &master, 2,
            vec!["aaa".into(), "bbb".into()],
            vec!["bbb".into()],
        );
        assert_eq!(list.devices, vec!["aaa"], "revoked id stripped from active devices");
        assert_eq!(list.revoked, vec!["bbb"]);
        assert!(verify_device_list(&list), "signature covers devices+revoked");
    }

    #[test]
    fn revoked_set_is_sorted_and_signature_covers_it() {
        let master = test_master();
        let list = build_signed_device_list(
            &master, 5,
            vec!["aaa".into()],
            vec!["zzz".into(), "ccc".into(), "ccc".into()],
        );
        assert_eq!(list.revoked, vec!["ccc", "zzz"], "revoked sorted + deduped");
        assert!(verify_device_list(&list));
    }

    #[test]
    fn tampered_revoked_set_fails_verify() {
        let master = test_master();
        let mut list = build_signed_device_list(
            &master, 2, vec!["aaa".into()], vec!["bbb".into()],
        );
        // Attacker strips the tombstone post-signing to try to un-revoke bbb.
        list.revoked.clear();
        assert!(!verify_device_list(&list), "stripping the revoked array must fail verify");
    }

    #[test]
    fn revocation_changes_signature_vs_plain_list() {
        let master = test_master();
        let plain = build_signed_device_list(&master, 2, vec!["aaa".into()], vec![]);
        let revoking = build_signed_device_list(&master, 2, vec!["aaa".into()], vec!["bbb".into()]);
        assert_ne!(plain.sig_b64, revoking.sig_b64, "revoked set is part of the signed payload");
        assert!(verify_device_list(&plain));
        assert!(verify_device_list(&revoking));
    }

    // ── Backfill signature rule + public-key cache binding ────────────────
    //
    // Both reported by itsfolf (2026-07). Neither was visible to the tests that
    // existed: they fed ONE sender per batch, so the cache was never consulted for
    // a second sender, and never a batch whose signature was wrong.

    /// base64 of a keypair's public key protobuf — what rides `pk` on the wire.
    fn pk_b64(k: &crate::identity::native_identity::NativeKeypair) -> String {
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    /// THE REPORTED ATTACK (public-key cache poisoning). Two items in ONE batch:
    /// item 1 primes the cache with A's key, item 2 claims sender B while shipping
    /// A's key over bytes A genuinely signed. The pk-to-sender binding is the only
    /// thing that stops it, and the cache-HIT path used to skip it, so the forgery
    /// verified and showed as authentic in the Message Proof dialog.
    #[test]
    fn cached_verify_rechecks_pk_binding_on_cache_hit() {
        let a = kp(11);
        let (a_id, b_id) = (a.peer_id(), kp(12).peer_id());
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let p1 = message_signing_payload("ch", "srv:chan", &a_id, 1_000, "hello");
        let (sig1, pk1) = sign_message(&a, &a_pk, &p1);
        assert!(verify_message_signature_cached(
            &a_id, sig1.as_deref(), pk1.as_deref(), &p1, &mut cache,
        ));

        let p2 = message_signing_payload("ch", "srv:chan", &b_id, 2_000, "B never wrote this");
        let (sig2, _) = sign_message(&a, &a_pk, &p2);
        assert!(
            !verify_message_signature_cached(&b_id, sig2.as_deref(), pk1.as_deref(), &p2, &mut cache),
            "a cache HIT must still bind the public key to the CLAIMED sender",
        );

        let p3 = message_signing_payload("ch", "srv:chan", &a_id, 3_000, "still me");
        let (sig3, _) = sign_message(&a, &a_pk, &p3);
        assert!(verify_message_signature_cached(
            &a_id, sig3.as_deref(), pk1.as_deref(), &p3, &mut cache,
        ));
    }

    /// The same attack through the entry point the four sync sites call.
    #[test]
    fn backfill_rejects_signature_replayed_onto_another_sender() {
        let a = kp(13);
        let (a_id, b_id) = (a.peer_id(), kp(14).peer_id());
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let p1 = message_signing_payload_v2(
            "ch", "srv:chan", &a_id, 1_000, &SignedExtras::default(), "first",
        );
        let (sig1, pk1) = sign_message(&a, &a_pk, &p1);
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", 1_000, None, &SignedExtras::default(), "first",
                sig1.as_deref(), pk1.as_deref(), &mut cache,
            ),
            BackfillSig::Valid,
        );

        let p2 = message_signing_payload_v2(
            "ch", "srv:chan", &b_id, 2_000, &SignedExtras::default(), "attributed to B",
        );
        let (sig2, _) = sign_message(&a, &a_pk, &p2);
        assert_eq!(
            check_backfill_signature(
                &b_id, "ch", "srv:chan", 2_000, None, &SignedExtras::default(), "attributed to B",
                sig2.as_deref(), pk1.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
            "A's key must not authenticate a message claiming to come from B",
        );
    }

    /// An item with NO signature is refused (0.8.5). Omitting the signature was the
    /// cheapest injection there was: the channel item names its own sender, so an
    /// unsigned row could impersonate any member and still land in the DB.
    ///
    /// The verdict stays `Absent` rather than collapsing into `Forged`, so the log
    /// tells an old peer serving legacy history from an active injection.
    #[test]
    fn backfill_rejects_unsigned_item() {
        let mut cache = PkCache::new();
        let verdict = check_backfill_signature(
            "12D3KooWlegacy", "ch", "srv:chan", 1, None, &SignedExtras::default(), "old message",
            None, None, &mut cache,
        );
        assert_eq!(verdict, BackfillSig::Absent);
        assert!(!verdict.is_acceptable(), "an unsigned backfill item must not be stored");
        assert!(!BackfillSig::Forged.is_acceptable());
        assert!(BackfillSig::Valid.is_acceptable());
    }

    /// ...but a signature that is PRESENT and does not verify is tampering, not
    /// legacy data. This is the case all four sync sites used to log and then
    /// store anyway.
    #[test]
    fn backfill_rejects_tampered_text() {
        let a = kp(15);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let payload = message_signing_payload_v2(
            "dm", "recipient", &a_id, 500, &SignedExtras::default(), "send 5",
        );
        let (sig, pk) = sign_message(&a, &a_pk, &payload);

        assert_eq!(
            check_backfill_signature(
                &a_id, "dm", "recipient", 500, None, &SignedExtras::default(), "send 5000",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
        );
        assert_eq!(
            check_backfill_signature(
                &a_id, "dm", "recipient", 500, None, &SignedExtras::default(), "send 5",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Valid,
        );
    }

    // ── v2 signing payload (Issue 2.3) ───────────────────────────────────
    //
    // The whole point of v2 is that the signature covers the structured fields, not
    // just the text. These lock the canonical format and that v1 is refused.

    fn lp(title: &str) -> LinkPreviewRef {
        LinkPreviewRef {
            url: "https://example.com".into(),
            title: title.into(),
            description: "desc".into(),
            domain: "example.com".into(),
            site_name: "Example".into(),
            thumb_webp_b64: Some("AAAA".into()),
            thumb_w: Some(10),
            thumb_h: Some(10),
            rich: None,
        }
    }

    /// `lp()` with the given rich-card mutation applied.
    fn lp_rich(f: impl FnOnce(&mut crate::node::RichCard)) -> LinkPreviewRef {
        let mut rich = crate::node::RichCard::default();
        f(&mut rich);
        LinkPreviewRef { rich: rich.into_opt(), ..lp("t") }
    }

    /// A v2 signature verifies, and each structured field is
    /// actually covered — flipping any one of them breaks verification.
    #[test]
    fn v2_signature_covers_structured_fields() {
        let a = kp(21);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let preview_digest = link_preview_digest(&lp("Real Title"));
        let extras = SignedExtras {
            mid: Some("mid-1"),
            reply_to: Some("parent-1"),
            file_id: Some("file-1"),
            order_us: Some(42),
            lp_digest: Some(&preview_digest),
            album: None, blob_pin: None, ext: None
        };
        let payload = message_signing_payload_v2("dm", "recipient", &a_id, 1_000, &extras, "hi");
        let (sig, pk) = sign_message(&a, &a_pk, &payload);

        assert!(verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &extras, "hi", &mut cache,
        ));

        let tampered_reply = SignedExtras { reply_to: Some("parent-EVIL"), ..extras };
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &tampered_reply, "hi", &mut cache,
        ), "reply_to must be covered");

        let tampered_file = SignedExtras { file_id: Some("file-EVIL"), ..extras };
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &tampered_file, "hi", &mut cache,
        ), "file_id must be covered");

        let tampered_order = SignedExtras { order_us: Some(9_999), ..extras };
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &tampered_order, "hi", &mut cache,
        ), "order_us must be covered");

        let evil_digest = link_preview_digest(&lp("Phishing Title"));
        let tampered_lp = SignedExtras { lp_digest: Some(&evil_digest), ..extras };
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &tampered_lp, "hi", &mut cache,
        ), "link_preview digest must be covered");

        let tampered_mid = SignedExtras { mid: Some("mid-EVIL"), ..extras };
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &tampered_mid, "hi", &mut cache,
        ), "mid must be covered");

        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 1_000, &extras, "bye", &mut cache,
        ), "text must be covered");
    }

    const ALBUM: &str = "3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6f";

    fn album_extras(album: Option<&str>) -> SignedExtras<'_> {
        SignedExtras {
            mid: Some("mid-a1"),
            file_id: Some("file-a1"),
            order_us: Some(1_000_001),
            album,
            ..Default::default()
        }
    }

    #[test]
    fn album_id_shape_accepts_only_hyphenated_uuids() {
        assert!(is_album_id_shape(ALBUM));
        assert!(is_album_id_shape(&ALBUM.to_uppercase()));
        assert!(!is_album_id_shape(""));
        assert!(!is_album_id_shape(&ALBUM.replace('-', "")));
        assert!(!is_album_id_shape(&format!("{ALBUM}0")));
        assert!(!is_album_id_shape("3f2a9c1e:7b4d-4e8a-9c2f-1a2b3c4d5e6f"));
        assert!(!is_album_id_shape("3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6g"));
        assert!(!is_album_id_shape("3f2a9c1e7-b4d-4e8a-9c2f-1a2b3c4d5e6f"));
    }

    /// Non-album traffic must keep the exact 0.8.5 bytes, or every stored
    /// signature in the world stops verifying.
    #[test]
    fn no_album_payload_is_byte_identical_v2() {
        let extras = SignedExtras {
            mid: Some("m"), reply_to: Some("r"), file_id: Some("f"),
            order_us: Some(7), lp_digest: Some("d"), album: None, blob_pin: None, ext: None
        };
        let expected = "hollow-msg2:dm:ctx:snd:5:m:r:f:7:d:a:b";
        assert_eq!(message_signing_payload_v2("dm", "ctx", "snd", 5, &extras, "a:b"), expected);
        let empty = SignedExtras { album: Some(""), ..extras };
        assert_eq!(
            message_signing_payload_v2("dm", "ctx", "snd", 5, &empty, "a:b"), expected,
            "an empty album is no album",
        );
        let v3 = SignedExtras { album: Some(ALBUM), ..extras };
        assert_eq!(
            message_signing_payload_v2("dm", "ctx", "snd", 5, &v3, "a:b"),
            format!("hollow-msg3:dm:ctx:snd:5:m:r:f:7:d:{ALBUM}:a:b"),
        );
    }

    #[test]
    fn album_v3_signature_round_trips_and_resists_downgrade() {
        let a = kp(24);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let v3 = album_extras(Some(ALBUM));
        let (sig, pk) = sign_message_versioned(&a, &a_pk, "ch", "srv:chan", &a_id, 9, &v3, "[file:file-a1]");
        assert!(verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 9, &v3, "[file:file-a1]", &mut cache,
        ), "v3 round trip");

        let stripped = album_extras(None);
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 9, &stripped, "[file:file-a1]", &mut cache,
        ), "stripping the album from a v3 signature must reject");

        let other = "00000000-0000-4000-8000-000000000000";
        let regrouped = album_extras(Some(other));
        assert!(!verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 9, &regrouped, "[file:file-a1]", &mut cache,
        ), "moving an item into another album must reject");

        let (sig2, pk2) = sign_message_versioned(&a, &a_pk, "ch", "srv:chan", &a_id, 9, &stripped, "[file:file-a1]");
        assert!(!verify_message_signature_v2(
            &a_id, sig2.as_deref(), pk2.as_deref(), "ch", "srv:chan", 9, &v3, "[file:file-a1]", &mut cache,
        ), "adding an album to a v2 signature must reject");
    }

    /// A colon in the album slot would let two layouts produce one byte string,
    /// so a malformed album fails even under a signature over those exact bytes.
    #[test]
    fn malformed_album_is_rejected_even_when_signed() {
        let a = kp(25);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();
        for bad in ["a:b", "short", "3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6f-extra"] {
            let extras = album_extras(Some(bad));
            let payload = message_signing_payload_v2("dm", "rcpt", &a_id, 3, &extras, "x");
            let (sig, pk) = sign_message(&a, &a_pk, &payload);
            assert!(!verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &extras, "x", &mut cache,
            ), "malformed album {bad:?} must reject");
        }
    }

    const MID: &str = "0123456789abcdef0123456789abcdef";

    /// C-OLM-01: the payload joins its slots with `:` and keeps `text` last, so a
    /// holder moving a colon-led chunk of the text into an earlier slot keeps the
    /// author's exact bytes; only the slot shapes refuse it.
    #[test]
    fn a_text_chunk_moved_into_another_slot_never_verifies() {
        let a = kp(26);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let mut cache = PkCache::new();
        let text = "Do not click this: https://x.example";
        let tail = " https://x.example";
        let digest = link_preview_digest(&lp("Real Title"));
        for preview in [None, Some(digest.as_str())] {
            let genuine = SignedExtras {
                mid: Some(MID), order_us: Some(1_000_000), lp_digest: preview, ..Default::default()
            };
            let (sig, pk) = sign_message_versioned(&a, &a_pk, "ch", "srv:chan", &a_id, 1_000, &genuine, text);
            let mut check = |extras: &SignedExtras, text: &str| verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 1_000, extras, text, &mut cache,
            );
            assert!(check(&genuine, text), "the author's own item verifies");

            let moved = format!("{}:Do not click this", preview.unwrap_or(""));
            let resplit = SignedExtras { lp_digest: Some(&moved), ..genuine };
            assert_eq!(
                message_signing_payload_v2("ch", "srv:chan", &a_id, 1_000, &resplit, tail),
                message_signing_payload_v2("ch", "srv:chan", &a_id, 1_000, &genuine, text),
                "the re-split carries the author's exact bytes",
            );
            assert!(!check(&resplit, tail), "a chunk moved into the preview slot must not verify");

            // The same bytes read with a colon as the reply, the order stamp in the
            // file slot and the first chunk as the preview digest.
            if preview.is_none() {
                let shifted = SignedExtras {
                    reply_to: Some(":"), file_id: Some("1000000"), order_us: None,
                    lp_digest: Some("Do not click this"), ..genuine
                };
                assert_eq!(
                    message_signing_payload_v2("ch", "srv:chan", &a_id, 1_000, &shifted, tail),
                    message_signing_payload_v2("ch", "srv:chan", &a_id, 1_000, &genuine, text),
                );
                assert!(!check(&shifted, tail), "a chunk spread over the id slots must not verify");
            }
        }
    }

    /// Every slot before `text` refuses a colon and anything but its shape, even under
    /// a signature over those exact bytes; real ids still verify.
    #[test]
    fn malformed_signed_slots_are_rejected_even_when_signed() {
        let a = kp(27);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let mut cache = PkCache::new();
        let (long, upper) = ("a".repeat(65), "A".repeat(64));
        let base = SignedExtras { mid: Some(MID), order_us: Some(5), ..Default::default() };
        for bad in malformed_slot_cases(&base, &long, &upper) {
            let payload = message_signing_payload_v2("dm", "rcpt", &a_id, 3, &bad, "x");
            let (sig, pk) = sign_message(&a, &a_pk, &payload);
            assert!(!verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &bad, "x", &mut cache,
            ), "{bad:?} must reject");
        }

        let committed = "c".repeat(64);
        let digest = link_preview_digest(&lp("Real Title"));
        for good in [
            SignedExtras { reply_to: Some(MID), file_id: Some(&committed), lp_digest: Some(&digest), ..base },
            SignedExtras { mid: Some("file-msg_1"), reply_to: Some(""), file_id: Some(MID), lp_digest: Some(""), ..base },
        ] {
            let (sig, pk) = sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &good, "x");
            assert!(verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &good, "x", &mut cache,
            ), "{good:?} must verify");
        }
    }

    fn malformed_slot_cases<'a>(base: &SignedExtras<'a>, long: &'a str, upper: &'a str) -> Vec<SignedExtras<'a>> {
        vec![
            SignedExtras { mid: Some("a:b"), ..*base },
            SignedExtras { mid: Some(long), ..*base },
            SignedExtras { mid: Some("has space"), ..*base },
            SignedExtras { reply_to: Some(":"), ..*base },
            SignedExtras { file_id: Some("f:1"), ..*base },
            SignedExtras { lp_digest: Some(":a"), ..*base },
            SignedExtras { lp_digest: Some(upper), ..*base },
            SignedExtras { lp_digest: Some("abc"), ..*base },
        ]
    }

    /// The signer refuses what no receiver would accept, so a malformed id never
    /// leaves this device under our signature.
    #[test]
    fn the_signer_refuses_malformed_signed_slots() {
        let a = kp(28);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let (long, upper) = ("a".repeat(65), "A".repeat(64));
        let base = SignedExtras { mid: Some(MID), order_us: Some(5), ..Default::default() };
        for bad in malformed_slot_cases(&base, &long, &upper) {
            assert_eq!(
                sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &bad, "x"),
                (None, None),
                "the signer must refuse {bad:?}",
            );
        }
        assert!(sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &base, "x").0.is_some());
    }

    /// Old peers parse album-bearing payloads (unknown fields are ignored) and
    /// album-less traffic serializes exactly as before.
    #[test]
    fn album_wire_field_is_tolerant_both_ways() {
        use crate::node::types::{ChannelMessagePayload, DirectMessagePayload, SyncMessageItem};
        let old = r#"{"sid":"s","cid":"c","text":"t","ts":1,"mid":"m","order_us":5}"#;
        let parsed: ChannelMessagePayload = serde_json::from_str(old).expect("old shape parses");
        assert!(parsed.album.is_none());
        let reserialized = serde_json::to_string(&parsed).unwrap();
        assert!(!reserialized.contains("album"), "no album means no album key on the wire");

        #[derive(serde::Deserialize)]
        struct PreAlbumDm {
            text: String,
            #[serde(default)]
            order_us: Option<i64>,
        }
        let new_dm = DirectMessagePayload {
            text: "t".into(), ts: 1, sig: None, pk: None, mid: Some("m".into()),
            reply_to: None, file_id: None, link_preview: None, convo: None,
            order_us: Some(5), album: Some(ALBUM.into()),
            rd: None, blob_pin: None, msg_ext: None
        };
        let json = serde_json::to_string(&new_dm).unwrap();
        let old_view: PreAlbumDm = serde_json::from_str(&json).expect("an old struct ignores album");
        assert_eq!((old_view.text.as_str(), old_view.order_us), ("t", Some(5)));
        let back: DirectMessagePayload = serde_json::from_str(&json).unwrap();
        assert_eq!(back.album.as_deref(), Some(ALBUM));

        let item: SyncMessageItem =
            serde_json::from_str(r#"{"s":"x","t":"t","ts":1}"#).expect("old sync item parses");
        assert!(item.album.is_none());
    }

    /// The transition window is CLOSED (0.8.5): a legacy v1 signature is
    /// refused even though it is genuine, because the payload it covers leaves
    /// the structured fields unbound.
    #[test]
    fn v1_signature_is_rejected() {
        let a = kp(22);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        // A GENUINE v1 signature by the real sender, refused anyway: the payload it
        // covers leaves mid/reply_to/file_id/order_us/preview free to be rewritten.
        let v1 = message_signing_payload("ch", "srv:chan", &a_id, 1_000, "legacy");
        let (sig, pk) = sign_message(&a, &a_pk, &v1);

        let extras = SignedExtras { mid: Some("m"), file_id: Some("f"), ..Default::default() };
        assert!(
            !verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 1_000, &extras, "legacy", &mut cache,
            ),
            "v1 verification was dropped in 0.8.5 — a v1 signature must not verify",
        );

        // ...and it stays rejected with NO extras supplied, i.e. there is no
        // "looks like a v1 message" shape that reopens the fallback.
        assert!(
            !verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 1_000,
                &SignedExtras::default(), "legacy", &mut cache,
            ),
            "an empty-extras v2 payload must not collapse onto the v1 grammar",
        );
    }

    /// `sign_message_versioned` signs v2 unconditionally, and a v1-only
    /// verifier must fail that signature — the wire-breaking edge the rollout
    /// note documents.
    #[test]
    fn versioned_signer_produces_v2_only() {
        let a = kp(23);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let preview_digest = link_preview_digest(&lp("t"));
        let extras = SignedExtras {
            mid: Some("mid"), reply_to: None, file_id: Some("fid"),
            order_us: Some(7), lp_digest: Some(&preview_digest),
            album: None, blob_pin: None, ext: None
        };
        let (sig, pk) = sign_message_versioned(
            &a, &a_pk, "dm", "recipient", &a_id, 500, &extras, "payload",
        );

        assert!(verify_message_signature_v2(
            &a_id, sig.as_deref(), pk.as_deref(), "dm", "recipient", 500, &extras, "payload", &mut cache,
        ));

        let v1 = message_signing_payload("dm", "recipient", &a_id, 500, "payload");
        let (v1_sig, _) = sign_message(&a, &a_pk, &v1);
        assert_ne!(sig, v1_sig, "signing must produce a v2 signature");
        assert!(
            !verify_message_signature(&a_id, sig.as_deref(), pk.as_deref(), &v1),
            "a v2 signature must not verify against the v1 payload",
        );
    }

    // ── Signed profiles (every field since 0.12) ─────────────────────────

    fn sample_fields<'a>(avatar: &'a str, banner: &'a str, assets: &'a str) -> ProfileFields<'a> {
        ProfileFields {
            display_name: "Vitalik",
            status: "online",
            about_me: "about",
            twitch_username: "twitchname",
            avatar_hash: avatar,
            banner_hash: banner,
            showcase_board: "{\"blocks\":[]}",
            showcase_assets_hash: assets,
            avatar_frame: "b:120",
            avatar_anim: "",
            banner_anim: "",
        }
    }

    /// `ProfileRelay` asserts a THIRD party's profile with a `source_peer_id` and an
    /// `updated_at` the sender picks, so the subject's signature must bind the
    /// subject, the timestamp and every field a receiver stores (N1).
    #[test]
    fn profile_signature_binds_subject_and_every_field() {
        let victim = kp(30);
        let attacker = kp(31);
        let (victim_id, attacker_id) = (victim.peer_id(), attacker.peer_id());
        let (a, b, c) = ("a".repeat(64), "b".repeat(64), "c".repeat(64));
        let fields = sample_fields(&a, &b, &c);
        let (sig, pk) = sign_profile(&victim, &victim_id, 1_000, &fields);
        let ok = |peer: &str, ts: i64, f: &ProfileFields| verify_profile_signature(peer, ts, f, sig.as_deref(), pk.as_deref());
        assert!(ok(&victim_id, 1_000, &fields));

        let other = "d".repeat(64);
        let tampered: [ProfileFields; 11] = [
            ProfileFields { display_name: "Admin", ..fields },
            ProfileFields { status: "compromised", ..fields },
            ProfileFields { about_me: "other", ..fields },
            ProfileFields { twitch_username: "someoneelse", ..fields },
            ProfileFields { avatar_hash: &other, ..fields },
            ProfileFields { banner_hash: &other, ..fields },
            ProfileFields { showcase_board: "", ..fields },
            ProfileFields { showcase_assets_hash: &other, ..fields },
            ProfileFields { avatar_frame: "b:121", ..fields },
            ProfileFields { avatar_anim: &other, ..fields },
            ProfileFields { banner_anim: &other, ..fields },
        ];
        for (i, f) in tampered.iter().enumerate() {
            assert!(!ok(&victim_id, 1_000, f), "field {i} must be bound by the signature");
        }
        assert!(!ok(&victim_id, i64::MAX, &fields));
        assert!(!ok(&attacker_id, 1_000, &fields), "bound to the subject");

        // The attacker signs a profile claiming to be the victim's.
        let (bad_sig, bad_pk) = sign_profile(&attacker, &victim_id, i64::MAX, &fields);
        assert!(
            !verify_profile_signature(&victim_id, i64::MAX, &fields, bad_sig.as_deref(), bad_pk.as_deref()),
            "a profile must not be attributable to someone who did not sign it",
        );
        assert!(!verify_profile_signature(&victim_id, 1_000, &fields, None, None));
    }

    /// Profile fields are free text, so the payload length-prefixes each one: two
    /// splits that concatenate identically must not share a payload.
    #[test]
    fn profile_payload_is_collision_resistant() {
        let base = ProfileFields::default();
        let p1 = profile_signing_payload("peer", 1, &ProfileFields { display_name: "ab", status: "c", ..base });
        let p2 = profile_signing_payload("peer", 1, &ProfileFields { display_name: "a", status: "bc", ..base });
        assert_ne!(p1, p2);
        let named = ProfileFields { display_name: "n", ..base };
        assert_ne!(profile_signing_payload("peer", 1, &named), profile_signing_payload("peer", 2, &named));
    }

    /// A card is signed on its own, so a card signature never passes for a profile
    /// and the reverse.
    #[test]
    fn card_and_profile_signatures_do_not_stand_in_for_each_other() {
        let owner = kp(33);
        let id = owner.peer_id();
        let hash = "e".repeat(64);
        let fields = ProfileFields { display_name: "owner", avatar_hash: &hash, ..ProfileFields::default() };
        assert_ne!(
            card_signing_payload(&id, 5, "owner", &hash),
            profile_signing_payload(&id, 5, &fields),
        );
        let (sig, pk) = sign_message(&owner, &pk_b64(&owner), &card_signing_payload(&id, 5, "owner", &hash));
        assert!(!verify_profile_signature(&id, 5, &fields, sig.as_deref(), pk.as_deref()));
        assert_ne!(card_signing_payload(&id, 5, "ab", "c"), card_signing_payload(&id, 5, "a", "bc"));
    }

    /// The link-preview digest is length-prefixed, so a field-boundary shift
    /// that keeps the raw concatenation identical still changes the hash.
    #[test]
    fn link_preview_digest_is_collision_resistant() {
        let mut a = lp("");
        a.url = "ab".into();
        a.title = "c".into();
        let mut b = lp("");
        b.url = "a".into();
        b.title = "bc".into();
        assert_ne!(link_preview_digest(&a), link_preview_digest(&b));
    }

    /// The rich-card fields (issue #45) were added so that adding them changes
    /// NOTHING for a preview that does not use them: every row already on disk keeps
    /// the digest it was signed with. The literal is the digest of
    /// `lp("Pinned Title")` as produced before `kind`/`author`/`video_url` existed,
    /// so folding a future field in unconditionally fails here.
    #[test]
    fn rich_fields_absent_preserves_legacy_digest() {
        let plain = lp("Pinned Title");
        assert!(plain.rich.is_none());

        // Recompute the pre-#45 digest by hand: the five strings, then the
        // thumbnail present-flag. Nothing else.
        use sha2::{Digest, Sha256};
        let mut h = Sha256::new();
        for field in [
            &plain.url, &plain.title, &plain.description, &plain.domain, &plain.site_name,
        ] {
            h.update((field.len() as u64).to_le_bytes());
            h.update(field.as_bytes());
        }
        match &plain.thumb_webp_b64 {
            Some(t) => {
                h.update([1u8]);
                h.update((t.len() as u64).to_le_bytes());
                h.update(t.as_bytes());
            }
            None => h.update([0u8]),
        }
        assert_eq!(link_preview_digest(&plain), hex::encode(h.finalize()));
    }

    /// Each rich field is bound: flipping one changes the digest, so a relay
    /// cannot repaint a card's author line or point its play
    /// button somewhere else while the signature still verifies.
    #[test]
    fn rich_fields_are_bound_by_the_digest() {
        let baseline = link_preview_digest(&lp("t"));

        let variants = [
            lp_rich(|r| r.kind = Some("large".into())),
            lp_rich(|r| r.author = Some("@someone".into())),
            lp_rich(|r| r.video_url = Some("https://video.example/v.mp4".into())),
        ];
        for variant in &variants {
            assert_ne!(baseline, link_preview_digest(variant));
        }

        // The presence mask is what stops one field's value being replayed as
        // another's: same bytes hashed, different slots.
        assert_ne!(
            link_preview_digest(&lp_rich(|r| r.author = Some("x".into()))),
            link_preview_digest(&lp_rich(|r| r.video_url = Some("x".into()))),
        );

        // Layout integers stay OUT — lying about them buys a wrong aspect
        // ratio and nothing more.
        let mut resized = lp_rich(|r| {
            r.video_w = Some(1920);
            r.video_h = Some(1080);
        });
        resized.thumb_w = Some(4);
        assert_eq!(baseline, link_preview_digest(&resized));
    }

    /// An edit is re-signed over the EDIT timestamp and the NEW text
    /// (`message_ops::handle_edit_*`), so that is what backfill verifies against.
    /// Skipping edited rows made `edited_at` a way to skip verification.
    #[test]
    fn backfill_verifies_edit_against_edit_signature() {
        let a = kp(16);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let (orig_ts, edit_ts) = (1_000i64, 2_000i64);
        let edit_payload = message_signing_payload_v2(
            "ch", "srv:chan", &a_id, edit_ts, &SignedExtras::default(), "edited text",
        );
        let (sig, pk) = sign_message(&a, &a_pk, &edit_payload);

        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", orig_ts, Some(edit_ts), &SignedExtras::default(), "edited text",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Valid,
        );
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", orig_ts, Some(edit_ts), &SignedExtras::default(), "text the author never wrote",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
            "claiming to be an edit must not dodge verification",
        );
    }

    /// v2 EDIT signatures bind the row's full structural fields at the EDIT
    /// timestamp, so backfill verifies an edited item end to end and a responder
    /// cannot replay the edit signature onto another mid or graft a forged file_id
    /// onto the edited row.
    #[test]
    fn backfill_verifies_v2_edit_and_rejects_extras_tamper() {
        let a = kp(24);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let (orig_ts, edit_ts) = (1_000i64, 2_000i64);
        let extras = SignedExtras {
            mid: Some("mid-edit"), reply_to: Some("parent-1"),
            file_id: None, order_us: Some(1_000_042), lp_digest: None,
            album: None, blob_pin: None, ext: None
        };
        let edit_payload = message_signing_payload_v2("ch", "srv:chan", &a_id, edit_ts, &extras, "edited text");
        let (sig, pk) = sign_message(&a, &a_pk, &edit_payload);

        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", orig_ts, Some(edit_ts), &extras, "edited text",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Valid,
        );
        let other_mid = SignedExtras { mid: Some("mid-OTHER"), ..extras };
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", orig_ts, Some(edit_ts), &other_mid, "edited text",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
            "an edit signature must be bound to its message id",
        );
        let grafted_file = SignedExtras { file_id: Some("file-EVIL"), ..extras };
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", orig_ts, Some(edit_ts), &grafted_file, "edited text",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
            "an edited row's structural fields must stay covered",
        );
    }

    /// End-to-end shape of the send path: `sign_message_versioned` must verify at a
    /// backfill site that reconstructs the same extras from a sync item, and any
    /// structural tamper on the item must be rejected.
    #[test]
    fn versioned_send_roundtrips_through_backfill() {
        let a = kp(25);
        let a_id = a.peer_id();
        let a_pk = pk_b64(&a);
        let mut cache = PkCache::new();

        let extras = SignedExtras {
            mid: Some("mid-rt"), reply_to: None, file_id: Some("file-rt"),
            order_us: Some(777), lp_digest: None,
            album: None, blob_pin: None, ext: None
        };
        let (sig, pk) = sign_message_versioned(
            &a, &a_pk, "ch", "srv:chan", &a_id, 3_000, &extras, "round trip",
        );
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", 3_000, None, &extras, "round trip",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Valid,
        );
        let reordered = SignedExtras { order_us: Some(778), ..extras };
        assert_eq!(
            check_backfill_signature(
                &a_id, "ch", "srv:chan", 3_000, None, &reordered, "round trip",
                sig.as_deref(), pk.as_deref(), &mut cache,
            ),
            BackfillSig::Forged,
            "order_us tamper on a synced item must be rejected",
        );
    }

    // -- Async friending: carried bundle + the 0.11 SignedDeviceList KAT -------

    /// Pins the bytes a 0.11 device list is signed over, so the 0.11 lists tests
    /// build stay the ones 0.11 signed. Run with `--nocapture` to print the vector.
    #[test]
    fn signed_device_list_kat_vector() {
        let master = kp(0x7a);
        let device_a = kp(0x1b).peer_id();
        let device_b = kp(0x2c).peer_id();

        let mut devices = vec![device_a.clone(), device_b.clone()];
        devices.sort();
        let revoked = vec![kp(0x3d).peer_id()];
        let list = build_signed_device_list(&master, 3, devices.clone(), revoked.clone());

        let payload = device_list_signing_payload(
            &list.master_peer_id, list.version, &list.devices, &list.revoked,
        );

        println!("--- SignedDeviceList KAT (master seed = 0x7a repeated 32x) ---");
        println!("master_peer_id     = {}", list.master_peer_id);
        println!("master_pubkey_b64  = {}", list.master_pubkey_b64);
        println!("devices            = {:?}", list.devices);
        println!("revoked            = {:?}", list.revoked);
        println!("version            = {}", list.version);
        println!("signed_payload     = {payload}");
        println!("sig_b64            = {}", list.sig_b64);
        println!("json               = {}", serde_json::to_string(&list).unwrap());
        println!("--- end KAT ---");

        assert!(verify_device_list(&list), "the KAT vector must verify");

        assert_eq!(
            payload,
            format!(
                "hollow-devices:{}:3:{}:{}",
                list.master_peer_id,
                list.devices.join(","),
                list.revoked.join(","),
            ),
        );

        // A reordered devices array must NOT change the verdict (both sides sort
        // before rebuilding), while a MEMBERSHIP change must break it.
        let mut reordered = list.clone();
        reordered.devices.reverse();
        assert!(verify_device_list(&reordered), "sorting is part of the payload rule");
        let mut tampered = list.clone();
        tampered.devices.push(kp(0x4e).peer_id());
        assert!(!verify_device_list(&tampered), "an added device must break the signature");
        let mut unrevoked = list.clone();
        unrevoked.revoked.clear();
        assert!(!verify_device_list(&unrevoked), "stripping a tombstone must break the signature");
    }

    /// The new `FriendRequest` fields must be invisible to a peer that has never
    /// heard of them, a bare `FriendAccept` must stay byte-identical, and an old
    /// peer must ignore the stamp a new one adds. Getting this wrong does not fail
    /// loudly: an old client simply stops being able to accept anyone.
    #[test]
    fn friend_request_wire_stays_backward_compatible() {
        let bare = HavenMessage::FriendRequest {
            requested_at: 1234,
            carried_bundle: None,
            device_list: None,
            sealed_card: None,
        };
        let json = serde_json::to_string(&bare).unwrap();
        assert_eq!(json, r#"{"type":"friend_request","requested_at":1234}"#);

        let old_wire = r#"{"type":"friend_request","requested_at":99}"#;
        match serde_json::from_str::<HavenMessage>(old_wire).unwrap() {
            HavenMessage::FriendRequest { requested_at, carried_bundle, device_list, sealed_card } => {
                assert_eq!(requested_at, 99);
                assert!(carried_bundle.is_none(), "no bundle means fall back to lazy key exchange");
                assert!(device_list.is_none());
                assert!(sealed_card.is_none(), "old wire carries no card");
            }
            other => panic!("expected FriendRequest, got {other:?}"),
        }

        // A bare FriendAccept keeps the old wire shape both ways, and the stamp a
        // new client adds is ignored by the unit variant old clients still parse.
        assert_eq!(
            serde_json::to_string(&HavenMessage::FriendAccept { requested_at: None, device_list: None }).unwrap(),
            r#"{"type":"friend_accept"}"#,
        );
        assert!(matches!(
            serde_json::from_str::<HavenMessage>(r#"{"type":"friend_accept"}"#).unwrap(),
            HavenMessage::FriendAccept { requested_at: None, device_list: None },
        ));
        assert_eq!(
            serde_json::to_string(&HavenMessage::FriendAccept { requested_at: Some(7), device_list: None }).unwrap(),
            r#"{"type":"friend_accept","requested_at":7}"#,
        );
        #[derive(serde::Deserialize)]
        #[serde(tag = "type")]
        enum LegacyWire {
            #[serde(rename = "friend_accept")]
            FriendAccept,
            #[serde(rename = "friend_remove")]
            FriendRemove,
        }
        assert!(matches!(
            serde_json::from_str::<LegacyWire>(r#"{"type":"friend_accept","requested_at":7}"#).unwrap(),
            LegacyWire::FriendAccept,
        ));

        // A removal names when it ended the friendship; a bare one is the old frame.
        assert_eq!(serde_json::to_string(&HavenMessage::FriendRemove { at: None }).unwrap(), r#"{"type":"friend_remove"}"#);
        assert_eq!(serde_json::to_string(&HavenMessage::FriendRemove { at: Some(9) }).unwrap(), r#"{"type":"friend_remove","at":9}"#);
        assert!(matches!(
            serde_json::from_str::<HavenMessage>(r#"{"type":"friend_remove"}"#).unwrap(),
            HavenMessage::FriendRemove { at: None },
        ));
        assert!(matches!(
            serde_json::from_str::<LegacyWire>(r#"{"type":"friend_remove","at":9}"#).unwrap(),
            LegacyWire::FriendRemove,
        ));

        let device = kp(0x1b);
        let bundle = signed_carried_bundle(
            &device, &device.peer_id(), "master-x", "ik".into(), "otk".into(),
        );
        let list = crate::identity::roster::Roster::legacy_for_test(&kp(0x7a), &[&device]);
        let full = HavenMessage::FriendRequest {
            requested_at: 7,
            carried_bundle: Some(bundle.clone()),
            device_list: Some(list),
            sealed_card: None,
        };
        let wire = serde_json::to_string(&full).unwrap();
        match serde_json::from_str::<HavenMessage>(&wire).unwrap() {
            HavenMessage::FriendRequest { carried_bundle: Some(b), device_list: Some(_), .. } => {
                assert_eq!(b.one_time_key, bundle.one_time_key);
                assert_eq!(b.sig_b64, bundle.sig_b64);
            }
            other => panic!("expected a bundled FriendRequest, got {other:?}"),
        }
    }

    /// `FriendReject` grew a `requested_at` so a stale or replayed decline can never
    /// delete a NEWER request or an accepted friendship. The enum is INTERNALLY
    /// tagged, which makes that safe both ways: an old client's bare frame parses as
    /// `requested_at = 0` and a new frame's unknown keys are drained. Getting this
    /// wrong is silent: declines simply stop crossing a version boundary.
    #[test]
    fn friend_reject_wire_is_backward_compatible() {
        // NEW -> wire: the stamp always rides, and a reject with no carried list is
        // byte-for-byte the pre-list frame. The exact string matters to old clients.
        assert_eq!(
            serde_json::to_string(&HavenMessage::FriendReject {
                requested_at: 5,
                device_list: None,
            }).unwrap(),
            r#"{"type":"friend_reject","requested_at":5}"#,
        );

        // OLD wire -> NEW code: absent fields mean 0 and no list, i.e. the
        // "decline whatever is pending" sentinel plus resolver-only attribution.
        match serde_json::from_str::<HavenMessage>(r#"{"type":"friend_reject"}"#).unwrap() {
            HavenMessage::FriendReject { requested_at, device_list } => {
                assert_eq!(requested_at, 0);
                assert!(device_list.is_none(), "old wire carries no device list");
            }
            other => panic!("expected FriendReject, got {other:?}"),
        }

        // A reject WITH a roster round-trips it intact: this is the attribution the
        // requester needs when it has never been online with the decliner.
        let master = kp(0x5c);
        let device_kp = kp(0x5d);
        let device = device_kp.peer_id();
        let list = crate::identity::roster::Roster::legacy_for_test(&master, &[&device_kp]);
        let carried = HavenMessage::FriendReject {
            requested_at: 42,
            device_list: Some(list.clone()),
        };
        let wire = serde_json::to_string(&carried).unwrap();
        match serde_json::from_str::<HavenMessage>(&wire).unwrap() {
            HavenMessage::FriendReject { requested_at, device_list: Some(got) } => {
                assert_eq!(requested_at, 42);
                assert_eq!(got, list);
                assert!(
                    got.verified(super::super::types::now_ms()).fold(|_| None, super::super::types::now_ms()).is_member(&device),
                    "the roster must survive the wire verifiable",
                );
            }
            other => panic!("expected a listed FriendReject, got {other:?}"),
        }

        // NEW wire -> OLD code. An old client models this as a UNIT variant, and
        // serde's internally-tagged unit visitor drains unknown map entries including
        // a nested object. Mirror that client here rather than trusting the claim.
        #[derive(serde::Deserialize)]
        #[serde(tag = "type")]
        enum OldWire {
            #[serde(rename = "friend_reject")]
            FriendReject,
        }
        for frame in [
            serde_json::to_string(&HavenMessage::FriendReject {
                requested_at: 1_700_000_000_000,
                device_list: None,
            }).unwrap(),
            wire,
        ] {
            assert!(
                matches!(
                    serde_json::from_str::<OldWire>(&frame).unwrap(),
                    OldWire::FriendReject,
                ),
                "an old client must still parse the new reject: {frame}",
            );
        }
    }

    /// `ServerJoinRequest` grew three fields for parked joins and `join_resolved` is
    /// a new variant; both directions must keep working across the version boundary,
    /// and getting it wrong is SILENT (joins simply stop crossing).
    ///
    /// Pinned here rather than in `types.rs`, which has no test harness, next to the
    /// same pin for `friend_reject_wire_is_backward_compatible`.
    #[test]
    fn server_join_wire_is_backward_compatible() {
        // OLD wire -> NEW code. A pre-2026-08-29 client sends only the three
        // original keys; the new fields must default to "legacy, live, no list".
        let old_wire = r#"{"type":"join_request","server_id":"abc","nsfw_confirmed":true}"#;
        match serde_json::from_str::<HavenMessage>(old_wire).unwrap() {
            HavenMessage::ServerJoinRequest {
                server_id, twitch_proof_json, nsfw_confirmed,
                requested_at, device_list, parked, key_package, reply_key, card, avatar_b64, ask, follows_leave,
            } => {
                assert_eq!(server_id, "abc");
                assert!(follows_leave.is_none(), "old wire names no leave, so its stamp never counts past one");
                assert!(card.is_none() && avatar_b64.is_empty(), "old wire carries no card");
                assert!(ask.is_none(), "old wire carries no ask, so no member admits it");
                assert!(twitch_proof_json.is_none());
                assert!(nsfw_confirmed);
                assert_eq!(requested_at, 0, "no nonce = a legacy client");
                assert!(device_list.is_none(), "old wire carries no device list");
                assert!(!parked, "old wire is always a live request");
                assert!(key_package.is_none(), "old wire carries no KeyPackage");
                assert!(reply_key.is_empty(), "old wire carries no reply key, so no join box admits it");
            }
            other => panic!("expected ServerJoinRequest, got {other:?}"),
        }

        // NEW -> wire. The nonce and the flag always ride; an absent device list
        // serializes to nothing, so a listless request is byte-for-byte the old frame.
        assert_eq!(
            serde_json::to_string(&HavenMessage::ServerJoinRequest {
                server_id: "abc".to_string(),
                twitch_proof_json: None,
                nsfw_confirmed: false,
                requested_at: 7,
                device_list: None,
                parked: true,
                key_package: None,
                reply_key: "rk".to_string(),
                card: None,
                avatar_b64: String::new(),
                ask: None,
                follows_leave: None,
            })
            .unwrap(),
            r#"{"type":"join_request","server_id":"abc","nsfw_confirmed":false,"requested_at":7,"parked":true,"reply_key":"rk"}"#,
        );

        // The PARKED copy carries the joiner's KeyPackage, which is what lets the
        // admitting member seat the leaf in the same batch as the membership. Skipped
        // when absent, so a live request is still byte-for-byte the old frame.
        let with_kp = serde_json::to_string(&HavenMessage::ServerJoinRequest {
            server_id: "abc".to_string(),
            twitch_proof_json: None,
            nsfw_confirmed: false,
            requested_at: 9,
            device_list: None,
            parked: true,
            key_package: Some("a2V5cGFja2FnZQ".to_string()),
            reply_key: "rk".to_string(),
            card: None,
            avatar_b64: String::new(),
            ask: None,
            follows_leave: None,
        })
        .unwrap();
        assert_eq!(
            with_kp,
            r#"{"type":"join_request","server_id":"abc","nsfw_confirmed":false,"requested_at":9,"parked":true,"key_package":"a2V5cGFja2FnZQ","reply_key":"rk"}"#,
        );
        match serde_json::from_str::<HavenMessage>(&with_kp).unwrap() {
            HavenMessage::ServerJoinRequest { key_package: Some(kp), parked, .. } => {
                assert!(parked);
                assert_eq!(kp, "a2V5cGFja2FnZQ", "the carried package survives the wire");
            }
            other => panic!("expected a KeyPackage-carrying ServerJoinRequest, got {other:?}"),
        }

        // A request WITH a list round-trips it verifiable: this is the
        // attribution a member serving it from the ring depends on.
        let master = kp(0x7a);
        let device_kp = kp(0x7b);
        let device = device_kp.peer_id();
        let list = crate::identity::roster::Roster::legacy_for_test(&master, &[&device_kp]);
        let wire = serde_json::to_string(&HavenMessage::ServerJoinRequest {
            server_id: "abc".to_string(),
            twitch_proof_json: None,
            nsfw_confirmed: false,
            requested_at: 42,
            device_list: Some(list.clone()),
            parked: true,
            key_package: None,
            reply_key: "rk".to_string(),
            card: None,
            avatar_b64: String::new(),
            ask: None,
            follows_leave: None,
        })
        .unwrap();
        match serde_json::from_str::<HavenMessage>(&wire).unwrap() {
            HavenMessage::ServerJoinRequest {
                requested_at, device_list: Some(got), parked, ..
            } => {
                assert_eq!(requested_at, 42);
                assert!(parked);
                assert_eq!(got, list);
                assert!(
                    got.verified(super::super::types::now_ms()).fold(|_| None, super::super::types::now_ms()).is_member(&device),
                    "the roster must survive the wire verifiable",
                );
            }
            other => panic!("expected a listed ServerJoinRequest, got {other:?}"),
        }

        // NEW wire -> OLD code. A pre-parked-joins client models the variant with only
        // the three original fields, and serde's struct visitor drains the unknown
        // keys, including the nested device-list object.
        #[derive(serde::Deserialize)]
        #[serde(tag = "type")]
        enum OldWire {
            #[serde(rename = "join_request")]
            ServerJoinRequest {
                server_id: String,
                #[serde(default)]
                twitch_proof_json: Option<String>,
                #[serde(default)]
                nsfw_confirmed: bool,
            },
        }
        match serde_json::from_str::<OldWire>(&wire).unwrap() {
            OldWire::ServerJoinRequest { server_id, nsfw_confirmed, .. } => {
                assert_eq!(server_id, "abc");
                assert!(!nsfw_confirmed);
            }
        }

        // `ServerJoinRejected` grew the same nonce, for a sharper reason: the refusal
        // is BUFFERED by the relay now, so a stale copy replays into the user's next
        // request. Old wire = 0 = "refuse whatever is pending".
        match serde_json::from_str::<HavenMessage>(
            r#"{"type":"join_rejected","server_id":"abc","reason":"banned"}"#,
        )
        .unwrap()
        {
            HavenMessage::ServerJoinRejected { server_id, reason, requested_at } => {
                assert_eq!(server_id, "abc");
                assert_eq!(reason, "banned");
                assert_eq!(requested_at, 0, "no nonce = refuse whatever is pending");
            }
            other => panic!("expected ServerJoinRejected, got {other:?}"),
        }
        assert_eq!(
            serde_json::to_string(&HavenMessage::ServerJoinRejected {
                server_id: "abc".to_string(),
                reason: "banned".to_string(),
                requested_at: 9,
            })
            .unwrap(),
            r#"{"type":"join_rejected","server_id":"abc","reason":"banned","requested_at":9}"#,
        );

        // `join_resolved` round-trips. An old client cannot parse it at all,
        // which is deliberate and harmless: it fails ONE frame and logs.
        let resolved = HavenMessage::ServerJoinResolved {
            server_id: "abc".to_string(),
            joiner_master: master.peer_id(),
            requested_at: 42,
            admitted: true,
            reason: String::new(),
            op_json: Some("{\"x\":1}".to_string()),
        };
        let rwire = serde_json::to_string(&resolved).unwrap();
        match serde_json::from_str::<HavenMessage>(&rwire).unwrap() {
            HavenMessage::ServerJoinResolved {
                server_id, joiner_master, requested_at, admitted, reason, op_json,
            } => {
                assert_eq!(server_id, "abc");
                assert_eq!(joiner_master, master.peer_id());
                assert_eq!(requested_at, 42);
                assert!(admitted);
                assert!(reason.is_empty());
                assert_eq!(op_json.as_deref(), Some("{\"x\":1}"));
            }
            other => panic!("expected ServerJoinResolved, got {other:?}"),
        }
        let refused = serde_json::to_string(&HavenMessage::ServerJoinResolved {
            server_id: "abc".to_string(),
            joiner_master: master.peer_id(),
            requested_at: 42,
            admitted: false,
            reason: "banned".to_string(),
            op_json: None,
        })
        .unwrap();
        assert!(!refused.contains("op_json"), "an absent op is absent, got {refused}");
        assert!(refused.contains(r#""reason":"banned""#));
    }

    /// The carried payload is pure signature math (no clock), so it pins exactly.
    #[test]
    fn carried_bundle_signing_payload_kat() {
        let device = kp(0x1b);
        let device_id = device.peer_id();
        let recipient_master = kp(0x7a).peer_id();
        let ts = 1_700_000_000i64;
        let payload = carried_bundle_signing_payload(
            &device_id, &recipient_master, "IDENTITYKEY", "ONETIMEKEY", ts,
        );
        println!("--- CarriedBundle payload KAT ---");
        println!("sender_device      = {device_id}");
        println!("recipient_master   = {recipient_master}");
        println!("signed_payload     = {payload}");
        println!(
            "sig_b64            = {}",
            base64::engine::general_purpose::STANDARD.encode(device.sign(payload.as_bytes())),
        );
        println!("--- end KAT ---");

        assert_eq!(
            payload,
            format!("hollow-carried-keybundle:{device_id}:{recipient_master}:IDENTITYKEY:ONETIMEKEY:{ts}"),
        );
        // DOMAIN SEPARATION: the live payload for the same material must differ,
        // so a carried bundle can never be reflected as a live one.
        let live = key_bundle_signing_payload(
            &device_id, &recipient_master, "IDENTITYKEY", "ONETIMEKEY", ts,
        );
        assert_ne!(payload, live);
        assert!(payload.starts_with("hollow-carried-keybundle:"));
        assert!(live.starts_with("hollow-keybundle:"));
    }

    /// A valid carried bundle verifies; every tamper is REJECTED (never logged
    /// and continued). One assert per gate, in the order the function checks them.
    #[test]
    fn verify_carried_bundle_accepts_valid_and_rejects_tampered() {
        let sender_master = kp(0x51);
        let sender_device = kp(0x52);
        let sender_device_id = sender_device.peer_id();
        let our_master = kp(0x53).peer_id();

        let list = crate::identity::roster::Roster::legacy_for_test(&sender_master, &[&sender_device]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("carried.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let good = signed_carried_bundle(
            &sender_device, &sender_device_id, &our_master,
            "aWRlbnRpdHk".to_string(), "b25ldGltZQ".to_string(),
        );
        assert!(verify_carried_bundle(&our_master, &list, &good, &db, &pass), "a freshly built bundle must verify");
        assert_eq!(
            carried_bundle_sender_device(&good).as_deref(),
            Some(sender_device_id.as_str()),
        );

        // 1. Signature gates: swapped keys, cleared signature, moved timestamp.
        let mut swapped = good.clone();
        swapped.one_time_key = "b3RoZXI".to_string();
        assert!(!verify_carried_bundle(&our_master, &list, &swapped, &db, &pass), "substituted one-time key");
        let mut swapped_ik = good.clone();
        swapped_ik.identity_key = "b3RoZXI".to_string();
        assert!(!verify_carried_bundle(&our_master, &list, &swapped_ik, &db, &pass), "substituted identity key");
        let mut unsigned = good.clone();
        unsigned.sig_b64 = String::new();
        assert!(!verify_carried_bundle(&our_master, &list, &unsigned, &db, &pass), "a missing signature is a REJECT, never a bypass");
        let mut ts_moved = good.clone();
        ts_moved.ts += 1;
        assert!(!verify_carried_bundle(&our_master, &list, &ts_moved, &db, &pass), "ts is signed");

        // 2. The signing device must be a member of the sender's roster.
        let stranger = kp(0x54);
        let stranger_id = stranger.peer_id();
        let stranger_bundle = signed_carried_bundle(
            &stranger, &stranger_id, &our_master,
            "aWRlbnRpdHk".to_string(), "b25ldGltZQ".to_string(),
        );
        assert!(
            !verify_carried_bundle(&our_master, &list, &stranger_bundle, &db, &pass),
            "a device outside the roster must be refused even with a valid signature",
        );
        let mut revoked_list = list.clone();
        revoked_list.add_removal(crate::identity::roster::sign_removal(
            &sender_device, &sender_master.peer_id(), crate::identity::roster::LEGACY_BASE,
            &sender_device_id, &[],
        ));
        assert!(
            !verify_carried_bundle(&our_master, &revoked_list, &good, &db, &pass),
            "a REVOKED device must be refused",
        );
        let mut forged_list = list.clone();
        forged_list.consents[0].sig = forged_list.legacy[0].sig_m.clone();
        assert!(
            !verify_carried_bundle(&our_master, &forged_list, &good, &db, &pass),
            "a device whose consent does not verify is no member",
        );

        // 3. Addressed to US.
        let elsewhere = signed_carried_bundle(
            &sender_device, &sender_device_id, &kp(0x55).peer_id(),
            "aWRlbnRpdHk".to_string(), "b25ldGltZQ".to_string(),
        );
        assert!(
            !verify_carried_bundle(&our_master, &list, &elsewhere, &db, &pass),
            "a bundle addressed at a third party must not verify here",
        );

        // 4. Freshness, by the CARRIED rule.
        let sign_at = |ts: i64| {
            let payload = carried_bundle_signing_payload(
                &sender_device_id, &our_master, "aWRlbnRpdHk", "b25ldGltZQ", ts,
            );
            CarriedBundle {
                identity_key: "aWRlbnRpdHk".to_string(),
                one_time_key: "b25ldGltZQ".to_string(),
                to_master: our_master.clone(),
                ts,
                sig_b64: base64::engine::general_purpose::STANDARD
                    .encode(sender_device.sign(payload.as_bytes())),
                device_pk_b64: base64::engine::general_purpose::STANDARD
                    .encode(sender_device.public_key_protobuf()),
            }
        };
        let now = key_exchange_now();
        assert!(
            verify_carried_bundle(&our_master, &list, &sign_at(now - 3 * 24 * 3600), &db, &pass),
            "three days old is well inside the carried window",
        );
        assert!(
            !verify_carried_bundle(&our_master, &list, &sign_at(now - MAX_CARRIED_BUNDLE_AGE_SECS - 60), &db, &pass),
            "past the carried window is a REJECT",
        );
        assert!(
            !verify_carried_bundle(&our_master, &list, &sign_at(now + KEY_EXCHANGE_SKEW_SECS + 60), &db, &pass),
            "a bundle from the future is a REJECT",
        );
        for ts in [i64::MIN, i64::MAX] {
            assert!(!verify_carried_bundle(&our_master, &list, &sign_at(ts), &db, &pass), "C-OLM-04: stamp {ts}");
        }

        // 5. Judged against the roster we hold for the sender: once we know its real
        //    recovery key, a carried roster under a forged one admits nobody.
        use crate::identity::roster::Roster;
        let at = super::super::roster_book::now_ms() - 60_000;
        let real = Roster::genesis(&sender_master, &kp(0x56), &sender_device, at);
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        super::super::roster_book::merge_for_test(&store, &real, &our_master, &kp(0x59).peer_id());
        drop(store);
        let thief = kp(0x57);
        let forged = Roster::genesis(&sender_master, &kp(0x58), &thief, at + 1);
        let thief_bundle = signed_carried_bundle(
            &thief, &thief.peer_id(), &our_master,
            "aWRlbnRpdHk".to_string(), "b25ldGltZQ".to_string(),
        );
        assert!(
            !verify_carried_bundle(&our_master, &forged, &thief_bundle, &db, &pass),
            "a carried roster under a forged recovery key admits its thief",
        );
        assert!(verify_carried_bundle(&our_master, &real, &good, &db, &pass), "the real roster still admits its device");
    }

    /// An eviction whose Welcome we cannot open asks for a leaf at the next tick
    /// instead of waiting out the grace.
    #[test]
    fn an_eviction_with_no_welcome_to_open_skips_the_grace() {
        assert!(welcome_grace_start(true).elapsed() < MLS_WELCOME_GRACE);
        assert!(welcome_grace_start(false).elapsed() >= MLS_WELCOME_GRACE);
    }

    /// Every KeyPackage mint in `node/` goes through [`mint_key_package`] or
    /// [`mint_group_key_package`], so every mint persists the private half it just
    /// created.
    ///
    /// A SOURCE scan rather than a type-system guard, because `generate_key_package`
    /// must stay reachable for the crypto module's own tests and because a new call
    /// site is a SILENT regression: the KeyPackage works until a restart, then every
    /// Welcome built from it fails forever with `NoMatchingKeyPackage`.
    #[test]
    fn key_package_mints_persist_mls_state() {
        // Built from pieces so this test's own source text is not a hit.
        let needle = concat!("generate_key", "_package");
        let dir = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("src")
            .join("node");
        let mut hits: Vec<String> = Vec::new();
        let mut files = 0usize;
        for entry in std::fs::read_dir(&dir).expect("read src/node") {
            let path = entry.expect("dir entry").path();
            if path.extension().and_then(|e| e.to_str()) != Some("rs") {
                continue;
            }
            let name = path.file_name().unwrap().to_string_lossy().to_string();
            let src = std::fs::read_to_string(&path).expect("read node source");
            files += 1;
            let mut current = "<file scope>".to_string();
            for line in src.lines() {
                let trimmed = line.trim_start();
                if let Some(rest) = trimmed
                    .strip_prefix("pub(crate) async fn ")
                    .or_else(|| trimmed.strip_prefix("pub(crate) fn "))
                    .or_else(|| trimmed.strip_prefix("pub async fn "))
                    .or_else(|| trimmed.strip_prefix("pub fn "))
                    .or_else(|| trimmed.strip_prefix("async fn "))
                    .or_else(|| trimmed.strip_prefix("fn "))
                    && let Some(n) = rest.split('(').next()
                {
                    current = n.to_string();
                }
                if trimmed.starts_with("//") {
                    continue;
                }
                if line.contains(needle) {
                    hits.push(format!("{name}::{current} -> {}", trimmed));
                }
            }
        }
        assert!(
            files >= 20,
            "the scan found only {files} node source files, so the path must have moved",
        );
        assert_eq!(
            hits.len(),
            2,
            "every KeyPackage mint in node/ must go through crypto_handler::mint_key_package or              mint_group_key_package, which persist the freshly written private half before the              public half can reach anybody. Found: {hits:#?}",
        );
        assert!(
            hits[0].starts_with("crypto_handler.rs::mint_key_package ")
                && hits[1].starts_with("crypto_handler.rs::mint_group_key_package "),
            "the only permitted calls are the ones inside the wrappers, got {hits:#?}",
        );
    }

    /// E13: over Olm a CRDT op arrives only as a carried `CrdtOpBroadcast`, which
    /// runs the one ingest every op takes; the group envelopes are ignored there
    /// instead of running a second, weaker ingest.
    #[test]
    fn authz_olm_carries_no_crdt_ingest() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs");
        let swarm = std::fs::read_to_string(path).expect("read swarm.rs").replace("\r\n", "\n");
        let end = swarm.find("Received MLS-only envelope via Olm").expect("the Olm ignore arm");
        let start = swarm[..end].rfind("=> {").expect("an arm before the ignore arm");
        let ignored = &swarm[swarm[..start].rfind("}\n").expect("the arm before it")..end];
        for kind in ["CrdtOp", "ChannelHint", "Typing"] {
            let pattern = format!("Ok(MessageEnvelope::{kind} {{");
            assert_eq!(swarm.matches(&pattern).count(), 1, "swarm.rs: an Olm {kind} arm is back");
            assert!(ignored.contains(&format!("{pattern} .. }})")), "swarm.rs: Olm {kind} is not ignored");
        }
    }

    /// The channel ingest gates are only as good as their callers: a unit test on a
    /// rule cannot see a receive path that stopped asking. Every MLS receiver binds
    /// the envelope to its group before acting, no plaintext channel arm is left (the
    /// removed public channels' frames are refused by name), the Olm fallback runs the
    /// shared ingest, and the push path applies the live post gate.
    #[test]
    fn channel_ingest_gates_stay_wired() {
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let read = |f: &str| std::fs::read_to_string(node.join(f)).expect("read node source");
        let (swarm, fetch) = (read("swarm.rs"), read("fetch.rs"));
        let between = |src: &str, from: &str, to: &str| -> String {
            let start = src.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = src[start..].find(to).unwrap_or_else(|| panic!("missing {to} after {from}"));
            src[start..start + end].to_string()
        };
        for (name, src) in [("swarm.rs", &swarm), ("fetch.rs", &fetch)] {
            let arm = between(src, "HavenMessage::MlsChannelMessage {", "match envelope {");
            assert!(arm.contains("mls_envelope_fits_group("), "{name}: MLS envelope not bound to its group");
        }
        for (name, src) in [("swarm.rs", &swarm), ("fetch.rs", &fetch)] {
            assert!(!src.contains("HavenMessage::Public"), "{name}: a public-channel arm is back");
        }
        assert!(
            between(&swarm, "HavenMessage::RetiredPublic {} => {", "\n        }").contains("Dropped a removed public-channel frame"),
            "swarm.rs: a removed public-channel frame reaches a handler",
        );
        for arm in ["HavenMessage::ChannelNotificationHint { server_id", "MessageEnvelope::ChannelHint { sid"] {
            assert!(between(&swarm, arm, ").await;").contains("message_ops::deliver_channel_hint("), "swarm.rs: {arm} skips the shared hint gate");
        }
        let ops = read("message_ops.rs");
        assert!(between(&ops, "pub(crate) async fn deliver_channel_hint(", "NetworkEvent::ChannelNotificationHint {").contains("channel_signal_accepted("), "message_ops.rs: the hint skips the signal gate");
        for (arm, until) in [
            ("HavenMessage::TypingIndicator {", "NetworkEvent::TypingStarted {"),
            ("MessageEnvelope::Typing { sid, cid } => {", "handle_envelope_typing("),
        ] {
            assert!(between(&swarm, arm, until).contains("channel_signal_accepted("), "swarm.rs: {arm} skips the signal gate");
        }
        // Every join a device says is heard by one function, which asks one judge first.
        let (voice, seats) = (read("voice_handler.rs"), read("voice_seats.rs"));
        for (arm, until) in [
            ("HavenMessage::VoiceChannelJoin { server_id, channel_id } => {", "\n        }\n"),
            ("                            MessageEnvelope::VoiceChannelJoin { sid, cid } => {", "MessageEnvelope::VoiceChannelLeave {"),
        ] {
            assert!(between(&swarm, arm, until).contains(".hear_join("), "{arm}: a voice join skips the seat gate");
        }
        assert!(between(&seats, "pub(crate) async fn hear_join(", "self.seat(").contains("= join_refusal("), "voice_seats.rs: a join is seated unjudged");
        assert!(between(&seats, "pub(crate) async fn sweep(", "self.seat(").contains("join_refusal("), "voice_seats.rs: a seat that waited is not judged again");
        let judge = between(&voice, "pub(crate) fn join_refusal(", "\n}\n");
        assert!(judge.contains("voice_join_refusal("), "voice_handler.rs: a server seat skips its judge");
        assert!(judge.contains("conference::seated("), "voice_handler.rs: a meeting voice join skips the roster's seat rule");
        let product = |src: &str| src.split("mod tests {").next().unwrap_or(src).to_string();
        assert_eq!(product(&seats).matches("self.seat(").count(), 2, "voice_seats.rs: a third door to a seat");
        assert_eq!(product(&seats).matches("participants.entry(").count(), 1, "voice_seats.rs: a seat taken past `seat`");
        assert_eq!(product(&voice).matches("participants.entry(").count(), 1, "voice_handler.rs: only our own join seats here");
        assert_eq!(swarm.matches("voice_channel_participants.entry(").count(), 0, "swarm.rs: a seat taken past its judge");
        let olm = between(&swarm, "Ok(MessageEnvelope::ChannelMessage { inner }) => {", "Ok(MessageEnvelope::ChannelSyncBatch");
        assert!(olm.contains("message_ops::handle_envelope_channel_message("), "swarm.rs: the Olm arm has its own ingest again");
        // HOL-SEC-272: both live arms drop a post for a server we hold no state for.
        for arm in ["Ok(MessageEnvelope::ChannelMessage { inner }) => {", "                            MessageEnvelope::ChannelMessage { inner } => {"] {
            let body = between(&swarm, arm, ").await;");
            assert!(
                body.contains("let Some(state) = server_states.get(&sid) else {") && body.contains("Some(state), slow_mode_clock"),
                "swarm.rs: {arm} ingests a post for a server it holds no state for",
            );
        }
        let mls = between(&fetch, "MessageEnvelope::ChannelMessage { inner } => {", "insert_channel_row(");
        assert!(mls.contains("fetch_post_refused("), "fetch.rs: MLS posts skip the live post gate");
        // ID-1: a leaf the master certified but its roster does not admit is nobody.
        assert!(mls.contains("resolver::disowns("), "fetch.rs: MLS posts from a disowned leaf are kept");
        let live = between(&swarm, "mls_envelope_fits_group(", "match envelope {");
        assert!(live.contains("resolver::disowns("), "swarm.rs: MLS envelopes from a disowned leaf are read");
        // Section 2 items 5 and 6: an edit, card or reaction asks the change ladder,
        // a post asks it first, and both batch arms filter authors and reactors.
        for handler in ["edit_message(", "link_preview_set(", "add_reaction("] {
            let body = between(&ops, &format!("pub(crate) async fn handle_envelope_{handler}"), "MessageStore::open(");
            assert!(body.contains("live_change_dropped("), "message_ops.rs: {handler} skips the live change gate");
        }
        assert!(between(&ops, "fn live_change_dropped(", "\n}").contains("live_channel_change_refusal("));
        assert!(between(&ops, "pub(crate) fn live_channel_post_refusal(", "\n}").contains("live_channel_change_refusal("));
        // Channel sync pages land in ONE place, behind the sender gate (HOL-SEC-243), the
        // author and reactor filter and the server's channel list; over MLS they land nothing.
        assert!(between(&swarm, "Ok(MessageEnvelope::ChannelSyncBatch {", "Ok(MessageEnvelope::DirectMessage").contains("sync_handler::receive_channel_page("), "swarm.rs: the Olm batch arm lands pages its own way");
        assert!(!between(&swarm, " MessageEnvelope::ChannelSyncBatch { .. } => {", "MessageEnvelope::ShardDelete").contains("sync_handler::"), "swarm.rs: the MLS batch arm lands pages");
        let receive = between(&read("sync_handler.rs"), "pub(crate) fn receive_channel_page(", "\n}");
        for gate in ["page_sender_allowed(", "backfill_filter(", "channel_known("] {
            assert!(receive.contains(gate), "sync_handler.rs: receive_channel_page skips {gate}");
        }
        assert!(between(&read("sync_handler.rs"), "pub(crate) fn page_sender_allowed(", "\n}").contains("sync_partner("), "sync_handler.rs: pages land from a revoked key");
        // Section 13: every live arm hands the proof to the ingest.
        for handler in ["handle_envelope_add_reaction(", "handle_envelope_remove_reaction(", "handle_envelope_link_preview_set("] {
            assert!(between(&ops, &format!("pub(crate) async fn {handler}"), "\n}\n").contains("post_proof::change_refused("), "message_ops.rs: {handler} is not judged by its device");
        }
        // A live delete is judged in ONE place for a kept row and a peeked one (T5b): both
        // callers ask it before they act, and it holds every gate.
        let judge_delete = between(&ops, "pub(crate) fn judge_live_delete(", "\n}\n");
        for gate in ["channel_owner_allows(", "\"ch-delete\"", "verify_message_signature_v2(", "post_proof::change_refused(", "limit.allows("] {
            assert!(judge_delete.contains(gate), "message_ops.rs: judge_live_delete lost {gate}");
        }
        assert!(between(&ops, "pub(crate) async fn handle_envelope_delete_message(", "hide_channel_message(").contains("judge_live_delete("), "message_ops.rs: a kept row's live delete skips its judge");
        let peek = read("history_peek.rs");
        assert!(between(&peek, "pub(crate) fn live_delete(", "gone.add(").contains("judge_live_delete("), "history_peek.rs: a peeked row's live delete skips its judge");
        for arm in [
            "Ok(MessageEnvelope::DeleteMessage {", "Ok(MessageEnvelope::AddReaction {", "Ok(MessageEnvelope::RemoveReaction {", "Ok(MessageEnvelope::LinkPreviewSet {",
            "MessageEnvelope::DeleteMessage { mid, ts, sig, pk, sid, cid, dev } => {", "MessageEnvelope::AddReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {",
            "MessageEnvelope::RemoveReaction { mid, emoji, ts, sig, pk, sid, cid, dev } => {", "MessageEnvelope::LinkPreviewSet { mid, lp, ts, sig, pk, sid, cid, dev } => {",
        ] {
            assert!(between(&swarm, arm, ").await;").contains(" dev,"), "swarm.rs: {arm} drops the change's proof");
        }
        assert!(between(&ops, "pub(crate) async fn handle_envelope_channel_message(", "persist_incoming_channel_message(").contains("post_proof::refused("));
        for arm in ["Ok(MessageEnvelope::ChannelMessage { inner }) => {", "MessageEnvelope::ChannelMessage { inner } => {"] {
            assert!(between(&swarm, arm, ").await;").contains(", dev,"), "swarm.rs: {arm} drops the post's proof");
        }
        let judge_edit = between(&ops, "pub(crate) fn judge_live_edit(", "\n}\n");
        for gate in ["channel_owner_allows(", "\"ch\"", "verify_message_signature_v2(", "post_proof::refused(", "limit.allows(", "edit_supersedes("] {
            assert!(judge_edit.contains(gate), "message_ops.rs: judge_live_edit lost {gate}");
        }
        assert!(between(&ops, "pub(crate) async fn handle_envelope_edit_message(", "edit_channel_message(").contains("judge_live_edit("), "message_ops.rs: a live edit is not judged by its device");
        assert!(between(&peek, "pub(crate) fn live_edit(", "shown.patch(").contains("judge_live_edit("), "history_peek.rs: a peeked row's live edit skips its judge");
        for arm in ["Ok(MessageEnvelope::EditMessage {", "MessageEnvelope::EditMessage { mid, text: new_text, ts, sig, pk, sid, cid, dev } => {"] {
            assert!(between(&swarm, arm, ").await;").contains(" dev,"), "swarm.rs: {arm} drops the edit's proof");
        }
        let dm_sync = include_str!("dm_sync.rs").replace("\r\n", "\n");
        assert!(between(&dm_sync, "pub(crate) fn land_dm_items(", "\n}\n").contains("message_ops::land_synced_dm_reactions("), "dm_sync.rs: a DM page stores reactions unjudged");
        for (arm, until) in [
            ("Ok(MessageEnvelope::DmSyncBatch {", "Ok(MessageEnvelope::DmSiblingSyncBatch {"),
            ("Ok(MessageEnvelope::DmSiblingSyncBatch {", "Ok(MessageEnvelope::EditMessage {"),
        ] {
            assert!(between(&swarm, arm, until).contains("super::dm_sync::receive_"), "swarm.rs: {arm} skips the DM landing");
        }
        assert!(between(&dm_sync, "pub(crate) async fn receive_friend_batch(", "\n}\n").contains("land_dm_items("));
        assert!(between(&dm_sync, "pub(crate) async fn receive_sibling_batch(", "\n}\n").contains("land_dm_items("));
    }

    /// HOL-SEC-089: the channel sync requests a Welcome triggers name our marks for each
    /// channel, so each goes only to a partner who can read that channel. No harness
    /// shape makes a Welcome's only partner a member who cannot.
    #[test]
    fn welcome_channel_syncs_stay_gated() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node").join("swarm.rs");
        let swarm = std::fs::read_to_string(path).expect("read swarm.rs").replace("\r\n", "\n");
        let start = swarm.find("async fn after_welcome_joined(").expect("after_welcome_joined");
        let body = &swarm[start..start + swarm[start..].find("\n}\n").expect("its end")];
        assert!(
            body.contains("state.can_see_channel(&peer_master, c)"),
            "swarm.rs: a Welcome's channel syncs go to a partner who cannot read the channel",
        );
    }

    /// D1, D7, D10: a KeyPackage is seated only when its leaf is bound to the device
    /// that sent it, on the live, parked-join and meeting paths. The binding is the
    /// device key itself, so not even the relay can name another sender.
    #[test]
    fn authz_key_package_must_name_its_sending_device() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs");
        let swarm = std::fs::read_to_string(path).expect("read swarm.rs");
        let arm = |from: &str, to: &str| {
            let start = swarm.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = swarm[start..].find(to).unwrap_or_else(|| panic!("missing {to}"));
            swarm[start..start + end].to_string()
        };
        let live = arm("HavenMessage::MlsKeyPackage { server_id, key_package, channel_id: kp_channel_id } => {", "pending_mls_key_packages");
        assert!(live.contains("key_package_identity(") && live.contains("id.device == peer_str"), "live KeyPackage arm");
        // D8: the committer's planner applies the same rule, so only this scan sees the
        // arm stop asking it.
        assert!(live.contains("rules.membership(&sender_leaf.master"), "live KeyPackage arm queues a non-member's or a banned identity's leaf");
        let parked = arm("&& let Some(kp_b64) = key_package.as_ref()", "pending_mls_key_packages");
        assert!(
            swarm.contains("if parked\n                    && state.anchor() == crate::crdt::server_state::Anchor::Legacy\n                    && let Some(kp_b64)"),
            "a parked join's package seats only in a Legacy server",
        );
        assert!(parked.contains("key_package_identity(") && parked.contains("id.device != peer_str"), "parked-join KeyPackage");
        let conf = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/conference.rs"))
            .expect("read conference.rs");
        let knock = &conf[conf.find("if super::blocklist::is_blocked(sender_peer)").expect("knock handler")..];
        let knock = &knock[..knock.find("host_state.pending.insert(").expect("waiting room")];
        assert!(knock.contains("seat_of(&key_package_b64, sender_peer)"), "meeting knock");
        let seat = &conf[conf.find("fn seat_of(").expect("seat_of")..];
        let seat = &seat[..seat.find("\n}").expect("its end")];
        assert!(seat.contains("key_package_identity(") && seat.contains("id.device == device"), "meeting knock's seat");
    }

    /// L4: the live node shows a DM only after its signature verified. A decrypted
    /// payload that was not an envelope used to reach the UI as an unsigned,
    /// unblocked "legacy" DM.
    #[test]
    fn a_dm_reaches_the_ui_only_after_its_signature_verifies() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/swarm.rs");
        let swarm = std::fs::read_to_string(path).expect("read swarm.rs");
        let emits: Vec<usize> = swarm.match_indices("NetworkEvent::MessageReceived {").map(|(i, _)| i).collect();
        assert_eq!(emits.len(), 2, "swarm.rs shows a DM from two places, the verified arm and a photo's own header");
        let head = &swarm[..emits[0]];
        let arm = head.rfind("Ok(MessageEnvelope::DirectMessage { inner }) => {").expect("DM arm");
        let verify = head.rfind("verify_message_signature_v2(").expect("DM verification");
        assert!(verify > arm, "the DM arm verifies before it emits");

        // The header's: only under the row the verified signature let in, never a
        // sibling's, whose signature is waived.
        let head = &swarm[..emits[1]];
        let arm = head.rfind("Ok(MessageEnvelope::FileHeader { inner }) => {").expect("FileHeader arm");
        let judged = head.rfind("let sentinel_sig_ok = if from_sibling {").expect("the header's signature check");
        let verified = head.rfind(").is_acceptable()").expect("the verdict");
        let gate = head.rfind("&& sentinel_sig_ok").expect("the row's gate");
        let row = head.rfind("let inserted = store.insert_dm(").expect("the row");
        let news = head.rfind("if inserted && !from_sibling {").expect("the emit's gate");
        assert!(
            [arm, judged, verified, gate, row, news].is_sorted(),
            "a photo's header is announced only for the row its verified signature made"
        );
        assert!(!head[news..].contains("}\n"), "the emit sits inside its gate");
    }

    /// C2: MLS proves only that a member of THIS group sent an envelope, so it must
    /// name this group's server, a subgroup carries only its own channel, a
    /// restricted channel's content comes only through its subgroup, and DMs never
    /// ride a group. Presence and typing for a restricted channel still ride the
    /// server-wide group by design.
    #[test]
    fn authz_mls_envelope_must_fit_the_group_that_decrypted_it() {
        let restricted = |cid: &str| cid == "staff";
        let fits = |env: &MessageEnvelope, sid: &str, group_cid: Option<&str>| {
            mls_envelope_fits_group(env, sid, group_cid, restricted)
        };
        let post = |sid: &str, cid: &str| MessageEnvelope::ChannelMessage {
            inner: Box::new(ChannelMessagePayload {
                sid: sid.into(), cid: cid.into(), text: "hi".into(), ts: 1, sig: None, pk: None,
                mid: Some("m".into()), reply_to: None, file_id: None, link_preview: None,
                order_us: Some(1_000), album: None, dev: None, blob_pin: None, msg_ext: None
            }),
        };

        assert!(!fits(&post("other-server", "general"), "srv", None), "another server's channel");
        assert!(!fits(&post("srv", "staff"), "srv", None), "restricted content outside its subgroup");
        assert!(fits(&post("srv", "staff"), "srv", Some("staff")));
        assert!(!fits(&post("srv", "general"), "srv", Some("staff")), "a subgroup carries only its channel");
        assert!(fits(&post("srv", "general"), "srv", None));

        let op = MessageEnvelope::CrdtOp { sid: "srv".into(), op_json: "{}".into() };
        assert!(!fits(&op, "conf:meeting", None), "a conference group naming a real server");
        assert!(fits(&op, "srv", None));
        assert!(!fits(&op, "srv", Some("staff")), "server-wide traffic in a subgroup");

        let join = |sid: &str| MessageEnvelope::VoiceChannelJoin { sid: sid.into(), cid: "main".into() };
        assert!(!fits(&join("conf:meeting"), "srv", None), "a meeting joined through a server group");
        let typing = MessageEnvelope::Typing { sid: "srv".into(), cid: "staff".into() };
        assert!(fits(&typing, "srv", None), "typing rides the server group by design");

        let dm_edit = MessageEnvelope::EditMessage {
            mid: "m".into(), text: "x".into(), ts: 1, sig: None, pk: None, sid: None, cid: None, dev: None,
        };
        assert!(!fits(&dm_edit, "srv", None));
        assert!(!fits(&MessageEnvelope::SessionAck, "srv", None));
    }

    /// C7: a message dated more than ten minutes past our clock never verifies, so
    /// nobody can pin a post below everything that follows it.
    #[test]
    fn message_dated_past_our_clock_never_verifies() {
        let a = kp(32);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let extras = SignedExtras { mid: Some("m"), ..SignedExtras::default() };
        let now = super::super::types::now_ms();
        let check = |ts: i64, edited_at: Option<i64>| {
            let signed = edited_at.unwrap_or(ts);
            let (sig, pk) = sign_message_versioned(&a, &a_pk, "ch", "s:c", &a_id, signed, &extras, "hi");
            let live = verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "ch", "s:c", signed, &extras, "hi", &mut PkCache::new(),
            );
            let synced = check_backfill_signature(
                &a_id, "ch", "s:c", ts, edited_at, &extras, "hi", sig.as_deref(), pk.as_deref(), &mut PkCache::new(),
            );
            (live, synced)
        };
        assert_eq!(check(now + 60_000, None), (true, BackfillSig::Valid));
        assert_eq!(check(now + MAX_FUTURE_SKEW_MS + 60_000, None), (false, BackfillSig::FutureDated));
        assert_eq!(
            check(now + MAX_FUTURE_SKEW_MS + 60_000, Some(now)).1,
            BackfillSig::FutureDated,
            "an honest-looking edit stamp does not carry a future-dated row",
        );
        assert!(!BackfillSig::FutureDated.is_acceptable());
    }

    /// C11: a body over the protocol limit never verifies, live or backfilled, so
    /// every receive path drops it whole. A full composer of Cyrillic (8,000 bytes)
    /// used to be clipped at 4,000 bytes and then failed its own signature.
    #[test]
    fn message_over_the_size_limit_never_verifies() {
        let a = kp(31);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let extras = SignedExtras { mid: Some("m"), ..SignedExtras::default() };
        let check = |text: &str| {
            let (sig, pk) = sign_message_versioned(&a, &a_pk, "dm", "them", &a_id, 1_000, &extras, text);
            let live = verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "dm", "them", 1_000, &extras, text, &mut PkCache::new(),
            );
            let synced = check_backfill_signature(
                &a_id, "dm", "them", 1_000, None, &extras, text, sig.as_deref(), pk.as_deref(), &mut PkCache::new(),
            );
            (live, synced)
        };

        assert_eq!(check(&"я".repeat(4_000)), (true, BackfillSig::Valid));
        assert_eq!(check(&"é".repeat(MAX_MESSAGE_BYTES / 2)), (true, BackfillSig::Valid));
        let over = format!("{}!", "é".repeat(MAX_MESSAGE_BYTES / 2));
        assert_eq!(check(&over), (false, BackfillSig::Oversized));
        assert!(!BackfillSig::Oversized.is_acceptable());
        assert_eq!(
            check_backfill_signature(&a_id, "dm", "them", 1_000, None, &extras, &over, None, None, &mut PkCache::new()),
            BackfillSig::Oversized,
            "an unsigned oversized item is refused for its size",
        );
    }
    // md-sibling
    /// A friend list with many large rosters goes out in frames that each fit the
    /// budget, every friend once and in order, with removals and blocks in the first.
    #[test]
    fn md_a_friend_list_is_split_into_frames_within_the_budget() {
        let roster = |tag: usize| crate::identity::roster::Roster { master: format!("{tag}{}", "r".repeat(150_000)), ..Default::default() };
        let friends: Vec<FriendListEntry> = (0..9)
            .map(|i| FriendListEntry { peer_id: format!("friend-{i}"), status: "accepted".into(), direction: String::new(), requested_at: i, accepted_at: None, roster: Some(roster(i as usize)) })
            .chain((9..12).map(|i| FriendListEntry { peer_id: format!("friend-{i}"), status: "accepted".into(), direction: String::new(), requested_at: i, accepted_at: None, roster: None }))
            .collect();
        let removed = vec![FriendRemoval { peer_id: "gone".into(), at: 5, theirs: None }];
        let blocks = vec![BlockEntry { peer_id: "blocked".into(), blocked: true, at: 6 }];
        let frames = friend_list_frames(friends, removed, blocks);
        assert!(frames.len() >= 3, "nine rosters of 150 KB rode {} frame(s)", frames.len());
        let mut seen = Vec::new();
        for (i, frame) in frames.iter().enumerate() {
            let HavenMessage::FriendListSync { friends, removed, blocks } = frame else { panic!("not a friend list") };
            let bytes: usize = friends.iter().map(|f| serde_json::to_vec(f).unwrap().len()).sum();
            assert!(bytes <= FRIEND_LIST_FRAME_BUDGET, "frame {i} carries {bytes} bytes of friends");
            assert_eq!(i == 0, !removed.is_empty() && !blocks.is_empty(), "removals and blocks ride the first frame only");
            seen.extend(friends.iter().map(|f| f.peer_id.clone()));
        }
        assert_eq!(seen, (0..12).map(|i| format!("friend-{i}")).collect::<Vec<_>>(), "every friend once, in order");
        let empty = friend_list_frames(Vec::new(), vec![FriendRemoval { peer_id: "gone".into(), at: 5, theirs: None }], Vec::new());
        assert_eq!(empty.len(), 1, "removals alone still go out");

        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("md_frames.db").to_str().unwrap().to_string();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::migrate_auto_vacuum_once(&db, &pass).unwrap();
        let store = crate::storage::MessageStore::open(&db, &pass).unwrap();
        for (master, at) in [("old", 100), ("newest", 300), ("middle", 200)] {
            store.save_device_list(master, "{}", 1, &[], at).unwrap();
        }
        let mut ordered: Vec<FriendListEntry> = ["none", "old", "newest", "middle"]
            .into_iter()
            .map(|p| FriendListEntry { peer_id: p.into(), ..Default::default() })
            .collect();
        newest_rosters_first(&store, &mut ordered);
        let order: Vec<&str> = ordered.iter().map(|f| f.peer_id.as_str()).collect();
        assert_eq!(order, ["newest", "middle", "old", "none"], "the newest-changed rosters go first");
    }

    // md-mls-2

    /// A repair of our leaf is asked, and its KeyPackage minted, only where we may hold
    /// that leaf (a member, not banned, able to see a subgroup's channel) and the member
    /// asked is reachable: an ask that cannot go out would mint again every tick.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn a_leaf_repair_mints_nothing_it_may_not_ask_or_cannot_send() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::server_state::{ChannelVisibility, MemberInfo, ServerState};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("lr.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[44; 32]);
        let me = kp.peer_id();
        let mut mls = MlsManager::new(&kp, &kp).unwrap();
        mls.create_group("lr_srv").unwrap();
        let mut state = ServerState::new("lr_srv".into(), "s".into(), "lr_owner".into());
        for m in ["lr_owner", me.as_str()] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        let restricted = state.channels.keys().next().unwrap().clone();
        state.channels.get_mut(&restricted).unwrap().visibility = ChannelVisibility::AdminPlus;
        let subgroup = crate::crypto::subgroup_id("lr_srv", &restricted);
        mls.create_group(&subgroup).unwrap();
        let online = make_room_peers(&[("lr_srv", &["lr_owner"])]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let ask = |mls: &MlsManager, state: &ServerState, rooms: &HashMap<String, HashSet<String>>, group: &str| {
            ask_leaf_repair(mls, &store, &tx, rooms, state, &mut HashMap::new(), group, &me)
        };
        let minted = |mls: &MlsManager| mls.discard_stale_key_packages(std::time::Duration::ZERO);

        assert!(!ask(&mls, &state, &HashMap::new(), "lr_srv"), "asked nobody online");
        assert!(!ask(&mls, &state, &online, &subgroup), "asked for a seat in a channel we cannot see");
        let mut banned = state.clone();
        let hlc = banned.hlc.as_mut().unwrap().now();
        banned.banned_members.insert(me.clone(), AdminLwwReg::new(true, hlc, 2));
        assert!(!ask(&mls, &banned, &online, "lr_srv"), "a banned member asked");
        let mut gone = state.clone();
        gone.members.remove(&me);
        assert!(!ask(&mls, &gone, &online, "lr_srv"), "a non-member asked");
        assert_eq!(minted(&mls), 0, "a KeyPackage was minted for an ask that never went out");
        assert!(rx.try_recv().is_err());

        assert!(ask(&mls, &state, &online, "lr_srv"));
        assert_eq!(minted(&mls), 1);
        assert!(matches!(rx.try_recv(), Ok(super::super::ws_client::WsCommand::Carry { device, .. }) if device == "lr_owner"), "carried to the owner");
        super::super::resolver::clear_all();
    }

    // md-review-mls-2

    /// A Welcome held for our view to catch up is the repair already on its way. The
    /// throttle runs 60 s from the ask, the hold 60 s from the Welcome's later arrival,
    /// so a spent catch-up in between must not mint the KeyPackage of a second repair.
    /// `seat()` cannot say it here: we still hold the stale group the Welcome replaces.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn md_review_mls_2_no_second_leaf_repair_while_the_first_ones_welcome_waits() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        use crate::identity::native_identity::NativeKeypair;
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("rw.db").to_str().unwrap().to_string();
        let pass = "ce".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let (my_dev, my_master) = (NativeKeypair::from_secret_bytes(&[45; 32]), NativeKeypair::from_secret_bytes(&[46; 32]));
        let me = my_master.peer_id();
        let mut mls = MlsManager::new(&my_dev, &my_master).unwrap();
        mls.create_group("rw_srv").unwrap();
        let (o_dev, o_master) = (NativeKeypair::from_secret_bytes(&[47; 32]), NativeKeypair::from_secret_bytes(&[48; 32]));
        let mut owner = MlsManager::new(&o_dev, &o_master).unwrap();
        owner.create_group("rw_srv").unwrap();
        let (_, welcome) = owner.add_member("rw_srv", &mint_key_package(&mls, &store).unwrap()).unwrap();
        owner.merge_pending_commit("rw_srv").unwrap();
        assert_eq!(
            mls.join_from_welcome_judged("rw_srv", &welcome, |_| crate::crypto::Verdict::Hold("roster".into())).unwrap(),
            crate::crypto::Verdict::Hold("roster".into()),
        );
        let mut state = ServerState::new("rw_srv".into(), "s".into(), "rw_owner".into());
        for m in ["rw_owner", me.as_str()] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        let online = make_room_peers(&[("rw_srv", &["rw_owner"])]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let before = mls.discard_stale_key_packages(std::time::Duration::from_secs(3600));
        let asked = ask_leaf_repair(&mls, &store, &tx, &online, &state, &mut HashMap::new(), "rw_srv", &me);
        let minted = mls.discard_stale_key_packages(std::time::Duration::ZERO);
        assert!(!asked && minted == 0 && rx.try_recv().is_err(),
            "a second repair was asked (minted {minted}, before {before}) while the first one's Welcome waits");
        super::super::resolver::clear_all();
    }

    /// t14-mlsjoin r3: an owner device whose walk heard Cannot while no sibling was
    /// online asks its siblings once one is, and ends the walk: left stepping, the batch
    /// tick would call it again, and mint, every two seconds.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn an_owner_device_that_asks_its_siblings_ends_its_walk() {
        use crate::crdt::server_state::ServerState;
        use crate::identity::native_identity::NativeKeypair;
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("sib.db").to_str().unwrap().to_string();
        let pass = "cf".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let (dev, master, sib) = (
            NativeKeypair::from_secret_bytes(&[61; 32]),
            NativeKeypair::from_secret_bytes(&[62; 32]),
            NativeKeypair::from_secret_bytes(&[63; 32]),
        );
        let (me, my_dev, sib) = (master.peer_id(), dev.peer_id(), sib.peer_id());
        super::super::resolver::update_many(&me, [my_dev.as_str(), sib.as_str()]);
        let mls = MlsManager::new(&dev, &master).unwrap();
        let sid = "0123456789abcdef0123456789abcdef01234567";
        let state = ServerState::new(sid.into(), "s".into(), me.clone());
        mls.lead.note_walk_ask(sid, "x", vec!["x-d".into()], b"pkg".to_vec(), false, super::super::standing::membership_span(&state, &me));
        assert!(mls.lead.note_ack(sid, "x-d", &super::super::standing::package_tag(b"pkg"), super::super::standing::KpOutcome::Cannot));
        assert!(mls.lead.walk_step_due(sid), "precondition: the walk steps on");
        let rooms = make_room_peers(&[(sid, &[sib.as_str()])]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(request_server_leaf(&mls, &store, &tx, &rooms, &state, sid, &me, &my_dev));
        assert!(matches!(rx.try_recv(), Ok(super::super::ws_client::WsCommand::Carry { device, .. }) if device == sib), "carried to the sibling");
        assert!(!mls.lead.walk_step_due(sid), "the walk still steps, so the next tick mints again");
        assert_eq!(mls.discard_stale_key_packages(std::time::Duration::ZERO), 1);
        super::super::resolver::clear_all();
    }

    /// t14-mlsjoin r3: the H1b gate judges a KeyPackage request against the walk of our
    /// current membership, never a target left from one we since left or lost.
    #[test]
    fn a_leafless_device_judges_a_request_by_its_current_walk_only() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[64; 32]);
        let mls = MlsManager::new(&kp, &kp).unwrap();
        let sid = "0123456789abcdef0123456789abcdef01234567";
        let mut state = ServerState::new(sid.into(), "s".into(), "h1own".into());
        for m in ["h1mem", "h1zz", "h1me"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        let rooms = make_room_peers(&[(sid, &["h1own"])]);
        let span = super::super::standing::membership_span(&state, "h1me");
        mls.lead.note_walk_ask(sid, "h1zz", vec!["h1zz".into()], b"pkg".to_vec(), false, span + 1);
        assert!(
            !leafless_may_answer_request(&mls, &state, sid, None, "h1me", &rooms, "h1mem"),
            "a member below our current target was answered on an old walk's target",
        );
        mls.lead.note_walk_ask(sid, "h1zz", vec!["h1zz".into()], b"pkg".to_vec(), false, span);
        assert!(leafless_may_answer_request(&mls, &state, sid, None, "h1me", &rooms, "h1mem"), "control: at or above our target");
    }

    struct A15KnobsOff(Vec<(super::super::standing::knobs::Knob, String)>);
    impl Drop for A15KnobsOff {
        fn drop(&mut self) {
            for (k, d) in &self.0 {
                super::super::standing::knobs::set(*k, d, false);
            }
        }
    }

    /// a15-leader: in an anchored group whose tree shows our own leaf declaring the tally
    /// and the owner's not, the owner online with its leaf leads, and our probe asks it.
    /// Offline, or online only through a device without a leaf, it answers nothing for
    /// the group and nobody else is asked.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn an_epoch_probe_asks_the_owner_whose_leaf_predates_the_tally() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        use crate::identity::native_identity::NativeKeypair;
        use super::super::standing::knobs::{self, Knob};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("pb.db").to_str().unwrap().to_string();
        let pass = "d1".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let sid = "135135135135135135135135135135135135135a";
        let kp = |b: u8| NativeKeypair::from_secret_bytes(&[b; 32]);
        let (me_dev, me_master, o_dev, o_master) = (kp(171), kp(172), kp(173), kp(174));
        let (my_dev, me, owners_dev, owner) = (me_dev.peer_id(), me_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        let owners_other = kp(175).peer_id();
        // A group founded before 0.14 that seated the owner's 0.12.2 leaf.
        let _off = A15KnobsOff(vec![(Knob::NoRatchet, my_dev.clone()), (Knob::OldLeaf, owners_dev.clone())]);
        knobs::set(Knob::NoRatchet, &my_dev, true);
        knobs::set(Knob::OldLeaf, &owners_dev, true);
        let mut mls = MlsManager::new(&me_dev, &me_master).unwrap();
        mls.create_group(sid).unwrap();
        let theirs = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.add_member(sid, &mint_key_package(&theirs, &store).unwrap()).unwrap();
        mls.merge_pending_commit(sid).unwrap();
        super::super::resolver::update_many(&owner, [owners_dev.as_str(), owners_other.as_str()]);
        let mut state = ServerState::new(sid.into(), "s".into(), owner.clone());
        for m in [&owner, &me] {
            state.members.insert(m.clone(), MemberInfo { peer_id: m.clone(), display_name: m.clone() });
        }
        let rooms = |devices: &[&str]| make_room_peers(&[(sid, devices)]);
        let online = rooms(&[&my_dev, &owners_dev]);
        let lead = responder_view(&mls, &state, sid, None);
        assert!(lead.rule.on(), "precondition: standing");
        assert_eq!(mls.leaf_records(sid).iter().filter(|r| !r.declares).count(), 1, "precondition: only the owner's leaf is old");
        assert_eq!(epoch_catchup_responder(&state, None, &me, &online, &me, &lead), Some(owner.clone()), "the owner answers");
        assert_eq!(group_authority(&state, None, &me, &online, &lead), Some(owner.clone()), "the owner leads");
        assert!(may_repair_our_leaf(&state, None, &me, &online, &owner, &lead));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let probe = |rooms: &HashMap<String, HashSet<String>>| send_epoch_probe(&mls, &tx, rooms, &state, sid, None, &me, &mut HashMap::new());
        assert!(!probe(&rooms(&[&my_dev])), "the owner offline");
        assert!(!probe(&rooms(&[&my_dev, &owners_other])), "the owner online only through a device without a leaf");
        assert!(rx.try_recv().is_err());
        assert!(probe(&online), "the owner was probed");
        match rx.try_recv() {
            Ok(super::super::ws_client::WsCommand::SendDirect { target_peer, data, .. }) => {
                assert_eq!(target_peer, owners_dev);
                assert!(matches!(
                    serde_json::from_slice::<HavenMessage>(&data),
                    Ok(HavenMessage::MlsEpochProbe { answer: false, epoch_auth: Some(_), .. })
                ));
            }
            other => panic!("expected a probe to the owner's device, got {other:?}"),
        }
        super::super::resolver::clear_all();
    }

    /// a15-leader (#135, the 0.14 dead end): two copies of a fork whose trees each show
    /// only their own leaf declaring the tally elect one leader, the first by standing (here
    /// the lower id), from the CRDT and presence alone. The follower's copy names the leader
    /// as its catch-up responder, who may repair it, and defers to the leader's copy of the
    /// fork; the leader's copy names itself the authority, so it never defers to the
    /// follower's. Each layer that once read the tree's declarations (`Rule::admits`, the
    /// responder's fitness) alone would leave the follower's election empty.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)] // the resolver is process-global
    async fn both_copies_of_a_fork_elect_one_leader_whatever_their_trees_declare() {
        use crate::crdt::server_state::{MemberInfo, ServerState};
        use crate::identity::native_identity::NativeKeypair;
        use super::super::standing::knobs::{self, Knob};
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("hl.db").to_str().unwrap().to_string();
        let pass = "d2".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let sid = "135135135135135135135135135135135135135b";
        let kp = |b: u8| NativeKeypair::from_secret_bytes(&[b; 32]);
        // Leader = the lower master id: both are plain members with no record.
        let mut pair = [(kp(181), kp(182)), (kp(183), kp(184))];
        pair.sort_by_key(|(_, m)| m.peer_id());
        let [(l_dev, l_master), (f_dev, f_master)] = pair;
        let (ld, lm, fd, fm) = (l_dev.peer_id(), l_master.peer_id(), f_dev.peer_id(), f_master.peer_id());
        let owner = kp(186).peer_id();
        super::super::resolver::update_many(&lm, [ld.as_str()]);
        super::super::resolver::update_many(&fm, [fd.as_str()]);
        let mut state = ServerState::new(sid.into(), "s".into(), owner.clone());
        for m in [&owner, &lm, &fm] {
            state.members.insert(m.clone(), MemberInfo { peer_id: m.clone(), display_name: m.clone() });
        }
        let online = make_room_peers(&[(sid, &[&ld, &fd])]);
        // One copy per side, founded by its own device, seating the other's old leaf.
        let copy = |us: (&NativeKeypair, &NativeKeypair), other: (&NativeKeypair, &NativeKeypair)| {
            let (us_dev, other_dev) = (us.0.peer_id(), other.0.peer_id());
            let _off = A15KnobsOff(vec![(Knob::NoRatchet, us_dev.clone()), (Knob::OldLeaf, other_dev.clone())]);
            knobs::set(Knob::NoRatchet, &us_dev, true);
            knobs::set(Knob::OldLeaf, &other_dev, true);
            let mut mls = MlsManager::new(us.0, us.1).unwrap();
            mls.create_group(sid).unwrap();
            mls.add_member(sid, &mint_key_package(&MlsManager::new(other.0, other.1).unwrap(), &store).unwrap()).unwrap();
            mls.merge_pending_commit(sid).unwrap();
            let undeclared: Vec<String> =
                mls.leaf_records(sid).iter().filter(|r| !r.declares).filter_map(|r| r.identity.as_ref().map(|i| i.device.clone())).collect();
            assert_eq!(undeclared, vec![other_dev], "precondition: only the other side's leaf is old here");
            mls
        };
        let at_leader = copy((&l_dev, &l_master), (&f_dev, &f_master));
        let at_follower = copy((&f_dev, &f_master), (&l_dev, &l_master));
        let (lead_l, lead_f) = (responder_view(&at_leader, &state, sid, None), responder_view(&at_follower, &state, sid, None));
        assert!(lead_l.rule.on() && lead_f.rule.on(), "precondition: standing");

        assert_eq!(group_authority(&state, None, &fm, &online, &lead_f), Some(lm.clone()), "the follower's copy: the leader leads");
        assert_eq!(group_authority(&state, None, &lm, &online, &lead_l), Some(lm.clone()), "the leader's copy: it leads");
        assert_eq!(epoch_catchup_responder(&state, None, &fm, &online, &fm, &lead_f), Some(lm.clone()), "the follower asks the leader");
        assert_eq!(epoch_catchup_responder(&state, None, &lm, &online, &lm, &lead_l), Some(fm.clone()), "the leader, behind, asks the next one");
        assert!(may_repair_our_leaf(&state, None, &fm, &online, &lm, &lead_f), "the leader may repair the follower");
        assert!(is_authoritys_acting_device(&state, None, &fm, &online, &ld, &lead_f.rule), "the follower defers to the leader's copy");
        assert!(!is_authoritys_acting_device(&state, None, &lm, &online, &fd, &lead_l.rule), "the leader never defers to the follower's");

        // Both probe across: the follower's probe reaches the leader's device.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(send_epoch_probe(&at_follower, &tx, &online, &state, sid, None, &fm, &mut HashMap::new()));
        assert!(matches!(rx.try_recv(), Ok(super::super::ws_client::WsCommand::SendDirect { target_peer, .. }) if target_peer == ld));
        // The leader offline: the follower's copy has nobody else to ask.
        let alone = make_room_peers(&[(sid, &[&fd])]);
        assert_eq!(epoch_catchup_responder(&state, None, &fm, &alone, &fm, &lead_f), None);
        super::super::resolver::clear_all();
    }
}

/// A failed MLS save took its rows off the changed list: the next one writes the store whole.
#[cfg(test)]
mod t14_deny_batch_tick {
    use super::*;

    #[test]
    fn a_frozen_group_keeps_its_queued_key_package_until_the_lift() {
        let (mut mls, _) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        let mut key_packages: HashMap<String, Vec<(String, Vec<u8>)>> = HashMap::from([
            ("aa11".to_string(), vec![("12D3KooWJoiner".to_string(), vec![7u8; 4])]),
            ("bb22".to_string(), vec![("12D3KooWOther".to_string(), vec![8u8; 4])]),
        ]);
        let mut removals: HashMap<String, Vec<String>> =
            HashMap::from([("aa11#chan".to_string(), vec!["12D3KooWGone".to_string()])]);
        let no_turn = |_: &mut MlsManager, _: &str| false;
        assert!(batch_commit_groups(&removals, &key_packages, false, &mut mls, no_turn).is_empty());

        mls.set_frozen(["AA11".to_string()]);
        let groups = batch_commit_groups(&removals, &key_packages, true, &mut mls, no_turn);
        assert_eq!(groups, vec!["bb22".to_string()], "a frozen server and its subgroup take no turn");
        for g in &groups {
            key_packages.remove(g);
            removals.remove(g);
        }
        assert!(key_packages.contains_key("aa11"), "the frozen group's KeyPackage was popped and lost");
        assert!(removals.contains_key("aa11#chan"), "the frozen subgroup's removal was popped");

        mls.set_frozen(Vec::new());
        assert_eq!(
            batch_commit_groups(&removals, &key_packages, true, &mut mls, no_turn),
            vec!["aa11".to_string(), "aa11#chan".to_string()],
            "after the lift the kept queues commit"
        );
        let blocked = |_: &mut MlsManager, g: &str| g == "aa11";
        assert_eq!(batch_commit_groups(&removals, &key_packages, true, &mut mls, blocked), vec!["aa11#chan".to_string()]);
    }
}

#[cfg(test)]
mod g13_mls_saves {
    use super::*;

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn after_a_failed_save_the_next_one_is_whole() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("m.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        crate::storage::MessageStore::open(&path, &pass).unwrap();
        let store = CryptoStore::open(path.clone(), pass.clone()).unwrap();
        let (mut mls, _) = crate::crypto::mls_manager_test_keys::bound(1, 2);
        mls.create_group("srv").unwrap();
        let soon = std::time::Duration::from_secs(10);
        assert_eq!(persist_mls_state_awaited(&mls, &store).settled(soon).await, crate::crypto::Saved::Stored);
        let stored = || crate::storage::MessageStore::open(&path, &pass).unwrap().load_mls_rows().unwrap().len();
        let all = stored();
        assert!(all > 0);
        crate::storage::MessageStore::open(&path, &pass).unwrap().delete_mls_rows_for_test();
        store.want_mls_resync();
        mls.encrypt("srv", b"x").unwrap();
        assert_eq!(persist_mls_state_awaited(&mls, &store).settled(soon).await, crate::crypto::Saved::Stored);
        assert_eq!(stored(), all, "the save after a failure wrote only what changed");
    }
}

/// Unit 3 (design g13w2-f): with the gate off every election is byte for byte the 0.12.2
/// one. The `old_*` functions are frozen copies of the 0.12.2 bodies.
#[cfg(test)]
mod standing_golden_tests {
    use super::*;
    use crate::crdt::server_state::{MemberInfo, ServerState};
    use std::collections::HashSet;

    type Peers = HashMap<String, HashSet<String>>;

    fn old_elect_server_coordinator(server: &ServerState, mls_members: &[String], local_peer: &str, peers: &Peers) -> Option<String> {
        let owner = server.members.keys().find(|m| {
            server.roles.get(*m).map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner).unwrap_or(false)
        });
        if let Some(owner) = owner {
            let owner_online = owner.as_str() == local_peer || peer_is_reachable(peers, owner);
            let owner_is_candidate = mls_members.iter().any(|p| super::super::resolver::same_identity(p, owner));
            if owner_online && owner_is_candidate {
                return Some(owner.clone());
            }
        }
        elect_coordinator(mls_members, local_peer, peers)
    }

    fn old_elect_subgroup_coordinator(server: &ServerState, channel_id: &str, local_peer: &str, peers: &Peers) -> Option<String> {
        let owner = server.members.keys().find(|m| {
            server.roles.get(*m).map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner).unwrap_or(false)
        });
        if let Some(owner) = owner
            && (owner.as_str() == local_peer || peer_is_reachable(peers, owner))
        {
            return Some(owner.clone());
        }
        let mut masters: Vec<String> = server
            .members
            .keys()
            .filter(|m| server.can_see_channel(m, channel_id))
            .filter(|m| m.as_str() == local_peer || peer_is_reachable(peers, m))
            .cloned()
            .collect();
        masters.sort();
        masters.dedup();
        masters.into_iter().next()
    }

    fn old_fit_coordinator(elected: Option<String>, members: &[String], local_peer: &str, peers: &Peers, unfit: &HashSet<String>) -> Option<String> {
        let elected = elected?;
        if !unfit.iter().any(|m| super::super::resolver::same_identity(m, &elected)) {
            return Some(elected);
        }
        online_master_identities(members, local_peer, peers)
            .into_iter()
            .find(|m| !unfit.iter().any(|u| super::super::resolver::same_identity(u, m)))
            .or(Some(elected))
    }

    fn old_group_authority(state: &ServerState, channel_id: Option<&str>, local_peer: &str, peers: &Peers, unfit: &HashSet<String>) -> Option<String> {
        match channel_id {
            Some(cid) => old_elect_subgroup_coordinator(state, cid, local_peer, peers).filter(|c| !unfit.contains(c)),
            None => {
                let owner = state.members.keys().find(|m| {
                    state.roles.get(*m).map(|r| *r.read() == crate::crdt::operations::MemberRole::Owner).unwrap_or(false)
                });
                if let Some(owner) = owner
                    && (owner.as_str() == local_peer || peer_is_reachable(peers, owner))
                {
                    return Some(owner.clone());
                }
                let members: Vec<String> = state.members.keys().filter(|m| !unfit.contains(*m)).cloned().collect();
                elect_coordinator(&members, local_peer, peers).filter(|c| !unfit.contains(c))
            }
        }
    }

    fn old_epoch_catchup_responder(
        state: &ServerState,
        channel_id: Option<&str>,
        local_peer: &str,
        peers: &Peers,
        behind: &str,
        unfit: &HashSet<String>,
    ) -> Option<String> {
        let authority = old_group_authority(state, channel_id, local_peer, peers, unfit);
        if let Some(a) = &authority
            && !super::super::resolver::same_identity(a, behind)
        {
            return authority;
        }
        let candidates: Vec<String> = state
            .members
            .keys()
            .filter(|m| !super::super::resolver::same_identity(m, behind) && !unfit.contains(*m))
            .filter(|m| match channel_id {
                Some(cid) => state.can_see_channel(m, cid),
                None => true,
            })
            .cloned()
            .collect();
        online_master_identities(&candidates, local_peer, peers).into_iter().find(|c| !super::super::resolver::same_identity(c, behind))
    }

    fn old_may_repair_our_leaf(state: &ServerState, channel_id: Option<&str>, local_peer: &str, peers: &Peers, requester: &str, unfit: &HashSet<String>) -> bool {
        let is_owner = state.roles.get(requester).is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner);
        let named = |elected: Option<String>| elected.is_some_and(|e| super::super::resolver::same_identity(&e, requester));
        is_owner
            || named(old_epoch_catchup_responder(state, channel_id, local_peer, peers, local_peer, unfit))
            || channel_id.is_some_and(|cid| named(old_elect_subgroup_coordinator(state, cid, local_peer, peers).filter(|c| !unfit.contains(c))))
    }

    struct Lcg(u64);
    impl Lcg {
        fn next(&mut self) -> u64 {
            self.0 = self.0.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            self.0 >> 33
        }
        fn pick<'a>(&mut self, of: &'a [String]) -> &'a String {
            &of[(self.next() as usize) % of.len()]
        }
        fn subset(&mut self, of: &[String]) -> Vec<String> {
            of.iter().filter(|_| self.next().is_multiple_of(2)).cloned().collect()
        }
    }

    /// Under standing the fallback past an unfit coordinator and the server election
    /// pick the first by standing among online leaf holders, never the lowest id.
    #[test]
    fn standing_sites_pick_the_highest_standing_leaf_holder() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::operations::MemberRole;
        let mut state = ServerState::new("0123456789abcdef0123456789abcdef01234567".into(), "s".into(), "own".into());
        for m in ["own", "p0", "p1", "unfit"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        state.roles.insert("p1".into(), AdminLwwReg::new(MemberRole::Admin, crate::crdt::hlc::HlcTimestamp::zero("a"), 3));
        let leaves: HashMap<String, String> = ["own", "p0", "p1", "unfit"].iter().map(|m| (m.to_string(), m.to_string())).collect();
        let on = Rule::Standing(Some(super::super::standing::Holders { leaves, ..Default::default() }));
        let members: Vec<String> = ["p0", "p1", "unfit"].iter().map(|m| m.to_string()).collect();
        let peers: Peers = [("room".to_string(), members.iter().cloned().collect())].into();
        let unfit: HashSet<String> = ["unfit".to_string()].into();
        assert_eq!(fit_coordinator(Some("unfit".into()), &members, "zz", &peers, &unfit, &state, &on).as_deref(), Some("p1"));
        assert_eq!(fit_coordinator(Some("unfit".into()), &members, "zz", &peers, &unfit, &state, &Rule::Old).as_deref(), Some("p0"));
        assert_eq!(elect_server_coordinator(&state, &members, "zz", &peers, &on).as_deref(), Some("p1"));
        assert_eq!(elect_server_coordinator(&state, &members, "zz", &peers, &Rule::Old).as_deref(), Some("p0"));
    }

    /// An owner our probes found silent holds no copy to commit from: it neither leads
    /// the server election nor stands in its fallback, while heard it leads as before,
    /// and the owner's own device never passes over itself.
    #[test]
    fn a_silent_owner_neither_leads_nor_stands_in_the_server_election() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::operations::MemberRole;
        let mut state = ServerState::new("0123456789abcdef0123456789abcdef01234567".into(), "s".into(), "own".into());
        for m in ["own", "p0", "p1"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        state.roles.insert("p1".into(), AdminLwwReg::new(MemberRole::Admin, crate::crdt::hlc::HlcTimestamp::zero("a"), 3));
        let leaves: HashMap<String, String> = ["own", "p0", "p1"].iter().map(|m| (m.to_string(), m.to_string())).collect();
        use super::super::standing::Holders;
        let heard = Holders::from(leaves);
        let silent = Holders { silent: ["own".to_string()].into(), ..heard.clone() };
        let (heard, silent) = (Rule::Standing(Some(heard)), Rule::Standing(Some(silent)));
        let members: Vec<String> = ["own", "p0", "p1"].iter().map(|m| m.to_string()).collect();
        let peers: Peers = [("room".to_string(), members.iter().cloned().collect())].into();
        assert!(silent.silent("own") && !heard.silent("own"));
        assert_eq!(elect_server_coordinator(&state, &members, "p0", &peers, &heard).as_deref(), Some("own"));
        assert_eq!(elect_server_coordinator(&state, &members, "p0", &peers, &silent).as_deref(), Some("p1"), "the silent owner still leads");
        assert_eq!(elect_server_coordinator(&state, &members, "own", &peers, &silent).as_deref(), Some("own"), "the owner passed over itself");
    }

    #[test]
    fn every_off_site_equals_the_0122_election() {
        let mut rng = Lcg(0x9e3779b97f4a7c15);
        let off = Rule::Old;
        for round in 0..3000 {
            let n = 2 + (rng.next() % 6) as usize;
            let mut masters: Vec<String> = (0..n).map(|_| format!("p{:03}", rng.next() % 1000)).collect::<HashSet<_>>().into_iter().collect();
            masters.sort();
            let owner = rng.pick(&masters).clone();
            let mut state = ServerState::new("0123456789abcdef0123456789abcdef01234567".into(), "s".into(), owner.clone());
            for m in &masters {
                state.members.insert(m.clone(), MemberInfo { peer_id: m.clone(), display_name: m.clone() });
            }
            if rng.next().is_multiple_of(4) {
                state.members.remove(&owner);
            }
            let cid = state.channels.keys().next().cloned().unwrap();
            let peers: Peers = [("room".to_string(), rng.subset(&masters).into_iter().collect())].into();
            let local = rng.pick(&masters).clone();
            let mls = rng.subset(&masters);
            let unfit: HashSet<String> = rng.subset(&masters).into_iter().collect();
            let lead = Lead { unfit: unfit.clone(), rule: Rule::Old, skipped: HashSet::new() };
            let behind = rng.pick(&masters).clone();
            let requester = rng.pick(&masters).clone();
            let ctx = format!("round {round}: masters {masters:?} owner {owner} local {local} peers {peers:?} mls {mls:?} unfit {unfit:?}");

            let elected = elect_server_coordinator(&state, &mls, &local, &peers, &off);
            assert_eq!(elected, old_elect_server_coordinator(&state, &mls, &local, &peers), "{ctx}");
            assert_eq!(
                fit_coordinator(elected.clone(), &mls, &local, &peers, &unfit, &state, &off),
                old_fit_coordinator(elected, &mls, &local, &peers, &unfit),
                "{ctx}",
            );
            assert_eq!(elect_by_rule(&state, &off, &mls, &local, &peers), elect_coordinator(&mls, &local, &peers), "{ctx}");
            assert_eq!(elect_subgroup_coordinator(&state, &cid, &local, &peers, &off), old_elect_subgroup_coordinator(&state, &cid, &local, &peers), "{ctx}");
            for ch in [None, Some(cid.as_str())] {
                assert_eq!(group_authority(&state, ch, &local, &peers, &lead), old_group_authority(&state, ch, &local, &peers, &unfit), "{ctx} {ch:?}");
                assert_eq!(
                    epoch_catchup_responder(&state, ch, &local, &peers, &behind, &lead),
                    old_epoch_catchup_responder(&state, ch, &local, &peers, &behind, &unfit),
                    "{ctx} {ch:?} behind {behind}",
                );
                assert_eq!(
                    may_repair_our_leaf(&state, ch, &local, &peers, &requester, &lead),
                    old_may_repair_our_leaf(&state, ch, &local, &peers, &requester, &unfit),
                    "{ctx} {ch:?} requester {requester}",
                );
            }
        }
    }

    /// A Legacy view of an on tree takes repairs from the owner alone.
    #[test]
    fn an_abstaining_view_takes_repairs_from_the_owner_alone() {
        let mut state = ServerState::new("0123456789abcdef0123456789abcdef".into(), "s".into(), "own".into());
        for m in ["own", "a", "b"] {
            state.members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }
        // The owner is away, so the old rule's responder is the lowest online id.
        let peers: Peers = [("room".to_string(), ["a", "b"].iter().map(|m| m.to_string()).collect())].into();
        let abstain = Lead { rule: Rule::Abstain, ..Default::default() };
        assert!(may_repair_our_leaf(&state, None, "b", &peers, "a", &Lead::default()), "control: the old rule names the lowest id");
        assert!(!may_repair_our_leaf(&state, None, "b", &peers, "a", &abstain));
        assert!(may_repair_our_leaf(&state, None, "b", &peers, "own", &abstain));
    }

    /// The stale-leaf ask goes to the authority first, then each other member by standing
    /// once, and stops after one pass: an authority that never answers (a 0.12.2 device
    /// drops a carried KeyPackage) does not end the asking, and nothing loops.
    #[test]
    fn a_stale_leaf_ask_walks_past_an_authority_that_never_answers() {
        let order = || vec!["own".to_string(), "adm".to_string(), "mem".to_string()];
        let ask = |asked: &[&str]| next_stale_ask_target(Some("adm".into()), order(), &asked.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        assert_eq!(ask(&[]).as_deref(), Some("adm"), "the authority first");
        assert_eq!(ask(&["adm"]).as_deref(), Some("own"), "then by standing");
        assert_eq!(ask(&["adm", "own"]).as_deref(), Some("mem"));
        assert_eq!(ask(&["adm", "own", "mem"]), None, "one pass per run");
        assert_eq!(next_stale_ask_target(None, order(), &[]).as_deref(), Some("own"), "no authority online");
    }

    /// Design ROSTER-CHECK MED-3: the one KeyPackage send path never hands a package to a
    /// foreign device the relay's copy has not confirmed, for every caller. A device not
    /// judged yet gets it once the answer counts it (a forward is sent once, so dropping
    /// it would strand the joiner), never when the answer leaves it out.
    #[test]
    fn no_key_package_reaches_a_foreign_device_the_relay_has_not_confirmed() {
        use crate::node::roster_check::{self, Placement};
        let sid = "0123456789abcdef0123456789abcdef";
        let dev = "12D3KooWRBy97UB99e3J6hiPesre1MZeuNQvfan4gBziswrRJsNK";
        let rooms: HashMap<String, std::collections::HashSet<String>> = [(sid.to_string(), [dev.to_string()].into())].into();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let kp = HavenMessage::MlsKeyPackage { server_id: sid.into(), key_package: "AA==".into(), channel_id: Some("c".into()) };
        let sent = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<super::super::ws_client::WsCommand>| {
            std::iter::from_fn(|| rx.try_recv().ok()).count()
        };
        roster_check::clear_for_test();
        assert!(carry_key_package(&tx, &rooms, dev, &kp), "a relay that never said it checks: as before");
        assert_eq!(sent(&mut rx), 1);
        roster_check::set_relay(true, "us-master");
        assert!(carry_key_package(&tx, &rooms, dev, &kp), "not judged yet: on its way once judged");
        assert_eq!(sent(&mut rx), 0, "nothing reaches it before the answer");
        assert!(roster_check::take_released().is_empty(), "still held");
        assert_eq!(key_package_devices(&rooms, dev, Some(sid)), vec![dev.to_string()], "a device not judged yet is still a target");
        roster_check::set_placement(sid, "them", Placement { counted: [dev.to_string()].into(), ..Placement::default() });
        let released = roster_check::take_released();
        assert_eq!(released.len(), 1, "the answer counts it: released");
        assert!(carry_key_package(&tx, &rooms, &released[0].0, &released[0].1));
        assert_eq!(sent(&mut rx), 1, "and it goes");
        roster_check::set_placement(sid, dev, Placement::default());
        assert!(!carry_key_package(&tx, &rooms, dev, &kp), "judged and not counted: never");
        roster_check::set_placement(sid, "them", Placement { removed: [dev.to_string()].into(), ..Placement::default() });
        assert!(!carry_key_package(&tx, &rooms, dev, &kp), "removed: never");
        assert!(key_package_devices(&rooms, dev, Some(sid)).is_empty(), "and no target");
        assert_eq!(sent(&mut rx), 0);
        roster_check::clear_for_test();
        roster_check::set_relay(true, "us-master");
        assert!(carry_key_package(&tx, &rooms, dev, &kp));
        roster_check::set_placement(sid, "them", Placement { removed: [dev.to_string()].into(), ..Placement::default() });
        assert!(roster_check::take_released().is_empty(), "a held package the answer removes is dropped");
        assert!(roster_check::take_released().is_empty(), "for good");
        roster_check::clear_for_test();
    }

    /// rv-rostercheck (reviewer): `carry_key_package` is the one KeyPackage send path
    /// the roster check gates; a KeyPackage paced through `frame_budget` never meets it.
    #[test]
    fn rv_every_key_package_send_passes_the_relay_gate() {
        let src = include_str!("swarm.rs");
        let mut bypass = Vec::new();
        for (i, _) in src.match_indices("pace_carried_to_identity_of(") {
            let tail = &src[i..(i + 600).min(src.len())];
            if tail.contains("HavenMessage::MlsKeyPackage") {
                bypass.push(src[..i].lines().count());
            }
        }
        assert!(bypass.is_empty(), "KeyPackages sent around carry_key_package (roster_check::gate) at swarm.rs lines {bypass:?}");
    }
}

// w1: hollow-msg4 (storage-node blob pin and extension map bound into the signature).
#[cfg(test)]
mod w1_msg4_tests {
    use super::*;
    use crate::node::signed_ext::SignedExt;

    const ALBUM: &str = "3f2a9c1e-7b4d-4e8a-9c2f-1a2b3c4d5e6f";
    const MB: u64 = 1_048_576;
    /// The digests and payloads below were computed by an independent Python
    /// implementation of the documented encoding (`.team/kat2.py` in the W1 track).
    const PIN: &str = "5fbbb498795d48b052d4bb2d36cf9bdf979d52bd527e92b2f7a1707100d95740";

    fn kp(seed: u8) -> crate::identity::native_identity::NativeKeypair {
        crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &crate::identity::native_identity::NativeKeypair) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    fn fid() -> String {
        "f1".repeat(32)
    }

    fn salt() -> [u8; 16] {
        std::array::from_fn(|i| i as u8)
    }

    fn v4<'a>(pin: &'a str, file: Option<&'a str>) -> SignedExtras<'a> {
        SignedExtras { mid: Some("m1"), file_id: file, order_us: Some(7), blob_pin: Some(pin), ..Default::default() }
    }

    #[test]
    fn w1_blob_pin_kat() {
        assert_eq!(blob_pin(&salt(), &"b10b".repeat(16), MB), PIN);
        assert_ne!(blob_pin(&[0; 16], &"b10b".repeat(16), MB), PIN, "the salt is bound");
        assert_ne!(blob_pin(&salt(), &"b10b".repeat(16), MB + 1), PIN, "the size is bound");
    }

    /// Every typed field present plus two extension entries (one holding a colon).
    #[test]
    fn w1_msg4_kat_every_field() {
        let (f, lp) = (fid(), "ab".repeat(32));
        let ext = SignedExt::from_pairs([("caption_lang", "en"), ("zz_future", "x:y")]);
        let x = SignedExtras {
            mid: Some("m1"),
            reply_to: Some("r1"),
            file_id: Some(&f),
            order_us: Some(7),
            lp_digest: Some(&lp),
            album: Some(ALBUM),
            blob_pin: Some(PIN),
            ext: Some(&ext),
        };
        let digest = "a8f93d18b3fe35302cbf0d5d74a7a5b588d7cc42238015f84c02c8677ab36792";
        assert!(x.well_formed());
        assert_eq!(extras_digest(&x), digest);
        assert_eq!(
            message_signing_payload_v2("ch", "srv:chan", "snd", 5, &x, "a:b"),
            format!("hollow-msg4:ch:srv:chan:snd:5:m1:{digest}:a:b"),
        );
    }

    /// Only the blob fields (the pin and the committed file id it requires).
    #[test]
    fn w1_msg4_kat_blob_only() {
        let f = fid();
        let x = SignedExtras { mid: Some("m1"), file_id: Some(&f), blob_pin: Some(PIN), ..Default::default() };
        assert!(x.well_formed());
        assert_eq!(
            message_signing_payload_v2("dm", "rcpt", "snd", 5, &x, "[file:f1]"),
            "hollow-msg4:dm:rcpt:snd:5:m1:32a8bfc437b42195cd0d193a6e40d76e5c94a3b4dca3d417ab3455ce7f24c18d:[file:f1]",
        );
    }

    /// The map digest alone: a text message whose only optional field is the map.
    #[test]
    fn w1_msg4_kat_ext_map() {
        let ext = SignedExt::from_pairs([("a", "1"), ("b_2", "two")]);
        let x = SignedExtras { mid: Some("m1"), ext: Some(&ext), ..Default::default() };
        assert!(x.well_formed());
        assert_eq!(signature_version(&x), 4);
        assert_eq!(extras_digest(&x), "2b78b998baee3a72cb47e4d1e9b59ae83e8602e6fb1c905403bc31eda4fcfcb8");
    }

    /// Empty strings and an empty map are absent fields, exactly as in v2.
    #[test]
    fn w1_empty_strings_are_absent_fields() {
        let f = fid();
        let base = v4(PIN, Some(&f));
        let empty_map = SignedExt::default();
        let empties = SignedExtras { reply_to: Some(""), lp_digest: Some(""), album: Some(""), ext: Some(&empty_map), ..base };
        assert_eq!(extras_digest(&base), extras_digest(&empties));
        let no_pin = SignedExtras { blob_pin: Some(""), ext: Some(&empty_map), ..base };
        assert_eq!(signature_version(&no_pin), 2, "an empty pin and map select no v4");
    }

    /// No value can borrow another field's name or boundary.
    #[test]
    fn w1_digest_binds_each_value_to_its_name() {
        let f = fid();
        let base = v4(PIN, Some(&f));
        let as_reply = SignedExtras { reply_to: Some(&f), file_id: None, blob_pin: None, ..base };
        let mut as_file = as_reply;
        as_file.reply_to = None;
        as_file.file_id = Some(&f);
        assert_ne!(extras_digest(&as_reply), extras_digest(&as_file));
        let a = SignedExt::from_pairs([("a", "bc")]);
        let b = SignedExt::from_pairs([("ab", "c")]);
        assert_ne!(
            extras_digest(&SignedExtras { ext: Some(&a), ..base }),
            extras_digest(&SignedExtras { ext: Some(&b), ..base }),
            "a name/value boundary cannot move",
        );
    }

    /// Messages without a pin or map keep their exact v2 and v3 bytes.
    #[test]
    fn w1_no_pin_keeps_v2_and_v3_bytes() {
        let x = SignedExtras {
            mid: Some("m"), reply_to: Some("r"), file_id: Some("f"),
            order_us: Some(7), lp_digest: Some("d"), album: None, blob_pin: None, ext: None,
        };
        assert_eq!(message_signing_payload_v2("dm", "ctx", "snd", 5, &x, "a:b"), "hollow-msg2:dm:ctx:snd:5:m:r:f:7:d:a:b");
        let v3 = SignedExtras { album: Some(ALBUM), ..x };
        assert_eq!(
            message_signing_payload_v2("dm", "ctx", "snd", 5, &v3, "a:b"),
            format!("hollow-msg3:dm:ctx:snd:5:m:r:f:7:d:{ALBUM}:a:b"),
        );
        assert_eq!((signature_version(&x), signature_version(&v3)), (2, 3));
        let f = fid();
        assert_eq!(signature_version(&v4(PIN, Some(&f))), 4);
        assert_eq!(signature_version(&SignedExtras { album: Some(ALBUM), ..v4(PIN, Some(&f)) }), 4);
    }

    /// No downgrade or confusion: a v4 signature never verifies as v2/v3 and the
    /// reverse, and the pin, the album, the file and every map entry are covered.
    #[test]
    fn w1_v4_round_trips_and_resists_downgrade_and_confusion() {
        let a = kp(41);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let mut cache = PkCache::new();
        let (f, other_f) = (fid(), "e2".repeat(32));
        let other_pin = blob_pin(&salt(), &"c0de".repeat(16), MB);
        let ext = SignedExt::from_pairs([("k", "v")]);
        let ext_changed = SignedExt::from_pairs([("k", "w")]);
        let ext_more = SignedExt::from_pairs([("k", "v"), ("l", "v")]);
        let text = "[file:f1]";
        let verify = |x: &SignedExtras, sig: &Option<String>, pk: &Option<String>, cache: &mut PkCache| {
            verify_message_signature_v2(&a_id, sig.as_deref(), pk.as_deref(), "ch", "srv:chan", 9, x, text, cache)
        };
        let sign = |x: &SignedExtras| sign_message_versioned(&a, &a_pk, "ch", "srv:chan", &a_id, 9, x, text);

        let plain = v4(PIN, Some(&f));
        let with_album = SignedExtras { album: Some(ALBUM), ..plain };
        let with_ext = SignedExtras { ext: Some(&ext), ..plain };
        let ext_only = SignedExtras { blob_pin: None, ext: Some(&ext), ..plain };
        for signed in [plain, with_album, with_ext, ext_only] {
            let (sig, pk) = sign(&signed);
            assert!(sig.is_some());
            assert!(verify(&signed, &sig, &pk, &mut cache), "v4 round trip");
            let stripped = SignedExtras { blob_pin: None, ext: None, ..signed };
            assert!(!verify(&stripped, &sig, &pk, &mut cache), "a v4 signature must not verify as v2/v3");
            if signed.blob_pin.is_some() {
                let repinned = SignedExtras { blob_pin: Some(&other_pin), ..signed };
                assert!(!verify(&repinned, &sig, &pk, &mut cache), "the pin is covered");
                let unpinned = SignedExtras { blob_pin: None, ext: Some(&ext), ..signed };
                assert!(!verify(&unpinned, &sig, &pk, &mut cache), "dropping the pin while v4 stays");
            } else {
                let pinned = SignedExtras { blob_pin: Some(PIN), ..signed };
                assert!(!verify(&pinned, &sig, &pk, &mut cache), "adding a pin to a v4 signature");
            }
            let album_moved = SignedExtras { album: if signed.album.is_some() { None } else { Some(ALBUM) }, ..signed };
            assert!(!verify(&album_moved, &sig, &pk, &mut cache), "the album is covered inside v4");
            let refiled = SignedExtras { file_id: Some(&other_f), ..signed };
            assert!(!verify(&refiled, &sig, &pk, &mut cache), "file_id is covered inside v4");
            for e in [&ext_changed, &ext_more] {
                assert!(!verify(&SignedExtras { ext: Some(e), ..signed }, &sig, &pk, &mut cache), "every map entry is covered");
            }
        }

        // A v2 or v3 signature never verifies once a pin or a map is added.
        for old in [SignedExtras { blob_pin: None, ..plain }, SignedExtras { blob_pin: None, ..with_album }] {
            let (sig, pk) = sign(&old);
            assert!(verify(&old, &sig, &pk, &mut cache));
            assert!(!verify(&SignedExtras { blob_pin: Some(PIN), ..old }, &sig, &pk, &mut cache), "a pin added to v2/v3");
            assert!(!verify(&SignedExtras { ext: Some(&ext), ..old }, &sig, &pk, &mut cache), "a map added to v2/v3");
        }
    }

    /// Each malformed slot fails even under a signature over those exact bytes, and
    /// the signer refuses to make one.
    #[test]
    fn w1_malformed_v4_slots_are_rejected_even_when_signed() {
        let a = kp(42);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let mut cache = PkCache::new();
        let f = fid();
        let (upper, short, long, nonhex) = (PIN.to_uppercase(), &PIN[1..], format!("{PIN}0"), format!("{}g", &PIN[1..]));
        let dup = serde_json::from_str::<SignedExt>(r#"{"k":"1","k":"2"}"#).unwrap();
        let unsorted = SignedExt::from_pairs([("l", "1"), ("k", "2")]);
        let reserved = SignedExt::from_pairs([("album", ALBUM)]);
        let too_many = SignedExt::from_pairs((0..17).map(|i| (format!("n{i:02}"), "v")));
        let empty_value = SignedExt::from_pairs([("k", "")]);
        let cases = [
            ("uppercase pin", v4(&upper, Some(&f))),
            ("short pin", v4(short, Some(&f))),
            ("long pin", v4(&long, Some(&f))),
            ("non-hex pin", v4(&nonhex, Some(&f))),
            ("pin without a file", v4(PIN, None)),
            ("pin with an uncommitted file", v4(PIN, Some("f1"))),
            ("pin without a mid", SignedExtras { mid: None, ..v4(PIN, Some(&f)) }),
            ("pin with an empty mid", SignedExtras { mid: Some(""), ..v4(PIN, Some(&f)) }),
            ("duplicate name", SignedExtras { ext: Some(&dup), ..v4(PIN, Some(&f)) }),
            ("unsorted names", SignedExtras { ext: Some(&unsorted), ..v4(PIN, Some(&f)) }),
            ("reserved name", SignedExtras { ext: Some(&reserved), ..v4(PIN, Some(&f)) }),
            ("17 entries", SignedExtras { ext: Some(&too_many), ..v4(PIN, Some(&f)) }),
            ("empty value", SignedExtras { ext: Some(&empty_value), ..v4(PIN, Some(&f)) }),
        ];
        for (what, bad) in cases {
            assert!(!bad.well_formed(), "{what}");
            let payload = message_signing_payload_v2("dm", "rcpt", &a_id, 3, &bad, "x");
            let (sig, pk) = sign_message(&a, &a_pk, &payload);
            assert!(!verify_message_signature_v2(
                &a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &bad, "x", &mut cache,
            ), "{what} must reject");
            assert_eq!(sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &bad, "x"), (None, None), "the signer refuses {what}");
        }
    }

    /// The map's bytes count toward the body limit, on both sides.
    #[test]
    fn w1_text_and_map_share_the_body_limit() {
        let a = kp(43);
        let (a_id, a_pk) = (a.peer_id(), pk_b64(&a));
        let ext = SignedExt::from_pairs([("k", "v".repeat(1000))]);
        let x = SignedExtras { mid: Some("m1"), ext: Some(&ext), ..Default::default() };
        let fits = "t".repeat(MAX_MESSAGE_BYTES - ext.byte_len());
        let over = format!("{fits}t");
        let (sig, pk) = sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &x, &fits);
        assert!(verify_message_signature_v2(&a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &x, &fits, &mut PkCache::new()));
        assert_eq!(sign_message_versioned(&a, &a_pk, "dm", "rcpt", &a_id, 3, &x, &over), (None, None));
        let payload = message_signing_payload_v2("dm", "rcpt", &a_id, 3, &x, &over);
        let (sig, pk) = sign_message(&a, &a_pk, &payload);
        assert!(!verify_message_signature_v2(&a_id, sig.as_deref(), pk.as_deref(), "dm", "rcpt", 3, &x, &over, &mut PkCache::new()));
    }
}

#[cfg(test)]
mod a16_owner_seat_tests {
    use super::*;
    use crate::crdt::admin_lww::AdminLwwReg;
    use crate::crdt::hlc::HlcTimestamp;
    use crate::crdt::operations::MemberRole;
    use crate::crdt::server_state::{ChannelVisibility, MemberInfo, ServerState};
    use crate::identity::native_identity::NativeKeypair;
    use super::super::standing::{Holders, LeadBook, SILENCE_AFTER};
    use super::super::ws_client::WsCommand;
    use std::collections::{HashMap, HashSet};
    use std::time::Instant;

    type Peers = HashMap<String, HashSet<String>>;

    fn kp(b: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[b; 32])
    }

    async fn as_node<T>(away: bool, f: impl FnOnce() -> T) -> T {
        let flag = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(away));
        super::super::ws_client::with_test_away(flag, async move { f() }).await
    }

    fn sid(tag: &str) -> String {
        format!("{tag:0>40}")
    }

    fn rooms(room: &str, peers: &[&str]) -> Peers {
        [(room.to_string(), peers.iter().map(|p| p.to_string()).collect())].into()
    }

    fn member(state: &mut ServerState, m: &str, role: Option<MemberRole>) {
        state.members.insert(m.to_string(), MemberInfo { peer_id: m.to_string(), display_name: m.to_string() });
        if let Some(role) = role {
            state.roles.insert(m.to_string(), AdminLwwReg::new(role, HlcTimestamp::zero("a"), 3));
        }
    }

    /// Every direct frame of `kind` (a lowercase fragment of its JSON) sent, by target.
    fn sent_to(rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>, kind: &str) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let WsCommand::SendDirect { target_peer, data, .. } = cmd
                && String::from_utf8_lossy(&data).to_lowercase().replace('_', "").contains(kind)
            {
                out.push(target_peer);
            }
        }
        out
    }

    /// Review R1: each prober DEVICE runs its own silence clock, so the owner's echo gap is
    /// per device. Two sibling devices probing within 5 s both hear the owner holding a
    /// copy, and neither elects itself beside it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn each_sibling_prober_hears_the_owners_echo() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a1");
        let (o_dev, o_master, p1_dev, p2_dev, p_master) = (kp(211), kp(212), kp(213), kp(214), kp(215));
        let (od, om, p1, p2, pm) = (o_dev.peer_id(), o_master.peer_id(), p1_dev.peer_id(), p2_dev.peer_id(), p_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [p1.as_str(), p2.as_str()]);
        let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.create_group(&sid).unwrap();
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &pm, None);
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&od, &p1, &p2]);
        let epoch = mls.epoch(&sid).unwrap();
        let digest = mls.epoch_auth_digest(&sid);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cooldown = HashMap::new();
        handle_epoch_hint(&mut mls, &tx, &online, &states, &mut cooldown, &sid, None, epoch, digest.as_deref(), &p1, &om, true, true);
        assert_eq!(sent_to(&mut rx, "epochprobe"), vec![p1.clone()], "precondition: the first sibling hears the echo");
        handle_epoch_hint(&mut mls, &tx, &online, &states, &mut cooldown, &sid, None, epoch, digest.as_deref(), &p2, &om, true, true);
        let p2_heard = sent_to(&mut rx, "epochprobe").iter().filter(|t| **t == p2).count();
        // What the second sibling then concludes on its own clock, and whom it elects.
        let book = LeadBook::default();
        let t0 = Instant::now();
        book.note_owner(&sid, &om);
        book.note_probe_at(&sid, &om, true, t0);
        if p2_heard > 0 {
            book.heard(&sid, &om);
        }
        let silent = book.skipped_at(&sid, t0 + SILENCE_AFTER);
        let leaves: HashMap<String, String> = [(od.clone(), om.clone()), (p1.clone(), pm.clone()), (p2.clone(), pm.clone())].into();
        let p2_rule = Rule::Standing(Some(Holders { us: p2.clone(), silent: silent.clone(), ..Holders::from(leaves.clone()) }));
        let o_rule = Rule::Standing(Some(Holders { us: od.clone(), ..Holders::from(leaves) }));
        let tree = vec![od.clone(), p1.clone(), p2.clone()];
        let st = &states[&sid];
        let p2_elects = elect_server_coordinator(st, &tree, &pm, &online, &p2_rule);
        let owner_elects = elect_server_coordinator(st, &tree, &om, &online, &o_rule);
        super::super::resolver::clear_all();
        assert!(
            p2_heard == 1 && p2_elects == owner_elects,
            "the second sibling heard {p2_heard} echo(es), found {silent:?} silent and elects {p2_elects:?} while the owner, \
             holding a copy, elects {owner_elects:?}: two committers",
        );
    }

    /// Review R2: an owner whose CRDT does not list the prober yet still echoes a prober
    /// holding a bound leaf in its copy, while a stranger outside the copy hears nothing.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn an_owner_holding_a_copy_echoes_a_member_its_crdt_lacks() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a2");
        let (o_dev, o_master, p_dev, p_master, x_dev) = (kp(221), kp(222), kp(223), kp(224), kp(225));
        let (od, om, pd, pm, xd) = (o_dev.peer_id(), o_master.peer_id(), p_dev.peer_id(), p_master.peer_id(), x_dev.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.create_group(&sid).unwrap();
        let prober = MlsManager::new(&p_dev, &p_master).unwrap();
        let p_kp = crate::crypto::throwaway_key_package_for_test(&prober, &sid);
        mls.add_member(&sid, &p_kp).unwrap();
        mls.merge_pending_commit(&sid).unwrap();
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&od, &pd, &xd]);
        let epoch = mls.epoch(&sid).unwrap();
        let digest = mls.epoch_auth_digest(&sid);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut cooldown = HashMap::new();
        for from in [&pd, &xd] {
            handle_epoch_hint(&mut mls, &tx, &online, &states, &mut cooldown, &sid, None, epoch, digest.as_deref(), from, &om, true, true);
        }
        let heard = sent_to(&mut rx, "epochprobe");
        super::super::resolver::clear_all();
        assert_eq!(heard, vec![pd], "an owner holding a copy sent no echo to a leaf of it, or echoed a stranger");
    }

    /// Review R4: who answers a join ask passes over no owner our probes found silent: it
    /// holds no MLS copy, yet answers joins from the CRDT, and the committer election that
    /// does pass over it must not make a second answerer.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_join_ask_stays_with_the_owner_our_probes_found_silent() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a4");
        let (p_dev, p_master, o_dev, o_master) = (kp(241), kp(242), kp(243), kp(244));
        let (pd, pm, od, om) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        mls.create_group(&sid).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.add_member(&sid, &crate::crypto::throwaway_key_package_for_test(&owner, &sid)).unwrap();
        mls.merge_pending_commit(&sid).unwrap();
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &pm, None);
        let online = rooms(&sid, &[&pd, &od]);
        let t0 = Instant::now();
        mls.lead.note_owner(&sid, &om);
        mls.lead.note_probe_at(&sid, &om, true, t0);
        assert!(mls.lead.skipped_at(&sid, t0 + SILENCE_AFTER).contains(&om), "precondition: the owner is silent to us");
        let candidates = vec![om.clone(), pm.clone()];
        let committer = elect_server_coordinator(&state, &candidates, &pm, &online, &super::super::standing::rule(&mls, &state, &sid));
        let answerer = join_coordinator(Some(&mls), &state, &candidates, &pm, &online);
        super::super::resolver::clear_all();
        assert_eq!(committer.as_deref(), Some(pm.as_str()), "precondition: the committer passes over the silent owner");
        assert_eq!(answerer.as_deref(), Some(om.as_str()), "a member answers the join beside the owner");
    }

    /// The subgroup twin of the server election: an owner our probes found silent there
    /// neither leads nor stands in the fallback; heard, it leads; it never passes over itself.
    #[test]
    fn a_silent_owner_neither_leads_nor_stands_in_a_subgroup_election() {
        let mut state = ServerState::new(sid("a16a5"), "s".into(), "own".into());
        for m in ["own", "p0"] {
            member(&mut state, m, None);
        }
        member(&mut state, "p1", Some(MemberRole::Admin));
        let cid = state.channels.keys().next().unwrap().clone();
        let leaves: HashMap<String, String> = ["own", "p0", "p1"].iter().map(|m| (m.to_string(), m.to_string())).collect();
        let heard = Holders::from(leaves);
        let silent = Holders { silent: ["own".to_string()].into(), ..heard.clone() };
        let (heard, silent) = (Rule::Standing(Some(heard)), Rule::Standing(Some(silent)));
        let peers = rooms("room", &["own", "p0", "p1"]);
        assert_eq!(elect_subgroup_coordinator(&state, &cid, "p0", &peers, &heard).as_deref(), Some("own"));
        assert_eq!(elect_subgroup_coordinator(&state, &cid, "p0", &peers, &silent).as_deref(), Some("p1"), "the silent owner still leads");
        let only_owner_and_us = Rule::Standing(Some(Holders {
            silent: ["own".to_string()].into(),
            ..Holders::from(HashMap::from([("own".to_string(), "own".to_string()), ("p0".to_string(), "p0".to_string())]))
        }));
        assert_eq!(elect_subgroup_coordinator(&state, &cid, "p0", &peers, &only_owner_and_us).as_deref(), Some("p0"), "the silent owner stands in the fallback");
        assert_eq!(elect_subgroup_coordinator(&state, &cid, "own", &peers, &silent).as_deref(), Some("own"), "the owner passed over itself");
    }

    /// The pull's own filters, without the member's gate or the committer's: no request
    /// to a banned member or to one that may not see the channel, one to a qualifier.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_pull_asks_no_banned_or_channel_blind_member() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a6");
        let (o_dev, o_master) = (kp(231), kp(232));
        let (od, om) = (o_dev.peer_id(), o_master.peer_id());
        let devs: Vec<(String, String)> = [(233u8, 234u8), (235, 236), (237, 238)].iter().map(|(d, m)| (kp(*d).peer_id(), kp(*m).peer_id())).collect();
        let [(ed, em), (cd, cm), (bd, bm)] = [devs[0].clone(), devs[1].clone(), devs[2].clone()];
        super::super::resolver::update_many(&om, [od.as_str()]);
        for (d, m) in &devs {
            super::super::resolver::update_many(m, [d.as_str()]);
        }
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &em, Some(MemberRole::Admin));
        member(&mut state, &cm, None);
        member(&mut state, &bm, Some(MemberRole::Admin));
        state.banned_members.insert(bm.clone(), AdminLwwReg::new(true, HlcTimestamp::zero("a"), 3));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.create_group(&crate::crypto::subgroup_id(&sid, &cid)).unwrap();
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&od, &ed, &cd, &bd]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let group = crate::crypto::subgroup_id(&sid, &cid);
        assert!(mls.is_active(&group) && states[&sid].channel_uses_subgroup(&cid), "precondition: an active subgroup");
        assert_eq!(subgroup_committer(&mls, &states[&sid], &cid, &om, &online).as_deref(), Some(om.as_str()), "precondition: we commit for it");
        assert!(states[&sid].can_see_channel(&em, &cid) && peer_is_reachable(&online, &em), "precondition: the qualifier may see it and is online");
        as_node(false, || pull_unseated_qualifiers(&mls, &tx, &online, &states, &HashMap::new(), &om)).await;
        let asked = sent_to(&mut rx, "mlskpreq");
        super::super::resolver::clear_all();
        assert!(!asked.contains(&bd), "the pull asked a banned member");
        assert!(!asked.contains(&cd), "the pull asked a member who may not see the channel");
        assert_eq!(asked, vec![ed], "the pull missed the qualifier");
    }

    /// Ask first: a device with no copy of a subgroup it would found waits on its walk of
    /// the members, except for a restriction its own command just made; Legacy never waits.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_device_with_no_copy_founds_a_subgroup_only_once_the_members_seat_nobody() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a7");
        let (o_dev, o_master, j_dev, j_master) = (kp(251), kp(252), kp(253), kp(254));
        let (od, om, jd, jm) = (o_dev.peer_id(), o_master.peer_id(), j_dev.peer_id(), j_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&jm, [jd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &jm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let group = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.lead.list_room(&sid, true);
        let online = rooms(&sid, &[&od, &jd]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut key_packages, mut removals) = (HashMap::new(), HashMap::new());
        let mut reconcile = |mls: &mut MlsManager, state: &ServerState| {
            reconcile_subgroups_for_server(mls, &tx, &online, &mut key_packages, &mut removals, state, &sid, &om, Some(&cid))
        };
        as_node(false, || reconcile(&mut mls, &state)).await;
        assert!(!mls.has_group(&group), "the owner founded a copy beside the one a member may hold");
        // J said it cannot seat us: the pass is over and nobody took our package.
        let span = super::super::standing::membership_span(&state, &om);
        mls.lead.note_walk_ask(&group, &jm, vec![jd.clone()], b"pkg".to_vec(), false, span);
        assert!(founding_waits_on_members(&mls, &state, &group, &om, &online), "a target that has not answered yet");
        // An asker the walk never reached: its own package says only that it holds no copy.
        let asker = crate::crypto::LeafIdentity { device: kp(239).peer_id(), master: kp(240).peer_id() };
        let founds = |mls: &MlsManager| super::super::mls_authority::founds_on_key_package(mls, &state, &group, Some(&cid), &asker, false, &om, &online);
        assert!(!founds(&mls), "a member's subgroup KeyPackage made us found before the members answered");
        mls.lead.note_ack(&group, &jd, &super::super::standing::package_tag(b"pkg"), super::super::standing::KpOutcome::Cannot);
        assert!(!founding_waits_on_members(&mls, &state, &group, &om, &online), "every member said it cannot seat us");
        assert!(founds(&mls), "the members seat nobody, yet a member's KeyPackage founds nothing");
        // The batch tick founds it then.
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("a16.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let states = HashMap::from([(sid.clone(), state.clone())]);
        let (mut kps, mut rms, mut asked) = (HashMap::new(), HashMap::new(), HashMap::new());
        as_node(false, || tend_own_subgroups(&mut mls, &store, &tx, &online, &states, &mut kps, &mut rms, &HashMap::new(), &mut asked, &om)).await;
        assert!(mls.has_group(&group), "once the members seat nobody the batch tick founds it");
        // A restriction our own command makes founds at once.
        let mut fresh = MlsManager::new(&o_dev, &o_master).unwrap();
        fresh.lead.list_room(&sid, true);
        note_fresh_restriction(&fresh, true, &state, &cid);
        assert!(founding_waits_on_members(&fresh, &state, &group, &om, &online), "a channel restricted before our command is no fresh one");
        note_fresh_restriction(&fresh, false, &state, &cid);
        as_node(false, || reconcile(&mut fresh, &state)).await;
        assert!(fresh.has_group(&group), "the owner's own restriction waits on members who cannot hold it yet");
        let mut legacy = state.clone();
        legacy.server_id = "legacy_srv".into();
        let old = MlsManager::new(&o_dev, &o_master).unwrap();
        old.lead.list_room("legacy_srv", true);
        assert!(!founding_waits_on_members(&old, &legacy, &crate::crypto::subgroup_id("legacy_srv", &cid), &om, &online), "a Legacy server has no walk to wait on");
        super::super::resolver::clear_all();
    }

    /// The server-group twin of ask first: a lone owner device holding no copy founds none
    /// on a member's KeyPackage while its walk is short of a pass, while a member took its
    /// package, and after one pass a target only stayed silent in; it founds once a pass
    /// seated nobody (every target said it cannot, or a second quiet pass).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_lone_owner_device_with_no_copy_founds_only_after_a_pass_nobody_took_its_package() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a8");
        let (o_dev, o_master, j_dev, j_master) = (kp(245), kp(246), kp(247), kp(248));
        let (od, om, jd, jm) = (o_dev.peer_id(), o_master.peer_id(), j_dev.peer_id(), j_master.peer_id());
        let (nd, nm) = (kp(249).peer_id(), kp(250).peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&jm, [jd.as_str()]);
        super::super::resolver::update_many(&nm, [nd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &jm, Some(MemberRole::Admin));
        member(&mut state, &nm, None);
        let mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.lead.list_room(&sid, true);
        let online = rooms(&sid, &[&od, &jd, &nd]);
        // N asks us for a leaf: N holds no copy, J may.
        let joiner = crate::crypto::LeafIdentity { device: nd.clone(), master: nm.clone() };
        let founds = |mls: &MlsManager| super::super::mls_authority::founds_on_key_package(mls, &state, &sid, None, &joiner, false, &om, &online);
        assert!(!founds(&mls), "an owner device with no copy founds before asking the members");
        let alone = rooms(&sid, &[&od, &nd]);
        let lone = MlsManager::new(&o_dev, &o_master).unwrap();
        lone.lead.list_room(&sid, true);
        assert!(
            super::super::mls_authority::founds_on_key_package(&lone, &state, &sid, None, &joiner, false, &om, &alone),
            "the only member online asked us for a leaf, so it holds no copy, yet we wait on it",
        );
        let span = super::super::standing::membership_span(&state, &om);
        let tag = super::super::standing::package_tag(b"pkg");
        mls.lead.note_walk_ask(&sid, &jm, vec![jd.clone()], b"pkg".to_vec(), false, span);
        mls.lead.note_ack(&sid, &jd, &tag, super::super::standing::KpOutcome::Commit);
        assert!(!founds(&mls), "a member took our package, yet we found a copy beside its own");
        // Next pass: J never answers. One quiet pass is not enough, a second one is.
        let quiet = MlsManager::new(&o_dev, &o_master).unwrap();
        quiet.lead.note_walk_ask(&sid, &jm, vec![jd.clone()], b"pkg".to_vec(), false, span);
        let later = Instant::now() + super::super::standing::WALK_STEP;
        let order = vec![jm.clone()];
        assert!(!quiet.lead.nobody_seats_at(&sid, &order, later), "one lost frame founds a second copy");
        quiet.lead.note_walk_ask(&sid, &jm, vec![jd.clone()], b"pkg2".to_vec(), true, span);
        assert!(!quiet.lead.nobody_seats_at(&sid, &order, Instant::now()), "the second pass has not stepped past its target yet");
        let stepped = Instant::now() + super::super::standing::WALK_STEP;
        assert!(quiet.lead.nobody_seats_at(&sid, &order, stepped), "two passes nobody answered in never let us found");
        // Every target said it cannot: one pass is enough.
        let cannot = MlsManager::new(&o_dev, &o_master).unwrap();
        cannot.lead.list_room(&sid, true);
        cannot.lead.note_walk_ask(&sid, &jm, vec![jd.clone()], b"pkg".to_vec(), false, span);
        cannot.lead.note_ack(&sid, &jd, &tag, super::super::standing::KpOutcome::Cannot);
        assert!(founds(&cannot), "the members seat nobody, yet the owner device founds no copy");
        super::super::resolver::clear_all();
    }

    /// Review R3 at the probe: a probe to the server's owner notes it as the owner, so its
    /// silence takes the owner's slot even while another responder's skip holds.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_probe_to_the_owner_takes_the_owners_own_slot() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16a9");
        let (p_dev, p_master, o_dev, o_master) = (kp(201), kp(202), kp(203), kp(204));
        let (pd, pm, od, om) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        mls.create_group(&sid).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.add_member(&sid, &crate::crypto::throwaway_key_package_for_test(&owner, &sid)).unwrap();
        mls.merge_pending_commit(&sid).unwrap();
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, None);
        let online = rooms(&sid, &[&pd, &od]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        mls.lead.note_probe_at(&sid, "admin", true, Instant::now());
        assert!(send_epoch_probe(&mls, &tx, &online, &state, &sid, None, &pm, &mut HashMap::new()), "precondition: a probe went out");
        assert_eq!(sent_to(&mut rx, "epochprobe"), vec![od], "precondition: to the owner");
        let skipped = mls.lead.skipped_at(&sid, Instant::now() + SILENCE_AFTER);
        super::super::resolver::clear_all();
        assert_eq!(skipped, HashSet::from(["admin".to_string(), om]), "the owner's silence fell into the slot another responder holds");
    }

    /// While an owner is passed over as silent we probe it straight, in the server group
    /// and in a subgroup alike, though a subgroup's catch-up election passes over it too.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_silent_owner_is_probed_straight_in_every_group_we_hold() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16b1");
        let (p_dev, p_master, o_dev, o_master) = (kp(205), kp(206), kp(207), kp(208));
        let (pd, pm, od, om) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let sub = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        let t0 = Instant::now();
        for group in [&sid, &sub] {
            mls.create_group(group).unwrap();
            mls.add_member(group, &crate::crypto::throwaway_key_package_for_test(&owner, group)).unwrap();
            mls.merge_pending_commit(group).unwrap();
            mls.lead.note_owner(group, &om);
            mls.lead.note_probe_at(group, &om, true, t0);
            assert!(mls.lead.skipped_at(group, t0 + SILENCE_AFTER).contains(&om), "precondition: the owner is silent in {group}");
        }
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&pd, &od]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        probe_silent_owners(&mls, &tx, &online, &states, &mut HashMap::new(), &pm);
        let probed = sent_to(&mut rx, "epochprobe");
        super::super::resolver::clear_all();
        assert_eq!(probed, vec![od.clone(), od], "the silent owner was not probed in both groups");
    }

    /// A silence ended by the owner's late catch-up still leaves a fork at our epoch:
    /// the owner keeps being probed until it judges the fork, and only its commit at the
    /// epoch we hold counts as one (0.14.4 subgroup fork, m044 repro).
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn an_owner_whose_commit_forked_our_epoch_is_probed_after_its_silence_ends() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("b5f0a2");
        let (p_dev, p_master, o_dev, o_master) = (kp(235), kp(236), kp(237), kp(238));
        let (pd, pm, od, om) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let sub = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.create_group(&sub).unwrap();
        mls.add_member(&sub, &crate::crypto::throwaway_key_package_for_test(&owner, &sub)).unwrap();
        mls.merge_pending_commit(&sub).unwrap();
        let epoch = mls.epoch(&sub).unwrap();
        mls.cache_commit(&sub, "ours".into());
        mls.lead.note_owner(&sub, &om);
        let t0 = Instant::now();
        mls.lead.note_probe_at(&sub, &om, true, t0);
        assert!(mls.lead.skipped_at(&sub, t0 + SILENCE_AFTER).contains(&om), "precondition: the owner is silent");
        mls.lead.heard(&sub, &om);
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&pd, &od]);
        let probes = |mls: &MlsManager| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            probe_silent_owners(mls, &tx, &online, &states, &mut HashMap::new(), &pm);
            sent_to(&mut rx, "epochprobe")
        };
        assert!(probes(&mls).is_empty(), "precondition: an owner heard and not forked is left alone");
        let skip = |epoch: u64, commit: &str| note_fork_on_skip(&mls, states.get(&sid), &sub, epoch, commit, &od);
        skip(epoch, "ours");
        assert!(probes(&mls).is_empty(), "our own commit again is no fork");
        skip(epoch + 1, "theirs");
        assert!(probes(&mls).is_empty(), "a commit past our epoch is no fork of it");
        skip(epoch, "theirs");
        let probed = probes(&mls);
        let left = mls.lead.forked_with(&sub, epoch + 1, &om);
        super::super::resolver::clear_all();
        assert_eq!(probed, vec![od], "the owner whose commit forked our epoch was not probed");
        assert!(!left, "a fork at an epoch we since left still counts");
    }

    /// Only a device our copy certifies as the owner's notes the owner's fork: another
    /// member's skipped frame, the owner's bare master id or an owner device holding no leaf
    /// here neither sets the one fork slot nor clears the owner's note.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_non_owners_skipped_commit_neither_sets_nor_clears_the_owners_fork_note() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("b5f0a3");
        let (p_dev, p_master, o_dev, o_master, n_dev, n_master) = (kp(215), kp(216), kp(217), kp(218), kp(219), kp(220));
        let (pd, pm, od, om, nd, nm) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id(), n_dev.peer_id(), n_master.peer_id());
        let od2 = kp(221).peer_id();
        super::super::resolver::update_many(&om, [od.as_str(), od2.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        super::super::resolver::update_many(&nm, [nd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, Some(MemberRole::Admin));
        member(&mut state, &nm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let sub = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        let other = MlsManager::new(&n_dev, &n_master).unwrap();
        mls.create_group(&sub).unwrap();
        for leaf in [&owner, &other] {
            mls.add_member(&sub, &crate::crypto::throwaway_key_package_for_test(leaf, &sub)).unwrap();
            mls.merge_pending_commit(&sub).unwrap();
        }
        let epoch = mls.epoch(&sub).unwrap();
        mls.cache_commit(&sub, "ours".into());
        mls.lead.note_owner(&sub, &om);
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&pd, &od, &nd]);
        let probes = |mls: &MlsManager| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            probe_silent_owners(mls, &tx, &online, &states, &mut HashMap::new(), &pm);
            sent_to(&mut rx, "epochprobe")
        };
        let skip = |sender: &str, commit: &str| note_fork_on_skip(&mls, states.get(&sid), &sub, epoch, commit, sender);
        skip(&nd, "theirs");
        let by_member = mls.lead.forked_with(&sub, epoch, &om) || mls.lead.forked_with(&sub, epoch, &nm);
        skip(&om, "theirs");
        let by_bare_master = mls.lead.forked_with(&sub, epoch, &om);
        skip(&od2, "theirs");
        let by_leafless_device = mls.lead.forked_with(&sub, epoch, &om);
        let before = probes(&mls);
        skip(&od, "theirs");
        skip(&nd, "another");
        let kept = mls.lead.forked_with(&sub, epoch, &om);
        let after = probes(&mls);
        super::super::resolver::clear_all();
        assert!(!by_member, "another member's skipped commit noted a fork");
        assert!(!by_bare_master, "the owner's bare master id noted a fork");
        assert!(!by_leafless_device, "an owner device holding no leaf in our copy noted a fork");
        assert!(before.is_empty(), "the owner was probed with no fork of its own: {before:?}");
        assert!(kept, "another member's skipped commit cleared the owner's fork note");
        assert_eq!(after, vec![od], "the owner whose commit forked our epoch was not probed");
    }

    /// HOL-SEC-281: a member's commit labelled with a future epoch is cached at the epoch
    /// it merged into, so the catch-up ring bridges every epoch with the commits that made
    /// them and the owner's genuine commit at the labelled epoch never reads as a fork.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_commit_labelled_with_a_future_epoch_is_cached_at_the_epoch_it_merged_into() {
        use base64::Engine as _;
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("f3e281");
        let (p_dev, p_master, o_dev, o_master, m_dev, m_master) = (kp(161), kp(162), kp(163), kp(164), kp(165), kp(166));
        let (pd, pm, od, om, md, mm) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id(), m_dev.peer_id(), m_master.peer_id());
        let joiners: Vec<(NativeKeypair, NativeKeypair)> = (0..3u8).map(|i| (kp(171 + 2 * i), kp(172 + 2 * i))).collect();
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, None);
        member(&mut state, &mm, Some(MemberRole::Admin));
        for (master, dev) in [(&om, &od), (&pm, &pd), (&mm, &md)] {
            super::super::resolver::update_many(master, [dev.as_str()]);
        }
        for (dev, master) in &joiners {
            member(&mut state, &master.peer_id(), None);
            super::super::resolver::update_many(&master.peer_id(), [dev.peer_id().as_str()]);
        }
        let mut owner = MlsManager::new(&o_dev, &o_master).unwrap();
        let mut ours = MlsManager::new(&p_dev, &p_master).unwrap();
        let mut adder = MlsManager::new(&m_dev, &m_master).unwrap();
        owner.create_group(&sid).unwrap();
        let (_, welcome, _) = owner
            .add_members_batch(&sid, &[(pd.clone(), crate::crypto::throwaway_key_package_for_test(&ours, &sid)), (md.clone(), crate::crypto::throwaway_key_package_for_test(&adder, &sid))])
            .unwrap();
        owner.merge_pending_commit(&sid).unwrap();
        ours.join_from_welcome(&sid, &welcome).unwrap();
        adder.join_from_welcome(&sid, &welcome).unwrap();
        ours.lead.note_owner(&sid, &om);
        let base = ours.epoch(&sid).unwrap();
        let joiner_kp = |i: usize| crate::crypto::throwaway_key_package_for_test(&MlsManager::new(&joiners[i].0, &joiners[i].1).unwrap(), &sid);
        let b64 = |c: &[u8]| base64::engine::general_purpose::STANDARD.encode(c);

        let (c1, _) = adder.add_member(&sid, &joiner_kp(0)).unwrap();
        adder.merge_pending_commit(&sid).unwrap();
        let accept = |_: &crate::crypto::CommitFacts| crate::crypto::Verdict::Accept;
        assert_eq!(owner.process_commit_judged(&sid, &c1, accept).unwrap(), crate::crypto::Verdict::Accept);
        let (c2, _) = owner.add_member(&sid, &joiner_kp(1)).unwrap();
        owner.merge_pending_commit(&sid).unwrap();
        let (c3, _) = owner.add_member(&sid, &joiner_kp(2)).unwrap();
        owner.merge_pending_commit(&sid).unwrap();
        let (c1, c2, c3) = (b64(&c1), b64(&c2), b64(&c3));

        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("f3e281.db").to_str().unwrap().to_string();
        let pass = "f3".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&pd, &od, &md]);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(64);
        let mut resync = super::super::crdt_resync::CrdtResync::for_test();
        let (mut asked, mut hints) = (HashMap::new(), HashMap::new());
        macro_rules! apply {
            ($from:expr, $commit:expr, $label:expr) => {
                handle_mls_commit_frame(
                    &mut ours, &store, &states, &mut resync, &tx, &online, &mut asked, &mut hints, &event_tx,
                    &pd, $from, &sid, $commit, &None, Some($label),
                )
                .await
            };
        }
        let first = apply!(&md, &c1, base + 3);
        let second = apply!(&od, &c2, base + 2);
        let third = apply!(&od, &c3, base + 3);
        let again = apply!(&od, &c3, base + 3);
        let forked_by_genuine = ours.lead.forked_with(&sid, base + 3, &om);
        let ring = ours.cached_commits_after(&sid, base, base + 3);
        note_fork_on_skip(&ours, states.get(&sid), &sid, base + 3, "rival", &od);
        let forked_by_rival = ours.lead.forked_with(&sid, base + 3, &om);
        super::super::resolver::clear_all();
        let applied = |o: &CommitApplyOutcome| matches!(o, CommitApplyOutcome::Applied);
        assert!(applied(&first) && applied(&second) && applied(&third), "precondition: all three commits merged");
        assert!(matches!(again, CommitApplyOutcome::Skipped), "precondition: the owner's commit again is skipped");
        assert_eq!(
            ring,
            Some(vec![(base + 1, c1), (base + 2, c2), (base + 3, c3)]),
            "the catch-up ring does not hold each commit at the epoch it merged into",
        );
        assert!(!forked_by_genuine, "the owner's genuine commit read as a fork of a mislabelled one");
        assert!(forked_by_rival, "precondition: a different owner commit at our epoch is a fork");
    }

    /// An echo showing the fork of an owner we found silent: the owner's copy stays and we
    /// ask it to repair ours, never ask it for a KeyPackage it would refuse as a
    /// non-coordinator's ask. 0.15 has no heal leader: only the contact applied before
    /// `responder_view` makes the owner the fork authority here.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    #[allow(clippy::await_holding_lock)]
    async fn a_forked_echo_from_an_owner_we_found_silent_is_judged_with_its_silence_ended() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("b5ec40");
        let (p_dev, p_master, o_dev, o_master) = (kp(226), kp(227), kp(228), kp(230));
        let (pd, pm, od, om) = (p_dev.peer_id(), p_master.peer_id(), o_dev.peer_id(), o_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&pm, [pd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &pm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let sub = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&p_dev, &p_master).unwrap();
        let owner = MlsManager::new(&o_dev, &o_master).unwrap();
        for group in [&sid, &sub] {
            mls.create_group(group).unwrap();
            mls.add_member(group, &crate::crypto::throwaway_key_package_for_test(&owner, group)).unwrap();
            mls.merge_pending_commit(group).unwrap();
        }
        mls.lead.note_owner(&sub, &om);
        let t0 = Instant::now();
        mls.lead.note_probe_at(&sub, &om, true, t0);
        assert!(mls.lead.skipped_at(&sub, t0 + SILENCE_AFTER).contains(&om), "precondition: the owner is silent");
        let standing = super::super::standing::rule(&mls, &state, &sub).on();
        assert!(standing, "precondition: the subgroup leads by standing");
        let epoch = mls.epoch(&sub).unwrap();
        let theirs = "00".repeat(16);
        assert_ne!(mls.epoch_auth_digest(&sub).as_deref(), Some(theirs.as_str()), "precondition: two copies");
        let states = HashMap::from([(sid.clone(), state)]);
        let online = rooms(&sid, &[&pd, &od]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        handle_epoch_hint(&mut mls, &tx, &online, &states, &mut HashMap::new(), &sid, Some(&cid), epoch, Some(&theirs), &od, &pm, false, standing);
        let mut sent = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let WsCommand::SendDirect { target_peer, data, .. } = cmd {
                sent.push((target_peer, String::from_utf8_lossy(&data).to_lowercase().replace('_', "")));
            }
        }
        super::super::resolver::clear_all();
        // The wire tag is `mls_kp_req`, lowercased and stripped of `_` above.
        assert!(!sent.iter().any(|(_, d)| d.contains("mlskpreq")), "we asked the owner whose copy stays for a KeyPackage: {sent:?}");
        assert!(sent.iter().any(|(t, d)| *t == od && d.contains("epochprobe")), "we never asked the owner to repair our copy: {sent:?}");
    }

    /// Ask first with online siblings: once they all asked us (none holds a copy) and we
    /// would found the server group, we walk the members rather than our siblings.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_owner_device_that_would_found_walks_the_members_first() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16b2");
        let (a, b, o_master, j_dev, j_master) = (kp(209), kp(210), kp(216), kp(217), kp(218));
        let (low, high) = if a.peer_id() < b.peer_id() { (a, b) } else { (b, a) };
        let (ld, hd, om, jd, jm) = (low.peer_id(), high.peer_id(), o_master.peer_id(), j_dev.peer_id(), j_master.peer_id());
        super::super::resolver::update_many(&om, [ld.as_str(), hd.as_str()]);
        super::super::resolver::update_many(&jm, [jd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &jm, None);
        let online = rooms(&sid, &[&ld, &hd, &jd]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("a16b2.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        let mut mls = MlsManager::new(&low, &o_master).unwrap();
        mls.lead.list_room(&sid, true);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        assert!(request_server_leaf(&mls, &store, &tx, &online, &state, &sid, &om, &ld), "precondition: we asked somebody");
        assert_eq!(mls.lead.walk_target(&sid), None, "a sibling that may hold the group was passed by for the members");
        mls.note_sibling_ask(&sid, &hd);
        assert!(request_server_leaf(&mls, &store, &tx, &online, &state, &sid, &om, &ld));
        super::super::resolver::clear_all();
        assert_eq!(mls.lead.walk_target(&sid).as_deref(), Some(jm.as_str()), "the device that would found asked its siblings, never the members");
    }

    /// The would-be founder's ask first reaches a member holding no copy either: that
    /// member answers it and founds nothing, since the sender stands first in the founding
    /// election; with the owner away, a lower asker's KeyPackage has it found here.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_member_with_no_copy_founds_nothing_on_the_founders_ask_first() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16b4");
        let (j_dev, j_master) = (kp(196), kp(197));
        let (jd, jm) = (j_dev.peer_id(), j_master.peer_id());
        let ids: Vec<(String, String)> = [(192u8, 193u8), (194, 195)].iter().map(|(d, m)| (kp(*d).peer_id(), kp(*m).peer_id())).collect();
        let [(od, om), (nd, nm)] = [ids[0].clone(), ids[1].clone()];
        super::super::resolver::update_many(&jm, [jd.as_str()]);
        for (d, m) in &ids {
            super::super::resolver::update_many(m, [d.as_str()]);
        }
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &jm, Some(MemberRole::Admin));
        member(&mut state, &nm, Some(MemberRole::Moderator));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::ModeratorPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let group = crate::crypto::subgroup_id(&sid, &cid);
        let mls = MlsManager::new(&j_dev, &j_master).unwrap();
        mls.lead.list_room(&sid, true);
        let judge = |device: &str, master: &str, online: &Peers| {
            let leaf = crate::crypto::LeafIdentity { device: device.to_string(), master: master.to_string() };
            super::super::mls_authority::founding_on_key_package(&mls, &state, &group, Some(&cid), &leaf, false, &jm, online)
        };
        let from_owner = judge(&od, &om, &rooms(&sid, &[&od, &jd, &nd]));
        // The owner away, we stand first: the lower member's ask founds here.
        let from_lower = judge(&nd, &nm, &rooms(&sid, &[&jd, &nd]));
        super::super::resolver::clear_all();
        assert_eq!(from_owner, super::super::mls_authority::FoundOn::NotHere, "a member founded a copy on the owner's ask first");
        assert_eq!(from_lower, super::super::mls_authority::FoundOn::Found, "precondition: a lower member's KeyPackage, both askers seatless, founds here");
    }

    /// Ask first holds what it is asked meanwhile: a KeyPackage that reaches a lone owner
    /// device whose founding waits is kept, founds nothing while the walk is short of a
    /// pass, and once the members seat nobody the batch tick founds the group and queues
    /// it; a held member banned or a device revoked since is judged again and left out.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_key_package_held_while_asking_first_is_seated_at_the_founding() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let sid = sid("a16b3");
        let (o_dev, o_master) = (kp(219), kp(220));
        let (od, om) = (o_dev.peer_id(), o_master.peer_id());
        let ids: Vec<(String, String)> = [(226u8, 227u8), (228, 229), (230, 199), (188, 189)].iter().map(|(d, m)| (kp(*d).peer_id(), kp(*m).peer_id())).collect();
        let [(jd, jm), (nd, nm), (bd, bm), (rd, rm)] = [ids[0].clone(), ids[1].clone(), ids[2].clone(), ids[3].clone()];
        super::super::resolver::update_many(&om, [od.as_str()]);
        for (d, m) in &ids {
            super::super::resolver::update_many(m, [d.as_str()]);
        }
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &jm, Some(MemberRole::Admin));
        member(&mut state, &nm, None);
        member(&mut state, &bm, None);
        member(&mut state, &rm, None);
        let online = rooms(&sid, &[&od, &jd, &nd, &bd, &rd]);
        let mut mls = MlsManager::new(&o_dev, &o_master).unwrap();
        mls.lead.list_room(&sid, true);
        let ask = |mls: &MlsManager, state: &ServerState, device: &str, master: &str, pkg: &[u8]| {
            let leaf = crate::crypto::LeafIdentity { device: device.to_string(), master: master.to_string() };
            let verdict = super::super::mls_authority::founding_on_key_package(mls, state, &sid, None, &leaf, false, &om, &online);
            if verdict == super::super::mls_authority::FoundOn::AsksFirst {
                super::super::mls_authority::hold_while_asking(mls, &sid, &leaf, pkg, false);
            }
            verdict
        };
        assert_eq!(ask(&mls, &state, &nd, &nm, b"n-pkg"), super::super::mls_authority::FoundOn::AsksFirst, "precondition: J may hold the group");
        assert_eq!(ask(&mls, &state, &bd, &bm, b"b-pkg"), super::super::mls_authority::FoundOn::AsksFirst);
        assert_eq!(ask(&mls, &state, &rd, &rm, b"r-pkg"), super::super::mls_authority::FoundOn::AsksFirst);
        let mut pending: HashMap<String, Vec<(String, Vec<u8>)>> = HashMap::new();
        let mut states = HashMap::from([(sid.clone(), state.clone())]);
        as_node(false, || super::super::mls_authority::found_on_held_packages(&mut mls, &states, &om, &online, &mut pending)).await;
        assert!(!mls.has_group(&sid) && pending.is_empty(), "a held KeyPackage founded a copy before J answered");
        // J says it cannot seat us; B is banned and R's device revoked meanwhile.
        let span = super::super::standing::membership_span(&state, &om);
        mls.lead.note_walk_ask(&sid, &jm, vec![jd.clone()], b"pkg".to_vec(), false, span);
        mls.lead.note_ack(&sid, &jd, &super::super::standing::package_tag(b"pkg"), super::super::standing::KpOutcome::Cannot);
        state.banned_members.insert(bm.clone(), AdminLwwReg::new(true, HlcTimestamp::zero("a"), 3));
        states.insert(sid.clone(), state.clone());
        super::super::resolver::mark_revoked(std::slice::from_ref(&rd));
        as_node(false, || super::super::mls_authority::found_on_held_packages(&mut mls, &states, &om, &online, &mut pending)).await;
        let queued: Vec<String> = pending.get(&sid).map(|v| v.iter().map(|(d, _)| d.clone()).collect()).unwrap_or_default();
        super::super::resolver::clear_all();
        assert!(mls.has_group(&sid), "the members seat nobody, yet the held KeyPackage founded nothing");
        assert_eq!(queued, vec![nd], "the founding seats the held asker, and no member banned or device revoked since");
        assert!(mls.lead.held_packages(&sid).is_empty(), "the founding left its packages held");
    }
}

#[cfg(test)]
mod t7_subleaf_tests {
    use super::*;
    use crate::crdt::admin_lww::AdminLwwReg;
    use crate::crdt::hlc::HlcTimestamp;
    use crate::crdt::operations::MemberRole;
    use crate::crdt::server_state::{ChannelVisibility, MemberInfo, ServerState};
    use crate::identity::native_identity::NativeKeypair;
    use super::super::standing::LOST_COPY_GRACE;
    use super::super::ws_client::WsCommand;
    use std::collections::{HashMap, HashSet};
    use std::time::{Duration, Instant};

    type Peers = HashMap<String, HashSet<String>>;
    type Rx = tokio::sync::mpsc::UnboundedReceiver<WsCommand>;

    fn kp(b: u8) -> NativeKeypair {
        NativeKeypair::from_secret_bytes(&[b; 32])
    }

    fn member(state: &mut ServerState, m: &str, role: Option<MemberRole>) {
        state.members.insert(m.to_string(), MemberInfo { peer_id: m.to_string(), display_name: m.to_string() });
        if let Some(role) = role {
            state.roles.insert(m.to_string(), AdminLwwReg::new(role, HlcTimestamp::zero("a"), 3));
        }
    }

    /// The devices a subgroup KeyPackage was carried to.
    fn packages_to(rx: &mut Rx) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            if let WsCommand::Carry { device, json, .. } = cmd
                && json.contains("\"mls_kp\"")
            {
                out.push(device);
            }
        }
        out
    }

    /// The copy has been missing past the grace already.
    fn missing_long(mls: &MlsManager, group: &str) {
        mls.lead.lost_copies_at(&[], Instant::now());
        mls.lead.lost_copies_at(&[group.to_string()], Instant::now() - LOST_COPY_GRACE - Duration::from_secs(1));
    }

    struct World {
        sid: String,
        cid: String,
        group: String,
        state: ServerState,
        om: String,
        od: String,
        jm: String,
        jd: String,
        mls: MlsManager,
        store: crate::crypto::CryptoStore,
        _tmp: crate::test_tmp::TestDir,
    }

    /// Owner O and admin J, each one device online; an admins-only channel; J holds the
    /// server group and no copy of the channel's subgroup.
    fn world(tag: &str, seed: u8) -> World {
        world_in(format!("{tag:0>40}"), seed)
    }

    fn world_in(sid: String, seed: u8) -> World {
        let (o_dev, o_master, j_dev, j_master) = (kp(seed), kp(seed + 1), kp(seed + 2), kp(seed + 3));
        let (od, om, jd, jm) = (o_dev.peer_id(), o_master.peer_id(), j_dev.peer_id(), j_master.peer_id());
        super::super::resolver::update_many(&om, [od.as_str()]);
        super::super::resolver::update_many(&jm, [jd.as_str()]);
        let mut state = ServerState::new(sid.clone(), "s".into(), om.clone());
        member(&mut state, &om, None);
        member(&mut state, &jm, Some(MemberRole::Admin));
        for channel in state.channels.values_mut() {
            channel.visibility = ChannelVisibility::AdminPlus;
        }
        let cid = state.subgroup_channel_ids()[0].clone();
        let group = crate::crypto::subgroup_id(&sid, &cid);
        let mut mls = MlsManager::new(&j_dev, &j_master).unwrap();
        mls.create_group(&sid).unwrap();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("t7sl.db").to_str().unwrap().to_string();
        let pass = "cd".repeat(32);
        crate::storage::MessageStore::open(&db, &pass).unwrap();
        let store = crate::crypto::CryptoStore::open(db, pass).unwrap();
        World { sid, cid, group, state, om, od, jm, jd, mls, store, _tmp: tmp }
    }

    impl World {
        fn ask(&mut self, state: &ServerState, online: &Peers, asked: &mut HashMap<String, Instant>, live: bool) -> Vec<String> {
            self.ask_in_grace(state, online, asked, live, &HashMap::new())
        }

        fn ask_in_grace(
            &mut self,
            state: &ServerState,
            online: &Peers,
            asked: &mut HashMap<String, Instant>,
            live: bool,
            welcome_grace: &HashMap<String, Instant>,
        ) -> Vec<String> {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            let states = HashMap::from([(self.sid.clone(), state.clone())]);
            ask_for_lost_subgroups(&mut self.mls, &self.store, &tx, online, &states, welcome_grace, asked, &self.jm, &self.jd, live);
            packages_to(&mut rx)
        }
    }

    fn rooms(room: &str, peers: &[&str]) -> Peers {
        [(room.to_string(), peers.iter().map(|p| p.to_string()).collect())].into()
    }

    /// A member holding its server group and no copy of a subgroup it may read asks that
    /// subgroup's coordinator only once the copy stayed missing past the grace, then at
    /// most once per pass.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_member_missing_a_subgroup_it_reads_asks_its_coordinator_once_a_pass() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let mut w = world("t7sl1", 201);
        let (state, online) = (w.state.clone(), rooms(&w.sid, &[&w.od, &w.jd]));
        let mut asked = HashMap::new();
        assert!(w.ask(&state, &online, &mut asked, true).is_empty(), "asked the moment the copy went missing");
        assert!(asked.is_empty());
        missing_long(&w.mls, &w.group);
        assert_eq!(w.ask(&state, &online, &mut asked, true), vec![w.od.clone()], "never asked the coordinator's device");
        assert!(asked.contains_key(&w.group), "the ask is not stamped, so its Welcome counts as unasked");
        assert!(w.ask(&state, &online, &mut asked, true).is_empty(), "asked again within a pass");
        asked.insert(w.group.clone(), Instant::now() - super::super::swarm::MLS_BOOTSTRAP_TIMEOUT - Duration::from_secs(1));
        assert_eq!(w.ask(&state, &online, &mut asked, true), vec![w.od.clone()], "no new ask once the pass lapsed");
        // A group off the last pass starts its grace over, so the table keeps only that pass.
        let t0 = Instant::now();
        w.mls.lead.lost_copies_at(&[], t0);
        assert!(w.mls.lead.lost_copies_at(&[w.group.clone()], t0 - LOST_COPY_GRACE).is_empty(), "a fresh entry is due at once");
        assert_eq!(w.mls.lead.lost_copies_at(&[w.group.clone()], t0), vec![w.group.clone()]);
        w.mls.lead.lost_copies_at(&[], t0);
        assert!(w.mls.lead.lost_copies_at(&[w.group.clone()], t0).is_empty(), "a group gone from a pass kept its old grace");
        super::super::resolver::clear_all();
    }

    /// Each gate alone keeps a member from asking: off our turn, a channel it may not
    /// read, no restriction, no server group, a ban, a device our roster refuses, a
    /// package handed out lately, a subgroup our own identity coordinates.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn nothing_asks_for_a_subgroup_without_a_member_that_qualifies() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let mut w = world("t7sl2", 211);
        let (state, online) = (w.state.clone(), rooms(&w.sid, &[&w.od, &w.jd]));
        let probe = |w: &mut World, state: &ServerState, online: &Peers, live: bool| {
            missing_long(&w.mls, &w.group);
            w.ask(state, online, &mut HashMap::new(), live)
        };
        assert_eq!(probe(&mut w, &state, &online, true), vec![w.od.clone()], "precondition: the member asks");
        assert!(probe(&mut w, &state, &online, false).is_empty(), "asked off its MLS turn");
        let mut blind = state.clone();
        member(&mut blind, &w.jm, Some(MemberRole::Member));
        assert!(probe(&mut w, &blind, &online, true).is_empty(), "asked for a channel it may not read");
        let mut open = state.clone();
        for channel in open.channels.values_mut() {
            channel.visibility = ChannelVisibility::Everyone;
        }
        assert!(probe(&mut w, &open, &online, true).is_empty(), "asked for a channel with no subgroup");
        let mut banned = state.clone();
        banned.banned_members.insert(w.jm.clone(), AdminLwwReg::new(true, HlcTimestamp::zero("a"), 3));
        assert!(probe(&mut w, &banned, &online, true).is_empty(), "a banned member asked");
        let mut deleted = state.clone();
        deleted.deleted = true;
        assert!(probe(&mut w, &deleted, &online, true).is_empty(), "asked for a deleted server");
        let grace = HashMap::from([(w.group.clone(), Instant::now())]);
        missing_long(&w.mls, &w.group);
        assert!(w.ask_in_grace(&state, &online, &mut HashMap::new(), true, &grace).is_empty(), "asked while a Welcome is due");
        let mut gone = state.clone();
        gone.members.remove(&w.jm);
        assert!(probe(&mut w, &gone, &online, true).is_empty(), "a former member asked (channel_readable_by's first rung)");
        // Our own identity coordinates with the owner away: the sibling path, not this one.
        let sibling = kp(219).peer_id();
        super::super::resolver::update_many(&w.jm, [w.jd.as_str(), sibling.as_str()]);
        let ours_only = rooms(&w.sid, &[&w.jd, &sibling]);
        assert!(probe(&mut w, &state, &ours_only, true).is_empty(), "asked our own identity's devices");
        w.mls.note_key_request_answered(&w.group, &w.om);
        assert!(probe(&mut w, &state, &online, true).is_empty(), "asked while the package it handed out may seat it");
        let mut no_server = world("t7sl2b", 211);
        no_server.mls = MlsManager::new(&kp(213), &kp(214)).unwrap();
        assert!(probe(&mut no_server, &state, &online, true).is_empty(), "asked without holding its server group");
        let mut holder = world("t7sl2d", 211);
        holder.mls.create_group(&holder.group).unwrap();
        assert!(probe(&mut holder, &state, &online, true).is_empty(), "asked for a subgroup it holds");
        let mut meeting = world_in(super::super::conference::conf_server_id("t7sl"), 211);
        let mut conf_state = state.clone();
        conf_state.server_id = meeting.sid.clone();
        let conf_cid = conf_state.subgroup_channel_ids()[0].clone();
        meeting.group = crate::crypto::subgroup_id(&meeting.sid, &conf_cid);
        let conf_online = rooms(&meeting.sid, &[&meeting.od, &meeting.jd]);
        assert!(probe(&mut meeting, &conf_state, &conf_online, true).is_empty(), "asked in a meeting");
        let mut revoked = world("t7sl2c", 211);
        super::super::resolver::mark_revoked(std::slice::from_ref(&revoked.jd));
        assert!(probe(&mut revoked, &state, &online, true).is_empty(), "a device our roster removed asked");
        super::super::resolver::clear_all();
    }

    /// The coordinator's half: a KeyPackage from a device that still has a stale leaf
    /// swaps that one leaf for a fresh one in one commit, and never a sibling's.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn the_coordinator_swaps_only_the_asking_devices_stale_leaf() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let w = world("t7sl3", 221);
        let (o_dev, o_master, j_dev, j_master, j2_dev) = (kp(221), kp(222), kp(223), kp(224), kp(229));
        let j2d = j2_dev.peer_id();
        super::super::resolver::update_many(&w.jm, [w.jd.as_str(), j2d.as_str()]);
        let mut owner = MlsManager::new(&o_dev, &o_master).unwrap();
        owner.create_group(&w.group).unwrap();
        let stale = MlsManager::new(&j_dev, &j_master).unwrap();
        let sibling = MlsManager::new(&j2_dev, &j_master).unwrap();
        for m in [&stale, &sibling] {
            owner.add_member(&w.group, &crate::crypto::throwaway_key_package_for_test(m, &w.group)).unwrap();
            owner.merge_pending_commit(&w.group).unwrap();
        }
        std::thread::sleep(Duration::from_millis(5));
        // The device came back with no MLS state: a new leaf key under the same device id.
        let lost = MlsManager::new(&j_dev, &j_master).unwrap();
        let fresh = crate::crypto::throwaway_key_package_for_test(&lost, &w.group);
        let rules = super::super::mls_authority::GroupRules::Server { state: &w.state, channel: Some(&w.cid) };
        let ourselves = crate::crypto::LeafIdentity { device: w.od.clone(), master: w.om.clone() };
        let (removals, adds) = super::super::mls_authority::plan_membership(
            &owner.group_leaves(&w.group),
            &owner.leaf_minted(&w.group),
            std::slice::from_ref(&w.jd),
            vec![(w.jd.clone(), fresh.clone())],
            |kp| owner.key_package_minted_for(kp, &w.group),
            &ourselves,
            &rules,
            None,
        );
        assert_eq!(removals, vec![w.jd.clone()], "the stale leaf leaves alongside its re-add, and only it");
        assert_eq!(adds.iter().map(|(d, _)| d.clone()).collect::<Vec<_>>(), vec![w.jd.clone()]);
        owner.commit_membership_as(&w.group, &removals, &adds, false).unwrap();
        owner.merge_pending_commit(&w.group).unwrap();
        let mut seated = owner.group_members(&w.group);
        seated.sort();
        let mut want = vec![w.od.clone(), w.jd.clone(), j2d.clone()];
        want.sort();
        assert_eq!(seated, want, "one leaf per device, the sibling's kept");
        assert!(owner.key_package_seated(&w.group, &fresh), "the device's seat is not its fresh leaf");
        super::super::resolver::clear_all();
    }

    /// A post into a channel we hold no copy of asks the coordinator at most once a pass,
    /// sharing the pass with every other ask for that subgroup, and stamps the ask.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_post_asks_for_a_missing_subgroup_once_a_pass() {
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::clear_all();
        let mut w = world("t7sl4", 231);
        let (state, online) = (w.state.clone(), rooms(&w.sid, &[&w.od, &w.jd]));
        let (sid, cid, jm) = (w.sid.clone(), w.cid.clone(), w.jm.clone());
        let post = |w: &mut World, asked: &mut HashMap<String, Instant>| {
            let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
            request_subgroup_bootstrap_once(&mut w.mls, &w.store, &tx, &online, &state, &sid, &cid, &jm, asked);
            packages_to(&mut rx)
        };
        let mut asked = HashMap::new();
        assert_eq!(post(&mut w, &mut asked), vec![w.od.clone()], "precondition: the post asks the coordinator");
        assert!(asked.contains_key(&w.group), "the post's ask is not stamped");
        assert!(post(&mut w, &mut asked).is_empty(), "a second post within the pass sent a second KeyPackage");
        let mut lost_ask = HashMap::from([(w.group.clone(), Instant::now())]);
        assert!(post(&mut w, &mut lost_ask).is_empty(), "a post right after the lost-copy ask sent a second KeyPackage");
        asked.insert(w.group.clone(), Instant::now() - super::super::swarm::MLS_BOOTSTRAP_TIMEOUT - Duration::from_secs(1));
        assert_eq!(post(&mut w, &mut asked), vec![w.od.clone()], "no ask once the pass lapsed");
        super::super::resolver::clear_all();
    }

    /// Every channel send driver asks through the once-a-pass gate.
    #[test]
    fn channel_sends_ask_for_a_missing_subgroup_through_the_pass_gate() {
        let src = include_str!("message_ops.rs").replace("\r\n", "\n");
        let prod = &src[..src.find("\n#[cfg(test)]").unwrap_or(src.len())];
        assert!(!prod.contains("request_subgroup_bootstrap("), "a channel send asks for a subgroup past the once-a-pass gate");
        assert_eq!(prod.matches("request_subgroup_bootstrap_once(").count(), 1, "the send driver lost its subgroup ask");
    }

    /// A coordinator's pull for a subgroup gets nothing new while our own ask for it is
    /// under a pass old; the server group's pulls and a lapsed ask are answered.
    #[test]
    fn a_pull_for_a_subgroup_we_asked_for_lately_gets_nothing_new() {
        let group = "s#c";
        let fresh = HashMap::from([(group.to_string(), Instant::now())]);
        let lapsed = HashMap::from([(group.to_string(), Instant::now() - super::super::swarm::MLS_BOOTSTRAP_TIMEOUT - Duration::from_secs(1))]);
        assert!(own_subgroup_ask_in_flight(&fresh, group, Some("c")), "a pull answered while our ask is in flight");
        assert!(!own_subgroup_ask_in_flight(&fresh, group, None), "a server-group pull waited on a subgroup rule");
        assert!(!own_subgroup_ask_in_flight(&lapsed, group, Some("c")), "a pull refused after our ask lapsed");
        assert!(!own_subgroup_ask_in_flight(&HashMap::new(), group, Some("c")), "a pull refused with no ask of ours");
        let other = HashMap::from([("s#d".to_string(), Instant::now())]);
        assert!(!own_subgroup_ask_in_flight(&other, group, Some("c")), "another subgroup's ask held this pull");
        // The KeyPackageRequest arm asks before it mints an answer.
        let src = include_str!("swarm.rs").replace("\r\n", "\n");
        let arm = &src[src.find("HavenMessage::MlsKeyPackageRequest { server_id, channel_id: kpr_channel_id, view } =>").expect("the arm")..];
        let gate = arm.find("own_subgroup_ask_in_flight(mls_bootstrap_requested, &group_key, kpr_channel_id.as_deref())").expect("the arm answers a pull past our own ask");
        let mint = arm.find("mint_group_key_package(").expect("the arm mints");
        assert!(gate < mint, "the arm mints before it checks our own ask");
        let block = &arm[gate..gate + arm[gate..].find("\n            }\n").expect("the gate's block ends")];
        assert!(block.contains("return;"), "the arm logs our own ask and answers anyway");
    }

    /// The batch tick takes the ask only on our MLS turn: a backgrounded or socket-down
    /// device takes none.
    #[test]
    fn the_batch_tick_asks_for_lost_subgroups_only_on_our_turn() {
        let src = include_str!("swarm.rs").replace("\r\n", "\n");
        let at = src.find("crypto_handler::ask_for_lost_subgroups(").expect("the batch tick asks for lost subgroups");
        let call = &src[at..at + src[at..].find(");").expect("the call ends")];
        assert!(call.trim_end().ends_with("mls_turn.live(),") || call.trim_end().ends_with("mls_turn.live()"), "the ask ignores the MLS turn: {call}");
    }
}

#[cfg(test)]
mod s300_sig_tests {
    //! HOL-SEC-300 L1: a post, edit or card is signed and kept only under an id that names
    //! its signer and the context it signs; deletions and legacy ids are untouched.
    use super::*;
    use crate::node::mid_commit;

    fn kp(seed: u8) -> crate::identity::native_identity::NativeKeypair {
        crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[seed; 32])
    }

    fn pk_b64(k: &crate::identity::native_identity::NativeKeypair) -> String {
        use base64::Engine as _;
        base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
    }

    fn ex(mid: &str) -> SignedExtras<'_> {
        SignedExtras { mid: Some(mid), order_us: Some(7), ..Default::default() }
    }

    /// A signature made over the payload directly, as a modified app would sign it.
    fn raw_sign(k: &crate::identity::native_identity::NativeKeypair, t: &str, ctx: &str, ts: i64, mid: &str, text: &str) -> (Option<String>, Option<String>) {
        let payload = message_signing_payload_v2(t, ctx, &k.peer_id(), ts, &ex(mid), text);
        sign_message(k, &pk_b64(k), &payload)
    }

    fn verifies(k: &crate::identity::native_identity::NativeKeypair, sig: &(Option<String>, Option<String>), t: &str, ctx: &str, ts: i64, mid: &str, text: &str) -> bool {
        verify_message_signature_v2(&k.peer_id(), sig.0.as_deref(), sig.1.as_deref(), t, ctx, ts, &ex(mid), text, &mut PkCache::new())
    }

    #[test]
    fn verify_refuses_an_m1_id_signed_by_another_author() {
        let (a, e) = (kp(41), kp(42));
        let x = mid_commit::mint(&a.peer_id(), "srv:chan");
        let squat = raw_sign(&e, "ch", "srv:chan", 5, &x, "squat");
        assert!(!verifies(&e, &squat, "ch", "srv:chan", 5, &x, "squat"), "live refuses E under A's id");
        let verdict = check_backfill_signature(
            &e.peer_id(), "ch", "srv:chan", 5, None, &ex(&x), "squat", squat.0.as_deref(), squat.1.as_deref(), &mut PkCache::new(),
        );
        assert_eq!(verdict, BackfillSig::Forged, "backfill drops the item whole");
        let dm = mid_commit::mint(&a.peer_id(), "friend");
        let squat_dm = raw_sign(&e, "dm", "friend", 5, &dm, "squat");
        assert!(!verifies(&e, &squat_dm, "dm", "friend", 5, &dm, "squat"));
        let real = raw_sign(&a, "ch", "srv:chan", 5, &x, "real");
        assert!(verifies(&a, &real, "ch", "srv:chan", 5, &x, "real"), "the author's own post verifies");
    }

    #[test]
    fn verify_refuses_an_m1_channel_id_on_a_dm_and_the_reverse() {
        let a = kp(43);
        let b = kp(44).peer_id();
        let ch = mid_commit::mint(&a.peer_id(), "srv:chan");
        let as_dm = raw_sign(&a, "dm", &b, 5, &ch, "x");
        assert!(!verifies(&a, &as_dm, "dm", &b, 5, &ch, "x"), "a channel id on a DM, its own author too");
        let dm = mid_commit::mint(&a.peer_id(), &b);
        let as_ch = raw_sign(&a, "ch", "srv:chan", 5, &dm, "x");
        assert!(!verifies(&a, &as_ch, "ch", "srv:chan", 5, &dm, "x"), "a DM id in a channel");
        let other_ch = raw_sign(&a, "ch", "srv:other", 5, &ch, "x");
        assert!(!verifies(&a, &other_ch, "ch", "srv:other", 5, &ch, "x"), "another channel");
    }

    #[test]
    fn sign_refuses_an_m1_id_not_minted_for_the_signer() {
        let (a, e) = (kp(45), kp(46));
        let x = mid_commit::mint(&a.peer_id(), "srv:chan");
        let (sig, pk) = sign_message_versioned(&e, &pk_b64(&e), "ch", "srv:chan", &e.peer_id(), 5, &ex(&x), "squat");
        assert!(sig.is_none() && pk.is_none(), "never sign a post every receiver drops");
        let (sig, _) = sign_message_versioned(&a, &pk_b64(&a), "ch", "srv:other", &a.peer_id(), 5, &ex(&x), "x");
        assert!(sig.is_none(), "nor the author's id in another context");
        let (sig, _) = sign_message_versioned(&a, &pk_b64(&a), "ch", "srv:chan", &a.peer_id(), 5, &ex(&x), "x");
        assert!(sig.is_some());
    }

    #[test]
    fn an_edit_and_a_card_by_the_author_of_an_m1_post_verify() {
        let a = kp(47);
        let x = mid_commit::mint(&a.peer_id(), "srv:chan");
        let edit = SignedExtras { mid: Some(&x), order_us: Some(7), lp_digest: Some(&"ab".repeat(32)), ..Default::default() };
        let (sig, pk) = sign_message_versioned(&a, &pk_b64(&a), "ch", "srv:chan", &a.peer_id(), 99, &edit, "edited");
        assert!(sig.is_some());
        assert_eq!(check_backfill_signature(
            &a.peer_id(), "ch", "srv:chan", 5, Some(99), &edit, "edited", sig.as_deref(), pk.as_deref(), &mut PkCache::new(),
        ), BackfillSig::Valid);
        let e = kp(48);
        let foreign = raw_sign(&e, "ch", "srv:chan", 99, &x, "edited");
        assert_eq!(check_backfill_signature(
            &e.peer_id(), "ch", "srv:chan", 5, Some(99), &ex(&x), "edited", foreign.0.as_deref(), foreign.1.as_deref(), &mut PkCache::new(),
        ), BackfillSig::Forged, "another member's edit of an m1 post");
    }

    #[test]
    fn a_moderators_delete_of_an_m1_post_still_verifies() {
        let (a, m) = (kp(49), kp(50));
        let x = mid_commit::mint(&a.peer_id(), "srv:chan");
        for t in ["ch-delete", "dm-delete"] {
            let (sig, pk) = sign_message_versioned(&m, &pk_b64(&m), t, "srv:chan", &m.peer_id(), 5, &ex(&x), "");
            assert!(sig.is_some(), "{t} signs");
            assert!(verify_message_signature_v2(
                &m.peer_id(), sig.as_deref(), pk.as_deref(), t, "srv:chan", 5, &ex(&x), "", &mut PkCache::new(),
            ), "{t} by a moderator verifies");
        }
    }

    #[test]
    fn a_legacy_id_still_verifies() {
        let (a, e) = (kp(51), kp(52));
        let legacy = "0123456789abcdef0123456789abcdef";
        for k in [&a, &e] {
            let (sig, pk) = sign_message_versioned(k, &pk_b64(k), "ch", "srv:chan", &k.peer_id(), 5, &ex(legacy), "x");
            assert!(verifies(k, &(sig, pk), "ch", "srv:chan", 5, legacy, "x"), "a legacy id carries no author claim");
        }
    }

    /// 0.14.4 verifies only hollow-msg2/3 and takes any id of the signed shape, so an
    /// m1 post must keep signing those payloads (DESIGN 1.7).
    #[test]
    fn a_new_post_signs_payload_v2_so_014_verifies_it() {
        let a = kp(53);
        let x = mid_commit::mint(&a.peer_id(), "srv:chan");
        assert!(is_signed_id_shape(&x) && x.len() <= 64);
        let extras = SignedExtras { mid: Some(&x), reply_to: None, file_id: None, order_us: Some(7), lp_digest: None, album: None, blob_pin: None, ext: None };
        assert_eq!(signature_version(&extras), 2);
        let payload = message_signing_payload_v2("ch", "srv:chan", &a.peer_id(), 5, &extras, "hi");
        assert_eq!(payload, format!("hollow-msg2:ch:srv:chan:{}:5:{x}:::7::hi", a.peer_id()));
        let (sig, pk) = sign_message_versioned(&a, &pk_b64(&a), "ch", "srv:chan", &a.peer_id(), 5, &extras, "hi");
        let (sig, pk) = (sig.unwrap(), pk.unwrap());
        let pk_bytes = { use base64::Engine as _; base64::engine::general_purpose::STANDARD.decode(&pk).unwrap() };
        let sig_bytes = { use base64::Engine as _; base64::engine::general_purpose::STANDARD.decode(&sig).unwrap() };
        assert!(crate::identity::native_identity::NativeKeypair::verify_peer_signature(&pk_bytes, &sig_bytes, payload.as_bytes()).unwrap());
    }
}

/// x2-hs286: whom a deferring device of ours hands what it was sent to commit.
#[cfg(test)]
mod lower_sibling {
    use super::*;
    use crate::crypto::mls_manager_test_keys::{bound, keypair, seat};

    /// Our committing sibling is the LOWEST of our devices below us that holds a leaf bound
    /// to our master (or none), is online, not revoked and not skipped; a lower leaf bound
    /// to another master never stands in for us, whatever the resolver says.
    #[test]
    fn the_lowest_online_unrevoked_sibling_commits_for_us() {
        let _l = super::super::resolver::test_lock();
        let ours = keypair(70).peer_id();
        let mut tags: Vec<u8> = vec![71, 72, 73, 74];
        tags.sort_by_key(|t| keypair(*t).peer_id());
        let [low, mid, foreign, top] = [tags[0], tags[1], tags[2], tags[3]];
        let (mut me, me_id) = bound(70, top);
        let group = "srv";
        me.create_group(group).unwrap();
        let mut ids = Vec::new();
        for (master, tag) in [(70, low), (70, mid), (80, foreign)] {
            let (member, id) = bound(master, tag);
            seat(&mut me, group, &member, &id);
            ids.push(id);
        }
        let [low_id, mid_id, foreign_id] = [ids[0].clone(), ids[1].clone(), ids[2].clone()];
        for id in [&low_id, &mid_id, &me_id] {
            super::super::resolver::update(id, &ours);
        }
        // Claimed ours by the resolver, but its leaf names the other master.
        super::super::resolver::update(&foreign_id, &ours);
        let online = |set: &[&String]| -> HashMap<String, std::collections::HashSet<String>> {
            HashMap::from([("srv".to_string(), set.iter().map(|s| s.to_string()).collect())])
        };
        let pick = |peers: &HashMap<String, std::collections::HashSet<String>>, skip: &[String]| {
            lower_committing_sibling(&me, group, &ours, &me_id, peers, skip)
        };
        let all = online(&[&low_id, &mid_id, &foreign_id]);
        let picked = [
            pick(&all, &[]),
            pick(&all, std::slice::from_ref(&low_id)),
            pick(&online(&[&mid_id, &foreign_id]), &[]),
            pick(&online(&[&foreign_id]), &[]),
        ];
        let defers = !we_commit_for_our_identity(&me, group, &ours, &me_id, &all, &[]);
        super::super::resolver::mark_revoked(std::slice::from_ref(&low_id));
        // A link that comes back keeps a revoked device out on its own mark.
        super::super::resolver::update(&low_id, &ours);
        let revoked = pick(&all, &[]);
        for id in [&low_id, &mid_id, &foreign_id, &me_id] {
            super::super::resolver::forget_for_test(id);
        }
        super::super::resolver::unmark_revoked(std::slice::from_ref(&low_id));
        assert_eq!(picked[0].as_deref(), Some(low_id.as_str()), "the lowest online sibling");
        assert_eq!(picked[1].as_deref(), Some(mid_id.as_str()), "a skipped (re-added) sibling stands aside");
        assert_eq!(picked[2].as_deref(), Some(mid_id.as_str()), "an offline sibling stands aside");
        assert_eq!(picked[3], None, "another master's lower leaf never commits for us");
        assert_eq!(revoked.as_deref(), Some(mid_id.as_str()), "a revoked sibling stands aside");
        assert!(defers, "we commit nothing while a sibling does");
    }
}
