//! HOL-SEC-265 and -266: membership records stay bounded per identity and every sanction
//! names a peer id, judged in the rules (layer 1) and again where events are recorded
//! without them (layer 2).

use super::*;
use crate::crdt::limits::MAX_ADMITTERS_PER_SPAN;
use crate::crdt::operations::{JoinAsk, JoinSecret, JoinWithdrawal};
use crate::crdt::testkeys::{keys, keys_n, owned_state};

fn owner() -> (ServerState, String) {
    owned_state("s1", "Bounds", 1)
}

/// `payload` authored by `author` at `ms`.
fn op_at(author: &str, ms: u64, payload: CrdtPayload) -> CrdtOp {
    CrdtOp {
        server_id: "s1".into(),
        hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: author.into() },
        author: author.into(),
        payload,
        auth: None,
        dev: None,
    }
}

/// A clock past everything `s` holds.
fn next(s: &ServerState) -> u64 {
    s.hlc.as_ref().unwrap().latest().physical_ms + 1
}

fn admit_payload(tag: u32, ask_at: i64) -> CrdtPayload {
    let (kp, id, _) = keys_n(tag);
    CrdtPayload::MemberAdded { peer_id: id, display_name: "m".into(), follow: None, ask: Some(JoinAsk::sign("s1", ask_at, &kp)) }
}

/// Member `tag`, admitted by `by` at `ms` on an ask made at 1.
fn admit(s: &mut ServerState, by: &str, tag: u32, ms: u64) -> String {
    let op = op_at(by, ms, admit_payload(tag, 1));
    s.apply_op(&op).unwrap();
    let id = keys_n(tag).1;
    assert!(s.is_member(&id));
    id
}

fn leave(s: &mut ServerState, who: &str, ms: u64) {
    s.apply_op(&op_at(who, ms, CrdtPayload::MemberRemoved { peer_id: who.into(), seen: None })).unwrap();
}

fn events(s: &ServerState, who: &str) -> usize {
    s.events_of(who).len()
}

fn kick(id: &str) -> CrdtPayload {
    CrdtPayload::MemberRemoved { peer_id: id.into(), seen: None }
}

fn ban(id: &str) -> CrdtPayload {
    CrdtPayload::MemberBanned { peer_id: id.into(), seen: None }
}

fn mute(id: &str) -> CrdtPayload {
    CrdtPayload::MemberMuted { peer_id: id.into(), expires_at: u64::MAX }
}

fn unmute(id: &str) -> CrdtPayload {
    CrdtPayload::MemberUnmuted { peer_id: id.into() }
}

// ---- HOL-SEC-265 ----

#[test]
fn a_repeat_admission_by_the_same_author_adds_no_event() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let m = admit(&mut s, &owner, 2, t);
    let before = events(&s, &m);
    let again = op_at(&owner, t + 5, admit_payload(2, 1));
    assert!(!s.op_allowed_by_rules(&again), "layer 1: one author notes a span once");
    s.apply_op(&again).unwrap();
    assert_eq!(events(&s, &m), before, "layer 2: no event recorded");
    let same = op_at(&owner, t, admit_payload(2, 1));
    assert!(s.op_allowed_by_rules(&same), "the very op again is a repeat, never refused");
    let rejoin = op_at(&owner, t + 6, admit_payload(2, i64::try_from(t).unwrap() + 3));
    assert!(s.op_allowed_by_rules(&rejoin), "on a newer ask: a rejoin it admitted without seeing the leave");
}

#[test]
fn admitters_per_span_are_capped() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let staff: Vec<String> = (0..MAX_ADMITTERS_PER_SPAN as u32).map(|i| admit(&mut s, &owner, 100 + i, t + u64::from(i))).collect();
    let t = t + 100;
    let m = admit(&mut s, &owner, 2, t);
    for (i, by) in staff.iter().take(MAX_ADMITTERS_PER_SPAN - 1).enumerate() {
        let op = op_at(by, t + 1 + i as u64, admit_payload(2, 1));
        assert!(s.op_allowed_by_rules(&op), "admitter {i} fits");
        s.apply_op(&op).unwrap();
    }
    assert_eq!(s.member_record[&m].last().unwrap().admitted.len(), MAX_ADMITTERS_PER_SPAN);
    let over = op_at(&staff[MAX_ADMITTERS_PER_SPAN - 1], t + 50, admit_payload(2, 1));
    assert!(!s.op_allowed_by_rules(&over), "layer 1: the 17th admitter");
    s.apply_op(&over).unwrap();
    assert_eq!(s.member_record[&m].last().unwrap().admitted.len(), MAX_ADMITTERS_PER_SPAN, "layer 2");
}

