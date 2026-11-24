//! The rows of the per-device media budget (storage track S10).
//!
//! Only server channel media that is neither ours nor a DM is ever counted or removed;
//! removing takes the bytes alone, the row and its card stay, marked `evicted_at`.

use rusqlite::{params, Connection, OptionalExtension};

use super::{ddl, migrate, MessageStore};

static COMPLETIONS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many files completed in this process; the media budget runs a pass after one lands.
pub(crate) fn file_completions() -> u64 {
    COMPLETIONS.load(std::sync::atomic::Ordering::Relaxed)
}

pub(super) fn note_completion() {
    COMPLETIONS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

pub(super) fn create(conn: &Connection) -> Result<(), String> {
    // When this person last had the bytes shown, played or saved (ms). Local only.
    migrate(conn, "ALTER TABLE files ADD COLUMN viewed_at INTEGER;");
    // When the budget took the bytes (ms); NULL once they are back.
    migrate(conn, "ALTER TABLE files ADD COLUMN evicted_at INTEGER;");
    // The file's length on disk when it completed: the budget counts this, never the
    // declared size, which a legacy file id does not commit to.
    migrate(conn, "ALTER TABLE files ADD COLUMN disk_bytes INTEGER;");
    ddl(conn, "files budget index",
        "CREATE INDEX IF NOT EXISTS idx_files_budget ON files (context_type, completed_at)
         WHERE disk_path IS NOT NULL")
}

/// A completed channel file the budget may count, before the own-post filter.
#[derive(Debug, Clone)]
pub(crate) struct BudgetRow {
    pub file_id: String,
    pub file_ext: String,
    pub disk_path: String,
    pub sender_id: String,
    pub disk_bytes: Option<u64>,
    /// When it landed (ms), for putting the row back.
    pub completed_at: i64,
    /// Last view, else when it landed, else when the row was made (ms).
    pub lru_ms: i64,
    /// The share a hidden share download came from.
    pub share_root: Option<String>,
}

/// One completed file, for the usage lines.
#[derive(Debug, Clone)]
pub(crate) struct UsageRow {
    pub channel: bool,
    pub is_mine: bool,
    pub sender_id: String,
    pub disk_path: String,
    pub disk_bytes: Option<u64>,
}

impl MessageStore {
    /// Completed, unexpired channel files that other people posted (`is_mine = 0`).
    pub(crate) fn media_budget_rows(&self) -> Result<Vec<BudgetRow>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, file_ext, disk_path, sender_id, disk_bytes,
                    COALESCE(viewed_at, completed_at, created_at), share_ref_json, completed_at
             FROM files
             WHERE context_type = 'channel' AND completed_at IS NOT NULL AND disk_path IS NOT NULL
               AND evicted_at IS NULL AND expired_at IS NULL AND is_mine = 0",
        ).map_err(|e| format!("Failed to prepare budget rows: {e}"))?;
        let rows = stmt.query_map([], |r| {
            let share: Option<String> = r.get(6)?;
            Ok(BudgetRow {
                file_id: r.get(0)?,
                file_ext: r.get(1)?,
                disk_path: r.get(2)?,
                sender_id: r.get(3)?,
                disk_bytes: r.get::<_, Option<i64>>(4)?.map(|n| n.max(0) as u64),
                completed_at: r.get(7)?,
                lru_ms: r.get::<_, Option<i64>>(5)?.unwrap_or(0),
                share_root: share
                    .and_then(|s| serde_json::from_str::<crate::node::ShareRef>(&s).ok())
                    .map(|s| s.root_hash)
                    .filter(|h| !h.is_empty()),
            })
        }).map_err(|e| format!("Failed to query budget rows: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// Every completed file that names a path, for the Storage Manager's lines.
    pub(crate) fn media_usage_rows(&self) -> Result<Vec<UsageRow>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT context_type, is_mine, sender_id, disk_path, disk_bytes
             FROM files WHERE completed_at IS NOT NULL AND disk_path IS NOT NULL",
        ).map_err(|e| format!("Failed to prepare usage rows: {e}"))?;
        let rows = stmt.query_map([], |r| {
            Ok(UsageRow {
                channel: r.get::<_, String>(0)? == "channel",
                is_mine: r.get::<_, i32>(1)? != 0,
                sender_id: r.get(2)?,
                disk_path: r.get(3)?,
                disk_bytes: r.get::<_, Option<i64>>(4)?.map(|n| n.max(0) as u64),
            })
        }).map_err(|e| format!("Failed to query usage rows: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// The newest view of any row naming each vault content id.
    pub(crate) fn content_views(&self) -> Result<std::collections::HashMap<String, i64>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT content_id, MAX(viewed_at) FROM files
             WHERE content_id IS NOT NULL AND viewed_at IS NOT NULL GROUP BY content_id",
        ).map_err(|e| format!("Failed to prepare content views: {e}"))?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
            .map_err(|e| format!("Failed to query content views: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// Record a legacy row's measured length, so the next pass needs no stat.
    pub(crate) fn set_file_disk_bytes(&self, file_id: &str, bytes: u64) -> Result<(), String> {
        self.conn.execute(
            "UPDATE files SET disk_bytes = ?2 WHERE file_id = ?1",
            params![file_id, bytes as i64],
        ).map(|_| ()).map_err(|e| format!("Failed to record disk bytes: {e}"))
    }

    /// Mark `file_id` evicted while it still names `disk_path` and is complete. `false` =
    /// something else (a prune, a clear, retention, a re-download) got there first.
    pub(crate) fn mark_file_evicted(&self, file_id: &str, disk_path: &str, now_ms: i64) -> Result<bool, String> {
        self.conn.execute(
            "UPDATE files SET evicted_at = ?3, disk_path = NULL, completed_at = NULL
             WHERE file_id = ?1 AND disk_path = ?2 AND completed_at IS NOT NULL
               AND evicted_at IS NULL AND expired_at IS NULL",
            params![file_id, disk_path, now_ms],
        ).map(|n| n == 1).map_err(|e| format!("Failed to mark file evicted: {e}"))
    }

    /// Undo [`Self::mark_file_evicted`] when the bytes stayed (the unlink failed, or a
    /// re-download replaced them): only the mark this pass wrote, untouched since.
    pub(crate) fn unmark_file_evicted(
        &self, file_id: &str, disk_path: &str, completed_at: i64, evicted_at: i64,
    ) -> Result<bool, String> {
        self.conn.execute(
            "UPDATE files SET evicted_at = NULL, disk_path = ?2, completed_at = ?3
             WHERE file_id = ?1 AND evicted_at = ?4 AND disk_path IS NULL AND completed_at IS NULL",
            params![file_id, disk_path, completed_at, evicted_at],
        ).map(|n| n == 1).map_err(|e| format!("Failed to put back an evicted file: {e}"))
    }

    /// Every path a files row (complete or not) or a stored share names: never a spare
    /// reconstruction, whatever its name.
    pub(crate) fn budget_referenced_paths(&self) -> Result<Vec<String>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT disk_path FROM files WHERE disk_path IS NOT NULL
             UNION SELECT disk_path FROM shares WHERE disk_path IS NOT NULL",
        ).map_err(|e| format!("Failed to prepare referenced paths: {e}"))?;
        let rows = stmt.query_map([], |r| r.get::<_, String>(0))
            .map_err(|e| format!("Failed to query referenced paths: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// `(file_id, disk_path)` of every row whose bytes came from the share `root_hash`.
    pub(crate) fn share_file_rows(&self, root_hash: &str) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, disk_path, share_ref_json FROM files
             WHERE disk_path IS NOT NULL AND share_ref_json IS NOT NULL",
        ).map_err(|e| format!("Failed to prepare share rows: {e}"))?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?)))
            .map_err(|e| format!("Failed to query share rows: {e}"))?;
        Ok(rows.flatten()
            .filter(|(_, _, j)| serde_json::from_str::<crate::node::ShareRef>(j).is_ok_and(|s| s.root_hash == root_hash))
            .map(|(f, p, _)| (f, p))
            .collect())
    }

    /// Keep & Seed's rows as one change: the share names `to` and seeds, and each card
    /// row in `cards` (`file_id`, the path it named) follows while it still names that path.
    pub(crate) fn keep_share_rows(&self, root_hash: &str, to: &str, cards: &[(String, String)]) -> Result<(), String> {
        let tx = self.conn.unchecked_transaction().map_err(|e| format!("Failed to begin keeping a share: {e}"))?;
        tx.execute("UPDATE shares SET disk_path = ?2, seeding = 1 WHERE root_hash = ?1", params![root_hash, to])
            .map_err(|e| format!("Failed to keep a share: {e}"))?;
        for (fid, from) in cards {
            tx.execute("UPDATE files SET disk_path = ?3 WHERE file_id = ?1 AND disk_path = ?2", params![fid, from, to])
                .map_err(|e| format!("Failed to move a file's path: {e}"))?;
        }
        tx.commit().map_err(|e| format!("Failed to keep a share: {e}"))
    }

    /// Whether the budget took this file's bytes and they are not back.
    pub(crate) fn file_evicted(&self, file_id: &str) -> bool {
        self.conn.query_row(
            "SELECT 1 FROM files WHERE file_id = ?1 AND evicted_at IS NOT NULL",
            params![file_id], |_| Ok(()),
        ).optional().ok().flatten().is_some()
    }

    /// `(file_id, file_ext, evicted_at)` of every evicted row, for the crash heal.
    pub(crate) fn evicted_files(&self) -> Result<Vec<(String, String, i64)>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, file_ext, evicted_at FROM files WHERE evicted_at IS NOT NULL",
        ).map_err(|e| format!("Failed to prepare evicted files: {e}"))?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map_err(|e| format!("Failed to query evicted files: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// `(file_id, disk_path)` of channel rows whose bytes live outside `files/` under a
    /// name that is not an id (hidden share downloads), for matching a view by path.
    pub(crate) fn share_backed_paths(&self) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self.conn.prepare(
            "SELECT file_id, disk_path FROM files
             WHERE context_type = 'channel' AND disk_path IS NOT NULL AND share_ref_json IS NOT NULL",
        ).map_err(|e| format!("Failed to prepare share paths: {e}"))?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("Failed to query share paths: {e}"))?;
        Ok(rows.flatten().collect())
    }

    /// Write view stamps in one transaction; a stamp never moves a row's view back.
    pub(crate) fn flush_media_views(
        &self,
        by_file: &[(String, i64)],
        by_content: &[(String, i64)],
    ) -> Result<(), String> {
        let tx = self.conn.unchecked_transaction()
            .map_err(|e| format!("Failed to begin view flush: {e}"))?;
        {
            let mut f = tx.prepare(
                "UPDATE files SET viewed_at = MAX(COALESCE(viewed_at, 0), ?2) WHERE file_id = ?1",
            ).map_err(|e| format!("Failed to prepare view flush: {e}"))?;
            for (id, at) in by_file {
                f.execute(params![id, at]).map_err(|e| format!("Failed to flush a view: {e}"))?;
            }
            let mut c = tx.prepare(
                "UPDATE files SET viewed_at = MAX(COALESCE(viewed_at, 0), ?2) WHERE content_id = ?1",
            ).map_err(|e| format!("Failed to prepare view flush: {e}"))?;
            for (id, at) in by_content {
                c.execute(params![id, at]).map_err(|e| format!("Failed to flush a view: {e}"))?;
            }
        }
        tx.commit().map_err(|e| format!("Failed to commit view flush: {e}"))
    }

    #[cfg(test)]
    pub(crate) fn file_budget_marks_for_test(&self, file_id: &str) -> (Option<i64>, Option<i64>, Option<i64>) {
        self.conn.query_row(
            "SELECT viewed_at, evicted_at, disk_bytes FROM files WHERE file_id = ?1",
            params![file_id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)),
        ).unwrap_or((None, None, None))
    }

    #[cfg(test)]
    pub(crate) fn set_file_budget_marks_for_test(
        &self, file_id: &str, viewed_at: Option<i64>, completed_at: Option<i64>, disk_bytes: Option<i64>,
    ) {
        self.conn.execute(
            "UPDATE files SET viewed_at = ?2, completed_at = COALESCE(?3, completed_at), disk_bytes = ?4
             WHERE file_id = ?1",
            params![file_id, viewed_at, completed_at, disk_bytes],
        ).expect("set budget marks");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn store() -> (crate::test_tmp::TestDir, String, MessageStore) {
        let dir = crate::test_tmp::tempdir().expect("tmp");
        let path = dir.path().join("budget.db").to_string_lossy().to_string();
        let store = MessageStore::open(&path, "pass").expect("store");
        (dir, path, store)
    }

    fn row(s: &MessageStore, fid: &str, ctx: (&str, &str)) {
        s.insert_file_metadata(fid, "a.jpg", "jpg", "image/jpeg", 10, 1, true, None, None, Some(fid),
            ctx.0, ctx.1, "them", false, 1, None, None, None).expect("row");
    }

    #[test]
    fn s10_missing_queries_skip_evicted_rows() {
        let (_d, _p, s) = store();
        for fid in ["cf", "df"] {
            row(&s, fid, if fid == "cf" { ("channel", "srv:ch") } else { ("dm", "peer") });
        }
        s.conn.execute("INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, file_id)
                        VALUES ('srv', 'ch', 'them', '', 0, 1, 'cf')", []).unwrap();
        s.conn.execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, file_id)
                        VALUES ('peer', '', 0, 1, 'df')", []).unwrap();
        let all = |s: &MessageStore| {
            let mut v = s.get_missing_file_ids().unwrap();
            v.extend(s.get_missing_file_ids_for_dm("peer").unwrap());
            v.extend(s.get_missing_file_ids_for_server("srv").unwrap());
            v.extend(s.get_missing_image_file_ids_for_server("srv").unwrap());
            v.sort();
            v
        };
        assert_eq!(all(&s), vec!["cf", "cf", "cf", "df", "df"]);
        s.conn.execute("UPDATE files SET evicted_at = 5", []).unwrap();
        assert!(all(&s).is_empty(), "an evicted file comes back only on a tap, never by a sweep");
    }

    #[test]
    fn s10_clear_resets_evicted() {
        let (_d, _p, s) = store();
        row(&s, "a", ("channel", "srv:ch"));
        row(&s, "b", ("channel", "srv:ch"));
        s.conn.execute("UPDATE files SET evicted_at = 5", []).unwrap();
        assert_eq!(s.null_disk_path_for_context("channel", "srv:ch").unwrap(), 2);
        assert!(!s.file_evicted("a") && !s.file_evicted("b"), "a cleared card is a plain Download");
        s.conn.execute("UPDATE files SET evicted_at = 6", []).unwrap();
        s.null_disk_path_all().unwrap();
        assert!(!s.file_evicted("a"));
    }

    #[test]
    fn s10_scrub_drops_budget_and_marks() {
        let (_d, _p, s) = store();
        row(&s, "a", ("channel", "srv:ch"));
        s.conn.execute("UPDATE files SET evicted_at = 5, viewed_at = 6", []).unwrap();
        s.save_setting("media_budget_mb", "2048").unwrap();
        s.save_setting("media_budget_migrated", "1").unwrap();
        s.scrub_device_secrets().unwrap();
        assert_eq!(s.load_setting("media_budget_mb").unwrap(), None, "a copy starts at its own default");
        assert_eq!(s.load_setting("media_budget_migrated").unwrap(), None);
        assert_eq!(s.file_budget_marks_for_test("a").0, None);
        assert!(!s.file_evicted("a"), "a copy never says this device removed what it never held");
    }

    #[test]
    fn s10_old_db_gains_columns() {
        let (_d, path, s) = store();
        row(&s, "a", ("channel", "srv:ch"));
        s.conn.execute_batch(
            "DROP INDEX idx_files_budget;
             ALTER TABLE files DROP COLUMN viewed_at;
             ALTER TABLE files DROP COLUMN evicted_at;
             ALTER TABLE files DROP COLUMN disk_bytes;").expect("make a pre-S10 db");
        drop(s);
        // The schema runs once per process per path: open a copy, as an upgrade would.
        let copy = format!("{path}.old.db");
        std::fs::copy(&path, &copy).unwrap();
        if std::path::Path::new(&format!("{path}-wal")).exists() {
            std::fs::copy(format!("{path}-wal"), format!("{copy}-wal")).unwrap();
        }
        let s = MessageStore::open(&copy, "pass").expect("reopen");
        assert!(s.get_file_metadata("a").unwrap().is_some(), "rows survive");
        s.conn.execute("UPDATE files SET viewed_at = 1, evicted_at = 2, disk_bytes = 3", []).expect("columns are back");
        assert_eq!(s.file_budget_marks_for_test("a"), (Some(1), Some(2), Some(3)));
    }
}
