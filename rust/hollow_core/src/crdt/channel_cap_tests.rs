//! HOL-SEC-260 and -263: live caps, remembered ids, removals of live elements only and
//! bounded fields, each judged in the rules (layer 1) and again where ops apply without
//! them (layer 2).

use super::*;
use crate::crdt::limits::{self, MAX_CHANNELS, MAX_CHANNEL_SLOTS, MAX_LABELS, MAX_LABEL_SLOTS};
use crate::crdt::testkeys::{keys, owned_state};

fn owner() -> (ServerState, String) {
    owned_state("s1", "Caps", 1)
}

fn add(id: &str) -> CrdtPayload {
    CrdtPayload::ChannelAdded { channel_id: id.into(), name: id.into(), category: None, channel_type: "text".into() }
}

/// Author `payload` as the owner: whether the rules let it, and the op (applied when they did).
fn try_op(s: &mut ServerState, payload: CrdtPayload) -> bool {
    let op = s.create_op(payload);
    let ok = s.op_allowed_by_rules(&op);
    if ok {
        s.apply_op(&op).unwrap();
    }
    ok
}

/// Apply `payload` as the owner without the rules, as the re-fold's held ops do.
fn apply_bare(s: &mut ServerState, payload: CrdtPayload) {
    let op = s.create_op(payload);
    s.apply_op(&op).unwrap();
}

fn fill_channels(s: &mut ServerState, n: usize) {
    let have = s.channels.len();
    for i in have..n {
        assert!(try_op(s, add(&format!("c{i}"))), "channel {i} fits");
    }
}

#[test]
fn channels_are_capped_in_the_fold() {
    let (mut s, _) = owner();
    fill_channels(&mut s, MAX_CHANNELS);
    assert!(!try_op(&mut s, add("one-more")), "the 501st is refused");
    assert_eq!(s.channels.len(), MAX_CHANNELS);
    assert!(try_op(&mut s, add("c3")), "a repeat add of a live channel at the cap passes");
    assert!(try_op(&mut s, CrdtPayload::ChannelRemoved { channel_id: "c3".into() }));
    assert!(try_op(&mut s, add("one-more")), "a removal frees a live place");
}

#[test]
fn a_removal_frees_a_live_place_and_a_fresh_id_needs_a_slot() {
    let (mut s, _) = owner();
    let mut i = 0;
    while s.stamps.channels.len() + s.channels.keys().filter(|c| !s.stamps.channels.contains_key(*c)).count() < MAX_CHANNEL_SLOTS {
        let id = format!("churn{i}");
        assert!(try_op(&mut s, add(&id)));
        assert!(try_op(&mut s, CrdtPayload::ChannelRemoved { channel_id: id }));
        i += 1;
    }
    assert!(!try_op(&mut s, add("fresh")), "a fresh id past the slots is refused");
    assert!(try_op(&mut s, add("churn0")), "a remembered id comes back");
}

#[test]
fn a_removal_names_a_live_channel() {
    let (mut s, _) = owner();
    for id in ["never-made".to_string(), "x".repeat(1 << 20)] {
        assert!(!try_op(&mut s, CrdtPayload::ChannelRemoved { channel_id: id.clone() }));
        apply_bare(&mut s, CrdtPayload::ChannelRemoved { channel_id: id.clone() });
        assert!(!s.stamps.channels.contains_key(&id), "no stamp minted for a channel that is not there");
    }
}

