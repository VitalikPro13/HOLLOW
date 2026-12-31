//! The voice seats two devices tell each other while their views of the server still
//! differ. A device refuses every voice signal from one it does not count as seated, so
//! an announce lost to a lagging view leaves two people in one room, each alone.
//! Three rules heal it: a seat is said once its hearer can be placed, one heard too
//! early waits for our view, and a join is answered with our own seat.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::types::*;
use super::voice_handler::{check_voice_mode_transition, join_refusal, may_hear_our_seat};
use super::ws_client::WsCommand;
use crate::crdt::server_state::ServerState;
use crate::crypto::MlsManager;

/// How long a seat waits for our view to place its device (as a held MLS add does).
const EARLY_TTL: Duration = Duration::from_secs(60);
/// Seats waiting in all. A device whose room lists it takes the place of one that is not.
const EARLY_CAP: usize = 256;
/// Seats one device may have waiting: it sits in one room of one server at a time.
const EARLY_PER_DEVICE: usize = 4;
/// Longest room or channel id kept: both are the sender's words.
const EARLY_NAME_MAX: usize = 128;
/// Devices told in one sweep, so a channel opened to a big server is no burst.
const TELLS_PER_SWEEP: usize = 32;
/// How long after we show again a room's list may still name devices gone meanwhile: the
/// relay lists the rooms that changed at once, and no quiet one.
const SHOWN_SETTLE: Duration = Duration::from_secs(3);

/// A seat [`join_refusal`] refused for something our view may still learn.
#[derive(Debug, Clone, PartialEq)]
pub(crate) struct EarlySeat {
    pub(crate) room: String,
    pub(crate) cid: String,
    pub(crate) device: String,
    since: Instant,
}

/// One node's voice announces: whom we told, and what we heard too early.
#[derive(Default)]
pub(crate) struct SeatBook {
    /// `"{room}:{channel}"` of a seat of ours -> the listed devices told of it.
    told: HashMap<String, HashSet<String>>,
    early: Vec<EarlySeat>,
    /// Rooms whose `members` arrived on this socket: the list we keep through a drop names
    /// devices gone since (R-ME-14).
    listed_now: HashSet<String>,
    /// (seat, device) back in the room while we still count it seated: the relay says no
    /// `peer_left` for an app that died and logged in anew, and its next join is news.
    returned: HashSet<(String, String)>,
    /// When we were last seen off screen.
    hidden_at: Option<Instant>,
    pub(crate) moves: super::voice_move::MoveBook,
}

fn listed(ws_room_peers: &HashMap<String, HashSet<String>>, room: &str, device: &str) -> bool {
    ws_room_peers.get(room).is_some_and(|p| p.contains(device))
}

/// The (room, channel) of a participant key; a meeting's room holds a colon of its own.
pub(crate) fn split_seat(vc_key: &str) -> Option<(&str, &str)> {
    if super::conference::is_conference_sid(vc_key) { vc_key.rsplit_once(':') } else { vc_key.split_once(':') }
}

impl SeatBook {
    pub(crate) fn has_early(&self) -> bool {
        !self.early.is_empty()
    }

    /// Our socket dropped: everyone took our seat away, and hears of it again once their
    /// room lists its members to us.
    pub(crate) fn on_suspended(&mut self) {
        self.listed_now.clear();
        self.told.clear();
    }

    pub(crate) fn on_session_lost(&mut self) {
        // Whom the person refused outlives a socket.
        *self = Self { moves: std::mem::take(&mut self.moves), ..Self::default() };
    }

    /// The relay just listed `room` to us.
    pub(crate) fn on_members(&mut self, room: &str) {
        self.listed_now.insert(room.to_string());
    }

    /// Seen off screen: the relay tells every room we left it, and our seats with it.
    pub(crate) fn watch_screen(&mut self) {
        if super::ws_client::backgrounded() {
            self.hidden_at = Some(Instant::now());
            self.told.clear();
        }
    }

    /// Whether the lists we hold may be the ones of before we went off screen.
    fn view_frozen(&self) -> bool {
        self.hidden_at.is_some_and(|t| t.elapsed() < SHOWN_SETTLE)
    }

