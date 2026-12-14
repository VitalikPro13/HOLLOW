//! T4: what a device keeps of its channels' history. Two bounds below which rows are
//! refused and pruned: this device's HISTORY WINDOW (Settings > Storage, never synced)
//! and a server's MESSAGE RETENTION (the Owner's CRDT setting, mirrored here by the
//! node's maintenance tick).
//!
//! Neither is a floor: no cleared ids, no counts, nothing a clear remembers. Both leave a
//! stored MARK (`channel_window_marks.kept_from`) where they dropped or refused a row, or
//! where a fill stopped at them; while active, retention's arm also binds from the policy.
//! The mark and the arm are arms of `channel_held_from`, so the device vouches only from
//! where it still holds every row; a wider window, or a retention lifted or lengthened,
//! turns the marks into holes (R-CH-18). Both are day-aligned so members whose clocks
//! differ by minutes vouch from the same row. Retention never removes a row this device
//! held when it first saw the server on 0.15 (`server_retention_seen.seen_row`, row ids
//! never repeat).

use std::sync::atomic::{AtomicI64, Ordering};

use rusqlite::{params, Connection, OptionalExtension};

use super::{collect_rows, ddl, in_write_tx, ClearedHistory, MessageStore, PacedTurns, PartialPrune, PrunedSpan, CLEAR_BATCH_DELETE, DAY_MS};

/// `app_settings` key of this device's window, in days.
pub(crate) const HISTORY_WINDOW_KEY: &str = "history_window_days";
/// The windows a device may keep; any other stored value reads as no window.
pub const WINDOW_CHOICES: [u32; 4] = [7, 30, 90, 365];
/// A row this much older than the window still lands (a late copy); the next prune takes it.
pub(crate) const KEEP_GRACE_MS: i64 = DAY_MS;

/// How far under a window mark a clear's floor keeps a channel from being peeked.
pub(crate) const CLEAR_NEAR_MARK_MS: i64 =
    crate::node::crypto_handler::MAX_FUTURE_SKEW_MS + crate::crdt::hlc::MAX_DRIFT_MS as i64 + KEEP_GRACE_MS;
/// The newest timestamp of a row from another identity the one insert stored in this
/// process run: a clock near real time even when ours jumped ahead.
static PEER_NOW: AtomicI64 = AtomicI64::new(i64::MIN);

/// Only a row dated within what an honest sender can stamp counts: one member's
/// future-dated post would otherwise keep [`clock_trusted`] true for the whole run.
pub(super) fn saw_peer_row(ts: i64) {
    if ts <= crate::node::frame_auth::stored_stamp_limit(crate::node::frame_auth::now_ms()) {
        PEER_NOW.fetch_max(ts, Ordering::Relaxed);
    }
}

pub(crate) fn peer_now() -> i64 {
    PEER_NOW.load(Ordering::Relaxed)
}

/// Trust our clock from here on in this test process (as a peer's row near `now` would).
#[cfg(test)]
pub(crate) fn trust_clock_for_test(now: i64) {
    saw_peer_row(now);
}

fn day_start(now: i64) -> i64 {
    now.div_euclid(DAY_MS).saturating_mul(DAY_MS)
}

/// The window's bound W: rows older are pruned, rows older than W less the grace refused.
pub(crate) fn window_bound(now: i64, days: u32) -> i64 {
    day_start(now).saturating_sub(i64::from(days).saturating_mul(DAY_MS))
}

/// A retention policy's arm A: rows from its `since` up to A go.
pub(crate) fn retention_arm(now: i64, days: u32) -> i64 {
    window_bound(now, days).saturating_sub(KEEP_GRACE_MS)
}

/// Whether a prune may run: our clock is no more than a day past the newest row another
/// identity sent us this run. None yet = wait (a skipped prune only delays).
pub(crate) fn clock_trusted(now: i64, peer_now: i64) -> bool {
    peer_now != i64::MIN && now <= peer_now.saturating_add(DAY_MS)
}

