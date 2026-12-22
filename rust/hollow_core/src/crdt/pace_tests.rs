//! HOL-SEC-264: the span cap, the backdating clause and the day's pace of brand-new
//! identities, judged by the answerer on the fold's own list (DESIGN sections 41-43, 48).

use super::*;
use crate::crdt::limits::{self, PACE_FROM_MS, PACE_WINDOW_MS};
use crate::crdt::operations::{JoinAsk, JoinSecret, JoinWithdrawal};
use crate::crdt::testkeys::{keys, keys_n, owned_state};
use crate::identity::native_identity::NativeKeypair;
use crate::node::join_verdict::{self, Verdict};

const DAY: u64 = 24 * 3600 * 1000;
const NOW: u64 = PACE_FROM_MS + 10 * DAY;

fn key_text(b: u8) -> String {
    crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&[b; 32]))
}

/// An owner's server with invite key 9 in force and a pace of `pace`.
fn server(pace: u32) -> (ServerState, String) {
    let (mut s, owner) = owned_state("s1", "Paced", 1);
    // The seat is stamped by the wall clock: left there, it falls inside the windows
    // read near `NOW` once the wall reaches them, and every pace count is one higher.
    for span in s.member_record.get_mut(&owner).into_iter().flatten() {
        span.from_ms = PACE_FROM_MS - DAY;
    }
    let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([9u8; 32])) });
    let _ = s.apply_op(&op);
    let op = s.create_op(CrdtPayload::ServerSettingChanged { key: limits::FRESH_MEMBER_PACE_KEY.into(), value: pace.to_string() });
    let _ = s.apply_op(&op);
    (s, owner)
}

fn joiner(n: u32) -> (NativeKeypair, String) {
    let (kp, id, _) = keys_n(n);
    (kp, id)
}

/// The owner's admission of `who`, at `ms`, on an ask signed then.
fn admission(s: &ServerState, owner: &str, who: &NativeKeypair, ms: u64) -> CrdtOp {
    let ask = JoinAsk::sign_for_invite(&s.server_id, ms as i64, &key_text(9), who).unwrap();
    CrdtOp {
        server_id: s.server_id.clone(),
        hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: owner.to_string() },
        author: owner.to_string(),
        payload: CrdtPayload::MemberAdded {
            peer_id: who.peer_id(),
            display_name: join_verdict::admission_name(&who.peer_id()),
            follow: None,
            ask: Some(ask),
        },
        auth: None,
        dev: None,
    }
}

fn admit(s: &mut ServerState, owner: &str, who: &NativeKeypair, ms: u64) {
    let op = admission(s, owner, who, ms);
    s.apply_op(&op).unwrap();
}

fn leave(s: &mut ServerState, who: &str, ms: u64) {
    let op = CrdtOp {
        server_id: s.server_id.clone(),
        hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: who.to_string() },
        author: who.to_string(),
        payload: CrdtPayload::MemberRemoved { peer_id: who.to_string(), seen: None },
        auth: None,
        dev: None,
    };
    s.apply_op(&op).unwrap();
}

/// The founder's seat lies outside every window these tests read at `NOW`.
fn answered(s: &ServerState, op: &CrdtOp) -> Option<AdmissionRefusal> {
    s.admission_refusal_answering(op)
}

#[test]
fn fresh_identities_per_window_are_charged_and_the_window_frees() {
    let (mut s, owner) = server(2);
    for n in 0..2 {
        admit(&mut s, &owner, &joiner(n).0, NOW - 3600_000 + u64::from(n));
    }
    let third = admission(&s, &owner, &joiner(2).0, NOW);
    assert_eq!(answered(&s, &third), Some(AdmissionRefusal::Pace), "the day's room is taken");
    let later = admission(&s, &owner, &joiner(2).0, NOW - 3600_000 + PACE_WINDOW_MS);
    assert_eq!(answered(&s, &later), None, "a place frees when the first admission leaves the window");
}

#[test]
fn the_fold_leaves_the_pace_and_the_span_cap_to_the_answerer() {
    let (mut s, owner) = server(1);
    admit(&mut s, &owner, &joiner(0).0, NOW - 1000);
    let over = admission(&s, &owner, &joiner(1).0, NOW);
    assert_eq!(answered(&s, &over), Some(AdmissionRefusal::Pace));
    assert_eq!(s.admission_refusal(&over), None, "a 0.14.x answerer's admission past the pace folds here too");
    assert!(s.op_allowed_by_rules(&over));
}

