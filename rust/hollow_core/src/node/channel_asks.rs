//! The asker side of channel sync: one holder per channel at a time, so a joiner takes
//! one copy of the history instead of one per member device. Every ask carries a nonce
//! and every page is judged by the ask it names (the asked-set): a page no ask of ours
//! names lands nowhere. Each new ask starts at another member in an order random per
//! process and channel, so no one member decides for long, or for everyone, what a
//! channel's history looks like (a holder leaving rows out is the residual, B1 L2).
//!
//! Two slots per channel: the CATCH-UP (ascending, from our watermarks, never waits) and
//! the FILL (descending: the tail, the hole below it, the scroll-up page and the confirm
//! of a start claim; `history_fill` decides when each goes out).

use std::collections::{HashMap, HashSet};
use std::hash::{Hash, Hasher};
use std::time::{Duration, Instant};

use crate::crdt::server_state::ServerState;

/// Wide enough for a holder working through many channels' asks in turn.
pub(crate) const CHANNEL_ASK_SILENCE: Duration =
    if cfg!(test) { Duration::from_secs(3) } else { Duration::from_secs(20) };

/// However it pages; the next holder takes up from where we got to.
pub(crate) const MAX_TENURE: Duration =
    if cfg!(test) { Duration::from_secs(120) } else { Duration::from_secs(600) };

/// Before an open or a Welcome asks for a channel again: a new ask re-serves the
/// 30 minute watermark lookback, and posts since arrived live.
pub(crate) const RECENTLY_SYNCED: Duration =
    if cfg!(test) { Duration::from_secs(8) } else { Duration::from_secs(30) };

/// Peers appearing one after another would each set off another lookback page.
const CATCH_UP_QUIET: Duration = Duration::from_secs(5);

/// A member this new may not hold the history yet (no MLS leaf, posts it missed).
pub(crate) const FRESH_MEMBER_MS: u64 = 10 * 60 * 1000;

/// Asks one sweep may move on, so a holder that leaves never sets off a burst.
const MAX_MOVES_PER_SWEEP: usize = 8;

/// How long an ask's record waits for its answer (a late answer of a replaced ask too).
pub(crate) const NEXT_PAGE_TTL: Duration = Duration::from_secs(300);

/// The floor of the asked-set's cap; `set_cap` sizes it from the channels we hold.
const MIN_ASKED: usize = 256;

/// A holder that could not help a hole is asked for it again after this: it may have
/// filled its own history meanwhile.
const SHORT_TTL: Duration = Duration::from_secs(30 * 60);

/// Holders remembered as short of one hole; past them the rest are asked again.
const MAX_SHORT_HOLDERS: usize = 64;

type Key = (String, String);

/// A place in a channel's wire order: (timestamp, message id).
pub(crate) type Cursor = (i64, String);

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Holder {
    pub(crate) device: String,
    pub(crate) master: String,
    pub(crate) standing: Standing,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Standing {
    Established,
    New(u64),
    /// No open span (a count-capped legacy log): asked last.
    Unknown,
}

/// Which of a channel's asks a request is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Slot {
    /// The one-holder catch-up.
    Catch,
    /// The one-holder descending fill.
    Fill,
    /// An ask outside the one-holder asks (a re-added leaf, a frame we could not read).
    Aside,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum DescKind {
    /// The channel's newest page, asked first.
    Tail,
    /// A page of the hole below, in the background.
    Fill,
    /// A page of the hole asked now, as the pane reached the top of what we hold.
    Up,
    /// The page that confirms (or voids) another identity's start claim.
    Confirm,
}

/// What an ask asked for, as recorded when it went out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Shape {
    /// `after` = the keyset cursor of a next page (none = a first page, from our
    /// watermarks); `from_row` = no row below it was asked for; `walk` = 0.14-interop
    /// (L3): the whole history from an old app's start, asked of one holder.
    Asc { after: Option<Cursor>, from_row: Option<i64>, walk: bool },
    /// `below` = the cursor (none = the newest); `contiguous` = the chain reaches down
    /// from at or above the hole's top as it stood when the chain began; `held_nothing` =
    /// we held no row, hole or floor of the channel when the tail went out; `held_oldest`
    /// = the oldest row we held then (a tail's top must reach it).
    Desc { below: Option<Cursor>, kind: DescKind, contiguous: bool, held_nothing: bool, held_oldest: Option<i64>, limit: u16 },
    /// HOL-SEC-300: posts the id sweep removed, asked for by id (an ask aside).
    Ids { ids: Vec<String> },
}

/// One ask of ours waiting for its answer.
#[derive(Clone, Debug)]
pub(crate) struct Asked {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) device: String,
    pub(crate) slot: Slot,
    pub(crate) shape: Shape,
    sent_at: Instant,
    /// The order asks were recorded in.
    seq: u64,
    /// When the chain this ask continues began (its holder's tenure).
    began: Instant,
    /// Pages of the chain before this ask.
    pub(crate) pages: u32,
    /// What a routine catch-up compared (HOL-SEC-245), for the settle and the check.
    pub(crate) check: Option<CheckAsk>,
    /// A first catch-up's own rows (A2), counted when it was built.
    pub(crate) held: Option<Held>,
}

/// What a first catch-up asked of rows this device holds, counted on our own store as
/// the responder counts its `total` (A2): `rows` held of those asked; `from` its newest
/// watermark (our newest row less the lookback) and `lowest` its lowest, the bounds a
/// return's floor stays within whatever the first page says.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct Held {
    pub(crate) rows: u32,
    pub(crate) from: i64,
    pub(crate) lowest: i64,
}

/// What a catch-up ask sent for its compares, as recorded when it went out.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct CheckAsk {
    /// Where its comparison starts: the latest of the gap digest's and change digest's
    /// `from` and the ask's `from_row`.
    pub(crate) rows_from: i64,
    /// The gap digest rode and passed our own span check.
    pub(crate) gap_ok: bool,
    /// The change digest as computed, before any settled day was substituted.
    pub(crate) changes: crate::node::types::GapDigest,
    /// A continuation of an earlier page's compare.
    pub(crate) cont: bool,
}

impl Asked {
    /// When the ask went out, on the wall clock.
    pub(crate) fn sent_ms(&self) -> i64 {
        let ago = i64::try_from(self.sent_at.elapsed().as_millis()).unwrap_or(i64::MAX);
        super::types::now_ms().saturating_sub(ago)
    }
}

/// A judged page: its ask, and whether that ask was still the current one of a holder
/// that still holds its slot (only then is the page followed).
#[derive(Debug)]
pub(crate) struct Taken {
    pub(crate) asked: Asked,
    pub(crate) current: bool,
}

/// How a descending page ended, judged against its own ask.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum DescPage {
    /// Rows, a full page, and more below: the chain goes on below `next`.
    More(Cursor),
    /// Nothing more to take from this holder for this top.
    HandOn,
    /// The holder vouches only from above where we asked: skipped for this top.
    Short,
    /// Neither more nor held_from on a contiguous chain: "the channel starts here".
    Start,
}

/// What an ascending page did to its ask: `follow` = ask the same holder for the page
/// after this cursor now; `continued` = not a chain's first page.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct Heard {
    pub(crate) follow: Option<Cursor>,
    pub(crate) continued: bool,
}

/// What a start claim needs next.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum ClaimStep {
    /// Confirmed, by these witnesses.
    Confirmed(Confirmation, Vec<String>),
    /// Ask another identity.
    NeedConfirm,
}

struct Ask {
    holder: String,
    tried: Vec<String>,
    tried_people: Vec<String>,
    /// Holders moved off only for being out of reach, never for an answer: asked again
    /// once back before the catch-up ends.
    unreached: Vec<String>,
    heard_at: Instant,
    stalled: bool,
    current: Option<u64>,
}

/// The fill of one channel: its holder, where its chain continues, whom it tried.
struct Fill {
    holder: String,
    master: String,
    tried: Vec<String>,
    tried_people: Vec<String>,
    heard_at: Instant,
    began: Instant,
    stalled: bool,
    in_flight: bool,
    current: Option<u64>,
    /// The holder's next page: below this cursor, contiguous or not.
    next: Option<(Option<Cursor>, bool)>,
    pages: u32,
    kind: DescKind,
    /// The top the fill asks for, so short holders are skipped for it alone.
    top: Option<Cursor>,
    /// Masters never asked by this fill (a claimant awaiting its confirmation).
    exclude: Vec<String>,
}

/// One identity said where the channel starts; another must say the same.
#[derive(Clone, Debug)]
pub(crate) struct Claim {
    pub(crate) by: String,
    pub(crate) top: Option<Cursor>,
    pub(crate) at: Instant,
    /// Since when the server's room has been listed without a break (S2).
    pub(crate) listed_since: Option<Instant>,
    /// Masters asked to confirm it.
    pub(crate) tried: Vec<String>,
}

/// A fill whose holder fell silent, left or stalled: moved to `device`, or ended with
/// nobody left (`device` = None).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct FillMove {
    pub(crate) sid: String,
    pub(crate) cid: String,
    pub(crate) device: Option<String>,
    pub(crate) kind: DescKind,
}

pub(crate) struct ChannelAsks {
    seed: u64,
    nonce: u64,
    recorded: u64,
    cap: usize,
    asks: HashMap<Key, Ask>,
    fills: HashMap<Key, Fill>,
    /// Asks aside: their current nonce per (server, channel, device).
    asides: HashMap<(String, String, String), u64>,
    asked: HashMap<u64, Asked>,
    turn: HashMap<Key, usize>,
    synced_at: HashMap<Key, Instant>,
    started_at: HashMap<Key, Instant>,
    swept_at: Option<Instant>,
    /// Per channel, the holders that vouched from at or above its hole's top (the top).
    short: HashMap<Key, (Option<Cursor>, HashMap<String, Instant>)>,
    claims: HashMap<Key, Claim>,
    /// 0.14-interop: devices that answered without a nonce this session.
    legacy: HashSet<String>,
    /// When each descending page goes out.
    pub(crate) history: super::history_fill::HistoryFill,
    /// The change compares (HOL-SEC-245): settled days, parked cursors, channels whose
    /// keys we want soon, and the responder's compare budget.
    pub(crate) compare: Compares,
    /// Peeks past this device's history window (T5): their own asked-set, never `asked`.
    pub(crate) peeks: super::history_peek::Peeks,
}

impl Default for ChannelAsks {
    fn default() -> Self {
        let mut seed = [0u8; 8];
        let _ = getrandom::fill(&mut seed);
        Self::with_seed(u64::from_le_bytes(seed))
    }
}

/// Every online device of a member, other than our own identity and a bare master id
/// (G1), that may be asked for `channel_id`'s history.
pub(crate) fn holders(
    ws_room_peers: &HashMap<String, HashSet<String>>,
    state: &ServerState,
    local_master: &str,
    channel_id: &str,
) -> Vec<Holder> {
    let devices = ws_room_peers
        .values()
        .flatten()
        .filter(|d| !super::resolver::same_identity(d, local_master) && !super::resolver::is_bare_master(d));
    holders_among(state, devices, channel_id)
}

pub(crate) fn holders_among<'a>(
    state: &ServerState,
    devices: impl Iterator<Item = &'a String>,
    channel_id: &str,
) -> Vec<Holder> {
    let now_ms = super::types::now_ms().max(0) as u64;
    let mut seen = HashSet::new();
    devices
        .filter(|d| seen.insert(d.as_str()))
        .filter(|d| super::crypto_handler::sync_partner(Some(state), d, Some(channel_id)))
        .map(|d| {
            let master = super::resolver::resolve(d);
            let standing = match state.member_since(&master) {
                Some(since) if now_ms.saturating_sub(since) >= FRESH_MEMBER_MS => Standing::Established,
                Some(since) => Standing::New(since),
                None => Standing::Unknown,
            };
            Holder { device: d.clone(), master, standing }
        })
        .collect()
}

pub(crate) fn reachable(ws_room_peers: &HashMap<String, HashSet<String>>, device: &str) -> bool {
    ws_room_peers.values().any(|peers| peers.contains(device))
}

