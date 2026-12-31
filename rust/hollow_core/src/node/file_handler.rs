use std::collections::HashMap;
use std::path::PathBuf;

use base64::Engine;
use tokio::sync::mpsc;

use crate::crdt::server_state::ServerState;
use crate::crypto::{MlsManager, OlmManager, CryptoStore};
use crate::node::file_transfer;
use crate::node::image_convert;
use super::crypto_handler::{
    peer_is_reachable, ws_room_for_peer,
    send_mls_broadcast_topic, send_encrypted_message,
    send_message_to_peer,
};
use super::gossip;
use super::types::*;
use super::ws_stream_transfer;

/// Max automatic re-requests after a failed file decrypt or assembly before
/// surfacing FileFailed to the UI. A transient truncation race clears on the first
/// or second retry; a genuinely corrupt source will not, so it is capped.
const FILE_DECRYPT_MAX_RETRIES: u32 = 3;
/// How often a file whose stream was lost is asked for again by itself, until somebody asks
/// for it anew: each time its holder sends the whole of it once more.
pub(crate) const FILE_STREAM_REASKS: u8 = 5;

// ── Auto-download configuration (issue #41) ─────────────────────────────────
//
// Pushed by Dart via `set_auto_download_config` at bootstrap and on every
// settings change. `threshold_mb == 0` means auto-download is OFF. Overrides are
// keyed `dm:{master}` / `server:{server_id}`. Default-permissive when Dart never
// pushed, which matches the Dart-side default so old flows keep working.
//
// Pull paths are gated in Dart before any request is made; pushed streams are
// declined at FileHeader time. Senders also pre-negotiate via
// `HavenMessage::AutoDownloadPref`, but the receive-side gate is the enforcement.
pub(crate) struct AutoDownloadConf {
    pub threshold_mb: u32,
    pub overrides: HashMap<String, bool>,
}

/// On: everything that can be sent at all, since nothing over the send limit leaves.
pub(crate) const AUTO_DOWNLOAD_DEFAULT_MB: u32 = (file_transfer::DEFAULT_MAX_FILE_SIZE / (1024 * 1024)) as u32;

/// The threshold a stored `auto_download_threshold_mb` stands for now that the
/// setting is on or off: "0" is off, anything else (an old size too) or nothing is on.
pub(crate) fn auto_download_mb_from_setting(stored: Option<&str>) -> u32 {
    match stored.map(str::trim) {
        Some("0") => 0,
        _ => AUTO_DOWNLOAD_DEFAULT_MB,
    }
}

fn auto_download_conf() -> &'static std::sync::Mutex<AutoDownloadConf> {
    static CONF: std::sync::OnceLock<std::sync::Mutex<AutoDownloadConf>> =
        std::sync::OnceLock::new();
    CONF.get_or_init(|| {
        std::sync::Mutex::new(AutoDownloadConf {
            threshold_mb: AUTO_DOWNLOAD_DEFAULT_MB,
            overrides: HashMap::new(),
        })
    })
}

/// Replace the auto-download config (FFI `set_auto_download_config`).
pub(crate) fn set_auto_download_conf(threshold_mb: u32, overrides: HashMap<String, bool>) {
    if let Ok(mut conf) = auto_download_conf().lock() {
        conf.threshold_mb = threshold_mb;
        conf.overrides = overrides;
    }
}

/// The GLOBAL auto-download threshold in MB (no per-conversation override
/// applied). Advertised to our own siblings, whose mirrored pushes span every
/// conversation so no single override key applies. 0 = off.
pub(crate) fn global_auto_download_mb() -> u32 {
    auto_download_conf()
        .lock()
        .map(|c| c.threshold_mb)
        .unwrap_or(AUTO_DOWNLOAD_DEFAULT_MB)
}

/// The effective auto-download threshold in MB for a conversation
/// (`dm:{master}` / `server:{server_id}`). 0 = never auto-download.
pub(crate) fn effective_auto_download_mb(context_key: &str) -> u32 {
    let Ok(conf) = auto_download_conf().lock() else {
        return AUTO_DOWNLOAD_DEFAULT_MB;
    };
    match conf.overrides.get(context_key) {
        Some(false) => 0,
        Some(true) => {
            if conf.threshold_mb == 0 { AUTO_DOWNLOAD_DEFAULT_MB } else { conf.threshold_mb }
        }
        None => conf.threshold_mb,
    }
}

/// `true` when a filename matches a recorded voice message. The wire name is the
/// recorder temp file's basename, NOT the "Voice message.ogg" display name the UI
/// shows. A LEGACY fallback for pre-0.9.4 senders that do not set the header's
/// `voice` flag; keep the pattern in sync with the Dart twin `isVoiceMessageFile`.
pub(crate) fn is_voice_message_name(file_name: &str) -> bool {
    file_name == "Voice message.ogg"
        || (file_name.starts_with("voice_") && file_name.ends_with(".ogg"))
}

/// Ceiling on the voice-note auto-download exemption: 8 MB. A recorded note
/// is about 90 KB per 30 seconds (16 kHz mono, 24 kbps Opus), so this is well
/// over half an hour of speech and still nothing like a file push.
pub(crate) const VOICE_NOTE_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// `true` = this header really is a recorded voice note, on every field at once.
///
/// SECURITY (FILE-2): the exemption used to read `voice || name`, and both are
/// strings the SENDER chooses. With no size bound and no look at the extension, a
/// 34 MB header flagged `voice: true` with `ext: "exe"` landed on disk in a
/// conversation the user had turned auto-download OFF for. Every field must agree.
pub(crate) fn is_voice_note_exempt(size: u64, file_name: &str, ext: &str, voice: bool) -> bool {
    voice
        && is_voice_message_name(file_name)
        && ext.eq_ignore_ascii_case("ogg")
        && size <= VOICE_NOTE_MAX_BYTES
}

/// `true` = a PUSHED file transfer of `size` bytes may auto-register its stream in
/// this conversation. Genuine voice notes are exempt, but only when the flag, the
/// name, the extension and the size all say so (see `is_voice_note_exempt`).
pub(crate) fn auto_download_allows(
    size: u64,
    file_name: &str,
    ext: &str,
    context_key: &str,
    voice: bool,
) -> bool {
    if is_voice_note_exempt(size, file_name, ext, voice) {
        return true;
    }
    let mb = effective_auto_download_mb(context_key) as u64;
    mb > 0 && size <= mb * 1024 * 1024
}

/// `true` = a PUSHED server-channel file may register its stream: its channel is
/// on screen AND the auto-download settings take it. The voice-note exemption
/// therefore holds only in the channel on screen.
pub(crate) fn channel_push_allows(
    size: u64,
    file_name: &str,
    ext: &str,
    server_id: &str,
    channel_id: Option<&str>,
    voice: bool,
) -> bool {
    super::on_screen::channel_on_screen(server_id, channel_id)
        && auto_download_allows(size, file_name, ext, &format!("server:{server_id}"), voice)
}

/// Pushed files this session declined (auto-download off, or a channel not on
/// screen), so their stream bytes that still arrive are deleted, not parked. Every
/// member's post can add one, so the set is bounded: past [`Self::CAP`] the sender
/// identity holding the most entries gives up its oldest.
#[derive(Default)]
pub(crate) struct DeclinedFiles {
    /// File id -> the identity whose push put it here.
    files: HashMap<String, String>,
    /// Identity -> its files, oldest first.
    by_sender: HashMap<String, std::collections::VecDeque<String>>,
    /// Declined files whose pushed bytes have not arrived yet -> the pushing device and
    /// the key of its header.
    owed: HashMap<String, (String, FileKey)>,
    /// Files an ask of ours un-declined while their pushed bytes were still owed -> the
    /// same. Those bytes share the answer's stream id but not its key.
    lifted: HashMap<String, (String, FileKey)>,
}

impl DeclinedFiles {
    pub(crate) const CAP: usize = 1024;

    pub(crate) fn contains(&self, fid: &str) -> bool {
        self.files.contains_key(fid)
    }

    /// Declines `fid`, pushed by the device `sender` under `key`.
    pub(crate) fn insert(&mut self, fid: &str, sender: &str, key: FileKey) {
        if self.files.contains_key(fid) {
            return;
        }
        self.lifted.remove(fid);
        self.owed.insert(fid.to_string(), (sender.to_string(), key));
        if self.files.len() >= Self::CAP {
            let heaviest = self
                .by_sender
                .iter()
                .max_by(|a, b| a.1.len().cmp(&b.1.len()).then_with(|| b.0.cmp(a.0)))
                .map(|(s, _)| s.clone());
            if let Some(heaviest) = heaviest {
                let list = self.by_sender.get_mut(&heaviest);
                if let Some(old) = list.and_then(|l| l.pop_front()) {
                    self.files.remove(&old);
                    self.owed.remove(&old);
                }
                if self.by_sender.get(&heaviest).is_some_and(|l| l.is_empty()) {
                    self.by_sender.remove(&heaviest);
                }
            }
        }
        let share = crate::node::resolver::resolve(sender);
        self.files.insert(fid.to_string(), share.clone());
        self.by_sender.entry(share).or_default().push_back(fid.to_string());
    }

    pub(crate) fn remove(&mut self, fid: &str) -> bool {
        let Some(share) = self.files.remove(fid) else { return false };
        self.owed.remove(fid);
        if let Some(list) = self.by_sender.get_mut(&share) {
            list.retain(|f| f != fid);
            if list.is_empty() {
                self.by_sender.remove(&share);
            }
        }
        true
    }

    /// The declined push of `fid` delivered its bytes, which were deleted.
    pub(crate) fn note_discarded(&mut self, fid: &str) {
        self.owed.remove(fid);
    }

    /// An ask of ours wants `fid` after all: its answer must pass, and pushed bytes
    /// still on their way are remembered as the push's.
    pub(crate) fn lift(&mut self, fid: &str) {
        let owed = self.owed.get(fid).cloned();
        if !self.remove(fid) {
            return;
        }
        let Some(push) = owed else { return };
        if self.lifted.len() >= Self::CAP {
            // Fair under a flood of pushes: the identity holding the most gives one up.
            let mut held: HashMap<String, Vec<&String>> = HashMap::new();
            for (f, (d, _)) in &self.lifted {
                held.entry(crate::node::resolver::resolve(d)).or_default().push(f);
            }
            let evict = held.into_values().max_by_key(Vec::len).and_then(|fs| fs.into_iter().min().cloned());
            if let Some(evict) = evict {
                self.lifted.remove(&evict);
            }
        }
        self.lifted.insert(fid.to_string(), push);
    }

    /// The key of `sender`'s push of `fid` whose bytes were still owed when an ask lifted
    /// its decline; answers once.
    pub(crate) fn take_lifted(&mut self, fid: &str, sender: &str) -> Option<FileKey> {
        self.lifted.get(fid).is_some_and(|(d, _)| d == sender).then(|| self.lifted.remove(fid)).flatten().map(|(_, key)| key)
    }

    fn ids(&self) -> impl Iterator<Item = &String> {
        self.files.keys()
    }
}

/// A cut stream nobody asked for is asked again (an explicit pull, past every
/// gate) only while its push would still be let in: a channel's only while that
/// channel is on screen.
pub(crate) fn pushed_stream_may_reask(p: &PendingFileStream) -> bool {
    p.pushed && may_be_looked_at(p)
}

/// Whether the file `p` is of a DM, or of a channel on screen.
pub(crate) fn may_be_looked_at(p: &PendingFileStream) -> bool {
    p.server_id.is_empty() || super::on_screen::channel_on_screen(&p.server_id, Some(&p.channel_id))
}

/// Whether the header `p` was sent with no bytes behind it: its server's vault holds the
/// file, or the server is so large that members pull it from whoever has it. Mirrors the
/// sender's choice in `send_channel_file`. The answer to an ask always has its bytes.
pub(crate) fn pushed_without_bytes(
    server_states: &HashMap<String, ServerState>,
    gossip_overlays: &HashMap<String, gossip::GossipOverlay>,
    p: &PendingFileStream,
) -> bool {
    p.pushed
        && (gossip_overlays.contains_key(&p.server_id)
            || server_states.get(&p.server_id).is_some_and(|s| left_to_vault(s, &p.channel_id, p.is_image)))
}

/// Whether the cut stream of a header we hold is asked for again on our own.
pub(crate) fn cut_stream_may_reask(p: &PendingFileStream, asked: bool) -> bool {
    !p.stopped && p.reasks < FILE_STREAM_REASKS && (asked || !p.pushed || pushed_stream_may_reask(p))
}

/// Whether a header's transfer is one we already let in, which the auto-download gate does
/// not judge again.
pub(crate) fn stream_let_in(held: Option<&PendingFileStream>) -> bool {
    held.is_some_and(|p| !p.stopped)
}

/// Whether the post or DM `mid` is deleted here; one that cannot be read counts as deleted.
pub(super) fn post_deleted(store: &crate::storage::MessageStore, mid: &str) -> bool {
    !store.deleted_message_ids(&[mid.to_string()]).is_ok_and(|gone| gone.is_empty())
}

/// [`post_deleted`] of the post or DM a card belongs to; a card naming none is not deleted.
pub(super) fn message_deleted(store: &crate::storage::MessageStore, meta: &crate::storage::messages::StoredFile) -> bool {
    meta.message_id.as_deref().is_some_and(|mid| post_deleted(store, mid))
}

/// Whether the file of `meta` stays here although `peer` may read its channel: its post was
/// deleted, and `peer` is no device of our identity `us`.
pub(super) fn withheld_from(store: &crate::storage::MessageStore, meta: &crate::storage::messages::StoredFile, peer: &str, us: &str) -> bool {
    meta.context_type == "channel" && !super::resolver::same_identity(peer, us) && message_deleted(store, meta)
}

/// Why a file whose stream was lost is not asked for again although its row is incomplete:
/// it is expired or deleted here, in a channel we may no longer read or do not show, its
/// bytes were taken by the media budget and nobody `tapped` for them, or only a storage node
/// brings them.
fn reask_refused(
    store: &crate::storage::MessageStore,
    server_states: &HashMap<String, ServerState>,
    local_peer: &str,
    meta: &crate::storage::messages::StoredFile,
    tapped: bool,
) -> Option<&'static str> {
    use super::age_gate::{allowed_here, channel_hidden, hidden_when_closed, Platform};
    if meta.expired_at.is_some() {
        return Some("expired");
    }
    if meta.evicted_at.is_some() && !tapped {
        return Some("the media budget took it and nobody tapped for it");
    }
    if super::blob_ref::node_only(store, &meta.file_id) {
        return Some("only a storage node brings it");
    }
    if message_deleted(store, meta) {
        return Some("its message is deleted");
    }
    if meta.context_type != "channel" {
        return None;
    }
    let state = meta.context_id.split_once(':').and_then(|(sid, cid)| Some((server_states.get(sid)?, sid, cid)));
    let Some((state, sid, cid)) = state.filter(|(s, _, cid)| super::crypto_handler::channel_readable_by(s, local_peer, cid)) else {
        return Some("not ours to read any more");
    };
    let platform = Platform::current();
    let hidden = channel_hidden(store, platform, state, cid) || (!allowed_here(store, platform) && hidden_when_closed(store, sid, state));
    hidden.then_some("not shown on this device")
}

/// Advertise our auto-download preference to one peer DEVICE. Counterparty devices
/// get the effective threshold for the conversation with their identity; our own
/// siblings get the GLOBAL threshold, because their mirrored pushes span every
/// conversation, so no single override key applies.
pub(crate) fn advertise_auto_dl_pref_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_peer_str: &str,
    peer_str: &str,
) {
    let mb = if crate::node::resolver::same_identity(peer_str, local_peer_str) {
        global_auto_download_mb()
    } else {
        let master = crate::node::resolver::resolve(peer_str);
        effective_auto_download_mb(&format!("dm:{master}"))
    };
    super::olm_lane::carry(
        ws_cmd_tx, peer_str, None,
        &HavenMessage::AutoDownloadPref { mb },
        super::olm_lane::NoSession::Queue,
    );
}

/// Re-advertise the auto-download preference to every connected DM-room peer and
/// sibling after a settings change. Best effort: a device we share only a server
/// room with never receives an advert, and its own receive gate still enforces.
pub(crate) fn advertise_auto_dl_pref_to_all(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer_str: &str,
    device_peer_id: &str,
) {
    let mut advertised: std::collections::HashSet<&String> = std::collections::HashSet::new();
    for (room, peers) in ws_room_peers {
        for peer in peers {
            if peer == device_peer_id || peer == local_peer_str || advertised.contains(peer) {
                continue;
            }
            let is_sibling = crate::node::resolver::same_identity(peer, local_peer_str);
            let is_dm_room = *room
                == crate::node::types::dm_room_code(
                    local_peer_str,
                    &crate::node::resolver::resolve(peer),
                );
            if is_sibling || is_dm_room {
                advertise_auto_dl_pref_to_peer(ws_cmd_tx, local_peer_str, peer);
                advertised.insert(peer);
            }
        }
    }
    if !advertised.is_empty() {
        hollow_log!(
            "[HOLLOW-FILE] Re-advertised auto-download pref to {} peer device(s)",
            advertised.len()
        );
    }
}

/// SECURITY (0.8.5): `true` = this REMOTE file-metadata write may proceed.
///
/// `insert_file_metadata` is an UPSERT keyed on `file_id`: it deliberately
/// overwrites name, ext, mime, size and dimensions, so a minimal placeholder row
/// written by the background-fetch node gets filled in when the real FileHeader
/// arrives. With no owner check that same overwrite was reachable by anyone on an
/// ingest path: a friend or server member could send a FileHeader carrying SOMEONE
/// ELSE'S `file_id` and relabel their attachment, and a sync responder could do it
/// through `file_meta`, whose blob the item's v2 signature does not bind.
///
/// Rule: a file card belongs to the identity that first created it. Writes pass
/// when there is no row yet, or when the incoming sender resolves to the SAME
/// master as the stored one (the device-to-master collapse is required, because
/// the fetch path stores a master while the live path stores a device).
pub(crate) fn file_meta_write_allowed(
    store: &crate::storage::MessageStore,
    file_id: &str,
    incoming_sender: &str,
) -> bool {
    let Ok(Some(existing)) = store.get_file_metadata(file_id) else {
        return true; // No row yet — nothing to overwrite.
    };
    let owner = super::resolver::resolve(&existing.sender_id);
    if owner == super::resolver::resolve(incoming_sender) {
        return true;
    }
    hollow_log!(
        "[HOLLOW-SECURITY] REJECTED file metadata write for {file_id} from {incoming_sender} — the card belongs to {owner}"
    );
    false
}

/// Why a FileHeader may not deliver anything for `fid`, `None` when it may. The ONE
/// gate every header arm runs before it consumes a receipt, registers a key or
/// writes a byte.
///
/// The owner guard protects only the card, but the key a header registers is what
/// the file's stream decrypts under and inline bytes are the file itself. So a
/// header for a file we hold a row for comes from its owner or from the holder we
/// `asked`; a channel header comes from a current member who can read the channel.
pub(crate) fn file_header_refused(
    store: &crate::storage::MessageStore,
    server_states: &HashMap<String, ServerState>,
    fid: &str,
    sid: Option<&str>,
    cid: Option<&str>,
    sender: &str,
    asked: bool,
) -> Option<&'static str> {
    let master = super::resolver::resolve(sender);
    if sid.is_some_and(super::settled_out::kept_leave) {
        return Some("our leave of the server waits for its restore");
    }
    if let Some(sid) = sid {
        let reader = cid.zip(server_states.get(sid))
            .is_some_and(|(cid, s)| s.is_member(&master) && s.can_see_channel(&master, cid));
        if !reader {
            return Some("not a member who can read the channel");
        }
    }
    match store.get_file_metadata(fid) {
        Ok(Some(row)) if !asked && super::resolver::resolve(&row.sender_id) != master => {
            Some("the file belongs to someone else")
        }
        _ => None,
    }
}

/// Whether `fid`'s bytes are already on disk. A file's content never changes once
/// written, so no header, stream or chunk may deliver it again.
pub(crate) fn file_bytes_on_disk(store: &crate::storage::MessageStore, fid: &str) -> bool {
    matches!(
        store.get_file_metadata(fid),
        Ok(Some(meta)) if meta.completed_at.is_some()
            && meta.disk_path.as_ref().is_some_and(|p| std::path::Path::new(p).exists())
    )
}

/// Where `fid`'s bytes lie whole on disk, their key at hand: what nobody needs to ask for.
/// Stricter than [`file_bytes_on_disk`], since one cut short or unreadable is asked for.
pub(crate) fn whole_on_disk(store: &crate::storage::MessageStore, fid: &str) -> Option<String> {
    let meta = store.get_file_metadata(fid).ok().flatten().filter(|m| m.completed_at.is_some())?;
    let path = std::path::Path::new(meta.disk_path.as_deref()?);
    let whole = crate::node::at_rest::plaintext_len(path).is_ok_and(|len| len == meta.size_bytes)
        && (meta.size_bytes == 0 || crate::node::at_rest::read_range(path, 0, 1).is_ok());
    whole.then(|| path.to_string_lossy().into_owned())
}

/// The file card riding a verified sync item, when it may land. The item's
/// signature binds `file_id` but not the `file_meta` blob, so the blob must
/// describe exactly that file (a committed id hashes from it with the item's `mid`
/// and verified `author`), and ownership is judged against that `author`, never the
/// blob's own `sender` field.
pub(crate) fn synced_file_meta<'a>(
    store: &crate::storage::MessageStore,
    file_meta: Option<&'a super::types::SyncFileMetaItem>,
    signed_file_id: Option<&str>,
    mid: Option<&str>,
    author: &str,
    context: &str,
) -> Option<&'a super::types::SyncFileMetaItem> {
    let fm = file_meta?;
    if signed_file_id != Some(fm.fid.as_str()) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced file card {} riding an item signed for {signed_file_id:?}", fm.fid);
        return None;
    }
    if let Some(reason) = synced_card_claim_refused(fm, mid, author)
        .or_else(|| super::file_commit::card_mid_refused(mid, author, Some(context)))
    {
        hollow_log!("[HOLLOW-SECURITY] REJECTED synced file card {}: {reason}", fm.fid);
        return None;
    }
    file_meta_write_allowed(store, &fm.fid, author).then_some(fm)
}

/// Whether a write of `fid`'s card must keep the card held: one a device proof holds
/// is replaced only by another proven card (section 13), never a proof-less one.
pub(crate) fn meta_swap_refused(store: &crate::storage::MessageStore, fid: &str, proven: bool) -> bool {
    let held = !proven && store.change_proofs(&[], &[fid]).files.contains_key(fid);
    if held {
        hollow_log!("[HOLLOW-SECURITY] REJECTED a proof-less file card for {fid}: the card held is proven");
    }
    held
}

/// A channel file card is its author's change (section 13): judged at its post's date
/// (`place` = ((server, channel), post); `None` = a DM card, judged by nothing). `Err` =
/// refused, as is a card for a server we hold no state for; else the proof to keep
/// when it verifies.
///
/// `pulled` names the file when the header answers a holder we asked: one serving no
/// proof (a 0.13 member) is judged by the proof we keep for it, which counts only if it
/// signs this very card.
#[allow(clippy::too_many_arguments)]
pub(crate) fn header_meta_judged(
    store: &crate::storage::MessageStore,
    server_states: &HashMap<String, ServerState>,
    place: Option<((&str, &str), &str)>,
    card_owner: &str,
    ts: i64,
    digest: &str,
    dev: Option<Box<crate::crdt::operations::DevProof>>,
    pulled: Option<&str>,
) -> Result<Option<Box<crate::crdt::operations::DevProof>>, ()> {
    let Some(((sid, cid), mid)) = place else { return Ok(None) };
    let Some(state) = server_states.get(sid) else {
        hollow_log!("[HOLLOW-SECURITY] REJECTED a file card for {sid}, a server we hold no state for");
        return Err(());
    };
    let dev = dev.or_else(|| pulled.and_then(|fid| store.change_proofs(&[], &[fid]).files.remove(fid)).map(Box::new));
    let author = super::resolver::resolve(card_owner);
    let change = super::post_proof::Change { sid, cid, signer: &author, mid, at: ts, kind: super::post_proof::ChangeKind::FileMeta { digest } };
    let post_ts = store.get_channel_message_sig_row(mid).map_or(ts, |r| r.timestamp);
    if super::post_proof::change_refused(state, &change, post_ts, dev.as_deref(), "live") {
        return Err(());
    }
    Ok(dev.filter(|d| super::post_proof::change_proven(Some(d), &change).is_some()))
}

/// Keep `dev` with `fid`'s card only when the stored card is the one it proves
/// (`digest`); else the row keeps no proof it could not serve back.
pub(crate) fn keep_meta_proof(store: &crate::storage::MessageStore, fid: &str, digest: &str, dev: Option<&crate::crdt::operations::DevProof>) {
    let stored = store.get_file_metadata(fid).ok().flatten().map(|f| {
        super::post_proof::file_meta_digest(&f.file_id, &f.mime_type, f.is_image, f.width, f.height, f.thumb_b64.as_deref())
    });
    let _ = store.set_file_meta_dev(fid, dev.filter(|_| stored.as_deref() == Some(digest)));
}

/// Why a card riding a signed sync item may not describe its file.
pub(crate) fn synced_card_claim_refused(
    fm: &super::types::SyncFileMetaItem,
    mid: Option<&str>,
    author: &str,
) -> Option<&'static str> {
    let commit = fm.sha256.as_deref().zip(mid).map(|(sha256, mid)| super::file_commit::FileCommit {
        author, mid, size: fm.size, sha256, name: &fm.name, ext: &fm.ext, vthumb: fm.vthumb.as_ref(),
    });
    super::file_commit::claim_refused(&fm.fid, commit.as_ref())
}

/// How long a send call waits for the node to read its file before returning anyway.
const SEND_READ_WAIT: std::time::Duration = std::time::Duration::from_secs(15);

/// The send call waiting for its file, answered on every way out of
/// [`handle_send_file`] but one: a large send whose row stands drops it unanswered, as
/// does a command dropped before that (the node stopped), and the call reads that as
/// "not read".
struct SendRead(Option<tokio::sync::oneshot::Sender<Result<(), String>>>);

impl SendRead {
    fn answer(self, outcome: Result<(), String>) {
        if let Some(tx) = self.0 {
            let _ = tx.send(outcome);
        }
    }
}

/// Reports that the file of `message_id` was not sent, and why. Only for a send with
/// no row stored yet, so nobody else has heard of it.
async fn not_sent(event_tx: &mpsc::Sender<NetworkEvent>, message_id: &str, error: String) -> Result<(), String> {
    hollow_log!("[HOLLOW-FILE] SendFile refused: {error}");
    let _ = event_tx
        .send(NetworkEvent::FileFailed { file_id: message_id.to_string(), error: error.clone() })
        .await;
    Err(error)
}

/// Queues a file send and waits until the node needs the file no more: `Ok(true)` =
/// done with it, so the caller may delete it; `Ok(false)` = not read yet (the node
/// stopped, a large pass reads it later, or [`SEND_READ_WAIT`] passed), so the caller
/// must keep it; `Err` = refused,
/// and the file may be sent again. A photo's or a video's `Ok(true)` comes before its
/// conversion, whose refusal only [`NetworkEvent::FileFailed`] tells. The composer
/// deletes a voice recording only on `true`; a delete that beat the read failed the
/// send (#181).
pub(crate) async fn send_file_after_read(
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    mut payload: super::types::SendFilePayload,
) -> Result<bool, String> {
    let mid = payload.message_id.clone();
    let (tx, rx) = tokio::sync::oneshot::channel();
    payload.read = Some(tx);
    cmd_tx
        .send(super::types::NodeCommand::SendFile(Box::new(payload)))
        .await
        .map_err(|e| format!("Failed to send command: {e}"))?;
    match tokio::time::timeout(SEND_READ_WAIT, rx).await {
        Ok(Ok(outcome)) => outcome.map(|()| true),
        Ok(Err(_)) => {
            hollow_log!("[HOLLOW-FILE] SendFile mid={mid}: not read here, the caller keeps the file");
            Ok(false)
        }
        Err(_) => {
            hollow_log!("[HOLLOW-FILE] SendFile mid={mid}: the node had not read the file in time");
            Ok(false)
        }
    }
}

/// Handle NodeCommand::SendFile.
///
/// Image conversion is CPU work that used to run inline here, and a multi-MB GIF
/// froze the ENTIRE event loop for seconds. Convertible images now hop through
/// `spawn_blocking` and re-enter via `NodeCommand::SendFileConverted`.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_send_file(
    peer_id: Option<String>,
    server_id: Option<String>,
    channel_id: Option<String>,
    file_path: String,
    message_id: String,
    message_text: String,
    vthumb: Option<VideoThumbRef>,
    override_width: Option<u32>,
    override_height: Option<u32>,
    voice: bool,
    poster: Option<Vec<u8>>,
    album: Option<String>,
    read: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    // THIS device's keypair — signs the Olm key exchange (Fix A/B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_peer_id: &str,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
    gossip_overlays: &mut HashMap<String, gossip::GossipOverlay>,
    own_albums: &mut super::slow_mode::OwnAlbums,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-FILE] SendFile: {} mid={message_id}", crate::log::redact_file(&file_path));
    let read = SendRead(read);

    let path = std::path::Path::new(&file_path);
    let original_name = path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .to_string();
    let original_ext = path.extension()
        .unwrap_or_default()
        .to_string_lossy()
        .to_lowercase();

    // Photos the image path converts lose their metadata there; every other
    // file is cleaned here, by what its bytes are, before anything (the
    // poster, the file id, the share) sees them: a photo or video under any
    // name is still one (HOL-SEC-283).
    let strip = !converts_as_image(&original_ext);
    let max_size = file_size_limit(server_states, server_id.as_deref());
    // Only our own storage node carries a file past the limit (MR-2): a DM or Saved
    // messages file over it, with a node of ours configured, goes to the large pass (S7),
    // which reads nothing but its header before the route judges and never reads it
    // whole, then re-enters below. Any other file over the limit is refused unread; a
    // file whose header cannot be read is judged by its size on disk.
    let over = file_over_limit(path, max_size);
    if let (Some(peer), None, Some(size)) = (peer_id.as_ref(), server_id.as_ref(), over)
        && !voice
        && super::large_send::has_own_node(db_path, db_passphrase, local_peer_str).await
    {
        // The pass reads the file for minutes after this returns: the caller keeps it, and an
        // album's next file is not held behind this one. It hears so once the row stands, or
        // that no row could be written, which leaves nothing for a restart to tell.
        let started = start_large_send(
            peer, &message_id, &message_text, &original_name, &original_ext, album.as_deref(),
            (override_width.filter(|v| *v > 0), override_height.filter(|v| *v > 0)), size, path,
            event_tx, local_peer_str, device_peer_id, db_path, db_passphrase,
        )
        .await;
        if started.is_err() {
            read.answer(started);
        }
        return;
    }
    if let Some(len) = over {
        hollow_log!("[HOLLOW-FILE] File too large: {len} > {max_size}");
        let too_large = format!("File too large ({}MB limit)", max_size / 1024 / 1024);
        read.answer(not_sent(event_tx, &message_id, too_large).await);
        return;
    }
    // Channel moderation gates, asked before the read so that a refused file is still
    // the caller's to send again (a composer deletes what the node has read).
    if let Some(reason) = channel_file_send_rejection(
        server_states, &server_id, &channel_id, local_peer_str, &original_ext, own_albums, album.as_deref(),
        db_path, db_passphrase,
    ).await {
        read.answer(not_sent(event_tx, &message_id, reason).await);
        return;
    }
    let read_src = file_path.clone();
    let mut file_data = match tokio::task::spawn_blocking(move || {
        let path = std::path::Path::new(&read_src);
        if strip {
            super::media_strip::read_for_send(path)
        } else {
            crate::node::at_rest::read_all(path).map_err(|e| format!("Failed to read file: {e}"))
        }
    })
    .await
    .unwrap_or_else(|e| Err(format!("Failed to read file: {e}")))
    {
        Ok(d) => d,
        Err(e) => {
            read.answer(not_sent(event_tx, &message_id, e).await);
            return;
        }
    };

    // 3. Check size limit (34MB default, hard cap on default relay).
    if file_data.len() as u64 > max_size {
        hollow_log!("[HOLLOW-FILE] File too large: {} > {}", file_data.len(), max_size);
        let too_large = format!("File too large ({}MB limit)", max_size / 1024 / 1024);
        read.answer(not_sent(event_tx, &message_id, too_large).await);
        return;
    }

    // 4. Convert to WebP if image, honouring the user's quality tier (read from
    // app_settings per send: one KV lookup, so the cost is negligible). GIFs become
    // animated WebP at every tier and WebP inputs pass through untouched. No
    // size-based bypass: even a 20 KB PNG drops to 2-3 KB at Q=50, and the encode
    // cost on small files is trivial.
    let mime = file_transfer::mime_from_ext(&original_ext);
    let is_image = file_transfer::is_image_mime(&mime);

    // The send stamp is taken HERE, in command order, not after the conversion
    // hop: conversions finish in any order (an animated GIF encodes slowest),
    // and an album's items must keep the order they were sent in.
    let order_us = crate::chat_clock::next_send_stamp_us();

    let needs_convert = converts_as_image(&original_ext);

    if needs_convert {
        read.answer(Ok(()));
        // CPU-heavy conversion: hop off the event loop and re-enter via
        // SendFileConverted, so messages, CRDT and call signaling keep flowing.
        spawn_image_conversion(
            peer_id, server_id, channel_id, message_id, message_text,
            vthumb, original_name, is_image, voice, album, order_us,
            file_data, original_ext, override_width, override_height,
            cmd_tx.clone(), event_tx.clone(), db_path, db_passphrase,
        );
        return;
    }

    // ffmpeg's stderr probe can fail (0x0 dims) — treat zero as absent so the
    // poster-derived fallback below can take over.
    let override_width = override_width.filter(|v| *v > 0);
    let override_height = override_height.filter(|v| *v > 0);

    // Video send with a Dart-extracted poster frame: encode the wire poster off the
    // event loop, the same spawn_blocking hop the image conversion uses, then
    // resume at finish_send_file via SendFileConverted.
    if !is_image && let Some(poster_bytes) = poster.filter(|p| !p.is_empty()) {
        read.answer(Ok(()));
        spawn_video_poster_encode(
            peer_id, server_id, channel_id, message_id, message_text,
            vthumb, original_name, voice, album, order_us,
            std::mem::take(&mut file_data), original_ext,
            override_width, override_height, poster_bytes,
            cmd_tx.clone(),
        );
        return;
    }

    // Non-image files continue inline, using Dart-supplied dimensions if any (the
    // video preview path passes the source video's dimensions through here).
    let final_data = std::mem::take(&mut file_data);
    let final_ext = original_ext.clone();
    let sent = finish_send_file(
        peer_id, server_id, channel_id, message_id, message_text,
        vthumb, original_name, is_image,
        final_data, final_ext, override_width, override_height,
        None, voice, album, order_us, None,
        event_tx, server_states, bundle_keypair, device_keypair, pub_key_b64, local_peer_str,
        device_peer_id, olm, crypto_store, mls,
        ws_cmd_tx, cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends,
        peer_auto_dl, gossip_overlays, db_path, db_passphrase,
    ).await;
    read.answer(sent);
}

/// Keep a large send's row, then start its pass. The row is committed before the pass reads
/// a byte: from here the send goes on after a restart or is told as not sent. `Err` = no row
/// was written, so nothing is sent.
#[allow(clippy::too_many_arguments)]
async fn start_large_send(
    peer: &str,
    message_id: &str,
    text: &str,
    name: &str,
    ext: &str,
    album: Option<&str>,
    dims: (Option<u32>, Option<u32>),
    size: u64,
    path: &std::path::Path,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer_str: &str,
    device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
) -> Result<(), String> {
    if super::large_send::stopped() {
        return Ok(());
    }
    // Taken before the row shows: the restart scan must never see this send without its pass.
    let Some(guard) = super::large_send::begin(message_id, device_peer_id, 1, false) else {
        hollow_log!("[HOLLOW-FILE] SendFile mid={message_id}: already being prepared");
        return Ok(());
    };
    let order_us = crate::chat_clock::next_send_stamp_us();
    let row = super::large_resume::new_row(device_peer_id, peer, message_id, text, name, ext, album, dims, order_us, size, path);
    let kept = match row {
        Ok(row) => {
            let mine = row.clone();
            super::large_resume::with_store(db_path, db_passphrase, move |s| s.large_send_add(&mine))
                .await
                .map(|new| (new, row))
                // The database's own words never reach a toast.
                .map_err(|e| {
                    hollow_log!("[HOLLOW-FILE] SendFile mid={message_id}: no row for this large send ({e})");
                    "Failed to store file".to_string()
                })
        }
        Err(e) => Err(format!("Failed to read file: {e}")),
    };
    match kept {
        Ok((true, row)) => super::large_send::start(
            row, guard, local_peer_str.to_owned(), db_path.to_owned(), db_passphrase.to_owned(),
        ),
        Ok((false, _)) => hollow_log!("[HOLLOW-FILE] SendFile mid={message_id}: this send is held already"),
        Err(error) => return not_sent(event_tx, message_id, error).await,
    }
    Ok(())
}

/// Poster-encode hop for video sends: `encode_video_poster` decodes and re-encodes
/// on the blocking pool, then re-enters the event loop with the UNCHANGED file
/// bytes plus the poster thumb and its dimension fallback.
#[allow(clippy::too_many_arguments)]
fn spawn_video_poster_encode(
    peer_id: Option<String>,
    server_id: Option<String>,
    channel_id: Option<String>,
    message_id: String,
    message_text: String,
    vthumb: Option<VideoThumbRef>,
    original_name: String,
    voice: bool,
    album: Option<String>,
    order_us: i64,
    file_data: Vec<u8>,
    original_ext: String,
    override_width: Option<u32>,
    override_height: Option<u32>,
    poster_bytes: Vec<u8>,
    cmd_tx: mpsc::Sender<super::types::NodeCommand>,
) {
    tokio::spawn(async move {
        let encoded = tokio::task::spawn_blocking(move || encode_video_poster(&poster_bytes))
            .await
            .ok()
            .flatten();
        let (thumb, poster_w, poster_h) = match encoded {
            Some((b64, w, h)) => (Some(b64), Some(w), Some(h)),
            None => (None, None, None),
        };
        // Real source dims when the probe worked; else the poster's own
        // (scaled, aspect-true) dims so receivers still size the bubble right.
        let width = override_width.or(poster_w);
        let height = override_height.or(poster_h);
        let _ = cmd_tx
            .send(super::types::NodeCommand::SendFileConverted(Box::new(
                super::types::SendFileConvertedPayload {
                    peer_id, server_id, channel_id, message_id, message_text,
                    vthumb, original_name, is_image: false,
                    final_data: file_data, final_ext: original_ext,
                    width, height, thumb, voice, album, order_us, large: None,
                },
            )))
            .await;
    });
}

