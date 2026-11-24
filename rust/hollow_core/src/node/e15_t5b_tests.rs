//! T5b (e15-t5b): live deletions and edits of rows shown from a peek, the node's copy of
//! what their gates read, and pinned posts past the window.

use std::time::Instant;

use super::e15_t5_tests::*;
use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::node::history_peek::{self, Peeked, PeekedChangeKind, PeekDir, PeekPage, Shown, ShownCache};
use crate::node::message_ops::LiveChange;
use crate::node::resolver;
use crate::node::types::{NetworkEvent, SyncMessageItem};
use crate::storage::messages::StampLimit;

fn now_ms() -> i64 {
    crate::node::types::now_ms()
}

/// Peek rows `0..n` (keys(2)'s, "old words") into Dart's view and the node's copy.
fn peek_rows(f: &mut Fx, n: usize) -> PeekPage {
    // Each command later than the last, past the channel's gap and the same-device gap.
    static AT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let later = std::time::Duration::from_secs(10 * AT.fetch_add(1, std::sync::atomic::Ordering::Relaxed));
    let (device, nonce, _) = asked(&start_fn(f, 1, PeekDir::Older, None, Instant::now() + later));
    let items = desc_rows(f, 0, n);
    the_page(&land_fn(f, &device, page(items, true, Some(false), None, nonce))).expect("a peek page")
}

fn row_ts(f: &Fx, i: usize) -> i64 {
    f.base + i as i64 * 10
}

/// A `kind` signature by `k` over row `i` of the fixture (as `desc_rows` signed it).
fn sig_over(k: &NativeKeypair, f: &Fx, kind: &str, i: usize, at: i64, text: &str) -> (Option<String>, Option<String>) {
    let m = mid(i);
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(&m), reply_to: None, file_id: None, order_us: Some(row_ts(f, i) * 1000), lp_digest: None, album: None, blob_pin: None, ext: None,
    };
    crate::node::crypto_handler::sign_message_versioned(k, &pk_of(k), kind, &format!("{}:{}", f.sid, f.cid), &k.peer_id(), at, &extras, text)
}

struct Ch {
    sid: String,
    cid: String,
    signer: String,
    mid: String,
    at: i64,
    sig: (Option<String>, Option<String>),
    limit: StampLimit,
}

impl Ch {
    fn live(&self) -> LiveChange<'_> {
        LiveChange {
            sid: &self.sid,
            cid: &self.cid,
            signer: &self.signer,
            mid: &self.mid,
            ts: self.at,
            sig: self.sig.0.as_deref(),
            pk: self.sig.1.as_deref(),
            dev: None,
            limit: self.limit,
        }
    }
}

/// A delete of row `i` by `k`, signed over `text`.
fn del(f: &Fx, k: &NativeKeypair, i: usize, text: &str) -> Ch {
    let at = now_ms();
    Ch { sid: f.sid.clone(), cid: f.cid.clone(), signer: k.peer_id(), mid: mid(i), at, sig: sig_over(k, f, "ch-delete", i, at, text), limit: StampLimit::live(at) }
}

fn edit(f: &Fx, k: &NativeKeypair, i: usize, at: i64, text: &str) -> Ch {
    Ch { sid: f.sid.clone(), cid: f.cid.clone(), signer: k.peer_id(), mid: mid(i), at, sig: sig_over(k, f, "ch", i, at, text), limit: StampLimit::live(now_ms()) }
}

fn apply_delete(f: &mut Fx, state: &ServerState, c: &Ch) -> Option<NetworkEvent> {
    let master = us();
    let peeked = Some(Peeked { shown: &mut f.asks.peeks.shown, local_master: &master });
    history_peek::live_delete(peeked, &f.s, state, &c.live())
}

fn apply_edit(f: &mut Fx, state: &ServerState, c: &Ch, text: &str) -> Option<NetworkEvent> {
    let master = us();
    let peeked = Some(Peeked { shown: &mut f.asks.peeks.shown, local_master: &master });
    history_peek::live_edit(peeked, &f.s, state, &c.live(), text, None)
}

fn change_of(e: &Option<NetworkEvent>) -> Option<PeekedChangeKind> {
    match e {
        Some(NetworkEvent::ChannelPeekedChanged(c)) => Some(c.change.clone()),
        Some(_) => panic!("not a peeked change"),
        None => None,
    }
}

fn held(f: &Fx, i: usize) -> bool {
    f.asks.peeks.shown.get(&f.sid, &f.cid, &mid(i)).is_some()
}

/// The author's own live delete of a row Dart shows from a peek removes it there, from
/// the node's copy, and for the rest of the session; nothing reaches the store.
#[test]
fn a_live_delete_of_a_peeked_row_by_its_author_removes_it() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 3);
    assert!(held(&f, 1), "the node keeps no copy of a row it handed Dart");
    let before = db_fingerprint(&f.s);
    let state = f.state.clone();
    let c = del(&f, &keys(2).0, 1, "old words");
    assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), Some(PeekedChangeKind::Deleted { at: c.at }));
    assert!(!held(&f, 1) && held(&f, 0) && held(&f, 2));
    assert!(f.asks.peeks.shown.gone.has(&f.sid, &f.cid, &mid(1)));
    assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), None, "a replayed delete changed the row twice");
    assert_eq!(db_fingerprint(&f.s), before, "a peeked row's delete wrote to the store");
}

/// A delete that does not verify over the row's current text, context and key is
/// refused, and the row stays shown.
#[test]
fn a_peeked_delete_with_a_bad_signature_is_refused() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let k = keys(2).0;
    let mut cases = vec![del(&f, &k, 1, "other words")];
    let mut no_sig = del(&f, &k, 1, "old words");
    no_sig.sig = (None, None);
    cases.push(no_sig);
    let mut wrong_kind = del(&f, &k, 1, "old words");
    wrong_kind.sig = sig_over(&k, &f, "ch", 1, wrong_kind.at, "old words");
    cases.push(wrong_kind);
    let mut wrong_key = del(&f, &k, 1, "old words");
    wrong_key.sig = sig_over(&keys(4).0, &f, "ch-delete", 1, wrong_key.at, "old words");
    cases.push(wrong_key);
    let mut wrong_date = del(&f, &k, 1, "old words");
    wrong_date.at += 1;
    cases.push(wrong_date);
    for (n, c) in cases.iter().enumerate() {
        assert_eq!(change_of(&apply_delete(&mut f, &state, c)), None, "bad delete {n} removed a peeked row");
    }
    assert!(held(&f, 1));
}

