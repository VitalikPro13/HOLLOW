//! What a device still lacks of a DM conversation it takes newest first (0.15.1,
//! `DM_HISTORY_PLAN.md`), and where it vouches from meanwhile: the DM twin of the
//! channel `channel_sync_holes` and `channel_held_from`.
//!
//! A hole says: rows strictly below the top (`below`, `below_mid`) and at or after
//! `all_from` may be missing here. Only our own asks open one (a tail sent holding
//! nothing, our own return); it moves only down, to a row that landed; one row per
//! conversation, kept across restarts so the fill resumes.

use rusqlite::{params, Connection, OptionalExtension};

use super::{ddl, dm_message_from_row, MessageStore, StoredMessage, DM_MSG_COLS};

/// A row a DM page may carry: one with a message id.
const PAGE_ROW: &str = "message_id IS NOT NULL AND message_id <> ''";

pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(
        conn,
        "dm_sync_holes table",
        "CREATE TABLE IF NOT EXISTS dm_sync_holes (
            convo     TEXT PRIMARY KEY,
            below     INTEGER NOT NULL,
            below_mid TEXT NOT NULL DEFAULT '',
            all_from  INTEGER NOT NULL,
            returned  INTEGER NOT NULL DEFAULT 0,
            opened_at INTEGER NOT NULL,
            probe     INTEGER NOT NULL DEFAULT 0
        )",
    )?;
    // Conversations this device holds from their start, by a party's word (a hole a
    // party's page closed at the start) or as part of a linked copy of a device that did.
    ddl(
        conn,
        "dm_history_whole table",
        "CREATE TABLE IF NOT EXISTS dm_history_whole (
            convo TEXT PRIMARY KEY,
            at    INTEGER NOT NULL
        )",
    )
}

/// Conversations a rescan gives a probe at once.
pub(crate) const PROBES_PER_SCAN: usize = 64;

/// One conversation's hole.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct DmHole {
    pub(crate) convo: String,
    pub(crate) below: i64,
    /// Empty = the whole millisecond `below` lies above the hole (a return's clock top):
    /// `""` sorts first, so (below, "") bounds the hole as a plain timestamp does.
    pub(crate) below_mid: String,
    pub(crate) all_from: i64,
    /// Opened by our own return after a long absence (A2), not by a tail.
    pub(crate) returned: bool,
    /// A PROBE: we hold rows of the conversation but no party ever said we hold it from
    /// its start (a live row came first, a crash, an old copy). It asks below our oldest
    /// row and changes nothing we vouch for: two old copies, each probing, would
    /// otherwise each wait for the other's word forever.
    pub(crate) probe: bool,
}

/// A newest-first page read: rows NEWEST first, and whether more lie below them.
pub(crate) struct DmDescRows {
    pub(crate) rows: Vec<StoredMessage>,
    pub(crate) more_below: bool,
}

fn hole_from_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<DmHole> {
    Ok(DmHole { convo: r.get(0)?, below: r.get(1)?, below_mid: r.get(2)?, all_from: r.get(3)?, returned: r.get::<_, i64>(4)? != 0, probe: r.get::<_, i64>(5)? != 0 })
}

impl MessageStore {
    pub(crate) fn dm_hole(&self, convo: &str) -> Option<DmHole> {
        self.conn
            .query_row("SELECT convo, below, below_mid, all_from, returned, probe FROM dm_sync_holes WHERE convo = ?1", [convo], hole_from_row)
            .optional()
            .ok()
            .flatten()
    }

