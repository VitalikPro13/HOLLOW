//! HOL-SEC-260: the element floor a cadence checkpoint advances, the cosmetic count
//! floors its compaction raises, one effective value per base, and the pin and grant
//! bounds. Floors decide late ops; compaction alone never changes an outcome.

use super::*;
use crate::crdt::dominance::element_op;
use crate::crdt::hlc::Hlc;
use crate::crdt::limits;
use crate::crdt::operations::{CrdtPayload as P, JoinAsk};
use crate::crdt::testkeys::keys;

const OWNER: u8 = 1;
const ADMIN: u8 = 2;
const MEMBER: u8 = 3;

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

/// A genesis server with an Admin and a plain member: the owner's replica, its ops so
/// far (founding first) and the founding clock.
fn staffed() -> (ServerState, Vec<CrdtOp>, u64) {
    limits::clear_for_test();
    let (kp, oid, pk) = keys(OWNER);
    let (mut owner, founding) = ServerState::found("S".into(), oid, kp, pk);
    let sid = owner.server_id.clone();
    let t = founding.hlc.physical_ms;
    let ask = |tag| Some(JoinAsk::sign(&sid, 1, &keys(tag).0));
    let ops = vec![
        founding,
        op_at(OWNER, &sid, t + 1, P::MemberAdded { peer_id: id(ADMIN), display_name: "a".into(), follow: None, ask: ask(ADMIN) }),
        op_at(OWNER, &sid, t + 2, P::RoleChanged { peer_id: id(ADMIN), role: MemberRole::Admin, priority: 3 }),
        op_at(OWNER, &sid, t + 3, P::MemberAdded { peer_id: id(MEMBER), display_name: "m".into(), follow: None, ask: ask(MEMBER) }),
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

fn emote(name: &str) -> P {
    P::EmojiAdded { name: name.into(), hash: "b".repeat(64), animated: false }
}

fn sticker(i: usize) -> P {
    P::StickerAdded { hash: format!("{i:064x}"), name: "s".into(), pack: "p".into(), animated: false, w: 1, h: 1 }
}

fn folded(s: &ServerState, op: &CrdtOp) -> bool {
    s.op_log.iter().any(|o| o.author == op.author && o.hlc == op.hlc)
}

/// The owner's cadence checkpoint at `now`: the one writer that advances floors.
fn cadence(owner: &mut ServerState, now: u64) -> CrdtOp {
    owner.author_due_checkpoint(&id(OWNER), &[], now).expect("the cadence checkpoint becomes the base").0
}

/// A settling-shaped checkpoint (no floor advance), with `edit` applied to its state.
fn plain_checkpoint(owner: &mut ServerState, edit: impl FnOnce(&mut ServerState)) -> Option<CrdtOp> {
    let covers = owner.checkpoint_covers();
    let json = owner.checkpoint_json(&id(OWNER), &[], crate::crdt::hlc::wall_clock_ms()).unwrap();
    let mut st: ServerState = serde_json::from_str(&json).unwrap();
    edit(&mut st);
    let state = serde_json::to_string(&st).unwrap();
    owner.author_checkpoint(P::ServerCheckpoint { state, covers }).map(|(op, _)| op)
}

/// A member replica holding `ops` (founding first) and then `cp`.
fn member_on(ops: &[CrdtOp], cp: &CrdtOp) -> ServerState {
    let mut m = joiner(&ops[0].server_id, 9);
    m.ingest_remote(ops);
    m.ingest_remote(std::slice::from_ref(cp));
    assert!(m.base.as_ref().is_some_and(|b| b.hlc == cp.hlc), "precondition: the checkpoint is the member's base");
    m
}

fn withdrawn() -> P {
    let key = crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&[9u8; 32]));
    let (kp, id, _) = keys(5);
    let withdrawal = crate::crdt::operations::JoinWithdrawal::sign("s", 1, &key, &kp).unwrap();
    P::JoinWithdrawn { joiner: id, withdrawal: Box::new(withdrawal) }
}

