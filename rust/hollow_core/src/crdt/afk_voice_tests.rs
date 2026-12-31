//! The server's AFK voice room (#109): who names it, how it folds, what keeps it when an
//! older owner device writes the checkpoint; and who may move whom between voice rooms.

use super::nsfw_tests::{as_0152, both_ways, checkpoint_as, id, op_at, permute, replica, staffed, ADMIN, MEMBER, MOD, OWNER};
use super::*;
use crate::crdt::limits::{self, AFK_MINUTES, AFK_VOICE_KEY, MAX_UNKNOWN_SETTING_BYTES};
use crate::crdt::operations::{CrdtPayload as P, Permission};

fn afk(c: &str, minutes: u32) -> P {
    P::VoiceAfkChanged { channel_id: c.into(), minutes }
}

fn voice(c: &str) -> P {
    P::ChannelAdded { channel_id: c.into(), name: c.into(), category: None, channel_type: "voice".into() }
}

fn gone(c: &str) -> P {
    P::ChannelRemoved { channel_id: c.into() }
}

/// [`staffed`] with the voice rooms `v1` and `v2`; `c1` is a text channel.
fn world() -> (ServerState, Vec<CrdtOp>, u64) {
    let (mut owner, mut ops, t) = staffed();
    let sid = owner.server_id.clone();
    let rooms = [op_at(OWNER, &sid, t + 8, voice("v1")), op_at(OWNER, &sid, t + 9, voice("v2"))];
    owner.ingest_remote(&rooms);
    ops.extend(rooms);
    (owner, ops, t)
}

fn room(s: &ServerState) -> Option<(String, u32)> {
    s.afk_voice()
}

fn is(c: &str, m: u32) -> Option<(String, u32)> {
    Some((c.to_string(), m))
}

/// `op_allowed` is what live ingest, catch-up and our own authoring all ask.
#[test]
fn afkroom_only_a_channel_manager_names_an_existing_voice_room_and_a_listed_time() {
    let (owner, _, t) = world();
    let sid = owner.server_id.clone();
    let says = |tag: u8, p: P| {
        let mut s = owner.clone();
        s.ingest_remote(&[op_at(tag, &sid, t + 50, p)]);
        room(&s)
    };
    for tag in [OWNER, ADMIN] {
        for m in AFK_MINUTES {
            assert_eq!(says(tag, afk("v1", m)), is("v1", m));
        }
    }
    for (tag, p, why) in [
        (MOD, afk("v1", 5), "a moderator does not manage channels"),
        (MEMBER, afk("v1", 5), "a plain member"),
        (OWNER, afk("c1", 5), "a text channel"),
        (OWNER, afk("nope", 5), "a room that is not there"),
        (OWNER, afk("v1", 0), "no time"),
        (OWNER, afk("v1", 1), "a time the app does not offer"),
        (OWNER, afk("", 5), "a time with no room"),
    ] {
        assert_eq!(says(tag, p.clone()), None, "{why}");
        let mut s = owner.clone();
        s.ingest_remote(&[op_at(tag, &sid, t + 50, p)]);
        assert!(!s.settings.contains_key(AFK_VOICE_KEY), "{why}: refused, yet written");
    }
    let mut s = owner.clone();
    s.ingest_remote(&[op_at(ADMIN, &sid, t + 50, afk("v1", 5)), op_at(MOD, &sid, t + 51, afk("", 0))]);
    assert_eq!(room(&s), is("v1", 5), "a moderator turned it off");
    s.ingest_remote(&[op_at(ADMIN, &sid, t + 52, afk("", 0))]);
    assert_eq!(room(&s), None);
}

/// The general setting op never writes the register, or MANAGE_SERVER would be enough and
/// neither the room nor the time would be checked.
#[test]
fn afkroom_the_general_setting_never_writes_it() {
    let (owner, _, t) = world();
    let sid = owner.server_id.clone();
    let mut s = owner.clone();
    s.ingest_remote(&[op_at(OWNER, &sid, t + 50, P::ServerSettingChanged { key: AFK_VOICE_KEY.into(), value: "5:v1".into() })]);
    assert_eq!((room(&s), s.settings.contains_key(AFK_VOICE_KEY)), (None, false));
    assert!(!s.setting_change_allowed(&id(OWNER), AFK_VOICE_KEY, "5:v1"));
}

