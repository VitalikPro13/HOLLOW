//! A large send outlives the process that prepared it. Its row (`storage::messages::
//! large_sends`) is committed before the pass reads the file; at the next node start, and
//! on every tick after it, each row left without a pass either goes on from zero under the
//! SAME message id and order stamp or becomes "not sent" with its reason.
//!
//! The id may be kept because an m1 id binds author, conversation and a nonce and no time
//! (`mid_commit`), and nobody has seen it yet; the stamp may, because a send stamp only has
//! to follow what its sender had seen when they pressed send (`chat_clock`). Keeping both
//! also makes a copy that somehow went out twice one post on every device.
//!
//! Only the main node ticks this: the push fetch and the iOS extension never start a pass.

use std::collections::{HashMap, HashSet};
use std::path::{Component, Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::blob_send;
use super::large_send::{self, LargeSealed, PassGuard, ERR_SOURCE_CHANGED};
use super::types::{NetworkEvent, NodeCommand};
use crate::storage::messages::{LargeSendRow, SourceStamp};
use crate::storage::MessageStore;

pub(crate) const ERR_SOURCE_GONE: &str = "storage_node:source_gone";
pub(crate) const ERR_TOO_OLD: &str = "storage_node:too_old";
pub(crate) const ERR_INTERRUPTED: &str = "storage_node:interrupted";

/// A send this old is not taken up again: its post keeps its place in the conversation,
/// where nobody would see it any more.
const RESUME_MAX_AGE_MS: i64 = 24 * 3_600_000;
/// A stamp this far ahead of our clock (`chat_clock` lets one run 5 min ahead) says the
/// clock is behind, as a computer's can be until it is told the time.
const AHEAD_MAX_MS: i64 = 10 * 60_000;
/// The send's own pass and two more: a file that takes the app down with it stops there.
pub(crate) const MAX_TRIES: i64 = 3;
/// A finished pass waits this long for the preview it asked for (the app gives a cut ten
/// seconds); the post goes without one after that.
#[cfg(not(test))]
const PREVIEW_WAIT: Duration = Duration::from_secs(15);
/// The movies the app cuts a preview of (Dart's `FileTransferNotifier._videoExtensions`).
const PREVIEWED: [&str; 6] = ["mp4", "webm", "mov", "mkv", "avi", "m4v"];
/// A failure is told for this long, then its row goes (and with it a phone's plain copy).
const FAILED_KEEP_MS: i64 = 7 * 86_400_000;

// ── where a source lies ─────────────────────────────────────────────────────

const ROOT_DATA: &str = "data";
const ROOT_DOCUMENTS: &str = "documents";
const ROOT_TEMP: &str = "temp";

/// The phone folders the file picker copies into (documents, temp), as this run finds them.
static PICK_FOLDERS: Mutex<(Option<PathBuf>, Option<PathBuf>)> = Mutex::new((None, None));

pub(crate) fn set_pick_folders(documents: Option<PathBuf>, temp: Option<PathBuf>) {
    *PICK_FOLDERS.lock().unwrap_or_else(|p| p.into_inner()) = (documents, temp);
}

fn root_folder(root: &str) -> Option<PathBuf> {
    let picks = || PICK_FOLDERS.lock().unwrap_or_else(|p| p.into_inner()).clone();
    match root {
        ROOT_DATA => crate::identity::data_dir().ok(),
        ROOT_DOCUMENTS => picks().0,
        ROOT_TEMP => picks().1,
        _ => None,
    }
}

/// How a row names `path`: relative to the folder of ours it lies in, since an update moves
/// an iPhone app's containers and a portable copy moves its data root.
fn stored_path(path: &Path) -> (String, String) {
    let real = path.canonicalize().ok();
    for root in [ROOT_DATA, ROOT_DOCUMENTS, ROOT_TEMP] {
        let folder = root_folder(root).and_then(|f| f.canonicalize().ok());
        if let (Some(real), Some(folder)) = (&real, folder)
            && let Some(rel) = real.strip_prefix(&folder).ok().and_then(Path::to_str)
        {
            return (root.to_owned(), rel.to_owned());
        }
    }
    (String::new(), path.to_string_lossy().into_owned())
}

/// Where the source of `row` lies in this run; `None` when its folder is not known here.
pub(crate) fn source_path(row: &LargeSendRow) -> Option<PathBuf> {
    let path = Path::new(&row.path);
    if row.root.is_empty() {
        return Some(path.to_path_buf());
    }
    if !path.components().all(|c| matches!(c, Component::Normal(_))) {
        return None;
    }
    root_folder(&row.root).map(|f| f.join(path))
}

fn stamp(path: &Path) -> std::io::Result<SourceStamp> {
    let m = std::fs::metadata(path)?;
    let ident = large_send::file_ident(&m);
    Ok(SourceStamp {
        len: m.len() as i64,
        modified_ns: m
            .modified()
            .ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .and_then(|d| i64::try_from(d.as_nanos()).ok()),
        dev: ident.map(|i| i.0 as i64),
        ino: ident.map(|i| i.1 as i64),
    })
}

/// Whether the source is still the file the person sent. A device number moves with a
/// reboot or a remount, and file numbers compare only within one: across a move, length
/// and time decide alone.
fn same_source(then: &SourceStamp, now: &SourceStamp) -> bool {
    then.len == now.len && then.modified_ns == now.modified_ns && (then.dev != now.dev || then.ino == now.ino)
}

/// The row of a send just asked for, its first pass counted; an error when the source
/// cannot be read.
#[allow(clippy::too_many_arguments)]
pub(crate) fn new_row(
    device: &str,
    peer: &str,
    mid: &str,
    text: &str,
    name: &str,
    ext: &str,
    album: Option<&str>,
    dims: (Option<u32>, Option<u32>),
    order_us: i64,
    size: u64,
    source: &Path,
) -> std::io::Result<LargeSendRow> {
    let (root, path) = stored_path(source);
    Ok(LargeSendRow {
        mid: mid.to_owned(),
        device: device.to_owned(),
        peer: peer.to_owned(),
        text: text.to_owned(),
        name: name.to_owned(),
        ext: ext.to_owned(),
        album: album.map(str::to_owned),
        width: dims.0,
        height: dims.1,
        thumb: None,
        preview_due: dims == (None, None) && PREVIEWED.contains(&ext),
        order_us,
        size,
        root,
        path,
        source: stamp(source)?,
        tries: 1,
        failed: None,
        failed_at: None,
    })
}

// ── the node loop a pass answers to ─────────────────────────────────────────

/// Weak, so a loop's channels still close with it.
struct NodeLoop {
    cmd: mpsc::WeakSender<NodeCommand>,
    events: mpsc::WeakSender<NetworkEvent>,
}

/// The running loop per local device. A pass outlives a node restarted in this process
/// (a new engine, a relay change) and hands its result to whichever loop runs then.
fn loops() -> &'static Mutex<HashMap<String, NodeLoop>> {
    static L: OnceLock<Mutex<HashMap<String, NodeLoop>>> = OnceLock::new();
    L.get_or_init(Default::default)
}

