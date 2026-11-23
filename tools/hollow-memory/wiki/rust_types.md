# Rust Types — NetworkEvent, NodeCommand, HavenMessage, MessageEnvelope

Source: `rust/hollow_core/src/node/types.rs` (~2002 lines)

This file defines every enum and struct that crosses the Rust event loop boundary (Rust-to-Dart, Dart-to-Rust, and wire protocol). All four primary enums live here: `NetworkEvent`, `NodeCommand`, `HavenMessage`, `MessageEnvelope`, plus all helper types referenced by their fields.

---

## Security Constants

- `MAX_SDP_SIZE` = 64 KB — upper bound for SDP payloads; realistic SDP is 2-10 KB
- `MAX_PEER_EXCHANGE_SIZE` = 50 — max peers in a single PeerExchange gossip message
- `MAX_BROADCAST_TTL` = 8 — max allowed TTL on incoming BroadcastMeta gossip messages
- `default_broadcast_ttl()` — returns `gossip::DEFAULT_BROADCAST_TTL` for serde backward compat with old peers
- `VC_SIGNAL_RATE_BURST` = 30 — voice channel signaling rate limiter burst capacity per peer
- `VC_SIGNAL_RATE_REFILL` = 10 — tokens per second per peer

## Utility Functions

### `types.rs:dm_room_code(peer_a, peer_b) -> String`
Re-export of `node/dm_room.rs::dm_room_code` (design A-D1 phase E, 2026-09-28). The room is `hex(HMAC-SHA256(X25519(our master, their master), "hollow-dm-room1" | lo | hi))[..16]`, 32 hex chars: both ends derive the same name, but only the two identities can (a hash of the public ids let anyone who knew both find the room and watch its roster). Needs the local master registered with `dm_room::register` (done in `spawn_node`/`spawn_node_mock`, the push fetch and the iOS NSE); an unregistered pair gets an unguessable name that routes nowhere, logged. Results are cached per sorted pair.

---

## NetworkEvent (Rust -> Dart)

Emitted via `StreamSink` from the Rust event loop to Dart. Consumed by `EventStreamNotifier` in `event_provider.dart`. Each variant maps to a specific handler branch in the Dart event stream listener.

### Core Connectivity

- **`PeerDiscovered { peer: DiscoveredPeer }`** — a new peer was discovered on the local network or via signaling. Contains peer_id and addresses.
- **`PeerExpired { peer_id }`** — a previously discovered peer timed out (no keepalive response).
- **`PeerDisconnected { peer_id }`** — a peer left the WS room or its connection dropped.
- **`RoomCleared`** — the local node left all WS rooms (cleanup event).
- **`Listening { address }`** — the node started listening on the given address.
- **`Error { message }`** — generic error event for non-fatal issues.

### Key Exchange & Sessions

- **`KeyExchangeStarted { peer_id }`** — Olm key exchange initiated with a peer.
- **`KeyExchangeProgress { peer_id, stage }`** — progress update during key exchange (e.g., "sending_key_bundle", "creating_session").
- **`SessionEstablished { peer_id }`** — Olm session fully established; encrypted messaging ready.

### Direct Messages

- **`MessageReceived { from_peer, text, timestamp, message_id, reply_to_mid, link_preview, signature, public_key, album_id }`** — an incoming DM was decrypted and delivered. `link_preview` is `Option<LinkPreviewRef>` for sender-generated URL previews. `signature`/`public_key` are Ed25519 verification data.
- **`MessageSent { to_peer, message_id, timestamp, signature, public_key }`** — confirms a DM was successfully encrypted and dispatched. Timestamp is hydrated from Rust's signed value (not Dart `DateTime.now()`).
- **`MessageSendFailed { to_peer, error }`** — DM send failed (no session, peer offline, etc.).
- **`DmMessageEdited { peer_id, message_id, new_text, edited_at, signature, public_key }`** — a DM was edited by the sender.
- **`DmMessageDeleted { peer_id, message_id, deleted_at }`** — a DM was soft-deleted (hidden).
- **`DmSyncCompleted { peer_id, new_message_count }`** — DM sync batch from a peer finished processing.

### Channel Messages

- **`ChannelMessageReceived { server_id, channel_id, from_peer, text, timestamp, message_id, reply_to_mid, link_preview, signature, public_key, album_id }`** — a channel message received (decrypted from MLS or Olm). Same signature/preview/album fields as DM. Internally `album_id` is `Option<BoxedAlbumId>` (`Box<String>`): a by-value `String` grew `NetworkEvent` enough to overflow the tokio worker stack; the FFI mirror unboxes it.
- **`ChannelMessageSent { server_id, channel_id, message_id, timestamp, signature, public_key }`** — confirms channel message sent.
- **`ChannelMessageEdited { server_id, channel_id, message_id, new_text, edited_at, signature, public_key }`** — channel message edited.
- **`ChannelMessageDeleted { server_id, channel_id, message_id, deleted_at }`** — channel message soft-deleted.

### Emoji Reactions

- **`ChannelReactionAdded { server_id, channel_id, message_id, emoji, reactor, added_at }`** — reaction added to a channel message.
- **`DmReactionAdded { peer_id, message_id, emoji, reactor, added_at }`** — reaction added to a DM.
- **`ChannelReactionRemoved { server_id, channel_id, message_id, emoji, reactor, removed_at }`** — reaction removed from channel message.
- **`DmReactionRemoved { peer_id, message_id, emoji, reactor, removed_at }`** — reaction removed from DM.

### CRDT / Server Events

- **`ServerCreated { server_id, name }`** — local user created a new server.
- **`ServerUpdated { server_id }`** — server state changed (CRDT op applied affecting permissions, channels, labels, etc.). Dart handler invalidates `myPermissionsProvider`, `myRoleProvider`, `serverMembersProvider`. CRITICAL: new CrdtPayload variants must explicitly emit this, not fall into the `_ =>` wildcard.
- **`ChannelAdded { server_id, channel_id, name, channel_type }`** — a channel was added to a server.
- **`ChannelRemoved { server_id, channel_id }`** — a channel was removed.
- **`ChannelRenamed { server_id, channel_id, new_name }`** — a channel was renamed.
- **`ServerDeleted { server_id }`** — server was deleted by owner.
- **`MemberJoined { server_id, peer_id }`** — a new member joined the server.
- **`MemberLeft { server_id, peer_id }`** — a member left the server.
- **`SyncCompleted { server_id, ops_applied }`** — CRDT sync finished with N ops applied. Emitted from the `_ =>` wildcard in MLS path (does NOT trigger provider invalidation for permissions/roles).
- **`ServerJoined { server_id, name }`** — local user successfully joined a server (invite accepted, MLS welcome received).
- **`ServerJoinFailed { server_id, reason }`**: LEGACY, kept for old Dart builds. No Rust code emits it any more (pending joins rung 1, 2026-08-29): a join with nobody online PARKS instead of failing, see `ServerJoinParked` below.
- **`ServerJoinParked { server_id }`** (pending joins rung 1): the live window elapsed (3 s when the server room is empty, 15 s otherwise, 2026-09-05) with nobody there to answer. NOT a failure: the request is persisted locally and deposited into the server room's `~join` ring; the UI shows a pending tile.
- **`PendingJoinUpdated { server_id, state, reason }`** (pending joins rung 1): a parked join changed state. `state` is one of `"rejected"` (a member said no; `reason` carries why), `"admitted"` (the CRDT half completed, fires just BEFORE `ServerJoined`), `"ready"` (the MLS leaf finally formed, `MlsWelcome`), or `"discarded"` (the user gave up, or an interactive refusal, `nsfw_confirm:`/`twitch_required:`, cleared the row so its dialog can show). `reason` is empty except on `"rejected"`.
- **`RoleChanged { server_id, peer_id, new_role }`** — a member's power role changed.

### Message Sync

- **`MessageSyncStarted { server_id, peer_id }`** — channel message sync started with a peer.
- **`MessageSyncCompleted { server_id, new_message_count }`** — channel message sync finished.
- **`MessageSyncFailed { server_id, error }`** — sync failed.
- **`MessageSyncProgress { server_id, channel_id, received_count, total_count }`** — per-channel sync progress update.

### Profile

- **`ProfileUpdated { peer_id }`** — a peer's profile was updated (display name, status, avatar, banner, about_me). Dart re-reads from local cache.

### Friends

- **`FriendRequestReceived { peer_id }`** — incoming friend request.
- **`FriendRequestAccepted { peer_id }`** — friend request was accepted by the remote peer.
- **`FriendRequestRejected { peer_id }`** — friend request was rejected.
- **`FriendRemoved { peer_id }`** — friend was removed.

### Typing & Presence

- **`TypingStarted { peer_id, server_id, channel_id }`** — a peer started typing. `server_id`/`channel_id` empty for DMs.
- **`PeerStatusChanged { peer_id, status }`** — peer's online/invisible status changed. Phase 6.75.

### Pinned Messages

- **`MessagePinned { server_id, channel_id, message_id }`** — message was pinned.
- **`MessageUnpinned { server_id, channel_id, message_id }`** — message was unpinned.

### File Transfer

- **`FileHeaderReceived { file_id, file_name, size_bytes, is_image, width, height, message_id, sender_id, server_id, channel_id, video_thumb, share_ref }`** — file metadata header received. `server_id` empty for DMs, `channel_id` is peer_id for DMs. `video_thumb: Option<VideoThumbRef>` present when the file is a thumbnail for a vault video. `share_ref: Option<ShareRef>` present when file bytes come via Share P2P instead of direct stream.
- **`FileProgress { file_id, chunks_received, total_chunks }`** — file download progress.
- **`FileCompleted { file_id, disk_path }`** — file download finished, written to disk. CRITICAL: sender side must also emit this for new FileHeader fields to appear in sender's UI.
- **`FileFailed { file_id, error }`** — file transfer failed.

