//! The large send path (S7 W4): a DM or Saved messages file over the direct cap that our
//! own node takes. ONE bounded pass over the person's file seals the blob, hashes the file
//! id's plaintext and writes our at-rest copy, chunk by chunk (two 1 MiB buffers and the
//! index; never the whole file). A movie is stripped in the same pass (S7b's streaming
//! plan) and its copy must re-walk clean; a photo, raw or sound file is cleaned by the
//! send strip itself, in memory, up to its own bound (`strip_stream`). The route is
//! judged at the branch (after a stale status is refreshed), and again from cached state
//! right before signing (`file_handler`, after the status is refreshed once more). A
//! source that changes during the pass is refused. The copy keeps its temp name until the
//! post's rows are written, so a re-entry that never lands leaves nothing under a file id.
//! A wipe only signals; the pass checks before it opens its copy, on every chunk, and
//! before the re-entry, and deletes nothing itself (the wipe owns deletion). Every send has
//! a row that outlives the process (`large_resume`): without it a pass ends unposted.

use std::collections::HashMap;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

use super::blob::{self, CHUNK_PLAIN};
use super::blob_send::{self, FriendPath, Lane, SealedSend};
use super::large_resume;
use super::types::NetworkEvent;
use crate::storage::messages::LargeSendRow;

/// A pass that found no relay session, or our node silent, before it read a byte: no refusal
/// and never told; its row waits for the next tick that finds an answer.
const UNANSWERED: &str = "storage_node:unanswered";
/// Codes Dart turns into the toasts of section 7 (13, 13b, 15, 19).
pub(crate) const ERR_ROUTE_CHANGED: &str = "storage_node:route_changed";
pub(crate) const ERR_ROUTE_CHANGED_FRIEND: &str = "storage_node:route_changed_friend";
pub(crate) const ERR_NO_SPACE: &str = "storage_node:no_space";
pub(crate) const ERR_SOURCE_CHANGED: &str = "storage_node:source_changed";
/// A photo, raw or sound file past the in-memory clean (`strip_stream::WHOLE_MAX`): its own
/// line, never the strip's "could not remove" one (the strip never ran).
pub(crate) const ERR_TOO_BIG_TO_CLEAN: &str = "storage_node:too_big_to_clean";
/// The temp the pass writes; the loopback and Clear downloads never touch this shape.
pub(crate) const TEMP_PREFIX: &str = ".send_";
/// How long one status ask before a judge waits; a node slower than this left it unanswered.
const REFRESH_WAIT: Duration = Duration::from_secs(5);
/// At the end of a pass a status older than this is read again before the last judge.
pub(crate) const REFRESH_AT_END_MS: i64 = 60_000;

static STOPPED: AtomicBool = AtomicBool::new(false);

/// One running pass: its cancel flag, and the copy bytes it may still write (set when its
/// route passes the disk check), which every other pass's disk check counts as taken.
struct Pass {
    cancel: Arc<AtomicBool>,
    need: Arc<AtomicU64>,
    device: String,
    /// Which pass of its send this is, and whether a restart started it.
    tries: i64,
    auto: bool,
    /// The file is sealed and only an answer of the relay or our node is missing ([`hold`]).
    waiting: bool,
}

fn passes() -> &'static Mutex<HashMap<String, Pass>> {
    static P: OnceLock<Mutex<HashMap<String, Pass>>> = OnceLock::new();
    P.get_or_init(Default::default)
}

/// Copy bytes the running passes other than `except` may still write.
pub(crate) fn others_need(except: Option<&str>) -> u64 {
    let map = passes().lock().unwrap_or_else(|p| p.into_inner());
    sum_need(&map, except)
}

fn sum_need(map: &HashMap<String, Pass>, except: Option<&str>) -> u64 {
    map.iter().filter(|(k, _)| Some(k.as_str()) != except).map(|(_, p)| p.need.load(Ordering::SeqCst)).fold(0, u64::saturating_add)
}

/// A send's place among the running passes, from before its row is written or taken up again
/// until its post is stored or it gave up: while it lives nothing starts a second pass.
pub(crate) struct PassGuard {
    mid: String,
    cancel: Arc<AtomicBool>,
    need: Arc<AtomicU64>,
}