/// (device, channel) the committer asks: a re-added leaf may hold posts we missed at a
/// stale epoch, a member that just joined only what it took from us. Never a channel
/// the device's person may not read, as the ask names what we hold of it.
pub(crate) fn post_commit_asks(
    state: &ServerState,
    added: &[String],
    removals: &[String],
    add_masters: &HashMap<String, String>,
    channels: &[String],
    now_ms: u64,
    reachable: impl Fn(&str) -> bool,
) -> Vec<(String, String)> {
    let joined_just_now = |device: &str| {
        !removals.iter().any(|r| r == device)
            && add_masters
                .get(device)
                .and_then(|m| state.member_since(m))
                .is_some_and(|since| now_ms.saturating_sub(since) < FRESH_MEMBER_MS)
    };
    added
        .iter()
        .filter(|d| reachable(d) && !joined_just_now(d))
        .flat_map(|d| {
            channels
                .iter()
                .filter(|c| super::crypto_handler::sync_partner(Some(state), d, Some(c)))
                .map(|c| (d.clone(), c.clone()))
        })
        .collect()
}

/// THE start-confirmation rule (S3, HISTORY_SYNC_PLAN §3.3): whether `claimant`'s word
/// on where a channel starts is confirmed by `witness` (`None` = on its own). The
/// channel's `creator` (the author our CRDT state folded for it, still a member now;
/// never a field from a page) counts alone; anyone else needs a second identity. Whom a
/// confirmation is asked of and whose answer counts both read it. A device whose own
/// start is still only a claim answers Short (it says where it vouches from), so it
/// never witnesses whatever this says.
pub(crate) fn confirms(claimant: &str, witness: Option<&str>, creator: Option<&str>) -> bool {
    match witness {
        None => creator == Some(claimant),
        Some(witness) => witness != claimant,
    }
}

/// Who confirmed a start: the channel's creator alone, or two identities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Confirmation {
    Creator,
    Two,
}

fn keyed(seed: u64, parts: &[&str]) -> u64 {
    let mut hasher = std::collections::hash_map::DefaultHasher::new();
    seed.hash(&mut hasher);
    parts.hash(&mut hasher);
    hasher.finish()
}

/// `holders` grouped by person in this channel's ask order (random per process and
/// channel within a standing, new members oldest first), and how many of them a new
/// ask picks from: those of the best standing present.
fn people_in_order<'a>(seed: u64, key: &Key, holders: &'a [Holder]) -> (Vec<Vec<&'a Holder>>, usize) {
    let rank = |h: &Holder| match h.standing {
        Standing::Established => (0, 0, keyed(seed, &[&key.0, &key.1, &h.master])),
        Standing::New(since) => (1, since, keyed(seed, &[&key.0, &key.1, &h.master])),
        Standing::Unknown => (2, 0, keyed(seed, &[&key.0, &key.1, &h.master])),
    };
    let mut by_person: HashMap<&str, Vec<&Holder>> = HashMap::new();
    for h in holders {
        by_person.entry(h.master.as_str()).or_default().push(h);
    }
    let mut people: Vec<Vec<&Holder>> = by_person.into_values().collect();
    for devices in &mut people {
        devices.sort_by_key(|h| (keyed(seed, &[&key.0, &key.1, &h.device]), h.device.clone()));
        devices.dedup_by(|a, b| a.device == b.device);
    }
    people.sort_by_cached_key(|devices| (rank(devices[0]), devices[0].master.clone()));
    let best = people.first().map(|p| rank(p[0]).0);
    let picks = people.iter().take_while(|p| Some(rank(p[0]).0) == best).count();
    (people, picks)
}

impl ChannelAsks {
    pub(crate) fn with_seed(seed: u64) -> Self {
        Self {
            seed,
            nonce: seed,
            recorded: 0,
            cap: MIN_ASKED,
            asks: HashMap::new(),
            fills: HashMap::new(),
            asides: HashMap::new(),
            asked: HashMap::new(),
            turn: HashMap::new(),
            synced_at: HashMap::new(),
            started_at: HashMap::new(),
            swept_at: None,
            short: HashMap::new(),
            claims: HashMap::new(),
            legacy: HashSet::new(),
            history: super::history_fill::HistoryFill::default(),
            compare: Compares::default(),
            peeks: super::history_peek::Peeks::default(),
        }
    }

    /// Record what the catch-up ask `nonce` compared.
    /// Whether `nonce` still names an ask of ours waiting for its answer.
    pub(crate) fn is_asked(&self, nonce: u64) -> bool {
        self.asked.contains_key(&nonce)
    }

    pub(crate) fn set_check(&mut self, nonce: u64, check: CheckAsk) {
        if let Some(a) = self.asked.get_mut(&nonce) {
            a.check = Some(check);
        }
    }

    pub(crate) fn set_held(&mut self, nonce: u64, held: Held) {
        if let Some(a) = self.asked.get_mut(&nonce) {
            a.held = Some(held);
        }
    }

    /// A2: the catch-up `device` holds ends at its first page though more follow: the rest
    /// comes newest first. Counted as synced, like a whole answer.
    pub(crate) fn end_catch_up(&mut self, server_id: &str, channel_id: &str, device: &str, now: Instant) {
        let key = (server_id.to_string(), channel_id.to_string());
        if self.asks.get(&key).is_some_and(|a| a.holder == device) {
            self.asks.remove(&key);
            self.note_synced(key, now);
        }
    }

    fn note_synced(&mut self, key: Key, now: Instant) {
        if self.synced_at.len() >= self.cap {
            self.synced_at.retain(|_, at| now.saturating_duration_since(*at) < RECENTLY_SYNCED);
        }
        self.synced_at.insert(key, now);
    }

    /// An ask recorded but never sent: its record goes, and the slot it held ends, so the
    /// channel is asked afresh rather than waiting on an answer that cannot come.
    pub(crate) fn abandon(&mut self, nonce: u64) {
        let Some(a) = self.asked.remove(&nonce) else { return };
        let key = (a.sid, a.cid);
        match a.slot {
            Slot::Catch => match self.asks.get_mut(&key).filter(|x| x.current == Some(nonce)) {
                // A stalled catch-up waits for the sweep to move it on, as before the ask.
                Some(x) if x.stalled => x.current = None,
                Some(_) => {
                    self.asks.remove(&key);
                }
                None => {}
            },
            Slot::Fill => {
                if let Some(f) = self.fills.get_mut(&key).filter(|f| f.current == Some(nonce)) {
                    f.current = None;
                    f.in_flight = false;
                }
            }
            Slot::Aside => {
                let k = (key.0, key.1, a.device);
                if self.asides.get(&k) == Some(&nonce) {
                    self.asides.remove(&k);
                }
            }
        }
    }

    /// An answered ask aside gives up its slot (an ask that never answers ages out).
    pub(crate) fn end_aside(&mut self, taken: &Taken) {
        if taken.asked.slot == Slot::Aside && taken.current {
            self.asides.remove(&(taken.asked.sid.clone(), taken.asked.cid.clone(), taken.asked.device.clone()));
        }
    }

    /// The ascending ask `nonce` went out naming `from_row` (built after it was recorded).
    pub(crate) fn reshape_from_row(&mut self, nonce: u64, from_row: Option<i64>) {
        if let Some(Asked { shape: Shape::Asc { from_row: f, .. }, .. }) = self.asked.get_mut(&nonce) {
            *f = from_row;
        }
    }

    #[cfg(test)]
    pub(crate) fn asked_from_row_for_test(&self, nonce: u64) -> Option<Option<i64>> {
        match self.asked.get(&nonce).map(|a| &a.shape) {
            Some(Shape::Asc { from_row, .. }) => Some(*from_row),
            _ => None,
        }
    }

    #[cfg(test)]
    pub(crate) fn catch_current_for_test(&self, server_id: &str, channel_id: &str) -> Option<Option<u64>> {
        self.asks.get(&(server_id.to_string(), channel_id.to_string())).map(|a| a.current)
    }

    /// Size the asked-set from the channels we hold: a catch-up, a fill and room for
    /// asks aside per channel.
    pub(crate) fn set_cap(&mut self, channels: usize) {
        self.cap = MIN_ASKED.max(channels.saturating_mul(3).saturating_add(64));
    }

    fn in_flight(&self, key: &Key, now: Instant) -> bool {
        self.asks.get(key).is_some_and(|a| !a.stalled && !silent(a.heard_at, now))
    }

    fn synced_within(&self, key: &Key, now: Instant, within: Duration) -> bool {
        self.synced_at.get(key).is_some_and(|at| now.saturating_duration_since(*at) < within)
    }

    /// The device an open asks, or `None` while an ask is under way, just after the
    /// history came in, or with nobody to ask. Every ask catches up first: a hole waits
    /// for the new posts, never the other way round.
    pub(crate) fn start(&mut self, server_id: &str, channel_id: &str, holders: &[Holder], now: Instant) -> Option<String> {
        let key = (server_id.to_string(), channel_id.to_string());
        if self.synced_within(&key, now, RECENTLY_SYNCED) {
            return None;
        }
        self.start_catch_up(server_id, channel_id, holders, now)
    }

    /// [`Self::start`] for a catch-up after a return, however recently the channel synced.
    pub(crate) fn start_catch_up(&mut self, server_id: &str, channel_id: &str, holders: &[Holder], now: Instant) -> Option<String> {
        self.start_catch_up_but(server_id, channel_id, holders, &[], now)
    }

    /// [`Self::start_catch_up`] from a person other than `but` (the holder whose tail we
    /// just took: its newest rows may be stale).
    pub(crate) fn start_catch_up_but(&mut self, server_id: &str, channel_id: &str, holders: &[Holder], but: &[String], now: Instant) -> Option<String> {
        let key = (server_id.to_string(), channel_id.to_string());
        let just_started = self.started_at.get(&key).is_some_and(|at| now.saturating_duration_since(*at) < CATCH_UP_QUIET);
        if self.in_flight(&key, now) || just_started {
            return None;
        }
        let holders: Vec<Holder> = holders
            .iter()
            .filter(|h| !but.contains(&h.master) && !self.peeks.open_unnamed_to(server_id, channel_id, &h.device, now))
            .cloned()
            .collect();
        let (people, picks) = people_in_order(self.seed, &key, &holders);
        if picks == 0 {
            return None;
        }
        let turn = self.turn.entry(key.clone()).or_insert(0);
        let holder = people[*turn % picks][0].clone();
        *turn = turn.wrapping_add(1);
        if self.started_at.len() >= self.cap {
            self.started_at.retain(|_, at| now.saturating_duration_since(*at) < CATCH_UP_QUIET);
        }
        self.started_at.insert(key.clone(), now);
        self.insert(key, &holder.device, &holder.master, now);
        Some(holder.device)
    }

    /// Whether the member whose Welcome let us in may be asked for a channel now.
    pub(crate) fn start_with(&mut self, server_id: &str, channel_id: &str, device: &str, master: &str, now: Instant) -> bool {
        let key = (server_id.to_string(), channel_id.to_string());
        if self.in_flight(&key, now) || self.synced_within(&key, now, RECENTLY_SYNCED) {
            return false;
        }
        self.insert(key, device, master, now);
        true
    }

    /// Whether our sibling that welcomed us may be asked for a channel now: only an ask
    /// under way waits (a catch-up just finished came from someone who may lack what the
    /// sibling sent before our leaf).
    pub(crate) fn start_from(&mut self, server_id: &str, channel_id: &str, device: &str, master: &str, now: Instant) -> bool {
        let key = (server_id.to_string(), channel_id.to_string());
        if self.in_flight(&key, now) {
            return false;
        }
        self.insert(key, device, master, now);
        true
    }

    /// A catch-up we chose a holder for but did not send (the channel wants its tail, or
    /// the ask could not be recorded).
    pub(crate) fn drop_catch(&mut self, server_id: &str, channel_id: &str) {
        self.asks.remove(&(server_id.to_string(), channel_id.to_string()));
    }

    fn insert(&mut self, key: Key, device: &str, master: &str, now: Instant) {
        if self.asks.len() >= self.cap && !self.asks.contains_key(&key) {
            let oldest = self.asks.iter().min_by_key(|(_, a)| a.heard_at).map(|(k, _)| k.clone());
            if let Some(oldest) = oldest {
                self.asks.remove(&oldest);
            }
        }
        self.asks.insert(
            key,
            Ask {
                holder: device.to_string(),
                tried: vec![device.to_string()],
                tried_people: vec![master.to_string()],
                unreached: Vec::new(),
                heard_at: now,
                stalled: false,
                current: None,
            },
        );
    }

