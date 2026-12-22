//! HOL-SEC-258: pins live only in a channel as it stands, under a per-channel cap judged
//! at each op's own point in the fold.

use super::*;
use crate::crdt::hlc::Hlc;
use crate::crdt::operations::{CrdtPayload as P, JoinAsk};
use crate::crdt::testkeys::keys;

const OWNER: u8 = 1;
const ADMIN: u8 = 2;

fn op_at(tag: u8, sid: &str, ms: u64, payload: P) -> CrdtOp {
    let (kp, id, pk) = keys(tag);
    let mut op = CrdtOp {
        server_id: sid.into(),
        hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: id.clone() },
        author: id,
        payload,
        auth: None,
        dev: None,
    };
    op.sign(&kp, &pk);
    op
}

fn id(tag: u8) -> String {
    keys(tag).1
}

fn joiner(sid: &str, tag: u8) -> ServerState {
    let (kp, id, pk) = keys(tag);
    let mut s = ServerState::skeleton(sid.into());
    s.set_hlc(Hlc::new(id));
    s.set_signer(kp, pk);
    s
}

/// A genesis server whose second identity is an Admin: the owner's replica, its ops so
/// far (founding first) and the founding clock.
fn staffed() -> (ServerState, Vec<CrdtOp>, u64) {
    let (kp, oid, pk) = keys(OWNER);
    let (mut owner, founding) = ServerState::found("S".into(), oid, kp, pk);
    let sid = owner.server_id.clone();
    let t = founding.hlc.physical_ms;
    let ask = JoinAsk::sign(&sid, 1, &keys(ADMIN).0);
    let ops = vec![
        founding,
        op_at(OWNER, &sid, t + 1, P::MemberAdded { peer_id: id(ADMIN), display_name: "a".into(), follow: None, ask: Some(ask) }),
        op_at(OWNER, &sid, t + 2, P::RoleChanged { peer_id: id(ADMIN), role: MemberRole::Admin, priority: 3 }),
    ];
    owner.ingest_remote(&ops[1..]);
    (owner, ops, t)
}

fn general(s: &ServerState) -> String {
    format!("{}-general", &s.server_id[..8])
}

fn pin(c: &str, m: &str) -> P {
    P::MessagePinned { channel_id: c.into(), message_id: m.into() }
}

fn unpin(c: &str, m: &str) -> P {
    P::MessageUnpinned { channel_id: c.into(), message_id: m.into() }
}

fn text(c: &str) -> P {
    P::ChannelAdded { channel_id: c.into(), name: "c".into(), category: None, channel_type: "text".into() }
}

fn mid(i: usize) -> String {
    format!("m{i:03}")
}

fn folded(s: &ServerState, op: &CrdtOp) -> bool {
    s.op_log.iter().any(|o| o.author == op.author && o.hlc == op.hlc)
}

fn log_keys(s: &ServerState) -> Vec<(String, HlcTimestamp)> {
    s.op_log.iter().map(|o| (o.author.clone(), o.hlc.clone())).collect()
}

fn no_pins_in(s: &ServerState, c: &str) -> bool {
    !s.pinned_messages.contains_key(c) && !s.stamps.pins.contains_key(c)
}

fn checkpoint(owner: &mut ServerState) -> CrdtOp {
    let covers = owner.checkpoint_covers();
    let json = owner.checkpoint_json(&id(OWNER), &[], crate::crdt::hlc::wall_clock_ms()).unwrap();
    owner.author_checkpoint(P::ServerCheckpoint { state: json, covers }).expect("the owner's checkpoint becomes its base").0
}

#[test]
fn pins_per_channel_are_capped_in_the_fold() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let full: Vec<CrdtOp> = (0..MAX_PINS_PER_CHANNEL).map(|i| op_at(ADMIN, &sid, t + 10 + i as u64, pin(&ch, &mid(i)))).collect();
    owner.ingest_remote(&full);
    assert_eq!(owner.get_pinned_messages(&ch).len(), MAX_PINS_PER_CHANNEL);

    let over = op_at(ADMIN, &sid, t + 100, pin(&ch, &mid(999)));
    assert!(!owner.op_allowed(&over), "a new pin past the cap is refused at its point");
    owner.ingest_remote(std::slice::from_ref(&over));
    let pins = owner.get_pinned_messages(&ch);
    assert_eq!(pins.len(), MAX_PINS_PER_CHANNEL, "the cap holds");
    assert!(!pins.contains(&mid(999)) && !folded(&owner, &over), "the refused pin never folds");
    assert_eq!(pins[0], mid(0), "no existing pin is evicted for it");

    let again = op_at(ADMIN, &sid, t + 101, pin(&ch, &mid(0)));
    assert!(owner.op_allowed(&again), "pinning a pinned message again grows nothing");
    owner.ingest_remote(std::slice::from_ref(&again));
    assert_eq!(owner.get_pinned_messages(&ch).last(), Some(&mid(0)));

    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 102, unpin(&ch, &mid(1)))]);
    let next = op_at(ADMIN, &sid, t + 103, pin(&ch, &mid(998)));
    assert!(owner.op_allowed(&next), "an unpin makes room");
    owner.ingest_remote(std::slice::from_ref(&next));
    assert!(owner.get_pinned_messages(&ch).contains(&mid(998)));

    // A path that applies without judging keeps the cap too.
    let mut raw = owner.clone();
    raw.apply_op(&op_at(ADMIN, &sid, t + 104, pin(&ch, &mid(997)))).unwrap();
    assert!(!raw.get_pinned_messages(&ch).contains(&mid(997)), "the apply layer refuses a pin past the cap");
    assert_eq!(raw.get_pinned_messages(&ch).len(), MAX_PINS_PER_CHANNEL);
}