#[test]
fn an_admission_inside_a_closed_span_is_refused() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let x = admit(&mut s, &owner, 3, t);
    let m = admit(&mut s, &owner, 2, t + 10);
    leave(&mut s, &m, t + 20);
    let before = events(&s, &m);
    let inside = op_at(&x, t + 15, admit_payload(2, 1));
    assert!(!s.op_allowed_by_rules(&inside), "layer 1");
    s.apply_op(&inside).unwrap();
    assert_eq!(events(&s, &m), before, "layer 2");
}

#[test]
fn a_backdated_leave_into_a_closed_span_is_refused() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let m = admit(&mut s, &owner, 2, t);
    leave(&mut s, &m, t + 10);
    let rejoin = op_at(&owner, t + 20, admit_payload(2, i64::try_from(t).unwrap() + 15));
    s.apply_op(&rejoin).unwrap();
    assert!(s.is_member(&m));
    let before = events(&s, &m);
    for op in [op_at(&m, t + 5, kick(&m)), op_at(&owner, t + 5, kick(&m))] {
        assert!(!s.op_allowed_by_rules(&op), "layer 1: a second closer of the closed span");
        s.apply_op(&op).unwrap();
        assert_eq!(events(&s, &m), before, "layer 2");
    }
    assert!(s.op_allowed_by_rules(&op_at(&owner, t + 30, kick(&m))), "a kick of the open span");
}

#[test]
fn a_ban_of_a_departed_member_is_decided_by_its_register() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let m = admit(&mut s, &owner, 2, t);
    leave(&mut s, &m, t + 10);
    let before = events(&s, &m);
    let b = op_at(&owner, t + 20, ban(&m));
    assert!(s.op_allowed_by_rules(&b), "a ban of a departed member passes");
    s.apply_op(&b).unwrap();
    assert!(s.is_banned(&m));
    assert_eq!(events(&s, &m), before, "it writes no removal event");
    let judge = super::super::dominance::Judge { state: &s, covers: None, floor: None, parent_retired: &[], floors: None };
    assert!(judge.dominates(&b, false), "its register decides it, so no replay rides the log");
    let k = admit(&mut s, &owner, 3, t + 30);
    let kb = op_at(&owner, t + 40, ban(&k));
    s.banned_members.insert(k.clone(), AdminLwwReg::new(true, kb.hlc.clone(), MemberRole::Owner.priority()));
    let judge = super::super::dominance::Judge { state: &s, covers: None, floor: None, parent_retired: &[], floors: None };
    assert!(!judge.dominates(&kb, false), "a ban of a member in its span is decided only once its removal is held");
}

#[test]
fn membership_events_per_identity_stay_bounded_under_churn() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let x = admit(&mut s, &owner, 3, t);
    let m = admit(&mut s, &owner, 2, t + 10);
    leave(&mut s, &m, t + 20);
    let before = events(&s, &m);
    for i in 0..500u64 {
        for op in [
            op_at(&x, t + 11 + i % 8, admit_payload(2, 1)),
            op_at(&m, t + 12 + i % 7, kick(&m)),
            op_at(&owner, t + 13 + i % 6, kick(&m)),
            op_at(&owner, t + 5 + i % 4, kick(&m)),
        ] {
            if s.op_allowed_by_rules(&op) {
                s.apply_op(&op).unwrap();
            }
            s.apply_op(&op).unwrap();
        }
    }
    assert_eq!(events(&s, &m), before, "a closed span takes nothing more");
}

// ---- HOL-SEC-266 ----

