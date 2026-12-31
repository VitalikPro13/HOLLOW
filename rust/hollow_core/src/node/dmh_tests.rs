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
    // "b-dev" is the friend's device: its word ends a hole of the conversation.
    crate::node::resolver::update("b-dev", &b());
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
    let first = dm_history::desc_page(&s, &a(), false, -1, None, Some(100), &b(), "asker").expect("a page");
    assert_eq!(mids(&first.items), (150..250).map(mid).collect::<Vec<_>>(), "the newest 100, oldest first");
    assert_eq!((first.has_more, first.held_from), (Some(true), None));
    let top = &first.items[0];
    let second = dm_history::desc_page(&s, &a(), false, -1, Some((top.ts, top.mid.as_deref().unwrap())), Some(200), &b(), "asker").unwrap();
    assert_eq!(mids(&second.items), (0..150).map(mid).collect::<Vec<_>>(), "the rest, strictly below the cursor");
    assert_eq!((second.has_more, second.held_from), (None, None), "the stretch's start says neither");
    // The floor: rows strictly after `since`.
    let floored = dm_history::desc_page(&s, &a(), false, T0 + 239, None, Some(100), &b(), "asker").unwrap();
    assert_eq!(mids(&floored.items), (240..250).map(mid).collect::<Vec<_>>());
    // Our own sends only, when asked one way; a malformed cursor id gets nothing.
    let mine = dm_history::desc_page(&s, &a(), true, -1, None, Some(20), &b(), "asker").unwrap();
    assert!(mine.items.iter().all(|m| m.mine), "a one-way ask carries the responder's own sends");
    assert!(dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 5, "bad id!")), Some(20), &b(), "asker").is_none());
}

#[test]
fn desc_page_limit_is_clamped() {
    let _g = clean();
    let s = open();
    bobs_history(&s, 300, T0);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, Some(5), &b(), "asker").unwrap().items.len(), 20);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, Some(5_000), &b(), "asker").unwrap().items.len(), 200);
    assert_eq!(dm_history::desc_page(&s, &a(), false, -1, None, None, &b(), "asker").unwrap().items.len(), 100);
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
    let p = dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 260, &mid(260))), Some(200), &b(), "asker").unwrap();
    assert_eq!(mids(&p.items), (201..260).map(mid).collect::<Vec<_>>(), "nothing below X rides");
    assert_eq!((p.has_more, p.held_from), (None, Some(T0 + 201)), "the page that reached X says so");
    let above = dm_history::desc_page(&s, &a(), false, T0 + 250, None, Some(100), &b(), "asker").unwrap();
    assert_eq!(above.held_from, None, "a stretch above X says nothing of it");
    // A catch-up reaching below X starts at X and says so; one above it does not.
    let mut book = DmChangeAsks::default();
    let req = FriendAsk { since: T0, both: true, gap: None, changes: None, changes_after: None, gap_after: None, ask: Some(7), newest_first: false, limit: None, until: None, refs: Vec::new() };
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
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    land(&tail.items);
    let t = asked(AskKind::Tail, &b(), -1, None);
    let s = dm_history::settle(&asker, &b(), &t, &tail.items, true, None, T0);
    assert!(s.opened, "{s:?}");
    assert_eq!(asker.dm_hole(&b()).map(|h| (h.below, h.below_mid)), Some((T0 + 200, mid(200))));
    // A fill below it lowers it, but only through rows that landed.
    let fill = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 200, &mid(200))), Some(100), &b(), "asker").unwrap();
    let f = asked(AskKind::Fill, &b(), -1, Some((T0 + 200, &mid(200))));
    let mut forged = fill.items.clone();
    forged[60].t.push_str(" forged");
    land(&forged);
    let s = dm_history::settle(&asker, &b(), &f, &forged, true, None, T0);
    assert!(s.lowered && s.short, "{s:?}");
    assert_eq!(asker.dm_hole(&b()).map(|h| h.below), Some(T0 + 161), "the chain stops above the refused row");
    // An unasked-for stretch never moves it: a page asked from below the top.
    let low = asked(AskKind::Fill, &b(), -1, Some((T0 + 50, &mid(50))));
    let deep = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 50, &mid(50))), Some(100), &b(), "asker").unwrap();
    land(&deep.items);
    assert_eq!(dm_history::settle(&asker, &b(), &low, &deep.items, false, None, T0), dm_history::Settled::default());
    assert!(asker.dm_hole(&b()).is_some());
    // The rest down to the start closes it.
    let top = asker.dm_hole(&b()).unwrap();
    let rest = dm_history::desc_page(&bs, &a(), false, -1, Some((top.below, &top.below_mid)), Some(200), &b(), "asker").unwrap();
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
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    dm_sync::land_dm_items(&asker, &tail.items, &b(), &a(), true, "b-dev", false);
    dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, true, None, T0);
    let top = asker.dm_hole(&b()).unwrap();
    let p = dm_history::desc_page(&bs, &a(), false, -1, Some((top.below, &top.below_mid)), Some(200), &b(), "asker").unwrap();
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
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    dm_sync::land_dm_items(&asker, &tail.items, &b(), &a(), true, "b-dev", false);
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, false, None, T0);
    // The tail's hole opens at the top and closes at once on the friend's word.
    assert!(s.opened && s.closed && !s.short, "{s:?}");
    assert!(asker.dm_hole(&b()).is_none());
    assert!(asker.dm_held_whole(&b()));
}

