//! T4: the history window and server message retention (e15-t9t4).

use crate::identity::native_identity::NativeKeypair;
use crate::node::crypto_handler::{sign_message_versioned, SignedExtras};
use crate::storage::messages::{retention_arm, window_bound, ChannelInsert, HistoryReason, KEEP_GRACE_MS};
use crate::storage::MessageStore;

const SID: &str = "t4srv";
const CID: &str = "t4srv-general";
const MIN: i64 = 60 * 1000;
const DAY: i64 = 24 * 60 * MIN;

fn author() -> NativeKeypair {
    NativeKeypair::from_secret_bytes(&[0x5au8; 32])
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

/// A signed post of `SID/cid` at `ts`, through the one insert.
fn post_in(store: &MessageStore, cid: &str, ts: i64, mid: &str) -> ChannelInsert {
    let kp = author();
    let order_us = ts * 1000;
    let extras = SignedExtras { mid: Some(mid), reply_to: None, file_id: None, order_us: Some(order_us), lp_digest: None, album: None, blob_pin: None, ext: None };
    let (sig, pk) = sign_message_versioned(&kp, &pk_b64(&kp), "ch", &format!("{SID}:{cid}"), &kp.peer_id(), ts, &extras, "x");
    store
        .insert_channel_message_judged(SID, cid, &kp.peer_id(), "x", false, ts, sig.as_deref(), pk.as_deref(), Some(mid), None, None, Some(order_us), None, crate::storage::messages::RowV4::NONE)
        .expect("insert")
}

fn post(store: &MessageStore, ts: i64, mid: &str) -> ChannelInsert {
    post_in(store, CID, ts, mid)
}

fn mid(i: usize) -> String {
    format!("{:032x}", 0x7400_0000_u64 + i as u64)
}

fn rows(store: &MessageStore) -> i64 {
    store.conn_for_test().query_row("SELECT COUNT(*) FROM channel_messages WHERE server_id = ?1", [SID], |r| r.get(0)).unwrap()
}

fn plant_mark(store: &MessageStore, cid: &str, kept_from: i64) {
    store
        .conn_for_test()
        .execute("INSERT OR REPLACE INTO channel_window_marks (server_id, channel_id, kept_from) VALUES (?1, ?2, ?3)", rusqlite::params![SID, cid, kept_from])
        .unwrap();
}

fn check_top(store: &MessageStore, cid: &str) -> Option<i64> {
    store
        .conn_for_test()
        .query_row("SELECT top_ts FROM channel_history_known WHERE server_id = ?1 AND channel_id = ?2 AND source = 'check'", [SID, cid], |r| r.get(0))
        .ok()
}

fn count(store: &MessageStore, table: &str) -> i64 {
    store.conn_for_test().query_row(&format!("SELECT COUNT(*) FROM {table}"), [], |r| r.get(0)).unwrap()
}

// ── the window ──────────────────────────────────────────────────────────────────

/// A stored mark is an arm of `channel_held_from`: the device vouches from its oldest row
/// at or after it.
#[test]
fn window_mark_feeds_channel_held_from() {
    let s = open();
    let t = now();
    post(&s, t - 3 * DAY, &mid(1));
    post(&s, t - DAY, &mid(2));
    assert_eq!(s.channel_held_from(SID, CID), None, "precondition: a whole channel vouches from its start");
    plant_mark(&s, CID, t - 2 * DAY);
    assert_eq!(s.channel_held_from(SID, CID), Some(t - DAY));
    assert!(s.window_binds(SID, CID));
}

/// A channel younger than the window loses nothing, keeps no mark and stays a full holder.
#[test]
fn young_channel_gets_no_window_mark() {
    let s = open();
    let t = now();
    post(&s, t - DAY, &mid(1));
    s.set_history_window(Some(7), t).unwrap();
    let done = s.prune_below_window_at(t, t).unwrap();
    assert_eq!(done.messages, 0);
    assert_eq!(s.window_mark(SID, CID), None);
    assert_eq!(s.channel_held_from(SID, CID), None);
}

/// N1: the window's bound and the retention arm step by UTC days, so two members whose
/// clocks differ by minutes compute the same point and vouch from the same row.
#[test]
fn the_window_and_the_retention_arm_are_day_aligned() {
    let noon = 20_000 * DAY + 12 * 60 * MIN;
    for days in [7, 30, 365] {
        assert_eq!(window_bound(noon, days), window_bound(noon + 10 * MIN, days), "{days}: window");
        assert_eq!(retention_arm(noon, days), retention_arm(noon - 10 * MIN, days), "{days}: retention");
        assert_eq!(window_bound(noon, days) % DAY, 0, "{days}: not at a day's start");
    }
    assert_eq!(retention_arm(noon, 30), window_bound(noon, 30) - KEEP_GRACE_MS);
    // Two copies, their clocks ten minutes apart, compute one band.
    let (a, b) = (open(), open());
    for s in [&a, &b] {
        s.set_server_retention(SID, Some((0, 30))).unwrap();
    }
    assert_eq!(a.retention_band(SID, noon), b.retention_band(SID, noon + 10 * MIN));
    assert_eq!(a.retention_band(SID, noon).map(|(_, arm)| arm % DAY), Some(0));
}

/// Every path: the one insert refuses a row older than the window less its grace, and the
/// refusal raises the mark past it (the device never vouches for what it lacks); the
/// shared pre-check (`channel_floor_refuses`, run by the header, reaction, sync and push
/// arms) refuses it too.
#[test]
fn an_insert_below_the_window_is_refused_and_raises_the_mark() {
    let s = open();
    let t = now();
    crate::storage::messages::trust_clock_for_test(t);
    s.set_history_window(Some(30), t).unwrap();
    let refused_below = window_bound(t, 30) - KEEP_GRACE_MS;
    assert_eq!(post(&s, refused_below - 1, &mid(1)), ChannelInsert::Cleared);
    assert_eq!(s.window_mark(SID, CID), Some(refused_below), "the refusal kept no mark");
    assert!(s.channel_floor_refuses(SID, "other", refused_below - 5, None), "the pre-check let a windowed row through");
    assert_eq!(s.window_mark(SID, "other"), Some(refused_below - 4));
    assert_eq!(post(&s, refused_below, &mid(2)), ChannelInsert::Stored, "the grace refused a late row");
}

/// A late post within the grace lands; the next prune takes it and the mark rises past it.
#[test]
fn a_late_post_within_the_grace_lands_and_goes_with_the_next_prune() {
    let s = open();
    let t = now();
    s.set_history_window(Some(7), t).unwrap();
    let w = window_bound(t, 7);
    assert_eq!(post(&s, w - 60 * MIN, &mid(1)), ChannelInsert::Stored);
    post(&s, w + 60 * MIN, &mid(2));
    let done = s.prune_below_window_at(t, t).unwrap();
    assert_eq!(done.messages, 1);
    assert_eq!(s.window_mark(SID, CID), Some(w - 60 * MIN + 1));
    assert_eq!(s.channel_held_from(SID, CID), Some(w + 60 * MIN));
}

/// A prune takes the rows with what hangs off them and marks its newest; it is not a
/// clear: no floor, no cleared id, no count.
#[test]
fn prune_below_window_marks_its_newest_row_and_writes_no_floor() {
    let s = open();
    let t = now();
    for i in 0..5 {
        post(&s, t - (40 - i) * DAY, &mid(i as usize));
    }
    post(&s, t - DAY, &mid(9));
    s.add_reaction(&mid(1), "👍", "bob", t - 30 * DAY, None, None, crate::storage::messages::StampLimit::stored_now()).unwrap();
    s.set_history_window(Some(30), t).unwrap();
    let done = s.prune_below_window_at(t, t).unwrap();
    assert_eq!(done.messages, 5);
    assert_eq!(rows(&s), 1);
    assert_eq!(s.window_mark(SID, CID), Some(t - 36 * DAY + 1));
    assert_eq!(count(&s, "message_reactions"), 0, "a pruned row's reaction stayed");
    for table in ["channel_floors", "channel_cleared_ids", "channel_cleared_senders", "channel_cleared_days", "channel_cleared_tail"] {
        assert_eq!(count(&s, table), 0, "a window prune wrote {table}");
    }
    assert_eq!(s.channel_floor(SID, CID), None);
}

/// N8: both prunes wait while our clock is more than a day past the newest row another
/// identity sent us this run, or when none came yet; a skipped prune only delays.
#[test]
fn a_prune_waits_when_our_clock_ran_ahead() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.set_history_window(Some(30), t).unwrap();
    assert_eq!(s.prune_below_window_at(t, i64::MIN).unwrap().messages, 0, "pruned with no peer row this run");
    assert_eq!(s.prune_below_window_at(t, t - 2 * DAY).unwrap().messages, 0, "pruned on a clock two days ahead");
    assert_eq!(rows(&s), 1);
    // Retention alike.
    let r = open();
    post(&r, t - 40 * DAY, &mid(2));
    r.note_retention_seen(SID, t).unwrap();
    r.conn_for_test().execute("UPDATE server_retention_seen SET seen_row = 0", []).unwrap();
    r.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(r.prune_retention_at(SID, t, i64::MIN).unwrap().messages, 0, "retention pruned with no peer row");
    assert_eq!(r.prune_retention_at(SID, t, t - 2 * DAY).unwrap().messages, 0, "retention pruned on a clock ahead");
    // Controls: a clock near a peer's prunes.
    assert_eq!(s.prune_below_window_at(t, t - DAY + MIN).unwrap().messages, 1);
    assert_eq!(r.prune_retention_at(SID, t, t).unwrap().messages, 1);
}

