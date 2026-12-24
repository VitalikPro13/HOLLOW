//! The fetch ladder's storage-node leg (storage nodes phase 1, track S6): a DM file whose card
//! holds a bound blob ref is filled from its AUTHOR's storage node, chunk by verified chunk,
//! into a key-bound partial that the at-rest loopback can play while it fills.
//!
//! What may never happen here: a node causing a strip (only the author's ref or bytes can, and
//! only when the bytes differ from the committed hash), an unverified byte reaching the partial,
//! the loopback or Dart, a friend's node contacted without OUR accept of its offer, a fill
//! starting from a sweep above the auto-download size, or a fill outliving a hide or a wipe.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};
use tokio::sync::mpsc;

use super::blob::{BlobId, BlobKey, NoncePrefix, CHUNK_PLAIN};
use super::blob_ref::BlobRef;
use super::hbp_client::{BlobMaterial, HbpClient, HbpError, NodeTarget, ReadFailure};
use super::types::{NetworkEvent, NodeCommand};

/// Fills running at once per device; a fill a player is reading may take [`PLAY_SLOTS`] more.
pub(crate) const FILLS_PER_DEVICE: usize = 2;
pub(crate) const PLAY_SLOTS: usize = 1;
/// Chunks one request window asks for (16 MiB).
pub(crate) const WINDOW_CHUNKS: u32 = if cfg!(test) { 2 } else { 16 };
/// Free space a fill always leaves on the volume.
pub(crate) const MARGIN: u64 = 256 * 1024 * 1024;
/// How long a partial nobody resumed is kept.
pub(crate) const PARTIAL_KEEP: Duration = Duration::from_secs(14 * 24 * 3600);
/// How long Play waits for the first and last chunks before it hands the player a URL.
pub(crate) const READY_WAIT: Duration = Duration::from_secs(if cfg!(test) { 5 } else { 45 });
/// Backoff after a failed try (the third failure ends the automatic retries).
pub(crate) const BACKOFF: [Duration; 3] = if cfg!(test) {
    [Duration::from_millis(200), Duration::from_millis(400), Duration::from_millis(800)]
} else {
    [Duration::from_secs(60), Duration::from_secs(300), Duration::from_secs(1800)]
};
pub(crate) const MAX_TRIES: u32 = 3;
#[cfg_attr(test, allow(dead_code))]
const SWEEP_EVERY: Duration = Duration::from_secs(24 * 3600);
const PART_PREFIX: &str = ".blob_part_";
const BOOK_CAP: usize = 256;
pub(crate) const FORGOTTEN_CAP: usize = 4096;

// ── verdicts ────────────────────────────────────────────────────────────────

/// Why a fill could not start.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NoPlan {
    NoRow,
    NotDm,
    Legacy,
    NoRef,
    Dead,
    /// Our own post, and no storage node of ours is set.
    NoOwnNode,
    NoNode,
    NeedsAccept,
    Changed,
    Down,
    NoClient,
    DoneAlready,
    Blocked,
    Stopped,
}

/// How a fill ended, as the ask table acts on it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Outcome {
    Complete,
    DoneElsewhere,
    Cancelled,
    NoPlan(NoPlan),
    /// The ref (or the bytes it named) is the author's fault: stripped for good.
    Ref,
    /// The node holds nothing for it.
    Gone,
    /// The node answers with another key.
    Changed,
    /// The node did not serve it right: retried on backoff.
    Unreachable,
    /// A friend's node whose name resolves into a home network: never dialled, so neither
    /// retried by itself nor marked down; a tap or a new offer tries again.
    HomeNetwork,
    /// Our own side (a disk write, a gate refusing bytes that hash right); never a strip.
    Local,
    NoSpace,
    /// The ref stopped binding, the author is blocked, or the offer ended mid-fill.
    Stopped,
}

/// What a failed node read means (first match wins). A node can never reach `Ref`: every byte
/// a Ref check sees is fixed by the author's signed pin (blob.rs fault order).
pub(crate) fn verdict(f: &ReadFailure) -> Outcome {
    if f.bad_ref() {
        Outcome::Ref
    } else if f.tried.contains(&HbpError::KeyChanged) {
        Outcome::Changed
    } else if f.gone_everywhere() {
        Outcome::Gone
    } else if f.tried.contains(&HbpError::Refused(super::hbp_client::HOME)) {
        Outcome::HomeNetwork
    } else if let Some(HbpError::Local(why)) = f.tried.last() {
        if why == NO_SPACE { Outcome::NoSpace } else { Outcome::Local }
    } else {
        Outcome::Unreachable
    }
}

const NO_SPACE: &str = "no_space";

/// Whether a partial's write failed for want of disk space: the at-rest writer names it in its
/// own words, any other source in the OS's (unix ENOSPC, Windows ERROR_DISK_FULL).
fn disk_full(e: &str) -> bool {
    super::at_rest::is_disk_full(e) || e.contains("No space") || e.contains("os error 28") || e.contains("os error 112")
}

/// Whether a pull may start a node leg (R-SN-22): a tap always; a sweep only for a file the
/// auto-download setting would take anyway (the same name, extension and size voice test the
/// Dart sweep applies).
pub(crate) fn leg_allowed(explicit: bool, size: u64, name: &str, ext: &str, peer_master: &str) -> bool {
    explicit || super::file_handler::auto_download_allows(size, name, ext, &format!("dm:{peer_master}"), true)
}

// ── the plan ────────────────────────────────────────────────────────────────

/// Everything a fill needs, resolved from the store in one lease.
pub(crate) struct Plan {
    pub(crate) fid: String,
    pub(crate) ext: String,
    pub(crate) size: u64,
    pub(crate) author: String,
    pub(crate) target: NodeTarget,
    pub(crate) material: BlobMaterial,
    pub(crate) tag: String,
    pub(crate) partial: PathBuf,
}

impl std::fmt::Debug for Plan {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Plan").field("size", &self.size).field("own", &self.target.own).finish_non_exhaustive()
    }
}