#[test]
fn a_rejoin_is_not_charged() {
    let (mut s, owner) = server(1);
    let (back, back_id) = joiner(0);
    admit(&mut s, &owner, &back, NOW - 2 * DAY);
    leave(&mut s, &back_id, NOW - DAY);
    admit(&mut s, &owner, &joiner(1).0, NOW - 1000);
    assert_eq!(answered(&s, &admission(&s, &owner, &joiner(2).0, NOW)), Some(AdmissionRefusal::Pace));
    assert_eq!(answered(&s, &admission(&s, &owner, &back, NOW)), None, "a returning identity needs no room");
    let (legacy, legacy_id) = joiner(3);
    s.members.insert(legacy_id.clone(), MemberInfo { peer_id: legacy_id.clone(), display_name: "m".into() });
    assert!(s.events_of(&legacy_id).is_empty(), "precondition: a member from before records");
    assert_eq!(answered(&s, &admission(&s, &owner, &legacy, NOW)), None, "a member from before records needs no room");
}

#[test]
fn admissions_before_the_rule_are_not_charged() {
    let (mut s, owner) = server(1);
    admit(&mut s, &owner, &joiner(0).0, PACE_FROM_MS - 1000);
    let at_start = admission(&s, &owner, &joiner(1).0, PACE_FROM_MS + 1000);
    assert_eq!(answered(&s, &at_start), None, "an identity first admitted before the rule fills no window");
    admit(&mut s, &owner, &joiner(2).0, PACE_FROM_MS - 500);
    let before = admission(&s, &owner, &joiner(3).0, PACE_FROM_MS - 100);
    assert_eq!(answered(&s, &before), None, "an admission dated before the rule is never paced");
    s.checkpoint_hlc = Some(HlcTimestamp { physical_ms: NOW, counter: 0, actor: owner.clone() });
    assert_eq!(answered(&s, &before), None, "nor meets the backdating clause, days behind the base");
}

#[test]
fn one_identity_keeps_at_most_32_spans() {
    let (mut s, owner) = server(5000);
    let (churn, churn_id) = joiner(0);
    let mut at = NOW - 40 * DAY;
    for _ in 0..limits::MAX_SPANS_PER_IDENTITY {
        admit(&mut s, &owner, &churn, at);
        leave(&mut s, &churn_id, at + 10);
        at += 1000;
    }
    assert_eq!(s.member_record[&churn_id].len(), limits::MAX_SPANS_PER_IDENTITY);
    let again = admission(&s, &owner, &churn, NOW);
    assert_eq!(answered(&s, &again), Some(AdmissionRefusal::Spans));
    assert_eq!(s.admission_refusal(&again), None, "judged by the answerer until the fold takes it");
    let (other, other_id) = joiner(1);
    admit(&mut s, &owner, &other, NOW - DAY * 2);
    leave(&mut s, &other_id, NOW - DAY);
    assert_eq!(answered(&s, &admission(&s, &owner, &other, NOW)), None, "31 spans leave room for one more");
}

#[test]
fn a_backdated_fresh_admission_before_the_base_window_is_refused() {
    let (mut s, owner) = server(5000);
    s.checkpoint_hlc = Some(HlcTimestamp { physical_ms: NOW, counter: 0, actor: owner.clone() });
    let old = admission(&s, &owner, &joiner(0).0, NOW - limits::BACKDATE_MS - 1);
    assert_eq!(answered(&s, &old), Some(AdmissionRefusal::Backdated));
    let edge = admission(&s, &owner, &joiner(0).0, NOW - limits::BACKDATE_MS);
    assert_eq!(answered(&s, &edge), None, "72 hours behind the base still passes");
    let (back, back_id) = joiner(1);
    admit(&mut s, &owner, &back, NOW - 10 * DAY);
    leave(&mut s, &back_id, NOW - 9 * DAY);
    let rejoin = admission(&s, &owner, &back, NOW - 5 * DAY);
    assert_eq!(answered(&s, &rejoin), None, "a rejoin is no fresh admission");
}

