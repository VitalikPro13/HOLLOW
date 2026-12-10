//! T5 peek (e15-t5): the asker, the page's judge and the read-only landing.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use base64::Engine as _;

use crate::crdt::server_state::ServerState;
use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::ChannelAsks;
use crate::node::history_peek::{self, Command, Out, PeekBound, PeekDir, PeekEnd, PeekFile, PeekPage, Room};
use crate::node::resolver;
use crate::node::sync_handler::{self, IncomingPage, PageLanded};
use crate::node::types::{HavenMessage, LinkPreviewRef, NetworkEvent, SyncMessageItem, SyncReactionItem};
use crate::storage::MessageStore;

pub(super) fn open() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
}

pub(super) fn keys(n: u8) -> (NativeKeypair, String) {
    let (kp, id, _) = crate::crdt::testkeys::keys(n);
    (kp, id)
}

/// The peeking device's identity.
pub(super) fn us() -> String {
    keys(3).1
}

pub(super) fn pk_of(k: &NativeKeypair) -> String {
    base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
}

/// A server founded by keys(1) with members keys(2), keys(4), keys(5), keys(6) and us.
pub(super) fn server() -> ServerState {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    let (kp, owner, pk) = crate::crdt::testkeys::keys(1);
    let (mut state, _) = ServerState::found("S".into(), owner, kp, pk);
    let sid = state.server_id.clone();
    for n in [2u8, 3, 4, 5, 6] {
        let ask = JoinAsk::sign(&sid, 1, &crate::crdt::testkeys::keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: keys(n).1, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    state
}

pub(super) struct Fx {
    pub(super) state: ServerState,
    pub(super) sid: String,
    pub(super) cid: String,
    pub(super) s: MessageStore,
    pub(super) asks: ChannelAsks,
    pub(super) peers: HashMap<String, HashSet<String>>,
    /// Rows below the window start here (inside every member's span).
    pub(super) base: i64,
    /// The window's mark; the one row we hold sits just above it.
    pub(super) mark: i64,
}

pub(super) fn mark_channel(s: &MessageStore, sid: &str, cid: &str, mark: i64) {
    s.conn_for_test()
        .execute("INSERT OR REPLACE INTO channel_window_marks (server_id, channel_id, kept_from) VALUES (?1, ?2, ?3)", rusqlite::params![sid, cid, mark])
        .unwrap();
}

pub(super) fn fx() -> Fx {
    let state = server();
    let sid = state.server_id.clone();
    let cid = format!("{}-general", &sid[..8]);
    let s = open();
    // Rows after every member's join; the mark far enough above them that a clear
    // among them still lets the channel be peeked (`keep_window::CLEAR_NEAR_MARK_MS`).
    let base = crate::node::types::now_ms() + 60_000;
    let mark = base + 2 * 86_400_000;
    s.set_history_window(Some(30), crate::node::types::now_ms()).unwrap();
    mark_channel(&s, &sid, &cid, mark);
    plant(&s, &sid, &cid, mark + 1, &held_mid(0));
    let peers = HashMap::from([(sid.clone(), [keys(2).1, keys(4).1, keys(5).1, keys(6).1].into_iter().collect())]);
    Fx { state, sid, cid, s, asks: ChannelAsks::with_seed(7), peers, base, mark }
}

pub(super) fn add_channel(f: &mut Fx, name: &str) -> String {
    let cid = format!("{}-{name}", &f.sid[..8]);
    f.state
        .author_checked(crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: cid.clone(), name: name.into(), category: None, channel_type: "text".into() })
        .expect("the owner adds a channel");
    mark_channel(&f.s, &f.sid, &cid, f.mark);
    cid
}

pub(super) fn held_mid(i: usize) -> String {
    format!("held{i:028x}")
}

pub(super) fn mid(i: usize) -> String {
    format!("{:032x}", 0x7500_0000_u64 + i as u64)
}

/// A row we hold, as the one insert stores it.
pub(super) fn plant(s: &MessageStore, sid: &str, cid: &str, ts: i64, mid: &str) {
    let item = signed(&keys(1).0, sid, cid, mid, ts, "held");
    s.insert_channel_message(sid, cid, &item.s, &item.t, false, ts, item.sig.as_deref(), item.pk.as_deref(), Some(mid), None, None, item.order_us, None, crate::storage::messages::RowV4::NONE)
        .unwrap();
}

#[allow(clippy::too_many_arguments)]
pub(super) fn signed_with(k: &NativeKeypair, sid: &str, cid: &str, mid: &str, ts: i64, text: &str, lp: Option<&LinkPreviewRef>, file_id: Option<&str>) -> SyncMessageItem {
    let digest = lp.map(crate::node::crypto_handler::link_preview_digest);
    let extras = crate::node::crypto_handler::SignedExtras {
        mid: Some(mid), reply_to: None, file_id, order_us: Some(ts * 1000), lp_digest: digest.as_deref(), album: None, blob_pin: None, ext: None,
    };
    let (sig, pk) = crate::node::crypto_handler::sign_message_versioned(k, &pk_of(k), "ch", &format!("{sid}:{cid}"), &k.peer_id(), ts, &extras, text);
    let mut item: SyncMessageItem = serde_json::from_value(serde_json::json!({
        "s": k.peer_id(), "t": text, "ts": ts, "mid": mid, "sig": sig, "pk": pk, "order_us": ts * 1000,
    }))
    .unwrap();
    item.lp = lp.cloned().map(Box::new);
    item.lp_digest = digest;
    item.file_id = file_id.map(str::to_string);
    item
}

pub(super) fn signed(k: &NativeKeypair, sid: &str, cid: &str, mid: &str, ts: i64, text: &str) -> SyncMessageItem {
    signed_with(k, sid, cid, mid, ts, text, None, None)
}

/// Rows `from..from + n` by keys(2), below the mark, newest first (a descending page).
pub(super) fn desc_rows(f: &Fx, from: usize, n: usize) -> Vec<SyncMessageItem> {
    (from..from + n).rev().map(|i| signed(&keys(2).0, &f.sid, &f.cid, &mid(i), f.base + i as i64 * 10, "old words")).collect()
}

pub(super) fn asc_rows(f: &Fx, from: usize, n: usize) -> Vec<SyncMessageItem> {
    (from..from + n).map(|i| signed(&keys(2).0, &f.sid, &f.cid, &mid(i), f.base + i as i64 * 10, "old words")).collect()
}

pub(super) fn cursor_of(f: &Fx, i: usize) -> (i64, String) {
    (f.base + i as i64 * 10, mid(i))
}

pub(super) fn cmd(f: &Fx, request: u32, dir: PeekDir, from: Option<(i64, String)>) -> Command {
    Command { sid: f.sid.clone(), cid: f.cid.clone(), request, dir, from, page: 0 }
}

pub(super) fn start_fn(f: &mut Fx, request: u32, dir: PeekDir, from: Option<(i64, String)>, now: Instant) -> Out {
    let c = cmd(f, request, dir, from);
    let state = f.state.clone();
    let peers = f.peers.clone();
    let master = us();
    let room = Room { ws_room_peers: &peers, local_master: &master, own_device: "our-own-device" };
    history_peek::start(&mut f.asks, &f.s, Some(&state), &room, false, c, now)
}

pub(super) fn asked(out: &Out) -> (String, u64, HavenMessage) {
    match out {
        Out::Ask { device, msg } => {
            let HavenMessage::ChannelSyncRequest { ask, .. } = &**msg else { panic!("a channel sync ask") };
            (device.clone(), ask.expect("a nonce"), (**msg).clone())
        }
        Out::Emit(e) => panic!("no ask went out: {:?}", peek_of(e).end),
    }
}

pub(super) fn peek_of(e: &NetworkEvent) -> &PeekPage {
    match e {
        NetworkEvent::ChannelOlderPage(p) | NetworkEvent::ChannelPinnedPage(p) => p,
        _ => panic!("not a peek page"),
    }
}

pub(super) fn told(out: &Out) -> PeekEnd {
    match out {
        Out::Emit(e) => peek_of(e).end,
        Out::Ask { device, .. } => panic!("an ask went to {device}"),
    }
}

pub(super) fn page(messages: Vec<SyncMessageItem>, newest_first: bool, has_more: Option<bool>, held_from: Option<i64>, ask: u64) -> IncomingPage {
    IncomingPage { messages, total: 0, has_more, held_from, ask: Some(ask), gap_seen: None, changes_seen: None, newest_first }
}

pub(super) fn land_fn(f: &mut Fx, from: &str, p: IncomingPage) -> Option<PageLanded> {
    let (sid, cid) = (f.sid.clone(), f.cid.clone());
    sync_handler::receive_channel_page(&f.s, &mut f.asks, Some(&f.state), &sid, &cid, from, &us(), p, false)
}

pub(super) fn the_page(landed: &Option<PageLanded>) -> Option<PeekPage> {
    let landed = landed.as_ref()?;
    assert!(landed.events.len() <= 1, "a peek page emitted {} events", landed.events.len());
    landed.events.first().map(|e| peek_of(e).clone())
}

pub(super) fn sweep(f: &mut Fx, now: Instant) -> Vec<Out> {
    let state = f.state.clone();
    let peers = f.peers.clone();
    let master = us();
    let room = Room { ws_room_peers: &peers, local_master: &master, own_device: "our-own-device" };
    history_peek::sweep(&mut f.asks, &|sid| (sid == state.server_id).then_some(&state), &room, now)
}

/// Every table's row count and a hash of its rows, sqlite_sequence included.
pub(super) fn db_fingerprint(s: &MessageStore) -> Vec<(String, usize, String)> {
    use sha2::{Digest, Sha256};
    let conn = s.conn_for_test();
    let tables: Vec<String> = conn
        .prepare("SELECT name FROM sqlite_master WHERE type = 'table' ORDER BY name")
        .unwrap()
        .query_map([], |r| r.get(0))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    tables
        .into_iter()
        .map(|t| {
            let mut stmt = conn.prepare(&format!("SELECT * FROM \"{t}\"")).unwrap();
            let cols = stmt.column_count();
            let mut rows: Vec<String> = stmt
                .query_map([], |r| Ok((0..cols).map(|i| format!("{:?}", r.get_ref(i).unwrap())).collect::<Vec<_>>().join("\u{1f}")))
                .unwrap()
                .map(Result::unwrap)
                .collect();
            rows.sort();
            let hash = hex::encode(Sha256::digest(rows.join("\u{1e}").as_bytes()));
            (t, rows.len(), hash)
        })
        .collect()
}


macro_rules! start {
    ($f:ident, $req:expr, $dir:expr, $from:expr, $now:expr) => {{
        let (req, dir, from, now) = ($req, $dir, $from, $now);
        start_fn(&mut $f, req, dir, from, now)
    }};
}

macro_rules! land {
    ($f:ident, $d:expr, $p:expr) => {{
        let d: String = ($d).to_string();
        let p = $p;
        land_fn(&mut $f, &d, p)
    }};
}

macro_rules! older {
    ($f:ident, $items:expr, $more:expr, $held:expr) => {{
        let (items, more, held) = ($items, $more, $held);
        older_fn(&mut $f, items, more, held)
    }};
}

// ── the peek set ────────────────────────────────────────────────────────────────

/// A page lands as a peek only when it names the live peek's nonce, from the device
/// asked, for that server and channel, within its TTL; one page per ask.
#[test]
fn a_peek_nonce_answers_only_its_server_channel_and_device() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    let other = keys(if device == keys(4).1 { 5 } else { 4 }).1;
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &other, nonce, now).is_none(), "another device's page took the peek");
    assert!(f.asks.peeks.take(&f.sid, "elsewhere", &device, nonce, now).is_none(), "another channel's page took the peek");
    assert!(f.asks.peeks.take("another-server", &f.cid, &device, nonce, now).is_none(), "another server's page took the peek");
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce ^ 1, now).is_none(), "a random nonce took the peek");
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce, now + Duration::from_secs(61)).is_none(), "a page past its TTL took the peek");
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce, now).is_some());
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce, now).is_none(), "one ask took two pages");
}

