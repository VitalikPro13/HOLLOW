//! The per-device media budget (storage track S10).
//!
//! Server channel media that other people posted is kept up to a limit the person sets
//! (platform default 25 GB on computers, 10 GB on phones, or none); past it the files
//! this person has not opened for the longest time lose their BYTES, never their row or
//! card, and come back only on a tap. DMs, Saved messages and our own posts are never
//! counted or removed. This pass is the only thing that evicts server media.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::storage::{BudgetRow, MessageStore};
use crate::vault::content_store::is_content_id;

/// `app_settings` key: a positive MB count, or "none" for no limit. Absent = the default.
pub(crate) const SETTING: &str = "media_budget_mb";
const MIGRATED: &str = "media_budget_migrated";
/// The caps S10 replaced; read once by the migration, then deleted.
const OLD_FILES_CAP: &str = "files_cache_cap_mb";
const OLD_VAULT_CAP: &str = "vault_cache_cap_mb";

/// The limits Settings offers, in MB.
pub(crate) const OPTIONS_MB: [u64; 6] = [2048, 5120, 10240, 25600, 51200, 102400];
const MB: u64 = 1024 * 1024;

/// One pass removes at most this much, so a first run over budget drains gradually.
pub(crate) const PER_PASS_FILES: usize = 64;
pub(crate) const PER_PASS_BYTES: u64 = 4 << 30;
/// A file shown this recently is on screen now.
pub(crate) const VIEW_GRACE_MS: i64 = 10 * 60_000;
/// A pass over the limit brings use down to this share of it, so it does not run again
/// after every download.
const TARGET_PERCENT: u64 = 90;

const STAMP_CAP: usize = 4096;
const PIN_CAP: usize = 64;
/// A held file (a player or viewer open on it) counts as in use this long after the
/// holder's last refresh.
pub(crate) const PIN_TTL_MS: i64 = 3 * 60_000;

const AUDIO_MAX_AGE_MS: i64 = 30 * 24 * 3_600_000;
const AUDIO_CAP_BYTES: u64 = 512 * MB;

pub(crate) fn platform_default_mb() -> u64 {
    if cfg!(any(target_os = "ios", target_os = "android")) { 10240 } else { 25600 }
}

/// The limit in MB a saved value means; `None` = no limit.
pub(crate) fn limit_mb(saved: Option<&str>) -> Option<u64> {
    match saved.map(str::trim) {
        Some("none") => None,
        Some(v) => Some(v.parse::<u64>().ok().filter(|n| *n > 0).unwrap_or_else(platform_default_mb)),
        None => Some(platform_default_mb()),
    }
}

/// What an old "Keep downloads up to" value becomes: a choice below the default is kept,
/// rounded UP to an offered option (the old cap covered DMs too, so the server share of
/// it was smaller; never stricter than what the person chose). `None` = the default.
pub(crate) fn migrated_cap_mb(old: Option<&str>) -> Option<u64> {
    let old = old?.trim().parse::<u64>().ok().filter(|n| *n > 0)?;
    let default = platform_default_mb();
    if old >= default {
        return None;
    }
    OPTIONS_MB.iter().copied().find(|o| *o >= old).filter(|o| *o < default)
}

/// One-time move from the replaced caps.
fn migrate_old_caps(store: &MessageStore) -> Result<(), String> {
    if store.load_setting(MIGRATED)?.is_some() {
        return Ok(());
    }
    if store.load_setting(SETTING)?.is_none()
        && let Some(mb) = migrated_cap_mb(store.load_setting(OLD_FILES_CAP)?.as_deref())
    {
        store.save_setting(SETTING, &mb.to_string())?;
    }
    store.delete_setting(OLD_FILES_CAP)?;
    store.delete_setting(OLD_VAULT_CAP)?;
    store.save_setting(MIGRATED, "1")
}

// ── which file a path is ─────────────────────────────────────────────────────

/// A file by identity, so a canonical path (`\\?\C:\...`, `/private/var/...`) and a
/// stored one name the same thing.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub(crate) enum MediaKey {
    /// `files/{file_id}.{ext}`
    File(String),
    /// `vault_cache/{content_id}.{ext}`, a real content id (a sender names a hidden share
    /// download, which is a `Path`)
    Content(String),
    /// Anything else, canonical.
    Path(PathBuf),
}

fn id_shaped(s: &str) -> bool {
    !s.is_empty() && s.len() <= 96 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}

