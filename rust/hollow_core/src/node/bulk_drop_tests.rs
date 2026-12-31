//! A member's burst past our per-peer limit in a channel: it waits here and all comes, and
//! what could not wait is asked for again.

use super::*;
use crate::node::frame_hold::hold_at_most;

/// What a person may have waiting in the tests of the repair: a small burst overflows it.
const SMALL_HOLD: usize = 20;

/// The app run this repeats: 225 posts in about 2 seconds.
const BULK_POSTS: usize = 225;
/// Longer than a refill, a repair cooldown (30 s) and a catch-up round together.
const BULK_HEAL_SECS: u64 = 75;

struct BulkBurst {
    tag: String,
    posts: usize,
    sent_ms: u128,
    dropped: u64,
    held_at_once: usize,
}

fn bulk_held(node: &TestNode, server_id: &str, tag: &str) -> usize {
    let general = general_channel_of(server_id);
    let want = format!("{tag} ");
    let held: HashSet<String> =
        node.channel_messages(server_id, &general).into_iter().map(|m| m.text).filter(|t| t.starts_with(&want)).collect();
    held.len()
}

/// `from` posts `posts` times as fast as its node takes them, and `to` handled every frame.
async fn bulk_burst(relay: &MockRelay, from: &mut TestNode, to: &mut TestNode, server_id: &str, tag: &str, posts: usize) -> BulkBurst {
    let general = general_channel_of(server_id);
    let before = to.rate_dropped_from(&from.device_id).await.expect("the receiver answers");
    let started = std::time::Instant::now();
    for i in 0..posts {
        drain_events(from);
        drain_events(to);
        from.cmd_tx
            .send(NodeCommand::SendChannelMessage {
                server_id: server_id.to_string(),
                channel_id: general.clone(),
                text: format!("{tag} {i}"),
                message_id: format!("{tag}-{i}"),
                reply_to_mid: None,
                link_preview: None,
            })
            .await
            .unwrap();
    }
    drain_and_settle(relay, from, tag).await;
    let sent_ms = started.elapsed().as_millis();
    flush_frames(relay, to).await;
    let dropped = to.rate_dropped_from(&from.device_id).await.expect("the receiver answers") - before;
    BulkBurst { tag: tag.to_string(), posts, sent_ms, dropped, held_at_once: bulk_held(to, server_id, tag) }
}

/// How many of `burst`'s posts `to` still misses once `secs` passed or none is.
async fn bulk_missing(to: &mut TestNode, others: &mut [&mut TestNode], server_id: &str, burst: &BulkBurst, secs: u64) -> usize {
    let mut left = burst.posts;
    let mut looked: Option<std::time::Instant> = None;
    wait_until(secs, async || {
        drain_events(to);
        for node in others.iter_mut() {
            drain_events(node);
        }
        // The store is the only place the rows show: looked at rarely, as each look
        // holds up the node's own writer.
        if looked.is_none_or(|at| at.elapsed().as_secs() >= 2) {
            left = burst.posts - bulk_held(to, server_id, &burst.tag);
            looked = Some(std::time::Instant::now());
        }
        left == 0
    })
    .await;
    burst.posts - bulk_held(to, server_id, &burst.tag)
}

/// `node` waits for no answer and owes no ask of its own: no catch-up round, no channel
/// still taken from the top, no server sync (a join sends its second one seconds later).
/// An ask left open here goes out again in the middle of a test that counts them.
async fn bulk_rounds_over(relay: &MockRelay, node: &mut TestNode, other: &mut TestNode) -> bool {
    settle_round_trip(relay, node, other, "rounds").await;
    let mut open = String::new();
    let over = wait_until(40, async || {
        drain_events(node);
        drain_events(other);
        let Some(s) = node.debug_snapshot().await else { return false };
        open = format!("{:?} {:?} {:?} {:?}", s.catch_ups_collecting, s.channel_catch_ups, s.channel_fills, s.digest_busy);
        s.catch_ups_collecting.is_empty() && s.channel_catch_ups.is_empty() && s.channel_fills.is_empty() && s.digest_busy.is_empty()
    })
    .await;
    if !over {
        hollow_log!("[TEST] still open: {open}");
    }
    over
}

/// Channel catch-ups `node` asked `device` for so far.
async fn bulk_channel_asks(node: &TestNode, device: &str) -> usize {
    node.carried_to(device).await.iter().filter(|m| matches!(m, crate::node::types::HavenMessage::ChannelSyncRequest { .. })).count()
}

/// Two members burst one after the other, as in the app run: both ones' posts come back.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_of_a_second_member_is_asked_for_again() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;

    let first = bulk_burst(&relay, &mut o, &mut b, &sid, "first", BULK_POSTS).await;
    assert!(first.dropped > 0, "SETUP the first burst fit the bucket ({} ms)", first.sent_ms);
    let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &first, BULK_HEAL_SECS).await;
    assert_eq!(left, 0, "SETUP the first member's posts never came back");

    let (asks, server_asks) = (bulk_channel_asks(&b, &a.device_id).await, sync_asks_to(&b, &a.device_id).await.1);
    let second = bulk_burst(&relay, &mut a, &mut b, &sid, "second", BULK_POSTS).await;
    assert!(second.dropped > 0, "SETUP the second burst fit the bucket ({} ms)", second.sent_ms);
    let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &second, BULK_HEAL_SECS).await;
    let asked = bulk_channel_asks(&b, &a.device_id).await - asks;
    let server_asked = sync_asks_to(&b, &a.device_id).await.1 - server_asks;
    assert_eq!(
        left, 0,
        "{left} of {BULK_POSTS} posts never came back in {BULK_HEAL_SECS} s: sent in {} ms, {} frames dropped by the bucket, {} posts held at once; after the drop B asked the sender for the server {server_asked} time(s) and for a channel {asked} time(s)",
        second.sent_ms, second.dropped, second.held_at_once,
    );
}

