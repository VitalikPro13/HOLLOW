//! A server in recovery at this replica (DEVICE_PROOF_DESIGN 8.8): what it held when it
//! heard of the recovery, and the hold that keeps every member's seat and server until
//! the recovery ends. The hold grants no authority: `op_allowed` reads the fold as it is.

use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use super::authority::Verdict;
use super::fold::OpKey;
use super::operations::{CrdtOp, CrdtPayload};
use super::server_state::ServerState;

/// What a member's seat or server may keep during a recovery, per group.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) enum Hold {
    Out,
    /// An existing seat stays; nothing removes the server.
    Keep,
    /// Also accepts a new seat (implies `Keep`).
    Seat,
}

/// The `floor_pending` row: recorded at the trigger and never moved (R33-1).
#[derive(Debug, Clone)]
pub(crate) struct Recovery {
    pub(crate) trigger_ms: u64,
    /// The pre-trigger base, content id hex (None: the founding op).
    pub(crate) base: Option<String>,
    pub(crate) base_op: Option<CrdtOp>,
    /// The whole fold at the trigger.
    pub(crate) pre: Arc<ServerState>,
    /// The kicks, bans and leaves the fold held at the trigger: any other is later.
    pub(crate) removals: BTreeSet<OpKey>,
    /// Per group (`""` = the server group, else the channel id): the certified masters
    /// holding a bound leaf there at the trigger. None until the node recorded them.
    pub(crate) leaves: Option<BTreeMap<String, BTreeSet<String>>>,
    /// A kick or ban this replica would not tear down for (R33-11): who removed us.
    pub(crate) shell: Option<String>,
    /// The floor round under the previous view (8.8 item 1, H4). RAM only: after a
    /// restart mid-round the mark names the pre-trigger base.
    pub(crate) round: Option<Round>,
    /// B, the checkpoint our mark names (`floor_b`): for the mark, the pin and KEEP only.
    pub(crate) floor_b: Option<CrdtOp>,
    /// Part A (HOL-SEC-230, -231): the (master, device) pairs whose folded ops the view
    /// stopped counting at the trigger. Empty for a base step-back (8.8 item 1).
    pub(crate) dropped: Vec<(String, String)>,
    /// The ops those devices proved that the fold held at the trigger, by (author, ms,
    /// counter) to content id: they keep counting here until the recovery decides them.
    pub(crate) kept: BTreeMap<(String, u64, u32), [u8; 32]>,
    /// HOL-SEC-235: when this replica learned the recovery cut one of the owner's devices
    /// (`of_owner`): the trigger, or the moment a part A hold last lost one more, or one
    /// let back in again, since that device knows any key set before. A removal carries no time, so this is the cut a
    /// member can see for it.
    pub(crate) owner_at: Option<u64>,
    /// Per dropped device of the owner, what already stood below the fold that held its
    /// ops (`Decision::id`): it dropped the device once before, and the owner let it back
    /// in since. No entry in a hold a build up to 0.15.3 opened (`before_loss`).
    pub(crate) known: BTreeMap<String, BTreeSet<String>>,
}

/// Something of the owner's that drops one of its devices: a settling on the base's line,
/// or the word of the base's writer on a retire or settling (`word_on`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Decision {
    /// The settling's id, or that of the retire or settling the writer names.
    pub(crate) id: String,
    /// When it was signed, for a hold with no record of its own (`before_loss`); the
    /// newest settling always decided such a hold, so it reads as later than anything.
    at_ms: i64,
}

/// The owner as the previous view judged it, while the round runs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Round {
    pub(crate) owner: String,
    /// Owner devices that wrote the pre-trigger base or its held ancestors and that the
    /// new view no longer counts: counted again until the round ends.
    pub(crate) recount: Vec<String>,
    /// Content ids of every checkpoint held at the trigger (RC32-2).
    pub(crate) held_at_trigger: BTreeSet<[u8; 32]>,
    /// The owner's entry in the new view, put back when the round ends.
    pub(crate) unpinned: super::authority::ViewEntry,
}

#[derive(Serialize, Deserialize)]
struct Row {
    trigger_ms: u64,
    #[serde(default)]
    base: Option<String>,
    #[serde(default)]
    base_op: Option<CrdtOp>,
    pre: ServerState,
    #[serde(default)]
    removals: Vec<OpKey>,
    #[serde(default)]
    leaves: Option<BTreeMap<String, BTreeSet<String>>>,
    #[serde(default)]
    shell: Option<String>,
    #[serde(default)]
    floor_b: Option<CrdtOp>,
    #[serde(default)]
    dropped: Vec<(String, String)>,
    #[serde(default)]
    kept: Vec<(String, u64, u32, String)>,
    #[serde(default)]
    owner_at: Option<u64>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    known: BTreeMap<String, BTreeSet<String>>,
}

impl Recovery {
    pub(crate) fn to_json(&self) -> Option<String> {
        let row = Row {
            trigger_ms: self.trigger_ms,
            base: self.base.clone(),
            base_op: self.base_op.clone(),
            pre: self.pre.lean_snapshot(),
            removals: self.removals.iter().cloned().collect(),
            leaves: self.leaves.clone(),
            shell: self.shell.clone(),
            floor_b: self.floor_b.clone(),
            dropped: self.dropped.clone(),
            kept: self.kept.iter().map(|((a, ms, c), h)| (a.clone(), *ms, *c, hex::encode(h))).collect(),
            owner_at: self.owner_at,
            known: self.known.clone(),
        };
        // The row carries a whole state: serde's frames for it take a few hundred KB in a
        // Windows debug build, more than a node task has left (as `parse_state`).
        std::thread::scope(|scope| std::thread::Builder::new().stack_size(8 << 20).spawn_scoped(scope, || serde_json::to_string(&row).ok()).ok()?.join().ok().flatten())
    }

    pub(crate) fn from_json(json: &str) -> Option<Self> {
        let row: Row = std::thread::scope(|scope| std::thread::Builder::new().stack_size(8 << 20).spawn_scoped(scope, || serde_json::from_str::<Row>(json).ok()).ok()?.join().ok().flatten())?;
        let removals = row.removals.into_iter().collect();
        let mut kept = BTreeMap::new();
        for (a, ms, c, h) in row.kept {
            let h: [u8; 32] = hex::decode(&h).ok()?.try_into().ok()?;
            kept.insert((a, ms, c), h);
        }
        Some(Self {
            trigger_ms: row.trigger_ms,
            base: row.base,
            base_op: row.base_op,
            pre: Arc::new(row.pre),
            removals,
            leaves: row.leaves,
            shell: row.shell,
            round: None,
            floor_b: row.floor_b,
            dropped: row.dropped,
            kept,
            owner_at: row.owner_at,
            known: row.known,
        })
    }

    /// A part A hold: the fold keeps what it held, no base was stepped back.
    pub(crate) fn keeps_fold(&self) -> bool {
        !self.dropped.is_empty()
    }

    /// Whether this recovery cut off one of `owner`'s devices: a base step-back (only the
    /// owner writes checkpoints) or a part A hold of an owner device. Only such a recovery
    /// ends in the owner's settling, which replaces the join key.
    pub(crate) fn of_owner(&self, owner: Option<&str>) -> bool {
        self.base.is_some() || self.dropped.iter().any(|(m, _)| Some(m.as_str()) == owner)
    }

    /// Whether this hold keeps `op` counted: one of the ops it recorded, proved by a
    /// device it recorded, judged by the op's own content id (never the one held at its
    /// key, HOL-SEC-224).
    pub(crate) fn keeps(&self, op: &CrdtOp) -> bool {
        let Some(dev) = op.dev.as_deref() else { return false };
        self.kept.get(&(op.author.clone(), op.hlc.physical_ms, op.hlc.counter)).is_some_and(|h| *h == op.content_hash())
            && self.dropped.iter().any(|(m, d)| *m == op.author && *d == dev.device)
    }

    /// Whether `master` held a bound leaf in `group` at the trigger.
    fn had_leaf(&self, group: &str, master: &str) -> bool {
        self.leaves.as_ref().and_then(|l| l.get(group)).is_some_and(|s| s.contains(master))
    }
}

/// HOL-SEC-235: whether `op` admits a newcomer after `after_ms` on a key from before it
/// (an older client, or a member that had not heard of the cut): a device cut off then may
/// hold that key. `fresh` = `ServerState::keys_set_after(after_ms)`.
pub(crate) fn stale_admission(op: &CrdtOp, after_ms: u64, fresh: &HashSet<String>) -> bool {
    match &op.payload {
        CrdtPayload::MemberAdded { ask, .. } => {
            op.hlc.physical_ms > after_ms && !ask.as_ref().and_then(|a| a.key.as_ref()).is_some_and(|k| fresh.contains(k))
        }
        _ => false,
    }
}

/// What part A's trigger weighs across a rebuild (`ServerState::kept_candidates`).
pub(crate) struct KeptCandidates {
    ops: Vec<(OpKey, String, [u8; 32])>,
    pre: Arc<ServerState>,
    removals: BTreeSet<OpKey>,
    /// [`Recovery::known`] of the owner's devices among them.
    known: BTreeMap<String, BTreeSet<String>>,
}

/// The master a kick, ban or leave takes out.
pub(crate) fn removal_target(op: &CrdtOp) -> Option<&str> {
    match &op.payload {
        CrdtPayload::MemberRemoved { peer_id, .. } | CrdtPayload::MemberBanned { peer_id, .. } => Some(peer_id),
        _ => None,
    }
}

/// What a removal of us during a recovery does here (R33-11).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum Teardown {
    /// Not in recovery, or our own leave, or the owner's counted device removed us.
    Go,
    /// The hold keeps the server.
    Keep,
    /// Kept as a shell until the recovery ends: removed by this master.
    Shell(String),
}

impl ServerState {
    pub(crate) fn in_recovery(&self) -> bool {
        self.recovery.is_some()
    }

    /// Whether this replica signs its own ops (the node set the signer and the clock).
    pub(super) fn can_author(&self) -> bool {
        self.hlc.is_some() && self.signer_set()
    }

    /// A floor holds this server's base (rule 4): members see no step-back banner.
    pub(crate) fn floor_holds(&self) -> bool {
        self.floor_base
    }

    /// The one predicate every hold site asks (8.8): `channel` None = the server group.
    pub(crate) fn recovery_hold(&self, channel: Option<&str>, master: &str) -> Hold {
        let Some(r) = &self.recovery else { return Hold::Out };
        let m = super::resolve_identity(master);
        if self.is_banned(&m) || self.removed_after_trigger(r, &m).is_some() {
            return Hold::Out;
        }
        let in_pre = r.pre.is_member(&m);
        if !in_pre {
            return Hold::Out;
        }
        match channel {
            None => {
                if r.had_leaf("", &m) || self.counted_admission(&m) { Hold::Seat } else { Hold::Keep }
            }
            Some(ch) => {
                let sees = if self.is_member(&m) && self.channels.contains_key(ch) { self.can_see_channel(&m, ch) } else { r.pre.can_see_channel(&m, ch) };
                match (sees, r.had_leaf(ch, &m)) {
                    (false, _) => Hold::Out,
                    (true, true) => Hold::Seat,
                    (true, false) => Hold::Keep,
                }
            }
        }
    }

    /// 8.8 class 3, our side: the fold counts us, the hold keeps us, or we are a shell.
    pub(crate) fn held_as_member(&self, us: &str) -> bool {
        self.is_member(us) || self.recovery_hold(None, us) != Hold::Out || self.recovery.as_ref().is_some_and(|r| r.shell.is_some())
    }

    /// 8.8 class 3, a peer's side: the fold counts it or KEEP holds it (a shell is never
    /// answered: it is out of KEEP once removed).
    /// Whether the join key in force was set by a device `view` does not count and no
    /// retire endorses: one a recovery cut off, which part A's hold (or a fold that has not
    /// rebuilt under `view` yet) still counts. That device knows the key, so it admits
    /// nobody new and no entry names it (F5); the settling sets a fresh one.
    pub(crate) fn join_key_dropped(&self, view: &super::authority::AuthorityView) -> bool {
        let Some(reg) = self.join_secret.as_ref().filter(|_| self.cut && view.is_set()) else { return false };
        self.op_log.iter().any(|o| {
            o.hlc == *reg.hlc()
                && matches!(&o.payload, CrdtPayload::JoinKeySet { secret } if secret == reg.read())
                && o.dev.as_deref().is_some_and(|d| !view.counts(&o.author, &d.device))
                && !self.is_endorsed(o)
        })
    }

    /// HOL-SEC-235: the newest moment the owner identity cut a device off, as this replica
    /// can tell: the owner roster's newest recovery (on the owner's own devices raised by
    /// their cut-off record, lost removals included) and, during a recovery of the owner's
    /// devices, when this replica learned of it, since a removal carries no time. Wall
    /// clocks: a recovery may be dated up to 10 min ahead and op stamps drift up to 5 min,
    /// so a key or admission stamped that close to the cut is judged by its stamp alone.
    pub(crate) fn owner_cut_ms(&self) -> Option<u64> {
        let owner = self.anchor_owner()?;
        let roster = self.authority.entry(&owner).and_then(|e| e.auth.as_ref()).and_then(|a| a.cut_ms).and_then(|ms| u64::try_from(ms).ok());
        let held = self.recovery.as_deref().filter(|r| r.of_owner(Some(&owner))).map(|r| r.owner_at.unwrap_or(r.trigger_ms));
        roster.max(held)
    }

    /// HOL-SEC-235 (Vitalik, Nov 27): whether a newcomer naming the key in force waits: it
    /// was set no later than the owner's newest cut, so a device cut off then may hold it.
    /// However a hold ends, only a key set since (or the one the owner's settling put in
    /// force after the cut) admits again; the ask stays open (`Verdict::Later`).
    pub(crate) fn join_key_waits(&self) -> bool {
        let (Some(reg), Some(cut)) = (self.join_secret.as_ref().filter(|_| self.cut), self.owner_cut_ms()) else { return false };
        let from_base = !self.held_ops().any(|o| o.hlc == *reg.hlc() && matches!(o.payload, CrdtPayload::JoinKeySet { .. }));
        (reg.hlc().physical_ms <= cut || (from_base && self.base_writer_dropped())) && !self.key_from_settling_after_cut()
    }

    /// Whether the base's own checkpoint was proven by a device the NEW view drops and no
    /// retire endorses: that device holds every key the base brings, however stamped.
    fn base_writer_dropped(&self) -> bool {
        let Some(b) = self.base.as_ref() else { return false };
        let held = self.recovery.as_ref().and_then(|r| r.base_op.as_ref()).into_iter().chain(self.op_log.iter()).chain(self.stored.iter().map(|(o, _)| o));
        held.filter(|o| matches!(o.payload, CrdtPayload::ServerCheckpoint { .. }))
            .find(|o| self.content_of(o) == b.hash)
            .is_some_and(|o| self.new_view_verdict(o) != Verdict::Counted && !self.endorsed_by_new_view(o))
    }

    /// HOL-SEC-235: whether the join gate turns away every newcomer whatever its link
    /// names: `link_refusal` matches every ask against `join_public_text`, so none in force
    /// refuses all, as does `join_key_dropped`; `verdict` holds all on `join_key_waits`. The
    /// paused invite notices, the owner's and everyone else's, read exactly this.
    pub(crate) fn join_key_admits_nobody(&self) -> bool {
        self.join_public_text().is_none() || self.join_key_waits() || self.join_key_dropped(&self.authority)
    }

    /// HOL-SEC-235: when a key we set would no longer wait (`join_key_waits`): `None` =
    /// now, `Some(ms)` = once our clock is past the owner's cut, which a recovery may date
    /// up to 10 min ahead of us. Stamping past our wall instead would break the drift
    /// bound peers hold our ops to.
    pub(crate) fn invite_reset_due_ms(&self, wall: u64) -> Option<u64> {
        let cut = self.owner_cut_ms().filter(|_| self.cut)?;
        let minted = self.hlc.as_ref().map_or(0, |h| h.latest().physical_ms).max(wall);
        (minted <= cut).then(|| cut.saturating_add(1))
    }

    /// Whether the base is a settling the owner wrote holding every cut this replica knows
    /// of: its roster names the current base and every counted removal of the owner's
    /// devices, so none of the devices it drops holds what it set.
    fn settled_after_cut(&self) -> bool {
        let (Some(base), Some(owner)) = (self.base.as_ref(), self.anchor_owner()) else { return false };
        let (Some(_), Some(roster)) = (base.state.cp_settles.as_ref(), base.state.cp_roster.as_ref()) else { return false };
        let Some(now) = self.authority.entry(&owner).and_then(|e| e.auth.as_ref()) else { return false };
        if roster.master != owner {
            return false;
        }
        let theirs = roster.reverified().authority();
        theirs.base == now.base && now.removed.keys().all(|d| theirs.removed.contains_key(d))
    }

    /// The key in force is the one a settling after the cut put there (finding 4: a
    /// recovery dated ahead never makes the settling's own fresh key wait).
    fn key_from_settling_after_cut(&self) -> bool {
        let (Some(reg), Some(base)) = (self.join_secret.as_ref(), self.base.as_ref()) else { return false };
        base.state.join_secret.as_ref().is_some_and(|then| then.hlc() == reg.hlc() && then.read() == reg.read()) && self.settled_after_cut()
    }

    /// HOL-SEC-235: the invite keys (as an ask names them) set after `after_ms`: by the
    /// owner, proven by a device the view counts; or, set by no held op (a base brought
    /// them, written by a device the view counts), the key in force or a retired one
    /// stamped after it, or the key a settling after the cut put in force. No device cut
    /// off by then can hold one.
    pub(super) fn keys_set_after(&self, after_ms: u64) -> HashSet<String> {
        let Some(owner) = self.anchor_owner() else { return Default::default() };
        let key_ops: Vec<&CrdtOp> = self.held_ops().filter(|o| matches!(o.payload, CrdtPayload::JoinKeySet { .. })).collect();
        let mut out: HashSet<String> = key_ops
            .iter()
            .filter(|o| o.author == owner && o.hlc.physical_ms > after_ms)
            .filter(|o| o.proven_device().is_some() && self.new_view_verdict(o) == Verdict::Counted)
            .filter_map(|o| match &o.payload {
                CrdtPayload::JoinKeySet { secret } => super::server_state::join_key_text(secret),
                _ => None,
            })
            .collect();
        let from_base = |at: &super::hlc::HlcTimestamp| !key_ops.iter().any(|o| o.hlc == *at);
        let base_dropped = self.base_writer_dropped();
        if let Some(reg) = self.join_secret.as_ref().filter(|r| from_base(r.hlc()))
            && ((reg.hlc().physical_ms > after_ms && !base_dropped) || self.key_from_settling_after_cut())
        {
            out.extend(super::server_state::join_key_text(reg.read()));
        }
        for (_, secret) in self.join_secrets_retired.iter().filter(|(at, _)| at.physical_ms > after_ms && from_base(at) && !base_dropped) {
            out.extend(super::server_state::join_key_text(secret));
        }
        out
    }

    pub(crate) fn keeps_peer(&self, peer: &str) -> bool {
        self.is_member(peer) || self.recovery_hold(None, peer) != Hold::Out
    }

    /// 8.8 class 3, where a peer is placed or answered as a co-member: the fold or SEAT.
    pub(crate) fn seats_peer(&self, peer: &str) -> bool {
        self.is_member(peer) || self.recovery_hold(None, peer) == Hold::Seat
    }

    /// The state that judges channels for our liveness reads: the pre-trigger state while
    /// the hold keeps us and the fold no longer holds us.
    pub(crate) fn liveness_state(&self, us: &str) -> &ServerState {
        match self.recovery.as_deref() {
            Some(r) if !self.is_member(us) && self.held_as_member(us) => &r.pre,
            _ => self,
        }
    }

    /// The state that judges `master`'s channels: the fold while it counts the master,
    /// else the pre-trigger state while the hold gives it at least `level`.
    pub(crate) fn judged_for(&self, master: &str, level: Hold) -> Option<&ServerState> {
        if self.is_member(master) {
            return Some(self);
        }
        let r = self.recovery.as_deref()?;
        (level > Hold::Out && self.recovery_hold(None, master) >= level).then_some(&*r.pre)
    }

