//! Our identity's server leaves, kept until they land.
//!
//! A leave is one signed op, and until the owner holds it the server still counts us.
//! The device that leaves keeps the op, the server's room and its door, across restarts,
//! until the owner's own answer shows our membership ended: a frame handed to a socket
//! is no landing (the socket may be dead, the owner may refuse it until it learns of our
//! admission). Every other member is handed the op once.
//! Every device also keeps the leaves of its own identity it hears, and folds them into
//! any later join of that server: a join a sibling announced before the leave, or one
//! a stale membership answers, cannot bring the server back.

use std::collections::{BTreeMap, BTreeSet, HashMap, VecDeque};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zeroize::Zeroizing;

use crate::crdt::hlc::HlcTimestamp;
use crate::crdt::operations::{CrdtOp, CrdtPayload};
use crate::crypto::OlmManager;

use super::types::{HavenMessage, WsCmdTx, WsRoomPeers};

const SETTING: &str = "leave_book";
/// Leaves of ours still on their way; past it one already handed to a member goes first.
const PENDING_CAP: usize = 32;
/// Leaves of our identity kept against a late join; past it the device holding the
/// most gives one up.
const LEFT_CAP: usize = 256;
/// A leave no one could be handed for this long is given up, and its room with it.
const PATIENCE_MS: u64 = 30 * 24 * 3600 * 1000;
/// Between two copies parked for one device we hold no session with.
const ASK_GAP: Duration = Duration::from_secs(20);
/// Asking the owner whether it holds our leave: first again after this, doubling up to
/// the most below while it never says so. An owner device coming online is asked at once.
const PROBE_GAP: Duration = Duration::from_secs(20);
const PROBE_GAP_MAX: Duration = Duration::from_secs(3600);
/// Our asks an owner's answer may echo: one from a slow socket still counts.
const PROBE_NONCES: usize = 4;

/// A door our socket keeps proving while it hands on a leave.
#[derive(Clone, Serialize, Deserialize)]
struct HeldDoor {
    #[serde(default)]
    n: u64,
    #[serde(default)]
    secret: String,
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct PendingLeave {
    #[serde(default)]
    op_json: String,
    #[serde(default)]
    owner: Option<String>,
    /// Every other member when we left, master-keyed.
    #[serde(default)]
    targets: Vec<String>,
    #[serde(default)]
    reached: BTreeSet<String>,
    #[serde(default)]
    door: Option<HeldDoor>,
    #[serde(default)]
    since_ms: u64,
    /// The clock of the leave the user made: an owner holding our membership ended at or
    /// after it holds the leave.
    #[serde(default)]
    left_hlc: Option<HlcTimestamp>,
}

impl PendingLeave {
    /// Without an owner to answer, every other member handed the op is the most we get.
    fn landed(&self) -> bool {
        self.owner.is_none() && self.targets.iter().all(|t| self.reached.contains(t))
    }

    fn left_hlc(&self) -> Option<HlcTimestamp> {
        self.left_hlc.clone().or_else(|| match crate::crdt::operations::read_op(&self.op_json) {
            crate::crdt::operations::ReadOp::Op(op) => Some(op.hlc),
            _ => None,
        })
    }
}

/// When we next ask the owner, and the asks its answer may echo (RAM only).
struct Probe {
    nonces: VecDeque<u64>,
    next: Instant,
    gap: Duration,
    /// The owner's devices online at the last pass.
    seen: Vec<String>,
}

impl Probe {
    fn new() -> Self {
        Self { nonces: VecDeque::new(), next: Instant::now(), gap: PROBE_GAP, seen: Vec::new() }
    }
}

/// `op` as the owner ending our membership of `server_id` outright: its deletion, or
/// its removal or ban of us no earlier than our leave (an older one may predate a
/// rejoin). Signed by that owner, never by whoever carried it.
fn closed_by_owner(op: &CrdtOp, server_id: &str, owner: &str, local_master: &str, left: &HlcTimestamp) -> bool {
    let closes = match &op.payload {
        CrdtPayload::ServerDeleted { .. } => true,
        CrdtPayload::MemberRemoved { peer_id, .. } | CrdtPayload::MemberBanned { peer_id, .. } => {
            peer_id == local_master && op.hlc >= *left
        }
        _ => false,
    };
    closes && op.server_id == server_id && op.author == owner && op.verify_author().is_ok()
}

/// The owner's answer to our ask as a former member's notice: its last op ends our
/// membership no earlier than our leave (`crdt::sync::removal_notice`).
fn ends_us_since(ops: &[CrdtOp], server_id: &str, local_master: &str, left: &HlcTimestamp) -> bool {
    ops.last().is_some_and(|op| {
        matches!(&op.payload, CrdtPayload::MemberRemoved { peer_id, .. } | CrdtPayload::MemberBanned { peer_id, .. } if peer_id == local_master)
            && op.server_id == server_id
            && op.hlc >= *left
            && op.verify_author().is_ok()
    })
}

/// A sync ask that only a former member's notice answers with ops: a member is sent an
/// empty digest answer, a stranger nothing.
fn ask_owner(server_id: &str, nonce: u64) -> HavenMessage {
    HavenMessage::SyncRequest {
        server_id: server_id.to_string(),
        state_vector_json: String::new(),
        mls_epoch: None,
        nonce: Some(nonce),
        full: None,
        digest: Some(crate::crdt::digest::OpDigest {
            ask: nonce,
            salt: crate::crdt::digest::new_salt(),
            base: None,
            bref: None,
            from: None,
            ranges: Vec::new(),
            round: 0,
            rs: None,
        }),
        x: None,
    }
}

#[derive(Clone, Default, Serialize, Deserialize)]
struct LeftMark {
    /// Our identity's newest own leave held, for a join to fold in; empty when only a
    /// removal by someone else ended our membership.
    #[serde(default)]
    op_json: String,
    /// The device of ours that told us: a full book evicts from the busiest one.
    #[serde(default)]
    from: String,
    /// The newest of our leaves and removals held: a new ask is stamped past it.
    #[serde(default)]
    at_ms: u64,
    /// The leave or removal that ended our membership as members fold it: the earliest at
    /// or past `opened`. A book saved before it names `op_json`'s.
    #[serde(default)]
    closer: Option<HlcTimestamp>,
    /// The ask of our identity's newest membership this device knows of: a leave
    /// stamped before it ended an earlier one.
    #[serde(default)]
    opened: i64,
    /// The signed op our fold closed our membership with when we tore the server down (a
    /// kick, a ban, a sibling's leave), for a join to fold in like `op_json`: a member that
    /// never heard it answers no join of ours with the membership it ended.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    removal_json: String,
}

impl LeftMark {
    /// When the leave of ours it keeps was made, if it keeps one.
    fn leave_ms(&self) -> Option<u64> {
        match crate::crdt::operations::read_op(&self.op_json) {
            crate::crdt::operations::ReadOp::Op(op) => Some(op.hlc.physical_ms),
            _ => None,
        }
    }

