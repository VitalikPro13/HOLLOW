//! One settling after another, a device lost twice, and what an ordinary retire leaves
//! once it is compacted: what stays decided, and for whom.

use std::sync::Arc;

use super::authority::AuthorityView;
use super::hold::tests::{baseless_replica, baseless_world, owner_rosters, replica, view, view_removed, LAPTOP, MEMBER, MEMBER_PHONE, OWNER, PHONE, RECOVERY};
use super::operations::{CrdtOp, CrdtPayload as P};
use super::server_state::ServerState;
use super::settle::{SeenAt, SettleOn, Settling};
use super::testkeys::keys;
use crate::identity::roster::{r_pub_of, sign_consent, sign_recovery, sign_removal, sign_vouch, Roster};

const DESK: u8 = 97;
const TABLET: u8 = 98;
const DAY: u64 = 86_400_000;

fn roster_keeping(keep: &[u8]) -> Roster {
    let (master, m_id, _) = keys(OWNER);
    let mut r = Roster::genesis(&master, &keys(RECOVERY).0, &keys(PHONE).0, 1_000);
    for d in [LAPTOP, DESK, TABLET] {
        r.add_vouch(sign_vouch(&keys(PHONE).0, &m_id, &r.base(), &keys(d).1));
        r.add_consent(sign_consent(&keys(d).0, &m_id));
    }
    let kept: Vec<String> = keep.iter().map(|d| keys(*d).1).collect();
    r.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(sign_recovery(&master, &keys(RECOVERY).0, 2_000, &kept, false)), None).expect("the phrase statement");
    r
}

fn judged(log: &[CrdtOp], tag: u8, device: u8, v: &Arc<AuthorityView>) -> ServerState {
    let mut s = replica(&log[0].server_id, tag, device, true);
    s.authority = v.clone();
    s.ingest_remote(log);
    s
}

fn judge_by(s: &mut ServerState, r: &Roster) {
    s.authority = view(r);
    let _ = s.rebuild_now();
}

fn checkpoint(s: &mut ServerState, edit: impl FnOnce(&mut serde_json::Value)) -> CrdtOp {
    let covers = s.checkpoint_covers();
    let mut json: serde_json::Value = serde_json::from_str(&s.checkpoint_json(&keys(OWNER).1, &[], super::hlc::wall_clock_ms()).unwrap()).unwrap();
    edit(&mut json);
    s.author_checkpoint(P::ServerCheckpoint { state: json.to_string(), covers }).expect("the checkpoint becomes the base").0
}

fn rename(s: &mut ServerState, to: &str) -> CrdtOp {
    s.author_checked(P::ServerRenamed { new_name: to.into() }).expect("a counted device renames")
}

fn seen_at(ops: &[(&CrdtOp, u64)]) -> SeenAt {
    ops.iter().map(|(o, ms)| ((o.author.clone(), o.hlc.physical_ms, o.hlc.counter), *ms)).collect()
}

/// As `settle_lost_devices` and `merge_rival_settlings` write one: `before` = the view
/// still counting what is dropped.
fn settle(s: &mut ServerState, by: u8, dropped: &[String], t_ms: u64, seen: &SeenAt, on: &SettleOn, roster: &Roster) -> Vec<CrdtOp> {
    let me = keys(OWNER).1;
    let before = s.view_counting(&me, dropped);
    let st = Settling { before, dropped, t_ms, seen, roster: roster.clone(), home: None, keys_after_ms: None };
    s.author_settling_on(&me, &st, &keys(by).0, on).expect("the settling").0
}

fn settling_id(ops: &[CrdtOp]) -> String {
    hex::encode(ops.iter().rev().find(|o| matches!(o.payload, P::ServerCheckpoint { .. })).expect("a settling").content_hash())
}

fn record_of(log: &[CrdtOp]) -> SettleOn {
    SettleOn::Record(log.iter().filter(|o| o.author == keys(OWNER).1).map(CrdtOp::content_hash).collect())
}

fn window(s: &ServerState, device: u8) -> Option<i64> {
    s.post_windows().get(&(keys(OWNER).1, keys(device).1)).copied()
}

fn removed(r: &mut Roster, by: u8, device: u8) {
    let base = r.base();
    r.add_removal(sign_removal(&keys(by).0, &keys(OWNER).1, &base, &keys(device).1, &[]));
}

/// The phone was lost long ago and settled (T 1,000). Months later two of the owner's
/// devices each settle one more lost device at once (T 5,000 and 6,000). The merge must
/// go back to 5,000 at most, never to the phone's date: the members and the work since
/// stay.
#[test]
fn a_merge_after_an_old_loss_never_goes_back_to_the_old_losss_date() {
    let (_, log) = baseless_world();
    let kept = roster_keeping(&[LAPTOP, DESK, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&roster_keeping(&[PHONE, LAPTOP, DESK, TABLET])));
    judge_by(&mut f, &kept);
    let first = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &kept);
    Arc::make_mut(&mut f.first_folds).insert(settling_id(&first), 1_500);
    // The desk works honestly long after the phone's date and before its own loss.
    let mut desk = judged(&log, OWNER, DESK, &view(&kept));
    desk.ingest_remote(&first);
    let honest = rename(&mut desk, "honest");
    f.ingest_remote(std::slice::from_ref(&honest));
    let mut g = f.clone();
    let last = roster_keeping(&[LAPTOP]);
    judge_by(&mut f, &last);
    judge_by(&mut g, &last);
    let seen = seen_at(&[(&honest, 3_000)]);
    let _ = settle(&mut f, LAPTOP, &[keys(DESK).1], 5_000, &seen, &SettleOn::Restore, &last);
    let theirs = settle(&mut g, LAPTOP, &[keys(TABLET).1], 6_000, &seen, &SettleOn::Restore, &last);
    assert!(f.name.read() == "honest" && f.is_member(&keys(MEMBER).1), "precondition: our settling keeps both");
    f.ingest_remote(&theirs);
    let (devices, t) = f.merged_settling().expect("a merge is due");
    let _ = settle(&mut f, LAPTOP, &devices, t, &seen, &SettleOn::Restore, &last);
    let (honest, member) = (f.name.read() == "honest", f.is_member(&keys(MEMBER).1));
    assert!(t == 5_000 && honest && member, "merged as of {t}: the desk's honest work stays: {honest}, the member stays: {member}");
}

/// The desk was lost and settled (its posts end at 1,000). The phone, still counted but
/// stolen now, writes a checkpoint moving the desk's window and naming the laptop as its
/// signer (windows carry no signature). The phone's own settling must not keep that date.
#[test]
fn a_stolen_devices_checkpoint_never_reopens_an_earlier_lost_devices_posts() {
    let (_, log) = baseless_world();
    let before = roster_keeping(&[PHONE, LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&roster_keeping(&[PHONE, LAPTOP, DESK])));
    judge_by(&mut f, &before);
    let first = settle(&mut f, LAPTOP, &[keys(DESK).1], 1_000, &Default::default(), &SettleOn::Rollback, &before);
    Arc::make_mut(&mut f.first_folds).insert(settling_id(&first), 1_500);
    assert_eq!(window(&f, DESK), Some(1_000), "precondition");
    let far = 9_000_000_000_000i64;
    let mut thief = judged(&log, OWNER, PHONE, &view(&before));
    thief.ingest_remote(&first);
    let cp = checkpoint(&mut thief, |j| {
        for w in j["cp_posts_until"].as_array_mut().expect("windows") {
            assert_eq!(w["by"].as_str(), Some(keys(LAPTOP).1.as_str()), "precondition: the laptop signed it");
            w["until_ms"] = far.into();
        }
    });
    f.ingest_remote(std::slice::from_ref(&cp));
    assert_eq!(f.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition: the phone's checkpoint is the base while it counts");
    Arc::make_mut(&mut f.first_folds).insert(hex::encode(cp.content_hash()), 3_000);
    let after = roster_keeping(&[LAPTOP]);
    f.authority = view(&after);
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 2_000, &Default::default(), &SettleOn::Restore, &after);
    let now = super::hlc::wall_clock_ms() as i64;
    let me = keys(OWNER).1;
    assert_eq!(window(&f, PHONE), Some(2_000), "precondition: the phone's own window");
    assert!(!f.post_allowed(&me, Some(&keys(DESK).1), now), "a post the desk signs today is let in: its window is {:?}", window(&f, DESK));
}

/// A device settled away once, approved again since (`handle_approve_device`), works for
/// a year and is then lost for good.
struct Again {
    log: Vec<CrdtOp>,
    f: ServerState,
    /// Counting the desk again, and after its removal.
    back: Roster,
    gone: Roster,
}

/// `later`: a second settling (of the phone) follows once the desk counts again.
fn counted_again(later: bool) -> Again {
    let (_, log) = baseless_world();
    let all = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&all));
    let r = roster_keeping(&[PHONE, LAPTOP]);
    judge_by(&mut f, &r);
    let mut ops = settle(&mut f, LAPTOP, &[keys(DESK).1], 1_000, &Default::default(), &SettleOn::Rollback, &r);
    let mut back = r.clone();
    back.add_vouch(sign_vouch(&keys(LAPTOP).0, &keys(OWNER).1, &back.base(), &keys(DESK).1));
    back.add_consent(sign_consent(&keys(DESK).0, &keys(OWNER).1));
    judge_by(&mut f, &back);
    assert!(f.authority.counts(&keys(OWNER).1, &keys(DESK).1), "precondition: approved, the desk counts again");
    if later {
        removed(&mut back, LAPTOP, PHONE);
        f.authority = view(&back);
        let seen: SeenAt = log.iter().map(|o| ((o.author.clone(), o.hlc.physical_ms, o.hlc.counter), 100)).collect();
        ops.extend(settle(&mut f, LAPTOP, &[keys(PHONE).1], 2_000, &seen, &SettleOn::Rollback, &back));
        assert!(!f.settle_owed(&keys(OWNER).1), "precondition: settled");
    }
    let mut gone = back.clone();
    removed(&mut gone, LAPTOP, DESK);
    let log = [log, ops].concat();
    Again { log, f, back, gone }
}

fn hold_opens_for_a_device_lost_again(later: bool) {
    let Again { log, back, gone, .. } = counted_again(later);
    let mut desk = judged(&log, OWNER, DESK, &view(&back));
    let op = rename(&mut desk, "by the desk again");
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&back));
    m.ingest_remote(std::slice::from_ref(&op));
    assert!(!m.in_recovery() && m.is_member(&keys(MEMBER).1) && m.name.read() == "by the desk again", "precondition: the desk's op folds");
    judge_by(&mut m, &gone);
    assert!(m.in_recovery() && m.name.read() == "by the desk again", "no hold (in recovery {}): what the desk did since is out before the owner decided", m.in_recovery());
}

#[test]
fn a_device_lost_again_after_a_later_settling_opens_a_hold() {
    hold_opens_for_a_device_lost_again(true);
}

#[test]
fn a_device_lost_again_right_after_its_own_settling_opens_a_hold() {
    hold_opens_for_a_device_lost_again(false);
}

/// The owner's device owes the settling of a device lost again, so no checkpoint of it
/// may go out before.
#[test]
fn a_device_lost_again_owes_its_settling() {
    let Again { log, mut f, back, gone } = counted_again(true);
    let mut desk = judged(&log, OWNER, DESK, &view(&back));
    f.ingest_remote(std::slice::from_ref(&rename(&mut desk, "by the desk again")));
    judge_by(&mut f, &gone);
    assert!(f.settle_owed(&keys(OWNER).1), "nothing owed for the desk: a checkpoint now bakes the step back in");
}

/// What it posted while it counted again, up to its second loss, stays readable.
#[test]
fn a_device_lost_again_keeps_the_posts_from_when_it_counted_again() {
    let Again { mut f, gone, .. } = counted_again(false);
    f.authority = view(&gone);
    let _ = settle(&mut f, LAPTOP, &[keys(DESK).1], 9_000, &Default::default(), &SettleOn::Rollback, &gone);
    assert!(f.post_allowed(&keys(OWNER).1, Some(&keys(DESK).1), 5_000), "a post from while it counted is refused: its window is {:?}", window(&f, DESK));
}

/// The owner's founding phone, retired the ordinary way; two checkpoints and 30 days on,
/// by the real expiry of own rows.
fn retired_long_ago(posts_until: Option<i64>) -> ServerState {
    retired_long_ago_of(posts_until).0
}

fn own_copies_age_out(f: &mut ServerState) {
    let old = super::hlc::wall_clock_ms() - 31 * DAY;
    Arc::make_mut(&mut f.own_since).values_mut().for_each(|ms| *ms = old);
    let _ = f.rebuild_now();
}

/// [`retired_long_ago`], with the log as a member stored it before the retire.
fn retired_long_ago_of(posts_until: Option<i64>) -> (ServerState, Vec<CrdtOp>) {
    let (_, log) = baseless_world();
    let me = keys(OWNER).1;
    let mut f = baseless_replica(&log, OWNER, LAPTOP, true);
    for p in f.retire_payloads(&me, &keys(PHONE).1, posts_until) {
        f.author_checked(p).expect("the retire");
    }
    f.authority = view_removed();
    let _ = f.rebuild_now();
    for i in 0..2 {
        f.author_checked(P::ServerRenamed { new_name: format!("n{i}") }).expect("the laptop writes");
        checkpoint(&mut f, |_| {});
    }
    assert!(!f.settle_owed(&me), "precondition: the retire is still held as one of our own rows");
    own_copies_age_out(&mut f);
    let retire = |o: &&CrdtOp| matches!(o.payload, P::DeviceRetired { .. });
    assert!(!f.op_log.iter().chain(f.stored.iter().map(|(o, _)| o)).any(|o| retire(&o)), "precondition: the retire aged out");
    (f, log)
}

