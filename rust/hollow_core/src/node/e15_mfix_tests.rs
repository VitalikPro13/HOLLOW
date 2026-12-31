//! Fix round of the merged-epic review (e15-mfix, embargoed): retention-kept rows heal,
//! channel change digests off the event loop, the DM per-device compare budget, the
//! clock guard's peer clock, and HOL-SEC-259 (unasked DM pages).

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::{ChannelAsks, Shape, Slot};
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::node::dm_change_asks::{DmChangeAsks, DM_DEVICE_COMPARE_BUDGET, DM_PAGES_PER_WINDOW, DM_PAGE_WINDOW, DM_SIBLING_COMPARE_MAX};
use crate::node::sync_handler::{answer_request, channel_sync_request, ingest_synced_channel_item_judged};
use crate::node::types::{DmSyncItem, HavenMessage, MessageEnvelope, SyncMessageItem};
use crate::storage::messages::StampLimit;
use crate::storage::MessageStore;

const SID: &str = "mfsrv";
const CID: &str = "mfsrv-general";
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

fn post_in(store: &MessageStore, cid: &str, ts: i64, mid: &str) {
    let kp = author();
    let order_us = ts * 1000;
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(order_us), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{cid}"), &kp.peer_id(), ts, &extras, mid);
    let n = store
        .insert_channel_message(SID, cid, &kp.peer_id(), mid, false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("plant post");
    assert_eq!(n, 1, "precondition: {mid} stored");
}

fn post(store: &MessageStore, ts: i64, mid: &str) {
    post_in(store, CID, ts, mid);
}

fn delete(store: &MessageStore, mid: &str, at: i64) {
    let kp = author();
    let row = crate::node::message_ops::RowExtras::load_channel(store, mid);
    let text = row.text.clone().unwrap_or_default();
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch-delete", &format!("{SID}:{CID}"), &kp.peer_id(), at, &row.as_signed(mid), &text);
    assert!(store.hide_channel_message(mid, at, sig.as_deref(), pk.as_deref(), StampLimit::stored_now()).expect("hide"), "precondition: the deletion landed");
}

fn plant_floor(store: &MessageStore, floor_ts: i64) {
    store
        .conn_for_test()
        .execute("INSERT OR REPLACE INTO channel_floors (server_id, channel_id, floor_ts) VALUES (?1, ?2, ?3)", rusqlite::params![SID, CID, floor_ts])
        .unwrap();
}

/// A member keeping retention (30 days) that holds a pre-0.15 row it keeps by first
/// sight (`kept`, 40 days old) and a recent one.
fn kept_member(t: i64) -> MessageStore {
    let m = open();
    post(&m, t - 40 * DAY, "mf-kept");
    post(&m, t - 60 * MIN, "mf-new");
    keep_retention(&m, t);
    m
}

fn keep_retention(s: &MessageStore, t: i64) {
    s.note_retention_seen(SID, t).unwrap();
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0, "precondition: first sight keeps every row held");
}

fn holder_with_deletion(t: i64) -> MessageStore {
    let h = open();
    post(&h, t - 40 * DAY, "mf-kept");
    post(&h, t - 60 * MIN, "mf-new");
    h
}

fn ask_of(asker: &MessageStore) -> HavenMessage {
    let mut asks = ChannelAsks::default();
    let mut req = channel_sync_request(asker, SID, CID, true);
    if let HavenMessage::ChannelSyncRequest { from_row, gap, changes, ask, .. } = &mut req {
        crate::node::sync_handler::attach_changes(&mut asks, asker, SID, CID, "holder", *from_row, gap.as_ref(), changes, false, Instant::now());
        *ask = Some(7);
    }
    req
}

fn answer(holder: &MessageStore, asker: &MessageStore) -> MessageEnvelope {
    answer_request(holder, &ask_of(asker))
}

fn served(env: &MessageEnvelope) -> (Vec<String>, bool) {
    let MessageEnvelope::ChannelSyncBatch { messages, changes_seen, .. } = env else { panic!("a batch") };
    (messages.iter().filter_map(|m| m.mid.clone()).collect(), changes_seen.is_some())
}

fn land_all(m: &MessageStore, env: MessageEnvelope) {
    let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!("a batch") };
    for i in &messages {
        let _ = ingest_synced_channel_item_judged(m, SID, CID, i, &me(), &mut HashMap::new());
    }
}

// ── 1. Retention-kept rows heal ────────────────────────────────────────────────

