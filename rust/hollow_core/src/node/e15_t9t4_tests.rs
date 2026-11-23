//! e15-t9t4: the shared change-store rules (HOL-SEC-246's emoji choke point, the stamp
//! limits, three latest win, removal dedup, edit-back) and the synced removals
//! (`SyncMessageItem::unreacts`) that HOL-SEC-245's catch-up serves.

use std::collections::HashMap;

use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message, sign_message_versioned, SignedExtras};
use crate::node::sync_handler::{channel_items, ingest_synced_channel_item_judged};
use crate::node::types::{SyncMessageItem, SyncReactionItem};
use crate::storage::messages::{AddOutcome, StampLimit};
use crate::storage::MessageStore;

const SID: &str = "t9srv";
const CID: &str = "t9srv-general";
const MIN: i64 = 60 * 1000;
const DAY: i64 = 24 * 60 * MIN;

fn author() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x5au8; 32])
}

fn reactor() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x6bu8; 32])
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

fn file_db() -> (crate::test_tmp::TestDir, String, String) {
    let tmp = crate::test_tmp::tempdir().unwrap();
    let path = tmp.path().join("t9.db").to_string_lossy().into_owned();
    (tmp, path, "ab".repeat(32))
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
    store
        .insert_channel_message(SID, CID, &kp.peer_id(), text, false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("plant post");
}

/// The held post as any member's page serves it, with `reactions` and `unreacts`.
fn item_of(store: &MessageStore, mid: &str, reactions: Vec<SyncReactionItem>, unreacts: Vec<SyncReactionItem>) -> SyncMessageItem {
    let held = store.get_channel_message_sig_row(mid).expect("held row");
    let kp = author();
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: held.order_us, lp_digest: None, album: None, blob_pin: None, ext: None };
    let (isig, ipk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{CID}"), &kp.peer_id(), held.timestamp, &extras, &held.text);
    let mut item: SyncMessageItem = serde_json::from_value(serde_json::json!({ "s": kp.peer_id(), "t": held.text, "ts": held.timestamp })).unwrap();
    (item.sig, item.pk, item.mid, item.order_us) = (isig, ipk, Some(mid.into()), held.order_us);
    item.reactions = reactions;
    item.unreacts = unreacts;
    item
}

fn signed_react(kp: &NativeKeypair, kind: &str, mid: &str, emoji: &str, ts: i64, p: &str) -> SyncReactionItem {
    let (sig, pk) = sign_message(kp, &pk_b64(kp), &format!("{kind}:{mid}:{emoji}:{ts}"));
    SyncReactionItem { e: emoji.into(), p: p.into(), ts, sig, pk, dev: None }
}

fn land(store: &MessageStore, item: &SyncMessageItem) -> Vec<crate::node::types::NetworkEvent> {
    let mut pk_cache = HashMap::new();
    let (_, events, accepted) = ingest_synced_channel_item_judged(store, SID, CID, item, &me(), &mut pk_cache);
    assert!(accepted, "precondition: the item itself verifies");
    events
}

fn reactions(store: &MessageStore, mid: &str) -> Vec<(String, String, i64)> {
    let mut r = store.load_reactions_for_messages(&[mid.to_string()]).unwrap().remove(mid).unwrap_or_default();
    r.sort();
    r
}

fn removal_rows(store: &MessageStore, mid: &str) -> i64 {
    store.conn_for_test().query_row("SELECT COUNT(*) FROM reaction_removals WHERE message_id = ?1", [mid], |r| r.get(0)).unwrap()
}

fn stored() -> StampLimit {
    StampLimit::stored_now()
}

// ── HOL-SEC-246: the store is the one emoji choke point ────────────────────────────

/// From rev2_a_synced_reaction_skips_the_emoji_choke_point (RED on cloud-build, rev2.log:
/// 4,000 bytes landed by sync). Every path: store add and remove, channel and DM rows,
/// a synced channel add, a synced removal, a synced DM add, the live channel removal.
#[tokio::test]
async fn an_invalid_emoji_is_refused_by_the_store() {
    let junk = "x".repeat(4_000);
    assert!(!crate::node::emotes::valid_reaction_emoji(&junk), "precondition: the live arms refuse it");
    let t = now();

    // The store itself, for a channel row and a DM row.
    let m = open();
    post(&m, t - 60 * MIN, "t9-q", "a post");
    assert_eq!(m.add_reaction("t9-q", &junk, "bob", t - MIN, None, None, stored()), Ok(AddOutcome::Refused));
    assert_eq!(m.remove_reaction("t9-q", &junk, "bob", t - MIN, None, None, None, stored()), Ok(false));
    assert_eq!(removal_rows(&m, "t9-q"), 0, "a refused removal leaves no evidence row");
    m.insert("friend", "hi", false, t - 60 * MIN, None, None, Some("t9-dm"), None, None, None, None, crate::storage::messages::RowV4::NONE).unwrap();
    assert_eq!(m.add_reaction("t9-dm", &junk, "friend", t - MIN, None, None, stored()), Ok(AddOutcome::Refused));
    assert_eq!(m.remove_reaction("t9-dm", &junk, "friend", t - MIN, None, None, None, stored()), Ok(false));

    // A synced channel add and a synced removal, each signed by the reactor.
    let r = reactor();
    let add = signed_react(&r, "reaction", "t9-q", &junk, t - MIN, &r.peer_id());
    let remove = signed_react(&r, "unreaction", "t9-q", &junk, t - MIN + 1, &r.peer_id());
    land(&m, &item_of(&m, "t9-q", vec![add.clone()], vec![remove]));
    assert!(reactions(&m, "t9-q").is_empty(), "a synced junk add landed");
    assert_eq!(removal_rows(&m, "t9-q"), 0, "a synced junk removal landed");

    // A synced DM add (store_synced_dm_reactions).
    let dm_add = signed_react(&r, "reaction", "t9-dm", &junk, t - MIN, &r.peer_id());
    crate::node::message_ops::store_synced_dm_reactions(&m, "t9-dm", &[dm_add], &me());
    assert!(reactions(&m, "t9-dm").is_empty(), "a synced junk DM reaction landed");

    // The live channel removal arm.
    let (_tmp, path, pass) = file_db();
    let s = MessageStore::open(&path, &pass).unwrap();
    post(&s, t - 60 * MIN, "t9-q", "a post");
    drop(s);
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let (usig, upk) = sign_message(&r, &pk_b64(&r), &format!("unreaction:t9-q:{junk}:{}", t - MIN));
    crate::node::message_ops::handle_envelope_remove_reaction(
        &tx, &r, None, &r.peer_id(), "t9-q".into(), junk.clone(), t - MIN, usig, upk,
        Some(SID.into()), Some(CID.into()), None, StampLimit::live(t), &path, &pass,
    ).await;
    assert_eq!(removal_rows(&MessageStore::open(&path, &pass).unwrap(), "t9-q"), 0, "a live junk removal landed");
}

// ── B2: stamp limits, refuse never clamp ───────────────────────────────────────────

/// From rev2_a_far_future_reaction_lands_by_sync (RED, rev2.log): a reaction dated a
/// century ahead landed by sync and dated its row out of every window.
#[test]
fn a_future_dated_reaction_is_refused_by_sync() {
    let t = now();
    let m = open();
    post(&m, t - 60 * MIN, "t9-p", "a post");
    let r = reactor();
    let far = t + 100 * 365 * DAY;
    land(&m, &item_of(&m, "t9-p", vec![signed_react(&r, "reaction", "t9-p", "+1", far, &r.peer_id())], vec![]));
    assert!(reactions(&m, "t9-p").is_empty(), "a reaction dated a century ahead landed by sync");
}

/// The five change writes refuse a stamp one past their limit and keep one at it,
/// unclamped (the stored stamp is the signed one).
#[test]
fn every_change_stamp_past_its_limit_is_refused_by_the_store() {
    let t = now();
    let limit = StampLimit::live(t);
    let edge = t + crate::node::crypto_handler::MAX_FUTURE_SKEW_MS;
    let s = open();
    for mid in ["e-a", "e-b", "c-a", "c-b", "h-a", "h-b"] {
        post(&s, t - MIN, mid, "words");
    }
    // Reactions and removals.
    assert_eq!(s.add_reaction("e-a", "+1", "bob", edge + 1, None, None, limit), Ok(AddOutcome::Refused));
    assert!(s.add_reaction("e-a", "+1", "bob", edge, None, None, limit).unwrap().landed());
    assert_eq!(reactions(&s, "e-a"), vec![("+1".into(), "bob".into(), edge)], "the stamp kept is the signed one");
    assert_eq!(s.remove_reaction("e-b", "+1", "bob", edge + 1, None, None, None, limit), Ok(false));
    assert_eq!(removal_rows(&s, "e-b"), 0);
    s.remove_reaction("e-b", "+1", "bob", edge, None, None, None, limit).unwrap();
    assert_eq!(removal_rows(&s, "e-b"), 1);
    // Edits.
    assert_eq!(s.edit_channel_message("e-a", "later words", edge + 1, None, None, None, limit), Ok(false));
    assert_eq!(s.edit_channel_message("e-a", "later words", edge, None, None, None, limit), Ok(true));
    assert_eq!(s.get_channel_message_sig_row("e-a").unwrap().edited_at, Some(edge));
    // Cards (a proof date rides).
    assert_eq!(s.update_channel_link_preview_and_sig("c-a", None, None, None, Some(edge + 1), limit), Ok(false));
    assert_eq!(s.update_channel_link_preview_and_sig("c-b", None, None, None, Some(edge), limit), Ok(true));
    // Deletions, live and synced.
    assert_eq!(s.hide_channel_message("h-a", edge + 1, Some("sig"), Some("pk"), limit), Ok(false));
    assert_eq!(s.get_channel_message_hidden_at("h-a"), None);
    assert_eq!(s.set_channel_message_hidden_verified("h-a", edge + 1, "sig", "pk", limit), Ok(false));
    assert_eq!(s.get_channel_message_hidden_at("h-a"), None);
    assert_eq!(s.hide_channel_message("h-b", edge, Some("sig"), Some("pk"), limit), Ok(true));
    assert_eq!(s.get_channel_message_hidden_at("h-b"), Some(edge));
}

/// A1 + A2: a live change takes its FRAME's limit (seal time plus the #107 skew), so a
/// sender whose clock runs minutes ahead is heard live; a stamp past an old frame's
/// limit is refused live and lands by sync once our clock reaches it; a year-2100
/// stamp stays refused by sync.
#[tokio::test]
async fn a_future_dated_reaction_is_refused_live_and_by_sync() {
    let t = now();
    let r = reactor();
    let (_tmp, path, pass) = file_db();
    {
        let s = MessageStore::open(&path, &pass).unwrap();
        post(&s, t - 60 * MIN, "t9-l", "a post");
    }
    let (tx, _rx) = tokio::sync::mpsc::channel(16);
    let live = |emoji: &'static str, ts: i64, frame: i64| {
        let (sig, pk) = sign_message(&r, &pk_b64(&r), &format!("reaction:t9-l:{emoji}:{ts}"));
        let (tx, path, pass, rp) = (tx.clone(), path.clone(), pass.clone(), r.peer_id());
        let kp = reactor();
        async move {
            crate::node::message_ops::handle_envelope_add_reaction(
                &tx, &kp, None, &rp, "t9-l".into(), emoji.into(), ts, sig, pk,
                Some(SID.into()), Some(CID.into()), None, StampLimit::live(frame), &path, &pass,
            ).await;
        }
    };
    let held = || reactions(&MessageStore::open(&path, &pass).unwrap(), "t9-l");

    // A sender four minutes ahead: its change and its frame share its clock.
    live("+1", t + 4 * MIN, t + 4 * MIN).await;
    assert_eq!(held().len(), 1, "a skewed sender's live reaction was refused");

    // Past an old frame's limit (sealed 4 minutes ago, stamped 8 ahead): refused live,
    // inside our clock's stored limit, so sync takes it.
    let ahead = t + 8 * MIN;
    live("+2", ahead, t - 4 * MIN).await;
    assert_eq!(held().len(), 1, "a stamp past its frame's limit landed live");
    let s = MessageStore::open(&path, &pass).unwrap();
    land(&s, &item_of(&s, "t9-l", vec![signed_react(&r, "reaction", "t9-l", "+2", ahead, &r.peer_id())], vec![]));
    assert_eq!(reactions(&s, "t9-l").len(), 2, "sync refused a date no longer past its limit");

    // The year 2100 stays refused.
    let y2100 = 4_102_444_800_000;
    land(&s, &item_of(&s, "t9-l", vec![signed_react(&r, "reaction", "t9-l", "+3", y2100, &r.peer_id())], vec![]));
    assert_eq!(reactions(&s, "t9-l").len(), 2, "a year-2100 reaction landed by sync");
}

