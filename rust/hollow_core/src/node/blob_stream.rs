//! Fill streams (storage nodes phase 1, track S6): what the at-rest loopback may serve of a file
//! a storage-node fill is still writing, so a video plays while its chunks arrive.
//!
//! An entry is named by a random 128-bit id (never the file id or the blob id) and maps to a
//! path Rust computed; the loopback serves only chunks the fill marked present (each one already
//! verified against the blob's index), asks the fill for missing ones, and waits a bounded time.
//! A revoked entry (a strip, a hash mismatch, a hide, a wipe) is gone from the book at once, so
//! no byte of a blob that failed its file id is served again. A completed entry stays as an
//! alias of the final file for the process, so a paused player resumes after completion.

use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// Live (still filling) entries per process; the idlest unattached one makes room.
pub(crate) const STREAMS_MAX: usize = 16;
/// Completed entries kept as aliases of their final file, least recently requested evicted.
pub(crate) const ALIASES_MAX: usize = 256;
/// A live entry no fill holds and no player asked for this long is dropped.
const IDLE_DROP: Duration = Duration::from_secs(120);
/// A request within this window marks the entry as being played (fill priority).
const PLAYING_WINDOW: Duration = Duration::from_secs(30);
/// Plaintext bytes per chunk: one blob chunk is one at-rest chunk.
pub(crate) const CHUNK: u64 = super::blob::CHUNK_PLAIN;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum State {
    Live,
    Complete,
    Revoked,
}

/// What a wait for a chunk ended with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Wait {
    Ready,
    Timeout,
    Gone,
}

struct Inner {
    path: PathBuf,
    present: Vec<bool>,
    wants: BTreeSet<u32>,
    state: State,
    last_request: Option<Instant>,
    touched: Instant,
    attached: bool,
}

/// One file a fill is writing (or wrote), as the loopback and the fill share it.
pub(crate) struct FillStream {
    pub(crate) id: String,
    device: String,
    fid: String,
    ext: String,
    pub(crate) size: u64,
    pub(crate) chunks: u32,
    inner: Mutex<Inner>,
    /// Bumped on every presence, completion or revocation change (no lost wake-ups).
    changed: watch::Sender<u64>,
    /// Bumped on every new want.
    wanted: watch::Sender<u64>,
}

impl std::fmt::Debug for FillStream {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FillStream").field("size", &self.size).field("chunks", &self.chunks).finish_non_exhaustive()
    }
}

fn bump(tx: &watch::Sender<u64>) {
    tx.send_modify(|v| *v = v.wrapping_add(1));
}

impl FillStream {
    fn lock(&self) -> std::sync::MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub(crate) fn ext(&self) -> &str {
        &self.ext
    }

    pub(crate) fn state(&self) -> State {
        self.lock().state
    }

    pub(crate) fn path(&self) -> PathBuf {
        self.lock().path.clone()
    }

    /// A fill took the entry over: the chunks its partial holds, and where it writes.
    pub(crate) fn attach(&self, path: &Path, present: &[bool]) {
        let mut g = self.lock();
        if g.state != State::Live {
            return;
        }
        g.path = path.to_path_buf();
        g.present = present.to_vec();
        g.present.resize(self.chunks as usize, false);
        let have = g.present.clone();
        g.wants.retain(|i| !have.get(*i as usize).copied().unwrap_or(true));
        g.attached = true;
        g.touched = Instant::now();
        drop(g);
        bump(&self.changed);
    }

    /// The fill ended without completing (a failure, a cancel): the entry waits for the next.
    pub(crate) fn detach(&self) {
        let mut g = self.lock();
        g.attached = false;
        g.touched = Instant::now();
        drop(g);
        bump(&self.changed);
    }

    pub(crate) fn set_present(&self, i: u32) {
        let mut g = self.lock();
        if let Some(p) = g.present.get_mut(i as usize) {
            *p = true;
        }
        g.wants.remove(&i);
        drop(g);
        bump(&self.changed);
    }

    pub(crate) fn is_present(&self, i: u32) -> bool {
        let g = self.lock();
        g.state == State::Complete || g.present.get(i as usize).copied().unwrap_or(false)
    }

    /// Ask the fill for chunk `i` (a player is waiting on it).
    pub(crate) fn want(&self, i: u32) {
        if i >= self.chunks {
            return;
        }
        let mut g = self.lock();
        if g.state != State::Live || g.present.get(i as usize).copied().unwrap_or(false) || !g.wants.insert(i) {
            return;
        }
        drop(g);
        bump(&self.changed);
        bump(&self.wanted);
    }

    pub(crate) fn wants(&self) -> BTreeSet<u32> {
        self.lock().wants.clone()
    }

    pub(crate) fn want_signal(&self) -> watch::Receiver<u64> {
        self.wanted.subscribe()
    }

