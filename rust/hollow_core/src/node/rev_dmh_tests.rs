//! Hostile review of a-dmhist (DMs newest first): failing proofs.

use std::time::{Duration, Instant};

use super::dm_change_asks::DmChangeAsks;
use super::dm_history::{self, AskKind, Asked};
use super::dm_sync;
use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::storage::messages::{DmHole, RowV4};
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

const T0: i64 = 1_765_000_000_000;

/// F1: a tail whose newest row does not land (here a bad signature; equally a change
/// stamped past our limit, or a crash between the landing's commit and `settle`) lands
/// the other 99 rows yet opens no hole, so the device holds the newest 99 rows of a
/// 300-row conversation, never fills the rest, and serves its own oldest row as the
/// conversation's START (no `has_more`, no `held_from`).
#[test]
fn rev_a_tail_whose_newest_row_is_refused_still_marks_what_it_lacks() {
    let _g = clean();
    let (bs, asker) = (open(), open());
    bobs_history(&bs, 300, T0);
    let tail = dm_history::desc_page(&bs, &a(), false, -1, None, Some(100), &b(), "asker").unwrap();
    assert_eq!(tail.has_more, Some(true));
    let mut items = tail.items.clone();
    items.last_mut().unwrap().t.push_str(" (top row refused)");
    dm_sync::land_dm_items(&asker, &items, &b(), &a(), true, "b-dev", false);
    assert_eq!(asker.dm_rows_from(&b(), 0, None), 99, "precondition: the other 99 rows landed");
    let tail_ask = Asked { device: "b-dev".into(), convo: b(), kind: AskKind::Tail, since: -1, cursor: None, at: Instant::now() };
    let s = dm_history::settle(&asker, &b(), &tail_ask, &items, true, None, T0);
    let claim = dm_history::desc_page(&asker, &b(), false, -1, None, Some(200), &a(), "asker").unwrap();
    assert!(
        asker.dm_hole(&b()).is_some(),
        "99 rows of a 300-row conversation landed under a tail that said more lies below, yet no hole ({s:?}); \
         this device now serves its oldest row as the start: has_more {:?}, held_from {:?}",
        claim.has_more,
        claim.held_from
    );
}

/// F3: HOL-SEC-259 / R-CH-20 pace next-page asks to one friend IDENTITY at 24 a minute
/// (`DmChangeAsks::next_page`). The filler's fill asks to the friend's device are credited
/// by `grant_pages(.., 1, ..)` in `dm_history::tick` with no pace: a friend answering each
/// at once with a full page gets one ask per page gap.
#[test]
fn rev_the_filler_paces_asks_to_one_friend_identity_like_next_pages() {
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    let hole = DmHole { convo: "f-master".into(), below: 1_000_000, below_mid: "m".into(), all_from: 0, returned: false, probe: false };
    book.history.set_holes(vec![hole], Vec::new(), t0);
    let holders = |_: &str| vec![("f-dev".to_string(), false)];
    let mut n = 0u64;
    let mut nonce = || {
        n += 1;
        n
    };
    let mut sent = 0usize;
    // One minute of dispatch ticks (100 ms); the friend answers every ask at once.
    for i in 0..600u64 {
        let now = t0 + Duration::from_millis(100 * i);
        for p in book.plan_fills(now, false, &holders, &mut nonce) {
            sent += 1;
            book.grant_pages(&p.device, 1, now);
            assert!(book.admit_page(&p.device, now));
            assert!(book.history.take(p.nonce, &p.device, &p.convo).is_some());
            book.history.landed(&p.convo, now);
        }
    }
    assert!(sent <= 24, "the filler asked one friend identity for {sent} pages in a minute (R-CH-20 allows 24)");
}