/// A member deleting another member's peeked post, with its own valid signature, is
/// refused: the row is not the signer's.
#[test]
fn a_peeked_delete_by_another_member_is_refused() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let c = del(&f, &keys(4).0, 1, "old words");
    assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), None, "another member deleted a peeked post");
    assert!(held(&f, 1));
}

/// A delete naming another channel or server than the peeked row's finds nothing.
#[test]
fn a_peeked_delete_naming_another_channel_or_server_is_refused() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let other = add_channel(&mut f, "other");
    for (sid, cid) in [(f.sid.clone(), other), ("another-server".to_string(), f.cid.clone())] {
        let mut c = del(&f, &keys(2).0, 1, "old words");
        c.sid = sid;
        c.cid = cid;
        assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), None, "a delete reached a row of another place");
    }
    assert!(held(&f, 1));
}

/// A delete dated past what its frame allows is refused (the store's own rule).
#[test]
fn a_peeked_delete_past_its_stamp_limit_is_refused() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let mut c = del(&f, &keys(2).0, 1, "old words");
    c.limit = StampLimit::live(c.at - 60 * 60 * 1000);
    assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), None, "a delete past its frame's limit landed");
    assert!(held(&f, 1));
}

/// A verified edit patches the peeked row once (an older one replayed after it is
/// refused), and the author's later delete verifies over the edited text only.
#[test]
fn a_live_edit_of_a_peeked_row_patches_it_and_the_delete_follows_the_new_text() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let k = keys(2).0;
    let t = now_ms();
    let older = edit(&f, &k, 1, t - 5_000, "first edit");
    let newer = edit(&f, &k, 1, t, "second edit");
    assert_eq!(change_of(&apply_edit(&mut f, &state, &newer, "second edit")), Some(PeekedChangeKind::Edited { text: "second edit".into(), edited_at: t }));
    assert_eq!(change_of(&apply_edit(&mut f, &state, &older, "first edit")), None, "an older edit replayed over a newer one");
    assert_eq!(change_of(&apply_edit(&mut f, &state, &newer, "second edit")), None, "the same edit landed twice");
    let by_other = edit(&f, &keys(4).0, 1, t + 1, "not mine");
    assert_eq!(change_of(&apply_edit(&mut f, &state, &by_other, "not mine")), None, "another member edited a peeked post");
    let forged = edit(&f, &k, 1, t + 2, "signed text");
    assert_eq!(change_of(&apply_edit(&mut f, &state, &forged, "shown text")), None, "an edit landed with text its signature does not cover");
    let stale = del(&f, &k, 1, "old words");
    assert_eq!(change_of(&apply_delete(&mut f, &state, &stale)), None, "a delete over the replaced text landed");
    let current = del(&f, &k, 1, "second edit");
    assert!(change_of(&apply_delete(&mut f, &state, &current)).is_some(), "the delete over the current text was refused");
}

/// A holder that missed the delete serves the row again: it is not shown.
#[test]
fn a_deleted_peeked_row_never_comes_back_on_a_re_peek() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 3);
    let state = f.state.clone();
    let c = del(&f, &keys(2).0, 1, "old words");
    assert!(apply_delete(&mut f, &state, &c).is_some());
    f.asks.peeks.close(&f.sid, &f.cid);
    let again = peek_rows(&mut f, 3);
    let ids: Vec<&str> = again.rows.iter().map(|r| r.message_id.as_str()).collect();
    assert!(!ids.contains(&mid(1).as_str()), "a deleted peeked row came back after the pane reopened");
    assert_eq!(ids.len(), 2);
}

/// A copy served later with an older edit never replaces the verified newer edit, and
/// the event Dart gets shows the newer one too.
#[test]
fn a_re_landed_row_shows_the_newest_verified_edit() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let state = f.state.clone();
    let t = now_ms();
    let fix = edit(&f, &keys(2).0, 1, t, "fixed words");
    assert!(apply_edit(&mut f, &state, &fix, "fixed words").is_some());
    let again = peek_rows(&mut f, 2);
    let row = again.rows.iter().find(|r| r.message_id == mid(1)).expect("the row comes back");
    assert_eq!((row.text.as_str(), row.edited_at), ("fixed words", Some(t)), "a stale copy rolled back a verified edit");
    let kept = f.asks.peeks.shown.get(&f.sid, &f.cid, &mid(1)).unwrap();
    assert_eq!(kept.extras.text.as_deref(), Some("fixed words"));
}

/// A change for a channel this device may no longer read emits nothing, and the
/// channel's copy goes.
#[test]
fn a_peeked_change_for_a_channel_we_may_no_longer_see_emits_nothing() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 2);
    let (kp, owner, pk) = crate::crdt::testkeys::keys(9);
    let (mut stranger, _) = ServerState::found("T".into(), owner, kp, pk);
    stranger.server_id = f.sid.clone();
    let c = del(&f, &keys(2).0, 1, "old words");
    assert_eq!(change_of(&apply_delete(&mut f, &stranger, &c)), None, "a change landed in a channel we cannot read");
    assert_eq!(f.asks.peeks.shown.channel_len(&f.sid, &f.cid), 0, "the channel's copy outlived our access");
}

/// A clear made after the peek covers the row: its change emits nothing.
#[test]
fn a_peeked_change_under_a_later_clear_emits_nothing() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 3);
    f.s.conn_for_test()
        .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, row_ts(&f, 1)])
        .unwrap();
    let state = f.state.clone();
    let c = del(&f, &keys(2).0, 1, "old words");
    assert_eq!(change_of(&apply_delete(&mut f, &state, &c)), None, "a change to cleared history reached Dart");
    assert!(!held(&f, 1), "a cleared row stayed in the copy");
}

