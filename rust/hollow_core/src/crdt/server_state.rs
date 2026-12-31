use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::admin_lww::AdminLwwReg;
use super::dominance::{newer, raise, ChannelStamps, Stamps};
use super::hlc::{Hlc, HlcTimestamp};
use super::members::MemberEvent;
use super::operations::{CrdtOp, CrdtPayload, Endorsement, MemberRole, Permission};
#[cfg(test)]
use super::operations::OpReject;
use crate::identity::native_identity::NativeKeypair;

/// Why the fold refuses an admission at its point (`ServerState::admission_refusal`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum AdmissionRefusal {
    /// Not a `MemberAdded` carrying an ask its joiner signed for this server.
    Unsigned,
    /// A display name past `MAX_ADMISSION_NAME_BYTES`.
    Name,
    Banned,
    /// Dated before its own ask.
    AskAhead,
    /// Inside the record's history, or on an ask the record's rules spend.
    Record,
    Withdrawn,
    /// A rejoin's ask made before a later leave (HOL-SEC-207).
    Follows,
    /// Made with a link an invite reset retired.
    StaleLink,
    Private,
    Full,
    Twitch,
    /// The identity holds `MAX_SPANS_PER_IDENTITY` spans already.
    Spans,
    /// A brand-new identity dated `BACKDATE_MS` before the base.
    Backdated,
    /// The day's room for brand-new identities is taken.
    Pace,
}

/// The MASTER keypair this replica authors ops with, plus its base64 protobuf public
/// key: `create_op` needs both to produce an op any peer will accept. Debug is
/// hand-written because a secret key has no business in a log line.
#[derive(Clone)]
pub(crate) struct OpSigner {
    keypair: NativeKeypair,
    pk_b64: String,
    /// This device's own key: the proof of section 6, made in the lane its HLC mints in.
    device: Option<NativeKeypair>,
}

impl std::fmt::Debug for OpSigner {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("OpSigner(<redacted>)")
    }
}

/// The founding device of a server: its id (the HLC lane), its key for the device proof,
/// and the founder's recovery key for the committing nonce.
pub(crate) struct Founder<'a> {
    pub device_peer_id: &'a str,
    pub device: Option<&'a NativeKeypair>,
    pub r_pub: Option<&'a str>,
}

/// Type of channel within a server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelType {
    #[serde(rename = "text")]
    Text,
    #[serde(rename = "voice")]
    Voice,
}

impl Default for ChannelType {
    fn default() -> Self {
        Self::Text
    }
}

/// A voice channel's own text chat setting (#107): follow the server's
/// `voice_text_chat`, or override it on or off.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum VoiceChat {
    #[default]
    Server,
    On,
    Off,
}

impl VoiceChat {
    fn is_server(&self) -> bool {
        *self == Self::Server
    }

    /// Stored-state reader: a value this version does not know (a newer client's
    /// checkpoint or snapshot) follows the server rather than failing the whole
    /// `ServerState`. Ops stay strict, so `parse_ops_tolerant` skips such an op.
    fn deserialize_lenient<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        let raw = serde_json::Value::deserialize(d)?;
        Ok(serde_json::from_value(raw).unwrap_or_default())
    }
}

/// The server setting for text chat in voice rooms: absent or anything but
/// "false" is on.
pub const VOICE_TEXT_CHAT_KEY: &str = "voice_text_chat";

/// The setting naming the relay a server lives on (`node::home_relay`), owner-only. A
/// setting rather than a new op: a 0.14.1 replica folds it like any other.
pub const HOME_RELAY_KEY: &str = "home_relay";

/// An item in the channel layout — category header, channel reference, or separator.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "type")]
pub enum ChannelLayoutItem {
    #[serde(rename = "category")]
    Category { name: String },
    #[serde(rename = "channel")]
    Channel { channel_id: String },
    #[serde(rename = "separator")]
    Separator,
}

/// A label (tag) that can be assigned to members. Cosmetic by default;
/// `access: true` makes it a security boundary: it can gate channels
/// (`ChannelInfo::visibility_labels`/`posting_labels`) and is therefore
/// never self-assignable — only MANAGE_ROLES holders assign it.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct LabelInfo {
    pub label_id: String,
    pub name: String,
    pub color: String,
    #[serde(default)]
    pub access: bool,
}

/// A custom server emote. METADATA ONLY — the image bytes are content-
/// addressed by `hash` (SHA-256 hex of the processed WebP) and replicate
/// on demand via EmoteRequest/EmoteResponse, never through the CRDT.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct EmoteInfo {
    pub name: String,
    pub hash: String,
    #[serde(default)]
    pub animated: bool,
}

/// Hard cap on custom emotes per server (enforced at authoring AND apply so
/// replicas converge on the same refusal).
pub const MAX_SERVER_EMOTES: usize = 50;

/// Pins one channel keeps (HOL-SEC-258): Discord's long-standing number, more than a
/// pinned panel reads through, and a bound on what MANAGE_CHANNELS can grow per channel.
pub const MAX_PINS_PER_CHANNEL: usize = 50;

/// A sticker of a server's set. METADATA ONLY, like [EmoteInfo]: the bytes are
/// content-addressed by `hash` and replicate on demand over the asset rail. `w`/`h`
/// ride along so the picker and the `[a:s:hash:w:h]` token can reserve the exact cell
/// before any bytes land.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct StickerInfo {
    pub hash: String,
    #[serde(default)]
    pub name: String,
    /// Group label inside the server's set (`""` = the default pack).
    #[serde(default)]
    pub pack: String,
    #[serde(default)]
    pub animated: bool,
    #[serde(default)]
    pub w: u32,
    #[serde(default)]
    pub h: u32,
}

/// Hard cap on stickers per server (authoring AND apply, like emotes). Deliberately
/// the same number even though the blobs are ~20x bigger: a member opening the picker
/// pulls whatever scrolls into view, so the ceiling is a bandwidth decision too.
pub const MAX_SERVER_STICKERS: usize = 50;

/// Max characters in a sticker's label or pack name. Stickers are picked visually and
/// never typed, so unlike emote names these are free-form, bounded, and rejected
/// outright if they carry control characters.
pub const MAX_STICKER_LABEL: usize = 32;

/// Grammar for a sticker label / pack name: short, no control characters.
/// Empty is legal (an unnamed sticker in the default pack).
/// A nickname or Twitch name within its bound; any other payload passes.
fn name_fits(payload: &CrdtPayload) -> bool {
    match payload {
        CrdtPayload::NicknameChanged { nickname, .. } => {
            nickname.chars().count() <= super::limits::MAX_NICKNAME_CHARS && !nickname.chars().any(char::is_control)
        }
        CrdtPayload::TwitchUsernameChanged { twitch_username, .. } => {
            twitch_username.len() <= super::limits::MAX_TWITCH_NAME_BYTES && !twitch_username.chars().any(char::is_control)
        }
        _ => true,
    }
}

/// A channel layout that parses, within `MAX_LAYOUT_ITEMS`, every entry within its
/// bound (HOL-SEC-262).
fn layout_fits(layout_json: &str) -> bool {
    serde_json::from_str::<Vec<ChannelLayoutItem>>(layout_json).is_ok_and(|items| {
        items.len() <= super::limits::MAX_LAYOUT_ITEMS
            && items.iter().all(|item| match item {
                ChannelLayoutItem::Category { name } => {
                    name.chars().count() <= super::limits::MAX_NAME_CHARS && !name.chars().any(char::is_control)
                }
                ChannelLayoutItem::Channel { channel_id } => super::valid_channel_id(channel_id),
                ChannelLayoutItem::Separator => true,
            })
    })
}

/// A channel's label list: bounded, label ids, no repeats (HOL-SEC-260).
fn label_list_fits(labels: &[String]) -> bool {
    labels.len() <= super::limits::MAX_CHANNEL_LABELS
        && labels.iter().all(|l| super::limits::valid_label_id(l))
        && labels.iter().enumerate().all(|(i, l)| !labels[..i].contains(l))
}

fn label_fields_fit(name: &str, color: &str) -> bool {
    super::limits::valid_text(name, super::limits::MAX_NAME_CHARS)
        && color.len() <= super::limits::MAX_LABEL_COLOR_BYTES
        && !color.chars().any(char::is_control)
}

pub fn valid_sticker_label(s: &str) -> bool {
    s.chars().count() <= MAX_STICKER_LABEL && !s.chars().any(|c| c.is_control())
}

/// Who can see a channel.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelVisibility {
    #[serde(rename = "everyone")]
    Everyone,
    #[serde(rename = "moderator")]
    ModeratorPlus,
    #[serde(rename = "admin")]
    AdminPlus,
}

/// A checkpoint's state, parsed on a thread of its own: serde's frames for the whole
/// state take a few hundred KB in a Windows debug build, more than a node task has left.
pub(crate) fn parse_state(json: &str) -> Option<ServerState> {
    std::thread::scope(|scope| {
        std::thread::Builder::new()
            .stack_size(8 << 20)
            .spawn_scoped(scope, || serde_json::from_str::<ServerState>(json).ok())
            .ok()?
            .join()
            .ok()
            .flatten()
    })
}

pub(crate) fn parse_visibility(v: &str) -> ChannelVisibility {
    match v {
        "moderator" => ChannelVisibility::ModeratorPlus,
        "admin" => ChannelVisibility::AdminPlus,
        _ => ChannelVisibility::Everyone,
    }
}

impl Default for ChannelVisibility {
    fn default() -> Self {
        Self::Everyone
    }
}

/// Who can post in a channel.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum ChannelPosting {
    #[serde(rename = "everyone")]
    Everyone,
    #[serde(rename = "moderator")]
    ModeratorPlus,
    #[serde(rename = "admin")]
    AdminPlus,
}

impl Default for ChannelPosting {
    fn default() -> Self {
        Self::Everyone
    }
}

/// Metadata for a channel within a server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct ChannelInfo {
    pub channel_id: String,
    pub name: String,
    pub category: Option<String>,
    #[serde(default)]
    pub channel_type: ChannelType,
    #[serde(default)]
    pub visibility: ChannelVisibility,
    #[serde(default)]
    pub posting: ChannelPosting,
    /// The removed public-channel flag: kept so stored states and old checkpoints
    /// parse, and read by nothing.
    #[serde(default)]
    pub is_public: bool,
    /// Slow mode: minimum seconds between messages per member (0 = off).
    /// Moderator+ are exempt.
    #[serde(default)]
    pub slow_mode: u32,
    /// Media-only: only image/video/GIF attachments (with optional captions)
    /// may be posted; standalone text and other file types are rejected.
    #[serde(default)]
    pub media_only: bool,
    /// Label gate for visibility. Non-empty REPLACES the tier ladder: holders of ANY
    /// listed label (plus Admin+/Owner) see the channel. Always authored alongside an
    /// `AdminPlus` stamp so clients that predate this field fail closed.
    #[serde(default)]
    pub visibility_labels: Vec<String>,
    /// Label gate for posting; same semantics as `visibility_labels`.
    #[serde(default)]
    pub posting_labels: Vec<String>,
    /// Voice channels only; skipped while it follows the server, so a state
    /// without an override serializes as it did before the field.
    #[serde(
        default,
        skip_serializing_if = "VoiceChat::is_server",
        deserialize_with = "VoiceChat::deserialize_lenient"
    )]
    pub voice_chat: VoiceChat,
}

impl ChannelInfo {
    /// Whether only some members may see it: a tier above everyone, or a label gate.
    pub fn restricted(&self) -> bool {
        self.visibility != ChannelVisibility::Everyone || !self.visibility_labels.is_empty()
    }
}

/// Metadata for a member within a server.
#[derive(Debug, Clone, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MemberInfo {
    pub peer_id: String,
    pub display_name: String,
}

/// One stretch of time an identity was a member, in epoch ms from its admitting op's
/// clock to its removal's (`u64::MAX` while still a member).
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub struct MemberSpan {
    pub from_ms: u64,
    pub until_ms: u64,
    /// The `at` of the ask that opened it; 0 for the founder and spans a checkpoint seeded.
    #[serde(default)]
    pub asked_at: i64,
    /// The full clock of the op that opened it; `None` for spans written before 0.13.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub from_hlc: Option<HlcTimestamp>,
    /// The full clock of the op that closed it; `None` while open and for spans written
    /// before 0.14.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until_hlc: Option<HlcTimestamp>,
    /// Every distinct author of a `MemberAdded` naming this member while the span was
    /// open, with that author's earliest such clock: the inputs of its standing
    /// (`node::standing`). Empty for the founder and seeded or pre-0.13 spans.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub admitted: Vec<(String, HlcTimestamp)>,
}

/// Join secrets kept after invite resets, to tell an old link's ask why it is refused.
const JOIN_SECRETS_RETIRED: usize = 8;

type RetiredSecrets = Vec<(HlcTimestamp, super::operations::JoinSecret)>;

/// The newest `JOIN_SECRETS_RETIRED` distinct retired secrets, newest first: what a
/// stored state or a checkpoint may bring, since every join box tries each one.
pub(super) fn cap_retired(mut retired: RetiredSecrets) -> RetiredSecrets {
    retired.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.0.cmp(&b.1.0)));
    let mut seen = std::collections::HashSet::new();
    retired.retain(|(_, s)| seen.insert(s.0.clone()));
    retired.truncate(JOIN_SECRETS_RETIRED);
    retired
}

fn retired_capped<'de, D: serde::Deserializer<'de>>(de: D) -> Result<RetiredSecrets, D::Error> {
    <RetiredSecrets as serde::Deserialize>::deserialize(de).map(cap_retired)
}

/// Slack either side of a membership span when judging a post's time: post clocks
/// are the author's own, span ends are the admitter's or remover's.
pub const MEMBER_SPAN_SLACK_MS: u64 = 10 * 60 * 1000;

/// What a replica's state is rebuilt from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Anchor {
    /// An existing (32-hex) server no checkpoint has reached yet: ops apply
    /// incrementally in arrival order, and there is nothing to rebuild from.
    Legacy,
    /// A self-certifying id: rebuilt from its founding op.
    Genesis,
    /// Rebuilt from the owner's latest checkpoint.
    Checkpoint,
}

/// The (author, clock) of every logged or stored op with its content hash, by author:
/// whether a master authored an op here is one lookup (a roster notice asks it of every
/// server on the event loop).
#[derive(Debug, Clone, Default)]
pub(crate) struct OpKeys(HashMap<String, HashMap<HlcTimestamp, [u8; 32]>>);

impl OpKeys {
    pub(crate) fn contains_key(&self, (author, hlc): &(String, HlcTimestamp)) -> bool {
        self.0.get(author).is_some_and(|clocks| clocks.contains_key(hlc))
    }

    pub(crate) fn get(&self, (author, hlc): &(String, HlcTimestamp)) -> Option<&[u8; 32]> {
        self.0.get(author)?.get(hlc)
    }

    pub(crate) fn insert(&mut self, (author, hlc): (String, HlcTimestamp), hash: [u8; 32]) -> Option<[u8; 32]> {
        self.0.entry(author).or_default().insert(hlc, hash)
    }

    /// An author whose last key goes is no author here any more.
    pub(crate) fn remove(&mut self, (author, hlc): &(String, HlcTimestamp)) -> Option<[u8; 32]> {
        let clocks = self.0.get_mut(author)?;
        let gone = clocks.remove(hlc);
        if clocks.is_empty() {
            self.0.remove(author);
        }
        gone
    }

    pub(crate) fn clear(&mut self) {
        self.0.clear();
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    fn has_author(&self, author: &str) -> bool {
        self.0.contains_key(author)
    }
}

impl std::ops::Index<&(String, HlcTimestamp)> for OpKeys {
    type Output = [u8; 32];

    fn index(&self, key: &(String, HlcTimestamp)) -> &[u8; 32] {
        self.get(key).expect("an indexed op key")
    }
}

impl FromIterator<((String, HlcTimestamp), [u8; 32])> for OpKeys {
    fn from_iter<I: IntoIterator<Item = ((String, HlcTimestamp), [u8; 32])>>(iter: I) -> Self {
        let mut keys = OpKeys::default();
        for (key, hash) in iter {
            keys.insert(key, hash);
        }
        keys
    }
}

/// The author a pin's companion bound, with the companion's own clock (the re-fold reads
/// it as a write of that pin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PostAuthor {
    pub author: String,
    pub at: HlcTimestamp,
}

/// The full CRDT state of a Hollow server: operation-based, so every mutation goes
/// through `apply_op()`, which is commutative and idempotent.
/// Its large fields are boxed: a swarm future keeps several in one frame, close to the
/// worker stack in a debug build.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ServerState {
    pub server_id: String,
    pub name: AdminLwwReg<String>,
    pub channels: HashMap<String, ChannelInfo>,
    pub members: HashMap<String, MemberInfo>,
    pub roles: HashMap<String, AdminLwwReg<MemberRole>>,
    #[serde(default)]
    pub nicknames: HashMap<String, AdminLwwReg<String>>,
    #[serde(default)]
    pub twitch_usernames: HashMap<String, AdminLwwReg<String>>,
    #[serde(default)]
    pub pinned_messages: HashMap<String, Vec<String>>,
    /// channel -> message -> the master whose pin is the newest write there. Message ids
    /// bind no author, so this is what says whose pin a post is (HOL-SEC-258).
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub pinned_by: HashMap<String, HashMap<String, String>>,
    /// channel -> message -> the master whose signature the pinned post carries, as the
    /// pinner's `PinnedPostAuthor` bound it to that one pin (T5b F1). Only beside the pin
    /// it named: any later write of that pin drops it.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub pinned_post_author: HashMap<String, HashMap<String, PostAuthor>>,
    #[serde(default)]
    pub channel_layout: Vec<ChannelLayoutItem>,
    #[serde(default)]
    pub storage_pledges: HashMap<String, AdminLwwReg<u64>>,
    pub settings: HashMap<String, AdminLwwReg<String>>,
    #[serde(default)]
    pub role_permissions: HashMap<String, AdminLwwReg<u32>>,
    #[serde(default)]
    pub banned_members: HashMap<String, AdminLwwReg<bool>>,
    /// Muted members (server-wide read-only): master peer_id -> mute expiry in
    /// epoch ms. `u64::MAX` = permanent, `0` = unmuted (pruned on unmute).
    #[serde(default)]
    pub muted_members: HashMap<String, AdminLwwReg<u64>>,
    /// Temporary channel access grants: channel_id -> master peer_id -> expiry epoch ms.
    /// `u64::MAX` = until revoked, `0` = revoked. Modeled on `muted_members`: LWW per
    /// entry, lazy expiry at read time, no background pruning.
    #[serde(default)]
    pub channel_grants: HashMap<String, HashMap<String, AdminLwwReg<u64>>>,
    #[serde(default)]
    pub labels: HashMap<String, LabelInfo>,
    #[serde(default)]
    pub label_assignments: HashMap<String, Vec<String>>,
    /// Custom emote set, keyed by emote name. `#[serde(default)]` so every
    /// pre-existing persisted ServerState loads with an empty set.
    #[serde(default)]
    pub emotes: HashMap<String, EmoteInfo>,
    /// Sticker set, keyed by content HASH (a sticker is picked, never typed,
    /// so its name is not an identity). `#[serde(default)]` so every
    /// pre-existing persisted ServerState loads with an empty set.
    #[serde(default)]
    pub stickers: HashMap<String, StickerInfo>,
    /// Tombstone latch, set by a `ServerDeleted` op. The state shell and op_log are
    /// RETAINED so this node keeps serving the deletion op to reconnecting peers.
    /// Monotonic delete-wins: there is no un-delete op.
    #[serde(default)]
    pub deleted: bool,
    /// Every stretch each identity (master) was a member: the provable record channel
    /// backfill judges a post's author against. Carried by checkpoints.
    #[serde(default)]
    pub member_record: HashMap<String, Vec<MemberSpan>>,
    /// The Owner's join secret (`JoinKeySet`), 64 hex. Carried by checkpoints.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub join_secret: Option<AdminLwwReg<super::operations::JoinSecret>>,
    /// Join secrets an invite reset replaced, newest first, at most
    /// `JOIN_SECRETS_RETIRED`, each with the clock of the op that set it: read only to
    /// tell an old link's ask it was reset. Carried by checkpoints.
    #[serde(default, skip_serializing_if = "Vec::is_empty", deserialize_with = "retired_capped")]
    pub join_secrets_retired: RetiredSecrets,
    /// The join lock (`JoinLock`): chain, door secrets, sealed change keys. Carried by
    /// checkpoints.
    #[serde(default, skip_serializing_if = "super::lock_state::JoinLockState::is_empty")]
    pub join_lock: super::lock_state::JoinLockState,
    /// The owner this replica is anchored to: the founder of a self-certifying id,
    /// the pin an invite carried, or the owner of the first checkpoint or snapshot we
    /// accepted. The owner never changes, so neither does this once set.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_pin: Option<String>,
    /// Clock of the checkpoint this state was last rebased on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub checkpoint_hlc: Option<HlcTimestamp>,
    /// Every admission and removal of each identity in clock order, what `member_record`
    /// folds from (`crdt::members`). Carried by checkpoints.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub member_events: HashMap<String, Vec<MemberEvent>>,
    /// The clock of the newest write to each element the registers do not date.
    #[serde(default, skip_serializing_if = "Stamps::is_empty")]
    pub stamps: Box<Stamps>,
    /// In a checkpoint's own state: its generation (the parent's plus one) and its parent
    /// by content hash. Never set on a live replica.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub cp_generation: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_parent: Option<String>,
    /// In a checkpoint's own state: its stamps decide what it covers (0.14).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub cp_stamped: bool,
    /// Every op at or below this clock is decided: what a checkpoint from before 0.14 or
    /// a legacy server's first checkpoint covered without stamps. Every descendant carries
    /// it, so a stamped child never forgets what its unstamped ancestor decided.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_floor: Option<HlcTimestamp>,
    /// Every element op (`dominance::element_op`: channels, layout, pins, labels,
    /// assignments, emotes, stickers, grants) at or below this clock is decided. Only a
    /// cadence checkpoint moves it, [`super::limits::ELEM_FLOOR_LAG_MS`] behind its
    /// writer's clock (HOL-SEC-260).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_elem_floor: Option<HlcTimestamp>,
    /// In a 0.14 checkpoint's own state (DEVICE_PROOF_DESIGN section 7): its last 64
    /// ancestors by content id, nearest first; the clock of the first stamped checkpoint
    /// of its lineage (`None` = its own clock); the id of the newest settling on its line.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_lineage: Vec<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_cut: Option<HlcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_settled: Option<String>,
    /// In a 0.14 checkpoint's own state: the content ids of the `DeviceRetired` ops its
    /// writer folded since its parent (section 8.2). A retire this or the parent lists is
    /// decided.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_retired: Vec<String>,
    /// In a 0.14 checkpoint's own state: the endorsements it carries (section 8.2), each
    /// naming only ops this checkpoint does not decide; at most `MAX_ENDORSED_REFS` refs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_endorsed: Vec<Endorsement>,
    /// In a 0.14 checkpoint's own state: the newest post window per removed device
    /// (section 8.2, read by section 13's gate).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_posts_until: Vec<super::operations::PostsUntil>,
    /// In an owner checkpoint's own state: the owner's devices its writer says are decided
    /// (`owner_mark`). Builds up to 0.15.3 neither write nor carry it.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_decided: Vec<super::operations::DecidedDevice>,
    /// In a 0.14 owner checkpoint's own state: one entry per re-folded (member, device)
    /// pair and the owner's review of it (section 8.3).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub cp_refolded: Vec<super::refold::Refolded>,
    /// In a settling checkpoint's own state (section 8.3): its stamp, and the owner's
    /// compacted roster holding the removal, which every replica holding the settling
    /// merges into its view (`authority::held_cp_rosters`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cp_settles: Option<super::operations::SettleStamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) cp_roster: Option<crate::identity::roster::Roster>,
    /// Fingerprint of the ops this state folded: a restart that classifies its rows into
    /// the same set skips the refold.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub retained_print: Option<String>,
    /// What this device remembers of its own identity's devices in a server we own: saved
    /// here, never in a checkpoint.
    #[serde(default, skip_serializing_if = "super::owner_mark::OwnerMark::is_empty")]
    pub(crate) owner_mark: super::owner_mark::OwnerMark,
    /// Admitted ops since the anchor, HLC-sorted. Persisted in `crdt_ops`, never in
    /// the state JSON. Capped at `LEGACY_OP_LOG_CAP` only while `Anchor::Legacy`.
    #[serde(default, skip_serializing)]
    pub op_log: Vec<CrdtOp>,
    #[serde(skip)]
    pub hlc: Option<Hlc>,
    #[serde(skip)]
    pub(super) op_log_dedup: OpKeys,
    /// Signed ops refused only for authority, re-judged at the next rebuild: an op
    /// can race ahead of the role grant or admission it depends on.
    #[serde(skip)]
    pub(super) held: Vec<(CrdtOp, std::time::Instant)>,
    #[serde(skip)]
    pub(crate) id_memo: Box<super::digest::IdMemo>,
    /// Rows stored but not folded: the base's parent, ops only it leaves undecided, and
    /// once-admitted ops refused now (`crdt::fold::RowKind`).
    #[serde(skip)]
    pub(crate) stored: Vec<(CrdtOp, super::fold::RowKind)>,
    /// The checkpoint this state folds on, and its parent, parsed.
    #[serde(skip)]
    pub(crate) base: Option<Box<super::fold::Base>>,
    #[serde(skip)]
    pub(crate) parent: Option<Box<super::fold::Base>>,
    /// The quota allocation the last rebuild left, so a tail op is charged without one.
    #[serde(skip)]
    pub(crate) quota: Box<super::fold::Quota>,
    /// During a rebuild: the kicks and bans of the whole op set, which void the
    /// target's unseen grants before them (`crdt::voids`).
    #[serde(skip)]
    pub(crate) ahead: Option<std::sync::Arc<super::voids::Ahead>>,
    /// No checkpoint try before this wall-clock time: one that could not be kept (past
    /// its byte bound) costs a whole serialization, so it is not retried every tick.
    #[serde(skip)]
    pub(crate) cp_retry_at_ms: u64,
    /// Who counts for this server, as this replica's own store says (DEVICE_PROOF_DESIGN
    /// section 10): set by the node before every ingest, author and restore.
    #[serde(skip)]
    pub(crate) authority: std::sync::Arc<super::authority::AuthorityView>,
    /// The cut is in force (section 7): a fact of held ops, so monotone.
    #[serde(skip)]
    pub(crate) cut: bool,
    /// The ops held `DeviceRetired`s name, from a directly counted retire (section 10,
    /// steps 3 and 6): computed before each fold.
    #[serde(skip)]
    pub(crate) endorsed: std::sync::Arc<super::verdict::Endorsed>,
    #[serde(skip)]
    pub(crate) view_source: Option<super::verdict::ViewSource>,
    /// Tail retires that rebuilt, per author and window, and whether one waits for the
    /// node's coalesced rebuild (section 14).
    #[serde(skip)]
    pub(crate) retire_rebuilds: Box<super::fold::RetireRebuilds>,
    /// When this replica first folded each checkpoint as its base (content id hex ->
    /// ms; `cp_seen`, loaded by the node before the restore): what picks restore points.
    #[serde(skip)]
    pub(crate) first_folds: std::sync::Arc<HashMap<String, u64>>,
    /// The `cp_roster` of every held checkpoint that verifies as a base, as the last
    /// plan found them.
    #[serde(skip)]
    pub(crate) cp_rosters: std::sync::Arc<Vec<crate::identity::roster::Roster>>,
    /// Only on a settling's scratch fold (`crdt::settle`): the restore point it folds on.
    #[serde(skip)]
    pub(crate) settle_base: Option<[u8; 32]>,
    /// Counted settlings off the base's line naming devices it does not drop (section
    /// 8.3, two at once), as the last plan found them.
    #[serde(skip)]
    pub(crate) rival_settles: std::sync::Arc<Vec<super::operations::SettleStamp>>,
    /// The settlings on the base's line, earlier ones included, as the last plan found
    /// them (read by `ServerState::decisions`).
    #[serde(skip)]
    pub(crate) line_settles: std::sync::Arc<Vec<super::fold::LineSettling>>,
    /// When each of our own `Own` rows was first dominated (`own_kept`, loaded by the
    /// node before the restore).
    #[serde(skip)]
    pub(crate) own_since: std::sync::Arc<HashMap<super::fold::OwnKey, u64>>,
    /// A recovery in progress at this replica (`crdt::hold`, section 8.8): the
    /// `floor_pending` row, loaded by the node before the restore.
    #[serde(skip)]
    pub(crate) recovery: Option<std::sync::Arc<super::hold::Recovery>>,
    /// The base is eligible by rule 4 alone, as the last plan found it (section 8.8).
    #[serde(skip)]
    pub(crate) floor_base: bool,
    /// Owner answers to re-fold reviews this device took and its base does not carry yet
    /// (section 8.3, "Confirm"). Local, never sent, never in a checkpoint.
    #[serde(skip)]
    pub(crate) refold_answers: Vec<super::refold_write::LocalAnswer>,
    /// (member, channel) whose post or change the post gate refused while the view held
    /// no roster of that member: the node asks for the roster (`crdt_resync`). Local.
    #[serde(skip)]
    pub(crate) post_rosters_wanted: std::sync::Arc<std::sync::Mutex<std::collections::BTreeSet<(String, String)>>>,
    /// Set by the node right after `set_hlc` on any state that authors ops.
    /// Never persisted and never sent: it is our own secret.
    #[serde(skip)]
    signer: Option<OpSigner>,
}

/// The op-log cap of a legacy-anchored server, which has no base to rebuild from.
pub(super) const LEGACY_OP_LOG_CAP: usize = 1000;

/// What a member's storage pledge counts for at most (1 PiB): a member sets any number
/// for itself, and one the app offers stays far below.
pub const MAX_STORAGE_PLEDGE: u64 = 1 << 50;

fn pledge_read(reg: &AdminLwwReg<u64>) -> u64 {
    (*reg.read()).min(MAX_STORAGE_PLEDGE)
}

impl ServerState {
    /// A serialization-only clone: everything the persisted JSON contains, with the
    /// heavy in-memory-only fields left empty, so JSON from this snapshot is identical
    /// to serializing `self` while skipping up to 1000 op-log entries. It moves the
    /// serialization off the event loop, so a burst of N ops serializes ONCE per drain.
    /// Exhaustive destructuring on purpose: adding a ServerState field breaks this at
    /// compile time, forcing a decision on whether it persists.
    pub fn lean_snapshot(&self) -> ServerState {
        let ServerState {
            server_id, name, channels, members, roles, nicknames,
            twitch_usernames, pinned_messages, pinned_by, pinned_post_author, channel_layout, storage_pledges,
            settings, role_permissions, banned_members, muted_members,
            channel_grants, labels, label_assignments, emotes, stickers, deleted,
            member_record, join_secret, join_secrets_retired, join_lock, owner_pin, checkpoint_hlc, member_events, stamps,
            cp_generation, cp_parent, cp_stamped, cp_floor, cp_elem_floor, cp_lineage, cp_cut, cp_settled, cp_retired, cp_endorsed, cp_posts_until, cp_decided, cp_refolded, cp_settles: _, cp_roster: _, retained_print, owner_mark,
            op_log: _, hlc: _, op_log_dedup: _, held: _, id_memo: _, stored: _, base: _, parent: _, signer: _,
            quota: _, ahead: _, cp_retry_at_ms: _, authority: _, cut: _, endorsed: _, view_source: _, retire_rebuilds: _, first_folds: _, cp_rosters: _, settle_base: _, rival_settles: _, line_settles: _, own_since: _, recovery: _, floor_base: _, refold_answers: _, post_rosters_wanted: _,
        } = self;
        // Judged against this replica's own checkpoint: a snapshot or a new checkpoint
        // made from it carries none.
        ServerState {
            server_id: server_id.clone(),
            name: name.clone(),
            channels: channels.clone(),
            members: members.clone(),
            roles: roles.clone(),
            nicknames: nicknames.clone(),
            twitch_usernames: twitch_usernames.clone(),
            pinned_messages: pinned_messages.clone(),
            pinned_by: pinned_by.clone(),
            pinned_post_author: pinned_post_author.clone(),
            channel_layout: channel_layout.clone(),
            storage_pledges: storage_pledges.clone(),
            settings: settings.clone(),
            role_permissions: role_permissions.clone(),
            banned_members: banned_members.clone(),
            muted_members: muted_members.clone(),
            channel_grants: channel_grants.clone(),
            labels: labels.clone(),
            label_assignments: label_assignments.clone(),
            emotes: emotes.clone(),
            stickers: stickers.clone(),
            deleted: *deleted,
            member_record: member_record.clone(),
            join_secret: join_secret.clone(),
            join_secrets_retired: join_secrets_retired.clone(),
            join_lock: join_lock.clone(),
            owner_pin: owner_pin.clone(),
            checkpoint_hlc: checkpoint_hlc.clone(),
            member_events: member_events.clone(),
            stamps: stamps.clone(),
            cp_generation: *cp_generation,
            cp_parent: cp_parent.clone(),
            cp_stamped: *cp_stamped,
            cp_floor: cp_floor.clone(),
            cp_elem_floor: cp_elem_floor.clone(),
            cp_lineage: cp_lineage.clone(),
            cp_cut: cp_cut.clone(),
            cp_settled: cp_settled.clone(),
            cp_retired: cp_retired.clone(),
            cp_endorsed: cp_endorsed.clone(),
            cp_posts_until: cp_posts_until.clone(),
            cp_decided: cp_decided.clone(),
            cp_refolded: cp_refolded.clone(),
            cp_settles: None,
            cp_roster: None,
            owner_mark: owner_mark.clone(),
            retained_print: if self.anchor() == Anchor::Legacy { retained_print.clone() } else { Some(self.current_print()) },
            op_log: Vec::new(),
            hlc: None,
            op_log_dedup: OpKeys::default(),
            held: Vec::new(),
            id_memo: Default::default(),
            stored: Vec::new(),
            base: None,
            parent: None,
            quota: Default::default(),
            ahead: None,
            cp_retry_at_ms: 0,
            authority: Default::default(),
            cut: false,
            endorsed: Default::default(),
            retire_rebuilds: Default::default(),
            first_folds: Default::default(),
            cp_rosters: Default::default(),
            rival_settles: Default::default(),
            line_settles: Default::default(),
            recovery: None,
            floor_base: false,
            refold_answers: Vec::new(),
            post_rosters_wanted: Default::default(),
            own_since: Default::default(),
            settle_base: None,
            view_source: None,
            signer: None,
        }
    }

    /// An ownerless, empty state for `server_id`: what a fold starts from, and what a
    /// joiner holds before the first op lands.
    pub fn skeleton(server_id: String) -> Self {
        Self {
            server_id,
            name: AdminLwwReg::new(String::new(), HlcTimestamp::zero(""), 0),
            channels: HashMap::new(),
            members: HashMap::new(),
            roles: HashMap::new(),
            nicknames: HashMap::new(),
            twitch_usernames: HashMap::new(),
            pinned_messages: HashMap::new(),
            pinned_by: HashMap::new(),
            pinned_post_author: HashMap::new(),
            channel_layout: Vec::new(),
            storage_pledges: HashMap::new(),
            settings: HashMap::new(),
            role_permissions: HashMap::new(),
            banned_members: HashMap::new(),
            muted_members: HashMap::new(),
            channel_grants: HashMap::new(),
            labels: HashMap::new(),
            label_assignments: HashMap::new(),
            emotes: HashMap::new(),
            stickers: HashMap::new(),
            deleted: false,
            member_record: HashMap::new(),
            join_secret: None,
            join_secrets_retired: Vec::new(),
            join_lock: Default::default(),
            owner_pin: None,
            checkpoint_hlc: None,
            member_events: HashMap::new(),
            stamps: Box::default(),
            cp_generation: 0,
            cp_parent: None,
            cp_stamped: false,
            cp_floor: None,
            cp_elem_floor: None,
            cp_lineage: Vec::new(),
            cp_cut: None,
            cp_settled: None,
            cp_retired: Vec::new(),
            cp_endorsed: Vec::new(),
            cp_posts_until: Vec::new(),
            cp_decided: Vec::new(),
            cp_refolded: Vec::new(),
            cp_settles: None,
            cp_roster: None,
            retained_print: None,
            owner_mark: Default::default(),
            op_log: Vec::new(),
            hlc: None,
            op_log_dedup: OpKeys::default(),
            held: Vec::new(),
            id_memo: Default::default(),
            stored: Vec::new(),
            base: None,
            parent: None,
            quota: Default::default(),
            ahead: None,
            cp_retry_at_ms: 0,
            authority: Default::default(),
            cut: false,
            endorsed: Default::default(),
            retire_rebuilds: Default::default(),
            first_folds: Default::default(),
            cp_rosters: Default::default(),
            rival_settles: Default::default(),
            line_settles: Default::default(),
            recovery: None,
            floor_base: false,
            refold_answers: Vec::new(),
            post_rosters_wanted: Default::default(),
            own_since: Default::default(),
            settle_base: None,
            view_source: None,
            signer: None,
        }
    }

    /// A state seeded with its creator as Owner and #general, WITHOUT a founding op:
    /// the shape of every server founded before 0.12, kept for tests of that shape.
    /// New servers are founded with [`ServerState::found`].
    #[cfg(test)]
    pub fn new(server_id: String, name: String, creator_peer_id: String) -> Self {
        let mut hlc = Hlc::new(creator_peer_id.clone());
        let ts = hlc.now();
        let mut s = Self::skeleton(server_id);
        s.seed_founder(&name, &creator_peer_id, &ts);
        s.hlc = Some(hlc);
        s
    }

    /// [`ServerState::found_on`] for a single-device owner.
    #[cfg(test)]
    pub(crate) fn found(name: String, owner_peer_id: String, keypair: NativeKeypair, pk_b64: String) -> (Self, CrdtOp) {
        let device = owner_peer_id.clone();
        Self::found_on(name, owner_peer_id, Founder { device_peer_id: &device, device: None, r_pub: None }, keypair, pk_b64)
    }

    /// Found a new server with a self-certifying id: the founder's signed
    /// `ServerCreated`, already applied, is the first op of its log.
    /// `device` signs the device proof; `r_pub`, the founder's recovery key when its
    /// roster has one, makes the founding nonce commit to it (section 5).
    pub(crate) fn found_on(
        name: String,
        owner_peer_id: String,
        device: Founder<'_>,
        keypair: NativeKeypair,
        pk_b64: String,
    ) -> (Self, CrdtOp) {
        let nonce = match device.r_pub {
            Some(r) if !r.is_empty() => super::authority::committing_nonce(&owner_peer_id, r),
            _ => super::anchor::new_nonce(),
        };
        let server_id = super::anchor::derive_server_id(&owner_peer_id, &nonce);
        let mut s = Self::skeleton(server_id);
        s.set_hlc(Hlc::for_device(owner_peer_id.clone(), device.device_peer_id));
        s.set_signer(keypair, pk_b64);
        if let Some(kp) = device.device {
            s.set_device_signer(kp.clone());
        }
        let committed = super::authority::nonce_commitment(&nonce).is_some();
        let op = s.create_op(CrdtPayload::ServerCreated { name, owner_peer_id, nonce });
        debug_assert!(s.op_allowed(&op), "a fresh founding op must pass its own rule");
        let _ = s.apply_op(&op);
        s.cut = committed;
        (s, op)
    }

    /// The founder's seat: name, Owner role, membership span, #general, and the anchor.
    fn seed_founder(&mut self, name: &str, owner: &str, at: &HlcTimestamp) {
        self.name = AdminLwwReg::new(name.to_string(), at.clone(), MemberRole::Owner.priority());
        self.record_event(owner, MemberEvent::Admit { at: at.clone(), by: String::new(), ask: 0, name: short_name(owner) }, at);
        self.members.insert(owner.to_string(), MemberInfo {
            peer_id: owner.to_string(),
            display_name: short_name(owner),
        });
        self.roles.insert(
            owner.to_string(),
            AdminLwwReg::new(MemberRole::Owner, at.clone(), MemberRole::Owner.priority()),
        );
        let general_id = format!("{}-general", &self.server_id[..8.min(self.server_id.len())]);
        self.channels.entry(general_id.clone()).or_insert_with(|| ChannelInfo {
            channel_id: general_id,
            name: "general".to_string(),
            category: None,
            channel_type: ChannelType::Text,
            visibility: ChannelVisibility::Everyone,
            posting: ChannelPosting::Everyone,
            is_public: false,
            slow_mode: 0,
            media_only: false,
            visibility_labels: Vec::new(),
            posting_labels: Vec::new(),
            voice_chat: VoiceChat::Server,
        });
        if self.owner_pin.is_none() {
            self.owner_pin = Some(owner.to_string());
        }
    }

    /// What this replica rebuilds from.
    pub fn anchor(&self) -> Anchor {
        if self.checkpoint_hlc.is_some() {
            Anchor::Checkpoint
        } else if super::anchor::is_genesis_id(&self.server_id) {
            Anchor::Genesis
        } else {
            Anchor::Legacy
        }
    }

    /// The owner every founding op, checkpoint and snapshot must name.
    pub fn anchor_owner(&self) -> Option<String> {
        self.owner_pin.clone().or_else(|| self.current_owner())
    }

    /// `master`'s record as events: its own, or for a state persisted before 0.14 the
    /// events behind its spans.
    pub(crate) fn events_of(&self, master: &str) -> std::borrow::Cow<'_, [MemberEvent]> {
        match self.member_events.get(master) {
            Some(events) => std::borrow::Cow::Borrowed(events.as_slice()),
            None => std::borrow::Cow::Owned(
                self.member_record.get(master).map(|spans| super::members::from_spans(spans)).unwrap_or_default(),
            ),
        }
    }

    /// Enter `event` into `master`'s record at its own clock and fold the spans again.
    /// Membership follows the last span; when the current span now starts later, what
    /// the member held from before it is void, as a removal would have left it.
    fn record_event(&mut self, master: &str, event: MemberEvent, at: &HlcTimestamp) {
        let mut events = self.events_of(master).into_owned();
        // A member from before spans existed has no record: a repeat admission opens none,
        // which would make it a member only from now (0.12.2 left it unrecorded too).
        if events.is_empty() && self.members.contains_key(master) && matches!(event, MemberEvent::Admit { .. }) {
            return;
        }
        // The second layer of HOL-SEC-265, for the paths that apply without the rules.
        if !self.folds_as_014() && !super::members::bounded(&events, &event) {
            return;
        }
        if !super::members::insert(&mut events, event) {
            return;
        }
        self.rederive(master, events, at);
    }

    /// Take `events` as `master`'s whole record and fold its spans again, with what a span
    /// closing or opening later implies; the re-fold's membership revert runs it too (R33-3).
    pub(crate) fn rederive(&mut self, master: &str, events: Vec<MemberEvent>, at: &HlcTimestamp) {
        let open_of = |spans: Option<&Vec<MemberSpan>>| spans.and_then(|s| s.last()).filter(|s| s.until_ms == u64::MAX).cloned();
        let before = open_of(self.member_record.get(master));
        let spans = super::members::derive(&events);
        let after = open_of(Some(&spans));
        let name = after.as_ref().and_then(|s| super::members::opening_name(&events, s)).map(str::to_string);
        self.member_events.insert(master.to_string(), events);
        if spans.is_empty() {
            self.member_record.remove(master);
        } else {
            self.member_record.insert(master.to_string(), spans);
        }
        let start = |s: &MemberSpan| s.from_hlc.clone().unwrap_or(HlcTimestamp { physical_ms: s.from_ms, counter: 0, actor: String::new() });
        match (before, after) {
            (Some(_), None) => {
                self.join_lock.note_removal(at);
                // As unassignments that keep their stamps, so a late assignment from the
                // span that ended stays decided (HOL-SEC-263).
                let held = if self.folds_as_014() { Vec::new() } else { self.label_assignments.get(master).cloned().unwrap_or_default() };
                for label in held {
                    self.write_assignment(master, &label, at, false);
                }
                self.members.remove(master);
                self.roles.remove(master);
                self.nicknames.remove(master);
                self.twitch_usernames.remove(master);
                self.storage_pledges.remove(master);
            }
            (None, Some(span)) => {
                let from = start(&span);
                let display_name = name.unwrap_or_else(|| short_name(master));
                self.members.entry(master.to_string()).or_insert_with(|| MemberInfo { peer_id: master.to_string(), display_name });
                self.roles.entry(master.to_string()).or_insert_with(|| {
                    AdminLwwReg::new(MemberRole::Member, from, MemberRole::Member.priority())
                });
            }
            (Some(was), Some(span)) if start(&was) != start(&span) => {
                let from = start(&span);
                if let (Some(name), Some(info)) = (name, self.members.get_mut(master)) {
                    info.display_name = name;
                }
                if from > start(&was) {
                    self.nicknames.retain(|k, r| k != master || *r.hlc() >= from);
                    self.twitch_usernames.retain(|k, r| k != master || *r.hlc() >= from);
                    self.storage_pledges.retain(|k, r| k != master || *r.hlc() >= from);
                    if self.roles.get(master).is_some_and(|r| *r.hlc() < from) {
                        self.roles.insert(master.to_string(), AdminLwwReg::new(MemberRole::Member, from, MemberRole::Member.priority()));
                    }
                }
            }
            _ => {}
        }
    }

    /// A per-member register write dated before the member's current span, or while the
    /// member is out: a removal voided it (`crdt::dominance` drops the same at the door).
    fn before_span(&self, master: &str, at: &HlcTimestamp) -> bool {
        match self.member_record.get(master).and_then(|s| s.last()) {
            Some(last) if last.until_ms == u64::MAX => {
                last.from_hlc.as_ref().map_or(at.physical_ms < last.from_ms, |from| at < from)
            }
            _ => false,
        }
    }

    /// Was `master` a member at `at_ms` (the author's own clock), give or take
    /// `MEMBER_SPAN_SLACK_MS`?
    pub fn was_member_at(&self, master: &str, at_ms: u64) -> bool {
        self.member_record.get(master).is_some_and(|spans| spans.iter().any(|s| {
            s.from_ms.saturating_sub(MEMBER_SPAN_SLACK_MS) <= at_ms
                && at_ms < s.until_ms.saturating_add(MEMBER_SPAN_SLACK_MS)
        }))
    }

    /// When `master` last left, if the record shows it gone now.
    pub fn left_at(&self, master: &str) -> Option<u64> {
        self.member_record.get(master)?.last().filter(|s| s.until_ms != u64::MAX).map(|s| s.until_ms)
    }

    /// The clock of the op that ended `master`'s last membership, if it is gone now.
    pub fn left_by(&self, master: &str) -> Option<&HlcTimestamp> {
        self.member_record.get(master)?.last().filter(|s| s.until_ms != u64::MAX)?.until_hlc.as_ref()
    }

    /// Move our clock past the ask that admitted `master` (our own identity): its leave
    /// must be stamped later than every ask of that membership, which may sit ahead of
    /// the wall (`node::sync_handler::ask_stamp`), or its next ask repeats one.
    pub fn witness_own_ask(&mut self, master: &str) {
        let Some(at) = self.member_record.get(master).and_then(|s| s.last()).filter(|s| s.until_ms == u64::MAX).map(|s| s.asked_at) else {
            return;
        };
        let (Ok(at), Some(hlc)) = (u64::try_from(at), self.hlc.as_mut()) else { return };
        hlc.witness(&HlcTimestamp { physical_ms: at, counter: 0, actor: master.to_string() });
    }

    /// When `master`'s current membership began, if the record holds an open span.
    pub fn member_since(&self, master: &str) -> Option<u64> {
        self.member_record.get(master)?.last().filter(|s| s.until_ms == u64::MAX).map(|s| s.from_ms)
    }

    /// Install our clock. A fresh clock reseeds from the wall, so it witnesses the newest
    /// op this state retains: a wall that stepped back would otherwise re-mint at or below
    /// our own earlier stamps.
    pub fn set_hlc(&mut self, hlc: Hlc) {
        self.hlc = Some(hlc);
        self.witness_retained();
    }

    /// Only admitted ops move our clock (as in `ingest_remote`); `create_op` keeps us
    /// off the stamps of held ones. One witness of the newest stamp the drift bound
    /// lets in: one per op would log a refusal per op on every start.
    fn witness_retained(&mut self) {
        let Some(hlc) = self.hlc.as_mut() else { return };
        let bound = super::hlc::wall_clock_ms().saturating_add(super::hlc::MAX_DRIFT_MS);
        if let Some(newest) = self.op_log.iter().map(|op| &op.hlc).filter(|h| h.physical_ms <= bound).max() {
            hlc.witness(newest);
        }
    }

    /// Install the MASTER keypair this replica signs its own ops with. Goes hand in hand
    /// with `set_hlc`: a state that can author an op must be able to sign it, or every
    /// peer rejects what it produces.
    pub(crate) fn set_signer(&mut self, keypair: NativeKeypair, pk_b64: String) {
        self.signer = Some(OpSigner { keypair, pk_b64, device: None });
    }

    /// Install this device's key beside the master's, so every op it authors carries
    /// the device proof (DEVICE_PROOF_DESIGN section 6). The HLC must mint in its lane.
    pub(crate) fn set_device_signer(&mut self, device: NativeKeypair) {
        if let Some(s) = self.signer.as_mut() {
            s.device = Some(device);
        }
    }

    /// This device's key, when installed.
    pub(crate) fn device_signer(&self) -> Option<&NativeKeypair> {
        self.signer.as_ref().and_then(|s| s.device.as_ref())
    }

    /// Fold any per-member entry keyed by a DEVICE id into its MASTER identity, so one
    /// human appears once. A LOCAL cleanup that emits no CRDT op: legacy servers recorded
    /// joiners under their device id before membership was canonicalized, and future ops
    /// are already master-keyed at the source. Returns true if anything was re-keyed.
    ///
    /// LWW registers fold via `AdminLwwReg::merge` (pure HLC), while plain entries keep
    /// an existing master entry and otherwise adopt the device entry's value.
    ///
    /// SECURITY (E8): a device-keyed role, ban or mute register was judged against
    /// whatever rank the device id read as when it arrived (Member, if it could not be
    /// resolved yet), so it may only be ADOPTED by a master that has no register of its
    /// own, never lands on the Owner, never carries Owner, and a ban or mute never lands
    /// on a Moderator or above. Anchored servers never run this at all.
    pub fn canonicalize_members(&mut self, resolve: impl Fn(&str) -> String) -> bool {
        let mut changed = false;

        // Helper: re-key an AdminLwwReg map device→master, merging on collision.
        fn fold_lww<V: Clone>(
            map: &mut HashMap<String, AdminLwwReg<V>>,
            resolve: &impl Fn(&str) -> String,
        ) -> bool {
            let mut changed = false;
            let keys: Vec<String> = map.keys().cloned().collect();
            for k in keys {
                let master = resolve(&k);
                if master == k {
                    continue; // already canonical (or unknown → self)
                }
                if let Some(dev_reg) = map.remove(&k) {
                    match map.get_mut(&master) {
                        Some(existing) => existing.merge(&dev_reg),
                        None => {
                            map.insert(master, dev_reg);
                        }
                    }
                    changed = true;
                }
            }
            changed
        }

        // members: keep existing master entry; else adopt device entry under master.
        {
            let keys: Vec<String> = self.members.keys().cloned().collect();
            for k in keys {
                let master = resolve(&k);
                if master == k {
                    continue;
                }
                if let Some(mut info) = self.members.remove(&k) {
                    info.peer_id = master.clone();
                    self.members.entry(master).or_insert(info);
                    changed = true;
                }
            }
        }

        // Adopt-only fold for the registers that carry authority over the master.
        fn adopt_lww<V: Clone>(
            map: &mut HashMap<String, AdminLwwReg<V>>,
            resolve: &impl Fn(&str) -> String,
            may_land: impl Fn(&str, &V) -> bool,
        ) -> bool {
            let mut changed = false;
            let keys: Vec<String> = map.keys().cloned().collect();
            for k in keys {
                let master = resolve(&k);
                if master == k || map.contains_key(&master) {
                    continue;
                }
                if map.get(&k).is_some_and(|reg| may_land(&master, reg.read()))
                    && let Some(reg) = map.remove(&k)
                {
                    map.insert(master, reg);
                    changed = true;
                }
            }
            changed
        }

        let owner = self.current_owner();
        let is_owner = |m: &str| owner.as_deref() == Some(m);
        let ranks: HashMap<String, MemberRole> = self
            .roles
            .iter()
            .map(|(k, reg)| (k.clone(), reg.read().clone()))
            .collect();
        let below_moderator = |m: &str| {
            ranks.get(m).is_none_or(|r| r.priority() < MemberRole::Moderator.priority())
        };
        changed |= adopt_lww(&mut self.roles, &resolve, |m, role| {
            !is_owner(m) && *role != MemberRole::Owner
        });
        changed |= fold_lww(&mut self.nicknames, &resolve);
        changed |= fold_lww(&mut self.twitch_usernames, &resolve);
        changed |= fold_lww(&mut self.storage_pledges, &resolve);
        changed |= adopt_lww(&mut self.banned_members, &resolve, |m, _| below_moderator(m));
        changed |= adopt_lww(&mut self.muted_members, &resolve, |m, _| below_moderator(m));
        // channel_grants: per-channel inner maps are master-keyed like mutes.
        for regs in self.channel_grants.values_mut() {
            changed |= fold_lww(regs, &resolve);
        }

        // label_assignments: Vec<label_id> per member — union under master.
        {
            let keys: Vec<String> = self.label_assignments.keys().cloned().collect();
            for k in keys {
                let master = resolve(&k);
                if master == k {
                    continue;
                }
                if let Some(labels) = self.label_assignments.remove(&k) {
                    let entry = self.label_assignments.entry(master).or_default();
                    for l in labels {
                        if !entry.contains(&l) {
                            entry.push(l);
                        }
                    }
                    changed = true;
                }
            }
        }

        changed
    }

    /// Restore the log from the stored rows, at startup: `(op, parked_until)` in any
    /// order. The base is picked from the ROWS (the greatest checkpoint whose parent is
    /// held), never from the state JSON, which a separate job wrote. When the rows fold
    /// into the set the saved fingerprint names, the saved state stands; otherwise the
    /// state is refolded and `true` tells the caller to save it.
    pub fn restore_op_log(&mut self, rows: Vec<(CrdtOp, Option<u64>)>) -> super::fold::Restored {
        let restored = self.restore_rows(rows);
        self.witness_retained();
        restored
    }

    /// The identity our ops are authored by, once a signer is set.
    pub(crate) fn signer_master(&self) -> Option<String> {
        self.signer.as_ref().map(|s| s.keypair.peer_id())
    }

    /// Generate a new CrdtOp with our HLC, signed with our master key, but do NOT apply
    /// it: the caller applies after broadcasting.
    ///
    /// The signer is `expect`ed exactly the way the HLC is: an unsigned op is refused by
    /// every peer, so a missing signer must fail loudly rather than emit ops that
    /// silently vanish on the network.
    pub(crate) fn signer_set(&self) -> bool {
        self.signer.is_some()
    }

    pub fn create_op(&mut self, payload: CrdtPayload) -> CrdtOp {
        self.ensure_dedup();
        let hlc = self
            .hlc
            .as_mut()
            .expect("HLC must be set before creating ops");
        // A wall stepped back past the drift bound leaves our clock below ops we hold,
        // and a stamp we already used would make this op a duplicate of that one.
        let mut ts = hlc.now();
        while self.op_log_dedup.contains_key(&(hlc.actor().to_string(), ts.clone()))
            || self.held.iter().any(|(h, _)| h.author == hlc.actor() && h.hlc == ts)
        {
            ts = hlc.now();
        }
        let mut op = CrdtOp {
            server_id: self.server_id.clone(),
            hlc: ts,
            author: hlc.actor().to_string(),
            payload,
            auth: None,
            dev: None,
        };
        let signer = self
            .signer
            .as_ref()
            .expect("signer must be set before creating ops");
        op.sign(&signer.keypair, &signer.pk_b64);
        if let Some(device) = &signer.device {
            op.sign_device(device);
            debug_assert!(op.proven_device().is_some(), "the HLC mints outside this device's lane");
        }
        op
    }

    /// The peer_id currently holding the Owner role, if any. A state with no
    /// Owner is either a fresh join skeleton or a server whose founding op has
    /// not arrived yet, and is the ONLY state a `ServerCreated` may act on.
    pub fn current_owner(&self) -> Option<String> {
        self.roles
            .iter()
            .find(|(_, reg)| *reg.read() == MemberRole::Owner)
            .map(|(pid, _)| pid.clone())
    }

    /// Pull every LWW register in this state back inside the clock bound.
    ///
    /// A `ServerStateSnapshot` is adopted wholesale from one responder during a join, so
    /// its registers are only as honest as that peer, and a register stamped in the far
    /// future would outrank every later honest write forever. Clamping bounds the damage
    /// to "the value is wrong" instead of "the field is locked". Returns how many were
    /// pulled back. Exhaustive destructuring, like `lean_snapshot`, so a new field breaks
    /// this at compile time.
    pub fn clamp_future_hlcs(&mut self, now_ms: u64) -> usize {
        let max_ms = now_ms.saturating_add(super::hlc::MAX_DRIFT_MS);
        let mut clamped = 0usize;

        fn clamp_map<V: Clone>(map: &mut HashMap<String, AdminLwwReg<V>>, max_ms: u64) -> usize {
            let mut n = 0;
            for reg in map.values_mut() {
                if reg.clamp_hlc(max_ms) {
                    n += 1;
                }
            }
            n
        }

        let ServerState {
            name, roles, nicknames, twitch_usernames, storage_pledges, settings,
            role_permissions, banned_members, muted_members, channel_grants, join_secret, join_lock, stamps,
            // No timestamp of their own — these converge through the ops that
            // write them, never through an LWW register.
            server_id: _, channels: _, members: _, pinned_messages: _, pinned_by: _, pinned_post_author: _,
            channel_layout: _, labels: _, label_assignments: _, emotes: _,
            stickers: _, deleted: _, member_record: _, owner_pin: _, join_secrets_retired: _,
            checkpoint_hlc: _, op_log: _, hlc: _, op_log_dedup: _, held: _,
            id_memo: _, stored: _, base: _, parent: _, signer: _, member_events: _,
            cp_generation: _, cp_parent: _, cp_stamped: _, cp_floor, cp_elem_floor, cp_lineage: _, cp_cut: _, cp_settled: _, cp_retired: _, cp_endorsed: _, cp_posts_until: _, cp_decided: _, cp_refolded: _, cp_settles: _, cp_roster: _, retained_print: _, owner_mark: _, quota: _, ahead: _, cp_retry_at_ms: _, authority: _, cut: _, endorsed: _, view_source: _, retire_rebuilds: _, first_folds: _, cp_rosters: _, settle_base: _, rival_settles: _, line_settles: _, own_since: _, recovery: _, floor_base: _, refold_answers: _, post_rosters_wanted: _,
        } = self;

        if name.clamp_hlc(max_ms) {
            clamped += 1;
        }
        if join_secret.as_mut().is_some_and(|reg| reg.clamp_hlc(max_ms)) {
            clamped += 1;
        }
        clamped += join_lock.clamp_hlcs(max_ms);
        clamped += stamps.clamp(max_ms);
        for f in [cp_floor, cp_elem_floor].into_iter().flatten().filter(|f| f.physical_ms > max_ms) {
            f.physical_ms = max_ms;
            clamped += 1;
        }
        clamped += clamp_map(roles, max_ms);
        clamped += clamp_map(nicknames, max_ms);
        clamped += clamp_map(twitch_usernames, max_ms);
        clamped += clamp_map(storage_pledges, max_ms);
        clamped += clamp_map(settings, max_ms);
        clamped += clamp_map(role_permissions, max_ms);
        clamped += clamp_map(banned_members, max_ms);
        clamped += clamp_map(muted_members, max_ms);
        for regs in channel_grants.values_mut() {
            clamped += clamp_map(regs, max_ms);
        }
        clamped
    }

    /// Apply an op at the tail of the log, WITHOUT judging it: callers run
    /// `op_allowed` first (remote ingest goes through `ingest_remote`). Idempotent.
    ///
    /// `Ok(true)` when the op was new here and entered the op log: the ONE signal
    /// callers persist, emit and re-flood on. The log's length cannot say it, since at
    /// the legacy cap each insert drains an op. An op older than the whole retained
    /// legacy window drains straight back out and reports `false`, or two nodes would
    /// re-flood it to each other forever.
    pub fn apply_op(&mut self, op: &CrdtOp) -> Result<bool, String> {
        if op.server_id != self.server_id {
            return Err(format!(
                "Op server_id {} doesn't match {}",
                op.server_id, self.server_id
            ));
        }
        self.ensure_dedup();
        let dedup_key = (op.author.clone(), op.hlc.clone());
        if self.op_log_dedup.contains_key(&dedup_key) {
            return Ok(false);
        }
        if let Some(hlc) = &mut self.hlc {
            hlc.witness(&op.hlc);
        }
        self.apply_payload(op);
        self.log_admitted(op.clone());
        Ok(self.op_log_dedup.contains_key(&dedup_key))
    }

    /// The dedup map is not persisted: rebuild it from the log and the stored rows on
    /// first use.
    pub(super) fn ensure_dedup(&mut self) {
        if self.op_log_dedup.is_empty() && !(self.op_log.is_empty() && self.stored.is_empty()) {
            self.op_log_dedup = self
                .op_log
                .iter()
                .chain(self.stored.iter().map(|(o, _)| o))
                .map(|o| ((o.author.clone(), o.hlc.clone()), o.content_hash()))
                .collect();
        }
    }

    /// Whether `master` authored an op this replica keeps: folded, stored (parked or
    /// dormant) or held.
    pub(crate) fn has_op_author(&self, master: &str) -> bool {
        let kept = if self.op_log_dedup.is_empty() {
            self.op_log.iter().chain(self.stored.iter().map(|(o, _)| o)).any(|op| op.author == master)
        } else {
            self.op_log_dedup.has_author(master)
        };
        kept || self.held.iter().any(|(op, _)| op.author == master)
    }

    /// Enter an applied op into the log in fold order. A legacy log is capped.
    pub(super) fn log_admitted(&mut self, op: CrdtOp) {
        let pos = self
            .op_log
            .binary_search_by(|existing| fold_order(existing, &op))
            .unwrap_or_else(|pos| pos);
        self.op_log_dedup.insert((op.author.clone(), op.hlc.clone()), op.content_hash());
        self.op_log.insert(pos, op);
        if self.anchor() == Anchor::Legacy && self.op_log.len() > LEGACY_OP_LOG_CAP {
            let drain = self.op_log.len() - LEGACY_OP_LOG_CAP;
            for gone in self.op_log.drain(..drain) {
                self.op_log_dedup.remove(&(gone.author, gone.hlc));
            }
        }
    }

    /// The state change an op makes, and nothing else: no dedup, no log, no judgment.
    /// The fold replays admitted ops through this in HLC order.
    pub(super) fn apply_payload(&mut self, op: &CrdtOp) {
        let at = &op.hlc;
        if self.cp_floor.as_ref().is_some_and(|f| at <= f) && super::dominance::below_floor_counts(&op.payload) {
            return;
        }
        if self.cp_elem_floor.as_ref().is_some_and(|f| at <= f) && super::dominance::element_op(&op.payload) {
            return;
        }
        match &op.payload {
            CrdtPayload::ServerCreated { name, owner_peer_id, .. } => {
                // `op_allowed` admits a founding op only on an ownerless state; the
                // guard keeps a local replay path from re-seating anyone.
                if self.current_owner().is_none() {
                    // Older builds never bounded a founding name and the op cannot be
                    // re-signed, so a name the rename rule refuses founds the server
                    // unnamed instead of refusing it, and never enters a checkpoint.
                    let fits = self.folds_as_014() || super::limits::valid_text(name, super::limits::MAX_SERVER_NAME_CHARS);
                    self.seed_founder(if fits { name } else { "" }, owner_peer_id, at);
                }
            }

            CrdtPayload::ServerCheckpoint { state, covers } => {
                // Only a legacy replica's arrival-order path reaches here; the fold
                // rebases through `apply_base`.
                if let Some(base) = parse_state(state) {
                    self.rebase_on(base, &op.author, covers);
                }
            }

            CrdtPayload::ServerRenamed { new_name } => {
                let priority = self.author_priority(&op.author);
                self.name.merge(&AdminLwwReg::new(new_name.clone(), at.clone(), priority));
            }

            CrdtPayload::ServerSettingChanged { key, value } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.settings, key, value.clone(), at, priority);
            }

            CrdtPayload::JoinKeySet { secret } => {
                let remote = AdminLwwReg::new(secret.clone(), at.clone(), MemberRole::Owner.priority());
                match self.join_secret.as_mut() {
                    Some(reg) => {
                        let held = (reg.hlc().clone(), reg.read().clone());
                        reg.merge(&remote);
                        let current = reg.read().clone();
                        let loser = if current == held.1 { (at.clone(), secret.clone()) } else { held };
                        // An invite reset moves the lock, as a kick does: a member that
                        // missed it cannot prove the newest door, so it reads no parked ask
                        // until a member hands it the door together with the reset.
                        if loser.1 != current {
                            self.retire_join_secret(loser);
                            self.join_lock.note_removal(at);
                        }
                        self.join_secrets_retired.retain(|(_, s)| *s != current);
                    }
                    None => self.join_secret = Some(remote),
                }
            }

            CrdtPayload::JoinLock { link, door, grants } => {
                let owner = self.anchor_owner().unwrap_or_default();
                let by_owner = !owner.is_empty() && op.author == owner;
                self.join_lock.apply_op(link, door.as_ref(), grants, at, &owner, by_owner);
            }

            CrdtPayload::ServerDeleted { .. } => {
                // Tombstone: latch `deleted` and drain membership so the server can no
                // longer be acted upon, but KEEP `server_id` and `op_log` so this node
                // keeps serving the deletion op to reconnecting peers. Owner-authorship
                // is validated at the INGEST sites: the CRDT layer has no transport
                // context.
                self.deleted = true;
                self.members.clear();
                self.roles.clear();
                self.channels.clear();
                self.nicknames.clear();
                self.twitch_usernames.clear();
                self.storage_pledges.clear();
                self.label_assignments.clear();
                self.pinned_messages.clear();
                self.pinned_by.clear();
                self.pinned_post_author.clear();
            }

            CrdtPayload::ChannelAdded { channel_id, name, category, channel_type } => {
                // The cap again, for the paths that apply without the rules (the re-fold's
                // held ops, a legacy server's arrival order).
                if !self.folds_as_014() && !self.channel_fits(channel_id) {
                    return;
                }
                let stamps = self.stamps.channels.entry(channel_id.clone()).or_default();
                if !newer(&stamps.exist, at) {
                    return;
                }
                raise(&mut stamps.exist, at);
                if !self.channels.contains_key(channel_id) {
                    stamps.created = Some(at.clone());
                    let ct = match channel_type.as_str() {
                        "voice" => ChannelType::Voice,
                        _ => ChannelType::Text,
                    };
                    self.channels.insert(channel_id.clone(), ChannelInfo {
                        channel_id: channel_id.clone(),
                        name: name.clone(),
                        category: category.clone(),
                        channel_type: ct,
                        visibility: ChannelVisibility::Everyone,
                        posting: ChannelPosting::Everyone,
                        is_public: false,
                        slow_mode: 0,
                        media_only: false,
                        visibility_labels: Vec::new(),
                        posting_labels: Vec::new(),
                        voice_chat: VoiceChat::Server,
                    });
                }
            }

            CrdtPayload::ChannelRemoved { channel_id } => {
                if !self.channels.contains_key(channel_id) && !self.folds_as_014() {
                    return;
                }
                let stamps = self.stamps.channels.entry(channel_id.clone()).or_default();
                if newer(&stamps.exist, at) {
                    raise(&mut stamps.exist, at);
                    self.channels.remove(channel_id);
                    // The existence stamp decides every older pin from here (HOL-SEC-258).
                    self.pinned_messages.remove(channel_id);
                    self.pinned_by.remove(channel_id);
                    self.pinned_post_author.remove(channel_id);
                    self.stamps.pins.remove(channel_id);
                    self.stamps.pin_floor.remove(channel_id);
                    self.settings.remove(&super::limits::nsfw_key(channel_id));
                    // Its grants go as lifted registers, never deleted entries: a late
                    // grant older than the removal must still find one (HOL-SEC-260).
                    if !self.folds_as_014() {
                        let priority = self.author_priority(&op.author);
                        if let Some(regs) = self.channel_grants.get_mut(channel_id) {
                            let peers: Vec<String> = regs.keys().cloned().collect();
                            for p in peers {
                                merge_into(regs, &p, 0u64, at, priority);
                            }
                        }
                    }
                }
            }

            CrdtPayload::ChannelRenamed { channel_id, new_name } => {
                if self.channel_field(channel_id, at, |c| &mut c.name) {
                    self.channel_mut(channel_id).name = new_name.clone();
                }
            }

            CrdtPayload::MemberAdded { peer_id, display_name, ask, .. } => {
                let ask = ask.as_ref().map_or(super::members::LEGACY_ASK, |a| a.at);
                let event = MemberEvent::Admit { at: at.clone(), by: op.author.clone(), ask, name: display_name.clone() };
                self.record_event(peer_id, event, at);
            }

            CrdtPayload::MemberRemoved { peer_id, .. } => {
                let event = if *peer_id == op.author {
                    MemberEvent::Leave { at: at.clone() }
                } else {
                    MemberEvent::Remove { at: at.clone() }
                };
                self.record_event(peer_id, event, at);
            }

            // Both visibility arms still clear and date the inert `is_public` flag, as old
            // replicas do, so the fold stays the same on every build.
            CrdtPayload::ChannelVisibilityChanged { channel_id, visibility } => {
                let visibility = parse_visibility(visibility);
                let restricts = visibility != ChannelVisibility::Everyone;
                if self.late_restriction_closes(channel_id, restricts, false, at) {
                    self.channel_mut(channel_id).is_public = false;
                }
                if self.channel_field(channel_id, at, |c| &mut c.visibility) {
                    self.channel_mut(channel_id).visibility = visibility;
                }
                self.close_if_restricted(channel_id, at);
            }

            CrdtPayload::ChannelPostingChanged { channel_id, posting } => {
                if self.channel_field(channel_id, at, |c| &mut c.posting) {
                    self.channel_mut(channel_id).posting = match posting.as_str() {
                        "moderator" => ChannelPosting::ModeratorPlus,
                        "admin" => ChannelPosting::AdminPlus,
                        _ => ChannelPosting::Everyone,
                    };
                }
            }

            // Public channels are removed. The one op still admitted closes the flag
            // exactly as a 0.14 replica applies it, so both builds fold it alike; the
            // flag itself is read only by `channels_old_clients_serve`.
            CrdtPayload::ChannelPublicChanged { channel_id, is_public: false } => {
                if self.channel_field(channel_id, at, |c| &mut c.public) {
                    let st = self.stamps.channels.entry(channel_id.clone()).or_default();
                    st.set = Some(at.clone());
                    st.set_vis = st.visibility.clone();
                    st.set_labels = st.vis_labels.clone();
                    let ch = self.channel_mut(channel_id);
                    if ch.channel_type == ChannelType::Text {
                        ch.is_public = false;
                    }
                }
            }
            CrdtPayload::ChannelPublicChanged { .. } => {}

            CrdtPayload::ChannelSlowModeChanged { channel_id, seconds } => {
                if self.channel_field(channel_id, at, |c| &mut c.slow) {
                    self.channel_mut(channel_id).slow_mode = *seconds;
                }
            }

            CrdtPayload::ChannelMediaOnlyChanged { channel_id, media_only } => {
                if self.channel_field(channel_id, at, |c| &mut c.media) {
                    self.channel_mut(channel_id).media_only = *media_only;
                }
            }

            CrdtPayload::ChannelVoiceChatChanged { channel_id, mode } => {
                if self.channel_field(channel_id, at, |c| &mut c.voice) {
                    self.channel_mut(channel_id).voice_chat = *mode;
                }
            }

            CrdtPayload::ChannelNsfwChanged { channel_id, nsfw } => {
                let made_after = self.stamps.channels.get(channel_id).and_then(|c| c.created.as_ref()).is_some_and(|c| c > at);
                if self.channels.contains_key(channel_id) && !made_after {
                    let priority = self.author_priority(&op.author);
                    merge_into(&mut self.settings, &super::limits::nsfw_key(channel_id), nsfw.to_string(), at, priority);
                }
            }

            CrdtPayload::VoiceAfkChanged { channel_id, minutes } => {
                let made_after = self.stamps.channels.get(channel_id).and_then(|c| c.created.as_ref()).is_some_and(|c| c > at);
                if !made_after {
                    let priority = self.author_priority(&op.author);
                    merge_into(&mut self.settings, super::limits::AFK_VOICE_KEY, super::limits::afk_voice_value(channel_id, *minutes), at, priority);
                }
            }

            CrdtPayload::ChannelVisibilityLabelsChanged { channel_id, labels } => {
                if self.late_restriction_closes(channel_id, !labels.is_empty(), true, at) {
                    self.channel_mut(channel_id).is_public = false;
                }
                if self.channel_field(channel_id, at, |c| &mut c.vis_labels) {
                    self.channel_mut(channel_id).visibility_labels = labels.clone();
                }
                self.close_if_restricted(channel_id, at);
            }

            CrdtPayload::ChannelPostingLabelsChanged { channel_id, labels } => {
                if self.channel_field(channel_id, at, |c| &mut c.post_labels) {
                    self.channel_mut(channel_id).posting_labels = labels.clone();
                }
            }

            // Grants, mutes and bans keep their lifted register as a tombstone: a late
            // op older than the lift must find it.
            CrdtPayload::ChannelGrantSet { channel_id, peer_id, expires_at } => {
                if self.grant_moot(channel_id, at) {
                    return;
                }
                let priority = self.author_priority(&op.author);
                let per_chan = self.channel_grants.entry(channel_id.clone()).or_default();
                merge_into(per_chan, peer_id, *expires_at, at, priority);
            }

            CrdtPayload::ChannelGrantRevoked { channel_id, peer_id } => {
                if self.grant_moot(channel_id, at) {
                    return;
                }
                let priority = self.author_priority(&op.author);
                let per_chan = self.channel_grants.entry(channel_id.clone()).or_default();
                merge_into(per_chan, peer_id, 0u64, at, priority);
            }

            CrdtPayload::RoleChanged { peer_id, role, priority } => {
                // The payload's `priority` is inert wire-compat metadata: merge is pure
                // HLC LWW and authority is enforced by can_change_role at author and
                // ingest. Old clients still merge priority-first, so keep sending it.
                if self.before_span(peer_id, at) {
                    return;
                }
                let was_moderation = self.roles.get(peer_id).is_some_and(|r| r.read().priority() >= MemberRole::Moderator.priority());
                merge_into(&mut self.roles, peer_id, role.clone(), at, *priority);
                // A demoted mod still holds the change key the lock must now leave behind.
                if was_moderation && self.roles[peer_id].read().priority() < MemberRole::Moderator.priority() {
                    self.join_lock.note_removal(at);
                }
            }

            CrdtPayload::NicknameChanged { peer_id, nickname } => {
                if !self.before_span(peer_id, at) {
                    let priority = self.author_priority(&op.author);
                    merge_into(&mut self.nicknames, peer_id, nickname.clone(), at, priority);
                }
            }

            CrdtPayload::TwitchUsernameChanged { peer_id, twitch_username } => {
                if !self.before_span(peer_id, at) {
                    let priority = self.author_priority(&op.author);
                    merge_into(&mut self.twitch_usernames, peer_id, twitch_username.clone(), at, priority);
                }
            }

            CrdtPayload::ChannelLayoutUpdated { layout_json } => {
                if newer(&self.stamps.layout, at)
                    && let Ok(layout) = serde_json::from_str::<Vec<ChannelLayoutItem>>(layout_json)
                {
                    self.channel_layout = layout;
                    raise(&mut self.stamps.layout, at);
                }
            }

            CrdtPayload::MessagePinned { channel_id, message_id } => {
                self.write_pin(channel_id, message_id, at, Some(&op.author));
            }

            CrdtPayload::MessageUnpinned { channel_id, message_id } => {
                self.write_pin(channel_id, message_id, at, None);
            }

            CrdtPayload::PinnedPostAuthor { channel_id, message_id, pin, author } => {
                if self.post_author_fits(&op.author, channel_id, message_id, pin, author) {
                    let entry = PostAuthor { author: author.clone(), at: at.clone() };
                    self.pinned_post_author.entry(channel_id.clone()).or_default().insert(message_id.clone(), entry);
                }
            }

            CrdtPayload::StoragePledgeChanged { peer_id, pledge_bytes } => {
                if !self.before_span(peer_id, at) {
                    let priority = self.author_priority(&op.author);
                    merge_into(&mut self.storage_pledges, peer_id, *pledge_bytes, at, priority);
                }
            }

            CrdtPayload::RolePermissionsChanged { role, permissions } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.role_permissions, role, *permissions, at, priority);
            }

            CrdtPayload::MemberBanned { peer_id, .. } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.banned_members, peer_id, true, at, priority);
                // Ban = kick + prevent rejoin.
                self.record_event(peer_id, MemberEvent::Remove { at: at.clone() }, at);
            }

            CrdtPayload::MemberUnbanned { peer_id } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.banned_members, peer_id, false, at, priority);
            }

            CrdtPayload::MemberMuted { peer_id, expires_at } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.muted_members, peer_id, *expires_at, at, priority);
            }

            CrdtPayload::MemberUnmuted { peer_id } => {
                let priority = self.author_priority(&op.author);
                merge_into(&mut self.muted_members, peer_id, 0u64, at, priority);
            }

            CrdtPayload::LabelCreated { label_id, name, color, access } => {
                let stamps = self.stamps.labels.entry(label_id.clone()).or_default();
                if !newer(&stamps.exist, at) {
                    return;
                }
                raise(&mut stamps.exist, at);
                if !self.labels.contains_key(label_id) {
                    stamps.created = Some(at.clone());
                    self.labels.insert(label_id.clone(), LabelInfo {
                        label_id: label_id.clone(),
                        name: name.clone(),
                        color: color.clone(),
                        access: *access,
                    });
                    // An assignment held from before the create (one a delete's strip
                    // could not reach, or a checkpoint carried) is dead: a label made
                    // again takes only assignments dated after it (HOL-SEC-275).
                    let members: Vec<String> =
                        self.label_assignments.iter().filter(|(_, l)| l.contains(label_id)).map(|(m, _)| m.clone()).collect();
                    for member in members {
                        self.write_assignment(&member, label_id, at, false);
                    }
                }
            }

            CrdtPayload::LabelDeleted { label_id } => {
                if !self.labels.contains_key(label_id) && !self.folds_as_014() {
                    return;
                }
                let stamps = self.stamps.labels.entry(label_id.clone()).or_default();
                if !newer(&stamps.exist, at) {
                    return;
                }
                raise(&mut stamps.exist, at);
                self.labels.remove(label_id);
                let members: Vec<String> =
                    self.label_assignments.iter().filter(|(_, l)| l.contains(label_id)).map(|(m, _)| m.clone()).collect();
                for member in members {
                    self.write_assignment(&member, label_id, at, false);
                }
            }

            CrdtPayload::LabelUpdated { label_id, name, color, access } => {
                let Some(stamps) = self.stamps.labels.get_mut(label_id) else {
                    // A label from before 0.14 carries no stamps of its own.
                    if let Some(label) = self.labels.get_mut(label_id) {
                        update_label(label, name, color, *access);
                        self.stamps.labels.entry(label_id.clone()).or_default().fields = Some(at.clone());
                    }
                    return;
                };
                if stamps.created.as_ref().is_some_and(|c| c > at) || !newer(&stamps.fields, at) {
                    return;
                }
                if let Some(label) = self.labels.get_mut(label_id) {
                    update_label(label, name, color, *access);
                    raise(&mut stamps.fields, at);
                }
            }

            // A label deleted or made again at or after the write voided it.
            CrdtPayload::LabelAssigned { label_id, peer_id } | CrdtPayload::LabelUnassigned { label_id, peer_id } => {
                if self.stamps.labels.get(label_id).is_none_or(|l| newer(&l.exist, at)) {
                    self.write_assignment(peer_id, label_id, at, matches!(op.payload, CrdtPayload::LabelAssigned { .. }));
                }
            }

            // The fold refuses a fresh one past the cap at its point (HOL-SEC-263), in clock
            // order; states from before keep theirs and `emotes_list` still shows 50.
            CrdtPayload::EmojiAdded { name, hash, animated } => {
                if (self.folds_as_014() || self.emote_fits(name)) && newer(&self.stamps.emotes.get(name).cloned(), at) {
                    self.stamps.emotes.insert(name.clone(), at.clone());
                    self.emotes.insert(name.clone(), EmoteInfo { name: name.clone(), hash: hash.clone(), animated: *animated });
                }
            }

            CrdtPayload::EmojiRemoved { name } => {
                if (self.folds_as_014() || self.emotes.contains_key(name)) && newer(&self.stamps.emotes.get(name).cloned(), at) {
                    self.stamps.emotes.insert(name.clone(), at.clone());
                    self.emotes.remove(name);
                }
            }

            CrdtPayload::StickerAdded { hash, name, pack, animated, w, h } => {
                if (self.folds_as_014() || self.sticker_fits(hash)) && newer(&self.stamps.stickers.get(hash).cloned(), at) {
                    self.stamps.stickers.insert(hash.clone(), at.clone());
                    self.stickers.insert(hash.clone(), StickerInfo {
                        hash: hash.clone(),
                        name: name.clone(),
                        pack: pack.clone(),
                        animated: *animated,
                        w: *w,
                        h: *h,
                    });
                }
            }

            CrdtPayload::StickerRemoved { hash } => {
                if (self.folds_as_014() || self.stickers.contains_key(hash)) && newer(&self.stamps.stickers.get(hash).cloned(), at) {
                    self.stamps.stickers.insert(hash.clone(), at.clone());
                    self.stickers.remove(hash);
                }
            }
            CrdtPayload::JoinWithdrawn { joiner, withdrawal } => self.stamps.withdraw(joiner, withdrawal.at, at, &op.author),
            // Read by the verdict (`endorsements`) and the settle marks, never folded into state.
            CrdtPayload::DeviceRetired { .. } | CrdtPayload::SettleSign { .. } | CrdtPayload::FloorMark { .. } => {}
        }
    }

    /// Whether an op at `at` still writes a field of the existing channel `id`: the
    /// field's stamp is older, and the channel was not made again after `at`. Raises the
    /// stamp when it does.
    fn channel_field(&mut self, id: &str, at: &HlcTimestamp, field: fn(&mut ChannelStamps) -> &mut Option<HlcTimestamp>) -> bool {
        if !self.channels.contains_key(id) {
            return false;
        }
        let stamps = self.stamps.channels.entry(id.to_string()).or_default();
        if stamps.created.as_ref().is_some_and(|c| c > at) {
            return false;
        }
        let f = field(stamps);
        if !newer(f, at) {
            return false;
        }
        *f = Some(at.clone());
        true
    }

    fn channel_mut(&mut self, id: &str) -> &mut ChannelInfo {
        self.channels.get_mut(id).expect("channel_field checked it exists")
    }

    /// Whether a visibility write at `at` that restricts on its own closes the public
    /// channel `id` though a newer write of its field may win: no `public` write landed
    /// after it, or the newest one came while this write still held its field.
    pub(super) fn late_restriction_closes(&self, id: &str, restricts: bool, labels: bool, at: &HlcTimestamp) -> bool {
        let (Some(ch), Some(st)) = (self.channels.get(id), self.stamps.channels.get(id)) else { return false };
        if !restricts || !ch.is_public || st.created.as_ref().is_some_and(|c| c > at) {
            return false;
        }
        newer(&st.set, at) || newer(if labels { &st.set_labels } else { &st.set_vis }, at)
    }

    /// A restricted channel is never public (HOL-SEC-094), whatever order the writes came in.
    fn close_if_restricted(&mut self, id: &str, at: &HlcTimestamp) {
        let Some(ch) = self.channels.get_mut(id) else { return };
        let stamps = self.stamps.channels.entry(id.to_string()).or_default();
        if stamps.created.as_ref().is_some_and(|c| c > at) {
            return;
        }
        raise(&mut stamps.public, at);
        ch.is_public &= !ch.restricted();
    }

    /// Text channels a 0.14 replica may still serve to guests as public, sorted. 0.14 keeps
    /// the newest public write (LWW), so a channel is named while the newest opening we
    /// know of dates at or after the newest close ([`Self::public_writes`]). A close we
    /// fold stops it until a newer opening comes, at most one close per opening.
    pub fn channels_old_clients_serve(&self) -> Vec<String> {
        let mut out: Vec<String> = self
            .public_writes()
            .into_iter()
            .filter(|(_, (open, close))| open.as_ref().is_some_and(|o| close.as_ref().is_none_or(|c| o >= c)))
            .map(|(id, _)| id)
            .collect();
        out.sort();
        out
    }

    /// Per unrestricted text channel, the newest opening and the newest close we know of.
    /// Openings: one we refused but hold (parked by the update's rebuild, or held live), or
    /// the flag a pre-update state kept, dated by its `set` stamp. Closes: none while our
    /// fold keeps the flag; else one folded here, or the `set` stamp, which outlives the op
    /// once a checkpoint covers it (unless it is a held opening's own: a flag a checkpoint
    /// cleared, such as one a re-fold put back). Once a close exists, only an opening by
    /// someone who may manage channels counts: 0.14 refuses anyone else's, and they must not
    /// make every admin write closes.
    /// Openings past the drift bound wait: nobody folds them yet, our clock cannot pass them.
    fn public_writes(&self) -> HashMap<String, (Option<HlcTimestamp>, Option<HlcTimestamp>)> {
        let bound = super::hlc::wall_clock_ms().saturating_add(super::hlc::MAX_DRIFT_MS);
        let mut held_open: HashMap<&str, Vec<&CrdtOp>> = HashMap::new();
        for o in self.every_held() {
            if let CrdtPayload::ChannelPublicChanged { channel_id, is_public: true } = &o.payload
                && o.hlc.physical_ms <= bound
            {
                held_open.entry(channel_id.as_str()).or_default().push(o);
            }
        }
        let mut folded_close: HashMap<&str, &HlcTimestamp> = HashMap::new();
        for o in &self.op_log {
            if let CrdtPayload::ChannelPublicChanged { channel_id, is_public: false } = &o.payload {
                let e = folded_close.entry(channel_id.as_str()).or_insert(&o.hlc);
                if o.hlc > **e {
                    *e = &o.hlc;
                }
            }
        }
        let mut out = HashMap::new();
        for ch in self.channels.values().filter(|ch| ch.channel_type == ChannelType::Text && !ch.restricted()) {
            let id = ch.channel_id.as_str();
            let opens = held_open.get(id).map(Vec::as_slice).unwrap_or_default();
            let set = self.stamps.channels.get(id).and_then(|st| st.set.clone());
            let stamp_close = set.filter(|s| !opens.iter().any(|o| o.hlc == *s));
            let close = if ch.is_public { None } else { folded_close.get(id).map(|c| (*c).clone()).max(stamp_close) };
            let counts = |o: &&&CrdtOp| close.is_none() || self.has_permission(&o.author, Permission::MANAGE_CHANNELS);
            let flag_open = ch.is_public.then(|| self.stamps.channels.get(id).and_then(|st| st.set.clone()).unwrap_or_else(|| HlcTimestamp::zero("")));
            let open = opens.iter().filter(counts).map(|o| o.hlc.clone()).max().max(flag_open);
            out.insert(ch.channel_id.clone(), (open, close));
        }
        out
    }

    /// Move our clock past every public write a close must win against on a 0.14 replica:
    /// the newest opening that counts and the channel's `public` stamp. Bounded by the
    /// drift rule, so a far-future stamp never moves it.
    pub(crate) fn witness_public_writes(&mut self, channel_id: &str) {
        let open = self.public_writes().remove(channel_id).and_then(|(open, _)| open);
        let stamp = self.stamps.channels.get(channel_id).and_then(|st| st.public.clone());
        let bound = super::hlc::wall_clock_ms().saturating_add(super::hlc::MAX_DRIFT_MS);
        let newest = open.into_iter().chain(stamp).filter(|h| h.physical_ms <= bound).max();
        let (Some(newest), Some(hlc)) = (newest, self.hlc.as_mut()) else { return };
        hlc.witness(&newest);
    }

    /// A pin list is kept in pin-clock order, so a late pin lands where history put it,
    /// and names the author of the newest pin as its pinner (`pinner` None = an unpin).
    /// A write outside the channel as it stands (gone, or made again after it) is moot,
    /// and a new pin past the cap is refused, never an older one evicted (HOL-SEC-258).
    fn write_pin(&mut self, channel_id: &str, message_id: &str, at: &HlcTimestamp, pinner: Option<&str>) {
        let made = self.stamps.channels.get(channel_id).and_then(|c| c.created.as_ref());
        if !self.channels.contains_key(channel_id) || made.is_some_and(|c| c > at) {
            return;
        }
        if pinner.is_some() && !self.pin_fits(channel_id, message_id) {
            return;
        }
        let stamps = self.stamps.pins.entry(channel_id.to_string()).or_default();
        if !newer(&stamps.get(message_id).cloned(), at) {
            return;
        }
        stamps.insert(message_id.to_string(), at.clone());
        // The author was bound to the pin this write replaces (T5b F1).
        if let Some(authors) = self.pinned_post_author.get_mut(channel_id) {
            authors.remove(message_id);
            if authors.is_empty() {
                self.pinned_post_author.remove(channel_id);
            }
        }
        let pins = self.pinned_messages.entry(channel_id.to_string()).or_default();
        pins.retain(|id| id != message_id);
        let by = self.pinned_by.entry(channel_id.to_string()).or_default();
        by.remove(message_id);
        if let Some(pinner) = pinner {
            let pos = pins.partition_point(|id| stamps.get(id).is_none_or(|s| s < at));
            pins.insert(pos, message_id.to_string());
            by.insert(message_id.to_string(), pinner.to_string());
        }
        if pins.is_empty() {
            self.pinned_messages.remove(channel_id);
        }
        if by.is_empty() {
            self.pinned_by.remove(channel_id);
        }
    }

    /// The owner re-fold's revert of one pin to R's: R's stamp and pinner, at the stamp's
    /// place in pin-clock order. False, changing nothing, when R's pin no longer fits
    /// under the cap here.
    pub(super) fn put_pin_back(&mut self, channel_id: &str, message_id: &str, r: &ServerState) -> bool {
        let pinned = r.pinned_messages.get(channel_id).is_some_and(|v| v.iter().any(|m| m == message_id));
        if pinned && !self.pin_fits(channel_id, message_id) {
            return false;
        }
        let back = r.stamps.pins.get(channel_id).and_then(|x| x.get(message_id)).cloned();
        let stamps = self.stamps.pins.entry(channel_id.to_string()).or_default();
        match &back {
            Some(s) => {
                stamps.insert(message_id.to_string(), s.clone());
            }
            None => {
                stamps.remove(message_id);
            }
        }
        let pins = self.pinned_messages.entry(channel_id.to_string()).or_default();
        pins.retain(|m| m != message_id);
        let by = self.pinned_by.entry(channel_id.to_string()).or_default();
        by.remove(message_id);
        let authors = self.pinned_post_author.entry(channel_id.to_string()).or_default();
        authors.remove(message_id);
        if pinned {
            let pos = back.as_ref().map_or(pins.len(), |at| pins.partition_point(|id| stamps.get(id).is_none_or(|s| s < at)));
            pins.insert(pos, message_id.to_string());
            if let Some(p) = r.pinned_by.get(channel_id).and_then(|x| x.get(message_id)) {
                by.insert(message_id.to_string(), p.clone());
            }
            if let Some(a) = r.pinned_post_author.get(channel_id).and_then(|x| x.get(message_id)) {
                authors.insert(message_id.to_string(), a.clone());
            }
        }
        if authors.is_empty() {
            self.pinned_post_author.remove(channel_id);
        }
        if pins.is_empty() {
            self.pinned_messages.remove(channel_id);
        }
        if by.is_empty() {
            self.pinned_by.remove(channel_id);
        }
        if stamps.is_empty() {
            self.stamps.pins.remove(channel_id);
        }
        true
    }

    /// A cadence checkpoint's count compaction (HOL-SEC-260): each cosmetic scope keeps
    /// the stamps of its newest removed elements and its floor rises to the newest one
    /// dropped. Live elements keep every stamp (pin and emote order read them).
    pub(super) fn compact_removed(&mut self) {
        use super::limits::{EMOTE_TOMBSTONES_KEPT, PIN_TOMBSTONES_KEPT, STICKER_TOMBSTONES_KEPT};
        for (c, stamps) in self.stamps.pins.iter_mut() {
            let live = self.pinned_messages.get(c);
            let Some(f) = drop_oldest_removed(stamps, |m| live.is_none_or(|l| !l.contains(m)), PIN_TOMBSTONES_KEPT) else {
                continue;
            };
            raise_floor(self.stamps.pin_floor.entry(c.clone()).or_insert_with(|| f.clone()), &f);
            if let Some(authors) = self.pinned_post_author.get_mut(c) {
                authors.retain(|m, _| stamps.contains_key(m));
            }
        }
        self.stamps.pins.retain(|_, m| !m.is_empty());
        self.pinned_post_author.retain(|_, m| !m.is_empty());
        let emotes = &self.emotes;
        if let Some(f) = drop_oldest_removed(&mut self.stamps.emotes, |n| !emotes.contains_key(n), EMOTE_TOMBSTONES_KEPT) {
            super::dominance::raise(&mut self.stamps.emote_floor, &f);
        }
        let stickers = &self.stickers;
        if let Some(f) = drop_oldest_removed(&mut self.stamps.stickers, |h| !stickers.contains_key(h), STICKER_TOMBSTONES_KEPT) {
            super::dominance::raise(&mut self.stamps.sticker_floor, &f);
        }
    }

    /// Whether pinning `message_id` keeps the channel within [`MAX_PINS_PER_CHANNEL`].
    /// A grant write outside its channel as it stands (gone, or made again after it)
    /// changes nothing, as a pin's (HOL-SEC-260).
    fn grant_moot(&self, channel_id: &str, at: &HlcTimestamp) -> bool {
        if self.folds_as_014() {
            return false;
        }
        let made = self.stamps.channels.get(channel_id).and_then(|c| c.created.as_ref());
        !self.channels.contains_key(channel_id) || made.is_some_and(|c| c > at)
    }

    /// A re-pin always fits; a new pin also needs room server-wide (HOL-SEC-260).
    fn pin_fits(&self, channel_id: &str, message_id: &str) -> bool {
        let list = self.pinned_messages.get(channel_id);
        if list.is_some_and(|p| p.iter().any(|m| m == message_id)) {
            return true;
        }
        list.is_none_or(|p| p.len() < MAX_PINS_PER_CHANNEL)
            && (self.folds_as_014() || self.pinned_messages.values().map(Vec::len).sum::<usize>() < super::limits::MAX_PINS_PER_SERVER)
    }

    /// A grant names a live channel and the raw id of a recorded identity, never one the
    /// local resolver maps; a set one a current member; a fresh register needs room
    /// under [`super::limits::MAX_GRANTS`] (HOL-SEC-260).
    fn grant_fits(&self, channel_id: &str, peer_id: &str, set: bool) -> bool {
        let regs = || self.channel_grants.values().map(HashMap::len).sum::<usize>();
        self.channels.contains_key(channel_id)
            && super::peer_id_shape(peer_id)
            && self.member_record.contains_key(peer_id)
            && (!set || self.members.contains_key(peer_id))
            && (self.channel_grants.get(channel_id).is_some_and(|m| m.contains_key(peer_id)) || regs() < super::limits::MAX_GRANTS)
    }

    /// Assignments are kept in assignment-clock order, like pins.
    fn write_assignment(&mut self, member: &str, label_id: &str, at: &HlcTimestamp, assigned: bool) {
        let stamps = self.stamps.assigned.entry(member.to_string()).or_default();
        if !newer(&stamps.get(label_id).cloned(), at) {
            return;
        }
        stamps.insert(label_id.to_string(), at.clone());
        let list = self.label_assignments.entry(member.to_string()).or_default();
        list.retain(|id| id != label_id);
        if assigned {
            let pos = list.partition_point(|id| stamps.get(id).is_none_or(|s| s < at));
            list.insert(pos, label_id.to_string());
        }
        if list.is_empty() {
            self.label_assignments.remove(member);
        }
    }

    /// Replace everything materialized with a checkpoint's state. The anchor owner is
    /// the checkpoint's author; the log, clock, signer and held ops are ours.
    pub(super) fn rebase_on(&mut self, base: ServerState, owner: &str, covers: &HlcTimestamp) {
        let ServerState {
            server_id: _, name, channels, members, roles, nicknames,
            twitch_usernames, pinned_messages, pinned_by, pinned_post_author, channel_layout, storage_pledges,
            settings, role_permissions, banned_members, muted_members,
            channel_grants, labels, label_assignments, emotes, stickers, deleted,
            member_record, join_secret, join_secrets_retired, join_lock, member_events, stamps,
            owner_pin: _, checkpoint_hlc: _, op_log: _, hlc: _, op_log_dedup: _,
            held: _, id_memo: _, stored: _, base: _, parent: _, signer: _,
            cp_generation: _, cp_parent: _, cp_stamped, cp_floor, cp_elem_floor, cp_lineage: _, cp_cut: _, cp_settled: _, cp_retired: _, cp_endorsed: _, cp_posts_until: _, cp_decided: _, cp_refolded: _, cp_settles: _, cp_roster: _, retained_print: _, owner_mark: _, quota: _, ahead: _, cp_retry_at_ms: _, authority: _, cut: _, endorsed: _, view_source: _, retire_rebuilds: _, first_folds: _, cp_rosters: _, settle_base: _, rival_settles: _, line_settles: _, own_since: _, recovery: _, floor_base: _, refold_answers: _, post_rosters_wanted: _,
        } = base;
        self.name = name;
        self.channels = channels;
        self.members = members;
        self.roles = roles;
        self.nicknames = nicknames;
        self.twitch_usernames = twitch_usernames;
        self.pinned_messages = pinned_messages;
        self.pinned_by = pinned_by;
        self.pinned_post_author = pinned_post_author;
        self.channel_layout = channel_layout;
        self.storage_pledges = storage_pledges;
        self.settings = settings;
        self.role_permissions = role_permissions;
        self.banned_members = banned_members;
        self.muted_members = muted_members;
        self.channel_grants = channel_grants;
        self.labels = labels;
        self.label_assignments = label_assignments;
        self.emotes = emotes;
        self.stickers = stickers;
        self.deleted = deleted;
        self.member_record = member_record;
        self.join_secret = join_secret;
        self.join_secrets_retired = cap_retired(join_secrets_retired);
        self.join_lock = join_lock;
        self.member_events = member_events;
        self.stamps = stamps;
        self.retain_well_formed_channels();
        // An unstamped base decided everything up to its `covers`.
        self.cp_floor = if cp_stamped { cp_floor } else { cp_floor.into_iter().chain([covers.clone()]).max() };
        self.cp_elem_floor = cp_elem_floor;
        self.owner_pin = Some(owner.to_string());
        self.checkpoint_hlc = Some(covers.clone());
        // The owner is trusted with the values, never with timestamps that would
        // outrank every later honest write.
        self.clamp_future_hlcs(covers.physical_ms);
        self.join_lock.rebound(owner);
    }

    /// Drop channels a whole state handed us under an id no `ChannelAdded` may carry:
    /// ring topics are built from the inner id, so it must also match its key. Its pins
    /// keep only what a fold keeps: a held channel, signable ids, each once, the first
    /// [`MAX_PINS_PER_CHANNEL`], a pinner only for a pin kept (HOL-SEC-258).
    pub(super) fn retain_well_formed_channels(&mut self) {
        self.channels.retain(|id, ch| super::valid_channel_id(id) && ch.channel_id == *id);
        self.retain_foldable_pins();
        self.retain_bounded();
    }

    /// What no allowed op can write, out of a state no fold made (HOL-SEC-260..262): stamp
    /// keys no op can name decide nothing, and an over-long name or setting reads as
    /// garbage anyway. A newer build's small unknown setting stays in a base it wrote.
    pub(super) fn retain_bounded(&mut self) {
        use super::limits::{self, setting_bound, MAX_UNKNOWN_SETTING_BYTES};
        self.stamps.channels.retain(|id, _| super::valid_channel_id(id));
        self.stamps.labels.retain(|id, _| limits::valid_label_id(id));
        self.stamps.emotes.retain(|name, _| super::valid_emote_name(name));
        self.stamps.stickers.retain(|hash, _| super::valid_emote_hash(hash));
        self.nicknames.retain(|_, r| name_fits(&CrdtPayload::NicknameChanged { peer_id: String::new(), nickname: r.read().clone() }));
        self.twitch_usernames
            .retain(|_, r| name_fits(&CrdtPayload::TwitchUsernameChanged { peer_id: String::new(), twitch_username: r.read().clone() }));
        self.settings.retain(|key, r| {
            let value = r.read();
            setting_bound(key).is_none_or(|max| value.len() <= max) && limits::setting_shape_fits(key, value)
        });
        self.settings.retain(|key, r| key != limits::AFK_VOICE_KEY || limits::afk_voice_parse(r.read()).is_some());
        // A mark stands only on a channel the state holds, made no later than the mark.
        let (channels, stamps) = (&self.channels, &self.stamps.channels);
        self.settings.retain(|key, r| {
            limits::nsfw_key_channel(key).is_none_or(|c| {
                channels.contains_key(c)
                    && matches!(r.read().as_str(), "true" | "false")
                    && stamps.get(c).and_then(|s| s.created.as_ref()).is_none_or(|made| made <= r.hlc())
            })
        });
        // Unknown keys share one budget, kept in key order so every replica keeps the same.
        let mut unknown: Vec<(String, usize)> =
            self.settings.iter().filter(|(k, _)| setting_bound(k).is_none() && !limits::own_payload_key(k)).map(|(k, r)| (k.clone(), k.len() + r.read().len())).collect();
        unknown.sort();
        let mut left = MAX_UNKNOWN_SETTING_BYTES;
        for (key, bytes) in unknown {
            match left.checked_sub(bytes) {
                Some(rest) => left = rest,
                None => {
                    self.settings.remove(&key);
                    left = 0;
                }
            }
        }
    }

    /// The pins of a state no fold made (a saved legacy state) or that a fold must not
    /// trust as is, cut to what a fold keeps (HOL-SEC-258).
    pub(super) fn retain_foldable_pins(&mut self) {
        let channels = &self.channels;
        self.pinned_messages.retain(|c, _| channels.contains_key(c));
        self.stamps.pins.retain(|c, _| channels.contains_key(c));
        self.stamps.pin_floor.retain(|c, _| channels.contains_key(c));
        for pins in self.pinned_messages.values_mut() {
            let mut seen = std::collections::HashSet::new();
            pins.retain(|m| crate::node::crypto_handler::is_signed_id_shape(m) && seen.insert(m.clone()));
            pins.truncate(MAX_PINS_PER_CHANNEL);
        }
        self.pinned_messages.retain(|_, p| !p.is_empty());
        let pinned = &self.pinned_messages;
        self.pinned_by.retain(|c, by| {
            by.retain(|m, _| pinned.get(c).is_some_and(|p| p.contains(m)));
            !by.is_empty()
        });
        self.pinned_post_author.retain(|c, authors| {
            authors.retain(|m, a| pinned.get(c).is_some_and(|p| p.contains(m)) && super::peer_id_shape(&a.author));
            !authors.is_empty()
        });
    }

    /// Everything materialized back to the ownerless skeleton, keeping the anchor
    /// owner, the log, the clock and the signer: where a rebuild starts.
    pub(super) fn reset_materialized(&mut self) {
        let fresh = Self::skeleton(self.server_id.clone());
        let ServerState {
            server_id: _, name, channels, members, roles, nicknames,
            twitch_usernames, pinned_messages, pinned_by, pinned_post_author, channel_layout, storage_pledges,
            settings, role_permissions, banned_members, muted_members,
            channel_grants, labels, label_assignments, emotes, stickers, deleted,
            member_record, join_secret, join_secrets_retired, join_lock, checkpoint_hlc, member_events, stamps,
            owner_pin: _, op_log: _, hlc: _, op_log_dedup: _, held: _, id_memo: _,
            stored: _, base: _, parent: _, signer: _,
            cp_generation: _, cp_parent: _, cp_stamped: _, cp_floor, cp_elem_floor, cp_lineage: _, cp_cut: _, cp_settled: _, cp_retired: _, cp_endorsed: _, cp_posts_until: _, cp_decided: _, cp_refolded: _, cp_settles: _, cp_roster: _, retained_print: _, owner_mark: _, quota: _, ahead: _, cp_retry_at_ms: _, authority: _, cut: _, endorsed: _, view_source: _, retire_rebuilds: _, first_folds: _, cp_rosters: _, settle_base: _, rival_settles: _, line_settles: _, own_since: _, recovery: _, floor_base: _, refold_answers: _, post_rosters_wanted: _,
        } = fresh;
        self.name = name;
        self.channels = channels;
        self.members = members;
        self.roles = roles;
        self.nicknames = nicknames;
        self.twitch_usernames = twitch_usernames;
        self.pinned_messages = pinned_messages;
        self.pinned_by = pinned_by;
        self.pinned_post_author = pinned_post_author;
        self.channel_layout = channel_layout;
        self.storage_pledges = storage_pledges;
        self.settings = settings;
        self.role_permissions = role_permissions;
        self.banned_members = banned_members;
        self.muted_members = muted_members;
        self.channel_grants = channel_grants;
        self.labels = labels;
        self.label_assignments = label_assignments;
        self.emotes = emotes;
        self.stickers = stickers;
        self.deleted = deleted;
        self.member_record = member_record;
        self.join_secret = join_secret;
        self.join_secrets_retired = join_secrets_retired;
        self.join_lock = join_lock;
        self.member_events = member_events;
        self.stamps = stamps;
        self.cp_floor = cp_floor;
        self.cp_elem_floor = cp_elem_floor;
        self.checkpoint_hlc = checkpoint_hlc;
    }

    /// List all channels, sorted by name.
    pub fn channels_list(&self) -> Vec<&ChannelInfo> {
        let mut list: Vec<_> = self.channels.values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// List all members, sorted by display name.
    pub fn members_list(&self) -> Vec<&MemberInfo> {
        let mut list: Vec<_> = self.members.values().collect();
        list.sort_by(|a, b| a.display_name.cmp(&b.display_name));
        list
    }

    /// Get a member's role.
    pub fn get_role(&self, peer_id: &str) -> MemberRole {
        // Multi-device: collapse a device id to its master before the keyed lookup
        // (roles are master-keyed). Identity-passthrough for unknowns / single-device.
        let key = super::resolve_identity(peer_id);
        self.roles
            .get(&key)
            .map(|reg| reg.read().clone())
            .unwrap_or(MemberRole::Member)
    }

    /// Get the server name.
    pub fn name(&self) -> &str {
        self.name.read()
    }

    /// Get a member's server nickname (empty string = no nickname set).
    pub fn get_nickname(&self, peer_id: &str) -> String {
        self.nicknames
            .get(peer_id)
            .map(|reg| reg.read().clone())
            .unwrap_or_default()
    }

    pub fn get_twitch_username(&self, peer_id: &str) -> String {
        self.twitch_usernames
            .get(peer_id)
            .map(|reg| reg.read().clone())
            .unwrap_or_default()
    }

    /// The master whose pin of `mid` in `channel_id` stands: the author of the newest pin
    /// op in HLC order. None when it is not pinned, or the pin came from a state that
    /// recorded no pinner (a pin whose op a checkpoint pruned before 0.15, or a legacy
    /// join snapshot). A pinner counts only beside a pin the list holds.
    pub fn pin_author(&self, channel_id: &str, mid: &str) -> Option<String> {
        if !self.pinned_messages.get(channel_id).is_some_and(|p| p.iter().any(|m| m == mid)) {
            return None;
        }
        self.pinned_by.get(channel_id)?.get(mid).cloned()
    }

    /// The master the pinned post `mid` is signed by, as its pinner bound it to the pin
    /// that stands (T5b F1). None for a pin with no companion (a 0.14 pinner's, or one
    /// whose companion has not arrived), and for anything not pinned.
    pub fn pin_post_author(&self, channel_id: &str, mid: &str) -> Option<&str> {
        if !self.pinned_messages.get(channel_id).is_some_and(|p| p.iter().any(|m| m == mid)) {
            return None;
        }
        self.pinned_post_author.get(channel_id)?.get(mid).map(|a| a.author.as_str())
    }

    /// The newest write of a pin's element: its pin or unpin, or the companion bound to it.
    pub(super) fn pin_element_stamp(&self, channel_id: &str, mid: &str) -> Option<HlcTimestamp> {
        let pin = self.stamps.pins.get(channel_id).and_then(|x| x.get(mid));
        let author = self.pinned_post_author.get(channel_id).and_then(|x| x.get(mid)).map(|a| &a.at);
        pin.into_iter().chain(author).max().cloned()
    }

    /// Whether `pinner`'s companion naming `pin` may bind `author` to the pin of `mid`:
    /// that exact pin stands and is `pinner`'s, nothing is bound to it yet (one companion
    /// per pin, never replaced), and every field has the shape its signer checks.
    fn post_author_fits(&self, pinner: &str, channel_id: &str, mid: &str, pin: &HlcTimestamp, author: &str) -> bool {
        self.pin_target_ok(channel_id, mid)
            && super::peer_id_shape(author)
            && self.pinned_messages.get(channel_id).is_some_and(|p| p.iter().any(|m| m == mid))
            && self.stamps.pins.get(channel_id).and_then(|x| x.get(mid)) == Some(pin)
            && self.pinned_by.get(channel_id).and_then(|x| x.get(mid)).is_some_and(|p| p == pinner)
            && self.pinned_post_author.get(channel_id).is_none_or(|x| !x.contains_key(mid))
    }

    /// Whether `op` is refused for what it says rather than who signed it: its author is a
    /// member at its point and nothing there voids it.
    pub(super) fn refused_for_its_payload(&self, op: &CrdtOp) -> bool {
        self.author_role(&op.author).is_some() && self.member_at_its_clock(op) && !self.void_at_its_point(op)
    }

    /// Get pinned message IDs for a channel.
    pub fn get_pinned_messages(&self, channel_id: &str) -> Vec<String> {
        self.pinned_messages
            .get(channel_id)
            .cloned()
            .unwrap_or_default()
    }

    /// Get a member's storage pledge in bytes, [`MAX_STORAGE_PLEDGE`] at most. Returns 0
    /// if not set.
    pub fn get_storage_pledge(&self, peer_id: &str) -> u64 {
        self.storage_pledges.get(peer_id).map_or(0, pledge_read)
    }

    /// Every pledge as [`Self::get_storage_pledge`] reads it. An uploader and a reader
    /// must place shards by the same numbers, so neither reads the registers itself.
    pub fn pledges_by_member(&self) -> HashMap<String, u64> {
        self.storage_pledges.iter().map(|(peer, reg)| (peer.clone(), pledge_read(reg))).collect()
    }

    /// Get the total storage pledged by all members (bytes).
    pub fn total_pledged_bytes(&self) -> u64 {
        self.storage_pledges.values().map(pledge_read).fold(0, u64::saturating_add)
    }

    /// Get the minimum pledge setting (MB). Returns 512 if not configured.
    pub fn min_pledge_mb(&self) -> u64 {
        self.settings
            .get("min_pledge_mb")
            .and_then(|reg| reg.read().parse::<u64>().ok())
            .unwrap_or(512)
    }

    /// Relay offline catch-up retention in seconds, DEFAULT ON at 3 days when the setting
    /// is absent (users will not find the toggle and would assume offline delivery is
    /// broken); an explicit "0" means the owner turned it OFF. When >0, member clients
    /// register the server's text channels with the relay's ring buffer, which stays an
    /// availability helper (same signed bytes, receiver verifies and dedups), never a
    /// source of truth.
    pub fn relay_catchup_secs(&self) -> i64 {
        self.settings
            .get("relay_catchup_secs")
            .and_then(|reg| reg.read().parse::<i64>().ok())
            .unwrap_or(3 * 86400)
            .max(0)
    }

    /// Whether the server is private (invite-only). Defaults to public.
    /// Stored in `settings["is_private"]` as "true"/"false".
    pub fn is_private(&self) -> bool {
        self.settings
            .get("is_private")
            .map(|reg| reg.read() == "true")
            .unwrap_or(false)
    }

    /// Whether the server is flagged NSFW (adult/sensitive content). Defaults to
    /// false. Stored in `settings["is_nsfw"]` as "true"/"false". Used to gate
    /// joining with a "proceed at your own risk" consent prompt.
    pub fn is_nsfw(&self) -> bool {
        self.settings
            .get("is_nsfw")
            .map(|reg| reg.read() == "true")
            .unwrap_or(false)
    }

    /// Whether `channel_id` is marked NSFW (#137): hidden on every device until its person
    /// asks to see such channels (`node::age_gate::channel_hidden`). It changes nobody's
    /// access: what we serve and who holds keys never ask it.
    pub fn is_channel_nsfw(&self, channel_id: &str) -> bool {
        self.settings.get(&super::limits::nsfw_key(channel_id)).is_some_and(|reg| reg.read() == "true")
    }

    /// The AFK register as last written, its room deleted since or not.
    pub(crate) fn afk_voice_set(&self) -> Option<(String, u32)> {
        let value = self.settings.get(super::limits::AFK_VOICE_KEY)?.read();
        super::limits::afk_voice_parse(value)?.map(|(c, m)| (c.to_string(), m))
    }

    /// The server's AFK voice room and the minutes away before a member's own app goes
    /// there (#109). A room that is gone is none: the register keeps its name and stamp,
    /// so every replica decides a late write alike and a room brought back is AFK again.
    pub fn afk_voice(&self) -> Option<(String, u32)> {
        let at = self.settings.get(super::limits::AFK_VOICE_KEY)?.hlc();
        self.afk_voice_set().filter(|(c, _)| {
            self.channels.get(c).is_some_and(|ch| ch.channel_type == ChannelType::Voice)
                && self.stamps.channels.get(c).and_then(|s| s.created.as_ref()).is_none_or(|made| made <= at)
        })
    }

    /// Whether any channel is marked NSFW.
    pub fn has_nsfw_channel(&self) -> bool {
        self.channels.keys().any(|c| self.is_channel_nsfw(c))
    }

    /// Owner-configured max member count. `None` = unlimited (default).
    /// Stored in `settings["max_members"]`; 0 or unparseable = unlimited.
    pub fn max_members(&self) -> Option<u32> {
        self.settings
            .get("max_members")
            .and_then(|reg| reg.read().parse::<u32>().ok())
            .filter(|&n| n > 0)
    }

    /// Look up an author's priority from their role, resolving a DEVICE-id author to its
    /// master first so LWW priority works for replayed legacy ops. Unknown authors stay
    /// at 0, deliberately BELOW plain members, so do not route this via `get_role`, which
    /// defaults unknowns to `Member`. Ban and mute registers keep it: lifting one needs
    /// at least the rank that set it.
    /// The join secret the Owner set, if any.
    pub fn join_secret(&self) -> Option<zeroize::Zeroizing<[u8; 32]>> {
        join_secret_shape(&self.join_secret.as_ref()?.read().0)
    }

    /// The join secrets invite resets replaced, newest first.
    pub fn retired_join_secrets(&self) -> Vec<zeroize::Zeroizing<[u8; 32]>> {
        self.join_secrets_retired.iter().filter_map(|(_, s)| join_secret_shape(&s.0)).collect()
    }

    /// Keep `old` among the retired secrets: the newest few by the clock that set them,
    /// so the order ops arrive in decides nothing.
    fn retire_join_secret(&mut self, old: (HlcTimestamp, super::operations::JoinSecret)) {
        if self.join_secrets_retired.iter().any(|(h, s)| *s == old.1 && *h >= old.0) {
            return;
        }
        self.join_secrets_retired.retain(|(_, s)| *s != old.1);
        let at = self.join_secrets_retired.partition_point(|(h, _)| *h > old.0);
        self.join_secrets_retired.insert(at, old);
        self.join_secrets_retired.truncate(JOIN_SECRETS_RETIRED);
    }

    /// The relay the owner says this server lives on, in `home_relay::canonical` form;
    /// none for a server whose owner has not said (before 0.14.2). Only a value the
    /// anchor owner's own op wrote counts: a 0.14.1 owner folds an admin's like any
    /// setting and its checkpoint carries it, and a legacy join snapshot is unsigned.
    pub fn home_relay(&self) -> Option<String> {
        let reg = self.settings.get(HOME_RELAY_KEY)?;
        if Some(&reg.hlc().actor) != self.anchor_owner().as_ref() {
            return None;
        }
        let value = reg.read().clone();
        crate::node::home_relay::canonical(&value).filter(|c| *c == value)
    }

    /// The public half of the join secret, as invite links carry it.
    pub fn join_public_text(&self) -> Option<String> {
        let secret = self.join_secret()?;
        Some(crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&secret)))
    }

    /// The founding nonce of a self-certifying id: its founding op is never pruned.
    pub fn founding_nonce(&self) -> Option<String> {
        self.op_log.iter().find_map(|op| match &op.payload {
            CrdtPayload::ServerCreated { nonce, .. } if !nonce.is_empty() => Some(nonce.clone()),
            _ => None,
        })
    }

    /// Whether `master` is the owner, an admin or a mod: who holds the change key.
    pub fn holds_moderation(&self, master: &str) -> bool {
        self.members.contains_key(master)
            && self.roles.get(master).is_some_and(|r| r.read().priority() >= MemberRole::Moderator.priority())
    }

    /// Every owner, admin and mod, by master.
    pub fn moderation_masters(&self) -> Vec<String> {
        let mut masters: Vec<String> = self.members.keys().filter(|m| self.holds_moderation(m)).cloned().collect();
        masters.sort();
        masters
    }

    /// A join lock op: from an owner, admin or mod; an owner-signed link only from
    /// the owner; any other link a successor of one we hold; a door only its own
    /// secret; grants only to owners, admins and mods.
    fn join_lock_allowed(
        &self,
        op: &CrdtOp,
        role: &MemberRole,
        link: &crate::node::join_lock::LockLink,
        door: Option<&super::operations::JoinSecret>,
        grants: &std::collections::BTreeMap<String, String>,
    ) -> bool {
        let Some(owner) = self.anchor_owner() else { return false };
        role.priority() >= MemberRole::Moderator.priority()
            && (!link.is_base() || (*role == MemberRole::Owner && op.author == owner))
            // Who made the link is the device clause's (`device_counts_here`): a roster
            // still on its way then parks the op rather than dropping it.
            && self.join_lock.link_allowed(&self.server_id, link, &owner, &|_: &str, _: &str| true)
            && door.is_none_or(|d| super::lock_state::door_matches(d, link))
            && grants.len() <= 64
            && grants.iter().all(|(key, grant)| {
                // A 0.13 grant sealed to a master stands only before the cut (section 16, R1).
                crate::node::join_lock::grant_shape(grant)
                    && super::lock_state::grant_key_shape(key)
                    && (!self.cut || crate::node::join_lock::grant_device(key).is_some())
                    && self.holds_moderation(crate::node::join_lock::grant_holder(key))
            })
            && per_holder_at_most(grants, crate::node::join_lock::GRANT_DEVICES)
    }

    /// Section 8.2: a member names one device of its own statements and at most
    /// `MAX_RETIRED_REFS` well-formed refs in strict order, none dated after the retire;
    /// only a member's lost-or-stolen retire names a restore point.
    fn retire_allowed(
        &self,
        op: &CrdtOp,
        device: &str,
        refs: &[super::operations::OpRef],
        posts_until_ms: Option<i64>,
        restore: Option<&str>,
    ) -> bool {
        let hex64 = |h: &str| h.len() == 64 && h.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
        !device.is_empty()
            && device.len() <= 128
            && self.states_device(&op.author, device)
            && refs.len() <= super::operations::MAX_RETIRED_REFS
            && refs.windows(2).all(|w| w[0] < w[1])
            && refs.iter().all(|r| hex64(&r.h))
            // A retire names ops it saw, so none dated after its own clock (F4: a far
            // future ref names nothing and would never leave a checkpoint's set).
            && refs.iter().all(|r| r.ms <= op.hlc.physical_ms)
            && posts_until_ms.is_none_or(|ms| ms >= 0)
            && restore.is_none_or(|h| hex64(h) && self.anchor_owner().is_some_and(|o| o != op.author))
    }

    /// A `SettleSign`'s own shape (section 7): a well-formed stamp of this server with
    /// exactly one signature, by the device the op's proof names, that verifies.
    pub(crate) fn settle_sign_shape(&self, op: &CrdtOp, stamp: &super::operations::SettleStamp) -> bool {
        let [sig] = stamp.sigs.as_slice() else { return false };
        stamp.server == self.server_id
            && stamp.well_formed()
            && op.proven_device() == Some(sig.device.as_str())
            && stamp.sig_verifies(sig)
    }

    fn author_priority(&self, author: &str) -> u8 {
        let key = super::resolve_identity(author);
        self.roles
            .get(&key)
            .map(|reg| reg.read().priority())
            .unwrap_or(0)
    }

    /// Effective permissions bitmask for a peer: Owner gets all, otherwise custom
    /// `role_permissions` first and the role defaults after.
    pub fn get_permissions(&self, peer_id: &str) -> u32 {
        self.permissions_of(&self.get_role(peer_id))
    }

    fn permissions_of(&self, role: &MemberRole) -> u32 {
        if *role == MemberRole::Owner {
            return Permission::ALL;
        }
        self.role_permissions
            .get(role.as_str())
            .map(|reg| *reg.read())
            .unwrap_or_else(|| role.default_permissions())
    }

    /// Get the permissions bitmask for a role (custom or default).
    pub fn get_role_permissions(&self, role: &str) -> u32 {
        if role == "owner" {
            return Permission::ALL;
        }
        if let Some(reg) = self.role_permissions.get(role) {
            return *reg.read();
        }
        MemberRole::from_str(role).default_permissions()
    }

    /// Check if a peer has a specific permission.
    pub fn has_permission(&self, peer_id: &str, permission: u32) -> bool {
        self.get_permissions(peer_id) & permission != 0
    }

    /// The role an op's author acts with, read by its OWN id and never through the
    /// resolver: every client signs ops with its master key, so a device key has no
    /// role (E9). `None` for anyone who is not a current member (E6).
    fn author_role(&self, author: &str) -> Option<MemberRole> {
        self.members.contains_key(author).then(|| {
            self.roles
                .get(author)
                .map(|reg| reg.read().clone())
                .unwrap_or(MemberRole::Member)
        })
    }

    /// Check if `actor` can change `target`'s role to `new_role`: never to or from
    /// Owner, only for a current member, and below the actor's own rank on both ends
    /// unless the actor is the Owner.
    pub fn can_change_role(&self, actor: &str, target: &str, new_role: &MemberRole) -> bool {
        let role = self.get_role(actor);
        self.role_change_allowed(&role, self.permissions_of(&role), target, new_role)
    }

    fn role_change_allowed(&self, actor: &MemberRole, perms: u32, target: &str, new_role: &MemberRole) -> bool {
        let target_role = self.get_role(target);
        // The owner is fixed for the life of the server (E12).
        if *new_role == MemberRole::Owner || target_role == MemberRole::Owner || !self.is_member(target) {
            return false;
        }
        *actor == MemberRole::Owner
            || (perms & Permission::MANAGE_ROLES != 0
                && actor.outranks(&target_role)
                && actor.outranks(new_role))
    }

    /// Check if `actor` can kick `target`: never the Owner, and otherwise KICK_MEMBERS
    /// plus outranking the target.
    pub fn can_kick(&self, actor: &str, target: &str) -> bool {
        let role = self.get_role(actor);
        self.kick_allowed(&role, self.permissions_of(&role), target)
    }

    fn kick_allowed(&self, actor: &MemberRole, perms: u32, target: &str) -> bool {
        let target_role = self.get_role(target);
        target_role != MemberRole::Owner
            && (*actor == MemberRole::Owner
                || (perms & Permission::KICK_MEMBERS != 0 && actor.outranks(&target_role)))
    }

    /// Whether `author`, a current member, may kick `target` in this state.
    pub(super) fn can_kick_now(&self, author: &str, target: &str) -> bool {
        self.author_role(author).is_some_and(|role| self.kick_allowed(&role, self.permissions_of(&role), target))
    }

    /// Check if a peer is currently banned.
    pub fn is_banned(&self, peer_id: &str) -> bool {
        // Multi-device: bans are master-keyed; collapse a device id first.
        let key = super::resolve_identity(peer_id);
        self.banned_members
            .get(&key)
            .map(|reg| *reg.read())
            .unwrap_or(false)
    }

    /// Whether this server has been tombstoned (a `ServerDeleted` op applied). The
    /// UI must hide tombstoned servers; the node still retains the shell to serve
    /// the deletion op to reconnecting peers.
    pub fn is_deleted(&self) -> bool {
        self.deleted
    }

    /// Multi-device-safe membership check: is `peer_id` (device OR master) a member?
    /// Collapses to master before the keyed lookup. Use this instead of
    /// `members.contains_key(...)` anywhere the arg may be a device id.
    pub fn is_member(&self, peer_id: &str) -> bool {
        let key = super::resolve_identity(peer_id);
        self.members.contains_key(&key)
    }

    /// Check if `actor` can ban `target`. Same hierarchy as kick.
    pub fn can_ban(&self, actor: &str, target: &str) -> bool {
        self.can_kick(actor, target)
    }

    /// May `author` set `key` to `value`? The ONE rule for authoring and ingest alike.
    ///
    /// Retention decides what every member's sweep deletes, so only the Owner writes it,
    /// and a policy only with a value the app offers (decision 2c). Every other key is
    /// MANAGE_SERVER, override-aware.
    pub fn setting_change_allowed(&self, author: &str, key: &str, value: &str) -> bool {
        let role = self.get_role(author);
        self.setting_allowed_for(&role, self.permissions_of(&role), key, value)
    }

    fn setting_allowed_for(&self, role: &MemberRole, perms: u32, key: &str, value: &str) -> bool {
        // Only a key this build knows, within its bound (HOL-SEC-262).
        if !self.folds_as_014()
            && (super::limits::setting_bound(key).is_none_or(|max| value.len() > max) || !super::limits::setting_shape_fits(key, value))
        {
            return false;
        }
        match key {
            "retention_files" | "retention_messages" => {
                *role == MemberRole::Owner
                    && crate::vault::adaptive::RETENTION_CHOICES.contains(&value)
            }
            "retention_files_since" | "retention_messages_since" => {
                *role == MemberRole::Owner && value.parse::<u64>().is_ok()
            }
            // The same permission as a voice channel's own override.
            VOICE_TEXT_CHAT_KEY => {
                perms & Permission::MANAGE_CHANNELS != 0 && matches!(value, "true" | "false")
            }
            HOME_RELAY_KEY => {
                *role == MemberRole::Owner && crate::node::home_relay::canonical(value).as_deref() == Some(value)
            }
            super::limits::FRESH_MEMBER_PACE_KEY => {
                *role == MemberRole::Owner
                    && value.parse::<u32>().is_ok_and(|p| super::limits::FRESH_MEMBER_PACE_RANGE.contains(&p))
            }
            _ => perms & Permission::MANAGE_SERVER != 0,
        }
    }

    /// The ingest permission matrix: may `op.author` apply this op to this server? Shared
    /// by every remote ingest path, the fold, and our own authoring (`author_checked`),
    /// so an honest client never authors what honest peers refuse.
    ///
    /// Validates the AUTHOR, never the transport sender: ops are legitimately relayed by
    /// other peers during join and sync fan-out. Override-aware (`permissions_of`, not
    /// `default_permissions()`).
    pub fn op_allowed(&self, op: &CrdtOp) -> bool {
        self.device_counts_here(op) && self.op_allowed_by_rules(op)
    }

    /// [`Self::op_allowed`] with the device clause skipped: what tells a parked op from
    /// a dropped one (DEVICE_PROOF_DESIGN section 7, H3).
    pub(crate) fn op_allowed_by_rules(&self, op: &CrdtOp) -> bool {
        match &op.payload {
            CrdtPayload::ServerCreated { owner_peer_id, nonce, .. } => {
                return self.founding_allowed(op, owner_peer_id, nonce);
            }
            CrdtPayload::ServerCheckpoint { state, covers } => {
                return self.checkpoint_allowed(op, state, covers);
            }
            _ => {}
        }
        let Some(role) = self.author_role(&op.author) else { return false };
        if !self.member_at_its_clock(op) || self.void_at_its_point(op) {
            return false;
        }
        let perms = self.permissions_of(&role);
        let has = |bits: u32| perms & bits != 0;
        // HOL-SEC-260..266's rules; a test's 0.14.x replica folds without them.
        let new = !self.folds_as_014();
        match &op.payload {
            CrdtPayload::ServerCreated { .. } | CrdtPayload::ServerCheckpoint { .. } => false,
            CrdtPayload::ChannelAdded { channel_id, name, category, .. } => {
                has(Permission::MANAGE_CHANNELS)
                    && super::valid_channel_id(channel_id)
                    && (!new
                        || (super::limits::valid_text(name, super::limits::MAX_NAME_CHARS)
                            && category.as_deref().is_none_or(|c| super::limits::valid_text(c, super::limits::MAX_NAME_CHARS))
                            && self.channel_fits(channel_id)))
            }
            // A removal of anything but a live channel would only mint a stamp (HOL-SEC-260).
            CrdtPayload::ChannelRemoved { channel_id } => {
                has(Permission::MANAGE_CHANNELS) && (!new || self.channels.contains_key(channel_id))
            }
            CrdtPayload::ChannelLayoutUpdated { layout_json } => has(Permission::MANAGE_CHANNELS) && (!new || layout_fits(layout_json)),
            CrdtPayload::ChannelGrantSet { channel_id, peer_id, .. } => {
                has(Permission::MANAGE_CHANNELS) && (!new || self.grant_fits(channel_id, peer_id, true))
            }
            CrdtPayload::ChannelGrantRevoked { channel_id, peer_id } => {
                has(Permission::MANAGE_CHANNELS) && (!new || self.grant_fits(channel_id, peer_id, false))
            }
            // A pin names a channel that exists at the op's point and an id a post can sign,
            // and a new one needs room under the cap there (HOL-SEC-258).
            CrdtPayload::MessagePinned { channel_id, message_id } => {
                has(Permission::MANAGE_CHANNELS)
                    && self.pin_target_ok(channel_id, message_id)
                    && self.pin_fits(channel_id, message_id)
            }
            // The pinner alone, beside the one pin it names, while it may still pin there
            // (T5b F1). Never on a legacy server: its arrival-order apply could leave two
            // replicas on two authors of one pin.
            CrdtPayload::PinnedPostAuthor { channel_id, message_id, pin, author } => {
                has(Permission::MANAGE_CHANNELS)
                    && self.anchor() != Anchor::Legacy
                    && self.post_author_fits(&op.author, channel_id, message_id, pin, author)
            }
            // Only a pin there to take: an unpin of anything else would only leave a stamp.
            CrdtPayload::MessageUnpinned { channel_id, message_id } => {
                has(Permission::MANAGE_CHANNELS)
                    && self.pin_target_ok(channel_id, message_id)
                    && self.pinned_messages.get(channel_id).is_some_and(|p| p.iter().any(|m| m == message_id))
            }
            // A field of a channel that does not exist at the op's point changes nothing,
            // and would stay in every log undecided: refused, so it is parked and expires.
            CrdtPayload::ChannelRenamed { channel_id, new_name } => {
                has(Permission::MANAGE_CHANNELS)
                    && self.channels.contains_key(channel_id)
                    && (!new || super::limits::valid_text(new_name, super::limits::MAX_NAME_CHARS))
            }
            CrdtPayload::ChannelVisibilityLabelsChanged { channel_id, labels }
            | CrdtPayload::ChannelPostingLabelsChanged { channel_id, labels } => {
                has(Permission::MANAGE_CHANNELS) && self.channels.contains_key(channel_id) && (!new || label_list_fits(labels))
            }
            CrdtPayload::ChannelVisibilityChanged { channel_id, .. }
            | CrdtPayload::ChannelPostingChanged { channel_id, .. }
            | CrdtPayload::ChannelSlowModeChanged { channel_id, .. }
            | CrdtPayload::ChannelMediaOnlyChanged { channel_id, .. }
            | CrdtPayload::ChannelNsfwChanged { channel_id, .. } => {
                has(Permission::MANAGE_CHANNELS) && self.channels.contains_key(channel_id)
            }
            CrdtPayload::RoleChanged { peer_id, role: new_role, .. } => {
                self.role_change_allowed(&role, perms, peer_id, new_role)
            }
            // Only a voice room has a text chat setting of its own.
            CrdtPayload::ChannelVoiceChatChanged { channel_id, .. } => {
                has(Permission::MANAGE_CHANNELS)
                    && self.channels.get(channel_id).is_some_and(|c| c.channel_type == ChannelType::Voice)
            }
            CrdtPayload::VoiceAfkChanged { channel_id, minutes } => {
                has(Permission::MANAGE_CHANNELS)
                    && if channel_id.is_empty() {
                        *minutes == 0
                    } else {
                        super::limits::AFK_MINUTES.contains(minutes)
                            && self.channels.get(channel_id).is_some_and(|c| c.channel_type == ChannelType::Voice)
                    }
            }
            CrdtPayload::ServerRenamed { new_name } => {
                has(Permission::MANAGE_SERVER) && (!new || super::limits::valid_text(new_name, super::limits::MAX_SERVER_NAME_CHARS))
            }
            CrdtPayload::JoinKeySet { secret } => role == MemberRole::Owner && join_secret_shape(&secret.0).is_some(),
            CrdtPayload::JoinLock { link, door, grants } => self.join_lock_allowed(op, &role, link, door.as_ref(), grants),
            CrdtPayload::DeviceRetired { device, ops, posts_until_ms, restore } => {
                self.retire_allowed(op, device, ops, *posts_until_ms, restore.as_deref())
            }
            CrdtPayload::SettleSign { stamp } => role == MemberRole::Owner && self.settle_sign_shape(op, stamp),
            // Judged by the plan before any rule (section 8.8), never folded.
            CrdtPayload::FloorMark { .. } => false,
            CrdtPayload::ServerSettingChanged { key, value } => {
                self.setting_allowed_for(&role, perms, key, value)
            }
            // Voluntary leave for everyone but the Owner, who deletes instead.
            CrdtPayload::MemberRemoved { peer_id, .. } if *peer_id == op.author => {
                role != MemberRole::Owner && (!new || self.closes_a_span(peer_id, MemberEvent::Leave { at: op.hlc.clone() }))
            }
            // HOL-SEC-266: every sanction names a peer id; a kick or a mute names someone
            // with a record, a ban without one is a pre-ban (264a). Here, never in
            // `kick_allowed`: a withdrawal judges joiners who have no record yet.
            CrdtPayload::MemberRemoved { peer_id, seen } | CrdtPayload::MemberBanned { peer_id, seen } => {
                let ban = matches!(op.payload, CrdtPayload::MemberBanned { .. });
                self.kick_allowed(&role, perms, peer_id)
                    && seen.as_deref().is_none_or(super::voids::seen_well_formed)
                    && !self.removal_unresolved(op)
                    && (!new
                        || (super::peer_id_shape(peer_id)
                            && if ban {
                                self.preban_fits(&role, &op.author, peer_id)
                            } else {
                                self.has_record(peer_id) && self.closes_a_span(peer_id, MemberEvent::Remove { at: op.hlc.clone() })
                            }))
            }
            CrdtPayload::MemberMuted { peer_id, .. } => {
                self.kick_allowed(&role, perms, peer_id) && (!new || (super::peer_id_shape(peer_id) && self.has_record(peer_id)))
            }
            // Only a ban or a mute in force, as stored: anything else would only mint a register.
            CrdtPayload::MemberUnbanned { peer_id } => {
                has(Permission::KICK_MEMBERS)
                    && (!new || (super::peer_id_shape(peer_id) && self.banned_members.get(peer_id).is_some_and(|r| *r.read())))
                    && self.lifts_register(&role, self.banned_members.get(&super::resolve_identity(peer_id)))
            }
            CrdtPayload::MemberUnmuted { peer_id } => {
                self.kick_allowed(&role, perms, peer_id)
                    && (!new
                        || (super::peer_id_shape(peer_id)
                            && self.has_record(peer_id)
                            && self.muted_members.get(peer_id).is_some_and(|r| *r.read() != 0)))
                    && self.lifts_register(&role, self.muted_members.get(&super::resolve_identity(peer_id)))
            }
            CrdtPayload::MemberAdded { .. } => self.admission_refusal(op).is_none(),
            CrdtPayload::JoinWithdrawn { joiner, withdrawal } => self.withdrawal_allowed(&role, perms, op, joiner, withdrawal),
            // Self, or Owner/Admin over a member ranked below them (never the Owner), with
            // a bounded name (HOL-SEC-261).
            CrdtPayload::NicknameChanged { peer_id, .. }
            | CrdtPayload::TwitchUsernameChanged { peer_id, .. }
            | CrdtPayload::StoragePledgeChanged { peer_id, .. } => {
                (!new || name_fits(&op.payload)) && (*peer_id == op.author
                    || (matches!(role, MemberRole::Owner | MemberRole::Admin)
                        && self.is_member(peer_id)
                        && role.outranks(&self.get_role(peer_id))))
            }
            // A named role below the author's own, granting only bits the author holds.
            CrdtPayload::RolePermissionsChanged { role: target, permissions } => {
                let target = match target.as_str() {
                    "admin" => MemberRole::Admin,
                    "moderator" => MemberRole::Moderator,
                    "member" => MemberRole::Member,
                    _ => return false,
                };
                has(Permission::MANAGE_ROLES)
                    && role.outranks(&target)
                    && permissions & !perms == 0
            }
            // Public channels are removed: only the close a 0.14 replica still needs is
            // admitted, on the terms it judges it by; opening one is refused for everyone.
            CrdtPayload::ChannelPublicChanged { channel_id, is_public } => {
                !*is_public
                    && has(Permission::MANAGE_CHANNELS)
                    && self.channels.get(channel_id).is_some_and(|ch| ch.channel_type == ChannelType::Text)
            }
            // HOL-SEC-263: bounded fields, a live cap and remembered ids; a delete names a
            // live label.
            CrdtPayload::LabelCreated { label_id, name, color, .. } => {
                has(Permission::MANAGE_ROLES)
                    && (!new || (super::limits::valid_label_id(label_id) && label_fields_fit(name, color) && self.label_fits(label_id)))
            }
            CrdtPayload::LabelDeleted { label_id } => has(Permission::MANAGE_ROLES) && (!new || self.labels.contains_key(label_id)),
            CrdtPayload::LabelUpdated { label_id, name, color, .. } => {
                has(Permission::MANAGE_ROLES) && self.labels.contains_key(label_id) && (!new || label_fields_fit(name, color))
            }
            // Self-toggle only for existing COSMETIC labels; access labels need
            // MANAGE_ROLES. An assignment lands only on a current member and names a
            // label the state holds at its point: a deleted id still sits in channel
            // gates, and assigning it there would be access nobody can see (HOL-SEC-275).
            CrdtPayload::LabelAssigned { label_id, peer_id } => {
                self.is_member(peer_id)
                    && self.labels.contains_key(label_id)
                    && (!new || self.assignment_fits(peer_id, label_id, has(Permission::MANAGE_ROLES)))
                    && (self.self_toggles(&op.author, peer_id, label_id) || has(Permission::MANAGE_ROLES))
            }
            // Only a label the member holds, live or dead (HOL-SEC-263): anything else
            // would only leave a stamp.
            CrdtPayload::LabelUnassigned { label_id, peer_id } => {
                (!new || self.label_assignments.get(peer_id).is_some_and(|l| l.iter().any(|id| id == label_id)))
                    && (self.self_toggles(&op.author, peer_id, label_id) || has(Permission::MANAGE_ROLES))
            }
            CrdtPayload::EmojiAdded { name, hash, .. } => {
                has(Permission::MANAGE_EMOTES)
                    && super::valid_emote_name(name)
                    && super::valid_emote_hash(hash)
                    && (!new || self.emote_fits(name))
            }
            // Stickers reuse MANAGE_EMOTES rather than adding a permission bit.
            CrdtPayload::StickerAdded { hash, name, pack, w, h, .. } => {
                has(Permission::MANAGE_EMOTES)
                    && super::valid_emote_hash(hash)
                    && valid_sticker_label(name)
                    && valid_sticker_label(pack)
                    // Dimensions ride the `[a:s:hash:w:h]` token, whose grammar tops
                    // out at 4 digits, so a row we could not render has no business
                    // replicating.
                    && (1..=4096).contains(w)
                    && (1..=4096).contains(h)
                    && (!new || self.sticker_fits(hash))
            }
            CrdtPayload::EmojiRemoved { name } => has(Permission::MANAGE_EMOTES) && (!new || self.emotes.contains_key(name)),
            CrdtPayload::StickerRemoved { hash } => has(Permission::MANAGE_EMOTES) && (!new || self.stickers.contains_key(hash)),
            CrdtPayload::ServerDeleted { .. } => role == MemberRole::Owner,
        }
    }

    /// A ban of an identity with no record is a pre-ban: each staff author holds at most
    /// `PREBANS_PER_AUTHOR` in force and all staff `MAX_STAFF_PREBANS`, the owner any
    /// number (HOL-SEC-264). Judged on the raw ids as stored, never the local resolver.
    fn preban_fits(&self, role: &MemberRole, author: &str, target: &str) -> bool {
        let recorded = |id: &str| self.has_record(id);
        if *role == MemberRole::Owner || recorded(target) || self.banned_members.get(target).is_some_and(|r| *r.read()) {
            return true;
        }
        let owner = self.anchor_owner();
        let (mut held, mut staff) = (0, 0);
        for (id, r) in &self.banned_members {
            if *r.read() && owner.as_deref() != Some(r.hlc().actor.as_str()) && !recorded(id) {
                staff += 1;
                held += usize::from(r.hlc().actor == author);
            }
        }
        held < super::limits::PREBANS_PER_AUTHOR && staff < super::limits::MAX_STAFF_PREBANS
    }

    /// Whether `event`, a leave or removal of `master`, closes a span open at its clock:
    /// one closer per span (HOL-SEC-265). A ban needs none; it then writes no event.
    fn closes_a_span(&self, master: &str, event: MemberEvent) -> bool {
        super::members::bounded(&self.events_of(master), &event)
    }

    /// A current member, or a departed one with spans; judged on the raw id.
    fn has_record(&self, id: &str) -> bool {
        self.members.contains_key(id) || self.member_record.contains_key(id)
    }

    /// A live channel stays; a fresh one needs a live place and, unless its id is still
    /// remembered, a slot (HOL-SEC-260). Channels from before stamps hold a slot too.
    fn channel_fits(&self, id: &str) -> bool {
        use super::limits::{MAX_CHANNELS, MAX_CHANNEL_SLOTS};
        if self.channels.contains_key(id) {
            return true;
        }
        let slots = self.stamps.channels.len() + self.channels.keys().filter(|c| !self.stamps.channels.contains_key(*c)).count();
        self.channels.len() < MAX_CHANNELS && (self.stamps.channels.contains_key(id) || slots < MAX_CHANNEL_SLOTS)
    }

    /// [`Self::channel_fits`] for labels (HOL-SEC-263).
    fn label_fits(&self, id: &str) -> bool {
        use super::limits::{MAX_LABELS, MAX_LABEL_SLOTS};
        if self.labels.contains_key(id) {
            return true;
        }
        let slots = self.stamps.labels.len() + self.labels.keys().filter(|l| !self.stamps.labels.contains_key(*l)).count();
        self.labels.len() < MAX_LABELS && (self.stamps.labels.contains_key(id) || slots < MAX_LABEL_SLOTS)
    }

    /// A member holds at most so many live labels, and so many remembered; a fresh one
    /// the member toggles itself fits only under the share its own toggles may fill.
    fn assignment_fits(&self, member: &str, label_id: &str, staff: bool) -> bool {
        use super::limits::{MAX_LABELS_PER_MEMBER, MAX_REMEMBERED_LABELS_PER_MEMBER, MAX_SELF_REMEMBERED_LABELS};
        let held = self.label_assignments.get(member);
        if held.is_some_and(|l| l.iter().any(|id| id == label_id)) {
            return true;
        }
        let live = held.map_or(0, |l| l.iter().filter(|id| self.labels.contains_key(*id)).count());
        let remembered = self.stamps.assigned.get(member);
        let cap = if staff { MAX_REMEMBERED_LABELS_PER_MEMBER } else { MAX_SELF_REMEMBERED_LABELS };
        live < MAX_LABELS_PER_MEMBER
            && (remembered.is_some_and(|r| r.contains_key(label_id)) || remembered.map_or(0, HashMap::len) < cap)
    }

    /// A live emote stays; a fresh one needs room under the cap the list shows.
    fn emote_fits(&self, name: &str) -> bool {
        self.emotes.contains_key(name) || self.emotes.len() < MAX_SERVER_EMOTES
    }

    fn sticker_fits(&self, hash: &str) -> bool {
        self.stickers.contains_key(hash) || self.stickers.len() < MAX_SERVER_STICKERS
    }

    fn pin_target_ok(&self, channel_id: &str, message_id: &str) -> bool {
        self.channels.contains_key(channel_id) && crate::node::crypto_handler::is_signed_id_shape(message_id)
    }

    /// The author held a span containing the op's own clock. Skipped on a legacy anchor,
    /// whose spans a checkpoint has not vouched for yet, and passed by an author with no
    /// record, who is never a current member of an anchored server anyway (F12).
    fn member_at_its_clock(&self, op: &CrdtOp) -> bool {
        if self.anchor() == Anchor::Legacy {
            return true;
        }
        self.member_record
            .get(&op.author)
            .is_none_or(|spans| spans.iter().any(|s| super::members::span_contains(s, &op.hlc)))
    }

    /// Lifting a ban or mute needs at least the rank that set it.
    fn lifts_register<V: Clone>(&self, role: &MemberRole, reg: Option<&AdminLwwReg<V>>) -> bool {
        reg.is_none_or(|r| role.priority() >= r.priority())
    }

    fn self_toggles(&self, author: &str, target: &str, label_id: &str) -> bool {
        author == target && self.labels.get(label_id).is_some_and(|l| !l.access)
    }

    /// E7: the join gates the admitter ran, re-checked by every member against the
    /// state at the op's own point in the fold, in the order tried (the first that
    /// applies is the answer). Any member may admit (owner-offline joins keep working);
    /// nobody admits past a ban, a private server, the member cap, owner-verify or the
    /// Twitch follow gate. D3: nor anyone but the identity that signed the ask, with an
    /// ask newer than every one that admitted it before. The span cap, the backdating
    /// clause and the pace wait for `limits::FOLD_PACE`: until then the answerer alone
    /// judges them, on this same list (`admission_refusal_answering`).
    pub(crate) fn admission_refusal(&self, op: &CrdtOp) -> Option<AdmissionRefusal> {
        self.admission_refusal_with(op, super::limits::FOLD_PACE)
    }

    /// [`Self::admission_refusal`] with every rule on, as a member answering a join reads it.
    pub(crate) fn admission_refusal_answering(&self, op: &CrdtOp) -> Option<AdmissionRefusal> {
        self.admission_refusal_with(op, true)
    }

    fn admission_refusal_with(&self, op: &CrdtOp, paced: bool) -> Option<AdmissionRefusal> {
        let CrdtPayload::MemberAdded { peer_id: target, display_name, follow, ask } = &op.payload else {
            return Some(AdmissionRefusal::Unsigned);
        };
        let role = self.author_role(&op.author).unwrap_or(MemberRole::Member);
        let new_rules = !self.folds_as_014();
        let Some(ask) = ask.as_ref().filter(|a| a.verifies(&self.server_id, target)) else {
            return Some(AdmissionRefusal::Unsigned);
        };
        if new_rules && display_name.len() > super::limits::MAX_ADMISSION_NAME_BYTES {
            return Some(AdmissionRefusal::Name);
        }
        if self.is_banned(target) {
            return Some(AdmissionRefusal::Banned);
        }
        // H2: never dated before its own ask, and judged at its clock against the spans
        // around it: an admission inside history only repeats a span or moves the next one
        // back on that span's own ask.
        if i128::from(ask.at) > i128::from(op.hlc.physical_ms) + i128::from(super::hlc::MAX_DRIFT_MS) {
            return Some(AdmissionRefusal::AskAhead);
        }
        let event = MemberEvent::Admit { at: op.hlc.clone(), by: op.author.clone(), ask: ask.at, name: String::new() };
        let events = self.events_of(target);
        // HOL-SEC-265: no second note by one author, none past the admitter cap, none in a
        // closed span.
        if new_rules && !super::members::bounded(&events, &event) {
            return Some(AdmissionRefusal::Record);
        }
        let extends = match super::members::admission(&events, &event) {
            super::members::Admission::Repeat => return None,
            super::members::Admission::Ignored | super::members::Admission::Rewrites => {
                return Some(AdmissionRefusal::Record);
            }
            super::members::Admission::Extends => true,
            super::members::Admission::Opens => false,
        };
        // An ask its joiner withdrew before this point admits nobody; one already in stands.
        if self.stamps.spends(target, ask.at, Some(&op.hlc)) {
            return Some(AdmissionRefusal::Withdrawn);
        }
        // HOL-SEC-207: a rejoin's ask names the leave it follows. When a later leave or
        // removal closed the span before this admission, the ask was made before it unless
        // signed after it: its stamp, which may sit past the wall by a clock lead, does not
        // count (the live gate's seal rule, at the fold).
        if let Some(follows) = ask.follows.as_ref() {
            let later_leave = super::members::closer_before(&events, &op.hlc).filter(|l| *l > follows.leave);
            if later_leave.is_some_and(|l| i128::from(follows.made) <= i128::from(l.physical_ms)) {
                return Some(AdmissionRefusal::Follows);
            }
        }
        // An ask made with a link an invite reset retired opens no span after the reset,
        // nor does one naming no link (an older client) once any reset is held; before any
        // key is in force (a joiner whose fold has not taken one) nothing compares.
        let stale_link = match ask.key.as_ref() {
            Some(key) => self.join_public_text().is_some_and(|current| current != *key),
            None => !self.join_secrets_retired.is_empty(),
        };
        if stale_link {
            return Some(AdmissionRefusal::StaleLink);
        }
        if extends {
            return None;
        }
        if self.is_private() {
            return Some(AdmissionRefusal::Private);
        }
        if self.max_members().is_some_and(|max| self.members.len() as u32 >= max) {
            return Some(AdmissionRefusal::Full);
        }
        if let Some(tw) = crate::node::twitch::TwitchServerSettings::from_server_state(self) {
            let passes = (!tw.owner_verify || role == MemberRole::Owner)
                && follow.as_deref().is_some_and(|entry| {
                    crate::node::twitch::follow_credential_admits_at(entry, target, &tw, op.hlc.physical_ms)
                });
            if !passes {
                return Some(AdmissionRefusal::Twitch);
            }
        }
        if !new_rules || !paced {
            return None;
        }
        if self.member_record.get(target).is_some_and(|spans| spans.len() >= super::limits::MAX_SPANS_PER_IDENTITY) {
            return Some(AdmissionRefusal::Spans);
        }
        // Only a brand-new identity is paced, and only from the rule's start: a rejoin, a
        // member from before records and an earlier burst never are.
        let at = op.hlc.physical_ms;
        if !events.is_empty() || self.members.contains_key(target) || at < super::limits::PACE_FROM_MS {
            return None;
        }
        if self.checkpoint_hlc.as_ref().is_some_and(|base| at.saturating_add(super::limits::BACKDATE_MS) < base.physical_ms) {
            return Some(AdmissionRefusal::Backdated);
        }
        (self.fresh_in_window(at) >= self.fresh_member_pace() as usize).then_some(AdmissionRefusal::Pace)
    }

    /// Identities whose first admission lies in the pace window ending at `at`.
    fn fresh_in_window(&self, at: u64) -> usize {
        let from = at.saturating_sub(super::limits::PACE_WINDOW_MS);
        self.member_record
            .values()
            .filter_map(|spans| spans.first())
            .filter(|s| s.from_ms > from && s.from_ms <= at && s.from_ms >= super::limits::PACE_FROM_MS)
            .count()
    }

    /// Brand-new identities this server admits a day (the owner's `fresh_member_pace`).
    pub(crate) fn fresh_member_pace(&self) -> u32 {
        super::limits::fresh_member_pace(self.settings.get(super::limits::FRESH_MEMBER_PACE_KEY).map(|r| r.read().as_str()))
    }

    /// The admission we would author for `payload` now, unsigned and without moving our
    /// clock: stamped after the base we hold, as `author_admission` stamps it.
    pub(crate) fn admission_probe(&self, payload: CrdtPayload) -> Option<CrdtOp> {
        let mut hlc = self.hlc.clone()?;
        if let Some(base) = self.checkpoint_hlc.as_ref() {
            hlc.witness(base);
        }
        Some(CrdtOp { server_id: self.server_id.clone(), hlc: hlc.now(), author: hlc.actor().to_string(), payload, auth: None, dev: None })
    }

    /// Test only: this replica folds as a 0.14.x one, none of HOL-SEC-260..266's rules.
    fn folds_as_014(&self) -> bool {
        #[cfg(test)]
        if super::limits::folds_as_014("*") {
            return true;
        }
        #[cfg(test)]
        if let Some(signer) = self.signer.as_ref() {
            return super::limits::folds_as_014(&signer.keypair.peer_id());
        }
        false
    }

    /// A member records a joiner's own withdrawal of its ask: only one who may kick the
    /// joiner here (the record's point is the author's pick, so it may do no more than a
    /// kick it could backdate), signed by that joiner for this server, naming no ask past
    /// the op's own clock, and only while the joiner is out (a withdrawal after an
    /// admission changes nothing).
    fn withdrawal_allowed(
        &self,
        role: &MemberRole,
        perms: u32,
        op: &CrdtOp,
        joiner: &str,
        withdrawal: &super::operations::JoinWithdrawal,
    ) -> bool {
        super::peer_id_shape(joiner)
            && self.kick_allowed(role, perms, joiner)
            && !self.is_member(joiner)
            && u64::try_from(withdrawal.at).is_ok_and(|at| at <= op.hlc.physical_ms)
            && withdrawal.verifies(&self.server_id, joiner)
    }

    /// Whether `joiner` withdrew its ask made at `ask` (any withdrawal held).
    pub fn ask_withdrawn(&self, joiner: &str, ask: i64) -> bool {
        self.stamps.spends(joiner, ask, None)
    }

    /// The founding op: only on an ownerless state, only from the owner it names, and
    /// only for the anchor, which for a self-certifying id is the key that hashes to it
    /// and otherwise the pinned owner, when there is one.
    fn founding_allowed(&self, op: &CrdtOp, owner: &str, nonce: &str) -> bool {
        op.author == owner
            && self.current_owner().is_none()
            && if super::anchor::is_genesis_id(&self.server_id) {
                super::anchor::derive_server_id(owner, nonce) == self.server_id
            } else {
                self.owner_pin.as_deref().is_none_or(|pin| pin == owner)
            }
    }

    /// A checkpoint: only from the anchor owner (first use, on a 32-hex id with nothing
    /// known, is trust on first use), covering no later than its own clock and more
    /// than the one we stand on, and a state of THIS server whose one Owner is its author.
    fn checkpoint_allowed(&self, op: &CrdtOp, state: &str, covers: &HlcTimestamp) -> bool {
        match self.anchor_owner() {
            Some(owner) if owner != op.author => return false,
            None if super::anchor::is_genesis_id(&self.server_id) => return false,
            _ => {}
        }
        // Which checkpoint is the base is the fold's order (`crdt::fold`), never this.
        if *covers > op.hlc {
            return false;
        }
        let Some(base) = parse_state(state) else { return false };
        let owners: Vec<&String> = base
            .roles
            .iter()
            .filter(|(_, reg)| *reg.read() == MemberRole::Owner)
            .map(|(id, _)| id)
            .collect();
        base.server_id == self.server_id && !base.deleted && owners == [&op.author]
    }

    /// Check if a peer is muted at `now_ms` (epoch ms). Expired mutes read as
    /// unmuted; `u64::MAX` = permanent.
    pub fn is_muted(&self, peer_id: &str, now_ms: u64) -> bool {
        // Multi-device: mutes are master-keyed; collapse a device id first.
        let key = super::resolve_identity(peer_id);
        self.muted_members
            .get(&key)
            .map(|reg| *reg.read() > now_ms)
            .unwrap_or(false)
    }

    /// Check if `actor` can mute `target`. Same hierarchy as kick/ban.
    pub fn can_mute(&self, actor: &str, target: &str) -> bool {
        self.can_kick(actor, target)
    }

    /// Whether `actor` may move `target` from one voice room to another (#109), by this fold
    /// alone: a recovery hold revives no moderator's power. KICK_MEMBERS may be granted to
    /// plain members, who would then all move each other, so the rank is asked too. A
    /// person of the same rank may be moved, unlike a mute or a kick, and the owner by
    /// nobody.
    pub fn can_move(&self, actor: &str, target: &str) -> bool {
        let (role, theirs) = (self.get_role(actor), self.get_role(target));
        self.is_member(actor)
            && self.is_member(target)
            && super::resolve_identity(actor) != super::resolve_identity(target)
            && role.priority() >= MemberRole::Moderator.priority()
            && self.permissions_of(&role) & Permission::KICK_MEMBERS != 0
            && theirs != MemberRole::Owner
            && !theirs.outranks(&role)
    }

    /// List active mutes at `now_ms` as (master peer_id, expiry ms) pairs.
    /// Expired entries are skipped (they linger in the map until unmute).
    pub fn muted_list(&self, now_ms: u64) -> Vec<(String, u64)> {
        self.muted_members
            .iter()
            .filter(|(_, reg)| *reg.read() > now_ms)
            .map(|(pid, reg)| (pid.clone(), *reg.read()))
            .collect()
    }

    /// List all currently banned peer IDs.
    pub fn banned_list(&self) -> Vec<String> {
        self.banned_members
            .iter()
            .filter(|(_, reg)| *reg.read())
            .map(|(pid, _)| pid.clone())
            .collect()
    }

    /// Get all label definitions, sorted by name for stable ordering.
    pub fn labels_list(&self) -> Vec<&LabelInfo> {
        let mut list: Vec<_> = self.labels.values().collect();
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// The custom emotes that show: of the live ones, the `MAX_SERVER_EMOTES` added first
    /// (by add clock, so every replica shows the same ones whatever order the adds came
    /// in), sorted by name.
    pub fn emotes_list(&self) -> Vec<&EmoteInfo> {
        let mut list: Vec<_> = self.emotes.values().collect();
        list.sort_by(|a, b| self.stamps.emotes.get(&a.name).cmp(&self.stamps.emotes.get(&b.name)).then_with(|| a.name.cmp(&b.name)));
        list.truncate(MAX_SERVER_EMOTES);
        list.sort_by(|a, b| a.name.cmp(&b.name));
        list
    }

    /// The stickers that show, chosen like emotes, then pack-major, name, hash, so the
    /// order is total and identical on every replica: two stickers can share a name.
    pub fn stickers_list(&self) -> Vec<&StickerInfo> {
        let mut list: Vec<_> = self.stickers.values().collect();
        list.sort_by(|a, b| self.stamps.stickers.get(&a.hash).cmp(&self.stamps.stickers.get(&b.hash)).then_with(|| a.hash.cmp(&b.hash)));
        list.truncate(MAX_SERVER_STICKERS);
        list.sort_by(|a, b| {
            a.pack
                .cmp(&b.pack)
                .then_with(|| a.name.cmp(&b.name))
                .then_with(|| a.hash.cmp(&b.hash))
        });
        list
    }

    /// Get the labels assigned to a member.
    pub fn get_member_labels(&self, peer_id: &str) -> Vec<&LabelInfo> {
        self.label_assignments
            .get(peer_id)
            .map(|ids| {
                ids.iter()
                    .filter_map(|id| self.labels.get(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Unexpired temporary grant for (channel, member)? Grants are
    /// master-keyed; collapse a device id first (like `is_muted`).
    pub fn has_channel_grant(&self, peer_id: &str, channel_id: &str, now_ms: u64) -> bool {
        let key = super::resolve_identity(peer_id);
        self.channel_grants
            .get(channel_id)
            .and_then(|m| m.get(&key))
            .map(|reg| *reg.read() > now_ms)
            .unwrap_or(false)
    }

    /// Active grants for a channel at `now_ms` as (master peer_id, expiry ms)
    /// pairs. Expired entries are skipped (they linger until revoke,
    /// mirroring `muted_list`).
    pub fn channel_grants_list(&self, channel_id: &str, now_ms: u64) -> Vec<(String, u64)> {
        self.channel_grants
            .get(channel_id)
            .map(|m| {
                m.iter()
                    .filter(|(_, reg)| *reg.read() > now_ms)
                    .map(|(pid, reg)| (pid.clone(), *reg.read()))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// Does the member (already master-collapsed) hold ANY of the listed label ids the
    /// server still has? A raw lookup, so callers must resolve device to master first.
    /// A gate keeps a deleted label's id, and an assignment of it can outlive the delete
    /// (written after it by an older member's fold, or carried in a checkpoint), so only
    /// a label that exists counts (HOL-SEC-275).
    fn holds_any_label(&self, master: &str, wanted: &[String]) -> bool {
        self.label_assignments.get(master).is_some_and(|held| {
            wanted.iter().any(|w| self.labels.contains_key(w) && held.contains(w))
        })
    }

    /// Shared self-toggle rule for LabelAssigned/Unassigned, used by BOTH the authoring
    /// gate and `op_allowed` so the two can never drift. Only an EXISTING, non-access
    /// label may be self-toggled; unknown ids are refused, since an assignment racing
    /// ahead of its LabelCreated cannot be classified and would let anyone pre-claim a
    /// future access label.
    pub fn can_self_toggle_label(&self, actor: &str, target_peer: &str, label_id: &str) -> bool {
        super::resolve_identity(actor) == super::resolve_identity(target_peer)
            && self.labels.get(label_id).is_some_and(|l| !l.access)
    }

    /// Check if a peer can see a channel (at the current wall clock).
    pub fn can_see_channel(&self, peer_id: &str, channel_id: &str) -> bool {
        self.can_see_channel_at(peer_id, channel_id, epoch_ms_now())
    }

    /// Visibility predicate at an explicit `now_ms` (tests control time).
    /// Owner always sees. An unexpired grant sees. A non-empty label gate
    /// REPLACES the tier ladder: Admin+ implicit, else any listed label.
    pub fn can_see_channel_at(&self, peer_id: &str, channel_id: &str, now_ms: u64) -> bool {
        let master = super::resolve_identity(peer_id);
        let role = self.get_role(&master);
        if role == MemberRole::Owner { return true; }
        let Some(ch) = self.channels.get(channel_id) else { return false; };
        if self.has_channel_grant(&master, channel_id, now_ms) { return true; }
        if !ch.visibility_labels.is_empty() {
            return role.priority() >= MemberRole::Admin.priority()
                || self.holds_any_label(&master, &ch.visibility_labels);
        }
        match ch.visibility {
            ChannelVisibility::Everyone => true,
            ChannelVisibility::ModeratorPlus => role.priority() >= MemberRole::Moderator.priority(),
            ChannelVisibility::AdminPlus => role.priority() >= MemberRole::Admin.priority(),
        }
    }

    /// Check if a peer can post in a channel (at the current wall clock).
    pub fn can_post_in_channel(&self, peer_id: &str, channel_id: &str) -> bool {
        self.can_post_in_channel_at(peer_id, channel_id, epoch_ms_now())
    }

    /// Posting predicate at an explicit `now_ms`. Same shape as visibility; the Everyone
    /// tier keeps the SEND_MESSAGES check and a grant confers posting too. Mute stays a
    /// SEPARATE check at the send and ingest sites, never folded in here.
    pub fn can_post_in_channel_at(&self, peer_id: &str, channel_id: &str, now_ms: u64) -> bool {
        let master = super::resolve_identity(peer_id);
        let role = self.get_role(&master);
        if role == MemberRole::Owner { return true; }
        let Some(ch) = self.channels.get(channel_id) else { return false; };
        if self.has_channel_grant(&master, channel_id, now_ms) { return true; }
        if !ch.posting_labels.is_empty() {
            return role.priority() >= MemberRole::Admin.priority()
                || self.holds_any_label(&master, &ch.posting_labels);
        }
        match ch.posting {
            ChannelPosting::Everyone => self.has_permission(&master, Permission::SEND_MESSAGES),
            ChannelPosting::ModeratorPlus => role.priority() >= MemberRole::Moderator.priority(),
            ChannelPosting::AdminPlus => role.priority() >= MemberRole::Admin.priority(),
        }
    }

    /// Slow-mode interval for a channel in seconds (0 = off).
    pub fn channel_slow_mode(&self, channel_id: &str) -> u32 {
        self.channels.get(channel_id).map_or(0, |ch| ch.slow_mode)
    }

    /// Whether a channel only accepts image/video/GIF attachments.
    pub fn is_channel_media_only(&self, channel_id: &str) -> bool {
        self.channels.get(channel_id).map_or(false, |ch| ch.media_only)
    }

    /// Whether `channel_id` takes text posts at all: false only for a voice channel
    /// whose chat is off, by its own override or else the server's setting (#107).
    /// The one answer the live post gate, the send gates and Dart all read.
    pub fn channel_chat_open(&self, channel_id: &str) -> bool {
        let Some(ch) = self.channels.get(channel_id) else { return true };
        if ch.channel_type != ChannelType::Voice {
            return true;
        }
        match ch.voice_chat {
            VoiceChat::On => true,
            VoiceChat::Off => false,
            VoiceChat::Server => self.voice_text_chat_default(),
        }
    }

    /// The server-wide text chat in voice rooms setting, on unless set to "false".
    pub fn voice_text_chat_default(&self) -> bool {
        self.settings.get(VOICE_TEXT_CHAT_KEY).is_none_or(|reg| reg.read() != "false")
    }

    /// Moderator+ (and Owner) bypass slow mode, matching the Discord behavior.
    pub fn bypasses_slow_mode(&self, peer_id: &str) -> bool {
        self.get_role(peer_id).priority() >= MemberRole::Moderator.priority()
    }

    /// Whether a channel is cryptographically isolated in its own MLS subgroup: true iff
    /// it is restricted (and so never public). Such a channel is encrypted under
    /// `subgroup_id(server_id, channel_id)`, so only members who may see it hold the key.
    pub fn channel_uses_subgroup(&self, channel_id: &str) -> bool {
        self.channels.get(channel_id).is_some_and(ChannelInfo::restricted)
    }

    /// All channel ids that currently use a dedicated MLS subgroup (the restricted
    /// ones). Used to enumerate subgroup ids for MLS persistence reload and
    /// to reconcile membership on role/visibility changes.
    pub fn subgroup_channel_ids(&self) -> Vec<String> {
        self.channels
            .values()
            .filter(|ch| ch.restricted())
            .map(|ch| ch.channel_id.clone())
            .collect()
    }
}

/// A join lock op seals the change key to at most `cap` devices of each identity (0.14:
/// every grant is filed by device, never by master).
fn per_holder_at_most(grants: &std::collections::BTreeMap<String, String>, cap: usize) -> bool {
    let mut per: HashMap<&str, usize> = HashMap::new();
    grants.keys().all(|k| {
        let n = per.entry(crate::node::join_lock::grant_holder(k)).or_default();
        *n += 1;
        *n <= cap
    })
}

/// Where an op sits in the fold: the founding op, then the base (the only checkpoint a
/// log folds), then every other op by clock.
pub(super) fn fold_order(a: &CrdtOp, b: &CrdtOp) -> std::cmp::Ordering {
    fold_key(a).cmp(&fold_key(b))
}

/// An op's place in the fold: its rank (founding 0, checkpoint 1, others 2), then its clock.
pub(crate) fn fold_key(op: &CrdtOp) -> (u8, &HlcTimestamp) {
    match &op.payload {
        CrdtPayload::ServerCreated { .. } => (0, &op.hlc),
        CrdtPayload::ServerCheckpoint { .. } => (1, &op.hlc),
        _ => (2, &op.hlc),
    }
}

/// Current wall clock in epoch ms (the time base for mute + grant expiry).
fn epoch_ms_now() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as u64
}

/// The public half of a `JoinKeySet` secret, in the one text form an ask names.
pub(crate) fn join_key_text(secret: &super::operations::JoinSecret) -> Option<String> {
    let secret = join_secret_shape(&secret.0)?;
    Some(crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&secret)))
}

/// A join secret's bytes, when it has the one shape `JoinKeySet` may carry.
fn join_secret_shape(secret: &str) -> Option<zeroize::Zeroizing<[u8; 32]>> {
    if secret.len() != 64 {
        return None;
    }
    let bytes = zeroize::Zeroizing::new(hex::decode(secret).ok()?);
    Some(zeroize::Zeroizing::new(bytes.as_slice().try_into().ok()?))
}

/// Truncate a peer ID to a short display name.
/// LWW-merge one write into a register map, creating the register on first write.
fn merge_into<V: Clone>(map: &mut HashMap<String, AdminLwwReg<V>>, key: &str, value: V, at: &HlcTimestamp, priority: u8) {
    let remote = AdminLwwReg::new(value, at.clone(), priority);
    match map.get_mut(key) {
        Some(reg) => reg.merge(&remote),
        None => {
            map.insert(key.to_string(), remote);
        }
    }
}

fn update_label(label: &mut LabelInfo, name: &str, color: &str, access: Option<bool>) {
    label.name = name.to_string();
    label.color = color.to_string();
    // None = the author predates the flag: PRESERVE it. An old client recoloring an
    // access label must not silently demote it to cosmetic (that re-opens self-assignment).
    if let Some(a) = access {
        label.access = a;
    }
}

fn is_zero(n: &u64) -> bool {
    *n == 0
}

fn short_name(peer_id: &str) -> String {
    if peer_id.len() > 12 {
        format!("{}...", &peer_id[..12])
    } else {
        peer_id.to_string()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crdt::testkeys::{keys, owned_state};
    use crate::crdt::operations::JoinSecret;

    /// A state with a signer installed, so `create_op` works. The owner id stays the
    /// caller's readable string: these tests drive `op_allowed` and `apply_op`, neither
    /// of which verifies a signature. Anything going through `ingest_remote` uses
    /// `owned_state`, where the owner id is DERIVED from the key.
    fn test_state(server_id: String, name: String, owner: String) -> ServerState {
        let mut s = ServerState::new(server_id, name, owner);
        let (kp, _, pk) = keys(9);
        s.set_signer(kp, pk);
        s
    }

    /// Build an op authored by `author` (create_op stamps the local actor;
    /// ingest validation only reads `op.author`, so overriding it simulates a
    /// remote peer's op).
    fn op_by(state: &mut ServerState, author: &str, payload: CrdtPayload) -> CrdtOp {
        let mut op = state.create_op(payload);
        op.author = author.to_string();
        op
    }

    /// Unit 8 (design g13w2-f): a span keeps every distinct author of a `MemberAdded`
    /// naming its member, each at its earliest clock; the opening op's clock is kept whole.
    #[test]
    fn a_span_records_every_admitter_once_at_its_earliest_clock() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        let add = |s: &mut ServerState, by: &str| {
            let op = op_by(s, by, CrdtPayload::MemberAdded { peer_id: "m".into(), display_name: "m".into(), follow: None, ask: None });
            let _ = s.apply_op(&op);
            op.hlc
        };
        let first = add(&mut s, "owner");
        let by_alice = add(&mut s, "alice");
        let _later = add(&mut s, "alice");
        let span = s.member_record["m"].last().unwrap().clone();
        assert_eq!(span.from_hlc, Some(first.clone()));
        assert_eq!(span.from_ms, first.physical_ms);
        assert_eq!(span.admitted, vec![("owner".to_string(), first), ("alice".to_string(), by_alice)]);
    }

    /// A duplicate `MemberAdded` for a member whose row has no open span (written before
    /// spans existed) opens none, so `was_member_at` answers as 0.12.2 did.
    #[test]
    fn a_duplicate_admission_opens_no_span_for_an_old_row() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        let add = |s: &mut ServerState| {
            let op = op_by(s, "owner", CrdtPayload::MemberAdded { peer_id: "m".into(), display_name: "m".into(), follow: None, ask: None });
            let _ = s.apply_op(&op);
            op.hlc
        };
        let first = add(&mut s);
        s.member_record.remove("m");
        s.member_events.remove("m");
        let dup = add(&mut s);
        assert!(s.member_record.get("m").is_none_or(|spans| spans.is_empty()), "a duplicate opened a span");
        assert!(!s.was_member_at("m", dup.physical_ms) && !s.was_member_at("m", first.physical_ms));
    }

    /// Spans written before 0.13 (DB rows, checkpoints) load with empty new fields, and a
    /// span without them serializes exactly as 0.12.2 wrote it.
    #[test]
    fn member_spans_written_before_0_13_still_load() {
        let old = r#"{"from_ms":5,"until_ms":18446744073709551615,"asked_at":3}"#;
        let span: MemberSpan = serde_json::from_str(old).unwrap();
        assert!(span.from_hlc.is_none() && span.admitted.is_empty());
        assert_eq!(serde_json::to_string(&span).unwrap(), old);
        let oldest: MemberSpan = serde_json::from_str(r#"{"from_ms":5,"until_ms":9}"#).unwrap();
        assert_eq!((oldest.asked_at, oldest.from_hlc, oldest.admitted.len()), (0, None, 0));
        let mut state = test_state("s1".into(), "S".into(), "owner".into());
        state.member_record.insert("m".into(), vec![span]);
        let back: ServerState = serde_json::from_str(&serde_json::to_string(&state).unwrap()).unwrap();
        assert_eq!(back.member_record["m"][0].asked_at, 3);
    }

    /// The shared ingest permission matrix (`op_allowed`), one allowed and one denied
    /// probe per payload arm, driven as a pure function. The regression guard for BOTH
    /// remote-op ingest paths, which call this exact method.
    /// A join snapshot is the responder's word: a home relay in it counts only when the
    /// owner's own op wrote it (HOL-SEC-211).
    #[test]
    fn a_snapshots_home_relay_counts_only_from_the_owner() {
        let s = test_state("s1".into(), "S".into(), "owner".into());
        let with_home = |actor: &str| {
            let mut snap = s.clone();
            let at = HlcTimestamp { physical_ms: 1, counter: 0, actor: actor.into() };
            snap.settings.insert(HOME_RELAY_KEY.into(), AdminLwwReg::new("relay.example.org".into(), at, 0));
            let json = serde_json::to_string(&snap).unwrap();
            serde_json::from_str::<ServerState>(&json).unwrap()
        };
        assert_eq!(with_home("owner").home_relay().as_deref(), Some("relay.example.org"));
        assert_eq!(with_home("admin").home_relay(), None, "a value no op of the owner's wrote");
        assert_eq!(with_home("").home_relay(), None);
    }

    #[test]
    fn op_allowed_ingest_matrix() {
        // Sanction targets pass the peer id shape (HOL-SEC-266).
        const BOB: &str = "bobbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        const GONE: &str = "gonebbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb";
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        for id in ["admin", "moder", "alice", BOB] {
            let op = s.create_op(CrdtPayload::MemberAdded {
                peer_id: id.into(),
                display_name: id.into(),
                follow: None,
                ask: None,
            });
            let _ = s.apply_op(&op);
        }
        for (id, role) in [("admin", MemberRole::Admin), ("moder", MemberRole::Moderator)] {
            let op = s.create_op(CrdtPayload::RoleChanged {
                peer_id: id.into(),
                role,
                priority: 3,
            });
            let _ = s.apply_op(&op);
        }
        // A voice room for the voice chat override rows, and a text one to rename.
        for (cid, kind) in [("vc", "voice"), ("c1", "text"), ("c", "text")] {
            let op = s.create_op(CrdtPayload::ChannelAdded {
                channel_id: cid.into(), name: cid.into(), category: None, channel_type: kind.into(),
            });
            let _ = s.apply_op(&op);
        }
        // Labels for the assign/unassign rows: one cosmetic, one access-bearing
        // (self-toggle is only legal for EXISTING cosmetic labels).
        for (lid, access) in [("l1", false), ("lacc", true)] {
            let op = s.create_op(CrdtPayload::LabelCreated {
                label_id: lid.into(),
                name: lid.into(),
                color: "#fff".into(),
                access,
            });
            let _ = s.apply_op(&op);
        }
        // Held, so the unassign and removal rows judge the permission (HOL-SEC-263).
        for payload in [
            CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: BOB.into() },
            CrdtPayload::LabelAssigned { label_id: "lacc".into(), peer_id: "alice".into() },
            CrdtPayload::EmojiAdded { name: "pog".into(), hash: "b".repeat(64), animated: false },
            CrdtPayload::StickerAdded { hash: "a".repeat(64), name: "s".into(), pack: "p".into(), animated: false, w: 1, h: 1 },
        ] {
            let op = s.create_op(payload);
            let _ = s.apply_op(&op);
        }
        let ban = op_by(&mut s, "moder", CrdtPayload::MemberBanned { peer_id: GONE.into(), seen: None });
        let _ = s.apply_op(&ban);
        let muted = op_by(&mut s, "moder", CrdtPayload::MemberMuted { peer_id: BOB.into(), expires_at: u64::MAX });
        let _ = s.apply_op(&muted);

        let ch = |cid: &str| CrdtPayload::ChannelRenamed {
            channel_id: cid.into(),
            new_name: "n".into(),
        };
        let sticker = |hash: String, name: &str, pack: &str, side: u32| CrdtPayload::StickerAdded {
            hash, name: name.into(), pack: pack.into(), animated: false, w: side, h: 64,
        };
        let cases: Vec<(&str, CrdtPayload, bool)> = vec![
            // Channel management (MANAGE_CHANNELS): admin yes, moderator/member no.
            ("admin", ch("c1"), true),
            ("moder", ch("c1"), false),
            ("alice", CrdtPayload::ChannelLayoutUpdated { layout_json: "[]".into() }, false),
            // RoleChanged goes through can_change_role (tier-gated).
            ("owner", CrdtPayload::RoleChanged { peer_id: "alice".into(), role: MemberRole::Moderator, priority: 3 }, true),
            ("alice", CrdtPayload::RoleChanged { peer_id: BOB.into(), role: MemberRole::Admin, priority: 0 }, false),
            // Server rename/settings: Owner or Admin only.
            ("admin", CrdtPayload::ServerRenamed { new_name: "X".into() }, true),
            ("moder", CrdtPayload::ServerSettingChanged { key: "k".into(), value: "v".into() }, false),
            // The join key: the Owner only, and only a well-formed secret.
            ("owner", CrdtPayload::JoinKeySet { secret: JoinSecret("ab".repeat(32)) }, true),
            ("admin", CrdtPayload::JoinKeySet { secret: JoinSecret("ab".repeat(32)) }, false),
            ("owner", CrdtPayload::JoinKeySet { secret: JoinSecret("ab".repeat(31)) }, false),
            ("owner", CrdtPayload::JoinKeySet { secret: JoinSecret("zz".repeat(32)) }, false),
            // The home relay (#151): the Owner only, and only in its one canonical form.
            ("owner", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "relay.example.org".into() }, true),
            ("owner", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "relay.example.org:8443".into() }, true),
            ("admin", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "relay.example.org".into() }, false),
            ("owner", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "Relay.Example.org".into() }, false),
            ("owner", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "relay.example.org:443".into() }, false),
            ("owner", CrdtPayload::ServerSettingChanged { key: HOME_RELAY_KEY.into(), value: "wss://relay.example.org/ws".into() }, false),
            // MemberRemoved: voluntary self-leave always; kicks need KICK_MEMBERS + outrank.
            ("alice", CrdtPayload::MemberRemoved { peer_id: "alice".into(), seen: None }, true),
            ("alice", CrdtPayload::MemberRemoved { peer_id: BOB.into(), seen: None }, false),
            ("moder", CrdtPayload::MemberRemoved { peer_id: BOB.into(), seen: None }, true),
            ("moder", CrdtPayload::MemberRemoved { peer_id: "admin".into(), seen: None }, false),
            // MemberAdded: any current member, on the joiner's own ask; a stranger no.
            ("alice", add_on_ask(30, 1, None), true),
            ("stranger", add_on_ask(31, 1, None), false),
            // Nickname / Twitch / pledge: self or Owner/Admin.
            ("alice", CrdtPayload::NicknameChanged { peer_id: "alice".into(), nickname: "a".into() }, true),
            ("alice", CrdtPayload::NicknameChanged { peer_id: BOB.into(), nickname: "x".into() }, false),
            ("alice", CrdtPayload::TwitchUsernameChanged { peer_id: "alice".into(), twitch_username: "tv".into() }, true),
            ("alice", CrdtPayload::TwitchUsernameChanged { peer_id: BOB.into(), twitch_username: "tv".into() }, false),
            ("admin", CrdtPayload::StoragePledgeChanged { peer_id: BOB.into(), pledge_bytes: 1 }, true),
            ("alice", CrdtPayload::StoragePledgeChanged { peer_id: BOB.into(), pledge_bytes: 1 }, false),
            // Pins need MANAGE_CHANNELS (moderator lacks it).
            ("admin", CrdtPayload::MessagePinned { channel_id: "c".into(), message_id: "m".into() }, true),
            ("moder", CrdtPayload::MessageUnpinned { channel_id: "c".into(), message_id: "m".into() }, false),
            // Role-permission edits: MANAGE_ROLES + must OUTRANK the target role.
            ("admin", CrdtPayload::RolePermissionsChanged { role: "moderator".into(), permissions: 0 }, true),
            ("admin", CrdtPayload::RolePermissionsChanged { role: "admin".into(), permissions: 0 }, false),
            ("moder", CrdtPayload::RolePermissionsChanged { role: "member".into(), permissions: 0 }, false),
            // Ban / unban / mute / unmute: KICK_MEMBERS (+outrank for targeted ones).
            ("moder", CrdtPayload::MemberBanned { peer_id: BOB.into(), seen: None }, true),
            ("moder", CrdtPayload::MemberBanned { peer_id: "admin".into(), seen: None }, false),
            ("alice", CrdtPayload::MemberBanned { peer_id: BOB.into(), seen: None }, false),
            ("moder", CrdtPayload::MemberUnbanned { peer_id: GONE.into() }, true),
            ("alice", CrdtPayload::MemberUnbanned { peer_id: GONE.into() }, false),
            ("moder", CrdtPayload::MemberUnbanned { peer_id: BOB.into() }, false),
            ("moder", CrdtPayload::MemberMuted { peer_id: BOB.into(), expires_at: u64::MAX }, true),
            ("alice", CrdtPayload::MemberMuted { peer_id: BOB.into(), expires_at: u64::MAX }, false),
            ("moder", CrdtPayload::MemberUnmuted { peer_id: BOB.into() }, true),
            // Channel access / moderation settings: MANAGE_CHANNELS.
            ("admin", CrdtPayload::ChannelVisibilityChanged { channel_id: "c".into(), visibility: "everyone".into() }, true),
            ("alice", CrdtPayload::ChannelPostingChanged { channel_id: "c".into(), posting: "everyone".into() }, false),
            // Public channels are removed: nobody opens one; MANAGE_CHANNELS closes one.
            ("owner", CrdtPayload::ChannelPublicChanged { channel_id: "c".into(), is_public: true }, false),
            ("admin", CrdtPayload::ChannelPublicChanged { channel_id: "c".into(), is_public: false }, true),
            ("moder", CrdtPayload::ChannelPublicChanged { channel_id: "c".into(), is_public: false }, false),
            ("admin", CrdtPayload::ChannelPublicChanged { channel_id: "vc".into(), is_public: false }, false),
            ("admin", CrdtPayload::ChannelPublicChanged { channel_id: "nope".into(), is_public: false }, false),
            ("alice", CrdtPayload::ChannelSlowModeChanged { channel_id: "c".into(), seconds: 5 }, false),
            ("admin", CrdtPayload::ChannelMediaOnlyChanged { channel_id: "c".into(), media_only: true }, true),
            // Text chat in voice rooms (#107): MANAGE_CHANNELS for the server's setting
            // and a channel's override alike, and only "true"/"false" for the setting.
            ("admin", CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::Off }, true),
            ("moder", CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::On }, false),
            ("alice", CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::Server }, false),
            ("admin", CrdtPayload::ChannelVoiceChatChanged { channel_id: "s1-general".into(), mode: VoiceChat::Off }, false),
            ("admin", CrdtPayload::ChannelVoiceChatChanged { channel_id: "ghost".into(), mode: VoiceChat::Off }, false),
            ("admin", CrdtPayload::ServerSettingChanged { key: VOICE_TEXT_CHAT_KEY.into(), value: "false".into() }, true),
            ("admin", CrdtPayload::ServerSettingChanged { key: VOICE_TEXT_CHAT_KEY.into(), value: "off".into() }, false),
            ("moder", CrdtPayload::ServerSettingChanged { key: VOICE_TEXT_CHAT_KEY.into(), value: "false".into() }, false),
            ("alice", CrdtPayload::ServerSettingChanged { key: VOICE_TEXT_CHAT_KEY.into(), value: "true".into() }, false),
            // Labels: create/delete/update need MANAGE_ROLES; assign is
            // self-or-MANAGE_ROLES, and self ONLY for existing cosmetic labels, since
            // access labels gate channels and unknown ids fail closed.
            ("admin", CrdtPayload::LabelCreated { label_id: "l9".into(), name: "L".into(), color: "#fff".into(), access: false }, true),
            ("alice", CrdtPayload::LabelUpdated { label_id: "l1".into(), name: "L".into(), color: "#fff".into(), access: None }, false),
            ("alice", CrdtPayload::LabelDeleted { label_id: "l1".into() }, false),
            ("alice", CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: "alice".into() }, true),
            ("alice", CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: BOB.into() }, false),
            ("alice", CrdtPayload::LabelAssigned { label_id: "lacc".into(), peer_id: "alice".into() }, false),
            ("alice", CrdtPayload::LabelUnassigned { label_id: "lacc".into(), peer_id: "alice".into() }, false),
            ("alice", CrdtPayload::LabelAssigned { label_id: "ghost".into(), peer_id: "alice".into() }, false),
            ("admin", CrdtPayload::LabelAssigned { label_id: "lacc".into(), peer_id: BOB.into() }, true),
            ("admin", CrdtPayload::LabelUnassigned { label_id: "l1".into(), peer_id: BOB.into() }, true),
            // Label gates + grants: MANAGE_CHANNELS.
            ("admin", CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: "c".into(), labels: vec!["lacc".into()] }, true),
            ("alice", CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: "c".into(), labels: vec!["lacc".into()] }, false),
            ("admin", CrdtPayload::ChannelPostingLabelsChanged { channel_id: "c".into(), labels: vec![] }, true),
            ("moder", CrdtPayload::ChannelPostingLabelsChanged { channel_id: "c".into(), labels: vec![] }, false),
            ("admin", CrdtPayload::ChannelGrantSet { channel_id: "c".into(), peer_id: BOB.into(), expires_at: u64::MAX }, true),
            ("alice", CrdtPayload::ChannelGrantSet { channel_id: "c".into(), peer_id: BOB.into(), expires_at: u64::MAX }, false),
            ("admin", CrdtPayload::ChannelGrantRevoked { channel_id: "c".into(), peer_id: BOB.into() }, true),
            ("moder", CrdtPayload::ChannelGrantRevoked { channel_id: "c".into(), peer_id: BOB.into() }, false),
            // Emotes: MANAGE_EMOTES + grammar validation at ingest.
            ("admin", CrdtPayload::EmojiAdded { name: "pog".into(), hash: "a".repeat(64), animated: false }, true),
            ("admin", CrdtPayload::EmojiAdded { name: "Bad Name".into(), hash: "a".repeat(64), animated: false }, false),
            ("admin", CrdtPayload::EmojiAdded { name: "pog".into(), hash: "zz".into(), animated: false }, false),
            ("alice", CrdtPayload::EmojiAdded { name: "pog".into(), hash: "a".repeat(64), animated: false }, false),
            ("admin", CrdtPayload::EmojiRemoved { name: "pog".into() }, true),
            ("alice", CrdtPayload::EmojiRemoved { name: "pog".into() }, false),
            // Stickers: MANAGE_EMOTES + hash, both labels and the token's dimensions.
            ("admin", sticker("a".repeat(64), "wave", "pack", 128), true),
            ("alice", sticker("a".repeat(64), "wave", "pack", 128), false),
            ("admin", sticker("zz".into(), "wave", "pack", 128), false),
            ("admin", sticker("a".repeat(64), "wa\u{7}ve", "pack", 128), false),
            ("admin", sticker("a".repeat(64), "wave", &"p".repeat(33), 128), false),
            ("admin", sticker("a".repeat(64), "wave", "pack", 0), false),
            ("admin", sticker("a".repeat(64), "wave", "pack", 4097), false),
            ("admin", CrdtPayload::StickerAdded {
                hash: "a".repeat(64), name: "wave".into(), pack: "pack".into(), animated: false, w: 64, h: 0,
            }, false),
            ("admin", CrdtPayload::StickerRemoved { hash: "a".repeat(64) }, true),
            ("alice", CrdtPayload::StickerRemoved { hash: "a".repeat(64) }, false),
            // Tombstone: Owner only.
            ("owner", CrdtPayload::ServerDeleted { deleted_at: 1 }, true),
            ("admin", CrdtPayload::ServerDeleted { deleted_at: 1 }, false),
            // ServerCreated on a server that ALREADY has an Owner is refused for
            // everyone, the Owner included: a replayed founding op used to reset the
            // name (E15). Naming the REAL owner does not help a stranger either.
            ("stranger", CrdtPayload::ServerCreated { name: "S".into(), owner_peer_id: "stranger".into(), nonce: String::new(), }, false),
            ("admin", CrdtPayload::ServerCreated { name: "S".into(), owner_peer_id: "admin".into(), nonce: String::new(), }, false),
            ("stranger", CrdtPayload::ServerCreated { name: "S".into(), owner_peer_id: "owner".into(), nonce: String::new(), }, false),
            ("owner", CrdtPayload::ServerCreated { name: "S".into(), owner_peer_id: "owner".into(), nonce: String::new(), }, false),
        ];
        for (author, payload, expect) in cases {
            let op = op_by(&mut s, author, payload);
            assert_eq!(
                s.op_allowed(&op),
                expect,
                "author={author} payload={:?}",
                op.payload
            );
        }

        // Override-awareness: granting MANAGE_CHANNELS to Member via
        // RolePermissionsChanged must open channel ops at ingest too
        // (get_permissions, not default_permissions).
        let grant = s.create_op(CrdtPayload::RolePermissionsChanged {
            role: "member".into(),
            permissions: MemberRole::Member.default_permissions() | Permission::MANAGE_CHANNELS,
        });
        let _ = s.apply_op(&grant);
        let op = op_by(&mut s, "alice", CrdtPayload::ChannelRenamed {
            channel_id: "c1".into(),
            new_name: "renamed".into(),
        });
        assert!(s.op_allowed(&op), "override-granted MANAGE_CHANNELS must pass ingest");

        // ServerCreated on an OWNERLESS state (the join skeleton replaying an
        // op log) is the one shape that founds a server: the author must be
        // the peer it names as owner, and the pin when the invite carried one.
        let mut skeleton = ServerState::skeleton("s2".into());
        let (kp, _, pk) = keys(9);
        skeleton.set_hlc(Hlc::new("seed".into()));
        skeleton.set_signer(kp, pk);
        assert!(skeleton.current_owner().is_none(), "skeleton starts ownerless");
        let founding = op_by(&mut skeleton, "founder", CrdtPayload::ServerCreated {
            name: "S2".into(),
            owner_peer_id: "founder".into(),
            nonce: String::new(),
        });
        assert!(
            skeleton.op_allowed(&founding),
            "an ownerless state must accept a founding op from the peer it names"
        );
        let hijack = op_by(&mut skeleton, "thief", CrdtPayload::ServerCreated {
            name: "S2".into(),
            owner_peer_id: "founder".into(),
            nonce: String::new(),
        });
        assert!(
            !skeleton.op_allowed(&hijack),
            "a founding op must be authored by the owner it names"
        );
        skeleton.owner_pin = Some("founder".into());
        let other = op_by(&mut skeleton, "other", CrdtPayload::ServerCreated {
            name: "S2".into(),
            owner_peer_id: "other".into(),
            nonce: String::new(),
        });
        assert!(!skeleton.op_allowed(&other), "a pinned joiner takes only the pinned owner");
        assert!(skeleton.op_allowed(&founding));
    }

    /// Hostile review (HOL-SEC-260 F1): a grant KEY's holder and device part must each be
    /// of peer id shape, so a mod cannot file keys of ~16 KiB (64 a 1 MiB op) that make the
    /// lock alone outgrow its share. Keys of the widest legal shape keep one change key's
    /// grants within it. A mod's door-less sibling of the tip passes the gate (F2 is the
    /// fold's to bound).
    #[test]
    fn review_a_mods_grant_keys_are_unbounded_in_width() {
        use crate::node::join_lock::{grant_key, mint_owner_base, mint_successor};
        let dev = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
        let moder = keys(5).1;
        let (owner_kp, owner, _) = keys(1);
        let server = "0123456789abcdef0123456789abcdef".to_string();
        let mut s = test_state(server.clone(), "S".into(), owner.clone());
        let op = s.create_op(CrdtPayload::MemberAdded { peer_id: moder.clone(), display_name: "m".into(), follow: None, ask: None });
        let _ = s.apply_op(&op);
        let op = s.create_op(CrdtPayload::RoleChanged { peer_id: moder.clone(), role: MemberRole::Moderator, priority: 3 });
        let _ = s.apply_op(&op);
        let door_of = |lock: &crate::node::join_lock::NewLock| Some(JoinSecret(hex::encode(lock.door.as_slice())));
        let first = mint_owner_base(&server, 1, &owner_kp, None, &dev).unwrap();
        let base = op_by(&mut s, &owner, CrdtPayload::JoinLock { link: first.link.clone(), door: door_of(&first), grants: Default::default() });
        assert!(s.op_allowed(&base));
        let _ = s.apply_op(&base);
        let next = mint_successor(&server, &first.link, &first.change, &moder, &dev).unwrap();
        let moved = op_by(&mut s, &moder, CrdtPayload::JoinLock { link: next.link.clone(), door: door_of(&next), grants: Default::default() });
        assert!(s.op_allowed(&moved), "precondition: the mod moves the lock");
        let _ = s.apply_op(&moved);
        let grant = format!("{}={}", "A".repeat(43), format_args!(".{}", "B".repeat(64)));
        let one = |s: &mut ServerState, key: String| {
            op_by(s, &moder, CrdtPayload::JoinLock { link: next.link.clone(), door: None, grants: std::collections::BTreeMap::from([(key, grant.clone())]) })
        };
        let base58 = |i: usize, len: usize| {
            const B58: &[u8] = b"123456789ABCDEFGHJKLMNPQRSTUVWXYZabcdefghijkmnopqrstuvwxyz";
            let mut id = String::new();
            let mut n = i;
            for _ in 0..4 {
                id.push(B58[n % B58.len()] as char);
                n /= B58.len();
            }
            format!("{id:z<len$}")
        };
        for (what, key) in [
            ("a 16 KB device part", grant_key(&moder, &"x".repeat(16_000))),
            ("a device part past 64", grant_key(&moder, &base58(0, 65))),
            ("a device part under 40", grant_key(&moder, &base58(0, 39))),
            ("a device part with a slash", grant_key(&moder, &format!("{}/{}", base58(0, 40), base58(1, 40)))),
            ("a device part outside base58", grant_key(&moder, &format!("{}0", base58(0, 51)))),
            ("a holder past 64", grant_key(&format!("{moder}{}", "z".repeat(13)), &base58(0, 52))),
        ] {
            let op = one(&mut s, key);
            assert!(!s.op_allowed(&op), "REVIEW: the gate refuses {what}");
        }
        let widest = one(&mut s, grant_key(&moder, &base58(0, 64)));
        assert!(s.op_allowed(&widest), "precondition: the widest legal key passes");
        for batch in 0..32 {
            let grants: std::collections::BTreeMap<String, String> = (0..8)
                .map(|d| (grant_key(&moder, &base58(1_000 + batch * 8 + d, 64)), grant.clone()))
                .collect();
            let op = op_by(&mut s, &moder, CrdtPayload::JoinLock { link: next.link.clone(), door: None, grants });
            assert!(s.op_allowed(&op), "precondition: widest legal keys pass the gate (batch {batch})");
            let _ = s.apply_op(&op);
        }
        let total = serde_json::to_string(&s.join_lock).unwrap().len();
        let sibling = mint_successor(&server, &first.link, &first.change, &moder, &dev).unwrap();
        let sib = op_by(&mut s, &moder, CrdtPayload::JoinLock { link: sibling.link.clone(), door: None, grants: Default::default() });
        assert!(s.op_allowed(&sib), "precondition: a mod's door-less successor passes the gate");
        assert!(total <= 472_000, "REVIEW: one change key's grants alone weigh {total} bytes, past the lock family's 0.45 MiB share");
    }

    /// HOL-SEC-260 F3: a base decides a lock op by the fold's own rules, its author
    /// included: the owner's grant for its own device that the base holds only in the
    /// shared pool (a mod filed it later) still enters the owner pool, so it stays open.
    #[test]
    fn a_base_judges_a_lock_op_by_its_author() {
        use crate::node::join_lock::{grant_key, mint_owner_base};
        let dev = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
        let moder = keys(5).1;
        let (owner_kp, owner, _) = keys(1);
        let server = "0123456789abcdef0123456789abcdef".to_string();
        let mut s = test_state(server.clone(), "S".into(), owner.clone());
        for p in [
            CrdtPayload::MemberAdded { peer_id: moder.clone(), display_name: "m".into(), follow: None, ask: None },
            CrdtPayload::RoleChanged { peer_id: moder.clone(), role: MemberRole::Moderator, priority: 3 },
        ] {
            let op = s.create_op(p);
            let _ = s.apply_op(&op);
        }
        let lock = mint_owner_base(&server, 1, &owner_kp, None, &dev).unwrap();
        let door = Some(JoinSecret(hex::encode(lock.door.as_slice())));
        let first = op_by(&mut s, &owner, CrdtPayload::JoinLock { link: lock.link.clone(), door, grants: Default::default() });
        let _ = s.apply_op(&first);
        let grants = std::collections::BTreeMap::from([(grant_key(&owner, &dev.peer_id()), format!("{}.{}", "A".repeat(44), "B".repeat(64)))]);
        let ours = op_by(&mut s, &owner, CrdtPayload::JoinLock { link: lock.link.clone(), door: None, grants: grants.clone() });
        let theirs = op_by(&mut s, &moder, CrdtPayload::JoinLock { link: lock.link.clone(), door: None, grants });
        let _ = s.apply_op(&theirs);
        // A stamped base judges op by op (an unstamped one decides by `covers` alone).
        s.cp_stamped = true;
        let base = super::super::fold::Base {
            hash: [0; 32],
            hlc: ours.hlc.clone(),
            covers: HlcTimestamp { physical_ms: 0, counter: 0, actor: String::new() },
            generation: 0,
            parent: None,
            writer: None,
            state: std::sync::Arc::new(s),
            floors: Default::default(),
        };
        assert!(base.judge().dominates(&theirs, false), "precondition: the mod's op is the base's");
        assert!(!base.judge().dominates(&ours, false), "the owner's op still fills the owner pool");
    }

    /// HOL-SEC-260 F11: a checkpoint's lock is bounded when the base is adopted, so what
    /// the base decides is what a fold from it changes; a lock its writer left over-full
    /// (grants of a change key no held door names) keeps nothing past the fold's bounds.
    #[test]
    fn an_adopted_bases_lock_is_bounded() {
        let (_, owner, _) = keys(1);
        let server = "0123456789abcdef0123456789abcdef".to_string();
        let mut base = test_state(server.clone(), "S".into(), owner.clone());
        let keys_json: serde_json::Map<String, serde_json::Value> = (0..300).map(|k| (format!("{owner}/d{k:03}"), serde_json::json!(["g"]))).collect();
        base.join_lock = serde_json::from_value(serde_json::json!({ "grants": { "c": keys_json } })).unwrap();
        assert_eq!(base.join_lock.grant_keys("c").count(), 300, "precondition: an over-full lock");
        let over_full = base.join_lock.clone();
        let covers = base.checkpoint_covers();
        let mut s = test_state(server.clone(), "S".into(), owner.clone());
        s.rebase_on(base, &owner, &covers);
        assert_eq!(s.join_lock.grant_keys("c").count(), 0, "a change key no held door names keeps no grant");

        // A legacy state a restart loads is never folded again: it is bounded as it loads.
        let mut legacy = test_state(server, "S".into(), owner);
        legacy.join_lock = over_full;
        assert_eq!(legacy.anchor(), Anchor::Legacy, "precondition: a legacy id");
        let _ = legacy.restore_rows(Vec::new());
        assert_eq!(legacy.join_lock.grant_keys("c").count(), 0, "a loaded legacy state's lock is bounded");
    }

    /// The join lock op: an owner-signed link only from the owner, any other only a
    /// successor its predecessor's change key signed and only from an owner, admin or
    /// mod, a door only its own secret, grants only to owners, admins and mods. A
    /// removal or a demotion makes it due to move; a newer door settles that.
    #[test]
    fn a_join_lock_op_is_judged_by_who_may_move_the_lock() {
        use crate::node::join_lock::{grant_key, mint_owner_base, mint_successor};
        let dev = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[42; 32]);
        let moder = keys(5).1;
        let (owner_kp, owner, _) = keys(1);
        let server = "0123456789abcdef0123456789abcdef".to_string();
        let mut s = test_state(server.clone(), "S".into(), owner.clone());
        for id in [moder.as_str(), "alice", "bob"] {
            let op = s.create_op(CrdtPayload::MemberAdded { peer_id: id.into(), display_name: id.into(), follow: None, ask: None });
            let _ = s.apply_op(&op);
        }
        let op = s.create_op(CrdtPayload::RoleChanged { peer_id: moder.clone(), role: MemberRole::Moderator, priority: 3 });
        let _ = s.apply_op(&op);
        let door_of = |lock: &crate::node::join_lock::NewLock| Some(JoinSecret(hex::encode(lock.door.as_slice())));
        let grant = format!("{}={}", "A".repeat(43), format_args!(".{}", "B".repeat(64)));
        let grants = |to: &str| std::collections::BTreeMap::from([(grant_key(to, &dev.peer_id()), grant.clone())]);
        let master_grant = |to: &str| std::collections::BTreeMap::from([(to.to_string(), grant.clone())]);
        let lock_op = |s: &mut ServerState, author: &str, link: &crate::node::join_lock::LockLink, door, grants| {
            op_by(s, author, CrdtPayload::JoinLock { link: link.clone(), door, grants })
        };

        let first = mint_owner_base(&server, 1, &owner_kp, None, &dev).unwrap();
        let by_mod = lock_op(&mut s, &moder, &first.link, door_of(&first), grants(&moder));
        assert!(!s.op_allowed(&by_mod), "an owner-signed link comes from the owner only");
        let to_master = lock_op(&mut s, &owner, &first.link, door_of(&first), master_grant(&moder));
        assert!(s.op_allowed(&to_master), "before the cut a 0.13 grant sealed to a master is judged as today (section 16)");
        let mut after_cut = s.clone();
        after_cut.cut = true;
        assert!(!after_cut.op_allowed(&to_master), "after the cut a change key is sealed to a device, never a master (R1)");
        let devices = |n: u8| -> std::collections::BTreeMap<String, String> {
            (0..n).map(|i| (grant_key(&moder, &keys(100 + i).1), grant.clone())).collect()
        };
        let eight = lock_op(&mut s, &owner, &first.link, door_of(&first), devices(8));
        assert!(s.op_allowed(&eight), "eight devices of one identity");
        let nine = lock_op(&mut s, &owner, &first.link, door_of(&first), devices(9));
        assert!(!s.op_allowed(&nine), "never a ninth");
        let base = lock_op(&mut s, &owner, &first.link, door_of(&first), grants(&moder));
        assert!(s.op_allowed(&base));
        let _ = s.apply_op(&base);
        assert!(s.join_lock.has_lock());
        assert_eq!(s.join_lock.newest_door().map(|(n, _, _)| n), Some(1));
        assert!(!s.join_lock.rotation_due());

        let next = mint_successor(&server, &first.link, &first.change, &moder, &dev).unwrap();
        let by_member = lock_op(&mut s, "alice", &next.link, door_of(&next), Default::default());
        assert!(!s.op_allowed(&by_member), "a plain member moves nothing");
        let stray = mint_successor(&server, &first.link, &crate::node::sealed_box::new_secret().unwrap(), &moder, &dev);
        assert!(stray.is_none(), "only the change key signs a successor");
        let wrong_door = lock_op(&mut s, &moder, &next.link, door_of(&first), Default::default());
        assert!(!s.op_allowed(&wrong_door), "a door is only its own secret");
        let to_member = lock_op(&mut s, &moder, &next.link, door_of(&next), grants("alice"));
        assert!(!s.op_allowed(&to_member), "the change key goes to owners, admins and mods only");
        let skipped = mint_successor(&server, &next.link, &next.change, &moder, &dev).unwrap();
        let ahead = lock_op(&mut s, &moder, &skipped.link, door_of(&skipped), Default::default());
        assert!(!s.op_allowed(&ahead), "no successor of a lock we do not hold");

        let leave = op_by(&mut s, "bob", CrdtPayload::MemberRemoved { peer_id: "bob".into(), seen: None });
        let _ = s.apply_op(&leave);
        assert!(s.join_lock.rotation_due(), "a leave makes the lock due to move");
        let moved = lock_op(&mut s, &moder, &next.link, door_of(&next), grants(&moder));
        assert!(s.op_allowed(&moved));
        let _ = s.apply_op(&moved);
        assert!(!s.join_lock.rotation_due(), "the newer door settles it");
        assert_eq!(s.join_lock.door_secrets(1).len(), 1, "the older door still opens a request sealed to it");
        assert_eq!(s.join_lock.chain().len(), 2);

        let ban = op_by(&mut s, &owner, CrdtPayload::MemberBanned { peer_id: "alice".into(), seen: None });
        let _ = s.apply_op(&ban);
        assert!(s.join_lock.rotation_due(), "a ban makes it due to move");
        let third = mint_successor(&server, &next.link, &next.change, &moder, &dev).unwrap();
        let settled = lock_op(&mut s, &moder, &third.link, door_of(&third), grants(&moder));
        let _ = s.apply_op(&settled);
        assert!(!s.join_lock.rotation_due());

        // The first join key moves nothing; an invite reset moves the lock.
        let mut reset = s.clone();
        assert!(reset.join_secret.is_none());
        let op = op_by(&mut reset, &owner, CrdtPayload::JoinKeySet { secret: JoinSecret("01".repeat(32)) });
        let _ = reset.apply_op(&op);
        assert!(!reset.join_lock.rotation_due(), "a first join key moves no lock");
        let op = op_by(&mut reset, &owner, CrdtPayload::JoinKeySet { secret: JoinSecret("02".repeat(32)) });
        let _ = reset.apply_op(&op);
        assert!(reset.join_lock.rotation_due(), "an invite reset moves the lock");

        let demote = s.create_op(CrdtPayload::RoleChanged { peer_id: moder.clone(), role: MemberRole::Member, priority: 3 });
        let _ = s.apply_op(&demote);
        assert!(s.join_lock.rotation_due(), "a demoted mod still holds the change key");
        assert!(!format!("{s:?}").contains(&hex::encode(next.door.as_slice())), "no door ever prints");

        let mut rebuilt = ServerState::skeleton(server.clone());
        rebuilt.rebase_on(s.lean_snapshot(), &owner, &demote.hlc);
        assert_eq!(rebuilt.join_lock.chain(), s.join_lock.chain(), "a checkpoint carries the lock");
        assert!(rebuilt.join_lock.rotation_due(), "and that it is due to move");
    }

    #[test]
    fn the_join_key_lands_converges_and_rides_a_checkpoint() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        assert!(s.join_public_text().is_none(), "a server starts with no join key");
        let first = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret("01".repeat(32)) });
        let second = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret("02".repeat(32)) });
        let mut replica = s.clone();
        let _ = s.apply_op(&first);
        let _ = s.apply_op(&second);
        let _ = replica.apply_op(&second);
        let _ = replica.apply_op(&first);
        assert_eq!(s.join_secret().map(|k| *k), Some([2u8; 32]));
        assert_eq!(s.join_public_text(), replica.join_public_text(), "the later key wins in any order");
        assert!(!format!("{s:?}").contains(&"02".repeat(32)), "the secret never prints");
        let retired = |st: &ServerState| st.retired_join_secrets().iter().map(|k| **k).collect::<Vec<_>>();
        assert_eq!(retired(&s), vec![[1u8; 32]], "the reset keeps the old key to refuse its asks with");
        assert_eq!(retired(&replica), retired(&s), "in any order");
        assert!(!format!("{s:?}").contains(&"01".repeat(32)), "a retired secret never prints");

        let mut rebuilt = ServerState::skeleton("s1".into());
        rebuilt.rebase_on(s.lean_snapshot(), "owner", &second.hlc);
        assert_eq!(rebuilt.join_public_text(), s.join_public_text(), "a checkpoint carries the join key");
        assert_eq!(retired(&rebuilt), retired(&s), "and the retired ones");

        // Setting the old key again un-retires it: one key is never both.
        let again = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret("01".repeat(32)) });
        let _ = s.apply_op(&again);
        assert_eq!(s.join_secret().map(|k| *k), Some([1u8; 32]));
        assert_eq!(retired(&s), vec![[2u8; 32]]);
    }

    /// Invite reset: after the owner's new key, an admission whose ask names the retired
    /// key or no key opens no span; one naming the current key does, as do the old key
    /// and a keyless ask before the reset.
    #[test]
    fn an_ask_with_a_reset_link_opens_no_span_after_the_reset() {
        use crate::crdt::operations::JoinAsk;
        let (mut base, _owner) = owned_state("s1", "S", 1);
        let key_text = |b: u8| crate::node::sealed_box::key_to_text(&crate::node::sealed_box::public_of(&[b; 32]));
        let set_key = |s: &mut ServerState, b: u8| {
            let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([b; 32])) });
            let _ = s.apply_op(&op);
            op
        };
        let early_kp = NativeKeypair::from_secret_bytes(&[40; 32]);
        let early = base.create_op(CrdtPayload::MemberAdded {
            peer_id: early_kp.peer_id(), display_name: "e".into(), follow: None,
            ask: JoinAsk::sign_for_invite("s1", 1, &key_text(1), &early_kp),
        });
        assert!(base.op_allowed(&early), "no key in force yet: nothing to compare the ask with");
        set_key(&mut base, 1);
        let before_kp = NativeKeypair::from_secret_bytes(&[41; 32]);
        let before = base.create_op(CrdtPayload::MemberAdded {
            peer_id: before_kp.peer_id(), display_name: "b".into(), follow: None,
            ask: JoinAsk::sign_for_invite("s1", 1, &key_text(1), &before_kp),
        });
        assert!(base.op_allowed(&before), "an ask with the link of its day");
        let _ = base.apply_op(&before);
        let mut s = base.clone();
        set_key(&mut s, 2);
        let admit = |s: &mut ServerState, tag: u8, ask: fn(&str, &NativeKeypair, &str) -> JoinAsk, key: &str| {
            let kp = NativeKeypair::from_secret_bytes(&[tag; 32]);
            let op = s.create_op(CrdtPayload::MemberAdded {
                peer_id: kp.peer_id(), display_name: "m".into(), follow: None, ask: Some(ask("s1", &kp, key)),
            });
            (op, kp.peer_id())
        };
        let keyed: fn(&str, &NativeKeypair, &str) -> JoinAsk = |sid, kp, key| JoinAsk::sign_for_invite(sid, 1, key, kp).unwrap();
        let keyless: fn(&str, &NativeKeypair, &str) -> JoinAsk = |sid, kp, _| JoinAsk::sign(sid, 1, kp);

        let (old_link, _) = admit(&mut s, 42, keyed, &key_text(1));
        assert!(!s.op_allowed(&old_link), "an ask with the reset link");
        let (new_link, _) = admit(&mut s, 43, keyed, &key_text(2));
        assert!(s.op_allowed(&new_link), "an ask with the new link");
        let (older, _) = admit(&mut s, 44, keyless, "");
        assert!(!s.op_allowed(&older), "a keyless ask once a reset is held");
        let (older_before, _) = admit(&mut base, 45, keyless, "");
        assert!(base.op_allowed(&older_before), "a keyless ask before any reset");
        assert!(s.is_member(&before_kp.peer_id()), "a member let in with the old link stays");
    }

    #[test]
    fn canonicalize_folds_device_keyed_member_to_master() {
        // Owner is master-keyed; a joiner was recorded under a DEVICE id (legacy).
        let mut state = test_state("s1".into(), "S".into(), "owner_master".into());

        // Simulate a legacy joiner added under a device id with a Member role.
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "joiner_device".into(),
            display_name: "joiner".into(),
            follow: None,
            ask: None,
        });
        let _ = state.apply_op(&op);
        assert!(state.members.contains_key("joiner_device"));
        assert_eq!(state.members.len(), 2);

        // Resolver: joiner_device → joiner_master; everything else maps to self.
        let resolve = |id: &str| -> String {
            if id == "joiner_device" { "joiner_master".to_string() } else { id.to_string() }
        };
        let changed = state.canonicalize_members(resolve);
        assert!(changed);

        // Device key gone, master key present, owner untouched.
        assert!(!state.members.contains_key("joiner_device"));
        assert!(state.members.contains_key("joiner_master"));
        assert!(state.members.contains_key("owner_master"));
        assert_eq!(state.members.len(), 2);
        assert_eq!(state.get_role("joiner_master"), MemberRole::Member);
        assert_eq!(state.get_role("owner_master"), MemberRole::Owner);

        // Idempotent: a second pass changes nothing.
        assert!(!state.canonicalize_members(|id| id.to_string()));
    }

    #[test]
    fn canonicalize_single_device_is_noop() {
        // Identity resolver (single-device) → no change at all.
        let mut state = test_state("s1".into(), "S".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "bob".into(),
            display_name: "bob".into(),
            follow: None,
            ask: None,
        });
        let _ = state.apply_op(&op);
        assert!(!state.canonicalize_members(|id| id.to_string()));
        assert!(state.members.contains_key("bob"));
        assert!(state.members.contains_key("owner"));
    }

    #[test]
    fn canonicalize_never_overwrites_a_masters_role() {
        // A device-keyed role register was judged against whatever the device id read
        // as when it arrived, so it may only be ADOPTED by a master without a register
        // of its own, never overwrite one (E8), however late it was written.
        let mut state = test_state("s1".into(), "S".into(), "owner".into());

        // master entry as Member.
        let op1 = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "x_master".into(),
            display_name: "x".into(),
            follow: None,
            ask: None,
        });
        let _ = state.apply_op(&op1);

        // device entry, then promote it to Admin.
        let op2 = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "x_device".into(),
            display_name: "x".into(),
            follow: None,
            ask: None,
        });
        let _ = state.apply_op(&op2);
        let op3 = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "x_device".into(),
            role: MemberRole::Admin,
            priority: MemberRole::Owner.priority(),
        });
        let _ = state.apply_op(&op3);

        let resolve = |id: &str| -> String {
            if id == "x_device" { "x_master".to_string() } else { id.to_string() }
        };
        assert!(state.canonicalize_members(resolve));
        assert!(!state.members.contains_key("x_device"));
        assert_eq!(state.get_role("x_master"), MemberRole::Member);
    }

    #[test]
    fn accessors_resolve_device_to_master_via_hook() {
        // The chokepoint: ServerState accessors must collapse a DEVICE id to its master
        // before the keyed lookup. Driven through the real process-global resolver under
        // the shared test lock, since parallel tests mutate the same map.
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update("dev_owner", "owner_master");
        crate::node::resolver::update("dev_bob", "bob_master");
        crate::crdt::set_identity_resolver(crate::node::resolver::resolve);

        let mut state = test_state("s1".into(), "S".into(), "owner_master".into());
        // Add Bob (master-keyed) + promote him to Admin, and ban a third identity.
        let add = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "bob_master".into(), display_name: "bob".into(),
            follow: None,
            ask: None,
        });
        let _ = state.apply_op(&add);
        let role = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "bob_master".into(), role: MemberRole::Admin,
            priority: MemberRole::Owner.priority(),
        });
        let _ = state.apply_op(&role);

        // Lookups by DEVICE id resolve to the master entry.
        assert!(state.is_member("dev_bob"), "device id should resolve to member master");
        assert_eq!(state.get_role("dev_bob"), MemberRole::Admin, "role via device id");
        assert!(state.has_permission("dev_owner", Permission::MANAGE_SERVER), "owner perms via device id");
        // Unknown device (no link) resolves to itself → not a member.
        assert!(!state.is_member("dev_stranger"));

        crate::node::resolver::clear_all();
    }

    #[test]
    fn create_server_has_general_channel_and_owner() {
        let state = test_state(
            "server1".into(),
            "My Server".into(),
            "peer_creator".into(),
        );
        assert_eq!(state.name(), "My Server");
        assert_eq!(state.members.len(), 1);
        assert_eq!(state.channels.len(), 1);
        assert_eq!(state.get_role("peer_creator"), MemberRole::Owner);

        let channels = state.channels_list();
        assert_eq!(channels[0].name, "general");
    }

    #[test]
    fn add_channel_and_member() {
        let mut state = test_state(
            "server1".into(),
            "Test".into(),
            "peer_a".into(),
        );

        let op1 = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-dev".into(),
            name: "dev".into(),
            category: Some("Engineering".into()),
            channel_type: "text".into(),
        });
        state.apply_op(&op1).unwrap();

        let op2 = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "Bob".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op2).unwrap();

        assert_eq!(state.channels.len(), 2); // general + dev
        assert_eq!(state.members.len(), 2); // creator + Bob
        assert_eq!(state.get_role("peer_b"), MemberRole::Member);
    }

    #[test]
    fn duplicate_ops_are_idempotent() {
        let mut state = test_state(
            "server1".into(),
            "Test".into(),
            "peer_a".into(),
        );

        let op = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-1".into(),
            name: "channel-1".into(),
            category: None,
            channel_type: "text".into(),
        });

        state.apply_op(&op).unwrap();
        state.apply_op(&op).unwrap(); // Duplicate
        state.apply_op(&op).unwrap(); // Triple

        assert_eq!(state.channels.len(), 2); // general + channel-1
        assert_eq!(state.op_log.len(), 1); // Only one op stored
    }

    #[test]
    fn concurrent_ops_converge() {
        // Simulate two peers making concurrent changes
        let mut state_a = test_state(
            "server1".into(),
            "Test".into(),
            "peer_a".into(),
        );
        let mut state_b = state_a.clone();
        state_b.set_hlc(Hlc::new("peer_b".into()));

        // A adds member
        let op_a = state_a.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "Bob".into(),
            follow: None,
            ask: None,
        });

        // B adds channel (concurrently, doesn't know about op_a yet)
        let op_b = state_b.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-random".into(),
            name: "random".into(),
            category: None,
            channel_type: "text".into(),
        });

        // Both apply both ops (in different order)
        state_a.apply_op(&op_a).unwrap();
        state_a.apply_op(&op_b).unwrap();

        state_b.apply_op(&op_b).unwrap();
        state_b.apply_op(&op_a).unwrap();

        // Both converge to the same state
        assert_eq!(state_a.channels.len(), state_b.channels.len());
        assert_eq!(state_a.members.len(), state_b.members.len());
    }

    /// Seed a server whose "admin_peer" holds the Admin role, plus an
    /// owner-authored `twitch_verification_enabled=true` op that is NOT yet
    /// applied (tests choose when/where to apply it).
    fn owner_state_with_admin_and_setting() -> (ServerState, CrdtOp) {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let add = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "admin_peer".into(),
            display_name: "A".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&add).unwrap();
        let promote = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "admin_peer".into(),
            role: MemberRole::Admin,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&promote).unwrap();
        let owner_set = state.create_op(CrdtPayload::ServerSettingChanged {
            key: "twitch_verification_enabled".into(),
            value: "true".into(),
        });
        (state, owner_set)
    }

    /// Give a cloned replica its own HLC that has witnessed `seen`, so its
    /// next op is strictly HLC-later (deterministic even when every op in the
    /// test lands in the same millisecond).
    fn rekey_replica(state: &mut ServerState, actor: &str, seen: &HlcTimestamp) {
        let mut hlc = Hlc::new(actor.into());
        hlc.witness(seen);
        state.set_hlc(hlc);
    }

    #[test]
    fn admin_setting_overwrite_lands_after_owner_write() {
        // The live 2026-07-16 bug: the Owner enables a server setting, an
        // Admin holding MANAGE_SERVER flips it OFF, and the flip silently
        // lost the priority-first merge on every replica (including the
        // admin's own) — the toggle "reverted". Pure HLC LWW must land it.
        let (mut owner_state, owner_set) = owner_state_with_admin_and_setting();
        owner_state.apply_op(&owner_set).unwrap();

        let mut admin_state = owner_state.clone();
        rekey_replica(&mut admin_state, "admin_peer", &owner_set.hlc);
        let admin_op = admin_state.create_op(CrdtPayload::ServerSettingChanged {
            key: "twitch_verification_enabled".into(),
            value: "false".into(),
        });

        // Authority: stock Admin now holds MANAGE_SERVER by default, so every
        // ingest accepts the op.
        assert!(owner_state.op_allowed(&admin_op));

        admin_state.apply_op(&admin_op).unwrap();
        assert_eq!(
            admin_state.settings.get("twitch_verification_enabled").unwrap().read(),
            "false",
            "the admin's own replica must reflect the admin's write"
        );

        owner_state.apply_op(&admin_op).unwrap();
        assert_eq!(
            owner_state.settings.get("twitch_verification_enabled").unwrap().read(),
            "false",
            "the owner's replica must accept the admin's later write"
        );
    }

    /// E10 (decision 2c): retention decides what every member's sweep deletes, so only
    /// the Owner writes it, a policy only with a value the app offers, and a reader
    /// treats any other value as "keep".
    #[test]
    fn authz_retention_is_owner_only_and_takes_only_app_values() {
        let (mut state, _) = owner_state_with_admin_and_setting();
        let cases = [
            ("owner", "retention_files", "30d", true),
            ("admin_peer", "retention_files", "30d", false),
            ("owner", "retention_files", "0d", false),
            ("owner", "retention_files", "60d", false),
            ("owner", "retention_messages", "permanent", true),
            ("admin_peer", "retention_messages", "365d", false),
            ("owner", "retention_messages_since", "1790000000", true),
            ("admin_peer", "retention_messages_since", "0", false),
            ("owner", "retention_files_since", "soon", false),
            ("admin_peer", "twitch_verification_enabled", "false", true),
        ];
        for (author, key, value, allowed) in cases {
            let op = op_by(&mut state, author, CrdtPayload::ServerSettingChanged {
                key: key.into(),
                value: value.into(),
            });
            assert_eq!(state.op_allowed(&op), allowed, "{author} sets {key}={value}");
            assert_eq!(state.setting_change_allowed(author, key, value), allowed, "authoring {key}={value}");
        }
        for (policy, days) in [("30d", Some(30)), ("365d", Some(365)), ("permanent", None), ("0d", None), ("1d", None)] {
            assert_eq!(crate::vault::adaptive::parse_retention_days(policy), days, "{policy}");
        }
    }

    #[test]
    fn setting_overwrite_converges_regardless_of_apply_order() {
        let (base, owner_set) = owner_state_with_admin_and_setting();

        let mut admin_replica = base.clone();
        rekey_replica(&mut admin_replica, "admin_peer", &owner_set.hlc);
        let admin_op = admin_replica.create_op(CrdtPayload::ServerSettingChanged {
            key: "twitch_verification_enabled".into(),
            value: "false".into(),
        });

        // Neither op is applied in `base` — replay the pair in both orders
        // on fresh clones.
        let mut forward = base.clone();
        forward.apply_op(&owner_set).unwrap();
        forward.apply_op(&admin_op).unwrap();

        let mut reverse = base.clone();
        reverse.apply_op(&admin_op).unwrap();
        reverse.apply_op(&owner_set).unwrap();

        let f = forward.settings.get("twitch_verification_enabled").unwrap().read();
        let r = reverse.settings.get("twitch_verification_enabled").unwrap().read();
        assert_eq!(f, r, "apply order must not change the converged value");
        assert_eq!(f, "false", "the HLC-later (admin) write wins in both orders");
    }

    #[test]
    fn owner_has_all_permissions() {
        let state = test_state("s1".into(), "Test".into(), "owner".into());
        assert!(state.has_permission("owner", Permission::MANAGE_SERVER));
        assert!(state.has_permission("owner", Permission::MANAGE_CHANNELS));
        assert!(state.has_permission("owner", Permission::MANAGE_ROLES));
        assert!(state.has_permission("owner", Permission::KICK_MEMBERS));
    }

    #[test]
    fn member_has_limited_permissions() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        assert!(!state.has_permission("member", Permission::MANAGE_SERVER));
        assert!(!state.has_permission("member", Permission::MANAGE_CHANNELS));
        assert!(!state.has_permission("member", Permission::MANAGE_ROLES));
        assert!(!state.has_permission("member", Permission::KICK_MEMBERS));
        assert!(state.has_permission("member", Permission::SEND_MESSAGES));
        assert!(state.has_permission("member", Permission::READ_MESSAGES));
    }

    #[test]
    fn role_change_permissions() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "admin".into(),
            display_name: "A".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        // Owner (priority 3) promotes admin — uses author's priority
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "admin".into(),
            role: MemberRole::Admin,
            priority: MemberRole::Owner.priority(), // Author is owner
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        // Owner can change anyone
        assert!(state.can_change_role("owner", "admin", &MemberRole::Member));
        assert!(state.can_change_role("owner", "member", &MemberRole::Admin));

        // Admin can change member to moderator
        assert!(state.can_change_role("admin", "member", &MemberRole::Moderator));
        // Admin cannot promote to admin (same rank)
        assert!(!state.can_change_role("admin", "member", &MemberRole::Admin));
        // Admin cannot change owner
        assert!(!state.can_change_role("admin", "owner", &MemberRole::Member));
        // Member cannot change anyone
        assert!(!state.can_change_role("member", "admin", &MemberRole::Member));
    }

    #[test]
    fn kick_permissions() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "mod".into(),
            display_name: "Mod".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        // Owner (priority 3) promotes moderator — uses author's priority
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "mod".into(),
            role: MemberRole::Moderator,
            priority: MemberRole::Owner.priority(), // Author is owner
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        // Owner can kick anyone
        assert!(state.can_kick("owner", "mod"));
        assert!(state.can_kick("owner", "member"));

        // Moderator can kick members (lower rank)
        assert!(state.can_kick("mod", "member"));
        // Moderator cannot kick owner (higher rank)
        assert!(!state.can_kick("mod", "owner"));
        // Member cannot kick anyone
        assert!(!state.can_kick("member", "mod"));
    }

    #[test]
    fn role_demotion_works() {
        // Regression test: Owner promotes member→admin, then demotes admin→member.
        // The demotion must succeed because the demotion op is HLC-later than
        // the promotion (merge is pure LWW; authority lives in can_change_role).
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "B".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role("peer_b"), MemberRole::Member);

        // Promote to Admin (author=owner, priority=3)
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "peer_b".into(),
            role: MemberRole::Admin,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role("peer_b"), MemberRole::Admin);

        // Demote back to Member (author=owner, priority=3)
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "peer_b".into(),
            role: MemberRole::Member,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role("peer_b"), MemberRole::Member);

        // Promote to Moderator, then demote to Member again
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "peer_b".into(),
            role: MemberRole::Moderator,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role("peer_b"), MemberRole::Moderator);

        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "peer_b".into(),
            role: MemberRole::Member,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role("peer_b"), MemberRole::Member);
    }

    #[test]
    fn moderator_role_hierarchy() {
        assert!(MemberRole::Owner.outranks(&MemberRole::Admin));
        assert!(MemberRole::Admin.outranks(&MemberRole::Moderator));
        assert!(MemberRole::Moderator.outranks(&MemberRole::Member));
        assert!(!MemberRole::Member.outranks(&MemberRole::Moderator));
        assert!(!MemberRole::Moderator.outranks(&MemberRole::Admin));
    }

    #[test]
    fn storage_pledge_set_and_read() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        assert_eq!(state.get_storage_pledge("owner"), 0);
        assert_eq!(state.total_pledged_bytes(), 0);

        let op = state.create_op(CrdtPayload::StoragePledgeChanged {
            peer_id: "owner".into(),
            pledge_bytes: 512 * 1024 * 1024,
        });
        state.apply_op(&op).unwrap();

        assert_eq!(state.get_storage_pledge("owner"), 512 * 1024 * 1024);
        assert_eq!(state.total_pledged_bytes(), 512 * 1024 * 1024);
    }

    /// A member sets its own pledge to any number: the total never wraps.
    #[test]
    fn huge_pledges_add_up_without_wrapping() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        for (peer, pledge_bytes) in [("owner", u64::MAX), ("peer_b", u64::MAX)] {
            if peer != "owner" {
                let op = state.create_op(CrdtPayload::MemberAdded { peer_id: peer.into(), display_name: "m".into(), follow: None, ask: None });
                state.apply_op(&op).unwrap();
            }
            let op = state.create_op(CrdtPayload::StoragePledgeChanged { peer_id: peer.into(), pledge_bytes });
            state.apply_op(&op).unwrap();
        }
        assert_eq!(state.get_storage_pledge("owner"), MAX_STORAGE_PLEDGE);
        assert_eq!(state.total_pledged_bytes(), 2 * MAX_STORAGE_PLEDGE);
        assert_eq!(state.pledges_by_member(), HashMap::from(["owner", "peer_b"].map(|p| (p.to_string(), MAX_STORAGE_PLEDGE))));
        // As many members as it takes for capped pledges to pass what a u64 holds.
        let huge = state.storage_pledges["owner"].clone();
        state.storage_pledges.extend((0..1 << 14).map(|i| (format!("peer-{i}"), huge.clone())));
        assert_eq!(state.total_pledged_bytes(), u64::MAX);
    }

    #[test]
    fn storage_pledge_removed_with_member() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "B".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::StoragePledgeChanged {
            peer_id: "peer_b".into(),
            pledge_bytes: 1024 * 1024 * 1024,
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_storage_pledge("peer_b"), 1024 * 1024 * 1024);

        let op = state.create_op(CrdtPayload::MemberRemoved {
            peer_id: "peer_b".into(),
            seen: None,
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_storage_pledge("peer_b"), 0);
        assert_eq!(state.total_pledged_bytes(), 0);
    }

    #[test]
    fn storage_pledge_serde_default() {
        // Simulate old JSON without storage_pledges field
        let json = r#"{
            "server_id": "s1",
            "name": {"value": "Test", "priority": 3, "hlc": {"physical_ms": 1000, "counter": 0, "actor": "owner"}},
            "channels": {},
            "members": {},
            "roles": {},
            "settings": {},
            "op_log": []
        }"#;
        let state: ServerState = serde_json::from_str(json).unwrap();
        assert!(state.storage_pledges.is_empty());
        assert_eq!(state.get_storage_pledge("anyone"), 0);
        assert_eq!(state.total_pledged_bytes(), 0);
    }

    // --- Labels ---

    #[test]
    fn label_lifecycle_create_update_delete() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        let op = state.create_op(CrdtPayload::LabelCreated {
            label_id: "lbl-1".into(),
            name: "VIP".into(),
            color: "#ff0000".into(),
            access: true,
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.labels.len(), 1);
        assert_eq!(state.labels["lbl-1"].name, "VIP");
        assert!(state.labels["lbl-1"].access);

        // access: None (an old client's update) preserves the stored flag.
        let op = state.create_op(CrdtPayload::LabelUpdated {
            label_id: "lbl-1".into(),
            name: "MVP".into(),
            color: "#00ff00".into(),
            access: None,
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.labels["lbl-1"].name, "MVP");
        assert_eq!(state.labels["lbl-1"].color, "#00ff00");
        assert!(state.labels["lbl-1"].access, "access: None must PRESERVE the flag");

        // access: Some(false) explicitly demotes to cosmetic.
        let op = state.create_op(CrdtPayload::LabelUpdated {
            label_id: "lbl-1".into(),
            name: "MVP".into(),
            color: "#00ff00".into(),
            access: Some(false),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.labels["lbl-1"].access);

        let op = state.create_op(CrdtPayload::LabelDeleted {
            label_id: "lbl-1".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(state.labels.is_empty());
    }

    #[test]
    fn label_assignment_and_unassignment() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        let op = state.create_op(CrdtPayload::LabelCreated {
            label_id: "lbl-1".into(),
            name: "VIP".into(),
            color: "#ff0000".into(),
            access: false,
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::LabelAssigned {
            label_id: "lbl-1".into(),
            peer_id: "owner".into(),
        });
        state.apply_op(&op).unwrap();
        let labels = state.get_member_labels("owner");
        assert_eq!(labels.len(), 1);
        assert_eq!(labels[0].name, "VIP");

        // Duplicate assignment is idempotent
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_member_labels("owner").len(), 1);

        let op = state.create_op(CrdtPayload::LabelUnassigned {
            label_id: "lbl-1".into(),
            peer_id: "owner".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(state.get_member_labels("owner").is_empty());
        // label_assignments entry cleaned up
        assert!(!state.label_assignments.contains_key("owner"));
    }

    #[test]
    fn label_delete_cleans_up_assignments() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        let op = state.create_op(CrdtPayload::LabelCreated {
            label_id: "lbl-1".into(),
            name: "VIP".into(),
            color: "#ff0000".into(),
            access: false,
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::LabelAssigned {
            label_id: "lbl-1".into(),
            peer_id: "owner".into(),
        });
        state.apply_op(&op).unwrap();

        // Delete the label — assignment should be pruned
        let op = state.create_op(CrdtPayload::LabelDeleted {
            label_id: "lbl-1".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(state.get_member_labels("owner").is_empty());
    }

    // --- Label-gated channel access + temporary grants (issue #32) ---

    /// owner + admin + mod + member + vipper (a plain member holding the
    /// access label "vip"), one text channel "ch".
    fn label_gate_fixture() -> ServerState {
        let mut s = test_state("s1".into(), "Test".into(), "owner".into());
        for (id, role) in [
            ("admin", Some(MemberRole::Admin)),
            ("mod", Some(MemberRole::Moderator)),
            ("member", None),
            ("vipper", None),
        ] {
            let op = s.create_op(CrdtPayload::MemberAdded {
                peer_id: id.into(),
                display_name: id.into(),
                follow: None,
                ask: None,
            });
            s.apply_op(&op).unwrap();
            if let Some(r) = role {
                let op = s.create_op(CrdtPayload::RoleChanged {
                    peer_id: id.into(),
                    role: r,
                    priority: MemberRole::Owner.priority(),
                });
                s.apply_op(&op).unwrap();
            }
        }
        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch".into(),
            name: "ch".into(),
            category: None,
            channel_type: "text".into(),
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::LabelCreated {
            label_id: "vip".into(),
            name: "VIP".into(),
            color: "#fff".into(),
            access: true,
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::LabelAssigned {
            label_id: "vip".into(),
            peer_id: "vipper".into(),
        });
        s.apply_op(&op).unwrap();
        s
    }

    /// Channel backfill is written into OUR history, so it comes only from a
    /// current member who can read that channel (audit decision 2, candidate C3).
    #[test]
    fn authz_channel_backfill_only_from_a_member_who_can_read_it() {
        let _g = crate::node::resolver::test_lock();
        let allowed = crate::node::sync_handler::page_sender_allowed;
        let mut s = label_gate_fixture();
        assert!(allowed(Some(&s), "member", "ch"));
        assert!(!allowed(Some(&s), "stranger", "ch"));
        assert!(!allowed(None, "member", "ch"), "a server we do not hold");
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert!(!allowed(Some(&s), "member", "ch"), "a member who cannot see the channel");
        assert!(allowed(Some(&s), "vipper", "ch"));
    }

    /// HOL-SEC-089, held commits and Welcomes: the sync requests they trigger name what
    /// we hold, so they go to the device of the leaf that made them when it speaks for
    /// a member, else to a member that delivered them, never to a stranger.
    #[test]
    fn authz_mls_syncs_ask_only_a_member_device() {
        use crate::node::resolver;
        let _g = resolver::test_lock();
        resolver::clear_for_test();
        let partner = |leaf: Option<&crate::crypto::LeafIdentity>, sender: Option<&str>| {
            crate::node::crypto_handler::mls_sync_partner(Some(&label_gate_fixture()), leaf, sender)
                .map(|(device, master)| (device.to_string(), master))
        };
        let leaf = |device: &str, master: &str| crate::crypto::LeafIdentity { device: device.into(), master: master.into() };
        let pair = |device: &str, master: &str| Some((device.to_string(), master.to_string()));
        let (members, strangers) = (leaf("member-dev", "member"), leaf("stranger-dev", "stranger"));

        assert_eq!(partner(Some(&members), Some("relay")), pair("member-dev", "member"), "the leaf, by its certificate, never the re-sealer");
        assert_eq!(partner(Some(&strangers), Some("vipper")), pair("vipper", "vipper"), "a leaf we do not count: the member that delivered it");
        assert_eq!(partner(Some(&strangers), Some("relay")), None, "nobody outside the server");
        assert_eq!(partner(None, Some("relay")), None);
        assert_eq!(partner(Some(&members), None), pair("member-dev", "member"));
        assert_eq!(crate::node::crypto_handler::mls_sync_partner(None, Some(&members), Some("member")), None, "a server we do not hold");

        resolver::note_roster("member");
        assert_eq!(partner(Some(&members), Some("vipper")), pair("vipper", "vipper"), "a device the member's roster does not count");
        resolver::update_many("member", ["member-dev"]);
        assert_eq!(partner(Some(&members), Some("relay")), pair("member-dev", "member"));
        resolver::mark_revoked(&["member-dev".to_string()]);
        assert_eq!(partner(Some(&members), Some("relay")), None, "a removed device a stranger delivered");
        resolver::mark_revoked(&["vipper".to_string()]);
        assert_eq!(partner(Some(&strangers), Some("vipper")), None, "a removed device that delivered it");
        resolver::clear_for_test();
    }

    /// Stored channel content is served only to a current member who can see the
    /// channel; an unknown peer's role resolves to plain Member, so membership is the
    /// first rung, and a public flag an old client left set opens nothing.
    #[test]
    fn authz_channel_served_only_to_a_member_who_can_read_it() {
        let _g = crate::node::resolver::test_lock();
        let readable = crate::node::crypto_handler::channel_readable_by;
        let mut s = label_gate_fixture();
        assert!(readable(&s, "member", "ch"));
        assert!(!readable(&s, "stranger", "ch"), "an Everyone channel that is not public");
        s.channels.get_mut("ch").unwrap().is_public = true;
        assert!(!readable(&s, "stranger", "ch"), "a channel left flagged public");
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert!(!readable(&s, "member", "ch"), "a member who cannot see the channel");
        assert!(readable(&s, "vipper", "ch"));
    }

    /// C10: typing and unread hints come only from someone who may post in the
    /// channel, about a channel we can see ourselves.
    #[test]
    fn authz_channel_signals_only_from_a_poster_about_a_channel_we_see() {
        let _g = crate::node::resolver::test_lock();
        let ok = |s: &ServerState, sender: &str, local: &str| {
            crate::node::message_ops::channel_signal_accepted(s, sender, local, "ch", 1_000)
        };
        let mut s = label_gate_fixture();
        assert!(ok(&s, "member", "admin"));
        assert!(!ok(&s, "stranger", "admin"), "a non-member");
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert!(!ok(&s, "member", "admin"), "a sender who cannot see the channel");
        assert!(ok(&s, "vipper", "admin"));
        assert!(!ok(&s, "vipper", "member"), "a channel we cannot see");
    }

    /// C12: a seat in a voice channel, and with it the dial, only for a member who
    /// can see that channel.
    #[test]
    fn authz_voice_seat_only_for_a_member_who_can_see_the_channel() {
        let _g = crate::node::resolver::test_lock();
        let refusal = crate::node::voice_handler::voice_join_refusal;
        let mut s = label_gate_fixture();
        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "vc".into(),
            name: "vc".into(),
            category: None,
            channel_type: "voice".into(),
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "vc".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert_eq!(refusal(Some(&s), "vipper", "vc"), None);
        assert_eq!(refusal(Some(&s), "member", "vc"), Some("cannot see the channel"));
        assert_eq!(refusal(Some(&s), "stranger", "vc"), Some("not a member"));
        assert_eq!(refusal(Some(&s), "vipper", "ch"), Some("not a voice channel"));
        assert!(refusal(None, "vipper", "vc").is_some());
    }

    /// C-MEDIA-01: the seats a sweep takes back from a server's voice call: a member who
    /// lost sight of the channel, a non-member, a device its roster dropped while its link
    /// still resolves; never a seat that qualifies, ours, or a meeting's.
    #[test]
    fn authz_a_voice_seat_is_judged_again_after_it_was_granted() {
        let _g = crate::node::resolver::test_lock();
        let mut s = label_gate_fixture();
        for payload in [
            CrdtPayload::ChannelAdded { channel_id: "vc".into(), name: "vc".into(), category: None, channel_type: "voice".into() },
            CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: "vc".into(), labels: vec!["vip".into()] },
        ] {
            let op = s.create_op(payload);
            s.apply_op(&op).unwrap();
        }
        let seated = |devices: &[&str]| devices.iter().map(|d| d.to_string()).collect::<std::collections::HashSet<_>>();
        let participants = std::collections::HashMap::from([
            ("s1:vc".to_string(), seated(&["vipper", "member", "stranger", "vipper-phone", "owner"])),
            ("conf:abc:main".to_string(), seated(&["stranger"])),
        ]);
        let states = std::collections::HashMap::from([("s1".to_string(), s)]);
        let phone = ["vipper-phone".to_string()];
        crate::node::resolver::update("vipper-phone", "vipper");
        crate::node::resolver::mark_revoked(&phone);
        let mut gone: Vec<(String, String, String, &str)> =
            crate::node::voice_handler::unqualified_seats(&states, &participants, "owner", "owner");
        crate::node::resolver::unmark_revoked(&phone);
        crate::node::resolver::forget("vipper-phone");
        gone.sort();
        let seat = |device: &str, reason| ("s1".to_string(), "vc".to_string(), device.to_string(), reason);
        assert_eq!(
            gone,
            vec![
                seat("member", "cannot see the channel"),
                seat("stranger", "not a member"),
                seat("vipper-phone", "a device its roster does not count"),
            ],
        );
    }

    #[test]
    fn label_gate_replaces_visibility_tier() {
        let mut s = label_gate_fixture();
        // Gate on VIP while the tier stays Everyone — the gate must REPLACE
        // the ladder, not AND with it.
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        let now = 1_000u64;
        assert!(!s.can_see_channel_at("member", "ch", now));
        assert!(
            !s.can_see_channel_at("mod", "ch", now),
            "moderators have NO implicit access to label-gated channels"
        );
        assert!(s.can_see_channel_at("admin", "ch", now), "Admin+ implicit");
        assert!(s.can_see_channel_at("owner", "ch", now));
        assert!(s.can_see_channel_at("vipper", "ch", now), "label holder sees");
        // A label-gated channel is cryptographically isolated.
        assert!(s.channel_uses_subgroup("ch"));
        assert!(s.subgroup_channel_ids().contains(&"ch".to_string()));
        // Clearing the gate reverts to the tier ladder.
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec![],
        });
        s.apply_op(&op).unwrap();
        assert!(s.can_see_channel_at("member", "ch", now));
        assert!(!s.channel_uses_subgroup("ch"));
    }

    #[test]
    fn label_gate_posting() {
        let mut s = label_gate_fixture();
        let op = s.create_op(CrdtPayload::ChannelPostingLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        let now = 1_000u64;
        assert!(!s.can_post_in_channel_at("member", "ch", now));
        assert!(!s.can_post_in_channel_at("mod", "ch", now));
        assert!(s.can_post_in_channel_at("admin", "ch", now));
        assert!(s.can_post_in_channel_at("vipper", "ch", now));
        // Posting gate does not affect visibility or subgrouping.
        assert!(s.can_see_channel_at("member", "ch", now));
        assert!(!s.channel_uses_subgroup("ch"));
        // Ungated Everyone posting still requires the SEND_MESSAGES bit.
        let op = s.create_op(CrdtPayload::ChannelPostingLabelsChanged {
            channel_id: "ch".into(),
            labels: vec![],
        });
        s.apply_op(&op).unwrap();
        assert!(s.can_post_in_channel_at("member", "ch", now));
        let op = s.create_op(CrdtPayload::RolePermissionsChanged {
            role: "member".into(),
            permissions: 0,
        });
        s.apply_op(&op).unwrap();
        assert!(!s.can_post_in_channel_at("member", "ch", now));
    }

    #[test]
    fn label_deleted_while_gating_fails_closed() {
        let mut s = label_gate_fixture();
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert!(s.can_see_channel_at("vipper", "ch", 1_000));
        // Deleting the label strips assignments → the dangling gate id can
        // never match again: LOCKOUT (fail-closed), not fail-open.
        let op = s.create_op(CrdtPayload::LabelDeleted { label_id: "vip".into() });
        s.apply_op(&op).unwrap();
        assert!(!s.can_see_channel_at("vipper", "ch", 1_000));
        assert!(s.can_see_channel_at("admin", "ch", 1_000));
        assert!(
            s.channels["ch"].visibility_labels.contains(&"vip".to_string()),
            "dangling gate id stays until an admin rewrites the list"
        );
        assert!(s.channel_uses_subgroup("ch"));
    }

    /// HOL-SEC-275 (write layer): after its delete, a label's id is assignable by nobody,
    /// MANAGE_ROLES included, while the same assign BEFORE the delete was legit at its
    /// point. A label made again under the id takes assignments again.
    #[test]
    fn hs275_a_deleted_label_cannot_be_assigned() {
        let mut s = label_gate_fixture();
        let assign = |s: &mut ServerState| {
            op_by(s, "admin", CrdtPayload::LabelAssigned { label_id: "vip".into(), peer_id: "member".into() })
        };
        let before = assign(&mut s);
        assert!(s.op_allowed(&before), "precondition: the label exists, the admin may assign it");
        let op = s.create_op(CrdtPayload::LabelDeleted { label_id: "vip".into() });
        s.apply_op(&op).unwrap();
        let after = assign(&mut s);
        assert!(!s.op_allowed(&after), "an assign of a deleted label's id must be refused");
        let op = s.create_op(CrdtPayload::LabelCreated {
            label_id: "vip".into(), name: "VIP".into(), color: "#fff".into(), access: true,
        });
        s.apply_op(&op).unwrap();
        let again = assign(&mut s);
        assert!(s.op_allowed(&again), "a label made again takes assignments again");
    }

    /// HOL-SEC-275 (read layer): an assignment of a deleted label that reached the state
    /// anyway (an older member's fold, a checkpoint) opens no gate on either axis, and so
    /// no restricted channel's subgroup or backfill.
    #[test]
    fn hs275_a_dead_label_assignment_opens_no_gate() {
        let mut s = label_gate_fixture();
        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::ChannelPostingLabelsChanged {
            channel_id: "ch".into(),
            labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::LabelDeleted { label_id: "vip".into() });
        s.apply_op(&op).unwrap();
        // Written past op_allowed, as an older member's fold still does.
        let op = op_by(&mut s, "admin", CrdtPayload::LabelAssigned { label_id: "vip".into(), peer_id: "member".into() });
        s.apply_op(&op).unwrap();
        assert!(
            s.label_assignments.get("member").is_some_and(|l| l.contains(&"vip".to_string())),
            "precondition: the dead assignment is held"
        );
        assert!(!s.can_see_channel_at("member", "ch", 1_000), "a deleted label must not open the channel");
        assert!(!s.can_post_in_channel_at("member", "ch", 1_000), "nor let its holder post");
        let _g = crate::node::resolver::test_lock();
        assert!(
            !crate::node::crypto_handler::channel_readable_by(&s, "member", "ch"),
            "nor serve it the channel's history"
        );
        assert!(s.can_see_channel_at("admin", "ch", 1_000), "the gate still admits Admin+");
    }

    /// An op by `tag`'s identity at an exact clock, signed like any real one.
    fn hs275_op_at(tag: u8, sid: &str, ms: u64, payload: CrdtPayload) -> CrdtOp {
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

    fn hs275_id(tag: u8) -> String {
        keys(tag).1
    }

    fn hs275_holds(s: &ServerState, tag: u8) -> bool {
        s.label_assignments.get(&hs275_id(tag)).is_some_and(|l| l.iter().any(|i| i == "l1"))
    }

    fn hs275_create(sid: &str, ms: u64) -> CrdtOp {
        hs275_op_at(2, sid, ms, CrdtPayload::LabelCreated {
            label_id: "l1".into(), name: "VIP".into(), color: "#fff".into(), access: true,
        })
    }

    /// Owner 1, admin 2 (MANAGE_ROLES via Admin), member 4, an access label `l1` gating
    /// the general channel, on a LEGACY replica (ops apply in arrival order).
    /// Returns (state, channel, t).
    fn hs275_gated_legacy() -> (ServerState, String, u64) {
        let (mut s, _o) = owned_state("s-legacy", "Old", 1);
        let sid = s.server_id.clone();
        let ch = format!("{}-general", &sid[..8]);
        let t = crate::crdt::hlc::wall_clock_ms() + 1_000;
        let add = |tag: u8| {
            let ask = crate::crdt::operations::JoinAsk::sign(&sid, 1, &keys(tag).0);
            CrdtPayload::MemberAdded { peer_id: hs275_id(tag), display_name: "m".into(), follow: None, ask: Some(ask) }
        };
        s.ingest_remote(&[
            hs275_op_at(1, &sid, t + 1, add(2)),
            hs275_op_at(1, &sid, t + 2, CrdtPayload::RoleChanged { peer_id: hs275_id(2), role: MemberRole::Admin, priority: 3 }),
            hs275_op_at(1, &sid, t + 3, add(4)),
            hs275_op_at(1, &sid, t + 4, CrdtPayload::LabelCreated { label_id: "l1".into(), name: "VIP".into(), color: "#fff".into(), access: true }),
            hs275_op_at(1, &sid, t + 5, CrdtPayload::ChannelVisibilityLabelsChanged { channel_id: ch.clone(), labels: vec!["l1".into()] }),
        ]);
        assert_eq!(s.anchor(), Anchor::Legacy, "precondition: a legacy replica (arrival order)");
        assert!(s.is_member(&hs275_id(4)) && s.labels.contains_key("l1"), "precondition: member and label");
        assert!(!s.can_see_channel_at(&hs275_id(4), &ch, t), "precondition: the gate closes the channel to the member");
        (s, ch, t)
    }

    /// HOL-SEC-275 F1 (second review): two legacy replicas hear the admin's post-delete
    /// assign in the two arrival orders. One keeps it in `label_assignments` (the delete's
    /// strip cannot pass the assign's later stamp). Creating the id again must not revive
    /// it there: a label made again takes only assignments dated after it, so both
    /// replicas agree nobody new reads the channel.
    #[test]
    fn review2_a_dead_assignment_a_re_creation_revives_diverges_legacy_replicas() {
        let _g = crate::node::resolver::test_lock();
        let (mut x, ch, t) = hs275_gated_legacy();
        let mut y = x.clone();
        y.set_hlc(Hlc::new(hs275_id(9)));
        let sid = x.server_id.clone();
        let del = hs275_op_at(1, &sid, t + 10, CrdtPayload::LabelDeleted { label_id: "l1".into() });
        let dead = hs275_op_at(2, &sid, t + 11, CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: hs275_id(4) });
        x.ingest_remote(std::slice::from_ref(&dead));
        x.ingest_remote(std::slice::from_ref(&del));
        y.ingest_remote(std::slice::from_ref(&del));
        y.ingest_remote(std::slice::from_ref(&dead));
        for (who, s) in [("x", &x), ("y", &y)] {
            assert!(!s.can_see_channel_at(&hs275_id(4), &ch, t + 12), "{who}: a dead label opened the channel");
        }
        assert!(hs275_holds(&x, 4), "precondition: x holds the dead assignment past the delete");

        // The id made again later; nobody assigns it after this.
        let again = hs275_create(&sid, t + 20);
        x.ingest_remote(std::slice::from_ref(&again));
        y.ingest_remote(std::slice::from_ref(&again));
        let x_sees = x.can_see_channel_at(&hs275_id(4), &ch, t + 21);
        let y_sees = y.can_see_channel_at(&hs275_id(4), &ch, t + 21);
        assert_eq!(x_sees, y_sees, "legacy replicas diverge on who reads the channel after the id is made again");
        assert!(!x_sees, "a re-created label revived an assignment signed before it was made again");
        assert!(!hs275_holds(&x, 4) && !hs275_holds(&y, 4), "the re-creation strips the dead assignment");
    }

    /// HOL-SEC-275 F1 (second review): the same dead assignment rides an UPDATED owner's
    /// checkpoint into every anchored replica built from it; creating the id again must
    /// not open the channel there.
    #[test]
    fn review2_a_checkpoint_carries_a_dead_assignment_a_re_creation_revives() {
        let _g = crate::node::resolver::test_lock();
        let (mut owner, ch, t) = hs275_gated_legacy();
        let sid = owner.server_id.clone();
        let o = hs275_id(1);
        let del = hs275_op_at(1, &sid, t + 10, CrdtPayload::LabelDeleted { label_id: "l1".into() });
        let dead = hs275_op_at(2, &sid, t + 11, CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: hs275_id(4) });
        owner.ingest_remote(std::slice::from_ref(&dead));
        owner.ingest_remote(std::slice::from_ref(&del));
        assert!(hs275_holds(&owner, 4), "precondition: the owner holds the dead assignment");
        let now = crate::crdt::hlc::wall_clock_ms();
        let json = owner.checkpoint_json(&o, &[], now).expect("checkpoint json");
        let covers = owner.checkpoint_covers();
        let cp = owner.author_checked(CrdtPayload::ServerCheckpoint { state: json, covers }).expect("checkpoint");
        let (kp, me, pk) = keys(9);
        let mut m = ServerState::skeleton(sid.clone());
        m.set_hlc(Hlc::new(me));
        m.set_signer(kp, pk);
        m.ingest_remote(std::slice::from_ref(&cp));
        assert_eq!(m.anchor(), Anchor::Checkpoint, "precondition: the member is anchored on the checkpoint");
        assert!(hs275_holds(&m, 4), "precondition: the checkpoint carries the dead assignment");
        assert!(!m.can_see_channel_at(&hs275_id(4), &ch, t + 12), "the read layer: a dead label opens nothing");
        let again = hs275_create(&sid, cp.hlc.physical_ms + 5);
        m.ingest_remote(std::slice::from_ref(&again));
        assert!(m.labels.contains_key("l1"), "precondition: the label is made again");
        assert!(
            !m.can_see_channel_at(&hs275_id(4), &ch, cp.hlc.physical_ms + 6),
            "a re-created label revived an assignment the checkpoint carried from before it was made again"
        );
    }

    /// HOL-SEC-275 F1: an assignment dated AFTER a re-creation that is itself dated after
    /// the delete is live in HLC order, so every legacy arrival order keeps it (the strip
    /// reaches only assignments dated before the create).
    #[test]
    fn hs275_a_create_between_the_delete_and_an_assignment_keeps_it_in_every_order() {
        let _g = crate::node::resolver::test_lock();
        let (base, ch, t) = hs275_gated_legacy();
        let sid = base.server_id.clone();
        let del = hs275_op_at(1, &sid, t + 10, CrdtPayload::LabelDeleted { label_id: "l1".into() });
        let again = hs275_create(&sid, t + 11);
        let assign = hs275_op_at(2, &sid, t + 12, CrdtPayload::LabelAssigned { label_id: "l1".into(), peer_id: hs275_id(4) });
        let ops = [del, again, assign];
        for order in [[0, 1, 2], [0, 2, 1], [1, 0, 2], [1, 2, 0], [2, 0, 1], [2, 1, 0]] {
            let mut s = base.clone();
            for i in order {
                s.ingest_remote(std::slice::from_ref(&ops[i]));
            }
            assert!(s.labels.contains_key("l1"), "{order:?}: the create dated after the delete stands");
            assert!(hs275_holds(&s, 4), "{order:?}: the assignment dated after the create is kept");
            assert!(s.can_see_channel_at(&hs275_id(4), &ch, t + 13), "{order:?}: and opens the channel");
        }
    }

    #[test]
    fn channel_grant_lifecycle() {
        let mut s = label_gate_fixture();
        // Restrict the channel to Admin+ so only the grant can admit "member".
        let op = s.create_op(CrdtPayload::ChannelVisibilityChanged {
            channel_id: "ch".into(),
            visibility: "admin".into(),
        });
        s.apply_op(&op).unwrap();
        assert!(!s.can_see_channel_at("member", "ch", 1_000));

        // Timed grant: visible (and postable) before expiry, denied after —
        // with NO revoke op (lazy expiry, mirroring mutes).
        let op = s.create_op(CrdtPayload::ChannelGrantSet {
            channel_id: "ch".into(),
            peer_id: "member".into(),
            expires_at: 5_000,
        });
        s.apply_op(&op).unwrap();
        assert!(s.can_see_channel_at("member", "ch", 4_999));
        assert!(s.can_post_in_channel_at("member", "ch", 4_999));
        assert!(s.has_channel_grant("member", "ch", 4_999));
        assert!(!s.can_see_channel_at("member", "ch", 5_000));
        assert!(!s.has_channel_grant("member", "ch", 5_000));
        // Expired rows linger but the list reader filters them.
        assert!(s.channel_grants_list("ch", 5_000).is_empty());
        assert_eq!(s.channel_grants_list("ch", 4_999).len(), 1);

        // A newer grant wins LWW regardless of apply order.
        let mut b = s.clone();
        let set_short = s.create_op(CrdtPayload::ChannelGrantSet {
            channel_id: "ch".into(),
            peer_id: "member".into(),
            expires_at: 6_000,
        });
        let set_long = s.create_op(CrdtPayload::ChannelGrantSet {
            channel_id: "ch".into(),
            peer_id: "member".into(),
            expires_at: u64::MAX,
        });
        s.apply_op(&set_short).unwrap();
        s.apply_op(&set_long).unwrap();
        b.apply_op(&set_long).unwrap();
        b.apply_op(&set_short).unwrap();
        assert!(s.can_see_channel_at("member", "ch", u64::MAX - 1), "permanent grant");
        assert!(b.can_see_channel_at("member", "ch", u64::MAX - 1), "same result in reverse order");

        // Revoke keeps the row as a tombstone a late, older grant must find.
        let op = s.create_op(CrdtPayload::ChannelGrantRevoked {
            channel_id: "ch".into(),
            peer_id: "member".into(),
        });
        s.apply_op(&op).unwrap();
        assert!(!s.can_see_channel_at("member", "ch", 1_000));
        assert!(s.channel_grants_list("ch", 0).is_empty());
    }

    // --- Bans ---

    #[test]
    fn ban_removes_member_and_associated_data() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "bad_peer".into(),
            display_name: "Bad".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        // Give them a nickname and storage pledge first
        let op = state.create_op(CrdtPayload::NicknameChanged {
            peer_id: "bad_peer".into(),
            nickname: "Trouble".into(),
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::StoragePledgeChanged {
            peer_id: "bad_peer".into(),
            pledge_bytes: 1024,
        });
        state.apply_op(&op).unwrap();

        // Ban them
        let op = state.create_op(CrdtPayload::MemberBanned {
            peer_id: "bad_peer".into(),
            seen: None,
        });
        state.apply_op(&op).unwrap();

        assert!(state.is_banned("bad_peer"));
        assert!(!state.members.contains_key("bad_peer"));
        assert!(!state.roles.contains_key("bad_peer"));
        assert!(!state.nicknames.contains_key("bad_peer"));
        assert!(!state.storage_pledges.contains_key("bad_peer"));
        assert!(state.banned_list().contains(&"bad_peer".to_string()));
    }

    #[test]
    fn unban_allows_rejoin() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "B".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::MemberBanned {
            peer_id: "peer_b".into(),
            seen: None,
        });
        state.apply_op(&op).unwrap();
        assert!(state.is_banned("peer_b"));

        let op = state.create_op(CrdtPayload::MemberUnbanned {
            peer_id: "peer_b".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.is_banned("peer_b"));
        // Unbanned members are pruned from banned_members map
        assert!(state.banned_list().is_empty());
    }

    #[test]
    fn is_banned_defaults_false() {
        let state = test_state("s1".into(), "Test".into(), "owner".into());
        assert!(!state.is_banned("nonexistent"));
    }

    // --- Channel visibility / posting ---

    #[test]
    fn channel_visibility_restricts_access() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-secret".into(),
            name: "secret".into(),
            category: None,
            channel_type: "text".into(),
        });
        state.apply_op(&op).unwrap();

        // Add a regular member and a moderator
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "mod".into(),
            display_name: "Mod".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: "mod".into(),
            role: MemberRole::Moderator,
            priority: MemberRole::Owner.priority(),
        });
        state.apply_op(&op).unwrap();

        // Everyone can see it by default
        assert!(state.can_see_channel("member", "ch-secret"));

        // Restrict to moderator+
        let op = state.create_op(CrdtPayload::ChannelVisibilityChanged {
            channel_id: "ch-secret".into(),
            visibility: "moderator".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.can_see_channel("member", "ch-secret"));
        assert!(state.can_see_channel("mod", "ch-secret"));
        assert!(state.can_see_channel("owner", "ch-secret"));

        // Restrict to admin+
        let op = state.create_op(CrdtPayload::ChannelVisibilityChanged {
            channel_id: "ch-secret".into(),
            visibility: "admin".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.can_see_channel("member", "ch-secret"));
        assert!(!state.can_see_channel("mod", "ch-secret"));
        assert!(state.can_see_channel("owner", "ch-secret")); // owner always sees
    }

    #[test]
    fn channel_posting_restricts_sending() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-announce".into(),
            name: "announcements".into(),
            category: None,
            channel_type: "text".into(),
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        // Everyone can post by default
        assert!(state.can_post_in_channel("member", "ch-announce"));

        // Restrict to admin+
        let op = state.create_op(CrdtPayload::ChannelPostingChanged {
            channel_id: "ch-announce".into(),
            posting: "admin".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.can_post_in_channel("member", "ch-announce"));
        assert!(state.can_post_in_channel("owner", "ch-announce"));
    }

    /// REVIEW (t7-pubch, finding 1): a channel a 0.14 replica holds as public stays
    /// public for every 0.14 member after the upgrade unless a new admin can author the
    /// closing op or the new owner's checkpoint drops the old flag.
    #[test]
    fn review_t7_a_new_owner_can_close_a_channel_old_clients_still_serve_as_public() {
        let (mut s, owner) = crate::crdt::testkeys::owned_state("s-pub", "P", 41);
        let ch = s.channels.keys().next().unwrap().clone();
        // As the 0.14 fold left it, before the update.
        s.channels.get_mut(&ch).unwrap().is_public = true;
        let closed = s.author_checked(CrdtPayload::ChannelPublicChanged { channel_id: ch.clone(), is_public: false }).is_some();
        let json = s.checkpoint_json(&owner, &[], crate::crdt::hlc::wall_clock_ms()).unwrap();
        let carried: ServerState = serde_json::from_str(&json).unwrap();
        assert!(
            closed || !carried.channels[&ch].is_public,
            "no way to close the channel for 0.14 members: closing op authored={closed}, checkpoint is_public={}",
            carried.channels[&ch].is_public,
        );
    }

    /// Public channels are removed (0.14.4): no fold admits opening one, the owner's own
    /// op included, and one applied anyway changes nothing; the close a 0.14 replica
    /// still needs is admitted and clears the flag as 0.14 applies it.
    #[test]
    fn t7_a_public_flag_op_changes_nothing() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let general_id = state.channels.keys().next().unwrap().clone();
        let open = state.create_op(CrdtPayload::ChannelPublicChanged { channel_id: general_id.clone(), is_public: true });
        assert!(!state.op_allowed(&open), "the owner may open a public channel");
        state.apply_op(&open).unwrap();
        assert!(!state.channels[&general_id].is_public, "an applied opening op set the flag");
        // As the 0.14 fold left it.
        state.channels.get_mut(&general_id).unwrap().is_public = true;
        let close = state.author_checked(CrdtPayload::ChannelPublicChanged { channel_id: general_id.clone(), is_public: false });
        assert!(close.is_some(), "the owner may not close a channel 0.14 replicas hold as public");
        assert!(!state.channels[&general_id].is_public, "the close left the flag on");
        assert!(close.as_ref().is_some_and(|c| state.op_log.iter().any(|o| o.author == c.author && o.hlc == c.hlc)), "the close is not in the log the replicas are served");
    }

    #[test]
    fn can_see_nonexistent_channel_returns_false() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        // Non-owner gets false for a channel that doesn't exist
        assert!(!state.can_see_channel("member", "does-not-exist"));
    }

    // --- Nicknames ---

    #[test]
    fn nickname_set_and_read() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        assert_eq!(state.get_nickname("owner"), "");

        let op = state.create_op(CrdtPayload::NicknameChanged {
            peer_id: "owner".into(),
            nickname: "Boss".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_nickname("owner"), "Boss");
    }

    // --- Twitch usernames ---

    #[test]
    fn twitch_username_set_and_read() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        assert_eq!(state.get_twitch_username("owner"), "");

        let op = state.create_op(CrdtPayload::TwitchUsernameChanged {
            peer_id: "owner".into(),
            twitch_username: "cool_streamer".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_twitch_username("owner"), "cool_streamer");
    }

    // --- Pins ---

    #[test]
    fn pin_and_unpin_messages() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let ch_id = state.channels.keys().next().unwrap().clone();

        assert!(state.get_pinned_messages(&ch_id).is_empty());

        let op = state.create_op(CrdtPayload::MessagePinned {
            channel_id: ch_id.clone(),
            message_id: "msg-1".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_pinned_messages(&ch_id), vec!["msg-1"]);

        // Duplicate pin is idempotent
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_pinned_messages(&ch_id).len(), 1);

        let op = state.create_op(CrdtPayload::MessagePinned {
            channel_id: ch_id.clone(),
            message_id: "msg-2".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_pinned_messages(&ch_id).len(), 2);

        let op = state.create_op(CrdtPayload::MessageUnpinned {
            channel_id: ch_id.clone(),
            message_id: "msg-1".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_pinned_messages(&ch_id), vec!["msg-2"]);

        // Unpin last message cleans up the map entry
        let op = state.create_op(CrdtPayload::MessageUnpinned {
            channel_id: ch_id.clone(),
            message_id: "msg-2".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.pinned_messages.contains_key(&ch_id));
    }

    // --- Channel layout ---

    #[test]
    fn channel_layout_update() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        assert!(state.channel_layout.is_empty());

        let layout = vec![
            ChannelLayoutItem::Category { name: "General".into() },
            ChannelLayoutItem::Channel { channel_id: "ch-1".into() },
            ChannelLayoutItem::Separator,
            ChannelLayoutItem::Channel { channel_id: "ch-2".into() },
        ];
        let layout_json = serde_json::to_string(&layout).unwrap();

        let op = state.create_op(CrdtPayload::ChannelLayoutUpdated { layout_json });
        state.apply_op(&op).unwrap();
        assert_eq!(state.channel_layout.len(), 4);
        assert_eq!(
            state.channel_layout[0],
            ChannelLayoutItem::Category { name: "General".into() }
        );
        assert_eq!(state.channel_layout[2], ChannelLayoutItem::Separator);
    }

    #[test]
    fn channel_layout_invalid_json_ignored() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ChannelLayoutUpdated {
            layout_json: "not valid json".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(state.channel_layout.is_empty());
    }

    // --- Custom role permissions ---

    #[test]
    fn custom_role_permissions_override_defaults() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "member".into(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();

        // Default: member can't manage channels
        assert!(!state.has_permission("member", Permission::MANAGE_CHANNELS));

        // Grant MANAGE_CHANNELS to the Member role
        let custom = Permission::SEND_MESSAGES | Permission::READ_MESSAGES | Permission::MANAGE_CHANNELS;
        let op = state.create_op(CrdtPayload::RolePermissionsChanged {
            role: "member".into(),
            permissions: custom,
        });
        state.apply_op(&op).unwrap();

        assert!(state.has_permission("member", Permission::MANAGE_CHANNELS));
        assert_eq!(state.get_role_permissions("member"), custom);
        // Owner role still returns ALL regardless of customization
        assert_eq!(state.get_role_permissions("owner"), Permission::ALL);
    }

    // --- Server settings ---

    #[test]
    fn server_setting_and_min_pledge() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        // Default min_pledge_mb is 512
        assert_eq!(state.min_pledge_mb(), 512);

        let op = state.create_op(CrdtPayload::ServerSettingChanged {
            key: "min_pledge_mb".into(),
            value: "1024".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.min_pledge_mb(), 1024);
    }

    // --- Server rename ---

    #[test]
    fn server_rename() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        assert_eq!(state.name(), "Test");

        let op = state.create_op(CrdtPayload::ServerRenamed {
            new_name: "Renamed Server".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.name(), "Renamed Server");
    }

    // --- Channel rename and remove ---

    #[test]
    fn channel_rename_and_remove() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-dev".into(),
            name: "dev".into(),
            category: None,
            channel_type: "text".into(),
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::ChannelRenamed {
            channel_id: "ch-dev".into(),
            new_name: "development".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.channels["ch-dev"].name, "development");

        let op = state.create_op(CrdtPayload::ChannelRemoved {
            channel_id: "ch-dev".into(),
        });
        state.apply_op(&op).unwrap();
        assert!(!state.channels.contains_key("ch-dev"));
    }

    // --- Voice channel type ---

    #[test]
    fn voice_channel_type() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ChannelAdded {
            channel_id: "ch-vc".into(),
            name: "Voice".into(),
            category: None,
            channel_type: "voice".into(),
        });
        state.apply_op(&op).unwrap();
        assert_eq!(state.channels["ch-vc"].channel_type, ChannelType::Voice);
    }

    // --- Member removal cleans up associated data ---

    #[test]
    fn member_removal_cleans_up_all_state() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::MemberAdded {
            peer_id: "peer_b".into(),
            display_name: "B".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::NicknameChanged {
            peer_id: "peer_b".into(),
            nickname: "Bee".into(),
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::TwitchUsernameChanged {
            peer_id: "peer_b".into(),
            twitch_username: "bee_tv".into(),
        });
        state.apply_op(&op).unwrap();
        let op = state.create_op(CrdtPayload::StoragePledgeChanged {
            peer_id: "peer_b".into(),
            pledge_bytes: 1024,
        });
        state.apply_op(&op).unwrap();

        let op = state.create_op(CrdtPayload::MemberRemoved {
            peer_id: "peer_b".into(),
            seen: None,
        });
        state.apply_op(&op).unwrap();

        assert!(!state.members.contains_key("peer_b"));
        assert!(!state.roles.contains_key("peer_b"));
        assert!(!state.nicknames.contains_key("peer_b"));
        assert!(!state.twitch_usernames.contains_key("peer_b"));
        assert!(!state.storage_pledges.contains_key("peer_b"));
    }

    // --- Op log compaction ---

    #[test]
    fn op_log_compacts_at_limit() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        // Apply 1010 ops (well past the 1000-op limit)
        for i in 0..1010 {
            let op = state.create_op(CrdtPayload::ServerSettingChanged {
                key: format!("key_{i}"),
                value: format!("val_{i}"),
            });
            state.apply_op(&op).unwrap();
        }

        // Op log should be capped at 1000
        assert!(state.op_log.len() <= 1000);

        // State should still be correct — settings from early ops are still applied
        assert_eq!(*state.settings["key_0"].read(), "val_0");
        assert_eq!(*state.settings["key_1009"].read(), "val_1009");
    }

    /// L2 (R31-8): who authored an op is read from the log's index, never a scan of
    /// the log, and still answers for a log restored before the index is built.
    #[test]
    fn an_op_author_is_one_lookup_in_the_log_index() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let op = state.create_op(CrdtPayload::ServerRenamed { new_name: "x".into() });
        state.apply_op(&op).unwrap();
        assert!(state.has_op_author(&op.author) && !state.has_op_author("someone"));
        let log = std::mem::take(&mut state.op_log);
        assert!(state.has_op_author(&op.author), "the author was found by scanning the log");
        state.op_log_dedup.clear();
        state.op_log = log;
        assert!(state.has_op_author(&op.author), "an unindexed log hides its authors");
    }

    #[test]
    fn op_log_dedup_survives_compaction() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());

        // Fill past compaction threshold
        for i in 0..1005 {
            let op = state.create_op(CrdtPayload::ServerSettingChanged {
                key: format!("k{i}"),
                value: format!("v{i}"),
            });
            state.apply_op(&op).unwrap();
        }

        // Create a fresh op and replay it — should be accepted then deduped
        let op = state.create_op(CrdtPayload::ServerRenamed {
            new_name: "Compacted".into(),
        });
        state.apply_op(&op).unwrap();
        let before = state.op_log.len();
        state.apply_op(&op).unwrap(); // duplicate
        assert_eq!(state.op_log.len(), before);
    }

    // --- Serde backward compat ---

    #[test]
    fn serde_missing_fields_use_defaults() {
        // Simulates loading state JSON from an older version that doesn't have
        // newer fields (labels, banned_members, etc.)
        let json = r#"{
            "server_id": "s1",
            "name": {"value": "Old Server", "priority": 3, "hlc": {"physical_ms": 1000, "counter": 0, "actor": "owner"}},
            "channels": {},
            "members": {},
            "roles": {},
            "settings": {},
            "op_log": []
        }"#;
        let state: ServerState = serde_json::from_str(json).unwrap();
        assert!(state.labels.is_empty());
        assert!(state.label_assignments.is_empty());
        assert!(state.banned_members.is_empty());
        assert!(state.role_permissions.is_empty());
        assert!(state.nicknames.is_empty());
        assert!(state.twitch_usernames.is_empty());
        assert!(state.pinned_messages.is_empty());
        assert!(state.channel_layout.is_empty());
        assert!(state.channel_grants.is_empty());

        // A channel and a label serialized by a pre-issue-#32 build parse
        // with the safe defaults (no gates, cosmetic).
        let ch: ChannelInfo = serde_json::from_str(
            r#"{"channel_id":"c1","name":"general","category":null}"#,
        ).unwrap();
        assert!(ch.visibility_labels.is_empty());
        assert!(ch.posting_labels.is_empty());
        let label: LabelInfo = serde_json::from_str(
            r##"{"label_id":"l1","name":"VIP","color":"#fff"}"##,
        ).unwrap();
        assert!(!label.access);
    }

    // --- Wrong server_id rejected ---

    #[test]
    fn op_for_wrong_server_rejected() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        let mut other = test_state("s2".into(), "Other".into(), "owner".into());
        let op = other.create_op(CrdtPayload::ServerRenamed {
            new_name: "Hacked".into(),
        });
        assert!(state.apply_op(&op).is_err());
    }

    // --- labels_list sort ---

    #[test]
    fn labels_list_sorted_by_name() {
        let mut state = test_state("s1".into(), "Test".into(), "owner".into());
        for (id, name) in [("lbl-z", "Zebra"), ("lbl-a", "Alpha"), ("lbl-m", "Middle")] {
            let op = state.create_op(CrdtPayload::LabelCreated {
                label_id: id.into(),
                name: name.into(),
                color: "#000".into(),
                access: false,
            });
            state.apply_op(&op).unwrap();
        }
        let names: Vec<_> = state.labels_list().iter().map(|l| l.name.as_str()).collect();
        assert_eq!(names, vec!["Alpha", "Middle", "Zebra"]);
    }

    // --- ServerCreated op ---

    #[test]
    fn server_created_op_sets_owner() {
        // The join skeleton: a placeholder state with its seeded creator
        // stripped, so no Owner exists yet. That is the only shape a founding
        // op may act on.
        let mut state = test_state("s1".into(), "Placeholder".into(), "temp".into());
        state.members.remove("temp");
        state.roles.remove("temp");
        let op = CrdtOp {
            server_id: "s1".into(),
            hlc: HlcTimestamp { physical_ms: 1, counter: 0, actor: "new_owner".into() },
            author: "new_owner".into(),
            payload: CrdtPayload::ServerCreated {
                name: "Real Name".into(),
                owner_peer_id: "new_owner".into(),
                nonce: String::new(),
            },
            auth: None,
            dev: None,
        };
        state.apply_op(&op).unwrap();
        assert_eq!(state.name(), "Real Name");
        assert_eq!(state.get_role("new_owner"), MemberRole::Owner);
        assert!(state.members.contains_key("new_owner"));
    }

    // --- Remote-op admission (CRDT-1 / CRDT-2) ---------------------------
    //
    // These are the inverted regression tests for the 2026-09 audit's Critical
    // CRDT findings. Each one describes an op a hostile member could put on
    // the wire before the fix; `ingest_remote` is the single entry that now
    // refuses it, and every remote ingest path calls it.

    /// What the real ingest makes of one remote op: the verdict of its stateless
    /// checks, and whether the op entered the log of a copy of `state`.
    fn judge(state: &ServerState, op: &CrdtOp) -> (Result<(), OpReject>, bool) {
        let mut replica = state.clone();
        let admitted = !replica.ingest_remote(std::slice::from_ref(op)).admitted.is_empty();
        (state.stateless_check(op, hlc_now()), admitted)
    }

    /// One server, owner = tag 1, member = tag 2, both able to sign as
    /// themselves. Returns (state, owner id, member keys).
    fn admitting_server() -> (ServerState, String, (NativeKeypair, String, String)) {
        let (mut state, owner_id) = owned_state("s1", "Real Server", 1);
        let member = keys(2);
        let add = state.create_op(CrdtPayload::MemberAdded {
            peer_id: member.1.clone(),
            display_name: "M".into(),
            follow: None,
            ask: None,
        });
        state.apply_op(&add).unwrap();
        (state, owner_id, member)
    }

    /// An op the owner would have authored, minus the proof. Every op on the
    /// wire before this fix looked exactly like this.
    #[test]
    fn ingest_rejects_unsigned_op() {
        let (state, owner_id, member) = admitting_server();
        let op = CrdtOp {
            server_id: "s1".into(),
            // Off the clock of the admission just authored, which dedup would match first.
            hlc: HlcTimestamp { physical_ms: hlc_now() + 1_000, counter: 0, actor: owner_id.clone() },
            author: owner_id.clone(),
            payload: CrdtPayload::RoleChanged {
                peer_id: member.1.clone(),
                role: MemberRole::Admin,
                priority: MemberRole::Admin.priority(),
            },
            auth: None,
            dev: None,
        };
        assert_eq!(judge(&state, &op), (Err(OpReject::MissingSignature), false));
    }

    /// The owner's own signed op, for another server: it says nothing about this one.
    #[test]
    fn ingest_rejects_another_servers_op() {
        let (mut state, _owner_id, _member) = admitting_server();
        let mut op = state.create_op(CrdtPayload::ServerRenamed { new_name: "Elsewhere".into() });
        op.server_id = "s2".into();
        let (kp, _, pk) = keys(1);
        op.sign(&kp, &pk);
        assert_eq!(judge(&state, &op), (Err(OpReject::WrongServer), false));
    }

    /// E14: the member signs its own op correctly but stamps the owner's name into
    /// the clock, which breaks LWW ties and the dedup key in the owner's name.
    #[test]
    fn ingest_rejects_a_clock_naming_another_author() {
        let (state, owner_id, member) = admitting_server();
        let mut op = CrdtOp {
            server_id: "s1".into(),
            hlc: HlcTimestamp { physical_ms: hlc_now(), counter: 0, actor: owner_id.clone() },
            author: member.1.clone(),
            payload: CrdtPayload::NicknameChanged {
                peer_id: member.1.clone(),
                nickname: "M".into(),
            },
            auth: None,
            dev: None,
        };
        op.sign(&member.0, &member.2);
        assert_eq!(judge(&state, &op), (Err(OpReject::ActorMismatch), false));
    }

    /// The member signs with its OWN key but writes the owner's id into
    /// `author` — the author-spoof that promoted anyone to Admin.
    #[test]
    fn ingest_rejects_author_mismatch() {
        let (state, owner_id, member) = admitting_server();
        let mut op = CrdtOp {
            server_id: "s1".into(),
            hlc: HlcTimestamp { physical_ms: hlc_now(), counter: 0, actor: member.1.clone() },
            author: owner_id.clone(),
            payload: CrdtPayload::RoleChanged {
                peer_id: member.1.clone(),
                role: MemberRole::Admin,
                priority: MemberRole::Admin.priority(),
            },
            auth: None,
            dev: None,
        };
        op.sign(&member.0, &member.2);
        assert_eq!(judge(&state, &op), (Err(OpReject::AuthorMismatch), false));
    }

    /// A real owner-authored op whose PAYLOAD was rewritten in flight. The
    /// key still derives the author, so only the signature catches it.
    #[test]
    fn ingest_rejects_bad_signature() {
        let (mut state, _owner_id, member) = admitting_server();
        let mut op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: member.1.clone(),
            role: MemberRole::Moderator,
            priority: MemberRole::Moderator.priority(),
        });
        op.payload = CrdtPayload::RoleChanged {
            peer_id: member.1.clone(),
            role: MemberRole::Admin,
            priority: MemberRole::Admin.priority(),
        };
        assert_eq!(judge(&state, &op), (Err(OpReject::BadSignature), false));
    }

    /// CRDT-2: a validly signed op stamped at the end of time. It would win
    /// every future LWW comparison and lock the field against its real owner.
    #[test]
    fn ingest_rejects_future_hlc() {
        let (mut state, owner_id, _member) = admitting_server();
        let mut op = state.create_op(CrdtPayload::ServerRenamed { new_name: "PWNED".into() });
        op.hlc.physical_ms = u64::MAX;
        // Re-sign so the ONLY thing wrong with the op is its timestamp.
        let (kp, _, pk) = keys(1);
        op.sign(&kp, &pk);
        assert_eq!(op.author, owner_id, "authored by the real owner");
        assert!(op.verify_author().is_ok(), "signature itself is valid");
        assert_eq!(judge(&state, &op), (Err(OpReject::FutureHlc), false));
    }

    /// The honest case still passes all three checks.
    #[test]
    fn ingest_accepts_valid_signed_op() {
        let (mut state, _owner_id, member) = admitting_server();
        let op = state.create_op(CrdtPayload::RoleChanged {
            peer_id: member.1.clone(),
            role: MemberRole::Admin,
            priority: MemberRole::Admin.priority(),
        });
        assert_eq!(judge(&state, &op), (Ok(()), true));

        // And a member's own self-write is admitted too (no privilege needed).
        let mut replica = state.clone();
        replica.set_signer(member.0.clone(), member.2.clone());
        replica.set_hlc(Hlc::new(member.1.clone()));
        let self_op = replica.create_op(CrdtPayload::NicknameChanged {
            peer_id: member.1.clone(),
            nickname: "Em".into(),
        });
        assert_eq!(judge(&state, &self_op), (Ok(()), true));
    }

    /// CRDT-1: the takeover. A plain member signs a perfectly valid
    /// `ServerCreated` naming ITSELF as owner of a server that already has
    /// one. The signature is real; the op is refused on the merits, and even
    /// if it reached `apply_op` it changes nothing.
    #[test]
    fn server_created_on_owned_server_is_rejected() {
        let (mut state, owner_id, member) = admitting_server();

        let mut hostile = state.clone();
        hostile.set_signer(member.0.clone(), member.2.clone());
        hostile.set_hlc(Hlc::new(member.1.clone()));
        let op = hostile.create_op(CrdtPayload::ServerCreated {
            name: "Real Server".into(),
            owner_peer_id: member.1.clone(),
            nonce: String::new(),
        });
        assert!(op.verify_author().is_ok(), "the attacker really does hold this key");
        assert_eq!(judge(&state, &op), (Ok(()), false), "signed, and refused on the merits");

        // Belt and braces: apply_op is a no-op even without the gate.
        state.apply_op(&op).unwrap();
        assert_eq!(state.get_role(&member.1), MemberRole::Member, "still a plain member");
        assert_eq!(state.get_role(&owner_id), MemberRole::Owner, "owner unchanged");
        assert_eq!(state.name(), "Real Server");
        assert_eq!(state.current_owner().as_deref(), Some(owner_id.as_str()));
    }

    /// The snapshot clamp: a hostile join responder stamps EVERY register in
    /// the state it hands us at the end of time. After adoption every one of
    /// them sits inside the drift bound, so honest writes can still win.
    #[test]
    fn snapshot_clamp_future_hlcs_bounds_every_register() {
        let (mut state, owner_id) = owned_state("s1", "Server", 1);
        let (_, member_id, _) = keys(2);
        for payload in [
            CrdtPayload::MemberAdded { peer_id: member_id.clone(), display_name: "M".into(), follow: None, ask: None, },
            CrdtPayload::RoleChanged {
                peer_id: member_id.clone(),
                role: MemberRole::Moderator,
                priority: MemberRole::Moderator.priority(),
            },
            CrdtPayload::NicknameChanged { peer_id: member_id.clone(), nickname: "Em".into() },
            CrdtPayload::TwitchUsernameChanged { peer_id: member_id.clone(), twitch_username: "em".into() },
            CrdtPayload::StoragePledgeChanged { peer_id: member_id.clone(), pledge_bytes: 1 },
            CrdtPayload::ServerSettingChanged { key: "k".into(), value: "v".into() },
            CrdtPayload::RolePermissionsChanged { role: "member".into(), permissions: 1 },
            CrdtPayload::MemberBanned { peer_id: "banned".into(), seen: None },
            CrdtPayload::MemberMuted { peer_id: member_id.clone(), expires_at: u64::MAX },
            CrdtPayload::ChannelAdded { channel_id: "c".into(), name: "c".into(), category: None, channel_type: "text".into() },
            CrdtPayload::ChannelGrantSet {
                channel_id: "c".into(),
                peer_id: member_id.clone(),
                expires_at: u64::MAX,
            },
        ] {
            let op = state.create_op(payload);
            state.apply_op(&op).unwrap();
        }

        // Every register in the state, stamped at the end of time.
        fn poison<V: Clone>(reg: &mut AdminLwwReg<V>) {
            let far_future =
                HlcTimestamp { physical_ms: u64::MAX, counter: 0, actor: "evil".into() };
            let value = reg.read().clone();
            let priority = reg.priority();
            *reg = AdminLwwReg::new(value, far_future, priority);
        }
        poison(&mut state.name);
        for reg in state.roles.values_mut() { poison(reg); }
        for reg in state.nicknames.values_mut() { poison(reg); }
        for reg in state.twitch_usernames.values_mut() { poison(reg); }
        for reg in state.storage_pledges.values_mut() { poison(reg); }
        for reg in state.settings.values_mut() { poison(reg); }
        for reg in state.role_permissions.values_mut() { poison(reg); }
        for reg in state.banned_members.values_mut() { poison(reg); }
        for reg in state.muted_members.values_mut() { poison(reg); }
        for m in state.channel_grants.values_mut() {
            for reg in m.values_mut() { poison(reg); }
        }

        let now = hlc_now();
        let clamped = state.clamp_future_hlcs(now);
        assert!(clamped >= 11, "every poisoned register is pulled back, got {clamped}");

        let bound = now + crate::crdt::hlc::MAX_DRIFT_MS;
        fn check<V: Clone>(reg: &AdminLwwReg<V>, bound: u64) -> usize {
            assert!(
                reg.hlc().physical_ms <= bound,
                "register left beyond the drift bound: {}",
                reg.hlc().physical_ms
            );
            1
        }
        let mut checked = check(&state.name, bound);
        for reg in state.roles.values() { checked += check(reg, bound); }
        for reg in state.nicknames.values() { checked += check(reg, bound); }
        for reg in state.twitch_usernames.values() { checked += check(reg, bound); }
        for reg in state.storage_pledges.values() { checked += check(reg, bound); }
        for reg in state.settings.values() { checked += check(reg, bound); }
        for reg in state.role_permissions.values() { checked += check(reg, bound); }
        for reg in state.banned_members.values() { checked += check(reg, bound); }
        for reg in state.muted_members.values() { checked += check(reg, bound); }
        for m in state.channel_grants.values() {
            for reg in m.values() { checked += check(reg, bound); }
        }
        assert!(checked >= 11, "the walk must actually visit every register, saw {checked}");

        // The point of clamping: the field is bounded, not locked. A write at
        // the bound still outranks the clamped register and is still inside
        // the drift window, so it is admitted and it lands. Against
        // `u64::MAX` no write ever could.
        state.set_hlc(Hlc::from_saved(bound, 0, owner_id.clone()));
        let rename = state.create_op(CrdtPayload::ServerRenamed { new_name: "Fine".into() });
        assert_eq!(judge(&state, &rename), (Ok(()), true));
        state.apply_op(&rename).unwrap();
        assert_eq!(state.name(), "Fine", "an honest write must be able to win again");
        assert_eq!(state.current_owner().as_deref(), Some(owner_id.as_str()));

        // The floors date late ops: one at the end of time would decide every honest write.
        let far = HlcTimestamp { physical_ms: u64::MAX, counter: 0, actor: String::new() };
        state.cp_floor = Some(far.clone());
        state.cp_elem_floor = Some(far);
        state.clamp_future_hlcs(now);
        for f in [&state.cp_floor, &state.cp_elem_floor] {
            assert!(f.as_ref().is_some_and(|f| f.physical_ms <= bound), "a floor left beyond the drift bound: {f:?}");
        }
    }

    fn hlc_now() -> u64 {
        crate::crdt::hlc::wall_clock_ms()
    }

    /// C1, C4, C5: every transport judges a LIVE post by OUR state: a current member
    /// who can see and post in the channel, and is not muted.
    #[test]
    fn authz_live_post_needs_a_member_who_can_see_and_post() {
        let _g = crate::node::resolver::test_lock();
        let refusal = crate::node::message_ops::live_channel_post_refusal;
        let mut s = label_gate_fixture();
        let now = epoch_ms_now();
        assert_eq!(refusal(&s, "member", "ch", false, now), None);
        assert!(refusal(&s, "stranger", "ch", false, now).is_some());

        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "news".into(), name: "news".into(), category: None, channel_type: "text".into(),
        });
        s.apply_op(&op).unwrap();
        let op = s.create_op(CrdtPayload::ChannelPostingChanged {
            channel_id: "news".into(), posting: "admin".into(),
        });
        s.apply_op(&op).unwrap();
        assert!(refusal(&s, "member", "news", false, now).is_some(), "an admin-only channel");
        assert_eq!(refusal(&s, "admin", "news", false, now), None);

        let op = s.create_op(CrdtPayload::ChannelVisibilityLabelsChanged {
            channel_id: "ch".into(), labels: vec!["vip".into()],
        });
        s.apply_op(&op).unwrap();
        assert!(refusal(&s, "member", "ch", false, now).is_some(), "a channel it cannot see");
        assert_eq!(refusal(&s, "vipper", "ch", false, now), None);
    }

    /// #107: the live gates refuse a post, an edit, a card, a reaction and a typing or
    /// unread signal in a voice room whose chat is off, for the owner too, and only
    /// there.
    #[test]
    fn authz_live_gates_refuse_a_closed_voice_room() {
        let _g = crate::node::resolver::test_lock();
        use crate::node::message_ops::{channel_signal_accepted, live_channel_change_refusal, live_channel_post_refusal};
        let mut s = label_gate_fixture();
        let now = epoch_ms_now();
        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "vc".into(), name: "vc".into(), category: None, channel_type: "voice".into(),
        });
        s.apply_op(&op).unwrap();
        assert_eq!(live_channel_post_refusal(&s, "member", "vc", false, now), None, "open by default");
        let op = s.create_op(CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::Off });
        s.apply_op(&op).unwrap();
        for who in ["member", "admin", "owner"] {
            assert!(live_channel_post_refusal(&s, who, "vc", false, now).is_some(), "{who} posted in a closed room");
            assert!(live_channel_post_refusal(&s, who, "vc", true, now).is_some(), "{who} posted a file in a closed room");
            assert!(live_channel_change_refusal(&s, who, "vc", now).is_some(), "{who} edited or reacted in a closed room");
            assert!(!channel_signal_accepted(&s, who, "owner", "vc", now), "{who} signalled in a closed room");
            assert_eq!(live_channel_post_refusal(&s, who, "ch", false, now), None, "a text channel is untouched");
        }
    }

    /// A legacy-shaped server: owner, an admin, a moderator and two members, with the
    /// signer installed so tests can author as the owner and override `op.author`.
    fn ranked_fixture() -> ServerState {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        for id in ["admin", "moder", "alice", "bob"] {
            let op = s.create_op(CrdtPayload::MemberAdded {
                peer_id: id.into(), display_name: id.into(), follow: None,
                ask: None,
            });
            s.apply_op(&op).unwrap();
        }
        for (id, role) in [("admin", MemberRole::Admin), ("moder", MemberRole::Moderator)] {
            let op = s.create_op(CrdtPayload::RoleChanged { peer_id: id.into(), role, priority: 3 });
            s.apply_op(&op).unwrap();
        }
        s
    }

    /// A `MemberAdded` for `tag`'s identity on its own ask to "s1", the fixtures' server.
    fn add_on_ask(tag: u8, at: i64, follow: Option<String>) -> CrdtPayload {
        let (kp, id, _) = keys(tag);
        CrdtPayload::MemberAdded {
            peer_id: id,
            display_name: "m".into(),
            follow,
            ask: Some(crate::crdt::operations::JoinAsk::sign("s1", at, &kp)),
        }
    }

    fn allowed(s: &mut ServerState, author: &str, payload: CrdtPayload) -> bool {
        let op = op_by(s, author, payload);
        s.op_allowed(&op)
    }

    fn apply_as(s: &mut ServerState, author: &str, payload: CrdtPayload) {
        let op = op_by(s, author, payload);
        assert!(s.op_allowed(&op), "setup op refused: {:?}", op.payload);
        s.apply_op(&op).unwrap();
    }

    /// E6 + E9: only a current member authors anything, and it acts by its OWN id. A
    /// stranger, a kicked member and a device key standing in for its master get
    /// nothing, where each used to read as a Member (or as the master).
    #[test]
    fn authz_ops_need_a_member_author_acting_by_its_own_id() {
        let _lock = crate::node::resolver::test_lock();
        crate::node::resolver::clear_all();
        crate::node::resolver::update("owner_dev", "owner");
        crate::crdt::set_identity_resolver(crate::node::resolver::resolve);

        let mut s = ranked_fixture();
        let nick = |id: &str| CrdtPayload::NicknameChanged { peer_id: id.into(), nickname: "x".into() };
        assert!(allowed(&mut s, "alice", nick("alice")));
        assert!(!allowed(&mut s, "stranger", nick("stranger")), "a stranger's self op");
        assert!(!allowed(&mut s, "stranger", CrdtPayload::MemberRemoved { peer_id: "stranger".into(), seen: None }));
        assert!(!allowed(&mut s, "stranger", CrdtPayload::LabelUnassigned {
            label_id: "l".into(), peer_id: "stranger".into(),
        }));

        // A sanction names a peer id (HOL-SEC-266).
        let bob = keys(33).1;
        let op = s.create_op(CrdtPayload::MemberAdded { peer_id: bob.clone(), display_name: "b".into(), follow: None, ask: None });
        s.apply_op(&op).unwrap();
        apply_as(&mut s, "moder", CrdtPayload::MemberRemoved { peer_id: bob.clone(), seen: None });
        assert!(!allowed(&mut s, &bob, nick(&bob)), "a kicked member's self op");

        let rename = CrdtPayload::ServerRenamed { new_name: "Mine".into() };
        assert!(allowed(&mut s, "owner", rename.clone()));
        assert!(!allowed(&mut s, "owner_dev", rename), "a device key has no role of its own");

        crate::node::resolver::clear_all();
    }

    /// E7: every member re-checks the join gates on `MemberAdded`. Any member may admit,
    /// never past a ban, a private server, the cap, owner-verify or the Twitch gate.
    #[test]
    fn authz_member_added_rechecks_the_join_gates() {
        const CAROL: u8 = 30;
        const MALLORY: u8 = 31;
        const DAVE: u8 = 32;
        let add = |tag: u8, follow: Option<String>| add_on_ask(tag, 1, follow);
        let setting = |k: &str, v: &str| CrdtPayload::ServerSettingChanged { key: k.into(), value: v.into() };

        let mut s = ranked_fixture();
        assert!(allowed(&mut s, "alice", add(CAROL, None)), "any member admits");
        apply_as(&mut s, "alice", add(DAVE, None));
        assert!(!allowed(&mut s, "alice", add(DAVE, None)), "one admitter notes a span once (HOL-SEC-265)");
        assert!(allowed(&mut s, "moder", add(DAVE, None)), "another member's note of it passes");
        apply_as(&mut s, "moder", CrdtPayload::MemberBanned { peer_id: keys(MALLORY).1, seen: None });
        assert!(!allowed(&mut s, "alice", add(MALLORY, None)), "a banned identity");

        apply_as(&mut s, "owner", setting("max_members", "6"));
        assert!(!allowed(&mut s, "alice", add(CAROL, None)), "the cap is reached");
        apply_as(&mut s, "owner", setting("max_members", "0"));
        apply_as(&mut s, "owner", setting("is_private", "true"));
        assert!(!allowed(&mut s, "owner", add(CAROL, None)), "a private server");
        apply_as(&mut s, "owner", setting("is_private", "false"));

        apply_as(&mut s, "owner", setting("twitch_verification_enabled", "true"));
        apply_as(&mut s, "owner", setting("twitch_channel_id", "12345"));
        assert!(!allowed(&mut s, "alice", add(CAROL, None)), "no follow credential");
        let at_ms = s.hlc.as_mut().unwrap().now().physical_ms;
        let period = crate::node::support_creds::period_of(at_ms / 1000);
        let mint = |tag: u8, channel: &str| {
            let entry = crate::node::support_creds::testing::mint_follow_for(&keys(tag).1, channel, 30, "0", period);
            Some(serde_json::to_string(&entry).unwrap())
        };
        assert!(allowed(&mut s, "alice", add(CAROL, mint(CAROL, "12345"))));
        assert!(!allowed(&mut s, "alice", add(CAROL, mint(MALLORY, "12345"))), "someone else's credential");
        assert!(!allowed(&mut s, "alice", add(CAROL, mint(CAROL, "999"))), "another channel's");

        apply_as(&mut s, "owner", setting("twitch_owner_verify", "true"));
        assert!(!allowed(&mut s, "admin", add(CAROL, mint(CAROL, "12345"))), "owner-verify");
        assert!(allowed(&mut s, "owner", add(CAROL, mint(CAROL, "12345"))));
    }

    /// D3: `MemberAdded` lists only an identity that signed its own ask to this
    /// server, and each ask admits once: after a leave only a newer one brings it back.
    #[test]
    fn authz_member_added_names_only_someone_who_asked() {
        use crate::crdt::operations::JoinAsk;
        let mut s = ranked_fixture();
        let (carol_kp, carol, _) = keys(30);
        let dave_kp = keys(31).0;
        let add = |ask: Option<JoinAsk>| CrdtPayload::MemberAdded {
            peer_id: carol.clone(), display_name: "c".into(), follow: None, ask,
        };
        let ask = |server: &str, at: i64, kp: &NativeKeypair| Some(JoinAsk::sign(server, at, kp));

        assert!(!allowed(&mut s, "alice", add(None)), "nobody asked");
        assert!(!allowed(&mut s, "alice", add(ask("s1", 5, &dave_kp))), "someone else's ask");
        assert!(!allowed(&mut s, "alice", add(ask("s2", 5, &carol_kp))), "an ask to another server");
        let moved = ask("s1", 5, &carol_kp).map(|a| JoinAsk { at: 6, ..a });
        assert!(!allowed(&mut s, "alice", add(moved)), "an ask whose time was changed");

        apply_as(&mut s, "alice", add(ask("s1", 5, &carol_kp)));
        apply_as(&mut s, &carol, CrdtPayload::MemberRemoved { peer_id: carol.clone(), seen: None });
        assert!(!allowed(&mut s, "alice", add(ask("s1", 5, &carol_kp))), "the ask that admitted her once");
        assert!(!allowed(&mut s, "alice", add(ask("s1", 4, &carol_kp))), "an older one");
        assert!(!allowed(&mut s, "alice", add(ask("s1", 9, &carol_kp))), "F9: newer than the last ask, older than her leave");
        let after_leave = crate::crdt::hlc::wall_clock_ms() as i64 + 1_000;
        assert!(allowed(&mut s, "alice", add(ask("s1", after_leave, &carol_kp))), "an ask newer than her leave");
    }

    /// B-05: a channel id is 1 to 64 bytes of `[A-Za-z0-9_-]`, so none is the join
    /// ring's topic, splits a subgroup key or makes the relay refuse the server's ring
    /// control. A join snapshot or an owner's checkpoint carries no other.
    #[test]
    fn authz_channel_added_needs_a_channel_id_shape() {
        use crate::node::types::JOIN_TOPIC;
        let mut s = ranked_fixture();
        let add = |id: &str| CrdtPayload::ChannelAdded {
            channel_id: id.into(), name: "c".into(), category: None, channel_type: "text".into(),
        };
        let (longest, too_long) = ("x".repeat(64), "x".repeat(65));
        for id in ["s1-general", "0123abcd-9f8e7d6c", "3f2c9a8e-1b4d-4e6f-9a0b-1c2d3e4f5a6b", "general", "a_b", &longest] {
            assert!(allowed(&mut s, "admin", add(id)), "{id} is an honest channel id");
        }
        for id in [JOIN_TOPIC, "~dm", "a#b", "conf:x", "o.general", "a b", "", &too_long, "é", "a/b"] {
            assert!(!allowed(&mut s, "admin", add(id)), "{id:?} is refused");
        }
        assert!(s.author_checked(add(JOIN_TOPIC)).is_none(), "nor do we author one");
        assert!(!s.channels.contains_key(JOIN_TOPIC));

        let mut snap = ranked_fixture();
        let general = snap.channels["s1-general"].clone();
        snap.channels.insert(JOIN_TOPIC.into(), ChannelInfo { channel_id: JOIN_TOPIC.into(), ..general.clone() });
        snap.channels.insert("s1-news".into(), ChannelInfo { channel_id: "a#b".into(), ..general });
        let joined = ServerState::accept_join_snapshot(snap.clone(), "s1", None).unwrap();
        assert_eq!(joined.channels.keys().collect::<Vec<_>>(), ["s1-general"], "a join snapshot");
        let mut rebased = ranked_fixture();
        let covers = rebased.checkpoint_covers();
        rebased.rebase_on(snap, "owner", &covers);
        assert_eq!(rebased.channels.keys().collect::<Vec<_>>(), ["s1-general"], "a checkpoint");
    }

    /// E11: lifting a ban or mute needs the rank that set it, nickname-class edits of
    /// others reach only lower ranks, and role permissions grant only what the author
    /// holds, for a role that exists.
    #[test]
    fn authz_moderation_edges_respect_rank() {
        let mut s = ranked_fixture();
        // Sanctions name peer ids (HOL-SEC-266).
        let (mallory, carol) = (keys(31).1, keys(30).1);
        let op = s.create_op(CrdtPayload::MemberAdded { peer_id: carol.clone(), display_name: "c".into(), follow: None, ask: None });
        s.apply_op(&op).unwrap();
        apply_as(&mut s, "admin", CrdtPayload::MemberBanned { peer_id: mallory.clone(), seen: None });
        assert!(!allowed(&mut s, "moder", CrdtPayload::MemberUnbanned { peer_id: mallory.clone() }));
        assert!(allowed(&mut s, "admin", CrdtPayload::MemberUnbanned { peer_id: mallory }));
        apply_as(&mut s, "admin", CrdtPayload::MemberMuted { peer_id: carol.clone(), expires_at: u64::MAX });
        assert!(!allowed(&mut s, "moder", CrdtPayload::MemberUnmuted { peer_id: carol.clone() }));
        assert!(allowed(&mut s, "admin", CrdtPayload::MemberUnmuted { peer_id: carol }));

        let op = s.create_op(CrdtPayload::MemberAdded {
            peer_id: "admin2".into(), display_name: "a2".into(), follow: None,
            ask: None,
        });
        s.apply_op(&op).unwrap();
        apply_as(&mut s, "owner", CrdtPayload::RoleChanged {
            peer_id: "admin2".into(), role: MemberRole::Admin, priority: 3,
        });
        let nick = |id: &str| CrdtPayload::NicknameChanged { peer_id: id.into(), nickname: "x".into() };
        let pledge = |id: &str| CrdtPayload::StoragePledgeChanged { peer_id: id.into(), pledge_bytes: 1 };
        assert!(allowed(&mut s, "admin", nick("alice")));
        assert!(!allowed(&mut s, "admin", nick("admin2")), "an equal rank");
        assert!(!allowed(&mut s, "admin", pledge("admin2")));
        assert!(!allowed(&mut s, "admin", nick("stranger")), "not a member");

        let perms = |role: &str, bits: u32| CrdtPayload::RolePermissionsChanged { role: role.into(), permissions: bits };
        apply_as(&mut s, "owner", perms("admin", Permission::MANAGE_ROLES | Permission::SEND_MESSAGES));
        assert!(allowed(&mut s, "admin", perms("moderator", Permission::SEND_MESSAGES)));
        assert!(!allowed(&mut s, "admin", perms("moderator", Permission::KICK_MEMBERS)), "a bit it lacks");
        assert!(!allowed(&mut s, "owner", perms("moderator", 1 << 20)), "a bit that does not exist");
        assert!(!allowed(&mut s, "owner", perms("owner", 0)));
        assert!(!allowed(&mut s, "owner", perms("superadmin", 0)), "a role that does not exist");
    }

    /// E12: the owner is fixed for the life of the server.
    #[test]
    fn authz_the_owner_is_fixed() {
        let mut s = ranked_fixture();
        let role = |id: &str, r: MemberRole| CrdtPayload::RoleChanged { peer_id: id.into(), role: r, priority: 3 };
        assert!(!allowed(&mut s, "owner", role("admin", MemberRole::Owner)), "no co-owners");
        assert!(!allowed(&mut s, "owner", role("owner", MemberRole::Admin)), "no self-demotion");
        assert!(!allowed(&mut s, "owner", CrdtPayload::MemberRemoved { peer_id: "owner".into(), seen: None }));
        assert!(!allowed(&mut s, "admin", CrdtPayload::MemberBanned { peer_id: "owner".into(), seen: None }));
        assert!(!allowed(&mut s, "admin", CrdtPayload::MemberMuted { peer_id: "owner".into(), expires_at: 1 }));
        assert!(!allowed(&mut s, "owner", CrdtPayload::MemberBanned { peer_id: "owner".into(), seen: None }), "nor itself");
        assert!(!allowed(&mut s, "owner", CrdtPayload::MemberMuted { peer_id: "owner".into(), expires_at: 1 }));
        assert!(!allowed(&mut s, "admin", CrdtPayload::NicknameChanged { peer_id: "owner".into(), nickname: "x".into() }));
        assert!(!allowed(&mut s, "owner", CrdtPayload::ServerCreated {
            name: "S".into(), owner_peer_id: "owner".into(), nonce: String::new(),
        }), "a founding op on a state that has its owner");
        assert!(!allowed(&mut s, "owner", role("stranger", MemberRole::Admin)), "a role for a non-member");
    }

    /// E8: on a legacy server, a device-keyed role, ban or mute register never demotes,
    /// bans or mutes the Owner or a Moderator+ when its device is later resolved. A
    /// plain member's device-keyed ban is still adopted.
    #[test]
    fn authz_device_registers_never_demote_ban_or_mute_the_owner_or_a_moderator() {
        let mut s = ranked_fixture();
        let hlc = s.hlc.as_mut().unwrap().now();
        s.roles.insert("owner_dev".into(), AdminLwwReg::new(MemberRole::Member, hlc.clone(), 2));
        s.muted_members.insert("owner_dev".into(), AdminLwwReg::new(u64::MAX, hlc.clone(), 2));
        s.banned_members.insert("moder_dev".into(), AdminLwwReg::new(true, hlc.clone(), 2));
        s.banned_members.insert("alice_dev".into(), AdminLwwReg::new(true, hlc, 2));
        s.canonicalize_members(|id| id.strip_suffix("_dev").unwrap_or(id).to_string());
        assert_eq!(s.get_role("owner"), MemberRole::Owner);
        assert!(!s.is_muted("owner", 0));
        assert!(!s.is_banned("moder"));
        assert!(s.is_banned("alice"), "a plain member's device-keyed ban is adopted");
    }

    /// #107: a voice room's chat is open unless its own override is off, or it follows
    /// the server and the server's setting is "false"; text channels and unknown ids
    /// stay open. Deleting a channel drops its override.
    #[test]
    fn voice_chat_follows_the_server_unless_the_channel_overrides_it() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        for (cid, kind) in [("vc", "voice"), ("tx", "text")] {
            let op = s.create_op(CrdtPayload::ChannelAdded {
                channel_id: cid.into(), name: cid.into(), category: None, channel_type: kind.into(),
            });
            let _ = s.apply_op(&op);
        }
        let set = |s: &mut ServerState, payload: CrdtPayload| {
            let op = s.create_op(payload);
            assert!(s.op_allowed(&op), "the owner may change it");
            let _ = s.apply_op(&op);
        };
        let server = |on: bool| CrdtPayload::ServerSettingChanged { key: VOICE_TEXT_CHAT_KEY.into(), value: on.to_string() };
        let channel = |mode: VoiceChat| CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode };
        assert!(s.channel_chat_open("vc"), "on by default");
        set(&mut s, server(false));
        assert!(!s.channel_chat_open("vc"), "the server's setting closes a room that follows it");
        assert!(s.channel_chat_open("tx"), "a text channel never closes");
        assert!(s.channel_chat_open("ghost"), "an unknown channel is left to the other rungs");
        set(&mut s, channel(VoiceChat::On));
        assert!(s.channel_chat_open("vc"), "a room overridden on stays open with the server off");
        set(&mut s, server(true));
        set(&mut s, channel(VoiceChat::Off));
        assert!(!s.channel_chat_open("vc"), "a room overridden off closes with the server on");
        set(&mut s, channel(VoiceChat::Server));
        assert!(s.channel_chat_open("vc"), "following the server again");
        let op = s.create_op(CrdtPayload::ChannelVoiceChatChanged { channel_id: "tx".into(), mode: VoiceChat::Off });
        let _ = s.apply_op(&op);
        assert!(s.channel_chat_open("tx"), "an override on a text channel closes nothing");

        set(&mut s, channel(VoiceChat::Off));
        set(&mut s, CrdtPayload::ChannelRemoved { channel_id: "vc".into() });
        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "vc".into(), name: "vc".into(), category: None, channel_type: "voice".into(),
        });
        let _ = s.apply_op(&op);
        assert_eq!(s.channels["vc"].voice_chat, VoiceChat::Server, "a deleted channel's override went with it");
    }

    /// #107: both voice chat writes need Manage Channels, not Manage Server, so a role
    /// holding only one of them gets exactly the matching half.
    #[test]
    fn voice_chat_setting_needs_manage_channels() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        for payload in [
            CrdtPayload::MemberAdded { peer_id: "alice".into(), display_name: "alice".into(), follow: None, ask: None },
            CrdtPayload::ChannelAdded { channel_id: "vc".into(), name: "vc".into(), category: None, channel_type: "voice".into() },
        ] {
            let op = s.create_op(payload);
            let _ = s.apply_op(&op);
        }
        let base = MemberRole::Member.default_permissions();
        for (bits, voice, other) in [(Permission::MANAGE_CHANNELS, true, false), (Permission::MANAGE_SERVER, false, true)] {
            let op = s.create_op(CrdtPayload::RolePermissionsChanged { role: "member".into(), permissions: base | bits });
            let _ = s.apply_op(&op);
            assert_eq!(s.setting_change_allowed("alice", VOICE_TEXT_CHAT_KEY, "false"), voice, "server setting with {bits:#x}");
            assert_eq!(s.setting_change_allowed("alice", "description", "x"), other, "another setting with {bits:#x}");
            let mut op = s.create_op(CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::Off });
            op.author = "alice".into();
            assert_eq!(s.op_allowed(&op), voice, "channel override with {bits:#x}");
        }
    }

    /// #107: a channel stored before the override existed reads as following the
    /// server, and one that follows it serializes without the field, byte for byte
    /// as older clients wrote it.
    #[test]
    fn voice_chat_field_is_backward_compatible() {
        let old = r#"{"channel_id":"vc","name":"vc","category":null,"channel_type":"voice"}"#;
        let ch: ChannelInfo = serde_json::from_str(old).expect("an old channel parses");
        assert_eq!(ch.voice_chat, VoiceChat::Server);
        assert!(!serde_json::to_string(&ch).unwrap().contains("voice_chat"));
        let off = ChannelInfo { voice_chat: VoiceChat::Off, ..ch };
        let json = serde_json::to_string(&off).unwrap();
        assert!(json.contains(r#""voice_chat":"off""#), "{json}");
        assert_eq!(serde_json::from_str::<ChannelInfo>(&json).unwrap().voice_chat, VoiceChat::Off);
        let payload = CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::On };
        let back: CrdtPayload = serde_json::from_str(&serde_json::to_string(&payload).unwrap()).unwrap();
        assert!(matches!(back, CrdtPayload::ChannelVoiceChatChanged { mode: VoiceChat::On, .. }));
    }

    // r1-vcchat107-review

    /// #107 review: a `voice_chat` value a newer client writes (a checkpoint, a join
    /// snapshot, a downgrade) must not make the whole server state unreadable.
    #[test]
    fn review_an_unknown_voice_chat_mode_keeps_the_state_loadable() {
        let mut s = test_state("s1".into(), "S".into(), "owner".into());
        let op = s.create_op(CrdtPayload::ChannelAdded {
            channel_id: "vc".into(), name: "vc".into(), category: None, channel_type: "voice".into(),
        });
        let _ = s.apply_op(&op);
        let op = s.create_op(CrdtPayload::ChannelVoiceChatChanged { channel_id: "vc".into(), mode: VoiceChat::Off });
        let _ = s.apply_op(&op);
        let json = serde_json::to_string(&s).unwrap();
        assert!(json.contains(r#""voice_chat":"off""#), "fixture: the override is stored");
        let newer = json.replace(r#""voice_chat":"off""#, r#""voice_chat":"members""#);
        let parsed = serde_json::from_str::<ServerState>(&newer);
        assert!(parsed.is_ok(), "one newer voice_chat value made the whole server state unreadable: {:?}", parsed.err());
    }

    /// A legacy joiner judges a keyless admission after a reset as the members do: its
    /// join snapshot keeps the retired keys that tell it a reset was made.
    #[test]
    fn a_legacy_joiner_refuses_a_keyless_admission_after_a_reset_as_its_members_do() {
        use crate::crdt::operations::JoinAsk;
        let (mut s, _owner) = owned_state("s1", "S", 1);
        for b in [1u8, 2] {
            let op = s.create_op(CrdtPayload::JoinKeySet { secret: JoinSecret(hex::encode([b; 32])) });
            let _ = s.apply_op(&op);
        }
        let joined = ServerState::accept_join_snapshot(s.lean_snapshot(), "s1", None).expect("a legacy snapshot");
        let kp = NativeKeypair::from_secret_bytes(&[47; 32]);
        let add = s.create_op(CrdtPayload::MemberAdded {
            peer_id: kp.peer_id(), display_name: "k".into(), follow: None, ask: Some(JoinAsk::sign("s1", 1, &kp)),
        });
        assert!(!s.op_allowed(&add), "precondition: the members refuse it");
        assert!(!joined.op_allowed(&add), "the legacy joiner admitted a keyless ask its members refuse");
    }
}

/// Drop all but the newest `keep` stamps of the removed elements of one scope; the
/// newest dropped stamp, if any.
fn drop_oldest_removed(map: &mut HashMap<String, HlcTimestamp>, removed: impl Fn(&String) -> bool, keep: usize) -> Option<HlcTimestamp> {
    let mut gone: Vec<(HlcTimestamp, String)> = map.iter().filter(|(k, _)| removed(k)).map(|(k, v)| (v.clone(), k.clone())).collect();
    let n = gone.len().checked_sub(keep).filter(|n| *n > 0)?;
    gone.sort();
    gone.truncate(n);
    for (_, k) in &gone {
        map.remove(k);
    }
    gone.pop().map(|(at, _)| at)
}

fn raise_floor(floor: &mut HlcTimestamp, at: &HlcTimestamp) {
    if at > floor {
        *floor = at.clone();
    }
}

#[cfg(test)]
#[path = "pin_tests.rs"]
mod pin_tests;
#[cfg(test)]
#[path = "pace_tests.rs"]
mod pace_tests;
#[cfg(test)]
#[path = "channel_cap_tests.rs"]
mod channel_cap_tests;
#[cfg(test)]
#[path = "member_bounds_tests.rs"]
mod member_bounds_tests;
#[cfg(test)]
#[path = "settings_tests.rs"]
mod settings_tests;
#[cfg(test)]
#[path = "pin_author_tests.rs"]
mod pin_author_tests;
#[cfg(test)]
#[path = "floor_tests.rs"]
mod floor_tests;
#[cfg(test)]
#[path = "table_014_tests.rs"]
mod table_014_tests;
#[cfg(test)]
#[path = "app_bound_tests.rs"]
mod app_bound_tests;
#[cfg(test)]
#[path = "nsfw_tests.rs"]
mod nsfw_tests;
#[cfg(test)]
#[path = "afk_voice_tests.rs"]
mod afk_voice_tests;