/// The partial's tag: unguessable from the blob id (it takes the key), fixed by the ref and
/// another for every other key or nonce prefix, so it also says which ref a fill failed with.
pub(crate) fn part_tag(r: &BlobRef) -> String {
    let mut h = Sha256::new();
    h.update(b"hollow-blob-part1");
    if let (Ok(id), Ok(key)) = (BlobId::parse(&r.id), BlobKey::parse(&r.key)) {
        h.update(id.as_bytes());
        h.update(key.hex().as_bytes());
        h.update(r.nonce.as_bytes());
    }
    hex::encode(&h.finalize()[..8])
}

fn safe_ext(ext: &str) -> String {
    let e: String = ext.chars().filter(|c| c.is_ascii_alphanumeric()).take(16).collect::<String>().to_ascii_lowercase();
    if e.is_empty() { "bin".into() } else { e }
}

pub(crate) fn partial_path(fid: &str, tag: &str, ext: &str) -> PathBuf {
    crate::vault::pipeline::files_dir().join(format!("{PART_PREFIX}{fid}_{tag}.{}", safe_ext(ext)))
}

/// The node `author`'s file may come from, as the ref's hint names it: our own node for our
/// own posts, the author's for a friend's, and a friend's only through `usable()`.
pub(crate) fn target_for(
    store: &crate::storage::MessageStore,
    local_master: &str,
    author: &str,
    r: &BlobRef,
) -> Result<NodeTarget, NoPlan> {
    if author == local_master {
        let addr = super::node_offer::own_node(store, local_master).ok_or(NoPlan::NoOwnNode)?;
        let hinted = addr.node_id().is_some_and(|id| r.nodes.contains(&id));
        return if hinted { Ok(NodeTarget { addr, own: true }) } else { Err(NoPlan::NoNode) };
    }
    if let Some(addr) = r.nodes.iter().find_map(|h| super::node_offer::usable(store, local_master, author, h)) {
        return Ok(NodeTarget { addr, own: false });
    }
    let offered = store
        .node_in_get(author)
        .and_then(|row| row.offer())
        .and_then(|o| o.node)
        .and_then(|n| n.node_id())
        .is_some_and(|id| r.nodes.contains(&id));
    Err(if offered { NoPlan::NeedsAccept } else { NoPlan::NoNode })
}

/// Resolve a fill for `fid`, or why there is none.
pub(crate) fn plan(store: &crate::storage::MessageStore, local_master: &str, fid: &str) -> Result<Plan, NoPlan> {
    let row = store.get_file_metadata(fid).ok().flatten().ok_or(NoPlan::NoRow)?;
    if row.context_type != "dm" {
        return Err(NoPlan::NotDm);
    }
    if !super::file_commit::is_committed_id(fid) {
        return Err(NoPlan::Legacy);
    }
    if super::file_handler::file_bytes_on_disk(store, fid) {
        return Err(NoPlan::DoneAlready);
    }
    let Some(r) = super::blob_ref::bound_blob(store, local_master, fid) else {
        return Err(if store.file_blob_dead(fid) { NoPlan::Dead } else { NoPlan::NoRef });
    };
    let author = super::resolver::resolve(&row.sender_id);
    if super::blocklist::is_blocked(&author) {
        return Err(NoPlan::Blocked);
    }
    let target = target_for(store, local_master, &author, &r)?;
    if super::hbp_client::key_changed(&target) {
        return Err(NoPlan::Changed);
    }
    if down_until(&target).is_some() {
        return Err(NoPlan::Down);
    }
    let material = BlobMaterial {
        id: BlobId::parse(&r.id).map_err(|_| NoPlan::NoRef)?,
        key: BlobKey::parse(&r.key).map_err(|_| NoPlan::NoRef)?,
        prefix: NoncePrefix::parse(&r.nonce).map_err(|_| NoPlan::NoRef)?,
        size: r.size,
    };
    let tag = part_tag(&r);
    let ext = safe_ext(&row.file_ext);
    Ok(Plan {
        fid: fid.to_string(),
        partial: partial_path(fid, &tag, &ext),
        ext,
        size: r.size,
        author,
        target,
        material,
        tag,
    })
}

/// Why a fill stops at a re-check.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    /// The bytes landed another way.
    Landed,
    /// The ref this partial was made for binds no more (a prune, a clear, a strip, a re-pin):
    /// nothing will resume it.
    Unbound,
    /// The author is blocked or the node is no longer ours to use: the partial waits for a
    /// resume.
    Paused,
}

/// The per-window re-check: the same ref still binds, the same node is still ours to use, the
/// author is not blocked, and the bytes did not land another way.
fn still_ours(store: &crate::storage::MessageStore, local_master: &str, p: &Plan) -> Result<(), Halt> {
    if super::file_handler::file_bytes_on_disk(store, &p.fid) {
        return Err(Halt::Landed);
    }
    let Some(r) = super::blob_ref::bound_blob(store, local_master, &p.fid) else { return Err(Halt::Unbound) };
    if part_tag(&r) != p.tag {
        return Err(Halt::Unbound);
    }
    if super::blocklist::is_blocked(&p.author) {
        return Err(Halt::Paused);
    }
    match target_for(store, local_master, &p.author, &r) {
        Ok(t) if t == p.target => Ok(()),
        _ => Err(Halt::Paused),
    }
}

/// What a halt leaves behind: a landed file's stream reads the final file, an unbound
/// partial goes at once (with its stream), a paused one stays.
fn settle(store: &crate::storage::MessageStore, p: &Plan, h: Halt) -> Outcome {
    match h {
        Halt::Landed => {
            unlink_partial(&p.partial);
            landed_elsewhere(store, &p.fid);
            Outcome::DoneElsewhere
        }
        Halt::Unbound => {
            unlink_partial(&p.partial);
            super::blob_stream::revoke_file(&p.fid);
            Outcome::Stopped
        }
        Halt::Paused => Outcome::Stopped,
    }
}

/// The bytes are on disk by another path: a stream of them reads the final file.
fn landed_elsewhere(store: &crate::storage::MessageStore, fid: &str) {
    match store.get_file_metadata(fid).ok().flatten().and_then(|m| m.disk_path) {
        Some(path) => super::blob_stream::file_landed(fid, Path::new(&path)),
        None => super::blob_stream::revoke_file(fid),
    }
}

