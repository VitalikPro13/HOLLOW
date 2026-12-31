//! The node's single accounting authority (plan section 7.1): one SQLite index
//! and the blob directory, changed only under one lock, so a quota decision and
//! the files it governs never drift apart.
//!
//! Layout: `blobs/ab/cd/<id>` and `<id>.idx`, uploads in `tmp/` until a rename
//! publishes them. A row is the commit point: a file without a row is junk the
//! reconcile removes, a row without its files is dropped by it.
//!
//! Every read of the node waits for the same lock, so nothing a request does here may
//! take longer the more blobs the node holds: sums come from `totals`, evictions go in
//! steps of [`EVICT_STEP`]. The weekly reconcile is the exception: it walks every blob in
//! one hold.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};

use rusqlite::{Connection, OptionalExtension, TransactionBehavior, params};

use crate::blobfmt::BlobId;

pub const DAY: u64 = 86_400;
/// Nonces are kept past the clock window on both sides, so a replay always meets its first use.
/// Devices that may delete one blob (the grow-only uploader set), at most.
pub const MAX_UPLOADERS: u64 = 16;
/// Quota bytes each uploader entry costs, so the set is paid for like the bytes.
pub const UPLOADER_COST: u64 = 64;
/// A multipart upload with no VERIFIED part for this long is aborted.
pub const UPLOAD_IDLE_S: u64 = 6 * 3600;
/// Every multipart upload is aborted this long after it started, active or not.
pub const UPLOAD_LIFE_S: u64 = 48 * 3600;
/// A single PUT's reservation is released this long after it was made: longer than any lives
/// (its body has under half an hour), so what is left then is a request that was dropped.
pub const SINGLE_LIFE_S: u64 = 2 * 3600;
/// Blobs one hold of the store lock evicts at most, in one commit.
pub const EVICT_STEP: usize = 64;
/// Uploads one hold of the store lock aborts at most; the rest waits for the next pass.
pub const ABORT_STEP: usize = 64;

/// What the rows add up to. Triggers keep it, so every writer counts in its own
/// transaction, also an older hollow-blobd that opens this index and knows nothing of it.
/// A total of another kind is one more row and its triggers. `REPLACE` would skip the
/// delete triggers: never use it on these tables.
const TOTALS: &str = "
    CREATE TABLE IF NOT EXISTS totals(k TEXT PRIMARY KEY, bytes INTEGER NOT NULL, items INTEGER NOT NULL) WITHOUT ROWID;
    CREATE TRIGGER IF NOT EXISTS blobs_in AFTER INSERT ON blobs BEGIN
      UPDATE totals SET bytes = bytes + NEW.size, items = items + 1 WHERE k = 'blobs'; END;
    CREATE TRIGGER IF NOT EXISTS blobs_out AFTER DELETE ON blobs BEGIN
      UPDATE totals SET bytes = bytes - OLD.size, items = items - 1 WHERE k = 'blobs'; END;
    CREATE TRIGGER IF NOT EXISTS blobs_sized AFTER UPDATE OF size ON blobs BEGIN
      UPDATE totals SET bytes = bytes + NEW.size - OLD.size WHERE k = 'blobs'; END;
    CREATE TRIGGER IF NOT EXISTS reservations_in AFTER INSERT ON reservations BEGIN
      UPDATE totals SET bytes = bytes + NEW.bytes, items = items + 1 WHERE k = 'reservations'; END;
    CREATE TRIGGER IF NOT EXISTS reservations_out AFTER DELETE ON reservations BEGIN
      UPDATE totals SET bytes = bytes - OLD.bytes, items = items - 1 WHERE k = 'reservations'; END;";

/// Sets every total to the sum of its rows; changes nothing that is right already.
const RECOUNT: &str = "
    INSERT INTO totals(k, bytes, items)
      SELECT 'blobs', COALESCE(SUM(size), 0), COUNT(*) FROM blobs
      UNION ALL SELECT 'reservations', COALESCE(SUM(bytes), 0), COUNT(*) FROM reservations WHERE true
    ON CONFLICT(k) DO UPDATE SET bytes = excluded.bytes, items = excluded.items
      WHERE totals.bytes != excluded.bytes OR totals.items != excluded.items";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Single = 0,
    Multipart = 1,
}

#[derive(Debug, PartialEq, Eq)]
pub enum StoreErr {
    DailyWrites,
    DailyBytes,
    /// The blob alone is larger than the quota (413).
    TooLarge,
    /// Other uploads in flight hold the space it would need (507).
    NoRoom,
    /// The blob's uploader set is full.
    UploadersFull,
    /// Uploads in flight already hold a whole day's bytes of one of the write's budgets.
    Outstanding,
    Db(String),
    Io(std::io::ErrorKind),
}

impl StoreErr {
    /// Safe to print or log: an error kind, never the database's own text (which can name paths).
    pub fn describe(&self) -> String {
        match self {
            StoreErr::Io(k) => format!("{k:?}"),
            StoreErr::Db(_) => "index error".into(),
            other => format!("{other:?}"),
        }
    }
}

impl From<rusqlite::Error> for StoreErr {
    fn from(e: rusqlite::Error) -> Self {
        StoreErr::Db(e.to_string())
    }
}

impl From<std::io::Error> for StoreErr {
    fn from(e: std::io::Error) -> Self {
        StoreErr::Io(e.kind())
    }
}

/// One daily budget a write draws from (a device, a lineage or the scope).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Budget {
    pub key: String,
    pub bytes: u64,
    pub writes: u64,
}

/// What a re-upload of a held blob did to its uploader set.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Join {
    Joined,
    AlreadyIn,
    /// The blob left the node (deleted or evicted) since the request began.
    Gone,
    /// One step of blobs was evicted to make room; ask again for the next.
    MakingRoom,
}

/// One upload's claim on the node's space and on its writer's budgets.
#[derive(Clone, Debug)]
pub struct Ask {
    pub upload: [u8; 16],
    pub blob: BlobId,
    pub uploader: [u8; 32],
    /// Body and index.
    pub files: u64,
    pub kind: Kind,
    /// The ciphertext length.
    pub total: u64,
    pub parts: usize,
    pub now: u64,
    pub budgets: Vec<Budget>,
}