#[test]
fn a_pin_in_an_unknown_channel_is_refused() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ghost = format!("{}-ghost", &sid[..8]);
    let p = op_at(ADMIN, &sid, t + 10, pin(&ghost, "m1"));
    let u = op_at(ADMIN, &sid, t + 11, unpin(&ghost, "m2"));
    assert!(!owner.op_allowed(&p), "a pin names a channel that exists at its point");
    assert!(!owner.op_allowed(&u), "an unpin too, or its stamp would outlive every channel");
    owner.ingest_remote(&[p.clone(), u.clone()]);
    assert!(no_pins_in(&owner, &ghost));
    assert!(!folded(&owner, &p) && !folded(&owner, &u));

    let mut raw = owner.clone();
    raw.apply_op(&op_at(ADMIN, &sid, t + 12, pin(&ghost, "m3"))).unwrap();
    raw.apply_op(&op_at(ADMIN, &sid, t + 13, unpin(&ghost, "m4"))).unwrap();
    assert!(no_pins_in(&raw, &ghost), "the apply layer writes nothing for a channel that is not there");
}

#[test]
fn a_pin_with_a_malformed_message_id_is_refused() {
    let (owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let long = "m".repeat(65);
    for m in ["", "a:b", "a b", long.as_str()] {
        assert!(!owner.op_allowed(&op_at(ADMIN, &sid, t + 10, pin(&ch, m))), "pin {m:?}");
        assert!(!owner.op_allowed(&op_at(ADMIN, &sid, t + 10, unpin(&ch, m))), "unpin {m:?}");
    }
    let fine = "a".repeat(64);
    assert!(owner.op_allowed(&op_at(ADMIN, &sid, t + 10, pin(&ch, &fine))), "a signable id of 64 bytes pins");
    assert!(owner.op_allowed(&op_at(ADMIN, &sid, t + 10, pin(&ch, "6f1c0b7e-3d1a-4a52-9a3e-1b2c3d4e5f60"))));
}

#[test]
fn a_removed_channel_keeps_no_pins() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let c2 = format!("{}-c2", &sid[..8]);
    owner.ingest_remote(&[
        op_at(ADMIN, &sid, t + 10, text(&c2)),
        op_at(ADMIN, &sid, t + 11, pin(&c2, "m1")),
        op_at(ADMIN, &sid, t + 12, unpin(&c2, "m2")),
    ]);
    assert_eq!(owner.get_pinned_messages(&c2), vec!["m1"]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 14, P::ChannelRemoved { channel_id: c2.clone() })]);
    assert!(no_pins_in(&owner, &c2), "the removal takes the pins and their stamps");
    assert_eq!(owner.pin_author(&c2, "m1"), None, "and their pinners");

    // A pin older than the removal, folded after it.
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 13, pin(&c2, "m3"))]);
    assert!(no_pins_in(&owner, &c2));

    let ch = general(&owner);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 20, pin(&ch, "m4"))]);
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 21, P::ServerDeleted { deleted_at: (t + 21) as i64 })]);
    assert!(owner.pinned_messages.is_empty() && owner.pinned_by.is_empty(), "a deleted server keeps no pins");
}

#[test]
fn a_recreated_channel_id_does_not_resurrect_pins() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let c2 = format!("{}-c2", &sid[..8]);
    let made = vec![
        op_at(ADMIN, &sid, t + 10, text(&c2)),
        op_at(ADMIN, &sid, t + 11, pin(&c2, "m1")),
        op_at(ADMIN, &sid, t + 13, P::ChannelRemoved { channel_id: c2.clone() }),
        op_at(ADMIN, &sid, t + 14, text(&c2)),
    ];
    owner.ingest_remote(&made);
    assert!(owner.channels.contains_key(&c2));
    assert!(owner.get_pinned_messages(&c2).is_empty(), "the old incarnation's pin is gone");
    let all: Vec<CrdtOp> = history.iter().chain(&made).cloned().collect();

    // An admin's pin older than the removal, which the owner never saw.
    let late = op_at(ADMIN, &sid, t + 12, pin(&c2, "m3"));
    let mut fold = joiner(&sid, 9);
    fold.ingest_remote(&all);
    fold.ingest_remote(std::slice::from_ref(&late));
    assert!(fold.get_pinned_messages(&c2).is_empty(), "history order: the removal after it takes it");

    let cp = checkpoint(&mut owner);
    let mut after = joiner(&sid, 8);
    after.ingest_remote(&all);
    after.ingest_remote(std::slice::from_ref(&cp));
    assert!(after.base.is_some(), "precondition: the checkpoint is the base");
    assert!(after.base.as_ref().unwrap().judge().dominates(&late, true), "the channel made again decides the late pin");
    after.ingest_remote(std::slice::from_ref(&late));
    assert!(after.get_pinned_messages(&c2).is_empty(), "on top of the base: still nothing");

    // The apply layer dates the channel as it stands.
    let mut raw = owner.clone();
    raw.apply_op(&op_at(ADMIN, &sid, t + 12, pin(&c2, "m4"))).unwrap();
    assert!(raw.get_pinned_messages(&c2).is_empty(), "a pin older than the channel's making is moot");

    let now = op_at(ADMIN, &sid, t + 15, pin(&c2, "m5"));
    after.ingest_remote(std::slice::from_ref(&now));
    assert_eq!(after.get_pinned_messages(&c2), vec!["m5"], "the channel made again takes new pins");
}