/// (a) The keep bounds open only for a row THIS channel holds: one of the same id held in
/// another channel never lets a band row through.
#[test]
fn a_row_held_in_another_channel_never_opens_the_keep_bounds() {
    let t = now();
    let s = open();
    post_in(&s, "mfsrv-other", t - 40 * DAY, "mf-elsewhere");
    keep_retention(&s, t);
    assert!(s.channel_floor_refuses(SID, CID, t - 40 * DAY, Some("mf-elsewhere")), "a row held in another channel opened this one's retention band");
    assert!(!s.channel_floor_refuses(SID, "mfsrv-other", t - 40 * DAY, Some("mf-elsewhere")), "precondition: its own channel takes its changes");
}

/// (a) The clear's floor still refuses a held row: only the keep bounds open for it.
#[test]
fn a_cleared_row_stays_refused_though_held() {
    let t = now();
    let m = kept_member(t);
    plant_floor(&m, t - 30 * DAY);
    assert!(m.channel_floor_refuses(SID, CID, t - 40 * DAY, Some("mf-kept")), "a held row below the clear's floor took a change");
}

/// (b) The asker's change digest names the kept rows it covers below its `from_row`.
#[test]
fn a_kept_members_change_digest_covers_its_kept_rows() {
    let t = now();
    let m = kept_member(t);
    m.ready_change_keys_for_test();
    let HavenMessage::ChannelSyncRequest { from_row, changes, .. } = ask_of(&m) else { unreachable!() };
    assert!(from_row.is_some_and(|r| r > t - 40 * DAY), "precondition: the ask vouches from above the kept row ({from_row:?})");
    assert_eq!(changes.and_then(|c| c.rows_from), Some(t - 40 * DAY), "the change digest left the kept row out");
}

/// (b, AR-39) A cleared device's digest never names kept rows: where it holds rows below
/// its `from_row` would tell where its clear lies.
#[test]
fn a_cleared_device_names_no_kept_rows() {
    let t = now();
    let m = kept_member(t);
    plant_floor(&m, t - 50 * DAY);
    m.ready_change_keys_for_test();
    assert!(m.window_binds(SID, CID), "precondition: the keep arm binds above the clear");
    let HavenMessage::ChannelSyncRequest { changes, .. } = ask_of(&m) else { unreachable!() };
    let changes = changes.expect("precondition: a digest rides (the keep binds above the clear)");
    assert_eq!(changes.rows_from, None, "a cleared device named its kept rows");
}

/// (b) A responder lacking part of the kept stretch (here a clear above the kept row)
/// compares none of it: its echo would tell what it holds there.
#[test]
fn a_cleared_responder_never_compares_kept_rows() {
    let t = now();
    let m = kept_member(t);
    let h = holder_with_deletion(t);
    delete(&h, "mf-kept", t - 2 * DAY);
    plant_floor(&h, t - 35 * DAY);
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    let (mids, compared) = served(&answer(&h, &m));
    assert!(!compared && !mids.contains(&"mf-kept".to_string()), "a cleared responder compared the kept stretch (compared {compared}, served {mids:?})");
}

/// (b) A responder only its server's retention bounds (it keeps the same first-sight
/// rows) heals a missed deletion of a kept row.
#[test]
fn a_retention_only_responder_heals_a_kept_rows_deletion() {
    let t = now();
    let m = kept_member(t);
    let h = holder_with_deletion(t);
    keep_retention(&h, t);
    delete(&h, "mf-kept", t - 2 * DAY);
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    land_all(&m, answer(&h, &m));
    assert!(m.get_channel_message_hidden_at("mf-kept").is_some(), "a retention-bound responder healed nothing of the kept row");
}

/// (b) On landing, a kept-rows compare keeps only rows we hold below `from_row`, and the
/// page fits its ask down to the kept bound, never below it.
#[test]
fn a_kept_rows_page_lands_only_rows_held_below_from_row() {
    let t = now();
    let m = kept_member(t);
    let item = |ts: i64, mid: &str| -> SyncMessageItem { serde_json::from_value(serde_json::json!({ "s": author().peer_id(), "t": mid, "ts": ts, "mid": mid })).unwrap() };
    let from_row = t - 60 * MIN;
    let shape = Shape::Asc { after: None, from_row: Some(from_row), walk: false };
    let mut items = vec![item(t - 40 * DAY, "mf-kept"), item(t - 39 * DAY, "mf-unheld"), item(t - 50 * MIN, "mf-tail")];
    crate::node::sync_handler::drop_unheld_kept(&m, SID, CID, &shape, Some(t - 40 * DAY), &mut items);
    let kept: Vec<&str> = items.iter().filter_map(|i| i.mid.as_deref()).collect();
    assert_eq!(kept, vec!["mf-kept", "mf-tail"], "an unheld row below from_row stayed on the page");
    assert!(crate::node::sync_handler::page_fits_ask(&shape, &items, Some(t - 40 * DAY)), "a held kept row did not fit its compare");
    assert!(!crate::node::sync_handler::page_fits_ask(&shape, &items, None), "precondition: without the kept bound it reaches below the ask");
    let below = vec![item(t - 41 * DAY, "mf-below")];
    assert!(!crate::node::sync_handler::page_fits_ask(&shape, &below, Some(t - 40 * DAY)), "a row below the kept bound fit");
}