pub(crate) fn node_started(device: &str, cmd_tx: &mpsc::Sender<NodeCommand>, event_tx: &mpsc::Sender<NetworkEvent>) {
    let l = NodeLoop { cmd: cmd_tx.downgrade(), events: event_tx.downgrade() };
    loops().lock().unwrap_or_else(|p| p.into_inner()).insert(device.to_owned(), l);
}

fn cmd_of(device: &str) -> Option<mpsc::Sender<NodeCommand>> {
    loops().lock().unwrap_or_else(|p| p.into_inner()).get(device).and_then(|l| l.cmd.upgrade())
}

/// Whether the loop `cmd_tx` leads to has begun and is the one passes answer to.
#[cfg(test)]
pub(crate) fn answers_to(device: &str, cmd_tx: &mpsc::Sender<NodeCommand>) -> bool {
    cmd_of(device).is_some_and(|c| c.same_channel(cmd_tx))
}

pub(crate) fn events_of(device: &str) -> Option<mpsc::Sender<NetworkEvent>> {
    loops().lock().unwrap_or_else(|p| p.into_inner()).get(device).and_then(|l| l.events.upgrade())
}

pub(crate) async fn emit(device: &str, ev: NetworkEvent) {
    if let Some(tx) = events_of(device) {
        let _ = tx.send(ev).await;
    }
}

/// Give a finished pass to `device`'s loop. With none running it is dropped, its copy with
/// it, and the row makes a later start run the pass again.
pub(crate) async fn hand_over(device: &str, mut cmd: NodeCommand) {
    while let Some(tx) = cmd_of(device) {
        match tx.send(cmd).await {
            Ok(()) => return,
            Err(e) if cmd_of(device).is_some_and(|now| !now.same_channel(&tx)) => cmd = e.0,
            Err(_) => return,
        }
    }
}