#[test]
fn two_replicas_in_different_orders_agree_on_pins() {
    let (owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let mut pins: Vec<CrdtOp> = (0..MAX_PINS_PER_CHANNEL).map(|i| op_at(ADMIN, &sid, t + 10 + i as u64, pin(&ch, &mid(i)))).collect();
    let un = op_at(OWNER, &sid, t + 70, unpin(&ch, &mid(3)));
    // Fits only once the older unpin is folded; the next one finds the channel full again.
    let fits = op_at(ADMIN, &sid, t + 80, pin(&ch, &mid(900)));
    let over = op_at(ADMIN, &sid, t + 90, pin(&ch, &mid(901)));
    pins.extend([fits, over.clone()]);

    let one_by_one = |order: &[CrdtOp]| {
        let mut s = joiner(&sid, 9);
        s.ingest_remote(&history);
        for op in order {
            s.ingest_remote(std::slice::from_ref(op));
        }
        s
    };
    // The unpin last: the fitting pin waits for it.
    let mut unpin_last = pins.clone();
    unpin_last.push(un.clone());
    let a = one_by_one(&unpin_last);
    let mut in_order = pins.clone();
    in_order.insert(MAX_PINS_PER_CHANNEL, un.clone());
    let b = one_by_one(&in_order);
    let mut reversed = in_order.clone();
    reversed.reverse();
    let c = one_by_one(&reversed);
    let mut d = joiner(&sid, 7);
    d.ingest_remote(&history.iter().chain(&reversed).cloned().collect::<Vec<_>>());

    let mut expected: Vec<String> = (0..MAX_PINS_PER_CHANNEL).filter(|&i| i != 3).map(mid).collect();
    expected.push(mid(900));
    for (who, s) in [("unpin last", &a), ("in order", &b), ("reversed", &c), ("one batch", &d)] {
        assert_eq!(s.get_pinned_messages(&ch), expected, "{who}");
        assert!(!folded(s, &over), "{who}: the over-cap pin never folds");
        assert_eq!(log_keys(s), log_keys(&b), "{who}: the same op log");
    }
}

#[test]
fn a_backfilled_over_cap_pin_is_not_stored() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    // A sync batch from a replica with no cap: one pin more than this build keeps.
    let synced: Vec<CrdtOp> = (0..=MAX_PINS_PER_CHANNEL).map(|i| op_at(ADMIN, &sid, t + 10 + i as u64, pin(&ch, &mid(i)))).collect();
    let mut fresh = joiner(&sid, 9);
    let batch: Vec<CrdtOp> = history.iter().chain(&synced).cloned().collect();
    fresh.ingest_remote(&batch);
    assert_eq!(fresh.get_pinned_messages(&ch), (0..MAX_PINS_PER_CHANNEL).map(mid).collect::<Vec<_>>());
    assert!(!folded(&fresh, &synced[MAX_PINS_PER_CHANNEL]), "the over-cap pin stays out of state");

    // A whole state from an owner with no cap: too many pins, a gone channel's, a bad id.
    let gone = format!("{}-gone", &sid[..8]);
    let mut many: Vec<String> = (0..MAX_PINS_PER_CHANNEL + 5).map(mid).collect();
    many.insert(2, "bad:id".into());
    many.insert(4, mid(0));
    owner.pinned_messages.insert(ch.clone(), many);
    owner.pinned_messages.insert(gone.clone(), vec!["m1".into()]);
    let last = mid(MAX_PINS_PER_CHANNEL + 4);
    owner.pinned_by.entry(ch.clone()).or_default().insert(last.clone(), id(ADMIN));
    owner.pinned_by.entry(ch.clone()).or_default().insert(mid(1), id(ADMIN));
    owner.pinned_by.entry(gone.clone()).or_default().insert("m1".into(), id(ADMIN));
    owner.stamps.pins.entry(gone.clone()).or_default().insert("m1".into(), HlcTimestamp { physical_ms: t + 5, counter: 0, actor: id(ADMIN) });
    let cp = checkpoint(&mut owner);
    let mut based = joiner(&sid, 8);
    based.ingest_remote(&history);
    based.ingest_remote(std::slice::from_ref(&cp));
    assert!(based.base.is_some(), "precondition: the checkpoint is the base");
    let kept = (0..MAX_PINS_PER_CHANNEL).map(mid).collect::<Vec<_>>();
    assert_eq!(based.get_pinned_messages(&ch), kept, "the first pins up to the cap, each once, signable ids only");
    assert!(no_pins_in(&based, &gone), "a channel the state does not hold keeps no pins");
    assert!(!based.pinned_by.contains_key(&gone), "nor their pinners");
    assert_eq!(based.pinned_by.get(&ch).map(|b| b.len()), Some(1), "a pinner only for a pin kept");
    assert_eq!(based.pin_author(&ch, &mid(1)), Some(id(ADMIN)));
    assert_eq!(owner.get_pinned_messages(&ch), kept, "the owner folds its own checkpoint the same way");
}

