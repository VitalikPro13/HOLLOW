//! When the base already decided an op: every element it writes carries a base stamp at or
//! after the op's clock, or the op falls outside its target's window, or the base's member
//! record holds the very event. Such an op drops at the door; any other one folds on top
//! of the base at its own clock (`crdt::fold`). One exhaustive match, so a new payload
//! does not compile until it is classified.

use std::collections::HashMap;

use serde::{Deserialize, Serialize};

use super::hlc::HlcTimestamp;
use super::members::{self, MemberEvent};
use super::operations::{CrdtOp, CrdtPayload as P};
use super::server_state::{parse_visibility, ChannelVisibility, ServerState};

type Stamp = Option<HlcTimestamp>;

/// The clock of the newest write to every element the LWW registers do not already date,
/// tombstones included. Carried by checkpoints; never shrinks.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Stamps {
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub channels: HashMap<String, ChannelStamps>,
    /// channel -> message -> newest pin or unpin.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub pins: HashMap<String, HashMap<String, HlcTimestamp>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub labels: HashMap<String, LabelStamps>,
    /// member -> label -> newest assignment or unassignment.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub assigned: HashMap<String, HashMap<String, HlcTimestamp>>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub emotes: HashMap<String, HlcTimestamp>,
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub stickers: HashMap<String, HlcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub layout: Stamp,
    /// joiner -> the withdrawals of its asks folded (`JoinWithdrawn`), oldest first.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub withdrawn: HashMap<String, Vec<Withdrawn>>,
    /// Count floors (HOL-SEC-260): the newest stamp a cadence checkpoint dropped from that
    /// scope's removed elements. A pin, emote or sticker ADD at or below it is decided.
    /// channel -> floor.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub pin_floor: HashMap<String, HlcTimestamp>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emote_floor: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sticker_floor: Stamp,
}

/// A base's floors as every judge site reads them: each the newest of the base's own and
/// its parent's, so a child written without them (0.14.x) still decides what its parent
/// did, one generation on (HOL-SEC-260).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Floors {
    pub elem: Stamp,
    pub pins: HashMap<String, HlcTimestamp>,
    pub emotes: Stamp,
    pub stickers: Stamp,
}

impl Floors {
    pub(crate) fn of(state: &ServerState) -> Self {
        let st = &state.stamps;
        Self { elem: state.cp_elem_floor.clone(), pins: st.pin_floor.clone(), emotes: st.emote_floor.clone(), stickers: st.sticker_floor.clone() }
    }

    /// These floors standing on `parent`'s.
    pub(crate) fn over(mut self, parent: &Floors) -> Self {
        let up = |mine: &mut Stamp, theirs: &Stamp| {
            if let Some(t) = theirs {
                raise(mine, t);
            }
        };
        up(&mut self.elem, &parent.elem);
        up(&mut self.emotes, &parent.emotes);
        up(&mut self.stickers, &parent.stickers);
        for (c, f) in &parent.pins {
            let mine = self.pins.entry(c.clone()).or_insert_with(|| f.clone());
            if f > mine {
                *mine = f.clone();
            }
        }
        self
    }

    /// Write these floors into a materialized state: what its own apply guard and a
    /// checkpoint it writes carry.
    pub(crate) fn write_into(&self, state: &mut ServerState) {
        state.cp_elem_floor = self.elem.clone();
        state.stamps.pin_floor = self.pins.clone();
        state.stamps.emote_floor = self.emotes.clone();
        state.stamps.sticker_floor = self.stickers.clone();
    }
}