/// The same, with another member just back online.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_just_after_another_member_came_online_is_asked_for_again() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    relay.set_online(&a.device_id, false);
    assert!(wait_until(10, async || !b.sees_peer(&a.device_id).await).await, "SETUP B never saw A go");
    relay.set_online(&a.device_id, true);
    assert!(wait_until(20, async || b.sees_peer(&a.device_id).await).await, "SETUP B never saw A return");
    // The return's own catch-up is over, so it cannot be what brings the posts.
    assert!(bulk_rounds_over(&relay, &mut b, &mut a).await, "SETUP the return's catch-up never ended");

    let asks = bulk_channel_asks(&b, &o.device_id).await;
    let burst = bulk_burst(&relay, &mut o, &mut b, &sid, "burst", BULK_POSTS).await;
    assert!(burst.dropped > 0, "SETUP the burst fit the bucket ({} ms)", burst.sent_ms);
    let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &burst, BULK_HEAL_SECS).await;
    let asked = bulk_channel_asks(&b, &o.device_id).await - asks;
    // What opening the channel brings back by hand.
    b.cmd_tx.send(NodeCommand::RequestChannelSync { server_id: sid.clone(), channel_id: general_channel_of(&sid) }).await.unwrap();
    let after_open = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &burst, 15).await;
    assert_eq!(
        left, 0,
        "{left} of {BULK_POSTS} posts never came back in {BULK_HEAL_SECS} s: sent in {} ms, {} frames dropped by the bucket, {} posts held at once; B asked the sender for a channel {asked} time(s); {after_open} still missing after the channel was opened again",
        burst.sent_ms, burst.dropped, burst.held_at_once,
    );
}

/// One member bursts twice, ten seconds apart: the second drop waits out the repair
/// cooldown and is then asked for.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_of_one_member_twice_is_asked_for_again() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let first = bulk_burst(&relay, &mut o, &mut b, &sid, "first", BULK_POSTS).await;
    let left_first = bulk_missing(&mut b, &mut [&mut o], &sid, &first, BULK_HEAL_SECS).await;
    assert_eq!(left_first, 0, "SETUP the first burst never came back ({} frames dropped)", first.dropped);
    let second = bulk_burst(&relay, &mut o, &mut b, &sid, "second", BULK_POSTS).await;
    assert!(second.dropped > 0, "SETUP the second burst fit the bucket");
    let left = bulk_missing(&mut b, &mut [&mut o], &sid, &second, BULK_HEAL_SECS).await;
    assert_eq!(left, 0, "{left} of {BULK_POSTS} posts never came back: {} frames dropped, {} held at once", second.dropped, second.held_at_once);
}

/// A member away while another posts far past the bucket gets every post on its return.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_posts_made_while_we_were_away_all_come() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    relay.suspend(&b.device_id);
    assert!(wait_until(10, async || !o.sees_peer(&b.device_id).await).await, "SETUP O never saw B go");
    let away = bulk_burst(&relay, &mut o, &mut b, &sid, "away", BULK_POSTS).await;
    relay.resume(&b.device_id);
    let left = bulk_missing(&mut b, &mut [&mut o], &sid, &away, BULK_HEAL_SECS).await;
    let dropped = b.rate_dropped_from(&o.device_id).await;
    assert_eq!(left, 0, "{left} of {BULK_POSTS} posts never came back ({dropped:?} frames dropped in all)");
}

/// Two members burst at the same moment: each one's own posts are asked of it, as the
/// other dropped them too and cannot bring them.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drops_of_two_members_at_once_are_asked_for_again() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    let general = general_channel_of(&sid);
    for i in 0..BULK_POSTS {
        for (node, tag) in [(&mut o, "left"), (&mut a, "right")] {
            drain_events(node);
            node.cmd_tx
                .send(NodeCommand::SendChannelMessage {
                    server_id: sid.clone(),
                    channel_id: general.clone(),
                    text: format!("{tag} {i}"),
                    message_id: format!("{tag}-{i}"),
                    reply_to_mid: None,
                    link_preview: None,
                })
                .await
                .unwrap();
        }
        drain_events(&mut b);
    }
    drain_and_settle(&relay, &mut o, "left").await;
    drain_and_settle(&relay, &mut a, "right").await;
    flush_frames(&relay, &mut b).await;
    let mut said = Vec::new();
    let mut lost = 0;
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(BULK_HEAL_SECS);
    for (sender, tag) in [(o.device_id.clone(), "left"), (a.device_id.clone(), "right")] {
        let dropped = b.rate_dropped_from(&sender).await.expect("B answers");
        let burst = BulkBurst { tag: tag.into(), posts: BULK_POSTS, sent_ms: 0, dropped, held_at_once: bulk_held(&b, &sid, tag) };
        let secs = deadline.saturating_duration_since(std::time::Instant::now()).as_secs();
        let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &burst, secs).await;
        let asked = bulk_channel_asks(&b, &sender).await;
        said.push(format!("{tag}: {dropped} frames dropped, {} held at once, {left} never came, {asked} channel ask(s) to the sender", burst.held_at_once));
        lost += left;
    }
    assert_eq!(lost, 0, "{}", said.join("; "));
}

