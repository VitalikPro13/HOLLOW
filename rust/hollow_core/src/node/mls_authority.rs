//! Who may change an MLS group, judged by every receiver: design D in
//! `reports/shipped/security/audit/design_D_mls_authority.md`. The committer plans its
//! own commits with the same rules, so an honest coordinator never builds a commit
//! that honest members refuse.

use crate::crdt::hold::Hold;
use crate::crdt::server_state::ServerState;
use crate::crypto::{CommitFacts, LeafIdentity, LeafView, MlsManager, Verdict, WelcomeFacts};

/// Whose rules a group follows.
pub(crate) enum GroupRules<'a> {
    /// A server group, or one of its channel subgroups, judged by our CRDT view.
    Server { state: &'a ServerState, channel: Option<&'a str> },
    /// A meeting has no CRDT: its host, the master its id names, admits and commits.
    /// `None` when nobody has proven to be the host.
    Meeting { host: Option<&'a str> },
}

impl GroupRules<'_> {
    /// Hold unless `master` is a current, unbanned member who can see a subgroup's
    /// channel: our view may simply not have caught up with a join or a role change.
    /// During a recovery (8.8) a new seat also takes the hold's SEAT.
    pub(crate) fn membership(&self, master: &str, what: &str) -> Verdict {
        self.judged(master, what, Hold::Seat)
    }

    /// [`Self::membership`] for an existing seat, a committer or a Welcome's sender:
    /// during a recovery the hold's KEEP also counts (8.8 class 1).
    pub(crate) fn keeps(&self, master: &str, what: &str) -> Verdict {
        self.judged(master, what, Hold::Keep)
    }

    fn judged(&self, master: &str, what: &str, need: Hold) -> Verdict {
        match self {
            GroupRules::Meeting { .. } => Verdict::Accept,
            GroupRules::Server { state, channel } => {
                let fold = if !state.members.contains_key(master) || state.is_banned(master) {
                    Verdict::Hold(format!("{what} {master} is not a member here"))
                } else if channel.is_some_and(|c| !state.can_see_channel(master, c)) {
                    Verdict::Hold(format!("{what} {master} cannot see this channel"))
                } else {
                    Verdict::Accept
                };
                if fold != Verdict::Accept && state.recovery_hold(*channel, master) >= need {
                    return Verdict::Accept;
                }
                fold
            }
        }
    }
}

/// A leaf that holds no seat whatever its certificate says: a revoked device, or one
/// its master's roster does not admit (design ID-1: the master key alone certifies
/// nothing). Meetings judge every device they attribute to a master by it.
pub(crate) fn refused(leaf: &LeafIdentity) -> bool {
    super::resolver::is_revoked(&leaf.device) || super::resolver::disowns(&leaf.master, &leaf.device)
}

/// What a server's view says of a leaf whose master no roster we hold places (a joiner
/// meets co-members only there until its Welcome): `Some(true)` for a device it
/// removed, `Some(false)` for one it does not count yet, `None` where it judges nothing.
fn view_refusal(rules: &GroupRules, leaf: &LeafIdentity) -> Option<bool> {
    let GroupRules::Server { state, .. } = rules else { return None };
    if super::resolver::holds_roster_of(&leaf.master) {
        return None;
    }
    let auth = state.authority.entry(&leaf.master)?.auth.as_ref()?;
    if auth.counts(&leaf.device) {
        return None;
    }
    Some(auth.removed.contains_key(&leaf.device))
}

/// A [`refused`] leaf that roster news may still seat: neither a removed device nor a
/// master id, only one our copy of its master's roster does not list yet. A device
/// just linked reaches a co-member's roster before ours (F1, wave md).
fn may_be_placed_later(leaf: &LeafIdentity) -> bool {
    leaf.device != leaf.master && !super::resolver::is_revoked(&leaf.device)
}

/// A commit may remove a leaf of the committer's own identity, an unbound leaf, a
/// non-member's, a revoked device's, or one the same commit repairs.
fn removable(leaf: &LeafView, committer: &LeafIdentity, facts: &CommitFacts, rules: &GroupRules) -> bool {
    let Some(target) = leaf.bound() else { return true };
    target.master == committer.master
        || refused(target)
        || rules.keeps(&target.master, "") != Verdict::Accept
        || repairs(&target.device, facts)
}

/// Every member has seen each KeyPackage that seated a leaf, so a re-add of `device`
/// repairs it only with a KeyPackage minted for this group after the one it replaces.
fn repairs(device: &str, facts: &CommitFacts) -> bool {
    facts
        .add_minted
        .get(device)
        .is_some_and(|added| facts.remove_minted.get(device).is_none_or(|removed| added > removed))
}

/// The ruling on a received commit, before it is merged.
pub(crate) fn commit_verdict(facts: &CommitFacts, rules: &GroupRules) -> Verdict {
    let Some(committer) = &facts.committer else {
        return Verdict::Refuse("not committed by a member leaf".into());
    };
    if facts.other_proposals {
        return Verdict::Refuse("carries a proposal other than add or remove".into());
    }
    if let Some(leaf) = facts.adds.iter().find(|l| l.bound().is_none()) {
        return Verdict::Refuse(format!("adds unbound leaf {}", leaf.id()));
    }
    let committer = match (committer, &facts.path_leaf) {
        (_, Some(LeafView::Unbound(raw))) => {
            return Verdict::Refuse(format!("replaces the committer's leaf with unbound {raw}"));
        }
        (LeafView::Bound(before), Some(LeafView::Bound(after))) if before != after => {
            return Verdict::Refuse(format!("committer {} turns into {}", before.device, after.device));
        }
        // An unbound leaf never commits, not even to bind itself; a bound member repairs it.
        (LeafView::Unbound(raw), _) => {
            return Verdict::Refuse(format!("committed by unbound leaf {raw}"));
        }
        (LeafView::Bound(identity), _) => identity,
    };
    // The epoch-rate rule (AR-27) first: it reads only the tree and the commit, so every
    // member rules alike, before any rule that waits on our own view.
    if let GroupRules::Server { state, .. } = rules
        && !facts.tree.is_empty()
    {
        let adds: Vec<LeafIdentity> = facts.adds.iter().filter_map(LeafView::bound).cloned().collect();
        let input = crate::crypto::mls_rate::RateInput {
            epoch: facts.epoch,
            leaves: &facts.tree,
            committer,
            adds: &adds,
            removes: &facts.removes,
            no_proposals: facts.no_proposals,
        };
        let is_owner = |m: &str| super::crypto_handler::is_anchor_owner(state, m);
        if let Some(why) = crate::crypto::mls_rate::rate_refusal(&input, facts.path_tally.as_ref().map(Option::as_ref), is_owner) {
            return Verdict::Refuse(format!("epoch rate: {why}"));
        }
    }
    // The standing ratchet (design g13w2-f §3): an anchored server's groups take no leaf
    // without the tally capability, the owner's included, so no pre-0.13 leaf joins one.
    if let GroupRules::Server { state, .. } = rules
        && super::standing::ratchet_on(state, &facts.tree)
        && let Some(leaf) = facts
            .undeclared
            .iter()
            .find(|l| !l.bound().is_some_and(|b| super::standing::ratchet_exempts(state, &b.master)))
    {
        return Verdict::Refuse(format!("writes leaf {} without the tally capability", leaf.id()));
    }
    if refused(committer) {
        return Verdict::Refuse(format!("committed by revoked or disowned device {}", committer.device));
    }
    // A meeting never holds: it has no roster view of ours to wait for.
    let meeting = matches!(rules, GroupRules::Meeting { .. });
    let refused_for_good = |a: &&LeafIdentity| refused(a) && (meeting || !may_be_placed_later(a));
    if let Some(add) = facts.adds.iter().filter_map(LeafView::bound).find(refused_for_good) {
        return Verdict::Refuse(format!("adds revoked or disowned device {}", add.device));
    }
    if let GroupRules::Meeting { host } = rules {
        return if *host == Some(committer.master.as_str()) {
            Verdict::Accept
        } else {
            Verdict::Refuse("committer is not the meeting's host".into())
        };
    }
    if let hold @ Verdict::Hold(_) = rules.keeps(&committer.master, "committer") {
        return hold;
    }
    for add in facts.adds.iter().filter_map(LeafView::bound) {
        if let hold @ Verdict::Hold(_) = rules.membership(&add.master, "added leaf") {
            return hold;
        }
    }
    if let Some(add) = facts.adds.iter().filter_map(LeafView::bound).find(|a| refused(a)) {
        return Verdict::Hold(format!("adds device {} its master's roster here does not place yet", add.device));
    }
    if let Some(leaf) = facts.removes.iter().find(|l| !removable(l, committer, facts, rules)) {
        return Verdict::Hold(format!("removes {} while still a member", leaf.id()));
    }
    Verdict::Accept
}

/// The ruling on a received Welcome, before it replaces anything. `asked` says we
/// requested a leaf in this group recently (for a meeting: a knock is pending).
pub(crate) fn welcome_verdict(facts: &WelcomeFacts, rules: &GroupRules, asked: bool) -> Verdict {
    if !facts.group_id_matches {
        return Verdict::Refuse("names another group".into());
    }
    if !facts.own_leaf_is_ours {
        return Verdict::Refuse("our leaf in it is not this device".into());
    }
    if let Some(leaf) = facts.leaves.iter().find(|l| l.bound().is_none()) {
        return Verdict::Refuse(format!("holds unbound leaf {}", leaf.id()));
    }
    // As for a commit's add: a device only our roster does not place yet waits.
    let meeting = matches!(rules, GroupRules::Meeting { .. });
    let refused_for_good =
        |l: &&LeafIdentity| (refused(l) && (meeting || !may_be_placed_later(l))) || view_refusal(rules, l) == Some(true);
    if let Some(leaf) = facts.leaves.iter().filter_map(LeafView::bound).find(refused_for_good) {
        return Verdict::Refuse(format!("holds revoked or disowned device {}", leaf.device));
    }
    if facts.replaces && !asked {
        return Verdict::Refuse("would replace our group, and we asked for nothing".into());
    }
    let Some(sender) = facts.sender.bound() else {
        return Verdict::Refuse("sent by an unbound leaf".into());
    };
    match rules {
        GroupRules::Meeting { .. } if !asked => Verdict::Refuse("no knock of ours is pending".into()),
        GroupRules::Meeting { host: Some(host) } if sender.master == *host => Verdict::Accept,
        GroupRules::Meeting { .. } => Verdict::Refuse("not sent by the meeting's host".into()),
        GroupRules::Server { .. } => {
            if let hold @ Verdict::Hold(_) = rules.keeps(&sender.master, "sender") {
                return hold;
            }
            // Every leaf, not only the sender's: whoever it seats reads what we post there.
            // Our view may lag a member newer than it, so this holds and is judged again.
            for leaf in facts.leaves.iter().filter_map(LeafView::bound) {
                if let hold @ Verdict::Hold(_) = rules.membership(&leaf.master, "leaf") {
                    return hold;
                }
            }
            if let Some(leaf) = facts.leaves.iter().filter_map(LeafView::bound).find(|l| refused(l) || view_refusal(rules, l).is_some()) {
                return Verdict::Hold(format!("holds device {} its master's roster here does not place yet", leaf.device));
            }
            Verdict::Accept
        }
    }
}