fn still_checkpoints(mut f: ServerState) {
    let me = keys(OWNER).1;
    let owed = f.settle_owed(&me);
    f.author_checked(P::ServerRenamed { new_name: "later".into() }).expect("the laptop writes");
    let due = f.checkpoint_due(&me, super::hlc::wall_clock_ms() + 2 * 3_600_000);
    assert!(due && !owed, "a settling owed: {owed}, a checkpoint due two hours after a change: {due}");
}

#[test]
fn an_owner_who_retired_the_founding_phone_still_checkpoints_a_month_later() {
    still_checkpoints(retired_long_ago(Some(5_000)));
}

/// 0.14.3 and 0.14.4 wrote no window for a device that never posted there.
#[test]
fn a_retire_without_a_post_window_owes_no_settling_a_month_later() {
    still_checkpoints(retired_long_ago(None));
}

/// A member back after that month: it learns of the removal and catches up.
#[test]
fn a_member_back_after_the_retire_aged_out_holds_nothing() {
    let (f, log) = retired_long_ago_of(Some(5_000));
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_removed();
    let _ = m.rebuild_now();
    assert!(m.in_recovery(), "precondition: held until it catches up");
    // As a build up to 0.15.3 opened it.
    let mut r = (**m.recovery.as_ref().unwrap()).clone();
    r.known.clear();
    m.recovery = Some(Arc::new(r));
    let served: Vec<CrdtOp> = f.served_log().into_iter().cloned().collect();
    m.ingest_remote(&served);
    assert_eq!(m.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
    assert!(!m.in_recovery(), "the member holds the server for a device its owner retired, for good");
}

/// The restore of a second loss (T 9,000) left the desk out. The first loss, long ago,
/// was at 1,000. The desk's posts up to 9,000 are honest.
#[test]
fn a_further_settling_dates_the_device_by_the_restore_that_left_it_out() {
    let (_, mut log) = baseless_world();
    let mut desk = judged(&log, OWNER, DESK, &view(&roster_keeping(&[PHONE, LAPTOP, DESK, TABLET])));
    log.push(desk.author_checked(P::ServerRenamed { new_name: "desk".into() }).unwrap());
    let old = roster_keeping(&[LAPTOP, DESK, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&old));
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &old);
    let now = roster_keeping(&[LAPTOP]);
    judge_by(&mut f, &now);
    let _ = settle(&mut f, LAPTOP, &[keys(TABLET).1], 9_000, &Default::default(), &SettleOn::Rollback, &now);
    let gaps = f.settling_gaps(&keys(OWNER).1, &now.base(), false, &|_| None);
    assert_eq!(gaps, Some((vec![keys(DESK).1], 9_000)), "the desk is dated by a loss from long before its own");
}

/// Whoever holds only the master key signs one op of a made-up device after a good
/// settling: how long the owner's checkpoints stop.
#[test]
fn one_op_of_a_made_up_device_never_stops_the_owners_checkpoints() {
    const MADE_UP: u8 = 99;
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let kept = owner_rosters().1;
    let mut f = judged(&log, OWNER, LAPTOP, &view(&owner_rosters().0));
    judge_by(&mut f, &kept);
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &kept);
    assert!(!f.settle_owed(&me), "precondition: settled");
    let made_up = baseless_replica(&log, OWNER, MADE_UP, true).create_op(P::ServerRenamed { new_name: "made up".into() });
    f.ingest_remote(std::slice::from_ref(&made_up));
    still_checkpoints(f);
}

fn owed(f: &ServerState) -> bool {
    f.settle_owed(&keys(OWNER).1)
}

fn held(m: &ServerState) -> Vec<String> {
    m.recovery.as_ref().map(|r| r.dropped.iter().map(|(_, d)| d.clone()).collect()).unwrap_or_default()
}

/// `s` started again from its rows and its saved state, judging by `v`.
fn started_again(s: &ServerState, tag: u8, device: u8, v: &Arc<AuthorityView>) -> ServerState {
    let rows: Vec<(CrdtOp, Option<u64>)> = s.op_log.iter().map(|o| (o.clone(), None)).chain(s.stored.iter().map(|(o, k)| (o.clone(), k.parked_until()))).collect();
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&s.lean_snapshot()).unwrap()).unwrap();
    let (kp, id, pk) = keys(tag);
    back.set_hlc(super::hlc::Hlc::for_device(id, &keys(device).1));
    back.set_signer(kp, pk);
    back.set_device_signer(keys(device).0);
    back.authority = v.clone();
    back.first_folds = s.first_folds.clone();
    back.recovery = s.recovery.as_ref().and_then(|r| r.to_json()).and_then(|j| super::hold::Recovery::from_json(&j)).map(Arc::new);
    back.restore_op_log(rows);
    back
}

/// The member that folded what the desk did since it counted again, before it hears that
/// the desk is lost for good.
fn member_of_desk_again(a: &Again) -> ServerState {
    let mut desk = judged(&a.log, OWNER, DESK, &view(&a.back));
    let op = rename(&mut desk, "by the desk again");
    let mut m = judged(&a.log, MEMBER, MEMBER_PHONE, &view(&a.back));
    m.ingest_remote(std::slice::from_ref(&op));
    m
}

/// The hold for a device lost again ends on the settling of that loss and on nothing the
/// server already stood on, at a restart too, also when the removal lands while stopped.
#[test]
fn a_device_lost_again_is_held_until_its_own_settling() {
    for later in [false, true] {
        let mut a = counted_again(later);
        let mut m = member_of_desk_again(&a);
        let stopped = started_again(&m, MEMBER, MEMBER_PHONE, &view(&a.gone));
        assert_eq!((held(&stopped), stopped.name.read().as_str()), (vec![keys(DESK).1], "by the desk again"), "the removal landed while the app was stopped");
        judge_by(&mut m, &a.gone);
        let mut back = started_again(&m, MEMBER, MEMBER_PHONE, &view(&a.gone));
        let _ = back.rebuild_now();
        assert_eq!(held(&back), vec![keys(DESK).1], "a restart forgets what stood below the fold");
        judge_by(&mut a.f, &a.gone);
        let ops = settle(&mut a.f, LAPTOP, &[keys(DESK).1], 9_000, &Default::default(), &SettleOn::Rollback, &a.gone);
        for m in [&mut m, &mut back] {
            m.ingest_remote(&ops);
            assert!(!m.in_recovery() && m.name.read() != "by the desk again", "the settling of this loss decides it");
        }
        assert!(!owed(&a.f), "and the owner's device owes nothing more");
    }
}

/// A hold a build up to 0.15.3 opened names nothing that stood below its fold. It ends on
/// an earlier settling signed after what it keeps (the pair that build could not read),
/// never on one signed before.
#[test]
fn a_hold_an_older_build_opened_is_judged_by_date() {
    let a = counted_again(true);
    let mut m = member_of_desk_again(&a);
    judge_by(&mut m, &a.gone);
    let mut r = (**m.recovery.as_ref().expect("held")).clone();
    r.known.clear();
    m.recovery = Some(Arc::new(r));
    // A settling is judged by date whatever recovery came before it.
    let mut v = (*m.authority).clone();
    let mut entry = v.entry(&keys(OWNER).1).cloned().unwrap();
    entry.auth.as_mut().unwrap().base_at = Some(2_000);
    v.insert(keys(OWNER).1, entry);
    for v in [m.authority.clone(), Arc::new(v)] {
        m.authority = v;
        let _ = m.rebuild_now();
        assert_eq!(held(&m), vec![keys(DESK).1], "the desk's first settling ended the hold of its second loss");
    }
    // The newest settling ends it as it always did.
    let a = counted_again(false);
    let mut m = member_of_desk_again(&a);
    judge_by(&mut m, &a.gone);
    let mut r = (**m.recovery.as_ref().expect("held")).clone();
    r.known.clear();
    m.recovery = Some(Arc::new(r));
    let _ = m.rebuild_now();
    assert!(!m.in_recovery(), "the newest settling no longer ends an old hold");
}

/// The base no longer carries the desk's window: the settlings on its line alone say that
/// it was lost once before, live and at a restart.
#[test]
fn a_hold_knows_the_earlier_settling_without_its_window() {
    let mut a = counted_again(true);
    rename(&mut a.f, "on");
    a.log.push(checkpoint(&mut a.f, |j| (j["cp_posts_until"], j["cp_endorsed"]) = (serde_json::json!([]), serde_json::json!([]))));
    let mut m = member_of_desk_again(&a);
    assert_eq!(m.name.read(), "by the desk again", "precondition");
    let stopped = started_again(&m, MEMBER, MEMBER_PHONE, &view(&a.gone));
    judge_by(&mut m, &a.gone);
    assert_eq!((held(&m), held(&stopped)), (vec![keys(DESK).1], vec![keys(DESK).1]));
    // The owner's device, which never saw the window either.
    let mut f = a.f;
    f.owner_mark = Default::default();
    let _ = f.rebuild_now();
    let mut desk = judged(&a.log, OWNER, DESK, &view(&a.back));
    f.ingest_remote(std::slice::from_ref(&rename(&mut desk, "desk")));
    judge_by(&mut f, &a.gone);
    assert!(owed(&f), "the first settling settles the second loss");
}

/// The desk, settled once and counted since, is lost again and a rival settling names it:
/// the merge drops it, since the first settling says nothing of this loss.
#[test]
fn a_merge_names_a_device_lost_again() {
    let a = counted_again(true);
    let last = {
        let mut r = a.gone.clone();
        removed(&mut r, LAPTOP, TABLET);
        r
    };
    let mut f = a.f.clone();
    judge_by(&mut f, &last);
    let found = (6_000..7_000).any(|t| {
        let (mut f, mut g) = (f.clone(), f.clone());
        let ours = settle(&mut f, LAPTOP, &[keys(TABLET).1], 5_000, &Default::default(), &SettleOn::Rollback, &last);
        f.ingest_remote(&settle(&mut g, LAPTOP, &[keys(DESK).1], t, &Default::default(), &SettleOn::Rollback, &last));
        if f.base.as_ref().map(|b| b.hash_hex()) != Some(settling_id(&ours)) {
            return false;
        }
        assert!(f.merged_settling().is_some_and(|(d, _)| d.contains(&keys(DESK).1)), "the desk's second loss stays out of the merge");
        true
    });
    assert!(found, "a pair where ours wins");
}

/// Several settlings under one recovery: what the restore left out is dated by the
/// restore, the first of them, with the mark and without it; a mark naming a settling off
/// our line dates nothing.
#[test]
fn what_a_restore_left_out_is_dated_by_the_restore() {
    let me = keys(OWNER).1;
    let (_, mut log) = baseless_world();
    let mut desk = judged(&log, OWNER, DESK, &view(&roster_keeping(&[PHONE, LAPTOP, DESK, TABLET])));
    log.push(rename(&mut desk, "desk"));
    let older = roster_keeping(&[PHONE, LAPTOP, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&older));
    let _ = settle(&mut f, LAPTOP, &[keys(99).1], 1_000, &Default::default(), &record_of(&log), &older);
    let before = f.base.as_ref().unwrap().hlc.physical_ms;
    super::hold::tests::pass(before + 1);
    let mut r = roster_keeping(&[LAPTOP, TABLET]);
    judge_by(&mut f, &r);
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 9_000, &Default::default(), &SettleOn::Rollback, &r);
    removed(&mut r, LAPTOP, TABLET);
    judge_by(&mut f, &r);
    let _ = settle(&mut f, LAPTOP, &[keys(TABLET).1], 20_000, &Default::default(), &SettleOn::Rollback, &r);
    let gaps = |f: &ServerState, finished: bool| f.settling_gaps(&me, &r.base(), finished, &|_| None);
    let want = Some((vec![keys(DESK).1], 9_000));
    assert_eq!(gaps(&f, false), want, "by the mark");
    let mut off = f.clone();
    let mut mark = serde_json::to_value(&off.owner_mark).unwrap();
    (mark["under"]["id"], mark["under"]["last"], mark["under"]["t_ms"]) = ("ab".repeat(32).into(), "ab".repeat(32).into(), 1.into());
    off.owner_mark = serde_json::from_value(mark).unwrap();
    let _ = off.rebuild_now();
    assert_eq!(gaps(&off, false), Some((vec![keys(DESK).1], 20_000)), "a settling off our line dates nothing");
    for i in 0..3 {
        rename(&mut f, &format!("n{i}"));
        checkpoint(&mut f, |_| {});
    }
    assert_eq!(gaps(&f, false), want, "the mark outlives the settling's roster");
    f.owner_mark = Default::default();
    assert_eq!(gaps(&f, false), None, "nothing says the recovery settled here");
    let mut v = (*f.authority).clone();
    let mut entry = v.entry(&me).cloned().unwrap();
    entry.auth.as_mut().unwrap().base_at = Some(before as i64 + 1);
    v.insert(me.clone(), entry);
    f.authority = Arc::new(v);
    assert_eq!(gaps(&f, true), want, "this device wrote the restore: the first settling signed after the recovery");
}

/// A settling off our line settles no recovery, whatever the mark says.
#[test]
fn a_settling_off_the_line_settles_no_recovery() {
    let (_, log) = baseless_world();
    let kept = roster_keeping(&[LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&kept));
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &kept);
    let made_up = replica(&f.server_id, OWNER, 99, true).create_op(P::ServerRenamed { new_name: "made up".into() });
    f.ingest_remote(std::slice::from_ref(&made_up));
    assert!(!owed(&f), "precondition: settled");
    f.line_settles = Default::default();
    assert!(owed(&f), "a settling off our line settled the recovery");
}