    pub(super) fn next_nonce(&mut self) -> u64 {
        self.nonce = self.nonce.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.nonce;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }

    /// Record an ask about to go to `device`; its nonce, or `None` when the asked-set is
    /// full (then the ask must not go out: its answer would be dropped). `chain` = the
    /// ask this one continues.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn record(&mut self, server_id: &str, channel_id: &str, device: &str, slot: Slot, shape: Shape, chain: Option<&Asked>, now: Instant) -> Option<u64> {
        if self.asked.len() >= self.cap {
            self.asked.retain(|_, a| now.saturating_duration_since(a.sent_at) < NEXT_PAGE_TTL);
        }
        if slot == Slot::Aside && !matches!(shape, Shape::Asc { walk: true, .. }) && self.walking(server_id, channel_id, device, now) {
            return None;
        }
        if self.asked.len() >= self.cap {
            hollow_log!("[HOLLOW-SYNC] Not asking {device} for {channel_id}: {} asks wait for answers", self.asked.len());
            return None;
        }
        let nonce = self.next_nonce();
        let (began, pages) = chain.map_or((now, 0), |c| (c.began, c.pages.saturating_add(1)));
        let key = (server_id.to_string(), channel_id.to_string());
        match slot {
            Slot::Catch => {
                if let Some(ask) = self.asks.get_mut(&key).filter(|a| a.holder == device) {
                    ask.current = Some(nonce);
                    ask.heard_at = now;
                }
            }
            Slot::Fill => {
                if let Some(fill) = self.fills.get_mut(&key).filter(|f| f.holder == device) {
                    fill.current = Some(nonce);
                    fill.in_flight = true;
                    fill.heard_at = now;
                }
            }
            Slot::Aside => {
                self.asides.insert((key.0.clone(), key.1.clone(), device.to_string()), nonce);
            }
        }
        self.recorded = self.recorded.wrapping_add(1);
        let asked = Asked { sid: key.0, cid: key.1, device: device.to_string(), slot, shape, sent_at: now, seq: self.recorded, began, pages, check: None, held: None };
        self.asked.insert(nonce, asked);
        Some(nonce)
    }

    /// 0.14-interop (L3): `device`'s walk of the channel awaits its page; an aside would
    /// take its place and the walk would end without its claim.
    fn walking(&self, server_id: &str, channel_id: &str, device: &str, now: Instant) -> bool {
        self.asides
            .get(&(server_id.to_string(), channel_id.to_string(), device.to_string()))
            .and_then(|nonce| self.asked.get(nonce))
            .is_some_and(|a| matches!(a.shape, Shape::Asc { walk: true, .. }) && now.saturating_duration_since(a.sent_at) < NEXT_PAGE_TTL)
    }

    fn is_current(&self, asked: &Asked, nonce: u64) -> bool {
        let key = (asked.sid.clone(), asked.cid.clone());
        match asked.slot {
            Slot::Catch => self.asks.get(&key).is_some_and(|a| a.holder == asked.device && a.current == Some(nonce)),
            Slot::Fill => self.fills.get(&key).is_some_and(|f| f.holder == asked.device && f.current == Some(nonce)),
            Slot::Aside => self.asides.get(&(key.0, key.1, asked.device.clone())) == Some(&nonce),
        }
    }

    /// The ask a page from `from` answers: the one its nonce names, for this server,
    /// channel and device. The ask is closed by its first page, whatever the page says.
    pub(crate) fn take(&mut self, server_id: &str, channel_id: &str, from: &str, nonce: u64, now: Instant) -> Option<Taken> {
        let matches = self.asked.get(&nonce).is_some_and(|a| a.sid == server_id && a.cid == channel_id && a.device == from);
        if !matches {
            return None;
        }
        let asked = self.asked.remove(&nonce)?;
        if now.saturating_duration_since(asked.sent_at) >= NEXT_PAGE_TTL {
            return None;
        }
        let current = self.is_current(&asked, nonce);
        Some(Taken { asked, current })
    }

    /// 0.14-interop (L1): a page without a nonce answers the oldest ascending catch-up or
    /// ask aside we sent `from` for this channel still open, if any (an old app answers
    /// one device's asks in the order they reached it); its sender is noted as an old
    /// app. Nothing else a nonce-less page can answer.
    pub(crate) fn take_unnamed_asc(&mut self, server_id: &str, channel_id: &str, from: &str, now: Instant) -> Option<Taken> {
        let nonce = self
            .asked
            .iter()
            .filter(|(_, a)| a.sid == server_id && a.cid == channel_id && a.device == from)
            .filter(|(_, a)| matches!(a.shape, Shape::Asc { .. }) && a.slot != Slot::Fill)
            .filter(|(_, a)| now.saturating_duration_since(a.sent_at) < NEXT_PAGE_TTL)
            .min_by_key(|(_, a)| a.seq)
            .map(|(n, _)| *n)?;
        let asked = self.asked.remove(&nonce)?;
        let current = self.is_current(&asked, nonce);
        Some(Taken { asked, current })
    }

    /// 0.14-interop (L2): a device that answered without a nonce: no descending ask goes
    /// to it this session.
    pub(crate) fn note_legacy(&mut self, device: &str) {
        if self.legacy.len() < self.cap {
            self.legacy.insert(device.to_string());
        }
    }

    pub(crate) fn is_legacy(&self, device: &str) -> bool {
        self.legacy.contains(device)
    }

    /// Whether an ask of ours for this channel still waits on `device`'s answer.
    pub(crate) fn has_open_ask(&self, server_id: &str, channel_id: &str, device: &str, now: Instant) -> bool {
        self.asked
            .values()
            .any(|a| a.sid == server_id && a.cid == channel_id && a.device == device && now.saturating_duration_since(a.sent_at) < NEXT_PAGE_TTL)
    }

    /// The newest ask aside of `device` for this channel, while it waits for its page.
    pub(crate) fn aside_nonce(&self, server_id: &str, channel_id: &str, device: &str) -> Option<u64> {
        self.asides.get(&(server_id.to_string(), channel_id.to_string(), device.to_string())).copied().filter(|n| self.is_asked(*n))
    }

    /// How long the ask `nonce` has waited for its page, while it does.
    pub(crate) fn waited(&self, nonce: u64, now: Instant) -> Option<Duration> {
        self.asked.get(&nonce).map(|a| now.saturating_duration_since(a.sent_at))
    }

    /// `holders` in this channel's ask order: each person's first device in turn, then
    /// their next ones.
    pub(crate) fn holder_order(&self, server_id: &str, channel_id: &str, holders: &[Holder]) -> Vec<String> {
        let key = (server_id.to_string(), channel_id.to_string());
        let (people, _) = people_in_order(self.seed, &key, holders);
        let depth = people.iter().map(Vec::len).max().unwrap_or(0);
        (0..depth).flat_map(|i| people.iter().filter_map(move |p| p.get(i).map(|h| h.device.clone()))).collect()
    }

    /// An ascending page of `taken`: its rows, whether more follow and from where.
    pub(crate) fn hear_asc(&mut self, taken: &Taken, rows: usize, has_more: bool, held_from: Option<i64>, next: Option<Cursor>, now: Instant) -> Heard {
        let a = &taken.asked;
        let key = (a.sid.clone(), a.cid.clone());
        let continued = a.pages > 0;
        let past_tenure = now.saturating_duration_since(a.began) >= MAX_TENURE;
        let catch = (taken.current && a.slot == Slot::Catch).then(|| self.asks.get_mut(&key)).flatten();
        if has_more && rows > 0 && next.is_some() && !past_tenure {
            if let Some(ask) = catch {
                ask.heard_at = now;
            }
            return Heard { follow: next.filter(|_| taken.current), continued };
        }
        if has_more || held_from.is_some() || past_tenure {
            // Another holder may hold what this one could not give us.
            if let Some(ask) = catch {
                ask.stalled = true;
            }
            return Heard { follow: None, continued };
        }
        match a.slot {
            Slot::Catch if taken.current => {
                self.asks.remove(&key);
                self.note_synced(key, now);
            }
            Slot::Aside if taken.current => {
                self.asides.remove(&(key.0, key.1, a.device.clone()));
            }
            _ => {}
        }
        Heard { follow: None, continued }
    }

    /// Start (or keep) the fill of a channel for `kind` at `top`: the device to ask now,
    /// or `None` while its page is awaited or with nobody to ask. A fill keeps its holder
    /// while that holder answers; `prefer` (the member whose Welcome let us in) goes first.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn start_fill(
        &mut self,
        server_id: &str,
        channel_id: &str,
        kind: DescKind,
        top: Option<Cursor>,
        holders: &[Holder],
        prefer: Option<&Holder>,
        exclude: &[String],
        now: Instant,
    ) -> Option<String> {
        let key = (server_id.to_string(), channel_id.to_string());
        if let Some(fill) = self.fills.get_mut(&key) {
            if fill.in_flight || fill.stalled {
                return None;
            }
            if fill.top != top {
                fill.top = top;
                fill.next = None;
            }
            fill.kind = kind;
            return Some(fill.holder.clone());
        }
        let short = |d: &str| is_short(&self.short, &key, d, &top, now);
        let ok = |h: &Holder| {
            !short(&h.device)
                && !self.legacy.contains(&h.device)
                && !exclude.contains(&h.master)
                && !self.peeks.open_unnamed_to(server_id, channel_id, &h.device, now)
        };
        let pick = match prefer.filter(|h| ok(h) && holders.iter().any(|x| x.device == h.device)) {
            Some(h) => h.clone(),
            None => {
                let eligible: Vec<Holder> = holders.iter().filter(|h| ok(h)).cloned().collect();
                let (people, picks) = people_in_order(self.seed ^ 0x5f11, &key, &eligible);
                if picks == 0 {
                    return None;
                }
                people[0][0].clone()
            }
        };
        if self.fills.len() >= self.cap {
            return None;
        }
        self.fills.insert(
            key,
            Fill {
                holder: pick.device.clone(),
                master: pick.master.clone(),
                tried: vec![pick.device.clone()],
                tried_people: vec![pick.master.clone()],
                heard_at: now,
                began: now,
                stalled: false,
                in_flight: false,
                current: None,
                next: None,
                pages: 0,
                kind,
                top,
                exclude: exclude.to_vec(),
            },
        );
        Some(pick.device)
    }

    /// Where the fill's holder goes on: below this cursor (`None` = the hole's top), and
    /// whether that continues a contiguous chain.
    pub(crate) fn fill_next(&self, server_id: &str, channel_id: &str) -> Option<(Option<Cursor>, bool)> {
        self.fills.get(&(server_id.to_string(), channel_id.to_string())).and_then(|f| f.next.clone())
    }

    /// The fill's chain as an ask to continue (its tenure and page count).
    pub(crate) fn fill_chain(&self, server_id: &str, channel_id: &str) -> Option<Asked> {
        let f = self.fills.get(&(server_id.to_string(), channel_id.to_string()))?;
        Some(Asked {
            sid: server_id.to_string(),
            cid: channel_id.to_string(),
            device: f.holder.clone(),
            slot: Slot::Fill,
            shape: Shape::Asc { after: None, from_row: None, walk: false },
            sent_at: f.heard_at,
            seq: 0,
            began: f.began,
            pages: f.pages,
            check: None,
            held: None,
        })
    }

    /// Whether a fill page of the channel is awaited.
    pub(crate) fn fill_in_flight(&self, server_id: &str, channel_id: &str, now: Instant) -> bool {
        self.fills
            .get(&(server_id.to_string(), channel_id.to_string()))
            .is_some_and(|f| f.in_flight && !silent(f.heard_at, now))
    }

    /// Whether a catch-up page of the channel is awaited.
    pub(crate) fn catch_in_flight(&self, server_id: &str, channel_id: &str, now: Instant) -> bool {
        self.in_flight(&(server_id.to_string(), channel_id.to_string()), now)
    }

    /// The kind of the channel's fill, if one is open.
    pub(crate) fn fill_kind(&self, server_id: &str, channel_id: &str) -> Option<DescKind> {
        self.fills.get(&(server_id.to_string(), channel_id.to_string())).map(|f| f.kind)
    }

    pub(crate) fn end_fill(&mut self, server_id: &str, channel_id: &str) {
        self.fills.remove(&(server_id.to_string(), channel_id.to_string()));
    }

    /// A descending page of `taken`, judged: moves the fill only when it answers the
    /// fill's current ask. `More` keeps the holder, below the page's first served row;
    /// anything else hands the fill on, `Short` marking the holder for this top.
    pub(crate) fn hear_desc(&mut self, taken: &Taken, page: &DescPage, now: Instant) {
        if !taken.current || taken.asked.slot != Slot::Fill {
            return;
        }
        let key = (taken.asked.sid.clone(), taken.asked.cid.clone());
        let contiguous = matches!(taken.asked.shape, Shape::Desc { contiguous: true, .. });
        let Some(fill) = self.fills.get_mut(&key) else { return };
        fill.in_flight = false;
        fill.heard_at = now;
        match page {
            DescPage::More(next) if now.saturating_duration_since(fill.began) < MAX_TENURE => {
                fill.next = Some((Some(next.clone()), contiguous));
                fill.pages = fill.pages.saturating_add(1);
            }
            DescPage::More(_) | DescPage::HandOn => fill.stalled = true,
            DescPage::Short => {
                let top = fill.top.clone();
                fill.stalled = true;
                note_short(&mut self.short, &key, &taken.asked.device, &top, now);
            }
            DescPage::Start => {
                self.fills.remove(&key);
            }
        }
    }

    /// Catch-ups whose holder went silent, out of reach or stalled, moved to a person not
    /// yet tried (else a device): `(server, channel, holder)` to ask now.
    pub(crate) fn sweep_asks(
        &mut self,
        now: Instant,
        reachable: &dyn Fn(&str) -> bool,
        holders_of: &dyn Fn(&str, &str) -> Vec<Holder>,
    ) -> Vec<(String, String, String)> {
        if self.swept_at.is_some_and(|at| now.saturating_duration_since(at) < Duration::from_secs(1)) {
            return Vec::new();
        }
        self.swept_at = Some(now);
        self.asked.retain(|_, a| now.saturating_duration_since(a.sent_at) < NEXT_PAGE_TTL);
        let asked = &self.asked;
        self.asides.retain(|_, nonce| asked.contains_key(nonce));
        self.synced_at.retain(|_, at| now.saturating_duration_since(*at) < RECENTLY_SYNCED);
        self.started_at.retain(|_, at| now.saturating_duration_since(*at) < CATCH_UP_QUIET);
        for (_, devices) in self.short.values_mut() {
            devices.retain(|_, at| now.saturating_duration_since(*at) < SHORT_TTL);
        }
        self.short.retain(|_, (_, devices)| !devices.is_empty());
        let mut moved = Vec::new();
        let mut ended = Vec::new();
        for (key, ask) in self.asks.iter_mut() {
            if moved.len() >= MAX_MOVES_PER_SWEEP {
                break;
            }
            if !ask.stalled && !silent(ask.heard_at, now) && reachable(&ask.holder) {
                continue;
            }
            if !ask.stalled && !silent(ask.heard_at, now) && !ask.unreached.contains(&ask.holder) {
                ask.unreached.push(ask.holder.clone());
            }
            let holders = holders_of(&key.0, &key.1);
            let (people, _) = people_in_order(self.seed, key, &holders);
            let back = || people.iter().flatten().copied().find(|h| ask.unreached.contains(&h.device) && h.device != ask.holder && reachable(&h.device));
            match next_untried(&people, &ask.tried_people, &ask.tried).or_else(back) {
                Some(next) => {
                    ask.unreached.retain(|d| *d != next.device);
                    ask.holder = next.device.clone();
                    ask.tried.push(next.device.clone());
                    ask.tried_people.push(next.master.clone());
                    ask.heard_at = now;
                    ask.stalled = false;
                    ask.current = None;
                    moved.push((key.0.clone(), key.1.clone(), next.device.clone()));
                }
                None => ended.push(key.clone()),
            }
        }
        for key in ended {
            self.asks.remove(&key);
        }
        moved
    }

    /// Fills whose holder went silent, out of reach, stalled or past its tenure: moved
    /// to a person not yet tried and not short of the fill's top, or ended.
    pub(crate) fn sweep_fills(
        &mut self,
        now: Instant,
        reachable: &dyn Fn(&str) -> bool,
        holders_of: &dyn Fn(&str, &str) -> Vec<Holder>,
    ) -> Vec<FillMove> {
        let mut out = Vec::new();
        let mut ended = Vec::new();
        for (key, fill) in self.fills.iter_mut() {
            if out.len() >= MAX_MOVES_PER_SWEEP {
                break;
            }
            let silent_now = fill.in_flight && silent(fill.heard_at, now);
            let tenure = now.saturating_duration_since(fill.began) >= MAX_TENURE;
            if !fill.stalled && !silent_now && !tenure && reachable(&fill.holder) {
                continue;
            }
            // A confirmer is picked by standing, never handed on at random.
            if fill.kind == DescKind::Confirm {
                out.push(FillMove { sid: key.0.clone(), cid: key.1.clone(), device: None, kind: fill.kind });
                ended.push(key.clone());
                continue;
            }
            let holders: Vec<Holder> = holders_of(&key.0, &key.1)
                .into_iter()
                .filter(|h| {
                    !is_short(&self.short, key, &h.device, &fill.top, now) && !self.legacy.contains(&h.device) && !fill.exclude.contains(&h.master)
                })
                .collect();
            let (people, _) = people_in_order(self.seed ^ 0x5f11, key, &holders);
            match next_untried(&people, &fill.tried_people, &fill.tried) {
                Some(next) => {
                    fill.holder = next.device.clone();
                    fill.master = next.master.clone();
                    fill.tried.push(next.device.clone());
                    fill.tried_people.push(next.master.clone());
                    fill.heard_at = now;
                    fill.began = now;
                    fill.stalled = false;
                    fill.in_flight = false;
                    fill.current = None;
                    fill.next = None;
                    fill.pages = 0;
                    out.push(FillMove { sid: key.0.clone(), cid: key.1.clone(), device: Some(next.device.clone()), kind: fill.kind });
                }
                None => {
                    out.push(FillMove { sid: key.0.clone(), cid: key.1.clone(), device: None, kind: fill.kind });
                    ended.push(key.clone());
                }
            }
        }
        for key in ended {
            self.fills.remove(&key);
        }
        out
    }

    /// One identity (`by`) said the channel starts at `top` (`None` = it holds nothing
    /// of it): confirmed as [`confirms`] says, by `by` alone (the channel's `creator`) or
    /// once a second identity says the same of the same top.
    pub(crate) fn claim(&mut self, server_id: &str, channel_id: &str, by: &str, top: Option<Cursor>, creator: Option<&str>, now: Instant) -> ClaimStep {
        let key = (server_id.to_string(), channel_id.to_string());
        if confirms(by, None, creator) {
            self.claims.remove(&key);
            return ClaimStep::Confirmed(Confirmation::Creator, vec![by.to_string()]);
        }
        match self.claims.get_mut(&key) {
            Some(c) if c.top == top && confirms(&c.by, Some(by), creator) => {
                let witnesses = vec![c.by.clone(), by.to_string()];
                self.claims.remove(&key);
                ClaimStep::Confirmed(Confirmation::Two, witnesses)
            }
            Some(c) if c.top == top => ClaimStep::NeedConfirm,
            _ => {
                if self.claims.len() < self.cap {
                    self.claims.insert(key, Claim { by: by.to_string(), top, at: now, listed_since: None, tried: vec![by.to_string()] });
                }
                ClaimStep::NeedConfirm
            }
        }
    }

    /// TEST-ONLY: "server/channel" of every catch-up not yet ended, an owed one too.
    #[cfg(test)]
    pub(crate) fn catch_ups(&self) -> Vec<String> {
        self.asks.keys().chain(self.history.owed_catch_ups()).map(|(sid, cid)| format!("{sid}/{cid}")).collect()
    }

    /// TEST-ONLY: "server/channel" of every channel whose older history is still asked for.
    #[cfg(test)]
    pub(crate) fn fills_open(&self) -> Vec<String> {
        let asked = self.fills.iter().filter(|(_, f)| f.in_flight).map(|(key, _)| key.clone());
        let mut open: Vec<String> =
            asked.chain(self.claims.keys().cloned()).chain(self.history.tails_wanted()).map(|(sid, cid)| format!("{sid}/{cid}")).collect();
        open.sort();
        open.dedup();
        open
    }

    pub(crate) fn claim_of(&self, server_id: &str, channel_id: &str) -> Option<&Claim> {
        self.claims.get(&(server_id.to_string(), channel_id.to_string()))
    }

    /// A confirmer was asked (`master`), so it is not asked again for this claim.
    pub(crate) fn claim_tried(&mut self, server_id: &str, channel_id: &str, master: &str) {
        if let Some(c) = self.claims.get_mut(&(server_id.to_string(), channel_id.to_string()))
            && !c.tried.iter().any(|m| m == master)
        {
            c.tried.push(master.to_string());
        }
    }

    /// The claim is over: confirmed, voided by rows below it, or closed unconfirmed.
    pub(crate) fn end_claim(&mut self, server_id: &str, channel_id: &str) {
        self.claims.remove(&(server_id.to_string(), channel_id.to_string()));
    }

    /// The person a claim's confirmation goes to: of the holders not tried for it, the
    /// first master by `rank` (standing), never the claimant, never an old app.
    pub(crate) fn confirmer(&self, server_id: &str, channel_id: &str, holders: &[Holder], rank: &dyn Fn(Vec<String>) -> Vec<String>, now: Instant) -> Option<Holder> {
        let key = (server_id.to_string(), channel_id.to_string());
        let claim = self.claims.get(&key)?;
        let eligible: Vec<&Holder> = holders
            .iter()
            .filter(|h| confirms(&claim.by, Some(&h.master), None) && !claim.tried.contains(&h.master) && !self.legacy.contains(&h.device))
            .filter(|h| !is_short(&self.short, &key, &h.device, &claim.top, now))
            .collect();
        let mut masters: Vec<String> = eligible.iter().map(|h| h.master.clone()).collect();
        masters.sort();
        masters.dedup();
        let first = rank(masters).into_iter().next()?;
        let mut devices: Vec<&Holder> = eligible.into_iter().filter(|h| h.master == first).collect();
        devices.sort_by_key(|h| (keyed(self.seed, &[&key.0, &key.1, &h.device]), h.device.clone()));
        devices.first().map(|h| (*h).clone())
    }

    /// Each tick: whether each claim's server room is listed (S2), and the claims that
    /// may close on one identity's word: listed without a break for a silence, nobody
    /// left to confirm among `holders_of`, no fill page awaited.
    pub(crate) fn claims_due(&mut self, now: Instant, listed: &dyn Fn(&str) -> bool, holders_of: &dyn Fn(&str, &str) -> Vec<Holder>) -> Vec<(String, String, Claim)> {
        for ((sid, _), claim) in self.claims.iter_mut() {
            if !listed(sid) {
                claim.listed_since = None;
            } else if claim.listed_since.is_none() {
                claim.listed_since = Some(now);
            }
        }
        let due: Vec<Key> = self
            .claims
            .iter()
            .filter(|(key, c)| {
                let settled = c.listed_since.is_some_and(|l| now.saturating_duration_since(l.max(c.at)) >= CHANNEL_ASK_SILENCE);
                let can_confirm = holders_of(&key.0, &key.1).iter().any(|h| {
                    confirms(&c.by, Some(&h.master), None) && !c.tried.contains(&h.master) && !self.legacy.contains(&h.device) && !is_short(&self.short, key, &h.device, &c.top, now)
                });
                settled && !self.fills.get(*key).is_some_and(|f| f.in_flight) && !can_confirm
            })
            .map(|(k, _)| k.clone())
            .collect();
        due.into_iter().filter_map(|k| self.claims.remove(&k).map(|c| (k.0, k.1, c))).collect()
    }

    /// The relay session ended (`SessionLost`): every ask counts as silent now and moves
    /// on at the next sweep; answers already on the way still land by their records; a
    /// claim waits for the room to be listed again; every server is read again.
    pub(crate) fn went_away(&mut self, now: Instant) {
        self.history.went_away();
        let silent_since = now.checked_sub(CHANNEL_ASK_SILENCE).unwrap_or(now);
        for ask in self.asks.values_mut() {
            ask.heard_at = ask.heard_at.min(silent_since);
        }
        for fill in self.fills.values_mut() {
            if fill.in_flight {
                fill.heard_at = fill.heard_at.min(silent_since);
            } else {
                fill.stalled = true;
            }
        }
        for claim in self.claims.values_mut() {
            claim.listed_since = None;
        }
    }
}

