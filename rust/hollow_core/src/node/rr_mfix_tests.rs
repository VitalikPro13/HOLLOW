//! Re-review of e15-mfix (embargoed): the reviewer's proof tests, kept as regressions.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::{ChannelAsks, Slot};
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::node::dm_change_asks::DM_PAGES_PER_WINDOW;
use crate::node::types::{DmSyncItem, HavenMessage, MessageEnvelope};
use crate::storage::MessageStore;

const SID: &str = "rrsrv";
const CID: &str = "rrsrv-general";
const MIN: i64 = 60 * 1000;
const DAY: i64 = 24 * 60 * MIN;

fn author() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x5au8; 32])
}

fn me() -> String {
    NativeKeypair::from_secret_bytes(&[0x11u8; 32]).peer_id()
}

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
    let kp = author();
    let order_us = ts * 1000;
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(order_us), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{CID}"), &kp.peer_id(), ts, &extras, mid);
    let n = store
        .insert_channel_message(SID, CID, &kp.peer_id(), mid, false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("plant post");
    assert_eq!(n, 1, "precondition: {mid} stored");
}

fn carried(rx: &mut tokio::sync::mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>) -> Vec<HavenMessage> {
    let mut out = Vec::new();
    while let Ok(cmd) = rx.try_recv() {
        if let crate::node::ws_client::WsCommand::Carry { json, .. } = cmd
            && let Ok(MessageEnvelope::Carried { msg, .. }) = serde_json::from_str::<MessageEnvelope>(&json)
        {
            out.push(*msg);
        }
    }
    out
}

/// AR-39 across the deferral: a clear that lands while a catch-up waits for its change
/// digest must not send a digest (or name kept rows): `change_spec` judged the clear only
/// when the ask was recorded, the blocking job builds the digest after it.
#[tokio::test]
async fn rr_a_clear_while_the_digest_waits_sends_no_digest() {
    use crate::node::sync_handler::{change_digests_step, send_catch_up, DigestsDone, Via};
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("d.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let s = MessageStore::open(&path, &pass).unwrap();
    let t = now();
    post(&s, t - 40 * DAY, &format!("{:032x}", 0xaa01_u64));
    post(&s, t - 60 * MIN, &format!("{:032x}", 0xaa02_u64));
    s.note_retention_seen(SID, t).unwrap();
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0, "precondition: first sight keeps every row");
    s.ready_change_keys_for_test();
    assert!(s.window_binds(SID, CID) && s.channel_floor(SID, CID).is_none(), "precondition: retention binds, no clear yet");
    let mut asks = ChannelAsks::with_seed(7);
    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(send_catch_up(&mut asks, &s, &ws_tx, &mut Via::Carry, SID, CID, "holder", Slot::Aside));
    assert_eq!(asks.compare.deferred_len_for_test(), 1, "precondition: the ask waits for its digest");
    // The user clears the channel (another connection, the FFI) before the job runs.
    s.clear_history_in(Some(SID), &[], t).unwrap();
    assert!(s.channel_floor(SID, CID).is_some(), "precondition: cleared");
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<DigestsDone>();
    let mut budget = crate::node::frame_budget::FrameBudget::default();
    let mut sent = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while sent.is_empty() && Instant::now() < deadline {
        change_digests_step(&mut asks, &mut done_rx, &done_tx, &ws_tx, &mut budget, "me-dev", &path, &pass, &|_, _| true);
        sent.extend(carried(&mut ws_rx));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(HavenMessage::ChannelSyncRequest { changes, .. }) = sent.first() else { panic!("the deferred ask never went") };
    assert!(
        changes.is_none(),
        "a cleared device sent a change digest built after its clear (rows_from {:?}, days {})",
        changes.as_ref().and_then(|c| c.rows_from),
        changes.as_ref().map_or(0, |c| c.days.len())
    );
}

/// A responder vouches for its rows from `k` only while it holds them: its window's prune
/// takes every row older than the bound itself, so a bound less the grace never vouches.
#[test]
fn rr_a_window_responder_never_vouches_for_rows_its_prune_took() {
    use crate::storage::messages::{window_bound, KEEP_GRACE_MS};
    let t = now();
    let s = open();
    let w = window_bound(t, 30);
    let x = w - KEEP_GRACE_MS / 2;
    post(&s, x, &format!("{:032x}", 0xbb01_u64));
    post(&s, t - 60 * MIN, &format!("{:032x}", 0xbb02_u64));
    s.set_history_window(Some(30), t).unwrap();
    assert!(s.prune_below_window_at(t, t).unwrap().messages >= 1, "precondition: the prune took the row at {x}");
    assert!(s.channel_oldest_row(SID, CID, i64::MIN).is_some_and(|(ts, _)| ts > x), "precondition: the row is gone");
    assert!(
        !s.keeps_all_but_retention_from(SID, CID, x, t),
        "a responder vouched for every row from {x} though its own window pruned the row there"
    );
}

// ── HOL-SEC-259 ───────────────────────────────────────────────────────────────

fn bob() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x22u8; 32])
}