/// A retire is on disk before the roster drops its device, and a member or sibling may
/// catch up on the server before it hears of the removal: neither order voids it.
#[test]
fn a_retire_decides_whatever_order_its_removal_arrives_in() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    rename(&mut f, "between");
    checkpoint(&mut f, |_| {});
    let _ = f.rebuild_now();
    assert!(f.authority.counts(&me, &keys(PHONE).1), "precondition: the removal is not out yet");
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    rename(&mut f, "after");
    checkpoint(&mut f, |_| {});
    Arc::make_mut(&mut f.own_since).values_mut().for_each(|ms| *ms = super::hlc::wall_clock_ms() - 31 * DAY);
    let _ = f.rebuild_now();
    assert!(!f.held_ops().any(|o| matches!(o.payload, P::DeviceRetired { .. })), "precondition: the retire aged out");
    assert!(f.unsettled_devices(&me).is_empty(), "the retire is void before the removal followed it");

    let f = retired_long_ago(Some(5_000));
    let mut sibling = replica(&f.server_id, OWNER, LAPTOP, true);
    sibling.authority = view(&owner_rosters().0);
    sibling.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    let _ = sibling.rebuild_now();
    sibling.authority = view_removed();
    let _ = sibling.rebuild_now();
    assert!(sibling.unsettled_devices(&me).is_empty(), "the server came before the removal, and its retire is void");
}

/// What a base's writer says of an ordinary retire decides for a member only while that
/// writer, the retire's signer and every writer the word passed through count.
#[test]
fn a_bases_word_decides_for_a_member_only_while_everybody_it_rests_on_counts() {
    let all = [PHONE, LAPTOP, DESK, TABLET];
    let (_, log) = baseless_world();
    let me = keys(OWNER).1;
    let mut before = roster_keeping(&all);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&before));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    removed(&mut before, LAPTOP, PHONE);
    judge_by(&mut f, &before);
    for _ in 0..3 {
        rename(&mut f, "on");
        checkpoint(&mut f, |_| {});
    }
    let by_laptop: Vec<CrdtOp> = f.served_log().into_iter().filter(|o| !matches!(o.payload, P::DeviceRetired { .. })).cloned().collect();
    let mut desk = judged(&log, OWNER, DESK, &view(&before));
    desk.ingest_remote(&by_laptop);
    rename(&mut desk, "desk");
    let next = checkpoint(&mut desk, |_| {});
    let by_desk = [by_laptop.clone(), vec![next.clone()]].concat();
    let on = |cp: &CrdtOp| match &cp.payload {
        P::ServerCheckpoint { state, .. } => serde_json::from_str::<ServerState>(state).unwrap().cp_decided.into_iter().map(|w| (w.device, w.on)).collect::<Vec<_>>(),
        _ => Vec::new(),
    };
    assert_eq!(on(&next), vec![(keys(PHONE).1, vec![keys(LAPTOP).1])], "the desk never held the retire: it passes the laptop's word on");
    let third = {
        let mut t = judged(&log, OWNER, TABLET, &view(&before));
        t.ingest_remote(&by_desk);
        rename(&mut t, "tablet");
        checkpoint(&mut t, |_| {})
    };
    let mut want = vec![keys(LAPTOP).1, keys(DESK).1];
    want.sort();
    assert_eq!(on(&third), vec![(keys(PHONE).1, want)], "and the tablet the desk's");
    let mut without_laptop = before.clone();
    removed(&mut without_laptop, DESK, LAPTOP);
    removed(&mut without_laptop, DESK, PHONE);
    let mut without_desk = before.clone();
    removed(&mut without_desk, LAPTOP, DESK);
    let ends = |r: &Roster, ops: &[CrdtOp]| {
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        judge_by(&mut m, r);
        assert!(m.in_recovery(), "precondition: held");
        m.ingest_remote(ops);
        (m.base.is_some(), !m.in_recovery())
    };
    assert_eq!(ends(&before, &by_laptop), (true, true), "control: both count");
    assert_eq!(ends(&before, &by_desk), (true, true), "control: the next writer counts too");
    assert!(!ends(&without_laptop, &by_desk).1, "a word on a retire a removed device signed");
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    judge_by(&mut m, &before);
    m.ingest_remote(&by_desk);
    assert_eq!(m.base.as_ref().map(|b| b.hash), Some(next.content_hash()), "precondition: the desk's checkpoint is the base");
    let decided = |m: &ServerState| m.device_decided(&[], m.base.as_deref(), Some(&me), &me, &keys(PHONE).1, &|_| false);
    assert!(decided(&m), "control: decided by the desk's word");
    assert!(!m.device_decided(&[], m.base.as_deref(), Some(&keys(MEMBER).1), &me, &keys(PHONE).1, &|_| false), "a word of somebody who does not own the server");
    assert!(m.base.as_ref().is_some_and(|b| !b.state.cp_posts_until.is_empty() && !b.state.cp_endorsed.is_empty()), "precondition: the window and the endorsement ride on");
    let mut d = desk.clone();
    rename(&mut d, "on");
    let silent = checkpoint(&mut d, |j| j["cp_decided"] = serde_json::json!([]));
    let mut unsaid = m.clone();
    unsaid.ingest_remote(std::slice::from_ref(&silent));
    assert_eq!(unsaid.base.as_ref().map(|b| b.hash), Some(silent.content_hash()), "precondition");
    assert!(!decided(&unsaid), "an unsigned window or endorsement decides");
    m.authority = view(&without_desk);
    assert!(!decided(&m), "a base a removed device wrote decides by its word");
    let mut third_by = m.clone();
    third_by.authority = view(&before);
    third_by.ingest_remote(std::slice::from_ref(&third));
    assert!(third_by.base.as_ref().is_some_and(|b| b.hash == third.content_hash()) && decided(&third_by), "control: the tablet's word");
    third_by.authority = view(&without_desk);
    assert!(!decided(&third_by), "a word that passed through a removed device decides");
}

/// The phone was retired for good, came back under a later recovery and is lost now: the
/// window of the old retire, which the base still carries, ends no hold and no debt.
#[test]
fn an_old_retires_window_says_nothing_about_a_later_loss() {
    let f = retired_long_ago(Some(5_000));
    let me = keys(OWNER).1;
    let served: Vec<CrdtOp> = f.served_log().into_iter().cloned().collect();
    let mut back = roster_keeping(&[PHONE, LAPTOP]);
    let mut phone = replica(&f.server_id, OWNER, PHONE, true);
    phone.authority = view(&back);
    phone.ingest_remote(&served);
    let op = rename(&mut phone, "the phone again");
    let mut m = replica(&f.server_id, MEMBER, MEMBER_PHONE, true);
    m.authority = view(&back);
    m.ingest_remote(&served);
    let mut owner = f;
    judge_by(&mut owner, &back);
    for s in [&mut m, &mut owner] {
        s.ingest_remote(std::slice::from_ref(&op));
        assert_eq!(s.name.read(), "the phone again", "precondition: the phone counts again");
        assert!(s.base.as_ref().is_some_and(|b| b.state.cp_posts_until.iter().any(|p| p.author == me && p.device == keys(PHONE).1)), "precondition: the window rides on");
    }
    removed(&mut back, LAPTOP, PHONE);
    judge_by(&mut m, &back);
    assert_eq!(held(&m), vec![keys(PHONE).1], "the old window lets what the phone did since fall out");
    let mut r = (**m.recovery.as_ref().unwrap()).clone();
    r.known.clear();
    m.recovery = Some(Arc::new(r));
    let _ = m.rebuild_now();
    assert_eq!(held(&m), vec![keys(PHONE).1], "nor does it end a hold an older build opened");
    judge_by(&mut owner, &back);
    assert!(owed(&owner), "a checkpoint may go out before this loss is settled");
}

/// What the owner's device remembers rides its saved state and nothing else: no
/// checkpoint carries it, and none brings one in.
#[test]
fn the_owner_mark_is_saved_and_never_leaves_this_device() {
    let mut f = retired_long_ago(None);
    assert!(!f.owner_mark.is_empty() && !owed(&f), "precondition: the retire is remembered");
    let back = started_again(&f, OWNER, LAPTOP, &view_removed());
    assert!(back.owner_mark == f.owner_mark && !owed(&back), "a restart forgets the retire");
    let json = f.checkpoint_json(&keys(OWNER).1, &[], super::hlc::wall_clock_ms()).unwrap();
    assert!(!json.contains("owner_mark"), "a checkpoint says what this device remembers");
    // One a counted sibling wrote with a mark of its own making.
    let kept = serde_json::to_value(&f.owner_mark).unwrap();
    f.owner_mark = Default::default();
    rename(&mut f, "on");
    checkpoint(&mut f, |j| (j["owner_mark"], j["cp_decided"]) = (kept, serde_json::json!([])));
    assert!(owed(&f), "a checkpoint's word settles what this device owes");
}

/// Only what the owner lost can be owed: a device the master key made up is not, for an
/// owner that never recovered and, once settled, for one that did, however many
/// checkpoints follow. A device removed since is, and so is every device a further
/// recovery drops.
#[test]
fn a_made_up_device_owes_nothing_and_a_lost_one_does() {
    const MADE_UP: u8 = 99;
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let made_up = |s: &ServerState| {
        let op = replica(&s.server_id, OWNER, MADE_UP, true).create_op(P::ServerRenamed { new_name: "made up".into() });
        super::hold::tests::pass(op.hlc.physical_ms);
        op
    };
    // Never recovered: the roster the owner began with.
    let mut first = Roster::genesis(&keys(OWNER).0, &keys(RECOVERY).0, &keys(PHONE).0, 1_000);
    first.add_vouch(sign_vouch(&keys(PHONE).0, &me, &first.base(), &keys(LAPTOP).1));
    first.add_consent(sign_consent(&keys(LAPTOP).0, &me));
    let mut f = judged(&log, OWNER, LAPTOP, &view(&first));
    f.ingest_remote(std::slice::from_ref(&made_up(&f)));
    assert_eq!(f.unsettled_devices(&me), vec![keys(MADE_UP).1], "precondition: its op is held");
    assert!(!owed(&f), "never recovered: a made-up device stops the checkpoints");
    removed(&mut first, LAPTOP, PHONE);
    // A device linked since, that never saw the phone count, owes for it just the same.
    let mut linked = f.clone();
    linked.owner_mark = Default::default();
    for s in [&mut f, &mut linked] {
        judge_by(s, &first);
        assert!(owed(s), "never recovered: a checkpoint goes out before the lost phone is settled");
    }

    let kept = roster_keeping(&[LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&kept));
    assert!(owed(&f), "recovered: nothing has settled the phone yet");
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &kept);
    let mut desk = judged(&log, OWNER, DESK, &view(&kept));
    desk.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    for i in 0..4 {
        rename(&mut f, &format!("n{i}"));
        checkpoint(&mut f, |_| {});
    }
    assert!([&f.base, &f.parent].into_iter().flatten().all(|b| b.state.cp_roster.is_none()), "precondition: no roster of the settling is held any more");
    f.ingest_remote(std::slice::from_ref(&made_up(&f)));
    assert!(!owed(&f), "settled: a made-up device stops the checkpoints");
    let restarted = started_again(&f, OWNER, LAPTOP, &view(&kept));
    assert!(!owed(&restarted), "and after a restart");
    desk.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    let op = rename(&mut desk, "desk");
    f.ingest_remote(std::slice::from_ref(&op));
    let mut gone = kept.clone();
    removed(&mut gone, LAPTOP, DESK);
    let (mut by_removal, mut by_recovery) = (f.clone(), f.clone());
    judge_by(&mut by_removal, &gone);
    assert!(owed(&by_removal), "a checkpoint goes out before the desk's settling");
    judge_by(&mut by_recovery, &roster_keeping(&[LAPTOP]));
    assert!(owed(&by_recovery), "a checkpoint goes out before the next recovery settles here");
    by_recovery.owner_mark = Default::default();
    assert!(owed(&by_recovery), "nor on a device that saw none of it");
}

/// The desk leaves with the device that vouched for it, no removal naming it: it counted
/// here, so its settling is owed.
#[test]
fn a_device_dropped_with_its_voucher_is_owed_its_settling() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP]);
    r.add_vouch(sign_vouch(&keys(PHONE).0, &me, &r.base(), &keys(DESK).1));
    r.add_consent(sign_consent(&keys(DESK).0, &me));
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let mut tablet = r.clone();
    removed(&mut tablet, LAPTOP, TABLET);
    let _ = settle(&mut f, LAPTOP, &[keys(TABLET).1], 500, &Default::default(), &SettleOn::Restore, &r);
    let mut desk = judged(&log, OWNER, DESK, &view(&r));
    desk.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    f.ingest_remote(std::slice::from_ref(&rename(&mut desk, "desk")));
    let base = r.base();
    r.add_removal(sign_removal(&keys(LAPTOP).0, &me, &base, &keys(PHONE).1, &[]));
    judge_by(&mut f, &r);
    let auth = f.authority.entry(&me).and_then(|e| e.auth.clone()).unwrap();
    assert!(!auth.counts(&keys(DESK).1) && !auth.removed.contains_key(&keys(DESK).1), "precondition: gone without a removal of its own");
    let deciders: Vec<&CrdtOp> = Vec::new();
    assert!(f.unsettled_devices(&me).contains(&keys(DESK).1) && !f.device_decided(&deciders, f.base.as_deref(), Some(&me), &me, &keys(DESK).1, &|_| false));
    assert_eq!(f.settling_gaps(&me, &r.base(), false, &|_| None), None, "a further settling takes the place of its own");
    // The same where the phone was retired: nothing of its own is due, the desk's still is.
    let mut retired = {
        let mut before = f.clone();
        let mut counted = r.clone();
        counted.removals.clear();
        judge_by(&mut before, &counted);
        for p in before.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
            before.author_checked(p).expect("the retire");
        }
        before
    };
    judge_by(&mut retired, &r);
    assert_eq!(retired.open_devices(&me), vec![keys(DESK).1], "precondition");
    assert_eq!(retired.settling_gaps(&me, &r.base(), false, &|_| None), None, "a further settling takes the place of the desk's own");
    // The phone's own settling lands first, by a build that names it alone.
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 2_000, &Default::default(), &SettleOn::Rollback, &r);
    assert!(owed(&f), "nothing owed for the desk");
}

