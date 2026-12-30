//! S7: the placer's queue (`blob_placements`). Rows are this device's own DM sends only,
//! keyed by file id and scoped by the sending device: a placer runs only its own rows, so
//! a link snapshot's or a migrated row is never adopted (F14). A row never holds a key or a
//! nonce prefix: every start reads them through `blob_ref::bound_blob`. A deletion of our
//! own post turns a placed or half-uploaded row into a tombstone that carries only what a
//! DELETE or a multipart abort needs (node id, blob id, upload id).

use rusqlite::{params, Connection, OptionalExtension};

use super::{ddl, in_write_tx, MessageStore};

/// Placed rows older than this drop their index; the row stays while its post's card does
/// (up to [`MAX_ROWS`]), so a later deletion still finds it.
pub(crate) const PLACED_KEEP_MS: i64 = 90 * DAY_MS;
/// Finished failures, drops, foreign rows and tombstones (ours too) are forgotten after this.
pub(crate) const FINISHED_KEEP_MS: i64 = 30 * DAY_MS;
/// Rows kept per database; the oldest finished go first, open rows never.
pub(crate) const MAX_ROWS: i64 = 20_000;
/// Tombstones kept, newest first; the node's own idle abort releases what falls off.
pub(crate) const MAX_TOMBSTONES: i64 = 4_096;
const DAY_MS: i64 = 86_400_000;

/// Columns S7 adds; additive, so a database from S5 opens unchanged.
pub(super) fn migrate_columns(conn: &Connection) -> Result<(), String> {
    for col in [
        "device TEXT",
        "size INTEGER",
        "queued_at INTEGER",
        "lane TEXT",
        "why TEXT",
        "mp_json TEXT",
        "sent INTEGER",
        "node_only INTEGER",
        "kind TEXT NOT NULL DEFAULT 'place'",
        "blob_id TEXT",
    ] {
        super::migrate(conn, &format!("ALTER TABLE blob_placements ADD COLUMN {col};"));
    }
    // A row from before the device column is never adopted: only its sender held the bytes.
    conn.execute(
        "UPDATE blob_placements SET state = 'dropped', why = 'legacy'
          WHERE device IS NULL AND state <> 'dropped'",
        [],
    )
    .map_err(|e| format!("Failed to retire legacy placements: {e}"))?;
    ddl(conn, "blob_placements device index", "CREATE INDEX IF NOT EXISTS idx_blob_placements_device ON blob_placements (device, state)")
}

/// A hide of our own post (a signed deletion): any job that may have put bytes on the
/// node keeps a tombstone so the uploader can DELETE the blob (or abort its multipart): a
/// placed one, one in flight, and one that sent bytes whose answer was lost (waiting,
/// failed, or queued again). A node that never got it answers the DELETE with "gone". A
/// job that never sent a byte, or was dropped for another node, goes without one. Called
/// before the refs go: the blob id is read from the ref.
pub(super) fn tombstone_hidden(conn: &Connection, message_id: &str, now_ms: i64) -> Result<(), String> {
    conn.execute(
        "UPDATE blob_placements
            SET kind = CASE WHEN state = 'placed' OR mp_json IS NULL THEN 'delete' ELSE 'abort' END,
                blob_id = (SELECT json_extract(f.blob_json, '$.id') FROM files f WHERE f.file_id = blob_placements.file_id),
                mp_json = CASE WHEN state = 'placed' THEN NULL ELSE mp_json END,
                idx = X'', state = 'queued', why = NULL, next_at = NULL, tries = 0, queued_at = ?2
          WHERE kind = 'place' AND device IS NOT NULL AND state <> 'dropped'
            AND (state IN ('placed', 'uploading') OR mp_json IS NOT NULL OR COALESCE(sent, 0) > 0)
            AND file_id IN (SELECT file_id FROM files WHERE message_id = ?1 AND blob_json IS NOT NULL)",
        params![message_id, now_ms],
    )
    .map_err(|e| format!("Failed to keep placement tombstones: {e}"))?;
    conn.execute(
        "DELETE FROM blob_placements WHERE kind = 'place'
            AND file_id IN (SELECT file_id FROM files WHERE message_id = ?1)",
        params![message_id],
    )
    .map(|_| ())
    .map_err(|e| format!("Failed to drop placements: {e}"))
}