impl PassGuard {
    /// Whether its send was ended meanwhile, or a wipe runs.
    pub(crate) fn ended(&self) -> bool {
        stopped() || self.cancel.load(Ordering::SeqCst)
    }
}

impl Drop for PassGuard {
    fn drop(&mut self) {
        let mut map = passes().lock().unwrap_or_else(|p| p.into_inner());
        if map.get(&self.mid).is_some_and(|p| Arc::ptr_eq(&p.cancel, &self.cancel)) {
            map.remove(&self.mid);
        }
    }
}

/// Take `mid`'s place; `None` while a pass of it runs, or for a restarted send (`auto`)
/// while another restarted one of `device` does.
pub(crate) fn begin(mid: &str, device: &str, tries: i64, auto: bool) -> Option<PassGuard> {
    let mut map = passes().lock().unwrap_or_else(|p| p.into_inner());
    if map.contains_key(mid) || (auto && map.values().any(|p| p.auto && p.device == device)) {
        return None;
    }
    let guard = PassGuard { mid: mid.to_owned(), cancel: Arc::new(AtomicBool::new(stopped())), need: Arc::default() };
    map.insert(mid.to_owned(), Pass { cancel: guard.cancel.clone(), need: guard.need.clone(), device: device.to_owned(), tries, auto, waiting: false });
    Some(guard)
}

pub(crate) fn is_running(mid: &str) -> bool {
    passes().lock().unwrap_or_else(|p| p.into_inner()).contains_key(mid)
}

/// Whether a pass of `mid` runs and is not merely held until someone answers.
pub(crate) fn is_working(mid: &str) -> bool {
    passes().lock().unwrap_or_else(|p| p.into_inner()).get(mid).is_some_and(|p| !p.waiting)
}

/// Mark the pass of `mid` as held; false when it was already.
pub(super) fn begin_wait(mid: &str) -> bool {
    let began = passes().lock().unwrap_or_else(|p| p.into_inner()).get_mut(mid).is_some_and(|p| !std::mem::replace(&mut p.waiting, true));
    if began {
        hollow_log!("[HOLLOW-FILE] A large send is sealed and waits for the relay and our node");
    }
    began
}

/// End the running pass of `mid`, if any. Its row says what becomes of the send.
pub(crate) fn cancel(mid: &str) {
    if let Some(p) = passes().lock().unwrap_or_else(|p| p.into_inner()).get(mid) {
        p.cancel.store(true, Ordering::SeqCst);
    }
    large_resume::wake();
}

pub(crate) fn stopped() -> bool {
    STOPPED.load(Ordering::SeqCst)
}

/// The wipe: no pass opens a copy, writes a chunk, renames or re-enters after this.
pub(crate) fn stop_for_wipe() {
    STOPPED.store(true, Ordering::SeqCst);
    for p in passes().lock().unwrap_or_else(|p| p.into_inner()).values() {
        p.cancel.store(true, Ordering::SeqCst);
    }
    large_resume::wake();
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    STOPPED.store(false, Ordering::SeqCst);
    passes().lock().unwrap_or_else(|p| p.into_inner()).clear();
    large_resume::reset_for_test();
}

/// How many large passes still read their file, how many of those a quit would lose for good
/// (their last try), and how many hold a sealed file back. Any but the lost ones start over
/// at the next start.
pub(crate) fn sealing() -> (usize, usize, usize) {
    let map = passes().lock().unwrap_or_else(|p| p.into_inner());
    let (waiting, working): (Vec<&Pass>, Vec<&Pass>) = map.values().partition(|p| p.waiting);
    (working.len(), working.iter().filter(|p| p.tries >= large_resume::MAX_TRIES).count(), waiting.len())
}

/// Removes from `dir` the temps of passes an earlier process left (a quit, crash or kill
/// mid-pass): Clear downloads skips this shape, so nothing else ever would. A temp written
/// since `since` may be a live pass of this process and stays.
pub(crate) fn sweep_orphan_temps(dir: &Path, since: std::time::SystemTime) -> u32 {
    let Ok(entries) = std::fs::read_dir(dir) else { return 0 };
    let mut swept = 0;
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        // Coarse filesystems stamp modification times to a second or two.
        let old = entry.metadata().and_then(|m| m.modified()).is_ok_and(|t| t + Duration::from_secs(3) < since);
        if name.starts_with(TEMP_PREFIX) && name.ends_with(".tmp") && old && super::at_rest::remove(&entry.path()).is_ok() {
            swept += 1;
        }
    }
    swept
}