pub(super) fn create(conn: &Connection) -> Result<(), String> {
    ddl(conn, "channel_window_marks table",
        "CREATE TABLE IF NOT EXISTS channel_window_marks (
            server_id  TEXT    NOT NULL,
            channel_id TEXT    NOT NULL,
            kept_from  INTEGER NOT NULL,
            PRIMARY KEY (server_id, channel_id)
        ) WITHOUT ROWID")?;
    // First sight of a server on 0.15: never updated, kept across leave and rejoin.
    ddl(conn, "server_retention_seen table",
        "CREATE TABLE IF NOT EXISTS server_retention_seen (
            server_id TEXT    PRIMARY KEY,
            seen_ms   INTEGER NOT NULL,
            seen_row  INTEGER NOT NULL
        ) WITHOUT ROWID")?;
    ddl(conn, "server_retention table",
        "CREATE TABLE IF NOT EXISTS server_retention (
            server_id TEXT    PRIMARY KEY,
            since_ms  INTEGER NOT NULL,
            days      INTEGER NOT NULL
        ) WITHOUT ROWID")
}

/// What a channel refuses at `now`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct KeepBounds {
    /// Rows older than this are refused: the window less its grace.
    pub(crate) window_refuses_below: Option<i64>,
    /// Rows in `[since, arm)` are refused: the server's retention while active.
    pub(crate) band: Option<(i64, i64)>,
}

/// Which arm of `channel_held_from` is the highest.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum HeldArm {
    Floor,
    Hole,
    /// The window's stored mark or the server's retention arm.
    Keep,
}

/// Raise a channel's mark to `m` and lift its check's start with it (one transaction
/// with the caller's write).
pub(super) fn raise_window_mark(conn: &Connection, server_id: &str, channel_id: &str, m: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "INSERT INTO channel_window_marks (server_id, channel_id, kept_from) VALUES (?1, ?2, ?3)
         ON CONFLICT(server_id, channel_id) DO UPDATE SET kept_from = MAX(kept_from, excluded.kept_from)",
    )?
    .execute(params![server_id, channel_id, m])?;
    lift_check(conn, server_id, Some(channel_id), m)
}

/// A check never states rows below what the device still holds.
fn lift_check(conn: &Connection, server_id: &str, channel_id: Option<&str>, m: i64) -> rusqlite::Result<()> {
    conn.prepare_cached(
        "UPDATE channel_history_known SET top_ts = MAX(top_ts, ?3)
         WHERE server_id = ?1 AND (?2 IS NULL OR channel_id = ?2) AND source = 'check'",
    )?
    .execute(params![server_id, channel_id, m])
    .map(|_| ())
}

/// How far down a peek of a channel may go: rows at or above `lower` (T5).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct PeekFloor {
    pub(crate) lower: i64,
    pub(crate) bound: crate::node::history_peek::PeekBound,
    /// What an Older ask may name as its lower end: the retention arm (a server's own
    /// policy) less one, else -1. Never the clear's floor: a responder must not learn
    /// that or where this device cleared (wiki §65, R-CH-10); the clear is enforced here.
    pub(crate) since: i64,
}

/// A window change, for the FFI.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct WindowChange {
    pub narrowed: bool,
    pub widened: bool,
}

impl MessageStore {
    /// This device's history window in days, `None` = keep everything.
    pub fn history_window_days(&self) -> Option<u32> {
        let v: Option<String> = self
            .conn
            .prepare_cached("SELECT value FROM app_settings WHERE key = ?1")
            .and_then(|mut s| s.query_row([HISTORY_WINDOW_KEY], |r| r.get(0)).optional())
            .ok()
            .flatten();
        v.and_then(|v| v.parse::<u32>().ok()).filter(|d| WINDOW_CHOICES.contains(d))
    }

    /// The retention band `[since, arm)` of `server_id` at `now`, while active.
    pub(crate) fn retention_band(&self, server_id: &str, now: i64) -> Option<(i64, i64)> {
        let (since, days): (i64, i64) = self
            .conn
            .prepare_cached("SELECT since_ms, days FROM server_retention WHERE server_id = ?1")
            .and_then(|mut s| s.query_row([server_id], |r| Ok((r.get(0)?, r.get(1)?))).optional())
            .ok()
            .flatten()?;
        let arm = retention_arm(now, u32::try_from(days).ok()?);
        (arm > since).then_some((since, arm))
    }

    pub(crate) fn keep_bounds(&self, server_id: &str, now: i64) -> KeepBounds {
        KeepBounds {
            window_refuses_below: self.history_window_days().map(|d| window_bound(now, d).saturating_sub(KEEP_GRACE_MS)),
            band: self.retention_band(server_id, now),
        }
    }

