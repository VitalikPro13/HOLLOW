# Voice, Call, File Transfer, and WebRTC Providers

Covers five Riverpod providers that manage real-time media, file transfers, and peer-to-peer data channels. All live in `lib/src/core/providers/`.

---

## VoiceChannelProvider

**File:** `lib/src/core/providers/voice_channel_provider.dart`
**Provider:** `voiceChannelProvider` — `NotifierProvider<VoiceChannelNotifier, VoiceChannelState>`

Per-peer link health is published to `vcLinkHealthProvider` (keyed by DEVICE
id) via `VoiceChannelService.onLinkHealth`; in a mesh one member's bad Wi-Fi is
that member's leg, never a channel-wide alarm. **Known gap:** the chip is only
rendered on video tiles, so a camera-less voice channel shows nothing.

Manages multi-user voice channels within servers, including audio, camera video, and screen sharing. Coordinates with `VoiceChannelService` (the WebRTC audio/video service) and `ScreenShareService` (dedicated per-peer screen share PCs).

### State Shape: VoiceChannelState

All fields are immutable; updates go through `copyWith()`.

| Field | Type | Default | Purpose |
|---|---|---|---|
| `participants` | `Map<String, Map<String, Set<String>>>` | `{}` | server_id -> channel_id -> Set<peer_id>. Global participant roster across all voice channels. |
| `currentServerId` | `String?` | `null` | Server the local user is currently in. |
| `currentChannelId` | `String?` | `null` | Voice channel the local user is currently in. |
| `isMuted` | `bool` | `false` | Local mic muted. |
| `isDeafened` | `bool` | `false` | Local deafened (muted + no audio output). |
| `peerAudioStates` | `Map<String, PeerAudioState>` | `{}` | Remote peer mute/deafen state, keyed by peer_id. |
| (speaking) | — | — | MOVED (2026-07): REMOTE speaking peers live in `vcSpeakingProvider` (`speaking_provider.dart`, Set<String> with setEquals guard) so 1-4Hz VAD flips don't rebuild every voiceChannelProvider watcher; OUR OWN speaking is `vcLocalSpeakingProvider` (bool) — the set is DEVICE-id keyed and self tests silently missed (issue #37). Both reset alongside `clearCurrent`. |
| `peerVolumes` | `Map<String, double>` | `{}` | Per-peer volume overrides, 0.0-2.0 range (default 1.0). |
| `voiceMode` | `String` | `'mesh'` | Current topology: `"mesh"` (direct PCs to all) or `"gossip"` (PCs to neighbors only). |
| `gossipNeighbors` | `Set<String>` | `{}` | Peer IDs of gossip neighbors (gossip mode only). |
| `joinedAt` | `DateTime?` | `null` | When the local user joined the current channel. |
| `isScreenSharing` | `bool` | `false` | Whether local user is sharing their screen. |
| `screenShareLabel` | `String?` | `null` | Quality label for local screen share (e.g. `"1080p60"`, `"4K30"`); a phone share dropped to 30 mid-share changes it and re-sends `screen_state`. |
| `peerScreenSharing` | `Map<String, bool>` | `{}` | Remote peers currently sharing (peer_id -> true). |
| `peerScreenShareLabels` | `Map<String, String>` | `{}` | Quality labels for remote screen shares (peer_id -> label). |
| `focusedScreenSharePeerId` | `String?` | `null` | Which sharer is displayed full-bleed. |
| `focusedSourceType` | `String` | `'screen'` | Focused source in mixed mode: `'screen'` or `'camera'`. |
| `isCameraOn` | `bool` | `false` | Whether local camera is on. |
| `peerCameraOn` | `Map<String, bool>` | `{}` | Remote peers with camera on (peer_id -> true). |

**Computed getters on VoiceChannelState:**
- `getParticipants(serverId, channelId)` -- returns `Set<String>` of peer IDs in a specific channel.
- `selfParticipantId(serverId, channelId, master:, device:)` -- returns the entry in that set that is US, **in the id form the set uses**, or null when we are genuinely not in the channel. The set is keyed by ROUTABLE DEVICE ids and a fresh install always has device != master, so a bare `participants.contains(masterId)` is ALWAYS false while sitting in the channel. Panes that read that as "self missing" and inserted the master on top of the device entry rendered the local user TWICE (mobile VC "You" x2; the conference roster additionally showed a Kick button next to yourself). Ask this instead of hand-comparing ids, and key every downstream compare (isMe / isSelf / muted / deafened / speaking / canKick) off its return value. Locked by `test/vc_self_participant_test.dart`.
- `isInVoiceChannel` -- true if `currentChannelId != null`.
- `getPeerAudioState(peerId)` -- returns `PeerAudioState` (defaults to unmuted/undeafened).
- (speaking checks: remote `ref.watch(vcSpeakingProvider.select((s) => s.contains(peerId)))`, self `ref.watch(vcLocalSpeakingProvider)` — no longer on VoiceChannelState. NEVER membership-test the set for ourselves.)
- `getPeerVolume(peerId)` -- returns saved volume or 1.0.
- `isScreenShareActive` -- true if any local or remote screen share is active.
- `isCameraActive` -- true if any local or remote camera is active.

**`copyWith()` special flags:**
- `clearCurrent: true` -- resets all current-channel fields to defaults (used on leave).
- `clearScreenShareLabel: true` -- sets `screenShareLabel` to null.
- `clearFocusedSharer: true` -- sets `focusedScreenSharePeerId` to null.

### Helper Class: PeerAudioState

Simple value class with `isMuted` and `isDeafened` bools.

### Notifier Internal State

The `VoiceChannelNotifier` holds significant mutable state beyond the immutable `VoiceChannelState`:

- `_service` (`VoiceChannelService?`) -- the WebRTC audio/video service, created on join, destroyed on leave.
- `_outgoingScreenShares` (`Map<String, ScreenShareService>`) -- one `ScreenShareService` per peer we send our screen share to.
- `_incomingScreenShares` (`Map<String, ScreenShareService>`) -- one `ScreenShareService` per peer sharing their screen to us.
- `_earlyScreenIce` (`Map<String, List<Map<String, dynamic>>>`) -- ICE candidates that arrived before the corresponding `ScreenShareService` was created. Keyed by `"incoming:peerId"` or `"outgoing:peerId"`.
- `_screenCaptureStream` (`MediaStream?`) -- shared screen capture stream, captured once and reused across all outgoing PCs.
- `_localScreenPreviewRenderer` (`RTCVideoRenderer?`) -- local self-preview of screen share.
- `_screenShareMaxWidth` / `_screenShareMaxHeight` -- resolution of the current screen capture.
- `_screenTrackPoller` (`Timer?`) -- polls every 2s to detect window close (track muted = stopped).
- `_leaving` (`bool`) -- guard against concurrent `leaveChannel()` calls.
- `_stoppingScreenShare` (`bool`) -- guard against concurrent `stopScreenShare()` calls.
- `preVcChannelId` (`String?`) -- the text channel selected before joining VC, restored on leave.
- `_localCameraRenderer` (`RTCVideoRenderer?`) -- self-view for camera.
- `_remoteCameraRenderers` (`Map<String, RTCVideoRenderer>`) -- remote camera renderers, managed by the service's `onRemoteVideoChanged` callback.

### Public API: Renderer Access

- `VoiceChannelNotifier.service` -- exposes the `VoiceChannelService` instance (or null).
- `VoiceChannelNotifier.getScreenShareRenderer(peerId)` -- returns the `RTCVideoRenderer` for an incoming screen share from a specific peer (from `_incomingScreenShares[peerId].remoteRenderer`).
- `VoiceChannelNotifier.localScreenShareRenderer` -- returns local screen preview renderer (works even when alone in channel).
- `VoiceChannelNotifier.getCameraRenderer(peerId)` -- returns camera renderer for a peer; if `peerId` equals local peer, returns `_localCameraRenderer`, otherwise `_remoteCameraRenderers[peerId]`.

### Methods: Join/Leave Lifecycle

**`joinChannel(serverId, channelId)`**
1. Blocks if local user is in a 1:1 call (`callProvider.status != idle`).
1b. Blocks with a toast when the relay refuses the server or meeting (`serverRelayDeniedProvider`, 0.14; `voice_room_switch.dart` does the same before it asks to leave the room we are in, so a refused target keeps the current room).
2. Runs in `_oneSwitch`, after every change of room asked for before it; a newer click or leave drops it (`_seatWish`). If already in a voice channel, leaves it first (`_leaveRoom`) and carries the mute and the deafen along (`CarriedMic`, #109); the session (relay flag, call audio, OS call, a phone's loudspeaker or earpiece) goes on through it (`changingRoom`, `rules_media_calls`).
3. Sends `voiceChannelJoin` FFI to Rust.
4. Does NOT update state here -- waits for the local join event to call `onLocalJoined`.

**`onLocalJoined(serverId, channelId)`**
Called by event_provider after the Rust event arrives. This is the real initialization:
0. **Takes a join generation** (`final gen = ++_joinGen;`). Everything below is awaited, and the user can leave or hop channels straight through it — `_joinSuperseded(gen, svc)` is re-checked before `startAudio`, after it, and between per-peer dials, returning early when this run no longer owns the call. Both `leaveChannel()` and `_teardownCall()` bump `_joinGen`. See memory `feedback_voice_join_generation_guard`.
1. Updates state with `currentServerId`, `currentChannelId`, the carried mute and deafen (`micOnLanding`; open on a fresh join), `joinedAt: DateTime.now()`, and `isSilent` when the room is the server's AFK room. A silent room ends here: no service, `CallAudioHold` released. The rest is `_openMedia`, which `_wakeRoom` runs again when the room stops being the AFK room.
2. Creates `VoiceChannelService` with local peer ID and ICE config, and configures it through a LOCAL `svc` handle — never `_service!`, which a leave landing between two awaits nulls (the 0.8.5 "Null check operator used on a null value" crash).
3. Loads device preferences from `audioInputDeviceProvider`, `audioOutputDeviceProvider`, `cameraDeviceProvider`.
4. Loads audio quality preset (bitrate, stereo) from `audioQualityProvider`.
5. Loads the voice chain from `voiceChainSettingsProvider` (chain v2, one JSON value, see "Voice chain settings" below) into `svc.voiceChain`, and `ref.listen`s it for live mid-session updates (the service sends `toNativeJson()` through `Helper.setVoiceChain`).
6. Wires service callbacks:
   - `onSpeakingChanged(Set<String> remotePeers, bool localSpeaking)` -- writes `vcSpeakingProvider` + `vcLocalSpeakingProvider` (NOT state — see speaking_provider.dart).
   - `onPeerConnected` -- when an audio PC connects, sends screen share offer if local is sharing (deferred send to ensure MLS is ready).
   - `onRemoteVideoChanged` -- manages `_remoteCameraRenderers` map and updates `peerCameraOn` state.
6. Calls `_service.startAudio(serverId, channelId)`, then `_keyRoom()` before the first dial.
7. Iterates existing participants in the channel and calls `_service.onPeerJoinedMyChannel(peerId)` for each.

**`leaveChannel()`**
Guarded by `_leaving` flag. Order matters:
1. Captures server/channel IDs before any state changes.
2. Sends `voiceChannelLeave` FFI to Rust FIRST (ensures server knows even if cleanup fails).
3. Best-effort cleanup via `_teardownCall()` (shared with the forced-leave path): disposes local camera renderer, disposes all remote camera renderers, `_cleanupAllScreenShares()`, stops screen-audio, `_service.closeAll()`, nullifies service.
4. Resets `_leaving` flag.

**`_teardownCall()`** — extracted shared media teardown (renderers, screen share/audio, `_service.closeAll()`). Idempotent. Called by `leaveChannel()` AND by `onLocalLeft()` when the leave was server-forced.

**`onLocalLeft()`**
Called by event_provider on the `VoiceChannelLeft` event for the local peer. Two cases: (1) the USER pressed leave → `leaveChannel()` already ran teardown and nulled `_service`; or (2) Rust FORCED us out (lost channel visibility / demoted / kicked) by emitting `VoiceChannelLeft` directly — `_service` is still live and the call still running, so `onLocalLeft` runs `_teardownCall()` to actually hang up. Detects the forced case by `_service != null`. Then resets `_leaving`, restores mobile audio route, `copyWith(clearCurrent: true)`.

### Methods: Peer Events

**`onPeerJoined(serverId, channelId, peerId)`** -- adds peer to `participants` map. Called for all voice channel join events globally.

**`onPeerLeft(serverId, channelId, peerId)`** -- removes peer from `participants` map, cleans up their audio state.

**`onRemotePeerJoined(peerId)`** -- called when a remote peer joins the local user's current channel. Calls `_service.onPeerJoinedMyChannel(peerId)`. If local is screen sharing, sends `screen_state` signal to the new peer (actual `screen_offer` is deferred to `onPeerConnected` callback). If local camera is on, sends `camera_state` signal.

**`onRemotePeerLeft(peerId, {bool inOurChannel = true})`** -- calls `_service.onPeerLeftMyChannel(peerId)`, cleans up peer's screen share and camera state. `inOurChannel` is computed by the CALLER (`event_provider`, comparing the event's server/channel against `currentServerId`/`currentChannelId`) because `VoiceChannelLeft` also fires for peers leaving OTHER channels of a server we can see: the teardown is a harmless no-op for a peer we were never connected to, but the leave cue must not fire for a channel we are not in.

