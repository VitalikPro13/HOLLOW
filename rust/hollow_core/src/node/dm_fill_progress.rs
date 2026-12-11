//! The DM pane's "Loading older messages" line (0.15.1): what the filler
//! (`dm_history::tick`) tells Dart about each conversation it fills newest first. The
//! DM twin of the channel fill's `MessageSyncProgress { older }` line.
//!
//! A line starts with the first fill ask of a conversation, counts the rows its fill
//! pages took in, and ends once a fresh read of the holes no longer shows that
//! conversation. A stalled fill (no holder online) sends nothing more and Dart ages the
//! line out, as it does for channels.

use std::collections::{HashMap, HashSet};
use std::sync::{LazyLock, Mutex};
use std::time::{Duration, Instant};

use super::types::NetworkEvent;
use crate::storage::messages::DmHole;

/// A line no page touched is told again at most this often while its asks go out, so
/// Dart keeps it while pages are slow.
const RETELL: Duration = Duration::from_secs(5);

#[derive(Default)]
struct Line {
    loaded: u32,
    /// The hole's top when the line began: the span's top stays put while the clock moves.
    top: Option<i64>,
    reached: Option<f64>,
    told_at: Option<Instant>,
}

/// Lines per database (the harness runs several nodes in one process); at most one per
/// open hole, since a line ends when its hole does.
static LINES: LazyLock<Mutex<HashMap<String, HashMap<String, Line>>>> = LazyLock::new(Default::default);

/// How far down the hole's span the fill has come, 0 to 1: from `top` (the hole's top
/// when its line began) to the hole's floor. `None` when the floor is the
/// conversation's unknown start (a tail's hole).
fn reached(hole: &DmHole, top: i64) -> Option<f64> {
    if hole.all_from <= 0 || top <= hole.all_from {
        return None;
    }
    let span = (top - hole.all_from) as f64;
    Some(((top - hole.below.min(top)) as f64 / span).clamp(0.0, 1.0))
}