    /// `device` came into `room`.
    pub(crate) fn on_arrived(&mut self, participants: &HashMap<String, HashSet<String>>, room: &str, device: &str) {
        let still_shown = participants.iter().filter(|(key, seated)| seated.contains(device) && split_seat(key).is_some_and(|(r, _)| r == room));
        self.returned.extend(still_shown.map(|(key, _)| (key.clone(), device.to_string())));
    }

    /// `device` left `room`: it hears our seat again when it returns, and says its own.
    pub(crate) fn on_device_gone(&mut self, room: &str, device: &str) {
        for (key, told) in self.told.iter_mut() {
            if split_seat(key).is_some_and(|(r, _)| r == room) {
                told.remove(device);
            }
        }
        self.early.retain(|e| e.room != room || e.device != device);
    }

    /// WE left `room`: who leaves a seat there is no longer said to us.
    pub(crate) fn on_room_left(&mut self, room: &str) {
        self.listed_now.remove(room);
        self.told.retain(|key, _| split_seat(key).is_none_or(|(r, _)| r != room));
        self.early.retain(|e| e.room != room);
    }

    /// `device` left the voice channel, or takes its seat now.
    pub(crate) fn drop_early(&mut self, room: &str, cid: &str, device: &str) {
        self.early.retain(|e| e.room != room || e.cid != cid || e.device != device);
    }

    /// Our own join of `cid`, or its repeat after a resume, went to the whole room:
    /// everyone listed there who may hear it did. A meeting hears its group's copy alone,
    /// which a member an epoch behind cannot read, so there each device is told by itself.
    pub(crate) fn on_announced(
        &mut self,
        participants: &HashMap<String, HashSet<String>>,
        server_states: &HashMap<String, ServerState>,
        ws_room_peers: &HashMap<String, HashSet<String>>,
        room: &str,
        cid: &str,
        device_peer_id: &str,
    ) {
        let key = format!("{room}:{cid}");
        if !participants.get(&key).is_some_and(|p| p.contains(device_peer_id)) {
            return;
        }
        let told = match ws_room_peers.get(room) {
            Some(peers) if !super::conference::is_conference_sid(room) => {
                peers.iter().filter(|p| may_hear_our_seat(server_states, None, room, cid, p)).cloned().collect()
            }
            _ => HashSet::new(),
        };
        self.told.insert(key, told);
    }

    pub(crate) fn mark_told(&mut self, room: &str, cid: &str, device: &str) {
        self.told.entry(format!("{room}:{cid}")).or_default().insert(device.to_string());
    }

    /// Keep a seat our view refuses until the view may place it. Never one no view will
    /// place: a device its roster removed, a bare master id, a room we are not in.
    pub(crate) fn hold_early(
        &mut self,
        server_states: &HashMap<String, ServerState>,
        ws_room_peers: &HashMap<String, HashSet<String>>,
        room: &str,
        cid: &str,
        device: &str,
        now: Instant,
    ) {
        if super::resolver::is_revoked(device)
            || super::resolver::is_bare_master(device)
            || room.len() > EARLY_NAME_MAX
            || cid.len() > EARLY_NAME_MAX
            || !(server_states.contains_key(room) || ws_room_peers.contains_key(room))
        {
            return;
        }
        if let Some(held) = self.early.iter_mut().find(|e| e.room == room && e.cid == cid && e.device == device) {
            held.since = now;
            return;
        }
        self.early.retain(|e| now.duration_since(e.since) < EARLY_TTL);
        // Its newest word is the true one, so a device over its share loses its oldest.
        while self.early.iter().filter(|e| e.device == device).count() >= EARLY_PER_DEVICE {
            let oldest = self.early.iter().enumerate().filter(|(_, e)| e.device == device).min_by_key(|(_, e)| e.since).map(|(i, _)| i);
            if let Some(i) = oldest {
                self.early.swap_remove(i);
            }
        }
        if self.early.len() >= EARLY_CAP {
            let stranger = self.early.iter().position(|e| !listed(ws_room_peers, &e.room, &e.device));
            match stranger {
                Some(i) if listed(ws_room_peers, room, device) => {
                    self.early.swap_remove(i);
                }
                _ => return,
            }
        }
        self.early.push(EarlySeat { room: room.into(), cid: cid.into(), device: device.into(), since: now });
    }

