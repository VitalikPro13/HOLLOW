//! One sync for many commits, outside the write lock. A commit that syncs itself keeps
//! every other writer out while the disk works, 10 to 30 ms on a hard drive, so the event
//! loop and the persistence actors commit without one and the actor that frames wait on
//! syncs the log right after its commit: that covers every commit before it, whoever made
//! it. Only with a write-ahead log; under a rollback journal (iOS) each commit syncs itself.
//!
//! Why a log that was checkpointed or started over between a commit and its sync loses
//! nothing: SQLite starts a log over, truncates or deletes it only once every page in it
//! is in the database file and that file is synced (`walCheckpoint` stores `nBackfill`
//! after both, `walRestartLog` asks for `nBackfill == mxFrame`), at NORMAL as at FULL.

use std::collections::HashMap;
use std::ffi::c_void;
use std::sync::{Arc, Mutex};

use rusqlite::ffi::{self, sqlite3_file};

use super::MessageStore;

/// Per database file, held through a sync of its log: whether the last one failed.
static LOGS: Mutex<Option<HashMap<String, Arc<Mutex<bool>>>>> = Mutex::new(None);

fn failed_mark(path: &str) -> Arc<Mutex<bool>> {
    let mut logs = LOGS.lock().unwrap_or_else(|e| e.into_inner());
    logs.get_or_insert_with(HashMap::new).entry(path.to_string()).or_default().clone()
}

impl MessageStore {
    /// Leave the sync of later commits here to [`Self::sync_log`]. Whoever calls this
    /// answers for one after every commit; `nothing_commits_without_a_sync` names them.
    pub(crate) fn sync_log_apart(&self) {
        let wal = self
            .conn
            .query_row("PRAGMA journal_mode", [], |r| r.get::<_, String>(0))
            .is_ok_and(|mode| mode.eq_ignore_ascii_case("wal"));
        if wal && self.conn.execute_batch("PRAGMA synchronous = NORMAL;").is_ok() {
            self.log_apart.set(true);
        }
    }

    /// Leave moving the log into the database file, which syncs both, to the other
    /// connections: the persistence actors commit for nearly every frame, and past 1000
    /// pages every commit tries it.
    pub(crate) fn never_checkpoint(&self) {
        let _ = self.conn.execute_batch("PRAGMA wal_autocheckpoint = 0;");
    }

    /// Every commit made so far on any connection to this database is on disk, past the
    /// drive's own cache on macOS, when this returns `Ok`. Nothing to do on a connection
    /// whose commits sync themselves.
    pub(crate) fn sync_log(&self) -> Result<(), String> {
        if !self.log_apart.get() {
            return Ok(());
        }
        let mark = failed_mark(self.conn.path().unwrap_or_default());
        let mut failed = mark.lock().unwrap_or_else(|e| e.into_inner());
        if *failed {
            self.leave_the_log()?;
        }
        *failed = true;
        self.sync_log_file()?;
        *failed = false;
        Ok(())
    }