/// Max side of the blurred-placeholder thumbnail riding an IMAGE FileHeader
/// (issue #41 carry-over). 32 px lossy WebP ≈ a few hundred bytes.
const FILE_THUMB_MAX_DIM: u32 = 32;
/// Max ENCODED size of a video poster riding the FileHeader `thumb` field (a crisp
/// frame up to 400 px). The relay's offline rings are byte-budgeted at 1 MB per
/// channel topic, so ~24 KB per video message is a comfortable share.
const VIDEO_POSTER_MAX_BYTES: usize = 24 * 1024;
/// Receive-side cap on the base64 `thumb` field — bounds both the image
/// blur thumb (a few hundred bytes) and the video poster (≤24 KB binary ≈
/// 32 KB base64). Anything larger is a malformed/hostile header.
pub(crate) const FILE_THUMB_MAX_B64_LEN: usize = 48 * 1024;

/// Longest side a header thumb may declare: blur placeholders are 32 px, video
/// posters at most 400.
const FILE_THUMB_RECV_MAX_DIM: u32 = 512;

/// Receive-side acceptance filter for the envelope-borne `thumb`: images get the
/// tiny blur placeholder, videos the poster frame, and anything else, anything
/// oversized or anything that is not a placeholder-sized WebP is dropped before it
/// reaches the DB or UI. ONE helper, so every ingest path stays in lockstep. The
/// pixels are judged where they cross to Dart (`peer_thumb_for_display`), off the
/// event loop.
pub(crate) fn accept_header_thumb(thumb: Option<String>, img: bool, mime: &str) -> Option<String> {
    thumb.filter(|t| {
        (img || mime.starts_with("video/"))
            && !t.is_empty()
            && t.len() <= FILE_THUMB_MAX_B64_LEN
            && header_thumb_is_small_webp(t)
    })
}

fn header_thumb_is_small_webp(b64: &str) -> bool {
    base64::engine::general_purpose::STANDARD
        .decode(b64)
        .ok()
        .and_then(|raw| image_convert::webp_header_dimensions(&raw))
        .is_some_and(|(w, h)| {
            (1..=FILE_THUMB_RECV_MAX_DIM).contains(&w) && (1..=FILE_THUMB_RECV_MAX_DIM).contains(&h)
        })
}

/// Encode a video poster frame into the bounded lossy WebP that rides the
/// FileHeader, stepping down through smaller max dimensions until it fits the wire
/// budget. The returned dimensions are aspect-true to the source video, so they
/// double as the header w/h fallback when the ffmpeg probe yielded none.
pub(crate) fn encode_video_poster(data: &[u8]) -> Option<(String, u32, u32)> {
    for max_dim in [400u32, 320, 256] {
        if let Ok((bytes, w, h)) = image_convert::convert_to_webp_preview(data, max_dim)
            && !bytes.is_empty()
            && bytes.len() <= VIDEO_POSTER_MAX_BYTES
        {
            return Some((base64::engine::general_purpose::STANDARD.encode(&bytes), w, h));
        }
    }
    None
}

/// Tiny blurred-placeholder thumbnail from the ORIGINAL image bytes, decoded once
/// more on the blocking pool because the conversion path may produce animated WebP
/// the `image` crate cannot re-decode. None on failure: no blur preview.
fn generate_file_thumb(original_data: &[u8]) -> Option<String> {
    let (bytes, _, _) = image_convert::convert_to_webp_preview(original_data, FILE_THUMB_MAX_DIM).ok()?;
    if bytes.is_empty() || bytes.len() > FILE_THUMB_MAX_B64_LEN / 2 {
        return None;
    }
    Some(base64::engine::general_purpose::STANDARD.encode(&bytes))
}

/// A photo ready to send: its bytes, extension, width and height.
type ConvertedImage = (Vec<u8>, String, Option<u32>, Option<u32>);

/// Whether a file of this name takes the image path, whose every arm drops
/// the photo's metadata.
fn converts_as_image(ext: &str) -> bool {
    file_transfer::is_image_mime(&file_transfer::mime_from_ext(ext))
        && (image_convert::should_convert_to_webp(ext) || ext == "webp" || ext == "gif")
}

/// The moved step-4 conversion block: runs on the blocking pool, never the
/// event loop. Returns the photo and its blur thumb; an Err is the reason the
/// photo was not sent.
fn convert_image_for_send(
    file_data: Vec<u8>,
    original_ext: &str,
    webp_quality: image_convert::WebpQuality,
    override_width: Option<u32>,
    override_height: Option<u32>,
) -> Result<(ConvertedImage, Option<String>), String> {
    // Placeholder thumb first, from the ORIGINAL bytes (issue #41 carry-over).
    let thumb = generate_file_thumb(&file_data);
    let converted = convert_image_data(file_data, original_ext, webp_quality, override_width, override_height)
        .map_err(|e| {
            if e == UNSENDABLE_IMAGE {
                return e;
            }
            hollow_log!("[HOLLOW-FILE] metadata strip refused a photo: {e}");
            super::media_strip::REFUSED.to_string()
        })?;
    Ok((converted, thumb))
}

/// Why a photo was not sent: whatever we send must pass every receiver's image
/// check (AR-28), or it would arrive as "Can't show this image".
pub(crate) const UNSENDABLE_IMAGE: &str = "Hollow can't send this image because it is too large or damaged.";

/// The last step for every photo: the exact bytes about to leave pass the check a
/// receiver runs, else the send stops here with [`UNSENDABLE_IMAGE`].
fn receivers_can_show(converted: ConvertedImage) -> Result<ConvertedImage, String> {
    match super::image_check::check(&converted.0) {
        Ok(_) => Ok(converted),
        Err(why) => {
            hollow_log!("[HOLLOW-FILE] not sending a photo receivers would refuse: it {why}");
            Err(UNSENDABLE_IMAGE.to_string())
        }
    }
}

/// Every arm drops the photo's metadata: a re-encode leaves it behind, and
/// the arms that send the original strip its container instead (C-FILES-03).
fn convert_image_data(
    file_data: Vec<u8>,
    original_ext: &str,
    webp_quality: image_convert::WebpQuality,
    override_width: Option<u32>,
    override_height: Option<u32>,
) -> Result<ConvertedImage, String> {
    convert_image_arms(file_data, original_ext, webp_quality, override_width, override_height)
        .and_then(receivers_can_show)
}

fn convert_image_arms(
    file_data: Vec<u8>,
    original_ext: &str,
    webp_quality: image_convert::WebpQuality,
    override_width: Option<u32>,
    override_height: Option<u32>,
) -> Result<ConvertedImage, String> {
    let original = |data: Vec<u8>| -> Result<_, String> {
        let out = super::media_strip::strip_image(data)?;
        let dims = image_convert::get_image_dimensions(&out).ok();
        Ok((out, original_ext.to_string(), dims.map(|d| d.0), dims.map(|d| d.1)))
    };
    // ANIMATED sources first, decided from the BYTES. Branching on the extension is
    // what froze an APNG and flattened an animated WebP to frame 0.
    if image_convert::is_animated_image(&file_data) {
        return match image_convert::convert_animation_to_webp(&file_data, webp_quality) {
            Ok((webp_data, w, h)) => {
                hollow_log!(
                    "[HOLLOW-FILE] Converted animation to animated WebP ({:?}): {}KB -> {}KB ({}x{})",
                    webp_quality, file_data.len() / 1024, webp_data.len() / 1024, w, h
                );
                Ok((webp_data, "webp".to_string(), Some(w), Some(h)))
            }
            Err(e) => {
                // The original rather than a frozen frame.
                hollow_log!("[HOLLOW-FILE] Animation conversion failed, sending the original: {e}");
                original(file_data)
            }
        };
    }
    if image_convert::should_convert_to_webp(original_ext) {
        match image_convert::convert_to_webp_with_quality(&file_data, webp_quality) {
            Ok((webp_data, w, h)) => {
                hollow_log!("[HOLLOW-FILE] Converted to WebP ({:?}): {}KB -> {}KB ({}x{})",
                    webp_quality, file_data.len() / 1024, webp_data.len() / 1024, w, h);
                Ok((webp_data, "webp".to_string(), Some(w), Some(h)))
            }
            Err(e) => {
                hollow_log!("[HOLLOW-FILE] WebP conversion failed, sending the original: {e}");
                original(file_data)
            }
        }
    } else if original_ext == "webp" {
        match image_convert::strip_webp_metadata(&file_data) {
            Ok(stripped) => {
                let dims = image_convert::get_image_dimensions(&stripped).ok();
                Ok((stripped, original_ext.to_string(), dims.map(|d| d.0), dims.map(|d| d.1)))
            }
            Err(_) => original(file_data),
        }
    } else {
        // A `.gif` that is no GIF (every real one took the encoder above): its
        // bytes decide how it is cleaned.
        let out = super::media_strip::strip_image(file_data)?;
        Ok((out, original_ext.to_string(), override_width, override_height))
    }
}

/// Channel moderation gates for a file send (posting permission, mute, media-only,
/// slow mode, where an album is one post). Returns Some(reason) when the send must be
/// rejected with FileFailed.
#[allow(clippy::too_many_arguments)]
async fn channel_file_send_rejection(
    server_states: &HashMap<String, ServerState>,
    server_id: &Option<String>,
    channel_id: &Option<String>,
    local_peer_str: &str,
    original_ext: &str,
    own_albums: &mut super::slow_mode::OwnAlbums,
    album: Option<&str>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<String> {
    let (Some(sid), Some(cid)) = (server_id, channel_id) else { return None; };
    let server = server_states.get(sid)?;
    if !server.can_post_in_channel(local_peer_str, cid) {
        return Some("You don't have permission to post in this channel".to_string());
    }
    if let Some(message) = super::message_ops::change_send_error(server, local_peer_str, cid) {
        return Some(message);
    }
    if server.is_channel_media_only(cid) {
        let mime = file_transfer::mime_from_ext(original_ext);
        let is_media = file_transfer::is_image_mime(&mime) || mime.starts_with("video/");
        if !is_media {
            return Some(
                "This is a media-only channel. Only images, GIFs, and videos can be posted"
                    .to_string(),
            );
        }
    }
    super::slow_mode::file_send_refusal(own_albums, server, local_peer_str, sid, cid, album, db_path, db_passphrase).await
}

/// The step-4 conversion dispatch: read the user's quality tier, hop the CPU-heavy
/// image conversion onto the blocking pool, and re-enter the event loop via
/// NodeCommand::SendFileConverted when done.
#[allow(clippy::too_many_arguments)]
fn spawn_image_conversion(
    peer_id: Option<String>,
    server_id: Option<String>,
    channel_id: Option<String>,
    message_id: String,
    message_text: String,
    vthumb: Option<VideoThumbRef>,
    original_name: String,
    is_image: bool,
    voice: bool,
    album: Option<String>,
    order_us: i64,
    file_data: Vec<u8>,
    original_ext: String,
    override_width: Option<u32>,
    override_height: Option<u32>,
    cmd_tx: mpsc::Sender<super::types::NodeCommand>,
    event_tx: mpsc::Sender<NetworkEvent>,
    db_path: &str,
    db_passphrase: &str,
) {
    let webp_quality = {
        crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|s| s.load_setting("image_quality").ok().flatten())
            .map(|s| image_convert::WebpQuality::from_setting(&s))
            .unwrap_or_default()
    };
    tokio::spawn(async move {
        let converted = tokio::task::spawn_blocking(move || {
            convert_image_for_send(file_data, &original_ext, webp_quality, override_width, override_height)
        })
        .await;
        let (final_data, final_ext, width, height, thumb) = match converted {
            Ok(Ok(((data, ext, w, h), thumb))) => (data, ext, w, h, thumb),
            Ok(Err(refused)) => {
                let _ = not_sent(&event_tx, &message_id, refused).await;
                return;
            }
            Err(e) => {
                // spawn_blocking join failure (panic in codec) — surface as a
                // failed send via the resume handler's empty-data guard.
                hollow_log!("[HOLLOW-FILE] Conversion task panicked: {e}");
                (Vec::new(), String::new(), None, None, None)
            }
        };
        let _ = cmd_tx
            .send(super::types::NodeCommand::SendFileConverted(Box::new(
                super::types::SendFileConvertedPayload {
                    peer_id, server_id, channel_id, message_id, message_text,
                    vthumb, original_name, is_image,
                    final_data, final_ext, width, height,
                    thumb, voice, album, order_us, large: None,
                },
            )))
            .await;
    });
}

/// Steps 5+ of the original SendFile flow (file id, local store, metadata,
/// signing, DM/channel fan-out, streaming). Runs on the event loop; reached
/// either inline (non-image) or via SendFileConverted (converted image). `Err` = not
/// sent: every refusal comes before the first row, so nobody holds a card for it.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn finish_send_file(
    peer_id: Option<String>,
    server_id: Option<String>,
    channel_id: Option<String>,
    message_id: String,
    message_text: String,
    vthumb: Option<VideoThumbRef>,
    original_name: String,
    is_image: bool,
    final_data: Vec<u8>,
    final_ext: String,
    width: Option<u32>,
    height: Option<u32>,
    thumb: Option<String>,
    voice: bool,
    album: Option<String>,
    // Taken when the send command arrived; see handle_send_file.
    order_us: i64,
    large: Option<Box<super::large_send::LargeSealed>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    // THIS device's keypair — signs the Olm key exchange (Fix A/B).
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_peer_id: &str,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
    gossip_overlays: &mut HashMap<String, gossip::GossipOverlay>,
    db_path: &str,
    db_passphrase: &str,
) -> Result<(), String> {
    if let (Some(l), Some(peer_str)) = (large, peer_id.as_ref()) {
        let send = LargeFinish {
            peer_str, message_id: &message_id, message_text: &message_text, original_name: &original_name,
            final_ext: &final_ext, is_image, width, height, thumb: &thumb, voice, album: album.as_deref(),
        };
        Box::pin(finish_large_send(
            *l, send, event_tx, server_states, bundle_keypair, device_keypair, pub_key_b64, local_peer_str, device_peer_id,
            olm, crypto_store, ws_cmd_tx, cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends, peer_auto_dl,
            db_path, db_passphrase,
        ))
        .await;
        // Its refusals are told by the event alone: the send call was answered long ago.
        return Ok(());
    }
    if final_data.is_empty() {
        // Conversion task panicked (empty sentinel from handle_send_file).
        return not_sent(event_tx, &message_id, "Image conversion failed".to_string()).await;
    }

    let file_size = final_data.len() as u64;
    // A DM post sealed for our own storage node: the file id hashes the bytes that were sealed.
    let blob_node = crate::storage::MessageStore::lease(db_path, db_passphrase).ok().and_then(|store| {
        super::blob_send::wants_blob(
            &store, local_peer_str, device_peer_id,
            peer_id.is_some() && server_id.is_none(), file_size,
        )
    });
    let want_blob = blob_node.is_some();
    let Ok((final_data, sha256, sealed)) = tokio::task::spawn_blocking(move || {
        let (sha256, sealed) = super::blob_send::seal_for_send(&final_data, want_blob);
        (final_data, sha256, sealed)
    })
    .await
    else {
        return not_sent(event_tx, &message_id, "Failed to hash the file".to_string()).await;
    };
    let file_id = super::file_commit::file_id_for(&super::file_commit::FileCommit {
        author: local_peer_str,
        mid: &message_id,
        size: file_size,
        sha256: &sha256,
        name: &original_name,
        ext: &final_ext,
        vthumb: vthumb.as_ref(),
    });
    let total_chunks = 0u32; // 0 = streamed transfer
    let final_mime = file_transfer::mime_from_ext(&final_ext);

    // Decided ONCE for both the copy kept here and the channel send: a non-image file
    // on a server of six or more is streamed to nobody and left to the vault, which
    // never takes a restricted channel's file.
    let use_vault_only = server_id
        .as_deref()
        .and_then(|sid| server_states.get(sid))
        .zip(channel_id.as_deref())
        .is_some_and(|(s, cid)| left_to_vault(s, cid, is_image));

    hollow_log!("[HOLLOW-FILE] File {file_id}: {file_size} bytes (vault={use_vault_only})");

    // 6. Store file locally. One left to the vault too: its upload may fail or be cut short
    // by a quit, too few holders may be online later, and members then get it from here.
    let final_path = file_transfer::final_file_path(&file_id, &final_ext);
    let dest = final_path.clone();
    let bytes = final_data.clone();
    let wrote = tokio::task::spawn_blocking(move || crate::node::at_rest::write_all(&dest, &bytes))
        .await
        .unwrap_or_else(|e| Err(format!("write task failed: {e}")));
    if let Err(e) = wrote {
        // Everyone who misses the live stream pulls the file from this copy: a post
        // sent without it is a card that never loads.
        return not_sent(event_tx, &message_id, format!("Failed to save the file: {e}")).await;
    }

    let local_peer = local_peer_str.to_string();
    let timestamp = order_us / 1000;

    let ctx_type;
    let ctx_id;
    if let Some(ref sid) = server_id {
        ctx_type = "channel";
        ctx_id = format!("{}:{}", sid, channel_id.as_deref().unwrap_or(""));
    } else {
        ctx_type = "dm";
        ctx_id = peer_id.clone().unwrap_or_default();
    }

    let kept = persist_sent_file_row(
        db_path, db_passphrase,
        &file_id, &original_name, &final_ext, &final_mime,
        file_size, total_chunks, is_image, width, height,
        &message_id, ctx_type, &ctx_id, &local_peer, timestamp,
        vthumb.as_ref(), thumb.as_deref(), &sha256, &final_path,
    );
    if let Err(e) = kept {
        // An ask finds the copy by its row alone.
        let _ = crate::node::at_rest::remove(&final_path);
        return not_sent(event_tx, &message_id, format!("Failed to save the file: {e}")).await;
    }
    let (blob_ref, place_job) = keep_own_blob(
        sealed, blob_node.as_ref(), &file_id, &final_path, local_peer_str, device_peer_id,
        super::blob_send::Lane::Small, false, db_path, db_passphrase,
    )
    .unzip();

    if let Some(video) = &vthumb
        && let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase)
    {
        super::vault_ops::note_kept_video(&store, &file_id, &video.cid, db_path, db_passphrase);
    }

    // Emit FileCompleted on the sender side too, so the sender's UI reloads from the
    // DB and picks up the real width/height/videoThumb Rust wrote. Without it the
    // optimistic FileAttachment, built without dimensions, keeps the wrong size.
    // Receivers already get this via the stream-receive path.
    let _ = event_tx.send(NetworkEvent::FileCompleted {
        file_id: file_id.clone(),
        disk_path: final_path.to_string_lossy().to_string(),
    }).await;

    let signing_payload_text = if message_text.is_empty() {
        format!("[file:{}]", file_id)
    } else {
        message_text.clone()
    };

    // Sign using the canonical payload format, which must match
    // verify_message_signature on the receive path.
    let (hook_pin, msg_ext) = super::signed_ext::new_send_v4(&message_id);
    let blob_pin = blob_ref.as_ref().and_then(super::blob_ref::BlobRef::pin).or(hook_pin);
    let v4 = crate::storage::messages::RowV4::new(blob_pin.as_deref(), msg_ext.as_ref());
    let (sig, pk) = sign_file_message(
        &peer_id, &server_id, &channel_id, &local_peer, timestamp,
        &signing_payload_text, &message_id, &file_id, order_us, album.as_deref(), v4,
        bundle_keypair, pub_key_b64,
    );

    if let Some(peer_str) = peer_id {
        // DM path. The companion caption / "[file:...]" DM is a DirectMessage; a
        // sibling self-echo must carry `convo` = the recipient master so our other
        // device files it under the right thread. The text row is stored keyed by
        // that same recipient MASTER id.
        let kept = persist_sent_dm_row(
            db_path, db_passphrase, &local_peer, &peer_str, &signing_payload_text,
            timestamp, sig.as_deref(), pk.as_deref(), &message_id, &file_id, order_us,
            album.as_deref(), v4,
        );
        // As a text DM: one that is not kept never leaves, nor stays as a copy no message names.
        if let Err(e) = kept {
            hollow_log!("[HOLLOW-FILE] DM mid={message_id} not sent, it could not be kept: {e}");
            let _ = crate::node::at_rest::remove(&final_path);
            if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
                let _ = store.forget_file_bytes(&file_id);
            }
            return not_sent(event_tx, &message_id, super::message_ops::DM_NOT_KEPT.to_string()).await;
        }
        // Only now does the post bind, which the placer re-checks before its first byte.
        if let Some(job) = place_job {
            super::blob_send::enqueue(job);
            super::blob_place::queued(device_peer_id);
        }

        let msg = DmFileMsg {
            signing_payload_text: &signing_payload_text,
            timestamp,
            sig: &sig,
            pk: &pk,
            message_id: &message_id,
            file_id: &file_id,
            order_us,
            album: album.as_deref(),
            v4,
            blob: blob_ref.as_ref(),
            node_only: false,
            final_data: &final_data,
            original_name: &original_name,
            final_ext: &final_ext,
            final_mime: &final_mime,
            file_size,
            is_image,
            width,
            height,
            vthumb: &vthumb,
            thumb: &thumb,
            voice,
            message_text: &message_text,
            local_peer_str,
            sha256: &sha256,
            total_chunks,
            device_keypair,
            device_peer_id,
            rd: super::roster_reach::for_dm(
                local_peer_str,
                &super::resolver::resolve(&peer_str),
                |st| super::social::profile_audience_in(server_states, local_peer_str, &peer_str, st),
                db_path,
                db_passphrase,
            ),
        };
        send_dm_file_fanout(
            &peer_str, &msg, device_peer_id,
            olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
            webrtc_peers, pending_webrtc_sends, peer_auto_dl, db_path, db_passphrase,
        ).await;
    } else if let (Some(sid), Some(cid)) = (server_id, channel_id) {
        let extras = crate::node::crypto_handler::SignedExtras {
            mid: Some(&message_id),
            reply_to: None,
            file_id: Some(&file_id),
            order_us: Some(order_us),
            lp_digest: None,
            album: album.as_deref(),
            blob_pin: v4.blob_pin,
            ext: v4.ext,
        };
        let dev = super::post_proof::sign(device_keypair, &super::post_proof::Version {
            sid: &sid, cid: &cid, sender: &local_peer, ts: timestamp, edited_at: None, text: &signing_payload_text, x: &extras,
        });
        let meta_digest = super::post_proof::file_meta_digest(&file_id, &final_mime, is_image, width, height, thumb.as_deref());
        let meta_dev = super::post_proof::sign_change(device_keypair, &super::post_proof::Change {
            sid: &sid, cid: &cid, signer: &local_peer, mid: &message_id, at: timestamp,
            kind: super::post_proof::ChangeKind::FileMeta { digest: &meta_digest },
        });
        // Channel path — broadcast via MLS.
        send_channel_file(
            &sid, &cid, &signing_payload_text, timestamp, &sig, &pk, &dev, &meta_dev,
            &message_id, &file_id, order_us, album.as_deref(), v4, &final_data,
            &original_name, &final_ext, &final_mime, file_size, &sha256,
            is_image, width, height, &vthumb, &thumb, voice, use_vault_only, &local_peer, device_peer_id,
            event_tx, server_states, olm, crypto_store, mls,
            ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends,
            gossip_overlays, db_path, db_passphrase,
        ).await;
    }
    Ok(())
}

/// Whether a channel file is left to the vault: streamed to nobody, and kept whole by its
/// sender alone. Never a restricted channel's, which the vault refuses.
fn left_to_vault(server: &ServerState, channel_id: &str, is_image: bool) -> bool {
    server.members.len() >= 6 && !is_image && !server.channel_uses_subgroup(channel_id)
}

/// `message_id`'s files the vault takes that `us`, their sender, holds whole.
pub(crate) fn whole_copies(
    store: &crate::storage::MessageStore,
    server: &ServerState,
    channel_id: &str,
    message_id: &str,
    us: &str,
) -> Vec<crate::storage::StoredFile> {
    let mut cards = store.get_files_for_message(message_id).unwrap_or_default();
    cards.retain(|card| {
        card.disk_path.is_some()
            && left_to_vault(server, channel_id, card.is_image)
            && card.context_id == format!("{}:{channel_id}", server.server_id)
            && card.video_thumb.is_none()
            && !is_voice_note_exempt(card.size_bytes, &card.file_name, &card.file_ext, true)
            && super::resolver::same_identity(&card.sender_id, us)
    });
    cards
}

/// Keep our own sealed post's ref and its placement row (one transaction, before the DM row).
/// Returns the ref the fan-out attaches and the job to hand the placer once the DM row is in.
#[allow(clippy::too_many_arguments)]
fn keep_own_blob(
    sealed: Option<super::blob_send::SealedSend>,
    node: Option<&super::node_offer::NodeAddr>,
    file_id: &str,
    source: &std::path::Path,
    local_master: &str,
    device: &str,
    lane: super::blob_send::Lane,
    node_only: bool,
    db_path: &str,
    db_passphrase: &str,
) -> Option<(super::blob_ref::BlobRef, super::blob_send::PlaceJob)> {
    let (sealed, node) = (sealed?, node?);
    let r = super::blob_send::blob_ref_for(&sealed, node)?;
    let json = super::blob_ref::ref_json(&r)?;
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase).ok()?;
    let node_id = node.node_id()?;
    let kept = store.set_own_file_blob_job(&crate::storage::messages::NewPlacement {
        fid: file_id,
        json: &json,
        node_id: &node_id,
        idx: sealed.sealed.index.as_bytes(),
        device,
        lane: lane.as_str(),
        size: sealed.sealed.size,
        node_only,
        now_ms: super::types::now_ms(),
    });
    if !matches!(kept, Ok(true)) {
        hollow_log!("[HOLLOW-FILE] {file_id}: our blob ref was not kept; the post goes without one");
        return None;
    }
    drop(store);
    let s = sealed.sealed;
    let job = super::blob_send::PlaceJob {
        fid: file_id.to_owned(), node: node.clone(), id: s.id, index: s.index, key: s.key, prefix: s.prefix,
        size: s.size, source: source.to_path_buf(), local_master: local_master.to_owned(),
        device: device.to_owned(), db_path: db_path.to_owned(), db_passphrase: db_passphrase.to_owned(),
    };
    Some((r, job))
}

/// What a large send's re-entry names besides its sealed pass.
struct LargeFinish<'a> {
    peer_str: &'a str,
    message_id: &'a str,
    message_text: &'a str,
    original_name: &'a str,
    final_ext: &'a str,
    is_image: bool,
    width: Option<u32>,
    height: Option<u32>,
    thumb: &'a Option<String>,
    voice: bool,
    album: Option<&'a str>,
}

/// S7 W4, back on the loop after the pass: the route is judged once more from cached
/// state right before signing (F5: the floor, a block, the grant, the answer or our node
/// may have moved during a long pass). With no relay session, or our node silent, nobody can
/// judge it: the sealed pass waits for them ([`super::large_send::hold`]). Any answer but our
/// node refuses, removes the copy, and signs nothing. Otherwise the files row, ref and job land before the DM row (S5
/// order), and every device gets a metadata-only header; only ref targets get the ref.
#[allow(clippy::too_many_arguments)]
async fn finish_large_send(
    mut l: super::large_send::LargeSealed,
    s: LargeFinish<'_>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &HashMap<String, ServerState>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    device_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
    local_peer_str: &str,
    device_peer_id: &str,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
    db_path: &str,
    db_passphrase: &str,
) {
    let recipient = super::resolver::resolve(s.peer_str);
    // The row is the send: deleted (its card, its friend, a block), nothing is written.
    let judged = crate::storage::MessageStore::lease(db_path, db_passphrase).and_then(|store| {
        if store.large_send_pending(device_peer_id, s.message_id)?.is_none() {
            return Ok(None);
        }
        let f = super::blob_send::route_facts(&store, local_peer_str, device_peer_id, &recipient, true, l.size, None);
        let route = super::blob_send::send_route(&f);
        let unanswered = super::blob_send::unanswered(&store, local_peer_str, device_peer_id, &route.own);
        Ok(Some((route, super::node_offer::own_node(&store, local_peer_str), unanswered)))
    });
    let judged = match judged {
        Ok(None) => {
            hollow_log!("[HOLLOW-FILE] {}: the large send ended during its pass; nothing signed", s.message_id);
            l.take_copy().discard().await;
            let _ = event_tx.send(super::large_resume::over(s.message_id)).await;
            return;
        }
        // A database that cannot be read has not said the send is over.
        Err(_) | Ok(Some((_, _, true))) => {
            return super::large_send::hold(l, device_peer_id, s.message_id, local_peer_str, db_path, db_passphrase);
        }
        Ok(Some((route, node, false))) => (route, node),
    };
    // Held to the end: until the post is stored (or given up) no other pass may start.
    let _guard = l.take_guard();
    let copy = l.take_copy();
    let node = match judged {
        (route, Some(node)) if super::large_send::wants(&route) => node,
        (route, _) => {
            let code = if route.own.is_ok() && recipient != local_peer_str {
                super::large_send::ERR_ROUTE_CHANGED_FRIEND
            } else {
                super::large_send::ERR_ROUTE_CHANGED
            };
            hollow_log!("[HOLLOW-FILE] {}: the route changed during the large pass; nothing signed", l.file_id);
            copy.discard().await;
            super::large_resume::fail(device_peer_id, s.message_id, code, db_path, db_passphrase).await;
            return;
        }
    };
    let file_id = l.file_id.clone();
    let final_mime = file_transfer::mime_from_ext(s.final_ext);
    let timestamp = l.order_us / 1000;
    let row = persist_sent_file_row(
        db_path, db_passphrase, &file_id, s.original_name, s.final_ext, &final_mime, l.size, 0, s.is_image, s.width,
        s.height, s.message_id, "dm", s.peer_str, local_peer_str, timestamp, None, s.thumb.as_deref(), &l.sha256, &l.at_rest_path,
    );
    if let Err(e) = row {
        hollow_log!("[HOLLOW-FILE] {file_id}: the large file's row was not written ({e}); nothing signed");
        copy.discard().await;
        undo_large_rows(s.message_id, db_path, db_passphrase).await;
        super::large_resume::fail(device_peer_id, s.message_id, "Failed to store file", db_path, db_passphrase).await;
        return;
    }
    let Some((blob_ref, place_job)) = keep_own_blob(
        Some(l.sealed), Some(&node), &file_id, &l.at_rest_path, local_peer_str, device_peer_id,
        super::blob_send::Lane::Large, true, db_path, db_passphrase,
    ) else {
        copy.discard().await;
        undo_large_rows(s.message_id, db_path, db_passphrase).await;
        super::large_resume::fail(device_peer_id, s.message_id, super::large_send::ERR_ROUTE_CHANGED, db_path, db_passphrase).await;
        return;
    };
    // The copy takes its file id's name only now that its rows name it: until here a lost
    // re-entry or a crash leaves a temp the boot sweep takes, never an orphan under an id.
    let kept = tokio::task::spawn_blocking(move || copy.keep()).await.unwrap_or_else(|_| Err("Failed to store file".into()));
    if let Err(e) = kept {
        hollow_log!("[HOLLOW-FILE] {file_id}: the large copy could not take its name ({e}); nothing signed");
        undo_large_rows(s.message_id, db_path, db_passphrase).await;
        // The OS's own words never reach a toast.
        super::large_resume::fail(device_peer_id, s.message_id, "Failed to store file", db_path, db_passphrase).await;
        return;
    }
    let signing_payload_text = if s.message_text.is_empty() { format!("[file:{file_id}]") } else { s.message_text.to_owned() };
    let (_, msg_ext) = super::signed_ext::new_send_v4(s.message_id);
    let blob_pin = blob_ref.pin();
    let v4 = crate::storage::messages::RowV4::new(blob_pin.as_deref(), msg_ext.as_ref());
    let (sig, pk) = sign_file_message(
        &Some(s.peer_str.to_owned()), &None, &None, local_peer_str, timestamp, &signing_payload_text, s.message_id,
        &file_id, l.order_us, s.album, v4, bundle_keypair, pub_key_b64,
    );
    // The post and the end of its pending row are one commit: a crash before it prepares the
    // send again, a crash after it never does. A post that was not stored never leaves.
    let posted = crate::storage::MessageStore::lease(db_path, db_passphrase).and_then(|store| {
        store.large_send_post(device_peer_id, s.message_id, |store| {
            store.insert_dm(
                local_peer_str, s.peer_str, &signing_payload_text, true, timestamp, sig.as_deref(), pk.as_deref(),
                Some(s.message_id), None, Some(&file_id), Some(l.order_us), s.album, v4,
            )
        })
    });
    if !matches!(posted, Ok(true)) {
        hollow_log!("[HOLLOW-FILE] {file_id}: the large post was not stored ({posted:?}); nothing sent");
        undo_large_rows(s.message_id, db_path, db_passphrase).await;
        if posted.is_err() {
            super::large_resume::fail(device_peer_id, s.message_id, "Failed to store file", db_path, db_passphrase).await;
        } else {
            let _ = event_tx.send(super::large_resume::over(s.message_id)).await;
        }
        return;
    }
    let _ = event_tx
        .send(NetworkEvent::FileCompleted { file_id: file_id.clone(), disk_path: l.at_rest_path.to_string_lossy().to_string() })
        .await;
    super::blob_send::enqueue(place_job);
    super::blob_place::queued(device_peer_id);
    let msg = DmFileMsg {
        signing_payload_text: &signing_payload_text,
        timestamp,
        sig: &sig,
        pk: &pk,
        message_id: s.message_id,
        file_id: &file_id,
        order_us: l.order_us,
        album: s.album,
        v4,
        blob: Some(&blob_ref),
        node_only: true,
        final_data: &[],
        original_name: s.original_name,
        final_ext: s.final_ext,
        final_mime: &final_mime,
        file_size: l.size,
        is_image: s.is_image,
        width: s.width,
        height: s.height,
        vthumb: &None,
        thumb: s.thumb,
        voice: s.voice,
        message_text: s.message_text,
        local_peer_str,
        sha256: &l.sha256,
        total_chunks: 0,
        device_keypair,
        device_peer_id,
        rd: super::roster_reach::for_dm(
            local_peer_str,
            &recipient,
            |st| super::social::profile_audience_in(server_states, local_peer_str, s.peer_str, st),
            db_path,
            db_passphrase,
        ),
    };
    send_dm_file_fanout(
        s.peer_str, &msg, device_peer_id, olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        webrtc_peers, pending_webrtc_sends, peer_auto_dl, db_path, db_passphrase,
    )
    .await;
}

/// Take back what a large send wrote before its post, which never came.
async fn undo_large_rows(message_id: &str, db_path: &str, db_passphrase: &str) {
    let mid = message_id.to_owned();
    match super::large_resume::with_store(db_path, db_passphrase, move |s| s.drop_unposted_large(&mid)).await {
        Ok(copies) => super::large_resume::remove_copies(copies).await,
        Err(e) => hollow_log!("[HOLLOW-FILE] {message_id}: the rows of an unsent large file stay for the placer to drop: {e}"),
    }
}

/// Sign the file message with the canonical signing payload for its context (DM =
/// recipient, channel = "sid:cid"); no context means unsigned. The v2 signature
/// binds mid, file_id and order_us exactly as they ride the companion envelope
/// (file sends carry no reply_to and no link preview).
#[allow(clippy::too_many_arguments)]
fn sign_file_message(
    peer_id: &Option<String>,
    server_id: &Option<String>,
    channel_id: &Option<String>,
    local_peer: &str,
    timestamp: i64,
    signing_payload_text: &str,
    message_id: &str,
    file_id: &str,
    order_us: i64,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    pub_key_b64: &str,
) -> (Option<String>, Option<String>) {
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(message_id),
        reply_to: None,
        file_id: Some(file_id),
        order_us: Some(order_us),
        lp_digest: None,
        album,
        blob_pin: v4.blob_pin,
        ext: v4.ext,
    };
    if let Some(peer_str) = peer_id {
        // DM: context = recipient, sender = local
        crate::node::crypto_handler::sign_message_versioned(
            bundle_keypair, pub_key_b64, "dm", peer_str, local_peer,
            timestamp, &extras, signing_payload_text,
        )
    } else if let (Some(sid), Some(cid)) = (server_id, channel_id) {
        // Channel: context = server_id:channel_id, sender = local
        crate::node::crypto_handler::sign_message_versioned(
            bundle_keypair, pub_key_b64, "ch", &format!("{sid}:{cid}"), local_peer,
            timestamp, &extras, signing_payload_text,
        )
    } else {
        (None, None)
    }
}

/// Sync DB write for the sender's own file metadata row and its copy. Sync on purpose: the
/// store is never held across an .await (Connection is !Sync).
#[allow(clippy::too_many_arguments)]
fn persist_sent_file_row(
    db_path: &str,
    db_passphrase: &str,
    file_id: &str,
    original_name: &str,
    final_ext: &str,
    final_mime: &str,
    file_size: u64,
    total_chunks: u32,
    is_image: bool,
    width: Option<u32>,
    height: Option<u32>,
    message_id: &str,
    ctx_type: &str,
    ctx_id: &str,
    local_peer: &str,
    timestamp: i64,
    vthumb: Option<&VideoThumbRef>,
    thumb: Option<&str>,
    sha256: &str,
    final_path: &std::path::Path,
) -> Result<(), String> {
    let store = crate::storage::MessageStore::lease(db_path, db_passphrase)?;
    store.insert_file_metadata(
        file_id, original_name, final_ext, final_mime,
        file_size, total_chunks, is_image,
        width, height,
        Some(message_id), ctx_type, ctx_id,
        local_peer, true, timestamp,
        vthumb, thumb, Some(sha256),
    )?;
    store.mark_file_complete(file_id, &final_path.to_string_lossy())
}

/// Sync DB write for the sender's own DM text row (caption / "[file:...]").
#[allow(clippy::too_many_arguments)]
fn persist_sent_dm_row(
    db_path: &str,
    db_passphrase: &str,
    local_peer: &str,
    peer_str: &str,
    text: &str,
    timestamp: i64,
    sig: Option<&str>,
    pk: Option<&str>,
    message_id: &str,
    file_id: &str,
    order_us: i64,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
) -> Result<(), String> {
    crate::storage::MessageStore::lease(db_path, db_passphrase)?
        .insert_dm(
            local_peer, peer_str, text, true, timestamp,
            sig, pk, Some(message_id),
            None, Some(file_id), Some(order_us), album, v4,
        )
        .map(|_| ())
}

