//! Review 4 of HOL-SEC-288 (ff8cdda2): failing probes. Child of `restore_flow`.

use super::*;
use crate::crdt::authority::CpWitness;
use crate::crdt::testkeys::keys_n;
use super::super::witness::{judge, MemberSource, Seen, WitnessDesk};

const NOW: i64 = 10_000_000;
const T: i64 = 5_000_000;

/// What H's phone answers in [`sibling_world`], 10 ms after its desktop named X.
#[derive(Clone, Copy, PartialEq)]
enum Phone {
    Silent,
    None,
    /// The first thief checkpoint, folded 1 s before the answer (T set late).
    FirstThief,
}

/// One honest member H (not a contact) has two devices. Its desktop folded X before T
/// and names it; its phone (linked after T, or offline then) answers as `phone` says,
/// 10 ms later. Two puppets name the newest thief checkpoint chained on X.
/// Returns the judgment and whether X is held.
fn sibling_world(phone: Phone) -> (Option<String>, String, bool) {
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
    assert_eq!(asks.len(), 4, "precondition: every device asked");
    let mut owner_of: HashMap<String, String> = HashMap::new();
    let mut later = None;
    for (to, ask) in asks {
        if to == hd1.1 {
            owner_of.insert(to.clone(), h.clone());
            let w = CpWitness::sign(&sid, &our_device, &ask, id(&x), 3_600_000, &hd1.0).unwrap();
            desk.receive(&to, w, Some(x.clone()), vec![], Some(&state), NOW + 10);
        } else if to == hd2.1 {
            owner_of.insert(to.clone(), h.clone());
            later = Some(ask);
        } else {
            let p = puppets.iter().find(|p| p.2 == to).unwrap();
            owner_of.insert(to.clone(), p.0.clone());
            let w = CpWitness::sign(&sid, &our_device, &ask, id(&thief), 1_000, &p.1).unwrap();
            desk.receive(&to, w, Some(thief.clone()), vec![], Some(&state), NOW + 10);
        }
    }
    match phone {
        Phone::Silent => {}
        Phone::None => {
            let w = CpWitness::sign(&sid, &our_device, &later.unwrap(), String::new(), 0, &hd2.0).unwrap();
            desk.receive(&hd2.1, w, None, vec![], Some(&state), NOW + 20);
        }
        Phone::FirstThief => {
            let w = CpWitness::sign(&sid, &our_device, &later.unwrap(), id(&junk[0]), 1_000, &hd2.0).unwrap();
            desk.receive(&hd2.1, w, Some(junk[0].clone()), vec![], Some(&state), NOW + 20);
        }
    }
    let seen: Vec<Seen> = desk
        .taken(&sid)
        .iter()
        .map(|t| Seen { identity: owner_of[&t.witness.by].clone(), cp: t.witness.cp.clone(), folded_age_ms: t.witness.folded_age_ms, received_ms: t.received_ms })
        .collect();
    let facts = checked_contents(&state, &seen, &desk.held(&sid), &HashMap::new(), &|_| false, &me);
    let judged = judge(&seen, &facts, &|m| desk.listed(&sid, m));
    (judged.pick, id(&thief), desk.held_content(&sid, &id(&x)).is_some())
}

#[test]
fn review4_a_sibling_devices_none_never_drops_the_honest_point() {
    let (pick, thief, x_held) = sibling_world(Phone::Silent);
    assert!(x_held && pick.as_deref() != Some(thief.as_str()), "control: with only the desktop's answer X blocks the puppet line (pick {pick:?})");
    let (pick, thief, x_held) = sibling_world(Phone::None);
    assert_ne!(pick.as_deref(), Some(thief.as_str()), "the honest member's phone answering none 10 ms after its desktop named X made the newest thief checkpoint the pick (X held: {x_held})");
    assert!(x_held, "X dropped (pick {pick:?})");
}

/// Step 1 (devices disagree far apart in age: the oldest counts) survives the one charge
/// per identity: H's phone, asked with T set late, names the first thief checkpoint it
/// folded 1 s ago after the desktop named X; the charge stays on X and X still blocks the
/// puppet line.
#[test]
fn review4_a_sibling_naming_a_newer_point_never_moves_the_charge_off_the_oldest() {
    let (pick, thief, x_held) = sibling_world(Phone::FirstThief);
    assert!(x_held, "the phone's newer answer released X (pick {pick:?})");
    assert_ne!(pick.as_deref(), Some(thief.as_str()), "a disagreeing sibling handed the puppet line the pick");
}