/// The first person in `people` not yet tried, else a device not yet tried.
fn next_untried<'a>(people: &[Vec<&'a Holder>], tried_people: &[String], tried: &[String]) -> Option<&'a Holder> {
    people
        .iter()
        .find(|p| !tried_people.contains(&p[0].master))
        .map(|p| p[0])
        .or_else(|| people.iter().flatten().copied().find(|h| !tried.contains(&h.device)))
}

/// A holder that vouched from at or above a hole's top `top`: skipped for that hole for
/// [`SHORT_TTL`]. A hole that narrowed starts the list again.
fn note_short(short: &mut HashMap<Key, (Option<Cursor>, HashMap<String, Instant>)>, key: &Key, device: &str, top: &Option<Cursor>, now: Instant) {
    if short.len() >= MIN_ASKED * 16 && !short.contains_key(key) {
        return;
    }
    let (at_top, devices) = short.entry(key.clone()).or_insert_with(|| (top.clone(), HashMap::new()));
    if at_top != top {
        *at_top = top.clone();
        devices.clear();
    }
    if devices.len() < MAX_SHORT_HOLDERS || devices.contains_key(device) {
        devices.insert(device.to_string(), now);
    }
}

/// Whether `device` lately vouched from at or above the hole's top `top`.
fn is_short(short: &HashMap<Key, (Option<Cursor>, HashMap<String, Instant>)>, key: &Key, device: &str, top: &Option<Cursor>, now: Instant) -> bool {
    short.get(key).is_some_and(|(at_top, devices)| {
        at_top == top && devices.get(device).is_some_and(|at| now.saturating_duration_since(*at) < SHORT_TTL)
    })
}