/// One peek per channel, four in all: a fifth channel's command ends Busy, nothing sent.
#[test]
fn peeks_are_one_per_channel_and_four_in_all() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let cids: Vec<String> = (0..5).map(|i| add_channel(&mut f, &format!("c{i}"))).collect();
    for (i, cid) in cids.iter().enumerate() {
        f.cid = cid.clone();
        let out = start!(f, i as u32, PeekDir::Older, None, now + Duration::from_millis(i as u64));
        if i < 4 {
            asked(&out);
        } else {
            assert!(matches!(told(&out), PeekEnd::Busy { .. }), "a fifth peek went out");
        }
    }
    // A second command of an open channel replaces its peek, never a second one.
    f.cid = cids[0].clone();
    asked(&start!(f, 9, PeekDir::Older, Some(cursor_of(&f, 50)), now + Duration::from_secs(2)));
    let open = cids.iter().filter(|c| f.asks.peeks.is_open(&f.sid, c)).count();
    assert_eq!(open, 4, "one channel holds two peeks or one went missing");
}

/// A new peek of a channel retires the one in flight: its late page drops.
#[test]
fn a_new_peek_of_a_channel_replaces_the_one_in_flight() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (d1, n1, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    let (_, n2, _) = asked(&start!(f, 2, PeekDir::Older, Some(cursor_of(&f, 50)), now + Duration::from_secs(2)));
    assert_ne!(n1, n2);
    let late = land!(f, &d1, page(desc_rows(&f, 0, 10), true, Some(true), None, n1));
    assert!(the_page(&late).is_none(), "the replaced peek's page reached Dart");
}

/// (F3) A re-send of the same direction and cursor keeps the devices already tried.
#[test]
fn a_resend_of_the_same_cursor_keeps_its_tried_devices() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let mut seen = HashSet::new();
    for i in 0..4u32 {
        let (d, _, _) = asked(&start!(f, i, PeekDir::Older, None, now + Duration::from_millis(u64::from(i) * 1_500)));
        assert!(seen.insert(d.clone()), "a re-send asked {d} again");
    }
    let end = start!(f, 5, PeekDir::Older, None, now + Duration::from_millis(6_000));
    assert_eq!(told(&end), PeekEnd::Nobody, "a re-send restarted the hand-on chain");
}

/// The peek set and the asked-set never take each other's nonces; a nonce-less page
/// never answers a peek.
#[test]
fn a_peek_nonce_is_never_taken_by_the_fill_or_catch_up_set() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    assert!(f.asks.take(&f.sid, &f.cid, &device, nonce, now).is_none(), "the asked-set took a peek nonce");
    let shape = crate::node::channel_asks::Shape::Asc { after: None, from_row: None, walk: false };
    let catch = f.asks.record(&f.sid, &f.cid, &device, crate::node::channel_asks::Slot::Aside, shape, None, now).unwrap();
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, catch, now).is_none(), "the peek set took a catch-up nonce");
    let mut bare = page(desc_rows(&f, 0, 5), true, Some(true), None, 0);
    bare.ask = None;
    let landed = land!(f, &device, bare);
    assert!(the_page(&landed).is_none_or(|p| p.request != 1), "a nonce-less page answered a peek");
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce, now).is_some(), "the peek was spent by a nonce-less page");
}

/// A silent device hands the peek on, never the same device twice in one command, and
/// the command ends Nobody exactly once by its deadline.
#[test]
fn a_silent_peek_hands_on_once_per_device_and_ends_nobody() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let t0 = Instant::now();
    let (first, _, _) = asked(&start!(f, 1, PeekDir::Older, None, t0));
    let mut seen = vec![first];
    let mut ends = Vec::new();
    for step in 1..=6u32 {
        for out in sweep(&mut f, t0 + history_peek::PEEK_SILENCE * step) {
            match out {
                Out::Ask { device, .. } => {
                    assert!(!seen.contains(&device), "{device} asked twice in one command");
                    seen.push(device);
                }
                Out::Emit(e) => ends.push(peek_of(&e).end),
            }
        }
    }
    assert_eq!(seen.len(), history_peek::PEEK_TRIES, "not every try was used: {seen:?}");
    assert_eq!(ends, vec![PeekEnd::Nobody], "the command did not end exactly once with Nobody");
}

/// An online sibling of ours that may read the channel is asked before anyone else.
#[test]
fn a_peek_asks_our_own_sibling_first() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let sibling = NativeKeypair::from_secret_bytes(&[0x75u8; 32]).peer_id();
    resolver::update(&sibling, &us());
    f.peers.get_mut(&f.sid).unwrap().insert(sibling.clone());
    let (device, _, _) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    resolver::forget_for_test(&sibling);
    assert_eq!(device, sibling, "another member was asked before our own sibling");
}

