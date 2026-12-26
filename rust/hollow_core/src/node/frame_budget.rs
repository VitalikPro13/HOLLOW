//! Per-peer frame budgets. Every node takes a sender device's frames through a bucket
//! per [`Route`]. A broadcast past it waits (`frame_hold`) and leaves at the same rate; what
//! is dropped all the same is asked for again from that sender once its buckets have
//! refilled. Our own catch-up bulk to one device goes paced against the same numbers, so a
//! well-behaved sender stays inside the receiver's bucket.

use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use super::drop_repair::{Lost, person};
use super::frame_hold::{FrameHold, PeerFrame};
use super::types::{HavenMessage, MessageEnvelope};
use super::ws_client::WsEvent;

/// Frames one sender device may put in at once, and per second after: the same on
/// both ends.
const BURST: u32 = 100;
const REFILL_PER_SEC: u32 = 20;
/// Between two tokens, a little long so the refill is never rounded down to none.
const TOKEN_EVERY: Duration = Duration::from_millis(1_000 / REFILL_PER_SEC as u64 + 1);
/// A sender is repaired at most this often, however long it floods.
const REPAIR_COOLDOWN: Duration = Duration::from_secs(30);
/// Senders waiting for a repair; past it one of the identity with the most is forgotten.
const MAX_PENDING_REPAIRS: usize = 1024;
/// A device back from away gets our DM copies only once its bucket has refilled
/// (BURST / REFILL_PER_SEC = 5 s) from the relay replaying those same copies.
const HOLD: Duration = Duration::from_secs(6);
/// Our bulk to one device: a fifth of its bucket at once, then half its refill, which
/// leaves room for its live traffic and the answers to its asks.
const PACE_BURST: f64 = (BURST / 5) as f64;
const PACE_PER_SEC: f64 = (REFILL_PER_SEC / 2) as f64;
/// Bytes of answers waiting for their turn, over every device: a room that asks at once
/// never has us keep a page for each of its members.
const MAX_ANSWER_BYTES: usize = if cfg!(any(target_os = "android", target_os = "ios")) { 16 << 20 } else { 64 << 20 };
/// Bytes of answers handed to the relay client and not written yet: our posts, DMs and
/// call signals queue behind them, so on a slow line this is what a crowd of askers can
/// delay them by.
const MAX_ANSWERS_UNWRITTEN: usize = 1 << 20;

/// Which of a sender's two buckets a frame takes from. A room or topic broadcast (a
/// ring replay of a busy channel among them) never empties the bucket that frames
/// addressed to us ride, where a sender's roster, profile answer and Welcome come.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) enum Route {
    Direct,
    Broadcast,
}

/// What the bucket did with one frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Admission {
    Admitted,
    /// `first`: the first drop since the sender's last repair.
    Dropped { first: bool },
}

/// Senders whose buckets refill nothing, in every node of this process.
#[cfg(test)]
static PAUSED: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// TEST-ONLY: stop or restart the refill of `sender`'s buckets, so a node takes exactly
/// what a bucket holds, however slowly the machine runs it.
#[cfg(test)]
pub(crate) fn pause_refill(sender: &str, paused: bool) {
    let mut held = PAUSED.lock().unwrap_or_else(|e| e.into_inner());
    held.retain(|s| s != sender);
    if paused {
        held.push(sender.to_string());
    }
}

fn refill_paused(sender: &str) -> bool {
    #[cfg(test)]
    {
        PAUSED.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|s| s == sender)
    }
    #[cfg(not(test))]
    {
        let _ = sender;
        false
    }
}

struct Bucket {
    tokens: u32,
    last: Instant,
}

impl Bucket {
    fn whole_refill(&self, sender: &str, now: Instant) -> u32 {
        if refill_paused(sender) {
            return 0;
        }
        (now.saturating_duration_since(self.last).as_secs_f64() * f64::from(REFILL_PER_SEC)) as u32
    }

    fn refill(&mut self, sender: &str, now: Instant) {
        let refill = self.whole_refill(sender, now);
        if refill > 0 {
            self.tokens = self.tokens.saturating_add(refill).min(BURST);
            // The part of a token gained so far is kept, or a queue looked at often would
            // leave slower than the rate.
            self.last = if self.tokens == BURST { now } else { self.last + Duration::from_millis(1_000 / u64::from(REFILL_PER_SEC)) * refill };
        }
    }
}

/// The inbound token buckets per sender device and route, and the senders they dropped
/// frames from.
#[derive(Default)]
pub(crate) struct Limiter {
    buckets: HashMap<(String, Route), Bucket>,
    /// Sender -> what it lost since its last repair.
    dropped: HashMap<String, Lost>,
    chance: std::hash::RandomState,
    repaired_at: HashMap<String, Instant>,
    hold: FrameHold,
    /// The event handed out last had waited in `hold`.
    waited: bool,
    #[cfg(test)]
    dropped_total: HashMap<String, u64>,
}

impl Limiter {
    /// The bucket of `from` on `route`, refilled to `now`.
    fn bucket(&mut self, from: &str, route: Route, now: Instant) -> &mut Bucket {
        let bucket = self.buckets.entry((from.to_string(), route)).or_insert(Bucket { tokens: BURST, last: now });
        bucket.refill(from, now);
        bucket
    }

    /// Take one frame from `from` on `route`, or drop it and remember that it was dropped.
    pub(crate) fn admit(&mut self, from: &str, route: Route, now: Instant) -> Admission {
        let bucket = self.bucket(from, route, now);
        if bucket.tokens > 0 {
            bucket.tokens -= 1;
            return Admission::Admitted;
        }
        Admission::Dropped { first: self.lose(from) }
    }

    /// Remember a dropped frame of `from`; whether it is the first since its last repair.
    fn lose(&mut self, from: &str) -> bool {
        #[cfg(test)]
        {
            *self.dropped_total.entry(from.to_string()).or_default() += 1;
        }
        if let Some(lost) = self.dropped.get_mut(from) {
            lost.frames = lost.frames.saturating_add(1);
            return false;
        }
        self.dropped.insert(from.to_string(), Lost { person: person(from), frames: 1, ..Lost::default() });
        if self.dropped.len() > MAX_PENDING_REPAIRS
            && let Some(gone) = super::drop_repair::heaviest(self.dropped.iter().map(|(p, l)| (p, l.person.as_str())), &self.chance).cloned()
        {
            self.dropped.remove(&gone);
        }
        true
    }

    /// `frame` when it may be handled now. A broadcast past the bucket, or behind one that
    /// waits, waits for [`Self::next_event`]; a direct one never does, so a burst delays no
    /// call, key exchange or answer.
    pub(crate) fn take(&mut self, frame: PeerFrame, now: Instant) -> Option<PeerFrame> {
        if frame.direct {
            return match self.admit(&frame.from, Route::Direct, now) {
                Admission::Admitted => Some(frame),
                Admission::Dropped { first } => {
                    self.note_lost(&frame, first);
                    None
                }
            };
        }
        if !self.hold.has(&frame.from) {
            let bucket = self.bucket(&frame.from, Route::Broadcast, now);
            if bucket.tokens > 0 {
                bucket.tokens -= 1;
                return Some(frame);
            }
        }
        let whose = person(&frame.from);
        for lost in self.hold.push(frame, &whose) {
            let first = self.lose(&lost.from);
            self.note_lost(&lost, first);
        }
        None
    }

    /// What `frame`, just dropped, may have carried: its room, its topic, when it says it
    /// was sealed.
    fn note_lost(&mut self, frame: &PeerFrame, first: bool) {
        if let Some(lost) = self.dropped.get_mut(&frame.from) {
            lost.note(&frame.room, frame.topic.as_deref(), frame.direct, super::frame_auth::claimed_ts(&frame.data));
        }
        if first {
            hollow_log!("[HOLLOW-SECURITY] Rate limited WS peer {}: dropping its frames past the bucket", frame.from);
        }
    }

    /// The waiting frame whose turn it is, or when to look again (`None` = nothing waits).
    fn next_waiting(&mut self, now: Instant) -> Result<PeerFrame, Option<Instant>> {
        let Some(device) = self.hold.front().map(str::to_string) else { return Err(None) };
        let bucket = self.bucket(&device, Route::Broadcast, now);
        if bucket.tokens == 0 {
            let at = bucket.last + TOKEN_EVERY;
            return Err(Some(if at > now { at } else { now + TOKEN_EVERY }));
        }
        bucket.tokens -= 1;
        self.hold.pop(&device).ok_or(None)
    }

    /// The relay's next event, or a frame that waited and whose turn it is. Never two of
    /// those in a row while the relay has brought something, whoever flooded.
    /// Safe to drop while it waits: nothing is taken before it is returned.
    pub(crate) async fn next_event(&mut self, rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsEvent>) -> Option<WsEvent> {
        if std::mem::take(&mut self.waited)
            && let Ok(event) = rx.try_recv()
        {
            return Some(event);
        }
        loop {
            match self.next_waiting(Instant::now()) {
                Ok(PeerFrame { room, from, topic, data, .. }) => {
                    self.waited = true;
                    return Some(WsEvent::Message { room, from, topic, data });
                }
                Err(None) => return rx.recv().await,
                Err(Some(at)) => tokio::select! {
                    event = rx.recv() => return event,
                    _ = tokio::time::sleep_until(at.into()) => {}
                },
            }
        }
    }