#[test]
fn element_op_classifies_every_payload() {
    let at = HlcTimestamp::zero("a");
    for (p, want) in [
        (text("c"), true),
        (P::ChannelRemoved { channel_id: "c".into() }, true),
        (P::ChannelLayoutUpdated { layout_json: "[]".into() }, true),
        (pin("c", "m"), true),
        (unpin("c", "m"), true),
        (P::PinnedPostAuthor { channel_id: "c".into(), message_id: "m".into(), pin: at.clone(), author: "a".into() }, true),
        (P::LabelCreated { label_id: "l".into(), name: "l".into(), color: "#fff".into(), access: false }, true),
        (P::LabelAssigned { label_id: "l".into(), peer_id: "p".into() }, true),
        (P::ChannelGrantSet { channel_id: "c".into(), peer_id: "p".into(), expires_at: 1 }, true),
        (P::ChannelGrantRevoked { channel_id: "c".into(), peer_id: "p".into() }, true),
        (emote("ee"), true),
        (P::EmojiRemoved { name: "ee".into() }, true),
        (sticker(1), true),
        (P::StickerRemoved { hash: "h".into() }, true),
        (P::ChannelPublicChanged { channel_id: "c".into(), is_public: false }, true),
        (P::ChannelPublicChanged { channel_id: "c".into(), is_public: true }, false),
        (P::MemberAdded { peer_id: "p".into(), display_name: "p".into(), follow: None, ask: None }, false),
        (P::MemberBanned { peer_id: "p".into(), seen: None }, false),
        (P::NicknameChanged { peer_id: "p".into(), nickname: "n".into() }, false),
        (P::ServerSettingChanged { key: "description".into(), value: "d".into() }, false),
        (P::ServerRenamed { new_name: "n".into() }, false),
        (P::RoleChanged { peer_id: "p".into(), role: MemberRole::Admin, priority: 3 }, false),
        (P::ServerDeleted { deleted_at: 1 }, false),
        (withdrawn(), false),
    ] {
        assert_eq!(element_op(&p), want, "{p:?}");
    }
}

#[test]
fn a_cadence_floor_decides_late_element_ops_only() {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let _switches = limits::test_switches();
    limits::set_elem_floor_lag_for_test(Some(0));
    let head = op_at(ADMIN, &sid, t + 200, pin(&ch, "m1"));
    owner.ingest_remote(std::slice::from_ref(&head));
    ops.push(head);
    let cp = cadence(&mut owner, t + 150);
    let floor = HlcTimestamp { physical_ms: t + 150, counter: 0, actor: String::new() };
    assert_eq!(owner.cp_elem_floor.as_ref(), Some(&floor), "the writer's floor is its clock less the lag");
    let mut m = member_on(&ops, &cp);
    assert_eq!(m.base.as_ref().unwrap().floors.elem.as_ref(), Some(&floor));

    let c2 = format!("{}-c2", &sid[..8]);
    let late_add = op_at(ADMIN, &sid, t + 40, text(&c2));
    let late_nick = op_at(MEMBER, &sid, t + 40, P::NicknameChanged { peer_id: id(MEMBER), nickname: "late".into() });
    let fresh_add = op_at(ADMIN, &sid, t + 160, text(&format!("{}-c3", &sid[..8])));
    let judge = m.base.as_ref().unwrap().judge();
    assert!(judge.dominates(&late_add, true), "an element op at or below the floor is decided");
    assert!(!judge.dominates(&late_nick, true), "a member op is never decided by the element floor");
    assert!(!judge.dominates(&fresh_add, true), "an element op above the floor is not");
    m.ingest_remote(&[late_add.clone(), late_nick.clone(), fresh_add.clone()]);
    assert!(!m.channels.contains_key(&c2) && !folded(&m, &late_add), "the decided add stays out");
    assert!(folded(&m, &late_nick) && folded(&m, &fresh_add), "the others fold");

    // The apply layer (re-fold paths that skip the door) honors the same floor.
    let mut raw = m.clone();
    assert_eq!(raw.cp_elem_floor.as_ref(), Some(&floor), "the materialized state carries the base's floor");
    raw.apply_op(&op_at(ADMIN, &sid, t + 41, text(&format!("{}-c4", &sid[..8])))).unwrap();
    assert!(!raw.channels.contains_key(&format!("{}-c4", &sid[..8])), "apply drops an element op under the floor");
}

