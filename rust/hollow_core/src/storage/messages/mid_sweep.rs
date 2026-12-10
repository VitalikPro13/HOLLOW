//! The one-shot HOL-SEC-300 upgrade sweep and the catch-up it asks for.
//!
//! A 0.14 build cannot judge an m1 id, so a squat of one may sit in a database written
//! before this build (or landed whole from such a device). Once per database, rows whose
//! m1 id does not name their author are removed, with their edits, deletions and the
//! file cards their id does not name; reactions stay, as they were made on the id, which
//! names the real post. The real post is then asked for BY ID (`mid_sweep_gone`): a
//! squat's own date is the squatter's choice and naturally after the real post, so no
//! ask from it reaches back. A scope is settled only once every swept id is held again,
//! never by a catch-up merely ending: one that was not the re-ask, or a re-ask whose
//! answer died, would otherwise drop the heal for good.

use std::collections::HashSet;
use std::sync::Mutex;

use rusqlite::{params, Connection};

use super::{ddl, MessageStore};

/// The `app_settings` key a swept database carries, inside the database itself.
pub(crate) const SWEEP_MARK: &str = "mid1_sweep_v1";

/// A re-ask that found nobody holding the post is given up after this long: a post
/// nobody holds cannot be asked for forever.
const REASK_TTL_MS: i64 = 7 * 24 * 60 * 60 * 1000;

/// Swept ids one scope asks one device for in a session (a few by-id pages): a squatter's
/// flood waits for later sessions rather than one ask carrying it all.
pub(crate) const REASK_IDS_MAX: usize = 8 * crate::node::sync_handler::PINNED_ASK_MAX;

pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(conn, "mid_sweep_reask table",
        "CREATE TABLE IF NOT EXISTS mid_sweep_reask (
            kind       TEXT NOT NULL,
            a          TEXT NOT NULL,
            b          TEXT NOT NULL,
            created_at INTEGER NOT NULL,
            PRIMARY KEY (kind, a, b)
        )")?;
    ddl(conn, "mid_sweep_gone table",
        "CREATE TABLE IF NOT EXISTS mid_sweep_gone (
            kind       TEXT NOT NULL,
            a          TEXT NOT NULL,
            b          TEXT NOT NULL,
            message_id TEXT NOT NULL,
            PRIMARY KEY (kind, a, b, message_id)
        )")
}

/// What one sweep removed.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub(crate) struct Swept {
    pub channel_rows: usize,
    pub dm_rows: usize,
    pub file_cards: usize,
    /// At-rest files of the removed cards, for the caller to erase once committed.
    pub file_paths: Vec<String>,
}

type SessionKey = (String, String, String, String, String);

/// Scopes re-asked in this process, keyed by database and the device asked: once a
/// session each.
static ASKED: Mutex<Option<HashSet<SessionKey>>> = Mutex::new(None);