/// Why a Welcome from the device that sealed its frame is turned away before it is
/// staged: staging spends the KeyPackage it names, so whoever saw that KeyPackage must
/// not get that far. A meeting's counts only from the host device its proof binds while
/// we knock; a server's never from a device the roster refuses (a joiner cannot place
/// co-members' devices yet, so membership is judged once the Welcome names its sender).
pub(crate) fn welcome_sender_refusal(
    server_id: &str,
    conf_host: Option<&super::types::ConfHost>,
    sender: &str,
) -> Option<String> {
    if let Some(conf_id) = super::conference::conf_id_from_sid(server_id) {
        return super::conference::welcome_host(conf_id, sender, conf_host)
            .is_none()
            .then(|| "not the meeting's host, or no knock of ours is pending".to_string());
    }
    let device = LeafIdentity { device: sender.to_string(), master: super::resolver::resolve(sender) };
    refused(&device).then(|| "a revoked or disowned device".to_string())
}

/// Whether a serialised KeyPackage declares the tally capability.
pub(crate) type KeyPackageDeclares<'a> = dyn Fn(&[u8]) -> bool + 'a;

/// The committer's side: which queued removals and adds go into one commit. An add
/// needs a bound KeyPackage for the device it was queued under, from a current
/// member; a current member's leaf is removed only alongside a re-add of its device
/// with a KeyPackage `minted_for_group` dates after `leaf_minted`'s.
#[allow(clippy::too_many_arguments)]
pub(crate) fn plan_membership(
    leaves: &[LeafView],
    leaf_minted: &std::collections::HashMap<String, u64>,
    queued_removals: &[String],
    queued_adds: Vec<(String, Vec<u8>)>,
    minted_for_group: impl Fn(&[u8]) -> Option<u64>,
    ourselves: &LeafIdentity,
    rules: &GroupRules,
    // Whether a package declares the tally capability, where the standing ratchet holds
    // (`standing::ratchet_on`): the committer's half of it.
    ratchet: Option<&KeyPackageDeclares>,
) -> (Vec<String>, Vec<(String, Vec<u8>)>) {
    let mut adds = Vec::new();
    let mut planned = CommitFacts { remove_minted: leaf_minted.clone(), ..Default::default() };
    for (device, kp) in queued_adds {
        let Ok(view) = MlsManager::key_package_identity(&kp) else { continue };
        let Some(identity) = view.bound() else { continue };
        if identity.device != device
            || refused(identity)
            || rules.membership(&identity.master, "") != Verdict::Accept
        {
            continue;
        }
        let exempt = matches!(rules, GroupRules::Server { state, .. } if super::standing::ratchet_exempts(state, &identity.master));
        if !exempt && ratchet.is_some_and(|declares| !declares(&kp)) {
            crate::hollow_log!("[HOLLOW-MLS] Not adding {device}: its leaf lacks the tally capability");
            continue;
        }
        if let Some(minted) = minted_for_group(&kp) {
            planned.add_minted.insert(device.clone(), minted);
        }
        planned.adds.push(view.clone());
        adds.push((device, kp));
    }
    let removals = queued_removals
        .iter()
        .filter(|id| {
            leaves
                .iter()
                .find(|l| l.id() == id.as_str())
                .is_some_and(|l| removable(l, ourselves, &planned, rules))
        })
        .cloned()
        .collect();
    (removals, adds)
}

/// How long a leaf request of ours makes a Welcome for that group "asked for".
pub(crate) const ASKED_WINDOW: std::time::Duration = std::time::Duration::from_secs(120);

/// What we have done that makes a Welcome for a group one we asked for.
pub(crate) struct LeafRequests<'a> {
    pub bootstrap_requested: &'a std::collections::HashMap<String, std::time::Instant>,
    pub welcome_grace: &'a std::collections::HashMap<String, std::time::Instant>,
    pub awaiting_parked_join: &'a std::collections::HashSet<String>,
    pub join_pending: bool,
    /// The master whose KeyPackage request we last answered for this group.
    pub answered: Option<(String, std::time::Instant)>,
    /// The committer that master named when it forwarded our package
    /// (`LeadBook::repair_delegate`).
    pub delegate: Option<String>,
    /// The server is not Legacy (design g13w2-f §10.3): its parked joins carry no
    /// KeyPackage, so a parked join asked for no Welcome.
    pub anchored: bool,
}

/// Whether a Welcome for `group_key` from `sender_master` answers a request of ours:
/// a KeyPackage we pushed, an eviction whose re-add we are waiting for, our own join
/// in flight, or a KeyPackage request we answered FOR THAT SENDER. The relay reads the
/// package we answer with, so an answer vouches for its requester and nobody else, plus
/// the committer the requester names when it forwards that package
/// (`LeadBook::note_repair_delegate`).
pub(crate) fn asked_for_leaf(
    group_key: &str,
    server_id: &str,
    sender_master: Option<&str>,
    requests: &LeafRequests,
) -> bool {
    if super::conference::is_conference_sid(server_id) {
        return super::conference::conf_id_from_sid(server_id).is_some_and(super::conference::has_pending_knock);
    }
    let recent = |t: &std::time::Instant| t.elapsed() < ASKED_WINDOW;
    requests.join_pending
        || (!requests.anchored && requests.awaiting_parked_join.contains(server_id))
        || requests.bootstrap_requested.get(group_key).is_some_and(recent)
        || requests.welcome_grace.get(group_key).is_some_and(recent)
        || requests
            .answered
            .as_ref()
            .is_some_and(|(requester, t)| {
                recent(t) && sender_master.is_some_and(|s| s == requester || requests.delegate.as_deref() == Some(s))
            })
}

/// [`welcome_verdict`] for a group key, with the rules its server or meeting follows.
/// A meeting's host is the sender only when `conf_nonce` hashes it to the meeting id.
pub(crate) fn judge_welcome(
    server_states: &std::collections::HashMap<String, ServerState>,
    server_id: &str,
    channel: Option<&str>,
    conf_nonce: Option<&str>,
    asked: bool,
    facts: &WelcomeFacts,
) -> Verdict {
    if let Some(conf_id) = super::conference::conf_id_from_sid(server_id) {
        let host = facts.sender.bound().map(|s| s.master.as_str())
            .filter(|master| super::conference::hosts_meeting(conf_id, master, conf_nonce));
        return welcome_verdict(facts, &GroupRules::Meeting { host }, asked);
    }
    let Some(state) = server_states.get(server_id) else { return Verdict::Hold("no state for this server yet".into()) };
    let ours = welcome_verdict(facts, &GroupRules::Server { state, channel }, asked);
    if matches!(ours, Verdict::Refuse(_)) {
        return ours;
    }
    let placed = |leaf: &LeafIdentity| {
        if !super::roster_check::applies(&leaf.master) {
            return Some(super::roster_check::Placed::Ask);
        }
        super::roster_check::placed(server_id, &leaf.master, &leaf.device)
    };
    match relay_welcome_verdict(facts, &placed) {
        Some(relay @ Verdict::Refuse(_)) => {
            if let Some(sender) = facts.sender.bound() {
                for leaf in facts.leaves.iter().filter_map(LeafView::bound).filter(|l| placed(l) == Some(super::roster_check::Placed::Removed)) {
                    super::roster_check::note_refused_sender(&sender.device, &leaf.master);
                }
            }
            relay
        }
        Some(hold) => {
            if let Some(sender) = facts.sender.bound().filter(|s| placed(s).is_none()) {
                super::roster_check::want(server_id, &sender.master, vec![sender.device.clone()]);
            }
            if matches!(ours, Verdict::Hold(_)) { ours } else { hold }
        }
        None => ours,
    }
}

/// A server Welcome judged by the relay's copy of each identity's roster merged with
/// ours (design ROSTER-CHECK), `placed` giving each leaf's judgement (`None` = not
/// asked yet; own identity and relays without the check = `Ask`): a sender not
/// confirmed waits, a leaf the merged authority removes is refused, a leaf whose
/// identity's copy is under another recovery key waits. A refusal here forks nothing:
/// a groupless receiver holds no group, and staging already spent the package.
pub(crate) fn relay_welcome_verdict(
    facts: &WelcomeFacts,
    placed: &dyn Fn(&LeafIdentity) -> Option<super::roster_check::Placed>,
) -> Option<Verdict> {
    use super::roster_check::Placed;
    let leaves: Vec<&LeafIdentity> = facts.leaves.iter().filter_map(LeafView::bound).collect();
    if let Some(leaf) = leaves.iter().chain(facts.sender.bound().iter()).find(|l| placed(l) == Some(Placed::Removed)) {
        return Some(Verdict::Refuse(format!("the relay's copy of {}'s roster removes {}", leaf.master, leaf.device)));
    }
    if let Some(sender) = facts.sender.bound()
        && placed(sender) != Some(Placed::Ask)
    {
        return Some(Verdict::Hold(format!("the relay's copy of {}'s roster does not confirm sender {} yet", sender.master, sender.device)));
    }
    if let Some(leaf) = leaves.iter().find(|l| placed(l) == Some(Placed::Conflict)) {
        return Some(Verdict::Hold(format!("the relay holds another recovery key for {}", leaf.master)));
    }
    None
}

/// [`commit_verdict`] for a group key, with the rules its server or meeting follows;
/// `meeting_host` is the meeting's pinned committer.
pub(crate) fn judge_commit(
    server_states: &std::collections::HashMap<String, ServerState>,
    server_id: &str,
    channel: Option<&str>,
    meeting_host: Option<&str>,
    facts: &CommitFacts,
) -> Verdict {
    if super::conference::is_conference_sid(server_id) {
        return commit_verdict(facts, &GroupRules::Meeting { host: meeting_host });
    }
    match server_states.get(server_id) {
        Some(state) => commit_verdict(facts, &GroupRules::Server { state, channel }),
        None => Verdict::Hold("no state for this server yet".into()),
    }
}

/// Whether a server and channel id can name an MLS group: a server's or a pinned
/// meeting's id, and a channel id of the CRDT's shape, so `{server}#{channel}` reads
/// one way only.
pub(crate) fn names_a_group(server_id: &str, channel_id: Option<&str>) -> bool {
    let room = crate::crdt::anchor::valid_server_id(server_id)
        || super::conference::conf_id_from_sid(server_id).is_some_and(super::conference::is_pinned_conf_id);
    room && channel_id.is_none_or(crate::crdt::valid_channel_id)
}

