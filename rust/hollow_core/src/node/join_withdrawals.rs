//! Join withdrawals a member heard and has met no ask for yet (HOL-SEC-271).
//!
//! A withdrawal proves only its joiner's own word, and identities are free: anyone
//! holding an invite link can sign one per identity it mints. So a member keeps what it
//! hears here, in RAM, refuses an ask a note spends, and records the withdrawal as an
//! op only then (`sync_handler::refuse_withdrawn_ask`): a withdrawal costs a member no
//! more than the ask it spends would.

use std::time::{Duration, Instant};

use crate::crdt::operations::JoinWithdrawal;

/// The most notes held, across every server.
pub(crate) const MAX_NOTES: usize = 512;
/// The most notes held for one joiner on one server, one per device that sent one.
pub(crate) const PER_JOINER: usize = 4;
/// A ring replay reads a withdrawal and the asks it spends together; one no ask met in
/// a day is forgotten.
pub(crate) const KEEP_FOR: Duration = Duration::from_secs(24 * 3600);

struct Note {
    server_id: String,
    joiner: String,
    sender: String,
    withdrawal: Box<JoinWithdrawal>,
    seq: u64,
    heard: Instant,
}

#[derive(Default)]
pub(crate) struct Notes {
    notes: Vec<Note>,
    seq: u64,
}

impl Notes {
    /// Note `sender`'s copy of `joiner`'s withdrawal for `server_id`, replacing an older
    /// one from the same sender.
    pub(crate) fn note(&mut self, server_id: &str, joiner: &str, sender: &str, withdrawal: Box<JoinWithdrawal>, now: Instant) {
        self.expire(now);
        self.seq += 1;
        let seq = self.seq;
        if let Some(n) =
            self.notes.iter_mut().find(|n| n.server_id == server_id && n.joiner == joiner && n.sender == sender)
        {
            if withdrawal.at >= n.withdrawal.at {
                (n.withdrawal, n.seq, n.heard) = (withdrawal, seq, now);
            }
            return;
        }
        self.notes.push(Note {
            server_id: server_id.to_string(),
            joiner: joiner.to_string(),
            sender: sender.to_string(),
            withdrawal,
            seq,
            heard: now,
        });
        // A joiner has a few devices: past that, the copy spending the least goes.
        let mine = |n: &Note| n.server_id == server_id && n.joiner == joiner;
        if self.notes.iter().filter(|n| mine(n)).count() > PER_JOINER
            && let Some(i) = self
                .notes
                .iter()
                .enumerate()
                .filter(|(_, n)| mine(n))
                .min_by_key(|(_, n)| (n.withdrawal.at, n.seq))
                .map(|(i, _)| i)
        {
            self.notes.remove(i);
        }
        self.trim();
    }

    /// The newest withdrawal noted for `joiner` on `server_id` that spends its ask made
    /// at `ask`, from a sender `sender_ok` binds to that joiner.
    pub(crate) fn covering(
        &self,
        server_id: &str,
        joiner: &str,
        ask: i64,
        sender_ok: impl Fn(&str) -> bool,
        now: Instant,
    ) -> Option<Box<JoinWithdrawal>> {
        self.notes
            .iter()
            .filter(|n| n.server_id == server_id && n.joiner == joiner && n.withdrawal.at >= ask)
            .filter(|n| now.saturating_duration_since(n.heard) < KEEP_FOR)
            .filter(|n| sender_ok(&n.sender))
            .max_by_key(|n| n.withdrawal.at)
            .map(|n| n.withdrawal.clone())
    }

    fn expire(&mut self, now: Instant) {
        self.notes.retain(|n| now.saturating_duration_since(n.heard) < KEEP_FOR);
    }

    /// Past [`MAX_NOTES`], the server holding the most gives way, and in it the joiner
    /// holding the most, its oldest note first. The server is the share because notes
    /// come only through the doors of servers we are in, so one server's flood pushes out
    /// only that server's notes (a ring holds 200 frames, so its replay alone never
    /// fills them).
    fn trim(&mut self) {
        use std::collections::HashMap;
        while self.notes.len() > MAX_NOTES {
            let mut servers: HashMap<&str, usize> = HashMap::new();
            for n in &self.notes {
                *servers.entry(n.server_id.as_str()).or_default() += 1;
            }
            let Some(server) = servers.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))).map(|(s, _)| s.to_string()) else {
                return;
            };
            let mut joiners: HashMap<&str, usize> = HashMap::new();
            for n in self.notes.iter().filter(|n| n.server_id == server) {
                *joiners.entry(n.joiner.as_str()).or_default() += 1;
            }
            let Some(i) = self
                .notes
                .iter()
                .enumerate()
                .filter(|(_, n)| n.server_id == server)
                .max_by_key(|(_, n)| (joiners.get(n.joiner.as_str()).copied().unwrap_or(0), std::cmp::Reverse(n.seq)))
                .map(|(i, _)| i)
            else {
                return;
            };
            self.notes.remove(i);
        }
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.notes.len()
    }
}

