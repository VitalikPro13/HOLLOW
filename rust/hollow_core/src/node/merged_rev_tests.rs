//! Merged-epic review (B/rev-merge): seams between T4, t9t4, 247 and T5. Scratch only.

use std::collections::HashMap;

use crate::identity::native_identity::NativeKeypair;
use crate::node::channel_asks::ChannelAsks;
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::node::sync_handler::{answer_request, channel_items, channel_sync_request, ingest_synced_channel_item_judged};
use crate::node::types::{HavenMessage, MessageEnvelope, SyncMessageItem};
use crate::storage::messages::StampLimit;
use crate::storage::MessageStore;

const SID: &str = "mrsrv";
const CID: &str = "mrsrv-general";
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

fn post(store: &MessageStore, ts: i64, mid: &str, text: &str) {
    let kp = author();
    let order_us = ts * 1000;
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(order_us), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{CID}"), &kp.peer_id(), ts, &extras, text);
    let n = store
        .insert_channel_message(SID, CID, &kp.peer_id(), text, false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("plant post");
    assert_eq!(n, 1, "precondition: {mid} stored");
}

fn delete(store: &MessageStore, mid: &str, at: i64) {
    let kp = author();
    let row = crate::node::message_ops::RowExtras::load_channel(store, mid);
    let text = row.text.clone().unwrap_or_default();
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch-delete", &format!("{SID}:{CID}"), &kp.peer_id(), at, &row.as_signed(mid), &text);
    assert!(store.hide_channel_message(mid, at, sig.as_deref(), pk.as_deref(), StampLimit::stored_now()).expect("hide"), "precondition: the deletion landed");
}

fn ask_of(asker: &MessageStore) -> HavenMessage {
    let mut asks = ChannelAsks::default();
    let mut req = channel_sync_request(asker, SID, CID, true);
    if let HavenMessage::ChannelSyncRequest { from_row, gap, changes, ask, .. } = &mut req {
        crate::node::sync_handler::attach_changes(&mut asks, asker, SID, CID, "holder", *from_row, gap.as_ref(), changes, false, std::time::Instant::now());
        *ask = Some(7);
    }
    req
}

fn items_of(env: MessageEnvelope) -> Vec<SyncMessageItem> {
    let MessageEnvelope::ChannelSyncBatch { messages, .. } = env else { panic!("a batch") };
    messages
}

/// The holder's served copy of `mid` (its packer, with the deletion proof riding it).
fn served_item(holder: &MessageStore, mid: &str) -> SyncMessageItem {
    let rows = holder.get_channel_messages_since(SID, CID, i64::MIN, 500).unwrap();
    let row = rows.into_iter().find(|r| r.message_id.as_deref() == Some(mid)).expect("held by the holder");
    channel_items(holder, &[row]).into_iter().next().expect("one item")
}

/// A member keeping a server's retention, holding a pre-0.15 row the retention never
/// prunes (`server_retention_seen.seen_row`): the row's author deletes it while the
/// member is away.
fn retention_member(t: i64) -> (MessageStore, MessageStore) {
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 40 * DAY, "mr-kept", "kept by first sight");
        post(s, t - 60 * MIN, "mr-new", "a later post");
    }
    m.note_retention_seen(SID, t).unwrap();
    m.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(m.prune_retention_at(SID, t, t).unwrap().messages, 0, "precondition: the first-sight row is never pruned");
    assert!(m.channel_message_exists("mr-kept"), "precondition: the member still holds and shows the row");
    delete(&h, "mr-kept", t - 2 * DAY);
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    (h, m)
}

/// T4 x HOL-SEC-245: a deletion of a row the member still holds and shows lands from any
/// synced page that carries it, as it would live.
#[test]
fn mrev_a_retention_kept_row_takes_a_synced_deletion() {
    let t = now();
    let (h, m) = retention_member(t);
    let item = served_item(&h, "mr-kept");
    assert!(item.hidden_at.is_some(), "precondition: the holder serves the deletion");
    let (_, _, accepted) = ingest_synced_channel_item_judged(&m, SID, CID, &item, &me(), &mut HashMap::new());
    assert!(m.get_channel_message_hidden_at("mr-kept").is_some(), "a held row the retention keeps took no synced deletion (item accepted: {accepted})");
}

/// T4 x HOL-SEC-245: the catch-up's change compare heals a missed deletion of a held row.
#[test]
fn mrev_a_retention_kept_row_heals_a_missed_deletion_by_catch_up() {
    let t = now();
    let (h, m) = retention_member(t);
    for _ in 0..3 {
        let items = items_of(answer_request(&h, &ask_of(&m)));
        for i in &items {
            let _ = ingest_synced_channel_item_judged(&m, SID, CID, i, &me(), &mut HashMap::new());
        }
        m.ready_change_keys_for_test();
    }
    assert!(
        m.get_channel_message_hidden_at("mr-kept").is_some(),
        "three catch-ups never healed a deletion of a row this member holds and shows (held_from {:?})",
        m.channel_held_from(SID, CID)
    );
}

/// Diagnostic: the event-loop cost of one channel's change ask and one responder compare
/// at the scan cap, on a file store. Run by hand (`--ignored --nocapture`).
#[test]
#[ignore = "diagnostic timing, run by hand"]
fn mrev_diag_change_ask_cost_at_the_scan_cap() {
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
    let started = std::time::Instant::now();
    let ask = ask_of(&s);
    let asked = started.elapsed();
    let started = std::time::Instant::now();
    let _ = answer_request(&s, &ask);
    let answered = started.elapsed();
    crate::hollow_log!("[MREV-DIAG] {n} keyed rows: asker digest {asked:?}, responder page {answered:?}");
    println_diag(n, asked, answered);
}

fn println_diag(n: usize, a: std::time::Duration, b: std::time::Duration) {
    // Tests may print: this is a test binary, never the node.
    let _ = std::io::Write::write_all(&mut std::io::stderr(), format!("MREV-DIAG rows={n} asker={a:?} responder={b:?}\n").as_bytes());
}