/// Immutable per-message data shared by every DM file fan-out target. Carries
/// NO node state and NO &mut borrows (see feedback_swarmcontext_borrow) — the
/// mutable state (olm, pending maps) is passed to each helper individually.
#[derive(Clone)]
struct DmFileMsg<'a> {
    signing_payload_text: &'a str,
    timestamp: i64,
    sig: &'a Option<String>,
    pk: &'a Option<String>,
    message_id: &'a str,
    file_id: &'a str,
    order_us: i64,
    album: Option<&'a str>,
    v4: crate::storage::messages::RowV4<'a>,
    /// Our blob ref: set per target from `blob_send::ref_targets`, else none.
    blob: Option<&'a super::blob_ref::BlobRef>,
    /// S7: the bytes reach devices only through our node: every header is metadata-only
    /// (no key, no inline bytes, no stream).
    node_only: bool,
    final_data: &'a [u8],
    original_name: &'a str,
    final_ext: &'a str,
    final_mime: &'a str,
    file_size: u64,
    is_image: bool,
    width: Option<u32>,
    height: Option<u32>,
    vthumb: &'a Option<VideoThumbRef>,
    /// Tiny base64 WebP blurred-placeholder thumbnail (issue #41 carry-over).
    thumb: &'a Option<String>,
    /// Recorded voice message — exempt from all auto-download gating.
    voice: bool,
    message_text: &'a str,
    local_peer_str: &'a str,
    /// Plaintext SHA-256 the file id commits to.
    sha256: &'a str,
    total_chunks: u32,
    // THIS device's identity — signs the Olm KeyRequest fired when a DM file
    // targets a device we have no session with (Fix B).
    device_keypair: &'a crate::identity::native_identity::NativeKeypair,
    device_peer_id: &'a str,
    rd: Option<super::types::RosterDigests>,
}

/// A DM file fan-out kept back while a stale roster is asked for (AR-29), owning what
/// [`DmFileMsg`] borrows.
pub(crate) struct HeldFileDm {
    peer_str: String,
    signing_payload_text: String,
    timestamp: i64,
    sig: Option<String>,
    pk: Option<String>,
    message_id: String,
    file_id: String,
    order_us: i64,
    album: Option<String>,
    blob_pin: Option<String>,
    msg_ext: Option<crate::node::signed_ext::SignedExt>,
    blob: Option<Box<super::blob_ref::BlobRef>>,
    node_only: bool,
    final_data: Vec<u8>,
    original_name: String,
    final_ext: String,
    final_mime: String,
    file_size: u64,
    is_image: bool,
    width: Option<u32>,
    height: Option<u32>,
    vthumb: Option<VideoThumbRef>,
    thumb: Option<String>,
    voice: bool,
    message_text: String,
    local_peer_str: String,
    sha256: String,
    total_chunks: u32,
    device_keypair: crate::identity::native_identity::NativeKeypair,
    device_peer_id: String,
    rd: Option<super::types::RosterDigests>,
}

impl HeldFileDm {
    fn keep(peer_str: &str, m: &DmFileMsg<'_>) -> Self {
        Self {
            peer_str: peer_str.to_string(),
            signing_payload_text: m.signing_payload_text.to_string(),
            timestamp: m.timestamp,
            sig: m.sig.clone(),
            pk: m.pk.clone(),
            message_id: m.message_id.to_string(),
            file_id: m.file_id.to_string(),
            order_us: m.order_us,
            album: m.album.map(str::to_string),
            blob_pin: m.v4.blob_pin.map(str::to_string),
            msg_ext: m.v4.ext.cloned(),
            blob: m.blob.cloned().map(Box::new),
            node_only: m.node_only,
            final_data: m.final_data.to_vec(),
            original_name: m.original_name.to_string(),
            final_ext: m.final_ext.to_string(),
            final_mime: m.final_mime.to_string(),
            file_size: m.file_size,
            is_image: m.is_image,
            width: m.width,
            height: m.height,
            vthumb: m.vthumb.clone(),
            thumb: m.thumb.clone(),
            voice: m.voice,
            message_text: m.message_text.to_string(),
            local_peer_str: m.local_peer_str.to_string(),
            sha256: m.sha256.to_string(),
            total_chunks: m.total_chunks,
            device_keypair: m.device_keypair.clone(),
            device_peer_id: m.device_peer_id.to_string(),
            rd: m.rd.clone(),
        }
    }

    fn msg(&self) -> DmFileMsg<'_> {
        DmFileMsg {
            signing_payload_text: &self.signing_payload_text,
            timestamp: self.timestamp,
            sig: &self.sig,
            pk: &self.pk,
            message_id: &self.message_id,
            file_id: &self.file_id,
            order_us: self.order_us,
            album: self.album.as_deref(),
            v4: crate::storage::messages::RowV4::new(self.blob_pin.as_deref(), self.msg_ext.as_ref()),
            blob: self.blob.as_deref(),
            node_only: self.node_only,
            final_data: &self.final_data,
            original_name: &self.original_name,
            final_ext: &self.final_ext,
            final_mime: &self.final_mime,
            file_size: self.file_size,
            is_image: self.is_image,
            width: self.width,
            height: self.height,
            vthumb: &self.vthumb,
            thumb: &self.thumb,
            voice: self.voice,
            message_text: &self.message_text,
            local_peer_str: &self.local_peer_str,
            sha256: &self.sha256,
            total_chunks: self.total_chunks,
            device_keypair: &self.device_keypair,
            device_peer_id: &self.device_peer_id,
            rd: self.rd.clone(),
        }
    }
}

/// Send a DM file the stale-roster hold kept back, judged against the roster as it is now.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn release_held_file(
    held: &HeldFileDm,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
    db_path: &str,
    db_passphrase: &str,
) {
    send_dm_file_fanout(
        &held.peer_str, &held.msg(), &held.device_peer_id,
        olm, crypto_store, event_tx, ws_cmd_tx, cmd_tx, ws_room_peers,
        webrtc_peers, pending_webrtc_sends, peer_auto_dl, db_path, db_passphrase,
    ).await;
}

/// How one device gets a DM file's bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DmBytes {
    /// A header with no key and no bytes (node-only, or the device declines).
    MetaOnly,
    /// Streamed live, under a fresh key.
    Stream,
    /// Inline in the relay-buffered header (small images to an offline device).
    OfflineImage,
    /// The buffered header alone; the bytes come by a later pull.
    OfflineMeta,
}

/// A node-only post (S7) never carries a key, inline bytes or a stream: its bytes come
/// only from our storage node.
pub(crate) fn dm_bytes_way(reachable: bool, node_only: bool, is_image: bool, declines: bool) -> DmBytes {
    if reachable && (node_only || declines) {
        DmBytes::MetaOnly
    } else if reachable {
        DmBytes::Stream
    } else if is_image && !node_only {
        DmBytes::OfflineImage
    } else {
        DmBytes::OfflineMeta
    }
}

/// Shared DM FileHeader builder — every DM header uses chunks=0 (streamed),
/// sid/cid=None, target=None; the varying fields (signature, AES material, inline
/// bytes) are parameterized per branch.
fn build_dm_file_header(
    msg: &DmFileMsg<'_>,
    sig: Option<String>,
    pk: Option<String>,
    aes_key: Option<String>,
    aes_nonce: Option<String>,
    inline_bytes: Option<String>,
) -> MessageEnvelope {
    MessageEnvelope::FileHeader {
        inner: Box::new(FileHeaderPayload { meta_dev: None,
            fid: msg.file_id.to_string(),
            name: msg.original_name.to_string(),
            ext: msg.final_ext.to_string(),
            mime: msg.final_mime.to_string(),
            size: msg.file_size,
            chunks: 0,
            img: msg.is_image,
            w: msg.width,
            h: msg.height,
            mid: Some(msg.message_id.to_string()),
            sid: None,
            cid: None,
            ts: msg.timestamp,
            sig,
            pk,
            aes_key,
            aes_nonce,
            target: None,
            vthumb: msg.vthumb.clone(),
            order_us: Some(msg.order_us),
            album: msg.album.map(str::to_owned),
            blob_pin: msg.v4.blob_pin.map(|p| Box::new(p.to_owned())),
            msg_ext: msg.v4.ext.map(|e| Box::new(e.clone())),
            inline_bytes,
            thumb: msg.thumb.clone(),
            voice: msg.voice,
            author: Some(msg.local_peer_str.to_string()),
            sha256: Some(msg.sha256.to_string()),
            blob: msg.blob.cloned().map(Box::new),
        }),
    }
}

/// ── Multi-device fan-out (Phase 6, Step 3) ──────────────────────
/// `peer_str` is the recipient's MASTER id. The companion DM caption, FileHeader
/// and (online) WebRTC stream all key on per-DEVICE Olm sessions and room
/// membership, so each of the recipient's devices AND our own siblings gets a
/// delivery. The DELICATE offline-image caption ratchet rule (send exactly once
/// via send_encrypted_text_to_peer, never send_encrypted_message) holds PER
/// DEVICE, since each device has its own Olm ratchet.
#[allow(clippy::too_many_arguments)]
async fn send_dm_file_fanout(
    peer_str: &str,
    msg: &DmFileMsg<'_>,
    device_peer_id: &str,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    cmd_tx: &mpsc::Sender<super::types::NodeCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
    db_path: &str,
    db_passphrase: &str,
) {
    let recipient_master = crate::node::resolver::resolve(peer_str);
    // Self-DM ("Saved messages"): local store + FileCompleted already
    // happened above; fan-out is siblings-only (no recipient push, no
    // bare-master fallback target).
    let self_dm = crate::node::resolver::same_identity(peer_str, msg.local_peer_str);
    let dm_room_f = crate::node::types::dm_room_code(msg.local_peer_str, &recipient_master);
    let file_targets = collect_dm_file_targets(
        peer_str, device_peer_id, &recipient_master, self_dm, &dm_room_f,
        msg.local_peer_str, ws_room_peers, olm,
    );
    if !self_dm
        && super::roster_reach::hold_for_stale_roster(
            ws_cmd_tx, cmd_tx, ws_room_peers, device_peer_id, &recipient_master, &file_targets, &dm_room_f,
            db_path, db_passphrase,
            || super::roster_reach::HeldDm::File(Box::new(HeldFileDm::keep(peer_str, msg))),
        ) == super::roster_reach::Gate::Held
    {
        return;
    }
    hollow_log!(
        "[HOLLOW-MULTIDEV] DM file fan-out for master {peer_str}: {} target device(s)",
        file_targets.len()
    );

    // Judged per target now, on the roster and the grant list as they are (a held send too).
    let ref_targets = match (msg.blob, crate::storage::MessageStore::lease(db_path, db_passphrase)) {
        (Some(_), Ok(store)) => super::blob_send::ref_targets(&store, msg.local_peer_str, &recipient_master, &file_targets),
        _ => Default::default(),
    };
    for target in &file_targets {
        let target_msg = DmFileMsg { blob: msg.blob.filter(|_| ref_targets.contains(target)), ..msg.clone() };
        send_dm_file_to_device(
            target, &recipient_master, &dm_room_f, &target_msg,
            olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers,
            webrtc_peers, pending_webrtc_sends, peer_auto_dl,
        ).await;
    }
}

/// Sender-side pre-negotiation: `true` when the target device ADVERTISED an
/// auto-download preference this push would violate, so stream nothing and send a
/// metadata-only header instead. Voice notes are never gated. No advert means push
/// as before, and the receiver's own gate still enforces.
fn receiver_pref_declines(peer_auto_dl: &HashMap<String, u32>, peer_str: &str, msg: &DmFileMsg<'_>) -> bool {
    if is_voice_note_exempt(msg.file_size, msg.original_name, msg.final_ext, msg.voice) {
        return false;
    }
    match peer_auto_dl.get(peer_str) {
        Some(mb) => *mb == 0 || msg.file_size > (*mb as u64) * 1024 * 1024,
        None => false,
    }
}

/// Compute the per-device target set for a DM file send: the persisted device list
/// UNION the devices currently in the DM room, because live presence is
/// authoritative and a stale list must not hide the connected device.
#[allow(clippy::too_many_arguments)]
fn collect_dm_file_targets(
    peer_str: &str,
    device_peer_id: &str,
    recipient_master: &str,
    self_dm: bool,
    dm_room_f: &str,
    local_peer_str: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    olm: &OlmManager,
) -> Vec<String> {
    // LIVENESS-FILTERED (mirrors message_ops::collect_target_devices): only target
    // stored devices CURRENTLY IN A ROOM. A dead ghost id has a stale session but is
    // in no room, so without this it takes the offline room-send path and fires a
    // spurious push and unread on a phantom device.
    let mut file_set: std::collections::HashSet<String> =
        crate::node::resolver::devices_for(recipient_master)
            .into_iter()
            .filter(|d| ws_room_for_peer(ws_room_peers, d).is_some())
            .collect();
    // Offline-but-real RECIPIENT devices: a real device that is offline but we hold
    // an Olm session with, so the offline image path buffers under it and pushes its
    // token. Recipient only, never our own siblings.
    if !self_dm {
        for d in crate::node::resolver::devices_for(recipient_master) {
            if ws_room_for_peer(ws_room_peers, &d).is_none() && olm.has_session(&d) {
                file_set.insert(d);
            }
        }
    }
    let own_master_f = crate::node::resolver::resolve(local_peer_str);
    for sib in crate::node::resolver::devices_for(&own_master_f) {
        if ws_room_for_peer(ws_room_peers, &sib).is_some() {
            file_set.insert(sib);
        }
    }
    insert_dm_room_live_members(&mut file_set, ws_room_peers, dm_room_f, recipient_master, &own_master_f);
    file_set.remove(device_peer_id);      // never send to ourselves
    file_set.remove(recipient_master);    // never the bare master
    file_set.remove(&own_master_f);
    let mut file_targets: Vec<String> = file_set.into_iter().collect();
    if file_targets.is_empty() && !self_dm {
        // Single-device recipient with no live device → master id as-is.
        file_targets.push(peer_str.to_string());
    }
    file_targets
}

/// Union in the live DM-room members that belong to either side of the
/// conversation (recipient's devices or our own siblings).
fn insert_dm_room_live_members(
    file_set: &mut std::collections::HashSet<String>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    dm_room_f: &str,
    recipient_master: &str,
    own_master_f: &str,
) {
    if let Some(peers) = ws_room_peers.get(dm_room_f) {
        for p in peers {
            let m = crate::node::resolver::resolve(p);
            if m == recipient_master || m == own_master_f {
                file_set.insert(p.clone());
            }
        }
    }
}

/// Deliver one DM file send to a single target DEVICE: the companion caption DM,
/// the FileHeader and the encrypted bytes, branching on live stream, offline image
/// (inline 0x08), offline file (metadata-only card) and no-Olm-session.
#[allow(clippy::too_many_arguments)]
async fn send_dm_file_to_device(
    peer_str: &str,
    recipient_master: &str,
    dm_room_f: &str,
    msg: &DmFileMsg<'_>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    peer_auto_dl: &HashMap<String, u32>,
) {
    // Per-device companion DM envelope: a sibling self-echo carries `convo`
    // (recipient master) so it files under the right thread; the recipient's
    // own devices get the plain envelope (convo=None).
    let is_sibling_target = crate::node::resolver::same_identity(peer_str, msg.local_peer_str);
    let envelope = MessageEnvelope::DirectMessage {
        inner: Box::new(DirectMessagePayload {
            text: msg.signing_payload_text.to_string(),
            ts: msg.timestamp,
            sig: msg.sig.clone(),
            pk: msg.pk.clone(),
            mid: Some(msg.message_id.to_string()),
            reply_to: None,
            file_id: Some(msg.file_id.to_string()),
            link_preview: None,
            convo: if is_sibling_target { Some(recipient_master.to_string()) } else { None },
            order_us: Some(msg.order_us),
            album: msg.album.map(str::to_owned),
            rd: msg.rd.clone(),
            blob_pin: msg.v4.blob_pin.map(|p| Box::new(p.to_owned())),
            msg_ext: msg.v4.ext.map(|e| Box::new(e.clone())),
        }),
    };
    let envelope_json = serde_json::to_string(&envelope)
        .unwrap_or_else(|_| msg.signing_payload_text.to_string());
    if olm.has_session(peer_str) {
        // EXACT-device reachability, not identity-wide: in a fan-out one device may
        // be online while a sibling is offline.
        let reachable = ws_room_for_peer(ws_room_peers, peer_str).is_some();

        // `send_encrypted_message` encrypts BEFORE it checks reachability and
        // DISCARDS the ciphertext for a peer in no room, so for an OFFLINE IMAGE the
        // caption would never arrive. The skipped ratchet step costs the receiver
        // nothing else: Olm steps over a gap, and only a key already used or
        // discarded is missing. So when offline-and-image the caption is sent exactly
        // once inside send_offline_dm_image, AFTER the inlined FileHeader.
        if reachable {
            send_encrypted_message(
                olm, crypto_store,
                peer_str, &envelope_json, event_tx,
                ws_cmd_tx, ws_room_peers,
            ).await;
        } else if !msg.is_image {
            // OFFLINE non-image: target the MASTER-pair DM room directly (0x04, text
            // cap) so the relay's offline buffer holds the caption.
            // `send_encrypted_message` would encrypt and then DISCARD for a peer in
            // no known room: a wasted ratchet slot and nothing buffered.
            crate::node::crypto_handler::send_encrypted_text_to_peer(
                olm, crypto_store,
                peer_str, dm_room_f.to_string(), &envelope_json, event_tx,
                ws_cmd_tx,
            ).await;
        }

        // Only send file data if peer is reachable right now.
        // If offline, the file_id is in the message — sync will request it later.
        let bytes_way = dm_bytes_way(reachable, msg.node_only, msg.is_image, receiver_pref_declines(peer_auto_dl, peer_str, msg));
        if bytes_way == DmBytes::MetaOnly {
            // Sender-side pre-negotiation: this device ADVERTISED a threshold this
            // push would violate, so its gate would decline the header and discard
            // every byte. The metadata-only header renders the card with a manual
            // Download button, and the explicit FileRequest pull still works.
            hollow_log!(
                "[HOLLOW-FILE] Metadata-only header for {} ({} bytes) to {peer_str}, no bytes",
                msg.file_id, msg.file_size
            );
            let header = build_dm_file_header(
                msg, msg.sig.clone(), msg.pk.clone(),
                None, None, None,
            );
            let header_json = serde_json::to_string(&header).unwrap_or_default();
            send_encrypted_message(
                olm, crypto_store,
                peer_str, &header_json, event_tx,
                ws_cmd_tx, ws_room_peers,
            ).await;
        } else if bytes_way == DmBytes::Stream {
            stream_dm_file_live(
                peer_str, msg, olm, crypto_store, event_tx,
                ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends,
            ).await;
        } else if bytes_way == DmBytes::OfflineImage {
            if receiver_pref_declines(peer_auto_dl, peer_str, msg) {
                // Pre-negotiation, offline-image variant: the device advertised a
                // gating threshold before it went offline, so do not inline bytes
                // into a relay buffer it would only discard. The companion envelope
                // is buffered FIRST (a metadata-only header creates no message row),
                // then the card; both rides go through send_encrypted_text_to_peer,
                // so the Olm ratchet has no gap.
                hollow_log!(
                    "[HOLLOW-FILE] Receiver pref gates offline image {} for {peer_str} — buffering metadata-only card",
                    msg.file_id
                );
                crate::node::crypto_handler::send_encrypted_text_to_peer(
                    olm, crypto_store,
                    peer_str, dm_room_f.to_string(), &envelope_json, event_tx,
                    ws_cmd_tx,
                ).await;
                send_offline_dm_file_meta(
                    peer_str, dm_room_f, msg,
                    olm, crypto_store, event_tx, ws_cmd_tx,
                ).await;
            } else {
                send_offline_dm_image(
                    peer_str, dm_room_f, &envelope_json, msg,
                    olm, crypto_store, event_tx, ws_cmd_tx,
                ).await;
            }
        } else {
            send_offline_dm_file_meta(
                peer_str, dm_room_f, msg,
                olm, crypto_store, event_tx, ws_cmd_tx,
            ).await;
        }
    } else if ws_room_for_peer(ws_room_peers, peer_str).is_some() {
        // No Olm session with this device yet. The text-DM path queues and
        // KeyRequests here, but a FILE cannot ride the pending-envelope queue, so
        // kick off the session and let the normal heal paths deliver the content
        // later. Without this the target device got NOTHING, no queue and no key
        // exchange, until unrelated traffic happened to establish the session.
        hollow_log!("[HOLLOW-FILE] No session for DM file target {peer_str} — sending KeyRequest");
        send_message_to_peer(
            ws_cmd_tx, ws_room_peers,
            peer_str,
            crate::node::crypto_handler::signed_key_request(
                msg.device_keypair, msg.device_peer_id, peer_str,
            ),
        );
    }

    hollow_log!("[HOLLOW-FILE] Sent {} chunks for {} to DM {peer_str}", msg.total_chunks, msg.file_id);
}

/// Live DM branch: AES-encrypt to a per-device temp, Olm-send the FileHeader
/// (carries the AES key — tiny, secure), then stream the ciphertext via
/// WebRTC data channel or WS relay.
#[allow(clippy::too_many_arguments)]
async fn stream_dm_file_live(
    peer_str: &str,
    msg: &DmFileMsg<'_>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
) {
    let encrypted = crate::vault::pipeline::aes_encrypt(msg.final_data);
    if let Ok(enc) = encrypted {
        // Per-device temp file: sibling devices may stream the same
        // file_id concurrently, so the ciphertext temp must not collide.
        let temp_path = file_transfer::files_dir().join(format!(".stream_send_{}_{peer_str}.tmp", msg.file_id));
        if let Ok(()) = tokio::fs::write(&temp_path, &enc.ciphertext).await {
            let header = build_dm_file_header(
                msg, None, None,
                Some(hex::encode(enc.key)), Some(hex::encode(enc.nonce)),
                None,
            );
            let header_json = serde_json::to_string(&header).unwrap_or_default();
            send_encrypted_message(
                olm, crypto_store,
                peer_str, &header_json, event_tx,
                ws_cmd_tx, ws_room_peers,
            ).await;

            stream_to_peer(
                ws_cmd_tx, msg.device_peer_id, ws_room_peers,
                webrtc_peers, pending_webrtc_sends, event_tx,
                peer_str, &ws_stream_transfer::StreamKind::File,
                &file_stream_id(msg.file_id, msg.device_peer_id, peer_str),
                &temp_path, enc.ciphertext.len() as u64, ws_stream_transfer::RelayRank::Own, None,
            ).await;
            hollow_log!("[HOLLOW-FILE] Streaming {} ({} bytes) to DM {peer_str}", msg.file_id, enc.ciphertext.len());
            let _ = tokio::fs::remove_file(&temp_path).await;
        }
    }
}

/// Peer is OFFLINE and this is an image: inline the AES-encrypted bytes INTO the
/// FileHeader and send via SendDirectImage (0x08), so the relay buffers it under
/// the per-peer image cap and the FCM fetch node renders a real preview with no
/// live stream. Larger non-image files still fall back to request-on-open.
#[allow(clippy::too_many_arguments)]
async fn send_offline_dm_image(
    peer_str: &str,
    dm_room_f: &str,
    envelope_json: &str,
    msg: &DmFileMsg<'_>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) {
    if let Ok(enc) = crate::vault::pipeline::aes_encrypt(msg.final_data) {
        // Carry the signature on the offline-image FileHeader. For a CAPTIONLESS
        // image this is the ONLY transmitted signature, signed over the same
        // "[file:...]" text the fetch node stores, so the row verifies instead of
        // showing "Unsigned". A CAPTIONED image's caption DM carries its own and
        // overwrites this.
        let header = build_dm_file_header(
            msg, msg.sig.clone(), msg.pk.clone(),
            Some(hex::encode(enc.key)), Some(hex::encode(enc.nonce)),
            Some(
                base64::engine::general_purpose::STANDARD
                    .encode(&enc.ciphertext),
            ),
        );
        let header_json = serde_json::to_string(&header).unwrap_or_default();
        // Target the MASTER-pair DM room directly (computed once by the fan-out):
        // the offline peer is in no known room, so a lookup would drop the message,
        // and `dm_room_code` must NOT be recomputed from the per-device `peer_str`,
        // which would key the room on the device rather than the identity.
        crate::node::crypto_handler::send_encrypted_image_to_peer(
            olm, crypto_store,
            peer_str, dm_room_f.to_string(), &header_json, event_tx,
            ws_cmd_tx,
        ).await;
        hollow_log!("[HOLLOW-FILE] Inlined offline image {} ({} enc bytes) to DM {peer_str}", msg.file_id, enc.ciphertext.len());

        // If this image has a CAPTION, send it now, exactly once and AFTER the
        // FileHeader, straight to the DM room. Its normal send was skipped in
        // send_dm_file_to_device to avoid a wasted Olm encryption that would corrupt
        // the ratchet. It shares the FileHeader's message_id, so the fetch node
        // merges them and the offline peer sees the captioned image.
        if !msg.message_text.is_empty() {
            crate::node::crypto_handler::send_encrypted_text_to_peer(
                olm, crypto_store,
                peer_str, dm_room_f.to_string(), envelope_json, event_tx,
                ws_cmd_tx,
            ).await;
            hollow_log!("[HOLLOW-FILE] Buffered offline image caption for DM {peer_str}");
        }
    }
}

/// OFFLINE non-image file: send a METADATA-ONLY FileHeader to the DM room (0x04,
/// text cap) so the relay's offline buffer carries the file card, never the bytes.
/// No aes_key/nonce means the receiver inserts metadata without registering a
/// pending stream and fetches the bytes via the normal request-on-open path.
async fn send_offline_dm_file_meta(
    peer_str: &str,
    dm_room_f: &str,
    msg: &DmFileMsg<'_>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
) {
    // Carry the signature so a captionless file row verifies instead of
    // showing "Unsigned" (mirrors the offline-image header).
    let header = build_dm_file_header(
        msg, msg.sig.clone(), msg.pk.clone(),
        None, None, None,
    );
    let header_json = serde_json::to_string(&header).unwrap_or_default();
    crate::node::crypto_handler::send_encrypted_text_to_peer(
        olm, crypto_store,
        peer_str, dm_room_f.to_string(), &header_json, event_tx,
        ws_cmd_tx,
    ).await;
    hollow_log!("[HOLLOW-FILE] Buffered metadata-only FileHeader {} for offline DM {peer_str}", msg.file_id);
}

/// Sync DB write for the sender's own channel text row (caption / "[file:...]").
#[allow(clippy::too_many_arguments)]
fn persist_sent_channel_row(
    db_path: &str,
    db_passphrase: &str,
    sid: &str,
    cid: &str,
    local_peer: &str,
    text: &str,
    timestamp: i64,
    sig: Option<&str>,
    pk: Option<&str>,
    message_id: &str,
    file_id: &str,
    order_us: i64,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    dev: Option<&crate::crdt::operations::DevProof>,
) {
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        let kept = store.in_one_write(|| {
            let stored = store.insert_channel_message(
                sid, cid, local_peer, text, true, timestamp,
                sig, pk, Some(message_id),
                None, Some(file_id), Some(order_us), album, v4,
            )?;
            if let (1, Some(dev)) = (stored, dev) {
                store.set_channel_post_proof(message_id, dev)?;
            }
            Ok(())
        });
        if let Err(e) = kept {
            hollow_log!("[HOLLOW-FILE] Our post mid={message_id} was not kept here, a member's copy brings it back: {e}");
        }
    }
}

/// Channel file send: persist the caption row, MLS-broadcast the text message and
/// FileHeader over the channel topic, then distribute the encrypted bytes (share
/// skip, vault shards, gossip tree, or small-server full replication).
#[allow(clippy::too_many_arguments)]
async fn send_channel_file(
    sid: &str,
    cid: &str,
    signing_payload_text: &str,
    timestamp: i64,
    sig: &Option<String>,
    pk: &Option<String>,
    dev: &Option<Box<crate::crdt::operations::DevProof>>,
    meta_dev: &Option<Box<crate::crdt::operations::DevProof>>,
    message_id: &str,
    file_id: &str,
    order_us: i64,
    album: Option<&str>,
    v4: crate::storage::messages::RowV4<'_>,
    final_data: &[u8],
    original_name: &str,
    final_ext: &str,
    final_mime: &str,
    file_size: u64,
    sha256: &str,
    is_image: bool,
    width: Option<u32>,
    height: Option<u32>,
    vthumb: &Option<VideoThumbRef>,
    thumb: &Option<String>,
    voice: bool,
    // `finish_send_file`'s decision; the copy it keeps depends on the same one.
    use_vault_only: bool,
    local_peer: &str,
    device_peer_id: &str,
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_states: &HashMap<String, ServerState>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    mls: &mut Option<MlsManager>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    gossip_overlays: &mut HashMap<String, gossip::GossipOverlay>,
    db_path: &str,
    db_passphrase: &str,
) {
    let envelope = MessageEnvelope::ChannelMessage {
        inner: Box::new(ChannelMessagePayload {
            sid: sid.to_string(),
            cid: cid.to_string(),
            text: signing_payload_text.to_string(),
            ts: timestamp,
            sig: sig.clone(),
            pk: pk.clone(),
            mid: Some(message_id.to_string()),
            reply_to: None,
            file_id: Some(file_id.to_string()),
            link_preview: None,
            order_us: Some(order_us),
            album: album.map(str::to_owned),
            dev: dev.clone(),
            blob_pin: v4.blob_pin.map(|p| Box::new(p.to_owned())),
            msg_ext: v4.ext.map(|e| Box::new(e.clone())),
        }),
    };

    persist_sent_channel_row(
        db_path, db_passphrase, sid, cid, local_peer, signing_payload_text,
        timestamp, sig.as_deref(), pk.as_deref(), message_id, file_id, order_us, album, v4, dev.as_deref(),
    );
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        let digest = super::post_proof::file_meta_digest(file_id, final_mime, is_image, width, height, thumb.as_deref());
        keep_meta_proof(&store, file_id, &digest, meta_dev.as_deref());
    }

    // Send the TEXT MESSAGE via the MLS TOPIC broadcast, the SAME path normal
    // channel text takes. Targeted per-member direct sends silently skipped every
    // OFFLINE member and never entered the relay's per-channel offline ring, so
    // catch-up replayed the FileHeader with no message row to hang it on and the
    // chat showed NOTHING. Restricted channels encrypt under the subgroup.
    broadcast_channel_caption_mls(mls, server_states, ws_cmd_tx, crypto_store, sid, cid, &envelope);

    let Some((aes_key_hex, aes_nonce_hex, temp_path, ct_size)) =
        prepare_channel_file_ciphertext(use_vault_only, final_data, file_id).await
    else {
        return;
    };

    let header = MessageEnvelope::FileHeader {
        inner: Box::new(FileHeaderPayload {
            fid: file_id.to_string(),
            name: original_name.to_string(),
            ext: final_ext.to_string(),
            mime: final_mime.to_string(),
            size: file_size,
            chunks: 0,
            img: is_image,
            w: width,
            h: height,
            mid: Some(message_id.to_string()),
            sid: Some(sid.to_string()),
            cid: Some(cid.to_string()),
            ts: timestamp,
            sig: None,
            pk: None,
            aes_key: Some(aes_key_hex),
            aes_nonce: Some(aes_nonce_hex),
            target: None,
            vthumb: vthumb.clone(),
            order_us: Some(order_us),
            album: album.map(str::to_owned),
            inline_bytes: None,
            thumb: thumb.clone(),
            voice,
            author: Some(local_peer.to_string()),
            sha256: Some(sha256.to_string()),
            meta_dev: meta_dev.clone(),
            blob_pin: None,
            msg_ext: None,
            // Phase 1 seals no channel post into a blob.
            blob: None,
        }),
    };
    let header_json = serde_json::to_string(&header).unwrap_or_default();

    if let Some(state) = server_states.get(sid) {
        broadcast_channel_file_header(
            state, mls, olm, crypto_store, ws_cmd_tx, ws_room_peers, event_tx,
            sid, cid, &header, &header_json, local_peer,
        ).await;

        if use_vault_only {
            hollow_log!("[HOLLOW-FILE] Vault-only channel file {file_id}: no full-file streaming (vault shards, or the sender's copy of a voice note)");
        } else if gossip_overlays.contains_key(sid) {
            // Members of a server this size pull the bytes from whoever holds them.
            let _ = tokio::fs::remove_file(&temp_path).await;
        } else {
            replicate_channel_file_full(
                state, ws_cmd_tx, ws_room_peers, webrtc_peers,
                pending_webrtc_sends, event_tx, local_peer, device_peer_id, cid, file_id,
                &temp_path, ct_size,
            ).await;
        }
    }

    hollow_log!("[HOLLOW-FILE] Streamed {file_id} to channel {cid}");
}

/// MLS topic broadcast for the channel caption/text message; subgroup-aware,
/// mirroring message_ops' channel text sends.
fn broadcast_channel_caption_mls(
    mls: &mut Option<MlsManager>,
    server_states: &HashMap<String, ServerState>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    crypto_store: &CryptoStore,
    sid: &str,
    cid: &str,
    envelope: &MessageEnvelope,
) {
    if let Some(mls_mgr) = mls {
        let server = server_states.get(sid);
        let use_subgroup = server.is_some_and(|s| s.channel_uses_subgroup(cid));
        let ring = server.map_or_else(|| cid.to_string(), |s| super::ring_auth::topic(s, cid));
        let group_key = if use_subgroup {
            crate::crypto::subgroup_id(sid, cid)
        } else {
            sid.to_string()
        };
        if mls_mgr.has_group(&group_key)
            && let Err(e) = send_mls_broadcast_topic(mls_mgr, ws_cmd_tx, sid, cid, &ring, use_subgroup, envelope, crypto_store, server)
        {
            hollow_log!("[HOLLOW-MLS] Channel file message broadcast failed: {e}");
        }
    }
}

/// AES material and sender-side ciphertext temp for a channel file send. Vault-only
/// mode generates key and nonce WITHOUT encrypting. None after logging when AES
/// setup fails, and the caller aborts.
async fn prepare_channel_file_ciphertext(
    use_vault_only: bool,
    final_data: &[u8],
    file_id: &str,
) -> Option<(String, String, PathBuf, u64)> {
    if use_vault_only {
        match crate::vault::pipeline::aes_generate_key_nonce() {
            Ok((key, nonce)) => {
                let temp_path = file_transfer::files_dir().join(format!(".stream_send_{file_id}.tmp"));
                Some((hex::encode(key), hex::encode(nonce), temp_path, 0u64))
            }
            Err(e) => {
                hollow_log!("[HOLLOW-FILE] AES key generation failed: {e}");
                None
            }
        }
    } else {
        match crate::vault::pipeline::aes_encrypt(final_data) {
            Ok(enc) => {
                let key_hex = hex::encode(enc.key);
                let nonce_hex = hex::encode(enc.nonce);
                let temp_path = file_transfer::files_dir().join(format!(".stream_send_{file_id}.tmp"));
                let _ = tokio::fs::write(&temp_path, &enc.ciphertext).await;
                let ct_size = enc.ciphertext.len() as u64;
                Some((key_hex, nonce_hex, temp_path, ct_size))
            }
            Err(e) => {
                hollow_log!("[HOLLOW-FILE] AES encryption failed: {e}");
                None
            }
        }
    }
}

/// Broadcast the channel FileHeader via MLS over the CHANNEL TOPIC (0x07), like the
/// channel text path: subgroup-aware, and the relay tees topic frames into the
/// per-channel offline ring, which a 0x03 room broadcast never reached, so buffered
/// channel files used to render a caption with no file card.
#[allow(clippy::too_many_arguments)]
async fn broadcast_channel_file_header(
    state: &ServerState,
    mls: &mut Option<MlsManager>,
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    sid: &str,
    cid: &str,
    header: &MessageEnvelope,
    header_json: &str,
    local_peer: &str,
) {
    let use_subgroup = state.channel_uses_subgroup(cid);
    let group_key = if use_subgroup {
        crate::crypto::subgroup_id(sid, cid)
    } else {
        sid.to_string()
    };
    let mls_ok = mls.as_ref().is_some_and(|m| m.has_group(&group_key));
    if mls_ok
        && let Err(e) = send_mls_broadcast_topic(
            mls.as_mut().unwrap(), ws_cmd_tx, sid, cid, &super::ring_auth::topic(state, cid), use_subgroup, header, crypto_store, Some(state),
        )
    {
        hollow_log!("[HOLLOW-MLS] FileHeader broadcast failed: {e}");
    }
    // PLUS the Olm copy to exactly the online member devices with no leaf in the
    // group we just encrypted under. Measuring OUR OWN encrypt says nothing about
    // whether a member can decrypt: one with no leaf, a just-admitted parked joiner,
    // saw the caption with no file card at all, forever. A fully formed group costs
    // zero extra frames, because the leaf-less set is then empty.
    //
    // `group_key` is the SUBGROUP id for a restricted channel, so leaf-less is
    // measured against the group that actually carried the header; a member who does
    // not qualify is not leaf-less, they must never receive it, hence the filter.
    let leafless = if use_subgroup {
        super::crypto_handler::leafless_member_devices_where(
            mls, &group_key, state, ws_room_peers, local_peer,
            |master| state.can_see_channel(master, cid),
        )
    } else {
        super::crypto_handler::leafless_member_devices(
            mls, &group_key, state, ws_room_peers, local_peer,
        )
    };
    if !leafless.is_empty() {
        olm_fallback_channel_file_header(
            olm, crypto_store, ws_cmd_tx, ws_room_peers, event_tx,
            header_json, &leafless,
        ).await;
    }
}

/// Olm copy of the FileHeader to the given ONLINE DEVICE ids (the leaf-less
/// member devices computed by the caller).
#[allow(clippy::too_many_arguments)]
async fn olm_fallback_channel_file_header(
    olm: &mut OlmManager,
    crypto_store: &CryptoStore,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    header_json: &str,
    devices: &[String],
) {
    for dev in devices {
        if olm.has_session(dev) {
            send_encrypted_message(
                olm, crypto_store,
                dev, header_json, event_tx,
                ws_cmd_tx, ws_room_peers,
            ).await;
        }
    }
}

/// Small server (<6 members, no gossip overlay): full replication to each ONLINE
/// DEVICE of each member, each under its own stream id, then delete the ciphertext
/// temp: every relay stream has read it, and a data-channel send streams from a copy
/// of its own.
#[allow(clippy::too_many_arguments)]
async fn replicate_channel_file_full(
    state: &ServerState,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    event_tx: &mpsc::Sender<NetworkEvent>,
    local_peer: &str,
    device_peer_id: &str,
    cid: &str,
    file_id: &str,
    temp_path: &std::path::Path,
    ct_size: u64,
) {
    for member_peer_str in state.members.keys() {
        if super::resolver::same_identity(member_peer_str, local_peer) { continue; }
        // A restricted channel's bytes go only to members who can SEE it. Full
        // replication used to push the ciphertext at every member device with no
        // visibility check at all, so a plain Member ended up holding an Admin-only
        // channel's file. Membership is not entitlement here; the channel ladder is.
        if !super::crypto_handler::channel_readable_by(state, member_peer_str, cid) { continue; }
        for dev in super::crypto_handler::online_devices_for(ws_room_peers, member_peer_str) {
            stream_to_peer(
                ws_cmd_tx, device_peer_id, ws_room_peers,
                webrtc_peers, pending_webrtc_sends, event_tx,
                &dev, &ws_stream_transfer::StreamKind::File,
                &file_stream_id(file_id, device_peer_id, &dev), temp_path, ct_size,
                ws_stream_transfer::RelayRank::Own, None,
            ).await;
        }
    }
    let _ = tokio::fs::remove_file(temp_path).await;
}

