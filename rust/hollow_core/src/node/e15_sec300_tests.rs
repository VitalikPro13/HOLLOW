//! HOL-SEC-300 (e15-sec300, embargoed): a message id names its author. Storage, sweep and
//! FFI units; the multi-node proofs sit in the `// e15-sec300` block of `test_harness.rs`.

use crate::identity::native_identity::NativeKeypair;
use crate::node::mid_commit;
use crate::storage::messages::{ChannelInsert, RowV4, MID_REFUSED};
use crate::storage::MessageStore;

fn kp(seed: u8) -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[seed; 32])
}
fn open() -> MessageStore {
    MessageStore::open(":memory:", &"ab".repeat(32)).expect("open in-memory store")
}
const SID: &str = "0123456789abcdef0123456789abcdef01234567";
const CID: &str = "chan";
fn ctx() -> String {
    format!("{SID}:{CID}")
}
fn ch_insert(s: &MessageStore, sender: &str, mid: &str, ts: i64) -> Result<ChannelInsert, String> {
    s.insert_channel_message_judged(SID, CID, sender, "words", false, ts, None, None, Some(mid), None, None, None, None, RowV4::NONE)
}
#[allow(clippy::too_many_arguments)]
fn dm_insert(s: &MessageStore, us: &str, peer: &str, mine: bool, mid: &str) -> Result<i64, String> {
    s.insert_dm(us, peer, "words", mine, 1_000, None, None, Some(mid), None, None, None, None, RowV4::NONE)
}

#[test]
fn insert_channel_refuses_an_m1_id_that_does_not_name_its_sender() {
    let (a, e) = (kp(1).peer_id(), kp(2).peer_id());
    let s = open();
    let x = mid_commit::mint(&a, &ctx());
    assert_eq!(ch_insert(&s, &e, &x, 1_000), Ok(ChannelInsert::Refused), "E under A's id: Refused, never Duplicate");
    assert!(!s.channel_message_exists(&x));
    let other = mid_commit::mint(&a, &format!("{SID}:other"));
    assert_eq!(ch_insert(&s, &a, &other, 1_000), Ok(ChannelInsert::Refused), "A's id from another channel");
    assert_eq!(ch_insert(&s, &a, &x, 1_000), Ok(ChannelInsert::Stored), "A's own post lands");
    assert_eq!(ch_insert(&s, &a, &x, 1_000), Ok(ChannelInsert::Duplicate));
    assert_eq!(ch_insert(&s, &e, "0123456789abcdef0123456789abcdef", 1_000), Ok(ChannelInsert::Stored), "legacy ids unchanged");
    assert_eq!(
        s.insert_channel_message(SID, CID, &e, "w", false, 1, None, None, Some(&mid_commit::mint(&a, &ctx())), None, None, None, None, RowV4::NONE),
        Ok(0),
    );
}

#[test]
fn dm_insert_refuses_an_m1_id_both_directions() {
    let (us, f, e) = (kp(3).peer_id(), kp(4).peer_id(), kp(5).peer_id());
    let s = open();
    let from_f = mid_commit::mint(&f, &us);
    assert_eq!(dm_insert(&s, &us, &e, false, &from_f), Err(MID_REFUSED.to_string()), "E's DM under F's id");
    assert_eq!(dm_insert(&s, &us, &f, true, &from_f), Err(MID_REFUSED.to_string()), "F's id filed as ours");
    assert!(dm_insert(&s, &us, &f, false, &from_f).unwrap() > 0, "F's DM to us lands");
    let ours = mid_commit::mint(&us, &f);
    assert_eq!(dm_insert(&s, &us, &f, false, &ours), Err(MID_REFUSED.to_string()), "our id filed as F's");
    assert_eq!(dm_insert(&s, &us, &e, true, &ours), Err(MID_REFUSED.to_string()), "our id to F filed under E");
    assert!(dm_insert(&s, &us, &f, true, &ours).unwrap() > 0, "our DM to F lands");
    let saved = mid_commit::mint(&us, &us);
    assert!(dm_insert(&s, &us, &us, false, &saved).unwrap() > 0, "Saved messages filed unmine by a sibling");
    let ch = mid_commit::mint(&f, &ctx());
    assert_eq!(dm_insert(&s, &us, &f, false, &ch), Err(MID_REFUSED.to_string()), "a channel id as a DM");
}

