//! The NSFW mark of a channel (#137): who writes it, how it folds, and what keeps it when
//! an owner device on 0.15.2, which cannot read it, writes the checkpoint.

use super::*;
use crate::crdt::hlc::Hlc;
use crate::crdt::limits::{self, nsfw_key, MAX_UNKNOWN_SETTING_BYTES};
use crate::crdt::operations::{parse_ops_tolerant, CrdtPayload as P, JoinAsk};
use crate::crdt::testkeys::keys;

pub(super) const OWNER: u8 = 1;
pub(super) const ADMIN: u8 = 2;
pub(super) const MOD: u8 = 3;
pub(super) const MEMBER: u8 = 4;
const STRANGER: u8 = 8;

pub(super) fn id(tag: u8) -> String {
    keys(tag).1
}

pub(super) fn op_at(tag: u8, sid: &str, ms: u64, payload: P) -> CrdtOp {
    let (kp, id, pk) = keys(tag);
    let hlc = HlcTimestamp { physical_ms: ms, counter: 0, actor: id.clone() };
    let mut op = CrdtOp { server_id: sid.into(), hlc, author: id, payload, auth: None, dev: None };
    op.sign(&kp, &pk);
    op
}

pub(super) fn replica(sid: &str, tag: u8) -> ServerState {
    let (kp, id, pk) = keys(tag);
    let mut s = ServerState::skeleton(sid.into());
    s.set_hlc(Hlc::new(id));
    s.set_signer(kp, pk);
    s
}

fn text(c: &str) -> P {
    P::ChannelAdded { channel_id: c.into(), name: c.into(), category: None, channel_type: "text".into() }
}

fn mark(c: &str, nsfw: bool) -> P {
    P::ChannelNsfwChanged { channel_id: c.into(), nsfw }
}

/// A founded server with an admin, a moderator, a member and channel `c1`: the owner's
/// replica, its ops (founding first), the founding clock.
pub(super) fn staffed() -> (ServerState, Vec<CrdtOp>, u64) {
    limits::clear_for_test();
    let (kp, oid, pk) = keys(OWNER);
    let (mut owner, founding) = ServerState::found("S".into(), oid, kp, pk);
    let (sid, t) = (owner.server_id.clone(), founding.hlc.physical_ms);
    let mut ops = vec![founding];
    for (i, tag) in [ADMIN, MOD, MEMBER].into_iter().enumerate() {
        let ask = Some(JoinAsk::sign(&sid, 1, &keys(tag).0));
        ops.push(op_at(OWNER, &sid, t + 1 + i as u64, P::MemberAdded { peer_id: id(tag), display_name: "m".into(), follow: None, ask }));
    }
    ops.push(op_at(OWNER, &sid, t + 5, P::RoleChanged { peer_id: id(ADMIN), role: MemberRole::Admin, priority: 3 }));
    ops.push(op_at(OWNER, &sid, t + 6, P::RoleChanged { peer_id: id(MOD), role: MemberRole::Moderator, priority: 3 }));
    ops.push(op_at(OWNER, &sid, t + 7, text("c1")));
    owner.ingest_remote(&ops[1..]);
    (owner, ops, t)
}

fn register(s: &ServerState, c: &str) -> Option<String> {
    s.settings.get(&nsfw_key(c)).map(|r| r.read().clone())
}

/// An owner checkpoint of `s`, its state passed through `edit` first: what a build that
/// lacks something would have written.
pub(super) fn checkpoint_as(s: &mut ServerState, edit: impl FnOnce(&mut serde_json::Value)) -> CrdtOp {
    let covers = s.checkpoint_covers();
    let mut v: serde_json::Value = serde_json::from_str(&s.checkpoint_json(&id(OWNER), &[], crate::crdt::hlc::wall_clock_ms()).unwrap()).unwrap();
    edit(&mut v);
    s.author_checkpoint(P::ServerCheckpoint { state: v.to_string(), covers }).expect("the checkpoint becomes the base").0
}