#[test]
fn a_pin_records_its_pinner_deterministically() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let ops = vec![
        op_at(OWNER, &sid, t + 10, pin(&ch, "m1")),
        op_at(ADMIN, &sid, t + 11, pin(&ch, "m2")),
        op_at(ADMIN, &sid, t + 12, pin(&ch, "m3")),
        op_at(OWNER, &sid, t + 13, unpin(&ch, "m3")),
    ];
    owner.ingest_remote(&ops);
    let mut reversed = joiner(&sid, 9);
    reversed.ingest_remote(&history);
    for op in ops.iter().rev() {
        reversed.ingest_remote(std::slice::from_ref(op));
    }
    for (who, s) in [("in order", &owner), ("reversed", &reversed)] {
        assert_eq!(s.pin_author(&ch, "m1"), Some(id(OWNER)), "{who}");
        assert_eq!(s.pin_author(&ch, "m2"), Some(id(ADMIN)), "{who}");
        assert_eq!(s.pin_author(&ch, "m3"), None, "{who}: an unpin takes the pinner");
        assert!(!s.pinned_by.get(&ch).is_some_and(|b| b.contains_key("m3")), "{who}: and keeps no entry for it");
        assert_eq!(s.pin_author(&ch, "m9"), None, "{who}");
    }

    // A pin the fold refuses or finds moot names nobody.
    let ghost = format!("{}-ghost", &sid[..8]);
    let mut raw = owner.clone();
    raw.apply_op(&op_at(ADMIN, &sid, t + 20, pin(&ghost, "m4"))).unwrap();
    assert!(!raw.pinned_by.contains_key(&ghost));
    let mut moved = owner.clone();
    moved.pinned_messages.remove(&ch);
    assert_eq!(moved.pin_author(&ch, "m1"), None, "a pinner counts only beside its pin");

    // The pinner rides a checkpoint; a state stored before 0.15 reads as none.
    let cp = checkpoint(&mut owner);
    let mut based = joiner(&sid, 8);
    based.ingest_remote(&history);
    based.ingest_remote(std::slice::from_ref(&cp));
    assert_eq!(based.pin_author(&ch, "m2"), Some(id(ADMIN)), "the base carries it");
    let mut old = serde_json::to_value(&owner).unwrap();
    old.as_object_mut().unwrap().remove("pinned_by");
    let old: ServerState = serde_json::from_value(old).unwrap();
    assert_eq!(old.get_pinned_messages(&ch), vec!["m1", "m2"]);
    assert_eq!(old.pin_author(&ch, "m1"), None, "no pinner recorded, none made up");

    // A removed channel names no pinner, and neither does a member's legacy snapshot.
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 30, P::ChannelRemoved { channel_id: ch.clone() })]);
    assert!(!owner.pinned_by.contains_key(&ch));
    let (mut legacy, _) = crate::crdt::testkeys::owned_state("s-legacy", "Old", OWNER);
    let lch = legacy.channels.keys().next().unwrap().clone();
    let op = legacy.create_op(pin(&lch, "m1"));
    legacy.apply_op(&op).unwrap();
    assert_eq!(legacy.pin_author(&lch, "m1"), Some(id(OWNER)));
    let joined = ServerState::accept_join_snapshot(legacy.lean_snapshot(), "s-legacy", None).unwrap();
    assert_eq!(joined.get_pinned_messages(&lch), vec!["m1"]);
    assert_eq!(joined.pin_author(&lch, "m1"), None, "a member's snapshot names nobody's pin");
}

