//! Moving a member to another voice room (#109). A move is a REQUEST to the one device
//! that sits there: its own node judges it here and its own app does an ordinary leave and
//! join, so no message of someone else's ever changes a seat. A refusal is never answered,
//! since the reason could tell the mover what is hidden from it.

use std::collections::{HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use tokio::sync::mpsc;

use super::call_book::CallBook;
use super::types::*;
use super::voice_handler::voice_join_refusal;
use super::ws_client::WsCommand;
use crate::crdt::server_state::ServerState;

type Participants = HashMap<String, HashSet<String>>;

const MINUTE: Duration = Duration::from_secs(60);
/// Moves a minute that reach the app, per server and per mover.
const MOVES_PER_SERVER: usize = 5;
const MOVES_PER_MOVER: usize = 2;
/// How long "Go back" refuses the mover it answered.
const REFUSED_FOR: Duration = Duration::from_secs(600);
/// How old a move may be by its seal. A relay may let a live frame go for 300 s, long after
/// the mover read that it did not work. Not shorter: the clocks of two people differ.
const MOVE_STALE_MS: i64 = 60_000;
/// How long a move the app never carried out keeps the next one waiting.
const PENDING_TTL: Duration = Duration::from_secs(15);

/// What this device remembers of the moves asked of it.
#[derive(Default)]
pub(crate) struct MoveBook {
    /// When our current seat began, by our own clock.
    seat_began_ms: Option<i64>,
    /// A move the app was asked to carry out and has not yet.
    pending: Option<Instant>,
    /// The (server, mover) of each move the app was asked for within a minute.
    passed: VecDeque<(Instant, String, String)>,
    /// Movers the person went back on, and since when.
    refused: HashMap<String, Instant>,
}

impl MoveBook {
    /// We took a seat: what was sealed for the one before is over.
    pub(crate) fn on_seated(&mut self, now_ms: i64) {
        self.seat_began_ms = Some(now_ms);
        self.pending = None;
    }

    /// The person went back: `mover` (a master) moves this device no more for a while.
    pub(crate) fn refuse(&mut self, mover: &str, now: Instant) {
        self.refused.retain(|_, since| now.duration_since(*since) < REFUSED_FOR);
        self.refused.insert(mover.to_string(), now);
    }

    fn over_limit(&self, server_id: &str, mover: &str, now: Instant) -> Option<&'static str> {
        if self.pending.is_some_and(|since| now.duration_since(since) < PENDING_TTL) {
            return Some("another move is under way");
        }
        if self.refused.get(mover).is_some_and(|since| now.duration_since(*since) < REFUSED_FOR) {
            return Some("the person went back on this mover");
        }
        let recent = |f: &dyn Fn(&(Instant, String, String)) -> bool| {
            self.passed.iter().filter(|p| now.duration_since(p.0) < MINUTE && f(p)).count()
        };
        if recent(&|p| p.1 == server_id) >= MOVES_PER_SERVER {
            Some("too many moves in this server")
        } else if recent(&|p| p.2 == mover) >= MOVES_PER_MOVER {
            Some("too many moves by this person")
        } else {
            None
        }
    }

    fn note_passed(&mut self, server_id: &str, mover: &str, now: Instant) {
        self.passed.retain(|p| now.duration_since(p.0) < MINUTE);
        self.passed.push_back((now, server_id.to_string(), mover.to_string()));
        self.pending = Some(now);
    }
}

/// Why `mover` (a master) may not send `target` from `from` to `to`, by `state`'s fold as it
/// stands: a recovery hold keeps people seated and grants no one power over them.
fn pair_refusal(state: &ServerState, mover: &str, target: &str, from: &str, to: &str) -> Option<&'static str> {
    if from == to {
        Some("the same room")
    } else if !state.can_move(mover, target) {
        Some("may not move this member")
    } else if !state.can_see_channel(mover, from) || !state.can_see_channel(mover, to) {
        Some("the mover cannot see both rooms")
    } else {
        None
    }
}

/// What the judge reads.
pub(crate) struct Here<'a> {
    pub(crate) server_states: &'a HashMap<String, ServerState>,
    pub(crate) participants: &'a Participants,
    pub(crate) call_book: &'a CallBook,
    pub(crate) local_master: &'a str,
    pub(crate) device_peer_id: &'a str,
}

/// A `VoiceMove` as it arrived from the device `sender` at `now_ms`, sealed at `sealed_ms`.
pub(crate) struct Ask<'a> {
    pub(crate) server_id: &'a str,
    pub(crate) from: &'a str,
    pub(crate) to: &'a str,
    pub(crate) sender: &'a str,
    pub(crate) sealed_ms: i64,
    pub(crate) now_ms: i64,
}

