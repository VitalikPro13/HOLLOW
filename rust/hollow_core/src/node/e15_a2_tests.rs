//! A2 (HISTORY_SYNC_PLAN §3.4): a member back from a long absence takes a channel newest
//! first once its first catch-up page offers more than `RETURN_TAIL_MISSING` rows it does
//! not hold, and vouches only from the return's hole top until the fill comes down.

use std::collections::HashMap;

use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::{ChannelAsks, Held, Holder, Shape, Slot, Standing};
use crate::node::resolver;
use crate::node::sync_handler::{self, IncomingPage, PageShape, RETURN_TAIL_MISSING};
use crate::node::types::{HavenMessage, MessageEnvelope, SyncMessageItem};
use crate::storage::MessageStore;
use base64::Engine as _;

fn open() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
}

fn us() -> String {
    crate::crdt::testkeys::keys(3).1
}

fn server_with_member() -> (ServerState, NativeKeypair, String, String) {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    for (n, peer) in [(2u8, keys(2).1), (3, us())] {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: peer, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    (state, keys(1).0, owner, keys(2).1)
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

/// One test world: our store holding `base` rows of #general a day old, a catch-up asked
/// of the member as `send_catch_up` and its blocking build record it.
struct World {
    state: ServerState,
    okp: NativeKeypair,
    member: String,
    sid: String,
    general: String,
    since: i64,
    s: MessageStore,
    asks: ChannelAsks,
    nonce: u64,
    held: Held,
}

fn world(base: usize) -> World {
    let (state, okp, owner, member) = server_with_member();
    let sid = state.server_id.clone();
    let general = format!("{}-general", &sid[..8]);
    let since = i64::try_from(state.member_since(&owner).expect("the owner's span")).unwrap();
    let s = open();
    for i in 0..base {
        let ts = since - 86_400_000 + i as i64;
        s.insert_channel_message(&sid, &general, &owner, "x", false, ts, None, None, Some(&format!("base-{i:05}")), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }
    let mut asks = ChannelAsks::with_seed(41);
    let now = std::time::Instant::now();
    let holder = Holder { device: member.clone(), master: resolver::resolve(&member), standing: Standing::Established };
    assert_eq!(asks.start_catch_up(&sid, &general, std::slice::from_ref(&holder), now).as_deref(), Some(member.as_str()));
    let request = sync_handler::channel_sync_request(&s, &sid, &general, true);
    let held = sync_handler::held_in_ask(&s, &request).expect("a first ask counts its own rows");
    let from_row = sync_handler::catch_up_ask_from_row(&s, &sid, &general);
    let nonce = asks.record(&sid, &general, &member, Slot::Catch, Shape::Asc { after: None, from_row, walk: false }, None, now).expect("recorded");
    asks.set_held(nonce, held);
    // Every page row lies past the owner's span start and at or before our clock.
    std::thread::sleep(std::time::Duration::from_millis(400));
    World { state, okp, member, sid, general, since, s, asks, nonce, held }
}

/// The first page of the catch-up: the 200 oldest rows the member says we miss, of `total`.
fn first_page(w: &World, total: u32) -> IncomingPage {
    let messages = (1..=200).map(|i| signed(&w.okp, &w.sid, &w.general, &format!("new-{i:05}"), w.since + i)).collect();
    IncomingPage { newest_first: false, messages, total, has_more: Some(true), held_from: None, ask: Some(w.nonce), gap_seen: None, changes_seen: None }
}

fn land(w: &mut World, page: IncomingPage) -> sync_handler::PageLanded {
    sync_handler::receive_channel_page(&w.s, &mut w.asks, Some(&w.state), &w.sid, &w.general, &w.member, &us(), page, false).expect("our ask's answer")
}

fn land_first(w: &mut World, total: u32) -> sync_handler::PageLanded {
    let page = first_page(w, total);
    land(w, page)
}

fn newest_first_without_cursor(m: &HavenMessage) -> bool {
    matches!(m, HavenMessage::ChannelSyncRequest { newest_first: true, until: None, after_mid: None, .. })
}

fn ask_of(m: &HavenMessage) -> Option<u64> {
    match m {
        HavenMessage::ChannelSyncRequest { ask, .. } => *ask,
        _ => None,
    }
}

#[test]
fn held_in_ask_counts_the_rows_a_first_catch_up_names_and_its_oldest_watermark() {
    let _g = resolver::test_lock();
    let w = world(150);
    assert_eq!(w.held.rows, 150, "every row inside the lookback is re-served, so it counts as held");
    let newest = w.since - 86_400_000 + 149;
    assert_eq!(w.held.from, newest - crate::storage::messages::SYNC_LOOKBACK_MS, "the hole's floor is our newest row's lookback");
    let next = sync_handler::channel_next_page_request(&w.s, &w.sid, &w.general, (newest, "base-00149".into()), 1, false);
    assert_eq!(sync_handler::held_in_ask(&w.s, &next), None, "a next page is no first ask");
}

/// A sender quiet for weeks never drags the return's floor down to its own old mark:
/// all we missed away lies above our newest row's lookback.
#[test]
fn a_quiet_senders_old_mark_never_lowers_the_returns_floor() {
    let _g = resolver::test_lock();
    let w = world(50);
    let old = w.since - 30 * 86_400_000;
    w.s.insert_channel_message(&w.sid, &w.general, "quiet", "x", false, old, None, None, Some("quiet-1"), None, None, Some(old * 1000), None, crate::storage::messages::RowV4::NONE)
        .unwrap();
    let request = sync_handler::channel_sync_request(&w.s, &w.sid, &w.general, true);
    let HavenMessage::ChannelSyncRequest { sender_timestamps, .. } = &request else { panic!("a channel ask") };
    assert_eq!(sender_timestamps.get("quiet"), Some(&(old - crate::storage::messages::SYNC_LOOKBACK_MS)), "precondition: the quiet sender is asked from its own mark");
    let held = sync_handler::held_in_ask(&w.s, &request).unwrap();
    assert_eq!(held.from, w.held.from, "the quiet sender's mark moved the floor");
    assert_eq!(held.rows, 51, "its row is re-served too, so it counts as held");
}

/// The return's newest rows come one round trip after its first page: the same holder is
/// asked for the newest page at once, never the next ascending one, and the device vouches
/// only from the hole's top (decision 4), never for the rows it held before it left.
#[test]
fn a_first_page_past_the_threshold_turns_the_channel_newest_first() {
    let _g = resolver::test_lock();
    let mut w = world(100);
    let landed = land_first(&mut w, 100 + RETURN_TAIL_MISSING + 1);
    assert_eq!(landed.new_count, 200, "the first page's rows land");
    let (to, next) = landed.next.expect("the newest page is asked at once");
    assert_eq!(to, w.member, "of the holder that just answered");
    assert!(newest_first_without_cursor(&next), "the next ask is not the newest page: {next:?}");
    assert!(!landed.completed, "the turn completed before the newest rows came");
    assert_eq!(landed.progress, Some((200, 100 + RETURN_TAIL_MISSING + 1, false)), "the turn's page brought no progress line");
    let hole = w.s.channel_hole(&w.sid, &w.general).expect("a return's hole");
    assert_eq!(hole.from, w.held.from, "the hole starts at our own oldest watermark, never at a page's row");
    assert!(!hole.eager() && hole.claimed_by.is_none() && hole.live_from.is_none());
    assert!(hole.below >= w.since + 200 && hole.below <= super::types::now_ms(), "the hole's top is our clock at the turn");
    assert_eq!(w.s.channel_held_from(&w.sid, &w.general), Some(i64::MAX), "while it lacks the top, it vouches for nothing");
    assert!(!w.asks.catch_in_flight(&w.sid, &w.general, std::time::Instant::now()), "the catch-up slot ended, so nothing waits on it");
    assert!(w.asks.fill_in_flight(&w.sid, &w.general, std::time::Instant::now()), "the newest page holds the fill slot");
    let later = std::time::Instant::now() + std::time::Duration::from_secs(2);
    assert_eq!(w.asks.history.flush(later, false), vec![(w.sid.clone(), 200)], "the turn's rows never complete");

    // The newest page lands: the hole comes down to its bottom row and the device vouches
    // from there, still never for its old rows.
    let messages: Vec<SyncMessageItem> = (301..=400).map(|i| signed(&w.okp, &w.sid, &w.general, &format!("new-{i:05}"), w.since + i)).collect();
    let page = IncomingPage { newest_first: true, messages, total: 100, has_more: Some(true), held_from: None, ask: ask_of(&next), gap_seen: None, changes_seen: None };
    assert_eq!(land(&mut w, page).new_count, 100);
    let hole = w.s.channel_hole(&w.sid, &w.general).expect("the fill goes on");
    assert_eq!((hole.below, hole.below_mid.as_deref()), (w.since + 301, Some("new-00301")), "the hole's top is the newest page's bottom");
    let x = w.s.channel_held_from(&w.sid, &w.general).expect("a partial holder");
    assert_eq!(x, w.since + 302);
    let (page, _) = sync_handler::build_channel_sync_batch(&w.s, &w.sid, &w.general, 0, &HashMap::new(), None, true, None, PageShape::default()).expect("a page");
    let MessageEnvelope::ChannelSyncBatch { messages, held_from, .. } = page else { panic!("a batch") };
    assert_eq!(held_from, Some(x), "a page we serve says where we vouch from");
    assert!(messages.iter().all(|m| m.ts >= x), "we served a row from inside our own hole");
}

/// The threshold counts rows we do NOT hold: a busy channel's lookback re-serves our own
/// recent rows, which never turn it.
#[test]
fn the_threshold_counts_only_rows_we_do_not_hold() {
    let _g = resolver::test_lock();
    let mut w = world(1_000);
    assert_eq!(w.held.rows, 1_000);
    let landed = land_first(&mut w, 1_000 + RETURN_TAIL_MISSING);
    assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "exactly the threshold missed turned the channel");
    let (_, next) = landed.next.expect("the ascending catch-up goes on");
    assert!(matches!(next, HavenMessage::ChannelSyncRequest { newest_first: false, after_mid: Some(_), .. }), "not the next ascending page: {next:?}");

    let mut w = world(1_000);
    let landed = land_first(&mut w, 1_000 + RETURN_TAIL_MISSING + 1);
    assert!(landed.next.as_ref().is_some_and(|(_, m)| newest_first_without_cursor(m)), "one row past the threshold did not turn it");
    assert!(w.s.channel_hole(&w.sid, &w.general).is_some());
}

/// Only a first page of a catch-up we counted turns: a page of an ask with no count
/// (a next page, an ask aside) follows as before, whatever its `total`.
#[test]
fn only_a_counted_first_catch_up_page_turns() {
    let _g = resolver::test_lock();
    let mut w = world(10);
    let nonce = w.asks.record(&w.sid, &w.general, &w.member, Slot::Aside, Shape::Asc { after: None, from_row: None, walk: false }, None, std::time::Instant::now()).unwrap();
    let mut page = first_page(&w, 50_000);
    page.ask = Some(nonce);
    land(&mut w, page);
    assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "an ask aside turned the channel");
}

/// A cleared channel keeps its ascending catch-up (its asks count what the clear took,
/// AR-39), and a channel with a hole open never opens a second one.
#[test]
fn a_cleared_channel_or_one_with_a_hole_never_turns() {
    let _g = resolver::test_lock();
    let mut w = world(100);
    w.s.conn_execute_for_test(&format!(
        "INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES ('{}', '{}', {})",
        w.sid, w.general, w.since - 86_400_000 - 10
    ));
    land_first(&mut w, 100_000);
    assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "a cleared channel turned");

    let mut w = world(100);
    w.s.conn_execute_for_test(&format!(
        "INSERT INTO channel_sync_holes (server_id, channel_id, below, all_from) VALUES ('{}', '{}', {}, 5)",
        w.sid, w.general, w.since - 86_400_000
    ));
    let before = w.s.channel_hole(&w.sid, &w.general);
    land_first(&mut w, 100_000);
    assert_eq!(w.s.channel_hole(&w.sid, &w.general), before, "a second hole replaced the first");
}