#[test]
fn a_repin_by_another_member_names_the_latest_pinner() {
    let (owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let first = op_at(OWNER, &sid, t + 10, pin(&ch, "m1"));
    let second = op_at(ADMIN, &sid, t + 11, pin(&ch, "m1"));
    let replica = |order: &[&CrdtOp]| {
        let mut s = joiner(&sid, 9);
        s.ingest_remote(&history);
        for op in order {
            s.ingest_remote(std::slice::from_ref(*op));
        }
        s
    };
    let a = replica(&[&first, &second]);
    let mut b = replica(&[&second, &first]);
    for (who, s) in [("in order", &a), ("reversed", &b)] {
        assert_eq!(s.pin_author(&ch, "m1"), Some(id(ADMIN)), "{who}: the newest pin op names the pinner");
        assert_eq!(s.get_pinned_messages(&ch), vec!["m1"], "{who}: one pin");
    }
    b.ingest_remote(&[op_at(OWNER, &sid, t + 12, pin(&ch, "m1"))]);
    assert_eq!(b.pin_author(&ch, "m1"), Some(id(OWNER)));
    b.ingest_remote(&[op_at(ADMIN, &sid, t + 9, pin(&ch, "m1"))]);
    assert_eq!(b.pin_author(&ch, "m1"), Some(id(OWNER)), "an older pin arriving late changes nothing");
}

/// Review HOL-SEC-258: a state saved before the fix (pins kept past a removal) with a
/// matching print restores without a refold; the channel made again at the tail.
#[test]
fn review258_a_saved_pre_fix_state_agrees_with_a_fresh_fold() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let c2 = format!("{}-c2", &sid[..8]);
    let made = vec![
        op_at(ADMIN, &sid, t + 10, text(&c2)),
        op_at(ADMIN, &sid, t + 11, pin(&c2, "m1")),
        op_at(ADMIN, &sid, t + 13, P::ChannelRemoved { channel_id: c2.clone() }),
    ];
    owner.ingest_remote(&made);
    // What a 0.14.x replica kept after the removal, saved with its print.
    let mut saved = owner.lean_snapshot();
    // Saved with the print of a build before the rules generation.
    saved.retained_print = Some(pre_rules_print(&owner));
    saved.pinned_messages.insert(c2.clone(), vec!["m1".into()]);
    saved.stamps.pins.entry(c2.clone()).or_default().insert("m1".into(), made[1].hlc.clone());
    let json = serde_json::to_string(&saved).unwrap();
    let rows: Vec<(CrdtOp, Option<u64>)> = owner.op_log.iter().map(|o| (o.clone(), None)).collect();
    let mut back: ServerState = serde_json::from_str(&json).unwrap();
    back.set_hlc(Hlc::new(id(9)));
    let refolded = back.restore_op_log(rows).refolded;
    let again = op_at(ADMIN, &sid, t + 14, text(&c2));
    back.ingest_remote(std::slice::from_ref(&again));
    let mut fresh = joiner(&sid, 7);
    let all: Vec<CrdtOp> = history.iter().chain(&made).chain(std::iter::once(&again)).cloned().collect();
    fresh.ingest_remote(&all);
    assert!(fresh.get_pinned_messages(&c2).is_empty(), "precondition: a fresh fold shows no pin");
    assert_eq!(back.get_pinned_messages(&c2), fresh.get_pinned_messages(&c2), "an upgraded replica (refolded: {refolded}) agrees with a fresh fold");
}

/// The print a build before `FOLD_RULES` saved: the same fingerprint, no rules tag.
fn pre_rules_print(s: &ServerState) -> String {
    let p = s.current_print();
    p.split_once('/').map(|(_, rest)| rest.to_string()).expect("a tagged print")
}

fn restored(saved: &ServerState, rows_of: &ServerState) -> (ServerState, bool) {
    let rows: Vec<(CrdtOp, Option<u64>)> = rows_of
        .op_log
        .iter()
        .map(|o| (o.clone(), None))
        .chain(rows_of.stored.iter().map(|(o, k)| (o.clone(), k.parked_until())))
        .collect();
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(saved).unwrap()).unwrap();
    back.set_hlc(Hlc::new(id(9)));
    let refolded = back.restore_op_log(rows).refolded;
    (back, refolded)
}

#[test]
fn an_upgraded_replica_refolds_once_and_recovers_pinners() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let gone = format!("{}-gone", &sid[..8]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 10, pin(&ch, "m1")), op_at(OWNER, &sid, t + 11, pin(&ch, "m2"))]);
    // What a 0.14.x replica saved: no pinners, a pin past the rules, the old print.
    let mut old = owner.lean_snapshot();
    old.pinned_by.clear();
    old.pinned_messages.insert(gone.clone(), vec!["x".into()]);
    old.retained_print = Some(pre_rules_print(&owner));
    let (back, refolded) = restored(&old, &owner);
    assert!(refolded, "the first start under new rules folds again");
    assert_eq!(back.pin_author(&ch, "m1"), Some(id(ADMIN)), "the pin ops still held name their pinners");
    assert_eq!(back.pin_author(&ch, "m2"), Some(id(OWNER)));
    assert!(!back.pinned_messages.contains_key(&gone));
    let (_, again) = restored(&back.lean_snapshot(), &owner);
    assert!(!again, "once: a state saved under these rules stands");
}

/// HOL-SEC-260..266 ride one generation bump that covers 0.14.4's rules too: a state that
/// build saved (an untagged print) or one saved under the pin generations folds again once,
/// and what the new rules refuse is gone.
#[test]
fn an_upgrade_from_a_0144_print_refolds_once() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 10, P::ChannelRemoved { channel_id: "never-made".into() })]);
    assert!(!owner.stamps.channels.contains_key("never-made"), "precondition: refused here");
    for print in [pre_rules_print(&owner), format!("r2/{}", pre_rules_print(&owner))] {
        let mut old = owner.lean_snapshot();
        old.stamps.channels.insert("never-made".into(), Default::default());
        old.retained_print = Some(print.clone());
        let (back, refolded) = restored(&old, &owner);
        assert!(refolded, "the first start under the new rules folds again ({print:.3})");
        assert!(!back.stamps.channels.contains_key("never-made"), "the minted tombstone is gone");
        let (_, again) = restored(&back.lean_snapshot(), &owner);
        assert!(!again, "once: a state saved under these rules stands");
    }
}