/// The answer to a repair falls to the same limit: it is asked for again, a few times and
/// no more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_whose_answer_is_dropped_too_still_comes_back() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    assert!(bulk_rounds_over(&relay, &mut b, &mut o).await, "SETUP the join's catch-up never ended");
    let asks = bulk_channel_asks(&b, &o.device_id).await;
    let burst = bulk_burst(&relay, &mut o, &mut b, &sid, "burst", BULK_POSTS).await;
    assert!(burst.dropped > 0, "SETUP the burst fit the bucket");
    let room = crate::node::types::dm_room_code(&o.master_id, &b.master_id);
    let junk = serde_json::to_vec(&crate::node::types::HavenMessage::FriendListRequest).unwrap();
    relay.hold_direct(&o.device_id, &b.device_id);
    assert!(
        wait_until(30, async || {
            drain_events(&mut o);
            drain_events(&mut b);
            bulk_channel_asks(&b, &o.device_id).await > asks
        })
        .await,
        "SETUP B never asked for the channel"
    );
    settle_round_trip(&relay, &mut b, &mut o, "answered").await;
    // The bucket the answer rides is empty when it comes.
    crate::node::frame_budget::pause_refill(&o.device_id, true);
    let before = b.rate_dropped_from(&o.device_id).await.expect("B answers");
    for _ in 0..150 {
        relay.inject_direct(&room, &o.device_id, &b.device_id, junk.clone());
    }
    relay.release_held(&o.device_id, &b.device_id);
    flush_frames(&relay, &mut b).await;
    let dropped = b.rate_dropped_from(&o.device_id).await.expect("B answers") - before;
    crate::node::frame_budget::pause_refill(&o.device_id, false);
    assert!(dropped > 50, "SETUP the answer was not dropped ({dropped} frames)");
    assert!(bulk_held(&b, &sid, "burst") < BULK_POSTS, "SETUP the answer landed");
    let left = bulk_missing(&mut b, &mut [&mut o], &sid, &burst, BULK_HEAL_SECS).await;
    let asked = bulk_channel_asks(&b, &o.device_id).await - asks;
    assert_eq!(left, 0, "{left} posts never came back after the answer was dropped, asked {asked} time(s)");
    assert!(asked <= 8, "asked {asked} times for one channel");
}

/// The sender leaves before its drop is asked for: a member that holds its posts brings
/// them while it is away.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_of_a_sender_that_left_comes_from_another_member() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    // B hears the burst only when its session resumes, after the sender left.
    relay.suspend(&b.device_id);
    let burst = bulk_burst(&relay, &mut o, &mut b, &sid, "burst", BULK_POSTS).await;
    assert_eq!(bulk_missing(&mut a, &mut [&mut o, &mut b], &sid, &burst, BULK_HEAL_SECS).await, 0, "SETUP the other member never got the posts");
    let before = b.rate_dropped_from(&o.device_id).await.expect("B answers");
    relay.set_online(&o.device_id, false);
    relay.resume(&b.device_id);
    flush_frames(&relay, &mut b).await;
    let dropped = b.rate_dropped_from(&o.device_id).await.expect("B answers") - before;
    assert!(dropped > 0 && bulk_held(&b, &sid, "burst") < BULK_POSTS, "SETUP the burst fit the bucket");
    let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &burst, BULK_HEAL_SECS).await;
    assert_eq!(left, 0, "{left} posts never came while their sender was away ({dropped} frames dropped)");
}

/// The sender leaves and nobody else is there: its posts come on its return, though a
/// catch-up round of the server was just out.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_of_a_sender_that_left_comes_on_its_return() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let burst = bulk_burst(&relay, &mut o, &mut b, &sid, "burst", BULK_POSTS).await;
    relay.set_online(&o.device_id, false);
    assert!(burst.dropped > 0, "SETUP the burst fit the bucket");
    // Its drop came due, with nobody to ask.
    assert!(
        wait_until(30, async || {
            drain_events(&mut b);
            b.debug_snapshot().await.is_some_and(|s| s.drops_owed.iter().any(|(s, d)| *s == sid && *d == o.device_id))
        })
        .await,
        "the drop of a sender that left was forgotten"
    );
    assert!(bulk_held(&b, &sid, "burst") < BULK_POSTS, "SETUP the posts came with nobody there");
    relay.set_online(&o.device_id, true);
    let left = bulk_missing(&mut b, &mut [&mut o], &sid, &burst, BULK_HEAL_SECS).await;
    assert_eq!(left, 0, "{left} posts never came back after their sender did");
    // The return's catch-up and this ask can want the same next page within 2 s, which the
    // sender answers once: the ask is then repeated about 24 s later, and that ends the drop.
    assert!(
        wait_until(40, async || {
            drain_events(&mut b);
            drain_events(&mut o);
            b.debug_snapshot().await.is_some_and(|s| s.drops_owed.is_empty())
        })
        .await,
        "an answered drop stays owed"
    );
}

