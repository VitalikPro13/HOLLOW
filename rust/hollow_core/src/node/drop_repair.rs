//! What the inbound rate limit dropped in our servers' channels (`frame_hold` had no more
//! room for it), asked for again from the sender itself: nobody else is sure to hold its
//! posts, as every member dropped much the same ones. A drop stays owed until its sender
//! answered that very ask, whatever other page brought rows of it meanwhile.
//!
//! The asks take turns by IDENTITY, one channel a turn, first come first served, so an
//! identity that owes without end (with any number of devices) costs another at most one
//! turn of waiting each time round.
//!
//! Everybody in the room lost the same posts at the same moment, so each member waits a
//! random while first, longer the more are online ([`spread`]), and asks only for what
//! that sender's frames held ([`LostRows`]), never for everyone's last half hour.

use std::collections::{HashMap, HashSet, VecDeque};
use std::hash::{BuildHasher, RandomState};
use std::sync::Arc;
use std::time::{Duration, Instant};

use super::channel_asks::{ChannelAsks, LostRows, Slot};
use super::sync_handler::Via;
use crate::crdt::server_state::ServerState;

/// Channel asks one server's drops may cost a second, and at once.
pub(crate) const SERVER_PER_SEC: f64 = 4.0;
const SERVER_BURST: f64 = 8.0;
/// The same over every server.
const ALL_PER_SEC: f64 = 8.0;
const ALL_BURST: f64 = 16.0;
/// Owed (server, device) pairs held; past it the identity owing the most gives one up.
pub(crate) const MAX_DEBTS: usize = 1024;
/// Topics remembered per sender; one that dropped more is asked for every channel.
pub(crate) const MAX_NAMED: usize = 16;
const MAX_NAME_LEN: usize = 160;
/// A debt's asks waiting for an answer: a sender that never answers slows only itself.
const MAX_WAITING: usize = 16;
/// Asks of one channel its sender may leave unanswered before another holder is asked.
const MAX_TRIES: u8 = 3;
/// Before a turn that could not go is tried again, and between looks for a sender that left.
const PAUSE: Duration = if cfg!(test) { Duration::from_millis(500) } else { Duration::from_secs(5) };
/// A sender gone this long is caught up with like anyone else on its return.
const KEEP: Duration = Duration::from_secs(6 * 3600);
/// How long a server's channel order is good for.
const ORDER_TTL: Duration = Duration::from_secs(30);
/// An ask stands this long, however slow the line its answer waits on: asked for again
/// sooner, the sender would upload the same rows twice. A harness test cannot wait for it.
const ASK_STANDS: Duration = if cfg!(test) { Duration::from_secs(3) } else { super::channel_asks::NEXT_PAGE_TTL };
/// Before the first, second and third repeat, counted from the end of the ask before.
const AGAIN_AFTER: [Duration; MAX_TRIES as usize] = [Duration::from_secs(20), Duration::from_secs(60), Duration::from_secs(180)];
/// Channel asks a second one sender's drops may bring it from a whole server, on average.
pub(crate) const ASKS_PER_SEC_AT_SENDER: f64 = 4.0;
/// A server this small asks at once.
const NO_SPREAD: usize = 8;
const MAX_SPREAD: Duration = Duration::from_secs(150);
/// The server sync's answer is small and may carry a removal, so it waits less.
const MAX_SERVER_SPREAD: Duration = Duration::from_secs(20);
/// Dropped frames sealed longer ago than this were a replay, not live.
const LIVE_MS: i64 = 30 * 60 * 1000;

/// How long the members of a room of `online` devices spread their asks of one sender.
pub(crate) fn spread(online: usize) -> Duration {
    if online <= NO_SPREAD {
        return Duration::ZERO;
    }
    Duration::from_secs_f64(online as f64 / ASKS_PER_SEC_AT_SENDER).min(MAX_SPREAD)
}

fn some_of(whole: Duration) -> Duration {
    whole.mul_f64((super::roster_check::random_u64() >> 11) as f64 / (1u64 << 53) as f64)
}

/// What the limiter dropped from one sender since its last repair.
#[derive(Clone, Debug, Default)]
pub(crate) struct Lost {
    /// Whom it counts against when the table is full ([`person`]).
    pub(crate) person: String,
    pub(crate) frames: u32,
    /// Where its topic frames went: a channel's posts and every change to them ride its
    /// topic.
    pub(crate) topics: Vec<LostTopic>,
    /// A dropped frame may have been a post of any channel (a direct one, or a topic past
    /// [`MAX_NAMED`]).
    pub(crate) unnamed: bool,
}

/// The dropped frames of one topic.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LostTopic {
    pub(crate) room: String,
    pub(crate) topic: String,
    /// When the oldest says it was sealed; `None` when one said nothing.
    pub(crate) sealed_ms: Option<i64>,
}

impl Lost {
    /// One more dropped frame. A room broadcast with no topic carries nothing a channel
    /// keeps (signals, hints, ops the server sync brings).
    pub(crate) fn note(&mut self, room: &str, topic: Option<&str>, direct: bool, sealed_ms: Option<i64>) {
        if direct {
            self.unnamed = true;
            return;
        }
        let Some(topic) = topic else { return };
        if let Some(t) = self.topics.iter_mut().find(|t| t.room == room && t.topic == topic) {
            t.sealed_ms = t.sealed_ms.zip(sealed_ms).map(|(a, b)| a.min(b));
        } else if self.topics.len() >= MAX_NAMED || room.len() + topic.len() > MAX_NAME_LEN {
            self.unnamed = true;
        } else {
            self.topics.push(LostTopic { room: room.to_string(), topic: topic.to_string(), sealed_ms });
        }
    }
}

/// A channel dropped frames named.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Named {
    pub(crate) cid: String,
    pub(crate) sealed_ms: Option<i64>,
}

/// The key of the entry a full table gives up: one of the identity holding the most of
/// them, by chance among equals. Never the oldest as such, which a crowd of newcomers
/// would make an honest one's.
pub(crate) fn heaviest<'a, K: std::hash::Hash>(
    entries: impl Iterator<Item = (K, &'a str)> + Clone,
    chance: &RandomState,
) -> Option<K> {
    let mut held: HashMap<&str, usize> = HashMap::new();
    for (_, identity) in entries.clone() {
        *held.entry(identity).or_default() += 1;
    }
    entries.max_by_key(|(key, identity)| (held[identity], chance.hash_one(key))).map(|(key, _)| key)
}

/// Where a debt's sender stands when its turn comes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Sender {
    Here,
    /// Offline or hidden: another holder may answer meanwhile, and the sender is asked
    /// once it is back.
    Away,
    /// We cannot tell whose device it is yet; its roster may be what was dropped.
    Unplaced,
    /// Removed, revoked or blocked, or the server is gone: nothing is owed.
    Refused,
}

/// Whom a turn asks.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Whom {
    Sender,
    Another,
}

/// One channel to ask for now.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Turn {
    pub(crate) sid: String,
    master: String,
    pub(crate) device: String,
    pub(crate) cid: String,
    pub(crate) whom: Whom,
    /// For a channel the dropped frames named, when the oldest was sealed.
    pub(crate) sealed_ms: Option<i64>,
    tries: u8,
}

struct Waiting {
    cid: String,
    asked: String,
    /// The ask still open, the next page's once one landed; `None` = none could go.
    nonce: Option<u64>,
    whom: Whom,
    tries: u8,
    heard: bool,
    /// It ended with nothing: when it goes again.
    again_at: Option<Instant>,
}

/// The rest of a server's channels, in the order they are asked for: `left` more from `at`.
struct Rest {
    order: Arc<[String]>,
    at: usize,
    left: usize,
}

struct Debt {
    owed_at: Instant,
    /// The channels the dropped frames named.
    named: Vec<Named>,
    all: bool,
    /// Named channels still to ask, and asks to repeat.
    next: VecDeque<(String, Whom, u8)>,
    rest: Option<Rest>,
    waiting: Vec<Waiting>,
    paused_until: Option<Instant>,
    /// How long the room spreads its asks of this sender, the first ones and those on its
    /// return alike.
    wait: Duration,
    /// Its sender was away for a turn: everything is asked of it again on its return.
    missed: bool,
}

impl Debt {
    fn has_work(&self) -> bool {
        !self.next.is_empty() || self.rest.as_ref().is_some_and(|r| r.left > 0) || (self.all && self.rest.is_none())
    }

    /// Wait a while of our own: every member would ask in this same second.
    fn spread_out(&mut self, now: Instant) {
        if !self.wait.is_zero() && self.paused_until.is_none_or(|at| at <= now) {
            self.paused_until = Some(now + some_of(self.wait));
        }
    }

    fn restart(&mut self, now: Instant) {
        self.spread_out(now);
        self.next = self.named.iter().map(|n| (n.cid.clone(), Whom::Sender, 0)).collect();
        self.rest = None;
        self.missed = false;
    }

    /// The next channel no dropped frame named.
    fn next_of_rest(&mut self) -> Option<(String, Whom, u8)> {
        let rest = self.rest.as_mut()?;
        while rest.left > 0 {
            let cid = rest.order.get(rest.at % rest.order.len())?;
            rest.left -= 1;
            rest.at += 1;
            if !self.named.iter().any(|n| n.cid == *cid) {
                return Some((cid.clone(), Whom::Sender, 0));
            }
        }
        None
    }

