//! Who leads a server's MLS groups while the owner is away (design g13w2-f, "standing").
//!
//! Candidates rank by role tier, then by the position of their current membership in
//! the signed fold, then by id, so a master id anyone can grind buys no precedence.
//! Every anchored server leads by standing, and its groups take no leaf without the
//! tally capability (the ratchet). A Legacy server has no provable fold to rank by:
//! it keeps the lowest-id rule until the owner's checkpoint anchors it.

use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};
use std::time::{Duration, Instant};

use crate::crdt::hlc::HlcTimestamp;
use crate::crdt::operations::MemberRole;
use crate::crdt::server_state::{Anchor, ServerState};
use crate::crypto::mls_tally::LeafRecord;
use crate::crypto::MlsManager;

type Peers = HashMap<String, HashSet<String>>;

/// Where a current membership sits in the fold; `Max` sorts after every clock.
#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Pos {
    At(HlcTimestamp),
    Max,
}

/// Every current member's position: the least fixed point of
/// `pos(M) = min over M's admitters a of max(hlc_a, pos(a))`, where an admitter that is
/// no longer a member reads `Max` and a span nobody is recorded admitting reads its own
/// opening clock. Settled in increasing order, so it depends on the ops alone and never
/// on map order, and nobody ever ranks before whoever admitted them.
pub(crate) fn positions(state: &ServerState) -> HashMap<String, Pos> {
    let mut pos: HashMap<String, Pos> = HashMap::new();
    let mut by_author: HashMap<&str, Vec<(&str, &HlcTimestamp)>> = HashMap::new();
    let mut heap: BinaryHeap<Reverse<(Pos, String)>> = BinaryHeap::new();
    for member in state.members.keys() {
        let open = state.member_record.get(member).and_then(|spans| spans.last()).filter(|s| s.until_ms == u64::MAX);
        let seed = match open {
            Some(span) if span.admitted.is_empty() => Pos::At(opened_at(state, member)),
            _ => Pos::Max,
        };
        for (author, hlc) in open.map(|s| s.admitted.as_slice()).unwrap_or_default() {
            if state.members.contains_key(author) {
                by_author.entry(author.as_str()).or_default().push((member.as_str(), hlc));
            }
        }
        if seed != Pos::Max {
            heap.push(Reverse((seed.clone(), member.clone())));
        }
        pos.insert(member.clone(), seed);
    }
    let mut settled: HashSet<String> = HashSet::new();
    while let Some(Reverse((at, member))) = heap.pop() {
        if !settled.insert(member.clone()) || pos.get(&member) != Some(&at) {
            continue;
        }
        let Pos::At(at_hlc) = &at else { break };
        for (admittee, hlc) in by_author.get(member.as_str()).into_iter().flatten() {
            let candidate = Pos::At((*hlc).max(at_hlc).clone());
            if pos.get(*admittee).is_some_and(|p| candidate < *p) {
                pos.insert(admittee.to_string(), candidate.clone());
                heap.push(Reverse((candidate, admittee.to_string())));
            }
        }
    }
    pos
}

/// The clock that opened `member`'s current span: its full HLC, else (for spans
/// written before 0.13) its physical time alone; the latest possible without one.
fn opened_at(state: &ServerState, member: &str) -> HlcTimestamp {
    let open = state.member_record.get(member).and_then(|spans| spans.last()).filter(|s| s.until_ms == u64::MAX);
    match open {
        Some(span) => span.from_hlc.clone().unwrap_or(HlcTimestamp { physical_ms: span.from_ms, counter: 0, actor: String::new() }),
        None => HlcTimestamp { physical_ms: u64::MAX, counter: u32::MAX, actor: String::new() },
    }
}

fn tier(state: &ServerState, master: &str) -> u8 {
    match state.get_role(master) {
        MemberRole::Owner => 0,
        MemberRole::Admin => 1,
        MemberRole::Moderator => 2,
        _ => 3,
    }
}

/// `masters` ordered by standing, first = leads: role tier, position, the member's own
/// opening clock, then the id.
pub(crate) fn rank_masters(state: &ServerState, masters: impl IntoIterator<Item = String>) -> Vec<String> {
    // Section 8.8 (RC32-8): a recovery with no floor ranks by the pre-trigger state over
    // the server group's SEAT, so a puppet with a ground id never leads a founding-op state.
    let held = state.recovery.as_deref().filter(|_| !state.floor_holds());
    let judged: &ServerState = held.map(|r| &*r.pre).unwrap_or(state);
    let pos = positions(judged);
    let mut keyed: Vec<((bool, u8, Pos, HlcTimestamp), String)> = masters
        .into_iter()
        .map(|m| {
            let p = pos.get(&m).cloned().unwrap_or(Pos::Max);
            let unseated = held.is_some() && state.recovery_hold(None, &m) != crate::crdt::hold::Hold::Seat;
            ((unseated, tier(judged, &m), p, opened_at(judged, &m)), m)
        })
        .collect();
    keyed.sort();
    keyed.dedup_by(|a, b| a.1 == b.1);
    keyed.into_iter().map(|(_, m)| m).collect()
}

/// The first of `masters` by standing.
pub(crate) fn first_by_standing(state: &ServerState, masters: impl IntoIterator<Item = String>) -> Option<String> {
    rank_masters(state, masters).into_iter().next()
}

/// How a replica picks who leads one group.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) enum Rule {
    /// A Legacy server whose tree still holds a leaf without the tally: the lowest
    /// online master id, as every replica of it agrees.
    #[default]
    Old,
    /// An anchored server. Candidates are the masters with an online device holding a
    /// bound leaf in our tree of the group ([`Holders`]), or the CRDT's qualifiers
    /// (`None`) where we hold no copy of the group.
    Standing(Option<Holders>),
    /// A Legacy view of an all-declaring tree, whose anchored replicas lead by
    /// standing: elects by the old rule but never acts.
    Abstain,
}

impl Rule {
    pub(crate) fn on(&self) -> bool {
        matches!(self, Rule::Standing(_))
    }

    /// Whether this replica may act as leader (commit, serve catch-ups, ask for leaves).
    pub(crate) fn may_lead(&self) -> bool {
        !matches!(self, Rule::Abstain)
    }

    /// Whether `master` may stand for election: under standing, one of its online
    /// devices holds a bound leaf in our tree, when we hold one. This device counts as
    /// online, never our other devices: every replica must reach the same verdict from
    /// the same presence. An owner whose only online device is leafless answers nothing
    /// for the group.
    ///
    /// Never whether the leaf declares the tally: that is what a missed commit leaves
    /// stale, so two copies of a fork would each keep the other side out and never probe
    /// across. A leaf from before the tally refreshes when its device commits.
    pub(crate) fn admits(&self, master: &str, _local_master: &str, peers: &Peers) -> bool {
        let Rule::Standing(Some(Holders { leaves, us, declaring, .. })) = self else { return true };
        let online = |device: &str| device == us || peers.values().any(|room| room.contains(device));
        if knobs::on(knobs::Knob::Rule014, us) {
            let declaring_online = leaves.keys().any(|d| declaring.contains(d) && online(d));
            return leaves.iter().any(|(d, m)| m == master && (declaring.contains(d) || !declaring_online) && online(d));
        }
        leaves.iter().any(|(device, m)| m == master && online(device))
    }

    /// Whether our probes found `master` silent in this group ([`LeadBook::skipped`]).
    /// Every device holding a copy echoes a direct probe, so a silent master's leaf in
    /// our tree is one no device of it can commit from: a Welcome it holds or never got.
    pub(crate) fn silent(&self, master: &str) -> bool {
        matches!(self, Rule::Standing(Some(h)) if h.silent.contains(master))
    }
}

/// The bound leaves of our tree of a group, device -> master, and this device's id
/// (`us`), the one device presence lists never show us.
#[derive(Clone, Debug, Default)]
pub(crate) struct Holders {
    pub(crate) leaves: HashMap<String, String>,
    pub(crate) us: String,
    /// The devices whose leaves declare the tally, read only by a device standing in for 0.14.
    pub(crate) declaring: HashSet<String>,
    /// Masters our probes found silent here ([`Rule::silent`]); this replica's alone.
    pub(crate) silent: HashSet<String>,
}

#[cfg(test)]
impl From<HashMap<String, String>> for Holders {
    /// Every leaf declaring the tally (tests only: production reads declarations from the tree).
    fn from(leaves: HashMap<String, String>) -> Self {
        let declaring = leaves.keys().cloned().collect();
        Holders { leaves, declaring, ..Default::default() }
    }
}

/// Every leaf bound and declaring the tally capability. `declares`, never `capable`, so
/// a later tally layout cannot change what older replicas read.
pub(crate) fn tree_declares(records: &[LeafRecord]) -> bool {
    !records.is_empty() && records.iter().all(|r| r.identity.is_some() && r.declares)
}

impl PartialEq for Holders {
    fn eq(&self, other: &Self) -> bool {
        self.leaves == other.leaves && self.us == other.us && self.silent == other.silent
    }
}

impl Eq for Holders {}

fn holders(records: &[LeafRecord]) -> Holders {
    let leaves = records.iter().filter_map(|r| r.identity.as_ref().map(|i| (i.device.clone(), i.master.clone())));
    let declaring = records.iter().filter(|r| r.declares).filter_map(|r| r.identity.as_ref().map(|i| i.device.clone())).collect();
    Holders { leaves: leaves.collect(), declaring, ..Default::default() }
}

/// Whether every leaf a commit writes into the group must declare the tally (the
/// ratchet): always in an anchored server, in a Legacy one once its tree declares.
pub(crate) fn ratchet_on(state: &ServerState, tree: &[LeafRecord]) -> bool {
    state.anchor() != Anchor::Legacy || tree_declares(tree)
}

/// Whether the ratchet takes `master`'s leaf without the tally: only the owner of a
/// Legacy server, whose old device keeps that server on the old rule by choice.
pub(crate) fn ratchet_exempts(state: &ServerState, master: &str) -> bool {
    state.anchor() == Anchor::Legacy && super::crypto_handler::is_anchor_owner(state, master)
}

/// The rule for `group_key` (the server group or a restricted channel's subgroup).
pub(crate) fn rule(mls: &MlsManager, state: &ServerState, group_key: &str) -> Rule {
    let (server_id, channel) = crate::crypto::split_group_key(group_key);
    let subgroup = channel.map(|_| mls.has_group(group_key).then(|| mls.leaf_records(group_key)));
    let mut rule = rule_from(&mls.leaf_records(&server_id), state.anchor() == Anchor::Legacy, subgroup.as_ref().map(Option::as_deref));
    if let Rule::Standing(Some(holders)) = &mut rule {
        holders.us = mls.credential_identity();
        holders.silent = mls.lead.skipped(group_key);
    }
    rule
}

/// [`rule`] for who answers a join ask: an owner holding no MLS copy still answers joins
/// from the CRDT, so our probes' silence never passes it over there (two answerers).
pub(crate) fn join_rule(mls: &MlsManager, state: &ServerState, server_id: &str) -> Rule {
    let mut rule = rule(mls, state, server_id);
    if let Rule::Standing(Some(holders)) = &mut rule {
        holders.silent.clear();
    }
    rule
}

/// The rule over our trees: the server group's records (empty when we hold no copy),
/// whether our anchor is Legacy, and for a subgroup key its records when we hold it.
fn rule_from(server_records: &[LeafRecord], legacy: bool, subgroup: Option<Option<&[LeafRecord]>>) -> Rule {
    if legacy {
        return if tree_declares(server_records) { Rule::Abstain } else { Rule::Old };
    }
    let held = |records: &[LeafRecord]| (!records.is_empty()).then(|| holders(records));
    match subgroup {
        None => Rule::Standing(held(server_records)),
        Some(records) => Rule::Standing(records.and_then(held)),
    }
}

/// How long a leafless asker waits on a target that neither acked nor seated it.
pub(crate) const WALK_STEP: Duration = Duration::from_secs(6);
/// The longest gap between two passes of one walk: the ordinary re-ask.
pub(crate) const PASS_EVERY: Duration = super::swarm::MLS_BOOTSTRAP_TIMEOUT;

/// The least time a walk's pass `passes` (0 = the first) runs before the next may start:
/// [`WALK_STEP`], doubling per pass up to [`PASS_EVERY`]. A target that said Cannot may
/// soon learn of our admission, so the first retries come quickly; two leafless members
/// that keep answering each other Cannot settle at one fresh package a minute.
pub(crate) fn pass_gap(passes: u32) -> Duration {
    WALK_STEP.saturating_mul(1u32 << passes.min(8)).min(PASS_EVERY)
}

/// A required probe unanswered this long counts as silence.
pub(crate) const SILENCE_AFTER: Duration = Duration::from_secs(15);
/// How long our own fresh restriction lets us found its subgroup without asking first.
pub(crate) const FRESH_FOR: Duration = Duration::from_secs(60);
/// How long a subgroup we may read goes without our copy before we ask its coordinator
/// ourselves: a seat already under way (the committer's pull, a reconcile's ask, a
/// Welcome on its way) lands well within it, and a second package would cost an epoch.
pub(crate) const LOST_COPY_GRACE: Duration = Duration::from_secs(10);
/// How long a silent responder is skipped, and the window holding at most one skip.
pub(crate) const SKIP_FOR: Duration = Duration::from_secs(600);
/// A silence clock starts only on a probe at least this long after the previous one
/// to the same responder: the answerer's own hint cooldown may drop closer ones.
pub(crate) const PROBE_SPACING: Duration = Duration::from_secs(20);

