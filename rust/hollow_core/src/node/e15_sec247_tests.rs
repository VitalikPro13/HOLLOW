//! HOL-SEC-247/250/251/252/253/255 (e15-sec247, embargoed): DM catch-up heals changes on
//! held rows. Storage, responder, asker and landing units; the multi-node proofs sit in
//! the `// e15-sec247` block of `test_harness.rs`.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message, sign_message_versioned, SignedExtras};
use crate::node::dm_change_asks::{DmChangeAsks, DmSent, Heard, ParkedAsk, Part, DM_CHAIN_MAX, DM_COMPARE_BUDGET};
use crate::node::dm_sync::{self, FriendAsk, SiblingAsk};
use crate::node::types::{ChangeEcho, DmSyncItem, GapDay, GapDigest, HavenMessage, MessageEnvelope, RowCursor, SyncReactionItem};
use crate::storage::messages::{RowV4, StampLimit};
use crate::storage::MessageStore;

const MIN: i64 = 60 * 1000;
const HOUR: i64 = 60 * MIN;

fn alice() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x11u8; 32])
}
fn bob() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x22u8; 32])
}
fn carol() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x33u8; 32])
}
fn a() -> String {
    alice().peer_id()
}
fn b() -> String {
    bob().peer_id()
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

/// A DM row on `store` signed by `signer` toward `recipient`, filed under `convo`.
fn dm(store: &MessageStore, signer: &NativeKeypair, recipient: &str, convo: &str, is_mine: bool, ts: i64, mid: &str) {
    let text = format!("words {mid}");
    let extras = SignedExtras { mid: Some(mid), order_us: Some(ts * 1000), ..Default::default() };
    let (sig, pk) = sign_message_versioned(signer, &pk_b64(signer), "dm", recipient, &signer.peer_id(), ts, &extras, &text);
    let id = store
        .insert(convo, &text, is_mine, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(ts * 1000), None, RowV4::NONE)
        .expect("plant DM");
    assert!(id > 0, "precondition: {mid} planted");
}

/// Bob's message `mid` on both copies: A's (convo B) and B's (convo A).
fn bobs_on_both(on_a: &MessageStore, on_b: &MessageStore, ts: i64, mid: &str) {
    dm(on_a, &bob(), &a(), &b(), false, ts, mid);
    dm(on_b, &bob(), &a(), &a(), true, ts, mid);
}

fn signed(kp: &NativeKeypair, kind: &str, mid: &str, emoji: &str, ts: i64) -> SyncReactionItem {
    let (sig, pk) = sign_message(kp, &pk_b64(kp), &format!("{kind}:{mid}:{emoji}:{ts}"));
    SyncReactionItem { e: emoji.into(), p: kp.peer_id(), ts, sig, pk, dev: None }
}

fn react(store: &MessageStore, kp: &NativeKeypair, mid: &str, emoji: &str, ts: i64) {
    let r = signed(kp, "reaction", mid, emoji, ts);
    assert!(store.add_reaction(mid, emoji, &kp.peer_id(), ts, r.sig.as_deref(), r.pk.as_deref(), StampLimit::stored_now()).unwrap().landed());
}

fn unreact(store: &MessageStore, kp: &NativeKeypair, mid: &str, emoji: &str, ts: i64) {
    let r = signed(kp, "unreaction", mid, emoji, ts);
    store.remove_reaction(mid, emoji, &kp.peer_id(), ts, r.sig.as_deref(), r.pk.as_deref(), None, StampLimit::stored_now()).unwrap();
}

fn reacted(store: &MessageStore, mid: &str) -> Vec<(String, String)> {
    let mut r: Vec<(String, String)> = store
        .load_reactions_for_messages(&[mid.to_string()])
        .unwrap()
        .remove(mid)
        .unwrap_or_default()
        .into_iter()
        .map(|(e, p, _)| (e, p))
        .collect();
    r.sort();
    r
}

fn digest(store: &MessageStore, convo: &str) -> GapDigest {
    store.dm_change_ask(convo, now()).unwrap().expect("a digest")
}

fn dirty(store: &MessageStore, mid: &str) -> Option<i64> {
    store
        .conn_for_test()
        .query_row("SELECT k.dirty FROM dm_change_keys k JOIN messages m ON m.id = k.row_id WHERE m.message_id = ?1", [mid], |r| r.get(0))
        .ok()
}

fn clean() -> std::sync::MutexGuard<'static, ()> {
    let g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    crate::node::blocklist::clear_for_test();
    g
}

/// B's routine friend ask about its conversation with A, as B builds it.
fn ask_from(store_b: &MessageStore, book: &mut DmChangeAsks, both: bool) -> FriendAsk {
    let Some(HavenMessage::DmSyncRequest { since_timestamp, both_directions, gap, changes, changes_after, gap_after, ask, .. }) =
        dm_sync::dm_sync_request(store_b, book, "a-dev", &a(), both, Instant::now())
    else {
        panic!("not a DM ask")
    };
    FriendAsk { since: since_timestamp, both: both_directions, gap, changes: changes.map(|c| *c), changes_after: changes_after.map(|c| *c), gap_after: gap_after.map(|c| *c), ask, newest_first: false, limit: None, until: None, refs: Vec::new() }
}

fn pages_items(pages: &[MessageEnvelope]) -> Vec<(Vec<String>, bool, bool)> {
    pages
        .iter()
        .map(|p| match p {
            MessageEnvelope::DmSyncBatch { messages, gap_seen, changes_seen, .. } | MessageEnvelope::DmSiblingSyncBatch { messages, gap_seen, changes_seen, .. } => {
                (messages.iter().filter_map(|m| m.mid.clone()).collect(), gap_seen.is_some(), changes_seen.is_some())
            }
            _ => panic!("not a DM page"),
        })
        .collect()
}

fn change_page(pages: &[MessageEnvelope]) -> Option<(Vec<DmSyncItem>, ChangeEcho)> {
    pages.iter().find_map(|p| match p {
        MessageEnvelope::DmSyncBatch { messages, changes_seen: Some(e), .. } | MessageEnvelope::DmSiblingSyncBatch { messages, changes_seen: Some(e), .. } => Some((messages.clone(), (**e).clone())),
        _ => None,
    })
}

// ── Storage: the key ─────────────────────────────────────────────────────────

/// Both people's copies key a row alike, whichever order its changes came in.
#[test]
fn dm_change_key_is_equal_on_both_parties_copies() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - HOUR;
    bobs_on_both(&on_a, &on_b, t, "k-1");
    react(&on_a, &alice(), "k-1", "👍", t + 1);
    react(&on_a, &bob(), "k-1", "🎉", t + 2);
    react(&on_b, &bob(), "k-1", "🎉", t + 2);
    react(&on_b, &alice(), "k-1", "👍", t + 1);
    on_a.ready_dm_change_keys_for_test(&a());
    on_b.ready_dm_change_keys_for_test(&b());
    assert_eq!(digest(&on_a, &b()).days, digest(&on_b, &a()).days);
    assert!(!digest(&on_a, &b()).days.is_empty(), "precondition: the row is keyed");
}

/// LAYER (key): a third person's reaction on one copy never makes the copies differ.
#[test]
fn dm_change_key_hashes_only_the_two_parties() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - HOUR;
    bobs_on_both(&on_a, &on_b, t, "k-2");
    react(&on_a, &bob(), "k-2", "🎉", t + 2);
    react(&on_b, &bob(), "k-2", "🎉", t + 2);
    react(&on_a, &carol(), "k-2", "👀", t + 3);
    unreact(&on_a, &carol(), "k-2", "🙂", t + 4);
    on_a.ready_dm_change_keys_for_test(&a());
    on_b.ready_dm_change_keys_for_test(&b());
    assert_eq!(digest(&on_a, &b()).days, digest(&on_b, &a()).days, "a third party's reaction is hashed");
}

/// A row with no id, or an empty one, is never keyed.
#[test]
fn a_dm_row_without_a_message_id_has_no_key() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    for (i, mid) in [None, Some("")].into_iter().enumerate() {
        s.conn_for_test()
            .execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id, edited_at) VALUES (?1, 'x', 0, ?2, ?3, ?2)", rusqlite::params![b(), t + i as i64, mid])
            .unwrap();
    }
    s.ready_dm_change_keys_for_test(&a());
    let n: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM dm_change_keys", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "a row without an id was keyed");
    assert!(digest(&s, &b()).days.is_empty());
}

/// Every write that changes what a DM row's key covers marks it dirty (M14).
#[test]
fn every_dm_change_write_marks_its_row_dirty() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "w-1");
    s.insert_file_metadata("fid-w", "a.png", "png", "image/png", 10, 1, true, Some(1), Some(1), Some("w-1"), "dm", &b(), &b(), false, t, None, None, None).unwrap();
    s.conn_for_test().execute("UPDATE messages SET file_id = 'fid-w' WHERE message_id = 'w-1'", []).unwrap();
    let conn = s.conn_for_test();
    let writes: Vec<(&str, String)> = vec![
        ("reaction insert", format!("INSERT INTO message_reactions (message_id, emoji, peer_id, added_at) VALUES ('w-1', 'x', '{}', {t})", b())),
        ("reaction update", "UPDATE message_reactions SET added_at = added_at + 1 WHERE message_id = 'w-1'".into()),
        ("reaction delete", "DELETE FROM message_reactions WHERE message_id = 'w-1'".into()),
        ("removal insert", format!("INSERT INTO reaction_removals (message_id, emoji, peer_id, removed_at) VALUES ('w-1', 'x', '{}', {t})", b())),
        ("removal delete", "DELETE FROM reaction_removals WHERE message_id = 'w-1'".into()),
        ("file insert", format!("INSERT OR REPLACE INTO files (file_id, file_name, file_ext, mime_type, size_bytes, chunk_count, is_image, message_id, context_type, context_id, sender_id, is_mine, created_at) VALUES ('fid-w', 'a', 'png', 'image/png', 1, 1, 1, 'w-1', 'dm', '{}', '{}', 0, {t})", b(), b())),
        ("file update", "UPDATE files SET width = 7 WHERE file_id = 'fid-w'".into()),
        ("text", "UPDATE messages SET text = 'other' WHERE message_id = 'w-1'".into()),
        ("edited_at", format!("UPDATE messages SET edited_at = {t} WHERE message_id = 'w-1'")),
        ("hidden_at", format!("UPDATE messages SET hidden_at = {t} WHERE message_id = 'w-1'")),
        ("card", "UPDATE messages SET link_preview_json = '{}' WHERE message_id = 'w-1'".into()),
        ("lp_at", format!("UPDATE messages SET lp_at = {t} WHERE message_id = 'w-1'")),
        ("file_id", "UPDATE messages SET file_id = NULL WHERE message_id = 'w-1'".into()),
        ("peer_id", "UPDATE messages SET peer_id = peer_id WHERE message_id = 'w-1'".into()),
        ("message_id", "UPDATE messages SET message_id = 'w-1' WHERE message_id = 'w-1'".into()),
    ];
    for (what, sql) in writes {
        s.ready_dm_change_keys_for_test(&a());
        assert_eq!(dirty(&s, "w-1").unwrap_or(0), 0, "precondition: clean before {what}");
        conn.execute_batch(&sql).unwrap_or_else(|e| panic!("{what}: {e}"));
        assert_eq!(dirty(&s, "w-1"), Some(1), "{what} left the row clean");
    }
    // A new row arriving with a change is marked at once; a deleted row leaves no key.
    conn.execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id, edited_at) VALUES (?1, 'n', 0, ?2, 'w-2', ?2)", rusqlite::params![b(), t]).unwrap();
    assert_eq!(dirty(&s, "w-2"), Some(1), "an insert carrying an edit is not marked");
    conn.execute_batch("DELETE FROM messages WHERE message_id = 'w-2'").unwrap();
    let left: i64 = conn.query_row("SELECT COUNT(*) FROM dm_change_keys k LEFT JOIN messages m ON m.id = k.row_id WHERE m.id IS NULL", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "a deleted row kept its key");
}