    /// An ask that ended with nothing goes again after a while, at last to someone else.
    /// `open` = whether the ask of this nonce to this device may still be answered.
    fn settle_waiting(&mut self, open: &dyn Fn(u64, &str) -> bool, now: Instant) {
        let (mut again, wait) = (Vec::new(), self.wait);
        self.waiting.retain_mut(|w| {
            let at = match w.again_at {
                Some(at) => at,
                None if w.nonce.is_some_and(|nonce| open(nonce, &w.asked)) => return true,
                None if w.heard || w.whom == Whom::Another => return false,
                None => {
                    let after = AGAIN_AFTER[usize::from(w.tries.clamp(1, MAX_TRIES)) - 1];
                    *w.again_at.insert(now + after + some_of(wait))
                }
            };
            if at > now {
                return true;
            }
            let whom = if w.tries < MAX_TRIES { w.whom } else { Whom::Another };
            again.push((w.cid.clone(), whom, w.tries));
            false
        });
        for ask in again {
            if !self.next.iter().any(|(cid, _, _)| *cid == ask.0) {
                self.next.push_back(ask);
            }
        }
    }

    fn may_go(&self, now: Instant) -> bool {
        self.has_work() && self.waiting.len() < MAX_WAITING && self.paused_until.is_none_or(|at| at <= now)
    }
}

struct Rate {
    tokens: f64,
    last: Instant,
}

impl Rate {
    fn refill(&mut self, per_sec: f64, burst: f64, now: Instant) -> bool {
        self.tokens = (self.tokens + now.saturating_duration_since(self.last).as_secs_f64() * per_sec).min(burst);
        self.last = now;
        self.tokens >= 1.0
    }
}

/// What the scheduler reads of the world, each asked only when a turn needs it.
pub(crate) struct View<'a> {
    pub(crate) master: &'a dyn Fn(&str) -> String,
    pub(crate) sender: &'a dyn Fn(&str, &str) -> Sender,
    /// A server's channels we may read, in the order to ask for them.
    pub(crate) channels: &'a dyn Fn(&str) -> Vec<String>,
}

/// What one identity's devices owe us in one server, by device.
type Owed = HashMap<String, Debt>;

#[derive(Default)]
pub(crate) struct DropRepairs {
    /// (server, identity) -> its devices' debts.
    debts: HashMap<(String, String), Owed>,
    /// Per server, the identities waiting for a turn, longest first; each once.
    turns: HashMap<String, VecDeque<String>>,
    /// The servers with someone waiting, longest first.
    servers: VecDeque<String>,
    rates: HashMap<String, Rate>,
    all: Option<Rate>,
    orders: HashMap<String, (Instant, Arc<[String]>)>,
    looked_at: Option<Instant>,
    chance: RandomState,
    /// Senders whose servers are to be synced again, and when.
    servers_due: Vec<(Instant, String)>,
}

impl DropRepairs {
    /// `device` of `master` lost us frames in `sid`: the channels it named, or any of them
    /// (`all`), asked for after some of `wait`. A second drop joins the first and never
    /// moves its identity's turn.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn owe(&mut self, sid: &str, device: &str, master: &str, named: Vec<Named>, all: bool, wait: Duration, now: Instant) {
        if named.is_empty() && !all {
            return;
        }
        let owed = self.debts.entry((sid.to_string(), master.to_string())).or_default();
        let debt = owed.entry(device.to_string()).or_insert_with(|| Debt {
            owed_at: now,
            named: Vec::new(),
            all: false,
            next: VecDeque::new(),
            rest: None,
            waiting: Vec::new(),
            paused_until: None,
            wait,
            missed: false,
        });
        debt.wait = debt.wait.max(wait);
        debt.spread_out(now);
        for n in named {
            // An answer on its way may have left before this drop.
            debt.waiting.retain(|w| w.cid != n.cid);
            if !debt.next.iter().any(|(c, _, _)| *c == n.cid) {
                debt.next.push_back((n.cid.clone(), Whom::Sender, 0));
            }
            if let Some(held) = debt.named.iter_mut().find(|h| h.cid == n.cid) {
                held.sealed_ms = held.sealed_ms.zip(n.sealed_ms).map(|(a, b)| a.min(b));
            } else if debt.named.len() < MAX_NAMED {
                debt.named.push(n);
            } else {
                debt.all = true;
            }
        }
        if all {
            debt.all = true;
            // On from where it stands, once round: begun again each time, a server of
            // many channels would never see its last ones asked for.
            if let Some(rest) = debt.rest.as_mut() {
                rest.left = rest.order.len();
            }
        }
        self.queue(sid, master);
        self.bound();
    }

    fn bound(&mut self) {
        while self.len() > MAX_DEBTS {
            let entries = self.debts.iter().flat_map(|(k, owed)| {
                // Filed under its own id = a device we cannot place, and all those count as one.
                let who = if owed.contains_key(&k.1) { "" } else { k.1.as_str() };
                owed.keys().map(move |device| ((k, device), who))
            });
            let Some((key, device)) = heaviest(entries, &self.chance).map(|(k, d)| (k.clone(), d.clone())) else { return };
            hollow_log!("[HOLLOW-SYNC] Too many dropped channels owed: giving up {device}'s in {}", key.0);
            self.forget(&key, &device);
        }
    }

    fn forget(&mut self, key: &(String, String), device: &str) {
        if let Some(owed) = self.debts.get_mut(key) {
            owed.remove(device);
            if owed.is_empty() {
                self.debts.remove(key);
            }
        }
    }

    fn len(&self) -> usize {
        self.debts.values().map(HashMap::len).sum()
    }

    fn queue(&mut self, sid: &str, master: &str) {
        let turns = self.turns.entry(sid.to_string()).or_default();
        if !turns.iter().any(|m| m == master) {
            turns.push_back(master.to_string());
        }
        if !self.servers.iter().any(|s| s == sid) {
            self.servers.push_back(sid.to_string());
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.debts.is_empty()
    }

    /// Whether any debt may take a turn now.
    fn wants_turn(&self, now: Instant) -> bool {
        self.debts.values().flat_map(HashMap::values).any(|d| d.may_go(now))
    }

    /// The next channel ask the rates allow, with the turn it uses up. `None` = nobody may
    /// go now.
    pub(crate) fn next(&mut self, view: &View, now: Instant) -> Option<Turn> {
        if !self.all.get_or_insert(Rate { tokens: ALL_BURST, last: now }).refill(ALL_PER_SEC, ALL_BURST, now) {
            return None;
        }
        for _ in 0..self.servers.len() {
            let sid = self.servers.pop_front()?;
            let rate = self.rates.entry(sid.clone()).or_insert(Rate { tokens: SERVER_BURST, last: now });
            let turn = if rate.refill(SERVER_PER_SEC, SERVER_BURST, now) { self.next_in(&sid, view, now) } else { None };
            if self.turns.get(&sid).is_some_and(|t| !t.is_empty()) {
                self.servers.push_back(sid.clone());
            } else {
                self.turns.remove(&sid);
            }
            if turn.is_some() {
                for rate in self.rates.get_mut(&sid).into_iter().chain(self.all.as_mut()) {
                    rate.tokens -= 1.0;
                }
                return turn;
            }
        }
        None
    }

    fn next_in(&mut self, sid: &str, view: &View, now: Instant) -> Option<Turn> {
        for _ in 0..self.turns.get(sid)?.len() {
            let master = self.turns.get_mut(sid)?.pop_front()?;
            let turn = self.turn_of(sid, &master, view, now);
            let key = (sid.to_string(), master);
            // To the back whether it went or not: a debt that waits holds nobody up.
            if self.debts.get(&key).is_some_and(|owed| owed.values().any(|d| d.has_work() || !d.waiting.is_empty())) {
                self.turns.get_mut(sid)?.push_back(key.1);
            }
            if turn.is_some() {
                return turn;
            }
        }
        None
    }

    /// `master`'s turn: a named channel first, else the device owed longest.
    fn turn_of(&mut self, sid: &str, master: &str, view: &View, now: Instant) -> Option<Turn> {
        let key = (sid.to_string(), master.to_string());
        let mut devices: Vec<(bool, Instant, String)> = self
            .debts
            .get(&key)?
            .iter()
            .filter(|(_, d)| d.may_go(now))
            .map(|(device, d)| (d.next.is_empty(), d.owed_at, device.clone()))
            .collect();
        devices.sort();
        for (unnamed, _, device) in devices {
            let sender = (view.sender)(sid, &device);
            if sender == Sender::Refused {
                hollow_log!("[HOLLOW-SYNC] {device} may no longer be asked for the frames it lost in {sid}");
                self.forget(&key, &device);
                continue;
            }
            let needs_order = unnamed && sender != Sender::Unplaced && self.debts.get(&key)?.get(&device)?.rest.is_none();
            let order = needs_order.then(|| self.order(sid, view, now));
            let debt = self.debts.get_mut(&key)?.get_mut(&device)?;
            if sender == Sender::Unplaced {
                debt.paused_until = Some(now + PAUSE);
                continue;
            }
            if let Some(order) = order {
                debt.rest = Some(Rest { at: 0, left: order.len(), order });
            }
            let away = sender == Sender::Away;
            let Some((cid, whom, tries)) = debt.next.pop_front().or_else(|| debt.next_of_rest()) else { continue };
            debt.missed |= away;
            let whom = if away { Whom::Another } else { whom };
            let sealed_ms = debt.named.iter().find(|n| n.cid == cid).and_then(|n| n.sealed_ms);
            return Some(Turn { sid: key.0, master: key.1, device, cid, whom, sealed_ms, tries });
        }
        None
    }

    fn order(&mut self, sid: &str, view: &View, now: Instant) -> Arc<[String]> {
        self.orders.retain(|_, (at, _)| now.saturating_duration_since(*at) < ORDER_TTL);
        self.orders.entry(sid.to_string()).or_insert_with(|| (now, (view.channels)(sid).into())).1.clone()
    }

    fn debt_of(&mut self, turn: &Turn) -> Option<&mut Debt> {
        self.debts.get_mut(&(turn.sid.clone(), turn.master.clone()))?.get_mut(&turn.device)
    }

    /// `turn`'s ask went to `asked` as `nonce`.
    pub(crate) fn sent(&mut self, turn: Turn, asked: &str, nonce: Option<u64>) {
        self.wait_on(turn, asked, nonce, None);
    }

    /// `turn`'s ask could not go now: it stays owed, and holds up no other channel.
    pub(crate) fn held_up(&mut self, turn: Turn, now: Instant) {
        self.wait_on(turn, "", None, Some(now + PAUSE));
    }

    fn wait_on(&mut self, turn: Turn, asked: &str, nonce: Option<u64>, again_at: Option<Instant>) {
        let tries = if again_at.is_some() { turn.tries } else { turn.tries.saturating_add(1) };
        if let Some(debt) = self.debt_of(&turn) {
            debt.waiting.push(Waiting { cid: turn.cid, asked: asked.to_string(), nonce, whom: turn.whom, tries, heard: false, again_at });
        }
    }

    /// Sync the servers we share with `peer` again after some of `wait`.
    pub(crate) fn owe_servers(&mut self, peer: &str, wait: Duration, now: Instant) {
        if !self.servers_due.iter().any(|(_, p)| p == peer) {
            self.servers_due.push((now + some_of(wait.min(MAX_SERVER_SPREAD)), peer.to_string()));
        }
    }

    pub(crate) fn take_servers_due(&mut self, now: Instant) -> Vec<String> {
        let (due, later): (Vec<_>, Vec<_>) = std::mem::take(&mut self.servers_due).into_iter().partition(|(at, _)| *at <= now);
        self.servers_due = later;
        due.into_iter().map(|(_, peer)| peer).collect()
    }

    /// A page of `cid` from `from` landed for our ask `ask` (`None`: an old app names none).
    /// `follow` = the ask for its next page, which this one's end waits for.
    pub(crate) fn heard(&mut self, sid: &str, cid: &str, from: &str, ask: Option<u64>, follow: Option<u64>) {
        for ((s, _), owed) in &mut self.debts {
            if s != sid {
                continue;
            }
            for w in owed.values_mut().flat_map(|d| d.waiting.iter_mut()) {
                if w.cid != cid || w.asked != from || (ask.is_some() && w.nonce != ask) {
                    continue;
                }
                match follow {
                    Some(_) => w.nonce = follow,
                    None => w.heard = true,
                }
            }
        }
    }

    /// Settle what was answered, repeat what was not, and take up a returned sender's
    /// debt again. `open` = whether the ask of this nonce to this device may still be
    /// answered.
    pub(crate) fn settle(&mut self, view: &View, open: &dyn Fn(u64, &str) -> bool, now: Instant) {
        if self.looked_at.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(500)) {
            return;
        }
        self.looked_at = Some(now);
        let (mut queue, mut placed) = (Vec::new(), Vec::new());
        for ((sid, master), owed) in &mut self.debts {
            owed.retain(|device, debt| {
                debt.settle_waiting(open, now);
                if now.saturating_duration_since(debt.owed_at) >= KEEP {
                    return false;
                }
                if !debt.has_work() && debt.waiting.is_empty() {
                    if !debt.missed {
                        return false;
                    }
                    match (view.sender)(sid, device) {
                        Sender::Refused => return false,
                        Sender::Here => debt.restart(now),
                        Sender::Away | Sender::Unplaced => return true,
                    }
                }
                queue.push((sid.clone(), master.clone()));
                true
            });
            // Only a device we could not place was filed under its own id.
            if owed.contains_key(master) {
                let real = (view.master)(master);
                if real != *master {
                    placed.push(((sid.clone(), master.clone()), real));
                }
            }
        }
        self.debts.retain(|_, owed| !owed.is_empty());
        for (sid, master) in queue {
            self.queue(&sid, &master);
        }
        for (key, real) in placed {
            // Owed afresh, so what the person already owes for that device stays.
            for (device, debt) in self.debts.remove(&key).into_iter().flatten() {
                self.owe(&key.0, &device, &real, debt.named, debt.all, debt.wait, now);
            }
        }
        let turns = &self.turns;
        self.rates.retain(|sid, rate| {
            rate.refill(SERVER_PER_SEC, SERVER_BURST, now);
            turns.contains_key(sid) || rate.tokens < SERVER_BURST
        });
    }

    /// TEST-ONLY: every (server, device) owed.
    #[cfg(test)]
    pub(crate) fn owed(&self) -> Vec<(String, String)> {
        self.debts.iter().flat_map(|((sid, _), owed)| owed.keys().map(move |d| (sid.clone(), d.clone()))).collect()
    }

    /// TEST-ONLY: every channel owed by name.
    #[cfg(test)]
    fn names(&self) -> Vec<String> {
        let mut all: Vec<String> = self.debts.values().flat_map(HashMap::values).flat_map(|d| d.named.iter().map(|n| n.cid.clone())).collect();
        all.sort();
        all
    }
}

