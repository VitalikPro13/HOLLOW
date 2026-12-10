//! T5b F1: a pin's companion op binds the pinned post's author to that one pin, so a row
//! under a pinned id counts as the pin only when its signature names that author.

use super::*;
use crate::crdt::hlc::Hlc;
use crate::crdt::operations::{CrdtPayload as P, JoinAsk};
use crate::crdt::testkeys::keys;
use std::collections::HashSet;

const OWNER: u8 = 1;
const ADMIN: u8 = 2;
const POSTER: u8 = 3;
const OTHER: u8 = 4;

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

const MID: &str = "0123456789abcdef0123456789abcdef";

fn pin(c: &str) -> P {
    P::MessagePinned { channel_id: c.into(), message_id: MID.into() }
}

fn unpin(c: &str) -> P {
    P::MessageUnpinned { channel_id: c.into(), message_id: MID.into() }
}

fn companion(c: &str, of: &CrdtOp, author: &str) -> P {
    P::PinnedPostAuthor { channel_id: c.into(), message_id: MID.into(), pin: of.hlc.clone(), author: author.into() }
}

fn folded(s: &ServerState, op: &CrdtOp) -> bool {
    s.op_log.iter().any(|o| o.author == op.author && o.hlc == op.hlc)
}

fn unfit_row(s: &ServerState, op: &CrdtOp) -> bool {
    s.stored.iter().any(|(o, k)| o.author == op.author && o.hlc == op.hlc && *k == crate::crdt::fold::RowKind::Unfit)
}

/// A second replica of `like`'s server holding only its first ops (founding, the admin's
/// admission and role): a device that hears the rest in another order.
fn staffed_as(like: &ServerState) -> (ServerState, (), ()) {
    let mut s = joiner(&like.server_id, 9);
    let first: Vec<CrdtOp> = like.op_log.iter().take(3).cloned().collect();
    s.ingest_remote(&first);
    (s, (), ())
}

/// The admin's pin of MID and its companion naming POSTER, with the server so far.
fn pinned() -> (ServerState, Vec<CrdtOp>, u64, CrdtOp, CrdtOp) {
    let (mut owner, history, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    let c = op_at(ADMIN, &sid, t + 11, companion(&ch, &p, &id(POSTER)));
    owner.ingest_remote(&[p.clone(), c.clone()]);
    (owner, history, t, p, c)
}

#[test]
fn a_companion_binds_the_author_of_its_own_pin() {
    let (owner, _, _, _, c) = pinned();
    let ch = general(&owner);
    assert!(folded(&owner, &c), "the pinner's companion was not folded");
    assert_eq!(owner.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
    assert_eq!(owner.pin_author(&ch, MID), Some(id(ADMIN)), "the companion moved the pinner");
}

#[test]
fn a_companion_from_anyone_but_the_pinner_is_refused() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    owner.ingest_remote(std::slice::from_ref(&p));
    let by_owner = op_at(OWNER, &sid, t + 11, companion(&ch, &p, &id(POSTER)));
    assert!(!owner.op_allowed(&by_owner), "the owner bound the author of the admin's pin");
    owner.ingest_remote(std::slice::from_ref(&by_owner));
    assert!(!folded(&owner, &by_owner));
    assert_eq!(owner.pin_post_author(&ch, MID), None);
}

#[test]
fn a_second_companion_for_one_pin_is_refused() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let swap = op_at(ADMIN, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    assert!(!owner.op_allowed(&swap), "a second companion swapped the author under a live pin");
    owner.ingest_remote(std::slice::from_ref(&swap));
    assert!(!folded(&owner, &swap));
    assert_eq!(owner.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
}

#[test]
fn a_companion_naming_another_pin_or_no_pin_is_refused() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    let early = op_at(ADMIN, &sid, t + 9, P::ChannelRenamed { channel_id: ch.clone(), new_name: "x".into() });
    let none = op_at(ADMIN, &sid, t + 9, companion(&ch, &p, &id(POSTER)));
    assert!(!owner.op_allowed(&none), "a companion with no pin was allowed");
    owner.ingest_remote(std::slice::from_ref(&p));
    let wrong = op_at(ADMIN, &sid, t + 11, companion(&ch, &early, &id(POSTER)));
    assert!(!owner.op_allowed(&wrong), "a companion naming another clock than the pin was allowed");
}

#[test]
fn a_companion_with_a_malformed_author_or_id_is_refused() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    owner.ingest_remote(std::slice::from_ref(&p));
    for author in ["", "short", &format!("{}:x", id(POSTER)), &"A".repeat(65)] {
        let c = op_at(ADMIN, &sid, t + 11, companion(&ch, &p, author));
        assert!(!owner.op_allowed(&c), "author {author:?} was allowed");
    }
    let bad_mid = op_at(ADMIN, &sid, t + 11, P::PinnedPostAuthor { channel_id: ch.clone(), message_id: "a:b".into(), pin: p.hlc.clone(), author: id(POSTER) });
    assert!(!owner.op_allowed(&bad_mid));
}

/// Condition 4(d): an unpin, or a re-pin by anyone, ends the old companion; a late copy
/// of it binds nothing.
#[test]
fn an_unpin_or_a_repin_kills_the_companion() {
    // A re-pin by another pinner, by the same pinner, and an unpin: each ends the author.
    for (who, payload) in [(OWNER, pin as fn(&str) -> P), (ADMIN, pin), (ADMIN, unpin)] {
        let (mut s, _, t, p, _) = pinned();
        let (sid, ch) = (s.server_id.clone(), general(&s));
        assert_eq!(s.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "precondition: bound");
        s.ingest_remote(&[op_at(who, &sid, t + 20, payload(&ch))]);
        assert_eq!(s.pin_post_author(&ch, MID), None, "a later write of the pin by {who} kept the old author");
        let late = op_at(ADMIN, &sid, t + 21, companion(&ch, &p, &id(POSTER)));
        assert!(!s.op_allowed(&late), "the old pin's companion bound the pin after a write by {who}");
    }
}