/// No key trigger writes `messages` (any UPDATE of it re-indexes `messages_fts`) or
/// names `channel_messages` (a rebuild of that table would break it).
#[test]
fn dm_change_triggers_write_no_message_row() {
    let src = include_str!("../storage/messages/dm_change_keys.rs");
    let triggers = &src[src.find("let triggers = [").unwrap()..src.find("fn marked(").unwrap()];
    let mark = &src[src.find("fn mark(").unwrap()..src.find("pub(super) fn create(").unwrap()];
    for part in [triggers, mark] {
        assert!(!part.contains("UPDATE messages") && !part.contains("INSERT INTO messages"), "a key trigger writes messages");
        assert!(!part.contains("channel_messages"), "a key trigger names channel_messages");
    }
}

/// A conversation with a dirty row is not ready; the startup step marks every changed
/// row a database already held.
#[test]
fn a_conversation_with_dirty_rows_is_not_ready_and_the_upgrade_marks_held_rows() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "r-1");
    assert!(s.dm_change_keys_ready(&b()), "a conversation with no change is ready");
    react(&s, &bob(), "r-1", "👍", t + 1);
    assert!(!s.dm_change_keys_ready(&b()), "a dirty row left the conversation ready");
    s.ready_dm_change_keys_for_test(&a());
    assert!(s.dm_change_keys_ready(&b()));
    s.conn_for_test().execute_batch("DELETE FROM dm_change_keys; DELETE FROM app_settings WHERE key = 'dm_change_keys_v1';").unwrap();
    assert!(!s.dm_change_keys_ready(&b()), "a conversation is ready before the startup step");
    s.ready_dm_change_keys_for_test(&a());
    assert!(!digest(&s, &b()).days.is_empty(), "the startup step left a changed row unkeyed");
}

/// B2: a change landing between the refresher's read and its write keeps the row dirty,
/// and the next refresh keys it (M22).
#[test]
fn a_dm_change_landing_during_a_refresh_keeps_its_row_dirty() {
    let _g = clean();
    let tmp = crate::test_tmp::tempdir().unwrap();
    let path = tmp.path().join("b2.db").to_string_lossy().into_owned();
    let pass = "ab".repeat(32);
    let s = MessageStore::open(&path, &pass).unwrap();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "g-1");
    react(&s, &bob(), "g-1", "👍", t + 1);
    let other = MessageStore::open(&path, &pass).unwrap();
    let wrote = s.refresh_dm_change_keys_with(&a(), &mut |_| react(&other, &alice(), "g-1", "🎉", t + 2));
    assert_eq!(wrote, 0, "the refresh wrote a key a change had overtaken");
    assert_eq!(dirty(&s, "g-1"), Some(1));
    s.ready_dm_change_keys_for_test(&a());
    let before = digest(&s, &b());
    unreact(&s, &alice(), "g-1", "🎉", t + 3);
    s.ready_dm_change_keys_for_test(&a());
    assert_ne!(before.days, digest(&s, &b()).days, "the refresh after the race did not hash the reaction");
}

/// S1: one party's removals never push the other's out of what is hashed and served (M23).
#[test]
fn a_party_flooding_removals_never_hides_the_other_partys_removal() {
    let _g = clean();
    let s = open();
    let t = now() - 2 * HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "f-1");
    unreact(&s, &alice(), "f-1", "👍", t + 1);
    for i in 0..64u32 {
        unreact(&s, &bob(), "f-1", &char::from_u32(0x1F600 + i).unwrap().to_string(), t + 10 + i64::from(i));
    }
    let served = s.load_dm_unreacts_for_sync(&[("f-1", &b())], &a()).unwrap().remove("f-1").unwrap();
    assert!(served.iter().any(|r| r.p == a() && r.e == "👍"), "Bob's flood pushed Alice's removal out");
    assert_eq!(served.iter().filter(|r| r.p == b()).count(), crate::storage::messages::DM_UNREACTS_PER_PARTY);
}

// ── Storage: ids across tables (HOL-SEC-252, HOL-SEC-253) ─────────────────────

fn channel_post(s: &MessageStore, mid: &str, ts: i64) {
    s.insert_channel_message("srv", "ch", "carol", "post", false, ts, None, None, Some(mid), None, None, None, None, RowV4::NONE).unwrap();
}

/// LAYER (write refusal): no DM row takes a channel post's id, by insert or reconcile;
/// a channel post landing after a DM with its id still lands and the DM row goes inert.
#[test]
fn a_dm_never_takes_a_channel_posts_id_and_a_later_post_lands() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    channel_post(&s, "shared-1", t);
    assert_eq!(s.insert(&b(), "hi", false, t + 1, None, None, Some("shared-1"), None, None, None, None, RowV4::NONE), Ok(0));
    assert!(!s.dm_message_exists("shared-1"), "a DM took a channel post's id");
    s.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp) VALUES (?1, 'old', 0, ?2)", rusqlite::params![b(), t + 2]).unwrap();
    let x = SignedExtras { mid: Some("shared-1"), ..Default::default() };
    assert_eq!(s.reconcile_dm_by_timestamp("", &b(), false, "old", t + 2, None, None, None, &x), Ok(false));
    assert!(!s.dm_message_exists("shared-1"), "a reconcile named a channel id");
    // The decided direction (REV 2.1): the post wins, the DM row goes inert.
    dm(&s, &bob(), &a(), &b(), false, t + 3, "shared-2");
    channel_post(&s, "shared-2", t + 4);
    assert!(s.channel_message_exists("shared-2"), "a DM row suppressed a channel post");
    assert!(!crate::node::message_ops::dm_reaction_target_ok(&s, "shared-2", &b(), &a()), "the DM row still takes reactions");
}

/// The source guard: every write of a message id into `messages` refuses a channel id.
#[test]
fn dm_message_id_writes_refuse_a_channel_id() {
    let src = include_str!("../storage/messages.rs").replace("\r\n", "\n");
    let mut writes = 0;
    for (i, _) in src.match_indices("INSERT OR IGNORE INTO messages (").chain(src.match_indices("SET message_id = ")) {
        let end = (i + 1_200).min(src.len());
        let stmt = &src[i..i + src[i..end].find("\",").unwrap_or(end - i)];
        assert!(stmt.contains("NOT EXISTS (SELECT 1 FROM channel_messages WHERE message_id = "), "a DM id write without the channel refusal: {}", &stmt[..80.min(stmt.len())]);
        writes += 1;
    }
    assert_eq!(writes, 2, "the DM id write list changed: review it");
}

/// HOL-SEC-253 store belt: an empty or malformed id is refused (M34).
#[test]
fn dm_insert_refuses_an_empty_or_malformed_id() {
    let _g = clean();
    let s = open();
    let long = "z".repeat(65);
    for mid in ["", "has space", "x/../y", long.as_str()] {
        assert_eq!(s.insert(&b(), "hi", false, 1_000, None, None, Some(mid), None, None, None, None, RowV4::NONE), Ok(0), "{mid:?} landed");
    }
    let n: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    let x = SignedExtras { mid: Some(""), ..Default::default() };
    s.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp) VALUES (?1, 'old', 0, 5)", rusqlite::params![b()]).unwrap();
    assert_eq!(s.reconcile_dm_by_timestamp("", &b(), false, "old", 5, None, None, None, &x), Ok(false));
}

// ── Storage: paging ──────────────────────────────────────────────────────────

/// L1: gap rows of a busy day page forward by (timestamp, message id) (M24).
#[test]
fn dm_gap_rows_page_by_timestamp_then_message_id() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = (now() - 2 * HOUR).div_euclid(1000) * 1000;
    for i in 0..250u32 {
        let mid = format!("p-{i:03}");
        let ts = t + i64::from(i / 50);
        dm(&on_a, &alice(), &b(), &b(), true, ts, &mid);
        if i < 240 {
            dm(&on_b, &alice(), &b(), &a(), false, ts, &mid);
        }
    }
    // A newer row on both: the gap digest covers what lies behind the newest minus the lookback.
    dm(&on_a, &alice(), &b(), &b(), true, now() - MIN, "p-new");
    dm(&on_b, &alice(), &b(), &a(), false, now() - MIN, "p-new");
    // order_us runs backwards: only (timestamp, id) order walks the day once.
    on_a.conn_for_test().execute("UPDATE messages SET order_us = 10000000000 - id", []).unwrap();
    let (_, gap) = on_b.dm_sync_anchor(&a(), false);
    let gap = gap.expect("a gap digest");
    let mut after: Option<RowCursor> = None;
    let mut seen: Vec<String> = Vec::new();
    for _ in 0..5 {
        let page = on_a.get_dm_gap_rows(&b(), &gap, true, after.as_ref(), 100).unwrap().expect("compared");
        seen.extend(page.rows.iter().filter_map(|r| r.message_id.clone()));
        if !page.cut {
            break;
        }
        let last = page.rows.last().unwrap();
        after = Some(RowCursor { ts: last.timestamp, mid: last.message_id.clone().unwrap() });
    }
    let mut sorted = seen.clone();
    sorted.sort();
    sorted.dedup();
    assert_eq!(sorted.len(), seen.len(), "a gap row served twice");
    assert_eq!(seen.len(), 250, "the busy day was not walked whole");
}

/// Change rows come in BOTH directions, past their cursor (M1).
#[test]
fn dm_change_rows_page_both_directions_by_their_cursor() {
    let _g = clean();
    let s = open();
    let t = now() - 3 * HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "c-theirs");
    dm(&s, &alice(), &b(), &b(), true, t + 1, "c-ours");
    react(&s, &bob(), "c-theirs", "👍", t + 2);
    react(&s, &bob(), "c-ours", "👍", t + 3);
    s.ready_dm_change_keys_for_test(&a());
    let d = digest(&s, &b());
    let days: Vec<i64> = d.days.iter().map(|x| x.d).collect();
    let all = s.dm_change_rows(&b(), &days, (d.from, d.until), None, 100).unwrap();
    let mids: Vec<String> = all.rows.iter().filter_map(|r| r.message_id.clone()).collect();
    assert_eq!(mids, ["c-theirs", "c-ours"], "a direction was left out");
    let first = &all.rows[0];
    let rest = s.dm_change_rows(&b(), &days, (d.from, d.until), Some(&RowCursor { ts: first.timestamp, mid: "c-theirs".into() }), 1).unwrap();
    assert_eq!(rest.rows.iter().filter_map(|r| r.message_id.clone()).collect::<Vec<_>>(), ["c-ours"]);
    assert!(!rest.cut);
}

/// Every DM change stamp past its limit is refused, never clamped (M15).
#[test]
fn every_dm_change_stamp_past_its_limit_is_refused() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "s-1");
    let tight = StampLimit::stored(t);
    let far = t + 1_000_000_000;
    assert_eq!(s.set_dm_message_edited_at("s-1", far, tight), Ok(false));
    assert_eq!(s.update_link_preview_and_sig("s-1", Some("{}"), None, None, Some(far), tight), Ok(false));
    let row = s.get_dm_message_sig_row("s-1").unwrap();
    assert!(!crate::node::message_ops::stamp_same_words_dm_edit(&s, "s-1", far, row.signature.as_deref(), tight));
    let row = s.get_dm_message_sig_row("s-1").unwrap();
    assert_eq!((row.edited_at, row.link_preview.is_some()), (None, false), "a stamp past its limit landed");
    assert_eq!(s.set_dm_message_edited_at("s-1", t, StampLimit::stored_now()), Ok(true), "an honest stamp is refused");
}

