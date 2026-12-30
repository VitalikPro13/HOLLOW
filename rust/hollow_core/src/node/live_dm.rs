//! When a friend's new DM last came in live and went to the app, which posts its banner. An
//! Android push wake runs beside the live node and asks here whether that already happened:
//! a DM's own time is its sender's (a large file's is from before its upload), and a row a
//! catch-up page landed was never announced.

use std::collections::HashMap;
use std::sync::{Mutex, OnceLock};

/// Conversations remembered; past it the oldest goes.
const KEPT_MAX: usize = 512;

/// By master. Wall-clock ms: a monotonic clock stops while the phone sleeps.
fn book() -> &'static Mutex<HashMap<String, i64>> {
    static BOOK: OnceLock<Mutex<HashMap<String, i64>>> = OnceLock::new();
    BOOK.get_or_init(Default::default)
}

/// A new DM of `master` was handed to the app at `now_ms`.
pub(crate) fn note(master: &str, now_ms: i64) {
    let mut book = book().lock().unwrap_or_else(|p| p.into_inner());
    if book.len() >= KEPT_MAX
        && !book.contains_key(master)
        && let Some(oldest) = book.iter().min_by_key(|(_, at)| **at).map(|(m, _)| m.clone())
    {
        book.remove(&oldest);
    }
    book.insert(master.to_owned(), now_ms);
}

/// Whether one was in the `within_ms` before `now_ms`. A clock set back since reads as no: a
/// second banner beats none.
pub(crate) fn landed_within(master: &str, within_ms: i64, now_ms: i64) -> bool {
    let book = book().lock().unwrap_or_else(|p| p.into_inner());
    book.get(master).is_some_and(|at| (0..within_ms).contains(&now_ms.saturating_sub(*at)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_landing_counts_for_its_window_and_its_conversation_only() {
        note("p2-lander", 1_000_000);
        assert!(landed_within("p2-lander", 60_000, 1_000_000));
        assert!(landed_within("p2-lander", 60_000, 1_059_999));
        assert!(!landed_within("p2-lander", 60_000, 1_060_000), "an old landing answered this wake");
        assert!(!landed_within("p2-lander", 60_000, 999_999), "the clock went back");
        assert!(!landed_within("p2-other", 60_000, 1_000_000));
    }

    #[test]
    fn the_book_is_bounded() {
        for i in 0..(KEPT_MAX as i64 + 50) {
            note(&format!("p2-many-{i}"), i);
        }
        assert!(book().lock().unwrap().len() <= KEPT_MAX);
        assert!(landed_within(&format!("p2-many-{}", KEPT_MAX + 49), 10, KEPT_MAX as i64 + 49), "the newest stays");
    }
}