/// An old app is never asked; a holder that vouches only from above the cursor is not
/// asked for it.
#[test]
fn a_legacy_or_short_holder_is_not_asked_for_that_cursor() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    f.peers.insert(f.sid.clone(), [keys(2).1, keys(4).1].into_iter().collect());
    f.asks.note_legacy(&keys(2).1);
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    assert_eq!(device, keys(4).1, "an old app was asked");
    let rows = desc_rows(&f, 250, 5);
    let landed = land!(f, &device, page(rows, true, None, Some(f.base + 2_500), nonce));
    assert_eq!(the_page(&landed).unwrap().end, PeekEnd::More);
    let end = start!(f, 2, PeekDir::Older, Some(cursor_of(&f, 240)), now + Duration::from_secs(2));
    assert_eq!(told(&end), PeekEnd::NotKept, "a short holder was asked below where it vouches");
}

/// (F13) A device that never echoed a nonce this session, with an ask of ours for the
/// channel still open, may be a 0.14 app whose nonce-less page would answer that ask.
#[test]
fn an_014_device_with_an_open_catch_up_is_not_peeked() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    f.peers.insert(f.sid.clone(), [keys(2).1].into_iter().collect());
    let shape = crate::node::channel_asks::Shape::Asc { after: None, from_row: None, walk: false };
    f.asks.record(&f.sid, &f.cid, &keys(2).1, crate::node::channel_asks::Slot::Aside, shape, None, now).unwrap();
    assert_eq!(told(&start!(f, 1, PeekDir::Older, None, now)), PeekEnd::Nobody, "a device with an open ask was peeked");
    f.asks.peeks.note_named(&keys(2).1);
    asked(&start!(f, 2, PeekDir::Older, None, now + Duration::from_secs(2)));
}

/// (F13) A peek page that echoed our nonce names its device through the page path,
/// so a later ask of ours left open no longer keeps that device out.
#[test]
fn a_device_whose_peek_page_echoed_the_nonce_is_peeked_despite_an_open_ask() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    f.peers.insert(f.sid.clone(), [keys(2).1].into_iter().collect());
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    assert!(the_page(&land!(f, &device, page(desc_rows(&f, 0, 2), true, Some(true), None, nonce))).is_some(), "the peek page did not land");
    let shape = crate::node::channel_asks::Shape::Asc { after: None, from_row: None, walk: false };
    f.asks.record(&f.sid, &f.cid, &keys(2).1, crate::node::channel_asks::Slot::Aside, shape, None, now).unwrap();
    asked(&start!(f, 2, PeekDir::Older, Some(cursor_of(&f, 0)), now + Duration::from_secs(4)));
}

/// (F13) A peek of a device just noted as an old app hands on at once.
#[test]
fn a_peek_hands_on_when_its_device_is_noted_legacy() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (device, _, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    f.asks.note_legacy(&device);
    let outs = sweep(&mut f, now + Duration::from_millis(200));
    assert!(matches!(outs.as_slice(), [Out::Ask { device: d, .. }] if *d != device), "the peek waited for silence on an old app");
}

/// The short and named maps are capped: full = cleared, never grown.
#[test]
fn short_and_named_are_capped() {
    let _g = resolver::test_lock();
    let mut f = fx();
    for i in 0..2_000 {
        f.asks.peeks.note_named(&format!("device-{i}"));
    }
    assert!(f.asks.peeks.named_len() <= 1_024, "named grew past its cap: {}", f.asks.peeks.named_len());
    let now = Instant::now();
    for i in 0..300u32 {
        let (device, nonce, _) = asked(&start!(f, i, PeekDir::Older, Some(cursor_of(&f, 9_000 - i as usize)), now + Duration::from_secs(u64::from(i) * 4)));
        let _ = land!(f, &device, page(Vec::new(), true, None, Some(f.base + 1), nonce));
        f.asks.peeks.close(&f.sid, "unrelated");
        assert!(f.asks.peeks.short_len() <= 256, "short grew past its cap");
        if i % 3 == 2 {
            f.asks.peeks.close(&f.sid, &f.cid);
        }
    }
}

/// A window change forgets every peek and every short holder: a late page drops.
#[test]
fn history_window_changed_drops_every_peek_and_short() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    f.asks.peeks.clear_all();
    assert!(!f.asks.peeks.is_open(&f.sid, &f.cid));
    let landed = land!(f, &device, page(desc_rows(&f, 0, 5), true, Some(true), None, nonce));
    assert!(the_page(&landed).is_none(), "a page of a forgotten peek reached Dart");
    let swarm = include_str!("swarm.rs");
    let arm = &swarm[swarm.find("NodeCommand::HistoryWindowChanged => {").unwrap()..];
    assert!(arm[..400].contains("channel_asks.peeks.clear_all()"), "the window change keeps the node's peeks");
}

/// PEEK_MIN_GAP between two commands of one channel and its bucket (20 a minute,
/// burst 5): over it, one Busy with its wait, nothing sent.
#[test]
fn peek_commands_of_one_channel_are_rate_limited() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let t0 = Instant::now();
    asked(&start!(f, 1, PeekDir::Older, None, t0));
    match told(&start!(f, 2, PeekDir::Older, None, t0 + Duration::from_millis(300))) {
        PeekEnd::Busy { retry_ms } => assert!((600..=700).contains(&retry_ms), "the gap's wait: {retry_ms}"),
        e => panic!("a second command within the gap was not refused: {e:?}"),
    }
    // Burst 5 plus one token every 3 s: at one a second the eighth waits ~2 s.
    for i in 1..7u64 {
        asked(&start!(f, 10 + i as u32, PeekDir::Older, Some(cursor_of(&f, 200 - i as usize)), t0 + Duration::from_millis(1_000 * i)));
    }
    let over = start!(f, 20, PeekDir::Older, Some(cursor_of(&f, 100)), t0 + Duration::from_millis(7_000));
    assert!(matches!(told(&over), PeekEnd::Busy { retry_ms } if (1_900..=2_100).contains(&retry_ms)), "the bucket let an eighth command through");
}

/// All channels share one bucket: 60 a minute, burst 10.
#[test]
fn peek_commands_in_all_are_rate_limited() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let t0 = Instant::now();
    let mut sent = 0;
    for i in 0..12u32 {
        let cid = add_channel(&mut f, &format!("r{i}"));
        f.cid = cid.clone();
        let out = start!(f, i, PeekDir::Older, None, t0 + Duration::from_millis(u64::from(i)));
        if let Out::Ask { .. } = out {
            sent += 1;
            f.asks.peeks.close(&f.sid, &cid);
        } else {
            assert!(matches!(told(&out), PeekEnd::Busy { .. }));
        }
    }
    assert_eq!(sent, 10, "the burst in all channels let {sent} through");
}

/// Hand-ons inside one command never end it Busy.
#[test]
fn the_rate_limit_counts_commands_not_hand_ons() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let t0 = Instant::now();
    asked(&start!(f, 1, PeekDir::Older, None, t0));
    for i in 1..4u32 {
        let outs = sweep(&mut f, t0 + history_peek::PEEK_SILENCE * i);
        assert!(matches!(outs.as_slice(), [Out::Ask { .. }]), "hand-on {i} did not go out");
    }
}

// ── eligibility ─────────────────────────────────────────────────────────────────

/// A peek needs a window whose mark binds: no window, no mark, an open hole, a floor or
/// a retention arm at or above the mark each say no.
#[test]
fn peek_needs_a_binding_window_mark() {
    let _g = resolver::test_lock();
    let f = fx();
    let now = crate::node::types::now_ms();
    assert!(f.s.peek_floor(&f.sid, &f.cid, now).is_some_and(|p| p.bound == PeekBound::None && p.lower == i64::MIN));
    assert!(f.s.peek_floor(&f.sid, "young", now).is_none(), "a channel without a mark peeks");
    let windowed = || {
        let s = open();
        s.set_history_window(Some(30), now).unwrap();
        mark_channel(&s, &f.sid, &f.cid, f.mark);
        s
    };
    let hole = windowed();
    hole.open_top_holes(&f.sid, std::slice::from_ref(&f.cid), f.mark + 5, f.mark + 5).unwrap();
    assert!(hole.channel_hole(&f.sid, &f.cid).is_some());
    assert!(hole.peek_floor(&f.sid, &f.cid, now).is_none(), "a channel with an open hole peeks");
    let floored = windowed();
    floored.conn_for_test().execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.mark]).unwrap();
    assert!(floored.peek_floor(&f.sid, &f.cid, now).is_none(), "a floor at the mark peeks");
    let retained = open();
    retained.set_history_window(Some(30), now).unwrap();
    mark_channel(&retained, &f.sid, &f.cid, now - 40 * 86_400_000);
    retained.set_server_retention(&f.sid, Some((0, 7))).unwrap();
    assert!(retained.peek_floor(&f.sid, &f.cid, now).is_none(), "a retention arm above the mark peeks");
    let unwindowed = open();
    mark_channel(&unwindowed, &f.sid, &f.cid, f.mark);
    assert!(unwindowed.peek_floor(&f.sid, &f.cid, now).is_none(), "a device keeping everything peeks");
}