/// `mid` is not sent, for `why`: its row and its card say so. Nothing is said of a send
/// that was ended meanwhile, nor when the row cannot be written: it is still pending then,
/// and a card offering Try again beside it could send the file twice.
pub(crate) async fn fail(device: &str, mid: &str, why: &str, db_path: &str, db_passphrase: &str) {
    let (d, m, w) = (device.to_owned(), mid.to_owned(), why.to_owned());
    let failed = with_store(db_path, db_passphrase, move |s| s.large_send_fail(&d, &m, &w, super::types::now_ms())).await;
    match failed {
        Ok(true) => emit(device, NetworkEvent::FileFailed { file_id: mid.to_owned(), error: why.to_owned() }).await,
        Ok(false) => {}
        Err(why) => hollow_log!("[HOLLOW-FILE] A large send's failure was not kept, so it stays pending: {why}"),
    }
}

/// The pass of `mid` ended and says no more: the app reads the row to see whether the send
/// waits, and drops its card when there is neither row nor post.
pub(crate) fn over(mid: &str) -> NetworkEvent {
    NetworkEvent::LargePass { message_id: mid.to_owned(), name: String::new(), sent: 0, total: 0, done: true }
}

/// Tell the app that `mid` was ended while no pass of it runs (a running one says so itself).
/// Best effort: a chat loaded again finds the send gone too.
pub(crate) fn tell_ended(device: &str, mid: &str) {
    if !large_send::is_running(mid)
        && let Some(tx) = events_of(device)
    {
        let _ = tx.try_send(over(mid));
    }
}

pub(crate) async fn with_store<T: Send + 'static>(
    db_path: &str,
    db_passphrase: &str,
    f: impl FnOnce(&MessageStore) -> Result<T, String> + Send + 'static,
) -> Result<T, String> {
    let (p, q) = (db_path.to_owned(), db_passphrase.to_owned());
    tokio::task::spawn_blocking(move || f(&*MessageStore::lease(&p, &q)?))
        .await
        .map_err(|_| "a store task ended early".to_string())?
}

// ── what a pass waits for ───────────────────────────────────────────────────

/// Rung whenever something a waiting pass looks at may have changed: a preview came, a send
/// was ended, the relay answered, or 30 s went by.
fn changed() -> &'static tokio::sync::Notify {
    static N: OnceLock<tokio::sync::Notify> = OnceLock::new();
    N.get_or_init(Default::default)
}

pub(crate) fn wake() {
    changed().notify_waiters();
}

#[cfg(not(test))]
fn preview_wait() -> Duration {
    PREVIEW_WAIT
}

#[cfg(test)]
static TEST_PREVIEW_WAIT: Mutex<Duration> = Mutex::new(Duration::ZERO);