/// [`names_a_group`] for an inbound MLS frame from `from`, logging a refusal; any
/// other frame passes. Checked once in the event loop's frame dispatch, not in the
/// MLS arms: their poll frame sits at the edge of the worker stack.
pub(crate) fn frame_names_a_group(msg: &super::types::HavenMessage, from: &str) -> bool {
    use super::types::HavenMessage as H;
    let ok = match msg {
        H::MlsChannelMessage { server_id, channel_id, .. }
        | H::MlsKeyPackage { server_id, channel_id, .. }
        | H::MlsWelcome { server_id, channel_id, .. }
        | H::MlsCommit { server_id, channel_id, .. }
        | H::MlsKeyPackageRequest { server_id, channel_id, .. }
        | H::MlsEpochProbe { server_id, channel_id, .. }
        | H::MlsKeyPackageForward { server_id, channel_id, .. }
        | H::MlsKeyPackageAck { server_id, channel_id, .. }
        | H::MlsUpdateTurn { server_id, channel_id, .. }
        | H::MlsUpdateTurnCommit { server_id, channel_id, .. }
        | H::MlsUpdateTurnDeclined { server_id, channel_id, .. }
        | H::MlsCommitCatchup { server_id, channel_id, .. } => names_a_group(server_id, channel_id.as_deref()),
        _ => true,
    };
    if !ok {
        crate::hollow_log!("[HOLLOW-SECURITY] REJECTED an MLS frame from {from}: its server or channel id names no group");
    }
    ok
}

/// Leaves a coordinator sweeps before it adds anyone: unbound leaves, revoked
/// devices, and leaves of masters who are no longer members or cannot see the
/// subgroup's channel. Never our own.
pub(crate) fn stale_leaves(leaves: &[LeafView], ourselves: &str, rules: &GroupRules) -> Vec<String> {
    leaves
        .iter()
        .filter(|leaf| leaf.id() != ourselves)
        .filter(|leaf| leaf.bound().is_none_or(|identity| unseated(identity, rules)))
        .map(|leaf| leaf.id().to_string())
        .collect()
}

/// A bound leaf our view no longer seats: a revoked or disowned device, or a master
/// who is not a current, unbanned member able to see a subgroup's channel.
pub(crate) fn unseated(leaf: &LeafIdentity, rules: &GroupRules) -> bool {
    refused(leaf) || rules.keeps(&leaf.master, "") != Verdict::Accept
}

/// How long a sibling's ask for a leaf counts as its saying it holds no copy of the
/// group: a device without one asks again every `MLS_BOOTSTRAP_TIMEOUT`.
pub(crate) const SIBLING_ASK_WINDOW: std::time::Duration =
    std::time::Duration::from_secs(super::swarm::MLS_BOOTSTRAP_TIMEOUT.as_secs() + 10);

/// Whether this device founds a group that no device of our identity holds a copy of:
/// every other online device of ours asked us for a leaf in it lately, and ours sorts
/// lowest. A device holding the group never asks, so while one is online nobody founds
/// a second copy, and two founders at once would fork the group.
pub(crate) fn we_found_for_our_identity(local_device: &str, online_siblings: &[String], asked: &[String]) -> bool {
    online_siblings.iter().all(|d| local_device < d.as_str() && asked.contains(d))
}

/// [`we_found_for_our_identity`] for `group_key`, over our online devices the roster counts.
pub(crate) fn may_found_group(
    mls: &MlsManager,
    group_key: &str,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    // Before this relay session lists the room, seeing no sibling proves none is online.
    if !mls.lead.room_listed(&crate::crypto::split_group_key(group_key).0) {
        return false;
    }
    let local_device = mls.credential_identity();
    let siblings: Vec<String> = super::crypto_handler::online_devices_for(ws_room_peers, local_master)
        .into_iter()
        .filter(|d| {
            *d != local_device && super::resolver::is_device_of(d, local_master) && !super::resolver::is_revoked(d)
        })
        .collect();
    we_found_for_our_identity(&local_device, &siblings, &mls.sibling_asks(group_key, SIBLING_ASK_WINDOW))
}

/// Whether a KeyPackage's certified leaf is another device of ours asking for a leaf;
/// one that comes while we hold no copy of the group is kept for [`may_found_group`].
/// This and the two below stay out of line: the KeyPackage arm's poll frame sits at
/// the edge of the worker stack.
#[inline(never)]
pub(crate) fn sibling_ask(
    mls: Option<&mut MlsManager>,
    group_key: &str,
    leaf: &LeafIdentity,
    local_master: &str,
    local_device: &str,
) -> bool {
    let ours = leaf.master == local_master
        && leaf.device != local_device
        && super::resolver::is_device_of(&leaf.device, local_master);
    if ours && let Some(mls) = mls {
        mls.note_sibling_ask(group_key, &leaf.device);
    }
    ours
}

/// [`may_found_group`], saying so in the log when it refuses.
#[inline(never)]
pub(crate) fn may_found_here(
    mls: &MlsManager,
    group_key: &str,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    let founds = may_found_group(mls, group_key, local_master, ws_room_peers);
    if !founds {
        crate::hollow_log!("[HOLLOW-MLS] No copy of {group_key} here and a device of ours may hold it, not founding one");
    }
    founds
}

/// Whether a KeyPackage for a group we hold no copy of makes this device found it. A
/// subgroup is founded by its coordinator: for a device of ours asking, our identity
/// when it commits for the subgroup; for anyone else, the lowest online qualifying
/// member other than the sender. A server group only by its owner. Of our devices only
/// the one [`may_found_group`] names, or a second copy forks the group.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn founds_on_key_package(
    mls: &MlsManager,
    state: &ServerState,
    group_key: &str,
    channel: Option<&str>,
    sender: &LeafIdentity,
    from_sibling: bool,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    founding_on_key_package(mls, state, group_key, channel, sender, from_sibling, local_master, ws_room_peers) == FoundOn::Found
}

/// What a KeyPackage for a group we hold no copy of does here.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FoundOn {
    Found,
    /// We would found it, once our ask first seats nobody: the package waits for that.
    AsksFirst,
    NotHere,
}

/// [`founds_on_key_package`] saying why not; the KeyPackage arm's, for a package just received.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn founding_on_key_package(
    mls: &MlsManager,
    state: &ServerState,
    group_key: &str,
    channel: Option<&str>,
    sender: &LeafIdentity,
    from_sibling: bool,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> FoundOn {
    // A device we refuse to seat speaks for nothing here: no hold, no seatless mark.
    if refused(sender) || super::resolver::is_bare_master(&sender.device) {
        crate::hollow_log!("[HOLLOW-MLS] KeyPackage for {group_key} from a device we refuse to seat, not founding on it");
        return FoundOn::NotHere;
    }
    // A member device asking us, who hold no copy, for a leaf holds none either (ask first).
    if !from_sibling {
        mls.lead.note_seatless(group_key, &sender.device, &sender.master);
    }
    judge_founding(mls, state, group_key, channel, sender, from_sibling, local_master, ws_room_peers)
}