/// Both the owner's checkpoints and everyone else's marks are judged by the same rule, so
/// `op_allowed` is what live and catch-up ingest ask.
#[test]
fn nsfwch_only_a_channel_manager_marks_an_existing_channel() {
    let (owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    let folds = |tag: u8, p: P| {
        let mut s = owner.clone();
        s.ingest_remote(&[op_at(tag, &sid, t + 50, p)]);
        s.is_channel_nsfw("c1")
    };
    assert!(folds(OWNER, mark("c1", true)) && folds(ADMIN, mark("c1", true)));
    assert_eq!(folds(MOD, mark("c1", true)), owner.has_permission(&id(MOD), Permission::MANAGE_CHANNELS), "a moderator as the role allows");
    assert!(!folds(MEMBER, mark("c1", true)), "a member marked a channel");
    assert!(!folds(STRANGER, mark("c1", true)), "a stranger marked a channel");
    let mut s = owner.clone();
    s.ingest_remote(&[op_at(ADMIN, &sid, t + 50, mark("nope", true))]);
    assert_eq!(register(&s, "nope"), None, "a mark for a channel that does not exist");
    // The one way in: the register is never written as a setting, by anyone.
    let setting = P::ServerSettingChanged { key: nsfw_key("c1"), value: "true".into() };
    assert!(!folds(OWNER, setting.clone()), "the mark came in as a server setting");
    assert!(!owner.setting_change_allowed(&id(OWNER), &nsfw_key("c1"), "true"));
    assert!(owner.clone().author_checked(mark("c1", true)).is_some(), "control: our own authoring asks the same rule");
}

pub(super) fn permute(items: &[CrdtOp]) -> Vec<Vec<CrdtOp>> {
    if items.len() < 2 {
        return vec![items.to_vec()];
    }
    (0..items.len())
        .flat_map(|i| {
            let mut rest = items.to_vec();
            let first = rest.remove(i);
            permute(&rest).into_iter().map(move |mut tail| {
                tail.insert(0, first.clone());
                tail
            })
        })
        .collect()
}

#[test]
fn nsfwch_the_newest_mark_wins_in_every_arrival_order() {
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    let late = [
        op_at(ADMIN, &sid, t + 10, mark("c1", true)),
        op_at(OWNER, &sid, t + 20, mark("c1", false)),
        op_at(MOD, &sid, t + 15, mark("c1", true)),
        op_at(OWNER, &sid, t + 12, text("c2")),
        op_at(ADMIN, &sid, t + 14, mark("c2", true)),
    ];
    for order in permute(&late) {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        for op in &order {
            s.ingest_remote(std::slice::from_ref(op));
        }
        assert_eq!((register(&s, "c1").as_deref(), register(&s, "c2").as_deref()), (Some("false"), Some("true")));
        assert!(!s.is_channel_nsfw("c1") && s.is_channel_nsfw("c2") && s.has_nsfw_channel());
    }
    // The other way round: a later mark beats an earlier unmark.
    let mut s = owner.clone();
    s.ingest_remote(&[op_at(ADMIN, &sid, t + 30, mark("c1", true)), op_at(OWNER, &sid, t + 29, mark("c1", false))]);
    assert!(s.is_channel_nsfw("c1"));
}

#[test]
fn nsfwch_a_deleted_channel_takes_its_mark_along() {
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    let late = [
        op_at(ADMIN, &sid, t + 10, mark("c1", true)),
        op_at(OWNER, &sid, t + 20, P::ChannelRemoved { channel_id: "c1".into() }),
        op_at(ADMIN, &sid, t + 30, mark("c1", true)),
    ];
    for order in permute(&late) {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        for op in &order {
            s.ingest_remote(std::slice::from_ref(op));
        }
        assert_eq!(register(&s, "c1"), None, "a deleted channel's mark stayed");
        assert!(!s.has_nsfw_channel());
    }
    // A legacy server applies in arrival order, with no fold to put the ops right.
    let mut legacy = ServerState::new("s1".into(), "S".into(), id(OWNER));
    let (kp, _, pk) = keys(OWNER);
    legacy.set_signer(kp, pk);
    let t = crate::crdt::hlc::wall_clock_ms();
    for (ms, p) in [
        (1, text("c1")),
        (3, mark("c1", true)),
        (5, P::ChannelRemoved { channel_id: "c1".into() }),
        (4, mark("c1", true)),
        (7, text("c1")),
        (6, mark("c1", true)),
    ] {
        let _ = legacy.apply_op(&op_at(OWNER, "s1", t + ms, p));
    }
    assert!(legacy.channels.contains_key("c1"), "precondition: the id was made again");
    assert_eq!(register(&legacy, "c1"), None, "a mark from before the channel was made again");
}

/// What a 0.15.2 build does with a state it reads: a `ChannelInfo` field it does not know
/// is dropped, an unknown setting stays (`MAX_UNKNOWN_SETTING_BYTES`).
pub(super) fn as_0152(v: &mut serde_json::Value) {
    let known = [
        "channel_id", "name", "category", "channel_type", "visibility", "posting", "is_public", "slow_mode", "media_only",
        "visibility_labels", "posting_labels", "voice_chat",
    ];
    for ch in v["channels"].as_object_mut().unwrap().values_mut() {
        ch.as_object_mut().unwrap().retain(|k, _| known.contains(&k.as_str()));
    }
}

#[test]
fn nsfwch_a_checkpoint_written_by_an_older_owner_device_keeps_the_mark() {
    let (mut laptop, ops, t) = staffed();
    let sid = laptop.server_id.clone();
    laptop.ingest_remote(&[op_at(ADMIN, &sid, t + 50, mark("c1", true)), op_at(ADMIN, &sid, t + 51, text("c2"))]);
    let mut phone = replica(&sid, OWNER);
    phone.set_hlc(Hlc::for_device(id(OWNER), "the-old-phone"));
    phone.ingest_remote(&ops);
    let mut member = replica(&sid, MEMBER);
    member.ingest_remote(&ops);
    for round in 0..3 {
        let new = checkpoint_as(&mut laptop, |_| {});
        phone.ingest_remote(std::slice::from_ref(&new));
        let old = checkpoint_as(&mut phone, as_0152);
        for s in [&mut laptop, &mut member] {
            s.ingest_remote(&[new.clone(), old.clone()]);
            assert_eq!(s.base.as_ref().map(|b| b.hlc.clone()), Some(old.hlc.clone()), "precondition: the phone's checkpoint is the base");
            assert!(s.is_channel_nsfw("c1"), "round {round}: the mark is gone for everyone");
        }
    }
}

/// The bytes a real 0.15.2 build wrote (`NSFW_COMPAT` run, Dec 22 2026): the checkpoint its
/// owner's phone put over ours, one it wrote without having read the mark, and its answer to
/// a member that asked for everything.
#[test]
fn nsfwch_what_a_real_0152_build_wrote_keeps_the_mark() {
    macro_rules! ops {
        ($($f:literal),*) => {{
            let mut all = Vec::new();
            $(
                let p = parse_ops_tolerant(include_str!(concat!("nsfw_0152_fixtures/", $f, ".json")));
                assert!(!p.malformed && p.unread.is_empty(), $f);
                all.extend(p.ops);
            )*
            all
        }};
    }
    let fold = |ops: &[CrdtOp]| {
        let mut s = replica(&ops[0].server_id, MEMBER);
        s.ingest_remote(ops);
        assert!(s.base.is_some(), "precondition: the fixture's checkpoint folds");
        let c = format!("{}-c1", &s.server_id[..8]);
        (s.is_channel_nsfw(&c), s)
    };
    let (marked, s) = fold(&ops!["pre", "cp0", "rename", "cp1"]);
    assert_eq!(s.name(), "renamed on the phone", "precondition: 0.15.2's own checkpoint is the base");
    assert!(marked, "the checkpoint of an owner's 0.15.2 phone took the mark for everyone");
    let (marked, _) = fold(&ops!["pre", "cp_blind"]);
    assert!(!marked, "control: that phone never read the mark");
    let (marked, _) = fold(&ops!["pre", "cp_blind", "served"]);
    assert!(marked, "its checkpoint decided a mark it had not read, or its member lost the op");
}

/// `cp` folded with `late` before it and after it, on a member that held `ops`.
pub(super) fn both_ways(start: &dyn Fn() -> ServerState, cp: &CrdtOp, late: &[CrdtOp], check: impl Fn(&ServerState)) {
    for first in [true, false] {
        let mut s = start();
        if first {
            s.ingest_remote(late);
        }
        s.ingest_remote(std::slice::from_ref(cp));
        if !first {
            s.ingest_remote(late);
        }
        assert!(s.base.as_ref().is_some_and(|b| b.hlc == cp.hlc), "precondition: the checkpoint is the base");
        check(&s);
    }
}

/// An owner device on 0.15.2 puts the 90-day floor over ops it could not read.
#[test]
fn nsfwch_a_mark_older_than_ninety_days_survives_the_floor() {
    let _switches = limits::test_switches();
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    limits::set_elem_floor_lag_for_test(Some(1_000));
    let mut phone = replica(&sid, OWNER);
    phone.ingest_remote(&ops);
    let now = t + 60_000;
    phone.hlc.as_mut().unwrap().witness(&HlcTimestamp { physical_ms: now, counter: 0, actor: id(OWNER) });
    let cp = phone.author_due_checkpoint(&id(OWNER), &[], now).expect("the phone's checkpoint").0;
    let late = [
        op_at(ADMIN, &sid, t + 60, mark("c1", true)),
        op_at(ADMIN, &sid, t + 61, P::ChannelRenamed { channel_id: "c1".into(), new_name: "late".into() }),
    ];
    let start = || {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        s
    };
    both_ways(&start, &cp, &late, |s| {
        assert_eq!(s.channels["c1"].name, "c1", "precondition: the floor decides a late rename");
        assert!(s.is_channel_nsfw("c1"), "the floor decided a mark its writer never read");
    });
}

/// A legacy server's first checkpoint decides everything its owner had witnessed: from a
/// 0.15.2 phone that is not the marks.
#[test]
fn nsfwch_a_legacy_servers_first_checkpoint_never_decides_an_unread_mark() {
    limits::clear_for_test();
    let t = crate::crdt::hlc::wall_clock_ms() - 60_000;
    let legacy = |tag: u8| {
        let (kp, me, pk) = keys(tag);
        let mut s = ServerState::new("s1".into(), "S".into(), id(OWNER));
        s.set_hlc(Hlc::new(me));
        s.set_signer(kp, pk);
        s.apply_op(&op_at(OWNER, "s1", t + 1, text("c1"))).unwrap();
        s
    };
    let mut phone = legacy(OWNER);
    phone.apply_op(&op_at(OWNER, "s1", t + 100, P::ServerRenamed { new_name: "witnessed".into() })).unwrap();
    let cp = checkpoint_as(&mut phone, |_| {});
    let late = [
        op_at(OWNER, "s1", t + 50, mark("c1", true)),
        op_at(OWNER, "s1", t + 51, P::ChannelRenamed { channel_id: "c1".into(), new_name: "late".into() }),
    ];
    let mut member = legacy(MEMBER);
    member.ingest_remote(&late[..1]);
    assert!(member.is_channel_nsfw("c1"), "precondition: the mark applies on a legacy server");
    both_ways(&|| legacy(MEMBER), &cp, &late, |s| {
        assert_eq!(s.channels["c1"].name, "c1", "precondition: the checkpoint decides what its writer witnessed");
        assert!(s.is_channel_nsfw("c1"), "the first checkpoint of an old owner device decided a mark it never read");
    });
}

#[test]
fn nsfwch_a_base_that_holds_the_register_decides_older_marks() {
    let (mut owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, mark("c1", true)), op_at(OWNER, &sid, t + 60, mark("c1", false))]);
    let cp = checkpoint_as(&mut owner, |_| {});
    let mut s = replica(&sid, MEMBER);
    s.ingest_remote(&ops);
    s.ingest_remote(&[cp]);
    let old = op_at(ADMIN, &sid, t + 55, mark("c1", true));
    s.ingest_remote(std::slice::from_ref(&old));
    assert!(!s.is_channel_nsfw("c1"));
    assert!(!s.op_log.iter().any(|o| o.hlc == old.hlc), "a decided mark stays in no log");
    let newer = op_at(ADMIN, &sid, t + 70, mark("c1", true));
    s.ingest_remote(std::slice::from_ref(&newer));
    assert!(s.is_channel_nsfw("c1") && s.op_log.iter().any(|o| o.hlc == newer.hlc));
    // A channel the base no longer holds decides every mark from before it went.
    owner.ingest_remote(&[op_at(OWNER, &sid, t + 80, P::ChannelRemoved { channel_id: "c1".into() })]);
    let gone = checkpoint_as(&mut owner, |_| {});
    s.ingest_remote(&[gone]);
    let late = op_at(ADMIN, &sid, t + 75, mark("c1", true));
    s.ingest_remote(std::slice::from_ref(&late));
    assert!(s.base.as_ref().unwrap().judge().dominates(&late, true), "a mark of a channel that is gone waits undecided");
    assert_eq!(register(&s, "c1"), None);
}