/// [`sweep_orphan_temps`] against the first node start of this process: a swarm restarted
/// in the same process keeps the temps of passes still running.
pub(crate) fn sweep_orphan_temps_at_boot(dir: &Path) -> u32 {
    static BOOT: OnceLock<std::time::SystemTime> = OnceLock::new();
    sweep_orphan_temps(dir, *BOOT.get_or_init(std::time::SystemTime::now))
}

/// What the pass hands back to the event loop. Debug names no key. The copy still lies
/// under its temp name: [`PassCopy::keep`] moves it to `at_rest_path` once the post's rows
/// are written, and a pass dropped before that (a lost re-entry, a refusal) takes its copy
/// with it.
pub(crate) struct LargeSealed {
    pub sealed: SealedSend,
    pub at_rest_path: PathBuf,
    temp: TempCopy,
    pub size: u64,
    pub sha256: String,
    pub file_id: String,
    pub order_us: i64,
    /// Held until the re-entry is through.
    guard: Option<PassGuard>,
}

impl LargeSealed {
    pub(crate) fn take_guard(&mut self) -> Option<PassGuard> {
        self.guard.take()
    }

    /// Whether the send was ended since this pass began.
    pub(crate) fn ended(&self) -> bool {
        self.guard.as_ref().is_none_or(PassGuard::ended)
    }

    /// The copy, apart from the sealed blob the post's rows take.
    pub(crate) fn take_copy(&mut self) -> PassCopy {
        PassCopy { temp: TempCopy(self.temp.0.take()), at: self.at_rest_path.clone() }
    }
}

/// The pass's copy on its way to its file id's name.
pub(crate) struct PassCopy {
    temp: TempCopy,
    at: PathBuf,
}

impl PassCopy {
    /// Moves the copy to its file id's name; after this nothing removes it here.
    pub(crate) fn keep(mut self) -> Result<(), String> {
        let tmp = self.temp.0.take().ok_or("Failed to store file")?;
        super::at_rest::rename(&tmp, &self.at).inspect_err(|_| {
            let _ = super::at_rest::remove(&tmp);
        })
    }

    /// Removes the copy now, off the loop.
    pub(crate) async fn discard(mut self) {
        if let Some(tmp) = self.temp.0.take().filter(|_| !stopped()) {
            let _ = tokio::task::spawn_blocking(move || super::at_rest::remove(&tmp)).await;
        }
    }
}

/// A pass's copy under its temp name: removed when dropped unless kept. After a wipe it
/// removes nothing (the wipe owns deletion).
struct TempCopy(Option<PathBuf>);

impl Drop for TempCopy {
    fn drop(&mut self) {
        if let Some(tmp) = self.0.take().filter(|_| !stopped()) {
            let _ = super::at_rest::remove(&tmp);
        }
    }
}

impl std::fmt::Debug for LargeSealed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LargeSealed").field("size", &self.size).finish_non_exhaustive()
    }
}

/// The person's file as the OS names it: length, modified time and identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceId {
    len: u64,
    modified: Option<std::time::SystemTime>,
    ident: Option<(u64, u64)>,
}

pub(crate) fn source_id(path: &Path) -> std::io::Result<SourceId> {
    let m = std::fs::metadata(path)?;
    Ok(SourceId { len: m.len(), modified: m.modified().ok(), ident: file_ident(&m) })
}

#[cfg(unix)]
pub(crate) fn file_ident(m: &std::fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    Some((m.dev(), m.ino()))
}

#[cfg(not(unix))]
pub(crate) fn file_ident(_m: &std::fs::Metadata) -> Option<(u64, u64)> {
    // Volume serial and file index need an open handle; length and time still decide.
    None
}

/// Whether a send takes the large path: a DM or Saved messages file over the direct cap
/// that our node takes in the large lane and that reaches its friend through our node.
/// Anything else over the cap is not sent.
pub(crate) fn wants(route: &blob_send::Route) -> bool {
    route.own == Ok(Lane::Large) && route.friend == FriendPath::Node
}

