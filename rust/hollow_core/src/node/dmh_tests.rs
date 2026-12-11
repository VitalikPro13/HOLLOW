//! Units of DMs newest first (0.15.1, `DM_HISTORY_PLAN.md`): the responder's pages, the
//! hole, the asked-set and the filler's choices.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::dm_change_asks::DmChangeAsks;
use super::dm_history::{self, AskKind, Asked, DmHistory};
use super::dm_sync::{self, FriendAsk, SiblingAsk};
use super::types::*;
use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::storage::messages::RowV4;
use crate::storage::MessageStore;

fn alice() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x41u8; 32])
}
fn bob() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x42u8; 32])
}
fn a() -> String {
    alice().peer_id()
}
fn b() -> String {
    bob().peer_id()
}
fn open() -> MessageStore {
    MessageStore::open(":memory:", &"cd".repeat(32)).expect("open in-memory store")
}
fn clean() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    crate::node::blocklist::clear_for_test();
    g
}
fn mid(i: usize) -> String {
    format!("dmh-{i:05}")
}

/// A DM row signed by `signer` toward `recipient`, filed under `convo`.
fn dm(store: &MessageStore, signer: &NativeKeypair, recipient: &str, convo: &str, is_mine: bool, ts: i64, id: &str) {
    use base64::Engine as _;
    let text = format!("words {id}");
    let extras = SignedExtras { mid: Some(id), order_us: Some(ts * 1000), ..Default::default() };
    let pk = base64::engine::general_purpose::STANDARD.encode(signer.public_key_protobuf());
    let (sig, pk) = sign_message_versioned(signer, &pk, "dm", recipient, &signer.peer_id(), ts, &extras, &text);
    store
        .insert(convo, &text, is_mine, ts, sig.as_deref(), pk.as_deref(), Some(id), None, None, Some(ts * 1000), None, RowV4::NONE)
        .expect("plant DM");
}

/// Bob's copy of `n` messages with Alice, alternating directions, one a millisecond
/// from `t0` (`i` at `t0 + i`).
fn bobs_history(store: &MessageStore, n: usize, t0: i64) {
    store.begin_transaction().unwrap();
    for i in 0..n {
        let ts = t0 + i as i64;
        if i % 2 == 0 {
            dm(store, &bob(), &a(), &a(), true, ts, &mid(i));
        } else {
            dm(store, &alice(), &b(), &a(), false, ts, &mid(i));
        }
    }
    store.commit_transaction().unwrap();
}

fn mids(items: &[DmSyncItem]) -> Vec<String> {
    items.iter().filter_map(|m| m.mid.clone()).collect()
}

fn asked(kind: AskKind, convo: &str, since: i64, cursor: Option<(i64, &str)>) -> Asked {
    Asked { device: "b-dev".into(), convo: convo.into(), kind, since, cursor: cursor.map(|(t, m)| (t, m.to_string())), at: Instant::now() }
}

const T0: i64 = 1_765_000_000_000;

#[test]
fn desc_pages_walk_a_conversation_down_by_its_cursor() {
    let _g = clean();
    let s = open();
    bobs_history(&s, 250, T0);
    let first = dm_history::desc_page(&s, &a(), false, -1, None, Some(100), &b()).expect("a page");
    assert_eq!(mids(&first.items), (150..250).map(mid).collect::<Vec<_>>(), "the newest 100, oldest first");
    assert_eq!((first.has_more, first.held_from), (Some(true), None));
    let top = &first.items[0];
    let second = dm_history::desc_page(&s, &a(), false, -1, Some((top.ts, top.mid.as_deref().unwrap())), Some(200), &b()).unwrap();
    assert_eq!(mids(&second.items), (0..150).map(mid).collect::<Vec<_>>(), "the rest, strictly below the cursor");
    assert_eq!((second.has_more, second.held_from), (None, None), "the stretch's start says neither");
    // The floor: rows strictly after `since`.
    let floored = dm_history::desc_page(&s, &a(), false, T0 + 239, None, Some(100), &b()).unwrap();
    assert_eq!(mids(&floored.items), (240..250).map(mid).collect::<Vec<_>>());
    // Our own sends only, when asked one way; a malformed cursor id gets nothing.
    let mine = dm_history::desc_page(&s, &a(), true, -1, None, Some(20), &b()).unwrap();
    assert!(mine.items.iter().all(|m| m.mine), "a one-way ask carries the responder's own sends");
    assert!(dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 5, "bad id!")), Some(20), &b()).is_none());
}

