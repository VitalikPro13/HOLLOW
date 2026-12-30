//! The declared standard (HOL-SEC-260..266): the state with every family at its bound, and
//! the largest settling on top of it, still signs as one checkpoint.

use std::collections::{BTreeSet, HashMap};

use serde_json::value::RawValue;

use super::*;
use crate::crdt::admin_lww::AdminLwwReg;
use crate::crdt::dominance::{ChannelStamps, LabelStamps, Stamps, Withdrawn};
use crate::crdt::fold::{checkpoint_fits, LINEAGE, MAX_CHECKPOINT_BYTES};
use crate::crdt::hlc::HlcTimestamp;
use crate::crdt::lock_state::{JoinLockState, GRANTS_PER_KEY, KEPT_CHANGES, MAX_GRANT_KEYS, OWNER_GRANTS_PER_KEY};
use crate::crdt::members::MemberEvent;
use crate::crdt::operations::{
    DecidedDevice, Endorsement, JoinSecret, MemberRole, OpRef, PostsUntil, SettleStamp, MAX_DECIDED_DEVICES, MAX_DECIDED_ON, MAX_ENDORSED_REFS, MAX_POSTS_UNTIL,
    MAX_POSTS_UNTIL_PER_AUTHOR, MAX_SETTLE_DEVICES,
};
use crate::crdt::refold::{ElementKey, RefoldAnswer, RefoldItem, Refolded, MAX_ANSWERED, MAX_ANSWER_KEYS, MAX_LISTED, MAX_REVIEW, MAX_UNANSWERED};
use crate::crdt::server_state::{
    ChannelInfo, ChannelLayoutItem, ChannelPosting, ChannelType, ChannelVisibility, EmoteInfo, LabelInfo, MemberInfo,
    MemberSpan, PostAuthor, ServerState, StickerInfo, VoiceChat, MAX_PINS_PER_CHANNEL, MAX_STICKER_LABEL,
};
use crate::identity::roster::{Consent, Roster, MAX_ROSTER_BYTES};
use crate::node::join_lock::{GRANT_DEVICES, MAX_CHAIN, MAX_N};

const MIB: usize = 1 << 20;

/// Characters of an Ed25519 key's peer id (`12D3KooW...`).
const IDENT: usize = 52;

/// What the capped families, 512 live members and one settling may weigh together
/// (DESIGN section 34): the rest of the checkpoint is departed members' records.
const BUDGET: usize = 12 * MIB + MIB / 2;

/// Live members: the MLS group's own cap (DESIGN 30b), which no constant here names.
const LIVE_MEMBERS: usize = 512;

/// Private bounds this module cannot name: `lock_state::DOORS_KEPT` (doors are kept for
/// the newest number and the eight below it), and `fold::CHECKPOINT_AFTER_OPS`, which
/// holds `cp_retired` (the retires folded since the base) while the owner keeps
/// checkpointing.
const LIVE_DOORS: usize = 8 + 1;
const RETIRES_SINCE_BASE: usize = 2000;

/// Who sets a family's caps: this track's rules, or session A's (join lock, F5 carried
/// sets and settling, track e15/a260-budget).
#[derive(PartialEq)]
enum Owner {
    Here,
    SessionA,
}

/// Each family with its share of the checkpoint in MiB, the shares summing to [`BUDGET`].
/// Every persisted field of `ServerState` and `Stamps` sits in exactly one.
const FAMILIES: &[(&str, f64, Owner, &[&str])] = &[
    ("channels", 2.75, Owner::Here, &["channels", "stamps.channels"]),
    ("layout", 0.3, Owner::Here, &["channel_layout", "stamps.layout"]),
    ("pins", 1.31, Owner::Here, &["pinned_messages", "pinned_by", "pinned_post_author", "stamps.pins", "stamps.pin_floor"]),
    ("grants", 0.5, Owner::Here, &["channel_grants"]),
    ("labels and assignments", 1.754, Owner::Here, &["labels", "label_assignments", "stamps.labels", "stamps.assigned"]),
    (
        "emotes and stickers",
        0.081,
        Owner::Here,
        &["emotes", "stickers", "stamps.emotes", "stamps.stickers", "stamps.emote_floor", "stamps.sticker_floor"],
    ),
    ("settings", 0.405, Owner::Here, &["settings"]),
    (
        "512 live members and records",
        2.452,
        Owner::Here,
        &["members", "roles", "nicknames", "twitch_usernames", "storage_pledges", "muted_members", "member_record", "member_events"],
    ),
    ("bans", 0.564, Owner::Here, &["banned_members"]),
    ("withdrawn asks", 0.28, Owner::Here, &["stamps.withdrawn"]),
    (
        "server name and lineage",
        0.01,
        Owner::Here,
        &[
            "server_id", "name", "role_permissions", "deleted", "owner_pin", "checkpoint_hlc", "retained_print", "cp_generation",
            "cp_parent", "cp_stamped", "cp_floor", "cp_elem_floor", "cp_lineage", "cp_cut", "cp_settled", "owner_mark",
        ],
    ),
    ("join key and lock", 0.41, Owner::SessionA, &["join_secret", "join_secrets_retired", "join_lock"]),
    ("carried retires and re-folds", 1.37, Owner::SessionA, &["cp_retired", "cp_endorsed", "cp_posts_until", "cp_refolded"]),
    ("decided devices", 0.044, Owner::SessionA, &["cp_decided"]),
    ("the settling", 0.27, Owner::SessionA, &["cp_settles", "cp_roster"]),
    // Never in the state JSON (`skip_serializing`): its rows live in `crdt_ops`.
    ("op log", 0.0, Owner::Here, &["op_log"]),
];