// ── S1: three latest win; newer re-add; the removal floor ──────────────────────────

/// Every order of four adds by one person keeps the same three: the latest by
/// (added_at, emoji). A fourth older than all three is refused; a newer one displaces
/// the oldest.
#[test]
fn the_reaction_cap_keeps_the_three_latest_in_any_order() {
    let adds = [("a", 1_000), ("b", 2_000), ("c", 3_000), ("d", 4_000)];
    let mut orders = Vec::new();
    permute(&mut adds.to_vec(), 0, &mut orders);
    assert_eq!(orders.len(), 24);
    for order in orders {
        let s = open();
        post(&s, 500, "cap", "x");
        for (e, at) in &order {
            s.add_reaction("cap", e, "bob", *at, None, None, stored()).unwrap();
        }
        let kept: Vec<_> = reactions(&s, "cap").into_iter().map(|(e, _, _)| e).collect();
        assert_eq!(kept, vec!["b", "c", "d"], "order {order:?} kept {kept:?}");
    }
    let s = open();
    post(&s, 500, "cap", "x");
    for (e, at) in &adds[1..] {
        s.add_reaction("cap", e, "bob", *at, None, None, stored()).unwrap();
    }
    assert_eq!(s.add_reaction("cap", "a", "bob", 1_000, None, None, stored()), Ok(AddOutcome::Refused), "an add older than the three latest");
    assert_eq!(
        s.add_reaction("cap", "e", "bob", 5_000, None, None, stored()),
        Ok(AddOutcome::Added { displaced: Some("b".into()) }),
        "a newer add displaces the oldest"
    );
    assert_eq!(removal_rows(&s, "cap"), 0, "a displaced reaction leaves no removal record");
    assert!(s.add_reaction("cap", "f", "carol", 100, None, None, stored()).unwrap().landed(), "the cap is per person");
}

fn permute(v: &mut Vec<(&'static str, i64)>, k: usize, out: &mut Vec<Vec<(&'static str, i64)>>) {
    if k == v.len() {
        out.push(v.clone());
        return;
    }
    for i in k..v.len() {
        v.swap(k, i);
        permute(v, k + 1, out);
        v.swap(k, i);
    }
}

#[test]
fn a_newer_re_add_replaces_the_old_add() {
    let s = open();
    post(&s, 500, "re", "x");
    s.add_reaction("re", "+1", "bob", 1_000, Some("old"), None, stored()).unwrap();
    assert_eq!(s.add_reaction("re", "+1", "bob", 2_000, Some("new"), None, stored()), Ok(AddOutcome::Replaced));
    assert_eq!(reactions(&s, "re"), vec![("+1".into(), "bob".into(), 2_000)]);
    let sig: Option<String> = s.conn_for_test().query_row("SELECT signature FROM message_reactions WHERE message_id = 're'", [], |r| r.get(0)).unwrap();
    assert_eq!(sig.as_deref(), Some("new"), "the newer add's signature rides with its date");
}

#[test]
fn an_older_add_never_replaces_a_newer_one() {
    let s = open();
    post(&s, 500, "re", "x");
    s.add_reaction("re", "+1", "bob", 2_000, None, None, stored()).unwrap();
    assert_eq!(s.add_reaction("re", "+1", "bob", 1_000, None, None, stored()), Ok(AddOutcome::Refused));
    assert_eq!(s.add_reaction("re", "+1", "bob", 2_000, None, None, stored()), Ok(AddOutcome::Refused), "an equal one changes nothing");
    assert_eq!(reactions(&s, "re"), vec![("+1".into(), "bob".into(), 2_000)]);
}

/// The removal floor holds before any displacement: an add no newer than its own
/// removal never lands, and never takes a slot from the three latest.
#[test]
fn a_removal_still_beats_an_older_add() {
    let s = open();
    post(&s, 500, "fl", "x");
    for (e, at) in [("a", 1_000), ("b", 2_000), ("c", 3_000)] {
        s.add_reaction("fl", e, "bob", at, None, None, stored()).unwrap();
    }
    s.remove_reaction("fl", "d", "bob", 9_000, None, None, None, stored()).unwrap();
    assert_eq!(s.add_reaction("fl", "d", "bob", 8_000, None, None, stored()), Ok(AddOutcome::Refused));
    let kept: Vec<_> = reactions(&s, "fl").into_iter().map(|(e, _, _)| e).collect();
    assert_eq!(kept, vec!["a", "b", "c"], "an add its removal floors displaced a reaction");
}

// ── S2: a removal re-served by every catch-up keeps one row ────────────────────────

/// From rev2_the_same_removal_twice_keeps_two_rows (RED, rev2.log). Live then sync, and
/// sync twice, keep one evidence row per signed stamp.
#[test]
fn a_re_served_removal_adds_no_row() {
    let s = open();
    // The insert's own guard, alone: a database from before the startup step has no
    // unique removal key (its belt; the_startup_step_drops... proves the key).
    s.conn_for_test().execute_batch("DROP INDEX idx_removals_unique;").unwrap();
    post(&s, now() - MIN, "rr", "a post");
    let r = reactor();
    for _ in 0..2 {
        let _ = s.remove_reaction("rr", "+1", &r.peer_id(), 5_000, Some("sig"), Some("pk"), None, stored());
    }
    assert_eq!(removal_rows(&s, "rr"), 1, "the same removal twice keeps two rows");
    let item = item_of(&s, "rr", vec![], vec![signed_react(&r, "unreaction", "rr", "+1", 5_000, &r.peer_id())]);
    land(&s, &item);
    land(&s, &item);
    assert_eq!(removal_rows(&s, "rr"), 1, "a re-served synced removal added a row");
    s.remove_reaction("rr", "+1", &r.peer_id(), 6_000, None, None, None, stored()).unwrap();
    assert_eq!(removal_rows(&s, "rr"), 2, "a removal with its own stamp is its own evidence");
}

// ── N2: an edit back to the held words still dates the row ─────────────────────────

/// From rev2_an_edit_back_to_the_held_text_leaves_edited_at_unset (RED, rev2.log).
#[test]
fn an_edit_back_to_the_held_text_stamps_edited_at() {
    let s = open();
    let t = now();
    post(&s, t - MIN, "eb", "x");
    assert_eq!(s.edit_channel_message("eb", "x", t, Some("esig"), Some("epk"), None, stored()), Ok(true));
    let row = s.get_channel_message_sig_row("eb").unwrap();
    assert_eq!((row.edited_at, row.signature.as_deref()), (Some(t), Some("esig")), "the equal-text edit is not dated");
    assert_eq!(s.edit_channel_message("eb", "x", t - 10, Some("older"), None, None, stored()), Ok(false));
    let row = s.get_channel_message_sig_row("eb").unwrap();
    assert_eq!((row.edited_at, row.signature.as_deref()), (Some(t), Some("esig")), "an older equal-text edit changed the row");
}

// ── Synced removals (unreacts) ─────────────────────────────────────────────────────

/// A removal the holder keeps rides its item (newest per reactor and emoji, never one
/// whose add is back) and lands on a copy still showing the reaction.
#[test]
fn a_removal_rides_the_sync_item_and_lands() {
    let t = now();
    let r = reactor();
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 60 * MIN, "ur", "a post");
        let add = signed_react(&r, "reaction", "ur", "+1", t - 30 * MIN, &r.peer_id());
        s.add_reaction("ur", "+1", &r.peer_id(), add.ts, add.sig.as_deref(), add.pk.as_deref(), stored()).unwrap();
    }
    for at in [t - 20 * MIN, t - 10 * MIN] {
        let rm = signed_react(&r, "unreaction", "ur", "+1", at, &r.peer_id());
        h.remove_reaction("ur", "+1", &r.peer_id(), at, rm.sig.as_deref(), rm.pk.as_deref(), None, stored()).unwrap();
    }
    let rows = h.get_channel_messages_since(SID, CID, 0, 10).unwrap();
    let items = channel_items(&h, &rows);
    assert_eq!(items[0].unreacts.iter().map(|u| u.ts).collect::<Vec<_>>(), vec![t - 10 * MIN], "only the newest removal rides");
    let events = land(&m, &items[0]);
    assert!(reactions(&m, "ur").is_empty(), "the synced removal did not land");
    assert!(
        events.iter().any(|e| matches!(e, crate::node::types::NetworkEvent::ChannelReactionRemoved { emoji, .. } if emoji == "+1")),
        "the healed removal emits no event"
    );
}