#[test]
fn a_settling_never_advances_a_floor_and_compacts_nothing() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let churn: Vec<CrdtOp> =
        (0..15u64).flat_map(|i| [op_at(ADMIN, &sid, t + 10 + 2 * i, pin(&ch, &format!("m{i:02}"))), op_at(ADMIN, &sid, t + 11 + 2 * i, unpin(&ch, &format!("m{i:02}")))]).collect();
    owner.ingest_remote(&churn);
    let _switches = limits::test_switches();
    limits::set_elem_floor_lag_for_test(Some(0));
    let json = owner.checkpoint_json(&id(OWNER), &[], t + 1_000).unwrap();
    let st: ServerState = serde_json::from_str(&json).unwrap();
    assert_eq!(st.cp_elem_floor, None, "a non-cadence checkpoint moves no floor");
    assert_eq!(st.stamps.pins.get(&ch).map(HashMap::len), Some(15), "and compacts nothing");
    assert!(st.stamps.pin_floor.is_empty());

    cadence(&mut owner, t + 1_000);
    let (floor, pins) = (owner.cp_elem_floor.clone(), owner.stamps.pins.get(&ch).map(HashMap::len));
    assert!(floor.is_some() && pins == Some(limits::PIN_TOMBSTONES_KEPT), "the cadence one does both");
    let json = owner.checkpoint_json(&id(OWNER), &[], t + 5_000).unwrap();
    let st: ServerState = serde_json::from_str(&json).unwrap();
    assert_eq!(st.cp_elem_floor, floor, "a later settling carries the parent's floor unchanged");
    assert_eq!(st.stamps.pin_floor, owner.stamps.pin_floor);

    // A cadence whose own clock reads behind the floor it carries keeps that floor.
    cadence(&mut owner, t + 1);
    let written = owner.base.as_ref().unwrap().state.cp_elem_floor.clone();
    assert_eq!(written, floor, "a later cadence wrote its floor back");
}

#[test]
fn a_floor_ahead_of_its_writer_is_no_base() {
    let (mut owner, _, _) = staffed();
    let ch = general(&owner);
    let _switches = limits::test_switches();
    limits::set_elem_floor_lag_for_test(Some(60_000));
    let now = HlcTimestamp { physical_ms: crate::crdt::hlc::wall_clock_ms(), counter: 0, actor: String::new() };
    let ahead = plain_checkpoint(&mut owner, |st| st.cp_elem_floor = Some(now));
    assert!(ahead.is_none(), "an element floor less than the lag behind its checkpoint is refused as a base");
    let future = HlcTimestamp { physical_ms: crate::crdt::hlc::wall_clock_ms() + 3_600_000, counter: 0, actor: String::new() };
    let count = plain_checkpoint(&mut owner, |st| {
        st.stamps.pin_floor.insert(ch.clone(), future.clone());
    });
    assert!(count.is_none(), "a count floor ahead of its checkpoint is refused as a base");
    let fine = plain_checkpoint(&mut owner, |st| {
        st.cp_elem_floor = Some(HlcTimestamp { physical_ms: 1, counter: 0, actor: String::new() });
    });
    assert!(fine.is_some(), "a floor well behind is a base");
}

#[test]
fn a_join_snapshot_dates_nothing() {
    let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "Snap", 1);
    s.cp_elem_floor = Some(HlcTimestamp::zero(""));
    s.stamps.emote_floor = Some(HlcTimestamp::zero(""));
    let snap = ServerState::accept_join_snapshot(s.lean_snapshot(), "s1", None).unwrap();
    assert_eq!(snap.cp_elem_floor, None);
    assert!(snap.stamps.is_empty());
}