/// Puppets named by exactly as many sources as honest members, their ids ground to sort
/// before every honest id: ties rank by the list's salted hash, so grinding buys nothing
/// and an honest member is asked.
#[test]
fn review4_ground_puppet_ids_never_take_every_ask_slot() {
    let sid = "s";
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let mut pool: Vec<String> = (0..400u32).map(|i| keys_n(3_000 + i).1).collect();
    pool.sort();
    let puppets: Vec<String> = pool[..super::super::union_list::MAX_ASKED].to_vec();
    let honest: Vec<String> = pool[pool.len() - 3..].to_vec();
    let mut u = super::super::union_list::UnionList::default();
    u.state_named(sid, honest.iter().chain(puppets.iter()).cloned(), &|_| false);
    u.set_salt_for_test(sid, [7; 16]);
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    desk.note_members(sid, u.sources(sid, &|_| false, &me));
    let devices_of = |m: &str| vec![m.to_string()];
    let asked: Vec<String> = desk.due_asks(sid, &[], &devices_of, &me, &our_device, NOW).into_iter().map(|(d, _)| d).collect();
    assert!(honest.iter().any(|h| asked.contains(h)), "ground ids took every ask slot: {} asks, all to puppets", asked.len());
}

/// RESIDUAL (HOL-SEC-288, documented): 64 ONLINE puppets the stolen device admitted are
/// listed by every honest member's join answer (they accepted the admissions) and by the
/// stolen device's own answer, so each has one more source than an honest member who is
/// not a contact or friend-named: the 64 asks all go to puppets. A contact or friend
/// naming an honest member ranks it first (`a_thief_answering_the_join_cannot_hide_honest_members`).
#[test]
fn review4_residual_puppets_named_by_more_sources_take_every_ask_slot() {
    let sid = "s";
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let honest: Vec<String> = (0..3).map(|i| keys_n(2_000 + i).1).collect();
    let puppets: Vec<String> = (0..super::super::union_list::MAX_ASKED as u32).map(|i| keys_n(3_000 + i).1).collect();
    let mut u = super::super::union_list::UnionList::default();
    for _ in &honest {
        u.state_named(sid, honest.iter().chain(puppets.iter()).cloned(), &|_| false);
    }
    u.state_named(sid, puppets.iter().cloned(), &|_| false);
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    desk.note_members(sid, u.sources(sid, &|_| false, &me));
    let devices_of = |m: &str| vec![m.to_string()];
    let mut asked = Vec::new();
    for round in 0..4 {
        asked.extend(desk.due_asks(sid, &honest, &devices_of, &me, &our_device, NOW + round * 11 * 60_000).into_iter().map(|(d, _)| d));
    }
    assert!(!honest.iter().any(|h| asked.contains(h)), "the residual changed (an honest member is now asked): update HOL-SEC-288's residual section");
    // A friend naming one honest member is enough to reach it.
    u.friend_named(sid, "friend", &[honest[0].clone()]);
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    desk.note_members(sid, u.sources(sid, &|_| false, &me));
    let asked: Vec<String> = desk.due_asks(sid, &[], &devices_of, &me, &our_device, NOW).into_iter().map(|(d, _)| d).collect();
    assert!(asked.contains(&honest[0]), "a friend-named honest member was not asked");
}