/// A synced removal counts only with its reactor's signature over exactly its post,
/// emoji and date.
#[test]
fn a_synced_removal_needs_the_reactors_signature() {
    let t = now();
    let r = reactor();
    let other = NativeKeypair::from_secret_bytes(&[0x7cu8; 32]);
    let s = open();
    post(&s, t - 60 * MIN, "us", "a post");
    let add = signed_react(&r, "reaction", "us", "+1", t - 30 * MIN, &r.peer_id());
    s.add_reaction("us", "+1", &r.peer_id(), add.ts, add.sig.as_deref(), add.pk.as_deref(), stored()).unwrap();
    let at = t - 10 * MIN;
    let forged = [
        signed_react(&other, "unreaction", "us", "+1", at, &r.peer_id()),
        SyncReactionItem { ts: at + 1, ..signed_react(&r, "unreaction", "us", "+1", at, &r.peer_id()) },
        SyncReactionItem { e: "+2".into(), ..signed_react(&r, "unreaction", "us", "+1", at, &r.peer_id()) },
        signed_react(&r, "unreaction", "other-post", "+1", at, &r.peer_id()),
        signed_react(&r, "reaction", "us", "+1", at, &r.peer_id()),
        SyncReactionItem { sig: None, pk: None, ..signed_react(&r, "unreaction", "us", "+1", at, &r.peer_id()) },
    ];
    for u in forged {
        land(&s, &item_of(&s, "us", vec![], vec![u.clone()]));
        assert_eq!(reactions(&s, "us").len(), 1, "a removal not signed for exactly this landed: {u:?}");
    }
    assert_eq!(removal_rows(&s, "us"), 0);
}

/// N3: a synced reaction or removal naming the reactor by a device id lands under its
/// master, the spelling every live path stores.
#[test]
fn a_synced_reaction_is_stored_under_its_reactors_master() {
    let _g = crate::node::resolver::test_lock();
    let t = now();
    let master = reactor();
    let device = NativeKeypair::from_secret_bytes(&[0x6cu8; 32]).peer_id();
    crate::node::resolver::update(&device, &master.peer_id());
    let s = open();
    post(&s, t - 60 * MIN, "n3", "a post");
    land(&s, &item_of(&s, "n3", vec![signed_react(&master, "reaction", "n3", "+1", t - 30 * MIN, &device)], vec![]));
    assert_eq!(reactions(&s, "n3"), vec![("+1".into(), master.peer_id(), t - 30 * MIN)], "stored under the device spelling");
    land(&s, &item_of(&s, "n3", vec![], vec![signed_react(&master, "unreaction", "n3", "+1", t - 20 * MIN, &device)]));
    assert!(reactions(&s, "n3").is_empty(), "a removal spelled by device missed the master's add");
    crate::node::resolver::forget_for_test(&device);
}

/// N9: a landing that displaces a reaction says so, as the live arm does.
#[test]
fn a_synced_displacement_emits_the_removed_event() {
    let t = now();
    let r = reactor();
    let s = open();
    post(&s, t - 60 * MIN, "dp", "a post");
    for (i, e) in ["a", "b", "c"].iter().enumerate() {
        let add = signed_react(&r, "reaction", "dp", e, t - 40 * MIN + i as i64, &r.peer_id());
        s.add_reaction("dp", e, &r.peer_id(), add.ts, add.sig.as_deref(), add.pk.as_deref(), stored()).unwrap();
    }
    let events = land(&s, &item_of(&s, "dp", vec![signed_react(&r, "reaction", "dp", "d", t - 10 * MIN, &r.peer_id())], vec![]));
    use crate::node::types::NetworkEvent;
    assert!(events.iter().any(|e| matches!(e, NetworkEvent::ChannelReactionRemoved { emoji, .. } if emoji == "a")), "no event for the displaced reaction");
    assert!(events.iter().any(|e| matches!(e, NetworkEvent::ChannelReactionAdded { emoji, .. } if emoji == "d")), "no event for the add");
}

// ── HOL-SEC-245: change keys (side table, triggers, readiness) ─────────────────────

fn dirty_rows(s: &MessageStore) -> i64 {
    s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_change_keys WHERE dirty = 1", [], |r| r.get(0)).unwrap()
}

fn key_of(s: &MessageStore, mid: &str) -> Option<(Option<i64>, Option<i64>)> {
    s.conn_for_test()
        .query_row(
            "SELECT k.chg_at, k.chg_h FROM channel_change_keys k JOIN channel_messages m ON m.id = k.row_id WHERE m.message_id = ?1",
            [mid],
            |r| Ok((r.get(0)?, r.get(1)?)),
        )
        .ok()
}

/// Every change write marks its row dirty, a plain insert marks nothing, and a deleted
/// row takes its side row with it. A dirty channel is not ready.
#[test]
fn every_change_write_marks_its_row_dirty() {
    let t = now();
    let s = open();
    s.ready_change_keys_for_test();
    post(&s, t - MIN, "w1", "words");
    assert_eq!(dirty_rows(&s), 0, "a plain post marked a row");
    assert!(s.change_keys_ready(SID, CID));
    let writes: Vec<(&str, Box<dyn Fn(&MessageStore)>)> = vec![
        ("reaction add", Box::new(|s| { s.add_reaction("w1", "+1", "bob", 1_000, None, None, stored()).unwrap(); })),
        ("reaction replace", Box::new(|s| { s.add_reaction("w1", "+1", "bob", 2_000, None, None, stored()).unwrap(); })),
        ("reaction removal", Box::new(|s| { s.remove_reaction("w1", "+1", "bob", 3_000, None, None, None, stored()).unwrap(); })),
        ("edit", Box::new(|s| { s.edit_channel_message("w1", "new words", 4_000, None, None, None, stored()).unwrap(); })),
        ("card", Box::new(|s| { s.update_channel_link_preview_and_sig("w1", None, Some("sig"), None, Some(5_000), stored()).unwrap(); })),
        ("deletion", Box::new(|s| { s.hide_channel_message("w1", 6_000, Some("sig"), Some("pk"), stored()).unwrap(); })),
    ];
    for (what, write) in writes {
        s.ready_change_keys_for_test();
        write(&s);
        assert_eq!(dirty_rows(&s), 1, "{what} did not mark its row");
        assert!(!s.change_keys_ready(SID, CID), "{what}: a dirty channel reads ready");
    }
    s.ready_change_keys_for_test();
    s.conn_for_test().execute("DELETE FROM channel_messages WHERE message_id = 'w1'", []).unwrap();
    let left: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_change_keys", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 0, "a deleted row kept its side row");
}

/// N6: a file card change reaches the row whose file_id names it.
#[test]
fn a_file_card_change_marks_its_row_by_file_id() {
    let t = now();
    let s = open();
    s.ready_change_keys_for_test();
    let kp = author();
    s.insert_channel_message(SID, CID, &kp.peer_id(), "a file", false, t - MIN, None, None, Some("fc1"), None, Some("fid-1"), None, None, crate::storage::messages::RowV4::NONE).unwrap();
    s.ready_change_keys_for_test();
    s.insert_file_metadata("fid-1", "a", "png", "image/png", 5, 1, true, None, None, None, "channel", &format!("{SID}:{CID}"), &kp.peer_id(), false, t, None, None, None).unwrap();
    assert_eq!(dirty_rows(&s), 1, "a file card naming no message id missed its row");
    s.ready_change_keys_for_test();
    assert!(key_of(&s, "fc1").is_some_and(|k| k.1.is_some()), "the file card is in the row's key");
}

/// S5: key upkeep never updates `channel_messages`, so the search index never churns.
#[test]
fn marking_a_row_dirty_touches_no_fts_row() {
    let t = now();
    let s = open();
    post(&s, t - MIN, "f1", "words");
    s.ready_change_keys_for_test();
    let c = s.conn_for_test();
    c.execute_batch(
        "CREATE TEMP TABLE hits (n INTEGER); INSERT INTO hits VALUES (0);
         CREATE TEMP TRIGGER count_updates AFTER UPDATE ON channel_messages BEGIN UPDATE hits SET n = n + 1; END;",
    )
    .unwrap();
    s.add_reaction("f1", "+1", "bob", 1_000, None, None, stored()).unwrap();
    s.remove_reaction("f1", "+1", "bob", 2_000, None, None, None, stored()).unwrap();
    s.refresh_change_keys(1_000, None).unwrap();
    let n: i64 = c.query_row("SELECT n FROM hits", [], |r| r.get(0)).unwrap();
    assert_eq!(n, 0, "key upkeep updated channel_messages {n} time(s): every one re-indexes the row's text");
}

/// The startup step drops reactions and removals no honest write could have stored,
/// and keeps the rest.
#[test]
fn the_startup_step_drops_planted_future_reactions_and_removals() {
    let t = now();
    let s = open();
    post(&s, t - MIN, "pl", "x");
    let c = s.conn_for_test();
    // A database from before the step: no mark, no removal key.
    c.execute_batch("DELETE FROM app_settings WHERE key = 'change_keys_v1'; DROP INDEX idx_removals_unique;").unwrap();
    let far = t + 100 * 365 * DAY;
    c.execute_batch(&format!(
        "INSERT INTO message_reactions (message_id, emoji, peer_id, added_at) VALUES ('pl', '+1', 'a', {far}), ('pl', '+2', 'b', 1000), ('pl', '{junk}', 'c', 1000);
         INSERT INTO reaction_removals (message_id, emoji, peer_id, removed_at) VALUES ('pl', '+3', 'a', {far}), ('pl', '+4', 'b', 2000), ('pl', '+4', 'b', 2000);",
        junk = "x".repeat(300)
    ))
    .unwrap();
    s.ready_change_keys_for_test();
    assert_eq!(reactions(&s, "pl"), vec![("+2".into(), "b".into(), 1_000)], "a planted or malformed reaction survived");
    assert_eq!(removal_rows(&s, "pl"), 1, "a planted or duplicate removal survived");
}

/// Two copies holding the same changes, reached in different orders, hold the same key.
#[test]
fn two_copies_with_the_same_changes_hold_the_same_key() {
    let t = now();
    let (a, b) = (open(), open());
    for s in [&a, &b] {
        post(s, t - 60 * MIN, "k1", "x");
    }
    a.add_reaction("k1", "+1", "bob", t - 50 * MIN, None, None, stored()).unwrap();
    a.remove_reaction("k1", "+1", "bob", t - 40 * MIN, None, None, None, stored()).unwrap();
    b.remove_reaction("k1", "+1", "bob", t - 40 * MIN, None, None, None, stored()).unwrap();
    b.add_reaction("k1", "+1", "bob", t - 50 * MIN, None, None, stored()).unwrap();
    for s in [&a, &b] {
        s.ready_change_keys_for_test();
    }
    assert!(key_of(&a, "k1").is_some_and(|k| k.1.is_some()));
    assert_eq!(key_of(&a, "k1"), key_of(&b, "k1"));
    let da = a.channel_change_ask(SID, CID, None, t).unwrap();
    let db = b.channel_change_ask(SID, CID, None, t).unwrap();
    assert_eq!(da, db);
}

