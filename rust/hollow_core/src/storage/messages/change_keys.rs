//! Change keys of held channel rows (HOL-SEC-245).
//!
//! A catch-up's row digest hashes (message id, timestamp) only, so a change to a row
//! both copies hold (a deletion, an edit, a card, a file card, a reaction added or
//! removed) that one copy missed live never showed as a difference. Each row with a
//! change gets a CONVERGENT key: SHA-256 of what it holds, the same bytes on every
//! copy holding the same state whatever order the changes arrived in, dated at its
//! latest change. The asker sends a per-day digest of the keys; the responder serves
//! the rows of each day that differs.
//!
//! Keys live in a side table, so key upkeep never fires the full-text trigger on
//! `channel_messages` (any UPDATE of it re-indexes). Triggers only mark a row DIRTY;
//! only the background step ([`MessageStore::refresh_change_keys`], off the event
//! loop) computes keys. A channel with a dirty row is not READY: it sends and answers
//! no change digest, never a false "equal".

use std::collections::{BTreeMap, HashMap};

use rusqlite::{params, Connection, OptionalExtension};
use sha2::{Digest, Sha256};

use super::{ddl, in_write_tx, MessageStore, DAY_MS, UNREACTS_MAX, UNREACTS_SQL};
use crate::node::types::{GapDay, GapDigest, RowCursor};

/// Set once the startup step has marked every changed row: before it no channel is
/// ready anywhere (fail closed).
pub(crate) const CHANGE_KEYS_MARK: &str = "change_keys_v1";

/// Keyed rows an asker digests at most; past it the window narrows to the newest.
pub(crate) const CHANGE_SCAN_MAX: usize = 20_000;

/// Change rows one page serves.
pub(crate) const CHANGE_PAGE_ROWS: usize = 100;

/// Rows one background refresh batch computes.
pub(crate) const REFRESH_BATCH: usize = 1_000;
/// Messages of one reactor spelling one re-key transaction moves (N3).
pub(crate) const REKEY_CHUNK: usize = if cfg!(test) { 2 } else { 500 };

/// Domain of the key hash.
const CHG_DOMAIN: &str = "hollow-chg1|";

/// Mark the channel rows `match` selects dirty (a side row is made when missing).
fn mark(matching: &str) -> String {
    format!(
        "INSERT INTO channel_change_keys (row_id, server_id, channel_id)
           SELECT id, server_id, channel_id FROM channel_messages WHERE {matching}
           ON CONFLICT(row_id) DO UPDATE SET dirty = 1, gen = gen + 1;"
    )
}

/// The table, its indexes and the triggers that use an index `open()` already holds.
/// The table is new and empty the first time, so nothing here scans history.
pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(conn, "channel_change_keys table",
        "CREATE TABLE IF NOT EXISTS channel_change_keys (
            row_id     INTEGER PRIMARY KEY,
            server_id  TEXT NOT NULL,
            channel_id TEXT NOT NULL,
            chg_at     INTEGER,
            chg_h      INTEGER,
            dirty      INTEGER NOT NULL DEFAULT 1,
            gen        INTEGER NOT NULL DEFAULT 0
        )")?;
    ddl(conn, "idx_cck_dirty",
        "CREATE INDEX IF NOT EXISTS idx_cck_dirty ON channel_change_keys (server_id, channel_id) WHERE dirty = 1")?;
    ddl(conn, "idx_cck_at",
        "CREATE INDEX IF NOT EXISTS idx_cck_at ON channel_change_keys (server_id, channel_id, chg_at) WHERE chg_at IS NOT NULL")?;
    let triggers = [
        ("cck_react_ai", "AFTER INSERT ON message_reactions", mark("message_id = NEW.message_id")),
        ("cck_react_au", "AFTER UPDATE ON message_reactions", mark("message_id = NEW.message_id")),
        ("cck_react_ad", "AFTER DELETE ON message_reactions", mark("message_id = OLD.message_id")),
        ("cck_unreact_ai", "AFTER INSERT ON reaction_removals", mark("message_id = NEW.message_id")),
        ("cck_unreact_ad", "AFTER DELETE ON reaction_removals", mark("message_id = OLD.message_id")),
        (
            "cck_row_au",
            "AFTER UPDATE OF text, edited_at, hidden_at, link_preview_json, lp_at, file_id ON channel_messages",
            mark("id = NEW.id"),
        ),
        (
            "cck_row_ai",
            "AFTER INSERT ON channel_messages WHEN NEW.edited_at IS NOT NULL OR NEW.hidden_at IS NOT NULL
               OR NEW.link_preview_json IS NOT NULL OR NEW.file_id IS NOT NULL
               OR EXISTS (SELECT 1 FROM message_reactions WHERE message_id = NEW.message_id)
               OR EXISTS (SELECT 1 FROM reaction_removals WHERE message_id = NEW.message_id)",
            mark("id = NEW.id"),
        ),
        (
            "cck_row_ad",
            "AFTER DELETE ON channel_messages",
            "DELETE FROM channel_change_keys WHERE row_id = OLD.id;".to_string(),
        ),
    ];
    for (name, when, body) in triggers {
        ddl(conn, name, &format!("CREATE TRIGGER IF NOT EXISTS {name} {when} BEGIN {body} END"))?;
    }
    Ok(())
}

