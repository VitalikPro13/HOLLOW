//! Hostile review of e15-t9t4 (Nov 23): each test asserts what the fix round promises;
//! RED before the fixes (REV-1 retention marks, REV-2 capped fill pages, REV-3 change echo).

use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message, sign_message_versioned, SignedExtras};
use crate::node::types::{SyncMessageItem, SyncReactionItem};
use crate::storage::MessageStore;

const SID: &str = "rvsrv";
const CID: &str = "rvsrv-general";
const DAY: i64 = 24 * 60 * 60 * 1000;

fn now() -> i64 {
    crate::node::frame_auth::now_ms()
}

fn open() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
}

fn pk_b64(kp: &NativeKeypair) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(kp.public_key_protobuf())
}

fn post(store: &MessageStore, ts: i64, mid: &str) {
    let kp = NativeKeypair::from_secret_bytes(&[0x5au8; 32]);
    let order_us = ts * 1000;
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(order_us), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{CID}"), &kp.peer_id(), ts, &extras, "x");
    let got = store
        .insert_channel_message_judged(SID, CID, &kp.peer_id(), "x", false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("insert");
    assert_eq!(got, crate::storage::messages::ChannelInsert::Stored, "precondition: {mid} stored");
}

fn mid(i: usize) -> String {
    format!("{:032x}", 0x7e00_0000_u64 + i as u64)
}

/// REV-1: the retention arm is computed, never stored, so once the Owner lifts the
/// policy (or lengthens it) the rows its prune took are forgotten: the device vouches
/// for a stretch it no longer holds (R-CH-18 "never claims a start where its walk stopped").
#[test]
fn rev_lifting_retention_never_vouches_for_what_its_prune_took() {
    let t = now();
    // Lifted to permanent.
    let s = open();
    s.note_retention_seen(SID, t).unwrap();
    s.conn_for_test().execute("UPDATE server_retention_seen SET seen_row = 0", []).unwrap();
    post(&s, t - 40 * DAY, &mid(1));
    post(&s, t - 5 * DAY, &mid(2));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 1, "precondition: the 40-day row is pruned");
    assert_eq!(s.channel_held_from(SID, CID), Some(t - 5 * DAY), "precondition: vouches from the arm");
    s.set_server_retention(SID, None).unwrap();
    let lifted = s.channel_held_from(SID, CID);

    // Lengthened 30 -> 365 days, with a row held at first sight below the pruned one.
    let s2 = open();
    post(&s2, t - 200 * DAY, &mid(11));
    s2.note_retention_seen(SID, t).unwrap();
    post(&s2, t - 100 * DAY, &mid(12));
    post(&s2, t - 5 * DAY, &mid(13));
    s2.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s2.prune_retention_at(SID, t, t).unwrap().messages, 1, "precondition: only the 100-day row goes");
    s2.set_server_retention(SID, Some((0, 365))).unwrap();
    let lengthened = s2.channel_held_from(SID, CID);

    assert!(
        lifted.is_some() && lengthened.is_some_and(|x| x > t - 100 * DAY),
        "after the policy was lifted the device vouches from {lifted:?} (None = the whole channel), after it was \
         lengthened from {lengthened:?} (below the pruned row at {}); both lack rows the prune took",
        t - 100 * DAY
    );
}