/// A device linked since and a member that was away read what the base's writer says of a
/// retire. Where a build before that word wrote the base, once no settling can still be due,
/// one further settling names the phone, dated 0 without a window, and frees both.
#[test]
fn a_long_retired_device_without_a_window_is_named_by_one_further_settling() {
    let me = keys(OWNER).1;
    let (mut f, log) = retired_long_ago_of(None);
    let away = |f: &ServerState| {
        let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
        m.authority = view_removed();
        let _ = m.rebuild_now();
        assert!(m.in_recovery(), "precondition: held until it catches up");
        m.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
        m
    };
    f.owner_mark = Default::default();
    assert!(!owed(&f) && f.unsettled_devices(&me).is_empty() && !away(&f).in_recovery(), "the base still speaks for the retire");
    rename(&mut f, "on");
    f.owner_mark = retired_long_ago(None).owner_mark;
    checkpoint(&mut f, |j| (j["cp_endorsed"], j["cp_decided"]) = (serde_json::json!([]), serde_json::json!([])));
    assert!(!owed(&f) && f.unsettled_devices(&me).len() == 1, "the device that saw the retire remembers it, and no member can");
    assert_eq!(f.settling_gaps(&me, &roster_of_removed().base(), false, &|_| Some(i64::MAX)), None, "its next checkpoint says so, no settling");
    f.owner_mark = Default::default();
    assert!(owed(&f), "precondition: a device linked since is stuck");
    let base = roster_of_removed().base();
    assert_eq!(f.settling_gaps(&me, &base, false, &|_| None), None, "a removal's own settling may still come");
    assert_eq!(f.settling_gaps(&me, &base, false, &|_| Some(i64::MAX)), Some((vec![keys(PHONE).1], 0)));
    let mut m = away(&f);
    assert_eq!(held(&m), vec![keys(PHONE).1], "precondition: the member is stuck too");
    let before = (f.name.read().clone(), f.members.len());
    let ops = settle(&mut f, LAPTOP, &[keys(PHONE).1], 0, &Default::default(), &SettleOn::OurBase, &roster_of_removed());
    assert_eq!((f.name.read().clone(), f.members.len()), before, "it changes nothing else");
    m.ingest_remote(&ops);
    assert!(!owed(&f) && !m.in_recovery(), "both are free");
    assert!(!f.post_allowed(&me, Some(&keys(PHONE).1), 1), "and no post of the phone counts that did not");
    assert_eq!(f.settling_gaps(&me, &base, false, &|_| Some(i64::MAX)), None, "once");
}

fn roster_of_removed() -> Roster {
    let (mut r, _) = owner_rosters();
    let base = r.base();
    r.add_removal(sign_removal(&keys(LAPTOP).0, &keys(OWNER).1, &base, &keys(PHONE).1, &[keys(LAPTOP).1]));
    r
}

/// The key rule of a further settling: open invite links live on while nobody it names can
/// hold the key and the member list stays as it is.
#[test]
fn a_further_settling_keeps_a_key_the_named_device_never_held() {
    let me = keys(OWNER).1;
    let kept = roster_keeping(&[LAPTOP]);
    let further = |after: Option<u64>, edit: &dyn Fn(&mut ServerState)| {
        let (_, log) = baseless_world();
        let mut f = judged(&log, OWNER, LAPTOP, &view(&kept));
        let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &kept);
        // The person reset the invite link since, and a checkpoint followed.
        f.author_checked(P::JoinKeySet { secret: super::operations::JoinSecret("07".repeat(32)) }).expect("the reset");
        rename(&mut f, "on");
        checkpoint(&mut f, |_| {});
        edit(&mut f);
        let key = f.join_secret.as_ref().map(|r| r.read().0.clone());
        let st = Settling { before: f.authority.clone(), dropped: &[keys(DESK).1], t_ms: 1_000, seen: &Default::default(), roster: kept.clone(), home: None, keys_after_ms: after };
        f.author_settling_on(&me, &st, &keys(LAPTOP).0, &SettleOn::OurBase).expect("the further settling");
        f.join_secret.as_ref().map(|r| r.read().0.clone()) == key
    };
    let now = super::hlc::wall_clock_ms;
    assert!(further(Some(5_000), &|_| {}), "a key set since the device was cut off");
    assert!(!further(None, &|_| {}), "when it was cut off is not known");
    assert!(!further(Some(now() + 60_000), &|_| {}), "a key from before it was cut off");
    let one_more = |f: &mut ServerState| {
        f.members.insert(keys(77).1, super::server_state::MemberInfo { peer_id: keys(77).1, display_name: String::new() });
    };
    assert!(!further(Some(5_000), &one_more), "a member the settling drops holds the key");
}

/// A member's retires of its own devices say nothing of ours: they take no place in the
/// owner's memory, where the last one left holds our own retire once it is compacted.
#[test]
fn a_members_retire_takes_no_place_in_the_owners_memory() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let old = keys(super::hold::tests::MEMBER_OLD).1;
    let mut theirs = Roster::genesis(&keys(MEMBER).0, &keys(super::hold::tests::MEMBER_RECOVERY).0, &keys(MEMBER_PHONE).0, 1_000);
    theirs.add_vouch(sign_vouch(&keys(MEMBER_PHONE).0, &keys(MEMBER).1, &theirs.base(), &old));
    theirs.add_consent(sign_consent(&keys(super::hold::tests::MEMBER_OLD).0, &keys(MEMBER).1));
    let mut v = (*view(&owner_rosters().0)).clone();
    v.insert(keys(MEMBER).1, super::authority::judge(&keys(MEMBER).1, &super::authority::KeyRule::FirstHeld, &[&theirs]));
    let v = Arc::new(v);
    let mut f = judged(&log, OWNER, LAPTOP, &v);
    let decided: std::collections::BTreeMap<String, serde_json::Value> = (0..255).map(|i| (format!("gone{i:03}"), serde_json::json!({ "id": "x", "by": [keys(LAPTOP).1], "at_ms": 1 }))).collect();
    f.owner_mark = serde_json::from_value(serde_json::json!({ "decided": decided })).unwrap();
    let mut member = judged(&log, MEMBER, MEMBER_PHONE, &v);
    let theirs = member.author_checked(P::DeviceRetired { device: old, ops: Vec::new(), posts_until_ms: Some(1), restore: None }).expect("a member retires its old device");
    f.ingest_remote(std::slice::from_ref(&theirs));
    let _ = f.rebuild_now();
    assert!(f.held_ops().any(|o| o.hlc == theirs.hlc), "precondition: the member's retire is held");
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    f.authority = view_removed();
    let _ = f.rebuild_now();
    for _ in 0..2 {
        rename(&mut f, "on");
        checkpoint(&mut f, |j| (j["cp_posts_until"], j["cp_endorsed"], j["cp_decided"]) = (serde_json::json!([]), serde_json::json!([]), serde_json::json!([])));
    }
    Arc::make_mut(&mut f.own_since).values_mut().for_each(|ms| *ms = super::hlc::wall_clock_ms() - 31 * DAY);
    let _ = f.rebuild_now();
    assert!(!f.held_ops().any(|o| o.author == me && matches!(o.payload, P::DeviceRetired { .. })), "precondition: our retire aged out");
    assert_eq!(f.unsettled_devices(&me), vec![keys(PHONE).1], "precondition: and nothing held speaks for it");
    assert!(!owed(&f), "a member's retire pushed ours out of the memory");
}

/// The phone, dropped by the recovery, signs a retire of the desk. It counts for nothing
/// then, and once it is gone from the store it does not come to count when the phone is
/// let back in: the desk, lost meanwhile, still waits for its settling.
#[test]
fn a_retire_a_dropped_device_signed_is_never_remembered() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let ops = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &r);
    let mut desk = judged(&[log.clone(), ops].concat(), OWNER, DESK, &view(&r));
    let mut phone = judged(&log, OWNER, PHONE, &view(&roster_keeping(&[PHONE, LAPTOP, DESK])));
    let retire = phone.author_checked(P::DeviceRetired { device: keys(DESK).1, ops: Vec::new(), posts_until_ms: Some(1), restore: None }).expect("the phone signs it");
    f.ingest_remote(&[rename(&mut desk, "desk"), retire.clone()]);
    removed(&mut r, LAPTOP, DESK);
    judge_by(&mut f, &r);
    let of_phone = |o: &CrdtOp| o.hlc == retire.hlc;
    assert!(f.op_log.iter().chain(f.stored.iter().map(|(o, _)| o)).any(of_phone) && owed(&f), "precondition: the phone's retire is stored and decides nothing");
    // Its park time passes.
    f.stored.retain(|(o, _)| !of_phone(o));
    let mut f = started_again(&f, OWNER, LAPTOP, &view(&r));
    assert!(!f.held_ops().any(of_phone), "precondition: the phone's retire is gone");
    r.add_vouch(sign_vouch(&keys(LAPTOP).0, &me, &r.base(), &keys(PHONE).1));
    r.add_consent(sign_consent(&keys(PHONE).0, &me));
    judge_by(&mut f, &r);
    assert!(f.authority.counts(&me, &keys(PHONE).1) && f.unsettled_devices(&me) == vec![keys(DESK).1], "precondition: the phone counts again, the desk is lost");
    assert!(owed(&f), "a retire a dropped device signed settles the desk's loss");
}

/// What a stolen device can put in a checkpoint of its own: that `by` retired `about`,
/// in every list a checkpoint names a retire in. None of them is signed.
fn forge(j: &mut serde_json::Value, about: u8, by: u8) {
    let (author, device, by, dr) = (keys(OWNER).1, keys(about).1, keys(by).1, "ab".repeat(32));
    j["cp_posts_until"] = serde_json::json!([{ "author": author, "device": device, "until_ms": 9_000_000_000_000i64, "dr": dr, "by": by }]);
    j["cp_endorsed"] = serde_json::json!([{ "dr": dr, "author": author, "by": by, "device": device, "refs": [{ "ms": 9_000_000_000_001u64, "c": 0, "h": "cd".repeat(32) }] }]);
    j["cp_decided"] = serde_json::json!([{ "device": device, "id": dr, "on": [by] }]);
}

