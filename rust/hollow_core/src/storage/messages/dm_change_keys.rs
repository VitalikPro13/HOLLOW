//! Change keys of held DM rows (HOL-SEC-247), the DM twin of `change_keys.rs`.
//!
//! A DM catch-up re-served only rows its responder sent, newer than a point near the
//! asker's newest, so a change to a row both copies hold (a deletion, an edit, a card, a
//! file card, a reaction added or removed by either person) that one copy missed live
//! never came back. Each changed DM row gets the same convergent key a channel row gets,
//! over only what the two people of its conversation did (the PARTY filter: reactions and
//! removals by the conversation's master or ours, per party its newest removals), so both
//! people's copies and their siblings' key a row alike. The asker sends a per-day digest;
//! the responder serves the rows of each day that differs, in both directions.
//!
//! Keys live in a side table, kept dirty by triggers that never write `messages` (any
//! UPDATE of it re-indexes `messages_fts`); only the background step computes keys. A
//! conversation with a dirty row is not READY and sends or answers no change digest.
//! A row whose message id a channel post holds is never keyed (HOL-SEC-252).

use std::collections::HashMap;

use rusqlite::{params, Connection, OptionalExtension};

use super::change_keys::{fold, row_key, RowState};
use super::{ddl, MessageStore, StoredMessage, DAY_MS, DM_MSG_COLS};
use crate::node::types::{GapDay, GapDigest, RowCursor, SyncReactionItem};

/// Set once the startup step has marked every changed DM row: before it no conversation
/// is ready (fail closed).
pub(crate) const DM_CHANGE_KEYS_MARK: &str = "dm_change_keys_v1";

/// Removals per party a DM key hashes and a DM page carries: one person's removals never
/// push the other's out (review S1).
pub(crate) const DM_UNREACTS_PER_PARTY: usize = 32;

/// Gap rows one DM gap page serves.
pub(crate) const DM_GAP_PAGE_ROWS: usize = 200;

/// Rows the startup step marks per statement.
const UPGRADE_BATCH: i64 = 5_000;

/// A DM row that carries a message id (review N2): absent and empty ones are never keyed.
const HAS_MID: &str = "message_id IS NOT NULL AND message_id <> ''";

/// The DM rows a change of theirs reaches, of a row with a change: what the startup step
/// and the row triggers mark.
const DM_ROW_CHANGED: &str = "edited_at IS NOT NULL OR hidden_at IS NOT NULL OR link_preview_json IS NOT NULL OR file_id IS NOT NULL
     OR message_id IN (SELECT message_id FROM message_reactions)
     OR message_id IN (SELECT message_id FROM reaction_removals)";

/// Per (emoji, reactor) of DM row ?1 with no present add, its newest removal, by the two
/// parties ?3 and ?4 only, at most ?2 per party, newest first.
const DM_UNREACTS_SQL: &str = "SELECT emoji, peer_id, removed_at, signature, public_key FROM (
       SELECT r.emoji, r.peer_id, r.removed_at, r.signature, r.public_key,
              ROW_NUMBER() OVER (PARTITION BY r.peer_id ORDER BY r.removed_at DESC, r.emoji) AS rank
       FROM reaction_removals r
       WHERE r.message_id = ?1 AND r.peer_id IN (?3, ?4)
         AND NOT EXISTS (SELECT 1 FROM message_reactions a WHERE a.message_id = r.message_id AND a.emoji = r.emoji AND a.peer_id = r.peer_id)
         AND NOT EXISTS (SELECT 1 FROM reaction_removals n WHERE n.message_id = r.message_id AND n.emoji = r.emoji AND n.peer_id = r.peer_id
                           AND (n.removed_at > r.removed_at OR (n.removed_at = r.removed_at AND n.id < r.id))))
     WHERE rank <= ?2
     ORDER BY peer_id, removed_at DESC, emoji";

/// Mark the DM rows `matching` selects dirty (a side row is made when missing). Never
/// names `channel_messages`, so a rebuild of that table leaves these triggers whole.
fn mark(matching: &str) -> String {
    format!(
        "INSERT INTO dm_change_keys (row_id, peer_id)
           SELECT id, peer_id FROM messages WHERE ({matching}) AND {HAS_MID}
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1, peer_id = excluded.peer_id;"
    )
}

