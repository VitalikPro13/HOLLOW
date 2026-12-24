//! Files leaving for whoever asks (`FileRequest`): what one identity, and everyone together,
//! may have staged in `files/`, and the asks that wait for room.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use super::file_handler::{rides_relay, WebrtcSends};
use super::file_transfer::DEFAULT_MAX_FILE_SIZE;
use super::ws_stream_transfer::{
    relay_askers, relay_share_of, relay_stream_admits, relay_stream_fits, take_cut_answers, RelayAdmit, RelayRank, MAX_RELAY_STREAMS_PER_ASKER, RELAY_STAGED_BYTES,
};

/// Files one identity may have on their way from us over both lanes: more than a chat asks
/// for at once, and an album of ten of the largest with room to spare.
const FILES_PER_ASKER: usize = 64;
const FILE_BYTES_PER_ASKER: u64 = 12 * DEFAULT_MAX_FILE_SIZE;
/// How many of an identity's relay places files fill. Shards ask for the rest: nothing
/// queues a refused shard, while a file that waits comes by itself.
const RELAY_PLACES_FOR_FILES: usize = MAX_RELAY_STREAMS_PER_ASKER / 2;
/// Relay room an ask that waited leaves free: what one download asks a file's author for at
/// once, each shard at most a third of its file. The queue would else keep the relay full,
/// and a reader refused one shard passes that device over for the whole download.
const PLACES_FOR_SHARDS: usize = super::vault_ops::AUTHOR_PIECES_AT_ONCE;
const BYTES_FOR_SHARDS: u64 = PLACES_FOR_SHARDS as u64 * DEFAULT_MAX_FILE_SIZE / 3;
/// Bytes all answers together may have staged for data channels.
const CHANNEL_STAGED_BYTES: u64 = 4 * RELAY_STAGED_BYTES;

/// Asks waiting at once: of one identity (what an asker of ours keeps open), and in all.
const WAITING_PER_ASKER: usize = 256;
const WAITING_MAX: usize = 1024;
/// How long an ask waits for a device that is away and has nothing on its way from us.
const WAIT_AWAY: Duration = Duration::from_secs(600);
/// Identities whose last turn is remembered: as many as can wait at once.
const TURNS_KEPT: usize = WAITING_MAX;
/// How often a file cut short waits again for one ask. An album outlives five lost sessions
/// of its asker, whenever they fall; a device that keeps coming back afresh must ask anew.
const RETURNS_PER_ASK: u8 = 5;
/// Files whose returns are counted: more than can wait and run on the relay together.
const RETURNS_KEPT: usize = 2 * WAITING_MAX;
/// Between two looks at a queue nobody could be served from.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// Waiting asks answered in one turn of the event loop, which reads and encrypts each file.
pub(crate) const ANSWERS_PER_TURN: usize = 2;

/// TEST-ONLY: bounds small enough for a harness to reach; 0 leaves the real one.
#[cfg(test)]
pub(crate) mod test_limits {
    use std::sync::atomic::{AtomicU64, Ordering};
    pub(crate) static ASKER: AtomicU64 = AtomicU64::new(0);
    pub(crate) static CHANNELS: AtomicU64 = AtomicU64::new(0);

    pub(crate) static AWAY_MS: AtomicU64 = AtomicU64::new(0);

    /// Sets them until dropped.
    pub(crate) struct Limits;
    impl Limits {
        pub(crate) fn away_ms(ms: u64) -> Self {
            AWAY_MS.store(ms, Ordering::SeqCst);
            Self
        }

        pub(crate) fn set(asker: u64, channels: u64) -> Self {
            ASKER.store(asker, Ordering::SeqCst);
            CHANNELS.store(channels, Ordering::SeqCst);
            Self
        }
    }
    impl Drop for Limits {
        fn drop(&mut self) {
            ASKER.store(0, Ordering::SeqCst);
            CHANNELS.store(0, Ordering::SeqCst);
            AWAY_MS.store(0, Ordering::SeqCst);
        }
    }