#[test]
fn desc_page_limit_is_clamped() {
    let _g = clean();
    let s = open();
    bobs_history(&s, 300, T0);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, Some(5), &b()).unwrap().items.len(), 20);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, Some(5_000), &b()).unwrap().items.len(), 200);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, None, &b()).unwrap().items.len(), 100);
}

#[test]
fn a_partial_holder_serves_from_x_and_says_so() {
    let _g = clean();
    let s = open();
    crate::node::resolver::update("a-dev", &a());
    bobs_history(&s, 300, T0);
    // Bob lacks what lies below row 200: a hole topped by that row.
    assert!(s.open_dm_hole(&a(), (T0 + 200, &mid(200)), 0, false, T0).unwrap());
    assert_eq!(s.dm_held_from(&a()), Some(T0 + 201), "a composite top vouches from the next millisecond");
    let p = dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 260, &mid(260))), Some(200), &b()).unwrap();
    assert_eq!(mids(&p.items), (201..260).map(mid).collect::<Vec<_>>(), "nothing below X rides");
    assert_eq!((p.has_more, p.held_from), (None, Some(T0 + 201)), "the page that reached X says so");
    let above = dm_history::desc_page(&s, &a(), false, T0 + 250, None, Some(100), &b()).unwrap();
    assert_eq!(above.held_from, None, "a stretch above X says nothing of it");
    // A catch-up reaching below X starts at X and says so; one above it does not.
    let mut book = DmChangeAsks::default();
    let req = FriendAsk { since: T0, both: true, gap: None, changes: None, changes_after: None, gap_after: None, ask: Some(7), newest_first: false, limit: None, until: None };
    let pages = dm_sync::answer_friend(&s, &mut book, "a-dev", &b(), &req, Instant::now()).pages;
    let MessageEnvelope::DmSyncBatch { messages, held_from, total, .. } = &pages[0] else { panic!("a DM page") };
    assert_eq!(messages.first().and_then(|m| m.mid.clone()), Some(mid(201)));
    assert_eq!((*held_from, *total), (Some(T0 + 201), Some(99)));
    let req = FriendAsk { since: T0 + 250, ..req };
    let pages = dm_sync::answer_friend(&s, &mut book, "a-dev", &b(), &req, Instant::now()).pages;
    let MessageEnvelope::DmSyncBatch { held_from, .. } = &pages[0] else { panic!("a DM page") };
    assert_eq!(*held_from, None);
}

#[test]
fn a_hole_never_shows_as_missing_days() {
    let _g = clean();
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    bobs_history(&s, 50, now - 10 * 86_400_000);
    bobs_history_at(&s, now - 3_600_000);
    let (_, whole) = s.dm_sync_anchor(&a(), true);
    assert!(whole.as_ref().is_some_and(|g| g.from < now - 9 * 86_400_000), "precondition: the digest reaches the old rows");
    assert!(s.open_dm_hole(&a(), (now - 3_600_000, "zz-top"), 0, false, now).unwrap());
    let (_, clipped) = s.dm_sync_anchor(&a(), true);
    assert!(clipped.is_none_or(|g| g.from >= now - 3_600_000), "the hole's days are the filler's, never the digest's");
}

fn bobs_history_at(store: &MessageStore, ts: i64) {
    dm(store, &bob(), &a(), &a(), true, ts, "zz-top");
}