// ── Review fixes from the HOL-SEC-247 design review (B2, S1) ───────────────────────

/// B2: a change landing between the refresher's read and its write leaves the row dirty,
/// and the next refresh hashes it: never clean with the key from before the change.
#[test]
fn a_change_landing_during_a_refresh_keeps_its_row_dirty() {
    let t = now();
    let s = open();
    s.ready_change_keys_for_test();
    post(&s, t - MIN, "g1", "words");
    s.add_reaction("g1", "+1", "bob", t - 30_000, None, None, stored()).unwrap();
    let mut landed = false;
    let written = s.refresh_change_keys_with(&mut |_| {
        if !landed {
            landed = true;
            s.add_reaction("g1", "heart", "carol", t - 20_000, None, None, stored()).unwrap();
        }
    });
    assert_eq!(written, 0, "the refresher wrote a key computed before the change");
    assert_eq!(dirty_rows(&s), 1, "a change during the refresh left its row clean");
    assert!(!s.change_keys_ready(SID, CID));
    s.ready_change_keys_for_test();
    let other = open();
    other.ready_change_keys_for_test();
    post(&other, t - MIN, "g1", "words");
    other.add_reaction("g1", "+1", "bob", t - 30_000, None, None, stored()).unwrap();
    other.add_reaction("g1", "heart", "carol", t - 20_000, None, None, stored()).unwrap();
    other.ready_change_keys_for_test();
    assert_eq!(key_of(&s, "g1"), key_of(&other, "g1"), "the next refresh did not hash the change");
}

/// S1: removals ride (and are hashed) with reactors in turns, so one reactor signing
/// many newer removals never pushes another reactor's removal out of the item.
#[test]
fn a_reactor_flooding_removals_never_hides_another_reactors_removal() {
    let t = now();
    let s = open();
    post(&s, t - DAY, "fl", "a post");
    s.remove_reaction("fl", "+1", "victim", t - DAY + 1_000, Some("sig"), Some("pk"), None, stored()).unwrap();
    for i in 0..(crate::storage::messages::UNREACTS_MAX as i64 + 16) {
        s.remove_reaction("fl", &format!("e{i}"), "flooder", t - 60_000 + i, Some("sig"), Some("pk"), None, stored()).unwrap();
    }
    let served = s.load_unreacts_for_sync(&["fl".to_string()]).unwrap().remove("fl").unwrap();
    assert_eq!(served.len(), crate::storage::messages::UNREACTS_MAX);
    assert!(served.iter().any(|r| r.p == "victim" && r.e == "+1"), "the flood pushed the victim's removal out");
}

// ── HOL-SEC-245: the responder's compares, the asker's settle, park and check ──────

use crate::node::channel_asks::{ChannelAsks, CheckAsk, Compares};
use crate::node::sync_handler::{answer_request, channel_sync_request, hear_compares, IncomingPage, Landing};
use crate::node::types::{ChangeEcho, GapDay, GapDigest, GapEcho, HavenMessage, MessageEnvelope, RowCursor};

/// The author deletes `mid` at `at`, signed as a live deletion is.
fn delete(store: &MessageStore, mid: &str, at: i64) {
    let kp = author();
    let row = crate::node::message_ops::RowExtras::load_channel(store, mid);
    let text = row.text.clone().unwrap_or_default();
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch-delete", &format!("{SID}:{CID}"), &kp.peer_id(), at, &row.as_signed(mid), &text);
    assert!(store.hide_channel_message(mid, at, sig.as_deref(), pk.as_deref(), stored()).expect("hide"), "precondition: the deletion landed");
}

/// The routine catch-up ask `asker` sends, with its change digest when its keys are ready.
fn ask_of(asker: &MessageStore) -> HavenMessage {
    let mut asks = ChannelAsks::default();
    let mut req = channel_sync_request(asker, SID, CID, true);
    if let HavenMessage::ChannelSyncRequest { from_row, gap, changes, ask, .. } = &mut req {
        crate::node::sync_handler::attach_changes(&mut asks, asker, SID, CID, "holder", *from_row, gap.as_ref(), changes, false, std::time::Instant::now());
        *ask = Some(7);
    }
    req
}

fn page_of(env: MessageEnvelope) -> (Vec<SyncMessageItem>, Option<bool>, Option<Box<GapEcho>>, Option<Box<ChangeEcho>>) {
    let MessageEnvelope::ChannelSyncBatch { messages, has_more, gap_seen, changes_seen, .. } = env else { panic!("a batch") };
    (messages, has_more, gap_seen, changes_seen)
}

fn land_all(store: &MessageStore, items: &[SyncMessageItem]) {
    for i in items {
        land(store, i);
    }
}

fn mids(items: &[SyncMessageItem]) -> Vec<String> {
    items.iter().filter_map(|i| i.mid.clone()).collect()
}

/// From rev_t9_fc_a_deletion_missed_live_never_heals_by_catch_up (RED, rev1.log): a
/// deletion of a post older than its author's lookback, missed live, heals by catch-up.
#[test]
fn hs245_a_deletion_missed_live_heals_by_catch_up() {
    let t = now();
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 180 * MIN, "hs-old", "posted then deleted");
        post(s, t - 60 * MIN, "hs-new", "a later post");
    }
    delete(&h, "hs-old", t - 90 * MIN);
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    let (items, _, _, changes_seen) = page_of(answer_request(&h, &ask_of(&m)));
    assert!(mids(&items).contains(&"hs-old".to_string()), "the changed row was not served: {:?}", mids(&items));
    assert!(changes_seen.as_ref().is_some_and(|c| c.more.is_none() && !c.days.is_empty()), "no whole change echo: {changes_seen:?}");
    land_all(&m, &items);
    assert!(m.get_channel_message_hidden_at("hs-old").is_some(), "the deletion did not land");
    m.ready_change_keys_for_test();
    let (items, _, _, changes_seen) = page_of(answer_request(&h, &ask_of(&m)));
    assert!(!mids(&items).contains(&"hs-old".to_string()), "a healed row is served again");
    assert!(changes_seen.is_some_and(|c| c.days.is_empty()), "equal copies echo differing days");
}

/// B1 (from rev2_a_cut_gap_page_is_quiet_and_whole_while_rows_are_missing, RED): a busy
/// differing day pages forward by its cursor, and only the last page says whole.
#[test]
fn gap_rows_of_a_busy_day_page_forward_by_their_cursor() {
    let t = now();
    let day = (t - 3 * DAY).div_euclid(DAY) * DAY + 3_600_000;
    let (h, m) = (open(), open());
    for i in 0..250i64 {
        let mid = format!("bd{i:04}");
        post(&h, day + i, &mid, "busy");
        if i < 240 {
            post(&m, day + i, &mid, "busy");
        }
    }
    for s in [&h, &m] {
        post(s, t - 60 * MIN, "bd-new", "later");
    }
    let req = ask_of(&m);
    let (items, has_more, gap_seen, _) = page_of(answer_request(&h, &req));
    let cursor = gap_seen.as_ref().and_then(|g| g.more.clone()).expect("a cut gap page says so");
    assert_eq!(has_more, None);
    land_all(&m, &items);
    let HavenMessage::ChannelSyncRequest { gap, .. } = &req else { unreachable!() };
    let mut cont = channel_sync_request(&m, SID, CID, true);
    if let HavenMessage::ChannelSyncRequest { gap_after: ga, ask, gap: g, .. } = &mut cont {
        *ga = Some(Box::new(cursor));
        *ask = Some(8);
        *g = gap.clone();
    }
    let (items, _, gap_seen, _) = page_of(answer_request(&h, &cont));
    assert!(items.iter().all(|i| i.mid.as_deref() != Some("bd-new")), "a continuation served tail rows");
    assert_eq!(gap_seen.as_deref(), Some(&GapEcho { more: None }), "the last page is not whole");
    land_all(&m, &items);
    let held: i64 = m.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(held, 251, "the busy day did not heal across pages");
}

/// B1: a span the responder refuses is "not compared", never "nothing differs".
#[test]
fn a_skipped_gap_span_echoes_not_compared() {
    let t = now();
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 2 * DAY, "sk", "a post");
    }
    let mut req = ask_of(&m);
    if let HavenMessage::ChannelSyncRequest { gap, .. } = &mut req {
        *gap = Some(GapDigest { from: 0, until: t, days: Vec::new() });
    }
    let (_, _, gap_seen, _) = page_of(answer_request(&h, &req));
    assert_eq!(gap_seen, None, "a refused span echoed a compare");
}

/// A cursor naming no message id refuses the ask; a continuation with a watermark-only
/// shape still serves no tail rows.
#[test]
fn a_cursor_with_a_bad_mid_refuses_the_ask() {
    let h = open();
    post(&h, now() - DAY, "cb", "a post");
    let mut shape = crate::node::sync_handler::PageShape { ask: Some(1), gap_after: Some(RowCursor { ts: 1, mid: "not an id!".into() }), ..Default::default() };
    assert!(crate::node::sync_handler::build_channel_sync_batch(&h, SID, CID, -1, &HashMap::new(), None, true, None, shape.clone()).is_err());
    shape.gap_after = Some(RowCursor { ts: 1, mid: String::new() });
    let (env, count) = crate::node::sync_handler::build_channel_sync_batch(&h, SID, CID, -1, &HashMap::new(), None, true, None, shape).unwrap();
    assert_eq!(count, 0, "a continuation served tail rows");
    assert_eq!(page_of(env).1, None);
}

/// S6: a responder whose keys are not ready answers no change echo and computes nothing.
#[test]
fn a_responder_with_dirty_rows_answers_no_echo_and_refreshes_nothing() {
    let t = now();
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 3 * DAY, "dr", "a post");
        post(s, t - 60 * MIN, "dr-new", "later");
    }
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    delete(&h, "dr", t - DAY);
    assert_eq!(dirty_rows(&h), 1);
    let (items, _, _, changes_seen) = page_of(answer_request(&h, &ask_of(&m)));
    assert_eq!(changes_seen, None, "a responder with dirty keys echoed a compare");
    assert!(!mids(&items).contains(&"dr".to_string()));
    assert_eq!(dirty_rows(&h), 1, "the responder refreshed keys while answering");
}