// ── 2. Channel change digests off the event loop ───────────────────────────────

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

/// Every catch-up with a change compare is recorded at once but goes only once its
/// digest is built on a blocking thread, batch after batch, each with its check.
#[tokio::test]
async fn deferred_change_asks_all_go_out_with_their_digests() {
    use crate::node::sync_handler::{change_digests_step, send_catch_up, DigestsDone, Via};
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("d.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let s = MessageStore::open(&path, &pass).unwrap();
    let t = now();
    let n = crate::node::channel_asks::DIGESTS_PER_JOB + 4;
    let cids: Vec<String> = (0..n).map(|i| format!("mfsrv-c{i}")).collect();
    for (i, cid) in cids.iter().enumerate() {
        post_in(&s, cid, t - 60 * MIN, &format!("{:032x}", 0xdf00_0000_u64 + i as u64));
    }
    s.ready_change_keys_for_test();
    let mut asks = ChannelAsks::with_seed(59);
    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
    for cid in &cids {
        assert!(send_catch_up(&mut asks, &s, &ws_tx, &mut Via::Carry, SID, cid, "holder", Slot::Aside), "precondition: {cid} is caught up");
    }
    assert!(carried(&mut ws_rx).is_empty(), "an ask with a change compare went out before its digest was built");
    assert_eq!(asks.compare.deferred_len_for_test(), n);
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<DigestsDone>();
    let mut budget = crate::node::frame_budget::FrameBudget::default();
    let mut sent = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while sent.len() < n && Instant::now() < deadline {
        change_digests_step(&mut asks, &mut done_rx, &done_tx, &ws_tx, &mut budget, "me-dev", &path, &pass, &|_, _| true);
        sent.extend(carried(&mut ws_rx));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert_eq!(sent.len(), n, "{} of {n} deferred asks went out", sent.len());
    for msg in &sent {
        let HavenMessage::ChannelSyncRequest { changes, ask, .. } = msg else { panic!("a channel ask") };
        assert!(changes.is_some() && ask.is_some(), "an ask went without its digest or nonce");
    }
}

/// Source guard (review 2, re-review leftover): no channel change digest, change compare,
/// gap digest, watermark read or page build runs on the event loop: the asker's on its
/// blocking job, the responder's page off the loop.
#[test]
fn channel_change_digests_never_run_on_the_event_loop() {
    fn body<'a>(src: &'a str, opener: &str) -> &'a str {
        let at = src.find(opener).unwrap_or_else(|| panic!("{opener} not found"));
        let rest = &src[at..];
        &rest[..rest.find("\n}\n").expect("the body's end")]
    }
    let sync = include_str!("sync_handler.rs");
    let swarm = include_str!("swarm.rs");
    for scan in [
        "change_digest_of(", "channel_change_ask(", "channel_change_digest(", "attach_changes(", "build_channel_sync_batch(",
        "channel_sync_request(", "channel_gap_anchor(", "get_per_sender_timestamps(", "channel_ask_since(", "build_deferred",
    ] {
        assert!(!swarm.contains(scan), "swarm.rs runs {scan} on the event loop");
        for f in ["pub(crate) fn send_catch_up(", "fn continuation_ask(", "pub(crate) fn finish_change_digests(", "pub(crate) fn change_wanted("] {
            assert!(!body(sync, f).contains(scan), "{f} runs {scan} on the event loop");
        }
    }
    let step = body(sync, "pub(crate) fn change_digests_step(");
    assert!(step.find("spawn_blocking(").is_some_and(|b| step.find("build_deferred_with(").is_some_and(|d| d > b)), "the ask is built outside the blocking job");
    let once = body(sync, "fn build_deferred_once(");
    assert!(once.contains("channel_sync_request(") && once.contains("change_digest_of("), "precondition: the job builds the watermarks, gap and change digests");
    let off = body(sync, "pub(crate) async fn build_channel_sync_batch_off_loop(");
    assert!(off.find("spawn_blocking(").is_some_and(|b| off.find("build_channel_sync_batch(").is_some_and(|d| d > b)), "the responder's page is built on the loop");
    let attach = sync.find("pub(crate) fn attach_changes(").expect("the test helper");
    assert!(sync[attach.saturating_sub(200)..attach].contains("#[cfg(test)]"), "the inline digest helper is reachable outside tests");
    assert!(swarm.contains("build_channel_sync_batch_off_loop("), "precondition: the responder arm answers off the loop");
    assert!(swarm.contains("sync_handler::change_digests_step("), "precondition: the loop drives the deferred digests");
}

