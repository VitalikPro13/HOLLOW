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
        let Rule::Standing(Some(Holders { leaves, us, declaring })) = self else { return true };
        let online = |device: &str| device == us || peers.values().any(|room| room.contains(device));
        if knobs::on(knobs::Knob::Rule014, us) {
            let declaring_online = leaves.keys().any(|d| declaring.contains(d) && online(d));
            return leaves.iter().any(|(d, m)| m == master && (declaring.contains(d) || !declaring_online) && online(d));
        }
        leaves.iter().any(|(device, m)| m == master && online(device))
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
}

/// Every leaf bound and declaring the tally capability. `declares`, never `capable`, so
/// a later tally layout cannot change what older replicas read.
pub(crate) fn tree_declares(records: &[LeafRecord]) -> bool {
    !records.is_empty() && records.iter().all(|r| r.identity.is_some() && r.declares)
}

impl PartialEq for Holders {
    fn eq(&self, other: &Self) -> bool {
        self.leaves == other.leaves && self.us == other.us
    }
}

impl Eq for Holders {}

fn holders(records: &[LeafRecord]) -> Holders {
    let leaves = records.iter().filter_map(|r| r.identity.as_ref().map(|i| (i.device.clone(), i.master.clone())));
    let declaring = records.iter().filter(|r| r.declares).filter_map(|r| r.identity.as_ref().map(|i| i.device.clone())).collect();
    Holders { leaves: leaves.collect(), us: String::new(), declaring }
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

/// One leafless ask in flight for a group.
#[derive(Clone, Debug)]
struct Walk {
    /// Masters asked in this pass, in order.
    asked: Vec<String>,
    /// The package this pass sends to every target, so a slow committer and a later
    /// forward of the same bytes never seat us twice.
    package: Vec<u8>,
    /// The devices of the current target and when they were asked.
    devices: Vec<String>,
    sent: Instant,
    /// When this pass began and how many passes came before it ([`pass_gap`]).
    pass_started: Instant,
    passes: u32,
    ack: Option<KpOutcome>,
    /// The membership it serves ([`membership_span`]).
    span: usize,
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
    /// group -> (the master whose repair request we answered, our package's tag, when).
    answers: HashMap<String, (String, String, Instant)>,
    /// group -> (the master whose repair request we answered, the master it forwarded
    /// our package to, when).
    delegates: HashMap<String, (String, String, Instant)>,
    /// (group, master) -> when this device last sent that master an epoch probe or hint,
    /// a fork-stay deferral or a repair ask (HOL-SEC-209).
    invites: HashMap<(String, String), Instant>,
}

/// RAM-only bookkeeping of the leaders a device talks to: leafless walks and silent
/// catch-up responders. Never persisted; a restart starts both afresh.
#[derive(Default)]
pub(crate) struct LeadBook {
    inner: std::sync::Mutex<Inner>,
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
                .filter(|w| w.ack != Some(KpOutcome::Commit) && !w.package.is_empty())
                .map(|w| w.package.clone())
        })
    }

    fn walk_entry<'a>(i: &'a mut Inner, group_key: &str, span: usize) -> &'a mut Walk {
        i.walks.entry(group_key.to_string()).or_insert_with(|| Walk {
            asked: Vec::new(),
            package: Vec::new(),
            devices: Vec::new(),
            sent: Instant::now(),
            pass_started: Instant::now(),
            passes: 0,
            ack: None,
            span,
        })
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
            if !walk.asked.iter().any(|m| m == target) {
                walk.asked.push(target.to_string());
            }
            walk.devices.clear();
            walk.ack = None;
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
    /// a full pass restarts.
    pub(crate) fn note_walk_ask(&self, group_key: &str, target: &str, devices: Vec<String>, package: Vec<u8>, restart: bool, span: usize) {
        self.settle_walk(group_key, span);
        self.with(|i| {
            let walk = i.walks.entry(group_key.to_string()).or_insert_with(|| Walk {
                asked: Vec::new(),
                package: package.clone(),
                devices: Vec::new(),
                sent: Instant::now(),
                pass_started: Instant::now(),
                passes: 0,
                ack: None,
                span,
            });
            if restart {
                walk.asked.clear();
                walk.pass_started = Instant::now();
                walk.passes = walk.passes.saturating_add(1);
            }
            walk.package = package;
            walk.asked.push(target.to_string());
            walk.devices = devices;
            walk.sent = Instant::now();
            walk.ack = None;
        })
    }

    /// An ack from `device` for `tag`: counts only from a device we asked, for the
    /// package we sent it.
    pub(crate) fn note_ack(&self, group_key: &str, device: &str, tag: &str, outcome: KpOutcome) -> bool {
        self.with(|i| {
            let Some(walk) = i.walks.get_mut(group_key) else { return false };
            if !walk.devices.iter().any(|d| d == device) || package_tag(&walk.package) != tag {
                return false;
            }
            // One device's Cannot never outweighs a sibling that took it.
            if walk.ack.is_none() || outcome != KpOutcome::Cannot {
                walk.ack = Some(outcome);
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

    /// Whether the walk should step on now: the target said it cannot, or nothing came
    /// back within [`WALK_STEP`]. An ack that it commits or forwards waits for the
    /// ordinary re-ask.
    pub(crate) fn walk_step_due(&self, group_key: &str) -> bool {
        self.with(|i| {
            i.walks.get(group_key).is_some_and(|w| match w.ack {
                Some(KpOutcome::Cannot) => true,
                Some(_) => false,
                None => w.sent.elapsed() >= WALK_STEP,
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

    /// Anything for the group from `master`: its clock stops and a skip of it ends.
    pub(crate) fn heard(&self, group_key: &str, master: &str) {
        self.with(|i| {
            i.clocks.remove(&(group_key.to_string(), master.to_string()));
            if i.skips.get(group_key).is_some_and(|(m, _)| m == master) {
                i.skips.remove(group_key);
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
            if i.skips.get(group_key).is_some_and(|(_, at)| now.saturating_duration_since(*at) >= SKIP_FOR) {
                i.skips.remove(group_key);
            }
            let silent: Option<(String, Instant)> = i
                .clocks
                .iter()
                .filter(|((g, _), started)| g == group_key && now.saturating_duration_since(**started) >= SILENCE_AFTER)
                .map(|((_, m), started)| (m.clone(), *started))
                .min_by(|a, b| a.1.cmp(&b.1).then_with(|| a.0.cmp(&b.0)));
            if let Some((master, _)) = silent {
                i.clocks.remove(&(group_key.to_string(), master.clone()));
                // One skip per window: a second silent responder waits for this one's to lapse.
                if !i.skips.contains_key(group_key) {
                    i.skips.insert(group_key.to_string(), (master, now));
                }
            }
            i.skips.get(group_key).map(|(m, _)| m.clone()).into_iter().collect()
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
            Rule::Standing(Some(Holders { leaves: leaves.iter().map(|(d, m)| (d.to_string(), m.to_string())).collect(), us: String::new(), declaring: Default::default() }))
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