#[test]
fn afkroom_the_newest_word_wins_in_every_arrival_order() {
    let (_, ops, t) = world();
    let sid = ops[0].server_id.clone();
    let late = [
        op_at(ADMIN, &sid, t + 10, afk("v1", 5)),
        op_at(OWNER, &sid, t + 12, afk("", 0)),
        op_at(ADMIN, &sid, t + 14, afk("v2", 30)),
        op_at(MOD, &sid, t + 16, afk("v1", 5)),
    ];
    for order in permute(&late) {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        for op in &order {
            s.ingest_remote(std::slice::from_ref(op));
        }
        assert_eq!(room(&s), is("v2", 30));
    }
}

#[test]
fn afkroom_a_deleted_room_is_nobodys_afk_room_even_when_its_id_is_made_again() {
    let (_, ops, t) = world();
    let sid = ops[0].server_id.clone();
    let late = [
        op_at(ADMIN, &sid, t + 20, afk("v1", 5)),
        op_at(OWNER, &sid, t + 30, gone("v1")),
        op_at(ADMIN, &sid, t + 40, afk("v1", 15)),
    ];
    for order in permute(&late) {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        for op in &order {
            s.ingest_remote(std::slice::from_ref(op));
        }
        assert_eq!(room(&s), None);
        s.ingest_remote(&[op_at(OWNER, &sid, t + 50, voice("v1"))]);
        assert_eq!(room(&s), None, "a new room under the old id was AFK from birth");
    }
}

#[test]
fn afkroom_a_checkpoint_written_by_an_older_owner_device_keeps_the_room() {
    let (mut laptop, ops, t) = world();
    let sid = laptop.server_id.clone();
    laptop.ingest_remote(&[op_at(ADMIN, &sid, t + 50, afk("v1", 15))]);
    let mut phone = replica(&sid, OWNER);
    phone.set_hlc(crate::crdt::hlc::Hlc::for_device(id(OWNER), "the-old-phone"));
    phone.ingest_remote(&ops);
    let mut member = replica(&sid, MEMBER);
    member.ingest_remote(&ops);
    let new = checkpoint_as(&mut laptop, |_| {});
    phone.ingest_remote(std::slice::from_ref(&new));
    let old = checkpoint_as(&mut phone, as_0152);
    for s in [&mut laptop, &mut member] {
        s.ingest_remote(&[new.clone(), old.clone()]);
        assert_eq!(s.base.as_ref().map(|b| b.hlc.clone()), Some(old.hlc.clone()), "precondition: the phone's checkpoint is the base");
        assert_eq!(room(s), is("v1", 15));
    }
}

/// The 90-day floor an older owner device puts over ops it could not read decides none.
#[test]
fn afkroom_an_old_word_survives_the_floor() {
    let _switches = limits::test_switches();
    let (owner, ops, t) = world();
    let sid = owner.server_id.clone();
    limits::set_elem_floor_lag_for_test(Some(1_000));
    let mut phone = replica(&sid, OWNER);
    phone.ingest_remote(&ops);
    let now = t + 60_000;
    phone.hlc.as_mut().unwrap().witness(&HlcTimestamp { physical_ms: now, counter: 0, actor: id(OWNER) });
    let cp = phone.author_due_checkpoint(&id(OWNER), &[], now).expect("the phone's checkpoint").0;
    let start = || {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        s
    };
    both_ways(&start, &cp, &[op_at(ADMIN, &sid, t + 60, afk("v1", 5))], |s| assert_eq!(room(s), is("v1", 5)));
}

/// A base that holds the register decides every older word.
#[test]
fn afkroom_a_base_that_holds_it_decides_older_words() {
    let (mut owner, ops, t) = world();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, afk("", 0))]);
    let cp = checkpoint_as(&mut owner, |_| {});
    let start = || {
        let mut s = replica(&sid, MEMBER);
        s.ingest_remote(&ops);
        s
    };
    both_ways(&start, &cp, &[op_at(ADMIN, &sid, t + 40, afk("v1", 5))], |s| assert_eq!(room(s), None));
}

/// The base itself decides them: a joiner who never saw the newer word must not take the
/// older one for news.
#[test]
fn afkroom_the_register_dates_what_the_base_decides() {
    let (mut owner, _, t) = world();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, afk("v2", 5))]);
    checkpoint_as(&mut owner, |_| {});
    let base = owner.base.as_ref().unwrap();
    let decides = |at: u64| base.judge().dominates(&op_at(ADMIN, &sid, t + at, afk("v1", 5)), true);
    assert!(decides(40), "older than the word the base holds");
    assert!(!decides(60), "newer than the word the base holds");
}