/// A narrow takes a hole the window now covers into the mark (one transaction): it would
/// ask for rows the device refuses.
#[test]
fn absorb_turns_a_hole_below_the_window_into_the_mark() {
    let s = open();
    let t = now();
    post(&s, t - 9 * DAY, &mid(1));
    s.note_top_page(SID, CID, true, true, Some((t - 9 * DAY, mid(1).as_str()))).unwrap();
    assert!(s.channel_hole(SID, CID).is_some(), "precondition: a hole");
    let change = s.set_history_window(Some(7), t).unwrap();
    assert!(change.narrowed && !change.widened);
    assert_eq!(s.channel_hole(SID, CID), None, "the hole stayed below the window");
    assert_eq!(s.window_mark(SID, CID), Some(t - 9 * DAY + 1), "the mark is the hole's vouch point");
    assert_eq!(s.channel_history_coverage(SID, CID).unwrap().map(|c| c.reason), Some(HistoryReason::Window));
}

/// A widen turns every mark into a hole topped at the row the channel vouched from (an
/// eager hole for a channel that held none), and a cleared channel's into a stretch above
/// its floor; the check goes with it.
#[test]
fn widen_turns_every_mark_into_a_hole_topped_at_x() {
    let s = open();
    let t = now();
    post_in(&s, "cleared", t - 50 * DAY, &mid(2));
    s.clear_history_in(Some(SID), &[], t - 40 * DAY).unwrap();
    post_in(&s, "cleared", t - 3 * DAY, &mid(3));
    post(&s, t - 5 * DAY, &mid(1));
    plant_mark(&s, CID, t - 6 * DAY);
    plant_mark(&s, "empty", t - 6 * DAY);
    plant_mark(&s, "cleared", t - 6 * DAY);
    s.note_channel_check(SID, CID, t - 5 * DAY, t, "w", "dev").unwrap();
    s.set_history_window(Some(7), t).unwrap();
    let change = s.set_history_window(Some(365), t).unwrap();
    assert!(change.widened && !change.narrowed);
    let hole = s.channel_hole(SID, CID).expect("a hole topped at X");
    assert_eq!((hole.below, hole.from), (t - 5 * DAY, window_bound(t, 365)));
    let eager = s.channel_hole(SID, "empty").expect("an eager hole");
    assert!(eager.eager());
    assert_eq!(eager.live_from, Some(t - 6 * DAY));
    let stretch = s.channel_hole(SID, "cleared").expect("a stretch hole");
    assert_eq!(stretch.below, t - 3 * DAY);
    assert_eq!(stretch.from, t - 50 * DAY + 1, "the stretch reached below the clear's floor");
    assert_eq!(count(&s, "channel_window_marks"), 0);
    assert_eq!(check_top(&s, CID), None, "a widen kept the check");
}