/// The phone is stolen, still counted, and writes one checkpoint saying the laptop retired
/// it. Then the owner removes it as lost: the laptop waits for that settling.
#[test]
fn a_stolen_phones_word_for_itself_never_settles_its_loss() {
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let mut honest = f.clone();
    let phone = || judged(&log, OWNER, PHONE, &view(&roster_keeping(&[PHONE, LAPTOP, DESK])));
    let cp = checkpoint(&mut phone(), |j| forge(j, PHONE, LAPTOP));
    f.ingest_remote(std::slice::from_ref(&cp));
    honest.ingest_remote(std::slice::from_ref(&checkpoint(&mut phone(), |_| {})));
    assert_eq!(f.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition");
    removed(&mut r, DESK, PHONE);
    judge_by(&mut honest, &r);
    judge_by(&mut f, &r);
    assert!(owed(&honest), "control: owed after an honest checkpoint");
    rename(&mut f, "later");
    let due = f.checkpoint_due(&keys(OWNER).1, super::hlc::wall_clock_ms() + 2 * 3_600_000);
    assert!(owed(&f) && !due, "checkpoint due {due}: the thief's own word for itself settles its loss");
}

/// The thief's checkpoint is gone from the line again and nothing carried it on: its word
/// is in nobody's memory either.
#[test]
fn a_stolen_phones_word_is_forgotten_with_its_checkpoint() {
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    checkpoint(&mut f, |_| {});
    let mut thief = f.clone();
    thief.owner_mark = Default::default();
    thief.set_hlc(super::hlc::Hlc::for_device(keys(OWNER).1, &keys(PHONE).1));
    thief.set_device_signer(keys(PHONE).0);
    let honest = rename(&mut thief, "honest work of the phone");
    let cp = checkpoint(&mut thief, |j| forge(j, PHONE, LAPTOP));
    f.ingest_remote(&[honest, cp.clone()]);
    assert_eq!(f.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition");
    removed(&mut r, DESK, PHONE);
    judge_by(&mut f, &r);
    assert_ne!(f.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition: the thief's checkpoint is no base any more");
    assert_eq!(f.unsettled_devices(&keys(OWNER).1), vec![keys(PHONE).1], "precondition: nothing decides the phone");
    rename(&mut f, "later");
    let due = f.checkpoint_due(&keys(OWNER).1, super::hlc::wall_clock_ms() + 2 * 3_600_000);
    assert!(!due, "the laptop checkpoints without the phone's honest work, before the loss is settled");
}

/// The thief settles its own device; the laptop writes its next checkpoint on it.
#[test]
fn a_device_that_settles_itself_settles_nothing() {
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let mut thief = judged(&log, OWNER, PHONE, &view(&r));
    f.ingest_remote(&settle(&mut thief, PHONE, &[keys(PHONE).1], 9_000_000_000_000, &Default::default(), &SettleOn::Rollback, &r));
    assert_eq!(f.counted_settlings(&keys(OWNER).1, 0).count(), 0, "a stamp naming its only signer counts while the signer does");
    rename(&mut f, "on");
    checkpoint(&mut f, |_| {});
    removed(&mut r, DESK, PHONE);
    judge_by(&mut f, &r);
    assert!(owed(&f), "the thief's own settling settles its loss");
}

/// A stamp whose signer names itself decides none of the others it names either, for the
/// owner and by the checkpoint that carries it alone.
#[test]
fn a_settling_that_names_its_signer_decides_nobody() {
    let me = keys(OWNER).1;
    let (_, mut log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut desk = judged(&log, OWNER, DESK, &view(&r));
    log.push(rename(&mut desk, "desk"));
    let after = |names: &[u8]| {
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        let mut phone = judged(&log, OWNER, PHONE, &view(&r));
        let names: Vec<String> = names.iter().map(|d| keys(*d).1).collect();
        f.ingest_remote(&settle(&mut phone, PHONE, &names, 5_000, &Default::default(), &SettleOn::OurBase, &r));
        assert!(f.base.as_ref().is_some_and(|b| b.state.cp_settles.is_some()), "precondition");
        f
    };
    let (mut only_desk, mut both) = (after(&[DESK]), after(&[PHONE, DESK]));
    // The mark may come after the checkpoint: then its writer alone says it.
    let mut unmarked = only_desk.clone();
    unmarked.stored.retain(|(o, _)| !matches!(o.payload, P::SettleSign { .. }));
    let mut unmarked_both = both.clone();
    unmarked_both.stored.retain(|(o, _)| !matches!(o.payload, P::SettleSign { .. }));
    removed(&mut r, LAPTOP, DESK);
    for s in [&mut only_desk, &mut both, &mut unmarked, &mut unmarked_both] {
        judge_by(s, &r);
    }
    let decided = |s: &ServerState| {
        let deciders = ServerState::deciders(s.op_log.iter().chain(s.stored.iter().map(|(o, _)| o)));
        s.device_decided(&deciders, s.base.as_deref(), Some(&me), &me, &keys(DESK).1, &|_| false)
    };
    assert!(decided(&only_desk), "control: the phone counts and settles the desk");
    assert!(decided(&unmarked), "control: by its checkpoint alone");
    assert!(!decided(&both), "by its mark");
    assert!(!decided(&unmarked_both), "by its checkpoint");
    let mut gone = r.clone();
    removed(&mut gone, LAPTOP, PHONE);
    unmarked.authority = view(&gone);
    assert!(!decided(&unmarked), "a removed device's checkpoint alone");
}

/// A stolen device that still counts can name any number of devices in its checkpoint: the
/// next one keeps a bounded list, what its writer remembers itself first.
#[test]
fn a_checkpoints_word_list_stays_bounded() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    let mut thief = judged(&log, OWNER, DESK, &view(&r));
    thief.ingest_remote(&f.op_log.clone());
    let junk: Vec<serde_json::Value> = (0..2_000).map(|i| serde_json::json!({ "device": format!("junk{i:04}"), "id": "ab".repeat(32), "on": [keys(LAPTOP).1] })).collect();
    f.ingest_remote(std::slice::from_ref(&checkpoint(&mut thief, |j| j["cp_decided"] = junk.into())));
    let words = f.decided_words(&me);
    assert_eq!((words.len(), words[0].device.clone()), (super::operations::MAX_DECIDED_DEVICES, keys(PHONE).1));
    assert_eq!(words[1].on, { let mut on = vec![keys(LAPTOP).1, keys(DESK).1]; on.sort(); on }, "each resting on the device that wrote it");
    // Nor can one entry outgrow its bounds: it is neither read nor passed on.
    let eight: Vec<String> = (0..8).map(|_| keys(LAPTOP).1).collect();
    let nine = [eight.clone(), vec![keys(LAPTOP).1]].concat();
    let one = vec![keys(LAPTOP).1];
    for (device, id, on, read) in [("d".repeat(128), "ab".repeat(32), one.clone(), true), ("d".repeat(129), "ab".repeat(32), one.clone(), false), ("d".into(), "x".into(), one.clone(), false), ("d".into(), "AB".repeat(32), one, false), ("d".into(), "ab".repeat(32), eight, true), ("d".into(), "ab".repeat(32), nine, false)] {
        let mut f = f.clone();
        let mut b = (**f.base.as_ref().unwrap()).clone();
        let mut st = (*b.state).clone();
        st.cp_decided = vec![super::operations::DecidedDevice { device: device.clone(), id, on }];
        b.state = Arc::new(st);
        f.base = Some(Box::new(b.clone()));
        assert_eq!(f.word_on(&b, &me, &device).is_some(), read, "{} characters", device.len());
        assert_eq!(f.decided_words(&me).iter().any(|w| w.device == device), read);
    }
}

/// A word that passed through as many devices as it may name goes no further, and past the
/// list's length the newest decisions we remember are said, without a checkpoint an hour
/// for the rest.
#[test]
fn a_checkpoint_says_the_newest_decisions_it_has_room_for() {
    let me = keys(OWNER).1;
    let mut f = retired_long_ago(Some(5_000));
    let decided: std::collections::BTreeMap<String, serde_json::Value> = (0..70).map(|i| (format!("gone{i:03}"), serde_json::json!({ "id": "ab".repeat(32), "by": [keys(LAPTOP).1], "at_ms": i }))).collect();
    f.owner_mark = serde_json::from_value(serde_json::json!({ "decided": decided })).unwrap();
    let words = f.decided_words(&me);
    assert_eq!((words.len(), words[0].device.as_str()), (super::operations::MAX_DECIDED_DEVICES, "gone069"));
    let hours = |n: u64| super::hlc::wall_clock_ms() + n * 3_600_000;
    assert!(f.word_due(&me, hours(2)), "precondition: the base says none of them");
    checkpoint(&mut f, |_| {});
    assert!(!f.word_due(&me, hours(2)), "a checkpoint an hour for what has no room");

    let mut r = roster_keeping(&[PHONE, LAPTOP]);
    let more: Vec<u8> = (110..118).collect();
    for d in &more {
        r.add_vouch(sign_vouch(&keys(PHONE).0, &me, &r.base(), &keys(*d).1));
        r.add_consent(sign_consent(&keys(*d).0, &me));
    }
    let (_, log) = baseless_world();
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    checkpoint(&mut f, |j| j["cp_decided"] = serde_json::json!([{ "device": "d", "id": "ab".repeat(32), "on": more.iter().map(|d| keys(*d).1).collect::<Vec<_>>() }]));
    assert!(f.word_on(f.base.as_ref().unwrap(), &me, "d").is_some() && f.decided_words(&me).is_empty(), "nine devices");
}

/// The laptop wrote its next checkpoint on the thief's before the theft was noticed. A
/// member that was away hears of the removal, then catches up: held, a member, teardown.
fn away_member(route: &str, vandal: bool) -> (bool, bool) {
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let mut thief = judged(&log, OWNER, PHONE, &view(&r));
    let mut ops: Vec<CrdtOp> = Vec::new();
    if vandal {
        ops.push(thief.author_checked(P::MemberRemoved { peer_id: keys(MEMBER).1, seen: None }).expect("the phone kicks"));
    }
    match route {
        "word" => ops.push(checkpoint(&mut thief, |j| forge(j, PHONE, LAPTOP))),
        "settling" => ops.extend(settle(&mut thief, PHONE, &[keys(PHONE).1], 9_000_000_000_000, &Default::default(), &SettleOn::Rollback, &r)),
        _ => ops.push(checkpoint(&mut thief, |_| {})),
    }
    f.ingest_remote(&ops);
    rename(&mut f, "on");
    ops.push(checkpoint(&mut f, |_| {}));
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    judge_by(&mut m, &r);
    removed(&mut r, DESK, PHONE);
    judge_by(&mut m, &r);
    assert!(m.in_recovery(), "precondition: held for the phone");
    m.ingest_remote(&ops);
    assert_eq!(m.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
    (m.in_recovery(), m.held_as_member(&keys(MEMBER).1))
}

/// Nothing a stolen device says of itself ends an away member's hold, carried on by an
/// honest checkpoint or not: the member keeps the server until the owner settles.
#[test]
fn a_stolen_phones_word_never_ends_an_away_members_hold() {
    assert!(away_member("none", false).0, "control: held until the settling");
    assert_eq!(away_member("none", true), (true, true), "control: a kick by the thief leaves the hold");
    assert_eq!(away_member("word", true), (true, true), "its checkpoint's word for itself, carried by the laptop's (held, still a member)");
    assert_eq!(away_member("settling", true), (true, true), "its settling of itself, under the laptop's checkpoint (held, still a member)");
}

/// The stolen phone's checkpoint says the laptop retired the DESK, a second device of the
/// owner; the laptop's next one stands on it. Both devices are lost then, and only the
/// phone's loss is settled: the desk's is still owed, and a member away meanwhile holds on.
#[test]
fn a_stolen_phones_word_for_a_second_device_settles_nothing() {
    let (_, mut log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK, TABLET]);
    let mut desk = judged(&log, OWNER, DESK, &view(&r));
    log.push(rename(&mut desk, "honest work of the desk"));
    for carried in [false, true] {
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&r));
        let mut ops = vec![checkpoint(&mut judged(&log, OWNER, PHONE, &view(&r)), |j| forge(j, DESK, LAPTOP))];
        f.ingest_remote(&ops);
        assert_eq!(f.base.as_ref().map(|b| b.hash), Some(ops[0].content_hash()), "precondition");
        if carried {
            rename(&mut f, "on");
            ops.push(checkpoint(&mut f, |_| {}));
        }
        let mut lost = r.clone();
        removed(&mut lost, TABLET, DESK);
        judge_by(&mut f, &lost);
        judge_by(&mut m, &lost);
        removed(&mut lost, TABLET, PHONE);
        judge_by(&mut f, &lost);
        judge_by(&mut m, &lost);
        assert_eq!(held(&m).len(), 2, "precondition: held for both");
        assert!(owed(&f), "carried {carried}: both losses are owed");
        ops.extend(settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &SettleOn::OurBase, &lost));
        assert!(owed(&f), "carried {carried}: the phone's word settles the desk's loss");
        m.ingest_remote(&ops);
        assert_eq!(m.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
        assert!(held(&m).contains(&keys(DESK).1), "carried {carried}: the phone's word ends the hold for the desk");
    }
    removed(&mut r, TABLET, DESK);
}

/// The desk was left out by a restore; the tablet is lost now and its settling is not here
/// yet. The laptop (not the remover) finds the desk missing.
fn left_out_and_lost() -> (Vec<CrdtOp>, ServerState, Roster) {
    let (_, mut log) = baseless_world();
    let all = roster_keeping(&[PHONE, LAPTOP, DESK, TABLET]);
    let mut desk = judged(&log, OWNER, DESK, &view(&all));
    log.push(rename(&mut desk, "desk"));
    let mut r = roster_keeping(&[LAPTOP, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let first = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log[..log.len() - 1]), &r);
    log.extend(first);
    log.push(f.author_checked(P::JoinKeySet { secret: super::operations::JoinSecret("07".repeat(32)) }).expect("the reset"));
    let mut tablet = judged(&log, OWNER, TABLET, &view(&r));
    let op = rename(&mut tablet, "by the tablet");
    f.ingest_remote(std::slice::from_ref(&op));
    assert_eq!(f.name.read(), "by the tablet", "precondition");
    log.push(op);
    removed(&mut r, LAPTOP, TABLET);
    judge_by(&mut f, &r);
    (log, f, r)
}

/// A further settling is a checkpoint of ours: it waits for the settling of every other
/// loss, and names the device left out once that one is here.
#[test]
fn no_further_settling_while_another_loss_is_owed() {
    let (_, mut f, r) = left_out_and_lost();
    let me = keys(OWNER).1;
    assert!(owed(&f), "precondition: the tablet's settling is owed, so no checkpoint may go out");
    assert_eq!(f.settling_gaps(&me, &r.base(), false, &|_| None), None, "a checkpoint of ours goes out before the tablet's settling");
    let _ = settle(&mut f, LAPTOP, &[keys(TABLET).1], 5_000, &Default::default(), &SettleOn::OurBase, &r);
    assert_eq!(f.settling_gaps(&me, &r.base(), false, &|_| None), Some((vec![keys(DESK).1], 1_000)), "and then nothing names the desk");
}

/// What the wait is for: a settling that does not name the tablet, signed under a roster
/// that lists its removal, would make the key the tablet knew admit newcomers again.
#[test]
fn a_further_settling_never_revives_a_key_a_removed_device_knew() {
    let (log, mut f, r) = left_out_and_lost();
    let me = keys(OWNER).1;
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&roster_keeping(&[LAPTOP, TABLET])));
    let key = m.join_secret.as_ref().map(|k| k.read().0.clone());
    assert_eq!(key, Some("07".repeat(32)), "precondition: the key the tablet knew");
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    judge_by(&mut m, &r);
    assert!(m.in_recovery() && m.join_key_waits() && m.join_key_admits_nobody(), "precondition: held for the tablet, the key waits");
    if let Some((gaps, t)) = f.settling_gaps(&me, &r.base(), false, &|_| None) {
        let st = Settling { before: f.authority.clone(), dropped: &gaps, t_ms: t, seen: &Default::default(), roster: r.clone(), home: None, keys_after_ms: Some(5_000) };
        m.ingest_remote(&f.author_settling_on(&me, &st, &keys(LAPTOP).0, &SettleOn::OurBase).expect("written").0);
    }
    let key_now = m.join_secret.as_ref().map(|k| k.read().0.clone());
    assert!(key_now != key || m.join_key_admits_nobody(), "in recovery {}: the key the lost tablet knew admits newcomers again", m.in_recovery());
}