/// One holder at a time: a storage-node fill stops for a file whose bytes a peer is sending
/// us over the relay, since a holder may answer long after the ask moved on to the node. Its
/// header alone stops nothing: the bytes may never come.
pub(crate) fn fills_give_way(
    pending_ws_transfers: &HashMap<String, ws_stream_transfer::WsTransferState>,
    pending_file_streams: &HashMap<String, PendingFileStream>,
    us: &str,
) {
    if pending_ws_transfers.is_empty() {
        return;
    }
    for (fid, p) in pending_file_streams {
        let arriving = pending_ws_transfers
            .get(&file_stream_id(fid, &p.sender, us))
            .is_some_and(|s| s.sender == p.sender && s.last_frame_at.elapsed() < ws_stream_transfer::STREAM_TAKEOVER_IDLE);
        if arriving {
            super::blob_fill::give_way(us, fid);
        }
    }
}

/// The files whose header `device` sent before it came back at `back` and whose bytes have
/// not begun. One asked for or answered since is on its way: a second ask would have the
/// whole of it sent twice.
fn headers_left_without_bytes<T>(
    pending_file_streams: &HashMap<String, PendingFileStream>,
    streams: &HashMap<String, T>,
    device: &str,
    back: std::time::Instant,
    us: &str,
) -> Vec<String> {
    pending_file_streams
        .iter()
        .filter(|(fid, p)| p.sender == device && p.since < back && !streams.contains_key(&file_stream_id(fid, device, us)))
        .map(|(fid, _)| fid.clone())
        .collect()
}

/// File streams that can no longer finish (no frame since their sender came back from
/// a gap in its session, or quiet past its stall cutoff): the partial bytes go and each
/// file is asked for again, as a Download press would, so it completes once a holder
/// answers, its storage node before any peer. With `returned` (a device and when it came
/// back), so is every file in
/// [`headers_left_without_bytes`], unless they ride its live data channel. Only a file still
/// wanted is asked for: one somebody asked for, or a push the auto-download gate let in
/// ("Stop waiting" and a declined push stay so), and only [`FILE_STREAM_REASKS`] times.
/// A file we hold no row for, hold whole or have no more use for ([`reask_refused`]) is
/// left alone, and so is one a storage node is filling.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn reask_dead_file_streams(
    dead: impl Fn(&ws_stream_transfer::WsTransferState) -> bool,
    returned: Option<(&str, std::time::Instant)>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_ws_transfers: &mut HashMap<String, ws_stream_transfer::WsTransferState>,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &tokio::sync::mpsc::Sender<crate::node::NetworkEvent>,
    pending_file_asks: &mut HashMap<String, super::file_asks::PendingFileAsk>,
    requested_file_receipts: &mut super::file_asks::FileReceipts,
    declined_file_ids: &mut DeclinedFiles,
    local_peer: &str,
    device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
    cmd_tx: &tokio::sync::mpsc::Sender<crate::node::NodeCommand>,
) {
    let dropped = ws_stream_transfer::drop_file_streams(pending_ws_transfers, dead);
    let mut again: Vec<(String, String)> = Vec::new();
    if let Some((device, back)) = returned.filter(|(d, _)| !webrtc_peers.contains(*d)) {
        let left = headers_left_without_bytes(pending_file_streams, pending_ws_transfers, device, back, device_peer_id);
        again.extend(left.into_iter().map(|fid| (fid, device.to_string())));
    }
    for (id, from) in dropped {
        let Some(fid) = stream_file_label(
            &id, &from, device_peer_id, pending_file_streams, pending_file_asks,
        ) else {
            continue;
        };
        if !again.iter().any(|(f, _)| *f == fid) {
            again.push((fid, from));
        }
    }
    ask_cut_files(
        again, pending_file_streams, ws_cmd_tx, ws_room_peers, server_states, event_tx, pending_file_asks,
        requested_file_receipts, declined_file_ids, local_peer, device_peer_id, db_path, db_passphrase, cmd_tx,
    )
    .await;
}

/// Tells the card of `fid` that the bytes under way are gone and nothing asks for them
/// again: it offers the file anew instead of waiting for ever. Not while a storage node
/// fills the file on this device (`us`): the card shows that.
pub(crate) async fn tell_cut(event_tx: &mpsc::Sender<NetworkEvent>, us: &str, fid: &str) {
    if super::blob_fill::fills(us, fid) {
        return;
    }
    hollow_log!("[HOLLOW-FILE] {fid} was cut and is not asked for again");
    let _ = event_tx.send(NetworkEvent::FileAvailability { file_id: fid.to_string(), state: "cut".to_string(), peer_id: String::new() }).await;
}

/// Asks once more for the files of `again`, each as (file, the device it was coming from),
/// where the rules of [`reask_dead_file_streams`] let us; the card of any other is told.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn ask_cut_files(
    mut again: Vec<(String, String)>,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &tokio::sync::mpsc::Sender<crate::node::NetworkEvent>,
    pending_file_asks: &mut HashMap<String, super::file_asks::PendingFileAsk>,
    requested_file_receipts: &mut super::file_asks::FileReceipts,
    declined_file_ids: &mut DeclinedFiles,
    local_peer: &str,
    device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
    cmd_tx: &tokio::sync::mpsc::Sender<crate::node::NodeCommand>,
) {
    let mut left: Vec<String> = again.iter().map(|(fid, _)| fid.clone()).collect();
    again.retain(|(fid, _)| {
        let asked = pending_file_asks.contains_key(fid);
        pending_file_streams.get(fid).map_or(asked, |p| cut_stream_may_reask(p, asked))
            && !super::blob_fill::fills(device_peer_id, fid)
    });
    for (fid, _) in &again {
        if let Some(p) = pending_file_streams.get_mut(fid) {
            (p.lost, p.soon, p.since) = (false, false, std::time::Instant::now());
        }
    }
    let tapped = |fid: &str| {
        tap_admitted(pending_file_streams, fid) || pending_file_asks.get(fid).is_some_and(|a| a.tapped)
    };
    let held: Vec<(String, String)> = match crate::storage::MessageStore::lease(db_path, db_passphrase) {
        Ok(store) => again
            .into_iter()
            .filter(|(fid, _)| {
                left.retain(|f| f != fid || !file_bytes_on_disk(&store, fid));
                store.get_file_metadata(fid).ok().flatten().is_some_and(|m| {
                    let refused = reask_refused(&store, server_states, local_peer, &m, tapped(fid));
                    if let Some(why) = refused {
                        hollow_log!("[HOLLOW-FILE] The stream of {fid} was cut; not asked for again: {why}");
                    }
                    m.completed_at.is_none() && refused.is_none()
                })
            })
            .collect(),
        Err(_) => Vec::new(),
    };
    // An ask still out for one is on its way whatever became of this stream.
    left.retain(|fid| !held.iter().any(|(f, _)| f == fid) && !pending_file_asks.contains_key(fid));
    for fid in &left {
        tell_cut(event_tx, device_peer_id, fid).await;
    }
    for (fid, from) in held {
        hollow_log!("[HOLLOW-FILE] The stream of {fid} from {from} was cut; asking for it again");
        // The tap goes on with the stream it let in, else what it asked for is refused.
        let tapped = tap_admitted(pending_file_streams, &fid);
        if let Some(p) = pending_file_streams.get_mut(&fid) {
            p.reasks += 1;
        }
        Box::pin(handle_request_file(
            fid, from, Vec::new(),
            ws_cmd_tx, ws_room_peers, server_states, event_tx,
            pending_file_asks, requested_file_receipts, declined_file_ids,
            local_peer, device_peer_id, db_path, db_passphrase,
            tapped, cmd_tx,
        ))
        .await;
    }
}

/// Every online DEVICE that may LEGITIMATELY hold a channel file's bytes, in
/// ascending device-id order so the walk is reproducible.
///
/// Full replication (<6-member servers) means every member online at send time
/// holds the bytes, which closes the gap where the sender went offline and the
/// request still only targeted the sender. Membership alone is NOT entitlement: a
/// restricted channel's bytes only ever went to members who can SEE it, so
/// rerouting elsewhere would ask a non-qualifier to serve content it never had.
/// Best effort: a picked member without the bytes answers `FileUnavailable`.
pub(crate) fn channel_holder_candidates(
    state: &ServerState,
    channel_id: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_peer: &str,
) -> Vec<String> {
    // Members are MASTER-keyed; sends must target DEVICE ids.
    let mut candidates: Vec<String> = Vec::new();
    for member in state.members.keys() {
        if super::resolver::same_identity(member, local_peer) {
            continue;
        }
        if !super::crypto_handler::channel_readable_by(state, member, channel_id) {
            continue;
        }
        candidates.extend(super::crypto_handler::online_devices_for(ws_room_peers, member));
    }
    candidates.sort();
    candidates.dedup();
    candidates
}

/// Handle NodeCommand::RequestFile: the explicit pull (the Download button, the
/// chat-open sweep).
///
/// The request goes through the PENDING ASK TABLE (`node/file_asks.rs`) whenever we
/// hold a row for the file, which is what lets an unanswerable request be QUEUED
/// instead of dropped, rotated to the next holder, and narrated to the card.
///
/// CRITICAL: request from ONE device, NOT a fan-out. A DM file is fanned out at
/// SEND time, so multiple devices hold a copy, but each re-encrypts its stream with
/// its OWN random AES key while the receiver kept only ONE FileHeader's key: every
/// other stream then fails AES-GCM decrypt and auto-re-requests, forever.
#[allow(clippy::too_many_arguments)]
///
/// Boxed: the swarm awaits it inline in its RequestFile arm (Windows debug stacks, 2 MiB).
pub(crate) fn handle_request_file<'a>(
    file_id: String,
    peer_id_str: String,
    chunks: Vec<u32>,
    ws_cmd_tx: &'a tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &'a HashMap<String, std::collections::HashSet<String>>,
    server_states: &'a HashMap<String, ServerState>,
    event_tx: &'a tokio::sync::mpsc::Sender<crate::node::NetworkEvent>,
    pending_file_asks: &'a mut HashMap<String, super::file_asks::PendingFileAsk>,
    requested_file_receipts: &'a mut super::file_asks::FileReceipts,
    declined_file_ids: &'a mut DeclinedFiles,
    local_peer: &'a str,
    device_peer_id: &'a str,
    db_path: &'a str,
    db_passphrase: &'a str,
    explicit: bool,
    cmd_tx: &'a tokio::sync::mpsc::Sender<crate::node::NodeCommand>,
) -> super::swarm::BoxedStep<'a> {
    Box::pin(request_file_inner(
        file_id, peer_id_str, chunks, ws_cmd_tx, ws_room_peers, server_states, event_tx, pending_file_asks,
        requested_file_receipts, declined_file_ids, local_peer, device_peer_id, db_path, db_passphrase, explicit, cmd_tx,
    ))
}

#[allow(clippy::too_many_arguments)]
async fn request_file_inner(
    file_id: String,
    peer_id_str: String,
    chunks: Vec<u32>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    server_states: &HashMap<String, ServerState>,
    event_tx: &tokio::sync::mpsc::Sender<crate::node::NetworkEvent>,
    pending_file_asks: &mut HashMap<String, super::file_asks::PendingFileAsk>,
    requested_file_receipts: &mut super::file_asks::FileReceipts,
    declined_file_ids: &mut DeclinedFiles,
    local_peer: &str,
    device_peer_id: &str,
    db_path: &str,
    db_passphrase: &str,
    explicit: bool,
    cmd_tx: &tokio::sync::mpsc::Sender<crate::node::NodeCommand>,
) {
    // Where may this file be pulled from? Read off OUR row, ONE store open on
    // this path (the same inline-open pattern the FileRequest responder uses),
    // and cached in the ask entry from here on. A storage-node leg (S6) is read
    // in the same lease; the heavy planning runs in the fill task.
    let our_node_gen = super::blob_fill::node_gen(local_peer);
    let (meta, node_only, has_ref, post_ms, unset) = crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .map(|store| {
            let meta = store.get_file_metadata(&file_id).ok().flatten();
            let post_ms = meta.as_ref().and_then(|m| m.message_id.as_deref()).and_then(|mid| store.dm_post_time_ms(mid));
            let unset = meta.as_ref().is_some_and(|m| super::blob_ref::wants_own_node(&store, local_peer, m));
            (
                meta,
                super::blob_ref::node_only(&store, &file_id),
                super::blob_ref::bound_blob(&store, local_peer, &file_id).is_some(),
                post_ms,
                // Read before the store: a node set meanwhile moves it, and the ask goes again.
                unset.then_some(our_node_gen),
            )
        })
        .unwrap_or_default();
    // A node-only card takes no peer bytes on any path: only its node leg fills it.
    let node_pull = meta.as_ref().filter(|m| m.context_type == "dm").map(|m| {
        let author = super::resolver::resolve(&m.sender_id);
        super::file_asks::NodePull {
            leg: (has_ref || node_only)
                && super::blob_fill::leg_allowed(explicit, m.size_bytes, &m.file_name, &m.file_ext, &m.context_id),
            node_only,
            explicit,
            own: author == local_peer,
            young_until: super::file_asks::young_until(m.created_at, post_ms, super::types::now_ms()),
            large: m.size_bytes > super::file_transfer::DEFAULT_MAX_FILE_SIZE,
            unset,
            fill: super::blob_fill::FillCtx {
                local_master: local_peer.to_string(),
                device: device_peer_id.to_string(),
                db_path: db_path.to_string(),
                db_passphrase: db_passphrase.to_string(),
                event_tx: event_tx.clone(),
                cmd_tx: cmd_tx.clone(),
            },
        }
    });
    if node_only {
        requested_file_receipts.remove(&file_id);
    }
    let row = meta
        .and_then(|meta| {
            let sender = super::resolver::resolve(&meta.sender_id);
            match meta.context_type.as_str() {
                "dm" => Some((
                    super::file_asks::FileAskContext::Dm {
                        peer: meta.context_id.clone(),
                    },
                    sender,
                )),
                "channel" => {
                    let mut parts = meta.context_id.splitn(2, ':');
                    match (parts.next(), parts.next()) {
                        (Some(sid), Some(cid)) => Some((
                            super::file_asks::FileAskContext::Channel {
                                server_id: sid.to_string(),
                                channel_id: cid.to_string(),
                            },
                            sender,
                        )),
                        _ => None,
                    }
                }
                _ => None,
            }
        });

    if let Some((context, sender)) = row {
        // A live device id from the caller is the preferred first hop; a master
        // id is not a socket anybody authenticates as, so it is not a target.
        let prefer = ws_room_peers
            .values()
            .any(|peers| peers.contains(&peer_id_str))
            .then(|| peer_id_str.clone());
        super::file_asks::upsert_and_advance(
            ws_cmd_tx,
            ws_room_peers,
            server_states,
            event_tx,
            pending_file_asks,
            requested_file_receipts,
            declined_file_ids,
            &file_id,
            context,
            sender,
            prefer.as_deref(),
            local_peer,
            device_peer_id,
            node_pull,
            explicit,
        )
        .await;
        return;
    }

    // No row of our own (a file we only know by id): a single direct
    // send to whichever device of the named identity is reachable. There is no
    // context to queue against, so there is no ask to keep.
    let target = if ws_room_peers.values().any(|peers| peers.contains(&peer_id_str)) {
        Some(peer_id_str.clone())
    } else {
        let mut devices = super::crypto_handler::online_devices_for(ws_room_peers, &peer_id_str);
        devices.sort();
        devices
            .into_iter()
            .next()
            .or_else(|| peer_is_reachable(ws_room_peers, &peer_id_str).then(|| peer_id_str.clone()))
    };
    match target {
        Some(t) => {
            hollow_log!("[HOLLOW-FILE] Requesting rowless file {file_id} from {t}");
            super::olm_lane::carry(
                ws_cmd_tx,
                &t,
                None,
                &HavenMessage::FileRequest { file_id, chunks, offset: 0 },
                super::olm_lane::NoSession::Queue,
            );
        }
        None => {
            hollow_log!("[HOLLOW-FILE] No online device for {peer_id_str} — FileRequest for {file_id} not sent");
        }
    }
}

/// Handle NodeCommand::WebRtcTransferComplete — completed WebRTC transfer.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_webrtc_transfer_complete(
    transfer_id: String,
    temp_path: String,
    sender_peer_id: String,
    kind: String,
    shard_index: u16,
    us: &str,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    early_file_streams: &mut EarlyStreams,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<super::vault_ops::VaultRepull> {
    hollow_log!("[HOLLOW-WEBRTC] Transfer complete: {transfer_id} from {sender_peer_id}");
    let stream_kind = if kind == "shard" {
        ws_stream_transfer::StreamKind::Shard { shard_index }
    } else {
        ws_stream_transfer::StreamKind::File
    };
    let temp_path_buf = PathBuf::from(&temp_path);
    let file_size = tokio::fs::metadata(&temp_path).await.map(|m| m.len()).unwrap_or(0);
    let request = ws_stream_transfer::StreamRequest {
        kind: stream_kind,
        id: transfer_id.clone(),
        size: file_size,
        temp_path: temp_path_buf,
    };
    // WebRTC-completed transfers are File/Shard only; link snapshots are relay-only.
    let mut empty_link_snapshots = HashMap::new();
    handle_completed_stream(
        request,
        &sender_peer_id,
        us,
        pending_file_streams,
        pending_shard_streams,
        pending_vault_downloads,
        early_file_streams,
        &mut empty_link_snapshots,
        bundle_keypair,
        event_tx,
        ws_cmd_tx,
        ws_room_peers,
        db_path,
        db_passphrase,
    ).await
}

/// Whether `path` is a shard send's temp, which one transfer alone streams from.
fn is_shard_send_temp(path: &std::path::Path) -> bool {
    path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".stream_shard_"))
}

/// Handle NodeCommand::WebRtcSendComplete — completed send.
pub(crate) fn handle_webrtc_send_complete(
    transfer_id: String,
    pending_webrtc_sends: &mut WebrtcSends,
) {
    hollow_log!("[HOLLOW-WEBRTC] Send complete: {transfer_id}");
    if let Some(send) = pending_webrtc_sends.remove(&transfer_id) {
        remove_send_temp(&send.path);
    }
}

fn remove_send_temp(path: &std::path::Path) {
    if is_shard_send_temp(path) || path.file_name().is_some_and(|n| n.to_string_lossy().starts_with(".stream_send_")) {
        let _ = std::fs::remove_file(path);
    }
}

/// How long a data-channel send may stand with no word of its end: Dart waits as long as a
/// channel takes nothing. A device that asked for a shard gave up on it long before; a file,
/// or a send we started, may rightly wait its turn behind others on a slow link.
const ASKED_SHARD_SEND_KEPT: std::time::Duration = std::time::Duration::from_secs(600);
const WEBRTC_SEND_KEPT: std::time::Duration = std::time::Duration::from_secs(3600);

/// Forget the data-channel sends nobody will report ended any more, temps and all: each
/// counts against its asker's share for as long as it stands.
pub(crate) fn drop_outlived_sends(pending_webrtc_sends: &mut WebrtcSends) {
    pending_webrtc_sends.retain(|id, send| {
        let kept = if send.answers_ask() && send.is_shard() { ASKED_SHARD_SEND_KEPT } else { WEBRTC_SEND_KEPT };
        let stands = send.since.elapsed() < kept;
        if !stands {
            hollow_log!("[HOLLOW-WEBRTC] No end of {id} to {} was ever reported: dropped", send.target);
            remove_send_temp(&send.path);
        }
        stands
    });
}

/// Handle NodeCommand::WebRtcTransferFailed — failed transfer with retry.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_webrtc_transfer_failed(
    transfer_id: String,
    peer_id: String,
    error: String,
    us: &str,
    webrtc_peers: &mut std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    early_file_streams: &mut EarlyStreams,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    waiting: &mut super::file_serves::WaitingFileAsks,
    server_states: &HashMap<String, ServerState>,
    local_peer: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-WEBRTC] Transfer failed: {transfer_id} to/from {peer_id}: {error}");
    webrtc_peers.remove(&peer_id);
    // Sender-side retry: the same transfer over the relay, from its own temp.
    if let Some(WebrtcSend { target, kind, path, total_size, rank, asked_file, shard_of, .. }) = pending_webrtc_sends.remove(&transfer_id) {
        webrtc_peers.remove(&target);
        // Judged when it began, maybe an hour ago. A stream names no server, so nothing after
        // this keeps one of a refused server from the relay.
        let refused = match (&asked_file, &shard_of) {
            (Some(file_id), _) => crate::storage::MessageStore::lease(db_path, db_passphrase)
                .and_then(|store| store.get_file_metadata(file_id).map(|card| (store, card)))
                .map_or(true, |(store, card)| card.is_some_and(|card| {
                    (card.context_type == "channel" && card.context_id.split(':').next().is_some_and(super::relay_denial::denied))
                        || withheld_from(&store, &card, &target, local_peer)
                })),
            (None, Some((sid, cid))) => super::vault_ops::shard_repeat_refused(server_states, &target, local_peer, sid, cid, db_path, db_passphrase),
            (None, None) => false,
        };
        // A channel dies with every file on it, more than the relay takes at once, and often
        // with its peer's relay session. The asker holds this one's header and turns to nobody
        // else, so its ask waits here for a fresh answer when it cannot go on now.
        let goes = !refused && asked_file.as_ref().is_none_or(|file_id| {
            let here = super::crypto_handler::send_room_for_peer(ws_room_peers, &target).is_some();
            waiting.dropped(us, &target, file_id, &transfer_id, total_size, here, webrtc_peers, pending_webrtc_sends)
        });
        hollow_log!("[HOLLOW-WEBRTC] Sender fallback: {transfer_id} {} via WSS relay", if goes { "goes on" } else if refused { "is refused" } else { "waits" });
        if goes {
            stream_to_peer(
                ws_cmd_tx, us, ws_room_peers,
                webrtc_peers, pending_webrtc_sends, event_tx,
                &target, &kind, &transfer_id, &path, total_size, rank, asked_file.as_deref(),
            ).await;
        }
        let _ = tokio::fs::remove_file(&path).await;
    }
    // Receiver-side: the bytes under way are gone, whole or in part, so `push_repair` asks
    // again for the file their header named, as it may ask for any.
    if let Some(early) = early_file_streams.remove(&transfer_id) {
        let _ = tokio::fs::remove_file(&early.temp_path).await;
    }
    let cut = file_of_stream(pending_file_streams, &transfer_id, &peer_id, us);
    if let Some((fid, p)) = cut.and_then(|fid| pending_file_streams.get_mut(&fid).map(|p| (fid, p))) {
        p.lost = true;
        if !cut_stream_may_reask(p, false) {
            tell_cut(event_tx, us, &fid).await;
        }
    }
}

/// What opens an in-flight link snapshot and what it installs. Stashed with the blob
/// for a next-launch import through the `import_backup` pipeline, never in place.
pub(crate) struct LinkSnapshotState {
    /// The one-time passphrase of the `.hollow` blob, received inside the link channel.
    pub passphrase: zeroize::Zeroizing<String>,
    /// The device that offered it; only its stream may complete it.
    pub sender: String,
    /// The device key this install runs as after the import (protobuf), the one the
    /// presenter vouched for.
    pub device: zeroize::Zeroizing<Vec<u8>>,
}

/// AES-256-GCM appends its tag to every file and shard ciphertext.
const AES_GCM_TAG: u64 = 16;

/// Room for a packed shard's own header (`erasure::pack_shard`) on top of its data.
const SHARD_HEADER_SLACK: u64 = 4096;

/// The most bytes any shard stream may declare: a shard of a file at the send limit.
pub(crate) const SHARD_STREAM_MAX: u64 = file_transfer::DEFAULT_MAX_FILE_SIZE + AES_GCM_TAG + SHARD_HEADER_SLACK;

/// The wire id of the stream carrying file `fid` from device `from` to device `to`.
/// One file streams to several devices at once and its id fills the 64-byte id field
/// by itself, so each transfer needs its own; both ends derive it, and the relay cannot
/// read which file a stream carries.
pub(crate) fn file_stream_id(fid: &str, from: &str, to: &str) -> String {
    use sha2::{Digest, Sha256};
    let mut h = Sha256::new();
    h.update(b"hollow-file-stream1");
    for part in [fid, from, to] {
        h.update((part.len() as u64).to_be_bytes());
        h.update(part.as_bytes());
    }
    hex::encode(h.finalize())
}

/// The file among `fids` whose stream from `from` to us (`us`) is `id`.
fn stream_names<'a>(id: &str, from: &str, us: &str, fids: impl IntoIterator<Item = &'a String>) -> Option<&'a String> {
    fids.into_iter().find(|fid| file_stream_id(fid, from, us) == id)
}

/// The file whose pending header from `from` names stream `id`: the only file those
/// bytes may complete, since only that header holds their key.
pub(crate) fn file_of_stream(
    pending_file_streams: &HashMap<String, PendingFileStream>,
    id: &str,
    from: &str,
    us: &str,
) -> Option<String> {
    stream_names(id, from, us, pending_file_streams.iter().filter(|(_, p)| p.sender == from).map(|(f, _)| f)).cloned()
}

/// The file a declined push streaming as `id` from `from` was for.
pub(crate) fn declined_stream(
    declined_file_ids: &DeclinedFiles,
    id: &str,
    from: &str,
    us: &str,
) -> Option<String> {
    stream_names(id, from, us, declined_file_ids.ids()).cloned()
}

/// The file a stream `from` opens under `id` carries, when we expect it: its sender's
/// header names it (`true`), or we asked that very device for it.
fn expected_file(
    id: &str,
    from: &str,
    us: &str,
    pending_file_streams: &HashMap<String, PendingFileStream>,
    pending_file_asks: &HashMap<String, super::file_asks::PendingFileAsk>,
) -> Option<(String, bool)> {
    if let Some(fid) = file_of_stream(pending_file_streams, id, from, us) {
        return Some((fid, true));
    }
    let asked = pending_file_asks.iter().filter(|(_, ask)| ask.asked.contains(from)).map(|(f, _)| f);
    stream_names(id, from, us, asked).map(|fid| (fid.clone(), false))
}

/// The file a stream carries, for showing its progress.
pub(crate) fn stream_file_label(
    id: &str,
    from: &str,
    us: &str,
    pending_file_streams: &HashMap<String, PendingFileStream>,
    pending_file_asks: &HashMap<String, super::file_asks::PendingFileAsk>,
) -> Option<String> {
    expected_file(id, from, us, pending_file_streams, pending_file_asks).map(|(fid, _)| fid)
}

/// The most bytes a stream `from` opens for `id` may declare: what we expect of it.
/// A file stream stays within its sender's header, and within the send limit while
/// no header has landed (a pull we asked of that very device too, since no header
/// over the limit lands); a shard stream within what our pull of it expects; a link
/// snapshot comes only from its offerer.
#[allow(clippy::too_many_arguments)]
pub(crate) fn stream_ceiling(
    kind: &ws_stream_transfer::StreamKind,
    id: &str,
    from: &str,
    us: &str,
    pending_file_streams: &HashMap<String, PendingFileStream>,
    pending_file_asks: &HashMap<String, super::file_asks::PendingFileAsk>,
    pending_link_snapshots: &HashMap<String, LinkSnapshotState>,
) -> u64 {
    use ws_stream_transfer::StreamKind;
    let send_limit = file_transfer::DEFAULT_MAX_FILE_SIZE + AES_GCM_TAG;
    match kind {
        StreamKind::File => match expected_file(id, from, us, pending_file_streams, pending_file_asks) {
            Some((fid, true)) => pending_file_streams.get(&fid).map_or(send_limit, |h| h.size.saturating_add(AES_GCM_TAG).min(send_limit)),
            _ => send_limit,
        },
        StreamKind::Shard { .. } => super::vault_ops::shard_stream_ceiling(id, from),
        StreamKind::LinkSnapshot => {
            if pending_link_snapshots.get(id).is_some_and(|link| link.sender == from) {
                u64::MAX
            } else {
                0
            }
        }
    }
}

/// Early arrivals one sender may park, and the bytes all of them together may hold.
const MAX_EARLY_STREAMS_PER_SENDER: usize = 16;
const MAX_EARLY_STREAM_BYTES: u64 = 8 * file_transfer::DEFAULT_MAX_FILE_SIZE;
/// What one parked stream counts against the budget at least, so tiny ones fill it too.
const EARLY_STREAM_MIN_CHARGE: u64 = 1024 * 1024;

/// Streams we threw away before their header came, remembered per sender and in all.
const LOST_STREAMS_PER_SENDER: usize = 256;
const LOST_STREAMS_MAX: usize = 2048;
/// Landed streams remembered. One forgotten early costs its other copy five minutes on disk.
const LANDED_STREAMS_KEPT: usize = 256;

/// The early arrivals on disk, and which ones we no longer have: their headers may still
/// come, and nobody sends those bytes again unasked.
#[derive(Default)]
pub(crate) struct EarlyStreams {
    parked: HashMap<String, EarlyStream>,
    /// (stream id, sender), oldest first.
    lost: std::collections::VecDeque<(String, String)>,
    /// Streams whose file landed by one copy, oldest first: another still on its way is not
    /// parked for a header nobody waits for.
    landed: std::collections::VecDeque<String>,
}

impl std::ops::Deref for EarlyStreams {
    type Target = HashMap<String, EarlyStream>;
    fn deref(&self) -> &Self::Target {
        &self.parked
    }
}

impl std::ops::DerefMut for EarlyStreams {
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.parked
    }
}

impl EarlyStreams {
    /// Gives up the bytes parked under `id`, returning the temp the caller deletes. Past
    /// its count a sender forgets its own oldest; past the total the one remembered for
    /// the most does, so a flood only costs whoever sent it.
    pub(crate) fn give_up(&mut self, id: &str) -> Option<PathBuf> {
        let gone = self.parked.remove(id)?;
        self.note_lost(id, &gone.sender);
        Some(gone.temp_path)
    }

    fn note_lost(&mut self, id: &str, sender: &str) {
        self.lost.retain(|(i, s)| i != id || s != sender);
        if self.lost.iter().filter(|(_, s)| s == sender).count() >= LOST_STREAMS_PER_SENDER {
            self.forget_oldest_of(sender);
        }
        self.lost.push_back((id.to_string(), sender.to_string()));
        if self.lost.len() > LOST_STREAMS_MAX {
            let mut held: HashMap<&str, usize> = HashMap::new();
            for (_, s) in &self.lost {
                *held.entry(s).or_default() += 1;
            }
            if let Some(most) = held.into_iter().max_by_key(|(_, n)| *n).map(|(s, _)| s.to_string()) {
                self.forget_oldest_of(&most);
            }
        }
    }

    fn forget_oldest_of(&mut self, sender: &str) {
        if let Some(at) = self.lost.iter().position(|(_, s)| s == sender) {
            self.lost.remove(at);
        }
    }

    /// The file of `stream` landed.
    fn note_landed(&mut self, stream: &str) {
        self.landed.retain(|id| id != stream);
        self.landed.push_back(stream.to_string());
        if self.landed.len() > LANDED_STREAMS_KEPT {
            self.landed.pop_front();
        }
    }

    /// For the header of stream `id`: whether we threw away what `sender` streamed to us as
    /// that; answers once.
    pub(crate) fn take_lost(&mut self, id: &str, sender: &str) -> bool {
        self.landed.retain(|i| i != id);
        let at = self.lost.iter().position(|(i, s)| i == id && s == sender);
        at.and_then(|at| self.lost.remove(at)).is_some()
    }
}

/// Park a completed stream whose FileHeader has not landed, under its stream id,
/// returning the temps the caller deletes. A sender past its count pays with its own
/// oldest; past the byte budget the sender holding the most pays, so a flood only ever
/// evicts its own.
pub(crate) fn park_early_stream(
    early: &mut EarlyStreams,
    stream_id: String,
    stream: EarlyStream,
) -> Vec<PathBuf> {
    let mut evicted = Vec::new();
    let (sender, path) = (stream.sender.clone(), stream.temp_path.clone());
    let mut stream = stream;
    if let Some(prior) = early.get(&stream_id) {
        stream.displaced |= prior.displaced || prior.temp_path != path;
    }
    // What came again is lost no more.
    early.lost.retain(|(id, _)| *id != stream_id);
    if let Some(replaced) = early.insert(stream_id, stream)
        && replaced.temp_path != path
    {
        evicted.push(replaced.temp_path);
    }
    let charge = |s: &EarlyStream| s.size.max(EARLY_STREAM_MIN_CHARGE);
    let oldest_of = |early: &HashMap<String, EarlyStream>, who: &str| {
        early.iter()
            .filter(|(_, s)| s.sender == who)
            .min_by_key(|(_, s)| s.parked_at)
            .map(|(id, _)| id.clone())
    };
    while early.values().filter(|s| s.sender == sender).count() > MAX_EARLY_STREAMS_PER_SENDER {
        let Some(id) = oldest_of(early, &sender) else { break };
        evicted.extend(early.give_up(&id));
    }
    while early.values().map(charge).sum::<u64>() > MAX_EARLY_STREAM_BYTES {
        let mut held: HashMap<&str, u64> = HashMap::new();
        for s in early.values() {
            *held.entry(s.sender.as_str()).or_default() += charge(s);
        }
        let Some(heaviest) = held.into_iter().max_by_key(|(_, bytes)| *bytes).map(|(who, _)| who.to_string()) else { break };
        let Some(id) = oldest_of(early, &heaviest) else { break };
        evicted.extend(early.give_up(&id));
    }
    evicted
}

/// The bytes of `sender`'s declined push under `stream_id` that an answer's header may
/// meet: parked ones that took no other bytes' place, else a stream arriving now.
/// Either may instead be the answer's own, which its key opens.
pub(crate) fn declined_push_bytes(
    stream_id: &str,
    sender: &str,
    receiving: &HashMap<String, ws_stream_transfer::WsTransferState>,
    early: &HashMap<String, EarlyStream>,
) -> Option<PathBuf> {
    if let Some(parked) = early.get(stream_id).filter(|e| e.sender == sender) {
        return (!parked.displaced).then(|| parked.temp_path.clone());
    }
    receiving
        .get(stream_id)
        .filter(|s| s.sender == sender && matches!(s.kind, ws_stream_transfer::StreamKind::File))
        .map(|s| s.temp_path.clone())
}

/// The bytes of `sender` parked under `stream_id` that a header's key already failed: when
/// the next header does not open them either, they go without another ask.
pub(crate) fn tried_bytes(stream_id: &str, sender: &str, early: &HashMap<String, EarlyStream>) -> Option<PathBuf> {
    early.get(stream_id).filter(|e| e.tried && e.sender == sender).map(|e| e.temp_path.clone())
}

/// Keys kept beside the one of the header we hold.
const OLD_KEYS_KEPT: usize = 4;

/// A header's key as we keep it after the header: one of any other length opens nothing, and
/// what we keep per file stays small.
pub(crate) fn kept_key(key: Option<&str>, nonce: Option<&str>) -> FileKey {
    match (key, nonce) {
        (Some(k), Some(n)) if k.len() == 64 && n.len() == 24 => (k.to_string().into(), n.to_string().into()),
        _ => FileKey::default(),
    }
}

/// The keys of `sender`'s earlier headers of `fid`, newest first, `push_key` that of a push
/// an ask of ours un-declined. An ask can cross a copy that is already on its way, and the
/// file's id judges the bytes whichever key opens them, so a new header never makes that
/// copy worthless. Past the bound the middle goes: the oldest two are the copies under way
/// before a sender began to repeat its headers.
pub(crate) fn keys_before(pending: &HashMap<String, PendingFileStream>, fid: &str, sender: &str, push_key: Option<FileKey>) -> Vec<FileKey> {
    let mut keys: Vec<FileKey> = Vec::new();
    if let Some(p) = pending.get(fid).filter(|p| p.sender == sender) {
        keys.push(kept_key(Some(&p.aes_key), Some(&p.aes_nonce)));
        keys.extend(p.old_keys.iter().cloned());
    }
    keys.extend(push_key);
    keys.retain(|k| !k.0.is_empty());
    // A header sent twice.
    keys.dedup();
    while keys.len() > OLD_KEYS_KEPT {
        keys.remove(OLD_KEYS_KEPT / 2);
    }
    keys
}

/// Somebody asks (`tapped`, or the app for them) for a file a storage node fills here while
/// we hold a peer's header of it: `push_repair` asks once the fill ends without the file.
/// False when we hold none.
pub(crate) fn ask_after_fill(pending: &mut HashMap<String, PendingFileStream>, fid: &str, tapped: bool) -> bool {
    let Some(p) = pending.get_mut(fid) else { return false };
    (p.pushed, p.stopped, p.soon, p.reasks) = (false, false, true, 0);
    p.tapped |= tapped;
    true
}

/// A storage node's fill of `fid` ended. When it brought the file, the header we hold of it
/// waits for nothing, and a peer's copy still on its way is dropped, never parked.
pub(crate) fn note_landed_elsewhere(
    pending: &mut HashMap<String, PendingFileStream>,
    early: &mut EarlyStreams,
    fid: &str,
    us: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    if !pending.contains_key(fid) || !crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|s| file_bytes_on_disk(&s, fid)) {
        return;
    }
    if let Some(p) = pending.remove(fid) {
        early.note_landed(&file_stream_id(fid, &p.sender, us));
    }
}

/// A storage node's fill of `fid`, which nobody's ask waits for, ended without the file: a
/// peer's header still held takes over, or its card is told. `gave_way`: the fill was called
/// off, by a peer's copy that is on its way or by the person. `running`: such a copy arrives.
pub(crate) async fn fill_left_header(
    pending: &mut HashMap<String, PendingFileStream>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    us: &str,
    fid: &str,
    gave_way: bool,
    running: bool,
) {
    let Some(p) = pending.get_mut(fid).filter(|p| p.stopped || !gave_way) else { return };
    if cut_stream_may_reask(p, false) {
        p.soon = true;
    } else if p.stopped || !running {
        tell_cut(event_tx, us, fid).await;
    }
}

/// Whether the row of `fid` says its file is landed, expired or deleted here, or is gone.
fn no_more_use(store: &crate::storage::MessageStore, fid: &str) -> bool {
    let Ok(Some(meta)) = store.get_file_metadata(fid) else { return true };
    meta.completed_at.is_some() || meta.expired_at.is_some() || message_deleted(store, &meta)
}