#[test]
fn settle_opens_lowers_and_closes_only_on_landed_rows() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 300, T0);
    let land = |items: &[DmSyncItem]| dm_sync::land_dm_items(&asker, items, &b(), &a(), true, "b-dev", false);
    // A tail sent holding nothing opens the hole at its landed bottom.
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b()).unwrap();
    land(&tail.items);
    let t = asked(AskKind::Tail, &b(), -1, None);
    let s = dm_history::settle(&asker, &b(), &t, &tail.items, true, None, T0);
    assert!(s.opened, "{s:?}");
    assert_eq!(asker.dm_hole(&b()).map(|h| (h.below, h.below_mid)), Some((T0 + 200, mid(200))));
    // A fill below it lowers it, but only through rows that landed.
    let fill = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 200, &mid(200))), Some(100), &b()).unwrap();
    let f = asked(AskKind::Fill, &b(), -1, Some((T0 + 200, &mid(200))));
    let mut forged = fill.items.clone();
    forged[60].t.push_str(" forged");
    land(&forged);
    let s = dm_history::settle(&asker, &b(), &f, &forged, true, None, T0);
    assert!(s.lowered && s.short, "{s:?}");
    assert_eq!(asker.dm_hole(&b()).map(|h| h.below), Some(T0 + 161), "the chain stops above the refused row");
    // An unasked-for stretch never moves it: a page asked from below the top.
    let low = asked(AskKind::Fill, &b(), -1, Some((T0 + 50, &mid(50))));
    let deep = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 50, &mid(50))), Some(100), &b()).unwrap();
    land(&deep.items);
    assert_eq!(dm_history::settle(&asker, &b(), &low, &deep.items, false, None, T0), dm_history::Settled::default());
    assert!(asker.dm_hole(&b()).is_some());
    // The rest down to the start closes it.
    let top = asker.dm_hole(&b()).unwrap();
    let rest = dm_history::desc_page(&bs, &a(), false, -1, Some((top.below, &top.below_mid)), Some(200), &b()).unwrap();
    land(&rest.items);
    let r = asked(AskKind::Fill, &b(), -1, Some((top.below, &top.below_mid)));
    assert!(dm_history::settle(&asker, &b(), &r, &rest.items, rest.has_more == Some(true), rest.held_from, T0).closed);
    assert!(asker.dm_hole(&b()).is_none());
    assert_eq!(asker.dm_rows_from(&b(), 0, None), 300, "every row landed once");
}

#[test]
fn a_short_holder_lowers_but_never_closes() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 300, T0);
    assert!(bs.open_dm_hole(&a(), (T0 + 120, &mid(120)), 0, false, T0).unwrap());
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b()).unwrap();
    dm_sync::land_dm_items(&asker, &tail.items, &b(), &a(), true, "b-dev", false);
    dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, true, None, T0);
    let top = asker.dm_hole(&b()).unwrap();
    let p = dm_history::desc_page(&bs, &a(), false, -1, Some((top.below, &top.below_mid)), Some(200), &b()).unwrap();
    assert_eq!(p.held_from, Some(T0 + 121));
    dm_sync::land_dm_items(&asker, &p.items, &b(), &a(), true, "b-dev", false);
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Fill, &b(), -1, Some((top.below, &top.below_mid))), &p.items, false, p.held_from, T0);
    assert!(s.lowered && s.short && !s.closed, "{s:?}");
    assert_eq!(asker.dm_hole(&b()).map(|h| h.below), Some(T0 + 121));
}

#[test]
fn a_tail_reaching_the_start_opens_nothing() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 40, T0);
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b()).unwrap();
    dm_sync::land_dm_items(&asker, &tail.items, &b(), &a(), true, "b-dev", false);
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, false, None, T0);
    assert_eq!(s, dm_history::Settled::default());
    assert!(asker.dm_hole(&b()).is_none());
}

#[test]
fn a_page_outside_its_ask_does_not_fit() {
    let _g = clean();
    let s = open();
    bobs_history(&s, 120, T0);
    let p = dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 100, &mid(100))), Some(50), &b()).unwrap();
    let ask = asked(AskKind::Fill, &b(), T0 + 49, Some((T0 + 100, &mid(100))));
    assert!(dm_history::page_fits(&ask, &p.items));
    let above = dm_history::desc_page(&s, &a(), false, -1, None, Some(20), &b()).unwrap();
    assert!(!dm_history::page_fits(&ask, &above.items), "rows at or above the cursor");
    let below = asked(AskKind::Fill, &b(), T0 + 90, Some((T0 + 100, &mid(100))));
    assert!(!dm_history::page_fits(&below, &p.items), "rows at or below the floor");
    let mut no_id = p.items.clone();
    no_id[0].mid = None;
    assert!(!dm_history::page_fits(&ask, &no_id), "a row without an id");
}