/// The table, its indexes and the triggers that use an index `open()` already holds.
pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(conn, "dm_change_keys table",
        "CREATE TABLE IF NOT EXISTS dm_change_keys (
            row_id  INTEGER PRIMARY KEY,
            peer_id TEXT NOT NULL,
            chg_at  INTEGER,
            chg_h   INTEGER,
            dirty   INTEGER NOT NULL DEFAULT 1,
            gen     INTEGER NOT NULL DEFAULT 0
        )")?;
    ddl(conn, "idx_dck_dirty", "CREATE INDEX IF NOT EXISTS idx_dck_dirty ON dm_change_keys (peer_id) WHERE dirty = 1")?;
    ddl(conn, "idx_dck_at", "CREATE INDEX IF NOT EXISTS idx_dck_at ON dm_change_keys (peer_id, chg_at) WHERE chg_at IS NOT NULL")?;
    let triggers = [
        ("dm_cck_react_ai", "AFTER INSERT ON message_reactions", mark("message_id = NEW.message_id")),
        ("dm_cck_react_au", "AFTER UPDATE ON message_reactions", mark("message_id = NEW.message_id")),
        ("dm_cck_react_ad", "AFTER DELETE ON message_reactions", mark("message_id = OLD.message_id")),
        ("dm_cck_unreact_ai", "AFTER INSERT ON reaction_removals", mark("message_id = NEW.message_id")),
        ("dm_cck_unreact_ad", "AFTER DELETE ON reaction_removals", mark("message_id = OLD.message_id")),
        (
            "dm_cck_row_au",
            "AFTER UPDATE OF text, edited_at, hidden_at, link_preview_json, lp_at, file_id, message_id, peer_id ON messages",
            mark("id = NEW.id"),
        ),
        (
            "dm_cck_row_ai",
            "AFTER INSERT ON messages WHEN NEW.edited_at IS NOT NULL OR NEW.hidden_at IS NOT NULL
               OR NEW.link_preview_json IS NOT NULL OR NEW.file_id IS NOT NULL
               OR EXISTS (SELECT 1 FROM message_reactions WHERE message_id = NEW.message_id)
               OR EXISTS (SELECT 1 FROM reaction_removals WHERE message_id = NEW.message_id)",
            mark("id = NEW.id"),
        ),
        ("dm_cck_row_ad", "AFTER DELETE ON messages", "DELETE FROM dm_change_keys WHERE row_id = OLD.id;".to_string()),
    ];
    for (name, when, body) in triggers {
        ddl(conn, name, &format!("CREATE TRIGGER IF NOT EXISTS {name} {when} BEGIN {body} END"))?;
    }
    Ok(())
}

/// The file-card triggers, keyed by the row's `file_id`, and the index they read. Built
/// in the startup window: the index reads every DM row.
fn create_file_trigger(conn: &Connection) -> Result<(), String> {
    ddl(conn, "idx_dm_msgs_file", "CREATE INDEX IF NOT EXISTS idx_dm_msgs_file ON messages (file_id) WHERE file_id IS NOT NULL")?;
    for (name, when) in [
        ("dm_cck_file_ai", "AFTER INSERT ON files"),
        ("dm_cck_file_au", "AFTER UPDATE OF mime_type, is_image, width, height, thumb_b64, message_id, context_type, context_id ON files"),
    ] {
        ddl(conn, name, &format!("CREATE TRIGGER IF NOT EXISTS {name} {when} BEGIN {} END", mark("file_id = NEW.file_id")))?;
    }
    Ok(())
}

fn marked(conn: &Connection) -> Result<bool, String> {
    conn.query_row("SELECT 1 FROM app_settings WHERE key = ?1", [DM_CHANGE_KEYS_MARK], |_| Ok(()))
        .optional()
        .map(|m| m.is_some())
        .map_err(|e| format!("dm mark: {e}"))
}