    /// The waiting seats `refused` lets through now, of devices still listed in their
    /// room; a lapsed one is forgotten.
    fn ripe(
        &self,
        ws_room_peers: &HashMap<String, HashSet<String>>,
        now: Instant,
        refused: impl Fn(&EarlySeat) -> bool,
    ) -> Vec<EarlySeat> {
        self.early
            .iter()
            .filter(|e| now.duration_since(e.since) < EARLY_TTL && listed(ws_room_peers, &e.room, &e.device) && !refused(e))
            .cloned()
            .collect()
    }
}

/// What seating a device touches.
pub(crate) struct Seats<'a> {
    pub(crate) book: &'a mut SeatBook,
    pub(crate) participants: &'a mut HashMap<String, HashSet<String>>,
    pub(crate) gossip_mode: &'a mut HashMap<String, bool>,
    pub(crate) gossip_overlays: &'a HashMap<String, super::gossip::GossipOverlay>,
    pub(crate) server_states: &'a HashMap<String, ServerState>,
    pub(crate) ws_room_peers: &'a HashMap<String, HashSet<String>>,
    pub(crate) ws_cmd_tx: &'a mpsc::UnboundedSender<WsCommand>,
    pub(crate) event_tx: &'a mpsc::Sender<NetworkEvent>,
    pub(crate) local_peer_str: &'a str,
    pub(crate) device_peer_id: &'a str,
}

impl Seats<'_> {
    fn we_sit_in(&self, vc_key: &str) -> bool {
        self.participants.get(vc_key).is_some_and(|p| p.contains(self.device_peer_id))
    }

    /// `device` says it sits in `cid` of `room`, on either lane. Whether it is seated now;
    /// a refused one may wait for our view ([`SeatBook::hold_early`]).
    pub(crate) async fn hear_join(&mut self, mls: Option<&MlsManager>, room: &str, cid: &str, device: &str) -> bool {
        // Both id forms: an echo of ours carries our DEVICE id.
        if device == self.local_peer_str || device == self.device_peer_id {
            return false;
        }
        if let Some(reason) = join_refusal(self.server_states, mls, room, device, cid) {
            hollow_log!("[HOLLOW-SECURITY] BLOCKED VoiceChannelJoin from {device} for {room}/{cid}: {reason}");
            self.book.hold_early(self.server_states, self.ws_room_peers, room, cid, device, Instant::now());
            return false;
        }
        self.seat(mls, room, cid, device).await;
        true
    }

    /// Seats a device [`join_refusal`] lets in, and answers a new one with our own seat
    /// there: it may have refused our announce, or never got one. The answer goes to that
    /// device alone, never to a meeting's group: there each answer is a join to everyone
    /// else, charged to our own voice signal limit, so any one guest could spend it.
    async fn seat(&mut self, mls: Option<&MlsManager>, room: &str, cid: &str, device: &str) {
        hollow_log!("[HOLLOW-VC] {device} joined voice channel {cid} in {room}");
        let vc_key = format!("{room}:{cid}");
        self.book.drop_early(room, cid, device);
        let returned = self.book.returned.remove(&(vc_key.clone(), device.to_string()));
        let fresh = self.participants.entry(vc_key.clone()).or_default().insert(device.to_string()) || returned;
        let _ = self.event_tx.send(NetworkEvent::VoiceChannelJoined {
            server_id: room.to_string(), channel_id: cid.to_string(),
            peer_id: device.to_string(), is_self: false,
        }).await;
        check_voice_mode_transition(
            &vc_key, room, cid, self.participants, self.gossip_mode, self.gossip_overlays, self.device_peer_id, self.event_tx,
        ).await;
        if fresh && self.we_sit_in(&vc_key) && listed(self.ws_room_peers, room, device) {
            tell_seat(self.book, self.server_states, mls, self.ws_cmd_tx, room, cid, device, "answering its join");
        }
    }

    /// Our seats go to each listed device that may hear them and was not told, and each
    /// seat that waited for our view and may be taken now is taken.
    pub(crate) async fn sweep(&mut self, mls: Option<&MlsManager>) {
        self.tell_untold(mls);
        let participants = &*self.participants;
        self.book.returned.retain(|(key, device)| participants.get(key).is_some_and(|p| p.contains(device)));
        let ripe = self.book.ripe(self.ws_room_peers, Instant::now(), |e| {
            join_refusal(self.server_states, mls, &e.room, &e.device, &e.cid).is_some()
        });
        for e in ripe {
            self.seat(mls, &e.room, &e.cid, &e.device).await;
        }
        self.book.early.retain(|e| e.since.elapsed() < EARLY_TTL);
    }

    fn tell_untold(&mut self, mls: Option<&MlsManager>) {
        let ours: HashSet<String> = self.participants.keys().filter(|k| self.we_sit_in(k)).cloned().collect();
        self.book.told.retain(|key, _| ours.contains(key));
        if self.book.view_frozen() {
            return;
        }
        let mut left = TELLS_PER_SWEEP;
        for key in &ours {
            let Some((room, cid)) = split_seat(key) else { continue };
            let Some(peers) = self.ws_room_peers.get(room).filter(|_| self.book.listed_now.contains(room)) else { continue };
            for device in peers {
                if left == 0 {
                    return;
                }
                if self.book.told.get(key).is_some_and(|t| t.contains(device)) {
                    continue;
                }
                if tell_seat(self.book, self.server_states, mls, self.ws_cmd_tx, room, cid, device, "it may hear it now") {
                    left -= 1;
                }
            }
        }
    }
}