    fn closer(&self) -> Option<HlcTimestamp> {
        self.closer.clone().or_else(|| match crate::crdt::operations::read_op(&self.op_json) {
            crate::crdt::operations::ReadOp::Op(op) => Some(op.hlc),
            _ => None,
        })
    }

    fn removal(&self) -> Option<CrdtOp> {
        match crate::crdt::operations::read_op(&self.removal_json) {
            crate::crdt::operations::ReadOp::Op(op) => Some(op),
            _ => None,
        }
    }
}

/// The largest closing op a mark keeps for a join to fold in: an honest kick names a few
/// grants, and the book is saved whole on every change. A bigger one keeps its clock only.
const REMOVAL_OP_MAX: usize = 64 << 10;
/// What the kept closing ops of the whole book may weigh together: past it the oldest
/// ops are dropped (their clocks stay named).
#[cfg(not(test))]
const REMOVAL_BOOK_MAX: usize = 1 << 20;
#[cfg(test)]
const REMOVAL_BOOK_MAX: usize = 4 << 10;

/// The leave that ends the membership opened by ask `opened`, from the one held and a
/// new one: the fold closes a span at its first leave, and no ask opens a span unless it
/// is newer than the leave before (`crdt::members::opens`).
fn first_leave_since(held: Option<HlcTimestamp>, leave: &HlcTimestamp, opened: i64) -> Option<HlcTimestamp> {
    let ends_it = |at: &&HlcTimestamp| i128::from(at.physical_ms) >= i128::from(opened);
    let first = held.iter().chain([leave]).filter(ends_it).min().cloned();
    first.or(held)
}

/// What a new ask to join a server our identity left names and is stamped past.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct AskFloor {
    /// The leave that ended our membership as members fold it: an ask naming it counts by
    /// its stamp, else members take it for one from before.
    pub(crate) follows: Option<HlcTimestamp>,
    /// Our identity's newest leave we hold. The ask is stamped past it and its admission
    /// past the ask, so no leave of ours we know of ends the membership it opens.
    pub(crate) past_ms: Option<u64>,
}

/// The ask that opened our identity's newest membership `state` records.
pub(crate) fn opened_by(state: Option<&crate::crdt::server_state::ServerState>, local_master: &str) -> Option<i64> {
    state?.member_record.get(local_master)?.last().map(|span| span.asked_at)
}

#[derive(Default, Serialize, Deserialize)]
struct Stored {
    #[serde(default)]
    pending: BTreeMap<String, PendingLeave>,
    #[serde(default)]
    left: BTreeMap<String, LeftMark>,
}

pub(crate) struct LeaveBook {
    stored: Stored,
    parked: HashMap<String, Instant>,
    probes: HashMap<String, Probe>,
    /// Servers whose join landed after our leave waited on it: that leave runs next.
    on_landing: Vec<String>,
    db_path: String,
    db_passphrase: String,
    /// Saves run off the event loop; the newest one written wins, whatever order the
    /// pool runs them in.
    saves: u64,
    written: Arc<Mutex<u64>>,
}

/// `op_json` as our own identity's leave of `server_id`, handed to us by `sender`: only
/// one of our own counted devices may tell us, and only an op our master signed. A
/// signature proves who left, the sender's place in our roster that we may act on it.
pub(crate) fn own_leave(server_id: &str, op_json: &str, sender: &str, local_master: &str) -> Option<CrdtOp> {
    if !super::resolver::is_own_unrevoked_device(sender, local_master) {
        return None;
    }
    let crate::crdt::operations::ReadOp::Op(op) = crate::crdt::operations::read_op(op_json) else { return None };
    let ours = op.server_id == server_id
        && op.author == local_master
        && matches!(&op.payload, CrdtPayload::MemberRemoved { peer_id, .. } if peer_id == local_master)
        && op.hlc.physical_ms <= crate::crdt::hlc::wall_clock_ms().saturating_add(crate::crdt::hlc::MAX_DRIFT_MS);
    (ours && op.verify_author().is_ok()).then_some(op)
}

fn now_ms() -> u64 {
    crate::crdt::hlc::wall_clock_ms()
}

impl LeaveBook {
    pub(crate) fn load(db_path: &str, db_passphrase: &str) -> Self {
        let stored = crate::storage::MessageStore::lease(db_path, db_passphrase)
            .ok()
            .and_then(|store| store.load_setting(SETTING).ok().flatten())
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default();
        Self {
            stored,
            parked: HashMap::new(),
            probes: HashMap::new(),
            on_landing: Vec::new(),
            db_path: db_path.to_string(),
            db_passphrase: db_passphrase.to_string(),
            saves: 0,
            written: Arc::new(Mutex::new(0)),
        }
    }

    fn save(&mut self) {
        if self.db_path.is_empty() {
            return;
        }
        let Ok(json) = serde_json::to_string(&self.stored) else { return };
        self.saves += 1;
        let (n, written) = (self.saves, self.written.clone());
        let (path, pass) = (self.db_path.clone(), self.db_passphrase.clone());
        let write = move || {
            let mut last = written.lock().unwrap_or_else(|e| e.into_inner());
            if *last > n {
                return;
            }
            match crate::storage::MessageStore::lease(&path, &pass).and_then(|store| store.save_setting(SETTING, &json)) {
                Ok(()) => *last = n,
                Err(e) => hollow_log!("[HOLLOW-CRDT] Could not keep our pending leaves: {e}"),
            }
        };
        match tokio::runtime::Handle::try_current() {
            Ok(rt) => drop(rt.spawn_blocking(write)),
            Err(_) => write(),
        }
    }