fn dm_item(ts: i64, mid: &str) -> DmSyncItem {
    use crate::storage::messages::RowV4;
    let kp = bob();
    let on_b = open();
    let text = format!("words {mid}");
    let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), ..Default::default() };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "dm", &me(), &kp.peer_id(), ts, &extras, &text);
    assert!(on_b.insert(&me(), &text, true, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(ts * 1000), None, RowV4::NONE).unwrap() > 0);
    let rows = on_b.get_dm_messages_for_sibling(&me(), 0, 50).unwrap();
    crate::node::sync_handler::dm_sync_items(&on_b, &rows, &kp.peer_id()).items.into_iter().next().expect("served")
}

struct DmRig {
    _dir: crate::test_tmp::TestDir,
    path: String,
    pass: String,
    event_tx: tokio::sync::mpsc::Sender<crate::node::types::NetworkEvent>,
    _event_rx: tokio::sync::mpsc::Receiver<crate::node::types::NetworkEvent>,
    ws_tx: tokio::sync::mpsc::UnboundedSender<crate::node::ws_client::WsCommand>,
    _ws_rx: tokio::sync::mpsc::UnboundedReceiver<crate::node::ws_client::WsCommand>,
    sent: HashMap<String, Instant>,
}

fn dm_rig() -> DmRig {
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("a.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    drop(MessageStore::open(&path, &pass).unwrap());
    crate::node::resolver::update("bob-dev", &bob().peer_id());
    crate::node::resolver::update("bob-dev2", &bob().peer_id());
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(4096);
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    DmRig { _dir: dir, path, pass, event_tx, _event_rx, ws_tx, _ws_rx, sent: HashMap::new() }
}

impl DmRig {
    async fn page(&mut self, from: &str, items: Vec<DmSyncItem>, has_more: Option<bool>) {
        crate::node::dm_sync::receive_friend_batch(&self.event_tx, &self.ws_tx, &mut self.sent, &self.path, &self.pass, from, &me(), items, has_more, (None, None), None, Default::default()).await;
    }

    fn holds(&self, mid: &str) -> bool {
        MessageStore::open(&self.path, &self.pass).unwrap().dm_message_exists(mid)
    }

    fn ask(&self, device: &str) {
        let store = MessageStore::open(&self.path, &self.pass).unwrap();
        let mut book = crate::node::dm_change_asks::BookAt(&self.path);
        let _ = crate::node::dm_sync::dm_sync_request(&store, &mut book, device, &bob().peer_id(), false, Instant::now());
    }
}

fn dm_lock() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    crate::node::blocklist::clear_for_test();
    g
}

/// HOL-SEC-259 claims an honest page is never refused: a friend serving a long backlog
/// answers each next page we ask for at once, so a chain longer than the per-minute
/// window must still land whole.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn rr_an_honest_long_dm_chain_is_never_cut() {
    let _g = dm_lock();
    let mut rig = dm_rig();
    rig.ask("bob-dev");
    let t = now() - 100 * MIN;
    let pages = DM_PAGES_PER_WINDOW as i64 + 4;
    for i in 0..pages {
        let (m1, m2) = (format!("{:032x}", 0x7710_0000_u64 + 2 * i as u64), format!("{:032x}", 0x7710_0001_u64 + 2 * i as u64));
        rig.page("bob-dev", vec![dm_item(t + i * 2000, &m1), dm_item(t + i * 2000 + 1000, &m2)], Some(true)).await;
        assert!(rig.holds(&m1) && rig.holds(&m2), "page {} of {pages} of a chain we asked for, page by page, was refused", i + 1);
    }
}

/// HOL-SEC-259's bound is per device: one friend identity with two devices, each driving
/// a has_more chain (each page makes us ask the next), lands twice the window. Fixed: our
/// next-page asks are paced per identity, so the identity lands one window of next pages
/// plus what each device's own ask credited (the honest chain above lands that much from
/// ONE device, so the bound cannot be the bare window).
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn rr_one_friend_identity_lands_at_most_one_window_over_its_devices() {
    let _g = dm_lock();
    let mut rig = dm_rig();
    rig.ask("bob-dev");
    rig.ask("bob-dev2");
    let t = now() - 100 * MIN;
    let mut landed = 0usize;
    for i in 0..(DM_PAGES_PER_WINDOW as u64) {
        for (d, dev) in ["bob-dev", "bob-dev2"].iter().enumerate() {
            let base = 0x8810_0000_u64 + (d as u64) * 0x1000 + 2 * i;
            let ts = t + (i as i64) * 4000 + (d as i64) * 2000;
            let (m1, m2) = (format!("{base:032x}"), format!("{:032x}", base + 1));
            rig.page(dev, vec![dm_item(ts, &m1), dm_item(ts + 1000, &m2)], Some(true)).await;
            landed += usize::from(rig.holds(&m1));
        }
    }
    let bound = DM_PAGES_PER_WINDOW + 2 * crate::node::dm_change_asks::DM_PAGES_PER_ASK as usize;
    assert!(landed <= bound, "one friend identity landed {landed} pages in a minute over two devices (window {DM_PAGES_PER_WINDOW}, bound {bound})");
}