/// A replica saved without a mark its log holds (an older owner device's checkpoint had
/// trimmed it, or a build before the marks saved it) folds again once and has it back.
#[test]
fn nsfwch_the_first_start_brings_back_a_mark_the_saved_state_lost() {
    let (mut owner, _, t) = staffed();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, mark("c1", true))]);
    let mut saved = owner.lean_snapshot();
    saved.settings.remove(&nsfw_key("c1"));
    // The print the release before this one wrote.
    let print = owner.current_print();
    saved.retained_print = Some(format!("r3/{}", print.split_once('/').unwrap().1));
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
    back.set_hlc(Hlc::new(id(MEMBER)));
    let refolded = back.restore_op_log(owner.op_log.iter().map(|o| (o.clone(), None)).collect()).refolded;
    assert!(refolded && back.is_channel_nsfw("c1"));
}

#[test]
fn nsfwch_a_whole_state_keeps_only_marks_a_fold_could_hold() {
    let (mut s, _, _) = staffed();
    let at = s.hlc.as_ref().unwrap().latest().clone();
    let reg = |v: &str| AdminLwwReg::new(v.to_string(), at.clone(), 1);
    s.settings.insert(nsfw_key("c1"), reg("true"));
    s.settings.insert(nsfw_key("gone"), reg("true"));
    s.settings.insert(nsfw_key("not an id"), reg("true"));
    s.settings.insert("newer_key".into(), reg(&"v".repeat(MAX_UNKNOWN_SETTING_BYTES - "newer_key".len())));
    for i in 0..300 {
        let c = format!("abcdefgh-{i:08}");
        let mut info = s.channels["c1"].clone();
        info.channel_id = c.clone();
        s.channels.insert(c.clone(), info);
        s.settings.insert(nsfw_key(&c), reg("true"));
    }
    s.retain_bounded();
    assert!(s.is_channel_nsfw("c1"));
    assert_eq!((register(&s, "gone"), register(&s, "not an id")), (None, None));
    assert!(s.settings.contains_key("newer_key"), "the marks took the budget of a newer build's settings");
    assert!((0..300).all(|i| s.is_channel_nsfw(&format!("abcdefgh-{i:08}"))), "a mark was charged to the unknown settings");
    s.settings.insert(nsfw_key("c1"), reg("maybe"));
    s.retain_bounded();
    assert_eq!(register(&s, "c1"), None, "a value no op writes");
    s.settings.insert(nsfw_key("c1"), AdminLwwReg::new("true".into(), HlcTimestamp::zero("a"), 1));
    s.retain_bounded();
    assert_eq!(register(&s, "c1"), None, "a mark older than its channel");
    // A join snapshot is a whole state too.
    s.settings.insert(nsfw_key("c1"), reg("true"));
    let mut legacy = ServerState::new("s1".into(), "S".into(), id(OWNER));
    legacy.channels = s.channels.clone();
    legacy.settings = s.settings.clone();
    let snap = ServerState::accept_join_snapshot(legacy.lean_snapshot(), "s1", None).unwrap();
    assert!(snap.is_channel_nsfw("c1"), "a joiner's snapshot brings the marks");
}