/// Condition 4(c): the companion arriving before its pin, after it, in one batch or in
/// reverse, folds to the same state everywhere.
#[test]
fn two_replicas_agree_on_a_companion_in_any_order() {
    let (owner, history, t, p, c) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let repin = op_at(OWNER, &sid, t + 30, pin(&ch));
    let late = op_at(ADMIN, &sid, t + 31, companion(&ch, &p, &id(OTHER)));
    let all = [p, c, repin, late.clone()];
    let replica = |tag: u8, order: &[CrdtOp], batch: bool| {
        let mut s = joiner(&sid, tag);
        s.ingest_remote(&history);
        if batch {
            s.ingest_remote(order);
        } else {
            for op in order {
                s.ingest_remote(std::slice::from_ref(op));
            }
        }
        s
    };
    let mut rev = all.to_vec();
    rev.reverse();
    let two = [all[0].clone(), all[1].clone()];
    let swapped = [all[1].clone(), all[0].clone()];
    let (a, b) = (replica(7, &two, false), replica(8, &swapped, false));
    assert_eq!(a.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
    assert_eq!(b.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "a companion that came before its pin was lost");
    assert_eq!(a.pinned_post_author, b.pinned_post_author);
    let (x, y, z) = (replica(9, &all, false), replica(10, &rev, false), replica(11, &rev, true));
    for s in [&x, &y, &z] {
        assert_eq!(s.pin_post_author(&ch, MID), None, "the companion of a replaced pin bound the new one");
        assert!(!folded(s, &late));
        assert_eq!(s.pinned_post_author, x.pinned_post_author);
        assert_eq!(s.pinned_by, x.pinned_by);
    }
}

#[test]
fn a_removed_channel_or_server_takes_its_post_authors() {
    let (mut owner, _, t, _, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    assert!(owner.pin_post_author(&ch, MID).is_some(), "precondition: bound");
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 20, P::ChannelRemoved { channel_id: ch.clone() })]);
    assert!(!owner.pinned_post_author.contains_key(&ch));
    let (mut owner, _, t, _, _) = pinned();
    let sid = owner.server_id.clone();
    assert!(!owner.pinned_post_author.is_empty(), "precondition: bound");
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 20, P::ServerDeleted { deleted_at: (t + 20) as i64 })]);
    assert!(owner.pinned_post_author.is_empty());
}