#[test]
fn reconcile_refuses_an_m1_id_of_another_author() {
    let (us, f, e) = (kp(6).peer_id(), kp(7).peer_id(), kp(8).peer_id());
    let s = open();
    // A mid-less row in E's conversation, as an old build kept it.
    assert!(s.insert_dm(&us, &e, "old", false, 5_000, None, None, None, None, None, None, None, RowV4::NONE).unwrap() > 0);
    let x = mid_commit::mint(&f, &us);
    let extras = crate::node::crypto_handler::SignedExtras { mid: Some(&x), ..Default::default() };
    assert_eq!(
        s.reconcile_dm_by_timestamp(&us, &e, false, "old", 5_000, None, None, None, &extras),
        Err(MID_REFUSED.to_string()),
        "F's id never names E's row",
    );
    assert!(!s.dm_message_exists(&x));
    let mine = mid_commit::mint(&e, &us);
    let extras = crate::node::crypto_handler::SignedExtras { mid: Some(&mine), ..Default::default() };
    assert_eq!(s.reconcile_dm_by_timestamp(&us, &e, false, "old", 5_000, None, None, None, &extras), Ok(true));
}

#[test]
fn repair_sender_refuses_a_sender_the_id_does_not_name() {
    let (a, e) = (kp(9).peer_id(), kp(10).peer_id());
    let s = open();
    let x = mid_commit::mint(&a, &ctx());
    assert_eq!(ch_insert(&s, &a, &x, 1_000), Ok(ChannelInsert::Stored));
    assert_eq!(s.repair_channel_message_sender(&x, &e, false, None, None), Ok(false), "E never takes A's post");
    assert_eq!(s.get_channel_message_sender(&x).as_deref(), Some(a.as_str()));
    assert_eq!(s.repair_channel_message_sender(&x, &a, false, Some("sig"), None), Ok(true));
}

// ── The upgrade sweep (DESIGN 5.3) ──

fn pk_b64(k: &NativeKeypair) -> String {
    use base64::Engine as _;
    base64::engine::general_purpose::STANDARD.encode(k.public_key_protobuf())
}
fn sql_str(s: &str) -> String {
    format!("'{}'", s.replace('\'', "''"))
}
/// A channel row as a 0.14 build stored it: no id rule.
fn raw_ch(s: &MessageStore, cid: &str, sender: &str, pk: Option<&str>, mid: &str, ts: i64, mine: bool) {
    s.conn_execute_for_test(&format!(
        "INSERT INTO channel_messages (server_id, channel_id, sender_id, text, is_mine, timestamp, public_key, message_id)
         VALUES ({}, {}, {}, 'words', {}, {ts}, {}, {})",
        sql_str(SID), sql_str(cid), sql_str(sender), mine as i32, pk.map_or("NULL".into(), sql_str), sql_str(mid),
    ));
}
fn raw_dm(s: &MessageStore, peer: &str, mine: bool, mid: &str, ts: i64) {
    s.conn_execute_for_test(&format!(
        "INSERT INTO messages (peer_id, text, is_mine, timestamp, message_id) VALUES ({}, 'words', {}, {ts}, {})",
        sql_str(peer), mine as i32, sql_str(mid),
    ));
}
fn card(s: &MessageStore, fid: &str, mid: &str, sender: &str, ctx_type: &str, ctx: &str) {
    s.insert_file_metadata(fid, "a", "png", "image/png", 1, 0, true, None, None, Some(mid), ctx_type, ctx, sender, false, 1, None, None, None)
        .expect("card");
}
fn file_cards(s: &MessageStore, mid: &str) -> Vec<String> {
    let mut st = s.conn_for_test().prepare("SELECT sender_id FROM files WHERE message_id = ?1").unwrap();
    st.query_map([mid], |r| r.get::<_, String>(0)).unwrap().map(Result::unwrap).collect()
}
const DAY: i64 = 24 * 60 * 60 * 1000;
/// The sweep's channel finder as it was before cross-channel squats: the squat's own.
fn own_channel(_sid: &str, own: &str, _mid: &str) -> Option<String> {
    Some(own.to_string())
}

#[test]
fn the_sweep_drops_only_non_certifying_m1_rows_and_keeps_their_reactions() {
    let (a, e, us) = (kp(20), kp(21), kp(22));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let x = mid_commit::mint(&a.peer_id(), &ctx());
    raw_ch(&s, CID, &e.peer_id(), Some(&pk_b64(&e)), &x, now - 40 * DAY, false);
    s.conn_execute_for_test(&format!("INSERT INTO message_edits (message_id, old_text, new_text, edited_at) VALUES ({}, 'a', 'b', 1)", sql_str(&x)));
    card(&s, "f-e", &x, &e.peer_id(), "channel", &ctx());
    let _ = s.add_reaction(&x, "👍", &us.peer_id(), now, None, None, crate::storage::messages::StampLimit::stored_now());
    let legacy = "0123456789abcdef0123456789abcdef";
    raw_ch(&s, CID, &e.peer_id(), None, legacy, now, false);
    let dm_x = mid_commit::mint(&a.peer_id(), &us.peer_id());
    raw_dm(&s, &e.peer_id(), false, &dm_x, now - 3 * DAY);
    let swept = s.mid1_sweep(&us.peer_id(), now, &mut own_channel).expect("sweep");
    assert_eq!((swept.channel_rows, swept.dm_rows, swept.file_cards), (1, 1, 1));
    assert!(!s.channel_message_exists(&x), "E's row under A's id goes");
    assert!(!s.dm_message_exists(&dm_x));
    assert!(s.channel_message_exists(legacy), "legacy rows are never swept");
    assert!(file_cards(&s, &x).is_empty(), "E's card goes with it");
    let edits: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM message_edits WHERE message_id = ?1", [&x], |r| r.get(0)).unwrap();
    assert_eq!(edits, 0);
    let reacts: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM message_reactions WHERE message_id = ?1", [&x], |r| r.get(0)).unwrap();
    assert_eq!(reacts, 1, "reactions were made on the id, which names A's post");
}