/// Every server `peer`'s dropped frames may be owed in, with the channels they named.
pub(crate) fn owe_all(
    repairs: &mut DropRepairs,
    peer: &str,
    lost: &Lost,
    server_states: &HashMap<String, ServerState>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_master: &str,
    now: Instant,
) {
    let master = super::resolver::resolve(peer);
    for (sid, state) in server_states {
        let in_room = ws_room_peers.get(sid).is_some_and(|peers| peers.contains(peer));
        if state.is_deleted() || !state.keeps_peer(local_master) || !(state.keeps_peer(peer) || (in_room && unplaced(peer))) {
            continue;
        }
        let topics: Vec<&LostTopic> = lost.topics.iter().filter(|t| t.room == *sid).collect();
        let named = if topics.is_empty() {
            Vec::new()
        } else {
            let of = |cid: &String| {
                let topic = super::ring_auth::topic(state, cid);
                topics.iter().find(|t| t.topic == topic).map(|t| Named { cid: cid.clone(), sealed_ms: t.sealed_ms })
            };
            state.channels.keys().filter_map(of).collect()
        };
        repairs.owe(sid, peer, &master, named, lost.unnamed, wait_in(ws_room_peers, sid), now);
    }
}

/// How long the members online in `sid` spread asks of one sender.
fn wait_in(ws_room_peers: &HashMap<String, HashSet<String>>, sid: &str) -> Duration {
    spread(ws_room_peers.get(sid).map_or(0, HashSet::len))
}

/// The longest such spread over the servers `peer` is in with us.
pub(crate) fn longest_wait(server_states: &HashMap<String, ServerState>, ws_room_peers: &HashMap<String, HashSet<String>>, peer: &str) -> Duration {
    server_states
        .keys()
        .filter(|sid| ws_room_peers.get(*sid).is_some_and(|peers| peers.contains(peer)))
        .map(|sid| wait_in(ws_room_peers, sid))
        .max()
        .unwrap_or_default()
}

/// What a turn's ask is narrowed to. A replay's frames and unnamed ones may lie anywhere,
/// so the sender's usual mark and the gap digest look for them.
fn lost_rows(turn: &Turn) -> LostRows {
    let live = turn.sealed_ms.filter(|at| super::types::now_ms().saturating_sub(*at) < LIVE_MS);
    LostRows { author: turn.master.clone(), sealed_ms: live, gap: live.is_none() }
}

/// A device whose roster we never got.
pub(crate) fn unplaced(peer: &str) -> bool {
    super::resolver::resolve(peer) == peer && !super::resolver::is_known_master(peer) && !super::resolver::is_revoked(peer)
}

/// Whom a table that bounds a crowd charges `peer` to: its person, and all the devices we
/// cannot place to one and the same, as anybody can mint those.
pub(crate) fn person(peer: &str) -> String {
    if unplaced(peer) { String::new() } else { super::resolver::resolve(peer) }
}

fn sender_of(
    sid: &str,
    device: &str,
    server_states: &HashMap<String, ServerState>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_master: &str,
) -> Sender {
    let Some(state) = server_states.get(sid).filter(|s| !s.is_deleted() && s.is_member(local_master)) else { return Sender::Refused };
    if super::resolver::is_revoked(device) || super::blocklist::is_blocked(device) {
        return Sender::Refused;
    }
    if !state.is_member(&super::resolver::resolve(device)) {
        return if unplaced(device) { Sender::Unplaced } else { Sender::Refused };
    }
    // Not by the way back kept to a peer the relay hides (`send_room_for_peer`): that one
    // outlives its leaving, and the repair would ask nobody else.
    if super::crypto_handler::ws_room_for_peer(ws_room_peers, device).is_some() { Sender::Here } else { Sender::Away }
}