/// The file-card trigger, keyed by the row's `file_id` (what a page joins its card by),
/// and the index it reads. Built in the startup window: the index reads every row.
fn create_file_trigger(conn: &Connection) -> Result<(), String> {
    ddl(conn, "idx_channel_msgs_file",
        "CREATE INDEX IF NOT EXISTS idx_channel_msgs_file ON channel_messages (file_id) WHERE file_id IS NOT NULL")?;
    for (name, when) in [
        ("cck_file_ai", "AFTER INSERT ON files"),
        ("cck_file_au", "AFTER UPDATE OF mime_type, is_image, width, height, thumb_b64, message_id ON files"),
    ] {
        ddl(conn, name, &format!("CREATE TRIGGER IF NOT EXISTS {name} {when} BEGIN {} END", mark("file_id = NEW.file_id")))?;
    }
    Ok(())
}

/// Once per database, in the startup window: dedup removal evidence and give it its
/// unique key, drop reactions and removals no honest write could have stored (dated
/// past every limit, or a malformed emoji, HOL-SEC-246), and mark every row holding a
/// change. One transaction with its mark; a crash leaves both for the next start.
pub(crate) fn upgrade(conn: &Connection, now_ms: i64) -> Result<bool, String> {
    create_file_trigger(conn)?;
    let done = conn
        .query_row("SELECT 1 FROM app_settings WHERE key = ?1", [CHANGE_KEYS_MARK], |_| Ok(()))
        .optional()
        .map_err(|e| format!("mark: {e}"))?
        .is_some();
    if done {
        return Ok(false);
    }
    let limit = crate::node::frame_auth::stored_stamp_limit(now_ms);
    in_write_tx(conn, |conn| {
        let run = |what: &str, sql: &str| conn.execute_batch(sql).map_err(|e| format!("{what}: {e}"));
        run("dedup removals",
            "DELETE FROM reaction_removals WHERE id NOT IN (
                 SELECT MIN(id) FROM reaction_removals GROUP BY message_id, emoji, peer_id, removed_at)")?;
        run("removals key",
            "CREATE UNIQUE INDEX IF NOT EXISTS idx_removals_unique ON reaction_removals (message_id, emoji, peer_id, removed_at)")?;
        conn.execute("DELETE FROM message_reactions WHERE added_at > ?1", [limit]).map_err(|e| format!("planted adds: {e}"))?;
        conn.execute("DELETE FROM reaction_removals WHERE removed_at > ?1", [limit]).map_err(|e| format!("planted removals: {e}"))?;
        for table in ["message_reactions", "reaction_removals"] {
            let bad: Vec<i64> = {
                let mut stmt = conn.prepare(&format!("SELECT id, emoji FROM {table}")).map_err(|e| format!("emojis: {e}"))?;
                let rows = stmt
                    .query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                    .map_err(|e| format!("emojis: {e}"))?;
                rows.flatten().filter(|(_, e)| !crate::node::emotes::valid_reaction_emoji(e)).map(|(id, _)| id).collect()
            };
            for id in bad {
                conn.execute(&format!("DELETE FROM {table} WHERE id = ?1"), [id]).map_err(|e| format!("bad emoji: {e}"))?;
            }
        }
        run("mark changed rows", &mark(
            "edited_at IS NOT NULL OR hidden_at IS NOT NULL OR link_preview_json IS NOT NULL OR file_id IS NOT NULL
               OR message_id IN (SELECT message_id FROM message_reactions)
               OR message_id IN (SELECT message_id FROM reaction_removals)",
        ))?;
        conn.execute("INSERT INTO app_settings (key, value) VALUES (?1, '1')", [CHANGE_KEYS_MARK]).map_err(|e| format!("mark: {e}"))?;
        Ok(())
    })?;
    Ok(true)
}