    /// The window's stored mark of a channel.
    pub fn window_mark(&self, server_id: &str, channel_id: &str) -> Option<i64> {
        self.conn
            .prepare_cached("SELECT kept_from FROM channel_window_marks WHERE server_id = ?1 AND channel_id = ?2")
            .and_then(|mut s| s.query_row(params![server_id, channel_id], |r| r.get(0)).optional())
            .ok()
            .flatten()
    }

    /// The keep arm of `channel_held_from`: the stored mark or the retention arm.
    pub(super) fn keep_arm(&self, server_id: &str, channel_id: &str, now: i64) -> Option<i64> {
        let band = self.retention_band(server_id, now).map(|(_, arm)| arm);
        self.window_mark(server_id, channel_id).max(band)
    }

    /// Whether a server's channels keep less because of its retention rather than this
    /// device's window: the retention is active and refuses at least as much.
    pub(super) fn keep_by_retention(&self, server_id: &str, now: i64) -> bool {
        let Some((_, arm)) = self.retention_band(server_id, now) else { return false };
        self.history_window_days().is_none_or(|d| arm >= window_bound(now, d).saturating_sub(KEEP_GRACE_MS))
    }

    /// The lowest point a fill or tail of this channel asks down to: the window's bound or
    /// the retention arm, whichever is higher.
    pub(crate) fn keep_floor(&self, server_id: &str, now: i64) -> Option<i64> {
        let window = self.history_window_days().map(|d| window_bound(now, d));
        window.max(self.retention_band(server_id, now).map(|(_, arm)| arm))
    }

    /// Whether the window or retention is the arm a channel vouches from: its asks then
    /// name only rows from there on, whatever a clear counted.
    pub fn window_binds(&self, server_id: &str, channel_id: &str) -> bool {
        matches!(self.held_arm(server_id, channel_id), Ok(Some((_, HeldArm::Keep))))
    }

    /// Where a catch-up's change compare starts when this device holds rows below the ask's
    /// `from_row` while what it keeps binds (rows a server's retention keeps since first
    /// sight, late copies a prune has yet to take): the oldest such row. `None` with a
    /// clear (AR-39) or nothing held below.
    pub(crate) fn kept_rows_from(&self, server_id: &str, channel_id: &str, from_row: Option<i64>) -> Option<i64> {
        let r = from_row?;
        if self.channel_floor(server_id, channel_id).is_some() || !self.window_binds(server_id, channel_id) {
            return None;
        }
        self.channel_oldest_row(server_id, channel_id, i64::MIN).map(|(ts, _)| ts).filter(|ts| *ts < r)
    }

    /// Whether this device answers a change compare over rows from `k` although what it
    /// keeps binds above it: nothing but its server's retention bounds it there (no clear,
    /// no hole, no window refusing at or past `k`), so it holds every row from `k` it ever
    /// held that the same retention, applied alike on every member, did not prune.
    pub(crate) fn keeps_all_but_retention_from(&self, server_id: &str, channel_id: &str, k: i64, now: i64) -> bool {
        self.try_channel_floor(server_id, channel_id).is_ok_and(|f| f.is_none())
            && self.channel_hole(server_id, channel_id).is_none()
            // The bound itself, never less the grace: the prune takes every row below it.
            && self.history_window_days().is_none_or(|d| window_bound(now, d) <= k)
    }

    /// Whether a row at `ts` falls below what the channel keeps; a refusal raises the mark
    /// past it, so the channel never vouches for the row it lacks.
    pub(super) fn keep_refuses(&self, server_id: &str, channel_id: &str, ts: i64) -> bool {
        self.keep_refuses_at(server_id, channel_id, ts, crate::node::frame_auth::now_ms(), peer_now())
    }

    /// [`Self::keep_refuses`] at `now`. The refusal stands on our clock alone, but the mark
    /// is stored for good: it rises only while that clock is trusted, or a clock run ahead
    /// would leave the channel vouching from near real time once corrected.
    pub(crate) fn keep_refuses_at(&self, server_id: &str, channel_id: &str, ts: i64, now: i64, peer_now: i64) -> bool {
        let bounds = self.keep_bounds(server_id, now);
        let refused = bounds.window_refuses_below.is_some_and(|w| ts < w) || bounds.band.is_some_and(|(since, arm)| ts >= since && ts < arm);
        if refused
            && clock_trusted(now, peer_now)
            && let Err(e) = raise_window_mark(&self.conn, server_id, channel_id, ts.saturating_add(1))
        {
            crate::hollow_log!("[HOLLOW-STORAGE] a keep refusal kept no mark: {e}");
        }
        refused
    }

