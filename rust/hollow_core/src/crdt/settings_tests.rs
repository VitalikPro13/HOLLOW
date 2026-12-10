//! HOL-SEC-262: a server setting names a key this build knows, within its bound; the
//! server name and the channel layout are bounded; whole states drop what no op could
//! write.

use super::*;
use crate::crdt::limits::{self, setting_bound, SETTINGS};
use crate::crdt::testkeys::owned_state;

fn owner() -> (ServerState, String) {
    owned_state("s1", "Settings", 1)
}

fn set(key: &str, value: &str) -> CrdtPayload {
    CrdtPayload::ServerSettingChanged { key: key.into(), value: value.into() }
}

/// Author `payload` as the owner: whether the rules let it (applied when they did).
fn try_op(s: &mut ServerState, payload: CrdtPayload) -> bool {
    let op = s.create_op(payload);
    let ok = s.op_allowed_by_rules(&op);
    if ok {
        s.apply_op(&op).unwrap();
    }
    ok
}

/// A value the key's own format rule takes, padded to `len` where the format allows.
fn valid_value(key: &str) -> String {
    match key {
        "retention_files" | "retention_messages" => "365d".into(),
        "retention_files_since" | "retention_messages_since" | "max_members" | "relay_catchup_secs" => "1".into(),
        "voice_text_chat" => "true".into(),
        "home_relay" => "relay.example.org".into(),
        "fresh_member_pace" => "500".into(),
        _ => String::new(),
    }
}

#[test]
fn an_unknown_setting_key_is_refused() {
    let (mut s, _) = owner();
    let op = s.create_op(set("made_up_key", "x"));
    assert!(!s.op_allowed_by_rules(&op), "a key this build does not know");
    s.ingest_remote(std::slice::from_ref(&op));
    assert!(!s.settings.contains_key("made_up_key"));
}

#[test]
fn each_listed_setting_takes_values_up_to_its_bound() {
    let (mut s, _) = owner();
    for (key, max) in SETTINGS {
        let format = valid_value(key);
        if !format.is_empty() {
            assert!(try_op(&mut s, set(key, &format)), "{key}: a valid value");
            assert!(!try_op(&mut s, set(key, &"1".repeat(max + 1))), "{key}: past its bound");
            continue;
        }
        assert!(try_op(&mut s, set(key, &"a".repeat(*max))), "{key}: at its bound");
        assert!(!try_op(&mut s, set(key, &"a".repeat(max + 1))), "{key}: past its bound");
    }
}

#[test]
fn an_over_long_setting_value_keeps_the_previous_one() {
    let (mut s, _) = owner();
    assert!(try_op(&mut s, set("description", "hello")));
    let long = "d".repeat(setting_bound("description").unwrap() + 1);
    let op = s.create_op(set("description", &long));
    s.ingest_remote(std::slice::from_ref(&op));
    assert_eq!(s.settings["description"].read(), "hello");
}

#[test]
fn server_names_and_layouts_are_bounded() {
    let (mut s, _) = owner();
    let rename = |n: String| CrdtPayload::ServerRenamed { new_name: n };
    assert!(try_op(&mut s, rename("n".repeat(limits::MAX_SERVER_NAME_CHARS))));
    assert!(!try_op(&mut s, rename("n".repeat(limits::MAX_SERVER_NAME_CHARS + 1))));
    assert!(!try_op(&mut s, rename(String::new())));
    assert!(!try_op(&mut s, rename("a\nb".into())));
    let layout = |items: &[ChannelLayoutItem]| CrdtPayload::ChannelLayoutUpdated { layout_json: serde_json::to_string(items).unwrap() };
    let ch = |id: &str| ChannelLayoutItem::Channel { channel_id: id.into() };
    let full: Vec<ChannelLayoutItem> = (0..limits::MAX_LAYOUT_ITEMS).map(|_| ChannelLayoutItem::Separator).collect();
    assert!(try_op(&mut s, layout(&full)));
    let over: Vec<ChannelLayoutItem> = (0..=limits::MAX_LAYOUT_ITEMS).map(|_| ChannelLayoutItem::Separator).collect();
    assert!(!try_op(&mut s, layout(&over)));
    assert!(!try_op(&mut s, layout(&[ch("bad id")])), "a channel id past its shape");
    assert!(!try_op(&mut s, layout(&[ChannelLayoutItem::Category { name: "c".repeat(limits::MAX_NAME_CHARS + 1) }])));
    assert!(!try_op(&mut s, CrdtPayload::ChannelLayoutUpdated { layout_json: "not json".into() }), "a layout that never parses");
    assert!(try_op(&mut s, layout(&[ChannelLayoutItem::Category { name: String::new() }, ch("general")])));
}