#[test]
fn the_sweep_keeps_every_honest_row() {
    let (us, f, sib_dev, a) = (kp(23), kp(24), kp(25), kp(26));
    let (u, fp) = (us.peer_id(), f.peer_id());
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let own = mid_commit::mint(&u, &ctx());
    raw_ch(&s, CID, &u, Some(&pk_b64(&us)), &own, now, true);
    let by_sibling = mid_commit::mint(&u, &ctx());
    raw_ch(&s, CID, &sib_dev.peer_id(), Some(&pk_b64(&us)), &by_sibling, now, true);
    let edited = mid_commit::mint(&a.peer_id(), &ctx());
    raw_ch(&s, CID, &sib_dev.peer_id(), Some(&pk_b64(&a)), &edited, now, false);
    let repaired = mid_commit::mint(&a.peer_id(), &ctx());
    raw_ch(&s, CID, &a.peer_id(), None, &repaired, now, false);
    card(&s, "f-a", &repaired, &a.peer_id(), "channel", &ctx());
    let received = mid_commit::mint(&fp, &u);
    raw_dm(&s, &fp, false, &received, now);
    let ours = mid_commit::mint(&u, &fp);
    raw_dm(&s, &fp, true, &ours, now);
    let saved_mine = mid_commit::mint(&u, &u);
    raw_dm(&s, &u, true, &saved_mine, now);
    let saved_unmine = mid_commit::mint(&u, &u);
    raw_dm(&s, &u, false, &saved_unmine, now);
    let echo = mid_commit::mint(&u, &fp);
    raw_dm(&s, &fp, true, &echo, now);
    let swept = s.mid1_sweep(&u, now, &mut own_channel).expect("sweep");
    assert_eq!(swept, crate::storage::messages::Swept::default(), "nothing honest goes");
    for (mid, what) in [(&own, "own post"), (&by_sibling, "a sibling's post"), (&edited, "an edited row"), (&repaired, "a repaired row")] {
        assert!(s.channel_message_exists(mid), "{what}");
    }
    for (mid, what) in [(&received, "received DM"), (&ours, "our DM"), (&saved_mine, "Saved, mine"), (&saved_unmine, "Saved, filed unmine"), (&echo, "a sibling's echo")] {
        assert!(s.dm_message_exists(mid), "{what}");
    }
    assert_eq!(file_cards(&s, &repaired), vec![a.peer_id()], "the author's card stays");
}

#[test]
fn the_sweep_commits_with_its_mark_and_runs_once_per_database() {
    let (a, e, us) = (kp(27), kp(28), kp(29));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let x = mid_commit::mint(&a.peer_id(), &ctx());
    raw_ch(&s, CID, &e.peer_id(), None, &x, now, false);
    s.conn_execute_for_test("DROP TABLE mid_sweep_reask");
    assert!(s.mid1_sweep(&us.peer_id(), now, &mut own_channel).is_err(), "a failure before the commit");
    assert!(s.channel_message_exists(&x), "rolls the removal back");
    assert!(!s.mid1_swept(), "and sets no mark");
    s.conn_execute_for_test("CREATE TABLE mid_sweep_reask (kind TEXT NOT NULL, a TEXT NOT NULL, b TEXT NOT NULL, created_at INTEGER NOT NULL, PRIMARY KEY (kind, a, b))");
    mid_commit::sweep_once(&s, &us.peer_id(), &Default::default());
    assert!(!s.channel_message_exists(&x) && s.mid1_swept());
    raw_ch(&s, CID, &e.peer_id(), None, &mid_commit::mint(&a.peer_id(), &ctx()), now, false);
    mid_commit::sweep_once(&s, &us.peer_id(), &Default::default());
    let left: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(left, 1, "a swept database is never scanned again");
}