/// Diagnostic (review 2): what one channel's catch-up and one responder answer cost the
/// event loop at the scan cap, now that the digests and the page build run on blocking
/// threads. Run by hand (`--ignored --nocapture`).
#[tokio::test]
#[ignore = "diagnostic timing, run by hand"]
async fn mfix_diag_loop_cost_of_a_change_ask_at_the_scan_cap() {
    use crate::node::sync_handler::{send_catch_up, PageShape, Via};
    let tmp = crate::test_tmp::tempdir().unwrap();
    let path = tmp.path().join("cost.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    MessageStore::migrate_auto_vacuum_once(&path, &pass).unwrap();
    let s = MessageStore::open(&path, &pass).unwrap();
    let t = now();
    let n = crate::storage::messages::CHANGE_SCAN_MAX + 500;
    {
        let c = s.conn_for_test();
        c.execute_batch("BEGIN").unwrap();
        for i in 0..n {
            let ts = t - 20 * DAY + (i as i64) * 60_000;
            let mid = format!("{:032x}", 0xc0_0000_u64 + i as u64);
            c.execute(
                "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, message_id) VALUES (?1, ?2, 'p', 'x', 0, ?3, ?4)",
                rusqlite::params![SID, CID, ts, mid],
            )
            .unwrap();
            c.execute("INSERT INTO message_reactions (message_id, emoji, peer_id, added_at) VALUES (?1, '👍', 'r', ?2)", rusqlite::params![mid, ts + 1]).unwrap();
        }
        c.execute_batch("COMMIT").unwrap();
    }
    s.ready_change_keys_for_test();
    let mut asks = ChannelAsks::default();
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    let started = Instant::now();
    let _ = channel_sync_request(&s, SID, CID, true);
    let request_part = started.elapsed();
    let started = Instant::now();
    let _ = crate::node::sync_handler::change_wanted(&mut asks, &s, SID, CID);
    let spec_part = started.elapsed();
    let started = Instant::now();
    send_catch_up(&mut asks, &s, &ws_tx, &mut Via::Carry, SID, CID, "holder", Slot::Aside);
    let asker_loop = started.elapsed();
    let blocking = Instant::now();
    let _ = crate::node::sync_handler::change_digest_of(&s, SID, CID, None);
    let asker_blocking = blocking.elapsed();
    let job = Instant::now();
    let deferred = crate::node::channel_asks::DeferredAsk {
        nonce: 1, device: "holder".into(), sid: SID.into(), cid: CID.into(), from_row: None, cont: None, changes: true, paced: false, lost: None
    };
    let built_ask = crate::node::sync_handler::build_deferred_with(&s, &deferred, || {});
    let job_part = job.elapsed();
    let ask = ask_of(&s);
    let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, partial_ok, until, changes, ask: nonce, .. } = ask else { unreachable!() };
    let shape = PageShape { changes: changes.map(|c| *c), ask: nonce, ..PageShape::default() };
    let started = Instant::now();
    let fut = crate::node::sync_handler::build_channel_sync_batch_off_loop(&path, &pass, SID.into(), CID.into(), since_timestamp, sender_timestamps, gap, partial_ok, until, shape, false, false);
    let handed = started.elapsed();
    let built = fut.await;
    let responder_total = started.elapsed();
    let line = format!(
        "MFIX-DIAG rows={n} BEFORE on loop (watermarks + gap digest {request_part:?} + change spec {spec_part:?}, then the change digest {asker_blocking:?}); AFTER on loop {asker_loop:?}, on its blocking job {job_part:?} (built {}); responder on loop {handed:?} + await, page on a blocking thread {responder_total:?} (built {})\n",
        built_ask.is_some(),
        built.is_some()
    );
    let _ = std::io::Write::write_all(&mut std::io::stderr(), line.as_bytes());
}

