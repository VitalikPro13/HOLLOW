//! Review 5 of HOL-SEC-288 (c18351a1): probes and the fix's tests. Child of `restore_flow`.

use super::*;
use crate::crdt::authority::CpWitness;
use crate::crdt::testkeys::keys_n;
use super::super::witness::{judge, MemberSource, Seen, Stage, WitnessDesk};

const NOW: i64 = 10_000_000;
const T: i64 = 5_000_000;

/// Item 2: two puppet identities re-answer the SAME ask (no one-shot nonce) with a fresh
/// record of held ops between every tick; one fold a tick leaves one never checked, so
/// `stage` never leaves its wait, however long.
#[test]
fn review5_puppets_reanswering_with_fresh_records_hold_the_restore_forever() {
    use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, MEMBER, MEMBER_PHONE};
    let (_, log) = baseless_world();
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_after(false);
    let mut ids: Vec<String> = m.held_ops().map(|o| hex::encode(o.content_hash())).collect();
    ids.sort();
    ids.dedup();
    let n = ids.len().min(12);
    assert!(n >= 4, "precondition: held ops {n}");
    let subset = |mask: usize| -> Vec<String> { (0..n).filter(|i| mask >> i & 1 == 1).map(|i| ids[i].clone()).collect() };
    let sid = m.server_id.clone();
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let puppets: Vec<(String, crate::identity::native_identity::NativeKeypair, String)> =
        (0..2u32).map(|i| { let (kp, d, _) = keys_n(6_500 + i); (keys_n(6_400 + i).1, kp, d) }).collect();
    let mut desk = WitnessDesk::default();
    desk.recover(&sid, T);
    desk.note_members(&sid, puppets.iter().map(|p| (p.0.clone(), MemberSource::JoinAnswer)).collect());
    let devices_of = |m: &str| -> Vec<String> { puppets.iter().filter(|p| p.0 == m).map(|p| p.2.clone()).collect() };
    let asks = desk.due_asks(&sid, &[], &devices_of, &me, &our_device, NOW);
    assert_eq!(asks.len(), 2, "precondition: both puppets asked");
    let past = NOW + super::super::witness::WAIT_MAX_MS + 1;
    let mut mask = 0usize;
    let mut stuck = 0;
    let ticks = 200;
    for tick in 0..ticks {
        let at = past + tick as i64 * 2_000;
        for (to, ask) in &asks {
            let p = puppets.iter().find(|p| &p.2 == to).unwrap();
            mask += 1;
            let r = subset(mask % ((1 << n) - 1) + 1);
            let rec = crate::crdt::record::record_id(&sid, &r);
            let w = CpWitness::sign_with(&sid, &our_device, ask, String::new(), rec, 5 + tick as i64, &p.1).unwrap();
            desk.receive(to, w, None, r, None, at);
        }
        check_records(&mut desk, &m, 1, RECORD_FOLDS_PER_TICK, at);
        if matches!(desk.stage(&sid, at + 1), Some(Stage::Checking | Stage::Waiting)) {
            stuck += 1;
        }
    }
    assert!(stuck < ticks, "two puppets re-answering one ask kept the restore waiting on all {stuck} ticks ({} s past WAIT_MAX)", ticks * 2);
}