#[test]
fn every_judge_site_reads_the_same_floor() {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let _switches = limits::test_switches();
    limits::set_elem_floor_lag_for_test(Some(0));
    let churn: Vec<CrdtOp> =
        (0..12u64).flat_map(|i| [op_at(ADMIN, &sid, t + 10 + 2 * i, pin(&ch, &format!("m{i:02}"))), op_at(ADMIN, &sid, t + 11 + 2 * i, unpin(&ch, &format!("m{i:02}")))]).collect();
    owner.ingest_remote(&churn);
    ops.extend(churn);
    let emotes: Vec<CrdtOp> = (0..limits::EMOTE_TOMBSTONES_KEPT as u64 + 2)
        .flat_map(|i| [op_at(OWNER, &sid, t + 40 + 2 * i, emote(&format!("e{i:03}"))), op_at(OWNER, &sid, t + 41 + 2 * i, P::EmojiRemoved { name: format!("e{i:03}") })])
        .collect();
    owner.ingest_remote(&emotes);
    ops.extend(emotes);
    let head = op_at(ADMIN, &sid, t + 200, pin(&ch, "head"));
    owner.ingest_remote(std::slice::from_ref(&head));
    ops.push(head);
    let parent = cadence(&mut owner, t + 150);
    ops.push(parent);
    // A child as 0.14.x writes it: no floors of its own.
    let child = plain_checkpoint(&mut owner, |st| {
        st.cp_elem_floor = None;
        st.stamps.pin_floor.clear();
        st.stamps.emote_floor = None;
    })
    .expect("a floorless child is still a base");
    let m = member_on(&ops, &child);
    let base = m.base.as_ref().unwrap();
    assert!(base.state.cp_elem_floor.is_none() && base.state.stamps.pin_floor.is_empty(), "precondition: the child carries none");
    let p = m.parent.as_ref().expect("its parent is held");
    assert!(p.floors.emotes.is_some(), "precondition: the parent compacted emotes");
    assert_eq!(base.floors, p.floors, "the child stands on its parent's floors");
    // The materialized state carries them too: its apply guard and its next checkpoint read it.
    assert_eq!(m.cp_elem_floor, p.floors.elem, "the inherited element floor is out of the state");
    let mut raw = m.clone();
    let under = format!("{}-c8", &sid[..8]);
    raw.apply_op(&op_at(ADMIN, &sid, t + 41, text(&under))).unwrap();
    assert!(!raw.channels.contains_key(&under), "apply landed an element op under the inherited floor");

    let late = [
        op_at(ADMIN, &sid, t + 40, text(&format!("{}-c9", &sid[..8]))),
        op_at(ADMIN, &sid, t + 12, pin(&ch, "never-seen")),
        op_at(MEMBER, &sid, t + 41, P::NicknameChanged { peer_id: id(MEMBER), nickname: "n".into() }),
    ];
    for op in &late {
        let alone = base.judge().dominates(op, true);
        assert_eq!(alone, base.judge_over(Some(p)).dominates(op, true), "door and digest agree on {:?}", op.payload);
        assert_eq!(alone, p.judge().dominates(op, true), "and agree with the parent on {:?}", op.payload);
    }
    assert!(base.judge().dominates(&late[0], true) && base.judge().dominates(&late[1], true) && !base.judge().dominates(&late[2], true));
}

