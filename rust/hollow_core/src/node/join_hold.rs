//! Join asks a member back from away holds until it knows what it missed (HOL-SEC-121).
//!
//! The join ring replays oldest first, so a parked ask comes before the verdict that
//! answered it, and a member's own state can predate the joiner's removal until its
//! first sync with another member lands. An ask that arrives in that gap waits, then
//! goes through the ordinary handler.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::types::{HavenMessage, ServerStates};

/// Longest an ask waits, from our first roster of the server's room on this
/// connection; short of a live joiner's window, so a held answer still reaches it.
pub(crate) const HOLD_WAIT: Duration = Duration::from_secs(10);
/// Longest an ask waits while the relay's lock is past every door we hold: the relay's
/// grace for a moved lock, after which it hides us or a member's sync brought the move.
const DOOR_WAIT: Duration = Duration::from_secs(60);
/// Longest a parked ask waits for its ring's replay to end, the withdrawal its joiner
/// sent later in that ring included: a relay from before the end mark never sends one.
pub(crate) const RING_WAIT: Duration = DOOR_WAIT;
/// Asks held per server: the relay keeps 200 frames per ring.
const MAX_HELD: usize = 200;

/// An ask waiting to be judged, with what judging it needs.
pub(crate) struct HeldAsk {
    pub from: String,
    pub frame_ts: i64,
    pub msg: HavenMessage,
    /// A key an invite reset retired opened its box (`join_verdict::OLD_LINK`).
    pub old_link: bool,
    /// Whom the ask speaks for: their own sync never vouches for it.
    asker: [String; 2],
    parked: bool,
}

/// This connection's first look at one server we hold.
struct Fresh {
    since: Instant,
    /// Held while no socket was up, so it may have missed a removal.
    stale: bool,
    /// The join ring topic whose replay has not ended.
    ring: Option<String>,
    held: Vec<HeldAsk>,
}

#[derive(Default)]
pub(crate) struct JoinHold {
    known: HashSet<String>,
    fresh: HashMap<String, Fresh>,
    /// Server -> members whose answer to an ask of this connection we merged.
    synced: HashMap<String, HashSet<String>>,
    /// Servers any member's final answer to an ask of this connection reached, held
    /// before the socket or not.
    caught: HashSet<String>,
    /// The nonce this connection's sync asks carry; an answer the relay kept from an
    /// earlier ask carries an older one.
    ask: u64,
    /// Server -> the newest door of the relay's join lock as this connection read it
    /// (`None`: the relay holds no lock there).
    doors: HashMap<String, Option<String>>,
}

impl JoinHold {
    /// No socket is up (at start, or it died): every server held now may change
    /// without us. What waits is dropped; the next socket reads the ring again.
    pub(crate) fn went_away(&mut self, server_states: &ServerStates) {
        self.known = server_states.keys().cloned().collect();
        let dropped: usize = self.fresh.values().map(|f| f.held.len()).sum();
        if dropped > 0 {
            hollow_log!("[HOLLOW-CRDT] Dropped {dropped} held join ask(s) with the socket; the next ring read brings them back");
        }
        self.fresh.clear();
        self.synced.clear();
        self.caught.clear();
        self.doors.clear();
        self.ask = (super::types::now_ms().max(0) as u64).max(self.ask + 1);
    }

    pub(crate) fn ask(&self) -> u64 {
        self.ask
    }

    /// The relay's verified chain for a server, read on this connection: its newest
    /// door, or `None` where it holds no lock.
    pub(crate) fn lock_read(&mut self, server: &str, newest_door: Option<&str>) {
        self.doors.insert(server.to_string(), newest_door.map(str::to_string));
    }

    /// Our first roster of a server's room on this connection in which the relay shows
    /// us the room: a hidden socket reads no ring and sees no member to sync with.
    pub(crate) fn joined(&mut self, server: &str, hidden: bool) {
        if hidden {
            return;
        }
        let stale = self.known.contains(server);
        self.fresh
            .entry(server.to_string())
            .or_insert_with(|| Fresh { since: Instant::now(), stale, ring: None, held: Vec::new() });
    }

    /// The relay stopped showing us a server's room: its lock moved and our state may
    /// not hold why. Until it shows us the room again, we answer no ask for it.
    pub(crate) fn hidden(&mut self, server: &str) {
        let dropped = self.fresh.remove(server).map_or(0, |f| f.held.len());
        if dropped > 0 {
            hollow_log!("[HOLLOW-CRDT] Dropped {dropped} held join ask(s) for {server}: the relay hides us there now");
        }
        self.caught.remove(server);
        self.known.insert(server.to_string());
    }