#[test]
fn channel_names_categories_and_label_lists_are_bounded() {
    let (mut s, _) = owner();
    let long = "n".repeat(limits::MAX_NAME_CHARS + 1);
    let with = |name: &str, category: Option<&str>| CrdtPayload::ChannelAdded {
        channel_id: "c".into(), name: name.into(), category: category.map(str::to_string), channel_type: "text".into(),
    };
    for (payload, why) in [
        (with(&long, None), "a long name"),
        (with("a\u{7}b", None), "a control character"),
        (with("", None), "an empty name"),
        (with("ok", Some(&long)), "a long category"),
        (with("ok", Some("")), "an empty category"),
    ] {
        assert!(!try_op(&mut s, payload), "{why} is refused");
    }
    assert!(try_op(&mut s, with(&"é".repeat(limits::MAX_NAME_CHARS), Some("👨‍👩‍👧"))), "100 characters and a ZWJ emoji pass");
    let rename = |name: String| CrdtPayload::ChannelRenamed { channel_id: "c".into(), new_name: name };
    assert!(!try_op(&mut s, rename(long.clone())));
    assert!(try_op(&mut s, rename("fine".into())));
    let labels = |n: usize| (0..n).map(|i| format!("lbl-{i:08x}")).collect::<Vec<_>>();
    let vis = |labels: Vec<String>| CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: "c".into(), labels };
    let post = |labels: Vec<String>| CrdtPayload::ChannelPostingLabelsChanged { channel_id: "c".into(), labels };
    assert!(try_op(&mut s, vis(labels(limits::MAX_CHANNEL_LABELS))));
    assert!(!try_op(&mut s, vis(labels(limits::MAX_CHANNEL_LABELS + 1))), "17 labels");
    assert!(!try_op(&mut s, post(vec!["lbl-1".into(), "lbl-1".into()])), "a repeated label");
    assert!(!try_op(&mut s, post(vec!["no spaces".into()])), "not a label id");
    assert!(try_op(&mut s, post(labels(2))));
}

#[test]
fn emote_sticker_and_label_removals_name_live_elements() {
    let (mut s, _) = owner();
    let hash = "a".repeat(64);
    for payload in [
        CrdtPayload::EmojiRemoved { name: "ghost".into() },
        CrdtPayload::StickerRemoved { hash: hash.clone() },
        CrdtPayload::LabelDeleted { label_id: "lbl-00000001".into() },
    ] {
        assert!(!try_op(&mut s, payload.clone()), "{payload:?} names nothing live");
        apply_bare(&mut s, payload);
    }
    assert!(s.stamps.emotes.is_empty() && s.stamps.stickers.is_empty() && s.stamps.labels.is_empty(), "nothing minted");
}

#[test]
fn apply_lands_no_channel_past_the_cap_or_the_slots() {
    let (mut s, _) = owner();
    fill_channels(&mut s, MAX_CHANNELS);
    apply_bare(&mut s, add("past-cap"));
    assert!(!s.channels.contains_key("past-cap") && !s.stamps.channels.contains_key("past-cap"));
}

fn emote(name: &str) -> CrdtPayload {
    CrdtPayload::EmojiAdded { name: name.into(), hash: "b".repeat(64), animated: false }
}

fn sticker(i: usize) -> CrdtPayload {
    CrdtPayload::StickerAdded { hash: format!("{i:064x}"), name: "s".into(), pack: "p".into(), animated: false, w: 1, h: 1 }
}

#[test]
fn emotes_past_50_are_refused_in_the_fold_and_a_readd_passes() {
    let (mut s, _) = owner();
    for i in 0..MAX_SERVER_EMOTES {
        assert!(try_op(&mut s, emote(&format!("e{i}"))));
    }
    assert!(!try_op(&mut s, emote("one_more")));
    apply_bare(&mut s, emote("one_more"));
    assert!(!s.emotes.contains_key("one_more"), "the apply layer holds the cap too");
    assert!(try_op(&mut s, emote("e7")), "a re-add of a live one passes");
    assert!(try_op(&mut s, CrdtPayload::EmojiRemoved { name: "e7".into() }));
    assert!(try_op(&mut s, emote("one_more")));
}

#[test]
fn stickers_past_50_are_refused_in_the_fold() {
    let (mut s, _) = owner();
    for i in 0..MAX_SERVER_STICKERS {
        assert!(try_op(&mut s, sticker(i)));
    }
    assert!(!try_op(&mut s, sticker(999)));
    apply_bare(&mut s, sticker(999));
    assert_eq!(s.stickers.len(), MAX_SERVER_STICKERS);
    assert!(try_op(&mut s, sticker(3)), "a re-add of a live one passes");
}

fn label(i: usize) -> CrdtPayload {
    CrdtPayload::LabelCreated { label_id: format!("lbl-{i:08x}"), name: "L".into(), color: "#a0b0c0".into(), access: false }
}