/// How long a repair request we answered, and the committer its forward names, count:
/// our window for the repair's Welcome (`mls_authority::ASKED_WINDOW`).
const REPAIR_ASK_FOR: Duration = Duration::from_secs(120);

/// The most repair invitations kept at once; only this device's own sends stamp them.
const MAX_INVITES: usize = 4096;

/// What a KeyPackage's receiver did with it (`HavenMessage::MlsKeyPackageAck`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub(crate) enum KpOutcome {
    /// Queued for its own commit.
    Commit,
    /// Passed on to the coordinator its gate names.
    Forwarded,
    /// Holds no group and will not found one, or refuses the package.
    #[default]
    Cannot,
    /// Holds the group but cannot seat the sender now (its view lags the sender's
    /// admission, no forward went out, no fit committer): an asker's founding waits on
    /// it as on a seat claim. A build before it drops the ack unread, as no answer.
    Holds,
}

/// Whether `via`, the committer a forward of our repair package names, may seat us: the
/// anchored owner, or a current unbanned member holding a bound leaf in our tree. Never
/// required to be the forwarder's coordinator, whose view of who is online is its own.
pub(crate) fn may_commit_named_repair(state: &ServerState, bound_masters: &[String], via: &str) -> bool {
    state.anchor_owner().as_deref() == Some(via)
        || (state.members.contains_key(via) && !state.is_banned(via) && bound_masters.iter().any(|m| m == via))
}

/// The id an ack names a package by: hex of the first 16 bytes of its SHA-256.
pub(crate) fn package_tag(key_package: &[u8]) -> String {
    use sha2::{Digest, Sha256};
    hex::encode(&Sha256::digest(key_package)[..16])
}

/// One device a walk's pass asked, and what it answered.
#[derive(Clone, Debug)]
struct DeviceAsk {
    device: String,
    master: String,
    sent: Instant,
    answer: Option<KpOutcome>,
}

/// A master's empty seat claims before its claims count as silence: claims no Welcome
/// followed within `mls_authority::ASKED_WINDOW`.
pub(crate) const CLAIM_TRIES: usize = 2;
/// Finished passes seat claims may hold a founding for, whoever made them: a member
/// that keeps claiming a seat it never gives, or several taking turns, cannot hold a
/// group unfounded for good; the fork heal covers a real holder that slipped.
pub(crate) const HOLD_PASSES: u32 = 3;
/// Targets a pass that asks all at once reaches per batch tick.
pub(crate) const WALK_FANOUT: usize = 32;

/// One leafless ask in flight for a group.
#[derive(Clone, Debug)]
struct Walk {
    /// Masters asked in this pass, in order.
    asked: Vec<String>,
    /// A pass asking every target at once ([`LeadBook::begin_walk_pass`]): the masters,
    /// frozen when it began, it has yet to send to. None for a walk of one target at a time.
    pending: Option<Vec<String>>,
    /// The package this pass sends to every target, so a slow committer and a later
    /// forward of the same bytes never seat us twice.
    package: Vec<u8>,
    /// Every device this pass asked: a late answer from an earlier target still counts.
    asks: Vec<DeviceAsk>,
    /// When the newest ask went out.
    sent: Instant,
    /// When this pass began and how many passes came before it ([`pass_gap`]).
    pass_started: Instant,
    passes: u32,
    /// The membership it serves ([`membership_span`]).
    span: usize,
    /// A target of this pass was stepped past with no answer at all.
    quiet: bool,
    /// Finished passes in a row that no live seat claim held.
    unseated_passes: u32,
    /// Masters that claimed a seat in this pass, at their first claim.
    claims: HashMap<String, Instant>,
    /// The claims of finished passes, per master (the newest few).
    claim_log: HashMap<String, Vec<Instant>>,
    /// Finished passes a live seat claim held ([`HOLD_PASSES`]).
    held_passes: u32,
}

impl Walk {
    fn new(span: usize) -> Self {
        let now = Instant::now();
        Self {
            asked: Vec::new(),
            pending: None,
            package: Vec::new(),
            asks: Vec::new(),
            sent: now,
            pass_started: now,
            passes: 0,
            span,
            quiet: false,
            unseated_passes: 0,
            claims: HashMap::new(),
            claim_log: HashMap::new(),
            held_passes: 0,
        }
    }

    /// What `master` answered in this pass: a seat claim from any of its devices, Cannot
    /// once every device asked said so, else nothing yet.
    fn answer_of(&self, master: &str) -> Option<KpOutcome> {
        let mut theirs = self.asks.iter().filter(|a| a.master == master).peekable();
        theirs.peek()?;
        let mut all_cannot = true;
        for ask in theirs {
            match ask.answer {
                Some(KpOutcome::Cannot) => {}
                Some(claim) => return Some(claim),
                None => all_cannot = false,
            }
        }
        all_cannot.then_some(KpOutcome::Cannot)
    }

    fn reached(&self, master: &str) -> bool {
        self.asks.iter().any(|a| a.master == master)
    }

    /// When `master`'s devices were asked in this pass.
    fn sent_to(&self, master: &str) -> Instant {
        self.asks.iter().filter(|a| a.master == master).map(|a| a.sent).max().unwrap_or(self.sent)
    }

    /// Whether `master` is done with in this pass: it answered, nothing of it was
    /// reached, or [`WALK_STEP`] passed.
    fn due(&self, master: &str, now: Instant) -> bool {
        self.answer_of(master).is_some() || !self.reached(master) || now.saturating_duration_since(self.sent_to(master)) >= WALK_STEP
    }

    /// `master`'s claims, this pass's included, that no Welcome followed in time.
    fn empty_claims(&self, master: &str, now: Instant) -> usize {
        let old = |at: &Instant| now.saturating_duration_since(*at) >= super::mls_authority::ASKED_WINDOW;
        self.claim_log.get(master).map_or(0, |log| log.iter().filter(|at| old(at)).count())
            + self.claims.get(master).filter(|at| old(at)).map_or(0, |_| 1)
    }

    /// Whether `master`'s claim in this pass still holds a founding.
    fn claim_live(&self, master: &str, now: Instant) -> bool {
        self.held_passes < HOLD_PASSES && self.claims.contains_key(master) && self.empty_claims(master, now) < CLAIM_TRIES
    }

    fn live_claim(&self, now: Instant) -> bool {
        self.claims.keys().any(|m| self.claim_live(m, now))
    }

    /// A claim of this pass that no longer holds the founding counts as silence.
    fn stale_claim(&self, now: Instant) -> bool {
        self.claims.keys().any(|m| !self.claim_live(m, now))
    }

    /// A target that took our package (Commit or Forwarded, not Holds) and still counts:
    /// its Welcome is on the way, so no new pass begins before the ordinary re-ask.
    fn seating(&self, now: Instant) -> bool {
        self.asks.iter().any(|a| matches!(a.answer, Some(KpOutcome::Commit | KpOutcome::Forwarded)) && self.claim_live(&a.master, now))
    }

    /// The walk moves past its current target: one that never answered marks the pass quiet.
    fn step_past(&mut self) {
        if self.pending.is_none()
            && let Some(current) = self.asked.last()
            && self.reached(current)
            && self.answer_of(current).is_none()
        {
            self.quiet = true;
        }
    }

    /// A pass ends: its claims go to the log, and whether one held it is counted.
    fn finish_pass(&mut self, now: Instant) {
        if self.live_claim(now) {
            self.held_passes = self.held_passes.saturating_add(1);
            self.unseated_passes = 0;
        } else {
            self.unseated_passes = self.unseated_passes.saturating_add(1);
        }
        for (master, at) in std::mem::take(&mut self.claims) {
            let log = self.claim_log.entry(master).or_default();
            log.push(at);
            if log.len() > CLAIM_TRIES + 2 {
                log.remove(0);
            }
        }
        self.quiet = false;
        self.asked.clear();
        self.asks.clear();
        self.pending = None;
        self.pass_started = now;
        self.passes = self.passes.saturating_add(1);
    }

    /// Record `devices` of `master` as asked now.
    fn ask(&mut self, master: &str, devices: Vec<String>, now: Instant) {
        if !self.asked.iter().any(|m| m == master) {
            self.asked.push(master.to_string());
        }
        for device in devices {
            self.asks.retain(|a| a.device != device);
            self.asks.push(DeviceAsk { device, master: master.to_string(), sent: now, answer: None });
        }
        self.sent = now;
    }
}

#[derive(Default)]
struct Inner {
    walks: HashMap<String, Walk>,
    /// (group, responder master) -> when our last required probe to it went out.
    probed: HashMap<(String, String), Instant>,
    /// (group, responder master) -> a required probe whose answer is still due.
    clocks: HashMap<(String, String), Instant>,
    /// group -> (skipped master, when).
    skips: HashMap<String, (String, Instant)>,
    /// group -> the owner master our probes went to ([`LeadBook::note_owner`]).
    owners: HashMap<String, String>,
    /// group -> (the skipped owner, when): its own slot, so a responder's skip never
    /// swallows the owner's silence. Ended by contact only ([`LeadBook::heard`]).
    owner_skips: HashMap<String, (String, Instant)>,
    /// group -> (the master whose repair request we answered, our package's tag, when).
    answers: HashMap<String, (String, String, Instant)>,
    /// group -> (the master whose repair request we answered, the master it forwarded
    /// our package to, when).
    delegates: HashMap<String, (String, String, Instant)>,
    /// (group, master) -> when this device last sent that master an epoch probe or hint,
    /// a fork-stay deferral or a repair ask (HOL-SEC-209).
    invites: HashMap<(String, String), Instant>,
    /// group -> (our epoch, the master that sent another commit into it, when).
    forks: HashMap<String, (u64, String, Instant)>,
    /// (subgroup, member master) -> when we last asked it for a KeyPackage to seat it.
    pulls: HashMap<(String, String), Instant>,
    /// subgroup -> when our own command made its channel restricted: nobody holds it yet.
    fresh: HashMap<String, Instant>,
    /// (group, device) -> (its master, when that device asked US, holding no copy, for
    /// a leaf there).
    seatless: HashMap<(String, String), (String, Instant)>,
    /// subgroup -> since when we may read it, hold its server group and no copy of it
    /// ([`LeadBook::lost_copies_at`]); only groups judged so on the last pass.
    missing: HashMap<String, Instant>,
    /// Server rooms this relay session listed us the members of ([`LeadBook::list_room`]).
    listed: HashSet<String>,
    /// group -> KeyPackages that reached us, holding no copy, while we asked first.
    held: HashMap<String, Vec<HeldPackage>>,
}

/// A KeyPackage, verified as the KeyPackage arm verifies one, that reached a device
/// holding no copy of its group while that device's founding waited on its walk: the
/// asker re-asks only a pass later, so the founding seats it from here.
#[derive(Clone, Debug)]
pub(crate) struct HeldPackage {
    pub(crate) leaf: crate::crypto::LeafIdentity,
    pub(crate) package: Vec<u8>,
    pub(crate) from_sibling: bool,
    at: Instant,
}

/// Held KeyPackages per group, per master within a group, and in all ([`LeadBook::hold_package`]).
pub(crate) const HELD_PER_GROUP: usize = 32;
pub(crate) const HELD_PER_MASTER: usize = 4;
pub(crate) const HELD_TOTAL: usize = 128;

/// RAM-only bookkeeping of the leaders a device talks to: leafless walks and silent
/// catch-up responders. Never persisted; a restart starts both afresh.
#[derive(Default)]
pub(crate) struct LeadBook {
    /// Boxed: `MlsManager` holds this inline and debug frames (the event loop,
    /// the fetch node) keep several copies of the manager, so every table here would
    /// cost the 2 MiB Windows worker stack that many times over (0xc00000fd).
    inner: std::sync::Mutex<Box<Inner>>,
}

impl LeadBook {
    fn with<R>(&self, f: impl FnOnce(&mut Inner) -> R) -> R {
        let mut g = self.inner.lock().unwrap_or_else(|p| p.into_inner());
        f(&mut g)
    }

    /// The walk's package for `group_key`, if a pass is under way. None once a target
    /// said it commits it: asked again, that commit's Welcome never came, and the same
    /// bytes would only read as already seated.
    pub(crate) fn walk_package(&self, group_key: &str) -> Option<Vec<u8>> {
        self.with(|i| {
            i.walks
                .get(group_key)
                .filter(|w| !w.asks.iter().any(|a| a.answer == Some(KpOutcome::Commit)) && !w.package.is_empty())
                .map(|w| w.package.clone())
        })
    }