    /// The server's join ring replay was asked for: parked asks wait for its end.
    pub(crate) fn ring_asked(&mut self, server: &str, topic: &str) {
        if let Some(fresh) = self.fresh.get_mut(server) {
            fresh.ring = Some(topic.to_string());
        }
    }

    /// The relay's mark after a replay.
    pub(crate) fn ring_ended(&mut self, room: &str, channel: &str) {
        if let Some(fresh) = self.fresh.get_mut(room).filter(|f| f.ring.as_deref() == Some(channel)) {
            fresh.ring = None;
        }
    }

    /// The (server, member) a message from `from` vouches for once handled: a member's
    /// final answer to a sync ask of this connection. A digest answer that splits ranges or
    /// asks for the vector is not final: the rest of the ask may hold what we missed.
    pub(crate) fn sync_mark(&self, msg: &HavenMessage, from: &str, server_states: &ServerStates) -> Option<(String, String)> {
        let HavenMessage::SyncResponse { server_id, nonce: Some(nonce), digest, x, .. } = msg else { return None };
        if digest.as_ref().is_some_and(|d| !d.groups.is_empty() || d.vector) {
            return None;
        }
        // A refusal that wants our roster or base served nothing yet.
        if x.as_ref().is_some_and(|x| x.roster_needed || x.base_unknown) {
            return None;
        }
        (*nonce == self.ask && server_states.get(server_id)?.is_member(from))
            .then(|| (server_id.clone(), super::resolver::resolve(from)))
    }

    pub(crate) fn synced(&mut self, mark: Option<(String, String)>) {
        if let Some((server, member)) = mark {
            self.caught.insert(server.clone());
            if self.known.contains(&server) {
                self.synced.entry(server).or_default().insert(member);
            }
        }
    }

    /// Whether this connection caught up on `server`: the relay shows us its room, and a
    /// member's final sync answer landed or none of `others` is there to give one.
    pub(crate) fn caught_up(&self, server: &str, others: &[String]) -> bool {
        self.fresh.contains_key(server) && (self.caught.contains(server) || others.is_empty())
    }

    /// [`Self::caught_up`], or the room shown to us for [`HOLD_WAIT`] with no answer yet:
    /// what an ask a member back from away answers is judged by (HOL-SEC-121, -286). It
    /// does not wait for `topic_catchup_done`: the rings carry channel traffic, never the
    /// roster or settling ops an answer about a restore reads, and a stale "dropped" only
    /// reaches a member whose fold counts it, which ignores it.
    pub(crate) fn answers_now(&self, server: &str, others: &[String]) -> bool {
        self.caught_up(server, others) || self.fresh.get(server).is_some_and(|f| f.since.elapsed() >= HOLD_WAIT)
    }

    /// `msg` back when it may be judged now; `None` when it waits or is dropped.
    /// `visible` names the member devices the relay shows us in a server's room. A
    /// withdrawal always comes straight back: noting one writes nothing, so it is read
    /// before any ask it spends leaves the hold, and never takes an ask's place in it.
    pub(crate) fn hold(
        &mut self,
        from: &str,
        frame_ts: i64,
        msg: HavenMessage,
        old_link: bool,
        visible: &dyn Fn(&str) -> Vec<String>,
        server_states: &ServerStates,
    ) -> Option<HavenMessage> {
        let (server, parked, asker) = match &msg {
            HavenMessage::ServerJoinRequest { server_id, parked, device_list, .. } => (
                server_id.clone(),
                *parked,
                [super::resolver::resolve(from), device_list.as_ref().map(|l| l.master.clone()).unwrap_or_default()],
            ),
            _ => return Some(msg),
        };
        // A server we may have missed a removal on, whose room the relay does not show us:
        // only a direct reaches us there, which no honest joiner sends to a hidden member.
        let Some(fresh) = self.fresh.get(&server) else {
            if self.known.contains(&server) {
                hollow_log!("[HOLLOW-SECURITY] Dropped a join ask from {from} for {server}: the relay does not show us its room");
                return None;
            }
            return Some(msg);
        };
        // Back from away, the relay may still show us the room for a grace after a lock
        // move we missed, or a member handed us the newest door before its sync landed:
        // nothing is judged until our state holds the relay's newest door.
        let door = if fresh.stale { door_current(&self.doors, &server, server_states) } else { Some(true) };
        if door == Some(false) && fresh.since.elapsed() >= DOOR_WAIT {
            hollow_log!("[HOLLOW-SECURITY] Dropped a join ask from {from} for {server}: the relay's join lock is past every door we hold");
            return None;
        }
        let age = fresh.since.elapsed();
        let waits = door == Some(false)
            || (parked && fresh.ring.is_some() && age < RING_WAIT)
            || (age < HOLD_WAIT
                && (door.is_none() || (fresh.stale && !informed(&asker, self.synced.get(&server), &visible(&server)))));
        if !waits {
            return Some(msg);
        }
        let fresh = self.fresh.get_mut(&server)?;
        if fresh.held.len() >= MAX_HELD {
            hollow_log!("[HOLLOW-SECURITY] Dropped a join ask from {from} for {server}: {MAX_HELD} already wait");
            return None;
        }
        hollow_log!("[HOLLOW-CRDT] Holding a join ask from {from} for {server} (parked {parked}) until we know what we missed");
        fresh.held.push(HeldAsk { from: from.to_string(), frame_ts, msg, old_link, asker, parked });
        None
    }