/// Item 1: H's desktop dates X (folded an hour ago); H's phone upgraded to 0.14 after T
/// and so names the newest thief checkpoint it held at its upgrade, undated (-1). The
/// charge ranks -1 oldest and drops X, though step 1 (devices far apart: the OLDER POINT
/// by generation) would count X for H.
/// Residual of HOL-SEC-288 (post-0.15): the charge orders by fold age, step 1 by
/// generation; needs T set before 0.14 and a sole honest namer. Not a regression.
#[test]
#[ignore = "HOL-SEC-288 residual, post-0.15: charge order is fold age, step 1 orders by generation"]
fn review5_an_honest_undated_sibling_naming_a_thief_point_drops_x() {
    let h = keys_n(2_000).1;
    let (hd1, hd2) = (keys_n(2_100), keys_n(2_101));
    let puppets: Vec<(String, crate::identity::native_identity::NativeKeypair, String)> =
        (0..2u32).map(|i| { let (kp, d, _) = keys_n(4_000 + i); (keys_n(3_000 + i).1, kp, d) }).collect();
    let (state, x, junk, me) = crate::crdt::settle::tests::flood_world(std::slice::from_ref(&h), &puppets.iter().map(|p| p.0.clone()).collect::<Vec<_>>(), 2);
    let sid = state.server_id.clone();
    let id = |op: &CrdtOp| hex::encode(op.content_hash());
    let thief = junk.last().unwrap().clone();
    let our_device = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.set_identity(&me);
    desk.recover(&sid, T);
    let mut members = vec![(h.clone(), MemberSource::JoinAnswer)];
    members.extend(puppets.iter().map(|p| (p.0.clone(), MemberSource::JoinAnswer)));
    desk.note_members(&sid, members);
    let devices_of = |m: &str| -> Vec<String> {
        if m == h {
            return vec![hd1.1.clone(), hd2.1.clone()];
        }
        puppets.iter().filter(|p| p.0 == m).map(|p| p.2.clone()).collect()
    };
    let asks = desk.due_asks(&sid, &[], &devices_of, &me, &our_device, NOW);
    let mut owner_of: HashMap<String, String> = HashMap::new();
    for (to, ask) in asks {
        if to == hd1.1 {
            owner_of.insert(to.clone(), h.clone());
            let w = CpWitness::sign(&sid, &our_device, &ask, id(&x), 3_600_000, &hd1.0).unwrap();
            desk.receive(&to, w, Some(x.clone()), vec![], Some(&state), NOW + 10);
        } else if to == hd2.1 {
            owner_of.insert(to.clone(), h.clone());
            let w = CpWitness::sign(&sid, &our_device, &ask, id(&thief), -1, &hd2.0).unwrap();
            desk.receive(&to, w, Some(thief.clone()), vec![], Some(&state), NOW + 20);
        } else {
            let p = puppets.iter().find(|p| p.2 == to).unwrap();
            owner_of.insert(to.clone(), p.0.clone());
            let w = CpWitness::sign(&sid, &our_device, &ask, id(&thief), 1_000, &p.1).unwrap();
            desk.receive(&to, w, Some(thief.clone()), vec![], Some(&state), NOW + 10);
        }
    }
    let seen: Vec<Seen> = desk
        .taken(&sid)
        .iter()
        .map(|t| Seen { identity: owner_of[&t.witness.by].clone(), cp: t.witness.cp.clone(), folded_age_ms: t.witness.folded_age_ms, received_ms: t.received_ms })
        .collect();
    let x_held = desk.held_content(&sid, &id(&x)).is_some();
    let facts = checked_contents(&state, &seen, &desk.held(&sid), &HashMap::new(), &|_| false, &me);
    let judged = judge(&seen, &facts, &|m| desk.listed(&sid, m));
    assert!(x_held, "the undated sibling's thief point took the charge and X was dropped (pick {:?}, thief {})", judged.pick, id(&thief));
    assert_ne!(judged.pick.as_deref(), Some(id(&thief).as_str()), "the thief line is the pick");
}

/// Item 4 (mechanics): an identity's naming answer gives way to three LATER "none"
/// answers from its other devices (a re-ask after the namer went offline): the record it
/// named stops being kept, though a "none" is meant never to move the charge.
#[test]
fn review5_three_later_nones_evict_the_identitys_naming_answer() {
    let sid = "s";
    let us = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let answer = |desk: &mut WitnessDesk, k: u32, ids: Vec<String>, at: i64| -> String {
        let (kp, dev, _) = keys_n(8_200 + k);
        let nonce = format!("v{k}");
        assert!(desk.asked(&us, &dev, sid, &nonce, 1_000, NOW));
        desk.set_ask_identity_for_test(&nonce, "h");
        let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
        let rec = if ids.is_empty() { String::new() } else { crate::crdt::record::record_id(sid, &ids) };
        let w = CpWitness::sign_with(sid, &us, &ask, String::new(), rec.clone(), if ids.is_empty() { 0 } else { 3_600_000 }, &kp).unwrap();
        desk.receive(&dev, w, None, ids, None, at);
        rec
    };
    let x = answer(&mut desk, 0, vec!["a".repeat(64)], NOW);
    assert!(desk.record_ids(sid, &x).is_some(), "precondition: the desktop's record is kept");
    for k in 1..=3 {
        answer(&mut desk, k, Vec::new(), NOW + i64::from(k));
    }
    assert!(desk.record_ids(sid, &x).is_some(), "three later nones of the same identity evicted its naming answer and dropped X");
}

