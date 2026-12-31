//! Our own large sends whose post does not exist yet (`large_sends`): what a restart needs
//! to go on with one, or to say it was not sent. A row is committed before its pass reads a
//! byte and goes in the transaction that writes the post, so a send without a row is never
//! posted: deleting the row IS cancelling the send. Rows belong to the device that sends
//! ([`LargeSendRow::device`]) and never leave it (`scrub_device_secrets`).

use rusqlite::{params, Connection, OptionalExtension};

use super::{ddl, in_write_tx, MessageStore};

pub(super) fn create_table(conn: &Connection) -> Result<(), String> {
    ddl(
        conn,
        "large_sends table",
        "CREATE TABLE IF NOT EXISTS large_sends (
            message_id TEXT PRIMARY KEY,
            device     TEXT NOT NULL,
            peer_id    TEXT NOT NULL,
            text       TEXT NOT NULL,
            name       TEXT NOT NULL,
            ext        TEXT NOT NULL,
            album      TEXT,
            width      INTEGER,
            height     INTEGER,
            thumb      TEXT,
            preview_due INTEGER NOT NULL,
            order_us   INTEGER NOT NULL,
            size       INTEGER NOT NULL,
            root       TEXT NOT NULL,
            path       TEXT NOT NULL,
            src_len    INTEGER NOT NULL,
            src_mtime  INTEGER,
            src_dev    INTEGER,
            src_ino    INTEGER,
            tries      INTEGER NOT NULL,
            failed     TEXT,
            failed_at  INTEGER
        )",
    )
}

/// One pending or failed large send. No Debug: it holds a caption and a file's name.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct LargeSendRow {
    pub mid: String,
    pub device: String,
    /// The recipient exactly as the send named it.
    pub peer: String,
    pub text: String,
    pub name: String,
    pub ext: String,
    pub album: Option<String>,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// A movie's poster as the friend's card shows it (base64 WebP).
    pub thumb: Option<String>,
    /// The app has not cut this movie's preview yet, or said there is none.
    pub preview_due: bool,
    pub order_us: i64,
    /// Plaintext bytes of the source.
    pub size: u64,
    /// Which folder `path` is relative to, empty for an absolute path (`large_source`).
    pub root: String,
    pub path: String,
    pub source: SourceStamp,
    /// Passes that began and did not end with their file read, the send's own included.
    pub tries: i64,
    /// Why it was not sent; `None` while it may still go.
    pub failed: Option<String>,
    pub failed_at: Option<i64>,
}

/// A source file as the OS named it when the person sent it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SourceStamp {
    pub len: i64,
    /// Nanoseconds since the epoch.
    pub modified_ns: Option<i64>,
    pub dev: Option<i64>,
    pub ino: Option<i64>,
}

const COLS: &str = "message_id, device, peer_id, text, name, ext, album, width, height, thumb, preview_due, order_us, size,
    root, path, src_len, src_mtime, src_dev, src_ino, tries, failed, failed_at";

fn row(r: &rusqlite::Row<'_>) -> rusqlite::Result<LargeSendRow> {
    Ok(LargeSendRow {
        mid: r.get(0)?,
        device: r.get(1)?,
        peer: r.get(2)?,
        text: r.get(3)?,
        name: r.get(4)?,
        ext: r.get(5)?,
        album: r.get(6)?,
        width: r.get(7)?,
        height: r.get(8)?,
        thumb: r.get(9)?,
        preview_due: r.get(10)?,
        order_us: r.get(11)?,
        size: r.get::<_, i64>(12)?.max(0) as u64,
        root: r.get(13)?,
        path: r.get(14)?,
        source: SourceStamp { len: r.get(15)?, modified_ns: r.get(16)?, dev: r.get(17)?, ino: r.get(18)? },
        tries: r.get(19)?,
        failed: r.get(20)?,
        failed_at: r.get(21)?,
    })
}

impl MessageStore {
    /// Keep a new large send; false when its id is held already.
    pub(crate) fn large_send_add(&self, s: &LargeSendRow) -> Result<bool, String> {
        self.conn
            .execute(
                "INSERT OR IGNORE INTO large_sends
                    (message_id, device, peer_id, text, name, ext, album, width, height, thumb, preview_due, order_us, size,
                     root, path, src_len, src_mtime, src_dev, src_ino, tries)
                 VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16, ?17, ?18, ?19, ?20)",
                params![
                    s.mid, s.device, s.peer, s.text, s.name, s.ext, s.album, s.width, s.height, s.thumb, s.preview_due, s.order_us,
                    s.size as i64, s.root, s.path, s.source.len, s.source.modified_ns, s.source.dev, s.source.ino, s.tries
                ],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to keep a large send: {e}"))
    }

    /// Whether the post of `mid` is stored, shown or deleted since: its send is over.
    pub(crate) fn large_send_stored(&self, mid: &str) -> Result<bool, String> {
        self.conn
            .query_row("SELECT 1 FROM messages WHERE message_id = ?1", params![mid], |_| Ok(()))
            .optional()
            .map(|r| r.is_some())
            .map_err(|e| format!("Failed to look for a large send's post: {e}"))
    }

    /// Every row, oldest send first.
    pub(crate) fn large_sends(&self) -> Result<Vec<LargeSendRow>, String> {
        self.conn
            .prepare(&format!("SELECT {COLS} FROM large_sends ORDER BY order_us, message_id"))
            .and_then(|mut st| st.query_map([], row)?.collect())
            .map_err(|e| format!("Failed to read the large sends: {e}"))
    }