/// `(stem, ext)` of a plain `{id}.{ext}` name, never a temp (`.x`, `a.b.c`).
fn plain_name(name: &str) -> Option<(&str, &str)> {
    let (stem, ext) = name.split_once('.')?;
    (id_shaped(stem) && !ext.is_empty() && ext.len() <= 16 && ext.bytes().all(|b| b.is_ascii_alphanumeric()))
        .then_some((stem, ext))
}

/// Canonical form of `p`; a file not there (yet, or any more) through its folder, so
/// both forms of one path agree either way.
fn canon(p: &Path) -> PathBuf {
    if let Ok(c) = std::fs::canonicalize(p) {
        return c;
    }
    match (p.parent().and_then(|d| std::fs::canonicalize(d).ok()), p.file_name()) {
        (Some(d), Some(n)) => d.join(n),
        _ => p.to_path_buf(),
    }
}

/// The key of `path` under data root `root` (both canonicalised here).
pub(crate) fn key_for(root: &Path, path: &Path) -> MediaKey {
    let path = canon(path);
    let root = canon(root);
    let name = path.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    if let (Some(parent), Some((stem, _))) = (path.parent(), plain_name(&name)) {
        if parent == root.join("files") {
            return MediaKey::File(stem.to_string());
        }
        if parent == root.join("vault_cache") && is_content_id(stem) {
            return MediaKey::Content(stem.to_string());
        }
    }
    MediaKey::Path(path)
}

// ── views, holds and live streams, per data root ────────────────────────────

#[derive(Default)]
struct Book {
    views: HashMap<PathBuf, HashMap<MediaKey, i64>>,
    holds: HashMap<PathBuf, HashMap<MediaKey, i64>>,
    serving: HashMap<PathBuf, HashMap<MediaKey, u32>>,
    flushing: HashSet<PathBuf>,
    stores: HashMap<PathBuf, (String, String)>,
}

fn book() -> std::sync::MutexGuard<'static, Book> {
    static BOOK: std::sync::OnceLock<Mutex<Book>> = std::sync::OnceLock::new();
    // A poisoned book still holds only RAM stamps; keep going.
    BOOK.get_or_init(Mutex::default).lock().unwrap_or_else(|e| e.into_inner())
}

fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as i64)
        .unwrap_or(0)
}

fn current_root() -> Option<PathBuf> {
    crate::identity::data_dir().ok().map(|r| canon(&r))
}

/// Let the book flush views for `root` into its database. Called at node start.
pub(crate) fn attach(root: &Path, db_path: &str, passphrase: &str) {
    book().stores.insert(canon(root), (db_path.to_string(), passphrase.to_string()));
}

/// The person's app showed, played or saved `path`. Display entry points only: a peer
/// asking for a file says nothing about what this person looks at.
pub(crate) fn note_view(path: &Path) {
    if let Some(root) = current_root() {
        note_view_in(&root, path, now_ms());
    }
}

pub(crate) fn note_view_in(root: &Path, path: &Path, at_ms: i64) {
    let root = canon(root);
    let key = key_for(&root, path);
    let job = {
        let mut b = book();
        let views = b.views.entry(root.clone()).or_default();
        let e = views.entry(key).or_insert(at_ms);
        *e = (*e).max(at_ms);
        if views.len() < STAMP_CAP {
            return;
        }
        // A gallery scroll past the cap must not age what it just showed: write the book
        // out. With no store to write to (or a flush already writing), keep the newest.
        match take_for_flush(&mut b, &root) {
            Some(job) => job,
            None => {
                if let Some(views) = b.views.get_mut(&root) {
                    keep_newest(views, STAMP_CAP * 3 / 4);
                }
                return;
            }
        }
    };
    // Display calls and the at-rest server's responses run here: never on their thread.
    off_thread(move || {
        let _ = job.run();
    });
}

fn keep_newest(views: &mut HashMap<MediaKey, i64>, keep: usize) {
    if views.len() <= keep {
        return;
    }
    let mut ats: Vec<i64> = views.values().copied().collect();
    ats.sort_unstable_by(|a, b| b.cmp(a));
    let floor = ats[keep - 1];
    let mut room = ats[..keep].iter().filter(|a| **a == floor).count();
    views.retain(|_, at| {
        if *at > floor {
            return true;
        }
        if *at == floor && room > 0 {
            room -= 1;
            return true;
        }
        false
    });
}