// ── Responder ───────────────────────────────────────────────────────────────

/// A friend's ask is answered with every row of a differing change day, the asker's own
/// rows too (a reaction on its own message), even one-directional.
#[test]
fn a_dm_responder_serves_rows_whose_change_days_differ_in_both_directions() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - 3 * HOUR;
    bobs_on_both(&on_a, &on_b, t, "d-1");
    react(&on_a, &alice(), "d-1", "👍", t + 5);
    on_a.ready_dm_change_keys_for_test(&a());
    on_b.ready_dm_change_keys_for_test(&b());
    crate::node::resolver::update("b-dev", &b());
    let req = ask_from(&on_b, &mut DmChangeAsks::default(), false);
    assert!(req.changes.is_some(), "precondition: B sent its change digest");
    let answer = dm_sync::answer_friend(&on_a, &mut DmChangeAsks::default(), "b-dev", &a(), &req, Instant::now());
    let (items, echo) = change_page(&answer.pages).expect("a change page");
    assert_eq!(items.iter().filter_map(|m| m.mid.as_deref()).collect::<Vec<_>>(), ["d-1"]);
    assert!(items[0].reactions.iter().any(|r| r.p == a()));
    assert!(echo.more.is_none() && !echo.days.is_empty());
}

fn pair_with_reaction(mid: &str) -> (MessageStore, MessageStore, FriendAsk) {
    let (on_a, on_b) = (open(), open());
    let t = now() - 3 * HOUR;
    bobs_on_both(&on_a, &on_b, t, mid);
    on_b.ready_dm_change_keys_for_test(&b());
    react(&on_a, &alice(), mid, "👍", t + 5);
    crate::node::resolver::update("b-dev", &b());
    let req = ask_from(&on_b, &mut DmChangeAsks::default(), false);
    (on_a, on_b, req)
}

/// B1: a not-ready responder parks the change part and answers it once ready (M8); a
/// parked answer expires (M28).
#[test]
fn a_not_ready_responder_answers_the_change_part_once_ready_and_parked_answers_expire() {
    let _g = clean();
    let (on_a, _on_b, req) = pair_with_reaction("pk-1");
    assert!(!on_a.dm_change_keys_ready(&b()), "precondition: A's keys are not fresh");
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    let answer = dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, t0);
    assert!(change_page(&answer.pages).is_none(), "a not-ready copy answered a change part");
    assert!(dm_sync::ready_answers(&on_a, &mut book, &a(), t0).is_empty(), "answered before the keys were fresh");
    on_a.ready_dm_change_keys_for_test(&a());
    let ready = dm_sync::ready_answers(&on_a, &mut book, &a(), t0 + Duration::from_secs(1));
    assert_eq!(ready.len(), 1, "the parked change part was never answered");
    assert_eq!(ready[0].0, "b-dev");
    assert!(change_page(&[ready[0].1.clone()]).is_some_and(|(items, _)| items.iter().any(|m| m.mid.as_deref() == Some("pk-1"))));
    let (on_a, _on_b, req) = pair_with_reaction("pk-2");
    let mut book = DmChangeAsks::default();
    let _ = dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, t0);
    on_a.ready_dm_change_keys_for_test(&a());
    assert!(dm_sync::ready_answers(&on_a, &mut book, &a(), t0 + Duration::from_secs(31)).is_empty(), "a parked answer outlived its 30 s");
}

/// N4 + continuations: one answer serves a row once; a continuation serves no tail or
/// gap rows, only its cursor parts, and never asks back (M9, M10).
#[test]
fn a_dm_continuation_serves_only_its_cursor_parts() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - 3 * HOUR;
    bobs_on_both(&on_a, &on_b, t, "n-1");
    dm(&on_a, &alice(), &b(), &b(), true, now() - 2 * MIN, "n-tail");
    // B holds A's newest row, so its anchor sits near now; a row B lacks behind that anchor
    // makes the routine answer's gap page (M9c).
    dm(&on_b, &alice(), &b(), &a(), false, now() - 2 * MIN, "n-tail");
    dm(&on_a, &alice(), &b(), &b(), true, t + 20, "n-gap");
    react(&on_a, &alice(), "n-1", "👍", t + 5);
    react(&on_a, &alice(), "n-tail", "👍", now() - MIN);
    on_a.ready_dm_change_keys_for_test(&a());
    on_b.ready_dm_change_keys_for_test(&b());
    crate::node::resolver::update("b-dev", &b());
    let mut req = ask_from(&on_b, &mut DmChangeAsks::default(), false);
    let answer = dm_sync::answer_friend(&on_a, &mut DmChangeAsks::default(), "b-dev", &a(), &req, Instant::now());
    let served: Vec<String> = pages_items(&answer.pages).into_iter().flat_map(|(m, _, _)| m).collect();
    assert!(served.contains(&"n-tail".to_string()) && served.contains(&"n-1".to_string()), "precondition: {served:?}");
    assert!(pages_items(&answer.pages).iter().any(|(_, gap, _)| *gap), "precondition: the routine answer had a gap page");
    let mut dedup = served.clone();
    dedup.sort();
    dedup.dedup();
    assert_eq!(dedup.len(), served.len(), "one answer served a row twice: {served:?}");
    // A continuation, even one naming an old `since`.
    req.changes_after = Some(RowCursor { ts: i64::MIN, mid: String::new() });
    req.since = 0;
    let answer = dm_sync::answer_friend(&on_a, &mut DmChangeAsks::default(), "b-dev", &a(), &req, Instant::now());
    assert!(!answer.ask_back, "a continuation asks back");
    assert!(!answer.pages.is_empty(), "precondition: the continuation was answered");
    for (_, gap, changes) in pages_items(&answer.pages) {
        assert!(changes && !gap, "a continuation served a tail or gap page");
    }
}

/// N1: change compares are counted per (asker device, conversation) (M17).
#[test]
fn dm_change_compares_are_rate_limited_per_asker_and_conversation() {
    let _g = clean();
    let (on_a, _on_b, req) = pair_with_reaction("rl-1");
    on_a.ready_dm_change_keys_for_test(&a());
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    for i in 0..DM_COMPARE_BUDGET {
        assert!(change_page(&dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, t0).pages).is_some(), "compare {i} refused inside the budget");
    }
    assert!(change_page(&dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, t0).pages).is_none(), "a compare past the budget was answered");
    assert!(change_page(&dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, t0 + Duration::from_secs(61)).pages).is_some());
}

/// A cursor naming no id shape compares nothing.
#[test]
fn a_dm_cursor_with_a_bad_mid_compares_nothing() {
    let _g = clean();
    let (on_a, _on_b, mut req) = pair_with_reaction("bc-1");
    on_a.ready_dm_change_keys_for_test(&a());
    req.changes_after = Some(RowCursor { ts: 0, mid: "bad id'--".into() });
    assert!(dm_sync::answer_friend(&on_a, &mut DmChangeAsks::default(), "b-dev", &a(), &req, Instant::now()).pages.is_empty());
}

/// LAYER (page): a DM page carries only the two people's reactions and removals (M3),
/// only the card filed under that conversation and message (HOL-SEC-251, M30), and no
/// row whose id a channel post holds (HOL-SEC-252, M32).
#[test]
fn a_dm_page_serves_only_what_belongs_to_its_conversation() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "pg-1");
    react(&s, &bob(), "pg-1", "👍", t + 1);
    react(&s, &carol(), "pg-1", "👀", t + 2);
    unreact(&s, &carol(), "pg-1", "🙂", t + 3);
    unreact(&s, &alice(), "pg-1", "🙂", t + 4);
    let rows = s.get_dm_messages_for_sibling(&b(), 0, 10).unwrap();
    let item = &crate::node::sync_handler::dm_sync_items(&s, &rows, &a()).items[0];
    assert!(item.reactions.iter().all(|r| r.p == a() || r.p == b()) && !item.reactions.is_empty(), "a third party's reaction rode the page");
    assert!(item.unreacts.iter().all(|r| r.p == a() || r.p == b()) && !item.unreacts.is_empty(), "a third party's removal rode the page");
    let cases = [("dm", "someone-else".to_string(), "pg-c0"), ("channel", b(), "pg-c1"), ("dm", b(), "another-mid")];
    for (i, (ctx, id, mid)) in cases.into_iter().enumerate() {
        let fid = format!("f{i}");
        let mine = format!("pg-c{i}");
        dm(&s, &bob(), &a(), &b(), false, t + 10 + i as i64, &mine);
        s.conn_for_test().execute("UPDATE messages SET file_id = ?1 WHERE message_id = ?2", rusqlite::params![fid, mine]).unwrap();
        s.insert_file_metadata(&fid, "a.png", "png", "image/png", 10, 1, true, None, None, Some(mid), ctx, &id, &b(), false, t, None, None, None).unwrap();
    }
    let rows = s.get_dm_messages_for_sibling(&b(), 0, 10).unwrap();
    let page = crate::node::sync_handler::dm_sync_items(&s, &rows, &a());
    for item in page.items.iter().filter(|i| i.mid.as_deref().is_some_and(|m| m.starts_with("pg-c"))) {
        assert!(item.file_meta.is_none(), "{:?} carried a card of another conversation or message", item.mid);
    }
    // The honest card still rides.
    dm(&s, &bob(), &a(), &b(), false, t + 30, "pg-ok");
    s.conn_for_test().execute("UPDATE messages SET file_id = 'f-ok' WHERE message_id = 'pg-ok'", []).unwrap();
    s.insert_file_metadata("f-ok", "a.png", "png", "image/png", 10, 1, true, None, None, Some("pg-ok"), "dm", &b(), &b(), false, t, None, None, None).unwrap();
    let rows = s.get_dm_messages_for_sibling(&b(), 0, 20).unwrap();
    let page = crate::node::sync_handler::dm_sync_items(&s, &rows, &a());
    assert!(page.items.iter().any(|i| i.mid.as_deref() == Some("pg-ok") && i.file_meta.is_some()), "the conversation's own card was dropped");
    channel_post(&s, "pg-shared", t);
    s.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id) VALUES (?1, 'x', 0, ?2, 'pg-shared')", rusqlite::params![b(), t + 50]).unwrap();
    let rows = s.get_dm_messages_for_sibling(&b(), 0, 20).unwrap();
    assert!(rows.iter().any(|r| r.message_id.as_deref() == Some("pg-shared")));
    let page = crate::node::sync_handler::dm_sync_items(&s, &rows, &a());
    assert!(!page.items.iter().any(|i| i.mid.as_deref() == Some("pg-shared")), "a DM page served a row sharing a channel post's id");
}