/// Drop every change-key trigger: a rebuild of `channel_messages` (which keeps row ids)
/// renames a table their bodies name. [`create`] and [`upgrade`] put them back.
pub(super) fn drop_triggers(conn: &Connection) -> Result<(), String> {
    let names: Vec<String> = {
        let mut stmt = conn
            .prepare("SELECT name FROM sqlite_master WHERE type = 'trigger' AND name LIKE 'cck\\_%' ESCAPE '\\'")
            .map_err(|e| format!("change-key triggers: {e}"))?;
        stmt.query_map([], |r| r.get(0)).map_err(|e| format!("change-key triggers: {e}"))?.flatten().collect()
    };
    for name in names {
        conn.execute_batch(&format!("DROP TRIGGER IF EXISTS {name}")).map_err(|e| format!("drop {name}: {e}"))?;
    }
    Ok(())
}

/// A database holding no channel row, reaction or removal yet (a fresh install, whose
/// tables did not exist in the startup window) needs no upgrade: it is done at once,
/// at no cost, so its channels are ready from the first start.
pub(super) fn upgrade_if_empty(conn: &Connection) -> Result<(), String> {
    let empty = |table: &str| {
        conn.query_row(&format!("SELECT NOT EXISTS (SELECT 1 FROM {table})"), [], |r| r.get::<_, bool>(0)).unwrap_or(false)
    };
    let marked = conn
        .query_row("SELECT 1 FROM app_settings WHERE key = ?1", [CHANGE_KEYS_MARK], |_| Ok(()))
        .optional()
        .map_err(|e| format!("mark: {e}"))?
        .is_some();
    if !marked && ["channel_messages", "message_reactions", "reaction_removals"].into_iter().all(empty) {
        upgrade(conn, crate::node::frame_auth::now_ms())?;
    }
    Ok(())
}

/// What a row holds that its change key covers.
pub(super) struct RowState {
    pub(super) mid: String,
    pub(super) ts: i64,
    pub(super) text: String,
    pub(super) edited_at: Option<i64>,
    pub(super) hidden_at: Option<i64>,
    pub(super) card: Option<String>,
    pub(super) lp_at: Option<i64>,
    pub(super) file: Option<String>,
}

/// The key of one row: `None` = no change held (it is in no digest).
pub(super) fn row_key(state: &RowState, adds: &[(String, String, i64)], removals: &[(String, String, i64)], limit: i64) -> Option<(i64, i64)> {
    let under = |t: Option<i64>| t.filter(|t| *t <= limit);
    let mut events: Vec<(&str, &str, char, i64)> = adds
        .iter()
        .map(|(e, p, t)| (e.as_str(), p.as_str(), 'a', *t))
        .chain(removals.iter().map(|(e, p, t)| (e.as_str(), p.as_str(), 'r', *t)))
        .collect();
    events.sort_unstable();
    let changed = state.edited_at.is_some() || state.hidden_at.is_some() || state.card.is_some() || state.file.is_some() || !events.is_empty();
    if !changed {
        return None;
    }
    let mut h = Sha256::new();
    h.update(CHG_DOMAIN);
    h.update(&state.mid);
    h.update("|E:");
    if let Some(at) = state.edited_at {
        h.update(format!("{at}:{}", hex::encode(Sha256::digest(state.text.as_bytes()))));
    }
    h.update(if state.hidden_at.is_some() { "|D:1" } else { "|D:0" });
    h.update("|C:");
    h.update(state.card.as_deref().unwrap_or(""));
    h.update("|F:");
    h.update(state.file.as_deref().unwrap_or(""));
    h.update("|R:");
    for (i, (e, p, kind, t)) in events.iter().enumerate() {
        if i > 0 {
            h.update("\u{1e}");
        }
        h.update(format!("{e}\u{1f}{p}\u{1f}{kind}\u{1f}{t}"));
    }
    let digest = h.finalize();
    let key = i64::from_le_bytes(digest[..8].try_into().unwrap_or([0; 8]));
    let at = [Some(state.ts), under(state.edited_at), under(state.hidden_at), under(state.lp_at)]
        .into_iter()
        .flatten()
        .chain(events.iter().map(|e| e.3).filter(|t| *t <= limit))
        .max()
        .unwrap_or(state.ts);
    Some((at, key))
}