#[test]
fn the_asked_set_matches_device_and_conversation_and_is_bounded() {
    let mut h = DmHistory::default();
    assert!(h.record(1, asked(AskKind::Fill, "c1", -1, Some((5, "m")))));
    assert!(h.take(1, "other-dev", "c1").is_none(), "another device");
    assert!(h.take(1, "b-dev", "c2").is_none(), "another conversation");
    assert!(h.take(1, "b-dev", "c1").is_some());
    assert!(h.take(1, "b-dev", "c1").is_none(), "one page closes the ask");
    let named: HashSet<String> = ["held".to_string()].into();
    assert!(h.record(2, asked(AskKind::TailAll { named, seen: HashSet::new() }, "", -1, None)));
    assert!(h.take(2, "b-dev", "held").is_none(), "a conversation we held was not tailed");
    assert!(h.take(2, "b-dev", "new").is_some());
    assert!(h.take(2, "b-dev", "new").is_none(), "one page per conversation");
    assert!(h.take(2, "b-dev", "new2").is_some(), "a tail-all stays for its other conversations");
    let mut full = DmHistory::default();
    let n = (0..1_000u64).take_while(|i| full.record(*i, asked(AskKind::Tail, &format!("c{i}"), -1, None))).count();
    assert_eq!(n, 64, "the asked-set is bounded");
}

#[test]
fn an_old_apps_answer_walks_only_a_fill() {
    let now = Instant::now();
    let mut h = DmHistory::default();
    h.record(1, asked(AskKind::Tail, "c1", -1, None));
    h.record(2, asked(AskKind::Fill, "c2", 9, Some((50, "m"))));
    assert!(h.take_legacy(1, "b-dev", "c1", now).is_none(), "a tail answered ascending lands as today");
    assert!(h.is_old("b-dev"));
    assert!(h.take_legacy(2, "x-dev", "c2", now).is_none(), "another device");
    let walk = h.take_legacy(2, "b-dev", "c2", now).expect("a fill answered ascending walks");
    assert_eq!(walk.since, 9);
    // A new sibling's ascending pages of the conversations a tail-all named are routine.
    let mut h = DmHistory::default();
    let named: HashSet<String> = ["held".to_string()].into();
    h.record(3, asked(AskKind::TailAll { named, seen: HashSet::new() }, "", -1, None));
    assert!(h.take_legacy(3, "b-dev", "held", now).is_none());
    assert!(!h.is_old("b-dev"), "a routine page marked a new app old");
    assert!(h.take_legacy(3, "b-dev", "unnamed", now).is_none());
    assert!(h.is_old("b-dev"), "an unnamed conversation served ascending is an old app's answer");
    // One tail-all per sibling.
    h.record(4, asked(AskKind::TailAll { named: HashSet::new(), seen: HashSet::new() }, "", -1, None));
    assert!(h.take(3, "b-dev", "x").is_none() && h.take(4, "b-dev", "x").is_some());
}

#[test]
fn the_filler_prefers_siblings_skips_short_holders_and_paces() {
    let now = Instant::now();
    let mut h = DmHistory::default();
    let hole = |c: &str| crate::storage::messages::DmHole { convo: c.into(), below: 100, below_mid: "m".into(), all_from: 0, returned: false };
    h.set_holes(vec![hole("c1"), hole("c2")], vec!["c1".into(), "c2".into()], now);
    let holders = |_: &str| vec![("friend-dev".to_string(), false), ("sib-dev".to_string(), true)];
    let mut n = 0u64;
    let mut nonce = || {
        n += 1;
        n
    };
    let plans = h.plan(now, false, &holders, &mut nonce);
    assert_eq!(plans.len(), 2, "two conversations at once");
    assert!(plans.iter().all(|p| p.device == "sib-dev" && p.sibling && p.since == -1 && p.cursor == (100, "m".to_string())));
    assert!(h.plan(now, false, &holders, &mut nonce).is_empty(), "one ask out per conversation");
    // A short sibling hands the conversation to the friend; an answered page waits its gap.
    let p = plans[0].clone();
    assert!(h.take(p.nonce, "sib-dev", &p.convo).is_some());
    h.mark_short("sib-dev", &p.convo, now);
    h.landed(&p.convo, now);
    assert!(h.plan(now, false, &holders, &mut nonce).is_empty(), "the page gap");
    let later = now + Duration::from_millis(50);
    let next = h.plan(later, false, &holders, &mut nonce);
    assert_eq!(next.iter().map(|p| (p.convo.as_str(), p.device.as_str())).collect::<Vec<_>>(), [(p.convo.as_str(), "friend-dev")]);
    // An old app is asked only when no new one is online.
    h.note_old("friend-dev", now);
    let only_old = |_: &str| vec![("friend-dev".to_string(), false), ("other-dev".to_string(), false)];
    let mut h2 = DmHistory::default();
    h2.set_holes(vec![hole("c9")], Vec::new(), now);
    h2.note_old("friend-dev", now);
    assert_eq!(h2.plan(now, false, &only_old, &mut nonce)[0].device, "other-dev");
}