/// One member asked from `desk` for `sid` at [`NOW`]: its device's answer, signed by its
/// key, names record `ids` and arrives at `at`. Returns the record id.
fn answer_record(desk: &mut WitnessDesk, sid: &str, ids: Vec<String>, at: i64) -> (String, String) {
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let member = keys_n(6_600).1;
    let (kp, dev, _) = keys_n(6_700);
    desk.recover(sid, T);
    desk.note_members(sid, vec![(member.clone(), MemberSource::JoinAnswer)]);
    let (to, ask) = desk.due_asks(sid, &[], &|_| vec![dev.clone()], &me, &our_device, NOW).into_iter().next().expect("one ask");
    let rec = crate::crdt::record::record_id(sid, &ids);
    let w = CpWitness::sign_with(sid, &our_device, &ask, String::new(), rec.clone(), 5, &kp).unwrap();
    desk.receive(&to, w, None, ids, None, at);
    assert!(desk.record_ids(sid, &rec).is_some(), "precondition: the record is kept");
    (rec, member)
}

/// One answer per ask: a device answering the same nonce again (a fresh record, or a
/// "none") is dropped, and the record it named first stays the one kept.
#[test]
fn review5_a_reanswer_to_the_same_ask_is_dropped() {
    let sid = "s";
    let us = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let (kp, dev, _) = keys_n(8_300);
    assert!(desk.asked(&us, &dev, sid, "r0", 1_000, NOW));
    let ask = crate::crdt::authority::WitnessAsk { nonce: "r0".into(), t_age_ms: 1_000 };
    let answer = |desk: &mut WitnessDesk, ids: Vec<String>, at: i64| -> String {
        let rec = if ids.is_empty() { String::new() } else { crate::crdt::record::record_id(sid, &ids) };
        let w = CpWitness::sign_with(sid, &us, &ask, String::new(), rec.clone(), 3_600_000, &kp).unwrap();
        desk.receive(&dev, w, None, ids, None, at);
        rec
    };
    let first = answer(&mut desk, vec!["a".repeat(64)], NOW);
    let fresh = answer(&mut desk, vec!["b".repeat(64)], NOW + 2_000);
    answer(&mut desk, Vec::new(), NOW + 4_000);
    let recs: Vec<&str> = desk.taken(sid).iter().map(|t| t.witness.rec.as_str()).collect();
    assert_eq!(recs, vec![first.as_str()], "a re-answer to the same ask took the first answer's place");
    assert!(desk.record_ids(sid, &fresh).is_none(), "a re-answer's record is kept");
}

/// A record that answered after the wait ([`WAIT_MAX_MS`]) never holds the restore,
/// though one that answered within it does.
#[test]
fn review5_a_record_answered_past_the_wait_never_holds_it() {
    let wait_max = super::super::witness::WAIT_MAX_MS;
    let late = NOW + wait_max + 5;
    let mut in_time = WitnessDesk::default();
    answer_record(&mut in_time, "s", vec!["a".repeat(64)], NOW + 10);
    assert_eq!(in_time.stage("s", late + 1), Some(Stage::Checking), "control: a record answered within the wait holds it");
    let mut desk = WitnessDesk::default();
    answer_record(&mut desk, "s", vec!["a".repeat(64)], late);
    assert_eq!(desk.stage("s", late + 1), Some(Stage::NobodyReachable), "a record answered past the wait held the restore");
}