    /// We left `server_id` with `op`, ending the membership ask `opened` began: keep it,
    /// and its room and door, until it lands. Returns a room a full book gave up to make space.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn begin(
        &mut self,
        server_id: &str,
        op: &CrdtOp,
        owner: Option<String>,
        targets: Vec<String>,
        door: Option<(u64, Zeroizing<[u8; 32]>)>,
        local_device: &str,
        opened: Option<i64>,
    ) -> Option<String> {
        let Ok(op_json) = serde_json::to_string(op) else { return None };
        let mut dropped = None;
        let pending = &mut self.stored.pending;
        if pending.len() >= PENDING_CAP && !pending.contains_key(server_id) {
            let victim = pending
                .iter()
                .min_by_key(|(_, p)| (p.reached.is_empty(), p.since_ms))
                .map(|(sid, _)| sid.clone());
            if let Some(victim) = victim {
                pending.remove(&victim);
                dropped = Some(victim);
            }
        }
        pending.insert(
            server_id.to_string(),
            PendingLeave {
                op_json: op_json.clone(),
                owner,
                targets,
                reached: BTreeSet::new(),
                door: door.map(|(n, secret)| HeldDoor { n, secret: hex::encode(secret.as_slice()) }),
                since_ms: now_ms(),
                left_hlc: Some(op.hlc.clone()),
            },
        );
        self.probes.remove(server_id);
        // A span from before asks were recorded names no ask: our own leave is all we know.
        let opened = opened.filter(|at| *at > 0).unwrap_or(i64::try_from(op.hlc.physical_ms).unwrap_or(i64::MAX));
        let (closer, opened) = self.closer_with(server_id, &op.hlc, Some(opened));
        // A sibling's newer leave already held stays the newest one: a rejoin's ask is
        // stamped past it, and past a removal held too.
        let held = self.stored.left.get(server_id);
        let at_ms = held.map_or(0, |m| m.at_ms).max(op.hlc.physical_ms);
        let removal_json = held.map(|m| m.removal_json.clone()).unwrap_or_default();
        let (op_json, from) = match held {
            Some(mark) if mark.leave_ms().is_some_and(|ms| ms > op.hlc.physical_ms) => (mark.op_json.clone(), mark.from.clone()),
            _ => (op_json, local_device.to_string()),
        };
        self.keep_left(server_id, LeftMark { op_json, from, at_ms, closer, opened, removal_json });
        self.save();
        dropped
    }

    /// An own device told us our identity left `server_id` ([`own_leave`] passed).
    /// `opened`: the ask of the newest membership of ours we know of, when we know one.
    pub(crate) fn note_left(&mut self, server_id: &str, op: &CrdtOp, from: &str, opened: Option<i64>) {
        let Ok(op_json) = serde_json::to_string(op) else { return };
        let (closer, opened) = self.closer_with(server_id, &op.hlc, opened);
        let held_ms = self.stored.left.get(server_id).and_then(LeftMark::leave_ms);
        match self.stored.left.get_mut(server_id) {
            Some(mark) if held_ms.is_some_and(|ms| ms >= op.hlc.physical_ms) => {
                if mark.closer == closer && mark.opened == opened {
                    return;
                }
                mark.closer = closer;
                mark.opened = opened;
            }
            held => {
                let (at_ms, removal_json) = held.map_or((0, String::new()), |m| (m.at_ms, std::mem::take(&mut m.removal_json)));
                let at_ms = at_ms.max(op.hlc.physical_ms);
                self.keep_left(server_id, LeftMark { op_json, from: from.to_string(), at_ms, closer, opened, removal_json });
            }
        }
        self.save();
    }

    /// Someone else removed our identity from `server_id` (a kick or ban) at `removal`,
    /// ending the membership ask `opened` began: a new ask names it and is stamped past it
    /// as for a leave of ours, so the live gate counts its stamp (`follows_leave`). `op`, the
    /// signed op itself when we hold it, is kept for a join to fold in. `from`: our device
    /// that heard it.
    pub(crate) fn note_removed(&mut self, server_id: &str, removal: &HlcTimestamp, op: Option<&CrdtOp>, from: &str, opened: Option<i64>) {
        let opened = opened.filter(|at| *at > 0).unwrap_or(i64::try_from(removal.physical_ms).unwrap_or(i64::MAX));
        let (closer, opened) = self.closer_with(server_id, removal, Some(opened));
        let op_json = op
            .filter(|op| op.hlc == *removal)
            .and_then(|op| serde_json::to_string(op).ok())
            .filter(|json| json.len() <= REMOVAL_OP_MAX);
        match self.stored.left.get_mut(server_id) {
            Some(mark) => {
                let at_ms = mark.at_ms.max(removal.physical_ms);
                // The newest closing op held is the one a stale membership has not heard.
                let newer = op_json.filter(|_| mark.removal().is_none_or(|held| held.hlc < *removal));
                if mark.closer == closer && mark.opened == opened && mark.at_ms == at_ms && newer.is_none() {
                    return;
                }
                mark.closer = closer;
                mark.opened = opened;
                mark.at_ms = at_ms;
                if let Some(json) = newer {
                    mark.removal_json = json;
                }
            }
            None => {
                let removal_json = op_json.unwrap_or_default();
                let mark = LeftMark { from: from.to_string(), at_ms: removal.physical_ms, closer, opened, removal_json, ..Default::default() };
                self.keep_left(server_id, mark);
            }
        }
        self.trim_removals();
        self.save();
    }

    /// Drops the oldest kept closing ops until the book's fit `REMOVAL_BOOK_MAX`.
    fn trim_removals(&mut self) {
        let mut total: usize = self.stored.left.values().map(|m| m.removal_json.len()).sum();
        while total > REMOVAL_BOOK_MAX {
            let oldest = self
                .stored
                .left
                .iter()
                .filter_map(|(sid, m)| m.removal().map(|op| (op.hlc, sid.clone())))
                .min()
                .map(|(_, sid)| sid);
            let Some(mark) = oldest.and_then(|sid| self.stored.left.get_mut(&sid)) else { break };
            total -= std::mem::take(&mut mark.removal_json).len();
        }
    }

    /// What ended our identity's membership of `state`, as its fold closed the last span,
    /// noted before the state is torn down with the op that closed it when the log holds
    /// it; nothing when the fold names no exact closer. `local_device`: this device.
    pub(crate) fn note_torn_down(&mut self, state: &crate::crdt::server_state::ServerState, local_master: &str, local_device: &str) {
        let Some(closer) = state.left_by(local_master).cloned() else { return };
        let op = state.op_log.iter().rev().find(|op| {
            op.hlc == closer
                && matches!(&op.payload, CrdtPayload::MemberRemoved { peer_id, .. } | CrdtPayload::MemberBanned { peer_id, .. }
                    if crate::crdt::resolve_identity(peer_id) == local_master)
        });
        self.note_removed(&state.server_id, &closer, op, local_device, opened_by(Some(state), local_master));
    }

    /// The closer and opening ask `server_id`'s mark holds once it hears of `leave`.
    fn closer_with(&self, server_id: &str, leave: &HlcTimestamp, opened: Option<i64>) -> (Option<HlcTimestamp>, i64) {
        let held = self.stored.left.get(server_id);
        let opened = held.map_or(0, |m| m.opened).max(opened.unwrap_or(0));
        (first_leave_since(held.and_then(LeftMark::closer), leave, opened), opened)
    }

    fn keep_left(&mut self, server_id: &str, mark: LeftMark) {
        let left = &mut self.stored.left;
        if left.len() >= LEFT_CAP && !left.contains_key(server_id) {
            let mut per_device: HashMap<&str, usize> = HashMap::new();
            for mark in left.values() {
                *per_device.entry(mark.from.as_str()).or_default() += 1;
            }
            let busiest = per_device.into_iter().max_by_key(|(d, n)| (*n, d.to_string())).map(|(d, _)| d.to_string());
            let victim = left
                .iter()
                .filter(|(_, m)| Some(&m.from) == busiest.as_ref())
                .min_by_key(|(_, m)| m.at_ms)
                .map(|(sid, _)| sid.clone());
            if let Some(victim) = victim {
                left.remove(&victim);
            }
        }
        left.insert(server_id.to_string(), mark);
    }

    /// Our identity's newest leave of `server_id` we hold, for a join of it to fold in.
    pub(crate) fn left_op(&self, server_id: &str) -> Option<CrdtOp> {
        let mark = self.stored.left.get(server_id)?;
        match crate::crdt::operations::read_op(&mark.op_json) {
            crate::crdt::operations::ReadOp::Op(op) => Some(op),
            _ => None,
        }
    }

    /// The ops a join of `server_id` folds in: our identity's newest leave and the op that
    /// closed our last membership, so a membership from before either answers no join.
    pub(crate) fn closing_ops(&self, server_id: &str) -> Vec<CrdtOp> {
        let removal = self.stored.left.get(server_id).and_then(LeftMark::removal);
        let mut ops: Vec<CrdtOp> = self.left_op(server_id).into_iter().chain(removal).collect();
        ops.dedup_by(|a, b| a.hlc == b.hlc && a.author == b.author);
        ops
    }

    /// What a new ask to join `server_id` names and is stamped past.
    pub(crate) fn ask_floor(&self, server_id: &str) -> AskFloor {
        let Some(mark) = self.stored.left.get(server_id) else { return AskFloor::default() };
        let follows = mark.closer();
        let past_ms = follows.as_ref().map(|c| c.physical_ms).into_iter().chain([mark.at_ms]).max();
        AskFloor { follows, past_ms }
    }

    /// A join of `server_id` holds us a member past our leave: the leave is history.
    pub(crate) fn forget_left(&mut self, server_id: &str) {
        if self.stored.left.remove(server_id).is_some() {
            self.save();
        }
    }

    /// We are a member of `server_id` again: a leave from before never needs to land.
    pub(crate) fn drop_pending(&mut self, server_id: &str) {
        self.probes.remove(server_id);
        if self.stored.pending.remove(server_id).is_some() {
            self.save();
        }
    }

    /// The owner our pending leave of `server_id` names deleted the server, or removed or
    /// banned us: nobody there needs our leave any more. Only that owner's signed op ends it.
    pub(crate) fn owner_closed(&mut self, server_id: &str, op_json: &str, local_master: &str) -> bool {
        let Some(pending) = self.stored.pending.get(server_id) else { return false };
        let (Some(owner), Some(left)) = (pending.owner.clone(), pending.left_hlc()) else { return false };
        let crate::crdt::operations::ReadOp::Op(op) = crate::crdt::operations::read_op(op_json) else { return false };
        if !closed_by_owner(&op, server_id, &owner, local_master, &left) {
            return false;
        }
        hollow_log!("[HOLLOW-CRDT] The owner of {server_id} closed it to us: our leave needs no landing");
        self.drop_pending(server_id);
        true
    }

    /// A device of the owner answered one of our asks of `server_id`: when its answer shows
    /// our membership ended at or after our leave, or the server closed to us, the leave
    /// landed. Any other answer, or none, leaves it on its way.
    pub(crate) fn on_answer(&mut self, server_id: &str, ops_json: &str, nonce: Option<u64>, sender: &str, local_master: &str) -> bool {
        let Some(pending) = self.stored.pending.get(server_id) else { return false };
        let (Some(owner), Some(left)) = (pending.owner.as_deref(), pending.left_hlc()) else { return false };
        let asked = self.probes.get(server_id).is_some_and(|p| nonce.is_some_and(|n| p.nonces.contains(&n)));
        if !asked || super::resolver::is_revoked(sender) || super::resolver::resolve(sender) != owner {
            return false;
        }
        let ops = crate::crdt::operations::parse_ops_tolerant(ops_json).ops;
        let landed = ops.iter().any(|op| closed_by_owner(op, server_id, owner, local_master, &left))
            || ends_us_since(&ops, server_id, local_master, &left);
        if landed {
            hollow_log!("[HOLLOW-CRDT] The owner of {server_id} holds our leave");
            self.drop_pending(server_id);
        }
        landed
    }

    /// The join of `server_id` our leave waited on landed: leave it once the loop is free.
    pub(crate) fn leave_on_landing(&mut self, server_id: &str) {
        if !self.on_landing.iter().any(|s| s == server_id) {
            self.on_landing.push(server_id.to_string());
        }
    }

    /// The leaves owed to joins that landed after them, those `ready` passes (a server
    /// still held, no join of it under way); the rest are owed no more.
    pub(crate) fn take_landed(&mut self, ready: impl Fn(&str) -> bool) -> Vec<String> {
        if self.on_landing.is_empty() {
            return Vec::new();
        }
        std::mem::take(&mut self.on_landing).into_iter().filter(|s| ready(s)).collect()
    }

    /// Whether a leave of ours still holds `server_id`'s room.
    pub(crate) fn holds_room(&self, server_id: &str) -> bool {
        self.stored.pending.contains_key(server_id)
    }

    /// The rooms our pending leaves hold, to join on every connect.
    pub(crate) fn rooms(&self) -> Vec<String> {
        self.stored.pending.keys().cloned().collect()
    }

    /// The doors our pending leaves prove, for the socket.
    pub(crate) fn doors(&self) -> Vec<(String, u64, Zeroizing<[u8; 32]>)> {
        self.stored
            .pending
            .iter()
            .filter_map(|(sid, p)| {
                let door = p.door.as_ref()?;
                let bytes = Zeroizing::new(hex::decode(&door.secret).ok()?);
                let secret: [u8; 32] = bytes.as_slice().try_into().ok()?;
                Some((sid.clone(), door.n, Zeroizing::new(secret)))
            })
            .collect()
    }

    /// Hand every pending leave on: once to each other member device we can reach now
    /// (one we hold no session with gets a copy parked behind a key exchange), and to the
    /// owner's devices with an ask whether it holds it, again whenever one comes online
    /// and on a backoff. Returns the rooms whose leave landed or was given up.
    pub(crate) fn drive(&mut self, olm: &OlmManager, ws_room_peers: &WsRoomPeers, ws_cmd_tx: &WsCmdTx) -> Vec<String> {
        if self.stored.pending.is_empty() {
            self.probes.clear();
            return Vec::new();
        }
        let now = now_ms();
        self.parked.retain(|_, t| t.elapsed() < ASK_GAP);
        // One pass over who is online, by identity, for every leave and target below.
        let mut online: HashMap<String, Vec<String>> = HashMap::new();
        for device in ws_room_peers.values().flatten() {
            if super::resolver::is_bare_master(device) || super::resolver::is_revoked(device) {
                continue;
            }
            let held = online.entry(super::resolver::resolve(device)).or_default();
            if !held.contains(device) {
                held.push(device.clone());
            }
        }
        let mut done = Vec::new();
        let mut changed = false;
        for (sid, pending) in self.stored.pending.iter_mut() {
            // Nothing for a server the relay refuses leaves at all: handing it now would
            // count devices as reached that never got it.
            if super::relay_denial::denied(sid) {
                continue;
            }
            if now.saturating_sub(pending.since_ms) > PATIENCE_MS {
                hollow_log!("[HOLLOW-CRDT] Gave up handing on our leave of {sid}");
                done.push(sid.clone());
                continue;
            }
            let msg = HavenMessage::CrdtOpBroadcast { server_id: sid.clone(), op_json: pending.op_json.clone() };
            let Some(json) = super::olm_lane::carried_json(&msg) else { continue };
            if let Some(owner) = &pending.owner {
                let devices = online.get(owner).cloned().unwrap_or_default();
                let probe = self.probes.entry(sid.clone()).or_insert_with(Probe::new);
                let back = devices.iter().any(|d| !probe.seen.contains(d));
                probe.seen = devices.clone();
                if !devices.is_empty() && (back || Instant::now() >= probe.next) {
                    let mut salt = [0u8; 8];
                    let _ = getrandom::fill(&mut salt);
                    let nonce = u64::from_le_bytes(salt);
                    if probe.nonces.len() >= PROBE_NONCES {
                        probe.nonces.pop_front();
                    }
                    probe.nonces.push_back(nonce);
                    let ask = super::olm_lane::carried_json(&ask_owner(sid, nonce));
                    for device in &devices {
                        // The op first: the owner reads it before it answers the ask.
                        super::olm_lane::carry_json(ws_cmd_tx, device, None, json.clone(), super::olm_lane::NoSession::Queue);
                        if let Some(ask) = &ask {
                            super::olm_lane::carry_json(ws_cmd_tx, device, None, ask.clone(), super::olm_lane::NoSession::Queue);
                        }
                    }
                    probe.next = Instant::now() + probe.gap;
                    probe.gap = (probe.gap * 2).min(PROBE_GAP_MAX);
                    if pending.reached.insert(owner.clone()) {
                        hollow_log!("[HOLLOW-CRDT] Handed our leave of {sid} to its owner");
                        changed = true;
                    }
                }
            }
            let open: Vec<String> = pending
                .targets
                .iter()
                .filter(|t| !pending.reached.contains(*t) && pending.owner.as_ref() != Some(*t))
                .cloned()
                .collect();
            for target in open {
                for device in online.get(&target).into_iter().flatten() {
                    if olm.has_session(device) {
                        super::olm_lane::carry_json(ws_cmd_tx, device, None, json.clone(), super::olm_lane::NoSession::Queue);
                        if pending.reached.insert(target.clone()) {
                            hollow_log!("[HOLLOW-CRDT] Handed our leave of {sid} to {target}");
                            changed = true;
                        }
                    } else if !self.parked.contains_key(device) {
                        self.parked.insert(device.clone(), Instant::now());
                        super::olm_lane::carry_json(ws_cmd_tx, device, None, json.clone(), super::olm_lane::NoSession::Queue);
                    }
                }
            }
            if pending.landed() {
                done.push(sid.clone());
            }
        }
        for sid in &done {
            self.stored.pending.remove(sid);
            self.probes.remove(sid);
            changed = true;
        }
        if changed {
            self.save();
        }
        done
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn book() -> LeaveBook {
        LeaveBook {
            stored: Stored::default(),
            parked: HashMap::new(),
            probes: HashMap::new(),
            on_landing: Vec::new(),
            db_path: String::new(),
            db_passphrase: String::new(),
            saves: 0,
            written: Arc::new(Mutex::new(0)),
        }
    }

    fn mark(from: &str, at_ms: u64) -> LeftMark {
        LeftMark { op_json: String::new(), from: from.to_string(), at_ms, ..Default::default() }
    }

    /// R-CR-19: the leaves owed on landing go once, and only for a server still held
    /// with no join of it under way.
    #[test]
    fn a_leave_owed_on_landing_goes_once_and_only_when_ready() {
        let mut b = book();
        b.leave_on_landing("s");
        b.leave_on_landing("s");
        b.leave_on_landing("gone");
        assert_eq!(b.take_landed(|sid| sid == "s"), vec!["s".to_string()], "a leave owed on landing went twice or not at all");
        assert!(b.take_landed(|_| true).is_empty(), "a leave owed on landing stayed owed after it went");
    }

    /// A full book of left marks gives up one of the device that told us the most,
    /// whatever the age of the others' marks.
    #[test]
    fn a_full_left_book_evicts_from_the_busiest_device() {
        let mut b = book();
        b.stored.left.insert("quiet-old".into(), mark("quiet", 1));
        for i in 0..LEFT_CAP - 1 {
            b.stored.left.insert(format!("loud-{i:04}"), mark("loud", 100 + i as u64));
        }
        b.keep_left("new", mark("quiet", 10_000));
        assert_eq!(b.stored.left.len(), LEFT_CAP);
        assert!(b.stored.left.contains_key("quiet-old"), "the quiet device's old mark stays");
        assert!(!b.stored.left.contains_key("loud-0000"), "the busiest device's oldest mark goes");
    }

    /// A hand-off never lands a leave while an owner can answer for it; without one,
    /// every other member handed the op is the most there is.
    #[test]
    fn a_leave_lands_on_the_owners_word_alone() {
        let mut p = PendingLeave { owner: Some("o".into()), targets: vec!["o".into(), "x".into()], ..Default::default() };
        p.reached.extend(["o".to_string(), "x".to_string()]);
        assert!(!p.landed(), "an owner handed the op is not an owner holding it");
        let mut ownerless = PendingLeave { targets: vec!["x".into(), "y".into()], ..Default::default() };
        ownerless.reached.insert("x".into());
        assert!(!ownerless.landed());
        ownerless.reached.insert("y".into());
        assert!(ownerless.landed());
    }

    fn signed(tag: u8, ms: u64, payload: CrdtPayload) -> CrdtOp {
        signed_in("S", tag, ms, payload)
    }

    fn signed_in(sid: &str, tag: u8, ms: u64, payload: CrdtPayload) -> CrdtOp {
        let (kp, id, pk) = crate::crdt::testkeys::keys(tag);
        let mut op = CrdtOp {
            server_id: sid.into(),
            hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: id.clone() },
            author: id,
            payload,
            auth: None,
            dev: None,
        };
        op.sign(&kp, &pk);
        op
    }

    /// Our leave of S, made at 1000, waiting on owner 1's word; we asked with nonce 7.
    fn waiting(us: &str) -> (LeaveBook, CrdtOp) {
        let leave = signed(2, 1_000, CrdtPayload::MemberRemoved { peer_id: us.into(), seen: None });
        let mut b = book();
        b.stored.pending.insert(
            "S".into(),
            PendingLeave {
                op_json: serde_json::to_string(&leave).unwrap(),
                owner: Some(crate::crdt::testkeys::keys(1).1),
                left_hlc: Some(leave.hlc.clone()),
                ..Default::default()
            },
        );
        let mut probe = Probe::new();
        probe.nonces.push_back(7);
        b.probes.insert("S".into(), probe);
        (b, leave)
    }

    /// Only the owner's answer to our own ask lands a leave, and only when it ends our
    /// membership at or after the leave, or closes the server to us.
    #[test]
    fn only_the_owners_answer_to_our_ask_lands_a_leave() {
        let owner = crate::crdt::testkeys::keys(1).1;
        let us = crate::crdt::testkeys::keys(2).1;
        let x = crate::crdt::testkeys::keys(3).1;
        let json = |ops: &[&CrdtOp]| serde_json::to_string(ops).unwrap();
        let (mut b, leave) = waiting(&us);
        let notice = json(&[&leave]);
        assert!(!b.on_answer("S", &notice, Some(8), &owner, &us), "an answer to no ask of ours");
        assert!(!b.on_answer("S", &notice, None, &owner, &us), "an answer to no ask at all");
        assert!(!b.on_answer("S", &notice, Some(7), &x, &us), "a member who is not the owner");
        assert!(!b.on_answer("T", &notice, Some(7), &owner, &us), "another server's answer");
        assert!(!b.on_answer("S", "[]", Some(7), &owner, &us), "a member's answer: the owner still counts us");
        let older = signed(1, 500, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        assert!(!b.on_answer("S", &json(&[&older]), Some(7), &owner, &us), "a removal from before our leave");
        let other = signed(1, 2_000, CrdtPayload::MemberRemoved { peer_id: x.clone(), seen: None });
        assert!(!b.on_answer("S", &json(&[&other]), Some(7), &owner, &us), "someone else's removal");
        let mut forged = leave.clone();
        forged.hlc.physical_ms += 1;
        assert!(!b.on_answer("S", &json(&[&forged]), Some(7), &owner, &us), "a removal its signature does not cover");
        let elsewhere = signed_in("T", 2, 1_000, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        assert!(!b.on_answer("S", &json(&[&elsewhere]), Some(7), &owner, &us), "a removal from another server");
        assert!(b.stored.pending.contains_key("S"));
        assert!(b.on_answer("S", &json(&[&other, &leave]), Some(7), &owner, &us), "the owner's notice of our leave");
        assert!(!b.stored.pending.contains_key("S"), "a leave the owner holds stays pending");

        let (mut b, _) = waiting(&us);
        let ban = signed(1, 1_500, CrdtPayload::MemberBanned { peer_id: us.clone(), seen: None });
        assert!(b.on_answer("S", &json(&[&ban, &older]), Some(7), &owner, &us), "the owner's ban of us closes the server to us");
        let (mut b, _) = waiting(&us);
        let deleted = signed(1, 900, CrdtPayload::ServerDeleted { deleted_at: 900 });
        assert!(b.on_answer("S", &json(&[&deleted]), Some(7), &owner, &us), "the owner's deletion closes it");
    }

    /// a15-kick: a removal by someone else is named and stamped past like a leave of ours
    /// (members fold it like one), and a leave of ours heard afterwards keeps its op.
    #[test]
    fn a_new_ask_names_the_removal_that_ended_our_membership() {
        let us = crate::crdt::testkeys::keys(2).1;
        let leave = |ms: u64| signed(2, ms, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        let kick = |ms: u64| HlcTimestamp { physical_ms: ms, counter: 4, actor: crate::crdt::testkeys::keys(1).1 };
        let floor = |b: &LeaveBook| {
            let f = b.ask_floor("S");
            (f.follows.map(|c| c.physical_ms), f.past_ms)
        };
        let mut b = book();
        b.note_removed("S", &kick(2_000), None, "dev-a", Some(1_500));
        assert_eq!(b.ask_floor("S"), AskFloor { follows: Some(kick(2_000)), past_ms: Some(2_000) }, "the kick is named exactly");
        assert!(b.left_op("S").is_none(), "a removal is no leave of ours");
        assert!(b.closing_ops("S").is_empty(), "no op held, none to fold in");
        b.note_left("S", &leave(1_900), "dev-b", None);
        assert_eq!(floor(&b), (Some(1_900), Some(2_000)), "a sibling's leave before the kick ended the membership first");
        assert_eq!(b.left_op("S").map(|op| op.hlc.physical_ms), Some(1_900), "the leave of ours is kept beside the kick");
        b.note_removed("S", &kick(2_000), None, "dev-c", Some(1_500));
        assert_eq!(floor(&b), (Some(1_900), Some(2_000)), "the same kick heard again replaced the leave that ended the membership first");
        b.note_removed("S", &kick(3_000), None, "dev-a", Some(2_500));
        assert_eq!(b.ask_floor("S"), AskFloor { follows: Some(kick(3_000)), past_ms: Some(3_000) }, "a kick after a rejoin ends that membership");
        b.begin("S", &leave(2_900), None, Vec::new(), None, "dev-a", Some(2_500));
        assert_eq!(floor(&b), (Some(2_900), Some(3_000)), "our own leave stays stamped behind a newer kick");
        assert_eq!(b.left_op("S").map(|op| op.hlc.physical_ms), Some(2_900));
        b.forget_left("S");
        assert_eq!(b.ask_floor("S"), AskFloor::default());
    }

    /// a15-kick fix round: the op that closed our membership is kept for a join to fold
    /// in beside our own leave, the newest one wins, a rewrite of the mark by a leave of
    /// ours keeps it, and an oversized one keeps only its clock.
    #[test]
    fn a_kick_is_kept_for_a_join_to_fold_in() {
        let us = crate::crdt::testkeys::keys(2).1;
        let kick = |ms: u64| signed(1, ms, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        let leave = |ms: u64| signed(2, ms, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        let held = |b: &LeaveBook| b.closing_ops("S").iter().map(|op| (op.author.clone(), op.hlc.physical_ms)).collect::<Vec<_>>();
        let kicker = crate::crdt::testkeys::keys(1).1;
        let mut b = book();
        let first = kick(2_000);
        let other = kick(2_500);
        b.note_removed("S", &first.hlc, Some(&other), "dev-a", Some(1_500));
        assert!(held(&b).is_empty(), "an op that is not the named closer is kept");
        b.note_removed("S", &first.hlc, Some(&first), "dev-a", Some(1_500));
        assert_eq!(held(&b), [(kicker.clone(), 2_000)], "the kick is kept to fold into a join");
        let second = kick(3_000);
        b.note_removed("S", &second.hlc, Some(&second), "dev-a", Some(2_500));
        assert_eq!(held(&b), [(kicker.clone(), 3_000)], "the newer kick replaces the older one");
        b.note_removed("S", &first.hlc, Some(&first), "dev-a", Some(1_500));
        assert_eq!(held(&b), [(kicker.clone(), 3_000)], "an older kick heard late replaced the newer one");
        b.begin("S", &leave(3_100), None, Vec::new(), None, "dev-a", Some(2_900));
        assert_eq!(held(&b), [(us.clone(), 3_100), (kicker.clone(), 3_000)], "our own leave dropped the kick");
        b.note_left("S", &leave(3_200), "dev-b", Some(2_900));
        assert_eq!(held(&b), [(us.clone(), 3_200), (kicker.clone(), 3_000)], "a sibling's leave dropped the kick");
        b.forget_left("S");
        assert!(b.closing_ops("S").is_empty());

        let seen = Some(Box::new(crate::crdt::operations::SeenGrants {
            base: None,
            ops: (0..3_000).map(|i| format!("{i:032x}")).collect(),
            before: None,
        }));
        let big = signed(1, 4_000, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen });
        assert!(serde_json::to_string(&big).unwrap().len() > REMOVAL_OP_MAX, "precondition: an oversized op");
        b.note_removed("S", &big.hlc, Some(&big), "dev-a", Some(3_500));
        assert!(b.closing_ops("S").is_empty(), "an oversized op was kept");
        assert_eq!(b.ask_floor("S").follows, Some(big.hlc), "its clock is still named");
    }

    /// a15-kick fix round: a teardown notes the closer its fold holds, keeps that op, and
    /// names this device as the one that heard it (eviction fairness), never the master.
    #[test]
    fn a_teardown_notes_the_kick_and_this_device() {
        let (kp, owner, pk) = crate::crdt::testkeys::keys(1);
        let (mut s, founding) = crate::crdt::server_state::ServerState::found("S".into(), owner, kp, pk);
        let sid = s.server_id.clone();
        let (us_kp, us, _) = crate::crdt::testkeys::keys(2);
        let t = founding.hlc.physical_ms;
        let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &us_kp);
        let admit = signed_in(&sid, 1, t + 2, CrdtPayload::MemberAdded { peer_id: us.clone(), display_name: "j".into(), follow: None, ask: Some(ask) });
        let kick = signed_in(&sid, 1, t + 10, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        s.ingest_remote(&[admit, kick.clone()]);
        assert!(!s.is_member(&us) && s.left_by(&us) == Some(&kick.hlc), "precondition: the fold closed our span with the kick");
        let mut b = book();
        b.note_torn_down(&s, &us, "dev-x");
        assert_eq!(b.stored.left[&sid].from, "dev-x", "the kick is noted as heard by our master, not this device");
        assert_eq!(b.ask_floor(&sid).follows, Some(kick.hlc.clone()));
        assert_eq!(b.closing_ops(&sid).iter().map(|op| op.hlc.clone()).collect::<Vec<_>>(), [kick.hlc], "the kick op is not kept");
    }

    /// Re-review (a15-kick option A): a kick from a clock 60 s ahead of ours stamps our
    /// rejoin past it, so the ask leads our wall clock, yet it names no kick (a 0.14.0
    /// replica keeps an ask3 unread): it is the 0.14.0 ask, stamped past the kick. The
    /// sealed request still names the kick for the live gate (`AskFloor::follows`).
    #[test]
    fn a_kicked_rejoin_with_a_lead_reads_on_0140() {
        let (kp, us, _) = crate::crdt::testkeys::keys(2);
        let now = crate::crdt::hlc::wall_clock_ms();
        let kick = HlcTimestamp { physical_ms: now + 60_000, counter: 1, actor: crate::crdt::testkeys::keys(1).1 };
        let mut b = book();
        b.note_removed("S", &kick, None, "dev-a", Some(1));
        let floor = b.ask_floor("S");
        assert_eq!(floor.follows, Some(kick.clone()), "the request names the kick for the live gate");
        let at = crate::node::sync_handler::ask_stamp(floor.past_ms);
        let key = crate::node::sealed_box::key_to_text(&[7; 32]);
        let ask = crate::crdt::operations::JoinAsk::sign_rejoin("S", at, Some(&key), floor.follows.as_ref(), crate::node::types::now_ms(), &kp).unwrap();
        assert!(ask.at > kick.physical_ms as i64, "the rejoin is not stamped past the kick");
        assert!(ask.reads_as_0140("S", &us), "a 0.14.0 replica cannot read a rejoin after a kick");
    }

    /// Re-review: the kept closing ops of the whole book fit a budget; past it the oldest
    /// lose their op and keep their clock.
    #[test]
    fn the_kept_kicks_fit_the_books_budget() {
        let us = crate::crdt::testkeys::keys(2).1;
        let mut b = book();
        let size = serde_json::to_string(&signed_in("S0", 1, 1_000, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None })).unwrap().len();
        let n = REMOVAL_BOOK_MAX / size + 4;
        for i in 0..n {
            let sid = format!("S{i}");
            let kick = signed_in(&sid, 1, 1_000 + i as u64, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
            b.note_removed(&sid, &kick.hlc, Some(&kick), "dev-a", Some(1));
        }
        let total: usize = b.stored.left.values().map(|m| m.removal_json.len()).sum();
        assert!(total <= REMOVAL_BOOK_MAX, "the kept kicks weigh {total} bytes");
        assert_eq!(b.closing_ops(&format!("S{}", n - 1)).len(), 1, "the newest kick lost its op");
        assert!(b.closing_ops("S0").is_empty(), "the oldest kick kept its op past the budget");
        assert_eq!(b.ask_floor("S0").follows.map(|c| c.physical_ms), Some(1_000), "the oldest kick's clock was dropped");
    }

    /// F2 of the w2-d re-check: a new ask names the leave members' folds end our membership
    /// at (the first one at or past the ask that opened it, whichever device made it) and is
    /// stamped past the newest leave we hold. A leave from an earlier membership, or one a
    /// sibling's rejoin came before, moves the named leave as the fold would.
    #[test]
    fn a_new_ask_names_the_leave_that_ended_our_membership() {
        let us = crate::crdt::testkeys::keys(2).1;
        let leave = |ms: u64| signed(2, ms, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None });
        let floor = |b: &LeaveBook| {
            let f = b.ask_floor("S");
            (f.follows.map(|c| c.physical_ms), f.past_ms)
        };
        let mut b = book();
        b.begin("S", &leave(1_000), None, Vec::new(), None, "dev-a", Some(900));
        assert_eq!(floor(&b), (Some(1_000), Some(1_000)));
        b.note_left("S", &leave(1_005), "dev-b", None);
        assert_eq!(floor(&b), (Some(1_000), Some(1_005)), "a sibling's later leave of the same membership changes no name");
        b.note_left("S", &leave(995), "dev-b", None);
        assert_eq!(floor(&b), (Some(995), Some(1_005)), "a sibling's earlier leave of it ended it first");
        b.note_left("S", &leave(850), "dev-b", None);
        assert_eq!(floor(&b), (Some(995), Some(1_005)), "a leave from before the ask that opened it ended an earlier one");
        b.note_left("S", &leave(1_200), "dev-b", Some(1_200));
        assert_eq!(floor(&b), (Some(1_200), Some(1_200)), "a leave after a sibling's rejoin ends that membership");
        b.forget_left("S");
        assert_eq!(b.ask_floor("S"), AskFloor::default());

        // A member that still holds the server names its membership's ask with the leave.
        let mut b = book();
        b.note_left("S", &leave(700), "dev-b", None);
        b.note_left("S", &leave(1_100), "dev-b", Some(1_000));
        assert_eq!(floor(&b), (Some(1_100), Some(1_100)), "the first leave of a newer membership");

        // Our own leave of a span saved before asks were kept names itself.
        let mut b = book();
        b.note_left("S", &leave(500), "dev-b", None);
        b.begin("S", &leave(1_000), None, Vec::new(), None, "dev-a", Some(0));
        assert_eq!(floor(&b), (Some(1_000), Some(1_000)));

        // A book saved before the named leave was kept names its newest leave, and learns.
        let old = format!(r#"{{"left":{{"S":{{"op_json":{},"from":"dev-b","at_ms":1000}}}}}}"#, serde_json::to_string(&serde_json::to_string(&leave(1_000)).unwrap()).unwrap());
        let mut b = book();
        b.stored = serde_json::from_str(&old).expect("an old book loads");
        assert_eq!(floor(&b), (Some(1_000), Some(1_000)));
        b.note_left("S", &leave(990), "dev-b", None);
        assert_eq!(floor(&b), (Some(990), Some(1_000)));
    }

    /// Only the recorded owner's own signed deletion, or its removal or ban of us, ends a
    /// pending leave, whoever hands it on.
    #[test]
    fn only_the_owner_closes_a_pending_leave() {
        let us = crate::crdt::testkeys::keys(2).1;
        let x = crate::crdt::testkeys::keys(3).1;
        let closes = |op: CrdtOp| waiting(&us).0.owner_closed("S", &serde_json::to_string(&op).unwrap(), &us);
        assert!(!closes(signed(3, 900, CrdtPayload::ServerDeleted { deleted_at: 900 })), "a member's deletion");
        assert!(!closes(signed(3, 900, CrdtPayload::MemberBanned { peer_id: us.clone(), seen: None })), "a member's ban");
        assert!(!closes(signed(1, 900, CrdtPayload::MemberRemoved { peer_id: x.clone(), seen: None })), "the owner removing someone else");
        assert!(!closes(signed(1, 900, CrdtPayload::ServerRenamed { new_name: "n".into() })), "an op that closes nothing");
        assert!(!closes(signed(1, 900, CrdtPayload::MemberBanned { peer_id: us.clone(), seen: None })), "a ban from before our leave");
        assert!(!closes(signed_in("T", 1, 1_500, CrdtPayload::ServerDeleted { deleted_at: 900 })), "another server's deletion");
        let mut unsigned = signed(1, 900, CrdtPayload::ServerDeleted { deleted_at: 900 });
        unsigned.auth = None;
        assert!(!closes(unsigned), "an unsigned deletion");
        assert!(closes(signed(1, 900, CrdtPayload::ServerDeleted { deleted_at: 900 })));
        assert!(closes(signed(1, 1_001, CrdtPayload::MemberRemoved { peer_id: us.clone(), seen: None })));
        assert!(closes(signed(1, 1_500, CrdtPayload::MemberBanned { peer_id: us.clone(), seen: None })));
    }
}