fn off_thread(job: impl FnOnce() + Send + 'static) {
    match tokio::runtime::Handle::try_current() {
        Ok(h) => {
            h.spawn_blocking(job);
        }
        Err(_) => {
            let _ = std::thread::Builder::new().name("media-views".into()).spawn(job);
        }
    }
}

/// A player or viewer holds `path` (`held = false` lets it go). Bounded per root: past
/// the cap the hold expiring first gives way.
pub(crate) fn hold(path: &Path, held: bool) {
    if let Some(root) = current_root() {
        hold_in(&root, path, held, now_ms());
    }
}

pub(crate) fn hold_in(root: &Path, path: &Path, held: bool, now: i64) {
    let root = canon(root);
    let key = key_for(&root, path);
    let mut b = book();
    let holds = b.holds.entry(root).or_default();
    holds.retain(|_, until| *until > now);
    if !held {
        holds.remove(&key);
        return;
    }
    if !holds.contains_key(&key) && holds.len() >= PIN_CAP
        && let Some(first) = holds.iter().min_by_key(|(k, u)| (**u, (*k).clone())).map(|(k, _)| k.clone())
    {
        holds.remove(&first);
    }
    holds.insert(key, now + PIN_TTL_MS);
}

/// While alive, the at-rest server is streaming this file.
pub(crate) struct Serving {
    root: PathBuf,
    key: MediaKey,
}

pub(crate) fn serving(path: &Path) -> Option<Serving> {
    let root = current_root()?;
    Some(serving_in(&root, path))
}

pub(crate) fn serving_in(root: &Path, path: &Path) -> Serving {
    let root = canon(root);
    let key = key_for(&root, path);
    *book().serving.entry(root.clone()).or_default().entry(key.clone()).or_insert(0) += 1;
    Serving { root, key }
}

impl Drop for Serving {
    fn drop(&mut self) {
        let mut b = book();
        if let Some(m) = b.serving.get_mut(&self.root)
            && let Some(n) = m.get_mut(&self.key)
        {
            *n -= 1;
            if *n == 0 {
                m.remove(&self.key);
            }
        }
    }
}

/// Files in use under `root` right now: held by a player or viewer, or streaming.
fn in_use(root: &Path, now: i64) -> HashSet<MediaKey> {
    let root = canon(root);
    let mut b = book();
    let mut out: HashSet<MediaKey> = b.serving.get(&root).map(|m| m.keys().cloned().collect()).unwrap_or_default();
    if let Some(h) = b.holds.get_mut(&root) {
        h.retain(|_, until| *until > now);
        out.extend(h.keys().cloned());
    }
    out
}

/// After a wipe: nothing of the old root may stay in RAM. Signals only, never waits.
pub(crate) fn forget_all() {
    let mut b = book();
    b.views.clear();
    b.holds.clear();
    b.stores.clear();
}

/// Whether `root` may still be read or written: not destroyed by this process, and its
/// database exists (a lease on a missing one would create it).
fn alive(root: &Path, db_path: &str) -> bool {
    // The wipe records the root as it was spelled; ours is canonical (`\\?\`, /private).
    let root = canon(root);
    !crate::api::wipe::destroyed_roots().iter().any(|r| canon(r) == root) && Path::new(db_path).exists()
}

/// One root's views on their way to its database. Dropping it ends the flight, so a
/// job that never ran still frees the root for the next flush.
struct FlushJob {
    root: PathBuf,
    db: String,
    pass: String,
    views: HashMap<MediaKey, i64>,
}

impl FlushJob {
    fn run(mut self) -> Result<(), String> {
        let views = std::mem::take(&mut self.views);
        if views.is_empty() || !alive(&self.root, &self.db) {
            return Ok(());
        }
        let store = MessageStore::lease(&self.db, &self.pass)?;
        write_views(&store, &self.root, views)
    }
}

impl Drop for FlushJob {
    fn drop(&mut self) {
        book().flushing.remove(&self.root);
    }
}

/// Take `root`'s views for one flush. `None` = no store attached, or one is in flight.
fn take_for_flush(b: &mut Book, root: &Path) -> Option<FlushJob> {
    let (db, pass) = b.stores.get(root).cloned()?;
    if !b.flushing.insert(root.to_path_buf()) {
        return None;
    }
    let views = b.views.remove(root).unwrap_or_default();
    Some(FlushJob { root: root.to_path_buf(), db, pass, views })
}