#[test]
fn a_whole_state_drops_what_no_op_could_write() {
    let (mut s, _) = owner();
    let hlc = s.hlc.as_ref().unwrap().latest();
    let reg = |v: String| AdminLwwReg::new(v, hlc.clone(), 1);
    s.settings.insert("description".into(), reg("d".repeat(setting_bound("description").unwrap() + 1)));
    s.settings.insert("from_a_newer_build".into(), reg("small".into()));
    s.settings.insert("garbage".into(), reg("g".repeat(limits::MAX_UNKNOWN_SETTING_BYTES + 1)));
    s.settings.insert("is_nsfw".into(), reg("true".into()));
    s.nicknames.insert("m".into(), reg("n".repeat(limits::MAX_NICKNAME_CHARS + 1)));
    s.stamps.channels.insert("x".repeat(1 << 16), Default::default());
    s.stamps.emotes.insert("Not An Emote".into(), hlc.clone());
    s.stamps.labels.insert("Not A Label".into(), Default::default());
    s.twitch_usernames.insert("m".into(), reg("t".repeat(limits::MAX_TWITCH_NAME_BYTES + 1)));
    // A join snapshot is a whole state too: it trims on the way in.
    let snap = ServerState::accept_join_snapshot(s.lean_snapshot(), "s1", None).unwrap();
    assert!(!snap.settings.contains_key("description") && snap.nicknames.is_empty(), "a join snapshot kept what no op could write");
    s.retain_bounded();
    assert!(!s.settings.contains_key("description") && !s.settings.contains_key("garbage"));
    assert!(s.settings.contains_key("from_a_newer_build"), "a newer build's small key stays in a base it wrote");
    assert!(s.settings.contains_key("is_nsfw"));
    assert!(s.nicknames.is_empty());
    assert!(s.twitch_usernames.is_empty());
    assert!(s.stamps.channels.keys().all(|k| k.len() <= 64));
    assert!(s.stamps.emotes.is_empty());
    assert!(s.stamps.labels.is_empty());
}

/// The literal ending at the first `'` after each `marker`.
fn quoted_after(src: &str, marker: &str, keys: &mut Vec<String>) {
    for (at, _) in src.match_indices(marker) {
        let rest = &src[at + marker.len()..];
        if let Some(end) = rest.find('\'') {
            keys.push(rest[..end].to_string());
        }
    }
}

/// Every key the app writes through `updateServerSetting` is on the list (a newer key
/// written in Dart and refused here would never land).
#[test]
fn every_setting_the_app_writes_is_on_the_list() {
    let lib = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../lib/src");
    let read = |rel: &str| std::fs::read_to_string(lib.join(rel)).expect(rel).replace("\r\n", "\n");
    let mut keys = Vec::new();
    for rel in ["core/providers/server_settings_provider.dart", "ui/settings/server_template.dart"] {
        quoted_after(&read(rel), "key: '", &mut keys);
    }
    let access = read("ui/server_settings/pages/access_page.dart");
    quoted_after(&access, "_write({'", &mut keys);
    let list = access.split("static const _keys = [").nth(1).and_then(|r| r.split(']').next()).expect("the access keys");
    keys.extend(list.split(',').map(|k| k.trim().trim_matches('\'').to_string()).filter(|k| !k.is_empty()));
    quoted_after(&read("ui/server_settings/voice_chat_setting.dart"), "kVoiceTextChatKey = '", &mut keys);
    let files = read("ui/server_settings/pages/files_storage_page.dart");
    assert!(files.contains("key: '${key}_since'"), "the retention stamp is still written as <key>_since");
    for key in ["retention_files", "retention_messages"] {
        assert!(files.contains(&format!("'{key}'")), "{key} moved: update this guard");
        keys.push(key.into());
        keys.push(format!("{key}_since"));
    }
    keys.sort();
    keys.dedup();
    assert!(keys.len() >= 15, "the scan found too few keys to be real: {keys:?}");
    let missing: Vec<&String> = keys.iter().filter(|k| setting_bound(k).is_none()).collect();
    assert!(missing.is_empty(), "keys the app writes that the fold refuses: {missing:?}");
}

