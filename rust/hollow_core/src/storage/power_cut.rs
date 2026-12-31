//! TEST-ONLY: what a power cut leaves of a database. SQLite's own file layer, wrapped so
//! that every sync notes the bytes the file held at that moment: a power cut may lose
//! everything written after it, a killed process loses none of it. Not modelled: a write
//! torn half-way, or one that lands out of order.

use std::collections::{HashMap, HashSet};
use std::ffi::{CStr, c_char, c_int, c_void};
use std::sync::{Mutex, Once, OnceLock};

use rusqlite::ffi::{self, sqlite3_file, sqlite3_io_methods, sqlite3_vfs};

/// The files beside a database that a cut leaves with it.
const PARTS: [&str; 3] = ["", "-wal", "-journal"];

#[derive(Default)]
struct Book {
    /// Open files by handle; one with no name (a temporary) is not kept.
    open: HashMap<usize, String>,
    synced: HashMap<String, Vec<u8>>,
    /// Files last synced past the drive's own cache.
    past_cache: HashSet<String>,
    /// [`Watching`] guards alive; nothing is noted without one.
    watching: usize,
    /// Deleted since the last sync of any file: a file system keeps its own changes in
    /// order, so the next sync makes the deletion last.
    deleted: Vec<String>,
    /// SQLite's method tables by address, each with its wrapped copy.
    methods: HashMap<usize, &'static sqlite3_io_methods>,
    /// Files whose syncs fail.
    failing: HashSet<String>,
    /// Pages a failed sync left unwritten though the system calls them written: only a
    /// new write to one brings it to disk.
    unwritten: HashMap<String, HashSet<usize>>,
    /// Files whose syncs do not come back yet.
    stalled: HashSet<String>,
    /// Syncs asked for on an event loop.
    on_loops: u64,
}

/// What a system writes at once.
const PAGE: usize = 4096;

static BOOK: Mutex<Option<Book>> = Mutex::new(None);
static REAL: OnceLock<usize> = OnceLock::new();

fn with<T>(f: impl FnOnce(&mut Book) -> T) -> T {
    f(BOOK.lock().unwrap_or_else(|e| e.into_inner()).get_or_insert_with(Book::default))
}

fn real() -> &'static sqlite3_vfs {
    // SAFETY: set once in `watch` from `sqlite3_vfs_find`, which returns a static.
    unsafe { &*(*REAL.get().expect("watch() ran") as *const sqlite3_vfs) }
}

unsafe extern "C" fn open(
    vfs: *mut sqlite3_vfs, name: *const c_char, file: *mut sqlite3_file, flags: c_int, out: *mut c_int,
) -> c_int {
    // SAFETY: SQLite's own arguments, handed on unchanged to its own function.
    unsafe {
        let rc = real().xOpen.expect("xOpen")(vfs, name, file, flags, out);
        let methods = (*file).pMethods;
        if rc != ffi::SQLITE_OK || methods.is_null() {
            return rc;
        }
        let path = (!name.is_null()).then(|| CStr::from_ptr(name).to_string_lossy().into_owned());
        with(|book| {
            match path {
                Some(path) => book.open.insert(file as usize, path),
                None => book.open.remove(&(file as usize)),
            };
            (*file).pMethods = *book.methods.entry(methods as usize).or_insert_with(|| {
                let mut wrapped = std::ptr::read(methods);
                REAL_SYNC.get_or_init(|| wrapped.xSync.expect("xSync"));
                wrapped.xSync = Some(sync);
                REAL_WRITE.get_or_init(|| wrapped.xWrite.expect("xWrite"));
                wrapped.xWrite = Some(write);
                Box::leak(Box::new(wrapped))
            });
        });
        rc
    }
}

type SyncFn = unsafe extern "C" fn(*mut sqlite3_file, c_int) -> c_int;
/// One function for every method table of SQLite's built-in file layers.
static REAL_SYNC: OnceLock<SyncFn> = OnceLock::new();

type WriteFn = unsafe extern "C" fn(*mut sqlite3_file, *const c_void, c_int, ffi::sqlite3_int64) -> c_int;
static REAL_WRITE: OnceLock<WriteFn> = OnceLock::new();

unsafe extern "C" fn write(file: *mut sqlite3_file, data: *const c_void, len: c_int, at: ffi::sqlite3_int64) -> c_int {
    with(|book| {
        if !book.unwritten.is_empty()
            && let Some(path) = book.open.get(&(file as usize))
            && let Some(pages) = book.unwritten.get_mut(path)
        {
            pages.retain(|p| (p + 1) * PAGE <= at as usize || p * PAGE >= at as usize + len as usize);
        }
    });
    // SAFETY: SQLite's own arguments, handed on unchanged to its own function.
    unsafe { REAL_WRITE.get().expect("a file was opened")(file, data, len, at) }
}