/// Write `root`'s pending views to its database, after any flush already writing (a
/// pass must judge with every view written). Blocking: never on the event loop.
pub(crate) fn flush_views(root: &Path) -> Result<(), String> {
    let root = canon(root);
    let deadline = Instant::now() + Duration::from_secs(10);
    let job = loop {
        let mut b = book();
        if !b.stores.contains_key(&root) {
            return Ok(());
        }
        if let Some(job) = take_for_flush(&mut b, &root) {
            break job;
        }
        drop(b);
        if Instant::now() >= deadline {
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(20));
    };
    job.run()
}

fn write_views(store: &MessageStore, root: &Path, views: HashMap<MediaKey, i64>) -> Result<(), String> {
    let mut by_file = Vec::new();
    let mut by_content = Vec::new();
    let mut by_path: HashMap<PathBuf, i64> = HashMap::new();
    for (k, at) in views {
        match k {
            MediaKey::File(id) => by_file.push((id, at)),
            MediaKey::Content(id) => by_content.push((id, at)),
            MediaKey::Path(p) => {
                by_path.insert(p, at);
            }
        }
    }
    if !by_path.is_empty() {
        for (fid, disk) in store.share_backed_paths()? {
            if let MediaKey::Path(p) = key_for(root, Path::new(&disk))
                && let Some(at) = by_path.get(&p)
            {
                by_file.push((fid, *at));
            }
        }
    }
    store.flush_media_views(&by_file, &by_content)
}

// ── who we are ──────────────────────────────────────────────────────────────

/// Our master and every device our stored roster EVER named, removed ones included
/// (a removed sibling's legacy posts carry its device id). Bare consents are left out:
/// anyone can sign one. Read from the roster records, never the resolver.
pub(crate) fn own_ids(store: &MessageStore, master: &str) -> HashSet<String> {
    own_ids_from(master, super::roster_book::load(store, master).as_ref())
}

pub(crate) fn own_ids_from(master: &str, roster: Option<&crate::identity::roster::Roster>) -> HashSet<String> {
    let mut out = HashSet::from([master.to_string()]);
    if let Some(r) = roster {
        out.extend(r.vouches.iter().map(|v| v.device.clone()));
        out.extend(r.phrase_admits.iter().map(|v| v.device.clone()));
        out.extend(r.legacy.iter().map(|v| v.device.clone()));
        out.extend(r.pendings.iter().map(|v| v.device.clone()));
        out.extend(r.removals.iter().map(|v| v.device.clone()));
    }
    out
}

/// What the budget counts: a channel row another identity posted.
fn counted(row: &BudgetRow, own: &HashSet<String>) -> bool {
    !own.contains(&row.sender_id)
}

// ── the plan ─────────────────────────────────────────────────────────────────

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Item {
    /// A counted files row; `share_root` = a hidden share download's share.
    Row { file_id: String, path: PathBuf, stored: String, share_root: Option<String>, uid: [u8; 16], completed_at: i64 },
    /// A vault reconstruction no row points at.
    Cache { path: PathBuf },
}

#[derive(Clone, Debug)]
pub(crate) struct Candidate {
    pub key: MediaKey,
    pub lru_ms: i64,
    pub bytes: u64,
    pub item: Item,
}

#[derive(Debug, Default)]
pub(crate) struct Plan {
    pub used: u64,
    pub take: Vec<Candidate>,
    /// Stopped at the per-pass bound while still above the target: run again soon.
    pub more: bool,
}

/// What to remove now. `draining` = a follow-up pass, which goes on down to the target
/// even under the limit.
pub(crate) fn plan(limit_bytes: Option<u64>, mut cands: Vec<Candidate>, busy: &HashSet<MediaKey>, now: i64, draining: bool) -> Plan {
    let used: u64 = cands.iter().map(|c| c.bytes).sum();
    let mut out = Plan { used, ..Plan::default() };
    let Some(limit) = limit_bytes else { return out };
    let target = limit / 100 * TARGET_PERCENT;
    if used <= if draining { target } else { limit } {
        return out;
    }
    cands.sort_by(|a, b| a.lru_ms.cmp(&b.lru_ms).then_with(|| a.key.cmp(&b.key)));
    let mut freed = 0u64;
    for c in cands {
        if used - freed <= target {
            return out;
        }
        if out.take.len() >= PER_PASS_FILES || freed >= PER_PASS_BYTES {
            out.more = true;
            return out;
        }
        if busy.contains(&c.key) || c.lru_ms > now - VIEW_GRACE_MS {
            continue;
        }
        freed += c.bytes;
        out.take.push(c);
    }
    out
}

