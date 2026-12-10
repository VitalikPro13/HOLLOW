//! The device bound of each server room the node holds, for the relay pacer
//! (`relay_pace`, `WsCommand::RoomBound`): presence alone undercounts a room, because
//! hidden, held and fetch receivers are never listed (decision 6), and a door room's
//! every receiver is a member device.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;

use tokio::sync::mpsc::UnboundedSender;

use super::relay_pace::UNKNOWN_SERVER_DEVICES;
use super::resolver;
use super::types::PendingJoin;
use super::ws_client::WsCommand;
use crate::crdt::server_state::ServerState;
use crate::crypto::{LeafIdentity, MlsManager};
use crate::storage::MessageStore;

/// The other members' bound leaves in a server's MLS group (`MlsManager::other_bound_leaves`).
pub(crate) type Leaves<'a> = &'a dyn Fn(&str) -> Arc<Vec<LeafIdentity>>;

/// For a node that holds no MLS group.
pub(crate) fn no_leaves(_: &str) -> Arc<Vec<LeafIdentity>> {
    Arc::default()
}

/// How many devices the resolver links to each master, from one read of the link map: a
/// pass looks members up here, never scanning the map per member (HIGH 2 of the G2 review).
fn device_counts() -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (device, master) in resolver::all_links() {
        if device != master && !blind_for_test(&master) {
            *counts.entry(master).or_default() += 1;
        }
    }
    counts
}

#[cfg(test)]
static BLIND: std::sync::Mutex<Vec<String>> = std::sync::Mutex::new(Vec::new());

/// Harness: the pass reads no resolver link of `master`, as a node that never held its
/// roster (the harness shares one resolver between its nodes).
#[cfg(test)]
pub(crate) fn set_blind_for_test(master: &str, blind: bool) {
    let mut set = BLIND.lock().unwrap_or_else(|e| e.into_inner());
    set.retain(|m| m != master);
    if blind {
        set.push(master.to_string());
    }
}

#[cfg(test)]
fn blind_for_test(master: &str) -> bool {
    BLIND.lock().unwrap_or_else(|e| e.into_inner()).iter().any(|m| m == master)
}

#[cfg(not(test))]
fn blind_for_test(_master: &str) -> bool {
    false
}

/// An upper bound on the devices in `state`'s room. The relay charges a post for every
/// device there, hidden and held ones too, and co-member rosters never reach the resolver
/// (HOL-SEC-284): each member counts as the most devices anything we hold places under it
/// (the resolver, the server's authority view, its MLS leaves), at least one, plus our own
/// devices. No floor above one: it would price every single-device server at triple. A
/// server whose member list may still grow is priced as the biggest at the least.
fn server_bound(state: &ServerState, own_master: &str, counts: &HashMap<String, usize>, leaves: Leaves<'_>, unsettled: bool) -> u32 {
    let held = leaves(&state.server_id);
    let mut leafed: HashMap<&str, usize> = HashMap::new();
    for leaf in held.iter() {
        *leafed.entry(leaf.master.as_str()).or_default() += 1;
    }
    let devices = |m: &str| {
        let viewed = state.authority.entry(m).and_then(|e| e.auth.as_ref()).map_or(0, |a| a.counted.len());
        let linked = counts.get(m).copied().unwrap_or(0);
        linked.max(viewed).max(leafed.get(m).copied().unwrap_or(0)).max(1)
    };
    let members: usize = state.members.keys().map(|m| devices(m)).sum();
    let ours = counts.get(own_master).copied().unwrap_or(0).max(1);
    let bound = u32::try_from(members + ours).unwrap_or(u32::MAX);
    if unsettled { bound.max(UNKNOWN_SERVER_DEVICES) } else { bound }
}

/// The servers whose member list may still grow: a join under way, or one no member's
/// catch-up has finished for yet (`age_gate::is_settled`). Every one when the store is
/// unreadable.
pub(crate) fn unsettled(store: Option<&MessageStore>, server_states: &HashMap<String, ServerState>, pending: impl Fn(&str) -> bool) -> HashSet<String> {
    server_states
        .keys()
        .filter(|sid| pending(sid) || !store.is_some_and(|st| super::age_gate::is_settled(st, sid)))
        .cloned()
        .collect()
}

/// [`send`] for the node: what may still grow read from its database and pending joins,
/// the members' leaves from its MLS groups.
pub(crate) fn tell(
    ws_cmd_tx: &UnboundedSender<WsCommand>,
    (server_states, pending, mls): (&HashMap<String, ServerState>, &HashMap<String, PendingJoin>, Option<&MlsManager>),
    own_master: &str,
    (db_path, db_passphrase): (&str, &str),
    sent: &mut HashMap<String, u32>,
    all: bool,
) {
    let unsettled = if server_states.is_empty() {
        HashSet::new()
    } else {
        let store = MessageStore::lease(db_path, db_passphrase).ok();
        // Pending joins too: a join's unsettle ignores a failed store write.
        unsettled(store.as_deref(), server_states, |sid| pending.contains_key(sid))
    };
    let leaves = |sid: &str| mls.map(|m| m.other_bound_leaves(sid)).unwrap_or_default();
    send(ws_cmd_tx, server_states, own_master, sent, all, &unsettled, &leaves);
}