/// The remover waits for witnesses (or for the person's choice) longer than a week. What
/// the lost desk did since the base is still held, so no sibling names it by T = 0; one
/// whose every op our base decides is named.
#[test]
fn a_week_old_loss_with_work_our_base_does_not_decide_keeps_waiting() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    let ops = settle(&mut f, LAPTOP, &[keys(PHONE).1], 1_000, &Default::default(), &record_of(&log), &r);
    let mut desk = judged(&[log.clone(), ops.clone()].concat(), OWNER, DESK, &view(&r));
    let work = rename(&mut desk, "honest work of the desk");
    let mut quiet = f.clone();
    quiet.ingest_remote(std::slice::from_ref(&work));
    checkpoint(&mut quiet, |_| {});
    f.ingest_remote(std::slice::from_ref(&work));
    let mut in_memory = f.clone();
    let mut on_its_own = f.clone();
    on_its_own.ingest_remote(std::slice::from_ref(&checkpoint(&mut desk, |_| {})));
    removed(&mut r, LAPTOP, DESK);
    for s in [&mut f, &mut in_memory, &mut on_its_own, &mut quiet] {
        judge_by(s, &r);
        assert!(owed(s), "precondition: the settling is owed");
    }
    assert_eq!(f.settling_gaps(&me, &r.base(), false, &|_| Some(i64::MAX)), None, "a member the desk let in since the last checkpoint loses the server");
    in_memory.op_log.retain(|o| o.hlc != work.hlc);
    in_memory.stored.retain(|(o, _)| o.hlc != work.hlc);
    in_memory.held.push((work, std::time::Instant::now()));
    assert_eq!(in_memory.settling_gaps(&me, &r.base(), false, &|_| Some(i64::MAX)), None, "work held in memory only");
    on_its_own.op_log.retain(|o| o.proven_device() != Some(keys(DESK).1.as_str()));
    on_its_own.stored.retain(|(o, _)| o.proven_device() != Some(keys(DESK).1.as_str()) || matches!(o.payload, P::ServerCheckpoint { .. }));
    assert_eq!(on_its_own.settling_gaps(&me, &r.base(), false, &|_| Some(i64::MAX)), None, "a checkpoint of the desk off our line");
    assert_eq!(quiet.settling_gaps(&me, &r.base(), false, &|_| Some(i64::MAX)), Some((vec![keys(DESK).1], 0)), "control: our base decides all it did");
    // A checkpoint of the desk further back than the lineage names is long decided.
    for (generation, gaps) in [(super::fold::LINEAGE as u64, None), (1_000, Some((vec![keys(DESK).1], 0)))] {
        let mut s = on_its_own.clone();
        s.base.as_mut().unwrap().generation = generation;
        assert_eq!(s.settling_gaps(&me, &r.base(), false, &|_| Some(i64::MAX)), gaps, "generation {generation}");
    }
}

/// A fresh install with a slow clock recovers by phrase: the recovery is dated before the
/// founding op of a server the lost phone founded, and its settling is owed all the same.
#[test]
fn a_recovery_dated_before_the_founding_still_owes() {
    let (_, log) = baseless_world();
    let dated = |r: &Roster, back: i64| {
        let mut v = (*view(r)).clone();
        let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
        e.auth.as_mut().unwrap().base_at = Some(super::hlc::wall_clock_ms() as i64 - back);
        v.insert(keys(OWNER).1, e);
        Arc::new(v)
    };
    let day = DAY as i64;
    let f = judged(&log, OWNER, LAPTOP, &dated(&roster_keeping(&[LAPTOP]), 40 * day));
    assert!(owed(&f), "a checkpoint goes out before the restore");
    // The founder still counts, so only dates can tell which came first: exactly for one the
    // recovery kept, to a day for one approved again since, whose clock was another.
    let made_up = replica(&f.server_id, OWNER, 99, true).create_op(P::ServerRenamed { new_name: "made up".into() });
    let kept = roster_keeping(&[PHONE, LAPTOP]);
    let mut again = roster_keeping(&[LAPTOP]);
    again.add_vouch(sign_vouch(&keys(LAPTOP).0, &keys(OWNER).1, &again.base(), &keys(PHONE).1));
    for (r, back, owes) in [(&kept, day / 2, false), (&kept, -day / 2, true), (&again, day / 2, true), (&again, 40 * day, false)] {
        let mut f = judged(&log, OWNER, LAPTOP, &dated(r, back));
        f.ingest_remote(std::slice::from_ref(&made_up));
        assert_eq!(f.unsettled_devices(&keys(OWNER).1), vec![keys(99).1], "precondition: the phone counts");
        assert_eq!(owed(&f), owes, "a founder that counts, a recovery {back} ms before the founding");
    }
    // One removed since counted under that recovery: the dates decide for it as well.
    let mut gone = kept.clone();
    let mut f = judged(&log, OWNER, LAPTOP, &dated(&gone, 40 * day));
    for p in f.retire_payloads(&keys(OWNER).1, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    removed(&mut gone, LAPTOP, PHONE);
    f.authority = dated(&gone, 40 * day);
    let _ = f.rebuild_now();
    f.ingest_remote(std::slice::from_ref(&made_up));
    assert!(f.unsettled_devices(&keys(OWNER).1) == vec![keys(99).1] && !owed(&f), "a made-up device stops the checkpoints of a server founded after the recovery");
}

/// A server retired its phone under a build whose checkpoints carry no word of it. The
/// device that remembers says so in its next checkpoint, an hour after the last at the
/// earliest and with no other change, and a member that was away is free.
#[test]
fn what_only_this_device_remembers_goes_into_its_next_checkpoint() {
    let me = keys(OWNER).1;
    let (mut f, log) = retired_long_ago_of(Some(5_000));
    let hours = |n: u64| super::hlc::wall_clock_ms() + n * 3_600_000;
    assert!(!f.checkpoint_due(&me, hours(2)), "control: the base says it");
    rename(&mut f, "by an older build");
    checkpoint(&mut f, |j| j["cp_decided"] = serde_json::json!([]));
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    judge_by(&mut m, &roster_of_removed());
    m.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    assert_eq!(held(&m), vec![keys(PHONE).1], "precondition: nothing the member can read decides the phone");
    assert!(!f.checkpoint_due(&me, hours(0)) && f.checkpoint_due(&me, hours(2)), "due once the last is an hour old");
    let mut forgot = f.clone();
    forgot.owner_mark = Default::default();
    assert!(!forgot.word_due(&me, hours(2)), "nothing remembered, nothing to say");
    let next = checkpoint(&mut f, |_| {});
    assert!(!f.checkpoint_due(&me, hours(2)), "once");
    m.ingest_remote(std::slice::from_ref(&next));
    assert!(!m.in_recovery(), "the member holds on");
}

/// While a sync still serves the retire itself, no checkpoint is due to say it.
#[test]
fn a_retire_a_sync_still_serves_needs_no_checkpoint_of_its_own() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    checkpoint(&mut f, |_| {});
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    let retire = f.stored.iter().find(|(o, _)| matches!(o.payload, P::DeviceRetired { .. })).map(|(_, k)| *k);
    assert_eq!(retire, Some(super::fold::RowKind::Dormant), "precondition: the retire is stored and served");
    assert!(f.base.as_ref().is_some_and(|b| b.state.cp_decided.is_empty()), "precondition: the phone still counted when the base was written");
    assert!(!f.checkpoint_due(&me, super::hlc::wall_clock_ms() + 2 * 3_600_000), "a checkpoint for nothing");
    rename(&mut f, "by an older build");
    checkpoint(&mut f, |j| j["cp_decided"] = serde_json::json!([]));
    let retire = f.stored.iter().find(|(o, _)| matches!(o.payload, P::DeviceRetired { .. })).map(|(_, k)| *k);
    assert_eq!(retire, Some(super::fold::RowKind::Own), "precondition: our own copy alone is left, which no sync serves");
    assert!(f.checkpoint_due(&me, super::hlc::wall_clock_ms() + 2 * 3_600_000), "nobody else can read the retire any more");
}

/// A copy of the owner's device from before the phone came back (a backup, a link snapshot)
/// catches up after the phone was let back in under a later recovery and lost: what it
/// remembers of the old retire settles nothing of this loss.
#[test]
fn a_restored_copy_remembers_nothing_of_a_later_loss() {
    let me = keys(OWNER).1;
    let mut stale = retired_long_ago(Some(5_000));
    let mut f = stale.clone();
    let mut back = roster_keeping(&[PHONE, LAPTOP]);
    judge_by(&mut f, &back);
    let mut phone = replica(&f.server_id, OWNER, PHONE, true);
    phone.authority = view(&back);
    phone.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    f.ingest_remote(std::slice::from_ref(&rename(&mut phone, "the phone again")));
    let mut lost_at_once = f.clone();
    let mut gone = back.clone();
    removed(&mut gone, LAPTOP, PHONE);
    judge_by(&mut lost_at_once, &gone);
    assert!(lost_at_once.base.as_ref().is_some_and(|b| !b.state.cp_decided.is_empty()) && lost_at_once.decided_words(&me).is_empty(), "the base's old word on the phone is repeated for its new loss");
    checkpoint(&mut f, |_| {});
    assert!(f.base.as_ref().is_some_and(|b| b.state.cp_decided.is_empty()), "precondition: the laptop takes its word back");
    removed(&mut back, LAPTOP, PHONE);
    let copy = started_again(&stale, OWNER, LAPTOP, &view(&back));
    assert_eq!(copy.owner_mark, stale.owner_mark, "precondition: the copy brings its mark");
    stale = copy;
    stale.ingest_remote(&f.served_log().into_iter().cloned().collect::<Vec<_>>());
    judge_by(&mut stale, &back);
    assert_eq!(stale.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
    assert!(stale.settle_owed(&me), "the old retire settles the new loss: a checkpoint bakes the step back in");
    // The same copy where the phone never came back goes on remembering, a further recovery later too.
    let mut same = started_again(&retired_long_ago(None), OWNER, LAPTOP, &view_removed());
    rename(&mut same, "on");
    checkpoint(&mut same, |j| (j["cp_endorsed"], j["cp_decided"]) = (serde_json::json!([]), serde_json::json!([])));
    assert!(!owed(&same), "control: the removal it knew");
    judge_by(&mut same, &roster_keeping(&[LAPTOP]));
    assert!(same.open_devices(&me).is_empty(), "control: a recovery that lets nobody back in");
}

/// The same copy with its own copies of the retire (two of them) still held when it hears of
/// the later loss: evidence it knew before says nothing of that loss once it is gone.
#[test]
fn a_restored_copys_old_retires_never_date_a_later_removal() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    f.author_checked(P::DeviceRetired { device: keys(PHONE).1, ops: Vec::new(), posts_until_ms: Some(6_000), restore: None }).expect("a second one");
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    for _ in 0..2 {
        rename(&mut f, "on");
        checkpoint(&mut f, |j| j["cp_decided"] = serde_json::json!([]));
    }
    let own = |f: &ServerState| f.stored.iter().filter(|(o, k)| matches!(o.payload, P::DeviceRetired { .. }) && *k == super::fold::RowKind::Own).count();
    assert_eq!(own(&f), 2, "precondition: both held as our own copies");
    let mut same = f.clone();
    own_copies_age_out(&mut same);
    assert!(own(&same) == 0 && same.open_devices(&me).is_empty(), "control: remembered under the removal it knew");
    // Let back in by another recovery and removed under that one.
    let mut again = roster_keeping(&[PHONE, LAPTOP]);
    again.add_phrase_statement(&r_pub_of(&keys(RECOVERY).0), Some(sign_recovery(&keys(OWNER).0, &keys(RECOVERY).0, 3_000, &[keys(PHONE).1, keys(LAPTOP).1], false)), None).expect("the later recovery");
    assert_ne!(again.base(), r.base(), "precondition");
    removed(&mut again, LAPTOP, PHONE);
    let mut copy = started_again(&f, OWNER, LAPTOP, &view(&again));
    let _ = copy.rebuild_now();
    own_copies_age_out(&mut copy);
    assert_eq!(copy.open_devices(&me), vec![keys(PHONE).1], "an old retire settles the later loss");
}

/// The memory holds only devices we can be asked about: what a settling names of made-up
/// ones takes no place there, nor in our checkpoints' word.
#[test]
fn made_up_devices_take_no_place_in_the_owners_memory() {
    let (_, log) = baseless_world();
    let r = roster_keeping(&[LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&roster_keeping(&[PHONE, LAPTOP])));
    judge_by(&mut f, &r);
    let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1, keys(99).1], 1_000, &Default::default(), &record_of(&log), &r);
    let mark = serde_json::to_value(&f.owner_mark).unwrap();
    let named: Vec<&String> = mark["decided"].as_object().expect("a table").keys().collect();
    assert_eq!(named, vec![&keys(PHONE).1], "the lost phone alone");
    assert_eq!(f.decided_words(&keys(OWNER).1).into_iter().map(|w| w.device).collect::<Vec<_>>(), vec![keys(PHONE).1]);
}

/// A settling carries on what its writer knows of devices retired before, without the words
/// that rest on a device it drops: a member back later reads both decisions.
#[test]
fn a_settling_carries_the_word_on_a_device_retired_before() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    for _ in 0..3 {
        rename(&mut f, "on");
        checkpoint(&mut f, |_| {});
    }
    let mut desk = judged(&log, OWNER, DESK, &view(&r));
    desk.ingest_remote(&f.served_log().into_iter().filter(|o| !matches!(o.payload, P::DeviceRetired { .. })).cloned().collect::<Vec<_>>());
    assert!(!desk.held_ops().any(|o| matches!(o.payload, P::DeviceRetired { .. })), "precondition: the desk knows the retire by the laptop's word alone");
    let (mut without_desk, mut without_laptop) = (r.clone(), r.clone());
    removed(&mut without_desk, LAPTOP, DESK);
    removed(&mut without_laptop, DESK, LAPTOP);
    let words = |s: &ServerState| s.base.as_ref().map(|b| b.state.cp_decided.iter().map(|w| w.device.clone()).collect::<Vec<_>>()).unwrap();
    judge_by(&mut f, &without_desk);
    let _ = settle(&mut f, LAPTOP, &[keys(DESK).1], 9_000, &Default::default(), &SettleOn::OurBase, &without_desk);
    assert_eq!(words(&f), vec![keys(PHONE).1], "the laptop's own word");
    let _ = settle(&mut desk, DESK, &[keys(LAPTOP).1], 9_000, &Default::default(), &SettleOn::OurBase, &without_laptop);
    assert_eq!(words(&desk), Vec::<String>::new(), "a word that rests on the device this settling drops");
}