#[test]
fn a_whole_state_keeps_a_post_author_only_beside_its_pin() {
    let (mut owner, _, _, _, _) = pinned();
    let ch = general(&owner);
    let ghost = PostAuthor { author: id(OTHER), at: owner.op_log.last().unwrap().hlc.clone() };
    owner.pinned_post_author.entry(ch.clone()).or_default().insert("ffffffffffffffffffffffffffffffff".into(), ghost.clone());
    owner.pinned_post_author.entry("nochannel".into()).or_default().insert(MID.into(), ghost);
    owner.retain_foldable_pins();
    assert_eq!(owner.pinned_post_author.len(), 1);
    assert_eq!(owner.pinned_post_author[&ch].len(), 1);
    assert_eq!(owner.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
}

#[test]
fn a_pin_put_back_carries_rs_post_author() {
    let (r, _, t, _, _) = pinned();
    let (sid, ch) = (r.server_id.clone(), general(&r));
    let mut now = r.clone();
    now.ingest_remote(&[op_at(OWNER, &sid, t + 20, pin(&ch))]);
    assert_eq!(now.pin_post_author(&ch, MID), None);
    assert!(now.put_pin_back(&ch, MID, &r));
    assert_eq!(now.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "R's author did not come back with R's pin");
    let mut back = r.clone();
    let mut bare = r.clone();
    bare.pinned_post_author.clear();
    assert!(back.put_pin_back(&ch, MID, &bare));
    assert_eq!(back.pin_post_author(&ch, MID), None, "an author R lacks stayed after the put-back");
}

/// Condition 4(b): an owner checkpoint carrying the field still reads whole and verifies,
/// and a build without the field (any unknown state field) loads the state.
#[test]
fn a_checkpoint_carrying_post_authors_reads_whole_where_the_field_is_unknown() {
    let (mut owner, _, _, _, _) = pinned();
    let covers = owner.checkpoint_covers();
    let json = owner.checkpoint_json(&id(OWNER), &[], crate::crdt::hlc::wall_clock_ms()).unwrap();
    assert!(json.contains("pinned_post_author"), "the checkpoint does not carry the post authors");
    let cp = owner.author_checkpoint(P::ServerCheckpoint { state: json.clone(), covers }).expect("the owner's checkpoint").0;
    let wire = serde_json::to_string(&cp).unwrap();
    let crate::crdt::operations::ReadOp::Op(read) = crate::crdt::operations::read_op(&wire) else { panic!("the checkpoint did not read whole") };
    assert!(read.verify_author().is_ok(), "the checkpoint's signature broke");
    // What an older build sees: a state with a field it does not know.
    let mut v: serde_json::Value = serde_json::from_str(&json).unwrap();
    v["a_field_from_a_later_build"] = serde_json::json!({ "x": 1 });
    let old: ServerState = serde_json::from_value(v).expect("an unknown state field broke the load");
    assert_eq!(old.get_pinned_messages(&general(&owner)), vec![MID.to_string()]);
}

/// Condition 4(a): a replica that keeps the companion UNREAD (as a 0.14 build does, in
/// `crdt_resync`) and one that folded it compare equal on the salted range digest: nothing
/// is handed over either way, so no paging or whole-log fetch follows.
#[test]
fn a_companion_kept_unread_digests_like_one_folded() {
    use crate::crdt::digest::{self, KeptRef};
    let (owner, history, _, p, c) = pinned();
    let sid = owner.server_id.clone();
    let mut new = joiner(&sid, 7);
    new.ingest_remote(&history);
    new.ingest_remote(&[p.clone(), c.clone()]);
    let mut old = joiner(&sid, 8);
    old.ingest_remote(&history);
    old.ingest_remote(std::slice::from_ref(&p));
    let raw = serde_json::to_string(&c).unwrap();
    let kept = [KeptRef { author: &c.author, hlc: &c.hlc, raw: &raw }];
    let (ours, theirs) = (digest::entries(&new, &[], None), digest::entries(&old, &kept, None));
    for (asker, answerer) in [(&ours, &theirs), (&theirs, &ours)] {
        let ask = digest::first_ask(asker, 1, digest::new_salt(), None, None);
        let (send, reply) = digest::answer(answerer, &ask).expect("an honest ask");
        assert!(send.is_empty(), "the replicas differ on the companion: {} items handed over", send.len());
        assert!(reply.groups.is_empty(), "a range was split for a second round");
    }
    // Control: without the kept copy the old replica does differ.
    let bare = digest::entries(&old, &[], None);
    let ask = digest::first_ask(&bare, 1, digest::new_salt(), None, None);
    assert!(!digest::answer(&ours, &ask).unwrap().0.is_empty(), "control: a missing companion went unnoticed");
}

fn checkpoint(owner: &mut ServerState) -> CrdtOp {
    let covers = owner.checkpoint_covers();
    let json = owner.checkpoint_json(&id(OWNER), &[], crate::crdt::hlc::wall_clock_ms()).unwrap();
    owner.author_checkpoint(P::ServerCheckpoint { state: json, covers }).expect("the owner's checkpoint becomes its base").0
}

/// On a checkpoint base, a companion of a pin the base replaced, or one the base already
/// holds, is decided at the door; a companion of the base's own unbound pin folds on top.
#[test]
fn a_base_decides_a_companion_of_a_replaced_or_bound_pin() {
    // The owner folds `made`, checkpoints, and a joiner rebases on that checkpoint.
    let based = |made: &dyn Fn(&str, &str, u64) -> Vec<CrdtOp>| {
        let (mut owner, history, t) = staffed();
        let (sid, ch) = (owner.server_id.clone(), general(&owner));
        let ops = made(&sid, &ch, t);
        owner.ingest_remote(&ops);
        let cp = checkpoint(&mut owner);
        let mut after = joiner(&sid, 8);
        after.ingest_remote(&history.iter().chain(&ops).cloned().collect::<Vec<_>>());
        after.ingest_remote(std::slice::from_ref(&cp));
        assert!(after.base.is_some(), "precondition: the checkpoint is the base");
        (after, ops, ch)
    };
    let judge = |s: &ServerState, op: &CrdtOp| s.base.as_ref().unwrap().judge().dominates(op, true);
    let (mut after, ops, ch) = based(&|sid, ch, t| {
        let p = op_at(ADMIN, sid, t + 10, pin(ch));
        let old = op_at(ADMIN, sid, t + 11, companion(ch, &p, &id(POSTER)));
        let re = op_at(ADMIN, sid, t + 12, pin(ch));
        vec![p, old, re]
    });
    let (old, re) = (&ops[1], &ops[2]);
    let fresh = op_at(ADMIN, &after.server_id.clone(), re.hlc.physical_ms + 1, companion(&ch, re, &id(POSTER)));
    assert!(judge(&after, old), "a companion of a pin the base replaced folded on top");
    assert!(!judge(&after, &fresh), "the base's unbound pin refused its own companion at the door");
    after.ingest_remote(std::slice::from_ref(&fresh));
    assert_eq!(after.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
    let (bound, ops, _) = based(&|sid, ch, t| {
        let p = op_at(ADMIN, sid, t + 10, pin(ch));
        let c = op_at(ADMIN, sid, t + 11, companion(ch, &p, &id(POSTER)));
        vec![p, c]
    });
    assert!(judge(&bound, &ops[1]), "a companion the base already holds folded again");
}

/// The apply layer judges a companion by itself too (an op reaching `apply_op` past no
/// fold): only the pinner's companion of the pin that stands binds, and only once.
#[test]
fn the_apply_layer_binds_only_the_pinners_companion_of_the_standing_pin() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    owner.ingest_remote(std::slice::from_ref(&p));
    let mut raw = owner.clone();
    raw.apply_op(&op_at(OWNER, &sid, t + 11, companion(&ch, &p, &id(OTHER)))).unwrap();
    assert_eq!(raw.pin_post_author(&ch, MID), None, "the apply layer bound another member's companion");
    raw.apply_op(&op_at(ADMIN, &sid, t + 12, companion(&ch, &p, &id(POSTER)))).unwrap();
    assert_eq!(raw.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
    raw.apply_op(&op_at(ADMIN, &sid, t + 13, companion(&ch, &p, &id(OTHER)))).unwrap();
    assert_eq!(raw.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "the apply layer swapped a bound author");
}

// ---- companion review (Nov 24) ----

/// Review 3: a legacy server applies ops in arrival order, so a companion there binds
/// nothing: two companions of one pin cannot leave replicas on different authors.
#[test]
fn review_two_companions_of_one_pin_converge_on_a_legacy_server() {
    let (mut legacy, _) = crate::crdt::testkeys::owned_state("s-legacy", "Old", OWNER);
    let sid = legacy.server_id.clone();
    let ch = legacy.channels.keys().next().unwrap().clone();
    let p = legacy.create_op(pin(&ch));
    legacy.apply_op(&p).unwrap();
    assert_eq!(legacy.pin_author(&ch, MID), Some(id(OWNER)), "precondition: pinned");
    let ms = p.hlc.physical_ms;
    let a = op_at(OWNER, &sid, ms + 1, companion(&ch, &p, &id(POSTER)));
    let b = op_at(OWNER, &sid, ms + 2, companion(&ch, &p, &id(OTHER)));
    let (mut r1, mut r2) = (legacy.clone(), legacy.clone());
    r1.ingest_remote(std::slice::from_ref(&a));
    r1.ingest_remote(std::slice::from_ref(&b));
    r2.ingest_remote(std::slice::from_ref(&b));
    r2.ingest_remote(std::slice::from_ref(&a));
    assert_eq!(r1.pin_post_author(&ch, MID), r2.pin_post_author(&ch, MID), "two legacy replicas bound different authors to one pin");
    assert_eq!(r1.pin_post_author(&ch, MID), None, "a legacy server bound a post author");
    // Our own replica mints none there either.
    assert!(legacy.author_checked(companion(&ch, &p, &id(POSTER))).is_none(), "a companion was authored on a legacy server");
}

/// Review 2, unit layer (the harness test of the same name runs the node paths): a
/// companion 0.15 refuses (not the pinner's) is kept as a served row, so a 0.14 replica
/// keeping it unread digests the same.
#[test]
fn review_a_refused_companion_kept_unread_digests_like_one_refused() {
    use crate::crdt::digest::{self, KeptRef};
    let (owner, history, t, p, c) = pinned();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let bogus = op_at(OWNER, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    let mut new = joiner(&sid, 7);
    new.ingest_remote(&history);
    new.ingest_remote(&[p.clone(), c.clone()]);
    new.ingest_remote(std::slice::from_ref(&bogus));
    assert!(!folded(&new, &bogus), "precondition: 0.15 refuses it");
    let mut old = joiner(&sid, 8);
    old.ingest_remote(&history);
    old.ingest_remote(std::slice::from_ref(&p));
    let (rc, rb) = (serde_json::to_string(&c).unwrap(), serde_json::to_string(&bogus).unwrap());
    let kept = [KeptRef { author: &c.author, hlc: &c.hlc, raw: &rc }, KeptRef { author: &bogus.author, hlc: &bogus.hlc, raw: &rb }];
    let (ours, theirs) = (digest::entries(&new, &[], None), digest::entries(&old, &kept, None));
    for (asker, answerer) in [(&ours, &theirs), (&theirs, &ours)] {
        let ask = digest::first_ask(asker, 1, digest::new_salt(), None, None);
        let (send, reply) = digest::answer(answerer, &ask).expect("an honest ask");
        assert!(send.is_empty() && reply.groups.is_empty(), "a refused companion kept unread differs on every round: {} sent, {} groups", send.len(), reply.groups.len());
    }
    // A restart from the stored rows keeps it the same way, without folding again.
    let rows: Vec<(CrdtOp, Option<u64>)> =
        new.op_log.iter().map(|o| (o.clone(), None)).chain(new.stored.iter().map(|(o, k)| (o.clone(), k.parked_until()))).collect();
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&new.lean_snapshot()).unwrap()).unwrap();
    back.set_hlc(Hlc::new(id(7)));
    assert!(!back.restore_op_log(rows).refolded, "a kept refused companion folds the state again at every start");
    assert!(unfit_row(&back, &bogus), "the restart lost the refused companion's row");
    let _ = back.rebuild_now();
    assert!(!folded(&back, &bogus), "the refused companion folded after a rebuild");
    assert_eq!(back.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
    let again = digest::entries(&back, &[], None);
    let ask = digest::first_ask(&theirs, 1, digest::new_salt(), None, None);
    assert!(digest::answer(&again, &ask).unwrap().0.is_empty(), "a restart lost the refused companion's row");
}

/// Review 1: the companion's authority is judged at its own fold point, as the pin's is.
#[test]
fn review_a_demoted_pinners_companion_binds_nothing() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    let demote = op_at(OWNER, &sid, t + 11, P::RoleChanged { peer_id: id(ADMIN), role: MemberRole::Member, priority: 3 });
    let c = op_at(ADMIN, &sid, t + 12, companion(&ch, &p, &id(POSTER)));
    owner.ingest_remote(&[p.clone(), demote.clone(), c.clone()]);
    assert_eq!(owner.pin_post_author(&ch, MID), None, "a demoted pinner bound the author");
    assert!(unfit_row(&owner, &c), "a still-member's refused companion was not kept as a row");
    // The demotion arriving after the companion folded: the rebuild refuses it at its point.
    let (mut late, _, _) = staffed_as(&owner);
    late.ingest_remote(&[p, c.clone()]);
    assert_eq!(late.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "precondition: bound before the demotion is heard");
    late.ingest_remote(std::slice::from_ref(&demote));
    assert_eq!(late.pin_post_author(&ch, MID), None, "a late demotion left the pinner's author bound");
    assert!(unfit_row(&late, &c), "the rebuild dropped the refused companion instead of keeping it as a row");
    // Control: the same companion before the demotion binds.
    let (mut control, _, t) = staffed();
    let (sid, ch) = (control.server_id.clone(), general(&control));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    let c = op_at(ADMIN, &sid, t + 11, companion(&ch, &p, &id(POSTER)));
    let demote = op_at(OWNER, &sid, t + 12, P::RoleChanged { peer_id: id(ADMIN), role: MemberRole::Member, priority: 3 });
    control.ingest_remote(&[p, c, demote]);
    assert_eq!(control.pin_post_author(&ch, MID), Some(id(POSTER).as_str()), "control: a companion before the demotion");
}

/// A companion is kept as a row only from a member at its point: a 0.14 replica keeps
/// nothing from anyone else, so neither does this one.
#[test]
fn a_companion_from_a_member_removed_before_it_is_not_kept() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let kick = op_at(OWNER, &sid, t + 12, P::MemberRemoved { peer_id: id(ADMIN), seen: None });
    owner.ingest_remote(std::slice::from_ref(&kick));
    assert!(!owner.is_member(&id(ADMIN)), "precondition: removed");
    let after = op_at(ADMIN, &sid, t + 13, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&after));
    assert!(!unfit_row(&owner, &after), "a former member's companion was kept as a row");
    // Control: a member's refused companion is.
    let other = op_at(OWNER, &sid, t + 14, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&other));
    assert!(unfit_row(&owner, &other));
}