#[test]
fn a_fresh_admission_is_never_stamped_below_the_held_base() {
    let (mut s, owner) = server(5000);
    let ahead = crate::crdt::hlc::wall_clock_ms() + 30_000;
    s.checkpoint_hlc = Some(HlcTimestamp { physical_ms: ahead, counter: 7, actor: owner.clone() });
    let (j, _) = joiner(0);
    let ask = JoinAsk::sign_for_invite("s1", 1, &key_text(9), &j).unwrap();
    let before = s.hlc.clone();
    let probe = s
        .admission_probe(CrdtPayload::MemberAdded { peer_id: j.peer_id(), display_name: "x".into(), follow: None, ask: Some(ask) })
        .unwrap();
    assert!(probe.hlc > *s.checkpoint_hlc.as_ref().unwrap(), "the probe is stamped after the base");
    assert_eq!(s.hlc.as_ref().map(|h| h.latest().clone()), before.map(|h| h.latest().clone()), "the probe moves no clock");
}

#[test]
fn the_owner_sets_the_pace_within_its_bounds() {
    let (mut s, owner) = server(500);
    let (admin_kp, admin, _) = keys(2);
    admit(&mut s, &owner, &admin_kp, NOW - DAY);
    let op = s.create_op(CrdtPayload::RoleChanged { peer_id: admin.clone(), role: MemberRole::Admin, priority: 3 });
    let _ = s.apply_op(&op);
    let set = |by: &str, v: &str| CrdtOp {
        server_id: "s1".into(),
        hlc: HlcTimestamp { physical_ms: NOW, counter: 0, actor: by.into() },
        author: by.into(),
        payload: CrdtPayload::ServerSettingChanged { key: limits::FRESH_MEMBER_PACE_KEY.into(), value: v.into() },
        auth: None,
        dev: None,
    };
    for v in ["1", "500", "5000"] {
        assert!(s.op_allowed_by_rules(&set(&owner, v)), "{v} is in range");
    }
    for v in ["0", "5001", "-1", "lots", ""] {
        assert!(!s.op_allowed_by_rules(&set(&owner, v)), "{v:?} is out of range");
    }
    assert!(!s.op_allowed_by_rules(&set(&admin, "100")), "only the owner sets the pace");
    assert_eq!(limits::fresh_member_pace(Some("9999")), limits::DEFAULT_FRESH_MEMBER_PACE, "a value no rule allows reads as the default");
}

#[test]
fn an_admission_name_past_64_bytes_is_refused_in_the_fold() {
    let (s, owner) = server(500);
    let mut op = admission(&s, &owner, &joiner(0).0, NOW);
    let CrdtPayload::MemberAdded { display_name, .. } = &mut op.payload else { unreachable!() };
    *display_name = "a".repeat(limits::MAX_ADMISSION_NAME_BYTES);
    assert_eq!(s.admission_refusal(&op), None);
    let CrdtPayload::MemberAdded { display_name, .. } = &mut op.payload else { unreachable!() };
    *display_name = "a".repeat(limits::MAX_ADMISSION_NAME_BYTES + 1);
    assert_eq!(s.admission_refusal(&op), Some(AdmissionRefusal::Name));
}

/// The verdict a stranger's ask gets from the owner of `s`.
fn verdict_of(s: &ServerState, who: &NativeKeypair, ask: &JoinAsk) -> Verdict {
    join_verdict::verdict(s, &who.peer_id(), false, false, Some(ask), false, None, false, "owner", |_| false)
}

#[test]
fn a_paced_ask_waits_and_keeps_nothing() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let (j, j_id) = joiner(1);
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &j).unwrap();
    let v = verdict_of(&s, &j, &ask);
    assert_eq!(v, Verdict::Wait);
    assert!(!join_verdict::may_keep(&v, "s1", &j_id, false, false, Some(&ask)), "a waiting ask keeps no roster or card");
    let _switches = limits::test_switches();
    limits::set_pace_for_test(Some(100));
    assert_eq!(verdict_of(&s, &j, &ask), Verdict::Admit, "room again admits");
    limits::set_pace_for_test(None);
}

#[test]
fn invite_reset_outranks_the_pace_at_the_answerer() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let (j, _) = joiner(1);
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &j).unwrap();
    let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([10u8; 32])) });
    let _ = s.apply_op(&op);
    assert_eq!(
        verdict_of(&s, &j, &ask),
        Verdict::Refuse { reason: join_verdict::INVITE_RESET.into(), settles: true },
        "a reset link is told, never left waiting",
    );
}