// ── 3. DM compare budget per asking device ─────────────────────────────────────

/// A sibling naming many conversations a minute gets at most the per-device total
/// compared, and another device keeps its own budget.
#[test]
fn a_dm_compare_flood_from_one_device_gets_at_most_the_device_budget() {
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    let mut allowed = 0;
    for round in 0..3 {
        for c in 0..DM_SIBLING_COMPARE_MAX {
            if book.allow("sib-dev", &format!("convo-{c}"), t0 + Duration::from_millis(round)) {
                allowed += 1;
            }
        }
    }
    assert_eq!(allowed, DM_DEVICE_COMPARE_BUDGET, "one device compared {allowed} conversations in a minute");
    assert!(book.allow("other-dev", "convo-0", t0), "another device lost its budget to the flood");
    assert!(book.allow("sib-dev", "convo-0", t0 + Duration::from_secs(61)), "the window never lets the device back");
}

// ── 5. The clock guard's peer clock ────────────────────────────────────────────

/// One member's post dated far ahead never becomes the peer clock: the guard still holds
/// a device whose own clock runs ahead.
#[test]
fn a_future_dated_post_never_disarms_the_clock_guard() {
    let t = now();
    let s = open();
    let ahead = t + 365 * DAY;
    post(&s, ahead, "mf-future");
    assert!(crate::storage::messages::peer_now() < ahead, "a future-dated post set the peer clock to {}", crate::storage::messages::peer_now());
    assert!(!crate::storage::messages::clock_trusted(t + 30 * DAY, crate::storage::messages::peer_now()), "a clock 30 days ahead was trusted");
}

// ── 6. HOL-SEC-259: unasked DM pages ───────────────────────────────────────────

fn bob() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x22u8; 32])
}

/// Bob's DM `mid` to us, as Bob's copy serves it.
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
    let (event_tx, _event_rx) = tokio::sync::mpsc::channel(256);
    let (ws_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    DmRig { _dir: dir, path, pass, event_tx, _event_rx, ws_tx, _ws_rx, sent: HashMap::new() }
}

impl DmRig {
    async fn page(&mut self, items: Vec<DmSyncItem>, has_more: Option<bool>) {
        crate::node::dm_sync::receive_friend_batch(&self.event_tx, &self.ws_tx, &mut self.sent, &self.path, &self.pass, "bob-dev", &me(), items, has_more, (None, None), None, Default::default()).await;
    }

    fn holds(&self, mid: &str) -> bool {
        MessageStore::open(&self.path, &self.pass).unwrap().dm_message_exists(mid)
    }
}

fn dm_lock() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    crate::node::blocklist::clear_for_test();
    g
}

/// HOL-SEC-259: a friend's page we never asked for lands nothing (before any verify).
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn an_unasked_dm_page_lands_nothing() {
    let _g = dm_lock();
    let mut rig = dm_rig();
    rig.page(vec![dm_item(now() - MIN, "mf-unasked")], None).await;
    assert!(!rig.holds("mf-unasked"), "a DM page nobody asked for landed");
}

/// HOL-SEC-259: our ask's answer lands, and so does each next page we ask for while it
/// says more follow (0.14.x answers carry no nonce).
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn an_asked_dm_page_and_its_next_pages_land() {
    let _g = dm_lock();
    let mut rig = dm_rig();
    {
        let store = MessageStore::open(&rig.path, &rig.pass).unwrap();
        let mut book = crate::node::dm_change_asks::BookAt(&rig.path);
        let _ = crate::node::dm_sync::dm_sync_request(&store, &mut book, "bob-dev", &bob().peer_id(), false, Instant::now());
    }
    let t = now() - 10 * MIN;
    for i in 0..8i64 {
        let (m1, m2) = (format!("{:032x}", 0x2590_0000_u64 + 2 * i as u64), format!("{:032x}", 0x2590_0001_u64 + 2 * i as u64));
        rig.page(vec![dm_item(t + i * 2000, &m1), dm_item(t + i * 2000 + 1000, &m2)], Some(true)).await;
        assert!(rig.holds(&m1) && rig.holds(&m2), "page {i} of an asked chain was refused");
    }
}