#[test]
fn a_label_id_is_at_most_16_bytes() {
    let (mut s, _) = owner();
    let make = |id: String| CrdtPayload::LabelCreated { label_id: id, name: "L".into(), color: "#a0b0c0".into(), access: false };
    assert!(try_op(&mut s, make("l".repeat(limits::MAX_LABEL_ID_BYTES))));
    assert!(!try_op(&mut s, make("l".repeat(limits::MAX_LABEL_ID_BYTES + 1))));
    s.stamps.labels.insert("l".repeat(limits::MAX_LABEL_ID_BYTES + 1), Default::default());
    s.retain_bounded();
    assert!(s.stamps.labels.keys().all(|k| k.len() <= limits::MAX_LABEL_ID_BYTES), "a whole state keeps no longer id");
}

#[test]
fn labels_are_capped_and_their_fields_bounded() {
    let (mut s, _) = owner();
    for i in 0..MAX_LABELS {
        assert!(try_op(&mut s, label(i)));
    }
    assert!(!try_op(&mut s, label(MAX_LABELS)), "the 101st label");
    assert!(try_op(&mut s, label(5)), "a repeat create of a live label");
    let made = |id: &str, name: &str, color: &str| CrdtPayload::LabelCreated {
        label_id: id.into(), name: name.into(), color: color.into(), access: false,
    };
    assert!(try_op(&mut s, CrdtPayload::LabelDeleted { label_id: format!("lbl-{:08x}", 5) }));
    assert!(!try_op(&mut s, made("bad id", "L", "#fff")), "an id no label carries");
    assert!(!try_op(&mut s, made("lbl-x", &"n".repeat(limits::MAX_NAME_CHARS + 1), "#fff")), "a long name");
    assert!(!try_op(&mut s, made("lbl-x", "L", &"#".repeat(limits::MAX_LABEL_COLOR_BYTES + 1))), "a long color");
    assert!(!try_op(&mut s, made("lbl-x", "L", "#f\u{7}f")), "a control character in the color");
    assert!(try_op(&mut s, made("lbl-x", "L", "#fff")));
    let update = |name: &str| CrdtPayload::LabelUpdated { label_id: "lbl-x".into(), name: name.into(), color: "#fff".into(), access: Some(false) };
    assert!(!try_op(&mut s, update("")));
    assert!(try_op(&mut s, update("M")));
}

#[test]
fn a_fresh_label_id_needs_a_slot() {
    let (mut s, _) = owner();
    for i in 0..MAX_LABEL_SLOTS {
        assert!(try_op(&mut s, label(i)));
        assert!(try_op(&mut s, CrdtPayload::LabelDeleted { label_id: format!("lbl-{i:08x}") }));
    }
    assert!(!try_op(&mut s, label(MAX_LABEL_SLOTS)), "a fresh id past the slots");
    assert!(try_op(&mut s, label(0)), "a remembered id comes back");
}

/// A member `tag` of `s`, admitted by the owner.
fn member(s: &mut ServerState, tag: u8) -> String {
    let (kp, id, _) = keys(tag);
    let ask = crate::crdt::operations::JoinAsk::sign("s1", 1, &kp);
    apply_bare(s, CrdtPayload::MemberAdded { peer_id: id.clone(), display_name: "m".into(), follow: None, ask: Some(ask) });
    assert!(s.is_member(&id));
    id
}

fn assign(id: &str, m: &str) -> CrdtPayload {
    CrdtPayload::LabelAssigned { label_id: id.into(), peer_id: m.into() }
}

fn unassign(id: &str, m: &str) -> CrdtPayload {
    CrdtPayload::LabelUnassigned { label_id: id.into(), peer_id: m.into() }
}

fn lbl(i: usize) -> String {
    format!("lbl-{i:08x}")
}

#[test]
fn an_unassignment_names_an_assigned_label() {
    let (mut s, _) = owner();
    let m = member(&mut s, 5);
    assert!(try_op(&mut s, label(1)));
    assert!(!try_op(&mut s, unassign(&lbl(1), &m)), "not assigned");
    assert!(!s.stamps.assigned.get(&m).is_some_and(|a| a.contains_key(&lbl(1))));
    assert!(try_op(&mut s, assign(&lbl(1), &m)));
    assert!(try_op(&mut s, unassign(&lbl(1), &m)));
}

#[test]
fn a_dead_assignment_can_be_unassigned() {
    let (mut s, _) = owner();
    let m = member(&mut s, 5);
    assert!(try_op(&mut s, label(1)));
    assert!(try_op(&mut s, assign(&lbl(1), &m)));
    // A label gone under its assignment (an older checkpoint, a legacy arrival order).
    s.labels.remove(&lbl(1));
    assert!(try_op(&mut s, unassign(&lbl(1), &m)), "a dead assignment stays removable");
}