/// 225 posts in two seconds: every member gets each one live, once and in order, and the
/// sender is asked for nothing.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_burst_all_comes_live_and_nobody_asks_for_it() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    for node in [&mut a, &mut b] {
        assert!(bulk_rounds_over(&relay, node, &mut o).await, "SETUP the joins' catch-ups never ended");
    }
    let general = general_channel_of(&sid);
    let o_dev = o.device_id.clone();
    let asks = async |n: &TestNode| (bulk_channel_asks(n, &o_dev).await, sync_asks_to(n, &o_dev).await);
    let before = [asks(&a).await, asks(&b).await];
    let mut came: [Vec<(String, bool)>; 2] = Default::default();
    let mut take = |node: &mut TestNode, i: usize| {
        while let Ok(ev) = node.event_rx.try_recv() {
            if let NetworkEvent::ChannelMessageReceived { message_id, mentions_me, duplicate: false, .. } = ev {
                came[i].push((message_id, mentions_me));
            }
        }
        came[i].len()
    };
    let started = std::time::Instant::now();
    for n in 0..BULK_POSTS {
        drain_events(&mut o);
        take(&mut a, 0);
        take(&mut b, 1);
        let text = if n == 200 { "@everyone the one that matters".to_string() } else { format!("burst {n}") };
        o.cmd_tx
            .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general.clone(), text, message_id: format!("burst-{n}"), reply_to_mid: None, link_preview: None })
            .await
            .unwrap();
    }
    expect_relay_drained(&relay, &o, "burst").await;
    let sent = started.elapsed();
    let whole = wait_until(60, async || {
        drain_events(&mut o);
        take(&mut a, 0) + take(&mut b, 1) == 2 * BULK_POSTS
    })
    .await;
    assert!(whole, "{} and {} of {BULK_POSTS} posts came live", came[0].len(), came[1].len());
    assert!(started.elapsed() > std::time::Duration::from_secs(10), "SETUP the burst never waited (sent in {sent:?})");
    let ids: Vec<String> = (0..BULK_POSTS).map(|n| format!("burst-{n}")).collect();
    let held: Vec<String> = a.channel_messages(&sid, &general).into_iter().filter(|m| m.text.starts_with("burst ") || m.text.starts_with('@')).map(|m| m.text).collect();
    assert_eq!(held.len(), BULK_POSTS);
    for (who, came) in ["a", "b"].into_iter().zip(&came) {
        assert!(came.iter().map(|(id, _)| id).eq(&ids), "{who} got them in another order: {came:?}");
        assert_eq!(came.iter().position(|(_, mentions)| *mentions), Some(200), "{who}'s mention came out of its place, or silent");
    }
    assert_eq!([asks(&a).await, asks(&b).await], before, "somebody asked for a burst that all came");
    for node in [&a, &b] {
        assert_eq!(node.rate_dropped_from(&o.device_id).await, Some(0));
        assert!(node.debug_snapshot().await.is_some_and(|s| s.drops_owed.is_empty()));
    }
}

/// A drop that may have been any channel's and lost nothing: the sender's answer brings no
/// new row, and ends it.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_unnamed_drop_that_lost_nothing_ends_with_its_answer() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    o.cmd_tx
        .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general_channel_of(&sid), text: "one post".into(), message_id: "one-post".into(), reply_to_mid: None, link_preview: None })
        .await
        .unwrap();
    assert!(expect_each(&mut b, 20, &["one-post"], delivered_id).await.is_empty(), "SETUP the post never came");
    assert!(bulk_rounds_over(&relay, &mut b, &mut o).await, "SETUP the join's catch-up never ended");
    let asks = bulk_channel_asks(&b, &o.device_id).await;
    let room = crate::node::types::dm_room_code(&o.master_id, &b.master_id);
    let junk = serde_json::to_vec(&crate::node::types::HavenMessage::FriendListRequest).unwrap();
    for _ in 0..200 {
        relay.inject_direct(&room, &o.device_id, &b.device_id, junk.clone());
    }
    flush_frames(&relay, &mut b).await;
    assert!(b.rate_dropped_from(&o.device_id).await.is_some_and(|n| n > 0), "SETUP the directs fit the bucket");
    assert!(
        wait_until(40, async || {
            drain_events(&mut o);
            drain_events(&mut b);
            bulk_channel_asks(&b, &o.device_id).await > asks
        })
        .await,
        "a dropped direct frame owed no channel"
    );
    assert!(
        wait_until(12, async || {
            drain_events(&mut o);
            drain_events(&mut b);
            b.debug_snapshot().await.is_some_and(|s| s.drops_owed.is_empty())
        })
        .await,
        "an answer with nothing new left the drop owed"
    );
}

/// A session resumed past its ring while a catch-up round of the server is still counted
/// as out: the posts that fell out are owed a round of their own.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_gap_during_a_catch_up_round_is_owed_the_next_one() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let general = general_channel_of(&sid);
    relay.set_online(&o.device_id, false);
    assert!(wait_until(10, async || !b.sees_peer(&o.device_id).await).await, "SETUP B never saw O go");
    relay.set_online(&o.device_id, true);
    assert!(wait_until(20, async || b.sees_peer(&o.device_id).await).await, "SETUP B never saw O return");
    assert!(bulk_rounds_over(&relay, &mut b, &mut o).await, "SETUP the return's catch-up never ended");

    relay.set_ring_cap(&b.device_id, 1);
    relay.suspend(&b.device_id);
    assert!(wait_until(10, async || !o.sees_peer(&b.device_id).await).await, "SETUP O never saw B go");
    for i in 0..5 {
        o.cmd_tx
            .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general.clone(), text: format!("gap {i}"), message_id: format!("gap-{i}"), reply_to_mid: None, link_preview: None })
            .await
            .unwrap();
    }
    expect_relay_drained(&relay, &o, "gap").await;
    // The relay's own rings hold nothing either (off, or aged out).
    relay.inner.lock().unwrap().topic_buffers.clear();
    relay.resume(&b.device_id);
    let burst = BulkBurst { tag: "gap".into(), posts: 5, sent_ms: 0, dropped: 0, held_at_once: 0 };
    let left = bulk_missing(&mut b, &mut [&mut o], &sid, &burst, BULK_HEAL_SECS).await;
    assert_eq!(left, 0, "{left} of 5 posts lost in the gap never came");
}