/// Whether the element floor decides `payload` once it is dated at or below it: every
/// op that writes a channel, the layout, a pin, a label, an assignment, an emote, a
/// sticker or a grant. A public channel's opening is left out: the 0.15 rules refuse it
/// anyway, and the automatic close must still see a backdated one (HOL-SEC-272).
/// Exhaustive, so a new payload does not compile until it is classified.
pub(crate) fn element_op(payload: &P) -> bool {
    match payload {
        P::ChannelAdded { .. }
        | P::ChannelRemoved { .. }
        | P::ChannelRenamed { .. }
        | P::ChannelLayoutUpdated { .. }
        | P::MessagePinned { .. }
        | P::MessageUnpinned { .. }
        | P::PinnedPostAuthor { .. }
        | P::LabelCreated { .. }
        | P::LabelDeleted { .. }
        | P::LabelUpdated { .. }
        | P::LabelAssigned { .. }
        | P::LabelUnassigned { .. }
        | P::ChannelVisibilityChanged { .. }
        | P::ChannelPostingChanged { .. }
        | P::ChannelVisibilityLabelsChanged { .. }
        | P::ChannelPostingLabelsChanged { .. }
        | P::ChannelGrantSet { .. }
        | P::ChannelGrantRevoked { .. }
        | P::ChannelSlowModeChanged { .. }
        | P::ChannelMediaOnlyChanged { .. }
        | P::ChannelVoiceChatChanged { .. }
        | P::EmojiAdded { .. }
        | P::EmojiRemoved { .. }
        | P::StickerAdded { .. }
        | P::StickerRemoved { .. } => true,
        P::ChannelPublicChanged { is_public, .. } => !is_public,
        P::ServerCreated { .. }
        | P::ServerCheckpoint { .. }
        | P::ServerRenamed { .. }
        | P::ServerSettingChanged { .. }
        | P::JoinKeySet { .. }
        | P::JoinLock { .. }
        | P::ServerDeleted { .. }
        | P::MemberAdded { .. }
        | P::MemberRemoved { .. }
        | P::RoleChanged { .. }
        | P::NicknameChanged { .. }
        | P::TwitchUsernameChanged { .. }
        | P::StoragePledgeChanged { .. }
        | P::RolePermissionsChanged { .. }
        | P::MemberBanned { .. }
        | P::MemberUnbanned { .. }
        | P::MemberMuted { .. }
        | P::MemberUnmuted { .. }
        | P::DeviceRetired { .. }
        | P::SettleSign { .. }
        | P::FloorMark { .. }
        | P::JoinWithdrawn { .. }
        // An owner device on 0.15.2 cannot read a mark (nor one on 0.15.3 an AFK room), so the
        // floor it writes never decides one.
        | P::ChannelNsfwChanged { .. }
        | P::VoiceAfkChanged { .. } => false,
    }
}

/// One folded withdrawal: from `at` on, an ask of its joiner at or before `ask` admits
/// nobody. `by` is the member that recorded it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Withdrawn {
    pub ask: i64,
    pub at: HlcTimestamp,
    #[serde(default)]
    pub by: String,
}

/// Withdrawals kept per joiner. Each kept one spends a newer ask from a later point; past
/// the cap the oldest goes, and with it only what it alone spent before the next one.
pub(crate) const WITHDRAWN_PER_JOINER: usize = 8;
/// Withdrawals kept across every joiner, so neither the state nor a checkpoint grows
/// with them; past it the member that recorded the most gives way first.
pub(crate) const WITHDRAWN_MAX: usize = 1024;

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChannelStamps {
    /// The add that made the channel as it stands: a field write before it is moot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Stamp,
    /// Newest add or remove.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exist: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub name: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub posting: Stamp,
    /// `is_public`, which both visibility arms write too (HOL-SEC-094).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub public: Stamp,
    /// The newest `ChannelPublicChanged` that landed, and each visibility field's
    /// newest write before it: whether a late restriction spanned that write.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_vis: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub set_labels: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub visibility: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vis_labels: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub post_labels: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub slow: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub media: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Stamp,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct LabelStamps {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub created: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub exist: Stamp,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fields: Stamp,
}

impl Stamps {
    pub fn is_empty(&self) -> bool {
        *self == Self::default()
    }