/// Tells ws_client every server room's bound that changed since the last call (`all`:
/// every one, as a fresh session's joins are about to be priced).
pub(crate) fn send(
    ws_cmd_tx: &UnboundedSender<WsCommand>,
    server_states: &HashMap<String, ServerState>,
    own_master: &str,
    sent: &mut HashMap<String, u32>,
    all: bool,
    unsettled: &HashSet<String>,
    leaves: Leaves<'_>,
) {
    forget_gone(ws_cmd_tx, server_states, sent);
    if server_states.is_empty() {
        return;
    }
    let counts = device_counts();
    for (room, state) in server_states {
        let devices = server_bound(state, own_master, &counts, leaves, unsettled.contains(room));
        if !all && sent.get(room) == Some(&devices) {
            continue;
        }
        sent.insert(room.clone(), devices);
        let _ = ws_cmd_tx.send(WsCommand::RoomBound { room_code: room.clone(), devices });
    }
}

/// Unbinds every room whose server we no longer hold, once it leaves `server_states`
/// (deleted, left, removed): a rejoin is priced as unknown again, never by the old bound,
/// and its next bound is sent even if it equals the old one. Each event-loop turn.
pub(crate) fn forget_gone(ws_cmd_tx: &UnboundedSender<WsCommand>, server_states: &HashMap<String, ServerState>, sent: &mut HashMap<String, u32>) {
    sent.retain(|room, _| {
        let held = server_states.contains_key(room);
        if !held {
            let _ = ws_cmd_tx.send(WsCommand::RoomUnbound { room_code: room.clone() });
        }
        held
    });
}