/// Posts fell out of the relay's ring just after the channel was opened: the round they are
/// owed finds that catch-up in its way and goes again once it may.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_gap_just_after_a_catch_up_is_asked_for_again() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    assert!(bulk_rounds_over(&relay, &mut b, &mut o).await, "SETUP the join's catch-up never ended");
    let general = general_channel_of(&sid);
    let asks = bulk_channel_asks(&b, &o.device_id).await;
    // Refused while the join's own catch-up is fresh.
    assert!(
        wait_until(30, async || {
            drain_events(&mut o);
            drain_events(&mut b);
            b.cmd_tx.send(NodeCommand::RequestChannelSync { server_id: sid.clone(), channel_id: general.clone() }).await.unwrap();
            bulk_channel_asks(&b, &o.device_id).await > asks
        })
        .await,
        "SETUP opening the channel asked nobody"
    );
    let opened = std::time::Instant::now();
    settle_round_trip(&relay, &mut b, &mut o, "opened").await;
    relay.set_ring_cap(&b.device_id, 1);
    relay.suspend(&b.device_id);
    for n in 0..3 {
        o.cmd_tx
            .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general.clone(), text: format!("gap {n}"), message_id: format!("gap-{n}"), reply_to_mid: None, link_preview: None })
            .await
            .unwrap();
    }
    expect_relay_drained(&relay, &o, "gap").await;
    assert!(relay.ring_len(&b.device_id) >= 2, "SETUP the ring overflowed into a gap");
    // The relay's own rings hold nothing either (off, or aged out).
    relay.inner.lock().unwrap().topic_buffers.clear();
    relay.resume(&b.device_id);
    let resumed_after = opened.elapsed();
    // A page brings them, and its rows are told of together: the store is where each shows.
    let ids: Vec<String> = (0..3).map(|n| format!("gap-{n}")).collect();
    let missing = bulk_until_held(&mut b, &mut [&mut o], &ids, 45).await;
    assert!(missing.is_empty(), "{missing:?} never came back, lost {resumed_after:?} after a catch-up");
}

/// A page is judged before it is read: whoever trips the limit may send pages of any size
/// that answer no ask, and each row looked up in the store first would hold the node up.
#[test]
fn a_page_is_looked_into_only_once_its_ask_is_found() {
    let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
    let from = swarm.find("Ok(MessageEnvelope::ChannelSyncBatch { sid, cid, messages, total").expect("the arm of a channel page");
    let arm = &swarm[from..];
    let before = &arm[..arm.find("receive_channel_page(").expect("the arm lands the page")];
    for reads in ["exists(", ".iter()", "&messages", "page.messages", "repairs."] {
        assert!(!before.contains(reads), "{reads} runs before the page is judged");
    }
    let sync = include_str!("sync_handler.rs").replace("\r\n", "\n");
    let land = &sync[sync.find("pub(crate) fn receive_channel_page(").expect("receive_channel_page")..];
    let judged = land.find("it answers no ask of ours").expect("the asked-set");
    let first_read = land.find("page.messages").expect("the rows");
    assert!(judged < first_read, "rows are read before the ask they answer is found");
}

/// A room signal that waited behind a burst is over: its copy sent straight here already
/// told of the join and the leave, and taking the join afterwards would list somebody gone.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_burst_then_a_voice_join_and_leave_lists_nobody_afterwards() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let voice = new_voice_channel(&o, &[&b], &sid).await;
    let general = general_channel_of(&sid);
    let mut seen: Vec<String> = Vec::new();
    let mut look = |b: &mut TestNode| {
        while let Ok(ev) = b.event_rx.try_recv() {
            match ev {
                NetworkEvent::VoiceChannelJoined { .. } => seen.push("joined".into()),
                NetworkEvent::VoiceChannelLeft { .. } => seen.push("left".into()),
                NetworkEvent::ChannelMessageReceived { message_id, .. } => seen.push(message_id),
                _ => {}
            }
        }
        seen.clone()
    };
    for n in 0..BULK_POSTS {
        drain_events(&mut o);
        look(&mut b);
        o.cmd_tx
            .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general.clone(), text: format!("burst {n}"), message_id: format!("burst-{n}"), reply_to_mid: None, link_preview: None })
            .await
            .unwrap();
    }
    o.cmd_tx.send(NodeCommand::VoiceChannelJoin { server_id: sid.clone(), channel_id: voice.clone() }).await.unwrap();
    o.cmd_tx.send(NodeCommand::VoiceChannelLeave { server_id: sid.clone(), channel_id: voice.clone() }).await.unwrap();
    let last = format!("burst-{}", BULK_POSTS - 1);
    assert!(
        wait_until(60, async || {
            drain_events(&mut o);
            look(&mut b).contains(&last)
        })
        .await,
        "the burst never came whole"
    );
    // The signals waited right behind the last post; a third post says they were reached.
    o.cmd_tx
        .send(NodeCommand::SendChannelMessage { server_id: sid.clone(), channel_id: general, text: "after".into(), message_id: "after".into(), reply_to_mid: None, link_preview: None })
        .await
        .unwrap();
    assert!(wait_until(20, async || { drain_events(&mut o); look(&mut b).contains(&"after".to_string()) }).await, "SETUP the post after them never came");
    let seen = look(&mut b);
    let signals: Vec<&String> = seen.iter().filter(|s| matches!(s.as_str(), "joined" | "left")).collect();
    assert_eq!(signals, ["joined", "left"], "a signal that waited was taken again");
    let at = |what: &str| seen.iter().position(|s| s == what).unwrap();
    assert!(at("left") < at(&last), "SETUP the straight copies waited behind the burst");
}