/// The return's bounds are ours: a page whose rows reach far below or above them moves
/// neither the hole's floor nor its top.
#[test]
fn a_pages_rows_never_set_the_returns_bounds() {
    let _g = resolver::test_lock();
    let mut w = world(100);
    let mut page = first_page(&w, 100_000);
    page.messages.truncate(199);
    page.messages.push(signed(&w.okp, &w.sid, &w.general, "new-early", w.since + 250));
    let before = super::types::now_ms();
    land(&mut w, page);
    let hole = w.s.channel_hole(&w.sid, &w.general).expect("turned");
    assert_eq!(hole.from, w.held.from);
    assert!(hole.below >= before, "the top came from a page");
}

/// A return's hole lies in the middle: it narrows what the device vouches for, never
/// where its history begins (the archive and the empty state read that).
#[test]
fn a_returns_hole_never_moves_where_history_begins() {
    let s = open();
    let post = |mid: &str, ts: i64| {
        s.insert_channel_message("s", "c", "alice", "x", false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
            .unwrap()
    };
    post("old-1", 1_000);
    post("old-2", 2_000);
    assert!(s.open_return_hole("s", "c", 5_000, 9_000).unwrap());
    post("new-1", 9_500);
    assert_eq!(s.channel_held_from("s", "c"), Some(9_500), "precondition: it vouches only from the hole's top");
    assert_eq!(s.channel_history_coverage("s", "c").unwrap(), None, "a gap in the middle was told as a later start");
    // A hole with nothing held below it is a later start, as before.
    assert!(s.open_return_hole("s", "d", 5_000, 9_000).unwrap());
    post_in(&s, "d", "d-1", 9_500);
    assert_eq!(
        s.channel_history_coverage("s", "d").unwrap(),
        Some(crate::storage::messages::HistoryCoverage { from: Some(9_500), reason: crate::storage::messages::HistoryReason::JoinedLater })
    );
}

fn post_in(s: &MessageStore, cid: &str, mid: &str, ts: i64) {
    s.insert_channel_message("s", cid, "alice", "x", false, ts, None, None, Some(mid), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
        .unwrap();
}

#[test]
fn open_return_hole_refuses_a_floor_a_hole_and_empty_bounds() {
    let s = open();
    assert!(!s.open_return_hole("s", "c", 0, 100).unwrap(), "a floor at the channel's start is a join's, never a return's");
    assert!(!s.open_return_hole("s", "c", 100, 100).unwrap(), "an empty stretch");
    assert!(s.open_return_hole("s", "c", 50, 100).unwrap());
    assert!(!s.open_return_hole("s", "c", 10, 200).unwrap(), "a second hole");
    let hole = s.channel_hole("s", "c").unwrap();
    assert_eq!((hole.below, hole.from, hole.below_mid, hole.live_from), (100, 50, None, None));
    s.conn_execute_for_test("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES ('s', 'd', 5)");
    assert!(!s.open_return_hole("s", "d", 50, 100).unwrap(), "over a clear's floor");
}

/// The return's bounds kept to our own marks however a page ends (R-A2-1): a first page
/// ending below the lowest mark we asked from never turns, as the rows between its end
/// and any floor we may set would be asked by nothing; the ascending catch-up goes on.
#[test]
fn a_first_page_ending_below_our_lowest_mark_never_turns() {
    let _g = resolver::test_lock();
    let mut w = world(100);
    // Rows of a sender we hold none of (served in full) from below our only mark.
    let stranger = crate::crdt::testkeys::keys(2).0;
    let low = w.held.lowest - 10_000;
    let messages = (0..200).map(|i| signed(&stranger, &w.sid, &w.general, &format!("low-{i:05}"), low + i)).collect();
    let page = IncomingPage { newest_first: false, messages, total: 100_000, has_more: Some(true), held_from: None, ask: Some(w.nonce), gap_seen: None, changes_seen: None };
    let landed = land(&mut w, page);
    assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "a page ending below our lowest mark turned the channel");
    let (_, next) = landed.next.expect("the ascending catch-up goes on");
    assert!(matches!(next, HavenMessage::ChannelSyncRequest { newest_first: false, .. }), "not the next ascending page: {next:?}");
}

/// R-A2-1: ONE fresh row (a live post, a ring replay, our own "back") never lifts the
/// return's floor above what we missed. We held #general to 10 days ago; 5 days ago the
/// owner posted thousands of rows; a minute ago we posted. The first page serves the 200
/// oldest missed rows: the hole starts where that page ended, so the rest is filled.
#[test]
fn one_fresh_row_never_lifts_the_returns_floor_above_the_missed_stretch() {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    const DAY: i64 = 86_400_000;
    let _g = resolver::test_lock();
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    for (n, peer) in [(2u8, keys(2).1), (3, us())] {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: peer, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    let now = super::types::now_ms();
    // A month-old server: every span starts then.
    for spans in state.member_record.values_mut() {
        for span in spans.iter_mut() {
            span.from_ms = u64::try_from(now - 30 * DAY).unwrap();
        }
    }
    let member = keys(2).1;
    let general = format!("{}-general", &sid[..8]);
    let s = open();
    for i in 0..100 {
        let ts = now - 10 * DAY + i;
        s.insert_channel_message(&sid, &general, &owner, "x", false, ts, None, None, Some(&format!("base-{i:05}")), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }
    let fresh = now - 60_000;
    s.insert_channel_message(&sid, &general, &us(), "back", true, fresh, None, None, Some("fresh-1"), None, None, Some(fresh * 1000), None, crate::storage::messages::RowV4::NONE)
        .unwrap();
    let mut asks = ChannelAsks::with_seed(41);
    let t = std::time::Instant::now();
    let holder = Holder { device: member.clone(), master: resolver::resolve(&member), standing: Standing::Established };
    assert_eq!(asks.start_catch_up(&sid, &general, std::slice::from_ref(&holder), t).as_deref(), Some(member.as_str()));
    let request = sync_handler::channel_sync_request(&s, &sid, &general, true);
    let held = sync_handler::held_in_ask(&s, &request).expect("a first ask counts its own rows");
    assert_eq!(held.from, fresh - crate::storage::messages::SYNC_LOOKBACK_MS, "precondition: the fresh row sets the newest mark");
    let from_row = sync_handler::catch_up_ask_from_row(&s, &sid, &general);
    let nonce = asks.record(&sid, &general, &member, Slot::Catch, Shape::Asc { after: None, from_row, walk: false }, None, t).expect("recorded");
    asks.set_held(nonce, held);

    let missed_from = now - 5 * DAY;
    let messages: Vec<SyncMessageItem> = (1..=200).map(|i| signed(&keys(1).0, &sid, &general, &format!("new-{i:05}"), missed_from + i)).collect();
    let page = IncomingPage { newest_first: false, messages, total: 101 + RETURN_TAIL_MISSING + 3_000, has_more: Some(true), held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None };
    let landed = sync_handler::receive_channel_page(&s, &mut asks, Some(&state), &sid, &general, &member, &us(), page, false).expect("our ask's answer");
    assert_eq!(landed.new_count, 200, "precondition: the first page's rows land");
    assert!(landed.next.as_ref().is_some_and(|(_, m)| newest_first_without_cursor(m)), "precondition: the channel turned newest first");
    let hole = s.channel_hole(&sid, &general).expect("a return's hole");
    assert_eq!(hole.from, missed_from + 200, "the hole starts above the first page's end: the rest of the missed stretch is asked by nothing");
    assert!(hole.returned);
}

/// The return's compares (gap rows, missed edits and deletions) stop at the turn, as
/// nothing below the top is vouched for: when the fill closes the hole, one catch-up
/// compares afresh. A hole no return opened owes none.
#[test]
fn a_returns_compares_run_again_once_its_hole_closes() {
    let _g = resolver::test_lock();
    for returned in [true, false] {
        let mut w = world(100);
        let landed = land_first(&mut w, 100 + RETURN_TAIL_MISSING + 1);
        let (_, next) = landed.next.expect("the newest page is asked at once");
        if !returned {
            w.s.conn_execute_for_test("UPDATE channel_sync_holes SET returned = NULL");
        }
        let floor = w.s.channel_hole(&w.sid, &w.general).expect("a return's hole").from;
        // The newest page reaches down past the floor, and nothing is below it.
        let messages: Vec<SyncMessageItem> = (201..=260).map(|i| signed(&w.okp, &w.sid, &w.general, &format!("new-{i:05}"), w.since + i)).collect();
        assert!(floor < w.since + 201, "precondition: the page reaches the floor");
        let page = IncomingPage { newest_first: true, messages, total: 60, has_more: None, held_from: None, ask: ask_of(&next), gap_seen: None, changes_seen: None };
        land(&mut w, page);
        assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "precondition: the hole closed at its floor");
        let owed: Vec<_> = w.asks.history.owed_catch_ups().cloned().collect();
        let key = (w.sid.clone(), w.general.clone());
        assert_eq!(owed.contains(&key), returned, "returned {returned}: owed catch-ups {owed:?}");
    }
}

/// R-A2-2: while a return's hole holds no row at or above its top (before the fill lands
/// one, a silent holder, a restart), a catch-up asks from the top, never the whole
/// channel from its start; with a window too, never from the window's mark.
#[test]
fn a_catch_up_while_a_return_hole_is_open_never_walks_the_whole_channel() {
    let s = open();
    let now = super::types::now_ms();
    let day = 86_400_000;
    for i in 0..50 {
        let ts = now - 3 * day + i;
        s.insert_channel_message("srv", "ch", "alice", "x", false, ts, None, None, Some(&format!("old-{i:03}")), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
            .unwrap();
    }
    let floor = now - 3 * day + 49 - crate::storage::messages::SYNC_LOOKBACK_MS;
    assert!(s.open_return_hole("srv", "ch", floor, now).unwrap(), "the turn's hole");
    assert!(!sync_handler::needs_tail(&s, "srv", "ch"), "precondition: a catch-up is still wanted");
    let req = sync_handler::channel_sync_request(&s, "srv", "ch", true);
    let HavenMessage::ChannelSyncRequest { from_row, .. } = &req else { panic!("a channel ask") };
    assert_eq!(*from_row, Some(now), "the catch-up does not ask from the hole's top");

    // A window that dropped rows below: the hole's top still binds.
    s.conn_execute_for_test(&format!("INSERT INTO channel_window_marks (server_id, channel_id, kept_from) VALUES ('srv', 'ch', {})", now - 20 * day));
    assert!(s.window_mark("srv", "ch").is_some(), "precondition: a window mark");
    assert_eq!(sync_handler::catch_up_ask_from_row(&s, "srv", "ch"), Some(now), "a window's mark lowered the ask below the hole's top");
}

/// R-A2-3: only a return's hole reads as a gap in the middle. Any other hole over held rows
/// (a widen's, a copy's) still tells a later start, as before A2.
#[test]
fn only_a_returns_hole_reads_as_a_gap_in_the_middle() {
    let s = open();
    post_in(&s, "c", "old-1", 1_000);
    s.conn_execute_for_test("INSERT INTO channel_sync_holes (server_id, channel_id, below, all_from) VALUES ('s', 'c', 9000, 5000)");
    post_in(&s, "c", "new-1", 9_500);
    assert_eq!(
        s.channel_history_coverage("s", "c").unwrap(),
        Some(crate::storage::messages::HistoryCoverage { from: Some(9_500), reason: crate::storage::messages::HistoryReason::JoinedLater }),
        "a hole no return opened read as a gap in the middle"
    );
}

// e15-fillbar
/// The return's "Loading older messages" line counts only rows that land new, comes down
/// from the hole's top toward its floor whatever `total` a holder claims, and ends when
/// the hole closes.
#[test]
fn a_returns_fill_line_counts_landed_rows_and_ends_with_its_hole() {
    use crate::node::channel_asks::DescKind;
    let _g = resolver::test_lock();
    let mut w = world(100);
    let landed = land_first(&mut w, 100 + RETURN_TAIL_MISSING + 1);
    assert!(landed.fill.is_none(), "the ascending turn drew a fill line");
    let (_, next) = landed.next.expect("the newest page is asked at once");
    let rows = |w: &World, from: i64, to: i64| -> Vec<SyncMessageItem> {
        (from..=to).map(|i| signed(&w.okp, &w.sid, &w.general, &format!("new-{i:05}"), w.since + i)).collect()
    };
    let page = |messages, has_more, ask| IncomingPage { newest_first: true, messages, total: 1_000_000, has_more, held_from: None, ask, gap_seen: None, changes_seen: None };
    let newest = page(rows(&w, 301, 400), Some(true), ask_of(&next));
    let first = land(&mut w, newest).fill.expect("a fill page drew no line");
    assert_eq!((first.rows, first.done), (100, false));
    let reached = first.reached.expect("a return's hole has a floor");
    assert!(reached > 0.0 && reached < 1.0, "the line stood at {reached}");

    let ask = |w: &mut World, below: Option<(i64, String)>| {
        let shape = Shape::Desc { below, kind: DescKind::Fill, contiguous: true, held_nothing: false, held_oldest: None, limit: 100 };
        w.asks.record(&w.sid, &w.general, &w.member, Slot::Fill, shape, None, std::time::Instant::now())
    };
    // The newest rows again, as a holder asked from the top would serve them.
    let nonce = ask(&mut w, None);
    let held = page(rows(&w, 301, 400), Some(true), nonce);
    let again = land(&mut w, held).fill.expect("a page of held rows dropped the line");
    assert_eq!(again, crate::node::history_fill::FillLine { rows: 100, reached: Some(reached), done: false }, "rows already held counted");

    let top = Some((w.since + 301, "new-00301".to_string()));
    let nonce = ask(&mut w, top);
    let bottom = page(rows(&w, 201, 300), None, nonce);
    let last = land(&mut w, bottom).fill.expect("the last page drew no line");
    assert!(w.s.channel_hole(&w.sid, &w.general).is_none(), "precondition: the hole closed at its floor");
    assert_eq!(last, crate::node::history_fill::FillLine { rows: 200, reached: Some(1.0), done: true });
}

/// A page whose rows could not be written ends the chain with that holder: the next one is
/// asked from where our rows end, never this one from past what was lost.
#[test]
fn a_page_that_did_not_land_is_not_passed_over() {
    let _g = resolver::test_lock();
    let mut w = world(5);
    let page = first_page(&w, 400);
    // A transaction already open is one of the ways BEGIN fails.
    w.s.begin_transaction().unwrap();
    let landed = land(&mut w, page);
    w.s.rollback_transaction().unwrap();
    assert_eq!((landed.new_count, landed.next.is_some(), landed.completed), (0, false, false), "new rows, a next page, the chain ended");
    let other = w.okp.peer_id();
    let holder = |_: &str, _: &str| vec![Holder { device: other.clone(), master: other.clone(), standing: Standing::Established }];
    let moved = w.asks.sweep_asks(std::time::Instant::now(), &|_| true, &holder);
    assert_eq!(moved, [(w.sid.clone(), w.general.clone(), other.clone())], "nobody else is asked for the rows we lack");
}
