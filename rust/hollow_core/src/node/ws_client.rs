//! WebSocket client for the Hollow relay room router.
//!
//! One persistent WSS connection carries every room. Against a relay that offers it, a
//! session outlives the socket (RESUMABLE_SESSIONS_PLAN.md section 9, the rules in
//! `relay_session`): both sides count and ack stream frames, a dropped socket resumes
//! without a single rejoin, and a heartbeat with a deadline finds a dead path in seconds.

use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::net::{IpAddr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use futures_util::stream::{SplitSink, SplitStream};
use futures_util::{SinkExt, StreamExt};
use serde::{Deserialize, Serialize};
use tokio::sync::{mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::protocol::frame::coding::CloseCode;
use tokio_tungstenite::tungstenite::protocol::CloseFrame;
use tokio_tungstenite::tungstenite::Message;

use base64::Engine;

use super::relay_pace;
use super::relay_session::{
    self, Ask, AuthReply, Backoff, Class, Clocks, Entry, Established, Flag, Frame, Inbound, Liveness, Note, Outbound,
    Queued, Timing,
};

/// Max time for ONE socket write before the connection is declared wedged.
///
/// The liveness deadline cannot catch a peer whose KERNEL stays alive but whose
/// application stops reading: it ACKs with a zero TCP window, an in-flight
/// `SinkExt::send` pends FOREVER with no error, and while that await is pending
/// `tokio::select!` polls no other arm, so the liveness check can never run.
/// 30s because the largest frame, a 256 KB stream chunk, reaches the OS buffer
/// well inside it even on a dreadful uplink.
const WRITE_TIMEOUT: Duration = Duration::from_secs(30);

/// A goodbye (`end`, a close frame and its reply) is a courtesy: never worth a long wait.
const GOODBYE_WRITE_TIMEOUT: Duration = Duration::from_secs(2);

/// The kernel gives up on unacknowledged data after this long (Linux, Android) instead
/// of hiding a dead path behind 15 to 30 minutes of retransmits.
#[cfg(any(target_os = "linux", target_os = "android"))]
const TCP_USER_TIMEOUT: Duration = Duration::from_secs(20);

/// Queue entries written per loop turn, so reads and acks interleave with a long flush.
const PUMP_BATCH: usize = 64;

/// How long `suspend()` waits for every client to close.
const SUSPEND_MAX: Duration = Duration::from_secs(5);

/// The signature that ends a `frame_auth` seal ahead of its body.
const SEAL_SIG_LEN: usize = 64;

/// How far the relay clock offset moves before the node hears it again.
const CLOCK_TELL_STEP_MS: u64 = 2_000;

/// An offset past this is logged: the relay judges some of our stamps by its clock.
const CLOCK_LOG_ABOVE_MS: u64 = 60_000;

// -- Public types --

/// One signal parked on the relay's kill list: who deposited it, and its stamp.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KillSignalId {
    pub issuer: String,
    pub issued_at_ms: i64,
}

/// The `kill_ack` frame: the one signal turned away, or (`None`, after a wipe) all.
pub(crate) fn kill_ack_frame(signal: Option<&KillSignalId>) -> serde_json::Value {
    match signal {
        Some(s) => serde_json::json!({ "type": "kill_ack", "issuer": s.issuer, "issued_at_ms": s.issued_at_ms }),
        None => serde_json::json!({ "type": "kill_ack" }),
    }
}

/// The `topic_catchup` frame. `end` rides only when asked: a relay from before the
/// marker ignores it, and a request without it is byte for byte the old one.
pub(crate) fn topic_catchup_frame(room: &str, channel: &str, max_age_secs: i64, end: bool) -> serde_json::Value {
    let mut msg = serde_json::json!({
        "type": "topic_catchup",
        "room": room,
        "channel": channel,
        "max_age_secs": max_age_secs,
    });
    if end {
        msg["end"] = serde_json::Value::Bool(true);
    }
    msg
}

/// Commands sent from the swarm to the WebSocket client.
#[derive(Debug, Clone)]
pub enum WsCommand {
    JoinRoom { room_code: String },
    /// Join OUR OWN `inbox:{master}` room carrying an ownership PROOF, so the
    /// relay also replays the master-keyed mailbox (async friending): a request
    /// for an offline stranger is addressed to their MASTER, which no socket
    /// authenticates as. `proof` is our master-signed device list, and the relay
    /// checks the signature, the pubkey-to-master derivation, that OUR device is
    /// an un-revoked member of it, and that the room really is that master's.
    /// Someone ELSE's inbox is a plain `JoinRoom`.
    /// Join our own `inbox:` room showing our roster, from which the relay decides
    /// whether this device is one of the identity's (design ID-1R).
    JoinInbox { room_code: String, roster: crate::identity::roster::Roster },
    /// The newest door we hold for a server's room (`None` = none any more). Joins of
    /// that room prove it to the relay from now on; a joined room proves it at once.
    SetDoor { room_code: String, door: Option<DoorSecret> },
    /// The node's upper bound on a room's devices, which presence alone undercounts (hidden,
    /// held and fetch receivers are never listed): what the pacer prices a frame into it
    /// for (relay_pace). Never reaches the relay.
    RoomBound { room_code: String, devices: u32 },
    /// The node holds no server for the room any more: it is priced as unknown again until
    /// the node bounds it anew. Never reaches the relay.
    RoomUnbound { room_code: String },
    LeaveRoom { room_code: String },
    /// Broadcast an encrypted message to all peers in a room.
    SendToRoom { room_code: String, data: Vec<u8> },
    /// Send directly to a specific peer in a room (for shard transfers). `quiet`: a
    /// live-only frame whose parked copy would be dropped unread, so it goes as 0x0B on a
    /// relay that takes it (never parked for an away device, never a push wake).
    SendDirect { room_code: String, target_peer: String, data: Vec<u8>, quiet: bool },
    /// Send directly to a peer, flagged as carrying an inlined image. Identical
    /// to SendDirect except for a 0x08 frame, so the relay applies the image cap
    /// (3 per peer) to its offline buffer instead of the text cap.
    SendDirectImage { room_code: String, target_peer: String, data: Vec<u8> },
    /// Send binary data directly to a specific peer (for file/shard streaming).
    /// `credit` holds the chunk's share of its stream's queue budget until it is written.
    SendBinaryDirect { room_code: String, target_peer: String, data: Vec<u8>, credit: super::ws_stream_transfer::StreamCredit },
    /// Deliver `json` (a `MessageEnvelope`) to one device inside its Olm session.
    /// Never reaches the relay: the sealing stage hands it back to the node, which
    /// owns the sessions (`olm_lane`); `ticket` names it in the node loop's book of
    /// waiting carries.
    Carry { device: String, room: Option<String>, json: String, no_session: super::olm_lane::NoSession, ticket: Option<u64> },
    /// An Olm `frame` to `device` that may leave only once the session save it waits on
    /// is on disk (AR-30). Never reaches the relay: the sealing stage waits for the save
    /// and sends the frame, or keeps it back and hands `plaintext` to the node's resend
    /// queue (`olm_lane::released`).
    AfterSave { saved: crate::crypto::SessionSaved, frame: Box<WsCommand>, device: String, plaintext: String },
    /// An MLS `frame` that may leave only once the save of the group state that
    /// encrypted it is on disk; dropped when the save does not land (`olm_lane::released`).
    AfterMlsSave { saved: crate::crypto::MlsSaved, frame: Box<WsCommand> },
    /// The sealing stage asks the node for a whole MLS save taken after save number
    /// `after`, which an `AfterMlsSave` frame waited on and which did not land; any
    /// later save covers the frame. Never reaches the relay.
    MlsSaveAgain { after: u64 },
    /// Queued right behind an answer of ours and writes nothing: dropping it tells the node
    /// the answer is off the queue (`frame_budget`).
    AnswerWritten(Arc<super::frame_budget::AnswerShare>),
    /// Subscribe to specific channel topics in a room (reduces fan-out).
    Subscribe { room_code: String, topics: Vec<String> },
    /// Broadcast to peers subscribed to a specific topic in a room.
    SendToRoomTopic { room_code: String, topic: String, data: Vec<u8> },
    /// Ask the relay which peers/rooms are actually alive.
    CheckPeers { peers: Vec<String>, rooms: Vec<String> },
    /// Ask the relay for the peers currently connected to a room, over the live
    /// WS connection (replaces the HTTP /bootstrap poll — no fresh TLS handshake).
    DiscoverPeers { room_code: String },
    /// Ask the relay for the statements it holds for `master`, whose `device` we see in
    /// `room_code` (design ROSTER-CHECK); `n` names the ask in the answer.
    RosterCheck { room_code: String, master: String, device: String, n: String },
    /// Ask the relay for time-limited TURN credentials over the authenticated WS
    /// connection, so retries ride the normal reconnect machinery.
    GetTurnCredentials,
    /// Ask the relay which media forwarder it advertises. Authed WS only, re-sent
    /// on every reconnect; the id is static config, so no refresh timer.
    GetMediaForwarder,
    /// Claim a temporary nickname on the relay (RAM only). `master` is our MASTER
    /// identity, handed back on resolve so a stranger's friend request targets
    /// `inbox:{master}`, not our WS-auth DEVICE id whose inbox nobody joins.
    ClaimNickname { nickname: String, master: String, claim: super::nick_claim::NickClaim },
    /// Release the currently claimed nickname.
    ReleaseNickname,
    /// Resolve a nickname to a peer_id via the relay.
    ResolveNickname { nickname: String },
    /// Claim a multi-device link code on the relay (RAM only, 5-min TTL).
    ClaimLinkCode { code: String },
    /// Release the currently claimed link code.
    ReleaseLinkCode,
    /// Resolve a link code to a peer_id via the relay (consumed on resolve).
    ResolveLinkCode { code: String },
    /// Register FCM/APNs push token with the relay for offline notifications.
    RegisterPushToken { token: String, platform: String },
    /// Register per-server channel push preferences with the relay (RAM only).
    /// `prefs_json` = {"<server_room>": {"level": "all|mentions|nothing",
    /// "channels": {"<channel_id>": ...}}}. The relay checks these BEFORE firing
    /// a push, because an iOS alert push cannot be suppressed after delivery.
    SetPushPrefs { prefs_json: String, sib_local: bool, sib_view: Option<(i64, i64)> },
    /// Silence the channel wakes of `servers` on our identity's other devices (relay
    /// `sib_mute.h`); a computer sends it after its inbox join, `[]` when its phones show
    /// age-restricted servers.
    MuteSiblings { master: String, at: i64, set_at: i64, servers: Vec<String> },
    /// [`WsEvent::Flushed`] once the relay has written us everything it wrote before
    /// reading this (a heartbeat in queue order); nothing on a socket without sessions.
    Flush,
    /// Targeted channel-message frame for an OFFLINE server member (0x09). The
    /// relay buffers `data` for replay to the member's background fetch node and
    /// fires a channel push filtered by that member's prefs and `mention`. Empty
    /// `data` = push trigger only, nothing to buffer.
    SendChannelDirect {
        room_code: String,
        target_peer: String,
        channel_id: String,
        mention: bool,
        data: Vec<u8>,
    },
    /// Register the opt-in offline-delivery setting with the relay. A RAM-side
    /// registry like push prefs, replayed automatically on every reconnect.
    /// Enabled = a bigger DM text/FileHeader window at the given retention.
    SetOfflineBuffer { enabled: bool, retention_secs: i64 },
    /// Register/refresh per-channel topic ring buffers for a server room whose
    /// owner enabled relay catch-up (`clear` = owner turned it off). Must be
    /// sent AFTER joining the room; re-sent once per connection by the swarm.
    /// `auth` signs it with the server's newest join-lock change key (`ring_auth`);
    /// without it the relay only keeps existing rings from idling out.
    SetTopicBuffer {
        room_code: String,
        channels: Vec<String>,
        retention_secs: i64,
        clear: bool,
        auth: Option<super::ring_auth::RingAuth>,
    },
    /// Ask the relay to replay one channel's buffered ring; the frames arrive as
    /// normal topic messages and ride the standard verify/dedup/merge path.
    /// `max_age_secs` > 0 replays only frames younger than that (the client
    /// passes its watermark age plus lookback, because MLS cannot decrypt
    /// consumed generations). 0 = everything still in retention. `end` asks the
    /// relay to mark the end of the replay ([`WsEvent::TopicCatchupDone`]).
    TopicCatchup { room_code: String, channel_id: String, max_age_secs: i64, end: bool },
    /// Park a destruction order for devices that are NOT connected. `blob` is
    /// opaque to the relay (base64 of the signed payload), capped at 2 KB, at most
    /// 16 targets per deposit. The relay hands it over on the target's next auth
    /// and keeps it until that device acks.
    KillDeposit { targets: Vec<String>, issued_at_ms: i64, blob: String },
    /// Delete OUR OWN parked entry. Sent after a wipe and after a PERMANENT
    /// rejection: without it the relay re-sends on every auth for a year.
    /// `signal` names the one turned away, so junk never takes a genuine order
    /// sharing its stamp with it; `None` clears them all.
    KillAck { signal: Option<KillSignalId> },
    /// Drop this device's push token from the relay (wipe step 5). No reply.
    UnregisterPushToken,
    /// Ask the relay for the join lock chains of these servers, as (server id, owner
    /// id or empty). One `LockChain` answers each.
    LockGet { locks: Vec<(String, String)> },
    /// Offer the relay a join lock chain (or its next links) for a server. Answered
    /// by a `LockChain` naming whether the relay took it.
    LockPut { server: String, owner: String, links: Vec<super::join_lock::LockLink> },
    /// File a user report with the relay. One-shot: never replayed by a fresh
    /// session (the relay also dedups per (reporter, target, category) via hashed keys).
    ReportUser { target: String, category: String },
    /// The node confirms the relay's refusal of `room` (one of its servers or meetings):
    /// leave it everywhere and write nothing more for it. Never reaches the relay.
    RefuseRoom { room: String },
    /// Forget this relay's refusal of `room` (every refusal, our login's included, for
    /// `None`) so the next join asks it again. Never reaches the relay.
    RetryDenied { room: Option<String> },
}

/// Events received from the WebSocket relay, forwarded to the swarm.
#[derive(Debug, Clone)]
pub enum WsEvent {
    /// A fresh session: the first connect, after `SessionLost`, or every connect to a
    /// relay without sessions. Rooms are joined from here.
    Connected,
    /// The socket is gone but the relay holds our session: nothing is lost and sends
    /// keep queueing. `Resumed` or `SessionLost` follows.
    Suspended,
    /// The relay resumed our session on a new socket without a single rejoin. `gap`:
    /// frames fell out of its ring while we were away, so the catch-ups run.
    Resumed { gap: bool },
    /// The relay refused or forgot our session, or there never was one: purge and
    /// rebuild from the next `Connected`.
    SessionLost,
    /// A connect attempt is starting. `reconnecting` is true for every attempt after
    /// the very first.
    Connecting { reconnecting: bool },
    PeerJoined { room: String, peer_id: String },
    PeerLeft { room: String, peer_id: String },
    /// WE left a room, emitted locally when the Leave frame goes out (the relay
    /// never echoes our own leave). The swarm MUST purge its `ws_room_peers` for
    /// the room: no more PeerLeft/RoomMembers arrive for a room we are not in, so
    /// the frozen list stays forever and `ws_room_for_peer`'s first match can
    /// route targeted sends into it, which the relay then drops.
    LeftRoom { room: String },
    /// Whether the relay shows us the room: false only in a door-locked server room
    /// whose newest door it does not count us as holding. Sent right before the
    /// `RoomMembers` it came with.
    DoorStatus { room: String, proved: bool },
    RoomMembers { room: String, peers: Vec<String> },
    /// The relay replayed all it holds of a ring we asked for with `end`, every
    /// frame of it ahead of this event.
    TopicCatchupDone { room: String, channel: String },
    /// The answer to a [`WsCommand::Flush`]: every frame the relay wrote before it came
    /// ahead of this event.
    Flushed,
    /// Encrypted message from another peer, routed through a room; `topic` = the topic of
    /// a topic frame, as the relay names it.
    Message { room: String, from: String, topic: Option<String>, data: Vec<u8> },
    /// Direct message from a specific peer (shard transfers, etc.)
    DirectMessage { room: String, from: String, data: Vec<u8> },
    /// Binary data from a specific peer (file/shard streaming chunks).
    BinaryDirect { room: String, from: String, data: Vec<u8> },
    /// The relay judged our access key: one of [`LicenseRefusal`]'s codes (a busy key keeps
    /// retrying, the others stop the client), or [`LICENSE_KEY_NOT_FULL`] once a busy key
    /// no longer is what turns us away.
    LicenseError { reason: String },
    /// The relay will not carry this server or meeting room (its operator's denylist),
    /// spelled as we joined it. Nothing changes until the node, which alone knows its
    /// servers from a DM room of the same shape, answers [`WsCommand::RefuseRoom`].
    RoomDenied { room: String },
    /// The relay refuses our login, or connections from our network: no reconnect until
    /// the quiet retry or the person asks again.
    RelayDenied { kind: RelayDenial },
    /// Room budget update — current count and server-side cap.
    RoomBudgetUpdate { joined: u32, limit: u32 },
    /// The relay's clock minus ours, in ms ([`super::relay_clock`]), when it moved;
    /// `None` once a relay stops telling its time.
    ClockOffset { offset_ms: Option<i64> },
    /// Server rejected a room join (cap hit).
    RoomCapHit { room: String },
    /// Response to CheckPeers — which peers/rooms are actually alive.
    PeerStatus { online: Vec<String>, active_rooms: Vec<String> },
    /// What this socket was told of a room still differs from what the relay would list
    /// to it after a second look ([`super::presence_audit`]): the node re-joins it.
    PresenceDrift { room: String },
    /// Response to GetTurnCredentials — time-limited TURN credentials.
    TurnCredentials { username: String, password: String, ttl: u64, uris: Vec<String> },
    /// Response to GetMediaForwarder — the relay's advertised media forwarder.
    MediaForwarderInfo { peer_id: String, online: bool },
    /// Temporary nickname successfully claimed.
    NicknameClaimed { nickname: String },
    /// Temporary nickname released.
    NicknameReleased,
    /// Nickname operation error (claim failed or resolve failed).
    NicknameError { error: String, nickname: String },
    /// Nickname resolved to a peer_id. `master_id` is the claimer's MASTER, and
    /// `claim` its signature for this nickname and device; unchecked here.
    NicknameResolved { nickname: String, peer_id: String, master_id: String, claim: super::nick_claim::NickClaim },
    /// Multi-device link code successfully claimed.
    LinkCodeClaimed { code: String },
    /// Multi-device link code released.
    LinkCodeReleased,
    /// Link code operation error (claim failed or resolve failed).
    LinkCodeError { error: String, code: String },
    /// Link code resolved to the populated sibling's peer_id.
    LinkCodeResolved { code: String, peer_id: String },
    /// The relay took one of our reports: `report_acks` matches it (both empty = an
    /// older relay's bare ack).
    ReportAck { target: String, category: String },
    /// A destruction order the relay parked for this device, handed over right
    /// after auth. Opaque here: the swarm verifies it against OUR master.
    KillSignal { blob: String, signal: KillSignalId },
    /// The join lock chain the relay holds for a server (empty when none). `put` is
    /// set on the answer to our own `LockPut`: whether its newest lock is now the
    /// relay's. Unverified here: whoever reads it checks it back to the owner.
    LockChain { server: String, links: Vec<super::join_lock::LockLink>, put: Option<bool> },
    /// Whether this relay answers `RosterCheck`: said on every login and resume.
    RelayRosterCheck { answers: bool },
    /// The relay's client floor (`relay_session::version_rank`), told on every login and resume
    /// after any `SessionLost` and before its `Connected` or `Resumed`; `None` = unknown.
    RelayFloor { floor: Option<u64> },
    /// The relay's answer to a `RosterCheck`: its held statements, unverified, or none.
    RosterChecked { room: String, master: String, device: String, n: String, roster: Option<serde_json::Value> },
}

impl WsEvent {
    /// Variant name only — for the swarm-loop stall sentinel. Never exposes
    /// payload (no rooms/peers/content in sentinel lines).
    pub(crate) fn kind(&self) -> &'static str {
        match self {
            Self::Connected => "Connected",
            Self::Suspended => "Suspended",
            Self::Resumed { .. } => "Resumed",
            Self::SessionLost => "SessionLost",
            Self::Connecting { .. } => "Connecting",
            Self::PeerJoined { .. } => "PeerJoined",
            Self::PeerLeft { .. } => "PeerLeft",
            Self::LeftRoom { .. } => "LeftRoom",
            Self::DoorStatus { .. } => "DoorStatus",
            Self::RoomMembers { .. } => "RoomMembers",
            Self::TopicCatchupDone { .. } => "TopicCatchupDone",
            Self::Flushed => "Flushed",
            Self::Message { .. } => "Message",
            Self::DirectMessage { .. } => "DirectMessage",
            Self::BinaryDirect { .. } => "BinaryDirect",
            Self::LicenseError { .. } => "LicenseError",
            Self::RoomDenied { .. } => "RoomDenied",
            Self::RelayDenied { .. } => "RelayDenied",
            Self::RoomBudgetUpdate { .. } => "RoomBudgetUpdate",
            Self::ClockOffset { .. } => "ClockOffset",
            Self::RoomCapHit { .. } => "RoomCapHit",
            Self::PeerStatus { .. } => "PeerStatus",
            Self::PresenceDrift { .. } => "PresenceDrift",
            Self::TurnCredentials { .. } => "TurnCredentials",
            Self::MediaForwarderInfo { .. } => "MediaForwarderInfo",
            Self::NicknameClaimed { .. } => "NicknameClaimed",
            Self::NicknameReleased => "NicknameReleased",
            Self::NicknameError { .. } => "NicknameError",
            Self::NicknameResolved { .. } => "NicknameResolved",
            Self::LinkCodeClaimed { .. } => "LinkCodeClaimed",
            Self::LinkCodeReleased => "LinkCodeReleased",
            Self::LinkCodeError { .. } => "LinkCodeError",
            Self::LinkCodeResolved { .. } => "LinkCodeResolved",
            Self::ReportAck { .. } => "ReportAck",
            Self::KillSignal { .. } => "KillSignal",
            Self::LockChain { .. } => "LockChain",
            Self::RelayRosterCheck { .. } => "RelayRosterCheck",
            Self::RelayFloor { .. } => "RelayFloor",
            Self::RosterChecked { .. } => "RosterChecked",
        }
    }
}

// -- Wire protocol --

fn is_false(v: &bool) -> bool { !*v }

#[derive(Serialize)]
#[serde(tag = "type")]
#[serde(rename_all = "snake_case")]
enum ClientMsg {
    /// Asks the relay for the challenge the auth signature covers.
    AuthHello,
    Auth {
        /// 2, or 3 with `session` and `in_h` for a relay that offered sessions; the
        /// signature covers the relay's challenge, its domain and every flag
        /// ([`auth_v2_message`], [`relay_session::auth_v3_message`]).
        v: u8,
        peer_id: String,
        public_key: String,
        timestamp: u64,
        nonce: String,
        domain: String,
        signature: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        license_key: Option<String>,
        #[serde(default, skip_serializing_if = "is_false")]
        fetch: bool,
        #[serde(skip_serializing_if = "Option::is_none")]
        session: Option<String>,
        #[serde(skip_serializing_if = "Option::is_none")]
        in_h: Option<u64>,
        /// The app's version (`APP_VERSION`), which a relay since 0.16 holds against its
        /// client floor; older relays ignore it. Outside the signed bytes: the nonce is one-use
        /// and TLS carries the frame, so only this app names it, and a false claim moves
        /// nothing but its own admission.
        #[serde(skip_serializing_if = "Option::is_none")]
        app: Option<String>,
    },
    Join {
        room: String,
        /// The joiner's own roster, for an `inbox:{master}` room: the relay folds it
        /// into what it holds for the master and lets in only a member.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        inbox_roster: Option<crate::identity::roster::Roster>,
        /// For a server room: that we hold its newest door ([`door_proof`]).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        door_proof: Option<String>,
        /// 2: presence comes in batches ([`expand_presence`]); a socket's first join fixes it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pv: Option<u8>,
        /// We hold what this socket was told of the room, so the answer may be its digest alone.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        have: Option<bool>,
    },
    Leave { room: String },
}