    fn walk_entry<'a>(i: &'a mut Inner, group_key: &str, span: usize) -> &'a mut Walk {
        i.walks.entry(group_key.to_string()).or_insert_with(|| Walk::new(span))
    }

    /// Keep a package minted before the walk could send it (our join's), for its pass.
    pub(crate) fn keep_walk_package(&self, group_key: &str, package: Vec<u8>, span: usize) {
        self.settle_walk(group_key, span);
        self.with(|i| {
            let walk = Self::walk_entry(i, group_key, span);
            if walk.package.is_empty() {
                walk.package = package;
            }
        })
    }

    /// `target` counts as asked in this pass without a package: the relay's copy of its
    /// roster confirmed none of its devices (design ROSTER-CHECK).
    pub(crate) fn skip_walk_target(&self, group_key: &str, target: &str, span: usize) {
        self.settle_walk(group_key, span);
        self.with(|i| {
            let walk = Self::walk_entry(i, group_key, span);
            walk.step_past();
            walk.ask(target, Vec::new(), Instant::now());
        })
    }

    /// Masters already asked in this pass.
    pub(crate) fn walk_asked(&self, group_key: &str) -> Vec<String> {
        self.with(|i| i.walks.get(group_key).map(|w| w.asked.clone()).unwrap_or_default())
    }

    /// The master asked last in this pass.
    pub(crate) fn walk_target(&self, group_key: &str) -> Option<String> {
        self.with(|i| i.walks.get(group_key).and_then(|w| w.asked.last().cloned()))
    }

    /// Forget a walk of `group_key` that served another membership of ours than `span`.
    pub(crate) fn settle_walk(&self, group_key: &str, span: usize) {
        self.with(|i| {
            if i.walks.get(group_key).is_some_and(|w| w.span != span) {
                i.walks.remove(group_key);
            }
        })
    }

    /// Record an ask of `target` (its `devices`) with `package` for membership `span`;
    /// a full pass restarts. One target at a time: the server group's walk.
    pub(crate) fn note_walk_ask(&self, group_key: &str, target: &str, devices: Vec<String>, package: Vec<u8>, restart: bool, span: usize) {
        self.note_walk_ask_at(group_key, target, devices, package, restart, span, Instant::now());
    }

    #[allow(clippy::too_many_arguments)]
    pub(crate) fn note_walk_ask_at(&self, group_key: &str, target: &str, devices: Vec<String>, package: Vec<u8>, restart: bool, span: usize, now: Instant) {
        self.settle_walk(group_key, span);
        self.with(|i| {
            let walk = Self::walk_entry(i, group_key, span);
            walk.step_past();
            if restart {
                walk.finish_pass(now);
            }
            walk.pending = None;
            walk.package = package;
            walk.ask(target, devices, now);
        })
    }

    /// Begin a pass that asks every master of `targets` (frozen now) with `package`, at
    /// most [`WALK_FANOUT`] per tick ([`Self::next_walk_targets`]).
    pub(crate) fn begin_walk_pass(&self, group_key: &str, targets: Vec<String>, package: Vec<u8>, span: usize) {
        self.settle_walk(group_key, span);
        self.with(|i| {
            let now = Instant::now();
            let walk = Self::walk_entry(i, group_key, span);
            if !walk.asked.is_empty() || walk.pending.is_some() {
                walk.finish_pass(now);
            }
            walk.package = package;
            walk.pending = Some(targets);
        })
    }

    /// The next masters, at most `n`, a pass begun by [`Self::begin_walk_pass`] sends to,
    /// and its package; taken off the pass's list.
    pub(crate) fn next_walk_targets(&self, group_key: &str, n: usize) -> Option<(Vec<String>, Vec<u8>)> {
        self.with(|i| {
            let walk = i.walks.get_mut(group_key)?;
            let pending = walk.pending.as_mut().filter(|p| !p.is_empty())?;
            let take = pending.len().min(n);
            Some((pending.drain(..take).collect(), walk.package.clone()))
        })
    }

    /// `master` was sent this pass's package on `devices` (none reached: asked all the same).
    pub(crate) fn note_walk_reach(&self, group_key: &str, master: &str, devices: Vec<String>) {
        self.note_walk_reach_at(group_key, master, devices, Instant::now());
    }

    pub(crate) fn note_walk_reach_at(&self, group_key: &str, master: &str, devices: Vec<String>, now: Instant) {
        self.with(|i| {
            if let Some(walk) = i.walks.get_mut(group_key) {
                walk.ask(master, devices, now);
            }
        })
    }

    /// Whether the pass under way still has masters to send to.
    pub(crate) fn walk_pending(&self, group_key: &str) -> bool {
        self.with(|i| i.walks.get(group_key).and_then(|w| w.pending.as_ref()).is_some_and(|p| !p.is_empty()))
    }

    /// Whether a pass asking every target at once has heard from all of them, or waited
    /// [`WALK_STEP`] on each.
    #[cfg(test)]
    pub(crate) fn walk_pass_done(&self, group_key: &str) -> bool {
        self.walk_pass_done_at(group_key, Instant::now())
    }

    pub(crate) fn walk_pass_done_at(&self, group_key: &str, now: Instant) -> bool {
        self.with(|i| {
            i.walks.get(group_key).is_none_or(|w| {
                w.pending.as_ref().is_none_or(Vec::is_empty) && w.asked.iter().all(|m| w.due(m, now))
            })
        })
    }

    /// Whether the next pass of a walk asking all at once may begin: the last one is done
    /// ([`Self::walk_pass_done_at`]) and its gap ran out ([`pass_gap`]). A pass sent over
    /// several ticks waits on its last targets past the gap.
    pub(crate) fn walk_may_begin_pass(&self, group_key: &str) -> bool {
        self.walk_may_begin_pass_at(group_key, Instant::now())
    }

    pub(crate) fn walk_may_begin_pass_at(&self, group_key: &str, now: Instant) -> bool {
        let gap = self.with(|i| i.walks.get(group_key).is_none_or(|w| now.saturating_duration_since(w.pass_started) >= pass_gap(w.passes)));
        gap && self.walk_pass_done_at(group_key, now)
    }

    /// An ack from `device` for `tag`: counts only from a device this pass asked, for
    /// the package we sent it. A seat claim stands against a later Cannot.
    pub(crate) fn note_ack(&self, group_key: &str, device: &str, tag: &str, outcome: KpOutcome) -> bool {
        self.note_ack_at(group_key, device, tag, outcome, Instant::now())
    }

    pub(crate) fn note_ack_at(&self, group_key: &str, device: &str, tag: &str, outcome: KpOutcome, now: Instant) -> bool {
        self.with(|i| {
            let Some(walk) = i.walks.get_mut(group_key) else { return false };
            if package_tag(&walk.package) != tag {
                return false;
            }
            let Some(ask) = walk.asks.iter_mut().find(|a| a.device == device) else { return false };
            if ask.answer.is_none_or(|a| a == KpOutcome::Cannot) {
                ask.answer = Some(outcome);
            }
            let master = ask.master.clone();
            if outcome != KpOutcome::Cannot {
                walk.claims.entry(master.clone()).or_insert(now);
                i.seatless.retain(|(g, _), (m, _)| g != group_key || *m != master);
            }
            true
        })
    }

    /// Whether a walk that asked everyone may start a new pass ([`pass_gap`]). Two
    /// leafless members answer each other Cannot at once, and a pass on every answer
    /// mints a KeyPackage each tick.
    pub(crate) fn walk_may_restart(&self, group_key: &str) -> bool {
        self.with(|i| i.walks.get(group_key).is_none_or(|w| w.pass_started.elapsed() >= pass_gap(w.passes)))
    }

    /// Whether the walk should step on now. One target at a time: every device of the
    /// current target said it cannot seat us (or holds the group but cannot now), or
    /// nothing came back within [`WALK_STEP`]. All at once: targets are left to send to,
    /// or the pass is done. A target that commits or forwards our package (and still
    /// counts, [`CLAIM_TRIES`]) waits for the ordinary re-ask.
    pub(crate) fn walk_step_due(&self, group_key: &str) -> bool {
        self.with(|i| {
            let now = Instant::now();
            i.walks.get(group_key).is_some_and(|w| match &w.pending {
                Some(pending) => !pending.is_empty() || (w.asked.iter().all(|m| w.due(m, now)) && !w.seating(now)),
                None => w.asked.last().is_some_and(|t| match w.answer_of(t) {
                    Some(KpOutcome::Commit | KpOutcome::Forwarded) if w.claim_live(t, now) => false,
                    Some(_) => true,
                    None => now.saturating_duration_since(w.sent) >= WALK_STEP,
                }),
            })
        })
    }

    /// This device sent `master` an epoch probe or hint, deferred to its copy of a fork,
    /// or asked it to repair our leaf in `group_key`: for [`ASKED_WINDOW`] after, our
    /// catch-up responder may ask for the KeyPackage that repairs a leaf we hold.
    ///
    /// [`ASKED_WINDOW`]: super::mls_authority::ASKED_WINDOW
    pub(crate) fn note_repair_invite(&self, group_key: &str, master: &str) {
        self.note_repair_invite_at(group_key, master, Instant::now());
    }

    pub(crate) fn note_repair_invite_at(&self, group_key: &str, master: &str, at: Instant) {
        self.with(|i| {
            let window = super::mls_authority::ASKED_WINDOW;
            if i.invites.len() >= MAX_INVITES {
                i.invites.retain(|_, t| t.elapsed() < window);
            }
            if i.invites.len() >= MAX_INVITES
                && let Some(oldest) = i.invites.iter().min_by_key(|(_, t)| **t).map(|(k, _)| k.clone())
            {
                i.invites.remove(&oldest);
            }
            let slot = i.invites.entry((group_key.to_string(), master.to_string())).or_insert(at);
            *slot = (*slot).max(at);
        })
    }

    /// Whether this device invited `requester`'s repair of our leaf in `group_key`
    /// within [`ASKED_WINDOW`](super::mls_authority::ASKED_WINDOW).
    pub(crate) fn repair_invited(&self, group_key: &str, requester: &str) -> bool {
        self.with(|i| {
            i.invites.iter().any(|((g, m), at)| {
                g == group_key && at.elapsed() < super::mls_authority::ASKED_WINDOW && super::resolver::same_identity(m, requester)
            })
        })
    }

    /// Whether a device holding no copy of `group_key` may found it now (ask first): a
    /// pass of our walk asked every master of `order` (the online members who could seat
    /// us, less those whose every device asked us, [`Self::unseatless`]) and none took
    /// our package. A pass asking all at once judges the targets it froze when it began:
    /// a member arriving later waits for the next pass. A target that stayed silent, or
    /// whose seat claims came to nothing ([`CLAIM_TRIES`]), holds the founding for one
    /// more pass; seat claims hold it for at most [`HOLD_PASSES`] passes. With nobody to
    /// ask it may at once. A held Welcome is the caller's.
    pub(crate) fn nobody_seats(&self, group_key: &str, order: &[String]) -> bool {
        self.nobody_seats_at(group_key, order, Instant::now())
    }

    pub(crate) fn nobody_seats_at(&self, group_key: &str, order: &[String], now: Instant) -> bool {
        self.with(|i| {
            let Some(w) = i.walks.get(group_key) else { return order.is_empty() };
            if w.live_claim(now) {
                return false;
            }
            if order.is_empty() {
                return true;
            }
            // A target counts only while it may still seat us.
            let judged: Vec<&String> = match &w.pending {
                Some(_) => w.asked.iter().filter(|m| order.contains(m)).collect(),
                None => w.asked.last().filter(|t| order.contains(t)).into_iter().collect(),
            };
            let all_asked = match &w.pending {
                Some(pending) => pending.is_empty() && !w.asked.is_empty(),
                None => order.iter().all(|m| w.asked.contains(m)),
            };
            let done = judged.iter().all(|m| w.due(m, now));
            let silent = w.quiet || w.stale_claim(now) || judged.iter().any(|m| w.reached(m) && w.answer_of(m).is_none());
            all_asked && done && (!silent || w.unseated_passes >= 1)
        })
    }

    /// We answered `master`'s repair request in `group_key` with `key_package`.
    pub(crate) fn note_repair_answer(&self, group_key: &str, master: &str, key_package: &[u8]) {
        self.with(|i| {
            i.answers.insert(group_key.to_string(), (master.to_string(), package_tag(key_package), Instant::now()));
        })
    }

    /// `acker` says it forwarded the package tagged `package` to `via`: counted only from
    /// a device of the master we answered, for the package we answered it with, and only
    /// when `via` may commit a repair ([`may_commit_named_repair`]).
    pub(crate) fn note_repair_delegate(
        &self,
        group_key: &str,
        acker: &str,
        package: &str,
        via: &str,
        state: &ServerState,
        bound_masters: &[String],
    ) -> bool {
        if !may_commit_named_repair(state, bound_masters, via) {
            return false;
        }
        self.with(|i| {
            let Some((answered, tag, at)) = i.answers.get(group_key).cloned() else { return false };
            if at.elapsed() >= REPAIR_ASK_FOR || tag != package || !super::resolver::same_identity(acker, &answered) {
                return false;
            }
            i.delegates.insert(group_key.to_string(), (answered, via.to_string(), Instant::now()));
            true
        })
    }

    /// `master` sent a commit into `epoch`, ours, other than the one we merged.
    pub(crate) fn note_fork(&self, group_key: &str, epoch: u64, master: &str) {
        self.with(|i| {
            i.forks.insert(group_key.to_string(), (epoch, master.to_string(), Instant::now()));
        })
    }

    /// Whether `master` lately showed us a fork of `group_key` at `epoch`, still ours.
    pub(crate) fn forked_with(&self, group_key: &str, epoch: u64, master: &str) -> bool {
        self.with(|i| {
            i.forks.get(group_key).is_some_and(|(e, m, at)| {
                *e == epoch && at.elapsed() < SKIP_FOR && super::resolver::same_identity(m, master)
            })
        })
    }


    /// The master `requester` lately named as committing the repair we answered it with.
    pub(crate) fn repair_delegate(&self, group_key: &str, requester: &str) -> Option<String> {
        self.with(|i| {
            i.delegates
                .get(group_key)
                .filter(|(r, _, at)| r == requester && at.elapsed() < REPAIR_ASK_FOR)
                .map(|(_, via, _)| via.clone())
        })
    }

    /// We hold a leaf now: the walk is over.
    pub(crate) fn end_walk(&self, group_key: &str) {
        self.with(|i| {
            i.walks.remove(group_key);
        })
    }

    /// A required probe to `responder` went out; starts a silence clock only when the
    /// last one to it was at least [`PROBE_SPACING`] ago and `clocked` (the gate is on).
    pub(crate) fn note_probe(&self, group_key: &str, responder: &str, clocked: bool) {
        self.note_probe_at(group_key, responder, clocked, Instant::now());
    }

    pub(crate) fn note_probe_at(&self, group_key: &str, responder: &str, clocked: bool, now: Instant) {
        self.with(|i| {
            let key = (group_key.to_string(), responder.to_string());
            let spaced = i.probed.get(&key).is_none_or(|t| now.saturating_duration_since(*t) >= PROBE_SPACING);
            i.probed.insert(key.clone(), now);
            if clocked && spaced {
                i.clocks.entry(key).or_insert(now);
            }
        })
    }

    /// Whether the subgroup we commit for may ask `master` for a KeyPackage now, at most
    /// once per [`PASS_EVERY`] (an unanswered ask costs the member nothing but a reply it
    /// may refuse); notes the ask when it may.
    pub(crate) fn pull_due(&self, group_key: &str, master: &str) -> bool {
        self.pull_due_at(group_key, master, Instant::now())
    }

    pub(crate) fn pull_due_at(&self, group_key: &str, master: &str, now: Instant) -> bool {
        self.with(|i| {
            i.pulls.retain(|_, at| now.saturating_duration_since(*at) < PASS_EVERY);
            let key = (group_key.to_string(), master.to_string());
            if i.pulls.contains_key(&key) {
                return false;
            }
            i.pulls.insert(key, now);
            true
        })
    }

    /// Of `groups` (the subgroups we now may read and hold no copy of), those missing for
    /// [`LOST_COPY_GRACE`] or longer. Every group not in `groups` is forgotten, so the
    /// table holds at most the last pass's groups.
    pub(crate) fn lost_copies_at(&self, groups: &[String], now: Instant) -> Vec<String> {
        self.with(|i| {
            i.missing.retain(|g, _| groups.contains(g));
            groups
                .iter()
                .filter(|g| now.saturating_duration_since(*i.missing.entry((*g).clone()).or_insert(now)) >= LOST_COPY_GRACE)
                .cloned()
                .collect()
        })
    }

    /// `device` of `master` sent us, holding no copy of `group_key`, its KeyPackage for a
    /// leaf there: that device holds none either ([`PASS_EVERY`]).
    pub(crate) fn note_seatless(&self, group_key: &str, device: &str, master: &str) {
        self.note_seatless_at(group_key, device, master, Instant::now());
    }

    pub(crate) fn note_seatless_at(&self, group_key: &str, device: &str, master: &str, now: Instant) {
        self.with(|i| {
            i.seatless.retain(|_, (_, at)| now.saturating_duration_since(*at) < PASS_EVERY);
            i.seatless.insert((group_key.to_string(), device.to_string()), (master.to_string(), now));
        })
    }

    /// The masters of `targets` (each with its online devices) our ask-first pass still
    /// waits on: one leaves only once every online device of it asked us for a leaf, as
    /// a device holding the group never asks. One device never speaks for a sibling.
    pub(crate) fn unseatless(&self, group_key: &str, targets: &[(String, Vec<String>)]) -> Vec<String> {
        self.unseatless_at(group_key, targets, Instant::now())
    }

    pub(crate) fn unseatless_at(&self, group_key: &str, targets: &[(String, Vec<String>)], now: Instant) -> Vec<String> {
        self.with(|i| {
            i.seatless.retain(|_, (_, at)| now.saturating_duration_since(*at) < PASS_EVERY);
            let asked = |d: &String| i.seatless.contains_key(&(group_key.to_string(), d.clone()));
            targets
                .iter()
                .filter(|(_, devices)| devices.is_empty() || !devices.iter().all(asked))
                .map(|(m, _)| m.clone())
                .collect()
        })
    }

    /// This relay session listed the members of server room `room` (`shown`), or hides
    /// them (a door-locked room we prove no door of): until it lists them, a presence
    /// view with nobody in it says nothing about who is online.
    pub(crate) fn list_room(&self, room: &str, shown: bool) {
        self.with(|i| {
            if shown {
                i.listed.insert(room.to_string());
            } else {
                i.listed.remove(room);
            }
        })
    }

    /// A new relay session, or none: no room is listed until it says.
    pub(crate) fn forget_listings(&self) {
        self.with(|i| i.listed.clear())
    }

    /// Whether this relay session listed server room `room`'s members ([`Self::list_room`]).
    pub(crate) fn room_listed(&self, room: &str) -> bool {
        self.with(|i| i.listed.contains(room))
    }

    /// Keep `package` from `leaf` for `group_key` until we found it or a pass ends
    /// ([`PASS_EVERY`]); the newest package per device wins. Bounded per group, per master
    /// and in all: a full table gives way by the heaviest master's share, else refuses.
    pub(crate) fn hold_package(&self, group_key: &str, leaf: &crate::crypto::LeafIdentity, package: &[u8], from_sibling: bool) -> bool {
        self.hold_package_at(group_key, leaf, package, from_sibling, Instant::now())
    }

    pub(crate) fn hold_package_at(&self, group_key: &str, leaf: &crate::crypto::LeafIdentity, package: &[u8], from_sibling: bool, now: Instant) -> bool {
        self.with(|i| {
            Self::prune_held(i, now);
            let entry = HeldPackage { leaf: leaf.clone(), package: package.to_vec(), from_sibling, at: now };
            let group = i.held.entry(group_key.to_string()).or_default();
            if let Some(same) = group.iter_mut().find(|h| h.leaf.device == leaf.device) {
                *same = entry;
                return true;
            }
            if group.iter().filter(|h| h.leaf.master == leaf.master).count() >= HELD_PER_MASTER {
                return false;
            }
            if group.len() >= HELD_PER_GROUP && !Self::evict_heaviest(group, &leaf.master) {
                return false;
            }
            let total: usize = i.held.values().map(Vec::len).sum();
            if total >= HELD_TOTAL {
                // The heaviest master in all gives way, from its fullest group.
                let mut counts: HashMap<String, usize> = HashMap::new();
                for h in i.held.values().flatten() {
                    *counts.entry(h.leaf.master.clone()).or_default() += 1;
                }
                let ours = counts.get(&leaf.master).copied().unwrap_or(0);
                let Some((heavy, _)) = counts.into_iter().filter(|(_, c)| *c > ours + 1).max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(&a.0))) else {
                    return false;
                };
                let Some(victim) = i.held.values_mut().filter(|g| g.iter().any(|h| h.leaf.master == heavy)).max_by_key(|g| g.len()) else { return false };
                if let Some(pos) = victim.iter().position(|h| h.leaf.master == heavy) {
                    victim.remove(pos);
                }
            }
            i.held.entry(group_key.to_string()).or_default().push(entry);
            true
        })
    }

    /// Drops one package of the master holding the most in `group`, if it holds more
    /// than `newcomer` would.
    fn evict_heaviest(group: &mut Vec<HeldPackage>, newcomer: &str) -> bool {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for h in group.iter() {
            *counts.entry(h.leaf.master.as_str()).or_default() += 1;
        }
        let ours = counts.get(newcomer).copied().unwrap_or(0);
        let Some((heavy, _)) = counts.into_iter().filter(|(_, c)| *c > ours + 1).max_by(|a, b| a.1.cmp(&b.1).then_with(|| b.0.cmp(a.0))) else {
            return false;
        };
        let heavy = heavy.to_string();
        match group.iter().position(|h| h.leaf.master == heavy) {
            Some(pos) => {
                group.remove(pos);
                true
            }
            None => false,
        }
    }

    fn prune_held(i: &mut Inner, now: Instant) {
        for group in i.held.values_mut() {
            group.retain(|h| now.saturating_duration_since(h.at) < PASS_EVERY);
        }
        i.held.retain(|_, g| !g.is_empty());
    }

    /// The groups holding KeyPackages still within their pass.
    pub(crate) fn held_groups(&self) -> Vec<String> {
        self.with(|i| {
            Self::prune_held(i, Instant::now());
            i.held.keys().cloned().collect()
        })
    }

    /// The KeyPackages held for `group_key` still within their pass.
    pub(crate) fn held_packages(&self, group_key: &str) -> Vec<HeldPackage> {
        self.with(|i| {
            Self::prune_held(i, Instant::now());
            i.held.get(group_key).cloned().unwrap_or_default()
        })
    }

    /// [`Self::held_packages`], ending the hold: the group is founded now.
    pub(crate) fn take_held_packages(&self, group_key: &str) -> Vec<HeldPackage> {
        self.with(|i| {
            Self::prune_held(i, Instant::now());
            i.held.remove(group_key).unwrap_or_default()
        })
    }

    /// Our own command just made the channel of subgroup `group_key` restricted: we may
    /// found it without asking, since no member can hold it yet.
    pub(crate) fn note_fresh_subgroup(&self, group_key: &str) {
        self.with(|i| {
            i.fresh.insert(group_key.to_string(), Instant::now());
        })
    }

    /// Whether [`Self::note_fresh_subgroup`] still holds for `group_key` ([`FRESH_FOR`]).
    pub(crate) fn fresh_subgroup(&self, group_key: &str) -> bool {
        self.with(|i| i.fresh.get(group_key).is_some_and(|at| at.elapsed() < FRESH_FOR))
    }

    /// The founding a fresh restriction allowed is spent.
    pub(crate) fn take_fresh_subgroup(&self, group_key: &str) {
        self.with(|i| {
            i.fresh.remove(group_key);
        })
    }

    /// `owner` is the owner of `group_key` our probes go to: its silence takes the owner's
    /// slot, never the one other responders share.
    pub(crate) fn note_owner(&self, group_key: &str, owner: &str) {
        self.with(|i| {
            i.owners.insert(group_key.to_string(), owner.to_string());
        })
    }

    /// Anything for the group from `master`: its clock stops and a skip of it ends.
    /// A master heard in a group holds a copy: no device of it speaks for it as seatless.
    pub(crate) fn heard(&self, group_key: &str, master: &str) {
        self.with(|i| {
            i.seatless.retain(|(g, _), (m, _)| g != group_key || m != master);
            i.clocks.remove(&(group_key.to_string(), master.to_string()));
            if i.skips.get(group_key).is_some_and(|(m, _)| m == master) {
                i.skips.remove(group_key);
            }
            if i.owner_skips.get(group_key).is_some_and(|(m, _)| m == master) {
                i.owner_skips.remove(group_key);
            }
        })
    }

    /// The responders our elections leave out for `group_key` right now: at most one,
    /// skipped once its clock ran past [`SILENCE_AFTER`], for [`SKIP_FOR`].
    pub(crate) fn skipped(&self, group_key: &str) -> HashSet<String> {
        self.skipped_at(group_key, Instant::now())
    }

    pub(crate) fn skipped_at(&self, group_key: &str, now: Instant) -> HashSet<String> {
        self.with(|i| {
            // The owner's skip has no window: `probe_silent_owners` keeps probing it, so
            // contact ends it, while a lapse would wait for a clock its steady probes never
            // space out to start.
            if i.skips.get(group_key).is_some_and(|(_, at)| now.saturating_duration_since(*at) >= SKIP_FOR) {
                i.skips.remove(group_key);
            }
            let owner = i.owners.get(group_key).cloned();
            let mut silent: Vec<(String, Instant)> = i
                .clocks
                .iter()
                .filter(|((g, _), started)| g == group_key && now.saturating_duration_since(**started) >= SILENCE_AFTER)
                .map(|((_, m), started)| (m.clone(), *started))
                .collect();
            silent.sort_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            // The owner's silence apart, one skip per window: a second silent responder
            // waits for this one's to lapse.
            let owners_clock = silent.iter().position(|(m, _)| owner.as_deref() == Some(m.as_str()));
            let others_first = silent.iter().position(|(m, _)| owner.as_deref() != Some(m.as_str()));
            for pos in [owners_clock, others_first].into_iter().flatten() {
                let master = silent[pos].0.clone();
                i.clocks.remove(&(group_key.to_string(), master.clone()));
                let slot = if owner.as_deref() == Some(master.as_str()) { &mut i.owner_skips } else { &mut i.skips };
                slot.entry(group_key.to_string()).or_insert((master, now));
            }
            [i.skips.get(group_key), i.owner_skips.get(group_key)].into_iter().flatten().map(|(m, _)| m.clone()).collect()
        })
    }
}