#[test]
fn the_sweep_waits_for_each_swept_id_by_id() {
    let (a, e, us) = (kp(30), kp(31), kp(32));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let mut swept = Vec::new();
    // The squats' own dates say nothing of the real posts': none is kept as a point.
    for (cid, age) in [(CID, 1), (CID, 2), ("other", 5)] {
        let mid = mid_commit::mint(&a.peer_id(), &format!("{SID}:{cid}"));
        raw_ch(&s, cid, &e.peer_id(), None, &mid, now - age * DAY, false);
        swept.push((cid, mid, now - 40 * DAY));
    }
    s.conn_execute_for_test(&format!(
        "INSERT INTO channel_window_marks (server_id, channel_id, kept_from) VALUES ({}, 'other', {})",
        sql_str(SID), now - 2 * DAY,
    ));
    let dm_x = mid_commit::mint(&a.peer_id(), &us.peer_id());
    raw_dm(&s, &e.peer_id(), true, &dm_x, now - 50 * DAY);
    raw_dm(&s, &a.peer_id(), false, "0123456789abcdef0123456789abc321", now);
    s.mid1_sweep(&us.peer_id(), now, &mut own_channel).expect("sweep");
    let mut both = vec![swept[0].1.clone(), swept[1].1.clone()];
    both.sort();
    assert_eq!(s.mid_reask_waits("ch", SID, CID), both, "each swept id, by id");
    assert_eq!(s.mid_reask_waits("ch", SID, "other"), vec![swept[2].1.clone()], "below a window too: the squat's date is no bound");
    assert_eq!(s.mid_reask_waits("dm", &a.peer_id(), ""), vec![dm_x.clone()], "asked of A, whose DM the id names");
    assert_eq!(s.take_mid_reask("ch", SID, CID, "dev-1", now), Some(both.clone()), "the ids, for the holder asked");
    assert_eq!(s.take_mid_reask("ch", SID, CID, "dev-1", now), None, "once a session for that device");
    assert_eq!(s.take_mid_reask("ch", SID, CID, "dev-2", now), Some(both), "another holder is asked too");
    // A chain ending (not the re-ask's, or the re-ask's answer died) settles nothing.
    s.answered_mid_reask("ch", SID, CID);
    assert_eq!(s.mid_reask_waits("ch", SID, CID).len(), 2, "the swept posts are not back: kept");
    ch_insert(&s, &a.peer_id(), &swept[0].1, swept[0].2).unwrap();
    s.answered_mid_reask("ch", SID, CID);
    assert_eq!(s.mid_reask_waits("ch", SID, CID), vec![swept[1].1.clone()], "one of two back: the other still waited for");
    assert_eq!(s.take_mid_reask("ch", SID, CID, "dev-3", now), Some(vec![swept[1].1.clone()]), "only what is still missing is asked");
    ch_insert(&s, &a.peer_id(), &swept[1].1, swept[1].2).unwrap();
    s.answered_mid_reask("ch", SID, CID);
    assert!(s.mid_reask_waits("ch", SID, CID).is_empty(), "every swept post back: cleared");
    assert_eq!(s.take_mid_reask("ch", SID, CID, "dev-4", now), None);
    // DMs: once a session per device asked, given up after a week.
    let convo = a.peer_id();
    assert!(s.take_mid_reask("dm", &convo, "", "dev-1", now).is_some());
    assert!(s.take_mid_reask("dm", &convo, "", "dev-1", now).is_none(), "once a session for that device");
    assert!(s.take_mid_reask("dm", &convo, "", "dev-2", now).is_some(), "another device of the friend is asked too");
    assert_eq!(s.take_mid_reask("dm", &convo, "", "dev-3", now + 8 * DAY), None, "given up after a week");
    let gone: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM mid_sweep_gone WHERE kind = 'dm'", [], |r| r.get(0)).unwrap();
    assert_eq!(gone, 0, "a given-up re-ask leaves no ids behind");
}

#[test]
fn a_flood_of_swept_ids_is_asked_a_bounded_page_at_a_time() {
    let (a, e, us) = (kp(33), kp(34), kp(35));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let n = crate::storage::messages::REASK_IDS_MAX + 5;
    for _ in 0..n {
        raw_ch(&s, CID, &e.peer_id(), None, &mid_commit::mint(&a.peer_id(), &ctx()), now, false);
    }
    assert_eq!(s.mid1_sweep(&us.peer_id(), now, &mut own_channel).expect("sweep").channel_rows, n);
    let asked = s.take_mid_reask("ch", SID, CID, "dev-1", now).expect("asked");
    assert_eq!(asked.len(), crate::storage::messages::REASK_IDS_MAX, "one session asks one holder for a bounded set");
}

#[test]
fn the_reask_table_is_an_additive_migration() {
    let dir = crate::test_tmp::tempdir().unwrap();
    let path = dir.path().join("old.db").to_string_lossy().to_string();
    let pass = "ab".repeat(32);
    {
        let s = MessageStore::open(&path, &pass).unwrap();
        raw_dm(&s, "friend", false, "0123456789abcdef0123456789abcdef", 1);
        s.conn_execute_for_test("DROP TABLE mid_sweep_reask");
        s.conn_execute_for_test("DROP TABLE mid_sweep_gone");
        s.conn_execute_for_test("DELETE FROM app_settings");
    }
    let s = MessageStore::open(&path, &pass).expect("an older database opens");
    assert!(s.dm_message_exists("0123456789abcdef0123456789abcdef"), "its rows survive");
    assert!(s.mid_reask_waits("dm", "x", "").is_empty());
    mid_commit::sweep_once(&s, "us", &Default::default());
    assert!(s.mid1_swept());
}

