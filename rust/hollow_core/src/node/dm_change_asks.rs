//! RAM state of the DM change compares (HOL-SEC-247): the responder's compare budget and
//! the answers it parks until a conversation is ready; the asker's records of what it
//! sent, the days a responder settled with it, the change parts it parks, the cursors a
//! page said to continue past and the continuations each chain may send. Never
//! persisted; every table is bounded, and a full one evicts from the identity holding
//! the most entries (ties: the identity that came last) in O(log n), so no friend or
//! stranger fills it for another and no write scans a table.

use std::collections::{BTreeSet, HashMap, VecDeque};
use std::time::{Duration, Instant};

use super::types::{ChangeEcho, GapDay, GapDigest, RowCursor};

/// Change compares a responder answers per (asker device, conversation) a window: a
/// full continuation chain plus a few routine asks (review N1).
pub(crate) const DM_COMPARE_BUDGET: usize = DM_CHAIN_MAX + 8;
/// Change compares a responder answers per asker device a window, over every
/// conversation: two full sibling asks, so a sibling naming many conversations never
/// multiplies the per-conversation budget (the channel side's per-device total).
pub(crate) const DM_DEVICE_COMPARE_BUDGET: usize = 2 * DM_SIBLING_COMPARE_MAX;
const COMPARE_WINDOW: Duration = Duration::from_secs(60);
/// Keys of the budget map and of the sent records.
pub(crate) const DM_KEYS_MAX: usize = 4_096;
/// Parked answers (responder) and parked change parts (asker), each.
pub(crate) const DM_PARKED_MAX: usize = 256;
pub(crate) const DM_PARKED_TTL: Duration = Duration::from_secs(30);
/// How long a sent record answers pages.
pub(crate) const DM_SENT_TTL: Duration = Duration::from_secs(10 * 60);
/// Settled days remembered, and for how long.
pub(crate) const DM_SETTLED_MAX: usize = 4_096;
const DM_SETTLED_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Days one echo may name: a digest spans at most 31 days, so 32 day indexes. A longer
/// echo answers nothing (the channel side's `ECHO_DAYS_MAX`, HOL-SEC-245).
pub(crate) const ECHO_DAYS_MAX: usize = 32;
/// Settled days one (device, conversation) keeps: a full digest of each part.
pub(crate) const DM_SETTLED_PER_CONVO: usize = 2 * ECHO_DAYS_MAX;
/// Continuations per (device, conversation) in a rolling window (review N8).
pub(crate) const DM_CHAIN_MAX: usize = 20;
const DM_CHAIN_WINDOW: Duration = Duration::from_secs(10 * 60);
/// Conversations one sibling ask compares (review S4a).
pub(crate) const DM_SIBLING_COMPARE_MAX: usize = 128;
/// A continuation waits this long for the rest of an ask's part pages.
pub(crate) const DM_CONTINUE_AFTER: Duration = Duration::from_secs(2);
const WANTED_MAX: usize = 256;
/// Pages one ask of ours may bring (HOL-SEC-259): a routine answer's gap, main, change (now or
/// parked until the responder's keys are fresh) and storage-node ref pages.
pub(crate) const DM_PAGES_PER_ASK: u32 = 4;
/// Pages a device may hold credit for at once, however often we ask it.
pub(crate) const DM_PAGE_CREDITS_MAX: u32 = 16;
/// How long an ask's credit stands: an answer queued for an Olm session comes late.
pub(crate) const DM_PAGE_ASK_TTL: Duration = Duration::from_secs(30 * 60);
/// Next pages we ask one friend IDENTITY for a window, over all its devices: a chain
/// longer than this waits for the window, so what its pages cost us to verify is paced by
/// our own asks (HOL-SEC-259).
pub(crate) const DM_PAGES_PER_WINDOW: usize = 24;
/// Of an identity's page window, what history fill asks leave to catch-up pages.
pub(crate) const DM_FILL_RESERVE: usize = 8;
pub(crate) const DM_PAGE_WINDOW: Duration = Duration::from_secs(60);
/// Next-page asks one device may have waiting for the window.
const DM_HELD_PER_DEVICE: usize = DM_PAGES_PER_ASK as usize;

/// Posts whose storage-node ref one routine ask names (0.16).
pub(crate) const REFS_PER_ASK: usize = 64;
/// Posts read when picking them.
pub(crate) const REFS_READ_MAX: usize = 1_024;
/// The refs asked of each device that are remembered: a full book asks for no more.
const REF_ASKS_MAX: usize = 4_096;
/// A device that gave no ref is asked for it once more this long after (the answer may have
/// died with a socket), then not before [`REF_ASK_TTL`], however often it connects.
const REF_ASK_AGAIN: Duration = Duration::from_secs(10 * 60);
const REF_ASK_TTL: Duration = Duration::from_secs(24 * 60 * 60);

type Key = (String, String);

/// The DM pages one device may still send us (HOL-SEC-259).
#[derive(Debug, Default)]
pub(crate) struct PageCredit {
    credits: u32,
    granted_at: Option<Instant>,
}

/// A next-page ask of ours waiting for its identity's window.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct HeldPage {
    pub(crate) since: i64,
    pub(crate) both: bool,
    at: Instant,
}