/// Tells `device`, listed in `room`, that we sit in `cid` there: one join carried in Olm,
/// idempotent at the receiver. Whether it went: never to a device that may not hear it,
/// and never while our session is hidden (frozen view).
#[allow(clippy::too_many_arguments)]
pub(crate) fn tell_seat(
    book: &mut SeatBook,
    server_states: &HashMap<String, ServerState>,
    mls: Option<&MlsManager>,
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    room: &str,
    cid: &str,
    device: &str,
    why: &str,
) -> bool {
    if super::ws_client::backgrounded() || !may_hear_our_seat(server_states, mls, room, cid, device) {
        return false;
    }
    hollow_log!("[HOLLOW-VC] Re-announcing our presence in {cid} to {device} ({why})");
    // The room is KNOWN here, so send into it directly rather than through
    // `ws_room_for_peer` (first-match is the silent one-way-loss trap).
    super::olm_lane::carry(
        ws_cmd_tx, device, Some(room),
        &HavenMessage::VoiceChannelJoin { server_id: room.to_string(), channel_id: cid.to_string() },
        super::olm_lane::NoSession::Queue,
    );
    book.mark_told(room, cid, device);
    true
}

/// [`Seats::sweep`] in a frame of its own, off the event loop's.
pub(crate) fn sweep_step<'a>(mut seats: Seats<'a>, mls: Option<&'a MlsManager>) -> std::pin::Pin<Box<dyn std::future::Future<Output = ()> + Send + 'a>> {
    Box::pin(async move { seats.sweep(mls).await })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::server_state::{ChannelType, ChannelVisibility, MemberInfo};

    /// "me" owns "srv", whose first channel is a voice channel; `members` are in it.
    struct World {
        book: SeatBook,
        participants: HashMap<String, HashSet<String>>,
        gossip_mode: HashMap<String, bool>,
        overlays: HashMap<String, super::super::gossip::GossipOverlay>,
        states: HashMap<String, ServerState>,
        rooms: HashMap<String, HashSet<String>>,
        cid: String,
        cmd: (mpsc::UnboundedSender<WsCommand>, mpsc::UnboundedReceiver<WsCommand>),
        ev: (mpsc::Sender<NetworkEvent>, mpsc::Receiver<NetworkEvent>),
        _g: std::sync::MutexGuard<'static, ()>,
    }

    impl World {
        fn new(members: &[&str], listed: &[&str]) -> Self {
            let _g = super::super::resolver::test_lock();
            super::super::resolver::clear_all();
            let mut state = ServerState::new("srv".into(), "s".into(), "me".into());
            let cid = state.channels.keys().next().unwrap().clone();
            state.channels.get_mut(&cid).unwrap().channel_type = ChannelType::Voice;
            let mut w = Self {
                book: SeatBook::default(),
                participants: HashMap::new(),
                gossip_mode: HashMap::new(),
                overlays: HashMap::new(),
                states: HashMap::from([("srv".to_string(), state)]),
                rooms: HashMap::from([("srv".to_string(), listed.iter().map(|d| d.to_string()).collect())]),
                cid,
                cmd: mpsc::unbounded_channel(),
                ev: mpsc::channel(64),
                _g,
            };
            for m in members {
                w.admit(m);
            }
            w.book.on_members("srv");
            w
        }

        fn state(&mut self) -> &mut ServerState {
            self.states.get_mut("srv").unwrap()
        }

        fn admit(&mut self, m: &str) {
            self.state().members.insert(m.into(), MemberInfo { peer_id: m.into(), display_name: m.into() });
        }

        fn sit(&mut self) {
            let key = format!("srv:{}", self.cid);
            self.participants.entry(key).or_default().insert("me".into());
        }

        fn seats(&mut self) -> Seats<'_> {
            Seats {
                book: &mut self.book, participants: &mut self.participants, gossip_mode: &mut self.gossip_mode,
                gossip_overlays: &self.overlays, server_states: &self.states, ws_room_peers: &self.rooms,
                ws_cmd_tx: &self.cmd.0, event_tx: &self.ev.0, local_peer_str: "me", device_peer_id: "me",
            }
        }

        async fn hear(&mut self, device: &str) -> bool {
            let cid = self.cid.clone();
            self.seats().hear_join(None, "srv", &cid, device).await
        }

        fn hold(&mut self, device: &str, cid: &str) {
            self.book.hold_early(&self.states, &self.rooms, "srv", cid, device, Instant::now());
        }

        /// The devices told since the last look, sorted.
        fn told(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(cmd) = self.cmd.1.try_recv() {
                if let WsCommand::Carry { device, room, json, .. } = cmd {
                    assert_eq!(room.as_deref(), Some("srv"), "sent into the room it was heard in");
                    assert!(json.contains("vc_join"), "{json}");
                    out.push(device);
                }
            }
            out.sort();
            out
        }

        /// The devices shown as seated since the last look, one per event.
        fn shown(&mut self) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(ev) = self.ev.1.try_recv() {
                if let NetworkEvent::VoiceChannelJoined { peer_id, is_self: false, .. } = ev {
                    out.push(peer_id);
                }
            }
            out
        }
    }

    impl Drop for World {
        fn drop(&mut self) {
            super::super::resolver::clear_all();
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)] // the resolver guard is process-global
    async fn an_early_seat_lands_only_once_its_device_passes_the_judge() {
        let mut w = World::new(&[], &["a", "kicked"]);
        assert!(!w.hear("a").await && !w.hear("kicked").await, "neither is a member");
        w.seats().sweep(None).await;
        assert!(w.shown().is_empty() && w.participants.is_empty(), "waiting is not a seat");
        w.admit("a");
        w.seats().sweep(None).await;
        assert_eq!(w.shown(), ["a"], "HOL-SEC-138: the one still out stays out");
        w.seats().sweep(None).await;
        assert!(w.shown().is_empty(), "one seat, one arrival");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn an_early_seat_waits_for_the_channel_and_its_sight_too() {
        let mut w = World::new(&["a"], &["a"]);
        let cid = w.cid.clone();
        w.state().channels.get_mut(&cid).unwrap().visibility = ChannelVisibility::AdminPlus;
        assert!(!w.hear("a").await, "a cannot see the channel");
        w.seats().sweep(None).await;
        assert!(w.shown().is_empty());
        w.state().channels.get_mut(&cid).unwrap().visibility = ChannelVisibility::Everyone;
        w.seats().sweep(None).await;
        assert_eq!(w.shown(), ["a"]);
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn an_early_seat_ends_with_a_leave_a_departure_a_lost_session_or_its_time() {
        for how in ["leave", "gone", "lost", "we left", "unlisted", "old"] {
            let mut w = World::new(&[], &["a"]);
            assert!(!w.hear("a").await);
            let cid = w.cid.clone();
            match how {
                "leave" => w.book.drop_early("srv", &cid, "a"),
                "gone" => w.book.on_device_gone("srv", "a"),
                "lost" => w.book.on_session_lost(),
                "we left" => w.book.on_room_left("srv"),
                "unlisted" => w.rooms.get_mut("srv").unwrap().clear(),
                _ => w.book.early[0].since = Instant::now().checked_sub(EARLY_TTL).expect("uptime"),
            }
            w.admit("a");
            w.seats().sweep(None).await;
            assert!(w.shown().is_empty(), "{how}: a seat outlived what said it");
            assert_eq!(w.book.has_early(), how == "unlisted", "{how}: only a device that may be listed again still waits");
        }
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn an_echo_of_our_own_join_seats_no_second_us() {
        let mut w = World::new(&["our-device"], &["our-device"]);
        let cid = w.cid.clone();
        for ours in ["me", "our-device"] {
            let mut seats = w.seats();
            seats.device_peer_id = "our-device";
            assert!(!seats.hear_join(None, "srv", &cid, ours).await, "{ours}");
        }
        assert!(w.shown().is_empty() && w.participants.is_empty());
    }

    #[test]
    fn what_no_view_will_place_is_never_kept() {
        let mut w = World::new(&[], &["a"]);
        super::super::resolver::mark_revoked(&["removed".to_string()]);
        w.hold("removed", "c");
        w.hold("a", &"c".repeat(EARLY_NAME_MAX + 1));
        w.book.hold_early(&w.states, &w.rooms, "a room we are not in", "c", "a", Instant::now());
        let long = "r".repeat(EARLY_NAME_MAX + 1);
        w.rooms.insert(long.clone(), HashSet::new());
        w.book.hold_early(&w.states, &w.rooms, &long, "c", "a", Instant::now());
        super::super::resolver::note_roster("bare");
        assert!(super::super::resolver::is_bare_master("bare"), "fixture");
        w.hold("bare", "c");
        assert!(!w.book.has_early());
        w.rooms.insert("joining".into(), HashSet::new());
        w.book.hold_early(&w.states, &w.rooms, "joining", "c", "a", Instant::now());
        assert!(w.book.has_early(), "a room whose server state is still on its way");
    }

    #[test]
    fn early_seats_are_bounded_per_device_and_in_all() {
        let mut w = World::new(&[], &["listed", "a"]);
        for i in 0..EARLY_PER_DEVICE + 3 {
            w.hold("a", &format!("c{i}"));
        }
        assert_eq!(w.book.early.len(), EARLY_PER_DEVICE, "one device's share");
        assert!(w.book.early.iter().any(|e| e.cid == format!("c{}", EARLY_PER_DEVICE + 2)), "its newest word stays");
        assert!(w.book.early.iter().all(|e| e.cid != "c0"), "its oldest goes");
        w.hold("a", &format!("c{}", EARLY_PER_DEVICE + 2));
        assert_eq!(w.book.early.len(), EARLY_PER_DEVICE, "a repeat is no second seat");
        for i in 0..EARLY_CAP * 2 {
            w.hold(&format!("stranger{i}"), "c");
        }
        assert_eq!(w.book.early.len(), EARLY_CAP, "in all");
        assert!(w.book.early.iter().any(|e| e.device == "stranger0"), "an unlisted device takes nobody's place");
        w.hold("listed", "c");
        assert_eq!(w.book.early.len(), EARLY_CAP);
        assert!(w.book.early.iter().any(|e| e.device == "listed"), "a flood of unlisted devices keeps no listed one out");
        assert_eq!(w.book.early.iter().filter(|e| e.device == "a").count(), EARLY_PER_DEVICE, "nor takes a listed one's place");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn our_seat_goes_once_to_each_listed_device_that_may_hear_it() {
        let mut w = World::new(&["a", "away"], &["a", "stranger"]);
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "we sit nowhere");
        w.sit();
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a"], "R-ME-14: a member, and only a listed one");
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "once");
        w.admit("stranger");
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["stranger"], "told once it can be placed");
        w.book.on_device_gone("srv", "a");
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a"], "a device that left and is listed again hears it again");
        w.book.on_room_left("srv");
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "a room we left lists nobody to us");
        w.book.on_members("srv");
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a", "stranger"], "back in it, it hears us again");
        w.participants.clear();
        w.seats().sweep(None).await;
        w.sit();
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a", "stranger"], "a new seat is news to everyone");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn our_seat_is_said_only_against_a_fresh_list_and_on_screen() {
        let mut w = World::new(&["a"], &["a"]);
        w.sit();
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a"]);
        w.book.on_suspended();
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "the list we kept through a drop names devices gone since");
        w.book.on_members("srv");
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a"], "our drop took our seat away there");
        let away = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        super::super::ws_client::with_test_away(away, async {
            w.book.told.clear();
            w.seats().sweep(None).await;
            assert!(w.told().is_empty(), "hidden: a frozen view says nothing");
            w.book.mark_told("srv", &w.cid, "a");
            w.book.watch_screen();
        })
        .await;
        w.book.watch_screen();
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "back on screen, a list that changed meanwhile may still be on its way");
        w.book.hidden_at = Some(Instant::now().checked_sub(SHOWN_SETTLE).expect("uptime"));
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["a"], "a quiet room is not listed again: its list still holds");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_channel_opened_to_many_is_told_in_steps() {
        let names: Vec<String> = (0..TELLS_PER_SWEEP + 5).map(|i| format!("m{i}")).collect();
        let refs: Vec<&str> = names.iter().map(String::as_str).collect();
        let mut w = World::new(&refs, &refs);
        w.sit();
        w.seats().sweep(None).await;
        assert_eq!(w.told().len(), TELLS_PER_SWEEP);
        w.seats().sweep(None).await;
        assert_eq!(w.told().len(), 5, "the rest next time");
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn our_own_join_reaches_every_listed_member_who_may_hear_it() {
        let mut w = World::new(&["a"], &["a", "stranger"]);
        w.sit();
        let cid = w.cid.clone();
        w.book.on_announced(&w.participants, &w.states, &w.rooms, "srv", &cid, "me");
        w.seats().sweep(None).await;
        assert!(w.told().is_empty(), "a heard our join itself");
        w.admit("stranger");
        w.seats().sweep(None).await;
        assert_eq!(w.told(), ["stranger"], "it could not hear the join");
    }

    /// Where the event loop feeds the book. A device that leaves says its seat again on
    /// its return, so a missed line here shows as a ghost only when it comes back unseated.
    #[test]
    fn the_event_loop_tells_the_book_of_every_departure() {
        let read = |f: &str| {
            std::fs::read_to_string(std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src/node").join(f)).unwrap().replace("\r\n", "\n")
        };
        let (swarm, voice) = (read("swarm.rs"), read("voice_handler.rs"));
        let arm = |from: &str, to: &str| {
            let start = swarm.find(from).unwrap_or_else(|| panic!("missing {from}"));
            &swarm[start..start + swarm[start..].find(to).unwrap_or_else(|| panic!("missing {to}"))]
        };
        for (from, to, call) in [
            ("WsEvent::Suspended => {", "WsEvent::Resumed", "seat_book.on_suspended();"),
            ("WsEvent::SessionLost", "WsEvent::PeerJoined", "seat_book.on_session_lost();"),
            ("WsEvent::LeftRoom { room } => {", "WsEvent::PeerLeft", "seat_book.on_room_left(&room);"),
            ("WsEvent::PeerLeft { room, peer_id } => {", "WsEvent::RoomMembers", "seat_book.on_device_gone(&room, &peer_id);"),
            ("WsEvent::RoomMembers { room, peers } => {", "announce_seats_to_room(", "seat_book.on_device_gone(&room, gone);"),
            ("WsEvent::RoomMembers { room, peers } => {", "announce_seats_to_room(", "seat_book.on_members(&room);"),
            ("if seats_due {", "unseat_unqualified(", "seat_book.watch_screen();"),
            ("HavenMessage::VoiceChannelLeave { server_id, channel_id } => {", "\n        }\n", "seat_book.drop_early("),
            ("MessageEnvelope::VoiceChannelLeave { sid, cid } => {", ").await;", "seat_book.drop_early("),
            ("NodeCommand::VoiceChannelJoin { server_id, channel_id } => {", "handle_voice_channel_join(", "step.await;"),
        ] {
            assert!(arm(from, to).contains(call), "{from} skips {call}");
        }
        let resumed = &voice[voice.find("pub(crate) fn announce_seats_to_room(").unwrap()..];
        assert!(resumed[..resumed.find("\n}\n").unwrap()].contains("book.on_announced("), "a resume keeps who heard us before it");
        let arrived = &voice[voice.find("pub(crate) fn reannounce_voice_seats(").unwrap()..];
        assert!(arrived[..arrived.find("\n}\n").unwrap()].contains("book.on_arrived("), "a device back while still shown seated is not noted");
    }

    /// A meeting's join goes out under its group alone, which a member an epoch behind
    /// cannot read, so it counts nobody as told.
    #[test]
    fn a_meeting_join_counts_nobody_as_told() {
        let mut w = World::new(&[], &[]);
        let room = "conf:abcdef0123456789";
        let key = format!("{room}:{}", super::super::conference::CONF_CHANNEL);
        w.participants.insert(key.clone(), HashSet::from(["me".to_string()]));
        w.rooms.insert(room.into(), HashSet::from(["g".to_string()]));
        w.book.on_announced(&w.participants, &w.states, &w.rooms, room, super::super::conference::CONF_CHANNEL, "me");
        assert_eq!(w.book.told.get(&key), Some(&HashSet::new()));
        assert_eq!(split_seat(&key), Some((room, super::super::conference::CONF_CHANNEL)));
    }

    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_new_seat_beside_ours_is_answered_once() {
        let mut w = World::new(&["a", "b", "c"], &["a", "b"]);
        assert!(w.hear("a").await);
        assert!(w.told().is_empty(), "we do not sit there");
        w.sit();
        assert!(w.hear("b").await && w.hear("b").await, "a join comes on two lanes");
        assert_eq!(w.told(), ["b"], "answered once");
        assert!(w.hear("a").await);
        assert!(w.told().is_empty(), "a was seated before: two answers would never end");
        assert!(w.hear("c").await);
        assert!(w.told().is_empty(), "the room does not list c: nothing is buffered for it");
    }

    /// The relay says no `peer_left` for an app that died and logged in anew, so its old
    /// seat still stands when it sits down again, knowing nobody.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn a_device_back_while_still_shown_seated_is_answered_once() {
        let mut w = World::new(&["a", "b"], &["a", "b"]);
        w.sit();
        assert!(w.hear("a").await && w.hear("b").await);
        w.told();
        w.book.on_arrived(&w.participants, "another room", "a");
        assert!(w.hear("a").await);
        assert!(w.told().is_empty(), "it came into some other room");
        w.book.on_arrived(&w.participants, "srv", "a");
        assert!(w.hear("b").await);
        assert!(w.told().is_empty(), "b never went");
        assert!(w.hear("a").await && w.hear("a").await);
        assert_eq!(w.told(), ["a"], "once for each return");
        w.book.on_arrived(&w.participants, "srv", "a");
        let key = format!("srv:{}", w.cid);
        w.participants.get_mut(&key).unwrap().remove("a");
        w.seats().sweep(None).await;
        assert!(w.book.returned.is_empty(), "a seat that ended leaves no note behind");
        w.book.on_arrived(&w.participants, "srv", "a");
        assert!(w.book.returned.is_empty(), "nothing kept for whoever does not sit here");
    }
}