/// Review 2's bound: refused companions kept as served rows stay within what a 0.14
/// replica keeps unread, the author holding the most giving up its oldest first.
#[test]
fn refused_companions_kept_as_rows_are_bounded_and_fair_per_author() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let unfit = |s: &ServerState, tag: u8| s.stored.iter().filter(|(o, k)| *k == crate::crdt::fold::RowKind::Unfit && o.author == id(tag)).count();
    // The owner's single refused companion, then a flood from the admin.
    let lone = op_at(OWNER, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&lone));
    let flood: Vec<CrdtOp> = (0..40u64).map(|i| op_at(ADMIN, &sid, t + 20 + i, companion(&ch, &p, &id(OTHER)))).collect();
    // What the store holds, from each ingest's delta.
    let mut db: HashMap<(String, HlcTimestamp), Option<u64>> = HashMap::new();
    for op in &flood {
        let out = owner.ingest_remote(std::slice::from_ref(op));
        for (o, mark) in out.rows {
            db.insert((o.author, o.hlc), mark);
        }
        for key in out.dropped {
            db.remove(&key);
        }
    }
    let marked = db.values().filter(|m| **m == Some(crate::crdt::fold::UNFIT_MARK)).count();
    assert_eq!(marked, unfit(&owner, ADMIN), "the store keeps refused companions the bound gave up");
    let cap = crate::crdt::fold::UNFIT_OPS;
    assert!(cap < 40, "precondition: the flood is over the bound");
    assert_eq!(unfit(&owner, OWNER), 1, "a flood by one author evicted another's kept companion");
    assert_eq!(unfit(&owner, ADMIN) + 1, cap, "the kept companions are not held at the bound");
    assert!(
        !owner.stored.iter().any(|(o, _)| o.hlc == flood[0].hlc) && owner.stored.iter().any(|(o, _)| o.hlc == flood[39].hlc),
        "the flooder did not give up its oldest first",
    );
    // A rebuild keeps the same set.
    let before: Vec<HlcTimestamp> = owner.stored.iter().filter(|(_, k)| *k == crate::crdt::fold::RowKind::Unfit).map(|(o, _)| o.hlc.clone()).collect();
    let _ = owner.rebuild_now();
    let after: Vec<HlcTimestamp> = owner.stored.iter().filter(|(_, k)| *k == crate::crdt::fold::RowKind::Unfit).map(|(o, _)| o.hlc.clone()).collect();
    assert_eq!(before.len(), after.len());
    assert!(before.iter().all(|h| after.contains(h)), "a rebuild kept another set of refused companions");
    // A replica hearing it all in one batch behind a later op (so it rebuilds) keeps the same set.
    let (mut other, _, _) = staffed_as(&owner);
    other.ingest_remote(&[op_at(OWNER, &sid, t + 200, P::ChannelRenamed { channel_id: ch.clone(), new_name: "later".into() })]);
    let mut batch = flood.clone();
    batch.reverse();
    batch.extend([p.clone(), c_of(&owner), lone]);
    assert!(other.ingest_remote(&batch).rebuilt, "precondition: the batch is folded by a rebuild");
    let theirs: Vec<HlcTimestamp> = other.stored.iter().filter(|(o, k)| *k == crate::crdt::fold::RowKind::Unfit && o.author == id(ADMIN)).map(|(o, _)| o.hlc.clone()).collect();
    assert_eq!(theirs.len(), unfit(&owner, ADMIN), "a batch kept more refused companions than the bound");
    assert!(theirs.iter().all(|h| after.contains(h)), "two replicas kept different refused companions");
    // A companion larger than a 0.14 replica keeps is not kept either.
    let big = op_at(OWNER, &sid, t + 90, companion(&ch, &p, &"a".repeat(crate::node::crdt_resync::KEPT_OP_BYTES)));
    owner.ingest_remote(std::slice::from_ref(&big));
    assert!(!unfit_row(&owner, &big), "an op past 0.14's size bound was kept");
}

