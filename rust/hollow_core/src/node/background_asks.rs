//! Who is asked for the pictures behind a profile card (#187), and when.
//!
//! An ask names a PERSON, never a hash: what to pull is read from the profile we hold, so
//! one person has one waiting picture, a changed one replaces it, and two people naming
//! the same picture each have their own ask.
//!
//! PRIVACY: whoever is asked learns that we are opening that person's card now. So one
//! holder at a time and the fewest strangers: our own other devices, the owner, online
//! friends, then other members at random, in servers that seat both us and the owner.
//! A member of any other server would learn the hash of a picture they were never shown,
//! and a hash is all it takes to fetch one. At most [`MAX_HELPERS`] of them hear of one
//! opening, however long its ask waits and however often the connection drops: the card is
//! closed long before, and the ask lives on for our own devices and the owner.
//!
//! The bytes ride the asset rail ([`super::emotes`]), whose receivers serve any hash they
//! hold, so clients from before backgrounds help too.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::assets::AssetKind;
use super::crypto_handler::{online_devices_for, ws_room_for_peer};
use crate::crdt::server_state::ServerState;

/// People whose picture we may be waiting for; the one wanted longest ago goes first.
const MAX_PEOPLE: usize = 64;
/// Servers one ask may look for helpers in.
const MAX_SERVERS: usize = 8;
/// Helpers told of one opened card, the owner and our own devices not counted.
const MAX_HELPERS: usize = 12;
/// Asks an event may leave waiting on a holder; a card being opened is never held back.
const MAX_OPEN: usize = 4;
/// How long a holder may say nothing before the next one is asked.
const SILENT: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 5 });
/// The same once it has answered with one picture and the other is still on its way.
const SENDING: Duration = Duration::from_secs(if cfg!(test) { 2 } else { 20 });
/// One of our own or the owner's devices that comes back is asked again after this long,
/// not once for each room it appears in; a helper without an Olm session is looked at again
/// as late.
const AGAIN: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 30 });
/// A request this soon after one of two pictures arrived is the app reading again for the
/// other, not a card opened again.
const REREAD: Duration = Duration::from_secs(10);
/// How often a holder's silence is looked at while one is being waited for.
pub(crate) const TICK: Duration = Duration::from_millis(if cfg!(test) { 200 } else { 1000 });

/// The wait before a person's third pull in a day, doubling with each one up to
/// [`GAP_MAX`]: a picture that changes every second costs a viewer about a dozen pulls
/// a day, while an ordinary second pick shows at once.
const GAP_FIRST: Duration = Duration::from_secs(if cfg!(test) { 1 } else { 60 });
const GAP_MAX: Duration = Duration::from_secs(6 * 60 * 60);
const DAY: Duration = Duration::from_secs(24 * 60 * 60);
const MAX_PACED: usize = 256;

/// What one person may take of backgrounds from us in [`SERVE_WINDOW`]: a reply is read
/// and encoded on the event loop. Past it they are told we do not hold it.
const SERVE_BYTES: usize = 8 * 1024 * 1024;
const SERVE_WINDOW: Duration = Duration::from_secs(60);
const MAX_SERVED: usize = 256;

/// What every step needs of the node.
#[derive(Clone, Copy)]
pub(crate) struct Ctx<'a> {
    pub ws_cmd_tx: &'a tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    pub ws_room_peers: &'a HashMap<String, HashSet<String>>,
    pub server_states: &'a HashMap<String, ServerState>,
    pub local_master: &'a str,
    pub local_device: &'a str,
    pub db_path: &'a str,
    pub db_passphrase: &'a str,
    /// Whether we hold an Olm session with a device.
    pub has_session: &'a (dyn Fn(&str) -> bool + Sync),
}

/// The holder being waited for and the pictures it has said nothing about yet. Only it
/// can say "missing": a device asked earlier repeating it would walk us through every
/// helper at once.
struct Turn {
    holder: String,
    open: Vec<String>,
    until: Instant,
}

struct Ask {
    /// The value the rest belongs to; empty while the pace holds a changed one back.
    value: String,
    missing: Vec<(String, AssetKind)>,
    /// Answered for this value: being checked, or bytes past the cap, which every holder
    /// would send again.
    settled: HashSet<String>,
    servers: Vec<String>,
    /// Our own and the owner's devices asked on this connection.
    asked: HashMap<String, Instant>,
    /// Helpers' devices told of this opening; only [`Self::opened`] forgets them.
    helpers: HashSet<String>,
    turn: Option<Turn>,
    paused: bool,
    /// Nobody left to ask until somebody arrives.
    stuck: bool,
    /// When to look again for a helper passed over for want of a session.
    look_again: Option<Instant>,
    /// When one picture arrived with the other still missing.
    half_at: Option<Instant>,
    wanted_at: Instant,
}