    /// Where a peek of a channel may reach down to (T5), `None` when this device may not
    /// peek it: only while its window MARK is what it vouches from, no hole open (that is
    /// T2's to fill) and no clear's floor or retention arm at or above the mark. Below
    /// those lies what a clear took or the server no longer keeps, never peeked.
    pub(crate) fn peek_floor(&self, server_id: &str, channel_id: &str, now: i64) -> Option<PeekFloor> {
        use crate::node::history_peek::PeekBound;
        self.history_window_days()?;
        let mark = self.window_mark(server_id, channel_id)?;
        if self.channel_hole(server_id, channel_id).is_some() {
            return None;
        }
        // Unreadable: no peek, never a bound read as absent.
        let floor = self.try_channel_floor(server_id, channel_id).ok()?;
        let arm = self.retention_band(server_id, now).map(|(_, arm)| arm);
        // A floor this close under the mark may have taken rows dated past it (the clear
        // takes ids stamped up to the skew past its floor) that a device without the clear
        // still holds above the mark in its grace: a peek there would ask what the other
        // never asks, and so show the clear (§65).
        if floor.is_some_and(|f| f >= mark.saturating_sub(CLEAR_NEAR_MARK_MS)) || arm.is_some_and(|a| a >= mark) {
            return None;
        }
        let cleared = floor.map(|f| f.saturating_add(1));
        let since = arm.map_or(-1, |a| a.saturating_sub(1));
        Some(match (cleared, arm) {
            (None, None) => PeekFloor { lower: i64::MIN, bound: PeekBound::None, since },
            (Some(f), Some(a)) if a > f => PeekFloor { lower: a, bound: PeekBound::Retention, since },
            (Some(f), _) => PeekFloor { lower: f, bound: PeekBound::Cleared, since },
            (None, Some(a)) => PeekFloor { lower: a, bound: PeekBound::Retention, since },
        })
    }

    /// Whether a peeked row is history this device must never show again: what it
    /// cleared (its floor and cleared ids) or what its server's retention band covers.
    /// Reads only: never the window, never a mark (`keep_refuses` raises one).
    pub(crate) fn peek_refuses(&self, server_id: &str, channel_id: &str, ts: i64, mid: &str, now: i64) -> bool {
        let floor = self
            .conn
            .prepare_cached(&format!("SELECT {}", super::floor_refuses_sql("?1", "?2", "?3", "?4")))
            .and_then(|mut s| s.query_row(params![server_id, channel_id, ts, super::cleared_id_hash(mid)], |r| r.get(0)))
            .unwrap_or(true);
        floor || self.retention_band(server_id, now).is_some_and(|(since, arm)| ts >= since && ts < arm)
    }

    /// Note a server first seen on 0.15 (no-op once noted).
    pub fn note_retention_seen(&self, server_id: &str, now: i64) -> Result<(), String> {
        self.conn
            .prepare_cached(
                "INSERT OR IGNORE INTO server_retention_seen (server_id, seen_ms, seen_row)
                 VALUES (?1, ?2, COALESCE((SELECT seq FROM sqlite_sequence WHERE name = 'channel_messages'), 0))",
            )
            .and_then(|mut s| s.execute(params![server_id, now]))
            .map(|_| ())
            .map_err(|e| format!("Failed to note a server's first sight: {e}"))
    }