    pub(crate) fn clamp(&mut self, max_ms: u64) -> usize {
        let mut n = 0;
        let mut one = |s: &mut HlcTimestamp| {
            if s.physical_ms > max_ms {
                s.physical_ms = max_ms;
                n += 1;
            }
        };
        for c in self.channels.values_mut() {
            for s in [
                &mut c.created, &mut c.exist, &mut c.name, &mut c.posting, &mut c.public, &mut c.set, &mut c.set_vis,
                &mut c.set_labels, &mut c.visibility, &mut c.vis_labels, &mut c.post_labels, &mut c.slow, &mut c.media,
                &mut c.voice,
            ]
            .into_iter()
            .flatten()
            {
                one(s);
            }
        }
        for l in self.labels.values_mut() {
            for s in [&mut l.created, &mut l.exist, &mut l.fields].into_iter().flatten() {
                one(s);
            }
        }
        for m in self.pins.values_mut().chain(self.assigned.values_mut()) {
            m.values_mut().for_each(&mut one);
        }
        self.emotes.values_mut().chain(self.stickers.values_mut()).for_each(&mut one);
        if let Some(s) = self.layout.as_mut() {
            one(s);
        }
        for w in self.withdrawn.values_mut().flatten() {
            one(&mut w.at);
        }
        self.pin_floor.values_mut().for_each(&mut one);
        for s in [&mut self.emote_floor, &mut self.sticker_floor].into_iter().flatten() {
            one(s);
        }
        n
    }

    /// Whether a withdrawal folded before `at` (any held one when `None`) spends
    /// `joiner`'s ask made at `ask`.
    pub(crate) fn spends(&self, joiner: &str, ask: i64, at: Option<&HlcTimestamp>) -> bool {
        self.withdrawn.get(joiner).is_some_and(|ws| ws.iter().any(|w| w.ask >= ask && at.is_none_or(|at| w.at < *at)))
    }

    /// Record `by`'s withdrawal of `joiner`'s asks up to `ask` from `at` on. Keeps only
    /// those no other one covers (an earlier point and a newer ask), at most
    /// [`WITHDRAWN_PER_JOINER`] per joiner and [`WITHDRAWN_MAX`] in all.
    pub(crate) fn withdraw(&mut self, joiner: &str, ask: i64, at: &HlcTimestamp, by: &str) {
        let ws = self.withdrawn.entry(joiner.to_string()).or_default();
        if ws.iter().any(|w| w.ask >= ask && w.at <= *at) {
            return;
        }
        ws.retain(|w| !(w.ask <= ask && w.at >= *at));
        let pos = ws.partition_point(|w| w.at < *at);
        ws.insert(pos, Withdrawn { ask, at: at.clone(), by: by.to_string() });
        while ws.len() > WITHDRAWN_PER_JOINER {
            let oldest = ws.iter().enumerate().min_by_key(|(_, w)| w.ask).map_or(0, |(i, _)| i);
            ws.remove(oldest);
        }
        self.trim_withdrawn();
    }

    /// Past [`WITHDRAWN_MAX`], the recorder holding the most gives up the withdrawal of
    /// its that spends the oldest ask: only members with kick rights record one, and one
    /// of them flooding pushes out its own. A pure function of the folded set, so every
    /// replica folding the same ops keeps the same ones.
    fn trim_withdrawn(&mut self) {
        let mut total: usize = self.withdrawn.values().map(Vec::len).sum();
        while total > WITHDRAWN_MAX {
            let mut shares: HashMap<&str, usize> = HashMap::new();
            for w in self.withdrawn.values().flatten() {
                *shares.entry(w.by.as_str()).or_default() += 1;
            }
            let Some(heaviest) = shares.into_iter().max_by(|a, b| a.1.cmp(&b.1).then(b.0.cmp(a.0))).map(|(by, _)| by.to_string()) else {
                return;
            };
            let Some((joiner, i)) = self
                .withdrawn
                .iter()
                .flat_map(|(j, ws)| ws.iter().enumerate().map(move |(i, w)| (j, i, w)))
                .filter(|(_, _, w)| w.by == heaviest)
                .min_by(|a, b| (a.2.ask, &a.2.at, a.0).cmp(&(b.2.ask, &b.2.at, b.0)))
                .map(|(j, i, _)| (j.clone(), i))
            else {
                return;
            };
            if let Some(ws) = self.withdrawn.get_mut(&joiner) {
                ws.remove(i);
                if ws.is_empty() {
                    self.withdrawn.remove(&joiner);
                }
            }
            total -= 1;
        }
    }
}

/// Whether `at` is newer than `stamp` (a write there still changes something).
pub(crate) fn newer(stamp: &Stamp, at: &HlcTimestamp) -> bool {
    stamp.as_ref().is_none_or(|s| at > s)
}

/// Raise `stamp` to `at`.
pub(crate) fn raise(stamp: &mut Stamp, at: &HlcTimestamp) {
    if newer(stamp, at) {
        *stamp = Some(at.clone());
    }
}