    /// Every open DM hole, at most `limit`, the oldest opened first.
    pub(crate) fn dm_holes(&self, limit: usize) -> Vec<DmHole> {
        let Ok(mut stmt) = self.conn.prepare_cached("SELECT convo, below, below_mid, all_from, returned, probe FROM dm_sync_holes ORDER BY opened_at, convo LIMIT ?1") else {
            return Vec::new();
        };
        stmt.query_map([limit as i64], hole_from_row).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// Open a hole under `top` down to `all_from`, unless the conversation has one or the
    /// stretch is empty. Whether it opened.
    pub(crate) fn open_dm_hole(&self, convo: &str, top: (i64, &str), all_from: i64, returned: bool, now: i64) -> Result<bool, String> {
        let empty = if top.1.is_empty() { all_from >= top.0 } else { all_from > top.0 };
        if empty {
            return Ok(false);
        }
        // A probe gives way to a hole our own asks open.
        self.drop_dm_probe(convo)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO dm_sync_holes (convo, below, below_mid, all_from, returned, opened_at) VALUES (?1, ?2, ?3, ?4, ?5, ?6)",
                params![convo, top.0, top.1, all_from, returned as i64, now],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to open a DM hole: {e}"))
    }

    /// Lower the hole's top to `to`, never raise it. Whether it moved.
    pub(crate) fn lower_dm_hole(&self, convo: &str, to: (i64, &str)) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE dm_sync_holes SET below = ?2, below_mid = ?3
                 WHERE convo = ?1 AND (?2, ?3) < (below, below_mid)",
                params![convo, to.0, to.1],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to lower a DM hole: {e}"))
    }

    #[cfg(test)]
    pub(crate) fn close_dm_hole(&self, convo: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM dm_sync_holes WHERE convo = ?1", [convo])
            .map(|_| ())
            .map_err(|e| format!("Failed to close a DM hole: {e}"))
    }

    /// Close `convo`'s hole on a party's word that its page reached the conversation's
    /// start, and note the conversation as held from its start, in one transaction. A
    /// return's hole reaches only its own floor, so it notes nothing.
    pub(crate) fn close_dm_hole_at_start(&self, convo: &str, now: i64) -> Result<(), String> {
        let tx = self.conn.unchecked_transaction().map_err(|e| format!("Failed to begin a DM hole close: {e}"))?;
        tx.execute(
            "INSERT OR REPLACE INTO dm_history_whole (convo, at)
             SELECT ?1, ?2 WHERE NOT EXISTS (SELECT 1 FROM dm_sync_holes WHERE convo = ?1 AND all_from > 0)",
            params![convo, now],
        )
        .map_err(|e| format!("Failed to note a DM conversation whole: {e}"))?;
        tx.execute("DELETE FROM dm_sync_holes WHERE convo = ?1", [convo]).map_err(|e| format!("Failed to close a DM hole: {e}"))?;
        tx.commit().map_err(|e| format!("Failed to close a DM hole: {e}"))
    }

    /// Whether a party's word says this device holds `convo` from its start.
    #[cfg(test)]
    pub(crate) fn dm_held_whole(&self, convo: &str) -> bool {
        self.conn
            .query_row("SELECT EXISTS(SELECT 1 FROM dm_history_whole WHERE convo = ?1)", [convo], |r| r.get(0))
            .unwrap_or(false)
    }

