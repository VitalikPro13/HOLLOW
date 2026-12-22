//! HOL-SEC-286: the owner's word to a member its restore dropped. During a recovery hold
//! a member its own fold does not count cannot tell a settling that keeps it from one that
//! drops it, and a settling never reaches the members it drops (HOL-SEC-234). An owner
//! device on its own settled line tells it (`SettledOut`), proactively and on its ask
//! (`SettledAsk`); the member only ever LOSES its listing and posting by it, never its hold.

use std::cell::RefCell;
use std::collections::{BTreeSet, HashMap, HashSet, VecDeque};
use std::time::{Duration, Instant};

use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::crdt::operations::{CrdtOp, CrdtPayload, SettleStamp, MAX_SETTLE_DEVICES};
use crate::crdt::server_state::{Anchor, ServerState};
use crate::identity::native_identity::NativeKeypair;
use crate::storage::MessageStore;

use super::types::HavenMessage;

/// A notice past this, serialized, is dropped whole.
pub(crate) const MAX_NOTICE_BYTES: usize = 4096;
/// Devices one ask may name: a settling drops at most as many.
pub(crate) const MAX_ASK_DEVICES: usize = MAX_SETTLE_DEVICES;
const SIGNED: &str = "hollow-settled-out1\n";
const ROW: &str = "settled_out:";
const LEAVING: &str = "leave_pending:";
/// Proactive notices leave at this rate per second, so a large drop never bursts past
/// the relay's breaker.
const OUTBOX_PER_SEC: f64 = 16.0;
const OUTBOX_CAP: usize = 8192;
const ASK_FIRST: Duration = Duration::from_secs(if cfg!(test) { 3 } else { 30 });
const ASK_CEILING: Duration = Duration::from_secs(6 * 3600);
/// Owner devices one ask round reaches.
const ASK_FANOUT: usize = 8;
/// One answer per (asker master, server) this often.
const ANSWER_GAP: Duration = Duration::from_secs(600);
const ANSWERED_CAP: usize = 1024;
const ANSWERS_PER_MIN: u32 = 60;
const INBOX_CAP: usize = 256;
const LEAVE_RETRY: Duration = Duration::from_secs(30);

/// "The restore of `server` settled and `member` is not in it", signed by the owner
/// device that is on that settling's line.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SettledOutNotice {
    pub server: String,
    /// The dropped member's MASTER id.
    pub member: String,
    /// The settling's stamp, carrying the signer's own `SettleSig`.
    pub stamp: SettleStamp,
    /// Content id hex of the settling's checkpoint.
    pub settled: String,
    /// The signing owner device.
    pub device: String,
    #[serde(default)]
    pub at_ms: i64,
    #[serde(default)]
    pub sig: String,
}

impl SettledOutNotice {
    fn signed_bytes(&self) -> Vec<u8> {
        let fields = serde_json::to_string(&(&self.server, &self.member, self.stamp.id(), &self.settled, &self.device, self.at_ms)).unwrap_or_default();
        format!("{SIGNED}{fields}").into_bytes()
    }

    pub(crate) fn signed(server: &str, member: &str, stamp: &SettleStamp, settled: &str, device: &NativeKeypair, at_ms: i64) -> Self {
        let mut n = Self {
            server: server.to_string(),
            member: member.to_string(),
            stamp: stamp.signed_by(device),
            settled: settled.to_string(),
            device: device.peer_id(),
            at_ms,
            sig: String::new(),
        };
        n.sig = base64::engine::general_purpose::STANDARD.encode(device.sign(&n.signed_bytes()));
        n
    }

    fn sig_ok(&self) -> bool {
        verifies(&self.device, &self.signed_bytes(), &self.sig)
    }

    fn fits(&self) -> bool {
        serde_json::to_vec(self).is_ok_and(|b| b.len() <= MAX_NOTICE_BYTES)
    }
}

fn verifies(device: &str, msg: &[u8], sig: &str) -> bool {
    let Some(key) = crate::crypto::safety_number::pubkey_from_peer_id(device) else { return false };
    let Ok(raw) = base64::engine::general_purpose::STANDARD.decode(sig) else { return false };
    let Ok(raw) = <[u8; 64]>::try_from(raw.as_slice()) else { return false };
    let Ok(vk) = ed25519_dalek::VerifyingKey::from_bytes(&key) else { return false };
    vk.verify_strict(msg, &ed25519_dalek::Signature::from_bytes(&raw)).is_ok()
}

fn hex64(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit() && !b.is_ascii_uppercase())
}

fn server_shape(s: &str) -> bool {
    !s.is_empty() && s.len() <= 128 && s.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// Whether a recovery hold is open on `state` and its fold does not count `us` on its
/// own: the only state a notice may mark, an ask runs in and a leave is kept in.
pub(crate) fn in_question(state: &ServerState, us: &str) -> bool {
    state.in_recovery() && !state.counts_on_own(us)
}

/// The devices that opened `state`'s hold, each the anchored owner's as our own fold
/// placed it: a step-back's by the proof on the base it stepped back from, a part A
/// hold's every dropped device. `None` = fail closed: an opener we cannot name, or one
/// of another identity, which no owner's settling can speak for.
pub(crate) fn hold_openers(state: &ServerState) -> Option<Vec<String>> {
    let r = state.recovery.as_deref()?;
    let owner = state.anchor_owner()?;
    if r.keeps_fold() {
        if r.dropped.iter().any(|(m, _)| *m != owner) {
            return None;
        }
        let mut out: Vec<String> = r.dropped.iter().map(|(_, d)| d.clone()).collect();
        out.sort();
        out.dedup();
        return Some(out);
    }
    let owners = |o: &CrdtOp| (o.author == owner).then(|| o.proven_device().map(|d| vec![d.to_string()])).flatten();
    if let Some(op) = &r.base_op {
        return owners(op);
    }
    let id = r.base.as_deref()?;
    state
        .op_log
        .iter()
        .chain(state.stored.iter().map(|(o, _)| o))
        .filter(|o| matches!(o.payload, CrdtPayload::ServerCheckpoint { .. }))
        .find(|o| hex::encode(o.content_hash()) == id)
        .and_then(owners)
}

/// What judging a notice needs from the store, as closures so a test can drive it.
pub(crate) struct Views<'a> {
    /// `server_rosters::place`: the master the server's own view counts a device for.
    pub(crate) place: &'a dyn Fn(&str) -> Option<String>,
    /// Whether our held roster of the owner no longer counts a device (a removal, or a
    /// recovery that left it out of its new base).
    pub(crate) owner_removed: &'a dyn Fn(&str) -> bool,
}