/// The member master `state`'s view counts `device` for, when no roster we hold places
/// it. A joiner meets co-members as strangers until its Welcome: the rosters the join
/// answer carried reach only that view, never the resolver. None for a device the
/// resolver places, a revoked device, any id the server or its view names as a master,
/// a device any view entry removed, or one two identities' rosters count.
pub(crate) fn view_master(state: &ServerState, device: &str) -> Option<String> {
    if super::resolver::resolve(device) != device
        || super::resolver::is_revoked(device)
        || state.authority.entry(device).is_some()
        || super::roster_book::server_names_master(state, device)
    {
        return None;
    }
    let mut counting = None;
    for m in state.authority.masters() {
        let Some(auth) = state.authority.entry(m).and_then(|e| e.auth.as_ref()) else { continue };
        if auth.removed.contains_key(device) {
            return None;
        }
        if auth.counts(device) {
            if counting.is_some() {
                return None;
            }
            counting = Some(m);
        }
    }
    // Last: it reads every link the resolver holds.
    counting.filter(|_| !super::resolver::is_known_master(device)).cloned()
}

/// The devices in a server's own room that only its view places ([`view_master`]), by
/// master: what a leafless walk adds to the resolver, built once per decision.
#[derive(Default)]
pub(crate) struct WalkView(Vec<(String, String)>);

