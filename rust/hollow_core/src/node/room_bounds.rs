//! The device bound of each server room the node holds, for the relay pacer
//! (`relay_pace`, `WsCommand::RoomBound`): presence alone undercounts a room, because
//! hidden, held and fetch receivers are never listed (decision 6), and a door room's
//! every receiver is a member device.

use std::collections::HashMap;

use tokio::sync::mpsc::UnboundedSender;

use super::resolver;
use super::ws_client::WsCommand;
use crate::crdt::server_state::ServerState;

/// How many devices the resolver links to each master, from one read of the link map: a
/// pass looks members up here, never scanning the map per member (HIGH 2 of the G2 review).
fn device_counts() -> HashMap<String, usize> {
    let mut counts: HashMap<String, usize> = HashMap::new();
    for (device, master) in resolver::all_links() {
        if device != master {
            *counts.entry(master).or_default() += 1;
        }
    }
    counts
}

/// An upper bound on the devices in `state`'s room: each member's devices (at least one),
/// and ours.
fn server_bound(state: &ServerState, own_master: &str, counts: &HashMap<String, usize>) -> u32 {
    let devices = |m: &str| counts.get(m).copied().unwrap_or(0).max(1);
    let members: usize = state.members.keys().map(|m| devices(m)).sum();
    u32::try_from(members + devices(own_master)).unwrap_or(u32::MAX)
}

/// Tells ws_client every server room's bound that changed since the last call (`all`:
/// every one, as a fresh session's joins are about to be priced).
pub(crate) fn send(
    ws_cmd_tx: &UnboundedSender<WsCommand>,
    server_states: &HashMap<String, ServerState>,
    own_master: &str,
    sent: &mut HashMap<String, u32>,
    all: bool,
) {
    forget_gone(ws_cmd_tx, server_states, sent);
    if server_states.is_empty() {
        return;
    }
    let counts = device_counts();
    for (room, state) in server_states {
        let devices = server_bound(state, own_master, &counts);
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
    let devices = server_bound(state, own_master, &device_counts());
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
        send(&tx, &states, &id(0, 0x4d), &mut sent, true);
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
        send(&tx, &states, &me, &mut sent, false);
        let first = drain(&mut rx);
        assert_eq!(first.len(), 1, "{first:?}");
        let state = states.remove(&sid).expect("held");
        forget_gone(&tx, &states, &mut sent);
        assert_eq!(drain(&mut rx), vec![format!("unbound {sid}")], "a server we no longer hold is unbound at once");
        states.insert(sid.clone(), state);
        send(&tx, &states, &me, &mut sent, false);
        assert_eq!(drain(&mut rx), first, "the same bound goes again once the server is back");
        resolver::clear_for_test();
    }
}