/// DESIGN_286 section 4: the trigger of the hold the notice may mark, or why it is
/// dropped. Writes nothing.
pub(crate) fn judge(n: &SettledOutNotice, from: &str, state: Option<&ServerState>, us: &str, views: &Views<'_>) -> Result<u64, &'static str> {
    // 1. Shape.
    if !n.fits() {
        return Err("over 4 KiB");
    }
    if !server_shape(&n.server)
        || !crate::crdt::peer_id_shape(&n.member)
        || !crate::crdt::peer_id_shape(&n.device)
        || !hex64(&n.settled)
        || !n.stamp.well_formed()
        || n.stamp.devices.len() > MAX_SETTLE_DEVICES
    {
        return Err("malformed");
    }
    // 2. Addressed to us, from the device that signs.
    if n.member != us || from != n.device {
        return Err("not ours");
    }
    // 3. Ours to mark: a hold our fold does not count us in on our own.
    let Some(state) = state else { return Err("no such server") };
    if !in_question(state, us) {
        return Err("our fold counts us, or no hold is open");
    }
    // 4. Signer: an owner device the server's view counts, its signatures good.
    let owner = state.anchor_owner().ok_or("no owner")?;
    if state.anchor() == Anchor::Legacy {
        return Err("legacy server");
    }
    if super::resolver::is_bare_master(&n.device) || (views.place)(&n.device).as_deref() != Some(owner.as_str()) {
        return Err("signer is no counted owner device");
    }
    if !n.sig_ok() || !n.stamp.sigs.iter().any(|s| s.device == n.device && n.stamp.sig_verifies(s)) {
        return Err("bad signature");
    }
    // 5. Bound to this hold: every device that opened it, removed and named.
    if n.stamp.server != n.server {
        return Err("stamp of another server");
    }
    let openers = hold_openers(state).filter(|o| !o.is_empty()).ok_or("the hold's openers are unknown")?;
    if !openers.iter().all(|d| n.stamp.devices.contains(d) && (views.owner_removed)(d)) {
        return Err("the stamp does not drop the devices that opened our hold");
    }
    Ok(state.recovery.as_ref().map_or(0, |r| r.trigger_ms))
}

/// Whether a stored notice still marks `state`: the same hold it was judged against
/// (a recovery row never moves, R33-1), and our fold still does not count us.
pub(crate) fn applies(trigger: Option<u64>, state: &ServerState, us: &str) -> bool {
    trigger.is_some_and(|t| state.recovery.as_ref().is_some_and(|r| r.trigger_ms == t)) && in_question(state, us)
}

/// Whether our Leave of a server is KEPT: a hold is open, our fold does not count us on
/// our own and does not seat us either, so we cannot author a leave and the outcome
/// decides whether one goes or the server just drops. A member the hold's kept ops seat
/// (part A) writes its signed leave at once: right whether the settling keeps or drops it.
pub(crate) fn keeps_leave(state: Option<&ServerState>, us: &str) -> bool {
    state.is_some_and(|s| in_question(s, us) && !s.is_member(us))
}

#[derive(Serialize, Deserialize)]
struct Row {
    notice: SettledOutNotice,
    trigger_ms: u64,
}

tokio::task_local! {
    /// The servers with a kept leave (`leave_pending`) in this node: muted, unlisted.
    static KEPT: RefCell<HashSet<String>>;
}

/// Run a node loop with its own set of kept leaves ([`kept_leave`]).
pub(crate) fn with_kept_leaves<F: std::future::Future>(loop_: F) -> impl std::future::Future<Output = F::Output> {
    KEPT.scope(RefCell::new(HashSet::new()), loop_)
}

/// Whether our leave of `server` is kept: nothing of it is stored, shown or told.
pub(crate) fn kept_leave(server: &str) -> bool {
    KEPT.try_with(|k| k.borrow().contains(server)).unwrap_or(false)
}

fn set_kept(server: &str, on: bool) {
    let _ = KEPT.try_with(|k| {
        let mut k = k.borrow_mut();
        if on { k.insert(server.to_string()) } else { k.remove(server) }
    });
}

/// The stored marks for `server` as [`super::sync_handler::own_listing`] reads them,
/// straight from the rows (the app's read with the node down).
pub(crate) fn stored_marks(store: &MessageStore, server: &str, state: &ServerState, us: &str) -> super::sync_handler::ListingMarks {
    let trigger = store
        .load_setting(&format!("{ROW}{server}"))
        .ok()
        .flatten()
        .and_then(|j| serde_json::from_str::<Row>(&j).ok())
        .map(|r| r.trigger_ms);
    super::sync_handler::ListingMarks {
        settled_out: applies(trigger, state, us),
        leave_pending: leave_pending_in(store, server),
    }
}

/// Whether a kept leave of `server` is stored (a process with no event loop, the push fetch).
pub(crate) fn leave_pending_in(store: &MessageStore, server: &str) -> bool {
    store.load_setting(&format!("{LEAVING}{server}")).ok().flatten().is_some()
}

/// Every server with a kept leave stored: muted at the relay (push filters).
pub(crate) fn kept_leaves_in(store: &MessageStore) -> Vec<String> {
    store
        .load_settings_with_prefix(LEAVING)
        .unwrap_or_default()
        .into_iter()
        .filter_map(|(key, _)| key.strip_prefix(LEAVING).map(str::to_string))
        .collect()
}

/// TEST-ONLY: a stored notice row bound to the hold of `trigger_ms`.
#[cfg(test)]
pub(crate) fn store_row_for_test(store: &MessageStore, server: &str, trigger_ms: u64) {
    let stamp = SettleStamp { server: server.to_string(), parent: "cd".repeat(32), generation: 1, devices: vec!["d".into()], t_ms: 0, sigs: Vec::new() };
    let notice = SettledOutNotice { server: server.to_string(), member: String::new(), stamp, settled: String::new(), device: String::new(), at_ms: 0, sig: String::new() };
    store.save_setting(&format!("{ROW}{server}"), &serde_json::to_string(&Row { notice, trigger_ms }).unwrap()).unwrap();
}

/// The settlings on our base line, newest first: (stamp, settled checkpoint id).
pub(crate) type Line = std::sync::Arc<Vec<(SettleStamp, String)>>;

/// An outgoing notice waiting for its turn.
struct Outgoing {
    device: String,
    room: String,
    msg: HavenMessage,
}

struct AskClock {
    trigger: u64,
    next: Instant,
    gap: Duration,
    /// The newest join lock of the server we have seen while asking.
    lock: Option<u64>,
    /// When news last brought a round forward.
    reset: Option<Instant>,
}

/// A member's ask waiting for the event loop's tick, where on-screen and caught-up are known.
pub(crate) struct HeldAsk {
    pub(crate) from: String,
    pub(crate) server: String,
    pub(crate) devices: Vec<String>,
    pub(crate) admission: CrdtOp,
}

/// The node's notices: the rows it holds, its outbox, its asks and its answers.
#[derive(Default)]
pub(crate) struct Desk {
    loaded: bool,
    /// Server -> the hold trigger a stored notice is bound to.
    rows: HashMap<String, u64>,
    leaving: HashSet<String>,
    /// Kept leaves handed to the ordinary leave, and when: tried again at most every
    /// [`LEAVE_RETRY`] while the server stays.
    tried: HashMap<String, Instant>,
    outbox: VecDeque<Outgoing>,
    tokens: f64,
    refilled: Option<Instant>,
    asks: HashMap<String, AskClock>,
    inbox: VecDeque<HeldAsk>,
    /// (asker master, server) -> when we last answered it.
    answered: HashMap<(String, String), Instant>,
    /// Server -> (our base's content id, the settlings on its line), read once per base.
    lines: HashMap<String, ([u8; 32], Line)>,
    minute: Option<(Instant, u32)>,
}

impl Desk {
    /// The rows a previous run left, once per process.
    pub(crate) fn load(&mut self, store: &MessageStore) {
        if self.loaded {
            return;
        }
        self.loaded = true;
        for (key, json) in store.load_settings_with_prefix(ROW).unwrap_or_default() {
            if let (Some(sid), Ok(row)) = (key.strip_prefix(ROW), serde_json::from_str::<Row>(&json)) {
                self.rows.insert(sid.to_string(), row.trigger_ms);
            }
        }
        for (key, _) in store.load_settings_with_prefix(LEAVING).unwrap_or_default() {
            if let Some(sid) = key.strip_prefix(LEAVING) {
                self.leaving.insert(sid.to_string());
                set_kept(sid, true);
            }
        }
    }

    pub(crate) fn marks(&self, server: &str, state: &ServerState, us: &str) -> super::sync_handler::ListingMarks {
        super::sync_handler::ListingMarks {
            settled_out: applies(self.rows.get(server).copied(), state, us),
            leave_pending: self.leaving.contains(server),
        }
    }

    pub(crate) fn leaving(&self, server: &str) -> bool {
        self.leaving.contains(server)
    }

    /// Our Leave of `server`, kept (DESIGN_286 section 7): hidden and muted at once,
    /// nothing sent, the state and room kept until the outcome reaches us.
    pub(crate) fn keep_leave(&mut self, store: &MessageStore, server: &str) -> bool {
        if store.save_setting(&format!("{LEAVING}{server}"), "1").is_err() {
            return false;
        }
        self.leaving.insert(server.to_string());
        set_kept(server, true);
        true
    }

    /// A join the person starts again ends a kept leave: their intent.
    pub(crate) fn cancel_leave(&mut self, store: &MessageStore, server: &str) {
        self.tried.remove(server);
        if self.leaving.remove(server) {
            let _ = store.delete_setting(&format!("{LEAVING}{server}"));
            set_kept(server, false);
        }
    }

    /// The kept leaves whose outcome is in: our fold counts us (the signed leave goes now),
    /// or the hold ended with us out or the owner told us so (the server just drops,
    /// nothing sent). A row goes only once its leave ran ([`Self::cancel_leave`] by the
    /// caller), so a crash or a refused op in between keeps the person's Leave; a server
    /// we no longer hold drops its row here.
    pub(crate) fn leaves_due(&mut self, store: &MessageStore, server_states: &HashMap<String, ServerState>, us: &str, now: Instant) -> Vec<String> {
        let due: Vec<String> = self
            .leaving
            .iter()
            .filter(|sid| {
                server_states.get(*sid).is_none_or(|s| !s.in_recovery() || s.counts_on_own(us) || applies(self.rows.get(*sid).copied(), s, us))
            })
            .cloned()
            .collect();
        for sid in due.iter().filter(|sid| !server_states.contains_key(*sid)) {
            self.cancel_leave(store, sid);
        }
        let due: Vec<String> = due
            .into_iter()
            .filter(|sid| server_states.contains_key(sid))
            .filter(|sid| self.tried.get(sid).is_none_or(|t| now.saturating_duration_since(*t) >= LEAVE_RETRY))
            .collect();
        for sid in &due {
            self.tried.insert(sid.clone(), now);
        }
        due
    }

    /// The ordinary leave ran for a kept leave: its row goes once the server is no longer
    /// held here (dropped, or left with the leave handed on).
    pub(crate) fn leave_ran(&mut self, store: &MessageStore, server: &str, still_held: bool) {
        if !still_held {
            self.cancel_leave(store, server);
        }
    }

    /// A notice we judged good: kept whole in a local row, never on the server's state.
    /// The hold stays open.
    pub(crate) fn accept(&mut self, store: &MessageStore, notice: &SettledOutNotice, trigger_ms: u64) -> bool {
        let Ok(json) = serde_json::to_string(&Row { notice: notice.clone(), trigger_ms }) else { return false };
        if store.save_setting(&format!("{ROW}{}", notice.server), &json).is_err() {
            return false;
        }
        self.rows.insert(notice.server.clone(), trigger_ms);
        self.asks.remove(&notice.server);
        true
    }

    /// Rows whose hold ended or that our fold now counts us past: deleted. Returns the
    /// servers whose listing changed.
    pub(crate) fn sweep_rows(&mut self, store: &MessageStore, server_states: &HashMap<String, ServerState>, us: &str) -> Vec<String> {
        let stale: Vec<String> = self
            .rows
            .iter()
            .filter(|(sid, t)| server_states.get(*sid).is_none_or(|s| !applies(Some(**t), s, us)))
            .map(|(sid, _)| sid.clone())
            .collect();
        for sid in &stale {
            self.rows.remove(sid);
            let _ = store.delete_setting(&format!("{ROW}{sid}"));
        }
        stale
    }

    // -- The proactive notices (the settler) --

    /// After our settling of `server` folded: one notice per device of every member the
    /// fold held before it (`before`) and the settled state does not, the owner aside.
    /// `devices_of` names the devices our held rosters count for a member.
    pub(crate) fn after_settling(
        &mut self,
        server: &str,
        before: &BTreeSet<String>,
        state: &ServerState,
        device: &NativeKeypair,
        devices_of: &dyn Fn(&str) -> Vec<String>,
    ) -> usize {
        let Some(base) = state.base.as_ref() else { return 0 };
        let Some(stamp) = base.state.cp_settles.as_ref() else { return 0 };
        let owner = state.anchor_owner();
        if owner.as_deref().is_some_and(|o| quiet_for_test(1, o)) {
            return 0;
        }
        let settled = base.hash_hex();
        let mut queued = 0;
        for member in before.iter().filter(|m| !state.is_member(m) && owner.as_deref() != Some(m.as_str())) {
            let notice = SettledOutNotice::signed(server, member, stamp, &settled, device, super::types::now_ms());
            for d in devices_of(member) {
                if self.outbox.len() >= OUTBOX_CAP {
                    hollow_log!("[HOLLOW-CRDT] The settled-out outbox is full; the rest ask for theirs");
                    return queued;
                }
                self.outbox.push_back(Outgoing { device: d, room: server.to_string(), msg: HavenMessage::SettledOut { notice: Box::new(notice.clone()) } });
                queued += 1;
            }
        }
        if queued > 0 {
            hollow_log!("[HOLLOW-CRDT] Telling {queued} device(s) the settling of {server} dropped them");
        }
        queued
    }

    /// The notices whose turn came: at most [`OUTBOX_PER_SEC`] a second, pinned to the
    /// server room so an offline device gets them from the relay's buffer at its next start.
    pub(crate) fn drain(&mut self, now: Instant) -> Vec<(String, String, HavenMessage)> {
        if self.outbox.is_empty() {
            self.refilled = None;
            return Vec::new();
        }
        let since = self.refilled.map_or(1.0, |t| now.saturating_duration_since(t).as_secs_f64());
        self.tokens = (self.tokens + since * OUTBOX_PER_SEC).min(OUTBOX_PER_SEC);
        self.refilled = Some(now);
        let mut out = Vec::new();
        while self.tokens >= 1.0 {
            let Some(o) = self.outbox.pop_front() else { break };
            self.tokens -= 1.0;
            out.push((o.device, o.room, o.msg));
        }
        out
    }

    // -- The ask (the member) --

    /// Every server whose ask round is due: a hold is open, our fold does not count us on
    /// our own, no notice marks it (a kept leave asks too). The first round comes
    /// [`ASK_FIRST`] after the hold opened or the app started, then the gap doubles to
    /// [`ASK_CEILING`].
    pub(crate) fn asks_due(&mut self, server_states: &HashMap<String, ServerState>, us: &str, now: Instant) -> Vec<String> {
        let mut due = Vec::new();
        if quiet_for_test(0, us) {
            return due;
        }
        let mut open = HashSet::new();
        for (sid, state) in server_states {
            if !in_question(state, us) || applies(self.rows.get(sid).copied(), state, us) {
                continue;
            }
            let trigger = state.recovery.as_ref().map_or(0, |r| r.trigger_ms);
            open.insert(sid.clone());
            let fresh = AskClock { trigger, next: now + ASK_FIRST, gap: ASK_FIRST, lock: None, reset: None };
            let clock = self.asks.entry(sid.clone()).or_insert(fresh);
            if clock.trigger != trigger {
                *clock = AskClock { trigger, next: now + ASK_FIRST, gap: ASK_FIRST, lock: None, reset: None };
            }
            if now >= clock.next {
                clock.gap = (clock.gap * 2).min(ASK_CEILING);
                clock.next = now + clock.gap;
                due.push(sid.clone());
            }
        }
        self.asks.retain(|sid, _| open.contains(sid));
        due
    }

    /// The servers whose asks run now ([`Self::asks_due`]): a hold leaves us uncounted
    /// and no notice applies.
    pub(crate) fn asking(&self) -> impl Iterator<Item = &String> {
        self.asks.keys()
    }

    /// The relay's chain for `server` was read, its newest lock `tip`; `held` = the newest
    /// door our state holds. A lock past both (the owner moved it: a settling, a kick, an
    /// invite reset) brings our next ask soon, once per lock. Only a server we ask about
    /// keeps a mark, so the book stays as small as the asks.
    pub(crate) fn note_lock(&mut self, server: &str, tip: Option<u64>, held: Option<u64>, now: Instant) {
        let (Some(tip), Some(clock)) = (tip, self.asks.get_mut(server)) else { return };
        let seen = clock.lock.max(held);
        clock.lock = Some(seen.map_or(tip, |s| s.max(tip)));
        if seen.is_some_and(|s| tip > s) {
            hollow_log!("[HOLLOW-CRDT] The join lock of {server} moved: asking about its restore again soon");
            self.reset_asks(Some(server), now);
        }
    }

    /// A change of the owner's roster or a lock move: the next round comes soon again, at
    /// most once per [`ASK_FIRST`], so no stream of news keeps us asking.
    pub(crate) fn reset_asks(&mut self, server: Option<&str>, now: Instant) {
        for (sid, clock) in self.asks.iter_mut() {
            if server.is_none_or(|s| s == sid) && clock.reset.is_none_or(|t| now.saturating_duration_since(t) >= ASK_FIRST) {
                clock.reset = Some(now);
                clock.gap = ASK_FIRST;
                clock.next = clock.next.min(now + Duration::from_secs(2));
            }
        }
    }

    // -- The answer (an owner device) --

    /// One held ask per (sender, server), the newest; a full inbox gives up an ask of the
    /// sender holding the most, so one chatty peer never pushes a member's ask out.
    pub(crate) fn queue_ask(&mut self, ask: HeldAsk) {
        if let Some(held) = self.inbox.iter_mut().find(|h| h.from == ask.from && h.server == ask.server) {
            *held = ask;
            return;
        }
        if self.inbox.len() >= INBOX_CAP {
            let mut per: HashMap<&str, usize> = HashMap::new();
            for h in &self.inbox {
                *per.entry(h.from.as_str()).or_default() += 1;
            }
            let heaviest = per.into_iter().max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0))).map(|(f, _)| f.to_string());
            if let Some(i) = heaviest.and_then(|f| self.inbox.iter().position(|h| h.from == f)) {
                self.inbox.remove(i);
            }
        }
        self.inbox.push_back(ask);
    }

    pub(crate) fn take_asks(&mut self) -> Vec<HeldAsk> {
        self.inbox.drain(..).collect()
    }

    /// The settlings on our line for `server`, read again only when our base moved: an
    /// ask, however chosen its devices, costs a scan of that short list, never a read of
    /// every checkpoint. Kept only for servers we hold.
    pub(crate) fn line_for(&mut self, server: &str, state: &ServerState) -> Line {
        let base = state.base.as_ref().map(|b| b.hash).unwrap_or_default();
        if let Some((_, line)) = self.lines.get(server).filter(|(h, _)| *h == base) {
            return line.clone();
        }
        let line = std::sync::Arc::new(stamps_on_our_line(state));
        self.lines.insert(server.to_string(), (base, line.clone()));
        line
    }

    /// Whether we may answer `member` about `server` now, spending the turn if so: one
    /// answer per (asker, server) per [`ANSWER_GAP`], [`ANSWERS_PER_MIN`] in all, and a
    /// bounded book of provable askers.
    pub(crate) fn answer_turn(&mut self, member: &str, server: &str, now: Instant) -> bool {
        self.answered.retain(|_, at| now.saturating_duration_since(*at) < ANSWER_GAP);
        let key = (member.to_string(), server.to_string());
        if self.answered.contains_key(&key) || (self.answered.len() >= ANSWERED_CAP) {
            return false;
        }
        let (start, n) = self.minute.get_or_insert((now, 0));
        if now.saturating_duration_since(*start) >= Duration::from_secs(60) {
            *start = now;
            *n = 0;
        }
        if *n >= ANSWERS_PER_MIN {
            return false;
        }
        *n += 1;
        self.answered.insert(key, now);
        true
    }
}