/// Why this device does not take the move `ask`, or `None`: the ONE judge of a move, on the
/// device it would move. What only the database knows is asked after it ([`hear`]).
pub(crate) fn refusal(book: &MoveBook, here: &Here<'_>, ask: &Ask<'_>, now: Instant) -> Option<&'static str> {
    if super::resolver::is_revoked(ask.sender) || super::resolver::is_bare_master(ask.sender) {
        return Some("a device its roster does not count");
    }
    if super::conference::is_conference_sid(ask.server_id) {
        return Some("a meeting has no other room");
    }
    let Some(state) = here.server_states.get(ask.server_id) else { return Some("a server we do not hold") };
    // Our one seat, whatever server it is in: with a second one nobody's word is acted on.
    let seats: Vec<&String> = here
        .participants
        .iter()
        .filter(|(_, p)| p.contains(here.device_peer_id) || p.contains(here.local_master))
        .map(|(key, _)| key)
        .collect();
    if seats != [&format!("{}:{}", ask.server_id, ask.from)] {
        return Some("we do not sit in that room");
    }
    if here.call_book.own().is_some_and(|p| p.kind == "call") {
        return Some("we are in a call");
    }
    let mover = super::resolver::resolve(ask.sender);
    if let Some(why) = pair_refusal(state, &mover, here.local_master, ask.from, ask.to) {
        return Some(why);
    }
    if let Some(why) = voice_join_refusal(Some(state), here.device_peer_id, ask.to) {
        return Some(why);
    }
    if super::blocklist::is_blocked(ask.sender) {
        return Some("the mover is blocked");
    }
    // A frame held back and let go once we came back to the same room is about a seat we left.
    if book.seat_began_ms.is_none_or(|began| ask.sealed_ms <= began) {
        return Some("sent before we sat down");
    }
    if ask.now_ms.saturating_sub(ask.sealed_ms) > MOVE_STALE_MS {
        return Some("sent too long ago");
    }
    book.over_limit(ask.server_id, &mover, now)
}

/// Judges a `VoiceMove` and hands one that stands to the app. In a frame of its own, off
/// the event loop's.
pub(crate) fn hear<'a>(
    book: &'a mut MoveBook,
    here: Here<'a>,
    ask: Ask<'a>,
    event_tx: &'a mpsc::Sender<NetworkEvent>,
    db_path: &'a str,
    db_passphrase: &'a str,
) -> super::swarm::BoxedStep<'a> {
    Box::pin(async move {
        let now = Instant::now();
        let mut refused = refusal(book, &here, &ask, now);
        if refused.is_none() && hidden_here(&here, &ask, db_path, db_passphrase).await {
            refused = Some("a room this device hides");
        }
        if let Some(why) = refused {
            hollow_log!("[HOLLOW-SECURITY] Dropped a voice move from {}: {why}", ask.sender);
            return;
        }
        let by = super::resolver::resolve(ask.sender);
        hollow_log!("[HOLLOW-VC] {by} moves us from {} to {} in {}", ask.from, ask.to, ask.server_id);
        book.note_passed(ask.server_id, &by, now);
        let _ = event_tx
            .send(NetworkEvent::VoiceMoveAsked { server_id: ask.server_id.into(), from: ask.from.into(), to: ask.to.into(), by })
            .await;
    })
}

/// Whether this device keeps the target room off its screen (18+ server, NSFW room). A
/// switch that cannot be read hides.
async fn hidden_here(here: &Here<'_>, ask: &Ask<'_>, db_path: &str, db_passphrase: &str) -> bool {
    let Some(state) = here.server_states.get(ask.server_id) else { return true };
    let (server, room) = (state.is_nsfw(), state.is_channel_nsfw(ask.to));
    let (path, pass, sid) = (db_path.to_owned(), db_passphrase.to_owned(), ask.server_id.to_owned());
    let platform = super::age_gate::Platform::current();
    tokio::task::spawn_blocking(move || super::age_gate::room_hidden_at(&path, &pass, platform, &sid, server, room)).await.unwrap_or(true)
}

/// Why asking `device` to go from `from` to `to` cannot work, as far as we can know it: the
/// button, the drop target and the send ask this one question. Another device of our own
/// identity switches by itself.
pub(crate) fn offer_refusal(state: &ServerState, us: &str, device: &str, from: &str, to: &str) -> Option<&'static str> {
    pair_refusal(state, us, &super::resolver::resolve(device), from, to).or_else(|| voice_join_refusal(Some(state), device, to))
}

/// Asks `device`, seated in `from`, to go to `to`. A move means nothing once late, so a
/// device without a session loses it.
#[allow(clippy::too_many_arguments)]
pub(crate) fn send(
    ws_cmd_tx: &mpsc::UnboundedSender<WsCommand>,
    server_states: &HashMap<String, ServerState>,
    participants: &Participants,
    local_master: &str,
    server_id: String,
    from: String,
    to: String,
    device: &str,
) {
    let why = match server_states.get(&server_id) {
        None => Some("a server we do not hold"),
        Some(_) if !participants.get(&format!("{server_id}:{from}")).is_some_and(|p| p.contains(device)) => Some("that device does not sit there"),
        Some(state) => offer_refusal(state, local_master, device, &from, &to),
    };
    if let Some(why) = why {
        hollow_log!("[HOLLOW-VC] Not asking {device} to change rooms: {why}");
        return;
    }
    let room = server_id.clone();
    super::olm_lane::carry(ws_cmd_tx, device, Some(&room), &HavenMessage::VoiceMove { server_id, from, to }, super::olm_lane::NoSession::Drop);
}

/// Our seats other than `cid` of `room`: a join takes them away first, whatever the app
/// believed, so one device never sits in two rooms.
pub(crate) fn other_seats(participants: &Participants, local_master: &str, device_peer_id: &str, room: &str, cid: &str) -> Vec<(String, String)> {
    let taking = format!("{room}:{cid}");
    participants
        .iter()
        .filter(|(key, p)| **key != taking && (p.contains(device_peer_id) || p.contains(local_master)))
        .filter_map(|(key, _)| super::voice_seats::split_seat(key))
        .map(|(r, c)| (r.to_string(), c.to_string()))
        .collect()
}

#[cfg(test)]
#[path = "voice_move_tests.rs"]
mod tests;