/// LAYER (belt): a DM row sharing a channel post's id takes no DM reaction and keys
/// nothing (planted under the write refusal).
#[test]
fn a_dm_reaction_on_a_shared_id_is_refused_and_unkeyed() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    channel_post(&s, "sh-1", t);
    s.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id, edited_at) VALUES (?1, 'x', 0, ?2, 'sh-1', ?2)", rusqlite::params![b(), t + 1]).unwrap();
    assert!(!crate::node::message_ops::dm_reaction_target_ok(&s, "sh-1", &b(), &a()));
    let r = signed(&bob(), "reaction", "sh-1", "👍", t + 2);
    let u = signed(&bob(), "unreaction", "sh-1", "🎉", t + 3);
    let events = crate::node::message_ops::land_synced_dm_reactions(&s, &b(), "sh-1", &[r], &[u], &a(), StampLimit::stored_now());
    assert!(events.is_empty() && reacted(&s, "sh-1").is_empty(), "a DM path wrote a channel post's reactions");
    s.ready_dm_change_keys_for_test(&a());
    let key: Option<i64> = s.conn_for_test().query_row("SELECT k.chg_h FROM dm_change_keys k JOIN messages m ON m.id = k.row_id WHERE m.message_id = 'sh-1'", [], |r| r.get(0)).unwrap();
    assert_eq!(key, None, "LAYER (key): a DM row sharing a post's id was keyed");
    assert!(digest(&s, &b()).days.is_empty(), "a DM key hashed a channel post");
    // LAYER (read): a DM row keyed BEFORE its post landed drops out of the digest and the
    // change rows (a channel insert never touches the DM side table).
    dm(&s, &bob(), &a(), &b(), false, t + 5, "sh-2");
    react(&s, &bob(), "sh-2", "👍", t + 6);
    s.ready_dm_change_keys_for_test(&a());
    assert!(!digest(&s, &b()).days.is_empty(), "precondition: the DM row is keyed");
    channel_post(&s, "sh-2", t + 7);
    let d = digest(&s, &b());
    assert!(d.days.is_empty(), "LAYER (read): the digest counts a DM row whose id a channel post holds");
    let all_days: Vec<i64> = ((t - HOUR) / (24 * HOUR)..=(now() / (24 * HOUR))).collect();
    assert!(s.dm_change_rows(&b(), &all_days, (0, now() + HOUR), None, 10).unwrap().rows.is_empty(), "LAYER (read): change rows serve it");
}

/// A sibling ask compares at most the capped conversations (M21), and every quiet one
/// within its rotation (M21b).
#[test]
fn a_sibling_ask_compares_capped_conversations_in_a_rotation() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    let n = crate::node::dm_change_asks::DM_SIBLING_COMPARE_MAX + 10;
    for i in 0..n {
        let convo = format!("convo-{i:04}");
        s.conn_for_test()
            .execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id, edited_at) VALUES (?1, 'x', 0, ?2, ?3, ?2)", rusqlite::params![convo, t, format!("m-{i}")])
            .unwrap();
    }
    s.ready_dm_change_keys_for_test(&a());
    let mut book = DmChangeAsks::default();
    let mut seen = std::collections::HashSet::new();
    for round in 0..2 {
        let HavenMessage::DmSiblingSyncRequest { changes, .. } = dm_sync::dm_sibling_sync_request(&s, &mut book, "sib-dev", Instant::now()) else { panic!() };
        assert!(changes.len() <= crate::node::dm_change_asks::DM_SIBLING_COMPARE_MAX, "round {round} compared {}", changes.len());
        seen.extend(changes.into_keys());
    }
    assert_eq!(seen.len(), n, "a quiet conversation was never compared");
    crate::node::resolver::seed_self(&a(), &["sib-dev".to_string()]);
    let all: HashMap<String, GapDigest> = s.get_dm_peer_ids().into_iter().map(|c| (c, GapDigest { rows_from: None, from: t - HOUR, until: now(), days: Vec::new() })).collect();
    let req = SiblingAsk { per_convo_since: Vec::new(), gaps: HashMap::new(), changes: all, changes_after: HashMap::new(), gap_after: HashMap::new(), ask: Some(1), tails: false, limit: None, desc: Default::default(), refs: Vec::new() };
    let pages = dm_sync::answer_sibling(&s, &mut DmChangeAsks::default(), "sib-dev", &a(), &req, Instant::now());
    let compared = pages.iter().filter(|p| matches!(p, MessageEnvelope::DmSiblingSyncBatch { changes_seen: Some(_), .. })).count();
    assert!(compared > 0 && compared <= crate::node::dm_change_asks::DM_SIBLING_COMPARE_MAX, "the responder compared {compared} conversations");
}

/// S4b: a sibling ask with any cursor serves no since or gap rows of any conversation.
#[test]
fn a_sibling_continuation_serves_no_since_rows_of_other_conversations() {
    let _g = clean();
    let s = open();
    let t = now() - HOUR;
    dm(&s, &bob(), &a(), &b(), false, t, "sc-1");
    react(&s, &bob(), "sc-1", "👍", t + 1);
    s.conn_for_test().execute("INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id) VALUES ('other-convo', 'x', 0, ?1, 'sc-2')", [t]).unwrap();
    s.ready_dm_change_keys_for_test(&a());
    crate::node::resolver::seed_self(&a(), &["sib-dev".to_string()]);
    let changes = HashMap::from([(b(), GapDigest { rows_from: None, from: t - HOUR, until: now(), days: Vec::new() })]);
    let req = SiblingAsk {
        per_convo_since: Vec::new(), gaps: HashMap::new(), changes,
        changes_after: HashMap::from([(b(), RowCursor { ts: i64::MIN, mid: String::new() })]), gap_after: HashMap::new(), ask: Some(9), tails: false, limit: None, desc: Default::default(), refs: Vec::new() };
    let pages = dm_sync::answer_sibling(&s, &mut DmChangeAsks::default(), "sib-dev", &a(), &req, Instant::now());
    assert!(!pages.is_empty(), "the continued change part was not served");
    for p in &pages {
        let MessageEnvelope::DmSiblingSyncBatch { convo, changes_seen, .. } = p else { panic!() };
        assert!(convo == &b() && changes_seen.is_some(), "a continuation served {convo}'s since or gap rows");
    }
}

/// A removed device of ours and a blocked asker get nothing, and are charged nothing
/// (M18, M19).
#[test]
fn a_removed_device_or_blocked_asker_gets_no_change_compare() {
    let _g = clean();
    let (on_a, _on_b, req) = pair_with_reaction("rm-1");
    on_a.ready_dm_change_keys_for_test(&a());
    let mut book = DmChangeAsks::default();
    crate::node::blocklist::block(&b());
    assert!(dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, Instant::now()).pages.is_empty(), "a blocked asker was answered");
    crate::node::blocklist::clear_for_test();
    crate::node::roster_book::note_own_removal_for_test(&on_a, Some("someone"));
    assert!(dm_sync::answer_friend(&on_a, &mut book, "b-dev", &a(), &req, Instant::now()).pages.is_empty(), "a removed device answered");
    let sib = SiblingAsk { per_convo_since: Vec::new(), gaps: HashMap::new(), changes: HashMap::new(), changes_after: HashMap::new(), gap_after: HashMap::new(), ask: None, tails: false, limit: None, desc: Default::default(), refs: Vec::new() };
    crate::node::resolver::seed_self(&a(), &["sib-dev".to_string()]);
    assert!(dm_sync::answer_sibling(&on_a, &mut book, "sib-dev", &a(), &sib, Instant::now()).is_empty(), "a removed device answered its sibling");
    assert_eq!(book.sizes()[0], 0, "a refused ask was charged");
}

/// New fields ride only when set, and old shapes parse.
#[test]
fn new_dm_wire_fields_skip_when_unset_and_old_shapes_parse() {
    let ask = dm_sync::dm_next_page_request(5, true);
    let json = serde_json::to_string(&ask).unwrap();
    for f in ["changes", "changes_after", "gap_after", "\"ask\""] {
        assert!(!json.contains(f), "{f} rides an unset ask: {json}");
    }
    let old: HavenMessage = serde_json::from_str(r#"{"type":"dm_sync_req","since_timestamp":3,"both_directions":true}"#).unwrap();
    assert!(matches!(old, HavenMessage::DmSyncRequest { changes: None, ask: None, .. }));
    let page: MessageEnvelope = serde_json::from_str(r#"{"t":"dm_sync","messages":[{"t":"x","ts":1,"mine":false}]}"#).unwrap();
    assert!(matches!(page, MessageEnvelope::DmSyncBatch { ask: None, changes_seen: None, .. }));
    let sib: HavenMessage = serde_json::from_str(r#"{"type":"dm_sib_sync_req","per_convo_since":[]}"#).unwrap();
    assert!(matches!(sib, HavenMessage::DmSiblingSyncRequest { ask: None, .. }));
}

// ── Asker ───────────────────────────────────────────────────────────────────

/// Only the builders make the DM catch-up variants (M26: a next page carries no digest).
#[test]
fn dm_sync_request_is_built_in_one_place() {
    for (name, src) in [
        ("swarm.rs", include_str!("swarm.rs")),
        ("sync_handler.rs", include_str!("sync_handler.rs")),
        ("crypto_handler.rs", include_str!("crypto_handler.rs")),
        ("fetch.rs", include_str!("fetch.rs")),
    ] {
        let body = src.split("#[cfg(test)]").next().unwrap_or(src);
        for (i, _) in body.match_indices("HavenMessage::DmSyncRequest {").chain(body.match_indices("HavenMessage::DmSiblingSyncRequest {")) {
            let after = &body[i..];
            let close = after.find('}').unwrap_or(0);
            let pattern = after[close + 1..].trim_start().starts_with("=>") || after[close + 1..].trim_start().starts_with("= &ask");
            let builder = body[..i].rfind("\npub(crate) fn ").is_some_and(|f| body[f..i].starts_with("\npub(crate) fn sibling_next_page_request"));
            assert!(pattern || builder, "{name} builds a DM catch-up ask outside the builders: {}", &after[..80.min(after.len())]);
        }
    }
    assert!(matches!(dm_sync::dm_next_page_request(9, false), HavenMessage::DmSyncRequest { changes: None, gap: None, ask: None, .. }));
    let swarm = include_str!("swarm.rs");
    assert!(swarm.contains("&dm_next_page_request(") || include_str!("dm_sync.rs").contains("&dm_next_page_request(since, multi_device)"), "a next page is built by the routine builder");
}

/// S3b: an ask about a conversation without a keyed row carries no digest and records
/// nothing; N3: a blocked conversation sends no change digest.
#[test]
fn dm_asks_without_dm_rows_or_to_a_blocked_conversation_carry_no_digest() {
    let _g = clean();
    let s = open();
    let mut book = DmChangeAsks::default();
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), false, Instant::now());
    // 0.15.1: a conversation we hold nothing of is asked for its newest page instead.
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { changes: None, newest_first: true, .. })));
    assert_eq!(book.sizes()[3], 0, "an ask without DM rows was recorded");
    dm(&s, &bob(), &a(), &b(), false, now() - HOUR, "bl-1");
    react(&s, &bob(), "bl-1", "👍", now() - HOUR + 1);
    s.ready_dm_change_keys_for_test(&a());
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), false, Instant::now());
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { changes: Some(_), .. })), "precondition: a digest rides");
    crate::node::blocklist::block(&b());
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), false, Instant::now());
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { changes: None, .. })), "a blocked conversation sent its change digest");
}

/// B1: a not-ready asker sends its routine ask without a digest and its change part once
/// ready (M7, M29).
#[test]
fn a_not_ready_asker_sends_its_change_part_once_ready() {
    let _g = clean();
    let s = open();
    dm(&s, &bob(), &a(), &b(), false, now() - HOUR, "na-1");
    react(&s, &bob(), "na-1", "👍", now() - HOUR + 1);
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &b(), false, t0);
    assert!(matches!(ask, Some(HavenMessage::DmSyncRequest { changes: None, ask: Some(_), .. })), "a not-ready copy sent a change digest");
    assert!(dm_sync::ready_asks(&s, &mut book, t0).is_empty(), "sent before the keys were fresh");
    s.ready_dm_change_keys_for_test(&a());
    let sent = dm_sync::ready_asks(&s, &mut book, t0 + Duration::from_millis(500));
    assert_eq!(sent.len(), 1, "the parked change part was dropped");
    let HavenMessage::DmSyncRequest { since_timestamp, changes, changes_after, gap, .. } = &sent[0].1 else { panic!() };
    assert_eq!(*since_timestamp, i64::MAX);
    assert!(changes.is_some() && changes_after.is_some() && gap.is_none(), "not a change-only ask");
}