// ── RAM books: slots, cancels, the circuit breaker, offer generations, partials ──

#[derive(Default)]
struct Books {
    /// (device, fid) -> (generation, cancel flag) of a running fill.
    running: HashMap<(String, String), (u64, Arc<AtomicBool>)>,
    /// Target book key -> (author, own, down until).
    down: HashMap<String, (String, bool, Instant)>,
    /// Author -> generation of its node offer (bumped on a new offer or own-node change).
    gens: HashMap<String, u64>,
    /// Partials known to exist, for the space rule.
    partials: HashSet<PathBuf>,
    /// Fids a hide forgot: no fill may write or complete them again in this process. Oldest
    /// first, so a full book forgets the oldest marker only.
    forgotten: VecDeque<String>,
    /// Fids inside `complete()` (a hide waits for it, then cleans up).
    completing: HashSet<String>,
    #[cfg(test)]
    clients: HashMap<String, HbpClient>,
    #[cfg(test)]
    requests: Vec<String>,
}

fn books() -> &'static Mutex<Books> {
    static B: OnceLock<Mutex<Books>> = OnceLock::new();
    B.get_or_init(Default::default)
}

fn with<R>(f: impl FnOnce(&mut Books) -> R) -> R {
    f(&mut books().lock().unwrap_or_else(|p| p.into_inner()))
}

static STOPPED: AtomicBool = AtomicBool::new(false);

fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

fn book_key(t: &NodeTarget) -> String {
    format!("{}|{}", t.addr.endpoint, t.addr.key)
}

fn down_until(t: &NodeTarget) -> Option<Instant> {
    with(|b| b.down.get(&book_key(t)).map(|(_, _, u)| *u)).filter(|u| *u > Instant::now())
}

/// Mark `t` down after a failed try, for its backoff step.
fn mark_down(t: &NodeTarget, author: &str, step: Duration) {
    with(|b| {
        if b.down.len() >= BOOK_CAP
            && let Some(k) = b.down.iter().min_by_key(|(_, (_, _, u))| *u).map(|(k, _)| k.clone())
        {
            b.down.remove(&k);
        }
        b.down.insert(book_key(t), (author.to_string(), t.own, Instant::now() + step));
    });
}

/// Whether `author`'s node is known down right now: the ask goes to peers without a request.
pub(crate) fn author_down(author: &str) -> Option<Instant> {
    let now = Instant::now();
    with(|b| b.down.values().filter(|(a, _, u)| a == author && *u > now).map(|(_, _, u)| *u).max())
}

/// A new offer from `author`, or a change of our own node (`author` = us): Changed legs for
/// that author may try again.
pub(crate) fn note_node_changed(author: &str) {
    with(|b| {
        if b.gens.len() >= BOOK_CAP && !b.gens.contains_key(author) {
            b.gens.clear();
        }
        *b.gens.entry(author.to_string()).or_default() += 1;
        b.down.retain(|_, (a, _, _)| a != author);
    });
}

pub(crate) fn node_gen(author: &str) -> u64 {
    with(|b| b.gens.get(author).copied().unwrap_or(0))
}

#[cfg(test)]
fn running_count(device: &str) -> usize {
    with(|b| b.running.keys().filter(|(d, _)| d == device).count())
}

#[cfg(test)]
pub(crate) fn is_running(device: &str, fid: &str) -> bool {
    with(|b| b.running.contains_key(&(device.to_string(), fid.to_string())))
}

/// Whether `device` has a slot for a fill (a played one may take the extra slot).
#[cfg(test)]
pub(crate) fn has_slot(device: &str, playing: bool) -> bool {
    running_count(device) < FILLS_PER_DEVICE + if playing { PLAY_SLOTS } else { 0 }
}

/// Whether a fill of `fid` runs here that nobody stopped.
pub(crate) fn fills(device: &str, fid: &str) -> bool {
    with(|b| b.running.get(&(device.to_string(), fid.to_string())).is_some_and(|(_, stop)| !stop.load(Ordering::SeqCst)))
}

/// A peer sends `fid` now: its fill stops, unless somebody plays from it.
pub(crate) fn give_way(device: &str, fid: &str) {
    if fills(device, fid) && !super::blob_stream::find(device, fid).is_some_and(|s| s.playing()) {
        hollow_log!("[HOLLOW-NODE] The fill of {fid} stops: a peer sends the file");
        cancel(device, fid);
    }
}

/// Stop a running fill; its partial stays for a resume.
pub(crate) fn cancel(device: &str, fid: &str) {
    if let Some((_, flag)) = with(|b| b.running.get(&(device.to_string(), fid.to_string())).cloned()) {
        flag.store(true, Ordering::SeqCst);
    }
}

fn cancel_fid(fid: &str) {
    for flag in with(|b| b.running.iter().filter(|((_, f), _)| f == fid).map(|(_, (_, v))| v.clone()).collect::<Vec<_>>()) {
        flag.store(true, Ordering::SeqCst);
    }
}

/// The partials of `fid` on disk, whatever their tag.
fn partials_of(fid: &str) -> Vec<PathBuf> {
    let prefix = format!("{PART_PREFIX}{fid}_");
    let Ok(rd) = std::fs::read_dir(crate::vault::pipeline::files_dir()) else { return Vec::new() };
    rd.flatten().filter(|e| e.file_name().to_string_lossy().starts_with(&prefix)).map(|e| e.path()).collect()
}

fn unlink_partial(p: &Path) {
    let _ = super::at_rest::remove(p);
    with(|b| b.partials.remove(p));
}

/// A hidden or deleted post: stop its fill, stop serving it, unlink its partial. Touches no
/// store (it runs inside the store's hide path); the unlink runs off the caller's thread.
pub(crate) fn forget_partials(fid: &str) {
    note_forgotten(fid);
    cancel_fid(fid);
    super::blob_stream::revoke_file(fid);
    let fid = fid.to_string();
    let unlink = move || {
        for p in partials_of(&fid) {
            unlink_partial(&p);
        }
    };
    match tokio::runtime::Handle::try_current() {
        Ok(h) => {
            h.spawn_blocking(unlink);
        }
        Err(_) => unlink(),
    }
}