    /// After a failed sync the system may take the pages it could not write for written, so
    /// the next sync proves nothing about them and a gap in the log ends it. Everything
    /// goes into the database file, which has its own sync, and the log starts over.
    fn leave_the_log(&self) -> Result<(), String> {
        let busy: i64 = self
            .conn
            .query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |r| r.get(0))
            .map_err(|e| format!("The log could not be left after a failed sync: {e}"))?;
        if busy != 0 { Err("The log could not be left after a failed sync: in use".to_string()) } else { Ok(()) }
    }

    /// Sync the log through the handle SQLite itself writes it with: a second handle would
    /// need its own sharing mode on Windows, and one on the database file would drop
    /// SQLite's locks on it when closed.
    fn sync_log_file(&self) -> Result<(), String> {
        let mut file: *mut sqlite3_file = std::ptr::null_mut();
        // SAFETY: the control writes this connection's own log handle, which lives as long
        // as the connection; nothing else runs on the connection meanwhile (`!Sync`).
        unsafe {
            let rc = ffi::sqlite3_file_control(
                self.conn.handle(),
                c"main".as_ptr(),
                ffi::SQLITE_FCNTL_JOURNAL_POINTER,
                (&raw mut file).cast::<c_void>(),
            );
            if rc != ffi::SQLITE_OK || file.is_null() || (*file).pMethods.is_null() {
                return Err(format!("The log has no handle to sync: {rc}"));
            }
            let Some(sync) = (*(*file).pMethods).xSync else { return Err("The log cannot be synced".to_string()) };
            // FULL asks macOS for the drive's cache too; elsewhere the flag changes nothing.
            match sync(file, ffi::SQLITE_SYNC_FULL) {
                ffi::SQLITE_OK => Ok(()),
                rc => Err(format!("The log could not be synced: {rc}")),
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::storage::power_cut::{self, cut, fail_syncs, watch};

    const KEY: &str = "abababababababababababababababababababababababababababababababab";

    fn apart(path: &str) -> MessageStore {
        let store = MessageStore::open(path, KEY).unwrap();
        store.sync_log_apart();
        assert!(store.log_apart.get(), "precondition: a write-ahead log");
        store
    }

    fn note(store: &MessageStore, key: &str) {
        store.save_setting(key, "kept").unwrap();
    }

    /// Which of `keys` a power cut now would leave, read from a copy.
    fn lost(path: &str, keys: &[String]) -> Vec<String> {
        let copy = format!("{path}.cut");
        for part in ["", "-wal", "-journal"] {
            let _ = std::fs::remove_file(format!("{copy}{part}"));
        }
        cut(path).restore(&copy);
        let store = MessageStore::open(&copy, KEY).unwrap();
        keys.iter().filter(|k| store.load_setting(k).unwrap().is_none()).cloned().collect()
    }

    fn database(name: &str) -> (power_cut::Watching, crate::test_tmp::TestDir, String) {
        let watching = watch();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join(name).to_string_lossy().into_owned();
        MessageStore::open(&path, KEY).unwrap().wal_checkpoint().unwrap();
        (watching, tmp, path)
    }

    /// The commits of every connection are on disk after one sync of the log on another,
    /// and not before: the control that the tests here can fail.
    #[test]
    fn one_sync_covers_every_commit_before_it() {
        let (_watching, _tmp, path) = database("one.db");
        let (pooled, actor) = (apart(&path), apart(&path));
        let keys: Vec<String> = (0..5).map(|i| format!("k{i}")).collect();
        keys.iter().for_each(|k| note(&pooled, k));
        assert_eq!(lost(&path, &keys), keys, "a commit synced itself: the loop waits for the disk");
        actor.sync_log().unwrap();
        assert_eq!(lost(&path, &keys), [""; 0]);
    }

    /// Whatever order commits, checkpoints of every kind, a log starting over under or
    /// without a reader, and commits that sync themselves (another process's) come in,
    /// a sync that answered `Ok` covers every commit made before it.
    #[test]
    fn a_log_started_over_before_its_sync_loses_nothing() {
        for seed in 0..4u64 {
            let (_watching, _tmp, path) = database("any.db");
            let (pooled, actor, other) = (apart(&path), apart(&path), MessageStore::open(&path, KEY).unwrap());
            let reader = MessageStore::open(&path, KEY).unwrap();
            let mut x = 0x9E37_79B9_7F4A_7C15u64 ^ (seed + 1);
            let mut roll = |n: u64| {
                x ^= x << 13;
                x ^= x >> 7;
                x ^= x << 17;
                (x % n) as usize
            };
            let mut keys = Vec::new();
            for step in 0..60 {
                match roll(10) {
                    0..=4 => {
                        keys.push(format!("s{step}"));
                        note(if roll(5) > 0 { &pooled } else { &other }, keys.last().unwrap());
                    }
                    5 => {
                        let kind = ["PASSIVE", "FULL", "RESTART", "TRUNCATE"][roll(4)];
                        let _ = other.conn.execute_batch("PRAGMA busy_timeout = 0;");
                        let _ = other.conn.query_row(&format!("PRAGMA wal_checkpoint({kind})"), [], |_| Ok(()));
                        let _ = other.conn.execute_batch("PRAGMA busy_timeout = 4000;");
                    }
                    6 if reader.conn.is_autocommit() => {
                        reader.conn.execute_batch("BEGIN; SELECT COUNT(*) FROM app_settings;").unwrap();
                    }
                    6 | 7 => {
                        let _ = reader.conn.execute_batch("COMMIT;");
                    }
                    _ => {
                        actor.sync_log().unwrap();
                        assert_eq!(lost(&path, &keys), [""; 0], "seed {seed}, step {step}");
                    }
                }
            }
            let _ = reader.conn.execute_batch("COMMIT;");
            actor.sync_log().unwrap();
            assert_eq!(lost(&path, &keys), [""; 0], "seed {seed}, the end");
            assert!(keys.len() > 15, "precondition: seed {seed} wrote enough");
        }
    }

    /// The log starts over between a commit and its sync, on purpose: the frames of the
    /// commit are gone from it, and only the synced database file holds them.
    #[test]
    fn a_commit_whose_frames_were_overwritten_is_in_the_database_file() {
        let (_watching, _tmp, path) = database("over.db");
        let (pooled, actor, other) = (apart(&path), apart(&path), MessageStore::open(&path, KEY).unwrap());
        let salt = || std::fs::read(format!("{path}-wal")).unwrap()[16..24].to_vec();
        note(&pooled, "first");
        let before = salt();
        other.conn.query_row("PRAGMA wal_checkpoint(RESTART)", [], |_| Ok(())).unwrap();
        note(&pooled, "second");
        assert_ne!(salt(), before, "precondition: the log started over");
        actor.sync_log().unwrap();
        assert_eq!(lost(&path, &["first".into(), "second".into()]), [""; 0]);
    }

    /// A sync that failed proves nothing later: the system may count the pages it could not
    /// write as written. Nothing is called on disk until everything left the log.
    #[test]
    fn after_a_failed_sync_the_log_is_left() {
        let (_watching, _tmp, path) = database("fail.db");
        let (pooled, actor, second) = (apart(&path), apart(&path), apart(&path));
        note(&pooled, "before");
        fail_syncs(&path, true);
        assert!(actor.sync_log().is_err(), "a failed sync was called done");
        fail_syncs(&path, false);
        note(&pooled, "after");
        // Another connection, which saw no sync fail.
        second.sync_log().unwrap();
        assert_eq!(lost(&path, &["before".into(), "after".into()]), [""; 0], "a sync after a failed one was trusted");
    }

    /// The other process: writes to `HOLLOW_OTHER_DB` as the push fetch does.
    #[test]
    fn the_other_process() {
        let Ok(path) = std::env::var("HOLLOW_OTHER_DB") else { return };
        let (rows, actor) = (MessageStore::open(&path, KEY).unwrap(), apart(&path));
        for i in 0..60 {
            note(&rows, &format!("theirs{i}"));
            note(&actor, &format!("saved{i}"));
            actor.sync_log().unwrap();
        }
    }

    /// The app and the push fetch write one database at once: neither fails, and the app's
    /// sync covers what the other committed before it.
    #[test]
    fn two_processes_share_one_log() {
        let (_watching, _tmp, path) = database("two.db");
        let (pooled, actor) = (apart(&path), apart(&path));
        let mut other = std::process::Command::new(std::env::current_exe().unwrap())
            .args(["--exact", "storage::messages::log_sync::tests::the_other_process", "--test-threads", "1"])
            .env("HOLLOW_OTHER_DB", &path)
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .unwrap();
        let mut keys = Vec::new();
        for i in 0.. {
            keys.push(format!("ours{i}"));
            note(&pooled, keys.last().unwrap());
            actor.sync_log().unwrap();
            if let Some(status) = other.try_wait().unwrap() {
                assert!(status.success(), "the other process failed beside ours");
                break;
            }
        }
        keys.extend((0..60).flat_map(|i| [format!("theirs{i}"), format!("saved{i}")]));
        actor.sync_log().unwrap();
        assert_eq!(lost(&path, &keys), [""; 0]);
    }
}