/// The order a joiner over the pace is answered in: a reset link, a paused key (`Later`),
/// a ban, a withdrawal, then the pace. One asker meets the gates added from the bottom
/// up and is told the highest each time; the fold's own list, which the answerer reads
/// last, names a ban before a withdrawal before the pace too. The link gate answers first
/// even on a server that never set a key, where the fold's own list finds no stale link
/// and would meet only the pace (DESIGN M104).
#[test]
fn the_answer_order_is_reset_later_ban_withdrawn_then_the_pace() {
    let refused = |reason: &str| Verdict::Refuse { reason: reason.into(), settles: true };
    let wall = crate::crdt::hlc::wall_clock_ms();
    let (j, j_id) = joiner(1);
    {
        let (mut s, owner) = owned_state("s1", "Keyless", 1);
        let op = s.create_op(CrdtPayload::ServerSettingChanged { key: limits::FRESH_MEMBER_PACE_KEY.into(), value: "1".into() });
        s.apply_op(&op).unwrap();
        admit(&mut s, &owner, &joiner(0).0, wall - 1000);
        assert!(s.join_public_text().is_none(), "precondition: no key was ever set");
        let named = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &j).unwrap();
        let keyless = JoinAsk::sign("s1", wall as i64, &j);
        assert_eq!(verdict_of(&s, &j, &named), refused(join_verdict::INVITE_RESET), "a key the server never set");
        assert_eq!(verdict_of(&s, &j, &keyless), refused(crate::node::sync_handler::INVITE_OUTDATED), "an ask naming no key");
    }

    let (mut s, owner) = server(1);
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let at = wall as i64 - 500;
    let ask = JoinAsk::sign_for_invite("s1", at, &key_text(9), &j).unwrap();
    let listed = |s: &ServerState| {
        let payload = CrdtPayload::MemberAdded { peer_id: j.peer_id(), display_name: "j".into(), follow: None, ask: Some(ask.clone()) };
        answered(s, &s.admission_probe(payload).unwrap())
    };
    assert_eq!(verdict_of(&s, &j, &ask), Verdict::Wait, "the pace alone");
    assert_eq!(listed(&s), Some(AdmissionRefusal::Pace), "precondition: the fold's list meets the pace");
    let withdrawal = JoinWithdrawal::sign("s1", at, &key_text(9), &j).unwrap();
    let op = s.create_op(CrdtPayload::JoinWithdrawn { joiner: j_id.clone(), withdrawal: Box::new(withdrawal) });
    let _ = s.apply_op(&op);
    assert_eq!(verdict_of(&s, &j, &ask), refused(crate::node::sync_handler::JOIN_WITHDRAWN), "a withdrawal before the pace");
    assert_eq!(listed(&s), Some(AdmissionRefusal::Withdrawn), "the fold's list: a withdrawal before the pace");
    let op = s.create_op(CrdtPayload::MemberBanned { peer_id: j_id, seen: None });
    s.apply_op(&op).unwrap();
    assert_eq!(verdict_of(&s, &j, &ask), refused("banned"), "a ban before the withdrawal");
    assert_eq!(listed(&s), Some(AdmissionRefusal::Banned), "the fold's list: a ban before the withdrawal");
    let cut = s.join_secret.as_ref().unwrap().hlc().physical_ms;
    s.cut = true;
    let mut view = crate::crdt::authority::AuthorityView::judging();
    let auth = crate::identity::roster::Authority { cut_ms: Some(cut as i64), ..Default::default() };
    view.insert(owner, crate::crdt::authority::ViewEntry { key: Some("k".into()), auth: Some(auth) });
    s.authority = std::sync::Arc::new(view);
    assert!(s.join_key_waits(), "precondition: the key was set at the owner's cut");
    assert_eq!(verdict_of(&s, &j, &ask), Verdict::Later, "a paused key before the ban");
    let stale = JoinAsk::sign_for_invite("s1", at, &key_text(10), &j).unwrap();
    assert_eq!(verdict_of(&s, &j, &stale), refused(join_verdict::INVITE_RESET), "a reset link before the paused key");
}