fn echo(days: Vec<GapDay>, more: Option<RowCursor>) -> ChangeEcho {
    ChangeEcho { days, more }
}

fn record_with(book: &mut DmChangeAsks, nonce: u64, sent: GapDigest, ours: GapDigest, at: Instant) {
    let mut rec = DmSent::new(nonce, false, false, at);
    rec.sent_changes = Some(sent);
    rec.our_changes = Some(ours);
    book.record("b-dev", &b(), rec);
}

/// A page settles or continues only against our last ask's nonce (M12); settling needs
/// nothing applied (M13); a settle keeps our TRUE entry, so the next ask substitutes it
/// (M13b); a changed copy compares the day again.
#[test]
fn a_dm_settle_needs_its_nonce_and_nothing_applied() {
    let t0 = Instant::now();
    let day = GapDay { d: 7, n: 1, h: 5 };
    let theirs = GapDay { d: 7, n: 1, h: 9 };
    let ours_true = GapDigest { rows_from: None, from: 0, until: 10, days: vec![day] };
    // What we SENT differs from our true entry (an earlier settle substituted it).
    let sent = GapDigest { rows_from: None, from: 0, until: 10, days: vec![GapDay { d: 7, n: 2, h: 2 }] };
    let nothing = Heard { applied_nothing: true, inserted: false };
    let mut book = DmChangeAsks::default();
    record_with(&mut book, 11, sent.clone(), ours_true.clone(), t0);
    assert!(!book.hear("b-dev", &b(), Some(12), None, Some(&echo(vec![theirs], Some(RowCursor::default()))), nothing, t0), "another nonce parked a cursor");
    book.hear("b-dev", &b(), Some(12), None, Some(&echo(vec![theirs], None)), nothing, t0);
    let mut probe = ours_true.clone();
    book.apply_settled("b-dev", &b(), Part::Change, &mut probe, &ours_true, t0);
    assert_eq!(probe.days, vec![day], "a page naming another nonce settled");
    book.hear("b-dev", &b(), Some(11), None, Some(&echo(vec![theirs], None)), Heard { applied_nothing: false, inserted: false }, t0);
    book.apply_settled("b-dev", &b(), Part::Change, &mut probe, &ours_true, t0);
    assert_eq!(probe.days, vec![day], "a page that applied something settled");
    book.hear("b-dev", &b(), Some(11), None, Some(&echo(vec![theirs], None)), nothing, t0);
    book.apply_settled("b-dev", &b(), Part::Change, &mut probe, &ours_true, t0);
    assert_eq!(probe.days, vec![theirs], "a settled day was compared again");
    let moved = GapDigest { rows_from: None, from: 0, until: 10, days: vec![GapDay { d: 7, n: 1, h: 6 }] };
    let mut again = moved.clone();
    book.apply_settled("b-dev", &b(), Part::Change, &mut again, &moved, t0);
    assert_eq!(again.days, moved.days, "a day whose copy changed stayed settled");
}

/// S2: a gap day settles only when nothing was inserted (M25).
#[test]
fn a_settled_gap_day_needs_nothing_inserted() {
    let t0 = Instant::now();
    let day = GapDay { d: 3, n: 1, h: 1 };
    let theirs = GapDay { d: 3, n: 2, h: 4 };
    let ours = GapDigest { rows_from: None, from: 0, until: 10, days: vec![day] };
    let mut book = DmChangeAsks::default();
    let mut rec = DmSent::new(5, false, false, t0);
    rec.sent_gap = Some(ours.clone());
    rec.our_gap = Some(ours.clone());
    book.record("b-dev", &b(), rec);
    book.hear("b-dev", &b(), Some(5), Some(&echo(vec![theirs], None)), None, Heard { applied_nothing: true, inserted: true }, t0);
    let mut probe = ours.clone();
    book.apply_settled("b-dev", &b(), Part::Gap, &mut probe, &ours, t0);
    assert_eq!(probe.days, vec![day], "a gap day that inserted a row settled");
    book.hear("b-dev", &b(), Some(5), Some(&echo(vec![theirs], None)), None, Heard { applied_nothing: true, inserted: false }, t0);
    book.apply_settled("b-dev", &b(), Part::Gap, &mut probe, &ours, t0);
    assert_eq!(probe.days, vec![theirs]);
}

/// A cut page continues once every asked part echoed, with a fresh nonce, repeating
/// the digest SENT (N6); a chain stops at its cap (M11).
#[test]
fn dm_continuations_repeat_the_sent_digest_and_stop_at_the_chain_cap() {
    let _g = clean();
    let s = open();
    let t0 = Instant::now();
    let sent = GapDigest { rows_from: None, from: 0, until: 10, days: vec![GapDay { d: 1, n: 1, h: 1 }] };
    let mut book = DmChangeAsks::default();
    let mut nonce = 100;
    let mut sent_count = 0;
    for i in 0..(DM_CHAIN_MAX + 3) {
        record_with(&mut book, nonce, sent.clone(), sent.clone(), t0);
        assert!(book.hear("b-dev", &b(), Some(nonce), None, Some(&echo(Vec::new(), Some(RowCursor { ts: i as i64, mid: String::new() }))), Heard::default(), t0));
        let due = dm_sync::due_continuations(&s, &mut book, t0);
        if let Some((device, HavenMessage::DmSyncRequest { changes, changes_after, since_timestamp, ask, .. })) = due.into_iter().next() {
            assert_eq!(device, "b-dev");
            assert_eq!(changes.as_deref(), Some(&sent), "a continuation sent another digest");
            assert_eq!((changes_after.as_deref().map(|c| c.ts), since_timestamp), (Some(i as i64), i64::MAX));
            nonce = ask.expect("a fresh nonce");
            sent_count += 1;
        }
    }
    assert_eq!(sent_count, DM_CHAIN_MAX, "the chain ran past its cap");
}

/// Every RAM table is bounded and fair: a flood from one identity never evicts
/// another's parked work, and entries expire.
#[test]
fn dm_sent_records_parks_and_settles_are_bounded_and_expire() {
    let _g = clean();
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    book.park_ask("honest-dev", "convo-h", ParkedAsk { both: false, sibling: false, at: t0 });
    for i in 0..(crate::node::dm_change_asks::DM_PARKED_MAX + 50) {
        book.park_ask("flood-dev", &format!("convo-{i}"), ParkedAsk { both: false, sibling: false, at: t0 });
    }
    assert!(book.sizes()[2] <= crate::node::dm_change_asks::DM_PARKED_MAX);
    let mut always = |_: &str| true;
    let ready = book.take_ready_asks(&mut always, t0);
    assert!(ready.iter().any(|(d, _, _)| d == "honest-dev"), "a flood evicted another identity's parked ask");
    for i in 0..(crate::node::dm_change_asks::DM_KEYS_MAX + 10) {
        book.record("dev", &format!("c-{i}"), DmSent::new(i as u64, false, false, t0));
    }
    assert!(book.sizes()[3] <= crate::node::dm_change_asks::DM_KEYS_MAX);
    book.prune(t0 + Duration::from_secs(11 * 60));
    assert_eq!(book.sizes()[3], 0, "a sent record outlived its TTL");
}

// ── Landing ─────────────────────────────────────────────────────────────────

/// What B's copy serves A of `mid`.
fn item_from_b(on_b: &MessageStore, mid: &str) -> DmSyncItem {
    let rows = on_b.get_dm_messages_for_sibling(&a(), 0, 50).unwrap();
    crate::node::sync_handler::dm_sync_items(on_b, &rows, &b()).items.into_iter().find(|i| i.mid.as_deref() == Some(mid)).expect("served")
}

fn land(on_a: &MessageStore, items: &[DmSyncItem]) -> dm_sync::Landed {
    dm_sync::land_dm_items(on_a, items, &b(), &a(), true, "b-dev", false)
}

/// A synced removal lands and beats an older add; one with a bad signature or by a
/// third person lands nothing (M4, M5); removals go before adds (M6).
#[test]
fn synced_dm_removals_land_by_their_rules() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - HOUR;
    bobs_on_both(&on_a, &on_b, t, "u-1");
    react(&on_a, &bob(), "u-1", "👍", t + 1);
    let mut item = item_from_b(&on_b, "u-1");
    let mut forged = signed(&bob(), "unreaction", "u-1", "👍", t + 2);
    forged.sig = signed(&bob(), "unreaction", "u-1", "👍", t + 3).sig;
    let third = signed(&carol(), "unreaction", "u-1", "👍", t + 2);
    item.unreacts = vec![forged, third];
    land(&on_a, std::slice::from_ref(&item));
    assert_eq!(reacted(&on_a, "u-1"), vec![("👍".to_string(), b())], "a forged or third-party removal landed");
    item.unreacts = vec![signed(&bob(), "unreaction", "u-1", "👍", t + 2)];
    let landed = land(&on_a, std::slice::from_ref(&item));
    assert!(reacted(&on_a, "u-1").is_empty(), "the removal did not beat the older add");
    assert!(landed.events.iter().any(|e| matches!(e, crate::node::types::NetworkEvent::DmReactionRemoved { .. })));
    // Order: three held, one taken back and a new one added in the same item.
    for (i, e) in ["😀", "😁", "😂"].into_iter().enumerate() {
        react(&on_a, &bob(), "u-1", e, t + 10 + i as i64);
    }
    item.unreacts = vec![signed(&bob(), "unreaction", "u-1", "😂", t + 20)];
    item.reactions = vec![signed(&bob(), "reaction", "u-1", "😃", t + 21)];
    land(&on_a, std::slice::from_ref(&item));
    let held: Vec<String> = reacted(&on_a, "u-1").into_iter().map(|(e, _)| e).collect();
    assert!(held.contains(&"😀".to_string()) && held.contains(&"😃".to_string()) && !held.contains(&"😂".to_string()), "removals did not go first: {held:?}");
}

/// S5b: an item with any stamp past its limit is skipped whole, before its insert (M27).
#[test]
fn a_synced_dm_with_a_future_change_is_not_inserted_half() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - HOUR;
    dm(&on_b, &bob(), &a(), &a(), true, t, "fu-1");
    let mut item = item_from_b(&on_b, "fu-1");
    item.reactions = vec![signed(&bob(), "reaction", "fu-1", "👍", now() + 10 * 24 * HOUR)];
    land(&on_a, &[item]);
    assert!(!on_a.dm_message_exists("fu-1"), "an item with a future change was inserted");
}

/// HOL-SEC-253 on both batch landings (they share `land_dm_items`) and, by source, the
/// live and push paths: an empty or malformed id writes nothing and emits nothing (M33).
#[test]
fn a_dm_with_an_empty_message_id_is_refused_on_every_ingest_path() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    dm(&on_b, &bob(), &a(), &a(), true, now() - HOUR, "em-1");
    for bad in ["", "no spaces allowed"] {
        let mut item = item_from_b(&on_b, "em-1");
        item.mid = Some(bad.to_string());
        let landed = land(&on_a, &[item]);
        assert!(landed.events.is_empty() && landed.new_count == 0, "{bad:?} landed");
    }
    let n: i64 = on_a.conn_for_test().query_row("SELECT COUNT(*) FROM messages", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0);
    let fetch = include_str!("fetch.rs");
    let swarm = include_str!("swarm.rs");
    let cases: [(&str, &str, &str, &str, &str); 4] = [
        ("fetch.rs", fetch, "fn handle_direct_message(", "persist_direct_message(", "if !crate::storage::messages::is_row_message_id(mid.as_deref()) {"),
        ("fetch.rs", fetch, "fn persist_inline_image(", "let _ = store.insert_dm(", "&& crate::storage::messages::is_row_message_id(p.mid.as_deref())"),
        ("swarm.rs", swarm, "Ok(MessageEnvelope::DirectMessage { inner }) => {", "let row = store.insert_dm(", "if !crate::storage::messages::is_row_message_id(mid.as_deref()) {"),
        ("swarm.rs", swarm, "let sentinel_text = format!(\"[file:{fid}]\");", "let inserted = store.insert_dm(", "&& crate::storage::messages::is_row_message_id(mid.as_deref())"),
    ];
    for (file, src, marker, write, gate) in cases {
        let body = &src[src.find(marker).unwrap_or_else(|| panic!("{file}: {marker}"))..];
        let check = body.find(gate).unwrap_or(usize::MAX);
        assert!(check < body.find(write).unwrap(), "{file} {marker}: no id check before the write");
    }
}