// ── Source guards (DESIGN 7.7) ──

fn src(rel: &str) -> String {
    let p = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src").join(rel);
    let s = std::fs::read_to_string(&p).unwrap_or_else(|e| panic!("read {rel}: {e}")).replace("\r\n", "\n");
    s[..s.find("\n#[cfg(test)]\nmod ").unwrap_or(s.len())].to_string()
}

/// DESIGN 5.3: the sweep is a whole-table scan, so it runs in a blocking job, after the
/// resolver is warm (it reads a row's author through it) and before the first connect.
#[test]
fn the_sweep_runs_off_the_event_loop_after_the_warm_up() {
    let swarm = src("node/swarm.rs");
    let warm = swarm.find("super::resolver::warm_from_store(&store);").expect("the warm-up");
    let sweep = swarm.find("super::mid_commit::sweep_once(").expect("the sweep");
    let job = swarm[..sweep].rfind("tokio::task::spawn_blocking(move ||").expect("a blocking job");
    assert!(warm < job && sweep - job < 200, "the sweep runs inline, or before the warm-up");
    assert!(swarm[sweep..].find(".await;").is_some_and(|at| at < 200), "the start waits for the sweep");
    assert_eq!(swarm.matches("sweep_once(").count(), 1);
}
fn body<'a>(s: &'a str, from: &str) -> &'a str {
    let at = s.find(from).unwrap_or_else(|| panic!("missing {from}"));
    let rest = &s[at..];
    let end = if s[..at].ends_with('\n') { "\n}\n" } else { "\n    }\n" };
    &rest[..rest.find(end).unwrap_or(rest.len())]
}
fn before(hay: &str, first: &str, then: &str, what: &str) {
    let a = hay.find(first).unwrap_or_else(|| panic!("{what}: missing {first}"));
    let b = hay.find(then).unwrap_or_else(|| panic!("{what}: missing {then}"));
    assert!(a < b, "{what}: {first} must come before {then}");
}

#[test]
fn every_row_writer_and_signature_judges_the_id() {
    let store = src("storage/messages.rs");
    before(body(&store, "pub fn insert_dm("), "dm_mid_refused(", "INSERT OR IGNORE INTO messages", "insert_dm");
    before(body(&store, "pub fn insert_channel_message_judged("), "channel_mid_refused(", "INSERT OR IGNORE INTO channel_messages", "insert_channel_message_judged");
    before(body(&store, "pub(crate) fn reconcile_dm_by_timestamp("), "dm_mid_refused(", "UPDATE messages", "reconcile_dm_by_timestamp");
    before(body(&store, "pub fn repair_channel_message_sender("), "channel_mid_refused(", "UPDATE channel_messages", "repair_channel_message_sender");
    let crypto = src("node/crypto_handler.rs");
    for f in ["pub(crate) fn sign_message_versioned(", "pub(crate) fn verify_message_signature_v2("] {
        before(body(&crypto, f), "well_formed()", "mid_names_another(", f);
        before(body(&crypto, f), "mid_names_another(", "message_signing_payload_v2(", f);
    }
}

#[test]
fn every_live_new_row_site_asks_the_cut_over_and_no_arm_shows_a_refusal() {
    let ops = src("node/message_ops.rs");
    before(body(&ops, "pub(crate) async fn handle_envelope_channel_message("), "live_legacy_held_back(", "persist_incoming_channel_message(", "C1");
    assert!(!body(&ops, "fn persist_incoming_channel_message(").contains("unwrap_or(ChannelInsert::Duplicate)"), "C1 maps a refusal to a duplicate");
    let swarm = src("node/swarm.rs");
    let d1 = body(&swarm, "Ok(MessageEnvelope::DirectMessage { inner }) => {");
    before(d1, "live_legacy_held_back(", "store.insert_dm(", "D1");
    before(d1, "if !shown {\n                        return;", "NetworkEvent::MessageReceived {", "D1 emit");
    assert_eq!(swarm.matches("live_legacy_held_back(").count(), 2, "D1 and the D2 sentinel");
    let fetch = src("node/fetch.rs");
    assert_eq!(fetch.matches("live_legacy_held_back(").count(), 3, "C2, D3 and the push sentinel");
}