fn note_forgotten(fid: &str) {
    with(|b| {
        if !b.forgotten.iter().any(|f| f == fid) {
            if b.forgotten.len() >= FORGOTTEN_CAP {
                b.forgotten.pop_front();
            }
            b.forgotten.push_back(fid.to_string());
        }
    });
}

fn forgotten(fid: &str) -> bool {
    with(|b| b.forgotten.iter().any(|f| f == fid))
}

/// "Clear downloads" for one file: its fill stops, its stream ends, its partial goes; a later
/// pull starts it again.
pub(crate) fn forget_download(fid: &str) {
    cancel_fid(fid);
    super::blob_stream::revoke_file(fid);
    for p in partials_of(fid) {
        unlink_partial(&p);
    }
}

/// "Clear downloads": every fill stops and every partial goes.
pub(crate) fn forget_all() {
    for flag in with(|b| b.running.values().map(|(_, f)| f.clone()).collect::<Vec<_>>()) {
        flag.store(true, Ordering::SeqCst);
    }
    super::blob_stream::revoke_all();
    if let Ok(rd) = std::fs::read_dir(crate::vault::pipeline::files_dir()) {
        for e in rd.flatten() {
            if e.file_name().to_string_lossy().starts_with(PART_PREFIX) {
                unlink_partial(&e.path());
            }
        }
    }
}

/// The wipe: nothing fills, leases or writes again in this process. It only signals: a fill
/// sees its flag at its next window and the wipe never waits for it (no network wait).
pub(crate) fn stop_for_wipe() {
    STOPPED.store(true, Ordering::SeqCst);
    for flag in with(|b| b.running.values().map(|(_, f)| f.clone()).collect::<Vec<_>>()) {
        flag.store(true, Ordering::SeqCst);
    }
    super::blob_stream::revoke_all();
    with(|b| b.partials.clear());
}

#[cfg(test)]
type AfterMark = Box<dyn Fn(&crate::storage::MessageStore) + Send>;

#[cfg(test)]
fn after_mark_hook() -> &'static Mutex<Option<AfterMark>> {
    static H: OnceLock<Mutex<Option<AfterMark>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

/// Runs once right after the next completion marks its row (a hide racing completion).
#[cfg(test)]
pub(crate) fn set_after_mark_hook(f: Option<AfterMark>) {
    *after_mark_hook().lock().unwrap_or_else(|p| p.into_inner()) = f;
}

#[cfg(test)]
fn run_after_mark_hook(s: &crate::storage::MessageStore) {
    if let Some(f) = after_mark_hook().lock().unwrap_or_else(|p| p.into_inner()).take() {
        f(s);
    }
}

/// Hold a fill slot of `device` as a running fill would.
#[cfg(test)]
pub(crate) fn occupy_slot_for_test(device: &str, fid: &str) -> Arc<AtomicBool> {
    let flag = Arc::new(AtomicBool::new(false));
    with(|b| b.running.insert((device.to_string(), fid.to_string()), (0, flag.clone())));
    flag
}

#[cfg(test)]
pub(crate) fn note_partial_for_test(p: &Path) {
    with(|b| b.partials.insert(p.to_path_buf()));
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    set_after_mark_hook(None);
    STOPPED.store(false, Ordering::SeqCst);
    with(|b| *b = Books::default());
    super::blob_stream::revoke_all();
}

/// The client harness devices use (tests only); a device without one gets no node leg.
#[cfg(test)]
pub(crate) fn set_client(device: &str, client: Option<HbpClient>) {
    with(|b| match client {
        Some(c) => {
            b.clients.insert(device.to_string(), c);
        }
        None => {
            b.clients.remove(device);
        }
    });
}

#[cfg(test)]
fn client_for(device: &str) -> Option<HbpClient> {
    with(|b| b.clients.get(device).cloned())
}

#[cfg(not(test))]
fn client_for(_device: &str) -> Option<HbpClient> {
    Some(super::hbp_client::shared())
}

/// Requests this process's fills sent, as "fid open|window a-b" (tests read it).
#[cfg(test)]
pub(crate) fn requests_for_test() -> Vec<String> {
    with(|b| b.requests.clone())
}

fn note_request(_fid: &str, _what: &str) {
    #[cfg(test)]
    with(|b| b.requests.push(format!("{_fid} {_what}")));
}

// ── space ───────────────────────────────────────────────────────────────────

fn cipher_len(size: u64) -> u64 {
    super::at_rest::HEADER_LEN + size.div_ceil(CHUNK_PLAIN) * 16 + size
}

/// Free space covers `own` more bytes plus what every other live partial may still grow by,
/// plus [`MARGIN`]: two fills never both pass on the same free bytes.
pub(crate) fn space_ok(own_path: &Path, own_more: u64) -> bool {
    let others: u64 = with(|b| b.partials.iter().filter(|p| p.as_path() != own_path).cloned().collect::<Vec<_>>())
        .iter()
        .map(|p| super::disk_space::may_grow(p))
        .sum();
    let dir = crate::vault::pipeline::files_dir();
    let _ = std::fs::create_dir_all(&dir);
    super::disk_space::available(&dir).is_some_and(|free| free >= own_more.saturating_add(others).saturating_add(MARGIN))
}

/// Open the plan's partial (reopen it, or make it once space allows) and what it holds.
fn open_partial(p: &Plan) -> Result<(super::at_rest::Writer, Vec<bool>), Outcome> {
    if stopped() || forgotten(&p.fid) {
        return Err(Outcome::Cancelled);
    }
    if p.partial.exists() {
        let reopened = super::at_rest::Writer::open_existing(&p.partial, p.size)
            .and_then(|mut w| w.present_chunks().map(|have| (w, have)));
        match reopened {
            Ok(ok) => {
                with(|b| b.partials.insert(p.partial.clone()));
                if !space_ok(&p.partial, super::disk_space::may_grow(&p.partial)) {
                    return Err(Outcome::NoSpace);
                }
                return Ok(ok);
            }
            // Its key row is gone (or it is not ours to read): start it again.
            Err(_) => unlink_partial(&p.partial),
        }
    }
    if !space_ok(&p.partial, cipher_len(p.size)) {
        return Err(Outcome::NoSpace);
    }
    let w = super::at_rest::Writer::create(&p.partial, CHUNK_PLAIN as u32, p.size)
        .map_err(|e| if disk_full(&e) { Outcome::NoSpace } else { Outcome::Local })?;
    with(|b| b.partials.insert(p.partial.clone()));
    let chunks = p.size.div_ceil(CHUNK_PLAIN) as usize;
    Ok((w, vec![false; chunks]))
}