/// The asker side of S6 and AR-39: no digest while not ready (the channel is wanted
/// first), none from a cleared device.
#[test]
fn an_asker_with_dirty_rows_sends_no_change_digest_and_refreshes_nothing() {
    let t = now();
    let m = open();
    post(&m, t - DAY, "ad", "a post");
    m.ready_change_keys_for_test();
    delete(&m, "ad", t - MIN);
    let mut asks = ChannelAsks::default();
    let mut changes = None;
    assert!(crate::node::sync_handler::attach_changes(&mut asks, &m, SID, CID, "h", None, None, &mut changes, false, std::time::Instant::now()).is_none());
    assert!(changes.is_none());
    assert_eq!(dirty_rows(&m), 1, "the asker refreshed keys on the event loop");
    assert_eq!(asks.compare.first_wanted(), Some((SID.to_string(), CID.to_string())), "the channel is not wanted first");
}

#[test]
fn change_compares_are_rate_limited_per_asker_and_channel() {
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    for _ in 0..crate::node::channel_asks::COMPARES_PER_WINDOW {
        assert!(c.allow("dev", "s", "c", t0));
    }
    assert!(!c.allow("dev", "s", "c", t0), "a seventh compare in a minute was served");
    assert!(c.allow("dev", "s", "other", t0), "another channel shares the budget");
    assert!(c.allow("dev", "s", "c", t0 + std::time::Duration::from_secs(61)), "the window never ends");
}

/// N5: a full map serves the newcomer; the asker with the most keys loses one.
#[test]
fn a_full_compare_map_evicts_the_heaviest_asker() {
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    let max = crate::node::channel_asks::COMPARE_KEYS_MAX;
    for i in 0..max - 10 {
        // Past its own budget across channels it is refused, but the key is still held.
        c.allow("heavy", "s", &format!("c{i}"), t0);
    }
    for i in 0..10 {
        assert!(c.allow(&format!("light{i}"), "s", "c", t0));
    }
    assert!(c.allow("newcomer", "s", "c", t0), "a full map refused a newcomer");
    for i in 0..10 {
        for _ in 1..crate::node::channel_asks::COMPARES_PER_WINDOW {
            assert!(c.allow(&format!("light{i}"), "s", "c", t0));
        }
        assert!(!c.allow(&format!("light{i}"), "s", "c", t0), "a light asker lost its key");
    }
}

fn digest(days: &[(i64, u32, u64)]) -> GapDigest {
    GapDigest { from: 0, until: 10 * DAY, days: days.iter().map(|&(d, n, h)| GapDay { d, n, h }).collect() }
}

#[test]
fn a_day_a_responder_served_that_changed_nothing_is_not_asked_again() {
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    let sent = digest(&[(1, 2, 0xaa), (2, 1, 0xbb)]);
    c.settle("d", "s", "c", &sent, &[GapDay { d: 1, n: 3, h: 0xcc }], t0);
    let mut next = sent.clone();
    c.apply_settled("d", "s", "c", &mut next, t0);
    assert_eq!(next.days[0], GapDay { d: 1, n: 3, h: 0xcc }, "a settled day was sent as ours");
    assert_eq!(next.days[1], GapDay { d: 2, n: 1, h: 0xbb });
    let mut other = sent.clone();
    c.apply_settled("e", "s", "c", &mut other, t0);
    assert_eq!(other, sent, "a day settled with one device was hidden from another");
}

#[test]
fn a_settled_day_is_compared_again_when_either_copy_changes() {
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    let sent = digest(&[(1, 2, 0xaa)]);
    c.settle("d", "s", "c", &sent, &[GapDay { d: 1, n: 3, h: 0xcc }], t0);
    let mut changed = digest(&[(1, 2, 0xab)]);
    c.apply_settled("d", "s", "c", &mut changed, t0);
    assert_eq!(changed.days[0].h, 0xab, "our own change was hidden by the settle");
    let mut later = sent.clone();
    c.apply_settled("d", "s", "c", &mut later, t0 + std::time::Duration::from_secs(7 * 3600));
    assert_eq!(later, sent, "a settle outlived its 6 hours");
}

fn check_ask() -> CheckAsk {
    CheckAsk { rows_from: now() - 30 * DAY, gap_ok: true, changes: GapDigest { until: now(), ..digest(&[(1, 2, 0xaa)]) }, cont: false }
}

fn echo_page(gap: Option<GapEcho>, changes: Option<ChangeEcho>) -> IncomingPage {
    IncomingPage { newest_first: false, messages: Vec::new(), total: 0, has_more: None, held_from: None, ask: Some(1), gap_seen: gap.map(Box::new), changes_seen: changes.map(Box::new) }
}

fn quiet() -> Landing {
    Landing { applied_nothing: true, quiet: true }
}

fn stamps(page: &IncomingPage, check: &CheckAsk, landing: Landing) -> bool {
    let s = open();
    let mut asks = ChannelAsks::default();
    hear_compares(&s, &mut asks, SID, CID, "witness", &me(), Some("our-device"), page, check, true, &landing, std::time::Instant::now());
    s.channel_history_check(SID, CID, "our-device", now()).is_some()
}

#[test]
fn check_stamps_on_a_page_that_changed_nothing() {
    let page = echo_page(Some(GapEcho { more: None }), Some(ChangeEcho { days: vec![], more: None }));
    assert!(stamps(&page, &check_ask(), quiet()));
}

/// B1 (M9): a cut gap compare or none at all stamps nothing.
#[test]
fn check_never_stamps_on_a_cut_gap_page() {
    let cut = echo_page(Some(GapEcho { more: Some(RowCursor { ts: 5, mid: String::new() }) }), Some(ChangeEcho::default()));
    assert!(!stamps(&cut, &check_ask(), quiet()), "a cut gap page stamped");
}

#[test]
fn a_skipped_gap_span_stamps_nothing() {
    let none = echo_page(None, Some(ChangeEcho::default()));
    assert!(!stamps(&none, &check_ask(), quiet()), "a page that compared no rows stamped");
}

/// S4 (M10): our gates' drops or strips are fine for the settle, never for the check.
#[test]
fn a_page_with_a_dropped_item_or_stripped_change_stamps_nothing() {
    let page = echo_page(Some(GapEcho { more: None }), Some(ChangeEcho::default()));
    assert!(!stamps(&page, &check_ask(), Landing { applied_nothing: true, quiet: false }));
}

#[test]
fn a_page_without_a_change_echo_stamps_nothing() {
    let page = echo_page(Some(GapEcho { more: None }), None);
    assert!(!stamps(&page, &check_ask(), quiet()));
    let more = echo_page(Some(GapEcho { more: None }), Some(ChangeEcho { days: vec![], more: Some(RowCursor::default()) }));
    assert!(!stamps(&more, &check_ask(), quiet()), "a cut change compare stamped");
    let cont = CheckAsk { cont: true, ..check_ask() };
    assert!(!stamps(&echo_page(Some(GapEcho { more: None }), Some(ChangeEcho::default())), &cont, quiet()), "a continuation stamped");
}

/// S4 (M11): a page our own gates trimmed still settles; one that applied anything does not.
#[test]
fn a_settle_allows_our_own_gate_refusals() {
    let s = open();
    let mut asks = ChannelAsks::default();
    let t0 = std::time::Instant::now();
    let page = echo_page(Some(GapEcho { more: None }), Some(ChangeEcho { days: vec![GapDay { d: 1, n: 9, h: 9 }], more: None }));
    hear_compares(&s, &mut asks, SID, CID, "d", &me(), None, &page, &check_ask(), true, &Landing { applied_nothing: true, quiet: false }, t0);
    let mut next = check_ask().changes;
    asks.compare.apply_settled("d", SID, CID, &mut next, t0);
    assert_eq!(next.days[0], GapDay { d: 1, n: 9, h: 9 }, "our own gate's refusal kept the day unsettled");
    let mut asks = ChannelAsks::default();
    hear_compares(&s, &mut asks, SID, CID, "d", &me(), None, &page, &check_ask(), true, &Landing::default(), t0);
    let mut next = check_ask().changes;
    asks.compare.apply_settled("d", SID, CID, &mut next, t0);
    assert_eq!(next.days[0], GapDay { d: 1, n: 2, h: 0xaa }, "a page that applied something settled");
}

#[test]
fn the_check_reads_absent_under_another_device_or_past_now() {
    let s = open();
    let t = now();
    s.note_channel_check(SID, CID, t - DAY, t, "w", "dev-a").unwrap();
    assert_eq!(s.channel_history_check(SID, CID, "dev-a", t), Some((t - DAY, t)));
    assert_eq!(s.channel_history_check(SID, CID, "dev-b", t), None, "another device read the check");
    s.note_channel_check(SID, CID, t - DAY, t + 10 * DAY, "w", "dev-a").unwrap();
    assert_eq!(s.channel_history_check(SID, CID, "dev-a", t), None, "a check dated past now was read");
    assert!(!s.channel_start_confirmed(SID, CID), "a check confirmed a start");
}

/// The compare cursors: a selected row left out of the packed page, or past the tail's
/// end, cuts the compare at the last row that rode.
#[test]
fn a_gap_echo_says_cut_when_any_differing_gap_row_is_left() {
    let s = open();
    for i in 0..3 {
        post(&s, 1_000 + i, &format!("cu{i}"), "x");
    }
    let rows = || s.get_channel_messages_since(SID, CID, 0, 10).unwrap();
    assert_eq!(rows().len(), 3);
    let mut msgs = Vec::new();
    let all = crate::node::sync_handler::Compared::pick(&mut msgs, rows(), false, &|_| true, RowCursor::default());
    let rode: std::collections::HashSet<&str> = ["cu0", "cu1", "cu2"].into_iter().collect();
    assert_eq!(all.more(&rode), None, "a whole compare said cut");
    let short: std::collections::HashSet<&str> = ["cu0", "cu1"].into_iter().collect();
    assert_eq!(all.more(&short), Some(RowCursor { ts: 1_001, mid: "cu1".into() }), "a packer's cut went unsaid");
    let mut msgs = Vec::new();
    let clipped = crate::node::sync_handler::Compared::pick(&mut msgs, rows(), false, &|m| m.timestamp < 1_002, RowCursor::default());
    assert_eq!(msgs.len(), 2);
    assert_eq!(clipped.more(&rode), Some(RowCursor { ts: 1_001, mid: "cu1".into() }), "the tail clip went unsaid");
    let mut msgs = Vec::new();
    let limited = crate::node::sync_handler::Compared::pick(&mut msgs, rows(), true, &|_| true, RowCursor { ts: 7, mid: String::new() });
    assert_eq!(limited.more(&rode), Some(RowCursor { ts: 1_002, mid: "cu2".into() }), "the limit's cut went unsaid");
}