/// The lower bound is the floor's next millisecond or the retention arm, named.
#[test]
fn peek_lower_bound_is_the_floor_or_the_retention_arm() {
    let _g = resolver::test_lock();
    let f = fx();
    let now = crate::node::types::now_ms();
    f.s.conn_for_test().execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + 500]).unwrap();
    let p = f.s.peek_floor(&f.sid, &f.cid, now).unwrap();
    assert_eq!((p.lower, p.bound), (f.base + 501, PeekBound::Cleared));
    let r = open();
    r.set_history_window(Some(365), now).unwrap();
    mark_channel(&r, &f.sid, &f.cid, now);
    r.set_server_retention(&f.sid, Some((0, 30))).unwrap();
    let arm = crate::storage::messages::retention_arm(now, 30);
    let p = r.peek_floor(&f.sid, &f.cid, now).unwrap();
    assert_eq!((p.lower, p.bound, p.since), (arm, PeekBound::Retention, arm - 1));
}

/// (F6) Dart's cursor above the oldest row we hold is clamped to it, never refused.
#[test]
fn a_cursor_inside_a_crowded_millisecond_is_clamped_not_refused() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let x = (f.mark + 1, held_mid(0));
    let (_, _, msg) = asked(&start!(f, 1, PeekDir::Older, Some((f.mark + 1, "zzzz".into())), Instant::now()));
    let HavenMessage::ChannelSyncRequest { until, until_mid, .. } = msg else { unreachable!() };
    assert_eq!((until, until_mid), (Some(x.0), Some(x.1)), "the ask went above what we hold");
}

/// A row below the window refused by a peek writes nothing: no mark moves
/// (channel_floor_refuses would raise it), and a cleared row is refused.
#[test]
fn peek_refuses_writes_nothing() {
    let _g = resolver::test_lock();
    let f = fx();
    let now = crate::node::types::now_ms();
    let before = db_fingerprint(&f.s);
    assert!(!f.s.peek_refuses(&f.sid, &f.cid, now - 300 * 86_400_000, &mid(1), now));
    assert_eq!(db_fingerprint(&f.s), before, "a peek's check wrote to the store");
    f.s.conn_for_test().execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + 500]).unwrap();
    assert!(f.s.peek_refuses(&f.sid, &f.cid, f.base + 500, &mid(50), now), "a floored row passed");
    assert!(!f.s.peek_refuses(&f.sid, &f.cid, f.base + 501, &mid(51), now));
}

/// (F11) Both asks are shapes an All device already sends.
#[test]
fn peek_requests_shape_like_an_all_devices_asks() {
    let c = (1_000, "abc".to_string());
    let HavenMessage::ChannelSyncRequest { since_timestamp, until, until_mid, newest_first, limit, from_row, gap, changes, after_mid, ask, .. } =
        history_peek::older_request("s", "c", &c, -1, 9)
    else {
        unreachable!()
    };
    assert_eq!((since_timestamp, until, until_mid.as_deref(), newest_first, limit, from_row, after_mid, ask), (-1, Some(1_000), Some("abc"), true, Some(100), None, None, Some(9)));
    assert!(gap.is_none() && changes.is_none());
    // The lower end is the retention arm or nothing, whatever this device cleared.
    let _g = resolver::test_lock();
    let f = fx();
    let now = crate::node::types::now_ms();
    assert_eq!(f.s.peek_floor(&f.sid, &f.cid, now).map(|p| p.since), Some(-1));
    f.s.conn_for_test().execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + 500]).unwrap();
    let p = f.s.peek_floor(&f.sid, &f.cid, now).unwrap();
    assert_eq!((p.bound, p.since), (PeekBound::Cleared, -1), "a cleared channel's ask names its floor");
    let HavenMessage::ChannelSyncRequest { since_timestamp, until, newest_first, limit, from_row, after_mid, sender_timestamps, gap, changes, .. } =
        history_peek::newer_request("s", "c", &c, 9)
    else {
        unreachable!()
    };
    assert_eq!((since_timestamp, until, newest_first, limit, from_row, after_mid.as_deref()), (1_000, None, false, None, None, Some("abc")));
    assert!(sender_timestamps.is_empty() && gap.is_none() && changes.is_none());
    let me = include_str!("history_peek.rs");
    let body = &me[me.find("pub(crate) fn newer_request(").unwrap()..];
    assert!(!body[..body.find("\n}\n").unwrap()].contains("channel_next_page_request("), "the Newer ask names our oldest row as its from_row");
}

// ── landing ─────────────────────────────────────────────────────────────────────

fn file_item(f: &Fx, i: usize, committed: bool) -> SyncMessageItem {
    let k = keys(2).0;
    let ts = f.base + i as i64 * 10;
    let m = mid(i);
    let bytes = b"peeked file bytes";
    let sha = crate::node::file_commit::sha256_hex(bytes);
    let fid = if committed {
        crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
            author: &k.peer_id(), mid: &m, size: bytes.len() as u64, sha256: &sha, name: "notes.txt", ext: "txt", vthumb: None,
        })
    } else {
        format!("legacy{i:024x}")
    };
    let mut item = signed_with(&k, &f.sid, &f.cid, &m, ts, "a file", None, Some(&fid));
    item.file_meta = Some(
        serde_json::from_value(serde_json::json!({
            "fid": fid, "name": "notes.txt", "ext": "txt", "mime": "text/plain", "size": bytes.len(), "img": false, "mid": m, "ts": ts, "sender": k.peer_id(), "sha256": sha,
        }))
        .unwrap(),
    );
    item
}

fn card(thumb: Option<String>) -> LinkPreviewRef {
    LinkPreviewRef {
        url: "https://example.com/".into(),
        title: "A page".into(),
        description: String::new(),
        domain: "example.com".into(),
        site_name: String::new(),
        thumb_webp_b64: thumb,
        thumb_w: Some(8),
        thumb_h: Some(8),
        rich: None,
    }
}

fn reaction(k: &NativeKeypair, kind: &str, m: &str, e: &str, ts: i64) -> SyncReactionItem {
    let (sig, pk) = crate::node::crypto_handler::sign_message(k, &pk_of(k), &format!("{kind}:{m}:{e}:{ts}"));
    SyncReactionItem { e: e.into(), p: k.peer_id(), ts, sig, pk, dev: None }
}

/// The Older peek, asked and answered by `items`: its one event.
fn older_fn(f: &mut Fx, items: Vec<SyncMessageItem>, has_more: Option<bool>, held_from: Option<i64>) -> PeekPage {
    let (device, nonce, _) = asked(&start_fn(f, 1, PeekDir::Older, None, Instant::now()));
    the_page(&land_fn(f, &device, page(items, true, has_more, held_from, nonce))).expect("the peek's event")
}

const EMOJI: [&str; 5] = ["\u{1f600}", "\u{1f601}", "\u{1f602}", "\u{1f603}", "\u{1f604}"];

/// Rows land in memory only: the whole store is unchanged, reactions, cards and files
/// included, both directions.
#[test]
fn a_peek_landing_changes_no_row_in_the_store() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let before = db_fingerprint(&f.s);
    let mut items = desc_rows(&f, 100, 97);
    let m = items[0].mid.clone().unwrap();
    items[0].reactions.push(reaction(&keys(4).0, "reaction", &m, EMOJI[0], f.base + 2_000));
    items[0].unreacts.push(reaction(&keys(5).0, "unreaction", &m, EMOJI[0], f.base + 2_000));
    items.insert(0, signed_with(&keys(2).0, &f.sid, &f.cid, &mid(199), f.base + 1_990, "a card", Some(&card(None)), None));
    items.push(file_item(&f, 99, true));
    items.push(file_item(&f, 98, false));
    let shown = older!(f, items, Some(true), None);
    assert_eq!(shown.rows.len(), 100);
    assert!(shown.rows.iter().any(|r| !r.reactions.is_empty()) && shown.rows.iter().any(|r| r.link_preview.is_some()));
    assert_eq!(db_fingerprint(&f.s), before, "an Older peek wrote to the store");
    let (device, nonce, _) = asked(&start!(f, 2, PeekDir::Newer, Some(cursor_of(&f, 10)), Instant::now() + Duration::from_secs(2)));
    let newer = the_page(&land!(f, &device, page(asc_rows(&f, 11, 50), false, Some(true), None, nonce))).unwrap();
    assert_eq!(newer.rows.len(), 50);
    assert_eq!(db_fingerprint(&f.s), before, "a Newer peek wrote to the store");
}