#[test]
fn every_remote_card_writer_sits_behind_the_card_rule() {
    let swarm = src("node/swarm.rs");
    before(body(&swarm, "Ok(MessageEnvelope::FileHeader { inner }) => {"), "card_mid_refused(", "insert_file_metadata(", "K1 Olm");
    let fh = src("node/file_handler.rs");
    before(body(&fh, "pub(crate) async fn handle_envelope_file_header("), "card_mid_refused(", "insert_file_metadata(", "K2 MLS");
    assert!(body(&fh, "pub(crate) fn synced_file_meta<'a>(").contains("card_mid_refused("), "K4 synced cards");
    let fetch = src("node/fetch.rs");
    assert!(fetch.contains("file_commit::card_mid_refused("), "K3 push");
    for (file, n) in [("node/sync_handler.rs", 1), ("node/dm_sync.rs", 1)] {
        let s = src(file);
        assert_eq!(s.matches("insert_file_metadata(").count(), n, "{file}: a card writer the guard does not know");
        before(&s, "synced_file_meta(", "insert_file_metadata(", file);
    }
}

// ── The mint FFI and the send refusal (DESIGN 6.1, 7.4) ──

#[test]
fn a_new_send_under_a_legacy_or_foreign_id_is_refused_and_the_mint_never_waits_on_the_node() {
    use crate::api::network::{mint_channel_message_id, mint_dm_message_id, refuse_unminted_id, set_mint_master};
    let (us, f) = (kp(41).peer_id(), kp(42).peer_id());
    set_mint_master(Some(us.clone()));
    // Another FFI call holds the node mutex (a send behind a full command channel).
    let held = crate::api::network::get_node().lock().unwrap_or_else(|p| p.into_inner());
    let ch = mint_channel_message_id(SID.into(), CID.into()).expect("mints without the node mutex");
    let dm = mint_dm_message_id(f.clone()).expect("mints without the node mutex");
    drop(held);
    assert!(mid_commit::certifies(&ch, &us, &ctx()) && mid_commit::certifies(&dm, &us, &f), "minted for us and the target");
    assert!(refuse_unminted_id(&ch, &ctx()).is_ok() && refuse_unminted_id(&dm, &f).is_ok());
    assert!(refuse_unminted_id("0123456789abcdef0123456789abcdef", &ctx()).is_err(), "a legacy id is no new post's");
    assert!(refuse_unminted_id(&ch, &format!("{SID}:other")).is_err(), "nor another channel's id");
    assert!(refuse_unminted_id(&mid_commit::mint(&f, &ctx()), &ctx()).is_err(), "nor another author's");
    set_mint_master(None);
    assert!(mint_dm_message_id(f).is_err(), "nothing mints while the node is down");
}

#[test]
fn a_synced_card_under_another_authors_m1_id_is_refused() {
    let (a, e) = (kp(43).peer_id(), kp(44).peer_id());
    let s = open();
    let x = mid_commit::mint(&a, &ctx());
    let card = |author: &str| -> crate::node::types::SyncFileMetaItem {
        let sha = crate::node::file_commit::sha256_hex(b"bytes");
        let fid = crate::node::file_commit::file_id_for(&crate::node::file_commit::FileCommit {
            author, mid: &x, size: 5, sha256: &sha, name: "a.txt", ext: "txt", vthumb: None,
        });
        serde_json::from_value(serde_json::json!({
            "fid": fid, "name": "a.txt", "ext": "txt", "mime": "text/plain", "size": 5, "img": false,
            "mid": x, "ts": 1, "sender": author, "sha256": sha,
        }))
        .expect("card")
    };
    let theirs = card(&e);
    assert!(crate::node::file_handler::synced_file_meta(&s, Some(&theirs), Some(&theirs.fid), Some(&x), &e, &ctx()).is_none());
    let ours = card(&a);
    assert!(crate::node::file_handler::synced_file_meta(&s, Some(&ours), Some(&ours.fid), Some(&x), &a, &ctx()).is_some());
}

/// A swept squat's id still names the REAL post: the card its own author hung under it
/// (and that card's bytes) is the real post's, and survives the sweep; a foreign card goes.
#[test]
fn the_sweep_keeps_the_real_authors_card_under_a_swept_squat() {
    let (a, e, us) = (kp(60), kp(61), kp(62));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let x = mid_commit::mint(&a.peer_id(), &ctx());
    raw_ch(&s, CID, &e.peer_id(), Some(&pk_b64(&e)), &x, now - DAY, false);
    card(&s, "f-a", &x, &a.peer_id(), "channel", &ctx());
    card(&s, "f-e", &x, &e.peer_id(), "channel", &ctx());
    assert!(!mid_commit::refused(&x, &a.peer_id(), &ctx()), "precondition: A's card passes the card rule");
    // The same in a DM: the friend's card under its own id stays, E's goes.
    let dm_x = mid_commit::mint(&a.peer_id(), &us.peer_id());
    raw_dm(&s, &e.peer_id(), false, &dm_x, now - DAY);
    card(&s, "d-a", &dm_x, &a.peer_id(), "dm", &a.peer_id());
    card(&s, "d-e", &dm_x, &e.peer_id(), "dm", &e.peer_id());
    s.conn_execute_for_test("UPDATE files SET disk_path = '/nonexistent/sec300/' || file_id || '.png', completed_at = 1");
    let swept = s.mid1_sweep(&us.peer_id(), now, &mut own_channel).expect("sweep");
    assert_eq!((swept.channel_rows, swept.dm_rows, swept.file_cards), (1, 1, 2), "E's rows and E's cards go");
    assert_eq!(file_cards(&s, &x), vec![a.peer_id()], "the sweep kept the real author's own card");
    assert_eq!(file_cards(&s, &dm_x), vec![a.peer_id()], "and the friend's own DM card");
    let mut paths = swept.file_paths.clone();
    paths.sort();
    assert_eq!(paths, vec!["/nonexistent/sec300/d-e.png".to_string(), "/nonexistent/sec300/f-e.png".to_string()], "only E's bytes are erased");
}