/// The mark is a set of ops like any other to the catch-up: both the digest and the op
/// batch carry it to a member that missed it.
#[test]
fn nsfwch_the_mark_rides_the_digest_catch_up() {
    use crate::crdt::digest;
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    let mut holder = owner.clone();
    holder.ingest_remote(&[op_at(ADMIN, &sid, t + 50, mark("c1", true))]);
    let mut away = replica(&sid, MEMBER);
    away.ingest_remote(&ops);
    let ask = digest::first_ask(&digest::entries(&away, &[], None), 1, digest::new_salt(), None, None);
    let theirs = digest::entries(&holder, &[], Some(digest::Asker::of(&ask)));
    let (items, _) = digest::answer(&theirs, &ask).expect("an answer");
    let p = parse_ops_tolerant(&digest::items_json(&items));
    away.ingest_remote(&p.ops);
    assert!(away.is_channel_nsfw("c1"));
}

/// Hiding is this device's screen: the mark moves nobody's access, so what we serve and
/// who holds a channel's keys stay as they are.
#[test]
fn nsfwch_a_mark_changes_nobodys_access() {
    let (mut s, _, t) = staffed();
    let sid = s.server_id.clone();
    let before = (s.can_see_channel(&id(MEMBER), "c1"), s.can_post_in_channel(&id(MEMBER), "c1"), s.channel_uses_subgroup("c1"));
    s.ingest_remote(&[op_at(OWNER, &sid, t + 50, mark("c1", true))]);
    assert!(s.is_channel_nsfw("c1"));
    assert_eq!((s.can_see_channel(&id(MEMBER), "c1"), s.can_post_in_channel(&id(MEMBER), "c1"), s.channel_uses_subgroup("c1")), before);
}