/// The copy goes with the pane and with a window change; tombstones stay for the
/// session and go with the server.
#[test]
fn the_shown_cache_goes_with_close_and_window_change() {
    let _g = resolver::test_lock();
    let mut f = fx();
    peek_rows(&mut f, 3);
    let state = f.state.clone();
    let c = del(&f, &keys(2).0, 2, "old words");
    assert!(apply_delete(&mut f, &state, &c).is_some());
    f.asks.peeks.close(&f.sid, &f.cid);
    assert_eq!(f.asks.peeks.shown.len(), 0, "the copy outlived the pane");
    assert!(f.asks.peeks.shown.gone.has(&f.sid, &f.cid, &mid(2)), "a tombstone died with the pane");
    peek_rows(&mut f, 3);
    f.asks.peeks.clear_all();
    assert_eq!(f.asks.peeks.shown.len(), 0, "the copy outlived a window change");
    assert!(f.asks.peeks.shown.gone.has(&f.sid, &f.cid, &mid(2)));
    let master = us();
    let peers = f.peers.clone();
    let room = history_peek::Room { ws_room_peers: &peers, local_master: &master, own_device: "our-own-device" };
    history_peek::sweep(&mut f.asks, &|_| None, &room, Instant::now());
    assert_eq!(f.asks.peeks.shown.gone.len(), 0, "a lost server's tombstones stayed");
}

fn shown_row(sid: &str, cid: &str, i: usize, text: &str) -> Shown {
    let item: SyncMessageItem = serde_json::from_value(serde_json::json!({
        "s": keys(2).1, "t": text, "ts": 1_000 + i as i64, "mid": mid(i), "pk": "k",
    }))
    .unwrap();
    Shown::of_item(sid, cid, &item)
}

/// The copy holds what Dart can show and no more: per channel and in all, by rows and
/// by Dart's byte unit, the least recently landed going first (a re-landing refreshes).
#[test]
fn the_shown_cache_is_bounded_and_evicts_the_least_recently_landed() {
    let mut c = ShownCache::default();
    for i in 0..history_peek::SHOWN_ROWS_PER_CHANNEL + 10 {
        c.land(&mid(i), shown_row("s", "a", i, "x"));
        if i == 2_000 {
            c.land(&mid(0), shown_row("s", "a", 0, "x"));
        }
    }
    assert_eq!(c.channel_len("s", "a"), history_peek::SHOWN_ROWS_PER_CHANNEL);
    assert!(c.get("s", "a", &mid(0)).is_some(), "a re-landed row went as if never refreshed");
    assert!(c.get("s", "a", &mid(1)).is_none(), "the least recently landed row stayed past the cap");
    for ch in ["b", "c"] {
        for i in 0..2_000 {
            c.land(&mid(i), shown_row("s", ch, i, "x"));
        }
    }
    assert!(c.len() <= history_peek::SHOWN_ROWS_IN_ALL, "the copy grew past its total");
    assert_eq!(c.channel_len("s", "a"), 0, "the channel landed least recently stayed past the total");
    assert_eq!(c.channel_len("s", "c"), 2_000);
}

/// Wide text (one UTF-16 unit, three UTF-8 bytes a character) costs what Dart counts:
/// the copy holds at least every row Dart's byte cap holds.
#[test]
fn the_shown_cache_never_evicts_before_darts_caps_for_wide_text() {
    let text: String = "字".repeat(8_000);
    let dart_cost = text.encode_utf16().count() * 2 + 64;
    let dart_holds = 16 * 1024 * 1024 / dart_cost;
    let mut c = ShownCache::default();
    for i in 0..dart_holds {
        c.land(&mid(i), shown_row("s", "a", i, &text));
    }
    assert_eq!(c.channel_len("s", "a"), dart_holds, "the copy evicted a row Dart still shows");
    let short = 16 * 1024 * 1024 / 64;
    let mut c = ShownCache::default();
    for i in 0..short.min(history_peek::SHOWN_ROWS_PER_CHANNEL) {
        c.land(&mid(i), shown_row("s", "a", i, ""));
    }
    assert_eq!(c.channel_len("s", "a"), history_peek::SHOWN_ROWS_PER_CHANNEL, "short rows hit a byte cap before the row cap");
}

/// Tombstones are bounded; at the cap the author holding the most loses its oldest,
/// one at a time, so one author's run of deletes never wipes another's.
#[test]
fn tombstones_evict_one_at_a_time_and_fairly() {
    let mut g = history_peek::Gone::default();
    for i in 0..history_peek::GONE_IN_ALL {
        g.add("s", "c", &format!("a{i}"), "flooder");
    }
    for i in 0..10 {
        g.add("s", "c", &format!("b{i}"), "honest");
    }
    assert_eq!(g.len(), history_peek::GONE_IN_ALL);
    assert!((0..10).all(|i| g.has("s", "c", &format!("b{i}"))), "another author's tombstones were evicted");
    assert!(!g.has("s", "c", "a0") && g.has("s", "c", "a10"), "not the flooder's oldest went first");
    g.forget_server("s");
    assert_eq!(g.len(), 0);
}

// ── Part 1: pinned posts past the window, asked by id ─────────────────────────

use crate::node::history_peek::{Command, Out, PeekEnd};
use crate::node::sync_handler::{self, PageShape};
use crate::node::types::{HavenMessage, MessageEnvelope};

/// Pin rows `ids` (fixture ids) as the owner, keys(1), oldest pin first.
fn pin(f: &mut Fx, ids: &[usize]) {
    for i in ids {
        f.state
            .author_checked(crate::crdt::operations::CrdtPayload::MessagePinned { channel_id: f.cid.clone(), message_id: mid(*i) })
            .expect("the owner pins");
    }
}