/// The audio_cache WAVs (exactly `{8hex}_{hex}.wav`) to drop: older than 30 days, then
/// the oldest down to the cap, never one touched within the grace.
pub(crate) fn audio_trim(mut entries: Vec<(PathBuf, i64, u64)>, now: i64) -> Vec<PathBuf> {
    let wav = |p: &Path| {
        let n = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
        let Some(stem) = n.strip_suffix(".wav") else { return false };
        let Some((tag, stamp)) = stem.split_once('_') else { return false };
        (1..=8).contains(&tag.len())
            && tag.bytes().all(|b| b.is_ascii_hexdigit())
            && !stamp.is_empty()
            && stamp.len() <= 16
            && stamp.bytes().all(|b| b.is_ascii_hexdigit())
    };
    entries.retain(|(p, mtime, _)| wav(p) && *mtime <= now - VIEW_GRACE_MS);
    entries.sort_by_key(|(p, mtime, _)| (*mtime, p.clone()));
    let mut total: u64 = entries.iter().map(|e| e.2).sum();
    let mut out = Vec::new();
    for (p, mtime, len) in entries {
        if now - mtime > AUDIO_MAX_AGE_MS || total > AUDIO_CAP_BYTES {
            total -= len;
            out.push(p);
        }
    }
    out
}

// ── the pass ─────────────────────────────────────────────────────────────────

/// One pass at a time per node; a trigger meanwhile asks for one more.
#[derive(Clone, Default)]
pub(crate) struct PassGate(Arc<(AtomicBool, AtomicBool)>);

pub(crate) struct GateGuard(PassGate);

impl PassGate {
    pub(crate) fn try_start(&self) -> Option<GateGuard> {
        if self.0.0.swap(true, Ordering::AcqRel) {
            self.0.1.store(true, Ordering::Release);
            return None;
        }
        Some(GateGuard(self.clone()))
    }

    /// Whether a trigger arrived while a pass ran (and forget it).
    pub(crate) fn take_again(&self) -> bool {
        self.0.1.swap(false, Ordering::AcqRel)
    }
}

impl Drop for GateGuard {
    fn drop(&mut self) {
        self.0.0.0.store(false, Ordering::Release);
    }
}

pub(crate) struct PassCtx {
    pub root: PathBuf,
    pub db_path: String,
    pub passphrase: String,
    pub master: String,
    /// Built on the event loop: files streaming, asked for, sent or seeding.
    pub busy: HashSet<MediaKey>,
    pub first_after_boot: bool,
    pub draining: bool,
    pub now_ms: i64,
}

#[derive(Debug, Default)]
pub(crate) struct PassOutcome {
    pub evicted: Vec<String>,
    /// Hidden share downloads whose stored share is gone; the loop drops their RAM state.
    pub share_roots: Vec<String>,
    pub freed: u64,
    pub more: bool,
}

/// Where a counted row's bytes may be removed from: a plain name in files/ (exactly
/// `{file_id}.{ext}`), or a non-temp name under shares/ or vault_cache/.
fn removable_path(root: &Path, row: &BudgetRow) -> Option<PathBuf> {
    let p = canon(Path::new(&row.disk_path));
    let name = p.file_name()?.to_string_lossy().to_string();
    let parent = p.parent()?;
    if parent == root.join("files") {
        return (name == format!("{}.{}", row.file_id, row.file_ext)).then_some(p);
    }
    let in_cache = parent == root.join("vault_cache") || parent.starts_with(root.join("shares"));
    let temp = name.starts_with('.') || name.ends_with(".partial") || name.ends_with(".tmp");
    (in_cache && !temp).then_some(p)
}

fn mtime_ms(p: &Path) -> Option<i64> {
    let t = std::fs::metadata(p).ok()?.modified().ok()?;
    Some(t.duration_since(std::time::UNIX_EPOCH).ok()?.as_millis() as i64)
}