#[derive(Deserialize)]
#[serde(tag = "type")]
#[serde(rename_all = "snake_case")]
enum ServerMsg {
    PeerJoined { room: String, peer_id: String },
    PeerLeft { room: String, peer_id: String },
    /// `proved` only in a door-locked server room. A re-join with `have` may get `digest` and
    /// `count` of the roster instead of `peers`.
    Members {
        room: String,
        #[serde(default)] peers: Vec<String>,
        #[serde(default)] proved: Option<bool>,
        #[serde(default)] digest: Option<u64>,
        #[serde(default)] count: Option<u64>,
    },
    /// Presence changes in order, "+id" or "-id", at most [`PRESENCE_BATCH_MAX`].
    Presence { room: String, #[serde(default)] ev: Vec<String> },
    TopicCatchupDone { room: String, channel: String },
    // `active_rooms` is always empty now: the relay's room-activity probe was
    // removed (it let anyone holding two peer_ids ask whether their deterministic
    // DM room was live). Defaulted so a relay dropping the field deserializes.
    PeerStatus { online: Vec<String>, #[serde(default)] active_rooms: Vec<String> },
    /// The digest and count of what this socket was told of the room, or `joined: false`.
    DiscoveredPeers {
        room: String,
        #[serde(default)] digest: Option<u64>,
        #[serde(default)] count: Option<u64>,
        #[serde(default)] joined: Option<bool>,
    },
    RosterChecked {
        #[serde(default)] room: String,
        #[serde(default)] master: String,
        #[serde(default)] device: String,
        #[serde(default)] n: String,
        #[serde(default)] roster: Option<serde_json::Value>,
    },
    TurnCredentials {
        #[serde(default)] username: String,
        #[serde(default)] password: String,
        #[serde(default)] ttl: u64,
        #[serde(default)] uris: Vec<String>,
        #[serde(default)] error: Option<String>,
    },
    MediaForwarder {
        #[serde(default)] peer_id: String,
        #[serde(default)] online: bool,
        #[serde(default)] error: Option<String>,
    },
    Error { error: String },
    NicknameClaimed { nickname: String },
    NicknameReleased,
    NicknameError { error: String, #[serde(default)] nickname: String },
    NicknameResolved {
        nickname: String,
        peer_id: String,
        #[serde(default)] master_id: String,
        #[serde(default)] master_key: String,
        #[serde(default)] ts: i64,
        #[serde(default)] sig: String,
    },
    LinkCodeClaimed { code: String },
    LinkCodeReleased,
    LinkCodeError { error: String, #[serde(default)] code: String },
    LinkCodeResolved { code: String, peer_id: String },
    /// The relay took a report; it names it back (empty from a relay before 0.14.4).
    ReportAck { #[serde(default)] target: String, #[serde(default)] category: String },
    KillSignal { #[serde(default)] blob: String, #[serde(default)] issued_at_ms: i64, #[serde(default)] issuer: String },
    KillDeposited { #[serde(default)] stored: u32 },
    LockChain {
        server: String,
        #[serde(default)] links: Vec<super::join_lock::LockLink>,
        #[serde(default)] put: Option<bool>,
    },
    /// The relay will not carry this room: the answer to a join or a lock read or write
    /// of it, and the notice to every member when the operator adds it.
    RoomDenied { room: String },
    /// The relay's count of our stream frames, answering a heartbeat, and its clock.
    HbAck { h: u64, #[serde(default)] now: Option<serde_json::Value> },
    Ack { h: u64 },
    /// The relay is about to restart: resume after this long. With `breaker`, its circuit
    /// breaker paused this session: no socket before then, however long.
    Reconnect { #[serde(default)] after_ms: u64, #[serde(default)] breaker: bool },
}

/// A server's door secret on its way to the socket that proves it; never printed.
#[derive(Clone)]
pub struct DoorSecret(pub zeroize::Zeroizing<[u8; 32]>);

impl std::fmt::Debug for DoorSecret {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("DoorSecret(..)")
    }
}

/// What door proofs on one socket are made for: the relay's challenge and domain, our
/// id there, and the relay's door key (none from a relay without door rooms).
#[derive(Clone, Default)]
pub(crate) struct RelaySession {
    pub domain: String,
    pub nonce: String,
    pub peer_id: String,
    pub door_key: String,
}

/// The bytes a door proof's HMAC covers; pinned against the relay's
/// `door_room::proof_message` (relay-uws/test/test_door_room.cpp).
pub(crate) fn door_proof_message(session: &RelaySession, room: &str, door: &str) -> String {
    format!(
        "hollow-door1\n{}\n{}\n{}\n{room}\n{door}\n{}",
        session.domain, session.nonce, session.peer_id, session.door_key
    )
}

/// Proof that we hold `door` (a server's newest door secret) for this socket in
/// `room`: HMAC-SHA256 under the X25519 secret it shares with the relay's door key.
/// `None` without a relay key, or for a low-order one.
pub(crate) fn door_proof(session: &RelaySession, room: &str, door: &[u8; 32]) -> Option<String> {
    use hmac::Mac;
    let relay = super::sealed_box::key_from_text(&session.door_key)?;
    let shared = x25519_dalek::StaticSecret::from(*door).diffie_hellman(&x25519_dalek::PublicKey::from(relay));
    if !shared.was_contributory() {
        return None;
    }
    let door_text = super::sealed_box::key_to_text(&super::sealed_box::public_of(door));
    let mut mac = hmac::Hmac::<sha2::Sha256>::new_from_slice(shared.as_bytes()).ok()?;
    mac.update(door_proof_message(session, room, &door_text).as_bytes());
    Some(base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(mac.finalize().into_bytes()))
}

// -- Real-time sessions and the FFI controls --

const ROOM_BUDGET_LIMIT: u32 = 2000;

/// Whether a real-time session (a DM call, a voice channel, a conference) is
/// live right now. Set from Dart when one starts, cleared when the last ends.
///
/// The reconnect policy has to know. Exponential backoff exists so a fleet does
/// not hammer a relay that is down, which is sound while the app is idle. It is
/// exactly wrong during a call, because a call has a DEADLINE: recovering a
/// lapsed media link needs an ICE restart, the offer carrying it rides this
/// socket, and the hold-open window is tens of seconds, so a ladder already at
/// 30 seconds leaves the socket asleep long after the network is back. The
/// policy is conditional rather than capped: normal backoff when idle, a steady
/// `Timing::realtime_retry` while a call is live.
static REALTIME_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Set from the FFI when a call / voice channel / conference starts or ends.
pub fn set_realtime_active(active: bool) {
    REALTIME_ACTIVE.store(active, Ordering::Relaxed);
    tell_all(|| Control::Realtime);
}

pub(crate) fn realtime_active() -> bool {
    REALTIME_ACTIVE.load(Ordering::Relaxed)
}

/// Whether a call is live; a seam for tests.
pub(crate) type Realtime = Arc<dyn Fn() -> bool + Send + Sync>;

/// What the FFI asks of a running client.
#[derive(Debug)]
pub(crate) enum Control {
    /// Look at the connection now. `external`: from the app, which also ends a suspend;
    /// the client's own (a clock jump) never does.
    Nudge { reason: String, external: bool },
    Background(bool),
    Suspend(oneshot::Sender<()>),
    /// A call started or ended.
    Realtime,
}

/// Every running full client, one per relay; a closed one drops out on the next send.
static CONTROLS: Mutex<Vec<mpsc::UnboundedSender<Control>>> = Mutex::new(Vec::new());
static BACKGROUND: AtomicBool = AtomicBool::new(false);

fn controls() -> std::sync::MutexGuard<'static, Vec<mpsc::UnboundedSender<Control>>> {
    CONTROLS.lock().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn tell_all(make: impl Fn() -> Control) {
    controls().retain(|tx| tx.send(make()).is_ok());
}

/// Look at the relay connection now: the app came to the foreground, the network
/// changed, the machine woke, a call needs the socket (RESUMABLE_SESSIONS_PLAN.md 9.6).
pub fn nudge(reason: &str) {
    let reason = relay_session::app_reason(reason);
    tell_all(|| Control::Nudge { reason: reason.to_string(), external: true });
}

/// The app went to the background (`inactive`, slower heartbeat) or came back
/// (`active`, a `foreground` nudge).
pub fn set_background(background: bool) {
    BACKGROUND.store(background, Ordering::Relaxed);
    tell_all(|| Control::Background(background));
}

/// Whether the app has left the screen: the relay hides this device from every room
/// while our own view of presence stays frozen (plan decision 6).
pub(crate) fn backgrounded() -> bool {
    #[cfg(test)]
    if let Ok(away) = TEST_AWAY.try_with(|away| away.load(Ordering::Relaxed)) {
        return away;
    }
    BACKGROUND.load(Ordering::Relaxed)
}

#[cfg(test)]
tokio::task_local! {
    /// One harness node's flag: its nodes share this process, and so `BACKGROUND`.
    static TEST_AWAY: Arc<AtomicBool>;
}

/// Run a harness node's event loop with its own background flag.
#[cfg(test)]
pub(crate) fn with_test_away<F: Future>(away: Arc<AtomicBool>, event_loop: F) -> impl Future<Output = F::Output> {
    TEST_AWAY.scope(away, event_loop)
}

/// The relay a node loop dials, by the two names it goes by.
#[derive(Clone)]
pub(crate) struct DialedRelay {
    /// `relay_auth_domain`: the host ring control and login name.
    pub(crate) auth: String,
    /// `home_relay::canonical`: what a server's home relay is compared with.
    pub(crate) home: String,
}

tokio::task_local! {
    /// The relay this node's socket dials.
    static RELAY_DOMAIN: DialedRelay;
}

/// Run a node's event loop knowing the relay it dials.
pub(crate) fn with_relay_domain<F: Future>(relay: DialedRelay, event_loop: F) -> impl Future<Output = F::Output> {
    RELAY_DOMAIN.scope(relay, event_loop)
}

/// The relay this node dials, outside a node's event loop none.
pub(crate) fn relay_domain() -> Option<String> {
    RELAY_DOMAIN.try_with(|d| d.auth.clone()).ok().filter(|d| !d.is_empty())
}

/// This node loop's relay in `home_relay::canonical` form, outside a loop none.
pub(crate) fn relay_home() -> Option<String> {
    RELAY_DOMAIN.try_with(|d| d.home.clone()).ok().filter(|d| !d.is_empty())
}

/// The relay every harness node dials.
#[cfg(test)]
pub(crate) const HARNESS_RELAY_DOMAIN: &str = "relay.harness.test";

/// Flush, wait briefly for the relay's ack, close cleanly into the session's grace and
/// stay closed until the next nudge. Returns once every client closed.
pub async fn suspend() {
    let mut waits = Vec::new();
    controls().retain(|tx| {
        let (done, wait) = oneshot::channel();
        let open = tx.send(Control::Suspend(done)).is_ok();
        if open {
            waits.push(wait);
        }
        open
    });
    let _ = tokio::time::timeout(SUSPEND_MAX, futures_util::future::join_all(waits)).await;
}

// -- Public API --

/// Spawn the WebSocket client as a background task.
/// Returns a JoinHandle that runs until the command channel closes.
#[allow(clippy::too_many_arguments)]
pub fn spawn_ws_client(
    relay_url: String,
    peer_id: String,
    keypair_proto: Vec<u8>,
    pub_key_b64: String,
    license_key: Option<String>,
    fetch: bool,
    cmd_rx: mpsc::UnboundedReceiver<WsCommand>,
    event_tx: mpsc::UnboundedSender<WsEvent>,
) -> JoinHandle<()> {
    let (ctl_tx, ctl_rx) = mpsc::unbounded_channel();
    controls().push(ctl_tx);
    let dial = Dial { url: relay_url, peer_id, keypair_proto, pub_key_b64, license_key, fetch };
    let client = Client::new(dial, Timing::default(), event_tx, BACKGROUND.load(Ordering::Relaxed));
    tokio::spawn(client.run(cmd_rx, ctl_rx))
}

/// [`spawn_ws_client`] with its own timing and control channel, outside the FFI's reach.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_with(
    relay_url: String,
    peer_id: String,
    keypair_proto: Vec<u8>,
    pub_key_b64: String,
    timing: Timing,
    cmd_rx: mpsc::UnboundedReceiver<WsCommand>,
    event_tx: mpsc::UnboundedSender<WsEvent>,
    ctl_rx: mpsc::UnboundedReceiver<Control>,
) -> JoinHandle<()> {
    let dial = Dial { url: relay_url, peer_id, keypair_proto, pub_key_b64, license_key: None, fetch: false };
    tokio::spawn(Client::new(dial, timing, event_tx, false).run(cmd_rx, ctl_rx))
}

/// [`spawn_with`], with the route lookup and the call flag in the test's hands.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_routed(
    relay_url: String,
    peer_id: String,
    keypair_proto: Vec<u8>,
    pub_key_b64: String,
    timing: Timing,
    route: Route,
    realtime: Realtime,
    cmd_rx: mpsc::UnboundedReceiver<WsCommand>,
    event_tx: mpsc::UnboundedSender<WsEvent>,
    ctl_rx: mpsc::UnboundedReceiver<Control>,
) -> JoinHandle<()> {
    let dial = Dial { url: relay_url, peer_id, keypair_proto, pub_key_b64, license_key: None, fetch: false };
    let mut client = Client::new(dial, timing, event_tx, false);
    client.route = route;
    client.realtime = realtime;
    tokio::spawn(client.run(cmd_rx, ctl_rx))
}

/// The local address the OS would use now to reach a relay address; a seam for tests.
pub(crate) type Route = Arc<dyn Fn(SocketAddr) -> Option<IpAddr> + Send + Sync>;

/// A UDP `connect` sends no packet: it only asks the routing table which local address
/// a packet to `relay` would leave from.
pub(crate) fn route_source(relay: SocketAddr) -> Option<IpAddr> {
    let any: SocketAddr = match relay {
        SocketAddr::V4(_) => (std::net::Ipv4Addr::UNSPECIFIED, 0).into(),
        SocketAddr::V6(_) => (std::net::Ipv6Addr::UNSPECIFIED, 0).into(),
    };
    let udp = std::net::UdpSocket::bind(any).ok()?;
    udp.connect(relay).ok()?;
    Some(udp.local_addr().ok()?.ip())
}

// -- The client --

/// Entries the priority lane looks past the waiting head.
const PRIORITY_SCAN: usize = 256;

/// What an unwritten entry costs at the relay ([`relay_pace`]), and what orders it.
#[derive(Default)]
struct Price {
    cost: relay_pace::Cost,
    target: Option<String>,
    room: Option<String>,
    /// The one device it is written to (a direct, a file chunk).
    to: Option<String>,
    /// Signatures a join's shown roster carries.
    sigs: i64,
    /// Joins, leaves and subscriptions never jump the queue.
    room_state: bool,
}

/// What every connect attempt needs.
#[derive(Clone)]
struct Dial {
    url: String,
    peer_id: String,
    keypair_proto: Vec<u8>,
    pub_key_b64: String,
    license_key: Option<String>,
    fetch: bool,
}

/// What the client keeps about rooms across sockets and sessions.
#[derive(Default)]
struct Rooms {
    /// Rooms we are in: a fresh session joins each again.
    joined: HashSet<String>,
    /// The roster each own `inbox:` room was joined with ([`WsCommand::JoinInbox`]): a
    /// plain join on a new session owns nothing.
    inbox_rosters: HashMap<String, crate::identity::roster::Roster>,
    /// The newest door the node holds per server room, proved on every join of it.
    doors: HashMap<String, DoorSecret>,
    /// The latest topic set per room: the relay keeps subscriptions per session.
    subscriptions: HashMap<String, Vec<String>>,
    /// The latest offline-delivery opt-in, registered again by every fresh session.
    offline_optin: Option<(bool, i64)>,
    /// The room of the last join written, rolled back if the relay says the cap is hit.
    last_join_attempt: Option<String>,
    /// What this socket was told of each room, and the presence audits in flight.
    audit: super::presence_audit::Audit,
    /// The node's device bound per room ([`WsCommand::RoomBound`]).
    bounds: HashMap<String, u32>,
    /// The largest list the relay sent per room lately, and when.
    listed: HashMap<String, (u32, Instant)>,
    /// Rooms the relay refuses to carry (lowercase): nothing for them is written until the
    /// node asks again ([`WsCommand::RetryDenied`]).
    denied: HashSet<String>,
    /// Servers whose join lock we read or wrote (lowercase): a refusal may answer those too.
    lock_asked: HashSet<String>,
    /// Rooms whose presence record a short answer or a bad batch proved wrong: this socket
    /// joins each again for the full list, whatever kind of room it is (review C1).
    rejoin_full: Vec<String>,
}

/// The most servers [`Rooms::lock_asked`] remembers; past it the set starts over.
const LOCK_ASKED_MAX: usize = 4096;

impl Rooms {
    /// The record of `room` is wrong: it goes, and a room we hold is joined again for the list.
    fn ask_full(&mut self, room: &str) {
        self.audit.forget(room);
        if self.joined.contains(room) && !self.rejoin_full.iter().any(|r| r == room) {
            self.rejoin_full.push(room.to_string());
        }
    }

    fn note_lock_asked(&mut self, server: &str) {
        if self.lock_asked.len() >= LOCK_ASKED_MAX {
            self.lock_asked.clear();
        }
        self.lock_asked.insert(super::relay_denial::room_key(server));
    }

    fn is_denied(&self, room: &str) -> bool {
        !self.denied.is_empty() && self.denied.contains(&super::relay_denial::room_key(room))
    }

    /// `cmd` as it may be written while some rooms are refused, `None` when it is all
    /// for refused ones: a frame never written is never counted, so both ends stay in step.
    fn unrefused(&self, cmd: &WsCommand) -> Option<Option<WsCommand>> {
        if self.denied.is_empty() {
            return Some(None);
        }
        match cmd {
            WsCommand::LockGet { locks } => {
                let kept: Vec<(String, String)> = locks.iter().filter(|(s, _)| !self.is_denied(s)).cloned().collect();
                if kept.is_empty() {
                    None
                } else if kept.len() < locks.len() {
                    Some(Some(WsCommand::LockGet { locks: kept }))
                } else {
                    Some(None)
                }
            }
            WsCommand::LockPut { server, .. } => (!self.is_denied(server)).then_some(None),
            WsCommand::JoinRoom { room_code }
            | WsCommand::JoinInbox { room_code, .. }
            | WsCommand::Subscribe { room_code, .. }
            | WsCommand::SetTopicBuffer { room_code, .. }
            | WsCommand::TopicCatchup { room_code, .. }
            | WsCommand::DiscoverPeers { room_code }
            | WsCommand::RosterCheck { room_code, .. }
            | WsCommand::SendToRoom { room_code, .. }
            | WsCommand::SendToRoomTopic { room_code, .. }
            | WsCommand::SendDirect { room_code, .. }
            | WsCommand::SendDirectImage { room_code, .. }
            | WsCommand::SendBinaryDirect { room_code, .. }
            | WsCommand::SendChannelDirect { room_code, .. } => (!self.is_denied(room_code)).then_some(None),
            _ => Some(None),
        }
    }
}

/// How long a room's largest list keeps lifting its price.
const LISTED_FOR: Duration = Duration::from_secs(600);

impl relay_pace::RoomSizes for Rooms {
    fn told(&self, room: &str) -> Option<u32> {
        self.audit.told_count(room).map(|n| n as u32)
    }
    fn bound(&self, room: &str) -> Option<u32> {
        self.bounds.get(room).copied()
    }
    fn floor(&self, room: &str) -> Option<u32> {
        self.listed.get(room).filter(|(_, at)| at.elapsed() < LISTED_FOR).map(|(n, _)| *n)
    }
    fn joined(&self) -> usize {
        self.joined.len()
    }
}

type WsSink = SplitSink<WsStream, Message>;

struct Socket {
    write: WsSink,
    read: SplitStream<WsStream>,
    /// This socket's challenge: door proofs on a session-less socket, and after a reprove.
    door: RelaySession,
    /// The relay keeps a session for this socket: frames are counted and acked.
    session: bool,
    live: Liveness,
    /// The local and the relay's address this socket runs between.
    path: Option<(SocketAddr, SocketAddr)>,
    /// Heartbeats written and answered here: the relay answers each, in order.
    hb_out: u64,
    hb_in: u64,
    /// The heartbeat count each pending [`WsCommand::Flush`] waits to see answered.
    flushes: VecDeque<u64>,
}

impl Socket {
    fn new(write: WsSink, read: SplitStream<WsStream>, door: RelaySession, session: bool, now: Instant, path: Option<(SocketAddr, SocketAddr)>) -> Self {
        Self { write, read, door, session, live: Liveness::new(now), path, hb_out: 0, hb_in: 0, flushes: VecDeque::new() }
    }
}

struct Attempt {
    fut: Pin<Box<dyn Future<Output = Result<Step, ConnectError>> + Send>>,
    purpose: Purpose,
    /// A move's auth is out: the old socket is left alone until the answer.
    signing: bool,
    started: Instant,
}

/// How far an attempt got.
enum Step {
    /// A move's socket has the relay's challenge and waits to be signed in.
    Challenged(Box<Challenged>),
    Opened(Box<Opened>),
}

/// What a connect attempt is for. The last two run beside a live socket (make before
/// break).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Purpose {
    /// There is no socket.
    Connect,
    /// A probe went unanswered: whichever socket answers first wins; the queue waits.
    Race,
    /// The OS routes the relay through another local address now: the new socket is
    /// dialled while the old one carries on, then signed in while the old one is left
    /// alone, kept in case the move fails.
    Move,
}

struct Suspending {
    until: Instant,
    done: oneshot::Sender<()>,
    asked: bool,
}

/// Why a socket went, which decides when the next one is tried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Why {
    /// Closed or broken by the other end.
    Lost,
    /// Nothing heard after a heartbeat (the dead rule).
    Dead,
    SendFailed,
    /// The relay's drain hint ran out with the socket still open.
    Drain,
    Suspend,
}

struct Client {
    dial: Dial,
    timing: Timing,
    event_tx: mpsc::UnboundedSender<WsEvent>,
    /// The host we dialled; TURN URIs naming any other host are dropped.
    relay_host: String,
    rooms: Rooms,
    out: Outbound<WsCommand>,
    inbound: Inbound,
    /// The session the relay holds for us.
    sid: Option<String>,
    /// What the relay holds of the app's background flag.
    flag: Flag,
    route: Route,
    realtime: Realtime,
    /// What this session's door proofs are made for: the challenge of the socket that
    /// minted it, until a `reprove` resume (section 9.8).
    session_door: Option<RelaySession>,
    /// The join each room's fresh-session replay wrote, and when: the node's identical
    /// join of that room right after (its Connected work echoing the replay) is dropped,
    /// once. Every other join is written, identical or not: a re-join is how the node
    /// asks for a fresh `members`.
    replayed_joins: HashMap<String, (String, Instant)>,
    socket: Option<Socket>,
    attempt: Option<Attempt>,
    reconnect_at: Option<Instant>,
    /// Set by the relay's drain hint: resume no earlier than this.
    drain_at: Option<Instant>,
    backoff: Backoff,
    /// When this outage's `Suspended` went to the node: the relay's grace runs from about
    /// then, and while it does the backoff stays short.
    suspended_at: Option<Instant>,
    /// The relay refused a socket of this outage: the full backoff, whatever the grace,
    /// a call or a nudge.
    refused: bool,
    /// This socket's relay takes quiet directs (0x0B).
    quiet_directs: bool,
    /// A network change already bought one immediate retry since the refusal.
    refusal_retried: bool,
    background: bool,
    /// Closed on purpose until an external nudge.
    suspended: bool,
    suspending: Option<Suspending>,
    next_beat: Instant,
    clocks: Clocks,
    attempts: u64,
    license_busy_notified: bool,
    stopped: bool,
    /// The relay clock offset last sent to the node ([`WsEvent::ClockOffset`]).
    clock_told: Option<i64>,
    /// The mirror of our breaker buckets at the relay, while it has a breaker.
    pace: Option<relay_pace::Pacer>,
    /// The head of the queue waits for the mirror to refill until then.
    pace_at: Option<Instant>,
    /// Something was queued while the head waited: a small frame may go first.
    priority_check: bool,
    /// A resume's frames to write again, already numbered, before anything new.
    resend: VecDeque<Frame>,
    /// The breaker paused us: no socket before then.
    cooldown_until: Option<Instant>,
    /// The next resume follows a breaker pause.
    breaker_paused: bool,
    /// What each written join was priced at, until its answer says what it cost.
    join_spend: HashMap<String, (relay_pace::Cost, i64)>,
    /// The relay refused our login: no socket before the quiet retry or a `RetryDenied`.
    login_denied: Option<RelayDenial>,
}

/// The socket's next frame; never while `held` (a move is under way).
async fn read_next(
    socket: &mut Option<Socket>,
    held: bool,
) -> Option<Result<Message, tokio_tungstenite::tungstenite::Error>> {
    match socket {
        Some(s) if !held => s.read.next().await,
        _ => std::future::pending().await,
    }
}

async fn poll_attempt(attempt: &mut Option<Attempt>) -> Result<Step, ConnectError> {
    match attempt {
        Some(a) => (&mut a.fut).await,
        None => std::future::pending().await,
    }
}

impl Client {
    fn new(dial: Dial, timing: Timing, event_tx: mpsc::UnboundedSender<WsEvent>, background: bool) -> Self {
        let now = Instant::now();
        Self {
            relay_host: relay_auth_domain(&dial.url).unwrap_or_default(),
            next_beat: now + timing.heartbeat_for(background, realtime_active()),
            clocks: Clocks { wall_ms: super::frame_auth::now_ms(), mono: now },
            clock_told: None,
            dial,
            timing,
            event_tx,
            rooms: Rooms::default(),
            out: Outbound::default(),
            inbound: Inbound::default(),
            sid: None,
            flag: Flag::default(),
            route: Arc::new(route_source),
            realtime: Arc::new(realtime_active),
            session_door: None,
            replayed_joins: HashMap::new(),
            socket: None,
            attempt: None,
            reconnect_at: Some(now),
            drain_at: None,
            backoff: Backoff::default(),
            suspended_at: None,
            refused: false,
            quiet_directs: false,
            refusal_retried: false,
            background,
            suspended: false,
            suspending: None,
            attempts: 0,
            license_busy_notified: false,
            stopped: false,
            pace: None,
            pace_at: None,
            priority_check: false,
            resend: VecDeque::new(),
            cooldown_until: None,
            breaker_paused: false,
            join_spend: HashMap::new(),
            login_denied: None,
        }
    }

    async fn run(mut self, mut cmd_rx: mpsc::UnboundedReceiver<WsCommand>, mut ctl_rx: mpsc::UnboundedReceiver<Control>) {
        loop {
            let deadline = tokio::time::Instant::from_std(self.next_deadline());
            let pump = self.can_pump();
            let held = self.moving();
            tokio::select! {
                frame = read_next(&mut self.socket, held) => self.on_frame(frame).await,
                opened = poll_attempt(&mut self.attempt) => self.on_attempt(opened).await,
                cmd = cmd_rx.recv(), if self.takes_commands() => match cmd {
                    Some(cmd) => self.enqueue(cmd),
                    // The node dropped its sender: it is shutting down. Exit, or the
                    // socket would ping and reconnect forever (a per-restart leak).
                    None => {
                        self.shutdown().await;
                        return;
                    }
                },
                Some(ctl) = ctl_rx.recv() => {
                    if matches!(ctl, Control::Suspend(_)) {
                        // Suspend flushes what the node already handed over.
                        while self.takes_commands()
                            && let Ok(cmd) = cmd_rx.try_recv()
                        {
                            self.enqueue(cmd);
                        }
                    }
                    self.on_control(ctl).await;
                }
                _ = tokio::time::sleep_until(deadline) => self.on_timers().await,
                _ = std::future::ready(()), if pump => self.pump().await,
            }
            self.check_suspend().await;
            if self.stopped {
                return;
            }
        }
    }

    /// While a socket drains the queue, a burst waits in the node's channel rather than
    /// be pruned here; with no socket the bounds of section 9.4 apply.
    fn takes_commands(&self) -> bool {
        self.socket.is_none() || self.out.has_room()
    }

    /// An attempt runs beside the live socket: a race or a move.
    fn beside(&self) -> bool {
        self.attempt.as_ref().is_some_and(|a| a.purpose != Purpose::Connect)
    }

    /// A move is signing in: the old socket is neither read, written nor judged.
    fn moving(&self) -> bool {
        self.attempt.as_ref().is_some_and(|a| a.signing)
    }

    fn next_deadline(&self) -> Instant {
        let moving = self.moving();
        let mut at = self.next_beat;
        let mut consider = |t: Option<Instant>| {
            if let Some(t) = t {
                at = at.min(t);
            }
        };
        if let Some(s) = &self.socket {
            consider(self.pace_at);
            if !moving {
                consider(s.live.dead_at(&self.timing));
                consider(s.live.probe_missed_at());
                if s.session {
                    consider(self.inbound.ack_due_at(&self.timing));
                }
            }
            consider(self.drain_at);
        } else if self.attempt.is_none() {
            consider(self.reconnect_at);
        }
        consider(self.suspending.as_ref().map(|s| s.until));
        if self.socket.is_some() && !self.background {
            consider(self.rooms.audit.next_due());
        }
        at
    }

    /// A socket's session events, the relay's floor told after any `SessionLost` (which the node
    /// reads as the floor's end) and before the `Connected` or `Resumed` it acts on.
    fn notify_up(&self, notes: Vec<Note>, floor: Option<u64>) {
        for note in notes {
            if matches!(note, Note::Connected | Note::Resumed { .. }) {
                let _ = self.event_tx.send(WsEvent::RelayFloor { floor });
            }
            self.notify(vec![note]);
        }
    }

    fn notify(&self, notes: Vec<Note>) {
        for note in notes {
            let event = match note {
                Note::Suspended => WsEvent::Suspended,
                Note::Resumed { gap } => WsEvent::Resumed { gap },
                Note::SessionLost => WsEvent::SessionLost,
                Note::Connected => WsEvent::Connected,
            };
            let _ = self.event_tx.send(event);
        }
    }

    // -- Commands --

    /// Take a command from the node. Room state is remembered here, at once, so a fresh
    /// session joins what the node asked for even before the command reaches the wire.
    fn enqueue(&mut self, cmd: WsCommand) {
        let budget = match &cmd {
            WsCommand::SetDoor { room_code, door } => {
                let changed = remember_door(&mut self.rooms.doors, room_code, door.clone());
                if changed && door.is_some() && self.rooms.joined.contains(room_code) {
                    self.push(WsCommand::JoinRoom { room_code: room_code.clone() });
                }
                return;
            }
            WsCommand::RoomBound { room_code, devices } => {
                self.rooms.bounds.insert(room_code.clone(), *devices);
                return;
            }
            WsCommand::RoomUnbound { room_code } => {
                self.rooms.bounds.remove(room_code);
                return;
            }
            WsCommand::RetryDenied { room } => {
                self.retry_denied(room.as_deref());
                return;
            }
            WsCommand::RefuseRoom { room } => {
                self.refuse_room(room);
                return;
            }
            WsCommand::JoinRoom { room_code } => {
                if self.rooms.is_denied(room_code) {
                    return;
                }
                self.rooms.joined.insert(room_code.clone());
                true
            }
            WsCommand::LockGet { locks } => {
                for (server, _) in locks {
                    self.rooms.note_lock_asked(server);
                }
                false
            }
            WsCommand::LockPut { server, .. } => {
                self.rooms.note_lock_asked(server);
                false
            }
            WsCommand::JoinInbox { room_code, roster } => {
                self.rooms.inbox_rosters.insert(room_code.clone(), roster.clone());
                self.rooms.joined.insert(room_code.clone());
                true
            }
            WsCommand::DiscoverPeers { room_code } => {
                // The node's periodic audit: nothing goes out while the relay withholds
                // presence from us, or while this room's check is already under way.
                if self.background || !self.rooms.audit.start(room_code, Instant::now()) {
                    return;
                }
                false
            }
            WsCommand::LeaveRoom { room_code } => {
                self.rooms.audit.forget(room_code);
                self.rooms.joined.remove(room_code);
                self.rooms.subscriptions.remove(room_code);
                self.rooms.inbox_rosters.remove(room_code);
                true
            }
            WsCommand::Subscribe { room_code, topics } => {
                if !self.rooms.is_denied(room_code) {
                    self.rooms.subscriptions.insert(room_code.clone(), topics.clone());
                }
                false
            }
            WsCommand::SetOfflineBuffer { enabled, retention_secs } => {
                self.rooms.offline_optin = Some((*enabled, *retention_secs));
                false
            }
            _ => false,
        };
        if budget {
            let _ = self.event_tx.send(WsEvent::RoomBudgetUpdate {
                joined: self.rooms.joined.len() as u32,
                limit: ROOM_BUDGET_LIMIT,
            });
        }
        self.push(cmd);
    }

    /// The relay refuses `room`: it leaves every room table (the node purges its presence on
    /// [`WsEvent::LeftRoom`]) and nothing for it is written until a retry.
    fn refuse_room(&mut self, room: &str) {
        let key = super::relay_denial::room_key(room);
        let spelled: Vec<String> = self.rooms.joined.iter().filter(|r| super::relay_denial::room_key(r) == key).cloned().collect();
        for name in spelled.iter().chain(std::iter::once(&room.to_string())) {
            self.rooms.joined.remove(name);
            self.rooms.subscriptions.remove(name);
            self.rooms.inbox_rosters.remove(name);
            self.rooms.audit.forget(name);
            self.replayed_joins.remove(name);
        }
        self.rooms.denied.insert(key);
        let _ = self.event_tx.send(WsEvent::LeftRoom { room: room.to_string() });
        let _ = self.event_tx.send(WsEvent::RoomBudgetUpdate { joined: self.rooms.joined.len() as u32, limit: ROOM_BUDGET_LIMIT });
    }

    /// Forget a refusal so the node's next join or lock read asks the relay again; for
    /// `None` every refused room and a refused login too, which dials at once.
    fn retry_denied(&mut self, room: Option<&str>) {
        match room {
            Some(room) => {
                self.rooms.denied.remove(&super::relay_denial::room_key(room));
            }
            None => {
                self.rooms.denied.clear();
                if self.login_denied.take().is_some() {
                    hollow_log!("[HOLLOW-WS] Asking the relay again whether it takes our login");
                    self.backoff.reset();
                    self.refused = false;
                    if self.socket.is_none() && self.attempt.is_none() {
                        self.reconnect_at = Some(Instant::now());
                    }
                }
            }
        }
    }

    fn push(&mut self, cmd: WsCommand) {
        self.priority_check |= self.pace_at.is_some();
        let pruned = self.out.push(cmd, super::frame_auth::now_ms());
        if pruned > 0 {
            hollow_log!("[HOLLOW-WS] Outbound queue full: {pruned} unwritten frame(s) dropped");
        }
    }

    fn can_pump(&self) -> bool {
        let Some(s) = &self.socket else { return false };
        let paced = self.pace_at.is_some_and(|at| at > Instant::now());
        !self.attempt.as_ref().is_some_and(|a| a.purpose == Purpose::Race || a.signing)
            && (!self.resend.is_empty() || (self.out.has_unwritten() && (!s.session || self.out.can_write())))
            && (!paced || self.priority_check)
    }

    /// Write queued entries, a batch per loop turn. A frame gets its number before the
    /// write, so one that may have reached the relay is resent on resume rather than
    /// written again as new; on a session-less socket a failed entry goes back in
    /// front, and nothing behind it moves.
    async fn pump(&mut self) {
        if self.pace_at.is_some_and(|at| at > Instant::now()) {
            // The head waits: only small frames for rooms nothing ahead of them touches.
            self.priority_check = false;
            while self.pump_priority().await {}
            return;
        }
        for _ in 0..PUMP_BATCH {
            if !self.can_pump() {
                return;
            }
            let now = Instant::now();
            // A resume's frames go first, in order, numbered already.
            if let Some(frame) = self.resend.front().cloned() {
                if !self.paced(&frame, now) {
                    return;
                }
                self.resend.pop_front();
                if !self.write_control(frame.to_message()).await {
                    return;
                }
                continue;
            }
            let Some(price) = self.out.front().map(|entry| self.price(entry)) else { return };
            if let Some(pace) = self.pace.as_mut() {
                if let Some(at) = pace.wait(price.cost, price.target.as_deref(), now, false) {
                    self.pace_at = Some(at);
                    while self.pump_priority().await {}
                    return;
                }
                pace.spend(price.cost, price.target.as_deref(), now);
                if price.cost.joins > 0
                    && let Some(room) = &price.room
                {
                    self.join_spend.insert(room.clone(), (price.cost, price.sigs));
                }
            }
            let Some(entry) = self.out.pop() else { return };
            let Some((frame, room_state)) = self.render(&entry) else { continue };
            let session = self.socket.as_ref().is_some_and(|s| s.session);
            if session && relay_session::client_frame_counts(&frame) > 0 {
                self.out.record(frame.clone(), room_state);
            }
            let sent = match self.socket.as_mut() {
                Some(s) => bounded_send(&mut s.write, frame.to_message()).await,
                None => Err("no socket".to_string()),
            };
            if let Err(e) = sent {
                hollow_log!("[HOLLOW-WS] Send failed: {e}");
                if !session {
                    self.out.unpop(entry);
                }
                self.drop_socket(Why::SendFailed).await;
                return;
            }
        }
    }

    /// Whether a frame written again may go now, spending its price; else the queue waits.
    fn paced(&mut self, frame: &Frame, now: Instant) -> bool {
        let Some(pace) = self.pace.as_mut() else { return true };
        let cost = relay_pace::cost(frame, &self.rooms);
        let target = relay_pace::target(frame);
        if let Some(at) = pace.wait(cost, target.as_deref(), now, false) {
            self.pace_at = Some(at);
            return false;
        }
        pace.spend(cost, target.as_deref(), now);
        true
    }

    /// What an unwritten entry costs at the relay, priced from the command where it can
    /// be (a file chunk is never copied to be priced).
    fn price(&self, entry: &Entry<WsCommand>) -> Price {
        let rooms = &self.rooms;
        let of_frame = |f: &Frame| Price {
            cost: relay_pace::cost(f, rooms),
            target: relay_pace::target(f),
            room: relay_pace::room_of(f),
            to: relay_pace::device_of(f),
            sigs: 0,
            room_state: false,
        };
        let cmd = match entry {
            Entry::Frame(f) => return of_frame(f),
            Entry::Command(c) | Entry::Replay(c) => c,
        };
        let at = |room: &String, cost, target: Option<&String>| Price {
            cost,
            target: target.cloned(),
            room: Some(room.clone()),
            to: None,
            sigs: 0,
            room_state: false,
        };
        match cmd {
            WsCommand::JoinRoom { room_code } => {
                Price { room_state: true, ..at(room_code, relay_pace::join_cost(rooms, room_code, 0), None) }
            }
            WsCommand::JoinInbox { room_code, roster } => {
                let sigs = serde_json::to_string(roster).map_or(0, |t| t.matches("\"sig\"").count() as i64);
                Price { sigs, room_state: true, ..at(room_code, relay_pace::join_cost(rooms, room_code, sigs), None) }
            }
            WsCommand::LeaveRoom { room_code } => {
                Price { room_state: true, ..at(room_code, relay_pace::broadcast_cost(rooms, room_code), None) }
            }
            WsCommand::SendToRoom { room_code, .. }
            | WsCommand::SendToRoomTopic { room_code, .. } => at(room_code, relay_pace::broadcast_cost(rooms, room_code), None),
            WsCommand::SendDirect { room_code, target_peer, .. } | WsCommand::SendDirectImage { room_code, target_peer, .. } => {
                Price { to: Some(target_peer.clone()), ..at(room_code, relay_pace::direct_cost(rooms, room_code), Some(target_peer)) }
            }
            WsCommand::SendBinaryDirect { room_code, target_peer, .. } => {
                Price { to: Some(target_peer.clone()), ..at(room_code, relay_pace::direct_cost(rooms, room_code), None) }
            }
            WsCommand::SendChannelDirect { room_code, target_peer, .. } => {
                Price { to: Some(target_peer.clone()), ..at(room_code, relay_pace::Cost { w: 1, joins: 0 }, Some(target_peer)) }
            }
            WsCommand::Subscribe { .. } | WsCommand::SetOfflineBuffer { .. } => {
                Price { room_state: true, ..command_frame(cmd).map(|f| of_frame(&f)).unwrap_or_default() }
            }
            _ => command_frame(cmd).map(|f| of_frame(&f)).unwrap_or_default(),
        }
    }

    /// While the head waits: the first small frame that passes no earlier entry for its
    /// room or for any device it reaches goes, if the mirror holds it above the priority
    /// reserve (call signals, a reply in a DM). Wire order stays program order per room and
    /// per device (an Olm pre-key frame stays ahead of what follows it, MED 3), and the relay
    /// counts in write order, so this changes nothing it judges. True when one was written.
    async fn pump_priority(&mut self) -> bool {
        let Some(s) = &self.socket else { return false };
        if !self.resend.is_empty() || (s.session && !self.out.can_write()) || self.pace.is_none() {
            return false;
        }
        let mut rooms: HashSet<String> = HashSet::new();
        let mut devices: HashSet<String> = HashSet::new();
        let mut pick = None;
        for (i, entry) in self.out.unwritten().enumerate().take(PRIORITY_SCAN) {
            let price = self.price(entry);
            let Some(room) = price.room.clone() else { continue };
            let small = i > 0 && !price.room_state && price.cost.joins == 0 && price.cost.w <= relay_pace::PRIORITY_MAX_W;
            // A direct reaches its device; a room frame every device listed in its room.
            let audit = &self.rooms.audit;
            let passes_a_device = match &price.to {
                Some(d) => devices.contains(d) || rooms.iter().any(|r| audit.told_has(r, d)),
                None => devices.iter().any(|d| audit.told_has(&room, d)),
            };
            if small && !rooms.contains(&room) && !passes_a_device && self.rooms.joined.contains(&room) {
                pick = Some((i, price));
                break;
            }
            rooms.insert(room);
            if let Some(d) = price.to {
                devices.insert(d);
            }
        }
        let Some((i, price)) = pick else { return false };
        let now = Instant::now();
        let Some(pace) = self.pace.as_mut() else { return false };
        if pace.wait(price.cost, price.target.as_deref(), now, true).is_some() {
            return false;
        }
        pace.spend(price.cost, price.target.as_deref(), now);
        let Some(entry) = self.out.take(i) else { return false };
        let Some((frame, room_state)) = self.render(&entry) else { return true };
        let session = self.socket.as_ref().is_some_and(|s| s.session);
        if session && relay_session::client_frame_counts(&frame) > 0 {
            self.out.record(frame.clone(), room_state);
        }
        let sent = match self.socket.as_mut() {
            Some(s) => bounded_send(&mut s.write, frame.to_message()).await,
            None => Err("no socket".to_string()),
        };
        if let Err(e) = sent {
            hollow_log!("[HOLLOW-WS] Send failed: {e}");
            if !session {
                self.out.unpop(entry);
            }
            self.drop_socket(Why::SendFailed).await;
            return false;
        }
        true
    }

    /// The frame an entry becomes on this socket, and whether it is room state a
    /// fresh session rebuilds. None: nothing to write.
    fn render(&mut self, entry: &Entry<WsCommand>) -> Option<(Frame, bool)> {
        // A frame written in a lost session goes again as it was, refused room or not:
        // dropping it would skip a number both ends count (review D7).
        let (cmd, replay) = match entry {
            Entry::Frame(f) => return Some((f.clone(), false)),
            Entry::Command(c) => (c, false),
            Entry::Replay(c) => (c, true),
        };
        let narrowed = self.rooms.unrefused(cmd)?;
        let cmd = narrowed.as_ref().unwrap_or(cmd);
        match cmd {
            WsCommand::Flush => {
                let acked = self.inbound.acked();
                let s = self.socket.as_mut().filter(|s| s.session)?;
                s.hb_out += 1;
                s.flushes.push_back(s.hb_out);
                Some((relay_session::hb_frame(acked), false))
            }
            WsCommand::JoinRoom { room_code } => {
                self.render_join(room_code, None, replay).map(|t| (Frame::text(t), true))
            }
            WsCommand::JoinInbox { room_code, roster } => {
                self.render_join(room_code, Some(roster.clone()), replay).map(|t| (Frame::text(t), true))
            }
            WsCommand::LeaveRoom { room_code } => {
                self.replayed_joins.remove(room_code);
                let _ = self.event_tx.send(WsEvent::LeftRoom { room: room_code.clone() });
                let text = serde_json::to_string(&ClientMsg::Leave { room: room_code.clone() }).ok()?;
                Some((Frame::text(text), true))
            }
            WsCommand::Subscribe { .. } | WsCommand::SetOfflineBuffer { .. } => command_frame(cmd).map(|f| (f, true)),
            // An older relay drops an opcode it does not know: it gets 0x04, parked as before.
            WsCommand::SendDirect { room_code, target_peer, data, quiet: true } if self.quiet_directs => {
                Some((binary_frame(0x0B, &[room_code, target_peer], data), false))
            }
            _ => command_frame(cmd).map(|f| (f, false)),
        }
    }

    /// The join frame for `room` on this socket, proving its door when we hold one. None
    /// for the node's first join of a room right after our replay wrote the identical one.
    fn render_join(
        &mut self,
        room: &str,
        inbox_roster: Option<crate::identity::roster::Roster>,
        replay: bool,
    ) -> Option<String> {
        let door_proof = self
            .rooms
            .doors
            .get(room)
            .and_then(|d| self.proof_door().and_then(|session| door_proof(session, room, &d.0)));
        let have = self.rooms.audit.asks_short(room).then_some(true);
        let mut join = ClientMsg::Join { room: room.to_string(), inbox_roster, door_proof, pv: Some(PRESENCE_V), have };
        let text = serde_json::to_string(&join).ok()?;
        // A replay's echo is the same join whether or not its answer arrived in between.
        if let ClientMsg::Join { have, .. } = &mut join {
            *have = None;
        }
        let key = serde_json::to_string(&join).ok()?;
        let now = Instant::now();
        if replay {
            self.replayed_joins.insert(room.to_string(), (key, now));
        } else if let Some((replayed, at)) = self.replayed_joins.remove(room)
            && replayed == key
            && now.saturating_duration_since(at) <= self.timing.replay_echo
        {
            self.rooms.audit.rejoin_dropped(room);
            return None;
        }
        self.rooms.last_join_attempt = Some(room.to_string());
        Some(text)
    }

    fn proof_door(&self) -> Option<&RelaySession> {
        if self.sid.is_some() {
            self.session_door.as_ref()
        } else {
            self.socket.as_ref().map(|s| &s.door)
        }
    }

    /// A fresh session joins every room again, newest roster and door included, then
    /// subscribes and registers the opt-in, all ahead of whatever is queued.
    fn replay_rooms(&mut self) {
        let mut rooms: Vec<&String> = self.rooms.joined.iter().collect();
        rooms.sort_by_key(|room| (!self.rooms.inbox_rosters.contains_key(*room), (*room).clone()));
        let mut entries: Vec<Entry<WsCommand>> = rooms
            .into_iter()
            .map(|room| {
                Entry::Replay(match self.rooms.inbox_rosters.get(room) {
                    Some(roster) => WsCommand::JoinInbox { room_code: room.clone(), roster: roster.clone() },
                    None => WsCommand::JoinRoom { room_code: room.clone() },
                })
            })
            .collect();
        let mut subscriptions: Vec<(&String, &Vec<String>)> = self.rooms.subscriptions.iter().collect();
        subscriptions.sort();
        entries.extend(subscriptions.into_iter().map(|(room, topics)| {
            Entry::Replay(WsCommand::Subscribe { room_code: room.clone(), topics: topics.clone() })
        }));
        if let Some((enabled, retention_secs)) = self.rooms.offline_optin {
            entries.push(Entry::Replay(WsCommand::SetOfflineBuffer { enabled, retention_secs }));
        }
        let pruned = self.out.push_front(entries, super::frame_auth::now_ms());
        if pruned > 0 {
            hollow_log!("[HOLLOW-WS] Outbound queue full: {pruned} unwritten frame(s) dropped");
        }
        let _ = self.event_tx.send(WsEvent::RoomBudgetUpdate {
            joined: self.rooms.joined.len() as u32,
            limit: ROOM_BUDGET_LIMIT,
        });
    }

    /// After a `reprove` resume: join every room we hold a door for again, proving it
    /// for the new socket.
    fn reprove_doors(&mut self) {
        let mut rooms: Vec<String> =
            self.rooms.doors.keys().filter(|room| self.rooms.joined.contains(*room)).cloned().collect();
        rooms.sort();
        let entries = rooms
            .into_iter()
            .map(|room| {
                Entry::Command(match self.rooms.inbox_rosters.get(&room) {
                    Some(roster) => WsCommand::JoinInbox { room_code: room, roster: roster.clone() },
                    None => WsCommand::JoinRoom { room_code: room },
                })
            })
            .collect();
        self.out.push_front(entries, super::frame_auth::now_ms());
    }

    // -- Inbound --

    async fn on_frame(&mut self, frame: Option<Result<Message, tokio_tungstenite::tungstenite::Error>>) {
        let now = Instant::now();
        let msg = match frame {
            Some(Ok(msg)) => msg,
            Some(Err(e)) => {
                hollow_log!("[HOLLOW-WS] Read error: {e}");
                self.drop_socket(Why::Lost).await;
                return;
            }
            None => {
                hollow_log!("[HOLLOW-WS] Connection closed by server");
                self.drop_socket(Why::Lost).await;
                return;
            }
        };
        let Some(socket) = self.socket.as_mut() else { return };
        socket.live.heard(now);
        let session = socket.session;
        if self.attempt.as_ref().is_some_and(|a| a.purpose == Purpose::Race) {
            hollow_log!("[HOLLOW-WS] The old socket answered first; the new one is dropped");
            self.attempt = None;
        }
        let ack_now = match msg {
            Message::Text(text) => {
                let due = session && self.inbound.received(relay_session::relay_frame_counts(&Frame::Text(text.clone())), now);
                self.on_text(&text);
                due
            }
            Message::Binary(data) => {
                let due = session && self.inbound.received(relay_session::relay_frame_counts(&Frame::Binary(data.clone())), now);
                dispatch_binary(&self.event_tx, &data);
                due
            }
            Message::Ping(data) => {
                self.write_control(Message::Pong(data)).await;
                false
            }
            Message::Close(frame) => {
                // The relay never closes silently (bad_license, auth timeout, moved).
                let reason = frame.as_ref().map(|f| log_word(&f.reason)).unwrap_or_default();
                hollow_log!("[HOLLOW-WS] Connection closed by server: {reason}");
                if frame.as_ref().is_some_and(|f| f.code == CloseCode::Policy) {
                    self.refused = true;
                }
                self.drop_socket(Why::Lost).await;
                false
            }
            Message::Pong(_) | Message::Frame(_) => false,
        };
        if ack_now {
            self.send_ack().await;
        }
    }

    fn on_text(&mut self, text: &str) {
        let Ok(msg) = serde_json::from_str::<ServerMsg>(text) else { return };
        let session = self.socket.as_ref().is_some_and(|s| s.session);
        if let ServerMsg::Members { room, peers, digest, count, .. } = &msg {
            // Itself last; a list lifts the room's price for a while, and a join's answer
            // says what the join cost.
            let listed = match (digest, count) {
                (Some(_), Some(n)) if peers.is_empty() => u32::try_from(*n).unwrap_or(u32::MAX),
                _ => peers.len().saturating_sub(1) as u32,
            };
            let now = Instant::now();
            let kept = self.rooms.listed.get(room).filter(|(_, at)| at.elapsed() < LISTED_FOR).map_or(0, |(n, _)| *n);
            self.rooms.listed.insert(room.clone(), (listed.max(kept), now));
            if let (Some(pace), Some((spent, sigs))) = (self.pace.as_mut(), self.join_spend.remove(room)) {
                pace.refund(relay_pace::join_refund(&self.rooms, room, listed, spent, sigs));
            }
        }
        match msg {
            ServerMsg::HbAck { h, now } => {
                if let Some(secs) = now.as_ref().and_then(serde_json::Value::as_u64) {
                    super::relay_clock::observe(secs);
                    self.tell_clock();
                }
                if session {
                    self.out.ack(h);
                    self.flag.answered();
                    if let Some(s) = self.socket.as_mut() {
                        s.hb_in += 1;
                        while s.flushes.front().is_some_and(|&n| n <= s.hb_in) {
                            s.flushes.pop_front();
                            let _ = self.event_tx.send(WsEvent::Flushed);
                        }
                    }
                }
            }
            ServerMsg::Ack { h } => {
                if session {
                    self.out.ack(h);
                }
            }
            ServerMsg::Reconnect { after_ms, breaker: true } => {
                let wait = Duration::from_millis(after_ms).min(relay_session::MAX_BREAKER_WAIT);
                hollow_log!("[HOLLOW-WS] The relay paused this connection for {} s", wait.as_secs().max(1));
                let until = Instant::now() + wait;
                self.cooldown_until = Some(until);
                // The relay holds the session through the pause and its grace after it.
                self.suspended_at = Some(until);
                self.breaker_paused = true;
            }
            ServerMsg::Reconnect { after_ms, .. } => {
                let wait = relay_session::drain_wait(after_ms);
                hollow_log!("[HOLLOW-WS] The relay is restarting: resuming in {}ms", wait.as_millis());
                self.drain_at = Some(Instant::now() + wait);
            }
            other => {
                handle_server_message(
                    &self.event_tx,
                    other,
                    &mut self.rooms,
                    &mut self.replayed_joins,
                    &self.relay_host,
                    &self.dial.peer_id,
                    self.background,
                );
                self.rejoin_for_full_lists();
            }
        }
    }

    /// The joins a wrong record owes: no `have`, so the relay answers with the full list.
    fn rejoin_for_full_lists(&mut self) {
        for room in std::mem::take(&mut self.rooms.rejoin_full) {
            // Never taken for the echo of a replay: this join must reach the relay.
            self.replayed_joins.remove(&room);
            let cmd = match self.rooms.inbox_rosters.get(&room) {
                Some(roster) => WsCommand::JoinInbox { room_code: room, roster: roster.clone() },
                None => WsCommand::JoinRoom { room_code: room },
            };
            self.push(cmd);
        }
    }

    // -- Writes outside the queue (uncounted) --

    /// A protocol frame on the current socket; false (and the socket dropped) on failure.
    async fn write_control(&mut self, msg: Message) -> bool {
        let Some(socket) = self.socket.as_mut() else { return false };
        match bounded_send(&mut socket.write, msg).await {
            Ok(()) => true,
            Err(e) => {
                hollow_log!("[HOLLOW-WS] Send failed: {e}");
                self.drop_socket(Why::SendFailed).await;
                false
            }
        }
    }

    async fn send_ack(&mut self) -> bool {
        self.spend_control(1);
        let h = self.inbound.acked();
        self.write_control(relay_session::ack_frame(h).to_message()).await
    }

    /// A heartbeat: `hb` with our count on a session socket, a WebSocket ping on an
    /// older relay, which answers pings with pongs.
    async fn beat(&mut self) -> bool {
        let Some(socket) = self.socket.as_mut() else { return false };
        let msg = if socket.session {
            socket.hb_out += 1;
            self.flag.beat_sent();
            if let Some(pace) = self.pace.as_mut() {
                pace.spend(relay_pace::Cost { w: 1, joins: 0 }, None, Instant::now());
            }
            relay_session::hb_frame(self.inbound.acked()).to_message()
        } else {
            Message::Ping(vec![0x01].into())
        };
        socket.live.beat_sent(Instant::now());
        self.write_control(msg).await
    }

    /// Tell the relay the app's flag unless it is known to hold it already: each `active`
    /// costs a `members` burst. False when the write failed and took the socket with it.
    async fn sync_flag(&mut self) -> bool {
        let open = self.socket.as_ref().is_some_and(|s| s.session) && !self.moving();
        if !open || !self.flag.needs(self.background) {
            return true;
        }
        self.flag.wrote(self.background);
        self.spend_control(1 + self.rooms.joined.len() as i64);
        let frame = if self.background { relay_session::INACTIVE } else { relay_session::ACTIVE };
        self.write_control(Message::Text(frame.into())).await
    }

    /// A frame the relay charges and never refuses (an ack, a heartbeat, the flag): spent,
    /// never waited for.
    fn spend_control(&mut self, w: i64) {
        if let Some(pace) = self.pace.as_mut() {
            pace.spend(relay_pace::Cost { w, joins: 0 }, None, Instant::now());
        }
    }

    // -- Timers --

    async fn on_timers(&mut self) {
        let now = Instant::now();
        if self.pace_at.is_some_and(|at| now >= at) {
            self.pace_at = None;
        }
        if self.suspending.as_ref().is_some_and(|s| now >= s.until) {
            self.finish_suspend().await;
        }
        if self.socket.is_some() && self.drain_at.is_some_and(|at| now >= at) {
            self.drain_at = None;
            self.drop_socket(Why::Drain).await;
        }
        if !self.moving() {
            self.judge_socket(now).await;
        }
        if now >= self.next_beat {
            self.on_beat(now).await;
        }
        if self.socket.is_some() && !self.background {
            for room_code in self.rooms.audit.due(now) {
                self.push(WsCommand::DiscoverPeers { room_code });
            }
        }
        let reconnect =
            self.socket.is_none() && self.attempt.is_none() && self.reconnect_at.is_some_and(|at| now >= at);
        if reconnect {
            self.reconnect_at = None;
            self.start_attempt(Purpose::Connect);
        }
    }

    /// The dead rule, the probe deadline and the ack timer of the live socket.
    async fn judge_socket(&mut self, now: Instant) {
        let dead = self.socket.as_ref().and_then(|s| s.live.dead_at(&self.timing)).is_some_and(|at| now >= at);
        if dead {
            hollow_log!("[HOLLOW-WS] Nothing heard for {}s after a heartbeat: the socket is dead", self.timing.dead_after.as_secs());
            self.drop_socket(Why::Dead).await;
        }
        let missed = self.socket.as_ref().and_then(|s| s.live.probe_missed_at()).is_some_and(|at| now >= at);
        if missed {
            if let Some(s) = self.socket.as_mut() {
                s.live.probe_given_up();
            }
            // A socket the app is closing is not raced: the new one would outlive the suspend.
            if self.attempt.is_none() && self.suspending.is_none() {
                hollow_log!("[HOLLOW-WS] No answer to the probe: racing a new socket");
                self.start_attempt(Purpose::Race);
            }
        }
        let ack_due = self.socket.as_ref().is_some_and(|s| s.session)
            && self.inbound.ack_due_at(&self.timing).is_some_and(|at| now >= at);
        if ack_due {
            self.send_ack().await;
        }
    }

    /// The heartbeat tick: also where a machine that slept is noticed, because the
    /// monotonic clock stood still while the wall clock ran (section 9.5).
    async fn on_beat(&mut self, now: Instant) {
        let reading = Clocks { wall_ms: super::frame_auth::now_ms(), mono: now };
        let slept = self.clocks.slept(&reading, &self.timing);
        self.clocks = reading;
        self.next_beat = now + self.beat_every();
        if slept {
            hollow_log!("[HOLLOW-WS] The clocks drifted apart: the machine slept");
            self.nudge("wake", false).await;
        } else if self.socket.is_some() && !self.moving() {
            self.beat().await;
        }
    }

    /// How often to beat now: the background interval only while no call is live.
    fn beat_every(&self) -> Duration {
        self.timing.heartbeat_for(self.background, (self.realtime)())
    }

    // -- Controls --

    async fn on_control(&mut self, ctl: Control) {
        match ctl {
            Control::Nudge { reason, external } => self.nudge(&reason, external).await,
            Control::Background(background) => {
                // Back on the screen: what the relay held for us while away is told apart
                // from what it had not written yet (the phone's 18+ hold waits on it).
                if self.background && !background {
                    self.push(WsCommand::Flush);
                }
                self.background = background;
                if background {
                    self.rooms.audit.pause();
                }
                self.next_beat = Instant::now() + self.beat_every();
                if !self.sync_flag().await {
                    return;
                }
                if !background {
                    self.nudge("foreground", true).await;
                }
            }
            Control::Suspend(done) => self.begin_suspend(done),
            // A call starting brings the next beat forward; one ending lets the beat after
            // the next one slow down.
            Control::Realtime => self.next_beat = self.next_beat.min(Instant::now() + self.beat_every()),
        }
    }

    /// Section 9.6: a socket that spoke in the quiet window is fine; otherwise probe it
    /// and race a new socket on a miss. With no socket, connect now. A nudge resets the
    /// backoff, except after a refusal: then only one network change per refusal does,
    /// so focus and push wakes cannot spend the address's new-connection allowance.
    /// While the app keeps the socket closed, only its coming back counts.
    async fn nudge(&mut self, reason: &str, external: bool) {
        // A refused login is asked again only by its quiet retry or the person.
        if self.login_denied.is_some() {
            return;
        }
        let reopens = relay_session::ends_suspend(reason, external);
        if self.suspended || self.suspending.is_some() {
            if !reopens {
                return;
            }
            self.suspended = false;
            if let Some(s) = self.suspending.take() {
                let _ = s.done.send(());
            }
        }
        let skips_backoff = !self.refused || (reason == "network" && !self.refusal_retried);
        if skips_backoff {
            self.refusal_retried |= self.refused;
            self.backoff.reset();
        }
        let now = Instant::now();
        if self.socket.is_some() {
            // One probe or one new socket at a time, however many nudges arrive.
            if self.attempt.is_some() {
                return;
            }
            if reason == "network" && self.route_moved() {
                hollow_log!("[HOLLOW-WS] Nudge (network): the relay is routed elsewhere now, moving the session");
                self.start_attempt(Purpose::Move);
                return;
            }
            if !self.socket.as_ref().is_some_and(|s| s.live.wants_probe(now, &self.timing)) {
                return;
            }
            hollow_log!("[HOLLOW-WS] Nudge ({reason}): probing the socket");
            if self.beat().await
                && let Some(socket) = self.socket.as_mut()
            {
                socket.live.probe_sent(now, &self.timing);
            }
            return;
        }
        if !skips_backoff {
            return;
        }
        // Nothing, focus, push or a network change included, dials before a breaker pause ends.
        let paused = self.cooldown_until.is_some_and(|c| c > now);
        match &self.attempt {
            Some(a) if !paused && now.saturating_duration_since(a.started) >= self.timing.nudge_quiet => {
                hollow_log!("[HOLLOW-WS] Nudge ({reason}): starting the connect over");
                self.attempt = None;
                self.start_attempt(Purpose::Connect);
            }
            Some(_) => {}
            None if paused => {}
            None => {
                hollow_log!("[HOLLOW-WS] Nudge ({reason}): connecting now");
                self.drain_at = None;
                self.reconnect_at = Some(now);
            }
        }
    }

    /// Plan 3.7: whether the OS would now reach the relay from another local address than
    /// the live socket's (a better network appeared). Only a session socket moves: on a
    /// relay without sessions a new socket is a fresh login that drops what is in flight on
    /// the old one, so there a network change is only probed.
    fn route_moved(&self) -> bool {
        let Some(socket) = &self.socket else { return false };
        let Some((local, relay)) = socket.path else { return false };
        socket.session
            && self.sid.is_some()
            && (self.route)(relay).is_some_and(|ip| ip.to_canonical() != local.ip().to_canonical())
    }

    fn begin_suspend(&mut self, done: oneshot::Sender<()>) {
        if self.socket.is_none() {
            self.suspended = true;
            self.attempt = None;
            self.reconnect_at = None;
            self.drain_at = None;
            hollow_log!("[HOLLOW-WS] Suspended with no socket open");
            let _ = done.send(());
            return;
        }
        if self.beside() {
            self.attempt = None;
        }
        if let Some(previous) = self.suspending.take() {
            let _ = previous.done.send(());
        }
        self.suspending = Some(Suspending { until: Instant::now() + self.timing.suspend_wait, done, asked: false });
    }

    /// Once the queue is written and the relay acked it all (or right away without a
    /// session), close; a heartbeat asks the relay for its count instead of waiting for
    /// its ack timer.
    async fn check_suspend(&mut self) {
        let Some(session) = self.socket.as_ref().map(|s| s.session) else { return };
        let Some(asked) = self.suspending.as_ref().map(|s| s.asked) else { return };
        if self.out.has_unwritten() || !self.resend.is_empty() {
            return;
        }
        if !session || self.out.all_acked() {
            self.finish_suspend().await;
        } else if !asked {
            if let Some(s) = self.suspending.as_mut() {
                s.asked = true;
            }
            self.beat().await;
        }
    }

    async fn finish_suspend(&mut self) {
        let unacked_in = self.socket.as_ref().is_some_and(|s| s.session) && self.inbound.ack_due_at(&self.timing).is_some();
        if unacked_in && !self.send_ack().await {
            return;
        }
        if self.socket.is_some() {
            self.drop_socket(Why::Suspend).await;
        } else if let Some(s) = self.suspending.take() {
            self.suspended = true;
            let _ = s.done.send(());
        }
        hollow_log!("[HOLLOW-WS] Suspended: closed until the next nudge");
    }

    // -- Sockets --

    /// A move only dials and takes the relay's challenge here; it signs in at
    /// [`Self::sign_in_move`], so a slow new path never holds the old socket.
    fn start_attempt(&mut self, purpose: Purpose) {
        match purpose {
            Purpose::Connect => {
                let _ = self.event_tx.send(WsEvent::Connecting { reconnecting: self.attempts > 0 });
                hollow_log!("[HOLLOW-WS] Connecting to {}...", self.dial.url);
            }
            Purpose::Race | Purpose::Move => self.flag.doubt(),
        }
        self.attempts += 1;
        let (dial, timing) = (self.dial.clone(), self.timing.clone());
        let fut: Pin<Box<dyn Future<Output = Result<Step, ConnectError>> + Send>> = if purpose == Purpose::Move {
            Box::pin(async move { challenge(&dial, &timing).await.map(|c| Step::Challenged(Box::new(c))) })
        } else {
            let held = self.sid.clone().map(|sid| (sid, self.inbound.h()));
            Box::pin(async move { open_socket(dial, true, held, timing).await.map(|o| Step::Opened(Box::new(o))) })
        };
        self.attempt = Some(Attempt { fut, purpose, signing: false, started: Instant::now() });
    }

    /// Tells the node the relay clock offset when it moved by a couple of seconds: the
    /// relay sends whole seconds, so smaller moves are noise.
    /// A relay that stopped telling its time (an older one after a switch) is told
    /// once as unknown, so the app drops a warning it can no longer back.
    fn tell_clock(&mut self) {
        let Some(offset_ms) = super::relay_clock::offset_ms() else {
            if self.clock_told.take().is_some() {
                let _ = self.event_tx.send(WsEvent::ClockOffset { offset_ms: None });
            }
            return;
        };
        if self.clock_told.is_some_and(|told| told.abs_diff(offset_ms) < CLOCK_TELL_STEP_MS) {
            return;
        }
        self.clock_told = Some(offset_ms);
        if offset_ms.unsigned_abs() > CLOCK_LOG_ABOVE_MS {
            hollow_log!(
                "[HOLLOW-WS] Our clock is {} s off the relay's (relay minus ours)",
                super::relay_clock::offset_secs(offset_ms)
            );
        }
        let _ = self.event_tx.send(WsEvent::ClockOffset { offset_ms: Some(offset_ms) });
    }

    /// The move's socket has the relay's challenge: sign in with the count of what the old
    /// socket delivered and leave that socket alone from here on. What the relay still
    /// writes into it stays unacked in its ring and comes back once, in the replay.
    fn sign_in_move(&mut self, attempt: Attempt, challenged: Challenged) {
        let held = self.sid.clone().map(|sid| (sid, self.inbound.h()));
        let signing = attempt.purpose == Purpose::Move;
        if signing && let Some(s) = self.socket.as_mut() {
            s.live.pause();
        }
        let (dial, timing) = (self.dial.clone(), self.timing.clone());
        let fut = Box::pin(async move {
            sign_in(&dial, challenged, true, held, &timing).await.map(|o| Step::Opened(Box::new(o)))
        });
        self.attempt = Some(Attempt { fut, purpose: attempt.purpose, signing, started: attempt.started });
    }

    async fn on_attempt(&mut self, result: Result<Step, ConnectError>) {
        let Some(attempt) = self.attempt.take() else { return };
        // The challenge measured the clock even when the login then failed.
        self.tell_clock();
        let result = match result {
            Ok(Step::Challenged(challenged)) => {
                self.sign_in_move(attempt, *challenged);
                return;
            }
            Ok(Step::Opened(opened)) => Ok(*opened),
            Err(e) => Err(e),
        };
        let held = self.sid.is_some();
        let checks = result.as_ref().is_ok_and(|opened| opened.reply.answers_roster_check());
        let floor = result.as_ref().ok().and_then(|opened| opened.reply.client_floor());
        let quiet_directs = result.as_ref().is_ok_and(|opened| opened.reply.takes_quiet_directs());
        let judged = result.and_then(|opened| {
            relay_session::judge(&opened.ask, held, opened.reply)
                .map(|established| (opened.stream, opened.door, established, opened.path))
                .map_err(ConnectError::Other)
        });
        let (stream, door, established, path) = match judged {
            Ok(up) => up,
            Err(e) => {
                hollow_log!("[HOLLOW-WS] Connection failed: {e}");
                if matches!(e, ConnectError::Refused(_) | ConnectError::License(_)) {
                    self.refused = true;
                }
                if let ConnectError::Cooldown(wait) = &e {
                    // Not a refusal: the relay holds the session for the pause and its grace.
                    let until = Instant::now() + *wait;
                    self.cooldown_until = Some(until);
                    self.suspended_at = Some(until);
                }
                match attempt.purpose {
                    // The old socket is still being judged; the dead rule decides it.
                    Purpose::Race => return,
                    Purpose::Move => {
                        if attempt.signing {
                            self.stay_after_failed_move().await;
                        }
                        return;
                    }
                    Purpose::Connect => {}
                }
                // A busy key is still OUR key: the holder is usually our own ghost
                // socket or a sibling device, so keep retrying and tell the UI once
                // per outage; only a refused key stops the client. Only the relay's
                // exact refusal codes count, never text that merely mentions a license.
                match e {
                    // Said once per spell: the UI keeps showing it until a login fails for
                    // another reason or gets in.
                    ConnectError::License(LicenseRefusal::InUse) => {
                        if !self.license_busy_notified {
                            self.license_busy_notified = true;
                            let _ = self.event_tx.send(WsEvent::LicenseError { reason: LicenseRefusal::InUse.code().into() });
                        }
                    }
                    ConnectError::License(refusal) => {
                        hollow_log!("[HOLLOW-WS] License refused, not retrying");
                        let _ = self.event_tx.send(WsEvent::LicenseError { reason: refusal.code().into() });
                        self.stopped = true;
                        return;
                    }
                    ConnectError::Denied(kind) => {
                        self.key_no_longer_full();
                        self.on_login_denied(kind, held);
                        return;
                    }
                    ConnectError::Refused(_) | ConnectError::Other(_) | ConnectError::Cooldown(_) => {
                        self.key_no_longer_full();
                    }
                }
                if !held {
                    let _ = self.event_tx.send(WsEvent::SessionLost);
                }
                self.schedule(Why::Lost);
                return;
            }
        };
        if attempt.purpose != Purpose::Connect {
            // The new socket is up; the old one goes quietly and the relay moves the
            // session over.
            if let Some(old) = self.socket.take() {
                self.forget_socket(&old);
            }
            self.notify(relay_session::on_drop(held));
        }
        // Before the session's own events, so nothing the node does on them asks a relay
        // that no longer answers.
        let _ = self.event_tx.send(WsEvent::RelayRosterCheck { answers: checks });
        self.quiet_directs = quiet_directs;
        self.establish_on(stream, door, established, path, floor).await;
    }

    /// The relay's operator refuses our login or our network: say so once, then wait for
    /// the quiet retry or the person. Nothing is deleted; a session it held is gone.
    fn on_login_denied(&mut self, kind: RelayDenial, held: bool) {
        hollow_log!("[HOLLOW-WS] The relay does not accept this {}: not retrying for now", kind.noun());
        if let RelayDenial::Outdated { floor } = kind {
            hollow_log!("[HOLLOW-WS] The relay admits builds from rank {floor:?} on; this is {}", crate::api::updater::APP_VERSION);
        }
        if self.login_denied.is_none() {
            let _ = self.event_tx.send(WsEvent::RelayDenied { kind });
        }
        self.login_denied = Some(kind);
        if held {
            self.lose_session();
        }
        let _ = self.event_tx.send(WsEvent::SessionLost);
        self.reconnect_at = Some(super::relay_denial::retry_at(Instant::now()));
    }

    /// A move that failed signing in leaves the old socket as it was: read and judged again
    /// from a heartbeat, told the flag the app set meanwhile.
    async fn stay_after_failed_move(&mut self) {
        if self.socket.is_none() {
            return;
        }
        hollow_log!("[HOLLOW-WS] The move failed: staying on the old socket");
        if self.beat().await {
            self.sync_flag().await;
        }
    }

    #[cfg(test)]
    async fn establish(&mut self, stream: WsStream, door: RelaySession, established: Established) {
        self.establish_on(stream, door, established, None, None).await;
    }

    async fn establish_on(
        &mut self,
        stream: WsStream,
        door: RelaySession,
        established: Established,
        path: Option<(SocketAddr, SocketAddr)>,
        floor: Option<u64>,
    ) {
        let now = Instant::now();
        let (write, read) = stream.split();
        match established {
            Established::Fresh { sid, lost, credit, enforced } => {
                if lost {
                    self.lose_session();
                }
                self.notify_up(relay_session::on_established(&Established::Fresh { sid: sid.clone(), lost, credit, enforced }), floor);
                // A relay with a breaker says where it started this session; mirror from
                // there, and wait only if it enforces.
                self.pace = credit.map(|c| relay_pace::Pacer::fresh(c, enforced, now));
                self.pace_at = None;
                self.resend.clear();
                self.join_spend.clear();
                self.breaker_paused = false;
                let session = sid.is_some();
                self.session_door = sid.as_ref().map(|_| door.clone());
                self.sid = sid;
                self.inbound = Inbound::default();
                self.replayed_joins.clear();
                self.keep_flushes();
                self.socket = Some(Socket::new(write, read, door, session, now, path));
                self.flag.fresh_session();
                self.up(now);
                hollow_log!("[HOLLOW-WS] Connected and authenticated ({})", if session { "new session" } else { "no session" });
                self.replay_rooms();
                self.sync_flag().await;
            }
            Established::Resumed { h, gap, reprove, enforced } => {
                let Some(resend) = self.out.resume(h) else {
                    hollow_log!("[HOLLOW-WS] The relay resumed numbers that are not ours: starting a fresh session");
                    self.notify(relay_session::on_resume_refused());
                    self.lose_session();
                    self.backoff.reset();
                    self.reconnect_at = Some(now);
                    return;
                };
                self.notify_up(relay_session::on_established(&Established::Resumed { h, gap, reprove, enforced }), floor);
                if reprove {
                    self.session_door = Some(door.clone());
                }
                self.keep_flushes();
                self.socket = Some(Socket::new(write, read, door, true, now, path));
                self.flag.new_socket();
                self.up(now);
                hollow_log!(
                    "[HOLLOW-WS] Session resumed: {} frame(s) to send again{}",
                    resend.len(),
                    if gap { ", the relay's ring had a gap" } else { "" }
                );
                if let Some(pace) = self.pace.as_mut() {
                    pace.enforce(enforced);
                    if self.breaker_paused {
                        pace.after_breaker(now);
                    } else {
                        if reprove {
                            pace.restored(now);
                        }
                        pace.resumed(self.rooms.joined.len(), now);
                    }
                }
                self.breaker_paused = false;
                self.pace_at = None;
                // Written by the pump, through the pacer, ahead of the reprove joins.
                self.resend = resend.into();
                if reprove {
                    self.reprove_doors();
                }
                // A failed write already took the socket down; nothing follows here.
                let _ = self.sync_flag().await;
            }
        }
    }

    /// A login failed for a reason other than the key, so the status stops saying the key
    /// is full (#153 review item 4).
    fn key_no_longer_full(&mut self) {
        if std::mem::take(&mut self.license_busy_notified) {
            let _ = self.event_tx.send(WsEvent::LicenseError { reason: LICENSE_KEY_NOT_FULL.into() });
        }
    }

    fn up(&mut self, now: Instant) {
        self.login_denied = None;
        self.cooldown_until = None;
        self.backoff.reset();
        self.license_busy_notified = false;
        self.reconnect_at = None;
        self.suspended_at = None;
        self.refused = false;
        self.refusal_retried = false;
        self.next_beat = now + self.beat_every();
    }

    /// The session is gone: its unacked data waits for the next one, its numbers and
    /// joins start over.
    fn lose_session(&mut self) {
        self.pace = None;
        self.pace_at = None;
        self.resend.clear();
        self.join_spend.clear();
        self.rooms.audit.clear();
        self.out.lose_session();
        self.inbound = Inbound::default();
        self.suspended_at = None;
        self.sid = None;
        self.session_door = None;
        self.replayed_joins.clear();
    }

    fn forget_socket(&mut self, socket: &Socket) {
        if !socket.session {
            self.replayed_joins.clear();
        }
        if !socket.flushes.is_empty() {
            self.push(WsCommand::Flush);
        }
    }

    /// A socket replaced with a flush unanswered asks again on the next one.
    fn keep_flushes(&mut self) {
        if self.socket.as_ref().is_some_and(|s| !s.flushes.is_empty()) {
            self.push(WsCommand::Flush);
        }
    }

    async fn drop_socket(&mut self, why: Why) {
        let Some(socket) = self.socket.take() else { return };
        self.forget_socket(&socket);
        match why {
            Why::Suspend => goodbye(socket, None, "suspend").await,
            Why::Drain => goodbye(socket, None, "drain").await,
            _ => drop(socket),
        }
        self.notify(relay_session::on_drop(self.sid.is_some()));
        if self.sid.is_some() {
            self.suspended_at.get_or_insert_with(Instant::now);
        }
        // An attempt beside the socket that went is now the one that brings it back.
        if let Some(a) = self.attempt.as_mut() {
            a.purpose = Purpose::Connect;
            a.signing = false;
        }
        if let Some(s) = self.suspending.take() {
            self.suspended = true;
            let _ = s.done.send(());
        }
        self.schedule(why);
    }

    /// When to try again: at once after a dead path or a failed write, when the
    /// relay's drain hint says, else after the backoff; never while suspended.
    fn schedule(&mut self, why: Why) {
        if self.suspended {
            self.reconnect_at = None;
            return;
        }
        let now = Instant::now();
        let at = match why {
            Why::Dead | Why::SendFailed | Why::Drain => {
                self.backoff.reset();
                self.drain_at = None;
                now
            }
            Why::Lost | Why::Suspend => match self.drain_at.take() {
                Some(at) => at,
                None => now + self.retry_wait(),
            },
        };
        self.reconnect_at = Some(self.cooldown_until.map_or(at, |c| at.max(c)));
    }

    fn retry_wait(&mut self) -> Duration {
        // A call riding on this socket retries at a steady short interval and does
        // NOT let the ladder climb, so an ICE restart can be delivered inside the
        // call's hold-open window. See REALTIME_ACTIVE.
        // A refusal climbs the ladder even then: retrying sooner only spends the
        // address's new-connection allowance.
        let realtime = (self.realtime)();
        if realtime && !self.refused {
            self.backoff.reset();
            return self.timing.realtime_retry;
        }
        let mut roll = [0u8; 8];
        let _ = getrandom::fill(&mut roll);
        let since = self.suspended_at.map(|at| at.elapsed());
        let cap = relay_session::backoff_cap(&self.timing, self.sid.is_some(), since, self.refused);
        let ladder = self.backoff.next_within(u64::from_le_bytes(roll), &self.timing, cap);
        if realtime { ladder.max(self.timing.realtime_retry) } else { ladder }
    }

    /// The node is shutting down: end the session so the relay hands its ring to the
    /// offline buffer now instead of after the grace window.
    async fn shutdown(&mut self) {
        hollow_log!("[HOLLOW-WS] Command channel closed: shutting down the WS client task");
        if let Some(socket) = self.socket.take() {
            let end = socket.session.then_some(relay_session::END);
            goodbye(socket, end, "end").await;
        }
    }
}

/// Close a socket on purpose: an optional last frame, the close frame, then the relay's
/// close reply, so the goodbye is read rather than lost to a reset of a socket closed
/// with unread data in it. Frames still arriving are not counted: the relay resends
/// them on resume.
async fn goodbye(mut socket: Socket, last: Option<&'static str>, reason: &'static str) {
    if let Some(text) = last
        && bounded_send_within(&mut socket.write, Message::Text(text.into()), GOODBYE_WRITE_TIMEOUT).await.is_err()
    {
        return;
    }
    let close = CloseFrame { code: CloseCode::Normal, reason: reason.into() };
    if bounded_send_within(&mut socket.write, Message::Close(Some(close)), GOODBYE_WRITE_TIMEOUT).await.is_err() {
        return;
    }
    let _ = tokio::time::timeout(GOODBYE_WRITE_TIMEOUT, async {
        while let Some(Ok(msg)) = socket.read.next().await {
            if matches!(msg, Message::Close(_)) {
                break;
            }
        }
    })
    .await;
}

/// Room state ranks last in the prune; a sealed live-only frame first once its
/// receiver would refuse it.
impl Queued for WsCommand {
    fn bytes(&self) -> usize {
        const OVERHEAD: usize = 128;
        let payload = match self {
            WsCommand::SendToRoom { data, .. }
            | WsCommand::SendDirect { data, .. }
            | WsCommand::SendDirectImage { data, .. }
            | WsCommand::SendBinaryDirect { data, .. }
            | WsCommand::SendToRoomTopic { data, .. }
            | WsCommand::SendChannelDirect { data, .. } => data.len(),
            WsCommand::Carry { json, .. } => json.len(),
            WsCommand::SetPushPrefs { prefs_json, .. } => prefs_json.len(),
            WsCommand::MuteSiblings { servers, .. } => 96 + 43 * servers.len(),
            WsCommand::KillDeposit { blob, .. } => blob.len(),
            WsCommand::JoinInbox { .. } | WsCommand::LockPut { .. } => 4096,
            _ => 0,
        };
        OVERHEAD + payload
    }

    fn class(&self) -> Class {
        match self {
            WsCommand::JoinRoom { .. }
            | WsCommand::JoinInbox { .. }
            | WsCommand::LeaveRoom { .. }
            | WsCommand::Subscribe { .. }
            | WsCommand::SetDoor { .. }
            | WsCommand::SetOfflineBuffer { .. } => Class::RoomState,
            WsCommand::SendToRoom { data, .. }
            | WsCommand::SendDirect { data, .. }
            | WsCommand::SendDirectImage { data, .. }
            | WsCommand::SendBinaryDirect { data, .. }
            | WsCommand::SendToRoomTopic { data, .. }
            | WsCommand::SendChannelDirect { data, .. } => sealed_class(data),
            _ => Class::Ordinary,
        }
    }

    fn frame_class(frame: &Frame) -> Class {
        match frame {
            Frame::Binary(bytes) => binary_payload(bytes).map(sealed_class).unwrap_or(Class::Ordinary),
            Frame::Text(_) => Class::Ordinary,
        }
    }
}

/// How the prune ranks a sealed payload: a live-only message (`HavenMessage::live_only`)
/// with its seal time, else ordinary.
fn sealed_class(payload: &[u8]) -> Class {
    let Some((sealed_ms, body)) = sealed_parts(payload) else { return Class::Ordinary };
    match serde_json::from_slice::<super::types::HavenMessage>(body) {
        Ok(msg) if msg.live_only() => Class::LiveOnly { sealed_ms },
        _ => Class::Ordinary,
    }
}

/// The seal time and body of a frame `frame_auth::seal` made, unchecked: only for
/// ranking our own queued frames.
fn sealed_parts(frame: &[u8]) -> Option<(i64, &[u8])> {
    let rest = frame.strip_prefix(&super::frame_auth::MAGIC[..])?;
    let ts_ms = i64::from_be_bytes(rest.get(..8)?.try_into().ok()?);
    let rest = rest.get(8 + super::frame_auth::NONCE_LEN..)?;
    let (&route_len, rest) = rest.split_first()?;
    Some((ts_ms, rest.get(route_len as usize + SEAL_SIG_LEN..)?))
}

/// The peer payload of a client binary frame: what follows its NUL-ended fields.
fn binary_payload(frame: &[u8]) -> Option<&[u8]> {
    let (&op, mut rest) = frame.split_first()?;
    let fields = match op {
        0x03 => 1,
        0x02 | 0x04 | 0x07 | 0x08 | 0x0B => 2,
        0x09 => 3,
        _ => return None,
    };
    for _ in 0..fields {
        let at = rest.iter().position(|&b| b == 0)?;
        rest = &rest[at + 1..];
    }
    if op == 0x09 {
        rest = rest.get(1..)?;
    }
    Some(rest)
}

fn binary_frame(op: u8, fields: &[&str], data: &[u8]) -> Frame {
    let mut frame = Vec::with_capacity(1 + fields.iter().map(|f| f.len() + 1).sum::<usize>() + data.len());
    frame.push(op);
    for field in fields {
        frame.extend_from_slice(field.as_bytes());
        frame.push(0x00);
    }
    frame.extend_from_slice(data);
    Frame::Binary(frame.into())
}

/// The frame a command becomes on the wire; None for one that writes nothing. Joins
/// and leaves are rendered by the client, which proves doors and drops repeats.
fn command_frame(cmd: &WsCommand) -> Option<Frame> {
    let json = |v: serde_json::Value| Some(Frame::text(v.to_string()));
    match cmd {
        WsCommand::SendBinaryDirect { room_code, target_peer, data, .. } => Some(binary_frame(0x02, &[room_code, target_peer], data)),
        WsCommand::SendToRoom { room_code, data } => Some(binary_frame(0x03, &[room_code], data)),
        WsCommand::SendDirect { room_code, target_peer, data, .. } => Some(binary_frame(0x04, &[room_code, target_peer], data)),
        // Same layout as 0x04, but 0x08 tells the relay this direct carries an inlined
        // image, so the image cap applies to its offline buffer.
        WsCommand::SendDirectImage { room_code, target_peer, data } => Some(binary_frame(0x08, &[room_code, target_peer], data)),
        WsCommand::SendToRoomTopic { room_code, topic, data } => Some(binary_frame(0x07, &[room_code, topic], data)),
        // [0x09][room\0][target\0][channel\0][flags:1][payload]; flags bit0 = mention.
        // The payload may be empty (a push trigger only).
        WsCommand::SendChannelDirect { room_code, target_peer, channel_id, mention, data } => {
            let mut flagged = Vec::with_capacity(1 + data.len());
            flagged.push(if *mention { 0x01 } else { 0x00 });
            flagged.extend_from_slice(data);
            Some(binary_frame(0x09, &[room_code, target_peer, channel_id], &flagged))
        }
        WsCommand::CheckPeers { peers, rooms } => json(serde_json::json!({ "type": "check_peers", "peers": peers, "rooms": rooms })),
        WsCommand::DiscoverPeers { room_code } => {
            json(serde_json::json!({ "type": "discover_peers", "room": room_code, "digest": true }))
        }
        WsCommand::RosterCheck { room_code, master, device, n } => json(serde_json::json!({
            "type": "roster_check", "room": room_code, "master": master, "device": device, "n": n
        })),
        WsCommand::GetTurnCredentials => json(serde_json::json!({ "type": "get_turn_credentials" })),
        WsCommand::GetMediaForwarder => json(serde_json::json!({ "type": "get_media_forwarder" })),
        WsCommand::Subscribe { room_code, topics } => {
            json(serde_json::json!({ "type": "subscribe", "room": room_code, "topics": topics }))
        }
        WsCommand::ClaimNickname { nickname, master, claim } => json(serde_json::json!({
            "type": "claim_nickname",
            "nickname": nickname,
            "master": master,
            "master_key": claim.master_key,
            "ts": claim.ts_ms,
            "sig": claim.sig,
        })),
        WsCommand::ReleaseNickname => json(serde_json::json!({ "type": "release_nickname" })),
        WsCommand::ResolveNickname { nickname } => json(serde_json::json!({ "type": "resolve_nickname", "nickname": nickname })),
        WsCommand::ClaimLinkCode { code } => json(serde_json::json!({ "type": "claim_link_code", "code": code })),
        WsCommand::ReleaseLinkCode => json(serde_json::json!({ "type": "release_link_code" })),
        WsCommand::ResolveLinkCode { code } => json(serde_json::json!({ "type": "resolve_link_code", "code": code })),
        WsCommand::RegisterPushToken { token, platform } => {
            json(serde_json::json!({ "type": "register_push_token", "token": token, "platform": platform }))
        }
        WsCommand::SetPushPrefs { prefs_json, sib_local, sib_view } => {
            // Embedded as a real JSON object so the relay parses it directly; a
            // malformed prefs string is dropped here.
            let Ok(prefs) = serde_json::from_str::<serde_json::Value>(prefs_json) else {
                hollow_log!("[HOLLOW-WS] SetPushPrefs: invalid prefs JSON, skipped");
                return None;
            };
            let mut frame = serde_json::json!({ "type": "set_push_prefs", "prefs": prefs });
            if *sib_local {
                frame["sib_local"] = serde_json::Value::Bool(true);
            }
            if let Some((at, set_at)) = sib_view {
                frame["sib_view"] = serde_json::json!({ "at": at, "set_at": set_at });
            }
            json(frame)
        }
        // Priced like any heartbeat; `render` writes it with the real count.
        WsCommand::Flush => Some(relay_session::hb_frame(0)),
        WsCommand::MuteSiblings { master, at, set_at, servers } => json(serde_json::json!({
            "type": "mute_siblings",
            "master": master,
            "at": at,
            "set_at": set_at,
            "servers": servers,
        })),
        WsCommand::SetOfflineBuffer { enabled, retention_secs } => json(serde_json::json!({
            "type": "set_offline_buffer",
            "enabled": enabled,
            "retention_secs": retention_secs,
        })),
        WsCommand::ReportUser { target, category } => {
            json(serde_json::json!({ "type": "report", "target": target, "category": category }))
        }
        WsCommand::SetTopicBuffer { room_code, channels, retention_secs, clear, auth } => {
            // Every field the signature covers goes on the wire as signed.
            let mut msg = serde_json::json!({
                "type": "set_topic_buffer",
                "room": room_code,
                "channels": channels,
                "retention_secs": retention_secs,
                "clear": clear,
            });
            if let Some(auth) = auth {
                msg["owner"] = auth.owner.clone().into();
                msg["v"] = 2.into();
                msg["ts"] = auth.ts_ms.into();
                msg["sig"] = auth.sig.clone().into();
            }
            json(msg)
        }
        WsCommand::TopicCatchup { room_code, channel_id, max_age_secs, end } => {
            json(topic_catchup_frame(room_code, channel_id, *max_age_secs, *end))
        }
        WsCommand::KillDeposit { targets, issued_at_ms, blob } => json(serde_json::json!({
            "type": "kill_deposit",
            "targets": targets,
            "issued_at_ms": issued_at_ms,
            "blob": blob,
        })),
        WsCommand::KillAck { signal } => json(kill_ack_frame(signal.as_ref())),
        WsCommand::LockGet { locks } => {
            let locks: Vec<serde_json::Value> = locks
                .iter()
                .map(|(server, owner)| serde_json::json!({ "server": server, "owner": owner }))
                .collect();
            json(serde_json::json!({ "type": "lock_get", "locks": locks }))
        }
        WsCommand::LockPut { server, owner, links } => {
            json(serde_json::json!({ "type": "lock_put", "server": server, "owner": owner, "links": links }))
        }
        WsCommand::UnregisterPushToken => json(serde_json::json!({ "type": "unregister_push_token" })),
        WsCommand::JoinRoom { .. }
        | WsCommand::JoinInbox { .. }
        | WsCommand::LeaveRoom { .. }
        | WsCommand::SetDoor { .. }
        | WsCommand::RoomBound { .. }
        | WsCommand::RoomUnbound { .. }
        | WsCommand::Carry { .. }
        | WsCommand::AfterSave { .. }
        | WsCommand::AfterMlsSave { .. }
        | WsCommand::MlsSaveAgain { .. }
        | WsCommand::AnswerWritten(_)
        | WsCommand::RetryDenied { .. }
        | WsCommand::RefuseRoom { .. } => None,
    }
}

/// Keep (or forget) the door of `room`; whether it changed.
fn remember_door(doors: &mut HashMap<String, DoorSecret>, room: &str, door: Option<DoorSecret>) -> bool {
    match door {
        Some(door) => doors.insert(room.to_string(), door.clone()).is_none_or(|old| *old.0 != *door.0),
        None => doors.remove(room).is_some(),
    }
}

// -- Connection + Auth --

pub(crate) type WsStream = tokio_tungstenite::WebSocketStream<
    tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
>;

/// Why a connect attempt failed. A license refusal is only ever one of the relay's
/// exact codes: a relay's free text can never stop the node or touch the key.
#[derive(Debug)]
pub(crate) enum ConnectError {
    License(LicenseRefusal),
    /// The relay turned the socket away (a 1008 close, `auth_failed`): each such socket
    /// spends its per-address budget, so the next try waits the full backoff.
    Refused(String),
    /// The relay's circuit breaker paused our session: try again after this long. The
    /// session is held meanwhile, so this is no refusal.
    Cooldown(Duration),
    /// The relay's operator refuses this account or this network (`auth_failed` with
    /// one of its exact codes, then a 1008 close).
    Denied(RelayDenial),
    Other(String),
}

/// What a relay's operator refuses at login. Only the relay's exact codes count.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RelayDenial {
    Account,
    Network,
    /// The relay admits only builds from `floor` on (`relay_session::version_rank`), and
    /// this build is older.
    Outdated { floor: Option<u64> },
}

impl RelayDenial {
    pub(crate) fn from_code(code: &str) -> Option<Self> {
        match code {
            "account_denied" => Some(Self::Account),
            "network_denied" => Some(Self::Network),
            "client_outdated" => Some(Self::Outdated { floor: None }),
            _ => None,
        }
    }

    /// The relay's code, which the UI keys its message on.
    pub fn code(self) -> &'static str {
        match self {
            Self::Account => "account_denied",
            Self::Network => "network_denied",
            Self::Outdated { .. } => "client_outdated",
        }
    }

    fn noun(self) -> &'static str {
        match self {
            Self::Account => "account",
            Self::Network => "network",
            Self::Outdated { .. } => "app version",
        }
    }
}

/// The [`WsEvent::LicenseError`] reason that ends a busy-key spell without a login: no relay
/// sends it, so it never reads as a refusal (`LicenseRefusal::from_code`).
pub(crate) const LICENSE_KEY_NOT_FULL: &str = "license_key_not_full";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum LicenseRefusal {
    Invalid,
    InUse,
    Required,
}

impl LicenseRefusal {
    fn from_code(code: &str) -> Option<Self> {
        match code {
            "invalid_license_key" => Some(Self::Invalid),
            "license_key_in_use" => Some(Self::InUse),
            "license_key_required" => Some(Self::Required),
            _ => None,
        }
    }