/// A landing that applied nothing reports so; one that moved a key does not.
#[test]
fn a_dm_landing_reports_whether_it_applied_anything() {
    let _g = clean();
    let (on_a, on_b) = (open(), open());
    let t = now() - HOUR;
    bobs_on_both(&on_a, &on_b, t, "ap-1");
    let item = item_from_b(&on_b, "ap-1");
    assert!(land(&on_a, std::slice::from_ref(&item)).heard.applied_nothing, "an unchanged re-serve applied something");
    react(&on_b, &bob(), "ap-1", "👍", t + 1);
    let item = item_from_b(&on_b, "ap-1");
    assert!(!land(&on_a, std::slice::from_ref(&item)).heard.applied_nothing, "a new reaction applied nothing");
    assert!(land(&on_a, &[item]).heard.applied_nothing);
}

/// HOL-SEC-255 (DM twin): a page padded with reactions costs at most its verify budget,
/// one item keeps at most its cap, and the cap runs before the landing.
#[test]
fn a_dm_page_padding_reactions_costs_at_most_its_verify_budget() {
    use crate::node::sync_handler::{ITEM_REACTIONS_MAX, PAGE_VERIFY_BUDGET};
    let one = |i: usize| SyncReactionItem { e: "x".into(), p: format!("p{i}"), ts: 1, sig: None, pk: None, dev: None };
    let mut item: DmSyncItem = serde_json::from_str(r#"{"t":"","ts":0,"mine":false}"#).unwrap();
    item.reactions = (0..ITEM_REACTIONS_MAX + 100).map(one).collect();
    item.unreacts = (0..500).map(one).collect();
    let mut items = vec![item.clone()];
    assert!(dm_sync::cap_dm_page_changes(&mut items));
    assert!(items[0].reactions.len() <= ITEM_REACTIONS_MAX, "an item kept {} reactions", items[0].reactions.len());
    assert!(items[0].unreacts.len() <= 2 * crate::storage::messages::DM_UNREACTS_PER_PARTY);
    let mut page: Vec<DmSyncItem> = (0..10).map(|_| item.clone()).collect();
    dm_sync::cap_dm_page_changes(&mut page);
    let checks: usize = page.len() + page.iter().map(|i| i.reactions.len() + i.unreacts.len()).sum::<usize>();
    assert!(checks <= PAGE_VERIFY_BUDGET, "a page costs {checks} checks");
    let src = include_str!("dm_sync.rs");
    for f in ["pub(crate) async fn receive_friend_batch(", "pub(crate) async fn receive_sibling_batch("] {
        let body = &src[src.find(f).unwrap()..];
        assert!(body.find("cap_dm_page_changes(").unwrap() < body.find("land_dm_items(").unwrap(), "{f}: the cap runs after the landing");
    }
}

/// HOL-SEC-255 (DM twin): a responder packs a DM page under the receiver's verify
/// budget counting removals too, so an honest page of busy rows is never trimmed.
#[test]
fn an_honest_dm_page_with_removals_fits_the_receivers_budget() {
    use crate::node::sync_handler::{fit_page, PAGE_VERIFY_BUDGET, SYNC_PAGE_WIRE_BYTES};
    let one = |i: usize| SyncReactionItem { e: "x".into(), p: format!("p{}", i % 2), ts: i as i64, sig: None, pk: None, dev: None };
    let mut item: DmSyncItem = serde_json::from_str(r#"{"t":"","ts":0,"mine":false}"#).unwrap();
    item.reactions = (0..2 * crate::storage::messages::REACTIONS_PER_REACTOR).map(one).collect();
    item.unreacts = (0..2 * crate::storage::messages::DM_UNREACTS_PER_PARTY).map(one).collect();
    let mut page: Vec<DmSyncItem> = (0..200).map(|i| DmSyncItem { ts: i, ..item.clone() }).collect();
    assert!(fit_page(&mut page, SYNC_PAGE_WIRE_BYTES, false), "the page needed no cut");
    let checks: usize = page.iter().map(|i| 1 + i.reactions.len() + i.unreacts.len()).sum();
    assert!(checks <= PAGE_VERIFY_BUDGET, "a packed page costs {checks} checks");
    assert!(!dm_sync::cap_dm_page_changes(&mut page), "the receiver trimmed an honest page");
}

// ── Fix round (review F1-F7) ─────────────────────────────────────────────────

fn days(range: std::ops::Range<i64>) -> Vec<GapDay> {
    range.map(|d| GapDay { d, n: 1, h: d as u64 }).collect()
}

fn digest_of(days: Vec<GapDay>) -> GapDigest {
    GapDigest { rows_from: None, from: 0, until: 200 * 24 * HOUR, days }
}

/// F1: only days of the digest we SENT for that part settle; an echo naming more days
/// than any digest spans settles nothing; a part we sent no digest for settles nothing.
#[test]
fn an_echo_settles_only_days_of_the_digest_we_sent() {
    let _g = clean();
    let t0 = Instant::now();
    let nothing = Heard { applied_nothing: true, inserted: false };
    let mut book = DmChangeAsks::default();
    let sent = digest_of(vec![GapDay { d: 7, n: 1, h: 5 }]);
    record_with(&mut book, 1, sent.clone(), sent.clone(), t0);
    let theirs = |d: i64| GapDay { d, n: 1, h: 99 };
    book.hear("b-dev", &b(), Some(1), Some(&echo(vec![theirs(7)], None)), Some(&echo(vec![theirs(7), theirs(8), theirs(9), theirs(7)], None)), nothing, t0);
    assert_eq!(book.sizes()[4], 1, "a day we never sent settled (or a gap day with no gap digest sent)");
    let wide = digest_of(days(0..40));
    record_with(&mut book, 2, wide.clone(), wide.clone(), t0);
    let long: Vec<GapDay> = (0..40).map(theirs).collect();
    book.hear("b-dev", &b(), Some(2), None, Some(&echo(long, None)), nothing, t0);
    assert_eq!(book.sizes()[4], 1, "an echo longer than any digest settled days");
}

/// F1: a (device, conversation) keeps at most a full digest of each part, and a full
/// book drops the heaviest identity's first-settled conversation, never another's.
#[test]
fn settled_days_are_bounded_per_conversation_and_a_flood_evicts_only_its_own() {
    use crate::node::dm_change_asks::{DM_SETTLED_MAX, DM_SETTLED_PER_CONVO, ECHO_DAYS_MAX};
    let _g = clean();
    let t0 = Instant::now();
    let nothing = Heard { applied_nothing: true, inserted: false };
    let mut book = DmChangeAsks::default();
    let settle = |book: &mut DmChangeAsks, device: &str, convo: &str, nonce: u64, d: std::ops::Range<i64>, at: Instant| {
        let sent = digest_of(days(d.clone()));
        let mut rec = DmSent::new(nonce, false, false, at);
        rec.sent_changes = Some(sent.clone());
        rec.our_changes = Some(sent.clone());
        book.record(device, convo, rec);
        book.hear(device, convo, Some(nonce), None, Some(&echo(sent.days.iter().map(|e| GapDay { h: e.h + 1, ..*e }).collect(), None)), nothing, at);
    };
    let w = ECHO_DAYS_MAX as i64;
    for (i, start) in [0, w, 2 * w].into_iter().enumerate() {
        settle(&mut book, "x-dev", "x", i as u64 + 1, start..start + w, t0);
    }
    assert!(book.sizes()[4] <= DM_SETTLED_PER_CONVO, "one conversation kept {} settled days", book.sizes()[4]);
    let x_held = book.sizes()[4];
    // A flood after it: one identity fills the book across many conversations. X's days
    // are the oldest, so neither age nor size alone may pick them.
    for i in 0..(DM_SETTLED_MAX / ECHO_DAYS_MAX + 4) {
        settle(&mut book, "flood-dev", &format!("f-{i}"), 100 + i as u64, 0..w, t0 + Duration::from_secs(1 + i as u64));
    }
    assert!(book.sizes()[4] <= DM_SETTLED_MAX, "the book holds {}", book.sizes()[4]);
    let ours = digest_of(days(2 * w..3 * w));
    let mut probe = ours.clone();
    book.apply_settled("x-dev", "x", Part::Change, &mut probe, &ours, t0 + Duration::from_secs(600));
    assert!(probe.days.iter().all(|d| d.h == d.d as u64 + 1), "a flood evicted another identity's settled days");
    assert!(x_held > 0);
}

/// F2 source guard: no store read runs inside the DM book's lock, and the sibling ask,
/// both answers, the routine asks and the tick's work run off the event loop.
#[test]
fn dm_compare_store_reads_never_run_inside_the_book() {
    fn bodies<'a>(src: &'a str, opener: &str) -> Vec<&'a str> {
        let bytes = src.as_bytes();
        src.match_indices(opener)
            .map(|(i, _)| {
                let start = i + opener.len();
                let (mut depth, mut j, mut in_str) = (1usize, start, false);
                while j < bytes.len() && depth > 0 {
                    match (in_str, bytes[j]) {
                        (true, b'\\') => j += 1,
                        (true, b'"') => in_str = false,
                        (false, b'"') => in_str = true,
                        (false, b'(') => depth += 1,
                        (false, b')') => depth -= 1,
                        _ => {}
                    }
                    j += 1;
                }
                &src[start..j]
            })
            .collect()
    }
    let dm = include_str!("dm_sync.rs");
    let swarm = include_str!("swarm.rs");
    let crypto = include_str!("crypto_handler.rs");
    let sync = include_str!("sync_handler.rs");
    let mut steps = 0;
    for (file, src, opener) in [
        ("dm_sync.rs", dm, ".with(|"),
        ("dm_sync.rs", dm, "dm_change_asks::with("),
        ("swarm.rs", swarm, "dm_change_asks::with("),
        ("crypto_handler.rs", crypto, "dm_change_asks::with("),
        ("sync_handler.rs", sync, "dm_change_asks::with("),
    ] {
        for body in bodies(src, opener) {
            steps += 1;
            for banned in ["store", "lease(", "dm_sync::", "spawn_blocking"] {
                assert!(!body.contains(banned), "{file}: a book step names {banned:?}: {}", &body[..body.len().min(200)]);
            }
        }
    }
    assert!(steps >= 12, "the book steps moved ({steps}): review this guard");
    let book = include_str!("dm_change_asks.rs");
    assert!(!book.contains("MessageStore") && !book.contains("store."), "the book reads the store");
    for f in ["dm_sync::dm_sync_request(", "dm_sync::answer_friend(", "dm_sync::answer_sibling(", "dm_sync::dm_sibling_sync_request(&store, asks"] {
        assert!(!swarm.contains(f), "swarm.rs runs {f} on the event loop");
    }
    assert_eq!(swarm.matches("dm_sync::dm_sync_request_off_loop(").count(), 4, "the routine ask sites changed: review them");
    let sib = &crypto[crypto.find("pub(crate) fn request_sibling_dm_backfill(").unwrap()..];
    let sib = &sib[..sib[1..].find("\npub(crate) fn ").unwrap()];
    assert!(sib.contains("rt.spawn_blocking(build)"), "the sibling ask's digests run on the event loop");
    let parked = &dm[dm.find("pub(crate) async fn run_parked(").unwrap()..];
    assert!(parked.contains("tokio::task::spawn_blocking(move ||"), "the tick's compare work runs on the event loop");
}