/// A mark is refused for a plain member or a channel that is not there, while a 0.15.2
/// replica keeps it unread and serves it: kept here as a served row too, the two compare
/// equal, or that replica would hand it over again at every meeting.
#[test]
fn nsfwch_a_refused_mark_digests_like_one_kept_unread() {
    use crate::crdt::digest::{self, KeptRef};
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    for refused in [op_at(MEMBER, &sid, t + 50, mark("c1", true)), op_at(ADMIN, &sid, t + 50, mark("nope", true))] {
        let mut new = replica(&sid, MOD);
        new.ingest_remote(&ops);
        new.ingest_remote(std::slice::from_ref(&refused));
        assert!(!new.has_nsfw_channel() && new.settings.keys().all(|k| limits::nsfw_key_channel(k).is_none()), "precondition: refused");
        let mut old = replica(&sid, MEMBER);
        old.ingest_remote(&ops);
        let raw = serde_json::to_string(&refused).unwrap();
        let kept = [KeptRef { author: &refused.author, hlc: &refused.hlc, raw: &raw }];
        let (ours, theirs) = (digest::entries(&new, &[], None), digest::entries(&old, &kept, None));
        for (asker, answerer) in [(&ours, &theirs), (&theirs, &ours)] {
            let ask = digest::first_ask(asker, 1, digest::new_salt(), None, None);
            let (send, _) = digest::answer(answerer, &ask).expect("an honest ask");
            assert!(send.is_empty(), "the refused mark is handed over again");
        }
    }
    // A stranger's is no member's word: neither build keeps it.
    let mut s = replica(&sid, MOD);
    s.ingest_remote(&ops);
    s.ingest_remote(&[op_at(STRANGER, &sid, t + 50, mark("c1", true))]);
    assert_eq!(digest::entries(&s, &[], None).len(), ops.len());
}

