use std::collections::{HashMap, HashSet};
use std::time::Instant;

use serde::{Deserialize, Serialize};

// -- Shared handler-parameter shorthands --
// No SwarmContext struct: the borrow checker needs disjoint borrows, so the
// node modules pass state as individual parameters, and these aliases keep the
// resulting handler signatures short.

pub(crate) type ServerStates = HashMap<String, crate::crdt::server_state::ServerState>;
pub(crate) type WsCmdTx = tokio::sync::mpsc::UnboundedSender<crate::node::ws_client::WsCommand>;
pub(crate) type WsRoomPeers = HashMap<String, HashSet<String>>;
pub(crate) type GossipOverlays = HashMap<String, crate::node::gossip::GossipOverlay>;
pub(crate) type EventTx = tokio::sync::mpsc::Sender<NetworkEvent>;

// -- Security constants --

/// Maximum SDP payload size (64 KB). Realistic SDP is ~2-10 KB.
pub(crate) const MAX_SDP_SIZE: usize = 64 * 1024;

/// Maximum peers in a single PeerExchange gossip message.
pub(crate) const MAX_PEER_EXCHANGE_SIZE: usize = 50;

/// Maximum allowed TTL on an incoming gossip broadcast.
pub(crate) const MAX_BROADCAST_TTL: u8 = 8;

/// VC signaling sub-rate-limiter: burst capacity (per peer). Targeted SDP and ICE
/// count too, so it holds one join's ICE trickle from a machine with many adapters
/// (a three-adapter box sent 40 in one second); a flood is bounded by the refill.
pub(crate) const VC_SIGNAL_RATE_BURST: u32 = 100;
/// VC signaling sub-rate-limiter: refill rate (tokens per second per peer).
pub(crate) const VC_SIGNAL_RATE_REFILL: u32 = 10;

pub(crate) use super::dm_room::dm_room_code;

/// A discovered peer on the local network.
pub(crate) struct DiscoveredPeer {
    pub peer_id: String,
    pub addresses: Vec<String>,
}

/// A master-signed list of device peer_ids: the relay's inbox proof (the current
/// roster members, until ID-1R) and the 0.11 rows read once at the upgrade. Never
/// authority over which devices are an identity's; that is the roster
/// (`identity::roster`). The pubkey must derive to `master_peer_id`; `sig_b64` is the
/// master's signature over `device_list_signing_payload`.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct SignedDeviceList {
    #[serde(default)]
    pub master_pubkey_b64: String,
    #[serde(default)]
    pub master_peer_id: String,
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default)]
    pub revoked: Vec<String>,
    #[serde(default)]
    pub version: u64,
    #[serde(default)]
    pub sig_b64: String,
}

/// An order to destroy an identity's local data (design ID-1).
///
/// Self-authenticating on purpose: it travels the sibling lane, a friend's DM lane
/// and the relay's kill list, and none of those is trusted. The master signs it to
/// name the identity; the AUTHORITY is the recovery phrase: `sig_r` under the pinned
/// recovery key, or a device-signed order carrying a phrase-signed permission for that
/// device (`delegation`, the duress scope). An identity whose phrase was never typed on
/// 0.12 has no recovery key, and the master signature alone speaks for it.
/// `targets` empty = every device of the identity.
///
/// `issued_at_ms` is the signer's clock and is NEVER trusted as time: receivers
/// only compare it against their own link stamp and the last destroy they applied,
/// so a backdated replay can only ever be refused.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct DestroyIdentity {
    #[serde(default)]
    pub master_pubkey_b64: String,
    #[serde(default)]
    pub master_peer_id: String,
    #[serde(default)]
    pub issued_at_ms: i64,
    #[serde(default)]
    pub targets: Vec<String>,
    #[serde(default)]
    pub notify_friends: bool,
    #[serde(default)]
    pub sig_b64: String,
    /// Base64 recovery public key and its signature over the same payload.
    #[serde(default)]
    pub r_pub: String,
    #[serde(default)]
    pub sig_r: String,
    /// A device that holds a phrase-signed permission, and its signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub delegation: Option<DestroyDelegation>,
}

/// The phrase lets `device` order its identity destroyed (the duress scope).
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct DestroyDelegation {
    #[serde(default)]
    pub device: String,
    #[serde(default)]
    pub at_ms: i64,
    #[serde(default)]
    pub r_pub: String,
    /// The recovery key's signature over the permission.
    #[serde(default)]
    pub sig_r: String,
    /// The device's signature over the order.
    #[serde(default)]
    pub device_sig: String,
}

/// An Olm prekey bundle carried inside a friend request, so the handshake needs
/// no co-presence at all.
///
/// Not a [`HavenMessage::KeyBundle`]: that one is addressed to a recipient DEVICE
/// and expires in `KEY_EXCHANGE_SKEW_SECS`, while a carried bundle is addressed
/// to a MASTER (a stranger has no device of ours to name) and must survive a
/// relay mailbox, so it gets its own age bound and its own domain-separated
/// signing payload. Replay protection is the one-time key being single-use.
///
/// SECURITY: `verify_carried_bundle` requires the DEVICE signature over
/// `carried_bundle_signing_payload` AND that device to appear in the sender's
/// master-signed device list, so master -> device list -> device key -> bundle
/// -> Olm keys is unbroken, exactly like the live path.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct CarriedBundle {
    /// Sender device's Olm Curve25519 identity key (base64).
    #[serde(default)]
    pub identity_key: String,
    /// A FRESH one-time key minted for this request (base64).
    #[serde(default)]
    pub one_time_key: String,
    /// Recipient MASTER peer id (NOT a device) this bundle is addressed to.
    #[serde(default)]
    pub to_master: String,
    /// Unix SECONDS (not millis) the bundle was minted.
    #[serde(default)]
    pub ts: i64,
    /// Sender DEVICE signature over the carried payload (base64).
    #[serde(default)]
    pub sig_b64: String,
    /// Sender DEVICE Ed25519 pubkey protobuf (base64) -> derives the sender device id.
    #[serde(default)]
    pub device_pk_b64: String,
}

/// A profile CARD: the name and avatar a person shows to someone it is not close to
/// (A28), signed by its MASTER apart from the rest of the profile
/// (`crypto_handler::card_signing_payload`), so it verifies without it.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct SignedCard {
    #[serde(default)]
    pub master: String,
    #[serde(default)]
    pub display_name: String,
    /// Hex SHA-256 of the avatar still; empty = no avatar.
    #[serde(default)]
    pub avatar_hash: String,
    #[serde(default)]
    pub updated_at: i64,
    #[serde(default)]
    pub sig: String,
    #[serde(default)]
    pub pk: String,
    /// The stream overlay field, signed on its own (`overlay::verify_field`), not by
    /// the card: a meeting peer or pending friend sees only the card.
    /// Boxed: a card rides inline in several message variants, and every swarm future
    /// holding one grows with it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stream_overlay: Option<Box<OverlayField>>,
}

/// The `stream_overlay` field (#97): `off`, `show` or `share:<look stamp>`, with its
/// OWN master signature over (master, `at`, value), outside `hollow-profile2` and
/// `hollow-card1` so every shipped profile and card signature still verifies.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct OverlayField {
    #[serde(default)]
    pub value: String,
    /// When the field last changed (ms): the newest wins, never an older one.
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub sig: String,
    /// The master public key (base64 protobuf); it must derive the master.
    #[serde(default)]
    pub pk: String,
}

/// The `background` profile field (#187, `node::profile_background`): a version 1 value or
/// `""`, with its OWN master signature for exactly the profile it rides with. `at` is the
/// `updated_at` of the edit that CHOSE the value: a profile that carries an old choice on
/// must not pass for a new one.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct BackgroundField {
    #[serde(default)]
    pub value: String,
    #[serde(default)]
    pub at: i64,
    #[serde(default)]
    pub sig: String,
}

/// A [`SignedCard`] and a thumbnail of its avatar, sealed to one friend-request target
/// under a key only the two identities can derive (`profile_card::seal_for`): the
/// relay that carries the request never reads the name or sees the face.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct SealedCard {
    #[serde(default)]
    pub nonce: String,
    #[serde(default)]
    pub ct: String,
}

/// One conversation's read pointer as siblings exchange it. `key` is the
/// `seen:` suffix (`dm:<master>` or `ch:<server>:<channel>`), `ts` the seen
/// message's millisecond timestamp so a device that lacks that exact row can
/// still place the pointer.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct ReadMarker {
    #[serde(default)]
    pub key: String,
    #[serde(default)]
    pub message_id: String,
    #[serde(default)]
    pub ts: i64,
}

/// One friend entry shared between an identity's own devices: relationship
/// metadata only, never message history. See `HavenMessage::FriendListSync`.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct FriendListEntry {
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub status: String,
    #[serde(default)]
    pub direction: String,
    #[serde(default)]
    pub requested_at: i64,
    /// Our accept, where it sorts after the request (`social::note_accept`): it weighs
    /// our own removals, while the friend's removals weigh the request alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub accepted_at: Option<i64>,
    /// The friend's roster as the sharing device holds it, so a device that lost its
    /// database places the friend's devices. Verified on its own on arrival.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub roster: Option<crate::identity::roster::Roster>,
}

/// A friendship our identity ended, as our own devices tell each other: whose, and
/// when it ended (ms).
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub(crate) struct FriendRemoval {
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub at: i64,
    /// Set when the friend ended it: the end their removal named, which ends every
    /// friendship stamped before it, whatever our accept of it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub theirs: Option<i64>,
}

/// A block (or its lifting) our identity made, as our own devices tell each other:
/// whose, which way, and when (ms). The newest of a master's entries wins.
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct BlockEntry {
    #[serde(default)]
    pub peer_id: String,
    #[serde(default)]
    pub blocked: bool,
    #[serde(default)]
    pub at: i64,
}

/// What one of our devices is doing that rules out a second call for the whole
/// identity: a DM call (`with` = the friend's master), a voice channel (`with` =
/// the server, `channel` set) or a meeting (`with` = the conference id).
#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub(crate) struct CallPresence {
    #[serde(default)]
    pub kind: String,
    #[serde(default)]
    pub with: String,
    #[serde(default)]
    pub channel: String,
    /// When the call connected; 0 while it still rings or connects.
    #[serde(default)]
    pub started_ms: i64,
}

/// A copy of an MLS group as its holder states it, the fields of an `MlsEpochProbe`.
#[derive(Clone, Debug, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct EpochView {
    pub epoch: u64,
    pub epoch_auth: String,
    #[serde(default)]
    pub standing: bool,
}

/// One row of the personal emote set as shared between SIBLINGS. An empty
/// `hash` is a tombstone: the name was removed at `added_at`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PersonalEmoteEntry {
    pub name: String,
    #[serde(default)]
    pub hash: String,
    #[serde(default)]
    pub animated: bool,
    #[serde(default)]
    pub source: String,
    #[serde(default)]
    pub added_at: i64,
}

/// An album id behind one pointer: these enums sit by value in the swarm's async
/// frames, which already brush the tokio worker stack (a `String` overflowed it).
#[allow(clippy::box_collection)]
pub(crate) type BoxedAlbumId = Box<String>;

/// A v4 blob pin behind one pointer, for the same reason as [`BoxedAlbumId`].
#[allow(clippy::box_collection)]
pub(crate) type BoxedPin = Box<String>;

/// A v4 extension map behind one pointer.
pub(crate) type BoxedExt = Box<super::signed_ext::SignedExt>;

/// Events emitted by the network node.
pub(crate) enum NetworkEvent {
    PeerDiscovered { peer: DiscoveredPeer },
    PeerExpired { peer_id: String },
    PeerDisconnected { peer_id: String },
    RoomCleared,
    Listening { address: String },
    MessageReceived { from_peer: String, text: String, timestamp: i64, message_id: String, reply_to_mid: String, link_preview: Option<LinkPreviewRef>, signature: Option<String>, public_key: Option<String>,
        album_id: Option<BoxedAlbumId>,
        /// True when this DM is our OWN message echoed from a sibling device: then
        /// `from_peer` is the recipient master and Dart must render it as outgoing.
        is_own: bool,
        /// The row already existed (a sync batch, pending drain or fetch-node insert
        /// beat this delivery). Still emitted so an open chat renders it; Dart must
        /// skip unread increments and notifications.
        duplicate: bool },
    ChannelMessageReceived { server_id: String, channel_id: String, from_peer: String, text: String, timestamp: i64, message_id: String, reply_to_mid: String, link_preview: Option<LinkPreviewRef>, signature: Option<String>, public_key: Option<String>,
        album_id: Option<BoxedAlbumId>,
        /// The post mentions us (`node/mentions.rs`: @everyone, one of our names, a
        /// reply to our post); Dart's mentions-only gates read this, never the text.
        mentions_me: bool,
        /// Same contract as [`NetworkEvent::MessageReceived::duplicate`].
        duplicate: bool,
        /// Authored by ANY of our own devices (a sibling echo or catch-up of our
        /// own post). Dart marks the channel read instead of counting it unread.
        is_own: bool },
    MessageSent { to_peer: String, message_id: String, timestamp: i64, signature: Option<String>, public_key: Option<String> },
    ChannelMessageSent { server_id: String, channel_id: String, message_id: String, timestamp: i64, signature: Option<String>, public_key: Option<String> },
    MessageSendFailed { to_peer: String, error: String },
    SessionEstablished { peer_id: String },
    Error { message: String },
    // -- CRDT events --
    ServerCreated { server_id: String, name: String },
    ServerUpdated { server_id: String },
    /// Emote bytes arrived and were cached; Dart invalidates its hash-keyed cache.
    EmoteAssetsReceived { hashes: Vec<String> },
    /// A sibling changed the personal emote set; Dart re-reads its emote list.
    PersonalEmotesUpdated,
    /// A server we own left a join ask unanswered: the day's room for brand-new identities
    /// is taken (HOL-SEC-264). At most once a day per server, on owner devices only.
    JoinsWaiting { server_id: String },
    /// A server we own could not write its checkpoint: the state no longer fits one
    /// (HOL-SEC-260). At most once a day per server, on owner devices only.
    CheckpointTooLarge { server_id: String },
    ChannelAdded { server_id: String, channel_id: String, name: String, channel_type: String },
    ChannelRemoved { server_id: String, channel_id: String },
    ChannelRenamed { server_id: String, channel_id: String, new_name: String },
    ServerDeleted { server_id: String },
    MemberJoined { server_id: String, peer_id: String },
    MemberLeft { server_id: String, peer_id: String },
    SyncCompleted { server_id: String, ops_applied: u32 },
    /// `quiet`: a join our other device re-shared rather than one just made;
    /// `from_sibling`: a join our other device started, not this one.
    ServerJoined { server_id: String, name: String, quiet: bool, from_sibling: bool },
    ServerJoinFailed { server_id: String, reason: String },
    /// The live window elapsed with nobody there to answer, so the request was
    /// parked in the server room's join ring. Not a failure; the UI shows a tile.
    ServerJoinParked { server_id: String },
    /// `state` is one of `rejected`, `admitted`, `ready`, `discarded`; `reason`
    /// carries the reject reason and is empty otherwise.
    PendingJoinUpdated { server_id: String, state: String, reason: String },
    MessageSyncStarted { server_id: String, peer_id: String },
    MessageSyncCompleted { server_id: String, new_message_count: u32 },
    MessageSyncFailed { server_id: String, error: String },
    /// `older`: a newest-first fill's line, `received_count` = rows landed so far in it,
    /// `reached` = how far down its span (0..1, `None` = unknown), `done` = it ended.
    MessageSyncProgress { server_id: String, channel_id: String, received_count: u32, total_count: u32, older: bool, reached: Option<f64>, done: bool },
    RoleChanged { server_id: String, peer_id: String, new_role: String },
    DmSyncCompleted { peer_id: String, new_message_count: u32 },
    /// A conversation's newest-first fill (`dm_fill_progress`): `loaded` = rows its fill
    /// pages took in so far, `reached` = how far down its span (0..1, `None` = unknown),
    /// `done` = it ended.
    DmHistoryProgress { peer_id: String, loaded: u32, reached: Option<f64>, done: bool },
    // -- Profile events --
    ProfileUpdated { peer_id: String },
    /// A device list was ingested for `master_peer_id`; Dart invalidates its
    /// device-to-identity map so attribution updates.
    DeviceListUpdated { master_peer_id: String },
    /// A sibling device reported where its reading stands (issue #80). Dart
    /// advances its own seen pointers, never regressing them, via the store.
    ReadMarkersReceived { markers: Vec<ReadMarker> },
    /// A contact's identity changed: a new device joined it, or one of their
    /// devices re-keyed. `peer_id` is the MASTER, `kind` a
    /// `security_alerts::KIND_*` constant. Emitted once per distinct fact, so a
    /// dismissed warning stays dismissed across reconnects.
    SecurityAlert { peer_id: String, kind: String, detail: String, created_at: i64 },
    /// A current device removed THIS one from the identity. Everyone else stopped
    /// counting it at once; Dart locks the app and erases it at `wipe_at_ms` unless
    /// the recovery phrase is typed.
    DeviceRemoved { by: String, wipe_at_ms: i64 },
    /// A recovery kept this device after all: the lock lifts.
    DeviceRestored,
    /// A device asked to join our identity with nobody vouching (a restored backup).
    /// It joins in seven days unless one of our devices refuses.
    PendingDeviceAsking { device_peer_id: String },
    /// A verified `DestroyIdentity` for OUR OWN master arrived (sibling lane, DM
    /// lane or the relay's kill list). Dart runs the wipe and relaunches; `scope`
    /// is `device` | `device_revoke` | `identity`.
    DestroyReceived { scope: String },
    /// A FRIEND told us their identity was destroyed. Their verified flag is
    /// already cleared; Dart shows the conversation banner.
    IdentityDestroyedByFriend { master_peer_id: String, issued_at_ms: i64 },
    // -- Message editing events --
    ChannelMessageEdited { server_id: String, channel_id: String, message_id: String, new_text: String, edited_at: i64, signature: Option<String>, public_key: Option<String> },
    DmMessageEdited { peer_id: String, message_id: String, new_text: String, edited_at: i64, signature: Option<String>, public_key: Option<String> },
    // -- Late link-preview events (issue #45) --
    // Deliberately NOT an edit event: `edited_at` is untouched, so the bubble must
    // not grow an "(edited)" badge because its preview arrived late.
    ChannelLinkPreviewUpdated { server_id: String, channel_id: String, message_id: String, preview: Option<LinkPreviewRef> },
    DmLinkPreviewUpdated { peer_id: String, message_id: String, preview: Option<LinkPreviewRef> },
    // -- Message deletion events --
    ChannelMessageDeleted { server_id: String, channel_id: String, message_id: String, deleted_at: i64 },
    DmMessageDeleted { peer_id: String, message_id: String, deleted_at: i64 },
    // -- Emoji reaction events --
    ChannelReactionAdded { server_id: String, channel_id: String, message_id: String, emoji: String, reactor: String, added_at: i64 },
    DmReactionAdded { peer_id: String, message_id: String, emoji: String, reactor: String, added_at: i64 },
    ChannelReactionRemoved { server_id: String, channel_id: String, message_id: String, emoji: String, reactor: String, removed_at: i64 },
    DmReactionRemoved { peer_id: String, message_id: String, emoji: String, reactor: String, removed_at: i64 },
    // -- Friend events --
    FriendRequestReceived { peer_id: String },
    FriendRequestAccepted { peer_id: String },
    FriendRequestRejected { peer_id: String },
    FriendRemoved { peer_id: String },
    /// A sibling sent our identity's friend list and we inserted `count` new rows.
    FriendsBackfilled { count: u32 },
    /// Friend requests turned away for a full share started or stopped waiting.
    FriendRequestsWaitingChanged,
    /// One of our own devices blocked or unblocked someone: the block list changed.
    BlockListChanged,
    /// Which servers this device hides as age-restricted may have changed: the
    /// identity's choice arrived, or a server caught up. `allowed` = shown here.
    AgeGateChanged { allowed: bool },
    // -- Conference events (see node/conference.rs + reports/shipped/voice-and-media/CONFERENCES_PLAN.md) --
    /// (Host) a stranger is at the door. Blocklist already applied at ingest;
    /// `avatar_hash` is a hash, never blob bytes.
    ConferenceJoinRequestReceived { conf_id: String, peer_id: String, display_name: String, avatar_hash: String },
    /// (Joiner) the host declined us / wrong access code / meeting gone.
    ConferenceJoinDenied { conf_id: String, reason: String },
    /// (Joiner) lobby banner: whose meeting we're waiting for.
    ConferenceLobbyInfo { conf_id: String, host_peer_id: String, host_name: String, host_avatar_hash: String },
    /// (Joiner) our MLS Welcome for the conf group landed — we're in.
    ConferenceAdmitted { conf_id: String },
    /// RAM-only conference chat line (never persisted, no unread machinery).
    ConferenceChatMessage { conf_id: String, sender_peer_id: String, text: String, timestamp: i64 },
    /// The meeting ended. Dart validates `by_peer_id` against the known host.
    ConferenceEnded { conf_id: String, by_peer_id: String },
    /// (Member) we were removed from the meeting by the host.
    ConferenceKicked { conf_id: String, by_peer_id: String },
    // -- Temporary nickname events --
    NicknameClaimed { nickname: String },
    NicknameReleased,
    NicknameClaimFailed { error: String },
    NicknameResolveFailed { nickname: String, error: String },
    /// A nickname we looked up belongs to `master_id`, who signed the claim. Nothing
    /// is sent until the person confirms (`SendFriendRequest`).
    NicknameResolved { nickname: String, master_id: String },
    // -- Relay connection events --
    RelayDisconnected,
    /// The WS relay connection was (re)established and authenticated. The UI
    /// shows real "Connected" only after this — not on local node start.
    RelayConnected,
    /// A WS connect attempt is in progress. `reconnecting` is true when this
    /// follows a prior drop (backoff retry), false for the initial connect.
    RelayConnecting { reconnecting: bool },
    /// The socket dropped but the relay holds our session: Reconnecting, nothing is
    /// lost.
    RelaySuspended,
    /// How far our clock sits from the relay's (relay minus ours, seconds).
    RelayClockOffset { offset_secs: Option<i64> },
    ChannelNotificationHint {
        server_id: String, channel_id: String, from_peer: String,
        message_id: String,
        /// Same contract as [`NetworkEvent::ChannelMessageReceived::mentions_me`], judged
        /// on the names the sender listed.
        mentions_me: bool,
    },
    // -- Typing indicator events --
    TypingStarted { peer_id: String, server_id: String, channel_id: String },
    // -- Presence events --
    PeerStatusChanged { peer_id: String, status: String },
    // -- Pinned message events --
    MessagePinned { server_id: String, channel_id: String, message_id: String },
    MessageUnpinned { server_id: String, channel_id: String, message_id: String },
    // -- File transfer events --
    FileHeaderReceived {
        file_id: String,
        file_name: String,
        size_bytes: u64,
        is_image: bool,
        width: Option<u32>,
        height: Option<u32>,
        message_id: String,
        sender_id: String,
        server_id: String,    // empty for DMs
        channel_id: String,   // peer_id for DMs
        /// Present when this FileHeader is the thumbnail for a vault video.
        video_thumb: Option<VideoThumbRef>,
        /// Tiny base64 WebP placeholder shown blurred under the Download button.
        /// None for non-images and pre-0.9.4 senders.
        thumb_b64: Option<String>,
    },
    FileProgress {
        file_id: String,
        chunks_received: u32,
        total_chunks: u32,
    },
    FileCompleted {
        file_id: String,
        disk_path: String,
    },
    FileFailed {
        file_id: String,
        error: String,
    },
    /// Honest file-card state for a file whose bytes are not on disk. `state` is
    /// one of "requesting" | "waiting" | "gone" | "expired"; `peer_id` is the
    /// MASTER it is about ("" when none): the holder being asked, the offline DM
    /// counterparty, or the peer that answered that it does not have the file.
    FileAvailability {
        file_id: String,
        state: String,
        peer_id: String,
    },
    /// Time-limited TURN credentials from the relay over the authed WS. Rust owns
    /// the refresh cadence (on connect, then every 50 minutes).
    TurnCredentials { username: String, password: String, ttl: u64, uris: Vec<String> },
    /// The relay's advertised media forwarder. Static relay config, refreshed only
    /// on each (re)connect.
    MediaForwarderInfo { peer_id: String, online: bool },
    // -- Multi-device link snapshot events --
    /// (Populated device) our link code was claimed on the relay; show it with a
    /// countdown for the empty device to enter.
    LinkCodeClaimed { code: String },
    /// (Populated/empty) A link-code claim or resolve failed (taken / invalid /
    /// not_found / expired).
    LinkCodeError { error: String, code: String },
    /// A device that typed our link code asks to be linked. `peer_id` is the device
    /// it connects as today; `kind` is "desktop" or "phone" (or empty), all the
    /// confirm prompt says about it.
    SiblingLinkAvailable {
        peer_id: String,
        their_msg_count: u32,
        their_friend_count: u32,
        their_has_profile: bool,
        kind: String,
    },
    /// Real-time progress of an inbound link snapshot transfer (drives the bar).
    LinkProgress {
        link_id: String,
        bytes_received: u64,
        total_bytes: u64,
    },
    /// The inbound snapshot was decrypted and imported; the counts are post-import.
    LinkComplete {
        link_id: String,
        msg_count: u32,
        friend_count: u32,
        server_count: u32,
    },
    /// The link snapshot transfer/decrypt/import failed.
    LinkFailed {
        link_id: String,
        error: String,
    },
    /// (Sender) the snapshot is fully queued to the target, so the sender can close
    /// its dialog. It does NOT restart; its own DB is intact.
    LinkPushComplete {
        bytes: u64,
    },
    // -- Vault shard events --
    ShardStored { server_id: String, content_id: String, shard_index: u16, from_peer: String },
    ShardStoreAckReceived { server_id: String, content_id: String, shard_index: u16, success: bool, error: String },
    ShardStoreFailed { server_id: String, content_id: String, shard_index: u16, target_peer: String, error: String },
    ShardDeleted { server_id: String, content_id: String },
    ShardReceived { server_id: String, content_id: String, shard_index: u16, from_peer: String },
    ShardRequestFailed { server_id: String, content_id: String, shard_index: u16, error: String },
    // -- Vault upload pipeline events --
    VaultUploadProgress { server_id: String, content_id: String, phase: String, progress: f32 },
    VaultUploadComplete { server_id: String, content_id: String, channel_id: String },
    VaultUploadFailed { server_id: String, content_id: String, error: String },
    // -- Vault download pipeline events --
    VaultDownloadProgress { server_id: String, content_id: String, phase: String, progress: f32 },
    VaultDownloadComplete { server_id: String, content_id: String, disk_path: String },
    VaultDownloadFailed { server_id: String, content_id: String, error: String },
    // -- Vault rebalancing events --
    RebalanceStarted { server_id: String, shards_to_move: u32 },
    RebalanceProgress { server_id: String, moved: u32, total: u32 },
    RebalanceCompleted { server_id: String },
    // -- Vault guard events --
    VaultUploadReplicationFallback { server_id: String, content_id: String, online: usize, needed: usize },
    // -- Connection status events --
    KeyExchangeStarted { peer_id: String },
    KeyExchangeProgress { peer_id: String, stage: String },
    // -- WebRTC events --
    WebRtcSignal { peer_id: String, signal_type: String, payload: String, conn_id: String },
    /// Tell Dart to send a file over WebRTC data channel.
    WebRtcSendFile { peer_id: String, transfer_id: String, file_path: String, total_size: u64, kind: String, shard_index: u16 },
    // -- Voice call events --
    CallSignal { peer_id: String, signal_type: String, payload: String },
    /// One of our other devices entered or left a call, a voice channel or a
    /// meeting; `active` false means it is free (or gone).
    SiblingCallState { device: String, active: bool, kind: String, with: String, channel: String, started_ms: i64 },
    /// A sibling told us what kind of device it is ("desktop" or "phone").
    DeviceKindsChanged,
    /// A prune (this device's history window or a server's retention) deleted rows of
    /// these channels.
    ChannelHistoryPruned { channels: Vec<crate::storage::messages::PrunedChannel> },
    // -- Voice channel events --
    /// `is_self` = this is OUR OWN join or leave, set by the emitting handler. Dart
    /// must branch on it and never compare `peer_id` against a local id: the
    /// participant set is keyed by ROUTABLE DEVICE ids.
    VoiceChannelJoined { server_id: String, channel_id: String, peer_id: String, is_self: bool },
    VoiceChannelLeft { server_id: String, channel_id: String, peer_id: String, is_self: bool },
    /// `by` (a master) moves this device from the room it sits in to `to`, judged by
    /// `voice_move::hear`; the app does the leave and the join.
    VoiceMoveAsked { server_id: String, from: String, to: String, by: String },
    VoiceChannelSignal { server_id: String, channel_id: String, peer_id: String, signal_type: String, payload: String },
    // -- Media forwarder events (media forwarding step 3) --
    /// A client-bound `fwd_*` signal from a media forwarder. Dart gates on
    /// "from_peer is the discovered forwarder AND origin is watched+assigned";
    /// Rust only enforces the SDP size cap here.
    ForwarderSignal { from_peer: String, signal_type: String, payload: String },
    // -- Gossip relay tree events --
    GossipConnect { peer_id: String },
    GossipDisconnect { peer_id: String },
    GossipRelayFile {
        broadcast_id: String,
        ttl: u8,
        origin_peer_id: String,
        file_path: String,
        total_size: u64,
        kind: String,
        shard_index: u16,
        exclude_peer_id: String,
        server_id: String,
        channel_id: String,
    },
    /// Tell Dart to send a small gossip frame (`GossipCrdtOp` JSON, type byte 0x04
    /// on 'hollow-data') to each target's open data channel, so CRDT ops flood
    /// peer-to-peer instead of paying the relay's O(N) egress.
    GossipRelayOp {
        targets: Vec<String>,
        payload: Vec<u8>,
    },
    /// Voice channel mode changed (mesh <-> gossip).
    VoiceChannelModeChanged {
        server_id: String,
        channel_id: String,
        mode: String,
        gossip_neighbors: Vec<String>,
    },
    /// MLS epoch changed, so the SFrame key needs rotation. `channel_id` is
    /// `Some(cid)` when the key belongs to a restricted channel's MLS SUBGROUP and
    /// Dart applies it only to that channel's cryptor; `None` = the server group.
    MlsEpochChanged {
        server_id: String,
        epoch: u64,
        sframe_key: Vec<u8>,
        channel_id: Option<String>,
    },
    // -- Recovery pool events (Evidence Recovery) --
    RecoveryPoolCreated { server_id: String, invite_link: String },
    RecoveryPoolJoined { server_id: String },
    RecoveryPoolJoinFailed { server_id: String, reason: String },
    RecoveryPoolMemberJoined { server_id: String, peer_id: String },
    RecoveryPoolMemberLeft { server_id: String, peer_id: String },
    RecoveryPoolStatus { server_id: String, total_files: u32, reconstructable: u32, partial: u32, no_shards: u32, progress_pct: f32 },
    RecoveryPoolShardTransferred { server_id: String, content_id: String, shard_index: u16 },
    RecoveryPoolFileRecovered { server_id: String, content_id: String, disk_path: String },
    RecoveryPoolStopped { server_id: String },
    // -- License key events --
    LicenseError { reason: String },
    // -- Relay operator denylist (t14-deny) --
    /// This relay does not carry the server or meeting (`conf:{id}`); nothing was deleted.
    ServerUnavailable { server_id: String },
    /// This relay carries it again.
    ServerAvailable { server_id: String },
    /// The server's owner says it lives on `relay`, not the relay we dial: nothing for it
    /// leaves here (`home_relay`). `None` once it lives on ours again; `owned` = ours.
    ServerElsewhere { server_id: String, relay: Option<String>, owned: bool },
    /// This relay refuses our login (`account_denied`) or our network (`network_denied`).
    RelayDenied { kind: String },
    // -- Twitch verification events --
    TwitchJoinRejected { server_id: String, reason: String },
    // -- Room budget events --
    RoomBudgetUpdate { joined: u32, limit: u32 },
    RoomCapHit { room: String },
    // -- Stream overlay (#97) --
    /// A look for `master` arrived (theirs, or ours from a sibling): reload it.
    OverlayLookReceived { master: String },
    /// `master` turned "Let others show me" off: they left our overlay and everything
    /// we held for them is gone.
    OverlayPersonRemoved { master: String },
    /// `master`'s stream overlay field changed (ours too, from a sibling).
    OverlayFieldChanged { master: String },
    // -- Stream overlay server (#97) --
    /// The saved port was busy, so the overlay moved and every OBS link changed.
    OverlayPortChanged { port: u16 },
    /// How many overlay pages hold an event stream open right now.
    OverlayStreamsChanged { open: u32 },
    // -- History peek (e15-t5) --
    /// The one answer to a `PeekChannelHistory` command: rows another member holds past
    /// this device's history window, judged and kept in memory only (never stored).
    ChannelOlderPage(Box<super::history_peek::PeekPage>),
    // -- Live changes to peeked rows (e15-t5b) --
    /// The author deleted or edited a row Dart shows from a peek, verified as a kept
    /// row's change would be. Only the peek caches hear it.
    ChannelPeekedChanged(Box<super::history_peek::PeekedChange>),
    /// The answer to a `PeekPinned` command: the pinned posts found (all events but the
    /// last end `More`), read-only and in memory only.
    ChannelPinnedPage(Box<super::history_peek::PeekPage>),
    // -- Storage node offers (S3) --
    /// A friend offered its storage node and our default is to ask.
    NodeOfferReceived { owner: String },
    /// Something about the node link with `peer` changed: an offer, a choice or health.
    NodeLinkChanged { peer: String },
    /// Our own storage node setting changed on another of our devices.
    OwnNodeChanged { by_device: String },
    /// `friend` answered a storage node offer this identity never made: the friend's
    /// word, raised at most once per friend a day (F10).
    NodeForeignOffer { friend: String },
    // -- Media budget (S10) --
    /// The media budget took these files' bytes (at most 64 per event); their cards
    /// now read "removed from this device", and a tap fetches them again.
    MediaEvicted { file_ids: Vec<String> },
    // -- Storage node placement (S7, `blob_place`) --
    /// One of this device's own files moved on its way to our storage node: a state change,
    /// or progress at most once a second. `why` is the fixed vocabulary of `blob_place`.
    FilePlacement { file_id: String, state: String, why: Option<String>, sent: u64, total: u64, node_only: bool },
    /// A large send's one pass (`large_send`) runs (`done` false; progress at most once a
    /// second) or ended: quitting meanwhile loses the send, so a phone holds the app up.
    LargePass { message_id: String, name: String, sent: u64, total: u64, done: bool },
}

pub(crate) struct SendFilePayload {
    pub peer_id: Option<String>,
    pub server_id: Option<String>,
    pub channel_id: Option<String>,
    pub file_path: String,
    pub message_id: String,
    pub message_text: String,
    pub vthumb: Option<VideoThumbRef>,
    pub override_width: Option<u32>,
    pub override_height: Option<u32>,
    /// True for recorded voice messages. The wire name is the recorder's temp
    /// basename, so the auto-download-gate exemption has to come from Dart.
    pub voice: bool,
    /// Video poster frame extracted by Dart. Rust re-encodes it small and lossy
    /// into `FileHeaderPayload::thumb` and falls back to its dimensions when the
    /// ffmpeg probe found none, so receivers always get the right aspect.
    pub poster: Option<Vec<u8>>,
    /// Album grouping id, already shape-checked at the FFI boundary.
    pub album: Option<String>,
    /// Answered once the node needs `file_path` no more, or with why the file was
    /// not sent; dropped unanswered with the command when the node stops, or at once
    /// when a large pass reads the file later (`file_handler::send_file_after_read`).
    pub read: Option<tokio::sync::oneshot::Sender<Result<(), String>>>,
}