/// F7: an item whose row did not land (a channel post holds its id) writes no file card
/// and announces none.
#[test]
fn a_dm_item_whose_row_did_not_land_writes_no_file_card() {
    use crate::node::file_commit::{file_id_for, sha256_hex, FileCommit};
    let _g = clean();
    let on_b = open();
    let t = now() - HOUR;
    let mid = "fc-1";
    let plain = b"the file";
    let sha = sha256_hex(plain);
    let fid = file_id_for(&FileCommit { author: &b(), mid, size: plain.len() as u64, sha256: &sha, name: "f.txt", ext: "txt", vthumb: None });
    let text = format!("[file:{fid}]");
    let extras = SignedExtras { mid: Some(mid), file_id: Some(&fid), order_us: Some(t * 1000), ..Default::default() };
    let (sig, pk) = sign_message_versioned(&bob(), &pk_b64(&bob()), "dm", &a(), &b(), t, &extras, &text);
    assert!(on_b.insert(&a(), &text, true, t, sig.as_deref(), pk.as_deref(), Some(mid), None, Some(&fid), Some(t * 1000), None, RowV4::NONE).unwrap() > 0);
    let mut item = item_from_b(&on_b, mid);
    item.file_meta = Some(serde_json::from_value(serde_json::json!({
        "fid": fid, "name": "f.txt", "ext": "txt", "mime": "text/plain", "size": plain.len(), "img": false,
        "mid": mid, "ts": t, "sender": b(), "sha256": sha,
    })).unwrap());
    let header = |events: &[crate::node::types::NetworkEvent]| events.iter().any(|e| matches!(e, crate::node::types::NetworkEvent::FileHeaderReceived { .. }));
    let clean_a = open();
    let landed = land(&clean_a, std::slice::from_ref(&item));
    assert!(clean_a.get_file_metadata(&fid).unwrap().is_some() && header(&landed.events), "precondition: the item's card lands with its row");
    let on_a = open();
    channel_post(&on_a, mid, t - 1);
    let landed = land(&on_a, &[item]);
    assert!(!on_a.dm_message_exists(mid), "precondition: the row was refused");
    assert!(on_a.get_file_metadata(&fid).unwrap().is_none(), "a refused row's file card was written");
    assert!(!header(&landed.events), "a refused row's file card was announced");
}