fn pins_cmd(f: &Fx, request: u32, page: u8) -> Command {
    Command { sid: f.sid.clone(), cid: f.cid.clone(), request, dir: PeekDir::Pinned, from: None, page }
}

fn start_pins(f: &mut Fx, page: u8, now: Instant) -> Out {
    let c = pins_cmd(f, 9, page);
    let state = f.state.clone();
    let peers = f.peers.clone();
    let master = us();
    let room = history_peek::Room { ws_room_peers: &peers, local_master: &master, own_device: "our-own-device" };
    history_peek::start(&mut f.asks, &f.s, Some(&state), &room, false, c, now)
}

fn asked_ids(out: &Out) -> (String, u64, Vec<String>) {
    let (device, nonce, msg) = asked(out);
    let HavenMessage::ChannelSyncRequest { mids, since_timestamp, .. } = msg else { unreachable!() };
    assert_eq!(since_timestamp, i64::MAX, "a by-id ask an old responder would serve rows for");
    (device, nonce, mids.expect("a by-id ask"))
}

fn pins_page_of(e: &NetworkEvent) -> &PeekPage {
    match e {
        NetworkEvent::ChannelPinnedPage(p) => p,
        _ => panic!("not a pinned page"),
    }
}

/// A by-id page of keys(n)'s signed rows `ids`.
fn by_id_page(f: &Fx, n: u8, ids: &[usize], nonce: u64, more: bool) -> sync_handler::IncomingPage {
    let items = ids.iter().map(|i| signed(&keys(n).0, &f.sid, &f.cid, &mid(*i), row_ts(f, *i), "pinned words")).collect();
    page(items, false, Some(more), None, nonce)
}

/// The ask names the newest unheld pins by pin order, 32 a page, from the pin set and
/// the store alone; a held pin is never asked.
#[test]
fn a_pins_ask_names_only_unheld_pinned_ids_newest_first_at_most_32() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let ids: Vec<usize> = (0..40).collect();
    pin(&mut f, &ids);
    plant(&f.s, &f.sid, &f.cid, f.mark + 5, &mid(39));
    let (_, _, first) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let want: Vec<String> = (7..39).rev().map(mid).collect();
    assert_eq!(first, want, "not the newest 32 unheld pins, newest first");
    f.asks.peeks.close(&f.sid, &f.cid);
    let (_, _, second) = asked_ids(&start_pins(&mut f, 1, Instant::now() + std::time::Duration::from_secs(5)));
    assert_eq!(second, (0..7).rev().map(mid).collect::<Vec<_>>());
}

/// What this device cleared changes nothing in the pins ask (§65): the same ids. A floor
/// just under the mark stops every peek of the channel instead.
#[test]
fn a_pins_ask_is_the_same_with_or_without_a_clear() {
    let _g = resolver::test_lock();
    let ask = |floor: Option<i64>| {
        let mut f = fx();
        pin(&mut f, &[1, 2, 3]);
        if let Some(ts) = floor {
            f.s.conn_for_test()
                .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + ts])
                .unwrap();
        }
        // The holder is picked as every peek picks (fill order); the ids are the point.
        asked_ids(&start_pins(&mut f, 0, Instant::now())).2
    };
    assert_eq!(ask(Some(15)), ask(None), "a clear changed the pins ask");
    let mut f = fx();
    pin(&mut f, &[1]);
    f.s.conn_for_test()
        .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.mark - 60_000])
        .unwrap();
    assert_eq!(told(&start_pins(&mut f, 0, Instant::now())), PeekEnd::Unavailable, "a clear just under the mark still let the channel be peeked");
}

/// A page naming an id not asked, or more rows than asked, is dropped whole.
#[test]
fn a_pins_page_with_an_unasked_id_or_too_many_rows_is_dropped_whole() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let p = by_id_page(&f, 1, &[1, 5], nonce, false);
    let landed = land_fn(&mut f, &device, p);
    assert!(landed.is_some_and(|l| l.events.is_empty()), "a page with an unasked id landed");
    assert!(f.asks.peeks.shown.get(&f.sid, &f.cid, &mid(1)).is_none());
    let next = sweep(&mut f, Instant::now());
    let (_, _, ids) = asked_ids(next.first().expect("the next holder is asked"));
    assert_eq!(ids, vec![mid(2), mid(1)], "a page reaching outside its ask answered part of it");
}

/// F1: a member's own row under a pinned id is not the pinned post: not shown, and the
/// id stays wanted (the next holder is asked).
#[test]
fn a_pin_answered_with_another_authors_row_is_not_shown_and_stays_wanted() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let p = by_id_page(&f, 2, &[1], nonce, false);
    let landed = land_fn(&mut f, &device, p).expect("taken");
    assert!(landed.events.is_empty(), "a squatted pin ended the ask");
    let next = sweep(&mut f, Instant::now());
    let (other, _, ids) = asked_ids(next.first().expect("the next holder is asked"));
    assert_ne!(other, device);
    assert_eq!(ids, vec![mid(1)]);
}

/// A row by the pinner is the pinned post, from any holder; one served by the pinner's
/// own device is too.
#[test]
fn a_pin_by_its_pinner_or_served_by_the_pinners_device_is_shown() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    f.peers.get_mut(&f.sid).unwrap().insert(keys(1).1);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let mut items: Vec<SyncMessageItem> = vec![signed(&keys(1).0, &f.sid, &f.cid, &mid(1), row_ts(&f, 1), "by the pinner")];
    if device == keys(1).1 {
        items.push(signed(&keys(2).0, &f.sid, &f.cid, &mid(2), row_ts(&f, 2), "served by the pinner"));
    }
    let landed = land_fn(&mut f, &device, page(items, false, Some(false), None, nonce)).expect("taken");
    let shown: Vec<String> = landed.events.iter().flat_map(|e| pins_page_of(e).rows.iter().map(|r| r.message_id.clone())).collect();
    assert!(shown.contains(&mid(1)), "the pinner's own post was not shown");
    if device == keys(1).1 {
        assert!(shown.contains(&mid(2)), "a post the pinner's device served was not shown");
        assert_eq!(pins_page_of(landed.events.last().unwrap()).end, PeekEnd::Done);
    }
}