/// The readable channels of a server: on screen first, then the newest activity.
fn channel_order(store: &crate::storage::MessageStore, state: &ServerState, sid: &str, local_master: &str) -> Vec<String> {
    let mut all: Vec<(bool, std::cmp::Reverse<i64>, String)> = state
        .channels
        .keys()
        .filter(|cid| super::sync_handler::fill_visible(state, sid, local_master, cid))
        .map(|cid| {
            let newest = store.get_latest_channel_timestamp(sid, cid).unwrap_or(None).unwrap_or(0);
            (!super::on_screen::channel_on_screen(sid, Some(cid)), std::cmp::Reverse(newest), cid.clone())
        })
        .collect();
    all.sort();
    all.into_iter().map(|(_, _, cid)| cid).collect()
}

/// Who else may bring a channel's posts of `device`: another device of its own person,
/// whom no member limits, else any holder.
fn another_holder(
    asks: &ChannelAsks,
    state: &ServerState,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    local_master: &str,
    sid: &str,
    cid: &str,
    device: &str,
) -> Option<String> {
    let holders = super::channel_asks::holders(ws_room_peers, state, local_master, cid);
    let own = holders.iter().find(|h| h.device != device && super::resolver::same_identity(&h.device, device));
    own.map(|h| h.device.clone())
        .or_else(|| asks.holder_order(sid, cid, &holders).into_iter().find(|d| d != device))
}