    /// A player asked for something: keeps the entry alive and marks it as playing.
    pub(crate) fn touch(&self) {
        let now = Instant::now();
        let mut g = self.lock();
        g.last_request = Some(now);
        g.touched = now;
    }

    /// Whether a player asked for this file within the last half minute.
    pub(crate) fn playing(&self) -> bool {
        self.lock().last_request.is_some_and(|t| t.elapsed() < PLAYING_WINDOW)
    }

    /// The fill completed: the entry now reads the final file, for the process's life.
    pub(crate) fn complete(&self, final_path: &Path) {
        {
            let mut g = self.lock();
            if g.state != State::Live {
                return;
            }
            g.state = State::Complete;
            g.path = final_path.to_path_buf();
            g.attached = false;
            g.wants.clear();
        }
        bump(&self.changed);
        book_mut(|b| b.trim_aliases());
    }

    fn revoke_inner(&self) {
        {
            let mut g = self.lock();
            g.state = State::Revoked;
            g.attached = false;
            g.wants.clear();
        }
        bump(&self.changed);
    }

    /// Wait until chunk `i` is present, the entry is revoked, or `max` passes.
    pub(crate) async fn wait_present(&self, i: u32, max: Duration) -> Wait {
        let mut rx = self.changed.subscribe();
        let deadline = tokio::time::Instant::now() + max;
        loop {
            match self.state() {
                State::Revoked => return Wait::Gone,
                State::Complete => return Wait::Ready,
                State::Live if self.is_present(i) => return Wait::Ready,
                State::Live => {}
            }
            self.want(i);
            match tokio::time::timeout_at(deadline, rx.changed()).await {
                Ok(Ok(())) => {}
                Ok(Err(_)) => return Wait::Gone,
                Err(_) => {
                    return if self.is_present(i) { Wait::Ready } else { Wait::Timeout };
                }
            }
        }
    }

    /// Wait until the entry reads another path than `old` (completion moved it), it is
    /// revoked, or `max` passes.
    pub(crate) async fn wait_moved(&self, old: &Path, max: Duration) {
        let mut rx = self.changed.subscribe();
        let deadline = tokio::time::Instant::now() + max;
        while self.path() == old && self.state() != State::Revoked {
            if !matches!(tokio::time::timeout_at(deadline, rx.changed()).await, Ok(Ok(()))) {
                return;
            }
        }
    }

    /// Wait until the first and last chunks are present (a player's first requests read
    /// both) or the file completed.
    pub(crate) async fn wait_ready(&self, max: Duration) -> Wait {
        let last = self.chunks.saturating_sub(1);
        let deadline = tokio::time::Instant::now() + max;
        for i in [0, last] {
            let left = deadline.saturating_duration_since(tokio::time::Instant::now());
            match self.wait_present(i, left).await {
                Wait::Ready => {}
                other => return other,
            }
        }
        Wait::Ready
    }

    pub(crate) fn url(&self) -> Result<String, String> {
        super::at_rest_server::fill_url(&self.id, &self.ext)
    }
}

#[derive(Default)]
struct Book {
    by_id: HashMap<String, Arc<FillStream>>,
    by_file: HashMap<(String, String), String>,
}

impl Book {
    fn drop_entry(&mut self, id: &str) {
        if let Some(e) = self.by_id.remove(id) {
            let key = (e.device.clone(), e.fid.clone());
            if self.by_file.get(&key).is_some_and(|v| v == id) {
                self.by_file.remove(&key);
            }
        }
    }

    fn live(&self) -> Vec<Arc<FillStream>> {
        self.by_id.values().filter(|e| e.state() == State::Live).cloned().collect()
    }

    /// Drop live entries nobody holds or asked for in [`IDLE_DROP`].
    fn expire(&mut self) {
        let idle: Vec<String> = self
            .live()
            .into_iter()
            .filter(|e| {
                let g = e.lock();
                !g.attached && g.touched.elapsed() >= IDLE_DROP
            })
            .map(|e| e.id.clone())
            .collect();
        for id in idle {
            if let Some(e) = self.by_id.get(&id) {
                e.revoke_inner();
            }
            self.drop_entry(&id);
        }
    }

    fn trim_aliases(&mut self) {
        let mut done: Vec<(Instant, String)> = self
            .by_id
            .values()
            .filter(|e| e.state() == State::Complete)
            .map(|e| (e.lock().touched, e.id.clone()))
            .collect();
        if done.len() <= ALIASES_MAX {
            return;
        }
        done.sort();
        let over = done.len() - ALIASES_MAX;
        for (_, id) in done.into_iter().take(over) {
            self.drop_entry(&id);
        }
    }
}

fn book() -> &'static Mutex<Book> {
    static BOOK: OnceLock<Mutex<Book>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