/// A record that answered within the wait and was never checked holds the restore only
/// until [`RECORD_WAIT_MAX_MS`]; past it the restore goes on and that witness still counts
/// for NOTHING (no identity counted, no point), until a check of it runs.
#[test]
fn review5_an_unchecked_record_past_the_bound_counts_for_nothing() {
    use super::super::witness::RECORD_WAIT_MAX_MS;
    use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, MEMBER, MEMBER_PHONE};
    let (_, log) = baseless_world();
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_after(false);
    let any = |_: &str| true;
    let scope = m.record_scope(&any).expect("a scope");
    let mut ids: Vec<String> = m.held_ops().filter(|o| scope(o)).map(|o| hex::encode(o.content_hash())).collect();
    drop(scope);
    ids.sort();
    ids.dedup();
    let sid = m.server_id.clone();
    let mut desk = WitnessDesk::default();
    let (rec, member) = answer_record(&mut desk, &sid, ids[..2].to_vec(), NOW + 10);
    assert_eq!(desk.stage(&sid, NOW + RECORD_WAIT_MAX_MS - 1), Some(Stage::Checking), "the bound came early");
    let past = NOW + RECORD_WAIT_MAX_MS;
    let verdicts = check_records(&mut desk, &m, 1, 0, past);
    assert!(!verdicts.contains_key(&rec), "precondition: no fold left, the record stays unchecked");
    assert_eq!(desk.stage(&sid, past), Some(Stage::NobodyReachable), "a never-checked record held the restore past its bound");
    let me = keys_n(1_001).1;
    let place = |_: &str| Some(member.clone());
    let seen = seen_of(&desk, &sid, &verdicts, &place, &me);
    assert!(seen.is_empty(), "a never-checked record counted past the bound: {:?}", seen.iter().map(|s| (&s.identity, &s.cp)).collect::<Vec<_>>());
    let judged = judge(&seen, &HashMap::new(), &|_| false);
    assert!(judged.counted.is_empty() && judged.points.is_empty() && judged.pick.is_none(), "an unchecked record named a line");
    let verdicts = check_records(&mut desk, &m, 1, RECORD_FOLDS_PER_TICK, past);
    let seen = seen_of(&desk, &sid, &verdicts, &place, &me);
    assert_eq!(seen.iter().map(|s| s.cp.as_str()).collect::<Vec<_>>(), vec![rec.as_str()], "control: once checked, the record names its point");
}

/// A "none" never takes the place of an identity's naming answer: at its three answers a
/// naming newcomer takes the oldest "none"'s place, and with only naming answers kept a
/// later "none" is refused.
#[test]
fn review5_a_none_never_takes_a_naming_answers_place() {
    let sid = "s";
    let us = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let answer = |desk: &mut WitnessDesk, k: u32, ids: Vec<String>, at: i64| -> String {
        let (kp, dev, _) = keys_n(8_400 + k);
        let nonce = format!("w{k}");
        assert!(desk.asked(&us, &dev, sid, &nonce, 1_000, NOW));
        desk.set_ask_identity_for_test(&nonce, "h");
        let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
        let rec = if ids.is_empty() { String::new() } else { crate::crdt::record::record_id(sid, &ids) };
        let w = CpWitness::sign_with(sid, &us, &ask, String::new(), rec, if ids.is_empty() { 0 } else { 3_600_000 }, &kp).unwrap();
        desk.receive(&dev, w, None, ids, None, at);
        dev
    };
    let x = answer(&mut desk, 0, vec!["a".repeat(64)], NOW);
    let none1 = answer(&mut desk, 1, Vec::new(), NOW + 1);
    let none2 = answer(&mut desk, 2, Vec::new(), NOW + 2);
    let y = answer(&mut desk, 3, vec!["b".repeat(64)], NOW + 3);
    let by = |desk: &WitnessDesk| desk.taken(sid).iter().map(|t| t.witness.by.clone()).collect::<Vec<_>>();
    assert!(by(&desk).contains(&x) && by(&desk).contains(&y) && by(&desk).contains(&none2), "a naming answer gave way to a newer one: {:?}", by(&desk));
    assert!(!by(&desk).contains(&none1), "the oldest none stayed past a naming newcomer");
    let z = answer(&mut desk, 4, vec!["c".repeat(64)], NOW + 4);
    assert!(!by(&desk).contains(&none2) && by(&desk).contains(&x) && by(&desk).contains(&z), "with a none kept, a naming answer gave way: {:?}", by(&desk));
    let late_none = answer(&mut desk, 5, Vec::new(), NOW + 5);
    assert!(!by(&desk).contains(&late_none), "a none took a naming answer's place");
    assert_eq!(by(&desk).len(), 3);
}
