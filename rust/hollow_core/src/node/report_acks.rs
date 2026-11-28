//! The reports this session has sent the relay and not yet heard a `report_ack` for, so the
//! app says "Report sent" only once the relay has it (`report_user_confirmed`).
//!
//! The relay acks every report it takes, a repeat included, and names it back (target and
//! category); an older relay sends a bare ack, which settles the oldest report still
//! waiting. A report the relay drops (a guest socket, an unknown category) is never
//! acked, so its asker hears nothing and the FFI's own bound says the relay did not
//! confirm. Only our own relay can ack, so nothing here trusts a peer.

use std::collections::VecDeque;
use std::time::{Duration, Instant};

use tokio::sync::oneshot;

/// Longer than any FFI waits, so an entry past it has no one left to tell.
pub(crate) const KEEP_FOR: Duration = Duration::from_secs(60);
/// Reports a person files by hand plus the block counts: a few at a time.
pub(crate) const MAX_WAITING: usize = 32;

struct Waiting {
    target: String,
    category: String,
    sent_at: Instant,
    reply: Option<oneshot::Sender<bool>>,
}

/// In send order. Block counts wait too, unasked, so a bare ack settles the report it
/// answers and never a later one.
#[derive(Default)]
pub(crate) struct ReportAcks {
    waiting: VecDeque<Waiting>,
}

impl ReportAcks {
    /// A report just handed to the relay socket; `reply` hears true on its ack.
    pub(crate) fn sent(&mut self, target: String, category: String, reply: Option<oneshot::Sender<bool>>, now: Instant) {
        self.expire(now);
        while self.waiting.len() >= MAX_WAITING {
            if let Some(old) = self.waiting.pop_front() {
                tell(old, false);
            }
        }
        self.waiting.push_back(Waiting { target, category, sent_at: now, reply });
    }

    /// The relay's `report_ack`; empty fields = an older relay's bare ack.
    pub(crate) fn acked(&mut self, target: &str, category: &str, now: Instant) {
        self.expire(now);
        let named = !target.is_empty() || !category.is_empty();
        let at = if named {
            self.waiting.iter().position(|w| w.target == target && w.category == category)
        } else if self.waiting.is_empty() {
            None
        } else {
            Some(0)
        };
        if let Some(w) = at.and_then(|i| self.waiting.remove(i)) {
            tell(w, true);
        }
    }

    /// The relay forgot our session: a report in flight may never have reached it, and
    /// its ack would never come back on the next one.
    pub(crate) fn session_lost(&mut self) {
        for w in self.waiting.drain(..) {
            tell(w, false);
        }
    }

    fn expire(&mut self, now: Instant) {
        while self.waiting.front().is_some_and(|w| now.duration_since(w.sent_at) >= KEEP_FOR) {
            if let Some(old) = self.waiting.pop_front() {
                tell(old, false);
            }
        }
    }

    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.waiting.len()
    }
}

fn tell(w: Waiting, acked: bool) {
    if let Some(reply) = w.reply {
        let _ = reply.send(acked);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ask() -> (Option<oneshot::Sender<bool>>, oneshot::Receiver<bool>) {
        let (tx, rx) = oneshot::channel();
        (Some(tx), rx)
    }

    #[test]
    fn a_report_is_confirmed_only_by_its_own_ack() {
        let now = Instant::now();
        let mut acks = ReportAcks::default();
        let (spam, mut spam_rx) = ask();
        let (harass, mut harass_rx) = ask();
        acks.sent("12D3KooWT".into(), "spam".into(), spam, now);
        acks.sent("12D3KooWT".into(), "harassment".into(), harass, now);
        acks.acked("12D3KooWT", "harassment", now);
        assert_eq!(harass_rx.try_recv(), Ok(true));
        assert!(spam_rx.try_recv().is_err(), "another report's ack confirms nothing");
        acks.acked("12D3KooWOther", "spam", now);
        assert!(spam_rx.try_recv().is_err(), "nor an ack naming another target");
        acks.acked("12D3KooWT", "spam", now);
        assert_eq!(spam_rx.try_recv(), Ok(true));
        assert_eq!(acks.len(), 0);
    }

    #[test]
    fn a_bare_ack_settles_the_oldest_report_a_block_count_included() {
        let now = Instant::now();
        let mut acks = ReportAcks::default();
        acks.sent("12D3KooWB".into(), "blocked".into(), None, now);
        let (spam, mut spam_rx) = ask();
        acks.sent("12D3KooWT".into(), "spam".into(), spam, now);
        acks.acked("", "", now);
        assert!(spam_rx.try_recv().is_err(), "the block count's ack is not the report's");
        acks.acked("", "", now);
        assert_eq!(spam_rx.try_recv(), Ok(true));
    }

    #[test]
    fn an_ack_with_nothing_waiting_confirms_nothing_later() {
        let now = Instant::now();
        let mut acks = ReportAcks::default();
        acks.acked("", "", now);
        acks.acked("12D3KooWT", "spam", now);
        let (spam, mut spam_rx) = ask();
        acks.sent("12D3KooWT".into(), "spam".into(), spam, now);
        assert!(spam_rx.try_recv().is_err(), "an ack heard before the report is no ack of it");
    }

    #[test]
    fn a_lost_session_says_no_to_every_report_in_flight() {
        let now = Instant::now();
        let mut acks = ReportAcks::default();
        let (spam, mut spam_rx) = ask();
        acks.sent("12D3KooWT".into(), "spam".into(), spam, now);
        acks.session_lost();
        assert_eq!(spam_rx.try_recv(), Ok(false));
        acks.acked("12D3KooWT", "spam", now);
        assert_eq!(acks.len(), 0);
    }

    #[test]
    fn the_waiting_list_is_bounded_and_ages_out() {
        let now = Instant::now();
        let mut acks = ReportAcks::default();
        let (first, mut first_rx) = ask();
        acks.sent("12D3KooWT".into(), "spam".into(), first, now);
        for i in 0..MAX_WAITING {
            acks.sent(format!("12D3KooW{i}"), "blocked".into(), None, now);
        }
        assert_eq!(acks.len(), MAX_WAITING);
        assert_eq!(first_rx.try_recv(), Ok(false), "the oldest gives way, told no");
        let (late, mut late_rx) = ask();
        acks.sent("12D3KooWL".into(), "spam".into(), late, now);
        acks.acked("12D3KooWL", "spam", now + KEEP_FOR);
        assert_eq!(late_rx.try_recv(), Ok(false), "past its keep it is told no, never yes");
        assert_eq!(acks.len(), 0);
    }
}