/// A record check folds our whole replica whatever the record's length, so a tick runs
/// at most [`RECORD_FOLDS_PER_TICK`] of them: 64 one-op records cost about what one
/// record of every op in scope costs, the rest wait (and the restore waits with them).
#[test]
fn review4_one_tick_of_record_checks_stays_near_one_fold() {
    use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, MEMBER, MEMBER_PHONE};
    let n: usize = std::env::var("REVIEW4_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(600);
    let (mut owner, mut log) = baseless_world();
    for i in 0..n {
        let add = crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: format!("c{i}"), name: format!("c{i}"), category: None, channel_type: "text".into() };
        log.extend(owner.author_checked(add));
    }
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_after(false);
    let any = |_: &str| true;
    let scope = m.record_scope(&any).expect("a scope");
    let mut ids: Vec<String> = m.held_ops().filter(|o| scope(o)).map(|o| hex::encode(o.content_hash())).collect();
    drop(scope);
    ids.sort();
    ids.dedup();
    assert!(ids.len() >= 64, "precondition: ops in scope ({})", ids.len());
    let sid = m.server_id.clone();
    let us = keys_n(900).1;
    let feed = |desk: &mut WitnessDesk, recs: &[Vec<String>]| {
        for (k, r) in recs.iter().enumerate() {
            let (kp, dev, _) = keys_n(5_000 + k as u32);
            let nonce = format!("r{k}");
            assert!(desk.asked(&us, &dev, &sid, &nonce, 1_000, 2_000));
            let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
            let w = CpWitness::sign_with(&sid, &us, &ask, String::new(), crate::crdt::record::record_id(&sid, r), 5, &kp).unwrap();
            desk.receive(&dev, w, None, r.clone(), None, 2_000 + k as i64);
        }
    };
    // One record of every op in scope: what the budget is sized for.
    let mut one = WitnessDesk::default();
    one.recover(&sid, 1_000);
    let full = ids.len().min(crate::crdt::record::RECORD_OPS_MAX);
    feed(&mut one, &[ids[..full].to_vec()]);
    let t0 = std::time::Instant::now();
    let v1 = check_records(&mut one, &m, 1, RECORD_FOLDS_PER_TICK, 100);
    let one_ms = t0.elapsed().as_millis().max(1);
    // 64 puppet records of one owner op each.
    let mut many = WitnessDesk::default();
    many.recover(&sid, 1_000);
    feed(&mut many, &(0..64).map(|k| vec![ids[k].clone()]).collect::<Vec<_>>());
    let t1 = std::time::Instant::now();
    let v64 = check_records(&mut many, &m, 1, RECORD_FOLDS_PER_TICK, 100);
    let many_ms = t1.elapsed().as_millis();
    hollow_log!("[REVIEW4] ops in replica {} one {}-op record: {one_ms} ms ({} checked); 64 one-op records in one tick: {many_ms} ms ({} checked)", m.held_ops().count(), full, v1.len(), v64.len());
    assert_eq!(v1.len(), 1, "precondition: the full record was checked");
    assert_eq!(v64.len(), RECORD_FOLDS_PER_TICK, "a tick folded more records than it may");
    assert!(many_ms <= 3 * one_ms, "one tick of record checks cost {many_ms} ms, {}x the {one_ms} ms of the single record the 4,096-op budget is sized for ({} records checked)", many_ms / one_ms, v64.len());
}

/// The tick on which an honest record of 5 held ids, answering after puppet records
/// `puppet(p, held ids)` (62 at most, empty ends them), is first checked.
fn honest_record_first_tick(puppet: &dyn Fn(u32, &[String]) -> Vec<String>) -> u32 {
    use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, MEMBER, MEMBER_PHONE};
    let (mut owner, mut log) = baseless_world();
    for i in 0..12 {
        let add = crate::crdt::operations::CrdtPayload::ChannelAdded { channel_id: format!("c{i}"), name: format!("c{i}"), category: None, channel_type: "text".into() };
        log.extend(owner.author_checked(add));
    }
    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_after(false);
    let any = |_: &str| true;
    let scope = m.record_scope(&any).expect("a scope");
    let mut ids: Vec<String> = m.held_ops().filter(|o| scope(o)).map(|o| hex::encode(o.content_hash())).collect();
    drop(scope);
    ids.sort();
    ids.dedup();
    assert!(ids.len() >= 15, "precondition: ops in scope ({})", ids.len());
    let sid = m.server_id.clone();
    let us = keys_n(900).1;
    let mut desk = WitnessDesk::default();
    desk.recover(&sid, 1_000);
    let send = |desk: &mut WitnessDesk, k: u32, r: Vec<String>, at: i64| {
        let (kp, dev, _) = keys_n(6_000 + k);
        let nonce = format!("q{k}");
        assert!(desk.asked(&us, &dev, &sid, &nonce, 1_000, 2_000));
        let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
        let rec = crate::crdt::record::record_id(&sid, &r);
        let w = CpWitness::sign_with(&sid, &us, &ask, String::new(), rec.clone(), 5, &kp).unwrap();
        desk.receive(&dev, w, None, r, None, at);
        rec
    };
    for p in 0..62u32 {
        let r = puppet(p, &ids[5..]);
        if r.is_empty() {
            break;
        }
        send(&mut desk, p, r, 2_000 + i64::from(p));
    }
    let honest = send(&mut desk, 100, ids[..5].to_vec(), 2_100);
    assert!(desk.record_ids(&sid, &honest).is_some(), "precondition: the honest record is kept");
    let mut ticks = 0;
    while desk.record_check(&sid, &honest).is_none() && ticks < 100 {
        ticks += 1;
        check_records(&mut desk, &m, 1, RECORD_FOLDS_PER_TICK, 100 + i64::from(ticks));
    }
    ticks
}