/// Refused marks and refused pin companions fill a bound each, as on 0.15.2, which reads a
/// companion and keeps a mark unread: a member's modified app that fills both leaves the two
/// builds holding the same, so neither hands a surplus over at every meeting.
#[test]
fn nsfwch_refused_marks_and_companions_are_bounded_apart() {
    use crate::crdt::digest::{self, KeptRef};
    use crate::crdt::fold::{RowKind, UNFIT_OPS};
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    let n = UNFIT_OPS as u64 * 3 / 4;
    let companion = |i: u64| {
        let pin = HlcTimestamp { physical_ms: t + 90, counter: 0, actor: id(MEMBER) };
        op_at(MEMBER, &sid, t + 100 + i, P::PinnedPostAuthor { channel_id: "c1".into(), message_id: format!("m{i}"), pin, author: id(MEMBER) })
    };
    let companions: Vec<CrdtOp> = (0..n).map(companion).collect();
    let marks: Vec<CrdtOp> = (0..n).map(|i| op_at(MEMBER, &sid, t + 200 + i, mark("c1", true))).collect();
    let mut new = replica(&sid, MOD);
    let mut old = replica(&sid, ADMIN);
    for s in [&mut new, &mut old] {
        s.ingest_remote(&ops);
        s.ingest_remote(&companions);
    }
    new.ingest_remote(&marks);
    let raws: Vec<String> = marks.iter().map(|m| serde_json::to_string(m).unwrap()).collect();
    let unread: Vec<KeptRef> = marks.iter().zip(&raws).map(|(m, raw)| KeptRef { author: &m.author, hlc: &m.hlc, raw }).collect();
    let ask = digest::first_ask(&digest::entries(&new, &[], None), 1, digest::new_salt(), None, None);
    let (send, _) = digest::answer(&digest::entries(&old, &unread, None), &ask).expect("an honest ask");
    assert!(send.is_empty(), "a 0.15.2 replica hands {} ops over at every meeting", send.len());
    // Each kind still ends at its own bound, the oldest going first.
    let late: Vec<CrdtOp> = (n..60).map(|i| op_at(MEMBER, &sid, t + 200 + i, mark("c1", true))).collect();
    new.ingest_remote(&late);
    let held = |s: &ServerState, marks: bool| -> Vec<u64> {
        s.stored
            .iter()
            .filter(|(o, k)| *k == RowKind::Unfit && matches!(o.payload, P::ChannelNsfwChanged { .. }) == marks)
            .map(|(o, _)| o.hlc.physical_ms - t)
            .collect()
    };
    assert_eq!(held(&new, false).len() as u64, n, "a flood of marks pushed companions out");
    assert_eq!(held(&new, true), (260 - UNFIT_OPS as u64..260).collect::<Vec<_>>());
}

/// A mark refused at its point is judged again when what it lacked arrives: the role its
/// author had been given, whichever came first.
#[test]
fn nsfwch_a_refused_mark_folds_once_its_author_could_write_it() {
    let (owner, ops, t) = staffed();
    let sid = owner.server_id.clone();
    let mut s = replica(&sid, MOD);
    s.ingest_remote(&ops);
    s.ingest_remote(&[op_at(MEMBER, &sid, t + 50, mark("c1", true))]);
    assert!(!s.is_channel_nsfw("c1"));
    s.ingest_remote(&[op_at(OWNER, &sid, t + 60, P::RoleChanged { peer_id: id(MEMBER), role: MemberRole::Admin, priority: 3 })]);
    assert!(!s.is_channel_nsfw("c1"), "a role given later made an earlier mark count");
    s.ingest_remote(&[op_at(OWNER, &sid, t + 40, P::RoleChanged { peer_id: id(MEMBER), role: MemberRole::Admin, priority: 3 })]);
    assert!(s.is_channel_nsfw("c1"), "the role it was written under arrived and the mark still waits");
}
