//! Hostile review of T2 (B/t2-rev, Nov 21). Each test asserts the behaviour the design
//! and R-CH-10 / R-CH-16 promise; a RED test is a finding.
#![cfg(test)]

use std::collections::{HashMap, HashSet};

use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::ChannelAsks;
use crate::node::history_fill::{FillAsk, Want};
use crate::node::resolver;
use crate::node::sync_handler::{self, IncomingPage, Via};
use crate::node::types::{HavenMessage, MessageEnvelope, SyncMessageItem};
use crate::storage::MessageStore;
use base64::Engine as _;

fn open() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
}

/// The receiving device's identity: a member too, as a page lands only for a channel we
/// may still read (fix round N5).
fn us() -> String {
    crate::crdt::testkeys::keys(3).1
}

fn server_with_member() -> (ServerState, NativeKeypair, String, String) {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    let member = keys(2).1;
    for (n, peer) in [(2u8, member.clone()), (3, us())] {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: peer, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    (state, keys(1).0, owner, member)
}

fn find_ask(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::Object(m) => {
            if let Some(n) = m.get("ask").and_then(|a| a.as_u64()) {
                return Some(n);
            }
            m.values().find_map(find_ask)
        }
        serde_json::Value::Array(a) => a.iter().find_map(find_ask),
        _ => None,
    }
}

/// The nonce of the newest ask carried to `device`.
fn sent_nonce(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>, device: &str) -> u64 {
    let mut found = None;
    while let Ok(cmd) = rx.try_recv() {
        if let crate::node::ws_client::WsCommand::Carry { device: d, json, .. } = cmd
            && d == device
        {
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            found = find_ask(&v).or(found);
        }
    }
    found.expect("an ask with a nonce went out")
}

fn signed(k: &NativeKeypair, sid: &str, cid: &str, mid: &str, ts: i64) -> SyncMessageItem {
    let pk = base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf());
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(mid), reply_to: None, file_id: None, order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None,
    };
    let (sig, pk) = crate::node::crypto_handler::sign_message_versioned(k, &pk, "ch", &format!("{sid}:{cid}"), &k.peer_id(), ts, &extras, mid);
    serde_json::from_value(serde_json::json!({
        "s": k.peer_id(), "t": mid, "ts": ts, "mid": mid, "sig": sig, "pk": pk, "order_us": ts * 1000,
    }))
    .unwrap()
}

fn room(sid: &str, devices: &[&str]) -> HashMap<String, HashSet<String>> {
    HashMap::from([(sid.to_string(), devices.iter().map(|d| d.to_string()).collect())])
}

/// A: a member back from away holds nothing of a channel made while it was gone (no
/// row, no hole). Its tail goes to another such member, who honestly answers an empty
/// start; the confirm goes to the owner, who holds rows. Those rows land with NO hole:
/// the device holds only the newest page yet answers as a full holder from then on.
#[test]
fn rev_a_rows_from_a_confirm_on_a_holeless_claim_land_without_a_hole() {
    let _g = resolver::test_lock();
    let (state, okp, owner, member) = server_with_member();
    let sid = state.server_id.clone();
    let general = format!("{}-general", &sid[..8]);
    let s = open();
    assert!(sync_handler::needs_tail(&s, &sid, &general), "precondition: nothing held, the channel is tailed");
    let mut asks = ChannelAsks::with_seed(31);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let now = std::time::Instant::now();
    // The tail goes to the member (the only one in the room yet).
    let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::Tail };
    sync_handler::dispatch_fill_ask(&mut asks, &s, &state, &room(&sid, &[&member]), &us(), &tx, &mut Via::Carry, ask, now);
    let tail = sent_nonce(&mut rx, &member);
    let empty = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(tail), gap_seen: None, changes_seen: None };
    sync_handler::receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &us(), empty, false).expect("our tail's answer");
    assert!(asks.claim_of(&sid, &general).is_some_and(|c| c.by == member), "precondition: the member's empty start is a claim");
    // The owner comes online: the confirm goes to it.
    let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::Confirm };
    sync_handler::dispatch_fill_ask(&mut asks, &s, &state, &room(&sid, &[&member, &owner]), &us(), &tx, &mut Via::Carry, ask, now);
    let confirm = sent_nonce(&mut rx, &owner);
    let since = i64::try_from(state.member_since(&owner).expect("the owner's span")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    // The owner's newest rows; the channel holds more below them.
    let messages: Vec<SyncMessageItem> = (1..=4).map(|i| signed(&okp, &sid, &general, &format!("rev-a-{i}"), since + i)).collect();
    let page = IncomingPage { newest_first: false, messages, total: 4, has_more: Some(true), held_from: None, ask: Some(confirm), gap_seen: None, changes_seen: None };
    let landed = sync_handler::receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &owner, &us(), page, false).expect("our confirm's answer");
    assert_eq!(landed.new_count, 4, "precondition: the owner's rows landed");
    assert!(asks.claim_of(&sid, &general).is_none(), "precondition: the claim was voided by rows below it");
    assert!(
        s.channel_hole(&sid, &general).is_some(),
        "the newest page of a channel landed with no hole: this device now answers as a full holder (held_from = {:?})",
        s.channel_held_from(&sid, &general)
    );
}