#[test]
fn pin_compaction_keeps_the_newest_unpins_and_decides_adds_only() {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let keep = op_at(ADMIN, &sid, t + 5, pin(&ch, "keep"));
    let mut churn = vec![keep.clone()];
    // Five more unpins than are kept: m00 to m04 drop.
    let n = limits::PIN_TOMBSTONES_KEPT as u64 + 5;
    for i in 0..n {
        churn.push(op_at(ADMIN, &sid, t + 10 + 2 * i, pin(&ch, &format!("m{i:02}"))));
        churn.push(op_at(ADMIN, &sid, t + 11 + 2 * i, unpin(&ch, &format!("m{i:02}"))));
    }
    owner.ingest_remote(&churn);
    ops.extend(churn);
    let cp = cadence(&mut owner, crate::crdt::hlc::wall_clock_ms());
    let kept = owner.stamps.pins.get(&ch).unwrap();
    assert_eq!(kept.len(), limits::PIN_TOMBSTONES_KEPT + 1, "the newest unpins and the live pin keep stamps");
    assert!(kept.contains_key("keep") && kept.contains_key(&format!("m{:02}", n - 1)) && !kept.contains_key("m04"));
    let floor = HlcTimestamp { physical_ms: t + 11 + 2 * 4, counter: 0, actor: id(ADMIN) };
    assert_eq!(owner.stamps.pin_floor.get(&ch), Some(&floor), "the floor is the newest dropped stamp");

    let mut m = member_on(&ops, &cp);
    let judge = m.base.as_ref().unwrap().judge();
    let under = op_at(ADMIN, &sid, t + 18, pin(&ch, "new"));
    let over = op_at(ADMIN, &sid, t + 20, pin(&ch, "new2"));
    let unpin_live = op_at(ADMIN, &sid, t + 6, unpin(&ch, "keep"));
    assert!(judge.dominates(&under, true), "a late add at or below the pin floor is decided");
    assert!(!judge.dominates(&over, true), "one above it is not");
    assert!(!judge.dominates(&unpin_live, true), "a late unpin of a live pin folds whatever the pin floor");
    // A companion of a dropped pin is decided; one of the live old pin never by the count floor.
    let companion = |pin_at: HlcTimestamp, mid: &str| {
        op_at(ADMIN, &sid, t + 300, P::PinnedPostAuthor { channel_id: ch.clone(), message_id: mid.into(), pin: pin_at, author: id(MEMBER) })
    };
    let dropped_pin = HlcTimestamp { physical_ms: t + 10, counter: 0, actor: id(ADMIN) };
    assert!(judge.dominates(&companion(dropped_pin, "m00"), true), "a late companion of a compacted pin is decided");
    assert!(!judge.dominates(&companion(keep.hlc.clone(), "keep"), true), "a live old pin's companion is not");
    m.ingest_remote(&[under.clone(), unpin_live.clone()]);
    assert!(!m.get_pinned_messages(&ch).contains(&"new".to_string()) && !folded(&m, &under));
    assert!(!m.get_pinned_messages(&ch).contains(&"keep".to_string()), "the live pin's late unpin landed");
}

#[test]
fn emote_and_sticker_floors_decide_adds_only() {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let mut churn = vec![op_at(OWNER, &sid, t + 5, emote("keep")), op_at(OWNER, &sid, t + 6, sticker(9_999))];
    let n = limits::EMOTE_TOMBSTONES_KEPT as u64 + 5;
    for i in 0..n {
        churn.push(op_at(OWNER, &sid, t + 10 + 4 * i, emote(&format!("e{i:03}"))));
        churn.push(op_at(OWNER, &sid, t + 11 + 4 * i, P::EmojiRemoved { name: format!("e{i:03}") }));
        churn.push(op_at(OWNER, &sid, t + 12 + 4 * i, sticker(i as usize)));
        churn.push(op_at(OWNER, &sid, t + 13 + 4 * i, P::StickerRemoved { hash: format!("{i:064x}") }));
    }
    owner.ingest_remote(&churn);
    ops.extend(churn);
    let cp = cadence(&mut owner, crate::crdt::hlc::wall_clock_ms());
    assert_eq!(owner.stamps.emotes.len(), limits::EMOTE_TOMBSTONES_KEPT + 1);
    assert_eq!(owner.stamps.stickers.len(), limits::STICKER_TOMBSTONES_KEPT + 1);
    let e_floor = HlcTimestamp { physical_ms: t + 11 + 4 * 4, counter: 0, actor: id(OWNER) };
    assert_eq!(owner.stamps.emote_floor.as_ref(), Some(&e_floor));

    let m = member_on(&ops, &cp);
    let judge = m.base.as_ref().unwrap().judge();
    assert!(judge.dominates(&op_at(OWNER, &sid, t + 14, emote("fresh")), true), "a late emote add under the floor is decided");
    assert!(!judge.dominates(&op_at(OWNER, &sid, t + 7, P::EmojiRemoved { name: "keep".into() }), true), "a removal of a live one is not");
    assert!(judge.dominates(&op_at(OWNER, &sid, t + 14, sticker(77_777)), true), "a late sticker add under the floor is decided");
    assert!(!judge.dominates(&op_at(OWNER, &sid, t + 7, P::StickerRemoved { hash: format!("{:064x}", 9_999) }), true));
}