/// HOL-SEC-235 before the pace: a key set at the owner's cut leaves a newcomer Later,
/// never Wait (DESIGN M108).
#[test]
fn a_paused_key_is_later_never_wait() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let (j, _) = joiner(1);
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &j).unwrap();
    assert_eq!(verdict_of(&s, &j, &ask), Verdict::Wait, "precondition: the pace alone holds it");
    let cut = s.join_secret.as_ref().unwrap().hlc().physical_ms;
    s.cut = true;
    let mut view = crate::crdt::authority::AuthorityView::judging();
    let auth = crate::identity::roster::Authority { cut_ms: Some(cut as i64), ..Default::default() };
    view.insert(owner, crate::crdt::authority::ViewEntry { key: Some("k".into()), auth: Some(auth) });
    s.authority = std::sync::Arc::new(view);
    assert!(s.join_key_waits(), "precondition: the key was set at the owner's cut");
    assert_eq!(verdict_of(&s, &j, &ask), Verdict::Later);
}

#[test]
fn a_withdrawn_ask_is_refused_before_the_pace() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let (j, j_id) = joiner(1);
    let at = wall as i64 - 500;
    let ask = JoinAsk::sign_for_invite("s1", at, &key_text(9), &j).unwrap();
    let withdrawal = JoinWithdrawal::sign("s1", at, &key_text(9), &j).unwrap();
    let op = s.create_op(CrdtPayload::JoinWithdrawn { joiner: j_id, withdrawal: Box::new(withdrawal) });
    let _ = s.apply_op(&op);
    assert_eq!(
        verdict_of(&s, &j, &ask),
        Verdict::Refuse { reason: crate::node::sync_handler::JOIN_WITHDRAWN.into(), settles: true },
    );
}

#[test]
fn a_014_answerer_never_waits() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    admit(&mut s, &owner, &joiner(0).0, wall - 1000);
    let (j, _) = joiner(1);
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &j).unwrap();
    let _switches = limits::test_switches();
    limits::fold_as_014(&owner, true);
    let v = verdict_of(&s, &j, &ask);
    limits::fold_as_014(&owner, false);
    assert_eq!(v, Verdict::Admit);
}

/// Past the span cap a member's answer tells the joiner and leaves the ask open; a
/// moderator's or the owner's admits (Vitalik, Dec 5).
#[test]
fn past_the_span_cap_only_staff_admit() {
    let (mut s, owner) = server(5000);
    let (churn, churn_id) = joiner(0);
    let wall = crate::crdt::hlc::wall_clock_ms();
    let mut at = wall - 40 * DAY;
    for _ in 0..limits::MAX_SPANS_PER_IDENTITY {
        admit(&mut s, &owner, &churn, at);
        leave(&mut s, &churn_id, at + 10);
        at += 1000;
    }
    let (member, member_id) = joiner(1);
    let (moder, moder_id) = joiner(2);
    admit(&mut s, &owner, &member, at);
    admit(&mut s, &owner, &moder, at + 1);
    let op = s.create_op(CrdtPayload::RoleChanged { peer_id: moder_id.clone(), role: MemberRole::Moderator, priority: MemberRole::Moderator.priority() });
    s.apply_op(&op).unwrap();
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &churn).unwrap();
    let by = |answerer: &str| join_verdict::verdict(&s, &churn_id, false, false, Some(&ask), false, None, false, answerer, |_| false);
    let refused = by(&member_id);
    assert_eq!(refused, Verdict::Refuse { reason: join_verdict::REJOIN_LIMIT.into(), settles: false }, "a member tells, the ask stays open");
    assert!(!join_verdict::may_keep(&refused, "s1", &churn_id, false, false, Some(&ask)), "a refused ask keeps nothing");
    assert_eq!(by(&moder_id), Verdict::Admit, "a moderator admits the 33rd span");
    assert_eq!(by(&owner), Verdict::Admit, "the owner admits the 33rd span");
    let _ = moder;
}