/// Whether our identity has a storage node configured: only then does a file over the
/// send limit reach the large pass (which judges the route); otherwise it is refused as
/// too large before anything reads it.
pub(crate) async fn has_own_node(db_path: &str, db_passphrase: &str, local_master: &str) -> bool {
    let (p, q, m) = (db_path.to_owned(), db_passphrase.to_owned(), local_master.to_owned());
    tokio::task::spawn_blocking(move || {
        let store = crate::storage::MessageStore::lease(&p, &q).ok()?;
        super::node_offer::own_node(&store, &m).filter(|n| n.node_id().is_some())
    })
    .await
    .ok()
    .flatten()
    .is_some()
}

/// One pass, off the loop: judge (fresh status), check disk, seal + store, re-check the
/// source, and re-enter the node loop that runs by then (the copy keeps its temp name until
/// the post's rows are written). Every refusal marks the send's row and is a `FileFailed`; a
/// pass whose send was ended, or which nobody answered, says only that it is over.
pub(crate) fn start(row: LargeSendRow, guard: PassGuard, local_master: String, db_path: String, db_passphrase: String) {
    tokio::spawn(async move {
        let device = row.device.clone();
        let out = pass(&row, &local_master, &db_path, &db_passphrase, &guard).await;
        // The copy is written: its bytes are no longer still to come.
        guard.need.store(0, Ordering::SeqCst);
        let done = NetworkEvent::LargePass { message_id: row.mid.clone(), name: row.name.clone(), sent: 0, total: 0, done: true };
        if matches!(&out, Err(e) if e == UNANSWERED) && !guard.ended() {
            large_resume::uncount(&device, &row.mid, &db_path, &db_passphrase).await;
            // Before the event: the card asks whether a pass runs.
            drop(guard);
            return large_resume::emit(&device, done).await;
        }
        let out = match out {
            Ok((sealed, asked)) => {
                let Some(row) = large_resume::posted_row(&row, asked, &guard, &db_path, &db_passphrase).await else {
                    return large_resume::emit(&device, done).await;
                };
                Ok((sealed, row))
            }
            Err(e) => Err(e),
        };
        large_resume::emit(&device, done).await;
        match out {
            _ if guard.ended() => {}
            Ok((mut sealed, row)) => {
                // The last judge reads the cached status: a long pass outlives the one the
                // branch judged (F16).
                refresh_status(&local_master, &db_path, &db_passphrase, REFRESH_AT_END_MS).await;
                sealed.guard = Some(guard);
                large_resume::hand_over(&device, reentry(row, sealed)).await;
            }
            Err(error) => large_resume::fail(&device, &row.mid, &error, &db_path, &db_passphrase).await,
        }
    });
}

/// Keep the finished pass of `mid` while the relay or our node does not answer, or the
/// database cannot be read, and hand it to the loop once they do. Its copy, key and index stay with this process: the file is read
/// once and the wait spends no try. Ending the send, a day's age and the process's end still
/// end the wait; after the last, the row starts over.
pub(crate) fn hold(mut l: LargeSealed, device: &str, mid: &str, local_master: &str, db_path: &str, db_passphrase: &str) {
    let (device, mid, local_master) = (device.to_owned(), mid.to_owned(), local_master.to_owned());
    let (db_path, db_passphrase) = (db_path.to_owned(), db_passphrase.to_owned());
    tokio::spawn(async move {
        if begin_wait(&mid) {
            large_resume::uncount(&device, &mid, &db_path, &db_passphrase).await;
        }
        large_resume::emit(&device, large_resume::over(&mid)).await;
        match large_resume::answered(&device, &mid, &local_master, &l, &db_path, &db_passphrase).await {
            Ok(Some(row)) => return large_resume::hand_over(&device, reentry(row, l)).await,
            Ok(None) => large_resume::emit(&device, large_resume::over(&mid)).await,
            Err(why) => large_resume::fail(&device, &mid, why, &db_path, &db_passphrase).await,
        }
        l.take_copy().discard().await;
    });
}