#[test]
fn a_saved_legacy_state_keeps_only_foldable_pins() {
    let (mut legacy, _) = crate::crdt::testkeys::owned_state("s-legacy", "Old", OWNER);
    let lch = legacy.channels.keys().next().unwrap().clone();
    let op = legacy.create_op(pin(&lch, "m1"));
    legacy.apply_op(&op).unwrap();
    let mut saved = legacy.lean_snapshot();
    let mut many: Vec<String> = (0..MAX_PINS_PER_CHANNEL + 3).map(mid).collect();
    many.insert(1, "bad:id".into());
    saved.pinned_messages.insert(lch.clone(), many);
    saved.pinned_messages.insert("gone".into(), vec!["m1".into()]);
    let long = "d".repeat(crate::crdt::limits::setting_bound("description").unwrap() + 1);
    saved.settings.insert("description".into(), AdminLwwReg::new(long, op.hlc.clone(), 1));
    let (back, refolded) = restored(&saved, &legacy);
    assert!(!refolded, "a legacy state is never folded");
    assert!(!back.settings.contains_key("description"), "a setting no op could write, kept on load");
    assert_eq!(back.get_pinned_messages(&lch), (0..MAX_PINS_PER_CHANNEL).map(mid).collect::<Vec<_>>(), "trimmed on load");
    assert!(!back.pinned_messages.contains_key("gone"));
    assert!(back.channels.contains_key(&lch), "its channels stay as they were");
}

#[test]
fn an_unpin_of_a_message_not_pinned_is_refused() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let never = op_at(ADMIN, &sid, t + 10, unpin(&ch, "m9"));
    assert!(!owner.op_allowed(&never), "nothing to take, nothing stamped");
    owner.ingest_remote(std::slice::from_ref(&never));
    assert!(!owner.stamps.pins.get(&ch).is_some_and(|m| m.contains_key("m9")));

    // The unpin first, then its pin: the pin lets the held unpin in.
    let p = op_at(ADMIN, &sid, t + 11, pin(&ch, "m1"));
    let u = op_at(OWNER, &sid, t + 12, unpin(&ch, "m1"));
    let mut late = joiner(&sid, 9);
    late.ingest_remote(&history);
    late.ingest_remote(std::slice::from_ref(&u));
    late.ingest_remote(std::slice::from_ref(&p));
    let mut ordered = joiner(&sid, 8);
    ordered.ingest_remote(&history);
    ordered.ingest_remote(std::slice::from_ref(&p));
    ordered.ingest_remote(std::slice::from_ref(&u));
    for (who, s) in [("unpin first", &late), ("in order", &ordered)] {
        assert!(s.get_pinned_messages(&ch).is_empty(), "{who}");
        assert!(folded(s, &u), "{who}: the unpin folds");
    }
}

#[test]
fn a_tail_pin_op_rebuilds_only_for_a_held_one_of_its_channel() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let c2 = format!("{}-c2", &sid[..8]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 5, text(&c2)), op_at(ADMIN, &sid, t + 6, pin(&c2, "x1"))]);
    let full: Vec<CrdtOp> = (0..MAX_PINS_PER_CHANNEL).map(|i| op_at(ADMIN, &sid, t + 10 + i as u64, pin(&ch, &mid(i)))).collect();
    owner.ingest_remote(&full);
    // Held for something else entirely: a rename of a channel nobody made.
    let ghost = format!("{}-ghost", &sid[..8]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 100, P::ChannelRenamed { channel_id: ghost, new_name: "g".into() })]);
    assert!(!owner.held.is_empty(), "precondition: something is held");
    let quiet = owner.ingest_remote(&[op_at(ADMIN, &sid, t + 101, unpin(&ch, &mid(0)))]);
    assert!(!quiet.rebuilt, "no held pin: the unpin folds at the tail alone");
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 102, pin(&ch, &mid(0)))]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 110, pin(&ch, "over"))]);
    assert!(owner.held.iter().any(|(h, _)| h.hlc.physical_ms == t + 110), "precondition: the pin past the cap is held");
    let other = owner.ingest_remote(&[op_at(ADMIN, &sid, t + 111, unpin(&c2, "x1"))]);
    assert!(!other.rebuilt, "an unpin of another channel rebuilds nothing");
    let same = owner.ingest_remote(&[op_at(ADMIN, &sid, t + 112, unpin(&ch, &mid(1)))]);
    assert!(same.rebuilt, "an unpin of the held pin's channel judges it again");
}

/// A base for `rebase_on`, from the owner's own state, changed by `f`.
fn rebased(f: impl FnOnce(&mut ServerState, &str)) -> (ServerState, String) {
    let (owner, _, _) = staffed();
    let ch = general(&owner);
    let mut base = owner.lean_snapshot();
    f(&mut base, &ch);
    let mut s = joiner(&owner.server_id, 9);
    s.rebase_on(base, &id(OWNER), &owner.checkpoint_covers());
    (s, ch)
}

#[test]
fn rebase_keeps_only_well_formed_channels() {
    let (s, ch) = rebased(|b, ch| {
        let mut bad = b.channels[ch].clone();
        bad.channel_id = "a.b".into();
        b.channels.insert("a.b".into(), bad.clone());
        let mut wrong = bad;
        wrong.channel_id = "other".into();
        b.channels.insert("mismatch".into(), wrong);
    });
    assert!(s.channels.contains_key(&ch));
    assert!(!s.channels.contains_key("a.b") && !s.channels.contains_key("mismatch"));
}