#[test]
fn a_page_outside_its_ask_does_not_fit() {
    let _g = clean();
    let s = open();
    bobs_history(&s, 120, T0);
    let p = dm_history::desc_page(&s, &a(), false, -1, Some((T0 + 100, &mid(100))), Some(50), &b(), "asker").unwrap();
    let ask = asked(AskKind::Fill, &b(), T0 + 49, Some((T0 + 100, &mid(100))));
    assert!(dm_history::page_fits(&ask, &p.items));
    let above = dm_history::desc_page(&s, &a(), false, -1, None, Some(20), &b(), "asker").unwrap();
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
    let hole = |c: &str| crate::storage::messages::DmHole { convo: c.into(), below: 100, below_mid: "m".into(), all_from: 0, returned: false, probe: false };
    h.set_holes(vec![hole("c1"), hole("c2")], vec!["c1".into(), "c2".into()], now);
    let holders = |_: &str| vec![("friend-dev".to_string(), false), ("sib-dev".to_string(), true)];
    let mut n = 0u64;
    let mut nonce = || {
        n += 1;
        n
    };
    let plans = h.plan(now, false, &holders, &mut nonce, &mut |_| true);
    assert_eq!(plans.len(), 2, "two conversations at once");
    assert!(plans.iter().all(|p| p.device == "sib-dev" && p.sibling && p.since == -1 && p.cursor == (100, "m".to_string())));
    assert!(h.plan(now, false, &holders, &mut nonce, &mut |_| true).is_empty(), "one ask out per conversation");
    // A short sibling hands the conversation to the friend; an answered page waits its gap.
    let p = plans[0].clone();
    assert!(h.take(p.nonce, "sib-dev", &p.convo).is_some());
    h.mark_short("sib-dev", &p.convo, now);
    h.landed(&p.convo, now);
    assert!(h.plan(now, false, &holders, &mut nonce, &mut |_| true).is_empty(), "the page gap");
    let later = now + Duration::from_millis(50);
    let next = h.plan(later, false, &holders, &mut nonce, &mut |_| true);
    assert_eq!(next.iter().map(|p| (p.convo.as_str(), p.device.as_str())).collect::<Vec<_>>(), [(p.convo.as_str(), "friend-dev")]);
    // An old app is asked only when no new one is online.
    h.note_old("friend-dev", now);
    let only_old = |_: &str| vec![("friend-dev".to_string(), false), ("other-dev".to_string(), false)];
    let mut h2 = DmHistory::default();
    h2.set_holes(vec![hole("c9")], Vec::new(), now);
    h2.note_old("friend-dev", now);
    assert_eq!(h2.plan(now, false, &only_old, &mut nonce, &mut |_| true)[0].device, "other-dev");
}

