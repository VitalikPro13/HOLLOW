# Couplings and Gotchas -- What Breaks When

Comprehensive reference of every known non-obvious coupling, critical rule, and hidden dependency in the HOLLOW project. Organized by subsystem. For each entry: the rule, why it exists (what breaks), where it applies, and the correct approach.

---

## Provider Atomicity and Invalidation Chains

### Server switching must batch four provider writes atomically

**Rule:** When switching servers, `channelListProvider`, `channelLayoutProvider`, `selectedServerProvider`, and `selectedChannelProvider` must all update in a single synchronous block.

**Why:** These four providers have downstream watchers (`visibleChannelsProvider`, `canPostInChannelProvider`, the chat pane, the channel sidebar). If written across multiple frames, intermediate rebuilds see inconsistent state -- for example, old channels with the new server ID, or the old channel selected while the new channel list is already loaded. This causes flash-of-wrong-content, null errors in chat pane, and broken sidebar filtering.

**Where:** Canonical implementation is in `lib/src/ui/shell/server_strip.dart:_selectServer`. Any code that triggers a server switch must follow this exact pattern.

**Correct approach:**
1. Prefetch channels and layout via static methods (async, before touching state): `ChannelListNotifier.fetchChannels(serverId)` and `ChannelLayoutNotifier.fetchLayout(serverId)`.
2. Batch write all four providers synchronously in one frame:
   ```dart
   ref.read(channelListProvider.notifier).setChannels(channels, serverId: serverId);
   ref.read(channelLayoutProvider.notifier).setLayout(layout, serverId: serverId);
   ref.read(selectedServerProvider.notifier).state = serverId;
   ref.read(selectedChannelProvider.notifier).state = channelId;
   ```
3. Channel selection: check `lastChannelPerServerProvider` for remembered channel; fall back to `firstTextChannelInLayout()`.

### ServerUpdated must trigger correct provider invalidation

**Rule:** The Dart event handler for `NetworkEvent::ServerUpdated` must invalidate `myPermissionsProvider(serverId)`, `myRoleProvider(serverId)`, and `serverMembersProvider(serverId)`. This is the ONLY event that invalidates these three providers for general CRDT changes.

**Why:** These are `FutureProvider.family` instances that cache their result until explicitly invalidated. If `ServerUpdated` is not emitted (e.g., a new CRDT variant falls into the `_ =>` wildcard on the Rust side, which emits `SyncCompleted` instead), the Dart side never re-fetches permissions/roles/members. The UI shows stale data: wrong permission state, outdated member list, incorrect role badges.

**Where:** `lib/src/core/providers/event_provider.dart` -- the `_dispatch()` method's `ServerUpdated` case. On the Rust side: `sync_handler.rs:handle_envelope_crdt_op()` and `swarm.rs:handle_incoming_request()`.

**Correct approach:** See the CRDT section below for the Rust-side requirement. On the Dart side, ensure the `ServerUpdated` handler always calls `ref.invalidate()` on all three family providers for the affected server ID.

### Never pass WidgetRef ref as a constructor parameter

**Rule:** Child widgets must never receive `WidgetRef ref` through their constructor. Use `ConsumerWidget` or `ConsumerStatefulWidget` instead.

**Why:** Passing `ref` as a constructor parameter makes the child rebuild every time the parent rebuilds, regardless of whether the child's own providers changed. This creates cascade rebuilds that destroy performance -- every parent rebuild propagates to all children that hold the ref parameter.

**Where:** All widget classes in `lib/src/ui/`. No exceptions.

**Correct approach:** Extend `ConsumerWidget` or `ConsumerStatefulWidget` to get a local `ref` in `build()` or `build(context, ref)`.

---

## MLS Gotchas

### Epoch staleness after reconnection

**Rule:** Any message that MUST work immediately after WS reconnection must use plaintext `HavenMessage` (not MLS `MessageEnvelope`).

**Why:** After a WebSocket disconnect/reconnect, the local MLS group state may be stale (behind by one or more epochs). MLS-encrypted messages fail to decrypt until the local node processes the pending commits from missed epochs. Messages that need to work immediately -- sync requests, shard coordination, voice channel state changes -- would silently fail or be rejected if sent via MLS.

**Where:** Applies to these message types:
- `HavenMessage::ChannelSyncRequest` -- must always be plaintext
- `HavenMessage::CrdtOpBroadcast` -- certain handlers use plaintext broadcast intentionally: `handle_change_role()`, `handle_set_nickname()`, `handle_set_twitch_username()`, `handle_set_storage_pledge()`, `handle_update_channel_layout()`, `handle_pin_message()`, `handle_unpin_message()`
- Voice channel join/leave/state messages
- Shard coordination messages

**Correct approach:** Use `HavenMessage` (plaintext, Olm-encrypted per peer or sent via WS relay) for anything that must succeed on first attempt after reconnection. Reserve `MessageEnvelope` (MLS-encrypted) for messages where delivery can tolerate a brief delay while MLS state catches up.

### Present-but-stale groups heal via epoch catch-up (2026-08-07)

Commits ride ONE unbuffered `0x03` room broadcast — a member whose socket misses them
(join race, relay backpressure) holds the group at a silently stale epoch, and nothing
used to detect it (`has_group` gates everywhere; a voice-only channel carries no MLS
ciphertext to fail a decrypt). Now: `MlsManager.commit_cache` keeps the last 8 commit
frames per group; epoch hints ride the plaintext first-contact `SyncRequest.mls_epoch`
and a `MlsEpochProbe` (fired at VC join and heal step 2); the group authority answers a
stale hint with an `MlsCommitCatchup` replay — the stale member marches to the current
epoch in ~1 RTT with ZERO new commits (never repair-by-re-add first: epoch churn is the
death spiral). Iron rules: a hint can NEVER drop a group; catch-up frames apply only at
exactly `own_epoch + 1`; all commit application goes through
`crypto_handler::handle_mls_commit_frame` (shared by the broadcast arm and the replay);
new commit-broadcast sites MUST go through `broadcast_mls_commit` (it feeds the cache).
The ring is keyed by the epoch the MERGE produced (`MlsManager::cache_commit` reads the
group's own epoch; `process_commit_judged_then` and `retry_held_commit` feed it on every accepted merge;
a committer MERGES then calls `broadcast_mls_commit`, debug-asserted), NEVER
by the frame's `epoch` label: a commit labelled with a future epoch used to pin its bytes
there, and the owner's genuine commit at that epoch then read as a fork (HOL-SEC-281).
A commit still held, or refused, takes no slot; the newest commit at an epoch drops every entry
above it.
See memory `project_mls_epoch_catchup`.

### MLS coordinator election is deterministic

**Rule:** `is_mls_coordinator()` in `crypto_handler.rs` elects the coordinator as the peer with the lowest `peer_id` string (lexicographic) among all online peers in the MLS group.

**Why:** The coordinator is responsible for adding new members to the MLS group (processing KeyPackages, creating commits). All peers must agree on who the coordinator is without communication, so the algorithm must be deterministic and based only on information all peers share (the set of online peers).

**Where:** `rust/hollow_core/src/node/crypto_handler.rs:is_mls_coordinator()`. Called from `swarm.rs` when processing `ServerJoinRequest` and MLS key package handling.

**Correct approach:** Never change the coordinator election algorithm without ensuring all peers converge on the same result. The "lowest peer_id" rule is simple and deterministic. When adding new coordinator responsibilities, verify they are idempotent (safe if multiple peers mistakenly believe they are coordinator during a race).

### MLS decrypt failure recovery

**Rule:** After 3 consecutive MLS decrypt failures for a server, recovery is triggered: drop the broken MLS group, send a fresh KeyPackage to the coordinator (lowest online CRDT member). Recovery skips if local peer is no longer a server member (banned/removed).

**Where:** `swarm.rs` -- `mls_decrypt_failures` HashMap tracks per-server consecutive failure count. Incremented on each decrypt error, reset on any successful decrypt.

**Why:** MLS state can become permanently desynchronized if a commit is missed (network partition, relay outage). Without recovery, the node would permanently lose the ability to decrypt messages for that server.

### Server rejoin drops stale MLS group

**Rule:** When a server join completes (`pending_server_joins.remove`), any existing MLS group for that server is dropped and a fresh KeyPackage is sent to the coordinator.

**Why:** After ban/unban cycles, the rejoining peer retains a stale MLS group from before the ban. Messages encrypted with the old epoch cause `TooDistantInThePast` or `WrongEpoch` errors on other peers. The coordinator also rejects recovery KeyPackages because `is_mls_coordinator()` disagrees between stale and current group state.

**Where:** `swarm.rs` -- in the `pending_server_joins.remove()` block, before WS room join. Also: post-join KeyPackage now targets coordinator (lowest online CRDT member), not owner.

### KeyPackage membership check (L6)

**Rule:** `MlsKeyPackage` handler rejects KeyPackages from peers not in the server's CRDT member list. Logged as `[HOLLOW-SECURITY] REJECTED`.

**Why:** Prevents unauthorized peers from joining the MLS group by sending a valid KeyPackage without being a CRDT member first.

---

## CRDT Gotchas

### A server event Dart answers with a DB read waits for the CRDT commit (2026-10-06)

**Rule:** the CrdtStore actor writes server state on its own SQLCipher connection after the node queued it, and Dart answers `ServerUpdated`, `SyncCompleted`, `MemberJoined`, ... by re-reading through FFI (`getJoinedServers`, `getServerMembers`). `event_forwarding_task` in `api/network.rs` therefore holds every event in `reads_persisted_server_state` until `CrdtStore::committed()` answers (max 2 s). A NEW event that Dart answers with a read of CRDT-written state joins that list.

**Why:** without it the read lost the race on a phone, worst on an old server whose state (op log included) is slow to serialize: a rename showed only with the NEXT rename. Reproduced on the mixed fleet, fixed and re-run 32 of 32; `crdt_store::tests::committed_waits_for_the_queued_state_write` fails if the barrier stops waiting.

### New CrdtPayload variants must emit ServerUpdated in BOTH match blocks

**Rule:** In `sync_handler.rs:handle_envelope_crdt_op()` and `swarm.rs:handle_incoming_request()`, new CrdtPayload variants that affect permissions, channels, labels, bans, or any server state visible in the UI MUST be explicitly listed in the match arms that emit `NetworkEvent::ServerUpdated`. They must NOT fall into the `_ =>` wildcard.

**Why:** The `_ =>` wildcard emits `NetworkEvent::SyncCompleted` (in the MLS path) or nothing useful. `SyncCompleted` does NOT trigger Dart-side provider invalidation for `myPermissionsProvider`, `myRoleProvider`, or `serverMembersProvider`. If a new variant falls into the wildcard, the UI never updates -- roles stay stale, permissions are wrong, member lists are outdated, labels do not appear.

**Where:**
- `rust/hollow_core/src/node/sync_handler.rs:handle_envelope_crdt_op()` -- the match on `op.payload` near the event emission section
- `rust/hollow_core/src/node/swarm.rs:handle_incoming_request()` -- the match on incoming CRDT op payloads in the plaintext path

**Correct approach:** When adding a new `CrdtPayload` variant:
1. Add an explicit match arm in `handle_envelope_crdt_op()` that emits `NetworkEvent::ServerUpdated { server_id }`.
2. Add an explicit match arm in `handle_incoming_request()` (swarm.rs plaintext CRDT handler) that also emits `ServerUpdated`.
3. Verify in the Dart `_dispatch()` method that `ServerUpdated` invalidates the relevant providers.

Current variants that correctly emit `ServerUpdated`: `ServerSettingChanged`, `ServerRenamed`, `RolePermissionsChanged`, `MemberBanned`, `MemberUnbanned`, `ChannelVisibilityChanged`, `ChannelPostingChanged`, `ChannelPublicChanged`, all Label variants (`LabelCreated`, `LabelDeleted`, `LabelUpdated`, `LabelAssigned`, `LabelUnassigned`).

### Channel property changes require optimistic UI updates

**Rule:** Channel property changes (visibility, posting, access labels) must apply optimistic updates via `channelListProvider.updateChannel()` BEFORE the FFI call, not after.

**Why:** CrdtStore is a fire-and-forget actor that batches writes via mpsc. When the `ServerUpdated` event fires (triggered by the CRDT broadcast), the DB write may not be flushed yet. The `_refreshServerState()` handler in `event_provider.dart` calls `loadForServer()` which reads from the DB -- if the write hasn't landed, it reads stale data and the UI reverts briefly. The 50ms delay on `loadForServer` in `_refreshServerState()` mitigates this but optimistic update is the primary fix.

**Where:** `lib/src/ui/server_settings/pages/channels_page.dart` -- `_ChannelPanel` (Who can see it / Who can post via `ChannelAccessPicker` from `channel_access_pickers.dart`, and the Public switch); desktop and phone share the page since 2026-09-24. Also `event_provider.dart:_refreshServerState()`.

**Correct approach:** Call `channelListProvider.updateChannel()` with the new property value immediately, then fire the FFI call. The 50ms delay in `_refreshServerState` lets CrdtStore flush before the server-state reload.

**Structural fix (0.9.1):** `get_server_channels` no longer races the flush at all — it round-trips `NodeCommand::GetServerStateSnapshot` (oneshot reply) to read the LIVE in-memory `ServerState` (the copy that enforces), with the DB-snapshot read kept only as the node-down/timeout fallback (3 s → degrade, never hang). Display and enforcement now read the same copy; the optimistic-update rule above still applies for instant feedback.

