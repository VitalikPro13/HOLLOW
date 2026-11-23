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