/// `from` posts `ids` in the server's first channel as fast as its node takes them.
async fn bulk_post(from: &mut TestNode, server_id: &str, ids: std::ops::Range<usize>) {
    for n in ids {
        drain_events(from);
        from.cmd_tx
            .send(NodeCommand::SendChannelMessage {
                server_id: server_id.to_string(),
                channel_id: general_channel_of(server_id),
                text: format!("burst {n}"),
                message_id: format!("burst-{n}"),
                reply_to_mid: None,
                link_preview: None,
            })
            .await
            .unwrap();
    }
}

/// The posts of `ids` that `node` still misses once `secs` passed or none is.
async fn bulk_until_held(node: &mut TestNode, others: &mut [&mut TestNode], ids: &[String], secs: u64) -> Vec<String> {
    let missing = |node: &TestNode| -> Vec<String> {
        let store = node.store();
        ids.iter().filter(|id| !store.channel_message_exists(id)).cloned().collect()
    };
    let mut looked: Option<std::time::Instant> = None;
    wait_until(secs, async || {
        drain_events(node);
        for other in others.iter_mut() {
            drain_events(other);
        }
        // Rarely, as in `bulk_missing`.
        if looked.is_some_and(|at| at.elapsed().as_secs() < 2) {
            return false;
        }
        looked = Some(std::time::Instant::now());
        missing(&*node).is_empty()
    })
    .await;
    missing(&*node)
}

/// A reaction of `master` from its `device` to the post `mid`.
fn bulk_reaction(server_id: &str, mid: &str, master: u8, device: u8) -> crate::node::types::MessageEnvelope {
    use crate::node::post_proof::{Change, ChangeKind};
    use base64::Engine as _;
    let (keys, general, at) = (tag_kp(master), general_channel_of(server_id), crate::node::types::now_ms());
    let pk = base64::engine::general_purpose::STANDARD.encode(keys.public_key_protobuf());
    let (sig, pk) = crate::node::crypto_handler::sign_message(&keys, &pk, &format!("reaction:{mid}:👍:{at}"));
    let change = Change { sid: server_id, cid: &general, signer: &keys.peer_id(), mid, at, kind: ChangeKind::React { emoji: "👍", add: true } };
    let dev = crate::node::post_proof::sign_change(&tag_kp(device), &change);
    crate::node::types::MessageEnvelope::AddReaction { mid: mid.into(), emoji: "👍".into(), ts: at, sig, pk, sid: Some(server_id.into()), cid: Some(general.clone()), dev }
}

/// Back from a pause, a burst's posts wait their turn while a second device's deletion of one
/// and reactions to two others (one to the group, one straight to us) come past them: each
/// takes hold once its post is here, the deleted one alerts nobody, and nobody is asked.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_burst_waits_and_another_devices_changes_wait_for_their_posts() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut o2, mut b) = siblings_and_friend(&relay, [91, 92, 93, 95, 96], &[]).await;
    let sid = create_server_and_wait(&mut o, "Two Devices").await;
    assert!(expect_joined(&mut o2, &sid, 20).await, "SETUP the second device never got the server");
    b.cmd_tx.send(join_cmd(&sid)).await.unwrap();
    assert!(expect_joined(&mut b, &sid, 20).await, "SETUP B never joined");
    expect_mls_group(&[&o, &o2, &b], &sid, 30).await;
    assert!(bulk_rounds_over(&relay, &mut b, &mut o).await, "SETUP the join's catch-ups never ended");
    let general = general_channel_of(&sid);
    let theirs = [o.device_id.clone(), o2.device_id.clone()];
    let asks = async |b: &TestNode| bulk_channel_asks(b, &theirs[0]).await + bulk_channel_asks(b, &theirs[1]).await;
    let asked = asks(&b).await;

    relay.suspend(&b.device_id);
    let ids: Vec<String> = (0..BULK_POSTS).map(|n| format!("burst-{n}")).collect();
    bulk_post(&mut o, &sid, 0..BULK_POSTS).await;
    assert!(bulk_until_held(&mut o2, &mut [&mut o], &ids, 60).await.is_empty(), "SETUP the second device never got the posts");
    let (gone, liked, straight) = ("burst-200".to_string(), "burst-210".to_string(), "burst-220".to_string());
    o2.cmd_tx.send(NodeCommand::DeleteChannelMessage { server_id: sid.clone(), channel_id: general.clone(), message_id: gone.clone() }).await.unwrap();
    o2.cmd_tx
        .send(NodeCommand::AddChannelReaction { server_id: sid.clone(), channel_id: general.clone(), message_id: liked.clone(), emoji: "👍".into() })
        .await
        .unwrap();
    drain_and_settle(&relay, &mut o2, "changed").await;

    // Each post's place in what Dart hears, with whether it was told as news.
    let mut heard: Vec<(String, &str)> = Vec::new();
    let started = std::time::Instant::now();
    relay.resume(&b.device_id);
    olm_envelope_as(&o2, &b, bulk_reaction(&sid, &straight, 91, 93)).await;
    let all = wait_until(60, async || {
        drain_events(&mut o);
        drain_events(&mut o2);
        while let Ok(ev) = b.event_rx.try_recv() {
            match ev {
                NetworkEvent::ChannelMessageReceived { message_id, duplicate, .. } => heard.push((message_id, if duplicate { "quiet" } else { "news" })),
                NetworkEvent::ChannelMessageDeleted { message_id, .. } => heard.push((message_id, "deleted")),
                NetworkEvent::ChannelReactionAdded { message_id, .. } => heard.push((message_id, "reaction")),
                _ => {}
            }
        }
        heard.iter().filter(|(_, what)| *what == "reaction").count() == 2 && ids.iter().all(|id| heard.iter().any(|(of, _)| of == id))
    })
    .await;
    let of = |id: &str| heard.iter().filter(|(mid, _)| mid == id).map(|(_, what)| *what).collect::<Vec<_>>();
    assert!(all, "a reaction or a post never came: {:?}, {:?}, {:?}, {} events", of(&gone), of(&liked), of(&straight), heard.len());
    assert!(started.elapsed() > std::time::Duration::from_secs(8), "SETUP the posts never waited");
    assert_eq!(of(&gone), ["quiet", "deleted"], "a post deleted before it came was told of as news");
    assert_eq!((of(&liked), of(&straight)), (vec!["news", "reaction"], vec!["news", "reaction"]));
    let store = b.store();
    assert!(store.get_channel_message_hidden_at(&gone).is_some(), "the deleted post stands");
    assert_eq!(store.load_reactions_for_messages(std::slice::from_ref(&liked)).unwrap().get(&liked).map(Vec::len), Some(1));
    assert_eq!(asks(&b).await, asked, "somebody was asked for posts, so this proves nothing");
}

