//! HOL-SEC-260..266 (DESIGN sections 35, 57): a 0.14.4 replica and ours differ only
//! where the table says. The 0.14.4 column folds with the 275, 272 and 271 rules on and
//! every 260-266 rule off. Floors are not in this column (dominance has no 0.14 switch):
//! a 0.14 replica holds no floor, which `floor_tests` covers.

use super::*;
use crate::crdt::limits;
use crate::crdt::testkeys::keys;

#[test]
fn a_014_style_fold_and_ours_differ_only_where_the_table_says() {
    let _switches = limits::test_switches();
    let (kp, owner, pk) = keys(1);
    let (mut s, _) = ServerState::found("Table".into(), owner.clone(), kp, pk);
    let member = keys(2).1;
    let add = s.create_op(CrdtPayload::MemberAdded { peer_id: member.clone(), display_name: "m".into(), follow: None, ask: None });
    s.apply_op(&add).unwrap();
    let ch = s.channels.keys().next().cloned().expect("the founding channel");
    let p = |payload| payload;
    // (row, op, 0.15 allows, 0.14.4 allows)
    let rows: Vec<(&str, CrdtPayload, bool, bool)> = vec![
        ("control: a listed setting", p(CrdtPayload::ServerSettingChanged { key: "description".into(), value: "hi".into() }), true, true),
        ("settings: an unknown key", p(CrdtPayload::ServerSettingChanged { key: "made_up".into(), value: "x".into() }), false, true),
        ("settings: an over-long value", p(CrdtPayload::ServerSettingChanged { key: "is_nsfw".into(), value: "t".repeat(4096) }), false, true),
        ("server name: over-long", p(CrdtPayload::ServerRenamed { new_name: "n".repeat(101) }), false, true),
        ("channel names: over-long", p(CrdtPayload::ChannelRenamed { channel_id: ch.clone(), new_name: "n".repeat(500) }), false, true),
        ("grants: a missing channel", p(CrdtPayload::ChannelGrantSet { channel_id: "gone".into(), peer_id: member.clone(), expires_at: u64::MAX }), false, true),
        ("grants: an id with no record", p(CrdtPayload::ChannelGrantSet { channel_id: ch.clone(), peer_id: keys(9).1, expires_at: u64::MAX }), false, true),
        ("nicknames: over-long", p(CrdtPayload::NicknameChanged { peer_id: owner.clone(), nickname: "n".repeat(500) }), false, true),
        ("sanctions: a malformed target", p(CrdtPayload::MemberMuted { peer_id: "x".repeat(300), expires_at: u64::MAX }), false, true),
        ("sanctions: a kick of an id with no record", p(CrdtPayload::MemberRemoved { peer_id: keys(9).1, seen: None }), false, true),
        ("sanctions: an unban with no ban", p(CrdtPayload::MemberUnbanned { peer_id: member.clone() }), false, true),
        ("emotes: removing one that is not there", p(CrdtPayload::EmojiRemoved { name: "ghost".into() }), false, true),
        ("labels: deleting one that is not there", p(CrdtPayload::LabelDeleted { label_id: "ghost".into() }), false, true),
    ];
    let verdicts = |s: &mut ServerState| -> Vec<bool> {
        rows.iter().map(|(_, payload, _, _)| {
            let op = s.create_op(payload.clone());
            s.op_allowed_by_rules(&op)
        }).collect()
    };
    let ours = verdicts(&mut s.clone());
    limits::fold_as_014("*", true);
    let old = verdicts(&mut s.clone());
    limits::clear_for_test();
    for (i, (row, _, want_ours, want_old)) in rows.iter().enumerate() {
        assert_eq!((ours[i], old[i]), (*want_ours, *want_old), "row \"{row}\" (0.15, 0.14.4)");
    }
}