/// Bytes left by a pass a crash cut between the mark and the unlink: only an exact
/// `files/{fid}.{ext}` written BEFORE the mark (a re-download landing is newer).
fn heal(store: &MessageStore, root: &Path) -> Result<(), String> {
    let names: HashSet<String> = std::fs::read_dir(root.join("files"))
        .map(|d| d.flatten().map(|e| e.file_name().to_string_lossy().to_string()).collect())
        .unwrap_or_default();
    for (fid, ext, at) in store.evicted_files()? {
        let name = format!("{fid}.{ext}");
        if !names.contains(&name) {
            continue;
        }
        let p = root.join("files").join(&name);
        if mtime_ms(&p).is_some_and(|m| m < at)
            && let Some(uid) = super::at_rest::uid_of(&p)
        {
            super::at_rest::remove_if_uid(&p, &uid)?;
        }
    }
    Ok(())
}

/// Remove a cache file the pass judged, by its at-rest key when it has one.
fn remove_judged(p: &Path) -> Result<bool, String> {
    match super::at_rest::uid_of(p) {
        Some(uid) => super::at_rest::remove_if_uid(p, &uid),
        None => super::at_rest::remove(p).map(|_| true),
    }
}

/// Everything the budget counts under `root` (canonical): counted rows whose sealed bytes
/// are there, and vault reconstructions no row or share names. The pass and the usage
/// line both count exactly this.
fn candidates(store: &MessageStore, root: &Path, own: &HashSet<String>) -> Result<Vec<Candidate>, String> {
    let mut cands = Vec::new();
    for row in store.media_budget_rows()? {
        if !counted(&row, own) {
            continue;
        }
        let Some(path) = removable_path(root, &row) else { continue };
        // Bytes not there free nothing (moved, or gone outside the app); a file with no
        // at-rest key is one the pass could not remove by key either.
        let Some(uid) = super::at_rest::uid_of(&path) else { continue };
        let bytes = match row.disk_bytes {
            Some(n) => n,
            None => {
                let Ok(m) = std::fs::metadata(&path) else { continue };
                let _ = store.set_file_disk_bytes(&row.file_id, m.len());
                m.len()
            }
        };
        cands.push(Candidate {
            key: key_for(root, &path),
            lru_ms: row.lru_ms,
            bytes,
            item: Item::Row {
                file_id: row.file_id,
                path,
                stored: row.disk_path,
                share_root: row.share_root,
                uid,
                completed_at: row.completed_at,
            },
        });
    }
    cands.extend(spare_reconstructions(store, root)?);
    Ok(cands)
}

/// `vault_cache/{content_id}.{ext}` files no row or share names: never a temp, a partial
/// or a name a sender chose.
fn spare_reconstructions(store: &MessageStore, root: &Path) -> Result<Vec<Candidate>, String> {
    let referenced: HashSet<PathBuf> = store.budget_referenced_paths()?.iter().map(|p| canon(Path::new(p))).collect();
    let views = store.content_views()?;
    let mut out = Vec::new();
    let Ok(dir) = std::fs::read_dir(root.join("vault_cache")) else { return Ok(out) };
    for e in dir.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        let Some((cid, _)) = plain_name(&name).filter(|(cid, _)| is_content_id(cid)) else { continue };
        let p = canon(&e.path());
        let Ok(meta) = e.metadata() else { continue };
        if !meta.is_file() || referenced.contains(&p) {
            continue;
        }
        let lru = mtime_ms(&p).unwrap_or(0).max(views.get(cid).copied().unwrap_or(0));
        out.push(Candidate { key: MediaKey::Content(cid.to_string()), lru_ms: lru, bytes: meta.len(), item: Item::Cache { path: p } });
    }
    Ok(out)
}