/// Every peek gate holds for pins: a deleted pinned post or one this device cleared is
/// never shown, and it counts as answered (not asked again), so a cleared device asks
/// what any other asks.
#[test]
fn pinned_rows_pass_every_peek_gate() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2, 3]);
    f.s.conn_for_test()
        .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, row_ts(&f, 2)])
        .unwrap();
    let before = db_fingerprint(&f.s);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let mut p = by_id_page(&f, 1, &[1, 2, 3], nonce, false);
    p.messages[2].hidden_at = Some(now_ms());
    let landed = land_fn(&mut f, &device, p).expect("taken");
    let last = pins_page_of(landed.events.last().expect("one answer"));
    assert_eq!(last.end, PeekEnd::Done, "a cleared or deleted pin was asked again");
    let shown: Vec<&str> = landed.events.iter().flat_map(|e| pins_page_of(e).rows.iter().map(|r| r.message_id.as_str())).collect();
    assert!(shown.is_empty(), "a cleared or deleted pin was shown: {shown:?}");
    assert_eq!(last.missing.len(), 3, "a pin not shown was not counted as missing");
    assert_eq!(db_fingerprint(&f.s), before, "a pins answer wrote to the store");
}

/// A channel's scroll peek and its pins ask live side by side; a second pins command
/// waits for the first; holders a scroll peek saw as short are still asked for pins.
#[test]
fn a_pins_peek_and_a_scroll_peek_of_one_channel_coexist() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let t0 = Instant::now();
    asked(&start_fn(&mut f, 1, PeekDir::Older, None, t0));
    let (device, _, _) = asked_ids(&start_pins(&mut f, 0, t0 + std::time::Duration::from_secs(2)));
    assert!(f.asks.peeks.is_open(&f.sid, &f.cid) && f.asks.peeks.pins_open(&f.sid, &f.cid));
    assert!(matches!(told(&start_pins(&mut f, 0, t0 + std::time::Duration::from_secs(4))), PeekEnd::Busy { .. }), "a second pins command replaced the first");
    assert!(f.asks.peeks.open_unnamed_to(&f.sid, &f.cid, &device, t0 + std::time::Duration::from_secs(4)), "a fill could take the pins ask's nonce-less answer");
}

/// A cut by-id page saying more asks the same holder for the rest without spending a try.
#[test]
fn a_by_id_page_cut_by_its_budget_asks_the_same_holder_again() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let p = by_id_page(&f, 1, &[1], nonce, true);
    let landed = land_fn(&mut f, &device, p).expect("taken");
    assert!(landed.events.is_empty());
    let next = sweep(&mut f, Instant::now());
    let (again, _, ids) = asked_ids(next.first().expect("asked again"));
    assert_eq!((again, ids), (device, vec![mid(2)]), "the rest was not asked of the holder that had it");
}

// ── The responder ─────────────────────────────────────────────────────────────

fn by_id_request(f: &Fx, ids: Vec<String>) -> HavenMessage {
    history_peek::pinned_request(&f.sid, &f.cid, &ids, 1)
}

fn served(env: &MessageEnvelope) -> Vec<String> {
    let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!("a page") };
    messages.iter().filter_map(|m| m.mid.clone()).collect()
}

/// A holder serves only the named rows of THAT channel: not another channel's row under
/// a named id, never a DM row, never below where it vouches.
#[test]
fn a_by_id_ask_serves_only_the_named_rows_of_that_channel() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    for i in [1, 2, 3] {
        plant(&holder, &f.sid, &f.cid, row_ts(&f, i), &mid(i));
    }
    plant(&holder, &f.sid, "another-channel", row_ts(&f, 4), &mid(4));
    holder.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id) VALUES ('p', 'dm', 0, 1, ?1)", [mid(5)]).unwrap();
    let page = sync_handler::answer_request(&holder, &by_id_request(&f, vec![mid(1), mid(3), mid(4), mid(5)]));
    assert_eq!(served(&page), vec![mid(1), mid(3)], "a by-id page served rows it was not asked, or of another place");
}

#[test]
fn a_by_id_ask_naming_another_channels_row_serves_nothing() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    plant(&holder, &f.sid, "another-channel", row_ts(&f, 4), &mid(4));
    assert!(served(&sync_handler::answer_request(&holder, &by_id_request(&f, vec![mid(4)]))).is_empty());
}

#[test]
fn a_by_id_ask_naming_a_dm_row_serves_nothing() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    holder.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id) VALUES ('p', 'dm', 0, 1, ?1)", [mid(5)]).unwrap();
    assert!(served(&sync_handler::answer_request(&holder, &by_id_request(&f, vec![mid(5)]))).is_empty());
}

fn by_id_batch(holder: &crate::storage::MessageStore, f: &Fx, ids: Vec<String>, tweak: impl FnOnce(&mut i64, &mut PageShape)) -> Result<(MessageEnvelope, usize), String> {
    let mut since = i64::MAX;
    let mut shape = PageShape { ask: Some(1), mids: Some(ids), ..PageShape::default() };
    tweak(&mut since, &mut shape);
    sync_handler::build_channel_sync_batch(holder, &f.sid, &f.cid, since, &std::collections::HashMap::new(), None, true, None, shape)
}

