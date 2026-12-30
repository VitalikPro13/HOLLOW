# Event System, Settings, and Miscellaneous Providers

This document covers the central event routing system (EventStreamNotifier), all settings/preference providers, notification providers, and every miscellaneous provider (archive, updater, news, room budget, license key, vault status, node lifecycle, relay stats, recovery pool).

Source: `lib/src/core/providers/event_provider.dart`, `settings_provider.dart`, `theme_provider.dart`, `layout_provider.dart`, `notification_provider.dart`, `system_notification_provider.dart`, `archive_provider.dart`, `updater_provider.dart`, `news_provider.dart`, `room_budget_provider.dart`, `license_key_provider.dart`, `vault_status_provider.dart`, `node_provider.dart`, `relay_stats_provider.dart`, `recovery_pool_provider.dart`, `background_provider.dart`.

---

## EventStreamNotifier -- The Central Event Router

File: `lib/src/core/providers/event_provider.dart` (~1242 lines)
Provider: `eventStreamProvider` -- `NotifierProvider<EventStreamNotifier, bool>` (state = whether streaming is active)

### Architecture

EventStreamNotifier is the SINGLE funnel through which ALL Rust-to-Dart events flow. Rust emits `NetworkEvent` variants through a `StreamSink` bridge (flutter_rust_bridge). The notifier subscribes to this stream via `networkService.watchNetworkEvents()` and routes each event to the appropriate Dart provider method.

### Lifecycle

- `start()` -- Subscribes to the Rust event stream. Guards against double-subscription (`if (_subscription != null) return`). Sets state to `true`. Error handler prints to debug console. On stream close, sets `_subscription = null` and `state = false`.
- `stop()` -- Cancels subscription, nullifies it, sets state to `false`.
- `build()` -- Returns `false` (not streaming initially). The node provider calls `start()` after the Rust node boots.

### Internal State Maps

- `_syncTimeouts: Map<String, Timer>` -- Per-server 10-second timers that clear stale sync status if no progress/completion arrives.

### The _dispatch() Method -- Complete Event Routing

The entire body is wrapped in `try-catch` to prevent unhandled exceptions from killing the event loop. Events are matched via Dart 3 pattern matching (`switch (event) { case NetworkEvent_Foo(...): ... }`).

#### Peer Discovery and Connection Events

**`NetworkEvent_PeerDiscovered`** (peerId, addresses)
- `peersProvider.notifier.addPeer(peerId, addresses)`
- `connectionStatusProvider.notifier.onPeerConnected(peerId)`

**`NetworkEvent_PeerExpired`** (peerId)
- `peersProvider.notifier.removePeer(peerId)`
- `invisiblePeersProvider.notifier.removePeer(peerId)`
- `webRtcProvider.notifier.disconnectPeer(peerId)`
- Does NOT deselect -- friends remain visible when offline.

**`NetworkEvent_PeerDisconnected`** (peerId)
- `peersProvider.notifier.removePeer(peerId)`
- `invisiblePeersProvider.notifier.removePeer(peerId)`
- `connectionStatusProvider.notifier.onPeerDisconnected(peerId)`
- `webRtcProvider.notifier.disconnectPeer(peerId)`
- `callProvider.notifier.handlePeerDisconnected(peerId)`
- `voiceChannelProvider.notifier.onPeerDisconnected(peerId)`
- Does NOT deselect -- friends remain visible when offline.

**`NetworkEvent_RoomCleared`**
- `peersProvider.notifier.clearAll()`
- Sets `selectedPeerProvider` to null.

**`NetworkEvent_Listening`** (address)
- Debug print only.

**`NetworkEvent_SessionEstablished`** (peerId)
- `peersProvider.notifier.markEncrypted(peerId)`
- `connectionStatusProvider.notifier.onSessionEstablished(peerId)`
- Calls `_clearFailedSyncForPeer(peerId)` -- clears "Sync failed" status for servers where this peer is a member and re-triggers sync for the currently viewed channel.
- `webRtcProvider.notifier.ensureConnection(peerId)` -- proactively establishes WebRTC data channel for P2P file transfers.

**`NetworkEvent_KeyExchangeStarted`** (peerId)
- `connectionStatusProvider.notifier.onKeyExchangeStarted(peerId)`

**`NetworkEvent_KeyExchangeProgress`** (peerId, stage)
- `connectionStatusProvider.notifier.onKeyExchangeProgress(peerId, stage)`

**`NetworkEvent_PeerStatusChanged`** (peerId, status) -- Phase 6.75 presence
- If status is `'invisible'`: `invisiblePeersProvider.notifier.setInvisible(peerId)`
- Otherwise: `invisiblePeersProvider.notifier.setOnline(peerId)`

#### DM Message Events

**`NetworkEvent_MessageReceived`** (fromPeer, text, timestamp, messageId, replyToMid, linkPreview, signature, publicKey, albumId, isOwn, duplicate)
- `chatProvider.notifier.receiveMessage(...)` with all fields including linkPreview, signature, publicKey, albumId.
- `typingProvider.notifier.clearTyping(fromPeer, fromPeer)`
- Unread tracking: Reads `windowVisibleProvider`, `selectedPeerProvider`, `selectedServerProvider`, and `chatAtBottomProvider` to determine if user is currently viewing this DM. Checks `notificationSettingsProvider.notifier.isDmEnabled(fromPeer)`. If not muted, calls `unreadProvider.notifier.onDmMessage(fromPeer, messageId, isViewingDm)`.
- System notification: If not viewing and not muted, calls `systemNotificationProvider.notifier.notifyDm(fromPeerId, text, replyToMid)` through `_albumNotifications` (`AlbumNotificationGate`, `lib/src/core/album_notification_gate.dart`): a lone message fires at once; an album's first item is held 1.5 s so the whole album fires ONE notification (the caption if any item carries one, else `albumPreviewText` once every item's file is known, e.g. "4 photos", else "N files"), and later items of an album that already fired are swallowed. Keyed per conversation + album id.

**`NetworkEvent_MessageSent`** (toPeer, messageId, timestamp, signature, publicKey)
- `chatProvider.notifier.hydrateSignature(toPeer, messageId, timestamp.toInt(), signature, publicKey)` -- Hydrates the optimistic in-memory entry with Rust's signed timestamp and signature/publicKey so Message Proof shows Verified on fresh sends. Critical because Dart's `DateTime.now()` can differ from Rust's `SystemTime::now()` by a few ms.

**`NetworkEvent_MessageSendFailed`** (toPeer, error)
- `chatProvider.notifier.addSendFailure(toPeer, error)`

**`NetworkEvent_DmMessageEdited`** (peerId, messageId, newText, editedAt, signature, publicKey)
- `chatProvider.notifier.applyEdit(peerId, messageId, newText, editedAt, signature: signature, publicKey: publicKey)`

**`NetworkEvent_DmMessageDeleted`** (peerId, messageId, deletedAt)
- `chatProvider.notifier.applyDelete(peerId, messageId, deletedAt)`

**`NetworkEvent_DmReactionAdded`** (peerId, messageId, emoji, reactor)
- `chatProvider.notifier.applyAddReaction(peerId, messageId, emoji, reactor)`

**`NetworkEvent_DmReactionRemoved`** (peerId, messageId, emoji, reactor)
- `chatProvider.notifier.applyRemoveReaction(peerId, messageId, emoji, reactor)`

**`NetworkEvent_DmSyncCompleted`** (peerId, newMessageCount)
- If `newMessageCount > 0`: calls `chatProvider.notifier.loadHistory(peerId)` (atomic state replace, no separate clear step), `unreadProvider.notifier.recomputeDmUnread(peerId)`, and `_requestMissingFilesForDm(peerId)`.
- If `newMessageCount == 0`: does nothing. Live-delivered messages are already in memory via MessageReceived events.

#### Channel Message Events

**`NetworkEvent_ChannelMessageReceived`** (serverId, channelId, fromPeer, text, timestamp, messageId, replyToMid, linkPreview, signature, publicKey, albumId, mentionsMe, duplicate, isOwn)
- `channelChatProvider.notifier.receiveMessage(...)` with all fields.
- `typingProvider.notifier.clearTyping('$serverId:$channelId', fromPeer)`
- Unread tracking: Checks `windowVisibleProvider`, `selectedServerProvider`, `selectedChannelProvider`, and `chatAtBottomProvider`. Gets effective channel notification level. If level is `mentions`, keeps only a post with `mentionsMe`, the verdict Rust reads off the post by the rule push uses (`node/mentions.rs`, wiki `push_notifications`); Dart never re-reads the text. If not muted and not mention-filtered, calls `unreadProvider.notifier.onChannelMessage(serverId, channelId, messageId, isViewingChannel, isMention: mentionsMe)`. Always adds channel to `_recentLiveChannels` dedup set (even if mention-filtered) so notification hints are properly deduped. A post whose hint already counted it (`_processedChannelMessageIds`) never counts again; it still NOTIFIES when it lands within `hintLiveWindow` (15 s) of the hint, because live the hint usually wins the race (it skips the store) and the hint never notifies; a post repaired later stays silent (0.14.1, `test/channel_notify_default_test.dart`). Trade-off, accepted: a mention whose post lands MORE than 15 s after its hint (a slow decrypt, an MLS catch-up, a gap repair) is counted by the hint but never notifies and shows no Home preview, since the hint carries no text; widening the window would let a ring replay or a repair toast old posts. A live post inside the window records its Home mention preview (`mentionPreviewProvider`) even when the hint counted it.
- System notification: If not viewing and not filtered, calls `_notifyChannelWithName(serverId, channelId, fromPeer, text, replyToMid)` through the same `AlbumNotificationGate` (one notification per album).