/// Which compare a page answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum Part {
    Gap,
    Change,
}

/// What we sent `device` about one conversation, and where its pages said to continue.
#[derive(Clone, Debug)]
pub(crate) struct DmSent {
    pub nonce: u64,
    /// The routine ask's nonce a change-only ask took over: its pages still count.
    pub prev_nonce: Option<u64>,
    pub sibling: bool,
    pub both: bool,
    /// The digests as SENT (settled days substituted): continuations repeat them.
    pub sent_changes: Option<GapDigest>,
    pub sent_gap: Option<GapDigest>,
    /// Our TRUE entries when sent: what a settle remembers as ours (review N6).
    pub our_changes: Option<GapDigest>,
    pub our_gap: Option<GapDigest>,
    pub at: Instant,
    pub gap_after: Option<RowCursor>,
    pub changes_after: Option<RowCursor>,
    pub echoed: (bool, bool),
    pub parked_at: Option<Instant>,
}

impl DmSent {
    pub(crate) fn new(nonce: u64, sibling: bool, both: bool, at: Instant) -> Self {
        Self {
            nonce, prev_nonce: None, sibling, both, sent_changes: None, sent_gap: None, our_changes: None, our_gap: None, at,
            gap_after: None, changes_after: None, echoed: (false, false), parked_at: None,
        }
    }
}

/// A change part a not-ready responder answers once its keys are fresh (review B1).
#[derive(Clone, Debug)]
pub(crate) struct ParkedAnswer {
    pub changes: GapDigest,
    pub changes_after: Option<RowCursor>,
    pub ask: Option<u64>,
    pub sibling: bool,
    pub at: Instant,
}

/// A change-only ask a not-ready asker sends once its keys are fresh (review B1).
#[derive(Clone, Debug)]
pub(crate) struct ParkedAsk {
    pub both: bool,
    pub sibling: bool,
    pub at: Instant,
}

#[derive(Clone, Debug)]
struct Settled {
    theirs: GapDay,
    ours: Option<(u32, u64)>,
    at: Instant,
}

/// One conversation of a due continuation: the digest it repeats and the cursor.
#[derive(Clone, Debug)]
pub(crate) struct DueConvo {
    pub convo: String,
    pub gap: Option<(GapDigest, RowCursor)>,
    pub changes: Option<(GapDigest, RowCursor)>,
    pub our_gap: Option<GapDigest>,
    pub our_changes: Option<GapDigest>,
}

/// A continuation to send `device`: one per friend conversation, one for all of a
/// sibling's continued conversations.
#[derive(Clone, Debug)]
pub(crate) struct Due {
    pub device: String,
    pub sibling: bool,
    pub both: bool,
    pub convos: Vec<DueConvo>,
}

/// What a landed page did here, as its compares judge it.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct Heard {
    /// No row inserted or reconciled and no held row's change key moved.
    pub applied_nothing: bool,
    /// A row was inserted or reconciled.
    pub inserted: bool,
}

/// One book per store (one per node: harness nodes share a process). Held only for a
/// step that touches no store and never awaits: every store read runs before or after it.
static BOOKS: std::sync::OnceLock<std::sync::Mutex<HashMap<String, DmChangeAsks>>> = std::sync::OnceLock::new();

/// Run `f` on the book of the node whose store is `db_path`.
pub(crate) fn with<T>(db_path: &str, f: impl FnOnce(&mut DmChangeAsks) -> T) -> T {
    let books = BOOKS.get_or_init(Default::default);
    let mut guard = books.lock().unwrap_or_else(|p| p.into_inner());
    f(guard.entry(db_path.to_string()).or_default())
}

/// A book the compares read and write one short step at a time: the node's shared book
/// ([`BookAt`], locked per step) or a test's own.
pub(crate) trait Book {
    fn with<T>(&mut self, f: impl FnOnce(&mut DmChangeAsks) -> T) -> T;
}

impl Book for DmChangeAsks {
    fn with<T>(&mut self, f: impl FnOnce(&mut DmChangeAsks) -> T) -> T {
        f(self)
    }
}

/// The shared book of the node whose store is at this path.
pub(crate) struct BookAt<'a>(pub &'a str);

impl Book for BookAt<'_> {
    fn with<T>(&mut self, f: impl FnOnce(&mut DmChangeAsks) -> T) -> T {
        with(self.0, f)
    }
}

/// Who holds how much of a fair table: per identity its weight and its keys in the
/// order first written. The heaviest sorts last; among equals the identity that came
/// last, so fresh identities minted to flood a table displace one another first.
#[derive(Default)]
struct Load {
    owners: HashMap<String, Owner>,
    /// (weight, arrival, identity) of every identity holding something.
    rank: BTreeSet<(usize, u64, String)>,
    arrivals: u64,
}

struct Owner {
    held: usize,
    arrival: u64,
    /// Its keys in the order first written; one dropped since stays until popped.
    order: VecDeque<Key>,
}

impl Load {
    fn held(&self, owner: &str) -> usize {
        self.owners.get(owner).map_or(0, |o| o.held)
    }