    pub(crate) fn holds_any(&self) -> bool {
        self.fresh.values().any(|f| !f.held.is_empty())
    }

    /// The held asks that may be judged now, in arrival order per server.
    pub(crate) fn due(&mut self, visible: &dyn Fn(&str) -> Vec<String>, server_states: &ServerStates) -> Vec<HeldAsk> {
        let mut out = Vec::new();
        for (server, fresh) in &mut self.fresh {
            if fresh.held.is_empty() {
                continue;
            }
            let door = if fresh.stale { door_current(&self.doors, server, server_states) } else { Some(true) };
            if door == Some(false) {
                if fresh.since.elapsed() >= DOOR_WAIT {
                    let dropped = std::mem::take(&mut fresh.held).len();
                    hollow_log!("[HOLLOW-SECURITY] Dropped {dropped} held join ask(s) for {server}: the relay's join lock is past every door we hold");
                }
                continue;
            }
            let age = fresh.since.elapsed();
            let room = visible(server);
            let synced = self.synced.get(server);
            let mut forced = 0usize;
            let (ready, wait): (Vec<HeldAsk>, Vec<HeldAsk>) = std::mem::take(&mut fresh.held).into_iter().partition(|ask| {
                // A parked ask is older in the ring than its withdrawal: it waits for the
                // ring's end past HOLD_WAIT.
                let ring_open = ask.parked && fresh.ring.is_some();
                let known = !ring_open && door.is_some() && (!fresh.stale || informed(&ask.asker, synced, &room));
                let expired = age >= if ring_open { RING_WAIT } else { HOLD_WAIT };
                forced += usize::from(expired && !known);
                expired || known
            });
            if forced > 0 {
                hollow_log!("[HOLLOW-CRDT] Judging {forced} held join ask(s) for {server} without the ring's end, a member's sync or a read of the relay's lock: none came in time");
            }
            fresh.held = wait;
            out.extend(ready);
        }
        out
    }

    #[cfg(test)]
    fn age(&mut self, server: &str, by: Duration) {
        if let Some(fresh) = self.fresh.get_mut(server) {
            fresh.since = super::types::earlier_by(fresh.since, by);
        }
    }
}

/// Whether this connection's read of the relay's lock shows a newest door we hold
/// (`None` until a read came).
fn door_current(doors: &HashMap<String, Option<String>>, server: &str, server_states: &ServerStates) -> Option<bool> {
    let newest = doors.get(server)?;
    Some(newest.as_deref().is_none_or(|door| server_states.get(server).is_some_and(|s| s.join_lock.holds_door(door))))
}

/// Whether we know what the members who could tell us more know: one besides the
/// asker synced with us, or none besides the asker is here to ask.
fn informed(asker: &[String; 2], synced: Option<&HashSet<String>>, visible: &[String]) -> bool {
    let other = |id: &str| !asker.iter().any(|a| super::resolver::same_identity(id, a));
    synced.is_some_and(|s| s.iter().any(|m| other(m))) || !visible.iter().any(|d| other(d))
}

/// The member devices the relay shows us in `server`'s room.
pub(crate) fn visible_members(
    server: &str,
    server_states: &ServerStates,
    ws_room_peers: &super::types::WsRoomPeers,
) -> Vec<String> {
    let (Some(state), Some(peers)) = (server_states.get(server), ws_room_peers.get(server)) else {
        return Vec::new();
    };
    peers.iter().filter(|d| state.is_member(d)).cloned().collect()
}