/// What `checkpoint_fits` charges for `json`: its bytes plus each quote and backslash
/// again, which the checkpoint escapes once more.
fn weight(json: &str) -> usize {
    json.len() + json.bytes().filter(|b| matches!(b, b'"' | b'\\')).count()
}

fn weight_of<T: serde::Serialize>(value: &T) -> usize {
    weight(&serde_json::to_string(value).expect("serializes"))
}

/// The field names serde reads for `T`: every field its JSON can hold.
fn persisted_fields<T: serde::de::DeserializeOwned>() -> &'static [&'static str] {
    struct Names<'a>(&'a mut &'static [&'static str]);
    impl<'de> serde::Deserializer<'de> for Names<'_> {
        type Error = serde::de::value::Error;
        fn deserialize_any<V: serde::de::Visitor<'de>>(self, _: V) -> Result<V::Value, Self::Error> {
            Err(serde::de::Error::custom("not a struct"))
        }
        fn deserialize_struct<V: serde::de::Visitor<'de>>(
            self,
            _: &'static str,
            fields: &'static [&'static str],
            _: V,
        ) -> Result<V::Value, Self::Error> {
            *self.0 = fields;
            Err(serde::de::Error::custom("names only"))
        }
        serde::forward_to_deserialize_any! {
            bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option unit
            unit_struct newtype_struct seq tuple tuple_struct map enum identifier ignored_any
        }
    }
    let mut names: &'static [&'static str] = &[];
    let _ = T::deserialize(Names(&mut names));
    names
}

const B58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";

/// A distinct id of `len` base58 characters per `(tag, i)`: a peer id at 64, and the
/// longest channel, label and message id too.
fn id_of(tag: usize, i: usize, len: usize) -> String {
    let mut s = String::with_capacity(len);
    s.push(B58[tag % B58.len()] as char);
    let mut n = i;
    for _ in 0..8 {
        s.push(B58[n % B58.len()] as char);
        n /= B58.len();
    }
    while s.len() < len {
        s.push('z');
    }
    s
}

fn id(tag: usize, i: usize) -> String {
    id_of(tag, i, 64)
}

/// Every identity and device id: a key's own peer id, which a signature binds, so never
/// longer than [`IDENT`] (`ids_of_keys_are_52_characters`).
fn ident(tag: usize, i: usize) -> String {
    id_of(tag, i, IDENT)
}

fn hex64(tag: usize, i: usize) -> String {
    format!("{tag:08x}{i:056x}")
}

/// `n` characters of four UTF-8 bytes each: the most a character-bounded string weighs.
fn wide(n: usize) -> String {
    "\u{10348}".repeat(n)
}

/// `n` quotes: each serializes as two bytes, both charged twice, so the most a
/// byte-bounded string weighs.
fn quotes(n: usize) -> String {
    "\"".repeat(n)
}

/// The longest clock any op can carry: a 13-digit time, a full counter, a 64-char actor.
fn hlc(i: usize) -> HlcTimestamp {
    HlcTimestamp { physical_ms: 9_999_999_999_999, counter: u32::MAX, actor: ident(T_ACTOR, i) }
}

fn reg<V: Clone>(value: V) -> AdminLwwReg<V> {
    AdminLwwReg::new(value, hlc(0), u8::MAX)
}

const T_ACTOR: usize = 1;
const T_MEMBER: usize = 2;
const T_CHANNEL: usize = 3;
const T_LABEL: usize = 4;
const T_MESSAGE: usize = 5;
const T_PREBAN: usize = 6;
const T_JOINER: usize = 7;
const T_DEVICE: usize = 8;
const T_LOCK: usize = 9;
const T_DEPARTED: usize = 10;

fn member(i: usize) -> String {
    ident(T_MEMBER, i)
}

fn channel(i: usize) -> String {
    id(T_CHANNEL, i)
}

fn label(i: usize) -> String {
    id_of(T_LABEL, i, MAX_LABEL_ID_BYTES)
}