/// [`Notes::note`] on this node's notes (kept with its join stash); outside a node loop
/// nothing is noted.
pub(crate) fn note(server_id: &str, joiner: &str, sender: &str, withdrawal: Box<JoinWithdrawal>) {
    let _ = super::join_stash::with_withdrawals(|n| n.note(server_id, joiner, sender, withdrawal, Instant::now()));
}

/// [`Notes::covering`] on this node's notes.
pub(crate) fn covering(server_id: &str, joiner: &str, ask: i64, sender_ok: impl Fn(&str) -> bool) -> Option<Box<JoinWithdrawal>> {
    super::join_stash::with_withdrawals(|n| n.covering(server_id, joiner, ask, sender_ok, Instant::now())).flatten()
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::identity::native_identity::NativeKeypair;

    fn kp(i: u32) -> NativeKeypair {
        let mut bytes = [0x71u8; 32];
        bytes[..4].copy_from_slice(&i.to_be_bytes());
        NativeKeypair::from_secret_bytes(&bytes)
    }

    fn w(i: u32, at: i64) -> (String, Box<JoinWithdrawal>) {
        let k = kp(i);
        let key = super::super::sealed_box::key_to_text(&[9; 32]);
        (k.peer_id(), Box::new(JoinWithdrawal::sign("s", at, &key, &k).unwrap()))
    }

    const ANY: fn(&str) -> bool = |_| true;

    /// HOL-SEC-271: a note spends only its own joiner's asks up to the one it names, from
    /// a sender the ask binds, for a day.
    #[test]
    fn t7w_a_note_spends_only_its_joiners_asks_up_to_its_own_from_a_bound_sender() {
        let mut notes = Notes::default();
        let now = Instant::now();
        let (j, wj) = w(1, 100);
        notes.note("s", &j, "dev-j", wj, now);
        assert!(notes.covering("s", &j, 100, ANY, now).is_some() && notes.covering("s", &j, 99, ANY, now).is_some());
        assert!(notes.covering("s", &j, 101, ANY, now).is_none(), "a newer ask");
        assert!(notes.covering("other", &j, 100, ANY, now).is_none(), "another server");
        assert!(notes.covering("s", &w(2, 0).0, 100, ANY, now).is_none(), "another joiner");
        assert!(notes.covering("s", &j, 100, |s| s == "dev-x", now).is_none(), "a sender the ask does not bind");
        assert!(notes.covering("s", &j, 100, |s| s == "dev-j", now).is_some());
        assert!(notes.covering("s", &j, 100, ANY, now + KEEP_FOR).is_none(), "a note past its day");
        let (_, newer) = w(1, 200);
        notes.note("s", &j, "dev-j", newer, now);
        assert_eq!(notes.covering("s", &j, 0, ANY, now).map(|w| w.at), Some(200), "a sender's newer copy replaces its older");
        let (_, older) = w(1, 50);
        notes.note("s", &j, "dev-j", older, now);
        assert_eq!(notes.covering("s", &j, 0, ANY, now).map(|w| w.at), Some(200), "an older copy replaced a newer one");
        assert_eq!(notes.len(), 1);
    }

    /// Notes stay bounded: per joiner, and in all, where a flood through one server's door
    /// pushes out that server's notes, the joiner holding the most first, and no other's.
    #[test]
    fn t7w_notes_stay_bounded_and_a_flood_pushes_out_its_own() {
        let mut notes = Notes::default();
        let now = Instant::now();
        let (j, _) = w(1, 0);
        for d in 0..(PER_JOINER as i64 + 3) {
            let (_, wj) = w(1, 100 + d);
            notes.note("s", &j, &format!("dev-{d}"), wj, now);
        }
        assert_eq!(notes.len(), PER_JOINER, "one joiner's notes past its cap");
        assert!(notes.covering("s", &j, 100 + PER_JOINER as i64 + 2, ANY, now).is_some(), "the copy spending the most stays");
        let (h, wh) = w(2, 100);
        notes.note("honest", &h, "dev-h", wh, now);
        for i in 0..(MAX_NOTES as u32 * 2) {
            let (f, wf) = w(1000 + i, 100);
            notes.note("flooded", &f, &format!("f{i}"), wf, now);
            assert!(notes.len() <= MAX_NOTES, "the bound");
        }
        assert!(notes.covering("honest", &h, 100, ANY, now).is_some(), "another server's note survives the flood");
        assert!(notes.covering("flooded", &w(1000 + MAX_NOTES as u32 * 2 - 1, 0).0, 100, ANY, now).is_some(), "the flood's newest is held");
        assert!(notes.covering("flooded", &w(1000, 0).0, 100, ANY, now).is_none(), "its oldest gave way");
        let (k, wk) = w(3, 100);
        notes.note("s", &k, "dev-k", wk, now);
        for i in 0..(MAX_NOTES as u32) {
            let (f, wf) = w(5000 + i, 100);
            notes.note("s", &f, &format!("g{i}"), wf, now);
        }
        assert!(notes.covering("s", &k, 100, ANY, now).is_none(), "one server's own flood pushes out its older notes");
        assert!(notes.covering("honest", &h, 100, ANY, now).is_some(), "and still no other server's");
    }
}