/// A malformed, repeated or extra id, or an ask asking anything else too, refuses the
/// whole ask before any lookup.
#[test]
fn a_by_id_ask_with_too_many_bad_or_mixed_ids_is_refused() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    plant(&holder, &f.sid, &f.cid, row_ts(&f, 1), &mid(1));
    assert!(by_id_batch(&holder, &f, vec![mid(1)], |_, _| {}).is_ok());
    assert!(by_id_batch(&holder, &f, (0..33).map(mid).collect(), |_, _| {}).is_err(), "33 ids served");
    assert!(by_id_batch(&holder, &f, vec![mid(1), "a:b".into()], |_, _| {}).is_err(), "a malformed id served");
    assert!(by_id_batch(&holder, &f, vec![mid(1), mid(1)], |_, _| {}).is_err(), "a repeated id served");
    assert!(by_id_batch(&holder, &f, vec![], |_, _| {}).is_err(), "an empty by-id ask served");
    assert!(by_id_batch(&holder, &f, vec![mid(1)], |s, _| *s = -1).is_err(), "a by-id ask with a since served");
    assert!(by_id_batch(&holder, &f, vec![mid(1)], |_, p| p.newest_first = true).is_err(), "a mixed by-id ask served");
    assert!(by_id_batch(&holder, &f, vec![mid(1)], |_, p| p.from_row = Some(1)).is_err(), "a mixed by-id ask served");
}

/// A holder lacking part of the channel serves only from where it vouches (F4): a row
/// below its held-from point is never served by id, so a cleared holder and a late one
/// answer alike.
#[test]
fn a_by_id_ask_serves_nothing_below_where_the_holder_vouches() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    for i in [1, 2] {
        plant(&holder, &f.sid, &f.cid, row_ts(&f, i), &mid(i));
    }
    mark_channel(&holder, &f.sid, &f.cid, row_ts(&f, 2));
    let page = sync_handler::answer_request(&holder, &by_id_request(&f, vec![mid(1), mid(2)]));
    assert_eq!(served(&page), vec![mid(2)], "a row below the holder's vouch point was served by id");
}

/// An older responder reads no `mids`: the ask's `since` serves it nothing. Two by-id
/// asks for different ids are two asks to the responder's de-dup.
#[test]
fn a_by_id_ask_reads_as_nothing_to_an_old_responder_and_two_differ() {
    let _g = resolver::test_lock();
    let f = fx();
    let holder = open();
    plant(&holder, &f.sid, &f.cid, row_ts(&f, 1), &mid(1));
    let old = by_id_batch(&holder, &f, vec![mid(1)], |_, p| p.mids = None).unwrap();
    assert!(served(&old.0).is_empty(), "an old responder served rows to a by-id ask");
    let key = |ids: Vec<String>| sync_handler::channel_sync_ask_key(i64::MAX, &std::collections::HashMap::new(), None, None, &PageShape { mids: Some(ids), ..PageShape::default() });
    assert_ne!(key(vec![mid(1)]), key(vec![mid(2)]), "two by-id asks share one de-dup key");
    let json = serde_json::to_value(by_id_request(&f, vec![mid(1)])).unwrap();
    assert!(json.to_string().contains("\"mids\""));
}

/// The by-id ask is answered behind the responder's member gate: a member who may not
/// see a restricted channel is served nothing of it (the arm asks `sync_partner` for
/// the channel before it builds any page, and the by-id page is built there only).
#[test]
fn a_by_id_ask_of_a_restricted_channel_serves_nobody_who_cannot_see_it() {
    let _g = resolver::test_lock();
    let mut f = fx();
    f.state.channels.get_mut(&f.cid).expect("the channel").visibility = crate::crdt::server_state::ChannelVisibility::AdminPlus;
    assert!(!crate::node::crypto_handler::sync_partner(Some(&f.state), &keys(2).1, Some(&f.cid)), "a member who cannot see the channel counts as a sync partner");
    assert!(crate::node::crypto_handler::sync_partner(Some(&f.state), &keys(1).1, Some(&f.cid)));
    let swarm = include_str!("swarm.rs").replace("\r\n", "\n");
    let start = swarm.find("HavenMessage::ChannelSyncRequest { server_id, channel_id, since_timestamp,").expect("the responder arm");
    let arm = &swarm[start..start + swarm[start..].find("build_channel_sync_batch").expect("its page")];
    assert!(arm.contains("sync_partner(server_states.get(&server_id), peer_str, Some(&channel_id))"), "the responder builds a page before its member gate");
    let handler = include_str!("sync_handler.rs").replace("\r\n", "\n");
    assert_eq!(handler.matches("pinned_page(store,").count(), 1, "a by-id page is built outside build_channel_sync_batch");
}

/// A row this device keeps under a pinned id is the pin only as its pinner vouches: the
/// pinner wrote it, or it is dated no later than the pin. Another member's row dated
/// after the pin (it squatted the id once the pin was seen) is not.
#[test]
fn a_stored_row_squatting_a_pinned_id_does_not_resolve_the_pin() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let pinned_at = i64::try_from(f.state.stamps.pins[&f.cid][&mid(1)].physical_ms).unwrap();
    let late = pinned_at + crate::node::crypto_handler::MAX_FUTURE_SKEW_MS + 1;
    assert!(history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(1).1, late), "the pinner's own post was not the pin");
    assert!(history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, pinned_at - 1), "a post older than its pin was not the pin");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, late), "another member's row dated after the pin resolved it");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(2), &keys(1).1, late), "an id nobody pinned resolved a pin");
}

/// A pin whose pinner the fold no longer knows (its ops pruned before HOL-SEC-258) takes a
/// row only from our own devices, never a member's, and a row this device keeps stands;
/// an id nobody pinned is never vouched.
#[test]
fn a_pin_with_no_known_pinner_takes_rows_only_from_our_own_devices() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    f.state.pinned_by.clear();
    assert!(f.state.pin_author(&f.cid, &mid(1)).is_none(), "precondition: no pinner known");
    let ours = us();
    assert!(!history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(1).1, &keys(2).1, &ours), "a member's copy answered a pin nobody vouches for");
    assert!(history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(2).1, &ours, &ours), "our own device's copy was refused");
    assert!(!history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(2), &keys(1).1, &ours, &ours), "an id nobody pinned was vouched");
    assert!(history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, i64::MAX), "a kept row of an unvouched pin was hidden");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(2), &keys(1).1, 0));
    // Through the landing: a member's copy keeps the id wanted, and the ask ends missing it.
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    let p = by_id_page(&f, 1, &[1], nonce, false);
    let landed = land_fn(&mut f, &device, p).expect("taken");
    assert!(landed.events.is_empty(), "a member's copy of an unvouched pin ended the ask");
}
// ---- review fix round (CODE_REVIEW F1-F5) ----