/// Our ask for `server`: the devices that opened our hold and our own admission, written
/// by the owner and proven by a device our held owner roster no longer counts (`dropped`),
/// as we hold it. `None` = nothing provable to ask with.
pub(crate) fn ask_for(state: &ServerState, server: &str, us: &str, dropped: &dyn Fn(&str) -> bool) -> Option<HavenMessage> {
    let devices = hold_openers(state)?;
    if devices.is_empty() || devices.len() > MAX_ASK_DEVICES {
        return None;
    }
    let owner = state.anchor_owner()?;
    let admission = state
        .op_log
        .iter()
        .chain(state.stored.iter().map(|(o, _)| o))
        .chain(state.recovery.iter().flat_map(|r| r.pre.op_log.iter()))
        .filter(|o| o.author == owner && matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if peer_id == us))
        .filter(|o| o.proven_device().is_some_and(dropped))
        .max_by(|a, b| a.hlc.cmp(&b.hlc))?
        .clone();
    Some(HavenMessage::SettledAsk { server: server.to_string(), devices, admission: Box::new(admission) })
}

/// The owner devices our held roster of the owner counts: whom an ask round reaches.
pub(crate) fn ask_targets(counted: impl IntoIterator<Item = String>, our_device: &str) -> Vec<String> {
    let mut out: Vec<String> = counted.into_iter().filter(|d| d != our_device && !super::resolver::is_bare_master(d)).collect();
    out.sort();
    out.dedup();
    out.truncate(ASK_FANOUT);
    out
}