/// Once per database, in the startup window (after the channel step): mark every DM row
/// holding a change, in batches (each idempotent), then set the mark. A crash before the
/// mark leaves it for the next start; nothing is ready until then.
pub(crate) fn upgrade(conn: &Connection) -> Result<bool, String> {
    create_file_trigger(conn)?;
    if marked(conn)? {
        return Ok(false);
    }
    let top: i64 = conn
        .query_row("SELECT COALESCE(MAX(id), 0) FROM messages", [], |r| r.get(0))
        .map_err(|e| format!("dm upgrade: {e}"))?;
    let sql = mark(&format!("id > ?1 AND id <= ?2 AND ({DM_ROW_CHANGED})"));
    let mut from = 0;
    while from < top {
        conn.execute(&sql, params![from, from + UPGRADE_BATCH]).map_err(|e| format!("dm upgrade: {e}"))?;
        from += UPGRADE_BATCH;
    }
    conn.execute("INSERT OR IGNORE INTO app_settings (key, value) VALUES (?1, '1')", [DM_CHANGE_KEYS_MARK])
        .map_err(|e| format!("dm mark: {e}"))?;
    Ok(true)
}

/// A database holding no DM row, reaction or removal yet needs no upgrade: done at once,
/// so a fresh install's conversations are ready from the first start.
pub(super) fn upgrade_if_empty(conn: &Connection) -> Result<(), String> {
    let empty = |table: &str| {
        conn.query_row(&format!("SELECT NOT EXISTS (SELECT 1 FROM {table})"), [], |r| r.get::<_, bool>(0)).unwrap_or(false)
    };
    if !marked(conn)? && ["messages", "message_reactions", "reaction_removals"].into_iter().all(empty) {
        upgrade(conn)?;
    }
    Ok(())
}

/// A page of DM rows and whether rows past it remain.
pub(crate) struct DmRows {
    pub rows: Vec<StoredMessage>,
    pub cut: bool,
}

/// A page of DM gap rows: `None` from [`MessageStore::get_dm_gap_rows`] = not compared.
pub(crate) struct DmGapRows {
    pub rows: Vec<StoredMessage>,
    pub cut: bool,
    /// Our entries for every day that differs.
    pub ours: Vec<GapDay>,
}