/// A row keys(`n`) signed under `id`, kept by this device.
fn plant_by(f: &Fx, n: u8, ts: i64, id: &str) {
    let item = signed(&keys(n).0, &f.sid, &f.cid, id, ts, "kept words");
    f.s.insert_channel_message(&f.sid, &f.cid, &item.s, &item.t, false, ts, item.sig.as_deref(), item.pk.as_deref(), Some(id), None, None, item.order_us, None, crate::storage::messages::RowV4::NONE)
        .unwrap();
}

fn pinned_at(f: &Fx, i: usize) -> i64 {
    i64::try_from(f.state.stamps.pins[&f.cid][&mid(i)].physical_ms).unwrap()
}

/// F1: another member's row kept under a pinned id, dated a minute after the pin, is not
/// the pin: no skew band lets a post made once the pin was seen stand in for it.
#[test]
fn a_member_row_posted_under_a_pinned_id_after_the_pin_is_not_the_pin() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let at = pinned_at(&f, 1);
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, at + 60_000), "a row a minute after the pin stood in for it");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, at + 1), "a row just after the pin stood in for it");
    assert!(history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, at), "control: a row dated at the pin");
}

/// F2: a kept row the pin does not vouch for never counts as holding the pin, so the
/// pinned post is still asked for.
#[test]
fn a_held_squatter_under_a_pinned_id_keeps_the_pin_wanted() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    plant_by(&f, 4, f.base + 10, &mid(1));
    plant_by(&f, 1, f.base + 20, &mid(2));
    let want = history_peek::pins_wanted(&f.s, &f.state, &f.asks.peeks.shown.gone, &f.sid, &f.cid, 0);
    assert_eq!(want, vec![mid(1)], "a squatter kept under a pinned id hid the pin from the ask, or the pinner's own kept post was asked");
}

/// F2: the pinned post a holder serves is shown over a squatter this device keeps under
/// the same id.
#[test]
fn a_vouched_pin_is_shown_over_a_held_squatter() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    plant_by(&f, 4, f.base + 10, &mid(1));
    let before = db_fingerprint(&f.s);
    let (device, nonce, ids) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    assert_eq!(ids, vec![mid(1)]);
    let p = page(vec![signed(&keys(1).0, &f.sid, &f.cid, &mid(1), f.base + 5, "the pinned post")], false, Some(false), None, nonce);
    let landed = land_fn(&mut f, &device, p).expect("taken");
    let last = pins_page_of(landed.events.last().expect("one answer"));
    assert_eq!(last.end, PeekEnd::Done);
    let rows: Vec<&str> = landed.events.iter().flat_map(|e| pins_page_of(e).rows.iter().map(|r| r.text.as_str())).collect();
    assert_eq!(rows, vec!["the pinned post"], "the squatter kept here suppressed the served pin");
    assert_eq!(db_fingerprint(&f.s), before, "the served pin was written over the kept row");
}

/// F4: the pins ask goes to the pinner's device before other members (only the pinner,
/// or the post's own author, can vouch for a post), whatever the fill order says.
#[test]
fn a_pins_ask_reaches_the_pinners_device_past_four_other_members() {
    let _g = resolver::test_lock();
    for seed in 0..12u64 {
        let mut f = fx();
        f.asks = crate::node::channel_asks::ChannelAsks::with_seed(seed);
        pin(&mut f, &[1]);
        f.peers.get_mut(&f.sid).unwrap().insert(keys(1).1);
        let (device, _, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
        assert_eq!(device, keys(1).1, "seed {seed}: the pins ask went to another member before the pinner");
    }
}

/// F5: page 1 of the pins, asked right after page 0 ended, is asked, not refused as busy.
#[test]
fn a_second_pins_page_right_after_the_first_is_answered() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let ids: Vec<usize> = (0..40).collect();
    pin(&mut f, &ids);
    let t0 = Instant::now();
    let (device, nonce, asked) = asked_ids(&start_pins(&mut f, 0, t0));
    let items = asked.iter().map(|m| signed(&keys(1).0, &f.sid, &f.cid, m, f.base + 1, "pinned")).collect();
    let landed = land_fn(&mut f, &device, page(items, false, Some(false), None, nonce)).expect("taken");
    assert_eq!(pins_page_of(landed.events.last().unwrap()).end, PeekEnd::Done);
    let out = start_pins(&mut f, 1, t0 + std::time::Duration::from_millis(200));
    if let Out::Emit(e) = &out {
        panic!("page 1 right after page 0 was not asked: {:?}", pins_page_of(e).end);
    }
}

/// The owner's companion binding keys(`n`) as the author of pinned fixture row `i`.
fn bind(f: &mut Fx, i: usize, n: u8) {
    let pin = f.state.stamps.pins[&f.cid][&mid(i)].clone();
    f.state
        .author_checked(crate::crdt::operations::CrdtPayload::PinnedPostAuthor { channel_id: f.cid.clone(), message_id: mid(i), pin, author: keys(n).1 })
        .expect("the pinner binds its post's author");
}

/// F1: with the author bound, a kept row by anyone else is not the pin, however it is
/// dated (a backdated squat inside the old date band included).
#[test]
fn a_backdated_squatter_inside_the_window_is_not_the_pin() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    bind(&mut f, 1, 4);
    let at = pinned_at(&f, 1);
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(2).1, at - 60_000), "a backdated squatter stood in for a bound pin");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(1).1, at - 60_000), "the pinner's own row stood in for another author's post");
    assert!(!history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), "", at - 60_000), "an unsigned row stood in for a bound pin");
    assert!(history_peek::stored_pin_vouched(&f.state, &f.cid, &mid(1), &keys(4).1, at + 3_600_000), "the bound author's post was refused");
}