impl Ask {
    fn new(now: Instant) -> Self {
        Self {
            value: String::new(),
            missing: Vec::new(),
            settled: HashSet::new(),
            servers: Vec::new(),
            asked: HashMap::new(),
            helpers: HashSet::new(),
            turn: None,
            paused: false,
            stuck: false,
            look_again: None,
            half_at: None,
            wanted_at: now,
        }
    }

    fn renew(&mut self, value: String) {
        self.value = value;
        self.missing.clear();
        self.settled.clear();
        self.fresh_round();
    }

    /// Our own devices and the owner may be asked again. The helpers told stay told.
    fn fresh_round(&mut self) {
        self.asked.clear();
        self.turn = None;
        self.stuck = false;
    }

    /// The person opened the card (again): everybody may be asked afresh, unless this is
    /// the opening we are still working for.
    fn opened(&mut self, now: Instant) {
        if self.turn.is_none() && self.half_at.is_none_or(|at| now.duration_since(at) >= REREAD) {
            self.asked.clear();
            self.helpers.clear();
        }
    }

    fn may_look_in(&self, room: &str) -> bool {
        self.helpers.len() < MAX_HELPERS && self.servers.iter().any(|s| s == room)
    }

    /// The holder answered about `hash`; its turn ends once it has for every picture.
    fn answered(&mut self, holder: &str, hash: &str, now: Instant) {
        let Some(turn) = self.turn.as_mut().filter(|t| t.holder == holder) else { return };
        let before = turn.open.len();
        turn.open.retain(|h| h != hash);
        if turn.open.is_empty() {
            self.turn = None;
        } else if turn.open.len() < before {
            turn.until = now + SENDING;
        }
    }
}

struct Pace {
    pulls: u32,
    last: Instant,
}

fn gap(first: Duration, pulls: u32) -> Duration {
    match pulls {
        0 | 1 => Duration::ZERO,
        n => first.saturating_mul(1u32 << (n - 2).min(16)).min(GAP_MAX),
    }
}

/// A uniform pick from a stream of candidates, so a big room is neither copied nor sorted.
struct Pick {
    seen: u64,
    chosen: Option<(String, String)>,
}

impl Pick {
    fn offer(&mut self, dice: &mut Dice, device: &str, room: &str) {
        self.seen += 1;
        if dice.below(self.seen) == 0 {
            self.chosen = Some((device.to_string(), room.to_string()));
        }
    }
}

/// SplitMix64 from one system-random seed: a system call for each member of a big room
/// would cost more than the choice is worth.
struct Dice(u64);

impl Dice {
    fn new() -> Self {
        let mut seed = [0u8; 8];
        let _ = getrandom::fill(&mut seed);
        Self(u64::from_le_bytes(seed))
    }

    fn below(&mut self, n: u64) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        (z ^ (z >> 31)) % n
    }
}

/// The waiting asks, by the MASTER whose picture it is.
pub(crate) struct BackgroundAsks {
    asks: HashMap<String, Ask>,
    pace: HashMap<String, Pace>,
    gap_first: Duration,
    served: HashMap<String, (Instant, usize)>,
}

impl Default for BackgroundAsks {
    fn default() -> Self {
        Self { asks: HashMap::new(), pace: HashMap::new(), gap_first: GAP_FIRST, served: HashMap::new() }
    }
}

impl BackgroundAsks {
    /// The person opened `owner`'s card: pull what this device lacks of its background,
    /// looking for helpers in those of `servers` we share, the first [`MAX_SERVERS`]. While
    /// a holder is being waited for this only adds servers.
    pub(crate) fn request(&mut self, ctx: Ctx<'_>, owner: &str, servers: Vec<String>) {
        let now = Instant::now();
        let owner = super::resolver::resolve(owner);
        if let Some(ask) = self.asks.get_mut(&owner) {
            ask.opened(now);
        }
        self.want(ctx, owner, servers, now);
    }

    /// Pull what this device lacks of our own background. No card was opened, so an ask
    /// that has told its helpers tells no more.
    pub(crate) fn fetch_own(&mut self, ctx: Ctx<'_>) {
        self.want(ctx, ctx.local_master.to_string(), Vec::new(), Instant::now());
    }