/// Internal re-entry payload: an image SendFile whose WebP/GIF conversion ran
/// off the event loop. Carries the converted bytes plus the original request
/// context so `finish_send_file` can resume. Never constructed from FFI.
pub(crate) struct SendFileConvertedPayload {
    pub peer_id: Option<String>,
    pub server_id: Option<String>,
    pub channel_id: Option<String>,
    pub message_id: String,
    pub message_text: String,
    pub vthumb: Option<VideoThumbRef>,
    pub original_name: String,
    pub is_image: bool,
    pub final_data: Vec<u8>,
    pub final_ext: String,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Tiny base64 WebP placeholder built alongside the conversion.
    pub thumb: Option<String>,
    pub voice: bool,
    pub album: Option<String>,
    /// Send stamp reserved before the conversion hop.
    pub order_us: i64,
    /// S7: a large send's one pass finished (`large_send`); `final_data` is empty.
    pub large: Option<Box<super::large_send::LargeSealed>>,
}

/// Internal re-entry payload: erasure coding and the local shard writes ran off
/// the event loop; resume at shard distribution. Never constructed from FFI.
pub(crate) struct VaultUploadPreparedPayload {
    pub server_id: String,
    pub channel_id: String,
    pub content_id: String,
    pub message_id: String,
    pub plan: crate::vault::pipeline::UploadPlan,
    /// Some((online, needed)) when the upload guard fell back to replication.
    pub fallback_info: Option<(usize, usize)>,
    /// [`VaultUploadFilePayload::ended`], carried over the encode.
    pub ended: VaultUploadEnded,
}

/// Answered once an upload left this device or failed; dropped unanswered with its
/// command when the node stops.
pub(crate) type VaultUploadEnded = Option<tokio::sync::oneshot::Sender<Result<(), String>>>;

pub(crate) struct VaultUploadFilePayload {
    pub server_id: String,
    pub channel_id: String,
    pub file_name: String,
    pub mime_type: String,
    pub message_id: String,
    pub ciphertext: Vec<u8>,
    pub aes_key: Vec<u8>,
    pub aes_nonce: Vec<u8>,
    pub original_size: u64,
    pub content_id: String,
    pub ended: VaultUploadEnded,
}

/// In-flight server-join state, keyed by server_id in `pending_server_joins`.
/// Carries the gate-bypass tokens needed when (re-)sending a ServerJoinRequest.
#[derive(Debug, Clone, Default)]
pub(crate) struct PendingJoin {
    pub(crate) twitch_proof_json: Option<String>,
    /// True once the user accepted the NSFW "proceed at your own risk" prompt.
    pub(crate) nsfw_confirmed: bool,
    /// Unix MILLISECONDS when the user asked, and the request NONCE: every answer
    /// names it, so a stale copy replayed out of the three-day ring can never
    /// resolve a NEWER request.
    pub(crate) requested_at: i64,
    /// True once the live window elapsed with no answer and we deposited a copy in
    /// the server room's `~join` ring. A parked join has no timer: it waits for a
    /// member to return.
    pub(crate) parked: bool,
    /// Unix MILLISECONDS of the last ring deposit, so a flapping joiner cannot
    /// refill a 200-frame ring on every reconnect (see `REDEPOSIT_INTERVAL_MS`).
    pub(crate) last_deposited_at: i64,
    /// Our OWN master-signed device list, carried on every copy of the request. A
    /// member that has never been online with us holds no device-to-master link, so
    /// `resolve()` alone would add our raw DEVICE id as the member key.
    pub(crate) device_list: Option<crate::identity::roster::Roster>,
    /// Base64 of our serialised MLS KeyPackage, minted ONCE per row and reused for
    /// every re-send: we hold its private half until a Welcome consumes it, and
    /// OpenMLS accepts a re-add of the same package once the old leaf is gone. It
    /// rides the PARKED ring copy so an admitter can seat the LEAF in the same
    /// batch that admits the membership, with the joiner nowhere near.
    pub(crate) key_package: Option<String>,
    /// The owner the invite pinned (`owner=` on a link to a pre-0.12 server): the only
    /// owner a snapshot, founding op or checkpoint may name while this join completes.
    pub(crate) owner_pin: Option<String>,
    /// The server's join key from the invite (public half, text form): every copy
    /// of the request is sealed to it.
    pub(crate) join_key: Option<String>,
    /// Our reply key for this row, minted once like the KeyPackage: an answer to an
    /// older copy of the request still opens.
    pub(crate) reply_secret: Option<super::join_lane::ReplySecret>,
    /// The join lock as we last verified it from the relay: the door every copy is
    /// sealed to, and the oldest door an answer may come from. RAM only; a restart
    /// asks again.
    pub(crate) lock: Option<super::join_lock::VerifiedLock>,
    /// When we last asked the relay for the lock.
    pub(crate) lock_asked_at: Option<std::time::Instant>,
    /// When each ask still unanswered was sent, oldest first: the relay answers in
    /// order, so each reply says which held answers it can judge.
    pub(crate) lock_asks: std::collections::VecDeque<std::time::Instant>,
    /// Answers waiting for a read of the lock asked after they arrived.
    pub(crate) held: Vec<HeldAnswer>,
    /// The last refusal, shown on the tile. It never ends the join: a real
    /// admission still completes it (a removed member can fake a refusal).
    pub(crate) refused: Option<String>,
    /// A member asked the user something (NSFW consent, a Twitch proof): the answer
    /// asks again, so this ask no longer parks.
    pub(crate) asked: bool,
    /// The lock number we last asked again for, after an answer came from an older
    /// door: once per lock.
    pub(crate) reasked_for: Option<u64>,
    /// Our card and its avatar, carried inside every copy of the request.
    pub(crate) card: Option<SignedCard>,
    pub(crate) avatar_b64: String,
    /// Our signed ask for the current `requested_at` ([`PendingJoin::ask_again`]).
    pub(crate) ask: Option<crate::crdt::operations::JoinAsk>,
    /// Our signed withdrawal of every ask up to `requested_at`, sent if the user gives
    /// the join up (`join_lane::withdraw`); `withdrawn` once it went.
    pub(crate) withdrawal: Option<Box<crate::crdt::operations::JoinWithdrawal>>,
    pub(crate) withdrawn: bool,
    /// Our own leave every copy of this ask follows (`ServerJoinRequest::follows_leave`).
    pub(crate) follows_leave: Option<crate::crdt::hlc::HlcTimestamp>,
    /// The `requested_at` the user's ask opened with, which `ask_again` keeps: the
    /// join's timers name it, so a timer armed for an earlier ask never acts on this one.
    pub(crate) opened_at: i64,
    /// When a copy of this ask first went out: the coordinator window counts from it.
    pub(crate) first_sent_at: Option<std::time::Instant>,
    /// Another device of ours told us of the server, possibly long ago: the user asked
    /// nothing here, so this join never signs an ask, keeps a row or shows a refusal.
    pub(crate) from_sibling: bool,
    /// It completes without a toast: the server came from a re-share, not a new join.
    pub(crate) quiet: bool,
    /// When the sibling sealed the announce that started this join: only a leave of
    /// ours made after it ends the join on arrival.
    pub(crate) announced_at: i64,
    /// A friend said we share this server (`shared_servers`): it signs no ask, so only a
    /// member's state that already lists us completes it, and it keeps no row.
    pub(crate) reentry: bool,
    /// A keyless re-entry (F5): the friend devices whose digest sync alone may complete
    /// it, in ask order; no lock read and no join box. RAM only.
    pub(crate) sync_from: Vec<String>,
    /// Its asks so far, and when the last went (or an answer last arrived).
    pub(crate) sync_asks: u8,
    pub(crate) sync_asked_at: Option<std::time::Instant>,
    /// No state of the server was held when it started: an end drops the one it built.
    pub(crate) sync_fresh: bool,
    /// Our own leave met this join while it could still land (`sync_handler::handle_leave_server`):
    /// the leave runs once it lands. Kept in the row as `leaving`, which no tile shows.
    pub(crate) leaving: Option<LeaveWait>,
    /// Unix ms before which no live copy of this parked ask goes out; 0 = no wait running.
    /// Persisted: a restart or reconnect inside the wait asks nothing (HOL-SEC-264).
    pub(crate) next_ask_at: i64,
    /// Unanswered waits in a row: each doubles the next ([`crate::crdt::limits::join_wait_ms`]).
    pub(crate) wait_step: u8,
    /// A wait ran out: the ask goes once more, live, on the lock read it asked for.
    pub(crate) live_reask: bool,
}

/// A leave of ours waiting on the join it met ([`PendingJoin::leaving`]).
#[derive(Debug, Clone)]
pub(crate) struct LeaveWait {
    /// When the wait began on this run: `sync_handler::LEAVE_WAITS_FOR_JOIN` counts from it.
    pub(crate) since: Instant,
    /// Unix ms of the leave, kept in the row: `sync_handler::LEAVING_JOIN_KEEPS` counts
    /// from it across restarts.
    pub(crate) at_ms: i64,
    /// The wait ran out with nothing landed: the join stays, holding no state or group,
    /// only for an answer still on its way.
    pub(crate) outwaited: bool,
    /// The one ask this leave allows on this run went out (`sync_handler::reask_join`).
    pub(crate) reasked: bool,
    /// An answer to this join came in, so a member may count us: a restart that lost
    /// it asks once more (kept as the row's state).
    pub(crate) answered: bool,
    /// Restored with `answered`: one round of the ask goes out, as for a new join, so a
    /// member that counts us answers again (`join_lane::went_out` ends it).
    pub(crate) ask_on_lock: bool,
}

impl LeaveWait {
    pub(crate) fn new(at_ms: i64) -> Self {
        Self { since: Instant::now(), at_ms, outwaited: false, reasked: false, answered: false, ask_on_lock: false }
    }
}

impl PendingJoin {
    /// Nobody asked on this device, or the user left since: the join shows no tile or
    /// refusal, and only a leaving join keeps a row (`leaving`).
    pub(crate) fn unasked(&self) -> bool {
        self.from_sibling || self.reentry || self.leaving.is_some()
    }

    /// No copy of the ask goes out again: a member asked the user something, or the
    /// user left (but for the one ask a restart that lost an answer owes,
    /// `LeaveWait::ask_on_lock`). Answers to copies already out still land.
    pub(crate) fn stops_asking(&self) -> bool {
        self.asked || self.leaving.as_ref().is_some_and(|w| !w.ask_on_lock)
    }

    /// A parked ask is between two live copies: none goes out now, but for the one a
    /// wait's end sends. Only an ask of our own waits: a join the user left (its owed
    /// ask still goes), a sibling's announce and a re-entry admit nobody new.
    pub(crate) fn waits_to_ask(&self, now_ms: i64) -> bool {
        !self.unasked() && now_ms < self.next_ask_at
    }

    /// Start the next wait from `from_ms`, each one up to twice the last.
    pub(crate) fn start_wait(&mut self, from_ms: i64) {
        if self.unasked() {
            return;
        }
        let wait = crate::crdt::limits::join_wait_ms(self.wait_step, super::roster_check::random_u64());
        self.next_ask_at = from_ms.saturating_add(i64::try_from(wait).unwrap_or(i64::MAX));
        self.wait_step = self.wait_step.saturating_add(1).min(crate::crdt::limits::JOIN_WAIT_MAX_STEP);
    }

    /// A member answered (a refusal, an answer from an older door): the waits start over.
    pub(crate) fn clear_wait(&mut self) {
        self.next_ask_at = 0;
        self.wait_step = 0;
        self.live_reask = false;
    }

    /// A keyless re-entry, completed only by a sync from `sync_from` (F5).
    pub(crate) fn sync_reentry(&self) -> bool {
        self.reentry && !self.sync_from.is_empty()
    }
}

impl PendingJoin {
    /// A new nonce for this join, and our master's ask signed over it; a join another
    /// device of ours announced keeps neither.
    pub(crate) fn ask_again(&mut self, server_id: &str, at: i64, master: &crate::identity::native_identity::NativeKeypair) {
        if self.from_sibling || self.reentry {
            return;
        }
        // Never back past the first ask: it may sit past our own last leave.
        let at = at.max(self.requested_at.saturating_add(1));
        self.requested_at = at;
        // A key that is no key signs no ask: never a keyless one in its place.
        self.ask =
            crate::crdt::operations::JoinAsk::sign_rejoin(server_id, at, self.join_key.as_deref(), self.follows_leave.as_ref(), now_ms(), master);
        self.sign_withdrawal(server_id, master);
    }

    /// Sign, for the current `requested_at`, the withdrawal a give-up sends.
    pub(crate) fn sign_withdrawal(&mut self, server_id: &str, master: &crate::identity::native_identity::NativeKeypair) {
        self.withdrawal = self
            .join_key
            .as_deref()
            .and_then(|key| crate::crdt::operations::JoinWithdrawal::sign(server_id, self.requested_at, key, master))
            .map(Box::new);
    }
}

/// A sealed answer to our join, kept until the lock it names can be judged.
#[derive(Debug, Clone)]
pub(crate) struct HeldAnswer {
    pub(crate) arrived_at: Instant,
    pub(crate) from: String,
    pub(crate) eph: String,
    pub(crate) ct: String,
    pub(crate) n: u64,
    pub(crate) door: String,
    pub(crate) frame_ts: i64,
    pub(crate) frame_nonce: [u8; super::frame_auth::NONCE_LEN],
}

/// Answers held per join at most: more waiting than this is a flood, not members, and
/// a full hold gives up the heaviest sender's oldest (`sync_handler::hold_join_answer`).
pub(crate) const MAX_HELD_ANSWERS: usize = 16;

/// A join that just completed. A sync answer sealed to its reply key from the door
/// we verified still merges for a while: the first "you're in" may have come from a
/// member who left and kept the door, and the real one lands on top of it.
#[derive(Debug, Clone)]
pub(crate) struct RecentJoin {
    pub(crate) reply: super::join_lane::ReplySecret,
    pub(crate) door: super::join_lock::LockLink,
    pub(crate) until: Instant,
}

/// How long a completed join keeps taking its answers.
pub(crate) const RECENT_JOIN_WINDOW: std::time::Duration = std::time::Duration::from_secs(300);

/// How often a still-parked join re-deposits its copy into the `~join` ring.
///
/// The ring is 200 frames / 1 MB per (room, topic) and shared by every joiner
/// of that server, so a joiner that flapped once a minute would own the whole
/// ring within hours. Twelve hours is far inside the three-day retention, which
/// keeps the relay's fair-share eviction a backstop rather than the design.
pub(crate) const REDEPOSIT_INTERVAL_MS: i64 = 12 * 3600 * 1000;

/// The pseudo-channel the server room's join ring is keyed under.
///
/// Never a channel id: `crdt::valid_channel_id` keeps `~` out of every one, so this
/// cannot collide with a real channel's ring. The relay's topic shape admits it, so
/// it needs no registration beyond the ordinary `set_topic_buffer`.
pub(crate) const JOIN_TOPIC: &str = "~join";

/// Wall-clock unix MILLISECONDS. Wall clock rather than a monotonic instant
/// because the value crosses the wire and outlives the process that minted it.
pub(crate) fn now_ms() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis() as i64
}

/// `t` moved back by `by`, or by as much of it as the monotonic clock allows. `Instant`
/// counts from boot, so on a machine up for less than `by` the result is LATER than
/// asked: fit only where waiting a little longer is harmless. A mark meaning "due now"
/// is [`Since::LongAgo`], never an instant in the past.
pub(crate) fn earlier_by(t: std::time::Instant, by: std::time::Duration) -> std::time::Instant {
    let mut back = by;
    while !back.is_zero() {
        if let Some(earlier) = t.checked_sub(back).filter(|e| clock_reaches(*e)) {
            return earlier;
        }
        back /= 2;
    }
    t
}

/// Whether the monotonic clock reaches back to `t`: always outside tests, which can
/// pretend the machine booted moments ago ([`pretend_booted_at`]).
fn clock_reaches(t: std::time::Instant) -> bool {
    #[cfg(test)]
    return BOOTED_AT.with(|b| b.get().is_none_or(|boot| t >= boot));
    #[cfg(not(test))]
    {
        let _ = t;
        true
    }
}

#[cfg(test)]
thread_local! {
    static BOOTED_AT: std::cell::Cell<Option<std::time::Instant>> = const { std::cell::Cell::new(None) };
}

/// TEST-ONLY: on this thread the monotonic clock starts at `boot` (None: where the OS
/// starts it), as on a machine that booted moments ago.
#[cfg(test)]
pub(crate) fn pretend_booted_at(boot: Option<std::time::Instant>) {
    BOOTED_AT.with(|b| b.set(boot));
}

/// When a wait began, or [`Since::LongAgo`]: every wait counted from it is already over.
/// "Due now" is spelled out because `Instant` counts from boot, so on a machine up for
/// less than the wait no instant that far back exists.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Since {
    /// Declared first so it sorts before every instant (longest waiting first).
    LongAgo,
    At(std::time::Instant),
}

impl Since {
    pub(crate) fn now() -> Self {
        Since::At(std::time::Instant::now())
    }

    /// How long before `now` the wait began; `Duration::MAX` for [`Since::LongAgo`].
    pub(crate) fn elapsed_at(self, now: std::time::Instant) -> std::time::Duration {
        match self {
            Since::LongAgo => std::time::Duration::MAX,
            Since::At(t) => now.saturating_duration_since(t),
        }
    }

    pub(crate) fn elapsed(self) -> std::time::Duration {
        self.elapsed_at(std::time::Instant::now())
    }
}

impl From<std::time::Instant> for Since {
    fn from(t: std::time::Instant) -> Self {
        Since::At(t)
    }
}

/// TEST-ONLY: until dropped, this thread's monotonic clock starts `up` before now.
#[cfg(test)]
pub(crate) struct FreshBoot;

#[cfg(test)]
pub(crate) fn booted_moments_ago(up: std::time::Duration) -> FreshBoot {
    pretend_booted_at(Some(std::time::Instant::now() - up));
    FreshBoot
}

#[cfg(test)]
impl Drop for FreshBoot {
    fn drop(&mut self) {
        pretend_booted_at(None);
    }
}


/// A fresh channel id: the server's first 8 characters, then 4 random bytes.
///
/// ONE definition, called by whoever sends [NodeCommand::CreateChannel], so the
/// id exists before the command does and can be handed back to the caller.
pub(crate) fn new_channel_id(server_id: &str) -> String {
    let mut buf = [0u8; 4];
    getrandom::fill(&mut buf)
        .expect("system RNG unavailable — cannot generate secure random bytes");
    format!("{}-{}", &server_id[..8.min(server_id.len())], hex::encode(buf))
}

/// What a press on a channel file card's Download does (`NodeCommand::VaultCardPressed`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum VaultCardPress {
    /// The card names its vault content: Dart downloads it.
    Linked(String),
    /// The node pulls this content by a manifest a member handed the card: the
    /// download's events land once a rebuild proved it and linked the card.
    Pulling(String),
    /// The vault has nothing to pull it by: Download asks the file's holder.
    NotVaulted,
}

