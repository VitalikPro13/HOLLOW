//! Whom we start an Olm key exchange with unasked (HOL-SEC-236).
//!
//! Sharing a room is no relationship: a legacy server's room has no door and an
//! `inbox:` room takes any depositor, so a KeyRequest to whoever turns up told a
//! stranger which of our devices are online and handed it a signed request from each.
//! A peer's own KeyRequest is still answered, a send we queued for a peer (the Olm
//! lane's park, `pending_messages`) still asks on its own path, and a relationship that
//! begins while the peer is online (a seat, an admission, a placement) asks at once
//! through [`Watch`].

use std::collections::{HashMap, HashSet};

use crate::crdt::server_state::ServerState;
use crate::crypto::MlsManager;

/// True when `peer` (a device id) is one of ours, a member's device in a server we
/// hold, a leaf a group of ours seats under a master that may hold it, or a friend's
/// device; never a revoked or blocked one.
///
/// `is_friend` answers for a MASTER: an accepted friend or one we asked ourselves. It
/// is asked last, as callers read it from the store.
pub(crate) fn may_start(
    peer: &str,
    local_master: &str,
    server_states: &HashMap<String, ServerState>,
    mls: Option<&MlsManager>,
    is_friend: impl Fn(&str) -> bool,
) -> bool {
    judge(peer, local_master, server_states, || mls.is_some_and(|m| seats(m, server_states, peer)), is_friend)
}

/// [`may_start`] for a caller judging many peers at once, with [`seated`] read once.
pub(crate) fn may_start_seated(
    peer: &str,
    local_master: &str,
    server_states: &HashMap<String, ServerState>,
    seated: &HashSet<String>,
    is_friend: impl Fn(&str) -> bool,
) -> bool {
    judge(peer, local_master, server_states, || seated.contains(peer), is_friend)
}

fn judge(
    peer: &str,
    local_master: &str,
    server_states: &HashMap<String, ServerState>,
    seated: impl FnOnce() -> bool,
    is_friend: impl Fn(&str) -> bool,
) -> bool {
    if super::resolver::is_revoked(peer) || super::blocklist::is_blocked(peer) {
        return false;
    }
    // Whoever logs in as a master id the roster does not count holds the master key
    // alone (G1); and `same_identity(M, M)` is true, so the bare id never meets it.
    if peer == local_master || super::resolver::is_bare_master(peer) {
        return super::resolver::is_device_of(peer, local_master);
    }
    if super::resolver::same_identity(peer, local_master) {
        return true;
    }
    if server_states.values().any(|s| !s.is_deleted() && s.keeps_peer(peer)) {
        return true;
    }
    seated() || is_friend(&super::resolver::resolve(peer))
}

/// A bound leaf of `peer` in a group we hold: a meeting's (the host's add is the
/// admission) or a server's whose state counts its certified master. A co-member we
/// cannot place yet by roster still holds its leaf.
fn seats(mls: &MlsManager, server_states: &HashMap<String, ServerState>, peer: &str) -> bool {
    mls.group_ids().iter().any(|group_key| seated_in(mls, server_states, group_key).iter().any(|device| device == peer))
}

/// Every device [`seats`] counts, across our groups.
pub(crate) fn seated(mls: &MlsManager, server_states: &HashMap<String, ServerState>) -> HashSet<String> {
    mls.group_ids().iter().flat_map(|group_key| seated_in(mls, server_states, group_key)).collect()
}

/// The devices [`seats`] counts in one group.
pub(crate) fn seated_in(mls: &MlsManager, server_states: &HashMap<String, ServerState>, group_key: &str) -> Vec<String> {
    let server_id = group_key.split('#').next().unwrap_or(group_key);
    let meeting = super::conference::is_conference_sid(server_id);
    let state = server_states.get(server_id).filter(|s| !s.is_deleted());
    mls.other_bound_leaves(group_key)
        .iter()
        .filter(|leaf| !super::mls_authority::refused(leaf) && (meeting || state.is_some_and(|s| s.keeps_peer(&leaf.master))))
        .map(|leaf| leaf.device.clone())
        .collect()
}

/// The fewest time between two looks of a [`Watch`]: one burst of epochs, admissions and
/// placements is judged once.
const WATCH_GAP: std::time::Duration = std::time::Duration::from_millis(200);

/// Notices when a relationship may have begun since the last look (a group of ours took
/// an epoch or dropped, an admission folded, a server arrived, the resolver placed a
/// device), so the event loop asks each newly related online device at once: their
/// arrival in the room came before the relationship and asked nothing.
#[derive(Default)]
pub(crate) struct Watch {
    seen: Option<(u64, u64, u64, usize)>,
    at: Option<std::time::Instant>,
}