#[test]
fn silent_asks_expire_and_mark_their_holder_short() {
    let now = Instant::now();
    let mut h = DmHistory::default();
    h.record(1, asked(AskKind::Fill, "c1", -1, Some((5, "m"))));
    h.record(2, asked(AskKind::Tail, "c2", -1, None));
    assert!(h.sweep(now + Duration::from_secs(5)).is_empty());
    assert_eq!(h.sweep(now + Duration::from_secs(25)), vec![("b-dev".to_string(), "c1".to_string())]);
    assert_eq!(h.asks_len(), 0);
    // A tail lost with its socket never passes its holder over for the fill.
    h.set_holes(vec![crate::storage::messages::DmHole { convo: "c2".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], Vec::new(), now);
    let only = |_: &str| vec![("b-dev".to_string(), false)];
    assert_eq!(h.plan(now + Duration::from_secs(25), false, &only, &mut || 3, &mut |_| true).len(), 1);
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
        refs: Vec::new(),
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
    let p = dm_history::desc_page(&empty, &a(), false, -1, None, Some(100), &b(), "asker").expect("a page");
    assert!(p.items.is_empty());
    assert_eq!((p.has_more, p.held_from), (None, Some(i64::MAX)), "an empty holder never says the conversation starts");
    // Its word never closes the hole a whole holder's tail opened.
    let bs = open();
    bobs_history(&bs, 300, T0);
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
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
    let p = dm_history::desc_page(&bs, &a(), false, T0 + 199, Some((T0 + 250, &mid(250))), Some(200), &b(), "asker").unwrap();
    dm_sync::land_dm_items(&asker, &p.items, &b(), &a(), true, "b-dev", false);
    let high = asked(AskKind::Fill, &b(), T0 + 199, Some((T0 + 250, &mid(250))));
    let s = dm_history::settle(&asker, &b(), &high, &p.items, false, None, T0);
    assert!(s.lowered && !s.closed, "a start above the hole's floor closes nothing: {s:?}");
    // A fill or walk answered after its hole closed opens none.
    asker.close_dm_hole(&b()).unwrap();
    let f = asked(AskKind::Fill, &b(), -1, Some((T0 + 200, &mid(200))));
    let q = dm_history::desc_page(&bs, &a(), false, -1, Some((T0 + 200, &mid(200))), Some(50), &b(), "asker").unwrap();
    dm_sync::land_dm_items(&asker, &q.items, &b(), &a(), true, "b-dev", false);
    assert!(!dm_history::settle(&asker, &b(), &f, &q.items, true, None, T0).opened);
    assert!(asker.dm_hole(&b()).is_none());
}

// ── Fix round (hostile review of a-dmhist) ──────────────────────────────────

/// Alice's copy of rows `range` of the same conversation (`i` at `t0 + i`).
fn alices_rows(store: &MessageStore, range: std::ops::Range<usize>, t0: i64) {
    for i in range {
        let ts = t0 + i as i64;
        if i % 2 == 0 {
            dm(store, &bob(), &a(), &b(), false, ts, &mid(i));
        } else {
            dm(store, &alice(), &b(), &b(), true, ts, &mid(i));
        }
    }
}

fn sib_asked(kind: AskKind, convo: &str, since: i64, cursor: Option<(i64, &str)>) -> Asked {
    Asked { device: "a-sib".into(), ..asked(kind, convo, since, cursor) }
}

/// Our own sibling's page reaching the start never closes a conversation's hole (it may
/// hold only part of it): the hole moves down to what landed and the sibling is passed
/// over; the friend's page below it then closes the hole and notes the conversation
/// whole.
#[test]
fn a_siblings_start_claim_waits_for_the_friend() {
    let _g = clean();
    crate::node::resolver::seed_self(&a(), &["a-sib".to_string()]);
    let (sib, asker, friend) = (open(), open(), open());
    alices_rows(&sib, 150..300, T0);
    bobs_history(&friend, 300, T0);
    let page = dm_history::desc_page(&sib, &b(), false, -1, None, Some(200), &a(), "asker").unwrap();
    assert_eq!((page.has_more, page.held_from), (None, None), "precondition: the sibling claims the start");
    dm_sync::land_dm_items(&asker, &page.items, &b(), &a(), false, "a-sib", false);
    let s = dm_history::settle(&asker, &b(), &sib_asked(AskKind::TailAll { named: HashSet::new(), seen: HashSet::new() }, &b(), -1, None), &page.items, false, None, T0);
    assert!(!s.closed && s.short, "a sibling's claim alone ended the fill: {s:?}");
    let hole = asker.dm_hole(&b()).expect("the hole stays for the friend to confirm");
    assert!(!asker.dm_held_whole(&b()));
    let below = dm_history::desc_page(&friend, &a(), false, -1, Some((hole.below, &hole.below_mid)), Some(200), &b(), "asker").unwrap();
    assert_eq!(below.items.len(), 150, "the friend holds what the sibling lacked");
    dm_sync::land_dm_items(&asker, &below.items, &b(), &a(), true, "b-dev", false);
    let f = asked(AskKind::Fill, &b(), -1, Some((hole.below, &hole.below_mid)));
    assert!(dm_history::settle(&asker, &b(), &f, &below.items, false, None, T0).closed);
    assert!(asker.dm_held_whole(&b()), "closed on the friend's word: held from the start");
    assert_eq!(asker.dm_rows_from(&b(), 0, None), 300);
}

/// Saved messages has no friend: our own sibling's word is a party's word there.
#[test]
fn saved_messages_closes_on_a_siblings_word() {
    let _g = clean();
    crate::node::resolver::seed_self(&a(), &["a-sib".to_string()]);
    let asker = open();
    asker.open_dm_hole(&a(), (T0, "x"), 0, false, T0).unwrap();
    let f = sib_asked(AskKind::Fill, &a(), -1, Some((T0, "x")));
    assert!(dm_history::settle(&asker, &a(), &f, &[], false, None, T0).closed);
    assert!(asker.dm_held_whole(&a()));
}

/// A conversation held with no hole and no party's word gets a probe at its oldest row;
/// a probe changes nothing we vouch for; a whole or holed conversation gets none; a
/// return's hole closing notes nothing whole.
#[test]
fn unvouched_conversations_are_probed_without_changing_what_we_vouch() {
    let _g = clean();
    let s = open();
    alices_rows(&s, 0..10, T0);
    dm(&s, &alice(), "c-whole", "c-whole", true, T0, "dmh-whole1");
    s.close_dm_hole_at_start("c-whole", T0).unwrap();
    dm(&s, &alice(), "c-holed", "c-holed", true, T0, "dmh-holed1");
    s.open_dm_hole("c-holed", (T0 + 5, "z"), 0, false, T0).unwrap();
    assert_eq!(s.open_dm_probes(T0).unwrap(), 1);
    let probe = s.dm_hole(&b()).expect("probed");
    assert!(probe.probe && (probe.below, probe.below_mid.as_str(), probe.all_from) == (T0, mid(0).as_str(), 0));
    assert_eq!(s.dm_held_from(&b()), None, "a probe vouches as before");
    assert!(!s.dm_hole("c-holed").unwrap().probe && s.dm_hole("c-whole").is_none());
    assert_eq!(s.open_dm_probes(T0).unwrap(), 0, "one probe per conversation");
    s.open_dm_hole("c-ret", (T0 + 9, ""), T0, true, T0).unwrap();
    s.close_dm_hole_at_start("c-ret", T0).unwrap();
    assert!(!s.dm_held_whole("c-ret"), "a return's hole reaches only its floor");
}

/// A tail opens its hole at the top before anything settles: a page whose newest row
/// did not land leaves the hole there (the fill asks again), never no hole.
#[test]
fn a_tail_hole_opens_at_the_top_and_moves_only_on_a_landed_chain() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 300, T0);
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    let mut items = tail.items.clone();
    items.last_mut().unwrap().t.push_str(" (refused)");
    dm_sync::land_dm_items(&asker, &items, &b(), &a(), true, "b-dev", false);
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &items, true, None, T0);
    assert!(s.opened && !s.lowered);
    assert_eq!(asker.dm_hole(&b()).map(|h| h.below), Some(i64::MAX));
    assert_eq!(asker.dm_held_from(&b()), Some(i64::MAX), "nothing vouched while the top is missing");
}