/// What one hold of the store lock did for an [`Ask`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Step {
    pub evicted: u64,
    /// `false`: there is no room yet, ask again.
    pub reserved: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Leave {
    NotFound,
    NotAnUploader,
    Left,
    Deleted,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BlobRow {
    pub size: u64,
    pub uploaded_at: u64,
    pub last_read_day: u64,
    pub uploader: [u8; 32],
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reservation {
    pub upload: [u8; 16],
    pub blob: BlobId,
    pub uploader: [u8; 32],
    pub bytes: u64,
    pub kind: Kind,
    pub total: u64,
    pub parts: Vec<u8>,
    pub last_activity: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Totals {
    pub quota: u64,
    pub used: u64,
    pub reserved: u64,
    pub blobs: u64,
    pub evicted: u64,
    pub oldest_upload: Option<u64>,
}

pub struct Store {
    db: Connection,
    root: PathBuf,
    ceiling: u64,
}

fn arr<const N: usize>(v: Vec<u8>) -> Result<[u8; N], StoreErr> {
    v.try_into().map_err(|_| StoreErr::Db("bad key width".into()))
}

pub fn day_of(t: u64) -> u64 {
    t / DAY
}

impl Store {
    /// Opens (creating) the index and the directories under `root`.
    pub fn open(root: &Path, ceiling: u64) -> Result<Store, StoreErr> {
        for d in [root.to_path_buf(), root.join("blobs"), root.join("tmp")] {
            fs::create_dir_all(&d)?;
            restrict(&d)?;
        }
        let mut db = Connection::open(root.join("index.sqlite"))?;
        // A write that starts by reading must not lose its turn to the operator CLI in between.
        db.set_transaction_behavior(TransactionBehavior::Immediate);
        db.execute_batch(
            "PRAGMA journal_mode=WAL;
             PRAGMA synchronous=FULL;
             PRAGMA foreign_keys=OFF;
             CREATE TABLE IF NOT EXISTS blobs(
               id BLOB PRIMARY KEY, size INTEGER NOT NULL, files INTEGER NOT NULL, uploaded_at INTEGER NOT NULL,
               upload_day INTEGER NOT NULL, last_read_day INTEGER NOT NULL DEFAULT 0,
               uploader BLOB NOT NULL) WITHOUT ROWID;
             CREATE INDEX IF NOT EXISTS blobs_evict ON blobs(upload_day, last_read_day, uploaded_at, id);
             CREATE INDEX IF NOT EXISTS blobs_age ON blobs(uploaded_at);
             CREATE TABLE IF NOT EXISTS uploaders(
               id BLOB NOT NULL, device BLOB NOT NULL, PRIMARY KEY(id, device)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS reservations(
               upload BLOB PRIMARY KEY, blob_id BLOB NOT NULL, uploader BLOB NOT NULL,
               bytes INTEGER NOT NULL, kind INTEGER NOT NULL, total INTEGER NOT NULL,
               parts BLOB NOT NULL, created_at INTEGER NOT NULL, last_activity INTEGER NOT NULL) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS reservation_keys(
               key TEXT NOT NULL, upload BLOB NOT NULL, PRIMARY KEY(key, upload)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS usage(
               key TEXT NOT NULL, day INTEGER NOT NULL, bytes INTEGER NOT NULL, writes INTEGER NOT NULL,
               PRIMARY KEY(key, day)) WITHOUT ROWID;
             CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v BLOB NOT NULL);",
        )?;
        if !totals_whole(&db)? {
            let tx = db.transaction()?;
            // The CLI and the service may open an older index at the same moment.
            if !totals_whole(&tx)? {
                tx.execute_batch(TOTALS)?;
                tx.execute(RECOUNT, [])?;
            }
            tx.commit()?;
        }
        Ok(Store { db, root: root.to_path_buf(), ceiling })
    }

    /// The service's start, before it takes a request: single-PUT reservations died
    /// with the last process, and whatever a crash left between a rename and its row
    /// is repaired now, not at the next weekly reconcile. Never run by the CLI, which
    /// may meet a running node.
    pub fn startup(&mut self) -> Result<(u64, u64), StoreErr> {
        self.drop_single_reservations()?;
        self.reconcile()
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn blob_path(&self, id: &BlobId) -> PathBuf {
        blob_path(&self.root, id)
    }

    pub fn tmp_path(&self, upload: &[u8; 16], ext: &str) -> PathBuf {
        tmp_path(&self.root, upload, ext)
    }

    // A single PUT holds its reservation only while its request lives; after a restart none is live.
    fn drop_single_reservations(&mut self) -> Result<(), StoreErr> {
        let ups: Vec<Vec<u8>> = {
            let mut q = self.db.prepare("SELECT upload FROM reservations WHERE kind = 0")?;
            q.query_map([], |r| r.get(0))?.collect::<Result<_, _>>()?
        };
        for u in ups {
            let u: [u8; 16] = arr(u)?;
            self.release(&u)?;
        }
        Ok(())
    }

    pub fn kv_get(&self, k: &str) -> Result<Option<Vec<u8>>, StoreErr> {
        Ok(self.db.query_row("SELECT v FROM kv WHERE k = ?1", [k], |r| r.get(0)).optional()?)
    }

    pub fn kv_set(&self, k: &str, v: &[u8]) -> Result<(), StoreErr> {
        kv_put(&self.db, k, v)
    }

    pub fn kv_delete(&self, k: &str) -> Result<(), StoreErr> {
        self.db.execute("DELETE FROM kv WHERE k = ?1", [k])?;
        Ok(())
    }

    fn kv_u64(&self, k: &str) -> Result<Option<u64>, StoreErr> {
        Ok(self.kv_get(k)?.and_then(|v| v.try_into().ok()).map(u64::from_le_bytes))
    }

    /// The working quota: the operator's ceiling, or less if an admin lowered it.
    pub fn quota(&self) -> Result<u64, StoreErr> {
        Ok(self.kv_u64("quota")?.map_or(self.ceiling, |q| q.min(self.ceiling)))
    }

    /// Sets the working quota (never above the ceiling) and evicts down to it, all in one
    /// hold of the lock: nothing a request may call.
    pub fn set_quota(&mut self, quota: u64) -> Result<u64, StoreErr> {
        let q = quota.min(self.ceiling);
        self.kv_set("quota", &q.to_le_bytes())?;
        let mut evicted = 0;
        loop {
            let (used, reserved) = self.used_reserved()?;
            let (n, _) = self.evict(used.saturating_add(reserved).saturating_sub(q), None)?;
            if n == 0 {
                return Ok(evicted);
            }
            evicted += n;
        }
    }

    fn spent(&self, key: &str, day: u64) -> Result<(u64, u64), StoreErr> {
        Ok(self
            .db
            .query_row("SELECT bytes, writes FROM usage WHERE key = ?1 AND day = ?2", params![key, day as i64], |r| {
                Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))
            })
            .optional()?
            .unwrap_or((0, 0)))
    }

    /// Counts one write request against every budget it draws from, or none if any is spent.
    pub fn count_write(&mut self, budgets: &[Budget], day: u64) -> Result<(), StoreErr> {
        for b in budgets {
            if self.spent(&b.key, day)?.1 >= b.writes {
                return Err(StoreErr::DailyWrites);
            }
        }
        let tx = self.db.transaction()?;
        for b in budgets {
            tx.execute(
                "INSERT INTO usage(key, day, bytes, writes) VALUES(?1, ?2, 0, 1)
                 ON CONFLICT(key, day) DO UPDATE SET writes = writes + 1",
                params![b.key, day as i64],
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    fn used_reserved(&self) -> Result<(u64, u64), StoreErr> {
        Ok((self.total("blobs")?.0, self.total("reservations")?.0))
    }

    /// The bytes and rows of one running total. One that is missing or below zero was broken
    /// by hand: counted again on the spot, since refusing would stop reads and writes alike.
    fn total(&self, k: &str) -> Result<(u64, u64), StoreErr> {
        for again in [false, true] {
            if again {
                self.recount()?;
            }
            let row: Option<(i64, i64)> = self
                .db
                .query_row("SELECT bytes, items FROM totals WHERE k = ?1", [k], |r| Ok((r.get(0)?, r.get(1)?)))
                .optional()?;
            if let Some((bytes, items)) = row
                && let (Ok(bytes), Ok(items)) = (u64::try_from(bytes), u64::try_from(items))
            {
                return Ok((bytes, items));
            }
        }
        Err(StoreErr::Db("a total that cannot be counted".into()))
    }

    fn recount(&self) -> Result<(), StoreErr> {
        if self.db.execute(RECOUNT, [])? > 0 {
            crate::info!("the running totals were off and are counted again");
        }
        Ok(())
    }

    /// How much must be evicted before `bytes` more fit. Refused, before anything is
    /// evicted, when that cannot be enough: uploads in flight and the blob `keep` stay.
    fn short_by(&self, bytes: u64, keep: Option<&BlobId>) -> Result<u64, StoreErr> {
        let quota = self.quota()?;
        let (used, reserved) = self.used_reserved()?;
        let kept = match keep {
            Some(id) => self.blob(id)?.map_or(0, |b| b.size),
            None => 0,
        };
        if reserved.saturating_add(kept).saturating_add(bytes) > quota {
            return Err(StoreErr::NoRoom);
        }
        Ok(used.saturating_add(reserved).saturating_add(bytes).saturating_sub(quota))
    }

    /// One step towards `short` bytes of room: the blobs evicted, and whether that was enough.
    fn make_room(&mut self, short: u64, keep: Option<&BlobId>) -> Result<(u64, bool), StoreErr> {
        if short == 0 {
            return Ok((0, true));
        }
        let (evicted, freed) = self.evict(short, keep)?;
        if evicted == 0 {
            return Err(StoreErr::NoRoom);
        }
        Ok((evicted, freed >= short))
    }

    /// Evicts until `short` bytes are free, at most [`EVICT_STEP`] blobs in one commit, in
    /// eviction order (oldest upload day, then the least recently read day, then the oldest
    /// upload, then id): the blobs and the bytes that went.
    fn evict(&mut self, short: u64, keep: Option<&BlobId>) -> Result<(u64, u64), StoreErr> {
        let keep = keep.map(|b| b.0.to_vec()).unwrap_or_default();
        let before = self.kv_u64("evicted")?.unwrap_or(0);
        let tx = self.db.transaction()?;
        let (mut gone, mut freed) = (Vec::new(), 0u64);
        {
            let mut q = tx.prepare(
                "SELECT id, size FROM blobs WHERE id != ?1
                 ORDER BY upload_day ASC, last_read_day ASC, uploaded_at ASC, id ASC LIMIT ?2",
            )?;
            let mut rows = q.query(params![keep, EVICT_STEP as i64])?;
            while freed < short
                && let Some(r) = rows.next()?
            {
                gone.push(BlobId(arr(r.get(0)?)?));
                freed = freed.saturating_add(r.get::<_, i64>(1)? as u64);
            }
        }
        if gone.is_empty() {
            return Ok((0, 0));
        }
        for id in &gone {
            delete_blob_rows(&tx, id)?;
        }
        kv_put(&tx, "evicted", &(before + gone.len() as u64).to_le_bytes())?;
        tx.commit()?;
        // Every file is tried before the first failure is told.
        let removed: Vec<Result<(), StoreErr>> = gone.iter().map(|id| self.remove_files(id)).collect();
        removed.into_iter().collect::<Result<(), _>>()?;
        Ok((gone.len() as u64, freed))
    }

    /// Reserve before write: room is made oldest first until the body, the index and the
    /// first uploader entry fit beside what is stored and reserved, and they are counted
    /// against the day of every budget. One call is one step: the caller lets the lock go
    /// and asks again until `reserved`. Each step judges afresh, so another upload that
    /// took the room meanwhile is seen, and a caller that stops leaves only free space.
    pub fn reserve_step(&mut self, ask: &Ask) -> Result<Step, StoreErr> {
        let bytes = ask.files.saturating_add(UPLOADER_COST);
        if bytes > self.quota()? {
            return Err(StoreErr::TooLarge);
        }
        let short = self.short_by(bytes, None)?;
        let day = day_of(ask.now);
        for b in &ask.budgets {
            if self.spent(&b.key, day)?.0.saturating_add(bytes) > b.bytes {
                return Err(StoreErr::DailyBytes);
            }
        }
        // Across days too: what one device, lineage or scope holds in flight never
        // exceeds one day of its bytes, so reservations cannot pile up day after day.
        for b in &ask.budgets {
            if self.held_by(&b.key)?.saturating_add(bytes) > b.bytes {
                return Err(StoreErr::Outstanding);
            }
        }
        let (evicted, enough) = self.make_room(short, None)?;
        if !enough {
            return Ok(Step { evicted, reserved: false });
        }
        let tx = self.db.transaction()?;
        for b in &ask.budgets {
            tx.execute(
                "INSERT INTO usage(key, day, bytes, writes) VALUES(?1, ?2, ?3, 0)
                 ON CONFLICT(key, day) DO UPDATE SET bytes = bytes + excluded.bytes",
                params![b.key, day as i64, bytes as i64],
            )?;
        }
        tx.execute(
            "INSERT INTO reservations(upload, blob_id, uploader, bytes, kind, total, parts, created_at, last_activity)
             VALUES(?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?8)",
            params![
                ask.upload.as_slice(),
                ask.blob.0.as_slice(),
                ask.uploader.as_slice(),
                bytes as i64,
                ask.kind as i64,
                ask.total as i64,
                vec![0u8; ask.parts],
                ask.now as i64
            ],
        )?;
        for b in &ask.budgets {
            tx.execute(
                "INSERT OR IGNORE INTO reservation_keys(key, upload) VALUES(?1, ?2)",
                params![b.key, ask.upload.as_slice()],
            )?;
        }
        tx.commit()?;
        Ok(Step { evicted, reserved: true })
    }

    /// Bytes the uploads in flight charged to `key` hold right now.
    fn held_by(&self, key: &str) -> Result<u64, StoreErr> {
        let n: i64 = self.db.query_row(
            "SELECT COALESCE(SUM(r.bytes), 0) FROM reservation_keys k JOIN reservations r ON r.upload = k.upload WHERE k.key = ?1",
            [key],
            |r| r.get(0),
        )?;
        Ok(n as u64)
    }

    pub fn reservation(&self, upload: &[u8; 16]) -> Result<Option<Reservation>, StoreErr> {
        let row = self
            .db
            .query_row(
                "SELECT blob_id, uploader, bytes, kind, total, parts, last_activity FROM reservations WHERE upload = ?1",
                [upload.as_slice()],
                |r| {
                    Ok((
                        r.get::<_, Vec<u8>>(0)?,
                        r.get::<_, Vec<u8>>(1)?,
                        r.get::<_, i64>(2)?,
                        r.get::<_, i64>(3)?,
                        r.get::<_, i64>(4)?,
                        r.get::<_, Vec<u8>>(5)?,
                        r.get::<_, i64>(6)?,
                    ))
                },
            )
            .optional()?;
        let Some((blob, uploader, bytes, kind, total, parts, last)) = row else { return Ok(None) };
        Ok(Some(Reservation {
            upload: *upload,
            blob: BlobId(arr(blob)?),
            uploader: arr(uploader)?,
            bytes: bytes as u64,
            kind: if kind == 1 { Kind::Multipart } else { Kind::Single },
            total: total as u64,
            parts,
            last_activity: last as u64,
        }))
    }

    /// Marks part `n` verified (`done`) or not; only a verified part is activity, so
    /// junk parts never keep an upload alive.
    pub fn set_part(&mut self, upload: &[u8; 16], n: usize, done: bool, now: u64) -> Result<(), StoreErr> {
        let Some(mut r) = self.reservation(upload)? else { return Ok(()) };
        if let Some(p) = r.parts.get_mut(n) {
            *p = done as u8;
        }
        let at = if done { now } else { r.last_activity };
        self.db.execute(
            "UPDATE reservations SET parts = ?2, last_activity = ?3 WHERE upload = ?1",
            params![upload.as_slice(), r.parts, at as i64],
        )?;
        Ok(())
    }

    /// Releases a reservation and removes its temporary files.
    pub fn release(&mut self, upload: &[u8; 16]) -> Result<(), StoreErr> {
        let tx = self.db.transaction()?;
        delete_reservation(&tx, upload)?;
        tx.commit()?;
        self.remove_tmp(upload)
    }

    fn remove_tmp(&self, upload: &[u8; 16]) -> Result<(), StoreErr> {
        for ext in ["part", "idx"] {
            remove_if_present(&self.tmp_path(upload, ext))?;
        }
        Ok(())
    }

    /// Publishes an upload: renames its verified temp files into place, then writes the
    /// row and releases the reservation in one commit, so its bytes are counted once at
    /// every moment. A blob already held keeps its files.
    pub fn commit(&mut self, upload: &[u8; 16], now: u64) -> Result<(), StoreErr> {
        let r = self.reservation(upload)?.ok_or(StoreErr::Db("no reservation".into()))?;
        let held = self.blob(&r.blob)?.is_some();
        if !held {
            let dst = self.blob_path(&r.blob);
            let dir = dst.parent().ok_or(StoreErr::Io(std::io::ErrorKind::NotFound))?.to_path_buf();
            fs::create_dir_all(&dir)?;
            restrict(&dir)?;
            fs::rename(self.tmp_path(upload, "idx"), idx_path(&dst))?;
            fs::rename(self.tmp_path(upload, "part"), &dst)?;
            sync_dir(&dir)?;
        }
        let tx = self.db.transaction()?;
        if held {
            // Raced by an identical upload: this device joins the set on the space it reserved.
            join_uploaders(&tx, &r.blob, &r.uploader)?;
        } else {
            tx.execute(
                "INSERT OR IGNORE INTO blobs(id, size, files, uploaded_at, upload_day, last_read_day, uploader)
                 VALUES(?1, ?2, ?3, ?4, ?5, 0, ?6)",
                params![
                    r.blob.0.as_slice(),
                    r.bytes as i64,
                    (r.bytes - UPLOADER_COST) as i64,
                    now as i64,
                    day_of(now) as i64,
                    r.uploader.as_slice()
                ],
            )?;
            tx.execute(
                "INSERT OR IGNORE INTO uploaders(id, device) VALUES(?1, ?2)",
                params![r.blob.0.as_slice(), r.uploader.as_slice()],
            )?;
        }
        delete_reservation(&tx, upload)?;
        tx.commit()?;
        self.remove_tmp(upload)
    }

    pub fn blob(&self, id: &BlobId) -> Result<Option<BlobRow>, StoreErr> {
        let row = self
            .db
            .query_row("SELECT size, uploaded_at, last_read_day, uploader FROM blobs WHERE id = ?1", [id.0.as_slice()], |r| {
                Ok((r.get::<_, i64>(0)?, r.get::<_, i64>(1)?, r.get::<_, i64>(2)?, r.get::<_, Vec<u8>>(3)?))
            })
            .optional()?;
        let Some((size, at, read, up)) = row else { return Ok(None) };
        Ok(Some(BlobRow { size: size as u64, uploaded_at: at as u64, last_read_day: read as u64, uploader: arr(up)? }))
    }

    /// Records today's read, at most one write per blob per day.
    pub fn touch_read(&mut self, id: &BlobId, now: u64) -> Result<(), StoreErr> {
        let day = day_of(now) as i64;
        self.db.execute("UPDATE blobs SET last_read_day = ?2 WHERE id = ?1 AND last_read_day < ?2", params![id.0.as_slice(), day])?;
        Ok(())
    }

    pub fn is_uploader(&self, id: &BlobId, device: &[u8; 32]) -> Result<bool, StoreErr> {
        is_uploader(&self.db, id, device)
    }

    /// A counted device re-uploaded a blob the node holds: the set GROWS by it (never
    /// replaces anyone), paid like any write. Room is made as in [`Store::reserve_step`].
    pub fn add_uploader(&mut self, id: &BlobId, device: &[u8; 32]) -> Result<Join, StoreErr> {
        if self.blob(id)?.is_none() {
            return Ok(Join::Gone);
        }
        if self.is_uploader(id, device)? {
            return Ok(Join::AlreadyIn);
        }
        if uploader_count(&self.db, id)? >= MAX_UPLOADERS {
            return Err(StoreErr::UploadersFull);
        }
        let short = self.short_by(UPLOADER_COST, Some(id))?;
        if !self.make_room(short, Some(id))?.1 {
            return Ok(Join::MakingRoom);
        }
        let tx = self.db.transaction()?;
        join_uploaders(&tx, id, device)?;
        tx.commit()?;
        Ok(Join::Joined)
    }

    /// One uploader gives up the blob: it leaves the set, and the bytes go with the last one.
    pub fn leave_uploaders(&mut self, id: &BlobId, device: &[u8; 32]) -> Result<Leave, StoreErr> {
        if self.blob(id)?.is_none() {
            return Ok(Leave::NotFound);
        }
        if !self.is_uploader(id, device)? {
            return Ok(Leave::NotAnUploader);
        }
        // One commit: a blob whose last uploader left without it could never be deleted.
        let tx = self.db.transaction()?;
        tx.execute("DELETE FROM uploaders WHERE id = ?1 AND device = ?2", params![id.0.as_slice(), device.as_slice()])?;
        let last = uploader_count(&tx, id)? == 0;
        if last {
            delete_blob_rows(&tx, id)?;
        } else {
            tx.execute("UPDATE blobs SET size = size - ?2 WHERE id = ?1", params![id.0.as_slice(), UPLOADER_COST as i64])?;
        }
        tx.commit()?;
        if !last {
            return Ok(Leave::Left);
        }
        self.remove_files(id)?;
        Ok(Leave::Deleted)
    }

    /// Removes a blob's row, uploader set and files.
    pub fn remove_blob(&mut self, id: &BlobId) -> Result<bool, StoreErr> {
        let tx = self.db.transaction()?;
        let held = delete_blob_rows(&tx, id)?;
        tx.commit()?;
        self.remove_files(id)?;
        Ok(held)
    }

    fn remove_files(&self, id: &BlobId) -> Result<(), StoreErr> {
        let p = self.blob_path(id);
        remove_if_present(&p)?;
        remove_if_present(&idx_path(&p))
    }

    /// Uploads to abort at `now`, at most [`ABORT_STEP`]: a multipart one with no verified part
    /// for six hours or started more than two days ago, a single PUT whose request was dropped.
    pub fn stale_uploads(&self, now: u64) -> Result<Vec<[u8; 16]>, StoreErr> {
        let idle = now.saturating_sub(UPLOAD_IDLE_S) as i64;
        let born = now.saturating_sub(UPLOAD_LIFE_S) as i64;
        let single = now.saturating_sub(SINGLE_LIFE_S) as i64;
        let mut q = self.db.prepare(
            "SELECT upload FROM reservations
             WHERE (kind = 1 AND (last_activity < ?1 OR created_at < ?2)) OR (kind = 0 AND created_at < ?3) LIMIT ?4",
        )?;
        let rows: Vec<Vec<u8>> = q.query_map(params![idle, born, single, ABORT_STEP as i64], |r| r.get(0))?.collect::<Result<_, _>>()?;
        rows.into_iter().map(arr).collect()
    }

    /// Drops usage rows older than yesterday.
    pub fn prune(&mut self, now: u64) -> Result<(), StoreErr> {
        self.db.execute("DELETE FROM usage WHERE day < ?1", [day_of(now).saturating_sub(1) as i64])?;
        Ok(())
    }

    pub fn totals(&self) -> Result<Totals, StoreErr> {
        let (used, blobs) = self.total("blobs")?;
        let (reserved, _) = self.total("reservations")?;
        let oldest: Option<i64> = self.db.query_row("SELECT MIN(uploaded_at) FROM blobs", [], |r| r.get(0))?;
        Ok(Totals {
            quota: self.quota()?,
            used,
            reserved,
            blobs,
            evicted: self.kv_u64("evicted")?.unwrap_or(0),
            oldest_upload: oldest.map(|v| v as u64),
        })
    }

    /// Repairs the index against the disk: rows whose files are gone or the wrong
    /// size are dropped, files with no row (and temp files of no reservation) are removed.
    /// The running totals are counted again first, so a walk that fails cannot keep that back.
    pub fn reconcile(&mut self) -> Result<(u64, u64), StoreErr> {
        self.recount()?;
        let mut dropped_rows = 0;
        let rows: Vec<(Vec<u8>, i64)> = {
            let mut q = self.db.prepare("SELECT id, files FROM blobs")?;
            q.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect::<Result<_, _>>()?
        };
        for (id, size) in rows {
            let id = BlobId(arr(id)?);
            let p = self.blob_path(&id);
            let on_disk = fs::metadata(&p).ok().map(|m| m.len()).unwrap_or(0)
                + fs::metadata(idx_path(&p)).ok().map(|m| m.len()).unwrap_or(0);
            let both = p.is_file() && idx_path(&p).is_file();
            if !both || on_disk != size as u64 {
                self.remove_blob(&id)?;
                dropped_rows += 1;
            }
        }
        let mut removed_files = 0;
        let blobs = self.root.join("blobs");
        for a in read_dir_names(&blobs)? {
            let pa = blobs.join(&a);
            if !two_hex(&a) || !pa.is_dir() {
                continue;
            }
            for b in read_dir_names(&pa)? {
                let pb = pa.join(&b);
                if !two_hex(&b) || !pb.is_dir() {
                    continue;
                }
                for name in read_dir_names(&pb)? {
                    let stem = name.strip_suffix(".idx").unwrap_or(&name);
                    let held = BlobId::parse(stem)
                        .filter(|id| id.hex().starts_with(&format!("{a}{b}")))
                        .map(|id| self.blob(&id))
                        .transpose()?
                        .flatten()
                        .is_some();
                    if !held {
                        remove_if_present(&pb.join(&name))?;
                        removed_files += 1;
                    }
                }
            }
        }
        let tmp = self.root.join("tmp");
        for name in read_dir_names(&tmp)? {
            let live = name
                .split_once('.')
                .and_then(|(u, _)| {
                    let mut b = [0u8; 16];
                    (u.len() == 32 && hex::decode_to_slice(u, &mut b).is_ok()).then_some(b)
                })
                .map(|u| self.reservation(&u))
                .transpose()?
                .flatten()
                .is_some();
            if !live {
                remove_if_present(&tmp.join(&name))?;
                removed_files += 1;
            }
        }
        Ok((dropped_rows, removed_files))
    }
}

/// The table and every trigger are there. A trigger goes with its table when a later build
/// makes that anew, and the total it kept would stand still.
fn totals_whole(db: &Connection) -> Result<bool, StoreErr> {
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM sqlite_master
         WHERE name IN ('totals', 'blobs_in', 'blobs_out', 'blobs_sized', 'reservations_in', 'reservations_out')",
        [],
        |r| r.get(0),
    )?;
    Ok(n == 6)
}

fn kv_put(db: &Connection, k: &str, v: &[u8]) -> Result<(), StoreErr> {
    db.execute("INSERT INTO kv(k, v) VALUES(?1, ?2) ON CONFLICT(k) DO UPDATE SET v = excluded.v", params![k, v])?;
    Ok(())
}

fn uploader_count(db: &Connection, id: &BlobId) -> Result<u64, StoreErr> {
    let n: i64 = db.query_row("SELECT COUNT(*) FROM uploaders WHERE id = ?1", [id.0.as_slice()], |r| r.get(0))?;
    Ok(n as u64)
}

fn is_uploader(db: &Connection, id: &BlobId, device: &[u8; 32]) -> Result<bool, StoreErr> {
    let n: i64 = db.query_row(
        "SELECT COUNT(*) FROM uploaders WHERE id = ?1 AND device = ?2",
        params![id.0.as_slice(), device.as_slice()],
        |r| r.get(0),
    )?;
    Ok(n > 0)
}

/// Adds `device` to the blob's uploader set without a quota check: its entry is paid for
/// already. The caller holds the transaction.
fn join_uploaders(tx: &Connection, id: &BlobId, device: &[u8; 32]) -> Result<(), StoreErr> {
    if is_uploader(tx, id, device)? {
        return Ok(());
    }
    if uploader_count(tx, id)? >= MAX_UPLOADERS {
        return Err(StoreErr::UploadersFull);
    }
    tx.execute("INSERT INTO uploaders(id, device) VALUES(?1, ?2)", params![id.0.as_slice(), device.as_slice()])?;
    tx.execute("UPDATE blobs SET size = size + ?2 WHERE id = ?1", params![id.0.as_slice(), UPLOADER_COST as i64])?;
    Ok(())
}

fn delete_blob_rows(tx: &Connection, id: &BlobId) -> Result<bool, StoreErr> {
    tx.execute("DELETE FROM uploaders WHERE id = ?1", [id.0.as_slice()])?;
    Ok(tx.execute("DELETE FROM blobs WHERE id = ?1", [id.0.as_slice()])? > 0)
}

fn delete_reservation(tx: &Connection, upload: &[u8; 16]) -> Result<(), StoreErr> {
    tx.execute("DELETE FROM reservations WHERE upload = ?1", [upload.as_slice()])?;
    tx.execute("DELETE FROM reservation_keys WHERE upload = ?1", [upload.as_slice()])?;
    Ok(())
}

pub fn blob_path(root: &Path, id: &BlobId) -> PathBuf {
    let h = id.hex();
    root.join("blobs").join(&h[0..2]).join(&h[2..4]).join(h)
}

pub fn tmp_path(root: &Path, upload: &[u8; 16], ext: &str) -> PathBuf {
    root.join("tmp").join(format!("{}.{ext}", hex::encode(upload)))
}

pub fn idx_path(blob: &Path) -> PathBuf {
    let mut s = blob.as_os_str().to_owned();
    s.push(".idx");
    PathBuf::from(s)
}

fn two_hex(s: &str) -> bool {
    s.len() == 2 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

fn read_dir_names(d: &Path) -> Result<Vec<String>, StoreErr> {
    let mut out = Vec::new();
    match fs::read_dir(d) {
        Ok(rd) => {
            for e in rd {
                if let Ok(name) = e?.file_name().into_string() {
                    out.push(name);
                }
            }
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e.into()),
    }
    Ok(out)
}

fn remove_if_present(p: &Path) -> Result<(), StoreErr> {
    match fs::remove_file(p) {
        Ok(()) => Ok(()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e.into()),
    }
}

fn sync_dir(d: &Path) -> Result<(), StoreErr> {
    #[cfg(unix)]
    fs::File::open(d)?.sync_all()?;
    #[cfg(not(unix))]
    let _ = d;
    Ok(())
}

fn restrict(d: &Path) -> Result<(), StoreErr> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(d, fs::Permissions::from_mode(0o700))?;
    }
    #[cfg(not(unix))]
    let _ = d;
    Ok(())
}

fn atomic_tmp(path: &Path, nonce: &[u8; 8]) -> Option<PathBuf> {
    let name = path.file_name()?.to_str()?;
    Some(path.with_file_name(format!("{name}.tmp-{}", hex::encode(nonce))))
}

/// Writes a small file durably (fsync) under a temporary name in the same directory, then renames.
/// The temporary name starts with the target's, so the reconcile keeps it while its upload lives.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), StoreErr> {
    let dir = path.parent().ok_or(StoreErr::Io(std::io::ErrorKind::NotFound))?;
    let mut nonce = [0u8; 8];
    getrandom::fill(&mut nonce).map_err(|_| StoreErr::Io(std::io::ErrorKind::Other))?;
    let tmp = atomic_tmp(path, &nonce).ok_or(StoreErr::Io(std::io::ErrorKind::InvalidInput))?;
    {
        let mut f = fs::File::create(&tmp)?;
        f.write_all(bytes)?;
        f.sync_all()?;
    }
    fs::rename(&tmp, path)?;
    sync_dir(dir)
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    static SEQ: AtomicU64 = AtomicU64::new(0);

    pub fn test_root(tag: &str) -> PathBuf {
        let base = std::env::var_os("HOLLOW_TEST_TMP").map(PathBuf::from).unwrap_or_else(std::env::temp_dir);
        let p = base.join("hollow_blobd").join(format!(
            "{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        p
    }

    fn id(n: u64) -> BlobId {
        let mut b = [0u8; 32];
        b[..8].copy_from_slice(&n.to_be_bytes());
        BlobId(b)
    }

    fn up(n: u64) -> [u8; 16] {
        let mut b = [0u8; 16];
        b[..8].copy_from_slice(&n.to_be_bytes());
        b
    }

    const DEV: [u8; 32] = [5; 32];
    const T0: u64 = 1_800_000_000;

    impl Store {
        /// Every step of one reservation in a row: the blobs it evicted.
        #[allow(clippy::too_many_arguments)]
        fn reserve(
            &mut self,
            upload: &[u8; 16],
            blob: &BlobId,
            uploader: &[u8; 32],
            files: u64,
            kind: Kind,
            total: u64,
            parts: usize,
            now: u64,
            budgets: &[Budget],
        ) -> Result<u64, StoreErr> {
            let ask =
                Ask { upload: *upload, blob: *blob, uploader: *uploader, files, kind, total, parts, now, budgets: budgets.to_vec() };
            let mut evicted = 0;
            loop {
                let step = self.reserve_step(&ask)?;
                evicted += step.evicted;
                if step.reserved {
                    return Ok(evicted);
                }
            }
        }
    }

    fn ask(n: u64, cost: u64) -> Ask {
        let files = cost - UPLOADER_COST;
        Ask {
            upload: up(n),
            blob: id(n),
            uploader: DEV,
            files,
            kind: Kind::Single,
            total: files,
            parts: 0,
            now: T0,
            budgets: Vec::new(),
        }
    }

    /// `ids` as stored blobs costing `bytes` each, a second apart from T0: rows alone, whose
    /// missing files evict like any.
    fn fill(s: &mut Store, ids: std::ops::Range<u64>, bytes: u64) {
        let tx = s.db.transaction().unwrap();
        for n in ids {
            let at = T0 + n;
            tx.execute(
                "INSERT INTO blobs(id, size, files, uploaded_at, upload_day, last_read_day, uploader) VALUES(?1, ?2, ?3, ?4, ?5, 0, ?6)",
                params![id(n).0.as_slice(), bytes as i64, (bytes - UPLOADER_COST) as i64, at as i64, day_of(at) as i64, DEV.as_slice()],
            )
            .unwrap();
            tx.execute("INSERT INTO uploaders(id, device) VALUES(?1, ?2)", params![id(n).0.as_slice(), DEV.as_slice()]).unwrap();
        }
        tx.commit().unwrap();
    }

    /// The running totals are what the rows add up to, and every blob costs its files and its uploaders.
    #[track_caller]
    fn assert_counted(s: &Store) {
        let sum = |sql: &str| {
            s.db.query_row(sql, [], |r| Ok((r.get::<_, i64>(0)? as u64, r.get::<_, i64>(1)? as u64))).unwrap()
        };
        assert_eq!(s.total("blobs").unwrap(), sum("SELECT COALESCE(SUM(size), 0), COUNT(*) FROM blobs"), "blobs");
        assert_eq!(s.total("reservations").unwrap(), sum("SELECT COALESCE(SUM(bytes), 0), COUNT(*) FROM reservations"), "reservations");
        let wrong = sum(
            "SELECT COUNT(*), 0 FROM blobs b WHERE b.size != b.files + 64 * (SELECT COUNT(*) FROM uploaders u WHERE u.id = b.id)
             OR NOT EXISTS (SELECT 1 FROM uploaders u WHERE u.id = b.id)",
        );
        assert_eq!(wrong.0, 0, "a blob costs its files and 64 bytes an uploader");
    }

    fn copy_dir(from: &Path, to: &Path) {
        fs::create_dir_all(to).unwrap();
        for e in fs::read_dir(from).unwrap() {
            let e = e.unwrap();
            let dst = to.join(e.file_name());
            if e.file_type().unwrap().is_dir() {
                copy_dir(&e.path(), &dst);
            } else if !e.file_name().to_string_lossy().ends_with("-shm") {
                fs::copy(e.path(), &dst).unwrap();
            }
        }
    }

    fn bytes_under(d: &Path) -> u64 {
        fs::read_dir(d).unwrap().map(|e| e.unwrap().path()).map(|p| if p.is_dir() { bytes_under(&p) } else { fs::metadata(&p).unwrap().len() }).sum()
    }

    /// Stores a blob costing `bytes` of quota (files plus its first uploader) uploaded at `at`.
    fn put(s: &mut Store, n: u64, bytes: u64, at: u64) -> Result<u64, StoreErr> {
        let files = bytes - UPLOADER_COST;
        let ev = s.reserve(&up(n), &id(n), &DEV, files, Kind::Single, files, 0, at, &[])?;
        fs::write(s.tmp_path(&up(n), "part"), vec![0u8; files as usize - 1])?;
        fs::write(s.tmp_path(&up(n), "idx"), [0u8])?;
        s.commit(&up(n), at)?;
        Ok(ev)
    }

    #[test]
    fn eviction_is_oldest_upload_first() {
        let mut s = Store::open(&test_root("evict"), 300).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        put(&mut s, 2, 100, T0 + 2 * DAY).unwrap();
        put(&mut s, 3, 100, T0 + 3 * DAY).unwrap();
        assert_eq!(put(&mut s, 4, 150, T0 + 4 * DAY).unwrap(), 2);
        assert!(s.blob(&id(1)).unwrap().is_none());
        assert!(s.blob(&id(2)).unwrap().is_none());
        assert!(s.blob(&id(3)).unwrap().is_some());
        assert!(!s.blob_path(&id(1)).exists(), "evicted files are gone");
        assert_eq!(s.totals().unwrap().evicted, 2);
    }

    #[test]
    fn a_blob_read_today_outlives_one_uploaded_the_same_day() {
        let mut s = Store::open(&test_root("tie"), 200).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        put(&mut s, 2, 100, T0 + 60).unwrap();
        s.touch_read(&id(1), T0 + 120).unwrap();
        put(&mut s, 3, 100, T0 + 180).unwrap();
        assert!(s.blob(&id(1)).unwrap().is_some(), "the watched one stays");
        assert!(s.blob(&id(2)).unwrap().is_none(), "the unwatched one of the same day goes");
        // Across days the upload day still decides: a read never saves an older day's blob.
        let mut s = Store::open(&test_root("tie2"), 200).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        put(&mut s, 2, 100, T0 + DAY).unwrap();
        s.touch_read(&id(1), T0 + 2 * DAY).unwrap();
        put(&mut s, 3, 100, T0 + 2 * DAY).unwrap();
        assert!(s.blob(&id(1)).unwrap().is_none());
        assert!(s.blob(&id(2)).unwrap().is_some());
    }

    #[test]
    fn a_blob_larger_than_the_quota_is_refused_and_evicts_nothing() {
        let mut s = Store::open(&test_root("big"), 300).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        assert_eq!(put(&mut s, 2, 301, T0), Err(StoreErr::TooLarge));
        assert!(s.blob(&id(1)).unwrap().is_some());
        // Space held by uploads in flight cannot be evicted: refused, nothing evicted.
        s.reserve(&up(9), &id(9), &DEV, 250 - UPLOADER_COST, Kind::Multipart, 250, 1, T0, &[]).unwrap();
        assert_eq!(s.blob(&id(1)).unwrap(), None, "the reservation evicted to fit");
        assert_eq!(put(&mut s, 3, 100, T0), Err(StoreErr::NoRoom));
        s.release(&up(9)).unwrap();
        put(&mut s, 3, 100, T0).unwrap();
    }

    fn budget(key: &str, bytes: u64, writes: u64) -> Budget {
        Budget { key: key.into(), bytes, writes }
    }

    #[test]
    fn daily_limits_charge_every_budget_or_none() {
        let mut s = Store::open(&test_root("daily"), 10_000).unwrap();
        let dev = budget("d:a", 1000, 3);
        let lin = budget("l:a", 1000, 4);
        let scope = budget("s", 10_000, 5);
        for _ in 0..3 {
            s.count_write(&[dev.clone(), lin.clone(), scope.clone()], 5).unwrap();
        }
        assert_eq!(s.count_write(&[dev.clone(), lin.clone(), scope.clone()], 5), Err(StoreErr::DailyWrites));
        // A sibling of the same lineage has its own device budget but shares the lineage one.
        let dev2 = budget("d:b", 1000, 3);
        s.count_write(&[dev2.clone(), lin.clone(), scope.clone()], 5).unwrap();
        assert_eq!(s.count_write(&[dev2.clone(), lin.clone(), scope.clone()], 5), Err(StoreErr::DailyWrites));
        // The scope caps everyone; a refused write charged nothing anywhere.
        let other = budget("d:c", 1000, 3);
        let lin_c = budget("l:c", 1000, 3);
        s.count_write(&[other.clone(), lin_c.clone(), scope.clone()], 5).unwrap();
        assert_eq!(s.count_write(&[other.clone(), lin_c.clone(), scope.clone()], 5), Err(StoreErr::DailyWrites));
        assert_eq!(s.spent("d:c", 5).unwrap().1, 1);
        s.count_write(&[dev.clone(), lin.clone(), scope.clone()], 6).unwrap();

        let b = [dev.clone(), lin.clone(), scope.clone()];
        s.reserve(&up(1), &id(1), &DEV, 600, Kind::Single, 600, 0, T0, &b).unwrap();
        assert_eq!(s.reserve(&up(2), &id(2), &DEV, 401, Kind::Single, 401, 0, T0, &b), Err(StoreErr::DailyBytes));
        // Released bytes still count: a device cannot churn reservations to push out more than its day.
        s.release(&up(1)).unwrap();
        assert_eq!(s.reserve(&up(2), &id(2), &DEV, 401, Kind::Single, 401, 0, T0, &b), Err(StoreErr::DailyBytes));
        // The lineage alone refuses for a sibling device.
        let b2 = [budget("d:b", 10_000, 9), lin.clone(), scope.clone()];
        assert_eq!(s.reserve(&up(3), &id(3), &DEV, 401, Kind::Single, 401, 0, T0, &b2), Err(StoreErr::DailyBytes));
        s.reserve(&up(2), &id(2), &DEV, 401, Kind::Single, 401, 0, T0 + DAY, &b).unwrap();
    }

    #[test]
    fn a_restart_releases_single_put_reservations_only() {
        let root = test_root("restart");
        let mut s = Store::open(&root, 1000).unwrap();
        s.reserve(&up(1), &id(1), &DEV, 100, Kind::Single, 100, 0, T0, &[]).unwrap();
        s.reserve(&up(2), &id(2), &DEV, 100, Kind::Multipart, 100, 1, T0, &[]).unwrap();
        drop(s);
        let mut s = Store::open(&root, 1000).unwrap();
        assert!(s.reservation(&up(1)).unwrap().is_some(), "a plain open (the CLI beside a running node) keeps live reservations");
        s.startup().unwrap();
        assert!(s.reservation(&up(1)).unwrap().is_none());
        assert!(s.reservation(&up(2)).unwrap().is_some());
        assert_eq!(s.totals().unwrap().reserved, 100 + UPLOADER_COST);
    }

    #[test]
    fn idle_multipart_uploads() {
        let mut s = Store::open(&test_root("idle"), 1000).unwrap();
        s.reserve(&up(1), &id(1), &DEV, 100, Kind::Multipart, 100, 2, T0, &[]).unwrap();
        s.reserve(&up(2), &id(2), &DEV, 100, Kind::Multipart, 100, 2, T0, &[]).unwrap();
        s.set_part(&up(2), 0, true, T0 + 5 * 3600).unwrap();
        assert_eq!(s.stale_uploads(T0 + UPLOAD_IDLE_S + 1).unwrap(), vec![up(1)]);
    }

    #[test]
    fn a_part_that_fails_verification_is_not_activity() {
        let mut s = Store::open(&test_root("junkpart"), 1000).unwrap();
        s.reserve(&up(1), &id(1), &DEV, 100, Kind::Multipart, 100, 2, T0, &[]).unwrap();
        // A part starts (cleared) and never verifies: the clock does not move.
        s.set_part(&up(1), 0, false, T0 + 5 * 3600).unwrap();
        assert_eq!(s.reservation(&up(1)).unwrap().unwrap().last_activity, T0);
        assert_eq!(s.stale_uploads(T0 + UPLOAD_IDLE_S + 1).unwrap(), vec![up(1)]);
    }

    #[test]
    fn every_multipart_upload_has_a_hard_life() {
        let mut s = Store::open(&test_root("life"), 1000).unwrap();
        s.reserve(&up(1), &id(1), &DEV, 100, Kind::Multipart, 100, 2, T0, &[]).unwrap();
        // Verified parts every five hours keep it from idling, never past its life.
        let mut t = T0;
        while t + 5 * 3600 < T0 + UPLOAD_LIFE_S {
            t += 5 * 3600;
            s.set_part(&up(1), 0, true, t).unwrap();
            assert!(s.stale_uploads(t + 1).unwrap().is_empty());
        }
        assert!(s.stale_uploads(T0 + UPLOAD_LIFE_S).unwrap().is_empty());
        assert_eq!(s.stale_uploads(T0 + UPLOAD_LIFE_S + 1).unwrap(), vec![up(1)]);
    }

    #[test]
    fn reservations_in_flight_never_hold_more_than_a_day_of_any_budget() {
        let mut s = Store::open(&test_root("held"), 10_000).unwrap();
        let lin = budget("l:a", 1000, 100);
        let b1 = [budget("d:a", 10_000, 100), lin.clone(), budget("s", 10_000, 100)];
        let b2 = [budget("d:b", 10_000, 100), lin.clone(), budget("s", 10_000, 100)];
        s.reserve(&up(1), &id(1), &DEV, 600, Kind::Multipart, 600, 1, T0, &b1).unwrap();
        // The next day the daily budget is fresh, but the lineage still holds 664 in flight.
        let next = T0 + DAY;
        assert_eq!(s.reserve(&up(2), &id(2), &DEV, 400, Kind::Multipart, 400, 1, next, &b2), Err(StoreErr::Outstanding));
        assert!(s.reservation(&up(2)).unwrap().is_none());
        s.reserve(&up(3), &id(3), &DEV, 200, Kind::Multipart, 200, 1, next, &b2).unwrap();
        // The scope caps every lineage together, on a later day too.
        let scope = budget("s2", 1000, 100);
        s.reserve(&up(4), &id(4), &DEV, 500, Kind::Multipart, 500, 1, next, &[budget("l:x", 10_000, 9), scope.clone()]).unwrap();
        assert_eq!(
            s.reserve(&up(5), &id(5), &DEV, 500, Kind::Multipart, 500, 1, next + DAY, &[budget("l:y", 10_000, 9), scope.clone()]),
            Err(StoreErr::Outstanding)
        );
        // Released (aborted or committed) uploads hold nothing, and leave no key rows.
        s.release(&up(1)).unwrap();
        let rows: i64 = s.db.query_row("SELECT COUNT(*) FROM reservation_keys WHERE upload = ?1", [up(1).as_slice()], |r| r.get(0)).unwrap();
        assert_eq!(rows, 0);
        s.reserve(&up(2), &id(2), &DEV, 400, Kind::Multipart, 400, 1, next + DAY, &b2).unwrap();
    }

    #[test]
    fn lowering_the_quota_evicts_to_fit_and_the_ceiling_holds() {
        let mut s = Store::open(&test_root("quota"), 1000).unwrap();
        put(&mut s, 1, 300, T0).unwrap();
        put(&mut s, 2, 300, T0 + DAY).unwrap();
        assert_eq!(s.set_quota(400).unwrap(), 1);
        assert!(s.blob(&id(1)).unwrap().is_none());
        s.set_quota(5000).unwrap();
        assert_eq!(s.quota().unwrap(), 1000);
    }

    #[test]
    fn the_uploader_set_only_grows_and_the_bytes_go_with_the_last() {
        let mut s = Store::open(&test_root("uploaders"), 10_000).unwrap();
        put(&mut s, 1, 200, T0).unwrap();
        let (a, b, c) = (DEV, [6u8; 32], [7u8; 32]);
        assert_eq!(s.leave_uploaders(&id(1), &b).unwrap(), Leave::NotAnUploader);
        assert_eq!(s.add_uploader(&id(1), &b).unwrap(), Join::Joined);
        assert_eq!(s.add_uploader(&id(1), &b).unwrap(), Join::AlreadyIn);
        assert_eq!(s.totals().unwrap().used, 200 + UPLOADER_COST, "each entry is paid for");
        assert!(s.is_uploader(&id(1), &a).unwrap(), "a re-upload never replaces the first uploader");
        assert_eq!(s.leave_uploaders(&id(1), &c).unwrap(), Leave::NotAnUploader);
        assert_eq!(s.leave_uploaders(&id(1), &a).unwrap(), Leave::Left);
        assert!(s.blob(&id(1)).unwrap().is_some() && s.blob_path(&id(1)).exists());
        assert_eq!(s.totals().unwrap().used, 200);
        assert_eq!(s.leave_uploaders(&id(1), &a).unwrap(), Leave::NotAnUploader, "left for good");
        assert_eq!(s.leave_uploaders(&id(1), &b).unwrap(), Leave::Deleted);
        assert!(s.blob(&id(1)).unwrap().is_none() && !s.blob_path(&id(1)).exists());
        assert_eq!(s.leave_uploaders(&id(1), &b).unwrap(), Leave::NotFound);
        assert_eq!(s.add_uploader(&id(1), &c).unwrap(), Join::Gone, "a blob that left is never joined");
        assert_eq!(s.totals().unwrap().used, 0);
    }

    #[test]
    fn the_uploader_set_is_bounded_and_never_evicts_its_own_blob() {
        let mut s = Store::open(&test_root("upbound"), 10_000).unwrap();
        put(&mut s, 1, 200, T0).unwrap();
        for i in 1..MAX_UPLOADERS {
            assert_eq!(s.add_uploader(&id(1), &[i as u8 + 100; 32]).unwrap(), Join::Joined);
        }
        assert_eq!(s.add_uploader(&id(1), &[250; 32]), Err(StoreErr::UploadersFull));
        let mut s = Store::open(&test_root("upfit"), 300).unwrap();
        put(&mut s, 1, 200, T0).unwrap();
        put(&mut s, 2, 100, T0 + DAY).unwrap();
        // Full: the entry evicts another blob, never the one it joins.
        assert_eq!(s.add_uploader(&id(1), &[9; 32]).unwrap(), Join::Joined);
        assert!(s.blob(&id(1)).unwrap().is_some());
        assert!(s.blob(&id(2)).unwrap().is_none());
        let mut s = Store::open(&test_root("upnoroom"), 200).unwrap();
        put(&mut s, 1, 200, T0).unwrap();
        assert_eq!(s.add_uploader(&id(1), &[9; 32]), Err(StoreErr::NoRoom));
        assert!(s.blob(&id(1)).unwrap().is_some());
    }

    #[test]
    fn space_held_by_uploads_in_flight_refuses_without_evicting() {
        let mut s = Store::open(&test_root("inflight"), 300).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        s.reserve(&up(8), &id(8), &DEV, 150 - UPLOADER_COST, Kind::Multipart, 150, 1, T0, &[]).unwrap();
        // 150 reserved + 200 > 300 whatever is evicted: refuse, and keep the stored blob.
        assert_eq!(s.reserve(&up(9), &id(9), &DEV, 200 - UPLOADER_COST, Kind::Single, 200, 0, T0, &[]), Err(StoreErr::NoRoom));
        assert!(s.blob(&id(1)).unwrap().is_some(), "nothing evicted for a refused reservation");
    }

    #[test]
    fn a_full_uploader_set_refuses_before_evicting_anything() {
        let quota = 200 + (MAX_UPLOADERS - 1) * UPLOADER_COST + 100;
        let mut s = Store::open(&test_root("fullset"), quota + 1000).unwrap();
        s.set_quota(quota).unwrap();
        put(&mut s, 1, 200, T0).unwrap();
        for i in 1..MAX_UPLOADERS {
            assert_eq!(s.add_uploader(&id(1), &[i as u8 + 100; 32]).unwrap(), Join::Joined);
        }
        put(&mut s, 2, 100, T0 + DAY).unwrap();
        assert_eq!(s.add_uploader(&id(1), &[250; 32]), Err(StoreErr::UploadersFull));
        assert!(s.blob(&id(2)).unwrap().is_some(), "a refused join evicts nobody");
        // The commit path (an identical upload raced in) is bounded on its own.
        let files = 200 - UPLOADER_COST;
        s.set_quota(quota + 1000).unwrap();
        s.reserve(&up(7), &id(1), &[251; 32], files, Kind::Single, files, 0, T0, &[]).unwrap();
        assert_eq!(s.commit(&up(7), T0), Err(StoreErr::UploadersFull));
    }

    #[test]
    fn reconcile_repairs_both_directions() {
        let mut s = Store::open(&test_root("recon"), 10_000).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        put(&mut s, 2, 100, T0).unwrap();
        put(&mut s, 3, 100, T0).unwrap();
        fs::remove_file(s.blob_path(&id(1))).unwrap();
        fs::write(s.blob_path(&id(2)), b"short").unwrap();
        let stray = blob_path(s.root(), &id(4));
        fs::create_dir_all(stray.parent().unwrap()).unwrap();
        fs::write(&stray, b"junk").unwrap();
        fs::write(s.root().join("tmp").join("0000.part"), b"junk").unwrap();
        // An upload in flight: its files, and the temporary name of its index write, stay.
        s.reserve(&up(9), &id(9), &DEV, 100, Kind::Multipart, 100, 1, T0, &[]).unwrap();
        let live = [s.tmp_path(&up(9), "part"), s.tmp_path(&up(9), "idx"), atomic_tmp(&s.tmp_path(&up(9), "idx"), &[7; 8]).unwrap()];
        for p in &live {
            fs::write(p, b"x").unwrap();
        }
        let dead = atomic_tmp(&s.tmp_path(&up(8), "idx"), &[7; 8]).unwrap();
        fs::write(&dead, b"x").unwrap();
        let (rows, files) = s.reconcile().unwrap();
        assert_eq!(rows, 2);
        assert!(files >= 3);
        assert!(s.blob(&id(3)).unwrap().is_some());
        assert!(!stray.exists());
        assert!(live.iter().all(|p| p.exists()), "nothing of a live upload is touched");
        assert!(!dead.exists());
    }

    #[test]
    fn errors_print_kinds_never_the_databases_text() {
        let e = StoreErr::Db("unable to open database file: /var/lib/hollow-blobd/index.sqlite".into());
        assert_eq!(e.describe(), "index error");
        assert_eq!(StoreErr::Io(std::io::ErrorKind::NotFound).describe(), "NotFound");
    }

    #[test]
    fn a_crash_between_the_rename_and_the_row_is_repaired_at_start() {
        let root = test_root("crash");
        let mut s = Store::open(&root, 10_000).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        // Files renamed into place, no row yet: the crash.
        let orphan = blob_path(s.root(), &id(2));
        fs::create_dir_all(orphan.parent().unwrap()).unwrap();
        fs::write(&orphan, vec![0u8; 50]).unwrap();
        fs::write(idx_path(&orphan), [0u8]).unwrap();
        drop(s);
        let mut s = Store::open(&root, 10_000).unwrap();
        s.startup().unwrap();
        assert!(!orphan.exists() && !idx_path(&orphan).exists(), "no bytes outside the quota after a restart");
        assert!(s.blob(&id(1)).unwrap().is_some());
    }

    #[test]
    fn the_atomic_write_temp_is_named_after_its_target() {
        let root = test_root("atomic");
        let s = Store::open(&root, 10_000).unwrap();
        let target = s.tmp_path(&up(3), "idx");
        write_atomic(&target, b"abc").unwrap();
        assert_eq!(fs::read(&target).unwrap(), b"abc");
        let names = read_dir_names(&root.join("tmp")).unwrap();
        assert_eq!(names, vec![format!("{}.idx", hex::encode(up(3)))], "the temporary name is gone after the rename");
    }

    /// What a full node does for one large upload: a bounded number of blobs and one commit
    /// a step, the oldest first, never over the quota on the way.
    #[test]
    fn a_large_upload_makes_room_in_steps_of_one_commit_each() {
        let mut s = Store::open(&test_root("steps"), 20_000).unwrap();
        fill(&mut s, 0..200, 100);
        let commits = Arc::new(AtomicU64::new(0));
        let c = commits.clone();
        s.db.commit_hook(Some(move || {
            c.fetch_add(1, Ordering::Relaxed);
            false
        }))
        .unwrap();
        let a = ask(900, 19_000);
        let mut steps = Vec::new();
        loop {
            commits.store(0, Ordering::Relaxed);
            let step = s.reserve_step(&a).unwrap();
            steps.push((step.evicted, commits.load(Ordering::Relaxed)));
            assert_counted(&s);
            let (used, reserved) = s.used_reserved().unwrap();
            assert!(used + reserved <= 20_000);
            if step.reserved {
                break;
            }
        }
        // The last step also writes the reservation.
        assert_eq!(steps, [(64, 1), (64, 1), (62, 2)]);
        let t = s.totals().unwrap();
        assert_eq!((t.used, t.reserved, t.blobs, t.evicted, t.oldest_upload), (1_000, 19_000, 10, 190, Some(T0 + 190)));
    }

    /// Two uploads take turns at a full node: neither counts on room the other has taken, and
    /// no more is evicted than the uploads that got in needed.
    #[test]
    fn two_uploads_making_room_at_once_never_pass_the_quota() {
        for (each, evicted) in [(12_000, 120), (9_000, 180)] {
            let mut s = Store::open(&test_root("race"), 20_000).unwrap();
            fill(&mut s, 0..200, 100);
            let asks = [ask(900, each), ask(901, each)];
            let mut got: [Option<Result<(), StoreErr>>; 2] = [None, None];
            while got.iter().any(Option::is_none) {
                for (a, got) in asks.iter().zip(got.iter_mut()).filter(|(_, g)| g.is_none()) {
                    match s.reserve_step(a) {
                        Ok(Step { reserved: false, .. }) => {}
                        r => *got = Some(r.map(|_| ())),
                    }
                    assert_counted(&s);
                    let (used, reserved) = s.used_reserved().unwrap();
                    assert!(used + reserved <= 20_000);
                }
            }
            let fits = 2 * each <= 20_000;
            assert_eq!(got.iter().filter(|g| **g == Some(Ok(()))).count(), if fits { 2 } else { 1 });
            assert!(fits || got.contains(&Some(Err(StoreErr::NoRoom))));
            assert_eq!(s.totals().unwrap().evicted, evicted);
        }
    }

    /// A node killed after a step (its files gone or, killed before it removed them, still
    /// there) counts right at its next start, holds no byte outside the quota, and the upload
    /// asked for again gets its room.
    #[test]
    fn a_node_killed_between_two_steps_comes_back_counted_right() {
        for files_gone in [true, false] {
            let mut s = Store::open(&test_root("kill"), 10_000).unwrap();
            for n in 0..100 {
                put(&mut s, n, 100, T0 + n).unwrap();
            }
            let killed = test_root("killed");
            if !files_gone {
                copy_dir(&s.root().join("blobs"), &killed.join("blobs"));
            }
            let a = ask(900, 9_000);
            assert_eq!(s.reserve_step(&a).unwrap(), Step { evicted: 64, reserved: false });
            let index: Vec<_> = read_dir_names(s.root()).unwrap().into_iter().filter(|n| n.starts_with("index.sqlite") && !n.ends_with("-shm")).collect();
            for n in &index {
                fs::create_dir_all(&killed).unwrap();
                fs::copy(s.root().join(n), killed.join(n)).unwrap();
            }
            if files_gone {
                copy_dir(&s.root().join("blobs"), &killed.join("blobs"));
            }
            let mut s = Store::open(&killed, 10_000).unwrap();
            assert_counted(&s);
            assert_eq!(s.startup().unwrap(), (0, if files_gone { 0 } else { 128 }));
            assert_counted(&s);
            assert_eq!(s.used_reserved().unwrap(), (3_600, 0));
            assert_eq!(bytes_under(&killed.join("blobs")), 3_600 - 36 * UPLOADER_COST);
            while !s.reserve_step(&a).unwrap().reserved {}
            assert_eq!(s.used_reserved().unwrap(), (1_000, 9_000));
        }
    }

    /// The index as hollow-blobd made it before the totals.
    const OLD_INDEX: &str = "PRAGMA journal_mode=WAL;
         CREATE TABLE IF NOT EXISTS blobs(
           id BLOB PRIMARY KEY, size INTEGER NOT NULL, files INTEGER NOT NULL, uploaded_at INTEGER NOT NULL,
           upload_day INTEGER NOT NULL, last_read_day INTEGER NOT NULL DEFAULT 0,
           uploader BLOB NOT NULL) WITHOUT ROWID;
         CREATE INDEX IF NOT EXISTS blobs_evict ON blobs(upload_day, last_read_day, uploaded_at, id);
         CREATE TABLE IF NOT EXISTS uploaders(
           id BLOB NOT NULL, device BLOB NOT NULL, PRIMARY KEY(id, device)) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS reservations(
           upload BLOB PRIMARY KEY, blob_id BLOB NOT NULL, uploader BLOB NOT NULL,
           bytes INTEGER NOT NULL, kind INTEGER NOT NULL, total INTEGER NOT NULL,
           parts BLOB NOT NULL, created_at INTEGER NOT NULL, last_activity INTEGER NOT NULL) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS reservation_keys(
           key TEXT NOT NULL, upload BLOB NOT NULL, PRIMARY KEY(key, upload)) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS usage(
           key TEXT NOT NULL, day INTEGER NOT NULL, bytes INTEGER NOT NULL, writes INTEGER NOT NULL,
           PRIMARY KEY(key, day)) WITHOUT ROWID;
         CREATE TABLE IF NOT EXISTS kv(k TEXT PRIMARY KEY, v BLOB NOT NULL);";

    /// An index without totals is counted once as it opens; the older build that made it still
    /// opens it afterwards, and what that build writes is counted too.
    #[test]
    fn an_older_index_opens_counted_and_stays_counted_under_the_older_build() {
        let root = test_root("oldindex");
        fs::create_dir_all(&root).unwrap();
        let old = |sql: &str| {
            let db = Connection::open(root.join("index.sqlite")).unwrap();
            db.execute_batch(OLD_INDEX).unwrap();
            db.execute_batch(sql).unwrap();
        };
        old("INSERT INTO blobs VALUES(x'01', 164, 100, 5, 0, 0, x'05'), (x'02', 228, 100, 6, 0, 0, x'05');
             INSERT INTO uploaders VALUES(x'01', x'05'), (x'02', x'05'), (x'02', x'06');
             INSERT INTO reservations VALUES(x'09', x'03', x'05', 300, 1, 236, x'00', 7, 7);");
        let s = Store::open(&root, 10_000).unwrap();
        assert_eq!(s.used_reserved().unwrap(), (392, 300));
        assert_eq!(s.totals().unwrap().blobs, 2);
        assert_counted(&s);
        drop(s);
        old("INSERT INTO reservations VALUES(x'0a', x'04', x'05', 264, 0, 200, x'', 8, 8), (x'0b', x'08', x'05', 90, 0, 26, x'', 8, 8);
             INSERT OR IGNORE INTO blobs VALUES(x'04', 264, 200, 8, 0, 0, x'05');
             INSERT OR IGNORE INTO blobs VALUES(x'04', 999, 935, 8, 0, 0, x'05');
             INSERT INTO uploaders VALUES(x'04', x'05'), (x'01', x'07');
             DELETE FROM reservations WHERE upload = x'0a';
             UPDATE blobs SET size = size + 64 WHERE id = x'01';
             UPDATE blobs SET last_read_day = 3 WHERE id = x'01';
             DELETE FROM uploaders WHERE id = x'02';
             DELETE FROM blobs WHERE id = x'02';");
        let s = Store::open(&root, 10_000).unwrap();
        assert_eq!(s.used_reserved().unwrap(), (492, 390), "not counted again at open, and right all the same");
        assert_eq!(s.totals().unwrap().blobs, 2);
        assert_counted(&s);
    }

    /// Totals that are off (a repair by hand) are set right by the reconcile, and at once where
    /// they cannot be a sum at all.
    #[test]
    fn the_reconcile_corrects_the_running_totals() {
        let mut s = Store::open(&test_root("drift"), 10_000).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        s.reserve(&up(2), &id(2), &DEV, 200, Kind::Multipart, 200, 1, T0, &[]).unwrap();
        for broken in [
            "UPDATE totals SET bytes = 7, items = 9",
            "UPDATE totals SET items = 0 WHERE k = 'blobs'",
            "UPDATE totals SET bytes = 0 WHERE k = 'reservations'",
            "DELETE FROM totals",
        ] {
            s.db.execute_batch(broken).unwrap();
            assert_eq!(s.reconcile().unwrap(), (0, 0));
            assert_counted(&s);
        }
        for broken in ["UPDATE totals SET bytes = -1 WHERE k = 'blobs'", "UPDATE totals SET items = -1", "DELETE FROM totals"] {
            s.db.execute_batch(broken).unwrap();
            assert_eq!(s.used_reserved().unwrap(), (100, 264), "{broken}");
            assert_counted(&s);
        }
    }

    /// A later build that makes a table anew loses its triggers: the next open puts them back
    /// and counts what they missed.
    #[test]
    fn an_index_that_lost_its_triggers_is_whole_again_at_the_next_open() {
        for lost in ["blobs_in", "blobs_out", "blobs_sized", "reservations_in", "reservations_out"] {
            let root = test_root("lost");
            let mut s = Store::open(&root, 10_000).unwrap();
            fill(&mut s, 0..3, 100);
            s.reserve_step(&ask(10, 100)).unwrap();
            s.db.execute_batch(&format!("DROP TRIGGER {lost}")).unwrap();
            let write = |s: &mut Store, n: u64| {
                fill(s, n..n + 2, 100);
                s.leave_uploaders(&id(n), &DEV).unwrap();
                s.add_uploader(&id(n + 1), &[9; 32]).unwrap();
                s.reserve_step(&ask(n + 5, 100)).unwrap();
                s.release(&up(n)).unwrap();
            };
            write(&mut s, 10);
            drop(s);
            let mut s = Store::open(&root, 10_000).unwrap();
            assert_counted(&s);
            write(&mut s, 15);
            assert_counted(&s);
        }
    }

    /// An upload its writer's budget refuses costs nobody a file, on a full node too.
    #[test]
    fn a_writer_over_its_budget_evicts_nobody() {
        let mut s = Store::open(&test_root("spent"), 20_000).unwrap();
        let dev = budget("d:a", 1_000, 100);
        s.reserve(&up(300), &id(300), &DEV, 600, Kind::Multipart, 600, 1, T0, &[dev.clone()]).unwrap();
        fill(&mut s, 0..193, 100);
        assert_eq!(s.used_reserved().unwrap(), (19_300, 664), "premise: 36 bytes free");
        for (now, refused) in [(T0, StoreErr::DailyBytes), (T0 + DAY, StoreErr::Outstanding)] {
            let a = Ask { now, budgets: vec![dev.clone()], ..ask(301, 500) };
            assert_eq!(s.reserve_step(&a), Err(refused));
            let t = s.totals().unwrap();
            assert_eq!((t.blobs, t.evicted), (193, 0), "nothing of anyone's went");
        }
    }

    /// One change is one commit, so no crash finds half of it.
    #[test]
    fn every_change_of_the_store_is_one_commit() {
        let mut s = Store::open(&test_root("commits"), 10_000).unwrap();
        let commits = Arc::new(AtomicU64::new(0));
        let c = commits.clone();
        s.db.commit_hook(Some(move || {
            c.fetch_add(1, Ordering::Relaxed);
            false
        }))
        .unwrap();
        let one = |what: &str, s: &mut Store, f: &dyn Fn(&mut Store)| {
            commits.store(0, Ordering::Relaxed);
            f(s);
            assert_eq!(commits.load(Ordering::Relaxed), 1, "{what}");
        };
        let keyed = |n: u64| Ask { budgets: vec![budget("s", 100_000, 9)], ..ask(n, 100) };
        let temps = |s: &Store, n: u64| {
            fs::write(s.tmp_path(&up(n), "part"), [0u8; 35]).unwrap();
            fs::write(s.tmp_path(&up(n), "idx"), [0u8]).unwrap();
        };
        one("a reservation", &mut s, &|s| assert!(s.reserve_step(&keyed(1)).unwrap().reserved));
        temps(&s, 1);
        one("a commit", &mut s, &|s| s.commit(&up(1), T0).unwrap());
        one("another uploader", &mut s, &|s| assert_eq!(s.add_uploader(&id(1), &[9; 32]).unwrap(), Join::Joined));
        one("one that leaves", &mut s, &|s| assert_eq!(s.leave_uploaders(&id(1), &[9; 32]).unwrap(), Leave::Left));
        s.reserve_step(&Ask { blob: id(1), uploader: [8; 32], ..keyed(2) }).unwrap();
        temps(&s, 2);
        one("a commit that joins", &mut s, &|s| s.commit(&up(2), T0).unwrap());
        s.leave_uploaders(&id(1), &DEV).unwrap();
        one("the last that leaves", &mut s, &|s| assert_eq!(s.leave_uploaders(&id(1), &[8; 32]).unwrap(), Leave::Deleted));
        s.reserve_step(&keyed(3)).unwrap();
        one("a release", &mut s, &|s| s.release(&up(3)).unwrap());
    }

    /// A commit the disk refuses changes nothing: rows, totals and files are all still there.
    #[test]
    fn a_change_that_fails_to_commit_removes_no_file() {
        let mut s = Store::open(&test_root("rollback"), 300).unwrap();
        for n in 0..3 {
            put(&mut s, n, 100, T0 + n).unwrap();
        }
        let files = bytes_under(&s.root().join("blobs"));
        s.db.commit_hook(Some(|| true)).unwrap();
        assert!(matches!(s.reserve_step(&ask(9, 200)), Err(StoreErr::Db(_))));
        assert!(matches!(s.leave_uploaders(&id(2), &DEV), Err(StoreErr::Db(_))));
        assert_eq!(bytes_under(&s.root().join("blobs")), files);
        assert_eq!(s.used_reserved().unwrap(), (300, 0));
        assert_counted(&s);
        s.db.commit_hook(None::<fn() -> bool>).unwrap();
        assert_eq!(s.leave_uploaders(&id(2), &DEV).unwrap(), Leave::Deleted, "and it works once the disk does");
    }

    /// One file that cannot be removed fails the step, and the others of the step still go.
    #[test]
    fn an_eviction_removes_every_file_it_can() {
        let mut s = Store::open(&test_root("stuck"), 300).unwrap();
        for n in 0..3 {
            put(&mut s, n, 100, T0 + n).unwrap();
        }
        let stuck = s.blob_path(&id(0));
        fs::remove_file(&stuck).unwrap();
        fs::create_dir(&stuck).unwrap();
        assert!(matches!(s.reserve_step(&ask(9, 300)), Err(StoreErr::Io(_))));
        assert!(!s.blob_path(&id(1)).exists() && !s.blob_path(&id(2)).exists());
        assert_counted(&s);
    }

    /// A single PUT whose request was dropped holds its space two hours, not until a restart.
    #[test]
    fn a_single_put_nobody_released_is_let_go_after_two_hours() {
        let mut s = Store::open(&test_root("single"), 1_000).unwrap();
        s.reserve_step(&ask(1, 100)).unwrap();
        assert!(s.stale_uploads(T0 + SINGLE_LIFE_S).unwrap().is_empty());
        let stale = s.stale_uploads(T0 + SINGLE_LIFE_S + 1).unwrap();
        assert_eq!(stale, vec![up(1)]);
        s.release(&stale[0]).unwrap();
        assert_eq!(s.used_reserved().unwrap(), (0, 0));
        let longest = crate::http::body_budget(crate::http::SINGLE_PUT_MAX, crate::http::BODY_IDLE).as_secs();
        assert!(SINGLE_LIFE_S > 4 * longest, "a live one is never taken");
    }

    #[test]
    fn stale_uploads_go_in_steps() {
        let mut s = Store::open(&test_root("stalesteps"), 100_000).unwrap();
        for n in 0..70 {
            s.reserve_step(&ask(n, 100)).unwrap();
        }
        let first = s.stale_uploads(T0 + DAY).unwrap();
        assert_eq!(first.len(), ABORT_STEP);
        for u in &first {
            s.release(u).unwrap();
        }
        assert_eq!(s.stale_uploads(T0 + DAY).unwrap().len(), 6);
    }

    /// The steps SQLite takes for `f`: the rows and statements it touches, never the time.
    fn sqlite_steps<T>(s: &mut Store, f: impl FnOnce(&mut Store) -> T) -> u64 {
        let n = Arc::new(AtomicU64::new(0));
        let c = n.clone();
        s.db.progress_handler(
            1,
            Some(move || {
                c.fetch_add(1, Ordering::Relaxed);
                false
            }),
        )
        .unwrap();
        f(s);
        s.db.progress_handler(0, None::<fn() -> bool>).unwrap();
        n.load(Ordering::Relaxed)
    }

    #[test]
    fn a_request_costs_the_index_no_more_on_a_node_of_many_blobs() {
        let cost = |blobs: u64| {
            let mut s = Store::open(&test_root("cost"), blobs * 100).unwrap();
            fill(&mut s, 0..blobs, 100);
            let (new, held) = (1_000_000, blobs / 2);
            let evicting = sqlite_steps(&mut s, |s| s.reserve_step(&ask(new, 100)).map(|r| assert_eq!((r.evicted, r.reserved), (1, true))).unwrap());
            fs::write(s.tmp_path(&up(new), "part"), [0u8; 35]).unwrap();
            fs::write(s.tmp_path(&up(new), "idx"), [0u8]).unwrap();
            [
                ("an upload that evicts one", evicting),
                ("its commit", sqlite_steps(&mut s, |s| s.commit(&up(new), T0 + new).unwrap())),
                ("a second uploader", sqlite_steps(&mut s, |s| assert_eq!(s.add_uploader(&id(held), &[9; 32]).unwrap(), Join::Joined))),
                ("a delete", sqlite_steps(&mut s, |s| assert_eq!(s.leave_uploaders(&id(new), &DEV).unwrap(), Leave::Deleted))),
                ("a read", sqlite_steps(&mut s, |s| s.touch_read(&id(held), T0).unwrap())),
                ("a status", sqlite_steps(&mut s, |s| s.totals().unwrap())),
                ("a reservation with room", sqlite_steps(&mut s, |s| assert!(s.reserve_step(&ask(new + 1, 100)).unwrap().reserved))),
                ("its release", sqlite_steps(&mut s, |s| s.release(&up(new + 1)).unwrap())),
            ]
        };
        for ((what, few), (_, many)) in cost(20).into_iter().zip(cost(3_000)) {
            assert!(few > 0 && many <= few + few / 4, "{what}: {few} steps beside 20 blobs, {many} beside 3000");
        }
    }

    /// After the operator lowered the quota: an entry that fits only without its own blob
    /// is refused, and the others stay.
    #[test]
    fn a_join_that_cannot_fit_evicts_nobody() {
        let root = test_root("joinfit");
        let mut s = Store::open(&root, 1_000).unwrap();
        put(&mut s, 1, 100, T0).unwrap();
        put(&mut s, 2, 100, T0).unwrap();
        drop(s);
        let mut s = Store::open(&root, 150).unwrap();
        assert_eq!(s.add_uploader(&id(1), &[9; 32]), Err(StoreErr::NoRoom));
        assert!(s.blob(&id(2)).unwrap().is_some());
    }

    /// The operator lowered the quota under a full node: a join makes its room in steps too.
    #[test]
    fn a_join_makes_room_in_steps() {
        let root = test_root("joinsteps");
        let mut s = Store::open(&root, 20_000).unwrap();
        fill(&mut s, 0..200, 100);
        drop(s);
        let mut s = Store::open(&root, 10_000).unwrap();
        assert_eq!(s.add_uploader(&id(0), &[9; 32]).unwrap(), Join::MakingRoom);
        assert_eq!(s.totals().unwrap().evicted, 64);
        assert_eq!(s.add_uploader(&id(0), &[9; 32]).unwrap(), Join::Joined);
        assert_eq!(s.totals().unwrap().evicted, 101);
        assert!(s.is_uploader(&id(0), &[9; 32]).unwrap());
        assert_counted(&s);
    }

    proptest::proptest! {
        #![proptest_config(proptest::prelude::ProptestConfig::with_cases(24))]
        /// Whatever the writers do in whatever order, the running totals are the sums of the
        /// rows and stay inside the quota.
        #[test]
        fn the_running_totals_are_the_sums_after_any_run_of_writers(
            ops in proptest::collection::vec((0u8..11, 0u64..6, 1u64..400), 1..60),
        ) {
            let root = test_root("totals");
            let mut s = Store::open(&root, 1500).unwrap();
            let (mut seq, mut open) = (100u64, Vec::<u64>::new());
            for (i, (op, which, size)) in ops.into_iter().enumerate() {
                let now = T0 + i as u64 * 3600;
                let pick = which as usize % open.len().max(1);
                match op {
                    0..=3 => {
                        seq += 1;
                        let kind = if op == 0 { Kind::Single } else { Kind::Multipart };
                        let a = Ask { upload: up(seq), blob: id(which), uploader: [size as u8; 32], files: size, kind, total: size, parts: 1, now, budgets: vec![budget("s", 100_000, 9)] };
                        if s.reserve_step(&a).is_ok_and(|r| r.reserved) {
                            fs::write(s.tmp_path(&up(seq), "part"), vec![0u8; size as usize - 1]).unwrap();
                            fs::write(s.tmp_path(&up(seq), "idx"), [0u8]).unwrap();
                            open.push(seq);
                        }
                    }
                    4 | 5 if !open.is_empty() => {
                        let u = open.remove(pick);
                        if s.commit(&up(u), now).is_err() {
                            s.release(&up(u)).unwrap();
                        }
                    }
                    6 if !open.is_empty() => s.release(&up(open.remove(pick))).unwrap(),
                    7 => { let _ = s.add_uploader(&id(which), &[size as u8; 32]); }
                    8 => {
                        let first = s.blob(&id(which)).unwrap().map_or(DEV, |b| b.uploader);
                        s.leave_uploaders(&id(which), &first).unwrap();
                    }
                    9 => {
                        for u in s.stale_uploads(now).unwrap() {
                            s.release(&u).unwrap();
                        }
                    }
                    10 if size % 3 == 0 => {
                        remove_if_present(&s.blob_path(&id(which))).unwrap();
                        s.reconcile().unwrap();
                    }
                    10 if size % 3 == 1 => {
                        s.set_quota(size * 3).unwrap();
                        s.set_quota(1500).unwrap();
                    }
                    10 => {
                        drop(s);
                        s = Store::open(&root, 1500).unwrap();
                        assert_counted(&s);
                        s.startup().unwrap();
                    }
                    _ => {}
                }
                open.retain(|u| s.reservation(&up(*u)).unwrap().is_some());
                assert_counted(&s);
                let (used, reserved) = s.used_reserved().unwrap();
                proptest::prop_assert!(used + reserved <= 1500);
            }
        }

        /// Concurrent reserves from many threads never take the node past its quota,
        /// and every granted reservation is accounted.
        #[test]
        fn quota_holds_under_concurrent_reserves(
            sizes in proptest::collection::vec(1u64..400, 8..48),
            quota in 200u64..2000,
            commits in proptest::collection::vec(proptest::bool::ANY, 48),
        ) {
            let s = Arc::new(Mutex::new(Store::open(&test_root("prop"), quota).unwrap()));
            let granted = Arc::new(Mutex::new(Vec::new()));
            let threads: Vec<_> = sizes.iter().enumerate().map(|(i, &size)| {
                let s = s.clone();
                let granted = granted.clone();
                let commit = commits[i];
                std::thread::spawn(move || {
                    let mut st = s.lock().unwrap();
                    let i = i as u64;
                    let r = st.reserve(&up(i), &id(i), &DEV, size, Kind::Single, size, 0, T0 + i, &[]);
                    let t = st.totals().unwrap();
                    assert!(t.used + t.reserved <= quota, "over quota: {t:?}");
                    match r {
                        Ok(_) => {
                            granted.lock().unwrap().push((i, size));
                            if commit {
                                fs::write(st.tmp_path(&up(i), "part"), vec![0u8; size as usize - 1]).unwrap();
                                fs::write(st.tmp_path(&up(i), "idx"), [0u8]).unwrap();
                                st.commit(&up(i), T0 + i).unwrap();
                            }
                        }
                        Err(StoreErr::TooLarge) => assert!(size + UPLOADER_COST > quota),
                        // Only space other uploads hold can refuse a fitting blob; stored blobs evict.
                        Err(StoreErr::NoRoom) => assert!(t.reserved + size + UPLOADER_COST > quota, "NoRoom with room: {t:?}"),
                        Err(e) => panic!("unexpected {e:?}"),
                    }
                })
            }).collect();
            for t in threads { t.join().unwrap(); }
            let st = s.lock().unwrap();
            let t = st.totals().unwrap();
            proptest::prop_assert!(t.used + t.reserved <= quota);
            // Every granted, uncommitted reservation is still held; committed ones are stored or evicted.
            for &(i, size) in granted.lock().unwrap().iter() {
                if let Some(r) = st.reservation(&up(i)).unwrap() {
                    proptest::prop_assert_eq!(r.bytes, size + UPLOADER_COST);
                }
            }
            let held: u64 = granted.lock().unwrap().iter()
                .filter_map(|&(i, _)| st.reservation(&up(i)).unwrap()).map(|r| r.bytes).sum();
            proptest::prop_assert_eq!(held, t.reserved);
        }

        /// The eviction order is exactly (upload day, last read day, upload time, id).
        #[test]
        fn eviction_order_matches_the_model(
            blobs in proptest::collection::vec((0u64..4, 0u64..3600, proptest::option::of(0u64..4)), 2..12),
        ) {
            let n = blobs.len() as u64;
            let mut s = Store::open(&test_root("order"), 100 * n).unwrap();
            let mut model = Vec::new();
            for (i, &(day, sec, read)) in blobs.iter().enumerate() {
                let i = i as u64;
                let at = T0 - T0 % DAY + day * DAY + sec;
                put(&mut s, i, 100, at).unwrap();
                let read_day = read.map(|r| day_of(at) + r).unwrap_or(0);
                if read.is_some() { s.touch_read(&id(i), read_day * DAY).unwrap(); }
                model.push((day_of(at), read_day, at, id(i).0, i));
            }
            model.sort();
            let mut order = Vec::new();
            while s.evict(1, None).unwrap().0 == 1 {
                let left: Vec<u64> = (0..n).filter(|&i| s.blob(&id(i)).unwrap().is_some()).collect();
                let gone = model.iter().map(|m| m.4).find(|i| !left.contains(i) && !order.contains(i)).unwrap();
                order.push(gone);
            }
            let expected: Vec<u64> = model.iter().map(|m| m.4).collect();
            proptest::prop_assert_eq!(order, expected);
        }
    }
}