/// The command that writes, signs and fans out the post of `row` from its finished pass.
fn reentry(row: LargeSendRow, sealed: LargeSealed) -> super::types::NodeCommand {
    let is_image = super::file_transfer::is_image_mime(&super::file_transfer::mime_from_ext(&row.ext));
    super::types::NodeCommand::SendFileConverted(Box::new(super::types::SendFileConvertedPayload {
        peer_id: Some(row.peer), server_id: None, channel_id: None, message_id: row.mid, message_text: row.text,
        vthumb: None, original_name: row.name, is_image,
        final_data: Vec::new(), final_ext: row.ext, width: row.width, height: row.height,
        thumb: row.thumb, voice: false, album: row.album, order_us: row.order_us, large: Some(Box::new(sealed)),
    }))
}

async fn pass(
    row: &LargeSendRow,
    local_master: &str,
    db_path: &str,
    db_passphrase: &str,
    guard: &PassGuard,
) -> Result<(LargeSealed, std::time::Instant), String> {
    let (cancel, need) = (guard.cancel.clone(), guard.need.clone());
    let src = large_resume::source_path(row).ok_or(large_resume::ERR_SOURCE_GONE)?;
    let src_path = src.clone();
    let size = tokio::task::spawn_blocking(move || source_len(&src_path))
        .await
        .map_err(|_| "Failed to read file".to_string())?
        .map_err(|e| format!("Failed to read file: {e}"))?;
    // 1. A stale status is refreshed off the loop, then the route judges (F16).
    refresh_status(local_master, db_path, db_passphrase, blob_send::STATUS_FRESH_MS).await;
    let (route, peer, unanswered) = {
        let (m, d, p, q, peer, mid) = (local_master.to_owned(), row.device.clone(), db_path.to_owned(), db_passphrase.to_owned(), row.peer.clone(), row.mid.clone());
        let need = need.clone();
        tokio::task::spawn_blocking(move || {
            let store = crate::storage::MessageStore::lease(&p, &q).ok()?;
            let peer = super::resolver::resolve(&peer);
            // The facts read the database, so they are built before the lock the event loop takes.
            let mut f = blob_send::route_facts(&store, &m, &d, &peer, true, size, None);
            // Checked and taken under one lock: two passes never both count the same free bytes.
            let map = passes().lock().unwrap_or_else(|p| p.into_inner());
            #[cfg(test)]
            let _held = PassesHeld::set();
            f.free_disk = crate::identity::data_dir().ok().and_then(|d| super::disk_space::available(&d)).map(|f| f.saturating_sub(sum_need(&map, Some(&mid))));
            let route = blob_send::send_route(&f);
            if wants(&route) {
                need.store(size, Ordering::SeqCst);
            }
            drop(map);
            let unanswered = blob_send::unanswered(&store, &m, &d, &route.own);
            Some((route, peer, unanswered))
        })
        .await
        .ok()
        .flatten()
        .ok_or_else(|| ERR_ROUTE_CHANGED.to_string())?
    };
    if unanswered {
        return Err(UNANSWERED.into());
    }
    if route.own == Err(blob_send::OwnWhy::NoSpace) {
        return Err(ERR_NO_SPACE.into());
    }
    if !wants(&route) {
        let friend_only = route.own.is_ok() && peer != local_master;
        return Err(if friend_only { ERR_ROUTE_CHANGED_FRIEND } else { ERR_ROUTE_CHANGED }.into());
    }
    // The app cuts a movie's preview while the file is read, and only in a pass that is
    // counted: a movie whose frame takes the app down stops being tried.
    if row.preview_due {
        let ask = NetworkEvent::LargePass { message_id: row.mid.clone(), name: row.name.clone(), sent: 0, total: size, done: false };
        large_resume::emit(&row.device, ask).await;
    }
    let asked = std::time::Instant::now();
    // 2-6 on the blocking pool.
    let (ext, mid, name) = (row.ext.clone(), row.mid.clone(), row.name.clone());
    let (author, order_us) = (local_master.to_owned(), row.order_us);
    let (device, last) = (row.device.clone(), Mutex::new(None::<std::time::Instant>));
    let progress = move |message_id: &str, name: &str, sent: u64, total: u64| {
        let mut last = last.lock().unwrap_or_else(|p| p.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(1)) && sent < total {
            return;
        }
        *last = Some(std::time::Instant::now());
        let ev = NetworkEvent::LargePass { message_id: message_id.to_owned(), name: name.to_owned(), sent, total, done: false };
        if let Some(tx) = large_resume::events_of(&device) {
            let _ = tx.try_send(ev);
        }
    };
    tokio::task::spawn_blocking(move || {
        let (m, n) = (mid.clone(), name.clone());
        seal_store_rename(&src, size, &ext, &mid, &name, &author, order_us, &cancel, &need, &|sent, total| progress(&m, &n, sent, total))
    })
        .await
        .map_err(|_| "Failed to read file".to_string())?
        .map(|sealed| (sealed, asked))
}