/// A channel the window emptied is never tailed (it would walk the channel's start) and
/// catches up from its mark.
#[test]
fn a_windowed_empty_channel_is_never_tailed_and_catches_up_from_its_mark() {
    let s = open();
    let t = now();
    s.set_history_window(Some(7), t).unwrap();
    plant_mark(&s, CID, t - 10 * DAY);
    assert!(!crate::node::sync_handler::needs_tail(&s, SID, CID), "a windowed empty channel was tailed");
    let ask = crate::node::sync_handler::channel_sync_request(&s, SID, CID, true);
    let crate::node::types::HavenMessage::ChannelSyncRequest { from_row, .. } = ask else { panic!("an ask") };
    assert_eq!(from_row, Some(window_bound(t, 7) - KEEP_GRACE_MS));
}

/// A cleared channel whose window binds above the clear asks from X, never as a full
/// holder counting what it cleared, and may carry a change digest.
#[test]
fn a_cleared_and_windowed_channel_asks_nothing_below_its_window() {
    let s = open();
    let t = now();
    post(&s, t - 50 * DAY, &mid(1));
    s.clear_history_in(Some(SID), &[], t - 40 * DAY).unwrap();
    post(&s, t - 2 * DAY, &mid(2));
    let ask = crate::node::sync_handler::channel_sync_request(&s, SID, CID, true);
    let crate::node::types::HavenMessage::ChannelSyncRequest { from_row, .. } = ask else { panic!("an ask") };
    assert_eq!(from_row, None, "precondition: a cleared channel names no row (AR-39)");
    plant_mark(&s, CID, t - 5 * DAY);
    assert!(s.window_binds(SID, CID));
    let ask = crate::node::sync_handler::channel_sync_request(&s, SID, CID, true);
    let crate::node::types::HavenMessage::ChannelSyncRequest { from_row, .. } = ask else { panic!("an ask") };
    assert_eq!(from_row, Some(t - 2 * DAY));
    assert_eq!(s.channel_page_start(SID, CID), Some(t - 2 * DAY), "the page start counted the clear");
}

/// A window never reaches below a clear's floor: the floor binds when it is higher.
#[test]
fn a_window_never_reaches_below_a_clears_floor() {
    let s = open();
    let t = now();
    post(&s, t - 3 * DAY, &mid(1));
    s.clear_history_in(Some(SID), &[], t - 2 * DAY).unwrap();
    post(&s, t - DAY, &mid(2));
    plant_mark(&s, CID, t - 20 * DAY);
    assert!(!s.window_binds(SID, CID));
    assert_eq!(s.channel_history_coverage(SID, CID).unwrap().map(|c| c.reason), Some(HistoryReason::Cleared));
    assert_eq!(post(&s, t - 4 * DAY, &mid(3)), ChannelInsert::Cleared, "the floor let a cleared stretch back");
}