    /// Whether the event being handled waited here: it paid its token on leaving, and a
    /// voice or typing signal in it is over.
    pub(crate) fn waited(&self) -> bool {
        self.waited
    }

    /// The broadcasts waiting for their turn.
    pub(crate) fn hold(&self) -> &FrameHold {
        &self.hold
    }

    /// The event being handled came past [`Self::next_event`].
    pub(crate) fn not_waited(&mut self) {
        self.waited = false;
    }

    /// Senders to ask again now, with what each lost: one entry per sender
    /// however much it sent, only once both its buckets are full again and none of its
    /// frames waits (it stopped flooding), and never within [`REPAIR_COOLDOWN`] of its last
    /// repair.
    pub(crate) fn due_repairs(&mut self, now: Instant) -> Vec<(String, Lost)> {
        let due: Vec<String> = self
            .dropped
            .keys()
            .filter(|peer| {
                let refilled = [Route::Direct, Route::Broadcast].iter().all(|route| {
                    self.buckets
                        .get(&((*peer).clone(), *route))
                        .is_none_or(|b| b.tokens.saturating_add(b.whole_refill(peer, now)) >= BURST)
                });
                let cooled = self
                    .repaired_at
                    .get(*peer)
                    .is_none_or(|at| now.saturating_duration_since(*at) >= REPAIR_COOLDOWN);
                refilled && cooled && !self.hold.has(peer)
            })
            .cloned()
            .collect();
        due.into_iter()
            .filter_map(|peer| {
                let lost = self.dropped.remove(&peer)?;
                self.repaired_at.insert(peer.clone(), now);
                Some((peer, lost))
            })
            .collect()
    }

    /// Whether `peer` has sent us a frame within the idle window [`Self::forget_idle`] keeps.
    pub(crate) fn knows(&self, peer: &str) -> bool {
        [Route::Direct, Route::Broadcast].iter().any(|r| self.buckets.contains_key(&(peer.to_string(), *r)))
    }

    /// TEST-ONLY: every frame dropped so far, per sender.
    #[cfg(test)]
    pub(crate) fn dropped_totals(&self) -> HashMap<String, u64> {
        self.dropped_total.clone()
    }

    /// Forget senders silent for `idle`.
    pub(crate) fn forget_idle(&mut self, idle: Duration, now: Instant) {
        self.buckets.retain(|_, b| now.saturating_duration_since(b.last) < idle);
        let buckets = &self.buckets;
        self.dropped
            .retain(|peer, _| [Route::Direct, Route::Broadcast].iter().any(|r| buckets.contains_key(&(peer.clone(), *r))));
        self.repaired_at.retain(|_, at| now.saturating_duration_since(*at) < idle.max(REPAIR_COOLDOWN));
    }
}

/// A DM copy the fan-out queued for a device after handing it to the relay: the relay
/// replays it on the device's return, and the device's DM sync re-serves its row.
fn is_dm_copy(json: &str) -> bool {
    matches!(
        serde_json::from_str::<MessageEnvelope>(json),
        Ok(MessageEnvelope::DirectMessage { .. }
            | MessageEnvelope::EditMessage { .. }
            | MessageEnvelope::DeleteMessage { .. }
            | MessageEnvelope::AddReaction { .. }
            | MessageEnvelope::RemoveReaction { .. }
            | MessageEnvelope::LinkPreviewSet { .. })
    )
}

/// Drop our parked profile asks to each device `stale` names (one we still cannot place,
/// with no Olm session, silent past the limiter's idle window): the drop repair parks
/// one per unplaced flooder, and nothing else would ever empty those queues.
pub(crate) fn forget_stale_profile_asks(pending: &mut HashMap<String, Vec<String>>, stale: impl Fn(&str) -> bool) {
    let is_profile_ask = |json: &String| {
        matches!(
            serde_json::from_str::<MessageEnvelope>(json),
            Ok(MessageEnvelope::Carried { msg, .. }) if matches!(*msg, HavenMessage::ProfileRequest)
        )
    };
    pending.retain(|device, queue| {
        if stale(device) {
            queue.retain(|json| !is_profile_ask(json));
        }
        !queue.is_empty()
    });
}

/// One frame of our bulk to a device, in the order it was paced.
#[derive(Debug, Clone, PartialEq)]
pub(crate) enum Paced {
    /// An Olm envelope that waits for the device's next return when it cannot go.
    Kept(String),
    /// An Olm envelope answering the device's own ask: lost when it cannot go, since
    /// the device asks again when it is back.
    Answer(String),
    /// A frame the lane rule lets the relay read: lost when we share no room with the
    /// device, the way a direct send to it is.
    Plain(Vec<u8>),
}

impl Paced {
    /// `msg` inside the device's Olm session, as the Olm lane carries it.
    pub(crate) fn carried(msg: &HavenMessage) -> Option<Self> {
        super::olm_lane::carried_json(msg).map(Self::Kept)
    }

    pub(crate) fn answer(envelope: &MessageEnvelope) -> Option<Self> {
        serde_json::to_string(envelope).ok().map(Self::Answer)
    }

    pub(crate) fn plain(msg: &HavenMessage) -> Option<Self> {
        serde_json::to_vec(msg).ok().map(Self::Plain)
    }

    fn needs_session(&self) -> bool {
        !matches!(self, Self::Plain(_))
    }
}

struct Lane {
    items: VecDeque<Paced>,
    /// Answers to its asks: they go after everything else of the lane.
    answers: VecDeque<String>,
    tokens: f64,
    last: Instant,
}

/// Bytes of one answer on its way to the socket, given back once it is written or dropped.
#[derive(Debug)]
pub struct AnswerShare {
    bytes: usize,
    unwritten: Arc<AtomicUsize>,
}

impl AnswerShare {
    fn new(bytes: usize, unwritten: &Arc<AtomicUsize>) -> Self {
        unwritten.fetch_add(bytes, Ordering::Relaxed);
        Self { bytes, unwritten: unwritten.clone() }
    }
}

impl Drop for AnswerShare {
    fn drop(&mut self) {
        self.unwritten.fetch_sub(self.bytes, Ordering::Relaxed);
    }
}

/// Our queued bulk per device and the pace each device's goes out at. The answers of all
/// lanes share one bounded way out, taken in turns by person.
#[derive(Default)]
struct Outbox {
    lanes: HashMap<String, Lane>,
    /// Bytes of every answer waiting.
    answer_bytes: usize,
    /// When each person was last answered, counted in answers, while any wait.
    served: HashMap<String, u64>,
    answered: u64,
}

impl Outbox {
    fn push(&mut self, device: &str, items: impl IntoIterator<Item = Paced>, now: Instant) {
        let mut items = items.into_iter().peekable();
        if items.peek().is_none() {
            return;
        }
        let lane = self
            .lanes
            .entry(device.to_string())
            .or_insert_with(|| Lane { items: VecDeque::new(), answers: VecDeque::new(), tokens: PACE_BURST, last: now });
        for item in items {
            match item {
                Paced::Answer(json) => {
                    self.answer_bytes += json.len();
                    lane.answers.push_back(json);
                }
                other => lane.items.push_back(other),
            }
        }
    }

    /// Past `max` bytes of answers waiting, the person with the most of them loses its
    /// newest until they fit; one answer always stays. Its device asks again.
    fn bound_answers(&mut self, max: usize) {
        while self.answer_bytes > max {
            let mut held: HashMap<String, usize> = HashMap::new();
            let mut waiting: Vec<(String, usize, String)> = Vec::new();
            for (device, lane) in self.lanes.iter().filter(|(_, lane)| !lane.answers.is_empty()) {
                let (who, bytes) = (person(device), lane.answers.iter().map(String::len).sum::<usize>());
                *held.entry(who.clone()).or_default() += bytes;
                waiting.push((who, bytes, device.clone()));
            }
            if self.lanes.values().map(|lane| lane.answers.len()).sum::<usize>() <= 1 {
                return;
            }
            let Some((who, _, device)) = waiting.into_iter().max_by_key(|(who, bytes, _)| (held[who], who.clone(), *bytes)) else { return };
            let Some(gone) = self.lanes.get_mut(&device).and_then(|lane| lane.answers.pop_back()) else { return };
            self.answer_bytes -= gone.len();
            hollow_log!("[HOLLOW-SYNC] Too many answers wait to go out: one for {who} dropped, asked again");
        }
    }

    /// What each device may be sent now, with `unwritten` bytes of earlier answers not yet
    /// on the wire. A lane outlives its queue until its budget is whole again, so a second
    /// drain right after the first gets no second burst.
    fn ready(&mut self, now: Instant, unwritten: usize) -> Vec<(String, Vec<Paced>)> {
        let mut out = Vec::new();
        self.lanes.retain(|device, lane| {
            let elapsed = now.saturating_duration_since(lane.last).as_secs_f64();
            lane.tokens = (lane.tokens + elapsed * PACE_PER_SEC).min(PACE_BURST);
            lane.last = now;
            let n = (lane.tokens as usize).min(lane.items.len());
            if n > 0 {
                lane.tokens -= n as f64;
                out.push((device.clone(), lane.items.drain(..n).collect()));
            }
            !lane.items.is_empty() || !lane.answers.is_empty() || lane.tokens < PACE_BURST
        });
        self.ready_answers(unwritten, &mut out);
        out
    }