/// Lets go of the old keys of every file we have no more use for.
pub(crate) fn forget_old_keys(pending: &mut HashMap<String, PendingFileStream>, db_path: &str, db_passphrase: &str) {
    if pending.values().all(|p| p.old_keys.is_empty()) {
        return;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    for (_, p) in pending.iter_mut().filter(|(fid, p)| !p.old_keys.is_empty() && no_more_use(&store, fid)) {
        p.old_keys.clear();
    }
}

/// The most bytes a file sent into `sid` may hold: the send limit, or a server's
/// `max_file_size_mb` when that is lower. A server can only lower it: nothing carries
/// a larger file since Hollow Share went.
pub(crate) fn file_size_limit(server_states: &HashMap<String, ServerState>, sid: Option<&str>) -> u64 {
    sid.and_then(|s| server_states.get(s))
        .and_then(|state| state.settings.get("max_file_size_mb"))
        .and_then(|mb| mb.read().parse::<u64>().ok())
        .map_or(file_transfer::DEFAULT_MAX_FILE_SIZE, |mb| mb.saturating_mul(1024 * 1024).min(file_transfer::DEFAULT_MAX_FILE_SIZE))
}

/// The size of the file at `path` when it is over `limit`, judged before anything
/// reads it: its plaintext length, or its length on disk when its header cannot be read.
pub(crate) fn file_over_limit(path: &std::path::Path, limit: u64) -> Option<u64> {
    crate::node::at_rest::plaintext_len(path)
        .or_else(|_| std::fs::metadata(path).map(|m| m.len()))
        .ok()
        .filter(|len| *len > limit)
}

/// Why a held file may not be served, judged before anything reads it: `too_large` when
/// its recorded size or its length on disk is over the send limit, `gone` when it is not
/// there. A file over the limit (an old Hollow Share download) answers like one we no
/// longer hold: no receiver takes its header, so it ends the ask instead of streaming
/// bytes that every holder in turn would stream again.
pub(crate) fn file_unservable(recorded_size: u64, path: &std::path::Path) -> Option<&'static str> {
    let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
    let Ok(on_disk) = crate::node::at_rest::plaintext_len(path).or_else(|_| std::fs::metadata(path).map(|m| m.len())) else {
        return Some("gone");
    };
    (recorded_size > limit || on_disk > limit).then_some("too_large")
}

/// The bytes of a held file we may serve to an asker, or the `FileUnavailable` reason
/// why not ([`file_unservable`], then the length read).
pub(crate) fn servable_file_bytes(recorded_size: u64, path: &std::path::Path) -> Result<Vec<u8>, &'static str> {
    let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
    if let Some(reason) = file_unservable(recorded_size, path) {
        return Err(reason);
    }
    let bytes = crate::node::at_rest::read_all(path).map_err(|_| "gone")?;
    if bytes.len() as u64 > limit {
        return Err("too_large");
    }
    Ok(bytes)
}

/// Why a FileHeader's size may not land, `None` when it may: a declared size over
/// [`file_size_limit`] unless a storage node also holds the file (`node_backed`, DMs
/// only, an unasked header: the card lands, its bytes only from a node,
/// `blob_ref::node_only`), or inline bytes too long to be such a file, judged before
/// decoding. An explicit pull is held to the send limit, so a server limit lowered
/// later never strands an older file, and no node exemption reaches it (HOL-SEC-270).
pub(crate) fn header_size_refused(
    server_states: &HashMap<String, ServerState>,
    sid: Option<&str>,
    size: u64,
    node_backed: bool,
    inline_b64_len: usize,
    explicit_pull: bool,
) -> Option<&'static str> {
    let max_bytes = if explicit_pull {
        file_transfer::DEFAULT_MAX_FILE_SIZE
    } else {
        file_size_limit(server_states, sid)
    };
    if !(node_backed && sid.is_none() && !explicit_pull) && size > max_bytes {
        return Some("the file is over the size limit");
    }
    let max_inline_b64 = max_bytes.saturating_add(AES_GCM_TAG).div_ceil(3).saturating_mul(4);
    if inline_b64_len as u64 > max_inline_b64 {
        return Some("the inline bytes are over the size limit");
    }
    None
}

/// Handle a completed stream transfer (file, shard, or link snapshot) that `sender_peer`
/// sent to our device `us`; a shard can hand back a vault download to pull afresh.
///
/// Boxed: several swarm arms await it, and their futures sit near the worker stack.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_completed_stream(
    request: ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    us: &str,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    early_file_streams: &mut EarlyStreams,
    pending_link_snapshots: &mut HashMap<String, LinkSnapshotState>,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<super::vault_ops::VaultRepull> {
    Box::pin(completed_stream_inner(
        request, sender_peer, us, pending_file_streams, pending_shard_streams, pending_vault_downloads,
        early_file_streams, pending_link_snapshots, bundle_keypair, event_tx, ws_cmd_tx, ws_room_peers,
        db_path, db_passphrase,
    ))
    .await
}

#[allow(clippy::too_many_arguments)]
async fn completed_stream_inner(
    request: ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    us: &str,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    early_file_streams: &mut EarlyStreams,
    pending_link_snapshots: &mut HashMap<String, LinkSnapshotState>,
    // Unused since Hollow Share went; its callers still hand it on.
    _bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<super::vault_ops::VaultRepull> {
    use ws_stream_transfer::StreamKind;

    match request.kind {
        StreamKind::LinkSnapshot => {
            handle_link_snapshot_stream(
                &request, sender_peer, pending_link_snapshots,
                event_tx, ws_cmd_tx, ws_room_peers,
            ).await;
            None
        }
        StreamKind::File => {
            handle_file_stream_complete(
                &request, sender_peer, us, pending_file_streams, early_file_streams,
                event_tx, ws_cmd_tx, ws_room_peers, db_path, db_passphrase,
            ).await;
            None
        }
        StreamKind::Shard { .. } => {
            handle_shard_stream_complete(
                &request, sender_peer, pending_shard_streams,
                pending_vault_downloads, event_tx, db_path, db_passphrase,
            ).await
        }
    }
}

/// LinkSnapshot arm of handle_completed_stream: stash the encrypted `.hollow`
/// blob + link code for a next-launch import via the proven `import_backup`
/// pipeline (NOT an in-place import), then ack the sender.
async fn handle_link_snapshot_stream(
    request: &ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    pending_link_snapshots: &mut HashMap<String, LinkSnapshotState>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) {
    let link_id = request.id.clone();
    // Events use the bare session id (no "link_" transport prefix) so Dart
    // sees a consistent id across LinkProgress/LinkComplete/LinkFailed.
    let bare_id = link_id.strip_prefix("link_").unwrap_or(&link_id).to_string();
    hollow_log!("[HOLLOW-LINK] Inbound link snapshot: {link_id} ({} bytes)", request.size);

    let announced_by_sender = pending_link_snapshots
        .get(&link_id)
        .is_some_and(|state| state.sender == sender_peer);
    let Some(state) = announced_by_sender.then(|| pending_link_snapshots.remove(&link_id)).flatten() else {
        // No decryption material registered for this link session — drop it.
        hollow_log!("[HOLLOW-LINK] No pending link state for {link_id} — dropping snapshot");
        let _ = tokio::fs::remove_file(&request.temp_path).await;
        let _ = event_tx.send(NetworkEvent::LinkFailed {
            link_id: bare_id,
            error: "no pending link session".to_string(),
        }).await;
        return;
    };

    // Rather than import in place, STASH the blob, its key and our new device key
    // and signal a restart, so the bootstrap imports it pre-node-start like a
    // manual restore.
    let outcome: Result<(), String> = match tokio::fs::read(&request.temp_path).await {
        Ok(blob) => crate::api::storage::stash_pending_link(&blob, &state.passphrase, &state.device)
            .map_err(|e| format!("stash failed: {e}")),
        Err(e) => Err(format!("read link blob: {e}")),
    };

    let _ = tokio::fs::remove_file(&request.temp_path).await;

    match outcome {
        Ok(()) => {
            hollow_log!("[HOLLOW-LINK] Snapshot {link_id} stashed ({} bytes) — restart to import", request.size);
            // Tell the SENDER we truly have everything, so its spinner flips to
            // "Data sent" only now (not when it merely finished queuing bytes).
            super::crypto_handler::send_message_to_peer(
                ws_cmd_tx, ws_room_peers, sender_peer,
                super::types::HavenMessage::LinkSnapshotAck { link_id: link_id.clone() },
            );
            hollow_log!("[HOLLOW-LINK] Sent LinkSnapshotAck for {link_id} to {sender_peer}");
            let _ = event_tx.send(NetworkEvent::LinkComplete {
                link_id: bare_id,
                msg_count: 0,
                friend_count: 0,
                server_count: 0,
            }).await;
        }
        Err(e) => {
            hollow_log!("[HOLLOW-LINK] Snapshot {link_id} stash failed: {e}");
            let _ = event_tx.send(NetworkEvent::LinkFailed { link_id: bare_id, error: e }).await;
        }
    }
}

/// StreamKind::File arm of handle_completed_stream: the stream completes the file whose
/// header its sender gave us; bytes no header names yet wait for theirs, keyed by stream.
#[allow(clippy::too_many_arguments)]
async fn handle_file_stream_complete(
    request: &ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    us: &str,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    early_file_streams: &mut EarlyStreams,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    db_path: &str,
    db_passphrase: &str,
) {
    let stream_id = request.id.clone();
    hollow_log!("[HOLLOW-STREAM] Inbound file stream {stream_id} from {sender_peer} ({} bytes)", request.size);

    let Some((file_id, pfs)) = file_of_stream(pending_file_streams, &stream_id, sender_peer, us)
        .and_then(|fid| pending_file_streams.remove(&fid).map(|pfs| (fid, pfs)))
    else {
        if early_file_streams.landed.contains(&stream_id) {
            hollow_log!("[HOLLOW-STREAM] The file of stream {stream_id} landed already; dropped another copy");
            // Should its header still come (the file is asked for anew), it asks again.
            early_file_streams.note_lost(&stream_id, sender_peer);
            let _ = tokio::fs::remove_file(&request.temp_path).await;
            return;
        }
        // WebRTC race: bytes arrived before FileHeader. Save for later.
        hollow_log!("[HOLLOW-STREAM] No pending FileHeader names stream {stream_id} — saving as early arrival");
        let parked = EarlyStream {
            temp_path: request.temp_path.clone(),
            size: request.size,
            sender: sender_peer.to_string(),
            parked_at: std::time::Instant::now(),
            displaced: false,
            tried: false,
        };
        for evicted in park_early_stream(early_file_streams, stream_id, parked) {
            let _ = tokio::fs::remove_file(&evicted).await;
        }
        return;
    };

    match try_decrypt_file_stream(request, &file_id, &pfs, db_path, db_passphrase).await {
        StreamOutcome::Done(disk_path) => {
            let _ = tokio::fs::remove_file(&request.temp_path).await;
            // Bytes still parked under this stream id (a declined push's) complete nothing now.
            if let Some(stale) = early_file_streams.remove(&stream_id)
                && stale.temp_path != request.temp_path
            {
                let _ = tokio::fs::remove_file(&stale.temp_path).await;
            }
            early_file_streams.note_landed(&stream_id);
            let _ = event_tx.send(NetworkEvent::FileCompleted { file_id, disk_path }).await;
        }
        StreamOutcome::WrongKey(fail_reason) => {
            let coming = hold_early_arrival_and_retry(
                &file_id, &fail_reason, request, sender_peer, pfs,
                pending_file_streams, early_file_streams, ws_cmd_tx, ws_room_peers,
            );
            if !coming {
                tell_cut(event_tx, us, &file_id).await;
            }
        }
        StreamOutcome::Forged(reason) => {
            // The bytes decrypted, so no later header makes them right: drop them.
            hollow_log!("[HOLLOW-SECURITY] DROPPED the bytes {sender_peer} delivered for {file_id}: {reason}");
            let _ = tokio::fs::remove_file(&request.temp_path).await;
            let _ = event_tx.send(NetworkEvent::FileFailed {
                file_id,
                error: FORGED_FILE_ERROR.to_string(),
            }).await;
        }
    }
}

/// What a person sees when delivered bytes are not the file its id commits to.
pub(crate) const FORGED_FILE_ERROR: &str = "This file didn't match what the sender sent, so it wasn't saved. Try again.";

/// How an assembled inbound stream ended.
enum StreamOutcome {
    /// Written and marked complete at this path.
    Done(String),
    /// Unreadable under this pending stream's key (usually a header still in flight).
    WrongKey(String),
    /// Decrypted, but not the bytes the file id commits to.
    Forged(&'static str),
}

/// Decrypt an assembled inbound file stream against its pending FileHeader key and
/// write the plaintext to its final path. A GCM failure here is usually a transient
/// assembly race under concurrent transfers, so the caller holds the bytes and
/// bounded-re-requests rather than giving up (see FILE_DECRYPT_MAX_RETRIES).
async fn try_decrypt_file_stream(
    request: &ws_stream_transfer::StreamRequest,
    file_id: &str,
    pfs: &PendingFileStream,
    db_path: &str,
    db_passphrase: &str,
) -> StreamOutcome {
    let Ok(ciphertext) = tokio::fs::read(&request.temp_path).await else {
        return StreamOutcome::WrongKey("unreadable stream".to_string());
    };
    let open = |(key, nonce): (&String, &String)| {
        let key = zeroize::Zeroizing::new(hex::decode(key).unwrap_or_default());
        let nonce = hex::decode(nonce).unwrap_or_default();
        let (Ok(key), Ok(nonce)) = (<[u8; 32]>::try_from(key.as_slice()), <[u8; 12]>::try_from(nonce.as_slice())) else { return Err("invalid AES key/nonce length".to_string()) };
        crate::vault::pipeline::aes_decrypt(&ciphertext, &key, &nonce).map_err(|e| format!("decrypt failed: {e}"))
    };
    let mut opened = open((&pfs.aes_key, &pfs.aes_nonce));
    if opened.is_err()
        && !pfs.old_keys.is_empty()
        && crate::storage::MessageStore::lease(db_path, db_passphrase).is_ok_and(|store| !no_more_use(&store, file_id))
        && let Some(p) = pfs.old_keys.iter().find_map(|(key, nonce)| open((key, nonce)).ok())
    {
        opened = Ok(p);
    }
    let plaintext = match opened {
        Ok(p) => p,
        Err(e) => return StreamOutcome::WrongKey(e),
    };
    let (plaintext, sha256) = if super::file_commit::is_committed_id(file_id) {
        match tokio::task::spawn_blocking(move || {
            let sha256 = super::file_commit::sha256_hex(&plaintext);
            (plaintext, sha256)
        })
        .await
        {
            Ok(hashed) => hashed,
            Err(e) => return StreamOutcome::WrongKey(format!("hash task failed: {e}")),
        }
    } else {
        (plaintext, String::new())
    };
    let refusal = match crate::storage::MessageStore::lease(db_path, db_passphrase) {
        Ok(store) => super::file_commit::completion_refused_hashed(
            &store, file_id, plaintext.len() as u64, &sha256,
        ),
        Err(_) => Some("the store could not be opened"),
    };
    if let Some(reason) = refusal {
        return StreamOutcome::Forged(reason);
    }
    let final_path = file_transfer::final_file_path(file_id, &pfs.ext);
    let dest = final_path.clone();
    if tokio::task::spawn_blocking(move || crate::node::at_rest::write_received(&dest, &plaintext))
        .await
        .unwrap_or_else(|e| Err(format!("write task failed: {e}")))
        .is_err()
    {
        return StreamOutcome::WrongKey("failed to write decrypted file".to_string());
    }
    let disk_path = final_path.to_string_lossy().to_string();
    if let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) {
        let _ = store.mark_file_complete(file_id, &disk_path);
    }
    hollow_log!("[HOLLOW-STREAM] File {file_id} complete: {}", crate::log::redact_file(&disk_path));
    StreamOutcome::Done(disk_path)
}

/// The ciphertext is intact but did not decrypt against THIS pending stream's key.
///
/// The bytes (fast WebRTC) routinely BEAT the FileHeader (slower Olm/relay), so
/// they belong to a header that has not landed and the popped `pfs` is a STALE
/// pending stream with the wrong key. Deleting the bytes and re-requesting spawned
/// another crossed pair and looped forever, so instead the bytes are PRESERVED as
/// an early arrival keyed by their stream id and nothing is re-requested: the header
/// in flight arrives and reprocesses them against the CORRECT key.
/// Returns whether another copy may still come: the answer's, or one asked for here.
#[allow(clippy::too_many_arguments)]
fn hold_early_arrival_and_retry(
    file_id: &str,
    fail_reason: &str,
    request: &ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    pfs: PendingFileStream,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    early_file_streams: &mut EarlyStreams,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    // The declined push's own bytes, still arriving when we asked, or bytes a second key
    // failed: no header carries their key again, and the answer's stream is a separate one.
    if pfs.stale_push.as_deref() == Some(request.temp_path.as_path()) {
        hollow_log!("[HOLLOW-STREAM] File {file_id}: dropped bytes no header opens; waiting for the answer's stream");
        let _ = std::fs::remove_file(&request.temp_path);
        pending_file_streams.insert(file_id.to_string(), PendingFileStream { stale_push: None, ..pfs });
        return true;
    }
    hollow_log!(
        "[HOLLOW-STREAM] File {file_id} {fail_reason} — bytes arrived before their header; holding as early-arrival for the matching key"
    );
    let parked = EarlyStream {
        temp_path: request.temp_path.clone(),
        size: request.size,
        sender: sender_peer.to_string(),
        parked_at: std::time::Instant::now(),
        displaced: false,
        tried: true,
    };
    for evicted in park_early_stream(early_file_streams, request.id.clone(), parked) {
        let _ = std::fs::remove_file(&evicted);
    }
    // Safety net: if NO matching header ever arrives (e.g. the Olm
    // header was genuinely lost, not just late), one bounded
    // re-request recovers it. Gated on retry_count so it can't loop.
    let retry = !pfs.stopped && pfs.retry_count < FILE_DECRYPT_MAX_RETRIES && peer_is_reachable(ws_room_peers, &pfs.sender);
    let next = pfs.retry_count + u32::from(retry);
    let sender = pfs.sender.clone();
    // The header stays in any case: it keeps the count, and the copies on their way need it.
    pending_file_streams.insert(file_id.to_string(), PendingFileStream { retry_count: next, ..pfs });
    if retry {
        super::olm_lane::carry(
            ws_cmd_tx, &sender, None,
            &HavenMessage::FileRequest {
                file_id: file_id.to_string(),
                chunks: vec![],
                offset: 0,
            },
            super::olm_lane::NoSession::Queue,
        );
        hollow_log!("[HOLLOW-STREAM] File {file_id} — safety re-request {next}/{FILE_DECRYPT_MAX_RETRIES} from {sender}");
    }
    retry
}

/// StreamKind::Shard arm of handle_completed_stream: store the shard, emit ShardStored,
/// and attempt reconstruction if a vault download is pending. Returns the download to
/// pull afresh when its shards failed their manifest.
#[allow(clippy::too_many_arguments)]
async fn handle_shard_stream_complete(
    request: &ws_stream_transfer::StreamRequest,
    sender_peer: &str,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    db_path: &str,
    db_passphrase: &str,
) -> Option<super::vault_ops::VaultRepull> {
    // The stream id names one registered transfer: its shard, its sender and us.
    let found = pending_shard_streams
        .iter()
        .find(|(_, p)| p.stream_id == request.id)
        .map(|(key, p)| (key.clone(), p.sender == sender_peer));
    let pss = match found {
        Some((key, true)) => pending_shard_streams.remove(&key),
        // Kept for the device it was registered for, whose own stream may still come.
        Some((key, false)) => {
            hollow_log!("[HOLLOW-SECURITY] DROPPED shard stream {key} from {sender_peer}: registered for another device");
            None
        }
        None => {
            hollow_log!("[HOLLOW-STREAM] No pending shard transfer for stream {} from {sender_peer} — ignoring", request.id);
            None
        }
    };
    let Some(pss) = pss else {
        let _ = tokio::fs::remove_file(&request.temp_path).await;
        return None;
    };
    let (content_id, shard_index) = (pss.content_id.clone(), pss.shard_index);
    hollow_log!("[HOLLOW-STREAM] Inbound shard stream: cid={content_id} si={shard_index} ({} bytes)", request.size);
    let mut repull = None;
    if let Ok(shard_bytes) = tokio::fs::read(&request.temp_path).await {
        // SECURITY (FILE-3): `store_shard` hashes the bytes it is handed against
        // themselves, so a holder that returned someone else's bytes was
        // indistinguishable from an honest one until reconstruction failed. An
        // erasure shard now has to match the hash the split stamped into its own
        // header. Replication-mode shards (k = m = 0) carry no header and skip this.
        if pss.k > 0 || pss.m > 0 {
            let ok = match crate::vault::erasure::unpack_shard(&shard_bytes) {
                Ok((meta, data)) => {
                    !meta.shard_sha256.is_empty()
                        && meta.shard_sha256 == crate::vault::erasure::shard_hash(&data)
                }
                Err(_) => false,
            };
            if !ok {
                hollow_log!("[HOLLOW-SECURITY] DROPPED vault shard {shard_index} for {content_id} from {sender_peer}: missing or wrong per-shard hash");
                let _ = tokio::fs::remove_file(&request.temp_path).await;
                return None;
            }
        }
        let data_dir = crate::identity::data_dir().unwrap_or_default();
        let vault_dir = data_dir.join("vault");
        if let Ok(content_store) = crate::vault::content_store::ContentStore::open(db_path, db_passphrase, &vault_dir) {
            let key = crate::vault::content_store::shard_key(&pss.content_id, pss.shard_index);
            // An answer we asked for waits beside a copy an unproven pin contradicts.
            let staged = pss.asked && super::vault_ops::slot_contested(&content_store, &content_id, shard_index);
            if !staged && content_store.has_shard(&key).unwrap_or(true) {
                hollow_log!("[HOLLOW-VAULT] Shard {shard_index} of {content_id} from {sender_peer} dropped: already held");
                let _ = tokio::fs::remove_file(&request.temp_path).await;
                return None;
            }
            // The envelope that registered the stream was judged before its size was known.
            let used = content_store.total_storage_used(&pss.server_id).unwrap_or(0);
            // One a download of ours waits for only opens a file here (`release_pulled`).
            let for_us = pss.asked && pending_vault_downloads.contains_key(&content_id);
            if !for_us && super::vault_ops::pledge_refused(pss.pledge, used, shard_bytes.len() as u64) {
                hollow_log!("[HOLLOW-VAULT] Shard {shard_index} of {content_id} from {sender_peer} dropped: our storage pledge for the server is full");
                let _ = tokio::fs::remove_file(&request.temp_path).await;
                return None;
            }
            // A store nobody asked for, of content our own download is pulling.
            let pulling = !pss.asked && !pss.recovery && pending_vault_downloads.contains_key(&content_id);
            if let Some(reason) = super::vault_ops::shard_bytes_refused(
                &content_store, &pss.content_id, pss.shard_index, &shard_bytes, pulling,
            ) {
                hollow_log!("[HOLLOW-SECURITY] DROPPED vault shard {shard_index} for {content_id} from {sender_peer}: {reason}");
                let _ = tokio::fs::remove_file(&request.temp_path).await;
                // An answer to our own pull: its download asks someone else.
                return (pss.asked && pending_vault_downloads.contains_key(&content_id)).then(|| {
                    super::vault_ops::VaultRepull {
                        server_id: pss.server_id,
                        content_id,
                        refuted: Some(sender_peer.to_string()),
                    }
                });
            }
            let tier = crate::vault::content_store::StorageTier::from_str(&pss.tier);
            let _ = if staged {
                content_store.stage_shard(&pss.content_id, pss.shard_index, &shard_bytes)
            } else {
                content_store.store_shard(
                    &pss.server_id, &pss.content_id, pss.shard_index,
                    pss.k, pss.m, pss.total_size, tier, &shard_bytes,
                ).map(|_| ())
            };
            hollow_log!("[HOLLOW-STREAM] Shard stored: cid={content_id} si={shard_index}");
            let _ = event_tx.send(NetworkEvent::ShardStored {
                server_id: pss.server_id.clone(),
                content_id: content_id.clone(),
                shard_index,
                from_peer: sender_peer.to_string(),
            }).await;

            if let Some((dl_server_id, dl_k, _)) = pending_vault_downloads.remove(&content_id) {
                hollow_log!("[HOLLOW-VAULT] Shard arrived for pending download — attempting reconstruction: {content_id}");
                repull = attempt_vault_reconstruction(
                    content_store, pending_vault_downloads, event_tx,
                    &content_id, dl_server_id, dl_k, db_path, db_passphrase,
                ).await;
            }
        }
    }
    let _ = tokio::fs::remove_file(&request.temp_path).await;
    repull
}

/// Try to reconstruct a pending vault download after a new shard landed: gather
/// local shards, reconstruct when enough are held, else re-register the pending
/// download and keep waiting for more shards. Returns the download to pull afresh
/// when shards were deleted on the way, or its rebuild failed on copies the manifest
/// cannot vouch for.
///
/// Takes the ContentStore by VALUE (last use in the shard arm): an owned store is
/// Send across .await points, while a `&ContentStore` is not.
#[allow(clippy::too_many_arguments)]
async fn attempt_vault_reconstruction(
    content_store: crate::vault::content_store::ContentStore,
    pending_vault_downloads: &mut HashMap<String, (String, usize, usize)>,
    event_tx: &mpsc::Sender<NetworkEvent>,
    content_id: &str,
    dl_server_id: String,
    dl_k: usize,
    db_path: &str,
    db_passphrase: &str,
) -> Option<super::vault_ops::VaultRepull> {
    // The caller already removed the pending-download registration — bailing
    // out here without rolling it back would wedge this content_id forever
    // (later shards find no pending entry and never retry reconstruction).
    let (manifest, heard) = match super::vault_ops::download_manifest(&content_store, content_id) {
        Ok(Some(m)) => m,
        Ok(None) => {
            // Manifest genuinely absent — reconstruction can never succeed;
            // fail the download visibly instead of leaving the UI waiting.
            hollow_log!("[HOLLOW-VAULT] No manifest for {content_id} — cannot reconstruct");
            let _ = event_tx.send(NetworkEvent::VaultDownloadFailed {
                server_id: dl_server_id,
                content_id: content_id.to_string(),
                error: "Manifest missing for this file".to_string(),
            }).await;
            return None;
        }
        Err(e) => {
            // Transient store failure — re-register the pending download so
            // the next shard arrival retries instead of abandoning it.
            hollow_log!("[HOLLOW-VAULT] load_manifest failed for {content_id}: {e} — keeping download pending for retry");
            pending_vault_downloads.insert(content_id.to_string(), (dl_server_id, dl_k, 0));
            return None;
        }
    };
    let repull = |server_id: String| super::vault_ops::VaultRepull {
        server_id,
        content_id: content_id.to_string(),
        refuted: None,
    };
    let need = (manifest.k as usize).max(1);
    let (packed, dropped) = super::vault_ops::gather_vault_shards(&content_store, &manifest);
    let avail = packed.iter().flatten().count();
    if avail < need {
        if dropped > 0 {
            // Nothing asks for the shards just deleted but a fresh pull.
            return Some(repull(dl_server_id));
        }
        pending_vault_downloads.insert(content_id.to_string(), (dl_server_id, dl_k, 0));
        hollow_log!("[HOLLOW-VAULT] Still need more shards: have {avail}, need {need}");
        return None;
    }
    let ext = crate::vault::pipeline::ext_from_filename(&manifest.file_name);
    let reconstructed = super::vault_ops::rebuild_checked(
        &content_store, content_id, &manifest, heard.as_ref(), &packed, db_path, db_passphrase,
    );
    let reconstructed = match reconstructed {
        // The fresh pull decides which unvouched copies go: it knows what we hold for others.
        Err(super::vault_ops::RebuildFailed::Shards(e)) if super::vault_ops::holds_unpinned(&manifest, &packed) => {
            hollow_log!("[HOLLOW-VAULT] Rebuild of {content_id} failed ({e}): pulling its shards again");
            return Some(repull(dl_server_id));
        }
        Err(super::vault_ops::RebuildFailed::Shards(e) | super::vault_ops::RebuildFailed::File(e)) => Err(e),
        Ok(plaintext) => Ok(plaintext),
    };
    match reconstructed {
        Ok(plaintext) => {
            if let Ok(path) = crate::vault::pipeline::write_to_cache(content_id, &ext, &plaintext) {
                let disk_path = path.to_string_lossy().to_string();
                hollow_log!("[HOLLOW-VAULT] Download reconstructed: {}", crate::log::redact_file(&disk_path));
                let _ = event_tx.send(NetworkEvent::VaultDownloadComplete {
                    server_id: dl_server_id, content_id: content_id.to_string(), disk_path,
                }).await;
            }
        }
        Err(e) => {
            hollow_log!("[HOLLOW-VAULT] Reconstruction failed: {e}");
            let _ = event_tx.send(NetworkEvent::VaultDownloadFailed {
                server_id: dl_server_id, content_id: content_id.to_string(), error: e,
            }).await;
        }
    }
    None
}

/// The temp a data-channel send of transfer `id` streams from, holding `source`'s bytes:
/// its own name, so the send owns it until it ends whatever happens to `source`.
async fn stage_send_temp(source: &std::path::Path, id: &str) -> Option<PathBuf> {
    let name: String = id.chars().filter(|c| c.is_ascii_alphanumeric()).take(64).collect();
    let staged = file_transfer::files_dir().join(format!(".stream_send_{name}.tmp"));
    if staged == source {
        return Some(staged);
    }
    let _ = tokio::fs::remove_file(&staged).await;
    if tokio::fs::hard_link(source, &staged).await.is_ok() || tokio::fs::copy(source, &staged).await.is_ok() {
        return Some(staged);
    }
    hollow_log!("[HOLLOW-WEBRTC] Could not stage the send of {id}");
    None
}

/// A send handed to a data channel, kept until it ends so a failure retries it over the
/// relay from its own temp and at the rank it was admitted at.
pub(crate) struct WebrtcSend {
    pub(crate) target: String,
    pub(crate) kind: ws_stream_transfer::StreamKind,
    pub(crate) path: PathBuf,
    pub(crate) total_size: u64,
    pub(crate) rank: ws_stream_transfer::RelayRank,
    pub(crate) since: std::time::Instant,
    /// The file its target asked us for (`FileRequest`), `None` for a shard or our own send.
    pub(crate) asked_file: Option<String>,
    /// The server and vault content a shard is of, `None` for a file.
    pub(crate) shard_of: Option<(String, String)>,
}

impl WebrtcSend {
    /// Whether its target asked us for what it carries.
    pub(crate) fn answers_ask(&self) -> bool {
        self.rank == ws_stream_transfer::RelayRank::Member
    }

    pub(crate) fn is_shard(&self) -> bool {
        matches!(self.kind, ws_stream_transfer::StreamKind::Shard { .. })
    }
}

/// Data-channel sends in flight, by transfer id.
pub(crate) type WebrtcSends = HashMap<String, WebrtcSend>;

/// Whether a send of transfer `id`, `len` bytes, to `peer` rides the relay rather than its
/// data channel.
pub(crate) fn rides_relay(
    us: &str,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &WebrtcSends,
    peer: &str,
    id: &str,
    rank: ws_stream_transfer::RelayRank,
    len: u64,
) -> bool {
    debug_files_relay_only() || !webrtc_peers.contains(peer) || pending_webrtc_sends.contains_key(id)
        || super::file_serves::channels_full(us, peer, rank, len, pending_webrtc_sends)
}

/// Debug builds only: `<data dir>/debug_files_relay_only` sends every file over the
/// relay, so a fleet run on one LAN can exercise that lane.
#[cfg(debug_assertions)]
fn debug_files_relay_only() -> bool {
    crate::identity::data_dir().is_ok_and(|d| d.join("debug_files_relay_only").exists())
}

#[cfg(not(debug_assertions))]
fn debug_files_relay_only() -> bool {
    false
}

/// Stream file or shard data from `us` to a peer under the transfer's wire id. Prefers
/// WebRTC data channel if available, falls back to WS binary frames via relay, where
/// `rank` places it among this device's relay streams. `source_path` stays the caller's:
/// either way the send streams from a staged copy of its own. `asked`: the file, when the
/// peer asked for it, so an answer cut short goes back to waiting.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_to_peer(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    us: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    event_tx: &mpsc::Sender<NetworkEvent>,
    peer_str: &str,
    kind: &ws_stream_transfer::StreamKind,
    id: &str,
    source_path: &std::path::Path,
    total_size: u64,
    rank: ws_stream_transfer::RelayRank,
    asked: Option<&str>,
) {
    // A data-channel send owns its temp until it ends, so a repeat of a transfer still
    // running there rides the relay.
    let staged = if !rides_relay(us, webrtc_peers, pending_webrtc_sends, peer_str, id, rank, total_size) {
        stage_send_temp(source_path, id).await
    } else {
        None
    };
    if let Some(staged) = staged {
        let kind_str = match kind {
            ws_stream_transfer::StreamKind::Shard { .. } => "shard",
            // LinkSnapshot is relay-only and never routed over WebRTC; treat as file.
            ws_stream_transfer::StreamKind::File | ws_stream_transfer::StreamKind::LinkSnapshot => "file",
        };
        let shard_index = match kind {
            ws_stream_transfer::StreamKind::Shard { shard_index } => *shard_index,
            _ => 0,
        };
        pending_webrtc_sends.insert(id.to_string(), WebrtcSend {
            target: peer_str.to_string(), kind: kind.clone(), path: staged.clone(), total_size, rank,
            since: std::time::Instant::now(), asked_file: asked.map(str::to_string), shard_of: None,
        });
        let _ = event_tx.send(NetworkEvent::WebRtcSendFile {
            peer_id: peer_str.to_string(),
            transfer_id: id.to_string(),
            file_path: staged.to_string_lossy().to_string(),
            total_size,
            kind: kind_str.to_string(),
            shard_index,
        }).await;
        hollow_log!("[HOLLOW-WEBRTC] Routing {id} to {peer_str} via WebRTC data channel");
        return;
    }
    // Fallback: WSS relay binary streaming.
    if let Some(room) = super::crypto_handler::send_room_for_peer(ws_room_peers, peer_str) {
        ws_stream_transfer::ws_stream_send(
            ws_cmd_tx, us, &room, peer_str, kind, id, source_path, total_size, rank, asked,
        ).await;
    } else {
        hollow_log!("[HOLLOW-STREAM] Peer {peer_str} unreachable via WS — cannot stream {id}");
    }
}

/// Stream the bytes of a shard of `shard_of` (server, content id), held in memory, from `us`
/// to a peer under the transfer's stream id.
/// Prefers WebRTC (writes a temp file for Dart), falls back to WS binary frames via
/// relay, credited and capped as `stream_to_peer`'s are.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn stream_to_peer_bytes(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    us: &str,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    webrtc_peers: &std::collections::HashSet<String>,
    pending_webrtc_sends: &mut WebrtcSends,
    event_tx: &mpsc::Sender<NetworkEvent>,
    peer_str: &str,
    kind: &ws_stream_transfer::StreamKind,
    id: &str,
    shard_of: (&str, &str),
    data: &[u8],
    rank: ws_stream_transfer::RelayRank,
) {
    // A data-channel send owns its temp until it ends, so a repeat of a transfer still
    // running there rides the relay.
    if !rides_relay(us, webrtc_peers, pending_webrtc_sends, peer_str, id, rank, data.len() as u64) {
        // WebRTC: Dart reads from file path — must write temp file.
        // Vault shard bytes are already AES ciphertext and the WS fallback streams
        // this file raw, so it is staged as-is.
        let temp_path = super::vault_ops::shard_send_temp(&file_transfer::files_dir(), id);
        let _ = tokio::fs::write(&temp_path, data).await;
        let total_size = data.len() as u64;
        let kind_str = match kind {
            ws_stream_transfer::StreamKind::Shard { .. } => "shard",
            // LinkSnapshot is relay-only and never routed over WebRTC; treat as file.
            ws_stream_transfer::StreamKind::File | ws_stream_transfer::StreamKind::LinkSnapshot => "file",
        };
        let shard_index = match kind {
            ws_stream_transfer::StreamKind::Shard { shard_index } => *shard_index,
            _ => 0,
        };
        pending_webrtc_sends.insert(id.to_string(), WebrtcSend {
            target: peer_str.to_string(), kind: kind.clone(), path: temp_path.to_path_buf(), total_size, rank,
            since: std::time::Instant::now(), asked_file: None, shard_of: Some((shard_of.0.to_string(), shard_of.1.to_string())),
        });
        let _ = event_tx.send(NetworkEvent::WebRtcSendFile {
            peer_id: peer_str.to_string(),
            transfer_id: id.to_string(),
            file_path: temp_path.to_string_lossy().to_string(),
            total_size,
            kind: kind_str.to_string(),
            shard_index,
        }).await;
        hollow_log!("[HOLLOW-WEBRTC] Routing {id} to {peer_str} via WebRTC data channel (from bytes)");
        return;
    }
    if let Some(room) = super::crypto_handler::send_room_for_peer(ws_room_peers, peer_str) {
        ws_stream_transfer::ws_stream_send_bytes(
            ws_cmd_tx, us, &room, peer_str, kind, id, data, rank,
        ).await;
    } else {
        hollow_log!("[HOLLOW-STREAM] Peer {peer_str} unreachable via WS — cannot stream {id}");
    }
}