/// One membership span at its bounds (HOL-SEC-265): `MAX_ADMITTERS_PER_SPAN` admitters,
/// each with its own admission event and the longest display name, and a closer unless
/// it is the open one.
fn span(admitter_tag: usize, open: bool, name: &str) -> (MemberSpan, Vec<MemberEvent>) {
    let admitted: Vec<(String, HlcTimestamp)> = (0..MAX_ADMITTERS_PER_SPAN).map(|a| (ident(admitter_tag, a), hlc(a))).collect();
    let mut events: Vec<MemberEvent> = admitted
        .iter()
        .map(|(by, at)| MemberEvent::Admit { at: at.clone(), by: by.clone(), ask: i64::MIN, name: name.to_string() })
        .collect();
    if !open {
        events.push(MemberEvent::Remove { at: hlc(0) });
    }
    let s = MemberSpan {
        from_ms: 9_999_999_999_999,
        until_ms: if open { u64::MAX } else { 9_999_999_999_999 },
        asked_at: i64::MIN,
        from_hlc: Some(hlc(0)),
        until_hlc: (!open).then(|| hlc(0)),
        admitted,
    };
    (s, events)
}

/// The weight one departed identity adds: its record and events, and with `worst` what
/// else stays keyed by it (assignment stamps, a mute and a ban register).
fn departed_weight(worst: bool) -> usize {
    let (who, record, events) = if worst {
        let (s, e) = span(T_MEMBER, false, &quotes(MAX_ADMISSION_NAME_BYTES));
        (ident(T_DEPARTED, 0), vec![s], e)
    } else {
        // A 52-character peer id, one answerer, the answerer's short id as the name.
        let who = id_of(T_DEPARTED, 0, 52);
        let at = |c: u32| HlcTimestamp { physical_ms: 1_800_000_000_000, counter: c, actor: id_of(T_MEMBER, 0, 52) };
        let s = MemberSpan {
            from_ms: 1_800_000_000_000,
            until_ms: 1_800_000_600_000,
            asked_at: 1_800_000_000_000,
            from_hlc: Some(at(1)),
            until_hlc: Some(at(2)),
            admitted: vec![(id_of(T_MEMBER, 0, 52), at(1))],
        };
        let e = vec![
            MemberEvent::Admit { at: at(1), by: id_of(T_MEMBER, 0, 52), ask: 1_800_000_000_000, name: format!("{}...", &who[..12]) },
            MemberEvent::Leave { at: at(2) },
        ];
        (who, vec![s], e)
    };
    // A map entry: its key, the colon and a comma beside the value.
    let entry = |v: usize| weight(&format!("\"{who}\":,")) + v;
    let mut total = entry(weight_of(&record)) + entry(weight_of(&events));
    if worst {
        let assigned: HashMap<String, HlcTimestamp> = (0..MAX_REMEMBERED_LABELS_PER_MEMBER).map(|l| (label(l), hlc(l))).collect();
        total += entry(weight_of(&assigned)) + entry(weight_of(&reg(u64::MAX))) + entry(weight_of(&reg(false)));
    }
    total
}