    /// The relay's code, which the UI keys its message on.
    pub(crate) fn code(self) -> &'static str {
        match self {
            Self::Invalid => "invalid_license_key",
            Self::InUse => "license_key_in_use",
            Self::Required => "license_key_required",
        }
    }
}

impl std::fmt::Display for ConnectError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::License(r) => write!(f, "{}", r.code()),
            Self::Refused(why) => write!(f, "refused by the relay ({why})"),
            Self::Cooldown(wait) => write!(f, "the relay paused this connection for {} s", wait.as_secs().max(1)),
            Self::Denied(kind) => write!(f, "{}", kind.code()),
            Self::Other(e) => write!(f, "{e}"),
        }
    }
}

impl From<String> for ConnectError {
    fn from(e: String) -> Self {
        Self::Other(e)
    }
}

/// The relay host a v2 auth signature names: the host of the URL we dialled,
/// lowercase, no port. Matches the relay's `auth_domain(--domain)`.
pub(crate) fn relay_auth_domain(url: &str) -> Option<String> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let request = url.into_client_request().ok()?;
    let host = request.uri().host()?.to_ascii_lowercase();
    (!host.is_empty()).then_some(host)
}

/// TURN URIs a call config carries: the desktop native ICE list holds 8 servers
/// (`kMaxIceServerSize`), and every trusted leg puts the relay's STUN entry first.
pub(crate) const MAX_TURN_URIS: usize = 7;