/// An owner device that could not read the AFK room says nothing about it with the floor of
/// an unstamped checkpoint, neither when an op is judged nor when it is folded.
#[test]
fn afkroom_the_floor_of_an_unstamped_checkpoint_decides_no_word() {
    let (mut owner, _, t) = world();
    let sid = owner.server_id.clone();
    checkpoint_as(&mut owner, |_| {});
    let floor = op_at(OWNER, &sid, t + 90, P::ServerRenamed { new_name: "x".into() }).hlc;
    let word = op_at(ADMIN, &sid, t + 60, afk("v1", 5));
    let renamed = op_at(ADMIN, &sid, t + 60, P::ChannelRenamed { channel_id: "v1".into(), new_name: "late".into() });
    let mut judge = owner.base.as_ref().unwrap().judge();
    judge.floor = Some(&floor);
    assert!(judge.dominates(&renamed, true), "precondition: the floor decides a rename");
    assert!(!judge.dominates(&word, true), "the floor judged a word its writer never read");
    let mut s = owner.clone();
    s.cp_floor = Some(floor);
    s.apply_payload(&renamed);
    assert_eq!(s.channels["v1"].name, "v1", "precondition: the floor folds no rename");
    s.apply_payload(&word);
    assert_eq!(room(&s), is("v1", 5), "the floor swallowed a word its writer never read");
}

/// A base that holds no AFK room still decides a word about a room it saw made again or
/// removed since: that word was about another room.
#[test]
fn afkroom_a_base_decides_words_older_than_its_room() {
    let (mut owner, _, t) = world();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[
        op_at(OWNER, &sid, t + 30, gone("v1")),
        op_at(OWNER, &sid, t + 40, voice("v1")),
        op_at(OWNER, &sid, t + 45, gone("v2")),
    ]);
    checkpoint_as(&mut owner, |_| {});
    let base = owner.base.as_ref().unwrap();
    let decides = |at: u64, p: P| base.judge().dominates(&op_at(ADMIN, &sid, t + at, p), true);
    assert!(decides(20, afk("v1", 5)), "made again since");
    assert!(decides(20, afk("v2", 5)), "removed since");
    assert!(!decides(60, afk("v1", 5)), "newer than the room");
    assert!(!decides(20, afk("", 0)), "a word about no room");
}

/// A legacy server applies in arrival order, with no fold to put the ops right: a late word
/// about the room that stood under this id before never writes over a word that counts.
#[test]
fn afkroom_a_legacy_server_drops_a_word_older_than_its_room() {
    let mut legacy = ServerState::new("s1".into(), "S".into(), id(OWNER));
    let (kp, _, pk) = crate::crdt::testkeys::keys(OWNER);
    legacy.set_signer(kp, pk);
    let t = crate::crdt::hlc::wall_clock_ms();
    for (ms, p) in [
        (1, voice("v1")),
        (2, voice("v2")),
        (3, afk("v2", 5)),
        (5, gone("v1")),
        (7, voice("v1")),
        (6, afk("v1", 5)),
    ] {
        let _ = legacy.apply_op(&op_at(OWNER, "s1", t + ms, p));
    }
    assert!(legacy.channels.contains_key("v1"), "precondition: the id was made again");
    assert_eq!(room(&legacy), is("v2", 5));
}

#[test]
fn afkroom_a_whole_state_keeps_only_a_value_an_op_writes() {
    let (mut s, _, _) = world();
    let at = s.hlc.as_ref().unwrap().latest().clone();
    let reg = |v: &str| AdminLwwReg::new(v.to_string(), at.clone(), 1);
    s.settings.insert("a_newer_key".into(), reg(&"v".repeat(MAX_UNKNOWN_SETTING_BYTES - "a_newer_key".len())));
    s.settings.insert(AFK_VOICE_KEY.into(), reg("5:v1"));
    s.retain_bounded();
    assert_eq!(room(&s), is("v1", 5));
    assert!(s.settings.contains_key("a_newer_key"), "the room was charged to the unknown settings");
    for junk in ["7:v1", "05:v1", "v1", ":v1", "5:", "5:not an id", &format!("5:{}", "c".repeat(5000))] {
        s.settings.insert(AFK_VOICE_KEY.into(), reg(junk));
        s.retain_bounded();
        assert!(!s.settings.contains_key(AFK_VOICE_KEY), "{junk:.20}");
    }
}