// ── the fill task ───────────────────────────────────────────────────────────

/// What the event loop hands a fill.
#[derive(Clone)]
pub(crate) struct FillCtx {
    pub(crate) local_master: String,
    pub(crate) device: String,
    pub(crate) db_path: String,
    pub(crate) db_passphrase: String,
    pub(crate) event_tx: mpsc::Sender<NetworkEvent>,
    pub(crate) cmd_tx: mpsc::Sender<NodeCommand>,
}

impl std::fmt::Debug for FillCtx {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("FillCtx(..)")
    }
}

/// Reports the fill's end once, even if the task panics or returns early.
struct EndGuard {
    cmd_tx: mpsc::Sender<NodeCommand>,
    device: String,
    fid: String,
    generation: u64,
    outcome: Option<Outcome>,
}

impl Drop for EndGuard {
    fn drop(&mut self) {
        let key = (self.device.clone(), self.fid.clone());
        // Only our own slot: a newer fill of the same file may hold it already.
        with(|b| {
            if b.running.get(&key).is_some_and(|(g, _)| *g == self.generation) {
                b.running.remove(&key);
            }
        });
        if let Some(s) = super::blob_stream::find(&self.device, &self.fid)
            && s.state() == super::blob_stream::State::Live
        {
            s.detach();
        }
        let outcome = self.outcome.take().unwrap_or(Outcome::Local);
        let cmd = NodeCommand::NodeFillEnded { file_id: std::mem::take(&mut self.fid), outcome, generation: self.generation };
        // Never dropped for a full queue: a leg left Running would hold its ask forever.
        match tokio::runtime::Handle::try_current() {
            Ok(h) => {
                let tx = self.cmd_tx.clone();
                h.spawn(async move {
                    let _ = tx.send(cmd).await;
                });
            }
            Err(_) => {
                let _ = self.cmd_tx.try_send(cmd);
            }
        }
    }
}

/// Start a fill for `fid` when the device has a slot; false when it has none (or the fill
/// already runs).
#[cfg(test)]
pub(crate) fn start(ctx: &FillCtx, fid: &str, playing: bool) -> bool {
    start_fill(ctx, fid, playing).is_some()
}

static FILL_GEN: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);

/// [`start`], returning the started fill's generation: its `NodeFillEnded` carries it, so the
/// ask table applies an end only to the fill its leg runs now.
pub(crate) fn start_fill(ctx: &FillCtx, fid: &str, playing: bool) -> Option<u64> {
    if stopped() || client_for(&ctx.device).is_none() {
        return None;
    }
    let flag = Arc::new(AtomicBool::new(false));
    let generation = FILL_GEN.fetch_add(1, Ordering::SeqCst);
    let started = with(|b| {
        let key = (ctx.device.clone(), fid.to_string());
        let n = b.running.keys().filter(|(d, _)| *d == ctx.device).count();
        if b.running.contains_key(&key) || n >= FILLS_PER_DEVICE + if playing { PLAY_SLOTS } else { 0 } {
            return false;
        }
        b.running.insert(key, (generation, flag.clone()));
        true
    });
    if !started {
        return None;
    }
    let guard = EndGuard { cmd_tx: ctx.cmd_tx.clone(), device: ctx.device.clone(), fid: fid.to_string(), generation, outcome: None };
    let (ctx, fid) = (ctx.clone(), fid.to_string());
    tokio::spawn(async move {
        let mut guard = guard;
        let outcome = run(&ctx, &fid, &flag).await;
        log_end(&fid, outcome_name(&outcome));
        guard.outcome = Some(outcome);
    });
    Some(generation)
}

/// Whether a device has a node client at all (no client = no leg, as harness nodes).
pub(crate) fn available_for(device: &str) -> bool {
    !stopped() && client_for(device).is_some()
}

fn log_end(fid: &str, why: &str) {
    hollow_log!("[HOLLOW-NODE] Fill of {fid} ended: {why}");
}

#[cfg_attr(test, allow(dead_code))] // the sweeper runs only outside tests
fn log_swept(n: usize) {
    if n > 0 {
        hollow_log!("[HOLLOW-NODE] Removed {n} storage-node partial(s) nobody resumes");
    }
}

fn outcome_name(o: &Outcome) -> &'static str {
    match o {
        Outcome::Complete => "complete",
        Outcome::DoneElsewhere => "done elsewhere",
        Outcome::Cancelled => "cancelled",
        Outcome::NoPlan(_) => "no plan",
        Outcome::Ref => "stripped",
        Outcome::Gone => "gone",
        Outcome::Changed => "key changed",
        Outcome::Unreachable => "unreachable",
        Outcome::HomeNetwork => "home network",
        Outcome::Local => "local",
        Outcome::NoSpace => "no space",
        Outcome::Stopped => "stopped",
    }
}

/// Runs blocking disk work inside a fill without stalling the other tasks of its worker.
fn off_worker<T>(f: impl FnOnce() -> T) -> T {
    match tokio::runtime::Handle::try_current() {
        Ok(h) if h.runtime_flavor() == tokio::runtime::RuntimeFlavor::MultiThread => tokio::task::block_in_place(f),
        _ => f(),
    }
}

async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> Option<T> {
    tokio::task::spawn_blocking(f).await.ok()
}

fn lease(ctx: &FillCtx) -> Option<crate::storage::store_pool::StoreLease> {
    if stopped() {
        return None;
    }
    crate::storage::MessageStore::lease(&ctx.db_path, &ctx.db_passphrase).ok()
}