    pub(super) fn or(limit: &AtomicU64, real: u64) -> u64 {
        match limit.load(Ordering::SeqCst) {
            0 => real,
            set => set,
        }
    }
}

fn file_bytes_per_asker() -> u64 {
    #[cfg(test)]
    return test_limits::or(&test_limits::ASKER, FILE_BYTES_PER_ASKER);
    #[cfg(not(test))]
    FILE_BYTES_PER_ASKER
}

fn channel_staged_bytes() -> u64 {
    #[cfg(test)]
    return test_limits::or(&test_limits::CHANNELS, CHANNEL_STAGED_BYTES);
    #[cfg(not(test))]
    CHANNEL_STAGED_BYTES
}

fn waits_away() -> Duration {
    #[cfg(test)]
    return Duration::from_millis(test_limits::or(&test_limits::AWAY_MS, WAIT_AWAY.as_millis() as u64));
    #[cfg(not(test))]
    WAIT_AWAY
}

/// What one identity has on its way from us.
pub(crate) struct Share {
    pub(crate) sends: usize,
    pub(crate) bytes: u64,
    /// Of `sends`, those on the relay.
    relayed: usize,
    /// Whether the stream asked about already has a relay place, which a new one takes over.
    replaces: bool,
}

/// `asker`'s share, stream `id` left out: every relay stream of its identity, and on the data
/// channels its answers of one kind. Files and shards are counted apart there, so a channel
/// full of pictures never keeps a video from opening.
pub(crate) fn share_of(us: &str, asker: &str, id: &str, shards: bool, sends: &WebrtcSends) -> Share {
    let who = super::resolver::resolve(asker);
    let (relayed, relay_bytes, replaces) = relay_share_of(us, &who, id);
    let mut share = Share { sends: relayed, bytes: relay_bytes, relayed, replaces };
    for send in sends.values().filter(|s| s.answers_ask() && s.is_shard() == shards && super::resolver::resolve(&s.target) == who) {
        share.sends += 1;
        share.bytes = share.bytes.saturating_add(send.total_size);
    }
    share
}

/// Whether an answer of `len` bytes to `peer` finds no room on the data channels: a channel
/// that takes nothing leaves every answer on our disk, so all of them together are bounded.
/// It rides the relay then, whose own bound gives way to whoever holds least.
pub(crate) fn channels_full(us: &str, peer: &str, rank: RelayRank, len: u64, sends: &WebrtcSends) -> bool {
    let counts = |rank: RelayRank, to: &str| rank == RelayRank::Member && !super::resolver::same_identity(us, to);
    if !counts(rank, peer) {
        return false;
    }
    let staged: u64 = sends.values().filter(|s| counts(s.rank, &s.target)).map(|s| s.total_size).sum();
    staged.saturating_add(len) > channel_staged_bytes()
}

/// What an ask for a file we may serve gets.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FileAdmit {
    Start,
    /// It already streams to that device over the relay.
    Running,
    /// Its asker's own share is full.
    Later,
    /// Others fill the relay's room.
    RelayFull,
}

/// Whether an identity with `sends` files of `bytes` on their way has no share left for `len`.
fn share_full(sends: usize, bytes: u64, len: u64) -> bool {
    sends >= FILES_PER_ASKER || (sends > 0 && bytes.saturating_add(len) > file_bytes_per_asker())
}