#[test]
fn a_members_labels_are_capped_and_dead_ones_never_fill_it() {
    let (mut s, _) = owner();
    let m = member(&mut s, 5);
    for i in 0..limits::MAX_LABELS_PER_MEMBER + 1 {
        assert!(try_op(&mut s, label(i)));
    }
    for i in 0..limits::MAX_LABELS_PER_MEMBER {
        assert!(try_op(&mut s, assign(&lbl(i), &m)));
    }
    let next = lbl(limits::MAX_LABELS_PER_MEMBER);
    assert!(!try_op(&mut s, assign(&next, &m)), "the 17th live label");
    assert!(try_op(&mut s, assign(&lbl(2), &m)), "a repeat of a held one");
    s.labels.remove(&lbl(0));
    assert!(try_op(&mut s, assign(&next, &m)), "a dead assignment fills no live place");
}

#[test]
fn a_members_remembered_labels_are_capped() {
    let (mut s, _) = owner();
    let m = member(&mut s, 5);
    for i in 0..limits::MAX_REMEMBERED_LABELS_PER_MEMBER + 1 {
        assert!(try_op(&mut s, label(i)));
    }
    for i in 0..limits::MAX_REMEMBERED_LABELS_PER_MEMBER {
        assert!(try_op(&mut s, assign(&lbl(i), &m)));
        assert!(try_op(&mut s, unassign(&lbl(i), &m)));
    }
    assert!(!try_op(&mut s, assign(&lbl(limits::MAX_REMEMBERED_LABELS_PER_MEMBER), &m)), "a fresh one past the remembered cap");
    assert!(try_op(&mut s, assign(&lbl(0), &m)), "a remembered one");
}

/// A member's own toggles fill only their share of the remembered labels: staff can
/// still give that member an access label (HOL-SEC-263).
#[test]
fn a_members_own_toggles_leave_staff_room_for_an_access_label() {
    let (mut s, _) = owner();
    let m = member(&mut s, 5);
    let toggle = |s: &mut ServerState, payload: CrdtPayload| {
        let op = by(s, &m, payload);
        let ok = s.op_allowed_by_rules(&op);
        if ok {
            s.apply_op(&op).unwrap();
        }
        ok
    };
    assert_eq!(
        (limits::MAX_SELF_REMEMBERED_LABELS, limits::MAX_REMEMBERED_LABELS_PER_MEMBER),
        (12, 20),
        "the member's own share, and staff's 8 past it (HOL-SEC-263)",
    );
    for i in 0..limits::MAX_SELF_REMEMBERED_LABELS + 1 {
        assert!(try_op(&mut s, label(i)));
    }
    for i in 0..limits::MAX_SELF_REMEMBERED_LABELS {
        assert!(toggle(&mut s, assign(&lbl(i), &m)), "own toggle {i}");
        assert!(toggle(&mut s, unassign(&lbl(i), &m)));
    }
    assert!(!toggle(&mut s, assign(&lbl(limits::MAX_SELF_REMEMBERED_LABELS), &m)), "a fresh toggle past the member's share");
    assert!(toggle(&mut s, assign(&lbl(0), &m)), "a remembered one still toggles");

    let access = CrdtPayload::LabelCreated { label_id: "lbl-acc00001".into(), name: "A".into(), color: "#a0b0c0".into(), access: true };
    assert!(try_op(&mut s, access));
    assert!(try_op(&mut s, assign("lbl-acc00001", &m)), "staff still gives the member an access label");
    let admin = member(&mut s, 6);
    apply_bare(&mut s, CrdtPayload::RoleChanged { peer_id: admin.clone(), role: MemberRole::Admin, priority: MemberRole::Admin.priority() });
    let by_admin = by(&s, &admin, assign(&lbl(limits::MAX_SELF_REMEMBERED_LABELS), &m));
    assert!(s.op_allowed_by_rules(&by_admin), "any MANAGE_ROLES author has the staff room");
}