    /// Give a probe to conversations we hold rows of with no hole and no party's word
    /// that we hold them from the start: at most [`PROBES_PER_SCAN`] a call, its top our
    /// oldest row there. How many opened.
    pub(crate) fn open_dm_probes(&self, now: i64) -> Result<usize, String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO dm_sync_holes (convo, below, below_mid, all_from, returned, opened_at, probe)
                 SELECT c.peer_id, o.timestamp, o.message_id, 0, 0, ?1, 1
                 FROM (SELECT DISTINCT peer_id FROM messages
                       WHERE message_id IS NOT NULL AND message_id <> ''
                         AND peer_id NOT IN (SELECT convo FROM dm_history_whole)
                         AND peer_id NOT IN (SELECT convo FROM dm_sync_holes)
                       LIMIT ?2) c
                 JOIN messages o ON o.rowid = (
                     SELECT rowid FROM messages
                     WHERE peer_id = c.peer_id AND message_id IS NOT NULL AND message_id <> ''
                     ORDER BY timestamp, message_id LIMIT 1)",
                params![now, PROBES_PER_SCAN as i64],
            )
            .map_err(|e| format!("Failed to open DM probes: {e}"))
    }

    /// Replace `convo`'s probe (only a probe) with nothing, so a real hole may open.
    pub(crate) fn drop_dm_probe(&self, convo: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM dm_sync_holes WHERE convo = ?1 AND probe = 1", [convo])
            .map(|_| ())
            .map_err(|e| format!("Failed to drop a DM probe: {e}"))
    }

    /// Where this device vouches for `convo` from: `None` = whole (no hole); else its
    /// oldest row above the hole's top millisecond (at or after it when the top names no
    /// row), `i64::MAX` with none. A row sharing the top's millisecond below its id may
    /// be missing, so a composite top vouches from the next millisecond.
    pub(crate) fn dm_held_from(&self, convo: &str) -> Option<i64> {
        let hole = self.dm_hole(convo).filter(|h| !h.probe)?;
        let from = if hole.below_mid.is_empty() { hole.below } else { hole.below.saturating_add(1) };
        let x: Option<i64> = self
            .conn
            .query_row(
                &format!("SELECT MIN(timestamp) FROM messages WHERE peer_id = ?1 AND {PAGE_ROW} AND timestamp >= ?2"),
                params![convo, from],
                |r| r.get(0),
            )
            .ok()
            .flatten();
        Some(x.unwrap_or(i64::MAX))
    }

    /// Whether `convo` holds a row under `mid`: a row filed under another conversation
    /// never counts as landed here.
    pub(crate) fn dm_row_held(&self, convo: &str, mid: &str) -> bool {
        self.conn
            .query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE peer_id = ?1 AND message_id = ?2)", [convo, mid], |r| r.get(0))
            .unwrap_or(false)
    }

    /// Whether we hold any row of `convo` at all.
    pub(crate) fn dm_holds_any(&self, convo: &str) -> bool {
        self.conn
            .query_row("SELECT EXISTS(SELECT 1 FROM messages WHERE peer_id = ?1)", [convo], |r| r.get(0))
            .unwrap_or(false)
    }

    /// The newest `limit` rows of `convo` after `since` and at or after `from`, strictly
    /// below `below` in (timestamp, message id) order (`None` = the newest), NEWEST first;
    /// `mine_only` = the rows we sent. Rows without an id ride no page.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dm_page_before(&self, convo: &str, mine_only: bool, since: i64, from: i64, below: Option<(i64, &str)>, limit: usize) -> Result<DmDescRows, String> {
        let mut out = DmDescRows { rows: Vec::new(), more_below: false };
        if limit == 0 {
            return Ok(out);
        }
        let mine = if mine_only { "AND is_mine = 1" } else { "" };
        let cursor = if below.is_some() { "AND (timestamp, message_id) < (?4, ?5)" } else { "" };
        let (top, mid) = below.unwrap_or((i64::MAX, ""));
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                "SELECT {DM_MSG_COLS} FROM messages
                 WHERE peer_id = ?1 AND {PAGE_ROW} AND timestamp > ?2 AND timestamp >= ?3 {cursor} {mine}
                 ORDER BY timestamp DESC, message_id DESC LIMIT ?6"
            ))
            .map_err(|e| format!("Failed to prepare a DM newest-first read: {e}"))?;
        let mut rows = stmt
            .query(params![convo, since, from, top, mid, (limit + 1) as i64])
            .map_err(|e| format!("Failed to read DM rows newest first: {e}"))?;
        while let Some(row) = rows.next().map_err(|e| format!("Failed to read a DM row: {e}"))? {
            if out.rows.len() == limit {
                out.more_below = true;
                break;
            }
            out.rows.push(dm_message_from_row(row).map_err(|e| format!("Failed to read a DM row: {e}"))?);
        }
        Ok(out)
    }

    /// Rows of `convo` at or after `from`, `mine` = only rows we sent (`Some(true)`) or
    /// received (`Some(false)`): what a first catch-up page's `total` counts, and what the
    /// asker holds of the same stretch (A2).
    pub(crate) fn dm_rows_from(&self, convo: &str, from: i64, mine: Option<bool>) -> u32 {
        let dir = match mine {
            Some(true) => "AND is_mine = 1",
            Some(false) => "AND is_mine = 0",
            None => "",
        };
        self.conn
            .query_row(
                &format!("SELECT COUNT(*) FROM messages WHERE peer_id = ?1 AND {PAGE_ROW} AND timestamp >= ?2 {dir}"),
                params![convo, from],
                |r| r.get::<_, i64>(0),
            )
            .map(|n| n.clamp(0, i64::from(u32::MAX)) as u32)
            .unwrap_or(0)
    }
}