#[test]
fn sanction_targets_pass_the_peer_id_shape() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let shaped = admit(&mut s, &owner, 2, t);
    for bad in ["bob".to_string(), "0".repeat(50), "a".repeat(65), format!("{}!", &shaped[..45])] {
        // A record and registers the rules alone would never write, so only the shape refuses.
        let add = op_at(&owner, t + 1, CrdtPayload::MemberAdded { peer_id: bad.clone(), display_name: "m".into(), follow: None, ask: None });
        s.apply_op(&add).unwrap();
        s.apply_op(&op_at(&owner, t + 2, mute(&bad))).unwrap();
        let hlc = HlcTimestamp { physical_ms: t + 2, counter: 0, actor: owner.clone() };
        s.banned_members.insert(bad.clone(), AdminLwwReg::new(true, hlc, MemberRole::Owner.priority()));
        let at = next(&s);
        for payload in [kick(&bad), ban(&bad), mute(&bad), unmute(&bad), CrdtPayload::MemberUnbanned { peer_id: bad.clone() }] {
            assert!(!s.op_allowed_by_rules(&op_at(&owner, at, payload.clone())), "{bad:.12}: {payload:?}");
        }
    }
    let at = next(&s);
    for payload in [kick(&shaped), mute(&shaped), ban(&keys(40).1)] {
        assert!(s.op_allowed_by_rules(&op_at(&owner, at, payload.clone())), "{payload:?}");
    }
}

#[test]
fn a_kick_or_mute_names_a_recorded_peer_id() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let stranger = keys(40).1;
    let gone = admit(&mut s, &owner, 2, t);
    leave(&mut s, &gone, t + 10);
    let at = next(&s);
    assert!(!s.op_allowed_by_rules(&op_at(&owner, at, kick(&stranger))), "no record to kick");
    assert!(!s.op_allowed_by_rules(&op_at(&owner, at, mute(&stranger))), "no record to mute");
    assert!(s.op_allowed_by_rules(&op_at(&owner, at, ban(&stranger))), "a pre-ban needs none");
    assert!(s.op_allowed_by_rules(&op_at(&owner, at, mute(&gone))), "a departed member keeps its record");
    assert!(s.op_allowed_by_rules(&op_at(&owner, at, ban(&gone))));
}

#[test]
fn an_unmute_names_a_mute() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let m = admit(&mut s, &owner, 2, t);
    assert!(!s.op_allowed_by_rules(&op_at(&owner, next(&s), unmute(&m))), "no mute to lift");
    s.apply_op(&op_at(&owner, next(&s), mute(&m))).unwrap();
    let lift = op_at(&owner, next(&s) + 1, unmute(&m));
    assert!(s.op_allowed_by_rules(&lift));
    s.apply_op(&lift).unwrap();
    assert!(!s.op_allowed_by_rules(&op_at(&owner, next(&s) + 2, unmute(&m))), "lifted already");
    // A register no rule would write (a legacy state's) names no record to lift.
    let stranger = keys(40).1;
    let hlc = HlcTimestamp { physical_ms: next(&s), counter: 0, actor: owner.clone() };
    s.muted_members.insert(stranger.clone(), AdminLwwReg::new(u64::MAX, hlc, MemberRole::Owner.priority()));
    assert!(!s.op_allowed_by_rules(&op_at(&owner, next(&s) + 3, unmute(&stranger))), "an unmute of an identity with no record");
}

#[test]
fn a_mute_survives_a_leave_and_rejoin() {
    let (mut s, owner) = owner();
    let t = next(&s);
    let m = admit(&mut s, &owner, 2, t);
    s.apply_op(&op_at(&owner, t + 1, mute(&m))).unwrap();
    leave(&mut s, &m, t + 10);
    s.apply_op(&op_at(&owner, t + 20, admit_payload(2, i64::try_from(t).unwrap() + 15))).unwrap();
    assert!(s.is_member(&m));
    assert!(s.is_muted(&m, t + 30), "leaving drops no mute");
}

#[test]
fn a_withdrawal_of_a_recordless_joiner_still_folds_after_266() {
    let (mut s, _) = owner();
    let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([9u8; 32])) });
    s.apply_op(&op).unwrap();
    let key = crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&[9u8; 32]));
    let (j, j_id, _) = keys_n(77);
    let at = crate::crdt::hlc::wall_clock_ms() as i64 - 500;
    let withdrawal = JoinWithdrawal::sign("s1", at, &key, &j).unwrap();
    let w = s.create_op(CrdtPayload::JoinWithdrawn { joiner: j_id.clone(), withdrawal: Box::new(withdrawal) });
    assert!(s.op_allowed_by_rules(&w), "a joiner with no record still has its withdrawal recorded");
    let k = s.create_op(kick(&j_id));
    assert!(!s.op_allowed_by_rules(&k), "while a kick of the same never-member is refused");
}