    /// Set `owner`'s weight; at zero it leaves (its order holds only dropped keys).
    fn set(&mut self, owner: &str, held: usize) {
        let Some(o) = self.owners.get_mut(owner) else { return };
        self.rank.remove(&(o.held, o.arrival, owner.to_string()));
        o.held = held;
        if held > 0 {
            self.rank.insert((held, o.arrival, owner.to_string()));
        } else {
            self.owners.remove(owner);
        }
    }

    /// Note `k` as written by `owner` (weight unchanged): `live` says which of its keys
    /// still stand when its order is compacted (amortized O(1)).
    fn wrote(&mut self, owner: &str, k: &Key, live: impl Fn(&Key) -> bool) {
        let arrivals = &mut self.arrivals;
        let o = self.owners.entry(owner.to_string()).or_insert_with(|| {
            *arrivals += 1;
            Owner { held: 0, arrival: *arrivals, order: VecDeque::new() }
        });
        o.order.push_back(k.clone());
        if o.order.len() > 2 * o.held + 64 {
            o.order.retain(|k| live(k));
        }
    }

    fn heaviest(&self) -> Option<String> {
        self.rank.iter().next_back().map(|(_, _, id)| id.clone())
    }

    fn pop_first(&mut self, owner: &str) -> Option<Key> {
        self.owners.get_mut(owner).and_then(|o| o.order.pop_front())
    }
}

/// The settled days (HOL-SEC-247 review F1): at most [`DM_SETTLED_PER_CONVO`] per
/// (device, conversation) and [`DM_SETTLED_MAX`] in all; a full book drops the
/// first-settled conversation of the identity holding the most days, O(log n).
#[derive(Default)]
struct SettledBook {
    convos: HashMap<Key, SettledConvo>,
    load: Load,
    len: usize,
}

struct SettledConvo {
    owner: String,
    days: HashMap<(Part, i64), Settled>,
}

impl SettledBook {
    fn days_of<'a>(&'a self, k: &Key) -> impl Iterator<Item = (&'a (Part, i64), &'a Settled)> + 'a {
        self.convos.get(k).into_iter().flat_map(|c| c.days.iter())
    }

    fn count(&mut self, owner: &str, held: usize) {
        self.len = self.len + held - self.load.held(owner);
        self.load.set(owner, held);
    }

    /// Drop the first-settled conversation of the heaviest identity; false when empty.
    fn evict_heaviest(&mut self) -> bool {
        let Some(owner) = self.load.heaviest() else { return false };
        while let Some(k) = self.load.pop_first(&owner) {
            if self.convos.get(&k).is_some_and(|c| c.owner == owner) {
                let gone = self.convos.remove(&k).map_or(0, |c| c.days.len());
                let held = self.load.held(&owner).saturating_sub(gone);
                self.count(&owner, held);
                return true;
            }
        }
        // No conversation left to drop: the weight was stale.
        self.count(&owner, 0);
        true
    }

    fn put(&mut self, k: &Key, part: Part, st: Settled) {
        let day = st.theirs.d;
        if let Some(c) = self.convos.get_mut(k) {
            if let Some(held) = c.days.get_mut(&(part, day)) {
                *held = st;
                return;
            }
            if c.days.len() >= DM_SETTLED_PER_CONVO
                && let Some(oldest) = c.days.iter().min_by_key(|(d, s)| (s.at, d.1)).map(|(d, _)| *d)
            {
                c.days.remove(&oldest);
                let owner = c.owner.clone();
                let held = self.load.held(&owner).saturating_sub(1);
                self.count(&owner, held);
            }
        }
        while self.len >= DM_SETTLED_MAX {
            if !self.evict_heaviest() {
                break;
            }
        }
        let owner = match self.convos.get(k) {
            Some(c) => c.owner.clone(),
            None => {
                let owner = super::resolver::resolve(&k.0);
                self.convos.insert(k.clone(), SettledConvo { owner: owner.clone(), days: HashMap::new() });
                let convos = &self.convos;
                self.load.wrote(&owner, k, |k| convos.get(k).is_some_and(|c| c.owner == owner));
                owner
            }
        };
        if let Some(c) = self.convos.get_mut(k) {
            c.days.insert((part, day), st);
        }
        let held = self.load.held(&owner) + 1;
        self.count(&owner, held);
    }

    fn prune(&mut self, now: Instant) {
        let mut dropped: HashMap<String, usize> = HashMap::new();
        self.convos.retain(|_, c| {
            let before = c.days.len();
            c.days.retain(|_, st| now.saturating_duration_since(st.at) < DM_SETTLED_TTL);
            if c.days.len() < before {
                *dropped.entry(c.owner.clone()).or_default() += before - c.days.len();
            }
            !c.days.is_empty()
        });
        for (owner, n) in dropped {
            let held = self.load.held(&owner).saturating_sub(n);
            self.count(&owner, held);
        }
    }
}

/// A table keyed by (device, conversation), at most `CAP` keys: a full one drops the
/// first-written key of the identity holding the most keys, O(log n), so a stranger
/// minting device ids fills only its own share and never costs a scan. Expiry is the
/// tick's [`DmChangeAsks::prune`].
pub(crate) struct FairMap<V, const CAP: usize> {
    map: HashMap<Key, (String, V)>,
    load: Load,
}