/// One pass: flush views, then remove what the plan takes. Runs off the event loop. A
/// step that fails skips its file and the pass goes on: what it already removed is always
/// reported.
pub(crate) fn run_pass(ctx: &PassCtx) -> Result<PassOutcome, String> {
    let mut out = PassOutcome::default();
    if !alive(&ctx.root, &ctx.db_path) {
        return Ok(out);
    }
    let root = canon(&ctx.root);
    flush_views(&root)?;
    if !alive(&ctx.root, &ctx.db_path) {
        return Ok(out);
    }
    let store = MessageStore::lease(&ctx.db_path, &ctx.passphrase)?;
    migrate_old_caps(&store)?;
    if ctx.first_after_boot {
        heal(&store, &root)?;
    }
    let limit = limit_mb(store.load_setting(SETTING)?.as_deref());
    let cands = candidates(&store, &root, &own_ids(&store, &ctx.master))?;

    let mut busy = ctx.busy.clone();
    busy.extend(in_use(&root, ctx.now_ms));
    let plan = plan(limit.map(|mb| mb.saturating_mul(MB)), cands, &busy, ctx.now_ms, ctx.draining);
    out.more = plan.more;
    let counted = plan.used;
    let mut failed = 0usize;
    for c in plan.take {
        if !alive(&ctx.root, &ctx.db_path) {
            out.more = false;
            return Ok(out);
        }
        let done = match c.item {
            Item::Row { file_id, path, stored, share_root, uid, completed_at } => {
                let row = Taken { file_id, path, stored, share_root, uid, completed_at, bytes: c.bytes };
                evict_row(&store, row, ctx.now_ms, &mut out)
            }
            Item::Cache { path } => remove_judged(&path).map(|gone| {
                if gone {
                    out.freed += c.bytes;
                }
            }),
        };
        if done.is_err() {
            failed += 1;
        }
    }
    drop(store);
    trim_audio(&root, ctx.now_ms, &busy);
    if out.freed > 0 || !out.evicted.is_empty() || failed > 0 {
        hollow_log!("[HOLLOW-STORAGE] media budget: {} files, {} of {counted} bytes freed, {failed} skipped", out.evicted.len(), out.freed);
    }
    Ok(out)
}

/// A counted row the plan took.
struct Taken {
    file_id: String,
    path: PathBuf,
    stored: String,
    share_root: Option<String>,
    uid: [u8; 16],
    completed_at: i64,
    bytes: u64,
}

/// Mark the row, drop its share, remove its bytes. A row is reported evicted only once
/// its bytes are gone; bytes that stayed put the row back.
fn evict_row(store: &MessageStore, t: Taken, now: i64, out: &mut PassOutcome) -> Result<(), String> {
    if !store.mark_file_evicted(&t.file_id, &t.stored, now)? {
        return Ok(());
    }
    let put_back = |e: String| {
        let _ = store.unmark_file_evicted(&t.file_id, &t.stored, t.completed_at, now);
        Err(e)
    };
    if let Some(share) = &t.share_root {
        if let Err(e) = store.delete_share(share) {
            return put_back(e);
        }
        out.share_roots.push(share.clone());
    }
    match super::at_rest::remove_if_uid(&t.path, &t.uid) {
        Ok(true) => out.freed += t.bytes,
        // A re-download replaced the bytes since they were judged (or they went by
        // other means: then the row heals as stale, never as the budget's).
        Ok(false) => return put_back("replaced".into()),
        // Still there (on Windows a file open elsewhere cannot be deleted).
        Err(e) => return put_back(e),
    }
    out.evicted.push(t.file_id);
    Ok(())
}

/// Storage Manager's "Clear vault cache": the spare reconstructions the pass may take,
/// whatever their age, never a file in use. Row-backed files are Clear downloads' to clear.
pub(crate) fn clear_reconstructions(store: &MessageStore, root: &Path) -> Result<u64, String> {
    let root = canon(root);
    let busy = in_use(&root, now_ms());
    let mut freed = 0;
    for c in spare_reconstructions(store, &root)? {
        if let Item::Cache { path } = &c.item
            && !busy.contains(&c.key)
            && matches!(remove_judged(path), Ok(true))
        {
            freed += c.bytes;
        }
    }
    Ok(freed)
}

fn trim_audio(root: &Path, now: i64, busy: &HashSet<MediaKey>) {
    let Ok(dir) = std::fs::read_dir(root.join("audio_cache")) else { return };
    let entries: Vec<(PathBuf, i64, u64)> = dir.flatten().filter_map(|e| {
        let p = e.path();
        let meta = e.metadata().ok().filter(|m| m.is_file())?;
        Some((p.clone(), mtime_ms(&p)?, meta.len()))
    }).collect();
    for p in audio_trim(entries, now) {
        if busy.contains(&key_for(root, &p)) {
            continue;
        }
        let _ = remove_judged(&p);
    }
}

/// Bytes on this device under `root`: (what the budget counts, the bytes of DMs, Saved
/// messages and our own posts that are on disk).
pub(crate) fn usage(store: &MessageStore, root: &Path, master: &str) -> Result<(u64, u64), String> {
    let own = own_ids(store, master);
    let server = candidates(store, &canon(root), &own)?.iter().map(|c| c.bytes).sum();
    let mut kept = 0u64;
    for r in store.media_usage_rows()? {
        if r.channel && !r.is_mine && !own.contains(&r.sender_id) {
            continue;
        }
        if let Ok(m) = std::fs::metadata(&r.disk_path) {
            kept += r.disk_bytes.unwrap_or(m.len());
        }
    }
    Ok((server, kept))
}