/// F1: a bound pin takes only its author's row from any holder, our own siblings too.
#[test]
fn a_sibling_served_squatter_is_not_the_pin() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let ours = us();
    assert!(history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(2).1, &ours, &ours), "control: unbound, our sibling vouches");
    bind(&mut f, 1, 4);
    assert!(!history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(2).1, &ours, &ours), "our sibling's squatted copy answered a bound pin");
    assert!(!history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(2).1, &keys(1).1, &ours), "the pinner's device vouched another author's row");
    assert!(history_peek::pin_vouched(Some(&f.state), &f.cid, &mid(1), &keys(4).1, &keys(5).1, &ours), "the bound author's row from any holder was refused");
}

/// F3: a pinner whose clock ran behind the post still has its pin shown where the post
/// is kept: the bound author decides, never the dates.
#[test]
fn a_pin_by_a_lagging_pinner_of_a_held_post_still_shows() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    bind(&mut f, 1, 2);
    // Past the old ten-minute band would need a row dated ahead of now; nine minutes after
    // the pin is already past what an unbound pin of another author takes.
    let late = pinned_at(&f, 1) + 9 * 60_000;
    plant_by(&f, 2, late, &mid(1));
    plant_by(&f, 4, late, &mid(2));
    let held = history_peek::pinned_held(&f.s, &f.state, &f.sid, &f.cid);
    let shown: Vec<String> = held.rows.iter().filter_map(|r| r.message_id.clone()).collect();
    assert_eq!(shown, vec![mid(1)], "a lagging pinner's honest pin was hidden");
    assert_eq!(held.not_shown, vec![mid(2)], "a kept row that is not the pin was not reported as held");
}

/// A page naming one id twice vouches by the copy `judge` verified and shows, never by a
/// second copy's claimed sender.
#[test]
fn a_pins_page_naming_an_id_twice_vouches_by_the_copy_it_shows() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    let (device, nonce, _) = asked_ids(&start_pins(&mut f, 0, Instant::now()));
    assert_ne!(device, keys(1).1);
    let squat = signed(&keys(4).0, &f.sid, &f.cid, &mid(1), f.base + 5, "a squatter's words");
    let mut claim = signed(&keys(4).0, &f.sid, &f.cid, &mid(1), f.base + 5, "a squatter's words");
    claim.s = keys(1).1;
    let landed = land_fn(&mut f, &device, page(vec![squat, claim], false, Some(false), None, nonce)).expect("taken");
    assert!(landed.events.is_empty(), "the ask ended though no pin was answered");
    // The squat answered nothing: the next holder is still asked for both pins.
    let next = sweep(&mut f, Instant::now());
    let (_, _, ids) = asked_ids(next.first().expect("the next holder is asked"));
    assert!(ids.contains(&mid(1)), "a second copy's claimed sender vouched the first copy: {ids:?}");
}

/// A kept row counts for a bound pin by the master its signature verifies against, never
/// by the sender it was stored under: a row naming the bound author with no valid
/// signature is not the pin.
#[test]
fn a_kept_row_whose_signature_does_not_verify_is_not_a_bound_pin() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1, 2]);
    bind(&mut f, 1, 4);
    bind(&mut f, 2, 4);
    let ts = f.base + 10;
    let forged = signed(&keys(2).0, &f.sid, &f.cid, &mid(1), ts, "kept words");
    f.s.insert_channel_message(&f.sid, &f.cid, &keys(4).1, &forged.t, false, ts, forged.sig.as_deref(), forged.pk.as_deref(), Some(&mid(1)), None, None, forged.order_us, None, crate::storage::messages::RowV4::NONE)
        .unwrap();
    f.s.insert_channel_message(&f.sid, &f.cid, &keys(4).1, "unsigned words", false, ts, None, None, Some(&mid(2)), None, None, Some(ts * 1000), None, crate::storage::messages::RowV4::NONE)
        .unwrap();
    let held = history_peek::pinned_held(&f.s, &f.state, &f.sid, &f.cid);
    assert!(held.rows.is_empty(), "a row stored under the bound author's name was shown without its signature");
    plant_by(&f, 4, ts, &mid(3));
    assert!(history_peek::held_post_author(&f.s, &f.sid, &f.cid, &mid(3)).as_deref() == Some(keys(4).1.as_str()), "the bound author's own kept post");
    assert!(history_peek::held_post_author(&f.s, &f.sid, &f.cid, &mid(1)).is_none(), "a companion would bind a sender its signature does not name");
}

/// A pin's companion refreshes the server in both CRDT event blocks, never falling into
/// the catch-all that says only "synced" (CLAUDE.md, new CrdtPayload variants).
#[test]
fn the_companion_emits_server_updated_in_both_match_blocks() {
    for (file, src, arm, close) in [
        ("sync_handler.rs", include_str!("sync_handler.rs"), "| CrdtPayload::PinnedPostAuthor { .. } => {", "\n            }\n"),
        ("swarm.rs", include_str!("swarm.rs"), "CrdtPayload::PinnedPostAuthor { .. } => {", "\n                }\n"),
    ] {
        let src = src.replace("\r\n", "\n");
        let at = src.find(arm).unwrap_or_else(|| panic!("{file} has no companion arm"));
        let body = &src[at..at + src[at..].find(close).expect("the arm ends")];
        assert!(body.contains("NetworkEvent::ServerUpdated"), "{file}'s companion arm emits no ServerUpdated");
    }
}

/// F5: each lane keeps its own gap: a scroll peek right after the pins panel asked is
/// asked too (the channel's buckets still bound both).
#[test]
fn a_scroll_peek_right_after_a_pins_open_is_asked() {
    let _g = resolver::test_lock();
    let mut f = fx();
    pin(&mut f, &[1]);
    let t0 = Instant::now();
    asked_ids(&start_pins(&mut f, 0, t0));
    let out = start_fn(&mut f, 1, PeekDir::Older, None, t0 + std::time::Duration::from_millis(200));
    if let Out::Emit(e) = &out {
        panic!("a scroll peek right after a pins open was not asked: {:?}", crate::node::e15_t5_tests::peek_of(e).end);
    }
}
