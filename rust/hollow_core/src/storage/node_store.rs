//! Rows of storage node offers and own node settings (design V2 C). Every write here
//! sits behind a gate in `node::node_offer`; this file only keeps what passed.

use rusqlite::{params, OptionalExtension};

use super::{ddl, MessageStore};
use crate::node::node_offer::{
    NodeChoiceStmt, NodeOfferStmt, ENDPOINTS_PER_SIGNER, ENDPOINT_KEEP_MS, OFFER_HISTORY_PER_FRIEND,
};

pub(super) fn create_tables(conn: &rusqlite::Connection) -> Result<(), String> {
    // Offers friends made to us, newest per owner, with our identity's answer.
    ddl(conn, "node_offers_in table",
        "CREATE TABLE IF NOT EXISTS node_offers_in (
            owner            TEXT PRIMARY KEY,
            stmt             TEXT NOT NULL DEFAULT '',
            at               INTEGER NOT NULL DEFAULT 0,
            by_dev           TEXT NOT NULL DEFAULT '',
            addr             TEXT NOT NULL DEFAULT '',
            choice_stmt      TEXT NOT NULL DEFAULT '',
            local_decline_at INTEGER NOT NULL DEFAULT 0
        )")?;
    // Offers we made, newest per friend, with the friend's answer.
    ddl(conn, "node_offers_out table",
        "CREATE TABLE IF NOT EXISTS node_offers_out (
            friend      TEXT PRIMARY KEY,
            stmt        TEXT NOT NULL DEFAULT '',
            at          INTEGER NOT NULL DEFAULT 0,
            by_dev      TEXT NOT NULL DEFAULT '',
            addr        TEXT NOT NULL DEFAULT '',
            choice_stmt TEXT NOT NULL DEFAULT ''
        )")?;
    // Addresses we once offered each friend, so an answer to one is told from a stranger's.
    ddl(conn, "node_offers_out_history table",
        "CREATE TABLE IF NOT EXISTS node_offers_out_history (
            friend TEXT NOT NULL,
            addr   TEXT NOT NULL,
            at     INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (friend, addr)
        )")?;
    // Our own node settings as signed statements: each signer's newest per kind, so a
    // device's own writes replace only its own and others stay to fall back on.
    ddl(conn, "node_own_stmts table",
        "CREATE TABLE IF NOT EXISTS node_own_stmts (
            kind   TEXT NOT NULL,
            by_dev TEXT NOT NULL,
            at     INTEGER NOT NULL,
            stmt   TEXT NOT NULL,
            PRIMARY KEY (kind, by_dev)
        )")?;
    // Nodes our identity used (design V2 A12, F4): a removal is pushed to each one used
    // within ENDPOINT_KEEP_MS, so a sibling that moved our node cannot keep the removal
    // of itself from the real one. `pushed_*` = what that node last confirmed; `tries`
    // since `tries_from` = pushes to it as an old node (capped a day).
    ddl(conn, "node_endpoints_seen table",
        "CREATE TABLE IF NOT EXISTS node_endpoints_seen (
            endpoint       TEXT NOT NULL,
            node_key       TEXT NOT NULL,
            last_used_at   INTEGER NOT NULL DEFAULT 0,
            pushed_digest  TEXT NOT NULL DEFAULT '',
            pushed_removed TEXT NOT NULL DEFAULT '',
            tries_from     INTEGER NOT NULL DEFAULT 0,
            tries          INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (endpoint, node_key)
        )")?;
    // Every signer whose setting named that node: an old node stays a target only while
    // one of them is still counted, so a removed device's own node gets nothing.
    ddl(conn, "node_endpoint_signers table",
        "CREATE TABLE IF NOT EXISTS node_endpoint_signers (
            endpoint TEXT NOT NULL,
            node_key TEXT NOT NULL,
            by_dev   TEXT NOT NULL,
            at       INTEGER NOT NULL DEFAULT 0,
            PRIMARY KEY (endpoint, node_key, by_dev)
        )")?;
    Ok(())
}

/// One node our identity used, with what it last confirmed of our roster. Debug names no
/// endpoint or key.
#[derive(Clone, Default, PartialEq, Eq)]
pub(crate) struct SeenNode {
    pub endpoint: String,
    pub key: String,
    /// Every device whose node setting named it (newest first).
    pub signers: Vec<String>,
    pub last_used_at: i64,
    pub pushed_digest: String,
    /// Sorted, comma-joined device ids the confirmed push removed.
    pub pushed_removed: String,
    pub tries_from: i64,
    pub tries: i64,
}