fn silent(heard_at: Instant, now: Instant) -> bool {
    now.saturating_duration_since(heard_at) >= CHANNEL_ASK_SILENCE
}

/// Change compares a responder answers per (asker device, server, channel) a window.
pub(crate) const COMPARES_PER_WINDOW: usize = 6;
/// Change compares a responder answers per asker device a window, over every channel:
/// a member of many channels never multiplies its per-channel budget.
pub(crate) const COMPARES_PER_DEVICE_WINDOW: usize = 24;
const COMPARE_WINDOW: Duration = Duration::from_secs(60);
/// Asker keys the responder's budget remembers.
pub(crate) const COMPARE_KEYS_MAX: usize = 4_096;
/// Settled days remembered, and for how long.
pub(crate) const SETTLED_MAX: usize = 4_096;
const SETTLED_TTL: Duration = Duration::from_secs(6 * 60 * 60);
/// Continuations one catch-up sends per (channel, holder).
pub(crate) const CHAIN_MAX: u32 = 20;
/// Channels the key refresher takes first.
const WANTED_MAX: usize = 256;

type DeviceKey = (String, String, String);

/// A day a responder served that applied nothing here: its entry and ours as we sent it.
#[derive(Clone, Debug)]
struct Settled {
    theirs: crate::node::types::GapDay,
    ours: Option<(u32, u64)>,
    at: Instant,
}

/// Where a responder's compares of one channel continue, and how many continuations
/// this catch-up sent it.
#[derive(Clone, Debug, Default)]
struct Parked {
    gap_after: Option<crate::node::types::RowCursor>,
    changes_after: Option<crate::node::types::RowCursor>,
    sent: u32,
}

type SettledKey = (String, String, String, i64);

/// RAM state of the change compares (HOL-SEC-245); never persisted, every entry bounded.
#[derive(Default)]
pub(crate) struct Compares {
    budget: HashMap<DeviceKey, Vec<Instant>>,
    per_device: HashMap<String, Vec<Instant>>,
    settled: HashMap<SettledKey, Settled>,
    /// `settled` keys in the order they were written; a key written again stays behind
    /// its older copy, which eviction skips (its stamp no longer matches).
    settled_order: std::collections::VecDeque<(SettledKey, Instant)>,
    parked: HashMap<DeviceKey, Parked>,
    wanted: std::collections::VecDeque<Key>,
    /// Our asks recorded and waiting for their change digest, built off the event loop.
    deferred: std::collections::VecDeque<DeferredAsk>,
    /// When the blocking job building a batch of them started; one at a time.
    digest_job: Option<Instant>,
}

/// A continuation's parked cursors, put on the ask the job builds.
#[derive(Clone, Debug, Default)]
pub(crate) struct ContParts {
    pub(crate) gap_cursor: Option<crate::node::types::RowCursor>,
    pub(crate) change_cursor: Option<crate::node::types::RowCursor>,
}

/// A catch-up ask of ours, recorded in the asked-set, that goes once a blocking job has
/// built it: its watermarks, gap digest and change digest are store scans.
#[derive(Clone, Debug)]
pub(crate) struct DeferredAsk {
    pub(crate) nonce: u64,
    pub(crate) device: String,
    pub(crate) sid: String,
    pub(crate) cid: String,
    /// The `from_row` the ask was recorded with; the build may move it.
    pub(crate) from_row: Option<i64>,
    /// A continuation's cursors; `None` = a first ask.
    pub(crate) cont: Option<ContParts>,
    /// Whether it carries a change compare (judged again when built).
    pub(crate) changes: bool,
    /// Paced through the frame budget, else carried.
    pub(crate) paced: bool,
    /// Asks only for what one sender's dropped frames held.
    pub(crate) lost: Option<LostRows>,
}

/// The rows a repair asks for: `author`'s after the newest we hold from before its oldest
/// lost frame was sealed (its clock), or since its usual mark when that says nothing, and
/// nobody else's. `gap` = older ones may be missing too, so the gap digest rides.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct LostRows {
    pub(crate) author: String,
    pub(crate) sealed_ms: Option<i64>,
    pub(crate) gap: bool,
}

/// Asks waiting for their build; past it no new catch-up is asked until it drains.
pub(crate) const DEFERRED_MAX: usize = 1_024;
/// Asks one blocking job builds.
pub(crate) const DIGESTS_PER_JOB: usize = 16;
/// A job silent this long is taken for lost (its asks' records expire on their own).
const DIGEST_JOB_LOST: Duration = Duration::from_secs(60);

const DAY_MS: i64 = 24 * 60 * 60 * 1000;

/// Days one change echo may name: a change digest spans at most a month.
pub(crate) const ECHO_DAYS_MAX: usize = 32;

/// Whether a responder's change echo answers the digest `sent`: at most
/// [`ECHO_DAYS_MAX`] days, each once and in order, every one inside the span `sent`
/// covered. A responder may echo a day we hold nothing of, so the echo can be longer
/// than `sent.days`, never than its span. One that does not fit is read as no echo.
pub(crate) fn echo_fits(sent: &crate::node::types::GapDigest, days: &[crate::node::types::GapDay]) -> bool {
    let span = (sent.until.saturating_sub(1).div_euclid(DAY_MS) - sent.from.div_euclid(DAY_MS)).saturating_add(1);
    days.len() <= ECHO_DAYS_MAX
        && i64::try_from(days.len()).is_ok_and(|n| n <= span.max(0))
        && days.windows(2).all(|w| w[0].d < w[1].d)
        && days.iter().all(|d| d.d >= sent.from.div_euclid(DAY_MS) && d.d <= sent.until.saturating_sub(1).div_euclid(DAY_MS))
}