/// The settling on our own base line that drops every device in `devices`: our base, or
/// a checkpoint our base descends from. `(stamp, settled checkpoint id)`.
/// Every settling on our own base line: our base's, then each lineage checkpoint's, newest
/// generation first. Reads (hashes and parses) every held checkpoint: the desk keeps it per
/// base ([`Desk::line_for`]), so no ask makes us read them again.
pub(crate) fn stamps_on_our_line(state: &ServerState) -> Vec<(SettleStamp, String)> {
    #[cfg(test)]
    LINE_READS.with(|c| c.set(c.get() + 1));
    let Some(base) = state.base.as_ref() else { return Vec::new() };
    #[derive(Deserialize)]
    struct Settles {
        #[serde(default)]
        cp_settles: Option<SettleStamp>,
    }
    let mut line: Vec<(SettleStamp, String)> = state
        .op_log
        .iter()
        .chain(state.stored.iter().map(|(o, _)| o))
        .filter_map(|o| match &o.payload {
            CrdtPayload::ServerCheckpoint { state: body, .. } => Some((hex::encode(o.content_hash()), body)),
            _ => None,
        })
        .filter(|(id, _)| base.state.cp_lineage.contains(id))
        .filter_map(|(id, body)| serde_json::from_str::<Settles>(body).ok()?.cp_settles.map(|st| (st, id)))
        .collect();
    line.sort_by_key(|(st, _)| std::cmp::Reverse(st.generation));
    if let Some(st) = base.state.cp_settles.as_ref() {
        line.insert(0, (st.clone(), base.hash_hex()));
    }
    line
}

/// The first settling of `line` that drops every device in `devices`.
fn pick_settling(line: &[(SettleStamp, String)], devices: &[String]) -> Option<(SettleStamp, String)> {
    line.iter().find(|(st, _)| !devices.is_empty() && devices.iter().all(|d| st.devices.contains(d))).cloned()
}

#[cfg(test)]
thread_local! {
    static LINE_READS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// DESIGN_286 section 3b, the answerer's gate on one ask, past on-screen and caught-up:
/// the notice to send, or why none. `member_of` = the master `from` speaks for (the
/// resolver), `None` for a bare master or a device nobody places.
pub(crate) fn answer(
    ask: &HeldAsk,
    state: &ServerState,
    us: &str,
    device: &NativeKeypair,
    member_of: &dyn Fn(&str) -> Option<String>,
    line: &[(SettleStamp, String)],
    now_ms: i64,
) -> Result<(String, SettledOutNotice), &'static str> {
    if state.anchor() == Anchor::Legacy || state.anchor_owner().as_deref() != Some(us) {
        return Err("not an anchored server we own");
    }
    if state.in_recovery() || state.is_deleted() {
        return Err("our own fold is not settled");
    }
    if ask.devices.is_empty() || ask.devices.len() > MAX_ASK_DEVICES {
        return Err("malformed");
    }
    let member = member_of(&ask.from).ok_or("the asker places under no identity")?;
    let a = &ask.admission;
    let names_member = matches!(&a.payload, CrdtPayload::MemberAdded { peer_id, .. } if *peer_id == member);
    if !names_member || a.server_id != ask.server || a.author != us || a.verify_author().is_err() {
        return Err("the admission is not ours for the asker");
    }
    let Some(prover) = a.proven_device() else { return Err("the admission carries no device proof") };
    if state.is_member(&member) || member == us {
        return Err("our fold counts the asker");
    }
    let (stamp, settled) = pick_settling(line, &ask.devices).ok_or("no settling on our line drops those devices")?;
    if !stamp.devices.iter().any(|d| d == prover) {
        return Err("the admission's device is not one the settling dropped");
    }
    Ok((member.clone(), SettledOutNotice::signed(&ask.server, &member, &stamp, &settled, device, now_ms)))
}

/// A notice that reached us over Olm from `from`: judged, and kept when good. Returns
/// whether our listing of its server changed.
pub(crate) fn take_notice(
    desk: &mut Desk,
    server_states: &HashMap<String, ServerState>,
    notice: &SettledOutNotice,
    from: &str,
    us: &str,
    db_path: &str,
    db_passphrase: &str,
) -> bool {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return false };
    desk.load(&store);
    let state = server_states.get(&notice.server);
    let place = |d: &str| state.and_then(|s| super::server_rosters::place(&store, db_path, s, d));
    // A recovery drops devices by leaving them out of its new base; a removal names them.
    let owner_removed = |d: &str| state.is_some_and(|s| owner_no_longer_counts(&store, db_path, s, d));
    match judge(notice, from, state, us, &Views { place: &place, owner_removed: &owner_removed }) {
        Ok(trigger) if desk.rows.get(&notice.server) == Some(&trigger) => false,
        Ok(trigger) => {
            let kept = desk.accept(&store, notice, trigger);
            if kept {
                hollow_log!("[HOLLOW-CRDT] The owner's device {from} says the restore of {} settled without us", notice.server);
            }
            kept
        }
        Err(why) => {
            hollow_log!("[HOLLOW-SECURITY] Dropped a settled-out notice from {from} for {}: {why}", notice.server);
            false
        }
    }
}

/// What one tick of the desk wants the event loop to do.
#[derive(Default)]
pub(crate) struct Tick {
    /// Servers whose listing changed (a row went, a kept leave resolved).
    pub(crate) updated: Vec<String>,
    /// Kept leaves whose outcome is in: run the ordinary leave now.
    pub(crate) leave_now: Vec<String>,
}

/// Inputs of [`tick`] the event loop holds.
pub(crate) struct TickCtx<'a> {
    pub(crate) server_states: &'a HashMap<String, ServerState>,
    pub(crate) ws_cmd_tx: &'a super::types::WsCmdTx,
    pub(crate) us: &'a str,
    pub(crate) device: &'a NativeKeypair,
    pub(crate) db_path: &'a str,
    pub(crate) db_passphrase: &'a str,
    /// On screen with a socket up: an away device answers nothing (HOL-SEC-121).
    pub(crate) on_screen: bool,
    /// Whether this connection caught up on a server (the join hold's rule).
    pub(crate) caught_up: &'a dyn Fn(&str) -> bool,
}