/// In fold order (HLC): the assignment, then the leave, then a rejoin.
#[test]
fn a_leave_clears_the_members_labels_and_a_rejoin_has_none() {
    let (mut s, _) = owner();
    let (kp, m, _) = keys(5);
    let _ = member(&mut s, 5);
    assert!(try_op(&mut s, label(1)));
    assert!(try_op(&mut s, label(2)));
    assert!(try_op(&mut s, assign(&lbl(1), &m)));
    assert!(try_op(&mut s, assign(&lbl(2), &m)));
    s.labels.remove(&lbl(2));
    let at = s.hlc.as_ref().unwrap().latest().physical_ms + 10;
    let left = CrdtOp {
        server_id: "s1".into(),
        hlc: HlcTimestamp { physical_ms: at, counter: 0, actor: m.clone() },
        author: m.clone(),
        payload: CrdtPayload::MemberRemoved { peer_id: m.clone(), seen: None },
        auth: None,
        dev: None,
    };
    s.apply_op(&left).unwrap();
    assert!(!s.label_assignments.contains_key(&m), "the leave took its labels, the dead one too");
    assert!(s.stamps.assigned[&m].values().all(|stamp| *stamp == left.hlc), "as stamped unassignments");
    let ask = crate::crdt::operations::JoinAsk::sign("s1", i64::try_from(at).unwrap() + 1, &kp);
    apply_bare(&mut s, CrdtPayload::MemberAdded { peer_id: m.clone(), display_name: "m".into(), follow: None, ask: Some(ask) });
    assert!(s.is_member(&m));
    assert!(!s.label_assignments.contains_key(&m), "a rejoined member has no old labels");
}

#[test]
fn a_member_cannot_set_a_nickname_past_64_chars_or_a_long_twitch_name() {
    let (mut s, owner) = owner();
    let nick = |n: String| CrdtPayload::NicknameChanged { peer_id: owner.clone(), nickname: n };
    assert!(try_op(&mut s, nick("😀".repeat(limits::MAX_NICKNAME_CHARS))), "64 characters, four bytes each");
    assert!(try_op(&mut s, nick(String::new())), "empty clears");
    assert!(!try_op(&mut s, nick("n".repeat(limits::MAX_NICKNAME_CHARS + 1))));
    assert!(!try_op(&mut s, nick("a\nb".into())), "a control character");
    let tw = |n: String| CrdtPayload::TwitchUsernameChanged { peer_id: owner.clone(), twitch_username: n };
    assert!(try_op(&mut s, tw("a".repeat(limits::MAX_TWITCH_NAME_BYTES))));
    assert!(!try_op(&mut s, tw("a".repeat(limits::MAX_TWITCH_NAME_BYTES + 1))));
    assert!(!try_op(&mut s, tw("a\u{0}".into())));
}

/// A moderator `tag` of `s`.
fn moderator(s: &mut ServerState, tag: u8) -> String {
    let id = member(s, tag);
    apply_bare(s, CrdtPayload::RoleChanged { peer_id: id.clone(), role: MemberRole::Moderator, priority: MemberRole::Moderator.priority() });
    id
}

/// `payload` authored by `author` at a clock past everything `s` holds.
fn by(s: &ServerState, author: &str, payload: CrdtPayload) -> CrdtOp {
    let at = s.hlc.as_ref().unwrap().latest().physical_ms + 1;
    CrdtOp { server_id: "s1".into(), hlc: HlcTimestamp { physical_ms: at, counter: 0, actor: author.into() }, author: author.into(), payload, auth: None, dev: None }
}

fn ban(id: &str) -> CrdtPayload {
    CrdtPayload::MemberBanned { peer_id: id.into(), seen: None }
}

#[test]
fn an_unban_names_a_ban() {
    let (mut s, owner) = owner();
    let stranger = keys(40).1;
    assert!(!try_op(&mut s, CrdtPayload::MemberUnbanned { peer_id: stranger.clone() }), "no ban to lift");
    assert!(try_op(&mut s, ban(&stranger)));
    assert!(try_op(&mut s, CrdtPayload::MemberUnbanned { peer_id: stranger.clone() }));
    assert!(!try_op(&mut s, CrdtPayload::MemberUnbanned { peer_id: stranger }), "lifted already");
    let _ = owner;
}