/// Judges an ask for `len` bytes as stream `id`. Our own devices are outside every share.
/// A new ask may displace the heaviest asker's relay stream; one that `waited`, or whose
/// answer was dropped, never does, or the queue would keep cutting files off to send others.
fn admits(us: &str, asker: &str, id: &str, len: u64, waited: bool, webrtc_peers: &HashSet<String>, sends: &WebrtcSends) -> FileAdmit {
    let relay = rides_relay(us, webrtc_peers, sends, asker, id, RelayRank::Member, len);
    let room = if relay { relay_stream_admits(us, asker, id, RelayRank::Member, len) } else { RelayAdmit::Start };
    if room == RelayAdmit::Running {
        return FileAdmit::Running;
    }
    if super::resolver::same_identity(us, asker) {
        return FileAdmit::Start;
    }
    let share = share_of(us, asker, id, false, sends);
    let full = share_full(share.sends, share.bytes, len) || (relay && !share.replaces && share.relayed >= RELAY_PLACES_FOR_FILES);
    if full {
        return FileAdmit::Later;
    }
    if relay && (room == RelayAdmit::Busy || (waited && !relay_stream_fits(us, asker, id, len, PLACES_FOR_SHARDS, BYTES_FOR_SHARDS))) {
        return FileAdmit::RelayFull;
    }
    FileAdmit::Start
}

struct WaitingAsk {
    asker: String,
    file_id: String,
    len: u64,
    /// When its time began: it runs only while the asker is away and nothing of ours is on
    /// its way there.
    since: Instant,
}

/// Asks for files past their asker's share, and answers cut short. An asker hears nothing
/// meanwhile and most never ask the same holder twice, so we answer once there is room.
/// Every ask is judged again as it leaves the queue, by the `FileRequest` arm itself.
#[derive(Default)]
pub(crate) struct WaitingFileAsks {
    asks: VecDeque<WaitingAsk>,
    look_again: Option<Instant>,
    /// The identity the next room on the relay is kept for.
    kept_for: Option<String>,
    /// The turn in which each identity last had an answer begin, and the newest turn. Past
    /// the bound the longest ago is forgotten: never served goes first, where it was anyway.
    served: HashMap<String, u64>,
    turn: u64,
    /// The ask [`Self::next`] handed out last; any other that is judged is a new one.
    handed: Option<(String, String)>,
    /// How often each (asker, file) waited again since it was asked for, oldest first.
    returns: VecDeque<(String, String, u8)>,
}

impl WaitingFileAsks {
    pub(crate) fn is_empty(&self) -> bool {
        self.asks.is_empty()
    }