/// No app answers a harness node, so none is waited for unless a test says so.
#[cfg(test)]
fn preview_wait() -> Duration {
    *TEST_PREVIEW_WAIT.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
pub(crate) fn set_preview_wait_for_test(wait: Duration) {
    *TEST_PREVIEW_WAIT.lock().unwrap_or_else(|p| p.into_inner()) = wait;
}

/// The row to post `row`'s finished pass from, with the preview the pass asked the app for at
/// `asked` if it comes in time; `None` when the send was ended.
pub(crate) async fn posted_row(
    row: &LargeSendRow,
    asked: Instant,
    guard: &PassGuard,
    db_path: &str,
    db_passphrase: &str,
) -> Option<LargeSendRow> {
    loop {
        let woken = changed().notified();
        if guard.ended() {
            return None;
        }
        let (d, mid) = (row.device.clone(), row.mid.clone());
        let now = match with_store(db_path, db_passphrase, move |s| s.large_send_pending(&d, &mid)).await {
            Ok(held) => held?,
            Err(_) => return Some(row.clone()),
        };
        let left = preview_wait().saturating_sub(asked.elapsed());
        if !now.preview_due || left.is_zero() {
            return Some(now);
        }
        let _ = tokio::time::timeout(left, woken).await;
    }
}

/// Take back the try a pass counted: it was not cut short, its send only waits.
pub(crate) async fn uncount(device: &str, mid: &str, db_path: &str, db_passphrase: &str) {
    let (d, m) = (device.to_owned(), mid.to_owned());
    if let Err(why) = with_store(db_path, db_passphrase, move |s| s.large_send_uncount(&d, &m)).await {
        hollow_log!("[HOLLOW-FILE] A waiting large send counts as a try: {why}");
    }
}

/// Whether nothing can judge `row`'s route now: no relay session, or our node silent after
/// its status was asked for again.
async fn unanswered(row: &LargeSendRow, local_master: &str, max_age_ms: i64, db_path: &str, db_passphrase: &str) -> Result<bool, String> {
    if !blob_send::relay_answered(&row.device) {
        return Ok(true);
    }
    large_send::refresh_status(local_master, db_path, db_passphrase, max_age_ms).await;
    let (d, m, peer, size) = (row.device.clone(), local_master.to_owned(), super::resolver::resolve(&row.peer), row.size);
    with_store(db_path, db_passphrase, move |s| {
        let own = blob_send::send_route(&blob_send::route_facts(s, &m, &d, &peer, true, size, None)).own;
        Ok(blob_send::unanswered(s, &m, &d, &own))
    })
    .await
}

/// Waits until the relay and our node answer for the sealed send `mid` and gives back its row
/// as it is then; `None` when the send was ended meanwhile, an error when it grew too old.
/// Its source is not looked at again: the sealed copy is the file the person sent.
pub(crate) async fn answered(
    device: &str,
    mid: &str,
    local_master: &str,
    l: &LargeSealed,
    db_path: &str,
    db_passphrase: &str,
) -> Result<Option<LargeSendRow>, &'static str> {
    loop {
        let woken = changed().notified();
        if l.ended() {
            return Ok(None);
        }
        let (d, m) = (device.to_owned(), mid.to_owned());
        match with_store(db_path, db_passphrase, move |s| s.large_send_pending(&d, &m)).await {
            Ok(None) => return Ok(None),
            Ok(Some(row)) => {
                if too_old(&row, super::types::now_ms()) {
                    return Err(ERR_TOO_OLD);
                }
                let max_age = large_send::REFRESH_AT_END_MS;
                // With no loop to take it the pass would be thrown away.
                if !clock_behind(&row, super::types::now_ms()) && cmd_of(device).is_some() && unanswered(&row, local_master, max_age, db_path, db_passphrase).await == Ok(false) {
                    return Ok(Some(row));
                }
            }
            Err(why) => hollow_log!("[HOLLOW-FILE] A sealed large send waits on: {why}"),
        }
        woken.await;
    }
}

// ── going on after a restart ────────────────────────────────────────────────

/// What a row without a running pass comes to.
#[derive(Debug, PartialEq, Eq)]
enum Verdict {
    /// Nothing is owed: the post is stored, or its recipient is no friend any more.
    End,
    Fail(&'static str),
    /// Our clock is behind the send, so its age cannot be told yet.
    Wait,
    Go,
}

fn judge(store: &MessageStore, local_master: &str, row: &LargeSendRow, now_ms: i64) -> Result<Verdict, String> {
    if store.large_send_stored(&row.mid)? {
        return Ok(Verdict::End);
    }
    let peer = super::resolver::resolve(&row.peer);
    if peer != local_master {
        let friend = store.get_friend_status(&peer)?.as_deref() == Some("accepted");
        if !friend || super::blocklist::is_blocked(&peer) {
            return Ok(Verdict::End);
        }
    }
    Ok(judge_source(row, now_ms))
}

fn too_old(row: &LargeSendRow, now_ms: i64) -> bool {
    now_ms.saturating_sub(row.order_us / 1000) >= RESUME_MAX_AGE_MS
}

fn clock_behind(row: &LargeSendRow, now_ms: i64) -> bool {
    (row.order_us / 1000).saturating_sub(now_ms) > AHEAD_MAX_MS
}

fn judge_source(row: &LargeSendRow, now_ms: i64) -> Verdict {
    if clock_behind(row, now_ms) {
        return Verdict::Wait;
    }
    if too_old(row, now_ms) {
        return Verdict::Fail(ERR_TOO_OLD);
    }
    let Some(now) = source_path(row).and_then(|p| stamp(&p).ok()) else {
        return Verdict::Fail(ERR_SOURCE_GONE);
    };
    if !same_source(&row.source, &now) {
        return Verdict::Fail(ERR_SOURCE_CHANGED);
    }
    if row.tries >= MAX_TRIES {
        return Verdict::Fail(ERR_INTERRUPTED);
    }
    Verdict::Go
}

/// Settle every row no pass runs for: what must be told, and the oldest one that may go on.
fn settle(store: &MessageStore, local_master: &str, device: &str) -> Result<(Vec<NetworkEvent>, Option<LargeSendRow>), String> {
    let now = super::types::now_ms();
    let (mut told, mut next) = (Vec::new(), None);
    for row in store.large_sends()? {
        // Read after the rows: a pass that ended in between already settled its own, and
        // every write below asks for a row that is still pending.
        if large_send::is_running(&row.mid) {
            continue;
        }
        if row.device != device {
            store.large_send_end(&row.mid)?;
            continue;
        }
        if row.failed.is_some() {
            if row.failed_at.is_none_or(|at| now.saturating_sub(at) > FAILED_KEEP_MS) {
                store.large_send_end(&row.mid)?;
            }
            continue;
        }
        match judge(store, local_master, &row, now)? {
            Verdict::Go if next.is_none() => next = Some(row),
            Verdict::Go | Verdict::Wait => {}
            Verdict::End => {
                store.large_send_end(&row.mid)?;
                told.push(over(&row.mid));
            }
            Verdict::Fail(why) => {
                if store.large_send_fail(device, &row.mid, why, now)? {
                    hollow_log!("[HOLLOW-FILE] An interrupted large send was not sent ({why})");
                    told.push(NetworkEvent::FileFailed { file_id: row.mid, error: why.to_owned() });
                }
            }
        }
    }
    Ok((told, next))
}

fn scanning() -> &'static Mutex<HashSet<String>> {
    static S: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    S.get_or_init(Default::default)
}