/// A fill or tail reaching the window's bound takes the hole into the mark, never a start
/// claim; the ask itself goes no lower.
#[test]
fn a_window_fill_reaching_its_floor_absorbs_never_claims_a_start() {
    let s = open();
    let t = now();
    s.set_history_window(Some(7), t).unwrap();
    post(&s, t - DAY, &mid(1));
    s.note_top_page(SID, CID, true, true, Some((t - DAY, mid(1).as_str()))).unwrap();
    let ask = crate::node::sync_handler::channel_desc_request(&s, SID, CID, None, 100, 1);
    let crate::node::types::HavenMessage::ChannelSyncRequest { since_timestamp, .. } = ask else { panic!("an ask") };
    assert_eq!(since_timestamp, window_bound(t, 7) - 1, "the walk asked below the window");
    s.absorb_at_keep_floor(SID, CID, window_bound(t, 7)).unwrap();
    assert_eq!(s.channel_hole(SID, CID), None);
    assert_eq!(s.window_mark(SID, CID), Some(window_bound(t, 7)));
    assert!(!s.channel_start_confirmed(SID, CID));
}

/// The coverage names the window when its mark binds.
#[test]
fn history_coverage_names_window_when_the_mark_binds() {
    let s = open();
    let t = now();
    post(&s, t - DAY, &mid(1));
    plant_mark(&s, CID, t - 2 * DAY);
    let c = s.channel_history_coverage(SID, CID).unwrap().expect("a statement");
    assert_eq!((c.from, c.reason, c.reason.as_str()), (Some(t - DAY), HistoryReason::Window, "window"));
}

/// A backup or link copy keeps no window: the setting goes and every mark becomes a hole
/// the copy fills by its own rules.
#[test]
fn scrub_drops_marks_and_the_window_setting() {
    let s = open();
    let t = now();
    post(&s, t - DAY, &mid(1));
    s.set_history_window(Some(30), t).unwrap();
    plant_mark(&s, CID, t - 2 * DAY);
    s.scrub_device_secrets().unwrap();
    assert_eq!(s.history_window_days(), None);
    assert_eq!(count(&s, "channel_window_marks"), 0);
    let hole = s.channel_hole(SID, CID).expect("the mark became a hole");
    assert_eq!(hole.below, t - DAY);
    assert_eq!(s.channel_held_from(SID, CID), Some(t - DAY), "the copy vouched below what it holds");
}

/// A backup or link copy carries no list of the files this device did not send: it
/// names paths here and captions nobody was sent.
#[test]
fn scrub_drops_the_files_that_were_not_sent() {
    let s = open();
    s.save_setting("unsent_files", r#"[{"mid":"m1","path":"/home/me/scan.pdf"}]"#).unwrap();
    s.save_setting("accent_hue", "175").unwrap();
    s.scrub_device_secrets().unwrap();
    assert_eq!(s.load_setting("unsent_files").unwrap(), None);
    assert_eq!(s.load_setting("accent_hue").unwrap().as_deref(), Some("175"), "the scrub took more than the list");
}

/// Only the four choices; anything else stored reads as no window.
#[test]
fn set_history_window_takes_only_its_choices() {
    let s = open();
    assert!(s.set_history_window(Some(8), now()).is_err());
    s.save_setting("history_window_days", "3").unwrap();
    assert_eq!(s.history_window_days(), None);
    s.set_history_window(Some(90), now()).unwrap();
    assert_eq!(s.history_window_days(), Some(90));
    s.set_history_window(None, now()).unwrap();
    assert_eq!(s.history_window_days(), None);
}

// ── the check ───────────────────────────────────────────────────────────────────

/// W3: a window prune and a window refusal lift the check's start with the mark.
#[test]
fn a_window_prune_lifts_the_check_from() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    post(&s, t - DAY, &mid(2));
    s.note_channel_check(SID, CID, t - 45 * DAY, t, "w", "dev").unwrap();
    s.set_history_window(Some(30), t).unwrap();
    s.prune_below_window_at(t, t).unwrap();
    assert_eq!(check_top(&s, CID), Some(t - 40 * DAY + 1));
}