impl std::fmt::Debug for SeenNode {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "SeenNode(.., {} signers, tries {})", self.signers.len(), self.tries)
    }
}

/// An offer made to us, or one we made, with the answer to it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct NodeOfferRow {
    /// The other identity: the owner for an incoming row, the friend for an outgoing one.
    pub friend: String,
    pub stmt: String,
    pub at: i64,
    pub by: String,
    pub addr: String,
    pub choice_stmt: String,
    pub local_decline_at: i64,
}

impl NodeOfferRow {
    pub(crate) fn offer(&self) -> Option<NodeOfferStmt> {
        serde_json::from_str(&self.stmt).ok()
    }
    pub(crate) fn choice(&self) -> Option<NodeChoiceStmt> {
        serde_json::from_str(&self.choice_stmt).ok()
    }
    pub(crate) fn offer_json(&self) -> Option<String> {
        (!self.stmt.is_empty()).then(|| self.stmt.clone())
    }
    pub(crate) fn choice_json(&self) -> Option<String> {
        (!self.choice_stmt.is_empty()).then(|| self.choice_stmt.clone())
    }
}

fn row_in(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeOfferRow> {
    Ok(NodeOfferRow { friend: r.get(0)?, stmt: r.get(1)?, at: r.get(2)?, by: r.get(3)?, addr: r.get(4)?, choice_stmt: r.get(5)?, local_decline_at: r.get(6)? })
}

fn row_out(r: &rusqlite::Row<'_>) -> rusqlite::Result<NodeOfferRow> {
    Ok(NodeOfferRow { friend: r.get(0)?, stmt: r.get(1)?, at: r.get(2)?, by: r.get(3)?, addr: r.get(4)?, choice_stmt: r.get(5)?, local_decline_at: 0 })
}

const IN_COLS: &str = "owner, stmt, at, by_dev, addr, choice_stmt, local_decline_at";
const OUT_COLS: &str = "friend, stmt, at, by_dev, addr, choice_stmt";

impl MessageStore {
    pub(crate) fn node_in_get(&self, owner: &str) -> Option<NodeOfferRow> {
        self.conn
            .query_row(&format!("SELECT {IN_COLS} FROM node_offers_in WHERE owner = ?1"), params![owner], row_in)
            .optional()
            .ok()
            .flatten()
    }

    pub(crate) fn node_in_list(&self) -> Vec<NodeOfferRow> {
        let Ok(mut st) = self.conn.prepare(&format!("SELECT {IN_COLS} FROM node_offers_in ORDER BY owner")) else { return Vec::new() };
        st.query_map([], row_in).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    pub(crate) fn node_in_put_offer(&self, owner: &str, stmt: &str, at: i64, by: &str, addr: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO node_offers_in (owner, stmt, at, by_dev, addr) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(owner) DO UPDATE SET stmt = excluded.stmt, at = excluded.at, by_dev = excluded.by_dev, addr = excluded.addr",
                params![owner, stmt, at, by, addr],
            )
            .map(|_| ())
            .map_err(|e| format!("node offer: {e}"))
    }

    pub(crate) fn node_in_put_choice(&self, owner: &str, choice: &str, _at: i64, _by: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO node_offers_in (owner, choice_stmt) VALUES (?1, ?2)
                 ON CONFLICT(owner) DO UPDATE SET choice_stmt = excluded.choice_stmt",
                params![owner, choice],
            )
            .map(|_| ())
            .map_err(|e| format!("node choice: {e}"))
    }

    pub(crate) fn node_in_set_local_decline(&self, owner: &str, at: i64) -> Result<(), String> {
        self.conn
            .execute("UPDATE node_offers_in SET local_decline_at = ?2 WHERE owner = ?1", params![owner, at])
            .map(|_| ())
            .map_err(|e| format!("node decline: {e}"))
    }

    pub(crate) fn node_in_delete(&self, owner: &str) -> Result<(), String> {
        self.conn.execute("DELETE FROM node_offers_in WHERE owner = ?1", params![owner]).map(|_| ()).map_err(|e| format!("{e}"))
    }

    pub(crate) fn node_out_get(&self, friend: &str) -> Option<NodeOfferRow> {
        self.conn
            .query_row(&format!("SELECT {OUT_COLS} FROM node_offers_out WHERE friend = ?1"), params![friend], row_out)
            .optional()
            .ok()
            .flatten()
    }

    pub(crate) fn node_out_list(&self) -> Vec<NodeOfferRow> {
        let Ok(mut st) = self.conn.prepare(&format!("SELECT {OUT_COLS} FROM node_offers_out ORDER BY friend")) else { return Vec::new() };
        st.query_map([], row_out).map(|rows| rows.filter_map(Result::ok).collect()).unwrap_or_default()
    }

    /// A new offer to `friend`; a different address drops the friend's old answer.
    pub(crate) fn node_out_put_offer(&self, friend: &str, stmt: &str, at: i64, by: &str, addr: &str) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO node_offers_out (friend, stmt, at, by_dev, addr) VALUES (?1, ?2, ?3, ?4, ?5)
                 ON CONFLICT(friend) DO UPDATE SET stmt = excluded.stmt, at = excluded.at, by_dev = excluded.by_dev,
                    choice_stmt = CASE WHEN node_offers_out.addr = excluded.addr THEN node_offers_out.choice_stmt ELSE '' END,
                    addr = excluded.addr",
                params![friend, stmt, at, by, addr],
            )
            .map(|_| ())
            .map_err(|e| format!("node offer out: {e}"))
    }

    pub(crate) fn node_out_put_choice(&self, friend: &str, choice: &str) -> Result<(), String> {
        self.conn
            .execute("UPDATE node_offers_out SET choice_stmt = ?2 WHERE friend = ?1", params![friend, choice])
            .map(|_| ())
            .map_err(|e| format!("node choice out: {e}"))
    }

    pub(crate) fn node_out_history_add(&self, friend: &str, addr: &str, at: i64) -> Result<(), String> {
        self.conn
            .execute(
                "INSERT INTO node_offers_out_history (friend, addr, at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(friend, addr) DO UPDATE SET at = MAX(at, excluded.at)",
                params![friend, addr, at],
            )
            .map_err(|e| format!("{e}"))?;
        self.conn
            .execute(
                "DELETE FROM node_offers_out_history WHERE friend = ?1 AND addr NOT IN
                    (SELECT addr FROM node_offers_out_history WHERE friend = ?1 ORDER BY at DESC LIMIT ?2)",
                params![friend, OFFER_HISTORY_PER_FRIEND as i64],
            )
            .map(|_| ())
            .map_err(|e| format!("{e}"))
    }

    pub(crate) fn node_out_history_has(&self, friend: &str, addr: &str) -> bool {
        self.conn
            .query_row("SELECT 1 FROM node_offers_out_history WHERE friend = ?1 AND addr = ?2", params![friend, addr], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some()
    }

    pub(crate) fn node_out_delete(&self, friend: &str) -> Result<(), String> {
        self.conn.execute("DELETE FROM node_offers_out WHERE friend = ?1", params![friend]).map_err(|e| format!("{e}"))?;
        self.conn
            .execute("DELETE FROM node_offers_out_history WHERE friend = ?1", params![friend])
            .map(|_| ())
            .map_err(|e| format!("{e}"))
    }

    /// Note that `by`'s setting made (endpoint, key) our node at `at`. Signers add up,
    /// never replace one another; each keeps its newest few nodes, so no signer's flood
    /// evicts another's; signers and nodes older than [`ENDPOINT_KEEP_MS`] go, and a node
    /// no signer names any more goes with them.
    pub(crate) fn node_seen_note(&self, endpoint: &str, key: &str, by: &str, at: i64, now: i64) -> Result<(), String> {
        let e = |e: rusqlite::Error| format!("{e}");
        let cut = now.saturating_sub(ENDPOINT_KEEP_MS);
        self.conn
            .execute(
                "INSERT INTO node_endpoints_seen (endpoint, node_key, last_used_at) VALUES (?1, ?2, ?3)
                 ON CONFLICT(endpoint, node_key) DO UPDATE SET
                    last_used_at = MAX(node_endpoints_seen.last_used_at, excluded.last_used_at)",
                params![endpoint, key, at],
            )
            .map_err(e)?;
        self.conn
            .execute(
                "INSERT INTO node_endpoint_signers (endpoint, node_key, by_dev, at) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(endpoint, node_key, by_dev) DO UPDATE SET at = MAX(node_endpoint_signers.at, excluded.at)",
                params![endpoint, key, by, at],
            )
            .map_err(e)?;
        self.conn
            .execute(
                "DELETE FROM node_endpoint_signers WHERE at < ?1 OR (by_dev = ?2 AND rowid NOT IN
                    (SELECT rowid FROM node_endpoint_signers WHERE by_dev = ?2 ORDER BY at DESC LIMIT ?3))",
                params![cut, by, ENDPOINTS_PER_SIGNER as i64],
            )
            .map_err(e)?;
        self.conn
            .execute(
                "DELETE FROM node_endpoints_seen WHERE last_used_at < ?1 OR NOT EXISTS
                    (SELECT 1 FROM node_endpoint_signers s
                     WHERE s.endpoint = node_endpoints_seen.endpoint AND s.node_key = node_endpoints_seen.node_key)",
                params![cut],
            )
            .map(|_| ())
            .map_err(e)
    }

    /// The nodes used within [`ENDPOINT_KEEP_MS`] of `now`, newest first.
    pub(crate) fn node_seen_list(&self, now: i64) -> Vec<SeenNode> {
        let cut = now.saturating_sub(ENDPOINT_KEEP_MS);
        let Ok(mut st) = self.conn.prepare(
            "SELECT endpoint, node_key, last_used_at, pushed_digest, pushed_removed, tries_from, tries FROM node_endpoints_seen
             WHERE last_used_at >= ?1 ORDER BY last_used_at DESC, endpoint",
        ) else {
            return Vec::new();
        };
        let mut rows: Vec<SeenNode> = st
            .query_map(params![cut], |r| {
                Ok(SeenNode {
                    endpoint: r.get(0)?,
                    key: r.get(1)?,
                    signers: Vec::new(),
                    last_used_at: r.get(2)?,
                    pushed_digest: r.get(3)?,
                    pushed_removed: r.get(4)?,
                    tries_from: r.get(5)?,
                    tries: r.get(6)?,
                })
            })
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default();
        let Ok(mut by) = self.conn.prepare(
            "SELECT by_dev FROM node_endpoint_signers WHERE endpoint = ?1 AND node_key = ?2 AND at >= ?3 ORDER BY at DESC, by_dev",
        ) else {
            return Vec::new();
        };
        for row in &mut rows {
            row.signers = by
                .query_map(params![row.endpoint, row.key, cut], |r| r.get(0))
                .map(|it| it.filter_map(Result::ok).collect())
                .unwrap_or_default();
        }
        rows
    }

    /// One push to (endpoint, key) as an old node: counted in the day window that
    /// began at `tries_from`, a new window once that day is over.
    pub(crate) fn node_seen_tried(&self, endpoint: &str, key: &str, now: i64, day_ms: i64) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE node_endpoints_seen SET
                    tries = CASE WHEN ?3 - tries_from >= ?4 OR ?3 < tries_from THEN 1 ELSE tries + 1 END,
                    tries_from = CASE WHEN ?3 - tries_from >= ?4 OR ?3 < tries_from THEN ?3 ELSE tries_from END
                 WHERE endpoint = ?1 AND node_key = ?2",
                params![endpoint, key, now, day_ms],
            )
            .map(|_| ())
            .map_err(|e| format!("{e}"))
    }

    /// What one node confirmed of our roster after a push.
    pub(crate) fn node_seen_pushed(&self, endpoint: &str, key: &str, digest: &str, removed: &str) -> Result<(), String> {
        self.conn
            .execute(
                "UPDATE node_endpoints_seen SET pushed_digest = ?3, pushed_removed = ?4 WHERE endpoint = ?1 AND node_key = ?2",
                params![endpoint, key, digest, removed],
            )
            .map(|_| ())
            .map_err(|e| format!("{e}"))
    }

    /// (by, at, statement JSON) of one kind of own setting, newest first.
    pub(crate) fn node_own_list(&self, kind: &str) -> Vec<(String, i64, String)> {
        let Ok(mut st) = self.conn.prepare("SELECT by_dev, at, stmt FROM node_own_stmts WHERE kind = ?1 ORDER BY at DESC, by_dev") else {
            return Vec::new();
        };
        st.query_map(params![kind], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
            .map(|rows| rows.filter_map(Result::ok).collect())
            .unwrap_or_default()
    }

    /// Keep one own setting as its signer's newest of that kind; the gate trims signers.
    /// `false`: that signer's held setting is as new or newer, and nothing changed.
    pub(crate) fn node_own_add(&self, kind: &str, by: &str, at: i64, stmt: &str) -> Result<bool, String> {
        self.conn
            .execute(
                "INSERT INTO node_own_stmts (kind, by_dev, at, stmt) VALUES (?1, ?2, ?3, ?4)
                 ON CONFLICT(kind, by_dev) DO UPDATE SET at = excluded.at, stmt = excluded.stmt WHERE excluded.at > node_own_stmts.at",
                params![kind, by, at, stmt],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("{e}"))
    }

    pub(crate) fn node_own_drop(&self, kind: &str, by: &str) -> Result<(), String> {
        self.conn
            .execute("DELETE FROM node_own_stmts WHERE kind = ?1 AND by_dev = ?2", params![kind, by])
            .map(|_| ())
            .map_err(|e| format!("{e}"))
    }
}