// ── Source guards ──────────────────────────────────────────────────────────────────

fn source(text: &str) -> String {
    text.replace("\r\n", "\n")
}

/// S6: keys are computed only by the background step, inside its spawn_blocking; no
/// responder or asker path refreshes.
#[test]
fn the_refresher_runs_off_the_event_loop() {
    let lib = [
        ("node/sync_handler.rs", source(include_str!("sync_handler.rs"))),
        ("node/swarm.rs", source(include_str!("swarm.rs"))),
        ("node/message_ops.rs", source(include_str!("message_ops.rs"))),
        ("node/channel_asks.rs", source(include_str!("channel_asks.rs"))),
        ("storage/messages.rs", source(include_str!("../storage/messages.rs"))),
    ];
    for (name, text) in &lib {
        let body = text.split("#[cfg(test)]\nmod ").next().unwrap();
        for (i, _) in body.match_indices(".refresh_change_keys(") {
            assert_eq!(*name, "node/sync_handler.rs", "{name} refreshes change keys");
            let step = body.find("pub(crate) fn refresh_change_keys_step(").expect("the background step");
            let blocking = step + body[step..].find("tokio::task::spawn_blocking(move ||").expect("its blocking task");
            let end = step + body[step..].find("\n}\n").unwrap();
            assert!(i > blocking && i < end, "a refresh outside the background step's blocking task");
        }
    }
    let swarm = &lib[1].1;
    assert!(swarm.contains("super::sync_handler::refresh_change_keys_step(&mut channel_asks, &change_key_busy, &db_path, &db_passphrase, &local_peer_str);"), "the swarm never runs the background step");
}

/// The check record is the archive's alone: no responder, ask or hole path reads it.
#[test]
fn no_responder_path_reads_the_check() {
    let sync = source(include_str!("sync_handler.rs"));
    let store = source(include_str!("../storage/messages.rs"));
    for (text, f, end) in [
        (&sync, "pub(crate) fn build_channel_sync_batch(", "\n}\n"),
        (&sync, "fn newest_first_page(", "\n}\n"),
        (&sync, "fn keyset_page(", "\n}\n"),
        (&sync, "pub(crate) fn channel_sync_request(", "\n}\n"),
        (&store, "pub fn channel_held_from(", "\n    }\n"),
        (&store, "fn try_channel_held_from(", "\n    }\n"),
        (&store, "pub fn channel_gap_anchor(", "\n    }\n"),
    ] {
        let at = text.find(f).unwrap_or_else(|| panic!("{f} moved"));
        let body = &text[at..at + text[at..].find(end).unwrap()];
        assert!(!body.contains("channel_history_check") && !body.contains("'check'") && !body.contains("KNOWN_CHECK"), "{f} reads the check record");
    }
    assert!(!store.contains("source IN ('start2', 'creator', 'check')"), "the check confirms a start");
}

/// B2 / A1: every live change arm of the swarm judges a stamp by its FRAME's limit
/// (seal time plus the #107 allowance), never by our clock's stored limit, which would
/// let a frame sealed long ago carry a change dated into the future.
#[test]
fn every_change_intake_names_its_limit() {
    let swarm = source(include_str!("swarm.rs"));
    let body = swarm.split("#[cfg(test)]\nmod ").next().unwrap();
    // No swarm arm judges by the stored limit: the two DM sync batches moved to
    // `dm_sync.rs` (HOL-SEC-247), which judges every synced item by it.
    assert_eq!(body.matches("StampLimit::stored").count(), 0, "a live swarm arm judges a change by the stored limit");
    assert!(include_str!("dm_sync.rs").contains("let limit = StampLimit::stored_now();"), "the DM sync landing lost its stored limit");
    assert_eq!(body.matches("StampLimit::live(frame_ts_ms)").count(), 16, "a live change arm lost (or gained) its frame limit: update this count with the arm");
    let ops = source(include_str!("message_ops.rs"));
    assert!(ops.contains("Some(sealed_at), StampLimit::live(sealed_at),"), "the live card lost its frame limit");
}

/// A compare the swarm's budget refused answers no change echo and serves no change row.
#[test]
fn a_refused_compare_answers_no_change_echo() {
    let t = now();
    let (h, m) = (open(), open());
    for s in [&h, &m] {
        post(s, t - 180 * MIN, "rc", "posted then deleted");
        post(s, t - 60 * MIN, "rc-new", "later");
    }
    delete(&h, "rc", t - 90 * MIN);
    h.ready_change_keys_for_test();
    m.ready_change_keys_for_test();
    let HavenMessage::ChannelSyncRequest { since_timestamp, sender_timestamps, gap, from_row, changes, .. } = ask_of(&m) else { unreachable!() };
    let shape = crate::node::sync_handler::PageShape { ask: Some(3), from_row, changes: changes.map(|c| *c), changes_refused: true, ..Default::default() };
    let (env, _) = crate::node::sync_handler::build_channel_sync_batch(&h, SID, CID, since_timestamp, &sender_timestamps, gap.as_ref(), true, None, shape).unwrap();
    let (items, _, _, changes_seen) = page_of(env);
    assert_eq!(changes_seen, None, "a refused compare echoed");
    assert!(!mids(&items).contains(&"rc".to_string()), "a refused compare served a change row");
}

/// A fresh install's store holds nothing to upgrade: its channels are ready from the
/// first open, before any startup window ran over a database that did not exist yet.
#[test]
fn a_fresh_store_is_ready_from_its_first_open() {
    let s = open();
    assert!(s.change_keys_ready(SID, CID), "a fresh store waits for a startup window that already passed");
    post(&s, now() - DAY, "fr", "x");
    s.add_reaction("fr", "+1", "bob", now() - MIN, None, None, stored()).unwrap();
    assert!(!s.change_keys_ready(SID, CID), "a change on a fresh store reads ready before its key");
}

// ── HOL-SEC-255: what a page makes us verify is bounded ─────────────────────────

/// A reaction item naming `p`, carrying one signature (valid only for its own payload).
fn padded_react(sig: &SyncReactionItem, emoji: &str, ts: i64, p: &str) -> SyncReactionItem {
    SyncReactionItem { e: emoji.into(), p: p.into(), ts, sig: sig.sig.clone(), pk: sig.pk.clone(), dev: None }
}

/// One item: at most three reactions per reactor spelling, ITEM_REACTIONS_MAX in all,
/// UNREACTS_MAX removals; what is dropped is never judged.
#[test]
fn an_item_with_too_many_reactions_keeps_only_its_cap() {
    use crate::node::sync_handler::{cap_page_changes, ITEM_REACTIONS_MAX};
    let s = open();
    let t = now();
    post(&s, t - 60 * MIN, "t9-cap", "a post");
    let r = reactor();
    let one = signed_react(&r, "reaction", "t9-cap", "👍", t - MIN, &r.peer_id());
    let mut reactions: Vec<SyncReactionItem> = (0..10).map(|i| padded_react(&one, "👍", t - MIN + i, &r.peer_id())).collect();
    reactions.extend((0..2 * ITEM_REACTIONS_MAX).map(|i| padded_react(&one, "👍", t - MIN, &format!("p{i}"))));
    let unreacts: Vec<SyncReactionItem> = (0..200).map(|i| padded_react(&one, "👍", t - MIN + i, &r.peer_id())).collect();
    let mut page = vec![item_of(&s, "t9-cap", reactions, unreacts)];
    assert!(cap_page_changes(&mut page, false).trimmed);
    let item = &page[0];
    assert_eq!(item.reactions.iter().filter(|x| x.p == r.peer_id()).count(), 3, "a reactor kept more than three");
    assert_eq!(item.reactions.len(), ITEM_REACTIONS_MAX);
    assert_eq!(item.unreacts.len(), crate::storage::messages::UNREACTS_MAX);
    assert_eq!(item.reactions[0].ts, t - MIN, "the sender's order was not kept");
    let mut honest = vec![item_of(&s, "t9-cap", vec![one.clone()], vec![])];
    assert!(!cap_page_changes(&mut honest, false).any(), "an honest item was cut");
    assert_eq!(honest[0].reactions.len(), 1);
}

/// A page padded with reactions costs at most its verify budget, spent in walk order:
/// the items past it are dropped WHOLE (never landed without their changes), the oldest
/// kept on an ascending page, the newest on a descending one.
#[test]
fn a_page_padding_reactions_costs_at_most_its_verify_budget() {
    use crate::node::sync_handler::{cap_page_changes, ITEM_REACTIONS_MAX, PAGE_VERIFY_BUDGET};
    let s = open();
    let t = now();
    let r = reactor();
    let mut page = Vec::new();
    for i in 0..6 {
        let mid = format!("t9-pad{i}");
        post(&s, t - 60 * MIN + i, &mid, "a post");
        let one = signed_react(&r, "reaction", &mid, "👍", t - MIN, &r.peer_id());
        let reactions = (0..ITEM_REACTIONS_MAX).map(|k| padded_react(&one, "👍", t - MIN, &format!("p{k}"))).collect();
        let unreacts = (0..64).map(|k| padded_react(&one, "👍", t - MIN + k, &format!("q{k}"))).collect();
        page.push(item_of(&s, &mid, reactions, unreacts));
    }
    // Served newest first, as a responder may order its items.
    page.reverse();
    let mut asc = page.clone();
    let cap = cap_page_changes(&mut asc, false);
    assert!(cap.cut && !cap.trimmed, "{cap:?}");
    let checks: usize = asc.len() + asc.iter().map(|m| m.reactions.len() + m.unreacts.len()).sum::<usize>();
    assert!(checks <= PAGE_VERIFY_BUDGET, "the page costs {checks} checks");
    assert!(asc.iter().all(|m| m.reactions.len() == ITEM_REACTIONS_MAX && m.unreacts.len() == 64), "a kept item lost a change");
    let kept = |p: &[SyncMessageItem]| { let mut v: Vec<String> = p.iter().filter_map(|m| m.mid.clone()).collect(); v.sort(); v };
    assert_eq!(kept(&asc), vec!["t9-pad0".to_string(), "t9-pad1".to_string()], "an ascending page kept other than its oldest");
    let mut desc = page.clone();
    assert!(cap_page_changes(&mut desc, true).cut);
    assert_eq!(kept(&desc), vec!["t9-pad4".to_string(), "t9-pad5".to_string()], "a descending page kept other than its newest");
    // The receive path caps before anything is judged.
    let src = include_str!("sync_handler.rs").replace("\r\n", "\n");
    let recv = &src[src.find("pub(crate) fn receive_channel_page(").unwrap()..];
    let recv = &recv[..recv.find("\n}\n").unwrap()];
    let cap = recv.find("cap_page_changes(&mut page.messages,").expect("the receive path caps the page");
    for later in ["land_rows(", "land_desc_rows(", "backfill_filter("] {
        assert!(recv.find(later).is_none_or(|at| at > cap), "{later} runs before the cap");
    }
    assert!(recv.contains("page.messages.len() <= PAGE_ITEMS_MAX"), "the page item cap is gone");
}