/// S8: a retention prune lifts every check of its server to the arm (the stored row).
#[test]
fn a_retention_prune_lifts_the_check_from() {
    let s = open();
    let t = now();
    post(&s, t - DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    s.note_channel_check(SID, CID, t - 45 * DAY, t, "w", "dev").unwrap();
    s.prune_retention_at(SID, t, t).unwrap();
    assert_eq!(check_top(&s, CID), Some(retention_arm(t, 30)));
}

/// S8 belt: an arm that moved while no prune ran (N8) still bounds what the check reads.
#[test]
fn the_check_reader_clips_to_the_current_vouch_point() {
    let s = open();
    let t = now();
    post(&s, t - 5 * DAY, &mid(1));
    s.note_channel_check(SID, CID, t - 20 * DAY, t, "w", "dev").unwrap();
    plant_mark(&s, CID, t - 10 * DAY);
    assert_eq!(check_top(&s, CID), Some(t - 20 * DAY), "precondition: nothing lifted the stored row");
    assert_eq!(s.channel_history_check(SID, CID, "dev", t), Some((t - 5 * DAY, t)));
}

// ── server retention ────────────────────────────────────────────────────────────

/// The setting's `since` is in seconds; the band is in milliseconds (the dormant bug
/// compared seconds with millisecond timestamps and pruned nothing real).
#[test]
fn retention_prunes_in_milliseconds() {
    let mut state = crate::crdt::server_state::ServerState::new(SID.into(), "S".into(), "owner".into());
    for (k, v) in [("retention_messages", "30d"), ("retention_messages_since", "1700000000")] {
        state.settings.insert(k.to_string(), crate::crdt::admin_lww::AdminLwwReg::new(v.to_string(), crate::crdt::hlc::HlcTimestamp::zero("owner"), 0));
    }
    assert_eq!(crate::node::sync_handler::server_retention_policy(&state), Some((1_700_000_000_000, 30)));
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    s.conn_for_test().execute("UPDATE server_retention_seen SET seen_row = 0", []).unwrap();
    s.set_server_retention(SID, Some((t - 60 * DAY, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 1);
}

/// S7: a row this device held when it first saw the server on 0.15 is never pruned,
/// whatever its date; a row that arrived after (a backfill, a late copy) follows the policy.
#[test]
fn retention_never_prunes_a_row_held_at_first_sight() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    post(&s, t - 41 * DAY, &mid(2));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 1);
    let left: String = s.conn_for_test().query_row("SELECT message_id FROM channel_messages", [], |r| r.get(0)).unwrap();
    assert_eq!(left, mid(1), "a row held at first sight was pruned");
}

/// A joiner's server is first seen when its state is first saved: what it backfills after
/// follows the retention.
#[test]
fn a_joiners_backfilled_rows_follow_the_retention() {
    let s = open();
    let t = now();
    MessageStore::save_server_state(&s, SID, "{}").unwrap();
    post(&s, t - 40 * DAY, &mid(1));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 1);
}

/// First sight is written once and never moves: not by a later tick, a leave or a save.
#[test]
fn first_seen_is_written_once_per_server_and_never_moves() {
    let s = open();
    let t = now();
    s.note_retention_seen(SID, t).unwrap();
    let seen = |s: &MessageStore| -> (i64, i64) {
        s.conn_for_test().query_row("SELECT seen_ms, seen_row FROM server_retention_seen WHERE server_id = ?1", [SID], |r| Ok((r.get(0)?, r.get(1)?))).unwrap()
    };
    let first = seen(&s);
    post(&s, t - DAY, &mid(1));
    s.note_retention_seen(SID, t + DAY).unwrap();
    MessageStore::save_server_state(&s, SID, "{}").unwrap();
    MessageStore::delete_server_state(&s, SID).unwrap();
    MessageStore::save_server_state(&s, SID, "{}").unwrap();
    assert_eq!(seen(&s), first);
}

/// Every update keeps a row's id, so protection survives edits, deletions, cards,
/// file cards and reactions.
#[test]
fn retention_protection_survives_every_row_update() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    let id = |s: &MessageStore| -> i64 { s.conn_for_test().query_row("SELECT id FROM channel_messages", [], |r| r.get(0)).unwrap() };
    let before = id(&s);
    s.conn_for_test()
        .execute("UPDATE channel_messages SET text = 'y', edited_at = ?1, hidden_at = ?1, lp_at = ?1, file_id = 'f'", [t - 39 * DAY])
        .unwrap();
    s.add_reaction(&mid(1), "👍", "bob", t - 39 * DAY, None, None, crate::storage::messages::StampLimit::stored_now()).unwrap();
    assert_eq!(id(&s), before);
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0);
}

/// A member that never held a band row does not take it now; held rows stay.
#[test]
fn retention_refuses_arriving_rows_in_its_band() {
    let s = open();
    let t = now();
    s.set_server_retention(SID, Some((t - 100 * DAY, 30))).unwrap();
    assert_eq!(post(&s, t - 40 * DAY, &mid(1)), ChannelInsert::Cleared);
    assert!(s.channel_floor_refuses(SID, CID, t - 40 * DAY, None));
    assert_eq!(post(&s, t - 101 * DAY, &mid(2)), ChannelInsert::Stored, "a row older than the policy's since was refused");
    assert_eq!(post(&s, t - DAY, &mid(3)), ChannelInsert::Stored);
    // Its refusal marks the channel (while our clock is trusted), as a window's does.
    assert!(s.keep_refuses_at(SID, CID, t - 40 * DAY, t, t));
    assert_eq!(s.window_mark(SID, CID), Some(t - 40 * DAY + 1), "a band refusal kept no mark");
}

/// While active every channel of the server vouches from the arm: X = its oldest row at
/// or after it; held rows below stay shown but are never served.
#[test]
fn retention_vouches_from_its_arm() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    post(&s, t - 20 * DAY, &mid(2));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.channel_held_from(SID, CID), Some(t - 20 * DAY));
    assert!(s.window_binds(SID, CID));
    assert_eq!(s.channel_held_from(SID, "quiet"), Some(i64::MAX), "a channel holding nothing past the arm vouches for none");
}