/// A tail answered by a device holding nothing (a new friendship) opens no hole: the
/// rows that arrive later stay vouched, so the two copies never wait on each other.
#[test]
fn an_empty_tail_opens_no_hole() {
    let _g = clean();
    let (empty, asker) = (open(), open());
    let tail = dm_history::desc_page(&empty, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    assert!(tail.items.is_empty() && tail.held_from == Some(i64::MAX));
    let s = dm_history::settle(&asker, &b(), &asked(AskKind::Tail, &b(), -1, None), &tail.items, false, tail.held_from, T0);
    assert!(!s.opened && asker.dm_hole(&b()).is_none(), "{s:?}");
    alices_rows(&asker, 0..3, T0);
    assert_eq!(asker.dm_held_from(&b()), None, "rows arriving later are vouched");
}

/// The filler's asks to one friend identity share its next-page window and leave a
/// reserve to catch-up pages; asks to our own siblings are not paced.
#[test]
fn fill_asks_leave_catch_up_pages_their_reserve() {
    let _g = clean();
    let mut book = DmChangeAsks::default();
    let now = Instant::now();
    let fits = (0..64).filter(|_| book.fill_ask_fits("b-dev", now)).count();
    assert_eq!(fits, super::dm_change_asks::DM_PAGES_PER_WINDOW - super::dm_change_asks::DM_FILL_RESERVE);
    assert!(book.next_page("b-dev", 5, true, now), "a catch-up page still goes");
    let mut h = DmHistory::default();
    h.set_holes(vec![crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], Vec::new(), now);
    let holders = |_: &str| vec![("f-dev".to_string(), false), ("s-dev".to_string(), true)];
    let mut n = 0;
    let plans = h.plan(now, false, &holders, &mut || { n += 1; n }, &mut |_| false);
    assert_eq!(plans.iter().map(|p| p.device.as_str()).collect::<Vec<_>>(), ["s-dev"]);
    let mut h = DmHistory::default();
    h.set_holes(vec![crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], Vec::new(), now);
    let friend_only = |_: &str| vec![("f-dev".to_string(), false)];
    assert!(h.plan(now, false, &friend_only, &mut || 1, &mut |_| false).is_empty(), "no room: the hole waits");
}

/// 0.14-interop: a page with no nonce answering a fill ends it and that device is never
/// asked to fill again this session; a known new app is preferred over an old one.
#[test]
fn a_nonceless_answer_to_a_fill_is_not_asked_again() {
    let now = Instant::now();
    let mut h = DmHistory::default();
    assert!(h.record(1, asked(AskKind::Fill, "c", -1, Some((9, "m")))));
    assert!(!h.take_deaf("b-dev", "other", now), "another conversation's page");
    assert!(h.take_deaf("b-dev", "c", now));
    assert!(h.is_deaf("b-dev") && h.asks_len() == 0);
    h.set_holes(vec![crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], Vec::new(), now);
    let only = |_: &str| vec![("b-dev".to_string(), false)];
    assert!(h.plan(now, false, &only, &mut || 2, &mut |_| true).is_empty());
    // A 0.15.0 sibling yields to a 0.15.1 friend.
    let mut h = DmHistory::default();
    h.set_holes(vec![crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], Vec::new(), now);
    h.note_old("s-old", now);
    let both = |_: &str| vec![("f-new".to_string(), false), ("s-old".to_string(), true)];
    assert_eq!(h.plan(now, false, &both, &mut || 3, &mut |_| true)[0].device, "f-new");
}

/// A sibling known to read fill asks gets no list of every other conversation.
#[test]
fn a_new_sibling_gets_no_list_of_every_conversation() {
    let held = vec!["c1".to_string(), "c2".to_string(), "c3".to_string()];
    let names = |m: HavenMessage| match m {
        HavenMessage::DmSiblingSyncRequest { per_convo_since, .. } => per_convo_since.into_iter().map(|(c, _)| c).collect::<Vec<_>>(),
        _ => unreachable!(),
    };
    assert_eq!(names(dm_history::sibling_fill_ask(&held, "c2", -1, &(9, "m".into()), 1, true)).len(), 3);
    assert_eq!(names(dm_history::sibling_fill_ask(&held, "c2", -1, &(9, "m".into()), 1, false)), ["c2"]);
}

/// An old app's ascending walk ends a hole only on a party's word and only when its
/// holder vouched for the whole stretch (no `held_from`).
#[test]
fn an_old_apps_walk_ends_a_hole_only_on_a_whole_partys_word() {
    let _g = clean();
    crate::node::resolver::seed_self(&a(), &["a-sib".to_string()]);
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("walk.db").to_string_lossy().to_string();
    let pass = "cd".repeat(32);
    let store = MessageStore::open(&path, &pass).unwrap();
    store.open_dm_hole(&b(), (T0, "m"), 0, false, T0).unwrap();
    drop(store);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let walk = Asked { kind: AskKind::Walk, ..asked(AskKind::Walk, &b(), -1, None) };
    let hole = || MessageStore::open(&path, &pass).unwrap().dm_hole(&b());
    dm_history::walk_on(&tx, &path, &pass, "b-dev", &a(), &b(), &walk, &[], false, Some(T0 - 5), false);
    assert!(hole().is_some(), "a partial friend ended the hole");
    dm_history::walk_on(&tx, &path, &pass, "a-sib", &a(), &b(), &walk, &[], false, None, true);
    assert!(hole().is_some(), "our own sibling's word alone ended the hole");
    dm_history::walk_on(&tx, &path, &pass, "b-dev", &a(), &b(), &walk, &[], false, None, false);
    assert!(hole().is_none());
    assert!(MessageStore::open(&path, &pass).unwrap().dm_held_whole(&b()));
}

/// 0.15.0-interop: a probe never asks an app known old, and an old app's ascending
/// answer to a probe is not walked on (it would re-send the whole conversation); a real
/// hole still walks.
#[test]
fn a_probe_never_walks_an_old_app_through_the_whole_conversation() {
    let _g = clean();
    let now = Instant::now();
    let probe = |probe| crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe };
    let only_old = |_: &str| vec![("b-old".to_string(), false)];
    let mut h = DmHistory::default();
    h.note_old("b-old", now);
    h.set_holes(vec![probe(true)], Vec::new(), now);
    assert!(h.plan(now, false, &only_old, &mut || 1, &mut |_| true).is_empty());
    h.set_holes(vec![probe(false)], Vec::new(), now);
    assert_eq!(h.plan(now, false, &only_old, &mut || 2, &mut |_| true).len(), 1, "a real hole still asks an old app");

    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("probe_walk.db").to_string_lossy().to_string();
    let pass = "cd".repeat(32);
    let (bs, store) = (open(), MessageStore::open(&path, &pass).unwrap());
    bobs_history(&bs, 40, T0);
    let page = dm_history::desc_page(&bs, &a(), false, -1, None, Some(20), &b(), "asker").unwrap().items;
    alices_rows(&store, 30..31, T0);
    assert_eq!(store.open_dm_probes(T0).unwrap(), 1);
    drop(store);
    let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
    let walk = asked(AskKind::Walk, &b(), -1, None);
    assert!(!dm_history::walk_on(&tx, &path, &pass, "b-dev", &a(), &b(), &walk, &page, true, None, false), "a probe walked on");
    let store = MessageStore::open(&path, &pass).unwrap();
    store.drop_dm_probe(&b()).unwrap();
    store.open_dm_hole(&b(), (T0 + 30, &mid(30)), 0, false, T0).unwrap();
    drop(store);
    assert!(dm_history::walk_on(&tx, &path, &pass, "b-dev", &a(), &b(), &walk, &page, true, None, false), "a real hole's walk goes on");
}

