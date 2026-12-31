# Voice, WebRTC, and Screen Share Services

Five Dart service classes manage all real-time media and data channel transport. Each operates at a different scope: VoiceChannelService handles multi-peer mesh audio/video in server voice channels, VoiceService handles 1:1 DM calls, WebRtcService handles data channel file transfers, ScreenShareService handles dedicated screen share peer connections, and FrameCryptorService handles SFrame E2EE across all of them.

Source files:
- `lib/src/core/services/voice_channel_service.dart`
- `lib/src/core/services/voice_service.dart`
- `lib/src/core/services/webrtc_service.dart`
- `lib/src/core/services/screen_share_service.dart`
- `lib/src/core/services/frame_cryptor_service.dart`

---

## VoiceChannelService

File: `lib/src/core/services/voice_channel_service.dart`

Manages WebRTC mesh connections for server voice channels. Each remote participant gets a dedicated `RTCPeerConnection`. Audio is captured once and shared across all PCs. All logging goes through `_vcLog()` which calls `network_api.logFromDart()`.

### Constructor and State

`VoiceChannelService` takes `localPeerId` (String) and `iceServers` (Map<String, dynamic>). Core state maps:

- `_peerConnections`: Map<String, RTCPeerConnection> -- one PC per remote peer
- `_pendingCandidates`: Map<String, List<RTCIceCandidate>> -- ICE candidates received before remote description is set
- `_remoteDescSet`: Map<String, bool> -- tracks whether remote description has been set per peer
- `_localAudioStream`: shared MediaStream captured once for all PCs
- `_localVideoStream`: shared camera MediaStream (null when camera off)
- `_isMuted`, `_isCameraOn`: local media state
- `_serverId`, `_channelId`: current voice channel context (null when inactive)

Audio quality settings: `opusBitrate` (default 32000), `opusStereo` (default false). Device preferences: `preferredAudioInputDeviceId`, `preferredAudioOutputDeviceId`, `preferredCameraDeviceId`. Voice processing: `voiceChain` (`VoiceChainSettings`, seeded from `voiceChainSettingsProvider`) is sent whole as JSON via `Helper.setVoiceChain()` before every getUserMedia (`_syncVoiceChain`, which also decides the WebRTC-NS fallback) and again after a mic switch; the chain itself (noise suppression, high-pass, EQ, de-esser, leveler, upward compressor, compressor, limiter) is hollow_core's Rust implementation inside the fork's capture post-processor (wiki `rules_media_calls`, Audio). `updateVoiceChain(settings)` applies a change live; it re-captures the mic (mesh swap + reneg inside the service) ONLY when WebRTC's own NS flips (`_wantWebrtcNs = !voiceChain.ns.on || _nsFallbackOn`), `updateNoiseSuppression(bool)` is the shorthand, and `reconcileVoiceChain()` (run by `VoiceChainWatch` for the session's life: 4 s after the start, every 2 s while the chain loads, every 15 s after; and 4 s after noise suppression is switched on) logs the chain's state when it moved (`frames` > 0 = it ran) and falls back to WebRTC NS when `VoiceChainNative.noiseSuppressionDown` says the chain's suppression cannot run (it fails closed: no readout, rc 3/4, or ready with no frame while capture flows count as down). **WebRTC's own APM AGC is DISABLED** (`autoGainControl: false` in the getUserMedia audio constraints, AEC kept on): it fought the chain's leveler and pinned the mic quiet. Reaches the native APM via `RTCAudioOptions` plumbing in `flutter_media_stream.cc` (Win/Linux) + a top-level-flag fold in Android `GetUserMediaImpl` (the parser only reads mandatory/optional); iOS already force-disables APM-AGC + uses Apple VPIO. See `project_voice_agc_loudness_rvox`.

### Lifecycle

`VoiceChannelService.startAudio(serverId, channelId)` initializes a voice channel session:
1. Stores server/channel IDs
2. Creates a `FrameCryptorService` instance and calls `init(sharedKey: true)`
3. Captures local audio via `navigator.mediaDevices.getUserMedia()` with echo cancellation, noise suppression, auto gain control. Uses `sourceId` in optional array for device selection (CRITICAL: `deviceId` is ignored by flutter_webrtc native)
4. Sets preferred audio output via `Helper.selectAudioOutput()`
5. Starts VAD polling timer (`_startVadTimer()`) and local mic amplitude monitor (`_startLocalVad()`)

If audio capture fails, the service proceeds without local audio (user can still hear others).

A native step can outlast its room (a microphone prompt nobody answered over a leave). `_sessionGen` moves with
every `closeAll()`: each step of `startAudio`, the camera start and the camera switch checks it, `_capture(gen, ...)`
frees a capture that lands too late, and nothing later opens a device or starts the level poll. A connection still
being made is dropped when the room was left or its peer left (`_createPeerConnection` answers null, `_departures`);
a peer who is back before that dial ended is dialled once more (`_dial`, the ONE way to offer a leg: join and
rebuild). `setSframeKey` walks a COPY of the legs, since legs land and close under its awaits. `test/vc_build_race_test.dart`.

`VoiceChannelService.closeAll()` tears down everything:
1. Cancels VAD timer
2. Stops and disposes local video stream (no renegotiation -- closing everything)
3. Calls `closePeer()` on each peer (disposes PC, renderers, streams, SFrame cryptors)
4. Stops and disposes local audio stream
5. Disposes remaining video renderers/streams (only disposes synthetic streams -- libwebrtc-owned streams must not be disposed from Dart)
6. Resets all state maps and flags
7. Disposes `frameCryptor`
8. Stops local VAD recorder

CRITICAL: All `dispose()`, `close()`, `stop()` calls are awaited. Unawaited disposal leaks ~200 MB per session.

### Peer Connection Creation