/// One queue row as the placer reads it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct PlacementRow {
    pub fid: String,
    pub node_id: String,
    pub idx: Vec<u8>,
    pub state: String,
    pub why: Option<String>,
    pub lane: String,
    pub mp_json: Option<String>,
    pub sent: u64,
    pub size: u64,
    pub node_only: bool,
    /// `place`, `delete` or `abort`.
    pub kind: String,
    pub blob_id: Option<String>,
    pub next_at: Option<i64>,
    pub queued_at: i64,
    pub tries: i64,
}

/// What a new own-send job names.
pub(crate) struct NewPlacement<'a> {
    pub fid: &'a str,
    pub json: &'a str,
    pub node_id: &'a str,
    pub idx: &'a [u8],
    pub device: &'a str,
    pub lane: &'a str,
    pub size: u64,
    pub node_only: bool,
    pub now_ms: i64,
}

const ROW_COLS: &str = "file_id, node_id, idx, state, why, COALESCE(lane, 'small'), mp_json, COALESCE(sent, 0),
    COALESCE(size, 0), COALESCE(node_only, 0), kind, blob_id, next_at, COALESCE(queued_at, 0), tries";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<PlacementRow> {
    Ok(PlacementRow {
        fid: r.get(0)?,
        node_id: r.get(1)?,
        idx: r.get(2)?,
        state: r.get(3)?,
        why: r.get(4)?,
        lane: r.get(5)?,
        mp_json: r.get(6)?,
        sent: r.get::<_, i64>(7)?.max(0) as u64,
        size: r.get::<_, i64>(8)?.max(0) as u64,
        node_only: r.get::<_, i64>(9)? != 0,
        kind: r.get(10)?,
        blob_id: r.get(11)?,
        next_at: r.get(12)?,
        queued_at: r.get(13)?,
        tries: r.get(14)?,
    })
}

/// A placement outcome the placer records (`state` in the fixed vocabulary).
pub(crate) struct PlacementSet<'a> {
    pub state: &'a str,
    pub why: Option<&'a str>,
    pub next_at: Option<i64>,
}

impl MessageStore {
    /// Our own sent file's ref and its placement job, in ONE transaction, before the DM row
    /// is written: a crash after it leaves a ref no row pins, which binds nothing.
    pub(crate) fn set_own_file_blob_job(&self, p: &NewPlacement<'_>) -> Result<bool, String> {
        in_write_tx(&self.conn, |conn| {
            let n = conn
                .execute(
                    "UPDATE files SET blob_json = ?2 WHERE file_id = ?1 AND context_type = 'dm'
                       AND blob_json IS NULL AND blob_dead IS NULL",
                    params![p.fid, p.json],
                )
                .map_err(|e| e.to_string())?;
            if n > 0 {
                conn.execute(
                    "INSERT OR REPLACE INTO blob_placements
                        (file_id, node_id, idx, state, device, size, queued_at, lane, node_only, kind, sent)
                     VALUES (?1, ?2, ?3, 'queued', ?4, ?5, ?6, ?7, ?8, 'place', 0)",
                    params![p.fid, p.node_id, p.idx, p.device, p.size as i64, p.now_ms, p.lane, p.node_only as i64],
                )
                .map_err(|e| e.to_string())?;
            }
            Ok(n > 0)
        })
    }

    /// S5's tests: a job of the device `dev-test`.
    #[cfg(test)]
    pub(crate) fn set_own_file_blob(&self, fid: &str, json: &str, node_id: &str, idx: &[u8]) -> Result<bool, String> {
        self.set_own_file_blob_job(&NewPlacement {
            fid, json, node_id, idx, device: "dev-test", lane: "small", size: 0, node_only: false, now_ms: crate::node::types::now_ms(),
        })
    }