### serde(default) is mandatory on all new persisted fields

**Rule:** ALWAYS add `#[serde(default)]` to ANY new field added to `ServerState` or any struct stored as JSON in SQLCipher.

**Why:** Existing data in the database was serialized without the new field. Without `#[serde(default)]`, deserialization fails with a missing-field error. The failure is silent from the user's perspective -- servers simply vanish from the UI because the entire `ServerState` fails to load.

**Where:** `rust/hollow_core/src/crdt/server_state.rs:ServerState` and any nested struct that gets serialized to the `server_states` or `app_settings` SQLCipher tables.

**Correct approach:** Every new field on a persisted struct gets `#[serde(default)]`. Use appropriate default values (empty HashMap, empty Vec, false, 0, None). Test by verifying that a DB created before the change still loads correctly after the change.

Fields that already have `#[serde(default)]` in ServerState: `nicknames`, `twitch_usernames`, `pinned_messages`, `channel_layout`, `storage_pledges`, `settings` (actually required), `role_permissions`, `banned_members`, `labels`, `label_assignments`. Also `ChannelInfo.is_public` has `#[serde(default)]`: public channels were removed in 0.14.4, but the field stays so old stored states still load; no transport or access decision reads it.

---

## WebRTC Gotchas

### Never use replaceTrack on Windows

**Rule:** ALWAYS use `pc.addTrack(track, stream)` / `pc.removeTrack(sender)` for all media changes. NEVER use `sender.replaceTrack(newTrack)`.

**Why:** On Windows, `replaceTrack` silently fails in libwebrtc -- the receiver's renderer stays bound to a stale muted track. The `onTrack` callback does not fire on the remote peer because the transceiver is reused. This means the remote peer never renders the new video/audio.

**Where:**
- `lib/src/core/services/voice_channel_service.dart` -- `startCamera()`, `stopCamera()`, `_sendCameraTo()`
- `lib/src/core/services/voice_service.dart` -- `toggleVideo()`
- The microphone's doors, `_sendMic()` (call) and `_sendMicTo()` (room): a new sender needs the SFrame cryptor moved onto it before any description of ours names it (HOL-SEC-332)
- Any code that adds/removes media tracks on an existing RTCPeerConnection