/// REV-2: a fill page past HOL-SEC-255's verify budget lands only whole posts (each with
/// every reaction it carried), the newest first, and the fill goes on below the last one
/// landed: nothing is dropped for good.
#[test]
fn rev_a_capped_fill_page_never_loses_reactions_for_good() {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    use crate::node::channel_asks::ChannelAsks;
    use crate::node::sync_handler::{receive_channel_page, IncomingPage, PAGE_VERIFY_BUDGET};
    let _g = crate::node::resolver::test_lock();
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = crate::crdt::server_state::ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    let reactors: Vec<u8> = (4..=18).collect();
    for n in std::iter::once(3u8).chain(reactors.iter().copied()) {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: keys(n).1, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    state.set_device_signer(NativeKeypair::from_secret_bytes(&[0x7cu8; 32]));
    let (us, holder) = (keys(3).1, keys(4).1);
    let cid = format!("{}-general", &sid[..8]);
    let since = i64::try_from(state.member_since(&owner).expect("the owner's span")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let s = open();
    let t = now();
    let okp = keys(1).0;
    let mut items: Vec<SyncMessageItem> = Vec::new();
    for i in 0..100i64 {
        let m = format!("rv-fill-{i:03}");
        let ts = since + 1 + i;
        let extras = SignedExtras { mid: Some(&m), reply_to: None, file_id: None, order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None };
        let (sig, spk) = sign_message_versioned(&okp, &pk_b64(&okp), "ch", &format!("{sid}:{cid}"), &okp.peer_id(), ts, &extras, &m);
        let mut it: SyncMessageItem = serde_json::from_value(serde_json::json!({ "s": okp.peer_id(), "t": m, "ts": ts, "mid": m, "sig": sig, "pk": spk, "order_us": ts * 1000 })).unwrap();
        for n in &reactors {
            let rk = keys(*n).0;
            for e in ["e0", "e1", "e2"] {
                let (rsig, rpk) = sign_message(&rk, &pk_b64(&rk), &format!("reaction:{m}:{e}:{t}"));
                it.reactions.push(SyncReactionItem { e: e.into(), p: keys(*n).1, ts: t, sig: rsig, pk: rpk, dev: None });
            }
        }
        items.push(it);
    }
    items.reverse();
    let total = items.iter().map(|i| i.reactions.len()).sum::<usize>();
    assert!(total + items.len() > PAGE_VERIFY_BUDGET, "precondition: the honest page passes the budget");
    let mut asks = ChannelAsks::with_seed(4242);
    // Our tail goes out as the node sends it, so the fill it starts is tracked.
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let room = std::collections::HashMap::from([(sid.clone(), std::collections::HashSet::from([holder.clone()]))]);
    let ask = crate::node::history_fill::FillAsk { sid: sid.clone(), cid: cid.clone(), want: crate::node::history_fill::Want::Tail };
    crate::node::sync_handler::dispatch_fill_ask(&mut asks, &s, &state, &room, &us, &tx, &mut crate::node::sync_handler::Via::Carry, ask, std::time::Instant::now());
    let nonce = sent_nonce(&mut rx, &holder);
    let page = IncomingPage { messages: items, total: 100, has_more: None, held_from: None, ask: Some(nonce), gap_seen: None, changes_seen: None, newest_first: false };
    receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &holder, &us, page, false).expect("our tail's answer");
    let rows: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get(0)).unwrap();
    assert!(rows > 0 && rows < 100, "precondition: the page past the budget was cut ({rows} posts landed)");
    let held: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM message_reactions", [], |r| r.get(0)).unwrap();
    assert_eq!(held, rows * 45, "a post landed without every reaction it carried ({held} reactions on {rows} posts)");
    let oldest: String = s.conn_for_test().query_row("SELECT message_id FROM channel_messages ORDER BY timestamp LIMIT 1", [], |r| r.get(0)).unwrap();
    assert_eq!(oldest, format!("rv-fill-{:03}", 100 - rows), "the newest posts were not the ones landed");
    assert!(asks.fill_next(&sid, &cid).is_some(), "the fill does not go on below the last post landed");
}

/// REV-3: a responder's change echo lists its days unbounded, and an echo on a page that
/// applied nothing settles every one of them on the event loop; past SETTLED_MAX each
/// insert scans the whole map twice. One empty page with a long echo stalls the loop.
#[test]
fn rev_a_long_change_echo_costs_the_event_loop_nothing() {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    use crate::node::channel_asks::{ChannelAsks, CheckAsk, Holder, Shape, Slot, Standing};
    use crate::node::sync_handler::{receive_channel_page, IncomingPage};
    use crate::node::types::{ChangeEcho, GapDay, GapDigest};
    let _g = crate::node::resolver::test_lock();
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = crate::crdt::server_state::ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    for n in [2u8, 3] {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: keys(n).1, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    state.set_device_signer(NativeKeypair::from_secret_bytes(&[0x7cu8; 32]));
    let (member, us) = (keys(2).1, keys(3).1);
    let cid = format!("{}-general", &sid[..8]);
    let s = open();
    let mut asks = ChannelAsks::with_seed(4343);
    let t0 = std::time::Instant::now();
    let holder = Holder { device: member.clone(), master: member.clone(), standing: Standing::Established };
    asks.start_catch_up(&sid, &cid, std::slice::from_ref(&holder), t0).expect("the member is asked");
    let nonce = asks.record(&sid, &cid, &member, Slot::Catch, Shape::Asc { after: None, from_row: None, walk: false }, None, t0).expect("recorded");
    asks.set_check(nonce, CheckAsk { rows_from: 0, gap_ok: true, changes: GapDigest { until: now(), ..Default::default() }, cont: false });
    let n = 200_000i64;
    let days: Vec<GapDay> = (0..n).map(|d| GapDay { d, n: 1, h: d as u64 }).collect();
    let wire = serde_json::to_vec(&ChangeEcho { days: days.clone(), more: None }).unwrap().len();
    let page = IncomingPage {
        messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(nonce),
        gap_seen: None, changes_seen: Some(Box::new(ChangeEcho { days, more: None })), newest_first: false,
    };
    let start = std::time::Instant::now();
    let _ = receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &member, &us, page, false);
    let took = start.elapsed();
    assert!(
        took < std::time::Duration::from_millis(250),
        "one empty page with a {n}-day echo ({wire} bytes, a 64 MiB frame holds ~{}x more) held the event loop {took:?}",
        (64 * 1024 * 1024) / wire.max(1)
    );
}

fn find_ask(v: &serde_json::Value) -> Option<u64> {
    match v {
        serde_json::Value::Object(m) => m.get("ask").and_then(|a| a.as_u64()).or_else(|| m.values().find_map(find_ask)),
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