`VoiceChannelService._createPeerConnection(peerId)`:
1. Closes any existing connection to that peer via `closePeer()`
2. Calls `createPeerConnection(iceServers)`
3. Initializes `_remoteDescSet[peerId] = false`. It never resets the held candidates: what the peer trickled since `closePeer` belongs to this leg (`closePeer` drops the old leg's list before its first await, 0.14)
4. Wires `onIceCandidate`: serializes candidate to JSON, sends via `network_api.voiceChannelSendSignal()` with signal type `'ice'`
5. Wires `onConnectionState`:
   - On `Connected`: fires `onPeerConnected` callback, then after 1s delay logs ICE route diagnostics (TURN/STUN/LAN/P2P) by walking `getStats()` candidate-pair reports
   - On `Closed`: calls `closePeer(peerId)`. On `Failed` after the leg once connected: `closePeer(peerId)`. On `Failed` BEFORE the first connect: holds it in `SetupFailureGrace` (`setup_failure_grace.dart`, `kSetupFailureGrace` 8 s, 0.14); only a connect or the leg's teardown cancels it, and the leg closes only if still failed at the deadline. A relay-only peer behind our coturn peer lock reports `failed` for an instant before its relay candidate lands, then revives.
6. Wires `onTrack`:
   - Audio tracks: calls `_enableSframeReceiver(peerId, pc)`
   - Video tracks: calls `_handleRemoteVideoTrack(peerId, event, pc)`
   - A track whose stream id is `hfwd-<origin>` is a gossip forward (see Gossip Mode); it never counts as the leg's own microphone

### Glare Prevention

`VoiceChannelService.onPeerJoinedMyChannel(peerId)` determines who creates the offer:
- In gossip mode, skips non-neighbors
- Skips if already connected OR mid-connect (`_connecting` reservation Set, added 2026-07-15: the join announcement arrives twice by design — MLS broadcast + plaintext fan — and `_peerConnections[peerId]` is only written after the native `createPeerConnection` await, so a bare containsKey check raced and tore down the first PC mid-negotiation)
- Lower `localPeerId` (lexicographic comparison) creates the offer; higher waits for incoming offer

**CRITICAL — `localPeerId` is the ROUTABLE DEVICE id** (`getLocalDevicePeerId()`, passed by `voice_channel_provider.onLocalJoined` since 2026-07-15), NOT `identityProvider.peerId` (master). Participant sets and signal senders are device-keyed; on a linked multi-device install a master-vs-device comparison made BOTH sides elect themselves offerer (deterministic glare → crossed answers → mismatched DTLS → dead mic until the first camera reneg). Contrast with `WebRtcService`'s data-channel tiebreaker below, which collapses to MASTER ids — there the relay shows each side a DIFFERENT device id for the same logical peer, so master collapse is what restores antisymmetry. The invariant in both cases: the two sides must compare the SAME pair of strings. See memory `feedback_vc_join_double_announce_race`.

`_handleSdpAnswer()` skips (logged, no throw) when the PC's `signalingState` is already stable — a duplicate/late answer previously surfaced as an unhandled "Called in wrong state: stable" platform error.

This same pattern applies to renegotiation glare in `_handleRenegOffer()`: if both sides sent a renegotiation offer simultaneously, the lower peerId wins (other peer rolls back via `setLocalDescription(RTCSessionDescription(null, 'rollback'))`).

### Signal Handling

`VoiceChannelService.handleSignal()` dispatches on `signalType`:

- `'sdp_offer'` -> `_handleSdpOffer()`: Creates PC, adds the microphone sealed (`_sendMicTo`), sets remote description, creates answer with Opus munging, sends answer. If camera is on, immediately adds video tracks and sends renegotiation offer.
- `'sdp_answer'` -> `_handleSdpAnswer()`: Sets remote description on existing PC, flushes pending ICE candidates. If camera is on, adds video tracks and sends renegotiation.
- `'ice'` -> `_handleIce()`: If remote description not set, queues candidate (capped at 100 per peer for security). Otherwise adds directly.
- `'reneg_offer'` -> `_handleRenegOffer()`: Handles renegotiation with glare prevention. After setting remote description and creating answer, calls `_checkRemoteVideoTrack()` as safety net for renderers.
- `'reneg_answer'` -> `_handleRenegAnswer()`: applied only on a connection that sent a re-offer and waits in have-local-offer (`_renegOut`; an answer for a leg since rebuilt would stand in for the fresh connection's initial answer, which is then dropped as stable), then checks for pending camera renegotiations.

### addTrack / removeTrack Pattern (CRITICAL)

NEVER use `replaceTrack` on Windows. The service exclusively uses `pc.addTrack(track, stream)` to add media and `pc.removeTrack(sender)` to remove it. This creates fresh transceivers each time, which reliably fires `onTrack` on the remote peer. The `replaceTrack` pattern silently fails on libwebrtc Windows -- the receiver renderer stays bound to a stale muted track.

`_addLocalAudioTracks(peerId, pc)`: puts the microphone on the leg through `_sendMicTo`.

`_sendCameraTo(peerId, pc, stream)`: the ONE door for our camera onto a leg: `addTrack`, the cryptor at once, then VP8 only. Always under `_withCamera`.

### Camera (Video) Management

`startCamera`/`stopCamera` are SERIALIZED against each other via a shared `_cameraLock` (chained-future) so a rapid stop->start can't open two V4L2 capturers at once. The public methods delegate to `_startCameraInner`/`_stopCameraInner`.

`startCamera()` -> `_startCameraInner()`:
1. Returns early if camera already on
2. **LINUX:** if `_localVideoStream` is still open from an earlier enable this session (stopCamera kept it open — see below), just resumes the existing track via `track.enabled = true` instead of reopening `/dev/video*`. Otherwise captures fresh.
3. Captures the camera in the chosen mode through `_openCamera` (only if no open stream; "Camera modes and their ladders"). Uses `sourceId` in optional array for device selection
4. For each existing PC in stable state: `_sendCameraTo` (add, seal, VP8), then a renegotiation offer. A room without a key yet keeps its legs in `_cameraAwaitsKey`; `setSframeKey` brings the camera to them
5. PCs not in stable state get added to `_pendingCameraReneg` set (renegotiated later when stable)
6. Returns the local video stream for provider to create renderer

`stopCamera()` -> `_stopCameraInner()`:
1. For each PC: gets senders, removes video senders via `pc.removeTrack(sender)`, sends renegotiation if stable
2. **LINUX:** does NOT stop/dispose `_localVideoStream` — only pauses it via `track.enabled = false`, keeping the V4L2 device OPEN for the whole channel session. libwebrtc's V4L2 `StopCapture()` does not join its CaptureThread, so closing + reopening `/dev/video*` races the RaceChecker and aborts the process (`video_capture_v4l2.cc:417`). (Dec 25: the machine code of the libwebrtc.so we ship now DOES join that thread; nobody has retested a reopen, so the rule stays.) The device is released exactly once in `closeAll()`, where nothing reopens after. Windows/macOS stop+dispose the stream normally (no V4L2, no race).

### Renegotiation

`_sendRenegotiationOffer(peerId)`: Creates offer on existing PC, munges Opus params, sends via `voiceChannelSendSignal` with type `'reneg_offer'`.

`_handleRenegOffer()`: Includes glare prevention (lower peerId wins). After creating answer, calls `_checkRemoteVideoTrack()` safety net.

`_checkRemoteVideoTrack(peerId, pc)`: Takes the newest video section the peer currently sends on (`videoReceiverInUse`, `video_receiver_in_use.dart`: current direction sendrecv or recvonly) when the peer has no renderer yet. Every video section lists a receive track, also one only we send on or one the peer stopped; desktop native knows a remote track only from `onTrack` until `onRemoveTrack`, so adding such an idle track to a stream failed with `MediaStreamAddTrack() track is null` (a harmless log line in every fleet run with a camera) and was no camera anyway. If found, creates a synthetic `MediaStream`, initializes an `RTCVideoRenderer`, stores both, enables SFrame receiver decryption for video, and notifies via `onRemoteVideoChanged` callback. Does NOT clean up renderers when video is gone -- renderers survive across camera off/on cycles so the same stream can resume receiving frames.

`_checkPendingCameraReneg(peerId)`: Called when a PC reaches stable state after answer. If the peer was in `_pendingCameraReneg`, `_bringCamera(peerId, pc)` puts the camera there (behind the camera lock, sealed) and offers it. A leg that just came up gets it the same way.

### SFrame Encryption

Four methods manage per-peer, per-kind SFrame encryption:

- `_sendMicTo(peerId, pc, track, stream)`: the ONE door for our microphone (HOL-SEC-332): `addTrack`, then `_sealMicTo`, before the key too. See "The microphone is sealed or silent" below.
- `_enableSframeReceiver(peerId, pc)`: Same for receivers (decryption).
- `_enableSframeSenderVideo(peerId, pc, {fresh})`: MOVES the `peer:video` cryptor onto the leg's current video sender (`rebindSender`; `fresh` after an `addTrack`, whose sender can carry the removed one's id); a move toward a peer whose SDP lacks `s=hollow-cam-sframe1` (0.14.x) rebuilds the leg on the camera's own timer (`_cameraCryptorMoved`, `_armCameraRebuild`, HOL-SEC-276). False when no cryptor sits on it. With a key that means it could not be made: the camera is taken off that leg unoffered (`_dropUnsealedCamera`) and `onCameraUnsealed` turns it off.
- `_enableSframeReceiverVideo(peerId, pc, {receiver})`: moves the decryptor onto the track event's receiver, else the newest video section settled as receiving (`_videoReceiverInUse`); same move rule.

`VoiceChannelService.setSframeKey(epoch, key)`: Called when MLS epoch key arrives. Uses `epoch % 16` as key ring index (keyRingSize=16). Enables encryption/decryption on all existing PCs for both audio and video. Since 0.8.6 this genuinely engages (rotateKey sets `isEnabled`; see FrameCryptorService below) — server-VC voice is actually SFrame-encrypted, and a keyless session (MLS-less server) sends no camera and plays no voice (HOL-SEC-331, HOL-SEC-313).

`VoiceChannelService.rebindReceiversFor(peerId)` (0.8.6, heal step 1): drops + re-enables the peer's receiver cryptors (audio + video when a renderer exists) and re-asserts the key index — fixes cryptors wedged on a dead transceiver or stale index without touching the PC.

`onSframeCryptorState` (0.8.6): service-level hook fired from `frameCryptor.onCryptorStateChanged` with the participant collapsed `'screen:X'` → X; the provider's heal ladder consumes it.

### Remote Video Track Handling

`_handleRemoteVideoTrack(peerId, event, pc)`:
1. Gets MediaStream from `event.streams.first` if available (libwebrtc-owned, `isSynthetic = false`). Otherwise creates synthetic stream via `createLocalMediaStream()` and adds the track (`isSynthetic = true`).
2. Disposes old renderer for this peer (if any). Only disposes old stream if it was synthetic.
3. Creates new `RTCVideoRenderer`, initializes it, sets `srcObject`.
4. Enables SFrame receiver decryption for video.
5. After 100ms delay (renderer needs a frame), notifies via `onRemoteVideoChanged` callback.

### Audio Controls

- `setMuted(bool)`: Toggles `track.enabled` on local audio tracks
- `setDeafened(bool)`: Sets volume 0.0 or the wanted volume on every remote audio receiver, per peer
- `setRemoteVolume(peerId, volume)`: Per-peer volume control; while deafened it only records the value, un-deafen applies it
- **Both go through the leg's `RemoteAudioGuard`** ("The audio guard" below), which sends each volume with `setRemoteReceiverVolume()` (`core/services/remote_track_volume.dart`), keyed by (connection, receiver), never a track id (HOL-SEC-190: the sender writes the track id, and the old native lookup checked local tracks first, then every connection). Both cover EVERY audio receiver of the leg but accepted forwards, and the pass after each description puts the wanted volume on a receiver opened later. The legs are done side by side and an unknown receiver only makes its own leg report false: an error that threw out of the loop once left every peer after it audible while the user believed they were deafened. `voice_service.setRemoteAudioVolume` (DM calls) uses the same guard. See memory `feedback_remote_track_volume_not_found`.
- **Native threading (2026-07-18, dispose path 2026-07-19):** audio-track `setEnabled`/`setVolume`/dispose-path `RemoveTrack` are SYNCHRONOUS WebRTC signaling-thread hops, and the LiveKit core releases the microphone while all audio tracks are disabled/removed (mic indicator off on mute = full audio-HAL teardown/open per toggle; 662 ms `trackDispose` hangup stall on Windows). On the merged UI/platform thread that froze the UI 2+ s (Pixel). The fork runs these ops on serial background workers — `audioTrackOpExecutor` (Android MethodCallHandlerImpl) / `HollowAudioTrackOpQueue` (darwin) / `HollowAudioOpQueue` (desktop C++, flutter_webrtc_base) — order preserved, camera-track paths stay synchronous. Desktop lesson: even the track-vector GETTERS (`audio_tracks()`/`video_tracks()`) hop — the platform thread does map-only work and the entire stream walk runs on the worker. NEVER call audio track proxy methods on the platform thread (one exception, Android's `silenceReceivers`: see "The audio guard"). Known open cost: camera-OFF `trackDispose` ~633 ms (sync video path). See memory `feedback_android_audio_track_proxy_ui_freeze`.

### Live Device Switching (2026-07-10)

Settings picker changes apply mid-session via `setAudioInputDevice(deviceId)` / `setCameraDevice(deviceId)` / `setAudioOutputDevice(deviceId)` (called from voice_channel_provider's device-provider listeners; see providers_voice_files.md).

- **Mic**: captures the NEW device first (failure keeps the old mic working), preserves mute via `track.enabled = !_isMuted`, re-sends the voice chain settings, then for EVERY mesh PC: removeTrack(old audio sender) + addTrack, `_sendMicTo` (the cryptor moves onto the fresh sender), reneg if stable else `_pendingMicReneg`. An old sender that does not come off keeps its cryptor and the leg is skipped. Old stream disposed LAST. Restarts the local VAD recorder (`record` package holds its own handle on the old device). Dedup guard `_capturedAudioInputDeviceId` (set at every getUserMedia site) absorbs duplicate listener fires.
- **Camera**: same swap under `_cameraLock`, per-PC video-sender replacement through `_sendCameraTo` (the rebind moves the cryptor; no `disableSender` first, it would hide the move) + reneg. Returns the NEW stream so the provider rebinds `_localCameraRenderer.srcObject`. **NO-OP on Linux** (V4L2 open-once rule — applies next camera start).
- **Output**: `Helper.selectAudioOutput` (process-global on desktop, applies immediately); null (system default) applies next session.
- **Receive side of a remote peer's switch**: the swap lands here as a NEW audio transceiver → onTrack fires → `_rebindSframeReceiver(peerId, pc, event.receiver)` drops the old receiver cryptor (`disableReceiver`) and enables on the event's receiver + `setKeyIndexForPeer`. Without the rebind the fresh track plays raw SFrame ciphertext (gibberish). `_enableSframeReceiver`'s fallback walk picks the NEWEST audio receiver (dead transceivers from prior switches come first).

### Voice Activity Detection (VAD)

Two-tier detection: remote peers via WebRTC getStats, local mic via `record` package amplitude.

Remote VAD (`_pollAudioLevels()` every 200ms):
- Iterates a SNAPSHOT of the legs (each `getStats()` is awaited and a member can leave meanwhile; a leg closed or replaced mid-poll is skipped), calls `_checkAudioLevels()` which reads `getStats()` for `inbound-rtp` audio reports. Iterating the live map threw `Concurrent modification during iteration` when a peer left mid-poll (#176's log).
- SINGLE FLIGHT (`_pollInFlight`, 1:1 `_vadInFlight`): a beat landing while a poll still awaits stats is skipped, never queued; a mesh whose stats pass outlasts the beat stacked polls and their native calls without bound. A poll gives up after 3 s, so a getStats that never answers cannot freeze speaking state for the session. `test/vc_poll_levels_test.dart`.
- `_detectSpeech()`: Checks `audioLevel` (0.0-1.0, threshold 0.01) first, falls back to `totalAudioEnergy` delta (threshold 0.0001)
- Maintains `_prevEnergy` map for delta calculation using `'in-$peerId'` keys

Local VAD (`_startLocalVad()`):
- Creates `AudioRecorder` from `record` package, starts PCM stream at 16kHz
- Subscribes to `onAmplitudeChanged(150ms)`: converts dBFS (-60..0) to normalized 0.0..1.0, sets `_localSpeaking = true` if level > 0.30

`_speakingPeers` set updated on change, fires `onSpeakingChanged` callback with copy.

### Gossip Mode

A voice channel is a full mesh up to 16 people (the app's voice leg cap `maxVoicePcs` is 15 legs); gossip mode starts at 17 (`VOICE_GOSSIP_THRESHOLD_UP` = `_DOWN` = 17 in `gossip.rs`, 0.14). When `gossipMode = true` and `gossipNeighbors` is set, `onPeerJoinedMyChannel()` only connects to peers in `gossipNeighbors`.

**Voice forwarding ships OFF (0.14):** `gossip_forward.gossipForwardingEnabled = false`. Re-sending a remote track into a sending stream races the audio device's capture thread and libwebrtc aborts the Windows process (RTC_CHECK_RUNS_SERIALIZED), and the stream would carry our microphone too. So above 16 people a member hears only its overlay neighbours until the media forwarder lane carries voice. The forwarding code stays dormant behind the flag:
- A listener asks each leg for the voices it hears on no leg of its own (`forwardWants`; targeted `vc_fwd_want` signal, Olm; Rust `handle_envelope_voice_channel_fwd_want` counts it only from a participant, origins only participants other than the sender, at most 64).
- The forwarder marks each forwarded track in the SDP it sends with stream id `hfwd-<origin>` (`markForwardedTracks`), so the neighbour keys the SFrame decryptor (cryptor kind `fwd:<origin>`), the volume and the speaking light to the originator.
- A forwarded voice counts only with forwarding on, from the leg we asked for that member, for a member we hear on no leg of our own, and only once its SFrame cryptor is bound; silence is kept per forwarder. A peer cannot pass its own microphone off as a forward to slip past our volume.
- Debug builds only: a `debug_voice_gossip_at` file in the data dir (`<count> [chain]`) lowers the switch point and can force a chain topology for fleet tests.

### SDP Opus Munging

`_mungeOpusParams(sdp)`: Finds the Opus payload type from `a=rtpmap` lines, then replaces or inserts `a=fmtp` line with: `minptime=10`, `useinbandfec=1`, `maxaveragebitrate=$opusBitrate`, and optionally `stereo=1;sprop-stereo=1`. Every offer and answer, renegotiations included (`_sendRenegotiationOffer`, `_handleRenegOffer`), is munged: the peer's encoder follows our `stereo=1` (`test/voice_reneg_opus_stereo_test.dart` keeps the room path so).

### Peer Cleanup

`closePeer(peerId)`:
1. Removes and closes/disposes the PC
2. Clears pending candidates, remote desc state, pending camera reneg
3. Disposes video renderer (sets srcObject=null first), notifies `onRemoteVideoChanged(peerId, null)`
4. Disposes remote video stream (only if synthetic)
5. Cleans up forwarded sources, prev energy
6. Calls `frameCryptor.disableForPeer(peerId)` to dispose per-peer cryptors

### Callbacks

- `onSpeakingChanged`: fires when the set of speaking peer IDs changes
- `onRemoteVideoChanged`: fires when a peer's video renderer arrives or is removed
- `onPeerConnected`: fires when a peer's audio PC reaches connected state (used by provider to send screen share offers)

---

## VoiceService

File: `lib/src/core/services/voice_service.dart`

Manages a single `RTCPeerConnection` for 1:1 DM voice/video calls. Separate from `WebRtcService` which handles data channels. Created when a call starts, destroyed when it ends. Each call gets its own ICE negotiation.

### Constructor and State

Takes `localPeerId` and optional `iceServers` (defaults to STUN-only: the relay's own `stun:<relay>:3478`, no third-party STUN since HOL-SEC-237). The provider sets `iceConfigFor` (`IceConfigNotifier.forPeer`), read when the call leg is built; a relay-only leg sends only cleaned relay candidates and scrubbed SDPs (`ice_privacy.dart`).

Key state:
- `_pc`: single RTCPeerConnection
- `_localStream`: local audio MediaStream
- `_localVideoStream`: local camera MediaStream
- `_activePeerId`, `_activeCallId`: current call context
- `_isMuted`, `_isVideoEnabled`, `_useFrontCamera`: media state
- `_pendingCandidates`: ICE candidates received before setRemoteDescription
- `_remoteDescriptionSet`: boolean guard for candidate queuing
- `_localRenderer`, `_remoteRenderer`: RTCVideoRenderer for video self-preview and remote video
- `_remoteStream`, `_remoteStreamIsSynthetic`: remote video stream ownership tracking
- `_frameCryptor`: FrameCryptorService instance for SFrame E2EE

Audio quality: `opusBitrate` (default 32000), `opusStereo` (default false). Set by CallNotifier before offer/answer creation. Voice processing: `voiceChain` sent via `Helper.setVoiceChain()` in `_captureLocalAudio()` (`_syncVoiceChain`, before getUserMedia) and after a mic switch (see VoiceChannelService above for semantics). `updateVoiceChain(settings)` applies a change live and returns true only when it re-captured the mic (WebRTC NS flipped): the caller (CallNotifier `_applyVoiceChainChange`) then renegotiates, like a device switch; `reconcileVoiceChain()` runs under `VoiceChainWatch` from 4 s after the call connects until it ends. WebRTC APM AGC is disabled here too (`autoGainControl: false`, AEC+NS on) — see VoiceChannelService above + `project_voice_agc_loudness_rvox`. NOTE: iOS VPIO is deliberately NOT bypassed (kills Apple AEC → feedback howl on speaker; do-not comment at the capture site).

### SDP Offer/Answer Flow

Every call is set up audio only. The camera of a video call comes on once it is connected (`toggleVideo`), when there is a key to seal it with; the old path that put it into the first offer is gone.

`VoiceService.createOffer(peerId, callId)`:
1. Stores active peer/call IDs
2. Calls `_initPeerConnection()` to create PC with callbacks
3. Calls `_startLocalAudio()` to capture mic and add audio tracks to PC
4. Creates offer, munges Opus params, sets local description
5. Returns SDP string

`VoiceService.handleOffer(peerId, callId, sdp)`:
1. Same setup as createOffer (init PC, start audio)
2. Sets remote description from incoming SDP
3. Flushes pending ICE candidates
4. Creates answer, munges Opus params, sets local description
5. Returns SDP answer string

`VoiceService.handleAnswer(sdp)`:
1. Sets remote description on existing PC
2. Flushes pending candidates
3. Schedules `_checkRemoteVideoTrack()` after 150ms delay as safety net

### Renegotiation (Mid-Call Media Changes)

`VoiceService.createRenegotiationOffer()`: Creates offer on existing PC, returns SDP. Used when toggling video mid-call. Self-heals first: if `signalingState` is have-remote-offer/have-remote-pranswer (a previously failed inbound renegotiation), rolls the stale remote offer back to stable before `createOffer` (otherwise createOffer errors with "Error (null)" forever).

`VoiceService.handleRenegotiationOffer(sdp)`: Sets remote description, creates answer. Schedules `_checkRemoteVideoTrack()` after 150ms delay. **On ANY failure, rolls the PC back to stable** (setLocalDescription/setRemoteDescription with type `'rollback'`, best-effort both) then rethrows — a poisoned offer must never wedge the call in have-remote-offer (which kills video in BOTH directions for the rest of the call).

**Camera codec constraint: `_constrainCameraCodecs(trackId)` (CRITICAL, all platforms):** `setCodecPreferences` on the camera sender's transceiver keeping ONLY VP8 + rtx/red/ulpfec. H.265/AV1 payload types kill the iOS answerer outright; even H264/VP9 entries make iOS's FIRST call of a session fail applying its own answer while VideoToolbox is cold ("Failed to set local video description recv parameters" → first call black, later calls fine). VP8/libvpx is software everywhere and is what negotiation picked in every working session. Applied in `toggleVideo` enable, `_addLocalVideoTracks` (initial video call, awaited before createOffer), and `voice_channel_service._preferVp8ForVideoTrackOnPc` (same constraint for VC cameras). Screen share (separate PC) deliberately NOT constrained. **A re-offer narrows EVERY video section to VP8** (`_offerVideoAsVp8Only`, 0.14): a section the far side's camera created never passed `_constrainCameraCodecs` here, so a re-offer would put our whole codec list, H.265 and AV1 included, on it and an iOS answerer fails to apply it.

**A 1:1 call's camera carries SFrame (0.14), like every other media path.** `_bindSframeVideoSender()` puts the camera cryptor on the CURRENT video sender (each enable or device switch adds a new sender) or drops it when the camera is off; `_bindSframeVideoReceiver(receiver, fresh:)` puts the decryptor on the given receiver, else the NEWEST video receiver (dead transceivers come first). Both run on every camera add, device switch, onTrack, key apply, heal and transport rebuild; `rebindSframeReceivers()` re-binds after a key change. Missing one of these plays raw SFrame bytes as a black or garbage frame.

**A 1:1 camera is sealed or off (HOL-SEC-331).** Its rules, each with a test in `camera_mode_call_test`:

- `_sendCamera` is the ONE door onto a sender, always under `_withCamera`: `addTrack`, cryptor, then the VP8 preference. No key or no cryptor = off the sender again, and the toggle reads off.
- A description of ours goes through `_describe`, which waits while a camera is between `addTrack` and its cryptor (at most `nativeStepBound`, then the renegotiation fails). A peer's offer landing there used to be answered with the unsealed sender in it. The room has the same pair (`_sendCameraTo`, `_describe`).
- An ICE restart leaves the camera's cryptor alone, like the microphone's ("An ICE restart keeps our senders' cryptors" below). Only the decryptors are made again.
- The heal for a lost section adds the camera again behind the same lock, apart from the mic's.
- A sender native will not let go of gets a disabled track, so what it still sends is black.

**Diagnostics:** `_probeVideoStats(label)` / `_scheduleVideoStatsProbes(label)` — `[HOLLOW-VIDEO-STATS]` inbound/outbound video RTP stats (frames encoded/sent/received/decoded, codec, size) probed at 2/6/12s after video enable (`'send'`) and after a remote video track binds (`'recv'`). `_handleRemoteVideoTrack` also re-asserts `renderer.srcObject = stream` at +400ms/+1200ms (guarded by renderer/stream still current) and logs `renderer.value` (width/height) — distinguishes "no frames arriving" (value stays 0x0) from binding/UI failures.

`_checkRemoteVideoTrack()`: Safety net for when `onTrack` does not fire after renegotiation. Takes the newest video section the peer sends on (`videoReceiverInUse`, as the voice room does), never an idle receiver. If `_remoteRenderer` is already non-null, returns immediately (trusts that onTrack built it correctly -- running safety net here would pick up stale inactive transceivers from previous toggles). Creates synthetic stream, builds renderer, commits new state BEFORE disposing old state (so dispose failure doesn't trash working renderer). Notifies UI via `onRemoteVideoTrack` callback.

### ICE Candidate Handling

`VoiceService.handleIceCandidate(callId, candidate, sdpMid, sdpMLineIndex)`:
- If remote description not yet set or no PC, queues the candidate **against its call id**
- Otherwise adds directly via `pc.addCandidate()`

**CRITICAL — the queue is call-keyed** (`services/pending_ice_queue.dart`, 2026-08-26). The answerer queues candidates while `_captureLocalAudio()` is still opening the mic (~220ms cold), and then builds the peer connection on top of them, so a blanket `.clear()` at construction discarded the candidates for the very call being set up. `PendingIceQueue.discardExcept(keepCallId)` drops only other calls'; `_teardownMedia(keepCandidatesForCallId:)` and `_initPeerConnection` both pass the call in flight. The failure was intermittent rather than obvious because ICE still succeeds one-directionally via peer-reflexive discovery. See memory `feedback_pending_ice_queue_call_keyed`.

`_flushPendingCandidates()`: takes only the ACTIVE call's queued candidates (`take(callId)`) and adds them; an entry for any other call is stale and libwebrtc would reject it against these ICE credentials. A queue cap of 256 latches one `[SENTINEL]` line per overflow episode. The flush stops once the PC it started on is gone or replaced (0.14), so an old call's candidates never reach a closed or newer PC; the screen share flush has the same guard. A VC leg's flush keeps only candidates whose `ufrag` names the remote description's `a=ice-ufrag` (`candidateFitsRemoteSdp`; a candidate without a ufrag is kept).

Non-relay remote candidates are still added under the "Always relay" policy: a self-hosted coturn without the peer lock still uses those pairs.

### Peer Connection Setup

`_initPeerConnection(peerId, callId)`:
1. Closes/disposes existing PC if any
2. Logs ICE config diagnostics (number of server groups, TURN availability)
3. Creates PC via `createPeerConnection(iceServers)`
4. Wires `onIceCandidate`: Logs candidate type (host/srflx/relay), sends via `network_api.callSendSignal()` with JSON payload containing call_id
5. Wires `onTrack`: Video tracks go to `_handleRemoteVideoTrack()`, audio auto-plays via libwebrtc
6. Wires `onIceConnectionState` and `onIceGatheringState` for logging
7. Wires `onConnectionState`:
   - `Connected`: fires `onConnected` callback, logs ICE route diagnostics after 1s delay
   - `Failed`/`Closed`/`Disconnected`: fires `onDisconnected` callback, except a `failed` before the first connect, which `call_provider` holds in `SetupFailureGrace` (8 s, 0.14) and hangs up only if still failed at the deadline (the relay-only caller used to hang up with "didn't connect"). The share and data channel lanes (`screen_share_service`, `webrtc_service`) hold it the same way.

### Media Controls

`toggleMute()`: Toggles `track.enabled` on first audio track. Returns void.

`setRemoteAudioVolume(volume)`: Sets the volume of every remote audio receiver through the call's `RemoteAudioGuard` (connection + receiver id, HOL-SEC-190; "The audio guard" below) and remembers it for receivers the far side opens later in the same call. Range: 0.0 (silent) to 2.0 (2x).

`toggleVideo()`: SERIALIZED via a chained-future `_videoToggleLock` (each toggle awaits the prior one's full completion) so rapid on/off can't overlap. Delegates to `_toggleVideoInner()`. On **non-Linux** (Windows/macOS) uses the addTrack/removeTrack pattern (NEVER replaceTrack):
- **Disable**: Gets senders, finds video sender, retires it (`_sectionBook`) and `pc.removeTrack(sender)`; the caller's re-offer stops that section if only we sent on it (#176 round 3: a sender that once sent is never reused, so every toggle used to leave one more video section on both ends). Stops tracks, disposes `_localVideoStream`. Disposes `_localRenderer`. Sets `_isVideoEnabled = false`.
- **Enable** (`_turnCameraOn`): Cleans up any leaked stream from a previous failed enable. Captures the camera in the chosen mode (`_openChosenCamera`). `_sendCamera` = `addTrack` (fresh transceiver) + VP8 only + `_sealCamera`: with a key and no cryptor the camera comes off again and the toggle returns false. Starts the ladder. Initializes local renderer. Sets `_isVideoEnabled = true`.

On **Linux** (`CameraLane.deviceStaysOpen`), `_turnCameraOff` only pauses and `_resumeCamera` turns it back on: they NEVER close/reopen the V4L2 device (that races libwebrtc's CaptureThread and aborts — `video_capture_v4l2.cc:417`). Instead the camera is opened ONCE on the first enable (`getUserMedia` + `addTrack`) and subsequent toggles flip `track.enabled` (pause/resume frames); the local preview renderer is disposed on pause and recreated on resume so the UI doesn't show a frozen frame. The device is released only in `endCall` (`_teardownMedia`), where nothing reopens after. Tradeoff: the camera LED may stay lit on Linux while video is "off" (frames suppressed, nothing transmitted; the remote gets `video_state:enabled=false` to hide the tile).

Caller (CallNotifier) triggers SDP renegotiation after toggleVideo returns (a no-op SDP for the Linux pause/resume case — harmless).

`switchCamera()`: Mobile only. Calls `Helper.switchCamera()` on the video track and sets `_useFrontCamera` from its RETURN value (true = front — never blind-toggle; >2-camera devices drift), returns it to the provider (`isFrontCamera` state → preview mirror). In-place capturer swap: same track/sender, so no renegotiation and no SFrame rebind. Both services (DM + VC) share this shape; when no explicit camera device is picked, capture passes `facingMode: _useFrontCamera ? 'user' : 'environment'` so a re-enable reopens on the last-used side.

### Live Device Switching (2026-07-10)

`setAudioInputDevice` / `setCameraDevice` (both return bool "swap happened — caller MUST renegotiate", called from CallNotifier's device-provider listeners) / `setAudioOutputDevice`. Same shape as the VoiceChannelService versions (see above): new-capture-first, removeTrack+addTrack, mute preserved, voice chain settings re-sent, the new sender sealed in `_sendMic`, old stream disposed last; camera variant serialized on `_videoToggleLock`, sends through `_sendCamera` + `_initLocalRenderer`, turns the camera off (`onCameraChange`) when the new one cannot be sent or sealed, NO-OP on Linux. Dedup guards `_capturedAudioInputDeviceId`/`_capturedCameraDeviceId`. Receive side: `pc.onTrack`'s audio branch calls `_rebindSframeAudioReceiver(event.receiver)` (disableReceiver + enableForReceiver; no-op before key exchange) — without it a remote mic switch plays as ciphertext gibberish.

### The microphone is sealed or silent (HOL-SEC-332, R-ME-28)

The same rules in both services, each with a test in `mic_seal_call_test` or `mic_seal_room_test`:

- **One door:** `_sendMic(pc, ...)` in a call, `_sendMicTo(peerId, pc, ...)` in a room: `addTrack`, cryptor, and `_describe` holds our own descriptions back meanwhile (`_whileSealing`, shared with the camera; both may be under way at once).
- **Before the key too.** `rebindSender(beforeKey: true)` makes an ENABLED cryptor with no key in its slot, and libwebrtc's `encryptFrame` drops every frame of such a one (read in m150, and in the binaries we ship for Linux, iOS and Android). So a leg that comes up before the room's key is silent, `rotateKey` alone opens the voice, and there is no renegotiation. A receiver of ours plays nothing unsealed anyway (HOL-SEC-313); a 0.15.2 one does while it has no key, so in a room with no key it no longer hears us. A cryptor made this way must not say "there is a key" (`isEnabled`), and its MissingKey must not start a heal: both are guarded in `FrameCryptorService`.
- **A call has no window before the key:** the provider applies it before the offer or answer leaves.
- **A failure takes the microphone off that connection** (`removeTrack`, never `replaceTrack`). The track is SHARED by a room's legs: disabling it silences everybody, so a room leg that will not let go of the sender is closed instead. A call disables it (`_micStuckOn`).
- **`_applyMic` decides a call's `track.enabled`**: mute, push-to-talk and the hold on a sender that will not let go of an unsealed microphone meet there. It runs again when a switched microphone becomes the call's: a mute that landed during the swap was set on the old track only, and the new one went out live (HOL-SEC-333). A room's `setMuted` covers the current stream, the one a switch is replacing (`_leavingMics`, on every leg the switch has not come to) and the ones a leg would not let go of (`_keptMics`).
- **Tries (`mic_seal.dart`):** a fresh sender after 1 s and after 4 s more, then one fresh connection (`onMediaRebuildWanted` / `_forcedRebuild`), then `onMicUnsealed` or, while another member still hears us, "Connection lost" on that member's tile (`_showHealth` keeps it there against a healthy transport). The count outlives the rebuild; `closePeer` and `_teardownMedia` only pause the timer. What starts over: in a call an unmute; in a room an unmute only while nobody hears us (push-to-talk comes through there on every press); in both a new microphone or a fresh connection. While it runs, the lost-section heal keeps out (`off`), or every answer of the peer would be one more try. So `off` must always end: every try carries a deadline (`tryWait`, 20 s), and any throw or refusal that leaves no microphone of ours on the connection calls `failed()` (`_sendMicAgain`, `_afterFailedSwap`). A path that only logs there leaves the person silent for good, with nothing on the screen.
- **An old microphone that will not come off** during a switch keeps sending: a call releases the new capture, a room keeps the old stream alive for that leg alone (`_keptMics`), and it stops with the leg or at the next switch that gets it off.
- **A room's marks:** `tries.marked` says the tile shows "Connection lost" because of us. A seal clears exactly that, and a member given up on while nobody heard us gets the mark once somebody does, since an unmute then starts no round for them.
- **A slow seal delays a room's answer, it never drops it** (`_describe(bound: micSwapBound)`): the peer sits in have-local-offer until an answer comes and offers nothing meanwhile. Past the bound the leg is rebuilt. An offer of ours that lost a glare is offered again (`_pendingMicReneg` at the rollback). A 1:1 call has no such rule yet: both ends roll back, and the microphone's new section can stay unnegotiated.
- **A sender cryptor that will not move to a new room key** (`rotateKey` answers which) seals for nobody. The microphone comes off that leg and the same tries bring it back.
- **An ICE restart keeps our senders' cryptors, so nothing touches them** (`healSframeAfterTransportRebuild` makes only the decryptors again). Read in the m150 tree we build from (webrtc-sdk 150.7871.10): the transformer lives on `RtpSenderBase` (`pc/rtp_sender.cc` `SetFrameTransformer`), a re-offer takes the sender's StreamParams from the current description (`pc/media_session.cc` `AddStreamParams`), `BaseChannel::UpdateLocalStreams_w` keeps an existing stream, and `SetSsrcTask` returns early on the same SSRC, attaching the transformer again on a new one. Making the cryptor again was worse than useless: the native constructors attach the new transformer switched OFF, so frames pass as they are until `setEnabled(true)` arrives from Dart.
- **`track.enabled = false` is no way to silence a microphone for a moment.** For audio the plugins queue it on a worker and answer at once, so the next native step can overtake it, and with every audio track off libwebrtc closes the capture device (about 0.5 s per change, 998 ms measured on a Pixel). A video track is switched before the call answers, on all platforms.

### SFrame Encryption for DM Calls

`VoiceService.setSframeKey(peerId, key)`:
1. Takes the connection's `FrameCryptorService` (`_cryptor()`, made with the microphone's sender at setup)
2. Sets shared key at index 0 (DM calls use a single random key exchanged in CallInvite)
3. The microphone's cryptor is already there and starts letting frames through; a sender that has none is sealed behind the mic lock
4. Enables on receiver (incoming audio) via `_frameCryptor.enableForReceiver()`

### Remote Video Track Handling

`_handleRemoteVideoTrack(peerId, event)`:
1. Stashes old renderer/stream state before building new
2. Picks new stream: prefers `event.streams.first` (libwebrtc-owned, NOT disposed from Dart). Falls back to synthetic stream if `event.streams` is empty (Windows/libwebrtc renegotiation quirk)
3. Builds new `RTCVideoRenderer`, initializes, sets `srcObject`
4. Commits new state FIRST, then best-effort disposes old (only disposes synthetic old streams)
5. After 100ms delay, notifies UI via `onRemoteVideoTrack` callback
6. Error handling: does NOT trash existing state on error -- previous renderer may still be usable

### Call End Cleanup

`VoiceService.endCall()` calls `_teardownMedia()` (a reusable full-teardown helper) then clears call identity. `_teardownMedia()` is ALSO run at the START of `createOffer`/`handleOffer` (before media capture) so a re-entrant call — e.g. a second inbound offer during the getUserMedia window — can't orphan the prior session's streams. It:
1. Stops and disposes local audio stream (all tracks stopped individually)
2. Stops and disposes local video stream (on Linux this is the single V4L2 device close per call)
3. Disposes local and remote renderers (srcObject=null FIRST so a Linux "texture not found" throw can't strand a half-disposed renderer; only synthetic remote streams are disposed)
4. Closes and disposes PC — `close()` and `dispose()` get SEPARATE try/catch so a `close()` throw can't skip the thread-set-freeing `dispose()`
5. Disposes `_frameCryptor`
6. Clears media state

`createOffer`/`handleOffer` also wrap their body in try/catch -> `await endCall(); rethrow` so a throw mid-setup (e.g. unsupported-codec SDP) disposes the partial PC + capturers instead of leaking them. A build that is no longer the newest (`_build`) throws `MediaSuperseded` instead and ends nothing: the newer build or end already took the fields, and what lands late frees itself (`_capture`, `_initPeerConnection`, `_initLocalRenderer`; the camera toggle and camera switch follow the same number). `_teardownMedia` stops between its steps once overtaken, and clears the stream fields before its first await.

### SDP Opus Munging

Identical to VoiceChannelService's `_mungeOpusParams()`. Finds Opus payload type, replaces/inserts `a=fmtp` line with bitrate and stereo params. EVERY description this end sets goes through it: the first offer and answer AND every renegotiation offer and answer (`createRenegotiationOffer`, `handleRenegotiationOffer`). The far end's encoder follows what OUR description asks (`stereo=1`), and libwebrtc writes its default `minptime=10;useinbandfec=1` in each new offer or answer; until 0.15.2 the 1:1 re-offer and its answer skipped the munge, so a Music or Hi-Fi call went mono for good after the first mid-call noise suppression switch, device switch or camera toggle (`test/voice_reneg_opus_stereo_test.dart`).

### SDP Dump Logging

`_dumpSdp(label, sdp)`: Logs key SDP lines (m=, a=sendrecv/recvonly/sendonly/inactive, a=ssrc, a=mid, a=msid) for debugging. Does not log the full SDP.

---

## Link resilience (all real-time lanes, 2026-08-27)

One shared stack holds a media link open across network trouble instead of
hanging up. Pure decision modules plus one driver, used by DM calls, the voice
mesh, and (partly) screen share.

| File | Role |
|---|---|
| `services/link_resilience.dart` | The hold-open ladder. Pure, no timers. |
| `services/video_quality_ladder.dart` | Outbound camera rungs, floor = `VideoRung.paused`, and the governor that moves between them. |
| `services/camera_quality.dart` | The chosen camera mode: its capture constraints and its ladder (`cameraLadder`). |
| `services/camera_lane.dart` | `CameraLane`: what one call or room knows of its running camera. See "Camera modes and their ladders". |
| `services/media_quality_probe.dart` | `getStats()` to loss/RTT/bandwidth verdicts. |
| `services/link_watchdog.dart` | Composes the three, owns the 1s timer. |
| `providers/link_health_provider.dart` | `callLinkHealthProvider`, `vcLinkHealthProvider`. |
| `ui/components/link_health_chip.dart` | `LinkHealthChip` / `LinkHealthBanner` / `LinkHealthHeader`. |
| `services/ice_route_probe.dart` | `IceRoute` from the transport's SELECTED pair, `MediaRoute` (direct, relayed, memberForwarder, relayForwarder). |
| `providers/media_route_provider.dart` | `callMediaRouteProvider`, `callShareRouteProvider`, `vcMediaRouteProvider` (by leg DEVICE id), `vcShareRouteProvider` (by ORIGINATOR). |

**Media route (0.14).** The call route badge reads the route from the watchdog's existing stats sample (`_publishRoute`), so it costs no extra native round trip and follows ICE restarts and network moves; a share leg reads it from the liveness poll it already runs and clears it while its transport is down. The parser prefers the transport's selected pair: after an ICE restart the old pair can still read succeeded and nominated. A share passed along by a forwarder is named by who forwards it (`shareRouteOf`), and a share our own app forwards has no route (the inbound hop is not one we can read). UI: wiki `ui_call_surfaces`, "Route badge".
**Call delay (0.15.1).** The same watchdog sample feeds the delay meter's network half (`NetworkDelaySampler` inside `MediaQualityProbe`, `onDelay`): the selected pair's round trip and the voice's jitter-buffer wait per window. No lane runs its own getStats loop for it. Wiki `ui_call_surfaces`, "Delay meter".

**Share leg liveness (fast failover, a18 Dec 12).** Every share leg polls `getStats()` once a second after it connects (`ScreenShareService._consentLooksStale`); the same reading feeds the route badge, the sender's `Send stats:` line and the watcher's `Recv stats:` line. The leg is declared dead (`suspect-fast: no inbound activity on any candidate pair for 3s`, then `onDisconnected`) only when no inbound counter (`responsesReceived`, `requestsReceived`, `packetsReceived`, `bytesReceived`) has RISEN on ANY candidate pair for 3 s. It judges every pair, never one picked: a Windows peer with several adapters (Ethernet, VirtualBox, Tailscale) holds a TURN allocation per adapter and several succeeded, nominated relay pairs, and the old pick (first nominated succeeded pair) landed on one carrying nothing (`packetsReceived=0`), so every relayed Windows watcher declared a healthy leg dead about 3 s after it connected. A dead peer sends nothing on any pair, so a real death still fires within about 4 s; a pair dropping out of the reading counts as nothing. What a false declaration cost: in a voice room the watcher re-asked the share (`_rerequestDirectShare`, a new leg, a visible blink) and the sharer freed the viewer's slot and closed its leg; in a DM call nothing listens to it, but the watchdog stood down for the rest of the leg. `test/share_leg_liveness_test.dart`. A watched leg logs `[HOLLOW-SCREEN] Recv stats:` every 5 s (`ShareRecvStats`, `share_recv_stats.dart`): size, decoded fps over the window, received/decoded/dropped frames and freezes (window, then total in brackets), freeze time, jitter buffer delay per frame, packets lost, kbps, decoder, and the selected pair's types.

**Blind share legs (#202, 0.15.2).** A leg can be connected, fed and black: a forwarder egress leg attached after the share's 16-bit seq wrapped failed SRTP authentication on every packet (`Failed to unprotect SRTP packet, err=7`), no packet reached the video receiver (so no `inbound-rtp` stats and no `Recv stats:` line), the liveness watchdog stayed content because bytes arrived, and the share's audio (its own data channel) kept playing. The forwarder now numbers each leg from rollover 0 (wiki `rust_voice_handler` "Engine layer selection"), and every watched leg also judges blindness from the same 1 s reading (`ShareBlindLeg`, `share_blind_leg.dart`): 64 KiB or more reaching the candidate pairs beyond what the audio receiver reads while the video receiver's `packetsReceived` does not move, or 10 or more frames received while `framesDecoded` does not move, within one 8 s window. Each sign is a RATE: a window that ends short of its count starts over, so a still share (a phone sends no frames while its screen does not change) never adds its RTCP up to the count over minutes (review, Dec 14). Any change in a counter sum counts as movement and starts a new window (a fallen sum is a re-made receiver). Padding authenticates and counts as packets; a first keyframe lands well inside 8 s. It fires once per peer connection (`[HOLLOW-SCREEN] Blind leg: ...`, then `onBlind`), never closes the PC: in a voice room a forwarder leg walks the ladder (`_fallbackToDirect`: detach, `screen_watch` with `direct_failed`, the sharer skips that forwarder for this viewer; the leg's `onDisconnected` is cleared first, since the detach ends it, and the leg is marked blind so the 20 s no-show timers (`_showsShare`) never take its renderer for the share: no new leg in time stops the watch with the toast), a direct leg or a spent ladder re-watches (`_rewatchShare`, 3 per share); a DM call re-watches from the call's 3. `test/share_blind_leg_test.dart`, `share_leg_liveness_test.dart`, `vc_share_stop_keeps_watch_test.dart` and `dm_share_sframe_test.dart` (#202 cases).

Where the flair renders (since the call surfaces rebuild, sessions 22 and 23):
DM = `DmCallRow`, the stage's `CallPersonTile`, the phone call screen's "Weak
connection" badge. Mesh = **per participant** (`_VoiceParticipantRow` in the
channel sidebar, `CallPersonTile` on the stage and the phone room grid, fed by
`call_stage_sources.dart`), never
channel-wide — one member on bad Wi-Fi is that member's leg. `VoiceChannelPanel`'s
header is the one channel-wide line, and it reports OUR OWN link only, through
`overallConnectionProvider` + `connectionVisual()` like the user bars.

### The ladder

1. `disconnected` opens a lapse. The peer connection, tracks and call all stay
   alive; the UI shows a flair. **A `disconnected` link is NEVER restarted**,
   however long it lasts — libwebrtc resumes its own consent checks when the
   path returns, and that is what recovers every real outage.
2. Only `failed`, and only after 8 seconds there, earns recovery. It stays
   eligible for the rest of the lapse even if it climbs back to `disconnected`
   (a half-recovery is not a cure).
3. Recovery **rebuilds the media session**; it does not restart ICE in place.
   See below.
4. Attempts repeat every 5s, gated on the relay being reachable
   (`setSignalingReady`) — an ICE-level offer that cannot be delivered is not an
   attempt and is not counted.
5. Give up only when the grace window expires (45s call / 20s share), counting
   only time we could actually use, capped by `absoluteCeiling` (90s / 40s).

`LinkAction.giveUp` is the ONLY path from a network problem to a hangup.

6. A rebuild (step 3) refreshes the restart budget but NOT the window
   (`LinkResilience.noteRebuilt`, via `LinkWatchdog.noteConnectionRebuilt`):
   the lapse runs on until the rebuilt connection reaches `connected`, which
   reports `recovered`. The side answering a `media_restart` opens a lapse
   there if its link looked healthy. Until the rebuild's offer is answered
   (`noteRebuildAnswered`: our `sdp_answer` arrived, or we answered theirs)
   the lapse may run to `absoluteCeiling` (90 s), since the offer may only be
   waiting for a router to come back; an answered rebuild that still fails
   keeps the 45 s window. Until #146 a rebuild called `reset()`,
   so a rebuild offer nobody answered (the peer's app had closed, e.g. the
   "Always relay calls" restart) sat in `new` forever: the call stayed active
   with nobody in it and every later call from that person got `busy`.

**A lost call is replaced, never defended (#146).** An `invite` under a NEW
call id from the DEVICE in our call (incoming: the one that rang; outgoing:
`CallState.answeredBy`) while the call's link is lapsing means that device lost
the call: `decideInviteAction` returns `replaceLost`, we end ours (sends `end`)
and ring theirs. A sibling device never can (only the call's device may end it,
as `call_book` holds), and a healthy call still answers `busy`. During the
teardown the newest such invite waits (one it supersedes is told busy, an `end`
naming it cancels it). And our own app hangs up before it ends itself: every
self-exit goes through `app_relaunch.dart` (`relaunchApp`, `exitForRelaySwitch`
(an iOS relay switch never exits, so it hangs up nothing),
`exitApp`) or the tray quit paths, which run `runBeforeAppExit()` first;
`HollowShell._bootstrap` points that hook at `hangUpBeforeExit` (not `main()`:
the fleet probe never runs it) (bounded at 3 s, a meeting host steps
out). The guard in `call_lost_by_peer_test` sweeps `lib/` for any other
`exit(`, `SystemNavigator.pop(` or `windowManager.destroy(`.
`test/call_lost_by_peer_test.dart`, `test/link_resilience_test.dart`.

### Background blur (#31, after 0.15.3)

`camera_open.dart` = the door (`openCameraCapture`, `closeCameraCapture`), `camera_blur.dart` = the wish,
the switch and the watch (`CameraBlur`, one per owner), `camera_preview.dart` = the check in Settings, an
owner of its own. The model, the mixing and the holding back are native (`rust/hollow_blur`, HOLLOW_FORK).

- `Helper.cameraBlurSet` / `cameraBlurStats` are keyed by the track id of the capture. Error =
  `blur_unavailable`. Off works on a dead filter; on with a dead one makes the camera hold everything.
  While a picture HANGS inside the filter either switch is refused after at most 1 s, on all platforms;
  Dart waits 3 s itself. The watch stops only at a real `{on: false}`.
- The watch reads once a second while blur is on. `held` rising at TWO readings in a row with nothing sent
  for 1 s = the filter refuses: off. (One picture held just before an app switch is a quiet camera.) Nothing sent AND nothing held = ask the filter again (a hang refuses); if it answers,
  the camera itself is quiet and gets 5 s (its start, a webcam pulled out). Not counted: a flip
  (`flipping`), a phone off the screen or behind a system prompt (lifecycle not resumed), a camera that
  is off (`running` false), an open one still being asked for (no watch yet).
- A failure switches the camera's track off at once (black), then `onDead(id)`; the owner takes the camera's
  lock, asks `failureOf(id)` (null = that camera is gone, another runs), tells the person and ends it as
  `CameraChange.lost` / `onCameraLost` do. It repeats until done.
- The door answers `(camera, noBlur)`; the owner picks the words (`CameraBlurProblem`): `notStarted` when
  the person turned it on, `kept` when a picked camera would not blur and the old one runs on, `stopped` when
  a running one could not be opened again, `quiet` for a camera without pictures.
- `waive()` = "Use without blur": until `ended()` (call over, room left; a media rebuild keeps it), never
  saved; `choose(true)` ends it. `loaded()` = a saved choice read late: on yes, off never.
- Camera presses carry their wish: `setVideo(on)` (call) and `setCamera(on)` (room) are read AT THE PRESS.
  "The other way" read behind the camera lock turned an ended camera back on (a double press on "off" did it
  without blur as well). The call provider compares with the state AFTER the wait, tells the far side only a
  real change, and `_cameraPressed == false` keeps a rebuild or a video call's start from turning it on.
- A PHONE that is locked or shows something else sends no camera (R-ME-30). `phoneAwayProvider` is the one
  place that knows: true from `hidden`, false only at `resumed`, never moved by `inactive`; a computer's is
  always false. Call, room and the check in Settings listen to it. Both notifiers have the same shape:
  `_pauseCamera` tells the far side FIRST (the closing waits behind the camera lock, their picture would stand
  still), then `setAway(true)` on the service closes the camera behind that lock, and the door's `current`
  frees one that lands meanwhile. `_cameraWaitsIn` (a call id, a room's service) remembers that it was on or
  being started; a start asked for while away only sets it. On return `setAway(false)` comes first, so a
  pause still waiting for the lock leaves the camera running, then `_setVideo` / `_setCamera(byItself: true)`:
  no sound, no change of audio route. In a call it waits for a rebuild's `onConnected` (`_mediaRebuilding`).
- A pause is no press: `_cameraPressed` (both notifiers) stays, and `false` there means nothing comes back.
  The app's own switches go through `_setVideo` / `_setCamera`, only the person's through `setVideo` / `setCamera`.
- Problems while the camera waits are not told, its next start tells them: `CameraBlurProblem.notStarted`, or
  `cameraStayedOffProvider` (the shell's "No camera found..." toast), one of the two, once. `cameraComing`
  keeps the button's own toast away while a camera is on its way. `test/camera_mode_provider_test.dart`,
  groups "the phone is locked or shows something else".
- Speed: `CameraLane.noteBlur` steps 30, 20, 15 pictures a second for the rest of the call when the filter
  takes over a third of the time at level 2, or falls to level 3 (everything blurred). Native comes back
  from level 3 by itself after 30 calm seconds. The person is told (one toast per press, "All blurred"
  on the own tile) unless a camera is being opened slower right then.
- Linux: `openCameraCapture` waits 2 s after the last close, for the check in Settings before a call.
- Not measured on a phone yet: the numbers in `CameraBlurPace`.

### Camera modes and their ladders (after 0.15.3)

`camera_quality.dart` is pure. `CameraMode` = `CameraResolution` (480p, 720p, 1080p) and
`CameraFrameRate` (30, 60); fixed choices, because libwebrtc's wrapper cannot list a camera's modes
on Windows and Linux. `cameraCaptureConstraints(mode)` is the `video` part of getUserMedia, all
`ideal`: every platform opens the camera's nearest mode.

`cameraLadder(mode, viewers:, capturedLines:, capturedAspect:, light:)`:

| Top rung | 30 fps | 60 fps |
|---|---|---|
| 1080p | 2.5 Mbps | 3.75 Mbps |
| 720p | 1.5 Mbps | 2.25 Mbps |
| 480p | 700 kbps (`kCameraLadder` itself) | 1.05 Mbps |

- **A leg through TURN** gets at most `kRelayedCameraTop` (720p at 30, 1.5 Mbps), since our own relay
  carries every byte twice. `LinkWatchdog` cuts the ladder itself (`relayedCameraLadder`) from the route
  its stats name, the same reading as the call route badge, and again whenever that route moves. While
  no route is known the leg is on its start rung anyway.
- 60 fps is one rung on top of the 30 fps ladder: the first step down gives up frames, not size.
  Below that the sizes fall through 720p into `kCameraLadder`'s bitrates at the same picture heights
  (480, 320, 240, 120 lines), then paused.
- `capturedLines` is the SHORT side of a real frame (`cameraLines`), so a phone held upright counts
  as 720. It decides the scales and caps the top: a camera that gave 480 lines runs today's ladder
  whatever was asked. Never read it from the track's `getSettings()` on Windows and Linux: the plugin
  echoes the size that was ASKED for (`flutter_media_stream.cc`, `GetUserVideo`).
- `viewers` is how many people our camera is sent to; each is an encode and an upload of its own.
  Two or three = at most 720p, four and more = 700 kbps, 30 fps and no more PIXELS than the 640x480
  calls always sent: 739x416 from a 16:9 camera (854x480 would be a third more to encode, per viewer).
  `capturedAspect` tells a 4:3 camera, which gets its 640x480. `light` gives fewer viewers the same,
  for a computer that cannot keep up. 60 fps also needs the whole upload to stay within `kCameraRoomUploadBps` (4.5 Mbps), so
  720p60 goes to two people, not three.

`VideoLadderGovernor(ladder:, startBps:)`. Without `startBps` it is the governor calls run today.
With it (`kCameraStartBps`, 700 kbps):

- A fresh or rebuilt sender starts at that rung and climbs, so a weak uplink never meets 2.5 Mbps
  first.
- Above that rung a step up needs no proven headroom, only 6 clean samples (12 s): the engine's
  estimate stays near what is sent, so waiting for 1.4x of a much bigger rung could last the whole
  call. The step is on TRIAL until it held 5 clean samples: one bad sample takes it back. Every fall
  doubles the wait for the next trial (to 96 samples, about 3 minutes). The first 2 samples after the
  step ignore the estimate, which still describes the old rung. At and below 700 kbps the old
  headroom rule stands.
- `isDegraded` = below what this link has already carried on this ladder, so a slow start, a failed
  trial and a room cap never light "Limited bandwidth".
- `setLadder` swaps the ladder under a running sender and keeps the place by BITRATE. A collapse
  stays one and comes back to the same bitrate, or to the smallest top the ladder had meanwhile. It
  answers true when the rung has to be applied, which includes the same bitrate at another scale.

**The running camera (`CameraLane`, one per call or room).** Both services open every camera through
`_openCamera` in `modeToOpen()`, and fall back to 640x480@30 when it refuses the mode at a start. The
saved choice is asked before each capture (`cameraModeFor` = `loadCameraMode`, which reads again after
a failed read, so a read made before the store opened never sticks).

- **What it gives.** The link watch hands over a `CameraReading` per stats sample (`onCameraReading`),
  only while the sender is really held to a rung. Size: `media-source` width and height, which our
  Windows and Linux binaries do NOT carry (their capture source has no stats of its own), so there it
  is the sent size times the rung's `scaleDownBy`, taken when two readings in a row agree; Apple and
  Android also say it at once in the track's settings (`cameraLinesOf`). The last size seen is kept per
  device and mode for the run, so the next start does not begin on a guess.
- **`framesPerSecond` is not the camera's rate** while any leg is on a slower rung: all legs share one
  source and the slowest leg's cap paces it. So 60 is judged only while every leg carrying the camera
  is held to 60, and "too slow" only while every one is held to 30 or more.
- **60 that is not there.** Three readings in a row at 40 fps or less: this capture gets the 30 fps
  ladder (judged again after a flip or a restart). Three in a row with under 3/4 of the captured frames
  encoded, or at any rate under 60 with `qualityLimitationReason` = `cpu`: 30 for the rest of the call.
  `bandwidth` never counts for either, that is the governor's business. No choice is hidden.
- **A processor that cannot keep up** (`_takeLoad`): reason `cpu` AND under 3/4 of the frames the rungs
  ask for, three rounds in a row, takes the picture ONE size down for the rest of the call. Judge the
  captured rate, not the encoded share: senders run with MAINTAIN_RESOLUTION, so libwebrtc eases an
  overloaded encoder by slowing the source and the share stays near 1. A round is one reading of every
  leg, since all of them share the processor. After a step it rests 8 rounds unless the rate falls
  further: libwebrtc gives frames back a step at a time, about ten seconds apart. The size it steps
  down from is the biggest one SENT, so a computer too slow on the start rung goes straight on to a
  smaller CAPTURE (1080p, 720p, then 640x480@30, what 0.15.2 did), again a size at a time. Linux cannot
  open it again mid-call: it only sends smaller, and the next call captures smaller. It never goes
  through `VideoLadderGovernor.observe`, so "Limited bandwidth" stays dark. A phone slowed by heat or
  battery saver late in a call reads the same and is treated the same.
- **Too slow for its size** (a V4L2 camera that sends 1080p uncompressed at 5 fps): under 12 fps in
  every reading from the first frame on, six readings long, opens it one size lower and remembers that
  for the device until the app quits. Readings slowed by `cpu` or `bandwidth` say nothing about the
  camera and start it over. A dim room is told apart in three ways: 12 is under the 15 a
  webcam falls to in low light, one faster reading ends the judging for that capture (a light switched
  off later never counts), and a smaller size that does not bring 1.5 times the frames proves it was the
  light: the limit is taken back and that device is never judged again in this run.
- **Viewers** = `_cameraLegs`, the legs whose sender carries the camera now (not one still waiting to be
  offered it). `_followLadder` hands the ladder to every leg's watch when somebody joins or leaves.
- **Start.** `LinkWatchdog.cameraStarted(ladder)` puts a new sender on the start rung whatever place the
  last one had. Native drops `setParameters` made before the section is negotiated and still answers
  yes, so the services hold the rung again after every answer (`_holdCameraRung`).
- **A changed setting, live** (`setCameraMode`, behind the camera lock). Smaller = another ladder, no
  new capture, on Linux too. Bigger than the capture was opened in = `_reopenCamera`: the track comes off
  every sender and the self-view FIRST (native keeps a capture alive while anything holds its track, and
  one camera cannot run in two modes), then the old capture stops, the new one opens, or the old mode
  again when it refuses, and the usual swap follows: new sender, sealed with `fresh`, VP8 only, one
  offer. Neither mode opens, or it cannot be sealed: the camera is off and the toggle says so
  (`onCameraLost`, 1:1 `onCameraChange(lost)`). On Linux a bigger mode waits for the next call.
  The self-view keeps its renderer and gets the new stream (`onLocalCamera`; null in between).
- **1:1 offers** (`CallNotifier._renegDue`): a sender that changed while an offer is unanswered, the
  camera's own toggle included, is offered after the answer, at most 2 s later. Before, that offer was skipped while the
  first was being made, or crossed it. A camera swapped while its OWN first offer is out needs no second
  one: `addTrack` takes the section that offer names, which never sent yet.
- A flipped camera is reopened by `facingMode`, never by the device id it was first opened by.

Tests: `test/camera_quality_test.dart`, `test/camera_governor_test.dart`, `test/camera_lane_test.dart`,
`test/camera_reading_test.dart` (stats and watch), `test/camera_mode_room_test.dart`,
`test/camera_mode_call_test.dart`, `test/camera_mode_provider_test.dart`; the governor's defaults are
pinned by `test/video_quality_ladder_test.dart`.

### Why recovery rebuilds instead of restarting ICE

An in-place `restartIce()` recovers the transport and destroys SFrame with it:
the cryptors end up bound to a transport that no longer exists. Repairing them
was attempted four ways (re-bind receiver, atomic drop/re-create ladder,
re-key, both trigger paths) and never once produced working audio. A fresh peer
connection fixes both, and is the same path a call start takes.

- **DM** (`CallNotifier._restartMediaSession`): send `media_restart{call_id}` so
  the peer drops its side first, then `createOffer` on a fresh PC, re-apply the
  same SFrame key, send `sdp_offer`. The receiver holds its teardown in
  `_pendingMediaRestart`, which `_handleSdpOffer` awaits so the offer lands on
  the INITIAL path. Call id, SFrame key and CallState survive: the user sees the
  flair clear, not a hangup and a new ring.
- **VC mesh** (`VoiceChannelService._rebuildLeg`): the dialing side (lower peer
  id, `shouldInitiateIceRepair`) does `closePeer` + `connectToPeer`; the other
  side sends **`leg_restart`** and lets them re-offer. Never both — two crossing
  rebuilds ping-pong, because `_createPeerConnection` closes what it finds.

Both ends are eligible to initiate, so `_mediaRestartAt` (DM) / `_legRebuiltAt`
(mesh, per peer) gives the first one a 10s window; receiving a peer's
`media_restart`, or accepting a rebuild offer for a leg you already held, claims
it too.

A mesh leg whose window is spent is NOT abandoned the way a DM call is hung up:
`_scheduleLegRedial` keeps reaching for it (10s→60s backoff) while
`isChannelParticipant` says the member is still in the channel.

**A reconnecting peer must be re-told we are in the channel.**
`WsEvent::SessionLost` purges every remote peer from
`voice_channel_participants`, and that set gates EVERY inbound VC signal — so
without a re-announce the reconnecting side can send and never receive. The
re-announce lives in the `PeerJoined` handler and MUST stay OUTSIDE the
`is_new`/`synced_peers` guard: `synced_peers` is a once-per-session flag that
survives a peer's whole disconnect cycle, because the relay broadcasts
`PeerLeft` only for a CLEAN leave. Reproduce this class with
`MockRelay::drop_socket_silently()`, never `set_online(false)` (which announces
the leave and hides the bug).

**A fresh peer connection does not carry mute, deafen, PTT or the camera.**
`_restoreAfterMediaRestart` re-applies them via `_applyTxGate(force: true)`.
`force` matters: `setMuted` early-returns when its cached flag agrees, and the
flag describes the track it was last applied to, which the rebuild replaced.

- Closing the connection a rebuild replaces makes the engine report THAT one `closed` (seen on the m150
  desktop build). `closed` means "the far side is gone" to the call's owner, so
  `_onConnectionStateChanged` listens to the live connection only; without that every rebuilt call
  ended with "hold-open window spent" (`test/call_rebuild_closed_event_test.dart`).
- The camera flag is a LATCH (`_claimVideoRestore()`), never an assignment: a
  rebuild clears `isVideoEnabled` as it starts, so a second claim on the same
  recovery would read the cleared flag and forget the camera. The restore is
  staggered by `_cameraAutoEnableDelayMs` (300/1500ms), because a rebuild leaves
  BOTH ends audio-only and both restores are renegotiations onto the same PC.
- The mesh keeps ONE `_localAudioStream` across every leg, so mute survives a
  leg rebuild untouched. **Deafen and per-peer volume do not** — they are set on
  the RECEIVER, which the rebuild replaced, so the guard of
  the new connection puts them on every voice as its description is applied, and
  `_restorePeerAudioState` (DM twin `_restoreVolume`) asks again on connect, once more 800 ms
  later only when a voice refused its volume.

### The audio guard (HOL-SEC-313)

`RemoteAudioGuard` (`core/services/remote_audio_guard.dart`), one per peer connection, is the only
way a voice leg (DM call, room, meeting) applies a description or sets a volume. Why: libwebrtc ties
a receiver's volume and its decryptor to the ONE sender id (`a=ssrc`) the peer's description names.
Sound under any other id gets a stream of its own at the connection's default for unnamed senders,
volume 1.0 and no decryptor, so until 0.15.2 a changed client was heard through deafen and the slider,
and unsealed. That default takes the volume of a receiver whose sender is not named yet, and nothing
else ever sets it. So:

- **Silence first, name second.** A peer's offer that opens audio sections is applied without their
  ids, the sections are set to 0 (`Helper.silenceReceivers`, by mid), then it is applied in full. Our
  own offer's new sections are silenced right after it is applied: nothing plays before the answer.
  A section handled once goes in once, so re-offers and ICE restarts never touch playing sound.
- **Read once, written back** (`GuardedSdp`): each audio section that sends names exactly one id (its
  first valid one, else a made-up one), any other names none; one direction line; no `rid` layers. A
  camera that names no id gets a made-up one. Lines the engine could read differently are refused
  (a port `00` is live for the engine and 0 for a parser).
- **Our own name for each section.** The engine names a receiver after the track id in `a=msid`, and
  level and decryptor go by that name, so two sections stating one id were played on one decryptor.
  Each audio section is written back with a track id of ours (a random tag per connection, then the
  mid), so a track id you see on a received voice is never the sender's (`withOurTrackIds` gives an
  SDP the names our receivers have; a forward's origin rides the stream id, which stays).
- **A section with no named sender stays at 0** (`volumeNow`), for the slider, undeafen AND the
  Windows share redirect, which gives its volume back to the receiver when it stops: a volume above 0
  there would open the default again.
- **Forgotten when stopped.** Rejected by either end or lost to a rollback, a mid is new next time.
- **Held:** track events until the sender is named (a decryptor bound earlier misses the stream), our
  ICE candidates until the caller of `setLocal` had its turn (one that overtakes its offer is dropped
  with the leg the offer replaces).
- **Volume = a wish read at the last moment** (`volumeOf`): passes never overlap, one asked for during
  a pass makes it run again, so an older wish cannot land last. Turning down never waits; a raise
  waits for the description under way, and one already sent is answered before the next description
  goes in. No description waits for the pass (a slider in motion keeps it going, and the answer and
  the peer's candidates would wait too). A level a voice did not take is sent again every 6 s. On the
  way out the wish is reset only AFTER the legs are closed, and a closed guard sends nothing: reset
  first, a deafened member heard the room while leaving.
- **Any failure fails the description** and puts the connection back to stable.
- **No decryptor, no sound.** libwebrtc plays sealed frames that no decryptor touches as if they were
  speech: loud noise (100-200 ms at every remake, up to -2 dBFS, measured). `volumeNow` is therefore 0
  unless an enabled decryptor sits on that very receiver, read live from `FrameCryptorService.opens`
  each time, never kept as a flag. The service awaits `onClosing` before it drops one (the zero has
  landed) and calls `onOpened` after it attached one, on EVERY path (`SealedPlayback`); a voice opened
  on a connected leg waits until what plays came in after that (`_settle` reads the jitter buffer's
  age from getStats: over half a second after an ICE restart), at least 200 ms, 2 s at most, 200-300 ms
  when the engine gives no figures. A voice sent unsealed is not played either. With a key missing or wrong the decryptor drops the frames itself.
- **Silence is never the quiet end.** A voice the peer sends that has no decryptor for 3 s is logged
  once with its reason and handed on every 6 s for as long as it lasts: a DM call remakes it and puts
  the call key on again; a room remakes it and enters the heal ladder; a room without a key asks Rust
  (the 5 s watchdog after a join, then twice a minute, `_onVoiceKeyless`). The person sees nothing of
  this: the member looks connected and is silent.
- **Which section** (`voiceToOpen`): the one the peer SENDS on, never the newest. A microphone change
  leaves an idle section behind, and it is the newest at the end that changed; a heal or an ICE
  restart that moved the decryptor there left the live voice as noise until a rebuild (calls and rooms,
  v0.8.0 to v0.15.2). When several sections send, or none, the bound one stays. Putting a call's key
  on uses the same rule. The DM camera's decryptor follows `videoReceiverInUse`, and the newest section
  only while nothing has settled yet (`_cameraToOpen`).

`silenceReceivers` answers once the zero is IN the engine; `setVolume` answers while its set is still
queued, and a zero landing 30 ms late brought the whole flaw back (measured). Desktop and Apple run it
on the audio op queue. Android runs it on the platform thread: a section that never fired `onTrack`
is known only to `getTransceivers()`, whose objects the next such call disposes; it first lets the volume
ops already queued go by, else an older raise lands after the silence. A leg that must stay silent until
something opens it (a share) gives the guard its own cryptor name, answers 0 from `volumeOf` and calls
`refreshVolumes()` when it opens; the rest comes with the guard. `close()` it before the connection.
Proof: `test/remote_audio_guard_test.dart`, `test/remote_audio_guard_edges_test.dart`,
`test/voice_leg_audio_guard_test.dart`,
`test/voice_opens_test.dart`, `test/sframe_voice_section_test.dart`,
`run_native_tests.sh data-channels` (case `silence`), `audio-guard-ios-sim` (the real engine).

### Relay reconnect is call-aware

`ws_client.rs` backs off exponentially to 30s when idle, but retries every 1s
while `REALTIME_ACTIVE` is set (FFI `set_realtime_session_active`, pushed by
`RealtimeSessionFlag`, which refcounts `dm-call` / `voice-channel` holders).
A 30s backoff is fatal mid-call: the offer carrying recovery rides that socket.

## WebRtcService

File: `lib/src/core/services/webrtc_service.dart`

Manages WebRTC peer connections with data channels for binary file transfers (vault shards, DM files, Share chunks). Completely separate from voice/video services. Uses a chunked binary protocol over SCTP data channels.

### Constants

- `_kChunkSize`: 64 KB per data channel message (safe across all platforms, SCTP max ~256KB)
- `_kMaxBufferedAmount`: 256 KB max SCTP send buffer before waiting (well below 16MB data channel buffer limit, ~4 chunks in-flight)
- Type bytes: `_kTypeFile` (0x00), `_kTypeShard` (0x01), `_kTypeShareChunk` (0x02), `_kTypeContinuation` (0xFF), `_kTypePing` (0xFE), `_kTypePong` (0xFC)
- `_kIdleTimeout`: 90s (3x keepalive interval)
- `_kKeepaliveInterval`: 30s

Default ICE servers: STUN only (the relay's own `stun:<relay>:3478`). The general lane builds each connection, offer and answer side, from `iceConfigFor(peerId)` (relay-only for non-friends, HOL-SEC-237); a relay-only `_PeerConn` sends only relay candidates and scrubbed SDPs. The Share lane keeps its own STUN-only config.

### Constructor and State

Takes `localPeerId`, optional `iceServers`, and optional `resolveIdentity` (device→master resolver, injected from `deviceLinkProvider.identityOf`; defaults to a no-op — used ONLY for the multi-device glare tiebreaker, see `_handleOffer`). Core state:

- `_connections`: Map<String, _PeerConn> -- active peer connections (keyed by DEVICE peer_id)
- `_transfers`: Map<String, _IncomingTransfer> -- active incoming file transfers
- `_pendingIceCandidates`: Map<String, List<RTCIceCandidate>> -- queued before connection created, KEYED BY conn_id (not peer_id; sibling-device-relabel safe)
- `_intentionalClose`: Set<String> -- peers we're intentionally closing (prevents reconnect trigger)
- `_connecting`: Set<String> -- guards against concurrent `connectToPeer()` calls for same peer
- `_pingSentAt`: Map<String, DateTime> -- for RTT measurement
- `_stunOnlyPeers`: Set<String> -- peers connected with STUN-only config (Share)

### Callbacks

- `onProgress(transferId, bytesDone, totalBytes)`: receiver-side progress
- `onSendComplete(transferId)`: send completed
- `onReceiveComplete(transferId, tempPath, senderPeerId, kind, shardIndex)`: receive completed
- `onShareConnectionFailed(peerId)`: STUN-only connection failed
- `onReconnectNeeded(peerId)`: reconnection requested after non-idle disconnect

### Connection Lifecycle

`WebRtcService.connectToPeer(peerId, {iceConfigOverride})`:
1. Returns early if already connected or connecting (dedup via `_connecting` set)
2. If `iceConfigOverride` provided, marks peer as STUN-only (`_stunOnlyPeers`)
3. Creates PC, stores in `_connections`
4. Creates ordered data channel named `'hollow-data'` via `pc.createDataChannel()`
5. Wires `onIceCandidate`: serializes and sends via `network_api.webrtcSendSignal()`
6. Wires `onConnectionState` handler
7. Creates and sends the SDP offer (raw SDP string, not JSON-wrapped) with `SilentLeg.data`: no audio or video section, since libwebrtc plays whatever audio a connection receives (R-ME-20)
8. Starts 10s timeout: if data channel hasn't opened, cleans up and notifies Rust via `webrtcPeerDisconnected`

`_handleOffer(peerId, payload, connId)`:
- **Media is refused first**: an offer that would send audio or video (`sdpSendsMedia`), new or on the same connection, drops before a connection sees it; `_handleAnswer` drops an answer that lists any. Every answer goes through `SilentLeg.data` (media sections `inactive`). Builds up to 0.15.2 list empty `recvonly` sections in each offer and still connect.
- **Glare tiebreaker is MULTI-DEVICE-SAFE**: `politeSelf = resolveIdentity(localPeerId).compareTo(resolveIdentity(peerId)) < 0` — compares MASTER identities, NOT raw device ids. The relay tags a multi-device peer with a DIFFERENT device id on each side, so a raw-id compare is not antisymmetric → both sides could pick "impolite" → nobody answers → the channel never opens (the deadlock that broke screen-share audio, 2026-06-26). `resolveIdentity` is injected from `deviceLinkProvider.identityOf` (no-op on single-device).
- **Same connId** (renegotiation): renegotiation glare — `politeSelf` rolls back, else ignores theirs.
- **Different connId** (initial glare): `politeSelf` drops own connection and accepts incoming offer; else ignores it.
- **New connection**: closes any prior connection for this peer_id first (close-before-replace, avoids an orphaned still-delivering channel), creates PC, wires `onDataChannel` (answerer receives DC this way — does NOT call `_onDataChannelReady` directly; the state handler is the single trigger), `onIceCandidate`, `onConnectionState`. Sets remote description, creates answer, flushes pending ICE (by conn_id).

`_handleAnswer(peerId, payload, connId)`: matches the connection by peer_id first, then FALLS BACK to `_findConnByConnId(connId)` — a multi-device peer's answer can arrive tagged with a DIFFERENT sibling device id than the offer target ("Answer from X but no connection exists" → timeout), and `conn_id` is the hop-invariant correlator. Then validates connId, sets remote description.

`_handleIce(peerId, payload, connId)`: same peer_id-then-conn_id matching as `_handleAnswer`. If no PC found, queues the candidate KEYED BY conn_id (flushed by `_flushPendingIce(connId)`). Otherwise adds directly.

`_findConnByConnId(connId)`: scans `_connections.values` for a matching `connId` regardless of which peer_id key it's stored under (multi-device sibling-device relabeling).

### Data Channel Setup

`_setupDataChannel(dc, peerId)`:
- `onDataChannelState`: On Open calls `_onDataChannelReady()`, on Closed calls `_onDataChannelClosed()` (only reacts to final Closed, not Closing -- prevents double-fire)
- `onMessage`: Routes to `_onDataChannelMessage()`, resets idle timer

`_onDataChannelReady(peerId)`:
0. Idempotency guard: returns early if the connection already has a keepalive timer (it can fire more than once for the same live channel — answerer `onDataChannel` + `onDataChannelState`, reconnect churn — which would double-start the keepalive + re-notify Rust)
1. Resets idle timer
2. Starts keepalive ping timer (every 30s sends `[0xFE]` byte)
3. Notifies Rust via `network_api.webrtcPeerConnected()`

`_onDataChannelClosed(peerId)`:
1. Checks if intentional close
2. Cancels idle timer, removes connection
3. Fails any in-progress incoming transfers from this peer (closes sink, deletes temp file, notifies Rust via `webrtcTransferFailed`)
4. Notifies Rust via `webrtcPeerDisconnected()`

### Binary Protocol

First chunk header layout: `[type:1][id:64][total_size:8][extra...][data]`
- Extra bytes: shard = u16 LE shard_index (2 bytes), share_chunk = u32 LE chunk_index (4 bytes), file = none
- Total header: 73 bytes (file), 75 bytes (shard), 77 bytes (share_chunk)

Continuation chunk: `[0xFF][id:64][payload...]` -- 65 byte header

Transfer IDs are padded to exactly 64 bytes (null-padded UTF-8).

### Sending Files

`WebRtcService.sendFile(peerId, transferId, filePath, totalSize, kind, shardIndex, {chunkIndex})`:
1. Validates data channel is open
2. Reads entire file into memory (`File(filePath).readAsBytes()`)
3. Builds first chunk with type byte, padded ID, total size, extra bytes, and initial data
4. Sends continuation chunks in a loop with backpressure:
   - Checks `dc.getBufferedAmount()` after each send
   - Waits 1ms and re-checks while buffer exceeds `_kMaxBufferedAmount` (256 KB)
5. After loop, verifies data channel is still open (dc.send() doesn't throw on closing channel -- silently drops bytes). If closed mid-send, notifies Rust via `webrtcTransferFailed`
6. On success, fires `onSendComplete` and notifies Rust via `webrtcSendComplete`

`sendBroadcast()`: Currently reuses `sendFile()` with a composite transfer ID. Broadcast metadata (broadcastId, ttl, originPeerId) will be added to the 0x02 header format in a later iteration.

### Receiving Files

`_onDataChannelMessage(peerId, data)`:
- **Ping (0xFE)**: Replies with pong (0xFC)
- **Pong (0xFC)**: Computes RTT, reports to Rust via `webrtcPingReport()`
- **Continuation (0xFF)**: Extracts transfer ID, appends payload to transfer's IOSink. Emits progress every 512KB. Completes when `bytesReceived >= totalSize`
- **First chunk (0x00/0x01/0x02)**: Extracts type, ID, total size, extra fields. Creates temp file at `~/.hollow/files/.webrtc_recv_$id.tmp`. Opens IOSink. Discards stale transfer if same ID exists (re-request with new AES key). Writes first payload.

`_completeIncomingTransfer(transferId)`: Closes IOSink, fires `onReceiveComplete`, notifies Rust via `webrtcTransferComplete` (or `webrtcShareChunkComplete` for share_chunk kind with u32 chunk_index).

### Connection State Management

`_handleConnectionState(peerId, state)`:
- `Connected`: Logs ICE route after 1s delay
- `Failed`: Cleans up connection, notifies Rust. If STUN-only peer, fires `onShareConnectionFailed`. Does NOT force reconnect -- lets `_onDataChannelClosed` or Share tick drive reconnection

### Idle/Keepalive System

- `_resetIdleTimer(peerId)`: Cancels and restarts 90s idle timer. On timeout, disconnects peer and notifies Rust
- Keepalive ping every 30s (0xFE byte). Remote responds with pong (0xFC). RTT measured and reported to Rust for peer scoring

### ICE Route Logging

`_logIceRoute(peerId)`: After 1s delay on connection, walks `getStats()` to find succeeded candidate-pair. Classifies as TURN (relayed), STUN (direct P2P), LAN (direct host-host), or P2P (other). The shared parser (`ice_route_probe.dart`) takes the transport's `selectedCandidatePairId` first, then a succeeded nominated pair (0.14): after an ICE restart the old pair can still read succeeded and nominated.

### Internal Classes

`_PeerConn`: Holds `RTCPeerConnection`, `RTCDataChannel?`, `connId`, `peerId`, `isOfferer`, `idleTimer`, `keepaliveTimer`.

`_IncomingTransfer`: Holds `transferId`, `senderPeerId`, `totalSize`, `kind`, `shardIndex`, `chunkIndex`, `tempPath`, `IOSink`, `bytesReceived`, `lastProgressReport`.

### Cleanup

`disconnectPeer(peerId)`: Adds to `_intentionalClose`, calls `_cleanupConnection()`.

`_cleanupConnection(peerId)`: Removes from `_connecting`/`_stunOnlyPeers`, removes the `_PeerConn` from the map, delegates to `_closeConn()`.

`_closeConn(conn)`: Cancels BOTH timers (idle + keepalive), closes the data channel, then `pc.close()` and `pc.dispose()` in SEPARATE try/catch blocks (a `close()` throw must not skip the thread-set-freeing `dispose()`).

EVERY path that drops a PC from the connections map routes through `_closeConn` and awaits it before any recreate:
- `_onDataChannelClosed` (every normal disconnect — the highest-frequency path) now captures the conn and runs `_closeConn` (previously it only removed the map entry + cancelled idleTimer, leaking the PC's thread-set AND the keepalive Timer).
- The `_handleOffer` supersede AWAITS `_closeConn(prior)` before creating the new PC (was fire-and-forget, racing the new PC's construction).
- The `connectToPeer` catch disposes a partially-built PC (guarded by connId so a glare supersede isn't clobbered).

`dispose()`: Disconnects all peers (awaited per-peer), closes every in-flight transfer's `IOSink` + deletes its temp file before clearing `_transfers`, then clears all collateral sets/maps.

---

## ScreenShareService

File: `lib/src/core/services/screen_share_service.dart`

Manages a dedicated `RTCPeerConnection` for one direction of screen sharing. Each direction (outgoing/incoming) gets its own instance. This avoids transceiver conflicts that occur when screen sharing reuses the voice call's PC.

### Constructor and State

Takes `localPeerId` and `iceServers`. State:

- `_pc`: single RTCPeerConnection
- `_screenStream`: local screen capture MediaStream (outgoing only)
- `_localRenderer`: self-preview of outgoing screen
- `_remoteRenderer`: renderer for incoming screen
- `_remoteStream`: incoming screen MediaStream
- `_screenTrackPoller`: Timer that checks if screen track ended
- `_pendingCandidates`, `_remoteDescriptionSet`: ICE queuing (same pattern as VoiceService)
- `preferredAudioOutputDeviceId`: set by CallNotifier before handleOffer

### Callbacks

- `onIceCandidate`: ICE candidate to send to peer
- `onConnected`, `onDisconnected`: connection state changes
- `onRemoteTrackReady`: remote screen renderer is ready
- `onScreenShareEnded`: local screen track ended (user closed shared window)

### Native Screen Capture (Resolution Enforcement)

libwebrtc's desktop capturer ignores all resolution constraints (`scaleResolutionDownBy`, mandatory width/height). Native platform capture APIs were used to replace it:

**Windows:** `NativeScreenCapturer` (`packages/flutter_webrtc/windows/native_screen_capturer.{h,cc}`) uses Graphics Capture API + D3D11, downscales via `ScaleBGRA()`, pushes frames via `RTCVideoFrame::CreateFromBGRA()` → `RTCVideoSource::OnCapturedFrame()`. **⚠️ As of the 1.5.2 / stock-libwebrtc-m144 rebase (2026-06-26) this is GATED OFF and screen-share video falls back to libwebrtc's own desktop capturer.** `CreateFromBGRA` only exists in the fork's OLD custom-patched libwebrtc; stock webrtc-sdk m144 lacks it. The file stays on disk and all its call sites in `flutter_screen_capture.{cc,h}` are behind `#if defined(_WIN32) && defined(HOLLOW_USE_NATIVE_SCREEN_CAPTURER)` — re-enable by defining that macro + linking a libwebrtc that exports `CreateFromBGRA` (or port the 2 call sites to stock `RTCVideoFrame::Create()` + a BGRA→I420 conversion). So Windows screen-share resolution control via the native capturer is currently INACTIVE. (2026-07-19 answer to the then-open quality-scaler question: stock m144 encoded desktop shares as CAMERA content — quality scaler ON, blocky text; fixed by the custom libwebrtc build, see "Screen-Content Encoding" below.) `StartMonitor(HMONITOR)`/`StartWindow(HWND)` (gated). See `project_flutter_webrtc_152_upgrade`.

**macOS:** `FlutterScreenCaptureKitCapturer` accepts `width:height:` params — `SCStreamConfiguration.width/height` set to target dimensions (GPU-accelerated downscale). Window capture via `SCContentFilter initWithDesktopIndependentWindow:`. Both screen and window sources use ScreenCaptureKit path. (Unaffected by the rebase — does not use `CreateFromBGRA`.)

**Linux:** Falls back to libwebrtc's desktop capturer.

**The shipping Windows/Linux path (#165, Nov 25):** shares run on the wrapper's `RTCDesktopCapturerImpl` (`hollow-screencast.patch` item 5, `third_party/libwebrtc/BUILDING.md`), on Windows over webrtc's GDI window capturer (`WindowCapturerWinGdi`, not WGC) for windows. Each frame is read with its OWN size and `stride()`: upstream used the window's current `GetWindowRect`, which stopped matching the frame once the window was resized (the diagonal skew of #165, plus reads past the frame). The first real frame fixes the share's output size for the whole share; any later size (resize, maximize, minimize = the GDI capturer's 1x1 black frame) is fitted inside it with the aspect kept and black bars, so the encoder never reconfigures and `_applyResolutionCap`'s scale factor stays right. Trade-off: a window shared small and then maximized stays at the small output size (sharper only on a fresh share). Output buffers are pooled (8), never rewritten while in use; when every pooled one is held (each watcher's encoder queue holds frames, one stalled encoder can pin them all) the frame gets a one-off buffer, never a drop, else one slow watcher would freeze the preview and every other watcher. The Windows DLL carries this since Nov 25; the Linux `.so` still has the old conversion until rebuilt.

**A shared window closing ends the share (#165):** the GDI capturer returns `ERROR_PERMANENT` once `!IsWindow`, the wrapper calls the observer's `OnError` and stops capturing. `FlutterScreenCapture` maps each desktop capturer to its track id (`capture_tracks_`, cleared on `trackDispose` via `ForgetDesktopCaptureTrack` and in `CleanupNativeCapturersForStream`) and sends the global event `desktopCaptureEnded {trackId}`; `MediaDeviceNative.handleEvent` marks the id (`markCaptureTrackEnded`) and that track's `muted` reads true from then until it is stopped; an event still in flight when the track stopped is ignored (the last 64 stopped ids are remembered). The existing 2 s share pollers (`_startScreenTrackPoller` in the voice channel provider, `_startDmScreenTrackPoller` in the call provider) see `muted` and call `stopScreenShare()`, the same path as the Stop sharing button, so watchers see the share end. This is plugin code (common/cpp), so it covers Linux X11 window shares too. macOS: `FlutterScreenCaptureKitCapturer` creates its `SCStream` with `delegate:nil`, so nothing reports a closed window there; not fixed or checked on a Mac.

**Cleanup:** `CleanupNativeCapturersForStream(stream_id)` called from `streamDispose` in `flutter_webrtc.cc`. Stops `NativeScreenCapturer` (gated) and forgets the stream's desktop capturer mapping.

**NOTE — the `screen_audio_capturer.exe` is AUDIO-ONLY.** A common misconception is that a native capturer streams VIDEO over the data channel; it does not. `screen_audio_test.exe` (`test_apps/screen_audio_test/`) handles ONLY screen-share system audio (WASAPI loopback → Opus → data channel `0x03` → playback). All screen-share VIDEO goes through a WebRTC video track (native capturer when enabled, else libwebrtc's). A native-video-over-data-channel path does not exist (it's a candidate future architecture).

### Screen-Content Encoding (2026-07-19 overhaul)

Desktop screen shares now ride a **custom libwebrtc build** (both `libwebrtc.dll` and `libwebrtc.so`, vendored in git at `packages/flutter_webrtc/third_party/libwebrtc/` with two patch files + `BUILDING.md` recipe):

- `ScreenCapturerTrackSource::is_screencast()` returns `true` — activates libwebrtc's screencast pipeline (denoising off, QP quality scaler off, VP8 screen mode / VP9 screen tune / AV1 palette on). Previously desktop shares encoded as CAMERA content = the historical blocky text.
- `RTCVideoTrack::SetContentHint` exposed; Dart `Helper.setVideoContentHint(track, hint)` → plugin method `videoTrackSetContentHint`. `_applyContentHint` (Windows+Linux) sends `'detail'` for the text profile, `''` for motion. NEVER send `'motion'` — it forces the camera pipeline back on.
- **`ScreenContentProfile { text, motion }`** rides `createOffer`/`createOfferFromStream` from the share dialog ("Optimize for" pills; motion default keeps 1080p60, text snaps fps to 15). Stored in VoiceChannelProvider (`_screenShareProfile`) for VC re-offers.
- **setParameters write-back fix** (`flutter_peerconnection.cc` `updateRtpParameters`): the wrapper's `encodings()` returns COPIES; without `parameters->set_encodings(params)` every per-encoding field was a silent no-op on Windows/Linux — maxBitrate/minBitrate/maxFramerate/scaleResolutionDownBy had NEVER applied.
- Codec preference (`_applyScreenCodecPreference`, both offer paths, desktop senders only): macOS VP8→VP9 (Apple H.264 hw-profile black-screen trap), Win/Linux VP9→VP8 with AV1 first on the text profile. Stable bucket ordering (Dart List.sort is not stable).

### Resolution and Bitrate Capping (FIXED 2026-07-20 — three layers)

The screen track is added via **`addTransceiver` with the cap in init `sendEncodings`** (`_buildScreenSendEncoding`), NOT `addTrack` + pre-negotiation `setParameters`. Init encodings are the only pre-negotiation channel libwebrtc reliably folds into the sender at offer/answer — a setParameters issued before negotiation is silently dropped on that transition (this was why the receiver got native res at a 360p preset). The built encoding nulls `numTemporalLayers` (Dart defaults it to 1, which would pin the encoder).

`_applyResolutionCap(maxWidth, maxHeight, fps, profile, {captureWidth, captureHeight})` — still called pre-offer (carries `degradationPreference`, which init cannot) and re-applied post-connect:

1. `degradationPreference`: text profile → `MAINTAIN_RESOLUTION` (drop frames, keep sharpness — W3C mapping for text content); motion → `MAINTAIN_FRAMERATE`
2. Computes scale factor if capture exceeds target, sets `scaleResolutionDownBy` (capture is native-res; the encoder downscales — the local preview always shows native res by design). Capture size from `_captureSizeOf` (`track.getSettings()`, loud-logged 1920x1080 fallback when the platform reports nothing) or the explicit `captureWidth/Height` override
3. `maxFramerate` = user-selected fps
4. Bitrate caps by pixel tier (800/1500/3000/6000/9000/15000 kbps for 360p→4K) — higher than camera because screen content compresses poorly. The tiers are for 30 fps and below; 60 fps gets 1.5x (`maxBitrateKbpsFor`: 1080p 9000, 720p 4500), except a simulcast leg's `q`, which libwebrtc fills first: a dearer `q` would pause `f` sooner
5. **minBitrate floors** (300/500/800/1500/2000/2500 kbps) so a stale low bandwidth estimate can't starve the encoder into QP mush
   - With min AND max set, libwebrtc's target is 3/4 of max (`encoder_stream_factory.cc`), and the simulcast allocator fills the LOWER layer to its target first on the STABLE estimate: a 1080p forwarder ingest's `f` lived only above 2250 + 1500 kbps. So the ingest's `q` layer encodes only while a branch viewer rides it (`setLowLayerWanted`, `_FwdBranch.lowRiders`: ever registered low and still in the audience, since an attached egress keeps its layer); off, `f` is the first active layer, takes q's 800 kbps floor and is never paused. q is turned off only once the answer is in (an encoding off at createOffer writes `~q` into the SDP) and again after every answer (libwebrtc re-enables every layer the answer names) and every cap re-apply; on, it goes on BEFORE the register naming the low viewer. `_registerStreamAtForwarder` settles q first (repeating while the rider set moves, no platform call when `lowLayerSettled`) and then builds and sends its payload with NO await between, since the forwarder replaces the allowlist whole; a second ask for the change in flight joins it. Riders leave with the viewer (`_dropLowRiders`: unwatch, refusal, `direct_failed`, the rebalancer's local move) (m1-fps, `test/share_low_layer_test.dart`, `vc_forwarder_share_audio_test.dart` "the ingest low layer").
6. Logs the `setParameters` result bool (`accepted` / `REJECTED by libwebrtc`); the 10 s `Send stats:` line names the estimate (`bwe=`, the nominated pair's `availableOutgoingBitrate`) and an encoding that is off (`q:off`)
7. A PHONE's cap box fits long side to long side (`scaleDownFor(anyOrientation:)`, Android/iOS sharers): the capture turns with the phone, so a sideways 2400x1080 game leaves at 1920x864 under the 1080x1920 phone cap (it was squeezed to 1080x486) and the scale holds through a rotation. Desktop captures keep the box as given.
8. A leg's rate can only go down: `limitFps(30)` sets a ceiling every later cap change, source change and still-running build passes through (`_limited`, applied where the encoding is written), with the 30 fps bitrate tier.

**Phone share rate** (`share_frame_rate.dart`, android60 Dec 22). `toggleMobileShare` asks `PhoneShareRate.pick()` before both starts (voice room and DM call): 60 where the phone encodes VP8 1080x1920 at 60 in hardware, else 30. The fork's `hollowHardwareVp8Encodes` (`CustomVideoEncoderFactory`) builds libwebrtc's own `HardwareVideoEncoderFactory` with a predicate that notes the codec it takes (the predicate is asked last, so the codec it allows is the pick), then asks that codec `areSizeAndRateSupported`; false below Android 10. While sharing above 30 on Android, the 1 s liveness reading also feeds `SoftwareEncoderWatch`: three readings in a row where a layer encoded new frames in software (`encoderImplementation` libvpx, libaom, OpenH264 or a platform software codec, else `powerEfficientEncoder` false) fire `onSoftwareEncoder` once. A layer that is off, paused or not yet named is no reading. Both simulcast layers report one combined name for the layers that are ACTIVE, `SimulcastEncoderAdapter (x, y)`, and are power efficient when any of them is, so any software name counts: the layers are encoded one after another, and a slow one holds the other. The provider then lowers the whole share (`_onShareEncodedInSoftware` in both providers): the fps field, every live leg, the quality label, and a repeated `screen_state` with the new label (peers treat a repeat as a refresh, no sound).

**Post-connect enforcement** (`_scheduleResolutionCapEnforcement`, fired on `RTCPeerConnectionStateConnected`, outgoing only — no-ops when `_capWidth == null`): +2s re-applies the cap via live setParameters on the negotiated sender (the spec-mandated live path), using the TRUE capture size from `media-source` stats, then logs a sender-params readback; +5s logs `outbound-rtp` frameWidth/frameHeight with an explicit `CAP APPLIED`/`CAP NOT APPLIED` verdict (long-edge compare, so portrait window shares don't false-fail). Cap state (`_capWidth/_capHeight/_capFps`) reset in `close()`.

The share dialog (`screen_share_dialog.dart`) also locks resolution presets to what a connected display can produce (`_computeAvailableResolutions` via `platformDispatcher.displays`, orientation-agnostic, any-display rule).

### Linux session gating (issue #30)

libwebrtc m144 builds a Linux desktop capturer from the SESSION, not from the request (`modules/desktop_capture/{screen,window}_capturer_linux.cc`): PipeWire/xdg-portal iff `allow_pipewire && IsRunningUnderWayland() && libpipewire loads`, the X11 capturer ONLY when the session is not Wayland, `nullptr` otherwise. The C++ wrapper enables `allow_pipewire` for SCREENS only and then calls `capturer_->Start()` with no null check, so a WINDOW media list on any Wayland session dereferenced null and killed the process the moment the picker opened.

Gate lives in ONE place, `flutter_screen_capture.cc::BuildDesktopSourcesList`: it mirrors that decision (Wayland -> screens, and only while `libpipewire-0.3.so.0` dlopens; otherwise probe `XOpenDisplay`, since `DISPLAY` can be set with no server behind it) and `continue`s past a type this session can't produce, so one unavailable type never costs the others. That covers every Dart caller at once. Dart mirrors it in `DesktopCaptureSupport` (`core/services/desktop_capture_support.dart`) purely for UI honesty.

**Portal-first Wayland sharing (2026-07-31, in the rebuilt binaries).** The wrapper now has null-safety (a missing backend = empty list / `CS_FAILED` start, folded into `hollow-screencast.patch` — the standalone wayland patch file is gone) AND a portal-first capture path: `DesktopType::kAnyScreenContent` + appended-virtual `RTCDesktopDevice::CreateDesktopCapturer(type, source_id, show_cursor)` builds webrtc's GENERIC PipeWire capturer, so ONE xdg-desktop-portal prompt offers screens AND windows. NO media list is ever built on Wayland (enumeration itself pops a portal dialog — that's why the wrapper's media list still enables PipeWire for kScreen only). Restore tokens ride webrtc's process-global `RestoreTokenManager`: the plugin's `wayland-portal:<generation>` deviceId sentinel in `GetDisplayMedia` maps generation -> stable source id (base 1e9), bypasses the `sources_` lookup, and checks `Start()`'s CaptureState (CS_FAILED -> method error). Re-using a generation silently restores the previous pick for the process lifetime; `DesktopCaptureSupport.bumpPortalGeneration()` forces a fresh prompt. Dart: `usePortalPicker` -> the share dialog shows ONE "Screen or window" entry (no thumbnails, no refresh timer; "Same as last time"/"Pick something new" pills once `portalGrantLikely`), and both capture paths skip the pre-capture `getSources` prime for portal ids. Wayland share audio stays system-wide minus Hollow (no XID for the per-app path; the dialog says so). X11 sessions are unchanged and still enumerate individual windows.

### Outgoing Screen Share

**Changing source live (#172):** `replaceCaptureStream(stream)` moves a built leg onto a new capture: `replaceTrack` on the video sender (the share's sound track stays; its source changes apart from the leg, "The track path"), the preview re-pointed, the content hint applied to the new track and `_applyResolutionCap` re-run with the leg's own cap so the scale-down is computed from the NEW capture size. No offer, same transceiver and frame cryptor. It returns FALSE when a connected sender refused that cap (the caller re-offers the leg); a leg not connected yet takes the cap at connect. A leg with no peer connection yet ignores it (its builder swaps when the offer returns). `stopScreenAudioCapture()` lets the DM provider restart a leg's share audio for the new source. The leg's share audio carries a generation bumped by every start and stop: a start that resumes to a newer one stops what it opened (a close during a start never leaves a capturer process no field holds). Seams: `debugAudioStarter`, `debugAdoptOutgoingPc` (`test/screen_share_replace_test.dart`). Orchestration: `rules_media_calls` "A live share changes source".

`ScreenShareService.createOffer(sourceId, width, height, fps, {shareAudio})`:
1. Calls `desktopCapturer.updateSources(types: DesktopCaptureSupport.sourceTypes)` to refresh the source list (a re-list, never `getSources`: a full listing captures a full-size thumbnail of every source, and on Windows the platform thread waits behind those; while a share ran, the picker's refreshes stacked them and froze the app for minutes, #172. Natively only `getDesktopSources` captures every thumbnail; `updateDesktopSources` re-lists and thumbnails only sources new to the list) — SKIPPED for `wayland-portal:*` sentinel ids (re-enumerating would pop an extra portal dialog; see Linux session gating below)
2. Calls `navigator.mediaDevices.getDisplayMedia()` with source ID, frame rate, width, height, and audio flag — width/height in mandatory constraints trigger native capture on Windows/macOS
3. Validates video tracks exist (security check)
4. Creates local self-preview renderer
5. Creates PC, wires callbacks via `_setupCallbacks()`
6. Adds screen video track via `pc.addTransceiver(track, init: sendEncodings=[cap])` (see Resolution and Bitrate Capping)
7. Applies resolution/bitrate cap via setParameters (second layer + degradationPreference)
8. If audio tracks present, adds them all via `pc.addTrack()`
9. Creates the offer with `SilentLeg.share` (sends only: never asks to receive audio or video, R-ME-20), sets local description
10. Starts track poller (2s interval checks if screen track is still enabled)
11. Returns SDP offer string

`createOfferFromStream(stream, {maxWidth, maxHeight, fps})`: Alternative for voice channels where ONE capture is shared across multiple per-peer services. Takes a pre-captured `MediaStream` instead of capturing a new one. Sets `_ownsScreenStream = false` so `close()` does NOT stop/dispose the shared stream — disposing it would kill the share for every other peer AND double-free it (the provider disposes it once itself), which was the `corrupted size vs prev_size` heap abort on screen-share stop. `createOffer` keeps `_ownsScreenStream = true` (it captured its own stream). All three PC-creating methods (`createOffer`/`createOfferFromStream`/`handleOffer`) begin with an idempotent `close()` if a PC already exists, and wrap their body in try/catch -> `close(); rethrow`. `close()` resets the ownership flags to defaults at the end so the next reuse starts clean.

`handleAnswer(sdp)`: Sets remote description, flushes pending ICE candidates.

### Incoming Screen Share

`ScreenShareService.handleOffer(sdp)`:
1. Creates PC, wires callbacks
2. Wires `pc.onTrack` for remote screen video via `_handleRemoteVideoTrack()`
3. Sets remote description
4. Flushes pending ICE candidates
5. Creates the answer with `SilentLeg.share`: audio sections the sharer offers are answered `inactive`, since libwebrtc would play them past deafen and volume (R-ME-20)
6. Sets preferred audio output device
7. Returns SDP answer string

### Remote Video Track Handling

`_handleRemoteVideoTrack(event)`:
1. Prefers `event.streams.first` if available
2. Falls back to checking `pc.getRemoteStreams()` for any stream with video tracks
3. Last resort: creates synthetic stream via `createLocalMediaStream()`
4. Disposes old renderer, creates new `RTCVideoRenderer`, sets srcObject
5. After 100ms delay, fires `onRemoteTrackReady` callback

### ICE Handling

`handleIceCandidate(candidate, sdpMid, sdpMLineIndex)`: If remote description set and PC exists, adds directly. Otherwise queues.

### PC Callbacks

`_setupCallbacks()`:
- `onIceCandidate`: Delegates to external `onIceCandidate` callback
- `onConnectionState`:
  - `Connected`: fires `onConnected`, logs ICE route diagnostics after 1s
  - `Failed`/`Closed`/`Disconnected`: fires `onDisconnected`

### Track End Detection

`_startTrackPoller()`: Polls every 2s. If screen stream is null or first video track is disabled, cancels poller and fires `onScreenShareEnded`. This compensates for `onEnded` not being wired on native desktop.

### Teardown

`ScreenShareService.close()`:
1. Cancels track poller
2. Disposes local renderer (srcObject=null first)
3. Stops all tracks and disposes screen stream
4. Disposes remote renderer
5. Closes and disposes PC
6. Clears pending candidates

### Static Utility

`getDesktopSources()`: Returns `List<DesktopCapturerSource>` for screen/window picker UI.

### Screen Share Audio

**Windows + Linux:** Out-of-process capture and playback to avoid libwebrtc ADM interference (same exe, per-platform capture backends).

**Who gets the audio in a voice channel (issue #135, fixed after 0.14):** a share runs ONE audio capture on every platform (`_shareAudioCapture`, started in `_finishShareStart` after the entire-screen voice redirect armed, with the share's pid, hwnd and excludePid), and each `[seq][opus]` packet is fanned out by the SHARER over its own general data channel to `VoiceChannelNotifier.shareAudioTargets`: every current watcher (`_watchers`) we serve, on a direct leg (`_outgoingScreenShares`) that does not carry the sound track, or through a forwarder branch (`branch.viewers`, plus a promoted peer forwarder's own display). The audience is read PER PACKET, so an unwatch, leave or kick is silent from the next packet and a route move (assign, upload spreading, promotion, `direct_failed`, revert) changes nothing audible; a viewer on two routes at once still gets each packet once. The forwarder is never a watcher, so it never hears the audio: it carries SFrame video only. Endings: `_shareEnding` (stopping, leaving, a teardown in flight) empties the audience and refuses a `screen_watch want:true`; stopScreenShare and the call teardown take the capture away BEFORE their first await (`_stopShareAudio`) and reset `_screenShareAudio`; every capture carries a token, so a capture from an ended share, or one that finished starting after its share ended, sends nothing and is stopped, and a new share never adopts an old one. A capture whose process exits while the share is live is restarted up to 3 times (2, 4, 8 s), never after a stop. Before the fix desktop ran one capturer per direct leg (`ScreenShareService.startScreenAudioCapture`), so a forwarder-routed viewer, or a promoted peer forwarder whose direct leg closes, got video and silence; the per-viewer process count was also unbounded once forwarders served viewers. A viewer never dials a general data channel to the relay's infra forwarder (`WebRtcNotifier.ensureConnection` skips `forwarderInfoProvider.peerId`): the forwarder lane's Olm session raised `SessionEstablished`, the dial went out and Rust's J1 gate refused it every time. Test `test/vc_forwarder_share_audio_test.dart`.

`startScreenAudioCapture(streamId, {pid, windowHwnd, excludePid, onPacket})` (DM calls; a voice channel starts the same `ScreenAudioCapturer`/`MacSckScreenAudioCapturer` ONCE per share from `_openShareAudio`):
1. Creates `ScreenAudioCapturer` (`lib/src/core/services/screen_audio_capturer.dart`)
2. Spawns `screen_audio_capturer --mode pipe --duration 0` plus per-platform target args — Windows: `[--window-hwnd <HWND> | --window-pid <PID> | --exclude-pid <excludeTarget>]` (entire-screen uses `--exclude-pid`, where `excludeTarget` = the voice-render child pid when the redirect is armed, else `io.pid`/hollow.exe); Linux: `[--window-xid <X window id> | --window-pid <PID> | --exclude-pid <hollow pid>]`
3. Exe captures audio per the arg (per-app INCLUDE+mix for a window, system-minus-the-excluded-tree for entire-screen), Opus encodes, writes framed binary to stdout
4. Dart reads stdout, parses `[uint16_le: len][uint32_le: seq][opus...]` frames
5. Delivers packets via `onPacket` callback → `WebRtcService.sendScreenAudio()` → data channel type 0x03

Receiver (DESKTOP): `ScreenAudioRenderer` (`lib/src/core/services/screen_audio_renderer.dart`) spawns `screen_audio_capturer --mode render`, pipes received packets via stdin → Opus decode → platform audio playback (waveOut on Windows / AudioQueue on macOS / PulseAudio on Linux). Picked via `ScreenAudioReceiver.forPlatform()` (`screen_audio_receiver.dart`), a thin interface with desktop/mobile adapters, used behind `onScreenAudioReceived` in `call_provider` + `voice_channel_provider`.

Receiver (MOBILE, Android + iOS, LIVE 2026-06-30): a phone can't spawn the exe, so `MobileScreenAudioRenderer` (`mobile_screen_audio_renderer.dart`) decodes each 0x03 Opus packet in RUST (`api/screen_audio.rs`, `decodeScreenAudio`/`resetScreenAudioDecoder`, pure-Rust `unsafe-libopus` — no NDK; 48k stereo s16le) through a single serial Future chain (preserves order; drops when >32 decodes backed up), then streams PCM to a native MEDIA-path sink via `Helper.startScreenAudioPlayer/writeScreenAudioPcm/stopScreenAudioPlayer` (`audio_management.dart`, the `setVoiceChain` method-channel precedent). **Android:** `ScreenAudioPlayer.java` — `AudioTrack` USAGE_MEDIA/CONTENT_TYPE_MUSIC, dedicated writer thread + drop-oldest queue. **iOS:** `ScreenAudioPlayer.{h,m}` in `common/darwin/Classes` (AudioQueue ring buffer, port of `audio_player_mac.cpp`; symlink forwarders in BOTH ios/ and macos/Classes since macOS shares `FlutterWebRTCPlugin.m`). Plays OUTSIDE the WebRTC voice session so the call's AEC/AGC doesn't mangle music — quality beats Discord (which routes shared audio through a voice track). **Android speaker-mute fix:** the `audioswitch` fork's deprecated `setSpeakerphoneOn(true)` global override steals the media track's speaker route in MODE_IN_COMMUNICATION; `repinScreenAudioToRoute()` (MethodCallHandlerImpl, on every route toggle) calls `ScreenAudioPlayer.setPreferredOutput` → `AudioTrack.setPreferredDevice(TYPE_BUILTIN_SPEAKER)`. iOS receive + iOS speaker mode untested as of 2026-06-30.

**Sender (MOBILE, Android + iOS, SHIPPED + device-verified 2026-07-05):** phones share their screen (video + system audio) through the SAME provider flow — `startScreenShare` is platform-agnostic. Video: Android = MediaProjection `getDisplayMedia({'video': true})` (fork gained `ScreenCaptureForegroundService`, a mediaProjection-typed FGS started BEFORE `getMediaProjection` — API 29+ hard requirement; captured at the display's own rate, sent at 60 or 30 fps, see "Phone share rate"); iOS = ReplayKit Broadcast Upload Extension (`ios/BroadcastExtension/`, selected via `getDisplayMedia({'video': {'deviceId': 'broadcast'}})`) streaming CFHTTPMessage-framed JPEG over the App-Group socket `rtc_SSFD` (the Jitsi/LiveKit wire shape plus an optional `Hollow-Stats` header); **NEVER add a second message type to that socket** (audio rides its OWN socket `rtc_SSFD_audio` with `[u32le len][pcm]` framing → `FlutterSocketConnectionAudioReader`). iPhone share pipeline (a17 + a17-share2, Dec 11): the extension paces frames to 30 fps by presentation time (`FramePacer`; the old every-3rd-frame rule made ReplayKit's 30 fps into 10) and sends at a long edge of at most 1280 px (Lanczos, `BroadcastFrameMath.outputSize`; 1080x2340 -> 590x1280) as JPEG q0.85. Three queues, none waiting on another (a17-share2): ReplayKit's delivery queue only decides (`FrameGate`) and hands the sample on, because ReplayKit may deliver app audio on that same queue and the scale + JPEG used to run there (about a quarter of that queue's time in the Mac harness, audio up to 48 ms late; now 0.3 ms per sample); `prepareQueue` scales and encodes one frame at a time; `writeQueue` writes, one message in flight and one waiting (`WriterSlot`), so preparing the next frame overlaps writing the last. Writes happen only while the socket reports `hasSpaceAvailable` (a write into a full socket does not come back short, it WAITS for the app, which froze the write queue while prepared JPEGs piled up behind it; the audio uploader too), and the gate counts "a message already waiting" as busy (`BroadcastFrameMath.busy`), so a stalled app costs at most two messages and one held frame, and prepare stops (harness: memMB 111 -> 39 during a stall). A refused frame (paced out, or while one is being prepared) is held, as ReplayKit's own buffer (at most one held plus one preparing; the a17 copy of every refused frame cost a GPU scale at 60 Hz), and sent once nothing newer went out for one interval (`FrameGate` trailing edge): ReplayKit sends nothing once the screen is still. Every frame carries `Hollow-Capture-Us` (ReplayKit's presentation time when it reads as a recent host-clock time, else the hand-over time; `BroadcastFrameMath.captureNs`), and the app stamps the `RTCVideoFrame` with it when it is at most 1 s old (never at or before the last stamp; else arrival time less the smoothed lag, so stamps after a stall do not crowd at 1 ms steps; the parser caps the value at INT64_MAX / 1000 for the reader's conversion to nanoseconds): the encoder and the watchers see the capture's spacing, not the JPEG, socket and decode jitter. The VIDEO socket's buffers are about one frame (128 KB both ends); the AUDIO socket keeps the 8 KB default (a big buffer holds seconds of PCM ahead of its ~1 s drop-oldest queue). `BroadcastSocketConnection` schedules AND opens its streams on its network thread: opened from the caller's thread while that thread was still scheduling them, a stream's `.openCompleted` was lost now and then and its uploader never wrote (the first iPhone share of Dec 11 sent no audio at all; `run_native_tests.sh broadcast-socket-darwin`, 0/40 opens on the old code). The app reads through `HollowBroadcastFrameParser.h` (plain C, header-only; the stock CFHTTPMessage parse wedged for good once one read held two frames), keeps any bytes past a frame for the next and skips to the next `HTTP/1.1 ` on a broken header, and decodes on the CPU through ImageIO into a pooled BGRA buffer, always drawn in sRGB (the app sits in the background for most of an iPhone share and iOS refuses GPU work from background apps). Diagnostics: the extension writes its own file, `<AppGroup>/push_diag/broadcast.log` (`BroadcastLog`/`BroadcastMonitor`; lifecycle lines incl. broadcast paused/resumed, socket connects and closes, the queue each sample kind arrives on, plus a watchdog `stats` line every 5 s whether or not frames flow: `rk=` video samples/s, `au=` audio samples/s, `sent=`, `paced=`, `busy=`, `sup=`, `prepMs=`/`writeMs=`/`cbMs=` avg/max, `gapMs=` p50/p90/max between sent frames, `pAge=`/`wAge=` how long the current prepare/write has been running, `auKB=`, `auDrop=`, `memMB=`); Export debug logs includes it (iOS), the wipe removes `push_diag` whole, and every line first asks for `identity.key` and no `pending_wipe.marker` (a share outlives a wipe started meanwhile) and never creates the folder. A write error drops the line: the legacy `FileHandle.seekToEndOfFile()`/`write(_:)` raise an Objective-C exception Swift cannot catch, so a full disk aborted the extension and ended the share (the NSE's metrics writer had the same bug; both use the throwing `seekToEnd()`/`write(contentsOf:)` now, `broadcast-log-darwin`). Reading a stall: rk=0 au=0 = ReplayKit stopped (pause, protected content); pAge growing = a prepare hangs; wAge growing = the app stopped reading. The app logs `[HOLLOW-SCREEN] broadcast in:` every 5 s (fps, size, decodeMs, `capture=` frames stamped with capture time, `lagMs=` capture to decoded, `gapMs=` arrival and `tsGapMs=` stamp gaps, then the extension's last line), `broadcast audio in:` (chunks/s, `handled=` taken by a Dart listener), and `broadcast video/audio socket ended by the extension` (the broadcast ended or the extension died). A broadcast that ends outside Hollow (status bar, Control Center, the extension dying) now ends the share like the Stop button: the frame reader's `onEnded` makes `FlutterRTCDesktopCapturer.m` post `desktopCaptureEnded {trackId}`, Dart marks the track ended (`muted`) and the 2 s share pollers call `stopScreenShare()`, as for a closed window on desktop (#165); before, watchers kept the last frame for good. These reach hollow_debug.log through the native log sink (on for iOS since a17), which needs two darwin fixes: `initLoggerCallback` sets severity BEFORE `start:` (the engine fixes a sink's severity at start; the stock order forwarded every info line, ICE passwords and SFrame key derivations included, R-ME-16), and `initialize` ignores a missing or "none" severity (`initializeLogSeverity:`): the fork's Dart `WebRTC.invokeMethod` runs `initialize` with the listener's default "none" before the first call, which after the first fix silenced the sink for good, so the first device run had no native line at all (common/cpp already ignored it; `log-sink-severity-darwin` pins both). Every outgoing share leg logs `[HOLLOW-SCREEN] Send stats:` every 10 s from the liveness watchdog's stats sample (source fps and size, per-layer encoded fps and size, `enc=`, `codec=`, `limit=`, `encMs`). Every watched leg logs `[HOLLOW-SCREEN] Recv stats:` every 5 s from the same sample (see "Share leg liveness"). The share cap math assumes a capture of the CAP's orientation when the track reports no size (`captureSizeFrom`): the iPhone broadcast track never does, and the old landscape 1920x1080 guess against the phones' 1080x1920 cap scaled iPhone shares by 1.78 (`test/share_encoder_cap_test.dart`). Android's share track reports no size either, so an Android share starts unscaled for its first ~2 s until the post-connect re-apply reads the real size from media-source stats. Native tests: `run_native_tests.sh broadcast-parser-darwin broadcast-math-darwin broadcast-socket-darwin broadcast-log-darwin log-sink-severity-darwin` (clang+ASan parser and gaps, swiftc pacer/writer/size/stats and socket opens; macOS only). Audio capture: Android = `ScreenShareAudioCapturer.java` (AudioPlaybackCapture on the video capturer's MediaProjection — Android 14 forbids a second projection; app manifest sets `allowAudioPlaybackCapture=false` as the anti-echo so Hollow's own playback is never re-captured); iOS = the extension's `.audioApp` buffers, AVAudioConverter-resampled to 48k stereo s16. Both stream PCM to Dart on the `FlutterWebRTC/ScreenShareAudio` EventChannel → `MobileScreenAudioCapturer` (`mobile_screen_audio_capturer.dart`) → Rust `encode_screen_audio` (`api/screen_audio.rs`, 128kbps complexity 5 — NOT the desktop's 10; and `[profile.dev.package.unsafe-libopus] opt-level = 3` because dev-profile codecs run 10-50x slow and can't encode music at realtime) → `[seq:4 LE][opus]` packets → `sendScreenAudio` 0x03. Voice channels run ONE `MobileScreenAudioCapturer` per share in the provider (the same central capture desktop uses), fanning to every served watcher, direct or forwarder-routed (`shareAudioTargets`; the Rust encoder is a process-global singleton — per-peer capturers would double-encode). Mic stays live alongside (independent paths). iOS call sessions carry `MixWithOthers` (AudioUtils.m all masks + libwebrtc's webRTCConfiguration template) — without it another app's music INTERRUPTS the session and iOS suspends the backgrounded app ~45s later, collapsing the call.

**Receiver jitter pre-buffer (exe, all desktop platforms, 2026-07-04):** `AudioPlayer` (`audio_player.h` — Push/FillBuffer consolidated there from the per-platform cpps) primes 100ms before playing and re-primes 40ms on a dry-out, ratcheting effective latency up per dry event. Mobile senders arrive bursty (2×10ms packets per 20ms chunk + main-thread hop jitter); without the pre-buffer every cycle underran the pull callback → regular micro-gap distortion. Steady desktop senders masked it.

`_stopScreenAudioCapture()`: Sends 'Q' to exe stdin, waits 2s, force-kills if needed.

**The track path (Windows + Linux at both ends, direct legs, 0.15.3):** the same exe with `--out pcm` writes marked 10 ms frames (`share_pcm_frame.h`) for the plugin's `ShareAudioTrack`; `ShareSound` (`share_sound.dart`) owns it with its helper.
- Sharer: `createOfferFromStream(sound:)` adds it as a `sendonly` section naming the picture's stream (WebRTC keeps one stream's sound and picture in step), under `shareSoundSdp` (stereo, 128 kbps, no DTX, no audio-level header). Who gets it: `VoiceChannelNotifier._soundFor(viewer)` / `CallNotifier._openDmShareSound(leg)` = our platform sends it, the helper runs, the viewer's newest watch said `audio_track`, the cryptor service holds a key. The offer then names `seals=screen_video,screen_audio`; without `screen_audio` among the kinds really sealed the leg is not offered.
- Viewer: `handleOffer(sound: ShareSoundHearing(...))`, given by `_hearingOf` (rooms) and `_handleScreenOffer` (DM), opens the one section and runs the leg under a `RemoteAudioGuard`; level = `ShareAudioLevel.legGain`. Without it every audio section is answered `inactive`.
- `handleAnswer` compares: a section the viewer left off sets `carriesSound` false and calls `onSoundRefused`; the room's `shareAudioTargets` then includes that viewer at the next packet, a DM starts its `0x03` capture.
- Log lines: `Recv stats: ... sound: packets= lost= concealed= jb= level= ahead=` and `Send stats: ... sound packets= target=`. `ahead` is WebRTC's own reckoning (sound before picture); it cannot see a sharer that stamps late.
Rules and traps in `rules_media_calls` "Screen share".

**Per-WINDOW (per-app) audio — Discord INCLUDE-set model (Windows, LIVE + confirmed 2026-06-30):** sharing a window now captures ONLY that app's audio (a silent app → silence, not the system). The window's desktop-source `id` IS the decimal HWND, so the dialog passes `windowHwnd` (NOT the unreliable `pid` — libwebrtc populates a window `pid` of 0, which is what made window shares fall back to system audio) through `ScreenShareSelection` → provider → `startScreenAudioCapture(windowHwnd:)` → exe `--window-hwnd`. The exe (`packages/flutter_webrtc/test_apps/screen_audio_test/`): `PidForWindowHandle` (`GetWindowThreadProcessId`, links `user32.lib`) → `ResolveWindowAudioSources` (`audio_session_enum.cc`: enumerate all `eRender` endpoints → `IAudioSessionManager2::GetSessionEnumerator` → per-session `IAudioSessionControl2::GetProcessId`, plus a toolhelp process snapshot with creation times along the walked parent chains; self-`CoInitializeEx` since the exe main thread isn't COM-init'd) → `share_audio::PickShareSources` (`share_audio_pick.cc`, platform-neutral, unit-tested by `run_native_tests.sh share-pick`: map the window pid → audio-rendering pid SET by **exe-image-name match** [the browser/Electron audio-service child shares the top-level exe name — the load-bearing signal] ∪ process-tree descendants of the window and of its top ancestor, shell/system hosts a hard boundary; then only the TOP process of each family [an INCLUDE takes the tree], never Hollow, a process above it or the raw parent pid one names [the capturer's ancestor chain carries the call voices; a window there picks nothing], walks never chaining through them, never a process with Hollow's or the capturer's image [the voice and share-audio renderers], never a shell or system host [explorer.exe's tree is most of the desktop]; a kept pid is judged again each look) → `MultiProcessCapturer` (`multi_process_capturer.cc`: one `ProcessAudioCapturer` INCLUDE per pid, each buffers 10ms 48k-stereo frames; a wall-clock-phase-locked mixer thread [`timeBeginPeriod(1)`] sums+saturates and emits one 10ms frame, zero-filling short sources; 0 sources → silence). **The per-app path NEVER falls back to system** (an unresolvable hwnd → empty set → silence). A working INCLUDE on a real PID yields only that tree's audio OR silence by MS design, so "captures everything" proves the per-app path isn't engaging.

**The set follows the app (#185, 0.15):** an app holds an audio session only once it plays, so a share started before playback resolved to nothing and stayed silent for its whole life ("the first share never has audio, every later one does"). `RunPipeMode` now resolves again every second while the window's process lives (`RefreshWindowSources`: add new picks via `AddSources`, then drop captures a new ancestor covers; `ExitedPids` drops captures whose process ended, e.g. a browser audio service restarting under a new pid). Proof: `scripts/share_audio_window_probe.ps1` on the PC desktop (stand-in apps, `--levels` logs the mixed RMS each second): A first share before the app plays, D audio pid restart, E parent+child once, F/G Hollow stand-in above/below the shared app, H Hollow's own window while a child it started plays, I an explorer.exe stand-in that plays. Every source needs a SYNCHRONIZE handle, `ProcessAudioCapturer::Start` reports a failed activation (its slot is freed, retried after 10 s), and the picker never lists Hollow's own windows (`DesktopCaptureSupport.isOwnWindow`). Rules and the by-design silent cases: `rules_media_calls` (Screen share).

**Entire-screen anti-echo that KEEPS Hollow's OWN media (Windows, LIVE + 2-machine confirmed 2026-06-30 — this is "Bug B"):** the naive `--exclude-pid <hollow>` (capture system MINUS hollow.exe via `PROCESS_LOOPBACK_MODE_EXCLUDE_TARGET_PROCESS_TREE`) also dropped Hollow's OWN legitimately-played media (a video opened in a chat). Windows filters loopback by process TREE only (no per-audio-session GUID), and Hollow's call voices (libwebrtc) + its in-app media render from the SAME hollow.exe, so they can't be split in-process. The fix moves the VOICES out of process, and is **armed ONLY during an entire-screen share WITH audio** (so regular calls are 100% untouched — no AEC/deafen/output-device change normally). Works for BOTH 1:1 calls and voice channels.

Three layers:
- **Tap + mute (fork C++, `common/cpp/src/flutter_voice_redirect.cc` NEW):** each REMOTE call/VC voice track is tapped via the prebuilt libwebrtc wrapper's `RTCAudioTrack::AddSink(AudioTrackSink*)` (`OnData` = decoded PCM; no libwebrtc rebuild) and `SetVolume(0)`'d. `SetVolume(0)` zeroes the voice in hollow.exe's output MIX (so its loopback capture has no voice) while the sink STILL receives full-volume PCM UPSTREAM of the output volume — the load-bearing property (suspect it first if a voice ever doubles). `FlutterWebRTCBase::voice_redirect()` (lazy) owns it. Since 0.14 (HOL-SEC-191) each voice is named by (connection id, receiver id) and found only among that connection's receivers, never by track id or `MediaTrackForId`; the sink applies the wanted volume itself (0 = nothing sent), `setVolume` on a redirected receiver moves only the redirect and keeps hollow.exe's copy at 0, and every track op rides the audio op queue.
- **Out-of-proc render (exe `--mode render-pcm` NEW):** `FlutterVoiceRedirect` spawns a render-pcm CHILD (`CreateProcess` + stdin pipe + a writer thread so the libwebrtc audio thread never blocks on the pipe; `CancelSynchronousIo` for safe teardown). `VoiceRedirectSink` tags each track's PCM with a stream_id and forwards `[u16 len][u8 stream_id][u16 rate][u8 ch][int16 PCM]`. The exe's `RunRenderPcmMode` (`main.cpp`) is a multi-stream renderer+MIXER: per-stream linear resample→48k stereo + wall-clock-paced mixer (same model as `MultiProcessCapturer`) → `AudioPlayer` (waveOut). One child mixes all VC peers. Method channels `voiceRedirectStart {receivers: [{peerConnectionId, receiverId, volume}]}→{pid}` / `voiceRedirectStop` (mirror `setVoiceChain`); Dart `Helper.voiceRedirectStart/Stop`.
- **Capture exclude (the simple key):** the render-pcm child is a DESCENDANT of hollow.exe, so `EXCLUDE_TARGET_PROCESS_TREE` on the CHILD pid drops only the child's audio (the voices), NOT its ancestor hollow.exe → Hollow's media IS captured, and it's dynamic for free (no include-set re-enum). So the capturer just passes the child pid as the EXISTING `--exclude-pid` (`ScreenAudioCapturer.start(excludePid:)`; default `io.pid` when no redirect).

**Orchestration (`call_provider` + `voice_channel_provider`):** only `pid==0 && windowHwnd==0` (entire-screen) arms it. `VoiceService.startVoiceRedirect()` / `VoiceChannelService.startVoiceRedirect()` name every audio receiver with the volume it plays at now (deafen, slider, forward silence) → child pid, passed as `excludePid`. **STOP order matters:** close the capturer FIRST, THEN disarm (`stopVoiceRedirect`: native restores each voice at its wanted volume, the service re-applies it, child killed): else the brief restored-volume window gets re-captured (echo blip). Disarm in stopScreenShare + call/VC teardown (idempotent). **A voice arriving mid-share** (late joiner, rebuilt leg, new section) joins the redirect from the service's onTrack at its wanted volume (Start is incremental, child pid unchanged so the capturer isn't restarted); one arriving while the redirect ARMS is held by `VoiceRedirectArm` and sent once the pid is known. **A render child that dies mid-share stays lost until Stop** (never respawned: the capturer excludes only the first pid), so voices go silent in-process for the rest of the share; Start joins a stopped writer before any restart. Taps are capped at 16 per connection and 256 in all; over a cap = silent in-process. Arms run one at a time (`_armInFlight`: native holds ONE redirect per process), and an arm whose share ended meanwhile takes its own redirect back; a voice channel share stopped while its redirect arms disarms it when the arm returns and never tells the room it shares (0.14). **Echo during the share:** the out-of-proc voices reach AEC3 through the render endpoint's WASAPI loopback (0.15.1, `rules_media_calls` "Windows capture path"; real speakers: ERLE 42 dB in an entire-screen share with audio), but only when the child plays on the endpoint Hollow plays to (the child uses the console default; Hollow follows the comms default or the picked speaker). Never keep hollow.exe's copy audible as a reference: the share would capture it.

**A share start belongs to the session it started in (HOL-SEC-195, 0.14).** `VoiceChannelNotifier.startScreenShare` mints `_shareSessionId` and sets `_shareStarting` until its capture is ours or lost; the picker is up meanwhile. The capture and self-preview stay LOCAL until the start's last await and are closed when `_shareStartLost(session)` (a stop, leave, kick, channel delete or newer start took the session). A stop during the picker cancels the start, a second start is refused, and a join into another room ends any share left over before the new room hears of us. The DM call share has the same guard per call (`_dmShareStarting`, a teardown counter). Without it, a leave during the picker leaves the capture running and the next room is told we share and served it on a Watch.

**Hollow as its OWN window in the share picker is NOT supported** (investigated + skipped 2026-06-30): libwebrtc drops the calling process's own windows from its enumerator, AND `GetDisplayMedia`'s video path (`flutter_screen_capture.cc`) only captures via a libwebrtc-enumerated `MediaSource` (a synthetic Dart picker entry fails "source not found!"). It would need a Windows-Graphics-Capture→`RTCVideoSource::OnCapturedFrame` frame-inject pipeline for our own HWND. Skipped because entire-screen already shows Hollow's window + plays its media.

**Linux (LIVE + 2-machine confirmed 2026-07-04) — same exe, PulseAudio/PipeWire backends.** Send: `RunPipeModeLinux` (`main.cpp`) picks the capture source mirroring Windows. Per-app (window share): the desktop source `id` on X sessions IS the X window id → Dart passes `--window-xid` → `x11_window_pid.cc` resolves `_NET_WM_PID` (optional libX11, custom X error handler — the default Xlib handler EXITS the process on BadWindow) → `PulseSinkInputCapturer` (`pulse_sink_input_capturer.{h,cc}`) INCLUDE-captures that process TREE's sink-inputs; silent/unresolvable app → silence, NEVER the system mix. The target first passes `share_target_linux::WindowShareTarget` (#185): a window of the capturer, Hollow or anything above them, another Hollow or renderer image, or a session/shell/file-manager host shares silence (an INCLUDE of Hollow's tree carries the call voices it plays in-process), and a stream of Hollow's image or named "Hollow" never rides (`StreamRefused`); the X11 picker hides Hollow's own windows (`X11WindowOwner`, xcb `_NET_WM_PID`). Rules: `rules_media_calls` (Screen share). Entire-screen anti-echo: `--exclude-pid <hollow pid>` → same capturer EXCLUDE mode drops Hollow's tree + streams named "Hollow" (call voices + the render child; Hollow's own in-app media is also dropped — no Linux analog of the Windows voice-redirect child yet). The capturer = the PA analog of `MultiProcessCapturer`: pa_threaded_mainloop, one record stream per sink-input via `pa_stream_set_monitor_stream` (pavucontrol's mechanism, works on pipewire-pulse), subscribe events attach/detach mid-share, wall-clock 10ms mixer (silence when no streams). **CRITICAL quirk:** native PipeWire clients (pw-play, mpv --ao=pipewire) have NO `application.process.id` on the sink-input proplist — the pid lives on the CLIENT object (`pipewire.sec.pid`); the capturer does an async `pa_context_get_client_info` hop when the stream pid is missing, else exclude/include silently no-ops for those apps. Include/exclude match by `/proc` ppid-chain ancestry (browser audio-service children). Fallback when the sink-input path can't start: `PulseMonitorCapturer` (`pulse_monitor_capturer.{h,cc}`, pa_simple record of `@DEFAULT_MONITOR@` with an async default-sink query fallback) — whole mix, echo returns, acceptable degrade. Bundling: `scripts/build_screen_audio.sh` BEFORE `flutter build linux`; `linux/CMakeLists.txt` installs the exe as `bundle/screen_audio_capturer` (warning-not-fatal when absent); `build-flatpak.sh` + the manifest carry it into the flatpak (`/app/bin`).

**macOS (13.0+) — ALSO the data channel** (the Process Tap is RETIRED; it injected into the system default input which the CoreAudio voice ADM doesn't follow → 0 tracks). `MacSckScreenAudioCapturer` (`lib/src/core/services/mac_sck_screen_audio_capturer.dart`) drives `MacScreenShareAudioCapturer.m` (audio-only `SCStream`) → PCM over `EventChannel("FlutterWebRTC/ScreenShareAudio")` → `screen_audio_capturer --mode encode` (PCM→Opus) → `onPacket` → `sendScreenAudio` (0x03). Native gotchas (confirmed 2026-06-27): the SCStream MUST also add a minimal ignored `.screen` output (an audio-only stream's audio callback never fires), and `excludesCurrentProcessAudio=YES` so Hollow's own output (remote peers' voices) isn't re-broadcast into the share (the "I hear myself" echo). macOS <13.0: no API, the dialog locks the audio toggle.

**Multi-device send routing (CRITICAL, all platforms):** `sendScreenAudio`/`hasPeerChannel`/`connectToPeer` receive the call's MASTER peerId, but `_connections` is keyed by DEVICE id. `_openConnForIdentity()` resolves master→the call's open device channel (via the injected `resolveIdentity` = `deviceLinkProvider.identityOf`), with a single-open-channel fallback for a cold device-link map. Without it, `_connections[master]` missed → every Opus packet silently dropped (this was the macOS silent-audio cause). **The fallback is guarded (2026-07-02 audit fix):** both the `sendScreenAudio` fallback AND the `connectToPeer` "one open channel exists — reuse, don't dial" short-circuit only fire when `resolveIdentity(open.first.peerId) == open.first.peerId` (the channel's owner is UNKNOWN to the link map). A resolvable owner that didn't match `_openConnForIdentity` is a genuinely DIFFERENT person — the old unguarded version silently skipped dialing a second peer (a late-joining VC screen-share viewer lost its data channel / could get another viewer's audio duplicated) because "cold map" and "different person" look identical to a bare openCount check.

**Backpressure:** `sendScreenAudio` DROPS packets when the SCTP send buffer is backed up (>256KB) — the reliable+ordered `hollow-data` channel force-closes at the 16MB cap under audio load (esp. over TURN). Desktop emits no `bufferedAmount` change event, so it POLLS `getBufferedAmount()` every 12 sends and caches per device id.

**getDisplayMedia audio:** always `false`, on every platform: a share's sound is captured apart from its picture (0x03, or `ShareSound`'s track), so a source change never swaps an audio track under a leg. An audio track in a capture stream is never offered (`test/silent_leg_test.dart`).

---

## FrameCryptorService

File: `lib/src/core/services/frame_cryptor_service.dart`

Wraps flutter_webrtc's `FrameCryptor` + `KeyProvider` APIs for SFrame encryption of WebRTC audio/video. One instance per session: voice channel session (shared key) or DM call session (per-participant key).

### Initialization

`FrameCryptorService.init({sharedKey})`:
- Creates `KeyProvider` via `frameCryptorFactory.createDefaultKeyProvider()` with options:
  - `sharedKey`: true for server voice channels (all members share MLS epoch key), false for DM calls
  - `ratchetSalt`: `'hollow-sframe-salt'` (fixed salt)
  - `ratchetWindowSize`: 16
  - `failureTolerance`: -1 (unlimited)
  - `keyRingSize`: 16
  - `discardFrameWhenCryptorNotReady`: false

### Key Management

`setKey(participantId, index, key)`: Sets per-participant key. SECURITY: zeros key bytes after setting (Phase 6.25).

`setSharedKey(index, key)`: Sets shared key for all participants (server voice channels). SECURITY: zeros key bytes after setting.

`rotateKey(newIndex, newKey)`: Sets new shared key and updates key index on ALL active sender and receiver cryptors. Also updates `currentKeyIndex` field. Used by `setSframeKey()` on MLS epoch change. A key native refuses throws and leaves `currentKeyIndex` where it was; one cryptor that will not move is logged and holds back neither the others nor the retirement of the old key.

**`isEnabled` = "key material present" (0.8.6, issue #27):** `setKey`/`setSharedKey`/`rotateKey` all set `_enabled = true`. Making a cryptor never sets it. Every VC enable path gates on `isEnabled` except the microphone's, whose cryptor is made before the key and is silent until then (HOL-SEC-332), and a camera sender is not even made before it is true (HOL-SEC-331) — historically ONLY `enableForSender` set the flag, so server-VC SFrame never engaged at all until the unguarded screen-share enable flipped it on the SHARER's side only; the next MLS epoch change then made the sharer encrypt while the watcher had no decryptor (ciphertext → Opus decoder = the issue #27 garbage audio). Enables must stay SYMMETRIC across peers — never add an unguarded enable that flips shared state one-sided. See memory `project_sframe_heal_ladder`.

`setKeyIndexForPeer(peerId, index)`: Sets the key index on all sender and receiver cryptors matching the given peerId prefix. Called after creating new cryptors to ensure they use the correct epoch key index.

`currentKeyIndex`: Tracks the active key index. New cryptors must call `setKeyIndex(currentKeyIndex)` after creation — they default to index 0 which may not match the current epoch.

### Enabling Encryption

`enableForSender(peerId, sender, {kind})`: Creates a sender-side `FrameCryptor` via `frameCryptorFactory.createFrameCryptorForRtpSender()` using AES-GCM algorithm. Keyed by `'$peerId:$kind'` where kind is `'audio'`, `'video'`, `'screen_audio'`, or `'screen_video'`. Registers `onFrameCryptorStateChanged` callback for logging + heal. Enables immediately. Skips if already enabled for that key (dedup). **IMPORTANT:** Call `setKeyIndexForPeer` after this to set the correct key index.

`enableForReceiver(peerId, receiver, {kind})`: Same pattern for receiver-side decryption via `frameCryptorFactory.createFrameCryptorForRtpReceiver()`. Keyed by `'$peerId:$kind'`. **IMPORTANT:** Call `setKeyIndexForPeer` after this.

### Failure States → Heal (0.8.6)

`onCryptorStateChanged(participantId, kind, isReceiver, state)`: fired from every cryptor's `onFrameCryptorStateChanged`. `isFailureState(state)` (static) = MissingKey / DecryptionFailed / EncryptionFailed / InternalError. `VoiceChannelService` forwards it (collapsing `'screen:X'` → X) to the provider's heal ladder; `VoiceService` uses it for the DM heal-lite (self-rebind + `onSframeHealNeeded` → CallNotifier re-applies the static call key, 5s throttle). Ok/KeyRatcheted transitions clear the failure tracking.

### Per-Peer Cleanup

`disableForPeer(peerId)`: Iterates kinds `['audio', 'video', 'screen_audio', 'screen_video']`, removes and disables/disposes both sender and receiver cryptors for each kind. Called by `VoiceChannelService.closePeer()`.

`disableSender(peerId, {kind})` / `disableReceiver(peerId, {kind})` (2026-07-10): targeted single-cryptor drops for mid-call sender swaps (live device switching). **The trap they exist for:** `enableForSender`/`enableForReceiver` are idempotent per `'$peerId:$kind'` key — after a removeTrack+addTrack swap (or the matching new transceiver on the receiving end) the cryptor stays bound to the DEAD sender/receiver and the new track goes out unencrypted-bindable / arrives undecryptable (plays as gibberish). For our microphone and camera use their doors (`_sendMic`, `_sendCamera` and the room twins), which move the cryptor. Rule: **any renegotiation that replaces a sender must re-bind SFrame on BOTH ends** — sender cryptor at the swap site, receiver cryptor in onTrack.

### Cryptor Maps

- `_senderCryptors`: Map<String, FrameCryptor> keyed by `'peerId:kind'`
- `_receiverCryptors`: Map<String, FrameCryptor> keyed by `'peerId:kind'`

### Disposal

`dispose()`: Disables and disposes all sender cryptors, then all receiver cryptors, then disposes the KeyProvider. Each operation wrapped in try/catch for safety. Sets `_enabled = false`.

### Integration Points

- **VoiceChannelService**: Creates instance during `startAudio()` with `sharedKey: true`. Key set via `setSframeKey(epoch, key)` when MLS epoch key arrives. Enables per-PC on initial handshake and renegotiation. Disposes per-peer on `closePeer()`. Full dispose on `closeAll()`.
- **VoiceService**: Created lazily in `setSframeKey()` with `sharedKey: true`. Key set at index 0 (single random key from CallInvite). Enables on sender/receiver audio only. Disposed on `endCall()`.
- **ScreenShareService**: Does not directly use FrameCryptorService (screen share E2EE is handled separately if needed by the caller).

### Key Source By Context

- **Server voice channels**: MLS epoch key, rotated on epoch change. `VoiceChannelService.setSframeKey(epoch, key)` uses `epoch % 16` as key ring index.
- **DM calls**: Random AES-128-GCM key generated by caller, exchanged in `CallInvite` signaling message (encrypted via Olm). Set at key ring index 0.

## Linux: the audio device module's lifetime, and why the plugin holds an anchor PeerConnection (2026-09-09)

libwebrtc's connection context counts live PeerConnections; when the count drops to zero it
calls `WebRtcVoiceEngine::Terminate()` (StopPlayout, StopRecording, `adm->Terminate()`) and the
next PeerConnection calls `Init()` again. The PulseAudio module does not survive that cycle: after
the re-init `StartRecording()` times out after 10 s with `failed to activate recording`, and
playout the same, which is the 10 to 20 s freeze on the signalling thread and a call that connects
with no audio either way. Any closed connection before a call triggers it (the polite side of the
data-channel glare, a previous call, a share), and the glare tiebreaker is deterministic per pair,
which made it look like one machine was always broken. Windows and macOS modules re-init fine.

`FlutterWebRTCBase` (`packages/flutter_webrtc/common/cpp/src/flutter_webrtc_base.cc`) therefore
creates one PeerConnection on Linux right after the factory initialises and deletes it only in its
destructor. It has no transport until an offer exists, so it costs nothing; the module initialises
once at plugin construction (the two `webrtc_audio_module` threads exist from boot) and stays.
The engine-side fix landed 2026-09-10 as `hollow-pulse-reinit.patch` (`third_party/libwebrtc/`):
`AudioDeviceLinuxPulse::Terminate()` sets `quit_` and `Init()` never cleared it, so the threads a
later `Init()` spawns exit on their first wake and every stream start times out; the patch clears
the flag before the threads spawn. Upstream WebRTC main still has the bug. The harness in
`third_party/libwebrtc/adm_probe/` reproduces it (Init, Terminate, Init, StartRecording: 10 s and
-1 before, 8 ms after) and BUILDING.md has the recipe; the vendored `libwebrtc.so` was relinked
from the same tree. The anchor connection stays as a second line of defence.

Two diagnostics landed with it. The plugin installs a libwebrtc log sink on stderr before
`LibWebRTC::Initialize()` (`HOLLOW_WEBRTC_LOG=verbose|info|warning|error|none`, default warning),
and the plugin's `initialize` method no longer replaces it when Dart passes the listener's default
severity "none". `WebRtcNativeLog.start()` (`lib/src/core/services/webrtc_native_log.dart`, called
from `main()` on desktop) re-routes the sink into hollow_debug.log as `[WEBRTC-NATIVE]` lines.

Unrelated to calls but found the same day: `registerVideoBackend()`
(`lib/src/core/services/video_backend.dart`) gives fvp software decoders on Linux because mdk's
hardware decode path (CUDA without libnvcuvid) crashed the process on the first Play tap; `main()`
and the UI probe both call it. Memory: `project_linux_call_audio_adm_init`,
`feedback_linux_fvp_hw_decoder_segfault`, `feedback_linux_stderr_epipe_panic`.