/// Handle `MessageEnvelope::FileHeader` — register pending stream + emit FileHeaderReceived.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn handle_envelope_file_header(
    server_states: &HashMap<String, ServerState>,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    early_file_streams: &mut EarlyStreams,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    server_id: &str,
    sender_peer_id: String,
    fid: String,
    name: String,
    ext: String,
    mime: String,
    size: u64,
    chunks: u32,
    img: bool,
    w: Option<u32>,
    h: Option<u32>,
    mid: Option<String>,
    sid: Option<String>,
    cid: Option<String>,
    ts: i64,
    aes_key: Option<String>,
    aes_nonce: Option<String>,
    vthumb: Option<VideoThumbRef>,
    thumb: Option<String>,
    voice: bool,
    author: Option<String>,
    sha256: Option<String>,
    meta_dev: Option<Box<crate::crdt::operations::DevProof>>,
    requested_file_receipts: &mut super::file_asks::FileReceipts,
    declined_file_ids: &mut DeclinedFiles,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_device: &str,
    db_path: &str,
    db_passphrase: &str,
) {
    hollow_log!("[HOLLOW-FILE] MLS FileHeader: {fid} ({size} bytes, {chunks} chunks)");
    // The stream this header's bytes ride from its sender to us.
    let stream_id = file_stream_id(&fid, &sender_peer_id, local_device);

    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let local_master = bundle_keypair.peer_id();
    if let Some(reason) = file_header_refused(
        &store, server_states, &fid, sid.as_deref(), cid.as_deref(), &sender_peer_id, false,
    ).or_else(|| super::file_commit::header_claim_refused(
        &fid, author.as_deref(), mid.as_deref(), size, sha256.as_deref(), &name, &ext,
        vthumb.as_ref(), &sender_peer_id, false,
    )).or_else(|| {
        let card_author = super::file_commit::header_card_author(&fid, author.as_deref(), &sender_peer_id);
        let context = super::file_commit::header_card_context(sid.as_deref(), cid.as_deref(), &card_author, &local_master);
        super::file_commit::card_mid_refused(mid.as_deref(), &card_author, context.as_deref())
    }) {
        hollow_log!("[HOLLOW-SECURITY] REJECTED FileHeader for {fid} from {sender_peer_id}: {reason}");
        return;
    }
    // A file of history this device cleared gets no card and no bytes.
    if let (Some(s), Some(c)) = (sid.as_deref(), cid.as_deref())
        && store.channel_floor_refuses(s, c, ts, mid.as_deref())
    {
        hollow_log!("[HOLLOW-STORAGE] FileHeader {fid} in {s}/{c} is cleared history, dropped");
        return;
    }
    let complete = file_bytes_on_disk(&store, &fid);
    // A committed card belongs to the author its id names, whoever delivered it.
    let card_owner = match author.as_deref() {
        Some(a) if super::file_commit::is_committed_id(&fid) => a.to_string(),
        _ => sender_peer_id.clone(),
    };

    // Explicit pull: bypasses the auto-download gate and the server's own cap, never
    // the send limit (mirrors the DM/Olm header arm in swarm.rs; issue #41). Spent only
    // once every gate below passed, so a refused push leaves the pull's answer its receipt.
    let receipt = super::file_asks::fresh_receipt(requested_file_receipts, &fid);
    let explicitly_requested = receipt.is_some();
    let refill_refused = evicted_refill_refused(&store, &fid, receipt, tap_admitted(pending_file_streams, &fid));

    if mls_file_header_exceeds_cap(server_states, server_id, size, &sender_peer_id, explicitly_requested) {
        return;
    }

    if mls_file_header_dropped(
        server_states, server_id, &sender_peer_id, &cid, &mime, img, &vthumb, explicitly_requested,
    ) {
        return;
    }

    let ctx_type = "channel";
    let ctx_id = match (&sid, &cid) {
        (Some(s), Some(c)) => format!("{s}:{c}"),
        _ => server_id.to_string(),
    };

    let meta_digest = super::post_proof::file_meta_digest(&fid, &mime, img, w, h, thumb.as_deref());
    let place = sid.as_deref().zip(cid.as_deref()).zip(mid.as_deref());
    let Ok(meta_proof) = header_meta_judged(&store, server_states, place, &card_owner, ts, &meta_digest, meta_dev, None) else { return };
    requested_file_receipts.remove(&fid);
    if explicitly_requested {
        declined_file_ids.lift(&fid);
    }

    // Envelope-borne thumb: image blur placeholder or video poster,
    // size-capped — see accept_header_thumb.
    let thumb = accept_header_thumb(thumb, img, &mime);

    // Owner guard (0.8.5): MLS proves the sender is a group member, not
    // that this `file_id` is theirs to relabel. See `file_meta_write_allowed`.
    let meta_written = file_meta_write_allowed(&store, &fid, &sender_peer_id) && !meta_swap_refused(&store, &fid, meta_proof.is_some());
    if meta_written {
        let _ = store.insert_file_metadata(
            &fid, &name, &ext, &mime,
            size, chunks, img,
            w, h,
            mid.as_deref(), ctx_type, &ctx_id,
            &card_owner, false, ts,
            vthumb.as_ref(), thumb.as_deref(), sha256.as_deref(),
        );
        if sid.is_some() {
            keep_meta_proof(&store, &fid, &meta_digest, meta_proof.as_deref());
        }
    }
    drop(store);
    if complete {
        pending_file_streams.remove(&fid);
        if let Some(early) = early_file_streams.remove(&stream_id) {
            let _ = tokio::fs::remove_file(&early.temp_path).await;
        }
        hollow_log!("[HOLLOW-FILE] MLS FileHeader for {fid} registers nothing: already complete on disk");
    }

    // AUTO-DOWNLOAD GATE (#41), mirroring the DM/Olm arm: metadata above still
    // renders the card, but a gated push registers no pending stream and late bytes
    // are deleted rather than parked. An existing pending stream means a transfer we
    // already accepted, since the decrypt-fail retry re-requests WITHOUT a receipt.
    // A push lands only in the channel on screen (`channel_push_allows`).
    let auto_ok = !refill_refused
        && (explicitly_requested
            || stream_let_in(pending_file_streams.get(&fid))
            || channel_push_allows(
                size, &name, &ext, sid.as_deref().unwrap_or(server_id), cid.as_deref(), voice,
            ));
    if !complete && !auto_ok && aes_key.is_some() {
        declined_file_ids.insert(&fid, &sender_peer_id, kept_key(aes_key.as_deref(), aes_nonce.as_deref()));
        if let Some(early) = early_file_streams.remove(&stream_id) {
            let _ = tokio::fs::remove_file(&early.temp_path).await;
            declined_file_ids.note_discarded(&fid);
        }
        hollow_log!("[HOLLOW-FILE] Auto-download gate declined pushed MLS file {fid} ({size} bytes, server:{server_id}) — metadata kept, manual download available");
        // Header-time decline signal — see the DM/Olm arm twin.
        let _ = event_tx.send(NetworkEvent::FileFailed {
            file_id: fid.clone(),
            error: "auto_download_off".to_string(),
        }).await;
    }

    // Register pending stream so binary file bytes can be decrypted on arrival.
    if !complete && auto_ok && let (Some(ak), Some(an)) = (aes_key, aes_nonce) {
        let pushed = header_is_push(explicitly_requested, pending_file_streams.get(&fid));
        let tapped = header_is_tap(receipt, pending_file_streams.get(&fid));
        register_pending_file_stream_and_reprocess(
            &fid, ak, an, &name, &ext, &sender_peer_id, server_id,
            &sid, &cid, &mid, img, w, h, size, pushed, tapped, declined_file_ids.take_lifted(&fid, &sender_peer_id),
            pending_file_streams, pending_shard_streams, early_file_streams,
            bundle_keypair, event_tx, ws_cmd_tx, ws_room_peers,
            local_device, stream_id, db_path, db_passphrase,
        ).await;
    }

    let _ = event_tx.send(NetworkEvent::FileHeaderReceived {
        file_id: fid,
        file_name: name,
        size_bytes: size,
        is_image: img,
        width: w,
        height: h,
        message_id: mid.unwrap_or_default(),
        sender_id: sender_peer_id,
        server_id: sid.unwrap_or_else(|| server_id.to_string()),
        channel_id: cid.unwrap_or_default(),
        video_thumb: vthumb,
        thumb_b64: thumb,
    }).await;
}

/// Whether a header may NOT refill `fid`: the media budget took its bytes, and only a tap
/// brings them back (S10). A push, a sweep's pull or a holder re-sending the header leaves
/// the card as the budget left it: no stream. `admitted` = a stream a TAP already let in:
/// its decrypt-fail re-request asks again without a receipt.
pub(crate) fn evicted_refill_refused(
    store: &crate::storage::MessageStore,
    fid: &str,
    receipt: Option<super::file_asks::FileReceipt>,
    admitted: bool,
) -> bool {
    !admitted && !receipt.is_some_and(|r| r.tapped) && super::media_budget::refill_needs_tap(store, fid)
}

/// A stream for `fid` that a tap let in (never a push, a sweep's or a sync's ask).
pub(crate) fn tap_admitted(pending_file_streams: &HashMap<String, PendingFileStream>, fid: &str) -> bool {
    pending_file_streams.get(fid).is_some_and(|p| p.tapped)
}

/// Size-cap gate for an MLS FileHeader (server-configurable max_file_size_mb, default
/// 34; see [`header_size_refused`] for an explicit pull). Logs + returns true when it must be dropped.
fn mls_file_header_exceeds_cap(
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    size: u64,
    sender_peer_id: &str,
    explicit_pull: bool,
) -> bool {
    // Never node-backed: phase 1 keeps storage-node blobs for DMs only.
    match header_size_refused(server_states, Some(server_id), size, false, 0, explicit_pull) {
        Some(reason) => {
            hollow_log!("[HOLLOW-SECURITY] REJECTED MLS FileHeader from {sender_peer_id} (size {size}): {reason}");
            true
        }
        None => false,
    }
}

/// [`mls_file_header_dropped`] for a header nobody asked for.
#[cfg(test)]
fn mls_file_header_moderation_dropped(
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    sender_peer_id: &str,
    cid: &Option<String>,
    mime: &str,
    img: bool,
    vthumb: &Option<VideoThumbRef>,
) -> bool {
    mls_file_header_dropped(server_states, server_id, sender_peer_id, cid, mime, img, vthumb, false)
}

/// Moderation trio (receive-side) for an MLS FileHeader: drop files from
/// muted members and non-media files headed into a media-only channel, and an
/// unasked card from a member the live change ladder refuses there (cannot see
/// the channel, or a voice room with its chat off, #107). Mirrors the text
/// ingest gate in message_ops::handle_envelope_channel_message.
#[allow(clippy::too_many_arguments)]
fn mls_file_header_dropped(
    server_states: &HashMap<String, ServerState>,
    server_id: &str,
    sender_peer_id: &str,
    cid: &Option<String>,
    mime: &str,
    img: bool,
    vthumb: &Option<VideoThumbRef>,
    asked: bool,
) -> bool {
    let Some(state) = server_states.get(server_id) else { return false; };
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64;
    if state.is_muted(sender_peer_id, now_ms) {
        hollow_log!("[HOLLOW-MOD] DROPPED MLS FileHeader from muted member {sender_peer_id} in {server_id}");
        return true;
    }
    if !asked
        && let Some(c) = cid
        && let Some(reason) = super::message_ops::live_channel_change_refusal(
            state, &super::resolver::resolve(sender_peer_id), c, now_ms,
        )
    {
        hollow_log!("[HOLLOW-MOD] DROPPED MLS FileHeader from {sender_peer_id} in {server_id}/{c}: {reason}");
        return true;
    }
    if let Some(c) = cid
        && state.is_channel_media_only(c)
    {
        let is_media = img
            || vthumb.is_some()
            || mime.starts_with("video/")
            || file_transfer::is_image_mime(mime);
        if !is_media {
            hollow_log!("[HOLLOW-MOD] DROPPED non-media FileHeader ({mime}) from {sender_peer_id} in media-only channel {c}");
            return true;
        }
    }
    false
}

/// Whether a header registers as a push: not the answer to an ask of ours, and not
/// a re-send of a header that was one. A cut push we asked for again ourselves stays one.
pub(crate) fn header_is_push(explicitly_requested: bool, earlier: Option<&PendingFileStream>) -> bool {
    earlier.is_none_or(|p| p.pushed) && (!explicitly_requested || earlier.is_some_and(|p| p.reasks > 0))
}

/// Somebody asks for `file_id` by hand (`tapped`, or the app for them): a header of it we
/// hold is asked for from now on, with all its re-asks.
pub(crate) fn note_asked_by_hand(pending_file_streams: &mut HashMap<String, PendingFileStream>, file_id: &str, tapped: bool) {
    if let Some(p) = pending_file_streams.get_mut(file_id) {
        (p.pushed, p.stopped, p.reasks, p.since) = (false, false, 0, std::time::Instant::now());
        (p.lost, p.soon) = (false, false);
        p.tapped |= tapped;
    }
}

/// The person stopped waiting for `file_ids`, or cleared them (`None` = every file): no
/// header of them we hold is asked for again, the tap that let one in is withdrawn, and no
/// copy but the one of the header we hold may still land.
pub(crate) fn note_stopped(pending_file_streams: &mut HashMap<String, PendingFileStream>, file_ids: Option<&[String]>) {
    for (_, p) in pending_file_streams.iter_mut().filter(|(fid, _)| file_ids.is_none_or(|ids| ids.contains(fid))) {
        (p.stopped, p.tapped) = (true, false);
        p.old_keys.clear();
    }
}

/// Whether a header's stream is a tap's: its receipt was tapped, or it re-sends the
/// header of a stream that was.
pub(crate) fn header_is_tap(receipt: Option<super::file_asks::FileReceipt>, earlier: Option<&PendingFileStream>) -> bool {
    receipt.is_some_and(|r| r.tapped) || earlier.is_some_and(|p| p.tapped)
}

/// Register the pending stream keyed by the FileHeader's AES material, then
/// reprocess any WebRTC bytes that arrived before this header.
#[allow(clippy::too_many_arguments)]
async fn register_pending_file_stream_and_reprocess(
    fid: &str,
    ak: String,
    an: String,
    name: &str,
    ext: &str,
    sender_peer_id: &str,
    server_id: &str,
    sid: &Option<String>,
    cid: &Option<String>,
    mid: &Option<String>,
    img: bool,
    w: Option<u32>,
    h: Option<u32>,
    size: u64,
    pushed: bool,
    tapped: bool,
    push_key: Option<FileKey>,
    pending_file_streams: &mut HashMap<String, PendingFileStream>,
    pending_shard_streams: &mut HashMap<String, PendingShardStream>,
    early_file_streams: &mut EarlyStreams,
    bundle_keypair: &crate::identity::native_identity::NativeKeypair,
    event_tx: &mpsc::Sender<NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    local_device: &str,
    stream_id: String,
    db_path: &str,
    db_passphrase: &str,
) {
    let (stopped, reasks, soon) = pending_file_streams.get(fid).map_or((false, 0, false), |p| (p.stopped, p.reasks, p.soon));
    // Bytes of a push we declined at first are nothing this header waits for.
    let lost = early_file_streams.take_lost(&stream_id, sender_peer_id) && push_key.is_none();
    let old_keys = keys_before(pending_file_streams, fid, sender_peer_id, push_key);
    pending_file_streams.insert(fid.to_string(), PendingFileStream {
        aes_key: ak,
        aes_nonce: an,
        file_name: name.to_string(),
        ext: ext.to_string(),
        sender: sender_peer_id.to_string(),
        server_id: sid.clone().unwrap_or_else(|| server_id.to_string()),
        channel_id: cid.clone().unwrap_or_default(),
        message_id: mid.clone().unwrap_or_default(),
        is_image: img,
        width: w,
        height: h,
        retry_count: 0,
        size,
        pushed,
        tapped,
        // Only the Olm answer to our ask names a declined push's bytes: a push header
        // drops the mark, which costs at worst one extra re-request.
        stale_push: tried_bytes(&stream_id, sender_peer_id, early_file_streams),
        stopped,
        reasks,
        since: std::time::Instant::now(),
        lost,
        soon,
        old_keys,
    });
    hollow_log!("[HOLLOW-FILE] Registered pending stream for {fid} (MLS streamed transfer)");

    // Check if WebRTC bytes already arrived before this FileHeader.
    if let Some(EarlyStream { temp_path, size: file_size, sender, .. }) = early_file_streams.remove(&stream_id) {
        hollow_log!("[HOLLOW-FILE] Early arrival found for {fid} (MLS path) — processing now");
        let request = ws_stream_transfer::StreamRequest {
            kind: ws_stream_transfer::StreamKind::File,
            id: stream_id,
            size: file_size,
            temp_path,
        };
        let mut empty_vault_dl = HashMap::new();
        // This early-arrival path only ever carries StreamKind::File; link
        // snapshots never take the WebRTC early-arrival route, so an empty map is fine.
        let mut empty_link_snapshots = HashMap::new();
        handle_completed_stream(
            request, &sender, local_device,
            pending_file_streams, pending_shard_streams,
            &mut empty_vault_dl, early_file_streams,
            &mut empty_link_snapshots,
            bundle_keypair, event_tx,
            ws_cmd_tx, ws_room_peers,
            db_path, db_passphrase,
        ).await;
    }
}

#[cfg(test)]
mod tests {
    /// #181: the FFI send returns only once the node has read the file, since the
    /// composer deletes a voice recording as soon as it does; the harness proves the
    /// wait itself (`v181_*`), this pins the FFI to it.
    #[test]
    fn the_ffi_file_send_waits_for_the_read() {
        let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/api/network.rs")).unwrap();
        let at = src.find("pub fn send_file(").expect("the FFI send");
        let body = &src[at..at + src[at..].find("\n}\n").expect("its end")];
        assert!(body.contains("send_file_after_read("), "the FFI send no longer waits for the read");
        assert!(!body.contains("NodeCommand::SendFile("), "the FFI send queues a send that nothing waits for");
    }

    fn send_of(mid: &str) -> super::super::types::SendFilePayload {
        super::super::types::SendFilePayload {
            peer_id: Some("peer".to_string()),
            server_id: None,
            channel_id: None,
            file_path: "voice_1.ogg".to_string(),
            message_id: mid.to_string(),
            message_text: String::new(),
            vthumb: None,
            override_width: None,
            override_height: None,
            voice: true,
            poster: None,
            album: None,
            read: None,
        }
    }

    fn read_signal(cmd: Option<super::super::types::NodeCommand>) -> super::SendRead {
        match cmd {
            Some(super::super::types::NodeCommand::SendFile(p)) => super::SendRead(p.read),
            _ => panic!("not a file send"),
        }
    }