/// The stall a page padded to the wire limit cost before HOL-SEC-255, and after: run
/// with `--ignored --nocapture` (the numbers go to the log).
#[test]
#[ignore]
fn bench_a_page_padded_to_the_wire_limit() {
    use crate::node::sync_handler::cap_page_changes;
    let s = open();
    let t = now();
    post(&s, t - 60 * MIN, "t9-bench", "a post");
    let r = reactor();
    let one = signed_react(&r, "reaction", "t9-bench", "👍", t - MIN, &r.peer_id());
    let n = 64 * 1024 * 1024 / (serde_json::to_vec(&one).unwrap().len() + 1);
    let reactions: Vec<SyncReactionItem> = (0..n).map(|i| padded_react(&one, "👍", t - MIN - i as i64, &r.peer_id())).collect();
    let item = item_of(&s, "t9-bench", reactions, vec![]);
    let wire = serde_json::to_vec(&item).unwrap().len();
    let mut pk = HashMap::new();
    let start = std::time::Instant::now();
    let _ = ingest_synced_channel_item_judged(&s, SID, CID, &item, &me(), &mut pk);
    let before = start.elapsed();
    let mut page = vec![item];
    cap_page_changes(&mut page, false);
    let start = std::time::Instant::now();
    let _ = ingest_synced_channel_item_judged(&s, SID, CID, &page[0], &me(), &mut pk);
    let after = start.elapsed();
    let line = format!("hol-sec-255: {n} reactions, {wire} bytes: uncapped {before:?}, capped {after:?}");
    crate::hollow_log!("[BENCH] {line}");
    if let Ok(out) = std::env::var("HOLLOW_BENCH_OUT") {
        let _ = std::fs::write(out, line);
    }
    assert!(after < before);
}

/// A founded server with a member (keys 2) and us (keys 3), the owner's DEVICE signing.
fn server_with_member_255() -> (crate::crdt::server_state::ServerState, NativeKeypair, String, String, String) {
    use crate::crdt::operations::{CrdtPayload, JoinAsk};
    use crate::crdt::testkeys::keys;
    let (kp, owner, pk) = keys(1);
    let (mut state, _) = crate::crdt::server_state::ServerState::found("S".into(), owner.clone(), kp, pk);
    let sid = state.server_id.clone();
    let (member, us) = (keys(2).1, keys(3).1);
    for (n, peer) in [(2u8, member.clone()), (3, us.clone())] {
        let ask = JoinAsk::sign(&sid, 1, &keys(n).0);
        state
            .author_checked(CrdtPayload::MemberAdded { peer_id: peer, display_name: "m".into(), follow: None, ask: Some(ask) })
            .expect("the owner admits");
    }
    state.set_device_signer(NativeKeypair::from_secret_bytes(&[0x7cu8; 32]));
    (state, keys(1).0, owner, member, us)
}

/// The owner's post `mid` at `ts`, as any page serves it.
fn owner_item(k: &NativeKeypair, sid: &str, cid: &str, mid: &str, ts: i64) -> SyncMessageItem {
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(ts * 1000), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(k, &pk_b64(k), "ch", &format!("{sid}:{cid}"), &k.peer_id(), ts, &extras, mid);
    serde_json::from_value(serde_json::json!({ "s": k.peer_id(), "t": mid, "ts": ts, "mid": mid, "sig": sig, "pk": pk, "order_us": ts * 1000 })).unwrap()
}

/// An ascending catch-up ask to `from` that compares (so its answer may stamp the check).
fn checked_ask(asks: &mut ChannelAsks, sid: &str, cid: &str, from: &str) -> u64 {
    use crate::node::channel_asks::{Holder, Shape, Slot, Standing};
    let t0 = std::time::Instant::now();
    let holder = Holder { device: from.to_string(), master: from.to_string(), standing: Standing::Established };
    asks.start_catch_up(sid, cid, std::slice::from_ref(&holder), t0).expect("the member is asked");
    let shape = Shape::Asc { after: None, from_row: None, walk: false };
    let nonce = asks.record(sid, cid, from, Slot::Catch, shape, None, t0).expect("recorded");
    asks.set_check(nonce, CheckAsk { rows_from: 0, gap_ok: true, changes: GapDigest { until: now(), ..Default::default() }, cont: false });
    nonce
}

fn whole_page(messages: Vec<SyncMessageItem>, ask: u64) -> IncomingPage {
    let total = messages.len() as u32;
    IncomingPage {
        messages, total, has_more: None, held_from: None, ask: Some(ask),
        gap_seen: Some(Box::new(GapEcho { more: None })), changes_seen: Some(Box::new(ChangeEcho { days: vec![], more: None })),
        newest_first: false,
    }
}

/// A page the receive path capped (its surplus dropped unjudged) never stamps the check,
/// though all it kept landed quietly; the same page without the surplus does.
#[test]
fn a_capped_page_never_stamps_the_check() {
    use crate::node::sync_handler::receive_channel_page;
    let _g = crate::node::resolver::test_lock();
    let (state, okp, owner, member, us) = server_with_member_255();
    let (sid, cid) = (state.server_id.clone(), format!("{}-general", &state.server_id[..8]));
    let device = state.device_signer().unwrap().peer_id();
    let since = i64::try_from(state.member_since(&owner).expect("the owner's span")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let s = open();
    let base = owner_item(&okp, &sid, &cid, "t9-capped", since + 1);
    let reactor = crate::crdt::testkeys::keys(2).0;
    let held = signed_react(&reactor, "reaction", "t9-capped", "👍", now(), &member);
    let mut with_held = base.clone();
    with_held.reactions = vec![held.clone()];
    let mut pk = HashMap::new();
    let (_, _, accepted) = ingest_synced_channel_item_judged(&s, &sid, &cid, &with_held, &us, &mut pk);
    assert!(accepted && s.load_reactions_for_messages(&["t9-capped".to_string()]).unwrap().get("t9-capped").is_some_and(|r| r.len() == 1), "precondition: the post and its reaction are held");
    let mut asks = ChannelAsks::with_seed(255);
    // Four copies of one reactor's held reaction: the cap keeps three, all already held.
    let mut padded = base.clone();
    padded.reactions = vec![held.clone(); 4];
    let ask = checked_ask(&mut asks, &sid, &cid, &member);
    receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &member, &us, whole_page(vec![padded], ask), false).expect("the member's answer");
    assert_eq!(s.channel_history_check(&sid, &cid, &device, now()), None, "a capped page stamped the check");
    let mut asks = ChannelAsks::with_seed(256);
    let ask = checked_ask(&mut asks, &sid, &cid, &member);
    receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &member, &us, whole_page(vec![with_held], ask), false).expect("the member's answer");
    assert!(s.channel_history_check(&sid, &cid, &device, now()).is_some(), "precondition: the same page uncapped stamps");
}

/// A page carrying more items than PAGE_ITEMS_MAX lands nothing, through the receive
/// path itself; one at the cap is heard.
#[test]
fn a_page_past_the_item_cap_is_refused_whole() {
    use crate::node::sync_handler::{receive_channel_page, PAGE_ITEMS_MAX};
    let _g = crate::node::resolver::test_lock();
    let (state, okp, owner, member, us) = server_with_member_255();
    let (sid, cid) = (state.server_id.clone(), format!("{}-general", &state.server_id[..8]));
    let since = i64::try_from(state.member_since(&owner).expect("the owner's span")).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let s = open();
    let one = owner_item(&okp, &sid, &cid, "t9-many", since + 1);
    let mut asks = ChannelAsks::with_seed(257);
    let ask = checked_ask(&mut asks, &sid, &cid, &member);
    let landed = receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &member, &us, whole_page(vec![one.clone(); PAGE_ITEMS_MAX + 1], ask), false);
    assert!(landed.is_none(), "a page past the item cap was heard");
    assert!(s.get_channel_message_sig_row("t9-many").is_none(), "a page past the item cap landed a row");
    let mut asks = ChannelAsks::with_seed(258);
    let ask = checked_ask(&mut asks, &sid, &cid, &member);
    let landed = receive_channel_page(&s, &mut asks, Some(&state), &sid, &cid, &member, &us, whole_page(vec![one; PAGE_ITEMS_MAX], ask), false);
    assert!(landed.is_some() && s.get_channel_message_sig_row("t9-many").is_some(), "a page at the item cap was refused");
}

// ── Review fix round (e15-t9t4 code review) ─────────────────────────────────────

/// F1: a day the responder echoes that our digest did not name is never settled.
#[test]
fn a_change_echo_settles_only_days_of_the_digest_we_sent() {
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    let sent = digest(&[(1, 2, 0xaa)]);
    c.settle("d", "s", "c", &sent, &[GapDay { d: 1, n: 3, h: 0xcc }, GapDay { d: 4, n: 1, h: 0xdd }], t0);
    assert_eq!(c.settled_len_for_test(), 1, "a day we never sent was kept");
    let mut next = sent.clone();
    c.apply_settled("d", "s", "c", &mut next, t0);
    assert_eq!(next.days, vec![GapDay { d: 1, n: 3, h: 0xcc }], "a day we never sent was settled");
}

/// F1: an echo longer than a month, out of order, or naming a day outside the span we
/// sent answers no digest of ours.
#[test]
fn a_change_echo_past_its_digest_span_is_read_as_none() {
    use crate::node::channel_asks::{echo_fits, ECHO_DAYS_MAX};
    let span = GapDigest { from: 10 * DAY, until: 40 * DAY, days: vec![GapDay { d: 12, n: 1, h: 1 }] };
    let day = |d| GapDay { d, n: 1, h: 7 };
    assert!(echo_fits(&span, &[day(10), day(12), day(39)]), "an honest echo was refused");
    assert!(!echo_fits(&span, &[day(9)]), "a day before the span fit");
    assert!(!echo_fits(&span, &[day(40)]), "a day past the span fit");
    assert!(!echo_fits(&span, &[day(12), day(11)]), "an echo out of order fit");
    assert!(!echo_fits(&span, &[day(12), day(12)]), "a day echoed twice fit");
    let wide = GapDigest { from: 0, until: 1000 * DAY, days: vec![] };
    let long: Vec<GapDay> = (0..=ECHO_DAYS_MAX as i64).map(day).collect();
    assert!(!echo_fits(&wide, &long), "an echo past a month fit");
    // Through hear_compares: an echo that does not fit settles nothing and stamps nothing.
    let s = open();
    let mut asks = ChannelAsks::default();
    let t0 = std::time::Instant::now();
    let page = echo_page(Some(GapEcho { more: None }), Some(ChangeEcho { days: vec![day(-5)], more: None }));
    hear_compares(&s, &mut asks, SID, CID, "d", &me(), Some("our-device"), &page, &check_ask(), true, &quiet(), t0);
    assert!(s.channel_history_check(SID, CID, "our-device", now()).is_none(), "an echo outside our span stamped the check");
}