#[cfg(test)]
mod tests {
    use super::*;
        use crate::crdt::server_state::{MemberInfo, ServerState};

    fn ask(server: &str, parked: bool) -> HavenMessage {
        HavenMessage::ServerJoinRequest {
            server_id: server.into(),
            twitch_proof_json: None,
            nsfw_confirmed: false,
            requested_at: 1,
            device_list: None,
            parked,
            key_package: None,
            reply_key: String::new(),
            card: None,
            avatar_b64: String::new(),
            ask: None,
            follows_leave: None,
        }
    }

    fn states(members: &[&str]) -> ServerStates {
        let mut state = ServerState::new("srv".into(), "s".into(), "owner".into());
        for m in members {
            state.members.insert((*m).into(), MemberInfo { peer_id: (*m).into(), display_name: (*m).into() });
        }
        HashMap::from([("srv".to_string(), state)])
    }

    /// Back on a server held before the socket: the ring is replaying and `x` is here.
    fn back(stale: bool) -> JoinHold {
        let mut hold = JoinHold::default();
        if stale {
            hold.went_away(&states(&[]));
        }
        hold.joined("srv", false);
        hold.lock_read("srv", None);
        hold.ring_asked("srv", "~join");
        hold
    }

    fn answer(nonce: u64) -> HavenMessage {
        HavenMessage::SyncResponse { server_id: "srv".into(), ops_json: "[]".into(), nonce: Some(nonce), page: None, digest: None, x: None }
    }

    #[test]
    fn a_parked_ask_waits_for_the_end_of_the_ring_replay() {
        let nobody = |_: &str| Vec::new();
        let mut hold = back(false);
        assert!(hold.hold("j", 5, ask("srv", true), false, &nobody, &states(&[])).is_none(), "read during the replay");
        assert!(hold.hold("k", 5, ask("srv", false), false, &nobody, &states(&[])).is_some(), "a live ask on a server we just made is judged");
        assert!(hold.hold("j", 5, ask("other", true), false, &nobody, &states(&[])).is_some(), "a server with no ring read");
        assert!(hold.due(&nobody, &states(&[])).is_empty());
        hold.ring_ended("srv", "~other");
        assert!(hold.due(&nobody, &states(&[])).is_empty(), "another ring's end");
        hold.ring_ended("srv", "~join");
        let due = hold.due(&nobody, &states(&[]));
        assert_eq!(due.iter().map(|a| (a.from.as_str(), a.frame_ts)).collect::<Vec<_>>(), [("j", 5)]);
        assert!(hold.hold("j", 6, ask("srv", true), false, &nobody, &states(&[])).is_some(), "after the end, judged at once");
    }