impl<V, const CAP: usize> Default for FairMap<V, CAP> {
    fn default() -> Self {
        Self { map: HashMap::new(), load: Load::default() }
    }
}

impl<V, const CAP: usize> FairMap<V, CAP> {
    #[cfg(test)]
    pub(crate) fn len(&self) -> usize {
        self.map.len()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.map.is_empty()
    }

    pub(crate) fn get(&self, k: &Key) -> Option<&V> {
        self.map.get(k).map(|(_, v)| v)
    }

    pub(crate) fn get_mut(&mut self, k: &Key) -> Option<&mut V> {
        self.map.get_mut(k).map(|(_, v)| v)
    }

    pub(crate) fn keys(&self) -> impl Iterator<Item = &Key> {
        self.map.keys()
    }

    pub(crate) fn iter(&self) -> impl Iterator<Item = (&Key, &V)> {
        self.map.iter().map(|(k, (_, v))| (k, v))
    }

    /// Drop the first-written key of the heaviest identity; false when empty.
    fn evict_heaviest(&mut self) -> bool {
        let Some(owner) = self.load.heaviest() else { return false };
        while let Some(k) = self.load.pop_first(&owner) {
            if self.map.get(&k).is_some_and(|(o, _)| *o == owner) {
                self.map.remove(&k);
                let held = self.load.held(&owner).saturating_sub(1);
                self.load.set(&owner, held);
                return true;
            }
        }
        // No key left to drop: the weight was stale.
        self.load.set(&owner, 0);
        true
    }

    /// The value under `k`, written with `make` when absent (a full table makes room).
    pub(crate) fn get_or_insert_with(&mut self, k: Key, make: impl FnOnce() -> V) -> &mut V {
        if !self.map.contains_key(&k) {
            while self.map.len() >= CAP {
                if !self.evict_heaviest() {
                    break;
                }
            }
            let owner = super::resolver::resolve(&k.0);
            let map = &self.map;
            self.load.wrote(&owner, &k, |k| map.get(k).is_some_and(|(w, _)| *w == owner));
            let held = self.load.held(&owner) + 1;
            self.load.set(&owner, held);
            self.map.insert(k.clone(), (owner, make()));
        }
        &mut self.map.get_mut(&k).expect("held above").1
    }

    /// Write `v` under `k`; a key already held keeps its place.
    pub(crate) fn insert(&mut self, k: Key, v: V) {
        let mut v = Some(v);
        let slot = self.get_or_insert_with(k, || v.take().expect("one value"));
        if let Some(v) = v {
            *slot = v;
        }
    }

    pub(crate) fn remove(&mut self, k: &Key) -> Option<V> {
        let (owner, v) = self.map.remove(k)?;
        let held = self.load.held(&owner).saturating_sub(1);
        self.load.set(&owner, held);
        Some(v)
    }

    /// Keep what `keep` says (the tick's expiry; a full scan, never on a write).
    pub(crate) fn retain(&mut self, mut keep: impl FnMut(&Key, &mut V) -> bool) {
        let mut dropped: HashMap<String, usize> = HashMap::new();
        self.map.retain(|k, (owner, v)| {
            let kept = keep(k, v);
            if !kept {
                *dropped.entry(owner.clone()).or_default() += 1;
            }
            kept
        });
        for (owner, n) in dropped {
            let held = self.load.held(&owner).saturating_sub(n);
            self.load.set(&owner, held);
        }
    }

    #[cfg(test)]
    pub(crate) fn identities_for_test(&self) -> usize {
        self.load.owners.len()
    }
}

#[derive(Default)]
pub(crate) struct DmChangeAsks {
    nonce: u64,
    budget: FairMap<Vec<Instant>, DM_KEYS_MAX>,
    /// Keyed (device, ""): one asker device's compares over every conversation.
    per_device: FairMap<Vec<Instant>, DM_KEYS_MAX>,
    /// Keyed (device, ""): the DM pages we asked a device for (asker side).
    pages: FairMap<PageCredit, DM_KEYS_MAX>,
    /// Keyed (identity, ""): the next-page asks we sent a friend identity this window.
    next_asks: FairMap<Vec<Instant>, DM_KEYS_MAX>,
    /// Keyed (device, ""): next-page asks waiting for their identity's window.
    held: FairMap<Vec<HeldPage>, DM_KEYS_MAX>,
    /// Keyed (device, ""): when we last asked our own sibling device for DM pages.
    sibling_asked: FairMap<Instant, DM_KEYS_MAX>,
    answers: FairMap<ParkedAnswer, DM_PARKED_MAX>,
    asks: FairMap<ParkedAsk, DM_PARKED_MAX>,
    sent: FairMap<DmSent, DM_KEYS_MAX>,
    settled: SettledBook,
    chains: FairMap<Vec<Instant>, DM_KEYS_MAX>,
    rotation: usize,
    wanted: VecDeque<String>,
    /// Keyed (device, message id): the posts whose ref we asked a device for, how often, when.
    ref_asks: HashMap<Key, (u8, Instant)>,
    /// Newest-first DM asks and the filler's state (`dm_history`, 0.15.1).
    pub(crate) history: super::dm_history::DmHistory,
}