    /// Mirror a server's message retention: `Some((since_ms, days))`, or `None` for
    /// permanent or a value this build cannot read. A policy lifted or lengthened turns
    /// each mark of the server's channels into a hole, in the same transaction, as a wider
    /// window does: rows its prunes took are fetched again, never vouched for.
    pub fn set_server_retention(&self, server_id: &str, policy: Option<(i64, u32)>) -> Result<(), String> {
        let now = crate::node::frame_auth::now_ms();
        let old_arm = self.retention_band(server_id, now).map(|(_, arm)| arm);
        let new_arm = policy.and_then(|(since, days)| Some(retention_arm(now, days)).filter(|arm| *arm > since));
        let lowered = old_arm.is_some_and(|old| new_arm.is_none_or(|new| new < old));
        let widen: Vec<(String, i64, i64)> = if lowered {
            let mut stmt = self
                .conn
                .prepare("SELECT channel_id, kept_from FROM channel_window_marks WHERE server_id = ?1")
                .map_err(|e| format!("Failed to read the marks: {e}"))?;
            let rows = stmt
                .query_map([server_id], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?)))
                .map_err(|e| format!("Failed to read the marks: {e}"))?;
            collect_rows(rows, "mark")?
                .into_iter()
                .map(|(cid, kept)| {
                    let x = self.channel_held_from(server_id, &cid).unwrap_or(i64::MAX);
                    (cid, kept, x)
                })
                .collect()
        } else {
            Vec::new()
        };
        let new_keep = self.history_window_days().map(|d| window_bound(now, d)).max(new_arm);
        in_write_tx(&self.conn, |conn| {
            match policy {
                Some((since, days)) => conn.execute(
                    "INSERT INTO server_retention (server_id, since_ms, days) VALUES (?1, ?2, ?3)
                     ON CONFLICT(server_id) DO UPDATE SET since_ms = excluded.since_ms, days = excluded.days",
                    params![server_id, since, days],
                ),
                None => conn.execute("DELETE FROM server_retention WHERE server_id = ?1", [server_id]),
            }
            .map_err(|e| e.to_string())?;
            for (cid, kept, x) in &widen {
                widen_mark(conn, server_id, cid, *kept, *x, new_keep).map_err(|e| e.to_string())?;
            }
            Ok(())
        })
        .map_err(|e| format!("Failed to keep a server's retention: {e}"))
    }

    /// Set this device's window (`None` = keep everything), in one transaction: a narrow
    /// takes every hole the window now covers into the mark, a widen turns every mark
    /// into a hole topped at the row it vouched from. The prune runs after.
    pub fn set_history_window(&self, days: Option<u32>, now: i64) -> Result<WindowChange, String> {
        if days.is_some_and(|d| !WINDOW_CHOICES.contains(&d)) {
            return Err("Unknown history window".to_string());
        }
        let old = self.history_window_days().map(|d| window_bound(now, d));
        let new = days.map(|d| window_bound(now, d));
        let change = WindowChange {
            narrowed: new.is_some_and(|n| old.is_none_or(|o| n > o)),
            widened: old.is_some_and(|o| new.is_none_or(|n| n < o)),
        };
        // Where each marked channel vouches from, read before the transaction moves it.
        let widen: Vec<(String, String, i64, i64)> = if change.widened {
            let mut stmt = self
                .conn
                .prepare("SELECT server_id, channel_id, kept_from FROM channel_window_marks")
                .map_err(|e| format!("Failed to read the marks: {e}"))?;
            let rows = stmt
                .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, i64>(2)?)))
                .map_err(|e| format!("Failed to read the marks: {e}"))?;
            collect_rows(rows, "mark")?
                .into_iter()
                .map(|(sid, cid, kept)| {
                    let x = self.channel_held_from(&sid, &cid).unwrap_or(i64::MAX);
                    (sid, cid, kept, x)
                })
                .collect()
        } else {
            Vec::new()
        };
        in_write_tx(&self.conn, |conn| {
            let err = |what: &'static str| move |e: rusqlite::Error| format!("{what}: {e}");
            match days {
                Some(d) => conn
                    .execute(
                        "INSERT INTO app_settings (key, value) VALUES (?1, ?2) ON CONFLICT(key) DO UPDATE SET value = excluded.value",
                        params![HISTORY_WINDOW_KEY, d.to_string()],
                    )
                    .map_err(err("setting"))?,
                None => conn.execute("DELETE FROM app_settings WHERE key = ?1", [HISTORY_WINDOW_KEY]).map_err(err("setting"))?,
            };
            if let (true, Some(w)) = (change.narrowed, new) {
                absorb_holes(conn, w).map_err(err("absorb"))?;
            }
            for (sid, cid, kept, x) in &widen {
                widen_mark(conn, sid, cid, *kept, *x, new).map_err(err("widen"))?;
            }
            Ok(change)
        })
        .map_err(|e| format!("Failed to set the history window: {e}"))
    }

    /// A fill or tail reached `keep`, the floor it asked down to: the channel lacks nothing
    /// above it, so its hole goes and `keep` becomes the mark, the window's or retention's
    /// alike (a retention lifted later turns it back into a hole).
    pub(crate) fn absorb_at_keep_floor(&self, server_id: &str, channel_id: &str, keep: i64) -> Result<(), String> {
        in_write_tx(&self.conn, |conn| {
            conn.execute("DELETE FROM channel_sync_holes WHERE server_id = ?1 AND channel_id = ?2", params![server_id, channel_id])
                .map_err(|e| e.to_string())?;
            raise_window_mark(conn, server_id, channel_id, keep).map_err(|e| e.to_string())
        })
        .map_err(|e| format!("Failed to absorb a hole: {e}"))
    }

    /// Delete the rows older than the window, with what hangs off them, a batch per
    /// transaction; each channel's mark rises past its newest pruned row. Writes no floor,
    /// no cleared id, no count. Waits while our clock looks to have run ahead.
    pub fn prune_below_window(&self, now: i64) -> Result<ClearedHistory, PartialPrune> {
        self.prune_below_window_at(now, peer_now())
    }

    pub(crate) fn prune_below_window_at(&self, now: i64, peer_now: i64) -> Result<ClearedHistory, PartialPrune> {
        self.prune_below_window_paced(now, peer_now, &mut std::thread::sleep)
    }

    /// [`Self::prune_below_window_at`], each writers' pause through `pause` (a test seam).
    pub(crate) fn prune_below_window_paced(&self, now: i64, peer_now: i64, pause: &mut dyn FnMut(std::time::Duration)) -> Result<ClearedHistory, PartialPrune> {
        self.prune_below_window_in(now, peer_now, &mut PacedTurns::new(pause))
    }

    /// [`Self::prune_below_window_at`] taking the write lock in `turns`, shared with the
    /// pass's other prunes.
    pub(crate) fn prune_below_window_in(&self, now: i64, peer_now: i64, turns: &mut PacedTurns) -> Result<ClearedHistory, PartialPrune> {
        let Some(days) = self.history_window_days() else { return Ok(ClearedHistory::default()) };
        if !clock_trusted(now, peer_now) {
            return Ok(ClearedHistory::default());
        }
        let w = window_bound(now, days);
        let channels = self.channels_with_rows_below(None, w)?;
        let mut out = ClearedHistory::default();
        for (sid, cid) in channels {
            match self.prune_channel_batches(&sid, &cid, "timestamp < ?3", &[&w], turns) {
                // Every row below the bound goes, so none is left in the span.
                Ok(span) => out.note_pruned(sid, cid, span, true),
                Err((span, error)) => {
                    out.note_pruned(sid, cid, span, false);
                    return Err(PartialPrune { done: out, error });
                }
            }
        }
        self.finish_prune(out, turns)
    }

    /// Delete a server's rows its retention covers: dated in `[since, arm)` AND arrived
    /// after this device first saw the server on 0.15; each channel's mark rises past its
    /// newest pruned row. Lifts every check of the server to the arm. Waits while our
    /// clock looks to have run ahead, or the server was never seen.
    pub fn prune_retention(&self, server_id: &str, now: i64) -> Result<ClearedHistory, PartialPrune> {
        self.prune_retention_at(server_id, now, peer_now())
    }

    pub(crate) fn prune_retention_at(&self, server_id: &str, now: i64, peer_now: i64) -> Result<ClearedHistory, PartialPrune> {
        self.prune_retention_in(server_id, now, peer_now, &mut PacedTurns::new(&mut std::thread::sleep))
    }

    /// [`Self::prune_retention_at`] taking the write lock in `turns`, shared with the
    /// pass's other prunes.
    pub(crate) fn prune_retention_in(&self, server_id: &str, now: i64, peer_now: i64, turns: &mut PacedTurns) -> Result<ClearedHistory, PartialPrune> {
        let Some((since, arm)) = self.retention_band(server_id, now) else { return Ok(ClearedHistory::default()) };
        if !clock_trusted(now, peer_now) {
            return Ok(ClearedHistory::default());
        }
        let seen_row: Option<i64> = self
            .conn
            .query_row("SELECT seen_row FROM server_retention_seen WHERE server_id = ?1", [server_id], |r| r.get(0))
            .optional()
            .map_err(|e| format!("Failed to read a server's first sight: {e}"))?;
        let Some(seen_row) = seen_row else { return Ok(ClearedHistory::default()) };
        lift_check(&self.conn, server_id, None, arm).map_err(|e| format!("Failed to lift the checks: {e}"))?;
        let channels = self.channels_with_rows_below(Some(server_id), arm)?;
        let mut out = ClearedHistory::default();
        for (sid, cid) in channels {
            let pruned = self.prune_channel_batches(
                &sid,
                &cid,
                "timestamp >= ?3 AND timestamp < ?4 AND id > ?5",
                &[&since, &arm, &seen_row],
                turns,
            );
            match pruned {
                Ok(span) => {
                    // A failed read says "rows left": the app then checks the span itself.
                    let whole = span.0 == 0 || !self.channel_has_rows_between(&sid, &cid, span.1, span.2).unwrap_or(true);
                    out.note_pruned(sid, cid, span, whole);
                }
                Err((span, error)) => {
                    out.note_pruned(sid, cid, span, false);
                    return Err(PartialPrune { done: out, error });
                }
            }
        }
        self.finish_prune(out, turns)
    }

    fn channel_has_rows_between(&self, sid: &str, cid: &str, from: i64, to: i64) -> Result<bool, String> {
        self.conn
            .query_row(
                "SELECT EXISTS(SELECT 1 FROM channel_messages WHERE server_id = ?1 AND channel_id = ?2 AND timestamp BETWEEN ?3 AND ?4)",
                params![sid, cid, from, to],
                |r| r.get(0),
            )
            .map_err(|e| format!("Failed to read the channel: {e}"))
    }

    fn channels_with_rows_below(&self, server_id: Option<&str>, below: i64) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self
            .conn
            .prepare(
                "SELECT server_id, channel_id FROM channel_messages WHERE ?1 IS NULL OR server_id = ?1
                 GROUP BY server_id, channel_id HAVING MIN(timestamp) < ?2",
            )
            .map_err(|e| format!("Failed to read the channels: {e}"))?;
        let rows = stmt
            .query_map(params![server_id, below], |r| Ok((r.get(0)?, r.get(1)?)))
            .map_err(|e| format!("Failed to read the channels: {e}"))?;
        collect_rows(rows, "channel")
    }

    /// One channel's prune, `cond` over `?3..` (`args`), a batch per transaction taking
    /// its `turns` with the prune's other channels; the channel's mark rises past each
    /// batch's newest row. Returns the rows pruned and the oldest and newest of their
    /// timestamps; on an error, those of the batches committed before it.
    fn prune_channel_batches(
        &self,
        sid: &str,
        cid: &str,
        cond: &str,
        args: &[&dyn rusqlite::ToSql],
        turns: &mut PacedTurns,
    ) -> Result<PrunedSpan, (PrunedSpan, String)> {
        let (mut pruned, mut from, mut to) = (0u64, i64::MAX, i64::MIN);
        self.conn
            .execute_batch(
                "CREATE TEMP TABLE IF NOT EXISTS clear_batch (id INTEGER PRIMARY KEY, mid TEXT);
                 CREATE TEMP TABLE IF NOT EXISTS clear_near (id INTEGER PRIMARY KEY);",
            )
            .map_err(|e| ((pruned, from, to), format!("Failed to prepare the prune: {e}")))?;
        loop {
            let (batch, oldest, newest) = turns.batch(&self.conn, |conn, limit| {
                conn.execute_batch("DELETE FROM temp.clear_batch").map_err(|e| e.to_string())?;
                let select = format!(
                    "INSERT OR IGNORE INTO temp.clear_batch (id, mid) SELECT id, message_id FROM channel_messages
                     WHERE server_id = ?1 AND channel_id = ?2 AND {cond} ORDER BY timestamp LIMIT {limit}"
                );
                let mut params: Vec<&dyn rusqlite::ToSql> = vec![&sid, &cid];
                params.extend_from_slice(args);
                let rows = conn.execute(&select, params.as_slice()).map_err(|e| e.to_string())?;
                if rows == 0 {
                    return Ok((0, i64::MAX, i64::MIN));
                }
                let (oldest, newest): (i64, i64) = conn
                    .query_row(
                        "SELECT MIN(timestamp), MAX(timestamp) FROM channel_messages WHERE id IN (SELECT id FROM temp.clear_batch)",
                        [],
                        |r| Ok((r.get(0)?, r.get(1)?)),
                    )
                    .map_err(|e| e.to_string())?;
                conn.execute_batch(CLEAR_BATCH_DELETE).map_err(|e| e.to_string())?;
                raise_window_mark(conn, sid, cid, newest.saturating_add(1)).map_err(|e| e.to_string())?;
                Ok((rows, oldest, newest))
            })
            .map_err(|e| ((pruned, from, to), format!("Failed to prune messages: {e}")))?;
            if batch == 0 {
                return Ok((pruned, from, to));
            }
            pruned += batch as u64;
            from = from.min(oldest);
            to = to.max(newest);
        }
    }

    fn finish_prune(&self, mut out: ClearedHistory, turns: &mut PacedTurns) -> Result<ClearedHistory, PartialPrune> {
        if out.messages == 0 {
            return Ok(out);
        }
        match self.pruned_files() {
            Ok(files) => out.files = files,
            Err(error) => return Err(PartialPrune { done: out, error }),
        }
        // Space only: a failure here leaves a larger file, never a wrong one.
        turns.before_batch();
        let started = std::time::Instant::now();
        let _ = self.conn.execute_batch("INSERT INTO channel_messages_fts(channel_messages_fts) VALUES('optimize');");
        turns.charge(started.elapsed());
        // In paced steps on the keep step's own leased connection: one statement over a
        // big prune held the write lock past other writers' busy timeout.
        turns.release_free_pages(&self.conn);
        Ok(out)
    }

    fn pruned_files(&self) -> Result<Vec<(String, String)>, String> {
        let mut stmt = self
            .conn
            .prepare("SELECT file_id, file_ext FROM channel_cleared_files")
            .map_err(|e| format!("Failed to read the pruned files: {e}"))?;
        let names = stmt
            .query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))
            .map_err(|e| format!("Failed to read the pruned files: {e}"))?;
        collect_rows(names, "pruned file")
    }
}