/// The next window: from the lowest wanted missing chunk, else the first missing chunk at or
/// after the last want (playback goes forward), wrapping; it stops at the next present chunk
/// or after [`WINDOW_CHUNKS`], so no chunk is fetched twice.
pub(crate) fn pick_window(present: &[bool], wants: &std::collections::BTreeSet<u32>, after: u32) -> Option<(u32, u32)> {
    let missing = |i: u32| !present.get(i as usize).copied().unwrap_or(true);
    let n = present.len() as u32;
    let first = wants
        .iter()
        .copied()
        .find(|&i| missing(i))
        .or_else(|| (after..n).chain(0..after.min(n)).find(|&i| missing(i)))?;
    let mut last = first;
    while last + 1 < n && last + 1 - first < WINDOW_CHUNKS && missing(last + 1) {
        last += 1;
    }
    Some((first, last))
}

async fn run(ctx: &FillCtx, fid: &str, cancel: &AtomicBool) -> Outcome {
    let Some(client) = client_for(&ctx.device) else { return Outcome::NoPlan(NoPlan::NoClient) };
    let c = ctx.clone();
    let f = fid.to_string();
    let planned = blocking(move || lease(&c).ok_or(NoPlan::Stopped).and_then(|s| plan(&s, &c.local_master, &f))).await;
    let p = match planned {
        Some(Ok(p)) => p,
        Some(Err(NoPlan::DoneAlready)) => {
            let (c, f) = (ctx.clone(), fid.to_string());
            blocking(move || {
                if let Some(s) = lease(&c) {
                    landed_elsewhere(&s, &f);
                }
            })
            .await;
            return Outcome::NoPlan(NoPlan::DoneAlready);
        }
        Some(Err(np)) => return Outcome::NoPlan(np),
        None => return Outcome::Local,
    };
    note_request(fid, "open");
    let opener = match client.open(&p.target, &p.material).await {
        Ok(o) => o,
        Err(e) => return failed(ctx, &p, ReadFailure { tried: vec![e], delivered: 0 }).await,
    };
    let p = Arc::new(p);
    let pc = p.clone();
    let (mut writer, present) = match blocking(move || open_partial(&pc)).await {
        Some(Ok(v)) => v,
        Some(Err(o)) => return o,
        None => return Outcome::Local,
    };
    let stream = super::blob_stream::open(&ctx.device, fid, &p.ext, p.size, &p.partial);
    if let Some(s) = &stream {
        s.attach(&p.partial, &present);
    }
    let mut present = present;
    let state = if p.target.own { "own_node" } else { "node" };
    let _ = ctx
        .event_tx
        .send(NetworkEvent::FileAvailability { file_id: fid.to_string(), state: state.into(), peer_id: p.author.clone() })
        .await;
    progress(ctx, fid, &present).await;
    let mut after = 0u32;
    let mut last_progress = Instant::now();
    loop {
        if cancel.load(Ordering::SeqCst) || stopped() || forgotten(fid) {
            return Outcome::Cancelled;
        }
        if present.iter().all(|&b| b) {
            break;
        }
        let (c, pc) = (ctx.clone(), p.clone());
        let check = blocking(move || {
            let s = lease(&c).ok_or(Outcome::Cancelled)?;
            still_ours(&s, &c.local_master, &pc).map_err(|h| settle(&s, &pc, h))?;
            if !space_ok(&pc.partial, super::disk_space::may_grow(&pc.partial)) {
                return Err(Outcome::NoSpace);
            }
            Ok(())
        })
        .await
        .unwrap_or(Err(Outcome::Local));
        if let Err(o) = check {
            return o;
        }
        let wants = stream.as_ref().map(|s| s.wants()).unwrap_or_default();
        if let Some(w) = wants.iter().next() {
            after = *w;
        }
        let Some((first, last)) = pick_window(&present, &wants, after) else { break };
        let start = u64::from(first) * CHUNK_PLAIN;
        let end = ((u64::from(last) + 1) * CHUNK_PLAIN).min(p.size);
        note_request(fid, &format!("window {first}-{last}"));
        let mut buf: Vec<u8> = Vec::with_capacity(CHUNK_PLAIN as usize);
        let mut at = first;
        let mut landed: Vec<u32> = Vec::new();
        let read = {
            let size = p.size;
            let w = &mut writer;
            let landed = &mut landed;
            let shown = stream.clone();
            let mut sink = move |bytes: &[u8]| -> Result<(), String> {
                buf.extend_from_slice(bytes);
                while at <= last {
                    let want = (size - u64::from(at) * CHUNK_PLAIN).min(CHUNK_PLAIN) as usize;
                    if buf.len() < want {
                        break;
                    }
                    let rest = buf.split_off(want);
                    let wrote = off_worker(|| w.write_chunk(at, &buf));
                    #[cfg(test)]
                    let wrote = injected_write_failure(at).map_or(wrote, Err);
                    wrote.map_err(|e| if disk_full(&e) { NO_SPACE.to_string() } else { e })?;
                    // Verified and written: playable now, not when the rest of the window lands.
                    if let Some(s) = &shown {
                        s.set_present(at);
                    }
                    landed.push(at);
                    buf = rest;
                    at += 1;
                }
                Ok(())
            };
            let read = client.read_span(&p.target, &p.material, &opener, start, end, &mut sink);
            match stream.as_ref() {
                Some(s) => {
                    let mut want_rx = s.want_signal();
                    let s = s.clone();
                    let outside = async move {
                        loop {
                            if want_rx.changed().await.is_err() {
                                std::future::pending::<()>().await;
                            }
                            let ws = s.wants();
                            // Cut the window only for a want outside it while none lies inside.
                            if !ws.is_empty() && ws.iter().all(|&i| i < first || i > last) {
                                return;
                            }
                        }
                    };
                    tokio::select! {
                        r = read => Some(r),
                        _ = outside => None,
                    }
                }
                None => Some(read.await),
            }
        };
        for &i in &landed {
            if let Some(slot) = present.get_mut(i as usize) {
                *slot = true;
            }
            after = i + 1;
        }
        if last_progress.elapsed() >= Duration::from_secs(1) || present.iter().all(|&b| b) {
            last_progress = Instant::now();
            progress(ctx, fid, &present).await;
        }
        match read {
            None | Some(Ok(())) => {}
            Some(Err(fail)) => return failed(ctx, &p, fail).await,
        }
    }
    drop(writer);
    complete(ctx, p, stream).await
}