fn key(device: &str, convo: &str) -> Key {
    (device.to_string(), convo.to_string())
}

impl DmChangeAsks {
    pub(crate) fn next_nonce(&mut self) -> u64 {
        if self.nonce == 0 {
            let mut seed = [0u8; 8];
            let _ = getrandom::fill(&mut seed);
            self.nonce = u64::from_le_bytes(seed) | 1;
        }
        self.nonce = self.nonce.wrapping_add(0x9e37_79b9_7f4a_7c15) | 1;
        self.nonce
    }

    /// Whether the responder compares `device`'s change digest of `convo` now (and
    /// counts it). A full map drops the first key of the asker identity holding the
    /// most, so a newcomer is always served.
    pub(crate) fn allow(&mut self, device: &str, convo: &str, now: Instant) -> bool {
        let across = self.per_device.get_or_insert_with(key(device, ""), Vec::new);
        across.retain(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW);
        if across.len() >= DM_DEVICE_COMPARE_BUDGET {
            return false;
        }
        let stamps = self.budget.get_or_insert_with(key(device, convo), Vec::new);
        stamps.retain(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW);
        if stamps.len() >= DM_COMPARE_BUDGET {
            return false;
        }
        stamps.push(now);
        if let Some(across) = self.per_device.get_mut(&key(device, "")) {
            across.push(now);
        }
        true
    }

    /// We sent `device` a DM sync ask: it may answer with up to `n` more pages.
    pub(crate) fn grant_pages(&mut self, device: &str, n: u32, now: Instant) {
        let c = self.pages.get_or_insert_with(key(device, ""), PageCredit::default);
        if c.granted_at.is_none_or(|at| now.saturating_duration_since(at) >= DM_PAGE_ASK_TTL) {
            c.credits = 0;
        }
        c.credits = c.credits.saturating_add(n).min(DM_PAGE_CREDITS_MAX);
        c.granted_at = Some(now);
    }

    /// Whether a `DmSyncBatch` from `device` may land (and spends its credit): only an
    /// answer to an ask of ours. Credit alone decides, so an answer we asked for is never
    /// refused; what a friend may cost us is bounded where we ask ([`Self::next_page`]).
    /// A device we never asked writes nothing here.
    pub(crate) fn admit_page(&mut self, device: &str, now: Instant) -> bool {
        let Some(c) = self.pages.get_mut(&key(device, "")) else { return false };
        if c.granted_at.is_none_or(|at| now.saturating_duration_since(at) >= DM_PAGE_ASK_TTL) {
            c.credits = 0;
        }
        if c.credits == 0 {
            return false;
        }
        c.credits -= 1;
        true
    }

    /// We sent our sibling `device` a DM backfill ask or next page: its pages may land for
    /// [`DM_PAGE_ASK_TTL`]. One ask serves every conversation the sibling holds, so the
    /// window is a time, never a page count.
    pub(crate) fn grant_sibling(&mut self, device: &str, now: Instant) {
        self.sibling_asked.insert(key(device, ""), now);
    }

    /// Whether a `DmSiblingSyncBatch` from `device` answers an ask of ours still standing.
    pub(crate) fn admit_sibling_page(&self, device: &str, now: Instant) -> bool {
        self.sibling_asked.get(&key(device, "")).is_some_and(|at| now.saturating_duration_since(*at) < DM_PAGE_ASK_TTL)
    }

    /// Whether `device`'s identity may be sent another next-page ask this window (and
    /// counts it); nothing counted when not.
    fn next_ask_fits(&mut self, device: &str, now: Instant) -> bool {
        let sent = self.next_asks.get_or_insert_with(key(&super::resolver::resolve(device), ""), Vec::new);
        sent.retain(|t| now.saturating_duration_since(*t) < DM_PAGE_WINDOW);
        if sent.len() >= DM_PAGES_PER_WINDOW {
            return false;
        }
        sent.push(now);
        true
    }

    /// Whether a history FILL ask may go to `device`'s identity now (and counts it): fill
    /// asks share the identity's next-page window, leaving [`DM_FILL_RESERVE`] of it to
    /// catch-up pages, so a fill never holds a catch-up back.
    pub(crate) fn fill_ask_fits(&mut self, device: &str, now: Instant) -> bool {
        let sent = self.next_asks.get_or_insert_with(key(&super::resolver::resolve(device), ""), Vec::new);
        sent.retain(|t| now.saturating_duration_since(*t) < DM_PAGE_WINDOW);
        if sent.len() >= DM_PAGES_PER_WINDOW - DM_FILL_RESERVE {
            return false;
        }
        sent.push(now);
        true
    }

    /// The filler's asks due now ([`super::dm_history::DmHistory::plan`]), each credited:
    /// a sibling's for the time a sibling ask stands, a friend's for one page and only
    /// while its identity's window has room ([`Self::fill_ask_fits`]).
    pub(crate) fn plan_fills(
        &mut self,
        now: Instant,
        mobile: bool,
        holders: &dyn Fn(&str) -> Vec<(String, bool)>,
        nonce: &mut dyn FnMut() -> u64,
    ) -> Vec<super::dm_history::Plan> {
        let mut history = std::mem::take(&mut self.history);
        let plans = history.plan(now, mobile, holders, nonce, &mut |device| self.fill_ask_fits(device, now));
        self.history = history;
        for p in &plans {
            if p.sibling {
                self.grant_sibling(&p.device, now);
            } else {
                self.grant_pages(&p.device, 1, now);
            }
        }
        plans
    }