/// A meeting's signals ride its group alone: whoever just posted a burst in a server both
/// are in is still seen sharing its screen, and leaving after it is seen last.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_burst_in_a_server_hides_no_meeting_signal() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let conf_id = start_pinned_meeting(&relay, &mut o, "bulk-meeting", None).await;
    let conf_sid = crate::node::conference::conf_server_id(&conf_id);
    admit_to_meeting(&mut o, &mut b, &conf_id, "Bee").await;
    let join = || NodeCommand::VoiceChannelJoin { server_id: conf_sid.clone(), channel_id: "main".into() };
    let leave = || NodeCommand::VoiceChannelLeave { server_id: conf_sid.clone(), channel_id: "main".into() };
    let o_dev = o.device_id.clone();
    b.cmd_tx.send(join()).await.unwrap();
    o.cmd_tx.send(join()).await.unwrap();
    let seated = wait_event(&mut b, std::time::Duration::from_secs(10), |ev| {
        matches!(ev, NetworkEvent::VoiceChannelJoined { server_id, peer_id, .. } if *server_id == conf_sid && *peer_id == o_dev)
    })
    .await;
    assert!(seated, "SETUP B never saw O in the meeting");
    // O says so twice, once in answer to B's own join.
    settle_round_trip(&relay, &mut b, &mut o, "seated").await;
    drain_events(&mut b);

    bulk_post(&mut o, &sid, 0..BULK_POSTS).await;
    o.cmd_tx
        .send(NodeCommand::VoiceChannelSendSignal {
            server_id: conf_sid.clone(),
            channel_id: "main".into(),
            peer_id: String::new(),
            signal_type: "screen_state".into(),
            payload: r#"{"enabled":true}"#.into(),
        })
        .await
        .unwrap();
    for cmd in [leave(), join(), leave()] {
        o.cmd_tx.send(cmd).await.unwrap();
    }
    let mut seen: Vec<String> = Vec::new();
    let whole = wait_until(60, async || {
        drain_events(&mut o);
        while let Ok(ev) = b.event_rx.try_recv() {
            match ev {
                NetworkEvent::VoiceChannelSignal { server_id, peer_id, signal_type, .. } if server_id == conf_sid && peer_id == o_dev && signal_type == "screen_state" => seen.push(signal_type),
                NetworkEvent::VoiceChannelJoined { server_id, peer_id, .. } if server_id == conf_sid && peer_id == o_dev => seen.push("joined".into()),
                NetworkEvent::VoiceChannelLeft { server_id, peer_id, .. } if server_id == conf_sid && peer_id == o_dev => seen.push("left".into()),
                NetworkEvent::ChannelMessageReceived { message_id, .. } => seen.push(message_id),
                _ => {}
            }
        }
        seen.iter().filter(|s| *s == "left").count() == 2
    })
    .await;
    let last = format!("burst-{}", BULK_POSTS - 1);
    let signals: Vec<&String> = seen.iter().filter(|s| !s.starts_with("burst-")).collect();
    assert!(whole, "a meeting signal was lost behind the burst: {signals:?}");
    assert_eq!(signals, ["screen_state", "left", "joined", "left"]);
    let at = |what: &str| seen.iter().position(|s| s == what);
    assert!(at(&last) < at("screen_state") && at(&last).is_some(), "SETUP the signal passed the burst");
}