#[test]
fn rebase_trims_the_base_pin_lists() {
    let (s, ch) = rebased(|b, ch| {
        b.pinned_messages.insert(ch.into(), (0..MAX_PINS_PER_CHANNEL + 1).map(mid).collect());
        b.pinned_messages.insert("gone".into(), vec!["m1".into()]);
    });
    assert_eq!(s.get_pinned_messages(&ch).len(), MAX_PINS_PER_CHANNEL);
    assert!(!s.pinned_messages.contains_key("gone"));
}

#[test]
fn rebase_drops_the_pin_stamps_of_a_gone_channel_only() {
    let at = HlcTimestamp { physical_ms: 5, counter: 0, actor: id(ADMIN) };
    let (s, ch) = rebased(|b, ch| {
        b.stamps.pins.entry("gone".into()).or_default().insert("m1".into(), at.clone());
        b.stamps.pins.entry(ch.into()).or_default().insert("m2".into(), at.clone());
    });
    assert!(!s.stamps.pins.contains_key("gone"));
    assert_eq!(s.stamps.pins.get(&ch).and_then(|m| m.get("m2")), Some(&at), "a held channel's tombstone stays");
}

#[test]
fn rebase_keeps_a_pinner_only_beside_a_kept_pin() {
    let (s, ch) = rebased(|b, ch| {
        b.pinned_messages.insert(ch.into(), vec!["m1".into()]);
        let by = b.pinned_by.entry(ch.into()).or_default();
        by.insert("m1".into(), id(ADMIN));
        by.insert("m2".into(), id(ADMIN));
        b.pinned_by.entry("gone".into()).or_default().insert("m1".into(), id(ADMIN));
    });
    assert_eq!(s.pin_author(&ch, "m1"), Some(id(ADMIN)));
    assert!(!s.pinned_by.get(&ch).is_some_and(|b| b.contains_key("m2")));
    assert!(!s.pinned_by.contains_key("gone"));
}

#[test]
fn a_pin_put_back_keeps_its_place_and_the_cap() {
    let (mut owner, history, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 10, pin(&ch, "a")), op_at(ADMIN, &sid, t + 12, pin(&ch, "c"))]);
    let mut r = owner.clone();
    r.ingest_remote(&[op_at(OWNER, &sid, t + 11, pin(&ch, "b"))]);
    assert!(owner.put_pin_back(&ch, "b", &r));
    assert_eq!(owner.get_pinned_messages(&ch), vec!["a", "b", "c"], "at its stamp's place");
    assert_eq!(owner.pin_author(&ch, "b"), Some(id(OWNER)));
    let mut bare = joiner(&sid, 7);
    bare.ingest_remote(&history);
    assert!(owner.put_pin_back(&ch, "a", &bare), "R never pinned it: the pin goes");
    assert!(!owner.get_pinned_messages(&ch).contains(&"a".to_string()));
    assert!(!owner.pinned_by.get(&ch).is_some_and(|b| b.contains_key("a")), "and its pinner");
    let full: Vec<CrdtOp> = (0..MAX_PINS_PER_CHANNEL).map(|i| op_at(ADMIN, &sid, t + 20 + i as u64, pin(&ch, &mid(i)))).collect();
    let mut capped = joiner(&sid, 9);
    capped.ingest_remote(&history);
    capped.ingest_remote(&full);
    let before = capped.get_pinned_messages(&ch);
    assert!(!capped.put_pin_back(&ch, "b", &r), "no room: nothing put back");
    assert_eq!(capped.get_pinned_messages(&ch), before);
    assert!(!capped.stamps.pins.get(&ch).is_some_and(|m| m.contains_key("b")));
}

/// What the one refold an upgrade costs on a large server (HOL-SEC-258, F1): 500 members
/// and 50 pins under the owner's checkpoints, then the ops the last one leaves undecided.
/// Run by hand with `--run-ignored only`; the times land in
/// `$HOLLOW_TEST_TMP/sec258_refold.txt`.
#[test]
#[ignore]
fn measure_the_upgrade_refold_of_a_large_server() {
    use crate::crdt::testkeys::keys_n;
    let (mut owner, _, _) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    for n in 0..500u32 {
        let (kp, peer, _) = keys_n(n);
        let ask = JoinAsk::sign(&sid, 1, &kp);
        owner.author_checked(P::MemberAdded { peer_id: peer, display_name: format!("m{n}"), follow: None, ask: Some(ask) }).expect("an admission");
        if n % 40 == 39 {
            checkpoint(&mut owner);
        }
    }
    for i in 0..MAX_PINS_PER_CHANNEL {
        owner.author_checked(pin(&ch, &mid(i))).expect("a pin");
    }
    checkpoint(&mut owner);
    for i in 0..300usize {
        let p = if i % 2 == 0 { unpin(&ch, &mid(i / 2 % 50)) } else { pin(&ch, &mid((i - 1) / 2 % 50)) };
        owner.author_checked(p).expect("a pin op");
        owner.author_checked(P::NicknameChanged { peer_id: id(OWNER), nickname: format!("n{i}") }).expect("a rename");
    }
    let mut old = owner.lean_snapshot();
    old.retained_print = Some(pre_rules_print(&owner));
    let start = std::time::Instant::now();
    let (back, refolded) = restored(&old, &owner);
    let refold_ms = start.elapsed().as_millis();
    let start = std::time::Instant::now();
    let (_, again) = restored(&owner.lean_snapshot(), &owner);
    let stand_ms = start.elapsed().as_millis();
    assert!(refolded && !again);
    assert_eq!(back.members.len(), owner.members.len());
    let dir = std::env::var("HOLLOW_TEST_TMP").unwrap_or_else(|_| ".".into());
    let line = format!(
        "members={} op_log={} state_json_bytes={} refold_ms={refold_ms} matching_print_ms={stand_ms}\n",
        owner.members.len(),
        owner.op_log.len(),
        serde_json::to_string(&owner.lean_snapshot()).unwrap().len()
    );
    std::fs::write(std::path::Path::new(&dir).join("sec258_refold.txt"), line).unwrap();
}