/// Ask for what is owed, as far as the rates allow. Each ask is a normal catch-up beside
/// any other in flight, so its page passes every gate one does.
#[allow(clippy::too_many_arguments)]
pub(crate) fn ask_owed(
    budget: &mut super::frame_budget::FrameBudget,
    asks: &mut ChannelAsks,
    server_states: &HashMap<String, ServerState>,
    ws_room_peers: &HashMap<String, HashSet<String>>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    local_master: &str,
    own_device: &str,
    db_path: &str,
    db_passphrase: &str,
    now: Instant,
) {
    if budget.repairs.is_empty() {
        return;
    }
    let sender = |sid: &str, device: &str| sender_of(sid, device, server_states, ws_room_peers, local_master);
    // Settling reads no channel list, and most ticks end there.
    let none = |_: &str| Vec::<String>::new();
    let view = View { master: &super::resolver::resolve, sender: &sender, channels: &none };
    // A device that left loses our ask, and we its answer.
    let open = |nonce: u64, device: &str| {
        asks.waited(nonce, now).is_some_and(|waited| waited < ASK_STANDS) && super::channel_asks::reachable(ws_room_peers, device)
    };
    budget.repairs.settle(&view, &open, now);
    if !budget.repairs.wants_turn(now) {
        return;
    }
    let Ok(store) = crate::storage::MessageStore::lease(db_path, db_passphrase) else { return };
    let channels = |sid: &str| server_states.get(sid).map(|s| channel_order(&store, s, sid, local_master)).unwrap_or_default();
    let view = View { channels: &channels, ..view };
    while let Some(turn) = budget.repairs.next(&view, now) {
        let Some(state) = server_states.get(&turn.sid) else { continue };
        // Left, hidden or deleted since: its posts are not ours to ask for.
        if !state.channels.contains_key(&turn.cid) || !super::sync_handler::fill_visible(state, &turn.sid, local_master, &turn.cid) {
            continue;
        }
        let from_sender = turn.whom == Whom::Sender && super::crypto_handler::sync_partner(Some(state), &turn.device, Some(&turn.cid));
        let to = if from_sender {
            Some(turn.device.clone())
        } else {
            another_holder(asks, state, ws_room_peers, local_master, &turn.sid, &turn.cid, &turn.device)
        };
        // Nobody else is online: the sender is asked on its return.
        let Some(to) = to else { continue };
        let mut via = Via::Paced(&mut *budget, own_device);
        let lost = Some(lost_rows(&turn));
        if super::sync_handler::send_catch_up_for(asks, &store, ws_cmd_tx, &mut via, &turn.sid, &turn.cid, &to, Slot::Aside, lost) {
            hollow_log!("[HOLLOW-SYNC] Asked {to} for what the rate limit dropped from {} in {}", turn.device, turn.cid);
            let nonce = asks.aside_nonce(&turn.sid, &turn.cid, &to);
            budget.repairs.sent(turn, &to, nonce);
        } else {
            budget.repairs.held_up(turn, now);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::node::resolver;

    fn at(t0: Instant, ms: u64) -> Instant {
        t0 + Duration::from_millis(ms)
    }

    fn names(of: &[&str]) -> Vec<Named> {
        of.iter().map(|c| Named { cid: c.to_string(), sealed_ms: None }).collect()
    }

    /// Devices are named `{identity}/{n}`.
    fn whose(device: &str) -> String {
        device.split('/').next().unwrap().to_string()
    }

    fn here(_: &str, _: &str) -> Sender {
        Sender::Here
    }

    fn hundred(_: &str) -> Vec<String> {
        (0..100).map(|i| format!("c{i:03}")).collect()
    }

    fn view<'a>(sender: &'a dyn Fn(&str, &str) -> Sender, channels: &'a dyn Fn(&str) -> Vec<String>) -> View<'a> {
        View { master: &whose, sender, channels }
    }

    fn owe(r: &mut DropRepairs, sid: &str, device: &str, named: &[&str], all: bool, now: Instant) {
        r.owe(sid, device, &whose(device), names(named), all, Duration::ZERO, now);
    }

    /// Every ask that goes from `from` to `to` ms, each answered at once, as (ms, turn).
    fn run(r: &mut DropRepairs, v: &View, t0: Instant, from: u64, to: u64) -> Vec<(u64, Turn)> {
        let mut out = Vec::new();
        for ms in (from..to).step_by(100) {
            r.settle(v, &|_, _| false, at(t0, ms));
            while let Some(turn) = r.next(v, at(t0, ms)) {
                r.sent(turn.clone(), &turn.device, Some(ms));
                r.heard(&turn.sid, &turn.cid, &turn.device, Some(ms), None);
                out.push((ms, turn));
            }
        }
        out
    }

    #[test]
    fn a_named_drop_costs_one_ask_and_is_over_once_answered() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let asks = run(&mut r, &view(&here, &hundred), t0, 0, 3_000);
        assert_eq!(asks.iter().map(|(_, t)| (t.cid.as_str(), t.device.as_str(), t.whom)).collect::<Vec<_>>(), [("c1", "a/1", Whom::Sender)]);
        assert!(r.is_empty(), "an answered drop stays owed");
        owe(&mut r, "s", "a/1", &[], false, t0);
        assert!(r.is_empty(), "a drop that names no channel owes one");
    }

    #[test]
    fn an_unnamed_drop_asks_every_channel_once_named_ones_first_inside_the_rate() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c050"], true, t0);
        let asks = run(&mut r, &view(&here, &hundred), t0, 0, 40_000);
        assert_eq!(asks[0].1.cid, "c050", "the named channel goes first");
        assert_eq!(asks[1].1.cid, "c000", "then the server's order");
        let distinct: HashSet<&str> = asks.iter().map(|(_, t)| t.cid.as_str()).collect();
        assert_eq!((asks.len(), distinct.len()), (100, 100), "each channel once");
        // 100 channels: 8 at once, then 4 a second.
        let last = asks.last().unwrap().0;
        assert!((22_000..=24_000).contains(&last), "the last channel was asked after {last} ms");
        assert!(r.is_empty());
        // One named in the middle of a sweep goes before the rest of it.
        owe(&mut r, "s", "a/1", &[], true, at(t0, 50_000));
        run(&mut r, &view(&here, &hundred), t0, 50_000, 51_000);
        owe(&mut r, "s", "a/1", &["c090"], false, at(t0, 51_000));
        assert_eq!(run(&mut r, &view(&here, &hundred), t0, 51_000, 53_000)[0].1.cid, "c090");
    }

    /// The bound the fairness rule gives: identities that owe without end, each with many
    /// devices and every channel, make another wait one turn each and no more.
    #[test]
    fn identities_that_owe_without_end_delay_another_by_one_turn_each() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        const BUSY: usize = 40;
        let v = view(&here, &hundred);
        let more = |r: &mut DropRepairs, now: Instant| {
            for i in 0..BUSY {
                for d in 0..5 {
                    owe(r, "s", &format!("busy{i}/{d}"), &["c001"], true, now);
                }
            }
        };
        more(&mut r, t0);
        run(&mut r, &v, t0, 0, 5_000);
        for round in 0..3u64 {
            let start = 5_000 + round * 40_000;
            owe(&mut r, "s", "good/1", &["c007", "c008"], false, at(t0, start));
            let mut asks = Vec::new();
            for step in 0..4 {
                // They lose more the whole time.
                more(&mut r, at(t0, start + step * 10_000));
                asks.extend(run(&mut r, &v, t0, start + step * 10_000, start + (step + 1) * 10_000));
            }
            let good: Vec<u64> = asks.iter().filter(|(_, t)| t.device == "good/1").map(|(ms, _)| ms - start).collect();
            assert_eq!(good.len(), 2, "round {round}: {good:?}");
            let bound = BUSY as u64 * 1_000 / 4 + 500;
            assert!(good[0] <= bound, "round {round}: the other repair waited {} ms, past {bound}", good[0]);
            let before = asks.iter().take_while(|(_, t)| t.device != "good/1");
            let mut turns: HashMap<String, usize> = HashMap::new();
            for (_, t) in before {
                *turns.entry(whose(&t.device)).or_default() += 1;
            }
            assert!(turns.values().all(|n| *n == 1), "somebody went twice while another waited: {turns:?}");
            assert!(asks.len() <= 40 * 4 + 8, "{} asks in 40 s", asks.len());
        }
    }

    #[test]
    fn servers_share_the_whole_rate_and_none_waits_on_a_busy_one() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        for s in 0..10 {
            owe(&mut r, &format!("busy{s}"), "crowd/1", &[], true, t0);
        }
        let v = view(&here, &hundred);
        run(&mut r, &v, t0, 0, 5_000);
        owe(&mut r, "quiet", "good/1", &["c1"], false, at(t0, 5_000));
        let asks = run(&mut r, &v, t0, 5_000, 15_000);
        let good = asks.iter().find(|(_, t)| t.sid == "quiet").expect("asked").0;
        assert!(good <= 5_000 + 11 * 125 + 200, "one turn for each server ahead: {good}");
        assert!(asks.len() <= 82, "{} asks in 10 s over every server", asks.len());
    }

    /// However slow its line, it is never asked while it may still answer, and each repeat
    /// waits longer than the last.
    #[test]
    fn a_silent_sender_is_asked_three_times_then_another_holder_once() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let v = view(&here, &hundred);
        let stands = super::super::channel_asks::NEXT_PAGE_TTL.as_millis() as u64;
        let mut asks: Vec<(u64, Whom)> = Vec::new();
        for ms in (0..2_000_000u64).step_by(500) {
            // An ask is known by when it went.
            r.settle(&v, &|nonce, _| ms - nonce < stands, at(t0, ms));
            while let Some(turn) = r.next(&v, at(t0, ms)) {
                asks.push((ms, turn.whom));
                r.sent(turn, "whoever", Some(ms));
            }
        }
        assert_eq!(asks.iter().map(|(_, whom)| *whom).collect::<Vec<_>>(), [Whom::Sender, Whom::Sender, Whom::Sender, Whom::Another]);
        let gaps: Vec<u64> = asks.windows(2).map(|w| w[1].0 - w[0].0 - stands).collect();
        for (gap, after) in gaps.iter().zip(AGAIN_AFTER) {
            let after = after.as_millis() as u64;
            assert!((after..=after + 1_000).contains(gap), "repeats came {gaps:?} ms after the ask before them ended");
        }
        assert!(r.is_empty(), "a sender that never answers is owed for ever");
    }

    /// An ask whose page never landed (dropped, refused) goes again though its record is
    /// gone, and only the page of that very ask ends it: another device's, or one of older
    /// history from the sender itself, brought none of the lost rows.
    #[test]
    fn only_the_page_of_its_own_ask_ends_a_drop() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let v = view(&here, &hundred);
        let again = |n: u64| at(t0, n * 100_000);
        let first = r.next(&v, t0).expect("asked");
        r.sent(first, "a/1", Some(1));
        r.settle(&v, &|_, _| false, at(t0, 600));
        assert_eq!(r.next(&v, at(t0, 600)), None, "asked again at once");
        r.settle(&v, &|_, _| false, again(1));
        let second = r.next(&v, again(1)).expect("asked again");
        r.sent(second, "a/1", Some(2));
        r.heard("s", "c1", "a/2", Some(2), None);
        r.heard("s", "c1", "a/1", Some(9), None);
        r.heard("s", "c2", "a/1", Some(2), None);
        r.settle(&v, &|_, _| false, again(2));
        r.settle(&v, &|_, _| false, again(3));
        let third = r.next(&v, again(3)).expect("another page answered it");
        r.sent(third, "a/1", Some(3));
        // A page with more to follow: the drop ends with the last one.
        r.heard("s", "c1", "a/1", Some(3), Some(4));
        r.settle(&v, &|nonce, _| nonce == 4, again(4));
        assert!(!r.is_empty(), "the pages after the first were forgotten");
        r.heard("s", "c1", "a/1", Some(4), None);
        r.settle(&v, &|_, _| false, again(5));
        assert!(r.is_empty());
        // An old app's page names no ask.
        owe(&mut r, "s", "a/1", &["c1"], false, again(6));
        let turn = r.next(&v, again(6)).unwrap();
        r.sent(turn, "a/1", Some(6));
        r.heard("s", "c1", "a/1", None, None);
        r.settle(&v, &|_, _| false, again(7));
        assert!(r.is_empty());
    }

    #[test]
    fn a_sender_that_never_answers_holds_up_only_itself() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "mute/1", &[], true, t0);
        let v = view(&here, &hundred);
        let mut asked = 0;
        for ms in (0..60_000).step_by(100) {
            r.settle(&v, &|_, _| true, at(t0, ms));
            while let Some(turn) = r.next(&v, at(t0, ms)) {
                asked += 1;
                r.sent(turn, "mute/1", Some(ms));
            }
        }
        assert_eq!(asked, MAX_WAITING, "asks piled up on one that never answers");
        owe(&mut r, "s", "good/1", &["c1"], false, at(t0, 60_000));
        assert_eq!(r.next(&v, at(t0, 60_000)).map(|t| t.device).as_deref(), Some("good/1"));
    }

    #[test]
    fn a_gone_senders_drop_goes_to_another_holder_and_to_it_on_its_return() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let away = |_: &str, _: &str| Sender::Away;
        let asks = run(&mut r, &view(&away, &hundred), t0, 0, 60_000);
        assert_eq!(asks.iter().map(|(_, t)| t.whom).collect::<Vec<_>>(), [Whom::Another], "one ask while it is away");
        assert!(!r.is_empty(), "the drop of a sender that left was forgotten");
        let back = run(&mut r, &view(&here, &hundred), t0, 60_000, 65_000);
        assert_eq!(back.iter().map(|(_, t)| (t.cid.as_str(), t.whom)).collect::<Vec<_>>(), [("c1", Whom::Sender)]);
        assert!(r.is_empty());
        // One that never returns is let go in the end.
        owe(&mut r, "s", "a/1", &["c1"], false, at(t0, 70_000));
        run(&mut r, &view(&away, &hundred), t0, 70_000, 72_000);
        r.settle(&view(&away, &hundred), &|_, _| false, at(t0, 72_000) + KEEP);
        assert!(r.is_empty(), "owed for good");
    }

    #[test]
    fn a_refused_senders_drop_is_let_go() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        let refused = |_: &str, _: &str| Sender::Refused;
        owe(&mut r, "s", "a/1", &["c1"], true, t0);
        assert_eq!(r.next(&view(&refused, &hundred), t0), None);
        assert!(r.is_empty());
        // Refused while away too.
        let away = |_: &str, _: &str| Sender::Away;
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        run(&mut r, &view(&away, &hundred), t0, 0, 2_000);
        assert!(!r.is_empty());
        r.settle(&view(&refused, &hundred), &|_, _| false, at(t0, 3_000));
        assert!(r.is_empty());
    }

    #[test]
    fn an_unplaced_sender_waits_and_then_counts_as_its_person() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        let unplaced = |_: &str, _: &str| Sender::Unplaced;
        r.owe("s", "a/1", "a/1", names(&["c1"]), false, Duration::ZERO, t0);
        assert_eq!(r.next(&view(&unplaced, &hundred), t0), None);
        assert!(!r.is_empty(), "the drop of a device we cannot place yet was forgotten");
        owe(&mut r, "s", "a/2", &["c2"], false, t0);
        r.settle(&view(&here, &hundred), &|_, _| false, at(t0, 600));
        assert_eq!(r.debts.keys().cloned().collect::<Vec<_>>(), [("s".to_string(), "a".to_string())], "one person, one place in the queue");
        let asks = run(&mut r, &view(&here, &hundred), t0, 1_200, 3_000);
        let mut devices: Vec<&str> = asks.iter().map(|(_, t)| t.device.as_str()).collect();
        devices.sort();
        assert_eq!(devices, ["a/1", "a/2"]);
    }

    #[test]
    fn a_second_drop_asks_again_past_an_answer_already_on_its_way() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let v = view(&here, &hundred);
        let turn = r.next(&v, t0).unwrap();
        r.sent(turn, "a/1", Some(1));
        owe(&mut r, "s", "a/1", &["c1"], false, at(t0, 100));
        r.heard("s", "c1", "a/1", Some(1), None);
        assert_eq!(r.next(&v, at(t0, 200)).map(|t| t.cid).as_deref(), Some("c1"), "the later drop was taken as answered");
    }

    /// The later drop's ask takes the place of the one still out: that one falling silent
    /// asks for nothing the new answer brought.
    #[test]
    fn a_second_drops_answer_ends_both() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1"], false, t0);
        let v = view(&here, &hundred);
        let first = r.next(&v, t0).unwrap();
        r.sent(first, "a/1", Some(1));
        owe(&mut r, "s", "a/1", &["c1"], false, at(t0, 100));
        let second = r.next(&v, at(t0, 200)).expect("SETUP the later drop was never asked for");
        r.sent(second, "a/1", Some(2));
        r.heard("s", "c1", "a/1", Some(2), None);
        r.settle(&v, &|_, _| false, at(t0, 1_000));
        assert!(r.is_empty(), "the ask before the second drop is still waited on");
    }

    #[test]
    fn a_turn_held_up_is_tried_again_and_holds_up_no_other_channel() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        owe(&mut r, "s", "a/1", &["c1", "c2"], false, t0);
        let v = view(&here, &hundred);
        let turn = r.next(&v, t0).unwrap();
        r.held_up(turn, t0);
        let other = r.next(&v, at(t0, 100)).expect("one channel in the way held up another");
        assert_eq!(other.cid, "c2");
        r.sent(other, "a/1", Some(1));
        r.settle(&v, &|_, _| true, at(t0, 200));
        assert_eq!(r.next(&v, at(t0, 200)), None, "tried again at once");
        r.settle(&v, &|_, _| true, t0 + PAUSE + Duration::from_millis(300));
        let again = r.next(&v, t0 + PAUSE + Duration::from_millis(300)).expect("a turn held up was forgotten");
        assert_eq!((again.cid.as_str(), again.tries), ("c1", 0));
    }

    #[test]
    fn a_full_table_gives_up_the_heaviest_identitys_drops() {
        let (t0, mut r) = (Instant::now(), DropRepairs::default());
        let known: Vec<String> = std::iter::once("good/1".to_string()).chain((0..200).map(|i| format!("other{i}/1"))).collect();
        for device in &known {
            owe(&mut r, "s", device, &["c1"], false, t0);
        }
        for d in 0..2 * MAX_DEBTS {
            owe(&mut r, "s", &format!("crowd/{d}"), &["c1"], false, at(t0, 2));
        }
        let honest = |r: &DropRepairs| r.owed().iter().filter(|(_, d)| known.contains(d)).count();
        assert_eq!((r.owed().len(), honest(&r)), (MAX_DEBTS, 201), "a crowd of one identity pushed others out");
        // Devices nobody can place, each a person of its own by its word.
        for d in 0..2 * MAX_DEBTS {
            let junk = format!("junk{d}");
            r.owe("s", &junk, &junk, names(&["c1"]), false, Duration::ZERO, at(t0, 3));
        }
        assert_eq!((r.owed().len(), honest(&r)), (MAX_DEBTS, 201), "a crowd of strangers pushed members out");
    }

    #[test]
    fn a_full_table_of_equals_gives_up_one_by_chance() {
        // By any fixed order the same one would always go.
        let entries: Vec<(usize, String)> = (0..50).map(|i| (i, format!("p{i}"))).collect();
        let mut gone: HashMap<usize, usize> = HashMap::new();
        for _ in 0..40 {
            let one = heaviest(entries.iter().map(|(i, p)| (*i, p.as_str())), &RandomState::new()).unwrap();
            *gone.entry(one).or_default() += 1;
        }
        assert!(gone.values().all(|n| *n < 20), "the same entry went again and again: {gone:?}");
    }

    #[test]
    fn what_a_dropped_frame_names() {
        let mut lost = Lost::default();
        lost.note("s", None, false, Some(5));
        assert!(lost.topics.is_empty() && !lost.unnamed, "a room signal owes a channel");
        for sealed in [7, 5, 9] {
            lost.note("s", Some("c1"), false, Some(sealed));
        }
        assert_eq!(lost.topics, [LostTopic { room: "s".into(), topic: "c1".into(), sealed_ms: Some(5) }]);
        lost.note("s", Some("c1"), false, None);
        assert_eq!((lost.topics[0].sealed_ms, lost.unnamed), (None, false), "a frame that says nothing may be of any age");
        for i in 0..MAX_NAMED {
            lost.note("s", Some(&format!("x{i}")), false, Some(1));
        }
        assert_eq!((lost.topics.len(), lost.unnamed), (MAX_NAMED, true), "past its names a drop is of any channel");
        let mut lost = Lost::default();
        lost.note("s", Some(&"x".repeat(MAX_NAME_LEN + 1)), false, None);
        assert!(lost.topics.is_empty() && lost.unnamed, "a name of any length was kept");
        let mut lost = Lost::default();
        lost.note("s", None, true, None);
        assert!(lost.unnamed, "a direct frame may be any channel's post");
    }

    /// 500 devices in a room lose the same burst in the same second.
    #[test]
    fn a_whole_rooms_asks_reach_one_sender_spread_out() {
        const MEMBERS: usize = 500;
        let t0 = Instant::now();
        let v = view(&here, &hundred);
        let mut members: Vec<DropRepairs> = (0..MEMBERS - 1).map(|_| DropRepairs::default()).collect();
        let mut servers = 0;
        for r in &mut members {
            r.owe("s", "a/1", "a", names(&["c1"]), false, spread(MEMBERS), t0);
            r.owe_servers("a/1", spread(MEMBERS), t0);
            servers += r.take_servers_due(t0 + Duration::from_secs(1)).len();
        }
        assert!(servers < 60, "{servers} server syncs in the first second");
        assert!(members.iter_mut().all(|r| r.take_servers_due(t0 + MAX_SERVER_SPREAD).len() <= 1 && r.servers_due.is_empty()));
        let mut per_second = vec![0usize; 160];
        for (second, n) in per_second.iter_mut().enumerate() {
            for r in &mut members {
                while let Some(turn) = r.next(&v, at(t0, second as u64 * 1_000)) {
                    *n += 1;
                    r.sent(turn, "a/1", Some(0));
                }
            }
        }
        let (all, last) = (per_second.iter().sum::<usize>(), per_second.iter().rposition(|n| *n > 0).unwrap());
        assert_eq!(all, MEMBERS - 1, "one ask each");
        assert!(last <= 126, "the last member asked after {last} s");
        let busiest = per_second.windows(10).map(|w| w.iter().sum::<usize>()).max().unwrap();
        assert!(busiest <= 80, "{busiest} asks in ten seconds");
        assert_eq!((spread(8), spread(100_000)), (Duration::ZERO, MAX_SPREAD));
    }

    /// The sender of a burst closes its app before most have asked and comes back, and then
    /// takes half a minute over each answer: its return sets off no rush, and no member
    /// asks it again while an ask of its own stands.
    #[test]
    fn a_returned_sender_is_asked_spread_out_and_once_at_a_time() {
        const MEMBERS: usize = 500;
        const GONE: std::ops::Range<u64> = 20..140;
        const ANSWERS_AFTER: u64 = 30;
        let t0 = Instant::now();
        let away = |_: &str, _: &str| Sender::Away;
        // Each member's debts and its ask in flight, known by the second it went.
        let mut members: Vec<(DropRepairs, Option<u64>)> = (0..MEMBERS - 1).map(|_| (DropRepairs::default(), None)).collect();
        for (r, _) in &mut members {
            r.owe("s", "a/1", "a", names(&["c1"]), false, spread(MEMBERS), t0);
        }
        let mut per_second = vec![0usize; 420];
        for second in 0..per_second.len() as u64 {
            let gone = GONE.contains(&second);
            let v = if gone { view(&away, &hundred) } else { view(&here, &hundred) };
            let now = at(t0, second * 1_000);
            for (r, asked) in &mut members {
                if gone {
                    *asked = None;
                } else if asked.is_some_and(|sent| second - sent >= ANSWERS_AFTER) {
                    r.heard("s", "c1", "a/1", asked.take(), None);
                }
                let standing = *asked;
                r.settle(&v, &|nonce, _| standing == Some(nonce), now);
                while let Some(turn) = r.next(&v, now) {
                    if turn.whom == Whom::Another {
                        r.sent(turn, "b/1", None);
                        continue;
                    }
                    assert_eq!(*asked, None, "a second ask beside one that still stands");
                    *asked = Some(second);
                    per_second[second as usize] += 1;
                    r.sent(turn, "a/1", Some(second));
                }
            }
        }
        assert!(members.iter().all(|(r, _)| r.is_empty()), "somebody was never answered");
        let back = &per_second[GONE.end as usize..];
        assert!(back.iter().sum::<usize>() >= MEMBERS / 2, "SETUP few had to ask after the return");
        let busiest = back.windows(10).map(|w| w.iter().sum::<usize>()).max().unwrap();
        assert!(busiest <= 80, "{busiest} asks in ten seconds after the return");
    }

    /// The sender's line drops for a moment with half the room's asks out: their repeats are
    /// spread too.
    #[test]
    fn asks_cut_off_together_are_not_repeated_together() {
        let t0 = Instant::now();
        let v = view(&here, &hundred);
        let mut at_once = 0;
        for _ in 0..200 {
            let mut r = DropRepairs::default();
            r.owe("s", "a/1", "a", names(&["c1"]), false, spread(500), t0);
            let cut = t0 + spread(500);
            let turn = r.next(&v, cut).expect("its own wait is over");
            r.sent(turn, "a/1", Some(1));
            r.settle(&v, &|_, _| false, cut);
            let soonest = cut + AGAIN_AFTER[0] + Duration::from_secs(1);
            r.settle(&v, &|_, _| false, soonest);
            at_once += usize::from(r.next(&v, soonest).is_some());
        }
        assert!(at_once < 20, "{at_once} of 200 repeated their ask within the same second");
    }

    /// A second burst finds the first one's debts open: its asks are spread like the first's.
    #[test]
    fn a_second_burst_sets_off_no_rush() {
        let t0 = Instant::now();
        let v = view(&here, &hundred);
        let mut at_once = 0;
        for _ in 0..200 {
            let mut r = DropRepairs::default();
            r.owe("s", "a/1", "a", names(&["c1"]), false, spread(500), t0);
            let later = t0 + spread(500);
            let turn = r.next(&v, later).expect("its own wait is over");
            r.sent(turn, "a/1", Some(1));
            r.owe("s", "a/1", "a", names(&["c1"]), false, spread(500), later);
            at_once += usize::from(r.next(&v, later + Duration::from_secs(1)).is_some());
            assert!(r.next(&v, later + spread(500)).is_some() || r.debts.values().flat_map(HashMap::values).all(|d| d.next.is_empty()));
        }
        assert!(at_once < 20, "{at_once} of 200 asked within a second of the second burst");
    }

    #[test]
    fn an_ask_is_narrowed_to_what_the_frames_held() {
        let turn = |sealed_ms| Turn { sid: "s".into(), master: "a".into(), device: "a/1".into(), cid: "c".into(), whom: Whom::Sender, sealed_ms, tries: 0 };
        let now = super::super::types::now_ms();
        assert_eq!(lost_rows(&turn(Some(now))), LostRows { author: "a".into(), sealed_ms: Some(now), gap: false });
        let anywhere = LostRows { author: "a".into(), sealed_ms: None, gap: true };
        assert_eq!(lost_rows(&turn(Some(now - LIVE_MS))), anywhere, "a replayed frame");
        assert_eq!(lost_rows(&turn(None)), anywhere);
    }

    /// What one member's repair costs the one who answers, in a channel busy with others:
    /// the lost sender's rows, never everyone's last half hour.
    #[test]
    fn a_repairs_answer_holds_only_the_lost_senders_rows() {
        use super::super::channel_asks::DeferredAsk;
        use super::super::types::{HavenMessage, MessageEnvelope};
        let open = || crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let (holder, asker) = (open(), open());
        let now = super::super::types::now_ms();
        let put = |store: &crate::storage::MessageStore, by: &str, i: i64, ts: i64| {
            let (text, mid) = (format!("{by} says {i}"), format!("{by}-{i}"));
            store
                .insert_channel_message("srv", "ch", by, &text, false, ts, None, None, Some(&mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
                .unwrap();
        };
        for store in [&holder, &asker] {
            store.begin_transaction().unwrap();
            for i in 0..2_000 {
                put(store, if i % 2 == 0 { "bob" } else { "cat" }, i, now - 1_700_000 + i * 800);
            }
            // The author was busy before the burst too.
            (0..300).for_each(|i| put(store, "ann", i, now - 1_500_000 + i));
            store.commit_transaction().unwrap();
        }
        let burst = |i: i64| now - 60_000 + (i - 300) * 100;
        holder.begin_transaction().unwrap();
        (300..525).for_each(|i| put(&holder, "ann", i, burst(i)));
        holder.commit_transaction().unwrap();
        // It lost 365 to 499, and has what came once it could keep frames again.
        (300..365).chain(500..525).for_each(|i| put(&asker, "ann", i, burst(i)));

        let page = |lost: Option<LostRows>| {
            let d = DeferredAsk { nonce: 7, device: "x".into(), sid: "srv".into(), cid: "ch".into(), from_row: None, cont: None, changes: false, paced: true, lost };
            let built = super::super::sync_handler::build_deferred_with(&asker, &d, || {}).expect("an ask");
            let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, .. } = built.request else { panic!("an ask") };
            let (envelope, _) = super::super::sync_handler::build_channel_sync_batch(&holder, "srv", "ch", since_timestamp, &sender_timestamps, gap.as_ref(), true, None, Default::default()).unwrap();
            let MessageEnvelope::ChannelSyncBatch { messages, .. } = &envelope else { panic!("a page") };
            (messages.iter().map(|m| m.s.clone()).collect::<HashSet<_>>(), messages.first().map(|m| m.t.clone()), gap.is_some(), messages.len())
        };
        // From the second before the first lost one was sealed, never from the start of the burst
        // or from the newest row held.
        let live = page(Some(LostRows { author: "ann".into(), sealed_ms: Some(burst(365) + 20), gap: false }));
        assert_eq!(live, (HashSet::from(["ann".to_string()]), Some("ann says 355".into()), false, 170));
        let replay = page(Some(LostRows { author: "ann".into(), sealed_ms: None, gap: true }));
        assert_eq!((replay.0, replay.2), (HashSet::from(["ann".to_string()]), true), "older rows are looked for by the digest");
        assert!(page(None).0.len() > 1, "SETUP the usual ask is served everyone's");
        // An author we hold nothing of is asked for in full.
        let stranger = page(Some(LostRows { author: "zed".into(), sealed_ms: Some(now), gap: false }));
        assert!(stranger.0.len() > 1);
    }

    /// The world the real asks see: a member here, one that left the server, one blocked,
    /// a channel we may not read.
    #[test]
    fn owed_asks_go_only_where_a_catch_up_may() {
        use crate::identity::native_identity::NativeKeypair;
        crate::crdt::set_identity_resolver(resolver::resolve);
        let id = |n: u8| NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, my_dev, m, dev, stranger, gone, other) = (id(11), id(12), id(13), id(14), id(15), id(16), id(17));
        resolver::update_many(&m, [dev.as_str()]);
        resolver::update_many(&stranger, [gone.as_str()]);
        let state = super::super::message_ops::test_members_state("srv-dr", &["c1", "c2"], &[&me, &m, &other]);
        let states = HashMap::from([("srv-dr".to_string(), state)]);
        let peers = |who: &[&String]| HashMap::from([("srv-dr".to_string(), who.iter().map(|p| p.to_string()).collect::<HashSet<_>>())]);
        let online = peers(&[&dev, &gone]);
        let now = Instant::now();
        let topic = |room: &str, cid: &str| LostTopic { room: room.into(), topic: super::super::ring_auth::topic(&states["srv-dr"], cid), sealed_ms: None };
        let lost = Lost { topics: vec![topic("srv-dr", "c1"), topic("else", "c2")], ..Lost::default() };

        let mut r = DropRepairs::default();
        owe_all(&mut r, &gone, &lost, &states, &online, &me, now);
        assert!(r.is_empty(), "a device of somebody who is no member is owed");
        owe_all(&mut r, &dev, &lost, &states, &online, &me, now);
        assert_eq!(r.names(), ["c1"], "another room's topic named a channel here");

        assert_eq!(sender_of("srv-dr", &dev, &states, &online, &me), Sender::Here);
        assert_eq!(sender_of("srv-dr", &dev, &states, &peers(&[]), &me), Sender::Away);
        assert_eq!(sender_of("srv-dr", &gone, &states, &online, &me), Sender::Refused, "no member");
        assert_eq!(sender_of("nowhere", &dev, &states, &online, &me), Sender::Refused);
        assert_eq!(sender_of("srv-dr", &id(18), &states, &online, &me), Sender::Unplaced);
        super::super::blocklist::block(&m);
        let blocked = sender_of("srv-dr", &dev, &states, &online, &me);
        super::super::blocklist::unblock(&m);
        assert_eq!(blocked, Sender::Refused, "a blocked person is asked for its posts");
        resolver::mark_revoked(std::slice::from_ref(&dev));
        let revoked = sender_of("srv-dr", &dev, &states, &online, &me);
        resolver::unmark_revoked(std::slice::from_ref(&dev));
        assert_eq!(revoked, Sender::Refused, "a removed device is asked");

        // Another holder: the sender's own other device first, never the sender itself.
        let asks = ChannelAsks::with_seed(1);
        let second = id(19);
        resolver::update_many(&m, [second.as_str()]);
        let find = |online: &HashMap<String, HashSet<String>>| another_holder(&asks, &states["srv-dr"], online, &me, "srv-dr", "c1", &dev);
        assert_eq!(find(&peers(&[&dev, &other, &second])).as_deref(), Some(second.as_str()));
        assert_eq!(find(&peers(&[&dev, &other])).as_deref(), Some(other.as_str()));
        assert_eq!(find(&peers(&[&dev, &gone, &my_dev])), None, "a stranger was asked for history");
        for d in [&dev, &gone, &second] {
            resolver::forget(d);
        }
    }

    /// The way back to a device that let us in outlives its presence.
    #[tokio::test]
    async fn a_sender_known_only_by_its_way_back_counts_as_away() {
        use crate::identity::native_identity::NativeKeypair;
        let id = |n: u8| NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, m, dev) = (id(61), id(62), id(63));
        let states = HashMap::from([("srv-wb".to_string(), super::super::message_ops::test_members_state("srv-wb", &["c1"], &[&me, &m]))]);
        resolver::update_many(&m, [dev.as_str()]);
        let nobody = HashMap::from([("srv-wb".to_string(), HashSet::new())]);
        let stands = super::super::door_room::with_heard_routes(async {
            super::super::door_room::note_heard(&dev, "srv-wb");
            sender_of("srv-wb", &dev, &states, &nobody, &me)
        })
        .await;
        resolver::forget(&dev);
        assert_eq!(stands, Sender::Away, "a sender no room shows is asked, and nobody else");
    }

    /// A device one identity removed and another's roster still counts: the link stands, the
    /// removal holds.
    #[test]
    fn a_device_any_roster_removed_is_asked_for_nothing() {
        use crate::identity::native_identity::NativeKeypair;
        crate::crdt::set_identity_resolver(resolver::resolve);
        let id = |n: u8| NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, m, dev, remover) = (id(51), id(52), id(53), id(54));
        let states = HashMap::from([("srv-rm".to_string(), super::super::message_ops::test_members_state("srv-rm", &["c1"], &[&me, &m]))]);
        let online = HashMap::from([("srv-rm".to_string(), HashSet::from([dev.clone()]))]);
        resolver::update_many(&m, [dev.as_str()]);
        let before = sender_of("srv-rm", &dev, &states, &online, &me);
        resolver::mark_revoked_by(&remover, std::slice::from_ref(&dev));
        resolver::update_many(&m, [dev.as_str()]);
        let (linked, after) = (resolver::resolve(&dev) == m, sender_of("srv-rm", &dev, &states, &online, &me));
        resolver::unmark_revoked(std::slice::from_ref(&dev));
        resolver::forget(&dev);
        assert_eq!((before, linked), (Sender::Here, true), "SETUP");
        assert_eq!(after, Sender::Refused, "a removed device is asked");
    }

    /// The sender still reads the channel its frames named and we no longer do.
    #[test]
    fn a_channel_hidden_from_us_is_never_asked_for() {
        use crate::crdt::operations::{CrdtPayload, MemberRole};
        use crate::identity::native_identity::NativeKeypair;
        crate::crdt::set_identity_resolver(resolver::resolve);
        let id = |n: u8| NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, my_dev, m, dev) = (id(61), id(62), id(63), id(64));
        resolver::update_many(&m, [dev.as_str()]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("m.db").to_string_lossy().to_string(), "ab".repeat(32));
        crate::storage::MessageStore::open(&path, &pass)
            .unwrap()
            .insert_channel_message("srv-hd", "staff", &m, "x", false, 1_000, None, None, Some("mid-staff"), None, None, Some(1_000_000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
        let mut states = HashMap::from([("srv-hd".to_string(), super::super::message_ops::test_members_state("srv-hd", &["staff"], &[&me, &m]))]);
        let online = HashMap::from([("srv-hd".to_string(), HashSet::from([dev.clone(), my_dev.clone()]))]);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let asked = |states: &HashMap<String, ServerState>| {
            let (mut budget, mut asks, now) = (super::super::frame_budget::FrameBudget::default(), ChannelAsks::with_seed(3), Instant::now());
            budget.repairs.owe("srv-hd", &dev, &m, names(&["staff"]), false, Duration::ZERO, now);
            ask_owed(&mut budget, &mut asks, states, &online, &ws_tx, &me, &my_dev, &path, &pass, now);
            asks.aside_nonce("srv-hd", "staff", &dev).is_some()
        };
        let open = asked(&states);
        let state = states.get_mut("srv-hd").unwrap();
        for payload in [
            CrdtPayload::RoleChanged { peer_id: m.clone(), role: MemberRole::Admin, priority: 2 },
            CrdtPayload::ChannelVisibilityChanged { channel_id: "staff".into(), visibility: "admin".into() },
        ] {
            let op = state.create_op(payload);
            state.apply_op(&op).unwrap();
        }
        let sees = (state.can_see_channel(&m, "staff"), state.can_see_channel(&me, "staff"));
        let hidden = asked(&states);
        resolver::forget(&dev);
        assert_eq!((open, sees), (true, (true, false)), "SETUP");
        assert!(!hidden, "a channel hidden from us was asked for");
    }

    /// The real ask, down to the job that builds it: only channels we may read, the one on
    /// screen first and then the newest, and nothing of a member who left.
    #[test]
    fn an_unnamed_drop_asks_only_for_channels_we_may_read() {
        use crate::crdt::operations::CrdtPayload;
        use crate::identity::native_identity::NativeKeypair;
        crate::crdt::set_identity_resolver(resolver::resolve);
        let id = |n: u8| NativeKeypair::from_secret_bytes(&[n; 32]).peer_id();
        let (me, my_dev, m, dev) = (id(31), id(32), id(33), id(34));
        resolver::update_many(&m, [dev.as_str()]);
        let tmp = crate::test_tmp::tempdir().unwrap();
        let (path, pass) = (tmp.path().join("m.db").to_string_lossy().to_string(), "ab".repeat(32));
        let store = crate::storage::MessageStore::open(&path, &pass).unwrap();
        for (cid, ts) in [("old", 1_000), ("new", 9_000), ("seen", 10), ("staff", 99_000)] {
            store
                .insert_channel_message("srv-as", cid, &m, "x", false, ts, None, None, Some(&format!("mid-{cid}")), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
                .unwrap();
        }
        let mut state = super::super::message_ops::test_members_state("srv-as", &["old", "new", "seen", "staff"], &[&me, &m]);
        let op = state.create_op(CrdtPayload::ChannelVisibilityChanged { channel_id: "staff".into(), visibility: "admin".into() });
        state.apply_op(&op).unwrap();
        let _reset = super::super::on_screen::OnScreenReset;
        super::super::on_screen::set_channels_on_screen([("srv-as".to_string(), "seen".to_string())]);
        // The founding channel holds nothing here.
        assert_eq!(channel_order(&store, &state, "srv-as", &me), ["seen", "new", "old", "srv-as-general"]);

        let mut states = HashMap::from([("srv-as".to_string(), state)]);
        let online = HashMap::from([("srv-as".to_string(), HashSet::from([dev.clone(), my_dev.clone()]))]);
        let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut asked = |states: &HashMap<String, ServerState>, named: &[&str], all: bool| {
            let (mut budget, mut asks, now) = (super::super::frame_budget::FrameBudget::default(), ChannelAsks::with_seed(3), Instant::now());
            budget.repairs.owe("srv-as", &dev, &m, names(named), all, Duration::ZERO, now);
            ask_owed(&mut budget, &mut asks, states, &online, &ws_tx, &me, &my_dev, &path, &pass, now);
            let cids: Vec<bool> = ["old", "new", "seen", "staff"].iter().map(|c| asks.aside_nonce("srv-as", c, &dev).is_some()).collect();
            (cids, asks.compare.take_deferred_devices_for_test().len())
        };
        assert_eq!(asked(&states, &[], true), (vec![true, true, true, false], 3), "the empty channel waits for its tail");
        assert_eq!(asked(&states, &["staff"], false), (vec![false; 4], 0), "asked for a channel we may not read");
        let op = states.get_mut("srv-as").unwrap().create_op(CrdtPayload::MemberRemoved { peer_id: m.clone(), seen: None });
        states.get_mut("srv-as").unwrap().apply_op(&op).unwrap();
        assert_eq!(asked(&states, &["old"], false), (vec![false; 4], 0), "asked one who left the server");
        resolver::forget(&dev);
    }

    /// A repair looks at one sender's rows, so a quiet answer to it never says the channel
    /// is whole here.
    #[test]
    fn a_repairs_answer_never_vouches_for_the_channel() {
        use super::super::channel_asks::{DeferredAsk, Shape};
        use super::super::sync_handler::{BuiltAsk, build_deferred_with, finish_change_digests};
        let store = crate::storage::MessageStore::open(":memory:", &"ab".repeat(32)).unwrap();
        let now_ms = super::super::types::now_ms();
        for (i, ago) in [40, 30, 20, 0].into_iter().enumerate() {
            let ts = now_ms - ago * 86_400_000 / 10;
            store
                .insert_channel_message("srv", "ch", "ann", "x", false, ts, None, None, Some(&format!("a{i}")), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
                .unwrap();
        }
        let checked = |lost: Option<LostRows>| {
            let (mut asks, now) = (ChannelAsks::with_seed(5), Instant::now());
            let shape = Shape::Asc { after: None, from_row: None, walk: false };
            let nonce = asks.record("srv", "ch", "dev", Slot::Aside, shape, None, now).unwrap();
            let d = DeferredAsk { nonce, device: "dev".into(), sid: "srv".into(), cid: "ch".into(), from_row: None, cont: None, changes: false, paced: false, lost };
            let built = build_deferred_with(&store, &d, || {}).unwrap();
            let built = BuiltAsk { digest: Some(super::super::types::GapDigest::default()), ..built };
            let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
            finish_change_digests(&mut asks, vec![(d, Some(built))], &ws_tx, &mut super::super::frame_budget::FrameBudget::default(), "me", &|_, _| true);
            asks.take("srv", "ch", "dev", nonce, now).unwrap().asked.check.unwrap().gap_ok
        };
        assert!(checked(None), "SETUP a usual ask's digest compares");
        assert!(!checked(Some(LostRows { author: "ann".into(), sealed_ms: None, gap: true })));
    }
}