/// A narrow: every hole whose vouch mark the window now covers goes into the mark.
fn absorb_holes(conn: &Connection, w: i64) -> rusqlite::Result<()> {
    let holes: Vec<(String, String, i64)> = {
        let mut stmt = conn.prepare(
            "SELECT server_id, channel_id, CASE WHEN below = 9223372036854775807 THEN COALESCE(live_from, below)
                                                WHEN COALESCE(below_mid, '') <> '' THEN below + 1
                                                ELSE below END
             FROM channel_sync_holes",
        )?;
        let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    for (sid, cid, hm) in holes.into_iter().filter(|h| h.2 <= w) {
        conn.execute("DELETE FROM channel_sync_holes WHERE server_id = ?1 AND channel_id = ?2", params![sid, cid])?;
        raise_window_mark(conn, &sid, &cid, hm)?;
    }
    Ok(())
}

/// A widen: the mark becomes a hole topped at `x`, the row the channel vouched from (an
/// eager hole when it held none), down to the new window, never below a clear's floor.
fn widen_mark(conn: &Connection, sid: &str, cid: &str, kept: i64, x: i64, new_w: Option<i64>) -> rusqlite::Result<()> {
    let floor: Option<i64> = conn
        .query_row("SELECT floor_ts FROM channel_floors WHERE server_id = ?1 AND channel_id = ?2", params![sid, cid], |r| r.get(0))
        .optional()?;
    let all_from = new_w.unwrap_or(i64::MIN).max(floor.map_or(i64::MIN, |f| f.saturating_add(1)));
    let live_from = (x == i64::MAX).then_some(kept);
    conn.execute(
        "INSERT OR REPLACE INTO channel_sync_holes (server_id, channel_id, below, all_from, live_from) VALUES (?1, ?2, ?3, ?4, ?5)",
        params![sid, cid, x, all_from, live_from],
    )?;
    conn.execute("DELETE FROM channel_window_marks WHERE server_id = ?1 AND channel_id = ?2", params![sid, cid])?;
    conn.execute("DELETE FROM channel_history_known WHERE server_id = ?1 AND channel_id = ?2", params![sid, cid])?;
    Ok(())
}