impl WalkView {
    pub(crate) fn of(state: &ServerState, peers: &Peers) -> Self {
        let placed = peers
            .get(&state.server_id)
            .into_iter()
            .flatten()
            .filter_map(|d| view_master(state, d).map(|m| (d.clone(), m)))
            .collect();
        Self(placed)
    }

    /// Online CRDT members a leafless walk tries, in order: by standing, the owner first.
    pub(crate) fn order(&self, state: &ServerState, local_master: &str, peers: &Peers) -> Vec<String> {
        let online = state
            .members
            .keys()
            .filter(|m| {
                !super::resolver::same_identity(m, local_master)
                    && (super::crypto_handler::peer_is_reachable(peers, m) || self.0.iter().any(|(_, p)| p == *m))
            })
            .cloned();
        rank_masters(state, online)
    }

    /// The online devices of walk target `master`: those the resolver places, and those
    /// only the view places.
    pub(crate) fn devices(&self, master: &str, peers: &Peers) -> Vec<String> {
        let mut devices = super::crypto_handler::online_devices_for(peers, master);
        devices.extend(self.0.iter().filter(|(_, m)| m == master).map(|(d, _)| d.clone()));
        devices.sort();
        devices.dedup();
        devices
    }
}

/// Online CRDT members of a non-Legacy server by standing, the owner first, as the
/// resolver places them: the order every leader search but the leafless walk reads,
/// since their sends reach only devices the resolver places.
pub(crate) fn walk_order(state: &ServerState, local_master: &str, peers: &Peers) -> Vec<String> {
    WalkView::default().order(state, local_master, peers)
}

/// Which membership of ours a walk serves: a walk never outlives a leave, kick or
/// rejoin, each of which opens or closes a span.
pub(crate) fn membership_span(state: &ServerState, local_master: &str) -> usize {
    state.member_record.get(local_master).map_or(0, Vec::len)
}

/// The next master a leafless walk asks, and whether that starts a new pass.
pub(crate) fn next_walk_target(order: &[String], asked: &[String]) -> Option<(String, bool)> {
    match order.iter().find(|m| !asked.contains(m)) {
        Some(m) => Some((m.clone(), false)),
        None => order.first().map(|m| (m.clone(), true)),
    }
}

/// Whether a leafless device may answer `requester`'s KeyPackage request in a
/// non-Legacy server: the owner, or a master at or above its walk target by standing.
pub(crate) fn leafless_may_answer(state: &ServerState, requester: &str, walk_target: Option<&str>) -> bool {
    if state.get_role(requester) == MemberRole::Owner {
        return true;
    }
    let Some(target) = walk_target else { return false };
    if super::resolver::same_identity(requester, target) {
        return true;
    }
    rank_masters(state, [requester.to_string(), target.to_string()]).first().map(String::as_str) == Some(requester)
}

/// Tell the device that sent a KeyPackage what became of it ([`KpOutcome`]).
#[inline(never)]
pub(crate) fn ack_key_package(
    ws_cmd_tx: &tokio::sync::mpsc::UnboundedSender<super::ws_client::WsCommand>,
    peers: &Peers,
    device: &str,
    server_id: &str,
    channel_id: Option<String>,
    key_package: &[u8],
    outcome: KpOutcome,
    via: Option<&str>,
) {
    let msg = super::types::HavenMessage::MlsKeyPackageAck {
        server_id: server_id.to_string(),
        channel_id,
        package: package_tag(key_package),
        outcome,
        via: via.map(str::to_string),
    };
    super::crypto_handler::carry_key_package(ws_cmd_tx, peers, device, &msg);
}

/// Test-only switches, by device id. `OldLeaf`: the device mints leaves without the
/// tally and, like 0.12.2, never acks or forwards a KeyPackage. `NoRatchet`: its
/// committer skips the ratchet, and a group it founds requires no tally (one founded
/// before 0.14). `Rule014`: the device elects, judges answerers and gates repairs of its
/// leaf as 0.14.x did and states no copy in its KeyPackage requests. Its repair gate is
/// `may_repair_our_leaf` alone, stricter than 0.14.1, which also let its `heal_leader`
/// repair a held leaf after a heal ask: real 0.14.1 peers leave a slightly wider HOL-SEC-209
/// residual than the mixed tests show. `WelcomeOnReceipt`: a
/// hostile committer that queues every KeyPackage it receives, elected or not.
pub(crate) mod knobs {
    #[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
    pub(crate) enum Knob {
        OldLeaf,
        NoRatchet,
        Rule014,
        WelcomeOnReceipt,
    }

    #[cfg(test)]
    static SET: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<(Knob, String)>>> =
        std::sync::LazyLock::new(Default::default);

    #[cfg(test)]
    pub(crate) fn set(knob: Knob, device: &str, on: bool) {
        let mut set = SET.lock().unwrap_or_else(|p| p.into_inner());
        if on {
            set.insert((knob, device.to_string()));
        } else {
            set.remove(&(knob, device.to_string()));
        }
    }

    /// Whether `mls`'s own device runs as 0.14.x (`Rule014`); its id is read only in tests.
    #[inline]
    pub(crate) fn old_014(mls: &crate::crypto::MlsManager) -> bool {
        #[cfg(test)]
        {
            on(Knob::Rule014, &mls.credential_identity())
        }
        #[cfg(not(test))]
        {
            let _ = mls;
            false
        }
    }