    /// This device's open rows (queued, uploading, waiting) and its tombstones, oldest first.
    pub(crate) fn placements_open(&self, device: &str) -> Vec<PlacementRow> {
        let sql = format!(
            "SELECT {ROW_COLS} FROM blob_placements
              WHERE device = ?1 AND state IN ('queued', 'uploading', 'waiting')
              ORDER BY COALESCE(queued_at, 0), file_id"
        );
        self.conn
            .prepare(&sql)
            .and_then(|mut st| st.query_map(params![device], row)?.collect())
            .unwrap_or_default()
    }

    /// One row of this device, whatever its kind.
    pub(crate) fn placement_row(&self, device: &str, fid: &str) -> Option<PlacementRow> {
        let sql = format!("SELECT {ROW_COLS} FROM blob_placements WHERE device = ?1 AND file_id = ?2");
        self.conn.query_row(&sql, params![device, fid], row).optional().ok().flatten()
    }

    /// Move a job of this device; a row a hide removed or turned into a tombstone stays as it is.
    pub(crate) fn placement_set(&self, device: &str, fid: &str, s: &PlacementSet<'_>, now_ms: i64) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE blob_placements SET state = ?3, why = ?4, next_at = ?5,
                        tries = tries + CASE WHEN ?3 IN ('waiting', 'failed') THEN 1 ELSE 0 END,
                        placed_at = CASE WHEN ?3 = 'placed' THEN ?6 ELSE placed_at END,
                        mp_json = CASE WHEN ?3 IN ('placed', 'failed', 'dropped') THEN NULL ELSE mp_json END
                  WHERE device = ?1 AND file_id = ?2 AND kind = 'place'",
                params![device, fid, s.state, s.why, s.next_at, now_ms],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to record placement: {e}"))
    }