/// A page reaching outside its ask lands nothing and the peek hands on.
#[test]
fn a_peek_page_outside_its_ask_is_dropped() {
    let _g = resolver::test_lock();
    type Build = Box<dyn Fn(&Fx) -> (Vec<SyncMessageItem>, bool)>;
    let cases: Vec<(&str, PeekDir, Build)> = vec![
        ("a row at the cursor", PeekDir::Older, Box::new(|f: &Fx| (vec![signed(&keys(2).0, &f.sid, &f.cid, &held_mid(0), f.mark + 1, "x")], true))),
        ("a row above the cursor", PeekDir::Older, Box::new(|f: &Fx| (vec![signed(&keys(2).0, &f.sid, &f.cid, &mid(1), f.mark + 50, "x")], true))),
        (
            "a row without an id",
            PeekDir::Older,
            Box::new(|f: &Fx| {
                let mut r = desc_rows(f, 0, 2);
                r[1].mid = None;
                (r, true)
            }),
        ),
        ("more rows than asked", PeekDir::Older, Box::new(|f: &Fx| (desc_rows(f, 0, 101), true))),
        ("no newest-first echo", PeekDir::Older, Box::new(|f: &Fx| (desc_rows(f, 0, 5), false))),
        ("a row at the cursor going down", PeekDir::Newer, Box::new(|f: &Fx| (asc_rows(f, 10, 3), false))),
        ("newest first going down", PeekDir::Newer, Box::new(|f: &Fx| (asc_rows(f, 11, 3), true))),
        ("more than a page going down", PeekDir::Newer, Box::new(|f: &Fx| (asc_rows(f, 11, 201), false))),
    ];
    for (what, dir, build) in cases {
        let mut f = fx();
        let from = (dir == PeekDir::Newer).then(|| cursor_of(&f, 10));
        let (device, nonce, _) = asked(&start!(f, 1, dir, from, Instant::now()));
        let (items, nf) = build(&f);
        let landed = land!(f, &device, page(items, nf, Some(true), None, nonce));
        assert!(the_page(&landed).is_none(), "{what}: the page reached Dart");
        let outs = sweep(&mut f, Instant::now() + Duration::from_millis(10));
        assert!(matches!(outs.as_slice(), [Out::Ask { device: d, .. }] if *d != device), "{what}: the peek did not hand on");
    }
    // The lower bound the ask named (the retention arm): a page reaching below it drops
    // whole. (Below a clear's floor it is judged instead: the ask never names the floor.)
    let mut f = fx();
    let now = crate::node::types::now_ms();
    f.s.set_server_retention(&f.sid, Some((0, 30))).unwrap();
    let arm = crate::storage::messages::retention_arm(now, 30);
    let (device, nonce, msg) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    let HavenMessage::ChannelSyncRequest { since_timestamp, .. } = msg else { unreachable!() };
    assert_eq!(since_timestamp, arm - 1);
    let items = vec![signed(&keys(2).0, &f.sid, &f.cid, &mid(1), arm + 5, "kept"), signed(&keys(2).0, &f.sid, &f.cid, &mid(0), arm - 5, "gone")];
    let landed = land!(f, &device, page(items, true, Some(true), None, nonce));
    assert!(the_page(&landed).is_none(), "a page reaching below the retention arm reached Dart");
}

/// A page from a device that may not serve the channel drops before the peek set is
/// read: it cannot make us hand on.
#[test]
fn a_peek_page_from_a_revoked_or_bare_master_device_is_dropped() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let now = Instant::now();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
    resolver::mark_revoked(std::slice::from_ref(&device));
    let landed = land!(f, &device, page(desc_rows(&f, 0, 5), true, None, None, nonce));
    resolver::unmark_revoked(std::slice::from_ref(&device));
    assert!(landed.is_none(), "a revoked device's page landed");
    assert!(f.asks.peeks.take(&f.sid, &f.cid, &device, nonce, now).is_some(), "a revoked device's page spent the peek");
}

/// A channel we can no longer read when the page lands: dropped.
#[test]
fn a_peek_page_of_a_channel_we_may_no_longer_read_is_dropped() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    f.state.members.remove(&us());
    let landed = land!(f, &device, page(desc_rows(&f, 0, 5), true, None, None, nonce));
    assert!(the_page(&landed).is_none(), "a page reached Dart for a channel we left");
}

/// (255) The page's change budget runs before any check: the first three reactions of
/// one reactor spelling stand in for the rest, so the newest two never show.
#[test]
fn the_peek_caps_the_page_before_any_check() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 1);
    let m = items[0].mid.clone().unwrap();
    for (i, e) in EMOJI.iter().enumerate() {
        items[0].reactions.push(reaction(&keys(4).0, "reaction", &m, e, f.base + 100 + i as i64));
    }
    let shown = older!(f, items, None, None);
    let got: Vec<&str> = shown.rows[0].reactions.iter().map(|r| r.emoji.as_str()).collect();
    assert_eq!(got, EMOJI[..3].to_vec(), "the fold judged reactions the page budget drops");
    let me = include_str!("history_peek.rs");
    let land = &me[me.find("\npub(crate) fn land(").unwrap()..];
    let land = &land[..land.find("\n}\n").unwrap()];
    let cap = land.find("cap_page_changes(").unwrap();
    for later in ["served_end(", "judge("] {
        assert!(land.find(later).is_some_and(|at| at > cap), "{later} runs before the page's budget");
    }
}

/// (255) A page past the verify budget ends at the last row kept whole: the dropped
/// row is neither shown nor skipped, and the next peek continues from the last row kept.
#[test]
fn a_peek_page_past_the_verify_budget_continues_from_the_last_row_kept() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 3);
    for item in items.iter_mut() {
        for r in 0..sync_handler::ITEM_REACTIONS_MAX {
            let p = format!("reactor-{}", r / 3);
            item.reactions.push(SyncReactionItem { e: EMOJI[r % 3].into(), p, ts: f.base, sig: None, pk: None, dev: None });
        }
    }
    let shown = older!(f, items, None, None);
    let ids: Vec<&str> = shown.rows.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(ids, vec![mid(1).as_str(), mid(2).as_str()], "the row past the budget was shown or a kept row was lost");
    assert_eq!(shown.end, PeekEnd::More, "a cut page ended the peek");
    assert_eq!(shown.next, Some(cursor_of(&f, 1)), "the next peek skips the row the cut dropped");
}

/// (F7) Each row shows at most PEEK_REACTIONS_PER_ROW pairs; verifying stops there.
#[test]
fn a_peek_item_padded_with_reactions_costs_bounded_verifies() {
    let _g = resolver::test_lock();
    let f = fx();
    let mut item = desc_rows(&f, 0, 1).remove(0);
    let m = item.mid.clone().unwrap();
    for i in 0..100u8 {
        let k = NativeKeypair::from_secret_bytes(&[i.wrapping_add(100); 32]);
        item.reactions.push(reaction(&k, "reaction", &m, EMOJI[0], f.base + i64::from(i)));
    }
    let shown = history_peek::fold_reactions(&m, &item, crate::storage::messages::StampLimit::stored_now());
    assert_eq!(shown.len(), history_peek::PEEK_REACTIONS_PER_ROW);
}

/// Unsigned, forged, edited-without-its-edit-signature and mis-attributed items drop.
#[test]
fn peek_drops_unsigned_forged_and_bad_id_items() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 5);
    items[4].sig = None;
    items[3].t = "words the author never signed".into();
    items[2].edited_at = Some(f.base + 900);
    items[1].s = keys(4).1;
    let shown = older!(f, items, None, None);
    let ids: Vec<&str> = shown.rows.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(ids, vec![mid(4).as_str()], "a row failing its signature was shown");
}

/// Rows a clear took and cleared ids never reach the event; the band neither.
#[test]
fn peek_drops_rows_a_clear_took() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let cleared = crate::storage::messages::cleared_id_hash_for_test(&mid(3));
    f.s.conn_for_test().execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base - 1_000]).unwrap();
    f.s.conn_for_test()
        .execute("INSERT INTO channel_cleared_ids (server_id, channel_id, mid_hash, ts) VALUES (?1, ?2, ?3, ?4)", rusqlite::params![f.sid, f.cid, cleared, f.base + 30])
        .unwrap();
    let shown = older!(f, desc_rows(&f, 0, 5), None, None);
    assert!(shown.rows.iter().all(|r| r.message_id != mid(3)), "a cleared id came back");
    assert_eq!(shown.rows.len(), 4);
}