### Vault Shard Events

- **`ShardStored { server_id, content_id, shard_index, from_peer }`** — a shard was stored locally.
- **`ShardStoreAckReceived { server_id, content_id, shard_index, success, error }`** — acknowledgment that a remote peer stored our shard.
- **`ShardStoreFailed { server_id, content_id, shard_index, target_peer, error }`** — shard storage failed on a target peer.
- **`ShardDeleted { server_id, content_id }`** — all shards for a content item were deleted locally.
- **`ShardReceived { server_id, content_id, shard_index, from_peer }`** — a requested shard was received.
- **`ShardRequestFailed { server_id, content_id, shard_index, error }`** — shard retrieval failed.

### Vault Upload/Download Pipeline

- **`VaultUploadProgress { server_id, content_id, phase, progress }`** — upload pipeline progress. `phase` is e.g. "encrypting", "erasure_coding", "distributing". `progress` is 0.0-1.0.
- **`VaultUploadComplete { server_id, content_id, channel_id }`** — vault upload finished.
- **`VaultUploadFailed { server_id, content_id, error }`** — vault upload failed.
- **`VaultDownloadProgress { server_id, content_id, phase, progress }`** — download pipeline progress.
- **`VaultDownloadComplete { server_id, content_id, disk_path }`** — vault download finished, file written.
- **`VaultDownloadFailed { server_id, content_id, error }`** — vault download failed.

### Vault Rebalancing

- **`RebalanceStarted { server_id, shards_to_move }`** — shard rebalancing started (member join/leave triggered redistribution).
- **`RebalanceProgress { server_id, moved, total }`** — rebalancing progress.
- **`RebalanceCompleted { server_id }`** — rebalancing finished.
- **`VaultUploadReplicationFallback { server_id, content_id, online, needed }`** — vault guard detected insufficient peers for erasure coding; fell back to full replication.

### WebRTC Events

- **`WebRtcSignal { peer_id, signal_type, payload, conn_id }`** — forward incoming WebRTC signaling to Dart (SDP offer/answer, ICE candidate). `conn_id` identifies the specific connection.
- **`WebRtcSendFile { peer_id, transfer_id, file_path, total_size, kind, shard_index, chunk_index }`** — tells Dart to send a file over WebRTC data channel. `kind` is "file", "shard", or "share_chunk". `chunk_index` only meaningful for "share_chunk".

### Voice Call Events

- **`CallSignal { peer_id, signal_type, payload }`** — forward incoming 1:1 voice call signaling to Dart.

### Voice Channel Events

- **`VoiceChannelJoined { server_id, channel_id, peer_id }`** — a peer joined a voice channel.
- **`VoiceChannelLeft { server_id, channel_id, peer_id }`** — a peer left a voice channel.
- **`VoiceChannelSignal { server_id, channel_id, peer_id, signal_type, payload }`** — voice channel WebRTC signaling forwarded to Dart.
- **`VoiceChannelModeChanged { server_id, channel_id, mode, gossip_neighbors }`** — voice channel topology changed between "mesh" and "gossip". `gossip_neighbors` lists peers for gossip relay tree.
- **`MlsEpochChanged { server_id, epoch, sframe_key, channel_id }`** — MLS epoch rotated; Dart must update the SFrame encryption key for voice/video. `channel_id` (serde-default `Option<String>`) is `Some(cid)` when the key belongs to a restricted channel's per-channel MLS SUBGROUP (Phase 2 voice) — Dart routes it to that voice channel's cryptor only; `None` = the server-wide group key. Defined in BOTH `node::types` and `crate::api::network` — an FFI change requiring codegen.

### Gossip Relay Tree

- **`GossipConnect { peer_id }`** — Dart should establish a WebRTC data channel to this peer (gossip neighbor).
- **`GossipDisconnect { peer_id }`** — Dart should close the WebRTC data channel to this peer.
- **`GossipRelayFile { broadcast_id, ttl, origin_peer_id, file_path, total_size, kind, shard_index, exclude_peer_id, server_id, channel_id }`** — tells Dart to relay a file broadcast to gossip neighbors, excluding the sender. `ttl` is decremented each hop.

### Recovery Pool Events

- **`RecoveryPoolCreated { server_id, invite_link }`** — recovery pool was created, invite link ready.
- **`RecoveryPoolJoined { server_id }`** — successfully joined a recovery pool.
- **`RecoveryPoolJoinFailed { server_id, reason }`** — failed to join recovery pool.
- **`RecoveryPoolMemberJoined { server_id, peer_id }`** — a peer joined the recovery pool.
- **`RecoveryPoolMemberLeft { server_id, peer_id }`** — a peer left the recovery pool.
- **`RecoveryPoolStatus { server_id, total_files, reconstructable, partial, no_shards, progress_pct }`** — pool-wide status dashboard update.
- **`RecoveryPoolShardTransferred { server_id, content_id, shard_index }`** — a shard was transferred within the recovery pool.
- **`RecoveryPoolFileRecovered { server_id, content_id, disk_path }`** — a file was fully recovered from pool shards.
- **`RecoveryPoolStopped { server_id }`** — recovery pool stopped.

### Hollow Share Events (Phase 7A)

- **`ShareManifestReady { root_hash, file_name, total_size, chunk_count }`** — manifest fetched and verified; download can be started.
- **`ShareProgress { root_hash, chunks_have, chunks_total, seeders, leechers, bytes_per_sec }`** — periodic progress for active share download or seed.
- **`ShareCompleted { root_hash, disk_path }`** — download finished, file written.
- **`ShareFailed { root_hash, error }`** — fatal error, swarm state dropped.
- **`ShareSeedingChanged { root_hash, seeding, seeders, leechers, bytes_uploaded }`** — seeding flag toggled (manual or auto-seed on completion).
- **`ShareCreated { root_hash, link, file_name, total_size }`** — `share_create_from_file` finished; share link ready.
- **`ShareCreatedHidden { root_hash, key_hex, file_name, total_size }`** — hidden share created for large file / video streaming. Contains root_hash + key_hex needed to build a `ShareRef` for the FileHeader.
- **`ShareList { entries: Vec<ShareEntryRef> }`** — result of `ShareList` command, streamed back via event.
- **`ShareNeedWebRtc { peer_id, hidden }`** — a share peer needs a WebRTC connection. Dart should call `ensureConnection`. `hidden` = true means use TURN-enabled ICE config.

### License & Misc

- **`LicenseError { reason }`** — license key validation failed.
- **`TwitchJoinRejected { server_id, reason }`** — Twitch-gated server join was rejected (no follow/sub).
- **`RoomBudgetUpdate { joined, limit }`** — current WS room count vs budget (2000 cap).
- **`RoomCapHit { room }`** — attempted to join a room but budget was exhausted.

---

## NodeCommand (Dart -> Rust)

Commands sent from the Flutter FFI layer into the Rust swarm event loop via `mpsc::UnboundedSender<NodeCommand>`. Processed in `swarm.rs:run_event_loop()` match arms, delegated to handler modules.

### Direct Messages

- **`SendMessage { peer_id, text, message_id, reply_to_mid, link_preview }`** — send a DM. Handler: `message_ops.rs:handle_send_dm()`. `link_preview: Option<LinkPreviewRef>` for sender-side URL preview. `reply_to_mid: Option<String>` for reply threading.
- **`EditDmMessage { peer_id, message_id, new_text }`** — edit a DM. Handler: `message_ops.rs:handle_edit_dm()`.
- **`DeleteDmMessage { peer_id, message_id }`** — soft-delete a DM. Handler: `message_ops.rs:handle_delete_dm()`.

### Channel Messages

- **`SendChannelMessage { server_id, channel_id, text, message_id, reply_to_mid, link_preview }`** — send a channel message. Handler: `message_ops.rs:handle_send_channel_message()`.
- **`EditChannelMessage { server_id, channel_id, message_id, new_text }`** — edit a channel message. Handler: `message_ops.rs:handle_edit_channel_message()`.
- **`DeleteChannelMessage { server_id, channel_id, message_id }`** — soft-delete a channel message. Handler: `message_ops.rs:handle_delete_channel_message()`.

### Emoji Reactions

- **`AddChannelReaction { server_id, channel_id, message_id, emoji }`** — add reaction to channel message. Handler: `message_ops.rs:handle_add_channel_reaction()`.
- **`AddDmReaction { peer_id, message_id, emoji }`** — add reaction to DM. Handler: `message_ops.rs:handle_add_dm_reaction()`.
- **`RemoveChannelReaction { server_id, channel_id, message_id, emoji }`** — remove channel reaction. Handler: `message_ops.rs:handle_remove_channel_reaction()`.
- **`RemoveDmReaction { peer_id, message_id, emoji }`** — remove DM reaction. Handler: `message_ops.rs:handle_remove_dm_reaction()`.

### Room Management

- **`JoinRoom { room_code }`** — join a WS relay room. Processed directly in swarm.rs event loop (sends JoinRoom to WS client).

### CRDT / Server Commands