/// A UTC day's digest of `(chg_at, chg_h)` pairs.
pub(super) fn fold(rows: impl Iterator<Item = (i64, i64)>, from: i64, until: i64) -> GapDigest {
    let mut days: BTreeMap<i64, (u32, u64)> = BTreeMap::new();
    for (at, h) in rows {
        let day = days.entry(at.div_euclid(DAY_MS)).or_default();
        day.0 = day.0.saturating_add(1);
        day.1 ^= h as u64;
    }
    GapDigest { rows_from: None, from, until, days: days.into_iter().map(|(d, (n, h))| GapDay { d, n, h }).collect() }
}

/// The days where `ours` differs from `theirs`, as a sorted list. A day only they hold
/// is left out: we have nothing to serve for it.
pub(crate) fn differing(ours: &GapDigest, theirs: &GapDigest) -> Vec<i64> {
    let known: HashMap<i64, (u32, u64)> = theirs.days.iter().map(|d| (d.d, (d.n, d.h))).collect();
    ours.days.iter().filter(|o| known.get(&o.d) != Some(&(o.n, o.h))).map(|o| o.d).collect()
}

/// A page of change rows and whether rows of the differing days remain past it.
pub(crate) struct ChangeRows {
    pub rows: Vec<super::StoredChannelMessage>,
    pub cut: bool,
}

impl MessageStore {
    /// N3: reactions and removals an older build stored under a reactor's DEVICE id move
    /// to its master (`master_of`, the warmed resolver), so two honest copies key the same
    /// state alike: a device spelling on one copy and the master on the other never
    /// converged (each kept its own row, the cap counted two reactors). An add under both
    /// spellings keeps the newer, a removal floors adds dated no later, three latest win.
    /// A spelling the resolver does not place stays, for a later start. Returns the
    /// spellings moved.
    pub fn rekey_reactors(&self, master_of: &dyn Fn(&str) -> String) -> Result<usize, String> {
        self.rekey_reactors_with(master_of, &mut || {})
    }