fn covered(stamp: &Stamp, at: &HlcTimestamp) -> bool {
    !newer(stamp, at)
}

/// A checkpoint's state as the base of a fold: what it decided, and how it dates it.
pub(crate) struct Judge<'a> {
    pub state: &'a ServerState,
    /// A checkpoint from before 0.14 carries no stamps: everything at or below its
    /// `covers` is decided, exactly 0.13's rule, applied once.
    pub covers: Option<&'a HlcTimestamp>,
    /// What an unstamped ancestor decided (`ServerState::cp_floor`): every op at or
    /// below it, as `covers` above.
    pub floor: Option<&'a HlcTimestamp>,
    /// The base's parent's `cp_retired`: a retire either lists is decided (section 8.2).
    pub parent_retired: &'a [String],
    /// The base's floors, maxed with its parent's ([`Floors`]); `None` judges by none.
    pub floors: Option<&'a Floors>,
}

/// Whether a floor decides `payload` once it is dated at or below it: anything but the
/// founding op, a checkpoint and a deletion, which have rules of their own, and an NSFW
/// mark or an AFK room, which an older owner device writes a floor over without having
/// read it.
pub(crate) fn below_floor_counts(payload: &P) -> bool {
    !matches!(
        payload,
        P::ServerCreated { .. }
            | P::ServerCheckpoint { .. }
            | P::ServerDeleted { .. }
            | P::ChannelNsfwChanged { .. }
            | P::VoiceAfkChanged { .. }
    )
}