    /// `device`'s send `mid` while it may still go.
    pub(crate) fn large_send_pending(&self, device: &str, mid: &str) -> Result<Option<LargeSendRow>, String> {
        self.conn
            .query_row(
                &format!("SELECT {COLS} FROM large_sends WHERE message_id = ?1 AND device = ?2 AND failed IS NULL"),
                params![mid, device],
                row,
            )
            .optional()
            .map_err(|e| format!("Failed to read a large send: {e}"))
    }

    /// The app's preview of the movie `mid` sends, all `None` when it cut none; false when
    /// none is awaited (it came already, or the send is over).
    pub(crate) fn large_send_preview(&self, mid: &str, dims: (Option<u32>, Option<u32>), thumb: Option<&str>) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE large_sends SET width = ?2, height = ?3, thumb = ?4, preview_due = 0 WHERE message_id = ?1 AND preview_due = 1",
                params![mid, dims.0, dims.1, thumb],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to keep a large send's preview: {e}"))
    }

    /// Take back the try of a pass that ends without having been cut short: its send waits.
    pub(crate) fn large_send_uncount(&self, device: &str, mid: &str) -> Result<(), String> {
        self.conn
            .execute("UPDATE large_sends SET tries = max(tries - 1, 0) WHERE message_id = ?1 AND device = ?2", params![mid, device])
            .map(|_| ())
            .map_err(|e| format!("Failed to count a large send's pass: {e}"))
    }

    /// Count one more pass of `mid`, before it starts; false when it may not start any more.
    pub(crate) fn large_send_try(&self, device: &str, mid: &str, max: i64) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE large_sends SET tries = tries + 1
                  WHERE message_id = ?1 AND device = ?2 AND failed IS NULL AND tries < ?3",
                params![mid, device, max],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to count a large send's pass: {e}"))
    }

    /// `mid` is not sent, for `why`; false when it is no longer pending (cancelled, posted).
    pub(crate) fn large_send_fail(&self, device: &str, mid: &str, why: &str, now_ms: i64) -> Result<bool, String> {
        self.conn
            .execute(
                "UPDATE large_sends SET failed = ?3, failed_at = ?4 WHERE message_id = ?1 AND device = ?2 AND failed IS NULL",
                params![mid, device, why, now_ms],
            )
            .map(|n| n > 0)
            .map_err(|e| format!("Failed to record a large send's failure: {e}"))
    }

    /// End `mid`, pending or failed: nothing sends it after this. False when no row was held.
    pub(crate) fn large_send_end(&self, mid: &str) -> Result<bool, String> {
        let n = self
            .conn
            .execute("DELETE FROM large_sends WHERE message_id = ?1", params![mid])
            .map_err(|e| format!("Failed to end a large send: {e}"))?;
        crate::node::large_send::cancel(mid);
        Ok(n > 0)
    }

    /// End every large send to `peer` (any of its ids), and up to `before_ms` when given. The
    /// app is told, since nobody here deleted their cards.
    pub(crate) fn large_sends_end_with(&self, peer: &str, before_ms: Option<i64>) -> Result<(), String> {
        use crate::node::resolver::resolve;
        let master = resolve(peer);
        for s in self.large_sends()? {
            let theirs = s.peer == peer || resolve(&s.peer) == master;
            if theirs && before_ms.is_none_or(|at| s.order_us / 1000 < at) {
                self.large_send_end(&s.mid)?;
                crate::node::large_resume::tell_ended(&s.device, &s.mid);
            }
        }
        Ok(())
    }

    /// The post of `mid` as `write` stores it, and the end of its pending row, in ONE
    /// transaction. `Ok(false)` = the send was ended meanwhile and nothing is written.
    pub(crate) fn large_send_post(
        &self,
        device: &str,
        mid: &str,
        write: impl FnOnce(&Self) -> Result<i64, String>,
    ) -> Result<bool, String> {
        in_write_tx(&self.conn, |conn| {
            let held = conn
                .execute("DELETE FROM large_sends WHERE message_id = ?1 AND device = ?2 AND failed IS NULL", params![mid, device])
                .map_err(|e| format!("Failed to end a large send: {e}"))?;
            if held == 0 {
                return Ok(false);
            }
            // 0 = the store took no row: the send stays pending rather than going out unstored.
            if write(self)? == 0 {
                return Err("the post was not stored".to_string());
            }
            Ok(true)
        })
    }

    /// Drop what an earlier pass of `mid` wrote before its post (files row, ref, job), while
    /// no post holds the id; the copies to remove come back.
    pub(crate) fn drop_unposted_large(&self, mid: &str) -> Result<Vec<String>, String> {
        in_write_tx(&self.conn, |conn| {
            const OURS: &str = "SELECT file_id FROM files WHERE message_id = ?1 AND context_type = 'dm' AND is_mine = 1
                AND NOT EXISTS (SELECT 1 FROM messages WHERE message_id = ?1)";
            let paths: Vec<Option<String>> = conn
                .prepare(&format!("SELECT disk_path FROM files WHERE file_id IN ({OURS})"))
                .and_then(|mut st| st.query_map(params![mid], |r| r.get(0))?.collect())
                .map_err(|e| e.to_string())?;
            for table in ["blob_placements", "files"] {
                conn.execute(&format!("DELETE FROM {table} WHERE file_id IN ({OURS})"), params![mid]).map_err(|e| e.to_string())?;
            }
            Ok(paths.into_iter().flatten().collect())
        })
    }
}