/// The pinner's companion `pinned` folded into `s`.
fn c_of(s: &ServerState) -> CrdtOp {
    s.op_log.iter().find(|o| matches!(o.payload, P::PinnedPostAuthor { .. })).cloned().expect("a folded companion")
}

/// The byte bound of refused companions kept as rows: past it the heaviest author gives up
/// its oldest first.
#[test]
fn refused_companions_kept_as_rows_stay_within_their_byte_bound() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let big: Vec<CrdtOp> = (0..10u64).map(|i| op_at(OWNER, &sid, t + 20 + i, companion(&ch, &p, &"a".repeat(60_000)))).collect();
    for op in &big {
        owner.ingest_remote(std::slice::from_ref(op));
    }
    let kept: Vec<&CrdtOp> = owner.stored.iter().filter(|(_, k)| *k == crate::crdt::fold::RowKind::Unfit).map(|(o, _)| o).collect();
    let bytes: usize = kept.iter().map(|o| serde_json::to_string(o).unwrap().len()).sum();
    assert!(bytes <= crate::crdt::fold::UNFIT_BYTES, "{bytes} bytes of refused companions kept");
    assert!(!kept.is_empty() && kept.len() < big.len());
    assert!(kept.iter().any(|o| o.hlc == big[9].hlc) && !kept.iter().any(|o| o.hlc == big[0].hlc), "the oldest did not go first");
}