/// Test only: no catch-up reaches back, so a test sees the day digest heal alone.
#[cfg(test)]
static NO_REASK: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// Test only: re-asks stay off until the guard drops.
#[cfg(test)]
pub(crate) fn no_reask_for_test() -> impl Drop {
    struct On;
    impl Drop for On {
        fn drop(&mut self) {
            NO_REASK.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }
    NO_REASK.store(true, std::sync::atomic::Ordering::SeqCst);
    On
}

fn session_key(store: &MessageStore, kind: &str, a: &str, b: &str, who: &str) -> SessionKey {
    (store.db_path().unwrap_or_default(), kind.to_string(), a.to_string(), b.to_string(), who.to_string())
}

/// A swept channel row's claimed author: the master its stored key names, else its sender.
fn channel_claims(pk: Option<&str>, sender: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(2);
    if let Some(m) = pk.and_then(crate::node::message_ops::peer_id_of_public_key) {
        out.push(m);
    }
    out.push(crate::node::resolver::resolve(sender));
    out.push(sender.to_string());
    out
}

impl MessageStore {
    /// Whether this database was already swept.
    pub(crate) fn mid1_swept(&self) -> bool {
        self.load_setting(SWEEP_MARK).ok().flatten().is_some()
    }

    /// Remove every m1-id row that does not name its author, in ONE transaction with
    /// the mark, and record where each scope must be asked again. `local_master` = the
    /// owner (DM rows are judged by direction). The caller erases `file_paths` after.
    /// `named(server, squat's channel, id)` = the readable channel whose post the id names:
    /// only that channel is asked again, none when it names no channel we may read.
    pub(crate) fn mid1_sweep(&self, local_master: &str, now: i64, named: &mut dyn FnMut(&str, &str, &str) -> Option<String>) -> Result<Swept, String> {
        let mut out = Swept::default();
        self.conn.execute_batch("BEGIN IMMEDIATE").map_err(|e| format!("sweep begin: {e}"))?;
        let res = self.mid1_sweep_in_txn(local_master, now, named, &mut out);
        match res {
            Ok(()) => {
                self.conn.execute_batch("COMMIT").map_err(|e| format!("sweep commit: {e}"))?;
                Ok(out)
            }
            Err(e) => {
                let _ = self.conn.execute_batch("ROLLBACK");
                Err(e)
            }
        }
    }

    fn mid1_sweep_in_txn(&self, local_master: &str, now: i64, named: &mut dyn FnMut(&str, &str, &str) -> Option<String>, out: &mut Swept) -> Result<(), String> {
        use crate::node::mid_commit;
        let err = |e: rusqlite::Error| format!("sweep: {e}");
        // Channels.
        // (row id, server, channel, message id, sender, public key)
        type ChannelRow = (i64, String, String, String, String, Option<String>);
        let rows: Vec<ChannelRow> = {
            let mut st = self.conn.prepare(
                "SELECT id, server_id, channel_id, message_id, sender_id, public_key FROM channel_messages
                 WHERE message_id IS NOT NULL AND message_id GLOB 'm1*' AND length(message_id) = 58",
            ).map_err(err)?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?, r.get(5)?)))
                .map_err(err)?
                .collect::<Result<_, _>>()
                .map_err(err)?
        };
        for (id, sid, cid, mid, sender, pk) in rows {
            let context = format!("{sid}:{cid}");
            let claims = channel_claims(pk.as_deref(), &sender);
            let Some(author) = claims.iter().find(|a| mid_commit::certifies(&mid, a, &context)) else {
                self.sweep_row("channel_messages", id, &mid, local_master, out)?;
                out.channel_rows += 1;
                // Unnamed: the post was never ours to read, so nobody is asked; the id settles by the TTL.
                if let Some(home) = named(&sid, &cid, &mid) {
                    self.note_reask("ch", &sid, &home, now, &mid)?;
                }
                continue;
            };
            out.file_cards += self.sweep_foreign_cards(&mid, author, out)?;
        }
        // DMs.
        let rows: Vec<(i64, String, String, bool)> = {
            let mut st = self.conn.prepare(
                "SELECT id, peer_id, message_id, is_mine FROM messages
                 WHERE message_id IS NOT NULL AND message_id GLOB 'm1*' AND length(message_id) = 58",
            ).map_err(err)?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get::<_, i64>(3)? != 0)))
                .map_err(err)?
                .collect::<Result<_, _>>()
                .map_err(err)?
        };
        let mut friends: Option<Vec<String>> = None;
        for (id, peer, mid, is_mine) in rows {
            let convo = crate::node::resolver::resolve(&peer);
            let (author, context) = mid_commit::dm_row_claim(is_mine, local_master, &convo);
            if mid_commit::certifies(&mid, author, context) {
                let author = author.to_string();
                out.file_cards += self.sweep_foreign_cards(&mid, &author, out)?;
                continue;
            }
            self.sweep_row("messages", id, &mid, local_master, out)?;
            out.dm_rows += 1;
            let friends = match &mut friends {
                Some(f) => f,
                None => friends.insert(self.dm_conversations().map_err(err)?),
            };
            // The conversation the id names (ours to the friend, or the friend's to us), which
            // a cross-conversation squat does not share; none held = nobody is asked.
            if let Some(home) = std::iter::once(&convo).chain(friends.iter()).find(|f| {
                mid_commit::certifies(&mid, f, local_master) || mid_commit::certifies(&mid, local_master, f)
            }) {
                self.note_reask("dm", home, "", now, &mid)?;
            }
        }
        self.conn
            .execute(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                params![SWEEP_MARK, now.to_string()],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Every conversation this database holds, by the friend's master.
    fn dm_conversations(&self) -> rusqlite::Result<Vec<String>> {
        let peers: Vec<String> = self.conn
            .prepare("SELECT DISTINCT peer_id FROM messages")?
            .query_map([], |r| r.get(0))?
            .collect::<Result<_, _>>()?;
        let mut out: Vec<String> = peers.iter().map(|p| crate::node::resolver::resolve(p)).collect();
        out.sort();
        out.dedup();
        Ok(out)
    }

    /// Remove one swept row and what hangs off it by id alone; its change key goes with
    /// it (the tables' delete triggers). Reactions stay: they were made on the id. So do
    /// the cards whose sender the id names: the real post's, with their bytes.
    fn sweep_row(&self, table: &str, id: i64, mid: &str, local_master: &str, out: &mut Swept) -> Result<(), String> {
        let err = |e: rusqlite::Error| format!("sweep row: {e}");
        self.conn.execute(&format!("DELETE FROM {table} WHERE id = ?1"), params![id]).map_err(err)?;
        // Another row may still hold the id (a DM and a channel post never do, two DMs
        // under one legacy id are not swept): only then do its changes stay.
        let still_held = self.channel_message_exists(mid) || self.dm_message_exists(mid);
        if !still_held {
            self.conn.execute("DELETE FROM message_edits WHERE message_id = ?1", params![mid]).map_err(err)?;
            self.conn.execute("DELETE FROM message_deletions WHERE message_id = ?1", params![mid]).map_err(err)?;
            out.file_cards += self.sweep_cards(mid, |card| card_named_by_id(mid, card, local_master), out)?;
        }
        Ok(())
    }

    /// Remove the cards under a certified `mid` that its author did not make.
    fn sweep_foreign_cards(&self, mid: &str, author: &str, out: &mut Swept) -> Result<usize, String> {
        self.sweep_cards(mid, |card| crate::node::resolver::resolve(&card.sender) == author || card.sender == author, out)
    }

    fn sweep_cards(&self, mid: &str, keep: impl Fn(&Card) -> bool, out: &mut Swept) -> Result<usize, String> {
        let err = |e: rusqlite::Error| format!("sweep cards: {e}");
        let cards: Vec<(String, Card, Option<String>)> = {
            let mut st = self.conn
                .prepare("SELECT file_id, sender_id, context_type, context_id, disk_path FROM files WHERE message_id = ?1")
                .map_err(err)?;
            st.query_map(params![mid], |r| Ok((r.get(0)?, Card { sender: r.get(1)?, dm: r.get::<_, String>(2)? == "dm", context: r.get(3)? }, r.get(4)?)))
                .map_err(err)?
                .collect::<Result<_, _>>()
                .map_err(err)?
        };
        let mut n = 0;
        for (fid, card, path) in cards {
            if keep(&card) {
                continue;
            }
            self.conn
                .execute("DELETE FROM files WHERE file_id = ?1 AND message_id = ?2", params![fid, mid])
                .map_err(err)?;
            if let Some(p) = path {
                out.file_paths.push(p);
            }
            n += 1;
        }
        Ok(n)
    }

    /// Note that a scope must ask for `mid` again.
    fn note_reask(&self, kind: &str, a: &str, b: &str, now: i64, mid: &str) -> Result<(), String> {
        let err = |e: rusqlite::Error| format!("sweep re-ask: {e}");
        self.conn
            .execute(
                "INSERT OR IGNORE INTO mid_sweep_reask (kind, a, b, created_at) VALUES (?1, ?2, ?3, ?4)",
                params![kind, a, b, now],
            )
            .map_err(err)?;
        self.conn
            .execute(
                "INSERT OR IGNORE INTO mid_sweep_gone (kind, a, b, message_id) VALUES (?1, ?2, ?3, ?4)",
                params![kind, a, b, mid],
            )
            .map_err(err)?;
        Ok(())
    }

    /// Clear a scope's re-ask once every id its sweep removed is held again.
    fn settle_mid_reask(&self, kind: &str, a: &str, b: &str) -> bool {
        let table = if kind == "ch" { "channel_messages" } else { "messages" };
        let missing = self.conn
            .query_row(
                &format!(
                    "SELECT EXISTS (SELECT 1 FROM mid_sweep_gone g WHERE g.kind = ?1 AND g.a = ?2 AND g.b = ?3
                       AND NOT EXISTS (SELECT 1 FROM {table} m WHERE m.message_id = g.message_id))"
                ),
                params![kind, a, b],
                |r| r.get::<_, bool>(0),
            )
            .unwrap_or(true);
        if missing {
            return false;
        }
        let _ = self.conn.execute("DELETE FROM mid_sweep_reask WHERE kind = ?1 AND a = ?2 AND b = ?3", params![kind, a, b]);
        let _ = self.conn.execute("DELETE FROM mid_sweep_gone WHERE kind = ?1 AND a = ?2 AND b = ?3", params![kind, a, b]);
        true
    }

    /// The swept ids a scope's catch-up to `who` (the device asked) asks for again, at most
    /// [`REASK_IDS_MAX`], once a session per device; `None` when it has none, its posts are
    /// back, it was asked this session, or it gave up after [`REASK_TTL_MS`].
    pub(crate) fn take_mid_reask(&self, kind: &str, a: &str, b: &str, who: &str, now: i64) -> Option<Vec<String>> {
        let _ = self.conn.execute(
            "DELETE FROM mid_sweep_reask WHERE created_at < ?1",
            params![now.saturating_sub(REASK_TTL_MS)],
        );
        let _ = self.conn.execute(
            "DELETE FROM mid_sweep_gone WHERE NOT EXISTS
               (SELECT 1 FROM mid_sweep_reask r WHERE r.kind = mid_sweep_gone.kind AND r.a = mid_sweep_gone.a AND r.b = mid_sweep_gone.b)",
            [],
        );
        if self.settle_mid_reask(kind, a, b) {
            return None;
        }
        #[cfg(test)]
        if NO_REASK.load(std::sync::atomic::Ordering::SeqCst) {
            return None;
        }
        let table = if kind == "ch" { "channel_messages" } else { "messages" };
        let ids: Vec<String> = self.conn
            .prepare(&format!(
                "SELECT g.message_id FROM mid_sweep_gone g WHERE g.kind = ?1 AND g.a = ?2 AND g.b = ?3
                   AND NOT EXISTS (SELECT 1 FROM {table} m WHERE m.message_id = g.message_id)
                 ORDER BY g.message_id LIMIT ?4"
            ))
            .and_then(|mut st| {
                st.query_map(params![kind, a, b, REASK_IDS_MAX as i64], |r| r.get(0))?.collect::<Result<_, _>>()
            })
            .ok()?;
        if ids.is_empty() {
            return None;
        }
        let mut asked = ASKED.lock().unwrap_or_else(|p| p.into_inner());
        asked.get_or_insert_with(HashSet::new).insert(session_key(self, kind, a, b, who)).then_some(ids)
    }

    /// A catch-up chain of the scope ended: its re-ask is answered if the swept posts
    /// are back.
    pub(crate) fn answered_mid_reask(&self, kind: &str, a: &str, b: &str) {
        self.settle_mid_reask(kind, a, b);
    }

    /// The swept ids a scope still waits for: not held again (none once settled or given up).
    #[cfg(test)]
    pub(crate) fn mid_reask_waits(&self, kind: &str, a: &str, b: &str) -> Vec<String> {
        use rusqlite::OptionalExtension as _;
        let open = self.conn
            .query_row("SELECT 1 FROM mid_sweep_reask WHERE kind = ?1 AND a = ?2 AND b = ?3", params![kind, a, b], |_| Ok(()))
            .optional()
            .ok()
            .flatten()
            .is_some();
        if !open {
            return Vec::new();
        }
        let mut st = self.conn
            .prepare(&format!(
                "SELECT g.message_id FROM mid_sweep_gone g WHERE g.kind = ?1 AND g.a = ?2 AND g.b = ?3
                   AND NOT EXISTS (SELECT 1 FROM {} m WHERE m.message_id = g.message_id) ORDER BY g.message_id",
                if kind == "ch" { "channel_messages" } else { "messages" },
            ))
            .expect("gone ids");
        st.query_map(params![kind, a, b], |r| r.get(0)).expect("gone ids").map(Result::unwrap).collect()
    }
}

/// A file card under a swept id, as the sweep judges it.
struct Card {
    sender: String,
    dm: bool,
    context: String,
}

/// Whether the id a card hangs under names the card's own sender, in the context the
/// card arms judge it in (`file_commit::card_mid_refused`): the real post's card.
fn card_named_by_id(mid: &str, card: &Card, local_master: &str) -> bool {
    let author = crate::node::resolver::resolve(&card.sender);
    let context = if card.dm {
        crate::node::file_commit::header_card_context(None, None, &author, local_master)
    } else {
        Some(card.context.clone())
    };
    crate::node::file_commit::card_mid_refused(Some(mid), &author, context.as_deref()).is_none()
}