**The one exception (#172):** a screen share changing source replaces its LIVE video track with another live one on the same sender (`ScreenShareService.replaceCaptureStream`): the receiver keeps its track and simply gets frames of the new source, and SFrame stays bound to the sender. Proven on the Windows fleet (`i15_media_desktop`: the watcher keeps decoding after the switch, SFrame on, on a forwarder ingest leg). The Dart side is tested on the real method (`test/screen_share_replace_test.dart`).

**Correct approach:** To add media: `pc.addTrack(track, stream)` followed by a renegotiation offer. To remove media: find the sender via `pc.getSenders()`, call `pc.removeTrack(sender)`, then renegotiate. This creates fresh transceivers which reliably fires `onTrack` on the remote peer.

### Data channel buffer overflow kills the connection

**Rule:** Maximum 4 in-flight chunks (~256 KB) on a WebRTC data channel. The SCTP buffer limit is ~16 MB; exceeding it kills the data channel silently.

**Why:** WebRTC data channels use SCTP transport with a finite send buffer. If the application writes faster than the network drains, the buffer fills up. Once the ~16 MB buffer limit is exceeded, the data channel becomes unusable -- it silently drops data or closes the connection.

**Where:** `lib/src/core/services/webrtc_service.dart` -- `sendFile()` method. Constants: `_kChunkSize = 64 KB`, `_kMaxBufferedAmount = 256 KB`.

**Correct approach:** After each `dc.send()`, check `dc.getBufferedAmount()`. While the buffer exceeds `_kMaxBufferedAmount` (256 KB), wait 1ms and re-check. This backpressure loop keeps approximately 4 chunks in flight at most, well below the 16 MB catastrophic limit.

### Always await WebRTC resource disposal

**Rule:** `RTCVideoRenderer.dispose()`, `RTCPeerConnection.close()`/`.dispose()`, and `MediaStream.dispose()` are async and MUST be awaited.

**Why:** Unawaited disposal calls leak native resources. Measured at ~200 MB per session of leaked GPU textures, native buffers, and system handles. Over time this causes out-of-memory crashes, especially during voice channel sessions where peers join and leave frequently.

**Where:** Every `dispose()`, `close()`, or `stop()` call in:
- `lib/src/core/services/voice_channel_service.dart` -- `closePeer()`, `closeAll()`
- `lib/src/core/services/voice_service.dart` -- `endCall()`, `toggleVideo()`
- `lib/src/core/services/screen_share_service.dart` -- `close()`
- `lib/src/core/services/webrtc_service.dart` -- `_cleanupConnection()`

**Correct approach:** Always `await` every dispose/close/stop call. When disposing multiple resources, await each individually. Exception: in `closeAll()` where many peers are cleaned up, use `Future.wait()` or sequential awaits.

### TURN ICE config must split URIs into separate entries

**Rule:** Each TURN URI must be its own `IceServer` entry in the ICE configuration. Never pass multiple URIs in a single entry's `urls` array.

**Why:** flutter_webrtc's native `CreateIceServers` implementation has a single `uri` field per `IceServer` struct (not `urls` plural). If you pass multiple URIs in a single entry, only the first is used. This silently drops TURN-over-TCP or TURN-over-TLS fallback URIs, causing connectivity failures for users behind strict firewalls.

**Where:** `lib/src/core/services/ice_config_provider.dart` -- where TURN credentials from the relay are mapped to the ICE configuration passed to `createPeerConnection()`.

**Correct approach:** Map each URI to its own entry:
```dart
final iceServers = turnUris.map((uri) => {
  'urls': [uri],
  'username': username,
  'credential': credential,
}).toList();
```

### flutter_webrtc device selection uses sourceId, not deviceId

**Rule:** For ALL input device selection (audio AND video), use `sourceId` in the optional constraints array. The `deviceId` constraint key is silently ignored by flutter_webrtc native.

**Why:** The native flutter_webrtc implementation on desktop reads `optional[].sourceId` for device selection. The `deviceId` key (which is standard in the WebRTC spec for browsers) is not mapped in the native code. Using `deviceId` silently falls back to the system default device.

**Where:** Every `navigator.mediaDevices.getUserMedia()` call:
- `voice_channel_service.dart:startAudio()` -- microphone capture
- `voice_channel_service.dart:startCamera()` -- camera capture
- `voice_service.dart:_startLocalAudio()` -- DM call mic
- `voice_service.dart:_startCamera()` / `toggleVideo()` -- DM call camera

**Correct approach:**
```dart
{'audio': {'optional': [{'sourceId': deviceId}]}}
{'video': {'optional': [{'sourceId': deviceId}], 'width': 640, 'height': 480}}
```

### Forked flutter_webrtc: a desktop capture carries no audio

**Rule:** On Windows and Linux `getDisplayMedia` answers with a video track only, whatever its `audio` constraint asks. A share's sound is the capture helper over `0x03`, or beside it the `ShareSound` track (rules_media_calls "Screen share"), never an audio track of the capture. Do not bring upstream's audio block back in a merge: #2060 (Windows, `application_loopback_capturer`) and #2115 (Linux, PulseAudio) are both left out (`HOLLOW_FORK.md`), guarded by `test/share_audio_track_test.dart`.

**Why:** Upstream's block kept ONE capturer without a lock. A stream's dispose (platform thread) and the capturer's `OnStop` (signaling thread) both stopped it, which aborted the app on the first source switch (measured Dec 21, 2026, in a live call on Windows), and ending the old capture silenced the new one on both platforms. Its sound is plain system loopback for an entire-screen share, so it also carries the call's voices. Before libwebrtc m150 `stream->AddTrack` on that track crashed the sender iteration as well; since m150 it does not.

### Forked flutter_webrtc: rebuild cache invalidation

**Rule:** When iterating on the forked `flutter_webrtc` native C++ code, delete `build/windows/x64/plugins/flutter_webrtc/` before rebuilding. Always build `--release` if testing from the Release folder.

**Why:** CMake's incremental build does not always detect changes in plugin native code. The stale cached `.obj` files cause the old code to be linked. Debug and Release builds use different DLL paths -- running debug DLLs from the Release folder or vice versa causes silent wrong-code execution.

**Where:** Build system: `build/windows/x64/plugins/flutter_webrtc/` cache directory. Build command: `flutter build windows --release`.

---

## Relay Presence Gotchas

### `is_new` / `synced_peers` is NOT "this peer's socket is new" (2026-08-27)

`swarm.rs`'s `WsEvent::PeerJoined` handler runs most of its work under
`let is_new = synced_peers.insert(peer_id)`. That set means "have we synced
with this peer AT ALL this session". It is cleared for our own disconnect, and
per-peer only on `WsEvent::PeerLeft` or a `RoomMembers` vanish diff.

**The relay broadcasts `PeerLeft` only for a CLEAN leave.** A pulled adapter or
a DNS failure closes the socket with nobody told (verified in a field log: zero
`PeerLeft` lines for a peer gone 26 seconds). So a peer that dropped and came
back reads `is_new == false` and skips the entire cascade — and that peer is
the one that needs it most, because its own `WsEvent::SessionLost` purged its
state.

**Anything that must run when a peer COMES BACK belongs OUTSIDE that guard.**

What it cost: the voice mesh's presence re-announce sat inside it.
`WsEvent::SessionLost` purges every remote peer from
`voice_channel_participants`, that set gates EVERY inbound VC signal
(`is_vc_participant`), and nothing else refills it — so a reconnected node
could SEND voice signals and never receive one. `BLOCKED VC SDP offer from
non-participant` on the side that was asking for the rebuild.

### A seat may reach a device before it can place us (Dec 22)

Seen in the app: C joins a server while A and B sit in a voice room there. A tells C its seat a
second later, C's view does not place A yet, so C drops it as "not a member". B's view does not
place C yet, so B tells nobody. Both announces happen only on arrival (`PeerJoined`,
`RoomMembers`), so nothing was ever said again: C entered, showed an empty room and refused every
offer as "from non-participant", while A and B saw C seated. Any order of the two views could do
it: a roster not here yet, a `MemberAdded` still on its way, a label or role that opens a
restricted channel, a meeting commit a member had not merged.

Three rules in `node/voice_seats.rs` heal it, none with a new wire message:
1. **Told once it may hear.** `SeatBook::told` holds, per seat of ours, the listed devices that
   heard it. The 500 ms sweep tells every listed device not in it that passes `may_hear_our_seat`
   now (32 a sweep). Only for rooms whose `members` arrived on this socket, and not until 3 s after
   we show again: a list kept through a drop or while hidden names devices gone since (R-ME-14).
   The relay answers `active` with a fresh `members` ONLY for rooms whose presence changed
   meanwhile, so "wait for the next list" waits for ever in a quiet room. A drop or a time off
   screen empties `told`: the others took our seat away with our `peer_left`.
2. **Heard too early waits.** `hold_early` keeps a refused join for 60 s and the sweep judges it
   again with the SAME `join_refusal`. Never kept: a device its roster removed, a bare master id, a
   room we are not in. A leave, a departure, our own leave or a lost session forgets it.
3. **A join is answered** with our own seat, to that device alone, when it newly seats it in the
   channel we sit in, or when the device came back to the room while we still showed its old seat
   (`SeatBook::returned`): the relay says no `peer_left` for an app that died and logged in anew,
   so a set insert alone calls that join old news. The answer seats us there and may earn one
   answer back, then both know: at most one each way, never a loop. This is what heals a 0.15.2
   peer, which drops an early announce for good.

A meeting's own join rides its group alone, so it marks nobody as told and the sweep sends each
seated device an Olm copy: a member an epoch behind keeps it until it merges the commit.

Seats of a server we are out of go too (`unqualified_seats`, no state held = every remote seat
leaves, Dart hears `VoiceChannelLeft`). Until Dec 23 they stayed: a member kicked and back dialed
whoever sat there before, that offer reached nobody, and when they really sat down the dialer took
its dead leg for the live one, so they stayed silent to each other (seen in the app, only when the
returning member's id is the lower one, since that side dials).

Mixed rooms: two updated devices heal whoever was early. An updated joiner beside a 0.15.2 member
heals when that member's announce came (it waits here); if the 0.15.2 member could not place the
joiner on arrival it says nothing until either reconnects. A 0.15.2 joiner beside updated members
heals when it enters the voice room (rule 3).

### A resumed session must say its voice seat again (Dec 2)

Resumable sessions flip the asymmetry above. The relay's presence follows the SOCKET
(`enter_grace`: every room hears `peer_left` at the drop, `peer_joined` at the resume) while
delivery follows the session, so the side that stayed runs `PeerLeft` and drops the peer's voice
seat, and the side that resumed hears only `Suspended`/`Resumed` and keeps everything. The
stayer's `PeerJoined` re-announces ITS seat; nothing made the resumer re-announce its own, so the
stayer refused every VC signal from it for the rest of the call (`BLOCKED VC screen watch /
SDP offer / ICE from non-participant`).

The hook is the relay's FRESH `members`, never `Resumed` itself: the list we kept through the
drop names devices that left meanwhile (a carry to one is buffered and wakes its phone) and
misses devices that came. So `Resumed` only marks the rooms where we hold a seat, the next
`RoomMembers` for each consumes the mark and announces to that list (MLS + leafless Olm, J3/D4),
and every `RoomMembers` also tells each `arrived` device, which covers a `SessionLost` (the
stayer heard `peer_left`, our fresh session hears only `members`) and a device that came during
our grace. Nothing goes while our session is hidden; the mark waits. Meetings (`conf:{id}`)
judge by group seating, and a seat key is `{room}:{channel}` with a colon INSIDE the room, so
strip the room as a prefix, never split at the first colon (it silently skipped every meeting).
Anything else a peer drops on our `PeerLeft` and needs from us again belongs on the same hook,
unless the stayer asks for it on `PeerJoined` (the sibling call state does:
`SiblingCallState { ask: true }`).

### Reconnect tests must drop the socket SILENTLY

`MockRelay::set_online(peer, false)` broadcasts `PeerLeft` to everyone, which
clears `synced_peers` and makes `is_new` true. That is the POLITE disconnect
and the one case the bug above does not occur in, so it can never catch this
class. Use `MockRelay::drop_socket_silently(peer)` instead — it kills the
socket and tells nobody, mirroring the field.

## File Transfer Gotchas

### A pushed file stream cannot be declined mid-flight (issue #41)

**Rule:** Never add a "decline" wire message expecting it to cancel a push in flight, and never rely on receiver-side signaling to save already-pushed bytes. The only way to keep bytes off the wire is to decide BEFORE the push — which is what pre-negotiation does (0.9.4): receivers advertise `auto_dl_pref` on DM-room join, senders consult `peer_auto_dl` and send a metadata-only header to gated devices.

**Why:** `ws_stream_send` queues the ENTIRE file into the unbounded WS command channel within a single event-loop turn; any response from the receiver is processed after the last chunk is already queued. For old senders (no advert received), the receive gate still: (a) prevents all PULL transfers before any request (Dart sweeps + share auto-start), (b) discards pushed bytes on arrival (metadata kept, `declined_file_ids` RAM set, `FileFailed("auto_download_off")` sentinel pins the Dart UI on its Download button). Progress must be suppressed in BOTH runtimes — the Rust stream-progress poll AND `webrtc_provider.dart`'s data-channel receive (which reports progress from Dart, bypassing anything Rust does). Full architecture: memory `project_autodownload_gate`.

### ffmpeg flags must be tested against the BUNDLED minimal build

**Rule:** Any new flag in an ffmpeg invocation (`VideoThumbnailService`, audio transcode/probe, voice recorder) must be verified against `vendor/ffmpeg`'s minimal build, never a system ffmpeg.

**Why:** The minimal build (`--disable-everything --enable-small`) rejected `-pred mixed` outright and has no `webp` muxer (output format can't be guessed from a `.webp` extension — needs explicit `-f image2 -update 1`). This silently killed every video thumbnail/dimension/poster extraction for months; the failure log truncated stderr from the head, showing only the version banner. Error logs for subprocess ffmpeg must log the stderr TAIL. See memory `project_ffmpeg_minimal_build`. Its only video filter is `scale` (no `thumbnail`, `blackframe`, `signalstats`, `select`, `fps`), so a choice that needs pixel statistics samples tiny WebP frames with output `-r` and measures them in Dart (the video poster, wiki `services_media_storage`). A system ffmpeg is no stand-in either way: Homebrew's 9.x has no `libwebp` encoder at all.

### Explicit file requests carry a receipt that bypasses the server's size cap

**Rule:** Every explicit pull (`NodeCommand::RequestFile`) records `requested_file_receipts[fid]`; the answering FileHeader bypasses the auto-download gate and is judged against the larger of the server limit and the send limit, so a file a lowered limit would refuse still downloads. Since Hollow Share was removed (Nov 2026) nothing over the send limit downloads at all; `files.share_ref_json` is never read.

### Portable mode: the data folder is `hollow_data`, never `data`

**Rule:** Portable detection (marker next to the exe) pins the data root to `<exe dir>/hollow_data`. The Flutter runner already ships a `data\` folder next to the exe — naming collision would corrupt the runner assets. Markers accepted: `portable.txt`, `portable.txt.txt` (Explorer hidden-extensions trap — a real user hit this), bare `portable`, an existing `hollow_data/` holding `identity.key` or `identity.device` (a database alone is not an identity: 0.12.1 to 0.14.1 shipped a stray `hollow_data/messages.db` and every updated copy went portable on it, #155), or `--portable`. The plain release zip and the installer must NEVER include the marker or any profile data (it would detach existing users from their APPDATA profile); only `-portable.zip` ships `portable.txt`. `build_release.ps1` refuses such a Release folder (`release_payload_guard.ps1`), `hollow.iss` excludes it, and the updater never installs a `hollow_data/` entry or a marker beside the exe (`never_installed`). See memory `project_portable_mode`.

### Sender-side FileCompleted emit is required

**Rule:** Any new field added to `FileHeader`/`StoredFile` will be missing from the sender's UI unless the send path also emits `NetworkEvent::FileCompleted`.

**Why:** The sender's UI initially displays an optimistic `FileAttachment` built by Dart's `addFileMessage`. This optimistic attachment may have wrong dimensions, no video thumbnail reference, or missing metadata. The `FileCompleted` event tells Dart to reload the file metadata from the database (where the real values were persisted during the send). Without this event on the sender side, the optimistic data persists in the UI.

**Where:** `rust/hollow_core/src/node/file_handler.rs:handle_send_file()` -- step 9 in the flow. The emit occurs when `keeps_copy` is true (every file the vault will not hold, and voice notes).

**Correct approach:** When `keeps_copy` is true in `handle_send_file()`, always emit `NetworkEvent::FileCompleted { file_id, file_name, ext, width, height, ... }` after persisting file metadata. The Dart `FileCompleted` handler updates the file attachment in the chat provider.

### Early arrival race condition: WebRTC bytes before FileHeader

**Rule:** WebRTC binary data can arrive before the MLS-encrypted FileHeader. The system must handle this out-of-order arrival.

**Why:** WebRTC data channel transfer starts immediately when the connection is established. MLS decryption is slower than data channel delivery. If the system discards early-arriving bytes, the file transfer fails silently.

**Where:**
- `swarm.rs` -- `early_file_streams: HashMap<String, (PathBuf, u64, String)>` state variable
- `file_handler.rs:handle_completed_stream()` -- stores in `early_file_streams` when no `PendingFileStream` exists
- `file_handler.rs:handle_envelope_file_header()` -- checks for early arrivals after registering `PendingFileStream`
- `swarm.rs` DM FileHeader handler -- same early arrival check

---

## Message Signing Gotchas

### Canonical signing payload must be used at ALL signing sites (v2 since 0.8.3)

**Rule:** All message signing MUST go through `crypto_handler::sign_message_versioned(..., &SignedExtras, text)` and all verification through `verify_message_signature_v2` / `check_backfill_signature`. Payload is v2 ONLY since 0.8.5: `hollow-msg2:{type}:{context}:{sender}:{ts}:{mid}:{reply_to}:{file_id}:{order_us}:{lp_digest}:{text}`, or v3 `hollow-msg3:...:{lp_digest}:{album}:{text}` iff `SignedExtras.album` is present (album messages; the verifier picks the format from the received extras, never both, and rejects an album failing `is_album_id_shape`). Every carrier (wire payloads, sync items, rows, proofs) must keep `album` or an album item verifies as stripped. The legacy v1 fallback was REMOVED — never add one back; a verifier that accepts a weaker payload is a downgrade oracle (the attacker picks the format, so every field v1 omits stays graftable). The v1 builder survives only as `#[cfg(test)]`. Since 0.15 the `mid` slot also names its author: a `ch`/`dm` signature over an m1 id not minted for (signer master, context) is refused by signer and verifier alike (`mid_commit`, HOL-SEC-300), so ids come only from `mid_commit::mint` (Dart: the mint FFIs), never a random string.

**Why:** The verification side reconstructs the same payload — including the structured extras, from the same wire/row fields it persists — and checks the signature against it. Any signing site that constructs the payload differently, or any carrier path that LOSES an extras field (order_us defaulted to ts*1000, lp_digest missing from a sync item), makes verification fail: the message shows UNVERIFIED at best, and sync backfill DROPS it as Forged at worst.

**Where:**
- `rust/hollow_core/src/node/message_ops.rs:handle_send_message()` -- DM signing (type="dm", context=peer_id, extras from the wire envelope)
- `rust/hollow_core/src/node/message_ops.rs:handle_send_channel_message()` -- channel signing (type="ch", context="sid:cid")
- `rust/hollow_core/src/node/file_handler.rs:sign_file_message()` -- file message signing (extras: mid + file_id + order_us)
- Edit/delete signing binds the row's FULL extras (`RowExtras::load_*`); deletes use `"dm-delete"` / `"ch-delete"` types to prevent replay
- Reaction signing uses a DIFFERENT format: `"reaction:{mid}:{emoji}:{ts}"` / `"unreaction:{mid}:{emoji}:{ts}"` — live-REQUIRED since 0.8.3 (`reaction_sig_rejected`)
- Message Proof: `verify_message_proof_v2` FFI builds the payload in Rust from the DB row; only `verify_proof_section.dart` (external proof files) mirrors the grammar in Dart

### Sync `hidden_at` applies ONLY with the author's deletion proof (REJECT-ABSENT, 0.8.4)

**Rule:** A `hidden_at` arriving on a sync item is applied ONLY when its `hidden_sig`/`hidden_pk` verify as the AUTHOR's own `"ch-delete"`/`"dm-delete"` signature, reconstructed from the RECEIVER's row (`message_ops::apply_verified_channel_deletion` / `apply_verified_dm_deletion`). Absent proof = the flag is DROPPED — there is deliberately NO tolerate-absent fallback (omitting the sig would reopen the hole). Never call the bare `set_*_message_hidden` from a sync path.

**Why:** A bare hidden flag in a sync batch is a forge-a-deletion / censorship primitive: any sync responder could hide arbitrary messages on the victim. Deletes are SELF-ONLY, so verification is a plain author-signature check — but the author MUST be derived from the receiver's row (channel: `get_channel_message_sender` → resolve; DM: `get_dm_message_is_mine` picks signer/ctx), never from item fields the responder controls: trusting the item's `mine` flag would let a friend "delete" YOUR message with THEIR own valid signature.

**Where:**
- Build (attach proof): `message_ops::deletion_proof_fields()` reads `message_deletions` via `store.load_deletion_proof()`; sites: `sync_handler.rs:channel_sync_items`, `swarm.rs:build_dm_sync_items`
- Apply (verify + store-forward): `sync_handler.rs:apply_sync_item_extras` and the swarm.rs ChannelSyncBatch / DmSyncBatch / DmSiblingSyncBatch arms — all through `apply_verified_*_deletion`, which also ADOPTS the proof (`set_*_hidden_verified`) so the deletion keeps propagating under reject-absent
- Accepted cost: pre-signing (unsigned) legacy deletions no longer propagate through sync; since 0.8.5 v1 delete sigs no longer verify either

### Dart timestamps must be hydrated from Rust's signed value

**Rule:** Dart timestamps for messages MUST be hydrated from the timestamp in `NetworkEvent::MessageSent` / `ChannelMessageSent`, NOT from `DateTime.now()`.

**Why:** The timestamp is embedded in the signing payload. Rust generates the timestamp (`SystemTime::now()` as millis-since-epoch) and includes it in the signed string. If Dart uses its own `DateTime.now()`, there will be a millisecond-level discrepancy. When the Dart side later tries to verify the signature using its own timestamp, verification fails because the payload string does not match.

**Where:**
- Dart: the event handler for `MessageSent` / `ChannelMessageSent` in `event_provider.dart` must update the optimistic message entry with the `timestamp` from the event
- Rust: `message_ops.rs` emits the Rust-generated timestamp in the event

**Correct approach:** When Dart creates an optimistic message, it may use a placeholder timestamp. Upon receiving `MessageSent` from Rust, Dart MUST replace the placeholder with the Rust-provided timestamp. This timestamp is the one embedded in the signature.

---

## UI Gotchas

### Never use raw OverlayEntry inside SelectionArea

**Rule:** Never use `OverlayEntry` directly when the widget tree contains a `SelectionArea` ancestor. Use `showDialog` with `barrierColor: Colors.transparent` instead.

**Why:** `SelectionArea` intercepts gesture events (tap, long press, drag) for text selection. Raw `OverlayEntry` widgets are part of the overlay stack but still receive gesture events through `SelectionArea`'s hit-testing. This causes taps on overlay content (menus, tooltips, popups) to be intercepted by `SelectionArea`, making them unresponsive or triggering text selection instead.

**Where:** Any overlay-based popup (context menus, dropdowns, pickers) that appears within a `SelectionArea` ancestor. The chat pane has `SelectionArea` at its root for message text selection.

**Correct approach:** Use `showDialog(barrierColor: Colors.transparent, ...)` which creates a new route that sits above `SelectionArea` in the widget tree. The dialog route has its own gesture arena that does not conflict with `SelectionArea`.

**In practice:** this is why `showHollowMenu` (`components/hollow_menu.dart`, issue #61) uses a transparent-barrier `showGeneralDialog` for EVERY context menu rather than picking a host per call site. It also buys outside-click dismissal, Escape and a focus scope for free.

### A context menu opened from a bare onSecondaryTapUp is a MOUSE-ONLY feature

**Rule:** open every context menu through `ContextMenuTarget` (`components/hollow_menu.dart`), never by calling a
`show*Menu(` opener straight from `onSecondaryTapUp`. CI-guarded by
`test/context_menu_keyboard_route_guard_test.dart`.

**Why:** right click is a POINTER route. Several of these menus own actions that exist nowhere else in the UI —
folder membership, "mark all DMs as read", the per-peer voice volume — so a mouse-only menu is a mouse-only
FEATURE. `ContextMenuTarget` handles the right click AND adds Menu / Shift+F10 while the wrapped control has
keyboard focus (a scoped `Shortcuts`, so it never fights `appShortcutsProvider`) plus a "Show menu"
`CustomSemanticsAction` for screen readers.

**Placement matters:** the wrapper must sit ABOVE the control's `HollowFocusRing`. `Shortcuts` only fires when
focus is inside its subtree, so wrapping below the focus node silently gets you the right click and nothing
else. In `_ServerIcon` / `_BottomServerIcon` that means wrapping the finished icon, after the tooltip and
semantics, not the inner `GestureDetector`.

### markDmSeen(peer, null) is a silent no-op

`UnreadNotifier.markDmSeen` (and `markChannelSeen`) return immediately when `latestMessageId` is null. Anything
that only knows a PEER has to resolve a watermark first, which is what `markDmSeenLatest` does (live
`dmLatestId` → `storage_api.loadMessages(limit: 1)` → drop an orphaned count). `openDmConversation`'s trailing
`markDmSeen(peerId, null)` has therefore never cleared anything; the DM panes do the real marking. See
`providers_server.md`.

### A context menu must dismiss before it acts

**Rule:** Pop the menu by route IDENTITY (`ModalRoute.of(context)`), then run the row's action in a `postFrameCallback`.

**Why:** `Navigator.pop()` is a guess that the menu is the topmost route, and rows routinely open a dialog of their own. Running the action synchronously races the pop, so the menu can end up sitting BEHIND the dialog it opened -- visible, inert, and still showing pre-edit values.

### A menu builder's ref is NOT the caller's ref

**Rule:** name the second parameter of a `showHollowMenu` builder `menuRef` (watch-only) and let actions capture the caller's `ref`. CI-guarded by `test/menu_builder_ref_guard_test.dart`.

**Why:** the builder runs inside the menu route's own `Consumer`, which is DISPOSED once the menu closes -- and menus deliberately close before their actions run. Naming it `ref` shadows the caller's longer-lived ref, so every action closure captures the doomed one, `ref.read` throws inside an async gap, the exception goes to the zone handler, and the row silently does nothing. Ref-free rows keep working, which makes it look like a per-feature bug rather than one systematic one.

### An animated popup must stop taking pointers when its exit starts

**Rule:** wrap the whole overlay entry (dismiss barrier included) in an `IgnorePointer` gated on "exiting" -- `PopupAnimationController.wrapEntry` does this for the emoji/GIF/sticker pickers, and the profile card popup gates its Stack on `_dismissing`.

**Why:** the barrier stays mounted, full screen and on top for the length of the exit animation, so a click that dismisses a popup and a click on the button that reopens it arrive well inside the exit's 100 ms of each other and the second one lands on a corpse. Invisible before the pickers had exit animations, because teardown was instantaneous.

Related: `FadeTransition` drops its subtree from the SEMANTICS tree at opacity 0 while `Opacity` still passes hit tests, so an entering popup is clickable but invisible to screen readers. Pass `alwaysIncludeSemantics: true`.

### Never wrap SelectionArea AROUND a scrolling message list

**Rule:** Scope selection to the ROWS whenever the interface scale is not 100%. `reversedChatList` (and `archive_message_list.dart`) branch on `selectionMustBeScopedToRows(context)` and wrap each row in `chatSelectionArea()` instead of the list.

**Why:** Flutter 3.44's `_ScrollableSelectionContainerDelegate` (`widgets/scrollable.dart`) infers the selection edge by adding the scroll delta in LOCAL space — `box.localToGlobal(local.translate(deltaToOrigin))` — then subtracting the same delta in GLOBAL space. Our root `UiScale` transform sits between the two, leaving an error of `scrollOffset * (scale - 1)`: exactly zero at 100%, growing with how far back the conversation is scrolled. Once that phantom edge lands in the 100px auto-scroll zone, `EdgeDraggingAutoScroller` starts, and NOTHING stops it on pointer-up (only a `pending` child result or `dispose` call `stopAutoScroll`). Issue #35: a plain left-click jumped the chat; a drag toward the top edge never stopped. Scoping selection to the row removes the Scrollable from between the `SelectableRegion` and the selectables, so the delegate never exists.

**Cost:** no cross-message drag-selection, which is why it is spent ONLY when scaled — at 100% the list keeps one SelectionArea. Revert to the unconditional wrap once upstream fixes the transform math.

**Testing it:** the list must be scrolled by DRAGGING. `ItemScrollController.jumpTo` re-anchors `ScrollablePositionedList` and leaves `position.pixels` near zero, and the error is proportional to exactly that number — a jumpTo-based setup reproduces nothing and gives a false all-clear. Guard: `test/widget/chat_selection_autoscroll_test.dart`.

### SelectionArea steals TextSpan taps

**Rule:** Use `WidgetSpan` + `GestureDetector` instead of `TextSpan` with `recognizer` inside `SelectionArea`.

**Why:** `SelectionArea` overrides `TextSpan.recognizer` gesture handlers. Tappable text spans (links, mentions, etc.) become non-functional inside `SelectionArea` because the selection gesture always wins.

**Where:** Message bubbles that contain tappable inline elements (URLs, @mentions, custom links) within `SelectionArea`.

**Correct approach:** Wrap tappable content in `WidgetSpan` containing a `GestureDetector`. `WidgetSpan` participates in hit testing independently of `SelectionArea`'s text selection machinery.

### WindowTitleBar must be in MaterialApp.builder, NOT inside HollowShell

**Rule:** `WindowTitleBar` lives in `MaterialApp.builder` (above Navigator), not inside `HollowShell`.

**Why:** If `WindowTitleBar` is inside `HollowShell` (which is inside Navigator), dialogs and overlays (which are rendered above the Navigator in the overlay stack) block the title bar. Users cannot drag, minimize, maximize, or close the window while any dialog is open. This is a showstopper UX bug.

**Where:**
- `lib/src/ui/app.dart` -- `MaterialApp.builder` wraps the navigator child in a `Column` with `WindowTitleBar` at top
- `lib/src/ui/shell/window_title_bar.dart` -- the title bar widget
- The Navigator child is wrapped in `ClipRect` so nothing painted by a route bleeds into the title bar area (it once contained the dialog backdrop blur, removed in design sweep 8)

**Correct approach:** Keep `WindowTitleBar` in `MaterialApp.builder`. Wrap the navigator child in `ClipRect`. Never move the title bar into `HollowShell` or any widget below the Navigator.

### showHollowDialog overlays need a Material ancestor

**Rule:** `showHollowDialog` content must have a `Material` ancestor for any `Text` widgets, otherwise they render with yellow debug underlines.

**Why:** Flutter's `Text` widget requires a `DefaultTextStyle` ancestor (provided by `Material` and `Scaffold`). Dialog overlays created with `showGeneralDialog` or `showDialog` may not have a `Material` widget in their subtree if the dialog content is custom. Without it, text renders with yellow double-underline decoration (Flutter debug indicator for missing `DefaultTextStyle`).

**Where:** Any custom dialog content passed to `showHollowDialog()` in `lib/src/ui/components/hollow_dialog.dart`.

**Correct approach:** Wrap dialog content in a `Material(type: MaterialType.transparency, child: ...)` or ensure the dialog builder provides a `Material` ancestor.

### Sentinel pattern in scrollable_positioned_list

**Rule:** The message list uses `scrollable_positioned_list: ^0.3.8` with `itemCount: messages.length + 1`. The `+1` is a sentinel item. Do not remove this package or the sentinel.

**Why:** The sentinel item (an empty `SizedBox` or loading indicator at index 0) serves as the scroll anchor for the "load more" trigger. `ScrollablePositionedList` does not support standard `ScrollController` -- it has its own `ItemPositionsListener`. The sentinel pattern lets the list detect when the user has scrolled to the top (item 0 is visible) and trigger pagination.

**Where:** `lib/src/ui/chat/channel_chat_pane.dart` and `lib/src/ui/chat/chat_pane.dart` -- the message list builders.

### Use AnimatedOpacity, never Opacity widget

**Rule:** Use `AnimatedOpacity` for per-item opacity changes. Never use the raw `Opacity` widget.

**Why:** `Opacity` forces the child subtree into its own compositing layer on every frame, which is expensive. `AnimatedOpacity` is GPU-composited and only creates a layer when the opacity is actually animating or is not 1.0. The performance difference is measurable in lists with many items.

**Where:** All widgets in `lib/src/ui/` that need opacity-based visibility or fade effects.

### Popup anchors must be in OVERLAY space, not window space

**Rule:** Anything that hands a position to an `OverlayEntry` goes through `overlayAnchorOf(context)` / `overlayPositionOf(context, details.globalPosition)` (`lib/src/ui/components/overlay_anchor.dart`). Never a bare `renderBox.localToGlobal(Offset.zero)`, never a raw `details.globalPosition`.

**Why:** the interface scale (`UiScale`, issue #20) puts a `Transform` between the window and the Navigator, so "global" coordinates and the coordinate space an `Overlay` child is positioned in differ by the zoom factor. At 150% a popup anchored with raw global coordinates lands half a screen from its button. The helpers resolve the same `Overlay.of(context)` the popup helpers insert into, so anchor and entry always share one space — and at 100% they return exactly what the old code did, which is why the conversion was safe to do wholesale.

**Where:** 15 sites (the guest context menu went with public channels) — tooltip, profile card, server folder, download manager, emoji picker + emote context menu, message action bar, both volume popups, composer emoji anchors. `message_action_bar.dart` and `share_volume_control.dart` already passed `ancestor: overlayBox` and were correct all along.

**Verified NOT affected (do not re-chase):** `DragUpdateDetails.delta` is already child-local under a transform, `CompositedTransformFollower`/`LayerLink` are transform-aware, and `Slider` maps the pointer through `globalToLocal`.

### A root-level Transform must measure its SLOT, not the window

**Rule:** `UiScaleBox` sizes its child from `LayoutBuilder` constraints, never `MediaQuery.size`.

**Why:** on desktop it lives in `Column[WindowTitleBar(32px), Expanded(ClipRect(UiScale))]`, so its paintable slot is 32px shorter than the window. Sizing from the window-level MediaQuery laid out 32px too much app and painted it past the bottom edge — the entire bottom dock disappeared at every scale except 1.0 (where the pass-through path skips the transform, which is what made it look like the feature "only broke at some values"). A constant offset that does not vary with the scale factor is the tell: look for a fixed-size sibling.

**Where:** `lib/src/ui/components/ui_scale.dart`. Pinned by "fills the slot it is given, not the whole window" in `test/widget/ui_scale_test.dart`.

### HollowTooltip: always use _dismiss() pattern

**Rule:** HollowTooltip must use the `_dismiss()` pattern for closing -- immediate overlay removal with no reverse animation.

**Why:** Reverse animations on tooltips cause visual artifacts when the cursor moves quickly between adjacent tooltip targets. The old tooltip lingers while the new one appears, creating overlapping tooltips. Immediate removal prevents this.

**Where:** `lib/src/ui/components/hollow_tooltip.dart`.

---

## Build and Deploy Gotchas

### flutter_rust_bridge codegen must run from project root

**Rule:** Always run `flutter_rust_bridge_codegen generate` from the HOLLOW project root with explicit args. Never `cd` into `rust/hollow_core/` first.

**Why:** The codegen tool resolves paths relative to the current directory. If run from inside `rust/hollow_core/`, the `--dart-output` path resolves incorrectly, and the tool may fail to find the Dart project structure or generate bindings in the wrong location.

**Where:** Project root `C:\Users\Jabun\Documents\Coding\HOLLOW\`.

**Correct command:**
```bash
flutter_rust_bridge_codegen generate --rust-input "crate::api" --rust-root "rust/hollow_core" --dart-output "lib/src/rust"
```

### Debug vs Release DLL mismatch

**Rule:** Always build with `--release` if testing from the Release folder. The user (Vitalik) runs from the Release folder.

**Why:** Debug and Release builds produce different DLLs in different output directories. If a debug build is done but the app is launched from the Release folder, it loads the stale Release DLL. The stale DLL does not include the latest code changes, causing mysterious bugs where "the fix isn't working" even though the code is correct. This has caused hours of debugging time.

**Where:** Build command: `flutter build windows --release` or `flutter run -d windows --release`. Output directories: `build/windows/x64/runner/Debug/` vs `build/windows/x64/runner/Release/`.

**Correct approach:** Always match the build mode to the test folder. When in doubt, build release. Delete `build/windows/x64/plugins/flutter_webrtc/` when iterating on the forked native plugin.

### SwarmContext struct is intentionally avoided

**Rule:** Do NOT consolidate swarm state variables into a single `SwarmContext` struct. Each handler function takes individual state variables as parameters.

**Why:** Rust's borrow checker prevents mutable borrows of individual fields when they are behind a single `&mut SwarmContext` reference. Crypto helper functions need mutable access to `olm`, `mls`, and `crypto_store` while other code holds references to `server_states`, `ws_room_peers`, etc. With a single struct, the borrow checker would require splitting borrows (which is fragile and verbose) or using interior mutability (which adds runtime overhead and complexity).

**Where:** `rust/hollow_core/src/node/swarm.rs` -- all ~40 state variables are individual `let mut` bindings in `run_event_loop()`. Every handler in `sync_handler.rs`, `message_ops.rs`, `file_handler.rs`, `voice_handler.rs`, `social.rs`, `vault_ops.rs`, and `gossip_relay.rs` takes individual parameters.

### New MessageEnvelope variants go in handle_envelope_* per module

**Rule:** New `MessageEnvelope` variants must be handled in the appropriate module's `handle_envelope_*()` function. `swarm.rs` only delegates to these functions.

**Why:** `swarm.rs` is already ~6,200 lines. Adding more match arms directly in swarm.rs makes it harder to navigate, understand, and maintain. The modular extraction pattern keeps domain logic in focused files while swarm.rs remains a thin dispatcher.

**Where:**
- `sync_handler.rs` -- `handle_envelope_crdt_op()`, `handle_envelope_sync_req()`, `handle_envelope_sync_resp()`, `handle_envelope_channel_sync_req()`, `handle_envelope_channel_sync_batch()`, `handle_envelope_server_delete()`, `handle_envelope_member_kick()`, `handle_envelope_channel_probe()`, `handle_envelope_channel_probe_resp()`
- `file_handler.rs` -- `handle_envelope_file_header()`, `handle_envelope_broadcast_meta()`
- `message_ops.rs` -- message-related envelope handling
- `swarm.rs` -- the MLS decrypt match block dispatches to these

---

## Privacy Gotchas

### Link previews are sender-side only

**Rule:** Receivers MUST NEVER make HTTP requests to URLs found in messages. Link preview data (title, description, thumbnail) is generated by the sender and embedded in the message.

**Why:** If receivers fetched link previews, every URL sent in a message would trigger HTTP requests from all recipients. This leaks IP addresses to the URL's server, reveals which users are in the chat (via timing correlation), and can be exploited for tracking (unique URLs per message). It also enables denial-of-service by sending URLs that trigger expensive server responses.

**Where:**
- Sender: `rust/hollow_core/src/node/link_preview.rs` -- fetches preview data before sending
- Sender: `message_ops.rs:handle_send_message()` and `handle_send_channel_message()` -- includes `link_preview` in the message envelope
- Receiver: Dart message bubble renders the embedded preview data without fetching anything

**Correct approach:** All link preview HTTP requests happen on the sender's machine before the message is sent. The preview data (title, description, image bytes, URL) is serialized into the message payload. Receivers display the embedded data directly. Never add any HTTP request triggered by receiving a message URL.

---

## Database and Persistence Gotchas

### serde(default) on ALL new persisted fields (repeated for emphasis)

This is the single most dangerous gotcha in the codebase. It has caused data loss in the past (servers vanishing from the UI).

**Rule:** Every new field on a Rust struct that is serialized to SQLCipher MUST have `#[serde(default)]`.

**Why:** SQLCipher stores `ServerState` and other structs as JSON blobs. Existing rows were written without the new field. serde's default behavior is to fail deserialization when a required field is missing. This failure is not caught gracefully -- it causes the entire struct to fail to load, which means the server disappears from the user's view.

**Where:** `rust/hollow_core/src/crdt/server_state.rs` (ServerState), `rust/hollow_core/src/crdt/operations.rs` (CrdtOp, CrdtPayload), and any other struct that goes through `serde_json::to_string()` before being stored in SQLCipher.

**Testing approach:** Before committing a new field:
1. Build the app with the old code, create some test data (join a server, send messages).
2. Apply the new code with the new field.
3. Launch the app and verify all old data loads correctly.
4. If the field lacks `#[serde(default)]`, step 3 will show missing servers.

### HLC is serde(skip) and must be restored after deserialization

**Rule:** `ServerState.hlc` is `#[serde(skip)]`. After loading a `ServerState` from SQLCipher, `state.set_hlc()` must be called before creating any new CRDT operations.

**Why:** The HLC clock must advance monotonically. If it is not restored, the clock starts from zero, and all new operations have timestamps that collide with or are older than existing operations. This breaks CRDT convergence -- new operations may be ignored by peers who already have operations with higher timestamps.

**Where:** `rust/hollow_core/src/crdt/server_state.rs:set_hlc()`. Called after `serde_json::from_str::<ServerState>()` in the initialization path of `swarm.rs`.

---

## Cross-Cutting Couplings

### Channel visibility is cryptographically enforced via per-channel MLS subgroups (Option B, TEXT + VOICE)

**Rule (UPDATED 2026-06-22 — Option B Phase 1 TEXT + Phase 2 VOICE both live):** A RESTRICTED channel (`visibility != Everyone` or any visibility label, i.e. `ServerState::channel_uses_subgroup` = `ChannelInfo::restricted`) is MLS-encrypted under its OWN subgroup keyed `crate::crypto::subgroup_id(server, channel)` = `"{server}#{channel}"`, NOT the server-wide group. Only members whose role satisfies the tier hold the subgroup key, so a non-qualifying member never receives a decryptable copy. `Everyone` channels stay on the server-wide group (every channel is MLS since public channels went in 0.14.4).

**VOICE (Phase 2):** a restricted voice channel's SFrame media key is derived from the SUBGROUP `export_secret`, not the server group — a non-qualifying member can't derive it (decodes nothing) AND is rejected from joining outright (`handle_voice_channel_join` `can_see_channel` guard). `NetworkEvent::MlsEpochChanged` carries `channel_id: Option<String>` so Dart routes the key to that voice channel's cryptor; `voiceChannelProvider` caches SFrame keyed `(serverId, channelId)`. Mid-call demotion → subgroup remove-commit → MlsEpochChanged(cid) → forward-secrecy re-key for remaining participants + `auto_leave_invisible_voice_channels` hangs up the demoted member (runs on BOTH the plaintext AND MLS CrdtOp apply paths; Dart `_evictVoiceIfInvisible` is the belt-and-suspenders that calls `leaveChannel()`). VC participants key on the ROUTABLE WS sender, never the MLS leaf credential (multi-device: they differ → phantom participant).

**Subgroup coordinator** prefers the OWNER when online (always `can_see_channel` → one globally-agreed coordinator; avoids split-brain where two qualifying masters fork the group), else lowest qualifying online leaf-holder.

**Posting** is still NOT cryptographically enforced (authorization gate, not a confidentiality boundary).

**Where:** `MlsManager` (opaque-string group keys), `crypto_handler::send_mls_broadcast_topic`/`reconcile_subgroups_for_server`/`elect_subgroup_coordinator`/`request_subgroup_bootstrap`, `voice_handler.rs` (SFrame derivation + guard + auto-leave), `message_ops.rs` send sites, swarm.rs MLS handlers (KeyPackage/Welcome/Commit/decrypt resolve `channel_id`→group_key). Dart `visibleChannelsProvider`/`canPostInChannelProvider` are defense-in-depth + UX; `voiceChannelProvider._keyRoom` is NOT: it picks the key that seals our voice, camera and shares, so it asks the node by server id and treats unknown as restricted (HOL-SEC-316). See `project_per_channel_mls_subgroups` memory.

### Channel visibility/posting UI reactivity must defeat the CrdtStore write race (desktop + mobile)

**Rule:** A LIVE visibility/posting change propagates correctly via CRDT/MLS, but the UI providers must be refreshed reliably on the receiver. `event_provider.dart:_refreshServerState` reloads `channelListProvider` AND invalidates `serverChannelsProvider(id)` on a retry ramp (0/120/400/1000ms) — `get_server_channels` is a DB read that races the fire-and-forget `CrdtStore` write, so a single fixed delay was unreliable.

**Why:** `visibleChannelsProvider` depends only on `channelListProvider`; `canPostInChannelProvider` on `channelListProvider` + `myRole`/`myPermissions`. `channelListProvider` exists ONLY for the selected server — but mobile's Chats tab has NO selected server, so it can't help there. `serverChannelsProvider` (autoDispose family) is the per-server reactive source for mobile and was previously never invalidated on `ServerUpdated`.

**Eviction:** when the open channel leaves `visibleChannelsProvider`, desktop `hollow_shell` selects the next visible text channel (else clears to home); mobile `mobile_chat_route` pops to the Chats tab. Mobile `MobileChatRoute.initState` must `loadForServer` on open (Chats-tab entry leaves the provider stale), and the Chats-tab `_ChannelList` must role-filter like `visibleChannelsProvider` + react to `serverChannelsProvider`/`myRole`/`myPermissions`. NEVER `ref.invalidate` in `initState` (ProviderScope not wired → throws; defer to a post-frame callback). See `feedback_channel_visibility_posting_ui_reactivity` memory.

### Permission bitmask bit 3 is unused (gap)

**Rule:** Bit 3 (value 8, formerly `MANAGE_INVITES`) is unused and must not be reused without coordinating with existing permission data.

**Why:** `MANAGE_INVITES` was removed, but the bit position was not reclaimed. Existing `role_permissions` values in server states may have bit 3 set or unset depending on when they were created. Reusing bit 3 for a new permission would silently grant or deny that permission based on legacy data.

**Where:** `rust/hollow_core/src/crdt/operations.rs:Permission` -- bit constants. `rust/hollow_core/src/crdt/server_state.rs` -- permission checks.

### Kick/ban broadcast must collect targets BEFORE apply_op

**Rule:** When kicking or banning a member, the list of broadcast targets must be collected from `state.members.keys()` BEFORE calling `state.apply_op(&op)`.

**Why:** `apply_op()` for `MemberRemoved` and `MemberBanned` removes the target peer from the member maps. If targets are collected after `apply_op()`, the kicked/banned peer is no longer in the member list and will not receive the kick notification. Other peers may also be missed if the operation removes additional data.

**Where:**
- `rust/hollow_core/src/node/sync_handler.rs:handle_kick_member()`
- `rust/hollow_core/src/node/sync_handler.rs:handle_ban_member()`
- `rust/hollow_core/src/node/sync_handler.rs:handle_leave_server()`

**Correct approach:**
```rust
let broadcast_targets: Vec<String> = state.members.keys()
    .filter(|m| *m != &local_peer)
    .cloned()
    .collect();
let _ = state.apply_op(&op);
// Now broadcast using broadcast_targets, not state.members
```

### Olm session persistence must happen after EVERY encrypt/decrypt

**Rule:** `persist_crypto_state(olm, crypto_store, peer_id)` must be called after every Olm encrypt or decrypt operation.

**Why:** Olm uses a Double Ratchet algorithm where each message advances the ratchet state. If the state is not persisted and the app crashes, the ratchet is out of sync with the peer's ratchet. The session becomes permanently broken -- messages fail to decrypt until a new session is negotiated.

**Where:** `rust/hollow_core/src/node/crypto_handler.rs:persist_crypto_state()`. Called from `send_encrypted_message()`, and after every `olm.decrypt()` call in `swarm.rs:handle_incoming_request()`.

### Windows Media Foundation has no Opus codec

**Rule:** Opus audio encode/decode on Windows must route through the bundled ffmpeg, not through Windows Media Foundation (MF).

**Why:** Windows MF does not include an Opus codec. Attempting to use MF for Opus results in silent failure (no audio). The bundled ffmpeg at `vendor/ffmpeg/` provides Opus encode/decode support.

**Where:** `vendor/ffmpeg/` -- bundled binaries (gitignored, fetched via `fetch_ffmpeg.ps1`). Any audio processing code that handles Opus-encoded audio.

### Share STUN-only constraint

**Rule:** Share (large file distribution) connections use STUN-only ICE configuration. No TURN relay is used for Share.

**Why:** Share transfers can be very large (hundreds of MB to GB). Routing these through TURN would overwhelm the relay server's bandwidth. STUN-only means peers must have direct P2P connectivity. If STUN fails (both peers behind symmetric NAT), the share transfer falls back to the WSS relay stream path.

**Where:**
- `lib/src/core/services/webrtc_service.dart:connectToPeer()` -- `iceConfigOverride` parameter for STUN-only
- `_stunOnlyPeers` set tracks which peers are STUN-only
- `onShareConnectionFailed` callback fires when STUN-only fails

---

## Linux Desktop Integration

### Window close on Linux must minimize to taskbar, not tray

**Rule:** On Linux, `onWindowClose()` calls `windowManager.minimize()` instead of the tray icon flow. If the window is already minimized when a close event arrives (taskbar right-click → Quit), treat it as a real quit via `_linuxQuit()`.

**Why:** Two things are broken: (1) a Linux tray icon is a StatusNotifierItem, which vanilla GNOME (Fedora/Arch) shows only with an extension, and the panel never reports icon clicks (tray_manager 0.7 still does not) — the tray icon appears but is non-interactive. (2) `windowManager.hide()` doesn't reliably hide frameless GTK windows on some Linux WMs. The Linux taskbar already provides click-to-restore and right-click → Quit, making the tray redundant.

**Where:** `lib/main.dart:_HollowWindowListener.onWindowClose()` (Linux branch), `_linuxQuit()` helper.

### wlroots (Hyprland, sway) has no minimize, so there is a second door out (issue #59)

**Rule:** After issuing `minimize()`, poll `windowManager.isMinimized()` for ~400 ms (`_minimizeVisiblyTookEffect()`: 8 x 50 ms). If it never reports minimized, set `_linuxCloseMayHaveBeenIgnored = true` and toast "Hollow is still running. Press close again to quit." The NEXT close press quits (`isMinimized() || _linuxCloseMayHaveBeenIgnored` is the quit condition). `onWindowFocus()` clears the flag.

**Why:** wlroots compositors implement no minimize at all: `xdg_toplevel.set_minimized` is advisory and Hyprland/sway ignore it, so `gtk_window_iconify()` is a silent no-op, `GDK_WINDOW_STATE_ICONIFIED` is never set, and the "already minimized → quit" branch above was unreachable. The close button read as dead and the app could only be killed from a task manager.

**Why NOT just "quit when `isMinimized()` is false":** GTK on Wayland underreports ICONIFIED even where minimize genuinely works, so a false negative would quit the app out from under GNOME Wayland users on a single close press. The poll result is used ONLY to decide whether to warn; quitting still takes a deliberate second press.

**Ordering that matters:** the flag is armed AFTER the poll window, not before it. The minimize's own focus churn would otherwise reach `onWindowFocus()` and clear the flag that was just set. And on a WM that really did minimize, the window can only come back by being restored, which focuses it, so the flag clears and the next close minimizes again exactly as before.

**Where:** `lib/main.dart`, in `_linuxCloseMayHaveBeenIgnored`, `_minimizeVisiblyTookEffect()`, `_warnLinuxCloseIgnored()` (toasts via `hollowNavigatorKey.currentState?.overlay` with `overlayState:`, per the non-widget toast rule), `onWindowClose()` Linux branch, `onWindowFocus()`.

### Linux launch must survive a failed session-bus registration

**Rule:** `my_application_local_command_line()` does not exit when `g_application_register()` fails. It logs, clears the error, ORs `G_APPLICATION_NON_UNIQUE` into the app flags and registers again; only a second failure sets `exit_status = 1`.

**Why:** owning the name on the session bus is what makes the app D-Bus-unique, but it must never be the reason Hollow refuses to start. Inside a Flatpak whose session-bus access was not granted, `RequestName` fails with ServiceUnknown and the app used to `exit(1)` before drawing a single frame (issue #59). A non-unique instance loses `hollow://` deep-link forwarding to a running copy, which is a far smaller loss than not launching at all.

**Where:** `linux/runner/my_application.cc`.

### Window close on macOS uses the native Dock idiom, not tray (and AppDelegate must not auto-terminate)

**Rule:** On macOS, `onWindowClose()` (minimize-to-tray setting on) just calls `windowManager.hide()` — NO tray icon. The app keeps running in the Dock with the active dot; clicking the Dock icon re-shows the window. This requires `macos/Runner/AppDelegate.swift` to override `applicationShouldTerminateAfterLastWindowClosed` to return **`false`** (the Flutter template default is `true`, which terminates the process on window close and bypasses the Dart handler entirely) plus `applicationShouldHandleReopen` to re-show/focus the window on Dock click. `onWindowFocus()` syncs `windowVisibleProvider = true` on macOS since the native reopen path doesn't go through the tray restore.

**Why:** macOS has no system tray; the native convention is window-less background running. The AppDelegate's `applicationShouldTerminateAfterLastWindowClosed = true` was silently killing the app on X (ignoring the minimize-to-tray setting).

**Where:** `lib/main.dart:_HollowWindowListener.onWindowClose()` (macOS branch) + `onWindowFocus()`; `macos/Runner/AppDelegate.swift` (`applicationShouldTerminateAfterLastWindowClosed` → false, `applicationShouldHandleReopen`).

### Windows tray icon is ALWAYS visible — menu built on demand, never via boot-time provider listens (issue #50)

**Rule:** On Windows the tray icon exists for the whole app lifetime (created in `TrayService.init()` from `main()`, destroyed only on quit) — closing the window just hides it (`ensureIcon()` re-asserted as a failsafe). The right-click menu is refreshed **on demand** on `TrayIconRightClickedEvent`: ONE native `Menu` and its six items live as long as the icon, and the handler re-lays them out (clear, re-add, labels and checkmarks) before the native side opens it (`ContextMenuTrigger.rightClicked`; nativeapi emits the event first, then opens the menu itself, so the popup's modal loop never runs inside a Dart callback); do NOT wire `container.listen` on `callProvider`/`voiceChannelProvider` for it, and gate those reads on `identityProvider.peerId != null` (pre-login reads would spin up their dependency chains too early). The tooltip (`Hollow — {OverallConnection.label}`) and unread red-dot icon swap (`dmUnreadBadgeProvider > 0 || any channelUnreadCounts > 0` — DM side MUST be the settings-filtered badge) attach via `container.listen` in an `addPostFrameCallback` so those chains initialize alongside the widget tree.

**Why:** Users couldn't tell Hollow was running (icon only appeared after close-to-tray). On-demand menu building keeps checkmarks (Mute Microphone / Deafen) current with zero listeners and avoids initializing the call-provider graph before `runApp`. Windows-only by design: macOS keeps the Dock idiom, Linux keeps taskbar-minimize (entries above).

**tray_manager 0.7 = the nativeapi FFI API** (`TrayIcon`, `Menu`, `MenuItem`, `Image`; the 0.5 `trayManager`/`TrayListener` API survives only as the deprecated `legacy.dart` bridge, not used). Traps: keep a Dart reference to the `TrayIcon`, its `Image`, the `Menu` and its items, since a collected wrapper frees its native handle and a freed icon vanishes; nativeapi keeps every `addListener` trampoline for the life of the process (`removeListener` does not free it), so listeners are added once per icon (7: icon + 6 items) and never per click (`[HOLLOW-TRAY] menu refreshed, N native listeners` in hollow_debug.log must stay flat); never open the menu from Dart inside the right-click callback; every native call sits in a try/catch so a missing tray (or `flutter test`, where the FFI library is absent) never stops startup. The menu is described as plain `TrayEntry` rows (`debugMenu()`), and clicks dispatch by key through `handleMenuKey`, which the tray test and the UI probe call directly.

**Where:** `lib/src/core/services/tray_service.dart` (all tray logic; also owns the shared desktop `restoreWindow()` used by `DeepLinkService.bringToForeground`); `lib/main.dart` (`_quitApp()`, `onWindowClose` Windows branch); `assets/app_icon_unread.ico` generated by `scripts/make_tray_unread_icon.py` (rerun if `app_icon.ico` changes). Memory: `project_tray_always_visible_issue50`.

### fvp's mdk SDK is pinned per platform, never the nightly

**Rule:** fvp downloads the native mdk SDK (the decoder for peer video) from SourceForge's nightly, with no checksum, unless `FVP_DEPS_URL` + `FVP_DEPS_SHA256` are set. Windows and Linux pin it in `third_party/mdk/mdk_pin.cmake` (included by `windows/` and `linux/CMakeLists.txt` before the plugins), macOS through fvp's own Swift package `binaryTarget` checksum. All must name the same mdk release (0.40.1 for fvp 0.40.0; `test/mdk_pin_guard_test.dart` checks it). Phones ship no mdk since Dec 26: `packages/fvp` is the released fvp without its Android and iOS plugins (rules_platforms "Toolchain pins").

**Why:** a fresh pub cache pulled whatever the nightly held that day: 0.14's first builds shipped mdk 0.40.1 on Windows and Android while Apple had 0.39.0, a native parser of untrusted bytes with no fixed version.

**How:** on every fvp bump, read its `cmake/deps.cmake` for the package name it asks for (Windows asks for `mdk-sdk-windows-x64.7z`, which GitHub releases name `mdk-sdk-windows-x64-vs2026.7z`; `mdk_pin.cmake` fetches the release asset under fvp's name and hands it over through a `file://` URL), take each digest from `gh api repos/wang-bin/mdk-sdk/releases/tags/vX.Y.Z`, and keep the version inside what fvp's podspec/Package.swift asks for on Apple.

### Flutter 3.50.3 upgrade (M1, Dec 19 2026)

**Rule:** Hollow builds with Flutter 3.50.3 / Dart 3.14.3 (CI archive SHA-256, `release-apple.yml` tag + commit `493b58a7`, BUILDING.md, `pubspec.yaml` `flutter: ">=3.50.3"`). The Android side moved to AGP 9.3.1 / Gradle 9.5.0 / KGP 2.4.20 with built-in Kotlin OFF (`rules_platforms` "Android build").

**Why:** 3.50 raises the Android build-tool minimums (AGP 9.1.1, Gradle 9.3.1) and does not edit `android/` for you; 3.50.0/3.50.1 shipped Gradle configuration and asset packaging bugs (fixed in .1/.2), and 3.50.3 fixes the Slider accessibility freeze in dialogs (flutter#190357) and blank Android `toByteData` on Impeller/Vulkan (flutter#196980), both on paths we have (HollowSlider in settings pages, popups and editors; `toByteData` in the two crop dialogs, the showcase stats and the OS call avatar).

**Traps:**
- Release Android builds verify the Intent extras `route`, `dart_entrypoint`, `cached_engine_id` and a VIEW link's match with the manifest before the EMBEDDER uses them. We use none of them (`flutter_deeplinking_enabled` false; links reach Dart through app_links, which reads the intent itself), so hollow:// links and notification taps are unaffected; prove them on a RELEASE APK, never debug or profile (both skip the check).
- Gradle 9 has no `Project.exec`, which every cargokit copy calls (the root Gradle file answers it), AGP 9 checks minor compileSdk levels while the third-party cargokit copies cannot parse `android-37.0` (the flag that silences it is re-checked by `build_release.ps1`), and AGP 9's R8 strict full mode drops constructors bodiless keep rules used to keep (pinned off): all in `rules_platforms` "Android build".
- `flutter analyze` lists every `material.dart`/`cupertino.dart` import as deprecated until the material_ui/cupertino_ui migration (`dart fix --apply --code=migrate_design_widgets`, a separate step). `dart fix --apply` offers only that migration today, so do not run it unscoped.

### Flutter 3.47.9 upgrade leftovers (0.14, 1e550fdc)

**Rule:** tray_manager 0.7 reads `NATIVEAPI_ENABLE_WINUI3`, `NATIVEAPI_WINAPPSDK_DIR`, `NATIVEAPI_CPPWINRT_EXE` and `NATIVEAPI_WEBVIEW2_DIR` from the build environment and would switch its menus to WinUI 3 and bundle the Windows App SDK bootstrap DLL, so `scripts/build_release.ps1` refuses to build while any is set. Linux builds need `libx11-dev` + `libxi-dev` (nativeapi) instead of AppIndicator; `flatpak/build-flatpak.sh` still carries the AppIndicator module until a flatpak built without it is shown to start and post notifications (ldd over the 0.14 bundle finds no user). A Windows `hollow://` launch whose running copy did not take the link within app_links' 5 s (hung or elevated) waits 1 s and tries once more (`IsLinkLaunch` in `windows/runner/main.cpp`); a link still refused is lost when the Dart PID lock ends the second process.

### record package Linux backend requires parecord

**Rule:** The `record` Dart package (`record_linux` v1.3.0) shells out to `parecord` from `pulseaudio-utils`. This is not installed on PipeWire-only systems (modern Ubuntu 24.04+, Fedora). Anything that must work on Linux has to capture via WebRTC `getUserMedia` instead (libwebrtc talks to PipeWire directly).

**Why:** Any `record` capture crashes with `ProcessException: No such file or directory` on PipeWire. Voice calls are unaffected — libwebrtc uses its own audio device module.

**Where:** As of 2026-07-31 (issue #40) NOTHING runs `record` on Linux anymore: the Settings mic test (`lib/src/ui/settings/audio_section.dart:_startMicTest()`) does getUserMedia + a local loopback PeerConnection pair (starts the ADM so `Helper.getCaptureLevel()` meters, and plays the mic back through the selected output), and voice messages (`voice_message_recorder.dart`) branch on `Platform.isLinux` into `linux_pulse_capture.dart` — libpulse-simple over dart:ffi in an isolate (the client libs are always present; pipewire-pulse serves the same protocol; verified on the Ubuntu24 VM which has pipewire-pulse and no parecord). `record` remains for mobile + Windows/macOS desktop capture only.

### Flatpak must use --socket=x11, not fallback-x11

**Rule:** The Flatpak manifest must specify `--socket=x11` to always expose the XWayland socket.

**Why:** `linux/runner/main.cc` forces `GDK_BACKEND=x11` via `setenv()`. With `--socket=fallback-x11`, the X11 socket is only exposed when Wayland is unavailable. On a Wayland session, the Flatpak sandbox has Wayland but no X11 → `cannot open display:` crash.

**Where:** `flatpak/com.anonlisten.Hollow.yml` finish-args, `linux/runner/main.cc` line 6.

### The in-app updater inside a Flatpak needs the host: org.freedesktop.Flatpak, and every relaunch runs on the host

**Rule:** `flatpak/com.anonlisten.Hollow.yml` must keep `--socket=session-bus` (or at least `--talk-name=org.freedesktop.Flatpak`, stated explicitly since 2026-09-06). The updater installs the downloaded, hash-verified bundle through `flatpak-spawn --host flatpak install` and relaunches through `flatpak-spawn --host ... flatpak run`; `spawn_relaunch_waiter()` (profile switch, relay apply, device link, self-nuke) does the same inside a flatpak.

**Why:** `/app` is a read-only OSTree deployment and the sandbox's PID namespace dies with the app (bwrap is pid 1), so nothing spawned inside it survives the exit. Narrowing the bus filter silently turns every Linux flatpak update into "Hollow is not allowed to talk to the host" and every in-app restart into a plain exit. Also: an UNSIGNED bundle is refused over an install whose origin is the signed repo, so release bundles come only from `build-flatpak.sh` with `FLATPAK_GPG_KEY` set.

**Where:** `rust/hollow_core/src/api/updater.rs` (`apply_update_flatpak`, `launch_host_shell_script`, `spawn_flatpak_relaunch_waiter`), the manifest finish-args, `flatpak/build-flatpak.sh`. Memory `project_linux_auto_update`.

## Multi-Device Gotchas (Phase 6)

### peer_is_reachable honors MASTER ids — and reachability gates must never feed raw sends (audit fix 2026-07-02)

**Rule:** `crypto_handler::peer_is_reachable(ws_room_peers, id)` returns true for a bare MASTER id when ANY of its devices is in a room. It must NEVER regain a `resolve(peer) == peer → false` early-return: `resolve(master) == master` ALWAYS (masters are only VALUES in the resolver map), so that early-return made every master "unreachable" — silently disabling owner-preferred coordinator election on non-owner nodes, `server_bootstrap_target` (the 3-failure MLS decrypt recovery found NO target), `request_subgroup_bootstrap`, channel-push offline classification (junk 0x09 for online members), the Twitch owner-verify gate, and vault shard placement. It survived weeks of live testing because only recovery/failure/election paths were broken.

**The paired rule:** any `peer_is_reachable(x) → send_*_to_peer(x)` pair is a silent drop when `x` can be a master (`send_message_to_peer`/`send_encrypted_message` require the EXACT id in a room). Sends must route via `send_raw_to_identity` (fan to all online devices), `preferred_online_device(ws_room_peers, id)` (exact-id-in-room wins, else deterministic lowest online device, else None; reachable ⇒ Some — used by all vault shard sends), or `friend_device_targets` (exact-room-gated; friend request/reject fan through it). The rebalancer's `online_peers` sets include each room device AND its resolved master (placements/members are master-keyed).

**Tests:** `crypto_handler::tests::master_with_online_device_is_reachable`, `preferred_online_device_picks_socket_addressable_id`.

### LEAVE/kick self-eviction converges DURABLY on every device (audit fix 2026-07-02)

**Rule:** when OUR identity stops being a member (own leave fanned from a sibling, plain kick, ban, or an offline-reconciled removal), the node tears down durably — `server_states.remove` + DB `delete_server_state`/`crdt_store.delete_server` + MLS server-group AND subgroup removal + `LeaveRoom` — on ALL THREE apply paths: (1) the plaintext `CrdtOpBroadcast` `MemberRemoved` arm (a `self_evict_teardown` flag set in the arm, executed AFTER the match — the `state` borrow spans the match; running before the subgroup-reconcile also makes it skip the removed server); (2) the MLS `MessageEnvelope::CrdtOp` dispatch CALLER in swarm.rs (capture `was_member_before` before `handle_envelope_crdt_op`, check after — the op travels BOTH MLS and plaintext, op_log-dedup suppresses whichever loses the race, and MLS usually wins); (3) the SyncResponse offline-reconcile branch. All guarded on `!pending_server_joins` so a rejoin replaying the old removal op can't nuke a fresh join.

**Why:** a sibling that only emitted `MemberLeft` kept the shell → it reloaded on restart, re-listed the server, and the sibling re-announce loop re-announced it → the announce handler joins unconditionally → the sibling fast-path re-ADDED the master as a member of a server it LEFT → the `MemberAdded` (authored by a non-member) is rejected by real members → permanent fork. Defense in depth: BOTH re-announce sites (`on_verified_sibling`, `SiblingStateSyncRequest`) and `get_joined_servers` + the harness `servers()` inspector now filter `is_member(local_master)` (non-empty membership only — a mid-bootstrap empty state is exempt), which also heals legacy stranded shells.

**Test:** `test_harness::leave_tears_down_durably_on_sibling_and_owner_prunes_member` (join → sibling onboard → leave → durable teardown both devices → owner prunes member → NO resurrection on sibling reconnect).

### Ingest permission checks are OVERRIDE-AWARE (audit fix 2026-07-02)

**Rule:** every remote-op validation uses `state.get_permissions(&op.author)` (honors CRDT `role_permissions` overrides; Owner ⇒ ALL), never `role.default_permissions()`. Sites: the `allowed` matrices in swarm.rs `CrdtOpBroadcast` + sync_handler `handle_envelope_crdt_op`, and both kick-broadcast checks (`MemberKickBroadcast`, `handle_envelope_member_kick`). Local sends gate on the same `has_permission` — a divergence means an override-GRANTED permission authors ops the whole network rejects (the actor's devices fork; worst case an override-granted `ServerDeleted`), and an override-REVOKED permission still passes ingest (unenforced remotely). `handle_update_server_setting` also has a local Owner/Admin gate (receivers always enforced it; a non-admin FFI call used to diverge its own local state). `MemberAdded`'s allowed-check uses `state.is_member(&op.author)` (resolver-aware), not raw `contains_key`.

### Servers/MLS multi-device (Step 6) — members master-keyed, leaves device-keyed

**Rule:** A server's MLS group holds one leaf PER DEVICE (credential = the bare `device_peer_id`), but `ServerState.members`/`roles`/`banned_members` are keyed by the MASTER identity. THE INVARIANT: `state.members` is master-keyed, `mls.group_members()` returns device ids → every MLS↔CRDT comparison bridges through `resolver::resolve`/`same_identity`. Use `ServerState::is_member(id)` (resolver-aware) instead of `members.contains_key(id)`. A `crdt/mod.rs` resolver-hook (`set_identity_resolver`, installed once at node start) makes the `ServerState` accessors (`get_role`/`has_permission`/`is_banned`/`is_member`) collapse a device id→master internally — one chokepoint covering ~24 lookup sites. Every targeted SEND to a member fans master→online devices via `crypto_handler::send_raw_to_identity` (the bare master is in no room → a direct send is dropped).

**Why:** Getting it wrong silently breaks server delivery. Real bugs found live (2026-06-18): the PeerJoined CRDT-sync + MLS-bootstrap gate keyed `members.contains_key(device)` (false for a master-keyed member → no KeyPackage ever sent → joiner never gets an MLS leaf → all channel messages decrypt-fail "unknown group"); ~34 member-broadcast loops sent to the bare master (dropped). A legacy server's members were split-brain (owner master-keyed, joiners device-keyed) — `ServerState::canonicalize_members(resolve)` folds device-keyed entries→master on load/sync.

**Two more first-join traps:** (1) post-join MLS bootstrap must send the KeyPackage to the SyncResponse responder (`peer_str`) DIRECTLY, not via resolver-based coordinator election — the resolver is cold on a fresh join, so election picks self and sends nothing. (2) A LINKED SIBLING must regenerate its OWN MLS signer/credential — the snapshot import copies the source's `mls_identity` table; reusing it = `DuplicateSignatureKey` on add / `CannotDecryptOwnMessage` on receive. `import_pending_link` clears it; a startup net regenerates iff `cred != device && (cred != master || has_sibling)` (NEVER re-key a sole owner — orphans its servers). See `feedback_mls_sibling_identity_collision`.

**Channel topic subscription:** the relay topic-routes `SendToRoomTopic` (topic = channel_id): a socket with a filter for a room receives only its topic set, one without gets everything. Since 0.14.1 (t18-archive) the node NEVER sets a filter: `SubscribeChannels` sends an EMPTY topic set (the relay's "lift the filter"), so every channel's posts land live on every member device. The old filter on the open channel kept other channels' posts off an online device until it reconnected or opened them, so the Archive (which lists only channels with stored rows) missed every channel not yet opened, against the full-history design (`project_local_history_storage`). `subscribeChannels` still fires on every channel activation: it is the channel-open relay ring catch-up (the node keeps no list of open channels from it; a decrypt failure asks for every readable channel). Harness: `t18_a_post_in_a_channel_never_opened_is_stored_while_another_is_open` (the mock relay mirrors `apply_subscribe`).

**Where:** `rust/hollow_core/src/crdt/mod.rs` (resolver hook), `crdt/server_state.rs` (`is_member`/`canonicalize_members`/resolver-aware accessors), `node/swarm.rs` (PeerJoined gate, post-join bootstrap, MLS identity regen, member-key canonicalization), `node/crypto_handler.rs` (`send_raw_to_identity`, election collapse), `node/sync_handler.rs` + `message_ops.rs` + `vault_ops.rs` + `voice_handler.rs` + `file_handler.rs` (per-device send fan-out), `crypto/mls_manager.rs` (`credential_identity`, `remove_identity_leaves`), `api/storage.rs` (`import_pending_link` MLS clear), `lib/src/ui/shell/{hollow_shell,member_panel,user_bar}.dart`, `lib/src/ui/mobile/{mobile_shell,mobile_member_panel}.dart`, `lib/src/ui/server_settings/pages/members_page.dart`, `lib/src/ui/chat/channel_chat_pane.dart` (sender-grouping collapse). See memory `project_multidevice_step6_mls_leaves`.

### Server sync hardening (Step 9D) — siblings + offline members + the keystone leaf

**Rule:** Server lifecycle ops must converge BOTH the actor's OWN sibling devices AND offline members. (1) The member broadcast is master-keyed and excludes the actor's identity → plaintext-only handlers (kick/ban/role/leave + pin/unpin/layout/pledge/nickname/twitch) call `fan_to_own_siblings(.., local_device_id, data)` (fans to our online siblings, EXCLUDING the acting device — re-feeding it its own MLS commit self-drops the group). MLS-first ops converge siblings free via `SendToRoom`. (2) Server DELETE is a replicable `CrdtPayload::ServerDeleted` tombstone (NOT a one-shot): apply sets `ServerState.deleted` + keeps the shell/op_log so the owner serves it; offline members reconcile on reconnect via grow-only `SyncResponse`; hidden from `get_joined_servers`. Owner-authorship validated at EVERY ingest (the two `allowed` matches + a pre-merge filter in both `SyncResponse` and `handle_envelope_sync_resp`). (3) Server CREATE auto-onboards online siblings via `HavenMessage::SiblingServerAnnounce` → a SAME-IDENTITY join fast-path (skips ban/Twitch/private/owner-verify gates) → snapshot + MLS leaf. (4) The KEYSTONE device (`device==master`) regenerates a device-credentialed MLS leaf when `has_sibling` (`stale_keystone` in swarm.rs startup; NEVER re-key a sole device — orphans its servers), and re-joins OWNED groups via the **sibling-re-adds-sibling** fast path in the MlsKeyPackage handler (coordinator election excludes our own identity; old+new leaf share credential → remove-then-add).

**Why:** Found by Vitalik's live testing after 9C. Symptoms: a server created/deleted on one device didn't appear/disappear on the sibling; an offline member kept a deleted server forever (one-shot missed, grow-only sync can't carry a removal, the deleting owner dropped its own state so couldn't even answer a sync); the keystone device's channel messages + typing didn't decrypt at a friend on OLD servers (stale master-credentialed leaf). All harness/unit-verified + negative-tested.

**Where:** `node/sync_handler.rs` (`fan_to_own_siblings`, `handle_delete_server`, `handle_create_server`, the 6 plaintext handlers, `handle_envelope_server_delete`, `handle_envelope_sync_resp` filter), `node/swarm.rs` (keystone regen `~439`, MlsKeyPackage sibling-re-add, `ServerDeleted`/`SiblingServerAnnounce` ingest, SyncResponse owner-filter + self-heal, `ServerJoinRequest` sibling fast-path), `crdt/operations.rs` (`ServerDeleted`), `crdt/server_state.rs` (`deleted` + apply arm + `is_deleted`), `crypto/mls_manager.rs` (sibling re-add unit test), `api/crdt.rs` (tombstone hide). See memory `feedback_server_lifecycle_sibling_sync`, `feedback_keystone_mls_leaf_regen`, `project_multidevice_9c_9d_polish`.

### Any per-person UI state must key on the MASTER id, never a raw device id

**Rule:** A friend has several device peer_ids that all resolve to ONE master identity. The relay reports DEVICE ids in rooms / `peersProvider` / `connectionStatusProvider` / typing events. But friend/DM/profile/presence UI keys on the friend's MASTER id (`friend.peerId`). Any code that compares a relay-reported device id against a friend's master id must route through the resolver — Rust `node::resolver::resolve()` / `same_identity()`, or Dart `deviceLinkProvider.identityOf()` / `onlineIdentitiesProvider` / `identityIsOnline()`. A direct `map[friend.peerId]` lookup silently never matches a multi-device friend.

**Why:** Symptoms of getting this wrong: a friend's "typing…" never shows; the Home network panel / DM chat-header shows a multi-device friend stuck "connecting"/"Offline" forever; presence shows offline despite working DMs. The flip side — addressing the bare MASTER where a SEND needs a device — silently drops, because the master authenticates as NO socket (only device peer_ids do). Fixed examples (2026-06-15): `event_provider` `TypingStarted` (resolve before `setTyping`); `home_dashboard._NetworkColumn` + `chat_pane.dart` DM header (scan `links.identityOf(e.key) == f.peerId && e.value.isEncrypted`); Step 2's `friends_bar`/`channel_sidebar` (`identityIsOnline`); **DM typing SEND** (`social::handle_send_typing_indicator` fans out to the recipient's devices — was sent to the bare master → dropped); **sibling-echo DM direction** (`MessageReceived.is_own` → Dart renders outgoing, not incoming). Single-device collapses to identity → perfect no-op.

**Where:** `lib/src/core/providers/device_link_provider.dart`, `event_provider.dart`, `home_dashboard.dart`, `chat_pane.dart`; Rust `node/resolver.rs`, `social.rs` (typing send), `swarm.rs` (MessageReceived.is_own), `api/network.rs` + `types.rs` (the is_own FFI field).

### DM room code is a PURE function of the two ids — never resolve inside it

**Rule:** `node::types::dm_room_code(a, b)` keys the two ids as-is (no `resolver::resolve`): an X25519 agreement between the two MASTER keys since 2026-09-28 (`node/dm_room.rs`), so a new process that routes DMs must call `dm_room::register(master)` before it computes a room. Pass the MASTER for the local end (the event loop's `local_peer_str` is master) and the friend's identity id for the remote end. A per-device fan-out computes the room from the recipient's MASTER and uses the device id only as `target_peer`.

**Why:** Two friends MUST always derive the SAME DM room. If the room depended on each side's mutable resolver state, a divergence (one side ingested a device list the other hadn't, or a stale/polluted link) makes them compute DIFFERENT rooms → they never meet → key exchange never lands → "keying error" even for plain single-device friends. This regressed plain-friend keying when `dm_room_code` resolved both ends (committed multi-device work); reverted to pure 2026-06-15.

**Where:** `rust/hollow_core/src/node/dm_room.rs` (re-exported from `types.rs`), `message_ops.rs` + `file_handler.rs` (per-device sends pass the master-pair room).

### DM send fan-out: only devices CURRENTLY IN A ROOM (kills ghost-fanout)

**Rule:** `message_ops::collect_target_devices` (and the `file_handler` DM file fan-out) build the target set as `resolver::devices_for(master)` **filtered to ids currently in a room** (`ws_room_for_peer(...).is_some()`), UNIONed with every peer currently in the DM room that resolves to that master. The single-device `fallback_self` (no device links → send to the master id → offline buffer → FCM push) preserves offline push for the common case.

**Why:** The persisted device list accumulates dead ghost ids across re-link cycles (each re-link mints a NEW device peer_id; union-merge never removes them). A ghost keeps a STALE Olm session, so a `has_session` filter is NOT enough — it would still room-send "Sent encrypted DM to offline <ghost>" → relay offline-buffer → a phantom push + a stuck unread pill on the receiver (and the notification shows a raw peer id). Room-presence is the unambiguous liveness test: a ghost is in no room → dropped entirely. A genuinely-offline REAL sibling also isn't in a room now, but its queued copy drains on reconnect (`pending_messages`) + Step 5 backfill, so the message still arrives — just not via the instant offline-buffer path. The live room is authoritative; `ingest_device_list` also registers the SENDER device→master link.

**Companion (Dart):** DM unread counts + notifications MUST resolve `fromPeer`→master (`deviceLinkProvider.identityOf`) before keying — `event_provider` `MessageReceived`. Keying unread on the raw device id made a `dmUnreadCounts[<deviceId>]` entry `markDmSeen(master)` never cleared → a permanently-stuck nav pill that counted a disconnected device.

**Where:** `rust/hollow_core/src/node/message_ops.rs` (`collect_target_devices`, `fan_out_dm_envelope`), `file_handler.rs` (DM branch), `crypto_handler.rs` (`ingest_device_list`), `lib/src/core/providers/event_provider.dart` (`MessageReceived` → resolve to master). See memory `feedback_ghost_device_fanout`.

### Device revocation (Step 7): tombstone the revoked device must REACH it + observers guard against the lingering device

**Rule:** Revocation (`handle_revoke_device` → `revoke_own_device`) tombstones a device in the master-signed list (`revoked` array, version+1) and sends the new list **TO THE REVOKED DEVICE FIRST**, then to everyone else. The revoked device's own ingest fires `NetworkEvent::SelfRevoked` → `event_provider._selfNuke()` wipes the data dir + relaunches to Welcome. Observers (friends/siblings) that ingest the tombstone call `resolver::forget` (drop the device→master link) + `mark_revoked`, and the DM/typing receive paths DROP messages from a `resolver::is_revoked` id.

**Why:** Two traps, both hit live. (1) The revoke handler originally SKIPPED sending the tombstone to the device being revoked ("why message a device we're removing?") — so the revoked device never learned it was revoked, never self-nuked, and kept running/talking as the master. (2) Once a friend `forget`s the link, the still-alive revoked device's id resolves-to-self → its messages spawn a standalone "unknown peer" phantom conversation. The `is_revoked` receive-path guard suppresses that until the device self-nukes/disconnects. (3) The self-nuke itself must `stash_pending_wipe()` FIRST, then show a best-effort `overlayState:` toast — the plain `HollowToast.show(ctx)` form throws from a navigator-key context (`Overlay.of` null check) and aborted the wipe.

**Where:** `rust/hollow_core/src/node/sync_handler.rs` (`handle_revoke_device`), `crypto_handler.rs` (`revoke_own_device`, `ingest_device_list`/`ingest_sibling_device_list` self-nuke + `mark_revoked`), `swarm.rs` (`enforce_device_revocations`, DM/typing `is_revoked` drop), `resolver.rs` (`forget`/`mark_revoked`/`is_revoked`), `lib/src/core/providers/event_provider.dart` (`SelfRevoked` → `_selfNuke`). Manual-only; no relay change. See memory `feedback_ghost_device_fanout`.

### Device linking (Step 4): import the snapshot at NEXT BOOT, never in-place

**Rule:** the multi-device link transfer REUSES the `.hollow` backup pipeline (link CODE as the passphrase) and imports on the NEXT LAUNCH, pre-node-start — the identical path as a manual "Restore from backup". Sender `storage::export_backup_bytes(code,…)` → stream `StreamKind::LinkSnapshot` → receiver `stash_pending_link(blob, code)` (writes `pending_link.hollow`+`.code`) → restart → `_bootstrap` FIRST (before `hasIdentity()`) `has_pending_link()`→`import_pending_link()`→`import_backup_bytes`. NEVER call an in-place importer while the node is running.

**Why:** the first attempt (`import_snapshot_bytes` in-place, while the node ran on the throwaway link identity) corrupted the identity → "Loading… / Offline / peer_id ---" forever. It fought (a) the live SQLCipher connection + its `messages.db-wal`/`-shm` checkpointing back OVER the import, (b) a stale post-import summary handle (read 0 rows), and (c) a leftover throwaway `identity.device` whose at-rest protection mismatched the freshly-imported plaintext master → `load_or_create_device_keypair` throws "Device key is encrypted". `import_backup` sidesteps ALL of this purely by running pre-node-start. General rule: any in-place identity/DB swap while the app/node is live is a trap — stash + restart + reuse the backup pipeline. The empty device uses a THROWAWAY identity just to get a relay socket (the relay needs no new "guest" mode); the snapshot overwrites it.

**Where:** `rust/hollow_core/src/api/storage.rs` (`export_backup_bytes`/`import_backup_bytes`/`stash_pending_link`/`has_pending_link`/`import_pending_link`), `node/link_handler.rs`, `node/file_handler.rs` (completion→stash), `lib/src/ui/shell/hollow_shell.dart` (`_bootstrap` pending-import). See memory `feedback_link_import_identity_device`.

### Device linking: deleting the DB in-process while the node runs leaves messages.db behind (Windows)

**Rule:** backing out of "Link a device" (which created a THROWAWAY identity) must NOT delete the data files in-process. The live node holds open SQLCipher handles (CrdtStore/CryptoStore actor threads + `messages.db-wal`/`-shm`); on Windows `remove_file` on an open `messages.db` fails silently, so it SURVIVES — encrypted with the throwaway passphrase — and the next identity's derived passphrase can't open it → **infinite loading on the next Welcome**. Same family as the in-place-import trap above. Fix = stash-and-reboot: `stash_pending_wipe()` (writes `pending_wipe.marker`) + relaunch (spawn fresh process, NOT bare `exit(0)`); `_bootstrap` runs `perform_pending_wipe()` BEFORE node start (no open handles), removing every data-dir entry except the marker (removed LAST so a mid-wipe crash re-runs) + any `*.lock`.

**Also:** device-link push completion is RECEIVER-ACKED, not queue-drained. The sender stays on its spinner until the receiver sends `HavenMessage::LinkSnapshotAck` (after a successful stash) → `LinkPushComplete`; emitting it when `ws_stream_send_bytes` merely returned flashed "Data sent" while the receiver was still receiving. And `device_link_sync_provider.onDisconnected()` preserves in-flight `waiting/receiving/sending` phases across a transient relay blip (the handshake churns the connection).

**Where:** `rust/hollow_core/src/api/storage.rs` (`stash_pending_wipe`/`has_pending_wipe`/`perform_pending_wipe`), `node/file_handler.rs` (`LinkSnapshotAck` send), `node/swarm.rs` (ack dispatch arm), `node/types.rs` (`HavenMessage::LinkSnapshotAck`), `lib/src/ui/shell/hollow_shell.dart` (`_bootstrap`, go-back relaunch), `lib/src/ui/dialogs/device_link_dialog.dart` (`_failed` Try-again/Back), `lib/src/core/providers/device_link_sync_provider.dart` (`onDisconnected`). See memories `feedback_device_link_push_ack`, `feedback_dm_online_branch_retry_queue`.

### SOLVED: WS/relay presence churn was GHOST-CONNECTION EVICTION (relay-side)

**Symptom (was):** A friend showed offline for stretches even though DMs flowed; the observer saw the peer LEAVE all shared rooms for ~14 min with NO reconnect line in the peer's log. Surfaced — not caused — by multi-device.

**Root cause:** the relay keyed `peer_sockets` + every `ws_rooms[room].peers` slot by `peer_id` with no duplicate-connection handling. A client reconnect (resume/blip/TLS re-handshake) opens a NEW socket while the OLD TCP socket is still half-open; the relay doesn't notice the dead one until its 120s `idleTimeout`. In that window the new socket takes over the rooms; then the OLD socket's delayed close ran `cleanup_peer` → `leave_room` for every stale `peer_rooms` entry, ERASING the live socket's room entries + broadcasting `peer_left`. Nothing rejoined until the 60s `check_peers` heal.

**Fix (deployed 2026-06-15):** (1) `handle_auth` SUPERSEDES a stale duplicate (mark `superseded`, evict its rooms+socket, `end(1000,"superseded")`); (2) `cleanup_peer`/`leave_room` are socket-aware (`expected_ws`) — only tear down a slot that STILL points at the closing socket; (3) buffer a DM for a connected-but-not-yet-in-room target (the WS-auth→room-join race) instead of dropping it. Client `PeerLeft`/`RoomMembers` logic was already correct — it was being fed a lie. **Companion (presence stale on OWN restart):** `ingest_device_list` emits `DeviceListUpdated` even on a redundant re-ingest, so Dart's `deviceLinkProvider` (warmed once at startup, racing the Rust resolver warm) re-pulls the map on every reconnect — removed the need for manual Device List resets.

**Where:** `relay-uws/src/ws_handler.cpp` (`handle_auth`, `cleanup_peer`, `leave_room`, `handle_direct`/`handle_binary_direct_msg`) + `state.h` (`superseded` flag); `rust/hollow_core/src/node/crypto_handler.rs` (`ingest_device_list` nothing_new path), `social.rs` (`send_own_profile_to_peer` de-gate). See memory `feedback_relay_ghost_connection_eviction`, `project_ws_presence_churn`.


## Horizontal strips: EdgeScrollRow (2026-07-30)

A bare `SingleChildScrollView(scrollDirection: Axis.horizontal)` is UNREACHABLE
on a desktop with a plain wheel mouse — Flutter routes the vertical wheel to
the nearest VERTICAL scrollable, and nothing on screen says the strip scrolls.
Use `ui/components/edge_scroll_row.dart`: `EdgeScrollRow(children:)`,
`EdgeScrollRow.builder(builder:)` for a lazy list, or `wheelToScroll` /
`WheelScrollable` when the strip cannot give up width for arrows.

Four traps, all of which looked fine in the source and only showed up under
test:
1. **Re-check overflow on RESIZE**, not on child count — narrowing the window
   changes the extents, not the children. `NotificationListener<ScrollMetrics
   Notification>`, synced POST-FRAME (metrics arrive during layout, when
   setState cannot run).
2. **Arrows are SIBLINGS of the scroller**, never an overlay — an overlay
   covers the dock's `_ReorderGap` drop zones, which sit exactly at both ends.
3. **Once overflowing, BOTH arrow slots stay occupied** (the unusable one
   dims). Sibling arrows take width, so showing one grows `maxScrollExtent`
   and can re-trigger the other — a flip-flop.
4. **An outer `Center` stops working** once the scroller sits in an
   `Expanded`. Use `EdgeScrollRow(center: true)`, which gives the CONTENT a
   min-width of the viewport so it centres itself and quietly becomes a no-op
   once the content is wider. This silently left-aligned the dock server strip
   until it was caught.

Also watch for bare `Row`s of tabs/chips that would OVERFLOW rather than
scroll at a larger text setting — worse than the original bug, because the
last tab is clipped out of existence. The emoji picker and friends-manager tab
rows were both like that.

Regression cover: `test/widget/edge_scroll_row_test.dart`.