fn by_id_item(mid: Option<&str>, ts: i64) -> crate::node::types::SyncMessageItem {
    let mut v = serde_json::json!({ "s": "a", "t": "x", "ts": ts });
    if let Some(mid) = mid {
        v["mid"] = mid.into();
    }
    serde_json::from_value(v).unwrap()
}

/// M1 (review) fix: a by-id answer lands only the ids asked, nothing else a holder adds.
#[test]
fn a_by_id_page_lands_only_the_ids_asked() {
    use crate::node::channel_asks::Shape;
    let shape = Shape::Ids { ids: vec!["asked".to_string()] };
    let fits = |items: &[crate::node::types::SyncMessageItem]| crate::node::sync_handler::page_fits_ask(&shape, items, None);
    assert!(fits(&[by_id_item(Some("asked"), 1)]));
    assert!(fits(&[]), "a holder lacking it answers empty");
    assert!(!fits(&[by_id_item(Some("asked"), 1), by_id_item(Some("other"), 2)]), "an id not asked refuses the page");
    assert!(!fits(&[by_id_item(None, 1)]), "an item naming no id refuses the page");
}

/// A by-id row below where we hold the channel whole (a window, hole or retention arm)
/// never lands: we would vouch for the history between it and our rows.
#[test]
fn a_by_id_row_lands_only_where_we_hold_the_channel_whole() {
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let mut items = vec![by_id_item(Some("old"), now - 40 * DAY), by_id_item(Some("kept"), now - DAY)];
    crate::node::sync_handler::keep_where_held_whole(&s, SID, CID, &mut items);
    assert_eq!(items.len(), 2, "a whole holder lands both");
    s.conn_execute_for_test(&format!(
        "INSERT INTO channel_window_marks (server_id, channel_id, kept_from) VALUES ({}, {}, {})",
        sql_str(SID), sql_str(CID), now - 2 * DAY,
    ));
    crate::node::sync_handler::keep_where_held_whole(&s, SID, CID, &mut items);
    assert_eq!(items.iter().filter_map(|i| i.mid.clone()).collect::<Vec<_>>(), vec!["kept".to_string()], "the row below the window does not land");
}

/// The by-id asks go to the catch-up's holder in pages of at most 32 ids, recorded as asks
/// aside; never to a known 0.14 app, whose empty nonce-less answer would take another ask.
#[test]
fn the_by_id_reask_skips_old_apps_and_pages_its_ids() {
    use crate::node::channel_asks::{ChannelAsks, DeferredAsk};
    let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
    let mut asks = ChannelAsks::default();
    let ids: Vec<String> = (0..40).map(|i| format!("m1{i:056}")).collect();
    let ask = |device: &str| DeferredAsk { nonce: 1, device: device.into(), sid: SID.into(), cid: CID.into(), from_row: None, cont: None, changes: false, paced: false, lost: None };
    let now = std::time::Instant::now();
    asks.note_legacy("old-app");
    crate::node::sync_handler::reask_by_id(&mut asks, &tx, &mut crate::node::sync_handler::Via::Carry, &ask("old-app"), &ids, now);
    assert!(rx.try_recv().is_err(), "a 0.14 app is never asked by id");
    crate::node::sync_handler::reask_by_id(&mut asks, &tx, &mut crate::node::sync_handler::Via::Carry, &ask("new-app"), &ids, now);
    let mut sent = 0;
    while rx.try_recv().is_ok() {
        sent += 1;
    }
    assert_eq!(sent, 2, "40 ids in pages of 32");
}

/// The by-id arm of `receive_channel_page` filters to where we hold the channel whole
/// before anything lands, and settles the re-ask on its answer.
#[test]
fn the_by_id_arm_filters_before_it_lands() {
    let sync = src("node/sync_handler.rs");
    let arm = &sync[sync.find("        Shape::Ids { .. } => {").expect("the by-id arm")..];
    let arm = &arm[..arm.find("        Shape::Desc {").expect("its end")];
    let filter = arm.find("keep_where_held_whole(store, sid, cid, &mut page.messages);").expect("the held-whole filter");
    let land = arm.find("land_rows(").expect("the landing");
    assert!(filter < land, "rows land before the filter");
    assert!(arm.contains("store.answered_mid_reask(\"ch\", sid, cid);"));
}