/// Session A's fair-eviction condition: at a full bound the flooding author gives up its
/// own oldest row, never an honest author's, even one that arrives last and is oldest.
#[test]
fn a_flood_at_the_unfit_bound_never_evicts_an_honest_authors_row() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let unfit = |s: &ServerState, tag: u8| s.stored.iter().filter(|(o, k)| *k == crate::crdt::fold::RowKind::Unfit && o.author == id(tag)).count();
    let cap = crate::crdt::fold::UNFIT_OPS;
    let flood: Vec<CrdtOp> = (0..cap as u64).map(|i| op_at(ADMIN, &sid, t + 40 + i, companion(&ch, &p, &id(OTHER)))).collect();
    for op in &flood {
        owner.ingest_remote(std::slice::from_ref(op));
    }
    assert_eq!(unfit(&owner, ADMIN), cap, "precondition: the flood fills the bound");
    // Dated before every flooded row, so the oldest row of all is the honest one.
    let honest = op_at(OWNER, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    let out = owner.ingest_remote(std::slice::from_ref(&honest));
    assert!(unfit_row(&owner, &honest), "the honest author's row was evicted at a full bound");
    assert!(out.rows.iter().any(|(o, _)| o.hlc == honest.hlc), "the honest row never reached the store");
    assert_eq!(unfit(&owner, ADMIN), cap - 1);
    assert!(!owner.stored.iter().any(|(o, _)| o.hlc == flood[0].hlc), "the flooder did not give up its oldest");
    // The flood goes on: still only the flooder pays.
    let more = op_at(ADMIN, &sid, t + 40 + cap as u64, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&more));
    assert!(unfit_row(&owner, &honest) && unfit_row(&owner, &more));
    assert!(!owner.stored.iter().any(|(o, _)| o.hlc == flood[1].hlc));
    let _ = owner.rebuild_now();
    assert!(unfit_row(&owner, &honest), "a rebuild evicted the honest row");
    // A replica folding everything in one rebuild keeps it too.
    let (mut other, _, _) = staffed_as(&owner);
    other.ingest_remote(&[op_at(OWNER, &sid, t + 300, P::ChannelRenamed { channel_id: ch.clone(), new_name: "later".into() })]);
    let mut batch = flood.clone();
    batch.extend([more, honest.clone(), p.clone(), c_of(&owner)]);
    assert!(other.ingest_remote(&batch).rebuilt, "precondition: the batch is folded by a rebuild");
    assert!(unfit_row(&other, &honest), "a batch fold evicted the honest row");
    assert_eq!(unfit(&other, ADMIN), cap - 1);

    // By bytes (the owner floods here: the admin's op share holds few rows this big):
    // the flooder's big rows go, the other author's small, older one stays.
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let small = op_at(ADMIN, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&small));
    let big: Vec<CrdtOp> = (0..10u64).map(|i| op_at(OWNER, &sid, t + 40 + i, companion(&ch, &p, &"a".repeat(60_000)))).collect();
    for op in &big {
        owner.ingest_remote(std::slice::from_ref(op));
    }
    assert!(unfit_row(&owner, &big[9]) && big.len() < cap && unfit(&owner, OWNER) < big.len(), "precondition: the byte bound gave rows up");
    assert!(unfit_row(&owner, &small), "a byte flood evicted another author's row");
    assert!(!owner.stored.iter().any(|(o, _)| o.hlc == big[0].hlc));
}