impl Watch {
    /// True at most once per [`WATCH_GAP`], when anything moved since the last true.
    pub(crate) fn due(&mut self, mls: Option<&MlsManager>, servers: usize) -> bool {
        let now = (
            super::resolver::epoch(),
            mls.map_or(0, MlsManager::seat_moves),
            crate::crdt::fold::admissions(),
            servers,
        );
        if self.seen == Some(now) || self.at.is_some_and(|t| t.elapsed() < WATCH_GAP) {
            return false;
        }
        self.seen = Some(now);
        self.at = Some(std::time::Instant::now());
        true
    }
}

/// The friend half of [`may_start`] read from disk: accepted, or a request of ours
/// still pending (their accept builds the session from our carried bundle, and the
/// fallback is this exchange). An incoming request earns nothing until we accept: our
/// card to the requester rides only a session it built (`social::card_lane`).
pub(crate) fn friend_on_disk(db_path: &str, db_passphrase: &str, master: &str) -> bool {
    crate::storage::MessageStore::lease(db_path, db_passphrase)
        .ok()
        .and_then(|s| s.get_friend_status_direction(master).ok().flatten())
        .is_some_and(|(status, direction)| counts_as_friend(&status, &direction))
}

/// Which friends rows count for [`may_start`].
pub(crate) fn counts_as_friend(status: &str, direction: &str) -> bool {
    status == "accepted" || (status == "pending" && direction == "outgoing")
}

#[cfg(test)]
mod tests {
    use super::super::resolver;
    use super::{counts_as_friend, may_start, seated};
    use crate::crdt::hlc::HlcTimestamp;
    use crate::crdt::operations::{CrdtOp, CrdtPayload, JoinAsk};
    use crate::crdt::server_state::ServerState;
    use crate::crdt::testkeys::keys;
    use std::collections::HashMap;

    fn op_at(tag: u8, sid: &str, ms: u64, payload: CrdtPayload) -> CrdtOp {
        let (kp, id, pk) = keys(tag);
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

    /// One server, founded by tag 1, with tag 2 admitted; tombstoned when `deleted`.
    fn one_server(deleted: bool) -> HashMap<String, ServerState> {
        let (kp, owner, pk) = keys(1);
        let (_, founding) = ServerState::found("S".into(), owner, kp, pk);
        let sid = founding.server_id.clone();
        let t = founding.hlc.physical_ms;
        let member = keys(2).1;
        let admit = CrdtPayload::MemberAdded {
            peer_id: member,
            display_name: "m".into(),
            follow: None,
            ask: Some(JoinAsk::sign(&sid, 1, &keys(2).0)),
        };
        let mut ops = vec![founding, op_at(1, &sid, t + 1, admit)];
        if deleted {
            ops.push(op_at(1, &sid, t + 2, CrdtPayload::ServerDeleted { deleted_at: 1 }));
        }
        let mut state = ServerState::skeleton(sid.clone());
        state.ingest_remote(&ops);
        assert_eq!(state.is_deleted(), deleted);
        HashMap::from([(sid, state)])
    }

    /// Each relationship alone starts an exchange; a device in none starts nothing,
    /// and neither does the bare master id, ours or anyone's.
    #[test]
    fn only_a_relationship_starts_a_key_exchange() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        crate::crdt::set_identity_resolver(resolver::resolve);
        let me = keys(1).1;
        let member = keys(2).1;
        let friend = keys(3).1;
        let none = HashMap::new();
        let servers = one_server(false);
        let no_friend = |_: &str| false;

        resolver::seed_self(&me, &["our-other-device".to_string()]);
        assert!(may_start("our-other-device", &me, &none, None, no_friend), "a device of ours");
        assert!(!may_start(&me, &me, &none, None, no_friend), "our bare master id");

        resolver::update("friend-device", &friend);
        assert!(may_start("friend-device", &me, &none, None, |m: &str| m == friend), "a friend's device");
        assert!(!may_start("friend-device", &me, &none, None, no_friend), "a device of someone who is no friend");

        resolver::update("member-device", &member);
        assert!(may_start("member-device", &me, &servers, None, no_friend), "a member's device");
        assert!(!may_start("member-device", &me, &none, None, no_friend), "a member of a server we do not hold");
        assert!(!may_start("member-device", &me, &one_server(true), None, no_friend), "a member of a deleted server");

        assert!(!may_start("stranger-device", &me, &servers, None, |_: &str| false), "a stranger in the room");
        resolver::clear_for_test();
    }