#[test]
fn prebans_are_a_share_per_staff_author_and_the_owner_always_prebans() {
    let (mut s, _) = owner();
    let (m1, m2) = (moderator(&mut s, 5), moderator(&mut s, 6));
    let fill = |s: &mut ServerState, who: &str, from: u32| {
        for n in from..from + limits::PREBANS_PER_AUTHOR as u32 {
            let op = by(s, who, ban(&crate::crdt::testkeys::keys_n(n).1));
            assert!(s.op_allowed_by_rules(&op), "pre-ban {n} fits");
            s.apply_op(&op).unwrap();
        }
    };
    fill(&mut s, &m1, 1000);
    let next = crate::crdt::testkeys::keys_n(5000).1;
    assert!(!s.op_allowed_by_rules(&by(&s, &m1, ban(&next))), "one moderator's 65th pre-ban");
    assert!(s.op_allowed_by_rules(&by(&s, &m2, ban(&next))), "another moderator's share is its own");
    let recorded = member(&mut s, 7);
    assert!(s.op_allowed_by_rules(&by(&s, &m1, ban(&recorded))), "a ban of a recorded identity needs no room");
    assert!(try_op(&mut s, ban(&next)), "the owner always pre-bans");
    let owner_id = s.current_owner().unwrap();
    for n in 6000..6000 + limits::PREBANS_PER_AUTHOR as u32 + 1 {
        let op = by(&s, &owner_id, ban(&crate::crdt::testkeys::keys_n(n).1));
        assert!(s.op_allowed_by_rules(&op), "the owner's pre-ban {n} is past any share");
        s.apply_op(&op).unwrap();
    }
    let lifted = crate::crdt::testkeys::keys_n(1000).1;
    let op = by(&s, &m1, CrdtPayload::MemberUnbanned { peer_id: lifted });
    assert!(s.op_allowed_by_rules(&op));
    s.apply_op(&op).unwrap();
    let other = crate::crdt::testkeys::keys_n(5001).1;
    assert!(s.op_allowed_by_rules(&by(&s, &m1, ban(&other))), "an unban frees the author's room");
}

/// All staff together hold at most `MAX_STAFF_PREBANS` pre-bans, so many moderators cannot
/// fill a checkpoint with them; the owner stays exempt (HOL-SEC-264).
#[test]
fn all_staff_prebans_share_one_server_budget() {
    let (mut s, _) = owner();
    let staff = limits::MAX_STAFF_PREBANS.div_ceil(limits::PREBANS_PER_AUTHOR);
    let mods: Vec<String> = (0..=staff).map(|i| moderator(&mut s, 10 + i as u8)).collect();
    let mut n = 10_000u32;
    for (i, m) in mods.iter().take(staff).enumerate() {
        let share = (limits::MAX_STAFF_PREBANS - i * limits::PREBANS_PER_AUTHOR).min(limits::PREBANS_PER_AUTHOR);
        for _ in 0..share {
            let op = by(&s, m, ban(&crate::crdt::testkeys::keys_n(n).1));
            assert!(s.op_allowed_by_rules(&op), "pre-ban {n} fits");
            s.apply_op(&op).unwrap();
            n += 1;
        }
    }
    let next = crate::crdt::testkeys::keys_n(n).1;
    assert!(!s.op_allowed_by_rules(&by(&s, &mods[staff], ban(&next))), "a fresh moderator's pre-ban past the staff budget");
    assert!(try_op(&mut s, ban(&next)), "the owner always pre-bans");
    let op = by(&s, &mods[0], CrdtPayload::MemberUnbanned { peer_id: crate::crdt::testkeys::keys_n(10_000).1 });
    s.apply_op(&op).unwrap();
    assert!(s.op_allowed_by_rules(&by(&s, &mods[staff], ban(&crate::crdt::testkeys::keys_n(n + 1).1))), "an unban frees room");
}

/// The share counts pre-bans in force only: a ban of a recorded identity and a re-ban
/// of one banned already take no room (HOL-SEC-264).
#[test]
fn bans_of_recorded_identities_and_re_bans_take_no_share() {
    let (mut s, _) = owner();
    let m1 = moderator(&mut s, 5);
    let recorded = member(&mut s, 7);
    let op = by(&s, &m1, ban(&recorded));
    assert!(s.op_allowed_by_rules(&op));
    s.apply_op(&op).unwrap();
    for n in 1000..1000 + limits::PREBANS_PER_AUTHOR as u32 {
        let op = by(&s, &m1, ban(&crate::crdt::testkeys::keys_n(n).1));
        assert!(s.op_allowed_by_rules(&op), "pre-ban {n} fits beside a member's ban");
        s.apply_op(&op).unwrap();
    }
    let again = crate::crdt::testkeys::keys_n(1000).1;
    assert!(s.op_allowed_by_rules(&by(&s, &m1, ban(&again))), "a re-ban of an id banned in force at a full share");
}