/// A commit in the middle of a burst waits with it, while a member already past it posts:
/// B keeps its group, asks nobody to repair it, and ends up with every post.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_burst_with_a_commit_in_it_costs_no_repair() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    assert!(quiet_agreed_group(&[&o, &a, &b], &sid, 30).await.is_some(), "SETUP the group never settled");
    relay.suspend(&b.device_id);
    bulk_post(&mut o, &sid, 0..BULK_POSTS / 2).await;
    drain_and_settle(&relay, &mut o, "half").await;
    g13s3_force_self_update(&o, &sid).await;
    bulk_post(&mut o, &sid, BULK_POSTS / 2..BULK_POSTS).await;
    let mut ids: Vec<String> = (0..BULK_POSTS).map(|n| format!("burst-{n}")).collect();
    let epoch = o.mls_epoch(&sid).await;
    assert!(bulk_until_held(&mut a, &mut [&mut o], &ids, 60).await.is_empty(), "SETUP the third member never got the posts");
    assert!(epoch.is_some() && a.mls_epoch(&sid).await == epoch, "SETUP the third member never got past the commit");
    for n in 0..3 {
        g13s3_post(&a, &sid, &format!("after-{n}")).await;
        ids.push(format!("after-{n}"));
    }
    drain_and_settle(&relay, &mut a, "after").await;
    relay.start_wiretap();
    relay.resume(&b.device_id);
    let left = bulk_until_held(&mut b, &mut [&mut o, &mut a], &ids, BULK_HEAL_SECS).await;
    assert!(left.is_empty(), "never came: {left:?}");
    let repairs = relay.wiretap().frames.iter().filter(|f| f.from == b.device_id && f.label() == "mls_kp").count();
    assert_eq!(repairs, 0, "B asked for a new leaf");
    assert!(quiet_agreed_group(&[&o, &a, &b], &sid, 30).await.is_some(), "the group forked");
}

/// Files posted behind a burst: their bytes come straight here long before their headers'
/// turn, and every one lands.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_files_whose_bytes_come_before_their_headers_all_arrive() {
    const FILES: usize = 30;
    let _g = test_guard();
    let _screen = crate::node::on_screen::OnScreenReset;
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    crate::node::file_handler::set_auto_download_conf(169, HashMap::new());
    let relay = MockRelay::new();
    let (mut o, mut b, sid) = session_server_pair(&relay, 91, 93).await;
    let general = general_channel_of(&sid);
    crate::node::on_screen::set_channels_on_screen([(sid.clone(), general.clone())]);
    bulk_post(&mut o, &sid, 0..120).await;
    let mut fids: Vec<String> = Vec::new();
    let mut landed: HashSet<String> = HashSet::new();
    let mut look = |b: &mut TestNode| {
        while let Ok(ev) = b.event_rx.try_recv() {
            if let NetworkEvent::FileCompleted { file_id, .. } = ev {
                landed.insert(file_id);
            }
        }
        landed.clone()
    };
    for n in 0..FILES {
        let path = global_tmp.path().join(format!("behind-{n}.bin"));
        std::fs::write(&path, vec![n as u8; 4_000 + n]).expect("write the file");
        fids.push(post_channel_file(&mut o, &sid, &general, &path, &format!("file-{n}")).await);
        look(&mut b);
    }
    drain_and_settle(&relay, &mut o, "files").await;
    assert!(fids.last().is_some_and(|fid| b.file_meta(fid).is_none()), "SETUP no header waited");
    let whole = wait_until(120, async || {
        drain_events(&mut o);
        let landed = look(&mut b);
        fids.iter().all(|fid| landed.contains(fid))
    })
    .await;
    let landed = look(&mut b);
    assert!(whole, "{} of {FILES} files never arrived", fids.iter().filter(|fid| !landed.contains(*fid)).count());
}

/// The sender let us in this session, so we keep a way back to it from while its room was
/// hidden from us. Once it left, that way back must not count as its presence: another
/// member that holds its posts is asked at once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
#[allow(clippy::await_holding_lock)] // serializes harness tests; see other tests
async fn bulk_drop_of_a_sender_that_let_us_in_and_left_is_asked_of_another_at_once() {
    let _g = test_guard();
    let global_tmp = crate::test_tmp::tempdir().expect("global tmp");
    unsafe { std::env::set_var("HOLLOW_DATA_DIR", global_tmp.path()); }
    let relay = MockRelay::new();
    let _hold = hold_at_most(SMALL_HOLD);
    let (mut o, mut a, mut b, sid) = fanout_trio(&relay, [(91, 92), (93, 94), (95, 96)]).await;
    // Else a catch-up of the join, open while the session pauses, may bring the posts.
    assert!(bulk_rounds_over(&relay, &mut b, &mut a).await, "SETUP the join's catch-ups never ended");
    relay.suspend(&b.device_id);
    let burst = bulk_burst(&relay, &mut o, &mut b, &sid, "burst", BULK_POSTS).await;
    assert_eq!(bulk_missing(&mut a, &mut [&mut o, &mut b], &sid, &burst, BULK_HEAL_SECS).await, 0, "SETUP the other member never got the posts");
    let asks = [bulk_channel_asks(&b, &o.device_id).await, bulk_channel_asks(&b, &a.device_id).await];
    relay.set_online(&o.device_id, false);
    relay.resume(&b.device_id);
    flush_frames(&relay, &mut b).await;
    assert!(bulk_held(&b, &sid, "burst") < BULK_POSTS, "SETUP the burst fit the bucket");
    assert!(!b.sees_peer(&o.device_id).await, "SETUP a room still shows the sender");
    // A refill (5 s), the ask and its two pages.
    let left = bulk_missing(&mut b, &mut [&mut o, &mut a], &sid, &burst, 40).await;
    let held: HashSet<String> = b.channel_messages(&sid, &general_channel_of(&sid)).into_iter().map(|m| m.text).collect();
    let lost: Vec<usize> = (0..BULK_POSTS).filter(|i| !held.contains(&format!("burst {i}"))).collect();
    let gone = bulk_channel_asks(&b, &o.device_id).await - asks[0];
    let other = bulk_channel_asks(&b, &a.device_id).await - asks[1];
    assert_eq!(left, 0, "{left} posts never came (first {:?}, last {:?}): asked of the sender that left {gone} time(s), of the member that holds them {other} time(s)", lost.first(), lost.last());
    assert_eq!(gone, 0, "the sender that left was asked");
}