/// Plaintext bytes of a send's source: a sealed data-root file is larger on disk than the
/// file it holds.
pub(crate) fn source_len(path: &Path) -> Result<u64, String> {
    super::at_rest::Reader::open(path).map(|r| r.plain_len())
}

/// Reads our node's status again when the cached one is older than `max_age_ms`, or its last
/// ask got no answer; asked twice before a silence counts ([`refresh_target`]).
pub(crate) async fn refresh_status(local_master: &str, db_path: &str, db_passphrase: &str, max_age_ms: i64) {
    let (m, p, q) = (local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
    let node = tokio::task::spawn_blocking(move || {
        let s = crate::storage::MessageStore::lease(&p, &q).ok()?;
        super::node_offer::own_node(&s, &m)
    })
    .await
    .ok()
    .flatten();
    let Some(node) = node else { return };
    refresh_target(&super::hbp_client::NodeTarget { addr: node, own: true }, max_age_ms, super::hbp_client::SILENT_ASKS).await;
}

/// The status of `target` as a judge may use it: read again when it is older than
/// `max_age_ms` or an ask since got no answer or a refusal (a proxy's, while the node behind it
/// starts again), at most `asks` times while no status comes and only until the node counts as
/// silent (`hbp_client::silent`).
pub(crate) async fn refresh_target(target: &super::hbp_client::NodeTarget, max_age_ms: i64, asks: u32) {
    use super::hbp_client::{fresh_status_body, health, note_unanswered, silent};
    let missed = || health(target).is_some_and(|h| h.unanswered > 0 || h.refused);
    if !missed() && fresh_status_body(target, max_age_ms).is_some() {
        return;
    }
    let client = status_client();
    for _ in 0..asks {
        // A wait cut short leaves no verdict of its own.
        if tokio::time::timeout(REFRESH_WAIT, client.status(target)).await.is_err() {
            note_unanswered(target);
        }
        if !missed() || silent(target) {
            return;
        }
    }
}

#[cfg(not(test))]
fn status_client() -> super::hbp_client::HbpClient {
    super::hbp_client::shared()
}

#[cfg(test)]
fn status_client() -> super::hbp_client::HbpClient {
    test_client().lock().unwrap_or_else(|p| p.into_inner()).clone().unwrap_or_else(super::hbp_client::shared)
}

#[cfg(test)]
fn test_client() -> &'static Mutex<Option<super::hbp_client::HbpClient>> {
    static C: OnceLock<Mutex<Option<super::hbp_client::HbpClient>>> = OnceLock::new();
    C.get_or_init(Default::default)
}

/// The client a test's refresh uses.
#[cfg(test)]
pub(crate) fn set_status_client(c: Option<super::hbp_client::HbpClient>) {
    *test_client().lock().unwrap_or_else(|p| p.into_inner()) = c;
}

/// Reads the (stripped) source in 1 MiB chunks, handing each to the at-rest copy as it
/// goes; the sealer reads through it, so one read feeds both.
struct Tee<'a, R> {
    src: R,
    copy: &'a mut super::at_rest::Writer,
    chunk: Vec<u8>,
    at: usize,
    index: u32,
    left: u64,
    cancel: &'a AtomicBool,
    progress: &'a dyn Fn(u64, u64),
    size: u64,
    /// Set when the copy could not be written for want of disk space.
    full: &'a AtomicBool,
}