impl Judge<'_> {
    /// Whether the base decides `op`. The founding op of a self-certifying id and a
    /// deletion are never decided; checkpoints are ordered by `crdt::fold`, not here.
    pub fn dominates(&self, op: &CrdtOp, genesis: bool) -> bool {
        let at = &op.hlc;
        if let Some(covers) = self.covers {
            return match &op.payload {
                P::ServerCreated { .. } => !genesis,
                P::ServerDeleted { .. } | P::ServerCheckpoint { .. } => false,
                _ => at <= covers,
            };
        }
        if self.floor.is_some_and(|f| at <= f) && below_floor_counts(&op.payload) {
            return true;
        }
        let none = Floors::default();
        let floors = self.floors.unwrap_or(&none);
        if floors.elem.as_ref().is_some_and(|f| at <= f) && element_op(&op.payload) {
            return true;
        }
        let s = self.state;
        let pin_floor = |c: &str| floors.pins.get(c).is_some_and(|f| at <= f);
        let reg_at = |r: Option<&HlcTimestamp>| r.is_some_and(|h| h >= at);
        match &op.payload {
            P::ServerCreated { .. } => !genesis,
            P::ServerCheckpoint { .. } | P::ServerDeleted { .. } => false,
            P::ServerRenamed { .. } => s.name.hlc() >= at,
            P::ServerSettingChanged { key, .. } => reg_at(s.settings.get(key).map(|r| r.hlc())),
            P::JoinKeySet { .. } => reg_at(s.join_secret.as_ref().map(|r| r.hlc())),
            P::RolePermissionsChanged { role, .. } => reg_at(s.role_permissions.get(role).map(|r| r.hlc())),
            P::MemberMuted { peer_id, .. } | P::MemberUnmuted { peer_id } => {
                reg_at(s.muted_members.get(peer_id).map(|r| r.hlc()))
            }
            P::ChannelGrantSet { channel_id, peer_id, .. } | P::ChannelGrantRevoked { channel_id, peer_id } => {
                reg_at(s.channel_grants.get(channel_id).and_then(|m| m.get(peer_id)).map(|r| r.hlc()))
                    || self.outside_channel(channel_id, at)
            }
            P::MemberUnbanned { peer_id } => reg_at(s.banned_members.get(peer_id).map(|r| r.hlc())),
            // A ban that found no span open at its clock wrote no event (HOL-SEC-265): its
            // register alone decides it, else a replayed ban would ride every log.
            P::MemberBanned { peer_id, .. } => {
                let remove = MemberEvent::Remove { at: at.clone() };
                reg_at(s.banned_members.get(peer_id).map(|r| r.hlc()))
                    && (self.holds_event(peer_id, &remove) || !members::bounded(&s.events_of(peer_id), &remove))
            }
            P::MemberAdded { peer_id, display_name, ask, .. } => {
                let ask = ask.as_ref().map_or(members::LEGACY_ASK, |a| a.at);
                let e = MemberEvent::Admit { at: at.clone(), by: op.author.clone(), ask, name: display_name.clone() };
                self.holds_event(peer_id, &e)
            }
            P::MemberRemoved { peer_id, .. } => {
                let e = if *peer_id == op.author {
                    MemberEvent::Leave { at: at.clone() }
                } else {
                    MemberEvent::Remove { at: at.clone() }
                };
                self.holds_event(peer_id, &e)
            }
            P::RoleChanged { peer_id, .. } => {
                reg_at(s.roles.get(peer_id).map(|r| r.hlc())) || self.before_window(peer_id, at)
            }
            P::NicknameChanged { peer_id, .. } => {
                reg_at(s.nicknames.get(peer_id).map(|r| r.hlc())) || self.before_window(peer_id, at)
            }
            P::TwitchUsernameChanged { peer_id, .. } => {
                reg_at(s.twitch_usernames.get(peer_id).map(|r| r.hlc())) || self.before_window(peer_id, at)
            }
            P::StoragePledgeChanged { peer_id, .. } => {
                reg_at(s.storage_pledges.get(peer_id).map(|r| r.hlc())) || self.before_window(peer_id, at)
            }
            P::ChannelAdded { channel_id, .. } | P::ChannelRemoved { channel_id } => {
                covered(&self.channel(channel_id, |c| &c.exist), at)
            }
            P::ChannelRenamed { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.name),
            P::ChannelPostingChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.posting),
            P::ChannelSlowModeChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.slow),
            P::ChannelMediaOnlyChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.media),
            P::ChannelVoiceChatChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.voice),
            P::ChannelPostingLabelsChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.post_labels),
            P::ChannelNsfwChanged { channel_id, .. } => {
                reg_at(s.settings.get(&super::limits::nsfw_key(channel_id)).map(|r| r.hlc())) || self.outside_channel(channel_id, at)
            }
            P::VoiceAfkChanged { channel_id, .. } => {
                reg_at(s.settings.get(super::limits::AFK_VOICE_KEY).map(|r| r.hlc())) || self.outside_channel(channel_id, at)
            }
            P::ChannelPublicChanged { channel_id, .. } => self.channel_field(channel_id, at, |c| &c.public),
            P::ChannelVisibilityChanged { channel_id, visibility } => {
                self.channel_field(channel_id, at, |c| &c.visibility)
                    && self.channel_field(channel_id, at, |c| &c.public)
                    && !s.late_restriction_closes(channel_id, parse_visibility(visibility) != ChannelVisibility::Everyone, false, at)
            }
            P::ChannelVisibilityLabelsChanged { channel_id, labels } => {
                self.channel_field(channel_id, at, |c| &c.vis_labels)
                    && self.channel_field(channel_id, at, |c| &c.public)
                    && !s.late_restriction_closes(channel_id, !labels.is_empty(), true, at)
            }
            P::ChannelLayoutUpdated { .. } => covered(&s.stamps.layout, at),
            // A count floor decides only an ADD: a late unpin of a live pin is judged by that
            // pin's kept stamp, so an admin's churn never suppresses it.
            P::MessagePinned { channel_id, message_id } => {
                reg_at(s.stamps.pins.get(channel_id).and_then(|m| m.get(message_id)))
                    || self.outside_channel(channel_id, at)
                    || pin_floor(channel_id)
            }
            P::MessageUnpinned { channel_id, message_id } => {
                reg_at(s.stamps.pins.get(channel_id).and_then(|m| m.get(message_id))) || self.outside_channel(channel_id, at)
            }
            // Decided once the base holds a later write of that pin, or an author bound to it,
            // or once compaction dropped its pin under the channel's count floor; a live pin's
            // companion never by a count floor.
            P::PinnedPostAuthor { channel_id, message_id, pin, .. } => {
                let kept = s.stamps.pins.get(channel_id).and_then(|m| m.get(message_id));
                kept.is_some_and(|h| h > pin)
                    || s.pinned_post_author.get(channel_id).and_then(|m| m.get(message_id)).is_some_and(|a| a.at >= *at)
                    || self.outside_channel(channel_id, at)
                    || (floors.pins.get(channel_id).is_some_and(|f| pin <= f) && kept != Some(pin))
            }
            P::LabelCreated { label_id, .. } | P::LabelDeleted { label_id } => {
                covered(&self.label(label_id, |l| &l.exist), at)
            }
            P::LabelUpdated { label_id, .. } => s.stamps.labels.get(label_id).is_some_and(|l| {
                covered(&l.fields, at)
                    || l.created.as_ref().is_some_and(|c| c > at)
                    || covered(&l.exist, at) && !s.labels.contains_key(label_id)
            }),
            P::LabelAssigned { label_id, peer_id } | P::LabelUnassigned { label_id, peer_id } => {
                reg_at(s.stamps.assigned.get(peer_id).and_then(|m| m.get(label_id)))
                    || covered(&self.label(label_id, |l| &l.exist), at)
            }
            P::EmojiAdded { name, .. } => reg_at(s.stamps.emotes.get(name)) || floors.emotes.as_ref().is_some_and(|f| at <= f),
            P::EmojiRemoved { name } => reg_at(s.stamps.emotes.get(name)),
            P::StickerAdded { hash, .. } => {
                reg_at(s.stamps.stickers.get(hash)) || floors.stickers.as_ref().is_some_and(|f| at <= f)
            }
            P::StickerRemoved { hash } => reg_at(s.stamps.stickers.get(hash)),
            P::JoinLock { link, door, grants } => {
                let owner = s.anchor_owner().unwrap_or_default();
                let by_owner = !owner.is_empty() && op.author == owner;
                s.join_lock.decides(link, door.as_ref(), grants, at, &owner, by_owner)
            }
            P::SettleSign { .. } => false,
            P::FloorMark { .. } => false,
            // The base already spends every ask it would, from no later a point.
            P::JoinWithdrawn { joiner, withdrawal } => s.stamps.withdrawn.get(joiner).is_some_and(|ws| {
                ws.iter().any(|w| w.ask >= withdrawal.at && w.at <= *at)
            }),
            P::DeviceRetired { .. } => {
                let id = hex::encode(op.content_hash());
                s.cp_retired.contains(&id) || self.parent_retired.contains(&id)
            }
        }
    }

    fn holds_event(&self, master: &str, e: &MemberEvent) -> bool {
        members::holds(&self.state.events_of(master), e)
    }

    /// A per-member register write dated before the member's current span, or while it
    /// is out after a span that ended later: a removal or re-admission voided it.
    fn before_window(&self, master: &str, at: &HlcTimestamp) -> bool {
        let Some(last) = self.state.member_record.get(master).and_then(|s| s.last()) else { return false };
        let from = last.from_hlc.clone().unwrap_or(HlcTimestamp { physical_ms: last.from_ms, counter: 0, actor: String::new() });
        if last.until_ms == u64::MAX {
            return *at < from;
        }
        let until = last.until_hlc.clone().unwrap_or(HlcTimestamp { physical_ms: last.until_ms, counter: 0, actor: String::new() });
        *at < until
    }

    fn channel(&self, id: &str, f: impl Fn(&ChannelStamps) -> &Stamp) -> Stamp {
        self.state.stamps.channels.get(id).and_then(|c| f(c).clone())
    }

    /// A channel field: its own stamp, or the channel was made again or removed after.
    fn channel_field(&self, id: &str, at: &HlcTimestamp, f: impl Fn(&ChannelStamps) -> &Stamp) -> bool {
        self.state.stamps.channels.get(id).is_some_and(|c| covered(f(c), at)) || self.outside_channel(id, at)
    }

    /// The channel was made again or removed after `at`.
    fn outside_channel(&self, id: &str, at: &HlcTimestamp) -> bool {
        let Some(c) = self.state.stamps.channels.get(id) else { return false };
        c.created.as_ref().is_some_and(|m| m > at) || covered(&c.exist, at) && !self.state.channels.contains_key(id)
    }

    fn label(&self, id: &str, f: impl Fn(&LabelStamps) -> &Stamp) -> Stamp {
        self.state.stamps.labels.get(id).and_then(|l| f(l).clone())
    }
}