    /// A kick, ban or leave of `master` the current fold admits that the fold did not
    /// hold at the trigger.
    fn removed_after_trigger<'a>(&'a self, r: &Recovery, master: &str) -> Option<&'a CrdtOp> {
        self.op_log
            .iter()
            .filter(|o| removal_target(o) == Some(master))
            .filter(|o| !r.removals.contains(&(o.author.clone(), o.hlc.clone())))
            .max_by(|a, b| a.hlc.cmp(&b.hlc))
    }

    /// HOL-SEC-234: whether `peer` may be handed an op that `carries_secret`. Outside a
    /// recovery the existing gates decide (true here). During one, only a fold member whose
    /// admission the NEW view counts, through every admitter back to the base or the owner:
    /// not one only the hold keeps counted. The members a settling may drop thus never get
    /// a key or door set while the person picks, and only kept members hand out links.
    /// HOL-SEC-235: nor one let in after the owner's cut on a key from before it (the
    /// settling drops it, `stale_admission`); the owner's devices, never in a hold, apply
    /// that part until a checkpoint of theirs follows the cut.
    pub(crate) fn takes_secrets(&self, peer: &str) -> bool {
        let hold = self.in_recovery();
        // A cut the base already follows: the owner's checkpoint since seats whom it seats.
        let cut = self.owner_cut_ms().filter(|c| self.cut_since_base(*c));
        let ours = self.hlc.as_ref().map(|h| h.actor()).is_some_and(|me| self.anchor_owner().as_deref() == Some(me));
        let judged = hold || (ours && cut.is_some());
        if !judged {
            return true;
        }
        let cut = cut.map(|c| (c, self.keys_set_after(c)));
        let mut seen = HashSet::new();
        self.admitted_by_view(&super::resolve_identity(peer), hold, cut.as_ref(), &mut seen)
    }

    /// Whether `cut_ms` falls after the base was written (after the founding op, without
    /// one): admissions since it are judged one by one, not seated by the base.
    fn cut_since_base(&self, cut_ms: u64) -> bool {
        let at = match self.base.as_ref() {
            Some(b) => Some(b.hlc.physical_ms),
            None => super::authority::founding_op(self).map(|o| o.hlc.physical_ms),
        };
        at.is_none_or(|at| cut_ms >= at)
    }

    /// [`Self::takes_secrets`] for `op` going to `peer`: false when the rule withholds it.
    /// A checkpoint this replica held before its recovery began (the base it recorded at
    /// the trigger, that base's lineage, or one first folded earlier) is every member's of
    /// that day (the floor pins one for KEEP), never one set while the person picks.
    pub(crate) fn may_hand(&self, op: &CrdtOp, peer: &str) -> bool {
        !op.payload.carries_secret() || self.takes_secrets(peer) || self.folded_before_recovery(op)
    }

    fn folded_before_recovery(&self, op: &CrdtOp) -> bool {
        let Some(r) = self.recovery.as_deref() else { return false };
        if !matches!(op.payload, CrdtPayload::ServerCheckpoint { .. }) {
            return false;
        }
        // A step back drops the old base's first fold; the recovery row keeps its id.
        let id = hex::encode(self.content_of(op));
        r.base.as_deref() == Some(id.as_str())
            || r.pre.cp_lineage.contains(&id)
            || self.first_folds.get(&id).is_some_and(|ms| *ms < r.trigger_ms)
    }

    /// `hold`: the new view must count each admission; `cut`: the owner's cut and the keys
    /// set since, against which an admission after it must name one.
    fn admitted_by_view(&self, master: &str, hold: bool, cut: Option<&(u64, HashSet<String>)>, seen: &mut HashSet<String>) -> bool {
        if !self.is_member(master) || self.is_banned(master) {
            return false;
        }
        if self.anchor_owner().as_deref() == Some(master) {
            return true;
        }
        // A cycle of admissions proves nothing.
        if !seen.insert(master.to_string()) {
            return false;
        }
        let added = self.op_log.iter().rev().find(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if peer_id == master));
        match added {
            // Seated by the base, which the view judged eligible.
            None => true,
            Some(o) => {
                (!hold || self.new_view_verdict(o) == Verdict::Counted || self.endorsed_by_new_view(o))
                    && !cut.is_some_and(|(at, fresh)| stale_admission(o, *at, fresh))
                    && self.admitted_by_view(&o.author, hold, cut, seen)
            }
        }
    }

    /// [`Self::direct_verdict`] by the NEW view: a floor round counts the owner's dropped
    /// writers again (8.8 item 1, H4) to judge the fold, never who takes a secret
    /// (HOL-SEC-234). Read off the live view, not `Round.unpinned`, which a roster saved
    /// during the round leaves stale.
    fn new_view_verdict(&self, op: &CrdtOp) -> Verdict {
        let round = self.recovery.as_ref().and_then(|r| r.round.as_ref()).filter(|r| r.owner == op.author);
        match (round, op.dev.as_deref()) {
            (Some(round), Some(dev)) if self.authority.is_set() && round.recount.contains(&dev.device) => Verdict::Uncounted,
            _ => self.direct_verdict(op),
        }
    }

    /// [`Self::is_endorsed`] by the NEW view: during the floor round an endorsement of the
    /// owner's op counts only from a retire (or a base's carried one) whose prover the
    /// round does not count again, never the dropped device vouching for itself.
    fn endorsed_by_new_view(&self, op: &CrdtOp) -> bool {
        let round = self.recovery.as_ref().and_then(|r| r.round.as_ref()).filter(|r| r.owner == op.author);
        let (Some(round), Some(dev)) = (round, op.dev.as_deref()) else { return self.is_endorsed(op) };
        if !self.is_endorsed(op) {
            return false;
        }
        let h = hex::encode(op.content_hash());
        let names = |device: &str, refs: &[super::operations::OpRef]| device == dev.device && refs.iter().any(|r| r.ms == op.hlc.physical_ms && r.c == op.hlc.counter && r.h == h);
        let held = self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)).chain(self.held.iter().map(|(o, _)| o));
        let by_retire = held.filter(|r| r.author == op.author).any(|r| match &r.payload {
            CrdtPayload::DeviceRetired { device, ops: refs, .. } => names(device, refs) && self.new_view_verdict(r) == Verdict::Counted,
            _ => false,
        });
        by_retire
            || self.base.as_ref().is_some_and(|b| b.endorsements().any(|e| e.author == op.author && !round.recount.contains(&e.by) && names(&e.device, &e.refs)))
    }

    /// HOL-SEC-286: whether the fold counts `us` without this recovery's hold: outside one,
    /// membership; during one, an admission chain the NEW view counts (a step-back's
    /// member is in no fold, a part A one only through the hold's kept ops).
    pub(crate) fn counts_on_own(&self, us: &str) -> bool {
        let us = super::resolve_identity(us);
        if !self.in_recovery() {
            return self.is_member(&us);
        }
        self.admitted_by_view(&us, true, None, &mut HashSet::new())
    }

    /// D34-1: `master`'s current span opens with an admission the NEW view counts.
    fn counted_admission(&self, master: &str) -> bool {
        self.op_log
            .iter()
            .rev()
            .find(|o| matches!(&o.payload, CrdtPayload::MemberAdded { peer_id, .. } if peer_id == master))
            .is_some_and(|o| self.verdict(o) == Verdict::Counted)
    }

    /// The silent re-ask (M2) of a refused admission of ours: never during a recovery,
    /// where it would seal a join ask to a door the stolen owner device holds (R34-11).
    pub(crate) fn may_reask_admission(&self, us: &str) -> bool {
        !self.in_recovery() && self.refused_own_admission(us)
    }

    /// A member of the base, its parent or the pre-trigger state: who may send a floor
    /// mark the plan then judges against the checkpoint it names.
    pub(super) fn floor_author_known(&self, author: &str) -> bool {
        [&self.base, &self.parent].into_iter().flatten().any(|b| b.state.is_member(author))
            || self.recovery.as_ref().is_some_and(|r| r.pre.is_member(author))
    }

    /// What a removal of `us` does while this server is in recovery here.
    pub(crate) fn recovery_teardown(&self, us: &str) -> Teardown {
        let Some(r) = &self.recovery else { return Teardown::Go };
        let us = super::resolve_identity(us);
        if r.shell.is_some() {
            return Teardown::Keep;
        }
        let Some(op) = self.removed_after_trigger(r, &us) else {
            return if self.is_banned(&us) { Teardown::Go } else { Teardown::Keep };
        };
        let owner_counted = self.anchor_owner().as_deref() == Some(op.author.as_str()) && self.verdict(op) == Verdict::Counted;
        if op.author == us || owner_counted { Teardown::Go } else { Teardown::Shell(op.author.clone()) }
    }

    /// The trigger of 8.8 item 1, judged on a plan about to be installed: a member
    /// identity other than the owner whose current base the new plan no longer finds
    /// eligible, with no counted settle mark deciding it.
    pub(super) fn recovery_trigger(&self, new_base: Option<&str>, still_eligible: bool, settled: bool, owner: Option<&str>) -> Option<Recovery> {
        if self.recovery.is_some() || settled || still_eligible {
            return None;
        }
        let old = self.base.as_ref()?;
        let me = self.hlc.as_ref().map(|h| h.actor().to_string())?;
        if new_base == Some(old.hash_hex().as_str()) || owner == Some(me.as_str()) || !self.is_member(&me) {
            return None;
        }
        let base_op = self.op_log.iter().find(|o| self.op_log_dedup.get(&(o.author.clone(), o.hlc.clone())) == Some(&old.hash)).cloned();
        let removals = self
            .op_log
            .iter()
            .chain(self.stored.iter().map(|(o, _)| o))
            .filter(|o| removal_target(o).is_some())
            .map(|o| (o.author.clone(), o.hlc.clone()))
            .collect();
        let now_ms = super::hlc::wall_clock_ms();
        Some(Recovery {
            trigger_ms: now_ms,
            base: Some(old.hash_hex()),
            base_op,
            pre: Arc::new(self.lean_snapshot()),
            removals,
            leaves: None,
            shell: None,
            round: None,
            floor_b: None,
            dropped: Vec::new(),
            kept: BTreeMap::new(),
            owner_at: Some(now_ms),
            known: BTreeMap::new(),
        })
    }

    /// Part A (HOL-SEC-230, -231), before a rebuild: the folded ops it may drop, proved
    /// by a device the view now judges Uncounted (never Missing: a roster not held yet
    /// decides nothing) for an identity other than ours (ours settles through our own
    /// settling). Empty under a base step-back, which 8.8 item 1 holds, or when we are no
    /// member. With them, the fold as it stands (`pre`).
    /// Whether `kept_candidates` would find any (no snapshot): the common rebuild skips it.
    pub(super) fn may_keep(&self) -> bool {
        let Some(me) = self.hlc.as_ref().map(|h| h.actor()) else { return false };
        self.recovery.as_ref().is_none_or(|r| r.keeps_fold())
            && self.op_log.iter().any(|o| o.author != me && o.dev.is_some() && self.verdict(o) == Verdict::Uncounted)
    }

    /// `folded`: whether the fold held an op of the log; at a restart the log carries
    /// every row stored without a park mark, the ones never folded too. `base`, `line`: what
    /// that fold stood on.
    #[inline(never)]
    pub(super) fn kept_candidates(&self, folded: &dyn Fn(&CrdtOp) -> bool, base: Option<&super::fold::Base>, line: &[super::fold::LineSettling]) -> Option<KeptCandidates> {
        if self.recovery.as_ref().is_some_and(|r| !r.keeps_fold()) {
            return None;
        }
        let me = self.hlc.as_ref().map(|h| h.actor().to_string())?;
        if !self.is_member(&me) {
            return None;
        }
        let ops: Vec<(OpKey, String, [u8; 32])> = self
            .op_log
            .iter()
            // The full verdict: an op a retire endorses or this hold keeps folds anyway, so
            // only a view change since the last fold makes one (and the snapshot) here.
            .filter(|o| o.author != me && self.verdict(o) == Verdict::Uncounted && folded(o))
            .filter_map(|o| Some(((o.author.clone(), o.hlc.clone()), o.proven_device()?.to_string(), o.content_hash())))
            .collect();
        if ops.is_empty() {
            return None;
        }
        let removals = self
            .op_log
            .iter()
            .chain(self.stored.iter().map(|(o, _)| o))
            .filter(|o| removal_target(o).is_some())
            .map(|o| (o.author.clone(), o.hlc.clone()))
            .collect();
        let owner = self.anchor_owner();
        let known = ops
            .iter()
            .filter(|(k, _, _)| Some(&k.0) == owner.as_ref())
            .map(|(_, d, _)| {
                let word = base.iter().flat_map(|b| &b.state.cp_decided).find(|w| w.device == *d).map(|w| w.id.clone());
                let own = base.iter().filter_map(|b| b.state.cp_settles.as_ref()).filter(|st| st.devices.contains(d)).map(|st| st.id());
                (d.clone(), line.iter().filter(|l| l.names(d)).map(|l| l.id.clone()).chain(word).chain(own).collect())
            })
            .collect();
        Some(KeptCandidates { ops, pre: Arc::new(self.lean_snapshot()), removals, known })
    }

    /// Part A's trigger, after the rebuild: the candidates it no longer folds, for
    /// devices nothing decides (`device_decided`). A new hold, or the current part A hold
    /// grown by the new losses.
    pub(super) fn kept_trigger(&self, c: KeptCandidates) -> Option<Recovery> {
        let all = || self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o));
        let deciders = Self::deciders(all());
        let owner = self.anchor_owner();
        let lost: Vec<(OpKey, String, [u8; 32])> = c
            .ops
            .into_iter()
            .filter(|(k, _, _)| !self.op_log.iter().any(|o| o.author == k.0 && o.hlc == k.1))
            .filter(|(k, d, _)| !self.device_decided(&deciders, self.base.as_deref(), owner.as_deref(), &k.0, d, &|x| c.known.get(d).is_some_and(|ids| ids.contains(&x.id))))
            .collect();
        if lost.is_empty() {
            return None;
        }
        let mut r = match self.recovery.as_deref() {
            Some(r) => r.clone(),
            None => Recovery {
                trigger_ms: super::hlc::wall_clock_ms(),
                base: None,
                base_op: None,
                pre: c.pre,
                removals: c.removals,
                leaves: None,
                shell: None,
                round: None,
                floor_b: None,
                dropped: Vec::new(),
                kept: BTreeMap::new(),
                owner_at: None,
                known: BTreeMap::new(),
            },
        };
        let mut cut = r.owner_at.is_none() && r.of_owner(owner.as_deref());
        for ((author, hlc), dev, h) in lost {
            if Some(&author) == owner.as_ref() {
                r.known.entry(dev.clone()).or_default().extend(c.known.get(&dev).into_iter().flatten().cloned());
            }
            // Also for one dropped before: it counted again meanwhile, so it may know a key
            // set since.
            cut |= Some(&author) == owner.as_ref();
            let pair = (author.clone(), dev);
            if !r.dropped.contains(&pair) {
                r.dropped.push(pair);
            }
            r.kept.insert((author, hlc.physical_ms, hlc.counter), h);
        }
        r.dropped.sort();
        if cut {
            // Never back: our clock may have been set back since the last loss.
            r.owner_at = r.owner_at.max(Some(super::hlc::wall_clock_ms().max(r.trigger_ms)));
        }
        Some(r)
    }

    /// The ops that can decide a dropped device: retires and settle signs.
    pub(super) fn deciders<'a>(ops: impl Iterator<Item = &'a CrdtOp>) -> Vec<&'a CrdtOp> {
        ops.filter(|o| matches!(o.payload, CrdtPayload::DeviceRetired { .. } | CrdtPayload::SettleSign { .. })).collect()
    }

    /// Whether `device` of `master` needs no hold: the view counts it again, a counted
    /// retire of `master` names it (it decides what the device's ops count for), or, for
    /// the owner, one of its decisions (`decisions`) drops it. `past` = one from before the
    /// device was last lost: it decides that earlier loss only.
    pub(super) fn device_decided(
        &self,
        deciders: &[&CrdtOp],
        base: Option<&super::fold::Base>,
        owner: Option<&str>,
        master: &str,
        device: &str,
        past: &dyn Fn(&Decision) -> bool,
    ) -> bool {
        if self.authority.counts(master, device) {
            return true;
        }
        if deciders.iter().any(|o| {
            o.author == master
                && matches!(&o.payload, CrdtPayload::DeviceRetired { device: d, .. } if d == device)
                && self.direct_verdict(o) == Verdict::Counted
        }) {
            return true;
        }
        owner == Some(master) && base.is_some_and(|b| self.decisions(b, master, device).iter().any(|d| !past(d)))
    }

    /// What `base` rests on that drops `device` of the owner `master`, each on the word of a
    /// device the view counts and that is not itself dropped by it: the newest settling on
    /// its line, by its mark or by the writer of the settling checkpoint; an earlier one,
    /// which up to 0.15.3 a later one did not name again; or what the base's writer says of a
    /// compacted retire (`word_on`), all a member back later can read of one. Post windows and
    /// endorsements decide nothing: nobody signed them, and an honest checkpoint carries on
    /// what a stolen device wrote into its parent.
    fn decisions(&self, base: &super::fold::Base, master: &str, device: &str) -> Vec<Decision> {
        let st = base.state.cp_settles.as_ref().filter(|st| st.devices.iter().any(|d| d == device));
        let own = st.filter(|st| base.writer.as_ref().is_some_and(|w| self.authority.counts(master, w) && !st.devices.iter().any(|d| d == w)));
        let mut out: Vec<Decision> = own.map(|st| Decision { id: st.id(), at_ms: i64::MAX }).into_iter().collect();
        let newest = base.state.cp_settled.as_deref();
        out.extend(self.counted_settlings(master, 0).filter(|l| l.names(device)).map(|l| Decision {
            id: l.id.clone(),
            at_ms: if newest == Some(l.id.as_str()) { i64::MAX } else { l.at_ms },
        }));
        out.extend(self.word_on(base, master, device).map(|(w, _)| Decision { id: w.id.clone(), at_ms: i64::try_from(base.hlc.physical_ms).unwrap_or(i64::MAX) }));
        out
    }

    /// Whether `op` folds without part A's hold: counted by the view or a retire.
    fn counts_unheld(&self, op: &CrdtOp) -> bool {
        matches!(self.direct_verdict(op), Verdict::Counted) || self.is_endorsed(op)
    }

    /// Whether `x` is from before the loss of `device` a hold without `Recovery::known` was
    /// opened for: the hold keeps an op of it dated later.
    fn before_loss(&self, r: &Recovery, master: &str, device: &str, x: &Decision) -> bool {
        let kept = |o: &&CrdtOp| o.author == master && o.proven_device() == Some(device) && r.keeps(o);
        self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)).filter(kept).any(|o| i64::try_from(o.hlc.physical_ms).is_ok_and(|ms| ms > x.at_ms))
    }

    /// The end of a part A hold: every dropped device is decided (`device_decided`), or
    /// another identity's every kept op is decided by the owner's base, or every kept op
    /// folds without the hold. Never by a clock; a kept op no longer held decides
    /// nothing (compaction is no decision).
    fn kept_hold_ends(&self, r: &Recovery) -> bool {
        let all = || self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o));
        let held = |k: &(String, u64, u32), h: &[u8; 32]| all().find(|o| o.author == k.0 && o.hlc.physical_ms == k.1 && o.hlc.counter == k.2 && o.content_hash() == *h);
        let folded: HashSet<(&str, u64, u32)> = self.op_log.iter().map(|o| (o.author.as_str(), o.hlc.physical_ms, o.hlc.counter)).collect();
        let unheld = |k: &(String, u64, u32), h: &[u8; 32]| held(k, h).is_some_and(|o| folded.contains(&(k.0.as_str(), k.1, k.2)) && self.counts_unheld(o));
        if r.kept.iter().all(|(k, h)| unheld(k, h)) {
            return true;
        }
        let deciders = Self::deciders(all());
        let owner = self.anchor_owner();
        // Another identity's op the owner's newer base no longer folds on top and holds
        // unparked (or no more): the owner's checkpoint decided it (part C's mitigation).
        let base_at = self.base.as_ref().map(|b| b.hlc.clone());
        let parked = |k: &(String, u64, u32)| {
            self.stored.iter().any(|(o, kind)| o.author == k.0 && o.hlc.physical_ms == k.1 && o.hlc.counter == k.2 && matches!(kind, super::fold::RowKind::Parked(_)))
        };
        let by_base = |k: &(String, u64, u32)| {
            base_at.as_ref().is_some_and(|b| (k.1, k.2) < (b.physical_ms, b.counter)) && !folded.contains(&(k.0.as_str(), k.1, k.2)) && !parked(k)
        };
        r.dropped.iter().all(|(m, d)| {
            let past = |x: &Decision| match r.known.get(d) {
                Some(ids) => ids.contains(&x.id),
                None => self.before_loss(r, m, d, x),
            };
            if self.device_decided(&deciders, self.base.as_deref(), owner.as_deref(), m, d, &past) {
                return true;
            }
            owner.as_deref() != Some(m.as_str())
                && r.kept
                    .iter()
                    .filter(|(k, h)| k.0 == *m && held(k, h).is_none_or(|o| o.proven_device() == Some(d.as_str())))
                    .all(|(k, h)| by_base(k) || unheld(k, h))
        })
    }

    /// The round a trigger opens (8.8 item 1): the owner devices that wrote the
    /// pre-trigger base or a held ancestor and that the new view no longer counts. None
    /// when there are none to count again (then the mark goes out at once).
    pub(super) fn open_round(&self, owner: Option<&str>) -> Option<Round> {
        let owner = owner?;
        let base = self.base.as_ref()?;
        let line: BTreeSet<String> = std::iter::once(base.hash_hex()).chain(base.state.cp_lineage.iter().cloned()).collect();
        let checkpoints = || self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)).filter(|o| matches!(o.payload, CrdtPayload::ServerCheckpoint { .. }));
        let mut recount: Vec<String> = checkpoints()
            .filter(|o| o.author == owner && line.contains(&hex::encode(self.content_of(o))))
            .filter_map(|o| o.proven_device().map(str::to_string))
            .filter(|d| !self.authority.counts(owner, d))
            .collect();
        recount.sort();
        recount.dedup();
        if recount.is_empty() {
            return None;
        }
        let held_at_trigger = checkpoints().map(|o| self.content_of(o)).collect();
        let unpinned = self.authority.entry(owner).cloned()?;
        Some(Round { owner: owner.to_string(), recount, held_at_trigger, unpinned })
    }

    /// Whether a floor round runs here (the node asks and ends it).
    pub(crate) fn floor_round_open(&self) -> bool {
        self.recovery.as_ref().is_some_and(|r| r.round.is_some())
    }

    /// `entry` for `master` as the round judges it: the owner's dropped writers counted.
    pub(super) fn round_entry(&self, master: &str, mut entry: super::authority::ViewEntry) -> super::authority::ViewEntry {
        let Some(round) = self.recovery.as_ref().and_then(|r| r.round.as_ref()).filter(|r| r.owner == master) else { return entry };
        if let Some(auth) = entry.auth.as_mut() {
            for d in &round.recount {
                auth.removed.remove(d);
                auth.counted.insert(d.clone());
            }
        }
        entry
    }

    /// Put the round's judgment of the owner into the view, where it is missing.
    pub(super) fn pin_round_view(&mut self) {
        let Some(owner) = self.recovery.as_ref().and_then(|r| r.round.as_ref()).map(|r| r.owner.clone()) else { return };
        let Some(entry) = self.authority.entry(&owner).cloned() else { return };
        let pinned = self.round_entry(&owner, entry.clone());
        if pinned != entry {
            Arc::make_mut(&mut self.authority).insert(owner, pinned);
        }
    }

    /// End the round without a mark; true when one ran.
    pub(super) fn close_round(&mut self) -> bool {
        let Some(mut r) = self.recovery.as_deref().cloned() else { return false };
        let Some(round) = r.round.take() else { return false };
        self.recovery = Some(Arc::new(r));
        Arc::make_mut(&mut self.authority).insert(round.owner, round.unpinned);
        self.refresh_view();
        true
    }

    /// End the floor round with the `floor_base`s the answers carried: pick B under the
    /// previous view, then judge under the new one and mark B unless the base holds
    /// again. None when no round runs.
    pub(crate) fn end_floor_round(&mut self, answered: &[CrdtOp]) -> Option<super::fold::Ingested> {
        let mut r = self.recovery.as_deref()?.clone();
        let round = r.round.take()?;
        let now_ms = super::hlc::wall_clock_ms();
        let answered: Vec<CrdtOp> = answered
            .iter()
            .filter(|o| o.author == round.owner && matches!(o.payload, CrdtPayload::ServerCheckpoint { .. }))
            .filter(|o| o.verify_author().is_ok() && self.base_of_content(o).is_some())
            .cloned()
            .map(|mut o| {
                o.strip_bad_proof();
                o
            })
            .collect();
        let b = self.floor_pick(&round, &answered, now_ms).or_else(|| r.base_op.clone());
        self.close_round();
        r.round = None;
        let mut fresh = Vec::new();
        if let Some(b) = b.filter(|_| self.can_author() && !self.base_holds_again(now_ms)) {
            // B's own id: B may be an answer or a base no longer held, with a variant
            // held at its key (HOL-SEC-225).
            let cp = hex::encode(b.content_hash());
            fresh.push(self.own_floor_mark(cp.clone()));
            if super::authority::base_content_for(self, &cp).is_none() {
                fresh.push(b.clone());
            }
            r.floor_b = Some(b);
            self.recovery = Some(Arc::new(r));
        }
        let mut out = self.fold_all(fresh, super::fold::Ingested::default());
        if out.recovery.is_none() {
            out.recovery = Some(self.recovery.as_ref().and_then(|r| r.to_json()));
        }
        Some(out)
    }

    /// Our floor mark on `cp`, our own entry in the view that judges it: a view rebuilt
    /// from the authority set lacks us when we authored nothing here, so the mark would
    /// count as Missing and we would step out of our own fold until an unrelated rebuild.
    pub(super) fn own_floor_mark(&mut self, cp: String) -> CrdtOp {
        let mark = self.create_op(CrdtPayload::FloorMark { cp });
        self.fill_view(std::iter::once(&mark));
        mark
    }

    /// A recovery loaded after a restart that lost its round, or one triggered while
    /// this replica could not sign: mark the pre-trigger base now (8.8 item 1).
    pub(crate) fn mark_after_restart(&mut self) -> Option<super::fold::Ingested> {
        let mut r = self.recovery.as_deref()?.clone();
        if r.round.is_some() || r.floor_b.is_some() || r.shell.is_some() || !self.can_author() || self.base_holds_again(super::hlc::wall_clock_ms()) {
            return None;
        }
        let b = r.base_op.clone()?;
        let cp = hex::encode(b.content_hash());
        let mut fresh = vec![self.own_floor_mark(cp.clone())];
        if super::authority::base_content_for(self, &cp).is_none() {
            fresh.push(b.clone());
        }
        r.floor_b = Some(b);
        self.recovery = Some(Arc::new(r));
        let mut out = self.fold_all(fresh, super::fold::Ingested::default());
        if out.recovery.is_none() {
            out.recovery = Some(self.recovery.as_ref().and_then(|r| r.to_json()));
        }
        Some(out)
    }

    /// The end of a recovery (8.8): a counted settle mark's line holds the base, or the
    /// base is eligible by rule 1 or 2 (a counted writer, or endorsed). Never while the
    /// round judges under the previous view.
    pub(super) fn recovery_ends(&self, on_settle_line: bool) -> bool {
        if self.recovery.is_none() || self.floor_round_open() {
            return false;
        }
        if let Some(r) = self.recovery.as_deref().filter(|r| r.keeps_fold()) {
            return self.kept_hold_ends(r);
        }
        if on_settle_line {
            return true;
        }
        let Some(b) = &self.base else { return false };
        self.op_log
            .iter()
            .find(|o| self.op_log_dedup.get(&(o.author.clone(), o.hlc.clone())) == Some(&b.hash))
            .is_some_and(|o| self.verdict(o) == Verdict::Counted)
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use std::sync::Arc;

    use super::super::authority::{self, AuthorityView, KeyRule};
    use super::super::fold::RowKind;
    use super::super::operations::{CrdtOp, CrdtPayload as P, MemberRole};
    use super::super::server_state::{Founder, ServerState};
    use super::super::testkeys::keys;
    use super::*;
    use crate::identity::roster::{r_pub_of, sign_consent, sign_recovery, sign_removal, sign_vouch, Roster};

    pub(crate) const OWNER: u8 = 1;
    pub(crate) const PHONE: u8 = 2;
    pub(crate) const RECOVERY: u8 = 3;
    pub(crate) const LAPTOP: u8 = 4;
    pub(crate) const MEMBER: u8 = 5;
    pub(crate) const MEMBER_PHONE: u8 = 6;
    pub(crate) const MEMBER_RECOVERY: u8 = 7;
    pub(crate) const MOD: u8 = 8;
    pub(crate) const MOD_PHONE: u8 = 9;
    pub(crate) const MOD_RECOVERY: u8 = 10;
    pub(crate) const STRANGER: u8 = 11;
    pub(crate) const MEMBER_OLD: u8 = 12;
    pub(crate) const LATE: u8 = 13;
    pub(crate) const LATE_PHONE: u8 = 14;
    pub(crate) const LATE_RECOVERY: u8 = 15;

    /// The owner's roster before and after its PHONE (every checkpoint's writer) is dropped.
    pub(crate) fn owner_rosters() -> (Roster, Roster) {
        let (master, m_id, _) = keys(OWNER);
        let mut before = Roster::genesis(&master, &keys(RECOVERY).0, &keys(PHONE).0, 1_000);
        before.add_vouch(sign_vouch(&keys(PHONE).0, &m_id, &before.base(), &keys(LAPTOP).1));
        before.add_consent(sign_consent(&keys(LAPTOP).0, &m_id));
        let mut after = before.clone();
        let recovery = sign_recovery(&master, &keys(RECOVERY).0, 2_000, std::slice::from_ref(&keys(LAPTOP).1), false);
        after.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(recovery), None).expect("the phrase drops the phone");
        (before, after)
    }

    /// A recovery in `owner` reads as later than any server a test founds: the statements
    /// are dated long before the founding ops.
    pub(crate) fn view(owner: &Roster) -> Arc<AuthorityView> {
        let mut v = AuthorityView::judging();
        let mut entry = authority::judge(&keys(OWNER).1, &KeyRule::FirstHeld, &[owner]);
        if let Some(auth) = entry.auth.as_mut().filter(|a| a.base_at.is_some_and(|at| at > 1_000)) {
            auth.base_at = Some(9_000_000_000_000);
        }
        v.insert(keys(OWNER).1, entry);
        for (tag, phone, rec) in [(MEMBER, MEMBER_PHONE, MEMBER_RECOVERY), (MOD, MOD_PHONE, MOD_RECOVERY), (LATE, LATE_PHONE, LATE_RECOVERY)] {
            let r = Roster::genesis(&keys(tag).0, &keys(rec).0, &keys(phone).0, 1_000);
            v.insert(keys(tag).1, authority::judge(&keys(tag).1, &KeyRule::FirstHeld, &[&r]));
        }
        Arc::new(v)
    }

    pub(crate) fn replica(sid: &str, tag: u8, device: u8, signs: bool) -> ServerState {
        let (kp, id, pk) = keys(tag);
        let (dkp, did, _) = keys(device);
        let mut s = ServerState::skeleton(sid.into());
        s.set_hlc(super::super::hlc::Hlc::for_device(id, &did));
        if signs {
            s.set_signer(kp, pk);
            s.set_device_signer(dkp);
        }
        s
    }

    pub(crate) fn admit(owner: &mut ServerState, tag: u8) -> CrdtOp {
        let ask = super::super::operations::JoinAsk::sign(&owner.server_id, 1, &keys(tag).0);
        owner.author_checked(P::MemberAdded { peer_id: keys(tag).1, display_name: "m".into(), follow: None, ask: Some(ask) }).unwrap()
    }

    fn checkpoint(s: &mut ServerState) -> CrdtOp {
        let covers = s.checkpoint_covers();
        let json = s.checkpoint_json(&keys(OWNER).1, &[], super::super::hlc::wall_clock_ms()).unwrap();
        s.author_checkpoint(P::ServerCheckpoint { state: json, covers }).expect("the checkpoint becomes the base").0
    }

    pub(crate) struct World {
        owner: ServerState,
        pub(crate) log: Vec<CrdtOp>,
        cp0: CrdtOp,
        pub(crate) cp1: CrdtOp,
        /// A sibling of cp1 on cp0, by the same phone: off cp1's line.
        fork: CrdtOp,
    }

    /// The owner's phone founds (committing to its recovery key), admits MEMBER and MOD
    /// (a moderator), writes cp0, admits LATE, and writes cp1: every checkpoint is the
    /// phone's.
    pub(crate) fn world() -> World {
        let (before, _) = owner_rosters();
        let (master, m_id, pk) = keys(OWNER);
        let (phone, phone_id, _) = keys(PHONE);
        let r_pub = before.r_pub.clone();
        let (mut owner, _) = ServerState::found_on("s".into(), m_id, Founder { device_peer_id: &phone_id, device: Some(&phone), r_pub: Some(&r_pub) }, master, pk);
        owner.authority = view(&before);
        admit(&mut owner, MEMBER);
        admit(&mut owner, MOD);
        owner.author_checked(P::RoleChanged { peer_id: keys(MOD).1, role: MemberRole::Moderator, priority: 0 }).unwrap();
        let cp0 = checkpoint(&mut owner);
        admit(&mut owner, LATE);
        let mut other = owner.clone();
        let cp1 = checkpoint(&mut owner);
        other.author_checked(P::ServerRenamed { new_name: "fork".into() }).unwrap();
        let fork = checkpoint(&mut other);
        let log = owner.op_log.iter().chain(owner.stored.iter().map(|(o, _)| o)).cloned().collect();
        World { owner, log, cp0, cp1, fork }
    }

    /// `tag`'s replica holding the world, judged by the owner roster from before.
    pub(crate) fn member_of(w: &World, tag: u8, device: u8, signs: bool) -> ServerState {
        let (before, _) = owner_rosters();
        let mut s = replica(&w.owner.server_id, tag, device, signs);
        s.authority = view(&before);
        s.ingest_remote(&w.log);
        assert_eq!(s.base.as_ref().map(|b| b.hash), Some(w.cp1.content_hash()), "precondition: cp1 is the base");
        s
    }

    /// The recovery reaches the replica: the owner's view drops the phone, and the floor
    /// round ends with no answer.
    pub(crate) fn hears_of_recovery(s: &mut ServerState) {
        hears_of_recovery_in_round(s);
        let _ = s.end_floor_round(&[]);
    }

    /// As `hears_of_recovery`, the round still open.
    fn hears_of_recovery_in_round(s: &mut ServerState) {
        let (_, after) = owner_rosters();
        s.authority = view(&after);
        let _ = s.rebuild_now();
    }

    fn marks_of(s: &ServerState) -> Vec<&CrdtOp> {
        s.stored.iter().filter(|(_, k)| *k == RowKind::FloorMark).map(|(o, _)| o).collect()
    }

    #[test]
    fn a_floor_keeps_the_members_base_when_the_only_writer_is_dropped() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery(&mut m);
        assert!(m.in_recovery(), "the step back is a trigger");
        assert_eq!(m.base.as_ref().map(|b| b.hash), Some(w.cp1.content_hash()), "the member's own mark keeps cp1 as the base");
        assert!(m.floor_holds(), "eligible by rule 4 alone");
        let marks = marks_of(&m);
        assert_eq!(marks.len(), 1, "one mark of ours, stored");
        assert!(matches!(&marks[0].payload, P::FloorMark { cp } if *cp == hex::encode(w.cp1.content_hash())));
        assert!(m.is_member(&keys(MEMBER).1), "nothing vanished");
        let row = m.recovery.as_ref().and_then(|r| r.to_json()).expect("the floor_pending row");
        let back = Recovery::from_json(&row).expect("the row reads back");
        assert_eq!(back.base, Some(hex::encode(w.cp1.content_hash())));
        assert!(back.pre.is_member(&keys(MEMBER).1));
    }

    #[test]
    fn without_a_floor_the_hold_keeps_seats_and_seats_no_new_identity() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert!(m.in_recovery());
        assert!(!m.floor_holds() && !m.is_member(&keys(MEMBER).1), "precondition: a step back with no mark");
        assert_eq!(m.recovery_teardown(&keys(MEMBER).1), Teardown::Keep, "nothing tears the server down");
        let ours = w.log.iter().find(|o| matches!(&o.payload, P::MemberAdded { peer_id, .. } if *peer_id == keys(MEMBER).1)).cloned().unwrap();
        let mut parked = m.clone();
        parked.stored.push((ours, RowKind::Parked(u64::MAX)));
        assert!(parked.refused_own_admission(&keys(MEMBER).1), "precondition: our admission waits to be asked again");
        assert!(!parked.may_reask_admission(&keys(MEMBER).1), "no silent re-ask during a recovery (R34-11)");
        parked.recovery = None;
        assert!(parked.may_reask_admission(&keys(MEMBER).1), "outside a recovery the re-ask goes as before");
        assert_eq!(m.recovery_hold(None, &keys(MOD).1), Hold::Keep, "a pre-trigger member's seat is kept");
        assert_eq!(m.recovery_hold(None, &keys(STRANGER).1), Hold::Out);
        let rules = crate::node::mls_authority::GroupRules::Server { state: &m, channel: None };
        assert_eq!(rules.keeps(&keys(MOD).1, ""), crate::crypto::Verdict::Accept, "an existing leaf is never unseated");
        assert!(matches!(rules.membership(&keys(MOD).1, ""), crate::crypto::Verdict::Hold(_)), "no leaf at the trigger and an uncounted admission: no new seat");
        assert!(matches!(rules.membership(&keys(STRANGER).1, ""), crate::crypto::Verdict::Hold(_)));
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        r.leaves = Some([(String::new(), [keys(MOD).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        assert_eq!(rules_seat(&m, &keys(MOD).1), crate::crypto::Verdict::Accept, "a leaf held at the trigger may be seated again");
        assert!(matches!(rules_seat(&m, &keys(STRANGER).1), crate::crypto::Verdict::Hold(_)), "never an identity the replica held no leaf for");
    }

    /// Section 9: an answerer in recovery offers its PRE-TRIGGER base whatever the ask,
    /// never where it stepped back to; others offer their base to a floor round only.
    #[test]
    fn a_member_in_recovery_offers_its_pre_trigger_base_to_every_ask() {
        let w = world();
        let calm = member_of(&w, MOD, MOD_PHONE, false);
        assert!(authority::floor_base_offer(&calm, false).is_none(), "no recovery, no floor round: nothing offered");
        assert_eq!(authority::floor_base_offer(&calm, true).map(|o| o.content_hash()), Some(w.cp1.content_hash()));
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert_ne!(m.base.as_ref().map(|b| b.hash), Some(w.cp1.content_hash()), "precondition: stepped back");
        for round in [false, true] {
            assert_eq!(authority::floor_base_offer(&m, round).map(|o| o.content_hash()), Some(w.cp1.content_hash()), "the pre-trigger base (round {round})");
        }
    }

    fn base_of(s: &ServerState) -> Option<[u8; 32]> {
        s.base.as_ref().map(|b| b.hash)
    }

    fn named_by_marks(s: &ServerState) -> Vec<String> {
        marks_of(s).iter().filter_map(|o| if let P::FloorMark { cp } = &o.payload { Some(cp.clone()) } else { None }).collect()
    }

    /// H4: the trigger keeps judging under the previous view until the round ends, and a
    /// member back from away marks the newest base an answer carried, not its stale one.
    #[test]
    fn a_floor_mark_waits_for_the_round_and_names_the_newest_base() {
        let w = world();
        let (before, _) = owner_rosters();
        let cp1 = w.cp1.content_hash();
        let stale_log: Vec<CrdtOp> = w
            .log
            .iter()
            .filter(|o| o.content_hash() != cp1 && !matches!(&o.payload, P::MemberAdded { peer_id, .. } if *peer_id == keys(LATE).1))
            .cloned()
            .collect();
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&stale_log);
        assert_eq!(base_of(&m), Some(w.cp0.content_hash()), "precondition: the stale member stands on cp0");
        hears_of_recovery_in_round(&mut m);
        assert!(m.in_recovery() && m.floor_round_open(), "the trigger opens the round");
        assert!(marks_of(&m).is_empty(), "no mark before the round ends");
        assert_eq!(base_of(&m), Some(w.cp0.content_hash()), "judged under the previous view meanwhile");
        let _ = m.rebuild_now();
        assert_eq!(base_of(&m), Some(w.cp0.content_hash()), "a rebuild during the round keeps the previous view");
        m.end_floor_round(std::slice::from_ref(&w.cp1)).expect("the round ends");
        assert!(!m.floor_round_open());
        assert_eq!(named_by_marks(&m), vec![hex::encode(cp1)], "the newest base an answer carried");
        assert_eq!(m.recovery.as_ref().and_then(|r| r.floor_b.as_ref()).map(|b| b.content_hash()), Some(cp1), "B recorded in floor_b");
        assert_eq!(m.recovery.as_ref().and_then(|r| r.base.clone()), Some(hex::encode(w.cp0.content_hash())), "the pre-trigger base never moves");
        assert!(m.floor_holds() && base_of(&m) == Some(cp1), "our own counted mark holds the floor on B");
        let back = Recovery::from_json(&m.recovery.as_ref().and_then(|r| r.to_json()).unwrap()).unwrap();
        assert_eq!(back.floor_b.map(|b| b.content_hash()), Some(cp1), "floor_b survives a restart");
        assert!(back.round.is_none(), "a round never survives a restart");
    }

    /// 8.8 class 3: the liveness reads hold us and KEEP during a step back, SEAT places a
    /// co-member, a shell still asks but is never answered, and nothing outlives the end.
    #[test]
    fn the_liveness_reads_hold_keep_during_a_recovery_and_a_shell_only_asks() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert!(!m.is_member(&keys(MEMBER).1) && !m.is_member(&keys(MOD).1), "precondition: stepped back");
        assert!(m.held_as_member(&keys(MEMBER).1), "we still ask and announce");
        assert!(m.keeps_peer(&keys(MOD).1) && !m.keeps_peer(&keys(STRANGER).1), "KEEP is heard and served, a stranger never");
        assert!(!m.seats_peer(&keys(MOD).1), "no leaf at the trigger: not placed");
        assert!(std::ptr::eq(m.liveness_state(&keys(MEMBER).1), &*m.recovery.as_ref().unwrap().pre), "channels judged in the pre-trigger state");
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        r.leaves = Some([(String::new(), [keys(MOD).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        assert!(m.seats_peer(&keys(MOD).1), "a leaf at the trigger places it");
        let mut shell = m.clone();
        let mut r = (**shell.recovery.as_ref().unwrap()).clone();
        r.shell = Some(keys(MOD).1);
        shell.recovery = Some(Arc::new(r));
        assert!(shell.held_as_member(&keys(MEMBER).1), "a shell keeps asking for the settling");
        let mut kicked = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery(&mut kicked);
        let mut moderator = member_of(&w, MOD, MOD_PHONE, true);
        hears_of_recovery(&mut moderator);
        let kick = moderator.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None }).expect("a moderator kicks");
        kicked.ingest_remote(&[kick]);
        assert!(kicked.floor_holds() && !kicked.keeps_peer(&keys(MEMBER).1), "kicked after the trigger on the floor: never served");
        let mut done = m.clone();
        done.recovery = None;
        assert!(!done.held_as_member(&keys(MEMBER).1) && !done.keeps_peer(&keys(MOD).1), "outside a recovery the fold alone decides");
        assert!(!kicked.held_as_member(&keys(MEMBER).1), "precondition: neither the fold nor the hold keeps a member kicked after the trigger");
        let mut r = (**kicked.recovery.as_ref().unwrap()).clone();
        r.shell = Some(keys(MOD).1);
        kicked.recovery = Some(Arc::new(r));
        assert!(kicked.held_as_member(&keys(MEMBER).1), "only the shell keeps it asking");
    }

    /// A view read again from the source inside a floor round keeps the round's judgment
    /// of the owner: its dropped writers still count until the round ends.
    #[test]
    fn a_view_refresh_inside_a_floor_round_keeps_the_owners_dropped_writers_counted() {
        let w = world();
        let (before, after) = owner_rosters();
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&w.log);
        hears_of_recovery_in_round(&mut m);
        assert!(m.floor_round_open(), "precondition: the trigger opens a round");
        let source = view(&after);
        m.set_view_source(super::super::verdict::ViewSource(Arc::new(move |_: &ServerState, x: &str| source.entry(x).cloned())));
        m.refresh_view();
        assert!(m.authority.counts(&keys(OWNER).1, &keys(PHONE).1), "the round still counts the dropped phone after a refresh");
        assert!(m.close_round());
        assert!(!m.authority.counts(&keys(OWNER).1, &keys(PHONE).1), "and the new view judges once the round ends");
    }

    /// RC32-8: a pre-trigger member the server group did not seat ranks after every seated
    /// one, however high its pre-trigger role.
    #[test]
    fn an_unseated_pre_trigger_moderator_ranks_after_every_seated_member() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert!(m.in_recovery() && !m.floor_holds(), "precondition: a step back with no floor");
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        r.leaves = Some([(String::new(), [keys(MEMBER).1, keys(LATE).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        assert_ne!(m.recovery_hold(None, &keys(MOD).1), Hold::Seat, "precondition: no leaf seats the moderator");
        let ranked = crate::node::standing::rank_masters(&m, [keys(MOD).1, keys(MEMBER).1, keys(LATE).1]);
        assert_eq!(ranked.last(), Some(&keys(MOD).1), "the unseated moderator ranks last");
    }

    /// Item 4: a counted mark naming a checkpoint rules 1 to 3 make eligible is no floor
    /// mark, so it never ends a floor that lies on another line.
    #[test]
    fn a_counted_mark_naming_an_eligible_checkpoint_never_kills_the_floor() {
        let w = world();
        let (before, _) = owner_rosters();
        // The laptop, counted after the recovery, writes E on cp1 first; the phone's cp2,
        // its sibling, comes later and so ranks above it in the base order.
        let mut laptop = replica(&w.owner.server_id, OWNER, LAPTOP, true);
        laptop.authority = view(&before);
        laptop.ingest_remote(&w.log);
        laptop.author_checked(P::ServerRenamed { new_name: "laptop".into() }).unwrap();
        let e = checkpoint(&mut laptop);
        assert_eq!(laptop.base.as_ref().and_then(|b| b.parent), Some(w.cp1.content_hash()), "precondition: E is a child of cp1");
        std::thread::sleep(std::time::Duration::from_millis(3));
        let mut thief = w.owner.clone();
        thief.author_checked(P::ServerRenamed { new_name: "thief".into() }).unwrap();
        let cp2 = checkpoint(&mut thief);
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&w.log);
        m.ingest_remote(std::slice::from_ref(&cp2));
        assert_eq!(base_of(&m), Some(cp2.content_hash()), "precondition: the phone's newest checkpoint is the base");
        hears_of_recovery(&mut m);
        assert!(m.floor_holds() && base_of(&m) == Some(cp2.content_hash()), "precondition: our mark floors cp2");
        let marks_e = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(e.content_hash()) });
        m.ingest_remote(&[e.clone(), marks_e]);
        assert!(m.base_by_hash(&hex::encode(e.content_hash())).is_some() && named_by_marks(&m).len() == 2, "precondition: E and its mark are held");
        assert!(m.floor_holds(), "the eligible checkpoint's mark does not count toward the floor");
        assert_eq!(base_of(&m), Some(cp2.content_hash()), "the floor keeps cp2 above E");
    }

    /// RC32-8, R33-1: standing during a recovery with no floor reads the pre-trigger
    /// state over the server group's SEAT; a master outside it ranks after every seated one.
    #[test]
    fn standing_during_a_recovery_reads_the_pre_trigger_state() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert!(m.in_recovery() && !m.floor_holds(), "precondition: a step back with no floor");
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        r.leaves = Some([(String::new(), [keys(MOD).1, keys(MEMBER).1, keys(LATE).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        let all = [keys(STRANGER).1, keys(LATE).1, keys(MEMBER).1, keys(MOD).1];
        let ranked = crate::node::standing::rank_masters(&m, all.iter().cloned());
        assert_eq!(ranked[0], keys(MOD).1, "the pre-trigger moderator leads, as the pre-trigger state ranks it");
        assert_eq!(ranked.last(), Some(&keys(STRANGER).1), "an unseated master ranks after every seated one, whatever its id");
        let pre_order = crate::node::standing::rank_masters(&m.recovery.as_ref().unwrap().pre, [keys(LATE).1, keys(MEMBER).1]);
        assert_eq!(ranked[1..3].to_vec(), pre_order, "seated members keep their pre-trigger order");
    }

    /// RC32-2: a checkpoint the dropped writer signs after the trigger counts under the
    /// previous view, but is never B unless an answerer carried it.
    #[test]
    fn a_checkpoint_the_dropped_device_writes_after_notice_is_never_the_floor() {
        let w = world();
        let mut thief = w.owner.clone();
        thief.author_checked(P::ServerRenamed { new_name: "thief".into() }).unwrap();
        let x_t = checkpoint(&mut thief);
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery_in_round(&mut m);
        m.ingest_remote(std::slice::from_ref(&x_t));
        assert_eq!(base_of(&m), Some(x_t.content_hash()), "precondition: the previous view counts the phone during the round");
        let mut carried = m.clone();
        m.end_floor_round(&[]).expect("the round ends");
        assert_eq!(named_by_marks(&m), vec![hex::encode(w.cp1.content_hash())], "the thief's post-notice checkpoint is never B");
        assert_ne!(base_of(&m), Some(x_t.content_hash()));
        carried.end_floor_round(std::slice::from_ref(&x_t)).expect("the round ends");
        assert_eq!(named_by_marks(&carried), vec![hex::encode(x_t.content_hash())], "an answer that carried it makes it a candidate");
    }

    fn rules_seat(s: &ServerState, master: &str) -> crate::crypto::Verdict {
        crate::node::mls_authority::GroupRules::Server { state: s, channel: None }.membership(master, "")
    }

    #[test]
    fn a_floor_mark_from_a_non_member_of_its_checkpoint_or_without_its_pin_is_not_stored() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let stranger = replica(&w.owner.server_id, STRANGER, STRANGER, true).create_op(P::FloorMark { cp: hex::encode(w.cp1.content_hash()) });
        let unpinned = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode([7u8; 32]) });
        let not_in_it = replica(&w.owner.server_id, LATE, LATE_PHONE, true).create_op(P::FloorMark { cp: hex::encode(w.cp0.content_hash()) });
        let by_owner = replica(&w.owner.server_id, OWNER, LAPTOP, true).create_op(P::FloorMark { cp: hex::encode(w.cp1.content_hash()) });
        m.ingest_remote(&[stranger, unpinned, not_in_it, by_owner]);
        assert!(marks_of(&m).is_empty(), "neither mark is stored");
        assert!(!m.floor_holds());
    }

    #[test]
    fn a_counted_members_mark_holds_the_floor_and_a_removed_sibling_cannot_displace_it() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let honest = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(w.cp1.content_hash()) });
        let older = replica(&w.owner.server_id, MOD, MEMBER_OLD, true).create_op(P::FloorMark { cp: hex::encode(w.cp0.content_hash()) });
        m.ingest_remote(std::slice::from_ref(&older));
        assert!(!m.floor_holds(), "an uncounted mark alone makes no floor");
        m.ingest_remote(&[older, honest]);
        assert!(m.floor_holds(), "MOD's counted mark makes the floor");
        assert_eq!(m.base.as_ref().map(|b| b.hash), Some(w.cp1.content_hash()), "the counted mark decides, never the uncounted older one");
    }

    #[test]
    fn a_counted_checkpoint_on_the_floor_ends_the_recovery_and_drops_the_marks() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery(&mut m);
        assert!(m.floor_holds());
        let mut laptop = member_of(&w, OWNER, LAPTOP, true);
        hears_of_recovery(&mut laptop);
        laptop.ingest_remote(&marks_of(&m).into_iter().cloned().collect::<Vec<_>>());
        assert!(laptop.floor_holds(), "precondition: the owner's new device folds on the floor");
        assert!(!laptop.in_recovery(), "an owner device is never in recovery: it settles");
        let next = checkpoint(&mut laptop);
        m.ingest_remote(std::slice::from_ref(&next));
        assert_eq!(m.base.as_ref().map(|b| b.hash), Some(next.content_hash()));
        assert!(!m.in_recovery(), "a base the view counts ends the recovery");
        assert!(marks_of(&m).is_empty() && !m.floor_holds(), "every mark drops once a counted checkpoint descends from it");
    }

    #[test]
    fn a_kick_during_a_recovery_leaves_a_shell_unless_the_owner_or_we_did_it() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery(&mut m);
        let mut moderator = member_of(&w, MOD, MOD_PHONE, true);
        hears_of_recovery(&mut moderator);
        let kick = moderator.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None }).expect("a moderator of the floor's state kicks");
        let mut shell = m.clone();
        shell.ingest_remote(&[kick]);
        assert!(!shell.is_member(&keys(MEMBER).1), "precondition: the kick folds");
        assert_eq!(shell.recovery_hold(None, &keys(MEMBER).1), Hold::Out, "a kick first held after the trigger takes us out");
        assert_eq!(shell.recovery_teardown(&keys(MEMBER).1), Teardown::Shell(keys(MOD).1));
        let (_, after) = owner_rosters();
        let mut laptop = replica(&w.owner.server_id, OWNER, LAPTOP, true);
        laptop.authority = view(&after);
        laptop.ingest_remote(&w.log);
        laptop.ingest_remote(&marks_of(&m).into_iter().cloned().collect::<Vec<_>>());
        let by_owner = laptop.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None }).expect("the owner's counted device kicks");
        let mut gone = m.clone();
        gone.ingest_remote(&[by_owner]);
        assert_eq!(gone.recovery_teardown(&keys(MEMBER).1), Teardown::Go, "the owner's counted device tears down as today");
        let leave = m.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None }).expect("we may leave");
        let _ = leave;
        assert_eq!(m.recovery_teardown(&keys(MEMBER).1), Teardown::Go, "our own leave tears down as today");
    }

    #[test]
    fn a_mark_flood_never_pushes_out_a_members_counted_mark() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let mut ground = replica(&w.owner.server_id, MOD, MEMBER_OLD, true);
        let flood: Vec<CrdtOp> = (0..6).map(|_| ground.create_op(P::FloorMark { cp: hex::encode(w.cp0.content_hash()) })).collect();
        let honest = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(w.cp1.content_hash()) });
        let mut all = flood;
        all.push(honest);
        m.ingest_remote(&all);
        assert!(m.floor_holds(), "the counted mark ranks first among the author's four");
        assert_eq!(m.base.as_ref().map(|b| b.hash), Some(w.cp1.content_hash()));
        assert!(marks_of(&m).len() <= super::super::fold::MAX_FLOOR_MARKS_PER_AUTHOR, "at most four per author");
    }

    #[test]
    fn a_puppet_mark_on_a_fork_falls_back_to_the_step_back() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let honest = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(w.cp1.content_hash()) });
        m.ingest_remote(&[w.fork.clone(), honest]);
        assert!(m.floor_holds(), "precondition: one counted mark makes the floor");
        let puppet = replica(&w.owner.server_id, LATE, LATE_PHONE, true).create_op(P::FloorMark { cp: hex::encode(w.fork.content_hash()) });
        m.ingest_remote(&[puppet]);
        assert!(!m.floor_holds(), "two counted marks off one line make no floor");
        assert_ne!(m.base.as_ref().map(|b| b.hash), Some(w.fork.content_hash()), "the puppet's checkpoint is never adopted");
        assert!(m.in_recovery() && m.recovery_hold(None, &keys(MOD).1) >= Hold::Keep, "the step back runs under the hold");
    }

    /// 8.8 class 3 (voice): through a step back a held co-member keeps its voice seat
    /// (KEEP) in a channel only the pre-trigger state has, and only SEAT may join anew.
    #[test]
    fn a_held_members_voice_seat_stays_and_only_seat_joins() {
        use crate::node::voice_handler::{unqualified_seats, voice_join_refusal};
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        assert!(!m.is_member(&keys(MOD).1) && !m.floor_holds(), "precondition: stepped back with no floor");
        let mut owner = w.owner.clone();
        owner.author_checked(P::ChannelAdded { channel_id: "vc".into(), name: "Voice".into(), category: None, channel_type: "voice".into() }).unwrap();
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        let mut pre = (*r.pre).clone();
        pre.channels.insert("vc".into(), owner.channels["vc"].clone());
        r.pre = Arc::new(pre);
        m.recovery = Some(Arc::new(r));
        let states: std::collections::HashMap<String, ServerState> = [(m.server_id.clone(), m.clone())].into_iter().collect();
        let seats: std::collections::HashMap<String, std::collections::HashSet<String>> =
            [(format!("{}:vc", m.server_id), [keys(MOD).1, keys(STRANGER).1].into_iter().collect())].into_iter().collect();
        let gone: Vec<String> = unqualified_seats(&states, &seats, &keys(MEMBER).1, &keys(MEMBER_PHONE).1).into_iter().map(|g| g.2).collect();
        assert_eq!(gone, vec![keys(STRANGER).1], "KEEP's seat stays, a stranger's goes");
        assert!(voice_join_refusal(Some(&m), &keys(MOD).1, "vc").is_some(), "no leaf at the trigger: no new seat");
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        r.leaves = Some([(String::new(), [keys(MOD).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        assert_eq!(voice_join_refusal(Some(&m), &keys(MOD).1, "vc"), None, "SEAT joins, judged in the pre-trigger state");
        m.recovery = None;
        assert!(voice_join_refusal(Some(&m), &keys(MOD).1, "vc").is_some(), "outside a recovery the fold alone decides");
    }

    /// A hold keeps people seated and lends nobody power (#109): a moderator the fold no
    /// longer counts moves no one, however the state from before the trigger would judge.
    #[test]
    fn vmove_a_recovery_hold_lends_no_power() {
        use crate::node::voice_move::offer_refusal;
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let mut owner = w.owner.clone();
        for c in ["vc", "vc2"] {
            owner.author_checked(P::ChannelAdded { channel_id: c.into(), name: c.into(), category: None, channel_type: "voice".into() }).unwrap();
        }
        let mut r = (**m.recovery.as_ref().unwrap()).clone();
        let mut pre = (*r.pre).clone();
        for c in ["vc", "vc2"] {
            pre.channels.insert(c.into(), owner.channels[c].clone());
        }
        r.pre = Arc::new(pre);
        r.leaves = Some([(String::new(), [keys(MOD).1, keys(MEMBER).1].into_iter().collect())].into_iter().collect());
        m.recovery = Some(Arc::new(r));
        let (moderator, member) = (keys(MOD).1, keys(MEMBER).1);
        let held = m.judged_for(&moderator, Hold::Seat).expect("precondition: the hold seats the moderator");
        assert_eq!(offer_refusal(held, &moderator, &member, "vc", "vc2"), None, "precondition: before the trigger it could");
        assert!(!m.is_member(&moderator), "precondition: the fold does not count it");
        assert_eq!(offer_refusal(&m, &moderator, &member, "vc", "vc2"), Some("may not move this member"));
    }

    /// The order marks arrive in never decides the floor: a member whose own lowest mark
    /// names a fork, then a co-member's honest mark naming cp1, holds no floor.
    #[test]
    fn a_later_honest_mark_off_the_line_still_ends_a_floor_on_a_fork() {
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery(&mut m);
        assert!(m.floor_holds(), "precondition: our own mark makes the floor on cp1");
        let (fork_c, cp1_c) = (m.content_of(&w.fork), m.content_of(&w.cp1));
        let ours = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true).create_op(P::FloorMark { cp: hex::encode(fork_c) });
        m.ingest_remote(&[w.fork.clone(), ours]);
        if fork_c < cp1_c {
            assert_eq!(m.base.as_ref().map(|b| b.hash), Some(w.fork.content_hash()), "precondition: our lowest mark names the fork");
        }
        let honest = replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(cp1_c) });
        m.ingest_remote(&[honest]);
        assert_eq!(marks_of(&m).iter().filter(|o| o.author == keys(MOD).1).count(), 1, "the co-member's mark is stored");
        assert_eq!(m.floor_holds(), fork_c > cp1_c, "two chosen marks off one line make no floor");
    }

    /// R34-2: the settler hands its door to every member the settled state counts that
    /// the pre-settling base and fold did not both count, never to itself.
    #[test]
    fn settled_newcomers_are_the_members_the_step_back_lost() {
        use crate::node::floor::{counted_members, settled_newcomers};
        let w = world();
        let mut m = member_of(&w, MOD, MOD_PHONE, false);
        let before = counted_members(&m);
        assert!(before.contains(&keys(MEMBER).1), "precondition: cp1 and the fold count the member");
        assert!(settled_newcomers(&before, &w.owner, &keys(OWNER).1).is_empty(), "nobody the pre-settling state counted");
        hears_of_recovery(&mut m);
        let stepped = counted_members(&m);
        assert!(!stepped.contains(&keys(MEMBER).1), "precondition: the step back lost the member");
        let back = settled_newcomers(&stepped, &w.owner, &keys(OWNER).1);
        assert!(back.contains(&keys(MEMBER).1) && back.contains(&keys(LATE).1), "the members the step back lost");
        assert!(!settled_newcomers(&stepped, &w.owner, &keys(MEMBER).1).contains(&keys(MEMBER).1), "never ourselves");
        let mut on_cp0 = w.owner.clone();
        on_cp0.base = w.owner.base_by_hash(&hex::encode(w.cp0.content_hash())).map(Box::new);
        assert!(on_cp0.base.is_some() && on_cp0.is_member(&keys(LATE).1), "precondition: LATE in the fold, admitted after cp0");
        assert!(!counted_members(&on_cp0).contains(&keys(LATE).1), "a member the fold alone counts is not counted");
    }
    /// REVIEW (part A): the author cap (`MAX_FLOOR_AUTHORS`) ranks authors by the
    /// generation their mark names, before the one-line test. Free identities the thief
    /// seats in fabricated low-generation checkpoints fill every slot, the honest member's
    /// mark falls out, and the fabricated line becomes the floor (8.8 "never its own
    /// version"). The second, larger checkpoint only fills author slots (the test-build pin
    /// budget is 64 KiB; production's 64 MiB keeps one checkpoint naming all 512).
    #[test]
    fn review_a_puppet_flood_on_a_fabricated_low_checkpoint_never_becomes_the_floor() {
        use super::super::testkeys::keys_n;
        let w = world();
        let sid = w.owner.server_id.clone();
        let (before, _) = owner_rosters();
        // An honest server past generation 1: the owner's phone writes cp2 on cp1.
        let mut owner = w.owner.clone();
        owner.author_checked(P::ServerRenamed { new_name: "two".into() }).unwrap();
        let cp2 = checkpoint(&mut owner);
        let mut m = replica(&sid, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&w.log);
        m.ingest_remote(&owner.op_log.iter().chain(owner.stored.iter().map(|(o, _)| o)).cloned().collect::<Vec<_>>());
        assert_eq!(base_of(&m).map(|_| m.base.as_ref().unwrap().generation), Some(2), "precondition: the member stands on cp2");
        hears_of_recovery(&mut m);
        assert!(m.floor_holds() && base_of(&m) == Some(cp2.content_hash()), "precondition: the honest floor is cp2");

        // The thief holds the owner master key and the dropped phone: a fabricated line
        // F0 (generation 0, a few puppets) <- F1 (generation 1, the rest).
        let founding = w.log.iter().find(|o| matches!(o.payload, P::ServerCreated { .. })).cloned().unwrap();
        let mut fab = replica(&sid, OWNER, PHONE, true);
        fab.ingest_remote(std::slice::from_ref(&founding));
        let n = super::super::fold::MAX_FLOOR_AUTHORS as u32;
        let small = 8u32;
        let seat = |fab: &mut ServerState, i: u32| {
            let ask = super::super::operations::JoinAsk::sign(&sid, 1, &keys_n(i).0);
            fab.author_checked(P::MemberAdded { peer_id: keys_n(i).1, display_name: "p".into(), follow: None, ask: Some(ask) })
                .expect("the thief seats a puppet");
        };
        for i in 0..small {
            seat(&mut fab, i);
        }
        let f0 = checkpoint(&mut fab);
        for i in small..n {
            seat(&mut fab, i);
        }
        let f1 = checkpoint(&mut fab);
        assert_eq!(fab.base.as_ref().map(|b| b.generation), Some(1), "precondition: F1 is a child of F0");

        let (_, after) = owner_rosters();
        let mut v = (*view(&after)).clone();
        let mut ops = vec![f0.clone(), f1.clone()];
        for i in 0..n {
            let (pkp, pid, ppk) = keys_n(i);
            let (dkp, did, _) = keys_n(100_000 + i);
            let r = Roster::genesis(&pkp, &keys_n(200_000 + i).0, &dkp, 1_000);
            v.insert(pid.clone(), authority::judge(&pid, &KeyRule::FirstHeld, &[&r]));
            let mut p = ServerState::skeleton(sid.clone());
            p.set_hlc(super::super::hlc::Hlc::for_device(pid, &did));
            p.set_signer(pkp, ppk);
            p.set_device_signer(dkp);
            let named = if i < small { &f0 } else { &f1 };
            ops.push(p.create_op(P::FloorMark { cp: hex::encode(named.content_hash()) }));
        }
        m.authority = Arc::new(v);
        m.ingest_remote(&ops);
        let honest_kept = marks_of(&m).iter().any(|o| o.author == keys(MEMBER).1);
        let base_is_f0 = base_of(&m) == Some(f0.content_hash());
        assert!(
            honest_kept && !base_is_f0,
            "honest mark kept: {honest_kept}; the thief's fabricated F0 is the floor-held base: {base_is_f0} (floor holds: {})",
            m.floor_holds()
        );
    }

    /// Puppet `i` of a flood: master `keys_n(i)`, device `keys_n(100_000 + i)`.
    fn puppet(i: u32) -> (crate::identity::native_identity::NativeKeypair, String) {
        use super::super::testkeys::keys_n;
        (keys_n(i).0, keys_n(i).1)
    }

    /// Seat puppet `i` in `s` (a replica holding the owner key).
    fn seat_puppet(s: &mut ServerState, i: u32) {
        let ask = super::super::operations::JoinAsk::sign(&s.server_id.clone(), 1, &puppet(i).0);
        s.author_checked(P::MemberAdded { peer_id: puppet(i).1, display_name: "p".into(), follow: None, ask: Some(ask) })
            .expect("the thief seats a puppet");
    }

    /// `count` puppet indexes whose master ids sort below every id of `below`: with
    /// nothing else to rank them, they would win every author slot.
    fn puppets_below(below: &[String], count: usize) -> Vec<u32> {
        (0u32..).filter(|i| below.iter().all(|b| puppet(*i).1 < *b)).take(count).collect()
    }

    /// Puppet `i`'s view entry (counting its device) and its mark naming `cp`, signed by
    /// its counted device or, with `counted` false, by a device its roster lacks.
    fn puppet_mark(sid: &str, i: u32, cp: &CrdtOp, counted: bool, v: &mut AuthorityView) -> CrdtOp {
        use super::super::testkeys::keys_n;
        let (pkp, pid, ppk) = keys_n(i);
        let (dkp, did, _) = keys_n(100_000 + i);
        let r = Roster::genesis(&pkp, &keys_n(200_000 + i).0, &dkp, 1_000);
        v.insert(pid.clone(), authority::judge(&pid, &KeyRule::FirstHeld, &[&r]));
        let mut p = ServerState::skeleton(sid.to_string());
        let signer = if counted { dkp } else { keys_n(300_000 + i).0 };
        let device = if counted { did } else { keys_n(300_000 + i).1 };
        p.set_hlc(super::super::hlc::Hlc::for_device(pid, &device));
        p.set_signer(pkp, ppk);
        p.set_device_signer(signer);
        p.create_op(P::FloorMark { cp: hex::encode(cp.content_hash()) })
    }

    /// The honest server past generation 1 (the phone's cp2 on cp1, `seated` puppets
    /// admitted before notice), and MEMBER's replica holding it, in recovery with its
    /// own mark on cp2.
    fn member_on_cp2(seated: &[u32]) -> (World, ServerState, CrdtOp, ServerState) {
        let w = world();
        let (before, _) = owner_rosters();
        let mut owner = w.owner.clone();
        for i in seated {
            seat_puppet(&mut owner, *i);
        }
        owner.author_checked(P::ServerRenamed { new_name: "two".into() }).unwrap();
        let cp2 = checkpoint(&mut owner);
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&owner.op_log.iter().chain(owner.stored.iter().map(|(o, _)| o)).cloned().collect::<Vec<_>>());
        hears_of_recovery(&mut m);
        assert!(m.floor_holds() && base_of(&m) == Some(cp2.content_hash()), "precondition: the honest floor is cp2");
        (w, owner, cp2, m)
    }

    /// The thief's fabricated generation 0 (off every honest line), seating `seated`.
    fn fabricated_root(w: &World, seated: &[u32]) -> (ServerState, CrdtOp) {
        let founding = w.log.iter().find(|o| matches!(o.payload, P::ServerCreated { .. })).cloned().unwrap();
        let mut fab = replica(&w.owner.server_id, OWNER, PHONE, true);
        fab.ingest_remote(std::slice::from_ref(&founding));
        for i in seated {
            seat_puppet(&mut fab, *i);
        }
        let f0 = checkpoint(&mut fab);
        (fab, f0)
    }

    /// 8.8 item 3: the author bound keeps a witness of the evidence first. Puppets the
    /// thief seated BEFORE notice are members this replica knows; named in a fabricated
    /// checkpoint, their counted marks outnumber the slots and their ids sort first, yet
    /// the one honest mark that ends that floor stays, so a rebuild from what is kept
    /// decides as the full set did.
    #[test]
    fn known_puppets_never_push_out_the_honest_mark_that_ends_a_fabricated_floor() {
        let n = super::super::fold::MAX_FLOOR_AUTHORS + 8;
        let puppets = puppets_below(&[keys(MEMBER).1], n);
        let (w, _, _cp2, mut m) = member_on_cp2(&puppets);
        assert!(m.floor_author_known(&puppet(puppets[0]).1), "precondition: the puppets are members this replica knows");
        let (_, f0) = fabricated_root(&w, &puppets);
        let (_, after) = owner_rosters();
        let mut v = (*view(&after)).clone();
        let mut ops = vec![f0.clone()];
        ops.extend(puppets.iter().map(|i| puppet_mark(&w.owner.server_id, *i, &f0, true, &mut v)));
        m.authority = Arc::new(v);
        m.ingest_remote(&ops);
        let judged = |m: &ServerState| (marks_of(m).iter().any(|o| o.author == keys(MEMBER).1), base_of(m) == Some(f0.content_hash()));
        assert_eq!(judged(&m), (true, false), "(honest mark kept, the fabricated F0 is the base)");
        assert!(marks_of(&m).iter().map(|o| &o.author).collect::<std::collections::HashSet<_>>().len() <= super::super::fold::MAX_FLOOR_AUTHORS);
        let _ = m.rebuild_now();
        assert_eq!(judged(&m), (true, false), "a rebuild from the kept marks decides the same");
    }

    /// 8.8 item 3: past the evidence, the authors this replica knows rank before free
    /// identities, never by the generation a mark names: unknown puppets marking a
    /// descendant of the floor never push out an honest co-member's mark (the next one to
    /// hold the floor should the first lose its count).
    #[test]
    fn free_identities_never_push_out_a_known_members_mark() {
        let (w, owner, cp2, mut m) = member_on_cp2(&[]);
        let n = super::super::fold::MAX_FLOOR_AUTHORS + 8;
        let puppets = puppets_below(&[keys(MEMBER).1, keys(MOD).1], n);
        // The thief's child of cp2 names the puppets: on the floor's line.
        let mut thief = owner;
        for i in &puppets {
            seat_puppet(&mut thief, *i);
        }
        let f3 = checkpoint(&mut thief);
        let (_, after) = owner_rosters();
        let mut v = (*view(&after)).clone();
        let mut ops = vec![f3.clone(), replica(&w.owner.server_id, MOD, MOD_PHONE, true).create_op(P::FloorMark { cp: hex::encode(cp2.content_hash()) })];
        ops.extend(puppets.iter().map(|i| puppet_mark(&w.owner.server_id, *i, &f3, true, &mut v)));
        m.authority = Arc::new(v);
        m.ingest_remote(&ops);
        let honest: Vec<&String> = marks_of(&m).iter().map(|o| &o.author).filter(|a| **a == keys(MEMBER).1 || **a == keys(MOD).1).collect();
        assert_eq!(honest.len(), 2, "both honest members' marks stay");
        assert!(m.floor_holds() && base_of(&m) == Some(cp2.content_hash()), "the floor stays cp2");
    }

    /// 8.8 item 7: the checkpoint bound keeps the evidence first. The thief fills it with
    /// low-generation siblings named by uncounted marks; the honest checkpoint and the
    /// fabricated root the counted puppets name stay, so the honest mark keeps ending the
    /// fabricated floor after a rebuild.
    #[test]
    fn low_generation_siblings_never_evict_the_honest_checkpoint_that_ends_a_fabricated_floor() {
        let (w, _, _cp2, mut m) = member_on_cp2(&[]);
        let n = super::super::fold::MAX_FLOOR_CPS as u32 + 2;
        let puppets: Vec<u32> = (0..n).collect();
        let (fab, f0) = fabricated_root(&w, &puppets);
        // Siblings on F0: generation 1, off one line with each other, below cp2.
        let siblings: Vec<CrdtOp> = (0..n)
            .map(|i| {
                let mut s = fab.clone();
                s.author_checked(P::ServerRenamed { new_name: format!("g{i}") }).unwrap();
                checkpoint(&mut s)
            })
            .collect();
        let (_, after) = owner_rosters();
        let mut v = (*view(&after)).clone();
        let mut ops = vec![f0.clone()];
        ops.extend(siblings.iter().cloned());
        for (i, g) in puppets.iter().zip(&siblings) {
            ops.push(puppet_mark(&w.owner.server_id, *i, &f0, true, &mut v));
            ops.push(puppet_mark(&w.owner.server_id, *i, g, false, &mut v));
        }
        m.authority = Arc::new(v);
        m.ingest_remote(&ops);
        let judged = |m: &ServerState| (marks_of(m).iter().any(|o| o.author == keys(MEMBER).1), base_of(m) == Some(f0.content_hash()));
        assert_eq!(judged(&m), (true, false), "(honest mark kept, the fabricated F0 is the base)");
        let _ = m.rebuild_now();
        assert_eq!(judged(&m), (true, false), "a rebuild from the kept marks and pins decides the same");
    }

    /// A rename the owner's phone signs at `cp`'s clock (its lane, so the proof verifies),
    /// the first of a few for which `pick` holds. Wide enough that a `cp` whose content id
    /// sorts near the top still finds one (64 tries failed about one run in 65).
    fn variant_at(cp: &CrdtOp, pick: impl Fn(&CrdtOp) -> bool) -> CrdtOp {
        // The content id leaves out the signatures: search unsigned, sign the one found.
        // A wide search, since a miss has chance 1/(N+1) for an id that moves per run.
        let mut v = (0..1u32 << 20)
            .map(|i| {
                let mut v = cp.clone();
                v.payload = P::ServerRenamed { new_name: format!("v{i}") };
                v
            })
            .find(|v| pick(v))
            .expect("a variant");
        v.sign(&keys(OWNER).0, &keys(OWNER).2);
        v.sign_device(&keys(PHONE).0);
        v
    }

    /// HOL-SEC-225: B is the answered checkpoint itself, found by its own content id, even
    /// where this replica holds a variant at its key.
    #[test]
    fn a_floor_pick_matches_an_answered_checkpoint_by_its_own_content() {
        let w = world();
        let (before, _) = owner_rosters();
        let cp1 = w.cp1.content_hash();
        let variant = variant_at(&w.cp1, |v| v.content_hash() > cp1);
        assert_eq!(variant.proven_device(), Some(keys(PHONE).1.as_str()), "precondition: the phone's proof verifies");
        let stale_log: Vec<CrdtOp> = w
            .log
            .iter()
            .filter(|o| o.content_hash() != cp1 && !matches!(&o.payload, P::MemberAdded { peer_id, .. } if *peer_id == keys(LATE).1))
            .cloned()
            .chain(std::iter::once(variant.clone()))
            .collect();
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&stale_log);
        assert_eq!(base_of(&m), Some(w.cp0.content_hash()), "precondition: the stale member stands on cp0");
        assert_eq!(m.content_of(&w.cp1), variant.content_hash(), "precondition: the variant is held at cp1's key");
        hears_of_recovery_in_round(&mut m);
        assert!(m.floor_round_open(), "precondition: the trigger opens the round");
        m.end_floor_round(std::slice::from_ref(&w.cp1)).expect("the round ends");
        assert_eq!(named_by_marks(&m), vec![hex::encode(cp1)], "the mark names the answered cp1, not the step back nor the variant");
        assert_eq!(m.recovery.as_ref().and_then(|r| r.floor_b.as_ref()).map(|b| b.content_hash()), Some(cp1), "B recorded in floor_b");
    }

    /// HOL-SEC-225: a mark made after a restart names the recorded pre-trigger base by its
    /// own content id, never a variant now held at its key.
    #[test]
    fn a_floor_mark_after_restart_names_the_recorded_base_by_its_own_content() {
        let w = world();
        let cp1 = w.cp1.content_hash();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut m);
        let recorded = m.recovery.as_ref().and_then(|r| r.base_op.as_ref()).map(|b| b.content_hash());
        assert!(marks_of(&m).is_empty() && recorded == Some(cp1), "precondition: unsigned, cp1 recorded, no mark");
        let at = |m: &ServerState| {
            let is = |o: &CrdtOp| o.content_hash() == cp1;
            (m.op_log.iter().any(is), m.stored.iter().any(|(o, _)| is(o)), m.held.iter().any(|(o, _)| is(o)))
        };
        assert_eq!(at(&m), (false, false, true), "precondition: the step back holds cp1 in RAM only");
        // A restart keeps the stored rows and the recovery row, never what was held in RAM.
        let rows: Vec<(CrdtOp, Option<u64>)> = m
            .op_log
            .iter()
            .map(|o| (o.clone(), None))
            .chain(m.stored.iter().map(|(o, k)| (o.clone(), if let RowKind::Parked(u) = k { Some(*u) } else { None })))
            .collect();
        let mut back = m.clone();
        back.restore_op_log(rows);
        assert_eq!(at(&back), (false, false, false), "precondition: the restart lost cp1");
        let variant = variant_at(&w.cp1, |v| v.content_hash() > cp1);
        back.ingest_remote(std::slice::from_ref(&variant));
        assert_eq!(back.content_of(&w.cp1), variant.content_hash(), "precondition: the variant is held at cp1's key");
        let (kp, _, pk) = keys(MEMBER);
        back.set_signer(kp, pk);
        back.set_device_signer(keys(MEMBER_PHONE).0);
        back.mark_after_restart().expect("the mark goes out");
        assert_eq!(named_by_marks(&back), vec![hex::encode(cp1)], "the recorded base, by its own content id");
    }

    // Part A (HOL-SEC-230, -231): the hold without a base.

    pub(crate) const MOD_LAPTOP: u8 = 16;

    /// The owner's phone founds and admits MEMBER, MOD (a moderator) and LATE, and MOD's
    /// phone bans STRANGER after admitting it: no checkpoint anywhere.
    pub(crate) fn baseless_world() -> (ServerState, Vec<CrdtOp>) {
        let (before, _) = owner_rosters();
        let (master, m_id, pk) = keys(OWNER);
        let (phone, phone_id, _) = keys(PHONE);
        let r_pub = before.r_pub.clone();
        let (mut owner, _) = ServerState::found_on("s0".into(), m_id, Founder { device_peer_id: &phone_id, device: Some(&phone), r_pub: Some(&r_pub) }, master, pk);
        owner.authority = view(&before);
        admit(&mut owner, MEMBER);
        admit(&mut owner, MOD);
        owner.author_checked(P::RoleChanged { peer_id: keys(MOD).1, role: MemberRole::Moderator, priority: 0 }).unwrap();
        admit(&mut owner, LATE);
        admit(&mut owner, STRANGER);
        let mut moderator = replica(&owner.server_id, MOD, MOD_PHONE, true);
        moderator.authority = view(&before);
        moderator.ingest_remote(&owner.op_log);
        moderator.author_checked(P::MemberBanned { peer_id: keys(STRANGER).1, seen: None }).expect("the moderator bans");
        owner.ingest_remote(&moderator.op_log);
        assert!(owner.is_banned(&keys(STRANGER).1) && owner.base.is_none(), "precondition: the ban folds, no checkpoint");
        let log = owner.op_log.iter().chain(owner.stored.iter().map(|(o, _)| o)).cloned().collect();
        (owner, log)
    }

    pub(crate) fn baseless_replica(log: &[CrdtOp], tag: u8, device: u8, signs: bool) -> ServerState {
        let (before, _) = owner_rosters();
        let sid = log.iter().find_map(|o| matches!(o.payload, P::ServerCreated { .. }).then(|| o.server_id.clone())).expect("the founding op");
        let mut s = replica(&sid, tag, device, signs);
        s.authority = view(&before);
        s.ingest_remote(log);
        s
    }

    /// The view after the owner's phrase dropped its phone, and with `mod_dropped` the
    /// moderator's phrase dropping MOD_PHONE for MOD_LAPTOP too.
    pub(crate) fn view_after(mod_dropped: bool) -> Arc<AuthorityView> {
        let (_, after) = owner_rosters();
        let mut v = (*view(&after)).clone();
        if mod_dropped {
            let mut r = Roster::genesis(&keys(MOD).0, &keys(MOD_RECOVERY).0, &keys(MOD_PHONE).0, 1_000);
            r.add_vouch(sign_vouch(&keys(MOD_PHONE).0, &keys(MOD).1, &r.base(), &keys(MOD_LAPTOP).1));
            r.add_consent(sign_consent(&keys(MOD_LAPTOP).0, &keys(MOD).1));
            let rec = sign_recovery(&keys(MOD).0, &keys(MOD_RECOVERY).0, 2_000, std::slice::from_ref(&keys(MOD_LAPTOP).1), false);
            r.add_phrase_statement(&r_pub_of(&keys(MOD_RECOVERY).0), Some(rec), None).expect("the phrase drops the moderator's phone");
            v.insert(keys(MOD).1, authority::judge(&keys(MOD).1, &KeyRule::FirstHeld, &[&r]));
        }
        Arc::new(v)
    }

    /// REVIEW286: a member another member's lost device admitted (a part A hold of a
    /// non-owner identity) can still author its own signed leave, which every replica
    /// whose hold keeps it accepts; keeping it instead leaves it with no ask and no notice
    /// that could ever resolve it.
    #[test]
    fn review286_a_part_a_member_admitted_by_a_members_lost_device_leaves_at_once() {
        let (before, _) = owner_rosters();
        let (master, m_id, pk) = keys(OWNER);
        let (phone, phone_id, _) = keys(PHONE);
        let r_pub = before.r_pub.clone();
        let (mut owner, _) = ServerState::found_on("s9".into(), m_id, Founder { device_peer_id: &phone_id, device: Some(&phone), r_pub: Some(&r_pub) }, master, pk);
        owner.authority = view(&before);
        admit(&mut owner, MOD);
        owner.author_checked(P::RoleChanged { peer_id: keys(MOD).1, role: MemberRole::Moderator, priority: 0 }).unwrap();
        let mut moderator = replica(&owner.server_id, MOD, MOD_PHONE, true);
        moderator.authority = view(&before);
        moderator.ingest_remote(&owner.op_log);
        admit(&mut moderator, MEMBER);
        owner.ingest_remote(&moderator.op_log);
        let log: Vec<CrdtOp> = owner.op_log.iter().chain(owner.stored.iter().map(|(o, _)| o)).cloned().collect();
        let us = keys(MEMBER).1;
        let mut k = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(k.is_member(&us), "precondition: the moderator's phone admitted K");
        // Only the moderator's phrase drops its phone.
        let mut v = (*view(&before)).clone();
        let mut r = Roster::genesis(&keys(MOD).0, &keys(MOD_RECOVERY).0, &keys(MOD_PHONE).0, 1_000);
        r.add_vouch(sign_vouch(&keys(MOD_PHONE).0, &keys(MOD).1, &r.base(), &keys(MOD_LAPTOP).1));
        r.add_consent(sign_consent(&keys(MOD_LAPTOP).0, &keys(MOD).1));
        let rec = sign_recovery(&keys(MOD).0, &keys(MOD_RECOVERY).0, 2_000, std::slice::from_ref(&keys(MOD_LAPTOP).1), false);
        r.add_phrase_statement(&r_pub_of(&keys(MOD_RECOVERY).0), Some(rec), None).expect("the phrase drops the moderator's phone");
        v.insert(keys(MOD).1, authority::judge(&keys(MOD).1, &KeyRule::FirstHeld, &[&r]));
        k.authority = Arc::new(v);
        let _ = k.rebuild_now();
        assert!(k.in_recovery() && k.is_member(&us), "precondition: a part A hold keeps K: {:?}", k.recovery.as_ref().map(|r| r.dropped.clone()));
        let sid = k.server_id.clone();
        assert!(crate::node::settled_out::ask_for(&k, &sid, &us, &|_| true).is_none(), "fact: no owner-written admission, so K never asks");
        assert!(!crate::node::settled_out::keeps_leave(Some(&k), &us), "a member its fold seats should send its signed leave, not keep it");
        // Review R5: an opener that is not the owner's fails closed; no owner settling
        // speaks for it.
        assert_eq!(crate::node::settled_out::hold_openers(&k), None, "a hold another identity's device opened names no owner opener");
    }

    #[test]
    fn a_server_without_a_base_holds_its_members_when_the_owner_device_is_dropped() {
        let (mut owner, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let r = m.recovery.clone().expect("HOL-SEC-230: the drop of the founding device opens a hold");
        assert!(r.keeps_fold() && r.base.is_none() && r.dropped == vec![(keys(OWNER).1, keys(PHONE).1)], "a part A hold: {:?}", r.dropped);
        for who in [MEMBER, MOD, LATE] {
            assert!(m.is_member(&keys(who).1), "the fold keeps {who}");
        }
        assert_eq!(m.get_role(&keys(MOD).1), MemberRole::Moderator, "and the phone's role grant");
        assert!(!m.floor_holds(), "no floor: nothing to name");
        let back = Recovery::from_json(&r.to_json().unwrap()).expect("the row parses");
        assert_eq!((back.dropped, back.kept), (r.dropped.clone(), r.kept.clone()), "the row keeps what it holds");
        // The phone after the notice: nothing it writes counts.
        let late = owner.author_checked(P::ServerRenamed { new_name: "thief".into() }).unwrap();
        m.ingest_remote(std::slice::from_ref(&late));
        assert_ne!(m.name.read(), "thief", "an op the hold never recorded stays refused");
        assert!(m.in_recovery(), "still held");
    }

    #[test]
    fn a_baseless_hold_never_forms_for_us_a_non_member_a_missing_roster_or_a_counted_device() {
        let (_, log) = baseless_world();
        // Our own identity: our settling decides.
        let mut ours = baseless_replica(&log, OWNER, LAPTOP, true);
        ours.authority = view_after(false);
        let _ = ours.rebuild_now();
        assert!(!ours.in_recovery(), "our own recovery opens no hold here");
        // A view with no roster for the owner (Missing) decides nothing.
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let mut missing = (*view_after(false)).clone();
        missing.insert(keys(OWNER).1, authority::ViewEntry::default());
        m.authority = Arc::new(missing);
        let _ = m.rebuild_now();
        assert!(!m.in_recovery(), "a Missing roster is no trigger");
        // A member whose roster is not held yet (Missing): its op parks, no hold forms.
        let mut parked = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let mut no_mod = (*view_after(false)).clone();
        let (before, _) = owner_rosters();
        no_mod.insert(keys(OWNER).1, authority::judge(&keys(OWNER).1, &KeyRule::FirstHeld, &[&before]));
        no_mod.insert(keys(MOD).1, authority::ViewEntry::default());
        parked.authority = Arc::new(no_mod);
        let _ = parked.rebuild_now();
        assert!(!parked.is_banned(&keys(STRANGER).1), "precondition: the moderator's ban no longer folds");
        assert!(!parked.in_recovery(), "an op whose author's roster is Missing opens no hold");
        // A view that still counts every device: nothing lost.
        let mut same = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let _ = same.rebuild_now();
        assert!(!same.in_recovery(), "nothing dropped, no hold");
        // A replica that is no member.
        let mut stranger = baseless_replica(&log, 17, 18, true);
        stranger.authority = view_after(false);
        let _ = stranger.rebuild_now();
        assert!(!stranger.in_recovery(), "a non-member holds nothing");
    }

    /// The owner's laptop removes the phone the ordinary way (a retire, no phrase).
    pub(crate) fn view_removed() -> Arc<AuthorityView> {
        let (mut r, _) = owner_rosters();
        let base = r.base();
        r.add_removal(sign_removal(&keys(LAPTOP).0, &keys(OWNER).1, &base, &keys(PHONE).1, &[keys(LAPTOP).1]));
        let mut v = (*view(&r)).clone();
        v.insert(keys(OWNER).1, authority::judge(&keys(OWNER).1, &KeyRule::FirstHeld, &[&r]));
        Arc::new(v)
    }

    #[test]
    fn a_baseless_hold_ends_on_a_counted_retire_of_the_dropped_device() {
        let (_, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_removed();
        let _ = m.rebuild_now();
        assert!(m.in_recovery(), "precondition: held");
        // The owner's laptop retires the phone, naming the ops it folded but LATE's.
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let named: Vec<CrdtOp> = log.iter().filter(|o| o.proven_device() == Some(keys(PHONE).1.as_str())).filter(|o| !matches!(&o.payload, P::MemberAdded { peer_id, .. } if *peer_id == keys(LATE).1)).cloned().collect();
        laptop.authority = view_removed();
        let mut refs: Vec<super::super::operations::OpRef> = named.iter().map(super::super::operations::OpRef::of).collect();
        refs.sort();
        let dr = laptop.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: refs, posts_until_ms: None, restore: None });
        m.ingest_remote(std::slice::from_ref(&dr));
        assert!(!m.in_recovery(), "the retire decides the phone's ops: the hold ends");
        assert!(m.is_member(&keys(MEMBER).1) && !m.is_member(&keys(LATE).1), "what it named counts, the rest does not");
    }

    /// `fold_lags` (F5 round 3): an op of the dropped phone that a counted retire endorses
    /// counts under the fresh view too, so a fold holding only such ops does not lag (a
    /// witness would hold its answer for nothing).
    #[test]
    fn a_fold_whose_dropped_device_a_retire_endorses_does_not_lag() {
        let (_, log) = baseless_world();
        let m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(m.fold_lags(&view_removed()), "control: the phone's ops lag a view that dropped it");
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let named: Vec<CrdtOp> = log.iter().filter(|o| o.proven_device() == Some(keys(PHONE).1.as_str())).cloned().collect();
        let mut refs: Vec<super::super::operations::OpRef> = named.iter().map(super::super::operations::OpRef::of).collect();
        refs.sort();
        let dr = laptop.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: refs, posts_until_ms: None, restore: None });
        let mut retired = m.clone();
        retired.ingest_remote(std::slice::from_ref(&dr));
        assert!(!retired.fold_lags(&view_removed()), "a retire endorses every op the phone wrote: nothing lags");
    }

    /// `join_key_dropped` (F5): a key the dropped phone set that a counted retire
    /// endorses is not a dropped key (the retire vouches for it); without the retire it is.
    #[test]
    fn a_join_key_a_retire_endorses_is_not_dropped() {
        let (mut owner, mut log) = baseless_world();
        log.push(owner.author_checked(P::JoinKeySet { secret: super::super::operations::JoinSecret(hex::encode([9u8; 32])) }).unwrap());
        let m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(m.join_key_dropped(&view_removed()), "control: the phone's key is dropped once a view drops the phone");
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let named: Vec<CrdtOp> = log.iter().filter(|o| o.proven_device() == Some(keys(PHONE).1.as_str())).cloned().collect();
        let mut refs: Vec<super::super::operations::OpRef> = named.iter().map(super::super::operations::OpRef::of).collect();
        refs.sort();
        let dr = laptop.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: refs, posts_until_ms: None, restore: None });
        let mut retired = m.clone();
        retired.ingest_remote(std::slice::from_ref(&dr));
        assert!(!retired.join_key_dropped(&view_removed()), "a retire endorses the phone's key: it is not dropped");
    }

    /// The view after MOD's phrase dropped MOD_PHONE, with the owner's roster untouched.
    fn view_mod_only() -> Arc<AuthorityView> {
        let (before, _) = owner_rosters();
        let mut v = (*view(&before)).clone();
        let mut r = Roster::genesis(&keys(MOD).0, &keys(MOD_RECOVERY).0, &keys(MOD_PHONE).0, 1_000);
        r.add_vouch(sign_vouch(&keys(MOD_PHONE).0, &keys(MOD).1, &r.base(), &keys(MOD_LAPTOP).1));
        r.add_consent(sign_consent(&keys(MOD_LAPTOP).0, &keys(MOD).1));
        let rec = sign_recovery(&keys(MOD).0, &keys(MOD_RECOVERY).0, 2_000, std::slice::from_ref(&keys(MOD_LAPTOP).1), false);
        r.add_phrase_statement(&r_pub_of(&keys(MOD_RECOVERY).0), Some(rec), None).expect("the phrase drops the moderator's phone");
        v.insert(keys(MOD).1, authority::judge(&keys(MOD).1, &KeyRule::FirstHeld, &[&r]));
        Arc::new(v)
    }

    fn join_key(b: u8) -> P {
        P::JoinKeySet { secret: super::super::operations::JoinSecret(hex::encode([b; 32])) }
    }

    fn key_text(b: u8) -> String {
        crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&[b; 32]))
    }

    pub(crate) fn pass(ms: u64) {
        while super::super::hlc::wall_clock_ms() <= ms {
            std::thread::yield_now();
        }
    }

    /// `s`'s view with the owner's cut (`Authority::cut_ms`) at `ms`.
    pub(crate) fn with_owner_cut(s: &mut ServerState, ms: Option<i64>) {
        let mut v = (*s.authority).clone();
        let mut e = v.entry(&keys(OWNER).1).cloned().expect("an owner entry");
        if let Some(a) = e.auth.as_mut() {
            a.cut_ms = ms;
        }
        v.insert(keys(OWNER).1, e);
        s.authority = Arc::new(v);
    }

    /// The view after the owner's phrase dropped its phone, the recovery signed at `at`.
    fn view_after_at(at: i64) -> Arc<AuthorityView> {
        let (before, _) = owner_rosters();
        let mut after = before.clone();
        let recovery = sign_recovery(&keys(OWNER).0, &keys(RECOVERY).0, at, std::slice::from_ref(&keys(LAPTOP).1), false);
        after.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(recovery), None).expect("the phrase drops the phone");
        let mut v = (*view(&before)).clone();
        v.insert(keys(OWNER).1, authority::judge(&keys(OWNER).1, &KeyRule::FirstHeld, &[&after]));
        Arc::new(v)
    }

    /// HOL-SEC-235: during a recovery of the owner's devices the key in force when this
    /// member learned of it is one the cut-off phone knew, even though the laptop, still
    /// counted, set it: it waits until a key set since replaces it. A recovery of another
    /// member's device cuts none of the owner's and leaves the key alone.
    #[test]
    fn a_key_in_force_at_the_owners_recovery_waits_until_a_new_one_is_set() {
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        log.push(laptop.author_checked(join_key(5)).unwrap());
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(m.cut && !m.join_key_waits(), "control: no recovery, nothing waits");
        let mut other = m.clone();
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let r = m.recovery.clone().expect("the owner's recovery holds");
        assert!(r.of_owner(Some(&keys(OWNER).1)) && !m.join_key_dropped(&m.authority), "precondition: the owner's hold, a key the phone did not set");
        assert!(m.join_key_waits(), "the key in force at the owner's recovery admits");
        let mut uncut = m.clone();
        uncut.cut = false;
        assert!(!uncut.join_key_waits(), "no settling replaces a key where no cut is in force");
        pass(r.owner_at.expect("the owner's cut, as this member learned it"));
        m.ingest_remote(std::slice::from_ref(&laptop.author_checked(join_key(6)).unwrap()));
        assert!(m.in_recovery() && !m.join_key_waits(), "a key set during the hold waits");
        other.authority = view_mod_only();
        let _ = other.rebuild_now();
        let r = other.recovery.clone().expect("the moderator's lost phone holds");
        assert!(!r.of_owner(Some(&keys(OWNER).1)) && r.owner_at.is_none() && !other.join_key_waits(), "another member's lost device makes the key wait");
        assert!(other.takes_secrets(&keys(LATE).1), "a cut the base or founding op already follows withholds from a member admitted since");
    }

    /// HOL-SEC-235, Vitalik's decision (Nov 27): the pause outlives the hold. The owner's
    /// recovery was signed after the laptop set the key; a counted retire of the phone ends
    /// the hold with no settling, and the key still waits, by the roster's recovery time,
    /// until the owner sets a new one.
    #[test]
    fn a_hold_that_ends_without_a_settling_keeps_the_old_key_waiting() {
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        log.push(k5.clone());
        pass(k5.hlc.physical_ms);
        let view = view_after_at(super::super::hlc::wall_clock_ms() as i64);
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view.clone();
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && m.join_key_waits(), "precondition: held under the laptop's key");
        let named: Vec<CrdtOp> = log.iter().filter(|o| o.proven_device() == Some(keys(PHONE).1.as_str())).cloned().collect();
        let mut refs: Vec<super::super::operations::OpRef> = named.iter().map(super::super::operations::OpRef::of).collect();
        refs.sort();
        laptop.authority = view;
        let dr = laptop.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: refs, posts_until_ms: None, restore: None });
        m.ingest_remote(std::slice::from_ref(&dr));
        assert!(!m.in_recovery(), "precondition: the retire ends the hold, no settling");
        assert_eq!(m.join_public_text(), Some(key_text(5)), "precondition: the laptop's key is still in force");
        assert!(m.join_key_waits(), "the key from before the owner's recovery admits once the hold ends");
        let k6 = laptop.author_checked(join_key(6)).unwrap();
        m.ingest_remote(std::slice::from_ref(&k6));
        assert!(!m.join_key_waits(), "a key the owner set after the recovery waits");
    }

    /// HOL-SEC-235, the owner's side (never in a recovery): a key set no later than the
    /// cut its own view holds (the roster's recovery, raised by its cut-off record) waits,
    /// one set since admits, and a server another identity owns reads that identity's cut.
    #[test]
    fn on_a_server_we_own_a_key_from_before_our_cut_off_waits() {
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let key = laptop.author_checked(join_key(5)).unwrap();
        let at = key.hlc.physical_ms as i64;
        assert!(!laptop.join_key_waits(), "control: the genesis cut predates the key");
        with_owner_cut(&mut laptop, Some(at));
        assert!(!laptop.in_recovery() && laptop.join_key_waits(), "a key set at the cut");
        with_owner_cut(&mut laptop, Some(at - 1));
        assert!(!laptop.join_key_waits(), "a key set after it");
        with_owner_cut(&mut laptop, None);
        assert!(!laptop.join_key_waits(), "no cut known");
        with_owner_cut(&mut laptop, Some(at));
        let mut uncut = laptop.clone();
        uncut.cut = false;
        assert!(!uncut.join_key_waits(), "no settling replaces a key where no cut is in force");
        pass(key.hlc.physical_ms);
        let _ = laptop.author_checked(join_key(6)).unwrap();
        assert!(!laptop.join_key_waits(), "a key set since the cut-off admits");
    }

    /// HOL-SEC-235 (review, finding 3), the owner's side: until a checkpoint of ours follows
    /// the cut, an owner device hands no secret to a newcomer a lagging member let in after
    /// the cut on the key from before it; one asked with the key set since takes it, and
    /// with no cut known nothing is withheld.
    #[test]
    fn an_owner_device_hands_no_secret_to_a_newcomer_let_in_on_a_key_from_before_the_cut() {
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        log.push(k5.clone());
        let mut lagging = baseless_replica(&log, MOD, MOD_PHONE, true);
        pass(k5.hlc.physical_ms);
        let cut = super::super::hlc::wall_clock_ms();
        with_owner_cut(&mut laptop, Some(cut as i64));
        pass(cut);
        let sid = laptop.server_id.clone();
        let ask = |tag: u8, key: u8| super::super::operations::JoinAsk::sign_for_invite(&sid, 1, &key_text(key), &keys(tag).0).unwrap();
        let admit = |by: &mut ServerState, tag: u8, key: u8| {
            by.author_checked(P::MemberAdded { peer_id: keys(tag).1, display_name: "n".into(), follow: None, ask: Some(ask(tag, key)) }).expect("the lagging member admits")
        };
        let stale = admit(&mut lagging, NEWCOMER, 5);
        laptop.ingest_remote(std::slice::from_ref(&stale));
        let k6 = laptop.author_checked(join_key(6)).unwrap();
        assert!(laptop.is_member(&keys(NEWCOMER).1) && !laptop.in_recovery(), "precondition: our fold seats the newcomer, no hold here");
        assert!(laptop.takes_secrets(&keys(MOD).1), "control: a member from before the cut");
        assert!(!laptop.may_hand(&k6, &keys(NEWCOMER).1), "a newcomer let in on the key from before the cut takes the key set since");
        lagging.ingest_remote(std::slice::from_ref(&k6));
        let fine = admit(&mut lagging, MEMBER_OLD, 6);
        laptop.ingest_remote(std::slice::from_ref(&fine));
        assert!(laptop.is_member(&keys(MEMBER_OLD).1) && laptop.takes_secrets(&keys(MEMBER_OLD).1), "a newcomer asked with the key set since");
        let mut uncut = laptop.clone();
        with_owner_cut(&mut uncut, None);
        assert!(uncut.takes_secrets(&keys(NEWCOMER).1), "no cut known: nothing withheld");
        let mut checkpointed = laptop.clone();
        let _ = checkpoint(&mut checkpointed);
        assert!(checkpointed.base.is_some() && checkpointed.takes_secrets(&keys(NEWCOMER).1), "a checkpoint of ours since the cut seats whom it seats");
        let mut member = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        member.ingest_remote(&[stale, k6]);
        with_owner_cut(&mut member, Some(cut as i64));
        assert!(!member.in_recovery() && member.takes_secrets(&keys(NEWCOMER).1), "a member outside a hold withholds nothing (HOL-SEC-234)");
    }

    /// HOL-SEC-235 (review, finding 4): a recovery may be dated ahead of the clock that
    /// sets the settling's key; the settling's own key still admits, and the same key
    /// under a cut the settling's roster does not hold waits.
    #[test]
    fn the_settlings_own_key_never_waits_on_a_recovery_dated_ahead() {
        let (_, log) = baseless_world();
        let mut f = baseless_replica(&log, OWNER, LAPTOP, true);
        f.authority = view_after(false);
        let _ = f.rebuild_now();
        let (_, after) = owner_rosters();
        let seen = super::super::settle::SeenAt::new();
        let dropped = [keys(PHONE).1];
        let s = super::super::settle::Settling { before: f.authority.clone(), dropped: &dropped, t_ms: 3_000, seen: &seen, roster: after, home: None, keys_after_ms: None };
        let _ = f.author_settling_on(&keys(OWNER).1, &s, &keys(LAPTOP).0, &super::super::settle::SettleOn::Record(BTreeSet::new())).expect("the settling is written");
        assert!(f.base.as_ref().is_some_and(|b| b.state.cp_settles.is_some()), "precondition: the settling is the base");
        let ahead = super::super::hlc::wall_clock_ms() as i64 + 10 * 60 * 1000;
        with_owner_cut(&mut f, Some(ahead));
        assert!(f.key_from_settling_after_cut() && !f.join_key_waits(), "the settling's own key waits on a recovery dated ahead");
        let mut later = f.clone();
        let mut v = (*later.authority).clone();
        let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
        e.auth.as_mut().unwrap().base = "a later recovery".into();
        v.insert(keys(OWNER).1, e);
        later.authority = Arc::new(v);
        assert!(later.join_key_waits(), "a settling from before a later cut keeps its key admitting");
        let mut removed = f.clone();
        let mut v = (*removed.authority).clone();
        let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
        e.auth.as_mut().unwrap().removed.insert(keys(LAPTOP).1, keys(LAPTOP).1);
        v.insert(keys(OWNER).1, e);
        removed.authority = Arc::new(v);
        assert!(removed.join_key_waits(), "a settling whose roster lacks a removal we hold keeps its key admitting");
        let mut reset = f.clone();
        let _ = reset.author_checked(join_key(9)).unwrap();
        assert!(reset.join_key_waits(), "a key the settling did not set admits under a cut dated ahead");
    }

    /// HOL-SEC-235: a key the cut-off phone set after the cut (folded here before this
    /// member heard of the recovery, so the hold keeps it in force) is no key set since:
    /// a newcomer the laptop let in on it takes no secret during the hold.
    #[test]
    fn a_key_the_cut_off_phone_set_after_the_cut_is_no_fresh_key() {
        let (mut phone, log) = baseless_world();
        let k7 = phone.author_checked(join_key(7)).unwrap();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        laptop.ingest_remote(std::slice::from_ref(&k7));
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.ingest_remote(std::slice::from_ref(&k7));
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let cut = k7.hlc.physical_ms - 1;
        let mut r = (*m.recovery.clone().expect("the owner's hold")).clone();
        r.owner_at = Some(cut);
        m.recovery = Some(Arc::new(r));
        assert!(m.join_public_text() == Some(key_text(7)) && m.join_key_dropped(&m.authority), "precondition: the phone's key, kept in force by the hold");
        pass(k7.hlc.physical_ms);
        let ask = super::super::operations::JoinAsk::sign_for_invite(&m.server_id, 1, &key_text(7), &keys(NEWCOMER).0).unwrap();
        let add = laptop.author_checked(P::MemberAdded { peer_id: keys(NEWCOMER).1, display_name: "n".into(), follow: None, ask: Some(ask) }).expect("the laptop admits on K7");
        m.ingest_remote(std::slice::from_ref(&add));
        assert!(m.is_member(&keys(NEWCOMER).1), "precondition: the fold seats the newcomer");
        assert!(!m.keys_set_after(cut).contains(&key_text(7)), "the cut-off phone's key counts as set since the cut");
        assert!(!m.takes_secrets(&keys(NEWCOMER).1), "a newcomer let in on the cut-off phone's key takes a secret during the hold");
    }

    /// HOL-SEC-235: the keys a stale-admission test counts as set after a cut: an owner
    /// op stamped after it, and, where no held op set them, the key in force and the
    /// retired ones a base brought, by their own stamps.
    #[test]
    fn keys_set_after_reads_the_keys_a_base_brought_by_their_stamps() {
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        pass(k5.hlc.physical_ms);
        let k6 = laptop.author_checked(join_key(6)).unwrap();
        let before = k5.hlc.physical_ms - 1;
        assert_eq!(laptop.keys_set_after(before), [key_text(5), key_text(6)].into_iter().collect(), "the owner's ops");
        assert_eq!(laptop.keys_set_after(k5.hlc.physical_ms), [key_text(6)].into_iter().collect(), "only those stamped after");
        let mut based = laptop.clone();
        based.op_log.retain(|o| !matches!(o.payload, P::JoinKeySet { .. }));
        assert_eq!(based.keys_set_after(before), [key_text(5), key_text(6)].into_iter().collect(), "the key in force and a retired one a base brought");
        assert!(based.keys_set_after(k6.hlc.physical_ms).is_empty(), "by their own stamps");
    }

    #[test]
    fn a_baseless_hold_survives_the_settlers_first_checkpoint() {
        let (_, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.in_recovery(), "precondition: held");
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        laptop.authority = view_after(false);
        let _ = laptop.rebuild_now();
        assert!(!laptop.is_member(&keys(LATE).1), "precondition: the laptop's fold lacks what the phone wrote");
        let cp = checkpoint(&mut laptop);
        m.ingest_remote(std::slice::from_ref(&cp));
        assert!(m.in_recovery(), "a checkpoint naming no dropped device never ends the hold");
        assert!(m.recovery_hold(None, &keys(LATE).1) >= Hold::Keep, "the seats stay held");
    }

    #[test]
    fn a_moderators_dropped_device_keeps_its_ban_in_the_owners_fold() {
        let (mut owner, _) = baseless_world();
        owner.authority = view_after(true);
        // The owner's own phone stays counted here: only the moderator's view changed.
        let mut v = (*owner.authority).clone();
        let (before, _) = owner_rosters();
        v.insert(keys(OWNER).1, authority::judge(&keys(OWNER).1, &KeyRule::FirstHeld, &[&before]));
        owner.authority = Arc::new(v);
        let _ = owner.rebuild_now();
        assert!(owner.is_banned(&keys(STRANGER).1) && !owner.is_member(&keys(STRANGER).1), "HOL-SEC-231: the ban stays in the owner's fold");
        let r = owner.recovery.clone().expect("a hold for the moderator's dropped phone");
        assert_eq!(r.dropped, vec![(keys(MOD).1, keys(MOD_PHONE).1)]);
        // The moderator's phone after the notice: a new ban never counts.
        let mut moderator = baseless_replica(&owner.op_log.clone(), MOD, MOD_PHONE, true);
        let late = moderator.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None });
        if let Some(late) = late {
            owner.ingest_remote(std::slice::from_ref(&late));
            assert!(owner.is_member(&keys(MEMBER).1), "a kick the hold never recorded stays refused");
        }
    }

    #[test]
    fn a_recovery_stored_while_the_node_was_down_opens_the_hold_at_restart() {
        let (_, log) = baseless_world();
        let m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let rows: Vec<(CrdtOp, Option<u64>)> = m
            .op_log
            .iter()
            .map(|o| (o.clone(), None))
            .chain(m.stored.iter().map(|(o, k)| (o.clone(), if let RowKind::Parked(u) = k { Some(*u) } else { None })))
            .collect();
        let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        let (kp, id, pk) = keys(MEMBER);
        back.set_hlc(super::super::hlc::Hlc::for_device(id, &keys(MEMBER_PHONE).1));
        back.set_signer(kp, pk);
        back.set_device_signer(keys(MEMBER_PHONE).0);
        back.authority = view_after(false);
        let restored = back.restore_op_log(rows);
        assert!(back.in_recovery(), "HOL-SEC-232: the restart judges the trigger against the saved rows");
        assert!(restored.recovery.is_some(), "and hands the row to save");
        assert!(back.is_member(&keys(LATE).1), "the fold keeps what it held");
    }

    // Part C (HOL-SEC-230): early owner checkpoints, and none of a stepped-back fold.

    #[test]
    fn an_owner_checkpoints_a_cut_server_soon_after_its_first_admission() {
        let (before, _) = owner_rosters();
        let (master, m_id, pk) = keys(OWNER);
        let (phone, phone_id, _) = keys(PHONE);
        let r_pub = before.r_pub.clone();
        let (mut owner, _) = ServerState::found_on("c".into(), m_id.clone(), Founder { device_peer_id: &phone_id, device: Some(&phone), r_pub: Some(&r_pub) }, master, pk);
        owner.authority = view(&before);
        let _ = owner.rebuild_now();
        let now = super::super::hlc::wall_clock_ms();
        assert!(owner.cut, "precondition: a phrase-rooted server is cut from its founding op");
        assert!(!owner.checkpoint_due(&m_id, now), "the founding op alone owes nothing");
        admit(&mut owner, MEMBER);
        assert!(owner.checkpoint_due(&m_id, now), "the first admission is due a checkpoint");
        checkpoint(&mut owner);
        assert!(owner.base.is_some(), "precondition: the checkpoint is the base");
        let hour = super::super::fold::CHECKPOINT_MIN_GAP_MS + 60_000;
        let mut idle = owner.clone();
        admit(&mut owner, MOD);
        assert!(!owner.checkpoint_due(&m_id, now), "at most hourly");
        assert!(owner.checkpoint_due(&m_id, now + hour), "an hour on, an admission past the base is due");
        idle.author_checked(P::MessagePinned { channel_id: "general".into(), message_id: "m".into() });
        assert!(!idle.checkpoint_due(&m_id, now + hour), "a pin alone never checkpoints an idle server");
    }

    #[test]
    fn no_early_checkpoint_while_an_owned_server_awaits_its_settling() {
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let now = super::super::hlc::wall_clock_ms();
        assert!(laptop.checkpoint_due(&keys(OWNER).1, now), "precondition: before the recovery the first checkpoint is due");
        laptop.authority = view_after(false);
        let _ = laptop.rebuild_now();
        assert!(laptop.settle_owed(&keys(OWNER).1), "the phone proved ops of ours nothing settled");
        laptop.author_checked(P::ServerRenamed { new_name: "after".into() }).expect("the laptop still writes");
        assert!(!laptop.checkpoint_due(&keys(OWNER).1, now + 10 * super::super::fold::CHECKPOINT_MIN_GAP_MS), "no checkpoint of the stepped-back fold");
        // The writer rule never takes a fold listing only us as witnessed.
        let mut alone = laptop.clone();
        alone.members.retain(|m, _| *m == keys(OWNER).1);
        assert!(!alone.checkpoint_witnessed(&keys(OWNER).1, &Default::default()), "no other identity, no witness");
    }

    #[test]
    fn a_leafless_owner_device_asks_members_for_a_leaf_only_once_its_recovery_settles() {
        use crate::node::crypto_handler::leaf_ask_waits_for_settling as waits;
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let owner = keys(OWNER).1;
        assert!(!waits(&laptop, &owner), "an owner whose devices all count asks at once");
        laptop.authority = view_after(false);
        let _ = laptop.rebuild_now();
        assert!(laptop.settle_owed(&owner), "precondition: the phone proved ops of ours nothing settled");
        assert!(waits(&laptop, &owner), "members still keep seats this fold drops until the settling");
        let mut not_ours = laptop.clone();
        not_ours.roles.remove(&owner);
        assert!(!waits(&not_ours, &owner), "only the identity owning the server waits; nobody else's settling reaches members' holds");
    }

    #[test]
    fn a_restart_judges_the_base_trigger_against_the_saved_base() {
        let w = world();
        let m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        let rows: Vec<(CrdtOp, Option<u64>)> = m
            .op_log
            .iter()
            .map(|o| (o.clone(), None))
            .chain(m.stored.iter().map(|(o, k)| (o.clone(), if let RowKind::Parked(u) = k { Some(*u) } else { None })))
            .collect();
        let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&m).unwrap()).unwrap();
        let (kp, id, pk) = keys(MEMBER);
        back.set_hlc(super::super::hlc::Hlc::for_device(id, &keys(MEMBER_PHONE).1));
        back.set_signer(kp, pk);
        back.set_device_signer(keys(MEMBER_PHONE).0);
        let (_, after) = owner_rosters();
        back.authority = view(&after);
        let restored = back.restore_op_log(rows);
        let r = back.recovery.clone().expect("HOL-SEC-232: the restart opens the 8.8 hold");
        assert_eq!(r.base.as_deref(), Some(hex::encode(w.cp1.content_hash()).as_str()), "the step back records the saved base");
        assert!(!r.keeps_fold() && restored.recovery.is_some(), "a base step-back, saved");
    }

    /// The baseless world with the owner's phone holding the first join lock, and the
    /// lock (its change key mints successors).
    fn locked_world() -> (ServerState, Vec<CrdtOp>, crate::node::join_lock::NewLock) {
        let (mut owner, mut log) = baseless_world();
        let nonce = owner.founding_nonce().expect("a self-certifying founding");
        let lock = crate::node::join_lock::mint_owner_base(&owner.server_id, 1, &keys(OWNER).0, Some(&nonce), &keys(PHONE).0).expect("a lock");
        let door = Some(super::super::operations::JoinSecret(hex::encode(lock.door.as_slice())));
        log.push(owner.author_checked(P::JoinLock { link: lock.link.clone(), door, grants: Default::default() }).expect("the phone makes the first lock"));
        (owner, log, lock)
    }

    fn door_of(s: &ServerState) -> Option<(u64, String)> {
        s.join_lock.newest_door_id().map(|(n, d)| (n, d.to_string()))
    }

    /// Review F5c finding 1: the founding phone made the server's first join lock. Part
    /// A's hold keeps every seat and the phone's ops, so it keeps that lock's door too:
    /// members prove it to the relay on every (re)join and open join boxes sealed to it.
    #[test]
    fn rev_f5c_a_part_a_hold_keeps_the_door_the_dropped_device_made() {
        let (_, log, _) = locked_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(m.join_lock.newest_door_id().is_some(), "precondition: the member holds the phone's door");
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && m.is_member(&keys(MEMBER).1), "precondition: part A's hold keeps the member seated");
        let door = door_of(&m);
        let liveness = door_of(m.liveness_state(&keys(MEMBER).1));
        assert!(
            door.is_some() && liveness.is_some(),
            "part A kept the seats but dropped the door the relay's lock names: fold door {door:?}, liveness door {liveness:?} (door_room::sync sends SetDoor None, answer_ask has nothing to hand)"
        );
    }

    /// The door part A keeps is the one the fold held before the recovery (the dropped
    /// phone made it, so it learns nothing), and the phone mints no new link meanwhile:
    /// neither in its own op nor in one a counted device carries.
    #[test]
    fn a_part_a_hold_keeps_only_the_pre_trigger_door_and_takes_no_new_link_from_the_dropped_device() {
        let (mut owner, log, lock) = locked_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        let before = door_of(&m);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let pre = m.recovery.as_ref().map(|r| door_of(&r.pre)).expect("precondition: held");
        assert!(before.is_some() && door_of(&m) == before && pre == before, "the kept door is the pre-trigger one: {:?} {pre:?} {before:?}", door_of(&m));
        let sid = owner.server_id.clone();
        // The phone after the notice moves the lock with the change key it holds.
        let next = crate::node::join_lock::mint_successor(&sid, &lock.link, &lock.change, &keys(OWNER).1, &keys(PHONE).0).expect("a successor");
        let secret = || Some(super::super::operations::JoinSecret(hex::encode(next.door.as_slice())));
        let own = owner.author_checked(P::JoinLock { link: next.link.clone(), door: secret(), grants: Default::default() }).expect("the phone moves its lock");
        let mut a = m.clone();
        a.ingest_remote(std::slice::from_ref(&own));
        assert_eq!(door_of(&a), before, "the dropped phone's own new link never folds");
        // A counted moderator's op carrying the phone's link: the lock layer alone refuses.
        let mut moderator = baseless_replica(&log, MOD, MOD_PHONE, true);
        let carried = moderator.create_op(P::JoinLock { link: next.link.clone(), door: secret(), grants: Default::default() });
        let mut b = m.clone();
        b.ingest_remote(std::slice::from_ref(&carried));
        assert_eq!(door_of(&b), before, "a link the dropped phone made never folds, whoever carries it");
        // Control: the moderator's own successor of the kept lock folds.
        let mine = crate::node::join_lock::mint_successor(&sid, &lock.link, &lock.change, &keys(MOD).1, &keys(MOD_PHONE).0).expect("a successor");
        let ok = moderator.create_op(P::JoinLock {
            link: mine.link.clone(),
            door: Some(super::super::operations::JoinSecret(hex::encode(mine.door.as_slice()))),
            grants: Default::default(),
        });
        let mut c = m.clone();
        c.ingest_remote(std::slice::from_ref(&ok));
        assert_eq!(door_of(&c).map(|(n, _)| n), Some(2), "control: a counted device's move of the kept lock folds");
    }

    /// Once the hold ends, the kept lock op counts by the view again: a lock the dropped
    /// device made holds no door here.
    #[test]
    fn the_door_part_a_kept_ends_with_the_hold() {
        let (_, log, _) = locked_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_removed();
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && door_of(&m).is_some(), "precondition: held with the phone's door");
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        laptop.authority = view_removed();
        let named: Vec<CrdtOp> = log.iter().filter(|o| o.proven_device() == Some(keys(PHONE).1.as_str())).cloned().collect();
        let mut refs: Vec<super::super::operations::OpRef> = named.iter().map(super::super::operations::OpRef::of).collect();
        refs.sort();
        let dr = laptop.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: refs, posts_until_ms: None, restore: None });
        m.ingest_remote(std::slice::from_ref(&dr));
        assert!(!m.in_recovery() && m.is_member(&keys(MEMBER).1), "precondition: the retire ends the hold");
        assert_eq!(door_of(&m), None, "the dropped phone's lock holds no door once the hold ended");
    }

    // a16-sec234b
    pub(crate) const NEWCOMER: u8 = 20;
    pub(crate) const MODS_PICK: u8 = 21;

    /// HOL-SEC-234: during part A's hold the fold still seats every member the dropped
    /// phone admitted, the ones the settling will drop among them, so membership is not the
    /// test: only a member whose admission the new view counts, back through every admitter
    /// to the owner or the base, takes the join key, a door or a checkpoint. A newcomer the
    /// owner's counted laptop admits during the hold does; one MOD (admitted by the phone)
    /// admits does not. Outside a recovery nothing is withheld.
    /// MEMBER's replica under part A's hold (the owner's phone dropped), holding a newcomer
    /// and an invite reset from the owner's counted laptop, a rename, and a newcomer MOD
    /// admitted; and MOD's replica, which lacks the laptop's ops. Returns (MEMBER's, MOD's,
    /// the reset, the rename).
    pub(crate) fn hold_with_a_reset() -> (ServerState, ServerState, CrdtOp, CrdtOp) {
        let (_, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(!m.in_recovery() && m.takes_secrets(&keys(MOD).1), "control: no hold, nothing withheld");
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.recovery.as_deref().is_some_and(Recovery::keeps_fold), "precondition: part A holds");
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        laptop.authority = view_after(false);
        let _ = laptop.rebuild_now();
        // HOL-SEC-235: after the owner's cut a newcomer asks with a key set since.
        pass(m.recovery.as_ref().and_then(|r| r.owner_at).expect("the owner's cut"));
        let key = laptop.author_checked(P::JoinKeySet { secret: super::super::operations::JoinSecret(hex::encode([7u8; 32])) }).expect("the owner's reset");
        let ask = super::super::operations::JoinAsk::sign_for_invite(&laptop.server_id, 1, &key_text(7), &keys(NEWCOMER).0).unwrap();
        let newcomer = laptop.author_checked(P::MemberAdded { peer_id: keys(NEWCOMER).1, display_name: "m".into(), follow: None, ask: Some(ask) }).unwrap();
        let rename = laptop.author_checked(P::ServerRenamed { new_name: "kept".into() }).expect("an ordinary op");
        let mut moderator = baseless_replica(&log, MOD, MOD_PHONE, true);
        moderator.authority = view_after(false);
        let _ = moderator.rebuild_now();
        let picked = admit(&mut moderator, MODS_PICK);
        m.ingest_remote(&[newcomer, picked, key.clone(), rename.clone()]);
        (m, moderator, key, rename)
    }

    #[test]
    fn during_a_hold_only_a_member_the_new_view_admitted_takes_a_secret() {
        let (mut m, _, key, rename) = hold_with_a_reset();
        for who in [MOD, LATE, MODS_PICK, NEWCOMER] {
            assert!(m.is_member(&keys(who).1), "precondition: the fold seats {who}");
        }
        assert!(m.takes_secrets(&keys(OWNER).1) && m.takes_secrets(&keys(NEWCOMER).1), "the owner and the laptop's newcomer");
        assert!(!m.takes_secrets(&keys(MOD).1) && !m.takes_secrets(&keys(LATE).1), "a member only the hold keeps counted");
        assert!(!m.takes_secrets(&keys(MODS_PICK).1), "a newcomer admitted by such a member");
        assert!(!m.takes_secrets(&keys(STRANGER).1), "a banned identity");
        assert!(m.may_hand(&rename, &keys(MOD).1) && !m.may_hand(&key, &keys(MOD).1) && m.may_hand(&key, &keys(NEWCOMER).1));
        // A ban the fold holds beside a seat (a ban removes the seat; this one is set by hand).
        let mut banned = m.clone();
        banned.banned_members.insert(keys(NEWCOMER).1, super::super::admin_lww::AdminLwwReg::new(true, rename.hlc.clone(), 0));
        assert!(banned.is_member(&keys(NEWCOMER).1) && !banned.takes_secrets(&keys(NEWCOMER).1), "a banned identity the fold still seats");
        let (_, _, lock) = locked_world();
        let mut lock_op = |door: Option<super::super::operations::JoinSecret>| m.create_op(P::JoinLock { link: lock.link.clone(), door, grants: Default::default() });
        let (door, bare) = (lock_op(Some(super::super::operations::JoinSecret(hex::encode(lock.door.as_slice())))), lock_op(None));
        assert!(!m.may_hand(&door, &keys(MOD).1) && m.may_hand(&bare, &keys(MOD).1), "a lock's door is withheld, a lock without one is not");
    }

    /// HOL-SEC-234: the floor round judges the fold under the previous view (H4), the
    /// dropped owner device counted again, but a secret set meanwhile still goes only to
    /// members the NEW view admitted: one that device let in takes none while it runs.
    #[test]
    fn sec234c_during_the_floor_round_a_secret_goes_only_to_a_member_the_new_view_admitted() {
        let mut w = world();
        let by_phone = admit(&mut w.owner, NEWCOMER);
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        m.ingest_remote(std::slice::from_ref(&by_phone));
        let newcomer = keys(NEWCOMER).1;
        assert!(m.is_member(&newcomer) && m.takes_secrets(&newcomer), "precondition: no hold yet, the phone's newcomer takes secrets");
        hears_of_recovery_in_round(&mut m);
        assert!(m.in_recovery() && m.floor_round_open() && m.authority.counts(&keys(OWNER).1, &keys(PHONE).1), "precondition: the round runs under the previous view");
        assert!(m.takes_secrets(&keys(MEMBER).1) && m.takes_secrets(&keys(MOD).1), "control: members the base seats");
        assert!(!m.takes_secrets(&newcomer), "the dropped phone's newcomer takes a secret while the round runs");
        // HOL-SEC-235: nor is a key the phone set after the owner's cut a fresh one while
        // the round runs, so a newcomer the laptop let in on it takes no secret either.
        pass(m.recovery.as_ref().and_then(|r| r.owner_at).expect("the owner's cut"));
        let phone_key = w.owner.author_checked(P::JoinKeySet { secret: super::super::operations::JoinSecret(hex::encode([8u8; 32])) }).unwrap();
        let mut laptop = replica(&w.owner.server_id, OWNER, LAPTOP, true);
        laptop.authority = view(&owner_rosters().0);
        laptop.ingest_remote(&w.log.iter().cloned().chain([by_phone, phone_key.clone()]).collect::<Vec<_>>());
        let ask = super::super::operations::JoinAsk::sign_for_invite(&laptop.server_id, 1, &key_text(8), &keys(MODS_PICK).0).unwrap();
        let on_phone_key = laptop.author_checked(P::MemberAdded { peer_id: keys(MODS_PICK).1, display_name: "m".into(), follow: None, ask: Some(ask) }).unwrap();
        m.ingest_remote(&[phone_key, on_phone_key]);
        let picked = keys(MODS_PICK).1;
        assert!(m.floor_round_open() && m.is_member(&picked), "precondition: the round runs, the fold seats the laptop's newcomer");
        assert!(!m.takes_secrets(&picked), "a newcomer let in on a key the dropped phone set after the cut takes a secret");
        let _ = m.end_floor_round(&[]);
        assert!(!m.takes_secrets(&newcomer), "nor once it ended");
    }

    /// HOL-SEC-234 (review): the dropped phone's own retire, counted under the round's
    /// pinned view, endorses none of its admissions for secrets: whether it reached us
    /// before the round or during it, its newcomer takes nothing while the round runs.
    #[test]
    fn sec234c_the_dropped_phones_own_retire_endorses_nothing_during_the_round() {
        for during in [true, false] {
            let mut w = world();
            let by_phone = admit(&mut w.owner, NEWCOMER);
            let retire = w.owner.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: vec![super::super::operations::OpRef::of(&by_phone)], posts_until_ms: None, restore: None });
            let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
            m.ingest_remote(std::slice::from_ref(&by_phone));
            if !during {
                m.ingest_remote(std::slice::from_ref(&retire));
            }
            hears_of_recovery_in_round(&mut m);
            assert!(m.floor_round_open(), "precondition: the round runs ({during})");
            if during {
                m.ingest_remote(std::slice::from_ref(&retire));
            } else {
                // Any refold during the round (here a rebuild) recomputes the endorsements.
                let _ = m.rebuild_now();
            }
            let newcomer = keys(NEWCOMER).1;
            assert!(m.floor_round_open() && m.is_member(&newcomer), "precondition: still in the round, the newcomer seated ({during})");
            assert!(!m.takes_secrets(&newcomer), "the phone's own retire hands its newcomer secrets during the round (retire during the round: {during})");
        }
    }

    /// As above, with the phone's own checkpoint as the base too: it says there that the
    /// laptop retired it and vouched for its newcomer. Nobody signed that.
    #[test]
    fn a_dropped_phones_word_for_itself_in_its_checkpoint_hands_out_no_secret_during_the_round() {
        let mut w = world();
        let by_phone = admit(&mut w.owner.clone(), NEWCOMER);
        pass(by_phone.hlc.physical_ms);
        let named = super::super::operations::OpRef::of(&by_phone);
        let covers = w.owner.checkpoint_covers();
        let mut st: ServerState = serde_json::from_str(&w.owner.checkpoint_json(&keys(OWNER).1, &[], super::super::hlc::wall_clock_ms()).unwrap()).unwrap();
        st.cp_endorsed = vec![super::super::operations::Endorsement { dr: "ab".repeat(32), author: keys(OWNER).1, by: keys(LAPTOP).1, device: keys(PHONE).1, refs: vec![named.clone()] }];
        let cp = w.owner.author_checkpoint(P::ServerCheckpoint { state: serde_json::to_string(&st).unwrap(), covers }).expect("the checkpoint becomes the base").0;
        let retire = w.owner.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: vec![named], posts_until_ms: None, restore: None });
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        m.ingest_remote(&[cp.clone(), by_phone, retire]);
        hears_of_recovery_in_round(&mut m);
        // As above: the phone's retire of itself endorses from the next refold on.
        let _ = m.rebuild_now();
        let newcomer = keys(NEWCOMER).1;
        assert!(m.floor_round_open() && m.is_member(&newcomer) && m.base.as_ref().is_some_and(|b| b.hash == cp.content_hash()), "precondition: the round runs on the phone's checkpoint, the newcomer seated");
        assert!(!m.takes_secrets(&newcomer), "the phone's word for itself hands its newcomer secrets");
    }

    /// HOL-SEC-234: the NEW view during the round is the live one: an owner device a
    /// roster saved mid-round cuts stops handing out secrets at once, though the round
    /// opened while it still counted.
    #[test]
    fn sec234c_an_owner_device_cut_during_the_round_admits_nobody_to_secrets() {
        const TABLET: u8 = 22;
        let w = world();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        hears_of_recovery_in_round(&mut m);
        assert!(m.floor_round_open(), "precondition: the round runs");
        pass(m.recovery.as_ref().and_then(|r| r.owner_at).expect("the owner's cut"));
        let mut laptop = replica(&w.owner.server_id, OWNER, LAPTOP, true);
        laptop.authority = view(&owner_rosters().1);
        laptop.ingest_remote(&w.log);
        let key = laptop.author_checked(join_key(9)).unwrap();
        let ask = super::super::operations::JoinAsk::sign_for_invite(&laptop.server_id, 1, &key_text(9), &keys(NEWCOMER).0).unwrap();
        let by_laptop = laptop.author_checked(P::MemberAdded { peer_id: keys(NEWCOMER).1, display_name: "m".into(), follow: None, ask: Some(ask) }).unwrap();
        m.ingest_remote(&[key, by_laptop]);
        let newcomer = keys(NEWCOMER).1;
        assert!(m.is_member(&newcomer) && m.takes_secrets(&newcomer), "control: the laptop counts, its newcomer on its fresh key takes secrets");
        // The phrase now keeps only a tablet: the view the node refreshes mid-round.
        let (master, m_id, _) = keys(OWNER);
        let mut later = owner_rosters().1;
        let recovery = sign_recovery(&master, &keys(RECOVERY).0, 3_000, std::slice::from_ref(&keys(TABLET).1), false);
        later.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(recovery), None).expect("the phrase drops the laptop");
        later.add_consent(sign_consent(&keys(TABLET).0, &m_id));
        m.authority = view(&later);
        m.pin_round_view();
        assert!(m.floor_round_open() && !m.authority.counts(&m_id, &keys(LAPTOP).1), "precondition: the round runs, the view cut the laptop");
        assert!(!m.takes_secrets(&newcomer), "the laptop cut mid-round still hands its newcomer a secret");
    }

    /// HOL-SEC-235: a key the dropped phone set, stamped ahead of a member's cut and
    /// brought only by the phone's own checkpoint (no held op), is no key set since the
    /// cut, and the phone knows it: it admits nobody, like one a held op of the phone's set.
    #[test]
    fn sec234c_a_key_only_the_dropped_phones_checkpoint_brings_is_never_fresh() {
        let mut w = world();
        let wall = super::super::hlc::wall_clock_ms();
        w.owner.set_hlc(super::super::hlc::Hlc::for_device_at(keys(OWNER).1, &keys(PHONE).1, wall + 180_000));
        let key = w.owner.author_checked(join_key(6)).unwrap();
        let cp2 = checkpoint(&mut w.owner);
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&owner_rosters().0);
        m.ingest_remote(&w.log.iter().cloned().chain([cp2.clone()]).collect::<Vec<_>>());
        assert_eq!(m.base.as_ref().map(|b| b.hash), Some(cp2.content_hash()), "precondition: the phone's cp2 is the base");
        assert!(!m.held_ops().any(|o| o.hlc == key.hlc) && m.join_public_text() == Some(key_text(6)), "precondition: only cp2 brings the key in force");
        hears_of_recovery(&mut m);
        let cut = m.owner_cut_ms().expect("the owner's cut");
        assert!(m.in_recovery() && key.hlc.physical_ms > cut && m.join_public_text() == Some(key_text(6)), "precondition: the hold keeps cp2's key, stamped past the cut");
        assert!(!m.keys_set_after(cut).contains(&key_text(6)), "a key only the dropped phone's checkpoint brings reads as set since the cut");
        assert!(m.join_key_admits_nobody(), "a key the dropped phone set admits newcomers during the hold");
    }

    /// HOL-SEC-234: a join answer during the hold hands the join key only to a newcomer
    /// the view admitted through its admitter; one a member only the hold counts admitted
    /// gets every other op (the legacy whole-log answer comes from a server no recovery holds).
    #[test]
    fn a_join_answer_during_a_hold_hands_the_key_only_to_a_newcomer_the_view_admitted() {
        let (m, _, key, rename) = hold_with_a_reset();
        let has = |ops: &[&CrdtOp], op: &CrdtOp| ops.iter().any(|o| o.hlc == op.hlc && o.author == op.author);
        let to_picked = m.join_answer(&keys(MODS_PICK).1, usize::MAX);
        assert!(has(&to_picked, &rename) && !has(&to_picked, &key), "the join answer handed the key to a newcomer the view never admitted");
        assert!(has(&m.join_answer(&keys(NEWCOMER).1, usize::MAX), &key), "control: the newcomer the laptop admitted");
    }

    /// HOL-SEC-234: a hold that keeps a member the fold no longer seats (a base step-back, or
    /// a hold that outlives the settling which dropped it) withholds every secret from it but
    /// the checkpoints this replica folded before the hold began, which every member of
    /// that day held and the floor pins for KEEP.
    #[test]
    fn a_hold_hands_a_member_it_only_keeps_no_secret_set_since() {
        let w = world();
        let mut held = member_of(&w, MEMBER, MEMBER_PHONE, false);
        hears_of_recovery(&mut held);
        let m = keys(MOD).1;
        assert!(!held.is_member(&m) && held.keeps_peer(&m) && !held.takes_secrets(&m), "precondition: KEEP holds MOD, the fold does not");
        assert!(held.may_hand(&w.cp1, &m), "a checkpoint folded before the hold");
        let mut laptop = member_of(&w, OWNER, LAPTOP, true);
        let (_, after) = owner_rosters();
        laptop.authority = view(&after);
        let _ = laptop.rebuild_now();
        let key = laptop.author_checked(P::JoinKeySet { secret: super::super::operations::JoinSecret(hex::encode([8u8; 32])) }).expect("the owner's reset");
        assert!(!held.may_hand(&key, &m), "the key set while the hold lasts");
        let mut fresh = w.cp1.clone();
        fresh.hlc.physical_ms += 1;
        assert!(!held.may_hand(&fresh, &m), "a checkpoint this replica never folded before the hold");
    }

    // HOL-SEC-235 review proofs (finding 1: judged by stamp, not by value; finding 3).
    /// A key the owner's counted laptop set BEFORE the loss (so the phone held it), which
    /// this member folds only after it heard of the recovery, must wait like the one in
    /// force at its trigger.
    #[test]
    fn a_pre_loss_key_folded_after_the_trigger_waits() {
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.recovery.as_ref().is_some_and(|r| r.of_owner(Some(&keys(OWNER).1))), "precondition: the owner's hold");
        m.ingest_remote(std::slice::from_ref(&k5));
        assert_eq!(m.join_public_text(), Some(key_text(5)), "precondition: the laptop's pre-loss key is in force");
        assert!(m.in_recovery() && !m.join_key_dropped(&m.authority), "precondition: still held, not a dropped key");
        assert!(m.join_key_waits(), "a key the lost phone held admits newcomers during the owner's hold");
    }

    /// A part A hold opened for MOD's lost phone, later grown by the owner's lost phone: the
    /// key in force at the OWNER's loss (set by the laptop between the two) must wait.
    #[test]
    fn a_hold_grown_by_the_owners_loss_judges_by_when_it_grew() {
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        log.push(laptop.author_checked(join_key(5)).unwrap());
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_mod_only();
        let _ = m.rebuild_now();
        assert!(m.recovery.as_ref().is_some_and(|r| !r.of_owner(Some(&keys(OWNER).1))), "precondition: MOD's hold only");
        pass(m.recovery.as_ref().unwrap().trigger_ms);
        let k6 = laptop.author_checked(join_key(6)).unwrap();
        m.ingest_remote(std::slice::from_ref(&k6));
        m.authority = view_after(true);
        let _ = m.rebuild_now();
        let r = m.recovery.clone().expect("held");
        assert!(r.of_owner(Some(&keys(OWNER).1)), "precondition: the hold grew by the owner's phone: {:?}", r.dropped);
        assert_eq!(m.join_public_text(), Some(key_text(6)), "precondition: K6, set while the owner's phone counted, is in force");
        assert!(m.join_key_waits(), "K6 (held by the owner's lost phone) admits during the owner's recovery");
    }

    /// A base step-back drops the lost phone's own reset, so the laptop's earlier key (which
    /// the phone also held) is in force again: it must wait.
    #[test]
    fn a_step_back_that_restores_an_older_key_keeps_it_waiting() {
        let w = world();
        let mut laptop = member_of(&w, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        let mut phone = w.owner.clone();
        phone.ingest_remote(std::slice::from_ref(&k5));
        let k9 = phone.author_checked(join_key(9)).unwrap();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        m.ingest_remote(&[k5, k9]);
        assert_eq!(m.join_public_text(), Some(key_text(9)), "precondition: the phone's reset is in force");
        hears_of_recovery(&mut m);
        assert!(m.in_recovery() && m.recovery.as_ref().is_some_and(|r| r.of_owner(Some(&keys(OWNER).1))), "precondition: the owner's hold");
        assert!(m.is_member(&keys(MEMBER).1), "precondition: the floor keeps us a member (we answer asks)");
        assert_eq!(m.join_public_text(), Some(key_text(5)), "precondition: the step back put the laptop's K5 in force again");
        assert!(!m.join_key_dropped(&m.authority), "precondition: K5 is no dropped key");
        assert!(m.join_key_waits(), "K5, which the lost phone held and retired, admits during the hold");
    }

    /// A newcomer a lagging member lets in on the pre-loss key during the hold is one the
    /// settling drops (HOL-SEC-235), yet it takes the key the laptop sets during the hold.
    #[test]
    fn a_stale_admission_during_the_hold_takes_no_fresh_key() {
        let w = world();
        let mut laptop = member_of(&w, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        let mut m = member_of(&w, MEMBER, MEMBER_PHONE, true);
        m.ingest_remote(std::slice::from_ref(&k5));
        hears_of_recovery(&mut m);
        assert!(m.in_recovery() && m.join_key_waits(), "precondition: the owner's hold under K5");
        let mut lagging = member_of(&w, MOD, MOD_PHONE, true);
        lagging.ingest_remote(std::slice::from_ref(&k5));
        let trig = m.recovery.as_ref().unwrap().trigger_ms;
        while crate::crdt::hlc::wall_clock_ms() <= trig {
            std::thread::yield_now();
        }
        let ask = super::super::operations::JoinAsk::sign_for_invite(&w.owner.server_id, 1, &key_text(5), &keys(NEWCOMER).0).unwrap();
        let add = lagging.author_checked(P::MemberAdded { peer_id: keys(NEWCOMER).1, display_name: "n".into(), follow: None, ask: Some(ask) }).expect("the lagging member admits on K5");
        m.ingest_remote(std::slice::from_ref(&add));
        assert!(m.is_member(&keys(NEWCOMER).1), "precondition: the fold seats the stale newcomer");
        let k6 = laptop.author_checked(join_key(6)).unwrap();
        m.ingest_remote(std::slice::from_ref(&k6));
        assert!(!m.may_hand(&k6, &keys(NEWCOMER).1), "a newcomer let in on the pre-loss key during the hold takes the key set during it");
    }

    /// HOL-SEC-235, the owner's notice (`api::crdt::invite_links_paused`): shown on the
    /// owner's own replica exactly while the key in force waits, never to anyone else,
    /// and gone once the owner resets the link.
    #[test]
    fn the_paused_invite_notice_shows_only_the_owner_a_key_that_waits() {
        use crate::api::crdt::invite_paused_for as paused;
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        assert!(!paused(&laptop, &owner), "a fresh key: no notice");
        with_owner_cut(&mut laptop, Some(k5.hlc.physical_ms as i64));
        assert!(laptop.join_key_waits() && paused(&laptop, &owner), "the owner sees the key that waits");
        assert!(!paused(&laptop, &member), "nobody but the owner sees it");
        pass(k5.hlc.physical_ms);
        let _ = laptop.author_checked(join_key(6)).unwrap();
        assert!(!paused(&laptop, &owner), "the reset key stands: the notice goes");
        log.push(k5);
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.join_key_waits() && !paused(&m, &member), "a member whose replica pauses the key sees nothing");
    }

    /// HOL-SEC-235 (review, finding 3): the notice also names the gate's other clause, a
    /// key set by a device the owner's roster no longer counts (`link_refusal`), and one
    /// reset clears it.
    #[test]
    fn the_paused_invite_notice_names_a_key_a_cut_off_device_set() {
        use crate::api::crdt::invite_paused_for as paused;
        let owner = keys(OWNER).1;
        let (mut phone, mut log) = baseless_world();
        log.push(phone.author_checked(join_key(9)).unwrap());
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        assert!(!paused(&laptop, &owner), "control: the phone still counts");
        laptop.authority = view_removed();
        assert!(laptop.join_key_dropped(&laptop.authority) && !laptop.join_key_waits(), "precondition: dropped, not waiting");
        assert!(paused(&laptop, &owner), "a key the removed phone set lets nobody in: the owner is told");
        assert_eq!(laptop.invite_reset_due_ms(super::super::hlc::wall_clock_ms()), None, "nothing to wait for");
        let _ = laptop.author_checked(join_key(10)).unwrap();
        assert!(!paused(&laptop, &owner), "the reset key stands");
    }

    /// HOL-SEC-235 (review, finding 2): a recovery dated ahead of our clock would make a
    /// key set now wait forever, so a reset is due only once our clock passes the cut, and
    /// the key set then admits.
    #[test]
    fn an_invite_reset_waits_for_our_clock_to_pass_a_cut_dated_ahead() {
        use crate::api::crdt::invite_paused_for as paused;
        let owner = keys(OWNER).1;
        let (_, log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        let wall = super::super::hlc::wall_clock_ms();
        assert_eq!(laptop.invite_reset_due_ms(wall), None, "control: no cut ahead, a reset is due now");
        let ahead = wall + 9 * 60 * 1000;
        with_owner_cut(&mut laptop, Some(ahead as i64));
        assert!(paused(&laptop, &owner) && k5.hlc.physical_ms <= ahead, "precondition: the key waits");
        assert_eq!(laptop.invite_reset_due_ms(wall), Some(ahead + 1), "held until our clock passes the cut");
        assert_eq!(laptop.invite_reset_due_ms(ahead), Some(ahead + 1), "at the cut itself a key still waits");
        let mut now = laptop.clone();
        let _ = now.author_checked(join_key(6)).unwrap();
        assert!(now.join_key_waits(), "control: a key set before the cut passes would wait");
        let mut uncut = laptop.clone();
        uncut.cut = false;
        assert_eq!(uncut.invite_reset_due_ms(wall), None, "no cut in force: nothing waits");
        let mut later = laptop.clone();
        later.set_hlc(super::super::hlc::Hlc::for_device_at(owner.clone(), &keys(LAPTOP).1, ahead + 1));
        assert_eq!(later.invite_reset_due_ms(wall), None, "a clock that minted past the cut is due now");
        assert_eq!(laptop.invite_reset_due_ms(ahead + 1), None, "a wall past the cut is due now");
        let k7 = later.author_checked(join_key(7)).unwrap();
        assert!(k7.hlc.physical_ms > ahead && !later.join_key_waits() && !paused(&later, &owner), "the key set once the clock passed admits");
    }

    /// HOL-SEC-235, everyone else's notice (`api::crdt::invite_link` on a server we do not
    /// own, tmp7 item 11): a member's replica reads the pause its own join gate holds a key
    /// from before the owner's recovery to, never the owner's notice, and the pause goes
    /// once the owner's reset reaches it.
    #[test]
    fn a_member_replica_reads_the_paused_invite_links_until_the_owner_resets() {
        use crate::api::crdt::invite_paused_for as owner_paused;
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        log.push(k5.clone());
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(!member_paused(&m, &member), "control: no recovery, no notice");
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        assert!(m.join_key_waits() && !m.join_key_dropped(&m.authority), "precondition: the key from before the owner's recovery waits");
        assert!(member_paused(&m, &member), "the member is told the links are paused");
        assert!(!owner_paused(&m, &member), "the owner's notice, with its reset, stays the owner's");
        let mut cut = laptop.clone();
        with_owner_cut(&mut cut, Some(k5.hlc.physical_ms as i64));
        assert!(owner_paused(&cut, &owner) && !member_paused(&cut, &owner), "the owner's own replica shows only the owner's notice");
        pass(m.recovery.as_ref().and_then(|r| r.owner_at).expect("the owner's cut, as this member learned it"));
        m.ingest_remote(std::slice::from_ref(&laptop.author_checked(join_key(6)).unwrap()));
        assert!(!m.join_key_waits() && !member_paused(&m, &member), "the owner's reset key stands: the notice goes");
    }

    /// HOL-SEC-235, everyone else's notice: the gate's other clause, a key set by an owner
    /// device the roster no longer counts (`link_refusal`), pauses the links for members too.
    #[test]
    fn a_member_replica_reads_a_key_a_cut_off_owner_device_set_as_paused() {
        let member = keys(MEMBER).1;
        let (mut phone, mut log) = baseless_world();
        log.push(phone.author_checked(join_key(9)).unwrap());
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert!(!member_paused(&m, &member), "control: the phone still counts");
        m.authority = view_removed();
        assert!(m.join_key_dropped(&m.authority) && !m.join_key_waits(), "precondition: dropped, not waiting");
        assert!(member_paused(&m, &member), "a key the removed phone set lets nobody in: the member is told");
    }

    /// Everyone else's notice as `api::crdt::invite_link` answers it.
    fn member_paused(s: &ServerState, me: &str) -> bool {
        let read = crate::api::crdt::invite_link_read(s, me);
        !read.ours && read.paused
    }

    /// HOL-SEC-235 (t7 review, F3 and F2): with no key in force `link_refusal` refuses every
    /// ask, so the read says paused for the owner and members alike and hands no key; once a
    /// key stands the read hands exactly that key, from the same state that judged it.
    #[test]
    fn no_key_in_force_reads_as_paused_and_a_key_that_admits_is_handed_with_it() {
        use crate::api::crdt::{invite_link_read as read, InviteLinkFfi};
        let (owner, member) = (keys(OWNER).1, keys(MEMBER).1);
        let (_, mut log) = baseless_world();
        let mut laptop = baseless_replica(&log, OWNER, LAPTOP, true);
        assert!(laptop.join_public_text().is_none(), "precondition: no key in force");
        let keyless = InviteLinkFfi { ours: true, paused: true, key: None };
        assert_eq!(read(&laptop, &owner), keyless, "the owner is told, and handed no key");
        let m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert_eq!(read(&m, &member), InviteLinkFfi { ours: false, ..keyless.clone() }, "a member is told, and handed no key");
        let k5 = laptop.author_checked(join_key(5)).unwrap();
        let key = laptop.join_public_text();
        assert!(key.is_some(), "precondition: the key stands");
        assert_eq!(read(&laptop, &owner), InviteLinkFfi { ours: true, paused: false, key: key.clone() }, "the key in force, with the read that judged it");
        log.push(k5);
        let m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        assert_eq!(read(&m, &member), InviteLinkFfi { ours: false, paused: false, key });
        let set_at = laptop.join_secret.as_ref().unwrap().hlc().physical_ms as i64;
        with_owner_cut(&mut laptop, Some(set_at));
        assert_eq!(read(&laptop, &owner), keyless, "a key that waits is never handed out");
    }

    /// `part_a_keeps` (HOL-SEC-260): once a base and its parent both decide an op a part A
    /// hold recorded, the hold still keeps its row, in the plan and at the door alike, so
    /// the record settling finds it.
    #[test]
    fn a_part_a_hold_keeps_its_rows_through_a_floor_advance() {
        let (mut owner, mut log) = baseless_world();
        let ban = log.iter().find(|o| matches!(o.payload, P::MemberBanned { .. })).cloned().expect("the moderator's ban");
        // A pre-ban the owner never hears of: no checkpoint decides it, so the hold stays.
        let mut moderator = baseless_replica(&log, MOD, MOD_PHONE, true);
        log.push(moderator.author_checked(P::MemberBanned { peer_id: keys(19).1, seen: None }).expect("the moderator pre-bans"));
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_mod_only();
        let _ = m.rebuild_now();
        let r = m.recovery.clone().expect("a hold for the moderator's dropped phone");
        assert!(r.keeps_fold() && r.dropped == vec![(keys(MOD).1, keys(MOD_PHONE).1)], "precondition: a part A hold: {:?}", r.dropped);
        assert!(r.keeps(&ban) && r.kept.len() >= 2, "precondition: the hold recorded both of the phone's bans");
        // The owner's phone, which this recovery does not drop, folded the first ban: both
        // its checkpoints carry it.
        let cp0 = checkpoint(&mut owner);
        let rename = owner.author_checked(P::ServerRenamed { new_name: "later".into() }).unwrap();
        let cp1 = checkpoint(&mut owner);
        let later = [cp0.clone(), rename, cp1.clone()];
        m.ingest_remote(&later);
        assert_eq!(base_of(&m), Some(cp1.content_hash()), "precondition: cp1 is the base");
        assert_eq!(m.parent.as_ref().map(|p| p.hash), Some(cp0.content_hash()), "precondition: cp0 is its parent");
        assert!(m.in_recovery(), "precondition: still held");
        let is_ban = |o: &CrdtOp| o.author == ban.author && o.hlc == ban.hlc && o.content_hash() == ban.content_hash();
        let row = |s: &ServerState| s.stored.iter().find(|(o, _)| is_ban(o)).map(|(_, k)| *k);
        let mut control = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        control.ingest_remote(&later);
        assert_eq!(base_of(&control), Some(cp1.content_hash()), "precondition: the control rebases too");
        assert_eq!(row(&control), None, "control: with no hold, an op base and parent both decide leaves no row");
        assert_eq!(row(&m), Some(RowKind::Dormant), "the plan keeps the hold's row");
        let _ = m.rebuild_now();
        assert_eq!(row(&m), Some(RowKind::Dormant), "a rebuild keeps it");
        // With its row gone, the op arriving live meets the door alone.
        m.stored.retain(|(o, _)| !is_ban(o));
        m.op_log_dedup.remove(&(ban.author.clone(), ban.hlc.clone()));
        m.ingest_remote(std::slice::from_ref(&ban));
        assert_eq!(row(&m), Some(RowKind::Dormant), "the door keeps the hold's row");
    }

    /// A member that authored nothing in the server has no entry of its own in a view the
    /// node judges from its store (`refresh_view` keeps only the authority set): MEMBER's
    /// replica of the world, judged that way, hears of the recovery (its round open where it signs).
    fn unauthored_member_in_round(w: &World, signs: bool) -> ServerState {
        let (before, after) = owner_rosters();
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, signs);
        m.authority = view(&before);
        m.ingest_remote(&w.log);
        let source = view(&after);
        m.set_view_source(super::super::verdict::ViewSource(Arc::new(move |_: &ServerState, x: &str| source.entry(x).cloned())));
        hears_of_recovery_in_round(&mut m);
        assert!(m.in_recovery() && m.floor_round_open() == signs, "precondition: the trigger opens a round where we sign");
        assert!(m.authority.entry(&keys(MEMBER).1).is_none(), "precondition: the view holds no entry of ours");
        m
    }

    /// The node's live case (harness sec234b on the VM): a member whose view held no entry
    /// of its own judged its own fresh mark Missing, stepped back with the mark stored
    /// uncounted and stayed out of its own fold until an unrelated rebuild. Its mark is
    /// judged by its own roster, so the floor holds at once.
    #[test]
    fn our_own_floor_mark_counts_when_our_view_held_no_entry_of_ours() {
        let w = world();
        let cp1 = w.cp1.content_hash();
        let mut m = unauthored_member_in_round(&w, true);
        m.end_floor_round(&[]).expect("the round ends");
        assert_eq!(named_by_marks(&m), vec![hex::encode(cp1)], "precondition: our mark names cp1");
        assert!(m.floor_holds() && base_of(&m) == Some(cp1), "our own mark holds the floor on cp1");
        assert!(m.is_member(&keys(MEMBER).1), "we stay in our own fold");
    }

    /// As above, for the mark a recovery loaded after a restart sends.
    #[test]
    fn our_own_mark_after_a_restart_counts_when_our_view_held_no_entry_of_ours() {
        let w = world();
        let cp1 = w.cp1.content_hash();
        let mut m = unauthored_member_in_round(&w, false);
        assert!(marks_of(&m).is_empty() && !m.floor_holds(), "precondition: unsigned, no mark, stepped back");
        let (kp, _, pk) = keys(MEMBER);
        m.set_signer(kp, pk);
        m.set_device_signer(keys(MEMBER_PHONE).0);
        m.mark_after_restart().expect("the mark goes out");
        assert_eq!(named_by_marks(&m), vec![hex::encode(cp1)], "precondition: our mark names cp1");
        assert!(m.floor_holds() && base_of(&m) == Some(cp1), "our own mark holds the floor on cp1");
    }

    /// HOL-SEC-291, the fold's own view rebuild: a round-end fold whose plan takes
    /// checkpoint rosters we did not hold rebuilds the view from the stored authors,
    /// which our fresh mark is not yet among; our entry must survive it.
    #[test]
    fn our_own_floor_mark_counts_in_a_fold_that_takes_new_checkpoint_rosters() {
        let w = world();
        let cp1 = w.cp1.content_hash();
        let mut m = unauthored_member_in_round(&w, true);
        let (before, _) = owner_rosters();
        // Stand-in for a plan whose checkpoint rosters differ from the held ones.
        m.cp_rosters = Arc::new(vec![before]);
        m.end_floor_round(&[]).expect("the round ends");
        assert!(m.floor_holds() && base_of(&m) == Some(cp1), "our own mark holds the floor on cp1 after the fold rebuilt the view");
        assert!(m.is_member(&keys(MEMBER).1), "we stay in our own fold");
    }

    /// HOL-SEC-291, the trigger that opens no round (the base's writers all still count,
    /// here because a settle base we hold no checkpoint of decides): the mark goes out
    /// inside the trigger's fold and is judged by our own entry there.
    #[test]
    fn our_own_mark_at_a_trigger_without_a_round_counts_when_our_view_held_no_entry_of_ours() {
        let w = world();
        let cp1 = w.cp1.content_hash();
        let (before, _) = owner_rosters();
        let mut m = replica(&w.owner.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&before);
        m.ingest_remote(&w.log);
        let source = view(&before);
        m.set_view_source(super::super::verdict::ViewSource(Arc::new(move |_: &ServerState, x: &str| source.entry(x).cloned())));
        m.refresh_view();
        assert!(m.authority.entry(&keys(MEMBER).1).is_none(), "precondition: the view holds no entry of ours");
        assert_eq!(base_of(&m), Some(cp1), "precondition: cp1 is the base");
        m.settle_base = Some([9u8; 32]);
        let _ = m.rebuild_now();
        assert!(m.in_recovery() && !m.floor_round_open(), "precondition: a trigger with no round");
        assert_eq!(named_by_marks(&m), vec![hex::encode(cp1)], "precondition: our mark names cp1");
        assert!(m.floor_holds() && base_of(&m) == Some(cp1), "our own mark holds the floor on cp1");
    }

    // Earlier settlings stay decided; a restart opens no hold for what never folded.

    /// Owner devices beside the phone and the laptop, and one the master key made up.
    const DESK: u8 = 97;
    const TABLET: u8 = 98;
    const MADE_UP: u8 = 99;

    /// The owner's roster naming phone, laptop, desk and tablet, once its phrase kept only `keep`.
    fn roster_keeping(keep: &[u8]) -> Roster {
        let (master, m_id, _) = keys(OWNER);
        let mut r = Roster::genesis(&master, &keys(RECOVERY).0, &keys(PHONE).0, 1_000);
        for d in [LAPTOP, DESK, TABLET] {
            r.add_vouch(sign_vouch(&keys(PHONE).0, &m_id, &r.base(), &keys(d).1));
            r.add_consent(sign_consent(&keys(d).0, &m_id));
        }
        let kept: Vec<String> = keep.iter().map(|d| keys(*d).1).collect();
        r.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(sign_recovery(&master, &keys(RECOVERY).0, 2_000, &kept, false)), None).expect("the phrase statement");
        r
    }

    fn view_keeping(keep: &[u8]) -> Arc<AuthorityView> {
        view(&roster_keeping(keep))
    }

    fn judged(log: &[CrdtOp], tag: u8, device: u8, view: &Arc<AuthorityView>) -> ServerState {
        let sid = &log.first().expect("a log").server_id;
        let mut s = replica(sid, tag, device, true);
        s.authority = view.clone();
        s.ingest_remote(log);
        s
    }

    /// `f`'s settling dropping `dropped` as of `t_ms`, written by `by`: the ops to publish.
    fn settles(f: &mut ServerState, by: u8, dropped: &[u8], t_ms: u64, on: super::super::settle::SettleOn, roster: Roster) -> Vec<CrdtOp> {
        let mut dropped: Vec<String> = dropped.iter().map(|d| keys(*d).1).collect();
        dropped.sort();
        let seen = Default::default();
        let s = super::super::settle::Settling { before: f.authority.clone(), dropped: &dropped, t_ms, seen: &seen, roster, home: None, keys_after_ms: None };
        f.author_settling_on(&keys(OWNER).1, &s, &keys(by).0, &on).expect("the settling").0
    }

    fn settling_of(ops: &[CrdtOp]) -> CrdtOp {
        ops.iter().rev().find(|o| matches!(o.payload, P::ServerCheckpoint { .. })).cloned().expect("a settling checkpoint")
    }

    /// Every op of ours in `log`, as a record of it names them.
    fn record_of(log: &[CrdtOp]) -> super::super::settle::SettleOn {
        super::super::settle::SettleOn::Record(log.iter().filter(|o| o.author == keys(OWNER).1).map(CrdtOp::content_hash).collect())
    }

    fn held_devices(s: &ServerState) -> Vec<String> {
        s.recovery.as_ref().map(|r| r.dropped.iter().map(|(_, d)| d.clone()).collect()).unwrap_or_default()
    }

    /// `s` started again from its saved rows (their classes are not saved) and `saved`, the
    /// state written last; `new_rules` = under a release with other fold rules.
    fn restarted(s: &ServerState, saved: &ServerState, device: (u8, u8), view: &Arc<AuthorityView>, new_rules: bool) -> (ServerState, bool) {
        let rows: Vec<(CrdtOp, Option<u64>)> =
            s.op_log.iter().map(|o| (o.clone(), None)).chain(s.stored.iter().map(|(o, k)| (o.clone(), k.parked_until()))).collect();
        let mut json = serde_json::to_value(saved).unwrap();
        if new_rules {
            let print = json["retained_print"].as_str().expect("a saved print").replacen(&format!("r{}/", super::super::fold::FOLD_RULES), "r0/", 1);
            json["retained_print"] = print.into();
        }
        let mut back: ServerState = serde_json::from_value(json).unwrap();
        let (kp, id, pk) = keys(device.0);
        back.set_hlc(super::super::hlc::Hlc::for_device(id, &keys(device.1).1));
        back.set_signer(kp, pk);
        back.set_device_signer(keys(device.1).0);
        back.authority = view.clone();
        back.first_folds = s.first_folds.clone();
        back.recovery = s.recovery.as_ref().and_then(|r| r.to_json()).and_then(|j| Recovery::from_json(&j)).map(Arc::new);
        let refolded = back.restore_op_log(rows).refolded;
        (back, refolded)
    }

    fn saved(s: &ServerState) -> ServerState {
        s.lean_snapshot()
    }

    /// The baseless world where the desk renamed the server too, the member and the
    /// laptop's replica of it after the phrase kept only the laptop.
    fn two_lost() -> (Vec<CrdtOp>, ServerState, ServerState) {
        let (_, mut log) = baseless_world();
        let mut desk = judged(&log, OWNER, DESK, &view_keeping(&[PHONE, LAPTOP, DESK]));
        log.push(desk.author_checked(P::ServerRenamed { new_name: "desk".into() }).expect("the desk renames"));
        let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view_keeping(&[PHONE, LAPTOP, DESK]));
        m.authority = view_keeping(&[LAPTOP]);
        let _ = m.rebuild_now();
        let (mut phone, mut desk) = (vec![keys(PHONE).1, keys(DESK).1], held_devices(&m));
        phone.sort();
        desk.sort();
        assert_eq!(phone, desk, "precondition: the member holds for both");
        let mut f = judged(&log, OWNER, LAPTOP, &view_keeping(&[LAPTOP]));
        let _ = f.rebuild_now();
        (log, m, f)
    }

    /// Two settlings, each for one lost device: the later names only its own, and what the
    /// earlier decided stays decided, at the owner's device (checkpoints in between and
    /// after, and a restart, change nothing) and at a member that hears both at once. Each
    /// device's posts keep its own settling's date.
    #[test]
    fn a_later_settling_keeps_the_earlier_ones_devices_decided() {
        use super::super::settle::SettleOn;
        let (log, mut m, mut f) = two_lost();
        let me = keys(OWNER).1;
        let mut all = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), roster_keeping(&[LAPTOP]));
        assert_eq!(f.unsettled_devices(&me), vec![keys(DESK).1], "precondition: the desk is still open");
        f.author_checked(P::ServerRenamed { new_name: "between".into() }).expect("the laptop writes");
        all.push(checkpoint(&mut f));
        all.extend(settles(&mut f, LAPTOP, &[DESK], 2_000, SettleOn::OurBase, roster_keeping(&[LAPTOP])));
        let stamp = f.base.as_ref().and_then(|b| b.state.cp_settles.clone()).expect("the later settling is the base");
        assert_eq!((stamp.devices, stamp.t_ms), (vec![keys(DESK).1], 2_000), "it names what it drops, by its own date");
        assert_eq!(f.unsettled_devices(&me), Vec::<String>::new(), "the later settling opens the phone again at the owner's device");
        let windows = f.post_windows();
        let until = |d: u8| windows.get(&(me.clone(), keys(d).1)).copied();
        assert_eq!((until(PHONE), until(DESK)), (Some(1_000), Some(2_000)), "each device keeps its own date");
        // Held by a build up to 0.15.3, whose hold names nothing it stood on.
        let mut older = m.clone();
        let mut r = (**older.recovery.as_ref().unwrap()).clone();
        r.known.clear();
        older.recovery = Some(Arc::new(r));
        older.ingest_remote(&all);
        assert!(!older.in_recovery(), "a hold an older build opened stays after the update");
        m.ingest_remote(&all);
        assert_eq!(held_devices(&m), Vec::<String>::new(), "the member still holds");
        assert!(!m.in_recovery() && m.is_member(&keys(MEMBER).1), "and is a member of the settled state");
        for new_rules in [false, true] {
            let (back, refolded) = restarted(&f, &saved(&f), (OWNER, LAPTOP), &f.authority, new_rules);
            assert!(refolded == new_rules && back.unsettled_devices(&me).is_empty(), "a restart opens the phone again (new rules: {new_rules})");
        }
        f.author_checked(P::ServerRenamed { new_name: "after".into() }).expect("the laptop writes");
        checkpoint(&mut f);
        assert_eq!(f.unsettled_devices(&me), Vec::<String>::new(), "an ordinary checkpoint after both opens the phone again");
    }

    /// A settling standing on a point from before an earlier one does not hold what that
    /// one decided: its device stays open.
    #[test]
    fn a_settling_on_an_older_point_leaves_the_earlier_ones_device_open() {
        use super::super::settle::SettleOn;
        let (log, mut m, mut f) = two_lost();
        let older = checkpoint(&mut f);
        let mut g = f.clone();
        let first = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), roster_keeping(&[LAPTOP]));
        assert!(f.counted_settlings(&keys(OWNER).1, 0).any(|l| l.names(&keys(PHONE).1)), "control: the first settling decides the phone");
        // The later one, on the older point and past the first in generation.
        let on = SettleOn::Witnessed(Box::new(older.clone()));
        let _ = checkpoint(&mut g);
        let later = settles(&mut g, LAPTOP, &[DESK], 2_000, on, roster_keeping(&[LAPTOP]));
        m.ingest_remote(std::slice::from_ref(&older));
        m.ingest_remote(&later);
        assert_eq!(held_devices(&m).len(), 2, "precondition: held for both");
        assert!(m.device_decided(&[], m.base.as_deref(), Some(&keys(OWNER).1), &keys(OWNER).1, &keys(DESK).1, &|_| false), "precondition: the later settling is the member's base");
        m.ingest_remote(&first);
        let on_first = m.base.as_ref().is_some_and(|b| b.hash == settling_of(&first).content_hash());
        let decided = |d: u8| m.device_decided(&[], m.base.as_deref(), Some(&keys(OWNER).1), &keys(OWNER).1, &keys(d).1, &|_| false);
        assert_eq!((decided(PHONE), decided(DESK)), (on_first, !on_first), "only the line the member stands on decides");
        assert!(m.in_recovery(), "one device is open either way: the hold stays");
    }

    /// The stolen phone settled the desk away while it still counted. Dropped since, its
    /// signature decides nothing, on our own line too; a mark of a device we count does.
    #[test]
    fn a_settling_only_a_removed_device_signed_decides_nothing_under_a_later_one() {
        use super::super::settle::SettleOn;
        let (log, mut m, _) = two_lost();
        let me = keys(OWNER).1;
        let mut thief = judged(&log, OWNER, PHONE, &view_keeping(&[PHONE, LAPTOP]));
        let _ = thief.rebuild_now();
        let theirs = settles(&mut thief, PHONE, &[DESK], 1_000, record_of(&log), roster_keeping(&[PHONE, LAPTOP]));
        let mut f = judged(&log, OWNER, LAPTOP, &view_keeping(&[PHONE, LAPTOP]));
        f.ingest_remote(&theirs);
        f.authority = view_keeping(&[LAPTOP]);
        let ours = settles(&mut f, LAPTOP, &[PHONE], 2_000, SettleOn::Witnessed(Box::new(settling_of(&theirs))), roster_keeping(&[LAPTOP]));
        m.ingest_remote(&[theirs, ours].concat());
        assert_eq!(f.unsettled_devices(&me), vec![keys(DESK).1], "the owner's device takes the thief's word for the desk");
        assert_eq!(held_devices(&m).len(), 2, "the member's hold ends on the thief's word");
        let stamp = f.co_sign_stamps(&keys(PHONE).1, &keys(LAPTOP).1, None).pop().expect("the thief's mark is held");
        let (sign, _) = f.author_settle_sign(&stamp, &keys(LAPTOP).0).expect("co-signed");
        m.ingest_remote(std::slice::from_ref(&sign));
        assert!(f.unsettled_devices(&me).is_empty() && !m.in_recovery(), "a mark a counted device signed decides the desk");
    }

    /// After the settling, an op of a device made up since, one the settled base already
    /// decides, is stored unfolded. A restart that folds again reads it as such: no hold,
    /// also when the state on disk is older than the rows.
    #[test]
    fn a_restart_opens_no_hold_for_a_device_that_never_folded() {
        let (_, log) = baseless_world();
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_after(false);
        let _ = m.rebuild_now();
        let held = saved(&m);
        let mut f = baseless_replica(&log, OWNER, LAPTOP, true);
        f.authority = view_after(false);
        let _ = f.rebuild_now();
        let minted = baseless_replica(&log, OWNER, MADE_UP, true).create_op(join_key(9));
        pass(minted.hlc.physical_ms);
        let settling = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), owner_rosters().1);
        m.ingest_remote(&settling);
        m.ingest_remote(std::slice::from_ref(&minted));
        assert!(!m.in_recovery() && m.is_member(&keys(MEMBER).1), "precondition: settled");
        assert_eq!(m.stored.iter().find(|(o, _)| o.hlc == minted.hlc).map(|(_, k)| *k), Some(RowKind::Dormant), "precondition: stored, never folded");
        for (what, state) in [("the state of the rows", saved(&m)), ("an older state", held)] {
            let (back, refolded) = restarted(&m, &state, (MEMBER, MEMBER_PHONE), &m.authority, true);
            assert!(refolded, "precondition: the start folds again");
            assert_eq!(held_devices(&back), Vec::<String>::new(), "a made-up device opened a hold ({what})");
        }
        // The rows of a build that dated no first fold: the saved state names the base.
        let mut undated = m.clone();
        undated.first_folds = Default::default();
        let (back, _) = restarted(&undated, &saved(&m), (MEMBER, MEMBER_PHONE), &m.authority, true);
        assert_eq!(held_devices(&back), Vec::<String>::new(), "a made-up device opened a hold with no first fold dated");
    }

    /// A hold in force survives any restart unchanged, one under new fold rules too, and a
    /// made-up device's stored row never grows it.
    #[test]
    fn a_hold_survives_a_restart_under_new_fold_rules_and_never_grows() {
        let (log, _, _) = two_lost();
        // The desk's checkpoint decides everything so far; the phone and the desk write on.
        let all = view_keeping(&[PHONE, LAPTOP, DESK]);
        let mut laptop = judged(&log, OWNER, LAPTOP, &all);
        let minted = baseless_replica(&log, OWNER, MADE_UP, true).create_op(P::ServerRenamed { new_name: "minted".into() });
        pass(minted.hlc.physical_ms);
        let renamed = laptop.author_checked(P::ServerRenamed { new_name: "laptop".into() }).expect("the laptop renames");
        let cp = checkpoint(&mut laptop);
        let mut m = judged(&log, MEMBER, MEMBER_PHONE, &all);
        m.ingest_remote(&[renamed, cp]);
        let mut phone = m.clone();
        let (kp, id, pk) = keys(OWNER);
        phone.set_hlc(super::super::hlc::Hlc::for_device(id, &keys(PHONE).1));
        phone.set_signer(kp, pk);
        phone.set_device_signer(keys(PHONE).0);
        let admitted = admit(&mut phone, 40);
        m.ingest_remote(std::slice::from_ref(&admitted));
        assert!(m.base.is_some() && m.is_member(&keys(40).1), "precondition: the phone's admission folds above the base");
        let before = m.clone();
        let after = view_keeping(&[LAPTOP]);
        let mut rows = m.clone();
        rows.ingest_remote(std::slice::from_ref(&minted));
        assert_eq!(rows.stored.iter().find(|(o, _)| o.hlc == minted.hlc).map(|(_, k)| *k), Some(RowKind::Dormant), "precondition: stored, never folded");
        // The recovery reached this device while it was stopped.
        let (opened, _) = restarted(&rows, &saved(&before), (MEMBER, MEMBER_PHONE), &after, true);
        assert_eq!(held_devices(&opened), vec![keys(PHONE).1], "held for the phone alone, whose op folded above the base");
        assert!(opened.is_member(&keys(40).1), "whom it admitted keeps its place");
        m = rows;
        // Held live, then restarted.
        m.authority = after.clone();
        let _ = m.rebuild_now();
        assert_eq!(held_devices(&m), vec![keys(PHONE).1], "precondition: held live");
        let kept = m.recovery.as_ref().map(|r| (r.dropped.clone(), r.kept.clone()));
        for new_rules in [false, true] {
            let (back, refolded) = restarted(&m, &saved(&m), (MEMBER, MEMBER_PHONE), &after, new_rules);
            assert_eq!(refolded, new_rules, "precondition");
            assert_eq!(back.recovery.as_ref().map(|r| (r.dropped.clone(), r.kept.clone())), kept, "the hold changed (new rules: {new_rules})");
            assert!(back.is_member(&keys(40).1), "whom the phone admitted keeps its place");
        }
    }

    /// Rows that never fold (a member's floor mark, an owner device's settle signature)
    /// open no hold for their writer at a restart.
    #[test]
    fn a_restart_opens_no_hold_for_the_writer_of_a_mark() {
        // A floor mark of the moderator's phone, stored by the owner's laptop.
        let w = world();
        let mut marked = member_of(&w, MOD, MOD_PHONE, true);
        hears_of_recovery(&mut marked);
        let mark = marks_of(&marked).pop().cloned().expect("the moderator's mark");
        let (_, after) = owner_rosters();
        let mut laptop = member_of(&w, OWNER, LAPTOP, true);
        laptop.authority = view(&after);
        let _ = laptop.rebuild_now();
        laptop.ingest_remote(std::slice::from_ref(&mark));
        assert_eq!(marks_of(&laptop).len(), 1, "precondition: the mark is stored");
        let mut dropped = (*view(&after)).clone();
        dropped.insert(keys(MOD).1, view_mod_only().entry(&keys(MOD).1).cloned().unwrap());
        let (back, _) = restarted(&laptop, &saved(&laptop), (OWNER, LAPTOP), &Arc::new(dropped), true);
        assert_eq!(held_devices(&back), Vec::<String>::new(), "a floor mark opened a hold for its writer");
        // The laptop's settle signature, the desk's checkpoint on that settling the base.
        let (log, mut m, _) = two_lost();
        let both = view_keeping(&[LAPTOP, DESK]);
        let mut f = judged(&log, OWNER, LAPTOP, &both);
        let _ = f.rebuild_now();
        let settling = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), roster_keeping(&[LAPTOP, DESK]));
        let mut desk = judged(&log, OWNER, DESK, &both);
        desk.ingest_remote(&settling);
        let next = checkpoint(&mut desk);
        m.authority = both.clone();
        let _ = m.rebuild_now();
        m.ingest_remote(&settling);
        m.ingest_remote(std::slice::from_ref(&next));
        assert!(!m.in_recovery() && m.base.as_ref().is_some_and(|b| b.hash == next.content_hash()), "precondition: settled, on the desk's checkpoint");
        m.op_log.retain(|o| !matches!(o.payload, P::JoinKeySet { .. }));
        let (back, _) = restarted(&m, &saved(&m), (MEMBER, MEMBER_PHONE), &view_keeping(&[DESK]), true);
        assert_eq!(held_devices(&back), Vec::<String>::new(), "a settle signature or an old checkpoint opened a hold for its writer");
    }

    // What a restore left out: the owner names it once more.

    /// The laptop settles as 0.15.3 did, naming the phone and leaving the desk out: the
    /// member holds on and the laptop owes. What a further settling names is exactly the
    /// desk, and it ends both; nothing is missing before a settling, under another
    /// recovery or once it is written.
    #[test]
    fn a_further_settling_names_the_device_a_restore_left_out() {
        let (log, mut m, mut f) = two_lost();
        let me = keys(OWNER).1;
        let kept = roster_keeping(&[LAPTOP]);
        assert_eq!(f.settling_gaps(&me, &kept.base(), false, &|_| None), None, "before any settling the restore names what it drops");
        m.ingest_remote(&settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), kept.clone()));
        assert_eq!(held_devices(&m).len(), 2, "precondition: the member holds on, as with the shipped rule");
        assert_eq!(f.settling_gaps(&me, "another recovery", false, &|_| None), None, "a settling of an earlier recovery is no word on this one's devices");
        assert_eq!(f.settling_gaps(&me, "another recovery", true, &|_| None), Some((vec![keys(DESK).1], 1_000)), "unless this device wrote that one's settling itself");
        assert_eq!(f.settling_gaps(&keys(MEMBER).1, &kept.base(), false, &|_| None), None, "a server we do not own");
        // The desk's op in no row but in memory: a member may still have folded it.
        let mut in_memory = f.clone();
        let of_desk = |o: &CrdtOp| o.proven_device() == Some(keys(DESK).1.as_str());
        let op = log.iter().find(|o| of_desk(o)).cloned().unwrap();
        in_memory.stored.retain(|(o, _)| !of_desk(o));
        in_memory.op_log.retain(|o| !of_desk(o));
        assert_eq!(in_memory.settling_gaps(&me, &kept.base(), false, &|_| None), None, "control: nothing held proves the desk");
        in_memory.held.push((op, std::time::Instant::now()));
        assert!(!in_memory.settle_owed(&me), "precondition: held in memory only");
        assert_eq!(in_memory.settling_gaps(&me, &kept.base(), false, &|_| None), Some((vec![keys(DESK).1], 1_000)), "an op held in memory names its device");
        assert_eq!(f.settling_gaps(&me, &kept.base(), false, &|_| None), Some((vec![keys(DESK).1], 1_000)), "the desk alone, by the settling's own date");
        let on = super::super::settle::SettleOn::OurBase;
        let before = (f.name.read().clone(), f.members.len());
        let further = settles(&mut f, LAPTOP, &[DESK], 1_000, on, kept.clone());
        assert_eq!((f.name.read().clone(), f.members.len()), before, "the further settling changed the server");
        let named = f.base.as_ref().and_then(|b| b.state.cp_settles.clone()).map(|s| s.devices);
        assert_eq!(named, Some(vec![keys(DESK).1]), "the stamp names what this one drops");
        assert_eq!(f.settling_gaps(&me, &kept.base(), false, &|_| None), None, "nothing is missing any more");
        m.ingest_remote(&further);
        assert!(!m.in_recovery() && !f.settle_owed(&me), "both ends are free");
    }

    /// A device the settling's own roster still counted was removed later: its removal
    /// settles it, by the date the person gave, never a further settling.
    #[test]
    fn a_device_removed_after_the_settling_is_no_gap() {
        let (log, _, _) = two_lost();
        let me = keys(OWNER).1;
        let mut r = roster_keeping(&[LAPTOP, DESK]);
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), r.clone());
        let base = r.base();
        r.add_removal(sign_removal(&keys(LAPTOP).0, &me, &base, &keys(DESK).1, &[]));
        f.authority = view(&r);
        let _ = f.rebuild_now();
        assert!(f.settle_owed(&me), "the desk waits for its own settling");
        for finished in [false, true] {
            assert_eq!(f.settling_gaps(&me, &r.base(), finished, &|_| None), None, "a further settling took the place of the removal's own");
        }
    }

    /// A device removed before the settling, which left it out all the same, is a gap once
    /// our base decides all it did: until then its remover may still have a settling to write.
    #[test]
    fn a_device_removed_before_the_settling_and_left_out_is_a_gap() {
        let (log, _, _) = two_lost();
        let me = keys(OWNER).1;
        let mut r = roster_keeping(&[LAPTOP, DESK]);
        r.add_removal(sign_removal(&keys(LAPTOP).0, &me, &r.base(), &keys(DESK).1, &[]));
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        let mut open = f.clone();
        settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), r.clone());
        assert_eq!(f.settling_gaps(&me, &r.base(), false, &|_| None), Some((vec![keys(DESK).1], 1_000)), "left out by the settling that should have named it");
        let without = record_of(&log[..log.len() - 1]);
        settles(&mut open, LAPTOP, &[PHONE], 1_000, without, r.clone());
        assert!(open.held_ops().any(|o| o.proven_device() == Some(keys(DESK).1.as_str())), "precondition: the desk's rename is held, in no base");
        assert_eq!(open.settling_gaps(&me, &r.base(), false, &|_| None), None, "work of the desk a member may keep would fall out");
    }

    /// Two of the owner's devices write the further settling at once: every replica ends
    /// on one of them, nothing left to name or merge.
    #[test]
    fn two_further_settlings_at_once_end_in_one_state() {
        let (_, mut log) = baseless_world();
        let mut desk = judged(&log, OWNER, DESK, &view_keeping(&[PHONE, LAPTOP, DESK]));
        log.push(desk.author_checked(P::ServerRenamed { new_name: "desk".into() }).expect("the desk renames"));
        let me = keys(OWNER).1;
        let (kept, after) = (roster_keeping(&[LAPTOP, TABLET]), view_keeping(&[LAPTOP, TABLET]));
        let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view_keeping(&[PHONE, LAPTOP, DESK]));
        m.authority = after.clone();
        let _ = m.rebuild_now();
        let mut f = judged(&log, OWNER, LAPTOP, &after);
        let first = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&log), kept.clone());
        let mut g = judged(&log, OWNER, TABLET, &after);
        g.ingest_remote(&first);
        m.ingest_remote(&first);
        let mut out = Vec::new();
        for (s, by) in [(&mut f, LAPTOP), (&mut g, TABLET)] {
            let (gaps, t) = s.settling_gaps(&me, &kept.base(), false, &|_| None).expect("the desk is missing");
            assert_eq!(gaps, vec![keys(DESK).1]);
            let on = super::super::settle::SettleOn::OurBase;
            out.push(settles(s, by, &[DESK], t, on, kept.clone()));
        }
        assert_ne!(settling_of(&out[0]).content_hash(), settling_of(&out[1]).content_hash(), "precondition: two checkpoints");
        g.ingest_remote(&out[0]);
        f.ingest_remote(&out[1]);
        m.ingest_remote(&[out[1].clone(), out[0].clone()].concat());
        assert!(base_of(&f) == base_of(&g) && base_of(&g) == base_of(&m) && base_of(&f).is_some(), "one base");
        for s in [&f, &g] {
            assert!(!s.settle_owed(&me) && s.settling_gaps(&me, &kept.base(), false, &|_| None).is_none() && s.merged_settling().is_none(), "nothing left to write");
        }
        assert!(!m.in_recovery(), "the member's hold ends");
    }

    /// The phone that founded the server was retired the ordinary way. Two checkpoints on,
    /// the retire leaves the log while the founding op stays: we owe nothing, since the
    /// base's writer says it is decided. A removed device's word decides nothing.
    #[test]
    fn a_retired_device_whose_retire_was_compacted_owes_no_settling() {
        let (_, log) = baseless_world();
        let me = keys(OWNER).1;
        let mut f = baseless_replica(&log, OWNER, LAPTOP, true);
        for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
            f.author_checked(p).expect("the retire");
        }
        f.authority = view_removed();
        let _ = f.rebuild_now();
        assert!(!f.settle_owed(&me), "precondition: the retire is held");
        for i in 0..2 {
            f.author_checked(P::ServerRenamed { new_name: format!("n{i}") }).expect("the laptop writes");
            checkpoint(&mut f);
        }
        let retire = |o: &CrdtOp| matches!(o.payload, P::DeviceRetired { .. });
        assert!(f.stored.iter().any(|(o, k)| retire(o) && *k == RowKind::Own), "precondition: the retire is one of our own rows, kept 30 days");
        f.stored.retain(|(o, _)| !retire(o));
        assert!(f.op_log.iter().any(|o| o.proven_device() == Some(keys(PHONE).1.as_str())), "precondition: the phone's founding op stays");
        assert!(!f.settle_owed(&me), "we owe a settling for a device we retired: no checkpoint and no leaf ever again");
        // A device of ours that never saw the retire reads the base alone.
        f.owner_mark = Default::default();
        assert!(!f.settle_owed(&me), "a device linked since owes a settling for the retired phone");
        let mut thief = f.clone();
        let mut b = (**thief.base.as_ref().unwrap()).clone();
        let mut st = (*b.state).clone();
        assert!(!st.cp_posts_until.is_empty() && !st.cp_endorsed.is_empty(), "precondition: its window and endorsement ride on, unsigned");
        st.cp_decided.iter_mut().for_each(|w| w.on = vec![keys(PHONE).1]);
        b.state = Arc::new(st);
        thief.base = Some(Box::new(b));
        assert!(thief.settle_owed(&me), "a removed device's word for itself decides what we owe");
    }

    /// The founding op kept beside the one the fold founds on (another device of the owner
    /// signed it) never folded: it opens no hold for its writer at a restart.
    #[test]
    fn a_restart_opens_no_hold_for_the_writer_of_a_spare_founding_op() {
        let all = view_keeping(&[PHONE, LAPTOP, DESK]);
        let r_pub = owner_rosters().0.r_pub;
        let (master, m_id, pk) = keys(OWNER);
        let (phone, phone_id, _) = keys(PHONE);
        let (mut owner, _) = ServerState::found_on("s1".into(), m_id, Founder { device_peer_id: &phone_id, device: Some(&phone), r_pub: Some(&r_pub) }, master, pk);
        owner.authority = all.clone();
        let founding = owner.op_log[0].clone();
        pass(founding.hlc.physical_ms);
        let spare = replica(&owner.server_id, OWNER, DESK, true).create_op(founding.payload.clone());
        pass(spare.hlc.physical_ms);
        admit(&mut owner, MEMBER);
        let mut m = judged(&owner.op_log, MEMBER, MEMBER_PHONE, &all);
        m.ingest_remote(std::slice::from_ref(&spare));
        let _ = m.rebuild_now();
        assert_eq!(m.stored.iter().find(|(o, _)| o.hlc == spare.hlc).map(|(_, k)| *k), Some(RowKind::Dormant), "precondition: kept beside the one founded on");
        let (back, _) = restarted(&m, &saved(&m), (MEMBER, MEMBER_PHONE), &view_keeping(&[PHONE, LAPTOP]), true);
        assert_eq!(held_devices(&back), Vec::<String>::new(), "a founding op that never folded opened a hold");
    }

    /// Two settlings at once after an earlier one: the merge drops what the two name, by
    /// their own earlier T. The phone, settled before both, is no part of it: what it did
    /// after its own date never comes back.
    #[test]
    fn a_merge_of_two_settlings_takes_nothing_back_in_from_an_earlier_ones_device() {
        use super::super::settle::SettleOn;
        let me = keys(OWNER).1;
        let (all, after_phone) = (view_keeping(&[PHONE, LAPTOP, DESK, TABLET]), view_keeping(&[LAPTOP, DESK, TABLET]));
        let (_, mut log) = baseless_world();
        let mut phone = judged(&log, OWNER, PHONE, &all);
        let late = phone.author_checked(P::ServerRenamed { new_name: "thief".into() }).expect("the phone renames after its T");
        log.push(late.clone());
        let mut f = judged(&log, OWNER, LAPTOP, &all);
        f.authority = after_phone.clone();
        let _ = f.rebuild_now();
        let honest: Vec<CrdtOp> = log.iter().filter(|o| o.hlc != late.hlc).cloned().collect();
        let first = settles(&mut f, LAPTOP, &[PHONE], 1_000, record_of(&honest), roster_keeping(&[LAPTOP, DESK, TABLET]));
        let mut g = judged(&log, OWNER, LAPTOP, &after_phone);
        g.ingest_remote(&first);
        let last = view_keeping(&[LAPTOP]);
        for s in [&mut f, &mut g] {
            s.authority = last.clone();
            let _ = s.rebuild_now();
        }
        // Which of the two wins is their ids' order: take a pair where ours does.
        let pair = |t: u64, theirs: u8| {
            let (mut f, mut g) = (f.clone(), g.clone());
            let ours = settles(&mut f, LAPTOP, &[DESK], 5_000, SettleOn::Rollback, roster_keeping(&[LAPTOP]));
            f.ingest_remote(&settles(&mut g, LAPTOP, &[theirs], t, SettleOn::Rollback, roster_keeping(&[LAPTOP])));
            (base_of(&f) == Some(settling_of(&ours).content_hash())).then_some(f)
        };
        let only_phone = (7_000..8_000).find_map(|t| pair(t, PHONE)).expect("a pair where ours wins");
        assert!(!only_phone.rival_settles.is_empty(), "precondition: the rival drops the phone again");
        assert_eq!(only_phone.merged_settling(), None, "a merge for a device an earlier settling dropped");
        let mut f = (6_000..7_000).find_map(|t| pair(t, TABLET)).expect("a pair where ours wins");
        assert!(!f.rival_settles.is_empty(), "precondition: the other is its rival");
        let (devices, t) = f.merged_settling().expect("a merge is due");
        let mut want = vec![keys(DESK).1, keys(TABLET).1];
        want.sort();
        assert_eq!((devices.clone(), t), (want, 5_000), "the two's own devices, by the earlier of their dates");
        let mut again = f.clone();
        again.authority = view_keeping(&[LAPTOP, DESK]);
        assert_eq!(again.merged_settling().map(|(d, _)| d), Some(vec![keys(TABLET).1]), "a device we count again is merged away");
        let seen: super::super::settle::SeenAt = f.held_ops().map(|o| ((o.author.clone(), o.hlc.physical_ms, o.hlc.counter), 500)).collect();
        let s = super::super::settle::Settling { before: f.view_counting(&me, &devices), dropped: &devices, t_ms: t, seen: &seen, roster: roster_keeping(&[LAPTOP]), home: None, keys_after_ms: None };
        f.author_settling_on(&me, &s, &keys(LAPTOP).0, &SettleOn::Rollback).expect("the merge");
        assert_ne!(f.name.read(), "thief", "what the phone did after its date is back");
        assert!(f.unsettled_devices(&me).is_empty() && f.merged_settling().is_none(), "one state, nothing left to merge");
    }
}