/// A policy whose arm is not past its `since` does nothing; permanent or unreadable
/// values mirror as no policy.
#[test]
fn a_retention_with_a_since_in_the_future_does_nothing_and_permanent_prunes_nothing() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    s.conn_for_test().execute("UPDATE server_retention_seen SET seen_row = 0", []).unwrap();
    s.set_server_retention(SID, Some((t + DAY, 30))).unwrap();
    assert_eq!(s.retention_band(SID, t), None);
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0);
    for v in ["permanent", "soon", "0d"] {
        let mut state = crate::crdt::server_state::ServerState::new(SID.into(), "S".into(), "owner".into());
        state.settings.insert("retention_messages".into(), crate::crdt::admin_lww::AdminLwwReg::new(v.to_string(), crate::crdt::hlc::HlcTimestamp::zero("owner"), 0));
        assert_eq!(crate::node::sync_handler::server_retention_policy(&state), None, "{v}");
    }
    s.set_server_retention(SID, None).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0);
    assert_eq!(rows(&s), 1);
}

/// 365 days to 30: the next prune works from the new arm.
#[test]
fn a_change_of_days_prunes_from_the_new_arm() {
    let s = open();
    let t = now();
    post(&s, t - 40 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    s.conn_for_test().execute("UPDATE server_retention_seen SET seen_row = 0", []).unwrap();
    s.set_server_retention(SID, Some((0, 365))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 0);
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert_eq!(s.prune_retention_at(SID, t, t).unwrap().messages, 1);
}

// ── N3: device-spelled reactor rows ─────────────────────────────────────────────

fn reactor_rows(store: &MessageStore, mid: &str) -> Vec<(String, String, i64)> {
    let mut stmt = store.conn_for_test().prepare("SELECT emoji, peer_id, added_at FROM message_reactions WHERE message_id = ?1 ORDER BY emoji").unwrap();
    stmt.query_map([mid], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().map(Result::unwrap).collect()
}

fn plant_reaction(store: &MessageStore, mid: &str, emoji: &str, peer: &str, at: i64) {
    store
        .conn_for_test()
        .execute("INSERT INTO message_reactions (message_id, emoji, peer_id, added_at) VALUES (?1, ?2, ?3, ?4)", rusqlite::params![mid, emoji, peer, at])
        .unwrap();
}

/// N3: a copy holding an older build's device-spelled reactions keys the same state as
/// a copy holding them under the master: after the re-key both hold the same rows (an add
/// under both spellings keeps the newer, a removal floors, three latest win).
#[test]
fn a_device_spelled_reactor_row_is_rekeyed_to_its_master() {
    let t = now();
    let (old, new) = (open(), open());
    for s in [&old, &new] {
        post(s, t - DAY, &mid(1));
    }
    // The older build's copy: the device spelling, one add under both, a removal.
    plant_reaction(&old, &mid(1), "a", "dev1", t - 50 * MIN);
    plant_reaction(&old, &mid(1), "b", "dev1", t - 40 * MIN);
    plant_reaction(&old, &mid(1), "b", "master1", t - 45 * MIN);
    plant_reaction(&old, &mid(1), "c", "dev1", t - 30 * MIN);
    plant_reaction(&old, &mid(1), "d", "master1", t - 20 * MIN);
    plant_reaction(&old, &mid(1), "e", "dev1", t - 25 * MIN);
    old.conn_for_test()
        .execute("INSERT INTO reaction_removals (message_id, emoji, peer_id, removed_at) VALUES (?1, 'e', 'dev1', ?2)", rusqlite::params![mid(1), t - 24 * MIN])
        .unwrap();
    // The newer copy took the same reactions under the master.
    for (e, at) in [("b", t - 40 * MIN), ("c", t - 30 * MIN), ("d", t - 20 * MIN)] {
        plant_reaction(&new, &mid(1), e, "master1", at);
    }
    let master_of = |p: &str| if p == "dev1" { "master1".to_string() } else { p.to_string() };
    assert_eq!(old.rekey_reactors(&master_of).unwrap(), 1);
    assert_eq!(reactor_rows(&old, &mid(1)), reactor_rows(&new, &mid(1)), "the copies still hold different reactions");
    let removals: Vec<String> = {
        let mut stmt = old.conn_for_test().prepare("SELECT peer_id FROM reaction_removals").unwrap();
        stmt.query_map([], |r| r.get(0)).unwrap().map(Result::unwrap).collect()
    };
    assert_eq!(removals, vec!["master1".to_string()]);
    assert_eq!(old.rekey_reactors(&master_of).unwrap(), 0, "a second start moved something again");
    // A spelling the resolver does not place stays.
    plant_reaction(&old, &mid(1), "f", "stranger-dev", t - MIN);
    assert_eq!(old.rekey_reactors(&master_of).unwrap(), 0);
    assert!(reactor_rows(&old, &mid(1)).iter().any(|r| r.1 == "stranger-dev"));
}

// ── Review fix round (e15-t9t4 code review) ─────────────────────────────────────

/// F7: a refusal stands on our clock alone, but the stored mark rises only while that
/// clock is trusted.
#[test]
fn a_refusal_raises_no_mark_while_our_clock_is_untrusted() {
    let s = open();
    let t = now();
    s.set_history_window(Some(30), t).unwrap();
    let below = window_bound(t, 30) - KEEP_GRACE_MS - 10;
    assert!(s.keep_refuses_at(SID, CID, below, t, i64::MIN), "an untrusted clock let a row through");
    assert_eq!(s.window_mark(SID, CID), None, "a refusal with no peer clock raised the mark");
    assert!(s.keep_refuses_at(SID, CID, below, t, t - 3 * DAY));
    assert_eq!(s.window_mark(SID, CID), None, "a clock run ahead raised the mark");
    assert!(s.keep_refuses_at(SID, CID, below, t, t));
    assert_eq!(s.window_mark(SID, CID), Some(below + 1));
}

/// F2: a band refusal marks the channel, and a lifted policy turns the mark into a hole:
/// the device never vouches for the rows it refused.
#[test]
fn a_band_refusal_marks_and_a_lift_turns_the_mark_into_a_hole() {
    let s = open();
    let t = now();
    post(&s, t - 5 * DAY, &mid(1));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    assert!(s.keep_refuses_at(SID, CID, t - 40 * DAY, t, t));
    assert_eq!(s.window_mark(SID, CID), Some(t - 40 * DAY + 1));
    s.set_server_retention(SID, None).unwrap();
    assert_eq!(s.window_mark(SID, CID), None, "a lift kept the mark");
    assert!(s.channel_hole(SID, CID).is_some(), "a lift left no hole where the refusal was");
    assert_eq!(s.channel_held_from(SID, CID), Some(t - 5 * DAY), "a lift vouched below the refusal");
}

/// F2: a fill that stopped at retention's arm leaves the arm as the mark; a lengthened
/// policy turns it into a hole reaching down to the new arm.
#[test]
fn a_fill_stopped_at_the_retention_arm_is_fetched_again_once_lengthened() {
    let s = open();
    let t = now();
    post(&s, t - 5 * DAY, &mid(1));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    let arm = retention_arm(t, 30);
    s.absorb_at_keep_floor(SID, CID, arm).unwrap();
    assert_eq!(s.window_mark(SID, CID), Some(arm), "a fill stopped at the arm left no mark");
    s.set_server_retention(SID, Some((0, 365))).unwrap();
    let hole = s.channel_hole(SID, CID).expect("a lengthened policy left no hole");
    assert!(hole.from < arm, "the hole stops at the old arm ({} >= {arm})", hole.from);
    assert!(s.channel_held_from(SID, CID).is_some_and(|x| x >= t - 5 * DAY), "a lengthened policy vouched below its old arm");
}

/// The coverage names the server's retention when it is the limit that binds, and the
/// window when this device's own window is at least as tight.
#[test]
fn history_coverage_names_retention_when_the_servers_limit_binds() {
    let s = open();
    let t = now();
    post(&s, t - DAY, &mid(1));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    let c = s.channel_history_coverage(SID, CID).unwrap().expect("a statement");
    assert_eq!((c.reason, c.reason.as_str()), (HistoryReason::Retention, "retention"));
    s.set_history_window(Some(7), t).unwrap();
    assert_eq!(s.channel_history_coverage(SID, CID).unwrap().map(|c| c.reason), Some(HistoryReason::Window), "a tighter window was named as retention");
    s.set_history_window(Some(365), t).unwrap();
    assert_eq!(s.channel_history_coverage(SID, CID).unwrap().map(|c| c.reason), Some(HistoryReason::Retention), "a looser window hid the retention");
}

/// T8b: a prune names each channel it took rows from and their span, and says whether
/// any row of the channel is left inside it (the app re-reads the channel then).
#[test]
fn a_prune_names_each_channel_and_whether_its_span_is_gone_whole() {
    let s = open();
    let t = now();
    post(&s, t - 45 * DAY, &mid(1));
    s.note_retention_seen(SID, t).unwrap();
    post(&s, t - 50 * DAY, &mid(2));
    post(&s, t - 40 * DAY, &mid(3));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    let done = s.prune_retention_at(SID, t, t).unwrap();
    let held_at_first_sight = crate::storage::messages::PrunedChannel {
        server_id: SID.into(),
        channel_id: CID.into(),
        from_ms: t - 50 * DAY,
        to_ms: t - 40 * DAY,
        whole: false,
    };
    assert_eq!(done.channels, vec![held_at_first_sight], "mid(1) is still inside the span");

    let w = open();
    post(&w, t - 40 * DAY, &mid(4));
    post(&w, t - 35 * DAY, &mid(5));
    post_in(&w, &format!("{SID}-other"), t - DAY, &mid(6));
    w.set_history_window(Some(30), t).unwrap();
    let done = w.prune_below_window_at(t, t).unwrap();
    let all_below = crate::storage::messages::PrunedChannel {
        server_id: SID.into(),
        channel_id: CID.into(),
        from_ms: t - 40 * DAY,
        to_ms: t - 35 * DAY,
        whole: true,
    };
    assert_eq!(done.channels, vec![all_below], "the window names only the channel it pruned");
    assert_eq!(w.prune_below_window_at(t, t).unwrap().channels, vec![], "a second prune names nothing");
}

/// T8b: a keep step asked for while one runs makes that one pass again, once, so a
/// narrowed window prunes at once instead of at the next tick.
#[test]
fn a_keep_step_asked_for_while_one_runs_passes_again_once() {
    let g = crate::node::sync_handler::KeepPruneGate::default();
    assert!(g.enter(Vec::new()), "an idle gate lets the first step run");
    g.pass_start();
    assert!(!g.enter(Vec::new()), "a second step ran beside the first");
    assert!(g.pass_done(), "the step asked for meanwhile was lost");
    g.pass_start();
    assert!(!g.pass_done(), "a pass nobody asked for ran");
    assert!(g.enter(Vec::new()), "the gate stayed shut after the step ended");
}

// e15-t8b-fix
/// T8b: the pass a later step asks for runs with that step's server list, so a retention
/// change or a server joined or left meanwhile is mirrored at once, never stale.
#[test]
fn a_keep_step_asked_for_while_one_runs_passes_with_the_newest_servers() {
    let g = crate::node::sync_handler::KeepPruneGate::default();
    let first = vec![(SID.to_string(), None)];
    let newest = vec![(SID.to_string(), Some((0, 30))), (format!("{SID}-joined"), None)];
    assert!(g.enter(first.clone()));
    assert_eq!(g.pass_start(), first, "the first pass ran without its list");
    assert!(!g.enter(vec![(SID.to_string(), Some((0, 7)))]));
    assert!(!g.enter(newest.clone()));
    assert!(g.pass_done());
    assert_eq!(g.pass_start(), newest, "the pass again ran with a stale list");
    assert!(!g.pass_done());
}

/// T8b: a prune that fails on a later channel still names the channels whose rows it
/// already deleted and committed, else the app shows them until a restart.
#[test]
fn a_failed_prune_still_names_the_channels_it_committed() {
    let s = open();
    let t = now();
    post_in(&s, "a-chan", t - 40 * DAY, &mid(1));
    post_in(&s, "b-chan", t - 40 * DAY, &mid(2));
    s.set_history_window(Some(30), t).unwrap();
    // Stands in for any write failure on the second channel (a busy lock past busy_timeout).
    s.conn_for_test()
        .execute_batch("CREATE TEMP TRIGGER stop_b BEFORE DELETE ON main.channel_messages WHEN old.channel_id = 'b-chan' BEGIN SELECT RAISE(ABORT, 'database is locked'); END;")
        .unwrap();
    let failed = s.prune_below_window_at(t, t).expect_err("b-chan's failure went unreported");
    assert!(!s.channel_message_exists(&mid(1)), "precondition: a-chan was pruned and committed");
    assert!(s.channel_message_exists(&mid(2)), "precondition: b-chan failed");
    let named: Vec<_> = failed.done.channels.iter().map(|c| (c.channel_id.as_str(), c.whole)).collect();
    assert_eq!(named, vec![("a-chan", true)], "a-chan's rows left the database but no entry names them");
    assert_eq!(failed.done.messages, 1);
}

/// T8b: retention's prune, failing on a later channel, names the ones it committed too.
#[test]
fn a_failed_retention_prune_still_names_the_channels_it_committed() {
    let s = open();
    let t = now();
    s.note_retention_seen(SID, t).unwrap();
    post_in(&s, "a-chan", t - 40 * DAY, &mid(1));
    post_in(&s, "b-chan", t - 40 * DAY, &mid(2));
    s.set_server_retention(SID, Some((0, 30))).unwrap();
    s.conn_for_test()
        .execute_batch("CREATE TEMP TRIGGER stop_b BEFORE DELETE ON main.channel_messages WHEN old.channel_id = 'b-chan' BEGIN SELECT RAISE(ABORT, 'database is locked'); END;")
        .unwrap();
    let failed = s.prune_retention_at(SID, t, t).expect_err("b-chan's failure went unreported");
    assert!(!s.channel_message_exists(&mid(1)), "precondition: a-chan was pruned and committed");
    let named: Vec<_> = failed.done.channels.iter().map(|c| (c.channel_id.as_str(), c.whole)).collect();
    assert_eq!(named, vec![("a-chan", true)], "a-chan's rows left the database but no entry names them");
}

/// T8b: a channel whose prune fails after some batches committed is named for those
/// rows, as not whole (the failed batch's rows are still there).
#[test]
fn a_prune_failing_mid_channel_names_its_committed_batches() {
    let s = open();
    let t = now();
    let rows = 2001;
    for i in 0..rows {
        post(&s, t - 40 * DAY + i as i64, &mid(i));
    }
    s.set_history_window(Some(30), t).unwrap();
    let last = mid(rows - 1);
    s.conn_for_test()
        .execute_batch(&format!("CREATE TEMP TRIGGER stop_last BEFORE DELETE ON main.channel_messages WHEN old.message_id = '{last}' BEGIN SELECT RAISE(ABORT, 'database is locked'); END;"))
        .unwrap();
    let failed = s.prune_below_window_at(t, t).expect_err("the failed batch went unreported");
    assert!(s.channel_message_exists(&last) && !s.channel_message_exists(&mid(0)), "precondition: the first batch committed, the second failed");
    let span = crate::storage::messages::PrunedChannel {
        server_id: SID.into(),
        channel_id: CID.into(),
        from_ms: t - 40 * DAY,
        to_ms: t - 40 * DAY + rows as i64 - 2,
        whole: false,
    };
    assert_eq!(failed.done.channels, vec![span]);
}