    /// #181 review F2: a send the node drops unread (it stopped) ends the call at once
    /// and says "not read", so the composer keeps the recording.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_send_dropped_unread_ends_the_call_at_once_unread() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move { drop(rx.recv().await) });
        let started = std::time::Instant::now();
        assert_eq!(super::send_file_after_read(&tx, send_of("m1")).await, Ok(false), "a dropped send reads as read");
        assert!(started.elapsed() < std::time::Duration::from_secs(3), "a dropped send held the call {:?}", started.elapsed());
    }

    /// #181 review F2: the node read the file = `true`; a node too busy to read it in
    /// time = `false`, never a success the composer would delete the recording on.
    #[tokio::test(start_paused = true)]
    async fn only_a_read_file_reads_as_read() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            read_signal(rx.recv().await).answer(Ok(()));
            let held = rx.recv().await;
            std::future::pending::<()>().await;
            drop(held);
        });
        assert_eq!(super::send_file_after_read(&tx, send_of("m1")).await, Ok(true), "a read file");
        assert_eq!(super::send_file_after_read(&tx, send_of("m2")).await, Ok(false), "a file the node never read in time");
    }

    /// #181 review F4: two sends with one message id never share a waiter, so the read
    /// of one never releases the other.
    #[tokio::test(start_paused = true)]
    async fn two_sends_with_one_message_id_wait_for_their_own_read() {
        let (tx, mut rx) = tokio::sync::mpsc::channel(4);
        tokio::spawn(async move {
            let first = rx.recv().await;
            read_signal(rx.recv().await).answer(Ok(()));
            std::future::pending::<()>().await;
            drop(first);
        });
        let first = super::send_file_after_read(&tx, send_of("same"));
        let second = async {
            tokio::task::yield_now().await;
            super::send_file_after_read(&tx, send_of("same")).await
        };
        let (first, second) = tokio::join!(first, second);
        assert_eq!(second, Ok(true), "the second send was read");
        assert_eq!(first, Ok(false), "the second send's read released the first");
    }

    /// AR-28 on the send side: a photo whose bytes a receiver would refuse never
    /// leaves (every arm, including the ones that send the original).
    #[test]
    fn a_photo_receivers_would_refuse_is_not_sent() {
        let img = image::RgbaImage::from_fn(64, 48, |x, y| image::Rgba([x as u8, y as u8, 7, 255]));
        let params = super::super::webp_anim::AnimParams::plain(75.0);
        let mut bad = super::super::webp_anim::encode_still(img.as_raw(), 64, 48, &params).unwrap();
        let n = bad.len();
        for b in &mut bad[40..n - 8] {
            *b = 0xFF;
        }
        let q = super::image_convert::WebpQuality::Balanced;
        assert_eq!(
            super::convert_image_data(bad, "webp", q, None, None).err().as_deref(),
            Some(super::UNSENDABLE_IMAGE)
        );
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let (sent, ext, ..) = super::convert_image_data(png, "png", q, None, None).expect("a normal photo is sent");
        assert_eq!(ext, "webp");
        assert!(super::super::image_check::check(&sent).is_ok());
    }

    /// A panorama past WebP's 16383 px side is scaled to fit, not sent as the original.
    #[test]
    fn a_panorama_past_the_side_limit_is_scaled_to_fit() {
        let img = image::RgbaImage::from_fn(17_000, 40, |x, y| image::Rgba([(x % 251) as u8, y as u8, 9, 255]));
        let mut png = Vec::new();
        img.write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png).unwrap();
        let q = super::image_convert::WebpQuality::Balanced;
        let (sent, _, w, h) = super::convert_image_data(png, "png", q, None, None).expect("scaled and sent");
        assert!(w.unwrap() <= 16_383 && h.unwrap() >= 1, "{w:?}x{h:?}");
        assert!(super::super::image_check::check(&sent).is_ok());
    }
    use super::*;

    /// The gossip file relay is gone: any MLS member could arm it for any file id with a
    /// BroadcastMeta, and our next transfer carrying that id went on to that server's
    /// gossip neighbours. Honest gossip transfers never carried the file id, so the
    /// envelope served only that.
    #[test]
    fn a_broadcast_meta_envelope_arms_nothing() {
        let json = r#"{"t":"broadcast_meta","broadcast_id":"b","origin":"o","sid":"s","cid":"c","file_id":"f","ttl":3}"#;
        assert!(serde_json::from_str::<MessageEnvelope>(json).is_err(), "a BroadcastMeta envelope still parses");
    }

    /// One MLS FileHeader for `fid` in `srv`'s #general from `sender` to device "us",
    /// answering an explicit pull so the auto-download setting plays no part.
    async fn deliver_header(
        states: &HashMap<String, ServerState>,
        pending: &mut HashMap<String, PendingFileStream>,
        early: &mut EarlyStreams,
        sender: &str,
        fid: &str,
        path: &str,
        pass: &str,
    ) {
        deliver_header_sized(states, pending, early, sender, fid, 10, &mut DeclinedFiles::default(), path, pass).await;
    }

    /// [`deliver_header`] for a file of `size` bytes.
    #[allow(clippy::too_many_arguments)]
    async fn deliver_header_sized(
        states: &HashMap<String, ServerState>,
        pending: &mut HashMap<String, PendingFileStream>,
        early: &mut EarlyStreams,
        sender: &str,
        fid: &str,
        size: u64,
        declined: &mut DeclinedFiles,
        path: &str,
        pass: &str,
    ) {
        let (tx, _rx) = mpsc::channel(64);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut receipts = HashMap::from([(fid.to_string(), super::super::file_asks::FileReceipt::now(false))]);
        handle_envelope_file_header(
            states, pending, &mut HashMap::new(), early,
            &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &tx,
            "srv", sender.to_string(),
            fid.to_string(), "a.png".into(), "png".into(), "image/png".into(), size, 0, true, None, None,
            Some("m1".into()), Some("srv".into()), Some("srv-general".into()), 1,
            Some("11".repeat(32)), Some("22".repeat(12)), None, None, false, None, None, None,
            &mut receipts, declined, &ws_tx, &HashMap::new(),
            "us", path, pass,
        ).await;
    }

    /// Hollow Share is gone: an MLS header over the send limit registers nothing even
    /// as the answer to our own pull, while the same member's header within it does.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_mls_header_over_the_limit_registers_nothing_even_when_asked() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("big.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let bob = crate::crdt::testkeys::keys(2).1;
        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
            peer_id: bob.clone(), display_name: "m".into(), follow: None, ask: None,
        });
        state.apply_op(&op).unwrap();
        let states = HashMap::from([("srv".to_string(), state)]);
        let (mut pending, mut early) = (HashMap::new(), EarlyStreams::default());
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        deliver_header_sized(&states, &mut pending, &mut early, &bob, "big1", limit + 1, &mut DeclinedFiles::default(), &path, &pass).await;
        assert!(!pending.contains_key("big1"), "an asked-for header over the limit registered a stream");
        deliver_header_sized(&states, &mut pending, &mut early, &bob, "small1", limit, &mut DeclinedFiles::default(), &path, &pass).await;
        assert!(pending.contains_key("small1"), "a header within the limit was refused, so the refusal proves nothing");
    }

    /// Which headers come with no bytes, as their sender decides it.
    #[test]
    fn a_header_without_bytes_is_told_by_its_server() {
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let header = |is_image: bool| PendingFileStream { server_id: "srv".into(), channel_id: "srv-general".into(), is_image, ..pending_header("bob", 1) };
        let bare = |state: &ServerState, overlay: bool, p: &PendingFileStream| {
            let overlays: HashMap<String, gossip::GossipOverlay> =
                overlay.then(|| ("srv".to_string(), gossip::GossipOverlay::new("srv".to_string()))).into_iter().collect();
            pushed_without_bytes(&HashMap::from([("srv".to_string(), state.clone())]), &overlays, p)
        };
        assert!(!bare(&state, false, &header(false)), "a small server streams everything");
        for n in 2..=6 {
            let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
                peer_id: crate::crdt::testkeys::keys(n).1, display_name: "m".into(), follow: None, ask: None,
            });
            state.apply_op(&op).unwrap();
        }
        assert!(bare(&state, false, &header(false)), "the vault takes it");
        assert!(!bare(&state, false, &header(true)), "a picture is streamed");
        assert!(bare(&state, true, &header(true)), "members of a large server pull it");
        for is_image in [true, false] {
            assert!(!bare(&state, true, &PendingFileStream { pushed: false, ..header(is_image) }), "an answer has its bytes");
        }
        assert!(!bare(&state, true, &pending_header("bob", 1)), "a DM");
    }

    /// A file coming over a data channel that dies is asked for again as any cut push is:
    /// not one the person stopped waiting for, and only on its own sender's word.
    #[tokio::test]
    async fn a_file_cut_with_its_data_channel_is_left_to_the_repair() {
        for (stopped, from, asks) in [(false, "bob", 1), (true, "bob", 0), (false, "mallory", 0)] {
            let mut pending = HashMap::from([("f1".to_string(), PendingFileStream { stopped, ..pending_header("bob", 10) })]);
            let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
            let (event_tx, _event_rx) = mpsc::channel(8);
            handle_webrtc_transfer_failed(
                file_stream_id("f1", from, "us"), from.into(), "closed".into(), "us", &mut std::collections::HashSet::new(), &mut WebrtcSends::new(),
                &mut pending, &mut EarlyStreams::default(), &ws_tx, &HashMap::new(), &event_tx, &mut Default::default(), &HashMap::new(), "", "", "",
            ).await;
            assert!(ws_rx.try_recv().is_err(), "asked past the repair's rules");
            let due = super::super::push_repair::PushRepair::default().due(
                &pending, &HashMap::<String, ()>::new(), "us", |_| false, |_| false, |_| false, std::time::Instant::now(),
            );
            assert_eq!(due.len(), asks, "stopped {stopped}, on {from}'s word");
        }
    }

    fn header_with(sender: &str, key: &FileKey) -> PendingFileStream {
        PendingFileStream { aes_key: key.0.to_string(), aes_nonce: key.1.to_string(), ..pending_header(sender, 1) }
    }

    fn key(n: u8) -> FileKey {
        kept_key(Some(&hex::encode([n; 32])), Some(&hex::encode([n; 12])))
    }

    /// The keys a new header replaces are kept for its own sender and file, the push's among
    /// them, each once. A sender that keeps sending headers fills four places and never takes
    /// those of the copies that were under way before.
    #[test]
    fn replaced_keys_are_kept_for_their_sender_and_bounded() {
        let mut pending = HashMap::from([("f1".to_string(), header_with("bob", &key(1)))]);
        assert_eq!(keys_before(&pending, "f1", "bob", Some(key(0))), [key(1), key(0)]);
        assert_eq!(keys_before(&pending, "f1", "mallory", None), [], "another device's header takes them over");
        assert_eq!(keys_before(&pending, "f2", "bob", None), [], "another file's");
        assert_eq!(keys_before(&HashMap::new(), "f1", "bob", Some(kept_key(Some(&"a".repeat(1_000_000)), Some("b")))), [], "no key at all");
        for n in 2..=200 {
            for _ in 0..2 {
                let old_keys = keys_before(&pending, "f1", "bob", (n == 2).then(|| key(0)));
                pending.insert("f1".into(), PendingFileStream { old_keys, ..header_with("bob", &key(n)) });
            }
        }
        assert_eq!(pending["f1"].old_keys.iter().filter(|k| **k != key(200)).cloned().collect::<Vec<_>>(), [key(199), key(1), key(0)]);
        assert!(pending["f1"].old_keys.len() <= OLD_KEYS_KEPT);
        note_stopped(&mut pending, Some(&["f1".to_string()]));
        assert!(pending["f1"].stopped && pending["f1"].old_keys.is_empty(), "a stopped file keeps them");
    }

    /// Bytes under a replaced key land once while the file is wanted, and end the other copy;
    /// in a file expired or deleted here they open nothing, and the keys go.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_replaced_key_opens_bytes_only_while_the_file_is_wanted() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        std::fs::create_dir_all(file_transfer::files_dir()).unwrap();
        let (path, pass) = (tmp.path().join("k.db").to_string_lossy().into_owned(), "ab".repeat(32));
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        super::super::at_rest::reset_for_test();
        super::super::at_rest::init(&path, &pass).expect("ring");
        let enc = crate::vault::pipeline::aes_encrypt(b"photo").unwrap();
        let old = kept_key(Some(&hex::encode(enc.key)), Some(&hex::encode(enc.nonce)));
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, mut events) = mpsc::channel(8);
        for (fid, lands) in [("wanted", true), ("expired", false), ("deleted", false)] {
            store
                .insert_file_metadata(fid, "a.pdf", "pdf", "application/pdf", 5, 0, false, None, None, Some(&format!("mid-{fid}")), "dm", "bob", "bob", false, 1, None, None, None)
                .unwrap();
            if fid == "deleted" {
                store.insert("bob", "x", false, 1, None, None, Some("mid-deleted"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
                store.set_dm_message_hidden("mid-deleted", 5).unwrap();
            }
            if fid == "expired" {
                crate::vault::content_store::ContentStore::open(&path, &pass, &tmp.path().join("vault")).unwrap().mark_file_expired(fid, 1).unwrap();
            }
            let mut pending = HashMap::from([(fid.to_string(), PendingFileStream { old_keys: vec![key(1), old.clone()], ..header_with("bob", &key(2)) })]);
            let mut early = EarlyStreams::default();
            for copy in 0..2 {
                let temp_path = tmp.path().join(format!("{fid}{copy}.tmp"));
                std::fs::write(&temp_path, &enc.ciphertext).unwrap();
                let request = ws_stream_transfer::StreamRequest {
                    kind: ws_stream_transfer::StreamKind::File, id: file_stream_id(fid, "bob", "us"), size: enc.ciphertext.len() as u64, temp_path: temp_path.clone(),
                };
                handle_file_stream_complete(&request, "bob", "us", &mut pending, &mut early, &event_tx, &ws_tx, &HashMap::new(), &path, &pass).await;
                assert_eq!(temp_path.exists(), !lands, "{fid}, copy {copy}");
            }
            let mut landed = 0;
            while let Ok(ev) = events.try_recv() {
                landed += usize::from(matches!(ev, NetworkEvent::FileCompleted { .. }));
            }
            assert_eq!(landed, usize::from(lands), "{fid}: how often it landed");
            assert!(ws_rx.try_recv().is_err(), "{fid}: asked for again");
            assert_eq!(pending.contains_key(fid), !lands, "{fid}: a header is left");
            forget_old_keys(&mut pending, &path, &pass);
            assert!(pending.values().all(|p| p.old_keys.is_empty()), "{fid}: its old keys stay");
        }
        let mut wanted = HashMap::from([("next".to_string(), PendingFileStream { old_keys: vec![old], ..header_with("bob", &key(2)) })]);
        store.insert_file_metadata("next", "a.pdf", "pdf", "application/pdf", 5, 0, false, None, None, Some("mid-next"), "dm", "bob", "bob", false, 1, None, None, None).unwrap();
        forget_old_keys(&mut wanted, &path, &pass);
        assert_eq!(wanted["next"].old_keys.len(), 1, "a file still wanted lost its keys");
    }

    /// A copy no key opens, on its way when the person stopped waiting, asks for nothing; the
    /// same bytes of a file still wanted do.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_stopped_file_is_not_asked_for_again_by_a_late_copy() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("k.db").to_string_lossy().into_owned(), "ab".repeat(32));
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (event_tx, _events) = mpsc::channel(8);
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["bob".to_string()]))]);
        for stopped in [false, true] {
            let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut pending = HashMap::from([("f1".to_string(), PendingFileStream { old_keys: vec![key(1)], ..header_with("bob", &key(2)) })]);
            if stopped {
                note_stopped(&mut pending, Some(&["f1".to_string()]));
            }
            let temp_path = tmp.path().join("copy.tmp");
            std::fs::write(&temp_path, b"no key opens these bytes").unwrap();
            let request = ws_stream_transfer::StreamRequest { kind: ws_stream_transfer::StreamKind::File, id: file_stream_id("f1", "bob", "us"), size: 24, temp_path };
            handle_file_stream_complete(&request, "bob", "us", &mut pending, &mut EarlyStreams::default(), &event_tx, &ws_tx, &rooms, &path, &pass).await;
            assert_eq!(ws_rx.try_recv().is_err(), stopped, "stopped {stopped}: asked for again");
            assert!(pending.contains_key("f1"), "stopped {stopped}: nothing is left a tap could use");
        }
    }

    /// Bytes no key opens, with no ask left to spend, end the wait on the card; with one left
    /// they ask and the card waits on. A data channel that dies says so only for a file the
    /// repair will not ask for.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_file_nothing_asks_for_again_says_so() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("cut.db").to_string_lossy().into_owned(), "ab".repeat(32));
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let (event_tx, mut events) = mpsc::channel(8);
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["bob".to_string()]))]);
        let mut told = || {
            let mut cut = false;
            while let Ok(ev) = events.try_recv() {
                cut |= matches!(ev, NetworkEvent::FileAvailability { state, .. } if state == "cut");
            }
            cut
        };
        for (retry_count, cut) in [(0, false), (FILE_DECRYPT_MAX_RETRIES, true)] {
            let mut pending = HashMap::from([("f1".to_string(), PendingFileStream { retry_count, ..header_with("bob", &key(2)) })]);
            let temp_path = tmp.path().join("cut.tmp");
            std::fs::write(&temp_path, b"no key opens these bytes").unwrap();
            let request = ws_stream_transfer::StreamRequest { kind: ws_stream_transfer::StreamKind::File, id: file_stream_id("f1", "bob", "us"), size: 24, temp_path };
            handle_file_stream_complete(&request, "bob", "us", &mut pending, &mut EarlyStreams::default(), &event_tx, &ws_tx, &rooms, &path, &pass).await;
            assert_eq!(told(), cut, "after {retry_count} retries");
        }
        for (stopped, reasks, cut) in [(false, 0, false), (true, 0, true), (false, FILE_STREAM_REASKS, true)] {
            let mut pending = HashMap::from([("f1".to_string(), PendingFileStream { stopped, reasks, ..pending_header("bob", 10) })]);
            handle_webrtc_transfer_failed(
                file_stream_id("f1", "bob", "us"), "bob".into(), "closed".into(), "us", &mut std::collections::HashSet::new(), &mut WebrtcSends::new(),
                &mut pending, &mut EarlyStreams::default(), &ws_tx, &HashMap::new(), &event_tx, &mut Default::default(), &HashMap::new(), "", "", "",
            ).await;
            assert_eq!(told(), cut, "a dead channel, stopped {stopped}, {reasks} re-asks");
        }
    }

    fn parked_from(who: &str) -> EarlyStream {
        EarlyStream { temp_path: PathBuf::from("/nowhere"), size: 1, sender: who.into(), parked_at: std::time::Instant::now(), displaced: false, tried: false }
    }

    /// Bytes thrown away are remembered for the sender they came from, once, until they come
    /// again.
    #[test]
    fn a_lost_stream_is_remembered_for_its_sender_alone() {
        let mut early = EarlyStreams::default();
        for n in 0..=MAX_EARLY_STREAMS_PER_SENDER {
            park_early_stream(&mut early, format!("s{n}"), parked_from("alice"));
        }
        assert!(!early.take_lost("s1", "alice"), "still here");
        assert!(!early.take_lost("s0", "mallory"), "another device's bytes answer for it");
        assert!(early.take_lost("s0", "alice"));
        assert!(!early.take_lost("s0", "alice"), "it answers twice");
        early.give_up("s1");
        park_early_stream(&mut early, "s1".into(), parked_from("alice"));
        assert!(!early.take_lost("s1", "alice"), "it came again");
        assert!(early.give_up("nothing").is_none() && early.lost.is_empty());
    }

    #[test]
    fn landed_streams_are_bounded() {
        let mut early = EarlyStreams::default();
        for n in 0..LANDED_STREAMS_KEPT * 2 {
            early.note_landed(&format!("s{n}"));
            early.note_landed(&format!("s{n}"));
        }
        assert_eq!(early.landed.len(), LANDED_STREAMS_KEPT);
        assert!(early.landed.contains(&format!("s{}", LANDED_STREAMS_KEPT * 2 - 1)), "the newest went");
    }

    /// A flood of lost streams is bounded and costs only its sender's own.
    #[test]
    fn lost_streams_are_bounded_per_sender_and_in_all() {
        let mut early = EarlyStreams::default();
        let mut lose = |who: &str, id: String| {
            early.insert(id.clone(), parked_from(who));
            early.give_up(&id);
            (early.lost.iter().filter(|(_, s)| s == who).count(), early.lost.len())
        };
        lose("alice", "a".into());
        for n in 0..LOST_STREAMS_PER_SENDER {
            lose("mallory", format!("m{n}"));
        }
        assert_eq!(lose("mallory", "last".into()), (LOST_STREAMS_PER_SENDER, LOST_STREAMS_PER_SENDER + 1));
        for n in 0..LOST_STREAMS_MAX {
            // Many devices of few streams each: the one with the most gives way.
            lose(&format!("d{}", n / 100), format!("d{n}"));
        }
        assert_eq!(early.lost.len(), LOST_STREAMS_MAX);
        assert!(early.take_lost("a", "alice"), "somebody else's flood pushed it out");
        assert!(!early.take_lost("m0", "mallory") && early.take_lost("last", "mallory"), "its newest goes last");
    }

    /// The MLS header arm: a header whose bytes were thrown away says so, for its own sender.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_mls_header_knows_its_bytes_were_lost() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("lost.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (state, owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let states = HashMap::from([("srv".to_string(), state)]);
        for (whose, lost) in [(owner.as_str(), true), ("mallory", false)] {
            let (mut pending, mut early) = (HashMap::new(), EarlyStreams::default());
            let id = file_stream_id("f1", &owner, "us");
            early.insert(id.clone(), parked_from(whose));
            early.give_up(&id);
            deliver_header(&states, &mut pending, &mut early, &owner, "f1", &path, &pass).await;
            assert_eq!(pending["f1"].lost, lost, "bytes that came from {whose}");
        }
        // What was thrown away was a push we had declined: the answer's bytes are to come.
        let (mut pending, mut early, mut declined) = (HashMap::new(), EarlyStreams::default(), DeclinedFiles::default());
        let id = file_stream_id("f1", &owner, "us");
        declined.insert("f1", &owner, key(7));
        declined.lift("f1");
        early.insert(id.clone(), parked_from(&owner));
        early.give_up(&id);
        deliver_header_sized(&states, &mut pending, &mut early, &owner, "f1", 10, &mut declined, &path, &pass).await;
        assert!(!pending["f1"].lost, "a declined push marks the answer lost");
        assert_eq!(pending["f1"].old_keys, [key(7)], "the push may still land");
        assert!(!early.take_lost(&id, &owner), "the mark waits for the next header");
    }

    /// The MLS header arm keeps what the held header says of its file, and a copy of one the
    /// person stopped waiting for is a push, which lands nowhere off screen.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_mls_header_keeps_a_stopped_file_stopped() {
        let _g = super::super::resolver::test_lock();
        let _screen = super::super::on_screen::OnScreenReset;
        super::super::on_screen::set_channels_on_screen([]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("stop.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (state, owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let states = HashMap::from([("srv".to_string(), state)]);
        for (stopped, asked, lands) in [(false, false, true), (true, false, false), (true, true, true)] {
            let held = PendingFileStream { stopped, reasks: 2, pushed: false, ..pending_header(&owner, 10) };
            let mut pending = HashMap::from([("f1".to_string(), held)]);
            let (tx, _rx) = mpsc::channel(64);
            let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
            let mut receipts: HashMap<_, _> = asked.then(|| ("f1".to_string(), super::super::file_asks::FileReceipt::now(false))).into_iter().collect();
            handle_envelope_file_header(
                &states, &mut pending, &mut HashMap::new(), &mut EarlyStreams::default(),
                &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &tx,
                "srv", owner.clone(),
                "f1".into(), "a.png".into(), "png".into(), "image/png".into(), 10, 0, true, None, None,
                Some("m1".into()), Some("srv".into()), Some("srv-general".into()), 1,
                Some("11".repeat(32)), Some("22".repeat(12)), None, None, false, None, None, None,
                &mut receipts, &mut DeclinedFiles::default(), &ws_tx, &HashMap::new(),
                "us", &path, &pass,
            ).await;
            let now = &pending["f1"];
            assert_eq!(now.aes_key == "11".repeat(32), lands, "stopped {stopped}, asked {asked}: whether the new header took its place");
            assert_eq!((now.stopped, now.reasks), (stopped, 2), "stopped {stopped}, asked {asked}: forgotten with the new header");
        }
    }

    /// A push the card gate refuses past the cut leaves the pull's receipt and its
    /// decline pin alone, so the asked holder's answer still passes the auto-download
    /// gate; a push that passes every gate spends them.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn a_refused_mls_push_keeps_the_pull_receipt() {
        use crate::crdt::authority::{AuthorityView, ViewEntry};
        use crate::crdt::testkeys::keys;
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("pull.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        drop(crate::storage::MessageStore::open(&path, &pass).unwrap());
        let (mut state, owner) = crate::crdt::testkeys::owned_state("srv", "S", 20);
        let auth = crate::identity::roster::Authority { key: "k".into(), counted: [keys(21).1].into(), ..Default::default() };
        let mut view = AuthorityView::judging();
        view.insert(owner.clone(), ViewEntry { key: Some("k".into()), auth: Some(auth) });
        state.authority = std::sync::Arc::new(view);
        state.cut = true;
        let states = HashMap::from([("srv".to_string(), state)]);
        let digest = super::super::post_proof::file_meta_digest("f1", "image/png", true, None, None, None);
        let card = super::super::post_proof::Change { sid: "srv", cid: "srv-general", signer: &owner, mid: "m1", at: 1, kind: super::super::post_proof::ChangeKind::FileMeta { digest: &digest } };
        let (tx, _rx) = mpsc::channel(64);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let (mut pending, mut early) = (HashMap::new(), EarlyStreams::default());
        let mut receipts = HashMap::from([("f1".to_string(), super::super::file_asks::FileReceipt::now(false))]);
        let mut declined = DeclinedFiles::default();
        declined.insert("f1", "someone", no_key());
        for meta_dev in [None, super::super::post_proof::sign_change(&keys(21).0, &card)] {
            let proven = meta_dev.is_some();
            handle_envelope_file_header(
                &states, &mut pending, &mut HashMap::new(), &mut early,
                &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &tx,
                "srv", owner.clone(),
                "f1".into(), "a.png".into(), "png".into(), "image/png".into(), 10, 0, true, None, None,
                Some("m1".into()), Some("srv".into()), Some("srv-general".into()), 1,
                Some("11".repeat(32)), Some("22".repeat(12)), None, None, false, None, None, meta_dev,
                &mut receipts, &mut declined, &ws_tx, &HashMap::new(),
                "us", &path, &pass,
            ).await;
            assert_eq!(pending.contains_key("f1"), proven, "only the proven card registers a stream");
            assert_eq!(receipts.contains_key("f1"), !proven, "the receipt is spent only by a push that passes");
            assert_eq!(declined.contains("f1"), !proven, "the decline pin clears only for a push that passes");
        }
    }

    /// S10: bytes the media budget took come back only on a tap. A push and a sweep's
    /// receipt leave the evicted card as it is (no stream); a tap's receipt refills it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn s10_an_evicted_row_refills_only_on_a_tapped_receipt() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("evicted.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let bob = crate::crdt::testkeys::keys(2).1;
        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
            peer_id: bob.clone(), display_name: "b".into(), follow: None, ask: None,
        });
        state.apply_op(&op).unwrap();
        let states = HashMap::from([("srv".to_string(), state)]);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.insert_file_metadata(
            "f1", "a.png", "png", "image/png", 10, 0, true, None, None, Some("m1"),
            "channel", "srv:srv-general", &bob, false, 1, None, None, None,
        ).unwrap();
        let bytes = tmp.path().join("f1.png");
        std::fs::write(&bytes, b"done").unwrap();
        store.mark_file_complete("f1", &bytes.to_string_lossy()).unwrap();
        assert!(store.mark_file_evicted("f1", &bytes.to_string_lossy(), 5).unwrap());
        drop(store);

        let header = |receipt: Option<bool>| {
            let (states, bob, path, pass) = (&states, bob.clone(), path.clone(), pass.clone());
            async move {
                let (tx, mut rx) = mpsc::channel(64);
                let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
                let mut receipts: super::super::file_asks::FileReceipts = receipt
                    .map(|t| ("f1".to_string(), super::super::file_asks::FileReceipt::now(t)))
                    .into_iter()
                    .collect();
                let mut pending = HashMap::new();
                handle_envelope_file_header(
                    states, &mut pending, &mut HashMap::new(), &mut EarlyStreams::default(),
                    &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &tx,
                    "srv", bob,
                    "f1".into(), "a.png".into(), "png".into(), "image/png".into(), 10, 0, true, None, None,
                    Some("m1".into()), Some("srv".into()), Some("srv-general".into()), 1,
                    Some("11".repeat(32)), Some("22".repeat(12)), None, None, false, None, None, None,
                    &mut receipts, &mut DeclinedFiles::default(), &ws_tx, &HashMap::new(),
                    "us", &path, &pass,
                ).await;
                drop(tx);
                let mut events = Vec::new();
                while let Some(ev) = rx.recv().await {
                    events.push(ev);
                }
                (pending.contains_key("f1"), events)
            }
        };
        let declined = |events: &[NetworkEvent]| events.iter().any(|e| matches!(e, NetworkEvent::FileFailed { error, .. } if error == "auto_download_off"));

        let (stream, events) = header(None).await;
        assert!(!stream && declined(&events), "a push refilled an evicted file");
        let (stream, events) = header(Some(false)).await;
        assert!(!stream && declined(&events), "a sweep's pull refilled an evicted file");
        let (stream, _) = header(Some(true)).await;
        assert!(stream, "a tap must bring the bytes back");
    }

    /// A receipt-less header for an evicted file while a stream for it is pending
    /// (`pushed`, `tapped`), sent by bob (a member, the author) or a stranger: the events
    /// it raised and who the pending stream names afterwards.
    async fn s10_receiptless_header(pushed: bool, tapped: bool, stranger: bool) -> (Vec<NetworkEvent>, Option<String>) {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("evicted.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let bob = crate::crdt::testkeys::keys(2).1;
        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
            peer_id: bob.clone(), display_name: "b".into(), follow: None, ask: None,
        });
        state.apply_op(&op).unwrap();
        let states = HashMap::from([("srv".to_string(), state)]);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.insert_file_metadata(
            "f1", "a.png", "png", "image/png", 10, 0, true, None, None, Some("m1"),
            "channel", "srv:srv-general", &bob, false, 1, None, None, None,
        ).unwrap();
        let bytes = tmp.path().join("f1.png");
        std::fs::write(&bytes, b"done").unwrap();
        store.mark_file_complete("f1", &bytes.to_string_lossy()).unwrap();
        assert!(store.mark_file_evicted("f1", &bytes.to_string_lossy(), 5).unwrap());
        drop(store);

        let (tx, mut rx) = mpsc::channel(64);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut receipts = super::super::file_asks::FileReceipts::new();
        let mut pending = HashMap::from([("f1".to_string(), PendingFileStream { pushed, tapped, ..pending_header(&bob, 10) })]);
        let from = if stranger { crate::crdt::testkeys::keys(3).1 } else { bob.clone() };
        handle_envelope_file_header(
            &states, &mut pending, &mut HashMap::new(), &mut EarlyStreams::default(),
            &crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[9; 32]), &tx,
            "srv", from,
            "f1".into(), "a.png".into(), "png".into(), "image/png".into(), 10, 0, true, None, None,
            Some("m1".into()), Some("srv".into()), Some("srv-general".into()), 1,
            Some("11".repeat(32)), Some("22".repeat(12)), None, None, false, None, None, None,
            &mut receipts, &mut DeclinedFiles::default(), &ws_tx, &HashMap::new(),
            "us", &path, &pass,
        ).await;
        drop(tx);
        let mut events = Vec::new();
        while let Some(ev) = rx.recv().await {
            events.push(ev);
        }
        (events, pending.get("f1").map(|p| p.sender.clone()))
    }

    async fn s10_receiptless_header_declined(pushed: bool, tapped: bool) -> bool {
        let (events, _) = s10_receiptless_header(pushed, tapped, false).await;
        events.iter().any(|e| matches!(e, NetworkEvent::FileFailed { error, .. } if error == "auto_download_off"))
    }

    /// A tap admitted the stream (its receipt was spent by the first header);
    /// the decrypt-fail safety re-request asks again WITHOUT a receipt, and its answer
    /// must still land, as it does for any file. A pushed stream proves no tap.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn s10_a_tapped_refill_keeps_its_admitted_stream() {
        let _g = super::super::resolver::test_lock();
        assert!(!s10_receiptless_header_declined(false, true).await, "the re-request a tapped refill's own stream sent was declined as a push");
        assert!(s10_receiptless_header_declined(true, false).await, "a pushed stream refilled an evicted file without a tap");
        assert!(
            s10_receiptless_header_declined(false, false).await,
            "a stream a sweep's or sync's ask let in refilled an evicted file without a tap",
        );
    }

    /// A tap's stream opens no door around the owner gate: a stranger's header for the
    /// evicted file is refused before the refill gate is asked.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn s10_a_tapped_stream_never_skips_the_owner_gate() {
        let _g = super::super::resolver::test_lock();
        let (events, sender) = s10_receiptless_header(false, true, true).await;
        assert!(events.is_empty(), "a stranger's header got past the owner gate: {} events", events.len());
        assert_eq!(sender, Some(crate::crdt::testkeys::keys(2).1), "the tap's stream still names its sender");
    }

    /// The Olm and push header arms run the same gate before anything else: the
    /// unit test above drives only the MLS handler.
    #[test]
    fn file_header_gate_stays_wired() {
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let read = |f: &str| std::fs::read_to_string(node.join(f)).expect("read node source");
        let (swarm, fetch) = (read("swarm.rs"), read("fetch.rs"));
        let arm = |src: &str, from: &str, to: &str| {
            let start = src.find(from).unwrap_or_else(|| panic!("missing {from}"));
            let end = src[start..].find(to).unwrap_or_else(|| panic!("missing {to}"));
            src[start..start + end].to_string()
        };
        let olm = arm(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {", "requested_file_receipts");
        assert!(olm.contains("file_handler::file_header_refused("), "swarm.rs: the Olm header arm skips the gate");
        // S10: both arms ask the owner gate first, then the refill gate with the one tap predicate.
        for (name, src, from) in [
            ("swarm.rs", &swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {"),
            ("file_handler.rs", &read("file_handler.rs"), "pub(crate) async fn handle_envelope_file_header("),
        ] {
            let body = arm(src, from, "let auto_ok = ");
            let owner = body.find("file_header_refused(").unwrap_or_else(|| panic!("{name}: no owner gate"));
            let refill = body.find("evicted_refill_refused(").unwrap_or_else(|| panic!("{name}: no refill gate"));
            assert!(owner < refill, "{name}: the refill gate runs before the owner gate");
            assert!(body[refill..].contains("tap_admitted("), "{name}: the refill gate skips the tap predicate");
        }
        // A refused answer to our pull leaves the ask in flight, so the sweep moves it on.
        let spent = arm(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {", "requested_file_receipts.remove(&fid)");
        for gate in ["file_handler::header_meta_judged(", "header_size_refused(", "is_muted(", "live_channel_change_refusal(", "is_channel_media_only(", "blocklist::is_blocked("] {
            assert!(spent.contains(gate), "swarm.rs: the Olm header arm ends a pull before {gate}");
        }
        let retired = arm(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {", "file_asks::retire(");
        assert!(retired.contains("requested_file_receipts.remove(&fid)"), "swarm.rs: the Olm header arm ends a pull before its gates");
        assert!(retired.contains("declined_file_ids.lift(&fid)"), "swarm.rs: the Olm header arm un-declines without lift");
        assert!(retired.contains("meta_dev, asked.then_some(fid.as_str()),"), "swarm.rs: a header we did not ask for is judged by the proof we keep");
        assert!(read("file_handler.rs").contains("&meta_digest, meta_dev, None)"), "file_handler.rs: an MLS push is judged by the proof we keep");
        let push = arm(&fetch, "fn handle_file_header(", "inline_bytes.is_some()");
        assert!(push.contains("file_header_refused_in_fetch(") && push.contains("file_bytes_on_disk("), "fetch.rs: the push header skips the gate");
        let blob_arm = arm(&fetch, "inner.blob.is_some() => 'blob: {", "handle_file_header(");
        assert!(blob_arm.contains("file_header_refused_in_fetch("), "fetch.rs: the push blob header is kept before its gate");
        let push = arm(&fetch, "fn file_header_refused_in_fetch(", "\n}");
        assert!(push.contains("file_handler::file_header_refused(") && push.contains("header_claim_refused("), "fetch.rs: the push gate skips the owner or claim check");
        let sized = arm(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {", "insert_file_metadata(");
        assert!(sized.contains("file_handler::header_size_refused("), "A-T06: the Olm header arm skips the size gate");
        assert!(push.contains("header_size_refused("), "A-T06: the push header skips the size gate");
        let mls_arm = |to: &str| arm(&read("file_handler.rs"), "pub(crate) async fn handle_envelope_file_header(", to);
        assert!(mls_arm("\n}\n").contains("declined_file_ids.lift(&fid)"), "file_handler.rs: the MLS header arm un-declines without lift");
        for to in ["requested_file_receipts.remove(&fid)", "declined_file_ids.lift(&fid)"] {
            let before = mls_arm(to);
            for gate in ["file_header_refused(", "mls_file_header_exceeds_cap(", "mls_file_header_dropped(", "header_meta_judged("] {
                assert!(before.contains(gate), "file_handler.rs: the MLS header arm reaches {to} before {gate}");
            }
        }
        let mls = arm(&read("file_handler.rs"), "fn mls_file_header_exceeds_cap(", "\n}");
        assert!(mls.contains("header_size_refused("), "A-T06: the MLS header skips the size gate");
    }

    /// A-T06: one size gate for every header arm. Inline bytes are judged by their
    /// encoded length before anything decodes them, whatever size the header claims.
    #[test]
    fn header_size_gate_judges_inline_bytes_before_decoding() {
        let none = HashMap::new();
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        let b64_len = |ciphertext: u64| (ciphertext.div_ceil(3) * 4) as usize;
        assert_eq!(header_size_refused(&none, None, limit, false, b64_len(limit + 16), false), None);
        assert_eq!(header_size_refused(&none, None, limit + 1, false, 0, false), Some("the file is over the size limit"));
        assert_eq!(header_size_refused(&none, None, limit + 1, false, 0, true), Some("the file is over the size limit"), "an explicit pull is exempt");
        let one_group_over = b64_len(limit + 16) + 4;
        assert_eq!(
            header_size_refused(&none, None, 1, false, one_group_over, false),
            Some("the inline bytes are over the size limit"),
            "A-T06: inline bytes past the limit under a claimed size of 1",
        );
    }

    /// W2: a storage node delivers an unasked DM card of any size (its bytes never ride a
    /// header), never a channel card, never to an explicit pull (HOL-SEC-270), and its
    /// inline bytes face the limit like any header's.
    #[test]
    fn a_channel_node_only_header_stays_refused() {
        let none = HashMap::new();
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        assert_eq!(header_size_refused(&none, None, limit + 1, true, 0, false), None, "a node-pinned DM card lands");
        assert_eq!(header_size_refused(&none, None, limit + 1, true, 0, true), Some("the file is over the size limit"), "a pull takes no node exemption");
        assert_eq!(
            header_size_refused(&none, Some("srv"), limit + 1, true, 0, false),
            Some("the file is over the size limit"),
            "phase 1 keeps no channel file on a storage node",
        );
        let over = ((limit + 16).div_ceil(3) * 4) as usize + 4;
        assert_eq!(header_size_refused(&none, None, limit + 1, true, over, false), Some("the inline bytes are over the size limit"));
        // The MLS arm, channels only, never asks for the exemption.
        let src = std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node/file_handler.rs"))
            .expect("read source")
            .replace("\r\n", "\n");
        let start = src.find("fn mls_file_header_exceeds_cap(").expect("the MLS size gate");
        let mls = &src[start..start + src[start..].find("\n}").expect("its end")];
        assert!(mls.contains("header_size_refused(server_states, Some(server_id), size, false, 0, explicit_pull)"), "the MLS header arm asks for no node exemption");
    }

    /// Hollow Share is gone, so nothing over the send limit lands, asked for or not
    /// (HOL-SEC-270): a push is held to the server's limit where it is lower, an explicit
    /// pull to the send limit, so a limit lowered later strands no older file and a
    /// raised one lifts nothing.
    #[test]
    fn an_explicit_pull_takes_no_size_exemption() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        let mb: u64 = 1024 * 1024;
        let server = |limit_mb: u64| {
            let mut state = ServerState::new("srv".into(), "S".into(), "owner".into());
            state.settings.insert("max_file_size_mb".into(), AdminLwwReg::new(limit_mb.to_string(), HlcTimestamp::zero(""), 0));
            HashMap::from([("srv".to_string(), state)])
        };
        let send = file_transfer::DEFAULT_MAX_FILE_SIZE;
        let none = HashMap::new();
        assert!(header_size_refused(&none, None, send + 1, false, 0, true).is_some(), "a DM pull over the send limit landed");
        let lowered = server(10);
        assert!(header_size_refused(&lowered, Some("srv"), 20 * mb, false, 0, false).is_some(), "a push over the server limit landed");
        assert_eq!(header_size_refused(&lowered, Some("srv"), 20 * mb, false, 0, true), None, "a lowered limit stranded an older file");
        assert!(header_size_refused(&lowered, Some("srv"), send + 1, false, 0, true).is_some(), "a pull over the send limit landed");
        let raised = server(100);
        assert_eq!(header_size_refused(&raised, Some("srv"), send, false, 0, false), None);
        assert!(header_size_refused(&raised, Some("srv"), send + 1, false, 0, false).is_some(), "a raised server limit lifted the send limit for a push");
        assert!(header_size_refused(&raised, Some("srv"), 50 * mb, false, 0, true).is_some(), "a raised server limit lifted the send limit for a pull");
        assert_eq!(file_size_limit(&raised, Some("srv")), send, "a raised server limit lifted the send limit");
        assert_eq!(file_size_limit(&lowered, Some("srv")), 10 * mb);
        assert_eq!(file_size_limit(&raised, None), send);
    }

    fn pending_header(sender: &str, size: u64) -> PendingFileStream {
        PendingFileStream {
            aes_key: String::new(), aes_nonce: String::new(), file_name: "a.bin".into(), ext: "bin".into(),
            sender: sender.into(), server_id: String::new(), channel_id: String::new(), message_id: String::new(),
            is_image: false, width: None, height: None, retry_count: 0, size, pushed: true, tapped: false, stale_push: None,
            stopped: false, reasks: 0, since: std::time::Instant::now(),
            lost: false,
            soon: false,
            old_keys: Vec::new(),
        }
    }

    /// Every member's post can decline a file, so the set stays bounded, and a flood
    /// from one sender gives up its own oldest entries, never another sender's.
    #[test]
    fn declined_files_stay_bounded_and_a_flood_evicts_its_own() {
        let mut d = DeclinedFiles::default();
        d.insert("honest-1", "alice", no_key());
        d.insert("honest-2", "alice", no_key());
        let flood = DeclinedFiles::CAP * 3;
        for i in 0..flood {
            d.insert(&format!("flood-{i}"), "mallory", no_key());
        }
        assert_eq!(d.files.len(), DeclinedFiles::CAP, "the declined set grew past its cap");
        assert!(d.contains("honest-1") && d.contains("honest-2"), "a flood evicted another sender's entries");
        assert!(!d.contains("flood-0") && d.contains(&format!("flood-{}", flood - 1)), "the flood kept its oldest");
        assert!(d.remove("honest-1") && !d.contains("honest-1") && !d.remove("honest-1"));
        d.insert("flood-0", "mallory", no_key());
        assert_eq!(d.files.len(), DeclinedFiles::CAP, "a removal's room went unused");
        assert!(d.owed.len() <= DeclinedFiles::CAP, "the owed pushes outgrew the declined set");
    }

    fn no_key() -> FileKey {
        Default::default()
    }

    /// An ask remembers a declined push only while its bytes are still owed, names only
    /// the device that pushed, answers once, and stays bounded under a flood.
    #[test]
    fn a_lifted_decline_remembers_only_an_owed_push_once() {
        let mut d = DeclinedFiles::default();
        d.insert("owed", "alice-dev", no_key());
        d.insert("arrived", "alice-dev", no_key());
        d.note_discarded("arrived");
        d.lift("owed");
        d.lift("arrived");
        d.lift("never-declined");
        assert!(!d.contains("owed") && !d.contains("arrived"), "a lift left the decline pin on");
        assert!(d.take_lifted("arrived", "alice-dev").is_none(), "a push whose bytes were deleted is still owed");
        assert!(d.take_lifted("never-declined", "alice-dev").is_none());
        assert!(d.take_lifted("owed", "bob-dev").is_none(), "another device's bytes are not the push's");
        assert!(d.take_lifted("owed", "alice-dev").is_some());
        assert!(d.take_lifted("owed", "alice-dev").is_none(), "a lift answered twice");

        d.insert("again", "alice-dev", no_key());
        d.lift("again");
        d.insert("again", "alice-dev", no_key());
        assert!(d.take_lifted("again", "alice-dev").is_none(), "a fresh decline kept the older lift");

        d.insert("honest", "alice-dev", no_key());
        d.lift("honest");
        for i in 0..DeclinedFiles::CAP * 2 {
            let f = format!("flood-{i}");
            d.insert(&f, "mallory-dev", no_key());
            d.lift(&f);
        }
        assert_eq!(d.lifted.len(), DeclinedFiles::CAP, "the lifted set grew past its cap");
        assert!(d.take_lifted("honest", "alice-dev").is_some(), "a flood evicted another sender's lift");
    }

    /// A channel push cut mid-stream is asked for again only while its channel is on
    /// screen; a DM push and an asked file as before.
    #[test]
    fn a_cut_channel_push_is_asked_again_only_on_screen() {
        let _screen = super::super::on_screen::OnScreenReset;
        let dm = pending_header("alice", 1);
        let mut channel = pending_header("alice", 1);
        channel.server_id = "srv".into();
        channel.channel_id = "general".into();
        super::super::on_screen::set_channels_on_screen([("srv".to_string(), "other".to_string())]);
        assert!(!pushed_stream_may_reask(&channel), "a push for a channel off screen was asked for again");
        assert!(pushed_stream_may_reask(&dm), "a DM push is asked for again");
        super::super::on_screen::set_channels_on_screen([("srv".to_string(), "general".to_string())]);
        assert!(pushed_stream_may_reask(&channel));
        channel.pushed = false;
        assert!(!pushed_stream_may_reask(&channel), "an answered ask rides its ask, not the push");
    }

    /// A header answering our ask is no push, and neither is a later copy of it; a
    /// push stays one until an ask of ours is answered.
    #[test]
    fn a_header_is_a_push_only_when_nobody_asked() {
        let mut earlier = pending_header("alice", 1);
        assert!(header_is_push(false, None));
        assert!(!header_is_push(true, None));
        assert!(header_is_push(false, Some(&earlier)));
        assert!(!header_is_push(true, Some(&earlier)));
        earlier.pushed = false;
        assert!(!header_is_push(false, Some(&earlier)), "a re-sent answer turned into a push");
    }

    /// A cut stream is asked for again a few times: one somebody asked for whatever is on
    /// screen, a push by its own rule also after we asked for it again ourselves. "Stop
    /// waiting" ends that, and pressing Download starts it anew.
    #[test]
    fn a_cut_stream_is_asked_for_again_by_what_it_is() {
        let _screen = super::super::on_screen::OnScreenReset;
        super::super::on_screen::set_channels_on_screen([]);
        let mut held = HashMap::from([("f".to_string(), PendingFileStream { server_id: "srv".into(), channel_id: "general".into(), ..pending_header("alice", 1) })]);
        assert!(!cut_stream_may_reask(&held["f"], false), "a push for a channel off screen");
        assert!(cut_stream_may_reask(&held["f"], true), "a push somebody asked for since");
        held.get_mut("f").unwrap().reasks = 1;
        assert!(header_is_push(true, held.get("f")), "asked for again by ourselves, a push past the gate became an ask");

        note_asked_by_hand(&mut held, "f", false);
        assert!(cut_stream_may_reask(&held["f"], false) && !header_is_push(true, held.get("f")), "an asked file is not asked for again");
        held.get_mut("f").unwrap().reasks = FILE_STREAM_REASKS - 1;
        assert!(cut_stream_may_reask(&held["f"], false));
        held.get_mut("f").unwrap().reasks += 1;
        assert!(!cut_stream_may_reask(&held["f"], true), "asked for without end");

        note_asked_by_hand(&mut held, "f", false);
        assert!(cut_stream_may_reask(&held["f"], false) && stream_let_in(held.get("f")), "a press counts for nothing");
        held.get_mut("f").unwrap().stopped = true;
        assert!(!cut_stream_may_reask(&held["f"], true) && !stream_let_in(held.get("f")), "a stopped file goes on");
        note_asked_by_hand(&mut held, "f", false);
        assert!(stream_let_in(held.get("f")) && !stream_let_in(None), "a stopped file cannot be asked for");
    }

    /// A sender that came back is asked again for the files it had announced and not begun,
    /// never for one that was announced or asked for since: that one is on its way.
    #[test]
    fn only_what_was_announced_before_a_return_is_asked_for_again() {
        let back = std::time::Instant::now();
        let earlier = back - std::time::Duration::from_secs(1);
        let header = |sender: &str, since| PendingFileStream { since, ..pending_header(sender, 1) };
        let mut held = HashMap::from([
            ("left".to_string(), header("alice", earlier)),
            ("begun".to_string(), header("alice", earlier)),
            ("fresh".to_string(), header("alice", back)),
            ("other".to_string(), header("bob", earlier)),
        ]);
        let streams = HashMap::from([(file_stream_id("begun", "alice", "us"), ())]);
        assert_eq!(headers_left_without_bytes(&held, &streams, "alice", back, "us"), ["left"]);
        note_asked_by_hand(&mut held, "left", false);
        assert!(headers_left_without_bytes(&held, &streams, "alice", back, "us").is_empty(), "asked for by hand a moment ago");
    }

    /// A file that is expired or deleted here, or in a channel this device may not read or
    /// does not show, is not asked for again when its stream dies.
    #[test]
    fn a_file_we_have_no_use_for_is_not_asked_for_again() {
        use super::super::age_gate::{phone_process_for_test, Platform};
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(&tmp.path().join("r.db").to_string_lossy(), &"ab".repeat(32)).unwrap();
        let mut state = ServerState::new("srv".into(), "S".into(), "owner".into());
        let general = state.channels.keys().next().expect("a new server has a channel").clone();
        let on = crate::crdt::admin_lww::AdminLwwReg::new("true".to_string(), crate::crdt::hlc::HlcTimestamp::zero(""), 0);
        state.settings.insert(crate::crdt::limits::nsfw_key("adult"), on);
        let servers = HashMap::from([("srv".to_string(), state)]);
        let refused = |fid: &str, kind: &str, context: &str, us: &str| {
            store
                .insert_file_metadata(fid, "a.pdf", "pdf", "application/pdf", 1, 0, false, None, None, Some(&format!("mid-{fid}")), kind, context, "alice", false, 1, None, None, None)
                .unwrap();
            if fid == "deleted" {
                store.insert("alice", "x", false, 1, None, None, Some("mid-deleted"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
                store.set_dm_message_hidden("mid-deleted", 5).unwrap();
            }
            let mut meta = store.get_file_metadata(fid).unwrap().unwrap();
            meta.expired_at = (fid == "expired").then_some(1);
            reask_refused(&store, &servers, us, &meta, false)
        };
        let channel = format!("srv:{general}");
        super::super::age_gate::init_settled(&store, ["srv"].into_iter());
        assert_eq!(refused("dm", "dm", "alice", "owner"), None);
        assert_eq!(refused("channel", "channel", &channel, "owner"), None);
        assert!(refused("expired", "dm", "alice", "owner").is_some());
        assert!(refused("deleted", "dm", "alice", "owner").is_some());
        assert!(refused("stranger", "channel", &channel, "mallory").is_some(), "a channel we may not read");
        assert!(refused("left", "channel", "gone:general", "owner").is_some(), "a server we hold no more");
        assert!(refused("nsfw", "channel", "srv:adult", "owner").is_some(), "a channel this device does not show");
        let _phone = phone_process_for_test(Platform::Ios);
        assert_eq!(refused("phone", "channel", &channel, "owner"), None, "SETUP a server known not to be 18+");
        super::super::age_gate::unsettle(&store, "srv");
        assert!(refused("hidden", "channel", &channel, "owner").is_some(), "a server the age gate hides here");
    }

    /// Bytes the media budget took are asked for again only for a tap, and a node-only file
    /// never: no peer may bring it.
    #[test]
    fn e16mg2_an_evicted_or_node_only_file_is_not_asked_for_again() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(&tmp.path().join("e.db").to_string_lossy(), &"ab".repeat(32)).unwrap();
        let state = ServerState::new("srv".into(), "S".into(), "owner".into());
        let channel = format!("srv:{}", state.channels.keys().next().expect("a new server has a channel"));
        let servers = HashMap::from([("srv".to_string(), state)]);
        super::super::age_gate::init_settled(&store, ["srv"].into_iter());
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        for (fid, size, kind, context) in [("evicted", 1, "channel", channel.as_str()), ("large", limit + 1, "dm", "alice")] {
            store
                .insert_file_metadata(fid, "a.pdf", "pdf", "application/pdf", size, 0, false, None, None, None, kind, context, "alice", false, 1, None, None, None)
                .unwrap();
        }
        let refused = |fid: &str, tapped: bool| reask_refused(&store, &servers, "owner", &store.get_file_metadata(fid).unwrap().unwrap(), tapped);
        assert_eq!((refused("evicted", false), refused("large", true)), (None, None), "SETUP plain rows");
        store.mark_file_complete("evicted", "/x/evicted.pdf").unwrap();
        assert!(store.mark_file_evicted("evicted", "/x/evicted.pdf", 5).unwrap(), "SETUP the budget took it");
        assert!(store.mark_file_node_only("large", limit).unwrap(), "SETUP a node-only card");
        assert!(refused("evicted", false).is_some(), "asked for again though nobody tapped for it");
        assert_eq!(refused("evicted", true), None, "a tap's file never came back");
        assert!(refused("large", true).is_some(), "a peer is asked for a node-only file");
    }

    /// "Stop waiting" and "Clear downloads" withdraw the tap with the wait, so a header that
    /// comes all the same refills no evicted file, and only a new tap lets one in.
    #[test]
    fn e16mg2_stopping_withdraws_the_tap() {
        let tapped = || PendingFileStream { pushed: false, tapped: true, ..pending_header("alice", 1) };
        let mut held = HashMap::from([("a".to_string(), tapped()), ("b".to_string(), tapped())]);
        note_stopped(&mut held, Some(&["a".to_string()]));
        assert!(held["a"].stopped && !tap_admitted(&held, "a") && !header_is_tap(None, held.get("a")), "a stopped file is still a tap's");
        assert!(!held["b"].stopped && tap_admitted(&held, "b"), "another file was stopped too");
        note_asked_by_hand(&mut held, "a", false);
        assert!(!held["a"].stopped && !tap_admitted(&held, "a"), "a sweep brought the tap back");
        note_asked_by_hand(&mut held, "a", true);
        assert!(tap_admitted(&held, "a"), "a new tap counts for nothing");
        note_stopped(&mut held, None);
        assert!(held.values().all(|p| p.stopped && !p.tapped), "clearing everything left one");
    }

    /// Each transfer of a file streams under its own id: another file, sender or receiver
    /// is another id, both ends derive the same one, it is never a shard stream's id, and
    /// it has the one shape the stream lanes take for a file.
    #[test]
    fn each_file_transfer_has_its_own_stream_id() {
        let fid = "ab".repeat(32);
        let id = file_stream_id(&fid, "alice", "bob");
        assert_eq!(id, file_stream_id(&fid, "alice", "bob"), "the two ends derive different ids");
        assert!(ws_stream_transfer::is_stream_id(&id), "{id:?}");
        let mut seen = std::collections::HashSet::from([id.clone()]);
        for other in [
            file_stream_id(&"cd".repeat(32), "alice", "bob"),
            file_stream_id(&fid, "carol", "bob"),
            file_stream_id(&fid, "alice", "carol"),
            file_stream_id(&fid, "bob", "alice"),
            file_stream_id(&fid, "alic", "ebob"),
            file_stream_id(&format!("{fid}alice"), "", "bob"),
        ] {
            assert!(seen.insert(other), "two transfers share a stream id");
        }
        for si in 0..8u16 {
            assert_ne!(id, super::super::vault_ops::shard_stream_id(&fid, si, "alice", "bob"), "a file stream id is a shard's");
        }
        assert_ne!(id, fid, "the stream id names the file");
        for (fid, from, to) in [("../../x", "a/b", "C:\\x"), ("é", "", "")] {
            assert!(ws_stream_transfer::is_stream_id(&file_stream_id(fid, from, to)));
        }
    }

    /// A stream completes only the file whose header its own sender gave us, for the id
    /// that sender derives for us; a declined push is found the same way.
    #[test]
    fn a_stream_completes_only_the_file_its_senders_header_names() {
        let (f1, f2) = ("f1".repeat(32), "f2".repeat(32));
        let headers = HashMap::from([(f1.clone(), pending_header("bob", 10)), (f2.clone(), pending_header("carol", 10))]);
        assert_eq!(file_of_stream(&headers, &file_stream_id(&f1, "bob", "us"), "bob", "us"), Some(f1.clone()));
        assert_eq!(file_of_stream(&headers, &file_stream_id(&f2, "carol", "us"), "carol", "us"), Some(f2.clone()));
        assert_eq!(file_of_stream(&headers, &file_stream_id(&f1, "carol", "us"), "carol", "us"), None, "bytes for bob's header from carol");
        assert_eq!(file_of_stream(&headers, &file_stream_id(&f1, "bob", "us"), "carol", "us"), None, "carol replayed bob's stream id");
        assert_eq!(file_of_stream(&headers, &file_stream_id(&f1, "bob", "sibling"), "bob", "us"), None, "a stream meant for another device");
        assert_eq!(file_of_stream(&headers, &f1, "bob", "us"), None, "a stream under the bare file id");
        let mut declined = DeclinedFiles::default();
        declined.insert(&f1, "bob", no_key());
        assert_eq!(declined_stream(&declined, &file_stream_id(&f1, "bob", "us"), "bob", "us"), Some(f1.clone()));
        assert_eq!(declined_stream(&declined, &file_stream_id(&f2, "bob", "us"), "bob", "us"), None);
    }

    /// A data-channel send streams from a temp of its own, so it outlives the caller's
    /// source; a repeat of a transfer still on its data channel rides the relay, so the
    /// temp a running send reads is never replaced under it.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // HOLLOW_DATA_DIR is process-global
    async fn a_data_channel_send_owns_its_temp_and_a_repeat_rides_the_relay() {
        use ws_stream_transfer::StreamKind;
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let (event_tx, mut events) = mpsc::channel(8);
        let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["bob".to_string()]))]);
        let webrtc = std::collections::HashSet::from(["bob".to_string()]);
        let mut sends = HashMap::new();
        let id = file_stream_id(&"f1".repeat(32), "us", "bob");

        let first = tmp.path().join("first.tmp");
        std::fs::write(&first, b"first ciphertext").unwrap();
        stream_to_peer(&ws_tx, "us", &rooms, &webrtc, &mut sends, &event_tx, "bob", &StreamKind::File, &id, &first, 16, ws_stream_transfer::RelayRank::Member, None).await;
        std::fs::remove_file(&first).unwrap();
        let Ok(NetworkEvent::WebRtcSendFile { transfer_id, file_path, .. }) = events.try_recv() else {
            panic!("the send never went to the data channel");
        };
        assert_eq!(transfer_id, id);
        assert_ne!(PathBuf::from(&file_path), first, "the send streams from its caller's temp");
        assert_eq!(std::fs::read(&file_path).ok().as_deref(), Some(&b"first ciphertext"[..]), "the send's temp went with its source");

        let again = tmp.path().join("again.tmp");
        std::fs::write(&again, b"second ciphertext").unwrap();
        stream_to_peer(&ws_tx, "us", &rooms, &webrtc, &mut sends, &event_tx, "bob", &StreamKind::File, &id, &again, 17, ws_stream_transfer::RelayRank::Member, None).await;
        assert!(events.try_recv().is_err(), "a repeat went to the data channel while the first send runs");
        assert_eq!(std::fs::read(&file_path).ok().as_deref(), Some(&b"first ciphertext"[..]), "the running send's temp was rewritten");
        let relayed = tokio::time::timeout(std::time::Duration::from_secs(5), ws_rx.recv()).await;
        assert!(matches!(relayed, Ok(Some(super::super::ws_client::WsCommand::SendBinaryDirect { .. }))), "the repeat never rode the relay");
        assert_eq!(sends.get(&id).map(|s| s.path.clone()), Some(PathBuf::from(&file_path)));

        handle_webrtc_send_complete(id.clone(), &mut sends);
        assert!(!std::path::Path::new(&file_path).exists(), "a finished send left its temp");
    }

    /// A send whose data channel failed rides the relay at the rank it was admitted
    /// at: a member's ask stays inside the caps, our own send stays outside them.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // HOLLOW_DATA_DIR is process-global
    async fn a_data_channel_send_falls_back_to_the_relay_at_its_own_rank() {
        use ws_stream_transfer::{RelayRank, StreamKind};
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let (event_tx, _events) = mpsc::channel(8);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["bob".to_string()]))]);
        let us = "fallback_rank_us";
        // Held, so the short stream is still there to look at.
        ws_stream_transfer::pause_relay_streams(us, true);
        for rank in [RelayRank::Member, RelayRank::Own] {
            let mut webrtc = std::collections::HashSet::from(["bob".to_string()]);
            let mut sends = HashMap::new();
            let id = file_stream_id(&format!("{rank:?}").repeat(16), us, "bob");
            let src = tmp.path().join("fallback.tmp");
            std::fs::write(&src, b"ciphertext").unwrap();
            stream_to_peer(&ws_tx, us, &rooms, &webrtc, &mut sends, &event_tx, "bob", &StreamKind::File, &id, &src, 10, rank, None).await;
            assert!(sends.contains_key(&id), "the send never went to the data channel");
            handle_webrtc_transfer_failed(
                id.clone(), "bob".to_string(), "closed".to_string(), us, &mut webrtc, &mut sends,
                &mut HashMap::new(), &mut EarlyStreams::default(), &ws_tx, &rooms, &event_tx, &mut Default::default(), &HashMap::new(), "", "", "",
            ).await;
            assert_eq!(ws_stream_transfer::relay_stream_rank(us, &id), Some(rank), "the fallback changed the send's rank");
            ws_stream_transfer::end_relay_streams_to(us, "bob");
        }
        ws_stream_transfer::pause_relay_streams(us, false);
    }

    /// MR-3 (HOL-SEC-270 meets the node exemption): a node-only card's header declares a size
    /// past the send limit, and no stream for it, pushed or asked, may declare more than the limit.
    #[test]
    fn mr3_a_node_only_header_never_raises_a_stream_ceiling() {
        use ws_stream_transfer::StreamKind;
        let node_sized = 4 * file_transfer::DEFAULT_MAX_FILE_SIZE;
        let mut tapped = pending_header("bob", node_sized);
        tapped.pushed = false;
        tapped.tapped = true;
        let headers = HashMap::from([("pushed".to_string(), pending_header("bob", node_sized)), ("tapped".to_string(), tapped)]);
        let send_limit = file_transfer::DEFAULT_MAX_FILE_SIZE + AES_GCM_TAG;
        for fid in ["pushed", "tapped"] {
            let id = file_stream_id(fid, "bob", "us");
            let ceiling = stream_ceiling(&StreamKind::File, &id, "bob", "us", &headers, &HashMap::new(), &HashMap::new());
            assert_eq!(ceiling, send_limit, "{fid}: a node-sized header raised the stream ceiling");
        }
    }

    /// A-F7: what a stream may declare follows what we expect of it: its own header's
    /// size, never past the send limit (a file we asked for too, HOL-SEC-270), a link
    /// snapshot only from the device that offered it. A file stream names its file by
    /// the id its sender derives for us.
    #[test]
    fn a_stream_ceiling_follows_the_header_the_ask_or_the_link() {
        use ws_stream_transfer::StreamKind;
        let headers = HashMap::from([
            ("hdr".to_string(), pending_header("bob", 10 << 20)),
            ("big".to_string(), pending_header("bob", 100 << 20)),
        ]);
        let link = LinkSnapshotState {
            passphrase: zeroize::Zeroizing::new("k".into()),
            sender: "bob".into(),
            device: zeroize::Zeroizing::new(Vec::new()),
        };
        let links = HashMap::from([("link_ab".to_string(), link)]);
        let now = std::time::Instant::now();
        let ask = |device: &str| super::super::file_asks::PendingFileAsk {
            context: super::super::file_asks::FileAskContext::Dm { peer: "bob-master".into() },
            sender: "bob-master".into(),
            asked: std::collections::HashSet::from([device.to_string()]),
            in_flight: Some((device.to_string(), now)),
            negatives: Vec::new(),
            first_asked_at: now,
            last_asked_at: now.into(),
            node: Default::default(),
            tapped: false,
        };
        let asks = HashMap::from([("asked".to_string(), ask("bob"))]);
        let ceiling = |kind: &StreamKind, id: &str, from: &str| {
            stream_ceiling(kind, id, from, "us", &headers, &asks, &links)
        };
        // A file stream from `from` carrying `fid`, as `from` derives its id for us.
        let file = |fid: &str, from: &str| ceiling(&StreamKind::File, &file_stream_id(fid, from, "us"), from);
        let send_limit = file_transfer::DEFAULT_MAX_FILE_SIZE + 16;
        assert_eq!(file("hdr", "bob"), (10 << 20) + 16);
        assert_eq!(file("big", "bob"), send_limit, "a held header outran the send limit");
        assert_eq!(file("hdr", "mallory"), send_limit, "another device rode bob's header");
        assert_eq!(
            ceiling(&StreamKind::File, &file_stream_id("hdr", "bob", "us"), "mallory"),
            send_limit,
            "another device replayed bob's stream id",
        );
        assert_eq!(
            ceiling(&StreamKind::File, &file_stream_id("hdr", "bob", "sibling"), "bob"),
            send_limit,
            "bob's stream to another device took the size of his header to us",
        );
        assert_eq!(ceiling(&StreamKind::File, "hdr", "bob"), send_limit, "a stream under the bare file id");
        assert_eq!(file("asked", "bob"), send_limit, "the device we asked declared past the send limit before its header");
        assert_eq!(file("asked", "mallory"), send_limit, "a device we never asked, for a file we pull");
        assert_eq!(file("unknown", "mallory"), send_limit);
        let label = |fid: &str, from: &str| stream_file_label(&file_stream_id(fid, from, "us"), from, "us", &headers, &asks);
        assert_eq!(label("hdr", "bob").as_deref(), Some("hdr"));
        assert_eq!(label("asked", "bob").as_deref(), Some("asked"));
        assert_eq!(label("hdr", "mallory"), None, "progress shown for a stream nobody expects");
        assert_eq!(ceiling(&StreamKind::LinkSnapshot, "link_ab", "bob"), u64::MAX);
        assert_eq!(ceiling(&StreamKind::LinkSnapshot, "link_ab", "mallory"), 0, "another device's link snapshot");
        assert_eq!(ceiling(&StreamKind::LinkSnapshot, "link_xy", "bob"), 0, "a link we never registered");
        let shard = ceiling(&StreamKind::Shard { shard_index: 0 }, "x", "bob");
        assert!(shard > send_limit && shard < send_limit + 64 * 1024, "{shard}");
    }

    /// A-F7, A-T20: a completed stream with no header yet parks, but one sender holds
    /// at most its share and pays with its own oldest, and past the byte budget the
    /// heaviest sender pays, so another peer's early arrival outlives the flood.
    #[test]
    fn early_streams_cap_each_sender_and_evict_its_own_oldest() {
        let base = std::time::Instant::now();
        let parked = |who: &str, size: u64, n: u64| EarlyStream {
            displaced: false,
            temp_path: PathBuf::from(format!("{who}_{n}.tmp")),
            size,
            sender: who.into(),
            parked_at: base + std::time::Duration::from_millis(n),
            tried: false,
        };
        let mut early = EarlyStreams::default();
        assert!(park_early_stream(&mut early, "bob-0".into(), parked("bob", 10, 0)).is_empty());
        let mut evicted = Vec::new();
        for n in 1..=20 {
            evicted.extend(park_early_stream(&mut early, format!("mal-{n}"), parked("mallory", 10, n)));
        }
        let oldest: Vec<PathBuf> = (1..=4).map(|n| PathBuf::from(format!("mallory_{n}.tmp"))).collect();
        assert_eq!(evicted, oldest, "A-T20: a sender kept more than its share, or paid with the wrong ones");
        assert_eq!(early.values().filter(|s| s.sender == "mallory").count(), MAX_EARLY_STREAMS_PER_SENDER);

        let big = MAX_EARLY_STREAM_BYTES / 4;
        let mut evicted = Vec::new();
        for n in 21..=26 {
            evicted.extend(park_early_stream(&mut early, format!("mal-{n}"), parked("mallory", big, n)));
        }
        let held: u64 = early.values().map(|s| s.size.max(EARLY_STREAM_MIN_CHARGE)).sum();
        assert!(held <= MAX_EARLY_STREAM_BYTES, "A-T20: {held} bytes parked past the budget");
        assert!(evicted.iter().all(|p| p.to_string_lossy().starts_with("mallory_")), "{evicted:?}");
        assert!(early.contains_key("bob-0"), "A-T20: another sender's early arrival paid for the flood");

        let replaced = park_early_stream(&mut early, "bob-0".into(), parked("bob", 10, 30));
        assert_eq!(replaced, vec![PathBuf::from("bob_0.tmp")], "a re-parked id leaked its old temp");

        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let direct_park = ["early_file_streams", ".insert("].concat();
        for f in ["file_handler.rs", "swarm.rs"] {
            let src = std::fs::read_to_string(node.join(f)).expect("read node source");
            assert!(!src.contains(&direct_park), "A-T20: {f} parks a stream past park_early_stream");
        }
    }

    /// H1, H2, H6: a FileHeader registers the key its file's bytes decrypt under,
    /// so it lands only from the file's owner (or a holder we asked), only from a
    /// member who can read the channel, and never for bytes already on disk. Each
    /// refused header is a well-formed MLS header from its own sender.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn authz_file_header_delivers_only_for_its_owner() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("hdr.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let (bob, mallory, stranger) = (
            crate::crdt::testkeys::keys(2).1,
            crate::crdt::testkeys::keys(3).1,
            crate::crdt::testkeys::keys(4).1,
        );
        for id in [&bob, &mallory] {
            let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
                peer_id: id.clone(),
                display_name: "m".into(),
                follow: None,
                ask: None,
            });
            state.apply_op(&op).unwrap();
        }
        let states = HashMap::from([("srv".to_string(), state)]);
        let store = || crate::storage::MessageStore::open(&path, &pass).unwrap();
        store().insert_file_metadata(
            "f1", "a.png", "png", "image/png", 10, 0, true, None, None, Some("m1"),
            "channel", "srv:srv-general", &bob, false, 1, None, None, None,
        ).unwrap();
        let mut pending = HashMap::new();
        let mut early = EarlyStreams::default();

        deliver_header(&states, &mut pending, &mut early, &mallory, "f1", &path, &pass).await;
        assert!(!pending.contains_key("f1"), "a member registered a key for Bob's file");
        deliver_header(&states, &mut pending, &mut early, &stranger, "f2", &path, &pass).await;
        assert!(!pending.contains_key("f2"), "a non-member registered a key in the channel");
        assert!(
            file_header_refused(&store(), &states, "f1", Some("srv"), Some("srv-general"), &mallory, true).is_none(),
            "the holder we asked answers for Bob's file",
        );
        // HOL-SEC-286: a server whose leave waits on its restore takes no file in.
        crate::node::settled_out::with_kept_leaves(async {
            assert!(crate::node::settled_out::Desk::default().keep_leave(&store(), "srv"));
            assert_eq!(
                file_header_refused(&store(), &states, "f1", Some("srv"), Some("srv-general"), &mallory, true),
                Some("our leave of the server waits for its restore"),
            );
        })
        .await;
        let _ = store().delete_setting("leave_pending:srv");

        deliver_header(&states, &mut pending, &mut early, &bob, "f1", &path, &pass).await;
        assert_eq!(pending.remove("f1").map(|p| (p.sender, p.size)), Some((bob.clone(), 10)), "A-F7: the header's size bounds its stream");

        // Bytes that beat Bob's header wait under the stream it names, and bytes of his
        // stream to another device under that one; the header tries only its own at once.
        let parked = |name: &str| {
            let temp = tmp.path().join(name);
            std::fs::write(&temp, b"ciphertext").unwrap();
            EarlyStream { temp_path: temp, size: 10, sender: bob.clone(), parked_at: std::time::Instant::now(), displaced: false, tried: false }
        };
        let (named, other) = (file_stream_id("f1", &bob, "us"), file_stream_id("f1", &bob, "sibling"));
        early.insert(named.clone(), parked("named.tmp"));
        early.insert(other.clone(), parked("other.tmp"));
        deliver_header(&states, &mut pending, &mut early, &bob, "f1", &path, &pass).await;
        assert!(pending.contains_key("f1"), "nothing is left that could still bring the file");
        assert!(
            early.get(&named).expect("bytes its key cannot open were dropped, not held for their own header").tried,
            "Bob's header never tried the bytes that came before it",
        );
        deliver_header(&states, &mut pending, &mut early, &bob, "f1", &path, &pass).await;
        assert!(pending.contains_key("f1") && !early.contains_key(&named), "bytes a second key fails are kept");
        early.insert(named.clone(), parked("named.tmp"));
        pending.clear();

        let bytes = tmp.path().join("f1.png");
        std::fs::write(&bytes, b"done").unwrap();
        store().mark_file_complete("f1", &bytes.to_string_lossy()).unwrap();
        deliver_header(&states, &mut pending, &mut early, &bob, "f1", &path, &pass).await;
        assert!(!pending.contains_key("f1"), "a completed file took a new key");
        assert!(
            !early.contains_key(&named) && !tmp.path().join("named.tmp").exists(),
            "the header of a completed file left its own stream's early bytes behind",
        );
        assert!(early.contains_key(&other), "a header took another device's stream as its own");
    }

    // w2-c
    /// A header for a message this device cleared stores no card and takes no key.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn w2c_a_cleared_messages_header_registers_nothing() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("hdr.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let bob = crate::crdt::testkeys::keys(2).1;
        let op = state.create_op(crate::crdt::operations::CrdtPayload::MemberAdded {
            peer_id: bob.clone(), display_name: "m".into(), follow: None, ask: None,
        });
        state.apply_op(&op).unwrap();
        let states = HashMap::from([("srv".to_string(), state)]);
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        store.insert_channel_message("srv", "srv-general", &bob, "a file", false, 1, None, None, Some("m1"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
        store.clear_channel_history(10_000).unwrap();
        let (mut pending, mut early) = (HashMap::new(), EarlyStreams::default());
        deliver_header(&states, &mut pending, &mut early, &bob, "f9", &path, &pass).await;
        assert!(!pending.contains_key("f9"), "a cleared message's file took a key");
        assert!(store.get_file_metadata("f9").unwrap().is_none(), "a cleared message's file card was stored");
    }

    /// A-D2: a card riding a signed item must describe the file its committed id
    /// hashes from, so a sync responder cannot rename or resize someone's file.
    #[test]
    fn authz_a_synced_card_cannot_relabel_a_committed_file() {
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let store = crate::storage::MessageStore::open(
            &tmp.path().join("s.db").to_string_lossy(), &"ab".repeat(32),
        ).unwrap();
        let sha = super::super::file_commit::sha256_hex(b"invoice");
        let fid = super::super::file_commit::file_id_for(&super::super::file_commit::FileCommit {
            author: "bob", mid: "m1", size: 7, sha256: &sha, name: "invoice.pdf", ext: "pdf", vthumb: None,
        });
        let card = super::super::types::SyncFileMetaItem { dev: None, blob: None, vm: None,
            fid: fid.clone(), name: "invoice.pdf".into(), ext: "pdf".into(), mime: "application/pdf".into(),
            size: 7, img: false, w: None, h: None, mid: Some("m1".into()), ts: 1, sender: "bob".into(),
            vthumb: None, thumb: None, sha256: Some(sha.clone()),
        };
        let lands = |fm: &super::super::types::SyncFileMetaItem, mid: &str, author: &str| {
            synced_file_meta(&store, Some(fm), Some(&fid), Some(mid), author, "s:c").is_some()
        };
        assert!(lands(&card, "m1", "bob"));
        let renamed = super::super::types::SyncFileMetaItem { name: "invoice.exe".into(), ..card.clone() };
        assert!(!lands(&renamed, "m1", "bob"), "a renamed card");
        let resized = super::super::types::SyncFileMetaItem { size: 8, ..card.clone() };
        assert!(!lands(&resized, "m1", "bob"), "a resized card");
        let bare = super::super::types::SyncFileMetaItem { sha256: None, ..card.clone() };
        assert!(!lands(&bare, "m1", "bob"), "a card without its hash");
        assert!(!lands(&card, "m1", "mallory"), "another author's item");
        assert!(!lands(&card, "m2", "bob"), "another message");
    }

    /// C-FILES-03: when the encoder cannot read a photo, the original used to go out
    /// with its Exif GPS. Every arm now strips it, a photo nothing can clean is
    /// refused, and since AR-28 one that receivers could not decode does not leave.
    #[test]
    fn a_photo_the_encoder_cannot_read_still_leaves_without_its_gps() {
        use super::super::media_strip::fixtures::{jpeg_with_gps, LOCATION};
        let mut jpeg = jpeg_with_gps(6);
        // SOF3, lossless coding: valid markers the encoder refuses to decode, and so
        // does every receiver's image check.
        let sof = jpeg.windows(4).position(|w| w == [0xFF, 0xC0, 0x00, 0x11]).expect("baseline frame header");
        jpeg[sof + 1] = 0xC3;
        assert!(image_convert::convert_to_webp_with_quality(&jpeg, image_convert::WebpQuality::Balanced).is_err());
        assert_eq!(
            convert_image_data(jpeg, "jpg", image_convert::WebpQuality::Balanced, None, None).err().as_deref(),
            Some(UNSENDABLE_IMAGE),
            "nothing leaves, so no GPS leaves either"
        );

        // Every GIF takes the animation encoder, so the last arm only ever meets
        // a `.gif` holding something else.
        let (misnamed, ext, ..) =
            convert_image_data(jpeg_with_gps(1), "gif", image_convert::WebpQuality::Balanced, None, None).unwrap();
        assert_eq!(ext, "gif");
        assert!(!misnamed.windows(LOCATION.len()).any(|w| w == LOCATION), "a photo named .gif is cleaned too");

        assert_eq!(
            convert_image_for_send(b"not a picture".to_vec(), "png", image_convert::WebpQuality::Balanced, None, None).err(),
            Some(super::super::media_strip::REFUSED.to_string()),
            "a photo nothing can clean is refused, not sent as it is",
        );
    }

    /// HOL-SEC-283: only the names whose every arm re-encodes or strips skip
    /// the send read's clean; every other file (an `.svg`, a `.heics`, no name)
    /// is cleaned by what its bytes are.
    #[test]
    fn only_converted_photos_skip_the_send_reads_clean() {
        for ext in ["png", "jpg", "jpeg", "bmp", "webp", "gif", "PNG"] {
            assert!(converts_as_image(&ext.to_lowercase()), "{ext}");
        }
        for ext in ["svg", "heic", "heics", "jfif", "mpo", "mp4", "qt", "insv", "bin", "", "pdf"] {
            assert!(!converts_as_image(ext), "{ext}");
        }
    }

    /// HOL-SEC-267: a GIF the encoder cannot read whose kept block runs past
    /// the end is refused on the photo path; 0.14's strip panicked on it.
    #[test]
    fn a_gif_the_strip_refuses_is_not_sent() {
        use super::super::media_strip::fixtures::gifs_with_a_kept_block_past_the_end;
        for gif in gifs_with_a_kept_block_past_the_end() {
            assert_eq!(
                convert_image_for_send(gif, "gif", image_convert::WebpQuality::Balanced, None, None).err(),
                Some(super::super::media_strip::REFUSED.to_string()),
            );
        }
    }

    /// FILE-2 regression. The auto-download exemption is the one way a pushed
    /// transfer writes bytes in a conversation the user gated, so it has to name a
    /// real voice note: flag, filename, extension and size all have to agree.
    #[test]
    fn voice_exemption_requires_flag_name_ext_and_size() {
        // The auto-download conf is process-global; this is the same lock the
        // harness tests take, so the two families cannot cross each other's
        // settings under a threaded `cargo test`.
        let _g = super::super::resolver::test_lock();
        const SMALL: u64 = 90 * 1024; // a real 30-second note

        // The genuine article, in both filename shapes the recorder produces.
        assert!(
            is_voice_note_exempt(SMALL, "voice_1730000000000_12345.ogg", "ogg", true),
            "the recorder's own temp basename is a voice note",
        );
        assert!(
            is_voice_note_exempt(SMALL, "Voice message.ogg", "ogg", true),
            "the display name is a voice note",
        );
        assert!(
            is_voice_note_exempt(SMALL, "voice_1.ogg", "OGG", true),
            "the extension compare is case-insensitive",
        );
        assert!(
            is_voice_note_exempt(VOICE_NOTE_MAX_BYTES, "voice_1.ogg", "ogg", true),
            "the ceiling itself is still a note",
        );

        // (a) The flag and the name say voice, the extension says executable.
        assert!(
            !is_voice_note_exempt(SMALL, "voice_1.ogg", "exe", true),
            "a voice-flagged header with a non-ogg extension is not a note",
        );
        // (b) Flag, name and extension all agree, the size does not.
        assert!(
            !is_voice_note_exempt(VOICE_NOTE_MAX_BYTES + 1, "voice_1.ogg", "ogg", true),
            "one byte over the ceiling is not a note",
        );
        assert!(
            !is_voice_note_exempt(34 * 1024 * 1024, "voice_1.ogg", "ogg", true),
            "a 34 MB push is not a note however it is flagged",
        );
        // (c) The name alone no longer buys the exemption: `voice` is a
        // sender-chosen field, and so is the filename.
        assert!(
            !is_voice_note_exempt(SMALL, "Voice message.ogg", "ogg", false),
            "the filename alone does not make a note",
        );
        assert!(
            !is_voice_note_exempt(SMALL, "payload.ogg", "ogg", true),
            "the flag alone does not make a note",
        );

        // And the whole gate, through the exemption and around it.
        let key = "dm:12D3KooW-file2-unit";
        set_auto_download_conf(0, HashMap::new()); // never, globally
        assert!(
            auto_download_allows(SMALL, "voice_1.ogg", "ogg", key, true),
            "a genuine note still rides through a global never",
        );
        assert!(
            !auto_download_allows(SMALL, "voice_1.ogg", "exe", key, true),
            "a forged voice flag does not",
        );
        assert!(
            !auto_download_allows(SMALL, "holiday.png", "png", key, false),
            "an ordinary push does not",
        );

        set_auto_download_conf(AUTO_DOWNLOAD_DEFAULT_MB, HashMap::new()); // the default, on
        assert!(
            auto_download_allows(SMALL, "holiday.png", "png", key, false),
            "an ordinary push rides through a permissive threshold",
        );
        assert!(
            !auto_download_allows(200 * 1024 * 1024, "movie.mkv", "mkv", key, false),
            "and stops at it",
        );

        // Leave the default behind for the rest of the suite.
        set_auto_download_conf(AUTO_DOWNLOAD_DEFAULT_MB, HashMap::new());
    }

    /// HOL-SEC-117: a shard landing for a download whose other copies fail their manifest
    /// hands the download back for a fresh pull instead of failing it for good: refuted
    /// copies deleted here, unvouched ones left to the pull, which knows our placements.
    #[tokio::test]
    async fn a_failed_rebuild_hands_back_a_fresh_pull() {
        use crate::vault::content_store::{ContentStore, StorageTier, content_id, shard_key};
        let tmp = crate::test_tmp::tempdir().unwrap();
        let db = tmp.path().join("vault.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let vault = tmp.path().join("vault");
        let (tx, _rx) = mpsc::channel(8);
        let manifest = |cid: &str, shard_hashes: Vec<String>| crate::vault::pipeline::VaultManifest {
            content_id: cid.to_string(),
            encryption_key: "00".repeat(32),
            nonce: "00".repeat(12),
            original_size: 40,
            k: 3,
            m: 2,
            shard_count: 5,
            file_name: "a.bin".into(),
            mime_type: "application/octet-stream".into(),
            storage_tier: "standard".into(),
            created_at: 1,
            creator_peer_id: "creator".into(),
            channel_id: "srv-general".into(),
            message_id: String::new(),
            shard_hashes,
        };
        let ciphertext = b"an erasure-coded ciphertext long enough to split in three".to_vec();
        let cid = content_id(&ciphertext);
        let shards = crate::vault::erasure::encode(&ciphertext, 3, 2, &cid).unwrap();
        let rebuild = async |cid: &str| {
            let cs = ContentStore::open(&db, &pass, &vault).unwrap();
            attempt_vault_reconstruction(cs, &mut HashMap::new(), &tx, cid, "srv".into(), 3, &db, &pass).await
        };
        let cs = ContentStore::open(&db, &pass, &vault).unwrap();

        // No hashes to tell which copy is bad: the fresh pull sorts them out.
        cs.save_manifest("srv", "srv-general", &manifest(&cid, Vec::new())).unwrap();
        for si in 0..2u16 {
            cs.store_shard("srv", &cid, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        cs.store_shard("srv", &cid, 2, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        let repull = rebuild(&cid).await;
        assert!(
            repull.is_some_and(|r| r.content_id == cid && r.refuted.is_none()),
            "HOL-SEC-117: a rebuild that failed on unvouched copies was not pulled afresh",
        );
        assert!(
            (0..3u16).all(|si| cs.has_shard(&shard_key(&cid, si)).unwrap()),
            "a stream completion deleted unvouched copies without knowing which we hold for others",
        );

        // Hashes no rebuild proved: the copy they refute stays (it may be the real one), and
        // the download waits for the answer asked for in its place, staged beside it.
        let pinned = "e1".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest(&pinned, shards.iter().map(|s| content_id(s)).collect())).unwrap();
        cs.store_shard("srv", &pinned, 0, 3, 2, 0, StorageTier::Standard, &shards[0]).unwrap();
        cs.store_shard("srv", &pinned, 1, 3, 2, 0, StorageTier::Standard, b"planted").unwrap();
        assert!(rebuild(&pinned).await.is_none(), "a copy only an unproven pin refutes was pulled afresh");
        assert!(cs.has_shard(&shard_key(&pinned, 0)).unwrap() && cs.has_shard(&shard_key(&pinned, 1)).unwrap(), "an unproven pin deleted a held copy");

        // Every copy is the one its manifest pins: a failed rebuild is not theirs to pull again.
        let vouched = "e2".repeat(32);
        cs.save_manifest("srv", "srv-general", &manifest(&vouched, shards.iter().map(|s| content_id(s)).collect())).unwrap();
        for si in 0..3u16 {
            cs.store_shard("srv", &vouched, si, 3, 2, 0, StorageTier::Standard, &shards[si as usize]).unwrap();
        }
        assert!(rebuild(&vouched).await.is_none(), "a rebuild that failed on vouched copies was pulled again");
        assert!((0..3u16).all(|si| cs.has_shard(&shard_key(&vouched, si)).unwrap()), "a vouched copy was deleted");
    }

    /// C-FILES-04: only a placeholder-sized WebP reaches the store; its pixels are
    /// judged again where they cross to Dart (`peer_thumb_for_display`).
    #[test]
    fn a_header_thumb_must_be_a_placeholder_sized_webp() {
        let b64 = |b: &[u8]| base64::engine::general_purpose::STANDARD.encode(b);
        let still = |w: u32, h: u32| {
            let img = image::RgbaImage::from_pixel(w, h, image::Rgba([40, 90, 160, 255]));
            let mut png = Vec::new();
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut std::io::Cursor::new(&mut png), image::ImageFormat::Png)
                .unwrap();
            image_convert::convert_to_webp_preview(&png, 4096).unwrap().0
        };

        let blur = b64(&still(32, 24));
        assert_eq!(accept_header_thumb(Some(blur.clone()), true, "image/png"), Some(blur));
        let poster = b64(&still(400, 225));
        assert!(accept_header_thumb(Some(poster), false, "video/mp4").is_some());

        let png = {
            let mut out = Vec::new();
            image::DynamicImage::new_rgba8(8, 8)
                .write_to(&mut std::io::Cursor::new(&mut out), image::ImageFormat::Png)
                .unwrap();
            out
        };
        // VP8X header declaring a 4000x4000 canvas over a few bytes.
        let mut huge = b"RIFF\x40\x00\x00\x00WEBPVP8X\x0a\x00\x00\x00".to_vec();
        huge.extend_from_slice(&[0, 0, 0, 0, 0x9F, 0x0F, 0, 0x9F, 0x0F, 0]);
        for refused in [b64(&png), b64(&still(600, 300)), b64(&huge), "not base64!".to_string()] {
            assert!(accept_header_thumb(Some(refused.clone()), true, "image/png").is_none(), "{refused:.40}");
        }
        assert!(accept_header_thumb(Some(b64(&still(32, 24))), false, "application/pdf").is_none());
    }

    // r1-vcchat107-review

    /// #107 review: an MLS file header into a voice room whose chat is off is dropped,
    /// like a muted member's, so no card key or bytes land for a post every receiver
    /// refuses.
    #[test]
    fn review_mls_file_header_into_a_closed_voice_room_is_dropped() {
        let _g = super::super::resolver::test_lock();
        use crate::crdt::operations::CrdtPayload;
        let (mut state, _owner) = crate::crdt::testkeys::owned_state("srv", "S", 1);
        let bob = crate::crdt::testkeys::keys(2).1;
        let vc = crate::node::new_channel_id("srv");
        for payload in [
            CrdtPayload::MemberAdded { peer_id: bob.clone(), display_name: "b".into(), follow: None, ask: None },
            CrdtPayload::ChannelAdded { channel_id: vc.clone(), name: "vc".into(), category: None, channel_type: "voice".into() },
        ] {
            let op = state.create_op(payload);
            state.apply_op(&op).unwrap();
        }
        let open = HashMap::from([("srv".to_string(), state.clone())]);
        assert!(
            !mls_file_header_moderation_dropped(&open, "srv", &bob, &Some(vc.clone()), "image/png", true, &None),
            "control: an open voice room takes the file",
        );
        let op = state.create_op(CrdtPayload::ChannelVoiceChatChanged {
            channel_id: vc.clone(), mode: crate::crdt::server_state::VoiceChat::Off,
        });
        state.apply_op(&op).unwrap();
        assert!(!state.channel_chat_open(&vc), "fixture: the room's chat is off");
        let closed = HashMap::from([("srv".to_string(), state)]);
        assert!(
            mls_file_header_moderation_dropped(&closed, "srv", &bob, &Some(vc.clone()), "image/png", true, &None),
            "an MLS file header landed in a voice room whose chat is off",
        );
    }

    /// #107 review: the Olm FileHeader arm in swarm.rs asks the closed-chat rung too.
    #[test]
    fn review_olm_file_header_arm_asks_the_closed_chat_rung() {
        let path = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node").join("swarm.rs");
        let swarm = std::fs::read_to_string(path).unwrap().replace("\r\n", "\n");
        let start = swarm.find("Ok(MessageEnvelope::FileHeader { inner }) => {").expect("Olm FileHeader arm");
        let end = start + swarm[start..].find("let ctx_type").expect("end of the gate block");
        let arm = &swarm[start..end];
        assert!(
            arm.contains("channel_chat_open(") || arm.contains("live_channel_change_refusal("),
            "swarm.rs: the Olm FileHeader arm takes a file into a voice room whose chat is off",
        );
    }

    /// Automatic downloads are on or off: an old stored size reads as on, at the send
    /// limit, and only "0" turns them off.
    #[test]
    fn a_stored_auto_download_size_reads_as_on_or_off() {
        assert_eq!(AUTO_DOWNLOAD_DEFAULT_MB as u64 * 1024 * 1024, file_transfer::DEFAULT_MAX_FILE_SIZE);
        for stored in [None, Some("169"), Some("2048"), Some("34"), Some("5"), Some("junk")] {
            assert_eq!(auto_download_mb_from_setting(stored), AUTO_DOWNLOAD_DEFAULT_MB, "{stored:?}");
        }
        assert_eq!(auto_download_mb_from_setting(Some("0")), 0);
        assert_eq!(auto_download_mb_from_setting(Some(" 0 ")), 0);
    }

    /// HOL-SEC-270: a held file over the send limit is never served, judged by the
    /// size we recorded and by the bytes on disk alike, so neither can carry it out.
    #[test]
    fn a_held_file_over_the_send_limit_is_not_served() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        let small = tmp.path().join("small.bin");
        std::fs::write(&small, b"hello").unwrap();
        assert_eq!(servable_file_bytes(5, &small).as_deref(), Ok(&b"hello"[..]));
        assert_eq!(servable_file_bytes(limit + 1, &small), Err("too_large"), "a row recorded over the limit was served");
        let big = tmp.path().join("big.bin");
        std::fs::File::create(&big).unwrap().set_len(limit + 1).unwrap();
        assert_eq!(servable_file_bytes(5, &big), Err("too_large"), "bytes on disk over the limit were served");
        #[cfg(unix)]
        {
            // Judged before it is read: an unreadable file says why, not "gone".
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o000)).unwrap();
            let judged = servable_file_bytes(5, &big);
            std::fs::set_permissions(&big, std::fs::Permissions::from_mode(0o600)).unwrap();
            assert_eq!(judged, Err("too_large"), "a file over the limit was read before its size was judged");
        }
        let at_limit = tmp.path().join("at_limit.bin");
        std::fs::File::create(&at_limit).unwrap().set_len(limit).unwrap();
        assert_eq!(servable_file_bytes(limit, &at_limit).map(|b| b.len() as u64), Ok(limit));
        assert_eq!(servable_file_bytes(5, &tmp.path().join("missing.bin")), Err("gone"));
    }

    /// MR-4: the pre-check itself answers `too_large`, before anything is read or a relay
    /// place is taken (the swarm arm asks it first), by the recorded size or the length on disk.
    #[test]
    fn mr4_a_large_post_is_judged_unservable_before_any_read() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let limit = file_transfer::DEFAULT_MAX_FILE_SIZE;
        let small = tmp.path().join("small.bin");
        std::fs::write(&small, b"hello").unwrap();
        assert_eq!(file_unservable(5, &small), None);
        assert_eq!(file_unservable(limit + 1, &small), Some("too_large"), "the recorded size decides");
        let big = tmp.path().join("big.bin");
        std::fs::File::create(&big).unwrap().set_len(limit + 1).unwrap();
        assert_eq!(file_unservable(5, &big), Some("too_large"), "the length on disk decides");
        assert_eq!(file_unservable(5, &tmp.path().join("missing.bin")), Some("gone"));
    }

    // HOL-SEC-270 proof tests (t7-share hostile review).

    /// R1: a holder we asked (fresh receipt, no header yet) may declare a WS stream of
    /// any size, though no header over the send limit lands any more: a disk-fill path
    /// past every size rule. A DM ask, so the only limit is the send limit.
    #[test]
    #[allow(clippy::await_holding_lock)]
    fn review_an_asked_holder_cannot_declare_past_the_pull_limit() {
        use ws_stream_transfer::{StreamExpect, StreamKind};
        let _g = super::super::resolver::test_lock();
        let tmp = crate::test_tmp::tempdir().unwrap();
        unsafe { std::env::set_var("HOLLOW_DATA_DIR", tmp.path()); }
        let now = std::time::Instant::now();
        let ask = super::super::file_asks::PendingFileAsk {
            context: super::super::file_asks::FileAskContext::Dm { peer: "bob-master".into() },
            sender: "bob-master".into(),
            asked: std::collections::HashSet::from(["bob".to_string()]),
            in_flight: Some(("bob".to_string(), now)),
            negatives: Vec::new(),
            first_asked_at: now,
            last_asked_at: now.into(),
            node: Default::default(),
            tapped: false,
        };
        let asks = HashMap::from([("asked".to_string(), ask)]);
        let none_h: HashMap<String, PendingFileStream> = HashMap::new();
        let none_l = HashMap::new();
        let id = file_stream_id("asked", "bob", "us");
        let ceiling = stream_ceiling(&StreamKind::File, &id, "bob", "us", &none_h, &asks, &none_l);
        let send_limit = file_transfer::DEFAULT_MAX_FILE_SIZE + AES_GCM_TAG;

        // The stream itself: 10 GiB declared by the device we asked.
        let declared: u64 = 10 << 30;
        let mut frame = vec![0u8];
        let mut padded = [0u8; 64];
        padded[..id.len()].copy_from_slice(id.as_bytes());
        frame.extend_from_slice(&padded);
        frame.extend_from_slice(&declared.to_le_bytes());
        frame.extend_from_slice(&[7u8; 8]);
        let mut pending = HashMap::new();
        ws_stream_transfer::ws_stream_receive(&mut pending, "bob", &frame, |_k, _i| StreamExpect { ceiling, file_id: None });
        let opened = pending.contains_key(&id);
        drop(pending);
        assert!(
            ceiling <= send_limit && !opened,
            "an asked holder opened a {declared}-byte stream (ceiling {ceiling}) before its header was judged; \
             any header over {send_limit} is refused, so nothing larger can ever complete"
        );
    }

    /// R2: the 34 MB rule holds only for honest senders: a server admin's
    /// `max_file_size_mb` raises what every member's receive gate takes, push included.
    #[test]
    fn review_a_raised_server_limit_does_not_lift_the_send_limit() {
        use crate::crdt::admin_lww::AdminLwwReg;
        use crate::crdt::hlc::HlcTimestamp;
        let mut state = ServerState::new("srv".into(), "S".into(), "owner".into());
        state.settings.insert("max_file_size_mb".into(), AdminLwwReg::new("4096".into(), HlcTimestamp::zero(""), 0));
        let states = HashMap::from([("srv".to_string(), state)]);
        let over = file_transfer::DEFAULT_MAX_FILE_SIZE + 1;
        assert!(
            header_size_refused(&states, Some("srv"), over, false, 0, false).is_some(),
            "a pushed header over the 34 MB send limit landed because an admin raised the server limit"
        );
        assert!(
            header_size_refused(&states, Some("srv"), 4 << 30, false, 0, true).is_some(),
            "an explicit pull of a 4 GiB file landed under a raised server limit"
        );
    }
}