/// HOL-SEC-262 (DESIGN section 20): a key a newer build adds is refused and held in
/// memory here, never stored, shows nothing, and lands after this replica updates and a
/// catch-up hands the op over again.
#[test]
fn a_newer_builds_setting_parks_here_and_lands_after_the_upgrade() {
    let _switches = limits::test_switches();
    let (mut s, _) = owner();
    let op = s.create_op(set("newer_key", "on"));
    s.ingest_remote(std::slice::from_ref(&op));
    assert!(!s.settings.contains_key("newer_key"), "this build took a key it cannot read");
    // Held for the rebuilds of this run; after a restart the digest sync hands it back.
    assert!(
        s.held.iter().any(|(o, _)| o.content_hash() == op.content_hash())
            || s.stored.iter().any(|(o, k)| o.content_hash() == op.content_hash() && matches!(k, crate::crdt::fold::RowKind::Parked(_))),
        "the refused op was not kept for a later build",
    );
    // The update: this build now lists the key; the refused op is only held in RAM, so
    // it lands when a catch-up hands it over again (the digest sync after the restart).
    limits::learn_setting_for_test("newer_key", 16);
    s.held.clear(); // the restart into the new build
    s.ingest_remote(std::slice::from_ref(&op));
    limits::clear_for_test();
    assert_eq!(s.settings.get("newer_key").map(|r| r.read().clone()), Some("on".to_string()), "the parked op never landed after the upgrade");
}

#[test]
fn the_still_icon_takes_only_the_base64_its_reader_decodes() {
    let (mut s, _) = owner();
    assert!(try_op(&mut s, set(limits::SERVER_AVATAR_KEY, "UklGRg+/AA==")));
    assert!(try_op(&mut s, set(limits::SERVER_AVATAR_KEY, "")), "a clear");
    for bad in ["\"\"\"\"", "\\\\", "data:image/webp;base64,UklGRg==", "UklG Rg=="] {
        assert!(!try_op(&mut s, set(limits::SERVER_AVATAR_KEY, bad)), "{bad:?}");
    }
    let hlc = s.hlc.as_ref().unwrap().latest();
    s.settings.insert(limits::SERVER_AVATAR_KEY.into(), AdminLwwReg::new("\"".repeat(16), hlc.clone(), 1));
    s.retain_bounded();
    assert!(!s.settings.contains_key(limits::SERVER_AVATAR_KEY), "a whole state keeps no icon its reader cannot decode");
}

#[test]
fn unknown_settings_share_one_budget_in_key_order() {
    let (mut s, _) = owner();
    let hlc = s.hlc.as_ref().unwrap().latest();
    let third = limits::MAX_UNKNOWN_SETTING_BYTES / 3;
    for key in ["newer_c", "newer_a", "newer_b", "newer_d"] {
        s.settings.insert(key.into(), AdminLwwReg::new("v".repeat(third), hlc.clone(), 1));
    }
    s.settings.insert("is_nsfw".into(), AdminLwwReg::new("true".into(), hlc.clone(), 1));
    s.retain_bounded();
    let mut kept: Vec<&str> = s.settings.keys().map(String::as_str).collect();
    kept.sort_unstable();
    assert_eq!(kept, ["is_nsfw", "newer_a", "newer_b"]);
}

/// Founding names were never bounded before this build and a founding op cannot be
/// re-signed: one the rename rule would refuse still founds the server, unnamed, so no
/// checkpoint of it carries the name.
#[test]
fn a_founding_name_past_the_bound_founds_the_server_unnamed() {
    let longest = "n".repeat(limits::MAX_SERVER_NAME_CHARS);
    let cases = [(longest.clone(), longest.as_str()), ("n".repeat(limits::MAX_SERVER_NAME_CHARS + 1), ""), ("a\tb".into(), "")];
    for (name, shown) in cases {
        let (kp, oid, pk) = crate::crdt::testkeys::keys(1);
        let (founder, founding) = ServerState::found(name.clone(), oid.clone(), kp, pk);
        let (kp, id, pk) = crate::crdt::testkeys::keys(9);
        let mut replica = ServerState::skeleton(founding.server_id.clone());
        replica.set_hlc(crate::crdt::hlc::Hlc::new(id));
        replica.set_signer(kp, pk);
        replica.ingest_remote(std::slice::from_ref(&founding));
        for s in [&founder, &replica] {
            assert_eq!(s.current_owner().as_deref(), Some(oid.as_str()), "{} chars: the server is founded", name.len());
            assert_eq!(s.name.read(), shown, "{} chars", name.len());
        }
    }
}