/// A row we store is left out: the saved row wins.
#[test]
fn peek_skips_rows_we_hold() {
    let _g = resolver::test_lock();
    let mut f = fx();
    // We hold mid(2) above the window; the page carries a copy of it dated below
    // the oldest row we hold, which only the id check catches.
    plant(&f.s, &f.sid, &f.cid, f.mark + 2, &mid(2));
    let shown = older!(f, desc_rows(&f, 0, 3), None, None);
    assert!(shown.rows.iter().all(|r| r.message_id != mid(2)), "a row we hold was shown from memory");
    assert_eq!(shown.rows.len(), 2);
}

/// A page naming one id twice shows it once.
#[test]
fn a_page_repeating_a_row_shows_it_once() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 3);
    let twin = items[1].clone();
    items.insert(2, twin);
    let shown = older!(f, items, None, None);
    let ids: Vec<&str> = shown.rows.iter().map(|r| r.message_id.as_str()).collect();
    assert_eq!(ids, vec![mid(0).as_str(), mid(1).as_str(), mid(2).as_str()], "a repeated row was shown twice");
}

/// A deleted post is not shown, proven or not.
#[test]
fn peek_drops_deleted_rows() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 3);
    items[1].hidden_at = Some(f.base + 500);
    let shown = older!(f, items, None, None);
    assert_eq!(shown.rows.len(), 2, "a deleted row was shown");
}

/// The reaction fold keeps exactly what the store keeps for the same item.
#[test]
fn peek_reactions_follow_the_store_rules() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut item = desc_rows(&f, 0, 1).remove(0);
    let m = item.mid.clone().unwrap();
    let (a, b, c) = (keys(4).0, keys(5).0, keys(6).0);
    let t = f.base + 100;
    item.reactions = vec![
        reaction(&a, "reaction", &m, EMOJI[0], t + 1),
        reaction(&a, "reaction", &m, EMOJI[1], t + 2),
        reaction(&a, "reaction", &m, EMOJI[2], t + 3),
        reaction(&a, "reaction", &m, EMOJI[3], t + 4),
        reaction(&b, "reaction", &m, EMOJI[0], t + 5),
        reaction(&b, "reaction", &m, "not an emoji at all", t + 6),
        reaction(&c, "reaction", &m, EMOJI[0], t + 7),
        reaction(&c, "reaction", &m, EMOJI[1], i64::MAX / 2),
        reaction(&c, "reaction", &m, EMOJI[4], t + 8),
    ];
    item.reactions[8].sig = Some("forged".into());
    item.unreacts = vec![reaction(&b, "unreaction", &m, EMOJI[0], t + 9)];
    // A removal that fails its signature takes nothing away (c's EMOJI[0] stays).
    let mut forged_removal = reaction(&c, "unreaction", &m, EMOJI[0], t + 10);
    forged_removal.sig = Some("forged".into());
    item.unreacts.push(forged_removal);
    // A reactor who was no member then is dropped by the post gate.
    let stranger = NativeKeypair::from_secret_bytes(&[0x99u8; 32]);
    item.reactions.push(reaction(&stranger, "reaction", &m, EMOJI[0], t + 8));
    let shown = older!(f, vec![item.clone()], None, None);
    let mut got: Vec<(String, String, i64)> = shown.rows[0].reactions.iter().map(|r| (r.emoji.clone(), r.reactor.clone(), r.added_at)).collect();
    got.sort();
    let oracle = open();
    plant(&oracle, &f.sid, &f.cid, item.ts, &m);
    let mut filtered = vec![item];
    sync_handler::cap_page_changes(&mut filtered, true);
    crate::node::crypto_handler::backfill_filter(Some(&f.state), &f.cid, &mut filtered);
    let limit = crate::storage::messages::StampLimit::stored_now;
    for r in &filtered[0].unreacts {
        if crate::node::message_ops::sync_unreaction_accepted(&m, r) {
            let _ = oracle.remove_reaction(&m, &r.e, &resolver::resolve(&r.p), r.ts, r.sig.as_deref(), r.pk.as_deref(), None, limit());
        }
    }
    for r in &filtered[0].reactions {
        if crate::node::message_ops::sync_reaction_accepted(&m, r) {
            let _ = oracle.add_reaction(&m, &r.e, &resolver::resolve(&r.p), r.ts, r.sig.as_deref(), r.pk.as_deref(), limit());
        }
    }
    let mut want: Vec<(String, String, i64)> = oracle
        .conn_for_test()
        .prepare("SELECT emoji, peer_id, added_at FROM message_reactions WHERE message_id = ?1")
        .unwrap()
        .query_map([&m], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?)))
        .unwrap()
        .map(Result::unwrap)
        .collect();
    want.sort();
    assert_eq!(got, want, "the peek's reactions differ from what the store keeps");
    assert_eq!(got.len(), 4, "the case covers too little: {got:?}");
}

/// The fold itself keeps at most three reactions per reactor, the newest, even when
/// no page cap ran before it (the page cap is a second layer).
#[test]
fn the_reaction_fold_alone_caps_each_reactor() {
    let _g = resolver::test_lock();
    let f = fx();
    let mut item = desc_rows(&f, 0, 1).remove(0);
    let m = item.mid.clone().unwrap();
    let a = keys(4).0;
    let t = f.base + 100;
    item.reactions = (0..5).map(|i| reaction(&a, "reaction", &m, EMOJI[i], t + i as i64)).collect();
    let got = history_peek::fold_reactions(&m, &item, crate::storage::messages::StampLimit::stored_now());
    let stamps: Vec<i64> = got.iter().map(|r| r.added_at).collect();
    assert_eq!(stamps, vec![t + 2, t + 3, t + 4], "one reactor kept more than three, or not the newest");
}

/// A card is shown only inside the item's signature: a swapped card drops the row.
#[test]
fn peek_card_rides_only_inside_the_items_signature() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = vec![signed_with(&keys(2).0, &f.sid, &f.cid, &mid(1), f.base + 10, "see this", Some(&card(None)), None)];
    let mut swapped = card(None);
    swapped.url = "https://phish.example/".into();
    items[0].lp = Some(Box::new(swapped));
    let shown = older!(f, items, None, None);
    assert!(shown.rows.is_empty(), "a row with a swapped card was shown");
}

/// (F1) A card over its bounds: the row shows, without the card.
#[test]
fn peek_drops_a_card_over_its_bounds() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut big = card(None);
    big.title = "t".repeat(10_000);
    let items = vec![signed_with(&keys(2).0, &f.sid, &f.cid, &mid(1), f.base + 10, "see this", Some(&big), None)];
    let shown = older!(f, items, None, None);
    assert_eq!(shown.rows.len(), 1);
    assert!(shown.rows[0].link_preview.is_none(), "a card over its bounds reached Dart");
}

/// (F2) Only the PEEK_THUMBS_PER_EVENT rows nearest the cursor keep a thumb.
#[test]
fn a_peek_event_re_encodes_at_most_its_thumb_budget() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let thumb = base64::engine::general_purpose::STANDARD.encode(b"a thumb the conversion judges later");
    let items: Vec<SyncMessageItem> = (0..100)
        .rev()
        .map(|i| signed_with(&keys(2).0, &f.sid, &f.cid, &mid(i), f.base + i as i64 * 10, "a card", Some(&card(Some(thumb.clone()))), None))
        .collect();
    let shown = older!(f, items, Some(true), None);
    let with: Vec<usize> = shown.rows.iter().enumerate().filter(|(_, r)| r.link_preview.as_ref().is_some_and(|l| l.thumb_webp_b64.is_some())).map(|(i, _)| i).collect();
    assert_eq!(with, (76..100).collect::<Vec<_>>(), "the thumbs kept are not the 24 nearest the cursor");
}

/// (F9) A named file card only when its committed id certifies it; else a stub.
#[test]
fn peek_file_card_only_when_its_id_certifies_it() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut bad = file_item(&f, 2, true);
    bad.file_meta.as_mut().unwrap().name = "other.exe".into();
    let items = vec![file_item(&f, 3, true), bad, file_item(&f, 1, false)];
    let shown = older!(f, items, None, None);
    let files: Vec<Option<PeekFile>> = shown.rows.iter().map(|r| r.file.clone()).collect();
    assert_eq!(files.len(), 3);
    assert!(matches!(&files[2], Some(PeekFile::Named { name, size, .. }) if name == "notes.txt" && *size == 17), "{:?}", files[2]);
    assert_eq!(files[1], Some(PeekFile::Stub), "a card its id does not certify was named");
    assert_eq!(files[0], Some(PeekFile::Stub), "a legacy file id got a named card");
}