**`NetworkEvent_ChannelNotificationHint`** (serverId, channelId, fromPeer, messageId, mentionsMe)
- Lightweight hint broadcast by the message sender (MLS to the room, an Olm copy to leafless devices). Since 0.14.1 rooms are never topic-filtered, so both arrive live; the hint often wins (it skips the store), and the two are deduped by message id; the hint still counts unread for a device whose copy of the message has not arrived (no leaf yet, a failed decrypt).
- Skips if: own hint, blocked sender, viewing channel, the message id already counted by `ChannelMessageReceived` (`_processedChannelMessageIds`), or muted.
- For "mentions" mode: skips a hint without `mentionsMe` (Rust judges the sender's list of names in `deliver_channel_hint`).
- Increments unread via `onChannelMessage()` with synthetic message ID (`hint-{timestamp}`).

**`NetworkEvent_ChannelMessageSent`** (serverId, channelId, messageId, timestamp, signature, publicKey)
- `channelChatProvider.notifier.hydrateSignature(serverId, channelId, messageId, timestamp.toInt(), signature, publicKey)`

**`NetworkEvent_ChannelMessageEdited`** (serverId, channelId, messageId, newText, editedAt, signature, publicKey)
- `channelChatProvider.notifier.applyEdit(serverId, channelId, messageId, newText, editedAt, signature: signature, publicKey: publicKey)`

**`NetworkEvent_ChannelMessageDeleted`** (serverId, channelId, messageId, deletedAt)
- `channelChatProvider.notifier.applyDelete(serverId, channelId, messageId, deletedAt)`

**`NetworkEvent_ChannelReactionAdded`** (serverId, channelId, messageId, emoji, reactor)
- `channelChatProvider.notifier.applyAddReaction(serverId, channelId, messageId, emoji, reactor)`

**`NetworkEvent_ChannelReactionRemoved`** (serverId, channelId, messageId, emoji, reactor)
- `channelChatProvider.notifier.applyRemoveReaction(serverId, channelId, messageId, emoji, reactor)`

#### CRDT / Server Events

**`NetworkEvent_ServerCreated`** (serverId, name)
- `serverListProvider.notifier.onServerCreated(serverId, name)`
- `serverStripLayoutProvider.notifier.onServerCreated(serverId)`

**`NetworkEvent_ServerUpdated`** (serverId)
- `serverListProvider.notifier.onServerUpdated(serverId)`
- `serverAvatarProvider.notifier.loadAvatar(serverId)`
- `ref.invalidate(serverMembersProvider(serverId))`
- `ref.invalidate(myPermissionsProvider(serverId))`
- `ref.invalidate(myRoleProvider(serverId))`
- If this is the selected server: reloads `channelListProvider` and `channelLayoutProvider` for the server.

**`NetworkEvent_ServerDeleted`** (serverId)
- `serverListProvider.notifier.onServerDeleted(serverId)`
- `serverStripLayoutProvider.notifier.onServerDeleted(serverId)`
- If this was the active server: nullifies `selectedServerProvider`, `selectedChannelProvider`, and sets `serverSettingsOpenProvider` to false.

**`NetworkEvent_ServerJoined`** (serverId, name)
- Calls `handleTwitchJoinResult(success: true)` (routes to Twitch dialog if open).
- `serverListProvider.notifier.onServerCreated(serverId, name)`
- `serverStripLayoutProvider.notifier.onServerCreated(serverId)`
- Auto-selects the server: sets `selectedServerProvider`, nullifies `selectedPeerProvider`, clears `serverSettingsOpenProvider`.
- Loads channels and layout, then auto-selects the first text channel in layout order.
- Shows a HollowToast success notification.

**`NetworkEvent_ServerJoinFailed`** (serverId, reason)
- Shows HollowToast error with the failure reason. LEGACY handler: no Rust code emits this event any more (pending joins rung 1, 2026-08-29); a join with nobody online PARKS instead, see the two events below.

**`NetworkEvent_ServerJoinParked`** (serverId) (pending joins rung 1, 2026-08-29)
- `pendingJoinsProvider.notifier.park(serverId)`: inserts/updates the pending tile, which pushes into `serverStripLayoutProvider.notifier.setPendingJoins()`.
- Shows an info HollowToast ("Nobody from this server is online. You will be added when a member returns"). NOT a failure toast — this state must never read as one.

**`NetworkEvent_PendingJoinUpdated`** (serverId, state, reason) (pending joins rung 1, 2026-08-29)
- `state` is one of `rejected` / `admitted` / `ready` / `discarded`. Dispatches to `pendingJoinsProvider`/`awaitingSetupProvider`: `rejected` → mark rejected + error toast; `admitted` → remove the pending tile then add to `awaitingSetupProvider` (fires just BEFORE `ServerJoined`); `ready` → remove from `awaitingSetupProvider`; `discarded` → remove the pending tile. Full detail: `providers_server.md` § pendingJoinsProvider.

**`NetworkEvent_ChannelAdded`** (serverId, channelId, name, channelType)
- `channelListProvider.notifier.onChannelAdded(serverId, channelId, name, channelType: channelType)`

**`NetworkEvent_ChannelRemoved`** (serverId, channelId)
- `channelListProvider.notifier.onChannelRemoved(serverId, channelId)`

**`NetworkEvent_ChannelRenamed`** (serverId, channelId, newName)
- `channelListProvider.notifier.onChannelRenamed(serverId, channelId, newName)`

**`NetworkEvent_MemberJoined`** (serverId, peerId)
- `serverListProvider.notifier.onServerUpdated(serverId)`
- `ref.invalidate(serverMembersProvider(serverId))`

**`NetworkEvent_MemberLeft`** (serverId, peerId)
- If peerId equals local user: treats as kick. Removes server from UI via `onServerDeleted`, removes from strip layout, deselects if active.
- If remote peer: `onServerUpdated` and invalidates `serverMembersProvider`.

**`NetworkEvent_RoleChanged`** (serverId, peerId, newRole)
- `serverListProvider.notifier.onServerUpdated(serverId)`
- `ref.invalidate(serverMembersProvider(serverId))`
- `ref.invalidate(myRoleProvider(serverId))`
- `ref.invalidate(myPermissionsProvider(serverId))`

**`NetworkEvent_SyncCompleted`** (serverId, opsApplied)
- `serverListProvider.notifier.onServerUpdated(serverId)`
- `serverAvatarProvider.notifier.loadAvatar(serverId)`
- `ref.invalidate(serverMembersProvider(serverId))`
- `_rereadChannels(serverId)`: refreshes `serverChannelsProvider` for any server. A catch-up can report many a second, so events that land during a read share ONE read after it; never a bare invalidate here. A remote rename over MLS arrives only as this event.
- If selected server: reloads channels and layout.
- If NOT selected server: recomputes unread counts from DB via `crdt_api.getServerChannels()` then `unreadProvider.notifier.recomputeServerUnread()`.

#### Message Sync Events

**`NetworkEvent_MessageSyncStarted`** (serverId, peerId)
- `syncingPeersProvider.notifier.addPeer(serverId, peerId)`
- Sets sync status to `retrying` if currently failed, otherwise `syncing`.
- Starts a 10-second timeout timer. On expiration, clears status to `idle` and clears syncing peers.

**`NetworkEvent_MessageSyncCompleted`** (serverId, newMessageCount)
- Cancels sync timeout timer.
- Clears syncing peers and sync progress for the server.
- Sets sync status to `synced`.
- If `newMessageCount > 0`: clears channel chat cache for the server (unconditional), merges from DB if currently viewing. (Channel file bytes arrive via the viewport sweep `requestVisibleFiles`; the old dead `_requestMissingFiles` helper was DELETED 2026-07-16.)
- If `newMessageCount == 0` but viewing: reloads reactions only.
- Always refreshes pins for the viewed channel.
- Always recomputes unread counts from DB for non-viewed servers.

**`NetworkEvent_MessageSyncFailed`** (serverId, error)
- Cancels sync timeout and clears syncing peers/progress.
- If error contains `'re-keying'` or `'re-key'`: sets status to `retrying` (transient decrypt failure).
- Otherwise: sets status to `failed`.

**`NetworkEvent_MessageSyncProgress`** (serverId, channelId, receivedCount, totalCount)
- Resets the 10-second sync timeout (progress is happening).
- `syncProgressProvider.notifier.updateProgress(serverId, receivedCount, totalCount)`

#### Friend Events

**`NetworkEvent_FriendRequestReceived`**, **`NetworkEvent_FriendRequestAccepted`**, **`NetworkEvent_FriendRequestRejected`**, **`NetworkEvent_FriendRemoved`** (peerId)
- All call `friendsProvider.notifier.loadAll()` to refresh the full friend list.
- `FriendRemoved` additionally: deselects peer if viewing, closes split pane if showing the removed friend.

#### Typing Events

**`NetworkEvent_TypingStarted`** (peerId, serverId, channelId)
- Key is `peerId` for DMs (when serverId is empty), or `'$serverId:$channelId'` for channels.
- `typingProvider.notifier.setTyping(key, peerId)`

#### Pinned Message Events

**`NetworkEvent_MessagePinned`** (serverId, channelId, messageId)
- `pinnedProvider.notifier.applyPin(serverId, channelId, messageId)`

**`NetworkEvent_MessageUnpinned`** (serverId, channelId, messageId)
- `pinnedProvider.notifier.applyUnpin(serverId, channelId, messageId)`

#### Profile Events

**`NetworkEvent_ProfileUpdated`** (peerId)
- `profileProvider.notifier.reloadProfile(peerId)`

#### Error Events

**`NetworkEvent_Error`** (message)
- Debug prints the error.
- Copies message into `nodeProvider` state's error field.

#### File Transfer Events

**`NetworkEvent_FileHeaderReceived`** (fileId, fileName, sizeBytes, isImage, width, height, messageId, senderId, serverId, channelId, videoThumb, thumbB64)
- Determines vault mode: `serverId != null && members >= 6`.
- `fileTransferProvider.notifier.onFileHeaderReceived(...)` with isVaultMode flag.
- Calls `_reloadChatForFile(fileId)` to update message UI.
- `FileFailed` with the sentinel error `"auto_download_off"` routes to `fileTransferProvider.markDeclined()` (pins the bubble on its manual Download button; `onFileProgress` ignores pinned files from ANY source incl. the Dart WebRTC receive) instead of `onFileFailed`.
- Hollow Share is gone (Nov 2026): headers carry no share ref, and Dart starts no download of its own; every pull is a FileRequest (or the vault), gated in Rust.

**`NetworkEvent_FileProgress`** (fileId, chunksReceived, totalChunks)
- `fileTransferProvider.notifier.onFileProgress(fileId, chunksReceived, totalChunks)`

**`NetworkEvent_FileCompleted`** (fileId, diskPath)
- `fileTransferProvider.notifier.onFileCompleted(fileId, diskPath)`
- Calls `_reloadChatForFile(fileId)` to render the image/file preview.

**`NetworkEvent_FileFailed`** (fileId, error)
- `fileTransferProvider.notifier.onFileFailed(fileId, error)`

#### Vault Shard Events (Phase 4)

**`NetworkEvent_ShardStored`** (serverId, contentId, fromPeer)
- `vaultStatusProvider.notifier.onShardStored(serverId, contentId)`

**`NetworkEvent_ShardStoreAckReceived`** (serverId, contentId, shardIndex, success, error)
- `vaultStatusProvider.notifier.onShardAckReceived(serverId, contentId, success)`

**`NetworkEvent_ShardStoreFailed`**, **`NetworkEvent_ShardDeleted`**, **`NetworkEvent_ShardReceived`**, **`NetworkEvent_ShardRequestFailed`**
- All are `break` (no-ops at Dart level).

#### Vault Upload/Download Pipeline Events (Phase 4)

**`NetworkEvent_VaultUploadProgress`** (serverId, contentId, phase, progress)
- `vaultStatusProvider.notifier.onUploadProgress(serverId, contentId, phase, progress)`

**`NetworkEvent_VaultUploadComplete`** (serverId, contentId, channelId)
- `vaultStatusProvider.notifier.onUploadComplete(serverId, contentId)`

**`NetworkEvent_VaultUploadFailed`** (serverId, contentId, error)
- `vaultStatusProvider.notifier.onUploadFailed(serverId, contentId, error)`

**`NetworkEvent_VaultDownloadProgress`** (serverId, contentId, phase, progress)
- `vaultStatusProvider.notifier.onDownloadProgress(serverId, contentId, phase, progress)`
- Also updates file transfer provider: `fileTransferProvider.notifier.onVaultDownloadProgress(contentId, phase, progress)` so file cards show vault phase.

**`NetworkEvent_VaultDownloadComplete`** (serverId, contentId, diskPath)
- `vaultStatusProvider.notifier.onDownloadComplete(serverId, contentId)`
- `fileTransferProvider.notifier.onVaultDownloadComplete(contentId, diskPath)`
- If recovery pool is active for this server: bridges to `recoveryPoolProvider.notifier.onFileRecovered(serverId, contentId, diskPath)`.

**`NetworkEvent_VaultDownloadFailed`** (serverId, contentId, error)
- `vaultStatusProvider.notifier.onDownloadFailed(serverId, contentId, error)`

**`NetworkEvent_VaultUploadReplicationFallback`** (serverId, contentId, online, needed)
- Debug print only (informational: not enough peers for erasure coding, using replication fallback).

#### Vault Rebalancing Events

**`NetworkEvent_RebalanceStarted`** (serverId, shardsToMove)
- `downloadManagerStateProvider.notifier.onRebalanceStarted(serverId, shardsToMove)`

**`NetworkEvent_RebalanceProgress`** (serverId, moved, total)
- `downloadManagerStateProvider.notifier.onRebalanceProgress(serverId, moved, total)`

**`NetworkEvent_RebalanceCompleted`** (serverId)
- `downloadManagerStateProvider.notifier.onRebalanceCompleted(serverId)`

#### WebRTC Events (Phase 5A)

**`NetworkEvent_WebRtcSignal`** (peerId, signalType, payload, connId)
- `webRtcProvider.notifier.handleSignal(peerId, signalType, payload, connId)`

**`NetworkEvent_WebRtcSendFile`** (peerId, transferId, filePath, totalSize, kind, shardIndex, chunkIndex)
- `webRtcProvider.notifier.handleSendFile(peerId, transferId, filePath, totalSize.toInt(), kind, shardIndex, chunkIndex: chunkIndex)`

#### Voice Call Events (Phase 5B)

**`NetworkEvent_CallSignal`** (peerId, signalType, payload)
- `callProvider.notifier.handleCallSignal(peerId, signalType, payload)`

#### Voice Channel Events (Phase 5C)

**`NetworkEvent_VoiceChannelJoined`** (serverId, channelId, peerId)
- `voiceChannelProvider.notifier.onPeerJoined(serverId, channelId, peerId)`
- If local peer: caches current selected channel as `preVcChannelId`, calls `onLocalJoined()`, auto-selects the voice channel.
- If remote peer and local user is in the same channel: calls `onRemotePeerJoined(peerId)` to initiate WebRTC.

**`NetworkEvent_VoiceChannelLeft`** (serverId, channelId, peerId)
- `voiceChannelProvider.notifier.onPeerLeft(serverId, channelId, peerId)`
- If local peer: restores the previously cached channel (or falls back to first text channel), clears `preVcChannelId`, calls `onLocalLeft()`.
- If remote peer: calls `onRemotePeerLeft(peerId, inOurChannel: ...)`. The flag is computed HERE, from `voiceChannelProvider`'s `currentServerId`/`currentChannelId` against the event's server/channel: `VoiceChannelLeft` fires for peers leaving any visible channel, not just ours, and the notifier needs to know which so the leave cue (issue #55) does not play for a room we are not sitting in. The teardown the method also does is a harmless no-op for a peer we were never connected to.

**`NetworkEvent_VoiceChannelSignal`** (serverId, channelId, peerId, signalType, payload)
- `voiceChannelProvider.notifier.handleSignal(peerId, signalType, payload, serverId, channelId)`

**`NetworkEvent_VoiceChannelModeChanged`** (serverId, channelId, mode, gossipNeighbors)
- `voiceChannelProvider.notifier.onModeChanged(serverId, channelId, mode, gossipNeighbors)`

**`NetworkEvent_MlsEpochChanged`** (serverId, epoch, sframeKey)
- `voiceChannelProvider.notifier.onEpochChanged(serverId, epoch.toInt(), Uint8List.fromList(sframeKey))`

#### Gossip Relay Events (Phase 5D)

**`NetworkEvent_GossipConnect`** (peerId)
- `webRtcProvider.notifier.ensureConnection(peerId)`

**`NetworkEvent_GossipDisconnect`** (peerId)
- `webRtcProvider.notifier.disconnectPeer(peerId)`

**`NetworkEvent_GossipRelayFile`** (broadcastId, ttl, originPeerId, filePath, totalSize, kind, shardIndex, excludePeerId, serverId, channelId)
- `webRtcProvider.notifier.relayBroadcast(...)` with all gossip relay parameters.

#### Recovery Pool Events

**`NetworkEvent_RecoveryPoolCreated`** (serverId, inviteLink)
- `recoveryPoolProvider.notifier.onPoolCreated(serverId, inviteLink)`

**`NetworkEvent_RecoveryPoolJoined`** (serverId)
- `recoveryPoolProvider.notifier.onPoolJoinedPending(serverId)` -- pending mode until welcome confirmation.

**`NetworkEvent_RecoveryPoolJoinFailed`** (serverId, reason)
- Debug print only.

**`NetworkEvent_RecoveryPoolMemberJoined`** (serverId, peerId)
- `recoveryPoolProvider.notifier.onMemberJoined(serverId, peerId)`

**`NetworkEvent_RecoveryPoolMemberLeft`** (serverId, peerId)
- `recoveryPoolProvider.notifier.onMemberLeft(serverId, peerId)`

**`NetworkEvent_RecoveryPoolStatus`** (serverId, totalFiles, reconstructable, partial, noShards, progressPct)
- `recoveryPoolProvider.notifier.onStatus(serverId, ...)` with all status fields.

**`NetworkEvent_RecoveryPoolShardTransferred`**
- `break` -- dashboard updates via status events.

**`NetworkEvent_RecoveryPoolFileRecovered`** (serverId, contentId, diskPath)
- `recoveryPoolProvider.notifier.onFileRecovered(serverId, contentId, diskPath)`

**`NetworkEvent_RecoveryPoolStopped`** (serverId)
- `recoveryPoolProvider.notifier.onPoolStopped(serverId)`

#### License and Budget Events

**`NetworkEvent_LicenseError`** (reason)
- Sets `licenseErrorProvider` state to the error reason.

**`NetworkEvent_RoomBudgetUpdate`** (joined, limit)
- Sets `roomBudgetProvider` state to `RoomBudget(joined: joined, limit: limit)`.

**`NetworkEvent_RoomCapHit`** (room)
- Shows a HollowToast error. Determines kind from room prefix: `'inbox:'` -> Inbox, otherwise Connection; the line says "Try leaving unused servers."

#### Twitch Events

**`NetworkEvent_TwitchJoinRejected`** (serverId, reason) — the generic join-rejection channel (name is historical; carries all rejection reasons, not just Twitch).
- Parses the reason string to determine sub-type:
  - `'twitch_required:{channel_id}:{channel_name}:{server_name}:{min_follow_days}:{require_sub}'` -- Opens `showTwitchJoinDialog()` with parsed parameters. If dialog is already open (retry failed), routes via `handleTwitchJoinResult()`.
  - `'twitch_failed:{channel_name}:{server_name}:{human_reason}'` -- Opens dialog with failure reason or toast.
  - `'twitch_owner_offline:{server_name}'` -- Shows toast about owner being offline for verification.
  - In the F-Droid build (`twitchAvailableProvider` false) the first two open `showTwitchElsewhereDialog()` instead (`rules_platforms` "F-Droid build").
  - `'server_private:{server_name}'` -- Opens `showJoinRejectedDialog()` (in `twitch_join_dialog.dart`): title "Server is private", message "{name} is private and doesn't accept new members." (No "invite-only"/"ask an admin to add you" — there's no add-peer feature.)
  - `'server_full:{server_name}:{max}'` -- `showJoinRejectedDialog()`: title "Server is full", message "{name} has reached its member limit (N members)."
  - Default: shows generic toast or routes to existing dialog.
- The Rust dispatch only emits this event for the FIRST rejection of an in-flight join (gated on `pending_server_joins.remove().is_some()`), so the joiner sees one popup even though every online member sends its own rejection. See `rust_swarm_event_loop.md`.

### Helper Methods

**`_requestMissingFiles`** -- DELETED 2026-07-16 (was dead code with no call sites). Channel files are fetched on demand by `channel_chat_provider.requestVisibleFiles` (viewport sweep), whose candidates are now THIS server's online members — sender's master first (collapsed via `identityOf`), then other online members sorted — ONE request only (Rust `handle_request_file` reroutes an offline target to another member); zero online members = skip WITHOUT throttling so a later pass retries. Each file is asked for once a channel visit, albums photo by photo (`rules_files_assets`, "The viewport sweep").

**`_requestMissingFilesForDm(String peerId)`** -- The live missing-file sweep: fires on DM chat open (`requestMissingDmFilesOnOpen` from ChatPane / MobileChatRoute) and on message-bearing `DmSyncCompleted`. Since 2026-07-06 (bandwidth leak fix, see memory `feedback_profile_light_announce_bandwidth_leak`): queries `getMissingFileIdsForDm(peerId)` — THIS conversation only, never account-global (which also leaked unrelated file ids to the friend); requests each id from exactly ONE source (the friend if any of their devices is online, else the first online sibling — parallel sources trigger the AES-key-mismatch decrypt loop documented in `handle_request_file`); and applies `_throttleFileRequest` — per-file 10-min cooldown + 3 attempts per app run (both cleared on `FileCompleted`), so ids nobody holds stop re-firing on every open.

**`_reloadChatForFile(String fileId)`** -- Looks up file metadata to determine context (DM or channel), then reloads the appropriate chat history so image previews render.

**`_notifyChannelWithName(serverId, channelId, fromPeer, text, replyToMid)`** -- Async helper that resolves channel name (from loaded channels or CRDT API fallback), then calls `systemNotificationProvider.notifier.notifyChannel()`.

**`_clearFailedSyncForPeer(String peerId)`** -- On session re-establishment, iterates all servers. For any server with `failed` sync status where this peer is a member, clears the status to `idle` and re-triggers sync for the currently viewed channel.

### Provider Invalidation Chains

The event provider triggers cascading invalidations for several key providers:
- `serverMembersProvider(serverId)` -- Invalidated on: ServerUpdated, MemberJoined, MemberLeft, SyncCompleted, RoleChanged.
- `myPermissionsProvider(serverId)` -- Invalidated on: ServerUpdated, RoleChanged.
- `myRoleProvider(serverId)` -- Invalidated on: ServerUpdated, RoleChanged.
- `channelListProvider` / `channelLayoutProvider` -- Reloaded on: ServerUpdated (if selected), SyncCompleted (if selected), ServerJoined (auto-load).
- `unreadProvider` -- Updated on: MessageReceived, ChannelMessageReceived, MessageSyncCompleted, DmSyncCompleted, SyncCompleted.

---

## Themes: the one in use, Dark and Light, custom ones (#156)

- `themeInUseProvider` (`custom_themes_provider.dart`) -> `ThemeInUse` (key, `dark`, `data`, `hollow`,
  `isFixed`) is THE theme on screen; `app.dart` draws `data`. Anything outside a widget that wants the
  app's accent or brightness reads it, `accentHueInUseProvider` (null for a grey accent) or
  `mediaThemeProvider` (Dark's surfaces with the accent in use, a custom theme's lifted to 3:1 on them:
  the crop screen, the stream overlay).
  Never `themeModeProvider` or `accentHueProvider`: those two describe Dark and Light only.
- `themeModeProvider` (`theme_provider.dart`, setting `theme_mode`) is Dark or Light. Under a custom
  theme it holds the side that theme is on, saved with it, so an older build opening the same data and
  this one once the theme is gone both land on a sane theme.
- `customThemesProvider` holds the person's own themes (`custom_themes`, a JSON list of
  `{id, name, c: RRGGBB-RRGGBB-RRGGBB-RRGGBB}`) and the key in use (`active_theme`: '' = Dark or Light,
  `b:<key>` a built-in, `u:<id>` their own). Local to the device, at most `kMaxSavedThemes` (24). A
  damaged entry is skipped alone, and one this build cannot read (a newer Hollow's) is written back
  untouched; a list that could not be read is never written over; a failed save puts the old theme back
  on screen and in the store and throws (the tiles toast it). Writes go list, key, mode: a save cut
  short by a crash then never opens on the other of Dark and Light. All three load in `HollowShell._bootstrap`.
- `AccentHueNotifier.show` moves the hue on screen while the bar is dragged; only `setHue` (the drag's
  end) writes.

### From four picks to a theme (`lib/src/theme/custom_theme.dart`)

`deriveTheme(ThemePicks)` is the ONLY way colours become a custom theme: background, panels, text,
accent in; a full `HollowTheme` plus notes ("Darkened so text stays readable") out. It moves lightness
in OKLab (`oklab.dart`) and keeps hue. A background under luminance 0.22 makes a dark theme; all five
surfaces then sit on one side of mid grey, body text clears 7:1, the other text tiers, `accentText`
(on accent-muted fills too), error, success and warning 4.5:1, ink on the accent and its hover 4.5:1,
the focus ring and series colours 3:1. `test/custom_theme_test.dart` holds this over thousands of
seeded picks and pins the eight built-ins to the approved mock-up; `test/theme_pin_test.dart` pins
every colour of Dark and Light to the bit (`HOLLOW_THEME_PIN=write` rewrites it on purpose). Traps the
tests found: stepping an already rounded colour by 0.01 never leaves black, and
`Contrast.ensureContrast` picked white for a grey between 0.18 and 0.5, where only black reads.

A theme shared as text (`lib/src/core/theme_code.dart`) is one line, `Name HT1-RRGGBB-RRGGBB-RRGGBB-RRGGBB`.
It comes from another person: wiki `security_write_gates` "Text a person pastes".

---

## Background Provider

File: `lib/src/core/providers/background_provider.dart`
Provider: `backgroundProvider` -- `NotifierProvider<BackgroundNotifier, BackgroundState>`

### BackgroundState
- `imageBytes: Uint8List?` -- Raw bytes of the custom background image.
- `imageName: String?` -- The picked file's display name, persisted in the `bg_image_name` setting so Appearance names it after a restart (null for an image saved before 2026-09-24: it reads "Custom image").
- `panelOpacity: double` -- Appearance > Darken, 0.4 to 1.0 (default 1.0). `WallpaperBackdrop` turns it into the ONE dim over the picture (`HollowTheme.wallpaperDim`) and the see-through theme of the pages it sits behind (`overWallpaper`); wiki `ui_shell_layout` "Theme over a wallpaper".
- `hasBackground` -- Convenience getter, true when `imageBytes` is non-null and non-empty.

### BackgroundNotifier Methods
- `load()` -- Reads panel opacity from `storage_api.loadSetting(key: 'bg_panel_opacity')` and image bytes from `~/.hollow/custom_background.img` (or `HOLLOW_DATA_DIR` override). Called during bootstrap.
- `setImage(Uint8List bytes, {String? name})` -- Writes bytes to `custom_background.img` in the hollow data directory and persists `name` as `bg_image_name`.
- `clearImage()` -- Deletes the background image file and forgets the name, sets state with `clearImage: true`.
- `setOpacity(double opacity)` -- Clamps to [0.0, 1.0], persists to `'bg_panel_opacity'` setting.

---

## Layout Mode Provider

File: `lib/src/core/providers/layout_provider.dart`
Provider: `layoutModeProvider` -- `NotifierProvider<LayoutModeNotifier, LayoutMode>` (synchronous, NOT async)

### LayoutMode Enum
- `classic` -- Discord-like 4-panel: ServerStrip (72px) | ChannelSidebar (240px) | ChatPane | MemberPanel (240px).
- `dock` -- Default. FriendsBar (top) | ChannelSidebar + ChatPane + MemberPanel | BottomBar (bottom).

### LayoutModeNotifier Methods
- `build()` -- Returns `LayoutMode.dock`. It reads NOTHING: the shell watches this provider during the local-first render, and Rust `load_setting` throws until the SQLCipher store opens, so an eager read in `build()` always lost the race and left the provider in `AsyncError` (issue #58: Classic silently reverted to Dock on every launch, because every call site swallowed it with `.valueOrNull ?? LayoutMode.dock`).
- `load()` -- Reads `storage_api.loadSetting(key: 'layout_mode')` and sets state (`'classic'` → classic, anything else → dock). Called from `HollowShell._bootstrap()` right after `themeModeProvider.load()`, and it is the ONLY read path. Failures are logged and leave the default in place.
- `setMode(LayoutMode mode)` -- Persists as `'classic'` or `'dock'` string to settings, updates state.

All six value call sites read it directly (`ref.watch(layoutModeProvider)` / `ref.read(...)`) with no `.valueOrNull` fallback: `hollow_shell.dart` x3 (layout dispatch, `_buildChatOrEmpty`, the split-view shortcut), `chat_pane.dart` + `channel_chat_pane.dart` (split-view button visibility), and `appearance_section.dart` (the Window layout picker). Desktop-only by nature: mobile runs `MobileShell` and never reads it.

---

## Settings Provider

File: `lib/src/core/providers/settings_provider.dart`

All settings providers follow the same pattern: `AsyncNotifierProvider` that loads from `storage_api.loadSetting(key: ...)` in `build()` and persists via `storage_api.saveSetting(key: ..., value: ...)` on change. All use the `app_settings` table in SQLCipher.

**The exception, and when you must take it:** a setting read by the FIRST frame cannot use this pattern. Rust `load_setting` returns `Err("Message store is not open")` until the SQLCipher store opens, so an eager `build()` read parks the provider in `AsyncError` and the saved value is silently lost on every launch (feedback_load_persisted_setting_from_bootstrap_not_build). Those settings are synchronous `Notifier`s with an explicit `load()` called from `HollowShell._bootstrap`: `themeModeProvider`, `accentHueProvider`, `backgroundProvider`, `invisibleModeProvider`, `layoutModeProvider` (issue #58, in `layout_provider.dart`), `alwaysRelayCallsProvider`, `peerForwardingProvider`, the sound-effects pair below, and the display-scale pair below. The list is long enough now that the async-in-`build()` form is the exception for anything the shell itself watches; ask "does the first frame need this?" before reaching for `AsyncNotifier`.

### Minimize to Tray
Provider: `minimizeToTrayProvider` -- `AsyncNotifierProvider<MinimizeToTrayNotifier, bool>`
- Key: `'minimize_to_tray'`
- Default: `true` (minimize to tray on close).
- `setEnabled(bool value)` -- Persists and updates state.

### Display Scale — interface zoom + chat text size (issue #20, 2026-07-26)
File: `lib/src/core/providers/display_scale_provider.dart`. Both are synchronous `NotifierProvider<_, double>` loaded from `_bootstrap` (see the exception above), not `AsyncNotifier`s.

- `uiScaleProvider` — key `'ui_scale'`, default 1.0. Range is form-factor dependent: `uiScaleMin`/`uiScaleMax` = 0.75–2.0 desktop, 0.9–1.5 mobile (a 360dp phone at 2.0x would lay out at 180dp — narrower than the Settings list needed to undo it). **Tablet auto-scale (0.14.1):** while the user never chose a scale (no or empty `ui_scale`), the default comes from the SCREEN on phones/tablets, computed ONCE when the provider builds from the first `PlatformDispatcher` display (it does not follow an external display, a fold or a display change later): `autoUiScaleFor(shortestSide)` = shortestSide / 690 (`kTabletScaleReference`) clamped 1.0..1.5 (13" iPad 1.48, 11" 1.21, iPad mini 1.08, phones 1.0; desktop never); the display's size, not the window's, so a split view keeps it. `build()` already returns it, so Welcome fits the tablet before `load()`. `isChosen`/`defaultScale` on the notifier; Settings' reset shows when the value differs from `defaultScale`. `setScale` moves state FIRST then persists (so Ctrl +/- lands next frame), marks the scale chosen even when it equals the default, and swallows write failures with a log; `nudge(steps)` walks the 5% grid; `reset()` returns to the screen default and saves an EMPTY `ui_scale` (read as never chosen). Test `test/display_scale_auto_test.dart`. Consumed by `UiScale` in `app.dart`'s builder, the title-bar `ZoomIndicator`, and `_handleGlobalKey`.
- `chatTextScaleProvider` — key `'chat_text_scale'`, default 1.0, range 0.8–2.0. Consumed by `ChatTextScale` (message lists, both composers, archive viewer).

Helpers exported alongside: `snapScale`, `scaleDivisions`, `scalePercentLabel`. The APPLIED interface scale is not necessarily the stored one — `effectiveUiScale()` (`ui_scale.dart`) reduces it when the window is too small to show the app at it.

### Reduce Motion (replaced Disable Animations, 2026-06-24)
Provider: `reduceMotionProvider` -- `AsyncNotifierProvider<ReduceMotionNotifier, ReduceMotionMode>`
- Key: `'reduce_motion_mode'` (values `auto`/`on`/`off`). Migrates the legacy `'disable_animations'` bool on first read (true→`on`, else→`auto`).
- Default: `ReduceMotionMode.auto` (follow OS Reduce-Motion flag).
- `setMode(ReduceMotionMode)` -- Persists, then calls `ReduceMotionController.instance.setMode()` which recomputes effective reduce-motion and writes both motion statics + pauses/resumes the ticker. See `lib/src/core/reduce_motion.dart`.

### Reduce Transparency
Provider: `reduceTransparencyProvider` -- `AsyncNotifierProvider<ReduceTransparencyNotifier, bool>`
- Key: `'reduce_transparency'`. Default `false`. Governs the wallpaper only (`WallpaperBackdrop` paints the opaque canvas instead of the picture): dialogs lost their backdrop blur in design sweep 8, and the `reduceTransparencyFlag` mirror that fed them is gone.

### Audio Input Device
Provider: `audioInputDeviceProvider` -- `AsyncNotifierProvider<AudioInputDeviceNotifier, String?>`
- Key: `'audio_input_device'`
- Default: `null` (system default).
- `setDevice(String? deviceId)` -- Persists empty string for null. CRITICAL: uses `sourceId` constraint pattern per project conventions.

### Audio Output Device
Provider: `audioOutputDeviceProvider` -- `AsyncNotifierProvider<AudioOutputDeviceNotifier, String?>`
- Key: `'audio_output_device'`
- Default: `null` (system default).
- `setDevice(String? deviceId)` -- Persists empty string for null. Uses `win32audio` for output device selection per project conventions.

### Camera Device
Provider: `cameraDeviceProvider` -- `AsyncNotifierProvider<CameraDeviceNotifier, String?>`
- Key: `'camera_device'`
- Default: `null` (system default).
- `setDevice(String? deviceId)` -- Persists empty string for null. Uses `sourceId` constraint.

### Background blur (#31)
File: `lib/src/core/providers/camera_blur_provider.dart`. Local to this device (`camera_blur`, off until chosen;
unreadable = ERROR state = counts as on). `choose` is in force before it saves. `cameraBlurLiveProvider` = what
the running camera does, `cameraBlurViewProvider` = what a switch shows, `cameraBlurNewsProvider` = one-off
problems (`hollow_shell` toasts them; not "too slow" or "can't find you" while the setting itself is on screen,
`cameraBlurRowShownProvider`), `cameraBlurLines(ref)` wires an owner. `cameraBlurPressProvider` = every press as an
event of its own (a press for what is already saved counts too), `cameraBlurWaivedProvider` = this call or room goes
without blur while the saved choice stays on.

### Camera Resolution and Frame Rate
File: `lib/src/core/providers/camera_quality_provider.dart`. Both local to this device.
- `cameraResolutionProvider` (`AsyncNotifier<CameraResolution>`), key `'camera_resolution'`, stored `480` / `720` / `1080`. Default `cameraResolutionDefault`: 1080p on a computer, 720p on a phone or tablet (Vitalik, Dec 24).
- `cameraFrameRateProvider` (`AsyncNotifier<CameraFrameRate>`), key `'camera_frame_rate'`, stored `30` / `60`. Default 30 everywhere.
- An unknown stored value reads as the default. `choose(value)` saves first, then shows it, and rethrows a failed save.
- `cameraModeProvider` (`Provider<CameraMode>`) joins them. It holds the DEFAULT while a stored value is still loading, so a capture asks `loadCameraMode(ref)`, which awaits both and reads again after a failure.
- `CallNotifier` and `VoiceChannelNotifier` listen to it for a change during a call (`setCameraMode`). Ladders and the live change: `services_voice_webrtc` "Camera modes and their ladders".

### Image Quality
Provider: `imageQualityProvider` -- `AsyncNotifierProvider<ImageQualityNotifier, ImageQuality>`
- Key: `'image_quality'`
- Default: `ImageQuality.balanced`

**ImageQuality enum:**
- `lossless` -- "Lossless (100%)" -- Pixel-perfect for art, diagrams, screenshots.
- `balanced` -- "Balanced (50%)" -- Indistinguishable, ~95% smaller. Default.
- `small` -- "Small (30%)" -- Aggressive compression for slow connections.

Controls the Rust-side WebP encoder in `image_convert::convert_to_webp_with_quality`.

### Audio Quality
Provider: `audioQualityProvider` -- `AsyncNotifierProvider<AudioQualityNotifier, AudioQualityPreset>`
- Key: `'audio_quality'`
- Default: `AudioQualityPreset.voice`

**AudioQualityPreset enum:**
- `voice` -- 32 kbps mono, speech-optimized.
- `music` -- 128 kbps stereo, CD-like quality.
- `hifi` -- 256 kbps stereo, perceptually lossless.

Controls Opus bitrate and stereo settings via SDP munging in voice calls.

### Voice chain settings (chain v2, Dec 2026)
Provider: `voiceChainSettingsProvider` -- `AsyncNotifier<VoiceChainSettings>` (model `lib/src/core/voice/voice_chain_settings.dart`), stored as ONE versioned JSON under `app_settings` key `voice_chain`, per device. It replaced `micGainProvider` and the three voice enhancement providers (and `setCaptureGain` / `setVoiceEnhance`); the old keys are migrated once and never written again. Manual gain is `gain_db` (sent as 0 while the automatic leveler is on). Both call services are seeded from it at creation and `ref.listen` it: every change goes to the native chain live as `setVoiceChain {json}`, and only a noise suppression flip re-captures the mic. Details and presets: `providers_voice_files.md` "Voice chain settings"; the native side: "Voice chain glue" there.

### Ringtone Settings (5 providers)

**ringtonePathProvider** -- `AsyncNotifierProvider<RingtonePathNotifier, String?>`
- Key: `'ringtone_path'`
- Default: `null` (system default sound).

**ringtoneDurationProvider** -- `AsyncNotifierProvider<RingtoneDurationNotifier, double>`
- Key: `'ringtone_duration'`
- Default: `0`. Cached duration in seconds. Updated when a new file is selected, avoids re-probing.

**ringtoneVolumeProvider** -- `AsyncNotifierProvider<RingtoneVolumeNotifier, double>`
- Key: `'ringtone_volume'`
- Default: `0.5`. Range: 0.0 to 1.0.
- Both `build()` and `setVolume()` publish the value to `SoundService.ringtoneVolume`, because the OUTGOING-call ringback plays from `SoundService` (a ref-less singleton) and rides this same slider. `_bootstrap()` awaits `ringtoneVolumeProvider.future` for exactly that reason: building the provider is what publishes it, and without the preload the first outgoing call of a session rings at the default instead of the user's setting.

**ringtoneStartProvider** -- `AsyncNotifierProvider<RingtoneStartNotifier, double>`
- Key: `'ringtone_start'`
- Default: `0.0`. Clip start offset in seconds.

**ringtoneEndProvider** -- `AsyncNotifierProvider<RingtoneEndNotifier, double>`
- Key: `'ringtone_end'`
- Default: `30.0`. Clip end offset in seconds (or song duration if shorter).

The trim dialog (`dialogs/ringtone_clip_editor_dialog.dart`, `showRingtoneClipEditor`, "Trim ringtone") draws the file's REAL waveform since 2026-09-25: `loadRingtoneWaveform` calls Rust `audio_waveform(path, buckets)` (`api/waveform.rs` → `audio_peaks.rs::decode_peaks`, symphonia with mp3/aac/isomp4/ogg/vorbis/wav/pcm/adpcm/flac, no native lib, decode capped at an hour, at most 8192 buckets) for the decoded duration and per-bucket min/max + RMS normalised to the loudest sample; `RingtoneWaveformPainter` draws them. A format symphonia lacks (Opus in Ogg) falls back to the player's duration with no waveform. The symphonia crates get `opt-level = 3` in the dev profile (the dialog waits on the decode).

### UI Sound Effects (issue #55)
Two synchronous `Notifier`s (the bootstrap-`load()` exception above), both mirrored into `SoundService`'s statics.

**soundEffectsEnabledProvider** -- `NotifierProvider<SoundEffectsEnabledNotifier, bool>`
- Key: `'sound_effects_enabled'`, `build()` returns `true`.
- `load()` treats an ABSENT key as enabled (`state = val != 'false'`), so first run has sound; only an explicit `'false'` turns it off. Writes `SoundService.enabled` afterwards, whether or not the read threw.
- `setEnabled(bool)` -- state, then `SoundService.enabled`, then persist.

**soundEffectsVolumeProvider** -- `NotifierProvider<SoundEffectsVolumeNotifier, double>`
- Key: `'sound_effects_volume'`, `build()` returns `0.5`. Clamped to [0.0, 1.0] on both read and write, persisted with 2 decimals.
- `load()`/`setVolume(double)` mirror into `SoundService.volume`. Independent of the ringtone volume above.

**Why statics instead of a `ref` read:** the sounds fire from inside `VoiceChannelNotifier` / `CallNotifier` / `SystemNotificationNotifier`, including teardown paths where re-entering the provider container is unsafe. The notifiers push their value out; `SoundService` never reads back. That also means the `load()` calls in `_bootstrap()` are load-bearing: skip them and the service keeps the compiled-in defaults for the whole session.

### Auto-Download On/Off (issue #41)
Provider: `autoDownloadOnProvider` -- `AsyncNotifierProvider<AutoDownloadOnNotifier, bool>`. A plain switch since Nov 2026: Hollow Share is gone and nothing over `kMaxFileSendBytes` (34 MiB) can be sent, so a size to pick meant nothing.
- Key: `'auto_download_threshold_mb'` (the old slider's key, kept). Reads: `'0'` = OFF, anything else or nothing stored = ON (the old default, 169, was on). An old slider value other than 34 (169, 2048) is rewritten to `'34'` on read, because the push fetch node reads this row itself.
- Rust only ever gets `kAutoDownloadOnMb` (= `kMaxFileSendBytes ~/ 1 MiB`, never a literal) or `0`: `pushAutoDownloadConfig(on:, overrides:)` is the one place that turns the bool into MB, so an old 169 never reaches the node.
- Gates ALL automatic file delivery: pushed streams (Rust receive gate), and the missing-file sweeps (DM/channel — the sweeps ARE the auto-download for offline-sent files). ON = everything sendable, OFF = nothing; voice notes exempt either way.
- `setOn(bool)` saves `'34'`/`'0'` and re-pushes the combined config. `pushToNode()` pushes the saved config from `_bootstrap` (an unreadable setting pushes ON, Rust's own default).
- UI: one `SettingsSwitchRow` "Download automatically" in Settings > Files & storage > Downloads, desktop and phone (`storage_settings_cards.dart`). Tests `test/auto_download_setting_test.dart` (migration), `test/widget/auto_download_switch_test.dart`.

### Auto-Download Overrides (issue #41)
Provider: `autoDownloadOverridesProvider` -- `AsyncNotifierProvider<AutoDownloadOverridesNotifier, Map<String, bool>>`
- Key: `'auto_download_overrides'` (one JSON object). Keys `dm:{master}` / `server:{server_id}`; `false` = never auto there, `true` = auto even when the switch is off (pulls up to the send limit), absent = follow global.
- `setOverride(contextKey, bool?)` -- null removes; re-pushes config to Rust. UI: per-conversation menu on Files & storage rows (`_AutoDownloadOverrideButton`, server-level for channel rows).
- Helpers `effectiveAutoDownloadMb(WidgetRef, key)` / `effectiveAutoDownloadMbRead(Ref, key)` return `kAutoDownloadOnMb` or 0 (a not-yet-loaded setting counts as ON) and mirror Rust's `effective_auto_download_mb` — keep in sync.
- `pushAutoDownloadConfig(on:, overrides:)` → `set_auto_download_config` FFI (threshold 34 or 0); pushed explicitly in `_bootstrap` next to `setRelayUrl` (never rely on lazy provider builds reaching Rust) and on every change.

### Vault Cache Capacity
Provider: `vaultCacheCapProvider` -- `AsyncNotifierProvider<VaultCacheCapNotifier, int>`
- Key: `'vault_cache_cap_mb'`
- Default: `1024` MB (1 GB). Minimum: `256` MB. Maximum: `10240` MB (10 GB).
- Controls LRU eviction limit for `~/.hollow/vault_cache/`. Eviction runs every 30 minutes.
- `setCap(int mb)` -- Clamps to [256, 10240] before persisting.

### Anti-Censorship Proxy (REMOVED 2026-09-30)
The REALITY tunnel (`proxyConfigProvider`, `ProxyConfig`, `kDefaultProxy*`, `setProxyConfig`, the bundled `shoes` client) is gone from the app and Xray from the relay VPS: it never worked for the Russian tester, whose network passed the plain relay connection. Old installs keep six orphaned `proxy_*` keys in `app_settings`; nothing reads them. See `project_anti_censorship_transport`.

### Invisible Mode
Provider: `invisibleModeProvider` -- `NotifierProvider<InvisibleModeNotifier, bool>` (synchronous, NOT async)
- Key: `'invisible_mode'`
- Default: `false`.
- `load()` -- Called during bootstrap (fire-and-forget). Reads from DB and sets synchronous state.
- `setInvisible(bool value)` -- Updates synchronous state immediately, persists to DB, then calls `network_api.setInvisible(invisible: value)` to notify the Rust node. The Rust node broadcasts status changes to peers.

---

## Notification Settings Provider

File: `lib/src/core/providers/notification_provider.dart`
Provider: `notificationSettingsProvider` -- `NotifierProvider<NotificationSettingsNotifier, NotificationSettingsState>`

### NotificationLevel Enum
- `all` -- Notify on all messages.
- `mentions` -- Only notify on @you/@everyone mentions and replies to YOUR OWN messages (`mentionsMe`, Rust-computed at ingest; never gate on `replyToMid`, a non-nullable `''`-when-absent String whose `!= null` check was the #42 tautology; see `feedback_mentions_only_reply_to_own`).
- `nothing` -- Muted.

### ChannelNotificationLevel Enum
- `inherit` -- Use server-level setting (default).
- `all`, `mentions`, `nothing` -- Override server setting.

### NotificationSettingsState
Immutable state holding three maps:
- `serverLevels: Map<String, NotificationLevel>` -- Per-server notification level.
- `channelOverrides: Map<String, ChannelNotificationLevel>` -- Per-channel overrides, keyed as `'serverId:channelId'`.
- `dmEnabled: Map<String, bool>` -- Per-DM-peer toggle.

**Instance convenience methods** (for use with `ref.watch(notificationSettingsProvider.select(...))`):
- `isDmEnabled(peerId)` -- Returns `dmEnabled[peerId] ?? true`.
- `isServerMuted(serverId)` -- Returns `true` if server level is `nothing`.
- `isChannelMuted(serverId, channelId)` -- Checks channel override first, falls back to server mute.

### Storage Keys
- `notif:{serverId}` -- `"all"` / `"mentions"` / `"nothing"`
- `notif:{serverId}:{channelId}` -- `"inherit"` / `"all"` / `"mentions"` / `"nothing"`
- `notif:dm:{peerId}` -- `"true"` / `"false"`

### NotificationSettingsNotifier Methods
- `loadAll(serverIds, channelIds, dmPeerIds)` -- Bulk loads all notification settings from DB. Called during bootstrap.
- `serverLevel(serverId)` -- Returns the server-level notification setting; a server never set follows `defaultServerLevel` (`mentions`, 0.14.1). `serverLevels` holds ONLY explicit levels: a stored `"all"` stays explicit All (upgrade-safe), absent or `"default"` = never set. State helpers: `serverLevelOf` (what settings show), `notifyLevel` (toast, sound, banner, push), `unreadLevel` (a never-set server still COUNTS every post as unread; only notifying is mentions-only).
- `resetServerLevel(serverId)` -- Stores `"default"`; both Unmute actions use it, so unmuting returns to the default, never explicit All.
- Push prefs: `pushPrefsForRelay` always sends the reserved `~default` entry (`{level: mentions}`), explicit-All servers (they differ from it) and channel overrides; the fetch node's `channel_notification_level` treats never-set as `mentions` too (iOS NSE via `get_push_channel_meta`). Tests `test/channel_notify_default_test.dart`, `test/push_prefs_relay_test.dart`, harness `t18_a_server_never_set_banners_mentions_only`.
- `effectiveChannelLevel(serverId, channelId)` -- Returns the effective level for a channel. Falls back to server level if channel is set to `inherit`.
- `channelOverride(serverId, channelId)` -- Returns the raw channel override (may be `inherit`).
- `setServerLevel(serverId, level)` -- Persists and updates map.
- `setChannelOverride(serverId, channelId, level)` -- Persists. Removes key from map when set to `inherit`.
- `isDmEnabled(peerId)` -- Returns whether DM notifications are enabled, defaults to `true`.
- `setDmEnabled(peerId, enabled)` -- Persists and updates map.
- `isChannelMuted(serverId, channelId)` -- Convenience: effective level == nothing.
- `isServerMuted(serverId)` -- Convenience: server level == nothing.

### Cross-References from EventStreamNotifier
- `isDmEnabled()` is checked in `NetworkEvent_MessageReceived` to gate DM unread tracking and notifications.
- `effectiveChannelLevel()` is checked in `NetworkEvent_ChannelMessageReceived` to gate channel unread tracking and notifications, with special `mentions` logic that checks for `@everyone`, `@displayName`, `@nickname`, and reply-to.

---

## System Notification Provider

File: `lib/src/core/providers/system_notification_provider.dart`
Provider: `systemNotificationProvider` -- `NotifierProvider<SystemNotificationNotifier, List<NotificationCard>>`

State is a list of up to 3 `NotificationCard` objects (in-app overlay cards).

### NotificationCard Model
- `sourceKey` -- Unique identifier. For DMs: peerId. For channels: `'serverId:channelId'`.
- `title` -- Display title. DMs: sender name. Channels: `'ServerName > #channelName'`.
- `avatarId` -- ID used for avatar lookup.
- `isDm`, `serverId`, `channelId`, `peerId` -- Routing metadata for click handlers.
- `messages: List<NotificationMessage>` -- Last 5 messages grouped under this card.
- `createdAt` -- When the card was first created.
- `withMessage(msg)` -- Returns new card with message appended. Keeps last 5 messages max.

### NotificationMessage Model
- `senderPeerId`, `senderName`, `text`, `timestamp`

### SystemNotificationNotifier Methods

**`init()`** -- Initializes `DesktopNotificationService` (native OS toasts). Called once at startup. Only runs on Windows/Linux/macOS. Sets `_nativeInitialized` flag.

**`notifyDm(fromPeerId, text, replyToMid, messageId?)`**
- Checks DM notification setting; resolves sender name from `profileProvider`.
- **Mobile (Android/iOS):** routes by `appLifecycleProvider`. Backgrounded -> real OS notification via `push.showLocalDmNotification` (reuses the FCM push UI). Foreground -> in-app overlay card.
- **Desktop:** the surface is chosen by `_useNativeToast()`. Native OS toast when the window is **hidden (tray) OR not provably focused**; the in-app overlay card ONLY when visible AND focused (focused-on-another-chat). When focused-on-this-exact-chat, `event_provider` never calls this (gated by `isViewingDm`).
- Avatar bytes fetched + cached via `getPushProfile` (`_avatarFor`): only the PNG Rust drew, never a peer's bytes. `ProfileUpdated` calls `forgetAvatar(peerId)` (drops every id of that person via `identityOf`), so a new picture shows on the next notification; a miss (no picture yet, Rust still drawing it, a failed read) stands only `avatarMissRetry` (30 s), then the next notification asks again; at most 256 people are kept (oldest first out). A read that started before a `forgetAvatar` stores nothing. `test/notification_avatar_cache_test.dart`.

**Focus must be PROVEN, not assumed (`_isWindowFocused`).** Two independent sources exist and are read in different places: `windowFocusedProvider` (event-driven, window_manager `onWindowFocus`/`onWindowBlur` from `WM_NCACTIVATE`) drives the gate in `event_provider`, while `windowManager.isFocused()` (live `GetForegroundWindow` compare) is a direct query. `_isWindowFocused()` returns `nativeFocused && eventFocused`, and a query that THROWS counts as not focused. The branches are not symmetric -- a toast is always visible, an in-app card is invisible the moment another window is on top -- so ties go to the toast. On disagreement it logs and writes a native `false` back into `windowFocusedProvider` (one-way ONLY; a wrong native `true` is the failure being defended against and must never overwrite a correct `false`).

**`notifyChannel(serverId, channelId, fromPeerId, text, replyToMid, channelName?, messageId?)`**
- Checks notification level. If `nothing`: return. If `mentions`: checks for @mentions/@everyone/reply.
- Same mobile-lifecycle / desktop-window-state routing as DM. Channel toast uses the **sender's** avatar (a real peer id).

**`_addMessage(...)`** -- the single entry point for the in-app overlay cards (grouping, the 3-card cap, `withMessage`). It also plays `HollowSound.notification` (issue #55). The hook sits HERE and not at the top of `notifyDm`/`notifyChannel` on purpose: the native-toast path already rings with the OS notification sound, so hooking the shared entry would double up. One surface, one sound per message.

**`dismissCard(sourceKey)`** / **`dismissAll()`** -- Removes a card / clears all.

### DesktopNotificationService (`lib/src/core/services/desktop_notification_service.dart`)
- **Windows = RICH toast** via `flutter_local_notifications_windows` (the FFI plugin, called DIRECTLY -- the unified `flutter_local_notifications` facade does NOT route Windows). Since 0.14 it is a VENDORED 1.0.3 fork in `packages/` (`dependency_overrides`): upstream let WinRT's `WPN_E_PLATFORM_UNAVAILABLE` (0x803E0105, an ssh or non-desktop session) cross the FFI boundary and end the process about a second after "Create an identity"; every FFI entry point now sits in `catch (...)` and returns its failure value, and a refused `initialize()` counts as a failed backend (logged, retried at the next start), never a ready one with dead toasts. Guard `test/windows_toast_plugin_guard_test.dart`. Avatar app-logo-override (circle), sender name, ONE message line, inline **Reply** action (DMs only). Each message gets a FRESH toast id (`_toastCounter`) so a new message STACKS rather than replacing -- replacing would wipe a mid-typed reply. Brand icon next to "Hollow" = `WindowsInitializationSettings.iconPath` (bundled `hollow_logo_rounded.png` written to temp). Reply args encode the peer (`reply:<peerId>`); typed text in `response.data['replyText']`. Tap/Reply handlers registered in `hollow_shell._registerDesktopNotificationHandlers` (Reply -> `chatProvider.sendMessage`).
- **macOS** = `MacOSFlutterLocalNotificationsPlugin` (avatar, inline Reply, per-conversation thread).
- **Linux = plain toast** (title + body) via `LinuxNotifier` (`linux_notifier.dart`): `Notify` straight over the session bus with `package:dbus`, `CloseNotification` to replace or withdraw, no libnotify (0.14.1; `local_notifier` before, still in pubspec for the other registrants). Peer text is TEXT (HOL-SEC-208, `security_write_gates` §75): capabilities asked once per connection, the body escaped when the server lists `body-markup`, U+0000 dropped from every string; `init` asks the capabilities, so no server = `isReady` false. ONE connection for the process: GNOME takes back every toast of a connection that closes, so an error reply or a slow server never replaces it, only a failed connection. A toast is registered per source BEFORE its Notify answers (Notify waits up to 25 s), so a replace, `withdrawDm` (block) or `withdrawAll` (App Lock) closes it once its id arrives. Every toast carries the `desktop-entry` hint of the artifact it runs from (`linuxDesktopEntry`): `FLATPAK_ID` in a flatpak (`com.anonlisten.Hollow`), else `com.anonlisten.hollow` (the tarball's file, CMake APPLICATION_ID). libnotify had derived the hint from the GApplication id, so the flatpak named the TARBALL's file and KDE and friends found no name or icon; `app_icon` = the flatpak's exported icon name or the bundle's PNG path. **GNOME ignores the hint while the sender has a window**: `_getApp` asks the window tracker by the sender's pid FIRST (gnome-shell 46 to 49), so the header is whatever app the WINDOW matched. With no visible `.desktop` file (a flatpak before the next login, a headless test shell) the window is window-backed and GNOME names it by the WM_CLASS class part, which the runner sets to `Hollow` (`gdk_set_program_class`); the icon stays GNOME's generic one in that state. Matching uses the instance part (`com.anonlisten.hollow` = `StartupWMClass` in both `.desktop` files), unchanged. Clicks: no default action is sent, so GNOME raises the window and the open handler never runs on Linux (it never did under `local_notifier` either). Guard `test/linux_notifier_test.dart`.
- **`init()` is single-flight** (`_initFuture`). The old `if (_initialized) return;` sat in front of two awaits, so a burst of messages during startup could run `_win.initialize()` concurrently -- and that `CoRegisterClassObject`s a fixed GUID. A failure clears the cached future so a later message retries instead of the session staying dead.
- **Every branch logs to `hollow_debug.log`** via the top-level `notifLog()` (`network_api.logFromDart`, prefix `[HOLLOW-NOTIF]`). `debugPrint` is NOT sufficient -- it goes nowhere in release, and "no notification appeared" is only ever reported FROM release. Covered: backend ready, backend init failed, dropped-because-uninitialized, toast posted, toast failed, muted-conversation, and (in `event_provider`) suppressed-by-the-viewing-gate with the `visible=`/`focused=` values. The success line matters as much as the failures: if it appears and no toast is on screen, the app did its job and the OS suppressed it. See `feedback_notification_focus_two_sources` for the full triage ladder.

### In-App Overlay (desktop = `NotificationOverlay`, mobile = `MobileInChatBanner`)
- Provider state: up to 3 cards; new cards dropped at the limit; grouped by sourceKey; `withMessage` keeps the last 5 messages per card.
- Desktop `NotificationOverlay`: bottom-right card stack.
- **Mobile: the ONLY in-app banner is `MobileInChatBanner`** (shown WHILE inside a chat, for other conversations; top, below header, last 3 messages, 5s countdown ring, swipe/tap dismiss). The old top-tabs `MobileNotificationBanner` was REMOVED -- outside a chat, mobile relies on OS notifications.

---

## Archive Providers

File: `lib/src/core/providers/archive_provider.dart`

A collection of providers managing the Archive tab UI, which gives users access to their complete message history (My Data) and imported `.hollow-archive` files.

### Tab and Selection State Providers

**`archiveTabOpenProvider`** -- `StateProvider<bool>`, default `false`. Controls whether the Archive tab replaces the main content area. One of the four mutually exclusive centre tabs — write it only via `setShellTab()` (`shell_tab.dart`); see `ui_shell_layout.md` → Chat Area Content Resolution.

**`archiveSubTabProvider`** -- `StateProvider<ArchiveSubTab>`, default `myData`. Enum: `myData`, `importedArchives`.

**`myDataInnerTabProvider`** -- `StateProvider<MyDataInnerTab>`, default `dms`. Enum: `dms`, `channels`, `vaultFiles`.

**`archiveSelectedDmProvider`** -- `StateProvider<String?>`. Currently selected DM peer ID.

**`archiveSelectedChannelProvider`** -- `StateProvider<String?>`. Composite key `"serverId:channelId"`.

**`archiveSearchProvider`** -- `StateProvider<String>`. Filters the conversation list.

**`archiveFilterSenderProvider`** -- `StateProvider<String?>`. Filters channel messages by sender ID (null = show all).

**`archiveMessageSearchOpenProvider`** -- `StateProvider<bool>`. In-message search bar toggle.

**`archiveMessageSearchQueryProvider`** -- `StateProvider<String>`. Search query text.

**`archiveSearchMatchIndexProvider`** -- `StateProvider<int>`. Current match index (0-based) for navigating search results.

**`archiveJumpToDateProvider`** -- `StateProvider<DateTime?>`. Target date for jump-to-date functionality.

**`importedArchiveSelectedChannelProvider`** -- `StateProvider<String?>`. Selected channel within an imported server archive.

### Edit History Providers

**`archiveDmEditsProvider`** -- `FutureProvider.autoDispose.family<Map<String, List<ArchiveEditEntry>>, String>` (keyed by peerId)
- Loads all DM messages, finds those with `editedAt` set, bulk-loads edit records from `storage_api.loadMessageEdits()`.
- Returns map of messageId -> list of `ArchiveEditEntry` objects.

**`archiveChannelEditsProvider`** -- `FutureProvider.autoDispose.family<Map<String, List<ArchiveEditEntry>>, String>` (keyed by `"serverId:channelId"`)
- Same pattern as DM edits but for channel messages.

**ArchiveEditEntry** model: `messageId`, `oldText`, `newText`, `editedAt`, `signature`, `publicKey`, `prevSignature`, `prevPublicKey`, `prevTimestampMs`.

### Conversation List Providers

**`archiveDmListProvider`** -- `FutureProvider<List<ArchiveDmEntry>>`
- Queries all DM peer IDs from storage, counts messages per peer, returns sorted by message count descending.
- `ArchiveDmEntry`: `peerId`, `messageCount`.

**`archiveChannelListProvider`** -- `FutureProvider<List<ArchiveChannelGroup>>`
- Queries joined servers via CRDT API. For each server, gets channels, filters by user's role priority (respects visibility: moderator/admin-only channels hidden from lower roles), counts messages, groups into `ArchiveChannelGroup` objects.
- Skips voice channels.
- `ArchiveChannelGroup`: `serverId`, `serverName`, `channels: List<ArchiveChannelEntry>`.
- `ArchiveChannelEntry`: `serverId`, `serverName`, `channelId`, `channelName`, `messageCount`.

### Message Loading Providers

**`archiveDmMessagesProvider`** -- `FutureProvider.autoDispose.family<List<ChatMessage>, String>` (keyed by peerId)
- Loads ALL DM messages (including deleted/hidden). Bulk-loads reactions and file attachments. Constructs full `ChatMessage` objects with all fields including `hiddenAt`, `editedAt`, reactions, file attachments, link previews.

**`archiveChannelMessagesProvider`** -- `FutureProvider.autoDispose.family<List<ChannelChatMessage>, String>` (keyed by `"serverId:channelId"`)
- Same pattern for channel messages. Returns `ChannelChatMessage` objects with `senderId`.

### Imported Archives Providers

**`selectedImportedArchiveProvider`** -- `StateProvider<String?>`. Selected archive file path.

**`importedArchivePathsProvider`** -- `AsyncNotifierProvider<ImportedArchivePathsNotifier, List<String>>`
- Settings key: `'imported_archive_paths'` -- JSON array of file paths.
- `build()` loads paths, validates they still exist on disk, prunes missing.
- `addPath(path)` -- Appends if not already present.
- `removePath(path)` -- Removes and clears selection if it was selected.

**`importedArchiveVerifyProvider`** -- `FutureProvider.family<ArchiveVerifyResult, String>` (keyed by path)
- Quick-verify: manifest + signatures only via `archive_api.verifyArchive()`.

**`importedArchiveDataProvider`** -- `FutureProvider.autoDispose.family<ArchiveData, String>` (keyed by path)
- Full load via `archive_api.loadArchive()`. Auto-disposes when user navigates away.

### Archive Message Conversion Functions

**`convertArchiveDmMessages(data, localPeerId)`** -- Converts `ArchiveData` messages to `List<ChatMessage>`. Maps file attachments from archive's embedded files.

**`convertArchiveChannelMessages(data, localPeerId)`** -- Same for `List<ChannelChatMessage>`.

---

## Updater Provider

File: `lib/src/core/providers/updater_provider.dart`
Provider: `updaterProvider` -- `NotifierProvider<UpdateNotifier, UpdateState>`
Derived: `hasUpdateProvider` -- `Provider<bool>` (watches `updaterProvider`, returns true if `manifest.latest != currentVersion`)

### Constants
- `kManifestUrl = 'https://anonlisten.com/hollow/releases/manifest.json'`

### VersionManifest / VersionInfo
- `VersionManifest`: `latest` (string), `versions` (list).
- `VersionInfo`: `version`, `date`, `url`, `notes`.

### UpdateStatus Enum
`idle`, `checking`, `downloading`, `extracting`, `readyToInstall`, `error`

### UpdateState
Fields: `status`, `manifest`, `selectedVersion`, `downloadProgress` (0.0-1.0), `bytesDownloaded`, `totalBytes`, `downloadedZipPath`, `batPath`, `error`, `currentVersion`, `lastChecked` (`DateTime?`, stamped whenever a manifest arrives, manual or the 2 h background re-check; a failed check keeps the previous stamp). About shows it through `relativeTimeLabel()` (`core/time_labels.dart`): "Last checked 3 hours ago".

### UpdateNotifier Methods

**`build()`** -- Returns idle state with `currentVersion` from `updater_api.getCurrentVersion()`.

**`checkForUpdates()`** -- Does nothing on Android, where no build installs updates (`currentDisplay` never depended on it). Guards against re-checking during active operations. Fetches manifest JSON with cache-bust query param. Parses into `VersionManifest`.

**`downloadVersion(VersionInfo version)`** -- Downloads zip to `~/.hollow/updates/{version}.zip` (or `HOLLOW_DATA_DIR`). Streams progress via `updater_api.downloadUpdate()`. After download, transitions to `extracting` and calls `updater_api.applyUpdate(zipPath, appDir, version)` which returns a `.bat` path for the swap script.

**`installAndRestart()`** -- Launches the bat script via `Process.start('cmd', ['/c', 'start', '', batPath])` in detached mode, then calls `exit(0)`.

**`cancelDownload()`** -- Resets state to idle.

---

## News Provider

File: `lib/src/core/providers/news_provider.dart`
Provider: `newsProvider` -- `NotifierProvider<NewsNotifier, NewsState>`

### Constants
- `kNewsUrl = 'https://anonlisten.com/hollow/releases/news.json'`

### NewsPost Model
- `id`, `date`, `title`, `body` (detailed markdown content).

### NewsState
- `posts: List<NewsPost>`, `hasFetched: bool`.

### NewsNotifier Methods
- Fetches only while `noticesChoiceProvider` is `on` (always, except in the F-Droid build, which asks first: `rules_platforms` "F-Droid build"); turned off, the posts go. `StatusNotifier` follows the same choice: `on` fetches at once and starts the 60 s poll, anything else cancels the timer, drops an answer still under way and clears the notices.
- `build()` -- Triggers `_fetch()` and `updaterProvider.notifier.checkForUpdates()` on first build via `Future.microtask()`.
- `_fetch()` -- Fetches news.json with cache-bust. Parses JSON array into `NewsPost` list. Sets `hasFetched = true` on completion (even on error).
- `refresh()` -- Public method to force re-fetch.

---

## Room Budget Provider

File: `lib/src/core/providers/room_budget_provider.dart`
Provider: `roomBudgetProvider` -- `StateProvider<RoomBudget>`

### RoomBudget Model
- `joined: int` (default 0) -- Number of WS rooms currently joined.
- `limit: int` (default 2000) -- Maximum allowed rooms.
- `usage` -- Returns `joined / limit` ratio.
- `remaining` -- Returns `limit - joined`, clamped to [0, limit].
- `isNearLimit` -- `usage >= 0.9`.
- `isAtLimit` -- `joined >= limit`.

Updated by `NetworkEvent_RoomBudgetUpdate` from the event provider. The relay enforces a 2000 room cap per connection. Rooms include server rooms, inbox rooms and voice rooms.

---

## License Key Provider

File: `lib/src/core/providers/license_key_provider.dart`
Provider: `licenseKeyProvider` -- `NotifierProvider<LicenseKeyNotifier, String?>`
Provider: `licenseErrorProvider` -- `StateProvider<String?>`, default null.

### LicenseKeyNotifier Methods
- `build()` -- Returns null initially.
- `loadCached()` -- Loads from `storage_api.loadSetting(key: 'license_key')`. Sets state if non-empty.
- `setKey(String key)` -- Updates state and persists.
- `clearKey()` -- Sets state to null and persists empty string.

The `licenseErrorProvider` is set by `NetworkEvent_LicenseError` from the event provider. The app checks `/relay-status` on startup; if license keys are required, it shows a dialog. The key is cached in SQLCipher.

---

## Vault Status Provider

File: `lib/src/core/providers/vault_status_provider.dart`
Provider: `vaultStatusProvider` -- `NotifierProvider<VaultStatusNotifier, Map<String, VaultServerStatus>>`

State is a map of serverId to `VaultServerStatus`.

### VaultHealth Enum
- `healthy` -- All files distributed.
- `degraded` -- Some files still distributing.
- `critical` -- Distribution failed.

### VaultFileStatus Model
- `contentId`, `phase` (encrypting/encoding/distributing/complete/failed), `progress` (0.0-1.0), `shardsConfirmed`, `shardsTotal`, `error`.

### VaultServerStatus Model
- `activeUploads: Map<String, VaultFileStatus>` -- Keyed by contentId.
- `activeDownloads: Map<String, VaultFileStatus>` -- Keyed by contentId.
- `shardsStoredLocally: int` -- Count of locally stored shards.
- `computeHealth()` -- Returns `critical` if any upload failed, `degraded` if any non-complete, otherwise `healthy`.
- `healthMessage` -- Human-readable health string.

### VaultStatusNotifier Methods

**Upload events:**
- `onUploadProgress(serverId, contentId, phase, progress)` -- Creates or updates file status in `activeUploads`.
- `onUploadComplete(serverId, contentId)` -- Sets phase to `'complete'`, progress to 1.0.
- `onUploadFailed(serverId, contentId, error)` -- Sets phase to `'failed'` with error.

**Download events:**
- `onDownloadProgress(serverId, contentId, phase, progress)` -- Creates or updates in `activeDownloads`.
- `onDownloadComplete(serverId, contentId)` -- REMOVES from `activeDownloads` (not marked complete, just cleaned up).
- `onDownloadFailed(serverId, contentId, error)` -- Sets phase to `'failed'` with error.

**Shard events:**
- `onShardStored(serverId, contentId)` -- Increments `shardsStoredLocally` counter.
- `onShardAckReceived(serverId, contentId, success)` -- If success, increments `shardsConfirmed` on the matching upload entry.

---

## Node Provider

File: `lib/src/core/providers/node_provider.dart`
Provider: `nodeProvider` -- `NotifierProvider<NodeNotifier, NodeState>`

### NodeStatus Enum (from `lib/src/core/models/node_status.dart`)
- `loading`, `starting`, `connected`, `error`

### NodeState Model
- `status: NodeStatus` (default `loading`), `error: String?`.

### NodeNotifier Methods

**`build()`** -- Returns `const NodeState()` (loading, no error).

**`start()`**
1. Sets status to `starting`.
2. Calls `networkService.startNode()` which returns the local peerId.
3. Updates `identityProvider` with the peerId.
4. Sets status to `connected`.
5. Calls `storage_api.resetStaleFiles()` — since 2026-07-06 this first tries to HEAL a stale absolute `disk_path` by checking the current `data_dir/files/{file_id}.{ext}` (data-dir moves must not manufacture "missing" files); only files truly absent from disk get `completed_at` nulled, to be re-requested by the DM chat-open sweep.
6. Calls `eventStreamProvider.notifier.start()` to begin event polling.

**`stop()`**
1. Calls `eventStreamProvider.notifier.stop()`.
2. Calls `networkService.stopNode()`.
3. Sets status to `loading`.

**`clearError()`** -- Sets error to null.

The node provider is the orchestrator of the Rust node lifecycle. The event stream only runs while the node is active.

---

## Relay Domain Provider

File: `lib/src/core/providers/relay_domain_provider.dart`

### relayDomainProvider -- `NotifierProvider<RelayDomainNotifier, String>`
- Active relay domain. Default: `relay.anonlisten.com` (`kDefaultRelayDomain` constant).
- Persisted in SQLCipher as `relay_domain` setting: the relay this install runs on, which the push fetch dials (HOL-SEC-204).
- `loadCached()` — reads from DB. Called in `_bootstrap()` after identity load, before `setRelayUrl`. A switch saved for this launch (`relay_domain_next`) is moved to `relay_domain` first and cleared; returns true when it took one. The probe guard (`GuardedRelayDomainNotifier`) judges `saveForNextLaunch` like `setDomain` and restamps the fixture at the save, since `fleet.ps1` reads the stamp to judge what the next launch may dial.
- `setDomain(String)` — writes to DB + updates state.
- Read by all providers that build relay URLs (ICE config, relay status, relay stats).
- Passed to Rust via `network_api.setRelayUrl(domain:)` before `start_node()`.
- Values are normalised by `normalizeRelayHost()` (`hollow_link_utils.dart`, 2026-09-10): scheme and trailing `/ws` stripped, lowercased, `name` | IPv4 | `[ipv6]` with an optional `:port`. Both Settings add-relay fields and the welcome dialog refuse anything else.
- A relay change goes through ONE path, `switchRelay(read, domain)` (`app_relaunch.dart`), which branches on `relaySwitchEnd` (`debugRelaySwitchEnd` in tests): every branch first calls `saveForNextLaunch(domain)` (never `setDomain`: the push fetch must keep the old relay until a launch runs on the new one); desktop `restart` = `relaunchApp()`; Android `close` = `relaunchApp()` too (notifyShutdown, `exit(0)`): `SystemNavigator.pop()` only finished the activity, the process and its node on the OLD relay lived on, and the reopened app said "Node start error: Node is already running" with no connection (seen on the emulator Nov 22); iOS `closeByHand` = NOTHING ends: iOS has no sanctioned quit (`SystemNavigator.pop` does nothing there, `exit` reads as a crash), so the old path left "Switch and close" spinning forever (Nov 22). `saveForNextLaunch` writes `relay_domain_next` (`kNextRelaySettingKey`) but keeps `relayDomainProvider`'s state and `relay_domain` on the relay this process runs on (invite stamps, TURN, status, the push fetch all stay true) and sets `pendingRelayProvider`; saving the running relay again is a take-back: it clears `relay_domain_next`, `pendingRelayProvider` and the parked invite (`kPendingInviteAfterSwitchKey`, now in `relay_domain_provider.dart`), else a later switch to that relay would join the invite unasked. Every surface then says "Close Hollow from the app switcher and open it again" (`closeByHandText`). `endProcess: true` (a linking device's access-key prompt) still exits on every platform, iOS included.

### relayStatusProvider -- `NotifierProvider<RelayStatusNotifier, RelayStatus?>` (2026-09-10)
- `relay_status_provider.dart`. What `/relay-status` said at boot: `licenseRequired`, `version`, `turn`, `forwarder` (the last three nullable = an old relay, treated as unknown, never as false). Fetched ONCE in `_bootstrap`, set right after the fetch.
- Read by the `No TURN server` chip on the active relay row (both Settings screens), by the pre-dial guard `ensureTurnForCallFromRef` (`no_turn_dialog.dart`; blocks a DM call, a mobile call and a VC join ONLY when `turn == false` AND Always relay calls is on), and by nothing else.
- `StatusNotifier` (status.json banner) gates its fetch on `relayDomainProvider == kDefaultRelayDomain` via `onRelayLoaded()`: a self-hoster never sees the official relay's maintenance notice.

### savedRelayListProvider -- `NotifierProvider<SavedRelayListNotifier, List<String>>`
- List of saved relay domains for the Settings UI selector.
- Persisted in SQLCipher as `relay_domain_list` (comma-separated).
- Always includes `kDefaultRelayDomain` as first entry.
- `loadCached()`, `addRelay(String)`, `removeRelay(String)` — all persist to DB.

## Relay Bandwidth Provider — REMOVED (2026-08-28)

`relay_bandwidth_provider.dart`, `DailyUsageMeter`, the `NetworkEvent_BandwidthStatus` / `NetworkEvent_BandwidthLimited` cases and the `request_relay_bandwidth()` FFI are gone with the 10 GB/day relay budget. Relay cards show RAM + Bandwidth `StatBar`s only. See `relay_uws_server.md` → "No byte quotas".


## Blocked Users Provider (2026-07-07)

File: `lib/src/core/providers/blocked_users_provider.dart`
Provider: `blockedUsersProvider` -- `NotifierProvider<BlockedUsersNotifier, Set<String>>`

Set of blocked MASTER peer_ids mirroring the Rust block list (SQLCipher `blocked_peers` + `node/blocklist.rs`). Rust drops the DM surfaces at ingest; this mirror drives the UI: Block/Unblock button state (profile card/popup/mobile sheet), hiding blocked senders' channel messages (`channel_chat_pane._displayMessages`), suppressing their channel unread/notifications (event_provider), and the Settings > Security "Blocked users" management list (+ mobile settings page).
- `load()` -- from `loadBlockedPeers()` FFI, called in hollow_shell `_bootstrap` (beside hiddenArchiveDms load), never in build().
- `block()`/`unblock()` -- optimistic set update + `blockPeer`/`unblockPeer` FFI, revert + rethrow on error (callers toast).
- ALWAYS compare `deviceLinkProvider.identityOf(peerId)` against the set, never a raw device id.
- Report flow (relay-side counts, not part of this provider): `report_user` FFI from `report_user_dialog.dart` (categories spam/harassment/illegal_content/impersonation; `blocked` is sent by `BlockedUsersNotifier.block` itself, never picked in the dialog).

## Saved Messages Provider (2026-07-07)

File: `lib/src/core/providers/saved_messages_provider.dart`
Provider: `savedMessagesPeerIdProvider` -- `Provider<String?>`

The peer id of the "Saved messages" conversation = your OWN master id (`identityOf(identityProvider.peerId)`); null until identity loads. Saved messages is a self-DM riding the whole normal DM pipeline (Rust skips the recipient fan-out branch and fans only to siblings). UI surfaces keying on it: FriendsBar bookmark button (left of Help center), ChatPane/MobileChatRoute self-mode headers (bookmark avatar via `components/saved_messages_avatar.dart`, no presence/call buttons), pinned rows in the Classic sidebar DM section, mobile Chats tab, and both archive lists.

## Relay Stats Provider

File: `lib/src/core/providers/relay_stats_provider.dart`
Provider: `relayStatsProvider` -- `NotifierProvider<RelayStatsNotifier, RelayStats>`

### RelayStats Model
- `memTotalKb`, `memUsedKb` -- VPS memory.
- `rxMbps`, `txMbps` -- Network bandwidth.
- `bandwidthCapMbps` -- Default 1000 Mbps (fallback only; the live value rides `bandwidth_cap_mbps` from `/server-stats`).
- `onlineUsers` -- Currently connected users.
- `fetchCount` -- Increments per successful fetch (used only for the pulse-animation refresh, NOT for the status dot).
- `lastSuccessAt` -- `DateTime?` of the last successful fetch.
- `isFresh` -- Computed: a fetch succeeded in the last ~20s (3 missed 7s polls). Status dots use THIS, not `fetchCount > 0` (which stayed green forever after the first ever fetch even when the relay later went unreachable).
- `memUsagePercent` -- Computed: `memUsedKb / memTotalKb`.
- `bandwidthUsagePercent` -- Computed: `(rxMbps + txMbps) / bandwidthCapMbps`.
- `memLabel` -- Formatted string: `"X / Y MB"`.
- `bandwidthLabel` -- Formatted string: `"X / Y Mbps"`.

### RelayStatsNotifier
- Polls `https://{relayDomain}/server-stats` every 7 seconds via `Timer.periodic`. Domain read from `relayDomainProvider`.
- Uses raw `HttpClient` (not http package) with 10-second timeout.
- Initial fetch fires immediately via `Future.microtask`.
- On error: keeps last known stats but RE-EMITS state each interval (so `isFresh` recomputes and time-based status dots flip grey when polls stop — a failing poll otherwise produced no new state and the dot never updated).
- Disposes timer and client on provider disposal.
- Parses JSON response fields: `mem_total_kb`, `mem_used_kb`, `rx_mbps`, `tx_mbps`, `bandwidth_cap_mbps`, `online_users`.

---

## Recovery Pool Provider

File: `lib/src/core/providers/recovery_pool_provider.dart`
Provider: `recoveryPoolProvider` -- `NotifierProvider<RecoveryPoolNotifier, RecoveryPoolState?>`

State is null when no recovery pool is active.

### RecoveryPoolState Model
- `serverId` -- Which server this pool is for.
- `inviteLink` -- Share link for others to join.
- `memberPeerIds: List<String>` -- Current pool members.
- `totalFiles`, `reconstructable`, `partial`, `noShards` -- File health breakdown.
- `overallProgress: double` -- 0.0 to 1.0.
- `isInitiator: bool` -- Whether local user created the pool.
- `isActive: bool` -- Whether pool is currently running.
- `isPending: bool` -- True while waiting for welcome confirmation (join dialog still polling). Dashboard hides while pending.
- `recoveredFiles: List<RecoveredFile>` -- Files successfully reconstructed.

### RecoveredFile Model
- `contentId`, `diskPath`.

### RecoveryPoolNotifier Methods

**`onPoolCreated(serverId, inviteLink)`** -- Creates state with `isInitiator: true`, `isActive: true`.

**`onPoolJoinedPending(serverId)`** -- Creates state with `isPending: true`, `isInitiator: false`, `isActive: true`. Member events can accumulate but dashboard won't show.

**`confirmJoin()`** -- Clears `isPending` flag. Called by the join dialog after welcome confirmation.

**`onPoolJoined(serverId)`** -- Creates state directly active (no pending phase).

**`onMemberJoined(serverId, peerId)`** -- Appends peerId to `memberPeerIds`.

**`onMemberLeft(serverId, peerId)`** -- Removes peerId from `memberPeerIds`.

**`onStatus(serverId, totalFiles, reconstructable, partial, noShards, progressPct)`** -- Updates all status fields.

**`onFileRecovered(serverId, contentId, diskPath)`** -- Appends to `recoveredFiles` list.

**`onPoolStopped(serverId)`** -- For non-initiators: clears state to null (auto-clear). For initiators: sets `isActive: false` (they stopped it, dashboard shows final state).

**`clear()`** -- Sets state to null.

The recovery pool is also fed by `NetworkEvent_VaultDownloadComplete` in the event provider, which bridges vault reconstruction to the pool when it is active for the same server.

## Guest / Public Channel Browser (removed)

Public channels were removed (Nov 2026, tmp7 item 6), and with them the Browse Public Channels tab: `guest_provider.dart`, `lib/src/ui/guest/`, `ShellTab.guest`, `SidebarItem.publicChannels`, the `PublicChannel*` event arms, `channelChatProvider.setGuestMessages`/`attachFileMeta` and the `requestPublicFile` download branch. A saved `guest_saved_servers` row in `app_settings` is left in place and never read; a saved `public_channels` entry in `sidebar_hidden_items` is kept as an unknown name (`HiddenSidebarItemsNotifier.unknownNames`).

## Duplicate-aware receive events + gated unread recompute (2026-07-03)

`MessageReceived`/`ChannelMessageReceived` ALWAYS emit from Rust, carrying `duplicate: bool` (true = the row already existed — a sync batch/pending-drain/fetch insert beat the live delivery). event_provider appends to the chat provider unconditionally (in-memory mid dedup = idempotent) then `if (duplicate) break;` BEFORE unread increments + notifications — replays must not double-count or re-toast. Never gate the emission itself on is_new (that left open panes stale while typing kept animating).

`MessageSyncCompleted` → `recomputeServerUnread` only when `newMessageCount > 0`: every channel-open fires a sync, and unconditional server-wide recounts on no-op completions re-materialized stale sibling-channel badges.

## Layout preferences (`core/providers/layout_prefs_provider.dart`, issue #54)

Shell chrome the user can size and shape. Every one is a plain synchronous `Notifier` with an explicit `load()`, and `loadLayoutPrefs(ref)` runs them all from `HollowShell._bootstrap` right after the display-scale providers — never an `AsyncNotifier` awaiting `loadSetting` in `build()`, which throws until the SQLCipher store is open and silently loses the value on every launch (memory `feedback_load_persisted_setting_from_bootstrap_not_build`).

- **`profileCardStyleProvider`** — `ProfileCardStyle.compact` (default) or `.expanded`. Key `profile_card_style`. Read by `showProfileCardPopup`, which forwards to `showProfileDialog` when expanded. Toggle: Settings > Appearance, "Open profiles expanded".
- **`channelSidebarWidthProvider`** — double, key `channel_sidebar_width`, default 240, clamped 180..460. Dragged by `_ChannelSidebarSeam`.
- **`memberPanelWidthProvider`** — double, key `member_panel_width`, default 240, clamped 180..420. Dragged by the seam inside `_MemberPanelWithSeam`. `MemberPanel` reads it whenever no explicit `width` is passed.
- **`panelScaleProvider`** — double, key `panel_scale`, default 1.0, clamped 0.8..1.4. Zooms the CONTENTS of the server strip, channel sidebar and member panel via `PanelScale`. Slider: Settings > Accessibility, "Side panel size".
- **`collapsedMemberGroupsProvider`** — `Set<String>` of `serverId:label` keys, key `collapsed_member_groups`, stored newline-joined. `CollapsedMemberGroupsNotifier.keyFor(serverId, label)` builds the key; `toggle()` flips one section. Read by `_serverMemberEntriesProvider`, which drops the member rows of a folded section but keeps its divider and full count.
- **`avatarShapeProvider`**, **`pictureShapeProvider`** (`corner_shape_provider.dart`, #186): enums, keys `avatar_shape` and `picture_shape`, default Soft, loaded by `loadCornerShapes` BEFORE the shell opens, not with the rest: `loadLayoutPrefs` runs after that, and every launch drew the old shape first. `appThemeProvider` puts them on the theme the app draws.

Both width notifiers share `_PanelWidthNotifier` (same clamp + write-through, different key and bounds). Writes are optimistic: state moves on the frame, the DB write trails it, and a failed write is logged rather than surfaced — it only costs the width on next launch.

## Unread entry marker (`core/providers/unread_marker_provider.dart`, issue #54, 2026-08-21)

The second read pointer behind the chat's "new messages" line. `unreadProvider`'s `seen` cannot answer "where did I leave off", because OPENING the conversation is what moves it -- a divider computed from `seen` is erased the instant it is drawn.

`unreadMarkerProvider` is a `Notifier<Map<String, UnreadVisit>>`, keyed `dm:{peerId}` / `ch:{serverId}:{channelId}` (`dmMarkerKey` / `channelMarkerKey`). `UnreadVisit.from` is the value `seen` had BEFORE this visit (`entrySeenId(key)`); `""` means the conversation had never been read at all, which is a real answer ("everything here is new") and different from an absent key. `UnreadVisit.live` is the set of message ids that arrived while the visit was on screen. **RAM only** -- coming back tomorrow must not redraw yesterday's line.

**Live arrivals never take the line (2026-10-07).** `noteLive(key, messageId)` records a message from someone else that landed while its conversation was on screen (`_isOnScreen`, either pane) and the app in use. `event_provider` calls it for DMs, channels and meeting chat when `windowVisibleProvider` and app-active hold (desktop `windowFocusedProvider`, phone `!appLifecycleProvider.isBackground`), scrolled up or not, before the mute and mention filters. One that lands before the visit's first `noteSeen` (history still loading) waits in `_pendingLive` and is folded in when the visit is recorded; leaving drops both. **Decision for an open chat while the app is in the background or the window unfocused:** those arrivals are not live, so they are missed and take the line (`unreadDividerIndex` puts it on the run after the last own-or-live message); the line never moves while the person is looking.

**The arming rule is the whole design.** A conversation is armed whenever it is not the one on screen; the FIRST `noteSeen` after that records the pointer and disarms it, and every later one of the same visit is ignored. That is what stops the line sliding as the user reads, and what stops one appearing above their own message when they send.

**The disarm rides the SELECTION providers, never the panes' lifecycles.** `build()` registers `ref.listen` on `selectedPeerProvider`, `selectedChannelProvider`, `selectedServerProvider` and `splitViewProvider`, and each listener only ever `_leave`s the conversation being LEFT. That matters because `markDmSeen` / `markChannelSeen` run from FIVE places -- the sidebar's selection callback (before the pane exists), the pane on load, the scroll handler on arrival at the bottom, a context menu, and a notification tap -- and a listener that only touches the previous key cannot race any of them. `initState` looks like the obvious home and is wrong: the sidebar sets the selection and marks seen in the SAME callback, so the pane mounts too late to see the old pointer.

**Marking read from OUTSIDE the conversation records nothing and leaves it armed.** `noteSeen` checks `_isOnScreen(key)` first; a "Mark as read" on a sidebar tile is the user dismissing messages, not going to read them, and recording there would hand the next visit a line above messages already dismissed. `_isOnScreen` reads the selection providers LIVE rather than off the cached keys, because on the first navigation of a session the listeners have not run yet.

`UnreadNotifier.markChannelSeen` / `markDmSeen` call `noteSeen(key, previousSeenId)` BEFORE their own no-op guard, so a conversation opened with nothing unread still records (and then draws no line: the pointer is the newest message, and what arrives after it is live).

Consumers: both desktop chat panes and both mobile chat routes, via `unreadDividerIndex` in `wiki/ui_chat_pane_shared.md`. Guarded by `test/widget/unread_marker_test.dart` and, for the capture MOMENT, `scripts/probe_scenarios/fleet/unread_line.json` on two real instances.