    /// Judges `asker`'s ask for `file_id`, and keeps it when it must wait. One that
    /// [`Self::next`] just handed out has its room already.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn judge(
        &mut self,
        us: &str,
        asker: &str,
        file_id: &str,
        id: &str,
        len: u64,
        webrtc_peers: &HashSet<String>,
        sends: &WebrtcSends,
    ) -> FileAdmit {
        if self.handed.take().is_none_or(|(a, f)| a != asker || f != file_id) {
            self.returns.retain(|(a, f, _)| a != asker || f != file_id);
        }
        let mut admit = admits(us, asker, id, len, false, webrtc_peers, sends);
        if admit == FileAdmit::Start && self.yields(us, asker, id, len, webrtc_peers, sends) {
            admit = FileAdmit::RelayFull;
        }
        if admit == FileAdmit::Start {
            self.note_served(super::resolver::resolve(asker));
        }
        match admit {
            FileAdmit::Later | FileAdmit::RelayFull => self.want(asker, file_id, len, false),
            FileAdmit::Start | FileAdmit::Running => self.asks.retain(|w| w.asker != asker || w.file_id != file_id),
        }
        admit
    }

    fn note_served(&mut self, who: String) {
        self.turn += 1;
        self.served.insert(who, self.turn);
        if self.served.len() > TURNS_KEPT
            && let Some(longest_ago) = self.served.iter().min_by_key(|(_, turn)| **turn).map(|(who, _)| who.clone())
        {
            self.served.remove(&longest_ago);
        }
    }

    /// Where `who`, with `bytes` on its way, stands in line, first the least: ties go to
    /// whoever was served longest ago, else a newcomer waits behind every long queue.
    fn standing(&self, who: &str, bytes: u64) -> (u64, Option<u64>) {
        (bytes, self.served.get(who).copied())
    }

    /// Whether an answer leaves the relay's next room to an identity that waits for it: only
    /// an asker who stands before that one goes ahead.
    fn yields(&self, us: &str, asker: &str, id: &str, len: u64, webrtc_peers: &HashSet<String>, sends: &WebrtcSends) -> bool {
        let who = super::resolver::resolve(asker);
        self.kept_for.as_ref().is_some_and(|kept| {
            *kept != who
                && !super::resolver::same_identity(us, asker)
                && self.asks.iter().any(|w| super::resolver::resolve(&w.asker) == *kept)
                && self.standing(kept, share_of(us, kept, "", false, sends).bytes) <= self.standing(&who, share_of(us, asker, id, false, sends).bytes)
                && rides_relay(us, webrtc_peers, sends, asker, id, RelayRank::Member, len)
        })
    }

    /// An answer to `asker` that its lane dropped: `true` when it may go on over the relay
    /// at once, else its ask waits again. `here`: whether `asker` can be reached.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn dropped(
        &mut self,
        us: &str,
        asker: &str,
        file_id: &str,
        id: &str,
        len: u64,
        here: bool,
        webrtc_peers: &HashSet<String>,
        sends: &WebrtcSends,
    ) -> bool {
        let admit = admits(us, asker, id, len, true, webrtc_peers, sends);
        if admit == FileAdmit::Running {
            return false;
        }
        let goes = here && admit == FileAdmit::Start && !self.yields(us, asker, id, len, webrtc_peers, sends);
        if !goes {
            self.come_back(asker, file_id, len);
        }
        goes
    }

    /// Takes back the answers whose relay streams were cut short, the oldest to go first
    /// again: else a phone that keeps losing its session would lose the same files each time.
    pub(crate) fn take_back(&mut self, us: &str) {
        for cut in take_cut_answers(us).into_iter().rev() {
            hollow_log!("[HOLLOW-FILE] The stream of {} to {} was cut short", cut.file_id, cut.target);
            self.come_back(&cut.target, &cut.file_id, cut.bytes);
        }
    }

    /// Queues the ask of an answer cut short, a few times for each ask: every return reads,
    /// encrypts and writes the file again, and a device can cut its answers off at will.
    fn come_back(&mut self, asker: &str, file_id: &str, len: u64) {
        let before = self.returns.iter().position(|(a, f, _)| a == asker && f == file_id);
        let times = before.and_then(|at| self.returns.remove(at)).map_or(0, |(.., n)| n);
        if times >= RETURNS_PER_ASK {
            hollow_log!("[HOLLOW-FILE] {file_id} was cut short {times} times on its way to {asker} before: dropped until it is asked for again");
            return;
        }
        self.returns.push_back((asker.to_string(), file_id.to_string(), times + 1));
        if self.returns.len() > RETURNS_KEPT {
            self.returns.pop_front();
        }
        self.want(asker, file_id, len, true);
    }

    /// Queues an ask, or starts the time of one already here again. `again`: its asker
    /// holds our header, so it goes ahead of the asks that never had an answer. Past the
    /// bound the identity with the most asks gives up its newest.
    fn want(&mut self, asker: &str, file_id: &str, len: u64, again: bool) {
        let since = Instant::now();
        if let Some(held) = self.asks.iter_mut().find(|w| w.asker == asker && w.file_id == file_id) {
            held.since = since;
            return;
        }
        let who = |w: &WaitingAsk| super::resolver::resolve(&w.asker);
        let mut shares: HashMap<String, usize> = HashMap::new();
        for w in &self.asks {
            *shares.entry(who(w)).or_default() += 1;
        }
        let asking = super::resolver::resolve(asker);
        let ours = shares.get(&asking).copied().unwrap_or(0);
        let gives_up = if ours >= WAITING_PER_ASKER {
            if !again {
                return;
            }
            Some(asking)
        } else if self.asks.len() >= WAITING_MAX {
            let Some((heaviest, most)) = shares.into_iter().max_by_key(|(_, n)| *n) else { return };
            if most <= ours + 1 {
                return;
            }
            Some(heaviest)
        } else {
            None
        };
        if let Some(at) = gives_up.and_then(|heaviest| self.asks.iter().rposition(|w| who(w) == heaviest)) {
            self.asks.remove(at);
        }
        let ask = WaitingAsk { asker: asker.to_string(), file_id: file_id.to_string(), len, since };
        if again {
            self.asks.push_front(ask);
        } else {
            self.asks.push_back(ask);
        }
    }

    /// The next ask there is room for now, as (device, file id). The oldest of each identity
    /// is judged, in the order of [`Self::standing`]; where the relay has no room for one,
    /// nobody after it starts there, so what frees up adds up until its file fits.
    pub(crate) fn next(
        &mut self,
        us: &str,
        ws_room_peers: &HashMap<String, HashSet<String>>,
        webrtc_peers: &HashSet<String>,
        sends: &WebrtcSends,
    ) -> Option<(String, String)> {
        use super::resolver::{is_bare_master, is_revoked, resolve, same_identity};
        let now = Instant::now();
        if self.asks.is_empty() || self.look_again.is_some_and(|at| now < at) {
            return None;
        }
        let mut here: HashMap<String, bool> = HashMap::new();
        for w in &self.asks {
            if !here.contains_key(&w.asker) {
                here.insert(w.asker.clone(), super::crypto_handler::send_room_for_peer(ws_room_peers, &w.asker).is_some());
            }
        }
        // Counted once per look: with many stalled askers there are thousands of sends.
        let mut on_channels: HashMap<String, (usize, u64)> = HashMap::new();
        for send in sends.values() {
            let files = on_channels.entry(resolve(&send.target)).or_default();
            if send.answers_ask() && !send.is_shard() {
                *files = (files.0 + 1, files.1.saturating_add(send.total_size));
            }
        }
        let relayed = relay_askers(us);
        // A device removed since it asked is no longer heard.
        self.asks.retain_mut(|w| {
            let who = resolve(&w.asker);
            if here[&w.asker] || relayed.contains(&who) || on_channels.contains_key(&who) {
                w.since = now;
            }
            w.since.elapsed() < waits_away() && !is_revoked(&w.asker) && !is_bare_master(&w.asker)
        });
        let mut judged = HashSet::new();
        let mut turns: Vec<((u64, Option<u64>), usize)> = Vec::new();
        for (at, w) in self.asks.iter().enumerate() {
            let who = resolve(&w.asker);
            if !here[&w.asker] || judged.contains(&who) {
                continue;
            }
            let (files, bytes) = on_channels.get(&who).copied().unwrap_or_default();
            if same_identity(us, &w.asker) || !share_full(files, bytes, w.len) {
                turns.push((self.standing(&who, bytes.saturating_add(relay_share_of(us, &who, "").1)), at));
            }
            judged.insert(who);
        }
        turns.sort_unstable();
        self.kept_for = None;
        let mut ready = None;
        for (_, at) in turns {
            let w = &self.asks[at];
            let id = super::file_handler::file_stream_id(&w.file_id, us, &w.asker);
            if self.kept_for.is_some()
                && !same_identity(us, &w.asker)
                && rides_relay(us, webrtc_peers, sends, &w.asker, &id, RelayRank::Member, w.len)
            {
                continue;
            }
            match admits(us, &w.asker, &id, w.len, true, webrtc_peers, sends) {
                FileAdmit::Start | FileAdmit::Running => {
                    ready = Some(at);
                    break;
                }
                FileAdmit::RelayFull => self.kept_for = Some(resolve(&w.asker)),
                FileAdmit::Later => {}
            }
        }
        self.look_again = ready.is_none().then(|| now + LOOK_EVERY);
        self.handed = self.asks.remove(ready?).map(|w| (w.asker, w.file_id));
        self.handed.clone()
    }
}

#[cfg(test)]
mod tests;