/// F1: a gap or change echo whose cursor names no message id is never parked.
#[test]
fn an_echo_cursor_naming_no_message_id_is_never_parked() {
    let s = open();
    let mut asks = ChannelAsks::default();
    let t0 = std::time::Instant::now();
    let junk = RowCursor { ts: 5, mid: "x".repeat(4096) };
    let page = echo_page(Some(GapEcho { more: Some(junk.clone()) }), Some(ChangeEcho { days: vec![], more: Some(junk) }));
    hear_compares(&s, &mut asks, SID, CID, "d", &me(), None, &page, &check_ask(), true, &quiet(), t0);
    assert!(!asks.compare.parked_for_test("d", SID, CID), "a junk cursor was parked");
}

/// F1: a full settle map stays at its cap, dropping its oldest writes first.
#[test]
fn a_full_settle_map_drops_its_oldest_first() {
    use crate::node::channel_asks::SETTLED_MAX;
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    let sent = digest(&[(1, 2, 0xaa)]);
    for i in 0..SETTLED_MAX + 10 {
        let at = t0 + std::time::Duration::from_millis(i as u64);
        c.settle(&format!("d{i}"), "s", "c", &sent, &[GapDay { d: 1, n: 3, h: 0xcc }], at);
    }
    assert_eq!(c.settled_len_for_test(), SETTLED_MAX, "the settle map passed its cap");
    let later = t0 + std::time::Duration::from_secs(1);
    let mut first = sent.clone();
    c.apply_settled("d0", "s", "c", &mut first, later);
    assert_eq!(first, sent, "the oldest settle outlived a full map");
    let mut last = sent.clone();
    c.apply_settled(&format!("d{}", SETTLED_MAX + 9), "s", "c", &mut last, later);
    assert_ne!(last, sent, "the newest settle was dropped");
}

/// F6: one device's compares are capped across every channel it asks about.
#[test]
fn one_devices_compares_are_capped_across_channels() {
    use crate::node::channel_asks::COMPARES_PER_DEVICE_WINDOW;
    let mut c = Compares::default();
    let t0 = std::time::Instant::now();
    for i in 0..COMPARES_PER_DEVICE_WINDOW {
        assert!(c.allow("dev", "s", &format!("c{i}"), t0), "compare {i} refused");
    }
    assert!(!c.allow("dev", "s", "one-more", t0), "a device passed its budget across channels");
    assert!(c.allow("other", "s", "one-more", t0), "another device shares the budget");
    assert!(c.allow("dev", "s", "one-more", t0 + std::time::Duration::from_secs(61)), "the window never ends");
}

/// F3 (responder): an honest page of busy posts is packed under the receiver's verify
/// budget, oldest kept on an ascending page and newest on a descending one, with more to
/// ask, so a receiver never cuts it.
#[test]
fn an_honest_page_of_busy_posts_fits_the_receivers_budget() {
    use crate::node::sync_handler::{build_channel_sync_batch, item_checks, PageShape, PAGE_VERIFY_BUDGET};
    let s = open();
    let t = now();
    for i in 0..100 {
        let mid = format!("t9-busy-{i:03}");
        post(&s, t - 100 * MIN + i, &mid, "a busy post");
        for k in 0..15 {
            for e in ["👍", "🎉", "😂"] {
                s.add_reaction(&mid, e, &format!("reactor-{k}"), t - MIN, None, None, stored()).unwrap();
            }
        }
    }
    for newest_first in [false, true] {
        let shape = PageShape { newest_first, ..Default::default() };
        let (env, _) = build_channel_sync_batch(&s, SID, CID, 0, &HashMap::new(), None, true, None, shape).unwrap();
        let (items, has_more, _, _) = page_of(env);
        let checks: usize = items.iter().map(item_checks).sum();
        assert!(checks <= PAGE_VERIFY_BUDGET, "a page costs its receiver {checks} checks (newest_first {newest_first})");
        assert!(items.iter().all(|m| m.reactions.len() == 45), "an item rode without all its reactions");
        assert_eq!(has_more, Some(true), "a page cut by the verify budget says nothing more follows");
        let mids: Vec<&str> = items.iter().filter_map(|m| m.mid.as_deref()).collect();
        let end = if newest_first { "t9-busy-099" } else { "t9-busy-000" };
        assert!(mids.contains(&end), "the page left out the end its walk starts from (newest_first {newest_first})");
    }
}

/// F4 (HOL-SEC-257): a stranger's public page to a guest is bounded before any check:
/// past PAGE_ITEMS_MAX it is refused whole, else capped as a member's page is.
#[test]
fn a_guests_public_page_is_bounded_before_any_check() {
    use crate::node::sync_handler::{bound_guest_page, item_checks, ITEM_REACTIONS_MAX, PAGE_ITEMS_MAX, PAGE_VERIFY_BUDGET};
    let s = open();
    let t = now();
    post(&s, t - 60 * MIN, "t9-guest", "a public post");
    let r = reactor();
    let one = signed_react(&r, "reaction", "t9-guest", "👍", t - MIN, &r.peer_id());
    let item = item_of(&s, "t9-guest", (0..2 * ITEM_REACTIONS_MAX).map(|k| padded_react(&one, "👍", t - MIN, &format!("p{k}"))).collect(), vec![]);
    let mut many = vec![item_of(&s, "t9-guest", vec![], vec![]); PAGE_ITEMS_MAX + 1];
    assert_eq!(bound_guest_page(&mut many), None, "a page past the item cap was judged");
    let mut padded = vec![item; 4];
    assert_eq!(bound_guest_page(&mut padded), Some(true), "a padded page was not cut");
    assert!(padded.iter().map(item_checks).sum::<usize>() <= PAGE_VERIFY_BUDGET);
    assert!(padded.iter().all(|m| m.reactions.len() <= ITEM_REACTIONS_MAX));
    let mut honest = vec![item_of(&s, "t9-guest", vec![one], vec![])];
    assert_eq!(bound_guest_page(&mut honest), Some(false));
    // The guest arm bounds its page before the first check.
    let src = include_str!("swarm.rs").replace("\r\n", "\n");
    let arm = &src[src.find("HavenMessage::PublicChannelSyncResponse { server_id, channel_id, messages, has_more, sender_cards }").expect("the guest arm")..];
    let bound = arm.find("bound_guest_page(&mut messages)").expect("the guest arm bounds its page");
    // The wire items are copied at most one past the cap, so an oversized page is refused whole.
    let copy = arm.find(".take(super::sync_handler::PAGE_ITEMS_MAX + 1)").expect("the copy is bounded");
    assert!(copy < bound, "the guest arm copies its page before it bounds it");
    assert!(arm.find("guest_item_accepted(").is_some_and(|at| at > bound), "the guest arm checks before it bounds");
}

/// F8: a row whose change key cannot be read is written keyless and the rows behind it
/// still refresh: one bad row never keeps a channel unready.
#[test]
fn a_row_whose_key_fails_is_written_keyless_and_the_rest_refresh() {
    let s = open();
    let t = now();
    post(&s, t - 60 * MIN, "t9-bad", "a post");
    post(&s, t - 30 * MIN, "t9-good", "another");
    s.ready_change_keys_for_test();
    s.add_reaction("t9-good", "👍", "bob", t - MIN, None, None, stored()).unwrap();
    // A text the key cannot read (a blob where text belongs), marking its row dirty.
    s.conn_for_test().execute("UPDATE channel_messages SET text = X'00ff' WHERE message_id = 't9-bad'", []).unwrap();
    s.conn_for_test().execute("UPDATE channel_change_keys SET dirty = 1 WHERE row_id = (SELECT id FROM channel_messages WHERE message_id = 't9-bad')", []).unwrap();
    s.refresh_change_keys(crate::storage::messages::REFRESH_BATCH, None).expect("one bad row failed the batch");
    assert!(s.change_keys_ready(SID, CID), "one bad row kept the channel unready");
    let key = |mid: &str| -> Option<i64> {
        s.conn_for_test()
            .query_row("SELECT k.chg_h FROM channel_change_keys k JOIN channel_messages m ON m.id = k.row_id WHERE m.message_id = ?1", [mid], |r| r.get(0))
            .unwrap()
    };
    assert_eq!(key("t9-bad"), None, "the bad row kept a key");
    assert!(key("t9-good").is_some(), "the row behind the bad one got no key");
}

/// F5: the re-key never holds the write lock across chunks: the node's own writes go
/// through between them.
#[test]
fn rekey_reactors_lets_other_writers_in_between_chunks() {
    let (_tmp, path, pass) = file_db();
    let s = MessageStore::open(&path, &pass).unwrap();
    let t = now();
    for i in 0..3 {
        let mid = format!("t9-rk{i}");
        post(&s, t - 60 * MIN + i, &mid, "a post");
        s.add_reaction(&mid, "👍", "device-1", t - MIN, None, None, stored()).unwrap();
    }
    let other = MessageStore::open(&path, &pass).unwrap();
    other.conn_for_test().busy_timeout(std::time::Duration::ZERO).unwrap();
    let mut chunks = 0;
    let moved = s
        .rekey_reactors_with(&|p: &str| if p == "device-1" { "master-1".to_string() } else { p.to_string() }, &mut || {
            chunks += 1;
            other
                .conn_for_test()
                .execute("INSERT INTO app_settings (key, value) VALUES ('t9-probe', '1') ON CONFLICT(key) DO UPDATE SET value = value + 1", [])
                .expect("a writer was locked out between re-key chunks");
        })
        .unwrap();
    assert_eq!(moved, 1);
    assert_eq!(chunks, 2, "three messages of one spelling did not move in chunks");
    let held: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM message_reactions WHERE peer_id = 'master-1'", [], |r| r.get(0)).unwrap();
    assert_eq!(held, 3, "a chunk lost a reaction");
}