**`onPeerDisconnected(peerId)`** -- removes peer from ALL voice channels (complete disconnect). Tears down WebRTC connection, screen share, and camera for that peer.

### Methods: Audio Controls

**`toggleMute()`** / **`toggleDeafen()`** -- one model (`MuteDeafen`, #154 Nov 24): deafen mutes the mic, Unmute while deafened also undeafens, undeafen gives back the mic from before the deafen (`_mutedBeforeDeafen`). Between two rooms the press goes to the carried mic (`_pressMic`, #109). Otherwise both go through `_setMic`: state, the tx gate (`_service.setMuted`), `_service.setDeafened` + `ShareAudioLevel.setDeafened` only when deafen changed (fire-and-forget, own `.catchError`), then the audio state broadcast.


**`setPeerVolume(peerId, volume)`** -- stores in `peerVolumes` map, calls `_service.setRemoteVolume()` (receiver-keyed, HOL-SEC-190; only recorded while deafened).

**`_broadcastAudioState()`** -- sends `audio_state` signal (JSON with `muted` and `deafened`) to every peer in the current channel via `voiceChannelSendSignal` FFI.

**`_onRemoteAudioState(peerId, payload)`** -- parses incoming `audio_state` signal, updates `peerAudioStates` map.

### Methods: Camera

**`toggleCamera()`**
- ON: calls `_service.startCamera()`, creates local renderer, updates state, broadcasts `camera_state(enabled: true)`.
- OFF: calls `_service.stopCamera()`, disposes local renderer, updates state, broadcasts `camera_state(enabled: false)`.

**`_broadcastCameraState(enabled)`** -- sends `camera_state` signal to all peers.

**`_handleCameraState(peerId, payload)`** -- incoming handler. On enable, adds to `peerCameraOn`. On disable, removes from `peerCameraOn` but does NOT dispose the renderer (kept alive for transceiver reuse when peer re-enables).

**`_cleanupPeerCamera(peerId)`** -- removes renderer from `_remoteCameraRenderers`, disposes it, removes from `peerCameraOn`.

### Methods: Screen Sharing

**`startScreenShare(sourceId, width, height, fps, {shareAudio})`**
1. Guards: must be in voice channel, not leaving, not already sharing, not sharing in DM call, no start already at its picker (`_shareStarting`).
1b. Mints `_shareSessionId` (HOL-SEC-195, 0.14). Everything the start opens stays local until its last await; `_shareStartLost(session)` (a stop, leave, kick, channel delete or newer start took the session) closes the capture and preview and returns. A stop during the picker cancels the start; a join into another room ends any share left over first. On a Windows entire-screen share with audio the voice redirect arms here (`_armVoiceRedirect(session)`, one arm at a time).
2. Captures screen via `navigator.mediaDevices.getDisplayMedia()`.
3. Creates local preview renderer tied to capture stream.
4. Builds quality label from resolution map (360p/480p/720p/1080p/1440p/4K + fps).
5. Sets state: `isScreenSharing: true`, `screenShareLabel`, auto-focuses self.
6. Iterates all channel participants, calls `_sendScreenShareToPeer(peerId)` for each.
7. Broadcasts `screen_state(enabled: true)` to all peers.
8. Starts track poller (2s interval, detects window close via `track.muted`; on Windows/Linux the plugin's `desktopCaptureEnded` event sets it when the shared window closes, #165).

**`stopScreenShare()`**
Guarded by `_stoppingScreenShare` flag:
1. Cancels track poller.
2. Closes all outgoing `ScreenShareService` instances.
3. Disposes local preview renderer.
4. Stops and disposes capture stream.
5. Broadcasts `screen_state(enabled: false)`.
6. Updates focus: if local was focused, picks next remote sharer or clears focus.

**`_sendScreenShareToPeer(peerId)`**
Creates an outgoing `ScreenShareService` for one peer:
1. Creates service with ICE config.
2. Wires `onIceCandidate` to send `screen_ice` signals with `role: 'outgoing'`.
3. Calls `service.createOfferFromStream(_screenCaptureStream)` with resolution limits.
4. Enables SFrame E2EE on the outgoing PC using the voice channel's `FrameCryptorService`.
5. Flushes any early ICE candidates from `_earlyScreenIce`.
6. Sends `screen_offer` signal with SDP.

**`_handleScreenOffer(peerId, payload, serverId, channelId)`**
Incoming screen share offer handler:
1. Marks peer as sharing and auto-focuses if no one is focused.
2. Closes existing incoming service for this peer if any.
3. Creates incoming `ScreenShareService`.
4. Wires `onIceCandidate` (role: 'incoming') and `onRemoteTrackReady` (triggers state rebuild for UI).
5. Calls `service.handleOffer(sdp)` to generate answer.
6. Enables SFrame E2EE on the incoming PC.
7. Flushes early ICE candidates.
8. Sends `screen_answer` signal.

**`_handleScreenAnswer(peerId, payload)`** -- routes answer SDP to the outgoing service for that peer.

**`_handleScreenIce(peerId, payload)`** -- routes ICE candidates based on `role` field. `role: 'incoming'` routes to outgoing service (their incoming = our outgoing) and vice versa. If the service doesn't exist yet, queues to `_earlyScreenIce`.

**`_handleScreenState(peerId, payload)`** -- handles `screen_state` signal. On enable: adds to `peerScreenSharing` and stores the quality label (a badge only, never focus, #38). On disable: removes from maps and runs `_endWatchOfShare(peerId)`: OUR watch of their share ends (incoming leg, its decryptors, timers, ladder counters, forwarding offer), and NOTHING about our share to them, since they may still watch or forward it. It used to run the whole-peer `_cleanupPeerScreenShare`, which, whenever they stopped their own share, closed our direct leg to them, dropped them from `_watchers` and took them off our forwarder branch (`fwd_stream_auth` remove, so the forwarder stopped serving them): our share froze on their screen until their leg timed out and re-watched, about 16 s in the reporter's log (#194, `test/vc_share_stop_keeps_watch_test.dart`). Focus moves via `_nextShareFocus`: the next share we watch, else our own, else everyone (our own first would close a full screen another watched share could fill).

**`_broadcastScreenState(enabled)`** -- sends `screen_state` to all peers with optional quality label.

**`_cleanupPeerScreenShare(peerId)`** -- the peer LEFT (peer-left paths only): closes both incoming and outgoing `ScreenShareService` for a peer, its watch of ours, branches it was in or headed, updates `peerScreenSharing` map, switches focus if needed. Never for a share that merely ended (that is `_endWatchOfShare`).

**`_cleanupAllScreenShares()`** -- closes all outgoing and incoming services, disposes preview renderer, stops capture stream, clears early ICE queue, resets screen share state.

**`_releaseWatch(origin)`** (#194) -- the ONE release of a watch, shared by `stopWatchingScreenShare` (which adds focus and the `screen_watch{want:false}`, sent before the close is awaited) and `_endWatchOfShare`: timers and counters, early ICE, self-attach retry, the forwarder assignment (`fwd_detach`, room release), the incoming leg; its receiver drop is queued BEFORE the close's await. **Mixed rooms with 0.15.0** (which drops both directions): `_shareMarks` (from direct offers and answers, `s=hollow-share-sframe1`), `_reofferAfterOldDrop(viewer)`, `_rewatchShare(origin)` (3 per share, focus kept), both after `oldPeerDropSettle`. `_onShareCryptorState`: share cryptors stay off the MLS heal ladder; a decryptor failing past `shareDecryptGrace` re-watches.

**`_dropShareSenders(peerId)` / `_dropShareReceivers(peerId)`** (#194) -- `frameCryptor.disableSendersFor` / `disableReceiversFor('screen:$peerId')`; called at EVERY share-service close/replace path, BY DIRECTION: a leg we send (direct, ingest, forwarder-bound) drops senders, a leg that brings a share to us drops receivers. Both legs between two people sharing to each other carry the SAME name (`screen:<peer>`, kind `screen_video`; sender and receiver maps are separate), so the old both-ways `_dropShareCryptors` on stopping our share took the decryptor of the share we still watched (frozen), and an unwatch took the encryptor of our share to them. enableFor* is idempotent per (participant, kind): without the drop a RESTARTED share keeps cryptors bound to the dead PC and the new tracks go untransformed. `_dropShareCryptors` (both) is only for the all-shares cleanup.

**`setFocusedScreenShare(peerId)`** -- sets which sharer is displayed full-bleed.

**`setFocusedSource(peerId, sourceType)`** -- sets focused peer and source type (for mixed screen+camera mode).

### Methods: MLS/Gossip

**`onEpochChanged(serverId, epoch, sframeKey, {channelId})`** -- called when an MLS epoch rotates (`NetworkEvent_MlsEpochChanged`). `channelId == null` = the server-wide group key (non-restricted voice channels); `channelId != null` = a restricted channel's per-channel MLS SUBGROUP key. Caches every key in `_sframeKeys` keyed by `_sframeCacheKey(serverId, channelId)`, then calls `_keyRoom()`, and `_sealShareLegs()` puts cryptors on share PCs that started before the FIRST key.

**`_keyRoom({force})`** -- the ONE place a key reaches a room's service (join, epoch change, heal step 1, access change). The event never decides which key: `_roomHasOwnGroup(serverId, channelId)` asks the node by SERVER ID (`ChannelListNotifier.fetchChannels`, the live state) and the newest cached key of that group goes on. A restricted room takes ONLY its subgroup key; a room that cannot be looked up, or is not in its server's list, counts as restricted; a `conf:` id is one group and asks nothing. Never read `channelListProvider` here: it holds the server ON SCREEN, so until HOL-SEC-316 someone seated in a restricted room who looked at another server or a DM was re-keyed onto the server-wide key. One pass at a time per service (`_RoomKeying`): a call meanwhile makes the running pass look again, so an answer from before a restriction never lands after it, and a lookup that hangs holds no later room. A key that fails to go on is logged, never thrown (a join still dials, a newer key still lands). `missing` = the newest key of the room's own group is not on the service, for want of one or because it failed; the keyless watchdog then runs (again) even though the service is still on an earlier key.

**`onServerAccessChanged(serverId)`** -- from `event_provider._rekeyVoiceRoom` (server updated, role changed, sync completed): a room that became restricted while we sit in it moves to its subgroup key as soon as we hold it (until then it stays on the key everyone in it runs, and asks the node), one opened to everyone moves to the server key (no epoch event announces that; its old subgroup key is forgotten).

**SFrame heal ladder (0.8.6, issue #27)** -- `svc.onSframeCryptorState → _onSframeCryptorState`: failure states (MissingKey/DecryptionFailed/EncryptionFailed/InternalError) tracked per `'peer|kind|rx/tx'` in `_sframeFailures`; a 2s `_sframeHealTimer` advances a per-peer ladder once a failure persists ≥2s: **step 1** re-apply cached key + `svc.rebindReceiversFor(peer)`; **step 2** (+4s) `network_api.voiceSframeHeal(escalate:false)` → Rust re-exports + re-emits the current MLS key (or bootstraps if the group is missing/inactive); **step 3** (+8s, 60s global cooldown, max 2 escalations per peer per session — `_sframeEscalations`) `escalate:true` → MLS re-bootstrap (non-authority drops its group + KeyPackage→owner/coordinator; authority removes+re-adds the failing peer's leaves). While escalation is on cooldown the ladder keeps cycling step 2 (this is also what re-keys US after the authority evicted+re-added our leaf). After 2 failed escalations the peer is marked unhealable (step 4, log once) — an old client that never encrypts must not put the server MLS group through surgery forever. Ok/KeyRatcheted clears the peer's tracking (+escalation budget); state resets on `_teardownCall` and per-peer on `onRemotePeerLeft`. DM calls: heal-lite in `voice_service` (self-rebind + `onSframeHealNeeded` → CallNotifier re-applies the static call key from `state.sframeKey`, 5s throttle). Full story: memory `project_sframe_heal_ladder`.

**Keyless watchdog (2026-08-05, issue #47→#27):** the ladder above only arms from CRYPTOR-state callbacks — with ZERO SFrame keys no cryptors exist, so a node that lost its MLS groups (e.g. post-profile-switch mnemonic recovery) sat keyless and audibly garbled forever. `_armSframeKeylessWatchdog()` on VC join ticks every 5 s while `frameCryptor?.isEnabled != true` or the room's own key is missing (`_RoomKeying.missing`), nudging `voiceSframeHeal(peerId:'', escalate:false)` (Rust's group-less branch re-requests the MLS bootstrap, rate-limited by `MLS_BOOTSTRAP_TIMEOUT`); stops on the room's own key, on leave, or after ~2 min with no key at all, from where the silent voices ask (`_onVoiceKeyless`). A service still on an EARLIER key while its own is missing asks on at twice a minute: every voice there has its decryptor, so none of them would. See memory `project_issue47_sframe_keystore_fix`.

**Voice eviction on lost visibility** (`event_provider._evictVoiceIfInvisible`, called from `_refreshServerState`): on a role/visibility change, if the user is in a voice channel on that server they can no longer see (Rust's `meCanSee`, read by server id with `fetchChannels` on a 150/600/1400ms ramp; until Dec 2026 it peeked at `serverChannelsProvider`, which nothing keeps loaded while another server is on screen, so it never fired there), it calls `voiceChannelProvider.leaveChannel()` — the real hangup. Belt-and-suspenders alongside the Rust `auto_leave_invisible_voice_channels`.

**`onModeChanged(serverId, channelId, mode, gossipNeighbors)`**
Handles voice topology changes:
- **mesh -> gossip:** Closes audio PCs to non-neighbor peers, ensures PCs to all gossip neighbors. Sets `_service.gossipMode = true`.
- **gossip -> mesh:** Reconnects to all participants. Sets `_service.gossipMode = false`.
- **gossip neighbor update (same mode):** Closes PCs to removed neighbors, connects to new ones.
- Gossip mode only starts at 17 participants (0.14): a channel is a full mesh up to 16, the voice leg cap plus us, because gossip forwards no voices yet (`gossipForwardingEnabled = false`). Wiki `services_voice_webrtc`, "Gossip Mode".

**Leaving a room the server can no longer carry (0.14):**
- Relay refusal: `event_provider.leaveRefusedVoice(ref, serverId)` runs when the relay starts refusing a server or meeting. A voice channel there is left through `leaveChannel()`; a meeting through `conferenceProvider.leaveRefusedMeeting(confId)` at any stage (seated, stepped out, waiting, joining; a host ends it), never a bare `leaveChannel`. A toast says why. A phone stays out of a refused server's voice room.
- Age gate: `event_provider._onAgeGateChanged` leaves a voice room in a server the gate now hides on this phone (`leaveChannel()`, toast "This server was marked NSFW and is hidden on this device."). Meetings are no listed server, so the gate never hides one.

### Signal Dispatch: handleSignal()

The `handleSignal(peerId, signalType, payload, serverId, channelId)` method is the main entry point for all incoming voice channel signals:
- `audio_state` -- dispatched to `_onRemoteAudioState()`.
- `camera_state` -- dispatched to `_handleCameraState()`.
- `screen_offer` -- dispatched to `_handleScreenOffer()`.
- `screen_answer` -- dispatched to `_handleScreenAnswer()`.
- `screen_ice` -- dispatched to `_handleScreenIce()`.
- `screen_state` -- dispatched to `_handleScreenState()`.
- All other signals (SDP offer/answer, ICE for audio) -- forwarded to `_service.handleSignal()`.

### SFrame E2EE on Screen Share

`_enableSframeOnScreenSharePc(pc, frameCryptor, peerId, {isSender})` -- enables SFrame encryption/decryption on a screen share `RTCPeerConnection`. For senders, iterates `pc.getSenders()` and calls `frameCryptor.enableForSender()` with kind `'screen_video'` or `'screen_audio'`. For receivers, iterates `pc.getReceivers()` and calls `frameCryptor.enableForReceiver()`. Both lists pass `cryptorTargets` first (`frame_cryptor_service.dart`: only those with a track, one per native id): Windows lists a trackless sender beside the screen's, and native crashes making a cryptor on it. Every VC share leg (direct both ways, forwarder ingest, the epoch and heal re-enables) goes through here. Uses the voice channel's existing `FrameCryptorService` instance from the audio service.

### Sound Cues (issue #55)

Every cue goes through `SoundService.instance.play(..., duringCall: true)` (see `services_media_storage.md` for the service and the iOS drop). Hook sites:

| Where | Sound |
|---|---|
| `onLocalJoined` (after state is written) | `joinVoice`, you are in |
| `onRemotePeerJoined` | `joinVoice`, somebody walked into the channel you are sitting in |
| `onRemotePeerLeft` (only when `inOurChannel` and we are in a channel) | `leaveVoice` |
| `onLocalLeft` (only when `isInVoiceChannel`) | `leaveVoice`, covering the user-initiated leave AND the server-forced one, which is exactly when an audible cue earns its keep |
| `toggleMute` / `toggleDeafen` | `toggle` |
| `toggleCamera` | `toggle`, AFTER `startCamera()` succeeds on the ON path (a camera that failed to open must not sound like it turned on) and next to the state write on the OFF path |
| `startScreenShare` | `joinStream`, past every early return and the capture itself, so it only fires once the share is genuinely live |
| `stopScreenShare` | `leaveStream`, after the `isScreenSharing`/`_stoppingScreenShare` guard |
| `_handleScreenState` (a peer's share) | `joinStream` / `leaveStream` |

**Two rules the hook sites encode, worth keeping when you add a cue:**

1. **Edges only.** `_handleScreenState` compares against `peerScreenSharing[peerId]` before playing, because a late joiner gets a catch-up `screen_state` re-announcing a share that was already up, and that must not sound like a new one. `toggleCamera` sounds only on a real flip.
2. **Deafened suppresses channel chatter, not your own clicks.** The remote join/leave and remote screen-share cues are gated on `!state.isDeafened`; `toggleMute` / `toggleDeafen` / `toggleCamera` are NOT, otherwise un-deafening feels like a dead button.

---

## CallProvider

**File:** `lib/src/core/providers/call_provider.dart`
**Provider:** `callProvider` -- `NotifierProvider<CallNotifier, CallState>`

Manages 1:1 DM calls (audio and video) with a single remote peer. Uses `VoiceService` for the audio/video WebRTC connection and `ScreenShareService` for screen sharing (separate PCs).

**Network trouble never ends a call by itself (2026-08-27).** `onTransportState`
feeds a `LinkWatchdog`, which holds the call open, rebuilds the media session
when needed, and reaches a hangup through exactly one door
(`_endCallForLinkLoss`, called only from the watchdog's `onGiveUp`). Relay
`PeerDisconnected` no longer ends a call: it corroborates, shortening the window
only when the media link is ALSO lapsing. Health is published to
`callLinkHealthProvider`, deliberately NOT to `CallState` — a lapse leaves the
call `active`, which is the whole point, and 46 `status == CallStatus.active`
guards would otherwise need auditing. Full mechanics: wiki
`services_voice_webrtc.md` "Link resilience".

### State Shape: CallState

| Field | Type | Default | Purpose |
|---|---|---|---|
| `status` | `CallStatus` | `idle` | State machine: `idle`, `ringing`, `connecting`, `active`. |
| `peerId` | `String?` | `null` | Remote peer's ID. |
| `callId` | `String?` | `null` | Unique call identifier (16-byte random hex). |
| `direction` | `CallDirection?` | `null` | `outgoing` or `incoming`. |
| `isMuted` | `bool` | `false` | Local mic muted. |
| `startedAt` | `DateTime?` | `null` | When call became active (for duration display). |
| `isVideoEnabled` | `bool` | `false` | Local camera on. |
| `remoteVideoEnabled` | `bool` | `false` | Remote peer's camera on. Set ONLY by `_handleVideoState`, never by `onRemoteVideoTrack`. |
| `remoteVideoTrackSeq` | `int` | `0` | Bumped when a remote video renderer becomes ready (and by `_handleVideoState`'s timed re-pokes). The renderer lives OUTSIDE this state on VoiceService — without the bump the UI never rebuilds when the track arrives after the `video_state` signal and the remote camera stays invisible. |
| `isVideoCall` | `bool` | `false` | Whether this was initiated as a video call. |
| (speaking) | — | — | MOVED (2026-07): local/remote speaking live in `callSpeakingProvider` (`speaking_provider.dart`, record of 2 bools) — VAD flips no longer rebuild every callProvider watcher. |
| `isRemoteSpeaking` | `bool` | `false` | Remote peer VAD — updated every 200ms from `VoiceService`. |
| `isScreenSharing` | `bool` | `false` | Local is sharing screen. |
| `remoteScreenSharing` | `bool` | `false` | Remote is sharing screen. |
| `sframeKey` | `String` | `''` | Hex-encoded 32-byte SFrame key for E2EE. |
| `screenShareLabel` | `String?` | `null` | Local screen share quality label. |
| `remoteScreenShareLabel` | `String?` | `null` | Remote screen share quality label. |

**Static constant:** `CallState.idle` -- the default idle state.

### Enums

- `CallStatus` -- `idle`, `ringing`, `connecting`, `active`
- `CallDirection` -- `outgoing`, `incoming`

### Notifier Internal State

- `_voiceService` (`VoiceService?`) -- lazily created via the `_service` getter. The getter also keeps ICE config and device preferences up to date on every access.
- `_ringTimer` (`Timer?`) -- 30-second ring timeout (both outgoing and incoming).
- `_statsTimer` (`Timer?`) -- 5-second post-connect stats dump timer.
- `_renegotiationInProgress` (`bool`) -- guards against concurrent SDP renegotiations (security hardening, Phase 6.25).
- `_outgoingScreenShare` (`ScreenShareService?`) -- outgoing screen share PC (local sharing to remote).
- `_incomingScreenShare` (`ScreenShareService?`) -- incoming screen share PC (remote sharing to local).

### Public API: Renderer Access

- `CallNotifier.screenShareRenderer` -- returns `_incomingScreenShare?.remoteRenderer`.
- `CallNotifier.localScreenShareRenderer` -- returns `_outgoingScreenShare?.localRenderer`.
- `CallNotifier.voiceService` -- exposes the `VoiceService` for UI renderer access.

### Service Initialization

The `_service` getter lazily creates `VoiceService` with `localPeerId` and `iceConfig`, then wires callbacks:
- `onConnected(peerId)` -- transitions state from `connecting` to `active`, sets `startedAt`, schedules stats dump, starts VAD (`_voiceService.startVad()`), wires `onSpeakingChanged` callback. For video calls: auto-enables camera after 300ms delay (proven mid-call addTrack/renegotiate path).
- `onDisconnected(peerId)` -- sends `end` signal, calls `_cleanup()`.
- `onRemoteVideoTrack(peerId)` -- prepares the renderer but does NOT set `remoteVideoEnabled`. On mobile, SDP negotiation creates video transceivers even for audio-only calls, triggering this callback spuriously. `remoteVideoEnabled` is set exclusively by `_handleVideoState` (explicit `video_state` signal).
- `onSpeakingChanged(local, remote)` -- writes `callSpeakingProvider` (no status gate; stopVad's (false,false) resets it).

`_ensureDevicePreferences()` -- awaits async device preference providers before starting media. Called before `createOffer` and `handleOffer` to ensure correct device selection.

### Methods: Call Actions

**`startCall(peerId, {withVideo})`**
1. Guards: must be idle.
2. Generates random call ID (16-byte hex) and SFrame key (32-byte secure random hex).
3. Sets state to `ringing` / `outgoing`. Does NOT preset `isVideoEnabled` (camera activates post-connect).
4. Sends `invite` signal with JSON `{call_id, video, sframe_key}`.
5. Starts 30-second ring timeout timer.

**`acceptCall()`**
1. Guards: must be `ringing` + `incoming`.
2. Cancels ring timer.
3. Transitions to `connecting`.
4. Sends `accept` signal with JSON `{call_id, sframe_key}`.

**`rejectCall()`**
1. Guards: must be `ringing` + `incoming`.
2. Sends `reject` signal, calls `_cleanup()`.

**`endCall()`**
1. Sends `end` signal.
2. Closes both screen share services.
3. Calls `_service.endCall()` and `_cleanup()`.

**One teardown per call (`_endOnce(cause, teardown)`).** Every end path (our hang-up and decline, both ring timeouts, the peer's end, reject, busy, answered elsewhere, a sibling's call, link loss, the peer leaving before connect, a lost call being replaced) runs inside it. The first sets `_endCause` and `_ending`; one arriving while `_ending` is set (both sides hanging up at once) only awaits it, so `endCall`/`_cleanup` run once and the first cause stays (our hang-up keeps `localHangup`: the call line says cancelled, no lost-call linger, no busy toast). `_ending` clears in a `finally` once the state is idle. An `end` naming `_pendingLostInvite` is checked BEFORE the guard, so it still cancels the waiting invite. `test/call_end_cause_test.dart` group "an end crossing a teardown already under way".

**`toggleMute()`** -- calls `_service.toggleMute()`, syncs `isMuted` from service.

**`toggleVideo()`**
1. Calls `_service.toggleVideo()`.
2. If state actually changed, sends `video_state` signal so remote UI updates.
3. Creates SDP renegotiation offer (guarded by `_renegotiationInProgress`; one that finds another under way waits for it, `_renegWhenSettled`) so remote WebRTC stack picks up the new track. Without renegotiation, `replaceTrack` alone is silently ignored by the receiver.

**`switchCamera()`** -- calls `_service.switchCamera()` (front/back camera swap) and writes the RETURNED facing into `CallState.isFrontCamera` (true = front; default true, reset on call end). VoiceChannelNotifier has the twin (`VoiceChannelState.isFrontCamera`, reset via clearCurrent; also synced from the service getter when the camera turns on). Mobile local previews use it as the mirror flag — mirror ONLY when front-facing (a mirrored back camera reads reversed); remote tiles never mirror. The in-place capturer swap keeps the same track/sender, so NO renegotiation and NO SFrame rebind. Flip buttons: VC route + DM call screen controls (conditional 7th button while the camera is on).

**`setRemoteVolume(volume)`** -- adjusts remote peer's audio volume.

### Methods: Screen Sharing

**`startScreenShare({sourceId, width, height, fps, shareAudio})`**
0. Same start guard as the voice channel, per call (HOL-SEC-195, 0.14): `_dmShareStarting` refuses a second picker, and a teardown counter bumped by every share teardown tells a start still at its picker that it lost the share.
1. Creates outgoing `ScreenShareService`.
2. Wires ICE candidates as `screen_ice` signals with `role: 'offerer'`.
3. Wires `onScreenShareEnded` to auto-stop.
4. Creates offer from source, enables SFrame E2EE.
5. Sends `screen_offer` and `screen_state(enabled: true)` signals.

**`stopScreenShare()`** -- closes outgoing service (a close that throws is logged, the capture still ends), forgets a watch that came meanwhile, sends `screen_state(enabled: false)`.

### Signal Dispatch: handleCallSignal()

Master dispatcher `handleCallSignal(peerId, signalType, payload)` routes by `signalType`:

| Signal | Handler | Direction |
|---|---|---|
| `invite` | `_handleInvite` | incoming |
| `accept` | `_handleAccept` | incoming |
| `reject` | `_handleReject` | incoming |
| `end` | `_handleEnd` | incoming |
| `busy` | `_handleBusy` | incoming |
| `sdp_offer` | `_handleSdpOffer` | incoming |
| `sdp_answer` | `_handleSdpAnswer` | incoming |
| `ice` | `_handleIce` | incoming |
| `video_state` | `_handleVideoState` | incoming |
| `screen_state` | `_handleScreenState` | incoming |
| `screen_offer` | `_handleScreenOffer` | incoming |
| `screen_answer` | `_handleScreenAnswer` | incoming |
| `screen_ice` | `_handleScreenIce` | incoming |

Until the call is accepted (and once it is being ended) only the types in `_beforeAccept` pass: invite, invite_busy, answered_elsewhere, accept, reject, end, busy, audio_state. Everything else, unknown types included, is dropped, since it could open the microphone or feed media (R-ME-21). `reject`, `busy`, `end` and `answered_elsewhere` all close the media before the state goes idle (`_endWithMedia`), and `_cleanup` drops the recording marks of the call's peer: their `recording_stop` comes behind their `end` and is not heard any more.

### Signal Handlers Detail

**`_handleInvite(peerId, payload)`**
- Parses JSON `{call_id, video, sframe_key}`.
- Routes through the pure `decideInviteAction()` (`core/call_invite_decision.dart`) → `glarePolite` / `glareImpolite` / `busy` / `ring`.
- **CRITICAL — glare is decided BEFORE the busy guard** (2026-08-26). `ringing` is not `idle`, so with busy first the glare branch was unreachable dead code and two people dialling at once busy-rejected each other. The ordering is pinned by `test/call_invite_decision_test.dart`.
- **Glare detection resolves identities:** an outgoing `state.peerId` is a MASTER (what `startCall` targets) while an inbound signal carries the sender's DEVICE, so the old raw `state.peerId == peerId` never matched a multi-device peer. Now `deviceLinkProvider.sameIdentity`.
- **Tiebreak is MASTER vs MASTER** (`identityOf` both sides): the two ends must compare the same pair of strings or both can elect themselves polite. Contrast the VC mesh (DEVICE vs DEVICE) — the invariant is the pairing, not which kind of id.
- **Polite side takes THEIR sframe key**, falling through to the ordinary incoming path. The caller always encrypts with the key it generated in `startCall` (`_handleAccept` never reads the one `acceptCall` echoes back), so preserving ours left the two ends on different keys. Matches WHITEPAPER §6.1. It also stops the ringback and sends `end` for the abandoned invite.
- `Busy, rejecting` logs via `_callLog` (release-visible), not `debugPrint`.
- Sets state to `ringing` / `incoming`, begins the `[CALL-SETUP]` trace, starts the 30-second auto-reject timer.

See memory `feedback_call_glare_before_busy`.

**`_handleAccept(peerId, payload)`**
- Only processes if `ringing` + `outgoing` + matching `callId`.
- Transitions to `connecting`.
- Awaits device preferences.
- Creates audio-only offer (video added post-connect via renegotiation).
- Enables SFrame E2EE using the key generated in `startCall()`, then zeroes the key bytes.
- Sends `sdp_offer`.

**`_handleReject(peerId, payload)` / `_handleEnd(peerId, payload)`** -- tear down on matching `callId` (`_cleanup()`; `_handleEnd` also closes screen-share PCs + `_service.endCall()`).

**`_handleBusy(peerId, payload)`** -- the dialed peer is already in another call and auto-rejected via the `busy` signal (sent from `_handleInvite`'s busy branch on the callee). On matching `callId`: runs `_cleanup()` FIRST (so the "Calling…" sheet dismisses), then `_showBusyToast(peerId)`. Without the toast this looked like "the call starts and immediately finishes" with no feedback. **Ordering trap:** the toast must run *after* `_cleanup()` — an earlier version toasted first, and a thrown toast (see below) aborted `_handleBusy` before cleanup, leaving the outgoing "Calling…" sheet stuck on mobile. `_showBusyToast` resolves the peer name via `profileProvider` + `displayNameForPeer`, then posts in a post-frame callback wrapped in try/catch using `HollowToast.show(overlay.context, msg, overlayState: overlay)` where `overlay = hollowNavigatorKey.currentState?.overlay`. **Overlay gotcha:** `Overlay.of(hollowNavigatorKey.currentContext)` throws "No Overlay widget found" (Navigator's own context has no Overlay ancestor) — passing `overlayState` inserts directly and avoids the lookup (see `HollowToast` in `ui_share_animations_components.md`). Toast text: `"<name> is in a call, try again later"`.

**`_handleSdpOffer(peerId, payload)`**
Two paths, routed by **call identity, NOT status**: `if (_service.hasActiveCall)` (a PC exists for this call) → renegotiation; only otherwise → initial setup. CRITICAL: `status == active` lags ICE/DTLS by seconds; an offer arriving in that connecting window (the staggered camera auto-enable lands right in it) used to fall into the initial-setup branch and was silently consumed — never answered, never retried (the "first camera enable invisible" bug). The 1200ms glare retry and `_drainQueuedRenegOffer` also gate on `hasActiveCall`, not status.
1. **Renegotiation:** Guarded by `_renegotiationInProgress` (queue while busy). Calls `_service.handleRenegotiationOffer(sdp)`, sends `sdp_answer`.
2. **Initial setup:** Awaits device preferences, checks the call is still accepted (`_mayBuildMedia`), calls `_service.handleOffer()` (audio-only, opens the microphone), closes that media again if the call ended meanwhile (`_mediaKept`), enables SFrame E2EE, sends `sdp_answer`.

**`_handleSdpAnswer(peerId, payload)`** -- forwards to `_service.handleAnswer(sdp)`.

**`_handleIce(peerId, payload)`** -- forwards to `_service.handleIceCandidate()`.

**`_handleVideoState(peerId, payload)`** -- updates `remoteVideoEnabled` (logs via `_callLog`, including dropped callId mismatches). On enable, schedules seq re-pokes at +400ms/+1.2s/+2.5s (bumps `remoteVideoTrackSeq`) so the UI re-evaluates after the SDP round-trip even if no other state change fires.

**`_handleScreenState(peerId, payload)`** -- updates `remoteScreenSharing` and `remoteScreenShareLabel`. On disable, closes incoming screen share service.

**`_handleScreenOffer(peerId, payload)`** -- creates incoming `ScreenShareService`, wires ICE and `onRemoteTrackReady` callbacks, handles offer, enables SFrame, sends `screen_answer`.

**`_handleScreenAnswer(peerId, payload)`** -- forwards answer to outgoing screen share service.

**`_handleScreenIce(peerId, payload)`** -- routes ICE by `role`: `'offerer'` candidates go to incoming service, `'answerer'` candidates go to outgoing service.

### Helper Methods

**`handlePeerDisconnected(peerId)`** -- auto-ends call if the peer goes offline.

**`_cleanup()`** -- cancels timers, resets `_renegotiationInProgress`, closes both screen share services, disposes the call's share cryptors and forgets the peer's share mark and holdings, resets `focusedDmSourceProvider`, resets state to `CallState.idle`.

**`_generateCallId()`** -- 16-byte random hex string.

**`_generateSframeKey()`** -- 32-byte cryptographically secure random hex string.

**DM share SFrame (R-ME-01, HOL-SEC-290)** -- share legs have their OWN `FrameCryptorService` (`_shareCryptor()`, keyed with the call key, disposed in `_cleanup`), so a media rebuild (`VoiceService._teardownFrameCryptor`) never touches them; every leg gets its own cryptor name `screen:<peer>/<n>` (`_shareLegName`), dropped by `_closeShareLeg` AFTER the leg's close. `_sealShareLeg` (sharer, before the offer) seals every kind for a marking or not-yet-heard peer, and for a 0.15.0 viewer only the kinds it holds no decryptor for (`_oldViewerHolds`, from its unmarked answers, even late ones); a sender that had to be sealed and was not = no offer (fail closed). The offer's session name says what it sealed (`markShareSeals`: `s=hollow-share-sframe1 seals=screen_video`; the node re-sends only `call_id` + `sdp`, so a JSON key would vanish). `_openShareLeg` (viewer, before the answer) opens exactly those kinds, or for a 0.15.0 sharer the kinds it held no encryptor for before this offer (`_oldSharerHolds`, recorded for EVERY unmarked offer, watched or not); a receiver that must open and cannot = no answer. Answers carry the plain mark; `_peerMarksShares` learns from both. A rebuild beside a peer known to be 0.15.0 (`_shareLegsFollowRebuild`; mark still unknown = seals kept, the leg re-offered on reconnect only if the peer then proves 0.15.0; after OUR `media_restart` an unmarked answer adds no holdings until our next offer, and an unmarked offer none until our next `screen_watch` (`_answersPredateOurRebuild`, `_offersPredateOurRebuild`)) drops the live share cryptors (its own died with its voice service), cancels the pending re-watch, forgets the holdings and, once the rebuilt session connects (`_rebuildStaleShareLegs` from `_restoreAfterMediaRestart`), offers our share and watches theirs again. The service is tied to the call id (`_shareCryptorsEnded`, set before `_cleanup`'s first await). Every native sender/receiver with a track gets its own cryptor (`cryptorTargets`, `_cryptorKind`); trackless ones are skipped (native crashes on them). Answers name the offer's `o=` session id (`markShareAnswer`); `_handleScreenAnswer` drops one naming another leg. `shareSealProbe` = probe key `dmShareSeal`. `_onShareCryptorState`: a watched decryptor failing past `shareDecryptGrace` (4 s) re-watches, 3 per share. `test/dm_share_sframe_test.dart` (pair rig with a 0.15.0 model), `test/dm_share_sframe_rewatch_test.dart`.

**`_hexToBytes(hex)`** -- converts hex string to `Uint8List`.

**`_scheduleStatsDump(peerId)`** -- logs WebRTC stats (outbound/inbound audio bytes/packets, ICE candidate pair) 5 seconds after call goes active. Uses `_callLog()` which writes to `hollow_debug.log`.

### Sound Cues and Ringback (issue #55)

The 1:1 twin of the voice-channel cue table above, same service and same `duringCall: true` on every play.

**Ringback** (the outgoing ring you hear while waiting for a pickup): `startCall()` calls `SoundService.instance.startRingback()` immediately after the `ringing` state is written and before the `invite` signal goes out, so you hear the same Hollow ring the callee is hearing. It is stopped in exactly two places: `_handleAccept()` (they picked up, well before the media comes up) and `_cleanup()`, which is the single teardown chokepoint for reject, busy, ring timeout, remote end and local hang-up. The ringback plays the BUNDLED ringtone, never the user's custom pick.

| Where | Sound |
|---|---|
| `_wireCallbacks` → `onConnected`, on the `connecting` → `active` transition | `joinVoice`. Edge-only by construction (the status guard), and fires on both sides |
| `_cleanup()`, only when `status == CallStatus.active` | `leaveVoice`. A decline or ring timeout already announces itself (the ringback stopping, plus the busy toast), and a "left" tone there would read as "they hung up on you". There is no dedicated hang-up asset: leaving a call is the same event as leaving voice |
| `toggleMute` / `toggleDeafen` | `toggle` |
| `toggleVideo`, only when the returned `enabled != wasEnabled` | `toggle`. `toggleVideo` returns the unchanged state when there is no camera to open, and a no-op must stay silent |
| `startScreenShare` (after the quality label is written) | `joinStream` |
| `stopScreenShare`, only when `state.isScreenSharing` | `leaveStream` (the method is idempotent teardown) |
| `_handleScreenState`, only when `enabled != state.remoteScreenSharing` and not deafened | `joinStream` / `leaveStream` |

Same two rules as voice channels: edges only (a re-announce of a share that is already up stays silent), and deafened suppresses the remote screen-share cue while your own toggles keep clicking.

### Companion Providers

**`focusedDmSourceProvider`** -- `StateProvider<DmFocusedSource>`. Tracks which source (screen or camera, which peer) is displayed in the big tile during a DM call's screen share view. `DmFocusedSource` has `peerId` and `type` (`'screen'` or `'camera'`). Reset to `DmFocusedSource.none()` on cleanup.

---

## FileTransferProvider

**File:** `lib/src/core/providers/file_transfer_provider.dart`
**Provider:** `fileTransferProvider` -- `NotifierProvider<FileTransferNotifier, Map<String, FileTransferState>>`

State is a `Map<String, FileTransferState>` keyed by file ID (which is the message ID for sent files, or a Rust-assigned ID for received files).

### State Shape: FileTransferState

| Field | Type | Default | Purpose |
|---|---|---|---|
| `fileId` | `String` | required | Unique identifier (message ID). |
| `fileName` | `String` | required | Display name. |
| `sizeBytes` | `int` | required | Total size in bytes. |
| `totalChunks` | `int` | required | Total chunks (or total MB for streamed transfers). |
| `chunksReceived` | `int` | `0` | Progress counter. |
| `isComplete` | `bool` | `false` | Transfer finished. |
| `isSending` | `bool` | `false` | True for outgoing transfers. |
| `isDownloading` | `bool` | `false` | True while an active download is in flight. |
| `contentId` | `String?` | `null` | Vault content ID (for 6+ member server vault uploads). |
| `vaultPhase` | `String?` | `null` | Vault download phase label ("Collecting shards...", "Reconstructing...", "Decrypting..."). |
| `error` | `String?` | `null` | Error message if transfer failed. |
| `diskPath` | `String?` | `null` | Path to completed file on disk. |
| `isImage` | `bool` | `false` | Whether the file is an image (for inline rendering). |
| `width` | `int?` | `null` | Image/video pixel width. |
| `height` | `int?` | `null` | Image/video pixel height. |
| `videoThumb` | `VideoThumbRef?` | `null` | Video thumbnail reference. When non-null, this file is a thumbnail for a vault-stored video. UI renders play button overlay. |
| `declined` | `bool` | `false` | Auto-download gate pin (issue #41). Set by `markDeclined()` on the `FileFailed("auto_download_off")` sentinel; while true, `onFileProgress` IGNORES progress from ANY source (Rust WS poll AND the Dart WebRTC data-channel receive) so the bubble keeps its Download button while the unwanted push is discarded. Cleared by `clearDeclined()` (called from every manual-download entry point) and on completion. |
| `availability` | `FileAvailabilityState?` | `null` | Why the bytes are not here yet, from Rust's `FileAvailability` event (`requesting` / `waiting` / `gone` / `expired` + the MASTER peer the state is about). Set by `onFileAvailability()` (creates a minimal entry when none exists, clears a stale `declined` pin on `requesting`), cleared by `clearAvailability()`, `onFileProgress`, `onFileCompleted` and a header for the same file. `stopWaitingForFile()` = `cancelFileRequest` FFI then the clear. Read through `fileCardStatus()` / `fileBarAction()` (`lib/src/ui/chat/file_card_status.dart`). Memory `project_file_card_honest_states`. |

**Computed:** `progress` -- `chunksReceived / totalChunks` (0.0-1.0).

### Internal State

- `_videoExtensions` -- static const set: `{mp4, webm, mov, mkv, avi, m4v}`.

### Methods: Sending

**`sendFile({peerId, serverId, channelId, filePath, messageId, messageText, memberCount, isVoice, album})`**

`album` (the id every item of one album shares, null for a lone file) is threaded through every branch below: the default `network_api.sendFile(album:)` and `_sendVaultVideo`.
Complex routing logic for different file types and server sizes:

0. **Size refusal (Nov 2026, Hollow Share removed):** before anything else, a file over `kMaxFileSendBytes` (34 MB, `lib/src/core/file_send_limit.dart`, the same value as Rust's `DEFAULT_MAX_FILE_SIZE` via `kRtcSendLimit`) THROWS `FriendlyException(fileTooLargeNotice(name))`: no state row, no FFI call. It is the backstop for a caller that skipped the composer's `admitStagedAttachments` (which leaves such a file out with an info toast) and `sendStagedAttachments` (which counts it as failed before its optimistic row lands, so the failure toast names it). Voice notes refuse at `_stageVoiceMessage` (desktop DM, channel, phone) with `kVoiceMessageTooLargeNotice` and delete the temp file. `test/file_send_limit_test.dart`, `test/widget/staged_large_file_test.dart`. Files over 34 MB wait for Storage Nodes (0.16).
1. Creates optimistic `FileTransferState` entry with `isSending: true`.
2. Detects video files by extension.
3. Determines vault mode: `serverId != null && channelId != null && memberCount >= 6`, not a restricted channel, and not a genuine voice note (`isGenuineVoiceNote`, the same test as Rust's `is_voice_note_exempt`: its sender keeps it whole, nothing plays one from the vault, #181).
4. For ALL video files: pre-extracts thumbnail via `VideoThumbnailService.extractVideoThumbnail()` to get source dimensions for the `FileHeader`'s `width/height` fields.

**Send path routing:**

- **Video + vault mode (6+ members):** Delegates to `_sendVaultVideo()`.
- **Default path:** Calls `network_api.sendFile()` for P2P streaming; `sendFile` returns its answer (`true` = the node read the file, the caller may delete it; `false` = keep it). If vault mode, also triggers `crdt_api.vaultUploadFile()` for erasure-coded shard distribution (P2P delivers to online peers; vault ensures offline peers can reconstruct).

**`_sendVaultVideo({serverId, channelId, filePath, fileName, ext, messageId, messageText, preExtractedThumb})`**

Vault video pipeline (Phase 6.75):
1. Uses pre-extracted thumbnail or extracts one. On failure, falls back to legacy dual-call path.
2. Vault-uploads the video via `crdt_api.vaultUploadFile()` to get `contentId`.
3. Writes thumbnail to temp `.webp` file.
4. Builds `VideoThumbRef` with `cid`, `ext`, `name`, `size`, `durMs`.
5. Sends the thumbnail via `network_api.sendFile()` with `vthumb` field set. Passes SOURCE VIDEO dimensions (not thumbnail dimensions) as `overrideWidth/overrideHeight`.
6. Updates local `FileTransferState` with `contentId` and `videoThumb` so sender's UI renders the play button immediately.
7. Cleans up temp dir.

### Methods: Receiving Events

**`onFileHeaderReceived({fileId, fileName, sizeBytes, isImage, width, height, isVaultMode, videoThumb})`**
Creates a new `FileTransferState` entry. Skips if entry already exists (prevents overwriting completed or in-progress entries from sync). Does NOT set `isDownloading: true` on header alone -- waits for actual progress.

**`onFileProgress(fileId, chunksReceived, totalChunks)`**
Three cases:
1. No existing entry (WebRTC race): creates minimal entry with `isDownloading: true`.
2. Existing entry with `totalChunks == 0`: replaces with full state including `isDownloading: true`.
3. Normal: updates `chunksReceived`.

**`onFileCompleted(fileId, diskPath)`**
Sets `isComplete: true`, `isDownloading: false`, `diskPath`. If no prior entry existed, creates one.

**`onFileFailed(fileId, error)`** -- sets error string on the transfer state.

### Methods: Vault Events

**`onVaultDownloadProgress(contentId, phase, progress)`** -- matches by `contentId` across all entries, updates `vaultPhase` and sets `isDownloading: true`.

**`onVaultDownloadComplete(contentId, diskPath)`** -- matches by `contentId`, sets `isComplete: true`, clears `vaultPhase`. If no entry matched, creates a synthetic `vault:{contentId}` entry so polling can find it.

---

## WebRtcProvider

**File:** `lib/src/core/providers/webrtc_provider.dart`
**Provider:** `webRtcProvider` -- `NotifierProvider<WebRtcNotifier, WebRtcState>`

Manages WebRTC data channel connections for file transfers and vault shard distribution. This is the general-purpose P2P data channel layer, distinct from the voice/call-specific WebRTC connections.

### State Shape: WebRtcState

| Field | Type | Default | Purpose |
|---|---|---|---|
| `peers` | `Map<String, WebRtcPeerStatus>` | `{}` | Per-peer connection status. |

**Enum: WebRtcPeerStatus** -- `connecting`, `connected`, `failed`.

### Service Initialization

The `service` getter lazily creates `WebRtcService` with `localPeerId` and `iceConfig`. Keeps ICE config up to date on every access (TURN credential refresh). Wires callbacks on first creation:

- `onProgress(transferId, bytesDone, totalBytes)` -- passes to `fileTransferProvider.notifier.onFileProgress()`. Clamps `bytesDone` to prevent overshoot (ciphertext slightly larger than plaintext).
- `onSendComplete(transferId)` -- logs completion.
- `onReceiveComplete(transferId, tempPath, senderPeerId, kind, shardIndex)` -- logs completion. Rust handles the rest via `webrtcTransferComplete` FFI (called by `WebRtcService`).
- `onReconnectNeeded(peerId)` -- re-establishes connection after 2s delay (e.g., after buffer overflow crash).

### Methods

**`handleSignal(peerId, signalType, payload, connId)`** -- incoming signaling from Rust events. Updates peer status to `connecting` if not already tracked, then delegates to `service.handleSignal()`.

**`handleSendFile(peerId, transferId, filePath, totalSize, kind, shardIndex)`** -- handles `WebRtcSendFile` event from Rust. Delegates to `service.sendFile()`.

**`ensureConnection(peerId, {iceConfigOverride})`** -- proactively establishes a data channel connection. No-op if `service.hasPeerChannel(peerId)` is already true. Sets peer status to `connecting`, calls `service.connectToPeer()`.

**`onPeerConnected(peerId)`** -- marks peer as `connected` in state (called when data channel opens).

**`disconnectPeer(peerId)`** -- calls `service.disconnectPeer()`, removes from state.

**`relayBroadcast({broadcastId, ttl, originPeerId, filePath, totalSize, kind, shardIndex, excludePeerId})`** -- relays a broadcast file to all connected peers except `excludePeerId`. Used for gossip overlay file distribution. Iterates `state.peers`, sends to each `connected` peer.

**`disposeAll()`** -- disposes service, resets state.

---

## Cross-Provider Interactions

### VoiceChannelProvider <-> CallProvider (bidirectional since issue #49, 2026-08-04)
A DM call and a server voice channel must never run at the same time. Both
gates live at provider chokepoints, so new UI entry points inherit them:
- **VC side blocks:** `VoiceChannelNotifier.joinChannel()` checks
  `callProvider.status != idle` and returns — no longer silently: it shows
  an info toast ("You're in a call. Hang up to join a voice channel.") via
  the post-frame `hollowNavigatorKey` overlay pattern.
- **Call side auto-leaves (newest-chosen wins):** `CallNotifier.startCall()`
  (now async) and `acceptCall()` call `_leaveVoiceChannelIfActive()` —
  awaits `leaveChannel()` (tears down VC screen share cleanly) in try/catch.
  Both RE-CHECK call state after the await (`status != idle` in startCall;
  `status == connecting && callId` match in acceptCall) because the teardown
  is long enough for invite glare or a caller hang-up. Do NOT re-read
  `isInVoiceChannel` right after the await — VC state clears asynchronously
  via `onLocalLeft` (the Rust `VoiceChannelLeft` event), not in
  `leaveChannel()` itself.
- **UI warns before the fact:** `IncomingCallOverlay` (and the dormant
  `MobileIncomingCallOverlay`) show "Answering will leave #channel"
  (hollow.warning, cached alongside the other exit-animation display info)
  while ringing in a VC; the DM-header call buttons (chat_pane
  `_confirmLeaveVoiceForCall`, mobile_chat_route `startAndOpen`) confirm
  with a "Start Call?" HollowDialog before starting. An incoming invite while
  in a VC still RINGS on that device with the warning; since 2026-10-01 the
  node keeps our OTHER devices silent for it (one call per identity, below).
- **Across the identity (2026-10-01):** `sibling_call_provider.dart` holds what
  our OTHER devices are in (`SiblingCallState` from the node) and
  `callPresenceSyncProvider` tells the node what THIS device is in (DM call from
  ringing out or pick-up, voice channel, meeting). `startCall`/`acceptCall`,
  `startDmCallFlow`, `joinChannel` and the conference start/knock all refuse with
  `callElsewhereReason` while `callElsewhereProvider` is set; a sibling going into
  a call stops an incoming ring here (`CallNotifier._onSiblingCall`: a room or
  the same person = silent stop, a DM call with someone else = busy). The node's
  `invite_verdict` decides a fresh invite the same way. Node-side signals
  `answered_elsewhere` (silent cleanup, no call record) and `invite_busy` (a
  missed-call record, only while a sibling is in a DM call) arrive through
  `handleCallSignal`.
- `VoiceChannelNotifier.startScreenShare()` checks `callProvider.isScreenSharing` and blocks if already sharing in a DM call.

### WebRtcProvider <-> FileTransferProvider
- `WebRtcNotifier._wireCallbacks()` bridges `onProgress` events directly to `fileTransferProvider.notifier.onFileProgress()`.
- Progress uses raw byte counts as chunk values (the ratio `chunksReceived/totalChunks` drives the progress bar).

### All Providers <-> event_provider
All of these providers are driven by events from `event_provider.dart`, which watches the Rust `StreamSink` and dispatches `NetworkEvent` variants to the appropriate provider methods.

## Live Device Switching (2026-07-10)

Mic/camera/speaker Settings picker changes apply to ACTIVE calls/voice channels. Before this, `audioInputDeviceProvider`/`cameraDeviceProvider`/`audioOutputDeviceProvider` writes only persisted — the running service kept the old stream until the next call.

- **call_provider**: `ref.listen` on the three device providers in `_wireCallbacks` (next to the mic-gain listeners), guarded `prev?.valueOrNull == next.valueOrNull` (AsyncNotifier listeners also fire on initial load). Mic/camera changes call `_applyInputDeviceChange`/`_applyCameraDeviceChange` → `VoiceService.setAudioInputDevice/setCameraDevice`; when the service reports a swap, `_sendDeviceSwitchReneg` sends the `sdp_offer` through the SAME `_renegotiationInProgress` glare guard as `toggleVideo`, after the answer to one still out. `cameraModeProvider` (resolution, frame rate) → `setCameraMode`. Output → `setAudioOutputDevice` directly.
- **voice_channel_provider**: same listeners (`cameraModeProvider` too) registered ONCE via `_deviceListenersWired` (the join path re-runs per join and would stack duplicates — the pre-existing mic-gain listeners do stack, harmlessly, because they're idempotent). Camera goes through `_applyCameraDevice`, which rebinds `_localCameraRenderer.srcObject` to the stream `setCameraDevice` returns. The VC service renegotiates per-PC internally.
- Service-side mechanics + the SFrame both-ends rebind rule: services_voice_webrtc.md §Live Device Switching. Camera switch is a NO-OP on Linux (V4L2 open-once).
- **Mobile is a separate mechanism (2026-08-15).** The three Settings pickers are DESKTOP-only; a phone picks a ROUTE, not a device. `audioRouteProvider` + `core/services/audio_route.dart` own it, and both notifiers gained `selectAudioRoute(AudioRoute)` (sets `isSpeakerOn = kind != earpiece`, then delegates) alongside a rewritten `_setSpeakerRoute` that routes through `AudioRoutes.preferLoudRoute()` instead of `Helper.setSpeakerphoneOn` — **a connected headset always beats the loudspeaker**. Both call `audioRouteProvider.notifier.refresh()` after applying and `.reset()` in `_cleanup()`/`onLocalLeft()`. UI + the full rule: ui_mobile.md §Audio routing + device picker.

## AI Noise Suppression (DPDFNet default / RNNoise light, hollow_voice since 0.15.1; RNNoise/DFN3 history from 2026-07-18)

The whole capture chain (noise suppression DPDFNet-2 or RNNoise, high-pass, EQ, de-esser, leveler, upward compressor, compressor, limiter) is ONE Rust implementation (`rust/hollow_voice`, C ABI `hollow_core/src/voice_ffi.rs`, Android JNI `VoiceBridge`) run once per 10 ms capture frame by each port's capture post-processor, post-AEC. On Windows the chain gets the device rate (48 kHz on a 48 kHz mic) since 0.15.1, no longer the Voice Capture DMO's 16 kHz (`rules_media_calls` "Windows capture path"). DFN3, `hollow_dfn`, `getNoiseSuppressAiActive` and the per-port DSP stages are GONE. Rules book: `rules_media_calls.md` (Audio). Settings: "Voice chain settings" below.

- **The chain sees ONE live FULLBAND channel** (`audio->channels()[0]`), and every other channel of a stereo send takes its output (wrapper item 9 on desktop, `CaptureGainProcessor.m` on darwin; #205); `num_bands` is the APM's internal split count, never the buffer layout (the 2026-07-18 Pixel "pixelated mic"). Each frame runs at ITS OWN 10 ms rate (`samples * 100`: 8/16/24/32/44.1/48 kHz), whatever rate the stream announced; Rust runs any supported rate on any handle. A size that names no rate (or, on Android, a non-direct buffer) never reaches Rust: the port records rc 4 and counts it (`skipped`), so the app never reads a chain that does not run as one that does.
- **Services** (`voice_service` + `voice_channel_service`, kept twins): `voiceChain` (the settings) + `_nsFallbackOn` drive the `noiseSuppression` getUserMedia constraint (`_wantWebrtcNs = !voiceChain.ns.on || _nsFallbackOn`). `updateVoiceChain` sends the JSON live and re-captures the mic ONLY when that rule flips (same-device re-capture via `_recaptureMic`; DM returns bool so the caller renegotiates, the VC service renegotiates itself). Re-captures run one at a time (`_micSwapLock`, #176), retired sections are stopped only at the leg's next settled offer (`mic_swap.dart`); the full mechanics: `rules_media_calls.md` Audio.
- **Fail closed (review Dec 13):** `VoiceChainNative.noiseSuppressionDown` reads a chain as down when the readout is missing, the state is failed/unavailable/bypassed, the last frame answered rc 3 or 4, it runs with engine off, or it reads ready while capture flows (`seen` >= 100) and Rust counted no frame. `VoiceChainWatch` re-judges for the call's or session's life (4 s, every 2 s while loading, every 15 s after; call_provider and voice_channel_provider start it), so a late create failure or a mid-call panic turns WebRTC NS back on; the fallback then holds for that service's life. The reconcile logs `Voice chain: ...` on the first reading and whenever state, engine, fallback, rc or "frames > 0" moved.
- **No raw start:** `_syncVoiceChain` sends the settings (the first send creates the handle on a background thread), then waits for the chain to leave `loading` before getUserMedia (`VoiceChainNative.settledLevel`, at most `readyBound` = 1.5 s, logged as `waited N ms`); still loading past it = WebRTC NS for that capture. First create per process (DPDFNet weights parse + model build + calibration, a OnceLock): 63 ms PC, 260-500 ms M4 under load, 0.9-1.2 s Android emulator; a later create about 1 ms. The prepared model holds about 53 MB, which is why nothing warms it at app start.
- **Native (0.15.1, ABI 1, replaces hollow_dfn ABI v3):** `rust/hollow_voice` runs the WHOLE post-chain at 48 kHz in 10 ms frames (`Voice::process`, audio thread; `Control` for every other thread: settings triple buffer, mute/hold/reset atomics, a seqlock stats snapshot) and `hollow_core/src/voice_ffi.rs` exports it (`hollow_voice_create/set_settings/process/set_muted/set_hold/reset/stats/free`, `HollowVoiceStats` 64 bytes, JNI `VoiceBridge`; rc 2 = engine failed this frame and fell back, rc 3 = caught panic, handle stays off, rc 4 = unsupported rate/length, frame untouched). Rate adaptation 8/16/24/32/44.1 kHz <-> 48 kHz = one rational polyphase resampler (`resample.rs`, Kaiser sinc, filters built once per process for every rate, so a device switch never allocates). Engines (`ns.rs`): DPDFNet weights compiled in (`include_bytes!`, 5.2 MB), loaded and timed ONCE per process (`dpdf_shared`: F16 or F16Math, whichever is faster on this CPU). Low-end devices (0.15.2, Vitalik Dec 14): AUTOMATIC mode never runs DPDFNet on a device with 4 or fewer logical CPU threads (`FEW_CORES_MAX_THREADS`; unknown = not low-end). The count is the HARDWARE's, read once per process (`ns::cpu_threads`): Linux and Android read the kernel's `/sys/devices/system/cpu/present` list (then `possible`, then the scheduler), never `available_parallelism`, which there is the calling thread's affinity and cgroup quota (a phone answering a call from the background sits in a 2 to 4 CPU cpuset and would be marked low-end for the process's life); Windows (`GetSystemInfo`) and Apple (online cores) count the hardware through std. A low-end device never re-times a slow calibration (`retime_wanted`), so no timing runs cost CPU during the calls and shares the rule protects (a stale slow verdict then only colours DPDFNet chosen by name), fallback 4 (`few_cores`, Settings: "Using RNNoise because this device has few processor cores."), on every platform the chain runs (Windows, Linux, macOS, Android, iOS; iPhones since the A11 have 6 cores, so 4-core Android phones and iPads and 2-4 thread computers move). Why: a 2-core sharer kept DPDFNet in real time, so no timing verdict fired, yet lost about 18% of its screen share frame rate (fleet A/B: captured/encoded 27.4/23.5 fps vs RNNoise 33.2/28.9, CPU 85% vs 77%). It is checked BEFORE every timing verdict and the error, so no re-time, retry or offline render undoes it; a choice by name ignores it; it holds in offline renders too (the mic test plays what a call would). The model still loads (a mid-call switch to DPDFNet by name must not load on the audio thread). Tests pin the count per handle (`Voice::set_cpu_threads`, hidden): a ubuntu CI runner has 4 vCPUs, so any test that expects automatic mode on DPDFNet pins 8 threads. A new seam-2 reason updates the three port tables at once (`kFallbacks`, `kVoiceFallbacks`, `FALLBACKS`; an index past a table reads "error"), guarded by `test/voice_fallback_ports_guard_test.dart`. Timing verdicts apply to AUTOMATIC mode only: Engine = DPDFNet (or RNNoise) chosen by name runs whatever its frame times, and only a failure (fallback 3) moves it (Vitalik, Dec 13: an M4 or an A15 is not too slow). Calibration (back to back, highest clock) FAST frames (10th percentile) over 5 ms = fallback 2 (emulators measure 70-170 ms; an M4 0.5 ms); the verdict lives in `DpdfShared.slow`, read by every chain each frame, and a slow one is re-timed on a background thread 20 s / 1 min / 3 min / 10 min later (20 frames, 1 s budget), so app-start load never keeps a session on RNNoise. Live: judged once per 500-frame window DPDFNet ran (bad = window median > 5 ms AND p99 > 8 ms, i.e. the typical frame takes half the 10 ms frame and the tail reaches it; preemption spikes alone never count; the device pass measured 2.1-2.4 ms on an iPhone 13 mini and 2-3 ms on an M4 capture thread), TWO bad windows in a row = fallback 2 for a retry wait (30 s, doubling to 8 min, back to 30 s after 12 clean windows or `reset()`, a new stream); windows run under a choice by name never count (a flip clears the ring and the counts). Why live frames are slower than calibration: a capture thread working 10 ms in every 10 runs at a low clock (M4 probe: back to back 0.55 ms, paced 2.7-3.0 ms at any QoS or with a Mach real-time policy, 0.58 ms paced while other cores are busy), so the live number is honest and the thresholds sit on the real 10 ms budget; `Voice::set_offline` drops timing verdicts for file renders; three non-finite outputs in 500 frames = fallback 3 for the handle (a non-finite output also resets DPDFNet's state); an engine change warms the new engine beside the old (DPDFNet 6 frames) then crossfades one frame. Strength < 1 mixes the delayed original back (attenuation limit 60 dB x strength); `keep_loud` (the loud-keep gate, rules_media_calls Audio) adds its share on top, and at 0 the mix is bit-identical to before it existed. EQ and de-esser are OFF by default (Dec 13 blind test); turned on they start at the "Gentle" curve (low shelf 110 Hz +2 Q 0.7071, peaks 291 -1.5 Q1.5, 3000 +1.5 Q1.5, 7005 +2 Q2, 12000 +1.5 Q2) and de-esser 0.15 (4.8 kHz split, most cut 20 dB x amount). "Studio" (the 0.15 chain's EQ verbatim: shelf +6, 291 -3, 3000 +2, 7005 +3.5, 12000 +1.5) stays a curve choice; HPF default 80 Hz (the old chain ran 100). DPDFNet chosen by name on a device too slow for it still runs and reports fallback 2 (slow) with engine dpdfnet, so Settings can say so; its timing windows never count for automatic mode, and an automatic/by-name flip clears the timing ring and the window counts. Offline renders pick F16 or F16Math by a timing race at load, so two processes can differ in the last bits. Offline: `cargo run --release --example voice_render -- --in a.wav --out b.wav [--settings s.json] [--csv f.csv]`. Settings that do not parse at create = defaults (a call always gets a chain); `set_settings` keeps the old on a parse error (rc 1); a newer `v` parses field by field, a wrong-typed `preset`/`v` never refuses. The fp16 GEMM's f16 copy of A lives in the denoiser's `Scratch` (sized for the largest GEMM), never a thread-local: DPDFNet's first frame mid-stream allocates nothing. Tests: `cargo test --release` in the crate (per stage, vectors, no-alloc incl. RNNoise-first, `ns.rs` unit tests with injected frame times and NaN outputs; release because the timing tests judge real DPDFNet frame times and a debug build misses the budget) + `voice_ffi` ABI tests. CI runs them in the `hollow-voice` job (ci.yml, with clippy `--all-targets -D warnings`); `scripts/ci_local.sh voice` does the same on the Mac.
- **Native glue per port:** one process-global handle, created on a background thread at the first `setVoiceChain` (capture start), re-created when the live capture rate moved; settings are kept for the next create only once Rust took them (a refused JSON changes nothing); a failed create is retried only by a capture start, never the level poll; a Rust panic (rc 3) leaves THAT handle alone for good (the latch is keyed to the handle, so a swap racing the panicking frame never marks its successor); a replaced handle is freed only through the retire path (#176). The C++ teardown waits for the create thread's last touch (`CreateRunning()` counts live create threads). The offline mic-test render (desktop) fails with a reason when the chain is unavailable, cannot start or stops mid-take; the mic test then says so and offers only the raw take.
- **Diagnostics (frames > 0 or the field test didn't happen):** `Helper.getCaptureLevel()` = `levelDb` (pre-chain), `vad`, `gateOpen`, `inputDb`, `voice` {state, rc, engine, fallback, frames, skipped, seen, raw, and with a live handle nsMs, nsMsP99, vad, inputDb, outputDb, levelerDb, upwardDb, compGrDb, limiterGrDb, deessGrDb, delayMs}, `rate`, `bufferSize`, `chainEmaMs`, `captureGaps`, `worstGapMs`. Native tests: `run_native_tests.sh voice-glue voice-glue-darwin voice-swap voice-swap-darwin voice-abi voice-abi-real voice-real-darwin input-gate input-gate-darwin`; a mode that cannot run here prints SKIPPED (never a pass; `HOLLOW_NATIVE_REQUIRE_ALL=1` fails it). JVM: `CaptureGainProcessorGlueTest`, `CaptureGainProcessorVoiceTest`, `CaptureGainProcessorInputGateTest`.
- **Capture level meter → speaking indicators (#37, 3 ports KEEP IN SYNC):** frame RMS of the capture as it reaches the processor, BEFORE the chain (post-chain the leveler flattens what a VAD needs), into a decaying peak-hold (40 dB/s, -100 = silence). `LocalSpeakingDetector` prefers the chain's `vad` and otherwise thresholds `levelDb` against `speakingFloorDb = -45` (Dart constants). NEVER read the LOCAL level from getStats (Windows reports `outbound-rtp.audioLevel = null`). Alone in a channel no PeerConnection runs, so `AloneMeterKeeper` keeps a loopback pair for the meter (`rules_media_calls.md`).
- **Performance sentinels (3 ports KEEP IN SYNC):** `Process()` wraps the chain with a capture-gap detector (>30 ms between calls) and a whole-chain cost EMA, log-once, never bailing; audio-track ops go through `runAudioTrackOp()` / `HollowRunAudioTrackOp()` / `HollowAudioOpQueue`. Memory `project_perf_sentinels`.

## Share-Audio Level: ShareAudioLevel Bus, Ducking, Servo Freezes (2026-07-17)

Received screen-share audio (the 0x03 pure-Opus stream) used to play RAW at unity while the voice chain converges at ~−16 LUFS — mastered music drowned voices. All fixes are RECEIVER-side, zero wire changes.

- **`ShareAudioLevel`** (`lib/src/core/services/share_audio_level.dart`, static bus): target gain = `deafened ? 0 : (sliderPercent/200) × (duckEnabled && speaking ? 0.316 : 1)`. Slider 0–200% (100% = −6 dB calibration, 200% = source loudness — never above unity, can't clip); duck = −10 dB while ANYONE speaks (self included), 400 ms hold. Providers `attach/detach` the active `ScreenAudioReceiver`; the existing `onSpeakingChanged` callbacks feed `setSpeaking` (1:1: local||remote; VC: set nonempty); `toggleDeafen` feeds `setDeafened` (deafen previously did NOT silence share audio — voice tracks only). Settings: `shareAudioVolumeProvider` + `shareAudioDuckProvider` (settings_provider.dart, persisted), seeded + `ref.listen`-updated in both call providers like micGain.
- **A watched share whose sound is a track** joins the bus with `attachLeg(leg, refresh)`: `refresh` runs its `RemoteAudioGuard` pass, which reads `legGain`. WebRTC applies a volume as one hard step (a click under music), so `legGain` moves in 5 steps of 15 ms, to and from silence at once. The capture-servo hold counts these legs too.
- **Sinks ramp, Dart sets targets** — envelope τ≈30 ms down / τ≈300 ms up, DUPLICATED in both sinks (keep in sync): mobile = Rust `decode_screen_audio` (`api/screen_audio.rs`, `set_screen_audio_gain` FFI); desktop = render exe control frame on stdin (`[u16 len=9][seq=0xFFFFFFFF][cmd 0x01][f32 LE]`, `ScreenAudioRenderer.setGain` re-sends on respawn).
- **Capture-servo freezes** (`Helper.setCaptureMuted` / `Helper.setCaptureServoHold` → all 3 CaptureGainProcessor ports): the Voice Enhancement dynamic servo adapts only when `!muted && !hold`. Muted set by 1:1 `toggleMute` / VC `setMuted`, cleared on teardown. Hold = share audio ACTIVE on the device: SENDING with audio (both providers' start/stop/error/teardown paths) OR PLAYING a received share (`ShareAudioLevel.attach/detach`). Without these, room bleed passing the servo's −55 dBFS speech floor re-calibrates the trim to the music (9 dB/s down) and buries the voice. ANY future adaptive capture stage must respect both flags.
- **Android call FGS**: `CallForegroundService` (fork, `foregroundServiceType="microphone"`) started by `AudioSwitchManager.hold()` (a gUM mic track, a peer connection receiving audio, or a Dart `CallAudioHold` key: `dm-call` from startCall/acceptCall to `_cleanup()`, `voice-channel` for a room's life) and stopped 4 s after the last `release()`, never by the peer-connection count (#154); every hold re-asks for the FGS, since one refused in the background is never retried otherwise — the mic is OS-silenced in backgrounded apps without it. `ScreenCaptureForegroundService` (mediaProjection) does NOT cover the mic.
- **Android stop-share ANR fix**: `OrientationAwareScreenCapturer.stopCapture` is no longer synchronized (volatile `stopping` flag; `onFrame` bails monitor-free) — the old monitor-held wait for the texture thread deadlocked against per-frame `changeCaptureFormat`.
- Memories: `project_share_audio_loudness_ducking`, `feedback_capture_servo_mute_freeze`, `project_android_background_mic_fgs`, `feedback_android_stopcapture_deadlock`, `feedback_same_room_dual_device_audio_testing`.

## Call Audio State, Speaker Routing & Renegotiation Glare (2026-06)

### CallState additions (call_provider.dart)
`isSpeakerOn` (mobile audio route), `isDeafened` (local), `remoteMuted` + `remoteDeafened` (synced from the peer). All reset by `_cleanup()` (state → `CallState()`).

### toggleDeafen() / toggleSpeaker() (CallNotifier)
- `toggleDeafen` / `toggleMute`: the same `MuteDeafen` model as voice channels (`_setMic`): a deafen silences the remote via `_service.setRemoteAudioVolume(0.0)` AND mutes the mic; undeafen (or Unmute while deafened, which undeafens too) restores `_lastRemoteVolume` (tracked in `setRemoteVolume`, which becomes store-only while deafened) and gives back the mic from before the deafen. Proven through both real notifiers in `test/mute_deafen_test.dart` (button = tx gate = what the peer is told).
- `toggleSpeaker` / `_setSpeakerRoute`: `Helper.setSpeakerphoneOn` (Android/iOS only). Defaults applied in `onConnected` (video call → speaker, voice → earpiece); camera-on mid-call in `toggleVideo` auto-switches to speaker; `_cleanup()` resets the OS route to earpiece.

### audio_state signal (1:1 mute/deafen badge sync)
`_sendAudioState()` fires from `toggleMute`/`toggleDeafen`: `_sendSignal(peerId, 'audio_state', {call_id, muted, deafened})` → handled by `_handleAudioState` → `remoteMuted`/`remoteDeafened`. **CRITICAL: call signal types are WHITELISTED in Rust** — `handle_call_send_signal` (voice_handler.rs) maps each type to a dedicated `HavenMessage` variant and silently DROPS unknown types. A new signal type needs: (1) `HavenMessage` variant in types.rs, (2) the send match arm, (3) the incoming dispatch arm in swarm.rs re-emitting `NetworkEvent::CallSignal`. `audio_state` ↔ `HavenMessage::CallAudioState`.

### Renegotiation glare fix (one-way video)
Root cause: on video-call connect BOTH peers auto-enabled cameras ~300ms later → both sent `sdp_offer`s simultaneously → each side's `_renegotiationInProgress` guard dropped the other's offer with no retry → one peer's track never announced → one-way video. Fixes in call_provider.dart:
- **Staggered auto-enable**: polite peer (`localPeerId.compareTo(peerId) < 0`, same convention as invite glare) waits 300ms, the other 1500ms.
- **Queue, never drop**: `_handleSdpOffer` while busy → `_queueRenegOffer` (drained in `_handleSdpAnswer` after the round-trip settles + a 2s safety timer); a failed answer (SDP glare / have-local-offer) retries the same payload after 1200ms, max 2 attempts (`_renegOfferAttempts`, reset on success). Queue/attempt state cleared in `_cleanup()`.

### VoiceChannelProvider additions
- `isSpeakerOn` + `toggleSpeaker()` (speaker ON by default on `onLocalJoined`; OS route reset in `onLocalLeft`).
- **Late-joiner state push**: `onRemotePeerJoined` sends `audio_state` (when muted/deafened) to the new peer alongside the existing `screen_state`/`camera_state` pushes — audio state is otherwise only broadcast on toggle, so late joiners never saw existing mute badges. Any new toggle-broadcast state must be added there too.

## Voice chain settings (chain v2, Dec 2026)

- **One value:** `voiceChainSettingsProvider` (`settings_provider.dart`, AsyncNotifier) holds a
  `VoiceChainSettings` (`lib/src/core/voice/voice_chain_settings.dart`), stored as one JSON value
  under app_settings key `voice_chain`. It mirrors `hollow_voice`'s serde struct field for field
  (CALL_AUDIO_CHAIN_V2 SEAM 1): `v`, `preset`, `gain_db`, then one object per stage (`ns`, `hpf`,
  `eq` with up to 8 bands, `deess`, `leveler`, `upward`, `comp`, `limiter`). Reading tolerates missing,
  unknown and mistyped fields (each takes its default) and clamps every number to the range Rust
  clamps it to (`VoiceRanges`; `hpf.hz` snaps to 60/80/100/120/150, an unknown band kind drops that
  band). Rust and Dart read the same vectors, `rust/hollow_voice/tests/settings_vectors.json`
  (`test/voice_chain_settings_test.dart`).
- **Per device, never synced:** mics differ, so nothing sends it to siblings or profiles. A device
  LINK snapshot or backup copies app_settings, so `scrub_device_secrets` drops `voice_chain` AND the
  pre-v2 keys the migration reads (else the copy would migrate the presenter's old values): a linked
  device starts from Default (`a_staged_database_loses_its_voice_settings`).
- **Native:** the services send `toNativeJson()` (the stored form, with `gain_db` 0 while the
  leveler runs) at every capture start and on every change; the mic test's offline render passes
  the same JSON (`renderVoiceTake` in `voice_mic_test.dart`).
- **Presets** are named by MATCHING: every edit goes through `VoiceChainSettings.edit`, which
  names the result the preset whose stages it equals (`matchingPreset`, the manual gain ignored),
  else Custom; the wire parse (`fromJson`) never trusts a `preset` name either. The STORED value
  is read with `fromStored`: a stored named preset (default/natural/broadcast) takes THIS build's
  values for it plus the stored gain, so a retuned Default reaches everyone on Default; only
  Custom keeps its stored values. Reset is offered exactly when the stages differ from Default. Default = the seam defaults (EQ and de-esser
  off, Dec 13), Natural = Default without the upward stage (it levels), Broadcast = Gentle EQ,
  de-esser 0.15 and firmer compression; keep_loud 0 in all three ("Keep laughter" in Customize =
  `kKeepLaughterAmount`). EQ curves (Flat, Gentle, Studio, Warm, Bright, Custom) are matched from
  the bands the same way; no field of their own. Voice enhancement off turns EQ, de-esser and both
  compressors off; back on, the compressors return and EQ/de-esser only as Default has them, so
  off then on is Default again. A pre-v2 "enhancement off" migrates to Custom (no level stages),
  not Natural, which now levels.
- **Migration (once, on the first load with no `voice_chain`):** `migrateLegacyVoiceSettings` reads
  the pre-v2 keys (`noise_suppress_ai`, `noise_suppress_engine`, `voice_enhance`,
  `voice_enhance_dynamic`, `mic_gain_v2`): noise suppression off stays off, every engine becomes
  Automatic (DFN3 is gone), enhancement off turns EQ, de-esser and both compressors off, automatic
  level = enhance AND dynamic, the linear gain becomes dB, and where the old strength was heard
  (enhancement on, automatic level off) its distance from 30% moves into the gain:
  `gain_db = 20 log10(gain) + 12 (strength - 30) / 100`. The old keys are never written again and never deleted (a downgrade reads
  them). The #160 input threshold keys are separate and unchanged.
- **UI:** Settings > Audio's Voice section keeps four rows (Noise suppression, Voice enhancement =
  `withEnhancement`, Automatic level = `leveler.on`, Gain only while the leveler is off); Advanced >
  Voice processing names the preset and opens Customize (`voice_processing_editor.dart`): a
  `HollowDialog` on desktop, a `MobileSettingsSubPage` on phones, Reset to Default. Every stage has
  its switch and settings (hidden while off); sliders apply while moving and save on release, and
  800 ms after the last move (a drag the page closes under is not lost). A write after a failed
  first load re-runs the load once; a second failure throws and saves nothing (else the
  migration would be skipped for good).
  Live readouts poll `getCaptureLevel`'s `voice` map every 150 ms and show only while its `frames`
  count moves (in a call); a key the port does not send shows nothing. The desktop mic test is
  shared by the page and the dialog (`MicTestController`, one holder of the mic) and re-renders a
  held take 400 ms after a settings change; a render compares what it rendered with the settings
  when it ends and renders again if they moved. A re-render (a slider pausing mid-drag) changes
  nothing on screen (#203): the review row keeps its line and buttons (the spinner slot beside the
  line is always held, filled only after a second, so the line never wraps when a render starts),
  each render writes a file of its own and swaps it in, and it holds no mic (`busy` = recording
  only), so the threshold bar keeps its meter. "Play processed" pressed during a re-render waits
  and plays the NEW take (`playPending`, the button reads Stop): the file being replaced is never
  opened, and a playing path is named before the player opens it, so a landing render stops it
  before deleting. Leftover takes (a crash) go with the boot's `wipe_temp_dir`. Re-record and Discard work during it; the dropped take's render lands
  nowhere (`_take`). The page never `setState`s for the test: only the rows that read it listen
  (`test/widget/mic_test_drag_steady_test.dart`). A double click starts or finishes once; a call or
  voice room starting stops a recording at once (`cancelForCall`, from the page's listeners). Its
  panel's leave action is "Discard" (one Done per dialog). Phones show no Live section outside a
  call. Hover help is desktop only; phones show it as the row's
  subtitle. Tests: `test/widget/voice_processing_settings_test.dart`, renders
  `test/screenshots/voice_processing_screenshot_test.dart`.