/// HOL-SEC-259: a device lands at most the pages we credited it with, however often it
/// sends; credit alone decides (the window paces our asks, never their answers).
#[test]
fn a_device_lands_at_most_its_credit() {
    use crate::node::dm_change_asks::{DM_PAGES_PER_ASK, DM_PAGE_CREDITS_MAX};
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    for _ in 0..8 {
        book.grant_pages("bob-dev", DM_PAGES_PER_ASK, t0);
    }
    let landed = (0..4 * DM_PAGE_CREDITS_MAX).filter(|_| book.admit_page("bob-dev", t0)).count();
    assert_eq!(landed, DM_PAGE_CREDITS_MAX as usize, "one device landed {landed} pages on its credit");
    assert!(!book.admit_page("never-asked", t0), "a device never asked was admitted");
    book.grant_pages("bob-dev", 1, t0);
    assert!(book.admit_page("bob-dev", t0), "a fresh credit was refused");
}

// ── Re-review follow-up (e15-mfix round 2) ─────────────────────────────────────

/// A kept member (retention binds, rows below its `from_row`) with change keys ready, at
/// `path`.
fn kept_member_at(path: &str, pass: &str, t: i64) -> MessageStore {
    let s = MessageStore::open(path, pass).unwrap();
    post(&s, t - 40 * DAY, &format!("{:032x}", 0xe201_u64));
    post(&s, t - 60 * MIN, &format!("{:032x}", 0xe202_u64));
    keep_retention(&s, t);
    s.ready_change_keys_for_test();
    assert!(s.window_binds(SID, CID) && s.channel_floor(SID, CID).is_none(), "precondition: retention binds, no clear");
    s
}