impl<R: Read> Read for Tee<'_, R> {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        if self.at == self.chunk.len() {
            if self.left == 0 {
                return Ok(0);
            }
            if stopped() || self.cancel.load(Ordering::SeqCst) {
                return Err(std::io::Error::other("stopped"));
            }
            let n = CHUNK_PLAIN.min(self.left) as usize;
            self.chunk.resize(n, 0);
            self.src.read_exact(&mut self.chunk)?;
            let wrote = self.copy.write_chunk(self.index, &self.chunk);
            #[cfg(test)]
            let wrote = injected_write_failure(self.index).map_or(wrote, Err);
            if let Err(e) = wrote {
                self.full.store(super::at_rest::is_disk_full(&e), Ordering::SeqCst);
                return Err(std::io::Error::other(e));
            }
            #[cfg(test)]
            run_chunk_hook(self.index);
            self.index += 1;
            self.left -= n as u64;
            self.at = 0;
            (self.progress)(self.size - self.left, self.size);
        }
        let n = out.len().min(self.chunk.len() - self.at);
        out[..n].copy_from_slice(&self.chunk[self.at..self.at + n]);
        self.at += n;
        Ok(n)
    }
}

/// Seal `src` into a blob and our at-rest copy (still under its temp name) in one read, and
/// re-check the source. The plaintext SHA-256 comes from the same read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn seal_store_rename(
    src: &Path,
    size: u64,
    ext: &str,
    mid: &str,
    name: &str,
    author: &str,
    order_us: i64,
    cancel: &AtomicBool,
    need: &AtomicU64,
    progress: &dyn Fn(u64, u64),
) -> Result<LargeSealed, String> {
    // `size` is the plaintext length; the on-disk length of a sealed source is larger and
    // is compared only through `source_id`, before and after.
    let before = source_id(src).map_err(|e| format!("Failed to read file: {e}"))?;
    // One handle plans and then streams: whatever replaces the path meanwhile is never read.
    let mut file = super::at_rest::Reader::open(src).map_err(|e| format!("Failed to read file: {e}"))?;
    if file.plain_len() != size {
        return Err(ERR_SOURCE_CHANGED.into());
    }
    let (kind, clean) = super::strip_stream::large_clean(&mut file, ext)?;
    // What is sent, stored and named is the stripped file (its length may differ).
    let size = clean.out_len();
    #[cfg(test)]
    run_chunk_hook(AFTER_PLAN);
    let halt = || stopped() || cancel.load(Ordering::SeqCst);
    // Before anything names the folder: `files_dir()` creates it, and after a wipe nothing
    // may put a folder or a key row back under the root.
    if halt() {
        return Err("stopped".into());
    }
    let mut rnd = [0u8; 12];
    getrandom::fill(&mut rnd).map_err(|_| "Failed to read file".to_string())?;
    let tmp = super::file_transfer::files_dir().join(format!("{TEMP_PREFIX}{}.tmp", hex::encode(rnd)));
    let no_space = |e: String| if super::at_rest::is_disk_full(&e) { ERR_NO_SPACE.to_string() } else { e };
    let mut copy = super::at_rest::Writer::create(&tmp, CHUNK_PLAIN as u32, size).map_err(|e| {
        if !stopped() {
            let _ = super::at_rest::remove(&tmp);
        }
        no_space(e)
    })?;
    let mut cleaned = clean.into_reader(file);
    // From here the pass counts what its copy may still grow by: NTFS allocated it whole at
    // `set_len`, so free space already lacks it there and counting it again refuses others.
    let step = |sent: u64, total: u64| {
        need.store(super::disk_space::may_grow(&tmp), Ordering::SeqCst);
        progress(sent, total);
    };
    step(0, size);
    let full = AtomicBool::new(false);
    let tee = Tee { src: &mut cleaned, copy: &mut copy, chunk: Vec::with_capacity(CHUNK_PLAIN as usize), at: 0, index: 0, left: size, cancel, progress: &step, size, full: &full };
    let sealed = blob::encrypt(tee, size, |_, _| Ok(()));
    drop(copy);
    // The Tee reads exactly `size`: only `finish` sees a source that grew past its plan.
    let finished = sealed.is_ok() && cleaned.finish().is_ok();
    let fail = |e: String| {
        if !stopped() {
            let _ = super::at_rest::remove(&tmp);
        }
        e
    };
    let sealed = sealed.map_err(|e| {
        fail(if halt() {
            "stopped".into()
        } else if full.load(Ordering::SeqCst) {
            ERR_NO_SPACE.into()
        } else {
            format!("Failed to read file: {e}")
        })
    })?;
    // A source that changed while it was read is refused: the plan and the pass could
    // disagree (F4a); the copy itself must re-walk clean (F4b).
    if !finished || source_id(src).ok().as_ref() != Some(&before) {
        return Err(fail(ERR_SOURCE_CHANGED.into()));
    }
    if !super::strip_stream::rewalk_clean(&tmp, ext, kind).map_err(fail)? {
        return Err(fail(super::media_strip::REFUSED.into()));
    }
    // Here, off the event loop: it waits while the copy takes its name, and the sync that
    // belongs to that finds nothing left to write.
    super::at_rest::sync_temp(&tmp).map_err(|e| fail(no_space(e)))?;
    let mut salt = [0u8; 16];
    getrandom::fill(&mut salt).map_err(|_| fail("Failed to read file".into()))?;
    let sha256 = hex::encode(sealed.plain_sha256);
    let file_id = super::file_commit::file_id_for(&super::file_commit::FileCommit {
        author,
        mid,
        size,
        sha256: &sha256,
        name,
        ext,
        vthumb: None,
    });
    if halt() {
        return Err(fail("stopped".into()));
    }
    let final_path = super::file_transfer::final_file_path(&file_id, ext);
    let temp = TempCopy(Some(tmp));
    Ok(LargeSealed { sealed: SealedSend { sealed, salt }, at_rest_path: final_path, temp, size, sha256, file_id, order_us, guard: None })
}