async fn progress(ctx: &FillCtx, fid: &str, present: &[bool]) {
    let have = present.iter().filter(|&&b| b).count() as u32;
    let _ = ctx
        .event_tx
        .send(NetworkEvent::FileProgress { file_id: fid.to_string(), chunks_received: have, total_chunks: present.len() as u32 })
        .await;
}

/// A failed read: strip on the author's fault, mark the node down on its own fault.
async fn failed(ctx: &FillCtx, p: &Plan, fail: ReadFailure) -> Outcome {
    let o = verdict(&fail);
    match o {
        Outcome::Ref => {
            let c = ctx.clone();
            let (fid, tag, part) = (p.fid.clone(), p.tag.clone(), p.partial.clone());
            return blocking(move || strip(&c, &fid, &tag, &part, "the node's index or chunk failed the ref")).await.unwrap_or(o);
        }
        Outcome::Unreachable | Outcome::Changed => mark_down(&p.target, &p.author, BACKOFF[0]),
        Outcome::HomeNetwork => tell_owner(ctx, p, false),
        _ => {}
    }
    o
}

/// What a real download from a friend's node found goes back to its owner (R-SN-31: never
/// a probe), so their link shows whether this friend can reach it.
fn tell_owner(ctx: &FillCtx, p: &Plan, ok: bool) {
    if p.target.own {
        return;
    }
    let send = super::blob_place::HealthSend { addr: p.target.addr.clone(), ok, owner: Some(p.author.clone()) };
    let _ = ctx.cmd_tx.try_send(NodeCommand::NodeHealth(Box::new(send)));
}

/// Strip the ref this fill failed with and drop its partial. Only a ref stripped for good ends
/// the ask as broken: after a friend's lent one the card waits for our own devices' ref.
fn strip(ctx: &FillCtx, fid: &str, tag: &str, partial: &Path, why: &str) -> Outcome {
    let done = lease(ctx).map(|s| super::blob_ref::strip_blob(&s, fid, tag, why));
    unlink_partial(partial);
    super::blob_stream::revoke_file(fid);
    match done {
        None | Some(super::blob_ref::Stripped::Dead) => Outcome::Ref,
        Some(super::blob_ref::Stripped::Lent | super::blob_ref::Stripped::Replaced) => Outcome::NoPlan(NoPlan::NoRef),
    }
}

/// Mark a node down for a later backoff step (the ask table knows the step).
pub(crate) fn note_backoff(author: &str, own: bool, step: Duration) {
    with(|b| {
        for (a, o, u) in b.down.values_mut() {
            if a == author && *o == own {
                *u = Instant::now() + step;
            }
        }
    });
}

/// Completion: the partial completes only when its at-rest plaintext hashes to the committed
/// file id. A mismatch of the BYTES strips the ref for good; a refusal of bytes that hash to
/// the committed hash is our own side and strips nothing.
async fn complete(ctx: &FillCtx, p: Arc<Plan>, stream: Option<Arc<super::blob_stream::FillStream>>) -> Outcome {
    let c = ctx.clone();
    let pc = p.clone();
    let done = blocking(move || {
        if !with(|b| b.completing.insert(pc.fid.clone())) {
            return Err(Outcome::Local);
        }
        let r = complete_locked(&c, &pc);
        with(|b| b.completing.remove(&pc.fid));
        r
    })
    .await
    .unwrap_or(Err(Outcome::Local));
    match done {
        Ok(final_path) => {
            if let Some(s) = &stream {
                s.complete(&final_path);
            }
            let _ = ctx
                .event_tx
                .send(NetworkEvent::FileCompleted { file_id: p.fid.clone(), disk_path: final_path.to_string_lossy().to_string() })
                .await;
            tell_owner(ctx, &p, true);
            Outcome::Complete
        }
        Err(o) => o,
    }
}

fn complete_locked(ctx: &FillCtx, p: &Plan) -> Result<PathBuf, Outcome> {
    if forgotten(&p.fid) {
        return Err(Outcome::Cancelled);
    }
    {
        let s = lease(ctx).ok_or(Outcome::Cancelled)?;
        if let Err(h) = still_ours(&s, &ctx.local_master, p) {
            return Err(settle(&s, p, h));
        }
    }
    let (len, sha) = super::file_commit::hash_at_rest(&p.partial).ok_or(Outcome::Local)?;
    let s = lease(ctx).ok_or(Outcome::Cancelled)?;
    if let Some(why) = super::file_commit::completion_refused_hashed(&s, &p.fid, len, &sha) {
        let row = s.get_file_metadata(&p.fid).ok().flatten();
        let bytes_differ = row.as_ref().is_some_and(|r| {
            r.size_bytes != len || r.sha256.as_deref().is_some_and(|c| !c.eq_ignore_ascii_case(&sha))
        });
        drop(s);
        if bytes_differ {
            return Err(strip(ctx, &p.fid, &p.tag, &p.partial, "the node bytes are not the file the message names"));
        }
        let fid = &p.fid;
        hollow_log!("[HOLLOW-SECURITY] A node fill of {fid} hashed right but its card refused it ({why}); nothing stripped");
        unlink_partial(&p.partial);
        super::blob_stream::revoke_file(&p.fid);
        return Err(Outcome::Local);
    }
    let final_path = super::file_transfer::final_file_path(&p.fid, &p.ext);
    super::at_rest::rename(&p.partial, &final_path).map_err(|_| Outcome::Local)?;
    with(|b| b.partials.remove(&p.partial));
    let _ = super::blob_ref::complete_proven(&s, &p.fid, &final_path.to_string_lossy(), &p.tag);
    #[cfg(test)]
    run_after_mark_hook(&s);
    // A hide that landed while we hashed found no bytes to unlink: the ref no longer binds.
    if super::blob_ref::bound_blob(&s, &ctx.local_master, &p.fid).is_none() || forgotten(&p.fid) {
        let _ = super::at_rest::remove(&final_path);
        let _ = s.forget_file_bytes(&p.fid);
        super::blob_stream::revoke_file(&p.fid);
        return Err(Outcome::Stopped);
    }
    Ok(final_path)
}