/// Commands the FFI layer can send into the swarm event loop.
pub(crate) enum NodeCommand {
    SendMessage { peer_id: String, text: String, message_id: String, reply_to_mid: Option<String>, link_preview: Option<LinkPreviewRef> },
    SendChannelMessage { server_id: String, channel_id: String, text: String, message_id: String, reply_to_mid: Option<String>, link_preview: Option<LinkPreviewRef> },
    JoinRoom { room_code: String },
    // -- CRDT commands --
    CreateServer { name: String },
    /// `channel_id` is minted by the CALLER (`new_channel_id`) so the FFI can hand
    /// Dart the real id synchronously: "create channel in this category" writes a
    /// layout entry, and a placeholder id leaves one no channel will ever match.
    CreateChannel { server_id: String, channel_id: String, name: String, category: Option<String>, channel_type: String },
    RemoveChannel { server_id: String, channel_id: String },
    RenameServer { server_id: String, new_name: String },
    /// The owner replaces the server's join key: every invite link made before stops working.
    /// `reply`: what the reset did, or why nothing changed (`None` = nobody waits).
    ResetInviteLink { server_id: String, reply: Option<tokio::sync::oneshot::Sender<Result<super::sync_handler::InviteReset, &'static str>>> },
    RenameChannel { server_id: String, channel_id: String, new_name: String },
    UpdateServerSetting { server_id: String, key: String, value: String },
    DeleteServer { server_id: String },
    JoinServer {
        server_id: String,
        twitch_proof_json: Option<String>,
        nsfw_confirmed: bool,
        owner_pin: Option<String>,
        /// The invite's `key=`: the server's join key, public half.
        join_key: Option<String>,
    },
    RequestChannelSync { server_id: String, channel_id: String },
    ChangeRole { server_id: String, peer_id: String, new_role: String },
    KickMember { server_id: String, peer_id: String },
    LeaveServer { server_id: String },
    ChangeRolePermissions { server_id: String, role: String, permissions: u32 },
    BanMember { server_id: String, peer_id: String },
    UnbanMember { server_id: String, peer_id: String },
    SetChannelVisibility { server_id: String, channel_id: String, visibility: String },
    SetChannelPosting { server_id: String, channel_id: String, posting: String },
    /// Request/reply: a LIVE clone of one server's in-memory CRDT state. Preferred
    /// over the persisted snapshot because the CrdtStore flush is fire-and-forget,
    /// so a DB read racing a fresh toggle returns the PREVIOUS value and reverts
    /// the optimistic UI (#44). `None` = server unknown.
    GetServerStateSnapshot {
        server_id: String,
        reply: tokio::sync::oneshot::Sender<Option<crate::crdt::server_state::ServerState>>,
    },
    /// Request/reply: how the app lists each server the event loop holds, judged on the
    /// live state with the pending joins in hand (`sync_handler::own_listing`).
    GetOwnServerListings {
        reply: tokio::sync::oneshot::Sender<Vec<(String, super::sync_handler::OwnListing)>>,
    },
    MuteMember { server_id: String, peer_id: String, expires_at: u64 },
    UnmuteMember { server_id: String, peer_id: String },
    SetChannelSlowMode { server_id: String, channel_id: String, seconds: u32 },
    SetChannelMediaOnly { server_id: String, channel_id: String, media_only: bool },
    SetChannelNsfw { server_id: String, channel_id: String, nsfw: bool },
    /// Name the server's AFK voice room; an empty channel and 0 minutes = none (#109).
    SetServerAfkVoice { server_id: String, channel_id: String, minutes: u32 },
    SetChannelVoiceChat { server_id: String, channel_id: String, mode: crate::crdt::server_state::VoiceChat },
    // -- Label-gated access + temporary grants (issue #32) --
    SetChannelVisibilityLabels { server_id: String, channel_id: String, labels: Vec<String> },
    SetChannelPostingLabels { server_id: String, channel_id: String, labels: Vec<String> },
    /// `expires_at` epoch ms; `u64::MAX` = until revoked.
    GrantChannelAccess { server_id: String, channel_id: String, peer_id: String, expires_at: u64 },
    RevokeChannelAccess { server_id: String, channel_id: String, peer_id: String },
    CreateLabel { server_id: String, name: String, color: String, access: bool },
    DeleteLabel { server_id: String, label_id: String },
    UpdateLabel { server_id: String, label_id: String, name: String, color: String, access: bool },
    AssignLabel { server_id: String, label_id: String, peer_id: String },
    UnassignLabel { server_id: String, label_id: String, peer_id: String },
    // -- Custom emotes --
    /// Add/replace a custom server emote (blob already stored locally by the
    /// FFI import; the CRDT op carries metadata only).
    AddServerEmote { server_id: String, name: String, hash: String, animated: bool },
    RemoveServerEmote { server_id: String, name: String },
    AddServerSticker {
        server_id: String,
        hash: String,
        name: String,
        pack: String,
        animated: bool,
        w: u32,
        h: u32,
    },
    RemoveServerSticker { server_id: String, hash: String },
    /// Pull asset bytes we don't have (emotes, banners, stickers, GIFs —
    /// `kind` sizes the receipt cap). `server_id` targets an online member of
    /// that server's room; `peer_hint` targets a specific peer (DM sender).
    RequestEmotes {
        hashes: Vec<String>,
        kind: super::assets::AssetKind,
        server_id: Option<String>,
        peer_hint: Option<String>,
    },
    /// Pull the pictures of the background `owner`'s stored profile names, for a card that
    /// is being opened. `server_ids` are where helpers may be looked for
    /// (`node::background_asks`, which checks each itself).
    RequestProfileBackground { owner: String, server_ids: Vec<String> },
    /// Images whose check had to wait for a slot are now judged: Dart re-reads them
    /// (`EmoteAssetsReceived`), instead of an FFI call parking a pool thread (AR-28).
    ImagesRechecked { hashes: Vec<String> },
    SetNickname { server_id: String, peer_id: String, nickname: String },
    SetTwitchUsername { server_id: String, peer_id: String, twitch_username: String },
    NotifyShutdown,
    // -- Profile commands --
    UpdateProfile { display_name: String, status: String, about_me: String, avatar_bytes: Option<Vec<u8>>, banner_bytes: Option<Vec<u8>>, twitch_username: String, showcase_board: Option<String>, showcase_assets: Option<Vec<u8>>, avatar_frame: Option<String>, avatar_anim: Option<String>, banner_anim: Option<String>, support_creds: Option<String>, name_color: Option<String>, background: Option<String> },
    // -- Message editing --
    EditChannelMessage { server_id: String, channel_id: String, message_id: String, new_text: String },
    EditDmMessage { peer_id: String, message_id: String, new_text: String },
    // -- Late link previews (issue #45) --
    // Attach a card to a message ALREADY sent, re-signing the row rather than
    // editing it. `preview: None` clears an existing card.
    AttachChannelLinkPreview { server_id: String, channel_id: String, message_id: String, preview: Option<Box<LinkPreviewRef>> },
    AttachDmLinkPreview { peer_id: String, message_id: String, preview: Option<Box<LinkPreviewRef>> },
    // -- Message deletion/hiding --
    DeleteChannelMessage { server_id: String, channel_id: String, message_id: String },
    DeleteDmMessage { peer_id: String, message_id: String },
    // -- Emoji reactions --
    AddChannelReaction { server_id: String, channel_id: String, message_id: String, emoji: String },
    AddDmReaction { peer_id: String, message_id: String, emoji: String },
    RemoveChannelReaction { server_id: String, channel_id: String, message_id: String, emoji: String },
    RemoveDmReaction { peer_id: String, message_id: String, emoji: String },
    // -- Friends --
    SendFriendRequest { peer_id: String },
    ResolveNickname { nickname: String },
    AcceptFriendRequest { peer_id: String },
    RejectFriendRequest { peer_id: String },
    RemoveFriend { peer_id: String },
    /// File a report against a peer with the relay (deduped relay-side, one per
    /// reporter per target per category). Blocking itself is FFI-direct and local.
    /// `reply` hears true once the relay acks this report, false when it cannot.
    ReportUser { target: String, category: String, reply: Option<tokio::sync::oneshot::Sender<bool>> },
    /// The FFI just stored a block (or its removal) of `master`; the node acts on it.
    BlockChanged { master: String, blocked: bool },
    /// The FFI just stored the identity's age-restricted choice (or this phone's own):
    /// share it with our devices and refresh what the relay may wake us for.
    AgeGateChanged,
    // -- Temporary nicknames --
    ClaimNickname { nickname: String },
    ReleaseNickname,
    // -- Multi-device linking --
    /// (Populated device) Claim the rendezvous part of a link code on the relay and
    /// hold its secret part for the handshake. Reply arrives as `LinkCodeClaimed`.
    ClaimLinkCode { rendezvous: String, secret: String },
    /// (Populated device) Release the claimed link code.
    ReleaseLinkCode,
    /// (Empty device) Resolve the code's rendezvous part, then run the handshake with
    /// the device that shows it. `kind` ("desktop" or "phone") goes on its prompt.
    ResolveLinkCode { code: String, kind: String },
    /// (Populated device) Accept an inbound link request and push the snapshot.
    AcceptLinkPush { target_peer: String, include_vault: bool, include_files: bool },
    /// (Populated device) Decline an inbound link request.
    DeclineLinkPush { target_peer: String },
    /// This device removes one of our devices, or refuses a pending join: its Olm
    /// session is dropped and its MLS leaves go where we coordinate. Manual-only.
    /// `with_dependents`: also the devices only it placed (DEVICE_PROOF_DESIGN 8.6).
    RevokeDevice { device_peer_id: String, mode: super::roster_book::RemoveMode, with_dependents: bool },
    /// This device removes every other device and pending join.
    ResetDeviceLists,
    /// This device vouches for a device asking to join (a restored backup).
    ApproveDevice { device_peer_id: String },
    /// Our roster changed outside the loop (the phrase signed a recovery or an
    /// admission through the FFI, which never hands the recovery key to the node):
    /// enforce the removals and announce it.
    RosterChanged { newly_revoked: Vec<String> },
    /// Destruction scope (b): this device removes itself, so siblings and friends drop
    /// it. `reply` fires once the roster has been handed to the socket; the caller
    /// wipes regardless when it times out.
    PublishSelfRevocation { reply: tokio::sync::oneshot::Sender<bool> },
    /// Destruction scope (c): push an order the phrase already signed to online
    /// siblings, the relay's kill list (for the offline ones) and, when it says so,
    /// our friends. `reply` carries the number of sibling devices it reached.
    PublishDestroyIdentity {
        order: Box<DestroyIdentity>,
        reply: tokio::sync::oneshot::Sender<u32>,
    },
    /// The duress scope: sign an order with this device's key under the phrase's
    /// permission for it, then publish it like [`Self::PublishDestroyIdentity`].
    PublishDelegatedDestroy {
        delegation: DestroyDelegation,
        notify_friends: bool,
        reply: tokio::sync::oneshot::Sender<u32>,
    },
    /// Drop this device's push token from the relay (wipe step 5).
    UnregisterPushToken,
    /// Delete our parked kill-list entry. Sent by `api::wipe` once the local wipe
    /// has actually run, so an unacked order is re-delivered if the wipe did not.
    KillAck,
    /// Park a destruction order on the relay for absent devices. The UI probe's
    /// only way in; the node itself deposits directly from `destroy`.
    DepositKillSignal { targets: Vec<String>, issued_at_ms: i64, blob: String },
    /// Ask the chosen SOURCE sibling to re-announce all its servers and re-share
    /// its friends to us. `source_device_id` is that device's peer_id.
    RequestStateSync { source_device_id: String },
    /// Ask the relay again about every refusal it gave us (the person's "Try again").
    RetryRelayDenials,
    /// Ask the relay again about one refused server or meeting room only (a meeting's
    /// start or knock), never the others or our login.
    RetryRelayDenial { room: String },
    /// Fan a personal emote change (one row after an add/remove, or the full set)
    /// to our OWN other devices. Bytes never ride it; they pull over the asset rail.
    SyncPersonalEmotes { emotes: Vec<PersonalEmoteEntry> },
    // -- Push notifications --
    RegisterPushToken { token: String, platform: String },
    /// Register per-server/channel push notification prefs with the relay
    /// (RAM only, re-sent on reconnect). See `WsCommand::SetPushPrefs`.
    SetPushPrefs { prefs_json: String },
    /// Opt in/out of the relay's extended offline DM buffer. RAM-only on the relay
    /// and re-registered on every reconnect. See `WsCommand::SetOfflineBuffer`.
    SetOfflineInbox { enabled: bool, retention_secs: i64 },
    // -- Typing indicators --
    SendTypingIndicator { server_id: String, channel_id: String },
    /// Tell our own online siblings where our reading stands (issue #80).
    SyncReadMarkers { markers: Vec<ReadMarker> },
    // -- Presence --
    SetInvisible { invisible: bool },
    // -- Channel subscriptions --
    SubscribeChannels { server_id: String, channel_ids: Vec<String> },
    // -- Channel layout --
    UpdateChannelLayout { server_id: String, layout_json: String },
    // -- Pinned messages --
    PinMessage { server_id: String, channel_id: String, message_id: String },
    UnpinMessage { server_id: String, channel_id: String, message_id: String },
    // -- Storage pledge --
    SetStoragePledge { server_id: String, pledge_bytes: u64 },
    // -- File sharing --
    SendFile(Box<SendFilePayload>),
    /// Internal: image conversion finished off-loop; resume the send.
    SendFileConverted(Box<SendFileConvertedPayload>),
    RequestFile {
        file_id: String,
        peer_id: String,
        chunks: Vec<u32>,
    },
    /// Stop waiting for a file. Drops the pending ask AND the explicit-pull
    /// receipt, so an answer already on its way is treated as an unsolicited push
    /// and faces the size cap and the auto-download gate exactly as one. Emits
    /// nothing; the card clears its own state on the tap.
    CancelFileRequest {
        file_id: String,
    },
    /// The auto-download config changed; re-advertise `auto_dl_pref` to every
    /// connected DM peer and sibling so senders stop or resume pushing us bytes.
    ReadvertiseAutoDlPref,
    // -- Vault shard distribution --
    VaultDownloadFile { server_id: String, content_id: String },
    /// Internal: a person pressed Download (or Save from the vault) on channel card
    /// `file_id` (`api::storage::press_vault_card`); `reply` hears what the press does.
    VaultCardPressed { file_id: String, reply: Option<tokio::sync::oneshot::Sender<VaultCardPress>> },
    VaultUploadFile(Box<VaultUploadFilePayload>),
    /// Internal: erasure coding finished off-loop; resume the upload.
    VaultUploadPrepared(Box<VaultUploadPreparedPayload>),
    DeleteVaultContent { server_id: String, content_id: String },
    RequestShardFromPeer {
        server_id: String,
        content_id: String,
        shard_index: u16,
        shard_key: String,
        target_peer: String,
    },
    // -- WebRTC commands --
    WebRtcPeerConnected { peer_id: String },
    WebRtcPeerDisconnected { peer_id: String },
    WebRtcSendSignal { peer_id: String, signal_type: String, payload: String, conn_id: String },
    WebRtcTransferComplete { transfer_id: String, temp_path: String, sender_peer_id: String, kind: String, shard_index: u16 },
    WebRtcSendComplete { transfer_id: String },
    /// Bytes of a data-channel file stream received so far; shown on the card of the file
    /// the stream id names, never on an id alone.
    WebRtcTransferProgress { transfer_id: String, sender_peer_id: String, bytes_received: u64, total_bytes: u64 },
    WebRtcTransferFailed { transfer_id: String, peer_id: String, error: String },
    // -- Voice call commands --
    CallSendSignal { peer_id: String, signal_type: String, payload: String },
    /// What THIS device is in now (None = nothing): told to our siblings and
    /// read when a friend rings.
    SetCallPresence { presence: Option<CallPresence> },
    // -- Voice channel commands --
    VoiceChannelJoin { server_id: String, channel_id: String },
    VoiceChannelLeave { server_id: String, channel_id: String },
    /// Ask `device`, seated in `from`, to go to `to` (#109).
    VoiceMoveMember { server_id: String, from: String, to: String, device: String },
    /// The person went back on a move by `mover`, a master.
    VoiceRefuseMover { mover: String },
    VoiceChannelSendSignal { server_id: String, channel_id: String, peer_id: String, signal_type: String, payload: String },
    /// SFrame heal (issue #27): Dart's cryptors report sustained decrypt
    /// failures against `peer_id` — re-emit the current MLS key; with
    /// `escalate` also re-bootstrap the group / re-add the failing peer.
    VoiceSframeHeal { server_id: String, channel_id: String, peer_id: String, escalate: bool },
    // -- Media forwarder control plane (media forwarding step 3) --
    /// Send an Olm-encrypted `fwd_*` envelope to a media forwarder inside its
    /// `fwd:{peer_id}` room. Queues and fires a signed KeyRequest when there is
    /// no Olm session yet.
    ForwarderSendSignal { forwarder_peer_id: String, signal_type: String, payload: String },
    /// Join/leave the forwarder's dedicated relay room. Deliberately NOT
    /// `NodeCommand::JoinRoom`: that arm mutates `active_room` and fires
    /// `RoomCleared`, which would wipe the open DM chat.
    JoinForwarderRoom { forwarder_peer_id: String },
    LeaveForwarderRoom { forwarder_peer_id: String },
    // -- Embedded peer forwarder (media forwarding step 3 phase 2) --
    /// Settings toggle: this desktop may act as a viewer-peer forwarder.
    /// No-op on mobile / non-forwarder builds.
    SetPeerForwardingEnabled { enabled: bool },
    /// The viewer advertised `fwd_capable` on a `vc_screen_watch` for this
    /// originator, so the embedded engine may accept a matching
    /// `fwd_stream_register` while the watch lasts. This is the abuse gate: a peer
    /// forwarder only ever forwards a stream its user explicitly watches.
    SetForwarderExpectation { origin_peer: String, kind: String, active: bool },
    /// INTERNAL (embedded engine to swarm): a plaintext engine reply to Olm-encrypt
    /// and send through our own `fwd:{device_id}` room, or, when `to_peer` is
    /// ourselves, to short-circuit back as a `ForwarderSignal` event.
    EmbeddedForwarderOut { to_peer: String, envelope_json: String },
    // -- Conference commands (node/conference.rs) --
    /// `code_key` is the room's stored `conference::derive_code_key` hex, `nonce` the
    /// founding nonce its id hashes from.
    ConferenceStart { conf_id: String, nonce: String, link_key: String, waiting_room: bool, code_key: Option<String>, host_display_name: String, host_avatar_hash: String },
    ConferenceEnd { conf_id: String },
    /// `code_key` is derived from the typed code off the event loop (Argon2id).
    ConferenceRequestJoin { conf_id: String, link_key: String, display_name: String, avatar_hash: String, code_key: Option<String> },
    ConferenceAdmit { conf_id: String, peer_id: String },
    ConferenceDeny { conf_id: String, peer_id: String, reason: String },
    ConferenceKick { conf_id: String, peer_id: String },
    ConferenceLeave { conf_id: String },
    ConferenceSendChat { conf_id: String, text: String, timestamp: i64 },
    StoreShardOnPeer {
        server_id: String,
        content_id: String,
        shard_index: u16,
        shard_key: String,
        k: u16,
        m: u16,
        total_data_size: u64,
        storage_tier: String,
        data: Vec<u8>,
        target_peer: String,
    },
    // -- Gossip relay tree commands --
    /// Internal: a pending join's window elapsed, so consider PARKING it.
    ///
    /// `only_if_empty` marks the SHORT window (`JOIN_EMPTY_ROOM_WINDOW`): it parks
    /// only when the relay has already told us the server room holds nobody else.
    /// The long window sends `false` and is the authority for every other case.
    /// `opened_at` names the ask that armed it ([`PendingJoin::opened_at`]).
    CheckPendingJoinTimeout { server_id: String, only_if_empty: bool, opened_at: i64 },
    /// Internal: a pending join went unanswered past the coordinator's window, so
    /// re-send it and let EVERY online member serve it. The safety net for a
    /// members' election that named a coordinator already gone (presence skew).
    /// `opened_at` names the ask that armed it ([`PendingJoin::opened_at`]).
    RetryPendingJoin { server_id: String, opened_at: i64 },
    /// Internal: the DMs held for `master` while its devices were asked for its roster
    /// (AR-29) go out now, answered or not ([`super::roster_reach::DM_HOLD_MAX_MS`]).
    ReleaseHeldDms { master: String },
    /// User action: drop a persisted pending or rejected join row. Also leaves the
    /// server room, so a late admission's buffered answer never replays. Nothing is
    /// sent to the relay; the ring copy ages out.
    DiscardPendingJoin { server_id: String },
    /// User action ("Request again") on a pending or rejected tile: re-run the join
    /// with the row's stored NSFW/Twitch values under a FRESH nonce. Deliberately
    /// NOT `RetryPendingJoin`, the internal coordinator-window re-ask, which must
    /// keep its nonce.
    RequestPendingJoinAgain { server_id: String },
    /// Dart reports data channel keepalive RTT for peer scoring.
    WebRtcPingReport { peer_id: String, rtt_ms: u32 },
    /// Dart reports the ICE route class of a live connection (Tier 3
    /// reachability-aware overlay): `is_direct` = host/srflx/LAN vs TURN.
    WebRtcRouteReport { peer_id: String, is_direct: bool },
    /// Dart reports a completed broadcast file transfer for relay decision.
    WebRtcBroadcastReceived {
        transfer_id: String,
        broadcast_id: String,
        ttl: u8,
        origin_peer_id: String,
        sender_peer_id: String,
        temp_path: String,
        total_size: u64,
        kind: String,
        shard_index: u16,
    },
    /// Dart hands back a gossip CRDT-op frame (type 0x04) from a data channel.
    /// Ingested through the same validated path as a relay `CrdtOpBroadcast`, and
    /// re-flooded to our own neighbors only when the op is NEW to our op_log.
    WebRtcGossipOpReceived { sender_peer_id: String, payload: Vec<u8> },
    // -- Recovery pool commands (Evidence Recovery) --
    InitiateRecoveryPool { server_id: String, token: String },
    JoinRecoveryPool { server_id: String, token: String },
    StopRecoveryPool { server_id: String },

    /// TEST-ONLY: read a live snapshot of the event loop's in-memory MLS/Olm state,
    /// which the running loop owns and nothing outside can otherwise read, and
    /// reply on the oneshot. The variant does not exist in release builds.
    #[cfg(test)]
    DebugSnapshot {
        reply: tokio::sync::oneshot::Sender<DebugSnapshotReply>,
    },
    /// TEST-ONLY: commit a path-only self-update in `group_key` now, broadcast and
    /// merged, ignoring turns and the cap: a member that does not follow the rules.
    /// `epochs` replaces the tally's own list; `None` states the honest next one.
    #[cfg(test)]
    DebugCommitSelfUpdate {
        group_key: String,
        epochs: Option<Vec<u64>>,
    },

    /// TEST-ONLY: carry any Olm-lane message to one device through this node's own
    /// session, as a member with a modified client could. Absent in release builds.
    #[cfg(test)]
    TestCarry {
        device: String,
        msg: Box<HavenMessage>,
    },
    /// TEST-ONLY: as `TestCarry`, pinned to `room` as the HOL-SEC-286 sends are (a
    /// member the relay hides reaches the owner's devices only so).
    #[cfg(test)]
    TestCarryIn {
        device: String,
        room: String,
        msg: Box<HavenMessage>,
    },
    /// TEST-ONLY: any envelope, already serialized, to one device through this node's
    /// own Olm carry lane. Absent in release builds.
    #[cfg(test)]
    TestEnvelopeJson {
        device: String,
        json: String,
    },
    /// TEST-ONLY: a raw plaintext line into a meeting's MLS group, as a participant
    /// with a modified client could send it. Absent in release builds.
    #[cfg(test)]
    TestConferenceLine {
        conf_id: String,
        line: String,
    },
    /// TEST-ONLY: send any envelope over Olm to `olm_device`, or else MLS-encrypted to
    /// `mls_server`'s group, as a member with a modified client could. Absent in release
    /// builds.
    #[cfg(test)]
    TestEnvelope {
        olm_device: Option<String>,
        mls_server: Option<String>,
        envelope: Box<MessageEnvelope>,
    },
    /// TEST-ONLY: age every held MLS commit by `by`, as if it had waited that long.
    /// Absent in release builds.
    #[cfg(test)]
    TestAgeHeldCommits { by: std::time::Duration },
    /// TEST-ONLY: whether the MLS store still holds the private half of a KeyPackage.
    #[cfg(test)]
    TestHoldsKeyPackage { kp_b64: String, reply: tokio::sync::oneshot::Sender<bool> },
    /// TEST-ONLY: whether this node's join stash holds `master`'s ask for `server_id`.
    #[cfg(test)]
    TestJoinStashHolds { server_id: String, master: String, reply: tokio::sync::oneshot::Sender<bool> },
    /// TEST-ONLY: any join-lane message sealed to the members of `server_id` (the door and
    /// invite key of our pending join, else of our state), into the ring or live, as a
    /// modified client holding the invite could send it. Absent in release builds.
    #[cfg(test)]
    TestSealJoinBox { server_id: String, msg: Box<HavenMessage>, parked: bool },
    // -- Stream overlay (#97) --
    /// Re-sign our `stream_overlay` field for the two toggles and announce it.
    OverlaySetFlags { allow: bool, share: bool, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// Save our own look (normalized, newer stamp), re-sign the field, announce it.
    /// Replies with the canonical look.
    OverlaySetOwnLook { look_json: String, reply: tokio::sync::oneshot::Sender<Result<String, String>> },
    /// The people list or a field changed outside the node: look again at whom to ask.
    OverlayRefresh,
    /// The person chose how to restore a server after a phrase recovery (section 8.4):
    /// a witnessed point, or `None` for "I don't know".
    ChooseRestore { server_id: String, cp: Option<String>, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// A server's invite link as the live state judges it (`api::crdt::invite_link`);
    /// `None` for a server we do not hold.
    InviteLink { server_id: String, reply: tokio::sync::oneshot::Sender<Option<crate::api::crdt::InviteLinkFfi>> },
    /// The owner's re-fold review lists of one server (section 8.3).
    RefoldReviews { server_id: String, reply: tokio::sync::oneshot::Sender<Result<crate::api::device_proof::RefoldReviews, String>> },
    /// The owner answered one re-fold review: per chosen item, whether it still stood
    /// when the answer was taken.
    AnswerRefold {
        server_id: String,
        member: String,
        device: String,
        below: Option<crate::crdt::hlc::HlcTimestamp>,
        chosen: Vec<String>,
        reply: tokio::sync::oneshot::Sender<Result<crate::crdt::refold_write::Outcomes, String>>,
    },
    /// The channel pane reached the top of what this device holds: ask the hole's next
    /// page now (HISTORY_SYNC_PLAN §3.3, priority 2).
    RequestOlderChannelHistory { server_id: String, channel_id: String },
    /// This device's history window changed (T4): prune below a narrower one, fill what
    /// a wider one opened.
    HistoryWindowChanged,
    /// Show rows of a channel past this device's history window (T5): `from` = the
    /// oldest (Older) or newest (Newer) peeked row Dart holds; one event answers.
    PeekChannelHistory { server_id: String, channel_id: String, request: u32, dir: super::history_peek::PeekDir, from: Option<(i64, String)> },
    /// The pane showing peeked rows of a channel closed: forget its peek.
    PeekClosed { server_id: String, channel_id: String },
    /// Show a channel's pinned posts this device lacks past its window (T5b): page
    /// `page` of its newest unheld pins, 32 a page; one or more events answer.
    PeekPinned { server_id: String, channel_id: String, request: u32, page: u8 },
    // -- Storage node offers (S3, `node_offer_wire`) --
    /// One of our own node settings changed on this device.
    NodeOwnSet { body: super::node_offer::OwnBody, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// Our identity's answer to `owner`'s offer, chosen on this device.
    NodeOfferAnswer { owner: String, accept: bool, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// Send every offer, withdraw and default answer that is due; `why` decides whether
    /// this device signs offers in this pass.
    NodeOffersReconcile { why: super::node_offer_wire::NodeReconcile },
    /// Send `friend` our current offer again: its device came back and never answered.
    NodeOfferResend { friend: String },
    /// Claim or adopt the node whose fingerprint the person compared (`node_connect`),
    /// then set it as ours. `token` is the node's setup token, empty for a node of ours.
    NodeConnect { endpoint: String, node_id: String, token: String, reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    /// Settings' Test connection: probe our node now, as the hourly look does.
    NodeTest { reply: tokio::sync::oneshot::Sender<Result<(), String>> },
    // -- Storage node fills (S6, `blob_fill`) --
    /// A pull the person asked for (a Download or Play tap): it may start a storage-node fill
    /// of any size, where `RequestFile` (a sweep) starts one only within the auto-download
    /// size (R-SN-22). Otherwise the same as `RequestFile`.
    RequestFileTapped { file_id: String, peer_id: String, chunks: Vec<u32> },
    /// A fill task ended; never crosses FFI. `generation` names the fill (`blob_fill::start_fill`).
    NodeFillEnded { file_id: String, outcome: super::blob_fill::Outcome, generation: u64 },
    /// "Clear downloads": the pending asks of these files (every file: `None`) end, peer and
    /// node legs alike, so nothing cleared comes back by a retry.
    ForgetFileAsks { file_ids: Option<Vec<String>> },
    // -- Media budget (S10, `media_budget`) --
    /// The media budget setting changed: run a pass now.
    MediaBudgetChanged,
    /// A media budget pass ended; never crosses FFI.
    MediaBudgetPassed { outcome: Box<super::media_budget::PassOutcome> },
    // -- Storage node health (S7, D11) --
    /// The leading device's verdict on our node, to send to every granted friend who
    /// accepted it; built off the loop, never crosses FFI.
    NodeHealth(Box<super::blob_place::HealthSend>),
    /// A device of `friend` came on screen: it hears the kept verdicts it missed.
    NodeHealthMissed { friend: String },
}

impl NodeCommand {
    /// Variant name only — for the swarm-loop stall sentinel. Never exposes
    /// payload (no ids/content in sentinel lines).
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::SendMessage { .. } => "SendMessage",
            Self::SendChannelMessage { .. } => "SendChannelMessage",
            Self::JoinRoom { .. } => "JoinRoom",
            Self::CreateServer { .. } => "CreateServer",
            Self::CreateChannel { .. } => "CreateChannel",
            Self::RemoveChannel { .. } => "RemoveChannel",
            Self::RenameServer { .. } => "RenameServer",
            Self::ResetInviteLink { .. } => "ResetInviteLink",
            Self::RenameChannel { .. } => "RenameChannel",
            Self::UpdateServerSetting { .. } => "UpdateServerSetting",
            Self::DeleteServer { .. } => "DeleteServer",
            Self::JoinServer { .. } => "JoinServer",
            Self::RequestChannelSync { .. } => "RequestChannelSync",
            Self::ChangeRole { .. } => "ChangeRole",
            Self::KickMember { .. } => "KickMember",
            Self::LeaveServer { .. } => "LeaveServer",
            Self::ChangeRolePermissions { .. } => "ChangeRolePermissions",
            Self::BanMember { .. } => "BanMember",
            Self::UnbanMember { .. } => "UnbanMember",
            Self::SetChannelVisibility { .. } => "SetChannelVisibility",
            Self::SetChannelPosting { .. } => "SetChannelPosting",
            Self::GetServerStateSnapshot { .. } => "GetServerStateSnapshot",
            Self::GetOwnServerListings { .. } => "GetOwnServerListings",
            Self::MuteMember { .. } => "MuteMember",
            Self::UnmuteMember { .. } => "UnmuteMember",
            Self::SetChannelSlowMode { .. } => "SetChannelSlowMode",
            Self::SetChannelMediaOnly { .. } => "SetChannelMediaOnly",
            Self::SetChannelNsfw { .. } => "SetChannelNsfw",
            Self::SetServerAfkVoice { .. } => "SetServerAfkVoice",
            Self::SetChannelVoiceChat { .. } => "SetChannelVoiceChat",
            Self::SetChannelVisibilityLabels { .. } => "SetChannelVisibilityLabels",
            Self::SetChannelPostingLabels { .. } => "SetChannelPostingLabels",
            Self::GrantChannelAccess { .. } => "GrantChannelAccess",
            Self::RevokeChannelAccess { .. } => "RevokeChannelAccess",
            Self::CreateLabel { .. } => "CreateLabel",
            Self::DeleteLabel { .. } => "DeleteLabel",
            Self::UpdateLabel { .. } => "UpdateLabel",
            Self::AssignLabel { .. } => "AssignLabel",
            Self::UnassignLabel { .. } => "UnassignLabel",
            Self::AddServerEmote { .. } => "AddServerEmote",
            Self::RemoveServerEmote { .. } => "RemoveServerEmote",
            Self::AddServerSticker { .. } => "AddServerSticker",
            Self::RemoveServerSticker { .. } => "RemoveServerSticker",
            Self::RequestEmotes { .. } => "RequestEmotes",
            Self::RequestProfileBackground { .. } => "RequestProfileBackground",
            Self::ImagesRechecked { .. } => "ImagesRechecked",
            Self::SetNickname { .. } => "SetNickname",
            Self::SetTwitchUsername { .. } => "SetTwitchUsername",
            Self::NotifyShutdown => "NotifyShutdown",
            Self::UpdateProfile { .. } => "UpdateProfile",
            Self::EditChannelMessage { .. } => "EditChannelMessage",
            Self::EditDmMessage { .. } => "EditDmMessage",
            Self::AttachChannelLinkPreview { .. } => "AttachChannelLinkPreview",
            Self::AttachDmLinkPreview { .. } => "AttachDmLinkPreview",
            Self::DeleteChannelMessage { .. } => "DeleteChannelMessage",
            Self::DeleteDmMessage { .. } => "DeleteDmMessage",
            Self::AddChannelReaction { .. } => "AddChannelReaction",
            Self::AddDmReaction { .. } => "AddDmReaction",
            Self::RemoveChannelReaction { .. } => "RemoveChannelReaction",
            Self::RemoveDmReaction { .. } => "RemoveDmReaction",
            Self::SendFriendRequest { .. } => "SendFriendRequest",
            Self::ResolveNickname { .. } => "ResolveNickname",
            Self::AcceptFriendRequest { .. } => "AcceptFriendRequest",
            Self::RejectFriendRequest { .. } => "RejectFriendRequest",
            Self::RemoveFriend { .. } => "RemoveFriend",
            Self::ReportUser { .. } => "ReportUser",
            Self::BlockChanged { .. } => "BlockChanged",
            Self::AgeGateChanged => "AgeGateChanged",
            Self::ClaimNickname { .. } => "ClaimNickname",
            Self::ReleaseNickname => "ReleaseNickname",
            Self::ClaimLinkCode { .. } => "ClaimLinkCode",
            Self::ReleaseLinkCode => "ReleaseLinkCode",
            Self::ResolveLinkCode { .. } => "ResolveLinkCode",
            Self::AcceptLinkPush { .. } => "AcceptLinkPush",
            Self::DeclineLinkPush { .. } => "DeclineLinkPush",
            Self::RevokeDevice { .. } => "RevokeDevice",
            Self::ResetDeviceLists => "ResetDeviceLists",
            Self::PublishSelfRevocation { .. } => "PublishSelfRevocation",
            Self::PublishDestroyIdentity { .. } => "PublishDestroyIdentity",
            Self::PublishDelegatedDestroy { .. } => "PublishDelegatedDestroy",
            Self::ApproveDevice { .. } => "ApproveDevice",
            Self::RosterChanged { .. } => "RosterChanged",
            Self::UnregisterPushToken => "UnregisterPushToken",
            Self::KillAck => "KillAck",
            Self::DepositKillSignal { .. } => "DepositKillSignal",
            Self::RequestStateSync { .. } => "RequestStateSync",
            Self::RetryRelayDenials => "RetryRelayDenials",
            Self::RetryRelayDenial { .. } => "RetryRelayDenial",
            Self::SyncPersonalEmotes { .. } => "SyncPersonalEmotes",
            Self::RegisterPushToken { .. } => "RegisterPushToken",
            Self::SetPushPrefs { .. } => "SetPushPrefs",
            Self::SetOfflineInbox { .. } => "SetOfflineInbox",
            Self::SendTypingIndicator { .. } => "SendTypingIndicator",
            Self::SyncReadMarkers { .. } => "SyncReadMarkers",
            Self::SetInvisible { .. } => "SetInvisible",
            Self::SubscribeChannels { .. } => "SubscribeChannels",
            Self::UpdateChannelLayout { .. } => "UpdateChannelLayout",
            Self::PinMessage { .. } => "PinMessage",
            Self::UnpinMessage { .. } => "UnpinMessage",
            Self::SetStoragePledge { .. } => "SetStoragePledge",
            Self::SendFile(..) => "SendFile",
            Self::SendFileConverted(..) => "SendFileConverted",
            Self::RequestFile { .. } => "RequestFile",
            Self::CancelFileRequest { .. } => "CancelFileRequest",
            Self::ReadvertiseAutoDlPref => "ReadvertiseAutoDlPref",
            Self::VaultDownloadFile { .. } => "VaultDownloadFile",
            Self::VaultCardPressed { .. } => "VaultCardPressed",
            Self::VaultUploadFile(..) => "VaultUploadFile",
            Self::VaultUploadPrepared(..) => "VaultUploadPrepared",
            Self::DeleteVaultContent { .. } => "DeleteVaultContent",
            Self::RequestShardFromPeer { .. } => "RequestShardFromPeer",
            Self::WebRtcPeerConnected { .. } => "WebRtcPeerConnected",
            Self::WebRtcPeerDisconnected { .. } => "WebRtcPeerDisconnected",
            Self::WebRtcSendSignal { .. } => "WebRtcSendSignal",
            Self::WebRtcTransferComplete { .. } => "WebRtcTransferComplete",
            Self::WebRtcSendComplete { .. } => "WebRtcSendComplete",
            Self::WebRtcTransferProgress { .. } => "WebRtcTransferProgress",
            Self::WebRtcTransferFailed { .. } => "WebRtcTransferFailed",
            Self::CallSendSignal { .. } => "CallSendSignal",
            Self::SetCallPresence { .. } => "SetCallPresence",
            Self::VoiceChannelJoin { .. } => "VoiceChannelJoin",
            Self::VoiceChannelLeave { .. } => "VoiceChannelLeave",
            Self::VoiceMoveMember { .. } => "VoiceMoveMember",
            Self::VoiceRefuseMover { .. } => "VoiceRefuseMover",
            Self::VoiceChannelSendSignal { .. } => "VoiceChannelSendSignal",
            Self::VoiceSframeHeal { .. } => "VoiceSframeHeal",
            Self::ForwarderSendSignal { .. } => "ForwarderSendSignal",
            Self::JoinForwarderRoom { .. } => "JoinForwarderRoom",
            Self::LeaveForwarderRoom { .. } => "LeaveForwarderRoom",
            Self::SetPeerForwardingEnabled { .. } => "SetPeerForwardingEnabled",
            Self::SetForwarderExpectation { .. } => "SetForwarderExpectation",
            Self::EmbeddedForwarderOut { .. } => "EmbeddedForwarderOut",
            Self::ConferenceStart { .. } => "ConferenceStart",
            Self::ConferenceEnd { .. } => "ConferenceEnd",
            Self::ConferenceRequestJoin { .. } => "ConferenceRequestJoin",
            Self::ConferenceAdmit { .. } => "ConferenceAdmit",
            Self::ConferenceDeny { .. } => "ConferenceDeny",
            Self::ConferenceKick { .. } => "ConferenceKick",
            Self::ConferenceLeave { .. } => "ConferenceLeave",
            Self::ConferenceSendChat { .. } => "ConferenceSendChat",
            Self::StoreShardOnPeer { .. } => "StoreShardOnPeer",
            Self::CheckPendingJoinTimeout { .. } => "CheckPendingJoinTimeout",
            Self::RetryPendingJoin { .. } => "RetryPendingJoin",
            Self::ReleaseHeldDms { .. } => "ReleaseHeldDms",
            Self::DiscardPendingJoin { .. } => "DiscardPendingJoin",
            Self::RequestPendingJoinAgain { .. } => "RequestPendingJoinAgain",
            Self::WebRtcPingReport { .. } => "WebRtcPingReport",
            Self::WebRtcRouteReport { .. } => "WebRtcRouteReport",
            Self::WebRtcBroadcastReceived { .. } => "WebRtcBroadcastReceived",
            Self::WebRtcGossipOpReceived { .. } => "WebRtcGossipOpReceived",
            Self::InitiateRecoveryPool { .. } => "InitiateRecoveryPool",
            Self::JoinRecoveryPool { .. } => "JoinRecoveryPool",
            Self::StopRecoveryPool { .. } => "StopRecoveryPool",
            #[cfg(test)]
            Self::DebugSnapshot { .. } => "DebugSnapshot",
            #[cfg(test)]
            Self::DebugCommitSelfUpdate { .. } => "DebugCommitSelfUpdate",
            #[cfg(test)]
            Self::TestCarry { .. } => "TestCarry",
            #[cfg(test)]
            Self::TestCarryIn { .. } => "TestCarryIn",
            #[cfg(test)]
            Self::TestEnvelopeJson { .. } => "TestEnvelopeJson",
            #[cfg(test)]
            Self::TestConferenceLine { .. } => "TestConferenceLine",
            #[cfg(test)]
            Self::TestEnvelope { .. } => "TestEnvelope",
            #[cfg(test)]
            Self::TestAgeHeldCommits { .. } => "TestAgeHeldCommits",
            #[cfg(test)]
            Self::TestHoldsKeyPackage { .. } => "TestHoldsKeyPackage",
            #[cfg(test)]
            Self::TestJoinStashHolds { .. } => "TestJoinStashHolds",
            #[cfg(test)]
            Self::TestSealJoinBox { .. } => "TestSealJoinBox",
            Self::OverlaySetFlags { .. } => "OverlaySetFlags",
            Self::OverlaySetOwnLook { .. } => "OverlaySetOwnLook",
            Self::OverlayRefresh => "OverlayRefresh",
            Self::ChooseRestore { .. } => "ChooseRestore",
            Self::InviteLink { .. } => "InviteLink",
            Self::RefoldReviews { .. } => "RefoldReviews",
            Self::AnswerRefold { .. } => "AnswerRefold",
            Self::RequestOlderChannelHistory { .. } => "RequestOlderChannelHistory",
            Self::HistoryWindowChanged => "HistoryWindowChanged",
            Self::PeekChannelHistory { .. } => "PeekChannelHistory",
            Self::PeekClosed { .. } => "PeekClosed",
            Self::PeekPinned { .. } => "PeekPinned",
            Self::NodeOwnSet { .. } => "NodeOwnSet",
            Self::NodeOfferAnswer { .. } => "NodeOfferAnswer",
            Self::NodeOffersReconcile { .. } => "NodeOffersReconcile",
            Self::NodeOfferResend { .. } => "NodeOfferResend",
            Self::NodeConnect { .. } => "NodeConnect",
            Self::NodeTest { .. } => "NodeTest",
            Self::RequestFileTapped { .. } => "RequestFileTapped",
            Self::NodeFillEnded { .. } => "NodeFillEnded",
            Self::ForgetFileAsks { .. } => "ForgetFileAsks",
            Self::MediaBudgetChanged => "MediaBudgetChanged",
            Self::MediaBudgetPassed { .. } => "MediaBudgetPassed",
            Self::NodeHealth(..) => "NodeHealth",
            Self::NodeHealthMissed { .. } => "NodeHealthMissed",
        }
    }
}

/// TEST-ONLY: a snapshot of a node's live in-memory crypto state, answered by
/// the event loop for the harness's MLS/Olm inspectors.
#[cfg(test)]
#[derive(Debug, Clone, Default)]
pub(crate) struct DebugSnapshotReply {
    /// server_id -> the MLS group's leaf DEVICE ids: the raw device-keyed truth
    /// under the master-keyed CRDT member panel.
    pub mls_members: std::collections::HashMap<String, Vec<String>>,
    /// server_id -> current MLS epoch.
    pub mls_epoch: std::collections::HashMap<String, u64>,
    /// server_id -> digest of the current epoch: equal epochs, different digests = a fork.
    pub mls_epoch_auth: std::collections::HashMap<String, String>,
    /// group key -> every leaf as `(device, last written by a commit, its own tally epochs)`.
    pub mls_leaf_tallies: std::collections::HashMap<String, Vec<(String, bool, Vec<u64>)>>,
    /// group key -> the devices whose leaf does not declare the tally.
    pub mls_undeclared: std::collections::HashMap<String, Vec<String>>,
    /// group key -> hex of the epoch's SFrame base key (`export_secret("sframe")`).
    pub mls_sframe: std::collections::HashMap<String, String>,
    /// peer DEVICE id -> Olm session status: "none" | "unconfirmed" | "confirmed".
    pub olm_sessions: std::collections::HashMap<String, String>,
    /// peer DEVICE id -> the id of the Olm session we encrypt with; both sides of a
    /// working pair report the same one.
    pub olm_session_ids: std::collections::HashMap<String, String>,
    /// Every DEVICE id the loop currently believes is in a room with us. The relay's
    /// own view leads this one, so "the node has noticed a peer leave" has a signal
    /// to poll instead of a sleep.
    pub room_peers: Vec<String>,
    /// room -> the DEVICE ids the loop believes are in it.
    pub rooms: std::collections::HashMap<String, Vec<String>>,
    /// Every envelope this node aimed at a device over the Olm lane, oldest first, as
    /// (device, envelope JSON), whether or not a session let it go out.
    pub carried: Vec<(String, String)>,
    /// One-time keys our Olm account holds a private half for.
    pub olm_one_time_keys: usize,
    /// server_id -> the pending join's (`opened_at`, parked).
    pub pending_asks: std::collections::HashMap<String, (i64, bool)>,
    /// Groups we minted a KeyPackage for that no Welcome or sweep has taken yet.
    pub mls_minted: Vec<String>,
    /// server_id -> whether the join our leave waits on is past its wait (quiet).
    pub leaving: std::collections::HashMap<String, bool>,
    /// Peers this session already synced with (`synced_peers`).
    pub synced_peers: Vec<String>,
    /// Stream ids of the WS transfers we are receiving.
    pub ws_transfers: Vec<String>,
    /// Sender DEVICE id -> frames the inbound rate limit has dropped from it.
    pub rate_dropped: std::collections::HashMap<String, u64>,
    /// (server, sender device) whose dropped frames are still owed.
    pub drops_owed: Vec<(String, String)>,
    /// Group keys holding a staged commit for a retry.
    pub mls_held_commits: Vec<String>,
    /// Group keys holding a commit dropped at its bound, judged again for a repair.
    pub mls_lapsed_commits: Vec<String>,
    /// Group keys holding a staged Welcome for a retry.
    pub mls_held_welcomes: Vec<String>,
    /// group key -> the masters our probes found silent there (`LeadBook::skipped`).
    pub mls_silent: std::collections::HashMap<String, Vec<String>>,
    /// server_id -> its whole-log resync mark (`crdt_resync`).
    pub resync_marks: std::collections::HashMap<String, super::crdt_resync::Mark>,
    /// server_id -> the device asked for its whole log now.
    pub resync_asks: std::collections::HashMap<String, String>,
    /// Servers a digest ask or follow-up of ours may still bring ops for (`OpSync::busy`).
    pub digest_busy: Vec<String>,
    /// Servers holding a mark of our ops a relay refusal kept from everyone.
    pub unsent_marks: Vec<String>,
    /// Rooms this node takes as refused by the relay (`Denials::rooms`).
    pub denied_rooms: Vec<String>,
    /// Every (device, master) link in this node's own store, read over its pooled
    /// connection so a poll never opens a second one.
    pub device_links: Vec<(String, String)>,
    /// "server/channel" of every channel catch-up not yet ended (`ChannelAsks`).
    pub channel_catch_ups: Vec<String>,
    /// "server/channel" of every channel whose older history is still asked for (`fills_open`).
    pub channel_fills: Vec<String>,
    /// Servers whose catch-up still collects peers and will dispatch (`SyncCoordinator`):
    /// its asks, built then, are not in `channel_catch_ups` yet.
    pub catch_ups_collecting: Vec<String>,
}

// -- Wire protocol types (v2: encrypted) --

/// Unified message type for the Haven protocol.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "type")]
pub(crate) enum HavenMessage {
    /// Ask a peer for an Olm prekey bundle.
    ///
    /// SECURITY: receiving this makes us TEAR DOWN a working session, so it is
    /// DEVICE-signed (`crypto_handler::signed_key_request`). All four fields are
    /// `Option` + `#[serde(default)]` so a pre-rollout client's bare
    /// `{"type":"key_request"}` still deserializes.
    #[serde(rename = "key_request")]
    KeyRequest {
        /// Recipient device peer_id — blocks reflection at a third party.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        /// Unix seconds — freshness, blocks replay.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        /// Sender's DEVICE Ed25519 public key (protobuf, base64).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
    },

    /// An Olm prekey bundle: the Curve25519 keys a peer will ratchet with.
    ///
    /// SECURITY: these keys travel through the relay, so they are DEVICE-signed
    /// (`crypto_handler::signed_key_bundle`). Unsigned, a hostile relay could
    /// substitute its own keys and sit in the middle of the conversation. Same
    /// `Option` + `#[serde(default)]` rollout treatment as `KeyRequest`.
    #[serde(rename = "key_bundle")]
    KeyBundle {
        identity_key: String,
        one_time_key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        to: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ts: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
    },

    /// SECURITY: a PreKey (`message_type` 0) builds the receiver's inbound session
    /// on `identity_key`, so it must carry the sender DEVICE's signature over that
    /// key (`crypto_handler::olm_identity_signing_payload`). Without it a relay
    /// could open a session in any device's name (HOL-SEC-003); absent = refused.
    #[serde(rename = "encrypted")]
    Encrypted {
        message_type: usize,
        body: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        identity_key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_sig: Option<String>,
        /// Sender DEVICE Ed25519 public key (base64 protobuf) for `identity_sig`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity_pk: Option<String>,
    },

    // -- CRDT sync messages --

    #[serde(rename = "sync_request")]
    SyncRequest {
        server_id: String,
        state_vector_json: String,
        /// Sender's SERVER-GROUP MLS epoch, riding the plaintext first-contact sync so
        /// a stale member is detected the moment it re-enters the room: the responder
        /// serves an `MlsCommitCatchup` replay when the sender is behind, and probes
        /// the authority itself when it is AHEAD of us. Absent = old client.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mls_epoch: Option<u64>,
        /// Echoed by the answer: tells it from an answer to an older ask the relay kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<u64>,
        /// An ask for one page of the WHOLE log (`crdt_resync`), not a delta.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        full: Option<super::crdt_resync::FullAsk>,
        /// What the asker holds as a range digest; when present the vector is ignored
        /// (`crdt::digest`), which only a legacy-id server reads (`op_sync::reads_vector`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<crate::crdt::digest::OpDigest>,
        /// Rosters, the floor round and the witness ask (`sync_ext`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<Box<super::sync_ext::AskExt>>,
    },

    #[serde(rename = "sync_response")]
    SyncResponse {
        server_id: String,
        ops_json: String,
        /// The `nonce` of the ask this answers.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        nonce: Option<u64>,
        /// Set on the answer to a `full` ask.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        page: Option<super::crdt_resync::FullPage>,
        /// Set on the answer to a digest ask.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        digest: Option<crate::crdt::digest::DigestReply>,
        /// Rosters, a dropped base, the floor candidate and a witness (`sync_ext`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<Box<super::sync_ext::ReplyExt>>,
    },

    /// Full server state snapshot, sent alongside the op log when serving a join.
    /// Op logs can be incomplete (history loss, 1000-op compaction), so a joiner
    /// replaying ops alone can miss channels, layout or name. The responder's STATE
    /// is the base and ops merge on top. Honored only while a join is pending.
    #[serde(rename = "srv_snapshot")]
    ServerStateSnapshot {
        server_id: String,
        state_json: String,
    },

    #[serde(rename = "crdt_op")]
    CrdtOpBroadcast {
        server_id: String,
        op_json: String,
    },

    #[serde(rename = "join_request")]
    ServerJoinRequest {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        twitch_proof_json: Option<String>,
        /// Set by the joiner after they accept the NSFW "proceed at your own
        /// risk" prompt, so the receiver's NSFW gate lets them through.
        #[serde(default)]
        nsfw_confirmed: bool,
        /// Unix MILLISECONDS the user asked at: the request NONCE. Binds every answer
        /// to the ask it resolves, so a copy replayed out of the `~join` ring can never
        /// satisfy or reject a newer request. 0 = a client from before parked joins.
        #[serde(default)]
        requested_at: i64,
        /// The joiner's OWN master-signed device list. A member serving a PARKED join
        /// has by definition never been online with the joiner, so `resolve()` hands
        /// the device id straight back and the member entry would be device-keyed.
        /// Absent = a pre-parked client; the receiver falls back to the resolver.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_list: Option<crate::identity::roster::Roster>,
        /// True ONLY on the copy deposited into the room's `~join` ring. It is read out
        /// of a TTL buffer, possibly days later, by a member that was not there when it
        /// was written, so it is held to stricter rules than the live unicast copy: no
        /// coordinator-gate bypass, no interactive rejections written into the ring.
        #[serde(default)]
        parked: bool,
        /// The joiner's MLS KeyPackage, base64 of the serialised package. Set ONLY on
        /// the parked ring copy (`deposit_parked_join`); a live request carries `None`
        /// and bootstraps on its SyncResponse instead. A KeyPackage is public material
        /// by construction, so it rides a frame any invite-holder can pull without
        /// widening what the ring exposes. Absent = a client from before rung 2.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key_package: Option<String>,
        /// The joiner's reply key for this row (X25519, public half): every answer to
        /// the request is sealed to it, so only the joiner reads them.
        #[serde(default)]
        reply_key: String,
        /// Who is asking: the joiner's signed card (A28), so the member deciding needs
        /// no Olm session with a stranger to learn a name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<SignedCard>,
        /// The card's avatar on the live copy only; the ring copy stays small.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        avatar_b64: String,
        /// The joiner's master-signed ask for this `requested_at`: the admitting
        /// member copies it into `MemberAdded`, which every member refuses without it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<crate::crdt::operations::JoinAsk>,
        /// The clock of our own leave this ask follows, when we hold one: a member counts
        /// `requested_at` against our leave only when that leave ended our last
        /// membership, so an ask from an earlier rejoin, handed back, never outruns a
        /// later leave stamped at the same clock lead.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        follows_leave: Option<crate::crdt::hlc::HlcTimestamp>,
    },

    #[serde(rename = "join_rejected")]
    ServerJoinRejected {
        server_id: String,
        reason: String,
        /// The `requested_at` of the request being refused.
        ///
        /// Load-bearing since parked joins: a refusal rides
        /// `send_message_to_peer_in_room`, so the relay BUFFERS it for an absent joiner
        /// and replays it on that device's next join of the server room, which is
        /// usually the user asking again. Without the nonce that stale copy would kill
        /// the fresh request. It must equal the pending ask exactly.
        #[serde(default)]
        requested_at: i64,
    },

    /// A member's answer to a join, published on the server room's `~join`
    /// pseudo-topic so it survives the joiner being offline and tells the other
    /// members the join is already resolved. Not a second CRDT ingest path:
    /// `op_json` carries the very `MemberAdded` op the admitting member authored,
    /// and receivers route it through the same author-validated apply the
    /// plaintext `CrdtOpBroadcast` arm uses.
    #[serde(rename = "join_resolved")]
    ServerJoinResolved {
        #[serde(default)]
        server_id: String,
        /// The joiner's MASTER identity (never a device id): the key the CRDT
        /// member entry and the local `join_resolutions` map are stamped under.
        #[serde(default)]
        joiner_master: String,
        /// The `requested_at` of the request this answers.
        #[serde(default)]
        requested_at: i64,
        #[serde(default)]
        admitted: bool,
        /// "" when admitted, else the same reason string `ServerJoinRejected`
        /// carries.
        #[serde(default)]
        reason: String,
        /// The `MemberAdded` CrdtOp JSON when admitted, else None.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        op_json: Option<String>,
    },

    /// A joiner gave up its ask (Leave while pending, or Discard): its own signed
    /// withdrawal, sealed to the members like the ask, into the `~join` ring and live.
    /// Members record it as a `JoinWithdrawn` op, so the ask admits nobody after it.
    /// A 0.14 member cannot open it and keeps its old behaviour.
    #[serde(rename = "join_withdrawn")]
    ServerJoinWithdrawn {
        server_id: String,
        /// The joiner's MASTER identity, the withdrawal's signer.
        joiner_master: String,
        withdrawal: Box<crate::crdt::operations::JoinWithdrawal>,
        /// The ring copy, read back by members as they return.
        #[serde(default)]
        parked: bool,
    },

    /// A join-lane message sealed to the server's join key or to a joiner's reply key
    /// (`node/join_lane.rs`), always in the server's own room.
    #[serde(rename = "join_sealed")]
    JoinSealed {
        eph: String,
        ct: String,
        /// The number of the door the box is sealed to or from (`join_lock`).
        #[serde(default)]
        n: u64,
        /// On an answer to a joiner, that door's public half, so the joiner can tell
        /// an answer from an older door from a box that is not for it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        door: String,
    },

    /// A member device the relay hides in its server's room (its door is older than
    /// the relay's newest lock) asks the members who see it for the newest door
    /// (`node/door_room.rs`). Carries nothing the relay does not already know.
    #[serde(rename = "door_ask")]
    DoorAsk {
        server_id: String,
        /// Fresh per ask: salts the answerers' order so no member can grind ids into it.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        nonce: String,
    },

    /// HOL-SEC-286: an owner device on its settled line tells a member its restore dropped
    /// it (`settled_out::judge`). Olm only; never folded, served or stored by anyone else.
    #[serde(rename = "settled_out")]
    SettledOut {
        notice: Box<super::settled_out::SettledOutNotice>,
    },

    /// HOL-SEC-286: a member in a recovery hold its fold does not count asks the owner's
    /// devices whether the settling dropped it, proving its admission by a device that
    /// opened the hold. Olm only.
    #[serde(rename = "settled_ask")]
    SettledAsk {
        server: String,
        #[serde(default)]
        devices: Vec<String>,
        admission: Box<crate::crdt::operations::CrdtOp>,
    },

    /// The newest door of a server, sealed to the asking device's own key: what it
    /// proves to the relay with until its state holds that door.
    #[serde(rename = "door_grant")]
    DoorGrant {
        server_id: String,
        n: u64,
        eph: String,
        ct: String,
    },

    /// Hands a removed or banned member the signed op that removes it: it leaves
    /// once its own fold no longer lists it, never on the notice alone.
    #[serde(rename = "member_kick")]
    MemberKickBroadcast {
        server_id: String,
        op_json: String,
    },

    #[serde(rename = "ch_sync_req")]
    ChannelSyncRequest {
        server_id: String,
        channel_id: String,
        since_timestamp: i64,
        /// Per-sender latest timestamps for gap-free sync.
        /// Empty = legacy (fall back to since_timestamp).
        #[serde(default)]
        sender_timestamps: HashMap<String, i64>,
        /// What the requester holds behind its watermarks; see [`GapDigest`].
        /// Absent from older clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<GapDigest>,
        /// The asker honours a page's `held_from`. An older asker does not, and a holder
        /// lacking part of what it asked answers it no rows and more to come, as before.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        partial_ok: bool,
        /// Nothing at or after this timestamp is wanted: the ask for a stretch the asker
        /// still lacks. An older responder serves past it, which costs only bytes.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        /// Serve the NEWEST rows of the stretch `[since + 1, until)` first; watermarks and
        /// the gap digest are ignored. See `sync_handler::PageShape`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
        /// Rows per newest-first page, clamped to 20..=200; ascending pages stay 200.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u16>,
        /// A row the asker holds: no row below it is wanted from any sender, named or not.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        from_row: Option<i64>,
        /// The message id of the row at `until` a newest-first page ended on: the next
        /// page is the rows strictly below (until, until_mid). Without it, below `until`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_mid: Option<String>,
        /// An ascending NEXT page's keyset cursor: the rows strictly after (since_timestamp,
        /// after_mid) in (timestamp, message id) order, so a crowded millisecond pages
        /// through. "" = the whole of `since_timestamp` again. Refused with newest_first or until.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        after_mid: Option<String>,
        /// The asker's nonce for this ask, echoed on every page answering it: a page counts
        /// only against the ask it names (the asked-set), and only once.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// Continue the differing GAP days past this cursor. Set (with or without
        /// `changes_after`) = a continuation: the responder serves no tail rows.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_after: Option<Box<RowCursor>>,
        /// The asker's change digest of held rows (HOL-SEC-245): per UTC day of each
        /// row's latest change, count and XOR of its change key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<Box<GapDigest>>,
        /// Continue the differing CHANGE days past this cursor (a continuation).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_after: Option<Box<RowCursor>>,
        /// Pinned posts asked by id (T5b): the page carries only those rows of the
        /// channel, at most 32, and only from a shape asking nothing else. An older
        /// responder ignores it and serves the rows after `since_timestamp` (i64::MAX:
        /// none).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mids: Option<Vec<String>>,
    },

    #[serde(rename = "dm_sync_req")]
    DmSyncRequest {
        /// Latest DM timestamp the requester has from this peer.
        since_timestamp: i64,
        /// Multi-device peer-fallback: the responder serves BOTH directions of the
        /// conversation, not just `is_mine = 1`, so a friend re-serves the requester's
        /// OWN messages sent from another device that is now offline. Omitted by
        /// single-device requesters (false = the unchanged one-directional path).
        #[serde(default)]
        both_directions: bool,
        /// What the requester holds behind `since_timestamp`; see [`GapDigest`].
        /// Absent from older clients.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap: Option<GapDigest>,
        /// The asker's change digest of the conversation's held rows (HOL-SEC-247): per
        /// UTC day of each row's latest change, count and XOR of its change key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes: Option<Box<GapDigest>>,
        /// Continue the differing CHANGE days past this cursor. Any cursor set = a
        /// continuation: no since rows, no ask back.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_after: Option<Box<RowCursor>>,
        /// Continue the differing GAP days past this cursor (a continuation).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_after: Option<Box<RowCursor>>,
        /// The asker's nonce, echoed on the gap and change pages answering it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// 0.15.1 (`DM_HISTORY_PLAN.md`): one page of the conversation's newest rows after
        /// `since_timestamp` and strictly below the cursor, sent oldest first; no gap,
        /// change or ask-back part. A 0.15.0 app answers it ascending from `since`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
        /// Rows of a newest-first page, clamped to 20..=200.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u16>,
        /// With `until_mid`, the newest-first cursor: rows strictly below it in
        /// (timestamp, message id) order.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until: Option<i64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        until_mid: Option<String>,
        /// 0.16: message ids of the asker's OWN large posts it holds without their
        /// storage-node ref; the responder re-serves those it may hand the ref of
        /// (`blob_ref::serve_for`). An older app ignores it.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refs: Vec<String>,
    },

    /// Multi-device sibling DM backfill: a sibling device asks for the FULL DM
    /// history across ALL conversations, both directions. Honored ONLY from a
    /// `same_identity` sender, because a friend must never pull our DB.
    /// `per_convo_since` carries `(friend_master, latest_ts)` high-water marks and
    /// omitted conversations are served from 0; the responder replies with one
    /// `DmSiblingSyncBatch` per conversation.
    #[serde(rename = "dm_sib_sync_req")]
    DmSiblingSyncRequest {
        #[serde(default)]
        per_convo_since: Vec<(String, i64)>,
        /// Per conversation, what the requester holds behind its `since`; see
        /// [`GapDigest`]. Absent from older clients.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        gaps: HashMap<String, GapDigest>,
        /// Per conversation, the change digest (HOL-SEC-247); see `DmSyncRequest::changes`.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        changes: HashMap<String, GapDigest>,
        /// Per conversation, continue its differing change days past this cursor. Any
        /// cursor in either map = a continuation: no since or gap rows for any other.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        changes_after: HashMap<String, RowCursor>,
        /// Per conversation, continue its differing gap days past this cursor.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        gap_after: HashMap<String, RowCursor>,
        /// The asker's nonce, echoed on every gap and change page.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// 0.15.1: a conversation `per_convo_since` leaves out gets only its newest page,
        /// newest first, instead of its whole history from the start.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        tails: bool,
        /// Rows of each newest-first page, clamped to 20..=200.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        limit: Option<u16>,
        /// 0.15.1, a FILL ask: only these conversations, each one newest-first page below
        /// its cursor; `per_convo_since` is then read by 0.15.0 apps only.
        #[serde(default, skip_serializing_if = "HashMap::is_empty")]
        desc: HashMap<String, DescCursor>,
        /// 0.16: message ids of large posts, of any conversation, the asker holds without
        /// their storage-node ref; see `DmSyncRequest::refs`.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        refs: Vec<String>,
    },

    /// Multi-device: the creator of a NEW server tells its OWN siblings that the
    /// server exists, because the room is brand-new and a sibling has no other way
    /// to learn. The sibling runs its normal join flow; the creator's request
    /// handler same-identity fast-paths it, with no Twitch or ban gate for a co-owner.
    #[serde(rename = "sib_server_announce")]
    SiblingServerAnnounce {
        server_id: String,
        /// The owner the announcing device holds as the server's anchor, pinned on our
        /// join so no member's snapshot can name another.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<String>,
        /// The server's join key, public half: our join request is sealed to it like
        /// anyone's. `None` until the owner has set one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        join_key: Option<String>,
        /// The announcing device just made or joined it. A re-share of what it holds
        /// leaves this false, and the join it starts here is quiet.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        fresh: bool,
    },

    /// Multi-device: the identity's age-restricted choice for its phones, from one of
    /// our own devices. Deposited in our inbox too, so a phone away when a computer
    /// turned it off still learns it.
    #[serde(rename = "age_gate_sync")]
    AgeGateSync {
        #[serde(default)]
        entry: super::age_gate::AgeGateEntry,
    },

    // -- MLS group encryption messages --

    /// MLS-encrypted channel message. `channel_id` `None` = the server-wide group;
    /// `Some(cid)` = that restricted channel's per-channel subgroup, keyed by
    /// `subgroup_id(server_id, cid)`.
    #[serde(rename = "mls_msg")]
    MlsChannelMessage {
        server_id: String,
        body: String, // base64 MLS ciphertext
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
    },

    /// KeyPackage from a peer wanting to join an MLS group. Rides Olm only: whoever
    /// reads it can seat its device in a group of its own (standing residual R6).
    /// `channel_id` selects server group (None) vs a channel subgroup (Some).
    #[serde(rename = "mls_kp")]
    MlsKeyPackage {
        server_id: String,
        key_package: String, // base64 serialized KeyPackage
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
    },

    /// Welcome message sent to a joiner after add_members().
    /// `channel_id` selects server group (None) vs a channel subgroup (Some).
    #[serde(rename = "mls_welcome")]
    MlsWelcome {
        server_id: String,
        welcome: String, // base64 serialized Welcome
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        /// A meeting host's proof: the Welcome is staged only from the device it binds
        /// (`conference::welcome_host`), and the sender leaf's master must hash with its
        /// nonce to the meeting id (`conference::hosts_meeting`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        conf_host: Option<ConfHost>,
    },

    /// Commit message (membership change) from the server owner.
    /// `channel_id` selects server group (None) vs a channel subgroup (Some).
    #[serde(rename = "mls_commit")]
    MlsCommit {
        server_id: String,
        commit: String, // base64 serialized Commit
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        /// POST-merge epoch of this commit. Commits ride a single room broadcast, so
        /// they also reach fresh joiners already at this epoch and duplicate
        /// deliveries; receivers at or past it skip processing instead of erroring into
        /// the drop-group and re-bootstrap path. Absent from legacy senders.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch: Option<u64>,
    },

    /// Request peers to send their KeyPackages for MLS group bootstrap.
    /// `channel_id` selects server group (None) vs a channel subgroup (Some).
    #[serde(rename = "mls_kp_req")]
    MlsKeyPackageRequest {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        /// The requester's own copy of the group, which a holder judges a repair of its
        /// leaf against (HOL-SEC-209). Absent from 0.14 requesters, which 0.14 ignores.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view: Option<EpochView>,
    },

    /// Plaintext epoch probe: "my MLS group for this key sits at `epoch`, am I
    /// behind?" Sent to the group authority at VC join and from SFrame heal step 2.
    /// A present-but-stale group is otherwise INVISIBLE: commits ride an unbuffered
    /// 0x03 room broadcast and every recovery trigger keys on `has_group`, so a
    /// member that missed join-churn commits sits on a stale SFrame key until the
    /// escalated heal. Plaintext by the sync rule: the prober's MLS is stale.
    ///
    /// `epoch_auth` is a digest of the prober's epoch authenticator: at an equal
    /// epoch a different digest means the prober holds a fork.
    #[serde(rename = "mls_epoch_probe")]
    MlsEpochProbe {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        epoch: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        epoch_auth: Option<String>,
        /// The echo a 0.13 receiver sends to a probe that needed an answer; never answered.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        answer: bool,
        /// The prober's gate is on (design g13w2-f §3): of two forks across the flip the
        /// OFF side's yields. 0.12.2 never sets it.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        standing: bool,
    },

    /// A member device that is not the group's committer passes on a KeyPackage it was
    /// sent to the committer its own election names. The package is signed by the
    /// device it seats, so the forwarder vouches for nothing.
    #[serde(rename = "mls_kp_forward")]
    MlsKeyPackageForward {
        server_id: String,
        key_package: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
    },

    /// What a KeyPackage's receiver did with it, so a leafless asker steps on to the
    /// next member at once instead of after the re-ask timer. `package` is
    /// [`super::standing::package_tag`]. Rides Olm, like the package it answers.
    #[serde(rename = "mls_kp_ack")]
    MlsKeyPackageAck {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        #[serde(default)]
        package: String,
        #[serde(default)]
        outcome: super::standing::KpOutcome,
        /// With `Forwarded`, the master it went to: a repair we answered then takes that
        /// master's Welcome (`LeadBook::repair_delegate`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        via: Option<String>,
    },

    /// The group's committer hands one device a turn to refresh its own leaf at
    /// `epoch` (AR-25): it commits nothing in that group until the turn ends.
    #[serde(rename = "mls_update_turn")]
    MlsUpdateTurn {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        epoch: u64,
        nonce: u64,
    },

    /// The turn holder's staged self-update, sent to the committer alone, which
    /// broadcasts it if the turn is still open and drops it otherwise.
    #[serde(rename = "mls_update_turn_commit")]
    MlsUpdateTurnCommit {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        epoch: u64,
        nonce: u64,
        commit: String,
    },

    /// The turn holder will not commit for this turn.
    #[serde(rename = "mls_update_turn_declined")]
    MlsUpdateTurnDeclined {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        epoch: u64,
        nonce: u64,
    },

    /// Replay of missed MLS commit frames to ONE stale member, in ascending epoch
    /// order, as `(post_merge_epoch, base64_commit)`. The SAME bytes that already
    /// rode the server-room `MlsCommit` broadcast, so replaying them to a verified
    /// member leaks nothing and the receiver revalidates every frame through the
    /// normal OpenMLS commit-apply path. The non-churning repair: remove+re-add
    /// bumps the epoch for everyone and feeds a churn spiral.
    #[serde(rename = "mls_commit_catchup")]
    MlsCommitCatchup {
        server_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        channel_id: Option<String>,
        commits: Vec<(u64, String)>,
    },

    // -- Conferences (node/conference.rs; reports/shipped/voice-and-media/CONFERENCES_PLAN.md) --
    // The knock and every host frame ride inside `MeetingSealed`, under the key the
    // meeting link carries: they hold names, avatar hashes and the host's master.

    /// A meeting-lane message sealed under a key derived from the meeting link's key
    /// (`conference::seal_meeting`), bound to the meeting's room and its sender.
    #[serde(rename = "meeting_sealed")]
    MeetingSealed {
        nonce: String,
        ct: String,
    },

    /// Joiner to the conf room: knock on the door, carrying a fresh MLS KeyPackage
    /// so admission is a single host-side commit. `avatar_hash` is a HASH (a
    /// stranger surface is a light announce, never blobs); `code_proof` is
    /// `conference::knock_proof` for the knocking device, or empty.
    #[serde(rename = "conf_join_req")]
    ConferenceJoinRequest {
        conf_id: String,
        display_name: String,
        #[serde(default)]
        avatar_hash: String,
        key_package: String,
        #[serde(default)]
        code_proof: String,
    },

    /// Host → joiner: not getting in (wrong_code / declined / ended).
    #[serde(rename = "conf_join_denied")]
    ConferenceJoinDenied {
        conf_id: String,
        reason: String,
        host: ConfHost,
    },

    /// Host → joiner: lobby banner ("waiting for X's meeting").
    #[serde(rename = "conf_lobby")]
    ConferenceLobbyInfo {
        conf_id: String,
        host_name: String,
        #[serde(default)]
        host_avatar_hash: String,
        host: ConfHost,
    },

    /// MLS-encrypted conference chat line — RAM-only on both ends, decrypted
    /// under the `conf:{id}` group; NEVER persisted or ring-buffered.
    #[serde(rename = "conf_chat")]
    ConferenceChat {
        conf_id: String,
        body: String,
    },

    #[serde(rename = "conf_ended")]
    ConferenceEnded {
        conf_id: String,
        host: ConfHost,
    },

    /// Host → kicked member: you were removed (the MLS remove commit already
    /// cut them off cryptographically — this is the courtesy teardown signal).
    #[serde(rename = "conf_kicked")]
    ConferenceKicked {
        conf_id: String,
        host: ConfHost,
    },

    // -- Profile sync --

    /// Our profile, to a device of our own, a friend's or a co-member's; nobody else
    /// gets more than the card.
    #[serde(rename = "profile_update")]
    ProfileUpdate {
        display_name: String,
        status: String,
        about_me: String,
        updated_at: i64,
        #[serde(default)]
        avatar_b64: String,
        #[serde(default)]
        banner_b64: String,
        #[serde(default)]
        is_invisible: bool,
        #[serde(default)]
        twitch_username: String,
        /// Multi-device: the sender's master-signed device list (Phase 6).
        /// `None` from older clients → sender is treated as single-device.
        #[serde(default)]
        device_list: Option<crate::identity::roster::Roster>,
        /// Hex SHA-256 of the sender's current avatar/banner blob; empty = no blob.
        /// Re-announces are LIGHT (empty b64 = "no change") and carry only the hashes,
        /// so a stale receiver pulls once instead of every reconnect re-shipping blobs.
        #[serde(default)]
        avatar_hash: String,
        #[serde(default)]
        banner_hash: String,
        /// Showcase board JSON. `None` from clients that predate boards —
        /// receivers PRESERVE their stored board (a status edit from an old
        /// client must not wipe it). `Some("")` = explicit clear.
        #[serde(default)]
        showcase_board: Option<String>,
        /// Showcase asset bundle (game covers/artwork), avatar-style blob
        /// semantics: "" = no change, "CLEAR" = clear, else base64. Rides
        /// ONLY full sends; light announces carry the hash below.
        #[serde(default)]
        showcase_assets_b64: String,
        #[serde(default)]
        showcase_assets_hash: String,
        /// Avatar frame ID (issue #54): `""` = none, `"b:<hue>"` = a built-in
        /// procedural frame, 64-hex = an asset-rail blob hash. Never the bytes; the art
        /// is PULLED on demand so it can be evicted, unlike this push. `None` from
        /// clients that predate frames and receivers PRESERVE it (a status edit must
        /// not wipe somebody's frame); `Some("")` = explicit clear.
        #[serde(default)]
        avatar_frame: Option<String>,
        /// Asset-rail hash of the sender's ANIMATED avatar (issue #54's follow-up):
        /// `""` = none, 64-hex = a blob to pull under `AssetKind::Profile`. NEVER the
        /// bytes, so a profile push stays kilobytes while the animation is pulled on
        /// demand and LRU-evicted. `None` from clients that predate it and receivers
        /// PRESERVE it; `Some("")` = explicit clear.
        #[serde(default)]
        avatar_anim: Option<String>,
        /// Asset-rail hash of the sender's ANIMATED banner. See `avatar_anim`.
        #[serde(default)]
        banner_anim: Option<String>,
        /// Support credentials: a JSON array of self-contained blind-signature entries,
        /// each binding this profile's MASTER peer id to an item. Capped text, so it
        /// rides the light announce like the showcase board. `None` from clients that
        /// predate it and receivers PRESERVE it; `Some("")` clears, but only when
        /// `support_creds_sig` verifies over it. Verified entry by entry on ingest
        /// (`support_creds::sanitize_incoming_support_creds`) and deliberately outside
        /// the profile signature: an entry already binds the identity.
        #[serde(default)]
        support_creds: Option<String>,
        /// The MASTER's Ed25519 signature (base64) over `(peer_id, updated_at,
        /// support_creds)`, sent whenever `support_creds` is `Some`, including
        /// `Some("")`. REQUIRED on ingest: a receiver applies `support_creds` only
        /// under a valid signature and otherwise PRESERVES what it stored, so
        /// stripping it in flight changes nothing. The credentials are unforgeable
        /// without it; this is what stops a relay DENYING them.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        support_creds_sig: Option<String>,
        /// The sender's name colour (#140, `node::name_color`): `1:` and one to three
        /// lowercase hex RGB stops. `None` from clients that predate it and receivers
        /// PRESERVE it; `Some("")` = the hashed colour. Outside `hollow-profile2` so every
        /// shipped profile signature still verifies, and applied ONLY under
        /// `name_color_sig`; a refused field preserves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color: Option<String>,
        /// The MASTER's Ed25519 signature (base64) over `(master, updated_at,
        /// profile_sig, name_color)` (`name_color::sig_payload`), sent whenever
        /// `name_color` is `Some`, including `Some("")`. REQUIRED on ingest.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color_sig: Option<String>,
        /// The person's profile background (#187, `node::profile_background`) under its
        /// own master signature. `None` from clients that predate it and receivers
        /// PRESERVE it; so does a field whose signature fails.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<Box<BackgroundField>>,
        /// Owner's signature over the relayable subset of this profile
        /// (`crypto_handler::profile_signing_payload`). REQUIRED on ingest; receivers
        /// store it so they can forward it in a `ProfileRelay`, which is what stops a
        /// forwarder asserting a third party's profile.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_sig: Option<String>,
        /// Owner MASTER public key (base64 protobuf) paired with `profile_sig`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_pk: Option<String>,
        /// The sender's own signed card (D6).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Box<SignedCard>>,
        /// The stream overlay field. Absent (an older client) = `show`; a field that
        /// fails its own signature is absent and what we stored is kept.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_overlay: Option<Box<OverlayField>>,
    },

    // -- Friends --

    #[serde(rename = "friend_request")]
    FriendRequest {
        requested_at: i64,
        /// Async friending: the sender's Olm prekey bundle, so the accepter can build a
        /// session without ever being online at the same moment. Absent = a
        /// pre-async-friending client, which falls back to lazy co-presence exchange.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        carried_bundle: Option<CarriedBundle>,
        /// The sender's own master-signed device list, so the accepter can check the
        /// carried bundle's device really speaks for that master WITHOUT having
        /// ingested a ProfileUpdate first (a stranger, by definition, has not).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_list: Option<crate::identity::roster::Roster>,
        /// The sender's name and avatar, sealed to the target (A28): a stranger's
        /// incoming request shows who is asking, and the relay carrying it cannot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sealed_card: Option<SealedCard>,
    },

    /// The target's card sealed back to a requester, left in the requester's mailbox
    /// (A28): the requester sees whom it asked while the two share no room, which
    /// would show it the target's devices (C-OLM-02).
    #[serde(rename = "friend_card")]
    FriendCard {
        /// The request it answers; only that pending row of the requester takes it.
        requested_at: i64,
        sealed_card: SealedCard,
    },

    #[serde(rename = "friend_accept")]
    FriendAccept {
        /// Stamp of the request this accept answers. The receiver drops a stamped
        /// accept older than its current request (a relay-parked or mailbox-replayed
        /// copy after a remove and re-add); absent from pre-0.11.1 senders, which
        /// stay honoured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        requested_at: Option<i64>,
        /// The accepter's own master-signed device list, so the requester can tell
        /// whose accept this is with a cold resolver (as on `FriendReject`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_list: Option<crate::identity::roster::Roster>,
    },

    #[serde(rename = "friend_reject")]
    FriendReject {
        /// The `requested_at` of the request being declined, so a stale or replayed
        /// reject can never delete a NEWER request or an accepted friendship.
        /// 0 = a pre-2026-08-29 client: "decline whatever is pending".
        #[serde(default)]
        requested_at: i64,
        /// The decliner's OWN master-signed device list, exactly what a `FriendRequest`
        /// carries and for exactly the same reason: the requester has never been online
        /// with us, so `resolve()` alone returns the raw device id and misses the
        /// master-keyed friend row. The list makes attribution cryptographic instead of
        /// dependent on a prior meeting. Absent = a pre-carried-list client, and the
        /// receiver falls back to the resolver.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_list: Option<crate::identity::roster::Roster>,
    },

    #[serde(rename = "friend_remove")]
    FriendRemove {
        /// When the remover ended the friendship: past that friendship's stamp on every
        /// device of theirs, whatever its clock, so a receiver whose friendship is newer
        /// knows a late copy of an earlier removal. Absent from pre-0.13 senders.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        at: Option<i64>,
    },

    /// A master-signed destruction order told to a FRIEND, whose contact is gone.
    /// Our own devices get [`MessageEnvelope::DestroyIdentityOrder`] or the relay's
    /// kill list instead. The receiver branches on whose master signed it.
    #[serde(rename = "identity_destroyed")]
    IdentityDestroyed {
        #[serde(default)]
        destroy: Box<DestroyIdentity>,
    },

    /// Multi-device: one device shares its accepted-friend list with a SIBLING of
    /// the same master, so a freshly-linked device learns its identity's friends
    /// and can join their DM rooms. Sent DIRECTLY, only after
    /// `resolver::same_identity` confirms the recipient is our own other device.
    /// Carries no message history, and is idempotent on the receiver.
    #[serde(rename = "friend_list_sync")]
    FriendListSync {
        #[serde(default)]
        friends: Vec<FriendListEntry>,
        /// Friendships we ended, so a sibling that missed one drops its older row. Kept
        /// out of `friends`, which an older device reads as accepted whatever the status.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        removed: Vec<FriendRemoval>,
        /// Blocks and unblocks, so every device of ours refuses the same people.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        blocks: Vec<BlockEntry>,
    },

    /// Multi-device: ask a SIBLING device to send us its friend list. The pull
    /// companion to `FriendListSync`, for the join-timing race where a freshly
    /// linked device's profile reached the established device before it was
    /// listening, so nothing was ever pushed. On detecting a sibling we both push
    /// and request. Verified-self only; the responder replies with `FriendListSync`.
    #[serde(rename = "friend_list_request")]
    FriendListRequest,

    /// Multi-device MANUAL state sync ("Sync from this device"). The DESTINATION
    /// device sends this to a chosen SOURCE sibling, which re-announces EVERY
    /// server it holds (`SiblingServerAnnounce` each) and re-shares its friend list.
    /// The on-demand equivalent of the reconnect re-announce, and the escape hatch
    /// for when automatic sibling sync did not converge. Verified-self only.
    #[serde(rename = "sibling_state_sync_request")]
    SiblingStateSyncRequest,

    /// Multi-device read state (issue #80): where THIS device's reading stands,
    /// one entry per conversation. Sent live on every pointer move and as a full
    /// snapshot when a sibling is verified. Verified-self only; the receiver
    /// advances by timestamp and never regresses.
    #[serde(rename = "read_markers")]
    ReadMarkers {
        #[serde(default)]
        markers: Vec<ReadMarker>,
    },

    /// To our own devices only: the call, voice channel or meeting this device is
    /// in now, or `None` once it is free. Sent on every change, and with `ask` to
    /// each sibling as it is verified, which answers with its own: a sibling that
    /// was away learns of the call even when its return is no news to the other.
    #[serde(rename = "sibling_call_state")]
    SiblingCallState {
        #[serde(default)]
        presence: Option<CallPresence>,
        #[serde(default)]
        ask: bool,
    },

    /// To our own devices only: "desktop" or "phone", never a platform or a host
    /// name, so a sibling can name this device in its Devices list.
    #[serde(rename = "device_kind")]
    DeviceKind {
        #[serde(default)]
        kind: String,
    },

    /// Multi-device: one device shares personal ("Mine") emote rows with a SIBLING
    /// of the same master. A delta after an add or remove and the full set on
    /// sibling verification are the SAME message, because the receiver merges row
    /// by row (per-name last-write-wins on `added_at`, empty hash = tombstone).
    /// Carries no bytes: a missing blob is pulled over the asset rail. Sent
    /// DIRECTLY, only after `resolver::same_identity` confirms our own device.
    #[serde(rename = "personal_emote_sync")]
    PersonalEmoteSync {
        #[serde(default)]
        emotes: Vec<PersonalEmoteEntry>,
    },

    // -- Multi-device link (HOL-SEC-002, `link_pake`) --

    /// (Joiner to presenter) The SPAKE2 opening, keyed by the code's secret part.
    #[serde(rename = "link_pake")]
    LinkPake {
        #[serde(default)]
        msg: String,
    },

    /// (Presenter to joiner) The SPAKE2 answer and the key confirmation.
    #[serde(rename = "link_pake_reply")]
    LinkPakeReply {
        #[serde(default)]
        msg: String,
        #[serde(default)]
        confirm: String,
    },

    /// A `link_pake::LinkInner` sealed under the handshake's key for one direction.
    #[serde(rename = "link_sealed")]
    LinkSealed {
        #[serde(default)]
        ct: String,
    },

    /// (Populated → empty) The populated device declined the link request.
    #[serde(rename = "link_declined")]
    LinkDeclined,

    /// (Empty to populated) the empty device received and stashed the full snapshot.
    /// The sender holds its "sending" spinner until this lands: bytes leaving our
    /// WS channel are NOT proof of receipt. `link_id` matches the stream id.
    #[serde(rename = "link_snapshot_ack")]
    LinkSnapshotAck {
        #[serde(default)]
        link_id: String,
    },

    /// Lightweight notification hint for unsubscribed channels (topic routing).
    /// Sent via SendToRoom (0x03) so all room members receive it.
    #[serde(rename = "notif_hint")]
    ChannelNotificationHint {
        server_id: String,
        channel_id: String,
        #[serde(default)]
        message_id: String,
        #[serde(default)]
        has_everyone: bool,
        #[serde(default)]
        mentioned_names: Vec<String>,
        /// Kept for pre-0.9.1 receivers (any-reply flag); new receivers gate on
        /// `reply_to_sender` instead — a bare "is a reply" made the mentions-only
        /// level fire on every reply to anyone.
        #[serde(default)]
        is_reply: bool,
        /// MASTER id of the replied-to message's author (sender looks it up in
        /// its own store). Receivers compare against their own identity.
        #[serde(default)]
        reply_to_sender: Option<String>,
    },

    // -- Public channels: removed --

    /// Every frame of the removed public channels (0.14.x and older): posts, edits,
    /// link cards, deletions, reactions, the guest list and page, the channel config
    /// notice and the guest file header. It parses so that one arriving from an old
    /// client is refused by name; nothing in it is read, and it is never sent.
    #[serde(
        rename = "pub_ch_msg",
        alias = "pub_ch_edit",
        alias = "pub_lp_set",
        alias = "pub_ch_del",
        alias = "pub_ch_react",
        alias = "pub_ch_unreact",
        alias = "pub_ch_list_req",
        alias = "pub_ch_list_resp",
        alias = "pub_ch_sync_req",
        alias = "pub_ch_sync_resp",
        alias = "pub_ch_config",
        alias = "pub_file_hdr"
    )]
    RetiredPublic {},

    // -- Typing indicators --

    /// Ephemeral typing indicator. Not stored, not signed. Fire-and-forget.
    #[serde(rename = "typing")]
    TypingIndicator {
        /// Empty string for DMs.
        server_id: String,
        /// Empty string for DMs.
        channel_id: String,
    },

    /// Ephemeral status update. Not stored, not signed. Fire-and-forget.
    /// Used for invisible mode — tells peers to treat this user as offline.
    #[serde(rename = "status_update")]
    StatusUpdate {
        /// "online" or "invisible"
        status: String,
    },

    /// Per-device auto-download preference advert (issue #41 pre-negotiation),
    /// sent to DM-room peers on join and on settings change so the SENDER can skip
    /// pushing file bytes a gated receiver would only discard. `mb` is the
    /// advertiser's threshold for the TARGET device's identity (0 = off there); to
    /// own siblings it is the global threshold. Best-effort: the receive-side gate
    /// remains the enforcement, and an unknown pref pushes as before.
    #[serde(rename = "auto_dl_pref")]
    AutoDownloadPref {
        #[serde(default)]
        mb: u32,
    },

    // -- File sharing --

    /// Request file chunks from a peer.
    #[serde(rename = "file_req")]
    FileRequest {
        file_id: String,
        /// Which chunks we need (empty = all).
        #[serde(default)]
        chunks: Vec<u32>,
        /// Byte offset to resume from (0 = start from beginning).
        #[serde(default)]
        offset: u64,
    },

    /// Negative answer to `FileRequest`: we know this file_id, you are entitled to
    /// its bytes, and we do not hold them, so the asker rotates to another holder
    /// instead of waiting out a timer and the card can say WHY.
    ///
    /// Sent ONLY behind the same entitlement gate the positive answer passes, and
    /// only when a row exists. A blocked requester, an unknown file_id and a
    /// non-entitled requester all keep getting silence: answering "unknown" would
    /// let anyone tell "this device holds a row for X" from "it does not", which
    /// is a membership leak.
    #[serde(rename = "file_unavail")]
    FileUnavailable {
        file_id: String,
        /// "gone" (evicted by the storage cap, downloads cleared, never landed) or
        /// "expired" (the sender's retention sweep marked it). Old clients ignore
        /// unknown variants, so this whole message is invisible to them.
        #[serde(default)]
        reason: String,
    },

    // -- WebRTC signaling --

    /// SDP offer for WebRTC data channel connection.
    #[serde(rename = "rtc_offer")]
    RtcOffer {
        sdp: String,
        conn_id: String,
    },

    /// SDP answer for WebRTC data channel connection.
    #[serde(rename = "rtc_answer")]
    RtcAnswer {
        sdp: String,
        conn_id: String,
    },

    /// ICE candidate for WebRTC connection establishment.
    #[serde(rename = "rtc_ice")]
    RtcIceCandidate {
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
        conn_id: String,
    },

    // -- Voice call signaling --

    /// Invite a peer to a voice/video call.
    #[serde(rename = "call_invite")]
    CallInvite { call_id: String, #[serde(default)] video: bool, #[serde(default)] sframe_key: String },

    /// Accept a voice call invitation.
    #[serde(rename = "call_accept")]
    CallAccept { call_id: String, #[serde(default)] sframe_key: String },

    /// Reject a voice call invitation.
    #[serde(rename = "call_reject")]
    CallReject { call_id: String },

    /// End an active voice call.
    #[serde(rename = "call_end")]
    CallEnd { call_id: String },

    /// Signal that we're already in a call.
    #[serde(rename = "call_busy")]
    CallBusy { call_id: String },

    /// Rebuild the call's media session from scratch, keeping the call alive.
    ///
    /// Sent when a link has been recovered but its transport was torn down
    /// underneath SFrame. Repairing cryptors in place on a rebuilt transport never
    /// once produced working audio in the field; a FRESH peer connection is exactly
    /// what a call start does. The receiver tears its peer connection down and
    /// treats the offer that follows as an initial one, so the call id, the SFrame
    /// key and the UI state survive and the user sees "Reconnecting", not a new ring.
    #[serde(rename = "call_media_restart")]
    CallMediaRestart { call_id: String },

    /// From the caller to a callee device that rang but did not take the call:
    /// another device of the same person answered first, so stop ringing, or
    /// (a late accept) drop the call. Built only by the node, never by Dart.
    #[serde(rename = "call_answered_elsewhere")]
    CallAnsweredElsewhere {
        #[serde(default)]
        call_id: String,
    },

    /// SDP offer for voice call WebRTC connection.
    #[serde(rename = "call_sdp_offer")]
    CallSdpOffer { call_id: String, sdp: String },

    /// SDP answer for voice call WebRTC connection.
    #[serde(rename = "call_sdp_answer")]
    CallSdpAnswer { call_id: String, sdp: String },

    /// ICE candidate for voice call WebRTC connection.
    #[serde(rename = "call_ice")]
    CallIceCandidate {
        call_id: String,
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
    },

    /// Video state change during a call (camera on/off).
    #[serde(rename = "call_video_state")]
    CallVideoState { call_id: String, enabled: bool },

    /// Mute/deafen state change during a 1:1 call (badge sync).
    #[serde(rename = "call_audio_state")]
    CallAudioState {
        #[serde(default)]
        call_id: String,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        deafened: bool,
    },

    /// Screen share state change during a call (on/off).
    #[serde(rename = "call_screen_state")]
    CallScreenState {
        #[serde(default)]
        call_id: String,
        #[serde(default)]
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<String>,
    },

    /// SDP offer for screen share WebRTC connection (separate PC).
    #[serde(rename = "call_screen_offer")]
    CallScreenOffer { call_id: String, sdp: String },

    /// SDP answer for screen share WebRTC connection (separate PC).
    #[serde(rename = "call_screen_answer")]
    CallScreenAnswer { call_id: String, sdp: String },

    /// ICE candidate for screen share WebRTC connection (separate PC).
    #[serde(rename = "call_screen_ice")]
    CallScreenIce {
        call_id: String,
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
        role: String,
    },

    /// Viewer to sharer: request or cancel receiving the call screen share (opt-in
    /// watching, issue #38 follow-up). The sharer only sends a screen offer after
    /// want=true.
    ///
    /// `viewer_width`/`viewer_height` are the viewer's largest display in physical
    /// pixels, so the sharer clamps THIS viewer's encoder to what they can show;
    /// 0x0 = unknown (old client) = no clamp. There is deliberately no per-viewer
    /// quality opt-out: the clamp already tracks the viewer's monitor, and a shared
    /// forwarder branch has no per-viewer encoder for one to apply to.
    #[serde(rename = "call_screen_watch")]
    CallScreenWatch {
        #[serde(default)]
        call_id: String,
        #[serde(default)]
        want: bool,
        #[serde(default)]
        viewer_width: u32,
        #[serde(default)]
        viewer_height: u32,
        /// See `VoiceChannelScreenWatch::audio_track`.
        #[serde(default)]
        audio_track: bool,
    },

    /// Call recording indicator (issue #53): the peer started/stopped a local
    /// recording. `recording` is authoritative — the Dart-facing signal-type
    /// string ("recording_start"/"recording_stop") is reconstructed from it.
    #[serde(rename = "call_recording_state")]
    CallRecordingState {
        #[serde(default)]
        call_id: String,
        #[serde(default)]
        recording: bool,
    },

    // -- Gossip relay tree --

    /// Gossip peer exchange: share neighbor list for topology discovery.
    #[serde(rename = "peer_exchange")]
    PeerExchange {
        server_id: String,
        peers: Vec<String>,
    },

    /// Request a peer's profile (they respond with ProfileUpdate).
    #[serde(rename = "profile_request")]
    ProfileRequest,

    /// Request custom emote bytes by content hash (answered with EmoteAssets
    /// for whatever subset the receiver has cached).
    #[serde(rename = "emote_request")]
    EmoteRequest {
        #[serde(default)]
        hashes: Vec<String>,
    },

    /// Content-addressed emote bytes: JSON map hash → base64 (same codec as
    /// showcase asset bundles — the receiver drops any entry whose bytes
    /// don't match their hash, so a hostile peer can't poison the cache).
    #[serde(rename = "emote_assets")]
    EmoteAssets {
        #[serde(default)]
        bundle_json: String,
        /// Hashes from the request we do NOT hold, so the asker rotates to another
        /// holder instead of waiting out its retry timer. The bundle may be empty when
        /// every asked hash lands here; older clients simply stay silent on a miss.
        #[serde(default)]
        missing: Vec<String>,
    },

    /// Ask for the sender's stream overlay look (#97). `held` names the images of it
    /// the asker already holds, so the answer leaves them out.
    #[serde(rename = "overlay_look_ask")]
    OverlayLookAsk {
        #[serde(default)]
        held: Vec<String>,
    },

    /// The answer to an [`HavenMessage::OverlayLookAsk`]: `status` is `off`, `show` or
    /// `share`; only `share` carries the look and the images the asker lacks (as many
    /// as fit one answer; the asker asks again for the rest).
    #[serde(rename = "overlay_look_answer")]
    OverlayLookAnswer {
        #[serde(default)]
        status: String,
        #[serde(default)]
        look_json: String,
        #[serde(default)]
        bundle_json: String,
    },

    /// Ask an online peer to relay a third (offline) peer's profile.
    #[serde(rename = "profile_request_for")]
    ProfileRequestFor {
        #[serde(default)]
        target_peer_id: String,
    },

    /// Relayed profile for an offline peer (avatar included, no banner).
    #[serde(rename = "profile_relay")]
    ProfileRelay {
        #[serde(default)]
        source_peer_id: String,
        #[serde(default)]
        display_name: String,
        #[serde(default)]
        status: String,
        #[serde(default)]
        about_me: String,
        #[serde(default)]
        updated_at: i64,
        #[serde(default)]
        avatar_b64: String,
        #[serde(default)]
        twitch_username: String,
        /// The avatar hash the OWNER signed, carried explicitly rather than derived
        /// from `avatar_b64` because a relayer's cached blob can lag the owner's
        /// current one. Receivers verify the signature over THIS, then separately
        /// check the bytes against it and drop just the avatar on a mismatch.
        #[serde(default)]
        avatar_hash: String,
        /// The rest of what the owner signed, so the relayed copy verifies whole. Blobs
        /// ride by hash; a receiver pulls them from the owner.
        #[serde(default)]
        banner_hash: String,
        #[serde(default)]
        showcase_board: String,
        #[serde(default)]
        showcase_assets_hash: String,
        #[serde(default)]
        avatar_frame: String,
        #[serde(default)]
        avatar_anim: String,
        #[serde(default)]
        banner_anim: String,
        /// The SUBJECT's own signature, forwarded verbatim by the relayer.
        ///
        /// This frame is the reason profiles are signed at all: `source_peer_id`
        /// is chosen by whoever sends the frame, and it is PLAINTEXT, so without
        /// this the relay or any co-present peer could rewrite any identity's
        /// name and avatar in our DB. REQUIRED — an unsigned relay is dropped.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_pk: Option<String>,
        /// The owner's name colour (#140) exactly as signed for this profile (a later
        /// version up to `name_color::RELAY_MAX` bytes too) and its master signature,
        /// forwarded verbatim; only one that verifies for this profile is sent, and
        /// receivers run `name_color::gated` on it. Absent from relayers that predate it
        /// (receivers preserve).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color_sig: Option<String>,
        /// The owner's profile background (#187) exactly as signed for this profile,
        /// forwarded verbatim; receivers run `profile_background::gated` on it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<Box<BackgroundField>>,
    },

    /// Our name and avatar for someone we are not close to (A28): a pending friend
    /// request either way, or the members of a server we asked to join. The avatar
    /// bytes ride only when asked for; the device list teaches our device to master.
    #[serde(rename = "profile_card")]
    ProfileCard {
        card: SignedCard,
        #[serde(default)]
        avatar_b64: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        device_list: Option<crate::identity::roster::Roster>,
    },

    /// A roster where no session reaches: to one of our removed devices (it learns its
    /// removal), or from a device asking to join, to its own inbox and its contacts (so
    /// their seven days start). Every statement verifies on its own, so the relay
    /// reading it can forge nothing; which devices are one person is routing it already
    /// sees.
    #[serde(rename = "roster_notice")]
    RosterNotice {
        roster: crate::identity::roster::Roster,
    },

    /// Which servers a friend shares with our identity (DEVICE_PROOF_DESIGN 8.7): `ask` from
    /// a fresh install after a phrase recovery, answered in four frames of one size by a
    /// friend device that counts the asker (`shared_servers`). Olm only.
    #[serde(rename = "shared_servers")]
    SharedServers {
        #[serde(default)]
        ask: bool,
        #[serde(default)]
        servers: Vec<super::shared_servers::SharedServer>,
        #[serde(default)]
        part: u8,
        #[serde(default, skip_serializing_if = "String::is_empty")]
        pad: String,
    },

    /// The sender's view of `roster.master`'s roster, over Olm only (AR-29): sent when a
    /// DM's roster digest showed the two views differ, or the one we hold went unconfirmed
    /// too long. `reply` asks for the receiver's view back; `waiting` says a DM waits for
    /// it, so the answer goes at once. Every statement verifies alone.
    #[serde(rename = "roster_sync")]
    RosterSync {
        roster: crate::identity::roster::Roster,
        #[serde(default)]
        reply: bool,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        waiting: bool,
    },

    // -- Voice channel coordination (plaintext for MLS epoch resilience) --
    // Plaintext rather than an MLS `MessageEnvelope`, so they survive epoch
    // staleness after a reconnect. SDP and ICE carry IPs and stay MLS-encrypted
    // with Olm fallback; only these state broadcasts are plaintext.

    /// Broadcast: user joined a voice channel.
    #[serde(rename = "vc_join")]
    VoiceChannelJoin {
        server_id: String,
        channel_id: String,
    },

    /// Broadcast: user left a voice channel.
    #[serde(rename = "vc_leave")]
    VoiceChannelLeave {
        server_id: String,
        channel_id: String,
    },

    /// Targeted: asks the one device seated in `from` to go to `to` (#109). Its own node
    /// judges it (`voice_move::refusal`) and nothing answers it.
    #[serde(rename = "vc_move")]
    VoiceMove {
        #[serde(default)]
        server_id: String,
        #[serde(default)]
        from: String,
        #[serde(default)]
        to: String,
    },

    /// Broadcast: audio state (mute/deafen) in a voice channel.
    #[serde(rename = "vc_audio_state")]
    VoiceChannelAudioState {
        server_id: String,
        channel_id: String,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        deafened: bool,
    },

    /// Broadcast: screen share state (on/off) in a voice channel.
    #[serde(rename = "vc_screen_state")]
    VoiceChannelScreenState {
        server_id: String,
        channel_id: String,
        #[serde(default)]
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<String>,
    },

    /// Broadcast: camera state (on/off) in a voice channel.
    #[serde(rename = "vc_camera_state")]
    VoiceChannelCameraState {
        server_id: String,
        channel_id: String,
        #[serde(default)]
        enabled: bool,
    },

    /// Broadcast: recording state (on/off) in a voice channel (REC indicator,
    /// issue #53). Plaintext twin of `MessageEnvelope::VoiceChannelRecordingState`.
    #[serde(rename = "vc_recording_state")]
    VoiceChannelRecordingState {
        server_id: String,
        channel_id: String,
        #[serde(default)]
        recording: bool,
    },

    // -- Recovery pool (Evidence Recovery) --
    // No group exists for a dead server: on the wire each rides inside
    // `RecoverySealed`, under the pool's invite token.

    /// Sent when a peer joins a recovery pool room.
    #[serde(rename = "recovery_hello")]
    RecoveryHello {
        server_id: String,
        /// content_ids of vault manifests this peer has locally.
        #[serde(default)]
        manifest_ids: Vec<String>,
        /// JSON: { content_id: [shard_index, ...], ... }
        #[serde(default)]
        shard_inventory_json: String,
    },

    /// Reply from existing pool members to a new joiner.
    #[serde(rename = "recovery_welcome")]
    RecoveryWelcome {
        #[serde(default)]
        manifest_ids: Vec<String>,
        #[serde(default)]
        shard_inventory_json: String,
    },

    /// Coordinator assigns shard transfers: who sends which shard to whom.
    #[serde(rename = "recovery_transfer_plan")]
    RecoveryTransferPlan {
        #[serde(default)]
        plan_json: String,
    },

    /// Broadcast when a shard arrives in the pool.
    #[serde(rename = "recovery_shard_received")]
    RecoveryShardReceived {
        #[serde(default)]
        content_id: String,
        #[serde(default)]
        shard_index: u16,
    },


    /// Initiator stops the pool.
    #[serde(rename = "recovery_stop")]
    RecoveryStop,

    /// A pool message sealed under a key derived from the pool's invite token
    /// (`recovery_pool::seal_control`), bound to the pool's room and its sender.
    #[serde(rename = "recovery_sealed")]
    RecoverySealed {
        nonce: String,
        ct: String,
    },


    // -- Storage node offers (storage nodes phase 1, S3, `node_offer`) --

    /// An owner's device offers its storage node to one friend, or withdraws it (no
    /// node); also forwarded between our own devices. Olm only: the endpoint and the
    /// node key never reach the relay.
    #[serde(rename = "node_offer")]
    NodeOffer {
        #[serde(default)]
        stmt: Box<super::node_offer::NodeOfferStmt>,
    },

    /// A friend's device accepts or declines one exact node address; also forwarded
    /// between our own devices.
    #[serde(rename = "node_choice")]
    NodeChoice {
        #[serde(default)]
        stmt: Box<super::node_offer::NodeChoiceStmt>,
    },

    /// Our own node settings and the offers and choices we hold, for our own devices
    /// only; one page of at most `node_offer::MAX_BOOK_BYTES`.
    #[serde(rename = "node_book")]
    NodeBookSync {
        #[serde(default)]
        book: Box<super::node_offer::NodeBook>,
    },

    /// One side's verdict on a node link it shares with the receiver; RAM only.
    #[serde(rename = "node_health")]
    NodeHealth {
        #[serde(default)]
        note: Box<super::node_offer::NodeHealthNote>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DirectMessagePayload {
    pub text: String,
    #[serde(default)]
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_preview: Option<LinkPreviewRef>,
    /// Multi-device self fan-out: the OTHER party's MASTER id, set ONLY on the copy
    /// we echo to our OWN sibling device so it files the message under the correct
    /// conversation. Without it the sibling resolves the convo from the SENDER (us)
    /// and misfiles our outgoing DM as a conversation with ourselves. `None` on
    /// every normal send, which stays backward-compatible.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub convo: Option<String>,
    /// Microsecond send timestamp for stable cross-device ordering (Step 9C/C4).
    /// `None` from a pre-9C peer → receiver falls back to `ts * 1000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Album grouping id (hyphenated UUID), bound by the v3 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// Roster digests (AR-29), inside the Olm plaintext so no relay can strip or swap
    /// them. `None` from a 0.12.1 sender: unknown, never a mismatch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rd: Option<RosterDigests>,
    /// Storage-node blob commitment (`crypto_handler::blob_pin`), bound by the v4
    /// message signature. Never a blob id or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<BoxedPin>,
    /// Signed extension map, bound by the v4 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_ext: Option<BoxedExt>,
}

/// What a DM's sender holds of the two rosters in its conversation: `own` its own
/// identity's, `peer` the other party's. Whose roster each is follows from the
/// authenticated sender and the conversation, never from the wire.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct RosterDigests {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub own: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub peer: Option<String>,
    /// Recent removals from the sender's own roster (F2), so a reply after the sender
    /// went offline skips the removed device. Ignored whole over the bound.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rm: Vec<crate::identity::roster::Removal>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ChannelMessagePayload {
    pub sid: String,
    pub cid: String,
    pub text: String,
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub link_preview: Option<LinkPreviewRef>,
    /// Microsecond send timestamp for stable cross-device ordering (Step 9C/C4).
    /// `None` from a pre-9C peer → receiver falls back to `ts * 1000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Album grouping id (hyphenated UUID), bound by the v3 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The sending device's proof of the post (`post_proof`, DEVICE_PROOF_DESIGN 13).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<Box<crate::crdt::operations::DevProof>>,
    /// Storage-node blob commitment (`crypto_handler::blob_pin`), bound by the v4
    /// message signature. Never a blob id or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<BoxedPin>,
    /// Signed extension map, bound by the v4 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_ext: Option<BoxedExt>,
}

/// What a meeting host's frame proves about its sender: the meeting id hashes from
/// `master` and `nonce`, and `cert` (the host device's MLS leaf certificate) binds the
/// sealing device to `master`. See `conference::verified_host`.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub(crate) struct ConfHost {
    pub master: String,
    pub nonce: String,
    pub cert: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct FileHeaderPayload {
    pub fid: String,
    pub name: String,
    pub ext: String,
    pub mime: String,
    pub size: u64,
    pub chunks: u32,
    #[serde(default)]
    pub img: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sid: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cid: Option<String>,
    pub ts: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aes_key: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub aes_nonce: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vthumb: Option<VideoThumbRef>,
    /// Microsecond send stamp of the companion message (Lamport). The
    /// captionless-offline-image path creates the MESSAGE row from this header, and
    /// the v2 message signature binds `order_us`, so inserting with a local
    /// `ts*1000` default stores a row whose signature fails when re-served.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Album grouping id (hyphenated UUID), bound by the v3 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// Base64 of the AES-encrypted file bytes, INLINED into the header. Only set
    /// when delivering a small image to an OFFLINE peer, so the relay buffers them
    /// alongside the message and the FCM fetch node can write the file to disk with
    /// no live stream. None on the normal online path, and for non-image or large
    /// files.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub inline_bytes: Option<String>,
    /// Tiny blurred-placeholder thumbnail for images: base64 lossy WebP, max
    /// dimension ~32 px. Rendered blurred under the manual Download button when the
    /// auto-download gate keeps the real bytes off disk (issue #41). Receivers cap
    /// its size and only honor it for images.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
    /// True for recorded voice messages, which are exempt from the auto-download
    /// gate on every receive path. Pre-0.9.4 senders do not set it, so receivers
    /// ALSO match the recorder's filename pattern (`voice_{stamp}_{rand}.ogg`) as a
    /// legacy fallback (see `is_voice_message_name`).
    #[serde(default)]
    pub voice: bool,
    /// Master id of the message's author and the plaintext SHA-256: with `mid`, `size`,
    /// `name` and `ext` what a committed file id hashes from (`node::file_commit`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The author device's proof of the card's metadata (`post_proof`, channel files).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub meta_dev: Option<Box<crate::crdt::operations::DevProof>>,
    /// The companion message's v4 fields: a row built from this header (the
    /// captionless and offline paths) verifies and re-serves with them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<BoxedPin>,
    /// Signed extension map, bound by the v4 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_ext: Option<BoxedExt>,
    /// The storage-node blob ref (DM headers only, inside Olm): kept only once it binds to
    /// the author's v4 row (`blob_ref`); a malformed one reads as none.
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::blob_ref::lenient")]
    pub blob: Option<Box<super::blob_ref::BlobRef>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct ShardStorePayload {
    pub sid: String,
    pub cid: String,
    pub si: u16,
    pub sk: String,
    pub k: u16,
    pub m: u16,
    pub total_size: u64,
    pub tier: String,
    pub data: String,
    pub chunks: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub target: Option<String>,
}

/// Envelope for the plaintext body inside an Encrypted message.
/// Legacy DMs are raw text (no JSON). New messages use this envelope.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(tag = "t")]
pub(crate) enum MessageEnvelope {
    #[serde(rename = "dm")]
    DirectMessage {
        #[serde(flatten)]
        inner: Box<DirectMessagePayload>,
    },
    #[serde(rename = "ch")]
    ChannelMessage {
        #[serde(flatten)]
        inner: Box<ChannelMessagePayload>,
    },
    #[serde(rename = "ch_sync")]
    ChannelSyncBatch {
        sid: String,
        cid: String,
        messages: Vec<SyncMessageItem>,
        /// Total messages available since requested timestamp (for progress indication).
        #[serde(default)]
        total: u32,
        /// If true, more messages are available — receiver should send a follow-up request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        has_more: Option<bool>,
        /// Target peer (only that peer processes; others decrypt but discard).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        /// The holder vouches only for rows at or after this timestamp (`i64::MAX`: for
        /// none it holds), as it lacks some of what the ask reached below it. One rule for
        /// every kind of partial holder; see `MessageStore::channel_held_from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_from: Option<i64>,
        /// Echo of a newest-first ask. Then `has_more` = rows below the page's bottom within
        /// the stretch, `held_from` rides only the page that reached it, and neither = the
        /// stretch's start.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
        /// Echo of the ask's nonce (`ChannelSyncRequest.ask`). A page without one comes from
        /// an app older than 0.15 and answers at most an ascending catch-up (0.14 interop).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// The ROW gap compare: `None` = not compared; see [`GapEcho`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_seen: Option<Box<GapEcho>>,
        /// The CHANGE compare: `None` = not compared; see [`ChangeEcho`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_seen: Option<Box<ChangeEcho>>,
    },
    /// DM sync batch — carries missed DMs from the sender.
    #[serde(rename = "dm_sync")]
    DmSyncBatch {
        messages: Vec<DmSyncItem>,
        /// If true, more DMs are available — receiver should send a follow-up request.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        has_more: Option<bool>,
        /// The CHANGE compare (HOL-SEC-247): the responder's entries for every differing
        /// day, `more` = change rows remain past it. `None` = not compared.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_seen: Option<Box<ChangeEcho>>,
        /// The GAP compare: entries for every differing gap day, `more` = gap rows remain.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_seen: Option<Box<ChangeEcho>>,
        /// Echo of the ask's nonce (`DmSyncRequest::ask`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// 0.15.1: this page answers a newest-first ask. With it, `has_more` = rows below
        /// the page inside the stretch, `held_from` = the responder has nothing below X.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
        /// The responder lacks part of the conversation and vouches only from this row's
        /// time (AR-39 for DMs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_from: Option<i64>,
        /// The first ascending page of a catch-up: rows its since names (A2).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u32>,
    },
    /// Multi-device sibling DM backfill batch: one conversation's missed DMs, BOTH
    /// directions (each item carries `mine`). `convo` is the OTHER party's master
    /// id, so the receiving sibling files these under that thread and not under the
    /// sender, which is its own other device. Only honored from `same_identity`.
    #[serde(rename = "dm_sib_sync")]
    DmSiblingSyncBatch {
        convo: String,
        messages: Vec<DmSyncItem>,
        /// If true, this convo has more messages — re-request it from `convo`'s high-water mark.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        has_more: Option<bool>,
        /// See `DmSyncBatch::changes_seen`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        changes_seen: Option<Box<ChangeEcho>>,
        /// See `DmSyncBatch::gap_seen`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gap_seen: Option<Box<ChangeEcho>>,
        /// See `DmSyncBatch::ask`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        ask: Option<u64>,
        /// See `DmSyncBatch::newest_first`.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        newest_first: bool,
        /// See `DmSyncBatch::held_from`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        held_from: Option<i64>,
        /// See `DmSyncBatch::total`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        total: Option<u32>,
    },
    /// Edit an existing message (channel or DM).
    #[serde(rename = "edit")]
    EditMessage {
        mid: String,
        text: String,
        /// Edit timestamp (millis since epoch).
        ts: i64,
        /// Ed25519 signature over the edit payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
        /// Server ID (present for channel edits, absent for DM edits).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sid: Option<String>,
        /// Channel ID (present for channel edits, absent for DM edits).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cid: Option<String>,
        /// The editing device's proof of a channel edit (`post_proof`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dev: Option<Box<crate::crdt::operations::DevProof>>,
    },
    /// Attach (or clear) a link preview on an existing message, WITHOUT touching
    /// its text and WITHOUT stamping it edited (issue #45).
    ///
    /// Re-signed over the SAME text / ts / reply_to / file_id / order_us with the
    /// new `lp_digest`, so the row keeps verifying, including through signed sync
    /// backfill, which carries the digest. `ts` is the ORIGINAL message timestamp,
    /// never "now": `edited_at` stays untouched, and no "(edited)" badge appears
    /// just because a preview arrived a second late.
    #[serde(rename = "lp_set")]
    LinkPreviewSet {
        mid: String,
        /// The card. `None` CLEARS it (used when an edit removes the URL).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        lp: Option<Box<LinkPreviewRef>>,
        /// The original message's timestamp — what the re-signature binds.
        ts: i64,
        /// Ed25519 signature over the re-signed message payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
        /// Server ID (present for channel messages, absent for DMs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sid: Option<String>,
        /// Channel ID (present for channel messages, absent for DMs).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cid: Option<String>,
        /// The device proof of a channel change (`post_proof::Change`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dev: Option<Box<CardProof>>,
    },
    /// Delete (hide) an existing message (channel or DM).
    #[serde(rename = "delete")]
    DeleteMessage {
        mid: String,
        /// Deletion timestamp (millis since epoch).
        ts: i64,
        /// Ed25519 signature over the deletion payload.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
        /// Server ID (present for channel deletions, absent for DM).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sid: Option<String>,
        /// Channel ID (present for channel deletions, absent for DM).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cid: Option<String>,
        /// The device proof of a channel change (`post_proof::Change`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dev: Option<Box<crate::crdt::operations::DevProof>>,
    },
    /// Add an emoji reaction to a message.
    #[serde(rename = "reaction")]
    AddReaction {
        mid: String,
        emoji: String,
        /// Timestamp (millis since epoch).
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
        /// Server ID (present for channel reactions, absent for DM).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sid: Option<String>,
        /// Channel ID (present for channel reactions, absent for DM).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cid: Option<String>,
        /// The device proof of a channel change (`post_proof::Change`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dev: Option<Box<crate::crdt::operations::DevProof>>,
    },
    /// Remove an emoji reaction from a message.
    #[serde(rename = "unreaction")]
    RemoveReaction {
        mid: String,
        emoji: String,
        ts: i64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pk: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        sid: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cid: Option<String>,
        /// The device proof of a channel change (`post_proof::Change`).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        dev: Option<Box<crate::crdt::operations::DevProof>>,
    },

    // -- File sharing --

    #[serde(rename = "file_hdr")]
    FileHeader {
        #[serde(flatten)]
        inner: Box<FileHeaderPayload>,
    },

    // -- Vault shard store --

    #[serde(rename = "shard_store")]
    ShardStore {
        #[serde(flatten)]
        inner: Box<ShardStorePayload>,
    },

    /// Vault shard store acknowledgment.
    #[serde(rename = "shard_ack")]
    ShardStoreAck {
        sid: String,
        cid: String,
        si: u16,
        ok: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        err: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Vault shard deletion request (admin-only, MANAGE_SERVER permission).
    #[serde(rename = "shard_delete")]
    ShardDelete {
        sid: String,
        cid: String,
    },

    // -- Vault shard retrieve --

    /// Request a specific shard from a peer.
    #[serde(rename = "shard_req")]
    ShardRequest {
        sid: String,
        cid: String,
        si: u16,
        sk: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Response with shard data (or not-found).
    #[serde(rename = "shard_resp")]
    ShardResponse {
        sid: String,
        cid: String,
        si: u16,
        data: String,
        chunks: u32,
        found: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },


    /// Vault manifest broadcast — carries file manifest (contains AES key).
    #[serde(rename = "vault_manifest")]
    VaultManifestBroadcast {
        sid: String,
        cid: String,
        chid: String,
        manifest: String, // manifest JSON
    },

    /// Vault shard migration — proactive move during rebalancing.
    #[serde(rename = "shard_migrate")]
    ShardMigrate {
        sid: String,
        cid: String,
        si: u16,
        sk: String,
        data: String, // base64 shard data
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    // -- Phase 6: MLS-only server messages (replaces plaintext HavenMessage variants) --

    /// A CRDT op over the server's MLS group; its Olm twin is a carried
    /// `HavenMessage::CrdtOpBroadcast`.
    #[serde(rename = "crdt_op")]
    CrdtOp {
        sid: String,
        op_json: String,
    },

    /// A channel's new-post hint over the server group, or over the channel's own
    /// subgroup when it is restricted; its Olm twin is a carried
    /// `HavenMessage::ChannelNotificationHint`.
    #[serde(rename = "ch_hint")]
    ChannelHint {
        sid: String,
        cid: String,
        mid: String,
        #[serde(default)]
        has_everyone: bool,
        #[serde(default)]
        mentioned_names: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reply_to_sender: Option<String>,
    },

    /// Typing indicator (replaces HavenMessage::TypingIndicator for server MLS path).
    #[serde(rename = "srv_typing")]
    Typing {
        sid: String,
        cid: String,
    },

    /// Profile update broadcast via MLS (replaces HavenMessage::ProfileUpdate for servers).
    #[serde(rename = "srv_profile")]
    ProfileUpdate {
        display_name: String,
        status: String,
        about_me: String,
        updated_at: i64,
        #[serde(default)]
        avatar_b64: String,
        #[serde(default)]
        banner_b64: String,
        #[serde(default)]
        is_invisible: bool,
        #[serde(default)]
        twitch_username: String,
        /// Multi-device: the sender's master-signed device list (Phase 6).
        #[serde(default)]
        device_list: Option<crate::identity::roster::Roster>,
        /// Blob staleness hashes — see HavenMessage::ProfileUpdate.
        #[serde(default)]
        avatar_hash: String,
        #[serde(default)]
        banner_hash: String,
        /// Showcase board JSON — None from old clients preserves the stored
        /// board; see HavenMessage::ProfileUpdate.
        #[serde(default)]
        showcase_board: Option<String>,
        /// Showcase asset bundle — see HavenMessage::ProfileUpdate.
        #[serde(default)]
        showcase_assets_b64: String,
        #[serde(default)]
        showcase_assets_hash: String,
        /// Avatar frame ID — see HavenMessage::ProfileUpdate.
        #[serde(default)]
        avatar_frame: Option<String>,
        /// Animated avatar/banner asset-rail hashes — see
        /// HavenMessage::ProfileUpdate.
        #[serde(default)]
        avatar_anim: Option<String>,
        #[serde(default)]
        banner_anim: Option<String>,
        /// Support credentials; see `HavenMessage::ProfileUpdate`.
        #[serde(default)]
        support_creds: Option<String>,
        /// The MASTER's signature over the credentials, REQUIRED on ingest; see
        /// `HavenMessage::ProfileUpdate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        support_creds_sig: Option<String>,
        /// The name colour and its REQUIRED master signature; see
        /// `HavenMessage::ProfileUpdate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        name_color_sig: Option<String>,
        /// The profile background; see `HavenMessage::ProfileUpdate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        background: Option<Box<BackgroundField>>,
        /// Owner's profile signature — see HavenMessage::ProfileUpdate.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_sig: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        profile_pk: Option<String>,
        /// The sender's signed card; see `HavenMessage::ProfileUpdate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        card: Option<Box<SignedCard>>,
        /// The stream overlay field; see `HavenMessage::ProfileUpdate`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        stream_overlay: Option<Box<OverlayField>>,
    },

    /// Lightweight encrypted ping sent after creating an inbound session.
    /// Causes the remote peer's outbound session to ratchet (upgrade from
    /// PreKey type 0 to Normal type 1) when they decrypt this message.
    /// A master-signed destruction order to our OWN siblings, verified exactly like
    /// one from the relay's kill list; the two are idempotent against each other
    /// through the `destroy_applied_at_ms` stamp.
    #[serde(rename = "destroy_identity")]
    DestroyIdentityOrder {
        #[serde(default)]
        destroy: Box<DestroyIdentity>,
    },

    #[serde(rename = "session_ack")]
    SessionAck,

    // -- 1:1 call signaling --

    /// One 1:1 call signal, carried INSIDE the Olm ciphertext.
    ///
    /// SECURITY: the `HavenMessage::Call*` variants used to ride the wire as bare
    /// plaintext frames, so the relay read every call's AES-128-GCM SFrame media
    /// key, every SDP and every ICE candidate, and could forge a CallAccept
    /// carrying a key of its own. The signal now travels as this envelope,
    /// decrypted only by the recipient device, and the plaintext receive arms
    /// REJECT instead of handling, so a relay-injected Call* frame is inert.
    ///
    /// Boxed because `HavenMessage` is a large enum and this envelope is reachable
    /// from the swarm event loop, whose tokio worker stack it has already blown.
    ///
    /// Only ever built for the `Call*` variants; the receiver whitelists them again
    /// on the way out (`voice_handler::handle_call_signal_message`).
    #[serde(rename = "call_sig")]
    CallSignal {
        signal: Box<HavenMessage>,
    },

    /// A message the relay must never read (claim C-24), carried inside the Olm
    /// ciphertext to one device. Only a [`Lane::Carried`] message may ride here; the
    /// receiver dispatches it as if it had arrived on its own, from the device whose
    /// ratchet decrypted it. Boxed for the same stack reason as [`Self::CallSignal`].
    #[serde(rename = "carried")]
    Carried {
        msg: Box<HavenMessage>,
        /// When the sender wrote it, Unix ms. A queue may hold it until a session
        /// exists, so the receiver judges it by this time, never a later one.
        at_ms: i64,
    },

    // -- Voice channel signaling --

    /// Broadcast: user joined a voice channel.
    #[serde(rename = "vc_join")]
    VoiceChannelJoin {
        sid: String,
        cid: String,
    },

    /// Broadcast: user left a voice channel.
    #[serde(rename = "vc_leave")]
    VoiceChannelLeave {
        sid: String,
        cid: String,
    },

    /// Targeted: SDP offer for voice channel WebRTC connection.
    #[serde(rename = "vc_sdp_offer")]
    VoiceChannelSdpOffer {
        sid: String,
        cid: String,
        sdp: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: SDP answer for voice channel WebRTC connection.
    #[serde(rename = "vc_sdp_answer")]
    VoiceChannelSdpAnswer {
        sid: String,
        cid: String,
        sdp: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: audio state (mute/deafen) for voice channel.
    #[serde(rename = "vc_audio_state")]
    VoiceChannelAudioState {
        sid: String,
        cid: String,
        #[serde(default)]
        muted: bool,
        #[serde(default)]
        deafened: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: ICE candidate for voice channel WebRTC connection.
    #[serde(rename = "vc_ice")]
    VoiceChannelIce {
        sid: String,
        cid: String,
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    // -- Voice channel screen sharing --

    /// Targeted: SDP offer for a voice channel screen share (separate PC per
    /// direction). `origin` is the stream's ORIGINATOR; absent means the sender is
    /// the originator (old clients and direct legs).
    #[serde(rename = "vc_screen_offer")]
    VoiceChannelScreenOffer {
        sid: String,
        cid: String,
        sdp: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Box<StreamOrigin>>,
    },

    /// Targeted: SDP answer for voice channel screen share. `origin` echoes
    /// the offer's origin back (viewer → sharer), see `StreamOrigin`.
    #[serde(rename = "vc_screen_answer")]
    VoiceChannelScreenAnswer {
        sid: String,
        cid: String,
        sdp: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Box<StreamOrigin>>,
    },

    /// Targeted: ICE candidate for voice channel screen share. `origin` per
    /// `StreamOrigin` (sender's own share on role "outgoing", echo on
    /// "incoming").
    #[serde(rename = "vc_screen_ice")]
    VoiceChannelScreenIce {
        sid: String,
        cid: String,
        candidate: String,
        sdp_mid: String,
        sdp_mline_index: u32,
        #[serde(default)]
        role: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        origin: Option<Box<StreamOrigin>>,
    },

    /// Broadcast: screen share state (on/off) in a voice channel.
    #[serde(rename = "vc_screen_state")]
    VoiceChannelScreenState {
        sid: String,
        cid: String,
        #[serde(default)]
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        quality: Option<String>,
    },

    /// Targeted: viewer to sharer, request or cancel receiving their screen share
    /// (opt-in watching, issue #38). The sharer only sends a screen offer to peers
    /// that asked with want=true.
    ///
    /// `viewer_width`/`viewer_height` are the viewer's largest display in physical
    /// pixels, so the sharer clamps THIS viewer's encoder to what they can show;
    /// 0x0 = unknown (old client) = no clamp. There is deliberately no per-viewer
    /// quality opt-out: the clamp already tracks the viewer's monitor, and a shared
    /// forwarder branch has no per-viewer encoder for one to apply to.
    #[serde(rename = "vc_screen_watch")]
    VoiceChannelScreenWatch {
        sid: String,
        cid: String,
        #[serde(default)]
        want: bool,
        #[serde(default)]
        viewer_width: u32,
        #[serde(default)]
        viewer_height: u32,
        /// Viewer's self-reported route class to the sharer: "" = old/unknown client,
        /// "direct", "relay", or "direct_failed" (a re-watch after a forwarder
        /// failure). ADVISORY, and a wrong hint is corrected by the fallback ladder.
        /// Non-empty also marks a step-3-capable client: old viewers must never
        /// receive `vc_screen_assign`.
        #[serde(default)]
        route: String,
        /// This watcher offers to serve as a forwarder for THIS share (desktop with
        /// peer forwarding on). The sharer may pick it for relay-routed viewers and
        /// even self-assign it, which switches its display to its own embedded
        /// engine's egress leg. Absent (old client) = false = never a candidate.
        #[serde(default)]
        fwd_capable: bool,
        /// This viewer runs "Always relay calls": its media may only touch OPERATOR
        /// infrastructure (TURN or the infra forwarder), never another member's
        /// machine, so the sharer must skip the peer-forwarder rungs for it. Advisory
        /// like `route`; the viewer also hard-refuses peer-forwarder assignments
        /// locally. Absent (old client) = false.
        #[serde(default)]
        relay_private: bool,
        /// This watcher's embedded forwarder engine can ingest a 2-layer rid simulcast
        /// and select layers per viewer. Offered ONLY to forwarders that advertised
        /// it: an old engine would blindly fan BOTH layers' interleaved packets down
        /// one egress stream. Absent (old client) = false = single-layer ingest.
        #[serde(default)]
        fwd_simulcast: bool,
        /// The ONE peer forwarder of an assignment this viewer refuses (HOL-SEC-237),
        /// sent with `route` "direct_failed" so an older sharer still walks its
        /// ladder. It names no reason and no other member: the viewer's list of
        /// members it keeps relayed never leaves its device. Empty = no refusal.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        refused: String,
        /// This viewer can play the share's sound as a sealed media track. A hint, never
        /// authority: absent (older client, or a platform without it) = the sound comes
        /// over the data channel, and the viewer still judges any track it is offered.
        #[serde(default)]
        audio_track: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: sharer to viewer, assignment to a media forwarder. The viewer
    /// joins `fwd:{forwarder}` and attaches to the stream named by `origin`
    /// instead of a direct per-viewer PC; `forwarder` empty = revert to direct.
    /// Origin is spoof-guarded like the screen offer and must name the sender.
    #[serde(rename = "vc_screen_assign")]
    VoiceChannelScreenAssign {
        sid: String,
        cid: String,
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        forwarder: String,
        /// Read, never sent: a sharer up to 0.15.2 asks a branch head to feed its copy
        /// into this other forwarder (empty = stop). Nobody feeds since 0.15.3
        /// (HOL-SEC-322); our app answers such an ask with a feed state "down".
        #[serde(default, skip_serializing_if = "String::is_empty")]
        feed_target: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: the answer to a `feed_target` from a sharer up to 0.15.2, always
    /// `up: false`: that sharer then goes on supplying the forwarder itself. An older
    /// viewer's own report is dropped on receipt.
    #[serde(rename = "vc_screen_feed_state")]
    VoiceChannelScreenFeedState {
        sid: String,
        cid: String,
        #[serde(default)]
        origin: Box<StreamOrigin>,
        /// The forwarder we were asked to feed.
        #[serde(default)]
        forwarder: String,
        #[serde(default)]
        up: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    // -- Voice channel camera --

    /// Targeted: renegotiation SDP offer (adding/removing video track).
    #[serde(rename = "vc_reneg_offer")]
    VoiceChannelRenegOffer {
        sid: String,
        cid: String,
        sdp: String,
        /// This renegotiation exists ONLY to apply an ICE restart, so the m-lines are
        /// unchanged and the receiver must NOT run its camera-track safety net for it.
        /// That net materialises a renderer for any video receiver it finds (because
        /// `onTrack` can stay silent when a transceiver is REUSED for a camera turning
        /// on), and on an ICE-restart re-offer the inactive video transceiver is still
        /// there, so the net invents a camera tile for a peer whose camera is off.
        /// Absent (old client) = false.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        ice_restart: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: renegotiation SDP answer.
    #[serde(rename = "vc_reneg_answer")]
    VoiceChannelRenegAnswer {
        sid: String,
        cid: String,
        sdp: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted: "our leg is broken, please re-offer it".
    ///
    /// The mesh gives the offer to the lexicographically LOWER peer id, so a leg
    /// that only the OTHER side can see as broken had no way to be rebuilt: the
    /// higher id would close its side and then wait forever for an offer nobody
    /// was going to send. This is the request that lets it ask. Payload-free: the
    /// sid/cid already ride the envelope, and the sender is the leg.
    #[serde(rename = "vc_leg_restart")]
    VoiceChannelLegRestart {
        sid: String,
        cid: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Targeted, gossip mode: the members the sender hears from no leg of its own,
    /// for the receiving leg to forward if it hears them straight.
    #[serde(rename = "vc_fwd_want")]
    VoiceChannelFwdWant {
        sid: String,
        cid: String,
        #[serde(default)]
        origins: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Broadcast: camera state (on/off) in a voice channel.
    #[serde(rename = "vc_camera_state")]
    VoiceChannelCameraState {
        sid: String,
        cid: String,
        #[serde(default)]
        enabled: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    /// Broadcast: recording state (on/off) in a voice channel (REC indicator,
    /// issue #53).
    #[serde(rename = "vc_recording_state")]
    VoiceChannelRecordingState {
        sid: String,
        cid: String,
        #[serde(default)]
        recording: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<String>,
    },

    // -- Media forwarder control plane (media forwarding step 3) --
    //
    // Client to forwarder ONLY, Olm-direct inside the dedicated
    // `fwd:{forwarder_peer_id}` relay room: never room-broadcast, never MLS, never
    // the vc_* lane, because the forwarder cannot satisfy is_vc_participant and
    // must never hold group keys. Registration requires `origin.peer` to be the
    // Olm-authenticated sender, and a viewer must be on the stream's allowlist to
    // attach. Both legs exchange COMPLETE SDPs (the forwarder has a fixed public
    // host candidate, so a NAT'd client reaches it without trickle). Tag `fwd_ice`
    // is RESERVED for a future trickle path; do not reuse it.

    /// Sharer → forwarder: register a stream and its viewer allowlist.
    /// Idempotent — re-registering replaces the allowlist.
    #[serde(rename = "fwd_stream_register")]
    FwdStreamRegister {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        allowed_viewers: Vec<String>,
        /// Simulcast: viewers that should be served the LOW layer (rid "q") when the
        /// ingest carries one; everyone else rides the full layer (rid "f").
        /// Absent/empty = full for all. The choice is applied when a viewer's egress
        /// leg is created, so a re-register updates FUTURE attaches and never rewires
        /// a live leg.
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        low_viewers: Vec<String>,
        /// Feeder election: the ONE peer the owner delegates to supply this stream's
        /// ingest in its place, so the originator uploads one copy instead of two.
        /// Empty or absent = nobody, exactly the pre-feeder owner-only rule. Read for
        /// sharers up to 0.15.2; ours names nobody since 0.15.3 (HOL-SEC-322).
        ///
        /// SECURITY: only the owner can name a feeder (this register is
        /// Olm-authenticated and `admit_register` pins origin == sender), and the grant
        /// is SUPPLY ONLY: `admit_owner_op` still gates auth and unregister. See
        /// `forwarder::dispatch::admit_ingest_offer`.
        #[serde(default, skip_serializing_if = "String::is_empty")]
        feeder: String,
    },

    /// Sharer → forwarder: incremental allowlist update for a registered
    /// stream (viewers joining/leaving the watch set).
    #[serde(rename = "fwd_stream_auth")]
    FwdStreamAuth {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        add: Vec<String>,
        #[serde(default)]
        remove: Vec<String>,
    },

    /// Sharer → forwarder: tear down a stream (also implicit when the sharer
    /// leaves the fwd room or the ingest leg dies).
    #[serde(rename = "fwd_stream_unregister")]
    FwdStreamUnregister {
        #[serde(default)]
        origin: Box<StreamOrigin>,
    },

    /// Sharer → forwarder: complete SDP offer for the single ingest leg.
    #[serde(rename = "fwd_ingest_offer")]
    FwdIngestOffer {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        sdp: String,
    },

    /// Forwarder → sharer: complete SDP answer for the ingest leg.
    #[serde(rename = "fwd_ingest_answer")]
    FwdIngestAnswer {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        sdp: String,
    },

    /// Viewer → forwarder: request an egress leg for a stream we were
    /// assigned to (`vc_screen_assign`) and allowlisted for.
    #[serde(rename = "fwd_attach")]
    FwdAttach {
        #[serde(default)]
        origin: Box<StreamOrigin>,
    },

    /// Viewer → forwarder: tear down our egress leg.
    #[serde(rename = "fwd_detach")]
    FwdDetach {
        #[serde(default)]
        origin: Box<StreamOrigin>,
    },

    /// Forwarder → viewer: complete SDP offer for the egress leg (the
    /// forwarder offers, mirroring the viewer's existing answerer shape).
    #[serde(rename = "fwd_egress_offer")]
    FwdEgressOffer {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        sdp: String,
    },

    /// Viewer → forwarder: complete SDP answer for the egress leg.
    #[serde(rename = "fwd_egress_answer")]
    FwdEgressAnswer {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        sdp: String,
    },

    /// Forwarder to client: explicit refusal or failure. `code` is one of
    /// `full | over_budget | not_authorized | unknown_stream | shutting_down`
    /// (`forwarder::budget::FwdErrorCode`). Receivers fall back to direct+TURN:
    /// the forwarder is an availability helper, never authority.
    #[serde(rename = "fwd_error")]
    FwdError {
        #[serde(default)]
        origin: Box<StreamOrigin>,
        #[serde(default)]
        code: String,
        #[serde(default)]
        detail: String,
    },
}

impl HavenMessage {
    /// Whether a sealed frame of this kind is acted on only while fresh and only once
    /// (see `frame_auth`). The rest may legitimately arrive late, from an offline
    /// buffer, a mailbox or a ring, and each carries its own replay defence: an Olm or
    /// MLS ratchet, a signed op or message id, a request stamp, a content hash.
    /// Exhaustive on purpose: a new variant must pick one.
    pub(crate) fn live_only(&self) -> bool {
        match self {
            Self::Encrypted { .. }
            | Self::SyncResponse { .. }
            | Self::ServerStateSnapshot { .. }
            | Self::CrdtOpBroadcast { .. }
            | Self::ServerJoinRequest { parked: true, .. }
            | Self::ServerJoinRejected { .. }
            | Self::ServerJoinResolved { .. }
            | Self::ServerJoinWithdrawn { .. }
            | Self::JoinSealed { .. }
            | Self::DoorGrant { .. }
            | Self::MemberKickBroadcast { .. }
            | Self::MlsChannelMessage { .. }
            | Self::MlsWelcome { .. }
            | Self::MlsCommit { .. }
            | Self::MlsCommitCatchup { .. }
            | Self::FriendRequest { .. }
            | Self::FriendCard { .. }
            | Self::FriendAccept { .. }
            | Self::FriendReject { .. }
            | Self::FriendRemove { .. }
            | Self::IdentityDestroyed { .. }
            | Self::ProfileCard { .. }
            | Self::RosterNotice { .. }
            | Self::RosterSync { .. }
            // An absent sibling hears it from the relay's buffer hours later. Late, it only starts
            // a join members serve while our identity is a member; it carries no `JoinAsk`.
            | Self::SiblingServerAnnounce { .. }
            // Late from our inbox is its point; the stamp orders it and the Olm ratchet
            // refuses a replay.
            | Self::AgeGateSync { .. }
            // Signed and stamped statements, judged newest-wins by a counted signer:
            // late from a buffer or a sibling's book is what they are for.
            | Self::NodeOffer { .. }
            | Self::NodeChoice { .. }
            | Self::NodeBookSync { .. }
            // Meant to arrive late (the relay's buffer to an app that was down); the
            // signature, its binding to the hold and idempotence are its replay defence.
            | Self::SettledOut { .. } => false,
            Self::KeyRequest { .. }
            | Self::SettledAsk { .. }
            | Self::KeyBundle { .. }
            | Self::DoorAsk { .. }
            | Self::SharedServers { .. }
            | Self::ServerJoinRequest { parked: false, .. }
            | Self::MlsKeyPackage { .. }
            | Self::SyncRequest { .. }
            | Self::ChannelSyncRequest { .. }
            | Self::DmSyncRequest { .. }
            | Self::DmSiblingSyncRequest { .. }
            | Self::MlsKeyPackageRequest { .. }
            | Self::MlsEpochProbe { .. }
            | Self::MlsKeyPackageForward { .. }
            | Self::MlsKeyPackageAck { .. }
            | Self::MlsUpdateTurn { .. }
            | Self::MlsUpdateTurnCommit { .. }
            | Self::MlsUpdateTurnDeclined { .. }
            | Self::ConferenceJoinRequest { .. }
            | Self::ConferenceJoinDenied { .. }
            | Self::ConferenceLobbyInfo { .. }
            | Self::ConferenceChat { .. }
            | Self::ConferenceEnded { .. }
            | Self::ConferenceKicked { .. }
            | Self::ProfileUpdate { .. }
            | Self::FriendListSync { .. }
            | Self::FriendListRequest
            | Self::SiblingStateSyncRequest
            | Self::ReadMarkers { .. }
            | Self::SiblingCallState { .. }
            | Self::DeviceKind { .. }
            | Self::PersonalEmoteSync { .. }
            | Self::LinkPake { .. }
            | Self::LinkPakeReply { .. }
            | Self::LinkSealed { .. }
            | Self::LinkDeclined
            | Self::LinkSnapshotAck { .. }
            | Self::ChannelNotificationHint { .. }
            | Self::RetiredPublic {}
            | Self::TypingIndicator { .. }
            | Self::StatusUpdate { .. }
            | Self::AutoDownloadPref { .. }
            | Self::FileRequest { .. }
            | Self::FileUnavailable { .. }
            | Self::RtcOffer { .. }
            | Self::RtcAnswer { .. }
            | Self::RtcIceCandidate { .. }
            | Self::CallInvite { .. }
            | Self::CallAccept { .. }
            | Self::CallReject { .. }
            | Self::CallEnd { .. }
            | Self::CallBusy { .. }
            | Self::CallMediaRestart { .. }
            | Self::CallAnsweredElsewhere { .. }
            | Self::CallSdpOffer { .. }
            | Self::CallSdpAnswer { .. }
            | Self::CallIceCandidate { .. }
            | Self::CallVideoState { .. }
            | Self::CallAudioState { .. }
            | Self::CallScreenState { .. }
            | Self::CallScreenOffer { .. }
            | Self::CallScreenAnswer { .. }
            | Self::CallScreenIce { .. }
            | Self::CallScreenWatch { .. }
            | Self::CallRecordingState { .. }
            | Self::PeerExchange { .. }
            | Self::ProfileRequest
            | Self::EmoteRequest { .. }
            | Self::EmoteAssets { .. }
            | Self::OverlayLookAsk { .. }
            | Self::OverlayLookAnswer { .. }
            | Self::ProfileRequestFor { .. }
            | Self::ProfileRelay { .. }
            | Self::VoiceChannelJoin { .. }
            | Self::VoiceChannelLeave { .. }
            | Self::VoiceMove { .. }
            | Self::VoiceChannelAudioState { .. }
            | Self::VoiceChannelScreenState { .. }
            | Self::VoiceChannelCameraState { .. }
            | Self::VoiceChannelRecordingState { .. }
            | Self::RecoveryHello { .. }
            | Self::RecoveryWelcome { .. }
            | Self::RecoveryTransferPlan { .. }
            | Self::RecoveryShardReceived { .. }
            | Self::RecoveryStop
            | Self::RecoverySealed { .. }
            | Self::MeetingSealed { .. }
            | Self::NodeHealth { .. } => true,
        }
    }

    /// The wire `type` tag, for logs.
    pub(crate) fn wire_kind(&self) -> String {
        serde_json::to_value(self)
            .ok()
            .and_then(|v| v.get("type").and_then(|t| t.as_str()).map(str::to_string))
            .unwrap_or_else(|| "?".into())
    }

    /// Which lane may carry this message. A `Relay` message rides a sealed but
    /// plaintext frame the relay can read; what claim C-24 keeps from the relay
    /// travels inside one device's Olm session instead, and a plaintext copy is
    /// dropped before any handler sees it. Exhaustive on purpose: a new variant
    /// must pick one.
    pub(crate) fn lane(&self) -> Lane {
        match self {
            Self::RetiredPublic {} => Lane::Retired,
            Self::FriendListSync { .. }
            | Self::TypingIndicator { .. }
            | Self::StatusUpdate { .. }
            | Self::ChannelNotificationHint { .. }
            | Self::VoiceChannelJoin { .. }
            | Self::VoiceChannelLeave { .. }
            | Self::VoiceMove { .. }
            | Self::VoiceChannelAudioState { .. }
            | Self::VoiceChannelScreenState { .. }
            | Self::VoiceChannelCameraState { .. }
            | Self::VoiceChannelRecordingState { .. }
            | Self::CrdtOpBroadcast { .. }
            | Self::SyncRequest { .. }
            | Self::ChannelSyncRequest { .. }
            | Self::MemberKickBroadcast { .. }
            | Self::FriendListRequest
            | Self::SiblingStateSyncRequest
            | Self::ReadMarkers { .. }
            | Self::SiblingCallState { .. }
            | Self::DeviceKind { .. }
            | Self::PersonalEmoteSync { .. }
            | Self::SiblingServerAnnounce { .. }
            | Self::AgeGateSync { .. }
            | Self::DmSiblingSyncRequest { .. }
            | Self::DmSyncRequest { .. }
            | Self::AutoDownloadPref { .. }
            | Self::FileRequest { .. }
            | Self::FileUnavailable { .. }
            | Self::EmoteRequest { .. }
            | Self::EmoteAssets { .. }
            | Self::OverlayLookAsk { .. }
            | Self::OverlayLookAnswer { .. }
            | Self::ProfileUpdate { .. }
            | Self::ProfileRequest
            | Self::ProfileRequestFor { .. }
            | Self::ProfileRelay { .. }
            | Self::ProfileCard { .. }
            | Self::RosterSync { .. }
            | Self::SettledOut { .. }
            | Self::SettledAsk { .. }
            | Self::SharedServers { .. }
            | Self::IdentityDestroyed { .. }
            | Self::MlsKeyPackage { .. }
            | Self::MlsKeyPackageForward { .. }
            | Self::MlsKeyPackageAck { .. }
            | Self::SyncResponse { .. }
            | Self::NodeOffer { .. }
            | Self::NodeChoice { .. }
            | Self::NodeBookSync { .. }
            | Self::NodeHealth { .. } => Lane::Carried,
            Self::ServerJoinRequest { .. }
            | Self::ServerStateSnapshot { .. }
            | Self::ServerJoinRejected { .. }
            | Self::ServerJoinResolved { .. }
            | Self::ServerJoinWithdrawn { .. } => Lane::Join,
            Self::RecoveryHello { .. }
            | Self::RecoveryWelcome { .. }
            | Self::RecoveryTransferPlan { .. }
            | Self::RecoveryShardReceived { .. }
            | Self::RecoveryStop => Lane::Recovery,
            Self::ConferenceJoinRequest { .. }
            | Self::ConferenceJoinDenied { .. }
            | Self::ConferenceLobbyInfo { .. }
            | Self::ConferenceEnded { .. }
            | Self::ConferenceKicked { .. } => Lane::Meeting,
            // A meeting's Welcome carries the nonce that, with the meeting id, picks
            // its host out of every master the relay knows.
            Self::MlsWelcome { server_id, .. } if super::conference::is_conference_sid(server_id) => Lane::Meeting,
            Self::CallInvite { .. }
            | Self::CallAccept { .. }
            | Self::CallReject { .. }
            | Self::CallEnd { .. }
            | Self::CallBusy { .. }
            | Self::CallMediaRestart { .. }
            | Self::CallAnsweredElsewhere { .. }
            | Self::CallSdpOffer { .. }
            | Self::CallSdpAnswer { .. }
            | Self::CallIceCandidate { .. }
            | Self::CallVideoState { .. }
            | Self::CallAudioState { .. }
            | Self::CallScreenState { .. }
            | Self::CallScreenOffer { .. }
            | Self::CallScreenAnswer { .. }
            | Self::CallScreenIce { .. }
            | Self::CallScreenWatch { .. }
            | Self::CallRecordingState { .. } => Lane::CallSignal,
            Self::Encrypted { .. }
            | Self::JoinSealed { .. }
            | Self::DoorAsk { .. }
            | Self::DoorGrant { .. }
            | Self::MlsChannelMessage { .. }
            | Self::MlsWelcome { .. }
            | Self::MlsCommit { .. }
            | Self::MlsCommitCatchup { .. }
            | Self::FriendRequest { .. }
            | Self::FriendCard { .. }
            | Self::FriendAccept { .. }
            | Self::FriendReject { .. }
            | Self::FriendRemove { .. }
            | Self::KeyRequest { .. }
            | Self::KeyBundle { .. }
            | Self::MlsKeyPackageRequest { .. }
            | Self::MlsEpochProbe { .. }
            | Self::MlsUpdateTurn { .. }
            | Self::MlsUpdateTurnCommit { .. }
            | Self::MlsUpdateTurnDeclined { .. }
            | Self::ConferenceChat { .. }
            | Self::LinkPake { .. }
            | Self::LinkPakeReply { .. }
            | Self::LinkSealed { .. }
            | Self::LinkDeclined
            | Self::LinkSnapshotAck { .. }
            | Self::RtcOffer { .. }
            | Self::RtcAnswer { .. }
            | Self::RtcIceCandidate { .. }
            | Self::PeerExchange { .. }
            | Self::RosterNotice { .. }
            | Self::RecoverySealed { .. }
            | Self::MeetingSealed { .. } => Lane::Relay,
        }
    }

    /// The server or meeting this message is about (lowercase, a subgroup folded into
    /// its server), `None` for one about no server. What a relay that refuses a server
    /// keeps from leaving ([`super::relay_denial`]). Exhaustive on purpose: a new
    /// variant must say whether it belongs to a server.
    pub(crate) fn server_scope(&self) -> Option<String> {
        let server = |id: &str| {
            let id = id.split('#').next().unwrap_or(id);
            (!id.is_empty()).then(|| id.to_ascii_lowercase())
        };
        let meeting = |id: &str| (!id.is_empty()).then(|| super::conference::conf_server_id(&id.to_ascii_lowercase()));
        match self {
            Self::SyncRequest { server_id, .. }
            | Self::SyncResponse { server_id, .. }
            | Self::ServerStateSnapshot { server_id, .. }
            | Self::CrdtOpBroadcast { server_id, .. }
            | Self::ServerJoinRequest { server_id, .. }
            | Self::ServerJoinRejected { server_id, .. }
            | Self::ServerJoinResolved { server_id, .. }
            | Self::ServerJoinWithdrawn { server_id, .. }
            | Self::DoorAsk { server_id, .. }
            | Self::DoorGrant { server_id, .. }
            | Self::MemberKickBroadcast { server_id, .. }
            | Self::ChannelSyncRequest { server_id, .. }
            | Self::SiblingServerAnnounce { server_id, .. }
            | Self::MlsChannelMessage { server_id, .. }
            | Self::MlsKeyPackage { server_id, .. }
            | Self::MlsWelcome { server_id, .. }
            | Self::MlsCommit { server_id, .. }
            | Self::MlsKeyPackageRequest { server_id, .. }
            | Self::MlsEpochProbe { server_id, .. }
            | Self::MlsKeyPackageForward { server_id, .. }
            | Self::MlsKeyPackageAck { server_id, .. }
            | Self::MlsUpdateTurn { server_id, .. }
            | Self::MlsUpdateTurnCommit { server_id, .. }
            | Self::MlsUpdateTurnDeclined { server_id, .. }
            | Self::MlsCommitCatchup { server_id, .. }
            | Self::ChannelNotificationHint { server_id, .. }
            | Self::TypingIndicator { server_id, .. }
            | Self::PeerExchange { server_id, .. }
            | Self::VoiceChannelJoin { server_id, .. }
            | Self::VoiceChannelLeave { server_id, .. }
            | Self::VoiceMove { server_id, .. }
            | Self::VoiceChannelAudioState { server_id, .. }
            | Self::VoiceChannelScreenState { server_id, .. }
            | Self::VoiceChannelCameraState { server_id, .. }
            | Self::VoiceChannelRecordingState { server_id, .. }
            | Self::RecoveryHello { server_id, .. } => server(server_id),
            Self::SettledAsk { server: id, .. } => server(id),
            Self::SettledOut { notice } => server(&notice.server),
            Self::ConferenceJoinRequest { conf_id, .. }
            | Self::ConferenceJoinDenied { conf_id, .. }
            | Self::ConferenceLobbyInfo { conf_id, .. }
            | Self::ConferenceChat { conf_id, .. }
            | Self::ConferenceEnded { conf_id, .. }
            | Self::ConferenceKicked { conf_id, .. } => meeting(conf_id),
            Self::KeyRequest { .. }
            | Self::RetiredPublic {}
            | Self::KeyBundle { .. }
            | Self::Encrypted { .. }
            | Self::JoinSealed { .. }
            | Self::DmSyncRequest { .. }
            | Self::DmSiblingSyncRequest { .. }
            | Self::MeetingSealed { .. }
            | Self::ProfileUpdate { .. }
            | Self::FriendRequest { .. }
            | Self::FriendCard { .. }
            | Self::FriendAccept { .. }
            | Self::FriendReject { .. }
            | Self::FriendRemove { .. }
            | Self::IdentityDestroyed { .. }
            | Self::FriendListSync { .. }
            | Self::AgeGateSync { .. }
            | Self::FriendListRequest
            | Self::SiblingStateSyncRequest
            | Self::ReadMarkers { .. }
            | Self::SiblingCallState { .. }
            | Self::DeviceKind { .. }
            | Self::PersonalEmoteSync { .. }
            | Self::LinkPake { .. }
            | Self::LinkPakeReply { .. }
            | Self::LinkSealed { .. }
            | Self::LinkDeclined
            | Self::LinkSnapshotAck { .. }
            | Self::StatusUpdate { .. }
            | Self::AutoDownloadPref { .. }
            | Self::FileRequest { .. }
            | Self::FileUnavailable { .. }
            | Self::RtcOffer { .. }
            | Self::RtcAnswer { .. }
            | Self::RtcIceCandidate { .. }
            | Self::CallInvite { .. }
            | Self::CallAccept { .. }
            | Self::CallReject { .. }
            | Self::CallEnd { .. }
            | Self::CallBusy { .. }
            | Self::CallMediaRestart { .. }
            | Self::CallAnsweredElsewhere { .. }
            | Self::CallSdpOffer { .. }
            | Self::CallSdpAnswer { .. }
            | Self::CallIceCandidate { .. }
            | Self::CallVideoState { .. }
            | Self::CallAudioState { .. }
            | Self::CallScreenState { .. }
            | Self::CallScreenOffer { .. }
            | Self::CallScreenAnswer { .. }
            | Self::CallScreenIce { .. }
            | Self::CallScreenWatch { .. }
            | Self::CallRecordingState { .. }
            | Self::ProfileRequest
            | Self::EmoteRequest { .. }
            | Self::EmoteAssets { .. }
            | Self::OverlayLookAsk { .. }
            | Self::OverlayLookAnswer { .. }
            | Self::ProfileRequestFor { .. }
            | Self::ProfileRelay { .. }
            | Self::ProfileCard { .. }
            | Self::RosterNotice { .. }
            | Self::SharedServers { .. }
            | Self::RosterSync { .. }
            | Self::RecoveryWelcome { .. }
            | Self::RecoveryTransferPlan { .. }
            | Self::RecoveryShardReceived { .. }
            | Self::RecoveryStop
            | Self::RecoverySealed { .. }
            // Personal: between friends and our own devices, about no server.
            | Self::NodeOffer { .. }
            | Self::NodeChoice { .. }
            | Self::NodeBookSync { .. }
            | Self::NodeHealth { .. } => None,
        }
    }
}

/// Where a [`HavenMessage`] may travel; see [`HavenMessage::lane`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lane {
    /// A sealed plaintext frame.
    Relay,
    /// Only inside [`MessageEnvelope::Carried`].
    Carried,
    /// Only inside [`MessageEnvelope::CallSignal`], whose arm whitelists it again.
    CallSignal,
    /// Only inside [`HavenMessage::JoinSealed`], under a server's join key or a
    /// joiner's reply key.
    Join,
    /// Only inside [`HavenMessage::RecoverySealed`], under a pool's invite token.
    Recovery,
    /// Only inside [`HavenMessage::MeetingSealed`], under the meeting link's key.
    Meeting,
    /// Nowhere: a removed feature's frame, which every lane check refuses.
    Retired,
}

impl MessageEnvelope {
    /// Returns the target peer ID if this is a targeted message.
    pub(crate) fn target(&self) -> Option<&str> {
        match self {
            Self::ChannelSyncBatch { target, .. }
            | Self::ShardStoreAck { target, .. }
            | Self::ShardRequest { target, .. }
            | Self::ShardResponse { target, .. }
            | Self::ShardMigrate { target, .. }
            | Self::VoiceChannelSdpOffer { target, .. }
            | Self::VoiceChannelSdpAnswer { target, .. }
            | Self::VoiceChannelIce { target, .. }
            | Self::VoiceChannelAudioState { target, .. }
            | Self::VoiceChannelScreenOffer { target, .. }
            | Self::VoiceChannelScreenAnswer { target, .. }
            | Self::VoiceChannelScreenIce { target, .. }
            | Self::VoiceChannelScreenState { target, .. }
            | Self::VoiceChannelScreenWatch { target, .. }
            | Self::VoiceChannelScreenAssign { target, .. }
            | Self::VoiceChannelRenegOffer { target, .. }
            | Self::VoiceChannelRenegAnswer { target, .. }
            | Self::VoiceChannelLegRestart { target, .. }
            | Self::VoiceChannelFwdWant { target, .. }
            | Self::VoiceChannelCameraState { target, .. }
            | Self::VoiceChannelRecordingState { target, .. } => target.as_deref(),
            Self::FileHeader { inner } => inner.target.as_deref(),
            Self::ShardStore { inner } => inner.target.as_deref(),
            _ => None,
        }
    }

    /// Where this envelope says it belongs. Exhaustive on purpose: a new variant
    /// must decide whether an MLS group may carry it.
    pub(crate) fn place(&self) -> EnvelopePlace<'_> {
        use EnvelopePlace::{Anywhere, Direct, Server};
        match self {
            Self::DirectMessage { .. }
            | Self::DmSyncBatch { .. }
            | Self::DmSiblingSyncBatch { .. }
            | Self::SessionAck
            | Self::DestroyIdentityOrder { .. }
            | Self::CallSignal { .. }
            | Self::Carried { .. }
            | Self::FwdStreamRegister { .. }
            | Self::FwdStreamAuth { .. }
            | Self::FwdStreamUnregister { .. }
            | Self::FwdIngestOffer { .. }
            | Self::FwdIngestAnswer { .. }
            | Self::FwdAttach { .. }
            | Self::FwdDetach { .. }
            | Self::FwdEgressOffer { .. }
            | Self::FwdEgressAnswer { .. }
            | Self::FwdError { .. } => Direct,
            Self::ProfileUpdate { .. } => Anywhere,
            Self::ChannelMessage { inner } => Server { sid: &inner.sid, cid: Some(&inner.cid) },
            Self::ShardStore { inner } => Server { sid: &inner.sid, cid: Some(&inner.cid) },
            Self::FileHeader { inner } => match &inner.sid {
                Some(sid) => Server { sid, cid: inner.cid.as_deref() },
                None => Direct,
            },
            Self::EditMessage { sid, cid, .. }
            | Self::LinkPreviewSet { sid, cid, .. }
            | Self::DeleteMessage { sid, cid, .. }
            | Self::AddReaction { sid, cid, .. }
            | Self::RemoveReaction { sid, cid, .. } => match sid {
                Some(sid) => Server { sid, cid: cid.as_deref() },
                None => Direct,
            },
            Self::CrdtOp { sid, .. } => Server { sid, cid: None },
            Self::ChannelSyncBatch { sid, cid, .. }
            | Self::ShardStoreAck { sid, cid, .. }
            | Self::ShardDelete { sid, cid }
            | Self::ShardRequest { sid, cid, .. }
            | Self::ShardResponse { sid, cid, .. }
            | Self::VaultManifestBroadcast { sid, cid, .. }
            | Self::ShardMigrate { sid, cid, .. }
            | Self::Typing { sid, cid }
            | Self::ChannelHint { sid, cid, .. }
            | Self::VoiceChannelJoin { sid, cid }
            | Self::VoiceChannelLeave { sid, cid }
            | Self::VoiceChannelSdpOffer { sid, cid, .. }
            | Self::VoiceChannelSdpAnswer { sid, cid, .. }
            | Self::VoiceChannelAudioState { sid, cid, .. }
            | Self::VoiceChannelIce { sid, cid, .. }
            | Self::VoiceChannelScreenOffer { sid, cid, .. }
            | Self::VoiceChannelScreenAnswer { sid, cid, .. }
            | Self::VoiceChannelScreenIce { sid, cid, .. }
            | Self::VoiceChannelScreenState { sid, cid, .. }
            | Self::VoiceChannelScreenWatch { sid, cid, .. }
            | Self::VoiceChannelScreenAssign { sid, cid, .. }
            | Self::VoiceChannelScreenFeedState { sid, cid, .. }
            | Self::VoiceChannelRenegOffer { sid, cid, .. }
            | Self::VoiceChannelRenegAnswer { sid, cid, .. }
            | Self::VoiceChannelLegRestart { sid, cid, .. }
            | Self::VoiceChannelFwdWant { sid, cid, .. }
            | Self::VoiceChannelCameraState { sid, cid, .. }
            | Self::VoiceChannelRecordingState { sid, cid, .. } => Server { sid, cid: Some(cid) },
        }
    }

    /// Whether this envelope is acted on only while the frame that carried it is
    /// fresh: a ratchet stops a replay, never a relay that holds a frame back and
    /// delivers it late. Exhaustive on purpose, like [`Self::place`].
    pub(crate) fn live_only(&self) -> bool {
        match self {
            Self::Carried { msg, .. } => msg.live_only(),
            Self::DirectMessage { .. }
            | Self::ChannelMessage { .. }
            | Self::ChannelSyncBatch { .. }
            | Self::DmSyncBatch { .. }
            | Self::DmSiblingSyncBatch { .. }
            | Self::EditMessage { .. }
            | Self::LinkPreviewSet { .. }
            | Self::DeleteMessage { .. }
            | Self::AddReaction { .. }
            | Self::RemoveReaction { .. }
            | Self::FileHeader { .. }
            | Self::ShardStore { .. }
            | Self::ShardStoreAck { .. }
            | Self::ShardDelete { .. }
            | Self::ShardRequest { .. }
            | Self::ShardResponse { .. }
            | Self::VaultManifestBroadcast { .. }
            | Self::ShardMigrate { .. }
            | Self::CrdtOp { .. }
            | Self::ProfileUpdate { .. }
            | Self::DestroyIdentityOrder { .. }
            | Self::SessionAck => false,
            Self::Typing { .. }
            | Self::ChannelHint { .. }
            | Self::CallSignal { .. }
            | Self::VoiceChannelJoin { .. }
            | Self::VoiceChannelLeave { .. }
            | Self::VoiceChannelSdpOffer { .. }
            | Self::VoiceChannelSdpAnswer { .. }
            | Self::VoiceChannelAudioState { .. }
            | Self::VoiceChannelIce { .. }
            | Self::VoiceChannelScreenOffer { .. }
            | Self::VoiceChannelScreenAnswer { .. }
            | Self::VoiceChannelScreenIce { .. }
            | Self::VoiceChannelScreenState { .. }
            | Self::VoiceChannelScreenWatch { .. }
            | Self::VoiceChannelScreenAssign { .. }
            | Self::VoiceChannelScreenFeedState { .. }
            | Self::VoiceChannelRenegOffer { .. }
            | Self::VoiceChannelRenegAnswer { .. }
            | Self::VoiceChannelLegRestart { .. }
            | Self::VoiceChannelFwdWant { .. }
            | Self::VoiceChannelCameraState { .. }
            | Self::VoiceChannelRecordingState { .. }
            | Self::FwdStreamRegister { .. }
            | Self::FwdStreamAuth { .. }
            | Self::FwdStreamUnregister { .. }
            | Self::FwdIngestOffer { .. }
            | Self::FwdIngestAnswer { .. }
            | Self::FwdAttach { .. }
            | Self::FwdDetach { .. }
            | Self::FwdEgressOffer { .. }
            | Self::FwdEgressAnswer { .. }
            | Self::FwdError { .. } => true,
        }
    }

    /// An answer to the receiver's own ask (a sync page, a shard, a file header, a sync
    /// reply): one that cannot go now is never kept for later, since the asker asks
    /// again on its return and a page can be megabytes.
    pub(crate) fn answers_an_ask(&self) -> bool {
        match self {
            Self::Carried { msg, .. } => {
                matches!(**msg, HavenMessage::SyncResponse { .. } | HavenMessage::ServerStateSnapshot { .. })
            }
            Self::ChannelSyncBatch { .. }
            | Self::DmSyncBatch { .. }
            | Self::DmSiblingSyncBatch { .. }
            | Self::ShardResponse { .. }
            | Self::FileHeader { .. } => true,
            _ => false,
        }
    }

    /// Message content, which a restricted channel carries only in its own subgroup.
    /// Presence, typing, voice and vault traffic ride the server-wide group by design.
    pub(crate) fn is_channel_content(&self) -> bool {
        matches!(
            self,
            Self::ChannelMessage { .. }
                | Self::ChannelSyncBatch { .. }
                | Self::EditMessage { .. }
                | Self::LinkPreviewSet { .. }
                | Self::DeleteMessage { .. }
                | Self::AddReaction { .. }
                | Self::RemoveReaction { .. }
                | Self::FileHeader { .. }
                | Self::ChannelHint { .. }
        )
    }
}

/// See [`MessageEnvelope::place`].
pub(crate) enum EnvelopePlace<'a> {
    /// Identity-level, fine in any group or session.
    Anywhere,
    /// One-to-one by contract, never valid inside an MLS group.
    Direct,
    /// Server traffic; `cid` is set for channel-scoped kinds.
    Server { sid: &'a str, cid: Option<&'a str> },
}

/// Pending streamed file transfer — AES key stored here until stream bytes arrive.
pub(crate) struct PendingFileStream {
    pub aes_key: String,
    pub aes_nonce: String,
    pub file_name: String,
    pub ext: String,
    pub sender: String,
    pub server_id: String,
    pub channel_id: String,
    pub message_id: String,
    pub is_image: bool,
    pub width: Option<u32>,
    pub height: Option<u32>,
    /// Number of automatic re-requests already attempted after a failed decrypt /
    /// assembly. Bounded by FILE_DECRYPT_MAX_RETRIES so a genuinely corrupt source
    /// can't loop forever. In-memory only; reset whenever a fresh FileHeader arrives.
    pub retry_count: u32,
    /// The plaintext size the header declared: its stream may carry this plus the GCM tag.
    pub size: u64,
    /// The header came as a push the auto-download gate let in, not as the answer to an
    /// ask of ours: a cut stream of it is asked for again even with no ask left.
    pub pushed: bool,
    /// A TAP's ask let this stream in (its header carried a tapped receipt, or re-sent the
    /// header of a stream that did), or was kept for it (`soon`): only such a stream may refill bytes the media budget took.
    pub tapped: bool,
    /// The temp file of this sender's declined push, when an ask un-declined it while
    /// those bytes were still arriving: they fail this header's key and are deleted with
    /// no re-request. Any other bytes failing it keep the safety re-request.
    pub stale_push: Option<std::path::PathBuf>,
    /// The person stopped waiting for it: we ask for it no more, and a header that comes all
    /// the same is a push for the auto-download gate. Asking for the file again ends this.
    pub stopped: bool,
    /// How often its cut stream was asked for again since somebody last asked for the file.
    pub reasks: u8,
    /// When this header came, or its file was last asked for again.
    pub since: std::time::Instant,
    /// Its bytes came before it and we no longer have them.
    pub lost: bool,
    /// Somebody asked for the file while its bytes could still be coming: `push_repair`
    /// asks for it as soon as they no longer can.
    pub soon: bool,
    /// The keys of its sender's headers this one replaced, newest first: bytes under them
    /// may still be on their way (`file_handler::keys_before`).
    pub old_keys: Vec<FileKey>,
}

/// The AES key and nonce of one header, as hex, kept past that header and wiped when let go.
pub(crate) type FileKey = (zeroize::Zeroizing<String>, zeroize::Zeroizing<String>);

/// A completed file stream whose FileHeader has not landed yet, held under its stream id.
pub(crate) struct EarlyStream {
    pub temp_path: std::path::PathBuf,
    pub size: u64,
    pub sender: String,
    pub parked_at: std::time::Instant,
    /// These bytes took the place of other bytes parked under the same stream id, which
    /// may have been the ones a header names: never taken for a declined push's.
    pub displaced: bool,
    /// A header came and its key did not open these bytes.
    pub tried: bool,
}

/// Pending streamed shard transfer — metadata stored here until stream bytes arrive.
pub(crate) struct PendingShardStream {
    pub server_id: String,
    pub content_id: String,
    pub shard_index: u16,
    pub shard_key: String,
    pub k: u16,
    pub m: u16,
    pub total_size: u64,
    pub tier: String,
    /// The device whose stream completes it: the one that sent the store, the holder we
    /// asked, or the source a recovery plan names.
    pub sender: String,
    /// The id its bytes stream under (`vault_ops::shard_stream_id` from `sender` to us).
    pub stream_id: String,
    /// Our storage pledge for the server when it was registered, judged again at completion.
    pub pledge: u64,
    /// It answers a shard pull of ours, so wrong bytes refute the holder that sent them.
    pub asked: bool,
    /// A recovery plan's transfer: awaited, so never a store nobody asked for.
    pub recovery: bool,
}

/// A single message in a sync batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SyncMessageItem {
    pub s: String,
    pub t: String,
    /// timestamp (millis since epoch)
    pub ts: i64,
    /// Ed25519 signature (base64) over canonical payload.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    /// Sender's Ed25519 public key (base64 protobuf).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    /// Unique message ID (UUID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    /// Edit timestamp (if message was edited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// File metadata for late joiners (so they can create file cards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_meta: Option<SyncFileMetaItem>,
    /// Deletion timestamp (if message was deleted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_at: Option<i64>,
    /// Author's own deletion signature for `hidden_at`: the "ch-delete" proof
    /// stored in `message_deletions` at deletion time. Receivers REJECT-ABSENT,
    /// because a bare `hidden_at` in a sync batch is a censorship primitive: any
    /// responder could hide arbitrary messages on the victim.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_sig: Option<String>,
    /// Author public key (base64 protobuf) paired with `hidden_sig`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_pk: Option<String>,
    /// Microsecond send timestamp, carried verbatim through backfill so a sender's
    /// same-millisecond burst sorts in true send order on every device. `None` from
    /// a pre-9C peer, which falls back to `ts * 1000`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Hex `link_preview_digest` of the message's link preview. Backfill
    /// verification needs the digest the sender signed, and this carries it on its
    /// own for rows where [`Self::lp`] is absent but a preview exists. `None` = no
    /// preview, or a pre-0.8.3 responder whose rows are v1-signed.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp_digest: Option<String>,
    /// Album grouping id (hyphenated UUID), bound by the v3 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The message's link preview, carried IN FULL, so a peer catching up through
    /// backfill can render the card its row's signature already binds.
    ///
    /// When both this and `lp_digest` are present the digest is RECOMPUTED from
    /// this preview and the wire's `lp_digest` is ignored: that is what makes the
    /// card signature-covered end to end, so a responder swapping in a phishing
    /// card fails the backfill check instead of having it stored.
    ///
    /// Boxed deliberately, like [`LinkPreviewRef::rich`]: these items are built,
    /// cloned and matched inside the swarm's async state machines.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp: Option<Box<LinkPreviewRef>>,
    /// The device proof the post's row keeps (`post_proof`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<Box<crate::crdt::operations::DevProof>>,
    /// Reactions on this message (synced alongside the message).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<SyncReactionItem>,
    /// The deleting device's proof of `hidden_at` (`post_proof::Change`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_dev: Option<Box<crate::crdt::operations::DevProof>>,
    /// The device proof of `lp`, with the card's date (`post_proof::Change`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp_dev: Option<Box<CardProof>>,
    /// Storage-node blob commitment (`crypto_handler::blob_pin`), bound by the v4
    /// message signature. Never a blob id or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<BoxedPin>,
    /// Signed extension map, bound by the v4 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_ext: Option<BoxedExt>,
    /// Per (emoji, reactor) with no present add, its newest removal: at most
    /// `UNREACTS_MAX`, reactors in turns, exactly what the change key hashes.
    /// `ts` = removed_at, signed as `unreaction:{mid}:{e}:{ts}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreacts: Vec<SyncReactionItem>,
}

/// A device's proof of a link card on a channel post, with the date it signed: cards
/// carry no date of their own, and a later card replaces an older one.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct CardProof {
    pub device: String,
    pub sig: String,
    pub at: i64,
}

impl CardProof {
    pub(crate) fn proof(&self) -> crate::crdt::operations::DevProof {
        crate::crdt::operations::DevProof { device: self.device.clone(), sig: self.sig.clone() }
    }
}

/// A single reaction in a sync batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SyncReactionItem {
    pub e: String,  // emoji
    pub p: String,  // peer_id
    pub ts: i64,    // added_at
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    /// The reacting device's proof (`post_proof::Change`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<Box<crate::crdt::operations::DevProof>>,
}

/// File metadata bundled with a sync message so late joiners can create file cards.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct SyncFileMetaItem {
    pub fid: String,
    pub name: String,
    pub ext: String,
    pub mime: String,
    pub size: u64,
    pub img: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub w: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub h: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    pub ts: i64,
    pub sender: String,
    /// Present when this file is the thumbnail for a vault-stored video.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vthumb: Option<VideoThumbRef>,
    /// Tiny base64 WebP placeholder (see `FileHeaderPayload::thumb`), so
    /// sync-backfilled cards render it too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb: Option<String>,
    /// Plaintext SHA-256 a committed file id hashes from (`node::file_commit`); the
    /// author is the item's verified signer, never `sender`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sha256: Option<String>,
    /// The author device's proof of what the file id does not commit to (`post_proof`).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dev: Option<Box<crate::crdt::operations::DevProof>>,
    /// The storage-node blob ref, attached only by `blob_ref::serve_for` (DM sync).
    #[serde(default, skip_serializing_if = "Option::is_none", deserialize_with = "super::blob_ref::lenient")]
    pub blob: Option<Box<super::blob_ref::BlobRef>>,
    /// A channel answer's vault manifest of this card (JSON), handed over by a member
    /// holding the one its creator sent: kept only as heard (`vault_ops::hear_handed_manifests`).
    /// Boxed: one pointer on every card that carries none.
    #[allow(clippy::box_collection)]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vm: Option<Box<String>>,
}

impl SyncFileMetaItem {
    /// The card for a stored file, as a sync responder re-serves it.
    pub(crate) fn from_stored(f: &crate::storage::StoredFile, sender: String) -> Self {
        Self {
            fid: f.file_id.clone(),
            name: f.file_name.clone(),
            ext: f.file_ext.clone(),
            mime: f.mime_type.clone(),
            size: f.size_bytes,
            img: f.is_image,
            w: f.width,
            h: f.height,
            mid: f.message_id.clone(),
            ts: f.created_at,
            sender,
            vthumb: f.video_thumb.clone(),
            thumb: f.thumb_b64.clone(),
            sha256: f.sha256.clone(),
            dev: None,
            blob: None,
            vm: None,
        }
    }
}

/// Back-reference from a thumbnail image (sent over the image P2P path) to the
/// underlying video bytes in the vault. Carried in
/// `MessageEnvelope::FileHeader` and persisted alongside file metadata.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct VideoThumbRef {
    /// Vault content_id (sha256 of ciphertext) of the underlying video.
    #[serde(default)]
    pub cid: String,
    /// Original video file extension (mp4, webm, mkv, ...).
    #[serde(default)]
    pub ext: String,
    /// Original video file name (used as the default for the Save As dialog).
    #[serde(default)]
    pub name: String,
    /// Video size in bytes.
    #[serde(default)]
    pub size: u64,
    /// Video duration in milliseconds.
    #[serde(default)]
    pub dur_ms: u32,
}

/// Identifies the ORIGINATOR of a (potentially forwarded) media stream
/// (reports/shipped/voice-and-media/MEDIA_FORWARDING_PLAN.md).
///
/// Rides `vc_screen_offer` / `vc_screen_answer` / `vc_screen_ice` as
/// `Option<Box<StreamOrigin>>`; absent means the delivering sender IS the
/// originator. Receivers key attribution, dedup, watch-consent and SFrame
/// cryptor registration on `peer`, while transport stays keyed on the
/// delivering neighbor.
///
/// SECURITY: an inbound origin is accepted only when `peer` equals the
/// Olm/MLS-authenticated sender (offer direction) or ourselves (answer/ICE echo
/// of our own share); see `voice_handler::inbound_origin_ok`. Forwarder legs
/// ride the separate `fwd_*` namespace, never this lane.
///
/// BOXED per the `LinkPreviewRef::rich` rule below: inline envelope fields grow
/// every event-loop future frame and have overflowed the 2 MB tokio worker
/// stacks before.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub(crate) struct StreamOrigin {
    /// Originator DEVICE peer_id: routable, since VC signals key on the WS sender.
    #[serde(default)]
    pub peer: String,
    /// Stream kind: "screen" (cameras may join in a later phase).
    #[serde(default)]
    pub kind: String,
    /// Per-share-session random id (8 hex chars, minted at startScreenShare).
    /// A stop/restart mints a new id so stale state is distinguishable.
    #[serde(default)]
    pub stream: String,
}

/// A link preview for a URL embedded in a message.
///
/// Generated by the SENDER (OG tags plus a thumbnail compressed to lossy WebP)
/// and embedded in the outgoing envelope. Receivers render the card from these
/// fields and NEVER make an HTTP request to the previewed URL: that is a
/// privacy requirement, not a cache optimisation.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct LinkPreviewRef {
    #[serde(default)]
    pub url: String,
    /// og:title or <title> fallback. Truncated to 200 chars on the sender side.
    #[serde(default)]
    pub title: String,
    /// og:description or meta description. Truncated to 400 chars.
    #[serde(default)]
    pub description: String,
    /// Display domain parsed from the URL (e.g. "github.com").
    #[serde(default)]
    pub domain: String,
    /// og:site_name if present (e.g. "GitHub"). Empty string = fall back to domain in UI.
    #[serde(default)]
    pub site_name: String,
    /// Base64-encoded lossy WebP thumbnail (Q=50, max dim 400px).
    /// `None` = no og:image found / image fetch failed / HTML had no thumbnail.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_webp_b64: Option<String>,
    /// Thumbnail width after resize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_w: Option<u32>,
    /// Thumbnail height after resize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub thumb_h: Option<u32>,
    /// Social-post extras (issue #45), absent for a plain OpenGraph card.
    ///
    /// BOXED ON PURPOSE. A `LinkPreviewRef` sits BY VALUE inside
    /// `ChannelMessagePayload` and `DirectMessagePayload`, both of which live in the swarm event
    /// loop's async state machines; five inline fields grew every one of those
    /// frames by ~80 bytes and overflowed the 2 MB tokio worker stack in debug
    /// builds. Behind one pointer the same data costs 8 bytes, so anything added
    /// here later belongs in [`RichCard`], never as another inline field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rich: Option<Box<RichCard>>,
}

/// The extra fields a social-post card carries. See [`LinkPreviewRef::rich`]
/// for why this is a separate boxed struct rather than five more fields.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct RichCard {
    /// Card layout the SENDER chose: `Some("large")` for a social post
    /// (image on top, room for the full post text), `None` for the compact
    /// row. Adapter-enriched previews go large; plain OpenGraph stays compact.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kind: Option<String>,
    /// Post author line, e.g. `"Jane Doe (@jane)"`. Social adapters only.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub author: Option<String>,
    /// Where this post's video lives. NEVER an iframe or a JS embed.
    ///
    /// Either a DIRECT `.mp4`/`.webm` the card can play inline on an explicit tap,
    /// or the media PAGE itself (a YouTube watch URL, an Instagram reel), which the
    /// card opens instead; the receiver tells them apart from the URL
    /// (`isDirectPlayableVideo` on the Dart side). Nothing is fetched to RENDER
    /// the card, and nothing ever autoplays.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_url: Option<String>,
    /// Video width, for the card's aspect ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_w: Option<u32>,
    /// Video height, for the card's aspect ratio.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub video_h: Option<u32>,
}

impl RichCard {
    /// True when nothing was actually enriched — such a card is stored as
    /// `None` so it hashes (and serializes) identically to a plain preview.
    pub fn is_empty(&self) -> bool {
        self.kind.is_none()
            && self.author.is_none()
            && self.video_url.is_none()
            && self.video_w.is_none()
            && self.video_h.is_none()
    }

    /// `Some(boxed)` unless every field is absent.
    pub fn into_opt(self) -> Option<Box<Self>> {
        (!self.is_empty()).then(|| Box::new(self))
    }
}

/// What a sync requester already holds in `[from, until)` of one DM
/// conversation or channel, one entry per UTC day. A high-water mark alone never
/// asks again for a message missed while a newer one arrived (#90); the
/// responder re-serves every day whose digest differs from its own.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GapDigest {
    pub from: i64,
    pub until: i64,
    pub days: Vec<GapDay>,
    /// A channel CHANGE digest only: it covers held rows from here, below the ask's
    /// `from_row` (rows a server's retention keeps since first sight), so a missed change
    /// to them heals too. Absent = from `from_row`; a gap or DM digest never sets it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rows_from: Option<i64>,
}

/// One conversation of a sibling FILL ask (`DmSiblingSyncRequest::desc`): its rows
/// strictly after `since` and strictly below `until` (none = its newest).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct DescCursor {
    #[serde(default)]
    pub since: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub until: Option<RowCursor>,
}

/// A position in (timestamp, message id) order: "strictly after" it. `mid` "" sorts
/// before every id, so `{ts, ""}` = every row at `ts` or later.
#[derive(Debug, Clone, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub(crate) struct RowCursor {
    pub ts: i64,
    #[serde(default)]
    pub mid: String,
}

/// A responder compared the asker's ROW gap digest. `more` = rows of differing days
/// remain after this cursor (the page was cut); `None` = every one rode.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GapEcho {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<RowCursor>,
}

/// A responder compared the asker's CHANGE digest: its own entries for every day that
/// differed, and `more` = change rows remain after this cursor.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct ChangeEcho {
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub days: Vec<GapDay>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub more: Option<RowCursor>,
}

/// One UTC day of a [`GapDigest`]: rows carrying a message_id, and the XOR of
/// their id hashes, so the digest is independent of row order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct GapDay {
    pub d: i64,
    pub n: u32,
    pub h: u64,
}

/// A single DM in a DM sync batch.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct DmSyncItem {
    pub t: String,
    /// timestamp (millis since epoch)
    pub ts: i64,
    /// true if the sender of this sync batch sent this message
    pub mine: bool,
    /// Ed25519 signature (base64).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sig: Option<String>,
    /// Sender's Ed25519 public key (base64 protobuf).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pk: Option<String>,
    /// Unique message ID (UUID).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mid: Option<String>,
    /// Edit timestamp (if message was edited).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub edited_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reply_to: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_id: Option<String>,
    /// File metadata for late joiners (so they can create file cards).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file_meta: Option<SyncFileMetaItem>,
    /// Deletion timestamp (if message was deleted).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_at: Option<i64>,
    /// Author's own "dm-delete" proof for `hidden_at` (0.8.4). See
    /// [`SyncMessageItem::hidden_sig`] — REJECT-ABSENT on apply.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_sig: Option<String>,
    /// Author public key (base64 protobuf) paired with `hidden_sig`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hidden_pk: Option<String>,
    /// Microsecond send timestamp; see [`SyncMessageItem::order_us`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub order_us: Option<i64>,
    /// Hex link-preview digest; see [`SyncMessageItem::lp_digest`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp_digest: Option<String>,
    /// Album grouping id; see [`SyncMessageItem::album`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub album: Option<String>,
    /// The DM's link preview, carried in full. See [`SyncMessageItem::lp`] —
    /// same field, same recompute-the-digest rule, same reason it exists.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lp: Option<Box<LinkPreviewRef>>,
    /// Reactions on this message (synced alongside the message).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub reactions: Vec<SyncReactionItem>,
    /// Storage-node blob commitment (`crypto_handler::blob_pin`), bound by the v4
    /// message signature. Never a blob id or key.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blob_pin: Option<BoxedPin>,
    /// Signed extension map, bound by the v4 message signature.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub msg_ext: Option<BoxedExt>,
    /// Reactions taken back on this message (HOL-SEC-247): per party, its newest removals
    /// with no present add; `ts` = removed_at, signed `unreaction:{mid}:{e}:{ts}`.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub unreacts: Vec<SyncReactionItem>,
}

// ---------------------------------------------------------------------------
// Multi-Peer Fan-Out Sync Coordinator
// ---------------------------------------------------------------------------
//
// Channel sync is spread across ALL available peers rather than pulled from
// the one peer whose connection happened to be established first.

/// Tracks a server that needs sync after reconnection.
pub(crate) struct PendingServerSync {
    /// Peer IDs available for sync (connected members of this server).
    pub available_peers: Vec<String>,
    /// Channels that need sync: (channel_id, our_latest_timestamp).
    pub channels: Vec<(String, i64)>,
    /// When the first peer for this server was registered.
    pub started_at: Instant,
    /// Whether we've already dispatched probes for this server.
    pub dispatched: bool,
    /// Rows are known to be missing: a channel this round could not ask for goes again.
    owed: bool,
    /// Times such channels went again.
    again: u8,
    /// Peers owed a round of their own once this dispatched one is over.
    next: Vec<String>,
}

/// A server ready for its catch-up: (server, peers, channels with our newest timestamp).
pub(crate) type ReadySync = (String, Vec<String>, Vec<(String, i64)>);

/// Coordinates multi-peer fan-out sync across servers and channels.
pub(crate) struct SyncCoordinator {
    /// Servers waiting for sync: server_id → PendingServerSync.
    pub pending: HashMap<String, PendingServerSync>,
    /// How long to wait after the first peer connects, so more can join the spread.
    collection_window: std::time::Duration,
}

impl SyncCoordinator {
    const AGAIN_AFTER: std::time::Duration = std::time::Duration::from_secs(2);
    /// Five minutes of looks: by then the ask in the way ended or changed hands.
    const MAX_AGAIN: u8 = 120;

    /// The relay session ended: every pending catch-up is dropped, dispatched or not, so
    /// the peers of the next session set off a new one (T0: a session back within the
    /// 30 s a dispatched entry lives asked no catch-up at all).
    pub(crate) fn went_away(&mut self) {
        self.pending.clear();
    }

    pub(crate) fn new() -> Self {
        Self {
            pending: HashMap::new(),
            collection_window: std::time::Duration::from_millis(500),
        }
    }

    /// Registers a newly connected peer for a server's sync.
    pub(crate) fn register_peer(
        &mut self,
        server_id: &str,
        peer_str: &str,
        channels_with_timestamps: Vec<(String, i64)>,
    ) {
        let entry = self.pending.entry(server_id.to_string()).or_insert_with(|| {
            PendingServerSync {
                available_peers: Vec::new(),
                channels: channels_with_timestamps.clone(),
                started_at: Instant::now(),
                dispatched: false,
                owed: false,
                again: 0,
                next: Vec::new(),
            }
        });
        let peer_string = peer_str.to_string();
        if !entry.available_peers.contains(&peer_string) {
            entry.available_peers.push(peer_string);
        }
        if entry.channels.len() < channels_with_timestamps.len() {
            entry.channels = channels_with_timestamps;
        }
    }

    /// [`Self::register_peer`] after frames were lost: never folded into a round already
    /// out, whose answers may predate the loss, but owed one of its own after it.
    pub(crate) fn register_owed(&mut self, server_id: &str, peer: &str, channels: Vec<(String, i64)>) {
        if let Some(sync) = self.pending.get_mut(server_id).filter(|s| s.dispatched) {
            if !sync.next.iter().any(|p| p == peer) {
                sync.next.push(peer.to_string());
            }
            sync.channels = channels;
            return;
        }
        self.register_peer(server_id, peer, channels);
        if let Some(sync) = self.pending.get_mut(server_id) {
            sync.owed = true;
        }
    }

    /// `channels` of an owed round just collected could not be asked for (another ask of
    /// them is out, or just was): they go again shortly.
    pub(crate) fn put_back(&mut self, server_id: &str, channels: Vec<(String, i64)>) {
        if channels.is_empty() {
            return;
        }
        if let Some(sync) = self.pending.get_mut(server_id).filter(|s| s.owed && s.dispatched && s.again < Self::MAX_AGAIN) {
            sync.again += 1;
            sync.dispatched = false;
            sync.channels = channels;
            sync.started_at = Instant::now() + Self::AGAIN_AFTER;
        }
    }

    /// Servers whose collection window has elapsed, as (server, peers, channels to sync
    /// with our newest timestamp in each). Each channel is then asked of ONE holder
    /// (`channel_asks`); a silent one hands it on, so no backup is asked up front.
    pub(crate) fn collect_ready(&mut self) -> Vec<ReadySync> {
        let now = Instant::now();
        let mut ready = Vec::new();
        for (server_id, sync) in self.pending.iter_mut() {
            if !sync.dispatched
                && now.duration_since(sync.started_at) >= self.collection_window
                && !sync.available_peers.is_empty()
                && !sync.channels.is_empty()
            {
                sync.dispatched = true;
                ready.push((server_id.clone(), sync.available_peers.clone(), sync.channels.clone()));
            }
        }
        ready
    }

    /// Remove completed servers from the pending map.
    pub(crate) fn remove_server(&mut self, server_id: &str) {
        self.pending.remove(server_id);
    }

    /// Check if any servers are pending dispatch.
    pub(crate) fn has_pending(&self) -> bool {
        self.pending.values().any(|s| !s.dispatched)
    }

    /// Clean up dispatched entries older than 30 seconds (sync should be done by then);
    /// one with peers owed a round becomes that round.
    pub(crate) fn cleanup_stale(&mut self) {
        self.cleanup_stale_at(Instant::now());
    }

    fn cleanup_stale_at(&mut self, now: Instant) {
        self.pending.retain(|_, sync| {
            if !sync.dispatched || now.saturating_duration_since(sync.started_at) < std::time::Duration::from_secs(30) {
                return true;
            }
            if sync.next.is_empty() {
                return false;
            }
            sync.available_peers = std::mem::take(&mut sync.next);
            (sync.started_at, sync.dispatched, sync.owed, sync.again) = (now, false, true, 0);
            true
        });
    }
}

#[cfg(test)]
mod sync_coordinator_tests {
    use super::*;
    use std::time::Duration;

    fn chans(names: &[&str]) -> Vec<(String, i64)> {
        names.iter().map(|c| (c.to_string(), 1)).collect()
    }

    fn collected(c: &mut SyncCoordinator) -> Vec<ReadySync> {
        c.collection_window = Duration::ZERO;
        c.collect_ready()
    }

    #[test]
    fn a_loss_during_a_round_is_owed_the_next_one() {
        let mut c = SyncCoordinator::new();
        c.register_peer("s", "a", chans(&["x"]));
        assert_eq!(collected(&mut c).len(), 1);
        c.register_owed("s", "b", chans(&["x", "y"]));
        c.register_owed("s", "b", chans(&["x", "y"]));
        assert!(collected(&mut c).is_empty(), "a second round beside the first");
        let t = Instant::now();
        c.cleanup_stale_at(t + Duration::from_secs(29));
        assert!(collected(&mut c).is_empty(), "rounds closer than 30 s");
        c.cleanup_stale_at(t + Duration::from_secs(31));
        c.pending.get_mut("s").unwrap().started_at = t;
        assert_eq!(collected(&mut c), vec![("s".to_string(), vec!["b".to_string()], chans(&["x", "y"]))], "the loss was forgotten with the round");
        c.cleanup_stale_at(t + Duration::from_secs(62));
        assert!(c.pending.is_empty(), "a round owed to nobody");
    }

    #[test]
    fn a_peer_coming_online_during_a_round_is_owed_none() {
        let mut c = SyncCoordinator::new();
        c.register_peer("s", "a", chans(&["x"]));
        collected(&mut c);
        c.register_peer("s", "b", chans(&["x"]));
        c.cleanup_stale_at(Instant::now() + Duration::from_secs(31));
        assert!(c.pending.is_empty());
    }

    #[test]
    fn an_owed_round_asks_again_for_what_it_could_not() {
        let mut c = SyncCoordinator::new();
        c.register_owed("s", "a", chans(&["x", "y"]));
        assert_eq!(collected(&mut c).len(), 1);
        c.put_back("s", chans(&["y"]));
        assert!(collected(&mut c).len() <= 1);
        for _ in 0..500 {
            c.pending.get_mut("s").unwrap().started_at = Instant::now();
            let ready = collected(&mut c);
            if ready.is_empty() {
                break;
            }
            assert_eq!(ready[0].2, chans(&["y"]), "only the channel put back");
            c.put_back("s", chans(&["y"]));
        }
        assert!(c.pending["s"].dispatched, "a channel nobody may ask for goes round for ever");
        // A round nothing is owed to never repeats.
        let mut c = SyncCoordinator::new();
        c.register_peer("s", "a", chans(&["x"]));
        collected(&mut c);
        c.put_back("s", chans(&["x"]));
        assert!(collected(&mut c).is_empty());
    }
}

#[cfg(test)]
mod stream_origin_tests {
    use super::*;

    /// Old-client wire WITHOUT `origin` must parse to `origin: None`; pinned
    /// byte-for-byte because the harness cannot simulate a pre-rollout client.
    #[test]
    fn vc_screen_offer_without_origin_parses_to_none() {
        let json = r#"{"t":"vc_screen_offer","sid":"srv1","cid":"vc1","sdp":"v=0"}"#;
        match serde_json::from_str::<MessageEnvelope>(json) {
            Ok(MessageEnvelope::VoiceChannelScreenOffer { sid, cid, sdp, origin, .. }) => {
                assert_eq!(sid, "srv1");
                assert_eq!(cid, "vc1");
                assert_eq!(sdp, "v=0");
                assert!(origin.is_none());
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn vc_screen_offer_with_origin_round_trips() {
        let env = MessageEnvelope::VoiceChannelScreenOffer {
            sid: "srv1".into(),
            cid: "vc1".into(),
            sdp: "v=0".into(),
            target: None,
            origin: Some(Box::new(StreamOrigin {
                peer: "12D3KooWSharer".into(),
                kind: "screen".into(),
                stream: "ab12cd34".into(),
            })),
        };
        let json = serde_json::to_string(&env).unwrap();
        assert!(json.contains(r#""origin""#), "origin missing from wire: {json}");
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenOffer { origin, .. } => {
                let o = origin.expect("origin survived the round trip");
                assert_eq!(o.peer, "12D3KooWSharer");
                assert_eq!(o.kind, "screen");
                assert_eq!(o.stream, "ab12cd34");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// `origin: None` must serialize to EXACTLY today's wire bytes, with no
    /// `origin` key at all, so pre-step-2 clients see an unchanged protocol.
    #[test]
    fn vc_screen_signals_without_origin_keep_wire_bytes() {
        let offer = MessageEnvelope::VoiceChannelScreenOffer {
            sid: "s".into(), cid: "c".into(), sdp: "x".into(),
            target: None, origin: None,
        };
        let json = serde_json::to_string(&offer).unwrap();
        assert_eq!(json, r#"{"t":"vc_screen_offer","sid":"s","cid":"c","sdp":"x"}"#);

        let ice = MessageEnvelope::VoiceChannelScreenIce {
            sid: "s".into(), cid: "c".into(), candidate: "cand".into(),
            sdp_mid: "0".into(), sdp_mline_index: 0, role: "outgoing".into(),
            target: None, origin: None,
        };
        let json = serde_json::to_string(&ice).unwrap();
        assert!(!json.contains("origin"), "unexpected origin key: {json}");
    }

    /// Unknown extra fields inside `origin` must not break parsing (a NEWER
    /// client may extend StreamOrigin later).
    #[test]
    fn stream_origin_tolerates_unknown_fields() {
        let json = r#"{"t":"vc_screen_ice","sid":"s","cid":"c","candidate":"x","sdp_mid":"0","sdp_mline_index":0,"role":"incoming","origin":{"peer":"p1","kind":"screen","stream":"ff00ff00","future_field":true}}"#;
        match serde_json::from_str::<MessageEnvelope>(json) {
            Ok(MessageEnvelope::VoiceChannelScreenIce { origin, .. }) => {
                let o = origin.expect("origin parsed");
                assert_eq!(o.peer, "p1");
                assert_eq!(o.stream, "ff00ff00");
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }
}

#[cfg(test)]
mod epoch_catchup_wire_tests {
    use super::*;

    /// Old-client `sync_request` (no `mls_epoch`) must parse to `None`; pinned
    /// byte-for-byte because the harness cannot simulate a pre-rollout client.
    #[test]
    fn sync_request_without_epoch_parses_to_none() {
        let json = r#"{"type":"sync_request","server_id":"srv1","state_vector_json":"{}"}"#;
        match serde_json::from_str::<HavenMessage>(json) {
            Ok(HavenMessage::SyncRequest { server_id, state_vector_json, mls_epoch, nonce: None, full: None, digest: None, x: None }) => {
                assert_eq!(server_id, "srv1");
                assert_eq!(state_vector_json, "{}");
                assert!(mls_epoch.is_none());
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    /// `mls_epoch: None` must serialize to EXACTLY today's wire bytes, with no
    /// `mls_epoch` key at all, so old clients see an unchanged protocol.
    #[test]
    fn sync_request_without_epoch_keeps_wire_bytes() {
        let msg = HavenMessage::SyncRequest {
            server_id: "s".into(),
            state_vector_json: "{}".into(),
            mls_epoch: None,
            nonce: None,
            full: None,
            digest: None,
            x: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"type":"sync_request","server_id":"s","state_vector_json":"{}"}"#);
    }

    #[test]
    fn sync_request_with_epoch_round_trips() {
        let msg = HavenMessage::SyncRequest {
            server_id: "s".into(),
            state_vector_json: "{}".into(),
            mls_epoch: Some(6),
            nonce: None,
            full: None,
            digest: None,
            x: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains(r#""mls_epoch":6"#), "epoch missing from wire: {json}");
        match serde_json::from_str::<HavenMessage>(&json).unwrap() {
            HavenMessage::SyncRequest { mls_epoch, .. } => assert_eq!(mls_epoch, Some(6)),
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// C8: the channel probes had no sender left, and a response from anyone made
    /// a member send it that channel's per-author watermarks in the clear. Their
    /// wire types are refused at parse now.
    #[test]
    fn retired_channel_probes_are_refused_at_parse() {
        for frame in [
            r#"{"type":"ch_sync_probe","server_id":"s","channel_id":"c","our_latest":1}"#,
            r#"{"type":"ch_sync_probe_resp","server_id":"s","channel_id":"c","their_latest":1,"msg_count":1}"#,
        ] {
            assert!(serde_json::from_str::<HavenMessage>(frame).is_err(), "{frame}");
        }
        for envelope in [
            r#"{"t":"ch_probe","sid":"s","cid":"c","our_latest":1}"#,
            r#"{"t":"ch_probe_resp","sid":"s","cid":"c","their_latest":1}"#,
        ] {
            assert!(serde_json::from_str::<MessageEnvelope>(envelope).is_err(), "{envelope}");
        }
    }

    /// H3/H4: no client sends a file chunk envelope; one wrote any file id's bytes
    /// with no check at all, so the type is gone and a frame of it never parses.
    #[test]
    fn retired_file_chunk_is_refused_at_parse() {
        let envelope = r#"{"t":"file_chunk","fid":"f","idx":0,"data":""}"#;
        assert!(serde_json::from_str::<MessageEnvelope>(envelope).is_err());
    }

    /// Hollow Share is gone (Nov 2026): an older client's share control, its sealed
    /// lane and its data-channel signals never parse, so no handler sees one.
    #[test]
    fn retired_share_frames_are_refused_at_parse() {
        for frame in [
            r#"{"type":"share_manifest_req","root_hash":"ab"}"#,
            r#"{"type":"share_manifest_resp","root_hash":"ab","manifest_b64":""}"#,
            r#"{"type":"share_have","root_hash":"ab","bitmap_b64":"","chunk_count":1}"#,
            r#"{"type":"share_chunk_req","root_hash":"ab","indices":[0]}"#,
            r#"{"type":"share_chunk_resp","root_hash":"ab","index":0,"data_b64":""}"#,
            r#"{"type":"share_sealed","root_hash":"ab","nonce":"","ct":""}"#,
            r#"{"type":"rtc_share_offer","sdp":"v=0","conn_id":"c"}"#,
            r#"{"type":"rtc_share_answer","sdp":"v=0","conn_id":"c"}"#,
            r#"{"type":"rtc_share_ice","candidate":"x","sdp_mid":"0","sdp_mline_index":0,"conn_id":"c"}"#,
        ] {
            assert!(serde_json::from_str::<HavenMessage>(frame).is_err(), "{frame}");
        }
    }

    /// An older client's header for a file over the direct cap still names its share:
    /// the key is ignored, so the header is judged like any other (and its size refuses it).
    #[test]
    fn an_old_share_backed_header_parses_without_its_share() {
        let old = r#"{"t":"file_hdr","fid":"f","name":"big.bin","ext":"bin","mime":"application/octet-stream","size":40000000,"chunks":0,"ts":1,"share_ref":{"root_hash":"ab","key":"cd"}}"#;
        match serde_json::from_str::<MessageEnvelope>(old).expect("an old header still parses") {
            MessageEnvelope::FileHeader { inner } => {
                assert_eq!(inner.size, 40_000_000);
                let wire = serde_json::to_string(&inner).unwrap();
                assert!(!wire.contains("share"), "the share reference survived: {wire}");
            }
            other => panic!("unexpected envelope: {other:?}"),
        }
    }

    /// Tag pin: the probe's wire name is part of the protocol.
    #[test]
    fn epoch_probe_round_trips_with_pinned_tag() {
        let msg = HavenMessage::MlsEpochProbe {
            server_id: "srv1".into(),
            channel_id: None,
            epoch: 4,
            epoch_auth: Some("ab12".into()),
            answer: false,
            standing: false,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert_eq!(json, r#"{"type":"mls_epoch_probe","server_id":"srv1","epoch":4,"epoch_auth":"ab12"}"#);
        match serde_json::from_str::<HavenMessage>(&json).unwrap() {
            HavenMessage::MlsEpochProbe { server_id, channel_id, epoch, epoch_auth, .. } => {
                assert_eq!(server_id, "srv1");
                assert!(channel_id.is_none());
                assert_eq!(epoch, 4);
                assert_eq!(epoch_auth.as_deref(), Some("ab12"));
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// Tag pin + subgroup form + entry ordering survives the round trip.
    #[test]
    fn commit_catchup_round_trips_with_pinned_tag() {
        let msg = HavenMessage::MlsCommitCatchup {
            server_id: "srv1".into(),
            channel_id: Some("chan1".into()),
            commits: vec![(5, "YWJj".into()), (6, "ZGVm".into())],
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.starts_with(r#"{"type":"mls_commit_catchup""#), "tag drifted: {json}");
        match serde_json::from_str::<HavenMessage>(&json).unwrap() {
            HavenMessage::MlsCommitCatchup { server_id, channel_id, commits } => {
                assert_eq!(server_id, "srv1");
                assert_eq!(channel_id.as_deref(), Some("chan1"));
                assert_eq!(commits, vec![(5, "YWJj".to_string()), (6, "ZGVm".to_string())]);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}

#[cfg(test)]
mod screen_assign_route_tests {
    use super::*;

    /// Old-client `vc_screen_watch` (no `route`) parses with route = "", the
    /// "unknown client" marker that keeps `vc_screen_assign` away from it.
    #[test]
    fn screen_watch_without_route_defaults_empty() {
        let json = r#"{"t":"vc_screen_watch","sid":"s","cid":"c","want":true,"viewer_width":1920,"viewer_height":1080,"source_quality":false}"#;
        match serde_json::from_str::<MessageEnvelope>(json) {
            Ok(MessageEnvelope::VoiceChannelScreenWatch { want, route, viewer_width, .. }) => {
                assert!(want);
                assert_eq!(viewer_width, 1920);
                assert_eq!(route, "");
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    #[test]
    fn screen_watch_route_round_trips() {
        let env = MessageEnvelope::VoiceChannelScreenWatch {
            sid: "s".into(), cid: "c".into(), want: true,
            viewer_width: 2560, viewer_height: 1440,
            route: "relay".into(), fwd_capable: false, relay_private: false,
            fwd_simulcast: false, refused: String::new(), audio_track: false,
            target: None,
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenWatch { route, .. } => {
                assert_eq!(route, "relay");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// Phase 2: `fwd_capable` + `relay_private` round-trip, and their absence
    /// parses as false, so an old watcher is never picked as a peer forwarder and
    /// only an explicit flag steers a viewer off the peer rungs.
    #[test]
    fn screen_watch_fwd_capable_round_trips_and_defaults_false() {
        let env = MessageEnvelope::VoiceChannelScreenWatch {
            sid: "s".into(), cid: "c".into(), want: true,
            viewer_width: 1920, viewer_height: 1080,
            route: "direct".into(), fwd_capable: true, relay_private: true,
            fwd_simulcast: true, refused: String::new(), audio_track: false,
            target: None,
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenWatch {
                fwd_capable, relay_private, fwd_simulcast, route, ..
            } => {
                assert!(fwd_capable);
                assert!(relay_private);
                assert!(fwd_simulcast);
                assert_eq!(route, "direct");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        let old = r#"{"t":"vc_screen_watch","sid":"s","cid":"c","want":true,"viewer_width":1920,"viewer_height":1080,"source_quality":false,"route":"direct"}"#;
        match serde_json::from_str::<MessageEnvelope>(old).unwrap() {
            MessageEnvelope::VoiceChannelScreenWatch {
                fwd_capable, relay_private, fwd_simulcast, ..
            } => {
                assert!(!fwd_capable, "absent fwd_capable must default to false");
                assert!(!relay_private, "absent relay_private must default to false");
                assert!(!fwd_simulcast, "absent fwd_simulcast must default to false");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// Both watches say whether their viewer plays a share's sound as a track, and
    /// an older viewer, which says nothing, reads as one that does not.
    #[test]
    fn a_watch_says_audio_track_and_an_older_one_reads_false() {
        let vc = |extra: &str| {
            let json = format!(r#"{{"t":"vc_screen_watch","sid":"s","cid":"c","want":true{extra}}}"#);
            let env = serde_json::from_str::<MessageEnvelope>(&json).unwrap();
            let again = serde_json::from_value(serde_json::to_value(&env).unwrap()).unwrap();
            match again {
                MessageEnvelope::VoiceChannelScreenWatch { audio_track, .. } => audio_track,
                other => panic!("unexpected variant: {other:?}"),
            }
        };
        let call = |extra: &str| {
            let json = format!(r#"{{"type":"call_screen_watch","call_id":"c1","want":true{extra}}}"#);
            let msg = serde_json::from_str::<HavenMessage>(&json).unwrap();
            let again = serde_json::from_value(serde_json::to_value(&msg).unwrap()).unwrap();
            match again {
                HavenMessage::CallScreenWatch { audio_track, .. } => audio_track,
                other => panic!("unexpected variant: {other:?}"),
            }
        };
        for (extra, says) in [("", false), (r#","audio_track":true"#, true), (r#","audio_track":false"#, false)] {
            assert_eq!(vc(extra), says, "{extra}");
            assert_eq!(call(extra), says, "{extra}");
        }
    }

    /// HOL-SEC-237 (Option A, Dec 20): a watch never carries a viewer's list of
    /// relayed members. Viewers 0.14.4 to 0.15.2 put one in their Dart payload as
    /// `relay_with`; the envelope has no such field, so a frame naming it parses
    /// and travels on without it. The one refused forwarder round-trips, and no
    /// refusal leaves no key.
    #[test]
    fn screen_watch_drops_any_relay_list_and_carries_one_refusal() {
        let wire = r#"{"t":"vc_screen_watch","sid":"s","cid":"c","want":true,"route":"direct_failed","relay_with":["12D3KooWAlice"],"blocked":["x"],"refused":"12D3KooWFwd"}"#;
        let env = serde_json::from_str::<MessageEnvelope>(wire).unwrap();
        let again = serde_json::to_value(&env).unwrap();
        assert!(again.get("relay_with").is_none(), "{again}");
        assert!(again.get("blocked").is_none(), "{again}");
        assert_eq!(again["refused"], "12D3KooWFwd");

        let none = r#"{"t":"vc_screen_watch","sid":"s","cid":"c","want":true}"#;
        let env = serde_json::from_str::<MessageEnvelope>(none).unwrap();
        match &env {
            MessageEnvelope::VoiceChannelScreenWatch { refused, .. } => assert!(refused.is_empty()),
            other => panic!("unexpected variant: {other:?}"),
        }
        assert!(serde_json::to_value(&env).unwrap().get("refused").is_none());
    }

    #[test]
    fn screen_assign_round_trips_and_tag_pinned() {
        let env = MessageEnvelope::VoiceChannelScreenAssign {
            sid: "s".into(), cid: "c".into(),
            origin: Box::new(StreamOrigin {
                peer: "12D3KooWSharer".into(),
                kind: "screen".into(),
                stream: "ab12cd34".into(),
            }),
            forwarder: "12D3KooWFwd".into(),
            feed_target: String::new(),
            target: None,
        };
        let json = serde_json::to_string(&env).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["t"], serde_json::json!("vc_screen_assign"));
        assert!(
            !json.contains("feed_target"),
            "an assign with no feeder delegation must keep the old wire bytes: {json}"
        );
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenAssign { origin, forwarder, .. } => {
                assert_eq!(origin.peer, "12D3KooWSharer");
                assert_eq!(origin.stream, "ab12cd34");
                assert_eq!(forwarder, "12D3KooWFwd");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        // Revert-to-direct: empty forwarder survives (plain default field).
        let json = r#"{"t":"vc_screen_assign","sid":"s","cid":"c","origin":{"peer":"p"}}"#;
        match serde_json::from_str::<MessageEnvelope>(json).unwrap() {
            MessageEnvelope::VoiceChannelScreenAssign { forwarder, feed_target, .. } => {
                assert_eq!(forwarder, "");
                assert_eq!(feed_target, "", "absent feed_target must mean no delegation");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// An ICE-restart re-offer is additive and self-describing: absent on the
    /// wire = a normal renegotiation (old client), and a normal renegotiation
    /// keeps the EXACT pre-flag bytes so nothing downstream sees a new key.
    #[test]
    fn reneg_offer_ice_restart_wire_compat() {
        match serde_json::from_str::<MessageEnvelope>(
            r#"{"t":"vc_reneg_offer","sid":"s","cid":"c","sdp":"v=0"}"#,
        )
        .unwrap()
        {
            MessageEnvelope::VoiceChannelRenegOffer { ice_restart, sdp, .. } => {
                assert!(!ice_restart, "absent ice_restart must default to false");
                assert_eq!(sdp, "v=0");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        let plain = MessageEnvelope::VoiceChannelRenegOffer {
            sid: "s".into(), cid: "c".into(), sdp: "v=0".into(),
            ice_restart: false, target: None,
        };
        let json = serde_json::to_string(&plain).unwrap();
        assert!(
            !json.contains("ice_restart"),
            "a normal reneg must keep the old wire bytes: {json}"
        );
        let restart = MessageEnvelope::VoiceChannelRenegOffer {
            sid: "s".into(), cid: "c".into(), sdp: "v=0".into(),
            ice_restart: true, target: None,
        };
        let json = serde_json::to_string(&restart).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelRenegOffer { ice_restart, .. } => {
                assert!(ice_restart);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// HOL-SEC-322: a 0.15.2 viewer still says `fwd_feed` in its watch. The watch reads
    /// as before and carries nothing of it on.
    #[test]
    fn a_0152_watch_reads_and_its_offer_to_feed_is_gone() {
        let wire = r#"{"t":"vc_screen_watch","sid":"s","cid":"c","want":true,"viewer_width":1920,"viewer_height":1080,"route":"direct","fwd_capable":true,"relay_private":false,"fwd_simulcast":true,"fwd_feed":true}"#;
        let env = serde_json::from_str::<MessageEnvelope>(wire).unwrap();
        match &env {
            MessageEnvelope::VoiceChannelScreenWatch { want, route, fwd_capable, fwd_simulcast, .. } => {
                assert!(*want && *fwd_capable && *fwd_simulcast);
                assert_eq!(route, "direct");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        assert!(!serde_json::to_string(&env).unwrap().contains("feed"));
    }

    /// What a 0.15.2 sharer asks of a branch head, and the answer it reads: the ask
    /// rides the assign, the answer its own tag.
    #[test]
    fn feed_delegation_and_state_round_trip() {
        let env = MessageEnvelope::VoiceChannelScreenAssign {
            sid: "s".into(), cid: "c".into(),
            origin: Box::new(StreamOrigin {
                peer: "12D3KooWSharer".into(),
                kind: "screen".into(),
                stream: "ab12cd34".into(),
            }),
            forwarder: "12D3KooWHead".into(),
            feed_target: "12D3KooWVps".into(),
            target: None,
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenAssign { forwarder, feed_target, .. } => {
                assert_eq!(forwarder, "12D3KooWHead");
                assert_eq!(feed_target, "12D3KooWVps");
            }
            other => panic!("unexpected variant: {other:?}"),
        }

        let env = MessageEnvelope::VoiceChannelScreenFeedState {
            sid: "s".into(), cid: "c".into(),
            origin: Box::new(StreamOrigin {
                peer: "12D3KooWSharer".into(),
                kind: "screen".into(),
                stream: "ab12cd34".into(),
            }),
            forwarder: "12D3KooWVps".into(),
            up: true,
            target: None,
        };
        let json = serde_json::to_string(&env).unwrap();
        let v: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(v["t"], serde_json::json!("vc_screen_feed_state"));
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::VoiceChannelScreenFeedState { forwarder, up, origin, .. } => {
                assert_eq!(forwarder, "12D3KooWVps");
                assert!(up);
                assert_eq!(origin.stream, "ab12cd34");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
        // A minimal frame defaults to "down" — the safe direction: the owner
        // keeps supplying the far forwarder itself.
        match serde_json::from_str::<MessageEnvelope>(
            r#"{"t":"vc_screen_feed_state","sid":"s","cid":"c","origin":{"peer":"p"}}"#,
        ).unwrap() {
            MessageEnvelope::VoiceChannelScreenFeedState { up, forwarder, .. } => {
                assert!(!up, "absent up must default to down (the owner goes on supplying)");
                assert_eq!(forwarder, "");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }
}

#[cfg(test)]
mod fwd_envelope_tests {
    use super::*;

    fn origin() -> Box<StreamOrigin> {
        Box::new(StreamOrigin {
            peer: "12D3KooWSharer".into(),
            kind: "screen".into(),
            stream: "ab12cd34".into(),
        })
    }

    /// Every fwd_* wire tag pinned literally — the forwarder and clients ship
    /// on independent schedules, so a silent tag rename would strand deployed
    /// forwarders.
    #[test]
    fn fwd_tags_are_pinned() {
        let cases: Vec<(MessageEnvelope, &str)> = vec![
            (MessageEnvelope::FwdStreamRegister { origin: origin(), allowed_viewers: vec![], low_viewers: vec![], feeder: String::new() }, "fwd_stream_register"),
            (MessageEnvelope::FwdStreamAuth { origin: origin(), add: vec![], remove: vec![] }, "fwd_stream_auth"),
            (MessageEnvelope::FwdStreamUnregister { origin: origin() }, "fwd_stream_unregister"),
            (MessageEnvelope::FwdIngestOffer { origin: origin(), sdp: "v=0".into() }, "fwd_ingest_offer"),
            (MessageEnvelope::FwdIngestAnswer { origin: origin(), sdp: "v=0".into() }, "fwd_ingest_answer"),
            (MessageEnvelope::FwdAttach { origin: origin() }, "fwd_attach"),
            (MessageEnvelope::FwdDetach { origin: origin() }, "fwd_detach"),
            (MessageEnvelope::FwdEgressOffer { origin: origin(), sdp: "v=0".into() }, "fwd_egress_offer"),
            (MessageEnvelope::FwdEgressAnswer { origin: origin(), sdp: "v=0".into() }, "fwd_egress_answer"),
            (MessageEnvelope::FwdError { origin: origin(), code: "full".into(), detail: String::new() }, "fwd_error"),
        ];
        for (env, tag) in cases {
            let json = serde_json::to_string(&env).unwrap();
            let v: serde_json::Value = serde_json::from_str(&json).unwrap();
            assert_eq!(v["t"], *tag, "wrong tag on {json}");
        }
    }

    #[test]
    fn fwd_register_round_trips() {
        let env = MessageEnvelope::FwdStreamRegister {
            origin: origin(),
            allowed_viewers: vec!["12D3KooWViewerA".into(), "12D3KooWViewerB".into()],
            low_viewers: vec!["12D3KooWViewerB".into()],
            feeder: String::new(),
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::FwdStreamRegister { origin, allowed_viewers, low_viewers, .. } => {
                assert_eq!(origin.peer, "12D3KooWSharer");
                assert_eq!(origin.stream, "ab12cd34");
                assert_eq!(allowed_viewers.len(), 2);
                assert_eq!(low_viewers, vec!["12D3KooWViewerB".to_string()]);
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// The simulcast field is additive: absent on the wire = empty (old
    /// sharer), and an empty set serializes to the EXACT pre-phase-3 bytes so
    /// deployed forwarders and clients never see an unknown key.
    #[test]
    fn fwd_register_low_viewers_wire_compat() {
        match serde_json::from_str::<MessageEnvelope>(
            r#"{"t":"fwd_stream_register","origin":{"peer":"p"},"allowed_viewers":["a"]}"#,
        ) {
            Ok(MessageEnvelope::FwdStreamRegister { low_viewers, .. }) => {
                assert!(low_viewers.is_empty());
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
        let env = MessageEnvelope::FwdStreamRegister {
            origin: origin(),
            allowed_viewers: vec!["a".into()],
            low_viewers: vec![],
            feeder: String::new(),
        };
        let json = serde_json::to_string(&env).unwrap();
        assert!(
            !json.contains("low_viewers"),
            "empty low set must not appear on the wire: {json}"
        );
    }

    /// Feeder election is additive the same way: absent = nobody delegated,
    /// and an unelected stream serializes to the EXACT pre-feeder bytes, so a
    /// deployed forwarder never sees an unknown key.
    #[test]
    fn fwd_register_feeder_wire_compat() {
        match serde_json::from_str::<MessageEnvelope>(
            r#"{"t":"fwd_stream_register","origin":{"peer":"p"},"allowed_viewers":["a"]}"#,
        ) {
            Ok(MessageEnvelope::FwdStreamRegister { feeder, .. }) => {
                assert!(feeder.is_empty(), "absent feeder must default to nobody");
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
        let env = MessageEnvelope::FwdStreamRegister {
            origin: origin(),
            allowed_viewers: vec!["a".into()],
            low_viewers: vec![],
            feeder: String::new(),
        };
        let json = serde_json::to_string(&env).unwrap();
        assert!(
            !json.contains("feeder"),
            "an unelected stream must not carry the key: {json}"
        );

        // And when elected it round-trips.
        let env = MessageEnvelope::FwdStreamRegister {
            origin: origin(),
            allowed_viewers: vec!["a".into()],
            low_viewers: vec![],
            feeder: "12D3KooWBranchHead".into(),
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::FwdStreamRegister { feeder, .. } => {
                assert_eq!(feeder, "12D3KooWBranchHead");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    #[test]
    fn fwd_error_round_trips() {
        let env = MessageEnvelope::FwdError {
            origin: origin(),
            code: "not_authorized".into(),
            detail: "viewer not on allowlist".into(),
        };
        let json = serde_json::to_string(&env).unwrap();
        match serde_json::from_str::<MessageEnvelope>(&json).unwrap() {
            MessageEnvelope::FwdError { code, detail, .. } => {
                assert_eq!(code, "not_authorized");
                assert_eq!(detail, "viewer not on allowlist");
            }
            other => panic!("unexpected variant: {other:?}"),
        }
    }

    /// A minimal frame with every field absent still parses (all
    /// `#[serde(default)]`) — an older/newer counterpart can always drop
    /// fields it doesn't know.
    #[test]
    fn fwd_absent_fields_default() {
        match serde_json::from_str::<MessageEnvelope>(r#"{"t":"fwd_attach"}"#) {
            Ok(MessageEnvelope::FwdAttach { origin }) => {
                assert_eq!(origin.peer, "");
                assert_eq!(origin.kind, "");
                assert_eq!(origin.stream, "");
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
        match serde_json::from_str::<MessageEnvelope>(r#"{"t":"fwd_stream_auth","origin":{"peer":"p"}}"#) {
            Ok(MessageEnvelope::FwdStreamAuth { origin, add, remove }) => {
                assert_eq!(origin.peer, "p");
                assert!(add.is_empty());
                assert!(remove.is_empty());
            }
            other => panic!("unexpected parse result: {other:?}"),
        }
    }

    /// fwd envelopes are Olm-direct only — none may claim a broadcast target.
    #[test]
    fn fwd_envelopes_have_no_target() {
        let envs = [
            MessageEnvelope::FwdStreamRegister { origin: origin(), allowed_viewers: vec![], low_viewers: vec![], feeder: String::new() },
            MessageEnvelope::FwdIngestOffer { origin: origin(), sdp: "v=0".into() },
            MessageEnvelope::FwdEgressOffer { origin: origin(), sdp: "v=0".into() },
            MessageEnvelope::FwdError { origin: origin(), code: "full".into(), detail: String::new() },
        ];
        for env in envs {
            assert!(env.target().is_none(), "fwd envelope unexpectedly targetable");
        }
    }
}

#[cfg(test)]
mod standing_wire_tests {
    use super::*;
    use crate::node::standing::KpOutcome;

    /// What a 0.12.2 decoder of the probe reads: no new fields, unknown ones ignored.
    #[derive(serde::Deserialize)]
    #[serde(tag = "type")]
    enum OldProbe {
        #[serde(rename = "mls_epoch_probe")]
        Probe { server_id: String, epoch: u64 },
    }

    /// Units 5 and 11: a probe without the new fields is a required probe with the gate
    /// off; both fields pin; a 0.12.2-shaped decoder still reads the frame.
    #[test]
    fn the_epoch_probe_fields_default_off_and_old_decoders_read_them() {
        let bare = r#"{"type":"mls_epoch_probe","server_id":"s","epoch":3}"#;
        match serde_json::from_str::<HavenMessage>(bare).unwrap() {
            HavenMessage::MlsEpochProbe { answer, standing, .. } => assert!(!answer && !standing),
            other => panic!("{other:?}"),
        }
        let echo = HavenMessage::MlsEpochProbe {
            server_id: "s".into(),
            channel_id: None,
            epoch: 3,
            epoch_auth: None,
            answer: true,
            standing: true,
        };
        let json = serde_json::to_string(&echo).unwrap();
        assert_eq!(json, r#"{"type":"mls_epoch_probe","server_id":"s","epoch":3,"answer":true,"standing":true}"#);
        let OldProbe::Probe { server_id, epoch } = serde_json::from_str::<OldProbe>(&json).unwrap();
        assert_eq!((server_id.as_str(), epoch), ("s", 3));
        assert_eq!(echo.lane(), Lane::Relay, "the bit rides the relay lane (documented, L5)");
    }

    /// Unit 12: the ack's wire pin, its lane and that it is never buffered.
    #[test]
    fn the_key_package_ack_pins_its_wire_lane_and_liveness() {
        let ack = HavenMessage::MlsKeyPackageAck {
            server_id: "s".into(),
            channel_id: Some("c".into()),
            package: "00ff".into(),
            outcome: KpOutcome::Forwarded,
            via: Some("m".into()),
        };
        assert_eq!(
            serde_json::to_string(&ack).unwrap(),
            r#"{"type":"mls_kp_ack","server_id":"s","channel_id":"c","package":"00ff","outcome":"forwarded","via":"m"}"#,
        );
        assert_eq!(ack.lane(), Lane::Carried);
        assert!(ack.live_only());
        match serde_json::from_str::<HavenMessage>(r#"{"type":"mls_kp_ack","server_id":"s"}"#).unwrap() {
            HavenMessage::MlsKeyPackageAck { package, outcome, channel_id, via, .. } => {
                assert!(package.is_empty() && outcome == KpOutcome::Cannot && channel_id.is_none() && via.is_none());
            }
            other => panic!("{other:?}"),
        }
        for (o, s) in [(KpOutcome::Commit, "commit"), (KpOutcome::Cannot, "cannot")] {
            assert_eq!(serde_json::to_string(&o).unwrap(), format!("\"{s}\""));
        }
    }

    /// A move that arrives late is no move (#109), and the relay reads none.
    #[test]
    fn vmove_a_request_rides_olm_and_only_live() {
        let msg = HavenMessage::VoiceMove { server_id: "s".into(), from: "a".into(), to: "b".into() };
        assert_eq!(msg.lane(), Lane::Carried);
        assert!(msg.live_only());
        assert!(MessageEnvelope::Carried { msg: Box::new(msg), at_ms: 0 }.live_only());
    }

    /// Whoever reads a KeyPackage can seat its device in a group of their own (R6), so
    /// every frame that carries one, or answers one, rides Olm; the request names none.
    #[test]
    fn key_packages_their_forwards_and_acks_ride_olm_only() {
        let kp = HavenMessage::MlsKeyPackage { server_id: "s".into(), key_package: "AAAA".into(), channel_id: None };
        let forward = HavenMessage::MlsKeyPackageForward { server_id: "s".into(), key_package: "AAAA".into(), channel_id: Some("c".into()) };
        let ack = HavenMessage::MlsKeyPackageAck { server_id: "s".into(), channel_id: None, package: "00".into(), outcome: KpOutcome::Commit, via: None };
        for msg in [&kp, &forward, &ack] {
            assert_eq!(msg.lane(), Lane::Carried, "{} rides Olm", msg.wire_kind());
            assert!(msg.live_only(), "{} is acted on only while fresh", msg.wire_kind());
            let carried = MessageEnvelope::Carried { msg: Box::new(msg.clone()), at_ms: 0 };
            assert!(carried.live_only(), "and so is its carried envelope");
        }
        let request = HavenMessage::MlsKeyPackageRequest { server_id: "s".into(), channel_id: None, view: None };
        assert_eq!(request.lane(), Lane::Relay, "a request carries no package");
    }
}

#[cfg(test)]
mod instant_ago_tests {
    use super::{earlier_by, Since};
    use std::time::{Duration, Instant};

    /// A clock that started less than `by` ago (Windows counts `Instant` from boot)
    /// still gives an earlier instant, never `t` itself: a "due long ago" mark must
    /// not turn into "due now" on a freshly booted machine.
    #[test]
    fn an_age_past_the_clocks_origin_still_moves_back() {
        std::thread::sleep(Duration::from_millis(2));
        let now = Instant::now();
        let back = earlier_by(now, Duration::MAX);
        assert!(back < now, "the instant did not move back at all");
        assert_eq!(earlier_by(now, Duration::from_secs(1)), now - Duration::from_secs(1));
        assert_eq!(earlier_by(now, Duration::ZERO), now);
    }

    /// "Due now" reads as every wait spent and sorts first, whenever the clock started.
    #[test]
    fn long_ago_is_past_every_wait_on_a_machine_up_for_a_second() {
        let _boot = super::booted_moments_ago(Duration::from_secs(1));
        let now = Instant::now();
        assert_eq!(Since::LongAgo.elapsed_at(now), Duration::MAX);
        assert!(Since::LongAgo.elapsed() >= Duration::from_secs(3600));
        assert!(Since::LongAgo < Since::At(now) && Since::At(now) < Since::now());
        assert_eq!(Since::At(now).elapsed_at(now), Duration::ZERO);
        let later = Since::At(now + Duration::from_secs(5));
        assert_eq!(later.elapsed_at(now), Duration::ZERO, "a mark ahead of the clock is no wait spent");
        assert!(earlier_by(now, Duration::from_secs(3600)) > now - Duration::from_secs(2), "the clock reaches no further back");
    }
}