    /// The answers that fit [`MAX_ANSWERS_UNWRITTEN`], one a person each round, whoever was
    /// answered longest ago first: one that asks without end never keeps another waiting. One
    /// bigger than the bound goes once nothing else is on its way.
    fn ready_answers(&mut self, mut unwritten: usize, out: &mut Vec<(String, Vec<Paced>)>) {
        if self.answer_bytes == 0 {
            self.served.clear();
            return;
        }
        let mut waiting: Vec<(u64, String, String)> = self
            .lanes
            .iter()
            .filter(|(_, lane)| !lane.answers.is_empty())
            .map(|(device, _)| {
                let who = person(device);
                (self.served.get(&who).copied().unwrap_or(0), who, device.clone())
            })
            .collect();
        waiting.sort();
        loop {
            let mut went: std::collections::HashSet<&str> = std::collections::HashSet::new();
            for (_, who, device) in &waiting {
                let Some(lane) = self.lanes.get_mut(device).filter(|lane| lane.tokens >= 1.0) else { continue };
                let Some(size) = lane.answers.front().map(String::len) else { continue };
                if went.contains(who.as_str()) {
                    continue;
                }
                if unwritten > 0 && unwritten + size > MAX_ANSWERS_UNWRITTEN {
                    return;
                }
                let Some(json) = lane.answers.pop_front() else { continue };
                lane.tokens -= 1.0;
                (unwritten, self.answer_bytes) = (unwritten + size, self.answer_bytes - size);
                self.answered += 1;
                self.served.insert(who.clone(), self.answered);
                out.push((device.clone(), vec![Paced::Answer(json)]));
                went.insert(who);
            }
            if went.is_empty() {
                return;
            }
        }
    }

    /// What waits for `device`; with `sealed_only`, plain frames keep their place.
    fn take(&mut self, device: &str, sealed_only: bool) -> Vec<Paced> {
        let Some(lane) = self.lanes.get_mut(device) else { return Vec::new() };
        let (mut taken, kept): (VecDeque<Paced>, VecDeque<Paced>) =
            lane.items.drain(..).partition(|item| !sealed_only || item.needs_session());
        lane.items = kept;
        for json in lane.answers.drain(..) {
            self.answer_bytes -= json.len();
            taken.push_back(Paced::Answer(json));
        }
        taken.into()
    }
}

/// What a node owes the devices it sends bulk to, and the inbound limiter that stands
/// for theirs.
#[derive(Default)]
pub(crate) struct FrameBudget {
    pub(crate) limiter: Limiter,
    /// The channels the limiter's drops are still owed for.
    pub(crate) repairs: Box<super::drop_repair::DropRepairs>,
    /// Changes to posts that still wait for their turn.
    pub(crate) early: super::early_changes::EarlyChanges,
    outbox: Outbox,
    /// Bytes of answers handed to the relay client and not written yet.
    unwritten: Arc<AtomicUsize>,
    /// Device -> (when its DM copies go, the copies).
    held: HashMap<String, (Instant, Vec<String>)>,
    /// Every Olm-lane message aimed at a device, carried or paced, in order.
    #[cfg(test)]
    carried: Vec<(String, String)>,
    /// (device, server) of each epoch-hint ask paced or released from a queue since the
    /// event loop last noted the repair invitations they make (HOL-SEC-209): paced frames
    /// skip the carry stage. One per pair, drained every turn.
    epoch_hints: std::collections::HashSet<(String, String)>,
}

impl FrameBudget {
    /// What waited for `device`, which just came back: its DM copies wait out [`HOLD`]
    /// while the relay replays them, everything else goes paced from now.
    pub(crate) fn welcome_back(&mut self, device: &str, queued: Vec<String>, now: Instant) {
        let (copies, rest): (Vec<String>, Vec<String>) = queued.into_iter().partition(|json| is_dm_copy(json));
        self.note_released_hints(device, &rest);
        if !copies.is_empty() {
            // Every return is a fresh replay: the hold starts again.
            let slot = self.held.entry(device.to_string()).or_insert_with(|| (now, Vec::new()));
            slot.0 = now + HOLD;
            slot.1.extend(copies);
        }
        self.outbox.push(device, rest.into_iter().map(Paced::Kept), now);
    }

    /// Everything waiting for `device`, paced from now, held copies first.
    pub(crate) fn send_now(&mut self, device: &str, queued: Vec<String>, now: Instant) {
        let mut items = self.held.remove(device).map(|(_, copies)| copies).unwrap_or_default();
        self.note_released_hints(device, &queued);
        items.extend(queued);
        self.outbox.push(device, items.into_iter().map(Paced::Kept), now);
    }

    /// One more frame of our bulk to `device`, behind whatever already waits for it.
    /// Held copies keep waiting out their hold.
    pub(crate) fn pace(&mut self, device: &str, item: Paced, now: Instant) {
        #[cfg(test)]
        if let Paced::Kept(json) = &item {
            self.note_carried(device, json);
        }
        self.outbox.push(device, [item], now);
        self.outbox.bound_answers(MAX_ANSWER_BYTES);
    }

    /// An ask to `device` carrying an epoch hint for `server_id` is on its way.
    pub(crate) fn note_epoch_hint(&mut self, device: &str, server_id: &str) {
        self.epoch_hints.insert((device.to_string(), server_id.to_string()));
    }

    /// Queued asks leaving a pending queue invite again: one held past the invitation's
    /// window would otherwise land after it.
    fn note_released_hints(&mut self, device: &str, queued: &[String]) {
        for json in queued {
            if let Some(server_id) = super::crypto_handler::carried_epoch_hint(json) {
                self.note_epoch_hint(device, &server_id);
            }
        }
    }

    /// The (device, server) pairs of epoch-hint asks noted since the last call.
    pub(crate) fn take_epoch_hints(&mut self) -> Vec<(String, String)> {
        self.epoch_hints.drain().collect()
    }

    /// Whether our paced bulk to `device` still holds anything of ours. Its answers do not
    /// count: they leave behind our asks and wait on our whole line, so an ask already sent
    /// would never be called unanswered while a crowd is served.
    pub(crate) fn lane_holds(&self, device: &str) -> bool {
        self.outbox.lanes.get(device).is_some_and(|lane| !lane.items.is_empty())
    }

    /// What may go out now, per device.
    pub(crate) fn ready(&mut self, now: Instant) -> Vec<(String, Vec<Paced>)> {
        let due: Vec<String> = self.held.iter().filter(|(_, (at, _))| *at <= now).map(|(d, _)| d.clone()).collect();
        for device in due {
            if let Some((_, copies)) = self.held.remove(&device) {
                self.outbox.push(&device, copies.into_iter().map(Paced::Kept), now);
            }
        }
        self.outbox.ready(now, self.unwritten.load(Ordering::Relaxed))
    }

    /// Everything not yet sent to `device`, held copies first; with `sealed_only`, what
    /// needs its Olm session, and plain frames keep their place and pace.
    pub(crate) fn take_back(&mut self, device: &str, sealed_only: bool) -> Vec<Paced> {
        let mut items: Vec<Paced> =
            self.held.remove(device).map(|(_, copies)| copies).unwrap_or_default().into_iter().map(Paced::Kept).collect();
        items.extend(self.outbox.take(device, sealed_only));
        items
    }

    /// Every DM envelope not yet sent, so an edit or a late card rewrites them in place.
    pub(crate) fn entries_mut(&mut self) -> impl Iterator<Item = &mut String> {
        self.held.values_mut().flat_map(|(_, copies)| copies.iter_mut()).chain(
            self.outbox.lanes.values_mut().flat_map(|lane| {
                lane.items.iter_mut().filter_map(|item| match item {
                    Paced::Kept(json) => Some(json),
                    _ => None,
                })
            }),
        )
    }

    /// TEST-ONLY: record a message the Olm lane aimed at `device`.
    #[cfg(test)]
    pub(crate) fn note_carried(&mut self, device: &str, json: &str) {
        self.carried.push((device.to_string(), json.to_string()));
    }

    /// TEST-ONLY: every message the Olm lane aimed at a device, in order.
    #[cfg(test)]
    pub(crate) fn carried(&self) -> Vec<(String, String)> {
        self.carried.clone()
    }
}

/// An ask of ours that rides `device`'s Olm session: paced to fit its bucket, or
/// carried at once to one of our own devices, which never limit us. `us` is any id
/// of ours.
pub(crate) fn pace_carried(
    budget: &mut FrameBudget,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    us: &str,
    device: &str,
    msg: &HavenMessage,
) {
    if super::resolver::same_identity(device, us) {
        super::olm_lane::carry(ws_cmd_tx, device, None, msg, super::olm_lane::NoSession::Queue);
    } else if let Some(item) = Paced::carried(msg) {
        if let HavenMessage::SyncRequest { server_id, mls_epoch: Some(_), .. } = msg {
            budget.note_epoch_hint(device, server_id);
        }
        budget.pace(device, item, Instant::now());
    }
}