/// An honest member's record never waits behind puppet records that answered first: a
/// record listing ids we do not hold (4,096, or one) costs only its lookups, and records
/// never checked go fewest ids first, so puppets listing more held ids than the honest
/// record wait behind it.
#[test]
fn review4_puppet_records_never_hold_an_honest_record_unchecked_past_a_tick() {
    let unheld = |n: u64| move |p: u32, _: &[String]| -> Vec<String> { (0..n).map(|i| format!("{:064x}", (u64::from(p) << 32) | (i + 1))).collect() };
    let full = honest_record_first_tick(&unheld(crate::crdt::record::RECORD_OPS_MAX as u64));
    assert!(full <= 1, "behind 62 records of 4,096 ids we do not hold, the honest record waited {full} ticks");
    let one = honest_record_first_tick(&unheld(1));
    assert!(one <= 1, "behind 62 records of one id we do not hold, the honest record waited {one} ticks");
    // Ten records of 9 held ids each (each leaves out another one of 10).
    let held = |p: u32, rest: &[String]| -> Vec<String> {
        if p >= 10 {
            return Vec::new();
        }
        rest[..10].iter().enumerate().filter(|(i, _)| *i != p as usize).map(|(_, id)| id.clone()).collect()
    };
    let behind = honest_record_first_tick(&held);
    assert!(behind <= 1, "behind ten larger records of held ids, the honest record waited {behind} ticks");
}

/// The taken book holds 256 witness DEVICES a server and refuses a new one when full.
/// Puppets that keep themselves uncounted (naming a content we do not hold) are asked
/// again every 10 minutes, three devices each, and bring fresh devices each round: after
/// two rounds the book is full of puppet devices and an honest member who comes online
/// later (the design's "a later honest witness re-runs the judgment") is never taken.
#[test]
fn review4_puppet_devices_never_fill_the_book_against_a_late_honest_member() {
    let sid = "s";
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let honest = keys_n(2_000).1;
    let honest_dev = keys_n(2_100);
    let puppets: Vec<String> = (0..61u32).map(|i| keys_n(3_000 + i).1).collect();
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let mut members: Vec<(String, MemberSource)> = puppets.iter().map(|p| (p.clone(), MemberSource::JoinAnswer)).collect();
    members.push((honest.clone(), MemberSource::JoinAnswer));
    desk.note_members(sid, members);
    let dev_key = |p: usize, round: usize, k: usize| keys_n(10_000 + (p * 10 + round) as u32 * 3 + k as u32);
    for round in 0..3usize {
        let now = NOW + round as i64 * (super::super::witness::ANSWER_EVERY_MS + 1);
        let late = round == 2;
        let devices_of = |m: &str| -> Vec<String> {
            if m == honest {
                return if late { vec![honest_dev.1.clone()] } else { Vec::new() };
            }
            let p = puppets.iter().position(|x| x == m).unwrap();
            (0..3).map(|k| dev_key(p, round, k).1).collect()
        };
        for (to, ask) in desk.due_asks(sid, &[], &devices_of, &me, &our_device, now) {
            let w = if to == honest_dev.1 {
                CpWitness::sign(sid, &our_device, &ask, String::new(), 0, &honest_dev.0).unwrap()
            } else {
                let p = (0..puppets.len()).find(|p| (0..3).any(|k| dev_key(*p, round, k).1 == to)).unwrap();
                let k = (0..3).find(|k| dev_key(p, round, *k).1 == to).unwrap();
                CpWitness::sign(sid, &our_device, &ask, format!("{:064x}", p + 1), 0, &dev_key(p, round, k).0).unwrap()
            };
            desk.receive(&to, w, None, vec![], None, now + 10);
        }
    }
    let n = desk.taken(sid).len();
    assert!(desk.taken(sid).iter().any(|t| t.witness.by == honest_dev.1), "the late honest member's answer was refused: the book holds {n} puppet devices");
}