/// Tells ws_client the bound of a server we just founded, before its first frame: until
/// then its room would be priced as the biggest server's, and a burst at creation holds our
/// later frames for minutes (HOL-SEC-282). Only for a founding: its fresh self-certifying id
/// is known to no one else, so the room holds our own devices alone, while a joined
/// server's members fill in by pages and the relay lists only visible devices.
pub(crate) fn send_founded(ws_cmd_tx: &UnboundedSender<WsCommand>, state: &ServerState, own_master: &str) {
    let devices = server_bound(state, own_master, &device_counts(), &no_leaves, false);
    let _ = ws_cmd_tx.send(WsCommand::RoomBound { room_code: state.server_id.clone(), devices });
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::server_state::MemberInfo;
    use std::time::{Duration, Instant};

    fn id(n: usize, tag: u8) -> String {
        format!("12D3KooW{tag:02x}{n:044x}")
    }

    /// The design's reference user R (10 servers of 512 identities and 40 of 200, three
    /// devices each, 39,360 links): a pass reads the link map once, never once per member
    /// (HIGH 2 of the G2 code review: per-member scans took 1.6 s on an M4).
    #[test]
    fn room_bounds_pass_is_linear() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let identities = 10 * 512 + 40 * 200;
        for i in 0..identities {
            let devices: Vec<String> = (0..3).map(|k| id(i * 3 + k, 0xd0)).collect();
            resolver::update_many(&id(i, 0x4d), devices.iter().map(String::as_str));
        }
        let mut states = HashMap::new();
        let mut next = 0;
        for (count, size) in [(10, 512), (40, 200)] {
            for _ in 0..count {
                let sid = format!("{:040x}", next + 1);
                let mut st = ServerState::new(sid.clone(), "s".into(), id(next % identities, 0x4d));
                for j in 0..size {
                    let m = id((next + j) % identities, 0x4d);
                    st.members.insert(m.clone(), MemberInfo { peer_id: m, display_name: String::new() });
                }
                states.insert(sid, st);
                next += size;
            }
        }
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut sent = HashMap::new();
        let started = Instant::now();
        send(&tx, &states, &id(0, 0x4d), &mut sent, true, &HashSet::new(), &no_leaves);
        let took = started.elapsed();
        resolver::clear_for_test();
        let mut rooms = 0;
        while let Ok(WsCommand::RoomBound { room_code, devices }) = rx.try_recv() {
            let members = states[&room_code].members.len() as u32;
            assert_eq!(devices, members * 3 + 3, "three devices a member, and ours");
            rooms += 1;
        }
        assert_eq!(rooms, 50);
        // A quadratic pass takes tens of seconds here; CI's coverage build runs about 1 s.
        assert!(took < Duration::from_secs(3), "one pass over 13,120 members took {took:?}");
    }

    /// HOL-SEC-282 review L1: a server that leaves our states between two ticks is unbound
    /// at once, and its bound goes again when it is back, even unchanged.
    #[test]
    fn a_server_left_and_joined_again_is_unbound_then_bound_anew() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let sid = format!("{:040x}", 7);
        let me = id(1, 0x4d);
        let mut states = HashMap::new();
        states.insert(sid.clone(), ServerState::new(sid.clone(), "s".into(), me.clone()));
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut sent = HashMap::new();
        let drain = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<WsCommand>| {
            let mut out = Vec::new();
            while let Ok(c) = rx.try_recv() {
                out.push(match c {
                    WsCommand::RoomBound { room_code, devices } => format!("bound {room_code} {devices}"),
                    WsCommand::RoomUnbound { room_code } => format!("unbound {room_code}"),
                    _ => "other".into(),
                });
            }
            out
        };
        send(&tx, &states, &me, &mut sent, false, &HashSet::new(), &no_leaves);
        let first = drain(&mut rx);
        assert_eq!(first.len(), 1, "{first:?}");
        let state = states.remove(&sid).expect("held");
        forget_gone(&tx, &states, &mut sent);
        assert_eq!(drain(&mut rx), vec![format!("unbound {sid}")], "a server we no longer hold is unbound at once");
        states.insert(sid.clone(), state);
        send(&tx, &states, &me, &mut sent, false, &HashSet::new(), &no_leaves);
        assert_eq!(drain(&mut rx), first, "the same bound goes again once the server is back");
        resolver::clear_for_test();
    }

    fn server_of(n: usize, members: usize) -> ServerState {
        let sid = format!("{:040x}", n);
        let mut st = ServerState::new(sid, "s".into(), id(0, 0x4d));
        for j in 0..members {
            let m = id(j, 0x4d);
            st.members.insert(m.clone(), MemberInfo { peer_id: m, display_name: String::new() });
        }
        st
    }

    fn bounds_of(states: &HashMap<String, ServerState>, me: &str) -> HashMap<String, u32> {
        bounds_with(states, me, &HashSet::new(), &no_leaves)
    }

    fn bounds_with(states: &HashMap<String, ServerState>, me: &str, unsettled: &HashSet<String>, leaves: Leaves<'_>) -> HashMap<String, u32> {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        send(&tx, states, me, &mut HashMap::new(), true, unsettled, leaves);
        let mut out = HashMap::new();
        while let Ok(c) = rx.try_recv() {
            if let WsCommand::RoomBound { room_code, devices } = c {
                out.insert(room_code, devices);
            }
        }
        out
    }

    /// HOL-SEC-284: 512 identities of three devices each, none of whose rosters reached
    /// the resolver (co-members' never do), are 1,536 devices the relay charges a post
    /// for: placed by the server's authority view or its MLS leaves, the bound never sits
    /// below them.
    #[test]
    fn members_the_resolver_cannot_place_count_their_known_devices() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let mut st = server_of(1, 512);
        let mut view = crate::crdt::authority::AuthorityView::judging();
        for j in 0..256 {
            let counted = (0..3).map(|k| id(j * 3 + k, 0xd0)).collect();
            let auth = crate::identity::roster::Authority { counted, ..Default::default() };
            view.insert(id(j, 0x4d), crate::crdt::authority::ViewEntry { key: Some("k".into()), auth: Some(auth) });
        }
        st.authority = Arc::new(view);
        let sid = st.server_id.clone();
        let states = HashMap::from([(sid.clone(), st)]);
        let leaves = |_: &str| Arc::new((256..512).flat_map(|j| (0..3).map(move |k| LeafIdentity { device: id(j * 3 + k, 0xd0), master: id(j, 0x4d) })).collect());
        let bound = bounds_with(&states, &id(0, 0x4d), &HashSet::new(), &leaves)[&sid];
        let unplaced = bounds_of(&states, &id(0, 0x4d))[&sid];
        resolver::clear_for_test();
        assert!(bound >= 512 * 3, "512 three-device members bounded at {bound}");
        assert_eq!(unplaced, 256 * 3 + 256 + 1, "a member nothing places counts as one device");
    }

    /// A member with more devices than the reference identity counts them all, from the
    /// server's authority view or its MLS leaves, whichever places more.
    #[test]
    fn a_member_counts_its_most_known_devices() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let (viewed, leafed) = (id(1, 0x4d), id(2, 0x4d));
        let mut st = server_of(2, 3);
        let mut view = crate::crdt::authority::AuthorityView::judging();
        let counted = (0..5).map(|k| id(100 + k, 0xd0)).collect();
        let auth = crate::identity::roster::Authority { counted, ..Default::default() };
        view.insert(viewed.clone(), crate::crdt::authority::ViewEntry { key: Some("k".into()), auth: Some(auth) });
        st.authority = Arc::new(view);
        let sid = st.server_id.clone();
        let states = HashMap::from([(sid.clone(), st)]);
        let leaves = |s: &str| {
            assert_eq!(s, sid, "the server's own group");
            Arc::new((0..7).map(|k| LeafIdentity { device: id(200 + k, 0xd0), master: leafed.clone() }).collect())
        };
        let bound = bounds_with(&states, &id(0, 0x4d), &HashSet::new(), &leaves)[&sid];
        resolver::clear_for_test();
        // Ours at one, five viewed, seven leaves, and our own device again.
        assert_eq!(bound, 1 + 5 + 7 + 1);
    }

    /// A server whose member list may still grow (a join's skeleton, a catch-up not done)
    /// is never bounded below the biggest server, however few members it holds yet.
    #[test]
    fn an_unsettled_server_is_priced_as_unknown_at_the_least() {
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let (small, big) = (server_of(3, 2), server_of(4, 1600));
        let (s1, s2) = (small.server_id.clone(), big.server_id.clone());
        let states = HashMap::from([(s1.clone(), small), (s2.clone(), big)]);
        let unsettled = HashSet::from([s1.clone(), s2.clone()]);
        let bounds = bounds_with(&states, &id(0, 0x4d), &unsettled, &no_leaves);
        let settled = bounds_of(&states, &id(0, 0x4d));
        resolver::clear_for_test();
        assert_eq!(bounds[&s1], UNKNOWN_SERVER_DEVICES, "a skeleton of two members");
        assert_eq!(bounds[&s2], 1600 + 1, "a server already past the unknown price keeps its count");
        assert_eq!(settled[&s1], 2 + 1, "settled, it is bounded by what it holds");
    }

    /// The node's pass reads its MLS group: a member with four leafed devices counts four.
    #[test]
    fn the_node_counts_a_members_leaves_from_its_group() {
        use crate::crypto::mls_manager_test_keys::{bound, keypair};
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("rb.db").to_string_lossy().into_owned();
        let pass = "ab".repeat(32);
        let (me, member) = (keypair(1).peer_id(), keypair(3).peer_id());
        let mut st = ServerState::new(format!("{:040x}", 9), "s".into(), me.clone());
        for m in [&me, &member] {
            st.members.insert(m.clone(), MemberInfo { peer_id: m.clone(), display_name: String::new() });
        }
        let sid = st.server_id.clone();
        super::super::age_gate::init_settled(&MessageStore::open(&path, &pass).unwrap(), [sid.as_str()].into_iter());
        let (mut owner, _) = bound(1, 2);
        owner.create_group(&sid).unwrap();
        let joiners: Vec<_> = (10..14u8).map(|d| bound(3, d)).collect();
        let kps: Vec<_> = joiners.iter().map(|(m, id)| (id.clone(), crate::crypto::throwaway_key_package_for_test(m, &sid))).collect();
        owner.add_members_batch(&sid, &kps).unwrap();
        owner.merge_pending_commit(&sid).unwrap();
        let states = HashMap::from([(sid.clone(), st)]);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        tell(&tx, (&states, &HashMap::new(), Some(&owner)), &me, (&path, &pass), &mut HashMap::new(), true);
        resolver::clear_for_test();
        let Ok(WsCommand::RoomBound { devices, .. }) = rx.try_recv() else { panic!("no bound") };
        // Ours at one, the member's four leaves, and our own device again.
        assert_eq!(devices, 1 + 4 + 1);
    }

    /// The unsettled servers: a pending join, one whose settled mark is missing, and every
    /// one when the store cannot be read.
    #[test]
    fn unsettled_reads_pending_joins_and_the_settled_mark() {
        let tmp = crate::test_tmp::tempdir().unwrap();
        let path = tmp.path().join("rb.db").to_string_lossy().into_owned();
        let store = MessageStore::open(&path, &"ab".repeat(32)).unwrap();
        let (held, joined, pending) = (server_of(5, 1), server_of(6, 1), server_of(7, 1));
        let (h, j, p) = (held.server_id.clone(), joined.server_id.clone(), pending.server_id.clone());
        super::super::age_gate::init_settled(&store, [h.as_str(), p.as_str()].into_iter());
        let states = HashMap::from([(h.clone(), held), (j.clone(), joined), (p.clone(), pending)]);
        let got = unsettled(Some(&store), &states, |s| s == p);
        assert_eq!(got, HashSet::from([j.clone(), p.clone()]), "a join with no catch-up done, and a pending join");
        super::super::age_gate::note_settled(&store, &j);
        assert_eq!(unsettled(Some(&store), &states, |_| false), HashSet::new(), "both settle");
        assert_eq!(unsettled(None, &states, |_| false).len(), 3, "an unreadable store settles nothing");
    }
}