#[test]
fn silent_asks_expire_and_mark_their_holder_short() {
    let now = Instant::now();
    let mut h = DmHistory::default();
    h.record(1, asked(AskKind::Fill, "c1", -1, Some((5, "m"))));
    assert!(h.sweep(now + Duration::from_secs(5)).is_empty());
    assert_eq!(h.sweep(now + Duration::from_secs(25)), vec![("b-dev".to_string(), "c1".to_string())]);
    assert_eq!(h.asks_len(), 0);
}

#[test]
fn a_tail_replaces_the_routine_ask_of_an_empty_conversation() {
    let _g = clean();
    let s = open();
    let mut book = DmChangeAsks::default();
    let now = Instant::now();
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), true, now);
    let Some(HavenMessage::DmSyncRequest { newest_first: true, both_directions: true, since_timestamp: -1, limit: Some(100), until: None, ask: Some(nonce), .. }) = ask else {
        panic!("not a tail: {ask:?}")
    };
    assert!(book.history.tail_out("b-dev", &b()));
    // Asked again (the first may never have left), the newer tail takes its place.
    let again = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), true, now);
    let Some(HavenMessage::DmSyncRequest { ask: Some(newer), .. }) = again else { panic!("not a tail") };
    assert!(book.history.take(nonce, "b-dev", &b()).is_none(), "one tail out per device and conversation");
    assert!(book.history.take(newer, "b-dev", &b()).is_some());
    // Holding a row, the routine ask carries its anchor and a nonce for A2.
    dm(&s, &alice(), &b(), &b(), true, T0, "held-1");
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), true, now);
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { newest_first: false, ask: Some(_), .. })), "{ask:?}");
}

#[test]
fn a_full_asked_set_asks_the_old_way() {
    let _g = clean();
    let s = open();
    let mut book = DmChangeAsks::default();
    for i in 0..64u64 {
        assert!(book.history.record(1_000 + i, asked(AskKind::Tail, &format!("c{i}"), -1, None)));
    }
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), true, Instant::now());
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { newest_first: false, since_timestamp: 0, .. })), "{ask:?}");
}

#[test]
fn a_sibling_fill_ask_serves_only_its_conversations_and_tails_serve_the_unnamed() {
    let _g = clean();
    let s = open();
    let me = a();
    crate::node::resolver::update("sib-dev", &me);
    bobs_history(&s, 150, T0);
    dm(&s, &alice(), &"c".repeat(52), &"c".repeat(52), true, T0, "other-1");
    let mut book = DmChangeAsks::default();
    let fill = SiblingAsk {
        per_convo_since: vec![(a(), 10)], gaps: HashMap::new(), changes: HashMap::new(), changes_after: HashMap::new(), gap_after: HashMap::new(),
        ask: Some(3), tails: false, limit: Some(50),
        desc: HashMap::from([(a(), DescCursor { since: -1, until: Some(RowCursor { ts: T0 + 100, mid: mid(100) }) })]),
    };
    let pages = dm_sync::answer_sibling(&s, &mut book, "sib-dev", &me, &fill, Instant::now());
    assert_eq!(pages.len(), 1, "only the named conversation");
    let MessageEnvelope::DmSiblingSyncBatch { convo, messages, newest_first: true, ask: Some(3), has_more: Some(true), .. } = &pages[0] else { panic!("{:?}", pages.len()) };
    assert_eq!((convo.as_str(), mids(messages)), (a().as_str(), (50..100).map(mid).collect::<Vec<_>>()));
    let tails = SiblingAsk { per_convo_since: vec![("c".repeat(52), 0)], desc: HashMap::new(), tails: true, limit: Some(20), ..fill };
    let pages = dm_sync::answer_sibling(&s, &mut book, "sib-dev", &me, &tails, Instant::now());
    let desc: Vec<&MessageEnvelope> = pages.iter().filter(|p| matches!(p, MessageEnvelope::DmSiblingSyncBatch { newest_first: true, .. })).collect();
    assert_eq!(desc.len(), 1, "the conversation the ask left out came as its tail");
    let MessageEnvelope::DmSiblingSyncBatch { convo, messages, .. } = desc[0] else { unreachable!() };
    assert_eq!((convo.as_str(), mids(messages)), (a().as_str(), (130..150).map(mid).collect::<Vec<_>>()));
}