/// An owner-signed op at `ms`.
fn signed_at(sid: &str, ms: u64, payload: CrdtPayload) -> CrdtOp {
    let (kp, id, pk) = keys(1);
    let mut op = CrdtOp { server_id: sid.into(), hlc: HlcTimestamp { physical_ms: ms, counter: 0, actor: id.clone() }, author: id, payload, auth: None, dev: None };
    op.sign(&kp, &pk);
    op
}

/// An add refused at a cap is held; a removal that frees its room, older than the add
/// but arriving after it at the tail, must judge it again, or replicas differ by arrival
/// order until something else rebuilds (HOL-SEC-260, -263).
#[test]
fn a_held_add_lands_when_an_older_removal_arrives_at_the_tail() {
    let (kp, oid, pk) = keys(1);
    let (_, founding) = ServerState::found("S".into(), oid.clone(), kp, pk);
    let sid = founding.server_id.clone();
    let t = founding.hlc.physical_ms;
    let replica = || {
        let (kp, id, pk) = keys(9);
        let mut s = ServerState::skeleton(sid.clone());
        s.set_hlc(crate::crdt::hlc::Hlc::new(id));
        s.set_signer(kp, pk);
        s.ingest_remote(std::slice::from_ref(&founding));
        s
    };
    let have = replica().channels.len();
    let mut full: Vec<CrdtOp> = (have..MAX_CHANNELS).map(|i| signed_at(&sid, t + 1 + i as u64, add(&format!("c{i}")))).collect();
    full.extend((0..MAX_SERVER_EMOTES).map(|i| signed_at(&sid, t + 1000 + i as u64, emote(&format!("e{i}")))));
    let cases = [
        ("channel", signed_at(&sid, t + 2000, CrdtPayload::ChannelRemoved { channel_id: format!("c{have}") }), signed_at(&sid, t + 2001, add("fresh"))),
        ("emote", signed_at(&sid, t + 2000, CrdtPayload::EmojiRemoved { name: "e0".into() }), signed_at(&sid, t + 2001, emote("fresh"))),
    ];
    for (what, removal, late_add) in cases {
        let mut s = replica();
        s.ingest_remote(&full);
        s.ingest_remote(std::slice::from_ref(&late_add));
        assert!(!s.op_log.iter().any(|o| o.hlc == late_add.hlc), "precondition: the {what} past the cap is held");
        s.ingest_remote(std::slice::from_ref(&removal));
        let mut control = replica();
        control.ingest_remote(&full.iter().chain([&removal, &late_add]).cloned().collect::<Vec<_>>());
        assert!(control.op_log.iter().any(|o| o.hlc == late_add.hlc), "control: in clock order the {what} fits");
        assert!(s.op_log.iter().any(|o| o.hlc == late_add.hlc), "the held {what} stayed held after an older removal freed its room");
    }
}