    /// [`Self::rekey_reactors`], `between` run after each transaction (a test hook). The
    /// node writes on while this runs, so a transaction holds the write lock for at most
    /// [`REKEY_CHUNK`] messages of one spelling, each statement reached by message id.
    pub(crate) fn rekey_reactors_with(&self, master_of: &dyn Fn(&str) -> String, between: &mut dyn FnMut()) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("Failed to read the reactors: {e}");
        // Read outside any write transaction: one pass over both tables.
        let pairs: Vec<(String, String)> = {
            let mut stmt = self
                .conn
                .prepare("SELECT peer_id, message_id FROM message_reactions UNION SELECT peer_id, message_id FROM reaction_removals")
                .map_err(err)?;
            let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?))).map_err(err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(err)?
        };
        let mut moves: BTreeMap<(String, String), Vec<String>> = BTreeMap::new();
        for (p, mid) in pairs {
            let master = master_of(&p);
            if !master.is_empty() && master != p {
                moves.entry((p, master)).or_default().push(mid);
            }
        }
        const STEPS: [&str; 7] = [
            "DELETE FROM message_reactions WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?1
                 AND EXISTS (SELECT 1 FROM message_reactions m
                 WHERE m.message_id = message_reactions.message_id AND m.emoji = message_reactions.emoji
                   AND m.peer_id = ?2 AND m.added_at >= message_reactions.added_at)",
            "DELETE FROM message_reactions WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?2
                 AND EXISTS (SELECT 1 FROM message_reactions d
                 WHERE d.message_id = message_reactions.message_id AND d.emoji = message_reactions.emoji AND d.peer_id = ?1)",
            "UPDATE message_reactions SET peer_id = ?2 WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?1",
            "DELETE FROM reaction_removals WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?1
                 AND EXISTS (SELECT 1 FROM reaction_removals r
                 WHERE r.message_id = reaction_removals.message_id AND r.emoji = reaction_removals.emoji
                   AND r.peer_id = ?2 AND r.removed_at = reaction_removals.removed_at)",
            "UPDATE reaction_removals SET peer_id = ?2 WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?1",
            "DELETE FROM message_reactions WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?2
                 AND EXISTS (SELECT 1 FROM reaction_removals r
                 WHERE r.message_id = message_reactions.message_id AND r.emoji = message_reactions.emoji
                   AND r.peer_id = ?2 AND r.removed_at >= message_reactions.added_at)",
            "DELETE FROM message_reactions WHERE id IN (SELECT id FROM (SELECT id, ROW_NUMBER() OVER (
                 PARTITION BY message_id ORDER BY added_at DESC, emoji DESC) AS rank
                 FROM message_reactions WHERE message_id IN (SELECT mid FROM temp.rekey_mids) AND peer_id = ?2) WHERE rank > ?3)",
        ];
        self.conn
            .execute_batch("CREATE TEMP TABLE IF NOT EXISTS rekey_mids (mid TEXT PRIMARY KEY)")
            .map_err(|e| format!("Failed to re-key reactors: {e}"))?;
        for ((dev, master), mut mids) in moves.iter().map(|(k, v)| (k, v.clone())) {
            mids.sort();
            mids.dedup();
            for chunk in mids.chunks(REKEY_CHUNK) {
                in_write_tx(&self.conn, |conn| {
                    conn.execute_batch("DELETE FROM temp.rekey_mids").map_err(|e| e.to_string())?;
                    let mut put = conn.prepare_cached("INSERT OR IGNORE INTO temp.rekey_mids (mid) VALUES (?1)").map_err(|e| e.to_string())?;
                    for mid in chunk {
                        put.execute([mid]).map_err(|e| e.to_string())?;
                    }
                    for (i, sql) in STEPS.iter().enumerate() {
                        let args: &[&dyn rusqlite::ToSql] = if i == 6 { &[dev, master, &(super::REACTIONS_PER_REACTOR as i64)] } else { &[dev, master] };
                        conn.execute(sql, args).map_err(|e| format!("re-key: {e}"))?;
                    }
                    Ok(())
                })
                .map_err(|e| format!("Failed to re-key reactors: {e}"))?;
                between();
            }
        }
        Ok(moves.len())
    }

    /// Whether channel `sid/cid` may send or answer a change digest: the startup step
    /// ran and no row of it waits for its key. One probe of a partial index.
    pub(crate) fn change_keys_ready(&self, sid: &str, cid: &str) -> bool {
        let marked = self
            .conn
            .query_row("SELECT 1 FROM app_settings WHERE key = ?1", [CHANGE_KEYS_MARK], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some();
        marked
            && !self
                .conn
                .query_row(
                    "SELECT EXISTS(SELECT 1 FROM channel_change_keys WHERE server_id = ?1 AND channel_id = ?2 AND dirty = 1)",
                    params![sid, cid],
                    |r| r.get::<_, bool>(0),
                )
                .unwrap_or(true)
    }

    /// Compute up to `max_rows` dirty keys, channel `first` (when named) before the
    /// rest. Writes the side table only. Returns how many it computed. Called only by
    /// the background step (and tests): it hashes, so never on the event loop.
    pub(crate) fn refresh_change_keys(&self, max_rows: usize, first: Option<(&str, &str)>) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("refresh_change_keys: {e}");
        let limit = crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms());
        let mut ids: Vec<i64> = Vec::new();
        if let Some((sid, cid)) = first {
            let mut stmt = self
                .conn
                .prepare_cached("SELECT row_id FROM channel_change_keys WHERE server_id = ?1 AND channel_id = ?2 AND dirty = 1 LIMIT ?3")
                .map_err(err)?;
            ids.extend(stmt.query_map(params![sid, cid, max_rows as i64], |r| r.get::<_, i64>(0)).map_err(err)?.flatten());
        }
        if ids.len() < max_rows {
            let mut stmt = self.conn.prepare_cached("SELECT row_id FROM channel_change_keys WHERE dirty = 1 LIMIT ?1").map_err(err)?;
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
        self.refresh_rows(&ids, limit, &mut |_| {})
    }

    /// Compute and write the keys of `ids`. Each row's generation is read before its
    /// state and the write lands only while it is unchanged: a change committed by
    /// another connection in between leaves the row dirty for the next batch, never
    /// clean with the key from before it (review B2). `between` runs after each read
    /// (a test hook). Returns how many rows were written clean.
    fn refresh_rows(&self, ids: &[i64], limit: i64, between: &mut dyn FnMut(i64)) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("refresh_change_keys: {e}");
        let mut done = 0;
        for &id in ids {
            let Some(generation) = self
                .conn
                .query_row("SELECT gen FROM channel_change_keys WHERE row_id = ?1", [id], |r| r.get::<_, i64>(0))
                .optional()
                .map_err(err)?
            else {
                continue;
            };
            // A row whose key cannot be read is written keyless (in no digest), never left
            // dirty: it would come first in every batch and keep each row behind it unready.
            let key = self.compute_key(id, limit).unwrap_or_else(|e| {
                crate::hollow_log!("[HOLLOW-SYNC] Row {id} has no change key: {e}");
                None
            });
            between(id);
            done += self
                .conn
                .execute(
                    "UPDATE channel_change_keys SET chg_at = ?2, chg_h = ?3, dirty = 0 WHERE row_id = ?1 AND gen = ?4",
                    params![id, key.map(|k| k.0), key.map(|k| k.1), generation],
                )
                .map_err(err)?;
        }
        Ok(done)
    }

    fn compute_key(&self, row_id: i64, limit: i64) -> Result<Option<(i64, i64)>, String> {
        let err = |e: rusqlite::Error| format!("change key of {row_id}: {e}");
        let state = self
            .conn
            .query_row(
                "SELECT message_id, timestamp, text, edited_at, hidden_at, link_preview_json, lp_at, file_id
                 FROM channel_messages WHERE id = ?1",
                [row_id],
                |r| {
                    Ok((
                        r.get::<_, Option<String>>(0)?,
                        r.get::<_, i64>(1)?,
                        r.get::<_, String>(2)?,
                        r.get::<_, Option<i64>>(3)?,
                        r.get::<_, Option<i64>>(4)?,
                        r.get::<_, Option<String>>(5)?,
                        r.get::<_, Option<i64>>(6)?,
                        r.get::<_, Option<String>>(7)?,
                    ))
                },
            )
            .optional()
            .map_err(err)?;
        let Some((Some(mid), ts, text, edited_at, hidden_at, card_json, lp_at, file_id)) = state else {
            return Ok(None);
        };
        let card = card_json
            .and_then(|j| serde_json::from_str::<crate::node::LinkPreviewRef>(&j).ok())
            .map(|lp| crate::node::crypto_handler::link_preview_digest(&lp));
        let file = match file_id {
            Some(fid) => self
                .conn
                .query_row(
                    "SELECT mime_type, is_image, width, height, thumb_b64 FROM files WHERE file_id = ?1",
                    [&fid],
                    |r| Ok((r.get::<_, String>(0)?, r.get::<_, bool>(1)?, r.get::<_, Option<u32>>(2)?, r.get::<_, Option<u32>>(3)?, r.get::<_, Option<String>>(4)?)),
                )
                .optional()
                .map_err(err)?
                .map(|(mime, img, w, h, thumb)| crate::node::post_proof::file_meta_digest(&fid, &mime, img, w, h, thumb.as_deref())),
            None => None,
        };
        let adds: Vec<(String, String, i64)> = {
            let mut stmt = self.conn.prepare_cached("SELECT emoji, peer_id, added_at FROM message_reactions WHERE message_id = ?1").map_err(err)?;
            let rows = stmt.query_map([&mid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let removals: Vec<(String, String, i64)> = {
            let mut stmt = self.conn.prepare_cached(UNREACTS_SQL).map_err(err)?;
            let rows = stmt.query_map(params![&mid, UNREACTS_MAX as i64], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).map_err(err)?;
            rows.collect::<Result<_, _>>().map_err(err)?
        };
        let state = RowState { mid, ts, text, edited_at, hidden_at, card, lp_at, file };
        Ok(row_key(&state, &adds, &removals, limit))
    }

    /// Each held channel row of `mids`, keyed by id: its change key as of now (computed,
    /// never written) and its sender. Equal before and after a landing = it applied
    /// nothing to those rows.
    #[allow(clippy::type_complexity)]
    pub(crate) fn change_snapshot(&self, mids: &[&str], limit: i64) -> Result<HashMap<String, (Option<(i64, i64)>, String)>, String> {
        let mut out = HashMap::new();
        let mut stmt = self
            .conn
            .prepare_cached("SELECT id, sender_id FROM channel_messages WHERE message_id = ?1")
            .map_err(|e| format!("change_snapshot: {e}"))?;
        for mid in mids {
            let row = stmt
                .query_row([mid], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))
                .optional()
                .map_err(|e| format!("change_snapshot: {e}"))?;
            if let Some((id, sender)) = row {
                out.insert((*mid).to_string(), (self.compute_key(id, limit)?, sender));
            }
        }
        Ok(out)
    }

    /// The change digest of channel `sid/cid` over `[from, until)` of each row's latest
    /// change, for rows dated at or after `rows_from`. `None` past `cap` keyed rows.
    /// Reads keys only: the caller checked [`Self::change_keys_ready`].
    pub(crate) fn channel_change_digest(&self, sid: &str, cid: &str, rows_from: Option<i64>, from: i64, until: i64, cap: usize) -> Result<Option<GapDigest>, String> {
        let err = |e: rusqlite::Error| format!("channel_change_digest: {e}");
        let mut stmt = self
            .conn
            .prepare_cached(&format!(
                // The row predicate is `SERVED_CHANNEL_ROW` on the joined row.
                "SELECT k.chg_at, k.chg_h FROM channel_change_keys k JOIN channel_messages m ON m.id = k.row_id
                 WHERE k.server_id = ?1 AND k.channel_id = ?2 AND k.chg_at >= ?3 AND k.chg_at < ?4 AND k.chg_h IS NOT NULL
                   AND m.timestamp >= ?5 AND m.message_id IS NOT NULL AND m.message_id <> ''
                 LIMIT ?6"
            ))
            .map_err(err)?;
        let rows: Vec<(i64, i64)> = stmt
            .query_map(params![sid, cid, from, until, rows_from.unwrap_or(i64::MIN), cap as i64 + 1], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(err)?
            .collect::<Result<_, _>>()
            .map_err(err)?;
        if rows.len() > cap {
            return Ok(None);
        }
        Ok(Some(fold(rows.into_iter(), from, until)))
    }

    /// The asker's change digest: from a UTC day 30 days back (or later, when more than
    /// [`CHANGE_SCAN_MAX`] keyed rows lie in the window, the chg_at of the newest that
    /// many) to `until`. Both ends filter by the same `from`, so a narrowed window is
    /// still compared whole.
    pub(crate) fn channel_change_ask(&self, sid: &str, cid: &str, rows_from: Option<i64>, until: i64) -> Result<Option<GapDigest>, String> {
        let from = (until - super::SYNC_GAP_WINDOW_MS).div_euclid(DAY_MS) * DAY_MS;
        let from = match self.channel_change_digest(sid, cid, rows_from, from, until, CHANGE_SCAN_MAX)? {
            Some(d) => return Ok(Some(d)),
            None => self
                .conn
                .query_row(
                    "SELECT k.chg_at FROM channel_change_keys k JOIN channel_messages m ON m.id = k.row_id
                     WHERE k.server_id = ?1 AND k.channel_id = ?2 AND k.chg_at >= ?3 AND k.chg_at < ?4 AND k.chg_h IS NOT NULL
                       AND m.timestamp >= ?5
                     ORDER BY k.chg_at DESC LIMIT 1 OFFSET ?6",
                    params![sid, cid, from, until, rows_from.unwrap_or(i64::MIN), CHANGE_SCAN_MAX as i64 - 1],
                    |r| r.get::<_, i64>(0),
                )
                .map_err(|e| format!("channel_change_ask: {e}"))?
                .saturating_add(1),
        };
        self.channel_change_digest(sid, cid, rows_from, from, until, CHANGE_SCAN_MAX)
    }

    /// The rows whose latest change falls on one of `days`, in `[from, until)`, dated at
    /// or after `rows_from`, strictly after `after` in (timestamp, message id) order,
    /// oldest first; `cut` = more remain past `limit`.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn channel_change_rows(
        &self,
        sid: &str,
        cid: &str,
        days: &[i64],
        (from, until): (i64, i64),
        rows_from: i64,
        after: Option<&RowCursor>,
        limit: usize,
    ) -> Result<ChangeRows, String> {
        if days.is_empty() {
            return Ok(ChangeRows { rows: Vec::new(), cut: false });
        }
        let list = days.iter().map(i64::to_string).collect::<Vec<_>>().join(",");
        let cols = super::CHANNEL_MSG_COLS.split(", ").map(|c| format!("m.{c}")).collect::<Vec<_>>().join(", ");
        let (after_ts, after_mid) = after.map_or((i64::MIN, ""), |c| (c.ts, c.mid.as_str()));
        let mut stmt = self
            .conn
            .prepare(&format!(
                "SELECT {cols} FROM channel_change_keys k JOIN channel_messages m ON m.id = k.row_id
                 WHERE k.server_id = ?1 AND k.channel_id = ?2 AND k.chg_at >= ?3 AND k.chg_at < ?4 AND k.chg_h IS NOT NULL
                   AND (k.chg_at / {DAY_MS}) IN ({list})
                   AND m.timestamp >= ?5 AND m.message_id IS NOT NULL AND m.message_id <> ''
                   AND (m.timestamp, m.message_id) > (?6, ?7)
                 ORDER BY m.timestamp, m.message_id
                 LIMIT ?8"
            ))
            .map_err(|e| format!("channel_change_rows: {e}"))?;
        let mut rows = stmt
            .query_map(params![sid, cid, from, until, rows_from, after_ts, after_mid, limit as i64 + 1], super::channel_message_from_row)
            .map_err(|e| format!("channel_change_rows: {e}"))?
            .collect::<Result<Vec<_>, _>>()
            .map_err(|e| format!("channel_change_rows: {e}"))?;
        let cut = rows.len() > limit;
        rows.truncate(limit);
        Ok(ChangeRows { rows, cut })
    }

    /// TEST-ONLY: refresh every dirty row, running `between` after each row's read and
    /// before its write (where another connection's change can land).
    #[cfg(test)]
    pub(crate) fn refresh_change_keys_with(&self, between: &mut dyn FnMut(i64)) -> usize {
        let ids: Vec<i64> = {
            let mut stmt = self.conn.prepare("SELECT row_id FROM channel_change_keys WHERE dirty = 1").unwrap();
            stmt.query_map([], |r| r.get(0)).unwrap().flatten().collect()
        };
        let limit = crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms());
        self.refresh_rows(&ids, limit, between).unwrap()
    }

    /// TEST-ONLY: run the startup step and compute every key, so a store is ready.
    #[cfg(test)]
    pub(crate) fn ready_change_keys_for_test(&self) {
        upgrade(&self.conn, crate::node::frame_auth::now_ms()).unwrap();
        while self.refresh_change_keys(REFRESH_BATCH, None).unwrap() > 0 {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn state(mid: &str) -> RowState {
        RowState { mid: mid.into(), ts: 1_000, text: "x".into(), edited_at: None, hidden_at: None, card: None, lp_at: None, file: None }
    }

    /// The same events in any order give the same key and date.
    #[test]
    fn change_key_is_equal_on_two_copies_with_the_same_changes() {
        let adds = vec![("a".to_string(), "p1".to_string(), 2_000), ("b".to_string(), "p2".to_string(), 3_000)];
        let mut rev = adds.clone();
        rev.reverse();
        let removals = vec![("c".to_string(), "p1".to_string(), 4_000)];
        assert_eq!(row_key(&state("m"), &adds, &removals, i64::MAX), row_key(&state("m"), &rev, &removals, i64::MAX));
    }

    /// Each kind of change moves the key.
    #[test]
    fn change_key_differs_for_each_kind() {
        let base = row_key(&RowState { edited_at: Some(1), ..state("m") }, &[], &[], i64::MAX).unwrap().1;
        let mut keys = vec![base];
        keys.push(row_key(&RowState { edited_at: Some(2), ..state("m") }, &[], &[], i64::MAX).unwrap().1);
        keys.push(row_key(&RowState { edited_at: Some(1), hidden_at: Some(5), ..state("m") }, &[], &[], i64::MAX).unwrap().1);
        keys.push(row_key(&RowState { edited_at: Some(1), card: Some("c".into()), ..state("m") }, &[], &[], i64::MAX).unwrap().1);
        keys.push(row_key(&RowState { edited_at: Some(1), file: Some("f".into()), ..state("m") }, &[], &[], i64::MAX).unwrap().1);
        let add = vec![("a".to_string(), "p".to_string(), 7)];
        keys.push(row_key(&RowState { edited_at: Some(1), ..state("m") }, &add, &[], i64::MAX).unwrap().1);
        keys.push(row_key(&RowState { edited_at: Some(1), ..state("m") }, &[], &add, i64::MAX).unwrap().1);
        let mut unique = keys.clone();
        unique.sort_unstable();
        unique.dedup();
        assert_eq!(unique.len(), keys.len(), "two kinds of change share a key: {keys:?}");
    }

    /// The date is the latest judged change, never one past the limit.
    #[test]
    fn change_key_dates_a_row_at_its_latest_judged_change() {
        let s = RowState { edited_at: Some(5_000), hidden_at: Some(4_000), lp_at: Some(6_000), ..state("m") };
        let adds = vec![("a".to_string(), "p".to_string(), 7_000), ("b".to_string(), "p".to_string(), 99_000)];
        assert_eq!(row_key(&s, &adds, &[], 50_000).unwrap().0, 7_000);
    }

    #[test]
    fn a_row_with_no_change_has_no_key() {
        assert_eq!(row_key(&state("m"), &[], &[], i64::MAX), None);
    }
}