/// One pass: rows and kept leaves swept, our ask rounds, the asks we answer, the outbox.
pub(crate) fn tick(desk: &mut Desk, cx: &TickCtx<'_>, now: Instant) -> Tick {
    let mut out = Tick::default();
    let due = if cx.server_states.values().any(|s| s.in_recovery()) { desk.asks_due(cx.server_states, cx.us, now) } else { Vec::new() };
    let asks = desk.take_asks();
    desk.lines.retain(|sid, _| cx.server_states.contains_key(sid));
    let drained = if cx.on_screen { desk.drain(now) } else { Vec::new() };
    for (device, room, msg) in drained {
        super::olm_lane::carry(cx.ws_cmd_tx, &device, Some(&room), &msg, super::olm_lane::NoSession::Reach);
    }
    let need_store = !desk.loaded || !desk.rows.is_empty() || !desk.leaving.is_empty();
    if !need_store && due.is_empty() && asks.is_empty() {
        return out;
    }
    let Ok(store) = MessageStore::lease(cx.db_path, cx.db_passphrase) else { return out };
    desk.load(&store);
    out.updated.extend(desk.sweep_rows(&store, cx.server_states, cx.us));
    out.leave_now = desk.leaves_due(&store, cx.server_states, cx.us, now);
    out.updated.extend(out.leave_now.iter().cloned());
    for sid in due {
        let Some(state) = cx.server_states.get(&sid) else { continue };
        let Some(owner) = state.anchor_owner() else { continue };
        let Some(auth) = super::server_rosters::entry(&store, cx.db_path, state, &owner).auth else { continue };
        let Some(ask) = ask_for(state, &sid, cx.us, &|d| !auth.counts(d)) else {
            hollow_log!("[HOLLOW-CRDT] No admission of ours proves an ask about {sid}'s restore");
            continue;
        };
        let targets = ask_targets(auth.counted.iter().cloned(), &cx.device.peer_id());
        hollow_log!("[HOLLOW-CRDT] Asking {} owner device(s) whether the restore of {sid} kept us", targets.len());
        #[cfg(test)]
        ASKED.lock().unwrap_or_else(|e| e.into_inner()).push((cx.us.to_string(), sid.clone()));
        for t in targets {
            super::olm_lane::carry(cx.ws_cmd_tx, &t, Some(&sid), &ask, super::olm_lane::NoSession::Reach);
        }
    }
    for ask in asks {
        if quiet_for_test(2, cx.us) {
            continue;
        }
        if !cx.on_screen || !(cx.caught_up)(&ask.server) {
            hollow_log!("[HOLLOW-CRDT] Left a settled-out ask from {} unanswered: not on screen or not caught up", ask.from);
            continue;
        }
        let Some(state) = cx.server_states.get(&ask.server) else { continue };
        let member_of = |d: &str| {
            let m = super::resolver::resolve(d);
            (!super::resolver::is_bare_master(d) && (m != d || super::resolver::is_device_of(d, d))).then_some(m)
        };
        let line = desk.line_for(&ask.server, state);
        match answer(&ask, state, cx.us, cx.device, &member_of, &line, super::types::now_ms()) {
            Ok((member, notice)) if desk.answer_turn(&member, &ask.server, now) => {
                hollow_log!("[HOLLOW-CRDT] Telling {} the restore of {} dropped it", ask.from, ask.server);
                let msg = HavenMessage::SettledOut { notice: Box::new(notice) };
                super::olm_lane::carry(cx.ws_cmd_tx, &ask.from, Some(&ask.server), &msg, super::olm_lane::NoSession::Reach);
            }
            Ok(_) => hollow_log!("[HOLLOW-CRDT] Left a settled-out ask from {} unanswered: answered lately", ask.from),
            Err(why) => hollow_log!("[HOLLOW-SECURITY] Refused a settled-out ask from {} for {}: {why}", ask.from, ask.server),
        }
    }
    out
}

/// TEST-ONLY: masters that send no ask (`NO_ASKS`), no proactive notice (`NO_TELLING`) or
/// answer no ask (`NO_ANSWERS`), so a harness case proves one path alone.
#[cfg(test)]
pub(crate) static NO_ASKS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) static NO_TELLING: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
#[cfg(test)]
pub(crate) static NO_ANSWERS: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());
/// TEST-ONLY: every ask round sent, as (our master, server), so a case can tell that an
/// ask it expects silence to has really left.
#[cfg(test)]
pub(crate) static ASKED: std::sync::Mutex<Vec<(String, String)>> = std::sync::Mutex::new(Vec::new());

#[cfg(test)]
pub(crate) fn asked(master: &str, server: &str) -> usize {
    ASKED.lock().unwrap_or_else(|e| e.into_inner()).iter().filter(|(m, s)| m == master && s == server).count()
}

fn quiet_for_test(_list: u8, _master: &str) -> bool {
    #[cfg(test)]
    {
        let list = match _list {
            0 => &NO_ASKS,
            1 => &NO_TELLING,
            _ => &NO_ANSWERS,
        };
        if list.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|m| m == _master) {
            return true;
        }
    }
    false
}

/// Every held server's fold members, with those of the state its hold started from: what a
/// settling about to run is judged against (a stepped-back fold already lacks the member
/// the lost device admitted).
pub(crate) fn members_before(server_states: &HashMap<String, ServerState>) -> HashMap<String, BTreeSet<String>> {
    server_states.iter().map(|(sid, s)| (sid.clone(), members_of_hold(s))).collect()
}

/// [`members_before`] for one state.
pub(crate) fn members_of_hold(s: &ServerState) -> BTreeSet<String> {
    s.members.keys().chain(s.recovery.iter().flat_map(|r| r.pre.members.keys())).cloned().collect()
}

/// Whether our held roster of `state`'s anchored owner no longer counts `device` (a removal,
/// or a recovery that left it out of its base). No roster held = false: fail closed.
pub(crate) fn owner_no_longer_counts(store: &MessageStore, db_path: &str, state: &ServerState, device: &str) -> bool {
    let Some(owner) = state.anchor_owner() else { return false };
    super::server_rosters::entry(store, db_path, state, &owner).auth.is_some_and(|a| !a.counts(device))
}

/// Whether our held roster of `state`'s anchored owner counts `device`: the owner devices
/// a member in question asks, and the only ones it keeps a way back to.
pub(crate) fn owner_counts(state: &ServerState, device: &str, db_path: &str, db_passphrase: &str) -> bool {
    let Some(owner) = state.anchor_owner() else { return false };
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return false };
    super::server_rosters::entry(&store, db_path, state, &owner).auth.is_some_and(|a| a.counts(device))
}

/// The devices our held roster of `member` counts.
pub(crate) fn roster_devices(store: &MessageStore, member: &str) -> Vec<String> {
    super::roster_book::load(store, member).map(|r| r.authority().counted.into_iter().collect()).unwrap_or_default()
}

/// Our settlings of `settled` just folded: queue the proactive notices (section 3a).
pub(crate) fn after_settlings<'a>(
    desk: &mut Desk,
    settled: impl IntoIterator<Item = &'a String>,
    before: &HashMap<String, BTreeSet<String>>,
    server_states: &HashMap<String, ServerState>,
    device: &NativeKeypair,
    db_path: &str,
    db_passphrase: &str,
) {
    let Ok(store) = MessageStore::lease(db_path, db_passphrase) else { return };
    for sid in settled {
        if let (Some(state), Some(before)) = (server_states.get(sid), before.get(sid)) {
            desk.after_settling(sid, before, state, device, &|m| roster_devices(&store, m));
        }
    }
}