// b-planned015
/// HOL-SEC-263: the emote, label and per-member label caps are judged at each op's own
/// point in the fold, so replicas taking the same ops in any order (one by one, reversed,
/// one batch, or the removal that frees room last, at the tail) keep the same emotes,
/// labels and assignments and the same log.
#[test]
fn two_replicas_agree_on_emotes_and_labels_in_different_orders() {
    let (kp, oid, pk) = keys(1);
    let (_, founding) = ServerState::found("S".into(), oid, kp, pk);
    let sid = founding.server_id.clone();
    let t = founding.hlc.physical_ms;
    let (mkp, m, _) = keys(5);
    let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &mkp);
    let admitted = signed_at(&sid, t + 1, CrdtPayload::MemberAdded { peer_id: m.clone(), display_name: "m".into(), follow: None, ask: Some(ask) });
    let at = |ms: u64, payload: CrdtPayload| signed_at(&sid, t + ms, payload);
    let replica = |tag: u8| {
        let (kp, id, pk) = keys(tag);
        let mut s = ServerState::skeleton(sid.clone());
        s.set_hlc(crate::crdt::hlc::Hlc::new(id));
        s.set_signer(kp, pk);
        s
    };
    let log_keys = |s: &ServerState| s.op_log.iter().map(|o| (o.author.clone(), o.hlc.clone())).collect::<Vec<_>>();
    let folded = |s: &ServerState, op: &CrdtOp| s.op_log.iter().any(|o| o.author == op.author && o.hlc == op.hlc);

    // Each family fills its cap, then a removal, an add that fits only once the removal
    // folds, and one more past the cap: (history, the family's ops, its removal, its over-cap add).
    let mut emote_ops: Vec<CrdtOp> = (0..MAX_SERVER_EMOTES).map(|i| at(10 + i as u64, emote(&format!("e{i}")))).collect();
    let emote_cut = at(100, CrdtPayload::EmojiRemoved { name: "e0".into() });
    let emote_over = at(102, emote("over"));
    emote_ops.extend([emote_cut.clone(), at(101, emote("fits")), emote_over.clone()]);
    let mut label_ops: Vec<CrdtOp> = (0..MAX_LABELS).map(|i| at(200 + i as u64, label(i))).collect();
    let label_cut = at(400, CrdtPayload::LabelDeleted { label_id: lbl(0) });
    let label_over = at(402, label(MAX_LABELS + 1));
    label_ops.extend([label_cut.clone(), at(401, label(MAX_LABELS)), label_over.clone()]);
    let per = limits::MAX_LABELS_PER_MEMBER;
    let made: Vec<CrdtOp> = (0..per + 3).map(|i| at(200 + i as u64, label(i))).collect();
    let mut assign_ops: Vec<CrdtOp> = (1..=per).map(|i| at(500 + i as u64, assign(&lbl(i), &m))).collect();
    let assign_cut = at(600, unassign(&lbl(1), &m));
    let assign_over = at(602, assign(&lbl(per + 2), &m));
    assign_ops.extend([assign_cut.clone(), at(601, assign(&lbl(per + 1), &m)), assign_over.clone()]);
    let base = vec![founding.clone(), admitted.clone()];
    let with_labels: Vec<CrdtOp> = base.iter().chain(&made).cloned().collect();
    let families = [
        ("emotes", base.clone(), emote_ops, emote_cut, emote_over),
        ("labels", base.clone(), label_ops, label_cut, label_over),
        ("assignments", with_labels, assign_ops, assign_cut, assign_over),
    ];

    for (family, history, ops, cut, over) in families {
        let one_by_one = |order: &[CrdtOp]| {
            let mut s = replica(9);
            s.ingest_remote(&history);
            for op in order {
                s.ingest_remote(std::slice::from_ref(op));
            }
            s
        };
        let in_order = ops.clone();
        let mut reversed = ops.clone();
        reversed.reverse();
        let mut cut_last: Vec<CrdtOp> = ops.iter().filter(|o| o.hlc != cut.hlc).cloned().collect();
        cut_last.push(cut.clone());
        let a = one_by_one(&in_order);
        let b = one_by_one(&reversed);
        let c = one_by_one(&cut_last);
        let mut d = replica(7);
        d.ingest_remote(&history.iter().chain(&ops).cloned().collect::<Vec<_>>());
        let view = |s: &ServerState| {
            let mut emotes: Vec<String> = s.emotes.keys().cloned().collect();
            emotes.sort();
            let mut labels: Vec<String> = s.labels.keys().cloned().collect();
            labels.sort();
            (emotes, labels, s.label_assignments.get(&m).cloned().unwrap_or_default())
        };
        for (order, s) in [("reversed", &b), ("removal last", &c), ("one batch", &d)] {
            assert_eq!(view(s), view(&a), "{family}, {order}: the replicas differ");
            assert_eq!(log_keys(s), log_keys(&a), "{family}, {order}: a different op log");
            assert!(!folded(s, &over), "{family}, {order}: the add past the cap folded");
        }
        let (emotes, labels, held) = view(&a);
        match family {
            "emotes" => assert!(emotes.len() == MAX_SERVER_EMOTES && emotes.contains(&"fits".to_string()) && !emotes.contains(&"e0".to_string())),
            "labels" => assert!(labels.len() == MAX_LABELS && labels.contains(&lbl(MAX_LABELS)) && !labels.contains(&lbl(0))),
            _ => assert!(held.len() == per && held.contains(&lbl(per + 1)) && !held.contains(&lbl(1)), "{held:?}"),
        }
    }
}