/// F3 (sibling arm): a sibling page that wrote a row is announced even while more pages
/// follow, since the next page may never come.
#[tokio::test]
#[allow(clippy::await_holding_lock)]
async fn rows_a_sibling_page_inserted_are_announced_while_it_pages_on() {
    let _g = clean();
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("a.db").to_string_lossy().to_string();
    let pass = "ab".repeat(32);
    drop(MessageStore::open(&path, &pass).unwrap());
    let on_b = open();
    dm(&on_b, &bob(), &a(), &a(), true, now() - HOUR, "sp-1");
    let mut item = item_from_b(&on_b, "sp-1");
    item.mine = false;
    crate::node::resolver::seed_self(&a(), &["sib-dev".to_string()]);
    let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(64);
    let (ws_cmd_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
    let mut sent_map = HashMap::new();
    // The sibling answers our backfill ask.
    crate::node::dm_change_asks::with(&path, |book| book.grant_sibling("sib-dev", Instant::now()));
    dm_sync::receive_sibling_batch(&event_tx, &ws_cmd_tx, &mut sent_map, &path, &pass, "sib-dev", &a(), b(), vec![item], Some(true), (None, None), None, Default::default()).await;
    assert!(MessageStore::open(&path, &pass).unwrap().dm_message_exists("sp-1"), "precondition: the sibling page inserted its row");
    let mut completed = false;
    while let Ok(ev) = event_rx.try_recv() {
        completed |= matches!(ev, crate::node::types::NetworkEvent::DmSyncCompleted { .. });
    }
    assert!(completed, "a row a sibling page inserted was not announced while it paged on");
}

// ── Every (device, conversation) table: bounded, fair by identity ────────────

/// Honest `h-dev` writes first (the oldest key), then `flood-dev` writes `n` keys.
fn flood(book: &mut DmChangeAsks, n: usize, mut write: impl FnMut(&mut DmChangeAsks, &str, &str)) {
    write(book, "h-dev", "h");
    for i in 0..n {
        write(book, "flood-dev", &format!("f-{i}"));
    }
}

/// The responder's compare budget: a flood keeps the honest asker's count.
#[test]
fn the_compare_budget_evicts_only_the_flooding_identity() {
    use crate::node::dm_change_asks::DM_KEYS_MAX;
    let _g = clean();
    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    for _ in 0..DM_COMPARE_BUDGET {
        assert!(book.allow("h-dev", "h", t0));
    }
    flood(&mut book, DM_KEYS_MAX + 50, |b, d, c| {
        b.allow(d, c, t0);
    });
    assert!(book.sizes()[0] <= DM_KEYS_MAX, "the budget map holds {}", book.sizes()[0]);
    assert!(!book.allow("h-dev", "h", t0), "a flood evicted another identity's budget");
}

/// Fresh identities (one key each) displace one another, never an identity that came
/// before them, and leave nothing behind.
#[test]
fn fresh_identities_flooding_a_table_displace_one_another() {
    use crate::node::dm_change_asks::DM_KEYS_MAX;
    let _g = clean();
    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    for _ in 0..DM_COMPARE_BUDGET {
        book.allow("h-dev", "h", t0);
    }
    for i in 0..(2 * DM_KEYS_MAX) {
        let d = format!("s-{i:05}");
        book.allow(&d, &d, t0);
    }
    assert!(book.sizes()[0] <= DM_KEYS_MAX);
    assert!(book.budget_identities_for_test() <= DM_KEYS_MAX, "identities gone keep their bookkeeping");
    assert!(!book.allow("h-dev", "h", t0), "fresh identities evicted one that came before them");
}

/// The asker's chain counts: a flood keeps the honest chain's count.
#[test]
fn the_chain_counts_evict_only_the_flooding_identity() {
    use crate::node::dm_change_asks::DM_KEYS_MAX;
    let _g = clean();
    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    for _ in 0..DM_CHAIN_MAX {
        assert!(book.change_only_allowed("h-dev", "h", t0));
    }
    flood(&mut book, DM_KEYS_MAX + 50, |b, d, c| {
        b.change_only_allowed(d, c, t0);
    });
    assert!(book.sizes()[5] <= DM_KEYS_MAX, "the chain map holds {}", book.sizes()[5]);
    assert!(!book.change_only_allowed("h-dev", "h", t0), "a flood evicted another identity's chain count");
}

/// The responder's parked answers: a flood keeps the honest one.
#[test]
fn parked_answers_evict_only_the_flooding_identity() {
    use crate::node::dm_change_asks::{ParkedAnswer, DM_PARKED_MAX};
    let _g = clean();
    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    let parked = || ParkedAnswer { changes: digest_of(Vec::new()), changes_after: None, ask: Some(1), sibling: false, at: t0 };
    flood(&mut book, DM_PARKED_MAX + 50, |b, d, c| b.park_answer(d, c, parked()));
    assert!(book.sizes()[1] <= DM_PARKED_MAX, "the parked answers hold {}", book.sizes()[1]);
    let mut always = |_: &str| true;
    let ready = book.take_ready_answers(&mut always, t0);
    assert!(ready.iter().any(|(d, _, _)| d == "h-dev"), "a flood evicted another identity's parked answer");
}

/// The asker's sent records: a flood keeps the honest record, and the flooder loses its
/// FIRST-written keys, never its newest.
#[test]
fn sent_records_evict_the_flooding_identitys_oldest() {
    use crate::node::dm_change_asks::DM_KEYS_MAX;
    let _g = clean();
    let t0 = Instant::now();
    let mut book = DmChangeAsks::default();
    let n = DM_KEYS_MAX + 50;
    flood(&mut book, n, |b, d, c| b.record(d, c, DmSent::new(1, false, false, t0)));
    assert!(book.sizes()[3] <= DM_KEYS_MAX, "the sent records hold {}", book.sizes()[3]);
    assert!(book.record_of("h-dev", "h").is_some(), "a flood evicted another identity's record");
    assert!(book.record_of("flood-dev", &format!("f-{}", n - 1)).is_some(), "the flooder's newest record was evicted");
    assert!(book.record_of("flood-dev", "f-0").is_none(), "the flooder's oldest record outlived its newest");
}

// ── Hostile review (rev247): proofs ─────────────────────────────────────────
mod rev247 {
    use super::*;

    /// R1: an item skipped for a stamp past our limit applied nothing, yet it is no "nothing
    /// to apply": the page must not settle its day (the skip says a later sync takes it).
    #[test]
    fn rev_a_page_whose_item_was_skipped_for_a_future_stamp_does_not_settle() {
        let _g = clean();
        let (on_a, on_b) = (open(), open());
        let t = now() - HOUR;
        bobs_on_both(&on_a, &on_b, t, "rf-1");
        let mut item = item_from_b(&on_b, "rf-1");
        item.reactions = vec![signed(&bob(), "reaction", "rf-1", "👍", now() + 2 * HOUR)];
        let landed = land(&on_a, &[item]);
        assert!(!landed.heard.applied_nothing, "a page that skipped an item for its stamp reports it applied nothing: its days settle for 6 h");
    }

    /// R2: a change page whose first CHANGE_PAGE_ROWS rows all rode the gap page of the
    /// same answer echoes no cursor: the chain ends with change rows unserved.
    #[test]
    fn rev_a_change_page_emptied_by_the_gap_page_still_names_its_cursor() {
        let _g = clean();
        let (on_a, on_b) = (open(), open());
        let t = now() - 3 * HOUR;
        // Rows B lacks: alice's, each reacted by alice on A, oldest.
        for i in 0..(crate::storage::messages::CHANGE_PAGE_ROWS + 1) {
            let mid = format!("gp-{i:04}");
            dm(&on_a, &alice(), &b(), &b(), true, t + i as i64, &mid);
            react(&on_a, &alice(), &mid, "👍", t + 500 + i as i64);
        }
        // A row both hold whose reaction B missed, newer than every gap row.
        bobs_on_both(&on_a, &on_b, t + 1_000, "late-1");
        react(&on_a, &alice(), "late-1", "👍", t + 1_001);
        // B holds A's newest, so its anchor sits near now and the rows above are behind it.
        dm(&on_a, &alice(), &b(), &b(), true, now() - 2 * MIN, "tail-1");
        dm(&on_b, &alice(), &b(), &a(), false, now() - 2 * MIN, "tail-1");
        on_a.ready_dm_change_keys_for_test(&a());
        on_b.ready_dm_change_keys_for_test(&b());
        crate::node::resolver::update("b-dev", &b());
        let req = ask_from(&on_b, &mut DmChangeAsks::default(), false);
        assert!(req.gap.is_some() && req.changes.is_some(), "precondition: B sent both digests");
        let answer = dm_sync::answer_friend(&on_a, &mut DmChangeAsks::default(), "b-dev", &a(), &req, Instant::now());
        let served: Vec<String> = pages_items(&answer.pages).into_iter().flat_map(|(m, _, _)| m).collect();
        let (_, echo) = change_page(&answer.pages).expect("a change page");
        assert!(
            served.contains(&"late-1".to_string()) || echo.more.is_some(),
            "late-1 was not served and the change echo names no cursor: the chain ends ({} served)",
            served.len()
        );
    }

    /// R3: an echo is the responder's word: its days are settled without checking that we
    /// sent them, so one friend's page fills the 4,096-entry settle table and evicts the
    /// days other responders settled.
    #[test]
    fn rev_an_echo_settles_only_days_we_compared_and_never_evicts_another_responder() {
        let _g = clean();
        let t0 = Instant::now();
        let nothing = Heard { applied_nothing: true, inserted: false };
        let mut book = DmChangeAsks::default();
        // Responder X settles day 7 with us.
        let ours = GapDigest { rows_from: None, from: 0, until: 10 * (24 * HOUR), days: vec![GapDay { d: 7, n: 1, h: 5 }] };
        let mut rec = DmSent::new(1, false, false, t0);
        rec.sent_changes = Some(ours.clone());
        rec.our_changes = Some(ours.clone());
        book.record("x-dev", "x", rec);
        book.hear("x-dev", "x", Some(1), None, Some(&echo(vec![GapDay { d: 7, n: 1, h: 9 }], None)), nothing, t0);
        let mut probe = ours.clone();
        book.apply_settled("x-dev", "x", Part::Change, &mut probe, &ours, t0);
        assert_eq!(probe.days[0].h, 9, "precondition: X's day settled");
        // Responder Y answers one ask of ours (one day sent) with an echo naming 60,000 days.
        let mut rec = DmSent::new(2, false, false, t0);
        rec.sent_changes = Some(ours.clone());
        rec.our_changes = Some(ours.clone());
        book.record("y-dev", "y", rec);
        let flood: Vec<GapDay> = (0..60_000).map(|d| GapDay { d: 1_000 + d, n: 1, h: 1 }).collect();
        let started = Instant::now();
        book.hear("y-dev", "y", Some(2), None, Some(&echo(flood, None)), nothing, t0 + Duration::from_secs(1));
        let took = started.elapsed();
        let mut probe = ours.clone();
        book.apply_settled("x-dev", "x", Part::Change, &mut probe, &ours, t0 + Duration::from_secs(1));
        assert!(
            book.sizes()[4] <= 2 && probe.days[0].h == 9,
            "one echo stored {} settles in {took:?} (event loop) and evicted X's settled day: {:?}",
            book.sizes()[4], probe.days
        );
    }

    /// R4: a page that parks a continuation emits no DmSyncCompleted; when the chain then
    /// stops (here its cap; also a responder gone or over budget), the rows the page
    /// inserted are never announced: Dart reloads the thread only on DmSyncCompleted.
    #[tokio::test]
    #[allow(clippy::await_holding_lock)]
    async fn rev_rows_a_page_inserted_are_announced_when_its_chain_stops() {
        let _g = clean();
        let dir = crate::test_tmp::tempdir().unwrap();
        let path = dir.path().join("a.db").to_string_lossy().to_string();
        let pass = "ab".repeat(32);
        let on_b = open();
        dm(&on_b, &bob(), &a(), &a(), true, now() - HOUR, "cp-1");
        let item = item_from_b(&on_b, "cp-1");
        crate::node::resolver::update("b-dev", &b());
        // The chain to b-dev already ran its DM_CHAIN_MAX continuations this window.
        let t0 = Instant::now();
        let store_a = MessageStore::open(&path, &pass).unwrap();
        let sent = GapDigest { rows_from: None, from: 0, until: 10, days: vec![GapDay { d: 1, n: 1, h: 1 }] };
        let mut nonce = 100;
        for i in 0..DM_CHAIN_MAX {
            crate::node::dm_change_asks::with(&path, |book| {
                let mut rec = DmSent::new(nonce, false, false, t0);
                rec.sent_changes = Some(sent.clone());
                rec.our_changes = Some(sent.clone());
                book.record("b-dev", &b(), rec);
                book.hear("b-dev", &b(), Some(nonce), None, Some(&echo(Vec::new(), Some(RowCursor { ts: i as i64, mid: String::new() }))), Heard::default(), t0);
            });
            let due = crate::node::dm_change_asks::with(&path, |book| dm_sync::due_continuations(&store_a, book, Instant::now()));
            if let Some((_, HavenMessage::DmSyncRequest { ask, .. })) = due.into_iter().next() {
                nonce = ask.unwrap();
            }
        }
        drop(store_a);
        let (event_tx, mut event_rx) = tokio::sync::mpsc::channel(64);
        let (ws_cmd_tx, _ws_rx) = tokio::sync::mpsc::unbounded_channel();
        let mut sent_map = HashMap::new();
        let page_echo = Some(Box::new(echo(Vec::new(), Some(RowCursor { ts: 99, mid: String::new() }))));
        dm_sync::receive_friend_batch(&event_tx, &ws_cmd_tx, &mut sent_map, &path, &pass, "b-dev", &a(), vec![item], None, (None, page_echo), Some(nonce), Default::default()).await;
        let store_a = MessageStore::open(&path, &pass).unwrap();
        assert!(store_a.dm_message_exists("cp-1"), "precondition: the page inserted its row");
        let due = crate::node::dm_change_asks::with(&path, |book| dm_sync::due_continuations(&store_a, book, Instant::now() + Duration::from_secs(5)));
        assert!(due.is_empty(), "precondition: the chain is at its cap, nothing continues");
        let mut completed = false;
        while let Ok(ev) = event_rx.try_recv() {
            completed |= matches!(ev, crate::node::types::NetworkEvent::DmSyncCompleted { .. });
        }
        assert!(completed, "a row inserted by a page whose chain then stopped was never announced (no DmSyncCompleted)");
    }

    /// R5 (measure): the asker's routine change digest and the responder's change part, both
    /// run synchronously on the swarm event loop (and under the process-global book lock),
    /// at the scan cap.
    #[test]
    #[ignore = "measurement: panics on purpose to print its numbers"]
    fn rev_measure_dm_change_digest_cost_at_the_scan_cap() {
        let _g = clean();
        let s = open();
        let n = crate::storage::messages::CHANGE_SCAN_MAX + 5_000;
        let base = now() - 20 * 24 * HOUR;
        let me = a();
        let them = b();
        s.begin_transaction().unwrap();
        {
            let conn = s.conn_for_test();
            for i in 0..n {
                let ts = base + (i as i64) * 60_000;
                let mid = format!("sc-{i:06}");
                conn.execute(
                    "INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id, order_us) VALUES (?1, 'x', ?2, ?3, ?4, ?5)",
                    rusqlite::params![&them, (i % 2) as i64, ts, &mid, ts * 1000],
                ).unwrap();
                conn.execute(
                    "INSERT INTO message_reactions (message_id, emoji, peer_id, added_at) VALUES (?1, '👍', ?2, ?3)",
                    rusqlite::params![&mid, &me, ts + 1],
                ).unwrap();
            }
        }
        s.commit_transaction().unwrap();
        let t = Instant::now();
        s.ready_dm_change_keys_for_test(&me);
        let ready_took = t.elapsed();
        crate::node::resolver::update("b-dev", &them);
        let mut book = DmChangeAsks::default();
        let t = Instant::now();
        let ask = dm_sync::dm_sync_request(&s, &mut book, "b-dev", &them, false, Instant::now());
        let ask_took = t.elapsed();
        let Some(HavenMessage::DmSyncRequest { changes, .. }) = &ask else { panic!() };
        assert!(changes.is_some(), "precondition: a change digest");
        let until = now();
        let from = (until - 30 * 24 * HOUR).div_euclid(24 * HOUR) * 24 * HOUR;
        let fake = GapDigest { rows_from: None, from, until, days: (from / (24 * HOUR)..=until / (24 * HOUR)).map(|d| GapDay { d, n: 1, h: 1 }).collect() };
        let req = FriendAsk { since: i64::MAX, both: false, gap: None, changes: Some(fake), changes_after: None, gap_after: None, ask: Some(7), newest_first: false, limit: None, until: None, refs: Vec::new() };
        let t = Instant::now();
        let answer = dm_sync::answer_friend(&s, &mut DmChangeAsks::default(), "b-dev", &me, &req, Instant::now());
        let answer_took = t.elapsed();
        panic!(
            "MEASURE rows={n} ready={ready_took:?} routine_ask={ask_took:?} change_answer={answer_took:?} pages={}",
            answer.pages.len()
        );
    }
}

// x2-flaky
/// x2-flaky F3: parked change-only compares to one sibling leave as ONE ask per
/// `DM_SIBLING_COMPARE_MAX` conversations (each ask names every held conversation), a
/// friend's as its own ask, every conversation compared exactly once.
#[test]
fn parked_sibling_compares_leave_as_one_ask_per_device() {
    let _g = clean();
    let s = open();
    const N: usize = crate::node::dm_change_asks::DM_SIBLING_COMPARE_MAX + 2;
    let peers: Vec<NativeKeypair> = (0..N).map(|i| NativeKeypair::from_secret_bytes(&[0x40u8.wrapping_add(i as u8); 32])).collect();
    let t = now() - HOUR;
    for (i, kp) in peers.iter().enumerate() {
        let mid = format!("x2b-{i}");
        dm(&s, kp, &a(), &kp.peer_id(), false, t + i as i64, &mid);
        react(&s, kp, &mid, "👍", t + i as i64 + 1);
    }
    s.ready_dm_change_keys_for_test(&a());
    let mut book = DmChangeAsks::default();
    let t0 = Instant::now();
    for kp in &peers {
        book.park_ask("sib-dev", &kp.peer_id(), ParkedAsk { both: true, sibling: true, at: t0 });
    }
    book.park_ask("friend-dev", &peers[0].peer_id(), ParkedAsk { both: true, sibling: false, at: t0 });
    let sent = dm_sync::ready_asks(&s, &mut book, t0);
    let sibling: Vec<&HavenMessage> = sent.iter().filter(|(d, _)| d == "sib-dev").map(|(_, m)| m).collect();
    assert_eq!(sibling.len(), 2, "one sibling ask per {} conversations", crate::node::dm_change_asks::DM_SIBLING_COMPARE_MAX);
    let mut compared: Vec<String> = Vec::new();
    let mut nonces = Vec::new();
    for msg in sibling {
        let HavenMessage::DmSiblingSyncRequest { per_convo_since, changes, changes_after, ask, .. } = msg else { panic!("not a sibling ask") };
        assert_eq!(per_convo_since.len(), N, "the held-conversation list rides each ask once");
        let mut keys: Vec<&String> = changes.keys().collect();
        let mut after: Vec<&String> = changes_after.keys().collect();
        keys.sort();
        after.sort();
        assert_eq!(keys, after, "every compare is a chain's start");
        compared.extend(changes.keys().cloned());
        nonces.push(ask.expect("a nonce"));
    }
    compared.sort();
    let mut all: Vec<String> = peers.iter().map(NativeKeypair::peer_id).collect();
    all.sort();
    assert_eq!(compared, all, "every conversation compared once");
    assert_ne!(nonces[0], nonces[1], "each ask its own nonce");
    for convo in &all {
        let rec = book.record_of("sib-dev", convo).expect("a record");
        assert!(nonces.contains(&rec.nonce), "a conversation recorded under the ask that carries it");
    }
    let friend: Vec<&HavenMessage> = sent.iter().filter(|(d, _)| d == "friend-dev").map(|(_, m)| m).collect();
    assert!(matches!(friend.as_slice(), [HavenMessage::DmSyncRequest { changes: Some(_), .. }]), "the friend's compare is its own ask");
}