#[test]
fn a_device_holding_nothing_vouches_for_nothing() {
    let _g = clean();
    let (empty, asker) = (open(), open());
    let p = dm_history::desc_page(&empty, &a(), false, -1, None, Some(100), &b()).expect("a page");
    assert!(p.items.is_empty());
    assert_eq!((p.has_more, p.held_from), (None, Some(i64::MAX)), "an empty holder never says the conversation starts");
    // Its word never closes the hole a whole holder's tail opened.
    let bs = open();
    bobs_history(&bs, 300, T0);
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b()).unwrap();
    dm_sync::land_dm_items(&asker, &tail.items, &b(), &a(), true, "b-dev", false);
    assert!(dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, true, None, T0).opened);
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &p.items, false, p.held_from, T0);
    assert!(!s.closed && s.short, "{s:?}");
    assert!(asker.dm_hole(&b()).is_some());
}

#[test]
fn only_a_party_of_the_conversation_answers_a_newest_first_ask() {
    let _g = clean();
    let carol = NativeKeypair::from_secret_bytes(&[0x43u8; 32]).peer_id();
    crate::node::resolver::update("b-dev", &b());
    crate::node::resolver::update("c-dev", &carol);
    crate::node::resolver::update("a-sib", &a());
    assert!(dm_history::desc_sender_ok("b-dev", &b(), &a()), "the friend's own device");
    assert!(!dm_history::desc_sender_ok("c-dev", &b(), &a()), "another person's device");
    assert!(dm_history::desc_sender_ok("a-sib", &b(), &a()), "our own sibling");
    crate::node::blocklist::block(&b());
    assert!(!dm_history::desc_sender_ok("b-dev", &b(), &a()), "a blocked friend");
}

#[test]
fn only_a_page_reaching_the_holes_floor_closes_it_and_only_a_tail_opens_one() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 300, T0);
    // A return's hole: rows from 100 on may be missing below row 250.
    assert!(asker.open_dm_hole(&b(), (T0 + 250, &mid(250)), T0 + 100, true, T0).unwrap());
    let p = dm_history::desc_page(&bs, &a(), false, T0 + 199, Some((T0 + 250, &mid(250))), Some(200), &b()).unwrap();
    dm_sync::land_dm_items(&asker, &p.items, &b(), &a(), true, "b-dev", false);
    let high = asked(AskKind::Fill, &b(), T0 + 199, Some((T0 + 250, &mid(250))));
    let s = dm_history::settle(&asker, &b(), &high, &p.items, false, None, T0);
    assert!(s.lowered && !s.closed, "a start above the hole's floor closes nothing: {s:?}");
    // A fill or walk answered after its hole closed opens none.
    asker.close_dm_hole(&b()).unwrap();
    let f = asked(AskKind::Fill, &b(), -1, Some((T0 + 200, &mid(200))));
    let q = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 200, &mid(200))), Some(50), &b()).unwrap();
    dm_sync::land_dm_items(&asker, &q.items, &b(), &a(), true, "b-dev", false);
    assert!(!dm_history::settle(&asker, &b(), &f, &q.items, true, None, T0).opened);
    assert!(asker.dm_hole(&b()).is_none());
}