    #[inline]
    pub(crate) fn on(knob: Knob, device: &str) -> bool {
        #[cfg(test)]
        {
            SET.lock().unwrap_or_else(|p| p.into_inner()).contains(&(knob, device.to_string()))
        }
        #[cfg(not(test))]
        {
            let _ = (knob, device);
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::admin_lww::AdminLwwReg;
    use crate::crdt::server_state::{MemberInfo, MemberSpan};

    /// A table added to the book must not widen `MlsManager`, which debug frames
    /// copy several times over on a 2 MiB Windows worker stack. Not on macOS, whose
    /// std `Mutex` is a lazily boxed pthread mutex one word wider.
    #[test]
    #[cfg(not(target_os = "macos"))]
    fn the_lead_book_stays_one_box_wide() {
        assert!(
            std::mem::size_of::<LeadBook>() <= 2 * std::mem::size_of::<usize>(),
            "LeadBook is {} bytes",
            std::mem::size_of::<LeadBook>()
        );
    }

    fn hlc(ms: u64) -> HlcTimestamp {
        HlcTimestamp { physical_ms: ms, counter: 0, actor: "a".into() }
    }

    /// A state whose `members` hold `(master, opened at, admitted by [(author, at)])`;
    /// the first is the owner (founder, no admitters).
    /// (master, opened at, admitted by [(author, at)]).
    type Row<'a> = (&'a str, u64, &'a [(&'a str, u64)]);

    fn state(members: &[Row]) -> ServerState {
        let mut s = ServerState::new("0123456789abcdef0123456789abcdef01234567".into(), "s".into(), members[0].0.into());
        for (m, at, by) in members {
            s.members.insert((*m).into(), MemberInfo { peer_id: (*m).into(), display_name: (*m).into() });
            s.member_record.insert(
                (*m).into(),
                vec![MemberSpan {
                    from_ms: *at,
                    until_ms: u64::MAX,
                    asked_at: 0,
                    from_hlc: Some(hlc(*at)),
                    admitted: by.iter().map(|(a, t)| ((*a).to_string(), hlc(*t))).collect(),
                    until_hlc: None,
                }],
            );
        }
        s
    }

    fn set_role(s: &mut ServerState, m: &str, role: MemberRole) {
        let p = role.priority();
        s.roles.insert(m.into(), AdminLwwReg::new(role, hlc(1), p));
    }

    fn ranked(s: &ServerState, masters: &[&str]) -> Vec<String> {
        rank_masters(s, masters.iter().map(|m| m.to_string()))
    }

    /// Unit 1: role tier first, then position, then the id; a non-member sorts last.
    #[test]
    fn rank_masters_orders_by_tier_then_position_then_id() {
        let mut s = state(&[
            ("own", 10, &[]),
            ("a_early", 20, &[("own", 20)]),
            ("b_late", 30, &[("own", 30)]),
            ("c_admin", 40, &[("own", 40)]),
            ("d_mod", 50, &[("own", 50)]),
            ("e_tie1", 60, &[("own", 60)]),
            ("f_tie2", 60, &[("own", 60)]),
        ]);
        set_role(&mut s, "c_admin", MemberRole::Admin);
        set_role(&mut s, "d_mod", MemberRole::Moderator);
        assert_eq!(
            ranked(&s, &["zz_stranger", "f_tie2", "b_late", "d_mod", "e_tie1", "a_early", "c_admin", "own"]),
            vec!["own", "c_admin", "d_mod", "a_early", "b_late", "e_tie1", "f_tie2", "zz_stranger"],
        );
        // An id grinding below everyone buys nothing.
        let mut s2 = s.clone();
        s2.members.insert("0000_ground".into(), MemberInfo { peer_id: "0000_ground".into(), display_name: String::new() });
        s2.member_record.insert(
            "0000_ground".into(),
            vec![MemberSpan { from_ms: 70, until_ms: u64::MAX, asked_at: 0, from_hlc: Some(hlc(70)), admitted: vec![("own".into(), hlc(70))], until_hlc: None }],
        );
        assert_eq!(first_by_standing(&s2, ["0000_ground".to_string(), "b_late".to_string()]).as_deref(), Some("b_late"));
        // Position, not the member's own clock: admitted early by someone who left, it
        // ranks behind a later member admitted by a sitting one.
        let mut s3 = s.clone();
        s3.member_record.get_mut("a_early").unwrap()[0].admitted = vec![("gone".into(), hlc(20))];
        assert_eq!(ranked(&s3, &["a_early", "b_late"]), vec!["b_late", "a_early"]);
        // A member with no open span reads Max.
        s2.member_record.get_mut("a_early").unwrap()[0].until_ms = 25;
        assert_eq!(ranked(&s2, &["a_early", "b_late"]), vec!["b_late", "a_early"]);
    }

    /// Unit 2: the rule matrix. An anchored server leads by standing whatever its tree
    /// holds, over its bound leaves; a Legacy server keeps the old rule, or abstains once
    /// its tree declares.
    #[test]
    fn the_rule_matrix() {
        let rec = |dev: &str, master: &str, declares: bool| LeafRecord {
            index: 0,
            identity: Some(crate::crypto::LeafIdentity { device: dev.into(), master: master.into() }),
            declares,
            tally: None,
            commit_written: false,
            fresh_day: 0,
        };
        let on = vec![rec("o-d", "o", true), rec("a-d", "a", true)];
        let mixed = vec![rec("o-d", "o", true), rec("a-d", "a", false)];
        let unbound = vec![rec("o-d", "o", true), LeafRecord { identity: None, ..rec("x", "x", true) }];
        let led_by = |leaves: &[(&str, &str)]| {
            Rule::Standing(Some(Holders { leaves: leaves.iter().map(|(d, m)| (d.to_string(), m.to_string())).collect(), ..Default::default() }))
        };
        assert_eq!(rule_from(&on, false, None), led_by(&[("o-d", "o"), ("a-d", "a")]), "all declare");
        assert_eq!(rule_from(&mixed, false, None), led_by(&[("o-d", "o"), ("a-d", "a")]), "a stale leaf never turns standing off");
        assert_eq!(rule_from(&unbound, false, None), led_by(&[("o-d", "o")]), "an unbound leaf never leads");
        assert_eq!(rule_from(&[], false, None), Rule::Standing(None), "no copy here: the CRDT's members by standing");
        // A Legacy server has no provable fold to rank by.
        assert_eq!(rule_from(&mixed, true, None), Rule::Old);
        assert_eq!(rule_from(&[], true, None), Rule::Old);
        assert_eq!(rule_from(&on, true, None), Rule::Abstain, "a Legacy view of an all-declaring tree abstains");
        assert!(!Rule::Abstain.may_lead() && !Rule::Abstain.on());
        assert!(tree_declares(&on), "`declares` decides, never whether the tally decodes (tally: None above)");
        let sub_on = vec![rec("a-d", "a", true)];
        assert_eq!(rule_from(&on, false, Some(Some(&sub_on))), led_by(&[("a-d", "a")]), "a subgroup: its own holders");
        assert_eq!(rule_from(&mixed, false, Some(None)), Rule::Standing(None), "founding a subgroup: CRDT qualifiers");
        assert_eq!(rule_from(&mixed, true, Some(Some(&sub_on))), Rule::Old);
        assert_eq!(rule_from(&on, true, Some(Some(&sub_on))), Rule::Abstain);
        // A candidate needs an ONLINE device holding a leaf: a leafless owner phone is none.
        let peers: Peers = [("room".to_string(), ["o-phone".to_string(), "a-d".to_string()].into())].into();
        let rule = rule_from(&on, false, None);
        assert!(!rule.admits("o", "me", &peers), "the owner's only online device holds no leaf");
        assert!(rule.admits("a", "me", &peers));
        let as_owner_device = |rule: Rule| match rule {
            Rule::Standing(Some(h)) => Rule::Standing(Some(Holders { us: "o-d".into(), ..h })),
            other => other,
        };
        assert!(as_owner_device(rule.clone()).admits("o", "o", &peers), "this device counts as online");
        let o_master_only = Rule::Standing(Some(Holders { us: "o-phone".into(), ..match rule.clone() { Rule::Standing(Some(h)) => h, _ => unreachable!() } }));
        assert!(!o_master_only.admits("o", "o", &peers), "our other device that nobody sees online does not");
        assert!(!rule.admits("zz", "me", &peers), "no leaf at all");
        assert!(Rule::Old.admits("zz", "me", &peers));
        // a15-leader: a leaf without the tally stands like any other, beside an online
        // declaring leaf too, so trees that differ only in who declares elect alike.
        let both: Peers = [("room".to_string(), ["o-d".to_string(), "a-d".to_string()].into())].into();
        let mixed = rule_from(&mixed, false, None);
        assert!(mixed.admits("a", "me", &both), "beside an online declaring leaf");
        assert!(mixed.admits("a", "a", &both), "beside an online declaring leaf, as ourselves");
        assert!(mixed.admits("o", "me", &both));
        let a_only: Peers = [("room".to_string(), ["a-d".to_string()].into())].into();
        assert!(mixed.admits("a", "me", &a_only));
        assert!(!mixed.admits("o", "me", &a_only), "the absent one does not");
    }

    /// The ratchet holds in every anchored server and in a Legacy one once its tree
    /// declares; only a Legacy owner's leaf may lack the tally.
    #[test]
    fn the_ratchet_holds_in_every_anchored_server() {
        let rec = |declares: bool| LeafRecord {
            index: 0,
            identity: Some(crate::crypto::LeafIdentity { device: "a-d".into(), master: "a".into() }),
            declares,
            tally: None,
            commit_written: false,
            fresh_day: 0,
        };
        let anchored = state(&[("own", 10, &[]), ("a", 20, &[("own", 20)])]);
        let mut legacy = anchored.clone();
        legacy.server_id = "5e1f".repeat(8);
        assert_eq!(legacy.anchor(), Anchor::Legacy, "precondition");
        assert!(ratchet_on(&anchored, &[rec(false)]) && ratchet_on(&anchored, &[]), "anchored: always");
        assert!(!ratchet_on(&legacy, &[rec(false)]) && ratchet_on(&legacy, &[rec(true)]), "Legacy: once its tree declares");
        assert!(!ratchet_exempts(&anchored, "own"), "an anchored owner's leaf needs the tally too");
        assert!(ratchet_exempts(&legacy, "own") && !ratchet_exempts(&legacy, "a"));
    }

    /// Unit 6: the walk orders by standing with the owner first, cycles through a pass,
    /// and the H1b gate answers only at or above it.
    #[test]
    fn the_walk_order_its_cursor_and_the_h1b_gate() {
        let mut s = state(&[
            ("own", 10, &[]),
            ("adm", 40, &[("own", 40)]),
            ("mem", 20, &[("own", 20)]),
            ("000x", 50, &[("own", 50)]),
            ("me", 60, &[("own", 60)]),
        ]);
        set_role(&mut s, "adm", MemberRole::Admin);
        let peers: Peers = [("room".to_string(), ["own", "adm", "mem", "000x", "me"].iter().map(|p| p.to_string()).collect())].into();
        let order = walk_order(&s, "me", &peers);
        assert_eq!(order, vec!["own", "adm", "mem", "000x"]);
        let away: Peers = [("room".to_string(), ["adm", "mem", "000x", "me"].iter().map(|p| p.to_string()).collect())].into();
        let order = walk_order(&s, "me", &away);
        assert_eq!(order, vec!["adm", "mem", "000x"], "the owner away");
        let mut asked = Vec::new();
        for want in ["adm", "mem", "000x"] {
            let (next, restart) = next_walk_target(&order, &asked).unwrap();
            assert_eq!((next.as_str(), restart), (want, false));
            asked.push(next);
        }
        assert_eq!(next_walk_target(&order, &asked), Some(("adm".to_string(), true)), "a full pass restarts");
        assert_eq!(next_walk_target(&[], &asked), None);

        assert!(leafless_may_answer(&s, "own", None), "the owner always");
        assert!(!leafless_may_answer(&s, "adm", None), "nobody else without a walk target");
        assert!(leafless_may_answer(&s, "adm", Some("mem")), "above our target");
        assert!(leafless_may_answer(&s, "mem", Some("mem")), "our target itself");
        assert!(!leafless_may_answer(&s, "000x", Some("mem")), "below our target: refused");
    }

    /// t14-mlsjoin: a joiner holds co-members' rosters only in the server's view until its
    /// Welcome, so a device only that view places still makes its master a walk target,
    /// and the ask goes to that device. Never a device two rosters count, a revoked one,
    /// one the resolver places elsewhere, or anything while the view is unset.
    #[test]
    fn a_device_only_the_servers_view_places_joins_the_walk() {
        let _g = crate::node::resolver::test_lock();
        let mut s = state(&[("t14own", 10, &[]), ("t14adm", 40, &[("t14own", 40)]), ("t14me", 60, &[("t14own", 60)])]);
        set_role(&mut s, "t14adm", MemberRole::Admin);
        let room = |devices: &[&str]| -> Peers { [(s.server_id.clone(), devices.iter().map(|d| d.to_string()).collect())].into() };
        let peers = room(&["t14own-d", "t14adm-d", "t14twice-d", "t14me-d"]);
        let walk = |s: &ServerState, peers: &Peers| WalkView::of(s, peers).order(s, "t14me", peers);
        let devices = |s: &ServerState, m: &str, peers: &Peers| WalkView::of(s, peers).devices(m, peers);
        assert!(walk(&s, &peers).is_empty(), "an unset view places nobody");
        let counting = |devices: &[&str]| crate::crdt::authority::ViewEntry {
            key: None,
            auth: Some(crate::identity::roster::Authority { counted: devices.iter().map(|d| d.to_string()).collect(), ..Default::default() }),
        };
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert("t14own".into(), counting(&["t14own-d", "t14twice-d"]));
        view.insert("t14adm".into(), counting(&["t14adm-d", "t14twice-d"]));
        s.authority = std::sync::Arc::new(view);
        assert_eq!(walk(&s, &peers), vec!["t14own", "t14adm"]);
        assert!(walk_order(&s, "t14me", &peers).is_empty(), "every other leader search reads the resolver alone");
        assert_eq!(devices(&s, "t14own", &peers), vec!["t14own-d"], "a device two rosters count goes to neither");
        assert_eq!(view_master(&s, "t14twice-d"), None);
        let elsewhere: Peers = [("other-room".to_string(), ["t14own-d".to_string()].into())].into();
        assert!(devices(&s, "t14own", &elsewhere).is_empty(), "only the server's own room counts");
        crate::node::resolver::mark_revoked(&["t14own-d".to_string()]);
        assert_eq!(walk(&s, &peers), vec!["t14adm"], "a revoked device places nobody");
        crate::node::resolver::unmark_revoked(&["t14own-d".to_string()]);
        crate::node::resolver::update_many("t14x", ["t14own-d"]);
        assert_eq!(view_master(&s, "t14own-d"), None, "the resolver's word stands");
        crate::node::resolver::forget("t14own-d");
        // A master id is never a walk device, whatever a roster counts.
        let mut view = (*s.authority).clone();
        view.insert("t14own".into(), counting(&["t14own-d", "t14own", "t14m2"]));
        s.authority = std::sync::Arc::new(view);
        crate::node::resolver::update_many("t14m2", ["t14m2-d"]);
        assert_eq!(view_master(&s, "t14own"), None, "its own master id");
        assert_eq!(view_master(&s, "t14m2"), None, "another identity's master id");
        assert_eq!(view_master(&s, "t14own-d").as_deref(), Some("t14own"));
        crate::node::resolver::forget("t14m2-d");
    }

    /// Design ROSTER-CHECK MED-5: a target the relay's copy does not confirm counts as
    /// asked without a package, so the walk goes on; a package minted for the join waits
    /// for the pass; neither starts a pass window.
    #[test]
    fn a_skipped_target_steps_the_walk_and_a_kept_package_waits_for_it() {
        let book = LeadBook::default();
        book.skip_walk_target("g", "a", 1);
        assert_eq!(book.walk_asked("g"), vec!["a".to_string()], "the skipped target counts as asked");
        assert_eq!(book.walk_package("g"), None, "a skip sends no package");
        assert_eq!(next_walk_target(&["a".to_string(), "b".to_string()], &book.walk_asked("g")), Some(("b".to_string(), false)));
        book.keep_walk_package("g", b"join".to_vec(), 1);
        assert_eq!(book.walk_package("g"), Some(b"join".to_vec()), "the join's package is kept for the pass");
        book.keep_walk_package("g", b"later".to_vec(), 1);
        assert_eq!(book.walk_package("g"), Some(b"join".to_vec()), "one package per pass");
        book.skip_walk_target("g", "a", 2);
        assert_eq!(book.walk_asked("g"), vec!["a".to_string()], "another membership starts afresh");
        assert_eq!(book.walk_package("g"), None);
    }

    /// t14-mlsjoin: a walk that asked everyone starts a new pass, with a fresh package,
    /// after a gap that doubles per pass from [`WALK_STEP`] to [`PASS_EVERY`]; a first
    /// ask never waits.
    #[test]
    fn a_walk_starts_a_new_pass_once_per_window() {
        assert_eq!(
            (0..6).map(pass_gap).map(|d| d.as_secs()).collect::<Vec<_>>(),
            vec![6, 12, 24, 48, 60, 60],
        );
        assert_eq!(pass_gap(u32::MAX), PASS_EVERY);
        let book = LeadBook::default();
        let age = |by: Duration| book.with(|i| i.walks.get_mut("g").unwrap().pass_started -= by);
        assert!(book.walk_may_restart("g"), "no walk yet");
        book.note_walk_ask("g", "a", vec!["a-d".into()], b"pkg".to_vec(), false, 1);
        assert!(!book.walk_may_restart("g"), "the pass just began");
        age(WALK_STEP);
        assert!(book.walk_may_restart("g"), "the first gap is one step");
        age(PASS_EVERY);
        book.note_walk_ask("g", "a", vec!["a-d".into()], b"pkg2".to_vec(), true, 1);
        assert!(!book.walk_may_restart("g"), "a new pass starts the window again");
        age(WALK_STEP);
        assert!(!book.walk_may_restart("g"), "the second gap is twice as long");
        book.note_walk_ask("g", "b", vec!["b-d".into()], b"pkg2".to_vec(), false, 1);
        assert!(!book.walk_may_restart("g"), "a step within the pass does not");
        age(WALK_STEP);
        assert!(book.walk_may_restart("g"));
    }

    /// Unit 7: an admission authored by a member who has since left buys its admittee
    /// nothing; unit 9: a duplicate admission never worsens a position.
    #[test]
    fn a_removed_members_backdated_admission_buys_no_standing() {
        // gone admitted m early, then left; m holds no other admitter.
        let s = state(&[("own", 10, &[]), ("m", 15, &[("gone", 15)]), ("late", 40, &[("own", 40)])]);
        let pos = positions(&s);
        assert_eq!(pos["m"], Pos::Max);
        assert_eq!(ranked(&s, &["m", "late"]), vec!["late", "m"]);
    }

    #[test]
    fn a_duplicate_backdated_admission_cannot_worsen_a_members_position() {
        let honest = state(&[("own", 10, &[]), ("x", 30, &[("own", 30)]), ("m", 20, &[("own", 20)])]);
        let mut dup = honest.clone();
        // x backdates an admission of m to before the honest one: min keeps the owner's.
        dup.member_record.get_mut("m").unwrap()[0].admitted.push(("x".into(), hlc(19)));
        assert_eq!(positions(&honest)["m"], positions(&dup)["m"]);
        assert_eq!(positions(&dup)["m"], Pos::At(hlc(20)));
        // A duplicate lifts an accomplice no higher than its author stands.
        let mut lift = state(&[("own", 10, &[]), ("x", 30, &[("own", 30)]), ("acc", 50, &[("own", 50)])]);
        lift.member_record.get_mut("acc").unwrap()[0].admitted.push(("x".into(), hlc(25)));
        assert_eq!(positions(&lift)["acc"], Pos::At(hlc(30)));
    }

    /// Unit 10: a departed admitter demotes only who it alone admitted.
    #[test]
    fn a_departed_admitter_demotes_only_what_it_alone_admitted() {
        let s = state(&[
            ("own", 10, &[]),
            ("alone", 20, &[("gone", 20)]),
            ("both", 21, &[("gone", 21), ("own", 22)]),
            ("child", 30, &[("alone", 30)]),
        ]);
        let pos = positions(&s);
        assert_eq!(pos["alone"], Pos::Max);
        assert_eq!(pos["child"], Pos::Max, "its admittees go with it");
        assert_eq!(pos["both"], Pos::At(hlc(22)), "a second, sitting admitter keeps the place");
    }

    /// Unit 8: positions recurse through admitters; a rejoined admitter carries its
    /// admittees no earlier than its new span; a cycle with no seeded entry reads Max.
    #[test]
    fn position_recursion() {
        let s = state(&[("own", 10, &[]), ("a", 20, &[("own", 20)]), ("b", 15, &[("a", 15)]), ("c", 12, &[("b", 12)])]);
        let pos = positions(&s);
        assert_eq!((pos["a"].clone(), pos["b"].clone(), pos["c"].clone()), (Pos::At(hlc(20)), Pos::At(hlc(20)), Pos::At(hlc(20))));
        let rejoined = state(&[("own", 10, &[]), ("a", 90, &[("own", 90)]), ("b", 15, &[("a", 15)])]);
        assert_eq!(positions(&rejoined)["b"], Pos::At(hlc(90)));
        let cycle = state(&[("own", 10, &[]), ("p", 20, &[("q", 20)]), ("q", 21, &[("p", 21)])]);
        let pos = positions(&cycle);
        assert_eq!((pos["p"].clone(), pos["q"].clone()), (Pos::Max, Pos::Max));
        // Spans written before 0.13 read their physical time.
        let mut old = state(&[("own", 10, &[]), ("o", 20, &[])]);
        old.member_record.get_mut("o").unwrap()[0].from_hlc = None;
        assert_eq!(positions(&old)["o"], Pos::At(HlcTimestamp { physical_ms: 20, counter: 0, actor: String::new() }));
    }

    /// Unit 15: the least fixed point is a function of the ops alone: six insertion
    /// orders of a three-member admission cycle with one outside admitter agree.
    #[test]
    fn positions_are_the_same_for_every_insertion_order() {
        let rows: [Row; 3] = [("p", 20, &[("q", 20), ("own", 50)]), ("q", 21, &[("r", 21)]), ("r", 22, &[("p", 22)])];
        let orders = [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]];
        let mut seen = Vec::new();
        for order in orders {
            let mut members: Vec<Row> = vec![("own", 10, &[])];
            members.extend(order.iter().map(|i| rows[*i]));
            let pos = positions(&state(&members));
            let mut v: Vec<(String, Pos)> = pos.into_iter().collect();
            v.sort();
            seen.push(v);
        }
        assert!(seen.windows(2).all(|w| w[0] == w[1]), "{seen:?}");
        let pos: HashMap<String, Pos> = seen[0].iter().cloned().collect();
        assert_eq!(pos["p"], Pos::At(hlc(50)), "the outside admitter seeds the cycle");
        assert_eq!(pos["r"], Pos::At(hlc(50)));
        assert_eq!(pos["q"], Pos::At(hlc(50)));
    }

    /// Unit 12 (part): an ack counts only from a device we asked, for the package we sent.
    #[test]
    fn an_ack_counts_only_from_a_device_we_asked_for_our_package() {
        let book = LeadBook::default();
        book.note_walk_ask("g", "adm", vec!["adm-d".into()], b"pkg".to_vec(), false, 1);
        let tag = package_tag(b"pkg");
        assert!(!book.note_ack("g", "x-d", &tag, KpOutcome::Cannot), "a device we did not ask");
        assert!(!book.note_ack("g", "adm-d", &package_tag(b"other"), KpOutcome::Cannot), "another package");
        assert!(!book.walk_step_due("g"));
        assert!(book.note_ack("g", "adm-d", &tag, KpOutcome::Forwarded));
        assert!(!book.walk_step_due("g"), "a forward waits for the ordinary re-ask");
        assert_eq!(book.walk_package("g"), Some(b"pkg".to_vec()), "the pass keeps its package");
        book.note_walk_ask("g", "mem", vec!["mem-d".into()], b"pkg".to_vec(), false, 1);
        assert!(book.note_ack("g", "mem-d", &tag, KpOutcome::Cannot));
        assert!(book.walk_step_due("g"), "Cannot steps at once");
        assert_eq!(book.walk_asked("g"), vec!["adm", "mem"]);
        book.note_walk_ask("g", "own", vec!["own-d".into()], b"pkg".to_vec(), false, 1);
        assert!(book.note_ack("g", "own-d", &tag, KpOutcome::Commit));
        assert!(book.walk_package("g").is_none(), "asked again after a Commit, the next ask mints afresh");
        book.end_walk("g");
        assert!(book.walk_target("g").is_none());
    }

    /// The committer a forward names counts only from the master we answered, for the
    /// package we answered it with, and only when it is the owner or a current unbanned
    /// member with a bound leaf in our tree; never required to be the coordinator.
    #[test]
    fn an_ack_naming_a_non_member_or_another_package_sets_no_delegate() {
        let mut s = state(&[("own", 10, &[]), ("resp", 20, &[("own", 20)]), ("coord", 30, &[("own", 30)]), ("leafless", 40, &[("own", 40)])]);
        s.members.insert("banned".into(), MemberInfo { peer_id: "banned".into(), display_name: "banned".into() });
        s.banned_members.insert("banned".into(), AdminLwwReg::new(true, hlc(50), 3));
        let leaves: Vec<String> = ["own", "resp", "coord", "banned", "rogue"].iter().map(|m| m.to_string()).collect();
        let book = LeadBook::default();
        let tag = package_tag(b"pkg");
        assert!(!book.note_repair_delegate("g", "resp", &tag, "coord", &s, &leaves), "no request answered yet");
        book.note_repair_answer("g", "resp", b"pkg");
        assert!(!book.note_repair_delegate("g", "other", &tag, "coord", &s, &leaves), "an ack from a master we did not answer");
        assert!(!book.note_repair_delegate("g", "resp", &package_tag(b"other"), "coord", &s, &leaves), "another package");
        assert!(!book.note_repair_delegate("h", "resp", &tag, "coord", &s, &leaves), "another group");
        assert!(!book.note_repair_delegate("g", "resp", &tag, "rogue", &s, &leaves), "a bound leaf of no member");
        assert!(!book.note_repair_delegate("g", "resp", &tag, "banned", &s, &leaves), "a banned member");
        assert!(!book.note_repair_delegate("g", "resp", &tag, "leafless", &s, &leaves), "a member with no leaf in our tree");
        assert!(book.repair_delegate("g", "resp").is_none());
        assert!(book.note_repair_delegate("g", "resp", &tag, "coord", &s, &leaves));
        assert_eq!(book.repair_delegate("g", "resp").as_deref(), Some("coord"));
        assert!(book.repair_delegate("g", "other").is_none(), "only the master we answered names one");
        assert!(book.repair_delegate("h", "resp").is_none());
        assert!(book.note_repair_delegate("g", "resp", &tag, "own", &s, &[]), "the owner needs no leaf in our tree");
        assert_eq!(book.repair_delegate("g", "resp").as_deref(), Some("own"));
    }

    /// The silence clock starts only on a spaced required probe with the gate on, and
    /// the skip clears on contact.
    #[test]
    fn silence_starts_only_on_spaced_required_probes() {
        let book = LeadBook::default();
        let t0 = Instant::now();
        book.note_probe_at("g", "a", false, t0);
        assert!(book.skipped_at("g", t0 + Duration::from_secs(60)).is_empty(), "gate off: no clock");
        book.note_probe_at("g", "a", true, t0 + Duration::from_secs(10));
        assert!(book.skipped_at("g", t0 + Duration::from_secs(60)).is_empty(), "10 s after the last probe: no clock");
        book.note_probe_at("g", "a", true, t0 + Duration::from_secs(40));
        assert!(book.skipped_at("g", t0 + Duration::from_secs(54)).is_empty(), "inside the silence window");
        assert_eq!(book.skipped_at("g", t0 + Duration::from_secs(56)), HashSet::from(["a".to_string()]));
        // A second silent responder inside the window does not replace the skip.
        book.note_probe_at("g", "b", true, t0 + Duration::from_secs(56));
        assert_eq!(book.skipped_at("g", t0 + Duration::from_secs(80)), HashSet::from(["a".to_string()]), "one skip per window");
        // The skip lapses with its window.
        assert!(book.skipped_at("g", t0 + Duration::from_secs(56) + SKIP_FOR).is_empty(), "a skip expires");
        book.note_probe_at("g", "a", true, t0 + Duration::from_secs(700));
        assert_eq!(book.skipped_at("g", t0 + Duration::from_secs(716)), HashSet::from(["a".to_string()]));
        book.heard("g", "a");
        assert!(book.skipped_at("g", t0 + Duration::from_secs(717)).is_empty(), "contact ends the skip");
    }

    /// A subgroup asks one member for a KeyPackage at most once per pass, each member on
    /// its own clock.
    #[test]
    fn a_pull_is_due_once_per_pass_per_member() {
        let book = LeadBook::default();
        let t0 = Instant::now();
        assert!(book.pull_due_at("s#c", "a", t0));
        assert!(!book.pull_due_at("s#c", "a", t0 + Duration::from_secs(30)), "asked twice in a pass");
        assert!(book.pull_due_at("s#c", "b", t0 + Duration::from_secs(30)), "another member waits on the first");
        assert!(book.pull_due_at("s#d", "a", t0 + Duration::from_secs(30)), "another subgroup waits on the first");
        assert!(book.pull_due_at("s#c", "a", t0 + PASS_EVERY), "never asked again");
    }

    /// Ask first: a walk lets its device found only after a pass asked every target and
    /// none took the package; a target that stayed silent counts only on a second pass in
    /// a row that seated nobody; with nobody to ask it may at once.
    #[test]
    fn a_walk_pass_seats_nobody_only_after_every_target_answered() {
        let book = LeadBook::default();
        let order = vec!["a".to_string(), "b".to_string()];
        let tag = package_tag(b"p");
        assert!(book.nobody_seats("g", &[]), "nobody online to ask");
        assert!(!book.nobody_seats("g", &order), "nobody asked yet");
        book.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        book.note_ack("g", "a-d", &tag, KpOutcome::Cannot);
        let later = Instant::now() + WALK_STEP;
        assert!(!book.nobody_seats_at("g", &order, later), "b was never asked");
        book.note_walk_ask("g", "b", vec!["b-d".into()], b"p".to_vec(), false, 0);
        assert!(!book.nobody_seats_at("g", &order, Instant::now()), "b may still answer");
        book.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
        assert!(book.nobody_seats("g", &order), "every target said it cannot");
        // A target that took the package holds the pass, whatever the others say.
        let took = LeadBook::default();
        took.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        took.note_ack("g", "a-d", &tag, KpOutcome::Forwarded);
        took.note_walk_ask("g", "b", vec!["b-d".into()], b"p".to_vec(), false, 0);
        took.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
        assert!(!took.nobody_seats("g", &order), "a forward is a seating under way");
        // A pass where `a` stayed silent, then one where everyone said it cannot.
        let lost = LeadBook::default();
        lost.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        lost.note_walk_ask("g", "b", vec!["b-d".into()], b"p".to_vec(), false, 0);
        lost.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
        assert!(!lost.nobody_seats("g", &order), "one silent target in the only pass");
        let tag2 = package_tag(b"q");
        lost.note_walk_ask("g", "a", vec!["a-d".into()], b"q".to_vec(), true, 0);
        lost.note_ack("g", "a-d", &tag2, KpOutcome::Cannot);
        lost.note_walk_ask("g", "b", vec!["b-d".into()], b"q".to_vec(), false, 0);
        lost.note_ack("g", "b-d", &tag2, KpOutcome::Cannot);
        assert!(lost.nobody_seats("g", &order), "a second pass where every target said it cannot");
        // A target whose every online device asked us for a leaf holds no copy: its answer
        // is not waited on, not even as the walk's current target, while a seating under
        // way still holds.
        let targets = vec![("a".to_string(), vec!["a-d".to_string()]), ("b".to_string(), vec!["b-d".to_string()])];
        let waits_on = |book: &LeadBook| book.unseatless("g", &targets);
        let asked_us = LeadBook::default();
        asked_us.note_walk_ask("g", "b", vec!["b-d".into()], b"p".to_vec(), false, 0);
        asked_us.note_ack("g", "b-d", &tag, KpOutcome::Cannot);
        asked_us.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        assert!(!asked_us.nobody_seats("g", &waits_on(&asked_us)), "precondition: a may still answer");
        asked_us.note_seatless("g", "a-d", "a");
        assert!(asked_us.nobody_seats("g", &waits_on(&asked_us)), "we wait on a target that asked us for a leaf");
        asked_us.note_seatless("g", "b-d", "b");
        assert!(asked_us.nobody_seats("g", &waits_on(&asked_us)), "every target asked us, yet we wait");
        let under_way = LeadBook::default();
        under_way.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        under_way.note_ack("g", "a-d", &tag, KpOutcome::Forwarded);
        under_way.note_seatless("g", "a-d", "a");
        under_way.note_seatless("g", "b-d", "b");
        assert!(!under_way.nobody_seats("g", &waits_on(&under_way)), "a seating under way, yet we found");
        // A pass that stepped past a silent target, which then asked us: nothing to wait on.
        let quiet = LeadBook::default();
        quiet.note_walk_ask("g", "a", vec!["a-d".into()], b"p".to_vec(), false, 0);
        quiet.note_walk_ask("g", "b", vec!["b-d".into()], b"p".to_vec(), false, 0);
        quiet.note_seatless("g", "a-d", "a");
        quiet.note_seatless("g", "b-d", "b");
        assert!(quiet.nobody_seats("g", &waits_on(&quiet)), "a silent target that asked us since still holds the founding");
    }

    /// KeyPackages held while we ask first: the newest per device, at most
    /// [`HELD_PER_MASTER`] per master in a group, a full group gives way by the heaviest
    /// master's share (never a lone master's one package), and a pass ends the hold.
    #[test]
    fn held_packages_are_bounded_fair_and_end_with_the_pass() {
        let leaf = |d: &str, m: &str| crate::crypto::LeafIdentity { device: d.into(), master: m.into() };
        let book = LeadBook::default();
        let t0 = Instant::now();
        assert!(book.hold_package_at("g", &leaf("a1", "a"), b"old", false, t0));
        assert!(book.hold_package_at("g", &leaf("a1", "a"), b"new", false, t0));
        let held = book.held_packages("g");
        assert_eq!((held.len(), held[0].package.as_slice()), (1, b"new".as_slice()), "the newest package per device wins");
        for n in 2..=HELD_PER_MASTER {
            assert!(book.hold_package_at("g", &leaf(&format!("a{n}"), "a"), b"p", false, t0));
        }
        assert!(!book.hold_package_at("g", &leaf("a9", "a"), b"p", false, t0), "one master past its share in a group");
        // Fill the group with one package per master: a newcomer evicts the heavy master's.
        let mut m = 0;
        while book.held_packages("g").len() < HELD_PER_GROUP {
            assert!(book.hold_package_at("g", &leaf(&format!("x{m}"), &format!("x{m}")), b"p", false, t0));
            m += 1;
        }
        let heavy = || book.held_packages("g").iter().filter(|h| h.leaf.master == "a").count();
        assert_eq!(heavy(), HELD_PER_MASTER, "precondition");
        assert!(book.hold_package_at("g", &leaf("n1", "n"), b"p", false, t0), "a full group refused a newcomer while one master held four");
        assert_eq!((heavy(), book.held_packages("g").len()), (HELD_PER_MASTER - 1, HELD_PER_GROUP), "the heaviest share gave way");
        let lone = LeadBook::default();
        for k in 0..HELD_PER_GROUP {
            assert!(lone.hold_package_at("g", &leaf(&format!("y{k}"), &format!("y{k}")), b"p", false, t0));
        }
        assert!(!lone.hold_package_at("g", &leaf("z", "z"), b"p", false, t0), "a lone master's only package gave way");
        // In all: groups of distinct masters past the total refuse a newcomer of none.
        let all = LeadBook::default();
        for k in 0..HELD_TOTAL {
            let g = format!("g{}", k / HELD_PER_GROUP);
            assert!(all.hold_package_at(&g, &leaf(&format!("d{k}"), &format!("m{k}")), b"p", false, t0));
        }
        assert!(!all.hold_package_at("other", &leaf("e", "e"), b"p", false, t0), "the whole table grew past its bound");
        // The pass ends the hold, and founding takes it.
        let short = LeadBook::default();
        assert!(short.hold_package_at("g", &leaf("a1", "a"), b"p", true, t0 - PASS_EVERY));
        assert!(short.held_packages("g").is_empty() && short.held_groups().is_empty(), "a hold outlived its pass");
        assert!(short.hold_package("g", &leaf("a1", "a"), b"p", true));
        assert_eq!(short.take_held_packages("g").len(), 1);
        assert!(short.held_packages("g").is_empty(), "the founding left its packages held");
    }

    /// The owner's silence has its own slot: while another responder's skip holds, a silent
    /// owner is still passed over, and contact with it ends only its own skip (review R3).
    #[test]
    fn a_silent_owner_is_passed_over_though_another_responder_was_skipped() {
        let book = LeadBook::default();
        let t0 = Instant::now();
        book.note_owner("g", "owner");
        book.note_probe_at("g", "admin", true, t0);
        assert_eq!(book.skipped_at("g", t0 + SILENCE_AFTER), HashSet::from(["admin".to_string()]), "precondition");
        book.note_probe_at("g", "owner", true, t0 + Duration::from_secs(30));
        let mid = book.skipped_at("g", t0 + Duration::from_secs(60));
        assert_eq!(mid, HashSet::from(["admin".to_string(), "owner".to_string()]), "the owner's silence was never acted on");
        book.note_probe_at("g", "b", true, t0 + Duration::from_secs(60));
        assert!(!book.skipped_at("g", t0 + Duration::from_secs(90)).contains("b"), "the owner's slot is no second responder slot");
        assert!(book.skipped_at("g", t0 + SKIP_FOR * 2).contains("owner"), "the owner's skip outlasts the window it is probed through");
        book.heard("g", "owner");
        assert!(book.skipped_at("g", t0 + SKIP_FOR * 2).is_empty(), "contact ends the owner's skip");
    }

    /// Unit 14 (round 3): over 30 simulated minutes of responders that each go silent,
    /// ours is never lower than the second in standing.
    #[test]
    fn three_successive_silent_responders_never_move_ours_past_the_second_in_standing() {
        let standing = ["a", "b", "c", "x"];
        let book = LeadBook::default();
        let t0 = Instant::now();
        let mut now = t0;
        let mut worst = 0;
        while now < t0 + Duration::from_secs(1800) {
            let skipped = book.skipped_at("g", now);
            let pos = standing.iter().position(|m| !skipped.contains(*m)).unwrap();
            worst = worst.max(pos);
            // Every responder we pick stays silent.
            book.note_probe_at("g", standing[pos], true, now);
            now += Duration::from_secs(21);
        }
        assert!(worst <= 1, "our responder fell to {}", standing[worst]);
    }

    /// a15-leader: two copies of a fork whose trees differ only in which leaves declare
    /// the tally (each side refreshed its own while the other was away) admit the same
    /// masters from the same presence, so both elect one leader and probe across. Only
    /// this device counts as online by exception, never our other devices.
    #[test]
    fn trees_that_differ_only_in_who_declares_admit_the_same_masters() {
        let rec = |dev: &str, master: &str, declares: bool| LeafRecord {
            index: 0,
            identity: Some(crate::crypto::LeafIdentity { device: dev.into(), master: master.into() }),
            declares,
            tally: None,
            commit_written: false,
            fresh_day: 0,
        };
        let tree = |a: bool, c: bool| vec![rec("a-d", "a", a), rec("b-d", "b", a), rec("c-d", "c", c), rec("d-d", "d", c), rec("o-d", "o", false)];
        let at = |records: &[LeafRecord], us: &str| match rule_from(records, false, None) {
            Rule::Standing(Some(h)) => Rule::Standing(Some(Holders { us: us.to_string(), ..h })),
            other => other,
        };
        let (a_side, c_side) = (tree(true, false), tree(false, true));
        let room: Peers = [("room".to_string(), ["a-d", "b-d", "c-d", "d-d"].iter().map(|d| d.to_string()).collect())].into();
        let admitted = |rule: Rule, local: &str| ["a", "b", "c", "d", "o"].into_iter().filter(|m| rule.admits(m, local, &room)).collect::<Vec<_>>();
        assert_eq!(admitted(at(&a_side, "a-d"), "a"), vec!["a", "b", "c", "d"], "A's copy admits the far side");
        assert_eq!(admitted(at(&c_side, "c-d"), "c"), vec!["a", "b", "c", "d"], "C's copy admits the far side");
        // The owner's device is offline: only this device counts by exception.
        assert_eq!(admitted(at(&a_side, "o-d"), "o"), vec!["a", "b", "c", "d", "o"]);
        let away: Peers = [("room".to_string(), ["c-d".to_string()].into())].into();
        assert!(!at(&a_side, "a-d").admits("b", "a", &away), "our sibling nobody sees online");
    }

    /// REVIEW (t14-mlsjoin, finding 1): the stale-leaf repair picks its target from
    /// `walk_order`, which now counts a master only the server's view places, but sends
    /// through `carry_key_package_to_identity`, which places by the resolver alone. A
    /// target the order offers must be one the send can reach, or the caller mints a
    /// KeyPackage every tick and never stamps its throttle.
    #[test]
    fn review_every_master_the_walk_order_offers_is_one_the_repair_send_reaches() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let mut s = state(&[("rvown", 10, &[]), ("rvadm", 40, &[("rvown", 40)]), ("rvme", 60, &[("rvown", 60)])]);
        set_role(&mut s, "rvadm", MemberRole::Admin);
        let counting = |devices: &[&str]| crate::crdt::authority::ViewEntry {
            key: None,
            auth: Some(crate::identity::roster::Authority { counted: devices.iter().map(|d| d.to_string()).collect(), ..Default::default() }),
        };
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert("rvadm".into(), counting(&["rvadm-d"]));
        s.authority = std::sync::Arc::new(view);
        let peers: Peers = [(s.server_id.clone(), ["rvadm-d".to_string(), "rvme-d".to_string()].into())].into();
        assert_eq!(WalkView::of(&s, &peers).order(&s, "rvme", &peers), vec!["rvadm".to_string()], "precondition: the view alone puts the admin in the leafless walk");
        let order = walk_order(&s, "rvme", &peers);
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let msg = super::super::types::HavenMessage::MlsKeyPackageRequest { server_id: s.server_id.clone(), channel_id: None, view: None };
        for target in &order {
            let reached = crate::node::crypto_handler::carry_key_package_to_identity(&tx, &peers, target, &msg);
            assert!(
                reached > 0,
                "walk_order offers {target} but carry_key_package_to_identity reaches {reached} device(s): \
                 ask_repair_of_stale_leaves mints, sends nothing, stamps nothing, and mints again next tick",
            );
        }
    }

    /// REVIEW (t14-mlsjoin, finding 2): `view_master` promises never a master id, but
    /// checks only masters the RESOLVER knows. A joiner meets co-members as strangers, so
    /// a co-member's master id (an identity in the view, a CRDT member) is unknown to its
    /// resolver; a socket logged in as that master id (G1: anyone with the master key)
    /// must not be placed as another identity's device.
    #[test]
    fn review_a_master_id_only_the_view_knows_is_never_a_walk_device() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let mut s = state(&[("rvown2", 10, &[]), ("rvm2", 40, &[("rvown2", 40)]), ("rvme2", 60, &[("rvown2", 60)])]);
        let counting = |devices: &[&str]| crate::crdt::authority::ViewEntry {
            key: None,
            auth: Some(crate::identity::roster::Authority { counted: devices.iter().map(|d| d.to_string()).collect(), ..Default::default() }),
        };
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert("rvown2".into(), counting(&["rvown2-d", "rvm2"]));
        view.insert("rvm2".into(), counting(&["rvm2-d"]));
        s.authority = std::sync::Arc::new(view);
        assert!(!crate::node::resolver::is_known_master("rvm2"), "precondition: the joiner's resolver never met rvm2");
        assert_eq!(view_master(&s, "rvm2"), None, "a member's own master id (in the view and the CRDT) placed as rvown2's device");
    }

    /// t14-mlsjoin r3: a device a held roster removed, and any id the server or its view
    /// names as a master, is never a walk device, even where another roster counts it.
    #[test]
    fn a_removed_device_or_a_named_master_id_is_never_a_walk_device() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_for_test();
        let mut s = state(&[("r3own", 10, &[]), ("r3mem", 40, &[("r3own", 40)]), ("r3me", 60, &[("r3own", 60)])]);
        let entry = |counted: &[&str], removed: &[&str]| crate::crdt::authority::ViewEntry {
            key: None,
            auth: Some(crate::identity::roster::Authority {
                counted: counted.iter().map(|d| d.to_string()).collect(),
                removed: removed.iter().map(|d| (d.to_string(), "by".to_string())).collect(),
                ..Default::default()
            }),
        };
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert("r3own".into(), entry(&["r3own-d", "r3gone-d", "r3mem", "r3author"], &[]));
        view.insert("r3mem".into(), entry(&["r3mem-d"], &["r3gone-d"]));
        view.insert("r3author".into(), entry(&[], &[]));
        s.authority = std::sync::Arc::new(view);
        assert_eq!(view_master(&s, "r3own-d").as_deref(), Some("r3own"), "control");
        assert_eq!(view_master(&s, "r3gone-d"), None, "another identity's roster removed it");
        s.members.remove("r3mem");
        assert_eq!(view_master(&s, "r3mem"), None, "the key of a view entry");
        let mut s = state(&[("r3own", 10, &[]), ("r3mem", 40, &[("r3own", 40)]), ("r3me", 60, &[("r3own", 60)])]);
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert("r3own".into(), entry(&["r3own-d", "r3mem"], &[]));
        s.authority = std::sync::Arc::new(view);
        assert_eq!(view_master(&s, "r3mem"), None, "a CRDT member with no view entry");
    }

    /// t14-mlsjoin r3: a walk serves one membership of ours; after a leave, kick or
    /// rejoin it neither steps on a stale Cannot nor holds a new ask back.
    #[test]
    fn a_walk_never_outlives_the_membership_it_served() {
        let book = LeadBook::default();
        book.note_walk_ask("g", "a", vec!["a-d".into()], b"pkg".to_vec(), false, 1);
        assert!(book.note_ack("g", "a-d", &package_tag(b"pkg"), KpOutcome::Cannot));
        assert!(!book.walk_may_restart("g"));
        book.settle_walk("g", 1);
        assert!(book.walk_step_due("g"), "the same membership keeps its walk");
        book.settle_walk("g", 2);
        assert!(!book.walk_step_due("g"), "a stale Cannot stepped on");
        assert!(book.walk_asked("g").is_empty() && book.walk_may_restart("g"));
        book.note_walk_ask("g", "a", vec!["a-d".into()], b"pkg".to_vec(), false, 1);
        book.note_walk_ask("g", "b", vec!["b-d".into()], b"pkg2".to_vec(), false, 2);
        assert_eq!(book.walk_asked("g"), vec!["b"], "an ask for a new membership starts its own walk");
        let mut s = state(&[("sp-own", 10, &[]), ("sp-me", 60, &[("sp-own", 60)])]);
        assert_eq!(membership_span(&s, "sp-me"), 1);
        let again = s.member_record["sp-me"][0].clone();
        s.member_record.get_mut("sp-me").unwrap().push(again);
        assert_eq!(membership_span(&s, "sp-me"), 2, "a rejoin opens a span");
        assert_eq!(membership_span(&s, "sp-gone"), 0);
    }
}