/// Test seam: the copy's write of chunk `index` fails as `error` would (a full disk).
#[cfg(test)]
pub(crate) fn fail_copy_write_for_test(at: Option<(u32, std::io::ErrorKind)>) {
    *write_failure().lock().unwrap_or_else(|p| p.into_inner()) = at;
}

#[cfg(test)]
fn write_failure() -> &'static Mutex<Option<(u32, std::io::ErrorKind)>> {
    static F: OnceLock<Mutex<Option<(u32, std::io::ErrorKind)>>> = OnceLock::new();
    F.get_or_init(Default::default)
}

#[cfg(test)]
fn injected_write_failure(index: u32) -> Option<String> {
    let at = *write_failure().lock().unwrap_or_else(|p| p.into_inner());
    at.filter(|(i, _)| *i == index).map(|(_, kind)| super::at_rest::write_error("Failed to write chunk", std::io::Error::from(kind)))
}

#[cfg(test)]
thread_local! {
    static PASSES_HELD: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

/// Marks this thread as holding the passes lock while alive.
#[cfg(test)]
struct PassesHeld;

#[cfg(test)]
impl PassesHeld {
    fn set() -> PassesHeld {
        PASSES_HELD.with(|h| h.set(true));
        PassesHeld
    }
}

#[cfg(test)]
impl Drop for PassesHeld {
    fn drop(&mut self) {
        PASSES_HELD.with(|h| h.set(false));
    }
}

/// Whether this thread holds the passes lock (a route judge must not read the store under it).
#[cfg(test)]
pub(crate) fn passes_held_here() -> bool {
    PASSES_HELD.with(|h| h.get())
}

#[cfg(test)]
type ChunkHook = Box<dyn FnMut(u32) + Send>;

#[cfg(test)]
fn chunk_hook() -> &'static Mutex<Option<ChunkHook>> {
    static H: OnceLock<Mutex<Option<ChunkHook>>> = OnceLock::new();
    H.get_or_init(Default::default)
}

/// The hook's index between the plan and the pass (where a source can change under its plan).
#[cfg(test)]
pub(crate) const AFTER_PLAN: u32 = u32::MAX;

/// Runs after each chunk the pass stores (a source changing, a wipe arriving), and once
/// with [`AFTER_PLAN`].
#[cfg(test)]
pub(crate) fn set_chunk_hook(f: Option<ChunkHook>) {
    *chunk_hook().lock().unwrap_or_else(|p| p.into_inner()) = f;
}

#[cfg(test)]
fn run_chunk_hook(i: u32) {
    if let Some(f) = chunk_hook().lock().unwrap_or_else(|p| p.into_inner()).as_mut() {
        f(i);
    }
}

#[cfg(test)]
#[path = "large_send_tests.rs"]
mod tests;