    fn want(&mut self, ctx: Ctx<'_>, owner: String, servers: Vec<String>, now: Instant) {
        let ask = self.asks.entry(owner.clone()).or_insert_with(|| Ask::new(now));
        ask.wanted_at = now;
        // Cut only after the check: the app names every server the owner is in.
        let shared: Vec<String> =
            servers.into_iter().filter(|s| shared_server(ctx, s, &owner).is_some()).take(MAX_SERVERS).collect();
        for server in shared.into_iter().rev() {
            ask.servers.retain(|s| *s != server);
            ask.servers.insert(0, server);
        }
        ask.servers.truncate(MAX_SERVERS);
        while self.asks.len() > MAX_PEOPLE {
            let Some(oldest) = self.asks.iter().min_by_key(|(_, a)| a.wanted_at).map(|(o, _)| o.clone()) else { break };
            self.asks.remove(&oldest);
        }
        self.drive(ctx, &owner, now);
    }

    /// `device` appeared in `room`: whoever waits for it, or may now ask it, goes on.
    pub(crate) fn on_arrival(&mut self, ctx: Ctx<'_>, room: &str, device: &str) {
        if self.asks.is_empty() || device == ctx.local_device {
            return;
        }
        let now = Instant::now();
        let master = super::resolver::resolve(device);
        for (owner, ask) in &mut self.asks {
            let close = master == *owner || master == ctx.local_master;
            if close && ask.asked.get(device).is_some_and(|at| now.duration_since(*at) >= AGAIN) {
                ask.asked.remove(device);
            }
            if close || ask.may_look_in(room) {
                ask.stuck = false;
            }
        }
        self.pump(ctx, now);
    }

    /// The relay listed `room`: the first moment after a connect that shows who is there.
    pub(crate) fn on_room_listed(&mut self, ctx: Ctx<'_>, room: &str) {
        if self.asks.is_empty() {
            return;
        }
        let here: HashSet<String> = ctx
            .ws_room_peers
            .get(room)
            .into_iter()
            .flatten()
            .filter(|d| d.as_str() != ctx.local_device)
            .map(|d| super::resolver::resolve(d))
            .collect();
        for (owner, ask) in &mut self.asks {
            if here.contains(owner) || here.contains(ctx.local_master) || ask.may_look_in(room) {
                ask.stuck = false;
            }
        }
        self.pump(ctx, Instant::now());
    }

    /// Whether [`Self::on_tick`] has a holder's silence to look at.
    pub(crate) fn waits_on_a_holder(&self) -> bool {
        self.asks.values().any(|a| a.turn.is_some())
    }

    /// Moves on from a holder that said nothing, takes up a changed picture whose wait is
    /// over, and drops asks for people blocked since.
    pub(crate) fn on_tick(&mut self, ctx: Ctx<'_>) {
        if self.asks.is_empty() {
            return;
        }
        let now = Instant::now();
        self.asks.retain(|owner, _| !super::blocklist::is_blocked(owner));
        let due: Vec<String> =
            self.asks.iter().filter(|(o, a)| a.paused && self.may_pull(o, now)).map(|(o, _)| o.clone()).collect();
        for (owner, ask) in &mut self.asks {
            if ask.turn.as_ref().is_some_and(|t| now >= t.until) {
                ask.turn = None;
            }
            if due.contains(owner) {
                ask.paused = false;
            }
            if ask.look_again.is_some_and(|at| now >= at) {
                ask.stuck = false;
            }
        }
        self.pump(ctx, now);
    }

    /// Every ask lives on, and so does the list of helpers it told: a line that drops every
    /// few minutes would else walk one opened card through the whole server.
    pub(crate) fn on_disconnect(&mut self) {
        for ask in self.asks.values_mut() {
            ask.fresh_round();
        }
    }

    /// The most `hash` may weigh, or `None` when no background we wait for names it.
    pub(crate) fn recv_cap(&self, hash: &str) -> Option<usize> {
        self.asks.values().flat_map(|a| &a.missing).filter(|(h, _)| h == hash).map(|(_, kind)| kind.recv_cap()).max()
    }