/// A kept refused companion is judged at its own point, which nothing after it changes:
/// an op folding after every such row rebuilds nothing, so a member's refused companions
/// cannot turn each later admission or pin into a refold of the whole log.
#[test]
fn a_kept_refused_companion_rebuilds_nothing_for_a_later_op() {
    let (mut owner, _, t, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let junk = op_at(ADMIN, &sid, t + 12, companion(&ch, &p, &id(OTHER)));
    owner.ingest_remote(std::slice::from_ref(&junk));
    assert!(unfit_row(&owner, &junk), "precondition: a kept refused companion");
    let ask = JoinAsk::sign(&sid, 1, &keys(OTHER).0);
    let add = op_at(OWNER, &sid, t + 20, P::MemberAdded { peer_id: id(OTHER), display_name: "o".into(), follow: None, ask: Some(ask) });
    let out = owner.ingest_remote(std::slice::from_ref(&add));
    assert!(folded(&owner, &add));
    assert!(!out.rebuilt, "a kept refused companion made a later admission refold the log");
    let unpinned = op_at(ADMIN, &sid, t + 21, unpin(&ch));
    let repin = op_at(ADMIN, &sid, t + 22, pin(&ch));
    for op in [unpinned, repin] {
        let out = owner.ingest_remote(std::slice::from_ref(&op));
        assert!(folded(&owner, &op));
        assert!(!out.rebuilt, "a kept refused companion made a later pin refold the log");
    }
    assert!(unfit_row(&owner, &junk));
}

/// `cap_unfit` as the review round wrote it (one author's oldest per pass over every row):
/// the rows it keeps, by (author, clock).
fn capped_by_reference(rows: &[(String, HlcTimestamp, usize)]) -> HashSet<(String, HlcTimestamp)> {
    let mut rows: Vec<&(String, HlcTimestamp, usize)> = rows.iter().collect();
    loop {
        let by_count = rows.len() > crate::crdt::fold::UNFIT_OPS;
        if !by_count && rows.iter().map(|r| r.2).sum::<usize>() <= crate::crdt::fold::UNFIT_BYTES {
            break;
        }
        let mut shares: HashMap<&str, (usize, usize)> = HashMap::new();
        for r in &rows {
            let share = shares.entry(r.0.as_str()).or_default();
            share.0 += 1;
            share.1 += r.2;
        }
        let weight = |&(n, bytes): &(usize, usize)| if by_count { (n, bytes) } else { (bytes, n) };
        let heaviest = shares.into_iter().max_by(|a, b| weight(&a.1).cmp(&weight(&b.1)).then(a.0.cmp(b.0))).map(|(a, _)| a.to_string()).unwrap();
        let at = rows.iter().enumerate().filter(|(_, r)| r.0 == heaviest).min_by(|a, b| a.1 .1.cmp(&b.1 .1)).map(|(j, _)| j).unwrap();
        rows.remove(at);
    }
    rows.into_iter().map(|r| (r.0.clone(), r.1.clone())).collect()
}

/// The bound on kept refused companions gives up exactly what the fair rule says, in
/// time that grows with the rows a rebuild finds, never with their square.
#[test]
fn capping_kept_companions_is_the_fair_rule_and_scales() {
    let (mut owner, _, _, p, _) = pinned();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let unfit_kind = crate::crdt::fold::RowKind::Unfit;
    let row = |author: &str, ms: u64, pad: usize| CrdtOp {
        server_id: sid.clone(),
        hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: author.into() },
        author: author.into(),
        payload: companion(&ch, &p, &"a".repeat(pad)),
        auth: None,
        dev: None,
    };
    let authors = ["a1", "a2", "a3", "a4"];
    let mut seed: u64 = 0x9e37_79b9_7f4a_7c15;
    let mut next = |m: u64| {
        seed = seed.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1_442_695_040_888_963_407);
        (seed >> 33) % m
    };
    let others: Vec<_> = owner.stored.iter().filter(|(_, k)| *k != unfit_kind).cloned().collect();
    for round in 0..60 {
        let n = next(48) as usize;
        let mut ops = Vec::new();
        for j in 0..n {
            let author = authors[next(if round % 3 == 0 { 2 } else { 4 }) as usize];
            let pad = if next(4) == 0 { 20_000 + next(40_000) as usize } else { next(200) as usize };
            ops.push(row(author, 1_000 + next(10_000) * 64 + j as u64, pad));
        }
        let want = capped_by_reference(&ops.iter().map(|o| (o.author.clone(), o.hlc.clone(), serde_json::to_string(o).unwrap().len())).collect::<Vec<_>>());
        owner.stored = others.clone();
        owner.stored.extend(ops.into_iter().map(|o| (o, unfit_kind)));
        let gone = owner.cap_unfit();
        let kept: HashSet<(String, HlcTimestamp)> = owner.stored.iter().filter(|(_, k)| *k == unfit_kind).map(|(o, _)| (o.author.clone(), o.hlc.clone())).collect();
        assert_eq!(kept, want, "round {round}: the bound kept another set than the fair rule");
        assert_eq!(gone.len() + kept.len(), n);
        assert_eq!(owner.stored.len(), others.len() + kept.len(), "round {round}: a row of another kind was touched");
    }
    // A rebuild can find far more refused companions than the bound keeps (a batch).
    let many = 30_000u64;
    owner.stored = others.clone();
    owner.stored.extend((0..many).map(|i| (row(authors[(i % 3) as usize], 1_000 + i, 8), unfit_kind)));
    let started = std::time::Instant::now();
    let gone = owner.cap_unfit();
    let took = started.elapsed();
    assert_eq!(gone.len() as u64 + crate::crdt::fold::UNFIT_OPS as u64, many);
    assert!(took < std::time::Duration::from_secs(10), "capping {many} rows took {took:?}");
}

/// The first op of a tail batch that can let others in decides whether kept rows are
/// judged again: a companion that came before its pin is applied even when a later op
/// rides the same batch as the pin.
#[test]
fn a_companion_before_its_pin_is_applied_when_a_batch_brings_the_pin_and_more() {
    let (mut owner, _, t) = staffed();
    let (sid, ch) = (owner.server_id.clone(), general(&owner));
    let p = op_at(ADMIN, &sid, t + 10, pin(&ch));
    let c = op_at(ADMIN, &sid, t + 11, companion(&ch, &p, &id(POSTER)));
    owner.ingest_remote(std::slice::from_ref(&c));
    assert!(unfit_row(&owner, &c), "precondition: the companion waits as a kept row");
    let ask = JoinAsk::sign(&sid, 1, &keys(OTHER).0);
    let add = op_at(OWNER, &sid, t + 50, P::MemberAdded { peer_id: id(OTHER), display_name: "o".into(), follow: None, ask: Some(ask) });
    owner.ingest_remote(&[p.clone(), add.clone()]);
    assert!(folded(&owner, &p) && folded(&owner, &add));
    assert!(folded(&owner, &c), "a companion before its pin stayed unapplied behind a later op of the batch");
    assert_eq!(owner.pin_post_author(&ch, MID), Some(id(POSTER).as_str()));
}

/// A 0.14.3 replica (no rules tag on its print, no pinners) saved in the middle of an F5
/// part A hold, restored as `swarm::load_server_states` does: the state, its
/// `floor_pending` row, its op rows.
fn upgraded_mid_hold(saved: &ServerState, row: Option<String>, tag: u8, device: u8) -> (ServerState, bool) {
    use crate::crdt::hold::tests::view_after;
    let mut old = saved.lean_snapshot();
    old.pinned_by.clear();
    let tagged = saved.current_print();
    old.retained_print = Some(tagged.split_once('/').map(|(_, rest)| rest.to_string()).expect("a tagged print"));
    let rows: Vec<(CrdtOp, Option<u64>)> = saved
        .op_log
        .iter()
        .map(|o| (o.clone(), None))
        .chain(saved.stored.iter().map(|(o, k)| (o.clone(), k.parked_until())))
        .collect();
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&old).unwrap()).unwrap();
    let (kp, master, pk) = keys(tag);
    back.set_hlc(Hlc::for_device(master, &keys(device).1));
    back.set_signer(kp, pk);
    back.set_device_signer(keys(device).0);
    back.authority = view_after(false);
    back.recovery = row.and_then(|j| crate::crdt::hold::Recovery::from_json(&j)).map(std::sync::Arc::new);
    let refolded = back.restore_op_log(rows).refolded;
    (back, refolded)
}