// ── Play ────────────────────────────────────────────────────────────────────

/// The stream entry Play reads, made before its fill starts (so the fill finds the player's
/// wants), seeded with the first and last chunks.
pub(crate) fn want_stream(device: &str, fid: &str, ext: &str, size: u64, partial: &Path) -> Option<Arc<super::blob_stream::FillStream>> {
    let s = super::blob_stream::open(device, fid, ext, size, partial)?;
    s.touch();
    s.want(0);
    s.want(s.chunks.saturating_sub(1));
    Some(s)
}

/// What Play needs to open a stream before the fill starts: a DM card, not on disk, whose
/// ref binds. The node itself is judged by the fill.
pub(crate) fn play_shape(store: &crate::storage::MessageStore, local_master: &str, fid: &str) -> Result<(String, u64, PathBuf), NoPlan> {
    let row = store.get_file_metadata(fid).ok().flatten().ok_or(NoPlan::NoRow)?;
    if super::file_handler::file_bytes_on_disk(store, fid) {
        return Err(NoPlan::DoneAlready);
    }
    if row.context_type != "dm" || !super::file_commit::is_committed_id(fid) {
        return Err(NoPlan::NotDm);
    }
    let r = super::blob_ref::bound_blob(store, local_master, fid).ok_or(NoPlan::NoRef)?;
    let ext = safe_ext(&row.file_ext);
    Ok((ext.clone(), r.size, partial_path(fid, &part_tag(&r), &ext)))
}

// ── sweep ───────────────────────────────────────────────────────────────────

/// Keep a partial only while its row exists, the file is not complete, the same ref binds and
/// it is younger than [`PARTIAL_KEEP`]; everything else goes (key row with it).
pub(crate) fn sweep_partials(store: &crate::storage::MessageStore, local_master: &str) -> usize {
    let Ok(rd) = std::fs::read_dir(crate::vault::pipeline::files_dir()) else { return 0 };
    let mut removed = 0;
    for e in rd.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some(rest) = name.strip_prefix(PART_PREFIX) else { continue };
        let keep = (|| {
            let (stem, _ext) = rest.rsplit_once('.')?;
            let (fid, tag) = stem.rsplit_once('_')?;
            if forgotten(fid) {
                return None;
            }
            if is_running_any(fid) {
                return Some(());
            }
            let young = e.metadata().ok()?.modified().ok()?.elapsed().ok()? < PARTIAL_KEEP;
            let r = super::blob_ref::bound_blob(store, local_master, fid)?;
            let live = young && part_tag(&r) == tag && !super::file_handler::file_bytes_on_disk(store, fid);
            live.then_some(())
        })()
        .is_some();
        if keep {
            with(|b| b.partials.insert(e.path()));
        } else if !is_running_any_path(&e.path()) {
            unlink_partial(&e.path());
            removed += 1;
        }
    }
    removed
}

fn is_running_any(fid: &str) -> bool {
    with(|b| b.running.keys().any(|(_, f)| f == fid))
}

fn is_running_any_path(p: &Path) -> bool {
    let name = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    with(|b| b.running.keys().any(|(_, f)| name.starts_with(&format!("{PART_PREFIX}{f}_"))))
}

/// Run the sweep now and every day while the node runs.
#[cfg_attr(test, allow(dead_code))] // harness nodes share files/, so tests sweep directly
pub(crate) fn spawn_sweeper(db_path: String, db_passphrase: String, local_master: String) {
    tokio::spawn(async move {
        loop {
            if stopped() {
                return;
            }
            let (d, p, m) = (db_path.clone(), db_passphrase.clone(), local_master.clone());
            let n = blocking(move || {
                crate::storage::MessageStore::lease(&d, &p).map(|s| sweep_partials(&s, &m)).unwrap_or(0)
            })
            .await
            .unwrap_or(0);
            log_swept(n);
            tokio::time::sleep(SWEEP_EVERY).await;
        }
    });
}

/// What `.blob_part_*` partials take on disk now, for the Storage Manager: (bytes, count).
pub(crate) fn partial_usage() -> (u64, u32) {
    let Ok(rd) = std::fs::read_dir(crate::vault::pipeline::files_dir()) else { return (0, 0) };
    let mut bytes = 0u64;
    let mut count = 0u32;
    for e in rd.flatten() {
        if e.file_name().to_string_lossy().starts_with(PART_PREFIX)
            && let Ok(m) = e.metadata()
        {
            bytes += super::disk_space::allocated(&m);
            count += 1;
        }
    }
    (bytes, count)
}

/// Whether a files/ name is a storage-node partial (Storage Manager, LRU cap).
pub(crate) fn is_partial_name(name: &str) -> bool {
    name.starts_with(PART_PREFIX)
}

/// Test seam: the partial's write of chunk `index` fails as `kind` would (a full disk).
#[cfg(test)]
pub(crate) fn fail_fill_write_for_test(at: Option<(u32, std::io::ErrorKind)>) {
    *fill_write_failure().lock().unwrap_or_else(|p| p.into_inner()) = at;
}

#[cfg(test)]
fn fill_write_failure() -> &'static Mutex<Option<(u32, std::io::ErrorKind)>> {
    static F: OnceLock<Mutex<Option<(u32, std::io::ErrorKind)>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

#[cfg(test)]
fn injected_write_failure(index: u32) -> Option<String> {
    let at = *fill_write_failure().lock().unwrap_or_else(|p| p.into_inner());
    at.filter(|(i, _)| *i == index).map(|(_, kind)| super::at_rest::write_error("Failed to write chunk", std::io::Error::from(kind)))
}

#[cfg(test)]
#[path = "blob_fill_tests.rs"]
mod tests;