    /// tmp7-8: a withdrawal is never held, so it is read before the parked asks it may
    /// spend leave the hold at the ring's end (HOL-SEC-271).
    #[test]
    fn a_parked_withdrawal_is_judged_before_the_asks_it_may_spend() {
        let nobody = |_: &str| Vec::new();
        let mut hold = back(false);
        let key = super::super::sealed_box::key_to_text(&[9; 32]);
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[60; 32]);
        let other = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[63; 32]);
        let withdrawn = |kp: &crate::identity::native_identity::NativeKeypair, parked: bool| HavenMessage::ServerJoinWithdrawn {
            server_id: "srv".into(),
            joiner_master: kp.peer_id(),
            withdrawal: Box::new(crate::crdt::operations::JoinWithdrawal::sign("srv", 1, &key, kp).unwrap()),
            parked,
        };
        let mut asked = ask("srv", true);
        if let HavenMessage::ServerJoinRequest { device_list, .. } = &mut asked {
            *device_list = Some(crate::identity::roster::Roster::new(&kp.peer_id()));
        }
        assert!(hold.hold("j", 5, asked, false, &nobody, &states(&[])).is_none());
        assert!(hold.hold("j", 6, withdrawn(&kp, true), false, &nobody, &states(&[])).is_some(), "a parked withdrawal read during the replay is noted at once");
        assert!(hold.hold("j", 7, ask("srv", true), false, &nobody, &states(&[])).is_none());
        assert!(hold.hold("k", 8, withdrawn(&other, false), false, &nobody, &states(&[])).is_some(), "a live one too");
        assert_eq!(hold.fresh["srv"].held.len(), 2, "only the asks wait");
        hold.ring_ended("srv", "~join");
        let due = hold.due(&nobody, &states(&[]));
        assert_eq!(due.iter().map(|a| a.frame_ts).collect::<Vec<_>>(), [5, 7], "the asks in ring order");
        let mut stale = back(true);
        stale.hidden("srv");
        assert!(stale.hold("j", 9, withdrawn(&kp, true), false, &nobody, &states(&[])).is_some(), "noted where we answer no ask");
    }

    #[test]
    fn a_hidden_room_answers_nothing_and_starts_no_wait() {
        let nobody = |_: &str| Vec::new();
        let mut hold = JoinHold::default();
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &states(&[])).is_some(), "a server made on this socket");
        hold.went_away(&states(&[]));
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &states(&[])).is_none(), "held while away, its room not shown yet");
        hold.joined("srv", true);
        hold.ring_asked("srv", "~join");
        assert!(hold.hold("j", 5, ask("srv", true), false, &nobody, &states(&[])).is_none(), "the relay hides us there");
        assert!(!hold.holds_any(), "dropped, never held");
        hold.joined("srv", false);
        hold.lock_read("srv", None);
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &states(&[])).is_some(), "shown, with nobody else to ask");
        hold.ring_asked("srv", "~join");
        assert!(hold.hold("j", 5, ask("srv", true), false, &nobody, &states(&[])).is_none());
        assert!(hold.holds_any(), "the wait began when the room showed");
    }

    #[test]
    fn losing_the_room_drops_what_waits_and_makes_the_server_stale() {
        let nobody = |_: &str| Vec::new();
        let x_here = |_: &str| vec!["x".to_string()];
        let mut hold = JoinHold::default();
        hold.joined("srv", false);
        hold.ring_asked("srv", "~join");
        assert!(hold.hold("j", 5, ask("srv", true), false, &nobody, &states(&[])).is_none());
        assert!(hold.holds_any());
        hold.hidden("srv");
        assert!(!hold.holds_any(), "what waited is dropped");
        assert!(hold.hold("j", 5, ask("srv", false), false, &x_here, &states(&[])).is_none(), "a member the relay hides answers nothing");
        assert!(!hold.holds_any());
        hold.joined("srv", false);
        assert!(hold.hold("j", 5, ask("srv", false), false, &x_here, &states(&[])).is_none(), "shown again, it waits for a sync");
        assert!(hold.holds_any());
    }

    #[test]
    fn a_stale_member_waits_for_a_sync_from_someone_but_the_asker() {
        let x_here = |_: &str| vec!["x".to_string(), "j".to_string()];
        let mut hold = back(true);
        hold.ring_ended("srv", "~join");
        assert!(hold.hold("j", 5, ask("srv", false), false, &x_here, &states(&[])).is_none(), "x could tell us what we missed");
        assert!(hold.hold("j", 5, ask("srv", true), false, &x_here, &states(&[])).is_none());
        let asker_only = |_: &str| vec!["j".to_string()];
        assert!(hold.hold("j", 5, ask("srv", false), false, &asker_only, &states(&[])).is_some(), "nobody but the asker to ask");
        hold.synced(Some(("srv".into(), "j".into())));
        assert!(hold.due(&x_here, &states(&[])).is_empty(), "the asker's own sync vouches for nothing");
        hold.synced(Some(("srv".into(), "x".into())));
        assert_eq!(hold.due(&x_here, &states(&[])).len(), 2);
        assert!(hold.hold("k", 5, ask("srv", false), false, &x_here, &states(&[])).is_some(), "x synced: judged at once");
    }

    /// Back from away, a member judges an ask only once this connection read the relay's
    /// lock, and none while that lock is past every door it holds: the relay's grace after
    /// a lock move can still show it the room and the ring, and a member can hand it the
    /// newest door before the sync that brings the move. Such an ask waits for the move,
    /// never judged before it and never past the grace.
    #[test]
    fn a_member_back_judges_nothing_behind_the_relays_lock() {
        use crate::crdt::operations::{CrdtPayload, JoinSecret};
        let nobody = |_: &str| Vec::new();
        let (owner_kp, owner, _) = crate::crdt::testkeys::keys(1);
        let dev = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
        let server = "0123456789abcdef0123456789abcdef";
        let mut state = ServerState::new(server.into(), "S".into(), owner);
        let behind: ServerStates = HashMap::from([("srv".to_string(), state.clone())]);
        let (kp, _, pk) = crate::crdt::testkeys::keys(1);
        state.set_signer(kp, pk);
        let lock = crate::node::join_lock::mint_owner_base(server, 1, &owner_kp, None, &dev).unwrap();
        let op = state.create_op(CrdtPayload::JoinLock {
            link: lock.link.clone(),
            door: Some(JoinSecret(hex::encode(lock.door.as_slice()))),
            grants: Default::default(),
        });
        let _ = state.apply_op(&op);
        assert!(state.join_lock.holds_door(&lock.link.door));
        let held: ServerStates = HashMap::from([("srv".to_string(), state)]);

        let mut hold = JoinHold::default();
        hold.went_away(&held);
        hold.joined("srv", false);
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &held).is_none(), "no read of the lock yet");
        assert!(hold.due(&nobody, &held).is_empty() && hold.holds_any(), "it waits for the read");
        hold.lock_read("srv", Some(&lock.link.door));
        assert!(hold.due(&nobody, &behind).is_empty(), "the lock moved past every door our state holds");
        assert!(hold.hold("k", 6, ask("srv", true), false, &nobody, &behind).is_none(), "nothing new is judged");
        hold.age("srv", HOLD_WAIT);
        assert!(hold.due(&nobody, &behind).is_empty(), "the ordinary wait forces nothing past the lock");
        assert_eq!(hold.fresh["srv"].held.len(), 2, "both wait for the move");
        let due = hold.due(&nobody, &held);
        assert_eq!(due.iter().map(|a| a.from.as_str()).collect::<Vec<_>>(), ["j", "k"], "the sync brought the door: judged in order");
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &held).is_some(), "our door is the newest");

        hold.went_away(&held);
        hold.joined("srv", false);
        hold.lock_read("srv", Some(&lock.link.door));
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &behind).is_none());
        hold.age("srv", DOOR_WAIT);
        assert!(hold.due(&nobody, &behind).is_empty() && !hold.holds_any(), "past the grace, dropped unjudged");
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &behind).is_none() && !hold.holds_any());
        hold.went_away(&held);
        hold.joined("srv", false);
        assert!(hold.hold("j", 5, ask("srv", false), false, &nobody, &held).is_none(), "every connection reads it again");

        let mut hold = back(false);
        assert!(hold.hold("j", 5, ask("srv", true), true, &nobody, &held).is_none());
        hold.ring_ended("srv", "~join");
        let due = hold.due(&nobody, &held);
        assert!(due.len() == 1 && due[0].old_link, "a held ask keeps what opened its box");
    }

    #[test]
    fn nothing_waits_past_the_hold() {
        let x_here = |_: &str| vec!["x".to_string()];
        let mut hold = back(true);
        assert!(hold.hold("j", 5, ask("srv", true), false, &x_here, &states(&[])).is_none());
        assert!(hold.due(&x_here, &states(&[])).is_empty());
        assert!(hold.hold("k", 5, ask("srv", false), false, &x_here, &states(&[])).is_none());
        hold.age("srv", HOLD_WAIT);
        let due = hold.due(&x_here, &states(&[]));
        assert_eq!(due.iter().map(|a| a.from.as_str()).collect::<Vec<_>>(), ["k"], "a live ask: no sync came (HOL-SEC-121)");
        assert!(hold.hold("k", 6, ask("srv", false), false, &x_here, &states(&[])).is_some());
        assert!(hold.hold("j", 6, ask("srv", true), false, &x_here, &states(&[])).is_none(), "a parked ask waits on for the ring");
        hold.age("srv", RING_WAIT - HOLD_WAIT);
        assert_eq!(hold.due(&x_here, &states(&[])).len(), 2, "the ring's end never came");
        assert!(hold.hold("j", 5, ask("srv", true), false, &x_here, &states(&[])).is_some());
    }

    #[test]
    fn held_asks_are_bounded_and_die_with_the_socket() {
        let x_here = |_: &str| vec!["x".to_string()];
        let mut hold = back(true);
        for _ in 0..MAX_HELD + 5 {
            assert!(hold.hold("j", 5, ask("srv", true), false, &x_here, &states(&[])).is_none());
        }
        assert_eq!(hold.fresh["srv"].held.len(), MAX_HELD);
        hold.went_away(&states(&[]));
        assert!(!hold.holds_any());
        hold.joined("srv", false);
        assert!(hold.hold("j", 5, ask("srv", true), false, &x_here, &states(&[])).is_none());
        assert_eq!(hold.fresh["srv"].held.len(), 1, "a new socket starts over");
    }

    #[test]
    fn only_a_members_answer_to_an_ask_of_this_connection_counts() {
        let states = states(&["x"]);
        let mut hold = JoinHold::default();
        hold.went_away(&HashMap::new());
        hold.joined("srv", false);
        let mark = hold.sync_mark(&answer(hold.ask()), "x", &states);
        hold.synced(mark);
        assert!(hold.caught_up("srv", &["x".into()]), "a server made on this socket caught up");
        assert!(!hold.synced.contains_key("srv"), "but vouches for no held ask");
        hold.went_away(&states);
        assert!(!hold.caught_up("srv", &[]), "a new socket has not shown us the room");
        hold.joined("srv", false);
        assert!(hold.caught_up("srv", &[]), "nobody else is there to ask");
        assert!(!hold.caught_up("srv", &["x".into()]), "x is, and has not answered");
        hold.synced(Some(("srv".into(), "x".into())));
        assert!(hold.caught_up("srv", &["x".into()]));
        hold.hidden("srv");
        hold.joined("srv", false);
        assert!(!hold.caught_up("srv", &["x".into()]), "a hide means a move our answer may predate");
        hold.went_away(&states);
        let now = hold.ask();
        assert_eq!(hold.sync_mark(&answer(now), "x", &states), Some(("srv".into(), "x".into())));
        assert_eq!(hold.sync_mark(&answer(now), "stranger", &states), None, "not a member");
        let before = now;
        hold.went_away(&states);
        assert!(hold.ask() > before, "every connection asks with a new nonce");
        assert_eq!(hold.sync_mark(&answer(before), "x", &states), None, "an answer to an earlier ask");
        let unasked = HavenMessage::SyncResponse { server_id: "srv".into(), ops_json: "[]".into(), nonce: None, page: None, digest: None, x: None };
        assert_eq!(hold.sync_mark(&unasked, "x", &states), None, "an answer to no ask");
        let ask = HavenMessage::SyncRequest { server_id: "srv".into(), state_vector_json: "{}".into(), mls_epoch: None, nonce: None, full: None, digest: None, x: None };
        assert_eq!(hold.sync_mark(&ask, "x", &states), None, "an ask proves nothing");
    }

    /// A digest answer counts only once it ends the ask: one that splits ranges or sends us
    /// to the vector may still owe the removal we missed.
    #[test]
    fn only_the_final_digest_answer_counts() {
        use crate::crdt::digest::{DigestReply, Range};
        let states = states(&["x"]);
        let mut hold = JoinHold::default();
        hold.went_away(&states);
        let with = |groups: Vec<Vec<Range>>, vector: bool| HavenMessage::SyncResponse {
            server_id: "srv".into(), ops_json: "[]".into(), nonce: Some(hold.ask()), page: None,
            digest: Some(DigestReply { ask: 1, round: 0, groups, vector, rd: Vec::new() }), x: None,
        };
        let split = vec![vec![Range(1, 2, 1, "a".into()), Range(3, 4, 1, "b".into())]];
        assert_eq!(hold.sync_mark(&with(split, false), "x", &states), None, "a split answer counted");
        assert_eq!(hold.sync_mark(&with(Vec::new(), true), "x", &states), None, "a send-the-vector answer counted");
        assert_eq!(hold.sync_mark(&with(Vec::new(), false), "x", &states), Some(("srv".into(), "x".into())));
    }

    /// An answer that served nothing because it wants our roster or base is no sync.
    #[test]
    fn a_refusal_for_our_roster_is_no_final_answer() {
        let states = states(&["x"]);
        let mut hold = JoinHold::default();
        hold.went_away(&states);
        let refused = |x: super::super::sync_ext::ReplyExt| HavenMessage::SyncResponse {
            server_id: "srv".into(), ops_json: "[]".into(), nonce: Some(hold.ask()), page: None, digest: None, x: x.boxed(),
        };
        let needed = super::super::sync_ext::ReplyExt { roster_needed: true, ..Default::default() };
        let unknown = super::super::sync_ext::ReplyExt { base_unknown: true, ..Default::default() };
        assert_eq!(hold.sync_mark(&refused(needed), "x", &states), None, "a roster_needed refusal counted as caught up");
        assert_eq!(hold.sync_mark(&refused(unknown), "x", &states), None, "a base_unknown refusal counted as caught up");
        assert!(hold.sync_mark(&refused(Default::default()), "x", &states).is_some());
    }

    /// REVIEW2 (HOL-SEC-271): the hold's per-server cap must never cost a withdrawal. A
    /// ring at its 200 frames (J's ask, a stranger's boxes, J's withdrawal) plus a live box
    /// the stranger marks `parked`: J's withdrawal still comes straight out, before J's ask
    /// leaves the hold, and the stranger's withdrawals take no ask's place.
    #[test]
    fn rev2_a_full_hold_drops_the_withdrawal_and_keeps_the_ask_it_spends() {
        use crate::identity::native_identity::NativeKeypair;
        let nobody = |_: &str| Vec::new();
        let mut hold = back(false);
        let key = super::super::sealed_box::key_to_text(&[9; 32]);
        let j = NativeKeypair::from_secret_bytes(&[60; 32]);
        let stranger = NativeKeypair::from_secret_bytes(&[64; 32]);
        let withdrawn = |kp: &NativeKeypair, parked: bool| HavenMessage::ServerJoinWithdrawn {
            server_id: "srv".into(),
            joiner_master: kp.peer_id(),
            withdrawal: Box::new(crate::crdt::operations::JoinWithdrawal::sign("srv", 1, &key, kp).unwrap()),
            parked,
        };
        let mut asked = ask("srv", true);
        if let HavenMessage::ServerJoinRequest { device_list, .. } = &mut asked {
            *device_list = Some(crate::identity::roster::Roster::new(&j.peer_id()));
        }
        // Ring replay, oldest first: J's ask, the stranger's boxes (withdrawals, then asks).
        assert!(hold.hold("j", 1, asked, false, &nobody, &states(&[])).is_none());
        for i in 0..(MAX_HELD - 2) {
            assert!(hold.hold("x", 2 + i as i64, withdrawn(&stranger, true), false, &nobody, &states(&[])).is_some());
        }
        for i in 0..(MAX_HELD - 1) {
            assert!(hold.hold("x", 300 + i as i64, ask("srv", true), false, &nobody, &states(&[])).is_none());
        }
        assert_eq!(hold.fresh["srv"].held.len(), MAX_HELD, "J's ask and the stranger's asks fill the hold");
        // One live box from the stranger, marked parked (its own field), mid-replay.
        assert!(hold.hold("x", 800, withdrawn(&stranger, true), false, &nobody, &states(&[])).is_some());
        // J's withdrawal, last of the ring.
        let withdrawal_out = hold.hold("j", 900, withdrawn(&j, true), false, &nobody, &states(&[]));
        assert!(
            matches!(&withdrawal_out, Some(HavenMessage::ServerJoinWithdrawn { joiner_master, .. }) if *joiner_master == j.peer_id()),
            "J's withdrawal comes straight out, however full the hold",
        );
        hold.ring_ended("srv", "~join");
        let due = hold.due(&nobody, &states(&[]));
        let ask_due = due.iter().any(|a| a.from == "j" && matches!(&a.msg, HavenMessage::ServerJoinRequest { .. }));
        assert!(ask_due, "precondition: J's ask comes out of the hold, after its withdrawal");
        assert!(!due.iter().any(|a| matches!(&a.msg, HavenMessage::ServerJoinWithdrawn { .. })), "no withdrawal was held");
    }

    /// REVIEW2 (HOL-SEC-271): a ring replay that outlasts HOLD_WAIT must not release a
    /// parked ask before the ring's end, ahead of its withdrawal (newer in the ring).
    #[test]
    fn rev2_a_slow_ring_replay_releases_a_parked_ask_before_its_withdrawal() {
        use crate::identity::native_identity::NativeKeypair;
        let nobody = |_: &str| Vec::new();
        let mut hold = back(false);
        let j = NativeKeypair::from_secret_bytes(&[60; 32]);
        let mut asked = ask("srv", true);
        if let HavenMessage::ServerJoinRequest { device_list, .. } = &mut asked {
            *device_list = Some(crate::identity::roster::Roster::new(&j.peer_id()));
        }
        assert!(hold.hold("j", 1, asked, false, &nobody, &states(&[])).is_none());
        hold.age("srv", HOLD_WAIT);
        // The ring has not ended: J's withdrawal is still on the wire.
        let due = hold.due(&nobody, &states(&[]));
        assert!(due.is_empty(), "a parked ask was released before the ring's end, ahead of the withdrawal still in it");
        assert!(hold.hold("j", 2, ask("srv", true), false, &nobody, &states(&[])).is_none(), "a new parked ask waits too");
    }
}