    /// Our next-page ask to `device` since `since`: true = send it now (its page is
    /// credited), false = it waits for the identity's window ([`Self::due_next_pages`]).
    pub(crate) fn next_page(&mut self, device: &str, since: i64, both: bool, now: Instant) -> bool {
        if self.next_ask_fits(device, now) {
            self.grant_pages(device, 1, now);
            return true;
        }
        let held = self.held.get_or_insert_with(key(device, ""), Vec::new);
        if !held.iter().any(|h| h.since == since && h.both == both) {
            if held.len() >= DM_HELD_PER_DEVICE {
                held.remove(0);
            }
            held.push(HeldPage { since, both, at: now });
        }
        false
    }

    /// The held next-page asks whose identity's window has room now, each counted and
    /// credited as it goes, oldest first per device.
    pub(crate) fn due_next_pages(&mut self, now: Instant) -> Vec<(String, HeldPage)> {
        let devices: Vec<String> = self.held.keys().map(|(d, _)| d.clone()).collect();
        let mut due = Vec::new();
        for device in devices {
            while let Some(first) = self.held.get(&key(&device, "")).and_then(|h| h.first().cloned()) {
                if !self.next_ask_fits(&device, now) {
                    break;
                }
                self.grant_pages(&device, 1, now);
                if let Some(h) = self.held.get_mut(&key(&device, "")) {
                    h.remove(0);
                }
                due.push((device.clone(), first));
            }
            if self.held.get(&key(&device, "")).is_some_and(Vec::is_empty) {
                self.held.remove(&key(&device, ""));
            }
        }
        due
    }

    #[cfg(test)]
    pub(crate) fn held_len_for_test(&self, device: &str) -> usize {
        self.held.get(&key(device, "")).map_or(0, Vec::len)
    }

    /// Park `device`'s change part of `convo` until its keys are ready (newest wins).
    pub(crate) fn park_answer(&mut self, device: &str, convo: &str, answer: ParkedAnswer) {
        self.answers.insert(key(device, convo), answer);
        self.want(convo);
    }

    /// The parked answers whose conversation is now ready; expired ones are dropped
    /// (the asker's next catch-up asks again).
    pub(crate) fn take_ready_answers(&mut self, ready: &mut dyn FnMut(&str) -> bool, now: Instant) -> Vec<(String, String, ParkedAnswer)> {
        self.answers.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        let due: Vec<Key> = self.answers.keys().filter(|(_, c)| ready(c)).cloned().collect();
        due.into_iter().filter_map(|k| self.answers.remove(&k).map(|a| (k.0, k.1, a))).collect()
    }

    /// The conversations parked answers and parked asks wait on, expired ones dropped: the
    /// caller reads which are ready from the store, outside the book.
    pub(crate) fn parked_convos(&mut self, now: Instant) -> (Vec<String>, Vec<String>) {
        self.answers.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        self.asks.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        let list = |keys: &mut dyn Iterator<Item = &Key>| {
            let mut convos: Vec<String> = keys.map(|(_, c)| c.clone()).collect();
            convos.sort();
            convos.dedup();
            convos
        };
        (list(&mut self.answers.keys()), list(&mut self.asks.keys()))
    }

    /// Park our change-only ask of `convo` to `device` until our keys are ready.
    pub(crate) fn park_ask(&mut self, device: &str, convo: &str, ask: ParkedAsk) {
        self.asks.insert(key(device, convo), ask);
        self.want(convo);
    }

    /// The parked change-only asks whose conversation is now ready.
    pub(crate) fn take_ready_asks(&mut self, ready: &mut dyn FnMut(&str) -> bool, now: Instant) -> Vec<(String, String, ParkedAsk)> {
        self.asks.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        let due: Vec<Key> = self.asks.keys().filter(|(_, c)| ready(c)).cloned().collect();
        due.into_iter().filter_map(|k| self.asks.remove(&k).map(|a| (k.0, k.1, a))).collect()
    }

    /// Remember what we sent `device` about `convo`; the newest ask replaces the record.
    pub(crate) fn record(&mut self, device: &str, convo: &str, sent: DmSent) {
        self.sent.insert(key(device, convo), sent);
    }

    pub(crate) fn record_of(&self, device: &str, convo: &str) -> Option<&DmSent> {
        self.sent.get(&key(device, convo))
    }

    /// In a digest we send `device`: a day it settled with us whose TRUE entry (`ours`)
    /// still equals the one we held then is sent as its own entry, so it sees no
    /// difference; either copy changing compares the day again.
    pub(crate) fn apply_settled(&self, device: &str, convo: &str, part: Part, sent: &mut GapDigest, ours: &GapDigest, now: Instant) {
        for ((p, day), st) in self.settled.days_of(&key(device, convo)) {
            if *p != part || now.saturating_duration_since(st.at) >= DM_SETTLED_TTL {
                continue;
            }
            if ours.days.iter().find(|e| e.d == *day).map(|e| (e.n, e.h)) != st.ours {
                continue;
            }
            match sent.days.iter().position(|e| e.d == *day) {
                Some(i) => sent.days[i] = st.theirs,
                None => sent.days.push(st.theirs),
            }
        }
        sent.days.sort_by_key(|e| e.d);
    }