/// [`pace_carried`] for our answer to `device`'s ask: lost when it cannot go, as the
/// device asks again.
pub(crate) fn pace_answer(
    budget: &mut FrameBudget,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    us: &str,
    device: &str,
    msg: &HavenMessage,
) {
    if super::resolver::same_identity(device, us) {
        super::olm_lane::carry(ws_cmd_tx, device, None, msg, super::olm_lane::NoSession::Drop);
    } else if let Some(json) = super::olm_lane::carried_json(msg) {
        #[cfg(test)]
        budget.note_carried(device, &json);
        budget.pace(device, Paced::Answer(json), Instant::now());
    }
}

/// [`pace_carried`] for a frame the relay may read.
pub(crate) fn pace_plain(
    budget: &mut FrameBudget,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    us: &str,
    device: &str,
    msg: &HavenMessage,
) {
    if super::resolver::same_identity(device, us) {
        super::crypto_handler::send_message_to_peer(ws_cmd_tx, ws_room_peers, device, msg.clone());
    } else if let Some(item) = Paced::plain(msg) {
        budget.pace(device, item, Instant::now());
    }
}

/// [`pace_carried`] to `peer` and every other online device of its identity, whom
/// `crypto_handler::send_key_package_to_identity_of` sends a KeyPackage.
pub(crate) fn pace_carried_to_identity_of(
    budget: &mut FrameBudget,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    us: &str,
    peer: &str,
    msg: &HavenMessage,
) {
    for device in super::crypto_handler::online_devices_for(ws_room_peers, peer) {
        if device != peer {
            pace_carried(budget, ws_cmd_tx, us, &device, msg);
        }
    }
    pace_carried(budget, ws_cmd_tx, us, peer, msg);
}

/// Put `items` back at the front of `device`'s pending queue, ahead of anything queued
/// since they left it.
pub(crate) fn requeue(pending_messages: &mut HashMap<String, Vec<String>>, device: &str, mut items: Vec<String>) {
    if items.is_empty() {
        return;
    }
    items.extend(pending_messages.remove(device).unwrap_or_default());
    pending_messages.insert(device.to_string(), items);
    super::olm_lane::bound_queue(pending_messages, device);
}

/// Send what the budget allows now. A device we can no longer reach (it left, or our
/// session with the relay did), or hold no Olm session with, gets its kept envelopes
/// back in its pending queue for its next return and loses its answers; its plain
/// frames go on at their pace while we share a room. A blocked device loses all.
#[allow(clippy::too_many_arguments)]
pub(crate) async fn pump(
    budget: &mut FrameBudget,
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &tokio::sync::mpsc::Sender<super::types::NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
) {
    // Boxed: awaited from the swarm's event loop, whose future is near the worker stack.
    Box::pin(pump_inner(budget, olm, crypto_store, event_tx, ws_cmd_tx, ws_room_peers, pending_messages)).await
}

#[allow(clippy::too_many_arguments)]
async fn pump_inner(
    budget: &mut FrameBudget,
    olm: &mut crate::crypto::OlmManager,
    crypto_store: &crate::crypto::CryptoStore,
    event_tx: &tokio::sync::mpsc::Sender<super::types::NetworkEvent>,
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    ws_room_peers: &HashMap<String, std::collections::HashSet<String>>,
    pending_messages: &mut HashMap<String, Vec<String>>,
) {
    for (device, items) in budget.ready(Instant::now()) {
        if super::blocklist::is_blocked(&device) {
            let dropped = items.len() + budget.take_back(&device, false).len();
            hollow_log!("[HOLLOW-FRIENDS] Dropped {dropped} queued message(s) for blocked {device}");
            continue;
        }
        let room = super::crypto_handler::send_room_for_peer(ws_room_peers, &device);
        if room.is_some() && olm.has_session(&device) {
            for item in items {
                match item {
                    Paced::Kept(text) => {
                        super::crypto_handler::send_encrypted_message(
                            olm, crypto_store, &device, &text, event_tx, ws_cmd_tx, ws_room_peers,
                        )
                        .await;
                    }
                    Paced::Answer(text) => {
                        let share = AnswerShare::new(text.len(), &budget.unwritten);
                        super::crypto_handler::send_encrypted_message(
                            olm, crypto_store, &device, &text, event_tx, ws_cmd_tx, ws_room_peers,
                        )
                        .await;
                        // Queued behind the answer, so it is dropped once that is written.
                        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::AnswerWritten(Arc::new(share)));
                    }
                    Paced::Plain(data) => send_plain(ws_cmd_tx, room.as_deref(), &device, data),
                }
            }
            continue;
        }
        let rest = budget.take_back(&device, room.is_some());
        let session = olm.has_session(&device);
        let (mut back, mut lost) = (Vec::new(), 0usize);
        for item in items.into_iter().chain(rest) {
            match item {
                // A carry pinned to a room still goes there: a device the relay hides
                // from us is reached no other way.
                Paced::Kept(text) if session && super::olm_lane::has_pin(&device, &text) => {
                    super::crypto_handler::send_encrypted_message(olm, crypto_store, &device, &text, event_tx, ws_cmd_tx, ws_room_peers).await;
                }
                Paced::Kept(text) => back.push(text),
                Paced::Plain(data) if room.is_some() => send_plain(ws_cmd_tx, room.as_deref(), &device, data),
                Paced::Answer(_) | Paced::Plain(_) => lost += 1,
            }
        }
        if lost > 0 {
            hollow_log!("[HOLLOW-SYNC] {device} is out of reach: {lost} paced answer(s) or plain frame(s) lost, asked again on its return");
        }
        requeue(pending_messages, &device, back);
    }
}