    /// The bytes of `hash` came from `peer`. They match the hash, so whether we keep them
    /// or not nobody has anything else to send for it.
    pub(crate) fn on_bytes(&mut self, peer: &str, hash: &str) {
        let now = Instant::now();
        self.asks.retain(|_, ask| {
            if !ask.missing.iter().any(|(h, _)| h == hash) {
                return true;
            }
            ask.missing.retain(|(h, _)| h != hash);
            ask.settled.insert(hash.to_string());
            ask.answered(peer, hash, now);
            // The turn may be a later holder's, now waited on for less.
            if let Some(turn) = &mut ask.turn {
                turn.open.retain(|h| h != hash);
                if turn.open.is_empty() {
                    ask.turn = None;
                }
            }
            ask.half_at = Some(now);
            !ask.missing.is_empty()
        });
    }

    /// `peer` says it does not hold `hashes`.
    pub(crate) fn on_missing<'h>(&mut self, peer: &str, hashes: impl IntoIterator<Item = &'h String>) {
        let now = Instant::now();
        for hash in hashes {
            for ask in self.asks.values_mut() {
                ask.answered(peer, hash, now);
            }
        }
    }

    /// Whether `asker` may still take backgrounds from us; its own identity's devices
    /// always may.
    pub(crate) fn may_serve(&self, asker: &str, local_master: &str, now: Instant) -> bool {
        let who = super::resolver::resolve(asker);
        who == local_master
            || self.served.get(&who).is_none_or(|(since, bytes)| {
                now.duration_since(*since) >= SERVE_WINDOW || *bytes < SERVE_BYTES
            })
    }

    pub(crate) fn note_served(&mut self, asker: &str, bytes: usize, now: Instant) {
        let entry = self.served.entry(super::resolver::resolve(asker)).or_insert((now, 0));
        if now.duration_since(entry.0) >= SERVE_WINDOW {
            *entry = (now, 0);
        }
        entry.1 += bytes;
        if self.served.len() > MAX_SERVED {
            let oldest = self.served.iter().min_by_key(|(_, (since, _))| *since).map(|(w, _)| w.clone());
            if let Some(who) = oldest {
                self.served.remove(&who);
            }
        }
    }

    /// Give every ask that waits on nobody its next holder, the card opened last first,
    /// while at most [`MAX_OPEN`] wait on one.
    pub(crate) fn pump(&mut self, ctx: Ctx<'_>, now: Instant) {
        while self.asks.values().filter(|a| a.turn.is_some()).count() < MAX_OPEN {
            let next = self
                .asks
                .iter()
                .filter(|(_, a)| a.turn.is_none() && !a.paused && !a.stuck)
                .max_by_key(|(_, a)| a.wanted_at)
                .map(|(o, _)| o.clone());
            let Some(owner) = next else { return };
            self.drive(ctx, &owner, now);
        }
    }

    fn may_pull(&self, owner: &str, now: Instant) -> bool {
        self.pace.get(owner).is_none_or(|p| {
            let since = now.duration_since(p.last);
            since >= DAY || since >= gap(self.gap_first, p.pulls)
        })
    }

    fn note_pull(&mut self, owner: &str, now: Instant) {
        let pace = self.pace.entry(owner.to_string()).or_insert(Pace { pulls: 0, last: now });
        if now.duration_since(pace.last) >= DAY {
            pace.pulls = 0;
        }
        pace.pulls += 1;
        pace.last = now;
        if self.pace.len() > MAX_PACED {
            let oldest = self.pace.iter().min_by_key(|(_, p)| p.last).map(|(o, _)| o.clone());
            if let Some(owner) = oldest {
                self.pace.remove(&owner);
            }
        }
    }

    /// One step of `owner`'s ask. Leaves it gone, paused, stuck or waiting on a holder.
    fn drive(&mut self, ctx: Ctx<'_>, owner: &str, now: Instant) {
        if super::blocklist::is_blocked(owner) {
            self.asks.remove(owner);
            return;
        }
        let may_pull = self.may_pull(owner, now);
        let Some(ask) = self.asks.get_mut(owner) else { return };
        let Ok(store) = crate::storage::MessageStore::lease(ctx.db_path, ctx.db_passphrase) else {
            ask.stuck = true;
            return;
        };
        let value = store.load_profile_light(owner).ok().flatten().and_then(|p| p.background).unwrap_or_default();
        let changed = value != ask.value;
        let missing: Vec<_> = super::profile_background::wanted(&value)
            .into_iter()
            .filter(|(h, _)| changed || !ask.settled.contains(h))
            .filter(|(h, _)| !store.has_emote_blob(h).unwrap_or(false) && !super::image_gate::is_refused(&store, h))
            .collect();
        if missing.is_empty() {
            self.asks.remove(owner);
            return;
        }
        if changed {
            if !may_pull {
                ask.renew(String::new());
                ask.paused = true;
                return;
            }
            ask.renew(value);
        }
        ask.paused = false;
        // A new request may have brought somebody to ask where the last found nobody.
        ask.stuck = false;
        ask.look_again = None;
        ask.missing = missing;
        if ask.turn.is_none() {
            match next_holder(ask, owner, ctx, &store) {
                Next::Nobody => ask.stuck = true,
                Next::Later => {
                    ask.stuck = true;
                    ask.look_again = Some(now + AGAIN);
                }
                Next::Holder(next) => {
                    // A helper is told now or never: a request parked for a session would
                    // reach it long after we moved on to somebody else.
                    let no_session =
                        if next.helper { super::olm_lane::NoSession::Drop } else { super::olm_lane::NoSession::Queue };
                    // One request for each picture, so the still is there before the
                    // animation has crossed; the same holder for both, so one person learns.
                    for (hash, _) in &ask.missing {
                        super::olm_lane::carry(
                            ctx.ws_cmd_tx,
                            &next.device,
                            Some(&next.room),
                            &super::types::HavenMessage::EmoteRequest { hashes: vec![hash.clone()] },
                            no_session,
                        );
                    }
                    if next.helper {
                        ask.helpers.insert(next.device.clone());
                    } else {
                        ask.asked.insert(next.device.clone(), now);
                    }
                    ask.turn = Some(Turn {
                        holder: next.device,
                        open: ask.missing.iter().map(|(h, _)| h.clone()).collect(),
                        until: now + SILENT,
                    });
                }
            }
        }
        if changed {
            self.note_pull(owner, now);
        }
    }
}