/// A device that echoed a nonce of ours this session is 0.15.0 or later: a page of its
/// without one is a routine chain's next page and never ends a fill (it once stalled a
/// return's fill for the session).
#[test]
fn a_next_page_from_an_app_that_echoes_nonces_never_ends_a_fill() {
    let now = Instant::now();
    for note in [|h: &mut DmHistory, now| h.note_echo("b-dev", now), |h: &mut DmHistory, now| h.note_new("b-dev", now)] {
        let mut h = DmHistory::default();
        assert!(h.record(1, asked(AskKind::Fill, "c", -1, Some((9, "m")))));
        note(&mut h, now);
        assert!(!h.take_deaf("b-dev", "c", now));
        assert!(!h.is_deaf("b-dev") && h.asks_len() == 1, "the fill stands");
    }
}

/// Through the landing path: a routine page carrying our nonce notes its device as one
/// that echoes, so its next page (no nonce) leaves our fill standing; a device that
/// never echoed is judged deaf by the same page.
#[test]
fn a_routine_page_with_our_nonce_keeps_its_devices_next_pages_from_ending_a_fill() {
    let path = "dmh-echo-book";
    super::dm_change_asks::with(path, |a| {
        assert!(a.history.record(1, asked(AskKind::Fill, "c", -1, Some((9, "m")))));
        assert!(a.history.record(2, Asked { device: "x-dev".into(), ..asked(AskKind::Fill, "c", -1, Some((9, "m"))) }));
    });
    dm_sync::legacy_or_counted(path, "b-dev", "c", Some(999), None, None);
    dm_sync::legacy_or_counted(path, "b-dev", "c", None, None, None);
    dm_sync::legacy_or_counted(path, "x-dev", "c", None, None, None);
    super::dm_change_asks::with(path, |a| {
        assert!(!a.history.is_deaf("b-dev"), "a next page ended the fill");
        assert!(a.history.is_deaf("x-dev"));
        assert_eq!(a.history.asks_len(), 1);
    });
}