/// A refused word is kept as a served row, as 0.15.3 keeps it unread, in a bound of its own.
#[test]
fn afkroom_refused_words_are_kept_and_bounded_apart() {
    use crate::crdt::fold::{RowKind, UNFIT_OPS};
    let (owner, ops, t) = world();
    let sid = owner.server_id.clone();
    let mut s = replica(&sid, MOD);
    s.ingest_remote(&ops);
    let flood: Vec<CrdtOp> = (0..60).map(|i| op_at(MEMBER, &sid, t + 100 + i, afk("v1", 5))).collect();
    let marks: Vec<CrdtOp> = (0..60).map(|i| op_at(MEMBER, &sid, t + 200 + i, P::ChannelNsfwChanged { channel_id: "c1".into(), nsfw: true })).collect();
    s.ingest_remote(&flood);
    s.ingest_remote(&marks);
    let held = |f: fn(&P) -> bool| s.stored.iter().filter(|(o, k)| *k == RowKind::Unfit && f(&o.payload)).count();
    assert_eq!(held(|p| matches!(p, P::VoiceAfkChanged { .. })), UNFIT_OPS);
    assert_eq!(held(|p| matches!(p, P::ChannelNsfwChanged { .. })), UNFIT_OPS);
}

/// A saved state from the build before folds again once, or a word that build kept unread
/// would never count.
#[test]
fn afkroom_the_first_start_folds_a_word_the_older_build_kept_unread() {
    let (mut owner, _, t) = world();
    let sid = owner.server_id.clone();
    owner.ingest_remote(&[op_at(ADMIN, &sid, t + 50, afk("v1", 5))]);
    let mut saved = owner.lean_snapshot();
    saved.settings.remove(AFK_VOICE_KEY);
    let print = owner.current_print();
    saved.retained_print = Some(format!("r4/{}", print.split_once('/').unwrap().1));
    let mut back: ServerState = serde_json::from_str(&serde_json::to_string(&saved).unwrap()).unwrap();
    back.set_hlc(crate::crdt::hlc::Hlc::new(id(MEMBER)));
    let refolded = back.restore_op_log(owner.op_log.iter().map(|o| (o.clone(), None)).collect()).refolded;
    assert!(refolded);
    assert_eq!(room(&back), is("v1", 5));
}

/// Decided Dec 25 2026: Moderator or higher with the kick permission, people of the same or
/// a lower rank, never the owner, never oneself.
#[test]
fn vmove_who_may_move_whom() {
    let (mut s, _, t) = world();
    let sid = s.server_id.clone();
    let may = |s: &ServerState, a: u8, b: u8| s.can_move(&id(a), &id(b));
    for (a, b, want) in [
        (OWNER, ADMIN, true),
        (OWNER, MEMBER, true),
        (ADMIN, MOD, true),
        (MOD, MEMBER, true),
        (ADMIN, OWNER, false),
        (MOD, OWNER, false),
        (MOD, ADMIN, false),
        (MEMBER, MEMBER, false),
        (MEMBER, MOD, false),
        (OWNER, OWNER, false),
        (ADMIN, ADMIN, false),
        (8, MEMBER, false),
        (ADMIN, 8, false),
    ] {
        assert_eq!(may(&s, a, b), want, "{a} moves {b}");
    }
    // Same rank: another moderator.
    s.ingest_remote(&[op_at(OWNER, &sid, t + 50, P::RoleChanged { peer_id: id(MEMBER), role: MemberRole::Moderator, priority: 3 })]);
    assert!(may(&s, MOD, MEMBER) && may(&s, MEMBER, MOD));
    // KICK_MEMBERS granted to plain members gives them nothing here.
    s.ingest_remote(&[
        op_at(OWNER, &sid, t + 60, P::RoleChanged { peer_id: id(MEMBER), role: MemberRole::Member, priority: 3 }),
        op_at(OWNER, &sid, t + 61, P::RoleChanged { peer_id: id(MOD), role: MemberRole::Member, priority: 3 }),
        op_at(OWNER, &sid, t + 62, P::RolePermissionsChanged { role: "member".into(), permissions: Permission::KICK_MEMBERS }),
    ]);
    assert!(s.has_permission(&id(MOD), Permission::KICK_MEMBERS), "precondition");
    assert!(!may(&s, MOD, MEMBER));
    // A moderator whose role lost the permission.
    s.ingest_remote(&[
        op_at(OWNER, &sid, t + 70, P::RoleChanged { peer_id: id(MOD), role: MemberRole::Moderator, priority: 3 }),
        op_at(OWNER, &sid, t + 71, P::RolePermissionsChanged { role: "moderator".into(), permissions: Permission::SEND_MESSAGES }),
    ]);
    assert!(!may(&s, MOD, MEMBER));
}