/// The join lock at its bounds, through its own parser (its fields are its module's):
/// the whole chain, a door for each live number and, for each change key whose grants
/// are kept, every grant key the fold keeps at the widest key the gate takes (a 52-char
/// holder, a 64-char device part): the owner pool's eight keys at its grant cap and the
/// shared pool's rest, all filed under the owner's identity by a mod, at one grant each
/// (`a_grant_flood_keeps_the_lock_within_its_bounds` proves the fold keeps no more).
fn full_lock() -> JoinLockState {
    let link = |n: usize| {
        format!(
            r#"{{"n":{},"door":"{}","change":"{}","sig":"{}","owner":"{}","nonce":"{}","dev":{{"device":"{}","master":"{}","sig":"{}"}}}}"#,
            MAX_N - n as u64,
            id_of(T_LOCK, n, 43),
            id_of(T_LOCK + 1, n, 48),
            "A".repeat(88),
            "B".repeat(48),
            hex64(T_LOCK, n),
            ident(T_DEVICE, n),
            ident(T_ACTOR, 0),
            "C".repeat(88),
        )
    };
    let hlc_json = |i: usize| serde_json::to_string(&hlc(i)).expect("a clock serializes");
    let links: Vec<String> = (0..MAX_CHAIN).map(link).collect();
    let doors: Vec<String> = (0..LIVE_DOORS)
        .map(|n| format!(r#""{}":{{"n":{},"secret":"{}"}}"#, id_of(T_LOCK, n, 43), MAX_N - n as u64, hex64(T_LOCK + 2, n)))
        .collect();
    let base_at: Vec<String> = (0..MAX_CHAIN).map(|n| format!(r#""{}":{}"#, id_of(T_LOCK, n, 43), hlc_json(n))).collect();
    let mut grants = Vec::new();
    let mut owner_grants = Vec::new();
    let mut grant_at = Vec::new();
    let mut g = 0;
    for n in 0..KEPT_CHANGES {
        let (mut shared, mut owned) = (Vec::new(), Vec::new());
        for k in 0..MAX_GRANT_KEYS {
            let per_key = if k < GRANT_DEVICES { OWNER_GRANTS_PER_KEY } else { GRANTS_PER_KEY };
            let mut held = Vec::new();
            for _ in 0..per_key {
                // `grant_shape`: a 44-character ephemeral key, a dot, 64 characters; its
                // clock filed under a 32-hex-digit element id.
                let grant = format!("{}.{}", id_of(T_LOCK + 3, g, 44), id(T_LOCK + 4, g));
                grant_at.push(format!(r#""{:032x}":{}"#, g, hlc_json(g)));
                held.push(format!(r#""{grant}""#));
                g += 1;
            }
            let key = format!(r#""{}/{}":[{}]"#, member(0), id(T_DEVICE, k), held.join(","));
            if k < GRANT_DEVICES { owned.push(key) } else { shared.push(key) }
        }
        grants.push(format!(r#""{}":{{{}}}"#, id_of(T_LOCK + 1, n, 48), shared.join(",")));
        owner_grants.push(format!(r#""{}":{{{}}}"#, id_of(T_LOCK + 1, n, 48), owned.join(",")));
    }
    let json = format!(
        r#"{{"links":[{}],"doors":{{{}}},"grants":{{{}}},"door_hlc":{},"removal_hlc":{},"grant_at":{{{}}},"base_at":{{{}}},"owner_grants":{{{}}}}}"#,
        links.join(","),
        doors.join(","),
        grants.join(","),
        hlc_json(0),
        hlc_json(0),
        grant_at.join(","),
        base_at.join(","),
        owner_grants.join(","),
    );
    serde_json::from_str(&json).expect("the lock parses")
}

/// How many retired join secrets a state keeps: what its own parser leaves of more.
fn retired_secrets_kept() -> usize {
    let mut v = serde_json::to_value(ServerState::skeleton("s".into())).expect("a state serializes");
    let many: Vec<(HlcTimestamp, JoinSecret)> = (0..1000).map(|i| (hlc(i), JoinSecret(hex64(0, i)))).collect();
    v["join_secrets_retired"] = serde_json::to_value(many).expect("serializes");
    serde_json::from_value::<ServerState>(v).expect("parses").join_secrets_retired.len()
}

/// A compacted roster at its byte bound (`the_largest_roster_fits_on_the_wire` proves
/// every roster stays under it).
fn largest_roster() -> Roster {
    let mut r = Roster { master: ident(T_ACTOR, 0), r_pub: "R".repeat(44), ..Roster::default() };
    while serde_json::to_vec(&r).expect("serializes").len() < MAX_ROSTER_BYTES - 256 {
        let i = r.consents.len();
        r.consents.push(Consent { device: ident(T_DEVICE, i), sig: "S".repeat(88) });
    }
    r
}

/// The settling the owner writes on that state (A's F5 constraint): its stamp naming the
/// most devices, the owner's roster, and a post window for each dropped device, added
/// after the carried windows were cut to their cap. Its fresh join key and lock take
/// the places the capped ones held.
fn add_settling(st: &mut ServerState) {
    let mut devices: Vec<String> = (0..MAX_SETTLE_DEVICES).map(|d| ident(T_DEVICE, d)).collect();
    devices.sort();
    for d in &devices {
        st.cp_posts_until.push(PostsUntil { author: ident(T_ACTOR, 0), device: d.clone(), until_ms: i64::MAX, dr: hex64(T_DEVICE, 0), by: ident(T_DEVICE, 0) });
    }
    st.cp_settles = Some(SettleStamp { server: st.server_id.clone(), parent: hex64(0, 1), generation: u64::MAX, devices, t_ms: i64::MAX, sigs: Vec::new() });
    st.cp_roster = Some(largest_roster());
    st.join_secret = Some(reg(JoinSecret(hex64(T_LOCK, 99))));
}

/// Every family at its bound, in the worst bytes per character for `checkpoint_fits`.
fn state_at_every_cap() -> ServerState {
    let mut st = ServerState::skeleton(hex64(0, 0)[..40].to_string());
    let label_list = |n: usize| (0..n).map(label).collect::<Vec<_>>();

    // Channels: every live one with its every field at its bound, and a stamp set for each
    // id the state may hold, live or removed.
    st.channels = (0..MAX_CHANNELS)
        .map(|c| {
            let info = ChannelInfo {
                channel_id: channel(c),
                name: wide(MAX_NAME_CHARS),
                category: Some(wide(MAX_NAME_CHARS)),
                channel_type: ChannelType::Voice,
                visibility: ChannelVisibility::ModeratorPlus,
                posting: ChannelPosting::ModeratorPlus,
                is_public: true,
                slow_mode: u32::MAX,
                media_only: true,
                visibility_labels: label_list(MAX_CHANNEL_LABELS),
                posting_labels: label_list(MAX_CHANNEL_LABELS),
                voice_chat: VoiceChat::Off,
            };
            (channel(c), info)
        })
        .collect();
    let all_stamps = || ChannelStamps {
        created: Some(hlc(0)),
        exist: Some(hlc(0)),
        name: Some(hlc(0)),
        posting: Some(hlc(0)),
        public: Some(hlc(0)),
        set: Some(hlc(0)),
        set_vis: Some(hlc(0)),
        set_labels: Some(hlc(0)),
        visibility: Some(hlc(0)),
        vis_labels: Some(hlc(0)),
        post_labels: Some(hlc(0)),
        slow: Some(hlc(0)),
        media: Some(hlc(0)),
        voice: Some(hlc(0)),
    };
    let channel_stamps = (0..MAX_CHANNEL_SLOTS).map(|c| (channel(c), all_stamps())).collect();

    // Layout: categories weigh most, and the layout bounds only the item count.
    st.channel_layout = (0..MAX_LAYOUT_ITEMS).map(|_| ChannelLayoutItem::Category { name: wide(MAX_NAME_CHARS) }).collect();

    // Pins: the server's live pins spread over every live channel (most keys), each
    // channel's kept unpins, and a count floor per channel.
    let per_channel = MAX_PINS_PER_SERVER / MAX_CHANNELS;
    assert!(per_channel <= MAX_PINS_PER_CHANNEL, "precondition: the server cap binds before the channel one");
    let pin = |c: usize, p: usize| id(T_MESSAGE, c * 1000 + p);
    let mut pin_stamps: HashMap<String, HashMap<String, HlcTimestamp>> = HashMap::new();
    for c in 0..MAX_CHANNELS {
        let live: Vec<String> = (0..per_channel).map(|p| pin(c, p)).collect();
        st.pinned_by.insert(channel(c), live.iter().map(|m| (m.clone(), member(0))).collect());
        st.pinned_post_author.insert(channel(c), live.iter().map(|m| (m.clone(), PostAuthor { author: member(0), at: hlc(0) })).collect());
        pin_stamps.insert(channel(c), (0..per_channel + PIN_TOMBSTONES_KEPT).map(|p| (pin(c, p), hlc(p))).collect());
        st.pinned_messages.insert(channel(c), live);
    }
    let pin_floor = (0..MAX_CHANNELS).map(|c| (channel(c), hlc(c))).collect();

    // Grants: every register, revoked ones included, over the live channels.
    for g in 0..MAX_GRANTS {
        st.channel_grants.entry(channel(g % MAX_CHANNELS)).or_default().insert(member(g / MAX_CHANNELS), reg(u64::MAX));
    }

    // Labels: the live ones, a stamp set for every id remembered, and per live member its
    // live labels and every label remembered.
    st.labels = (0..MAX_LABELS)
        .map(|l| (label(l), LabelInfo { label_id: label(l), name: wide(MAX_NAME_CHARS), color: quotes(MAX_LABEL_COLOR_BYTES), access: true }))
        .collect();
    let label_stamps = (0..MAX_LABEL_SLOTS).map(|l| (label(l), LabelStamps { created: Some(hlc(0)), exist: Some(hlc(0)), fields: Some(hlc(0)) })).collect();
    st.label_assignments = (0..LIVE_MEMBERS).map(|m| (member(m), label_list(MAX_LABELS_PER_MEMBER))).collect();
    let assigned = (0..LIVE_MEMBERS).map(|m| (member(m), (0..MAX_REMEMBERED_LABELS_PER_MEMBER).map(|l| (label(l), hlc(l))).collect())).collect();

    // Emotes and stickers: the live caps, the removed ones a cadence checkpoint keeps the
    // stamps of, and the count floors.
    let emote = |i: usize| format!("{:_<24}", format!("e{i}"));
    let sticker = |i: usize| hex64(T_MESSAGE, i);
    st.emotes = (0..MAX_SERVER_EMOTES).map(|e| (emote(e), EmoteInfo { name: emote(e), hash: hex64(0, e), animated: true })).collect();
    st.stickers = (0..MAX_SERVER_STICKERS)
        .map(|s| {
            let info = StickerInfo { hash: sticker(s), name: wide(MAX_STICKER_LABEL), pack: wide(MAX_STICKER_LABEL), animated: true, w: 4096, h: 4096 };
            (sticker(s), info)
        })
        .collect();
    let emote_stamps = (0..MAX_SERVER_EMOTES + EMOTE_TOMBSTONES_KEPT).map(|e| (emote(e), hlc(e))).collect();
    let sticker_stamps = (0..MAX_SERVER_STICKERS + STICKER_TOMBSTONES_KEPT).map(|s| (sticker(s), hlc(s))).collect();

    // Settings: every key this build reads at its bound, and one a newer build wrote.
    // The still icon is base64, which never escapes; the unknown keys share one budget.
    st.settings = SETTINGS
        .iter()
        .map(|(k, max)| (k.to_string(), reg(if *k == SERVER_AVATAR_KEY { "A".repeat(*max) } else { quotes(*max) })))
        .collect();
    let newer = "a_newer_builds_setting";
    st.settings.insert(newer.into(), reg(quotes(MAX_UNKNOWN_SETTING_BYTES - newer.len())));
    // Every live channel's NSFW mark.
    st.settings.extend((0..MAX_CHANNELS).map(|c| (nsfw_key(&channel(c)), reg("false".to_string()))));

    st.name = reg(wide(MAX_SERVER_NAME_CHARS));
    st.role_permissions = ["admin", "moderator", "member"].iter().map(|r| (r.to_string(), reg(u32::MAX))).collect();

    // Live members: every per-member register at its bound and the open span at its
    // bounds. The fold caps no span count while `FOLD_PACE` is off, so closed spans are
    // record history like a departed member's: the headroom counts them.
    for m in 0..LIVE_MEMBERS {
        let who = member(m);
        let name = quotes(MAX_ADMISSION_NAME_BYTES);
        st.members.insert(who.clone(), MemberInfo { peer_id: who.clone(), display_name: name.clone() });
        st.roles.insert(who.clone(), reg(MemberRole::Moderator));
        st.nicknames.insert(who.clone(), reg(wide(MAX_NICKNAME_CHARS)));
        st.twitch_usernames.insert(who.clone(), reg(quotes(MAX_TWITCH_NAME_BYTES)));
        // Pledges and mutes are numbers: their size is fixed.
        st.storage_pledges.insert(who.clone(), reg(u64::MAX));
        st.muted_members.insert(who.clone(), reg(u64::MAX));
        let (open, events) = span(T_MEMBER, true, &name);
        st.member_record.insert(who.clone(), vec![open]);
        st.member_events.insert(who, events);
    }

    // Bans: a register for every recorded identity, and the staff's pre-bans at their
    // shared bound. The owner's pre-bans have no count bound: the owner harms only its own
    // server.
    for m in 0..LIVE_MEMBERS {
        st.banned_members.insert(member(m), reg(false));
    }
    for p in 0..MAX_STAFF_PREBANS {
        let ban = AdminLwwReg::new(true, HlcTimestamp { actor: member(p / PREBANS_PER_AUTHOR), ..hlc(0) }, u8::MAX);
        st.banned_members.insert(id(T_PREBAN, p), ban);
    }

    // Withdrawn asks: the heavier of the cap spread one per joiner (most keys) or packed
    // at the per-joiner cap.
    let withdrawn_with = |per: usize| -> HashMap<String, Vec<Withdrawn>> {
        (0..WITHDRAWN_MAX / per)
            .map(|j| (ident(T_JOINER, j), (0..per).map(|w| Withdrawn { ask: i64::MIN, at: hlc(w), by: member(w) }).collect()))
            .collect()
    };
    let (spread, packed) = (withdrawn_with(1), withdrawn_with(WITHDRAWN_PER_JOINER));
    let withdrawn = if weight_of(&spread) >= weight_of(&packed) { spread } else { packed };

    st.join_secret = Some(reg(JoinSecret(hex64(T_LOCK, 0))));
    st.join_secrets_retired = (0..retired_secrets_kept()).map(|i| (hlc(i), JoinSecret(hex64(T_LOCK, i + 1)))).collect();
    st.join_lock = full_lock();

    // What a checkpoint's own state carries about its line (`checkpoint_json_at`).
    st.deleted = true;
    st.cp_generation = u64::MAX;
    st.cp_parent = Some(hex64(0, 1));
    st.cp_stamped = true;
    st.cp_floor = Some(hlc(0));
    st.cp_elem_floor = Some(hlc(0));
    st.cp_lineage = (0..LINEAGE).map(|i| hex64(1, i)).collect();
    st.cp_cut = Some(hlc(0));
    st.cp_settled = Some(hex64(2, 0));

    // Carried retires and re-folds, each at its cap; a retire names a device of up to 128
    // characters (`retire_allowed`), an endorsement one ref at least.
    let long_device = |i: usize| id_of(T_DEVICE, i, 128);
    st.cp_retired = (0..RETIRES_SINCE_BASE).map(|i| hex64(3, i)).collect();
    st.cp_endorsed = (0..MAX_ENDORSED_REFS)
        .map(|i| Endorsement {
            dr: hex64(4, i),
            author: member(i),
            by: ident(T_DEVICE, i),
            device: long_device(i),
            refs: vec![OpRef { ms: u64::MAX, c: u32::MAX, h: hex64(5, i) }],
        })
        .collect();
    st.cp_posts_until = (0..MAX_POSTS_UNTIL)
        .map(|i| PostsUntil { author: member(i / MAX_POSTS_UNTIL_PER_AUTHOR), device: long_device(i), until_ms: i64::MAX, dr: hex64(6, i), by: ident(T_DEVICE, i) })
        .collect();
    st.cp_decided = (0..MAX_DECIDED_DEVICES)
        .map(|i| DecidedDevice { device: long_device(i), id: hex64(7, i), on: (0..MAX_DECIDED_ON).map(|d| ident(T_DEVICE, d)).collect() })
        .collect();
    // Re-folds: the listed entries with full pages, the rest of the unanswered waiting
    // (no `opened`, one item: where a continuation's page starts inside its `below`
    // stamp's group), and the answered ones with every answer key the budget leaves;
    // every entry a continuation (`below`).
    let key = |k: usize| ElementKey::Pin(channel(k), id(T_MESSAGE, k)).to_key();
    let entry = |i: usize| Refolded {
        member: member(i),
        device: long_device(i),
        dr: hex64(7, i),
        r: hex64(8, i),
        at: hlc(i),
        opened: None,
        below: Some(hlc(i)),
        review: Vec::new(),
        unpublished: Vec::new(),
        by: ident(T_DEVICE, i),
        sig: "S".repeat(88),
        answered: None,
    };
    let listed = (0..MAX_LISTED).map(|i| Refolded {
        opened: Some(hlc(i)),
        review: (0..MAX_REVIEW).map(|k| RefoldItem { key: key(k), stamp: hlc(k) }).collect(),
        ..entry(i)
    });
    let waiting = (MAX_LISTED..MAX_UNANSWERED).map(|i| Refolded { review: vec![RefoldItem { key: key(i), stamp: hlc(i) }], ..entry(i) });
    let mut budget = MAX_ANSWER_KEYS;
    let answered = (MAX_UNANSWERED..MAX_UNANSWERED + MAX_ANSWERED).map(|i| {
        let n = budget.min(MAX_REVIEW);
        budget -= n;
        let answer = RefoldAnswer { by: ident(T_DEVICE, i), undone: Vec::new(), kept: (0..n).map(key).collect(), put_back: Vec::new(), timeout: false, sig: "S".repeat(88) };
        Refolded { opened: Some(hlc(i)), answered: Some(answer), ..entry(i) }
    });
    st.cp_refolded = listed.chain(waiting).chain(answered).collect();

    // A literal, so a new `Stamps` field does not compile until it joins a family above.
    *st.stamps = Stamps {
        channels: channel_stamps,
        pins: pin_stamps,
        labels: label_stamps,
        assigned,
        emotes: emote_stamps,
        stickers: sticker_stamps,
        layout: Some(hlc(0)),
        withdrawn,
        pin_floor,
        emote_floor: Some(hlc(0)),
        sticker_floor: Some(hlc(0)),
    };
    st
}

/// What one unit of each capped table weighs, for choosing its cap.
fn units() -> String {
    let entry = |key: &str, value: usize| weight(&format!("\"{key}\":,")) + value;
    let name = quotes(MAX_ADMISSION_NAME_BYTES);
    let admitter = weight_of(&(member(1), hlc(1))) + 1
        + weight_of(&MemberEvent::Admit { at: hlc(1), by: member(1), ask: i64::MIN, name: name.clone() }) + 1;
    let registers = entry(&member(0), weight_of(&MemberInfo { peer_id: member(0), display_name: name }))
        + entry(&member(0), weight_of(&reg(MemberRole::Moderator)))
        + entry(&member(0), weight_of(&reg(wide(MAX_NICKNAME_CHARS))))
        + entry(&member(0), weight_of(&reg(quotes(MAX_TWITCH_NAME_BYTES))))
        + 2 * entry(&member(0), weight_of(&reg(u64::MAX)))
        + entry(&member(0), weight_of(&reg(false)));
    let preban = entry(&id(T_PREBAN, 0), weight_of(&reg(true)));
    let remembered = entry(&label(0), weight_of(&hlc(0)));
    let live_label = weight_of(&label(0)) + 1;
    let live_pin = weight_of(&id(T_MESSAGE, 0)) + 1
        + entry(&id(T_MESSAGE, 0), weight_of(&member(0)))
        + entry(&id(T_MESSAGE, 0), weight_of(&PostAuthor { author: member(0), at: hlc(0) }))
        + entry(&id(T_MESSAGE, 0), weight_of(&hlc(0)));
    let channel_label = weight_of(&label(0)) + 1;
    let stamp = weight_of(&hlc(0)) + 8;
    format!(
        "\n  units (B): admitter {admitter}, member registers {registers}, pre-ban {preban}, remembered label {remembered}, live label {live_label}, live pin {live_pin}, pin tombstone {remembered}, channel label {channel_label}, one stamp {stamp}"
    )
}

#[test]
fn ids_of_keys_are_52_characters() {
    for seed in [[0u8; 32], [0x5a; 32], [0xff; 32]] {
        let id = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&seed).peer_id();
        assert_eq!(id.len(), IDENT, "{id}");
    }
}

/// This track's families at their caps, each within its share. Measured Dec 5 at the
/// worst bytes: channels 2.75, layout 0.29, pins 1.31, grants 0.50, labels 1.75, emotes
/// 0.08, settings 0.40 (0.11 of it the NSFW marks of every live channel, Dec 22), 512 live members 2.45, bans 0.56, withdrawn asks 0.28 MiB; the
/// 3.48 MiB the 12.5 MiB budget leaves hold 3571 typical departed identities (7.1 days of
/// full pace) or 540 at their worst single span.
#[test]
fn the_state_at_every_cap_fits_one_checkpoint_and_one_settling() {
    let shares: f64 = FAMILIES.iter().map(|(_, share, _, _)| share).sum();
    assert!(shares <= BUDGET as f64 / MIB as f64 + 1e-9, "the shares sum to {shares} MiB");
    // Every field the state persists is in exactly one family: a new one fails here until
    // it joins a family with its bound (`ServerState` has a field private to its module,
    // so no exhaustive pattern of it compiles outside).
    let listed: Vec<&str> = FAMILIES.iter().flat_map(|(_, _, _, keys)| keys.iter().copied()).collect();
    let persisted: BTreeSet<String> = persisted_fields::<ServerState>()
        .iter()
        .filter(|f| **f != "stamps")
        .map(|f| f.to_string())
        .chain(persisted_fields::<Stamps>().iter().map(|f| format!("stamps.{f}")))
        .collect();
    assert!(persisted.len() > 40, "precondition: the field names read back ({})", persisted.len());
    assert_eq!(listed.iter().map(|k| k.to_string()).collect::<BTreeSet<_>>(), persisted, "every persisted field joins a family");
    assert_eq!(listed.len(), persisted.len(), "and only one");

    let m = measure();
    let ours: Vec<&str> = m.over.iter().filter(|(_, o)| **o == Owner::Here).map(|(f, _)| *f).collect();
    assert!(ours.is_empty(), "over their share: {ours:?}{}", m.table);
}

/// The whole state, session A's families included, at the 12.5 MiB budget. Measured Dec 6
/// with session A's caps after its review fixes: join key and lock 0.407, carried retires
/// and re-folds 1.367, the settling 0.266 MiB; the whole state 12.299 MiB (12.415 with the
/// NSFW marks, 12.457 with the decided devices).
#[test]
fn the_whole_state_at_every_cap_fits_the_budget() {
    let m = measure();
    assert!(m.over.is_empty() && m.fits && m.total <= BUDGET, "over their share: {:?}{}", m.over.iter().map(|(f, _)| *f).collect::<Vec<_>>(), m.table);
}

struct Measured {
    over: Vec<(&'static str, &'static Owner)>,
    total: usize,
    fits: bool,
    table: String,
}

/// The state at every cap with the largest settling on it, weighed per family.
fn measure() -> Measured {
    let mut st = state_at_every_cap();
    add_settling(&mut st);
    let json = serde_json::to_string(&st).expect("the state serializes");
    drop(st);

    let fields: HashMap<&str, &RawValue> = serde_json::from_str(&json).expect("top-level fields");
    let stamps: HashMap<&str, &RawValue> = fields.get("stamps").map_or_else(HashMap::new, |s| serde_json::from_str(s.get()).expect("stamp fields"));
    let field_weight = |key: &str| -> usize {
        let (name, raw) = match key.strip_prefix("stamps.") {
            Some(sub) => (sub, stamps.get(sub)),
            None => (key, fields.get(key)),
        };
        raw.map_or(0, |r| weight(&format!("\"{name}\":,")) + weight(r.get()))
    };
    let total = weight(&json);
    let mut table = String::new();
    let mut over = Vec::new();
    for (family, share, owner, keys) in FAMILIES {
        let w: usize = keys.iter().map(|k| field_weight(k)).sum();
        if w > (share * MIB as f64) as usize {
            over.push((*family, owner));
        }
        let whose = if *owner == Owner::SessionA { ", session A" } else { "" };
        table.push_str(&format!("\n  {family}: {:.3} MiB (share {share} MiB{whose})", w as f64 / MIB as f64));
    }
    // Departed records fill what the budget leaves under the checkpoint cap.
    let left = (MAX_CHECKPOINT_BYTES - (16 << 10)).saturating_sub(BUDGET);
    let (typical, worst) = (departed_weight(false), departed_weight(true));
    let per_day = |each: usize| DEFAULT_FRESH_MEMBER_PACE as f64 * each as f64;
    table.push_str(&format!(
        "\n  total {:.3} MiB of {:.3} MiB budget\n  left for departed records {:.3} MiB: typical {typical} B ({:.1} days of full pace, {} identities), worst single span {worst} B ({:.1} days, {} identities)",
        total as f64 / MIB as f64,
        BUDGET as f64 / MIB as f64,
        left as f64 / MIB as f64,
        left as f64 / per_day(typical),
        left / typical,
        left as f64 / per_day(worst),
        left / worst,
    ));
    table.push_str(&units());
    Measured { over, total, fits: checkpoint_fits(&json), table }
}

/// What `author_due_checkpoint` reads before it tells the owner a checkpoint will not fit
/// (`NetworkEvent::CheckpointTooLarge`).
#[test]
fn only_a_checkpoint_past_the_cap_overflows() {
    let (mut s, owner) = crate::crdt::testkeys::owned_state(&hex64(0, 7)[..40], "Budget", 1);
    let now = s.hlc.as_ref().expect("a clock").latest().physical_ms + 1;
    assert!(!s.checkpoint_overflows(&owner, &[], now), "a small state fits");
    let category = ChannelLayoutItem::Category { name: wide(MAX_NAME_CHARS) };
    s.channel_layout = vec![category; MAX_CHECKPOINT_BYTES / (4 * MAX_NAME_CHARS) + 1];
    assert!(s.checkpoint_overflows(&owner, &[], now), "a state past the cap overflows");
}