/// Two devices retired under 0.15.3, whose checkpoints left only their post windows: a
/// further settling names each by its own window, never past its removal, so the posts
/// from before stay readable and none after them comes in.
#[test]
fn a_further_settling_keeps_the_post_windows_of_retired_devices() {
    let me = keys(OWNER).1;
    let (_, mut log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut desk = judged(&log, OWNER, DESK, &view(&r));
    log.push(rename(&mut desk, "desk"));
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for (d, until) in [(PHONE, 5_000), (DESK, 7_000)] {
        for p in f.retire_payloads(&me, &keys(d).1, Some(until)) {
            f.author_checked(p).expect("the retire");
        }
        removed(&mut r, LAPTOP, d);
    }
    judge_by(&mut f, &r);
    // A third checkpoint would fold the retires again.
    for _ in 0..2 {
        rename(&mut f, "on");
        checkpoint(&mut f, |j| (j["cp_decided"], j["cp_endorsed"]) = (serde_json::json!([]), serde_json::json!([])));
    }
    f.stored.retain(|(o, _)| !matches!(o.payload, P::DeviceRetired { .. }));
    f.owner_mark = Default::default();
    // The desk's op left the log with the base that decided it; a member's copy comes back.
    f.held.extend(log.iter().filter(|o| o.proven_device() == Some(keys(DESK).1.as_str())).map(|o| (o.clone(), std::time::Instant::now())));
    let mut both = vec![keys(PHONE).1, keys(DESK).1];
    both.sort();
    assert_eq!(f.unsettled_devices(&me), both, "precondition: a window decides nothing");
    let gaps = |f: &ServerState, gone: i64| f.settling_gaps(&me, &r.base(), false, &|_| Some(gone));
    assert_eq!(gaps(&f, 4_000), Some((both.clone(), 4_000)), "never past the removal");
    // A made-up device on a server founded after the recovery is owed nothing, so it stops nothing.
    let mut junk = f.clone();
    let mut v = (*view(&r)).clone();
    let mut e = v.entry(&me).cloned().unwrap();
    e.auth.as_mut().unwrap().base_at = Some(2_000);
    v.insert(me.clone(), e);
    junk.authority = Arc::new(v);
    junk.held.push((replica(&f.server_id, OWNER, 99, true).create_op(P::ServerRenamed { new_name: "made up".into() }), std::time::Instant::now()));
    assert_eq!((junk.open_devices(&me).len(), gaps(&junk, 4_000)), (3, Some((both.clone(), 4_000))));
    let (first, t) = gaps(&f, 9_000).expect("due");
    assert_eq!((first.clone(), t), (vec![keys(PHONE).1], 5_000), "one date a stamp, the earliest first");
    let _ = settle(&mut f, LAPTOP, &first, t, &Default::default(), &SettleOn::OurBase, &r);
    let (second, t) = gaps(&f, 9_000).expect("due");
    assert_eq!((second.clone(), t), (vec![keys(DESK).1], 7_000));
    let _ = settle(&mut f, LAPTOP, &second, t, &Default::default(), &SettleOn::OurBase, &r);
    assert_eq!((window(&f, PHONE), window(&f, DESK), gaps(&f, 9_000)), (Some(5_000), Some(7_000), None));
}

/// A stolen device can neither give itself a post window nor endorse its own work: the next
/// honest checkpoint drops what the base says of the device that wrote it.
#[test]
fn an_honest_checkpoint_drops_what_a_device_says_of_itself() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    for (about, kept) in [(PHONE, false), (DESK, true)] {
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        f.ingest_remote(std::slice::from_ref(&checkpoint(&mut judged(&log, OWNER, PHONE, &view(&r)), |j| forge(j, about, LAPTOP))));
        assert_eq!(window(&f, about).is_some(), kept, "the window the laptop reads");
        // The desk did nothing here and the window the base names is later: nothing to write.
        let retire = f.retire_payloads(&me, &keys(about).1, Some(5_000)).into_iter().find_map(|p| match p {
            P::DeviceRetired { posts_until_ms, .. } => posts_until_ms,
            _ => None,
        });
        assert_eq!(retire, (!kept).then_some(5_000), "and the window a retire of it takes over");
        rename(&mut f, "on");
        checkpoint(&mut f, |_| {});
        let st = &f.base.as_ref().unwrap().state;
        assert_eq!((!st.cp_posts_until.is_empty(), !st.cp_endorsed.is_empty()), (kept, kept), "a window or endorsement for {}", if kept { "another device rides on" } else { "itself" });
        assert!(st.cp_decided.is_empty(), "a word on a device that counts");
    }
}

/// The desk, stolen and still counted, writes a settling of nobody real under the current
/// recovery before the restore wrote its own. Once the desk is gone that settled nothing.
#[test]
fn a_recovery_is_settled_only_by_a_device_that_counts() {
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[LAPTOP, DESK, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    assert!(owed(&f), "precondition: nothing settled the phone yet");
    let mut thief = judged(&log, OWNER, DESK, &view(&r));
    f.ingest_remote(&settle(&mut thief, DESK, &[keys(99).1], 1_000, &Default::default(), &SettleOn::Rollback, &r));
    let _ = f.rebuild_now();
    assert!(!owed(&f), "precondition: taken while the desk counts");
    let lost = |s: &ServerState| s.recovery_settled(&keys(OWNER).1, &r.base()).is_some();
    assert!(lost(&f), "precondition");
    removed(&mut r, TABLET, DESK);
    f.authority = view(&r);
    assert!(f.recovery_settled(&keys(OWNER).1, &r.base()).is_none(), "a removed device's settling settles the recovery");
    judge_by(&mut f, &r);
    assert!(owed(&f), "a checkpoint goes out before the phone's restore settles here");
    // The restore's own settling, on that one or not, dates what it left out.
    let made_up = replica(&f.server_id, OWNER, 95, true).create_op(P::ServerRenamed { new_name: "left out".into() });
    f.ingest_remote(std::slice::from_ref(&made_up));
    for on in [SettleOn::OurBase, SettleOn::Rollback] {
        let mut f = f.clone();
        let _ = settle(&mut f, LAPTOP, &[keys(PHONE).1, keys(DESK).1], 7_000, &Default::default(), &on, &r);
        for i in 0..3 {
            assert_eq!(f.settling_gaps(&keys(OWNER).1, &r.base(), false, &|_| None), Some((vec![keys(95).1], 7_000)), "by the thief's date ({on:?}, {i})");
            rename(&mut f, "on");
            checkpoint(&mut f, |_| {});
        }
    }
}

/// A member still held for one lost device learns of another: the key set in between is one
/// the second device knew, so it admits nobody until the owner sets another.
#[test]
fn a_hold_that_grows_by_a_device_makes_the_key_it_knew_wait() {
    let (_, mut log) = baseless_world();
    let mut r = roster_keeping(&[LAPTOP, TABLET]);
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&roster_keeping(&[PHONE, LAPTOP, TABLET])));
    judge_by(&mut m, &r);
    assert_eq!(held(&m), vec![keys(PHONE).1], "precondition: held for the phone");
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    log.push(f.author_checked(P::JoinKeySet { secret: super::operations::JoinSecret("07".repeat(32)) }).expect("the reset"));
    let mut tablet = judged(&log, OWNER, TABLET, &view(&r));
    let work = rename(&mut tablet, "by the tablet");
    m.ingest_remote(&[log.last().unwrap().clone(), work]);
    // The recovery's own date is long past: only what the hold saw tells of the cut.
    let past = |r: &Roster| {
        let mut v = (*view(r)).clone();
        let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
        e.auth.as_mut().unwrap().cut_ms = Some(2_000);
        v.insert(keys(OWNER).1, e);
        Arc::new(v)
    };
    m.authority = past(&r);
    let _ = m.rebuild_now();
    assert!(m.in_recovery() && !m.join_key_waits(), "precondition: a key set since the phone's loss admits");
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    removed(&mut r, LAPTOP, TABLET);
    m.authority = past(&r);
    let _ = m.rebuild_now();
    assert_eq!(held(&m).len(), 2, "precondition: the hold grew");
    let cut = m.owner_cut_ms();
    assert!(m.join_key_waits() && m.join_key_admits_nobody(), "the key the tablet knew admits newcomers");
    let _ = m.rebuild_now();
    assert_eq!(m.owner_cut_ms(), cut, "and nothing new, no later cut");
}

/// A checkpoint says nothing of a device its writer counts, also where the base does and is
/// newer than the last recovery: the writer's roster may lag behind that word, or a stolen
/// device wrote it.
#[test]
fn a_checkpoint_passes_no_word_on_a_device_its_writer_counts() {
    let (_, log) = baseless_world();
    let r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut v = (*view(&r)).clone();
    let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
    e.auth.as_mut().unwrap().base_at = Some(2_000);
    v.insert(keys(OWNER).1, e);
    let v = Arc::new(v);
    let mut f = judged(&log, OWNER, LAPTOP, &v);
    f.ingest_remote(std::slice::from_ref(&checkpoint(&mut judged(&log, OWNER, PHONE, &v), |j| forge(j, DESK, LAPTOP))));
    assert!(f.base.as_ref().is_some_and(|b| b.state.cp_decided.len() == 1), "precondition");
    assert!(f.decided_words(&keys(OWNER).1).is_empty(), "the stolen phone's word on the desk goes on under the laptop's name");
}

/// The desk held the laptop's retire of the phone. Once the laptop is lost itself, what the
/// desk remembers of that retire decides nothing any more.
#[test]
fn a_retire_is_remembered_only_while_its_signer_counts() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK, TABLET]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    let mut desk = judged(&f.op_log, OWNER, DESK, &view(&r));
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut desk, &r);
    for _ in 0..2 {
        rename(&mut desk, "on");
        checkpoint(&mut desk, |_| {});
    }
    desk.stored.retain(|(o, _)| !matches!(o.payload, P::DeviceRetired { .. }));
    assert!(desk.open_devices(&me).is_empty() && !owed(&desk), "precondition: decided");
    removed(&mut r, TABLET, LAPTOP);
    judge_by(&mut desk, &r);
    assert!(desk.open_devices(&me).contains(&keys(PHONE).1) && owed(&desk), "a removed device's retire goes on deciding");
    assert!(!desk.word_due(&me, super::hlc::wall_clock_ms() + 2 * 3_600_000), "and it has nothing to say of it");
}

/// A hold a build up to 0.15.3 opened ends on the newest settling as it always did, also
/// where an op it keeps is dated later (the lost device had not heard of it) and an
/// ordinary checkpoint already stands on that settling.
#[test]
fn an_older_builds_hold_ends_on_the_newest_settling_whatever_its_date() {
    let (_, log) = baseless_world();
    let all = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let kept = roster_keeping(&[PHONE, LAPTOP]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&all));
    judge_by(&mut f, &kept);
    let mut ops = settle(&mut f, LAPTOP, &[keys(DESK).1], 1_000, &Default::default(), &SettleOn::Rollback, &kept);
    rename(&mut f, "on");
    ops.push(checkpoint(&mut f, |j| j["cp_decided"] = serde_json::json!([])));
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&all));
    m.ingest_remote(std::slice::from_ref(&rename(&mut judged(&log, OWNER, DESK, &view(&all)), "late")));
    judge_by(&mut m, &kept);
    let mut r = (**m.recovery.as_ref().expect("held")).clone();
    r.known.clear();
    m.recovery = Some(Arc::new(r));
    m.ingest_remote(&ops);
    assert_eq!(m.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
    assert!(!m.in_recovery(), "the member holds on for good");
}

/// A word per name, each on the laptop's retire.
fn words_on(names: impl Iterator<Item = String>) -> serde_json::Value {
    names.map(|d| serde_json::json!({ "device": d, "id": "ab".repeat(32), "on": [keys(LAPTOP).1] })).collect()
}

/// Only its writer bounds the list, and one op may hold 16 MiB: a stolen device that still
/// counts fills it. A reader takes the first 64 entries, as many as an honest writer signs,
/// and checks no signature for one, whatever the list's length and whoever wrote it.
#[test]
fn a_checkpoint_full_of_words_costs_its_reader_no_more_than_an_honest_list() {
    use super::operations::{MAX_DECIDED_DEVICES, PROOF_CHECKS};
    let me = keys(OWNER).1;
    let in_two_hours = super::hlc::wall_clock_ms() + 2 * 3_600_000;
    let checks = |work: &mut dyn FnMut()| {
        let before = PROOF_CHECKS.get();
        work();
        PROOF_CHECKS.get() - before
    };
    let mut due_cost = Vec::new();
    for n in [1, MAX_DECIDED_DEVICES, 3_000] {
        let mut f = retired_long_ago(Some(5_000));
        let served: Vec<CrdtOp> = f.served_log().into_iter().cloned().collect();
        let mut stolen = judged(&served, OWNER, LAPTOP, &f.authority.clone());
        rename(&mut stolen, "x");
        let cp = checkpoint(&mut stolen, |j| j["cp_decided"] = words_on((0..n).map(|i| format!("d{i:04}"))));
        f.ingest_remote(std::slice::from_ref(&cp));
        let base = f.base.clone().unwrap();
        assert_eq!(base.hash, cp.content_hash(), "precondition");
        let read = n.min(MAX_DECIDED_DEVICES);
        assert_eq!(base.state.cp_decided.len(), read, "entries read of {n}");
        assert!(f.word_on(&base, &me, &format!("d{:04}", read - 1)).is_some(), "the last entry of an honest list of {n}");
        assert!(f.word_on(&base, &me, &format!("d{read:04}")).is_none());
        assert_eq!(checks(&mut || assert_eq!(f.decided_words(&me).len(), (n + 1).min(MAX_DECIDED_DEVICES))), 0, "signatures checked to read {n} words");
        due_cost.push(checks(&mut || {
            let _ = f.checkpoint_due(&me, in_two_hours);
        }));
        // Its writer lost: the list is worth nothing and costs nothing.
        let mut gone = f.clone();
        gone.authority = view(&roster_keeping(&[DESK]));
        assert_eq!(checks(&mut || assert!(gone.word_on(&base, &me, "d0000").is_none())), 0);
    }
    assert_eq!(due_cost, vec![due_cost[0]; 3], "signatures checked by one `checkpoint_due`, by the list's length");
}