/// HOL-SEC-286: whether a peer the relay hides from us in server room `room` gets a way
/// back (`door_room::note_heard`). As a member in question: an owner device our held
/// owner roster counts (`owner_counts`), the devices we ask. As the owner of an anchored
/// server: a former member no removal of ours ended, whose newest admission is ours and
/// was proven by a device our view no longer counts, i.e. one a settling of ours dropped.
/// Never a stranger, a current member (it proves its door) or a kicked, banned or left
/// member, who would learn from the answer that we are there.
pub(crate) fn keeps_way_back(
    room: &str,
    from: &str,
    server_states: &HashMap<String, ServerState>,
    us: &str,
    owner_counts: &dyn Fn(&ServerState, &str) -> bool,
) -> bool {
    let Some(state) = server_states.get(room) else { return false };
    if super::resolver::is_bare_master(from) {
        return false;
    }
    if in_question(state, us) {
        return owner_counts(state, from);
    }
    let peer = super::resolver::resolve(from);
    if state.anchor() == Anchor::Legacy || state.anchor_owner().as_deref() != Some(us) || peer == us {
        return false;
    }
    if state.is_member(&peer) || state.is_banned(&peer) {
        return false;
    }
    let ops = || state.op_log.iter().chain(state.stored.iter().map(|(o, _)| o));
    let Some(added) = ops()
        .filter(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if *peer_id == peer))
        .max_by(|a, b| a.hlc.cmp(&b.hlc))
    else {
        return false;
    };
    added.author == us
        && !ops().any(|o| crate::crdt::hold::removal_target(o) == Some(peer.as_str()) && o.hlc >= added.hlc)
        && added.proven_device().is_some_and(|d| !state.authority.counts(us, d))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::hold::tests::{hears_of_recovery, member_of, world, LAPTOP, MEMBER, MEMBER_OLD, MEMBER_PHONE, MOD, OWNER, PHONE, STRANGER};
    use crate::crdt::testkeys::keys;

    fn stamp(server: &str, devices: Vec<String>) -> SettleStamp {
        SettleStamp { server: server.to_string(), parent: "cd".repeat(32), generation: 2, devices, t_ms: 1, sigs: Vec::new() }
    }

    /// A member whose base stepped back (the owner's phone dropped), the notice the
    /// owner's laptop signs for it, and the closures of a store that places the laptop
    /// under the owner and holds the phone removed.
    fn case() -> (ServerState, SettledOutNotice, String) {
        let w = world();
        let mut k = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut k);
        let us = keys(MEMBER).1;
        assert!(in_question(&k, &us), "precondition: a hold our fold does not count us in");
        assert_eq!(hold_openers(&k), Some(vec![keys(PHONE).1]), "precondition: the phone's checkpoint opened the hold");
        let n = SettledOutNotice::signed(&k.server_id, &us, &stamp(&k.server_id, vec![keys(PHONE).1]), &"ab".repeat(32), &keys(LAPTOP).0, 5);
        (k, n, us)
    }

    fn judged(n: &SettledOutNotice, from: &str, k: Option<&ServerState>, us: &str, place_ok: bool, removed_ok: bool) -> Result<u64, &'static str> {
        let owner = keys(OWNER).1;
        let laptop = keys(LAPTOP).1;
        let place = move |d: &str| (place_ok && d == laptop).then(|| owner.clone());
        let phone = keys(PHONE).1;
        let removed = move |d: &str| removed_ok && d == phone;
        judge(n, from, k, us, &Views { place: &place, owner_removed: &removed })
    }

    #[test]
    fn the_signed_bytes_are_pinned() {
        let st = stamp("s", vec!["d".into()]);
        let n = SettledOutNotice { server: "s".into(), member: "m".into(), stamp: st.clone(), settled: "x".into(), device: "d".into(), at_ms: 5, sig: String::new() };
        let want = format!("hollow-settled-out1\n[\"s\",\"m\",\"{}\",\"x\",\"d\",5]", st.id());
        assert_eq!(String::from_utf8(n.signed_bytes()).unwrap(), want);
    }

    #[test]
    fn a_good_notice_is_accepted_and_every_rule_refuses_alone() {
        let (k, n, us) = case();
        let laptop = keys(LAPTOP).1;
        let trigger = k.recovery.as_ref().unwrap().trigger_ms;
        assert_eq!(judged(&n, &laptop, Some(&k), &us, true, true), Ok(trigger));
        // 1. Shape, and a body past 4 KiB drops whole.
        let mut big = n.clone();
        big.stamp.sigs = (0..60).map(|i| crate::crdt::operations::SettleSig { device: format!("{i:0>52}"), sig: "A".repeat(88) }).collect();
        assert_eq!(judged(&big, &laptop, Some(&k), &us, true, true), Err("over 4 KiB"), "a notice past 4 KiB");
        let mut bad = n.clone();
        bad.settled = "zz".into();
        assert!(judged(&bad, &laptop, Some(&k), &us, true, true).is_err(), "a malformed checkpoint id");
        // 2. Addressed to us, from the signer.
        let other = SettledOutNotice::signed(&k.server_id, &keys(PHONE).1, &n.stamp, &n.settled, &keys(LAPTOP).0, 5);
        assert!(judged(&other, &laptop, Some(&k), &us, true, true).is_err(), "a notice for another member");
        assert!(judged(&n, &keys(PHONE).1, Some(&k), &us, true, true).is_err(), "from a device other than the signer");
        // 3. Ours to mark.
        assert!(judged(&n, &laptop, None, &us, true, true).is_err(), "a server we do not hold");
        let counted = member_of(&world(), MEMBER, MEMBER_PHONE, false);
        assert_eq!(judged(&n, &laptop, Some(&counted), &us, true, true), Err("our fold counts us, or no hold is open"), "a member our fold counts ignores every notice");
        let mut legacy = k.clone();
        legacy.checkpoint_hlc = None;
        legacy.server_id = "legacy-room".into();
        assert_eq!(legacy.anchor(), Anchor::Legacy, "precondition");
        assert_eq!(judged(&n, &laptop, Some(&legacy), &us, true, true), Err("legacy server"), "a Legacy server has no fixed owner to speak");
        // 4. Signer.
        assert!(judged(&n, &laptop, Some(&k), &us, false, true).is_err(), "a signer the view does not place under the owner");
        let mut forged = n.clone();
        forged.at_ms = 6;
        assert!(judged(&forged, &laptop, Some(&k), &us, true, true).is_err(), "a field changed after signing");
        let mut unstamped = n.clone();
        unstamped.stamp.sigs.clear();
        assert!(judged(&unstamped, &laptop, Some(&k), &us, true, true).is_err(), "a stamp the signer did not sign");
        // 5. Bound to this hold.
        let elsewhere = SettledOutNotice::signed(&k.server_id, &us, &stamp("other", vec![keys(PHONE).1]), &n.settled, &keys(LAPTOP).0, 5);
        assert!(judged(&elsewhere, &laptop, Some(&k), &us, true, true).is_err(), "a stamp of another server");
        let not_ours = SettledOutNotice::signed(&k.server_id, &us, &stamp(&k.server_id, vec![keys(LAPTOP).1]), &n.settled, &keys(LAPTOP).0, 5);
        assert!(judged(&not_ours, &laptop, Some(&k), &us, true, true).is_err(), "a stamp that never drops the hold's opener");
        assert!(judged(&n, &laptop, Some(&k), &us, true, false).is_err(), "an opener our owner roster does not hold removed");
        // A device id our held roster does not count for itself is a bare master.
        super::super::resolver::note_roster(&laptop);
        assert_eq!(judged(&n, &laptop, Some(&k), &us, true, true), Err("signer is no counted owner device"), "a bare master signs nothing");
    }

    /// Session A (deviation 1): a hold whose opener we cannot name fails closed, and so
    /// does an opener our owner roster does not hold at all.
    #[test]
    fn an_opener_we_cannot_place_fails_closed() {
        let (mut k, n, us) = case();
        let laptop = keys(LAPTOP).1;
        if let Some(r) = k.recovery.as_mut() {
            let r = std::sync::Arc::make_mut(r);
            r.base_op = None;
            r.base = Some("ef".repeat(32));
        }
        assert_eq!(hold_openers(&k), None, "precondition: the base op is not held");
        assert_eq!(judged(&n, &laptop, Some(&k), &us, true, true), Err("the hold's openers are unknown"));
        let (k, n, us) = case();
        assert!(judged(&n, &laptop, Some(&k), &us, true, false).is_err(), "no owner roster places the opener");
    }

    /// Reviewer scope (heard routes): as a member in question, only an owner device our
    /// held owner roster counts; as the owner, only a former member a settling of ours
    /// dropped (its admission ours, proven by a device we no longer count, no removal of
    /// ours since); never anyone else, another room or a bare master.
    #[test]
    fn the_way_back_is_kept_only_for_whom_the_hold_names() {
        let (k, _, us) = case();
        let sid = k.server_id.clone();
        let (owner, stranger, laptop) = (keys(OWNER).1, keys(STRANGER).1, keys(LAPTOP).1);
        let held: HashMap<String, ServerState> = [(sid.clone(), k)].into_iter().collect();
        let counted = |_: &ServerState, d: &str| d == laptop;
        assert!(keeps_way_back(&sid, &laptop, &held, &us, &counted), "a member in question reaches the owner device it asks");
        assert!(!keeps_way_back(&sid, &keys(PHONE).1, &held, &us, &counted), "never the lost device the resolver may still map");
        assert!(!keeps_way_back(&sid, &stranger, &held, &us, &counted), "nobody else");
        assert!(!keeps_way_back("elsewhere", &laptop, &held, &us, &counted), "only the server's own room");
        let none = |_: &ServerState, _: &str| false;
        let w = world();
        let (_, after) = crate::crdt::hold::tests::owner_rosters();
        let mut settled = member_of(&w, OWNER, LAPTOP, false);
        settled.members.remove(&us);
        settled.authority = crate::crdt::hold::tests::view(&after);
        let ours: HashMap<String, ServerState> = [(sid.clone(), settled)].into_iter().collect();
        assert!(keeps_way_back(&sid, &us, &ours, &owner, &none), "the owner reaches a member its settling dropped");
        assert!(!keeps_way_back(&sid, &stranger, &ours, &owner, &none), "never a stranger, who would learn we are there");
        assert!(!keeps_way_back(&sid, &us, &ours, &keys(MEMBER_OLD).1, &none), "a plain member keeps no way back");
        let current: HashMap<String, ServerState> = [(sid.clone(), member_of(&w, OWNER, LAPTOP, false))].into_iter().collect();
        assert!(!keeps_way_back(&sid, &us, &current, &owner, &none), "a current member proves its own door");
        let mut kept = member_of(&w, OWNER, LAPTOP, false);
        kept.authority = crate::crdt::hold::tests::view(&after);
        let kept: HashMap<String, ServerState> = [(sid.clone(), kept)].into_iter().collect();
        assert!(!keeps_way_back(&sid, &us, &kept, &owner, &none), "a member the settling kept proves its own door");
        let mut legacy = ours[&sid].clone();
        legacy.checkpoint_hlc = None;
        legacy.server_id = "legacy-room".into();
        assert_eq!(legacy.anchor(), Anchor::Legacy, "precondition");
        let legacy: HashMap<String, ServerState> = [(sid.clone(), legacy)].into_iter().collect();
        assert!(!keeps_way_back(&sid, &us, &legacy, &owner, &none), "a Legacy server keeps no way back");
        let mut unsettled = member_of(&w, OWNER, LAPTOP, false);
        unsettled.members.remove(&us);
        let unsettled: HashMap<String, ServerState> = [(sid.clone(), unsettled)].into_iter().collect();
        assert!(!keeps_way_back(&sid, &us, &unsettled, &owner, &none), "an admission a device we still count proved: no settling of ours dropped it");
        super::super::resolver::note_roster(&laptop);
        assert!(!keeps_way_back(&sid, &laptop, &held, &us, &counted), "a bare master is no device");
    }

    /// Review R1: the owner keeps no way back through the server's door room to a member
    /// it banned (the ban moved the lock to hide that member), nor to one it kicked.
    #[test]
    fn review286_the_owner_keeps_no_way_back_to_a_member_it_banned() {
        let w = world();
        let (_, after) = crate::crdt::hold::tests::owner_rosters();
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let none = |_: &ServerState, _: &str| false;
        for ban in [true, false] {
            let mut ours = member_of(&w, OWNER, LAPTOP, true);
            let payload = if ban {
                CrdtPayload::MemberBanned { peer_id: member.clone(), seen: None }
            } else {
                CrdtPayload::MemberRemoved { peer_id: member.clone(), seen: None }
            };
            ours.author_checked(payload).expect("the owner removes the member");
            ours.authority = crate::crdt::hold::tests::view(&after);
            assert!(!ours.is_member(&member), "precondition: removed");
            let sid = ours.server_id.clone();
            let held: HashMap<String, ServerState> = [(sid.clone(), ours)].into_iter().collect();
            assert!(!keeps_way_back(&sid, &member, &held, &owner, &none), "a removed member gets a way back to the owner's hidden device (ban {ban})");
        }
    }

    /// Review R6: a settling about to run is judged against the hold's pre-trigger members
    /// too, so the member a stepped-back fold already lacks is still told.
    #[test]
    fn the_members_before_a_settling_include_the_hold_s_pre_trigger_state() {
        let (k, _, us) = case();
        assert!(!k.is_member(&us), "precondition: the stepped-back fold lacks us");
        assert!(members_of_hold(&k).contains(&us));
    }

    /// Mutation round: the admission must be the owner's own and its signature must hold.
    #[test]
    fn only_the_owners_signed_admission_proves_an_ask() {
        let w = world();
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let real = w.log.iter().find(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if *peer_id == member)).cloned().expect("the member's admission");
        let mut s = member_of(&w, MEMBER, MEMBER_PHONE, false);
        s.members.remove(&member);
        let line = stamps_on_our_line(&s);
        let as_member = |_: &str| Some(keys(MEMBER).1);
        let ask = |a: CrdtOp| HeldAsk { from: "dev".into(), server: s.server_id.clone(), devices: vec![keys(PHONE).1], admission: a };
        let (mod_kp, mod_id, mod_pk) = keys(MOD);
        let mut by_mod = real.clone();
        by_mod.author = mod_id.clone();
        by_mod.hlc.actor = mod_id;
        by_mod.sign(&mod_kp, &mod_pk);
        assert!(by_mod.verify_author().is_ok(), "precondition: a well-signed admission by a moderator");
        assert_eq!(answer(&ask(by_mod), &s, &owner, &keys(LAPTOP).0, &as_member, &line, 1).err(), Some("the admission is not ours for the asker"));
        let mut forged = real.clone();
        forged.author = owner.clone();
        if let Some(auth) = forged.auth.as_mut() {
            auth.sig = base64::engine::general_purpose::STANDARD.encode([7u8; 64]);
        }
        assert_eq!(answer(&ask(forged), &s, &owner, &keys(LAPTOP).0, &as_member, &line, 1).err(), Some("the admission is not ours for the asker"));
    }

    /// Mutation round: a settling answers only for the devices its stamp drops.
    #[test]
    fn a_settling_answers_only_for_the_devices_it_dropped() {
        let line = vec![(stamp("s", vec!["a".into(), "b".into()]), "id".to_string())];
        assert!(pick_settling(&line, &["a".into()]).is_some());
        assert!(pick_settling(&line, &["a".into(), "c".into()]).is_none(), "a device the stamp never names");
        assert!(pick_settling(&line, &[]).is_none());
    }

    /// Review R7a: a kept leave keeps its row while the server is still held after the
    /// leave ran (a crash or a refused op), and loses it once the server is gone.
    #[test]
    fn a_kept_leave_keeps_its_row_until_the_leave_lands() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("kl.db").to_string_lossy().into_owned();
        let store = MessageStore::open(&path, &"ae".repeat(32)).unwrap();
        let mut d = Desk::default();
        assert!(d.keep_leave(&store, "s"));
        d.leave_ran(&store, "s", true);
        assert!(d.leaving("s") && leave_pending_in(&store, "s"), "still held: the Leave stays");
        d.leave_ran(&store, "s", false);
        assert!(!d.leaving("s") && !leave_pending_in(&store, "s"));
    }

    /// Review R7b: one held ask per (sender, server), and a full inbox gives up the
    /// heaviest sender's ask, never another sender's.
    #[test]
    fn the_ask_inbox_keeps_one_per_sender_and_server_and_evicts_the_heaviest() {
        let w = world();
        let admission = w.log[0].clone();
        let ask = |from: &str, server: &str| HeldAsk { from: from.into(), server: server.into(), devices: vec!["d".into()], admission: admission.clone() };
        let mut d = Desk::default();
        d.queue_ask(ask("k", "s"));
        d.queue_ask(ask("k", "s"));
        assert_eq!(d.inbox.len(), 1, "a repeat replaces");
        for i in 0..INBOX_CAP - 1 {
            d.queue_ask(ask("chatty", &format!("s{i}")));
        }
        assert_eq!(d.inbox.len(), INBOX_CAP);
        d.queue_ask(ask("other", "s"));
        assert_eq!(d.inbox.len(), INBOX_CAP);
        assert!(d.inbox.iter().any(|h| h.from == "k"), "the member's ask stays");
        assert!(d.inbox.iter().any(|h| h.from == "other"));
    }

    /// Review R4: however an asker picks its devices, we read our checkpoints once per
    /// base, never per ask; a refused ask spends no turn, so an early ask before our
    /// settling never locks the member out of the answer that follows it.
    #[test]
    fn an_ask_never_rereads_our_checkpoints() {
        let w = world();
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let admission = w.log.iter().find(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if *peer_id == member)).cloned().expect("the member's admission");
        let mut s = member_of(&w, MEMBER, MEMBER_PHONE, false);
        s.members.remove(&member);
        let mut d = Desk::default();
        let before = LINE_READS.with(|c| c.get());
        for devices in [vec![keys(PHONE).1], vec!["12D3KooWnobody".to_string()], vec![keys(LAPTOP).1]] {
            let ask = HeldAsk { from: "dev".into(), server: s.server_id.clone(), devices, admission: admission.clone() };
            let line = d.line_for(&s.server_id, &s);
            assert!(answer(&ask, &s, &owner, &keys(LAPTOP).0, &|_: &str| Some(keys(MEMBER).1), &line, 1).is_err());
        }
        assert_eq!(LINE_READS.with(|c| c.get()) - before, 1, "three asks read our checkpoints once");
        assert!(d.answered.is_empty(), "a refused ask spends no turn");
    }

    #[test]
    fn a_row_marks_only_the_hold_it_was_judged_against() {
        let (k, _, us) = case();
        let t = k.recovery.as_ref().unwrap().trigger_ms;
        assert!(applies(Some(t), &k, &us));
        assert!(!applies(Some(t + 1), &k, &us), "an old notice never marks a later hold");
        assert!(!applies(None, &k, &us));
        let mut closed = k.clone();
        closed.recovery = None;
        assert!(!applies(Some(t), &closed, &us), "a hold that ended");
        // The same hold read for a member it counts on its own (the owner): nothing marks it.
        let owner = keys(OWNER).1;
        assert!(k.in_recovery() && k.counts_on_own(&owner), "precondition");
        assert!(!applies(Some(t), &k, &owner), "a notice never marks a member counted on its own");
    }

    /// Review R5 / deviation 1: with no roster of the owner held, no opener reads as
    /// dropped (fail closed).
    #[test]
    fn no_owner_roster_drops_no_opener() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("so.db").to_string_lossy().into_owned();
        let store = MessageStore::open(&path, &"ad".repeat(32)).unwrap();
        let (k, _, _) = case();
        assert!(!owner_no_longer_counts(&store, &path, &k, &keys(PHONE).1));
    }

    /// The answerer's gate: only the anchor's owner, settled, on a line holding a settling
    /// that drops the devices asked about, answers the member the admission names.
    #[test]
    fn only_a_settled_owner_on_the_settlings_line_answers() {
        let w = world();
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let admission = w.log.iter().find(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if *peer_id == member)).cloned().expect("the member's admission");
        let mut s = member_of(&w, MEMBER, MEMBER_PHONE, false);
        s.members.remove(&member);
        let ask = HeldAsk { from: "dev".into(), server: s.server_id.clone(), devices: vec![keys(PHONE).1], admission };
        let as_member = |_: &str| Some(keys(MEMBER).1);
        let laptop = keys(LAPTOP).0;
        let line = stamps_on_our_line(&s);
        assert_eq!(answer(&ask, &s, &member, &laptop, &as_member, &line, 1).err(), Some("not an anchored server we own"));
        assert_eq!(answer(&ask, &s, &owner, &laptop, &as_member, &line, 1).err(), Some("no settling on our line drops those devices"), "a lagging device off the settling's line signs nothing");
        let as_other = |_: &str| Some(keys(LAPTOP).1);
        assert_eq!(answer(&ask, &s, &owner, &laptop, &as_other, &line, 1).err(), Some("the admission is not ours for the asker"), "an admission proves only the member it names");
        let mut held = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut held);
        assert!(held.in_recovery(), "precondition");
        assert_eq!(answer(&ask, &held, &owner, &laptop, &as_member, &line, 1).err(), Some("our own fold is not settled"));
        let counted = member_of(&w, MEMBER, MEMBER_PHONE, false);
        assert_eq!(answer(&ask, &counted, &owner, &laptop, &as_member, &line, 1).err(), Some("our fold counts the asker"));
    }

    #[test]
    fn the_answer_book_is_bounded() {
        let mut d = Desk::default();
        let now = Instant::now();
        assert!(d.answer_turn("m", "s", now));
        assert!(!d.answer_turn("m", "s", now + Duration::from_secs(60)), "one answer per asker and server per 10 min");
        assert!(d.answer_turn("m", "s", now + ANSWER_GAP + Duration::from_secs(1)));
        let mut d = Desk::default();
        let granted = (0..100).filter(|i| d.answer_turn(&format!("m{i}"), "s", now)).count();
        assert_eq!(granted, ANSWERS_PER_MIN as usize, "60 answers a minute in all");
        let mut d = Desk::default();
        let later = now + Duration::from_secs(1);
        for i in 0..ANSWERED_CAP {
            d.answered.insert((format!("m{i}"), "s".into()), later);
        }
        assert!(!d.answer_turn("new", "s", later), "a full book takes no new asker");
    }

    #[test]
    fn the_outbox_leaves_at_sixteen_a_second() {
        let mut d = Desk::default();
        for i in 0..100 {
            d.outbox.push_back(Outgoing { device: format!("d{i}"), room: "s".into(), msg: HavenMessage::StatusUpdate { status: String::new() } });
        }
        let t0 = Instant::now();
        assert_eq!(d.drain(t0).len(), 16);
        assert_eq!(d.drain(t0).len(), 0, "the bucket is spent");
        assert_eq!(d.drain(t0 + Duration::from_millis(500)).len(), 8);
        assert_eq!(d.drain(t0 + Duration::from_secs(10)).len(), 16, "never a burst past one second's worth");
    }

    #[test]
    fn asks_back_off_to_a_ceiling() {
        let (k, _, us) = case();
        let states: HashMap<String, ServerState> = [(k.server_id.clone(), k.clone())].into_iter().collect();
        let mut d = Desk::default();
        let t0 = Instant::now();
        assert!(d.asks_due(&states, &us, t0).is_empty(), "the first round waits after the hold opens or the app starts");
        assert_eq!(d.asks_due(&states, &us, t0 + ASK_FIRST).len(), 1);
        assert!(d.asks_due(&states, &us, t0 + ASK_FIRST + ASK_FIRST).is_empty(), "the gap doubled");
        let mut at = t0 + ASK_FIRST;
        for _ in 0..30 {
            at += ASK_CEILING;
            assert_eq!(d.asks_due(&states, &us, at).len(), 1, "never past the ceiling");
        }
        d.rows.insert(k.server_id.clone(), k.recovery.as_ref().unwrap().trigger_ms);
        assert!(d.asks_due(&states, &us, at + ASK_CEILING).is_empty(), "a notice that applies ends the asks");
    }

    /// Review R3: news brings the next round forward at most once per ASK_FIRST, so a
    /// stream of it never keeps us asking.
    #[test]
    fn news_brings_the_next_ask_forward_once_per_first_gap() {
        let (k, _, us) = case();
        let sid = k.server_id.clone();
        let states: HashMap<String, ServerState> = [(sid.clone(), k.clone())].into_iter().collect();
        let mut d = Desk::default();
        let t0 = Instant::now();
        assert!(d.asks_due(&states, &us, t0).is_empty());
        let mut at = t0 + ASK_FIRST;
        for _ in 0..5 {
            assert_eq!(d.asks_due(&states, &us, at).len(), 1);
            at += d.asks[&sid].gap;
        }
        let quiet = at - d.asks[&sid].gap / 2;
        d.reset_asks(Some(&sid), quiet);
        assert_eq!(d.asks_due(&states, &us, quiet + Duration::from_secs(2)).len(), 1, "news brings a round");
        d.reset_asks(Some(&sid), quiet + Duration::from_millis(2500));
        assert!(d.asks_due(&states, &us, quiet + Duration::from_secs(5)).is_empty(), "news again within ASK_FIRST brings none");
    }

    /// Gap 2 of the build: a lock the owner moved past what we hold brings the next ask
    /// within seconds, once per lock; reads of the same lock and servers we do not ask
    /// about change nothing.
    #[test]
    fn a_lock_move_brings_the_next_ask_soon() {
        let (k, _, us) = case();
        let sid = k.server_id.clone();
        let states: HashMap<String, ServerState> = [(sid.clone(), k.clone())].into_iter().collect();
        let mut d = Desk::default();
        let t0 = Instant::now();
        d.note_lock("other", Some(9), Some(1), t0);
        assert!(d.asks.is_empty(), "a server we do not ask about keeps no mark");
        assert!(d.asks_due(&states, &us, t0).is_empty());
        let mut at = t0 + ASK_FIRST;
        for _ in 0..5 {
            assert_eq!(d.asks_due(&states, &us, at).len(), 1);
            at += d.asks[&sid].gap;
        }
        let quiet = at - Duration::from_secs(1) - d.asks[&sid].gap / 2;
        let soon = quiet + Duration::from_secs(3);
        d.note_lock(&sid, Some(4), Some(4), quiet);
        assert!(d.asks_due(&states, &us, soon).is_empty(), "the lock we hold is no move");
        d.note_lock(&sid, Some(5), Some(4), quiet);
        assert_eq!(d.asks_due(&states, &us, soon).len(), 1, "a moved lock brings the ask within seconds");
        let later = soon + Duration::from_secs(3);
        d.note_lock(&sid, Some(5), Some(4), later);
        assert!(d.asks_due(&states, &us, later + Duration::from_millis(2500)).is_empty(), "the same lock read again moves nothing");
        d.note_lock(&sid, None, Some(4), later);
        assert!(d.asks_due(&states, &us, later + Duration::from_secs(1)).is_empty(), "no chain read, no move");
    }

    /// x2-hs286: the lock keeper reads (never writes) the chain of each server we ask
    /// about, at most once per gap, and of no server our fold counts us in: the lock move
    /// is how such a member hears of the owner's settling.
    #[test]
    fn a_server_we_ask_about_has_its_chain_read() {
        let (k, _, us) = case();
        let sid = k.server_id.clone();
        let w = world();
        let counted = member_of(&w, MEMBER, MEMBER_PHONE, false);
        let states: HashMap<String, ServerState> = [(sid.clone(), k.clone()), ("counted".to_string(), counted)].into_iter().collect();
        let mut d = Desk::default();
        d.asks_due(&states, &us, Instant::now());
        let asking: Vec<String> = d.asking().cloned().collect();
        assert_eq!(asking, vec![sid.clone()], "precondition: we ask about the server in question alone");
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut keeper = super::super::lock_keeper::LockKeeper::default();
        let counted_too = [sid.clone(), "counted".to_string()];
        keeper.read_in_question(&states, counted_too.iter(), &us, &tx);
        keeper.read_in_question(&states, counted_too.iter(), &us, &tx);
        let mut reads = Vec::new();
        while let Ok(cmd) = rx.try_recv() {
            match cmd {
                super::super::ws_client::WsCommand::LockGet { locks } => reads.extend(locks),
                other => panic!("the keeper wrote {other:?}"),
            }
        }
        assert_eq!(reads, vec![(sid, k.anchor_owner().expect("anchored"))], "one read, of the server in question only");
    }
}