- **`CreateServer { name }`** — create a new server. Handler: `sync_handler.rs:handle_create_server()`.
- **`CreateChannel { server_id, channel_id, name, category, channel_type }`** — add a channel. `channel_type` is "text" or "voice". `category: Option<String>` for channel grouping. `channel_id` is minted by the SENDER via `new_channel_id()`, so the FFI can hand the real id back to the UI in the same call. Handler: `sync_handler.rs:handle_create_channel()`.
- **`RemoveChannel { server_id, channel_id }`** — remove a channel. Handler: `sync_handler.rs:handle_remove_channel()`.
- **`RenameServer { server_id, new_name }`** — rename a server. Handler: `sync_handler.rs`.
- **`RenameChannel { server_id, channel_id, new_name }`** — rename a channel. Handler: `sync_handler.rs`.
- **`UpdateServerSetting { server_id, key, value }`** — update a server setting (icon, description, twitch gate, etc.). Handler: `sync_handler.rs`.
- **`DeleteServer { server_id }`** — delete server (owner only). Handler: `sync_handler.rs:handle_delete_server()`.
- **`JoinServer { server_id, twitch_proof_json, nsfw_confirmed }`**: request to join a server. `twitch_proof_json: Option<String>` for Twitch-gated servers; `nsfw_confirmed: bool` set after the user accepts the NSFW consent prompt on a re-request. Handler: `sync_handler.rs:handle_join_server()`. **Pending joins rung 1 (2026-08-29):** a join with nobody online no longer fails after 15s, it PARKS (persisted row + `ServerJoinParked`), see `NetworkEvent::ServerJoinParked`/`PendingJoinUpdated` and `NodeCommand::DiscardPendingJoin`/`RequestPendingJoinAgain` below.
- **`DiscardPendingJoin { server_id }`** (pending joins rung 1): user gave up on a pending or rejected tile, drops the local row + RAM entry, leaves the WS room (so a late admission's buffered snapshot can never reach us), emits `PendingJoinUpdated{discarded}`. Handler: `sync_handler.rs:handle_discard_pending_join()`.
- **`RequestPendingJoinAgain { server_id }`** ("Request again" on a rejected tile): re-runs `handle_join_server()` with the row's stored NSFW consent / Twitch proof under a FRESH nonce. Deliberately NOT `RetryPendingJoin`, which is the internal 4s coordinator-window re-ask and must keep the SAME nonce.
- **`RequestChannelSync { server_id, channel_id }`** — manually request channel message sync. Handler: `sync_handler.rs`.
- **`LeaveServer { server_id }`** — leave a server voluntarily. Handler: `sync_handler.rs:handle_leave_server()`.

### Roles & Permissions

- **`ChangeRole { server_id, peer_id, new_role }`** — change a member's power role (Owner/Admin/Moderator/Member). Handler: `sync_handler.rs`.
- **`KickMember { server_id, peer_id }`** — kick a member. Handler: `sync_handler.rs`.
- **`BanMember { server_id, peer_id }`** — ban a member. Handler: `sync_handler.rs`.
- **`UnbanMember { server_id, peer_id }`** — unban a member. Handler: `sync_handler.rs`.
- **`ChangeRolePermissions { server_id, role, permissions }`** — update permission bitmask for a power role. Tier-gated (can only edit roles below your own rank). Handler: `sync_handler.rs`.

### Labels

- **`CreateLabel { server_id, name, color }`** — create a cosmetic label. Handler: `sync_handler.rs`.
- **`DeleteLabel { server_id, label_id }`** — delete a label. Handler: `sync_handler.rs`.
- **`UpdateLabel { server_id, label_id, name, color }`** — update label name/color. Handler: `sync_handler.rs`.
- **`AssignLabel { server_id, label_id, peer_id }`** — assign a label to a member. Handler: `sync_handler.rs`.
- **`UnassignLabel { server_id, label_id, peer_id }`** — remove a label from a member. Handler: `sync_handler.rs`.

### Channel Modes

- **`SetChannelVisibility { server_id, channel_id, visibility }`** — set who can see a channel ("all", or specific role names). Handler: `sync_handler.rs`.
- **`SetChannelPosting { server_id, channel_id, posting }`** — set who can post in a channel ("all", "moderator+", "admin+"). Handler: `sync_handler.rs`.
- **`SetChannelPublic { server_id, channel_id, is_public }`** — toggle public (plaintext) vs private (MLS-encrypted) message transport for a channel. Handler: `sync_handler.rs:handle_set_channel_public()`.

### Guest Sync

- **`RequestPublicChannels { server_id }`** — if member, emit from local state; else join WS room as guest + broadcast request.
- **`RequestPublicChannelSync { server_id, channel_id, before_timestamp }`** — if member, serve from local DB; else broadcast to room.
- **`LeaveGuestRoom { server_id }`** — remove from `guest_rooms`, leave WS room.

### Member Metadata

- **`SetNickname { server_id, peer_id, nickname }`** — set a member's server-specific nickname. Handler: `sync_handler.rs`.
- **`SetTwitchUsername { server_id, peer_id, twitch_username }`** — set a member's Twitch username. Handler: `sync_handler.rs`.
- **`NotifyShutdown`** — app is shutting down; broadcast `PeerDisconnecting` to all connected peers. Handler: swarm.rs directly.

### Profile

- **`UpdateProfile { display_name, status, about_me, avatar_bytes, banner_bytes }`** — update local user's profile. `avatar_bytes`/`banner_bytes` are `Option<Vec<u8>>` raw image data. Handler: `social.rs:handle_update_profile()`.

### Friends

- **`SendFriendRequest { peer_id }`** — send a friend request. Handler: `social.rs:handle_send_friend_request()`.
- **`AcceptFriendRequest { peer_id }`** — accept a friend request. Handler: `social.rs:handle_accept_friend_request()`.
- **`RejectFriendRequest { peer_id }`** — reject a friend request. Handler: `social.rs:handle_reject_friend_request()`.
- **`RemoveFriend { peer_id }`** — remove a friend. Handler: `social.rs:handle_remove_friend()`.

### Typing & Presence

- **`SendTypingIndicator { server_id, channel_id }`** — send typing indicator. Handler: `social.rs:handle_send_typing()`.
- **`SetInvisible { invisible }`** — toggle invisible mode. Sends `StatusUpdate` to all connected peers. Handler: `social.rs`.

### Channel Layout & Pinning

- **`UpdateChannelLayout { server_id, layout_json }`** — persist channel layout (ordering, categories). Handler: `sync_handler.rs`.
- **`PinMessage { server_id, channel_id, message_id }`** — pin a message. Handler: `sync_handler.rs`.
- **`UnpinMessage { server_id, channel_id, message_id }`** — unpin a message. Handler: `sync_handler.rs`.

### File Sharing

- **`SendFile(Box<SendFilePayload>)`** — send a file. Boxed to reduce enum size. `SendFilePayload` fields: `peer_id` (DMs), `server_id`+`channel_id` (channels), `file_path`, `message_id`, `message_text`, `vthumb: Option<VideoThumbRef>`, `override_width`/`override_height` (video preview), `share_ref: Option<ShareRef>` (>34 MB files), `album: Option<String>` (signed album grouping id). Handler: `file_handler.rs:handle_send_file()`. `DirectMessagePayload`, `ChannelMessagePayload` and `FileHeaderPayload` also carry `album` (serde default, skipped when none, so album-less traffic serializes byte-identically).
- **`RequestFile { file_id, peer_id, chunks }`** — request file chunks from a peer. `chunks` empty = all. Handler: `file_handler.rs:handle_request_file()`.

### Storage Pledge

- **`SetStoragePledge { server_id, pledge_bytes }`** — set how much disk space user pledges for vault shards. Handler: `vault_ops.rs`.

### Vault Operations

- **`VaultUploadFile(Box<VaultUploadFilePayload>)`** — upload a file to the vault (erasure-coded shard distribution). Boxed to reduce enum size. `VaultUploadFilePayload` fields: `server_id`, `channel_id`, `file_name`, `mime_type`, `message_id`, `ciphertext`, `aes_key`, `aes_nonce`, `original_size`, `content_id`. Handler: `vault_ops.rs:handle_vault_upload()`.
- **`VaultDownloadFile { server_id, content_id }`** — download a file from the vault (collect shards, reconstruct). Handler: `vault_ops.rs:handle_vault_download()`.
- **`DeleteVaultContent { server_id, content_id }`** — delete vault content (admin-only). Handler: `vault_ops.rs`.
- **`RequestShardFromPeer { server_id, content_id, shard_index, shard_key, target_peer }`** — request a specific shard from a specific peer. Handler: `vault_ops.rs`.
- **`StoreShardOnPeer { server_id, content_id, shard_index, shard_key, k, m, total_data_size, storage_tier, data, target_peer }`** — send a shard to a specific peer for storage. `k`/`m` are Reed-Solomon parameters. `storage_tier` is "standard", "low", or "permanent". Handler: `vault_ops.rs`.

### WebRTC Commands

- **`WebRtcPeerConnected { peer_id }`** — Dart notifies Rust that a WebRTC data channel is established. Handler: swarm.rs.
- **`WebRtcPeerDisconnected { peer_id }`** — Dart notifies Rust that a WebRTC data channel closed. Handler: swarm.rs.
- **`WebRtcSendSignal { peer_id, signal_type, payload, conn_id }`** — Dart sends a WebRTC signal (SDP/ICE) to relay to a peer. Handler: swarm.rs.
- **`WebRtcTransferComplete { transfer_id, temp_path, sender_peer_id, kind, shard_index, chunk_index }`** — Dart reports a completed WebRTC file receive. `kind` is "file", "shard", or "share_chunk". Handler: `file_handler.rs` / `vault_ops.rs` depending on kind.
- **`WebRtcSendComplete { transfer_id }`** — Dart reports a completed WebRTC file send. Handler: swarm.rs.
- **`WebRtcTransferFailed { transfer_id, peer_id, error }`** — WebRTC transfer failed. Handler: swarm.rs.
- **`WebRtcBroadcastReceived { transfer_id, broadcast_id, ttl, origin_peer_id, sender_peer_id, temp_path, total_size, kind, shard_index }`** — Dart reports a completed broadcast file transfer for gossip relay decision. Handler: `gossip_relay.rs`.
- **`WebRtcPingReport { peer_id, rtt_ms }`** — Dart reports data channel keepalive RTT for peer scoring in gossip overlay. Handler: `gossip.rs`.

### Voice Call Commands

- **`CallSendSignal { peer_id, signal_type, payload }`** — send 1:1 voice call signaling (SDP/ICE/invite/accept/etc.). Handler: `voice_handler.rs`.

### Voice Channel Commands

- **`VoiceChannelJoin { server_id, channel_id }`** — join a voice channel. Handler: `voice_handler.rs:handle_vc_join()`.
- **`VoiceChannelLeave { server_id, channel_id }`** — leave a voice channel. Handler: `voice_handler.rs:handle_vc_leave()`.
- **`VoiceChannelSendSignal { server_id, channel_id, peer_id, signal_type, payload }`** — send voice channel signaling to a specific peer. Handler: `voice_handler.rs`.

### Gossip Relay Tree

- **`CheckPendingJoinTimeout { server_id, only_if_empty }`** — internal: check if a pending server join timed out (timer-driven). `only_if_empty` = the 3 s short window that parks only when the server room holds no other device (2026-09-05). Handler: swarm.rs.

### Recovery Pool Commands

- **`InitiateRecoveryPool { server_id, token }`** — create a recovery pool for a dead server. Handler: `recovery_pool.rs`.
- **`JoinRecoveryPool { server_id, token }`** — join an existing recovery pool. Handler: `recovery_pool.rs`.
- **`StopRecoveryPool { server_id }`** — stop a recovery pool. Handler: `recovery_pool.rs`.

### Hollow Share Commands (Phase 7A)

- **`ShareCreate { source_path }`** — build ShareManifest from a local file, persist, generate link, start auto-seeding. Emits `ShareCreated`. Handler: `swarm.rs` (share module).
- **`ShareCreateHidden { source_path }`** — create a hidden share (not shown in Share tab) for large file / video streaming. Emits `ShareCreatedHidden`. Handler: `swarm.rs` (share module).
- **`ShareOpenLink { link, server_id, context_type }`** — decode a `hollow://share/` link, join swarm room, fetch manifest. `server_id`/`context_type` are optional metadata. Emits `ShareManifestReady` or `ShareFailed`. Handler: `swarm.rs`.
- **`ShareStart { root_hash, save_dir, link, sequential }`** — begin downloading chunks. `sequential: true` for video streaming (in-order fetch). Handler: `swarm.rs`.
- **`ShareCancel { root_hash }`** — stop an in-flight download (keeps partial + bitmap for resume). Handler: `swarm.rs`.
- **`ShareSetSeeding { root_hash, seeding }`** — toggle seeding for a completed share (joins/leaves swarm room). Handler: `swarm.rs`.
- **`ShareRemove { root_hash, delete_file }`** — drop a share entry. `delete_file: true` also unlinks file/partial. Handler: `swarm.rs`.
- **`ShareList`** — enumerate persisted shares; result returned via `NetworkEvent::ShareList`. Handler: `swarm.rs`.

---

## HavenMessage (Wire Protocol)

The plaintext wire protocol enum. Serialized as JSON with `#[serde(tag = "type")]`. Used for WS relay messages and as the plaintext content inside Olm `Encrypted` envelopes. All variants use `#[serde(rename = "...")]` for compact wire names.

### Key Exchange

- **`KeyRequest`** — `"key_request"` — initiator requests Olm key bundle from peer.
- **`KeyBundle { identity_key, one_time_key }`** — `"key_bundle"` — responder sends Olm key material (identity key + one-time prekey).
- **`Encrypted { message_type, body, identity_key }`** — `"encrypted"` — Olm-encrypted payload. `message_type` is 0 (PreKey) or 1 (Normal). `body` is base64 ciphertext. `identity_key` present for PreKey messages.
- **`Ack`** — `"ack"` — acknowledgment (generic).

### 0.14 additions (variants and events)

- **`AgeGateSync { entry }`** (`"age_gate_sync"`, Carried/Olm, own devices only, also deposited in our own inbox): the identity's age-restricted choice for its phones.
- **`SharedServers { ask, servers, part, pad }`** (`"shared_servers"`, Olm only, DEVICE_PROOF_DESIGN 8.7): which servers a friend shares with our identity, asked by a fresh install after a phrase recovery and answered in four frames of one size by a friend device that counts the asker.
- **`VoiceChannelFwdWant`** (`"vc_fwd_want"`, targeted, Olm): a leg's ask for forwarded voices (gossip forwarding ships OFF).
- **`MlsKeyPackage` / its forward / `MlsKeyPackageAck`** now ride Olm only (Lane::Carried), sent only via `crypto_handler::carry_key_package`.
- **`MemberAdded.ask`** carries the joiner's `JoinAsk` (`hollow-join-ask2` names the invite key, `hollow-join-ask3` also our identity's own leave a rejoin follows, only when its stamp leads the joiner's wall clock; never a kick while 0.14.x interop lasts); **`MemberRemoved.seen`** the kicker's seen grants; **`CrdtOp.dev`** the device proof (wiki `rust_crdt`).
- NetworkEvents: `AgeGateChanged { allowed }`, `ServerUnavailable { server_id }` / `ServerAvailable { server_id }` (relay refusal and lift), `RelayDenied { kind }` (`account_denied` / `network_denied`).
- NodeCommands: `ResetInviteLink`, `AgeGateChanged`, `RevokeDevice { device_peer_id, mode: RemoveMode, with_dependents }` (retire vs lost or stolen), `RetryRelayDenials`, `RetryRelayDenial { room }`, `ChooseRestore`, `RefoldReviews`, `AnswerRefold`.

### CRDT Sync (Plaintext Path)

These are the plaintext variants used before MLS is established or as fallback. MLS path uses `MessageEnvelope` equivalents.

- **`SyncRequest { server_id, state_vector_json, mls_epoch, nonce, full, digest, x }`** (`"sync_request"`): CRDT catch-up ask. `digest` (range digest) is the form for every self-certifying id; `state_vector_json` is read ONLY for a legacy id (`op_sync::reads_vector`, 0.14: the `dg` mark and vector re-asks are deleted; a vector ask for a 40-hex id is answered with nothing). `full` = one page of the whole log (`crdt_resync`); `x: Option<Box<sync_ext::AskExt>>` carries rosters (`want_rosters`), the floor round and the witness ask (track C); `nonce` is echoed by the answer.
- **`SyncResponse { server_id, ops_json }`** — `"sync_response"` — response with missing CRDT ops.
- **`CrdtOpBroadcast { server_id, op_json }`** — `"crdt_op"` — broadcast a single CRDT operation to all server members.
- **`ServerJoinRequest { server_id, twitch_proof_json, nsfw_confirmed, requested_at, device_list, parked, key_package }`** (`"join_request"`): request to join a server. `twitch_proof_json` optional for Twitch-gated servers. **Pending joins rung 1 (2026-08-29), all `#[serde(default)]` for backward compat:** `nsfw_confirmed: bool` (set after the joiner accepts the NSFW prompt); `requested_at: i64` (Unix ms, the request NONCE, since every answer names it so a ring-replayed copy can never resolve a newer request; `0` means a pre-rung-1 client); `device_list: Option<SignedDeviceList>` (the joiner's OWN master-signed device list, since a member serving a PARKED copy has never been online with the joiner, so `resolve(sender_device)` alone would attribute the join to the wrong DEVICE id; absent means pre-rung-1, falls back to the resolver); `parked: bool` (true ONLY on the copy deposited into the room's `~join` ring, held to stricter rules than the live unicast copy: no coordinator-gate bypass, no interactive rejection written back into the ring).
  - `key_package: Option<String>` (`#[serde(default)]`, skipped when `None`, 2026-09-05): the joiner's serialised MLS KeyPackage, base64, set ONLY on the parked ring copy so the admitting member can seat the leaf in the same batch as the membership. Public material; ring exposure unchanged.
- **`ServerJoinRejected { server_id, reason, requested_at }`** (`"join_rejected"`): join request rejected. `requested_at: i64` (`#[serde(default)]`, pending joins rung 1) names the ask being refused: this frame now rides the deterministic server room and is BUFFERED for an absent joiner, so a stale copy replayed on the joiner's next room join (normally them asking again) must not kill the fresh request; `0` means pre-rung-1, "refuse whatever is pending".
- **`ServerJoinResolved { server_id, joiner_master, requested_at, admitted, reason, op_json }`** (`"join_resolved"`, pending joins rung 1): a member's answer to a join, published on the server room's `~join` pseudo-topic so it survives the joiner being offline AND tells other members the join is already resolved (a late member never re-serves it). `joiner_master` is the joiner's MASTER identity (never a device id), the key both the CRDT member entry and the local `join_resolutions` map are stamped under. `reason` is `""` when admitted, else the same string `ServerJoinRejected` carries. `op_json: Option<String>` carries the `MemberAdded` CrdtOp JSON when admitted, NOT a second CRDT ingest path: receivers route it through the same author-validated `apply_remote_crdt_op` the plaintext `CrdtOpBroadcast` arm uses. All fields `#[serde(default)]`.
- **`ServerDeleteBroadcast { server_id }`** — `"server_delete"` — owner broadcast: server deleted.
- **`MemberKickBroadcast { server_id }`** — `"member_kick"` — sent to kicked member so they remove themselves.

### Channel Sync

- **`ChannelSyncRequest { server_id, channel_id, since_timestamp, sender_timestamps, gap, partial_ok, until, newest_first, limit, from_row, until_mid }`** (0.15 history sync T1, all `serde(default)` and skipped at their default: `newest_first` = serve the newest rows of `[since + 1, until)` first, watermarks and gap ignored; `limit` = rows per newest-first page, clamped 20..=200, ascending pages stay 200; `from_row` = a row the asker holds, nothing below it is served to any sender; `until_mid` = the message id of the row at `until` a newest-first page ended on, so the next page is the rows strictly below (`until`, `until_mid`) in (timestamp, message id) order, a malformed id gets no page; see `rust_sync_handler.md`) (0.14 AR-39: `partial_ok` = the asker honours a page's `held_from`; `until` = nothing at or after this is wanted, the ask for a stretch it still lacks; the batch answer carries `held_from`): `"ch_sync_req"`: request channel messages since timestamp. `sender_timestamps: HashMap<String, i64>` for per-sender sync (empty = legacy fallback). `gap: Option<GapDigest>` (`#[serde(default)]`, #90) = what the requester holds behind its watermarks; the MLS twin `ChannelSyncReq` carries the same field.
- **`ChannelSyncProbe { server_id, channel_id, our_latest, msg_count }`** — `"ch_sync_probe"` — lightweight probe asking "what's your latest timestamp for this channel?" Used to skip channels with no new messages before full sync.
- **`ChannelSyncProbeResponse { server_id, channel_id, their_latest, msg_count }`** — `"ch_sync_probe_resp"` — response to a sync probe with the peer's latest timestamp and count.
- **`DmSyncRequest { since_timestamp, both_directions, gap, changes, changes_after, gap_after, ask }`** — `"dm_sync_req"` — request missed DMs from a peer since timestamp; `gap: Option<GapDigest>` (#90) covers the rows behind it; `changes` (HOL-SEC-247) is the change digest, `changes_after` / `gap_after` continue a cut compare (any cursor = a continuation: `since` = `i64::MAX`, no ask back), `ask` the nonce the pages echo. `DmSiblingSyncRequest` carries `gaps`, `changes`, `changes_after`, `gap_after` as `HashMap<convo, ..>` and one `ask`. Build them ONLY with `dm_sync::{dm_sync_request, dm_next_page_request, dm_sibling_sync_request}` or `sync_handler::sibling_next_page_request`.
- **`GapDigest { from, until, days: Vec<GapDay { d, n, h }> }`** — per UTC day `d`: row count `n` and XOR `h` of the message_id hashes in `[from, until)`; see rust_storage_db "Gap digest".

### Public Channel Messages (Plaintext Transport)

These variants carry channel messages for public channels. They are Ed25519-signed but NOT MLS-encrypted, sent as plaintext `SendToRoom` broadcasts. All room participants receive them. Receive handlers in `swarm.rs` delegate to the same `handle_envelope_*` functions used by the MLS path.

- **`PublicChannelMessage { server_id, channel_id, text, ts, sig, pk, mid, reply_to, file_id, link_preview, order_us, album }`** (`album` boxed like the event's) — `"pub_ch_msg"` — plaintext channel message for public channels.
- **`PublicChannelEdit { server_id, channel_id, mid, text, ts, sig, pk }`** — `"pub_ch_edit"` — plaintext edit for public channels.
- **`PublicChannelDelete { server_id, channel_id, mid, ts, sig, pk }`** — `"pub_ch_del"` — plaintext delete for public channels.
- **`PublicChannelAddReaction { server_id, channel_id, mid, emoji, ts, sig, pk }`** — `"pub_ch_react"` — plaintext reaction add for public channels.
- **`PublicChannelRemoveReaction { server_id, channel_id, mid, emoji, ts, sig, pk }`** — `"pub_ch_unreact"` — plaintext reaction remove for public channels.

### Guest Sync (Public Channels Phase 3)

- **`PublicChannelListRequest { server_id }`** — `"pub_ch_list_req"` — guest asks what public channels a server has.
- **`PublicChannelListResponse { server_id, server_name, channels: Vec<PublicChannelEntry> }`** — `"pub_ch_list_resp"` — member responds with list of public text channels.
- **`PublicChannelSyncRequest { server_id, channel_id, before_timestamp: Option<i64> }`** — `"pub_ch_sync_req"` — guest requests paginated message history.
- **`PublicChannelSyncResponse { server_id, channel_id, messages: Vec<SyncMessageItem>, has_more: bool }`** — `"pub_ch_sync_resp"` — member responds with up to 50 messages.

Helper struct: `PublicChannelEntry { channel_id, name, category }`. FFI structs: `PublicChannelEntryFfi`, `GuestSyncMessageFfi`, `GuestReactionFfi`.

`GuestSyncMessageFfi` carries `link_preview` — guests hold no rows, so the card comes straight off the wire. That is only safe because `message_ops::guest_item_accepted` folds the shipped card into the signature check it already runs (the batch is PLAINTEXT, so without binding the card a relay could paste a phishing one onto the surface strangers see).

### Lifecycle

- **`PeerDisconnecting`** — `"disconnecting"` — broadcast when the app is shutting down. Lets peers immediately mark the user as offline instead of waiting for keepalive timeout.

### MLS Group Messages

- **`MlsChannelMessage { server_id, body }`** — `"mls_msg"` — MLS-encrypted channel message. `body` is base64 MLS ciphertext. Replaces Olm fan-out for server channels.
- **`MlsKeyPackage { server_id, key_package }`** — `"mls_kp"` — peer sends their KeyPackage to be added to the MLS group. `key_package` is base64 serialized.
- **`MlsWelcome { server_id, welcome }`** — `"mls_welcome"` — Welcome message sent to a joiner after `add_members()`. `welcome` is base64 serialized.
- **`MlsCommit { server_id, commit }`** — `"mls_commit"` — Commit message (membership change) from the MLS coordinator. `commit` is base64 serialized.
- **`MlsKeyPackageRequest { server_id }`** — `"mls_kp_req"` — request all peers to send their KeyPackages for MLS group bootstrap.

### Profile

- **`ProfileUpdate { display_name, status, about_me, updated_at, avatar_b64, banner_b64, is_invisible }`** — `"profile_update"` — broadcast profile update (plaintext, not sensitive). `avatar_b64`/`banner_b64` are base64-encoded images. `is_invisible` for invisible mode (Phase 6.75).
- **`ProfileRequest`** — `"profile_request"` — request a peer's profile (they respond with `ProfileUpdate`).
- **`ProfileRequestFor { target_peer_id }`** — `"profile_request_for"` — ask an online peer to relay an offline peer's cached profile.
- **`ProfileRelay { source_peer_id, display_name, status, about_me, updated_at, avatar_b64, twitch_username }`** — `"profile_relay"` — relayed profile for an offline peer (avatar included, no banner). Timestamp-checked before saving.

### Friends

- **`FriendRequest { requested_at }`** — `"friend_request"` — send a friend request with timestamp.
- **`FriendAccept`** — `"friend_accept"` — accept a friend request.
- **`FriendReject`** — `"friend_reject"` — reject a friend request.
- **`FriendRemove`** — `"friend_remove"` — remove a friend.

### Typing & Status

- **`TypingIndicator { server_id, channel_id }`** — `"typing"` — ephemeral typing indicator. Not stored, not signed. Empty strings for DMs.
- **`StatusUpdate { status }`** — `"status_update"` — ephemeral status update ("online" or "invisible"). Fire-and-forget. Phase 6.75.

### File Sharing

- **`FileRequest { file_id, chunks }`** — `"file_req"` — request file chunks from a peer. `chunks` empty = all.
- **`FileProbe { file_id }`** — `"file_probe"` — ask "do you have this file?"
- **`FileProbeResponse { file_id, has_file, available_chunks }`** — `"file_probe_resp"` — response: has file and which chunks.

### WebRTC Signaling

- **`RtcOffer { sdp, conn_id }`** — `"rtc_offer"` — SDP offer for WebRTC data channel connection.
- **`RtcAnswer { sdp, conn_id }`** — `"rtc_answer"` — SDP answer for WebRTC data channel connection.
- **`RtcIceCandidate { candidate, sdp_mid, sdp_mline_index, conn_id }`** — `"rtc_ice"` — ICE candidate for WebRTC connection establishment.
- **`RtcShareOffer { sdp, conn_id }`** — `"rtc_share_offer"` — SDP offer for the DEDICATED Hollow Share data channel.
- **`RtcShareAnswer { sdp, conn_id }`** — `"rtc_share_answer"` — SDP answer for the Share data channel.
- **`RtcShareIceCandidate { candidate, sdp_mid, sdp_mline_index, conn_id }`** — `"rtc_share_ice"` — ICE candidate for the Share data channel.

Share signalling has its OWN variants rather than a flag on the three above, and that is load-bearing: Share needs a second, STUN-only peer connection (HOLLOW_PLAN §7A), and a client that predates it cannot parse these tags so it DROPS them here at the envelope layer. Reusing `rtc_offer` would hand a Share offer to that client's single-connection data-channel layer, where the glare tiebreaker tears down (or flaps) the live `hollow-data` connection its DMs, files and screen audio depend on. `RtcShareOffer` carries the same `MAX_SDP_SIZE` + blocklist guards as `RtcOffer`. See memory `project_share_data_channel_reuse_turn`.

### Voice Call Signaling (1:1 Calls)

- **`CallInvite { call_id, video, sframe_key }`** — `"call_invite"` — invite peer to a voice/video call. `video: bool` indicates video call. `sframe_key` is the SFrame encryption key (AES-128-GCM).
- **`CallAccept { call_id, sframe_key }`** — `"call_accept"` — accept a call invitation.
- **`CallReject { call_id }`** — `"call_reject"` — reject a call.
- **`CallEnd { call_id }`** — `"call_end"` — end an active call.
- **`CallBusy { call_id }`** — `"call_busy"` — signal that we're already in another call.
- **`CallSdpOffer { call_id, sdp }`** — `"call_sdp_offer"` — SDP offer for voice call WebRTC connection.
- **`CallSdpAnswer { call_id, sdp }`** — `"call_sdp_answer"` — SDP answer for voice call.
- **`CallIceCandidate { call_id, candidate, sdp_mid, sdp_mline_index }`** — `"call_ice"` — ICE candidate for voice call.
- **`CallVideoState { call_id, enabled }`** — `"call_video_state"` — camera on/off during a call.
- **`CallScreenState { call_id, enabled, quality }`** — `"call_screen_state"` — screen share on/off during a call. `quality: Option<String>`.
- **`CallScreenOffer { call_id, sdp }`** — `"call_screen_offer"` — SDP offer for screen share (separate PeerConnection).
- **`CallScreenAnswer { call_id, sdp }`** — `"call_screen_answer"` — SDP answer for screen share.
- **`CallScreenIce { call_id, candidate, sdp_mid, sdp_mline_index, role }`** — `"call_screen_ice"` — ICE candidate for screen share. `role` identifies direction.

### Voice Channel State (Plaintext for MLS Epoch Resilience)

These use plaintext HavenMessage instead of MLS MessageEnvelope so they survive epoch staleness after reconnection. Only state broadcasts are plaintext; SDP/ICE (which contain IPs) stay MLS-encrypted with Olm fallback.

- **`VoiceChannelJoin { server_id, channel_id }`** — `"vc_join"` — broadcast: user joined a voice channel.
- **`VoiceChannelLeave { server_id, channel_id }`** — `"vc_leave"` — broadcast: user left a voice channel.
- **`VoiceChannelAudioState { server_id, channel_id, muted, deafened }`** — `"vc_audio_state"` — broadcast: audio mute/deafen state.
- **`VoiceChannelScreenState { server_id, channel_id, enabled, quality }`** — `"vc_screen_state"` — broadcast: screen share on/off.
- **`VoiceChannelCameraState { server_id, channel_id, enabled }`** — `"vc_camera_state"` — broadcast: camera on/off.

### Gossip Relay Tree

- **`PeerExchange { server_id, peers }`** — `"peer_exchange"` — share neighbor list for topology discovery. Capped at `MAX_PEER_EXCHANGE_SIZE` (50).

### Recovery Pool (Plaintext — No MLS Group Exists for Dead Server)

- **`RecoveryHello { server_id, manifest_ids, shard_inventory_json }`** — `"recovery_hello"` — sent when joining a recovery pool room. Lists locally available vault manifests and shard inventory.
- **`RecoveryWelcome { manifest_ids, shard_inventory_json }`** — `"recovery_welcome"` — reply from existing pool members to a new joiner.
- ~~`RecoveryManifestSync`~~ — deleted 2026-09-27 (HOL-SEC-026): it had no sender and let any room peer overwrite the pool's manifest metadata.
- **`RecoveryTransferPlan { plan_json }`** — `"recovery_transfer_plan"` — coordinator assigns shard transfers (who sends which shard to whom).
- **`RecoveryShardReceived { content_id, shard_index }`** — `"recovery_shard_received"` — broadcast when a shard arrives in the pool.
- **`RecoveryStatus { status_json }`** — `"recovery_status"` — coordinator broadcasts pool-wide status for the dashboard.
- **`RecoveryStop`** — `"recovery_stop"` — initiator stops the pool.

### Hollow Share (Phase 7A)

Share control lives in HavenMessage (not MessageEnvelope) because share swarms have no stable MLS group — anyone with the link joins/leaves freely.

- **`ShareManifestRequest { root_hash }`** — `"share_manifest_req"` — peer just joined a share swarm and needs the manifest. Any seeder responds.
- **`ShareManifestResponse { root_hash, manifest_b64 }`** — `"share_manifest_resp"` — manifest payload (base64 JSON of ShareManifest). Receiver verifies SHA-256(manifest_bytes) == root_hash.
- **`ShareHave { root_hash, bitmap_b64, chunk_count }`** — `"share_have"` — periodic broadcast of which chunks sender holds. `bitmap_b64` is base64(little-endian-packed bits, MSB-first within each byte).
- **`ShareChunkRequest { root_hash, indices }`** — `"share_chunk_req"` — request a batch of chunks from a specific peer.
- **`ShareChunkResponse { root_hash, index, data_b64 }`** — `"share_chunk_resp"` — inline chunk delivery for very small chunks. Bulk path uses ws_stream binary frames + WebRtcSendFile pipeline with kind = "share_chunk". Receiver verifies SHA-256(data) == manifest.chunk_hashes[index] then AES-GCM decrypts.

---

## MessageEnvelope (Encrypted Message Formats)

The typed envelope for plaintext body inside Olm `Encrypted` messages and MLS `MlsChannelMessage` payloads. Serialized as JSON with `#[serde(tag = "t")]`. Legacy DMs are raw text (no JSON); new messages use this envelope.

Many variants include a `target: Option<String>` field — when present, only the targeted peer processes the message (others decrypt but discard). The `types.rs:MessageEnvelope::target()` method extracts this field for all applicable variants.

### Chat Messages

- **`DirectMessage` (`"dm"`)** — DM content.
  - `text` — message text
  - `ts` — sender-generated timestamp (millis since epoch)
  - `sig: Option<String>` — Ed25519 signature (base64) over canonical payload
  - `pk: Option<String>` — sender's Ed25519 public key (base64 protobuf)
  - `mid: Option<String>` — unique message ID (UUID, sender-generated)
  - `reply_to: Option<String>` — message ID this is replying to
  - `file_id: Option<String>` — file attachment ID
  - `link_preview: Option<LinkPreviewRef>` — sender-generated URL preview (Phase 6.75)

- **`ChannelMessage` (`"ch"`)** — server channel message.
  - `sid` — server ID
  - `cid` — channel ID
  - `text` — message text
  - `ts` — timestamp (millis since epoch)
  - `sig, pk, mid, reply_to, file_id, link_preview` — same as DirectMessage

### Sync Batches

- **`ChannelSyncBatch` (`"ch_sync"`)** — batch of synced channel messages.
  - `sid` — server ID
  - `cid` — channel ID
  - `messages: Vec<SyncMessageItem>` — the synced messages
  - `total` — total messages available since requested timestamp (for progress indication)
  - `has_more: Option<bool>` — if true, more messages available; receiver should send follow-up request
  - `target: Option<String>` — only the targeted peer processes this batch
  - `held_from: Option<i64>` — the row this holder vouches from (AR-39)
  - `newest_first: bool` — echo of a newest-first ask (0.15, skipped when false): `has_more` = rows below the page's first item, `held_from` only on the page that reached it, neither = the stretch's start; the next cursor is the first item's (`ts`, `mid`)
  - Every channel, DM and guest page is cut to `sync_handler::SYNC_PAGE_WIRE_BYTES` (24 MiB of JSON, half the relay frame after Olm base64) by `fit_page`, reactions counted; a cut sets `has_more` (HOL-SEC-240)

- **`DmSyncBatch` (`"dm_sync"`)** — batch of synced DMs; `gap_seen` / `changes_seen` (`ChangeEcho`: the responder's entries for every differing day, `more` = rows remain past it) and `ask` (the nonce) since 0.15. `DmSiblingSyncBatch` the same per conversation. `DmSyncItem.unreacts` carries removals (per party the 32 newest with no present add).
  - `messages: Vec<DmSyncItem>` — the synced DMs
  - `has_more: Option<bool>` — if true, more DMs available

**Sync items carry link previews.** `SyncMessageItem` and `DmSyncItem` both hold `lp: Option<Box<LinkPreviewRef>>` (the card) alongside `lp_digest` (the hash the v2 signature binds). Boxed for the same reason as `LinkPreviewRef::rich` — these types live in the swarm's async frames. Packed by `sync_handler::channel_sync_items`, `swarm::build_dm_sync_items`, and the guest `PublicChannelSyncResponse` builder; applied via `message_ops::apply_synced_link_preview`.

**Preview budget and the pagination floor.** Cards are up to ~100 KB base64 and a page holds 200 messages, so a packer stops at `sync_handler::SYNC_PREVIEW_BUDGET_BYTES` (2 MB) and returns `SyncPage { items, truncated }`; every responder must fold `truncated` into its `has_more`. Cutting the page (rather than stripping cards) is deliberate — nothing in the protocol re-requests a stripped card. `MIN_ITEMS_BEFORE_TRUNCATION = 50` is a correctness floor, not tuning: the per-sender and DM watermark queries are INCLUSIVE (`timestamp >= …`), so the head of every page after the first is rows the requester already has, and a page short enough to be all-overlap would leave the watermark unmoved and loop forever.

### Edit & Delete

- **`EditMessage` (`"edit"`)** — edit an existing message (channel or DM).
  - `mid` — original message ID
  - `text` — new text content
  - `ts` — edit timestamp
  - `sig, pk` — Ed25519 signature over edit payload
  - `sid, cid` — present for channel edits, absent for DM edits

- **`DeleteMessage` (`"delete"`)** — soft-delete (hide) a message.
  - `mid` — message ID to delete
  - `ts` — deletion timestamp
  - `sig, pk` — Ed25519 signature over deletion payload
  - `sid, cid` — present for channel deletions, absent for DM

### Emoji Reactions

- **`AddReaction` (`"reaction"`)** — add an emoji reaction.
  - `mid` — message ID being reacted to
  - `emoji` — Unicode emoji string
  - `ts` — timestamp
  - `sig, pk` — Ed25519 signature
  - `sid, cid` — present for channel reactions, absent for DM

- **`RemoveReaction` (`"unreaction"`)** — remove an emoji reaction.
  - `mid, emoji, ts, sig, pk, sid, cid` — same fields as AddReaction

### File Transfer

- **`FileHeader` (`"file_hdr"`)** — file metadata header sent before file chunks.
  - `fid` — unique file ID (32-char hex)
  - `name` — original file name
  - `ext` — file extension
  - `mime` — MIME type
  - `size` — total size in bytes
  - `chunks` — number of chunks (0 for streamed transfers)
  - `img` — is this an image
  - `w, h` — image dimensions (if image)
  - `mid` — message ID this file is attached to
  - `sid, cid` — server/channel ID (for channel files)
  - `ts` — timestamp
  - `sig, pk` — Ed25519 signature
  - `aes_key` — AES-256-GCM key (hex); present means file bytes arrive via stream
  - `aes_nonce` — AES-256-GCM nonce (hex); present with aes_key
  - `target` — only targeted peer processes
  - `vthumb: Option<VideoThumbRef>` — video thumbnail back-reference (Phase 6.75); present when this file is a thumbnail for a vault video
  - `share_ref: Option<ShareRef>` — hidden share back-reference; when present, file bytes delivered via Share P2P instead of direct stream

- **`FileChunk` (`"file_chunk"`)** — a single file chunk.
  - `fid` — file ID
  - `idx` — 0-based chunk index
  - `data` — base64-encoded chunk data (up to 256KB decoded)

### Vault Shard Operations

- **`ShardStore` (`"shard_store"`)** — vault shard store request (header + optional inline data).
  - `sid` — server ID
  - `cid` — content ID
  - `si` — shard index (u16)
  - `sk` — shard key
  - `k, m` — Reed-Solomon parameters (u16)
  - `total_size` — total data size
  - `tier` — storage tier ("standard", "low", "permanent")
  - `data` — base64 shard data
  - `chunks` — number of chunks (if shard is chunked)
  - `target` — targeted peer

- **`ShardChunk` (`"shard_chunk"`)** — vault shard chunk (for shards > 256KB).
  - `sid, cid, si` — server/content/shard identity
  - `ci` — chunk index (u32)
  - `data` — base64 chunk data

- **`ShardStoreAck` (`"shard_ack"`)** — shard storage acknowledgment.
  - `sid, cid, si` — server/content/shard identity
  - `ok` — success boolean
  - `err: Option<String>` — error message if failed
  - `target` — targeted peer

- **`ShardDelete` (`"shard_delete"`)** — vault shard deletion request (admin-only, MANAGE_SERVER permission).
  - `sid, cid` — server/content identity

- **`ShardRequest` (`"shard_req"`)** — request a specific shard from a peer.
  - `sid, cid, si, sk` — server/content/shard/key identity
  - `target` — targeted peer

- **`ShardResponse` (`"shard_resp"`)** — response with shard data.
  - `sid, cid, si` — identity
  - `data` — base64 shard data
  - `chunks` — chunk count
  - `found` — whether shard was found
  - `target` — targeted peer

- **`ShardResponseChunk` (`"shard_resp_chunk"`)** — chunked shard response (for shards > 256KB).
  - `sid, cid, si` — identity
  - `ci` — chunk index
  - `data` — base64 chunk data
  - `target` — targeted peer

- **`ShardProbe` (`"shard_probe"`)** — ask peer which shards they have for a content item.
  - `sid, cid` — server/content identity
  - `target` — targeted peer

- **`ShardProbeResponse` (`"shard_probe_resp"`)** — list of locally available shard indices.
  - `sid, cid` — identity
  - `shards: Vec<u16>` — available shard indices
  - `target` — targeted peer

- **`VaultManifestBroadcast` (`"vault_manifest"`)** — carries file manifest (contains AES key) to all server members.
  - `sid` — server ID
  - `cid` — content ID
  - `chid` — channel ID
  - `manifest` — manifest JSON

- **`ShardMigrate` (`"shard_migrate"`)** — proactive shard move during rebalancing.
  - `sid, cid, si, sk` — identity
  - `data` — base64 shard data
  - `target` — targeted peer

### MLS-Path Server Messages (Phase 6)

These replace plaintext HavenMessage variants when MLS is active. They travel inside `MlsChannelMessage` envelopes.

- **`CrdtOp` (`"crdt_op"`)** — CRDT operation broadcast via MLS.
  - `sid` — server ID
  - `op_json` — CRDT operation JSON

- **`ServerDelete` (`"srv_delete"`)** — server deletion via MLS.
  - `sid` — server ID

- **`MemberKick` (`"member_kick"`)** — member kick notification via MLS.
  - `sid` — server ID

- **`Typing` (`"srv_typing"`)** — typing indicator via MLS.
  - `sid` — server ID
  - `cid` — channel ID

- **`ProfileUpdate` (`"srv_profile"`)** — profile update broadcast via MLS.
  - `display_name, status, about_me, updated_at, avatar_b64, banner_b64, is_invisible` — same fields as HavenMessage::ProfileUpdate

- **`SyncReq` (`"sync_req"`)** — CRDT sync request via MLS.
  - `sid` — server ID
  - `state_vector_json` — CRDT state vector
  - `target` — targeted peer

- **`SyncResp` (`"sync_resp"`)** — CRDT sync response via MLS.
  - `sid` — server ID
  - `ops_json` — CRDT operations
  - `target` — targeted peer

- **`ChannelSyncReq` (`"ch_sync_req"`)** — channel message sync request via MLS.
  - `sid, cid` — server/channel identity
  - `since_timestamp` — request messages since this timestamp
  - `sender_timestamps: HashMap<String, i64>` — per-sender latest timestamps for gap-free sync
  - `target` — targeted peer

- **`ChannelProbe` (`"ch_probe"`)** — channel sync probe via MLS.
  - `sid, cid` — server/channel identity
  - `our_latest` — our latest timestamp
  - `msg_count` — our total message count
  - `target` — targeted peer

- **`ChannelProbeResp` (`"ch_probe_resp"`)** — channel sync probe response via MLS.
  - `sid, cid` — server/channel identity
  - `their_latest` — peer's latest timestamp
  - `msg_count` — peer's message count
  - `target` — targeted peer

- **`SessionAck` (`"session_ack"`)** — lightweight encrypted ping sent after creating an inbound Olm session. Causes the remote peer's outbound session to ratchet (upgrade from PreKey type 0 to Normal type 1).

### Voice Channel Signaling (MLS Path)

These are the MLS-encrypted equivalents of the plaintext voice channel HavenMessage variants. SDP/ICE (which contain IPs) use these for privacy; only state broadcasts use plaintext.

- **`VoiceChannelJoin` (`"vc_join"`)** — `sid, cid`
- **`VoiceChannelLeave` (`"vc_leave"`)** — `sid, cid`
- **`VoiceChannelSdpOffer` (`"vc_sdp_offer"`)** — `sid, cid, sdp, target`
- **`VoiceChannelSdpAnswer` (`"vc_sdp_answer"`)** — `sid, cid, sdp, target`
- **`VoiceChannelIce` (`"vc_ice"`)** — `sid, cid, candidate, sdp_mid, sdp_mline_index, target`
- **`VoiceChannelAudioState` (`"vc_audio_state"`)** — `sid, cid, muted, deafened, target`
- **`VoiceChannelScreenOffer` (`"vc_screen_offer"`)** — `sid, cid, sdp, target`
- **`VoiceChannelScreenAnswer` (`"vc_screen_answer"`)** — `sid, cid, sdp, target`
- **`VoiceChannelScreenIce` (`"vc_screen_ice"`)** — `sid, cid, candidate, sdp_mid, sdp_mline_index, role, target`
- **`VoiceChannelScreenState` (`"vc_screen_state"`)** — `sid, cid, enabled, target, quality`
- **`VoiceChannelRenegOffer` (`"vc_reneg_offer"`)** — `sid, cid, sdp, target` — renegotiation SDP offer (adding/removing video track)
- **`VoiceChannelRenegAnswer` (`"vc_reneg_answer"`)** — `sid, cid, sdp, target` — renegotiation SDP answer
- **`VoiceChannelCameraState` (`"vc_camera_state"`)** — `sid, cid, enabled, target`

### Gossip Relay Tree

- **`BroadcastMeta` (`"broadcast_meta"`)** — broadcast metadata notifying server members that a gossip file broadcast is in flight.
  - `broadcast_id` — unique broadcast ID
  - `origin` — originating peer ID
  - `sid` — server ID
  - `cid` — channel ID (context)
  - `file_id` — file being broadcast
  - `ttl` — time-to-live, decremented each hop. Default from `default_broadcast_ttl()`. Capped at `MAX_BROADCAST_TTL` (8).

### `MessageEnvelope::target()` Method

Returns `Option<&str>` with the target peer ID if the variant has a `target` field. Used in swarm.rs dispatch to skip processing messages not meant for the local peer. Covers: `ChannelSyncBatch`, `FileHeader`, all `Shard*` variants, `SyncReq`, `SyncResp`, `ChannelSyncReq`, `ChannelProbe`, `ChannelProbeResp`, all `VoiceChannel*` signaling variants.

---

## Helper Types

### `PendingJoin` (pending joins rung 1, 2026-08-29)
In-flight server-join state, keyed by server_id in `pending_server_joins`. Carries the gate-bypass tokens needed when (re-)sending a `ServerJoinRequest`.
- `twitch_proof_json: Option<String>`: Twitch verification proof, if the server requires it.
- `nsfw_confirmed: bool`: true once the user accepted the NSFW "proceed at your own risk" prompt.
- `requested_at: i64`: Unix MILLISECONDS when the user asked. The request NONCE: every answer names it, so a stale copy replayed out of a three-day ring can never resolve a newer request.
- `parked: bool`: true once the 15s live window elapsed with no answer and we deposited a copy into the server room's `~join` ring. A parked join has no timer and no live expectation: it waits for a member to return.
- `last_deposited_at: i64`: Unix MILLISECONDS of the last ring deposit, so a flapping joiner cannot refill a 200-frame ring on every reconnect (see `REDEPOSIT_INTERVAL_MS`).
- `device_list: Option<SignedDeviceList>`: our OWN master-signed device list, carried on every copy of the request. Built once at request time and cached for re-sends.

Two consts alongside it: `JOIN_TOPIC: &str = "~join"` (the pseudo-channel the server room's join ring is keyed under: never collides with a real channel id, since those are `{server8}-{hex}` or a uuid and `~` is outside that alphabet); `REDEPOSIT_INTERVAL_MS: i64 = 12 * 3600 * 1000` (how often a still-parked join re-deposits into the ring; the ring is 200 frames / 1 MB shared by every joiner of that server).

### `DiscoveredPeer`
```
pub(crate) struct DiscoveredPeer {
    pub peer_id: String,
    pub addresses: Vec<String>,
}
```
A discovered peer on the local network. Used in `NetworkEvent::PeerDiscovered`.

### `ShareEntryRef`
Lightweight share entry for streaming lists to Dart. The persisted row is wider (manifest_json, encryption_key blob, etc.); Dart only needs what it renders.
- `root_hash: String` — share identifier
- `file_name: String` — original file name
- `total_size: u64` — file size in bytes
- `chunks_have: u32` — chunks downloaded so far
- `chunks_total: u32` — total chunk count
- `state: String` — "downloading" | "completed" | "paused" | "failed"
- `seeding: bool` — whether actively seeding
- `disk_path: Option<String>` — path to completed file
- `bytes_uploaded: u64` — total bytes uploaded while seeding
- `share_link: String` — the `hollow://share/` link
- `created_at: i64` — Unix timestamp at creation
- `server_id: Option<String>` — server context (for hidden shares backing channel files)
- `context_type: Option<String>` — context metadata

### `ShareManifest`
Describes a shared file. Transmitted in the clear over the swarm room (the manifest's SHA-256 IS the root_hash from the share link, so encrypting it would prevent discovery). The decryption key is in the link only, never in the manifest.
- `version: u16` — format version (bump if chunk hash domain or nonce derivation changes)
- `file_name: String` — original file name
- `mime: String` — MIME type
- `total_size: u64` — total file size
- `chunk_size: u32` — 262144 (256 KiB) for v1
- `chunk_count: u32` — number of chunks
- `chunk_hashes: Vec<[u8; 32]>` — SHA-256 of each encrypted chunk (ciphertext || GCM tag), in order
- `created_at: u64` — Unix seconds at creation
- `note: Option<String>` — optional creator-supplied note

### `VideoThumbRef`
Back-reference from a thumbnail image (sent via P2P image path) to the underlying video bytes (stored in vault). Carried in `MessageEnvelope::FileHeader` and persisted alongside file metadata. Phase 6.75 video preview.
- `cid: String` — vault content_id (SHA-256 of ciphertext) of the underlying video
- `ext: String` — original video file extension (mp4, webm, mkv, ...)
- `name: String` — original video file name (for Save As dialog)
- `size: u64` — video size in bytes
- `dur_ms: u32` — video duration in milliseconds

### `ShareRef`
Back-reference to a hidden Share for large files (>34 MB) or progressive video streaming. Embedded in `MessageEnvelope::FileHeader` so receiver can join the share swarm.
- `root_hash: String` — root hash of the share manifest (hex, 64 chars)
- `key: String` — AES-256-GCM encryption key for share chunks (hex, 64 chars)

### `LinkPreviewRef`
Sender-generated URL preview embedded in outgoing DMs/channel messages. Receivers render the card from these fields and NEVER make HTTP requests to the previewed URL (privacy requirement).
- `url: String` — the previewed URL
- `title: String` — og:title or <title> fallback (truncated to 200 chars)
- `description: String` — og:description or meta description (truncated to 400 chars)
- `domain: String` — display domain parsed from URL (e.g. "github.com")
- `site_name: String` — og:site_name if present (e.g. "GitHub"); empty = fall back to domain
- `thumb_webp_b64: Option<String>` — base64-encoded lossy WebP thumbnail (Q=50, max dim 400px). None = no og:image found
- `thumb_w: Option<u32>` — thumbnail width after resize
- `thumb_h: Option<u32>` — thumbnail height after resize

### `PendingShardAssembly`
State for reassembling a chunked vault shard from multiple `ShardChunk` messages.
- `server_id, content_id, shard_index, shard_key` — shard identity
- `k, m` — Reed-Solomon parameters
- `total_size` — total data size
- `tier` — storage tier
- `expected_chunks: u32` — how many chunks to expect
- `received: HashSet<u32>` — which chunk indices have arrived
- `chunk_data: Vec<(u32, Vec<u8>)>` — collected chunk data
- `sender_peer: String` — who is sending
- `received_at: Instant` — when assembly started (for timeout)

### `PendingFileStream`
Pending streamed file transfer state. AES key stored here until stream bytes arrive.
- `aes_key, aes_nonce` — AES-256-GCM encryption material
- `file_name, ext` — file identity
- `sender` — sender peer ID
- `server_id, channel_id` — context (empty for DMs)
- `message_id` — associated message
- `is_image` — whether file is an image
- `width, height` — image dimensions (if applicable)

### `PendingShardStream`
Pending streamed shard transfer metadata. Stored until stream bytes arrive.
- `server_id, content_id, shard_index, shard_key` — shard identity
- `k, m` — Reed-Solomon parameters
- `total_size` — total data size
- `tier` — storage tier

### `SyncMessageItem`
A single message in a channel sync batch (`ChannelSyncBatch.messages`).
- `s` — sender peer ID
- `t` — message text
- `ts` — timestamp (millis since epoch)
- `sig, pk` — Ed25519 signature and public key
- `mid` — unique message ID
- `edited_at: Option<i64>` — edit timestamp (if edited)
- `reply_to: Option<String>` — reply threading
- `file_id: Option<String>` — file attachment
- `file_meta: Option<SyncFileMetaItem>` — file metadata for late joiners (so they can create file cards)
- `album: Option<String>`: album grouping id (hyphenated UUID), bound by the v3 signature, so it must survive every carrier
- `hidden_at: Option<i64>` — deletion timestamp (if soft-deleted)
- `hidden_sig, hidden_pk: Option<String>` — author's `"ch-delete"` deletion proof for `hidden_at` (0.8.4; receivers REJECT-ABSENT — no proof, no hide)
- `reactions: Vec<SyncReactionItem>` — reactions on this message

### `SyncReactionItem`
A single reaction in a sync batch.
- `e` — emoji string
- `p` — reactor peer ID
- `ts` — added_at timestamp
- `sig, pk` — Ed25519 verification data

### `SyncFileMetaItem`
File metadata bundled with sync messages so late joiners can create file cards without having the actual file.
- `fid` — file ID
- `name` — file name
- `ext` — extension
- `mime` — MIME type
- `size` — file size
- `img` — is image
- `w, h` — dimensions (if image)
- `mid` — message ID
- `ts` — timestamp
- `sender` — sender peer ID
- `vthumb: Option<VideoThumbRef>` — video thumbnail back-reference (Phase 6.75)

### `DmSyncItem`
A single DM in a DM sync batch (`DmSyncBatch.messages`).
- `t` — message text
- `ts` — timestamp (millis since epoch)
- `mine: bool` — true if the sync-batch sender originally sent this message
- `sig, pk` — Ed25519 verification data
- `mid` — unique message ID
- `edited_at: Option<i64>` — edit timestamp
- `reply_to: Option<String>` — reply threading
- `file_id: Option<String>` — file attachment
- `file_meta: Option<SyncFileMetaItem>` — file metadata for late joiners
- `album: Option<String>`: album grouping id, as on `SyncMessageItem`
- `hidden_at: Option<i64>` — deletion timestamp
- `hidden_sig, hidden_pk: Option<String>` — author's `"dm-delete"` deletion proof (0.8.4; REJECT-ABSENT)
- `reactions: Vec<SyncReactionItem>` — reactions

---

## SyncCoordinator (Multi-Peer Fan-Out Sync)

Coordinates multi-peer fan-out sync across servers and channels. Instead of syncing every channel from one peer, the coordinator spreads channel sync across ALL available peers evenly.

### Flow
1. `SessionEstablished` -> register peer with coordinator via `types.rs:SyncCoordinator::register_peer()`
2. After 500ms collection window -> assign channels to peers round-robin
3. Send lightweight `ChannelSyncProbe` to each assigned peer
4. Probe response: if timestamps differ -> fire full `ChannelSyncRequest`. If timestamps match -> skip
5. Result: parallel sync, spread evenly, zero wasted bandwidth

### `PendingServerSync`
Tracks a server that needs sync after reconnection.
- `available_peers: Vec<String>` — peer IDs available for sync (connected server members)
- `channels: Vec<(String, i64)>` — channels needing sync: (channel_id, our_latest_timestamp)
- `started_at: Instant` — when first peer registered
- `dispatched: bool` — whether probes have been sent

### `SyncCoordinator`
- `pending: HashMap<String, PendingServerSync>` — servers waiting for sync
- `collection_window: Duration` — 500ms default; waits for more peers to connect before dispatching

### Methods
- `types.rs:SyncCoordinator::new()` — creates coordinator with 500ms collection window
- `types.rs:SyncCoordinator::register_peer(server_id, peer_str, channels_with_timestamps)` — register a newly connected peer for a server's sync. Called from PeerJoined. Updates channel list if the new registration provides more channels.
- `types.rs:SyncCoordinator::collect_ready()` — returns servers ready for dispatch (collection window elapsed). Assigns channels to peers via round-robin with optional backup peer (if >= 3 peers available, backup offset = peer_count/2 + 1 for maximum spread). Returns `Vec<(server_id, Vec<(peer_str, Vec<(channel_id, our_latest)>)>)>`.
- `types.rs:SyncCoordinator::remove_server(server_id)` — remove completed server from pending map.
- `types.rs:SyncCoordinator::has_pending()` — check if any servers still need dispatch.
- `types.rs:SyncCoordinator::cleanup_stale()` — clean up dispatched entries older than 30 seconds.