/// Past the span cap a member below staff steps aside while a moderator or the owner is
/// online, so the joiner's retry reaches them instead of a refusal; with no staff online
/// it tells the joiner and leaves the ask open (review L6).
#[test]
fn past_the_span_cap_a_member_steps_aside_for_staff_online() {
    let (mut s, owner) = server(5000);
    let (churn, churn_id) = joiner(0);
    let wall = crate::crdt::hlc::wall_clock_ms();
    let mut at = wall - 40 * DAY;
    for _ in 0..limits::MAX_SPANS_PER_IDENTITY {
        admit(&mut s, &owner, &churn, at);
        leave(&mut s, &churn_id, at + 10);
        at += 1000;
    }
    let (member, member_id) = joiner(1);
    let (other, other_id) = joiner(2);
    let (moder, moder_id) = joiner(3);
    admit(&mut s, &owner, &member, at);
    admit(&mut s, &owner, &other, at + 1);
    admit(&mut s, &owner, &moder, at + 2);
    let op = s.create_op(CrdtPayload::RoleChanged { peer_id: moder_id.clone(), role: MemberRole::Moderator, priority: MemberRole::Moderator.priority() });
    s.apply_op(&op).unwrap();
    let ask = JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), &churn).unwrap();
    let judge = |online: &[&str]| {
        join_verdict::verdict(&s, &churn_id, false, false, Some(&ask), false, None, false, &member_id, |id| online.contains(&id))
    };
    let tells = Verdict::Refuse { reason: join_verdict::REJOIN_LIMIT.into(), settles: false };
    assert_eq!(judge(&[]), tells, "nobody above us online: the joiner is told");
    assert_eq!(judge(&[other_id.as_str()]), tells, "a plain member online admits no more than we do");
    assert_eq!(judge(&[churn_id.as_str()]), tells, "the asker itself is no staff");
    assert_eq!(judge(&[moder_id.as_str()]), Verdict::StaffsCall, "a moderator online answers it");
    assert_eq!(judge(&[owner.as_str()]), Verdict::StaffsCall, "the owner online answers it");
    let call = judge(&[moder_id.as_str()]);
    assert!(join_verdict::may_keep(&call, "s1", &churn_id, false, false, Some(&ask)), "stepping aside keeps the ask for the admission to come");
    let _ = (member, other, moder);
}

// b-planned015
/// HOL-SEC-264, session A's condition 3: over the pace, the owner's own devices (a
/// sibling, or the owner's identity asking through another member) and a returning
/// member are answered as always, never left waiting; only a brand-new identity waits.
/// Each is judged as a non-member, so the owner's record, not membership, exempts it.
#[test]
fn an_owner_reentry_and_a_rejoin_are_never_charged() {
    let (mut s, owner) = server(1);
    let wall = crate::crdt::hlc::wall_clock_ms();
    let (back, back_id) = joiner(0);
    admit(&mut s, &owner, &back, wall - 2 * DAY);
    leave(&mut s, &back_id, wall - DAY);
    admit(&mut s, &owner, &joiner(1).0, wall - 1000);
    let (member_kp, member_id) = joiner(2);
    admit(&mut s, &owner, &member_kp, wall - 900);
    let (fresh, _) = joiner(3);
    let ask_of = |who: &NativeKeypair| JoinAsk::sign_for_invite("s1", wall as i64, &key_text(9), who).unwrap();
    assert_eq!(verdict_of(&s, &fresh, &ask_of(&fresh)), Verdict::Wait, "precondition: the day's room is taken");

    let owner_kp = crate::crdt::testkeys::keys(1).0;
    assert_eq!(owner_kp.peer_id(), owner, "precondition: the owner's own key");
    let owner_ask = ask_of(&owner_kp);
    let by = |answerer: &str, is_sibling: bool| {
        join_verdict::verdict(&s, &owner, is_sibling, false, Some(&owner_ask), false, None, false, answerer, |_| false)
    };
    assert_eq!(by(&owner, true), Verdict::Admit, "an owner device asking a sibling");
    assert_eq!(by(&member_id, false), Verdict::Admit, "an owner device asking a member");
    let probe = s
        .admission_probe(CrdtPayload::MemberAdded { peer_id: owner.clone(), display_name: "o".into(), follow: None, ask: Some(owner_ask) })
        .unwrap();
    assert_eq!(answered(&s, &probe), None, "the owner's own admission is never paced");

    let rejoin = ask_of(&back);
    assert_eq!(verdict_of(&s, &back, &rejoin), Verdict::Admit, "a rejoin waits for nobody's room");
    let probe = s
        .admission_probe(CrdtPayload::MemberAdded { peer_id: back_id, display_name: "b".into(), follow: None, ask: Some(rejoin) })
        .unwrap();
    assert_eq!(answered(&s, &probe), None, "a rejoin's admission is never paced");
}