/// Junk before an honest word leaves its device undecided, as if the stolen desk had left the
/// word out: the away member holds on. The laptop's next checkpoint says it again, first.
#[test]
fn junk_ahead_of_an_honest_word_decides_nobody() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
    let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
    for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
        f.author_checked(p).expect("the retire");
    }
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut f, &r);
    for _ in 0..2 {
        rename(&mut f, "on");
        checkpoint(&mut f, |_| {});
    }
    own_copies_age_out(&mut f);
    let mut stolen = judged(&f.served_log().into_iter().cloned().collect::<Vec<_>>(), OWNER, DESK, &view(&r));
    rename(&mut stolen, "x");
    let junk = (0..super::operations::MAX_DECIDED_DEVICES).map(|i| format!("junk{i:04}"));
    let cp = checkpoint(&mut stolen, |j| j["cp_decided"] = words_on(junk.chain([keys(PHONE).1])));
    f.ingest_remote(std::slice::from_ref(&cp));
    let served = |s: &ServerState| s.served_log().into_iter().filter(|o| !matches!(o.payload, P::DeviceRetired { .. })).cloned().collect::<Vec<_>>();
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    judge_by(&mut m, &r);
    m.ingest_remote(&served(&f));
    assert_eq!(m.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition: caught up");
    assert_eq!(held(&m), vec![keys(PHONE).1], "a word past the bound is read");
    assert!(!owed(&f), "our own memory goes on deciding");
    rename(&mut f, "on");
    let next = checkpoint(&mut f, |_| {});
    assert_eq!(f.decided_words(&me)[0].device, keys(PHONE).1);
    m.ingest_remote(&served(&f));
    assert_eq!(m.base.as_ref().map(|b| b.hash), Some(next.content_hash()), "precondition: caught up");
    assert!(!m.in_recovery(), "junk pushed our own word out of our checkpoint");
}

/// The base may still be the stolen phone's own checkpoint, or its parent, when the owner
/// removes the phone the ordinary way: what it says there of itself, a window to the year 2255
/// and an op it held back, counts for nothing, at the remover, at a member that gets it all
/// in one batch, and after a restart.
#[test]
fn an_ordinary_removal_ends_what_the_phone_wrote_for_itself() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    let far = 9_000_000_000_000i64;
    for carried in [false, true] {
        let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        let mut thief = judged(&log, OWNER, PHONE, &view(&r));
        let stash = thief.clone().create_op(P::ServerRenamed { new_name: "stolen".into() });
        super::hold::tests::pass(stash.hlc.physical_ms);
        let cp = checkpoint(&mut thief, |j| {
            forge(j, PHONE, LAPTOP);
            j["cp_endorsed"][0]["refs"] = serde_json::json!([super::operations::OpRef::of(&stash)]);
        });
        f.ingest_remote(std::slice::from_ref(&cp));
        assert_eq!(f.base.as_ref().map(|b| b.hash), Some(cp.content_hash()), "precondition");
        if carried {
            rename(&mut f, "on");
            checkpoint(&mut f, |_| {});
        }
        for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
            f.author_checked(p).expect("the retire");
        }
        removed(&mut r, LAPTOP, PHONE);
        judge_by(&mut f, &r);
        let batch: Vec<CrdtOp> = f.served_log().into_iter().cloned().chain([cp, stash.clone()]).collect();
        f.ingest_remote(std::slice::from_ref(&stash));
        let mut m = replica(&f.server_id, MEMBER, MEMBER_PHONE, true);
        m.authority = view(&r);
        m.ingest_remote(&batch);
        assert_eq!(m.base.as_ref().map(|b| b.hash), f.base.as_ref().map(|b| b.hash), "precondition: caught up");
        let again = started_again(&f, OWNER, LAPTOP, &view(&r));
        for (who, s) in [("the remover", &f), ("a member", &m), ("the remover after a restart", &again)] {
            assert_ne!(s.name.read(), "stolen", "{who}, carried {carried}: an op the phone held back folds");
            assert!(s.verdict(&stash) != super::authority::Verdict::Counted, "{who}, carried {carried}: it counts");
            assert!(!s.post_allowed(&me, Some(&keys(PHONE).1), far - 1), "{who}, carried {carried}: its posts are let in for good");
        }
    }
}

/// Nor does it vouch there for checkpoints it held back: a longer line of its own never
/// takes the place of what the owner stands on.
#[test]
fn a_stolen_phones_checkpoint_makes_none_it_held_back_eligible() {
    let me = keys(OWNER).1;
    let (_, log) = baseless_world();
    for carried in [false, true] {
        let mut r = roster_keeping(&[PHONE, LAPTOP, DESK]);
        let mut f = judged(&log, OWNER, LAPTOP, &view(&r));
        let mut thief = judged(&log, OWNER, PHONE, &view(&r));
        let mut hidden = thief.clone();
        let line: Vec<CrdtOp> = (0..3)
            .flat_map(|_| [rename(&mut hidden, "stolen"), checkpoint(&mut hidden, |_| {})])
            .collect();
        super::hold::tests::pass(line[5].hlc.physical_ms);
        let cp = checkpoint(&mut thief, |j| {
            forge(j, PHONE, LAPTOP);
            j["cp_endorsed"][0]["refs"] = line.iter().filter(|o| matches!(o.payload, P::ServerCheckpoint { .. })).map(|o| serde_json::json!(super::operations::OpRef::of(o))).collect();
        });
        f.ingest_remote(std::slice::from_ref(&cp));
        if carried {
            rename(&mut f, "on");
            checkpoint(&mut f, |_| {});
        }
        for p in f.retire_payloads(&me, &keys(PHONE).1, Some(5_000)) {
            f.author_checked(p).expect("the retire");
        }
        removed(&mut r, LAPTOP, PHONE);
        judge_by(&mut f, &r);
        let ours = f.base.as_ref().map(|b| b.hash);
        assert!(carried || ours == Some(cp.content_hash()), "precondition: the retire names its checkpoint, so it stays the base");
        f.ingest_remote(&line);
        let _ = f.rebuild_now();
        assert!(f.base.as_ref().map(|b| b.hash) == ours && f.name.read() != "stolen", "carried {carried}: the owner stands on a checkpoint the phone held back, name {}", f.name.read());
    }
}

/// The owner's stolen phone consents to a member's roster, so the member's retire of it is
/// admitted. The owner's memory takes none but its own: the member's, never signed by a
/// device of ours, would push ours out and stop the owner's checkpoints.
#[test]
fn a_member_that_lists_the_owners_phone_retires_nothing_of_ours() {
    let (_, log) = baseless_world();
    let mut theirs = Roster::genesis(&keys(MEMBER).0, &keys(super::hold::tests::MEMBER_RECOVERY).0, &keys(MEMBER_PHONE).0, 1_000);
    theirs.add_vouch(sign_vouch(&keys(MEMBER_PHONE).0, &keys(MEMBER).1, &theirs.base(), &keys(PHONE).1));
    theirs.add_consent(sign_consent(&keys(PHONE).0, &keys(MEMBER).1));
    let mut v = (*view_removed()).clone();
    v.insert(keys(MEMBER).1, super::authority::judge(&keys(MEMBER).1, &super::authority::KeyRule::FirstHeld, &[&theirs.reverified()]));
    let v = Arc::new(v);
    assert!(v.counts(&keys(MEMBER).1, &keys(PHONE).1) && log[0].author == keys(OWNER).1, "precondition: the member's roster lists the owner's phone");
    let mut f = retired_long_ago(Some(5_000));
    f.authority = v.clone();
    let _ = f.rebuild_now();
    let mut m = judged(&f.served_log().into_iter().cloned().collect::<Vec<_>>(), MEMBER, MEMBER_PHONE, &v);
    let op = m.create_op(P::DeviceRetired { device: keys(PHONE).1, ops: Vec::new(), posts_until_ms: Some(1), restore: None });
    f.ingest_remote(std::slice::from_ref(&op));
    let _ = f.rebuild_now();
    assert!(f.op_log.iter().chain(f.stored.iter().map(|(o, _)| o)).any(|o| o.hlc == op.hlc), "precondition: its retire is admitted");
    // The memory alone, without the word our base says of the phone.
    Arc::make_mut(f.base.as_mut().map(|b| &mut b.state).unwrap()).cp_decided.clear();
    assert!(!owed(&f), "a member's retire of our device took the place of ours in the memory");
}

/// The owner's view with a recovery long past: only what a hold saw dates its cut.
fn long_recovered(r: &Roster) -> Arc<AuthorityView> {
    let mut v = (*view(r)).clone();
    let mut e = v.entry(&keys(OWNER).1).cloned().unwrap();
    e.auth.as_mut().unwrap().cut_ms = Some(2_000);
    v.insert(keys(OWNER).1, e);
    Arc::new(v)
}

/// The desk is let back in while the hold for the phone goes on, learns the key set since,
/// and is lost again: that key waits too.
#[test]
fn a_device_lost_again_inside_one_hold_moves_the_cut() {
    let (_, mut log) = baseless_world();
    let all = roster_keeping(&[PHONE, LAPTOP, DESK]);
    log.push(rename(&mut judged(&log, OWNER, DESK, &view(&all)), "desk"));
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&all));
    let mut r = roster_keeping(&[LAPTOP]);
    judge_by(&mut m, &r);
    assert_eq!(held(&m).len(), 2, "precondition: held for both");
    r.add_vouch(sign_vouch(&keys(LAPTOP).0, &keys(OWNER).1, &r.base(), &keys(DESK).1));
    r.add_consent(sign_consent(&keys(DESK).0, &keys(OWNER).1));
    judge_by(&mut m, &r);
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    let key = judged(&log, OWNER, LAPTOP, &view(&r)).author_checked(P::JoinKeySet { secret: super::operations::JoinSecret("07".repeat(32)) }).expect("the reset");
    let work = rename(&mut judged(&log, OWNER, DESK, &view(&r)), "the desk again");
    m.ingest_remote(&[key, work]);
    m.authority = long_recovered(&r);
    let _ = m.rebuild_now();
    assert!(m.in_recovery() && !m.join_key_waits(), "precondition: held for the phone still, the key set since admits");
    super::hold::tests::pass(super::hlc::wall_clock_ms());
    removed(&mut r, LAPTOP, DESK);
    m.authority = long_recovered(&r);
    let _ = m.rebuild_now();
    assert!(m.in_recovery() && m.join_key_waits(), "a key the desk knew when it was lost again admits newcomers");
}

/// Our clock is set back between two losses: the cut stays where the earlier one put it.
#[test]
fn a_clock_set_back_never_moves_the_cut_back() {
    let (_, mut log) = baseless_world();
    let mut r = roster_keeping(&[PHONE, LAPTOP, DESK, TABLET]);
    for d in [DESK, TABLET] {
        let op = rename(&mut judged(&log, OWNER, d, &view(&r)), "x");
        log.push(op);
    }
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &view(&r));
    removed(&mut r, LAPTOP, PHONE);
    judge_by(&mut m, &r);
    let ahead = super::hlc::ClockAhead;
    ahead.pass(3_600_000);
    removed(&mut r, LAPTOP, DESK);
    judge_by(&mut m, &r);
    let cut = m.owner_cut_ms();
    drop(ahead);
    removed(&mut r, LAPTOP, TABLET);
    judge_by(&mut m, &r);
    assert_eq!(held(&m).len(), 3, "precondition");
    assert_eq!(m.owner_cut_ms(), cut, "the cut went back with the clock");
}

/// Whoever holds the master key alone, or the lost phone itself, signs on during the hold:
/// none of it is lost work of a device that counted here, so the cut stays and a key set
/// since goes on admitting.
#[test]
fn made_up_devices_and_a_lost_devices_late_ops_never_move_the_cut() {
    let (_, log) = baseless_world();
    let before = view(&roster_keeping(&[PHONE, LAPTOP]));
    let mut m = judged(&log, MEMBER, MEMBER_PHONE, &before);
    judge_by(&mut m, &roster_keeping(&[LAPTOP]));
    let cut = m.recovery.as_ref().expect("held").owner_at;
    assert!(cut.is_some(), "precondition");
    for d in 95..98u8 {
        super::hold::tests::pass(super::hlc::wall_clock_ms());
        let made_up = replica(&m.server_id, OWNER, d, true).create_op(P::ServerRenamed { new_name: "made up".into() });
        let late = rename(&mut judged(&log, OWNER, PHONE, &before), "late");
        m.ingest_remote(&[made_up, late]);
        let _ = m.rebuild_now();
    }
    assert_eq!(m.recovery.as_ref().expect("the hold goes on").owner_at, cut);
}