/// The TURN/STUN URIs whose host is the relay's own, at most [`MAX_TURN_URIS`]. A
/// relay could otherwise route every call's media, Always-relay calls included,
/// through a server of its choosing; the cap gives every leg and platform one set.
pub(crate) fn turn_uris_on_relay(uris: Vec<String>, relay_host: &str) -> Vec<String> {
    let mut kept: Vec<String> = uris
        .into_iter()
        .filter(|uri| !relay_host.is_empty() && turn_uri_host(uri).is_some_and(|h| h == relay_host))
        .collect();
    if kept.len() > MAX_TURN_URIS {
        hollow_log!("[HOLLOW-WS] Kept {MAX_TURN_URIS} of {} TURN URI(s) on the relay", kept.len());
        kept.truncate(MAX_TURN_URIS);
    }
    kept
}

/// The lowercase host of a `turn:`, `turns:`, `stun:` or `stuns:` URI.
fn turn_uri_host(uri: &str) -> Option<String> {
    let (scheme, rest) = uri.split_once(':')?;
    if !matches!(scheme.to_ascii_lowercase().as_str(), "turn" | "turns" | "stun" | "stuns") {
        return None;
    }
    let rest = rest.split('?').next()?;
    let host = if rest.starts_with('[') {
        &rest[..=rest.find(']')?]
    } else {
        rest.split(':').next()?
    };
    (!host.is_empty()).then(|| host.to_ascii_lowercase())
}