#[test]
fn a_removed_channel_takes_its_pin_floor() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let c2 = format!("{}-c2", &sid[..8]);
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 4, text(&c2))]);
    owner.stamps.pin_floor.insert(c2.clone(), HlcTimestamp::zero(""));
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, P::ChannelRemoved { channel_id: c2.clone() })]);
    assert!(!owner.stamps.pin_floor.contains_key(&c2));
}

#[test]
fn pins_are_capped_per_server() {
    let (mut s, _) = crate::crdt::testkeys::owned_state("s1", "Pins", 1);
    let try_op = |s: &mut ServerState, p: P| {
        let op = s.create_op(p);
        let ok = s.op_allowed_by_rules(&op);
        if ok {
            s.apply_op(&op).unwrap();
        }
        ok
    };
    let per = MAX_PINS_PER_CHANNEL;
    let chans = limits::MAX_PINS_PER_SERVER / per;
    for c in 0..=chans {
        assert!(try_op(&mut s, text(&format!("c{c}"))));
    }
    for c in 0..chans {
        for i in 0..per {
            assert!(try_op(&mut s, pin(&format!("c{c}"), &format!("m{i:03}"))), "pin {c}/{i} fits");
        }
    }
    let last = format!("c{chans}");
    assert!(!try_op(&mut s, pin(&last, "m001")), "a new pin past the server cap is refused");
    assert!(try_op(&mut s, pin("c0", "m001")), "a re-pin passes at the cap");
    let op = s.create_op(pin(&last, "m002"));
    s.apply_op(&op).unwrap();
    assert!(s.get_pinned_messages(&last).is_empty(), "the apply layer keeps the server cap too");
    assert!(try_op(&mut s, unpin("c0", "m001")));
    assert!(try_op(&mut s, pin(&last, "m001")), "an unpin frees room server-wide");
}