/// A tail's hole never moves where a catch-up starts (only a return's hole, whose top
/// lies above every row we hold): a top at `+inf` would ask for nothing at all.
#[test]
fn a_tail_hole_leaves_the_catch_up_anchor_alone() {
    let _g = clean();
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    bobs_history_at(&s, now - 3_600_000);
    let (before, _) = s.dm_sync_anchor(&a(), true);
    assert!(s.open_dm_hole(&a(), (i64::MAX, ""), 0, false, now).unwrap());
    assert_eq!(s.dm_sync_anchor(&a(), true).0, before);
}

// Mutation survivors (F12, F13, F15)

/// The filler's own ask to a sibling known to read fill asks names only the
/// conversation it fills; an unknown sibling still gets every conversation's since.
#[test]
fn the_fillers_ask_to_a_new_sibling_lists_no_other_conversation() {
    let _g = clean();
    crate::node::resolver::seed_self(&a(), &["a-dev".to_string(), "a-sib".to_string()]);
    let peers = HashMap::from([("room".to_string(), HashSet::from(["a-sib".to_string()]))]);
    let held = vec![b(), "c-other-1".to_string(), "c-other-2".to_string()];
    let listed = |path: &str, new: bool| {
        let now = Instant::now();
        super::dm_change_asks::with(path, |a| {
            a.history.set_holes(vec![crate::storage::messages::DmHole { convo: b(), below: T0, below_mid: "m".into(), all_from: 0, returned: false, probe: false }], held.clone(), now);
            if new {
                a.history.note_new("a-sib", now);
            }
        });
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        assert_eq!(dm_history::ask_fills(&tx, &peers, &a(), "a-dev", path, now, false), [b()]);
        let Ok(super::ws_client::WsCommand::Carry { device, json, .. }) = rx.try_recv() else { panic!("no ask carried") };
        assert_eq!(device, "a-sib");
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::Carried { msg, .. } => match *msg {
                HavenMessage::DmSiblingSyncRequest { per_convo_since, .. } => per_convo_since.into_iter().map(|(c, _)| c).collect::<Vec<_>>(),
                other => panic!("not a sibling ask: {other:?}"),
            },
            other => panic!("not carried: {other:?}"),
        }
    };
    assert_eq!(listed("dmh-fill-old-sib", false).len(), 3);
    assert_eq!(listed("dmh-fill-new-sib", true), [b()]);
}