/// The exact bytes a v2 auth signature covers; pinned against the relay's
/// `auth_v2_message` (relay-uws/test/test_auth_frame.cpp). `license_digest` is the
/// lowercase hex SHA-256 of the key, empty without one.
pub(crate) fn auth_v2_message(
    domain: &str,
    nonce: &str,
    peer_id: &str,
    timestamp: u64,
    mode: &str,
    license_digest: &str,
) -> String {
    format!("hollow-ws-auth2\n{domain}\n{nonce}\n{peer_id}\n{timestamp}\n{mode}\n{license_digest}")
}

pub(crate) fn license_digest(key: Option<&str>) -> String {
    use sha2::{Digest, Sha256};
    key.filter(|k| !k.is_empty())
        .map(|k| hex::encode(Sha256::digest(k.as_bytes())))
        .unwrap_or_default()
}

fn is_auth_nonce(nonce: &str) -> bool {
    nonce.len() == 64 && nonce.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

/// Reads the relay's next text frame as an [`AuthReply`], within `limit`, with the
/// frame's kind ([`reply_kind`]) for an error message. A 1008 close is a refusal.
async fn read_auth_reply<S>(read: &mut S, limit: Duration) -> Result<(AuthReply, String), ConnectError>
where
    S: futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin,
{
    let deadline = tokio::time::Instant::now() + limit;
    loop {
        let response = tokio::time::timeout_at(deadline, read.next())
            .await
            .map_err(|_| "Auth timeout".to_string())?
            .ok_or_else(|| "Connection closed before auth response".to_string())?
            .map_err(|e| format!("Read error: {e}"))?;
        let text = match response {
            Message::Text(text) => text,
            Message::Ping(_) | Message::Pong(_) => continue,
            Message::Close(Some(frame)) if frame.code == CloseCode::Policy => {
                return Err(ConnectError::Refused(log_word(&frame.reason)));
            }
            _ => return Err("Unexpected auth response".to_string().into()),
        };
        let kind = reply_kind(&text);
        return match serde_json::from_str::<AuthReply>(&text) {
            Ok(reply) => Ok((reply, kind)),
            Err(_) => Err(format!("Auth rejected: a {kind} frame").into()),
        };
    }
}

/// What a relay frame may say in a log line: its `type`, never the frame itself, which can
/// carry a sid or other session material.
fn reply_kind(text: &str) -> String {
    #[derive(Deserialize)]
    struct Typed {
        #[serde(rename = "type")]
        kind: String,
    }
    serde_json::from_str::<Typed>(text).ok().map(|t| log_word(&t.kind)).unwrap_or_else(|| "unparsable".into())
}

/// Relay text short and plain enough to log (an error code), else `unparsable`. A sid is
/// 32 characters, so it can never pass.
fn log_word(text: &str) -> String {
    let plain = (1..=24).contains(&text.len()) && text.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_' || b == b' ');
    if plain { text.to_string() } else { "unparsable".into() }
}

/// A WebSocket over a TCP stream we opened ourselves, so the stream's options are set
/// before TLS.
async fn dial_websocket(url: &str) -> Result<(WsStream, Option<(SocketAddr, SocketAddr)>), ConnectError> {
    use tokio_tungstenite::tungstenite::client::IntoClientRequest;
    let request = url.into_client_request().map_err(|e| format!("Bad relay URL: {e}"))?;
    let host = request.uri().host().ok_or_else(|| format!("Bad relay URL: {url}"))?;
    let host = host.trim_start_matches('[').trim_end_matches(']').to_string();
    let port = request
        .uri()
        .port_u16()
        .or_else(|| match request.uri().scheme_str() {
            Some("wss") => Some(443),
            Some("ws") => Some(80),
            _ => None,
        })
        .ok_or_else(|| format!("Bad relay URL: {url}"))?;
    let tcp = dial_tcp(&host, port).await?;
    limit_unacked_send_time(&tcp);
    let path = tcp.local_addr().ok().zip(tcp.peer_addr().ok());
    let stream = upgrade(&host, request, tcp).await?;
    Ok((stream, path))
}

/// TLS and the WebSocket upgrade over a connected stream. One that fails or is cut short
/// by the handshake timeout gives the other address family the lead on the next dials
/// (`happy_eyeballs::StallGuard`).
async fn upgrade(
    host: &str,
    request: tokio_tungstenite::tungstenite::handshake::client::Request,
    tcp: tokio::net::TcpStream,
) -> Result<WsStream, String> {
    let stall = super::happy_eyeballs::StallGuard::arm(host, tcp.peer_addr().ok());
    let (stream, _response) = tokio_tungstenite::client_async_tls_with_config(request, tcp, None, extra_trust())
        .await
        .map_err(|e| format!("WebSocket connect failed: {e}"))?;
    stall.upgraded();
    Ok(stream)
}

/// The TCP stream to the relay, raced over every address its name resolves to
/// (`happy_eyeballs`). Debug builds: under the fleet's relay guard marker the race runs
/// over the addresses `fleet_relay_guard::vetted` judged, never the official relay's.
#[cfg(debug_assertions)]
async fn dial_tcp(host: &str, port: u16) -> Result<tokio::net::TcpStream, String> {
    dial_tcp_in(crate::identity::data_dir().ok().as_deref(), host, port).await
}

#[cfg(debug_assertions)]
async fn dial_tcp_in(dir: Option<&std::path::Path>, host: &str, port: u16) -> Result<tokio::net::TcpStream, String> {
    let target = dir.and_then(dial_override_in).unwrap_or_else(|| format!("{host}:{port}"));
    let addrs = if dir.is_some_and(crate::node::fleet_relay_guard::armed_in) {
        crate::node::fleet_relay_guard::vetted(host, &target)
            .await
            .inspect_err(|e| hollow_log!("[HOLLOW-WS] {e}"))?
    } else {
        resolve(&target).await?
    };
    race_relay(host, addrs).await
}

#[cfg(not(debug_assertions))]
async fn dial_tcp(host: &str, port: u16) -> Result<tokio::net::TcpStream, String> {
    race_relay(host, resolve(&format!("{host}:{port}")).await?).await
}

async fn resolve(target: &str) -> Result<Vec<SocketAddr>, String> {
    let found = tokio::net::lookup_host(target).await.map_err(|e| format!("WebSocket connect failed: {e}"))?;
    Ok(found.collect())
}

async fn race_relay(host: &str, addrs: Vec<SocketAddr>) -> Result<tokio::net::TcpStream, String> {
    use super::happy_eyeballs::{order_for, race, STAGGER};
    let (tcp, attempt) = race(order_for(host, addrs), STAGGER, tokio::net::TcpStream::connect)
        .await
        .map_err(|e| format!("WebSocket connect failed: {e}"))?;
    if attempt > 0 {
        let won = tcp.peer_addr().map(|a| a.to_string()).unwrap_or_default();
        hollow_log!("[HOLLOW-WS] relay dial: attempt {} ({won}) answered first", attempt + 1);
    }
    Ok(tcp)
}

/// Debug builds only: a `relay_ca.pem` in the data dir is trusted beside the public
/// roots, so the fleet can put a test relay behind the relay's own name.
#[cfg(debug_assertions)]
fn extra_trust() -> Option<tokio_tungstenite::Connector> {
    extra_trust_in(&crate::identity::data_dir().ok()?)
}

/// A release build looks for no data dir on a dial (identity::data_dir creates it).
#[cfg(not(debug_assertions))]
fn extra_trust() -> Option<tokio_tungstenite::Connector> {
    None
}

/// A release build never opens the file, whatever lies in the data dir.
#[cfg(all(test, not(debug_assertions)))]
fn extra_trust_in(_dir: &std::path::Path) -> Option<tokio_tungstenite::Connector> {
    None
}

#[cfg(debug_assertions)]
fn extra_trust_in(dir: &std::path::Path) -> Option<tokio_tungstenite::Connector> {
    use rustls::pki_types::{CertificateDer, pem::PemObject};
    let pem = std::fs::read(dir.join("relay_ca.pem")).ok()?;
    let mut roots = rustls::RootCertStore::empty();
    roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
    for cert in CertificateDer::pem_slice_iter(&pem) {
        roots.add(cert.ok()?).ok()?;
    }
    let config = rustls::ClientConfig::builder_with_provider(Arc::new(rustls::crypto::ring::default_provider()))
        .with_safe_default_protocol_versions()
        .ok()?
        .with_root_certificates(roots)
        .with_no_client_auth();
    Some(tokio_tungstenite::Connector::Rustls(Arc::new(config)))
}

/// Debug builds only: a `relay_connect` file in the data dir (one `ip:port` line) is
/// dialled instead of the relay, so the fleet can cut one app's path at its proxy.
/// TLS and the auth domain stay the relay's.
#[cfg(debug_assertions)]
fn dial_override_in(dir: &std::path::Path) -> Option<String> {
    let line = std::fs::read_to_string(dir.join("relay_connect")).ok()?;
    let addr = line.trim();
    addr.parse::<std::net::SocketAddr>().is_ok().then(|| addr.to_string())
}

#[cfg(any(target_os = "linux", target_os = "android"))]
fn limit_unacked_send_time(tcp: &tokio::net::TcpStream) {
    if let Err(e) = socket2::SockRef::from(tcp).set_tcp_user_timeout(Some(TCP_USER_TIMEOUT)) {
        hollow_log!("[HOLLOW-WS] TCP_USER_TIMEOUT not set: {e}");
    }
}

#[cfg(not(any(target_os = "linux", target_os = "android")))]
fn limit_unacked_send_time(_tcp: &tokio::net::TcpStream) {}

/// A socket that passed auth, with what it asked and what the relay answered.
struct Opened {
    stream: WsStream,
    door: RelaySession,
    ask: Ask,
    reply: AuthReply,
    path: Option<(SocketAddr, SocketAddr)>,
}

/// Connect, take the relay's challenge and sign in: v3 with a session (resuming
/// `held`) only to a relay that offered sessions and only when `want_session`, else v2.
async fn open_socket(dial: Dial, want_session: bool, held: Option<(String, u64)>, timing: Timing) -> Result<Opened, ConnectError> {
    let challenged = challenge(&dial, &timing).await?;
    sign_in(&dial, challenged, want_session, held, &timing).await
}

/// A socket holding the relay's challenge, not signed in yet.
struct Challenged {
    write: WsSink,
    read: SplitStream<WsStream>,
    /// The challenge and the relay's door key, which this socket's door proofs cover.
    door: RelaySession,
    offered: bool,
    /// The relay's clock the challenge carried, and when it arrived.
    relay_now: Option<u64>,
    arrived: Instant,
    path: Option<(SocketAddr, SocketAddr)>,
}

/// Connect (TCP, TLS, the upgrade) and take the relay's challenge.
async fn challenge(dial: &Dial, timing: &Timing) -> Result<Challenged, ConnectError> {
    let domain = relay_auth_domain(&dial.url).ok_or_else(|| format!("Bad relay URL: {}", dial.url))?;
    let (stream, path) = tokio::time::timeout(timing.handshake, dial_websocket(&dial.url))
        .await
        .map_err(|_| "WebSocket connect timed out".to_string())??;
    let (mut write, mut read) = stream.split();

    let hello = serde_json::to_string(&ClientMsg::AuthHello).map_err(|e| format!("JSON error: {e}"))?;
    bounded_send(&mut write, Message::Text(hello.into()))
        .await
        .map_err(|e| format!("Failed to ask for a challenge: {e}"))?;
    let (challenge, kind) = read_auth_reply(&mut read, timing.auth_reply).await?;
    let arrived = Instant::now();
    let relay_now = challenge.relay_now();
    // Every login measures, fetch sockets too: they reach the same relay, so they can
    // only refresh the offset; one that tells no time leaves none to trust.
    match relay_now {
        Some(secs) => {
            super::relay_clock::observe(secs);
        }
        None => super::relay_clock::forget(),
    }
    let offered = challenge.offers_sessions();
    let (nonce, door_key) = match challenge {
        AuthReply::AuthChallenge { nonce, door_key, .. } if is_auth_nonce(&nonce) => (nonce, door_key),
        // A network the operator refuses is told so before any challenge.
        AuthReply::AuthFailed { error, .. } if RelayDenial::from_code(&error).is_some() => {
            return Err(ConnectError::Denied(RelayDenial::from_code(&error).unwrap_or(RelayDenial::Network)));
        }
        // A relay older than 0.12 answers the hello as a bad auth frame.
        AuthReply::AuthFailed { .. } => {
            return Err("The relay offers no auth challenge (it needs updating)".to_string().into());
        }
        _ => return Err(format!("Auth rejected: a {kind} frame").into()),
    };
    let door = RelaySession { domain, nonce, peer_id: dial.peer_id.clone(), door_key };
    Ok(Challenged { write, read, door, offered, relay_now, arrived, path })
}

/// Sign in on a challenged socket and read the relay's answer.
async fn sign_in(
    dial: &Dial,
    challenged: Challenged,
    want_session: bool,
    held: Option<(String, u64)>,
    timing: &Timing,
) -> Result<Opened, ConnectError> {
    let Challenged { mut write, mut read, door, offered, relay_now, arrived, path } = challenged;
    let (domain, nonce) = (door.domain.clone(), door.nonce.clone());
    let ask = Ask::choose(offered && want_session, dial.fetch, held.as_ref().map(|(sid, in_h)| (sid.as_str(), *in_h)));
    let local_secs = u64::try_from(super::relay_clock::local_ms() / 1000).unwrap_or_default();
    let timestamp = super::relay_clock::login_secs(relay_now, arrived.elapsed(), local_secs);
    let mode = if dial.fetch { "fetch" } else { "full" };
    let digest = license_digest(dial.license_key.as_deref());
    let session = ask.session_field();
    let sign_payload = match &session {
        Some((field, in_h)) => {
            relay_session::auth_v3_message(&domain, &nonce, &dial.peer_id, timestamp, mode, &digest, field, *in_h)
        }
        None => auth_v2_message(&domain, &nonce, &dial.peer_id, timestamp, mode, &digest),
    };
    let keypair = crate::identity::native_identity::NativeKeypair::from_protobuf_encoding(&dial.keypair_proto)
        .map_err(|e| format!("Failed to decode keypair: {e}"))?;
    let signature = base64::engine::general_purpose::STANDARD.encode(keypair.sign(sign_payload.as_bytes()));

    let auth = ClientMsg::Auth {
        v: if session.is_some() { 3 } else { 2 },
        peer_id: dial.peer_id.clone(),
        public_key: dial.pub_key_b64.clone(),
        timestamp,
        nonce,
        domain,
        signature,
        license_key: dial.license_key.as_deref().filter(|k| !k.is_empty()).map(str::to_string),
        fetch: dial.fetch,
        in_h: session.as_ref().map(|(_, in_h)| *in_h),
        session: session.map(|(field, _)| field),
        app: Some(crate::api::updater::APP_VERSION.to_string()),
    };
    let auth_json = serde_json::to_string(&auth).map_err(|e| format!("JSON error: {e}"))?;
    bounded_send(&mut write, Message::Text(auth_json.into()))
        .await
        .map_err(|e| format!("Failed to send auth: {e}"))?;

    match read_auth_reply(&mut read, timing.auth_reply).await? {
        (reply @ AuthReply::AuthFailed { .. }, _) if relay_session::cooldown(&reply).is_some() => {
            Err(ConnectError::Cooldown(relay_session::cooldown(&reply).unwrap_or_default()))
        }
        (AuthReply::AuthFailed { error, client_floor, .. }, _) => Err(match (RelayDenial::from_code(&error), LicenseRefusal::from_code(&error)) {
            (Some(RelayDenial::Outdated { .. }), _) => ConnectError::Denied(RelayDenial::Outdated {
                floor: client_floor.as_ref().and_then(|v| v.as_str()).and_then(relay_session::version_rank),
            }),
            (Some(denial), _) => ConnectError::Denied(denial),
            (None, Some(refusal)) => ConnectError::License(refusal),
            (None, None) => ConnectError::Refused(log_word(&error)),
        }),
        (AuthReply::AuthChallenge { .. }, kind) => Err(format!("Auth rejected: a {kind} frame").into()),
        (reply, _) => {
            let stream = read.reunite(write).map_err(|e| format!("Reunite error: {e}"))?;
            Ok(Opened { stream, door, ask, reply, path })
        }
    }
}

/// What every join says of how presence reaches us: in batches. The relay also reads it as
/// the mark of an app since 0.14 and refuses a join without it (relay `old_clients.h`).
pub(crate) const PRESENCE_V: u8 = 2;

/// The join the push fetch and the forwarder send, outside the node's own loop.
pub(crate) fn plain_join_text(room: &str) -> String {
    let join = ClientMsg::Join { room: room.to_string(), inbox_roster: None, door_proof: None, pv: Some(PRESENCE_V), have: None };
    serde_json::to_string(&join).unwrap_or_default()
}

/// A signed-in socket for the push fetch and the forwarder: today's v2 frame, never a
/// session, whatever the relay offers.
pub(crate) async fn connect_and_auth(
    url: &str,
    peer_id: &str,
    keypair_proto: &[u8],
    pub_key_b64: &str,
    license_key: Option<&str>,
    fetch: bool,
) -> Result<WsStream, ConnectError> {
    let dial = Dial {
        url: url.to_string(),
        peer_id: peer_id.to_string(),
        keypair_proto: keypair_proto.to_vec(),
        pub_key_b64: pub_key_b64.to_string(),
        license_key: license_key.map(str::to_string),
        fetch,
    };
    let opened = open_socket(dial, false, None, Timing::default()).await?;
    match opened.reply {
        AuthReply::AuthOk { .. } => Ok(opened.stream),
        _ => Err("Auth rejected: an answer for a session nobody asked for".to_string().into()),
    }
}

// -- Writes --

/// Bounded socket write, the ONLY way this module writes to the sink. See
/// WRITE_TIMEOUT for why an unbounded `send` can freeze the entire client loop
/// with the liveness watchdog unable to run. A timeout is reported as an error
/// string, so every `Err -> reconnect` path handles it exactly like a dead socket.
async fn bounded_send(write: &mut WsSink, msg: Message) -> Result<(), String> {
    bounded_send_within(write, msg, WRITE_TIMEOUT).await
}

async fn bounded_send_within(write: &mut WsSink, msg: Message, limit: Duration) -> Result<(), String> {
    match tokio::time::timeout(limit, write.send(msg)).await {
        Ok(Ok(())) => Ok(()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err(format!("write timed out after {}s: connection wedged", limit.as_secs())),
    }
}

// -- Binary frame parsing --

fn parse_binary_relay_frame(data: &[u8]) -> Option<(String, String, Vec<u8>)> {
    let room_nul = data.iter().position(|&b| b == 0)?;
    let room = std::str::from_utf8(&data[..room_nul]).ok()?.to_string();
    let peer_start = room_nul + 1;
    if peer_start >= data.len() { return None; }
    let peer_nul = data[peer_start..].iter().position(|&b| b == 0)? + peer_start;
    let from = std::str::from_utf8(&data[peer_start..peer_nul]).ok()?.to_string();
    let payload = data[peer_nul + 1..].to_vec();
    Some((room, from, payload))
}

fn dispatch_binary(event_tx: &mpsc::UnboundedSender<WsEvent>, data: &[u8]) {
    if data.len() <= 3 {
        return;
    }
    let event = match data[0] {
        0x02 => parse_binary_relay_frame(&data[1..]).map(|(room, from, data)| WsEvent::BinaryDirect { room, from, data }),
        0x05 => parse_binary_relay_frame(&data[1..]).map(|(room, from, data)| WsEvent::Message { room, from, topic: None, data }),
        0x06 => parse_binary_relay_frame(&data[1..]).map(|(room, from, data)| WsEvent::DirectMessage { room, from, data }),
        // Topic broadcast: [0x08][room\0][topic\0][sender\0][payload]
        0x08 => {
            let rest = &data[1..];
            rest.iter().position(|&b| b == 0).and_then(|room_end| {
                let room = String::from_utf8_lossy(&rest[..room_end]).to_string();
                let after_room = &rest[room_end + 1..];
                let topic_end = after_room.iter().position(|&b| b == 0)?;
                let topic = String::from_utf8_lossy(&after_room[..topic_end]).to_string();
                let after_topic = &after_room[topic_end + 1..];
                let sender_end = after_topic.iter().position(|&b| b == 0)?;
                let from = String::from_utf8_lossy(&after_topic[..sender_end]).to_string();
                Some(WsEvent::Message { room, from, topic: Some(topic), data: after_topic[sender_end + 1..].to_vec() })
            })
        }
        _ => None,
    };
    if let Some(event) = event {
        let _ = event_tx.send(event);
    }
}

// -- Server message handling --

/// Presence-audit hooks for the end-to-end test (`presence_e2e.rs`): a `peer_joined`
/// to lose on the way to one client, and every verdict its audits reach.
#[cfg(test)]
pub(crate) mod presence_hooks {
    use super::super::presence_audit::Verdict;
    use std::sync::Mutex;

    pub(crate) static LOSE_JOINED: Mutex<Option<(String, u32)>> = Mutex::new(None);
    pub(crate) static VERDICTS: Mutex<Vec<(String, String, Verdict)>> = Mutex::new(Vec::new());

    pub(super) fn lose(me: &str) -> bool {
        let mut lose = LOSE_JOINED.lock().unwrap_or_else(|e| e.into_inner());
        match lose.as_mut() {
            Some((who, n)) if who == me && *n > 0 => {
                *n -= 1;
                true
            }
            _ => false,
        }
    }

    pub(super) fn note(me: &str, room: &str, verdict: Verdict) {
        VERDICTS.lock().unwrap_or_else(|e| e.into_inner()).push((me.to_string(), room.to_string(), verdict));
    }
}

/// ws_client's reading of presence for the harness MockRelay: its journeys run the real
/// `presence` batches, short `members` answers and the joins a wrong record causes.
#[cfg(test)]
pub(crate) struct PresenceWire {
    rooms: Rooms,
    me: String,
}

#[cfg(test)]
impl PresenceWire {
    pub(crate) fn new(me: &str) -> Self {
        Self { rooms: Rooms::default(), me: me.to_string() }
    }

    /// The events reading `frame` raises, and the rooms this socket then joins again for the list.
    pub(crate) fn read(&mut self, frame: &serde_json::Value) -> (Vec<WsEvent>, Vec<String>) {
        let (tx, mut rx) = mpsc::unbounded_channel();
        if let Ok(msg) = serde_json::from_value::<ServerMsg>(frame.clone()) {
            handle_server_message(&tx, msg, &mut self.rooms, &mut HashMap::new(), "", &self.me, false);
        }
        let mut events = Vec::new();
        while let Ok(e) = rx.try_recv() {
            events.push(e);
        }
        (events, std::mem::take(&mut self.rooms.rejoin_full))
    }

    /// A command the node gave its ws_client.
    pub(crate) fn track(&mut self, cmd: &WsCommand) {
        match cmd {
            WsCommand::JoinRoom { room_code } | WsCommand::JoinInbox { room_code, .. } => {
                self.rooms.joined.insert(room_code.clone());
            }
            WsCommand::LeaveRoom { room_code } => {
                self.rooms.joined.remove(room_code);
                self.rooms.audit.forget(room_code);
            }
            _ => {}
        }
    }

    /// Whether the next join of `room` says `have`.
    pub(crate) fn asks_short(&self, room: &str) -> bool {
        self.rooms.audit.asks_short(room)
    }

    pub(crate) fn audit(&self) -> &super::presence_audit::Audit {
        &self.rooms.audit
    }

    pub(crate) fn forget(&mut self, room: &str) {
        self.rooms.audit.forget(room);
    }

    pub(crate) fn clear(&mut self) {
        self.rooms.audit.clear();
    }
}

/// The room a `room_denied` may refuse, spelled as we joined it: only a server's or a
/// meeting's room we are in or whose lock we asked for (review D12).
fn deniable_ask(rooms: &Rooms, room: &str) -> Option<String> {
    if !super::relay_denial::deniable_room(room) {
        return None;
    }
    let key = super::relay_denial::room_key(room);
    rooms
        .joined
        .iter()
        .find(|joined| super::relay_denial::room_key(joined) == key)
        .cloned()
        .or_else(|| (rooms.lock_asked.contains(&key) || rooms.denied.contains(&key)).then_some(key))
}

/// The most changes one `presence` frame carries (relay `presence_batch.h` MAX_EVENTS).
pub(crate) const PRESENCE_BATCH_MAX: usize = 256;

/// The joins (true) and leaves of a `presence` frame in order, our own id dropped; None when
/// any entry is not "+id"/"-id" with a peer id's shape or the frame is past its bound.
fn expand_presence(ev: &[String], me: &str) -> Option<Vec<(bool, String)>> {
    if ev.len() > PRESENCE_BATCH_MAX {
        return None;
    }
    let mut out = Vec::with_capacity(ev.len());
    for e in ev {
        let joined = match e.as_bytes().first() {
            Some(b'+') => true,
            Some(b'-') => false,
            _ => return None,
        };
        let peer = &e[1..];
        if !super::witness::peer_id_shape(peer) {
            return None;
        }
        if peer != me {
            out.push((joined, peer.to_string()));
        }
    }
    Some(out)
}

fn handle_server_message(
    event_tx: &mpsc::UnboundedSender<WsEvent>,
    msg: ServerMsg,
    rooms: &mut Rooms,
    replayed_joins: &mut HashMap<String, (String, Instant)>,
    relay_host: &str,
    me: &str,
    background: bool,
) {
    let event = match msg {
        ServerMsg::PeerJoined { room, peer_id } => {
            hollow_log!("[HOLLOW-WS] Peer joined {room}: {peer_id}");
            #[cfg(test)]
            if presence_hooks::lose(me) {
                return;
            }
            rooms.audit.on_joined(&room, &peer_id);
            WsEvent::PeerJoined { room, peer_id }
        }
        ServerMsg::PeerLeft { room, peer_id } => {
            hollow_log!("[HOLLOW-WS] Peer left {room}: {peer_id}");
            rooms.audit.on_left(&room, &peer_id);
            WsEvent::PeerLeft { room, peer_id }
        }
        ServerMsg::Presence { room, ev } => {
            // Exactly the single frames it stands for, in order; one bad entry voids it all.
            let Some(changes) = expand_presence(&ev, me) else {
                hollow_log!("[HOLLOW-WS] A presence batch for {room} does not read: re-joining it");
                rooms.ask_full(&room);
                return;
            };
            hollow_log!("[HOLLOW-WS] Presence of {room}: {} changes", changes.len());
            for (joined, peer_id) in changes {
                #[cfg(test)]
                if joined && presence_hooks::lose(me) {
                    continue;
                }
                let ev = if joined {
                    rooms.audit.on_joined(&room, &peer_id);
                    WsEvent::PeerJoined { room: room.clone(), peer_id }
                } else {
                    rooms.audit.on_left(&room, &peer_id);
                    WsEvent::PeerLeft { room: room.clone(), peer_id }
                };
                let _ = event_tx.send(ev);
            }
            return;
        }
        ServerMsg::Members { room, peers, proved, digest, count } => {
            let peers = match (digest, count) {
                (Some(sum), Some(n)) if peers.is_empty() => match rooms.audit.told_matching(&room, sum, n, me) {
                    Some(told) => told,
                    None => {
                        // A frame was lost on the way, or this relay is wrong: ask for the list.
                        hollow_log!("[HOLLOW-WS] Short roster of {room} differs from what we were told: re-joining it");
                        rooms.ask_full(&room);
                        return;
                    }
                },
                _ => peers,
            };
            hollow_log!("[HOLLOW-WS] Room {room} members: {} peers", peers.len());
            rooms.audit.on_members(&room, &peers, me, Instant::now());
            // An open room hides nobody: every roster says where we stand.
            let _ = event_tx.send(WsEvent::DoorStatus { room: room.clone(), proved: proved.unwrap_or(true) });
            WsEvent::RoomMembers { room, peers }
        }
        ServerMsg::TopicCatchupDone { room, channel } => WsEvent::TopicCatchupDone { room, channel },
        ServerMsg::PeerStatus { online, active_rooms } => {
            hollow_log!("[HOLLOW-WS] PeerStatus: {} online, {} active rooms", online.len(), active_rooms.len());
            WsEvent::PeerStatus { online, active_rooms }
        }
        ServerMsg::DiscoveredPeers { room, digest, count, joined } => {
            use super::presence_audit::{Answer, Verdict};
            let answer = match (joined, digest, count) {
                (Some(false), _, _) => Answer::NotJoined,
                (_, Some(sum), Some(count)) => Answer::Digest { sum, count },
                // A list of peers (a relay before 0.13) adds no presence.
                _ => return,
            };
            if background {
                return;
            }
            let now = Instant::now();
            let verdict = rooms.audit.on_answer(&room, answer, rooms.joined.contains(&room), now);
            #[cfg(test)]
            presence_hooks::note(me, &room, verdict);
            match verdict {
                Verdict::Drift => {
                    hollow_log!("[HOLLOW-WS] Presence of {room} differs from what we were told: re-joining it");
                    WsEvent::PresenceDrift { room }
                }
                Verdict::Backoff(wait) => {
                    hollow_log!("[HOLLOW-WS] Presence of {room} still differs after its re-join: next audit in {}s", wait.as_secs());
                    return;
                }
                Verdict::Ignored | Verdict::Same | Verdict::Recheck => return,
            }
        }
        ServerMsg::TurnCredentials { username, password, ttl, uris, error } => {
            if let Some(err) = error {
                // Non-fatal: relay without TURN configured (or guest socket).
                // Calls fall back to STUN-only; the next interval retries.
                hollow_log!("[HOLLOW-WS] TURN credentials unavailable: {err}");
                return;
            }
            let offered = uris.len();
            let uris = turn_uris_on_relay(uris, relay_host);
            if uris.len() < offered {
                hollow_log!("[HOLLOW-WS] Dropped {} TURN URI(s): another host, or past the cap", offered - uris.len());
            }
            if uris.is_empty() {
                return;
            }
            hollow_log!("[HOLLOW-WS] TURN credentials received: {} URI(s), ttl={ttl}s", uris.len());
            WsEvent::TurnCredentials { username, password, ttl, uris }
        }
        ServerMsg::MediaForwarder { peer_id, online, error } => {
            if let Some(err) = error {
                // Non-fatal: relay without a forwarder configured (or guest
                // socket) — clients just keep today's direct+TURN path.
                hollow_log!("[HOLLOW-WS] Media forwarder unavailable: {err}");
                return;
            }
            hollow_log!("[HOLLOW-WS] Media forwarder advertised (online={online})");
            WsEvent::MediaForwarderInfo { peer_id, online }
        }
        ServerMsg::Error { error } => {
            hollow_log!("[HOLLOW-WS] Server error: {error}");
            if error.contains("Too many rooms") {
                let room = rooms.last_join_attempt.take().unwrap_or_default();
                if !room.is_empty() {
                    rooms.joined.remove(&room);
                    rooms.audit.forget(&room);
                    replayed_joins.remove(&room);
                    let _ = event_tx.send(WsEvent::RoomBudgetUpdate { joined: rooms.joined.len() as u32, limit: ROOM_BUDGET_LIMIT });
                    let _ = event_tx.send(WsEvent::RoomCapHit { room });
                }
            }
            return;
        }
        ServerMsg::NicknameClaimed { nickname } => {
            hollow_log!("[HOLLOW-WS] Nickname claimed");
            WsEvent::NicknameClaimed { nickname }
        }
        ServerMsg::NicknameReleased => {
            hollow_log!("[HOLLOW-WS] Nickname released");
            WsEvent::NicknameReleased
        }
        ServerMsg::NicknameError { error, nickname } => {
            hollow_log!("[HOLLOW-WS] Nickname error: {error}");
            WsEvent::NicknameError { error, nickname }
        }
        ServerMsg::NicknameResolved { nickname, peer_id, master_id, master_key, ts, sig } => {
            hollow_log!("[HOLLOW-WS] Nickname resolved");
            let claim = super::nick_claim::NickClaim { master_key, ts_ms: ts, sig };
            WsEvent::NicknameResolved { nickname, peer_id, master_id, claim }
        }
        ServerMsg::LinkCodeClaimed { code } => {
            hollow_log!("[HOLLOW-LINK] Link code claimed");
            WsEvent::LinkCodeClaimed { code }
        }
        ServerMsg::LinkCodeReleased => {
            hollow_log!("[HOLLOW-LINK] Link code released");
            WsEvent::LinkCodeReleased
        }
        ServerMsg::LinkCodeError { error, code } => {
            hollow_log!("[HOLLOW-LINK] Link code error: {error}");
            WsEvent::LinkCodeError { error, code }
        }
        ServerMsg::LinkCodeResolved { code, peer_id } => {
            hollow_log!("[HOLLOW-LINK] Link code resolved");
            WsEvent::LinkCodeResolved { code, peer_id }
        }
        ServerMsg::KillSignal { blob, issued_at_ms, issuer } => {
            // Nothing identifying: the blob is somebody's signed payload and the
            // target is us.
            hollow_log!("[HOLLOW-DESTROY] Kill signal received from the relay");
            WsEvent::KillSignal { blob, signal: KillSignalId { issuer, issued_at_ms } }
        }
        ServerMsg::ReportAck { target, category } => WsEvent::ReportAck { target, category },
        ServerMsg::KillDeposited { stored } => {
            hollow_log!("[HOLLOW-DESTROY] Relay parked {stored} destruction order(s)");
            return;
        }
        ServerMsg::LockChain { server, links, put } => WsEvent::LockChain { server, links, put },
        ServerMsg::RosterChecked { room, master, device, n, roster } => {
            WsEvent::RosterChecked { room, master, device, n, roster: roster.filter(|r| r.is_object()) }
        }
        ServerMsg::RoomDenied { room } => {
            let Some(room) = deniable_ask(rooms, &room) else {
                hollow_log!("[HOLLOW-WS] Ignored a refusal naming a room we never asked for or that no refusal can name");
                return;
            };
            hollow_log!("[HOLLOW-WS] The relay says it does not carry room {room}");
            WsEvent::RoomDenied { room }
        }
        ServerMsg::HbAck { .. } | ServerMsg::Ack { .. } | ServerMsg::Reconnect { .. } => return,
    };

    let _ = event_tx.send(event);
}

#[cfg(test)]
#[path = "ws_client_wire_tests.rs"]
mod wire_tests;

// -- Tests --

/// What a relay can make this client read before anything is trusted: text frames
/// (the auth reply, server messages) and binary frames, each through the code a live
/// socket runs. Built for cargo-fuzz (`rust/hollow_core/fuzz`) and the replay tests.
#[cfg(any(fuzzing, test))]
pub(crate) mod fuzz_hooks {
    use super::*;

    /// Feed `frames` to a fresh client state in order; every event they raise is returned.
    pub(crate) fn relay_frames(frames: &[(bool, &[u8])]) -> Vec<WsEvent> {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        let mut joins = HashMap::new();
        for &(text, data) in frames {
            if text {
                let Ok(text) = std::str::from_utf8(data) else { continue };
                let _ = relay_session::relay_frame_counts(&Frame::text(text.to_string()));
                let _ = reply_kind(text);
                let _ = log_word(text);
                if let Ok(reply) = serde_json::from_str::<AuthReply>(text) {
                    let _ = relay_session::cooldown(&reply);
                    if let AuthReply::AuthFailed { error, .. } = &reply {
                        let _ = LicenseRefusal::from_code(error);
                        let _ = RelayDenial::from_code(error);
                    }
                    let asks = [relay_session::Ask::V2, relay_session::Ask::New, relay_session::Ask::Resume { sid: "s".repeat(43), in_h: 3 }];
                    for (i, ask) in asks.iter().enumerate() {
                        if let Ok(again) = serde_json::from_str::<AuthReply>(text) {
                            let _ = relay_session::judge(ask, i == 2, again);
                        }
                    }
                }
                if let Ok(msg) = serde_json::from_str::<ServerMsg>(text) {
                    handle_server_message(&tx, msg, &mut rooms, &mut joins, "relay.example", "me", false);
                }
            } else {
                let _ = relay_session::relay_frame_counts(&Frame::Binary(data.to_vec().into()));
                let _ = binary_payload(data).map(sealed_class);
                let _ = sealed_parts(data);
                dispatch_binary(&tx, data);
            }
        }
        let mut out = Vec::new();
        while let Ok(event) = rx.try_recv() {
            out.push(event);
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_topic_frame_names_its_topic_and_a_room_frame_none() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        dispatch_binary(&tx, b"\x08room\0chan\0peer\0body");
        dispatch_binary(&tx, b"\x05room\0peer\0body");
        let mut next = || match rx.try_recv() {
            Ok(WsEvent::Message { room, from, topic, data }) => (room, from, topic, data),
            _ => panic!("no message"),
        };
        assert_eq!(next(), ("room".into(), "peer".into(), Some("chan".into()), b"body".to_vec()));
        assert_eq!(next(), ("room".into(), "peer".into(), None, b"body".to_vec()));
    }

    fn feed(tx: &mpsc::UnboundedSender<WsEvent>, rooms: &mut Rooms, background: bool, frame: &str) {
        let mut joins = HashMap::new();
        handle_server_message(tx, serde_json::from_str(frame).unwrap(), rooms, &mut joins, "", "me", background);
    }

    fn digest_answer(room: &str, ids: &[&str]) -> String {
        let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
        let (sum, count) = super::super::presence_audit::digest(ids.iter());
        format!(r#"{{"type":"discovered_peers","room":"{room}","peers":[],"digest":{sum},"count":{count}}}"#)
    }

    fn drifts(rx: &mut mpsc::UnboundedReceiver<WsEvent>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            if let WsEvent::PresenceDrift { room } = ev {
                out.push(room);
            }
        }
        out
    }

    const DENIED: &str = "0123456789abcdef0123456789abcdef01234567";

    fn events(rx: &mut mpsc::UnboundedReceiver<WsEvent>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            match ev {
                WsEvent::LeftRoom { room } => out.push(format!("left {room}")),
                WsEvent::RoomDenied { room } => out.push(format!("denied {room}")),
                other => out.push(other.kind().to_string()),
            }
        }
        out
    }

    /// t14-deny: a refused room leaves every room table, the node hears it left and then
    /// why, and nothing more is written for it until the node asks again.
    #[test]
    fn a_room_denial_purges_the_room_and_blocks_what_follows() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        rooms.joined.insert(DENIED.into());
        rooms.subscriptions.insert(DENIED.into(), vec!["t".into()]);
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"room_denied","room":"{}"}}"#, DENIED.to_ascii_uppercase()));
        assert_eq!(events(&mut rx), [format!("denied {DENIED}")], "our spelling, and nothing changes before the node says so");
        assert!(rooms.joined.contains(DENIED) && rooms.denied.is_empty());
        let mut client = Client::new(
            Dial { url: "wss://relay.example/ws".into(), peer_id: "me".into(), keypair_proto: vec![], pub_key_b64: String::new(), license_key: None, fetch: false },
            Timing::default(),
            tx.clone(),
            false,
        );
        client.rooms = rooms;
        client.enqueue(WsCommand::RefuseRoom { room: DENIED.into() });
        assert_eq!(events(&mut rx), [format!("left {DENIED}"), "RoomBudgetUpdate".to_string()]);
        let rooms = &mut client.rooms;
        assert!(!rooms.joined.contains(DENIED) && !rooms.subscriptions.contains_key(DENIED));
        assert!(rooms.is_denied(DENIED));
        for cmd in [
            WsCommand::JoinRoom { room_code: DENIED.into() },
            WsCommand::Subscribe { room_code: DENIED.into(), topics: vec![] },
            WsCommand::TopicCatchup { room_code: DENIED.into(), channel_id: "c".into(), max_age_secs: 0, end: true },
            WsCommand::SetTopicBuffer { room_code: DENIED.into(), channels: vec![], retention_secs: 0, clear: true, auth: None },
            WsCommand::LockPut { server: DENIED.into(), owner: String::new(), links: vec![] },
            WsCommand::LockGet { locks: vec![(DENIED.into(), String::new())] },
            WsCommand::SendToRoom { room_code: DENIED.into(), data: vec![1] },
        ] {
            assert!(rooms.unrefused(&cmd).is_none(), "{:?} is written", command_frame(&cmd));
        }
        let other = "f".repeat(40);
        let narrowed = rooms.unrefused(&WsCommand::LockGet { locks: vec![(DENIED.into(), String::new()), (other.clone(), String::new())] });
        assert!(matches!(narrowed, Some(Some(WsCommand::LockGet { locks })) if locks == vec![(other.clone(), String::new())]));
        assert!(matches!(rooms.unrefused(&WsCommand::JoinRoom { room_code: other }), Some(None)));
        assert!(matches!(rooms.unrefused(&WsCommand::LeaveRoom { room_code: DENIED.into() }), Some(None)));
    }

    /// t14-deny, review D12: a refusal names only a server's or a meeting's room we joined
    /// or whose lock we asked for; anything else is ignored and the room stays.
    #[test]
    fn a_refusal_of_a_room_no_refusal_can_name_is_ignored() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        let inbox = format!("inbox:{DENIED}");
        let fwd = format!("fwd:{DENIED}");
        for room in [&inbox, &fwd] {
            rooms.joined.insert(room.clone());
        }
        let never_asked = "e".repeat(40);
        for room in [&inbox, &fwd, &never_asked] {
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"room_denied","room":"{room}"}}"#));
        }
        assert!(events(&mut rx).is_empty(), "nothing is refused");
        assert!(rooms.denied.is_empty());
        for room in [&inbox, &fwd] {
            assert!(rooms.joined.contains(room.as_str()), "{room} stays joined");
        }
        // A lock read asks about a server we are not in yet: its refusal counts.
        rooms.note_lock_asked(&never_asked);
        let meeting = format!("conf:{}", "c".repeat(40));
        rooms.joined.insert(meeting.clone());
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"room_denied","room":"{never_asked}"}}"#));
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"room_denied","room":"{meeting}"}}"#));
        assert_eq!(events(&mut rx), [format!("denied {never_asked}"), format!("denied {meeting}")]);
    }

    /// t14-deny: only the relay's exact codes refuse a login; at the challenge and at
    /// sign-in alike they stop the client, never read as a relay needing an update.
    #[test]
    fn only_the_exact_denial_codes_refuse_a_login() {
        assert_eq!(RelayDenial::from_code("account_denied"), Some(RelayDenial::Account));
        assert_eq!(RelayDenial::from_code("network_denied"), Some(RelayDenial::Network));
        for code in ["Account_denied", "account_denied ", "denied", "license_key_in_use", ""] {
            assert_eq!(RelayDenial::from_code(code), None, "{code}");
        }
        assert_eq!(RelayDenial::Account.code(), "account_denied");
        assert_eq!(RelayDenial::Network.code(), "network_denied");
        assert_eq!(LicenseRefusal::from_code("account_denied"), None, "a denial is no license refusal");
    }

    /// g13: the audit asks for a digest, and old asks are gone from the wire. A 0.13.0
    /// relay answers a digest only when asked, and self-hosted relays update late.
    #[test]
    fn an_audit_asks_for_the_digest() {
        let Frame::Text(t) = command_frame(&WsCommand::DiscoverPeers { room_code: "r".into() }).unwrap() else { panic!() };
        let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
        assert_eq!(v, serde_json::json!({ "type": "discover_peers", "room": "r", "digest": true }));
    }

    /// Design ROSTER-CHECK: the ask on the wire, and its answer read back with the
    /// statements only when they are an object.
    #[test]
    fn a_roster_check_asks_and_reads_its_answer() {
        let ask = WsCommand::RosterCheck { room_code: "r".into(), master: "m".into(), device: "d".into(), n: "a1".into() };
        let Frame::Text(t) = command_frame(&ask).unwrap() else { panic!() };
        let v: serde_json::Value = serde_json::from_str(t.as_str()).unwrap();
        assert_eq!(v, serde_json::json!({ "type": "roster_check", "room": "r", "master": "m", "device": "d", "n": "a1" }));
        let read = |text: &str| match serde_json::from_str::<ServerMsg>(text).unwrap() {
            ServerMsg::RosterChecked { roster, .. } => roster.filter(|r| r.is_object()),
            _ => panic!("not a roster_checked"),
        };
        assert!(read(r#"{"type":"roster_checked","room":"r","master":"m","device":"d","n":"a1","roster":null}"#).is_none());
        assert!(read(r#"{"type":"roster_checked","room":"r","master":"m","device":"d","n":"a1","roster":[1]}"#).is_none());
        assert!(read(r#"{"type":"roster_checked","room":"r","master":"m","device":"d","n":"a1","roster":{"master":"m"}}"#).is_some());
    }

    /// g13: the record comes from the presence frames as read; an answer that matches it
    /// raises nothing, one that differs twice raises a drift, and a `members` between an
    /// ask and its answer voids the answer.
    /// Peer ids with the relay's shape (`witness::peer_id_shape`).
    fn pid(n: u8) -> String {
        format!("12D3KooWPresenceTest{}", char::from(b'a' + n).to_string().repeat(25))
    }

    fn changes(rx: &mut mpsc::UnboundedReceiver<WsEvent>) -> Vec<String> {
        let mut out = Vec::new();
        while let Ok(ev) = rx.try_recv() {
            out.push(match ev {
                WsEvent::PeerJoined { peer_id, .. } => format!("+{peer_id}"),
                WsEvent::PeerLeft { peer_id, .. } => format!("-{peer_id}"),
                WsEvent::RoomMembers { peers, .. } => format!("M{}", peers.join(",")),
                WsEvent::PresenceDrift { room } => format!("D{room}"),
                WsEvent::DoorStatus { .. } => continue,
                other => format!("?{}", other.kind()),
            });
        }
        out
    }

    /// A batch gives the node exactly the events the single frames it stands for give, in
    /// order, and the same record of what the socket was told.
    #[tokio::test]
    async fn presence_batch_expands_like_single_frames() {
        let (a, b, c) = (pid(1), pid(2), pid(3));
        let singles = [
            format!(r#"{{"type":"peer_joined","room":"r","peer_id":"{a}"}}"#),
            format!(r#"{{"type":"peer_joined","room":"r","peer_id":"{b}"}}"#),
            format!(r#"{{"type":"peer_left","room":"r","peer_id":"{a}"}}"#),
            format!(r#"{{"type":"peer_joined","room":"r","peer_id":"{a}"}}"#),
            format!(r#"{{"type":"peer_joined","room":"r","peer_id":"{c}"}}"#),
        ];
        let (tx1, mut rx1) = mpsc::unbounded_channel();
        let mut one = Rooms::default();
        for f in &singles {
            feed(&tx1, &mut one, false, f);
        }
        let (tx2, mut rx2) = mpsc::unbounded_channel();
        let mut batched = Rooms::default();
        feed(&tx2, &mut batched, false, &format!(r#"{{"type":"presence","room":"r","ev":["+{a}","+{b}","-{a}","+{a}","+{c}"]}}"#));
        let (e1, e2) = (changes(&mut rx1), changes(&mut rx2));
        assert_eq!(e1, e2, "a flap stays a flap, in order");
        assert_eq!(e2.len(), 5);
        assert_eq!(one.audit.told("r"), batched.audit.told("r"));
    }

    #[tokio::test]
    async fn presence_batch_drops_own_id_and_a_bad_entry_drifts() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        rooms.joined.insert("r".into());
        let a = pid(1);
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"presence","room":"r","ev":["+{a}"]}}"#));
        assert_eq!(changes(&mut rx), vec![format!("+{a}")]);
        for bad in [
            format!(r#"["+{a}","x{a}"]"#),
            r#"["+short"]"#.to_string(),
            format!(r#"["+{a}",""]"#),
            format!(r#"[{}]"#, (0..=PRESENCE_BATCH_MAX).map(|_| format!(r#""+{a}""#)).collect::<Vec<_>>().join(",")),
        ] {
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"presence","room":"r","ev":{bad}}}"#));
            assert!(changes(&mut rx).is_empty(), "{bad} voids the whole batch");
            assert!(rooms.audit.told("r").is_none(), "and forgets the record, so the re-join asks for the list");
            assert_eq!(std::mem::take(&mut rooms.rejoin_full), vec!["r".to_string()], "which this socket sends itself");
        }
        let own = pid(9);
        assert_eq!(expand_presence(&[format!("+{own}"), format!("-{a}")], &own), Some(vec![(false, a.clone())]));
    }

    /// A short `members` stands for exactly what the socket was told when it is read; any
    /// difference (a lost frame) forgets the record and re-joins for the list (review F1).
    #[tokio::test]
    async fn members_short_replays_the_told_view_or_drifts() {
        let (a, b) = (pid(1), pid(2));
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        rooms.joined.insert("r".into());
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"members","room":"r","peers":["{a}","me"]}}"#));
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"presence","room":"r","ev":["+{b}"]}}"#));
        let _ = changes(&mut rx);
        let short = |ids: &[&String]| {
            let ids: Vec<String> = ids.iter().map(|s| s.to_string()).collect();
            let (sum, count) = super::super::presence_audit::digest(ids.iter());
            format!(r#"{{"type":"members","room":"r","digest":{sum},"count":{count}}}"#)
        };
        feed(&tx, &mut rooms, false, &short(&[&a, &b]));
        let mut want = vec![a.clone(), b.clone()];
        want.sort();
        want.push("me".into());
        assert_eq!(changes(&mut rx), vec![format!("M{}", want.join(","))], "the record, ourselves last");
        let c = pid(3);
        feed(&tx, &mut rooms, false, &short(&[&a, &c]));
        assert!(changes(&mut rx).is_empty(), "the right count of a wrong roster is a difference");
        assert!(rooms.audit.told("r").is_none());
        assert_eq!(std::mem::take(&mut rooms.rejoin_full), vec!["r".to_string()]);
        feed(&tx, &mut rooms, false, &short(&[&a]));
        assert!(changes(&mut rx).is_empty());
        assert_eq!(std::mem::take(&mut rooms.rejoin_full), vec!["r".to_string()], "no record: the list is asked for");
    }

    /// A short answer that does not match is joined again for the full list by this socket
    /// itself in EVERY kind of room, not only the ones the node audits: a re-join that
    /// refreshes a peer the relay dropped silently must still purge it (review C1). A change
    /// read before that join is written brings no record back (C2), and a room we left is
    /// not joined again.
    #[tokio::test]
    async fn a_short_mismatch_rejoins_every_room_kind_for_the_list() {
        let (x, y, z) = (pid(1), pid(2), pid(3));
        let rooms_of_every_kind = [
            "a1b2c3d4e5f60718293a4b5c6d7e8f90a1b2c3d4e5f60718293a4b5c6d7e8f90".to_string(),
            format!("inbox:{}", pid(7)),
            format!("fwd:{}", pid(8)),
            "0123456789abcdef0123456789abcdef01234567".to_string(),
        ];
        for room in &rooms_of_every_kind {
            let (tx, mut rx) = mpsc::unbounded_channel();
            let mut rooms = Rooms::default();
            rooms.joined.insert(room.clone());
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"members","room":"{room}","peers":["{x}","{y}","me"]}}"#));
            let _ = changes(&mut rx);
            assert!(rooms.audit.asks_short(room), "{room}: a record makes the next join ask short");
            // The relay dropped y without a word; its short answer counts only x.
            let (sum, count) = super::super::presence_audit::digest([x.clone()].iter());
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"members","room":"{room}","digest":{sum},"count":{count}}}"#));
            assert!(changes(&mut rx).is_empty(), "{room}: nothing stale reaches the node");
            assert_eq!(rooms.rejoin_full, vec![room.clone()], "{room}: joined again for the list");
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"presence","room":"{room}","ev":["+{z}"]}}"#));
            assert!(!rooms.audit.asks_short(room), "{room}: a change read meanwhile brings back no have");
            feed(&tx, &mut rooms, false, &format!(r#"{{"type":"members","room":"{room}","peers":["{x}","{z}","me"]}}"#));
            let got = changes(&mut rx);
            assert_eq!(got.last().cloned(), Some(format!("M{x},{z},me")), "{room}: the full list purges y");
        }
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        let (sum, count) = super::super::presence_audit::digest([x.clone()].iter());
        feed(&tx, &mut rooms, false, &format!(r#"{{"type":"members","room":"gone","digest":{sum},"count":{count}}}"#));
        assert!(rooms.rejoin_full.is_empty(), "a room we do not hold is never joined again");
    }

    /// a15-relay: a 0.15 relay refuses a join without `pv:2` as an app before 0.14, so every
    /// join this crate sends outside `render_join` goes through `plain_join_text`.
    #[test]
    fn every_relay_join_says_pv2() {
        let plain: serde_json::Value = serde_json::from_str(&plain_join_text("fwd:x")).unwrap();
        assert_eq!(plain, serde_json::json!({ "type": "join", "room": "fwd:x", "pv": 2 }));
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut dirs = vec![src];
        let mut found = Vec::new();
        while let Some(dir) = dirs.pop() {
            for entry in std::fs::read_dir(&dir).unwrap().flatten() {
                let p = entry.path();
                if p.is_dir() {
                    dirs.push(p);
                    continue;
                }
                if p.extension().is_none_or(|e| e != "rs") {
                    continue;
                }
                let text = std::fs::read_to_string(&p).unwrap().replace("\r\n", "\n");
                let live = text.split("\n#[cfg(test)]\nmod ").next().unwrap_or_default();
                let joins = ["\"type\": \"join\"", "\"type\":\"join\"", "ClientMsg::Join { room"];
                let n: usize = joins.iter().map(|j| live.matches(j).count()).sum();
                let allowed = if p.ends_with("node/ws_client.rs") { 2 } else { 0 };
                if n != allowed {
                    found.push(format!("{}: {n} join(s) built, {allowed} allowed", p.display()));
                }
            }
        }
        assert!(found.is_empty(), "a join built outside render_join/plain_join_text: {found:?}");
    }

    #[tokio::test]
    async fn join_carries_pv_and_have() {
        let plain = serde_json::to_value(ClientMsg::Join {
            room: "r".into(),
            inbox_roster: None,
            door_proof: None,
            pv: Some(2),
            have: None,
        })
        .unwrap();
        assert_eq!(plain["pv"], 2);
        assert!(plain.get("have").is_none());
        let have = serde_json::to_value(ClientMsg::Join {
            room: "r".into(),
            inbox_roster: None,
            door_proof: None,
            pv: Some(2),
            have: Some(true),
        })
        .unwrap();
        assert_eq!(have["have"], true);
    }

    #[tokio::test]
    async fn presence_frames_feed_the_audit_and_a_difference_drifts() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        rooms.joined.insert("r".into());
        feed(&tx, &mut rooms, false, r#"{"type":"members","room":"r","peers":["a","me"]}"#);
        feed(&tx, &mut rooms, false, r#"{"type":"peer_joined","room":"r","peer_id":"b"}"#);
        feed(&tx, &mut rooms, false, r#"{"type":"peer_left","room":"r","peer_id":"a"}"#);
        assert_eq!(rooms.audit.told("r").unwrap().iter().collect::<Vec<_>>(), vec!["b"]);

        let now = Instant::now();
        assert!(rooms.audit.start("r", now));
        feed(&tx, &mut rooms, false, &digest_answer("r", &["b"]));
        assert!(drifts(&mut rx).is_empty(), "a matching answer raises nothing");

        assert!(rooms.audit.start("r", now));
        feed(&tx, &mut rooms, false, &digest_answer("r", &["b", "c"]));
        assert!(drifts(&mut rx).is_empty(), "a first difference is only rechecked");
        let at = rooms.audit.next_due().unwrap();
        assert_eq!(rooms.audit.due(at), vec!["r".to_string()]);
        feed(&tx, &mut rooms, false, &digest_answer("r", &["b", "c"]));
        assert_eq!(drifts(&mut rx), vec!["r".to_string()], "a second one drifts");

        let mut rooms = Rooms::default();
        rooms.joined.insert("r".into());
        feed(&tx, &mut rooms, false, r#"{"type":"members","room":"r","peers":["me"]}"#);
        assert!(rooms.audit.start("r", now));
        feed(&tx, &mut rooms, false, r#"{"type":"members","room":"r","peers":["x","me"]}"#);
        feed(&tx, &mut rooms, false, &digest_answer("r", &[]));
        assert!(rooms.audit.next_due().is_none() && drifts(&mut rx).is_empty(), "an answer older than a members is void");
    }

    /// g13: an answer read while the relay withholds presence from us is ignored; a list of
    /// peers adds no presence (t14-a).
    #[tokio::test]
    async fn background_answers_are_ignored_and_a_peer_list_adds_nothing() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        rooms.joined.insert("r".into());
        feed(&tx, &mut rooms, false, r#"{"type":"members","room":"r","peers":["me"]}"#);
        assert!(rooms.audit.start("r", Instant::now()));
        feed(&tx, &mut rooms, true, &digest_answer("r", &["ghost"]));
        assert!(rooms.audit.next_due().is_none() && drifts(&mut rx).is_empty());

        feed(&tx, &mut rooms, false, r#"{"type":"discovered_peers","room":"r","peers":["p"]}"#);
        assert!(rx.try_recv().is_err(), "a list of peers (a relay before 0.13) added presence");
    }

    /// g13: `joined: false` for a room we hold is a difference; for one we left, not.
    #[tokio::test]
    async fn not_joined_drifts_only_for_a_held_room() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut rooms = Rooms::default();
        let now = Instant::now();
        let gone = r#"{"type":"discovered_peers","room":"r","peers":[],"joined":false}"#;
        assert!(rooms.audit.start("r", now));
        feed(&tx, &mut rooms, false, gone);
        assert!(rooms.audit.next_due().is_none(), "a room we do not hold is no difference");
        rooms.joined.insert("r".into());
        assert!(rooms.audit.start("r", now));
        feed(&tx, &mut rooms, false, gone);
        let at = rooms.audit.next_due().expect("rechecked");
        rooms.audit.due(at);
        feed(&tx, &mut rooms, false, gone);
        assert_eq!(drifts(&mut rx), vec!["r".to_string()]);
    }

    /// D5: the relay names who parked each kill signal, and turning one away echoes it.
    #[tokio::test]
    async fn a_kill_signal_keeps_its_issuer_for_the_ack() {
        let mut rooms = Rooms::default();
        let mut joins = HashMap::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let frame = r#"{"type":"kill_signal","blob":"b","issued_at_ms":5,"issuer":"12D3KooWJunk"}"#;
        handle_server_message(&tx, serde_json::from_str(frame).unwrap(), &mut rooms, &mut joins, "", "me", false);
        let Ok(WsEvent::KillSignal { signal, .. }) = rx.try_recv() else { panic!("no kill signal") };
        assert_eq!(signal, KillSignalId { issuer: "12D3KooWJunk".into(), issued_at_ms: 5 });
        assert_eq!(
            kill_ack_frame(Some(&signal)),
            serde_json::json!({ "type": "kill_ack", "issuer": "12D3KooWJunk", "issued_at_ms": 5 }),
            "a stamp alone cannot tell junk from an order sharing it",
        );
        assert_eq!(kill_ack_frame(None), serde_json::json!({ "type": "kill_ack" }), "only a wipe acks everything");
    }

    /// The relay's report ack reaches the swarm, naming the report or (an older relay) bare.
    #[tokio::test]
    async fn a_report_ack_reaches_the_swarm_named_or_bare() {
        let mut rooms = Rooms::default();
        let mut joins = HashMap::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        for (frame, want) in [
            (r#"{"type":"report_ack","target":"12D3KooWT","category":"spam"}"#, ("12D3KooWT", "spam")),
            (r#"{"type":"report_ack"}"#, ("", "")),
        ] {
            handle_server_message(&tx, serde_json::from_str(frame).unwrap(), &mut rooms, &mut joins, "", "me", false);
            let Ok(WsEvent::ReportAck { target, category }) = rx.try_recv() else { panic!("no report ack for {frame}") };
            assert_eq!((target.as_str(), category.as_str()), want);
        }
    }

    fn auth_frames(msg: Message) -> impl futures_util::Stream<Item = Result<Message, tokio_tungstenite::tungstenite::Error>> + Unpin {
        futures_util::stream::iter(vec![Ok(msg)])
    }

    /// No handshake frame reaches a log line verbatim: one that does not parse is named by
    /// its type alone, so a sid or other session material is never logged.
    #[tokio::test]
    async fn a_bad_auth_reply_is_named_by_its_type_alone() {
        let sid = "abcdefabcdefabcdefabcdefabcdefab";
        for (text, kind) in [
            (format!(r#"{{"type":"resumed","h":"x","sid":"{sid}"}}"#), "resumed"),
            (format!("not json {sid}"), "unparsable"),
            (format!(r#"{{"type":"{sid}"}}"#), "unparsable"),
        ] {
            let mut frames = auth_frames(Message::Text(text.into()));
            let e = read_auth_reply(&mut frames, Duration::from_secs(1)).await.unwrap_err().to_string();
            assert!(!e.contains(sid) && e.contains(kind), "{e}");
        }
    }

    /// A policy close in the handshake (`rate_limit`, `ip_limit`, `bad_auth`) is the relay
    /// refusing us; any other close is not.
    #[tokio::test]
    async fn a_policy_close_in_the_handshake_is_a_refusal() {
        let close = |code: u16| Message::Close(Some(CloseFrame { code: CloseCode::from(code), reason: "rate_limit".into() }));
        let refused = read_auth_reply(&mut auth_frames(close(1008)), Duration::from_secs(1)).await;
        assert!(matches!(refused, Err(ConnectError::Refused(_))), "{refused:?}");
        // Every limit refuses with 1008, so 0.13 and 0.14 clients back off to the long cap (review F8).
        for reason in ["ip_limit", "login_busy", "relay_full", "auth_timeout"] {
            let frame = Message::Close(Some(CloseFrame { code: CloseCode::from(1008), reason: reason.into() }));
            let r = read_auth_reply(&mut auth_frames(frame), Duration::from_secs(1)).await;
            assert!(matches!(r, Err(ConnectError::Refused(_))), "{reason}: {r:?}");
        }
        let gone = read_auth_reply(&mut auth_frames(close(1001)), Duration::from_secs(1)).await;
        assert!(matches!(gone, Err(ConnectError::Other(_))), "{gone:?}");
    }

    /// The route lookup asks the routing table only, and names the address a socket to
    /// the relay would leave from.
    #[test]
    fn the_route_to_a_relay_names_the_local_address_it_leaves_from() {
        let loopback: std::net::IpAddr = "127.0.0.1".parse().unwrap();
        assert_eq!(route_source("127.0.0.1:9".parse().unwrap()), Some(loopback));
    }

    #[test]
    #[cfg(debug_assertions)]
    fn the_fleet_dial_override_takes_only_one_address() {
        let dir = crate::test_tmp::tempdir().unwrap();
        assert_eq!(dial_override_in(dir.path()), None, "no file, the relay's own address");
        std::fs::write(dir.path().join("relay_connect"), "127.0.0.1:18501\r\n").unwrap();
        assert_eq!(dial_override_in(dir.path()).as_deref(), Some("127.0.0.1:18501"));
        for junk in ["relay.example.com:443", "127.0.0.1", "127.0.0.1:18501 10.0.0.1:1", ""] {
            std::fs::write(dir.path().join("relay_connect"), junk).unwrap();
            assert_eq!(dial_override_in(dir.path()), None, "{junk:?} is not one address");
        }
    }

    /// Under the fleet's marker a dial to the official relay's name is refused before any
    /// connect, and the same dial without the marker goes ahead as before.
    #[tokio::test]
    #[cfg(debug_assertions)]
    async fn the_fleet_marker_refuses_a_dial_to_the_official_relay() {
        let dir = crate::test_tmp::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // The override keeps every dial below on the local listener.
        std::fs::write(dir.path().join("relay_connect"), listener.local_addr().unwrap().to_string()).unwrap();
        assert!(dial_tcp_in(Some(dir.path()), "relay.anonlisten.com", 443).await.is_ok(), "no marker, no judgement");
        std::fs::write(dir.path().join(crate::node::fleet_relay_guard::MARKER), "on\n").unwrap();
        let refused = dial_tcp_in(Some(dir.path()), "relay.anonlisten.com", 443).await;
        assert!(refused.as_ref().is_err_and(|e| e.contains("PRODUCTION RELAY GUARD")), "{:?}", refused.map(|_| ()));
        assert!(dial_tcp_in(Some(dir.path()), "hollowtest.example", 443).await.is_ok(), "a test relay still dials");
    }

    /// The fleet's `relay_connect` override is what the raced dial reaches; the relay's
    /// own name (here one that never resolves) is not looked up at all.
    #[tokio::test]
    #[cfg(debug_assertions)]
    async fn the_debug_dial_override_still_applies() {
        let dir = crate::test_tmp::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        assert!(dial_tcp_in(Some(dir.path()), "relay.invalid", live.port()).await.is_err(), "no override, the name");
        std::fs::write(dir.path().join("relay_connect"), format!("{live}\n")).unwrap();
        let tcp = dial_tcp_in(Some(dir.path()), "relay.invalid", 443).await.unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), live);
    }

    /// One address: dialled at once, and a refusal comes back as the same error as before.
    #[tokio::test]
    #[cfg(debug_assertions)]
    async fn a_single_address_relay_dials_as_before() {
        let dir = crate::test_tmp::tempdir().unwrap();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        let tcp = dial_tcp_in(Some(dir.path()), "127.0.0.1", live.port()).await.unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), live);
        // Port 0 is never a listener, so the dial fails at once on every OS.
        let refused = dial_tcp_in(Some(dir.path()), "127.0.0.1", 0).await;
        assert!(refused.as_ref().is_err_and(|e| e.starts_with("WebSocket connect failed: ")), "{:?}", refused.map(|_| ()));
    }

    /// A relay address that takes the TCP connect and then never finishes TLS, or drops
    /// the socket, hands the lead to the other family on the next dials (#153 review).
    #[tokio::test]
    async fn a_family_that_stalls_after_tcp_yields_the_next_dial() {
        use tokio_tungstenite::tungstenite::client::IntoClientRequest;
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let live = listener.local_addr().unwrap();
        let held = tokio::spawn(async move {
            let (silent, _) = listener.accept().await.unwrap();
            let (closed, _) = listener.accept().await.unwrap();
            drop(closed);
            tokio::time::sleep(Duration::from_secs(30)).await;
            drop(silent);
        });
        let v6: SocketAddr = "[2001:db8::1]:443".parse().unwrap();
        let order = |host: &str| super::super::happy_eyeballs::order_for(host, vec![live, v6]);

        let request = "wss://stall-silent.test/".into_client_request().unwrap();
        let tcp = tokio::net::TcpStream::connect(live).await.unwrap();
        let cut = tokio::time::timeout(Duration::from_millis(300), upgrade("stall-silent.test", request, tcp)).await;
        assert!(cut.is_err(), "the silent far end never finished TLS");
        assert_eq!(order("stall-silent.test"), vec![v6, live], "a stall cut short by the timeout");

        let request = "wss://stall-closed.test/".into_client_request().unwrap();
        let tcp = tokio::net::TcpStream::connect(live).await.unwrap();
        assert!(upgrade("stall-closed.test", request, tcp).await.is_err());
        assert_eq!(order("stall-closed.test"), vec![v6, live], "a far end that drops the socket");
        held.abort();
    }

    /// After a stall over IPv4 the next dial to that relay races IPv6 first, and it wins
    /// when both answer at once.
    #[tokio::test]
    async fn the_next_dial_leads_with_the_other_family() {
        let Ok(six) = tokio::net::TcpListener::bind("[::1]:0").await else { return };
        let four = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let (a4, a6) = (four.local_addr().unwrap(), six.local_addr().unwrap());
        let host = "lead-other.test";
        let tcp = race_relay(host, vec![a4, a6]).await.unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), a4, "the resolver's order first");
        drop(super::super::happy_eyeballs::StallGuard::arm(host, Some(a4)));
        let tcp = race_relay(host, vec![a4, a6]).await.unwrap();
        assert_eq!(tcp.peer_addr().unwrap(), a6, "IPv4 stalled, so IPv6 leads");
    }

    /// The fleet's extra trust anchor: only a PEM certificate file adds one.
    #[test]
    #[cfg(debug_assertions)]
    fn the_fleet_trust_anchor_takes_only_a_certificate() {
        let dir = crate::test_tmp::tempdir().unwrap();
        assert!(extra_trust_in(dir.path()).is_none(), "no file, the public roots alone");
        std::fs::write(dir.path().join("relay_ca.pem"), "-----BEGIN CERTIFICATE-----\nnot base64\n-----END CERTIFICATE-----\n").unwrap();
        assert!(extra_trust_in(dir.path()).is_none(), "a broken certificate adds nothing");
        std::fs::write(dir.path().join("relay_ca.pem"), TEST_CA).unwrap();
        assert!(extra_trust_in(dir.path()).is_some());
    }

    /// Runs in both profiles: a release build trusts nothing beyond the public roots,
    /// even with a valid `relay_ca.pem` in the data dir.
    #[test]
    fn only_a_debug_build_reads_the_fleet_trust_anchor() {
        let dir = crate::test_tmp::tempdir().unwrap();
        std::fs::write(dir.path().join("relay_ca.pem"), TEST_CA).unwrap();
        assert_eq!(extra_trust_in(dir.path()).is_some(), cfg!(debug_assertions));
    }

    const TEST_CA: &str = "-----BEGIN CERTIFICATE-----\nMIIC3jCCAcagAwIBAgIJAKri/RG2wNyJMA0GCSqGSIb3DQEBCwUAMBwxGjAYBgNV\nBAMMEUhvbGxvdyBHMiB0ZXN0IENBMB4XDTI2MTAyMzA2MTQzMFoXDTI2MTEyMjA2\nMTQzMFowHDEaMBgGA1UEAwwRSG9sbG93IEcyIHRlc3QgQ0EwggEiMA0GCSqGSIb3\nDQEBAQUAA4IBDwAwggEKAoIBAQC9z7ytH8jJ9f9HxP3rPkK/dyXXAY823wDLM+jA\nQ1VmpoAmmIeTm2fhMf2zeHFWHIS3AUus5vMOGa+vrs2RcXtioPic7p1aiV5cDmik\nvvwtUT10mo0TQ9se2+duyME1NLoh5HhASx9XasgKsZacM3mlHSKQPilml6cn7o9h\nSyur447AYyZfjwi//QBWDADY9lNGioUdIXvFK/gVc+G7GqBJE53Jk0ONxW4sQQXO\nR8wuXIKGtlLwNG0LcIQWio3GoeQ3Y+x2c8+KEDylov4Y5yOiNV8MWxV+ENGchdFK\n/fl86hmoxkjT66Q4WDw3ybyLQNFuD6dhGp87Ve7SftYDTHSHAgMBAAGjIzAhMA8G\nA1UdEwEB/wQFMAMBAf8wDgYDVR0PAQH/BAQDAgEGMA0GCSqGSIb3DQEBCwUAA4IB\nAQC5jKbLWzcHy91ybTEixul+rGHCT8W39PRnSaHjGgk+6GcCN9OaHIeaNdh9znHB\nFn5+8WqERu/mAwfZOq11jXQIXyRAkgR38PMJHM6gzWq5m+EmmpQzjmgSJQJublV7\n2qRoK6hxKkKV7w/bj8uYyeTGD55TxjAJUg4eIhnX9mibMyMSXAY2H8QlNX47SmDc\nrHkNQy81QTTE5lZf8AMDXySAPP1VczSaQZeE4DAQ1R/pNqa9i2mVWNkszgheBJz2\nOMPIaH9deFohKlgto8ks2yqg57y378hrGiUvusgU6wrnprF1WIkXzFByeW8chc4g\nmHIYC0j8hO4nKC48GjfuclrR\n-----END CERTIFICATE-----\n";

    /// A 0.16 relay reads the `app` mark as `<major>.<minor>.<patch>` in plain digits (no
    /// leading zeros, major 1-2 digits, minor and patch 1-3) and turns away a build below its
    /// floor of 0.15, so a release that names itself otherwise cannot connect.
    #[test]
    fn the_app_version_mark_reads_as_the_relay_reads_it() {
        let version = crate::api::updater::APP_VERSION;
        let parts: Vec<&str> = version.split('.').collect();
        let plain = |s: &str, max: usize| {
            !s.is_empty() && s.len() <= max && s.bytes().all(|b| b.is_ascii_digit()) && !(s.len() > 1 && s.starts_with('0'))
        };
        assert!(
            parts.len() == 3 && plain(parts[0], 2) && plain(parts[1], 3) && plain(parts[2], 3),
            "APP_VERSION {version:?} is not <major>.<minor>.<patch>"
        );
        let rank = parts[0].parse::<u64>().unwrap() * 1000 + parts[1].parse::<u64>().unwrap();
        assert!(rank >= 15, "APP_VERSION {version:?} is below the 0.16 relay's default floor of 0.15");
    }

    #[test]
    fn test_auth_message_format() {
        let hello = serde_json::to_string(&ClientMsg::AuthHello).unwrap();
        assert_eq!(hello, r#"{"type":"auth_hello"}"#);

        let msg = ClientMsg::Auth {
            v: 2,
            peer_id: "12D3KooWTest".into(),
            public_key: "AQID".into(),
            timestamp: 1234567890,
            nonce: "ab".repeat(32),
            domain: "relay.example.com".into(),
            signature: "c2lnbmF0dXJl".into(),
            license_key: None,
            fetch: false,
            session: None,
            in_h: None,
            app: None,
        };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"auth\""));
        assert!(json.contains("\"v\":2"));
        assert!(json.contains("\"peer_id\":\"12D3KooWTest\""));
        assert!(json.contains("\"timestamp\":1234567890"));
        assert!(json.contains("\"domain\":\"relay.example.com\""));
        assert!(!json.contains("\"fetch\""));
        assert!(!json.contains("license_key"));
        assert!(!json.contains("\"app\""));

        let msg_fetch = ClientMsg::Auth {
            v: 2,
            peer_id: "12D3KooWTest".into(),
            public_key: "AQID".into(),
            timestamp: 1234567890,
            nonce: "ab".repeat(32),
            domain: "relay.example.com".into(),
            signature: "c2lnbmF0dXJl".into(),
            license_key: Some("L".into()),
            fetch: true,
            session: None,
            in_h: None,
            app: Some("0.15.1".into()),
        };
        let json_fetch = serde_json::to_string(&msg_fetch).unwrap();
        assert!(json_fetch.contains("\"fetch\":true"));
        assert!(json_fetch.contains("\"app\":\"0.15.1\""));
        assert!(json_fetch.contains("\"license_key\":\"L\""));
    }

    /// The bytes a v2 auth signature covers, pinned against the relay's copy in
    /// relay-uws/test/test_auth_frame.cpp: the relay's challenge, its domain, the mode
    /// and the license key are all under the signature.
    #[test]
    fn auth_v2_message_matches_the_relays_pinned_vector() {
        let nonce = "0123456789abcdef".repeat(4);
        let got = auth_v2_message(
            "relay.example.com", &nonce, "12D3KooWPeer", 1790000000, "fetch", &license_digest(Some("L")),
        );
        assert_eq!(
            got,
            "hollow-ws-auth2\nrelay.example.com\n0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef\n\
             12D3KooWPeer\n1790000000\nfetch\n72dfcfb0c470ac255cde83fb8fe38de8a128188e03ea5ba5b2a93adbea1062fa"
        );
        assert_eq!(license_digest(None), "");
        assert_eq!(license_digest(Some("")), "", "an empty key is no key, as the relay reads it");
    }

    #[test]
    fn auth_domain_is_the_dialled_host_without_port() {
        assert_eq!(relay_auth_domain("wss://Relay.Example.com:8443/ws").as_deref(), Some("relay.example.com"));
        assert_eq!(relay_auth_domain("wss://relay.anonlisten.com/ws").as_deref(), Some("relay.anonlisten.com"));
        assert_eq!(relay_auth_domain("not a url"), None);
    }

    #[test]
    fn turn_uris_must_name_the_relay() {
        let offered = vec![
            "turn:relay.example.com:3478".to_string(),
            "turn:RELAY.example.com:3478?transport=tcp".to_string(),
            "turns:relay.example.com:5349".to_string(),
            "turn:evil.example.net:3478".to_string(),
            "turn:relay.example.com.evil.net:3478".to_string(),
            "http://relay.example.com".to_string(),
            "turn:".to_string(),
        ];
        assert_eq!(
            turn_uris_on_relay(offered.clone(), "relay.example.com"),
            vec![
                "turn:relay.example.com:3478".to_string(),
                "turn:RELAY.example.com:3478?transport=tcp".to_string(),
                "turns:relay.example.com:5349".to_string(),
            ],
        );
        assert!(turn_uris_on_relay(offered, "").is_empty(), "no relay host, no TURN");
        assert_eq!(
            turn_uris_on_relay(vec!["turn:[::1]:3478".to_string()], "[::1]"),
            vec!["turn:[::1]:3478".to_string()],
        );
    }

    #[test]
    fn a_relay_offering_more_turn_uris_than_a_call_config_holds_is_cut_to_the_cap() {
        let offered: Vec<String> = (0..12).map(|i| format!("turn:relay.example.com:{}", 3000 + i)).collect();
        let kept = turn_uris_on_relay(offered.clone(), "relay.example.com");
        assert_eq!(kept.len(), MAX_TURN_URIS);
        assert_eq!(kept, offered[..MAX_TURN_URIS].to_vec(), "the relay's first URIs, in order");
        assert_eq!(MAX_TURN_URIS + 1, 8, "one STUN entry plus the TURN URIs fill the native kMaxIceServerSize");
        let mut mixed = vec!["turn:evil.example.net:3478".to_string()];
        mixed.extend(offered[..MAX_TURN_URIS].iter().cloned());
        assert_eq!(turn_uris_on_relay(mixed, "relay.example.com").len(), MAX_TURN_URIS, "other hosts never count toward the cap");
    }

    #[test]
    fn only_the_relays_exact_codes_are_license_refusals() {
        assert_eq!(LicenseRefusal::from_code("invalid_license_key"), Some(LicenseRefusal::Invalid));
        assert_eq!(LicenseRefusal::from_code("license_key_in_use"), Some(LicenseRefusal::InUse));
        assert_eq!(LicenseRefusal::from_code("license_key_required"), Some(LicenseRefusal::Required));
        assert_eq!(LicenseRefusal::from_code("Authentication failed"), None);
        assert_eq!(LicenseRefusal::from_code("your license_key is bad"), None);
        assert_eq!(LicenseRefusal::from_code("license_key"), None);
        assert!(is_auth_nonce(&"a0".repeat(32)));
        assert!(!is_auth_nonce(&"A0".repeat(32)));
        assert!(!is_auth_nonce("abcd"));
    }

    /// #153 review item 4: "Access key full" lasts only while the key is what turns us away.
    /// A login failing for any other reason ends the spell once; the next busy answer starts
    /// a new one.
    #[tokio::test]
    async fn a_busy_key_spell_ends_when_a_login_fails_for_another_reason() {
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mut client = Client::new(
            Dial { url: "wss://relay.example/ws".into(), peer_id: "me".into(), keypair_proto: vec![], pub_key_b64: String::new(), license_key: Some("K".into()), fetch: false },
            Timing::default(),
            tx,
            false,
        );
        fn said(rx: &mut mpsc::UnboundedReceiver<WsEvent>) -> Vec<String> {
            let mut out = Vec::new();
            while let Ok(ev) = rx.try_recv() {
                if let WsEvent::LicenseError { reason } = ev {
                    out.push(reason);
                }
            }
            out
        }
        async fn fail(client: &mut Client, e: ConnectError) {
            client.attempt = Some(Attempt { fut: Box::pin(std::future::pending()), purpose: Purpose::Connect, signing: false, started: Instant::now() });
            client.on_attempt(Err(e)).await;
        }
        let busy = || ConnectError::License(LicenseRefusal::InUse);
        fail(&mut client, busy()).await;
        fail(&mut client, busy()).await;
        assert_eq!(said(&mut rx), ["license_key_in_use"], "said once per spell");
        fail(&mut client, ConnectError::Other("unreachable".into())).await;
        assert_eq!(said(&mut rx), [LICENSE_KEY_NOT_FULL], "a failure for another reason ends it");
        fail(&mut client, ConnectError::Refused("keys_unreadable".into())).await;
        assert!(said(&mut rx).is_empty(), "and only once");
        for other in [
            ConnectError::Refused("ip_limit".into()),
            ConnectError::Cooldown(Duration::from_secs(1)),
            ConnectError::Denied(RelayDenial::Account),
        ] {
            fail(&mut client, busy()).await;
            fail(&mut client, other).await;
            assert_eq!(said(&mut rx), ["license_key_in_use", LICENSE_KEY_NOT_FULL]);
        }
        assert!(!client.stopped, "none of these stops the client");
        assert_eq!(LicenseRefusal::from_code(LICENSE_KEY_NOT_FULL), None, "no relay answer reads as it");
    }

    #[test]
    fn test_join_message_format() {
        let msg = ClientMsg::Join { room: "server123".into(), inbox_roster: None, door_proof: None, pv: None, have: None };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"join\""));
        assert!(json.contains("\"room\":\"server123\""));
        assert!(!json.contains("inbox_roster"), "a plain join carries no roster");
        assert!(!json.contains("door_proof"), "nor a door it does not hold");
    }

    /// A door proof, pinned against the relay's copy in relay-uws/test/test_door_room.cpp
    /// and computed a third time outside both: the socket's challenge, the peer, the
    /// room, the door and the relay's key are all under the HMAC.
    #[test]
    fn door_proof_matches_the_relays_pinned_vector() {
        let relay_key = super::super::sealed_box::key_to_text(&super::super::sealed_box::public_of(&[0x22; 32]));
        assert_eq!(relay_key, "D6poTtKIZ7l_Smot7l34zpdOdrcBjj8iocTPJnhXDyA");
        let session = RelaySession {
            domain: "relay.example.org".into(),
            nonce: "0123456789abcdef".repeat(4),
            peer_id: "12D3KooWK99VoVxNE7XzyBwXEzW7xhK7Gpv85r9F3V3fyKSUKPH5".into(),
            door_key: relay_key,
        };
        let room = "8ef8bc89d3891dca86ff72c6783e396351aed5ba";
        assert_eq!(door_proof(&session, room, &[0x11; 32]).as_deref(), Some("iyHv-DBusf2SG9eXxTNOd1-VpXZM77eeFbZbz9Su9Lo"));
        assert_ne!(door_proof(&session, "00112233445566778899aabbccddeeff00112233", &[0x11; 32]), door_proof(&session, room, &[0x11; 32]));
        assert_ne!(door_proof(&session, room, &[0x33; 32]), door_proof(&session, room, &[0x11; 32]));
        let low_order = RelaySession { door_key: "A".repeat(43), ..session.clone() };
        assert_eq!(door_proof(&low_order, room, &[0x11; 32]), None, "a low-order relay key gets no proof");
        let none = RelaySession { door_key: String::new(), ..session };
        assert_eq!(door_proof(&none, room, &[0x11; 32]), None, "a relay without door rooms gets none");
    }

    /// The inbox join carries the roster the relay folds before it lets a device read
    /// the master's mailbox (design ID-1R), in the shape `relay-uws/src/roster.h` reads.
    #[test]
    fn test_join_message_carries_the_roster() {
        let k = |t: u8| crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[t; 32]);
        let roster = crate::identity::roster::Roster::genesis(&k(0x7a), &k(0x7b), &k(0x7c), 1_000);
        let room = format!("inbox:{}", roster.master);
        let msg = ClientMsg::Join { room: room.clone(), inbox_roster: Some(roster), door_proof: None, pv: None, have: None };
        let json = serde_json::to_string(&msg).unwrap();
        assert!(json.contains("\"type\":\"join\""));
        assert!(json.contains(&format!("\"room\":\"{room}\"")));
        for field in ["\"inbox_roster\"", "\"master\"", "\"r_pub\"", "\"recoveries\"", "\"consents\"", "\"sig_r\""] {
            assert!(json.contains(field), "{field} missing from {json}");
        }
        assert!(!json.contains("inbox_proof"));
    }

    #[test]
    fn test_binary_msg_frame() {
        let room = "server:main";
        let payload = vec![0xDE, 0xAD, 0xBE, 0xEF];
        let mut frame = Vec::new();
        frame.push(0x03);
        frame.extend_from_slice(room.as_bytes());
        frame.push(0x00);
        frame.extend_from_slice(&payload);
        assert_eq!(frame[0], 0x03);
        assert_eq!(&frame[1..12], b"server:main");
        assert_eq!(frame[12], 0x00);
        assert_eq!(&frame[13..], &[0xDE, 0xAD, 0xBE, 0xEF]);
    }

    #[test]
    fn test_parse_binary_relay_frame() {
        let mut data = Vec::new();
        data.extend_from_slice(b"server:main");
        data.push(0x00);
        data.extend_from_slice(b"12D3KooWPeer");
        data.push(0x00);
        data.extend_from_slice(&[0xCA, 0xFE]);
        let (room, from, payload) = parse_binary_relay_frame(&data).unwrap();
        assert_eq!(room, "server:main");
        assert_eq!(from, "12D3KooWPeer");
        assert_eq!(payload, vec![0xCA, 0xFE]);
    }

    #[test]
    fn test_server_msg_parse_members() {
        let json = r#"{"type":"members","room":"server1","peers":["peer_a","peer_b"]}"#;
        let msg: ServerMsg = serde_json::from_str(json).unwrap();
        match msg {
            ServerMsg::Members { room, peers, proved, .. } => {
                assert_eq!(room, "server1");
                assert_eq!(peers.len(), 2);
                assert_eq!(proved, None, "an open room says nothing of doors");
            }
            _ => panic!("Wrong variant"),
        }
        let locked = r#"{"type":"members","room":"s","peers":["me"],"proved":false}"#;
        assert!(matches!(serde_json::from_str(locked).unwrap(), ServerMsg::Members { proved: Some(false), .. }));
    }

    /// HOL-SEC-121: a catch-up asks for the relay's end mark only when told to, and the
    /// mark reaches the swarm as its own event.
    #[tokio::test]
    async fn a_catchup_asks_for_its_end_mark_only_when_told() {
        let plain = topic_catchup_frame("srv", "~join", 0, false);
        assert_eq!(plain, serde_json::json!({ "type": "topic_catchup", "room": "srv", "channel": "~join", "max_age_secs": 0 }));
        assert_eq!(topic_catchup_frame("srv", "~join", 0, true)["end"], serde_json::json!(true));

        let mut rooms = Rooms::default();
        let mut joins = HashMap::new();
        let (tx, mut rx) = mpsc::unbounded_channel();
        let mark = r#"{"type":"topic_catchup_done","room":"srv","channel":"~join"}"#;
        handle_server_message(&tx, serde_json::from_str(mark).unwrap(), &mut rooms, &mut joins, "", "me", false);
        let Ok(WsEvent::TopicCatchupDone { room, channel }) = rx.try_recv() else { panic!("no end mark") };
        assert_eq!((room.as_str(), channel.as_str()), ("srv", "~join"));
    }

    #[test]
    fn test_server_msg_parse_peer_joined() {
        let json = r#"{"type":"peer_joined","room":"r1","peer_id":"12D3KooW..."}"#;
        let msg: ServerMsg = serde_json::from_str(json).unwrap();
        match msg {
            ServerMsg::PeerJoined { room, peer_id } => {
                assert_eq!(room, "r1");
                assert_eq!(peer_id, "12D3KooW...");
            }
            _ => panic!("Wrong variant"),
        }
    }

    /// Section 9.1: the v3 frame is the v2 frame with `"v":3`, `session` and `in_h`; a
    /// v2 frame carries neither.
    #[test]
    fn the_v3_auth_frame_carries_the_session_and_the_count() {
        let frame = |v: u8, session: Option<&str>, in_h: Option<u64>| {
            serde_json::to_value(ClientMsg::Auth {
                v,
                peer_id: "12D3KooWTest".into(),
                public_key: "AQID".into(),
                timestamp: 1,
                nonce: "ab".repeat(32),
                domain: "relay.example.com".into(),
                signature: "c2ln".into(),
                license_key: None,
                fetch: false,
                session: session.map(str::to_string),
                in_h,
                app: None,
            })
            .unwrap()
        };
        let v3 = frame(3, Some("00112233445566778899aabbccddeeff"), Some(42));
        assert_eq!((v3["v"].as_u64(), v3["session"].as_str(), v3["in_h"].as_u64()), (Some(3), Some("00112233445566778899aabbccddeeff"), Some(42)));
        let fresh = frame(3, Some("new"), Some(0));
        assert_eq!((fresh["session"].as_str(), fresh["in_h"].as_u64()), (Some("new"), Some(0)));
        let v2 = frame(2, None, None);
        assert!(v2.get("session").is_none() && v2.get("in_h").is_none(), "{v2}");
    }

    /// Every command keeps the bytes it had before the outbound queue existed.
    #[test]
    fn commands_keep_their_wire_layout() {
        let bin = |cmd: WsCommand| match command_frame(&cmd) {
            Some(Frame::Binary(b)) => b.to_vec(),
            other => panic!("not binary: {other:?}"),
        };
        let text = |cmd: WsCommand| match command_frame(&cmd) {
            Some(Frame::Text(t)) => serde_json::from_str::<serde_json::Value>(&t).unwrap(),
            other => panic!("not text: {other:?}"),
        };
        assert_eq!(bin(WsCommand::SendToRoom { room_code: "r".into(), data: vec![1, 2] }), b"\x03r\x00\x01\x02");
        assert_eq!(bin(WsCommand::SendDirect { room_code: "r".into(), target_peer: "p".into(), data: vec![1], quiet: false }), b"\x04r\x00p\x00\x01");
        assert_eq!(bin(WsCommand::SendDirectImage { room_code: "r".into(), target_peer: "p".into(), data: vec![1] }), b"\x08r\x00p\x00\x01");
        assert_eq!(bin(WsCommand::SendBinaryDirect { room_code: "r".into(), target_peer: "p".into(), data: vec![1], credit: Default::default() }), b"\x02r\x00p\x00\x01");
        assert_eq!(bin(WsCommand::SendToRoomTopic { room_code: "r".into(), topic: "t".into(), data: vec![1] }), b"\x07r\x00t\x00\x01");
        assert_eq!(
            bin(WsCommand::SendChannelDirect { room_code: "r".into(), target_peer: "p".into(), channel_id: "c".into(), mention: true, data: vec![9] }),
            b"\x09r\x00p\x00c\x00\x01\x09"
        );
        assert_eq!(
            bin(WsCommand::SendChannelDirect { room_code: "r".into(), target_peer: "p".into(), channel_id: "c".into(), mention: false, data: vec![] }),
            b"\x09r\x00p\x00c\x00\x00"
        );
        assert_eq!(text(WsCommand::Subscribe { room_code: "r".into(), topics: vec!["a".into()] }), serde_json::json!({ "type": "subscribe", "room": "r", "topics": ["a"] }));
        assert_eq!(text(WsCommand::SetOfflineBuffer { enabled: true, retention_secs: 5 }), serde_json::json!({ "type": "set_offline_buffer", "enabled": true, "retention_secs": 5 }));
        let prefs = |sib_local| text(WsCommand::SetPushPrefs { prefs_json: r#"{"s":{"level":"all"}}"#.into(), sib_local, sib_view: None });
        assert_eq!(prefs(false)["prefs"]["s"]["level"], "all");
        assert!(prefs(false).get("sib_local").is_none(), "a device that follows its siblings says nothing");
        assert_eq!(prefs(true)["sib_local"], true);
        assert!(prefs(false).get("sib_view").is_none());
        let viewed = text(WsCommand::SetPushPrefs { prefs_json: "{}".into(), sib_local: false, sib_view: Some((4, 9)) });
        assert_eq!(viewed["sib_view"], serde_json::json!({ "at": 4, "set_at": 9 }), "a phone's caught-up view");
        assert_eq!(text(WsCommand::Flush)["type"], "hb", "a flush is a heartbeat in queue order");
        assert!(command_frame(&WsCommand::SetPushPrefs { prefs_json: "not json".into(), sib_local: false, sib_view: None }).is_none(), "malformed prefs write nothing");
        assert_eq!(
            text(WsCommand::MuteSiblings { master: "m".into(), at: 2, set_at: 3, servers: vec!["s".into()] }),
            serde_json::json!({ "type": "mute_siblings", "master": "m", "at": 2, "set_at": 3, "servers": ["s"] })
        );
        assert_eq!(text(WsCommand::KillAck { signal: None }), kill_ack_frame(None));
        assert!(command_frame(&WsCommand::SetDoor { room_code: "r".into(), door: None }).is_none());
        let auth = super::super::ring_auth::RingAuth { owner: "o".into(), ts_ms: 5, sig: "s".into() };
        assert_eq!(
            text(WsCommand::SetTopicBuffer { room_code: "r".into(), channels: vec!["c".into()], retention_secs: 60, clear: false, auth: Some(auth) }),
            serde_json::json!({ "type": "set_topic_buffer", "room": "r", "channels": ["c"], "retention_secs": 60, "clear": false, "owner": "o", "v": 2, "ts": 5, "sig": "s" }),
            "a signed control says it is ring2"
        );
        for frame in [
            command_frame(&WsCommand::SendToRoom { room_code: "r".into(), data: vec![1] }).unwrap(),
            command_frame(&WsCommand::GetTurnCredentials).unwrap(),
            command_frame(&WsCommand::Subscribe { room_code: "r".into(), topics: vec![] }).unwrap(),
        ] {
            assert_eq!(relay_session::client_frame_counts(&frame), 1, "every command is a stream frame: {frame:?}");
        }
    }

    /// The prune reads the seal of a queued frame: a live-only message ranks by its seal
    /// time, everything else (another message, an unsealed or truncated body) is ordinary.
    #[test]
    fn queued_frames_rank_by_what_their_seal_carries() {
        let kp = crate::identity::native_identity::NativeKeypair::from_secret_bytes(&[3; 32]);
        let at = 1_790_000_000_000i64;
        let seal = |msg: &super::super::types::HavenMessage, route: &str| {
            super::super::frame_auth::seal_at(&kp, "r", route, at, [7; 16], &serde_json::to_vec(msg).unwrap())
        };
        let live = seal(&super::super::types::HavenMessage::FriendListRequest, "12D3KooWTarget");
        let kept = seal(&super::super::types::HavenMessage::FriendRemove { at: None }, "12D3KooWTarget");
        assert_eq!(sealed_class(&live), Class::LiveOnly { sealed_ms: at });
        assert_eq!(sealed_class(&kept), Class::Ordinary);
        assert_eq!(sealed_class(b"{\"plain\":true}"), Class::Ordinary);
        assert_eq!(sealed_class(&live[..20]), Class::Ordinary);

        let direct = WsCommand::SendDirect { room_code: "r".into(), target_peer: "12D3KooWTarget".into(), data: live.clone(), quiet: false };
        assert_eq!(direct.class(), Class::LiveOnly { sealed_ms: at });
        let wire = command_frame(&direct).unwrap();
        assert_eq!(WsCommand::frame_class(&wire), Class::LiveOnly { sealed_ms: at }, "a written frame keeps its rank");
        let channel = WsCommand::SendChannelDirect {
            room_code: "r".into(), target_peer: "12D3KooWTarget".into(), channel_id: "c".into(), mention: false, data: live,
        };
        assert_eq!(WsCommand::frame_class(&command_frame(&channel).unwrap()), Class::LiveOnly { sealed_ms: at });
        assert_eq!(WsCommand::JoinRoom { room_code: "r".into() }.class(), Class::RoomState);
        assert_eq!(WsCommand::GetTurnCredentials.class(), Class::Ordinary);
        assert_eq!(binary_payload(b"\x05r\x00x"), None, "a relay opcode is no client frame");
    }

    /// HOL-SEC-282 review L1: a server left and joined again is priced as unknown, never by
    /// the bound it held before the leave. A leave alone keeps the bound (a held server leaves
    /// its room for other reasons, and the node would never send the unchanged value again):
    /// the node unbinds the room once its server is gone (`room_bounds::forget_gone`).
    #[test]
    fn review_pace30_a_rejoined_server_is_priced_as_unknown() {
        let (tx, _rx) = mpsc::unbounded_channel();
        let mut client = Client::new(
            Dial { url: "wss://relay.example/ws".into(), peer_id: "me".into(), keypair_proto: vec![], pub_key_b64: String::new(), license_key: None, fetch: false },
            Timing::default(),
            tx,
            false,
        );
        let room = "0123456789abcdef0123456789abcdef01234567";
        client.enqueue(WsCommand::RoomBound { room_code: room.into(), devices: 2 });
        client.enqueue(WsCommand::JoinRoom { room_code: room.into() });
        client.enqueue(WsCommand::LeaveRoom { room_code: room.into() });
        assert_eq!(relay_pace::devices(&client.rooms, room), 2, "a leave alone keeps the bound");
        client.enqueue(WsCommand::RoomUnbound { room_code: room.into() });
        client.enqueue(WsCommand::JoinRoom { room_code: room.into() });
        assert_eq!(
            relay_pace::devices(&client.rooms, room),
            i64::from(relay_pace::UNKNOWN_SERVER_DEVICES),
            "the rejoined server is priced by the bound it held before the leave"
        );
    }
}
