//! T5b F1: a pin's companion op binds the pinned post's author to that one pin, so a row
//! under a pinned id counts as the pin only when its signature names that author.

use super::*;
use crate::crdt::hlc::Hlc;
use crate::crdt::operations::{CrdtPayload as P, JoinAsk};
use crate::crdt::testkeys::keys;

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