/// B: a hole from before T2 (all_from = 0, the 0.14 default, also every
/// scrub-made hole) is closed by ONE non-creator member's empty start, with no second
/// identity and no claimed state kept (R-CH-16).
#[test]
fn rev_b_one_member_closes_a_legacy_hole_alone() {
    let _g = resolver::test_lock();
    let (state, _okp, owner, member) = server_with_member();
    let sid = state.server_id.clone();
    let general = format!("{}-general", &sid[..8]);
    assert_eq!(sync_handler::channel_creator(&state, &general).as_deref(), Some(owner.as_str()), "precondition: the member is not the creator");
    const T: i64 = 1_700_000_000_000;
    let s = open();
    s.conn_execute_for_test(&format!("INSERT INTO channel_sync_holes (server_id, channel_id, below, all_from) VALUES ('{sid}', '{general}', {T}, 0)"));
    s.insert_channel_message(&sid, &general, "alice", "x", false, T + 10, None, None, Some("held-1"), None, None, Some((T + 10) * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    assert_eq!(s.channel_held_from(&sid, &general), Some(T + 10), "precondition: a partial holder");
    let mut asks = ChannelAsks::with_seed(32);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let now = std::time::Instant::now();
    let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::Fill };
    sync_handler::dispatch_fill_ask(&mut asks, &s, &state, &room(&sid, &[&member]), &us(), &tx, &mut Via::Carry, ask, now);
    let fill = sent_nonce(&mut rx, &member);
    let empty = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(fill), gap_seen: None, changes_seen: None };
    sync_handler::receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &us(), empty, false).expect("our fill's answer");
    let held = s.channel_held_from(&sid, &general);
    assert!(
        s.channel_hole(&sid, &general).is_some() || asks.claim_of(&sid, &general).is_some(),
        "one non-creator member closed the hole alone: held_from now {held:?}, known = {:?}",
        s.channel_start_known_by(&sid, &general)
    );
}