/// T5b x F5 (session A's open step): a replica saved mid-hold upgrades, refolds once under
/// `FOLD_RULES` 2, and the refold neither ends nor narrows the hold: the dropped phone's
/// kept ops (its admissions, role grant, pin and join lock) still fold, the door stays,
/// and the owner's own replica still owes the settling.
#[test]
fn a_replica_saved_mid_f5_hold_refolds_once_and_still_holds() {
    use crate::crdt::hold::tests::{baseless_replica, baseless_world, view_after, LAPTOP, MEMBER, MEMBER_PHONE, MOD, OWNER as H_OWNER, PHONE, STRANGER};
    let (mut owner, mut log) = baseless_world();
    let sid = owner.server_id.clone();
    let ch = owner.channels.keys().next().cloned().expect("a channel");
    let nonce = owner.founding_nonce().expect("a self-certifying founding");
    let lock = crate::node::join_lock::mint_owner_base(&sid, 1, &keys(H_OWNER).0, Some(&nonce), &keys(PHONE).0).expect("a lock");
    let door = Some(crate::crdt::operations::JoinSecret(hex::encode(lock.door.as_slice())));
    log.push(owner.author_checked(P::JoinLock { link: lock.link.clone(), door, grants: Default::default() }).expect("the phone makes the lock"));
    log.push(owner.author_checked(P::MessagePinned { channel_id: ch.clone(), message_id: "m1".into() }).expect("the phone pins"));
    let door_of = |s: &ServerState| s.join_lock.newest_door_id().map(|(n, d)| (n, d.to_string()));

    let mut m = baseless_replica(&log, MEMBER, MEMBER_PHONE, true);
    m.authority = view_after(false);
    let _ = m.rebuild_now();
    let held = m.recovery.clone().expect("precondition: part A's hold");
    assert!(held.keeps_fold() && !held.kept.is_empty(), "precondition: a part A hold with kept ops");
    let door = door_of(&m);
    assert!(door.is_some() && m.pin_author(&ch, "m1") == Some(keys(H_OWNER).1), "precondition: the kept door and pin");

    // Dated a minute back, so a hold the restart opened anew cannot pass for the saved one.
    let mut saved = (*held).clone();
    saved.trigger_ms -= 60_000;
    let (back, refolded) = upgraded_mid_hold(&m, saved.to_json(), MEMBER, MEMBER_PHONE);
    assert!(refolded, "the first start under FOLD_RULES 2 folds again");
    let r = back.recovery.clone().expect("the refold ended the hold");
    assert!(r.keeps_fold(), "the refold turned part A's hold into another kind");
    assert_eq!((&r.dropped, &r.kept, r.trigger_ms), (&saved.dropped, &saved.kept, saved.trigger_ms), "the refold replaced the saved hold");
    let folded: HashSet<(String, u64, u32)> = back.op_log.iter().map(|o| (o.author.clone(), o.hlc.physical_ms, o.hlc.counter)).collect();
    assert!(held.kept.keys().all(|k| folded.contains(k)), "a kept op of the dropped phone stopped folding");
    assert_eq!(door_of(&back), door, "the kept door went with the refold");
    assert_eq!(back.pin_author(&ch, "m1"), Some(keys(H_OWNER).1), "the phone's pin lost its pinner");
    for who in [MEMBER, MOD] {
        assert!(back.is_member(&keys(who).1), "the hold no longer seats {who}");
    }
    assert!(back.is_banned(&keys(STRANGER).1), "the moderator's ban went with the refold");
    assert_eq!(back.get_role(&keys(MOD).1), MemberRole::Moderator, "the phone's role grant went with the refold");
    // The first rebuild after the upgrade (any ingest, the next tick) judges the hold's end:
    // nothing decided the dropped phone, so the hold and what it keeps stand.
    let mut next = back.clone();
    let _ = next.rebuild_now();
    assert!(next.recovery.as_ref().is_some_and(|r| r.keeps_fold() && r.trigger_ms == saved.trigger_ms), "the first rebuild after the upgrade ended the hold");
    assert_eq!(door_of(&next), door, "the first rebuild after the upgrade dropped the kept door");
    assert!(next.is_banned(&keys(STRANGER).1) && next.pin_author(&ch, "m1") == Some(keys(H_OWNER).1));
    // The next start, saved by this build: the print stands, no second refold.
    let rows: Vec<(CrdtOp, Option<u64>)> = back.op_log.iter().map(|o| (o.clone(), None)).chain(back.stored.iter().map(|(o, k)| (o.clone(), k.parked_until()))).collect();
    let mut same: ServerState = serde_json::from_str(&serde_json::to_string(&back.lean_snapshot()).unwrap()).unwrap();
    same.set_hlc(Hlc::for_device(keys(MEMBER).1, &keys(MEMBER_PHONE).1));
    same.authority = view_after(false);
    same.recovery = back.recovery.as_ref().and_then(|r| r.to_json()).and_then(|j| crate::crdt::hold::Recovery::from_json(&j)).map(std::sync::Arc::new);
    assert!(!same.restore_op_log(rows).refolded, "once: a state saved under rules 2 stands");
    assert!(same.in_recovery(), "and still holds");

    // The owner's laptop: its own recovery owes the settling, before and after the upgrade.
    let mut laptop = baseless_replica(&log, H_OWNER, LAPTOP, true);
    laptop.authority = view_after(false);
    let _ = laptop.rebuild_now();
    assert!(laptop.settle_owed(&keys(H_OWNER).1), "precondition: the laptop owes its settling");
    let (up, refolded) = upgraded_mid_hold(&laptop, None, H_OWNER, LAPTOP);
    assert!(refolded);
    assert!(up.settle_owed(&keys(H_OWNER).1), "the refold settled a recovery nobody signed");
    let now = crate::crdt::hlc::wall_clock_ms();
    assert!(!up.checkpoint_due(&keys(H_OWNER).1, now + 10 * crate::crdt::fold::CHECKPOINT_MIN_GAP_MS), "the upgraded laptop checkpoints the stepped-back fold");
}