/// An ascending page saying `held_from` passes its holder over for that conversation's
/// fill; one without it leaves the holder asked.
#[test]
fn an_ascending_page_with_held_from_passes_its_holder_over() {
    let _g = clean();
    let hole = || vec![crate::storage::messages::DmHole { convo: "c".into(), below: 9, below_mid: "m".into(), all_from: 0, returned: false, probe: false }];
    let only = |_: &str| vec![("b-dev".to_string(), false)];
    for (path, held_from, asks) in [("dmh-asc-whole", None, 1), ("dmh-asc-partial", Some(T0), 0)] {
        dm_sync::legacy_or_counted(path, "b-dev", "c", Some(7), None, held_from);
        super::dm_change_asks::with(path, |a| {
            let now = Instant::now();
            a.history.set_holes(hole(), Vec::new(), now);
            assert_eq!(a.history.plan(now, false, &only, &mut || 1, &mut |_| true).len(), asks, "held_from {held_from:?}");
        });
    }
}

/// A probe gives way to a hole our own asks open: the real hole takes its place and
/// changes what we vouch for.
#[test]
fn a_real_hole_replaces_a_probe() {
    let _g = clean();
    let s = open();
    alices_rows(&s, 0..10, T0);
    assert_eq!(s.open_dm_probes(T0).unwrap(), 1);
    assert!(s.dm_hole(&b()).unwrap().probe);
    assert!(s.open_dm_hole(&b(), (T0 + 5, &mid(5)), 0, false, T0).unwrap(), "the probe kept the hole out");
    let hole = s.dm_hole(&b()).unwrap();
    assert!(!hole.probe && (hole.below, hole.below_mid.as_str()) == (T0 + 5, mid(5).as_str()));
    assert_eq!(s.dm_held_from(&b()), Some(T0 + 6));
}