impl Compares {
    /// Whether the responder compares `device`'s change digest of `sid/cid` now (and
    /// counts it). A full map drops expired keys, then the oldest key of the asker
    /// identity holding the most, so a newcomer is always served (N5).
    pub(crate) fn allow(&mut self, device: &str, sid: &str, cid: &str, now: Instant) -> bool {
        let key = (device.to_string(), sid.to_string(), cid.to_string());
        if !self.budget.contains_key(&key) && self.budget.len() >= COMPARE_KEYS_MAX {
            self.budget.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW));
            if self.budget.len() >= COMPARE_KEYS_MAX {
                let mut per: HashMap<String, usize> = HashMap::new();
                for (d, _, _) in self.budget.keys() {
                    *per.entry(super::resolver::resolve(d)).or_default() += 1;
                }
                let heaviest = per.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))).map(|(id, _)| id);
                let oldest = self
                    .budget
                    .iter()
                    .filter(|((d, _, _), _)| heaviest.as_deref() == Some(super::resolver::resolve(d).as_str()))
                    .min_by_key(|(k, s)| (s.last().copied(), (*k).clone()))
                    .map(|(k, _)| k.clone());
                if let Some(k) = oldest {
                    self.budget.remove(&k);
                }
            }
        }
        if !self.per_device.contains_key(device) && self.per_device.len() >= COMPARE_KEYS_MAX {
            self.per_device.retain(|_, s| s.iter().any(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW));
            if self.per_device.len() >= COMPARE_KEYS_MAX {
                let oldest = self.per_device.iter().min_by_key(|(d, s)| (s.last().copied(), (*d).clone())).map(|(d, _)| d.clone());
                if let Some(d) = oldest {
                    self.per_device.remove(&d);
                }
            }
        }
        let across = self.per_device.entry(device.to_string()).or_default();
        across.retain(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW);
        let stamps = self.budget.entry(key).or_default();
        stamps.retain(|t| now.saturating_duration_since(*t) < COMPARE_WINDOW);
        if stamps.len() >= COMPARES_PER_WINDOW || across.len() >= COMPARES_PER_DEVICE_WINDOW {
            return false;
        }
        stamps.push(now);
        across.push(now);
        true
    }

    /// Days `device` served that applied nothing: in the digest sent to it, a day whose
    /// entry still equals ours as we sent it then is sent as its own entry, so it sees no
    /// difference; either side changing compares the day again.
    pub(crate) fn apply_settled(&self, device: &str, sid: &str, cid: &str, digest: &mut crate::node::types::GapDigest, now: Instant) {
        for ((d, s, c, day), st) in &self.settled {
            if d != device || s != sid || c != cid || now.saturating_duration_since(st.at) >= SETTLED_TTL {
                continue;
            }
            let pos = digest.days.iter().position(|e| e.d == *day);
            let current = pos.map(|i| (digest.days[i].n, digest.days[i].h));
            if current != st.ours {
                continue;
            }
            match pos {
                Some(i) => digest.days[i] = st.theirs,
                None => digest.days.push(st.theirs),
            }
        }
        digest.days.sort_by_key(|e| e.d);
    }

    /// `device` echoed `days` (its own entries) for the digest `sent`, and its page
    /// applied nothing here: the days of `sent` among them are settled with it. The echo
    /// was judged by [`echo_fits`] first; eviction pops the oldest writes, O(1) amortized.
    pub(crate) fn settle(&mut self, device: &str, sid: &str, cid: &str, sent: &crate::node::types::GapDigest, days: &[crate::node::types::GapDay], now: Instant) {
        for theirs in days {
            let Some(ours) = sent.days.iter().find(|e| e.d == theirs.d).map(|e| (e.n, e.h)) else { continue };
            while self.settled.len() >= SETTLED_MAX {
                let Some((k, at)) = self.settled_order.pop_front() else { break };
                if self.settled.get(&k).is_some_and(|st| st.at == at) {
                    self.settled.remove(&k);
                }
            }
            let key = (device.to_string(), sid.to_string(), cid.to_string(), theirs.d);
            self.settled_order.push_back((key.clone(), now));
            self.settled.insert(key, Settled { theirs: *theirs, ours: Some(ours), at: now });
        }
        if self.settled_order.len() > 2 * SETTLED_MAX {
            let settled = &self.settled;
            self.settled_order.retain(|(k, at)| settled.get(k).is_some_and(|st| st.at == *at));
        }
    }

    #[cfg(test)]
    pub(crate) fn settled_len_for_test(&self) -> usize {
        self.settled.len()
    }

    #[cfg(test)]
    pub(crate) fn parked_for_test(&self, device: &str, sid: &str, cid: &str) -> bool {
        self.parked.contains_key(&(device.to_string(), sid.to_string(), cid.to_string()))
    }

    /// Whether no further ask fits the build queue.
    pub(crate) fn deferred_full(&self) -> bool {
        self.deferred.len() >= DEFERRED_MAX
    }

    /// Hold an ask until a blocking job builds it; a full queue hands it back.
    pub(crate) fn defer(&mut self, ask: DeferredAsk) -> Result<(), Box<DeferredAsk>> {
        if self.deferred_full() {
            return Err(Box::new(ask));
        }
        self.deferred.push_back(ask);
        Ok(())
    }

    /// The next batch for a blocking job, while none runs.
    pub(crate) fn take_deferred(&mut self, now: Instant) -> Option<Vec<DeferredAsk>> {
        if self.deferred.is_empty() || self.digest_job.is_some_and(|at| now.saturating_duration_since(at) < DIGEST_JOB_LOST) {
            return None;
        }
        self.digest_job = Some(now);
        let n = self.deferred.len().min(DIGESTS_PER_JOB);
        Some(self.deferred.drain(..n).collect())
    }

    /// The running job delivered its batch.
    pub(crate) fn digests_done(&mut self) {
        self.digest_job = None;
    }

    #[cfg(test)]
    pub(crate) fn deferred_len_for_test(&self) -> usize {
        self.deferred.len()
    }

    /// TEST-ONLY: the devices the deferred asks go to, taken from the queue.
    #[cfg(test)]
    pub(crate) fn take_deferred_devices_for_test(&mut self) -> Vec<String> {
        self.deferred.drain(..).map(|d| d.device).collect()
    }

    /// A new catch-up of `sid/cid` asks `device`: its continuation count starts over.
    pub(crate) fn begin_chain(&mut self, device: &str, sid: &str, cid: &str) {
        self.parked.remove(&(device.to_string(), sid.to_string(), cid.to_string()));
    }

    /// `device`'s page said its compares continue past these cursors (the newest wins).
    pub(crate) fn park(&mut self, device: &str, sid: &str, cid: &str, gap_after: Option<crate::node::types::RowCursor>, changes_after: Option<crate::node::types::RowCursor>) {
        if self.parked.len() >= COMPARE_KEYS_MAX && !self.parked.contains_key(&(device.to_string(), sid.to_string(), cid.to_string())) {
            return;
        }
        let p = self.parked.entry((device.to_string(), sid.to_string(), cid.to_string())).or_default();
        p.gap_after = gap_after;
        p.changes_after = changes_after;
    }

    /// The cursors of the next continuation to `device`, counted, while this catch-up
    /// has sent it fewer than [`CHAIN_MAX`].
    #[allow(clippy::type_complexity)]
    pub(crate) fn take_parked(&mut self, device: &str, sid: &str, cid: &str) -> Option<(Option<crate::node::types::RowCursor>, Option<crate::node::types::RowCursor>)> {
        let p = self.parked.get_mut(&(device.to_string(), sid.to_string(), cid.to_string()))?;
        if (p.gap_after.is_none() && p.changes_after.is_none()) || p.sent >= CHAIN_MAX {
            return None;
        }
        p.sent += 1;
        Some((p.gap_after.take(), p.changes_after.take()))
    }

    /// A channel whose keys are not ready when we want to compare it: refreshed first.
    pub(crate) fn want_keys(&mut self, sid: &str, cid: &str) {
        let key = (sid.to_string(), cid.to_string());
        if self.wanted.contains(&key) {
            return;
        }
        if self.wanted.len() >= WANTED_MAX {
            self.wanted.pop_front();
        }
        self.wanted.push_back(key);
    }

    /// The channel the refresher takes first, if any (it stays until its keys are ready).
    pub(crate) fn first_wanted(&self) -> Option<Key> {
        self.wanted.front().cloned()
    }

    /// The wanted channel is ready (or gone): the next one comes first.
    pub(crate) fn wanted_done(&mut self, key: &Key) {
        self.wanted.retain(|k| k != key);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn people(names: &[&str]) -> Vec<Holder> {
        names
            .iter()
            .map(|n| Holder { device: n.to_string(), master: n.to_string(), standing: Standing::Established })
            .collect()
    }

    fn other(holders: &[Holder], not: &str) -> String {
        holders.iter().find(|h| h.device != not).unwrap().device.clone()
    }

    fn c(ts: i64, mid: &str) -> Cursor {
        (ts, mid.to_string())
    }

    const ASC: Shape = Shape::Asc { after: None, from_row: None, walk: false };

    fn desc(kind: DescKind, below: Option<Cursor>) -> Shape {
        Shape::Desc { below, kind, contiguous: true, held_nothing: false, held_oldest: None, limit: 200 }
    }

    /// Record a catch-up of the slot's holder and return its nonce.
    fn catch(asks: &mut ChannelAsks, holder: &str, now: Instant) -> u64 {
        asks.record("s", "c", holder, Slot::Catch, ASC, None, now).unwrap()
    }

    /// An ascending page: `Some(next)` = more follows after `next`.
    fn asc(asks: &mut ChannelAsks, from: &str, nonce: u64, next: Option<i64>, held: Option<i64>, now: Instant) -> Option<Heard> {
        let taken = asks.take("s", "c", from, nonce, now)?;
        Some(asks.hear_asc(&taken, 1, next.is_some(), held, next.map(|n| c(n, "m")), now))
    }

    #[test]
    fn one_ask_per_channel_at_a_time_and_the_next_ask_rotates() {
        let mut asks = ChannelAsks::with_seed(7);
        let holders = people(&["a", "b", "c"]);
        let t0 = Instant::now();
        let first = asks.start("s", "c", &holders, t0).expect("a holder");
        let n = catch(&mut asks, &first, t0);
        assert_eq!(asks.start("s", "c", &holders, t0), None, "one ask at a time");
        assert!(!asks.start_with("s", "c", "b", "b", t0), "a Welcome's ask waits for the one under way");
        assert!(!asc(&mut asks, &first, n, None, None, t0).unwrap().continued, "a first page continues nothing");
        assert_eq!(asks.start("s", "c", &holders, t0), None, "an open right after the history came in asks nobody");
        let quiet = t0 + CATCH_UP_QUIET;
        let caught_up = asks.start_catch_up("s", "c", &holders, quiet).expect("a catch-up asks anyway");
        assert_ne!(caught_up, first, "at the next holder in turn");
        let n = catch(&mut asks, &caught_up, quiet);
        asc(&mut asks, &caught_up, n, None, None, quiet);
        let third = asks.start("s", "c", &holders, quiet + RECENTLY_SYNCED).expect("a later open asks");
        assert!(third != first && third != caught_up, "and the turn goes round every holder");
    }

    #[test]
    fn a_silent_holder_hands_the_ask_on_and_its_late_pages_never_follow() {
        let mut asks = ChannelAsks::with_seed(2);
        let holders = people(&["a", "b"]);
        let t0 = Instant::now();
        let first = asks.start("s", "c", &holders, t0).unwrap();
        let n = catch(&mut asks, &first, t0);
        let of = |_: &str, _: &str| people(&["a", "b"]);
        let up = |_: &str| true;
        assert!(asks.sweep_asks(t0 + CHANNEL_ASK_SILENCE / 2, &up, &of).is_empty());
        let moved = asks.sweep_asks(t0 + CHANNEL_ASK_SILENCE * 2, &up, &of);
        assert_eq!(moved, vec![("s".to_string(), "c".to_string(), other(&holders, &first))]);
        let late = asc(&mut asks, &first, n, Some(20), None, t0 + CHANNEL_ASK_SILENCE * 2).expect("its own ask names it");
        assert_eq!(late.follow, None, "a late page of a holder that lost the slot was followed");
    }

    #[test]
    fn a_holder_that_leaves_hands_the_ask_on_at_once() {
        let mut asks = ChannelAsks::with_seed(3);
        let holders = people(&["a", "b"]);
        let t0 = Instant::now();
        let first = asks.start("s", "c", &holders, t0).unwrap();
        let next = other(&holders, &first);
        let left = |d: &str| d != first;
        let of = |_: &str, _: &str| people(&[next.as_str()]);
        assert_eq!(asks.sweep_asks(t0 + Duration::from_secs(2), &left, &of), vec![("s".to_string(), "c".to_string(), next.clone())]);
    }

    /// S6: a page names its ask; another channel's, another device's or a second page
    /// of one ask names nothing.
    #[test]
    fn a_page_answers_only_the_ask_it_names_and_the_first_page_closes_it() {
        let mut asks = ChannelAsks::with_seed(4);
        let t0 = Instant::now();
        asks.start("s", "c", &people(&["a"]), t0).unwrap();
        let n = catch(&mut asks, "a", t0);
        assert!(asks.take("s", "other", "a", n, t0).is_none(), "another channel");
        assert!(asks.take("s", "c", "b", n, t0).is_none(), "another device");
        assert!(asks.take("s", "c", "a", n ^ 1, t0).is_none(), "another nonce");
        let taken = asks.take("s", "c", "a", n, t0).expect("its own page");
        assert!(taken.current);
        assert!(asks.take("s", "c", "a", n, t0).is_none(), "a second page to one ask");
        assert!(asks.take_unnamed_asc("s", "c", "a", t0).is_none(), "nothing left for a nonce-less page");
    }

    #[test]
    fn a_crowded_millisecond_still_follows_by_its_keyset_cursor() {
        let mut asks = ChannelAsks::with_seed(4);
        let t0 = Instant::now();
        asks.start("s", "c", &people(&["a"]), t0).unwrap();
        let n = catch(&mut asks, "a", t0);
        let taken = asks.take("s", "c", "a", n, t0).unwrap();
        let heard = asks.hear_asc(&taken, 200, true, None, Some(c(5, "m1")), t0);
        assert_eq!(heard.follow, Some(c(5, "m1")));
        let next = asks.record("s", "c", "a", Slot::Catch, Shape::Asc { after: Some(c(5, "m1")), from_row: None, walk: false }, Some(&taken.asked), t0).unwrap();
        let taken = asks.take("s", "c", "a", next, t0).unwrap();
        assert!(taken.asked.pages == 1);
        assert_eq!(asks.hear_asc(&taken, 200, true, None, Some(c(5, "m9")), t0).follow, Some(c(5, "m9")), "the same millisecond stalled");
    }

    #[test]
    fn a_holder_keeps_an_ask_no_longer_than_its_tenure() {
        let mut asks = ChannelAsks::with_seed(6);
        let t0 = Instant::now();
        asks.start("s", "c", &people(&["slow", "other"]), t0).unwrap();
        let holder = asks.asks[&("s".to_string(), "c".to_string())].holder.clone();
        let n = catch(&mut asks, &holder, t0);
        let taken = asks.take("s", "c", &holder, n, t0 + MAX_TENURE).unwrap();
        assert_eq!(asks.hear_asc(&taken, 200, true, None, Some(c(1, "x")), t0 + MAX_TENURE).follow, None);
        let of = |_: &str, _: &str| people(&["slow", "other"]);
        let moved = asks.sweep_asks(t0 + MAX_TENURE + Duration::from_secs(1), &|_| true, &of);
        assert_eq!(moved.len(), 1, "past its tenure the ask moves on");
    }

    #[test]
    fn a_partial_catch_up_hands_on_and_a_whole_one_ends_the_ask() {
        let mut asks = ChannelAsks::with_seed(6);
        let of = |_: &str, _: &str| people(&["a", "b"]);
        let t0 = Instant::now();
        let first = asks.start("s", "c", &of("", ""), t0).unwrap();
        let n = catch(&mut asks, &first, t0);
        asc(&mut asks, &first, n, None, Some(9), t0);
        let t1 = t0 + Duration::from_secs(1);
        let moved = asks.sweep_asks(t1, &|_| true, &of);
        let [(_, _, second)] = moved.as_slice() else { panic!("{moved:?}") };
        let n = catch(&mut asks, second, t1);
        asc(&mut asks, second, n, None, None, t1);
        assert!(asks.sweep_asks(t1 + Duration::from_secs(1), &|_| true, &of).is_empty(), "a whole answer ends the ask");
    }

    #[test]
    fn first_asks_spread_over_holders_by_process_and_channel() {
        let holders = people(&["oldest", "b", "c", "d"]);
        let now = Instant::now();
        let mut firsts: HashMap<String, usize> = HashMap::new();
        for seed in 0..5 {
            let mut asks = ChannelAsks::with_seed(seed);
            for ch in 0..20 {
                *firsts.entry(asks.start_catch_up("s", &format!("ch{ch}"), &holders, now).unwrap()).or_default() += 1;
            }
        }
        assert_eq!(firsts.len(), 4, "{firsts:?}");
        assert!(firsts.values().all(|n| *n >= 10), "{firsts:?}");
    }

    #[test]
    fn a_person_with_many_devices_is_tried_once_before_the_others() {
        let mut holders: Vec<Holder> = (1..=4)
            .map(|i| Holder { device: format!("m-dev{i}"), master: "m".into(), standing: Standing::Established })
            .collect();
        holders.extend(people(&["honest"]));
        for seed in 0..8 {
            let mut asks = ChannelAsks::with_seed(seed);
            let t0 = Instant::now();
            let mut order = vec![asks.start("s", "c", &holders, t0).unwrap()];
            let of = |_: &str, _: &str| holders.clone();
            for k in 1..=5u32 {
                order.extend(asks.sweep_asks(t0 + CHANNEL_ASK_SILENCE * k, &|_| true, &of).into_iter().map(|m| m.2));
            }
            let person = |d: &str| if d.starts_with("m-dev") { "m" } else { "honest" };
            assert_ne!(person(&order[0]), person(&order[1]), "seed {seed}: {order:?}");
            assert_eq!(order.len(), 5, "then the person's other devices: {order:?}");
        }
    }

    #[test]
    fn standing_decides_who_is_asked_first() {
        let h = |d: &str, standing| Holder { device: d.into(), master: d.into(), standing };
        let all = vec![h("u", Standing::Unknown), h("n1", Standing::New(5)), h("n2", Standing::New(1)), h("e1", Standing::Established), h("e2", Standing::Established)];
        let now = Instant::now();
        for ch in 0..20 {
            let mut asks = ChannelAsks::with_seed(ch);
            let cid = format!("ch{ch}");
            let first = asks.start_catch_up("s", &cid, &all, now).unwrap();
            assert!(first.starts_with('e'), "{first}");
            let of = |_: &str, _: &str| all.clone();
            let rest: Vec<String> = (1..=4u32).flat_map(|k| asks.sweep_asks(now + CHANNEL_ASK_SILENCE * k, &|_| true, &of)).map(|m| m.2).collect();
            assert!(rest[0].starts_with('e') && rest[0] != first);
            assert_eq!(rest[1..], ["n2", "n1", "u"]);
        }
    }

    /// S7: the asked-set never takes more than its cap, and the caller sends nothing then.
    #[test]
    fn every_sent_ask_has_a_record_past_the_cap() {
        let mut asks = ChannelAsks::with_seed(1);
        let t0 = Instant::now();
        let recorded = (0..MIN_ASKED + 10).filter(|i| asks.record("s", &format!("c{i}"), "a", Slot::Aside, ASC, None, t0).is_some()).count();
        assert_eq!(recorded, MIN_ASKED, "the asked-set grew past its cap");
        asks.set_cap(1_000);
        assert!(asks.record("s", "more", "a", Slot::Aside, ASC, None, t0).is_some(), "a bigger cap for more channels");
        assert!(asks.record("s", "late", "a", Slot::Aside, ASC, None, t0 + NEXT_PAGE_TTL).is_some(), "expired records make room");
    }

    #[test]
    fn asides_follow_themselves_and_pages_nobody_asked_for_are_not() {
        let mut asks = ChannelAsks::with_seed(9);
        let t0 = Instant::now();
        let n = asks.record("s", "c", "a", Slot::Aside, ASC, None, t0).unwrap();
        assert!(asks.take("s", "c", "b", n, t0).is_none());
        let taken = asks.take("s", "c", "a", n, t0).unwrap();
        assert_eq!(asks.hear_asc(&taken, 5, true, None, Some(c(5, "x")), t0).follow, Some(c(5, "x")));
        assert!(asks.start_with("s", "c", "a", "a", t0), "an ask aside ends no one-holder ask");
    }

    /// The fill keeps its holder while pages come, goes on below the first served row,
    /// and a short holder is skipped for that top only.
    #[test]
    fn a_fill_walks_down_and_hands_a_short_holder_on() {
        let mut asks = ChannelAsks::with_seed(3);
        let holders = people(&["a", "b", "c"]);
        let t0 = Instant::now();
        let top = Some(c(100, "t"));
        let first = asks.start_fill("s", "c", DescKind::Fill, top.clone(), &holders, None, &[], t0).unwrap();
        let n = asks.record("s", "c", &first, Slot::Fill, desc(DescKind::Fill, top.clone()), None, t0).unwrap();
        assert!(asks.fill_in_flight("s", "c", t0));
        assert_eq!(asks.start_fill("s", "c", DescKind::Fill, top.clone(), &holders, None, &[], t0), None, "one page in flight");
        let taken = asks.take("s", "c", &first, n, t0).unwrap();
        asks.hear_desc(&taken, &DescPage::More(c(80, "x")), t0);
        assert_eq!(asks.fill_next("s", "c"), Some((Some(c(80, "x")), true)));
        assert_eq!(asks.start_fill("s", "c", DescKind::Fill, top.clone(), &holders, None, &[], t0).as_deref(), Some(first.as_str()));
        let n = asks.record("s", "c", &first, Slot::Fill, desc(DescKind::Fill, Some(c(80, "x"))), Some(&taken.asked), t0).unwrap();
        let taken = asks.take("s", "c", &first, n, t0).unwrap();
        asks.hear_desc(&taken, &DescPage::Short, t0);
        let of = |_: &str, _: &str| people(&["a", "b", "c"]);
        let moved = asks.sweep_fills(t0, &|_| true, &of);
        let [FillMove { device: Some(second), .. }] = moved.as_slice() else { panic!("{moved:?}") };
        assert_ne!(*second, first);
        asks.end_fill("s", "c");
        let again = asks.start_fill("s", "c", DescKind::Fill, top.clone(), &of("", ""), None, &[], t0).unwrap();
        assert_ne!(again, first, "a holder short of this top was asked for it again");
        asks.end_fill("s", "c");
        let lower = Some(c(50, "y"));
        let mut any = HashSet::new();
        for seed in 0..10 {
            let mut fresh = ChannelAsks::with_seed(seed);
            fresh.short = asks.short.clone();
            any.insert(fresh.start_fill("s", "c", DescKind::Fill, lower.clone(), &of("", ""), None, &[], t0).unwrap());
        }
        assert!(any.contains(&first), "a lower top skipped the holder short of the old one");
    }

    #[test]
    fn a_fill_with_nobody_left_ends() {
        let mut asks = ChannelAsks::with_seed(5);
        let t0 = Instant::now();
        let a = asks.start_fill("s", "c", DescKind::Tail, None, &people(&["a"]), None, &[], t0).unwrap();
        let n = asks.record("s", "c", &a, Slot::Fill, desc(DescKind::Tail, None), None, t0).unwrap();
        let taken = asks.take("s", "c", &a, n, t0).unwrap();
        asks.hear_desc(&taken, &DescPage::HandOn, t0);
        let moved = asks.sweep_fills(t0, &|_| true, &|_, _| people(&["a"]));
        assert_eq!(moved, vec![FillMove { sid: "s".into(), cid: "c".into(), device: None, kind: DescKind::Tail }]);
        assert_eq!(asks.fill_kind("s", "c"), None);
    }

    #[test]
    fn a_late_page_of_a_replaced_fill_ask_never_moves_the_fill() {
        let mut asks = ChannelAsks::with_seed(5);
        let t0 = Instant::now();
        let a = asks.start_fill("s", "c", DescKind::Fill, None, &people(&["a", "b"]), None, &[], t0).unwrap();
        let n = asks.record("s", "c", &a, Slot::Fill, desc(DescKind::Fill, None), None, t0).unwrap();
        let later = t0 + CHANNEL_ASK_SILENCE;
        let moved = asks.sweep_fills(later, &|_| true, &|_, _| people(&["a", "b"]));
        assert_eq!(moved.len(), 1);
        let taken = asks.take("s", "c", &a, n, later).expect("its record waits for it");
        assert!(!taken.current, "a former holder's page counted as the fill's");
        asks.hear_desc(&taken, &DescPage::More(c(1, "z")), later);
        assert_eq!(asks.fill_next("s", "c"), None, "a former holder's page moved the fill");
    }

    #[test]
    fn start_claim_needs_another_identity() {
        let mut asks = ChannelAsks::with_seed(1);
        let t0 = Instant::now();
        let top = Some(c(10, "a"));
        let creator = Some("founder");
        assert_eq!(asks.claim("s", "c", "m1", top.clone(), creator, t0), ClaimStep::NeedConfirm);
        assert_eq!(asks.claim("s", "c", "m1", top.clone(), creator, t0), ClaimStep::NeedConfirm, "the same identity twice");
        assert_eq!(asks.claim("s", "c", "m2", Some(c(9, "a")), creator, t0), ClaimStep::NeedConfirm, "another top is another claim");
        assert_eq!(asks.claim("s", "c", "m3", Some(c(9, "a")), creator, t0), ClaimStep::Confirmed(Confirmation::Two, vec!["m2".into(), "m3".into()]));
        assert!(asks.claim_of("s", "c").is_none());
    }

    /// Vitalik's rule: the channel's creator's word counts alone; nobody else's does, and
    /// with no creator known (none folded, or it left) every claim needs a second identity.
    #[test]
    fn the_creators_claim_counts_alone_and_nobody_elses() {
        let mut asks = ChannelAsks::with_seed(1);
        let t0 = Instant::now();
        assert_eq!(asks.claim("s", "c", "founder", None, Some("founder"), t0), ClaimStep::Confirmed(Confirmation::Creator, vec!["founder".into()]));
        assert!(asks.claim_of("s", "c").is_none(), "a confirmed claim stayed open");
        assert_eq!(asks.claim("s", "c", "m1", None, Some("founder"), t0), ClaimStep::NeedConfirm, "a member's claim counted alone");
        assert_eq!(asks.claim("s", "d", "founder", None, None, t0), ClaimStep::NeedConfirm, "a departed creator's claim counted alone");
        assert!(confirms("m1", Some("m2"), None) && !confirms("m1", Some("m1"), Some("m1")), "a witness is another identity");
    }

    /// S4: the confirmer is the highest standing identity online, never the claimant.
    #[test]
    fn start_claim_confirmer_is_the_highest_standing_identity_online() {
        let mut asks = ChannelAsks::with_seed(1);
        let t0 = Instant::now();
        asks.claim("s", "c", "sybil1", None, None, t0);
        let holders = people(&["sybil1", "sybil2", "sybil3", "elder"]);
        let rank = |mut v: Vec<String>| {
            v.sort_by_key(|m| if m == "elder" { 0 } else { 1 });
            v
        };
        assert_eq!(asks.confirmer("s", "c", &holders, &rank, t0).map(|h| h.master).as_deref(), Some("elder"));
        asks.claim_tried("s", "c", "elder");
        assert_ne!(asks.confirmer("s", "c", &holders, &rank, t0).map(|h| h.master).as_deref(), Some("sybil1"));
    }

    /// S2: a claim closes on one word only once the room has been listed for a silence.
    #[test]
    fn an_unconfirmed_close_waits_for_listed_presence() {
        let mut asks = ChannelAsks::with_seed(1);
        let t0 = Instant::now();
        asks.claim("s", "c", "m1", None, None, t0);
        let nobody = |_: &str, _: &str| Vec::new();
        assert!(asks.claims_due(t0 + CHANNEL_ASK_SILENCE * 2, &|_| false, &nobody).is_empty(), "closed while the room was not listed");
        let listed_at = t0 + CHANNEL_ASK_SILENCE * 2;
        assert!(asks.claims_due(listed_at, &|_| true, &nobody).is_empty(), "closed the moment the room was listed");
        asks.went_away(listed_at + CHANNEL_ASK_SILENCE / 2);
        assert!(asks.claims_due(listed_at + CHANNEL_ASK_SILENCE, &|_| true, &nobody).is_empty(), "a session loss did not restart the wait");
        let later = listed_at + CHANNEL_ASK_SILENCE * 3;
        assert!(asks.claims_due(later, &|_| true, &|_, _| people(&["m2"])).is_empty(), "closed with a confirmer online");
        assert_eq!(asks.claims_due(later, &|_| true, &nobody).len(), 1);
    }

    #[test]
    fn went_away_marks_asks_silent_and_keeps_records() {
        let mut asks = ChannelAsks::with_seed(2);
        let t0 = Instant::now();
        let first = asks.start("s", "c", &people(&["a", "b"]), t0).unwrap();
        let n = catch(&mut asks, &first, t0);
        asks.went_away(t0);
        assert!(!asks.catch_in_flight("s", "c", t0), "an ask on the dead socket still blocks the catch-up");
        assert!(asks.take("s", "c", &first, n, t0).is_some(), "a late answer lost its record");
    }

    #[test]
    fn a_legacy_page_answers_only_an_ascending_ask() {
        let mut asks = ChannelAsks::with_seed(2);
        let t0 = Instant::now();
        asks.record("s", "c", "old", Slot::Fill, desc(DescKind::Tail, None), None, t0).unwrap();
        assert!(asks.take_unnamed_asc("s", "c", "old", t0).is_none(), "a nonce-less page answered a descending ask");
        asks.record("s", "c", "old", Slot::Aside, ASC, None, t0).unwrap();
        assert!(asks.take_unnamed_asc("s", "c", "other", t0).is_none());
        assert!(asks.take_unnamed_asc("s", "c", "old", t0).is_some());
        assert!(asks.take_unnamed_asc("s", "c", "old", t0).is_none(), "one page per ask");
        asks.note_legacy("old");
        let fill = asks.start_fill("s", "c2", DescKind::Tail, None, &people(&["old"]), None, &[], t0);
        assert_eq!(fill, None, "a descending ask went to an old app");
    }

    fn server_with_member() -> (ServerState, String, String) {
        use crate::crdt::operations::{CrdtPayload, JoinAsk};
        use crate::crdt::testkeys::keys;
        let (kp, owner, pk) = keys(1);
        let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
        let sid = state.server_id.clone();
        let member = keys(2).1;
        let ask = JoinAsk::sign(&sid, 1, &keys(2).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
        (state, owner, member)
    }

    #[test]
    fn holders_are_members_devices_never_a_stranger_in_the_room_nor_ourselves() {
        let (state, owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let stranger = crate::crdt::testkeys::keys(3).1;
        let rooms = HashMap::from([(sid.clone(), HashSet::from([owner.clone(), member.clone(), stranger]))]);
        let general = format!("{}-general", &sid[..8]);
        let found: Vec<String> = holders(&rooms, &state, &owner, &general).into_iter().map(|h| h.device).collect();
        assert_eq!(found, vec![member.clone()]);
        let mine = holders_among(&state, [member.clone()].iter(), &general);
        assert_eq!(mine[0].master, member);
        assert!(matches!(mine[0].standing, Standing::New(_)), "a member who joined just now is new");
    }

    /// Review LOW 4: the committer asked a re-added device for channels its person may
    /// not read, naming what we hold of them.
    #[test]
    fn a_commit_asks_an_added_device_only_for_channels_it_may_read() {
        let (mut state, _owner, member) = server_with_member();
        let sid = state.server_id.clone();
        let general = format!("{}-general", &sid[..8]);
        let mut secret = state.channels[&general].clone();
        secret.visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        state.channels.insert("secret".into(), secret);
        let channels = vec![general.clone(), "secret".to_string()];
        let masters = HashMap::from([(member.clone(), member.clone())]);
        let added = vec![member.clone()];
        let now_ms = super::super::types::now_ms() as u64;
        let up = |_: &str| true;
        assert_eq!(
            post_commit_asks(&state, &added, &added, &masters, &channels, now_ms, up),
            vec![(member.clone(), general.clone())],
            "a re-added leaf is asked for what it may read",
        );
        assert!(post_commit_asks(&state, &added, &[], &masters, &channels, now_ms, up).is_empty(), "a new member is not asked");
        assert!(post_commit_asks(&state, &added, &added, &masters, &channels, now_ms, |_| false).is_empty(), "nor one out of reach");
        let later = now_ms + FRESH_MEMBER_MS;
        assert_eq!(post_commit_asks(&state, &added, &[], &masters, &channels, later, up), vec![(member, general)]);
    }

    /// F2: a holder the catch-up moved off only because it was out of reach (it never
    /// answered) is asked again once back, before an answer from a cleared holder ends
    /// the catch-up with posts it still lacks.
    #[test]
    fn w2c_a_holder_out_of_reach_when_asked_is_asked_again_after_a_cleared_answer() {
        let mut asks = ChannelAsks::with_seed(21);
        let t0 = Instant::now();
        let step = Duration::from_millis(1100);
        assert_eq!(asks.start_catch_up("s", "c", &people(&["k"]), t0).as_deref(), Some("k"));
        catch(&mut asks, "k", t0);
        let moved = asks.sweep_asks(t0 + step, &|d| d != "k", &|_, _| people(&["o"]));
        assert_eq!(moved, vec![("s".to_string(), "c".to_string(), "o".to_string())], "precondition: K out of reach, O asked");
        let n = catch(&mut asks, "o", t0 + step);
        asc(&mut asks, "o", n, None, Some(5_000), t0 + step).expect("O's cleared answer");
        let moved = asks.sweep_asks(t0 + step * 2, &|_| true, &|_, _| people(&["k", "o"]));
        assert_eq!(moved, vec![("s".to_string(), "c".to_string(), "k".to_string())], "the catch-up ended on a cleared holder's answer");
        let n = catch(&mut asks, "k", t0 + step * 2);
        asc(&mut asks, "k", n, None, None, t0 + step * 2).expect("K's answer");
        assert!(asks.sweep_asks(t0 + step * 3, &|_| true, &|_, _| people(&["k", "o"])).is_empty(), "K was asked a second time");
    }

    /// Each holder skipped for reach is asked again once: two such holders that both
    /// answer cleared never pass the catch-up back and forth.
    #[test]
    fn an_out_of_reach_holder_is_asked_again_once() {
        let mut asks = ChannelAsks::with_seed(26);
        let t0 = Instant::now();
        let step = Duration::from_millis(1100);
        let both = |_: &str, _: &str| people(&["k", "o"]);
        assert_eq!(asks.start_catch_up("s", "c", &people(&["k"]), t0).as_deref(), Some("k"));
        catch(&mut asks, "k", t0);
        assert_eq!(asks.sweep_asks(t0 + step, &|d| d != "k", &both).len(), 1, "precondition: moved to O");
        catch(&mut asks, "o", t0 + step);
        assert_eq!(asks.sweep_asks(t0 + step * 2, &|d| d != "o", &both), vec![("s".to_string(), "c".to_string(), "k".to_string())], "precondition: K again");
        let mut now = t0 + step * 2;
        let mut asked = Vec::new();
        for _ in 0..4 {
            let holder = asks.asks.get(&("s".to_string(), "c".to_string())).map(|a| a.holder.clone()).expect("the catch-up goes on");
            let n = catch(&mut asks, &holder, now);
            asc(&mut asks, &holder, n, None, Some(5_000), now).expect("a cleared answer");
            now += step;
            let moved = asks.sweep_asks(now, &|_| true, &both);
            asked.extend(moved.iter().map(|m| m.2.clone()));
            if moved.is_empty() {
                break;
            }
        }
        assert_eq!(asked, vec!["o".to_string()], "holders out of reach were asked again more than once");
    }

    /// A holder that went silent (in reach, no answer) is not asked again that way.
    #[test]
    fn a_silent_holder_is_not_asked_again_as_one_out_of_reach() {
        let mut asks = ChannelAsks::with_seed(22);
        let t0 = Instant::now();
        assert_eq!(asks.start_catch_up("s", "c", &people(&["k"]), t0).as_deref(), Some("k"));
        catch(&mut asks, "k", t0);
        let later = t0 + CHANNEL_ASK_SILENCE * 2;
        assert_eq!(asks.sweep_asks(later, &|_| true, &|_, _| people(&["k", "o"])).len(), 1, "precondition: moved to O");
        let n = catch(&mut asks, "o", later);
        asc(&mut asks, "o", n, None, Some(5_000), later).expect("O's cleared answer");
        assert!(asks.sweep_asks(later + Duration::from_secs(2), &|_| true, &|_, _| people(&["k", "o"])).is_empty(), "a silent holder was asked again");
    }

    /// N1: an ask aside nobody answered leaves with its record.
    #[test]
    fn an_unanswered_aside_ages_out_with_its_ask() {
        let mut asks = ChannelAsks::with_seed(23);
        let t0 = Instant::now();
        asks.record("s", "c", "a", Slot::Aside, ASC, None, t0).unwrap();
        assert_eq!(asks.asides.len(), 1);
        asks.sweep_asks(t0 + NEXT_PAGE_TTL / 2, &|_| true, &|_, _| Vec::new());
        assert_eq!(asks.asides.len(), 1, "an aside left while its answer may still come");
        asks.sweep_asks(t0 + NEXT_PAGE_TTL + Duration::from_secs(1), &|_| true, &|_, _| Vec::new());
        assert!(asks.asides.is_empty(), "an unanswered aside stayed for the process");
    }

    /// N2 (0.14-interop L3): no ask aside to a device takes the place of its walk of that
    /// channel while the walk awaits its page; other devices and channels are asked.
    #[test]
    fn an_aside_never_takes_a_walks_place() {
        let mut asks = ChannelAsks::with_seed(24);
        let t0 = Instant::now();
        let walk = Shape::Asc { after: None, from_row: None, walk: true };
        let n = asks.record("s", "c", "a", Slot::Aside, walk.clone(), None, t0).unwrap();
        assert!(asks.record("s", "c", "a", Slot::Aside, ASC, None, t0).is_none(), "an aside replaced the walk's ask");
        assert!(asks.record("s", "c", "b", Slot::Aside, ASC, None, t0).is_some());
        assert!(asks.record("s", "d", "a", Slot::Aside, ASC, None, t0).is_some());
        let taken = asks.take("s", "c", "a", n, t0).unwrap();
        assert!(taken.current, "the walk's page is no longer followed");
        let next = Shape::Asc { after: Some(c(5, "")), from_row: None, walk: true };
        assert!(asks.record("s", "c", "a", Slot::Aside, next, Some(&taken.asked), t0).is_some(), "the walk's next page");
        assert!(asks.record("s", "c", "a", Slot::Aside, ASC, None, t0 + NEXT_PAGE_TTL).is_some(), "a lost walk page held asides back for good");
    }

    /// N3 (0.14-interop L1): a page without a nonce answers the oldest open ascending ask
    /// to its device, as an old app answers in order.
    #[test]
    fn a_nonce_less_page_answers_the_oldest_open_ask() {
        let mut asks = ChannelAsks::with_seed(25);
        let t0 = Instant::now();
        assert_eq!(asks.start_catch_up("s", "c", &people(&["a"]), t0).as_deref(), Some("a"));
        catch(&mut asks, "a", t0);
        asks.record("s", "c", "a", Slot::Aside, ASC, None, t0).unwrap();
        let first = asks.take_unnamed_asc("s", "c", "a", t0).expect("the first answer");
        assert_eq!(first.asked.slot, Slot::Catch, "the first page went to the newer ask");
        let second = asks.take_unnamed_asc("s", "c", "a", t0).expect("the second answer");
        assert_eq!(second.asked.slot, Slot::Aside);
    }
}