/// C: 0.14-interop. A 0.14 holder ignores after_mid and serves `timestamp > since`, so
/// the keyset next page (since = the page's newest millisecond) skips the rest of that
/// millisecond. trim_to_ask assumes the opposite ("re-serves a keyset page's cursor
/// millisecond").
#[test]
fn rev_c_a_keyset_next_page_to_an_old_app_loses_the_cursor_millisecond() {
    let holder = open();
    for i in 0..199i64 {
        holder.insert_channel_message("srv", "ch", "alice", "x", false, 1_000 + i, None, None, Some(&format!("a{i:03}")), None, None, Some((1_000 + i) * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    }
    for i in 0..3 {
        holder.insert_channel_message("srv", "ch", "bob", "x", false, 5_000, None, None, Some(&format!("z{i}")), None, None, Some(5_000_000 + i), None, crate::storage::messages::RowV4::NONE).unwrap();
    }
    let asker = open();
    let old = |msg: HavenMessage| match msg {
        HavenMessage::ChannelSyncRequest { server_id, channel_id, since_timestamp, sender_timestamps, gap, partial_ok, until, .. } => HavenMessage::ChannelSyncRequest {
            server_id, channel_id, since_timestamp, sender_timestamps, gap, partial_ok, until,
            newest_first: false, limit: None, from_row: None, until_mid: None, after_mid: None, ask: None, gap_after: None, changes: None, changes_after: None, mids: None, },
        other => other,
    };
    let mut seen: HashSet<String> = HashSet::new();
    let mut env = sync_handler::answer_request(&holder, &old(sync_handler::channel_sync_request(&asker, "srv", "ch", true)));
    let mut first = true;
    for _ in 0..10 {
        let MessageEnvelope::ChannelSyncBatch { messages, has_more, .. } = &env else { panic!("a batch") };
        seen.extend(messages.iter().filter_map(|m| m.mid.clone()));
        if *has_more != Some(true) {
            break;
        }
        let end = sync_handler::asc_page_end(messages, !first).expect("a page end");
        first = false;
        env = sync_handler::answer_request(&holder, &old(sync_handler::channel_next_page_request(&asker, "srv", "ch", end, 1, true)));
    }
    assert_eq!(seen.len(), 202, "rows a 0.14 holder never served: {:?}", ["z0", "z1", "z2"].iter().filter(|m| !seen.contains(**m)).collect::<Vec<_>>());
}

/// E: an empty start nobody could confirm keeps nothing (no hole to claim); the design
/// says "the next session tails again", but the first live post makes the channel look
/// held whole: no tail ever again, and the device answers as a full holder.
#[test]
fn rev_e_an_unconfirmed_empty_start_turns_into_a_full_holder_at_the_first_live_post() {
    let _g = resolver::test_lock();
    let (state, _okp, _owner, member) = server_with_member();
    let sid = state.server_id.clone();
    let general = format!("{}-general", &sid[..8]);
    let s = open();
    let mut asks = ChannelAsks::with_seed(33);
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let now = std::time::Instant::now();
    let ask = FillAsk { sid: sid.clone(), cid: general.clone(), want: Want::Tail };
    sync_handler::dispatch_fill_ask(&mut asks, &s, &state, &room(&sid, &[&member]), &us(), &tx, &mut Via::Carry, ask, now);
    let tail = sent_nonce(&mut rx, &member);
    let empty = IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(tail), gap_seen: None, changes_seen: None };
    sync_handler::receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &us(), empty, false).expect("our tail's answer");
    // drive_history_fill's close: listed for a silence, nobody else to confirm.
    let listed = |_: &str| true;
    let nobody = |_: &str, _: &str| Vec::new();
    assert!(asks.claims_due(now, &listed, &nobody).is_empty());
    let due = asks.claims_due(now + crate::node::channel_asks::CHANNEL_ASK_SILENCE * 2, &listed, &nobody);
    assert_eq!(due.len(), 1, "precondition: the claim closes unconfirmed");
    if s.channel_hole(&sid, &general).is_some() {
        s.claim_channel_hole(&sid, &general, &member, 1).unwrap();
    }
    // A live post lands (anyone posts).
    s.insert_channel_message(&sid, &general, "alice", "x", false, 9_000_000_000_000, None, None, Some("live-1"), None, None, Some(9_000_000_000_000_000), None, crate::storage::messages::RowV4::NONE).unwrap();
    assert!(
        sync_handler::needs_tail(&s, &sid, &general) || s.channel_held_from(&sid, &general).is_some(),
        "one member's unconfirmed word plus one live post made this device a full holder"
    );
}

/// F: S8's "visibility gain" fires for a channel that is simply NEW: every online
/// member, its creator included, opens an eager hole for a channel made after the
/// session's baseline scan, so nobody ever answers it as a full holder (B1 again).
#[test]
fn rev_f_a_channel_made_after_the_baseline_scan_opens_an_eager_hole_on_its_creator() {
    use crate::crdt::operations::CrdtPayload;
    let _g = resolver::test_lock();
    let (mut state, _okp, owner, _member) = server_with_member();
    let sid = state.server_id.clone();
    let s = open();
    let mut history = crate::node::history_fill::HistoryFill::default();
    let now = std::time::Instant::now();
    assert!(history.scan(&sid, sync_handler::fill_views(&s, &state, &sid, &owner), now).is_empty(), "precondition: the baseline");
    state
        .author_checked(CrdtPayload::ChannelAdded { channel_id: "fresh".into(), name: "fresh".into(), category: None, channel_type: String::new() })
        .expect("the owner makes a channel");
    assert_eq!(sync_handler::channel_creator(&state, "fresh").as_deref(), Some(owner.as_str()), "precondition: the owner made it");
    // As drive_history_fill does on the next scan.
    let gained = history.scan(&sid, sync_handler::fill_views(&s, &state, &sid, &owner), now);
    let drift = i64::try_from(crate::crdt::hlc::MAX_DRIFT_MS).unwrap();
    let live_from = crate::node::types::now_ms() - drift;
    if !gained.is_empty() {
        s.open_top_holes(&sid, &gained, i64::MAX, live_from).unwrap();
    }
    let ts = crate::node::types::now_ms();
    s.insert_channel_message(&sid, "fresh", &owner, "first post", true, ts, None, None, Some("fresh-1"), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE).unwrap();
    assert!(
        s.channel_hole(&sid, "fresh").is_none(),
        "the creator of a brand-new channel lacks its history (gained {gained:?}, held_from {:?})",
        s.channel_held_from(&sid, "fresh")
    );
}