/// From the node loop, every 30 s and when the relay names its floor: take up what an
/// earlier run left, one send at a time, so one that brings the app down never costs the
/// others a try.
pub(crate) fn tick(device: &str, local_master: &str, db_path: &str, db_passphrase: &str) {
    wake();
    if large_send::stopped() || !scanning().lock().unwrap_or_else(|p| p.into_inner()).insert(device.to_owned()) {
        return;
    }
    let (d, m, p, q) = (device.to_owned(), local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
    tokio::spawn(async move {
        let done = scan(&d, &m, &p, &q).await;
        scan_ended(&d, done);
    });
}

fn scan_ended(device: &str, done: Result<(), String>) {
    if let Err(why) = done {
        hollow_log!("[HOLLOW-FILE] Interrupted large sends wait: {why}");
    }
    scanning().lock().unwrap_or_else(|p| p.into_inner()).remove(device);
}

async fn scan(device: &str, local_master: &str, db_path: &str, db_passphrase: &str) -> Result<(), String> {
    let (d, m) = (device.to_owned(), local_master.to_owned());
    let (told, next) = with_store(db_path, db_passphrase, move |s| settle(s, &m, &d)).await?;
    for ev in told {
        emit(device, ev).await;
    }
    let Some(row) = next else { return Ok(()) };
    // Neither is known right after a start or while offline; the send waits for them. A
    // refusal is the pass's own to tell.
    if unanswered(&row, local_master, blob_send::STATUS_FRESH_MS, db_path, db_passphrase).await? {
        return Ok(());
    }
    let Some(guard) = large_send::begin(&row.mid, device, row.tries + 1, true) else { return Ok(()) };
    let (d, mid) = (device.to_owned(), row.mid.clone());
    let left = with_store(db_path, db_passphrase, move |s| {
        // Counted before anything of the file is read, so a crash in this pass counts.
        if !s.large_send_try(&d, &mid, MAX_TRIES)? {
            return Ok(None);
        }
        s.drop_unposted_large(&mid).map(Some)
    })
    .await?;
    let Some(copies) = left else { return Ok(()) };
    remove_copies(copies).await;
    let n = row.tries + 1;
    hollow_log!("[HOLLOW-FILE] Preparing an interrupted large send again (pass {n})");
    large_send::start(row, guard, local_master.to_owned(), db_path.to_owned(), db_passphrase.to_owned());
    Ok(())
}

/// Removes the copies of a pass whose post never came, off the loop.
pub(crate) async fn remove_copies(paths: Vec<String>) {
    let _ = tokio::task::spawn_blocking(move || {
        for p in paths.iter().filter(|_| !large_send::stopped()) {
            let _ = super::at_rest::remove(Path::new(p));
        }
    })
    .await;
}

#[cfg(test)]
pub(crate) fn reset_for_test() {
    scanning().lock().unwrap_or_else(|p| p.into_inner()).clear();
    set_pick_folders(None, None);
    set_preview_wait_for_test(Duration::ZERO);
}

#[cfg(test)]
#[path = "large_resume_tests.rs"]
mod tests;