#[allow(clippy::too_many_arguments)]
fn judge_founding(
    mls: &MlsManager,
    state: &ServerState,
    group_key: &str,
    channel: Option<&str>,
    sender: &LeafIdentity,
    from_sibling: bool,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> FoundOn {
    match channel {
        Some(cid) => {
            let rule = super::standing::rule(mls, state, group_key);
            let coordinator = if from_sibling {
                super::crypto_handler::elect_subgroup_coordinator(state, cid, local_master, ws_room_peers, &rule)
            } else if rule.on() {
                // The sender stands too: none of us holds a copy, so one it would found is
                // its own to found once its ask first seats nobody, never ours beside it.
                let qualifying = state.members.keys()
                    .filter(|m| state.can_see_channel(m, cid))
                    .filter(|m| {
                        m.as_str() == local_master
                            || **m == sender.master
                            || super::crypto_handler::peer_is_reachable(ws_room_peers, m)
                    })
                    .cloned();
                super::standing::first_by_standing(state, qualifying)
            } else {
                state.members.keys()
                    .filter(|m| state.can_see_channel(m, cid))
                    .filter(|m| !super::resolver::same_identity(&sender.device, m) && **m != sender.master)
                    .filter(|m| m.as_str() == local_master || super::crypto_handler::peer_is_reachable(ws_room_peers, m))
                    .min()
                    .cloned()
            };
            if coordinator.as_deref() != Some(local_master) {
                crate::hollow_log!("[HOLLOW-MLS] Not subgroup coordinator for {group_key}, skipping KeyPackage");
                return FoundOn::NotHere;
            }
            // F5 3.3: no restricted-subgroup leaf of the owner's before its settling either.
            if super::crypto_handler::leaf_ask_waits_for_settling(state, local_master) {
                crate::hollow_log!("[HOLLOW-MLS] No copy of {group_key} here and our settling is owed, not founding one");
                return FoundOn::NotHere;
            }
            if asks_members_first(mls, state, group_key, local_master, ws_room_peers) {
                return FoundOn::AsksFirst;
            }
        }
        None => {
            let is_owner = state.roles.get(local_master)
                .is_some_and(|r| *r.read() == crate::crdt::operations::MemberRole::Owner);
            if !is_owner {
                crate::hollow_log!("[HOLLOW-MLS] No MLS group for {group_key} and not owner, skipping KeyPackage");
                return FoundOn::NotHere;
            }
            // The members hold the group; a copy founded before our settling forks it.
            if super::crypto_handler::leaf_ask_waits_for_settling(state, local_master) {
                crate::hollow_log!("[HOLLOW-MLS] No copy of {group_key} here and our settling is owed, not founding one");
                return FoundOn::NotHere;
            }
            if asks_members_first(mls, state, group_key, local_master, ws_room_peers) {
                return FoundOn::AsksFirst;
            }
        }
    }
    if may_found_here(mls, group_key, local_master, ws_room_peers) { FoundOn::Found } else { FoundOn::NotHere }
}

/// [`super::crypto_handler::founding_waits_on_members`], saying so in the log.
fn asks_members_first(
    mls: &MlsManager,
    state: &ServerState,
    group_key: &str,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
) -> bool {
    let waits = super::crypto_handler::founding_waits_on_members(mls, state, group_key, local_master, ws_room_peers);
    if waits {
        crate::hollow_log!("[HOLLOW-MLS] No copy of {group_key} here and a member may hold it: asking the members before founding one");
    }
    waits
}

/// Found `group_key` on a KeyPackage (a server from before MLS, a subgroup's first
/// leaf). A subgroup is marked for the batch tick to pull in everyone else who qualifies.
/// The packages held while we asked first are queued with it.
#[inline(never)]
pub(crate) fn found_group(
    mls: &mut MlsManager,
    state: &ServerState,
    group_key: &str,
    pending_mls_key_packages: &mut std::collections::HashMap<String, Vec<(String, Vec<u8>)>>,
) -> bool {
    crate::hollow_log!("[HOLLOW-MLS] Lazily creating MLS group {group_key}");
    if let Err(e) = mls.create_group(group_key) {
        crate::hollow_log!("[HOLLOW-MLS] Failed to create MLS group: {e}");
        return false;
    }
    if crate::crypto::split_group_key(group_key).1.is_some() {
        mls.note_founded_subgroup(group_key);
    }
    queue_held_packages(mls, state, group_key, pending_mls_key_packages);
    true
}

/// What a KeyPackage refused by the membership gate is acked with: a device holding the
/// group never says it holds no copy, which the asker's ask first would found on. A
/// sender the server does not count as a member learns nothing of our copy.
pub(crate) fn refusal_outcome(mls: Option<&MlsManager>, state: &ServerState, group_key: &str, sender: &LeafIdentity) -> super::standing::KpOutcome {
    let holds = mls.is_some_and(|m| m.has_group(group_key));
    if holds && state.members.contains_key(&sender.master) && !state.is_banned(&sender.master) {
        super::standing::KpOutcome::Holds
    } else {
        super::standing::KpOutcome::Cannot
    }
}

/// A KeyPackage that came while we held no copy of `group_key` and asked first (the arm
/// answered Cannot): kept, so the founding seats its device without a pass's wait.
#[inline(never)]
pub(crate) fn hold_while_asking(mls: &MlsManager, group_key: &str, sender: &LeafIdentity, package: &[u8], from_sibling: bool) {
    if !mls.lead.hold_package(group_key, sender, package, from_sibling) {
        crate::hollow_log!("[HOLLOW-MLS] KeyPackage hold for {group_key} is full, not keeping {}'s", sender.device);
    }
}

/// Move the KeyPackages held for `group_key`, just founded here, into the batch queue,
/// each judged again by the membership the KeyPackage arm asks for.
pub(crate) fn queue_held_packages(
    mls: &MlsManager,
    state: &ServerState,
    group_key: &str,
    pending_mls_key_packages: &mut std::collections::HashMap<String, Vec<(String, Vec<u8>)>>,
) {
    let (_, channel) = crate::crypto::split_group_key(group_key);
    let rules = GroupRules::Server { state, channel: channel.as_deref() };
    for held in mls.lead.take_held_packages(group_key) {
        if refused(&held.leaf) || rules.membership(&held.leaf.master, "sender") != Verdict::Accept {
            continue;
        }
        crate::hollow_log!("[HOLLOW-MLS] Queued {}'s KeyPackage held while we asked first, for {group_key}", held.leaf.device);
        pending_mls_key_packages.entry(group_key.to_string()).or_default().push((held.leaf.device, held.package));
    }
}

/// The batch tick founds a group we hold no copy of on a KeyPackage held while we asked
/// first, once a held package passes the very gates the KeyPackage arm founds on.
#[allow(clippy::too_many_arguments)]
pub(crate) fn found_on_held_packages(
    mls: &mut MlsManager,
    server_states: &std::collections::HashMap<String, ServerState>,
    local_master: &str,
    ws_room_peers: &std::collections::HashMap<String, std::collections::HashSet<String>>,
    pending_mls_key_packages: &mut std::collections::HashMap<String, Vec<(String, Vec<u8>)>>,
) {
    if super::ws_client::backgrounded() {
        return;
    }
    for group_key in mls.lead.held_groups() {
        let (server_id, channel) = crate::crypto::split_group_key(&group_key);
        let Some(state) = server_states.get(&server_id) else { continue };
        if mls.has_group(&group_key) || state.is_deleted() || !state.members.contains_key(local_master) {
            continue;
        }
        let rules = GroupRules::Server { state, channel: channel.as_deref() };
        let founds = mls.lead.held_packages(&group_key).iter().any(|h| {
            !refused(&h.leaf)
                && rules.membership(&h.leaf.master, "sender") == Verdict::Accept
                && judge_founding(mls, state, &group_key, channel.as_deref(), &h.leaf, h.from_sibling, local_master, ws_room_peers) == FoundOn::Found
        });
        if founds {
            found_group(mls, state, &group_key, pending_mls_key_packages);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::server_state::MemberInfo;

    fn leaf(device: &str, master: &str) -> LeafView {
        LeafView::Bound(LeafIdentity { device: device.into(), master: master.into() })
    }

    fn server(members: &[&str]) -> ServerState {
        let mut state = ServerState::new("s1".into(), "s".into(), members[0].into());
        for m in members {
            state.members.insert((*m).into(), MemberInfo { peer_id: (*m).into(), display_name: (*m).into() });
        }
        state
    }

    fn facts(committer: LeafView) -> CommitFacts {
        CommitFacts { committer: Some(committer), ..Default::default() }
    }

    /// Every hard rule refuses, whatever our CRDT view says.
    #[test]
    fn commit_hard_rules_refuse() {
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let refused = |f: &CommitFacts| matches!(commit_verdict(f, &rules), Verdict::Refuse(_));

        assert!(refused(&CommitFacts::default()), "external commit");
        assert!(refused(&CommitFacts { other_proposals: true, ..facts(owner.clone()) }));
        assert!(refused(&CommitFacts { adds: vec![LeafView::Unbound("x".into())], ..facts(owner.clone()) }));
        assert!(refused(&CommitFacts { path_leaf: Some(LeafView::Unbound("x".into())), ..facts(owner.clone()) }));
        assert!(refused(&CommitFacts { path_leaf: Some(leaf("alice-d", "alice")), ..facts(owner.clone()) }),
            "a committer may not turn into someone else");
        assert!(refused(&facts(LeafView::Unbound("owner".into()))), "an unbound committer");
        assert!(refused(&CommitFacts {
            path_leaf: Some(leaf("owner-d", "owner")),
            ..facts(LeafView::Unbound("alice".into()))
        }), "an unbound leaf binding itself as someone else");
    }

    /// An unbound leaf never commits, not even to bind itself as its own device; a bound
    /// member repairs it instead.
    #[test]
    fn an_unbound_leaf_never_commits_not_even_to_rebind_itself() {
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let rebind = |legacy: &str| CommitFacts {
            path_leaf: Some(leaf("alice-d", "alice")),
            ..facts(LeafView::Unbound(legacy.into()))
        };
        for legacy in ["alice", "alice-d"] {
            assert!(matches!(commit_verdict(&rebind(legacy), &rules), Verdict::Refuse(_)), "{legacy} rebound itself");
        }
    }

    /// Rules our view may lag on hold instead of refusing.
    #[test]
    fn commit_membership_rules_hold() {
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let held = |f: &CommitFacts| matches!(commit_verdict(f, &rules), Verdict::Hold(_));

        assert!(held(&facts(leaf("eve-d", "eve"))), "a committer we do not know as a member");
        assert!(held(&CommitFacts { adds: vec![leaf("eve-d", "eve")], ..facts(owner.clone()) }),
            "adds someone we do not know as a member");
        assert!(held(&CommitFacts { removes: vec![leaf("alice-d", "alice")], ..facts(owner.clone()) }),
            "evicts a current member");
    }

    #[test]
    fn commit_removals_that_are_allowed() {
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let alice = leaf("alice-d", "alice");
        let accepted = |f: CommitFacts| commit_verdict(&f, &rules) == Verdict::Accept;

        assert!(accepted(CommitFacts { removes: vec![LeafView::Unbound("old".into())], ..facts(owner.clone()) }));
        assert!(accepted(CommitFacts { removes: vec![leaf("gone-d", "gone")], ..facts(owner.clone()) }),
            "a non-member");
        assert!(accepted(CommitFacts { removes: vec![leaf("alice-d2", "alice")], ..facts(alice.clone()) }),
            "the committer's own sibling");
        assert!(accepted(CommitFacts {
            removes: vec![alice.clone()],
            adds: vec![alice.clone()],
            add_minted: [("alice-d".to_string(), 2)].into(),
            remove_minted: [("alice-d".to_string(), 1)].into(),
            ..facts(owner.clone())
        }), "a repair re-adds the device it removes with a KeyPackage minted after its leaf's");
        assert!(accepted(CommitFacts {
            removes: vec![alice.clone()],
            adds: vec![alice.clone()],
            add_minted: [("alice-d".to_string(), 2)].into(),
            ..facts(owner.clone())
        }), "a leaf that never said when it was minted is repaired by any KeyPackage minted for the group");
        assert!(accepted(CommitFacts { adds: vec![alice.clone()], ..facts(owner.clone()) }));
    }

    /// R-MLS-09: every member sees the KeyPackage that seats a leaf, so replaying it,
    /// an older one, or one minted for another group never counts as a repair.
    #[test]
    fn a_spent_or_foreign_key_package_repairs_nothing() {
        let state = server(&["owner", "alice", "eve"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let alice = leaf("alice-d", "alice");
        let readd = |added: Option<u64>| CommitFacts {
            removes: vec![alice.clone()],
            adds: vec![alice.clone()],
            add_minted: added.map(|ms| ("alice-d".to_string(), ms)).into_iter().collect(),
            remove_minted: [("alice-d".to_string(), 5)].into(),
            ..facts(leaf("eve-d", "eve"))
        };
        let held = |f: &CommitFacts| matches!(commit_verdict(f, &rules), Verdict::Hold(_));
        assert!(held(&readd(Some(5))), "the KeyPackage that seats the leaf, replayed");
        assert!(held(&readd(Some(4))), "an older KeyPackage");
        assert!(held(&readd(None)), "a KeyPackage minted for another group or none");
        assert_eq!(commit_verdict(&readd(Some(6)), &rules), Verdict::Accept, "a fresh one repairs");
    }

    #[test]
    fn revoked_devices_are_never_added_and_always_removable() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::mark_revoked(&["alice-stolen".into()]);
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let stolen = leaf("alice-stolen", "alice");
        assert!(matches!(
            commit_verdict(&CommitFacts { adds: vec![stolen.clone()], ..facts(owner.clone()) }, &rules),
            Verdict::Refuse(_)
        ));
        assert_eq!(
            commit_verdict(&CommitFacts { removes: vec![stolen], ..facts(owner) }, &rules),
            Verdict::Accept
        );
        crate::node::resolver::clear_all();
    }

    /// ID-1: a leaf certified by the master key alone holds no seat once its master's
    /// roster is known and does not name the device. An add of it waits for a roster
    /// that may still name it, and never passes while ours does not.
    #[test]
    fn disowned_devices_are_never_added_or_welcomed_and_always_removable() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update_many("alice", ["alice-d"]);
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let restored = leaf("alice-restored", "alice");
        assert!(matches!(
            commit_verdict(&CommitFacts { adds: vec![restored.clone()], ..facts(owner.clone()) }, &rules),
            Verdict::Hold(_)
        ));
        assert_eq!(
            commit_verdict(&CommitFacts { removes: vec![restored.clone()], ..facts(owner.clone()) }, &rules),
            Verdict::Accept
        );
        assert!(matches!(
            welcome_verdict(&welcome(owner.clone(), vec![owner.clone(), restored.clone()], false), &rules, true),
            Verdict::Hold(_)
        ));
        assert_eq!(
            stale_leaves(&[owner, restored, leaf("alice-d", "alice")], "owner-d", &rules),
            vec!["alice-restored".to_string()]
        );
        crate::node::resolver::clear_all();
    }

    /// A-10 and G1: a device its roster removed or never counted commits nothing, not
    /// even a removal of its own identity's other leaves, and is never added; the master
    /// id itself is such a device once its roster leaves it out. Only the add of a device
    /// the roster never counted waits: a newer roster may count it.
    #[test]
    fn a_removed_disowned_or_bare_master_leaf_neither_commits_nor_is_added() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update_many("alice", ["alice-d"]);
        crate::node::resolver::note_roster("alice");
        crate::node::resolver::mark_revoked(&["alice-gone".into()]);
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        for (what, bad, add_waits) in [
            ("a removed device", leaf("alice-gone", "alice"), false),
            ("a device the roster never counted", leaf("alice-restored", "alice"), true),
            ("the bare master id", leaf("alice", "alice"), false),
        ] {
            let evicts_sibling = CommitFacts { removes: vec![leaf("alice-d", "alice")], ..facts(bad.clone()) };
            assert!(matches!(commit_verdict(&evicts_sibling, &rules), Verdict::Refuse(_)), "{what} committed");
            let added = CommitFacts { adds: vec![bad.clone()], ..facts(owner.clone()) };
            match commit_verdict(&added, &rules) {
                Verdict::Hold(_) => assert!(add_waits, "the add of {what} waits for roster news that cannot seat it"),
                Verdict::Refuse(_) => assert!(!add_waits, "the add of {what} is refused before its roster arrives"),
                Verdict::Accept => panic!("{what} was added"),
            }
        }
        assert_eq!(
            commit_verdict(&CommitFacts { removes: vec![leaf("alice", "alice")], ..facts(leaf("alice-d", "alice")) }, &rules),
            Verdict::Accept,
            "a member still sweeps them",
        );
        crate::node::resolver::clear_all();
    }

    /// F1 (wave md): a co-member that heard a just-linked device's roster first commits
    /// its add before our roster lists it. That add waits and passes once our roster
    /// places the device; a removed device, a bare master id or any refused add riding
    /// along is refused outright, and a meeting never waits.
    #[test]
    fn an_add_our_roster_has_not_placed_yet_holds_until_it_is_placed() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update_many("alice", ["alice-d"]);
        crate::node::resolver::note_roster("alice");
        crate::node::resolver::mark_revoked(&["alice-gone".into()]);
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let adds = |leaves: &[LeafView]| CommitFacts { adds: leaves.to_vec(), ..facts(leaf("owner-d", "owner")) };
        let linked = leaf("alice-linked", "alice");

        assert!(matches!(commit_verdict(&adds(std::slice::from_ref(&linked)), &rules), Verdict::Hold(_)));
        for (what, bad) in [("a removed device", leaf("alice-gone", "alice")), ("the bare master id", leaf("alice", "alice"))] {
            assert!(matches!(commit_verdict(&adds(&[linked.clone(), bad.clone()]), &rules), Verdict::Refuse(_)),
                "an add waiting on its roster let {what} ride along");
            assert!(matches!(commit_verdict(&adds(&[bad, linked.clone()]), &rules), Verdict::Refuse(_)));
        }
        let meeting = GroupRules::Meeting { host: Some("owner") };
        assert!(matches!(commit_verdict(&adds(std::slice::from_ref(&linked)), &meeting), Verdict::Refuse(_)),
            "a meeting waited for a roster");

        crate::node::resolver::update_many("alice", ["alice-linked"]);
        assert_eq!(commit_verdict(&adds(std::slice::from_ref(&linked)), &rules), Verdict::Accept, "placed, it passes");
        crate::node::resolver::clear_all();
    }

    /// F1's Welcome side (wave md): a Welcome seating a device our copy of its master's
    /// roster does not list yet waits for that roster and passes once it places the
    /// device; a removed device, a master id, or one riding along with them is refused,
    /// and a meeting never waits. A refusal of the Welcome as a whole still wins.
    #[test]
    fn a_welcome_naming_a_device_our_roster_has_not_placed_yet_holds_until_it_is_placed() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update_many("alice", ["alice-d"]);
        crate::node::resolver::note_roster("alice");
        crate::node::resolver::mark_revoked(&["alice-gone".into()]);
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let linked = leaf("alice-linked", "alice");
        let seats = |extra: &[LeafView]| {
            let mut leaves = vec![owner.clone(), leaf("alice-d", "alice")];
            leaves.extend_from_slice(extra);
            welcome(owner.clone(), leaves, true)
        };

        assert!(matches!(welcome_verdict(&seats(std::slice::from_ref(&linked)), &rules, true), Verdict::Hold(_)));
        for (what, bad) in [("a removed device", leaf("alice-gone", "alice")), ("the bare master id", leaf("alice", "alice"))] {
            assert!(matches!(welcome_verdict(&seats(std::slice::from_ref(&bad)), &rules, true), Verdict::Refuse(_)),
                "a Welcome seating {what} waited");
            assert!(matches!(welcome_verdict(&seats(&[linked.clone(), bad]), &rules, true), Verdict::Refuse(_)),
                "{what} rode along with a device that waits");
        }
        assert!(matches!(welcome_verdict(&seats(std::slice::from_ref(&linked)), &rules, false), Verdict::Refuse(_)),
            "a Welcome replacing our group unasked waited");
        let meeting = GroupRules::Meeting { host: Some("owner") };
        assert!(matches!(welcome_verdict(&seats(std::slice::from_ref(&linked)), &meeting, true), Verdict::Refuse(_)),
            "a meeting waited for a roster");

        crate::node::resolver::update_many("alice", ["alice-linked"]);
        assert_eq!(welcome_verdict(&seats(std::slice::from_ref(&linked)), &rules, true), Verdict::Accept, "placed, it passes");
        crate::node::resolver::clear_all();
    }

    /// D8: the live KeyPackage arm, the sweep and the planner ask one rule, and it seats
    /// neither a non-member nor a banned identity the member list still names (a
    /// device-keyed ban adopted on a legacy server leaves it there).
    #[test]
    fn authz_a_banned_or_departed_identity_holds_no_seat() {
        let mut state = server(&["owner", "alice", "mallory"]);
        let ban = crate::crdt::admin_lww::AdminLwwReg::new(true, crate::crdt::hlc::HlcTimestamp::zero("owner"), 3);
        state.banned_members.insert("mallory".into(), ban);
        let rules = GroupRules::Server { state: &state, channel: None };
        assert_eq!(rules.membership("alice", "sender"), Verdict::Accept);
        assert!(matches!(rules.membership("mallory", "sender"), Verdict::Hold(_)), "a banned identity still listed");
        assert!(matches!(rules.membership("eve", "sender"), Verdict::Hold(_)), "a non-member");
        let leaves = [leaf("owner-d", "owner"), leaf("alice-d", "alice"), leaf("mallory-d", "mallory")];
        assert_eq!(stale_leaves(&leaves, "owner-d", &rules), vec!["mallory-d".to_string()]);
    }

    #[test]
    fn a_subgroup_admits_only_who_can_see_its_channel() {
        let mut state = server(&["owner", "alice"]);
        let cid = state.channels.keys().next().unwrap().clone();
        state.channels.get_mut(&cid).unwrap().visibility =
            crate::crdt::server_state::ChannelVisibility::AdminPlus;
        let rules = GroupRules::Server { state: &state, channel: Some(&cid) };
        let owner = leaf("owner-d", "owner");
        assert!(matches!(
            commit_verdict(&CommitFacts { adds: vec![leaf("alice-d", "alice")], ..facts(owner.clone()) }, &rules),
            Verdict::Hold(_)
        ));
        assert_eq!(
            commit_verdict(&CommitFacts { removes: vec![leaf("alice-d", "alice")], ..facts(owner) }, &rules),
            Verdict::Accept,
            "a member who cannot see the channel may be removed from its subgroup"
        );
    }

    #[test]
    fn only_the_host_commits_in_a_meeting() {
        let rules = GroupRules::Meeting { host: Some("host") };
        let host = leaf("host-d", "host");
        let guest = leaf("guest-d", "guest");
        assert_eq!(commit_verdict(&CommitFacts { removes: vec![guest.clone()], ..facts(host) }, &rules), Verdict::Accept);
        assert!(matches!(commit_verdict(&facts(guest), &GroupRules::Meeting { host: Some("host") }), Verdict::Refuse(_)));
        assert!(matches!(commit_verdict(&facts(leaf("x", "y")), &GroupRules::Meeting { host: None }), Verdict::Refuse(_)));
    }

    fn welcome(sender: LeafView, leaves: Vec<LeafView>, replaces: bool) -> WelcomeFacts {
        WelcomeFacts { group_id_matches: true, sender, leaves, own_leaf_is_ours: true, replaces }
    }

    #[test]
    fn welcome_rules() {
        let state = server(&["owner", "alice"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let owner = leaf("owner-d", "owner");
        let us = leaf("alice-d", "alice");
        let good = welcome(owner.clone(), vec![owner.clone(), us.clone()], false);

        assert_eq!(welcome_verdict(&good, &rules, false), Verdict::Accept, "no group held: asking is not needed");
        assert!(matches!(welcome_verdict(&WelcomeFacts { replaces: true, ..good.clone() }, &rules, false), Verdict::Refuse(_)),
            "never replaces our group unasked");
        assert_eq!(welcome_verdict(&WelcomeFacts { replaces: true, ..good.clone() }, &rules, true), Verdict::Accept);
        assert!(matches!(welcome_verdict(&WelcomeFacts { group_id_matches: false, ..good.clone() }, &rules, true), Verdict::Refuse(_)));
        assert!(matches!(welcome_verdict(&WelcomeFacts { own_leaf_is_ours: false, ..good.clone() }, &rules, true), Verdict::Refuse(_)));
        assert!(matches!(
            welcome_verdict(&welcome(owner.clone(), vec![owner.clone(), us.clone(), LeafView::Unbound("x".into())], false), &rules, true),
            Verdict::Refuse(_)
        ));
        assert!(matches!(
            welcome_verdict(&welcome(leaf("eve-d", "eve"), vec![leaf("eve-d", "eve"), us.clone()], false), &rules, true),
            Verdict::Hold(_)
        ), "a sender we do not know as a member");
        assert!(matches!(
            welcome_verdict(&welcome(owner.clone(), vec![owner.clone(), us.clone(), leaf("eve-d", "eve")], false), &rules, true),
            Verdict::Hold(_)
        ), "C-MLS-03: a leaf we do not know as a member");

        let mut restricted = server(&["owner", "alice"]);
        let cid = restricted.channels.keys().next().unwrap().clone();
        restricted.channels.get_mut(&cid).unwrap().visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
        let subgroup = GroupRules::Server { state: &restricted, channel: Some(&cid) };
        let owner_alone = welcome(owner.clone(), vec![owner.clone()], false);
        assert_eq!(welcome_verdict(&owner_alone, &subgroup, true), Verdict::Accept);
        assert!(matches!(welcome_verdict(&good, &subgroup, true), Verdict::Hold(_)),
            "C-MLS-03: a subgroup leaf that cannot see its channel");

        let meeting = GroupRules::Meeting { host: Some("owner") };
        assert_eq!(welcome_verdict(&good, &meeting, true), Verdict::Accept);
        assert!(matches!(welcome_verdict(&good, &meeting, false), Verdict::Refuse(_)), "no knock pending");
        assert!(matches!(welcome_verdict(&good, &GroupRules::Meeting { host: Some("eve") }, true), Verdict::Refuse(_)),
            "sent by someone other than the host");
        assert!(matches!(welcome_verdict(&good, &GroupRules::Meeting { host: None }, true), Verdict::Refuse(_)),
            "nobody proved to be the host");
    }

    /// A-D3: a meeting's Welcome counts only from the master its id hashes from, and
    /// only with the nonce that proves it; any other bound leaf is refused.
    #[test]
    fn a_meeting_welcome_counts_only_from_the_host_its_id_names() {
        let _g = super::super::resolver::test_lock();
        let states = std::collections::HashMap::new();
        let conf_id = super::super::conference::derive_conf_id("host", "n1");
        let sid = super::super::conference::conf_server_id(&conf_id);
        let knocker = leaf("k-d", "k");
        let from = |sender: LeafView| welcome(sender.clone(), vec![sender, knocker.clone()], false);
        let host = from(leaf("host-d", "host"));
        assert_eq!(judge_welcome(&states, &sid, None, Some("n1"), true, &host), Verdict::Accept);
        assert!(matches!(judge_welcome(&states, &sid, None, Some("n2"), true, &host), Verdict::Refuse(_)), "wrong nonce");
        assert!(matches!(judge_welcome(&states, &sid, None, None, true, &host), Verdict::Refuse(_)), "no nonce");
        let rogue = from(leaf("r-d", "rogue"));
        assert!(matches!(judge_welcome(&states, &sid, None, Some("n1"), true, &rogue), Verdict::Refuse(_)),
            "a member of the room is not its host");
    }

    #[test]
    fn the_planner_keeps_only_what_receivers_accept() {
        let state = server(&["owner", "alice", "bob"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let ourselves = LeafIdentity { device: "owner-d".into(), master: "owner".into() };
        let leaves = vec![
            leaf("owner-d", "owner"),
            leaf("alice-d", "alice"),
            leaf("bob-d", "bob"),
            leaf("gone-d", "gone"),
            LeafView::Unbound("legacy".into()),
        ];
        // Bob's KeyPackage is missing from the queue, so his removal cannot ride along.
        let (removals, adds) = plan_membership(
            &leaves,
            &std::collections::HashMap::new(),
            &["alice-d".into(), "bob-d".into(), "gone-d".into(), "legacy".into()],
            vec![("alice-d".into(), b"not a key package".to_vec())],
            |_| None,
            &ourselves,
            &rules,
            None,
        );
        assert!(adds.is_empty(), "an unparseable KeyPackage is never added");
        assert_eq!(removals, vec!["gone-d".to_string(), "legacy".to_string()]);
        assert_eq!(stale_leaves(&leaves, "owner-d", &rules), vec!["gone-d".to_string(), "legacy".to_string()]);
    }

    /// An answered KeyPackage request vouches for its requester alone (the relay reads
    /// the package), and outside a Legacy server a parked join vouches for nothing (its
    /// ring copy carried no package).
    #[test]
    fn an_answered_request_vouches_for_its_requester_and_a_parked_join_only_in_legacy() {
        let none = std::collections::HashMap::new();
        let no_parked = std::collections::HashSet::new();
        let parked: std::collections::HashSet<String> = ["s1".to_string()].into();
        let req = |anchored: bool, parked_set, answered: bool| LeafRequests {
            bootstrap_requested: &none,
            welcome_grace: &none,
            awaiting_parked_join: parked_set,
            join_pending: false,
            answered: answered.then(|| ("resp".to_string(), std::time::Instant::now())),
            delegate: None,
            anchored,
        };
        assert!(asked_for_leaf("s1", "s1", Some("resp"), &req(false, &no_parked, true)));
        assert!(!asked_for_leaf("s1", "s1", Some("coord"), &req(false, &no_parked, true)), "Legacy: the requester alone");
        assert!(!asked_for_leaf("s1", "s1", Some("coord"), &req(true, &no_parked, true)), "anchored: still the requester alone");
        assert!(asked_for_leaf("s1", "s1", Some("x"), &req(false, &parked, false)), "Legacy: a parked join seats");
        assert!(!asked_for_leaf("s1", "s1", Some("x"), &req(true, &parked, false)), "anchored: a parked join asked nothing");
        let named = |answered: bool| LeafRequests { delegate: Some("coord".into()), ..req(true, &no_parked, answered) };
        assert!(asked_for_leaf("s1", "s1", Some("coord"), &named(true)), "the committer the requester named");
        assert!(!asked_for_leaf("s1", "s1", Some("coord"), &named(false)), "a name outlives no answer");
        assert!(!asked_for_leaf("s1", "s1", Some("other"), &named(true)), "nobody else");
        assert!(!asked_for_leaf("s1", "s1", None, &named(true)), "an unbound sender");
    }

    /// Unit 4: the receiver half of the standing ratchet. A commit writing a leaf without
    /// the tally capability (an add or the committer's path leaf) is refused in every
    /// anchored server, the owner's leaf included; a Legacy server ratchets once its tree
    /// declares, sparing its owner; meetings take it.
    #[test]
    fn the_ratchet_matrix() {
        let state = server(&["owner", "alice", "bob"]);
        let rules = GroupRules::Server { state: &state, channel: None };
        let rec = |dev: &str, master: &str, declares: bool| crate::crypto::mls_tally::LeafRecord {
            index: 0,
            identity: Some(LeafIdentity { device: dev.into(), master: master.into() }),
            declares,
            tally: None,
            commit_written: false,
            fresh_day: 0,
        };
        let on = vec![rec("owner-d", "owner", true), rec("alice-d", "alice", true)];
        let off = vec![rec("owner-d", "owner", true), rec("alice-d", "alice", false)];
        let ratchet = |v: &Verdict| matches!(v, Verdict::Refuse(why) if why.contains("tally capability"));
        let add = |tree: &Vec<crate::crypto::mls_tally::LeafRecord>, who: LeafView, declares: bool| CommitFacts {
            adds: vec![who.clone()],
            undeclared: if declares { vec![] } else { vec![who] },
            tree: tree.clone(),
            ..facts(leaf("owner-d", "owner"))
        };
        assert!(ratchet(&commit_verdict(&add(&on, leaf("bob-d", "bob"), false), &rules)), "on, a member's stale add");
        assert!(!ratchet(&commit_verdict(&add(&on, leaf("bob-d", "bob"), true), &rules)), "on, a declaring add");
        assert!(!ratchet(&commit_verdict(&add(&off, leaf("bob-d", "bob"), false), &rules)), "off: the old rule");
        assert!(!ratchet(&commit_verdict(&add(&on, leaf("owner-d2", "owner"), false), &rules)), "on, the owner's own old device");
        let path = |committer: LeafView, tree: &Vec<crate::crypto::mls_tally::LeafRecord>| CommitFacts {
            path_leaf: Some(committer.clone()),
            undeclared: vec![committer.clone()],
            tree: tree.clone(),
            ..facts(committer)
        };
        assert!(ratchet(&commit_verdict(&path(leaf("alice-d", "alice"), &on), &rules)), "on, a member's stale path leaf");
        assert!(!ratchet(&commit_verdict(&path(leaf("owner-d", "owner"), &on), &rules)), "on, the owner's stale path leaf");
        assert!(!ratchet(&commit_verdict(&path(leaf("alice-d", "alice"), &off), &rules)), "off, a stale path leaf");
        let meeting = GroupRules::Meeting { host: Some("owner") };
        assert!(!ratchet(&commit_verdict(&add(&on, leaf("bob-d", "bob"), false), &meeting)), "meetings are exempt");

        let mut anchored = server(&["owner", "alice", "bob"]);
        anchored.server_id = "0123456789abcdef0123456789abcdef01234567".into();
        assert_ne!(anchored.anchor(), crate::crdt::server_state::Anchor::Legacy, "precondition");
        let rules = GroupRules::Server { state: &anchored, channel: None };
        assert!(ratchet(&commit_verdict(&add(&off, leaf("bob-d", "bob"), false), &rules)), "anchored, beside a stale leaf");
        assert!(!ratchet(&commit_verdict(&add(&off, leaf("bob-d", "bob"), true), &rules)), "anchored, a declaring add");
        assert!(ratchet(&commit_verdict(&add(&on, leaf("owner-d2", "owner"), false), &rules)), "anchored, the owner's old device");
        assert!(ratchet(&commit_verdict(&path(leaf("owner-d", "owner"), &off), &rules)), "anchored, the owner's stale path leaf");
    }

    /// The committer half: where the ratchet holds the planner drops a stale KeyPackage,
    /// sparing only a Legacy server's owner.
    #[test]
    fn the_planner_ratchet_spares_only_a_legacy_owner() {
        use crate::identity::native_identity::NativeKeypair;
        let kp_of = |tag: u8| {
            let mut secret = [0u8; 32];
            secret[0] = tag;
            secret[31] = 0x5a;
            NativeKeypair::from_secret_bytes(&secret)
        };
        let (owner, owner_d2, bob, bob_d) = (kp_of(1), kp_of(2), kp_of(3), kp_of(4));
        let state = server(&[&owner.peer_id(), &bob.peer_id()]);
        let mut anchored = state.clone();
        anchored.server_id = "0123456789abcdef0123456789abcdef01234567".into();
        let ourselves = LeafIdentity { device: "owner-d".into(), master: owner.peer_id() };
        let queued = vec![
            (owner_d2.peer_id(), crate::crypto::mls_tally::stray_key_package(&owner_d2, &owner, "s1")),
            (bob_d.peer_id(), crate::crypto::mls_tally::stray_key_package(&bob_d, &bob, "s1")),
        ];
        let leaves = vec![leaf("owner-d", &owner.peer_id())];
        let none = std::collections::HashMap::new();
        let stale = |_: &[u8]| false;
        let plan = |state: &ServerState, ratchet: Option<&KeyPackageDeclares>| {
            let rules = GroupRules::Server { state, channel: None };
            plan_membership(&leaves, &none, &[], queued.clone(), |_| None, &ourselves, &rules, ratchet).1
                .into_iter()
                .map(|(d, _)| d)
                .collect::<Vec<_>>()
        };
        assert_eq!(plan(&state, None), vec![owner_d2.peer_id(), bob_d.peer_id()], "off: both");
        assert_eq!(plan(&state, Some(&stale)), vec![owner_d2.peer_id()], "Legacy: only the owner's old device");
        assert!(plan(&anchored, Some(&stale)).is_empty(), "anchored: not even the owner's old device");
    }

    /// Every inbound MLS frame names its group by a server's or a meeting's id and a
    /// well-formed channel id: `S#chan` as a server id would read as the subgroup of
    /// (S, chan), and `conf:` without a pinned id names no meeting.
    #[test]
    fn an_mls_frame_names_a_group_only_by_real_ids() {
        use super::super::types::HavenMessage as H;
        let frames = |sid: &str, cid: Option<&str>| {
            let (server_id, channel_id, s) = (sid.to_string(), cid.map(str::to_string), String::new());
            vec![
                H::MlsChannelMessage { server_id: server_id.clone(), body: s.clone(), channel_id: channel_id.clone() },
                H::MlsKeyPackage { server_id: server_id.clone(), key_package: s.clone(), channel_id: channel_id.clone() },
                H::MlsWelcome { server_id: server_id.clone(), welcome: s.clone(), channel_id: channel_id.clone(), conf_host: None },
                H::MlsCommit { server_id: server_id.clone(), commit: s, channel_id: channel_id.clone(), epoch: None },
                H::MlsKeyPackageRequest { server_id: server_id.clone(), channel_id: channel_id.clone(), view: None },
                H::MlsEpochProbe { server_id: server_id.clone(), channel_id: channel_id.clone(), epoch: 1, epoch_auth: None, answer: false, standing: false },
                H::MlsCommitCatchup { server_id, channel_id, commits: Vec::new() },
            ]
        };
        let sid = crate::crdt::anchor::derive_server_id("owner", "n1");
        let conf = super::super::conference::conf_server_id(&super::super::conference::derive_conf_id("host", "n1"));
        let legacy = "5e1f".repeat(8);
        for (server, channel) in [
            (sid.as_str(), None), (sid.as_str(), Some("s1-general")), (legacy.as_str(), None),
            (conf.as_str(), None), (conf.as_str(), Some(super::super::conference::CONF_CHANNEL)),
        ] {
            for frame in frames(server, channel) {
                assert!(frame_names_a_group(&frame, "peer"), "{frame:?}");
            }
        }
        let aliased = format!("{sid}#s1-general");
        let legacy_meeting = super::super::conference::conf_server_id(&legacy);
        let inbox = format!("inbox:{sid}");
        for (server, channel) in [
            (aliased.as_str(), None), (legacy_meeting.as_str(), None), ("conf:x", None), (inbox.as_str(), None),
            ("s1", None), (sid.as_str(), Some("a#b")), (sid.as_str(), Some(super::super::types::JOIN_TOPIC)),
        ] {
            for frame in frames(server, channel) {
                assert!(!frame_names_a_group(&frame, "peer"), "{frame:?}");
            }
        }
        assert!(frame_names_a_group(&H::TypingIndicator { server_id: "s1".into(), channel_id: "a#b".into() }, "peer"), "not an MLS frame");
    }

    /// C-MLS-05: a server Welcome from a device the roster refuses is turned away before
    /// staging could spend our KeyPackage; one from a device we cannot place yet is not.
    #[test]
    fn a_welcome_from_a_refused_device_is_never_staged() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update_many("alice", ["alice-d"]);
        crate::node::resolver::note_roster("alice");
        crate::node::resolver::mark_revoked(&["alice-gone".into()]);
        let sid = crate::crdt::anchor::derive_server_id("owner", "n1");
        assert_eq!(welcome_sender_refusal(&sid, None, "alice-d"), None);
        assert_eq!(welcome_sender_refusal(&sid, None, "stranger-d"), None, "a co-member we cannot place yet");
        assert!(welcome_sender_refusal(&sid, None, "alice-gone").is_some(), "a removed device");
        assert!(welcome_sender_refusal(&sid, None, "alice").is_some(), "the bare master id");
        let meeting = super::super::conference::conf_server_id(&super::super::conference::derive_conf_id("host", "n9"));
        assert!(welcome_sender_refusal(&meeting, None, "alice-d").is_some(), "a meeting Welcome we did not knock for");
        crate::node::resolver::clear_all();
    }

    /// The sender check runs in the Welcome arm before anything is staged.
    #[test]
    fn welcome_senders_are_judged_before_staging() {
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let swarm = std::fs::read_to_string(node.join("swarm.rs")).expect("read swarm.rs").replace("\r\n", "\n");
        let at = swarm.find("HavenMessage::MlsWelcome { server_id, welcome, channel_id: wl_channel_id, conf_host } => {")
            .expect("Welcome arm");
        let arm = &swarm[at..at + swarm[at..].find(".join_from_welcome_judged(").expect("staging")];
        assert!(arm.contains("mls_authority::welcome_sender_refusal("), "swarm.rs: a Welcome is staged before its sender is judged");
    }

    /// The shape check runs where the event loop dispatches relay, meeting-lane and
    /// carried frames, before any MLS arm builds a group key, and in the push fetch.
    #[test]
    fn mls_frames_are_shape_checked_before_dispatch() {
        let node = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join("node");
        let read = |f: &str| std::fs::read_to_string(node.join(f)).expect("read node source").replace("\r\n", "\n");
        let swarm = read("swarm.rs");
        let at = swarm.find("while let Some((msg, frame_ts)) = next.take() {").expect("frame dispatch loop");
        let lead = &swarm[at..at + swarm[at..].find("handle_incoming_request(").expect("dispatch")];
        assert!(lead.contains("mls_authority::frame_names_a_group(&msg, &from)"), "swarm.rs: MLS frames take any server id");
        let fetch = read("fetch.rs");
        let arm = fetch.find("HavenMessage::MlsChannelMessage { server_id, body, channel_id } => {").expect("fetch arm");
        let arm = &fetch[arm..arm + fetch[arm..].find("subgroup_id(").expect("group key")];
        assert!(arm.contains("mls_authority::names_a_group("), "fetch.rs: the push fetch takes any server id");
    }

    /// One device of an identity founds a group none of its devices holds: the lowest,
    /// once every other online one has asked it for a leaf there.
    #[test]
    fn one_device_of_an_identity_founds_a_group() {
        let s = |ids: &[&str]| ids.iter().map(|d| d.to_string()).collect::<Vec<_>>();
        assert!(we_found_for_our_identity("d1", &[], &[]), "a lone device founds");
        assert!(!we_found_for_our_identity("d1", &s(&["d2"]), &[]), "a sibling that never asked may hold it");
        assert!(we_found_for_our_identity("d1", &s(&["d2"]), &s(&["d2"])), "the lower founds once its sibling asked");
        assert!(!we_found_for_our_identity("d2", &s(&["d1"]), &s(&["d1"])), "the higher leaves it to the lower");
        assert!(!we_found_for_our_identity("d1", &s(&["d2", "d3"]), &s(&["d2"])), "d3 may still hold it");
        assert!(we_found_for_our_identity("d1", &s(&["d2", "d3"]), &s(&["d2", "d3"])));
        assert!(!we_found_for_our_identity("d2", &s(&["d1", "d3"]), &s(&["d1", "d3"])));
    }

    /// The rule reads presence and the roster: a device the roster does not count, or a
    /// removed one, holds nothing for us, and an ask stops counting once we hold the group.
    #[test]
    fn founding_reads_our_roster_presence_and_asks() {
        use crate::identity::native_identity::NativeKeypair;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let master = NativeKeypair::from_secret_bytes(&[41; 32]);
        let (a, b) = (NativeKeypair::from_secret_bytes(&[42; 32]), NativeKeypair::from_secret_bytes(&[43; 32]));
        let (low, high) = if a.peer_id() < b.peer_id() { (a, b) } else { (b, a) };
        let (me, sibling) = (master.peer_id(), high.peer_id());
        crate::node::resolver::update_many(&me, [low.peer_id().as_str(), sibling.as_str()]);
        let mut mls = MlsManager::new(&low, &master).unwrap();
        mls.lead.list_room("g", true);
        mls.lead.list_room("h", true);
        let mut rooms = std::collections::HashMap::new();
        rooms.insert("inbox".to_string(), std::collections::HashSet::from(["stranger-d".to_string(), me.clone(), low.peer_id()]));
        assert!(may_found_group(&mls, "g", &me, &rooms), "no other device of ours is online, and a bare master is none");
        rooms.get_mut("inbox").unwrap().insert(sibling.clone());
        assert!(!may_found_group(&mls, "g", &me, &rooms), "an online sibling may hold it");
        mls.note_sibling_ask("g", &sibling);
        assert!(may_found_group(&mls, "g", &me, &rooms), "it asked us, so it holds none");
        assert!(!may_found_group(&mls, "h", &me, &rooms), "an ask names one group");
        mls.create_group("g").unwrap();
        mls.remove_group("g");
        assert!(!may_found_group(&mls, "g", &me, &rooms), "an ask from before we held the group says nothing now");
        crate::node::resolver::mark_revoked(std::slice::from_ref(&sibling));
        assert!(may_found_group(&mls, "g", &me, &rooms), "a removed device holds nothing for us");
        crate::node::resolver::clear_all();
    }

    /// t14-mlsjoin r3: a joiner holds a stranger co-member's roster only in the server's
    /// view, so a Welcome is judged there for a master no roster we hold places: a device
    /// that view removed is refused, one it does not count yet waits.
    #[test]
    fn a_welcome_is_judged_by_the_servers_view_where_no_held_roster_places_its_leaves() {
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let mut state = server(&["owner", "alice", "bob"]);
        let us = leaf("alice-d", "alice");
        let owner = leaf("owner-d", "owner");
        let seats = |bob: &str| welcome(owner.clone(), vec![owner.clone(), us.clone(), leaf(bob, "bob")], false);
        let judged = |state: &ServerState, bob: &str| welcome_verdict(&seats(bob), &GroupRules::Server { state, channel: None }, true);
        assert_eq!(judged(&state, "bob-gone"), Verdict::Accept, "an unset view judges nothing");
        let mut view = crate::crdt::authority::AuthorityView::judging();
        view.insert(
            "bob".into(),
            crate::crdt::authority::ViewEntry {
                key: None,
                auth: Some(crate::identity::roster::Authority {
                    counted: ["bob-d".to_string()].into(),
                    removed: [("bob-gone".to_string(), "bob-d".to_string())].into(),
                    ..Default::default()
                }),
            },
        );
        state.authority = std::sync::Arc::new(view);
        assert_eq!(judged(&state, "bob-d"), Verdict::Accept, "a device the view counts");
        assert!(matches!(judged(&state, "bob-gone"), Verdict::Refuse(_)), "a device the view removed");
        assert!(matches!(judged(&state, "bob-new"), Verdict::Hold(_)), "a device the view does not count yet");
        crate::node::resolver::update_many("bob", ["bob-gone"]);
        assert_eq!(judged(&state, "bob-gone"), Verdict::Accept, "a roster we hold judges its own devices");
        crate::node::resolver::clear_all();
    }

    /// The Welcome gate sits on the path every server Welcome takes (`judge_welcome`).
    #[test]
    fn every_server_welcome_passes_the_relays_copy() {
        use crate::node::roster_check::{self, Placement};
        let state = server(&["owner", "alice", "bob"]);
        let states: std::collections::HashMap<String, ServerState> = [(state.server_id.clone(), state.clone())].into();
        let sid = state.server_id.clone();
        let sender = leaf("bob-d", "bob");
        let w = welcome(sender.clone(), vec![sender.clone(), leaf("alice-d", "alice")], false);
        roster_check::clear_for_test();
        roster_check::set_relay(true, "alice");
        roster_check::set_placement(&sid, "bob", Placement { removed: ["bob-d".to_string()].into(), ..Placement::default() });
        assert!(matches!(judge_welcome(&states, &sid, None, None, true, &w), Verdict::Refuse(_)), "the server group");
        assert!(matches!(judge_welcome(&states, &sid, Some("general"), None, true, &w), Verdict::Refuse(_)), "a subgroup");
        roster_check::clear_for_test();
    }

    #[test]
    fn a_welcome_is_judged_by_the_relays_copy_of_each_identitys_roster() {
        use crate::node::roster_check::Placed;
        let sender = leaf("bob-d", "bob");
        let other = leaf("carol-d", "carol");
        let us = leaf("alice-d", "alice");
        let w = welcome(sender.clone(), vec![sender.clone(), other.clone(), us.clone()], false);
        let with = |s: Option<Placed>, o: Option<Placed>| {
            move |l: &LeafIdentity| match l.master.as_str() {
                "bob" => s,
                "carol" => o,
                _ => Some(Placed::Ask),
            }
        };
        let v = |s, o| relay_welcome_verdict(&w, &with(s, o));
        assert_eq!(v(Some(Placed::Ask), Some(Placed::Ask)), None, "confirmed everywhere: our own rules decide");
        assert_eq!(v(Some(Placed::Ask), None), None, "a leaf nobody asked about yet is left to our rules");
        assert_eq!(v(Some(Placed::Ask), Some(Placed::Skip)), None);
        for unconfirmed in [None, Some(Placed::Skip), Some(Placed::Conflict)] {
            assert!(matches!(v(unconfirmed, Some(Placed::Ask)), Some(Verdict::Hold(_))), "a sender not confirmed waits: {unconfirmed:?}");
        }
        assert!(matches!(v(Some(Placed::Removed), Some(Placed::Ask)), Some(Verdict::Refuse(_))), "a removed sender is refused");
        assert!(matches!(v(Some(Placed::Ask), Some(Placed::Removed)), Some(Verdict::Refuse(_))), "any removed leaf is refused");
        assert!(matches!(v(None, Some(Placed::Removed)), Some(Verdict::Refuse(_))), "a removal outranks a wait");
        assert!(matches!(v(Some(Placed::Ask), Some(Placed::Conflict)), Some(Verdict::Hold(_))), "a key conflict waits, never refuses");
    }

    /// F5 3.3: the settling gate holds the founding of a restricted channel's
    /// subgroup too. A member that lost its copy now asks the owner every minute, and an
    /// owner device holding no copy while its settling is owed must not found one on it.
    #[test]
    fn a_leafless_owner_device_founds_no_subgroup_until_its_recovery_settles() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, LAPTOP, MOD, MOD_PHONE, OWNER};
        use crate::crdt::server_state::ChannelVisibility;
        use crate::crdt::testkeys::keys;
        use crate::identity::native_identity::NativeKeypair;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let (_, log) = baseless_world();
        let mut settled = baseless_replica(&log, OWNER, LAPTOP, true);
        let mut owed = settled.clone();
        owed.authority = view_after(false);
        let _ = owed.rebuild_now();
        let (master, me, _) = keys(OWNER);
        assert!(owed.settle_owed(&me) && !settled.settle_owed(&me), "precondition: only one fold owes its settling");
        let sid = settled.server_id.clone();
        for s in [&mut settled, &mut owed] {
            for ch in s.channels.values_mut() {
                ch.visibility = ChannelVisibility::ModeratorPlus;
            }
        }
        let cid = settled.subgroup_channel_ids()[0].clone();
        let sub = crate::crypto::subgroup_id(&sid, &cid);
        let laptop = NativeKeypair::from_secret_bytes(&[61; 32]);
        let (moder, mod_dev) = (keys(MOD).1, keys(MOD_PHONE).1);
        crate::node::resolver::update_many(&me, [laptop.peer_id().as_str()]);
        crate::node::resolver::update_many(&moder, [mod_dev.as_str()]);
        // The keyed (floor) re-entry: the owed fold still lists the members (F5 3.1, test 6).
        if !owed.is_member(&moder) {
            owed.members.insert(moder.clone(), settled.members.get(&moder).cloned().expect("the moderator"));
            owed.roles.insert(moder.clone(), settled.roles.get(&moder).cloned().expect("the moderator's role"));
        }
        assert!(owed.settle_owed(&me), "precondition: still owed after listing the member");
        assert_eq!(GroupRules::Server { state: &owed, channel: Some(&cid) }.membership(&moder, "sender"), Verdict::Accept, "precondition: the KeyPackage arm's gate passes");
        assert!(owed.can_see_channel(&moder, &cid) && owed.is_member(&moder), "precondition: the moderator reads the channel");
        let mut rooms = std::collections::HashMap::new();
        rooms.insert(sid.clone(), std::collections::HashSet::from([laptop.peer_id(), mod_dev.clone()]));
        let mls = MlsManager::new(&laptop, &master).unwrap();
        mls.lead.list_room(&sid, true);
        let asker = LeafIdentity { device: mod_dev.clone(), master: moder.clone() };
        // The asker's own view: the owner, online, is the subgroup's coordinator.
        let rule = crate::node::standing::rule(&mls, &owed, &sub);
        assert_eq!(
            crate::node::crypto_handler::elect_subgroup_coordinator(&owed, &cid, &moder, &rooms, &rule).as_deref(),
            Some(me.as_str()),
            "precondition: a member that lost its copy asks the owner"
        );
        let founds = |s: &ServerState| founds_on_key_package(&mls, s, &sub, Some(&cid), &asker, false, &me, &rooms);
        assert!(founds(&settled), "precondition: a settled owner device founds the subgroup on the member's package");
        assert!(!founds(&owed), "an owner device founds a restricted channel's subgroup on a member's KeyPackage before its settling");
        crate::node::resolver::clear_all();
    }

    /// F5 3.3 (review of the settled-leaf gate): while our own recovery owes an owned
    /// server its settling, no device of ours founds a copy of the group, on a sibling's
    /// KeyPackage either (two fresh owner devices: the lower one would found), nor
    /// answers a member's KeyPackage request: the members hold the group, with seats our
    /// view drops until the settling.
    #[test]
    fn a_leafless_owner_device_founds_and_answers_nothing_until_its_recovery_settles() {
        use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, LAPTOP, MEMBER, MEMBER_PHONE, OWNER};
        use crate::crdt::testkeys::keys;
        use crate::identity::native_identity::NativeKeypair;
        let _g = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        let (_, log) = baseless_world();
        let settled = baseless_replica(&log, OWNER, LAPTOP, true);
        let mut owed = settled.clone();
        owed.authority = view_after(false);
        let _ = owed.rebuild_now();
        let (master, me, _) = keys(OWNER);
        assert!(owed.settle_owed(&me) && !settled.settle_owed(&me), "precondition: only one fold owes its settling");
        let sid = settled.server_id.clone();
        let (a, b) = (NativeKeypair::from_secret_bytes(&[51; 32]), NativeKeypair::from_secret_bytes(&[52; 32]));
        let (low, high) = if a.peer_id() < b.peer_id() { (a, b) } else { (b, a) };
        let (member, member_dev) = (keys(MEMBER).1, keys(MEMBER_PHONE).1);
        crate::node::resolver::update_many(&me, [low.peer_id().as_str(), high.peer_id().as_str()]);
        crate::node::resolver::update_many(&member, [member_dev.as_str()]);
        let mut rooms = std::collections::HashMap::new();
        rooms.insert(sid.clone(), std::collections::HashSet::from([low.peer_id(), high.peer_id(), member_dev.clone()]));
        let mut mls = MlsManager::new(&low, &master).unwrap();
        mls.lead.list_room(&sid, true);
        mls.note_sibling_ask(&sid, &high.peer_id());
        let sibling = LeafIdentity { device: high.peer_id(), master: me.clone() };
        let joiner = LeafIdentity { device: member_dev.clone(), master: member.clone() };
        // Ask first: the member said it cannot seat us.
        let span = crate::node::standing::membership_span(&settled, &me);
        mls.lead.note_walk_ask(&sid, &member, vec![member_dev.clone()], b"pkg".to_vec(), false, span);
        mls.lead.note_ack(&sid, &member_dev, &crate::node::standing::package_tag(b"pkg"), crate::node::standing::KpOutcome::Cannot);
        let founds = |s: &ServerState, l: &LeafIdentity, from_sibling: bool| founds_on_key_package(&mls, s, &sid, None, l, from_sibling, &me, &rooms);
        assert!(founds(&settled, &sibling, true) && founds(&settled, &joiner, false), "precondition: a settled lower owner device founds");
        assert!(!founds(&owed, &sibling, true), "the lower of two leafless owner devices founds a copy before the settling");
        assert!(!founds(&owed, &joiner, false), "an owner device founds a copy on a member's KeyPackage before the settling");
        let answers = |s: &ServerState, who: &str| super::super::crypto_handler::leafless_may_answer_request(&mls, s, &sid, None, &me, &rooms, who);
        assert!(answers(&settled, &member) && answers(&settled, &me), "precondition: a settled leafless device answers its walk target and the owner");
        assert!(!answers(&owed, &me), "a KeyPackage request is answered before the settling, even the owning identity's");
        assert!(!answers(&owed, &member), "a member's KeyPackage request is answered before the settling");
        let mut meeting = owed.clone();
        meeting.server_id = crate::node::conference::conf_server_id("m");
        assert!(!super::super::crypto_handler::leaf_ask_waits_for_settling(&meeting, &me), "a meeting never waits for a settling");
        crate::node::resolver::clear_all();
    }
}