/// Fail closed: while a record a taken answer names was never checked, the restore stays
/// in its wait, past [`super::super::witness::WAIT_MAX_MS`] too; its first check lets the
/// stage move on.
#[test]
fn review4_a_never_checked_record_keeps_the_restore_waiting() {
    use super::super::witness::Stage;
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
    let me = keys_n(1_001).1;
    let our_device = keys_n(1_500).1;
    let member = keys_n(6_400).1;
    let (kp, dev, _) = keys_n(6_500);
    let mut desk = WitnessDesk::default();
    desk.recover(&sid, T);
    desk.note_members(&sid, vec![(member, MemberSource::JoinAnswer)]);
    let devices_of = |_: &str| vec![dev.clone()];
    let (to, ask) = desk.due_asks(&sid, &[], &devices_of, &me, &our_device, NOW).into_iter().next().expect("one ask");
    let r = ids[..2].to_vec();
    let w = CpWitness::sign_with(&sid, &our_device, &ask, String::new(), crate::crdt::record::record_id(&sid, &r), 5, &kp).unwrap();
    desk.receive(&to, w, None, r, None, NOW + 10);
    let past = NOW + super::super::witness::WAIT_MAX_MS + 1;
    assert_eq!(desk.stage(&sid, past), Some(Stage::Checking), "the wait ended with a record never checked");
    check_records(&mut desk, &m, 1, RECORD_FOLDS_PER_TICK, past);
    assert_eq!(desk.stage(&sid, past), Some(Stage::NobodyReachable), "control: once checked the wait ends at its bound");
}

/// Each asked identity keeps its 3 newest answers: a fourth device's answer takes the
/// place of that identity's oldest, never refused, and never another identity's.
#[test]
fn review4_an_identity_keeps_its_three_newest_answers() {
    let sid = "s";
    let us = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let answer = |desk: &mut WitnessDesk, k: u32, identity: &str, at: i64| -> String {
        let (kp, dev, _) = keys_n(8_000 + k);
        let nonce = format!("i{k}");
        assert!(desk.asked(&us, &dev, sid, &nonce, 1_000, NOW));
        desk.set_ask_identity_for_test(&nonce, identity);
        let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
        let w = CpWitness::sign(sid, &us, &ask, String::new(), 0, &kp).unwrap();
        desk.receive(&dev, w, None, vec![], None, at);
        dev
    };
    let other = answer(&mut desk, 0, "b", NOW);
    let devs: Vec<String> = (1..=4).map(|k| answer(&mut desk, k, "a", NOW + i64::from(k))).collect();
    let taken: Vec<String> = desk.taken(sid).iter().map(|t| t.witness.by.clone()).collect();
    assert!(!taken.contains(&devs[0]), "the identity's oldest answer stayed past three");
    assert!(devs[1..].iter().all(|d| taken.contains(d)), "a newer answer of the identity was refused: {taken:?}");
    assert!(taken.contains(&other), "another identity's answer gave way");
}

/// A witness that cannot date its first fold (`folded_age_ms` -1) held its point since
/// before it kept fold times: of an identity's answers it ranks as folded longest ago.
#[test]
fn review4_an_undated_fold_ranks_oldest_in_the_charge() {
    let sid = "s";
    let us = keys_n(1_500).1;
    let mut desk = WitnessDesk::default();
    desk.recover(sid, T);
    let answer = |desk: &mut WitnessDesk, k: u32, ids: Vec<String>, age: i64, at: i64| -> String {
        let (kp, dev, _) = keys_n(8_100 + k);
        let nonce = format!("u{k}");
        assert!(desk.asked(&us, &dev, sid, &nonce, 1_000, NOW));
        desk.set_ask_identity_for_test(&nonce, "a");
        let ask = crate::crdt::authority::WitnessAsk { nonce, t_age_ms: 1_000 };
        let rec = crate::crdt::record::record_id(sid, &ids);
        let w = CpWitness::sign_with(sid, &us, &ask, String::new(), rec.clone(), age, &kp).unwrap();
        desk.receive(&dev, w, None, ids, None, at);
        rec
    };
    let undated = answer(&mut desk, 1, vec!["a".repeat(64)], -1, NOW);
    let dated = answer(&mut desk, 2, vec!["b".repeat(64)], 3_600_000, NOW + 1);
    assert!(desk.record_ids(sid, &undated).is_some(), "the undated answer lost the charge to a dated one");
    assert!(desk.record_ids(sid, &dated).is_none(), "the identity kept two records");
}