impl MessageStore {
    /// Whether conversation `convo` may send or answer a change digest: the startup step
    /// ran and no row of it waits for its key. One probe of a partial index.
    pub(crate) fn dm_change_keys_ready(&self, convo: &str) -> bool {
        marked(&self.conn).unwrap_or(false)
            && !self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM dm_change_keys WHERE peer_id = ?1 AND dirty = 1)",
                    [convo],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(true)
    }

    /// Whether `convo` holds a DM row with a message id: only then is a change digest
    /// sent or a compare recorded (review S3b).
    pub(crate) fn dm_has_keyed_row(&self, convo: &str) -> bool {
        self.conn
            .query_row(&format!("SELECT EXISTS(SELECT 1 FROM messages WHERE peer_id = ?1 AND {HAS_MID})"), [convo], |r| r.get(0))
            .unwrap_or(false)
    }

    /// Compute up to `max_rows` dirty DM keys, conversation `first` before the rest, the
    /// party filter naming `local_master`. Writes the side table only; called only by the
    /// background step (it hashes, so never on the event loop).
    pub(crate) fn refresh_dm_change_keys(&self, max_rows: usize, first: Option<&str>, local_master: &str) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("refresh_dm_change_keys: {e}");
        let limit = crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms());
        let mut ids: Vec<i64> = Vec::new();
        if let Some(convo) = first {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT row_id FROM dm_change_keys WHERE peer_id = ?1 AND dirty = 1 LIMIT ?2")
                .map_err(err)?;
            ids.extend(stmt.query_map(params![convo, max_rows as i64], |r| r.get::<_, i64>(0)).map_err(err)?.flatten());
        }
        if ids.len() < max_rows {
            let mut stmt = self.conn.prepare_cached("SELECT row_id FROM dm_change_keys WHERE dirty = 1 LIMIT ?1").map_err(err)?;
            let more: Vec<i64> = stmt.query_map(params![max_rows as i64], |r| r.get::<_, i64>(0)).map_err(err)?.flatten().collect();
            for id in more {
                if ids.len() >= max_rows {
                    break;
                }
                if !ids.contains(&id) {
                    ids.push(id);
                }
            }
        }
        self.refresh_dm_rows(&ids, local_master, limit, &mut |_| {})
    }

    /// Compute and write the keys of `ids`: each row's generation is read before its
    /// state and the write lands only while it is unchanged, so a change committed in
    /// between leaves the row dirty (review B2). `between` runs after each read (tests).
    fn refresh_dm_rows(&self, ids: &[i64], local_master: &str, limit: i64, between: &mut dyn FnMut(i64)) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("refresh_dm_change_keys: {e}");
        let mut done = 0;
        for &id in ids {
            let Some(generation) = self
                .conn
                .query_row("SELECT gen FROM dm_change_keys WHERE row_id = ?1", [id], |r| r.get::<_, i64>(0))
                .optional()
                .map_err(err)?
            else {
                continue;
            };
            let key = self.compute_dm_key(id, local_master, limit)?;
            between(id);
            done += self
                .conn
                .execute(
                    "UPDATE dm_change_keys SET chg_at = ?2, chg_h = ?3, dirty = 0 WHERE row_id = ?1 AND gen = ?4",
                    params![id, key.map(|k| k.0), key.map(|k| k.1), generation],
                )
                .map_err(err)?;
        }
        Ok(done)
    }

    /// The key of DM row `row_id` as of now: `None` = no change held, no message id, or an
    /// id a channel post holds (HOL-SEC-252).
    fn compute_dm_key(&self, row_id: i64, local_master: &str, limit: i64) -> Result<Option<(i64, i64)>, String> {
        let err = |e: rusqlite::Error| format!("dm change key of {row_id}: {e}");
        type Row = (Option<String>, String, i64, String, Option<i64>, Option<i64>, Option<String>, Option<i64>, Option<String>);
        let state: Option<Row> = self
            .conn
            .query_row(
                "SELECT message_id, peer_id, timestamp, text, edited_at, hidden_at, link_preview_json, lp_at, file_id
                 FROM messages WHERE id = ?1",
                [row_id],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?, r.get(6)?, r.get(7)?, r.get(8)?)),
            )
            .optional()
            .map_err(err)?;
        let Some((Some(mid), convo, ts, text, edited_at, hidden_at, card_json, lp_at, file_id)) = state else {
            return Ok(None);
        };
        if mid.is_empty() || self.channel_message_exists(&mid) {
            return Ok(None);
        }
        let card = card_json
            .and_then(|j| serde_json::from_str::<crate::node::LinkPreviewRef>(&j).ok())
            .map(|lp| crate::node::crypto_handler::link_preview_digest(&lp));
        let file = match file_id {
            Some(fid) => self
                .conn
                .query_row(
                    "SELECT mime_type, is_image, width, height, thumb_b64 FROM files
                     WHERE file_id = ?1 AND context_type = 'dm' AND context_id = ?2 AND message_id = ?3",
                    params![&fid, &convo, &mid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<u32>>(2)?, r.get::<_, Option<u32>>(3)?, r.get::<_, Option<String>>(4)?)),
                )
                .optional()
                .map_err(err)?
                .map(|(mime, img, w, h, thumb)| crate::node::post_proof::file_meta_digest(&fid, &mime, img, w, h, thumb.as_deref())),
            None => None,
        };
        let adds: Vec<(String, String, i64)> = {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT emoji, peer_id, added_at FROM message_reactions WHERE message_id = ?1 AND peer_id IN (?2, ?3)")
                .map_err(err)?;
            let rows = stmt.query_map(params![&mid, &convo, local_master], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let removals: Vec<(String, String, i64)> = {
            let mut stmt = self.conn.prepare_cached(DM_UNREACTS_SQL).map_err(err)?;
            let rows = stmt
                .query_map(params![&mid, DM_UNREACTS_PER_PARTY as i64, &convo, local_master], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
                .map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let state = RowState { mid, ts, text, edited_at, hidden_at, card, lp_at, file };
        Ok(row_key(&state, &adds, &removals, limit))
    }

    /// Each held DM row of `mids`: its change key as of now (computed, never written).
    /// Equal before and after a landing = it applied nothing to those rows.
    pub(crate) fn dm_change_snapshot(&self, mids: &[&str], local_master: &str, limit: i64) -> Result<HashMap<String, Option<(i64, i64)>>, String> {
        let mut out = HashMap::new();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id FROM messages WHERE message_id = ?1")
            .map_err(|e| format!("dm_change_snapshot: {e}"))?;
        for mid in mids {
            let id = stmt.query_row([mid], |r| r.get::<_, i64>(0)).optional().map_err(|e| format!("dm_change_snapshot: {e}"))?;
            if let Some(id) = id {
                out.insert((*mid).to_string(), self.compute_dm_key(id, local_master, limit)?);
            }
        }
        Ok(out)
    }

    /// The change digest of `convo` over `[from, until)` of each row's latest change.
    /// `None` past `cap` keyed rows. Reads keys only: the caller checked readiness.
    pub(crate) fn dm_change_digest(&self, convo: &str, from: i64, until: i64, cap: usize) -> Result<Option<GapDigest>, String> {
        let err = |e: rusqlite::Error| format!("dm_change_digest: {e}");
        let mut stmt = self
            .conn
            .prepare_cached(
                "SELECT k.chg_at, k.chg_h FROM dm_change_keys k JOIN messages m ON m.id = k.row_id
                 WHERE k.peer_id = ?1 AND k.chg_at >= ?2 AND k.chg_at < ?3 AND k.chg_h IS NOT NULL
                   AND m.message_id IS NOT NULL AND m.message_id <> ''
                   AND NOT EXISTS (SELECT 1 FROM channel_messages c WHERE c.message_id = m.message_id)
                 LIMIT ?4",
            )
            .map_err(err)?;
        let rows: Vec<(i64, i64)> = stmt
            .query_map(params![convo, from, until, cap as i64 + 1], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?
            .collect::<Result<_, _>>()
            .map_err(err)?;
        if rows.len() > cap {
            return Ok(None);
        }
        Ok(Some(fold(rows.into_iter(), from, until)))
    }

    /// The asker's change digest of `convo`: from a UTC day 30 days back (or later, when
    /// more than [`super::CHANGE_SCAN_MAX`] keyed rows lie in it: the chg_at of the newest
    /// that many) to `until`.
    pub(crate) fn dm_change_ask(&self, convo: &str, until: i64) -> Result<Option<GapDigest>, String> {
        let cap = super::CHANGE_SCAN_MAX;
        let from = (until - super::SYNC_GAP_WINDOW_MS).div_euclid(DAY_MS) * DAY_MS;
        let from = match self.dm_change_digest(convo, from, until, cap)? {
            Some(d) => return Ok(Some(d)),
            None => self
                .conn
                .query_row(
                    "SELECT k.chg_at FROM dm_change_keys k JOIN messages m ON m.id = k.row_id
                     WHERE k.peer_id = ?1 AND k.chg_at >= ?2 AND k.chg_at < ?3 AND k.chg_h IS NOT NULL
                       AND m.message_id IS NOT NULL AND m.message_id <> ''
                       AND NOT EXISTS (SELECT 1 FROM channel_messages c WHERE c.message_id = m.message_id)
                     ORDER BY k.chg_at DESC LIMIT 1 OFFSET ?4",
                    params![convo, from, until, cap as i64 - 1],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| format!("dm_change_ask: {e}"))?
                .saturating_add(1),
        };
        self.dm_change_digest(convo, from, until, cap)
    }

    /// The rows of `convo`, BOTH directions, whose latest change falls on one of `days`
    /// in `[from, until)`, strictly after `after` in (timestamp, message id) order, oldest
    /// first; `cut` = more remain past `limit`.
    pub(crate) fn dm_change_rows(&self, convo: &str, days: &[i64], (from, until): (i64, i64), after: Option<&RowCursor>, limit: usize) -> Result<DmRows, String> {
        if days.is_empty() {
            return Ok(DmRows { rows: Vec::new(), cut: false });
        }
        let list = days.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let cols = DM_MSG_COLS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", ");
        let (after_ts, after_mid) = after.map_or((i64::MIN, ""), |c| (c.ts, c.mid.as_str()));
        let rows = self.query_dm_messages(
            &format!(
                "SELECT {cols} FROM dm_change_keys k JOIN messages m ON m.id = k.row_id
                 WHERE k.peer_id = ?1 AND k.chg_at >= ?2 AND k.chg_at < ?3 AND k.chg_h IS NOT NULL
                   AND (k.chg_at / {DAY_MS}) IN ({list})
                   AND m.message_id IS NOT NULL AND m.message_id <> ''
                   AND NOT EXISTS (SELECT 1 FROM channel_messages c WHERE c.message_id = m.message_id)
                   AND (m.timestamp, m.message_id) > (?4, ?5)
                 ORDER BY m.timestamp, m.message_id
                 LIMIT ?6"
            ),
            &[&convo, &from, &until, &after_ts, &after_mid, &(limit as i64 + 1)],
            "dm_change_rows",
        )?;
        Ok(cut_rows(rows, limit))
    }

    /// The DM rows a requester lacks on the days its gap digest differs from ours, past
    /// `after` in (timestamp, message id) order (review L1: a busy day pages forward),
    /// oldest first. `None` = not compared (a span we never honour); `mine_only` keeps the
    /// one-directional friend contract.
    pub(crate) fn get_dm_gap_rows(&self, convo: &str, theirs: &GapDigest, mine_only: bool, after: Option<&RowCursor>, limit: usize) -> Result<Option<DmGapRows>, String> {
        if !super::gap_span_ok(theirs) {
            return Ok(None);
        }
        let ours = self.dm_gap_digest(convo, theirs.from, theirs.until)?;
        let days = super::change_keys::differing(&ours, theirs);
        let entries: Vec<GapDay> = ours.days.iter().filter(|d| days.contains(&d.d)).copied().collect();
        if days.is_empty() {
            return Ok(Some(DmGapRows { rows: Vec::new(), cut: false, ours: entries }));
        }
        let list = days.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let mine = if mine_only { " AND is_mine = 1" } else { "" };
        let (after_ts, after_mid) = after.map_or((i64::MIN, ""), |c| (c.ts, c.mid.as_str()));
        // Hidden rows are included, as in every sibling query: evidence must sync.
        let rows = self.query_dm_messages(
            &format!(
                "SELECT {DM_MSG_COLS} FROM messages
                 WHERE peer_id = ?1 AND timestamp >= ?2 AND timestamp < ?3 AND {HAS_MID}{mine}
                   AND (timestamp / {DAY_MS}) IN ({list})
                   AND (timestamp, message_id) > (?4, ?5)
                 ORDER BY timestamp, message_id
                 LIMIT ?6"
            ),
            &[&convo, &theirs.from, &theirs.until, &after_ts, &after_mid, &(limit as i64 + 1)],
            "dm_gap_rows",
        )?;
        let DmRows { rows, cut } = cut_rows(rows, limit);
        Ok(Some(DmGapRows { rows, cut, ours: entries }))
    }

    /// Per DM row `(mid, convo)`, the removals its page carries: by the two parties only,
    /// per party its newest [`DM_UNREACTS_PER_PARTY`] with no present add.
    pub(crate) fn load_dm_unreacts_for_sync(&self, rows: &[(&str, &str)], local_master: &str) -> Result<HashMap<String, Vec<SyncReactionItem>>, String> {
        let err = |e: rusqlite::Error| format!("dm unreacts: {e}");
        let mut out = HashMap::new();
        let mut stmt = self.conn.prepare_cached(DM_UNREACTS_SQL).map_err(err)?;
        for (mid, convo) in rows {
            let items: Vec<SyncReactionItem> = stmt
                .query_map(params![mid, DM_UNREACTS_PER_PARTY as i64, convo, local_master], |r| {
                    Ok(SyncReactionItem { e: r.get(0)?, p: r.get(1)?, ts: r.get(2)?, sig: r.get(3)?, pk: r.get(4)?, dev: None })
                })
                .map_err(err)?
                .collect::<Result<_, _>>()
                .map_err(err)?;
            if !items.is_empty() {
                out.insert((*mid).to_string(), items);
            }
        }
        Ok(out)
    }

    /// TEST-ONLY: refresh every dirty DM row, running `between` after each row's read.
    #[cfg(test)]
    pub(crate) fn refresh_dm_change_keys_with(&self, local_master: &str, between: &mut dyn FnMut(i64)) -> usize {
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare("SELECT row_id FROM dm_change_keys WHERE dirty = 1").unwrap();
            stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
        };
        let limit = crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms());
        self.refresh_dm_rows(&ids, local_master, limit, between).unwrap()
    }

    /// TEST-ONLY: run the startup step and compute every DM key, so a store is ready.
    #[cfg(test)]
    pub(crate) fn ready_dm_change_keys_for_test(&self, local_master: &str) {
        upgrade(&self.conn).unwrap();
        while self.refresh_dm_change_keys(super::REFRESH_BATCH, None, local_master).unwrap() > 0 {}
    }
}

fn cut_rows(mut rows: Vec<StoredMessage>, limit: usize) -> DmRows {
    let cut = rows.len() > limit;
    rows.truncate(limit);
    DmRows { rows, cut }
}
