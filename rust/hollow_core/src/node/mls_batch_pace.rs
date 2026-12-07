//! When the MLS batch tick runs early: a KeyPackage queued into an empty queue pulls the
//! next tick in, so a lone join's commit does not wait out the whole interval. The tick
//! itself is unchanged, every MLS rule (one committer per identity, turns, standing,
//! budgets, holds) still runs inside it; this only moves when it fires.

use std::time::{Duration, Instant};

/// KeyPackages arriving within this window of the first still share one commit.
pub(crate) const BATCH_WINDOW: Duration = Duration::from_millis(250);
/// An early tick never comes sooner than this after the last tick.
pub(crate) const MIN_SPACING: Duration = Duration::from_millis(500);
/// The quiet interval: a busier queue has already stretched it and gets no early tick.
pub(crate) const BASE_INTERVAL: Duration = Duration::from_secs(2);

pub(crate) struct EarlyTick {
    last_tick: Instant,
    queued_after_tick: usize,
    armed: bool,
    /// The last tick was an early one: the next early one waits for a regular tick, so
    /// a stream of KeyPackages (identities are free) at most doubles the cadence.
    spent: bool,
}

impl EarlyTick {
    pub(crate) fn new(now: Instant) -> Self {
        Self { last_tick: now, queued_after_tick: 0, armed: false, spent: false }
    }

    /// A tick ran, leaving `queued` KeyPackages waiting (held ones go back in).
    pub(crate) fn ticked(&mut self, now: Instant, queued: usize) {
        self.last_tick = now;
        self.queued_after_tick = queued;
        self.spent = self.armed;
        self.armed = false;
    }

    /// How long from `now` until the next tick should run, when a KeyPackage joined a
    /// queue the last tick left empty and that is sooner than the regular `interval`.
    pub(crate) fn due(&mut self, now: Instant, queued: usize, interval: Duration) -> Option<Duration> {
        if self.armed || self.spent || interval != BASE_INTERVAL || self.queued_after_tick > 0 || queued == 0 {
            return None;
        }
        let since = now.saturating_duration_since(self.last_tick);
        let wait = BATCH_WINDOW.max(MIN_SPACING.saturating_sub(since));
        if since.saturating_add(wait) >= interval {
            return None;
        }
        self.armed = true;
        Some(wait)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const TWO: Duration = BASE_INTERVAL;

    #[test]
    fn joinfix_a_lone_keypackage_pulls_the_tick_in_by_the_batch_window() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        assert_eq!(e.due(t0 + Duration::from_millis(1100), 0, TWO), None, "nothing queued, nothing early");
        assert_eq!(e.due(t0 + Duration::from_millis(1100), 1, TWO), Some(BATCH_WINDOW));
    }

    #[test]
    fn joinfix_an_early_tick_waits_the_window_and_comes_once() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        e.ticked(t0, 0);
        let at = t0 + Duration::from_millis(1200);
        assert_eq!(e.due(at, 1, TWO), Some(BATCH_WINDOW), "a lone join waits only the batch window");
        assert_eq!(e.due(at + Duration::from_millis(10), 2, TWO), None, "a second join rides the same early tick");
        e.ticked(at + BATCH_WINDOW, 0);
        assert_eq!(
            e.due(at + BATCH_WINDOW + Duration::from_millis(600), 1, TWO),
            None,
            "after an early tick the next one is a regular tick",
        );
        e.ticked(at + BATCH_WINDOW + TWO, 0);
        assert_eq!(
            e.due(at + BATCH_WINDOW + TWO + Duration::from_millis(5), 1, TWO),
            Some(MIN_SPACING - Duration::from_millis(5)),
            "a regular tick re-arms it, keeping the spacing",
        );
    }

    #[test]
    fn joinfix_held_keypackages_alone_never_pull_a_tick_in() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        e.ticked(t0, 3);
        assert_eq!(e.due(t0 + Duration::from_millis(1200), 3, TWO), None, "only a KeyPackage into an empty queue counts");
        assert_eq!(e.due(t0 + Duration::from_millis(1200), 4, TWO), None, "a queue the tick left full is no lone join");
    }

    #[test]
    fn joinfix_no_early_tick_when_the_regular_one_is_as_soon() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        e.ticked(t0, 0);
        assert_eq!(e.due(t0 + Duration::from_millis(1800), 1, TWO), None, "the regular tick at 2 s comes first");
        assert_eq!(e.due(t0 + Duration::from_millis(100), 1, TWO), Some(MIN_SPACING - Duration::from_millis(100)));
    }

    #[test]
    fn joinfix_a_stretched_interval_gets_no_early_tick() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        e.ticked(t0, 0);
        assert_eq!(e.due(t0 + Duration::from_millis(1200), 1, Duration::from_secs(5)), None);
        assert_eq!(e.due(t0 + Duration::from_millis(1200), 1, Duration::from_secs(10)), None);
    }

    #[test]
    fn joinfix_a_steady_stream_of_keypackages_at_most_doubles_the_cadence() {
        let t0 = Instant::now();
        let mut e = EarlyTick::new(t0);
        let mut now = t0;
        let mut ticks = 0u32;
        let mut next_regular = t0 + TWO;
        let mut next_tick = next_regular;
        // A KeyPackage every 50 ms for 60 s, each tick committing all it holds.
        while now < t0 + Duration::from_secs(60) {
            now += Duration::from_millis(50);
            if now >= next_tick {
                ticks += 1;
                e.ticked(now, 0);
                next_regular = now + TWO;
                next_tick = next_regular;
            }
            if let Some(wait) = e.due(now, 1, TWO) {
                next_tick = now + wait;
            }
        }
        assert!(ticks <= 60, "{ticks} ticks in 60 s: more than one early tick per regular period");
    }
}