/// (F10) What reaches Dart names no file id, content hash or path.
#[test]
fn peek_file_ffi_names_no_id_hash_or_path() {
    let api = include_str!("../api/network.rs");
    for ty in ["pub struct PeekFileFfi {", "pub struct PeekRowFfi {"] {
        let body = &api[api.find(ty).unwrap()..];
        let body = &body[..body.find("\n}\n").unwrap()];
        for banned in ["file_id", "fid", "sha", "hash", "path", "signature", "public_key", "hidden"] {
            assert!(!body.contains(banned), "{ty} names {banned}");
        }
    }
}

/// The event's rows are cut at its byte budget at the end far from the cursor; the
/// next peek asks the cut rows again.
#[test]
fn the_peek_event_is_cut_at_its_byte_budget_next_to_the_cursor() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let text = "w".repeat(60 * 1024);
    let items: Vec<SyncMessageItem> = (0..100).rev().map(|i| signed(&keys(2).0, &f.sid, &f.cid, &mid(i), f.base + i as i64 * 10, &text)).collect();
    let shown = older!(f, items, Some(true), None);
    let n = shown.rows.len();
    assert!(n < 100 && n > 50, "{n} rows of 60 KiB in one event");
    assert_eq!(shown.rows.last().unwrap().message_id, mid(99), "the rows next to the cursor were cut");
    assert_eq!(shown.next, Some(cursor_of(&f, 100 - n)), "the next peek skips the cut rows");
    assert_eq!(shown.end, PeekEnd::More);
    let (device, nonce, _) = asked(&start!(f, 2, PeekDir::Newer, Some(cursor_of(&f, 0)), Instant::now() + Duration::from_secs(2)));
    let items: Vec<SyncMessageItem> = (1..101).map(|i| signed(&keys(2).0, &f.sid, &f.cid, &mid(i), f.base + i as i64 * 10, &text)).collect();
    let newer = the_page(&land!(f, &device, page(items, false, Some(false), None, nonce))).unwrap();
    assert_eq!(newer.rows.first().unwrap().message_id, mid(1), "the rows next to N were cut");
    assert_eq!(newer.next, Some(cursor_of(&f, newer.rows.len())));
    assert_eq!(newer.end, PeekEnd::More);
}

/// Rows our gates drop still move the cursor, so a page of forgeries is never asked again.
#[test]
fn peek_next_cursor_is_the_oldest_or_newest_served_row() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let mut items = desc_rows(&f, 0, 100);
    for item in &mut items[50..] {
        item.sig = Some("forged".into());
    }
    let shown = older!(f, items, Some(true), None);
    assert_eq!(shown.rows.len(), 50);
    assert_eq!(shown.next, Some(cursor_of(&f, 0)), "the next cursor stopped at the last row we kept");
    let (device, nonce, _) = asked(&start!(f, 2, PeekDir::Newer, Some(cursor_of(&f, 0)), Instant::now() + Duration::from_secs(2)));
    let mut items = asc_rows(&f, 1, 200);
    for item in &mut items[100..] {
        item.sig = Some("forged".into());
    }
    let newer = the_page(&land!(f, &device, page(items, false, Some(true), None, nonce))).unwrap();
    assert_eq!(newer.next, Some(cursor_of(&f, 200)), "the next Newer cursor stopped at the last row we kept");
}

/// (F8) A page saying more though not full: rows shown, the next peek goes elsewhere.
#[test]
fn a_short_page_saying_more_moves_the_next_peek_to_another_holder() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    let shown = the_page(&land!(f, &device, page(desc_rows(&f, 90, 10), true, Some(true), None, nonce))).unwrap();
    assert_eq!((shown.rows.len(), shown.end), (10, PeekEnd::More));
    let (next, _, _) = asked(&start!(f, 2, PeekDir::Older, shown.next, Instant::now() + Duration::from_secs(2)));
    assert_ne!(next, device, "the holder of a short page was asked first again");
}

/// A Newer page whose holder vouches only from above N shows nothing and hands on.
#[test]
fn a_newer_page_with_held_from_above_the_cursor_shows_nothing_and_hands_on() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Newer, Some(cursor_of(&f, 10)), Instant::now()));
    let landed = land!(f, &device, page(asc_rows(&f, 50, 5), false, Some(true), Some(f.base + 500), nonce));
    assert!(the_page(&landed).is_none(), "rows not contiguous with N reached Dart");
    let outs = sweep(&mut f, Instant::now() + Duration::from_millis(10));
    assert!(matches!(outs.as_slice(), [Out::Ask { device: d, .. }] if *d != device));
}

/// Rows reaching what we keep are skipped and the gap is joined.
#[test]
fn a_newer_page_reaching_the_saved_rows_says_joined() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Newer, Some(cursor_of(&f, 19_990)), Instant::now()));
    let mut items = asc_rows(&f, 19_991, 5);
    items.push(signed(&keys(1).0, &f.sid, &f.cid, &held_mid(0), f.mark + 1, "held"));
    items.push(signed(&keys(2).0, &f.sid, &f.cid, &mid(30_000), f.mark + 2, "above what we keep"));
    let newer = the_page(&land!(f, &device, page(items, false, Some(true), None, nonce))).unwrap();
    assert_eq!(newer.end, PeekEnd::Joined);
    assert_eq!(newer.rows.len(), 5, "rows at or above what we keep were shown");
}

/// A Newer peek from at or above our oldest row sends nothing.
#[test]
fn a_newer_peek_at_or_above_the_oldest_held_row_ends_joined() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let x = (f.mark + 1, held_mid(0));
    assert_eq!(told(&start!(f, 1, PeekDir::Newer, Some(x), Instant::now())), PeekEnd::Joined);
}

/// A peek's start page claims nothing, closes nothing, stamps nothing.
#[test]
fn a_peek_start_page_claims_nothing() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let before = db_fingerprint(&f.s);
    let shown = older!(f, Vec::new(), None, None);
    assert_eq!(shown.end, PeekEnd::Start);
    assert_eq!(db_fingerprint(&f.s), before, "a peek's start wrote to the store");
    assert!(f.asks.claim_of(&f.sid, &f.cid).is_none(), "a peek's start made a claim");
}

/// Echoes on a peek page move no compare, settle or check.
#[test]
fn a_peek_page_with_echoes_moves_no_settle_or_check() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let before = db_fingerprint(&f.s);
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    let mut p = page(desc_rows(&f, 0, 5), true, None, None, nonce);
    p.changes_seen = Some(Box::new(serde_json::from_value(serde_json::json!({ "days": [] })).unwrap()));
    p.gap_seen = Some(Box::new(serde_json::from_value(serde_json::json!({ "days": [] })).unwrap()));
    assert!(the_page(&land!(f, &device, p)).is_some());
    assert_eq!(db_fingerprint(&f.s), before);
    let src = include_str!("history_peek.rs");
    let product = &src[..src.find("#[cfg(test)]\nmod tests").unwrap_or(src.len())];
    for banned in ["hear_compares", "continuation_ask", "note_channel_check", "compare.settle"] {
        assert!(!product.contains(banned), "the peek reaches {banned}");
    }
}

/// A peek sends no completion or progress and moves no fill.
#[test]
fn a_peek_sends_no_completion_or_progress() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let (device, nonce, _) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    let landed = land!(f, &device, page(desc_rows(&f, 0, 5), true, Some(true), None, nonce)).unwrap();
    assert!(landed.progress.is_none() && !landed.completed && landed.next.is_none() && landed.new_count == 0);
    assert!(landed.events.iter().all(|e| matches!(e, NetworkEvent::ChannelOlderPage(_))));
}

/// Every command ends with exactly one event: refused, joined, nobody, or its page.
#[test]
fn every_peek_command_ends_with_exactly_one_event() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let t0 = Instant::now();
    let state = f.state.clone();
    let master = us();
    let peers = f.peers.clone();
    let room = Room { ws_room_peers: &peers, local_master: &master, own_device: "d" };
    let c = cmd(&f, 1, PeekDir::Older, None);
    let hidden = history_peek::start(&mut f.asks, &f.s, Some(&state), &room, true, c, t0);
    assert_eq!(told(&hidden), PeekEnd::Unavailable, "an age-gated server peeked");
    let meeting = Command { sid: "conf:abc".into(), ..cmd(&f, 1, PeekDir::Older, None) };
    assert_eq!(told(&history_peek::start(&mut f.asks, &f.s, Some(&state), &room, false, meeting, t0)), PeekEnd::Unavailable);
    f.peers.clear();
    assert_eq!(told(&start!(f, 2, PeekDir::Older, None, t0)), PeekEnd::Nobody);
    assert!(!f.asks.peeks.is_open(&f.sid, &f.cid), "a peek ended Nobody stays open");
}