    /// The resume point of a multipart upload, saved before its first part (F12b).
    pub(crate) fn placement_set_mp(&self, device: &str, fid: &str, mp_json: Option<&str>) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE blob_placements SET mp_json = ?3 WHERE device = ?1 AND file_id = ?2 AND kind = 'place'",
                params![device, fid, mp_json],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to save the upload's resume point: {e}"))
    }

    pub(crate) fn placement_set_sent(&self, device: &str, fid: &str, sent: u64) {
        let _ = self.conn.execute(
            "UPDATE blob_placements SET sent = ?3 WHERE device = ?1 AND file_id = ?2 AND kind = 'place'",
            params![device, fid, sent as i64],
        );
    }

    /// A parked node answered again: this device's rows waiting for it are due now.
    pub(crate) fn placements_node_resumed(&self, device: &str, node_id: &str) {
        let _ = self.conn.execute(
            "UPDATE blob_placements SET next_at = NULL WHERE device = ?1 AND node_id = ?2 AND kind = 'place' AND state = 'waiting'",
            params![device, node_id],
        );
    }

    /// The tombstone `t` of this device, once its node no longer needs to hear about it: only
    /// that tombstone (its kind and blob), never one written over it meanwhile.
    pub(crate) fn placement_forget(&self, device: &str, t: &PlacementRow) {
        let _ = self.conn.execute(
            "DELETE FROM blob_placements WHERE device = ?1 AND file_id = ?2 AND kind <> 'place'
               AND kind = ?3 AND blob_id IS ?4",
            params![device, t.fid, t.kind, t.blob_id],
        );
    }

    /// This device's tombstone for `fid` as it stands now.
    pub(crate) fn placement_tombstone(&self, device: &str, fid: &str) -> Option<PlacementRow> {
        let sql = format!("SELECT {ROW_COLS} FROM blob_placements WHERE device = ?1 AND file_id = ?2 AND kind <> 'place'");
        self.conn.query_row(&sql, params![device, fid], row).optional().ok().flatten()
    }

    /// A tombstone's next try.
    pub(crate) fn placement_tombstone_wait(&self, device: &str, fid: &str, next_at: i64) {
        let _ = self.conn.execute(
            "UPDATE blob_placements SET next_at = ?3, tries = tries + 1 WHERE device = ?1 AND file_id = ?2 AND kind <> 'place'",
            params![device, fid, next_at],
        );
    }

    /// A blob that reached the node after its post was hidden: delete it there.
    pub(crate) fn placement_add_tombstone(&self, device: &str, fid: &str, node_id: &str, blob_id: &str, now_ms: i64) -> bool {
        self.conn.execute(
            "INSERT OR REPLACE INTO blob_placements (file_id, node_id, idx, state, device, queued_at, kind, blob_id)
             VALUES (?1, ?2, X'', 'queued', ?3, ?4, 'delete', ?5)",
            params![fid, node_id, device, now_ms, blob_id],
        )
        .is_ok()
    }

    /// `f` under one write transaction on this store's connection.
    pub(crate) fn placement_tx<T>(&self, f: impl FnOnce(&Self) -> Result<T, String>) -> Result<T, String> {
        in_write_tx(&self.conn, |_| f(self))
    }

    /// The card's disk path when `fid` holds a live ref of a post whose DM row is not written
    /// yet (the send writes its job first); `None` for any other card.
    pub(crate) fn awaiting_dm_row(&self, fid: &str) -> Option<Option<String>> {
        self.conn
            .query_row(
                "SELECT f.disk_path FROM files f WHERE f.file_id = ?1 AND f.context_type = 'dm'
                   AND f.blob_json IS NOT NULL AND f.blob_dead IS NULL AND f.message_id IS NOT NULL
                   AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.message_id = f.message_id)",
                params![fid],
                |r| r.get(0),
            )
            .optional()
            .ok()
            .flatten()
    }

    /// A queued job of this device looks again at `next_at` (its post's DM row is not here yet).
    pub(crate) fn placement_wait_for_row(&self, device: &str, fid: &str, next_at: i64) {
        let _ = self.conn.execute(
            "UPDATE blob_placements SET next_at = ?3 WHERE device = ?1 AND file_id = ?2 AND kind = 'place' AND state = 'queued'",
            params![device, fid, next_at],
        );
    }

    /// Whether a blob of `fid` that landed after its post stopped binding is deleted again: only
    /// for a deletion for everyone (its row hidden, or the hide's own tombstone still queued);
    /// a prune, an expiry or a stripped ref leaves it on the node (R-SN-32).
    pub(crate) fn landed_blob_goes(&self, device: &str, fid: &str) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT EXISTS (SELECT 1 FROM blob_placements WHERE device = ?1 AND file_id = ?2 AND kind <> 'place')
                     OR EXISTS (SELECT 1 FROM files f JOIN messages m ON m.message_id = f.message_id
                                 WHERE f.file_id = ?2 AND m.hidden_at IS NOT NULL)",
                params![device, fid],
                |r| r.get(0),
            )
            .map_err(|e| format!("Failed to judge a landed blob: {e}"))
    }

    /// Re-arm a failed or waiting job of this device (Try again, or its bytes are back).
    /// `only_local`: re-arm only a job that failed for want of our own bytes.
    pub(crate) fn placement_rearm(&self, device: &str, fid: &str, only_local: bool) -> bool {
        self.conn
            .execute(
                "UPDATE blob_placements SET state = 'queued', why = NULL, next_at = NULL, queued_at = ?3
                  WHERE device = ?1 AND file_id = ?2 AND kind = 'place' AND state IN ('failed', 'waiting')
                    AND (?4 = 0 OR (state = 'failed' AND why = 'local'))",
                params![device, fid, crate::node::types::now_ms(), only_local as i64],
            )
            .is_ok_and(|n| n > 0)
    }

    /// A job (of whichever device sent from this database) that failed for want of our own
    /// bytes, re-armed because they landed again.
    pub(crate) fn placement_rearm_local(&self, fid: &str) -> bool {
        self.conn
            .execute(
                "UPDATE blob_placements SET state = 'queued', why = NULL, next_at = NULL
                  WHERE file_id = ?1 AND kind = 'place' AND state = 'failed' AND why = 'local'",
                params![fid],
            )
            .is_ok_and(|n| n > 0)
    }

    /// The jobs of this device for `fids`, as the app shows them (no key, no blob id).
    pub(crate) fn placements_shown(&self, device: &str, fids: &[String]) -> Vec<PlacementRow> {
        let sql = format!("SELECT {ROW_COLS} FROM blob_placements WHERE device = ?1 AND file_id = ?2 AND kind = 'place'");
        let Ok(mut st) = self.conn.prepare(&sql) else { return Vec::new() };
        fids.iter().filter_map(|f| st.query_row(params![device, f], row).optional().ok().flatten()).collect()
    }

    /// File ids of ANY device's open jobs (Clear downloads runs without a device in hand).
    pub(crate) fn placements_needing_bytes_any(&self) -> std::collections::HashSet<String> {
        self.conn
            .prepare(
                "SELECT file_id FROM blob_placements WHERE device IS NOT NULL AND kind = 'place'
                   AND state IN ('queued', 'uploading', 'waiting')",
            )
            .and_then(|mut st| st.query_map([], |r| r.get(0))?.collect())
            .unwrap_or_default()
    }

    /// The queue's bounds, run at placer start (D3): other devices' rows age out, finished
    /// rows go after their keep, the table and the tombstones stay under their caps.
    pub(crate) fn prune_placements(&self, device: &str, now_ms: i64) -> Result<(), String> {
        in_write_tx(&self.conn, |conn| {
            let ex = |sql: &str, p: &[&dyn rusqlite::ToSql]| conn.execute(sql, p).map(|_| ()).map_err(|e| format!("Failed to prune placements: {e}"));
            let finished_before = now_ms.saturating_sub(FINISHED_KEEP_MS);
            ex(
                "DELETE FROM blob_placements WHERE (device IS NULL OR device <> ?1) AND COALESCE(queued_at, 0) < ?2",
                &[&device, &finished_before],
            )?;
            // An old placed row stays for a later deletion (which reads the blob id from the
            // ref) but drops its index; one whose card is gone has nothing left to delete for.
            ex(
                "UPDATE blob_placements SET idx = X''
                  WHERE kind = 'place' AND state = 'placed' AND COALESCE(placed_at, 0) < ?1 AND length(idx) > 0",
                &[&now_ms.saturating_sub(PLACED_KEEP_MS)],
            )?;
            ex(
                "DELETE FROM blob_placements WHERE kind = 'place' AND state = 'placed'
                   AND NOT EXISTS (SELECT 1 FROM files f WHERE f.file_id = blob_placements.file_id)",
                &[],
            )?;
            ex(
                "DELETE FROM blob_placements WHERE kind = 'place' AND state IN ('failed', 'dropped') AND COALESCE(queued_at, 0) < ?1",
                &[&finished_before],
            )?;
            // Our own tombstones too: one a node keeps refusing is not retried for ever.
            ex("DELETE FROM blob_placements WHERE kind <> 'place' AND COALESCE(queued_at, 0) < ?1", &[&finished_before])?;
            ex(
                "DELETE FROM blob_placements WHERE kind <> 'place' AND file_id NOT IN
                   (SELECT file_id FROM blob_placements WHERE kind <> 'place' ORDER BY COALESCE(queued_at, 0) DESC, file_id LIMIT ?1)",
                &[&MAX_TOMBSTONES],
            )?;
            let total: i64 = conn.query_row("SELECT COUNT(*) FROM blob_placements", [], |r| r.get(0)).map_err(|e| e.to_string())?;
            if total > MAX_ROWS {
                ex(
                    "DELETE FROM blob_placements WHERE file_id IN (SELECT file_id FROM blob_placements
                       WHERE kind = 'place' AND state IN ('placed', 'failed', 'dropped')
                       ORDER BY COALESCE(queued_at, 0), file_id LIMIT ?1)",
                    &[&(total - MAX_ROWS)],
                )?;
            }
            Ok(())
        })
    }

    /// This device's failed jobs (S8's count).
    pub(crate) fn placements_failed_count(&self, device: &str) -> u32 {
        self.conn
            .query_row(
                "SELECT COUNT(*) FROM blob_placements WHERE device = ?1 AND kind = 'place' AND state = 'failed'",
                params![device],
                |r| r.get::<_, i64>(0),
            )
            .map_or(0, |n| n as u32)
    }

    /// The signed time (ms) of DM post `mid`, as its row holds it.
    pub(crate) fn dm_post_time_ms(&self, mid: &str) -> Option<i64> {
        self.conn
            .query_row("SELECT timestamp FROM messages WHERE message_id = ?1", params![mid], |r| r.get(0))
            .optional()
            .ok()
            .flatten()
    }

    /// Up to `limit` of our own DM posts' file ids that hold a ref and that our node took
    /// (a placed job), in random order (the health probe's sample, never grouped by
    /// conversation): a blob still on its way would read as missing.
    pub(crate) fn own_blob_fids_random(&self, limit: i64) -> Vec<String> {
        self.conn
            .prepare(
                "SELECT f.file_id FROM files f JOIN messages m ON m.message_id = f.message_id
                  WHERE f.context_type = 'dm' AND f.blob_json IS NOT NULL AND f.blob_dead IS NULL
                    AND m.is_mine = 1 AND m.hidden_at IS NULL
                    AND EXISTS (SELECT 1 FROM blob_placements p
                                 WHERE p.file_id = f.file_id AND p.kind = 'place' AND p.state = 'placed')
                  ORDER BY RANDOM() LIMIT ?1",
            )
            .and_then(|mut st| st.query_map(params![limit], |r| r.get(0))?.collect())
            .unwrap_or_default()
    }

    /// This device's large-send jobs still waiting for a DM row that never came (a crash
    /// between the files row and the message row, F13), queued before `before_ms`. One whose
    /// send still goes on is that send's to clean up, right before its next pass.
    pub(crate) fn placements_unbound_large(&self, device: &str, before_ms: i64) -> Vec<(String, Option<String>)> {
        self.conn
            .prepare(
                "SELECT p.file_id, f.disk_path FROM blob_placements p LEFT JOIN files f ON f.file_id = p.file_id
                  WHERE p.device = ?1 AND p.kind = 'place' AND p.lane = 'large' AND p.state = 'queued'
                    AND COALESCE(p.queued_at, 0) < ?2
                    AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.message_id = f.message_id)
                    AND NOT EXISTS (SELECT 1 FROM large_sends l WHERE l.message_id = f.message_id AND l.failed IS NULL)",
            )
            .and_then(|mut st| st.query_map(params![device, before_ms], |r| Ok((r.get(0)?, r.get(1)?)))?.collect())
            .unwrap_or_default()
    }

    /// Drop an unbound large send's job, ref and files row (its bytes are the caller's).
    pub(crate) fn drop_unbound_large(&self, device: &str, fid: &str) -> Result<(), String> {
        in_write_tx(&self.conn, |conn| {
            conn.execute(
                "UPDATE blob_placements SET state = 'dropped', why = 'unbound' WHERE device = ?1 AND file_id = ?2 AND kind = 'place'",
                params![device, fid],
            )
            .map_err(|e| e.to_string())?;
            conn.execute(
                "DELETE FROM files WHERE file_id = ?1
                   AND NOT EXISTS (SELECT 1 FROM messages m WHERE m.message_id = files.message_id)",
                params![fid],
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
        })
    }
}