/// AR-39 inside the build: a clear landing between the job's two floor reads builds the
/// ask again from the cleared store, so no digest of what it held before goes out.
#[test]
fn a_clear_landing_while_the_ask_builds_builds_it_again() {
    use crate::node::channel_asks::DeferredAsk;
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("b.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let t = now();
    let s = kept_member_at(&path, &pass, t);
    let d = DeferredAsk { nonce: 7, device: "holder".into(), sid: SID.into(), cid: CID.into(), from_row: None, cont: None, changes: true, paced: false, lost: None };
    let before = crate::node::sync_handler::build_deferred_with(&s, &d, || {}).expect("precondition: the ask builds");
    assert!(before.digest.is_some(), "precondition: a kept member compares its changes");
    let mut cleared = false;
    let built = crate::node::sync_handler::build_deferred_with(&s, &d, || {
        if !cleared {
            cleared = true;
            MessageStore::open(&path, &pass).unwrap().clear_history_in(Some(SID), &[], t).unwrap();
        }
    });
    assert!(cleared, "precondition: the clear landed mid-build");
    let built = built.expect("the ask still goes, built after the clear");
    assert!(built.digest.is_none(), "a change digest built before the clear went out after it");
    let HavenMessage::ChannelSyncRequest { from_row, ask, .. } = &built.request else { panic!("a channel ask") };
    assert_eq!((*from_row, *ask), (None, Some(7)), "the ask names where the clear lies, or lost its nonce");
}

/// AR-39 in the build itself: a cleared device holding changed rows past its floor still
/// builds no change digest (the record-time judgment is not trusted).
#[test]
fn a_cleared_device_builds_no_change_digest() {
    let t = now();
    let s = kept_member(t);
    s.clear_history_in(Some(SID), &[], t).unwrap();
    let mid = format!("{:032x}", 0xe203_u64);
    post(&s, t - 5 * MIN, &mid);
    delete(&s, &mid, t - 4 * MIN);
    s.ready_change_keys_for_test();
    assert!(s.channel_floor(SID, CID).is_some() && !s.window_binds(SID, CID), "precondition: cleared, no window above the clear");
    assert!(crate::node::sync_handler::change_digest_of(&s, SID, CID, None).is_none(), "a cleared device built a change digest");
}

/// Leftover 6: the job builds a first ask whole, as the loop used to: watermarks, since
/// and the gap digest of what we hold behind them.
#[test]
fn a_deferred_first_ask_carries_its_gap_digest() {
    use crate::node::channel_asks::DeferredAsk;
    let t = now();
    let s = open();
    for i in 0..3u64 {
        post(&s, t - (10 - i as i64) * MIN, &format!("{:032x}", 0xe210_u64 + i));
    }
    let d = DeferredAsk { nonce: 9, device: "holder".into(), sid: SID.into(), cid: CID.into(), from_row: None, cont: None, changes: false, paced: false, lost: None };
    let built = crate::node::sync_handler::build_deferred_with(&s, &d, || {}).expect("the ask builds");
    let HavenMessage::ChannelSyncRequest { gap, sender_timestamps, ask, .. } = built.request else { panic!("a channel ask") };
    let HavenMessage::ChannelSyncRequest { gap: inline_gap, sender_timestamps: inline_marks, .. } = channel_sync_request(&s, SID, CID, true) else { panic!() };
    assert!(inline_gap.is_some(), "precondition: history behind the newest row");
    assert_eq!((gap, sender_timestamps, ask), (inline_gap, inline_marks, Some(9)), "the built ask differs from the one the loop built");
}

/// The ask goes as built: when a clear moved its `from_row` while it waited, its record
/// judges the page against what it sent.
#[tokio::test]
async fn a_deferred_ask_records_the_from_row_it_sent() {
    use crate::node::sync_handler::{change_digests_step, send_catch_up, DigestsDone, Via};
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("r.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let t = now();
    let s = kept_member_at(&path, &pass, t);
    let mut asks = ChannelAsks::with_seed(11);
    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
    assert!(send_catch_up(&mut asks, &s, &ws_tx, &mut Via::Carry, SID, CID, "holder", Slot::Aside));
    s.clear_history_in(Some(SID), &[], t).unwrap();
    let (done_tx, mut done_rx) = tokio::sync::mpsc::unbounded_channel::<DigestsDone>();
    let mut budget = crate::node::frame_budget::FrameBudget::default();
    let mut sent = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(20);
    while sent.is_empty() && Instant::now() < deadline {
        change_digests_step(&mut asks, &mut done_rx, &done_tx, &ws_tx, &mut budget, "me-dev", &path, &pass, &|_, _| true);
        sent.extend(carried(&mut ws_rx));
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let Some(HavenMessage::ChannelSyncRequest { from_row, ask: Some(nonce), .. }) = sent.first() else { panic!("the deferred ask never went") };
    assert_eq!(asks.asked_from_row_for_test(*nonce), Some(*from_row), "the record judges pages by a from_row the ask never sent");
}

/// Review 5: a deferred continuation that builds nothing (no gap left, no change digest)
/// gives up its record and its catch-up's slot, so the channel is asked afresh.
#[test]
fn a_deferred_continuation_that_builds_nothing_gives_up_its_record() {
    use crate::node::channel_asks::{ContParts, DeferredAsk, Holder, Standing};
    use crate::node::types::RowCursor;
    // A change continuation whose key is not computed yet: its digest does not build.
    let s = open();
    let mid = format!("{:032x}", 0xe220_u64);
    post(&s, now() - 2 * MIN, &mid);
    delete(&s, &mid, now() - MIN);
    assert!(!s.change_keys_ready(SID, CID), "precondition: the change keys are not ready");
    let now_i = Instant::now();
    let mut asks = ChannelAsks::with_seed(5);
    let holder = Holder { device: "holder".into(), master: "holder".into(), standing: Standing::Established };
    asks.start_catch_up(SID, CID, std::slice::from_ref(&holder), now_i).expect("precondition: a catch-up starts");
    let nonce = asks.record(SID, CID, "holder", Slot::Catch, Shape::Asc { after: None, from_row: None, walk: false }, None, now_i).expect("recorded");
    assert_eq!(asks.catch_current_for_test(SID, CID), Some(Some(nonce)), "precondition: the continuation is the catch-up's current ask");
    let cursor = RowCursor { ts: 5, mid: String::new() };
    let d = DeferredAsk {
        nonce, device: "holder".into(), sid: SID.into(), cid: CID.into(), from_row: None,
        cont: Some(ContParts { gap_cursor: None, change_cursor: Some(cursor) }), changes: true, paced: false,
        lost: None,
    };
    let built = crate::node::sync_handler::build_deferred_with(&s, &d, || {});
    assert!(built.is_none(), "precondition: nothing is left to continue");
    let (ws_tx, mut ws_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut budget = crate::node::frame_budget::FrameBudget::default();
    crate::node::sync_handler::finish_change_digests(&mut asks, vec![(d, built)], &ws_tx, &mut budget, "me-dev", &|_, _| true);
    assert!(carried(&mut ws_rx).is_empty(), "a continuation with nothing to continue went out");
    assert!(!asks.is_asked(nonce), "an ask never sent kept its record");
    assert_eq!(asks.catch_current_for_test(SID, CID), None, "the catch-up still waits on an ask never sent");
}

/// HOL-SEC-259 (re-review 2, 3): our next-page asks to one friend IDENTITY are paced to
/// the window over all its devices; one past it waits, never dropped, and goes (credited)
/// once the window frees.
#[test]
fn next_page_asks_to_one_identity_are_paced_to_the_window() {
    let _g = dm_lock();
    crate::node::resolver::update("bob-dev", &bob().peer_id());
    crate::node::resolver::update("bob-dev2", &bob().peer_id());
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    let sent = (0..DM_PAGES_PER_WINDOW as i64).filter(|i| book.next_page(if i % 2 == 0 { "bob-dev" } else { "bob-dev2" }, *i, false, t0)).count();
    assert_eq!(sent, DM_PAGES_PER_WINDOW, "precondition: a window of asks goes");
    assert!(!book.next_page("bob-dev2", 100, false, t0), "one identity was asked past its window over two devices");
    assert!(book.next_page("carol-dev", 100, false, t0), "another identity lost its window to bob's");
    assert_eq!(book.held_len_for_test("bob-dev2"), 1, "the ask past the window was dropped");
    assert!(book.due_next_pages(t0).is_empty(), "a held ask went inside the window");
    while book.admit_page("bob-dev2", t0) {}
    let due = book.due_next_pages(t0 + DM_PAGE_WINDOW + Duration::from_secs(1));
    assert_eq!(due.iter().map(|(d, h)| (d.as_str(), h.since)).collect::<Vec<_>>(), vec![("bob-dev2", 100)], "the held ask never went once the window freed");
    let later = t0 + DM_PAGE_WINDOW + Duration::from_secs(1);
    let landed = (0..2).filter(|_| book.admit_page("bob-dev2", later)).count();
    assert_eq!(landed, 1, "the held ask went without its one credit");
}

/// HOL-SEC-259 (re-review 2): an ask back credits a device, so however the device varies
/// its asks it gets at most a few a window; one ask is asked back once (#152).
#[test]
fn an_ask_back_goes_at_most_a_few_times_per_device_a_window() {
    use crate::node::sync_handler::{should_ask_dm_back, DM_ASK_BACKS_PER_GAP};
    let mut asked = HashMap::new();
    assert!(should_ask_dm_back(&mut asked, "bob-dev", 1, false, None), "precondition: the first ask is asked back");
    assert!(!should_ask_dm_back(&mut asked, "bob-dev", 1, false, None), "one ask was asked back twice");
    let backs = 1 + (2..40).filter(|since| should_ask_dm_back(&mut asked, "bob-dev", *since, false, None)).count();
    assert_eq!(backs, DM_ASK_BACKS_PER_GAP, "a device varying its asks bought {backs} asks back in a window");
    assert!(should_ask_dm_back(&mut asked, "carol-dev", 1, false, None), "one device's asks back throttled another's");
}

fn sibling_item(ts: i64, mid: &str) -> DmSyncItem {
    let mut item = dm_item(ts, mid);
    item.mine = false;
    item
}

async fn sibling_page(rig: &mut DmRig, items: Vec<DmSyncItem>) {
    crate::node::dm_sync::receive_sibling_batch(&rig.event_tx, &rig.ws_tx, &mut rig.sent, &rig.path, &rig.pass, "sib-dev", &me(), bob().peer_id(), items, None, (None, None), None, Default::default()).await;
}

/// Lead leftover 7: a sibling's DM page we never asked for lands nothing; one answering
/// our backfill ask lands.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn an_unasked_sibling_dm_page_lands_nothing() {
    let _g = dm_lock();
    let mut rig = dm_rig();
    crate::node::resolver::seed_self(&me(), &["sib-dev".to_string()]);
    let t = now() - 10 * MIN;
    sibling_page(&mut rig, vec![sibling_item(t, "mf-sib-unasked")]).await;
    assert!(!rig.holds("mf-sib-unasked"), "a sibling DM page nobody asked for landed");
    {
        let store = MessageStore::open(&rig.path, &rig.pass).unwrap();
        let mut book = crate::node::dm_change_asks::BookAt(&rig.path);
        let _ = crate::node::dm_sync::dm_sibling_sync_request(&store, &mut book, "sib-dev", Instant::now());
    }
    sibling_page(&mut rig, vec![sibling_item(t + 1000, "mf-sib-asked")]).await;
    assert!(rig.holds("mf-sib-asked"), "the answer to our sibling backfill ask was refused");
    let late = Instant::now() + crate::node::dm_change_asks::DM_PAGE_ASK_TTL + Duration::from_secs(1);
    assert!(!crate::node::dm_change_asks::with(&rig.path, |b| b.admit_sibling_page("sib-dev", late)), "a sibling ask stood past its time");
}