/// The channel a swept id names: the squat's own first, any readable one of the server by
/// any identity that was a member, none when the post lives where we may not read.
#[test]
fn a_swept_id_is_asked_for_in_the_channel_it_names() {
    let (a, e, us) = (kp(70), kp(71), kp(72));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let real = mid_commit::mint(&a.peer_id(), &format!("{SID}:{CID}"));
    let hidden = mid_commit::mint(&a.peer_id(), &format!("{SID}:hidden"));
    raw_ch(&s, "other", &e.peer_id(), None, &real, now, false);
    raw_ch(&s, "other", &e.peer_id(), None, &hidden, now, false);
    // We read CID and "other", never "hidden"; A and E were members.
    let scope = mid_commit::SweepScope { channels: vec!["other".into(), CID.into()], authors: vec![e.peer_id(), a.peer_id()] };
    let scopes = std::collections::HashMap::from([(SID.to_string(), scope.clone())]);
    let mut budget = mid_commit::NAMED_HASH_BUDGET;
    assert_eq!(mid_commit::named_channel(&real, SID, "other", &scope, &mut budget).as_deref(), Some(CID));
    assert_eq!(mid_commit::named_channel(&hidden, SID, "other", &scope, &mut budget), None, "a channel we may not read");
    let mut none = 0;
    assert_eq!(mid_commit::named_channel(&real, SID, "other", &scope, &mut none), None, "past the budget only the squat's own channel");
    mid_commit::sweep_once(&s, &us.peer_id(), &scopes);
    assert_eq!(s.mid_reask_waits("ch", SID, CID), vec![real.clone()], "asked where A posted it");
    assert!(s.mid_reask_waits("ch", SID, "other").is_empty(), "never in the squat's channel");
    assert!(s.mid_reask_waits("ch", SID, "hidden").is_empty(), "nothing for a channel we may not read");
    let waiting: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM mid_sweep_gone", [], |r| r.get(0)).unwrap();
    assert_eq!(waiting, 1, "the unreadable post's id is asked nowhere");
}

/// The DM twin: an id copied into another conversation is asked of the friend it names
/// (A wrote it to us), not of the conversation the copy sat in; none held, nobody asked.
#[test]
fn a_dm_squat_copied_from_another_conversation_asks_the_friend_it_names() {
    let (a, e, f, us) = (kp(73), kp(74), kp(75), kp(76));
    let s = open();
    let now = crate::node::frame_auth::now_ms();
    let from_a = mid_commit::mint(&a.peer_id(), &us.peer_id());
    raw_dm(&s, &a.peer_id(), false, "0123456789abcdef0123456789abc320", now);
    raw_dm(&s, &e.peer_id(), false, &from_a, now);
    let from_f = mid_commit::mint(&f.peer_id(), &us.peer_id());
    raw_dm(&s, &e.peer_id(), false, &from_f, now);
    s.mid1_sweep(&us.peer_id(), now, &mut own_channel).expect("sweep");
    assert_eq!(s.mid_reask_waits("dm", &a.peer_id(), ""), vec![from_a], "asked of A, whose DM it is");
    assert!(s.mid_reask_waits("dm", &e.peer_id(), "").is_empty(), "never of E, who copied it");
    let gone: i64 = s.conn_for_test().query_row("SELECT COUNT(*) FROM mid_sweep_gone", [], |r| r.get(0)).unwrap();
    assert_eq!(gone, 1, "F's id names no conversation we hold: asked of nobody");
}

/// The send-time gate: a by-id ask leaves only for a channel we may read now.
#[test]
fn no_by_id_ask_leaves_for_a_channel_we_may_not_read() {
    use crate::node::channel_asks::{ChannelAsks, DeferredAsk, Shape, Slot};
    for (readable, want) in [(false, 1), (true, 2)] {
        let mut asks = ChannelAsks::default();
        let nonce = asks.record(SID, CID, "holder", Slot::Catch, Shape::Asc { after: None, from_row: None, walk: false }, None, std::time::Instant::now()).unwrap();
        let d = DeferredAsk { nonce, device: "holder".into(), sid: SID.into(), cid: CID.into(), from_row: None, cont: None, changes: false, paced: false, lost: None };
        let request = crate::node::history_peek::newer_request(SID, CID, &(1, "m".to_string()), nonce);
        let built = crate::node::sync_handler::BuiltAsk { request, digest: None, held: None, reask: vec![format!("m1{:056}", 1)] };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let mut budget = crate::node::frame_budget::FrameBudget::default();
        crate::node::sync_handler::finish_change_digests(&mut asks, vec![(d, Some(built))], &tx, &mut budget, "me-dev", &|_, _| readable);
        let mut sent = 0;
        while rx.try_recv().is_ok() {
            sent += 1;
        }
        assert_eq!(sent, want, "readable {readable}: the catch-up, and the by-id ask only where we may read");
    }
}