/// What the first start under a new `FOLD_RULES` costs on a large anchored server, next to
/// the start after it: 1,000 members and `$HOLLOW_BIG_OPS` (30,000) ops of the owner's, whose
/// share no test-sized quota cuts, folded from nothing (a server that never checkpointed)
/// and under two checkpoints. Reads, parses and folds as `swarm::load_server_states` does.
/// Run by hand with `--run-ignored only --no-capture`.
#[test]
#[ignore]
fn measure_the_first_start_of_a_large_server() {
    use crate::crdt::testkeys::keys_n;
    let ops_n: u64 = std::env::var("HOLLOW_BIG_OPS").ok().and_then(|v| v.parse().ok()).unwrap_or(30_000);
    let (mut owner, _, t0) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let (kp, _, pk) = keys(OWNER);
    let by_owner = |at: u64, payload: P| {
        let mut op = op_at(OWNER, &sid, at / 1_000, payload);
        op.hlc.counter = (at % 1_000) as u32;
        op.sign(&kp, &pk);
        op
    };
    let mut at = (t0 + 100) * 1_000;
    let mut ops = Vec::new();
    for n in 0..1_000u32 {
        let ask = JoinAsk::sign(&sid, 1, &keys_n(n).0);
        at += 1;
        ops.push(by_owner(at, P::MemberAdded { peer_id: keys_n(n).1, display_name: format!("m{n}"), follow: None, ask: Some(ask) }));
    }
    for l in 0..20 {
        at += 1;
        ops.push(by_owner(at, P::LabelCreated { label_id: format!("l{l}"), name: format!("L{l}"), color: "#fff".into(), access: false }));
    }
    for i in 0..ops_n {
        at += 1;
        let (label_id, peer_id) = (format!("l{}", i % 20), keys_n((i % 1_000) as u32).1);
        ops.push(by_owner(at, match i % 4 {
            0 | 1 => P::LabelAssigned { label_id, peer_id },
            2 => P::LabelUnassigned { label_id, peer_id },
            _ => P::ChannelRenamed { channel_id: ch.clone(), new_name: format!("r{i}") },
        }));
    }
    // The newest first, so the rest folds in one rebuild.
    let newest = ops.pop().expect("ops");
    owner.ingest_remote(&[newest]);
    assert!(owner.ingest_remote(&ops).rebuilt);
    let tmp = crate::test_tmp::tempdir().unwrap();
    let start = |s: &ServerState, what: &str| {
        let store = crate::storage::MessageStore::open(tmp.path().join(format!("{what}.db")).to_str().unwrap(), &"ab".repeat(32)).unwrap();
        let rows = s.op_log.iter().map(|o| (o.clone(), None)).chain(s.stored.iter().map(|(o, k)| (o.clone(), k.parked_until()))).collect();
        let delta = crate::crdt::fold::OpDelta { server_id: sid.clone(), rows, dropped: Vec::new(), seen_keep: None, own_since: Vec::new(), base: None, recovery: None };
        store.persist_op_delta(&delta).unwrap();
        let mut took = Vec::new();
        let mut log = 0;
        // The last release's print, then the one this build saved after folding.
        let current = crate::crdt::fold::FOLD_RULES;
        for rules in [current - 1, current] {
            let mut saved = s.lean_snapshot();
            saved.retained_print = Some(format!("r{rules}/{}", pre_rules_print(s)));
            store.save_server_state(&sid, &serde_json::to_string(&saved).unwrap()).unwrap();
            let clock = std::time::Instant::now();
            let json = store.load_server_state(&sid).unwrap().unwrap();
            let mut back: ServerState = serde_json::from_str(&json).unwrap();
            back.set_hlc(Hlc::new(id(9)));
            let refolded = back.restore_op_log(store.load_op_rows(&sid).unwrap()).refolded;
            took.push(clock.elapsed().as_millis());
            assert_eq!(refolded, rules != current, "{what}: rules {rules}");
            assert_eq!(back.members.len(), s.members.len());
            log = back.op_log.len();
        }
        println!("FIRST-START {what}: members={} op_log={log} stored={} with_bump_ms={} without_ms={}", s.members.len(), s.stored.len(), took[0], took[1]);
    };
    start(&owner, "never-checkpointed");
    checkpoint(&mut owner);
    checkpoint(&mut owner);
    start(&owner, "two-checkpoints");
}