struct Holder {
    device: String,
    room: String,
    helper: bool,
}

enum Next {
    Holder(Holder),
    /// Only helpers we hold no Olm session with; the node builds those by itself.
    Later,
    Nobody,
}

/// The next device to ask; see the module doc for the order.
fn next_holder(ask: &Ask, owner: &str, ctx: Ctx<'_>, store: &crate::storage::MessageStore) -> Next {
    let free = |d: &str| {
        d != ctx.local_device
            && !ask.asked.contains_key(d)
            && !ask.helpers.contains(d)
            && !super::resolver::is_revoked(d)
    };
    for who in [ctx.local_master, owner] {
        let mut devices = online_devices_for(ctx.ws_room_peers, who);
        devices.sort();
        for device in devices.into_iter().filter(|d| free(d)) {
            if let Some(room) = ws_room_for_peer(ctx.ws_room_peers, &device) {
                return Next::Holder(Holder { device, room, helper: false });
            }
        }
    }
    if ask.helpers.len() >= MAX_HELPERS {
        return Next::Nobody;
    }
    let friends: HashSet<String> = store
        .load_friends(Some("accepted"))
        .unwrap_or_default()
        .into_iter()
        .map(|(id, ..)| super::resolver::resolve(&id))
        .collect();
    let mut dice = Dice::new();
    let mut friend = Pick { seen: 0, chosen: None };
    let mut other = Pick { seen: 0, chosen: None };
    let mut keyless = false;
    for server in &ask.servers {
        let Some(state) = shared_server(ctx, server, owner) else { continue };
        for device in ctx.ws_room_peers.get(server).into_iter().flatten().filter(|d| free(d)) {
            let master = super::resolver::resolve(device);
            if master == owner
                || master == ctx.local_master
                || !state.members.contains_key(&master)
                || super::blocklist::is_blocked(&master)
            {
                continue;
            }
            if !(ctx.has_session)(device) {
                keyless = true;
                continue;
            }
            let pick = if friends.contains(&master) { &mut friend } else { &mut other };
            pick.offer(&mut dice, device, server);
        }
    }
    match friend.chosen.or(other.chosen) {
        Some((device, room)) => Next::Holder(Holder { device, room, helper: true }),
        None if keyless => Next::Later,
        None => Next::Nobody,
    }
}

/// `server` when it is a real one whose members count both us and `owner`: only its
/// members were shown the picture's name.
fn shared_server<'a>(ctx: Ctx<'a>, server: &str, owner: &str) -> Option<&'a ServerState> {
    if super::conference::is_conference_sid(server) {
        return None;
    }
    ctx.server_states
        .get(server)
        .filter(|s| s.members.contains_key(owner) && s.members.contains_key(ctx.local_master))
}

#[cfg(test)]
#[path = "background_asks_tests.rs"]
mod tests;