    /// `device`'s echo `days` of `part` settle with us: only a day of the digest we SENT
    /// it for that part, each once (review F1); `ours` = our true entries then.
    #[allow(clippy::too_many_arguments)]
    fn settle(&mut self, device: &str, convo: &str, part: Part, days: &[GapDay], sent: Option<&GapDigest>, ours: Option<&GapDigest>, now: Instant) {
        let Some(sent) = sent else { return };
        let k = key(device, convo);
        let mut seen: Vec<i64> = Vec::with_capacity(days.len().min(ECHO_DAYS_MAX));
        for theirs in days.iter().take(ECHO_DAYS_MAX) {
            if seen.contains(&theirs.d) || !sent.days.iter().any(|e| e.d == theirs.d) {
                continue;
            }
            seen.push(theirs.d);
            let mine = ours.and_then(|o| o.days.iter().find(|e| e.d == theirs.d)).map(|e| (e.n, e.h));
            self.settled.put(&k, part, Settled { theirs: *theirs, ours: mine, at: now });
        }
    }

    /// A page from `device` about `convo` landed. Only a page naming our last ask's
    /// nonce settles or continues anything: a part's whole echo settles its days when the
    /// page applied nothing here (a gap day also needs nothing inserted, review S2); a
    /// cut echo parks its cursor. Returns whether a continuation is now pending.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn hear(&mut self, device: &str, convo: &str, ask: Option<u64>, gap_seen: Option<&ChangeEcho>, changes_seen: Option<&ChangeEcho>, heard: Heard, now: Instant) -> bool {
        let k = key(device, convo);
        let Some(rec) = self.sent.get(&k) else { return false };
        if ask.is_none() || (ask != Some(rec.nonce) && ask != rec.prev_nonce) || now.saturating_duration_since(rec.at) >= DM_SENT_TTL {
            return false;
        }
        // (part, echoed days, the digest sent, our true entries)
        #[allow(clippy::type_complexity)]
        let mut settles: Vec<(Part, Vec<GapDay>, Option<GapDigest>, Option<GapDigest>)> = Vec::new();
        let rec = self.sent.get_mut(&k).expect("held above");
        for (part, echo) in [(Part::Gap, gap_seen), (Part::Change, changes_seen)] {
            // An echo naming more days than any digest spans answers nothing (review F1).
            let Some(echo) = echo.filter(|e| e.days.len() <= ECHO_DAYS_MAX) else { continue };
            match part {
                Part::Gap => rec.echoed.0 = true,
                Part::Change => rec.echoed.1 = true,
            }
            match &echo.more {
                Some(c) => {
                    match part {
                        Part::Gap => rec.gap_after = Some(c.clone()),
                        Part::Change => rec.changes_after = Some(c.clone()),
                    }
                    rec.parked_at.get_or_insert(now);
                }
                None => {
                    let settles_here = heard.applied_nothing && (part == Part::Change || !heard.inserted);
                    if settles_here {
                        let (sent, ours) = match part {
                            Part::Gap => (rec.sent_gap.clone(), rec.our_gap.clone()),
                            Part::Change => (rec.sent_changes.clone(), rec.our_changes.clone()),
                        };
                        settles.push((part, echo.days.clone(), sent, ours));
                    }
                }
            }
        }
        let pending = rec.gap_after.is_some() || rec.changes_after.is_some();
        for (part, days, sent, ours) in settles {
            self.settle(device, convo, part, &days, sent.as_ref(), ours.as_ref(), now);
        }
        pending
    }

    /// Count one continuation of `device`'s compares of `convo` when its rolling window
    /// has room (review N8).
    fn chain_allows(&mut self, device: &str, convo: &str, now: Instant) -> bool {
        let stamps = self.chains.get_or_insert_with(key(device, convo), Vec::new);
        stamps.retain(|t| now.saturating_duration_since(*t) < DM_CHAIN_WINDOW);
        if stamps.len() >= DM_CHAIN_MAX {
            return false;
        }
        stamps.push(now);
        true
    }

    /// Whether a change-only ask (a chain's start, review B1) may go now; counted.
    pub(crate) fn change_only_allowed(&mut self, device: &str, convo: &str, now: Instant) -> bool {
        self.chain_allows(device, convo, now)
    }

    /// The continuations due now: a friend conversation as soon as every part it asked
    /// has echoed, else (and every sibling ask) once [`DM_CONTINUE_AFTER`] passed since
    /// its first cut page. A chain past [`DM_CHAIN_MAX`] continues no further.
    pub(crate) fn due_continuations(&mut self, now: Instant) -> Vec<Due> {
        let mut keys: Vec<Key> = self
            .sent
            .iter()
            .filter(|(_, r)| {
                let Some(parked) = r.parked_at else { return false };
                let whole = !r.sibling
                    && (r.sent_gap.is_none() || r.echoed.0)
                    && (r.sent_changes.is_none() || r.echoed.1);
                whole || now.saturating_duration_since(parked) >= DM_CONTINUE_AFTER
            })
            .map(|(k, _)| k.clone())
            .collect();
        keys.sort();
        let mut out: Vec<Due> = Vec::new();
        for k in keys {
            let Some(rec) = self.sent.get_mut(&k) else { continue };
            let (gap_after, changes_after) = (rec.gap_after.take(), rec.changes_after.take());
            rec.parked_at = None;
            let (sibling, both) = (rec.sibling, rec.both);
            let convo = DueConvo {
                convo: k.1.clone(),
                gap: gap_after.and_then(|c| rec.sent_gap.clone().map(|g| (g, c))),
                changes: changes_after.and_then(|c| rec.sent_changes.clone().map(|g| (g, c))),
                our_gap: rec.our_gap.clone(),
                our_changes: rec.our_changes.clone(),
            };
            if convo.gap.is_none() && convo.changes.is_none() {
                continue;
            }
            if !self.chain_allows(&k.0, &k.1, now) {
                continue;
            }
            match out.iter_mut().find(|d| sibling && d.sibling && d.device == k.0) {
                Some(d) => d.convos.push(convo),
                None => out.push(Due { device: k.0.clone(), sibling, both, convos: vec![convo] }),
            }
        }
        out
    }

    /// The next `n` of `convos` in a rotation that wraps (review S4a): a quiet
    /// conversation is compared within `convos.len() / n` asks.
    pub(crate) fn rotate(&mut self, convos: &[String], n: usize) -> Vec<String> {
        if convos.len() <= n {
            return convos.to_vec();
        }
        let start = self.rotation % convos.len();
        self.rotation = (start + n) % convos.len();
        (0..n).map(|i| convos[(start + i) % convos.len()].clone()).collect()
    }

    /// A conversation whose keys we want fresh soon (the refresher takes it first).
    pub(crate) fn want(&mut self, convo: &str) {
        if self.wanted.iter().any(|c| c == convo) {
            return;
        }
        if self.wanted.len() >= WANTED_MAX {
            self.wanted.pop_front();
        }
        self.wanted.push_back(convo.to_string());
    }

    pub(crate) fn first_wanted(&self) -> Option<String> {
        self.wanted.front().cloned()
    }

    pub(crate) fn wanted_done(&mut self, convo: &str) {
        self.wanted.retain(|c| c != convo);
    }

    /// Which of `lacking` (posts held without their storage-node ref) an ask to `device` names
    /// now, noted as asked.
    pub(crate) fn refs_to_ask(&mut self, device: &str, lacking: Vec<String>, now: Instant) -> Vec<String> {
        let mut out = Vec::new();
        for mid in lacking {
            if out.len() >= REFS_PER_ASK {
                break;
            }
            let k = key(device, &mid);
            let asked = self.ref_asks.get(&k).copied();
            let due = asked.is_none_or(|(tries, at)| {
                now.saturating_duration_since(at) >= if tries > 1 { REF_ASK_TTL } else { REF_ASK_AGAIN }
            });
            if !due || (asked.is_none() && self.ref_asks.len() >= REF_ASKS_MAX) {
                continue;
            }
            self.ref_asks.insert(k, (asked.map_or(1, |(tries, _)| tries.saturating_add(1)), now));
            out.push(mid);
        }
        out
    }

    /// Drop what expired (the swarm's periodic tick).
    pub(crate) fn prune(&mut self, now: Instant) {
        self.budget.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW));
        self.per_device.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW));
        self.pages.retain(|_, c| c.granted_at.is_some_and(|at| now.saturating_duration_since(at) < DM_PAGE_ASK_TTL));
        self.next_asks.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < DM_PAGE_WINDOW));
        self.sibling_asked.retain(|_, at| now.saturating_duration_since(*at) < DM_PAGE_ASK_TTL);
        self.held.retain(|_, h| {
            h.retain(|p| now.saturating_duration_since(p.at) < DM_PAGE_ASK_TTL);
            !h.is_empty()
        });
        self.answers.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        self.asks.retain(|_, a| now.saturating_duration_since(a.at) < DM_PARKED_TTL);
        self.sent.retain(|_, r| now.saturating_duration_since(r.at) < DM_SENT_TTL);
        self.settled.prune(now);
        self.ref_asks.retain(|_, (_, at)| now.saturating_duration_since(*at) < REF_ASK_TTL);
        self.chains.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < DM_CHAIN_WINDOW));
    }

    /// Nothing parked, recorded or continuing: the tick has no work.
    pub(crate) fn is_idle(&self) -> bool {
        self.answers.is_empty() && self.asks.is_empty() && self.held.is_empty() && !self.sent.iter().any(|(_, r)| r.parked_at.is_some())
    }

    #[cfg(test)]
    pub(crate) fn budget_identities_for_test(&self) -> usize {
        self.budget.identities_for_test()
    }

    #[cfg(test)]
    pub(crate) fn sizes(&self) -> [usize; 6] {
        [self.budget.len(), self.answers.len(), self.asks.len(), self.sent.len(), self.settled.len, self.chains.len()]
    }
}