fn product(src: &str) -> &str {
    &src[..src.find("#[cfg(test)]\nmod tests").unwrap_or(src.len())]
}

#[test]
fn the_peek_landing_reaches_no_store_writer() {
    let body = product(include_str!("history_peek.rs"));
    for banned in [
        "insert_", "upsert_", "add_reaction", "remove_reaction", "raise_", "confirm_", "close_channel", "claim", "begin_transaction",
        "channel_floor_refuses", "keep_refuses", "channel_next_page_request(", "store.set_", "store.update", "store.delete", "store.hide", "store.mark",
    ] {
        let hits: Vec<&str> = body.lines().filter(|l| l.contains(banned) && !l.trim_start().starts_with("//")).collect();
        assert!(hits.is_empty(), "history_peek.rs names {banned}: {hits:?}");
    }
}

#[test]
fn the_peek_landing_calls_every_item_gate() {
    let src = include_str!("history_peek.rs");
    let judge = &src[src.find("\nfn judge(").unwrap()..];
    let judge = &judge[..judge.find("\n}\n").unwrap()];
    for gate in [
        "backfill_filter(", "is_row_message_id(", "verify_sync_item_sig(", "peek_refuses(", "card_within_bounds(",
        "is_committed_id(", "synced_file_meta(", "channel_message_exists(", "fold_reactions(", "safe_file_name(",
    ] {
        assert!(judge.contains(gate), "the peek's judge skips {gate}");
    }
    let fold = &src[src.find("pub(crate) fn fold_reactions(").unwrap()..];
    let fold = &fold[..fold.find("\n}\n").unwrap()];
    for gate in ["sync_reaction_accepted(", "sync_unreaction_accepted(", "valid_reaction_emoji(", "limit.allows("] {
        assert!(fold.contains(gate), "the reaction fold skips {gate}");
    }
}

#[test]
fn the_peek_branch_sits_after_the_page_gates() {
    let src = include_str!("sync_handler.rs");
    let recv = &src[src.find("pub(crate) fn receive_channel_page(").unwrap()..];
    let peek = recv.find("asks.peeks.take(").expect("the peek branch");
    for gate in ["page_sender_allowed(", "channel_known(", "fill_visible("] {
        assert!(recv.find(gate).is_some_and(|at| at < peek), "{gate} runs after the peek branch");
    }
    assert!(recv.find("asks.take(").is_some_and(|at| at > peek), "the fill's asked-set is read before the peek set");
}

/// The responder's channel arm sends one page, never an ask back (C6).
#[test]
fn no_channel_arm_asks_back() {
    let src = include_str!("swarm.rs");
    let start = src.find("HavenMessage::ChannelSyncRequest {").expect("the responder arm");
    let arm = &src[start..];
    // The arm ends where the next message arm begins.
    let arm = &arm[..arm[1..].find("\n        HavenMessage::").map_or(arm.len(), |end| end + 1)];
    assert!(arm.len() > 500, "the responder arm was not found whole");
    assert!(!arm.contains("should_ask_dm_back") && !arm.contains("ask_back"), "the channel responder asks back");
}

/// REV-1: a peek ask of a channel this device cleared below its window carries nothing
/// derived from the clear's floor: the asks of a cleared device are the asks it would
/// send without the clear (§65, R-CH-10: no value on the wire comes from the floor).
#[test]
fn rev_t5_a_cleared_channels_peek_ask_names_no_floor() {
    let _g = resolver::test_lock();
    let since_of = |floor: Option<i64>| {
        let mut f = fx();
        if let Some(ts) = floor {
            f.s.conn_for_test()
                .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + ts])
                .unwrap();
        }
        let (_, _, msg) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
        let HavenMessage::ChannelSyncRequest { since_timestamp, .. } = msg else { unreachable!() };
        since_timestamp
    };
    let plain = since_of(None);
    for floor in [500, 777] {
        assert_eq!(since_of(Some(floor)), plain, "the peek ask named where this device cleared (floor at base + {floor})");
    }
}

/// REV-2: a late copy held below the window mark must not move the peek's ask below
/// the rows between it and the mark that this device lacks.
#[test]
fn rev_t5_a_late_copy_below_the_mark_does_not_skip_the_rows_above_it() {
    let _g = resolver::test_lock();
    let mut f = fx();
    plant(&f.s, &f.sid, &f.cid, f.mark - 100, &held_mid(1));
    let (_, _, msg) = asked(&start!(f, 1, PeekDir::Older, None, Instant::now()));
    let HavenMessage::ChannelSyncRequest { until, .. } = msg else { unreachable!() };
    assert!(until.is_some_and(|u| u >= f.mark), "the ask starts below a late copy at mark - 100 ({until:?} < mark {}): rows between it and the mark are never shown", f.mark);
}

/// F1: the page of a cleared channel's peek brings rows below the floor (the ask named
/// none): none is shown, and the peek ends at the clear.
#[test]
fn a_page_crossing_the_clear_ends_the_peek_with_no_row_at_or_below_it() {
    let _g = resolver::test_lock();
    let mut f = fx();
    f.s.conn_for_test()
        .execute("INSERT INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![f.sid, f.cid, f.base + 500])
        .unwrap();
    let shown = older!(f, desc_rows(&f, 40, 20), Some(true), None);
    assert!(shown.rows.iter().all(|r| r.timestamp > f.base + 500), "a row at or below the clear's floor was shown");
    assert_eq!(shown.rows.len(), 9, "rows above the floor went missing");
    assert_eq!(shown.end, PeekEnd::Bound(PeekBound::Cleared), "the peek went on past the clear");
    assert!(shown.next.is_none());
}

/// F2: rows between a late copy below the mark and the mark are shown, and the copy
/// (held) is not shown a second time.
#[test]
fn rows_above_a_late_copy_below_the_mark_are_shown_and_the_copy_is_not() {
    let _g = resolver::test_lock();
    let mut f = fx();
    let late = mid(30_000);
    plant(&f.s, &f.sid, &f.cid, f.mark - 100, &late);
    let mut items = desc_rows(&f, 19_985, 15);
    items.push(signed(&keys(2).0, &f.sid, &f.cid, &late, f.mark - 100, "late copy"));
    items.sort_by(|a, b| (b.ts, &b.mid).cmp(&(a.ts, &a.mid)));
    let shown = older!(f, items, Some(true), None);
    let ids: Vec<&str> = shown.rows.iter().map(|r| r.message_id.as_str()).collect();
    assert!(ids.contains(&mid(19_995).as_str()), "a row between the late copy and the mark was not shown: {ids:?}");
    assert!(!ids.contains(&late.as_str()), "the held late copy was shown again");
}

/// F5: while a peek waits on a device that never echoed a nonce, a fill or catch-up of
/// the same channel asks another holder (its nonce-less answer could pass for theirs).
#[test]
fn a_fill_skips_a_device_an_unnamed_peek_waits_on() {
    let _g = resolver::test_lock();
    let holders: Vec<crate::node::channel_asks::Holder> = [keys(2).1, keys(4).1]
        .into_iter()
        .map(|d| crate::node::channel_asks::Holder { master: d.clone(), device: d, standing: crate::node::channel_asks::Standing::Established })
        .collect();
    let mut named_picked = false;
    for seed in 0..12u64 {
        let mut f = fx();
        f.asks = ChannelAsks::with_seed(seed);
        let now = Instant::now();
        f.peers.insert(f.sid.clone(), [keys(2).1, keys(4).1].into_iter().collect());
        let (peeked, _, _) = asked(&start!(f, 1, PeekDir::Older, None, now));
        let catch = f.asks.start_catch_up(&f.sid, &f.cid, &holders, now);
        assert!(catch.as_ref().is_some_and(|d| *d != peeked), "a catch-up went to the device an unnamed peek waits on");
        let fill = f.asks.start_fill(&f.sid, &f.cid, crate::node::channel_asks::DescKind::Fill, None, &holders, None, &[], now);
        assert!(fill.as_ref().is_some_and(|d| *d != peeked), "a fill went to the device an unnamed peek waits on");
        // Once it echoed a nonce, it is a holder like any other.
        let mut g = fx();
        g.asks = ChannelAsks::with_seed(seed);
        g.peers.insert(g.sid.clone(), [keys(2).1, keys(4).1].into_iter().collect());
        let (peeked, _, _) = asked(&start!(g, 1, PeekDir::Older, None, now));
        g.asks.peeks.note_named(&peeked);
        named_picked |= g.asks.start_fill(&g.sid, &g.cid, crate::node::channel_asks::DescKind::Fill, None, &holders, None, &[], now).as_deref() == Some(peeked.as_str());
    }
    assert!(named_picked, "a named device stayed out of fills");
}