/// The events one tick of the filler owes Dart. `flushed` = fill completions told this
/// tick (rows per conversation), `asked` = conversations a fill ask went out for,
/// `fresh` = `holes` was read from the store this tick (only then may a line end).
pub(crate) fn steps(db_path: &str, holes: &[DmHole], flushed: &[(String, u32)], asked: &[String], fresh: bool, now: Instant) -> Vec<NetworkEvent> {
    let mut all = LINES.lock().unwrap_or_else(|p| p.into_inner());
    if flushed.is_empty() && asked.is_empty() && all.get(db_path).is_none_or(|l| l.is_empty()) {
        return Vec::new();
    }
    let lines = all.entry(db_path.to_string()).or_default();
    let open: HashMap<&str, &DmHole> = holes.iter().map(|h| (h.convo.as_str(), h)).collect();
    let mut due: HashSet<String> = HashSet::new();
    for (convo, n) in flushed {
        if *n > 0 && !lines.contains_key(convo) && open.get(convo.as_str()).is_some_and(|h| h.probe) {
            lines.insert(convo.clone(), Line::default());
        }
        if let Some(line) = lines.get_mut(convo) {
            line.loaded = line.loaded.saturating_add(*n);
            due.insert(convo.clone());
        }
    }
    for convo in asked {
        // A probe's ask usually finds nothing: its line starts only once rows land.
        if !lines.contains_key(convo) && open.get(convo.as_str()).is_some_and(|h| h.probe) {
            continue;
        }
        let line = lines.entry(convo.clone()).or_default();
        if line.told_at.is_none_or(|at| now.saturating_duration_since(at) >= RETELL) {
            due.insert(convo.clone());
        }
    }
    let mut out = Vec::new();
    lines.retain(|convo, line| {
        let Some(hole) = open.get(convo.as_str()) else {
            if !fresh {
                return true;
            }
            out.push(NetworkEvent::DmHistoryProgress { peer_id: convo.clone(), loaded: line.loaded, reached: line.reached.map(|_| 1.0), done: true });
            return false;
        };
        if due.contains(convo) {
            let top = *line.top.get_or_insert(hole.below);
            line.reached = match (line.reached, reached(hole, top)) {
                (Some(was), Some(r)) => Some(was.max(r)),
                (was, r) => r.or(was),
            };
            line.told_at = Some(now);
            out.push(NetworkEvent::DmHistoryProgress { peer_id: convo.clone(), loaded: line.loaded, reached: line.reached, done: false });
        }
        true
    });
    if lines.is_empty() {
        all.remove(db_path);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hole(convo: &str, below: i64, all_from: i64) -> DmHole {
        DmHole { convo: convo.into(), below, below_mid: String::new(), all_from, returned: all_from > 0, probe: false }
    }

    fn told(ev: &[NetworkEvent]) -> Vec<(String, u32, Option<f64>, bool)> {
        ev.iter()
            .filter_map(|e| match e {
                NetworkEvent::DmHistoryProgress { peer_id, loaded, reached, done } => Some((peer_id.clone(), *loaded, *reached, *done)),
                _ => None,
            })
            .collect()
    }

    /// A line starts with the first ask, counts only its fill pages' rows, is told
    /// again at most every few seconds while asks go out, and ends only on a fresh read
    /// of the holes that no longer shows the conversation.
    #[test]
    fn dm_fill_line_starts_counts_and_ends_on_a_fresh_read() {
        let db = "dmfp-line";
        let t0 = Instant::now();
        let holes = vec![hole("friend", 5_000, 0)];
        // Rows flushed before any ask belong to no line.
        assert!(told(&steps(db, &holes, &[("friend".into(), 7)], &[], true, t0)).is_empty());
        assert_eq!(told(&steps(db, &holes, &[], &["friend".into()], false, t0)), vec![("friend".into(), 0, None, false)]);
        // Asked again at once: nothing new to tell.
        assert!(told(&steps(db, &holes, &[], &["friend".into()], false, t0)).is_empty());
        assert_eq!(told(&steps(db, &holes, &[("friend".into(), 200)], &[], false, t0)), vec![("friend".into(), 200, None, false)]);
        assert_eq!(told(&steps(db, &holes, &[], &["friend".into()], false, t0 + RETELL)), vec![("friend".into(), 200, None, false)]);
        // The hole closed but the read is stale: the line stays.
        assert!(told(&steps(db, &[], &[("friend".into(), 50)], &[], false, t0 + RETELL)).is_empty());
        assert_eq!(told(&steps(db, &[], &[], &[], true, t0 + RETELL)), vec![("friend".into(), 250, None, true)]);
        assert!(told(&steps(db, &[], &[], &[], true, t0 + RETELL)).is_empty(), "an ended line is told once");
    }

    /// A return hole's line says how far down its span the fill came, from the hole's
    /// top when the line began to its floor; a tail's hole has no known floor.
    #[test]
    fn dm_fill_line_reached_spans_clock_to_floor_and_never_drops() {
        let db = "dmfp-reached";
        let t0 = Instant::now();
        let ev = told(&steps(db, &[hole("f", 10_000, 2_000)], &[], &["f".into()], false, t0));
        assert_eq!(ev, vec![("f".into(), 0, Some(0.0), false)]);
        let ev = told(&steps(db, &[hole("f", 6_000, 2_000)], &[("f".into(), 100)], &[], false, t0));
        assert_eq!(ev, vec![("f".into(), 100, Some(0.5), false)]);
        let ev = told(&steps(db, &[hole("f", 4_000, 2_000)], &[("f".into(), 0)], &[], false, t0));
        assert_eq!(ev[0].2, Some(0.75));
        let ev = told(&steps(db, &[], &[], &[], true, t0));
        assert_eq!(ev, vec![("f".into(), 100, Some(1.0), true)]);
        assert_eq!(reached(&hole("t", 5_000, 0), 10_000), None);
        assert_eq!(reached(&hole("t", 12_000, 2_000), 10_000), Some(0.0), "a top above the line's start reads as not begun");
    }
}