fn book_mut<R>(f: impl FnOnce(&mut Book) -> R) -> R {
    let mut g = book().lock().unwrap_or_else(|p| p.into_inner());
    f(&mut g)
}

fn new_id() -> Option<String> {
    let mut raw = [0u8; 16];
    getrandom::fill(&mut raw).ok()?;
    Some(hex::encode(raw))
}

/// The entry for (`device`, `fid`), made if there is none; `None` when the book holds
/// [`STREAMS_MAX`] live entries a fill or a player is still using. A revoked entry is never
/// returned: a new one (a new id) replaces it.
pub(crate) fn open(device: &str, fid: &str, ext: &str, size: u64, path: &Path) -> Option<Arc<FillStream>> {
    book_mut(|b| {
        b.expire();
        let key = (device.to_string(), fid.to_string());
        if let Some(id) = b.by_file.get(&key).cloned()
            && let Some(e) = b.by_id.get(&id)
        {
            if e.state() != State::Revoked {
                return Some(e.clone());
            }
            b.drop_entry(&id);
        }
        let live = b.live();
        if live.len() >= STREAMS_MAX {
            let victim = live
                .iter()
                .filter(|e| !e.lock().attached)
                .min_by_key(|e| e.lock().touched)
                .map(|e| e.id.clone())?;
            if let Some(e) = b.by_id.get(&victim) {
                e.revoke_inner();
            }
            b.drop_entry(&victim);
        }
        let chunks = size.div_ceil(CHUNK) as u32;
        let id = new_id()?;
        let now = Instant::now();
        let e = Arc::new(FillStream {
            id: id.clone(),
            device: device.to_string(),
            fid: fid.to_string(),
            ext: ext.to_string(),
            size,
            chunks,
            inner: Mutex::new(Inner {
                path: path.to_path_buf(),
                present: vec![false; chunks as usize],
                wants: BTreeSet::new(),
                state: State::Live,
                last_request: None,
                touched: now,
                attached: false,
            }),
            changed: watch::channel(0).0,
            wanted: watch::channel(0).0,
        });
        b.by_file.insert(key, id.clone());
        b.by_id.insert(id, e.clone());
        Some(e)
    })
}

/// The live or completed entry for (`device`, `fid`).
pub(crate) fn find(device: &str, fid: &str) -> Option<Arc<FillStream>> {
    book_mut(|b| {
        let id = b.by_file.get(&(device.to_string(), fid.to_string()))?;
        b.by_id.get(id).filter(|e| e.state() != State::Revoked).cloned()
    })
}

/// The entry a loopback URL names. The process token was checked first; the id is 128 random
/// bits, so it is looked up, never guessed.
pub(crate) fn by_id(id: &str) -> Option<Arc<FillStream>> {
    book_mut(|b| b.by_id.get(id).filter(|e| e.state() != State::Revoked).cloned())
}

/// Stop serving `fid` on every device of this process (a strip, a mismatch, a hide).
pub(crate) fn revoke_file(fid: &str) {
    book_mut(|b| {
        let ids: Vec<String> = b.by_id.values().filter(|e| e.fid == fid).map(|e| e.id.clone()).collect();
        for id in ids {
            if let Some(e) = b.by_id.get(&id) {
                e.revoke_inner();
            }
            b.drop_entry(&id);
        }
    });
}

/// `fid`'s bytes landed (a peer, a push, another fill): its live entries read the final file
/// from now on, so a player mid-file goes on; a final file outside files/ (where every landing
/// puts it) is never aliased, the entries just end.
pub(crate) fn file_landed(fid: &str, final_path: &Path) {
    let in_files = final_path.parent() == Some(crate::vault::pipeline::files_dir().as_path());
    let live: Vec<Arc<FillStream>> =
        book_mut(|b| b.by_id.values().filter(|e| e.fid == fid && e.state() == State::Live).cloned().collect());
    if live.is_empty() {
        return;
    }
    if !in_files {
        revoke_file(fid);
        return;
    }
    for e in live {
        e.complete(final_path);
    }
}

/// Stop serving everything (a wipe).
pub(crate) fn revoke_all() {
    book_mut(|b| {
        for e in b.by_id.values() {
            e.revoke_inner();
        }
        b.by_id.clear();
        b.by_file.clear();
    });
}

#[cfg(test)]
pub(crate) fn age_for_test(e: &FillStream, by: Duration) {
    let mut g = e.lock();
    if let Some(t) = g.touched.checked_sub(by) {
        g.touched = t;
    }
    if let Some(t) = g.last_request.and_then(|t| t.checked_sub(by)) {
        g.last_request = Some(t);
    }
}

#[cfg(test)]
#[path = "blob_stream_tests.rs"]
mod tests;