unsafe extern "C" fn sync(file: *mut sqlite3_file, flags: c_int) -> c_int {
    // SAFETY: `file` is open, as SQLite calls this only on an open file; the bytes are
    // read through the file's own methods into a buffer of the size they report.
    unsafe {
        let named = with(|book| (book.watching > 0).then(|| book.open.get(&(file as usize)).cloned()).flatten());
        let Some(path) = named else { return REAL_SYNC.get().expect("a file was opened")(file, flags) };
        if super::store_pool::meter::on_a_loop() {
            with(|book| book.on_loops += 1);
        }
        while with(|book| book.stalled.contains(&path)) {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
        // Read before the sync: what is written during it may miss it.
        let methods = &*(*file).pMethods;
        let mut size = 0;
        if methods.xFileSize.expect("xFileSize")(file, &mut size) != ffi::SQLITE_OK {
            return ffi::SQLITE_IOERR_FSYNC;
        }
        let mut bytes = vec![0u8; size as usize];
        if size > 0 && methods.xRead.expect("xRead")(file, bytes.as_mut_ptr() as *mut c_void, size as c_int, 0) != ffi::SQLITE_OK {
            return ffi::SQLITE_IOERR_FSYNC;
        }
        if with(|book| book.failing.contains(&path)) {
            with(|book| {
                let before = book.synced.get(&path).cloned().unwrap_or_default();
                let page = |of: &[u8], p: usize| of.get(p * PAGE..of.len().min((p + 1) * PAGE)).map(<[u8]>::to_vec);
                let lost = (0..bytes.len().div_ceil(PAGE)).filter(|p| page(&bytes, *p) != page(&before, *p));
                book.unwritten.entry(path.clone()).or_default().extend(lost);
            });
            return ffi::SQLITE_IOERR_FSYNC;
        }
        let rc = REAL_SYNC.get().expect("a file was opened")(file, flags);
        if rc == ffi::SQLITE_OK {
            with(|book| {
                for gone in std::mem::take(&mut book.deleted) {
                    book.synced.remove(&gone);
                }
                for p in book.unwritten.get(&path).into_iter().flatten() {
                    let end = bytes.len().min((p + 1) * PAGE);
                    for at in p * PAGE..end {
                        bytes[at] = book.synced.get(&path).and_then(|old| old.get(at)).copied().unwrap_or(0);
                    }
                }
                if flags & 0x0f == ffi::SQLITE_SYNC_FULL {
                    book.past_cache.insert(path.clone());
                } else {
                    book.past_cache.remove(&path);
                }
                book.synced.insert(path, bytes);
            });
        }
        rc
    }
}

unsafe extern "C" fn delete(vfs: *mut sqlite3_vfs, name: *const c_char, sync_dir: c_int) -> c_int {
    // SAFETY: SQLite's own arguments, handed on unchanged to its own function.
    unsafe {
        let rc = real().xDelete.expect("xDelete")(vfs, name, sync_dir);
        let path = CStr::from_ptr(name).to_string_lossy().into_owned();
        with(|book| if book.watching > 0 { book.deleted.push(path) });
        rc
    }
}

/// Syncs are noted while one of these is alive.
pub(crate) struct Watching(());

impl Drop for Watching {
    fn drop(&mut self) {
        with(|book| {
            book.watching -= 1;
            if book.watching == 0 {
                book.synced.clear();
                book.past_cache.clear();
                book.deleted.clear();
                book.failing.clear();
                book.unwritten.clear();
                book.stalled.clear();
                book.on_loops = 0;
            }
        });
    }
}

/// Wrap SQLite's file layer for every database this process opens from now on. Call it
/// before the database under test is opened.
pub(crate) fn watch() -> Watching {
    static ONCE: Once = Once::new();
    ONCE.call_once(|| {
        // SAFETY: a copy of the default file layer under another name, leaked because
        // SQLite keeps the pointer.
        unsafe {
            let default = ffi::sqlite3_vfs_find(std::ptr::null());
            assert!(!default.is_null(), "no default file layer");
            REAL.set(default as usize).expect("set once");
            let mut wrapped = std::ptr::read(default);
            wrapped.zName = c"hollow-power-cut".as_ptr();
            wrapped.pNext = std::ptr::null_mut();
            wrapped.xOpen = Some(open);
            wrapped.xDelete = Some(delete);
            assert_eq!(ffi::sqlite3_vfs_register(Box::leak(Box::new(wrapped)), 1), ffi::SQLITE_OK);
        }
    });
    with(|book| book.watching += 1);
    Watching(())
}

/// The names SQLite may know `path` by: it resolves links (macOS keeps temporary folders
/// behind one).
fn known(book: &Book, path: &str) -> String {
    let real = std::fs::canonicalize(path).map(|p| p.to_string_lossy().into_owned()).unwrap_or_default();
    if book.synced.contains_key(&real) { real } else { path.to_string() }
}

/// While `on`, syncs of the write-ahead log of the database at `path` fail, as on a disk
/// giving up, and the system forgets what they did not write.
pub(crate) fn fail_syncs(path: &str, on: bool) {
    with(|book| {
        let log = format!("{}-wal", known(book, path));
        if on { book.failing.insert(log) } else { book.failing.remove(&log) };
    });
}

/// While `on`, syncs of the write-ahead log of the database at `path` do not come back.
pub(crate) fn stall_syncs(path: &str, on: bool) {
    with(|book| {
        let log = format!("{}-wal", known(book, path));
        if on { book.stalled.insert(log) } else { book.stalled.remove(&log) };
    });
}

/// Syncs asked for on an event loop since [`watch`].
pub(crate) fn syncs_on_loops() -> u64 {
    with(|book| book.on_loops)
}

/// What a database's files held when they were last synced.
pub(crate) struct Left(Vec<(&'static str, Option<Vec<u8>>)>);

/// What a power cut at this moment leaves of the database at `path`.
pub(crate) fn cut(path: &str) -> Left {
    with(|book| {
        let name = known(book, path);
        assert!(book.synced.contains_key(&name), "{path} was opened before watch(), or never synced");
        Left(PARTS.iter().map(|part| (*part, book.synced.get(&format!("{name}{part}")).cloned())).collect())
    })
}

impl Left {
    /// Put these files in place of the database at `path`, which nothing holds open.
    pub(crate) fn restore(&self, path: &str) {
        let _ = std::fs::remove_file(format!("{path}-shm"));
        for (part, bytes) in &self.0 {
            let file = format!("{path}{part}");
            match bytes {
                Some(bytes) => std::fs::write(&file, bytes).expect("restore a database file"),
                None => drop(std::fs::remove_file(&file)),
            }
        }
    }
}

/// Whether the file `part` ("" or "-wal") of the database at `path` was last synced past
/// the drive's own cache.
#[cfg(target_os = "macos")]
pub(crate) fn went_past_the_cache(path: &str, part: &str) -> bool {
    with(|book| {
        let file = format!("{}{part}", known(book, path));
        book.past_cache.contains(&file)
    })
}

/// Another connection holds the write lock of the database at `path` when this returns,
/// and lets go after `ms`.
pub(crate) fn hold_the_write_lock(path: &str, passphrase: &str, ms: u64) -> std::thread::JoinHandle<()> {
    let store = super::MessageStore::open(path, passphrase).unwrap();
    store.begin_transaction().unwrap();
    std::thread::spawn(move || {
        std::thread::sleep(std::time::Duration::from_millis(ms));
        store.rollback_transaction().unwrap();
    })
}

mod tests {
    use super::*;
    use crate::storage::MessageStore;

    const KEY: &str = "abababababababababababababababababababababababababababababababab";

    fn note(store: &MessageStore, key: &str) {
        store.conn_for_test().execute("INSERT INTO app_settings (key, value) VALUES (?1, 'kept')", [key]).unwrap();
    }

    fn held(path: &str, key: &str) -> bool {
        MessageStore::open(path, KEY)
            .unwrap()
            .conn_for_test()
            .query_row("SELECT 1 FROM app_settings WHERE key = ?1", [key], |_| Ok(()))
            .is_ok()
    }

    /// A store whose journal is `mode` and that already lives on disk, then one commit and
    /// a cut: whether the commit is still there. `sync` overrides the store's own level.
    fn newest_commit_survives(mode: &str, sync: Option<&str>) -> bool {
        let _watching = watch();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("messages.db").to_string_lossy().into_owned();
        let store = MessageStore::open(&path, KEY).unwrap();
        store.conn_for_test().execute_batch(&format!("PRAGMA journal_mode = {mode};")).unwrap();
        note(&store, "old");
        let _ = store.wal_checkpoint();
        if let Some(level) = sync {
            store.conn_for_test().execute_batch(&format!("PRAGMA synchronous = {level};")).unwrap();
        }
        note(&store, "newest");
        let left = cut(&path);
        drop(store);
        left.restore(&path);
        assert!(held(&path, "old"), "the cut took what was long on disk");
        held(&path, "newest")
    }

    /// The control: at the level every store ran at before, a power cut takes the newest
    /// commit, so the two tests below can fail.
    #[test]
    fn a_normal_commit_is_not_on_disk_yet() {
        assert!(!newest_commit_survives("WAL", Some("NORMAL")));
        assert!(!newest_commit_survives("TRUNCATE", Some("NORMAL")));
    }

    #[test]
    fn a_commit_is_on_disk_before_it_returns() {
        assert!(newest_commit_survives("WAL", None));
    }

    /// The journal iPhones run.
    #[test]
    fn a_commit_is_on_disk_before_it_returns_with_a_rollback_journal() {
        assert!(newest_commit_survives("TRUNCATE", None));
    }

    /// A checkpoint retires the log that held synced commits, whoever runs it.
    #[cfg(target_os = "macos")]
    #[test]
    fn a_checkpoint_goes_past_the_drives_cache() {
        let _watching = watch();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("messages.db").to_string_lossy().into_owned();
        let store = MessageStore::open(&path, KEY).unwrap();
        note(&store, "kept");
        store.wal_checkpoint().unwrap();
        assert!(went_past_the_cache(&path, ""));
    }

    /// Every connection comes from [`MessageStore::open`] or keeps SQLite's own default,
    /// which is FULL: one line sets that level and one, `sync_log_apart`, lowers it, in no
    /// spelling anywhere else. Whoever calls that one syncs the log after each commit; a new
    /// caller belongs on the list only with the test that proves it does.
    #[test]
    fn nothing_commits_without_a_sync() {
        /// The line without what SQLite and Rust read past, when it touches the level.
        fn sets_it(line: &str) -> Option<String> {
            let flat: String = line.to_lowercase().chars().filter(|c| !c.is_whitespace() && !matches!(c, '"' | '\\')).collect();
            let names = flat.contains("synchronous") && (flat.contains("pragma") || flat.contains("synchronous="));
            (!line.trim_start().starts_with("//") && (names || flat.contains("fullfsync"))).then_some(flat)
        }
        for spelled in [
            "PRAGMA synchronous = OFF;", "PRAGMA main.synchronous=1", "conn.pragma_update(None, \"synchronous\", \"NORMAL\")",
            "PRAGMA fullfsync = OFF", "conn.pragma_update(None, \"checkpoint_fullfsync\", false)", "synchronous = NORMAL;",
        ] {
            assert!(sets_it(spelled).is_some(), "not seen: {spelled}");
        }
        fn lines(dir: &std::path::Path, found: &mut Vec<(String, String)>) {
            for entry in std::fs::read_dir(dir).unwrap().flatten() {
                let path = entry.path();
                if path.is_dir() {
                    lines(&path, found);
                } else if path.extension().is_some_and(|e| e == "rs") && !path.ends_with("power_cut.rs") {
                    let name = path.file_name().unwrap().to_string_lossy().into_owned();
                    let source = std::fs::read_to_string(&path).unwrap();
                    let source = &source[..source.find("\n#[cfg(test)]\nmod tests").unwrap_or(source.len())];
                    found.extend(source.lines().map(|l| (name.clone(), l.to_string())));
                }
            }
        }
        let mut all = Vec::new();
        lines(&std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src"), &mut all);
        let mut set: Vec<(String, String)> = all.iter().filter_map(|(file, l)| sets_it(l).map(|l| (file.clone(), l))).collect();
        set.sort();
        let is = |i: usize, file: &str, part: &str| set.get(i).is_some_and(|(f, l)| f == file && l.contains(part));
        assert!(
            set.len() == 3
                && is(0, "log_sync.rs", "pragmasynchronous=normal;")
                && is(1, "messages.rs", "pragmacheckpoint_fullfsync=on;")
                && is(2, "messages.rs", "pragmasynchronous=full;"),
            "{set:?}"
        );
        let mut apart: Vec<&str> = all.iter().filter(|(_, l)| l.contains(".sync_log_apart()")).map(|(f, _)| f.as_str()).collect();
        apart.sort();
        assert_eq!(apart, ["crdt_store.rs", "store.rs", "store_pool.rs"], "who leaves the sync of its commits to a later one");
    }
}