#[test]
fn a_grant_needs_a_live_channel_a_recorded_member_and_room() {
    let (owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let set = |c: &str, p: &str| P::ChannelGrantSet { channel_id: c.into(), peer_id: p.into(), expires_at: u64::MAX };
    let ok = |s: &ServerState, op: &CrdtOp| s.op_allowed(op);
    assert!(ok(&owner, &op_at(ADMIN, &sid, t + 10, set(&ch, &id(MEMBER)))), "a member of a live channel");
    assert!(!ok(&owner, &op_at(ADMIN, &sid, t + 10, set("nowhere", &id(MEMBER)))), "a channel that is not there");
    assert!(!ok(&owner, &op_at(ADMIN, &sid, t + 10, set(&ch, &id(77)))), "an identity with no record");
    assert!(!ok(&owner, &op_at(ADMIN, &sid, t + 10, set(&ch, &"x".repeat(5000)))), "a malformed target");
    assert!(!ok(&owner, &op_at(ADMIN, &sid, t + 10, P::ChannelGrantRevoked { channel_id: ch.clone(), peer_id: "x".repeat(5000) })));

    let mut left = owner.clone();
    left.ingest_remote(&[op_at(MEMBER, &sid, t + 5, P::MemberRemoved { peer_id: id(MEMBER), seen: None })]);
    assert!(!left.is_member(&id(MEMBER)) && left.member_record.contains_key(&id(MEMBER)), "precondition: departed, recorded");
    assert!(!ok(&left, &op_at(ADMIN, &sid, t + 10, set(&ch, &id(MEMBER)))), "a set for a departed member");
    assert!(ok(&left, &op_at(ADMIN, &sid, t + 10, P::ChannelGrantRevoked { channel_id: ch.clone(), peer_id: id(MEMBER) })), "a revoke still lands");

    let mut full = owner.clone();
    let regs = full.channel_grants.entry(ch.clone()).or_default();
    for i in 0..limits::MAX_GRANTS {
        regs.insert(format!("p{i}"), crate::crdt::admin_lww::AdminLwwReg::new(0u64, HlcTimestamp::zero(""), 0));
    }
    assert!(!ok(&full, &op_at(ADMIN, &sid, t + 10, set(&ch, &id(MEMBER)))), "a fresh register past the cap is refused");
    full.channel_grants.get_mut(&ch).unwrap().insert(id(MEMBER), crate::crdt::admin_lww::AdminLwwReg::new(0u64, HlcTimestamp::zero(""), 0));
    assert!(ok(&full, &op_at(ADMIN, &sid, t + 10, set(&ch, &id(MEMBER)))), "an existing register is rewritten at the cap");
}

#[test]
fn a_removed_channel_lifts_its_grants_and_decides_older_ones() {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let c2 = format!("{}-c2", &sid[..8]);
    let made = vec![
        op_at(ADMIN, &sid, t + 10, text(&c2)),
        op_at(ADMIN, &sid, t + 11, P::ChannelGrantSet { channel_id: c2.clone(), peer_id: id(MEMBER), expires_at: u64::MAX }),
        op_at(ADMIN, &sid, t + 20, P::ChannelRemoved { channel_id: c2.clone() }),
        op_at(ADMIN, &sid, t + 21, text(&c2)),
    ];
    owner.ingest_remote(&made);
    ops.extend(made);
    let reg = owner.channel_grants.get(&c2).and_then(|m| m.get(&id(MEMBER))).map(|r| *r.read());
    assert_eq!(reg, Some(0), "the channel made again does not inherit the old grant");
    let mut raw = owner.clone();
    raw.apply_op(&op_at(ADMIN, &sid, t + 15, P::ChannelGrantSet { channel_id: c2.clone(), peer_id: id(MEMBER), expires_at: u64::MAX }))
        .unwrap();
    assert_eq!(raw.channel_grants.get(&c2).and_then(|m| m.get(&id(MEMBER))).map(|r| *r.read()), Some(0), "a grant older than the making is moot");
    // Where no lifted register stands to win by clock, only the moot check keeps them out.
    raw.apply_op(&op_at(ADMIN, &sid, t + 14, P::ChannelGrantSet { channel_id: c2.clone(), peer_id: id(ADMIN), expires_at: u64::MAX })).unwrap();
    raw.apply_op(&op_at(ADMIN, &sid, t + 16, P::ChannelGrantRevoked { channel_id: c2.clone(), peer_id: id(OWNER) })).unwrap();
    let regs = raw.channel_grants.get(&c2);
    assert!(regs.is_some_and(|m| !m.contains_key(&id(ADMIN))), "a set older than the making left a register");
    assert!(regs.is_some_and(|m| !m.contains_key(&id(OWNER))), "a revoke older than the making left a register");
    let c3 = format!("{}-c3", &sid[..8]);
    raw.apply_op(&op_at(ADMIN, &sid, t + 30, text(&c3))).unwrap();
    raw.apply_op(&op_at(ADMIN, &sid, t + 31, P::ChannelRemoved { channel_id: c3.clone() })).unwrap();
    raw.apply_op(&op_at(ADMIN, &sid, t + 32, P::ChannelGrantSet { channel_id: c3.clone(), peer_id: id(MEMBER), expires_at: u64::MAX })).unwrap();
    assert!(!raw.channel_grants.contains_key(&c3), "a grant on a gone channel left a register");

    let cp = cadence(&mut owner, crate::crdt::hlc::wall_clock_ms());
    let m = member_on(&ops, &cp);
    let late = op_at(ADMIN, &sid, t + 12, P::ChannelGrantSet { channel_id: c2.clone(), peer_id: id(ADMIN), expires_at: u64::MAX });
    assert!(m.base.as_ref().unwrap().judge().dominates(&late, true), "the base decides a grant older than the channel as it stands");
}

/// HOL-SEC-260 (DESIGN section 27): a grant's target is judged on the id as stored, so
/// two replicas whose resolvers differ give one verdict: a device id this replica maps
/// to a member is still no member.
#[test]
fn a_grant_verdict_ignores_the_local_resolver() {
    let _g = crate::node::resolver::test_lock();
    crate::node::resolver::clear_all();
    let (owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let ch = general(&owner);
    let device = id(78);
    let ops = [
        op_at(ADMIN, &sid, t + 10, P::ChannelGrantSet { channel_id: ch.clone(), peer_id: device.clone(), expires_at: u64::MAX }),
        op_at(ADMIN, &sid, t + 10, P::ChannelGrantSet { channel_id: ch.clone(), peer_id: id(MEMBER), expires_at: u64::MAX }),
        op_at(ADMIN, &sid, t + 10, P::ChannelGrantRevoked { channel_id: ch.clone(), peer_id: device.clone() }),
    ];
    let unmapped: Vec<bool> = ops.iter().map(|op| owner.op_allowed(op)).collect();
    crate::node::resolver::warm_from_links(&[(device.clone(), id(MEMBER))]);
    assert_eq!(crate::node::resolver::resolve(&device), id(MEMBER), "precondition: this replica maps the device to the member");
    let mapped: Vec<bool> = ops.iter().map(|op| owner.op_allowed(op)).collect();
    crate::node::resolver::clear_all();
    assert_eq!(unmapped, vec![false, true, false], "a device id took a grant, or the member did not");
    assert_eq!(mapped, unmapped, "the local resolver changed a grant verdict");
}

/// HOL-SEC-260..266 (DESIGN section 27): no fold clause this track added reads the local
/// resolver: every replica must judge an op alike.
#[test]
fn no_new_fold_clause_reads_the_resolver() {
    let read = |path: &str| std::fs::read_to_string(format!("{}/src/crdt/{path}", env!("CARGO_MANIFEST_DIR"))).expect("source").replace("\r\n", "\n");
    let body = |src: &str, start: &str| -> String {
        let at = src.find(start).unwrap_or_else(|| panic!("{start} is gone: update this guard"));
        let rest = &src[at..];
        let end = ["\n    fn ", "\n    pub", "\nfn ", "\npub"].iter().filter_map(|m| rest[1..].find(m)).min().map_or(rest.len(), |e| e + 1);
        rest[..end].to_string()
    };
    let state = read("server_state.rs");
    let members = read("members.rs");
    let dominance = read("dominance.rs");
    let clauses = [
        body(&state, "fn grant_fits("),
        body(&state, "fn grant_moot("),
        body(&state, "fn pin_fits("),
        body(&state, "fn admission_refusal_with("),
        body(&state, "fn setting_allowed_for("),
        body(&state, "fn compact_removed("),
        body(&members, "pub(crate) fn bounded("),
        body(&dominance, "pub(crate) fn element_op("),
    ];
    for clause in &clauses {
        for word in ["resolver::", "resolve(", "resolve_identity", "devices_for", "same_identity"] {
            assert!(!clause.contains(word), "a fold clause reads the resolver ({word}):\n{}", &clause[..clause.len().min(200)]);
        }
    }
}