    /// A leaf our group seats counts before any roster places its device: a meeting's
    /// alone, a server's only under a master the server counts, never a revoked device.
    #[test]
    fn a_seated_leaf_starts_a_key_exchange_only_where_it_may_sit() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        crate::crdt::set_identity_resolver(resolver::resolve);
        use crate::crypto::mls_manager_test_keys::{bound, found_with, keypair};
        let me = keypair(1).peer_id();
        let (_, founding) = ServerState::found("S".into(), keys(1).1, keys(1).0, keys(1).2);
        let sid = founding.server_id.clone();
        let t = founding.hlc.physical_ms;
        let holding = |kp: &crate::identity::native_identity::NativeKeypair, deleted: bool| {
            let admit = CrdtPayload::MemberAdded {
                peer_id: kp.peer_id(),
                display_name: "m".into(),
                follow: None,
                ask: Some(JoinAsk::sign(&sid, 1, kp)),
            };
            let mut ops = vec![founding.clone(), op_at(1, &sid, t + 1, admit)];
            if deleted {
                ops.push(op_at(1, &sid, t + 2, CrdtPayload::ServerDeleted { deleted_at: 1 }));
            }
            let mut state = ServerState::skeleton(sid.clone());
            state.ingest_remote(&ops);
            HashMap::from([(sid.clone(), state)])
        };
        let (counted, other) = (holding(&keypair(3), false), holding(&keys(2).0, false));
        let (theirs, leaf_dev) = bound(3, 4);
        let seating = |group: &str| {
            let (mut ours, _) = bound(1, 2);
            found_with(&mut ours, group, &theirs, &leaf_dev);
            ours
        };
        let (server, meeting) = (seating(&sid), seating(&super::super::conference::conf_server_id("m1")));
        let none = HashMap::new();
        let no_friend = |_: &str| false;

        assert!(may_start(&leaf_dev, &me, &counted, Some(&server), no_friend), "a member's seated leaf");
        assert!(!may_start(&leaf_dev, &me, &other, Some(&server), no_friend), "seated under a master the server does not count");
        assert!(!may_start(&leaf_dev, &me, &none, Some(&server), no_friend), "a leaf of a server we do not hold");
        resolver::clear_for_test();
        let gone = holding(&keypair(3), true);
        assert!(!may_start(&leaf_dev, &me, &gone, Some(&server), no_friend), "a leaf of a deleted server");
        assert!(!may_start(&leaf_dev, &me, &counted, None, no_friend), "no group to read the leaf from");
        assert!(may_start(&leaf_dev, &me, &none, Some(&meeting), no_friend), "a meeting's admitted leaf");
        assert!(!may_start("another-device", &me, &none, Some(&meeting), no_friend), "a device the group does not seat");
        assert!(seated(&meeting, &none).contains(&leaf_dev), "control: the meeting seats the leaf");
        resolver::mark_revoked(std::slice::from_ref(&leaf_dev));
        assert!(!may_start(&leaf_dev, &me, &none, Some(&meeting), no_friend), "a revoked leaf");
        // `seated` refuses it on its own too: the welcome ask and the shared ask read it directly.
        assert!(!seated(&meeting, &none).contains(&leaf_dev), "seated() kept a revoked leaf");
        resolver::clear_for_test();
    }

    /// A revoked or blocked device starts nothing, whatever else would count it: a
    /// member's, a friend's or one of our own.
    #[test]
    fn a_revoked_or_blocked_device_starts_no_key_exchange() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        crate::crdt::set_identity_resolver(resolver::resolve);
        let me = keys(1).1;
        let member = keys(2).1;
        let servers = one_server(false);
        let friend = |_: &str| true;
        resolver::seed_self(&me, &["t7-own-device".to_string()]);
        resolver::update("t7-member-device", &member);
        assert!(may_start("t7-member-device", &me, &servers, None, friend), "control: a member's friend's device");
        assert!(may_start("t7-own-device", &me, &servers, None, friend), "control: a device of ours");

        super::super::blocklist::block(&member);
        let blocked = may_start("t7-member-device", &me, &servers, None, friend);
        super::super::blocklist::unblock(&member);
        assert!(!blocked, "a blocked member's device");

        resolver::mark_revoked(&["t7-member-device".to_string(), "t7-own-device".to_string()]);
        assert!(!may_start("t7-member-device", &me, &servers, None, friend), "a revoked member's device");
        assert!(!may_start("t7-own-device", &me, &servers, None, friend), "a revoked device of ours");
        resolver::clear_for_test();
    }

    #[test]
    fn only_our_own_requests_count_as_a_friend() {
        assert!(counts_as_friend("accepted", "incoming"));
        assert!(counts_as_friend("accepted", "outgoing"));
        assert!(counts_as_friend("pending", "outgoing"));
        assert!(!counts_as_friend("pending", "incoming"), "a stranger's request earns no exchange");
        assert!(!counts_as_friend("declined", "outgoing"));
        assert!(!counts_as_friend("removed", "outgoing"));
    }
}