/// A page whose transaction could not begin lands nothing: row by row it would hold the
/// loop for a wait and a sync each, and leave the rows it lost above ones it kept.
#[test]
fn a_page_that_could_not_begin_lands_nothing() {
    let _g = clean();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let (path, pass) = (tmp.path().join("asker.db").to_string_lossy().into_owned(), "cd".repeat(32));
    let (holder, asker) = (open(), MessageStore::open(&path, &pass).unwrap());
    bobs_history(&holder, 12, T0);
    let page = dm_history::desc_page(&holder, &a(), false, -1, None, Some(100), &b(), "asker").expect("a page");
    asker.conn_execute_for_test("PRAGMA busy_timeout = 100;");
    let busy = crate::storage::power_cut::hold_the_write_lock(&path, &pass, 250);
    let before = crate::storage::store_pool::meter::commits_on_this_thread();
    let landed = dm_sync::land_dm_items(&asker, &page.items, &b(), &a(), true, "b-dev", false);
    busy.join().unwrap();
    let commits = crate::storage::store_pool::meter::commits_on_this_thread() - before;
    let rows = asker.load_all_dm_messages(&b()).unwrap().len();
    assert_eq!((rows, commits, landed.new_count, landed.events.len()), (0, 0, 0, 0), "rows, commits, told");
    let landed = dm_sync::land_dm_items(&asker, &page.items, &b(), &a(), true, "b-dev", false);
    assert_eq!(landed.new_count, 12, "the same page lands once the database is free");
}

/// Neither page order goes on past rows that did not land: a newest-first page leaves its
/// hole where it was, an oldest-first one asks for no next page.
#[tokio::test]
#[allow(clippy::await_holding_lock)] // the resolver guard is process-global
async fn a_dm_page_that_did_not_land_is_not_passed_over() {
    use super::dm_change_asks::{with, DmSent};
    let _g = clean();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let (path, pass) = (tmp.path().join("asker.db").to_string_lossy().into_owned(), "cd".repeat(32));
    let (holder, asker) = (open(), MessageStore::open(&path, &pass).unwrap());
    bobs_history(&holder, 300, T0);
    assert!(asker.open_dm_hole(&b(), (T0 + 250, &mid(250)), 0, false, T0).unwrap());
    let desc = |s: &MessageStore| dm_history::desc_page(s, &a(), false, -1, Some((T0 + 250, &mid(250))), Some(50), &b(), "asker").unwrap().items;
    let (events, mut told) = tokio::sync::mpsc::channel(256);
    let (ws, mut sent) = tokio::sync::mpsc::unbounded_channel();
    let mut book = HashMap::new();
    let asks_sent = |rx: &mut tokio::sync::mpsc::UnboundedReceiver<super::ws_client::WsCommand>| std::iter::from_fn(|| rx.try_recv().ok()).count();
    let below = || asker.dm_hole(&b()).expect("the hole").below;
    for (free, nonce) in [(false, 7u64), (true, 8)] {
        with(&path, |a| {
            assert!(a.history.record(nonce, asked(AskKind::Fill, &b(), -1, Some((T0 + 250, &mid(250))))));
            a.record("b-dev", &b(), DmSent::new(nonce + 10, false, false, Instant::now()));
            a.grant_pages("b-dev", 1, Instant::now());
        });
        // Past the 4 s every connection waits for the lock, for one BEGIN after the other.
        let hold = |ms| (!free).then(|| crate::storage::power_cut::hold_the_write_lock(&path, &pass, ms));
        let busy = hold(4_500);
        dm_history::receive_desc_page(&events, &path, &pass, "b-dev", &a(), &b(), desc(&holder), Some(true), None, Some(nonce), true).await;
        busy.map(|b| b.join().unwrap());
        assert_eq!(below(), if free { T0 + 200 } else { T0 + 250 }, "free: {free}: the hole's top");
        let busy = hold(4_500);
        let page = desc(&holder);
        dm_sync::receive_friend_batch(&events, &ws, &mut book, &path, &pass, "b-dev", &a(), page, Some(true), (None, None), Some(nonce + 10), Default::default()).await;
        busy.map(|b| b.join().unwrap());
        assert_eq!(asks_sent(&mut sent) > 0, free, "free: {free}: a next page asked");
        let ended = std::iter::from_fn(|| told.try_recv().ok()).any(|e| matches!(e, NetworkEvent::DmSyncCompleted { new_message_count: 0, .. }));
        assert!(free || ended, "a chain ended untold");
    }
}