/// Whether a request for `file_id` refills bytes the budget took, which only a tap may.
pub(crate) fn refill_needs_tap(store: &MessageStore, file_id: &str) -> bool {
    store.file_evicted(file_id)
}

/// [`refill_needs_tap`] for an event-loop caller that holds only the database path. A
/// missing database is never created here.
pub(crate) fn untapped_refill_refused(db_path: &str, passphrase: &str, file_id: &str) -> bool {
    Path::new(db_path).exists()
        && MessageStore::lease(db_path, passphrase).is_ok_and(|s| refill_needs_tap(&s, file_id))
}

/// Write this process's pending views now (node stop, app to the background).
pub(crate) fn flush_now() {
    if let Some(root) = current_root() {
        let _ = flush_views(&root);
    }
}

/// The swarm's files in flight as budget keys: streaming in, asked for, sent out or
/// seeding. Built on the event loop, which owns these maps.
pub(crate) fn busy_keys<'a>(
    root: &Path,
    file_ids: impl Iterator<Item = &'a String>,
    paths: impl Iterator<Item = &'a Path>,
) -> HashSet<MediaKey> {
    let mut out: HashSet<MediaKey> = file_ids.filter(|f| id_shaped(f)).map(|f| MediaKey::File(f.clone())).collect();
    out.extend(paths.map(|p| key_for(root, p)));
    out
}

// ── when a pass runs ────────────────────────────────────────────────────────

const BOOT_DELAY: Duration = Duration::from_secs(120);
const COMPLETION_DEBOUNCE: Duration = Duration::from_secs(60);
const REGULAR: Duration = Duration::from_secs(30 * 60);
const FOLLOW_UP: Duration = Duration::from_secs(30);

/// Why a pass is due.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Due {
    pub first_after_boot: bool,
    pub draining: bool,
}

/// The pass triggers: 2 minutes after start, a file landing (at most once a minute),
/// every 30 minutes, the setting changing, and 30 s after a pass that stopped at its
/// bound still over the target.
pub(crate) struct Schedule {
    started_at: Instant,
    ran: bool,
    last_pass: Option<Instant>,
    asked: bool,
    follow_up: Option<Instant>,
    completions_seen: u64,
}

impl Schedule {
    pub(crate) fn new(now: Instant) -> Self {
        Self {
            started_at: now,
            ran: false,
            last_pass: None,
            asked: false,
            follow_up: None,
            completions_seen: crate::storage::file_completions(),
        }
    }

    /// The setting changed: run as soon as the gate allows.
    pub(crate) fn ask(&mut self) {
        self.asked = true;
    }

    pub(crate) fn due(&self, now: Instant, completions: u64) -> Option<Due> {
        let first_after_boot = !self.ran;
        let draining = self.follow_up.is_some_and(|t| now >= t);
        let landed = completions != self.completions_seen
            && self.last_pass.is_none_or(|t| now.duration_since(t) >= COMPLETION_DEBOUNCE);
        let boot_wait = !self.ran && now.duration_since(self.started_at) < BOOT_DELAY;
        let regular = self.last_pass.is_some_and(|t| now.duration_since(t) >= REGULAR);
        let due = self.asked || draining || (!boot_wait && (!self.ran || landed || regular));
        due.then_some(Due { first_after_boot, draining })
    }

    pub(crate) fn started(&mut self, now: Instant, completions: u64) {
        self.ran = true;
        self.asked = false;
        self.follow_up = None;
        self.last_pass = Some(now);
        self.completions_seen = completions;
    }

    /// A pass ended; `more` = it stopped at its bound above the target.
    pub(crate) fn ended(&mut self, now: Instant, more: bool) {
        if more {
            self.follow_up = Some(now + FOLLOW_UP);
        }
    }
}

#[cfg(test)]
pub(crate) fn in_use_for_test(root: &Path) -> HashSet<MediaKey> {
    in_use(root, now_ms())
}

#[cfg(test)]
pub(crate) fn viewed_for_test(root: &Path, key: &MediaKey) -> bool {
    book().views.get(&canon(root)).is_some_and(|v| v.contains_key(key))
}

#[cfg(test)]
#[path = "media_budget_tests.rs"]
mod tests;
