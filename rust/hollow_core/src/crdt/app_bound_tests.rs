//! What the app's text fields let through is what the fold takes (HOL-SEC-261..263):
//! Flutter counts grapheme clusters, the fold counts Unicode scalars or UTF-8 bytes, so
//! the app measures each field the fold's way (`lib/src/core/fold_text.dart`).
//! One family emoji is ONE grapheme, 7 scalars and 25 bytes: the longest the app allows
//! passes, one more is refused here and never leaves the app.

use super::*;
use crate::crdt::limits;
use crate::crdt::testkeys::owned_state;

fn allowed(s: &mut ServerState, payload: CrdtPayload) -> bool {
    let op = s.create_op(payload);
    s.op_allowed_by_rules(&op)
}

const FAMILY: &str = "\u{1F468}\u{200D}\u{1F469}\u{200D}\u{1F467}\u{200D}\u{1F466}";

/// The most whole family emoji under `chars` scalars.
fn families_in_chars(chars: usize) -> usize {
    chars / FAMILY.chars().count()
}

#[test]
fn rev260_a_nickname_the_app_allows_is_accepted() {
    let (mut s, owner) = owned_state("s1", "Caps", 1);
    let n = families_in_chars(limits::MAX_NICKNAME_CHARS);
    let nick = |k: usize| CrdtPayload::NicknameChanged { peer_id: owner.clone(), nickname: FAMILY.repeat(k) };
    assert!(allowed(&mut s, nick(n)), "{n} family emoji fit the nickname the app allows");
    assert!(!allowed(&mut s, nick(n + 1)), "one more is past what the app lets through");
}

#[test]
fn rev260_a_server_name_the_app_allows_is_accepted() {
    let (mut s, _) = owned_state("s1", "Caps", 1);
    let n = families_in_chars(limits::MAX_SERVER_NAME_CHARS);
    assert!(allowed(&mut s, CrdtPayload::ServerRenamed { new_name: FAMILY.repeat(n) }));
    assert!(!allowed(&mut s, CrdtPayload::ServerRenamed { new_name: FAMILY.repeat(n + 1) }));
}

#[test]
fn rev260_a_description_the_app_allows_is_accepted() {
    let (mut s, _) = owned_state("s1", "Caps", 1);
    let max = limits::setting_bound("description").expect("a listed setting");
    let n = max / FAMILY.len();
    let describe = |k: usize| CrdtPayload::ServerSettingChanged { key: "description".into(), value: FAMILY.repeat(k) };
    assert!(allowed(&mut s, describe(n)), "{n} family emoji fit the description's bytes");
    assert!(!allowed(&mut s, describe(n + 1)));
}

#[test]
fn rev260_a_label_name_the_app_allows_is_accepted() {
    let (mut s, _) = owned_state("s1", "Caps", 1);
    let n = families_in_chars(limits::MAX_NAME_CHARS);
    let make = |id: &str, k: usize| CrdtPayload::LabelCreated {
        label_id: id.into(),
        name: FAMILY.repeat(k),
        color: "#ffffff".into(),
        access: false,
    };
    assert!(allowed(&mut s, make("lbl-00000001", n)));
    assert!(!allowed(&mut s, make("lbl-00000002", n + 1)));
}

#[test]
fn rev260_a_channel_and_category_name_the_app_allows_are_accepted() {
    let (mut s, _) = owned_state("s1", "Caps", 1);
    let n = families_in_chars(limits::MAX_NAME_CHARS);
    let add = |name: usize, category: usize| CrdtPayload::ChannelAdded {
        channel_id: "c1".into(),
        name: FAMILY.repeat(name),
        category: Some(FAMILY.repeat(category)),
        channel_type: "text".into(),
    };
    assert!(allowed(&mut s, add(n, n)));
    assert!(!allowed(&mut s, add(n + 1, 1)), "a long channel name");
    assert!(!allowed(&mut s, add(1, n + 1)), "a long category");
}

/// The app's measures name the fold's own numbers: a bound changed on one side only
/// would let the app send what the fold refuses, or refuse what it takes.
#[test]
fn the_apps_text_bounds_are_the_folds() {
    let dart = include_str!("../../../../lib/src/core/fold_text.dart");
    let constant = |name: &str| -> usize {
        let at = dart.find(&format!("static const int {name} = ")).unwrap_or_else(|| panic!("fold_text.dart names {name}"));
        let rest = &dart[at..];
        let value = &rest[rest.find("= ").unwrap() + 2..rest.find(';').unwrap()];
        value.replace('_', "").parse().unwrap_or_else(|_| panic!("{name} is a number"))
    };
    assert_eq!(constant("nicknameChars"), limits::MAX_NICKNAME_CHARS);
    assert_eq!(constant("serverNameChars"), limits::MAX_SERVER_NAME_CHARS);
    assert_eq!(constant("nameChars"), limits::MAX_NAME_CHARS);
    assert_eq!(constant("descriptionBytes"), limits::setting_bound("description").unwrap());
}