fn send_plain(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    room: Option<&str>,
    device: &str,
    data: Vec<u8>,
) {
    if let Some(room) = room {
        let _ = ws_cmd_tx.send(super::ws_client::WsCommand::SendDirect {
            room_code: room.to_string(),
            target_peer: device.to_string(),
            data,
            quiet: false,
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn at(base: Instant, ms: u64) -> Instant {
        base + Duration::from_millis(ms)
    }

    fn dm(mid: &str) -> String {
        serde_json::to_string(&MessageEnvelope::DirectMessage {
            inner: Box::new(super::super::types::DirectMessagePayload {
                text: "hi".into(),
                ts: 1,
                sig: None,
                pk: None,
                mid: Some(mid.into()),
                reply_to: None,
                file_id: None,
                link_preview: None,
                convo: None,
                order_us: None,
                album: None,
                rd: None, blob_pin: None, msg_ext: None
            }),
        })
        .unwrap()
    }

    fn other(n: u32) -> String {
        serde_json::to_string(&MessageEnvelope::SessionAck).unwrap() + &" ".repeat(n as usize)
    }

    fn texts(items: impl IntoIterator<Item = Paced>) -> Vec<String> {
        items
            .into_iter()
            .map(|item| match item {
                Paced::Kept(text) | Paced::Answer(text) => text,
                Paced::Plain(_) => panic!("a plain frame"),
            })
            .collect()
    }

    #[test]
    fn the_bucket_admits_its_burst_then_its_refill() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let admitted = (0..300).filter(|_| l.admit("p", Route::Broadcast, t0) == Admission::Admitted).count();
        assert_eq!(admitted, BURST as usize, "a burst at one instant gets the bucket");
        let later = (0..300).filter(|_| l.admit("p", Route::Broadcast, at(t0, 1000)) == Admission::Admitted).count();
        assert_eq!(later, REFILL_PER_SEC as usize, "a second later, one second of refill");
        assert_eq!(l.admit("q", Route::Broadcast, t0), Admission::Admitted, "each sender has its own bucket");
    }

    #[test]
    fn a_broadcast_flood_leaves_the_direct_bucket_whole_and_one_repair_waits_for_both() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let broadcast = (0..300).filter(|_| l.admit("p", Route::Broadcast, t0) == Admission::Admitted).count();
        assert_eq!(broadcast, BURST as usize, "the broadcast bucket takes its burst");
        let direct = (0..300).filter(|_| l.admit("p", Route::Direct, t0) == Admission::Admitted).count();
        assert_eq!(direct, BURST as usize, "the direct bucket is untouched by the broadcast flood");
        assert_eq!(l.due_repairs(at(t0, 5_100)).len(), 1, "both refilled: one repair for the sender");
        for _ in 0..150 {
            l.admit("q", Route::Broadcast, t0);
        }
        for _ in 0..150 {
            l.admit("q", Route::Direct, at(t0, 4_000));
        }
        assert!(l.due_repairs(at(t0, 5_100)).iter().all(|(p, _)| p != "q"), "a direct bucket still refilling holds the repair");
        assert!(l.due_repairs(at(t0, 9_100)).iter().any(|(p, _)| p == "q"), "both full: repaired");
    }

    #[test]
    fn a_sender_still_heard_on_one_route_keeps_its_repair() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        for _ in 0..150 {
            l.admit("p", Route::Broadcast, t0);
        }
        l.admit("p", Route::Direct, at(t0, 200_000));
        l.forget_idle(Duration::from_secs(300), at(t0, 301_000));
        assert!(l.knows("p"), "the direct bucket is not idle");
        assert!(l.due_repairs(at(t0, 302_000)).iter().any(|(p, _)| p == "p"), "the idle broadcast bucket took the repair with it");
    }

    #[test]
    fn stale_profile_asks_are_dropped_and_everything_else_stays() {
        let ask = super::super::olm_lane::carried_json(&HavenMessage::ProfileRequest).expect("a carried ask");
        let other = super::super::olm_lane::carried_json(&HavenMessage::FriendListRequest).expect("a carried request");
        let mut pending: HashMap<String, Vec<String>> = HashMap::from([
            ("stale".to_string(), vec![ask.clone(), other.clone()]),
            ("only-ask".to_string(), vec![ask.clone()]),
            ("live".to_string(), vec![ask.clone()]),
        ]);
        forget_stale_profile_asks(&mut pending, |d| d != "live");
        assert_eq!(pending.get("stale"), Some(&vec![other]), "only the profile ask goes");
        assert!(!pending.contains_key("only-ask"), "a queue left empty is forgotten");
        assert_eq!(pending.get("live"), Some(&vec![ask]), "a device that is not stale keeps its ask");
    }

    #[test]
    fn a_flood_is_one_repair_and_only_once_it_stops() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let mut firsts = 0;
        // 40 frames a second for ten seconds: twice the refill.
        for ms in (0..10_000).step_by(25) {
            if l.admit("p", Route::Broadcast, at(t0, ms)) == (Admission::Dropped { first: true }) {
                firsts += 1;
            }
            assert!(l.due_repairs(at(t0, ms)).is_empty(), "a repair while the flood goes on, at {ms} ms");
        }
        assert_eq!(firsts, 1, "one drop episode, however many frames");
        assert!(l.due_repairs(at(t0, 12_000)).is_empty(), "two seconds of quiet refill 40 of 100");
        let due = l.due_repairs(at(t0, 15_100));
        assert_eq!(due.len(), 1, "a full bucket asks once");
        assert!(due[0].1.frames >= 50, "the count names every dropped frame: {}", due[0].1.frames);
        assert!(l.due_repairs(at(t0, 16_000)).is_empty(), "the repair is not repeated");
        assert!(l.due_repairs(at(t0, 50_000)).is_empty(), "nothing dropped since, nothing asked past the cooldown");
    }

    /// Frame `n` of `from` for topic `c1`, sealed at `sealed_ms` by its own word.
    fn post(from: &str, n: u32, sealed_ms: i64) -> PeerFrame {
        let mut data = super::super::frame_auth::MAGIC.to_vec();
        data.extend_from_slice(&sealed_ms.to_be_bytes());
        data.extend_from_slice(&n.to_be_bytes());
        PeerFrame { room: "s".into(), from: from.into(), topic: Some("c1".into()), data, direct: false }
    }

    fn number(f: &PeerFrame) -> u32 {
        u32::from_be_bytes(f.data[f.data.len() - 4..].try_into().unwrap())
    }

    /// 225 posts at once, two frames each: all come, in order, at the bucket's own rate, and
    /// nothing is owed; the sender's directs pass them.
    #[test]
    fn a_burst_waits_and_leaves_in_order_at_the_rate() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let mut out: Vec<(u64, u32)> = (0..450).filter_map(|n| l.take(post("p", n, 1), t0)).map(|f| (0, number(&f))).collect();
        assert_eq!(out.len(), BURST as usize, "handled at once");
        for ms in (0..30_000).step_by(10) {
            if ms == 5_000 {
                let direct = PeerFrame { direct: true, topic: None, ..post("p", 0, 1) };
                assert!(l.take(direct, at(t0, ms)).is_some(), "a direct frame waited behind the burst");
                assert!(l.take(post("p", 450, 1), at(t0, ms)).is_none(), "a later post passed the burst");
            }
            while let Ok(f) = l.next_waiting(at(t0, ms)) {
                out.push((ms, number(&f)));
            }
            assert!(l.due_repairs(at(t0, ms)).is_empty(), "a repair for a burst that all came");
        }
        assert_eq!(out.iter().map(|(_, n)| *n).collect::<Vec<_>>(), (0..=450).collect::<Vec<_>>());
        assert!(l.dropped_total.is_empty());
        for second in 0..17u64 {
            let n = out.iter().filter(|(ms, _)| *ms > 0 && ms / 1_000 == second).count();
            assert!((18..=21).contains(&n), "{n} frames left in second {second}");
        }
        assert!(out.last().unwrap().0 < 18_500, "the last left after {} ms", out.last().unwrap().0);
        assert!(matches!(l.next_waiting(at(t0, 30_000)), Err(None)));
    }

    /// What waits overflows into the repair: one stretch, named by its topic and its first
    /// lost frame, asked for only once everything kept has left.
    #[test]
    fn past_the_hold_one_stretch_is_owed() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let kept: u32 = 100 + 1_024;
        for n in 0..1_500u32 {
            assert_eq!(l.take(post("p", n, 5_000 + i64::from(n)), t0).is_some(), n < BURST);
        }
        assert_eq!(l.dropped_total["p"], u64::from(1_500 - kept));
        let (mut left, mut due) = (Vec::new(), None);
        for ms in (0..120_000u64).step_by(100) {
            while let Ok(f) = l.next_waiting(at(t0, ms)) {
                left.push(number(&f));
                // The sender goes on meanwhile: kept now, that post would hide the stretch lost.
                if left.len() < 1_024 {
                    assert!(l.take(post("p", 9_000, 9_000), at(t0, ms)).is_none());
                }
            }
            if let Some(found) = l.due_repairs(at(t0, ms)).pop() {
                due = Some((ms, found.1));
                break;
            }
        }
        assert_eq!(left, (100..kept).collect::<Vec<_>>());
        let (ms, lost) = due.expect("the overflow was never owed");
        assert!((56_000..58_000).contains(&ms), "asked for {ms} ms after the burst: 51 s of waiting frames, then a full bucket");
        let named = super::super::drop_repair::LostTopic { room: "s".into(), topic: "c1".into(), sealed_ms: Some(5_000 + i64::from(kept)) };
        assert_eq!((lost.topics, lost.unnamed), (vec![named], false));
    }

    /// A node that stood still while frames waited finds the bucket full again and those
    /// frames still here: the ask waits until they left, as they may be what it asks for.
    #[test]
    fn a_repair_waits_for_the_frames_still_here_after_a_standstill() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        for n in 0..1_200u32 {
            l.take(post("p", n, 1), t0);
        }
        assert!(l.dropped_total["p"] > 0, "SETUP nothing overflowed");
        let woke = 60_000;
        assert!(l.due_repairs(at(t0, woke)).is_empty(), "asked for while its frames still wait");
        let mut last = woke;
        for ms in (woke..200_000).step_by(100) {
            while l.next_waiting(at(t0, ms)).is_ok() {
                last = ms;
            }
        }
        assert!(!l.hold.has("p"), "SETUP the frames never left");
        assert_eq!(l.due_repairs(at(t0, last + 10_000)).len(), 1, "the overflow was never owed");
    }

    /// Whoever floods, what the relay brings goes on between two waiting frames.
    #[tokio::test]
    async fn waiting_frames_never_hold_up_the_relays_events() {
        let mut l = Limiter::default();
        let t0 = Instant::now() - Duration::from_secs(10);
        for sender in ["p", "q", "r"] {
            for n in 0..140 {
                let _ = l.take(post(sender, n, 1), t0);
            }
        }
        // Ten seconds later every token is back: all of it may leave at once.
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        for _ in 0..50 {
            tx.send(WsEvent::Flushed).unwrap();
        }
        let mut order = Vec::new();
        while order.len() < 170 {
            let event = l.next_event(&mut rx).await.unwrap();
            assert_eq!(l.waited(), matches!(event, WsEvent::Message { .. }));
            order.push(l.waited());
        }
        assert_eq!(order[..100].chunks(2).filter(|two| **two == [true, false]).count(), 50, "{order:?}");
        assert!(order[100..].iter().all(|waited| *waited));
        // A frame still short of its token comes when it has it, though the relay is silent.
        let _ = (0..=BURST).map(|n| l.take(post("late", n, 1), Instant::now())).count();
        tx.send(WsEvent::Flushed).unwrap();
        let mut seen = [l.next_event(&mut rx).await.unwrap(), l.next_event(&mut rx).await.unwrap()].map(|e| matches!(e, WsEvent::Message { .. }));
        seen.sort();
        assert_eq!(seen, [false, true]);
    }

    fn answer(n: usize) -> Paced {
        Paced::Answer("x".repeat(n))
    }

    #[test]
    fn answers_past_their_bytes_go_from_the_identity_waiting_for_the_most() {
        super::super::resolver::update("ans-small-dev", "ans-small");
        super::super::resolver::update("ans-big-dev", "ans-big");
        let (small, big) = ("ans-small-dev", "ans-big-dev");
        let t0 = Instant::now();
        let mut o = Outbox::default();
        o.push(small, [answer(10)], t0);
        o.push(big, [answer(40), Paced::Kept("kept".into()), answer(41), answer(42)], t0);
        o.bound_answers(133);
        assert_eq!(o.lanes[big].answers.len(), 3, "dropped inside the bound");
        o.bound_answers(100);
        assert_eq!(o.lanes[big].answers.iter().map(String::len).collect::<Vec<_>>(), [40, 41], "its newest answer goes");
        assert_eq!(o.lanes[small].answers.len(), 1);
        o.bound_answers(5);
        assert_eq!(o.lanes.values().map(|l| l.answers.len()).sum::<usize>(), 1, "one always goes out");
        assert_eq!(o.lanes[big].items, [Paced::Kept("kept".into())], "only answers are dropped");
        // Through the way every answer takes.
        let mut b = FrameBudget::default();
        for i in 0..80 {
            b.pace(&format!("d{i}"), answer(1 << 20), t0);
        }
        let waiting: usize = b.outbox.lanes.values().flat_map(|l| &l.answers).map(String::len).sum();
        for d in [small, big] {
            super::super::resolver::forget(d);
        }
        assert_eq!((waiting, b.outbox.answer_bytes), (MAX_ANSWER_BYTES, MAX_ANSWER_BYTES));
    }

    /// A room that asks at once: little is on its way at any time, each person gets one
    /// answer before anyone gets two, and everything else of a lane goes ahead of them.
    #[test]
    fn answers_leave_a_few_at_a_time_and_in_turns() {
        const PEOPLE: usize = 8;
        let mut devices: Vec<String> = (0..PEOPLE).map(|i| format!("turn-dev-{i}")).collect();
        for (i, d) in devices.iter().enumerate() {
            super::super::resolver::update(d, &format!("turn-{i}"));
        }
        // The first person asks from a second device as well.
        devices.push("turn-dev-0b".into());
        super::super::resolver::update("turn-dev-0b", "turn-0");
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        let page = MAX_ANSWERS_UNWRITTEN / 2;
        // The first and the last ask over and over.
        let again = [0, 0, 7, 7, 7].map(|i| devices[i].clone());
        for d in devices.iter().chain(&again) {
            b.pace(d, answer(page), t0);
        }
        b.pace(&devices[7], Paced::Kept("ask".into()), t0);
        let sent = |out: Vec<(String, Vec<Paced>)>| -> (Vec<String>, bool) {
            let answered = out.iter().filter(|(_, items)| matches!(items[..], [Paced::Answer(_)])).map(|(d, _)| person(d)).collect();
            (answered, out.iter().any(|(_, items)| items.contains(&Paced::Kept("ask".into()))))
        };
        b.unwritten.store(MAX_ANSWERS_UNWRITTEN, Ordering::Relaxed);
        assert_eq!(sent(b.ready(t0)), (vec![], true), "an ask waited for answers, or answers piled up");
        b.unwritten.store(0, Ordering::Relaxed);
        let mut order: Vec<String> = Vec::new();
        for _ in 0..7 {
            let (now, _) = sent(b.ready(t0));
            assert!(now.len() <= 2, "{} pages on their way at once", now.len());
            order.extend(now);
        }
        let first: std::collections::HashSet<&String> = order[..PEOPLE].iter().collect();
        assert_eq!((order.len(), first.len()), (PEOPLE + 6, PEOPLE), "one that asks a lot was answered twice before another: {order:?}");
        assert_eq!(b.outbox.answer_bytes, 0);
        b.ready(t0);
        assert!(b.outbox.served.is_empty(), "turns are kept for nobody");
        // A page past the whole bound goes once nothing else is on its way.
        b.pace(&devices[1], answer(2 * MAX_ANSWERS_UNWRITTEN), t0);
        b.unwritten.store(1, Ordering::Relaxed);
        assert!(sent(b.ready(t0)).0.is_empty());
        b.unwritten.store(0, Ordering::Relaxed);
        assert_eq!(sent(b.ready(t0)).0.len(), 1);
        for d in &devices {
            super::super::resolver::forget(d);
        }
    }

    /// The bound counts what the relay client has not written: a page's share comes back
    /// when what follows it in the queue is taken off, not when it is handed over.
    #[tokio::test]
    async fn an_answer_counts_until_it_is_written() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
        let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
        let (mut olm, mut d) = (crate::crypto::OlmManager::new(), crate::crypto::OlmManager::new());
        let key = d.generate_one_time_key();
        olm.create_outbound_session("d", &d.identity_key_base64(), &key).unwrap();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["d".to_string()]))]);
        let mut b = FrameBudget::default();
        let page = MAX_ANSWERS_UNWRITTEN * 3 / 4;
        for _ in 0..2 {
            b.pace("d", answer(page), Instant::now());
        }
        let mut pending = HashMap::new();
        for _ in 0..2 {
            pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &rooms, &mut pending).await;
        }
        assert_eq!((ws_cmd_rx.len(), b.unwritten.load(Ordering::Relaxed)), (2, page), "one page and its mark");
        use super::super::ws_client::WsCommand;
        assert!(matches!(ws_cmd_rx.try_recv(), Ok(WsCommand::AfterSave { .. })), "the page goes ahead of its mark");
        assert_eq!(b.unwritten.load(Ordering::Relaxed), page);
        assert!(matches!(ws_cmd_rx.try_recv(), Ok(WsCommand::AnswerWritten(_))));
        assert_eq!(b.unwritten.load(Ordering::Relaxed), 0);
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &rooms, &mut pending).await;
        assert_eq!(b.unwritten.load(Ordering::Relaxed), page, "the next page follows");
    }

    /// The session is lost with one answer written and one still queued: every share comes
    /// back, and the next device is answered.
    #[tokio::test]
    async fn a_lost_session_gives_every_answers_share_back() {
        use super::super::relay_session::{Entry, Frame, Outbound};
        use super::super::ws_client::WsCommand;
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
        let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
        let mut olm = crate::crypto::OlmManager::new();
        for device in ["d", "e"] {
            let mut them = crate::crypto::OlmManager::new();
            let key = them.generate_one_time_key();
            olm.create_outbound_session(device, &them.identity_key_base64(), &key).unwrap();
        }
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["d".to_string(), "e".to_string()]))]);
        let mut b = FrameBudget::default();
        let page = MAX_ANSWERS_UNWRITTEN * 2 / 5;
        for device in ["d", "d", "e"] {
            b.pace(device, answer(page), Instant::now());
        }
        assert!(!b.lane_holds("d"), "answers alone hold up the clock of our own ask");
        let mut pending = HashMap::new();
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &rooms, &mut pending).await;
        assert_eq!((ws_cmd_rx.len(), b.unwritten.load(Ordering::Relaxed)), (4, 2 * page), "SETUP two pages are handed over");

        let mut out: Outbound<WsCommand> = Outbound::default();
        while let Ok(cmd) = ws_cmd_rx.try_recv() {
            let cmd = match cmd {
                WsCommand::AfterSave { frame, .. } => *frame,
                other => other,
            };
            assert_eq!(out.push(cmd, 0), 0);
        }
        assert!(matches!(out.pop(), Some(Entry::Command(WsCommand::SendDirect { .. }))));
        out.record(Frame::Binary(vec![0x04; 8].into()), false);
        assert!(out.resume(0).is_some_and(|again| again.len() == 1), "SETUP the resume writes the first page again");
        assert_eq!(b.unwritten.load(Ordering::Relaxed), 2 * page, "a share came back before its mark's turn");
        out.lose_session();
        while out.pop().is_some() {}
        assert_eq!(b.unwritten.load(Ordering::Relaxed), 0);
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &rooms, &mut pending).await;
        assert_eq!((ws_cmd_rx.len(), b.unwritten.load(Ordering::Relaxed)), (2, page), "the next device is not answered");
        b.pace("e", Paced::Kept("ask".into()), Instant::now());
        assert!(b.lane_holds("e"), "an ask that still waits here has not left");
    }

    #[test]
    fn a_crowd_of_one_persons_devices_never_pushes_another_senders_drop_out() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        let drop = |l: &mut Limiter, p: &str| (0..101).for_each(|_| { l.admit(p, Route::Broadcast, t0); });
        drop(&mut l, "honest");
        let crowd: Vec<String> = (0..MAX_PENDING_REPAIRS + 50).map(|i| format!("crowd-dev-{i}")).collect();
        super::super::resolver::update_many("crowd-master", crowd.iter().map(String::as_str));
        for d in &crowd {
            drop(&mut l, d);
        }
        let due = l.due_repairs(at(t0, 6_000));
        for d in &crowd {
            super::super::resolver::forget(d);
        }
        assert_eq!(due.len(), MAX_PENDING_REPAIRS);
        assert!(due.iter().any(|(p, _)| p == "honest"), "the oldest drop went for a crowd of one person's");
    }

    #[test]
    fn a_second_flood_inside_the_cooldown_waits_for_it() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        for _ in 0..150 {
            l.admit("p", Route::Broadcast, t0);
        }
        assert_eq!(l.due_repairs(at(t0, 6_000)).len(), 1, "the first episode is repaired");
        for _ in 0..150 {
            l.admit("p", Route::Broadcast, at(t0, 7_000));
        }
        assert!(l.due_repairs(at(t0, 13_000)).is_empty(), "a refilled bucket inside the cooldown waits");
        assert_eq!(l.due_repairs(at(t0, 36_000)).len(), 1, "after the cooldown the second episode is repaired");
    }

    #[test]
    fn forgetting_an_idle_sender_forgets_its_repair() {
        let t0 = Instant::now();
        let mut l = Limiter::default();
        for _ in 0..150 {
            l.admit("p", Route::Broadcast, t0);
        }
        l.forget_idle(Duration::from_secs(300), at(t0, 301_000));
        assert!(l.due_repairs(at(t0, 302_000)).is_empty());
    }

    #[test]
    fn the_outbox_sends_a_fifth_of_the_bucket_then_half_its_refill() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.send_now("d", (0..200).map(other).collect(), t0);
        let first: usize = b.ready(t0).iter().map(|(_, items)| items.len()).sum();
        assert_eq!(first, PACE_BURST as usize);
        let second: usize = b.ready(at(t0, 1000)).iter().map(|(_, items)| items.len()).sum();
        assert_eq!(second, PACE_PER_SEC as usize);
        // A second drain right after the first gets no second burst.
        b.send_now("d", (0..50).map(other).collect(), at(t0, 1000));
        assert!(b.ready(at(t0, 1000)).is_empty());
        let mut sent = first + second;
        for s in 2..30 {
            let n: usize = b.ready(at(t0, s * 1000)).iter().map(|(_, items)| items.len()).sum();
            assert!(n <= PACE_PER_SEC as usize, "{n} in one second");
            sent += n;
        }
        assert_eq!(sent, 250, "everything goes in the end");
    }

    #[test]
    fn dm_copies_wait_out_the_hold_and_the_rest_goes_at_once() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.welcome_back("d", vec![dm("m1"), other(1), dm("m2")], t0);
        let now = texts(b.ready(t0).into_iter().flat_map(|(_, items)| items));
        assert_eq!(now, vec![other(1)], "only what the relay does not replay goes now");
        assert!(b.ready(at(t0, 5_900)).is_empty(), "the copies wait while the receiver's bucket refills");
        let later = texts(b.ready(at(t0, 6_000)).into_iter().flat_map(|(_, items)| items));
        assert_eq!(later, vec![dm("m1"), dm("m2")]);
    }

    #[test]
    fn a_second_return_starts_the_hold_again() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.welcome_back("d", vec![dm("m1")], t0);
        b.welcome_back("d", vec![dm("m2")], at(t0, 4_000));
        assert!(b.ready(at(t0, 6_000)).is_empty(), "the second return's replay is still under way");
        let later = texts(b.ready(at(t0, 10_000)).into_iter().flat_map(|(_, items)| items));
        assert_eq!(later, vec![dm("m1"), dm("m2")]);
    }

    #[test]
    fn take_back_returns_held_and_queued_in_order_ahead_of_newer_entries() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        let mut queued = vec![dm("m1")];
        queued.extend((0..30).map(other));
        b.welcome_back("d", queued, t0);
        assert_eq!(b.ready(t0).iter().map(|(_, items)| items.len()).sum::<usize>(), PACE_BURST as usize);
        let mut pending = HashMap::from([("d".to_string(), vec![dm("m9")])]);
        let back = texts(b.take_back("d", false));
        requeue(&mut pending, "d", back);
        let mut want = vec![dm("m1")];
        want.extend((20..30).map(other));
        want.push(dm("m9"));
        assert_eq!(pending["d"], want, "held, then unsent, then what was queued since");
        assert!(b.take_back("d", false).is_empty());
    }

    #[tokio::test]
    async fn a_device_out_of_reach_gets_its_envelopes_back_in_its_queue() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
        let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
        let mut olm = crate::crypto::OlmManager::new();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        let mut queued = vec![dm("m1")];
        queued.extend((0..30).map(other));
        b.welcome_back("d", queued, t0);
        let mut pending = HashMap::from([("d".to_string(), vec![dm("m9")])]);
        // Neither in a room with us nor holding a session: nothing can go.
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &HashMap::new(), &mut pending).await;
        let mut want: Vec<String> = (0..20).map(other).collect();
        want.push(dm("m1"));
        want.extend((20..30).map(other));
        want.push(dm("m9"));
        assert_eq!(pending["d"], want, "every envelope back, ahead of what was queued since");
        assert!(b.take_back("d", false).is_empty());
        assert!(ws_cmd_rx.try_recv().is_err(), "nothing went out");
    }

    #[test]
    fn entries_mut_reaches_held_and_queued_envelopes() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.welcome_back("d", vec![dm("m1")], t0);
        let mut queued: Vec<String> = (0..20).map(other).collect();
        queued.push(dm("m2"));
        b.send_now("e", queued, t0);
        let sent: usize = b.ready(t0).iter().map(|(_, items)| items.len()).sum();
        assert_eq!(sent, PACE_BURST as usize, "m2 is left in the outbox");
        let mut left: Vec<String> = b.entries_mut().map(|e| e.clone()).collect();
        left.sort();
        assert_eq!(left, vec![dm("m1"), dm("m2")]);
    }

    fn ask(n: u32) -> Paced {
        Paced::Kept(format!("ask {n}"))
    }

    #[test]
    fn paced_asks_wait_their_turn_and_leave_the_hold_alone() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.welcome_back("d", vec![dm("m1"), other(1)], t0);
        for n in 0..30 {
            b.pace("d", ask(n), t0);
        }
        let first = texts(b.ready(t0).into_iter().flat_map(|(_, items)| items));
        let mut want = vec![other(1)];
        want.extend((0..19).map(|n| format!("ask {n}")));
        assert_eq!(first, want, "a fifth of the bucket, in the order it was paced, the held copy still held");
        let mut sent = first.len();
        for s in 1..=5 {
            sent += b.ready(at(t0, s * 1000)).iter().map(|(_, items)| items.len()).sum::<usize>();
        }
        assert_eq!(sent, 31, "the asks go at the lane's pace while the copy waits out its hold");
        let later = texts(b.ready(at(t0, 6_000)).into_iter().flat_map(|(_, items)| items));
        assert_eq!(later, vec![dm("m1")]);
    }

    #[tokio::test]
    async fn a_device_out_of_reach_keeps_its_asks_and_loses_its_answers_and_plain_frames() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
        let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
        let mut olm = crate::crypto::OlmManager::new();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        for n in 0..25 {
            b.pace("d", ask(n), t0);
            b.pace("d", Paced::Answer(format!("answer {n}")), t0);
            b.pace("d", Paced::Plain(vec![n as u8]), t0);
        }
        let mut pending = HashMap::new();
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &HashMap::new(), &mut pending).await;
        let want: Vec<String> = (0..25).map(|n| format!("ask {n}")).collect();
        assert_eq!(pending["d"], want, "every ask back in its queue, in order");
        assert!(b.take_back("d", false).is_empty(), "the answers and plain frames are gone");
        assert!(ws_cmd_rx.try_recv().is_err(), "nothing went out");
    }

    #[tokio::test]
    async fn a_device_without_a_session_still_gets_its_plain_frames_at_their_pace() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
        let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
        let mut olm = crate::crypto::OlmManager::new();
        let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(["d".to_string()]))]);
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.pace("d", ask(0), t0);
        b.pace("d", Paced::Answer("answer".into()), t0);
        for n in 0..40u8 {
            b.pace("d", Paced::Plain(vec![n]), t0);
        }
        let mut pending = HashMap::new();
        pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &rooms, &mut pending).await;
        let mut sent = Vec::new();
        while let Ok(cmd) = ws_cmd_rx.try_recv() {
            if let super::super::ws_client::WsCommand::SendDirect { room_code, target_peer, data, .. } = cmd {
                assert_eq!((room_code.as_str(), target_peer.as_str()), ("room", "d"));
                sent.push(data[0]);
            }
        }
        assert_eq!(sent, (0..19).collect::<Vec<u8>>(), "the plain frames of the first burst, nothing past it");
        assert_eq!(pending["d"], vec!["ask 0".to_string()], "the ask waits for a session");
        let rest: Vec<Paced> = b.take_back("d", false);
        assert_eq!(rest, (19..40).map(|n| Paced::Plain(vec![n])).collect::<Vec<_>>(), "the rest keep their place");
    }

    /// HOL-SEC-209: a paced ask carrying an epoch hint is kept, as its (device, server)
    /// pair, for the event loop to note the repair invitation it makes, once per pair; an
    /// ask without one, a plain frame and an answer are not.
    #[test]
    fn a_paced_epoch_hint_is_kept_for_its_repair_invitation() {
        let (ws_cmd_tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let mut b = FrameBudget::default();
        let ask = |server: &str, mls_epoch| HavenMessage::SyncRequest {
            server_id: server.into(),
            state_vector_json: "{}".into(),
            mls_epoch,
            nonce: None,
            full: None,
            digest: None,
            x: None,
        };
        let rooms = HashMap::new();
        pace_carried(&mut b, &ws_cmd_tx, "hint-me", "hint-friend", &ask("s", None));
        pace_plain(&mut b, &ws_cmd_tx, &rooms, "hint-me", "hint-friend", &ask("s", Some(3)));
        pace_answer(&mut b, &ws_cmd_tx, "hint-me", "hint-friend", &ask("s", Some(3)));
        assert!(b.take_epoch_hints().is_empty(), "no hint asked of the friend's copy");
        pace_carried(&mut b, &ws_cmd_tx, "hint-me", "hint-friend", &ask("s", Some(3)));
        pace_carried(&mut b, &ws_cmd_tx, "hint-me", "hint-friend", &ask("s", Some(4)));
        pace_carried(&mut b, &ws_cmd_tx, "hint-me", "hint-friend", &ask("t", Some(3)));
        pace_carried(&mut b, &ws_cmd_tx, "hint-me", "hint-other", &ask("s", Some(3)));
        let mut hints = b.take_epoch_hints();
        hints.sort();
        let pair = |d: &str, s: &str| (d.to_string(), s.to_string());
        assert_eq!(hints, vec![pair("hint-friend", "s"), pair("hint-friend", "t"), pair("hint-other", "s")], "one per pair");
        assert!(b.take_epoch_hints().is_empty(), "noted once");
        // Many pairs between two turns are all kept.
        for n in 0..2000 {
            pace_carried(&mut b, &ws_cmd_tx, "hint-me", &format!("hint-d{n}"), &ask("s", Some(1)));
        }
        assert_eq!(b.take_epoch_hints().len(), 2000, "no pair dropped");
    }

    /// HOL-SEC-209: an epoch-hint ask that waited in a pending queue invites again when a
    /// device's return or a new session releases it, since it may have waited past the
    /// invitation's window; the rest of the queue invites nobody.
    #[test]
    fn a_queued_epoch_hint_invites_again_when_released() {
        let mut b = FrameBudget::default();
        let carried = |msg: HavenMessage| super::super::olm_lane::carried_json(&msg).unwrap();
        let ask = |server: &str, mls_epoch| HavenMessage::SyncRequest {
            server_id: server.into(),
            state_vector_json: "{}".into(),
            mls_epoch,
            nonce: None,
            full: None,
            digest: None,
            x: None,
        };
        let queued = vec![dm("m1"), carried(ask("s", None)), carried(ask("s", Some(2))), carried(HavenMessage::ProfileRequest)];
        let t0 = Instant::now();
        b.welcome_back("d", queued.clone(), t0);
        assert_eq!(b.take_epoch_hints(), vec![("d".to_string(), "s".to_string())], "welcome_back");
        b.send_now("e", queued, t0);
        assert_eq!(b.take_epoch_hints(), vec![("e".to_string(), "s".to_string())], "send_now");
        b.send_now("f", vec![carried(ask("s", None)), dm("m2")], t0);
        assert!(b.take_epoch_hints().is_empty(), "nothing hinted, nothing invited");
    }

    #[test]
    fn our_own_devices_skip_the_pace_and_a_friends_devices_wait_in_their_lanes() {
        use super::super::ws_client::WsCommand;
        let _lock = super::super::resolver::test_lock();
        super::super::resolver::update("pace-sibling", "pace-me");
        super::super::resolver::update("pace-friend-a", "pace-friend");
        super::super::resolver::update("pace-friend-b", "pace-friend");
        let in_room = ["pace-sibling", "pace-friend-a", "pace-friend-b"].map(String::from);
        let rooms = HashMap::from([("room".to_string(), std::collections::HashSet::from(in_room))]);
        let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut b = FrameBudget::default();
        let ask = HavenMessage::SyncRequest { server_id: "s".into(), state_vector_json: "{}".into(), mls_epoch: None, nonce: None, full: None, digest: None, x: None };
        let key_ask = HavenMessage::MlsKeyPackageRequest { server_id: "s".into(), channel_id: None, view: None };
        let key_package = HavenMessage::MlsKeyPackage { server_id: "s".into(), key_package: "AAAA".into(), channel_id: None };
        pace_carried(&mut b, &ws_cmd_tx, "pace-me", "pace-friend-a", &ask);
        pace_carried(&mut b, &ws_cmd_tx, "pace-me", "pace-sibling", &ask);
        pace_plain(&mut b, &ws_cmd_tx, &rooms, "pace-me", "pace-sibling", &key_ask);
        pace_plain(&mut b, &ws_cmd_tx, &rooms, "pace-me", "pace-friend-a", &key_ask);
        pace_carried_to_identity_of(&mut b, &ws_cmd_tx, &rooms, "pace-me", "pace-friend-a", &key_package);

        let mut at_once = Vec::new();
        while let Ok(cmd) = ws_cmd_rx.try_recv() {
            at_once.push(match cmd {
                WsCommand::Carry { device, .. } => format!("carry {device}"),
                WsCommand::SendDirect { target_peer, .. } => format!("direct {target_peer}"),
                other => panic!("unexpected {other:?}"),
            });
        }
        assert_eq!(at_once, ["carry pace-sibling", "direct pace-sibling"], "only our own device skips the pace");
        let mut lanes: Vec<(String, Vec<&'static str>)> = b
            .ready(Instant::now())
            .into_iter()
            .map(|(device, items)| {
                let kinds = items.iter().map(|item| if matches!(item, Paced::Plain(_)) { "plain" } else { "olm" }).collect();
                (device, kinds)
            })
            .collect();
        lanes.sort();
        assert_eq!(
            lanes,
            vec![("pace-friend-a".to_string(), vec!["olm", "plain", "olm"]), ("pace-friend-b".to_string(), vec!["olm"])],
            "the friend's asks wait in its lanes, a KeyPackage in every device's, inside Olm",
        );
    }

    #[test]
    fn entries_mut_reaches_only_what_may_be_rewritten() {
        let t0 = Instant::now();
        let mut b = FrameBudget::default();
        b.pace("d", Paced::Kept(dm("m1")), t0);
        b.pace("d", Paced::Answer(dm("m2")), t0);
        b.pace("d", Paced::Plain(b"plain".to_vec()), t0);
        let left: Vec<String> = b.entries_mut().map(|e| e.clone()).collect();
        assert_eq!(left, vec![dm("m1")]);
    }

    /// x2-hs286: a kept envelope whose parked carry pinned a room goes there though no
    /// room shows the device (a peer the relay hides from us); one with no pin waits.
    #[tokio::test]
    async fn a_pinned_envelope_goes_to_its_room_when_no_room_shows_the_device() {
        super::super::olm_lane::with_carry_book(async {
            let tmp = crate::test_tmp::tempdir().unwrap();
            let path = tmp.path().join("budget.db").to_string_lossy().into_owned();
            let crypto_store = crate::crypto::CryptoStore::open(path, "ab".repeat(32)).unwrap();
            let (mut olm, mut d) = (crate::crypto::OlmManager::new(), crate::crypto::OlmManager::new());
            let key = d.generate_one_time_key();
            olm.create_outbound_session("d", &d.identity_key_base64(), &key).unwrap();
            let (event_tx, _event_rx) = tokio::sync::mpsc::channel(8);
            let (ws_cmd_tx, mut ws_cmd_rx) = tokio::sync::mpsc::unbounded_channel();
            super::super::olm_lane::pin_parked("d", "ask 0", "srv", false);
            let t0 = Instant::now();
            let mut b = FrameBudget::default();
            b.pace("d", ask(0), t0);
            b.pace("d", ask(1), t0);
            let mut pending = HashMap::new();
            // We are in the server room; the relay shows us no one there.
            let in_srv = HashMap::from([("srv".to_string(), Default::default())]);
            pump(&mut b, &mut olm, &crypto_store, &event_tx, &ws_cmd_tx, &in_srv, &mut pending).await;
            let mut rooms = Vec::new();
            while let Ok(cmd) = ws_cmd_rx.try_recv() {
                let cmd = match cmd {
                    super::super::ws_client::WsCommand::AfterSave { frame, .. } => *frame,
                    other => other,
                };
                if let super::super::ws_client::WsCommand::SendDirect { room_code, .. } = cmd {
                    rooms.push(room_code);
                }
            }
            assert_eq!(rooms, vec!["srv".to_string()], "the pinned envelope went to its room");
            assert_eq!(pending["d"], vec!["ask 1".to_string()], "the unpinned one waits for the device's return");
        })
        .await;
    }

    /// x2-hs286: what the pump puts back stays within the device's queue cap.
    #[test]
    fn a_requeue_keeps_the_queue_bounded() {
        let cap = super::super::olm_lane::QUEUE_CAP;
        let mut pending = HashMap::from([("d".to_string(), vec!["old".to_string()])]);
        requeue(&mut pending, "d", (0..cap).map(|i| format!("back {i}")).collect());
        assert_eq!(pending["d"].len(), cap);
        assert_eq!(pending["d"].last().map(String::as_str), Some("old"), "the oldest of the put-back frames went");
    }
}
