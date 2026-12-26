# Area rules: calls, WebRTC, audio, screen share

Moved out of CLAUDE.md on 2026-09-29, when the file was split by area (it had passed
its 50,000 character budget). CLAUDE.md sends every session here BEFORE it touches
calls, voice channels, meetings, WebRTC, audio capture or playback, screen share,
the media forwarder or the forked `flutter_webrtc`. Each rule names the memory that
holds its story. The privacy and crypto rules for media (SFrame, the forwarder's zero
ICE servers, Always relay, opt-in screen shares, `origin` checks, the signal
whitelist, receiver-keyed voices) stay in CLAUDE.md. Moved here in the 0.14 docs pass:
the signal whitelist's four touches, the stream overlay consent detail, share badges.

## Moved from CLAUDE.md (0.14)

- A new call/VC signal type needs 4 touches, else it is silently dropped or misrouted: the
  `types.rs` variant (`#[serde(default)]` fields), the send match arm, the `swarm.rs`
  dispatch arm, and `call_id_of` (else it routes to the wrong device). 1:1 `Call*` ride
  Olm-encrypted `MessageEnvelope::CallSignal`, plaintext REJECTED.
  `feedback_mobile_call_audio_route`.
- Stream overlay (#97, `node/overlay*.rs`): consent = the `stream_overlay` field with its
  OWN master signature (never folded into profile or card signatures); looks ride Carried
  ask/answer only to own siblings, friends or devices seated with us, accepted only while
  their field says share; overlay images live ONLY in `overlay_blobs`, never the asset
  rail; the 127.0.0.1 server starts LOCKED, Host + Origin + token gated, and projects
  (drops off, blocked and us). Wiki `stream_overlay`, `project_stream_overlay`.
- Screen share badges never auto-focus or flip the stage (#38).
  `project_issue38_watch_gate_ptt_grid`.
- A re-offer narrows EVERY video section to VP8 (`_offerVideoAsVp8Only`): a section the far
  side's camera opened never passed `_constrainCameraCodecs`, so a re-offer would offer
  H.265/AV1 and the iOS answerer fails. A 1:1 camera carries SFrame:
  `_bindSframeVideoSender`/`_bindSframeVideoReceiver` on every camera add, device switch,
  onTrack, key apply, heal and rebuild (0.14, 58c79ce8).
- A voice channel camera MOVES its cryptors (HOL-SEC-276): every video sender added (on,
  off and on, device switch, lost-section heal, a camera that waited for a busy leg) goes
  through `_enableSframeSenderVideo` (`rebindSender`), every receiving video section through
  `_enableSframeReceiverVideo` (the track event's receiver, else the newest one settled as
  receiving), before the renderer. A path that just called `addTrack` passes `fresh: true`:
  libwebrtc names a new sender after its TRACK unless a listed sender holds that id, and Linux
  keeps its camera track across off and on, so the new sender carries the removed one's id and
  an id compare kept the cryptor on the removed sender (plaintext camera). `encrypts`/`decrypts`
  judge the OBJECT the cryptor was made on, never the id. Never `enableForSender`/`enableForReceiver`
  for `'video'` there and never a `disableSender` before the rebind (it hides the move),
  source-guarded. A cryptor that cannot be made (key present) takes the camera off that leg
  unoffered and turns the camera off (`onCameraUnsealed`; the toggle returns null). A 0.14.x
  peer binds its camera decryptor once per leg: our sent SDPs name `s=hollow-cam-sframe1`
  (`_forPeer`, never our local description), and a move toward a peer whose SDP lacks it
  rebuilds the leg once settled on the camera's OWN timer (`_camRebuildBeat`, 10 s doubling to
  60 s, re-asked while the peer has not rebuilt; a peer offer never cancels it, only a fresh
  leg), dark meanwhile, its camera failures kept off the MLS heal ladder (`_camRebuildDue`). A
  `reneg_answer` lands only on a connection that re-offered (`_renegOut`). `test/vc_camera_sframe_test.dart`;
  the fake models receivers and onTrack only with `FakeJsepPc.modelReceivers`, names senders by
  libwebrtc's rule, and `FakeFrameCryptorFactory.seals`/`opens` check the object a cryptor sits on.
- A camera is opened ONLY through `_openCamera` (both services, over `openCameraCapture`, source-guarded), in the mode `CameraLane`
  names, and its rungs come from `cameraLadder`, never a constant. Opening the same camera in a bigger
  mode is not a device switch: take the track off every sender AND the self-view, stop, THEN open
  (`_reopenCamera`); Linux never does it mid-call. A
  `setParameters` before the section is negotiated is dropped although it answers yes: hold the rung
  again after the answer (`_holdCameraRung`). `media-source` has no width or height on Windows and
  Linux, and its `framesPerSecond` is paced by the slowest leg's cap. Wiki `services_voice_webrtc`
  "Camera modes and their ladders", `test/camera_mode_room_test.dart`, `camera_mode_call_test`.
- BACKGROUND BLUR (#31, R-ME-27, write gate §120): with blur on no clear picture leaves, whatever
  fails. Every camera is opened through `openCameraCapture` (`camera_open.dart`: call, room and the check
  in Settings; guard `camera_open_guard_test`), which ALWAYS sends `backgroundBlur` (a camera opened
  without the key can never blur later) and checks the answer before a sender exists. Owners tell their
  `CameraBlur` when a camera runs, is let go (`released`, BEFORE its track stops) and flips
  (`flipping`, the pictures held back meanwhile are no failure). A refused switch leaves native
  HOLDING, so the next "off" must always be sent (`inForce` null = unknown). A camera press carries its
  wish (`setVideo(on)` / `setCamera(on)`), never "the other way" read behind the camera lock. Native: find the filter by
  its CAMERA, never through the track object; a processor's nil/null is a drop; renaming `BlurBridge`
  unbinds blur in silence; x86 is slow on subnormal numbers and the M4 hides it. A slow filter costs
  pictures a second first (`CameraBlurPace.rates`, all numbers there): a rung cap on Windows, Linux
  and Android, a camera opened again on Apple (it filters BEFORE libwebrtc drops) and with no viewer.
  With blur on `CameraLane` remembers no size: the filter shrinks the picture by itself.
- A phone's camera runs only while its person looks (R-ME-30): off from `hidden`, back at `resumed`, read from
  `phoneAwayProvider`, never from a lifecycle listener of your own. A new way to turn a camera on by itself goes
  through `_setVideo` / `_setCamera` (they wait while the phone is away), never the service, and never sets
  `_cameraPressed`. Android does NOT close it in a DM call: the call's foreground service keeps it allowed
  behind a locked screen (15 pictures a second, Dec 26, 2026); in a room it did. Wiki `services_voice_webrtc`
  "Background blur", last points.
- A camera is SEALED OR OFF, in a call and in a room (HOL-SEC-331, R-ME-13). It goes onto a sender
  only through `_sendCamera` (1:1) or `_sendCameraTo` (room), always under `_withCamera`: `addTrack`,
  cryptor, and only then anything else (codecs, rungs, offers). No key counts as no cryptor: a room
  keeps the camera off its legs until the key lands, a call's toggle reads off. Our own descriptions go
  through `_describe`, never a bare `setLocal`: it waits for a camera on its way to its cryptor, else a
  peer's offer landing there lets it out unsealed. List the senders in the same breath as you bind:
  a list read before other awaits names a sender a camera change has replaced meanwhile, and the
  cryptor moves off the live one. Never drop a live sender's cryptor to make it again, an ICE restart
  included: the restart keeps it, and a new one starts switched off. `closePeer` drops a peer's cryptors only while no newer
  leg holds that peer: a slow close took them off the next leg, voice included.
- A microphone is SEALED OR SILENT toward each peer (HOL-SEC-332, R-ME-28). It goes onto a sender only
  through `_sendMic` (1:1) or `_sendMicTo` (room), behind the mic lock except at setup; the cryptor is made
  with the sender, before the key, and native drops its frames until one lands. Never `enableForSender` in
  the two services (its answer is easily dropped, source-guarded), never a bare `track.enabled =` in a call
  (`_applyMic`), never the shared track in a room to silence ONE leg (take the sender off, or close the leg).
  A failure is bounded (`MicSealTries`) and ends where the person sees it: muted, or that member's tile.
  A throw or a refusal that leaves no microphone on the connection is `failed()`, never a log line. A new
  path that adds, moves or drops the microphone's sender goes through the door. A mute covers EVERY track a
  connection still carries, the one a switch is replacing too (HOL-SEC-333). Wiki `services_voice_webrtc`
  "The microphone is sealed or silent".
- A processor that cannot keep up shows as `qualityLimitationReason` = `cpu` with a slow SOURCE
  (MAINTAIN_RESOLUTION), never as unencoded frames. `CameraLane` steps the size down for the whole call
  and all legs at once; never feed it to `VideoLadderGovernor.observe` (it would light "Limited
  bandwidth") and never step back up in a call. A leg through TURN is held to `kRelayedCameraTop`.
- Voice gossip forwarding ships OFF (`gossipForwardingEnabled = false`: a re-sent remote
  track races the capture thread and aborts libwebrtc on Windows); a voice channel stays a
  full mesh to 16 (`VOICE_GOSSIP_THRESHOLD_UP/DOWN` = 17, `maxVoicePcs` 15). Never lower the
  threshold while forwarding is off: members above it hear only their neighbours. A forward
  taken off a leg retires its section like a mic (`_syncForwards`), so forward churn does not
  grow live sections; before forwarding ships ON, soak a gossip mesh with churn and check the
  legs stay under the section cap (that path has only a source guard, no fake run).
- Who may get a direct leg is decided PER PEER (HOL-SEC-237) by ONE Rust function
  (`ice_privacy::relay_only_in`, FFI `peer_leg_relay_only`): a new lane, or a new
  `createPeerConnection` in an old one, builds from `IceConfigNotifier.forPeer(peer)`
  (offer AND answer side); that transport policy IS the gate (a PC built `all` leaks
  through its checks), never re-decide in Dart. SDPs go through `sdpForLeg` and
  candidates through `candidateForLeg`; never build from `ref.read(iceConfigProvider)`
  (the trusted-peer config). A peer forwarder leg hands its far end our address (no ICE
  servers): both ends judge it (`_peerForwarderAllowed(f, viewer:)`, the `screen_assign`
  gate, the node's `fwd_serve_refusal`); the viewer's list of members it keeps relayed
  NEVER leaves the device (it would show the sharer its blocks): it refuses the one
  forwarder named, at once, in a watch whose `refused` names only that forwarder, and the
  sharer picks again. A new watch field needs the envelope, the outgoing parse, both swarm
  arms and the handler's payload, which names its keys one by one (so nothing else a peer
  adds reaches Dart); a field Dart alone adds silently never arrives; friends forward without the
  toggle. Legs to the RELAY's forwarder strip non-public candidates (`sdpForForwarder`,
  Rust `fwd_envelope_for`); peer-forwarder legs keep LAN hosts (friends on one LAN).
  Rust scrubs our signals again (`node/ice_privacy.rs::outgoing`). The ONLY STUN server
  is the relay's own. `test/nonfriend_relay_only_test.dart`, wiki `providers_social_identity`.
  "This relay has no TURN" is `relayLacksTurnProvider` (status said no AND no credentials;
  unknown is never no), read from what `IceConfigNotifier` holds, never a refetch; the call
  screens' one line is `NoTurnNotice` (wiki `ui_call_surfaces`, "No-TURN line"). It judges
  TRUST (`peer_leg_trusted` = `ice_privacy::peer_trusted_in`, the toggle-free half of the
  verdict), never our leg policy: the far side's toggle can relay a leg ours lets go direct.
  Rooms and meetings only (`CallStageSource.seatsNonFriends`), DEVICE ids only: a master
  reads as a stranger (G1), so never ask the verdict or the trust read about one.
- A DM call keeps addressing the friend's MASTER (call_book routes it), but every leg of it
  asks the verdict through `CallNotifier.legIceConfig`/`legRelayOnly` (`legPeer` = `_legDevice`,
  the raw device the invite or accept came from: `event_provider` hands it over as
  `fromDevice`), never `forPeer(state.peerId)` or `answeredBy` (both are the collapsed
  master): asked about the master, every DM call leg went relay-only between friends (TURN
  always, no call at all on a relay without TURN). The share-audio data channel dials the
  device. The node's scrub judges a master-addressed call signal by the device the call
  book sends it to, and by the master (relay-only) when the book holds no device for it.
  Harness `t7dm_*`, `test/nonfriend_relay_only_test.dart` "a DM call addressed by master".
  The lost-call replace (`lapsingCallWithThisDevice`) compares the RAW devices
  (`_isCallDevice`: `fromDevice` with `_legDevice`), never `peerId` with the call's ids: both
  are the master, so any sibling's invite ended the call (`call_lost_by_peer_test`, "as
  production hands signals over"). Harness tests of a DM or call lane pair devices that are
  not their masters (`call_trio`, `t7ip_device_pair`): `friend_pair` has device == master
  and hid this lane's bug.
- Open legs follow a trust move (`legTrustRevisionProvider`: friend list from the store, a
  landed block, a device link, Always relay as Dart holds it, and `legSettingLandedProvider`
  once a toggle is saved; never watch "Direct connections with non-friends" itself, it moves
  before Rust holds it). Data channels: `WebRtcService.rejudgeGeneralLegs` closes and redials
  every connection whose built policy no longer fits, BOTH ways (they are dialled on
  `SessionEstablished`, which a friend request already reaches, so the first one is often
  built before the friend row lands). A DM call with a device no longer trusted (unfriended,
  revoked; `peer_leg_trusted`) ENDS: both nodes leave the DM room and drop its call signals, so
  no leg can be rebuilt (fleet: every rebuild signal "UNREACHABLE", the call died 90 s later).
  Otherwise calls and rooms only TIGHTEN: a leg built direct to someone now relayed is rebuilt
  relay-only (`CallNotifier._rejudgeCallLegs`: `_restartMediaSession` by the rebuild owner at once, the other side after
  `trustRebuildDelay` unless the owner's rebuild reached it, a move during setup or a
  rebuild judged at `onConnected`; our DM share re-offered, a watched one unwatched and
  watched; `VoiceChannelService.rejudgeLegs`: the dialing side redials, the other drops the
  leg and sends `leg_restart`; `VoiceChannelNotifier._rejudgeLegs` re-offers or re-watches
  direct share legs). A loosening waits for the leg's next natural rebuild. A dial, answer or
  VC leg whose verdict moved while its PC was built is built again BEFORE any description or
  queued candidate reaches it (`_legEpoch`), with a late re-judge in a `finally`.
- Every ICE config NAMES its `iceTransportPolicy` (`all` too), and the desktop fork resets
  `base_->configuration_` before parsing each `createPeerConnection` (Windows and Linux share
  ONE native `RTCConfiguration`, and its parser writes only the keys a map names): before the
  reset, one relay-only leg made every later connection in the process relay-only (a DM call
  gathered no host candidate, "Relayed" between friends on one LAN), and a zero-server
  forwarder or STUN-only share leg kept the previous call's TURN entries. `CreateIceServers`
  stops at `kMaxIceServerSize` (8) and the node keeps at most `MAX_TURN_URIS` (7) of the
  relay's TURN URIs (`turn_uris_on_relay`): the relay picks them (HOL-SEC-273). Native test
  `packages/flutter_webrtc/linux/test/run_native_tests.sh ice-servers` (ASan, the shipped
  body); source guards in `test/nonfriend_relay_only_test.dart` "wiring".
- The call route badge (Direct, Relayed, Forwarded, Partly relayed) reads the transport's
  SELECTED pair (`ice_route_probe`) from the link watchdog's existing stats sample; never add
  a separate getStats poll for it, and never show it in the desktop VC dock (4099fdd4).

## Call surfaces

- Calls = ONE stage (`ui/call/`): focus moves only on a click; a DM call's `peerId` is the
  MASTER both ways once the device is placed (`event_provider` collapses every call signal's
  sender; an unplaced device stays itself): compare via `isDmCallWith`. A call change
  reaches all 3 CallStage hosts (DM, voice channel, meeting). Wiki `ui_call_surfaces`,
  `feedback_call_stage_three_hosts`.
- 1:1 calls across devices = `node/call_book.rs`: ring EVERY online device, first accept wins,
  everything after routes by call_id to the device that answered (caller side) or rang (callee
  side); an invite for a call id another device already rang us with is dropped
  (`note_incoming`). Dart keeps addressing the MASTER; never re-add a lowest-device pick for call signals.
  A device in a DM call, voice channel or meeting blocks the others from starting or joining
  one (buttons say why). An incoming call is BUSY only while a device is in a DM call; while one
  is in a voice channel or meeting, that device alone rings ("Answering will leave #channel")
  and the others stay silent. The locked "In a call on another device" strip is `CallElsewhereRow` /
  `MobileCallElsewhereBar`. `project_one_call_per_identity`.
- Before the person called accepts, a call takes ONLY the signals in `CallNotifier._beforeAccept`
  (R-ME-21): an offer is answered by opening the microphone, and one sent behind the invite did so
  while the phone rang. A new call signal is refused while ringing unless you add it there, and it
  must not build or feed media. Every await on the way to `_service.handleOffer`/`createOffer` is
  followed by `_mayBuildMedia(callId)`, and the build itself by `_mediaKept(callId)`: an end that
  lands meanwhile finds nothing to close. The node drops the same signals for a call it holds as
  ringing us (`CallBook::not_accepted`). `test/call_accept_gate_test.dart`.
- `VoiceService` media belongs to a BUILD (`_build`: `createOffer`, `handleOffer` and `endCall` each
  start one). A native step can outlast its call (a microphone prompt nobody answered, over a
  hang-up and a redial), and the end that should have freed its result ran before it landed. So:
  open devices only through `_capture(build, ...)`, `_checkBuild(build)` after every other await
  before touching a field or `_pc!`, free what landed late, and never call `endCall()` from an older
  build's failure (it would end the newer call). `test/voice_build_race_test.dart`.
- A room or meeting's media belongs to its service's session the same way (`VoiceChannelService._sessionGen`,
  moved by `closeAll`): open devices only through `_capture(gen, ...)`, check `gen` after every other
  await of a bring-up, and build legs only through `_createPeerConnection`, whose null means the room was
  left or the peer went while the connection was made. Until Dec 2026 a room left at the microphone prompt
  kept that microphone open with no room on screen until the app quit. `test/vc_build_race_test.dart`.
- **One way to change rooms** (#109): a click, a move by someone else and the AFK move all go through
  `VoiceChannelNotifier._oneSwitch` -> `_changeRoom`, one after another. Never call the join FFI beside it:
  two changes at once seat one device twice. `_seatWish` lets the person's newest click or leave win. The mic
  and the deafen are CARRIED (`CarriedMic`), set on the service BEFORE `startAudio` and then announced; before
  this every switch, a click too, arrived unmuted. `micAfterSwitch`/`micOnLanding` (`voice_seat.dart`) are the
  whole rule: never more open than before, muted when someone else moves a person out of the AFK room or while
  they are away. Whoever leaves for another room unasked sets `movingTo`, so the open page follows.
- **A change of room is ONE voice session** (#109): `VoiceChannelState.changingRoom` is true from the leave
  until the new seat landed, `_holdSession`/`_endSession` are the only pair on `RealtimeSessionFlag` and
  `CallAudioHold`, and the phone's OS call is kept and renamed (`os_calls`). An `end` + `begin` in between
  silences a backgrounded Android phone for good: its microphone service cannot start from there. Ask
  `inVoiceSession`, not `isInVoiceChannel`, for anything that must not stop and start in a move (hotkeys, App
  Lock, tray, a DM call picked up on the way). A press of Mute or Deafen on the way goes to the carried mic
  (`_pressMic`). A change that ends in no room ends the session (`_endIfNowhere`), at the latest 20 s after a
  join the node never confirmed (`landingWait`). `onLocalLeft` during a change is the OLD room's end unless
  `onLocalJoined` already began (`_landing`). A phone keeps its loudspeaker or earpiece (`isSpeakerOn`) through the
  change and through the AFK room; only a landing that BEGINS a session is loud, or a move by someone else would
  shout into the person's ear. `test/os_call_room_change_test.dart`,
  `test/vc_room_change_gaps_test.dart`.
- **The AFK room has no `VoiceChannelService`** (`VoiceChannelState.isSilent`): no mic, no legs, every media
  signal dropped in `handleSignal`. Show the mic through `showsMuted`/`showsDeafened`, never `isMuted`, which
  there holds what the person had. A new media entry point asks `isSilent` first; the recorder does too, since
  it opens the microphone itself. A room NAMED AFK while people talk warns for 10 s (`fallsSilent`) before it goes
  silent; one that stops being AFK reopens muted (`_wakeRoom`). `test/vc_silent_room_test.dart`.
- Away is judged only from the computer's own idle time (`SystemIdle`: Windows `GetLastInputInfo`, macOS
  `CGEventSource`, X11 XScreenSaver) together with speech, camera, share and watching (`AfkClock`). No source =
  nobody is ever away: phones, and Wayland, where Hollow runs through XWayland and X11 hears only X11 windows.
- Which key seals a room is asked of the node BY SERVER ID, only in `VoiceChannelNotifier._keyRoom`, and an
  unknown room takes no server-wide key (HOL-SEC-316, R-ME-23). `channelListProvider`,
  `selectedServerProvider` and `visibleChannelsProvider` describe the SCREEN: never let them pick a key, a
  send target or an access answer for a room, call or share. `test/vc_room_key_test.dart`.
- Whatever takes a call off the screen closes its media first (`_endWithMedia`): a peer can send
  `reject` or `busy` into a live call.
- A blocked master is never called and never rings: `startDmCallFlow` says why, `CallNotifier`
  refuses `startCall` and drops the invite (the node already drops it in `call_invite_allowed`),
  and a block (here or from a sibling) ends a ringing or live call with them. A new call entry
  point hides itself for a blocked person (`peerBlockedProvider`). Harness
  `a_blocked_friends_call_never_rings`, `test/widget/block_reach_test.dart`.
- A DM call ends through ONE teardown (`CallNotifier._endOnce`): the first end path sets the
  cause and `_ending`; any end arriving meanwhile (the peer's `end` crossing our hang-up, busy,
  reject, link loss, ring timeout, answered elsewhere) awaits it and changes nothing. A new end
  path goes through `_endOnce`, never a bare `_endCause =` + `_cleanup()`, or media closes twice
  and the call line, `lastEndCause` and the lost-call linger read the second cause.
  `test/call_end_cause_test.dart`.
- VAD/speaking state lives in `speaking_provider.dart`, NEVER in CallState/
  VoiceChannelState. REMOTE peers membership-select; OURSELVES = a bool
  (`vcLocalSpeakingProvider`, the set is DEVICE-keyed). LOCAL mic level =
  `Helper.getCaptureLevel()`, NEVER getStats. `feedback_getstats_no_local_audio_level`.

## OS call state (#154, 0.14.3)

- Only a DM call becomes a system call, and only once ANSWERED (placed or accepted; never a
  ring, ours or theirs): a call ringing out under CallKit plays the ringback as call audio at
  the ear. Rooms and meetings still `begin` (it gives them iOS audio) but native routes every
  non-DM kind to the fallback, never CallKit or Telecom (Vitalik, Nov 22). `OsCallService` keeps ONE queue;
  OS hang-up and mute run the app's own paths (`endCall`), and the OS is told the mute truth
  after every OS mute. Wiki `os_calls`.
- When no call holds the iOS session, `HollowCallAudio restoreSoundsCategoryIfIdle` puts it
  back to `ambient`, else every app sound plays from the earpiece (a call leaves
  playAndRecord). A new place where call audio ends calls it, and so does any fork method that
  can write the call category after a call ends (today both speaker methods: Dart's route reset
  lands after a system hang-up's restore); never per sound (a voice note holds the session unseen).
- iOS audio belongs to CallKit or the fork's `HollowCallAudio` (manual audio for the whole
  process from `AppDelegate`, set before the plugins register): the fork NEVER calls
  `setActive`, every session calls `begin` (else only the 3 s native safety net gives it
  audio), MixWithOthers only via `+[HollowCallAudio categoryOptions:]`, and no sound activates
  the session ahead of CallKit (`HollowSfxPlayer` waits or drops).
- A new in-call unmute, undeafen, speaker or route control asks the hold guard first
  (`unlessOsHeld`): a held call resumes only through the OS, and a route change then would move
  the carrier call's audio (the bridge's `RouteGate` parks it below Dart too). Opening a call screen while held only shows it.
- Mute and deafen are ONE model, `MuteDeafen` (Nov 24, DM calls and rooms): deafen mutes the
  mic, Unmute while deafened undeafens too, undeafen gives back the mic from before the deafen.
  A new path that changes mute or deafen goes through the notifier's `_setMic`, never a bare
  `copyWith(isMuted:)`, or the button, the tx gate and the peers' badge drift apart. An OS
  unmute while held asks the OS to resume, like the app's Unmute (`test/mute_deafen_test.dart`,
  `os_call_service_test` hold group).
- The OS title follows the phone notification rule (HOL-SEC-155) and is fixed at begin;
  the OS call uuid is random, never an id. Android's notification picture (the DM friend's face,
  a voice room's server icon; never a meeting) rides only beside that name, as raw RGBA Dart drew
  from an `image_gate` getter (`getAvatar`, `getServerAvatar`), only to the mirror it was loaded
  for, and goes for good with the name; a room's server the phone hides (18+) is never named or
  pictured, at begin or mid-room. Wiki `os_calls`.
- Android audio belongs to Telecom while a core-telecom call lives (it is the mode owner): the
  fork's `AudioSwitchManager` does not activate and its route calls go to `OsCallBridge`
  (`requestEndpointChange`, headset-wins `AudioEndpointMapping`; held = parked, `RouteGate`);
  the notification's Speaker shows and judges the ACTIVE route, never hands-free; a fallback (not added in 2 s,
  addCall failed, no telecom) gives the audio back to audioswitch as before. Rooms and meetings
  never reach Telecom (`OsCallRules.offersTelecom`). The global mic mute IS Telecom's mute:
  written with the app's mute, never while held (it would mute the carrier call). Wiki
  `os_calls`.

## WebRTC plumbing

- flutter_webrtc native input selection (audio+video) uses `sourceId`:
  `{'optional': [{'sourceId': deviceId}]}`; `{'deviceId': ...}` is silently ignored. macOS
  applies it in `getUserAudio` under `#if TARGET_OS_OSX` (TargetConditionals DEFINES
  `TARGET_OS_IPHONE` as 0 there, so a `!defined(TARGET_OS_IPHONE)` guard compiles the
  block out: until Dec 4 no picked mic was ever used on a Mac); Windows and Linux apply it in
  `flutter_media_stream.cc` (`SetRecordingDevice`). No sourceId leaves the module's mic as it
  is (Settings probes with plain `audio: true` mid-call).
- TURN ICE config: each TURN URI = its OWN `IceServer` entry (native has one `uri` per
  struct). Credentials arrive via the authed WS (`NetworkEvent::TurnCredentials` ->
  `iceConfigProvider`); never re-add a Dart HTTP fetch; WS `discover_peers` is discovery.
- Multi-device data channels (`webrtc_service.dart`): the glare tiebreaker compares
  MASTER identities (`_yieldsTo`: the lower master yields, in BOTH crossing orders: an offer
  during our `createPeerConnection` await, and our dial during our answer; `_isCurrent` drops a
  given-up offer, a replaced pc's events never touch the live one, 0.12.1); answer/ICE match by `conn_id` AND identity (`pairRtcSignal`,
  `rtc_signal_pairing.dart`), never peer_id alone, never conn_id alone (the relay reads
  it); `conn_id` = `Random.secure()`; sends/sockets/keys stay DEVICE-keyed;
  `sendScreenAudio` drops over 256KB buffered. VC mesh glare is the
  OPPOSITE (`feedback_vc_join_double_announce_race`).
- Share WebRTC reconnection = receiver-initiates, sender-catches. `feedback_webrtc_patterns`.
- Windows mid-call media: `addTrack`/`removeTrack` + renegotiate, NEVER `replaceTrack` to
  turn a camera or mic on or off (null -> track never fires the far side's onTrack). ONE
  exception: a share changing source swaps a LIVE track for a live track on the same sender
  (`ScreenShareService.replaceCaptureStream`, #172); the receiver's track never changes.
  Proven on the Windows fleet (`i15_media_desktop`). Live `setParameters` WORKS. `project_webrtc_engine_screenshare_research`.
- `disconnected` is NOT a hangup, and NEVER restarts ICE: lanes HOLD it
  (`LinkWatchdog`, 45s); recovery REBUILDS the media session (an in-place restart kills
  SFrame), only after `failed`; ONLY `onGiveUp` ends a call. Cameras carry a rung cap.
  A rebuild refreshes the restart budget, NEVER the window (`noteRebuilt`): the lapse
  runs until the rebuilt PC connects (90 s while its offer is unanswered, 45 s once
  answered), else a rebuild the peer never answers holds a dead call forever (#146).
  Every self-exit runs `runBeforeAppExit()` (hangs up) first: exit only via
  `app_relaunch.dart` or the tray quit paths (swept by `call_lost_by_peer_test`).
  `project_call_hold_open_resilience`.
- A `failed` BEFORE a link's first connect is not final either: every lane (DM call, VC leg,
  share leg, data channel) holds it in `SetupFailureGrace` (8 s; only `connected` or the lane's
  teardown cancels it) and tears down only if still failed at the deadline. Our coturn peer
  lock (AR-32) lets a relay-only peer connect relay<->relay ONLY: the remote host/srflx pairs
  get CreatePermission 403 in ~1 ms, ICE reports `failed` before the remote relay candidate is
  added, then revives (failed, connecting, connected, same second). Never skip non-relay
  remote candidates instead (a self-hosted coturn without the lock still uses them). A queued
  candidate flush stops once the PC it started on is gone or replaced.
  `test/setup_failure_grace_test.dart`, `project_always_relay_calls`.
- A VC leg keeps the candidates its peer trickles WHILE the leg is built: signals dispatch
  un-awaited, so they land during `closePeer`/`createPeerConnection`. `closePeer` drops the old
  list BEFORE its first await, `_createPeerConnection` never resets it, and the flush (after the
  remote description) keeps only candidates whose `ufrag` names that description's
  `a=ice-ufrag` (`candidateFitsRemoteSdp`; no ufrag = kept), so an old session's late candidate
  never reaches the new leg. Wiping there left a relay-only leg with no remote relay candidate.
  `test/vc_pending_ice_test.dart`, `feedback_pending_ice_queue_call_keyed`.
- A DM call asked to rebuild (`media_restart`) keeps the candidates that arrive while its old
  connection is torn down (`VoiceService.endForRebuild`): the peer trickles them BEFORE its new
  offer, once each, and the old connection or the teardown's wipe swallowed them. Behind a
  firewall or NAT no pair came up and both sides hung up after the 45 s hold-open window (an
  emulator against a Windows PC, 1 rebuild of 2; two peers on one machine never show it).
  `test/voice_build_race_test.dart`.
- A DM share leg sends its candidates only AFTER its offer (`_sendDmScreenOffer`), and the viewer
  keeps up to 64 that came first (`_earlyShareIce`, from sharers up to 0.15.2). The leg gathers while
  it is sealed, and an early candidate found no leg: on a LAN the sharer's own checks hid it, over
  the relay the share stayed black (a relay-only end pairs only with the sharer's relay candidate).
  Test share changes once with "Always relay calls" on.
- Every local description of a voice leg (DM call, voice room, meeting) goes through `_mungeOpusParams`,
  renegotiation offers and answers too: the FAR end's Opus encoder follows OUR description's `stereo=1`
  and bitrate, and libwebrtc writes its default fmtp into every offer and answer it makes. The 1:1
  re-offer and its answer skipped it until 0.15.2, so a Music or Hi-Fi call came out bit-identical in
  both ears for good after a mid-call noise suppression switch, device switch or camera toggle. A new
  `setLocalDescription` on a voice leg munges first (`test/voice_reneg_opus_stereo_test.dart`).
- Renegotiation glare: never drop an inbound `sdp_offer`; queue while busy + retry
  (`_queueRenegOffer`); camera auto-enable STAGGERED (polite 300ms / other 1500ms); a new
  reneg trigger must handle both sides at once. `feedback_renegotiation_glare`.
- DM/VC camera codecs are VP8-ONLY (`_constrainCameraCodecs`; else the iOS answerer
  dies); a failed inbound reneg ROLLS BACK to stable; route an inbound `sdp_offer` by
  CALL IDENTITY, never `status == active`. `project_ios_camera_black_screen_debug`.
- Always `await` WebRTC disposal (renderer/PC/stream); unawaited leaks ~200MB/session.
  Fork native: per-PC EventChannel teardown in Dispose (after Dart cancels), NEVER Close.
  `feedback_webrtc_close_dispose_eventchannel`.
- VC leave: Rust reports OUR OWN leave (`onLocalLeft`) while `leaveChannel` is still
  tearing down, so `_teardownCall` is SINGLE-FLIGHT (`_teardownInFlight`, every caller
  awaits it), reads `watchingScreenShares` BEFORE its first await (each watch's forwarder
  offer must be withdrawn), guards every phase (one throw never skips closing the mesh),
  and empties share maps before closing them. Two racing teardowns double-disposed natives
  and leaked the mesh with its watchdogs still dialing (HOL-SEC-120,
  `test/vc_leave_teardown_test.dart`).
- A share leg built WHILE its share or call ends must not outlive it (#214): the native
  capture stops only when no peer connection sender or renderer sink holds its track, so
  one leg nobody closes keeps the screen or window captured after a leave. The voice
  room's builders (`_sendScreenShareToPeer`, `_ensureIngestLeg`) take the share session
  at entry and ask `_legOutlived` there, again right before the map/branch insert (the
  awaits before it are the old leg's close and the forwarder register), and again with
  slot identity (`ours()`) after sealing and right before `screen_offer` /
  `fwd_ingest_offer`; on a lost check they close only their OWN leg (never the slot's
  newer one). Between the insert and the offer, safety is map membership plus the leg's
  close epoch: `close()` wins over a build in flight (`ScreenShareService._closeEpoch`,
  `ShareLegClosed`), the build releases what it made. Teardowns (`stopScreenShare`,
  `_cleanupAllScreenShares`) and `onEpochChanged` loop over COPIES of the share maps
  (a build's catch removes its leg mid-loop; a live loop threw and skipped the rest of
  the stop), and the epoch loop skips a leg gone meanwhile. A new insert or offer in a
  builder takes the same checks. `test/share_leg_close_race_test.dart`.
- A voice room share leg is offered only once each of its senders is under OUR cryptor
  (`_enableSframeOnScreenSharePc(ownsLeg:)`): `enableForSender` is idempotent per name,
  so a cryptor a closed leg left on another sender (a late enable landing after its drop)
  silently skipped the next leg's sender, and for an ingest that is one the forwarder
  reads in clear. The builder takes the slot over (`rebindSender(fresh: true)`) only while
  its leg still holds the slot (a stale build must never unseal the newer leg), and
  refuses the leg when a sender stays unsealed. The takeover assumes no OTHER live leg
  uses the name: a direct leg is `screen:<peer>`, and EACH ingest leg has a name of its own,
  `ingest:<fwd>/<n>` (`_ingestName`), because a viewer promoted to peer forwarder holds its
  direct leg AND the new ingest until the self-assign closes the direct one (under one name
  the ingest build stripped the live direct leg), and because an ingest that ends can still be
  closing when the next one to the same forwarder is up: under one name per forwarder the
  new leg got no seal (0.10.0 to 0.15.2) or lost it to the old one's late drop, and the
  forwarder could read the share (HOL-SEC-323).
  The sender name is local only (shared room key, key index in the frame, receivers key
  on `screen:<originator>`). A new kind of outgoing share leg gets its own name too.
- An ingest leg ends ONLY through `_closeIngest`: close first, then drop its own cryptor (a
  closing leg still sends; `ScreenShareService.close` swallows a failed native close, so the
  cryptor goes after that too). A leave or stop waits for
  every ingest still closing (`_closingIngests`) before the room's cryptors go. An ingest is
  sealed or not offered: no key service, no key or an unsealed sender = no offer, and an
  `fwd_ingest_answer` counts only for the leg whose offer left (`_FwdBranch.offered`), since an
  answer sent early would connect a leg that is not sealed yet.
  `test/share_leg_close_race_test.dart`.
- An ingest that cannot be built hands its branch's viewers back to direct legs
  (`_revertBranchViewersToDirect`), since a viewer cannot report a connected leg that stays dry.
  Each keeps that forwarder in `_viewerFwdFailures`, written before the first await, so a build
  that keeps failing is never repeated for it. After any await in a branch's life look again
  whose branch and whose leg it is: a late unregister or demote ended the stream of the viewer
  who came meanwhile, and a second re-offer orphaned the first one's ingest.
  `test/vc_share_supply_test.dart` "a forwarder the sharer cannot supply".
- The SHARER supplies every forwarder itself: each one with viewers, a member's or the relay's,
  gets our own ingest and keeps it (HOL-SEC-322). Up to 0.15.2 a sharer asked its first viewer to
  FEED the relay's forwarder in its place, to save one upload copy when friends and strangers
  watch one share; whoever watched through it was black whenever that feed was not there, and no
  one could tell. Never bring it back without a proof of media from the VIEWER's side. What is
  left is for 0.15.2 peers: we never say `fwd_feed`; a `feed_target` in an assign is answered
  `screen_feed_state` down once per share and otherwise ignored, together with the stop that
  sharer sends next (`_declineFeed`: both name the forwarder we are on, and attaching again
  breaks our own picture); a feed state sent to us is dropped in Rust (both swarm arms); the engine still admits a
  `feeder` a 0.15.2 sharer names. `test/vc_share_supply_test.dart`, `forwarder::supply_tests`.
- The relay's forwarder must never send FIRST. A common home router that sees a packet from it to
  our mapped port before we sent there drops both ways of that flow for good (Dec 23, one router:
  0 of 10 answers when it sent first, 10 of 10 when we did). Never put a STUN mapping of ours in
  an SDP to it: it learns us from our own checks.
- A forwarder asks its ingest for keyframes at most once a second (`stream.rs`), and only a round
  that really went out counts (`LegCmd::RequestKeyframe` answers): as an ingest connects its
  stream has not started, and an ask that failed there used up the second, so a viewer moved to
  its own engine saw nothing for 1.1 to 1.9 s. Failed rounds pause 100 ms. The task waits at most
  1 s for a leg's answer and never under `ingest_cmd`'s lock, which the engine takes.
- The forwarder's leg pump serves a due str0m timeout before it waits again (`leg.rs`): under a
  running share a packet always beats the sleep (up to 16 ms on Windows), and a leg that joined
  late never sent an ICE check.
- Forked `flutter_webrtc` (`packages/flutter_webrtc/`, pubspec `path:`): when iterating
  native C++, delete `build/windows/x64/plugins/flutter_webrtc/` first; test from Release
  with `--release`.
- Windows and Linux fork threads (`common/cpp`): every Dart call runs on the PLATFORM thread,
  every `RTCPeerConnectionObserver`/`RTCDataChannelObserver` callback on WebRTC's SIGNALING
  thread. `FlutterWebRTCBase`'s maps (connections, channels, tracks, key providers, frame
  cryptors) belong to the platform thread and have NO lock: a callback that must change one
  posts to `task_runner_`. Do not lock them instead: freeing a channel waits for the signaling
  thread, so a callback waiting for that lock deadlocks both. Only a connection's
  `remote_streams_`/`remote_tracks_` are shared, under `remote_mutex_`, and the platform side
  never calls into libwebrtc or frees an entry holding it. `EventChannelProxy::Create`, `Register`
  and the destructor are platform thread only: neither engine locks its handler table
  (`IncomingMessageDispatcher::callbacks_`, `fl_binary_messenger`'s hash table); sending and
  replying are safe from any thread. A channel the PEER opens is observed at once on the
  signaling thread (`CreateUnregistered` queues its events, nothing is lost), then counted,
  registered, mapped and ANNOUNCED (`didOpenDataChannel`) by one task on the platform thread
  (`AddRemoteDataChannel`), so Dart never listens to a missing handler and never hears of a
  channel the connection refused: one already holding `kMaxDataChannelsPerConnection` (16, ours
  included) or already disposed closes it unannounced. `peerConnectionDispose` frees the channels
  Dart never closed (Dart keeps only the last) AND, in the usual close-then-dispose order, the
  connection's observer (event channel, the closed connection, its streams and tracks; its
  destructor deregisters from the wrapper). Hold looked-up tracks and channels in a
  `scoped_refptr`, never a raw pointer. Until 0.15.2 the channel map was changed on both threads;
  until Dec 18, 2026 a closed connection's observer was never freed. Test:
  `run_native_tests.sh data-channels` (the whole real plugin over a fake libwebrtc and engine,
  TSan and ASan, any host with clang and GLib; `COMMON_DIR` = another copy).
  The wrapper under the plugin holds its own locks where the threads meet
  (`BUILDING.md` items 11, 12 and 16): a data channel's observer is called under the channel's
  lock (so `UnregisterObserver` waits out a call in flight), a stream's track lists change
  only under `tracks_mutex_` (a peer's renegotiation runs `OnChanged` on the signaling thread
  while the plugin copies the lists; the m144 wrapper crashed on it, `race_probe stream`), and
  the connection's `data_channel_`/`remote_streams_` change only under `members_mutex_` (a
  peer's `OnDataChannel` on the signaling thread vs our `CreateDataChannel` on the platform
  thread released one channel twice; `race_probe pc-dc`). Anything such a lock replaces is
  released AFTER the lock: its release calls into the native object, which may wait on the
  signaling thread that wants the same lock.
  Windows `AddTransceiver`/`AddTrack` run on a detached worker (upstream #2145, a first audio
  publish blocks ~600 ms): the worker holds the connection by `scoped_refptr` and touches no
  plugin map, but it reads the wrapper's NATIVE connection, which a close on the platform thread
  drops: the wrapper hands it out under `native_mutex_` and Close() swaps it out under the same
  lock, then closes it natively (item 15), so a publish after a close is refused, never a null
  call (`publish_probe closed`; the item 14 binary crashed there). It answers Dart when the
  native call returns, so a later Dart call no longer waits for an un-awaited one: EVERY
  `addTrack`/`addTransceiver` on a connection is awaited, and so is every private helper that
  awaits one (`test/peer_connection_publish_awaited_test.dart`). A `getSenders()` from another
  flow does not see a publish still on the worker (before #2145 the platform thread had
  finished it): today the VC SFrame bind skips that leg and the join path binds after its
  await; a mic switch during a peer's join could still publish the old track to that peer
  until a heal (not seen, P2). An un-awaited mic `addTrack` let
  `createOffer` overtake it on Windows (a recvonly offer, the far end silent in some calls: gate
  G4, Dec 19) and let the SFrame sender bind before the sender existed; other platforms still
  run them in order, so only Windows shows it. Upstream changes deliberately NOT taken (#2160, #2194, #2226, #2115,
  #2314) and why: `packages/flutter_webrtc/HOLLOW_FORK.md`.
- Desktop libwebrtc (dll+so) is OUR patched build of m150 (core `45da21b2`, wrapper
  `584149477`), vendored at `third_party/libwebrtc/` (BUILDING.md); `FLUTTER_WEBRTC_LIBWEBRTC_DIR`
  is inert unless it names that folder (`test/libwebrtc_vendored_guard_test.dart`). Shares ride
  `ScreenContentProfile`, NEVER hint 'motion'; encoding caps
  ride `addTransceiver` init `sendEncodings` (a pre-negotiation setParameters is DROPPED).
  `project_webrtc_engine_screenshare_research`.
- Data channels since flutter_webrtc 1.8.0: `send` after `close` THROWS (a rejected Future),
  so every un-awaited send in `webrtc_service.dart` goes through `_sendQuiet` (`.catchError`;
  the file-transfer loop stops once the channel is no longer open); our OWN `close()` fires
  `onDataChannelState(Closed)` at once and `dispose()` closes every tracked channel first, so
  every close path removes the map entry BEFORE `dc.close()` and a Closed for a channel no
  longer mapped is ignored as superseded (never "peer dropped"). `addTrack` on a closed
  connection throws on darwin and Android (#2253). `test/webrtc_dial_glare_test.dart`.
- The wrapper's `portable::vector`/`string` cross the plugin/libwebrtc boundary, and the two
  sides never share a CRT on Windows (libwebrtc = static release CRT, a debug plugin = the
  debug one): a vector frees its array through the `m_free` pointer the ALLOCATING side
  stored (`BUILDING.md` item 7; upstream leaked every array instead), strings through the
  DLL's exported `destroy`. Never `delete[]`/`free` memory the other side made, and never
  pair a changed `include/base/` header with an older binary (the vector's layout is in the
  ABI). A fresh array sits in `new_array_guard` until it is filled (a throwing element frees
  it); a string assignment skips self-assignment. `third_party/libwebrtc/vector_probe` measures
  it against the vendored binary; the native tests' `vector` and `string` modes and
  LeakSanitizer (no suppressions) guard the header. ANY `portable.h` change re-runs
  vector_probe under `/MDd` on the PC against the rebuilt DLL: a caller-side `delete[]` of a
  DLL array survives every other check (Linux has one glibc heap, `/MD` a shared UCRT heap)
  and only the debug CRT aborts on it (`_CrtIsValidHeapPointer`).
- The remote-camera safety nets (`_checkRemoteVideoTrack`, 1:1 and room) adopt only the video
  section the peer sends on (`videoReceiverInUse`), never every listed receiver: desktop native
  knows a remote track only between `onTrack` and `onRemoveTrack`, so an idle section's track
  fails `MediaStreamAddTrack() track is null` (`test/video_receiver_in_use_test.dart`).
- A wrapper `RTCMediaStream` lists each track ONCE, as the object the caller added
  (`BUILDING.md` item 8): the native `AddTrack` runs `OnChanged` before it returns, and
  `OnChanged` keeps the wrapper already listed for a native track. Plugin code may compare
  listed track objects and keep sinks on them; never rebuild the lists from new wrappers.

## Audio

- Sound effects: ONE native player per sound, held from the START of its setup
  (`SoundService._players` maps to the setup Future). A peer's leave arrives twice (MLS +
  plaintext copy); a second audioplayers player created mid-setup froze the Windows UI
  (platform and UI threads are merged), while Rust kept logging. No fixed player ids.
  regress_voice3 3/18 -> 0/34 (s42, `test/sound_service_player_test.dart`).
- Phones play cues ONLY through the native `hollow/sfx` player (iOS `HollowSfxPlayer`, Android
  `HollowSfx.kt`), never audioplayers: setting an audioplayers context on Android writes the
  GLOBAL mode (MODE_NORMAL) and `isSpeakerphoneOn = false`, which took live calls out of
  MODE_IN_COMMUNICATION and off the speaker (#154, 0.14.3). The native players never touch
  AudioManager or audio focus; Android only READS the mode to play an in-call cue as call
  signalling (follows the call's route), media otherwise. A new audioplayers player on Android that calls
  `setAudioContext` (or `AudioPlayer.global.setAudioContext`) brings the bug back.
  `test/sound_service_native_test.dart`, wiki `services_media_storage` (SoundService).
- Mic gain/loudness: WebRTC APM AGC is DISABLED, NEVER re-enable it, and never bypass iOS
  VPIO. The voice chain owns loudness (call audio chain v2, `reports/planned/CALL_AUDIO_CHAIN_V2.md`):
  noise suppression, high-pass, EQ, de-esser, leveler, upward compressor, compressor and limiter are
  ONE Rust implementation (`rust/hollow_voice`, C ABI `hollow_core/src/voice_ffi.rs`, Android JNI
  `VoiceBridge`), run once per 10 ms capture frame by the capture post-processor of every port
  (`flutter_capture_gain_processor.{h,cc}` + `hollow_voice_binding.cc` for Windows/Linux,
  `common/darwin/Classes/CaptureGainProcessor.{h,m}` for macOS/iOS,
  `android/.../audio/CaptureGainProcessor.java` + `VoiceApi`/`VoiceBridge`). The ports keep ONLY glue:
  the settings hand-off, the handle's lifetime, the #160 gate, the level readouts, the record tap and
  offline render (desktop), the sentinels. Settings are ONE versioned JSON (`setVoiceChain {json}`,
  `VoiceChainSettings.toNativeJson()`), sent at every capture start (the first send creates the handle
  on a background thread; frames pass through untouched until it exists) and on every change;
  `setVolume()` = NO-OP on local tracks. The samples cross the ABI in int16 scale (+/-32768). The
  binding is resolved at runtime (Windows GetModuleHandle/LoadLibrary, Linux `dlopen("libhollow_core.so")`
  because Dart's open is RTLD_LOCAL, darwin `dlsym(RTLD_DEFAULT)`, Android `System.loadLibrary`), behind
  an ABI version handshake (1): a mismatch or a missing symbol = no chain, frames untouched, never broken
  audio. Renaming `VoiceBridge` or a native method silently unbinds Android. `project_voice_agc_loudness_rvox`.
- Windows capture path (V2-H1, 0.15.1): our libwebrtc never creates Microsoft's Voice Capture
  DMO (`hollow-win-capture.patch`, `BUILDING.md`). With the DMO, `WebRtcVoiceEngine` dropped AEC3
  for it ("Disabling EC since built-in EC will be used instead") and every Windows mic reached the
  chain at 16 kHz mono, nothing above 8 kHz. Now AEC3 runs in the APM at the device rate (capture
  post-processor rate 48000, bufferSize 480, bands 3 on a 48 kHz mic; a 16 kHz webcam stays 16000;
  a mic off libwebrtc's rate ladder, e.g. 88.2 or 24 kHz (176.4 and 192 kHz are on it since
  m150), opens at 48 kHz through the engine's
  AUTOCONVERTPCM, where it used to get no mic at all); the APM's internal rate stays upstream's
  32000, so content ends at 16 kHz. AEC3's reference is the WASAPI LOOPBACK of the endpoint Hollow
  plays to (`HollowLoopbackReference` -> `hollow::LoopbackFrames`, any endpoint rate resampled to
  10 ms 48 kHz frames in the playout mix's layout -> `hollow_loopback_reverse.h` ->
  `AudioTransportImpl`; log "Hollow loopback reference: 44100 Hz, 2 ch -> 48000 Hz, 2 ch,
  evented"). The transport skips its own mix ONLY while the APM takes the loopback frames: any
  refusal hands the reference back at once (the first build fed 44.1 kHz frames the APM refused and
  cancelled nothing on 44.1 kHz speakers). Other apps, the entire-screen share's voice render child
  and received share audio on the SAME endpoint are cancelled as the DMO did (real speakers ~43 dB
  median; AEC3 on its own mix left them at 0.3 dB). Sound on ANOTHER endpoint (render child or share
  renderer on the console default while Hollow plays to a different device) is covered by neither.
  On a zero-latency virtual output that loops into the mic digitally the loopback arrives no earlier
  than the echo (VB-cable rig: first gaps uncancelled, DMO+AEC3 did better). Proof: native
  `loopback_probe` (converter + hook contract), fleet `v2h1_win_share_speaker` (real speakers,
  quiet room, analyze.py marks CLEAN/NOISY/NO_ECHO), `v2h1_win_capture` (cable), `v2h1_win_f2`
  (off-ladder mic), `v2h1_win_duck` (#118: a loopback stream does not duck; only a playout stream
  on the comms ROLE does). Never let the reverse stream change format between the two references
  (re-initializes the whole APM) or interleave them (breaks the delay estimate).
- The manual input threshold (#160, 0.15) is a gate in the capture post-processor, all three
  ports alike (`flutter_capture_gain_processor.{h,cc}` for Windows and Linux,
  `common/darwin/Classes/CaptureGainProcessor.{h,m}` for macOS and iOS,
  `android/.../audio/CaptureGainProcessor.java`; method `setInputGate{enabled, thresholdDb}` in
  `flutter_webrtc.cc`, `FlutterWebRTCPlugin.m`, `MethodCallHandlerImpl.java`). It judges the capture
  AS IT REACHES the processor (after the platform's echo canceller and WebRTC's pre-processing:
  APM/AEC on desktop, VPIO + its AGC on iOS, the VOICE_COMMUNICATION source on Android; before the
  voice chain) in 2.5 ms blocks of the first band, opening from the first block over the
  line (an onset late in a frame is never lost), and scales the PROCESSED frame after the chain, one
  ramp per band segment (never one ramp run across concatenated bands): 5 ms open ramp, 400 ms hold
  (40 frames), 25 ms close fade. A stream's first frame starts closed; a gate switched ON mid-stream
  fades from full sound (no click); switched OFF it ramps back to full over the open ramp in that
  frame, then never touches the buffer again (native tests prove bit-identical output after it per
  port: `run_native_tests.sh input-gate input-gate-darwin`, `CaptureGainProcessorInputGateTest`).
  The switch is stored with release after its threshold and read with acquire. `getCaptureLevel`
  adds `gateOpen` (true while off) and `inputDb` (-100 while off); the speaking glow follows
  `gateOpen` only while the gate is on (`LocalSpeakingDetector`). Settings live in
  `inputThresholdEnabledProvider`/`inputThresholdDbProvider` (a change waits for the stored value's
  load, else the late load writes the old value back into the switch AND the gate), held for the
  process by `InputGate`,
  sent again at every capture start (`InputGate.reapply()` beside `setVoiceChain`; Android makes
  its processor only with the factory). Share audio never passes this processor; the mic test's
  offline render gates with the current setting (`audio_section.dart` passes `inputGate`, guarded
  by `input_threshold_settings_test`). Never add an adaptive stage to it
  (`project_voice_chain_dsp_design`). The fork's JVM tests run with
  `unitTests.returnDefaultValues` (the capture sentinels call `android.util.Log`).
- The Settings threshold bar never opens a second mic during a call (macOS headsets flip to their
  call profile, see Screen share): in a call it polls `inputDb` (a reading that stops moving means
  the capture stopped, so the bar falls; muted or deafened it is empty). Outside a call a COMPUTER
  opens the raw device through `overlayMic.openMeter` (the overlay's one-at-a-time queue: listening
  stops for it, every other hold's `yieldToCall` stops it BEFORE that hold's own mic opens, a late
  close never drops the meter's hold while a reopen runs, and listening never starts beside it),
  only while the rows are built AND seen (`TickerMode`: a page or the lock cover over Settings
  closes it), the switch is on, the app in front (seeded from the lifecycle at build) and not
  locked. That raw reading skips the call's echo canceller, so it can sit a few dB off the call's;
  the subtitle says the call's reading is the one the threshold uses. A PHONE never records for the
  bar (the recorder would take the audio session and focus from other apps): outside a call it
  says the level shows during a call (`input_threshold_rows.dart`,
  `test/widget/input_threshold_test.dart`, `test/overlay_mic_test.dart`).
- The capture post-chain is ONE Rust crate since 0.15.1 (`rust/hollow_voice`, design
  `reports/planned/CALL_AUDIO_CHAIN_V2.md` section 3): sanitize, trim, noise suppression
  (DPDFNet-2 via `hollow_dpdf` by default, RNNoise light engine, automatic = RNNoise on a
  device with 4 or fewer logical CPU threads (fallback 4 `few_cores`; the HARDWARE count,
  Linux/Android from sysfs `present`, never the thread's cpuset; checked before every timing
  verdict so no re-time undoes it, and such a device never re-times; tests pin the count with
  `Voice::set_cpu_threads`, CI runners have 4), at <= 16 kHz input or when DPDFNet cannot keep real time; an engine CHOSEN by name is never
  judged on time, only a failure moves it; "cannot keep real time" = two 5 s windows in a
  row with median > 5 ms AND p99 > 8 ms of the 10 ms frame, retried after a backoff, or a
  calibration whose fast frames take > 5 ms, re-timed in the background so app-start load
  never sticks; a paced capture thread runs ~5x slower than back-to-back calibration on an
  idle Mac (clock scaling), so never judge live frames against the calibration), high-pass, EQ, de-esser, leveler, upward
  compressor (OBS floor), compressor, true-peak limiter, tanh safety. The ports keep only glue
  and the #160 gate; DFN3 is gone. Settings = ONE seam-1 JSON (`settings.rs`, every field
  `#[serde(default)]`, clamped never refused, `tests/settings_vectors.json` read by Rust AND
  Dart); C ABI `voice_ffi.rs` (ABI 1, int16-scale floats, any supported rate on any handle,
  JNI class `VoiceBridge`). Traps: `process` allocates nothing after its first frame on a
  thread (RNNoise's thread-local FFT plan), so never `Box`/`Vec`, a lazily grown buffer or
  thread-local scratch (DPDFNet's fp16 GEMM had one) or reset RNNoise on the audio thread
  (`tests/no_alloc.rs`, incl. DPDFNet first running mid-stream); a non-finite DPDFNet output resets its state (NaN poisons it
  for good); settings ride a triple buffer and every change ramps or crossfades over one
  frame (no zipper, `settings_changes_never_step_the_output`); the leveler learns only on
  speech (RNNoise's voice probability, for DPDFNet a probe RNNoise on the suppressed
  signal) and never while muted or held; it starts warm (the meter is the mean of the speech
  heard so far, the first 2 s of speech move 4x faster, again after `reset`) and holds inside a
  2 dB dead band with hysteresis (starts moving past 2 dB, keeps moving until within 0.5 dB;
  a changed target or limit settles without the band, never by clearing the warm count,
  which would re-seed the meter from one frame); riding every phrase cost the most on the
  eval set. A power-domain meter beat a dB-domain one in the warm window (the dB mean
  over-boosts, then steps down up to 3.4 dB when the window ends). The upward compressor
  boosts ONLY speech frames, so pauses, breaths and knocks are never lifted
  (`upward_never_lifts_non_speech_in_the_chain`, `upward_lifts_quiet_speech_in_the_chain`);
  RNNoise's voice probability is reported one frame late, with the audio it describes
  (its output is one frame behind its input). Default values (Dec 13, send level chosen by
  Vitalik, about -21 LUFS out): leveler -18 dBFS speech at 2 dB/s, upward -29 dB, compressor
  -12 dB 2.5:1 release 120 ms, makeup 0 (limiter active on about 0.5% of frames), EQ and
  de-esser OFF (blind test Dec 13: Studio's +6 dB shelf boomed on plosives and its top fed the
  de-esser, whose fixed ratio detector gives an ordinary "s" the full cut, so speech lisped).
  Their defaults when turned on: the "Gentle" curve (Studio at about half gain) and de-esser
  0.15 (3 dB most cut); Broadcast runs both. Natural = Default without the upward stage (it
  levels; the old level-free Natural was too quiet). Loud keep (`ns.keep_loud`, `ns.rs`
  `LoudKeep`, "Keep laughter" in Customize, off in every preset): both engines cut a laugh's
  breathy bursts 20-50 dB; a frame 20-35 dB over the noise floor (5th quietest counted frame of
  1.5 s; digitally silent frames never count) within 1 s of a SPEECH frame gets up to
  `keep_loud` of the delay-aligned original back. Trap: the speech that opens it is judged on
  the engine output BEFORE the strength and keep mix and needs a pitch and a kept frame
  (output within 4 dB of input) besides the probe: the gate's own share or leaked noise
  refreshing the hang, or RNNoise's own probability (it calls loud broadband noise speech and
  then keeps some), made loud noise with no speech come back. keep_loud 0 changes no sample. Rust
  defaults, the vector file and Dart's Default preset move together; JSON null makeup or
  floor = automatic, a non-finite number takes the field's default. DPDFNet's 50 ms is inherent (window framing plus
  the model's 40 ms look-ahead, measured: 2400 samples either way). WebRTC NS stays on only
  while ours is off or failed; `frames>0` or the test didn't happen.
  `project_dfn3_noise_suppression` (history), `project_voice_enhance_chain`.
- Noise suppression = DPDFNet-2 (Rust port, default) or RNNoise inside the chain (DFN3 is GONE). WebRTC's
  own NS is on exactly while the chain's is off or cannot run: `_wantWebrtcNs = !voiceChain.ns.on ||
  _nsFallbackOn` in both services. It FAILS CLOSED: the fallback latches when getCaptureLevel has no
  `voice` map, the state is `failed`/`unavailable`/`bypassed`, the last frame answered rc 3 or 4, the
  chain runs with engine `off`, or it reads `ready` while capture flows (`seen` >= 100) and Rust counted
  no frame (`VoiceChainNative.noiseSuppressionDown`). A capture start WAITS for a chain still being
  created (`VoiceChainNative.settledLevel`, bounded by `readyBound` 1.5 s; the first create in a
  process measured 63 ms on the PC, 260-500 ms on a busy M4, 0.9-1.2 s on the Android emulator, later
  ones about 1 ms) and a chain still loading past the bound opens the mic WITH WebRTC NS: no call
  starts with raw input (`raw` in the `voice` map counts frames that left with no handle). Never warm
  the engine at app start: the prepared model costs about 53 MB of RAM for people who never call.
  It is judged at capture start and by
  `VoiceChainWatch` for the call's or session's whole life (4 s, every 2 s while loading, every 15 s
  after): a single check at 4 s missed a create still loading, a late failure and a mid-call panic.
  Only a flip of that rule re-captures the mic (it is a getUserMedia constraint); every other setting
  is live. `frames>0` in the log (the reconcile logs `Voice chain: state=... frames=...` on the first
  reading and on every change) or the test didn't happen. The chain runs on ONE channel (channel 0, the
  only one the adapter hands over) and its output is what EVERY channel of the track carries: a 48 kHz
  capture runs it on the APM's fullband buffer, which keeps the stream's channel count, and a stereo send
  (Music or Hi-Fi call quality = stereo Opus, with a device opened in stereo: every Windows mic since
  0.15.1, a stereo Pulse source) sent channel 1 unprocessed, a doubled voice 50 ms apart with DPDFNet
  (#205). Desktop copies channel 0 over the others in the wrapper's capture adapter (`BUILDING.md` item 9,
  `capture_channels_probe`), darwin in `CaptureGainProcessor.m`; never run the chain per channel (twice
  the CPU for a mono voice). Each frame runs at its OWN 10 ms rate (`samples * 100`; the announced stream rate can disagree); a
  size naming no rate (or an Android non-direct buffer) passes untouched but is REPORTED (rc 4,
  `skipped`), never silent. `getCaptureLevel` = `levelDb` (pre-chain), `vad`, `gateOpen`, `inputDb`,
  `voice` {state, engine, fallback, frames, rc, skipped, seen, raw, and only with a live handle nsMs, vad,
  inputDb, outputDb, levelerDb, upwardDb, compGrDb, limiterGrDb, deessGrDb, delayMs: a missing delayMs
  = unknown}, plus rate, bufferSize and the sentinels. Settings are kept for the next create only once
  Rust took them (a refused JSON changes nothing), and a failed create is retried only by a capture
  start, never by the level poll (a rate-move create included). Mute and share-audio hold reach Rust
  (`set_muted`/`set_hold`: the leveler never learns from non-call audio). A Rust panic (rc 3) leaves
  that handle alone for good (state `bypassed`, WebRTC NS); the latch is keyed to THAT handle (a swap
  racing the panicking frame must not mark its successor). The offline mic-test render
  (`hollowRenderVoiceWav`: `RenderVoiceWavOffline` in the C++ port, `+[CaptureGainProcessor
  renderVoiceWav:...]` in the darwin one since 0.15.2, none on Android) fails with a reason when the
  chain is unavailable, cannot start or stops mid-take: never the raw take played back as
  "processed"; the test's panel says so in place of "Processed is what others hear". Reading,
  framing, clipping and writing the take is ONE plain C header for both ports, `hollow_voice_wav.h`
  (linked into both Swift package source folders, `{macos,ios}/flutter_webrtc/Sources/flutter_webrtc/`). **Trap:** a method added to the C++ plugin alone
  is a silent MissingPluginException on the Mac: "Play processed" never worked there in 0.15.1. The
  page shows the test on computers only, so on an iPhone the render exists but nothing calls it.
  Probe: `mic_take {path}` feeds the test a prepared WAV (a macOS peer's microphone is denied).
- A voice handle the port replaces (the live capture rate moved, so one is made at the new rate) is
  FREED only through the port's retire path (#176): the audio thread brackets every handle use with its
  seq counter, the swapper frees after an even read past the swap, after a barrier on the lock that
  every platform-thread call into the handle (settings, mute, hold, stats) holds. Never free a handle
  any other way, never call into it outside the bracket or the lock. A create that races a settings,
  mute or hold change hands the newest to the new handle after publishing it. The C++ plugin deletes
  the processor only once `CreateRunning()` (live create THREADS, each one's decrement its last touch)
  reads false: a flag cleared under the create lock let the delete free that lock under the thread.
  Android binds `VoiceBridge` only when all nine natives resolve at load (`VoiceBridge.probe`), never an
  UnsatisfiedLinkError on the audio thread. `run_native_tests.sh voice-glue` (+ `voice-glue-darwin`),
  `voice-swap` (TSan + ASan), `voice-swap-darwin`, `voice-abi` (the real binding vs a passthrough stub
  with the real contract, wrong ABI, missing symbol), `voice-abi-real` (`HOLLOW_CORE_LIB=<real lib>`),
  `input-gate(-darwin)`; a mode that cannot run here prints SKIPPED, never a pass
  (`HOLLOW_NATIVE_REQUIRE_ALL=1` fails it); Android `CaptureGainProcessorGlueTest`,
  `CaptureGainProcessorVoiceTest`, `CaptureGainProcessorInputGateTest`.
- Mic re-captures (noise suppression flip, device switch, AI-NS fallback) run ONE AT A TIME
  (`_micSwapLock`, both services): interleaved, each found the old sender and a leg kept two
  live mic senders, heard twice by the peer. The lock frees after `micSwapBound` (20 s) whatever
  a native step does, and every re-offer step is bounded (`nativeStepBound`, 10 s): the #176
  Windows soak froze inside a re-offer and no re-capture, engine change or slider ran again.
  Never take the lock without that bound, never await a native step in it unbounded.
- A bound that fires must not leave the leg as it stands (`_offerStep`, both services): a
  re-offer step past 10 s throws, and when it lands later an unsent local offer is rolled back
  (as the lower id it would win every glare and neither end would offer again) and the leg
  offers again (1:1: `onMicResent`); a step still silent after a second bound rebuilds the leg
  (VC `_forcedRebuild`, 1:1 `onMediaRebuildWanted`). Each re-capture takes a sequence number;
  one that answers after the lock bound freed the lock checks it after the capture and after
  every native step of its swap, and gives way (releases its mic, takes its sender back off)
  once a newer one began. `vc_mic_swap_late_step_test`.
- A swap retires its old section and STOPS it only at the leg's next offer, on a settled leg
  (stable, no remote description being applied), with no await between the direction read and
  the stop, and only while only we send on it (`mic_swap.dart`, `stopRetiredSections`): the
  PEER's addTrack reuses its mirror of that section (libwebrtc takes the first sender of that
  kind that never sent), so deciding earlier, or across awaits, kills the peer's new voice. A
  section the peer still sends on stays retired and is judged again at later offers (the peer
  has sent on it, so it never reuses it; once both ends retired it, nobody else stops it).
  Without the stop every re-capture added a transceiver on both ends. The CAMERA follows the
  same rule (#176 round 3): camera off and a camera device switch retire the video sender
  (VC `_removeVideoSendersFromPeers`/`_swapVideoSendersTo`, 1:1
  `_takeCameraOff`); before, every camera on/off added a video
  section to both ends for good. After every remote description the leg checks our live mic
  and camera still ride a live section (else re-add + re-offer, `_healLostSection`/
  `_healLostTrack`, the camera's behind the camera lock; a VC camera waiting in `_pendingCameraReneg` is left to that), and a peer
  offer that still sends on a section we stopped arms a 4 s watch that rebuilds the leg unless
  the peer offers again (a 0.14.x peer never heals itself). Heals and those rebuilds are spaced
  by `RebuildBackoff`, and a forced rebuild that a rebuild under way would refuse waits out its
  window without spending a slot. The unit fakes model libwebrtc's reuse per media kind and the
  rollback of a local offer's mids (`test/helpers/fake_jsep.dart`): test any new sender swap on
  them, two ends at once. Speaking polls iterate a snapshot, are single flight and time out
  after 3 s. `vc_mic_section_reuse_test`, `voice_mic_section_test`, `vc_camera_section_test`,
  `vc_mic_swap_*`, `voice_mic_swap_serial_test`, `vc_poll_levels_test`.
- Desktop native names a stopped transceiver direction "stopped" (it sent "stoped" and every
  `getTransceivers()` on a leg holding one threw a null check) and stops one with the standard
  stop (`StopStandard`, the section goes at the next negotiation); the legacy `StopInternal`
  tore the send channel down at once under the frame cryptor still bound to it. A stopped
  section is skipped by the codec narrowing: `RTCRtpTransceiverNative.stoped` is true for a
  listed transceiver native reports stopped (it was only that Dart object's own `stop()`, so
  every listed one read false). `test/vc_mic_swap_wedge_test.dart`.
- A peer description over 64 media sections, or 32 not rejected, never reaches a peer
  connection (HOL-SEC-274). Rejected = port 0 without a bundle-only attribute in libwebrtc's
  sense (`HasAttribute`: `a=bundle-only` then end of line, `:` or a space), the same matcher in
  Rust and Dart, pinned by `test/sdp_section_vectors.json` which both read. The node refuses it
  on every SDP arm (`node/sdp_gate.rs`) and hands
  a voice leg or DM call `sdp_over_cap`, Dart checks again before every remote description
  (`sdp_sections.dart`), and the leg is rebuilt, spaced, never dropped silent: a 0.14.x peer
  grows a section per re-capture. A new lane that applies a peer SDP asks both. Wiki
  `security_write_gates` section 86.
- Call audio: the Android mic survives backgrounding ONLY via a foreground service whose
  type includes `microphone` (`phoneCall` alone is silenced, #154 spike), started while the app
  is in front (Android 12+ refuses it from the background). Since #154 that is the app's
  `HollowCallService`, held from a call's ring-out or the OS call session's `begin` to its
  `end` (Telecom or not; the mic type at start when RECORD_AUDIO is granted, else added on the
  next `onResume`, never from the background); the fork's `CallForegroundService` stands down
  while `appOwnsCallService` is set (by the bridge's `available`) and is the only one without
  the Dart OS call service. Never remove either. AudioSwitch (MODE_IN_COMMUNICATION, focus) and
  the fork's FGS live while `CallAudioHolders` holds anything, released 4 s after the last
  holder goes: each gUM mic track, each peer connection that received an audio track, and
  Dart's `CallAudioHold` keys, which carry the gaps tracks leave (a media restart drops every
  track until the peer's new offer; a call answered inside a room has none between the room's
  leave and the offer). `dm-call` is held from `startCall`/`acceptCall` (before the room's
  leave) to `_cleanup()`; `voice-channel` sits on both `RealtimeSessionFlag` edges of a voice session;
  every hold asks for the fork's FGS again. Call mode follows REAL audio only: a mic track or an
  audio connection activates it (`CallAudioHolders.activates`), and 4 s after the last one goes it
  ends even while an app key still holds the service (`endCallModeOnly`), so a ringing call stays
  out of call mode. Telecom is the only owner of an answered DM call: `takeAudioForTelecom` steps
  a live AudioSwitch down, an activating hold under Telecom only remembers the start
  (`wantsActive`), a fallback starts AudioSwitch only for real audio, and the idle release
  forgets it. `start()`/`stop()` cancel only each other, never every handler message (that deleted
  the idle checks and left call mode on). NEVER tie call audio to "no peer
  connections left": data-channel lanes outlive every call, and the shipped rule kept a lying
  "Ongoing call" FGS and call mode up after every call, so `HollowSfx` played cues as call
  signalling (#154). ONE audio manager per process; an engine's detach gives back only its own
  holds (an FCM wake's engine attaches mid-call). A new path that captures or receives call
  audio holds; one that ends it releases. `call_audio_hold_test`, the fork's
  `CallAudioHoldersTest`/`CallAudioWiringTest`. Adaptive capture respects
  `setCaptureMuted` + `setCaptureServoHold`; voice-QUALITY bugs only count from a REMOTE
  peer. `feedback_capture_servo_mute_freeze`, wiki `os_calls`.
- macOS call audio runs on WebRTC-SDK's STOCK CoreAudio module (`AudioDeviceMac`, pod
  binary, no patch possible), and two of its rules bite. (1) It refuses a device's stream
  format change whenever the channel count differs from its recording channels (1), so for
  every stereo output it keeps converting for the old rate: AirPods whose mic opens flip to
  HFP (24 kHz) and the call plays at half speed, an octave down (`Changing channels not
  supported (mChannelsPerFrame = 2)`, `[PLAY: ...] rate: 24000, rate diff: 50%`).
  `MacAdmFormatWatch` (`macos/flutter_webrtc/Sources/flutter_webrtc/MacAdmDevices.m`, started with the factory) listens to
  the device the module plays on (its pick, else the system default) for rate and output
  format changes, waits 300 ms for the burst to settle, and restarts playout
  (stop, init, start) when the format moved. The baseline is re-read ONLY when the watched
  device changes (a same-device re-pick, which Dart and `applyPicksOn:` make at every call
  start and connection, swallowed the pending restart); a restart counts only once playout runs
  again, else it is retried (4 tries, 1 s apart, then at the next change) and logged at Error.
  CoreAudio's listener blocks only forward; every module call (restarts, picks,
  `applyPicksLaterOn:`) runs on ONE serial queue (`MacAdmDevices.queue`), never the Flutter
  platform thread (a stop waits up to 2 s for the device). A mono INPUT the module follows itself; a stereo
  mic changing rate (C920) is not covered yet. (2) It names devices "default" or by decimal
  AudioDeviceID (Dart sends the CoreAudio UID from `MacAudioDevices`), refuses
  `SetRecordingDevice`/`SetPlayoutDevice` while that side is initialized, lists nothing and
  takes no device until a peer connection exists (m144; WebRTC-SDK 150.7871.10 lists devices at
  once, `adm-device-darwin` covers both), and goes back to "default" when the last
  one closes. So every pick goes through `MacAdmDevices pickInput/pickOutput` (UID mapping,
  stop/set/init/start of a running side, the pick remembered) and the plugin re-applies it
  after each `createPeerConnection` (`applyPicksLaterOn:`); never the raw `setInputDevice:`. A
  device that will not run moves the side BACK to the previous device and answers NO (Dart
  keeps the old mic). Hollow's mute is a track flag, but the voice engine stops the module's
  recording when every send stream is muted (`MuteStream: ADM:1`, `StopRecording`), so a
  `[REC ...]` window that spans a mute reads short in `hollow_debug.log`; that is no rate bug.
  The refusal needs the module in MONO recording (a one-channel mic initialized, as AirPods in
  HFP are; with a stereo mic such as the C920 it follows the change itself), so
  `run_native_tests.sh adm-rate-darwin` initializes recording on a one-channel mic (never
  started: nothing is captured, no permission), plays on the "Odyssey G40B" monitor output and
  moves it 48000 -> 32000 -> 48000 Hz (playout pull per second: 0.664 without the restart,
  1.0 with it; skips without that monitor, puts it back at 48000 Hz on every exit),
  `adm-device-darwin`, `gum-source-darwin`; `test/mac_adm_device_guard_test.dart`.
- Audio-track ops (`setEnabled`/`setVolume`/dispose) are blocking signaling-thread hops:
  ONLY via `runAudioTrackOp`/`HollowRunAudioTrackOp`/`HollowAudioOpQueue`; the FRB TRACE
  loggers are capped at Warn, NEVER remove the cap. `feedback_android_audio_track_proxy_ui_freeze`,
  `feedback_frb_trace_logger_cap`.
- A connected headset ALWAYS beats the loudspeaker (mobile): "speaker on" =
  `AudioRoutes.preferLoudRoute()`, NEVER a raw `.speaker` override (it outranks
  headphones and moves capture to the built-in mic); check availableInputs.
  `feedback_mobile_call_audio_route`.
- `record` on Windows: NEVER `AudioRecorder.dispose()`. record_windows 1.0.7 deletes a Recorder
  Media Foundation still references (async source-reader callback), and an RTWorkQ worker later
  frees it: OLEAUT32 0xc0000005 at +0x9c709, timed by a PeerConnection start (6/28 loops).
  Every recorder comes from `pluginRecorders` (`mic_level_capture.dart`, stopped and kept on
  Windows); `so_crash_guard_test` scans for a stray `AudioRecorder()` or `dispose(`. Wiki
  `stream_overlay`, `project_stream_overlay`.
- Every path that opens the mic (DM call start/accept, `_captureLocalAudio`, voice channel/meeting
  `startAudio`, voice notes, the mic test) awaits `overlayMic.yieldToCall(hold)` first and
  releases the hold when it ends; the yield is bounded (2.5 s, then the call goes ahead). A new
  mic-opening path adds both. Wiki `stream_overlay`.
- Alone in a voice channel libwebrtc records NOTHING (no send stream) and the meter FREEZES at
  its last value when the last peer leaves: `AloneMeterKeeper` runs a local loopback PC pair
  (zero ICE, receiver volume 0) only while UNMUTED and no leg carries our mic; the detector
  treats an unchanged reading as frozen. A joiner awaits its own mic (`_awaitLocalAudio`, 5 s)
  before answering an offer, else that leg has no audio sender. Muting with peers present keeps
  the track (disabled) and Windows releases the device ~3 s later on its own.
- The meter loopback's received copy would carry our MIC's track id (libwebrtc names a received
  track after the sender's), and native `setVolume` resolved local tracks first, so volume 0 hit
  the mic and people heard themselves (#97, 0.12.1): the receiver reads a renamed id
  (`meterReceiverSdp`), volume waits for `onTrack`, any doubt closes the pair. NEVER call into a
  PeerConnection from the native `MediaTrackForId` (it walks every observer; a closed PC crashes).
  `feedback_remote_track_volume_not_found`.
- A received voice's volume is set ONLY by (connection, receiver) via `setRemoteReceiverVolume` /
  `Helper.setReceiverVolume`, NEVER by track id: any peer writes its own track id (HOL-SEC-190).
  Native looks only among that connection's receivers (Android: the transceivers `onTrack` stored
  by mid; a `getReceivers()`/`getTransceivers()` list is DISPOSED by the next such call, so never
  hand one to the audio op queue), nothing matched = error, never a local track. Slider and deafen
  cover every audio receiver of a leg; a receiver opened later takes the wanted volume in onTrack.
  `remote_receiver_volume_test` guards all three native lookups.
- EVERY description of a voice leg (local, remote, rollback) and every volume goes through its
  `RemoteAudioGuard` (HOL-SEC-313): sound under a sender id the peer's description does not name plays
  at the connection's default, full volume and undecrypted, so each audio section is silenced BEFORE
  its sender is named and never raised without one. Never a bare `pc.setRemoteDescription`,
  `pc.setLocalDescription`, `setRemoteReceiverVolume` or `pc.onTrack =` on such a leg (source guard),
  never a volume above 0 for an unnamed section (the redirect hands its volume back too), never
  `setVolume(0)` where the zero must have landed (`silenceReceivers` answers then), and never only
  strip the `a=ssrc` lines (deafen works, the decryptor can miss the stream), and never match a received
  voice by the track id in the peer's SDP (the guard gives each section its own; `withOurTrackIds`). A new lane that receives
  audio takes a guard too. Wiki `services_voice_webrtc` "The audio guard",
  `test/remote_audio_guard_test.dart`.
- A received voice plays only while a decryptor sits on its receiver: sealed sound without one is loud
  noise. Bind, drop and remake decryptors ONLY through `FrameCryptorService` (it tells the guard before
  and after), never keep "is it open" in a flag of your own, and never pick a section because it is the
  newest: `RemoteAudioGuard.voiceToOpen`. A new way to fail must reach `onUnopened`, or an honest voice
  stays silent for good. `test/voice_opens_test.dart`, `test/sframe_voice_section_test.dart`.
- The Windows entire-screen share's voice redirect names each voice by (connection, receiver)
  with its wanted volume (`startVoiceRedirect` in both services, `Helper.voiceRedirectStart`
  takes receivers), NEVER a track id or `MediaTrackForId` (HOL-SEC-191). Its sink taps PCM
  BEFORE the track volume, so the redirect applies the volume itself; `setVolume` on a
  redirected receiver moves only the redirect and keeps hollow.exe's copy at 0; stop restores
  the wanted volume and the services re-apply it (never 1.0). A voice arriving while it ARMS is
  held (`VoiceRedirectArm`) and sent once the child is up. A dead render child is NEVER respawned
  mid-share (the capturer excludes only its pid): voices stay silent in-process until Stop; a
  voice over the per-connection (16) or global (256) tap cap stays silent too, never playing.
  `remote_receiver_volume_test` guards `voice_redirect_resolves_only_named_receivers`,
  `a render child lost mid-share is never replaced or restarted over`.

## Linux audio and calls

- Linux calls (#72): the LAST PeerConnection kills libwebrtc's audio device module (Pulse
  never records), so `flutter_webrtc_base.cc` holds an ANCHOR PC for the process
  lifetime, NEVER remove it; the ENGINE fix = `hollow-pulse-reinit.patch`, harness
  `third_party/libwebrtc/adm_probe/`. libwebrtc logs = stderr from the engine's first start
  (`EnsureWebRTCInitialized`, `HOLLOW_WEBRTC_LOG`) until `WebRtcNativeLog` installs the Dart
  forwarder, which REPLACES it (the wrapper keeps one sink; `setLogSeverity` answers Dart,
  `run_native_tests.sh data-channels` case `logsink`). fvp on Linux = SOFTWARE decoders only
  (`registerVideoBackend()`, mdk hw decode segfaults). `project_linux_call_audio_adm_init`,
  `feedback_linux_fvp_hw_decoder_segfault`.
- Linux audio capture NEVER via `record` (needs `parecord`, absent on PipeWire): the mic
  test = WebRTC loopback, voice messages = `LinuxPulseCapture` (libpulse ffi).
  `feedback_linux_mic_parecord`.
- The Linux sound helper plays `0x03` under `application.id` `com.anonlisten.hollow.share_sound`
  (`audio_player_linux.cpp`). PipeWire and PulseAudio store volume, mute and output per
  application id, else per name; without an id it took what the app's own sounds, also "Hollow",
  had stored, half volume, so `0x03` played 6 dB below the track. The NAME stays "Hollow": the
  entire-screen capture leaves out streams of that name.
- Linux audio enumeration: the libwebrtc ADM sees 0 devices on pipewire-pulse, so a
  libpulse shim (`hollowLinuxAudioDevices`) lists them. A distorted mic = HARDWARE first
  (`amixer sget Capture`). `feedback_linux_audio_libpulse_enum_shim`,
  `feedback_linux_agc_clipping_distortion`.
- Linux call stability: every WebRTC teardown fully awaited with ownership flags (no
  shared-stream double-free); open V4L2 ONCE per call, toggle via `track.enabled` (never
  stop/dispose mid-call). `feedback_linux_thread_leak_heap_corruption`.
- Desktop video textures (#166, HOL-SEC-239): the engine copies a texture's pixels on the
  RASTER thread holding no reference, frames arrive on WebRTC threads, Dart disposes on the
  platform thread. So `VideoRendererDispose` takes the renderer out of `renderers_` AT ONCE on
  the platform thread (a second dispose finds nothing), drops its frame (`ReleaseFrame`), and
  hands its last reference to `UnregisterTexture(id, callback)`, whose callback POSTS the
  release to the platform task runner: Windows runs that callback on the raster thread, the
  Linux wrapper (`linux/flutter/`, the only TextureRegistrar Linux has, its table
  mutex-guarded) from the main loop 2 s after unregistering. 2 s is a margin over a copy of
  milliseconds, not a guarantee (a stalled GPU). Never free a renderer's pixels, touch
  `renderers_` or drop the last reference anywhere else, never replace `pixel_buffer_`
  (made once). `EventChannelState` is locked; while listen hands over the queued events a
  newer one joins the queue (`draining`), else it reaches Dart first. Both task runners run a
  task WITHOUT their queue lock (a task that waits on a thread posting a task deadlocked the
  platform thread); on Linux a task posted from inside a task runs after it.
  `packages/flutter_webrtc/linux/test/run_native_tests.sh` (26 modes: 10 registrar modes under
  TSan + ASan, any host with GLib, plus `ice-servers`, `data-channels`, `share-pick`, `share-target-linux`, `voice-swap`, `voice-swap-darwin`, `voice-abi`, `voice-abi-real`, `rec-audio-darwin`, `rec-call-tap-darwin`, `adm-rate-darwin`, `adm-device-darwin`, `gum-source-darwin`, `share-windows-darwin`, `broadcast-parser-darwin`, `broadcast-math-darwin`, `broadcast-socket-darwin`, `broadcast-log-darwin`, `log-sink-severity-darwin` and `event-race-darwin` (macOS), clang++ unless CXX says otherwise) compiles the real renderer manager, event channel, Linux registrar and task
  runner against a fake engine, incl. a Windows-style registrar (`winrenderer`).
- The DARWIN plugin (Mac + iPhone) shares each connection's state between WebRTC's SIGNALING
  thread (every delegate callback) and the MAIN thread (every Dart call). Until 0.15.2 nothing
  guarded it and the heap corrupted: the Dec 13 Mac abort in Flutter's `EmbedderTaskRunner::PostTask`
  (a pending task found with an empty closure) matches a glare teardown. Crash reports of this kind
  name innocent code (Flutter, libdispatch, WebRTC). Rules:
  - A data channel must NEVER be freed inside one of its own callbacks. WebRTC (m144
    `pc/sctp_data_channel.cc`, `ObserverAdapter::CachedGetters`) writes a null to the channel's
    adapter as every callback returns, and the adapter dies with the channel's last reference; the
    field sits where Flutter's pending task keeps its closure. The m144 SDK's callback held the
    channel strongly even with a nil delegate (WebRTC-SDK 150.7871.10, #356, registers the native
    observer only while a delegate is set and holds the channel weakly; the retire path stays and
    `event-race-darwin` passes on .10), so clearing the delegate is not enough: a channel
    Dart closes stays in `closingDataChannels` until WebRTC says "closed", then one wait for the
    signaling thread, then it goes (`retireDataChannel`). Connection close lets go of the rest only
    AFTER `[close]`: it runs on the signaling thread and ends every channel callback, so it needs no
    further wait. Main thread only.
  - Bounds: closing channels hold their stream ids (1024 at most); a connection already holding 16
    (`kHollowMaxDataChannels`, ours included) refuses its peer's next one, since each is kept until
    the connection closes and a peer can open and close them without end. Hollow uses one. Every
    port keeps the same 16 and Dart never hears of a refused channel: Android
    (`PeerConnectionObserver.MAX_DATA_CHANNELS`, checked and mapped under the map's lock in
    `onDataChannel`, the refused one closed and disposed with no observer ever registered;
    `DataChannelCapTest`), Windows and Linux (`kMaxDataChannelsPerConnection`, below).
  - Android lets go of a connection's channels at `PeerConnectionObserver.dispose()` ONLY, after
    `peerConnection.close()` (no callback runs after it): per channel the handler, then
    `unregisterObserver()`, then `dispose()` (`DataChannelObserver.release`; unregister first, so
    no callback holds the last reference). `dataChannelClose` only removes the handler (Dart has
    cancelled) and keeps the channel, since WebRTC still calls it while it closes. Every
    `DataChannelObserver` event hops to the main thread before it touches the sink or queue, like
    darwin's `sendEvent`. Until Dec 18, 2026 none of this was freed and the queue was written on
    the signaling thread. `DataChannelReleaseTest`, `DataChannelEventThreadTest`.
  - `peerConnectionClose` keeps the event channels of the connection and of every channel Dart
    did not close; `peerConnectionDispose` (after Dart's cancel) removes their handlers. A handler
    left registered holds its connection and all it holds until the app quits, and removing it at
    close would make Dart's later cancel a MissingPluginException.
  - A data channel's event sink and queue are touched on the main thread ONLY (`sendEvent` hops,
    `listen` hands the queue over in place, never posted, or a newer event overtakes it). Every sink
    or callback block another thread reads is ATOMIC and set through its property, never its ivar
    (peer connection, frame cryptor, plugin, share audio, platform view, ScreenCaptureKit capturers,
    audio sink); the video renderer reads its own on the main thread.
  - `dataChannels`, `remoteTracks`, `remoteStreams`, `localTracks` are `HollowLockedDictionary` (a
    bulk NSDictionary method it does not override is unsafe; objects are released outside its lock,
    since a WebRTC dealloc waits for the signaling thread).
  - Every method call answers Dart, errors too.
  - Proof: `run_native_tests.sh event-race-darwin` (`CLASSES_DIR` = another copy, `WEBRTC_FW` = a
    WebRTC.framework, else the one in build/macos). It counts channels freed inside a callback, which is exact where a
    crash is luck; `DYLD_INSERT_LIBRARIES=/usr/lib/libgmalloc.dylib <test> open` shows the write.

## Screen share

- Screen capture: native (WGC/SCK); desktop share audio = the out-of-process
  `screen_audio_capturer` over `0x03`; SCK audio-only needs an ignored `.screen` output.
- Only a call or room voice leg receives sound (R-ME-20). libwebrtc plays any audio a connection
  receives, no Dart or `onTrack` involved, past deafen and every slider, and a bare `createOffer()`
  ASKS for it: the plugin's defaults add `recvonly` audio and video sections for the connection's
  life. Share legs and general data legs make every description through `SilentLeg`
  (`silent_leg.dart`, source-guarded): never call `createOffer`/`createAnswer` there directly, and a
  new kind of connection that is not a voice leg uses it too. Never mute a receiver instead: its
  volume covers only the SSRC the peer's SDP names, sound under another one plays at full level. Our own offer on
  either leg takes nothing back, picture included (`sendonly`); only an ANSWER differs between the
  two: a share's keeps the sharer's video. Peers up to 0.15.2 list empty
  `recvonly` sections in every offer: answer them `inactive`, never refuse the offer for them. The one
  audio a share leg opens is the watched share's own sound, on the one mid its caller judged
  (`createAnswer(hears:)`, next rule).
  `test/silent_leg_test.dart` (`FakeJsepPc.modelOfferToReceive` models the constraints).
- The capturer and its render children end with Hollow: a stop is 'Q' on stdin, and a
  stdin whose writer is gone ends them too (render modes read EOF; the Windows pipe loop
  takes a failed `PeekNamedPipe` with BROKEN_PIPE, NO_DATA or PIPE_NOT_CONNECTED as EOF,
  `StdinPeerGone`). Before #214 that peek failure was ignored, so a Hollow killed or
  crashed mid-share left the capture running until reboot (since 0.4). A new helper mode
  needs the same exit; prove it by killing the helper's parent, never only by a 'Q'.
- A share's sound has TWO ways to a viewer, and the ANSWER of its leg says which (R-ME-02): a sealed
  audio section the viewer accepted = the track; no section, or one it left `inactive` = `0x03`.
  Both ends read that one fact (`ScreenShareService.carriesSound` / `hearsSound`), so nobody hears it
  twice or not at all: never decide it from the capability flag, a timer or "packets arrived".
  `audio_track` in a watch is a hint (Windows + Linux say it, `ShareSoundSupport`); an older node
  drops the key, an older viewer never says it, and both then get exactly the 0.15.2 offer.
  Forwarder ingests and their viewers never carry the section. `test/share_sound_room_test.dart`,
  `share_sound_call_test.dart` (two real ends, a mixed share included).
- A room viewer changes way with its supplier. A sharer keeps ONE direct leg (`maxDirectShareCopies`):
  a second viewer moves the first onto its own engine when that one carries shares (the default), and
  then BOTH hear `0x03`; `_handBackDirect` offers the section again. So the track is for DM calls and
  a room's only direct viewer. Group "a viewer whose picture changes its supplier" (room test).
- The viewer opens the section only with ALL of: a direct leg from the sharer itself, the offer's
  `seals=` naming `screen_audio`, a key of ours, exactly one audio section that sends. The leg then
  runs under a `RemoteAudioGuard` and every end of a watch starts with `hushSound()` (`close()` does
  it itself): the silence lands, THEN the decryptor goes, THEN the connection. A guard hushed that way
  gives up its cryptor name, so a re-watch may take it while the old leg still closes.
- `ShareSound` (`share_sound.dart`) = our side's track with its helper, over the fork's
  `ShareAudioTrack`. Rooms: one per share session. DM: one per LEG, because an unwatch disarms the
  voice redirect and the capture must end before that. Never put it in a capture stream, never
  `stop()` the track; a source change is `stop()`, then the redirect, then `play(new)`; legs close
  first, `dispose()` last. A helper that quits by itself (`shareAudioEnded`) is started once more if
  it had run 10 s, else `onLost`: the legs are offered again WITHOUT the section, which is what moves
  their viewers to `0x03`. A room's `0x03` capture runs beside the track for the whole share.
- The track must NEVER lack frames (`ShareFeed`, `hollow_share_feed.cc`, between helper and source):
  WebRTC reckons the age of a sound by COUNTING samples, so a 0.4 s gap (a source change, a helper
  restart) stopped the sound's clock and put sound and picture up to 0.4 s apart for about two
  minutes. It hands on silence at wall-clock pace while no helper delivers, or a running one stalls
  200 ms. For 1 s after a helper joins, a frame whose time went out as silence is dropped; after that
  the helper's own clock counts and nothing is added or dropped for drift. `sharepace` and `Feeds`.
- DM share offers race: a watch, a give-up and a source change each reach `_sendDmScreenOffer`, which
  WAITS for the old leg's close. It asks for the slot and `_dmShareWanted` again after that wait, and
  compares the shown capture and the sound's `capture` with the current ones right before the offer
  leaves; a source change leaves a leg still in build alone (`_dmLegInBuild`). Until Dec 24, 2026 a
  second offer in that wait left a leg open after Stop sharing; on Windows and Linux a capture runs as
  long as any sender holds its track. A room opens its one sound at a time (`_startShareSound`) and
  stops the old source's sound BEFORE the legs move.
- The voice redirect goes through `_releaseDmRedirect` in a DM call (only the hang-up and a failed
  start disarm it directly): not while a capture of the whole computer runs, starts or stops
  (`_dmCapturing`). A skipped ask is not remembered, so whoever ends such a step asks again. The share
  we WATCH is closed by `_closeWatchedLeg`, which is no such step. The offer loop asks too: a source
  picked while the redirect armed or an old leg closed left it armed until Dec 25, 2026. Test helper
  `expectVoicesKeptOut`.
- `screen_watch{want:false}` leaves BEFORE the viewer's leg closes (`stopWatchingRemoteScreenShare`,
  `stopWatchingScreenShare`): behind the close it could land after the next Watch and take it back.
  A watch that comes while the DM sharer stops is not kept for its next share.
- Sound that does not decrypt never spends a re-watch: `_dropShareTrack` watches once more with
  `audio_track: false`, for the rest of that share, so it comes over `0x03` instead of ending silent.
- While the Windows redirect is armed, a watched share's sound track joins it (`_redirectHeardSound`,
  both providers): it plays in hollow.exe, which our entire-screen capture takes. The old `0x03`
  renderer is its own process and is still captured.
- The helper behind the track is a `HelperPipe`: marked 10 ms frames (`share_pcm_frame.h`, shared by
  the exe and the plugin; a stray or lost byte costs one frame, bare samples would turn to noise)
  from `--mode pipe --out pcm`. A capture that cannot be 48 kHz stereo ENDS the helper, never sends
  silence. Its stderr reaches hollow_debug.log as `[SHARE-SOUND-EXE]`. Every
  native child process on Windows is made by `SpawnHelper` (`windows/hollow_spawn.h`, a handle list):
  a plain `bInheritHandles=TRUE` hands it every open pipe end, and another helper's end of file
  never comes. On Linux it is forked from the reader thread, which lives as long as the helper
  (`PR_SET_PDEATHSIG` fires when the forking THREAD ends), and its exit is read off a pidfd: Dart's
  process code reaps any child of ours, so our `waitpid` can find nothing. `run_native_tests.sh
  share-audio`, `windows/test/helper_pipe_test.cmd`.
- `createPeerConnection(config, {..., 'hollowShare': true})` marks a share connection (every share leg,
  `_newPeerConnection`; read on Windows and Linux): each received audio track is at volume 0 before
  Dart hears of it, again whenever it comes back, until Dart raises that receiver. A second layer
  only: it covers just the sender id the SDP names. Passing constraints replaces the
  plugin's defaults, so pass those too.
- `createOffer()` without constraints ASKS TO RECEIVE audio and video: it adds a `recvonly` audio
  section beside a send-only one, for good (the transceiver stays), and even a video-only share leg
  offers one, which the far end can answer with sound that the engine plays. A send-only leg offers
  with `{'mandatory': {}, 'optional': []}`.
- SCK SOUND only through the share-audio capturer's filter (`initWithDisplay:excludingApplications:@[]
  exceptingWindows:@[]`, type 1, the system-wide tap); a filter that EXCEPTS windows
  (`excludingWindows:`) gets the tap but exact zeros for those windows' apps (Dec 3, NEW3). An
  app-list (`includingApplications:`, type 2) or window (`initWithDesktopIndependentWindow:`,
  type 3) filter is tapped per process, which macOS 26 refuses ("Failed to create audio tap").
  And on macOS 26 NO tap ever hears Hollow or its helpers (`excludedCallingClientAudio`,
  `excludesCurrentProcessAudio=NO` notwithstanding): a recording takes the call from WebRTC's
  playout (`AudioManager.renderPreProcessingAdapter`) and, on 26+ only, a watched share by
  decoding its packets, in-process; before 26 the tap (`excludesCurrentProcessAudio`, per
  PROCESS) still hears the render helper, so decoding there would record the share twice
  (wiki `services_recording_annotation`, `run_native_tests.sh rec-audio-darwin
  rec-call-tap-darwin`). Never call into a mixer lock from WebRTC's render thread without
  `trylock`. Never wait in an SCK completion for another SCK
  completion: they share a queue (the recorder's 5 s start).
  `project_screen_capture`.
- NOTHING that runs during a call opens an audio device of its own on macOS (a recorder, a
  meter, a test): opening a Bluetooth headset's mic flips it to HFP (24 kHz); WebRTC's stock
  `AudioDeviceMac` kept pulling playout at the old rate (half speed, an octave down), and even
  with `MacAdmFormatWatch` restarting playout (Audio) the flip cuts the call's sound for a
  moment and drops headset playback to call quality. Take sound from WebRTC's own paths
  (`AudioManager` capture/render adapters). Dec 3, mac-rec NEW4.
- Windows/Linux share VIDEO = the wrapper's `RTCDesktopCapturerImpl` (the plugin's WGC
  `NativeScreenCapturer` is gated off, not even compiled): a frame is read ONLY by its own
  size and `stride()`, never a window rect, and leaves at the share's ONE output size (first
  real frame), letterboxed (#165, `BUILDING.md` item 5). A change there means a DLL rebuild on
  the PC's warm tree and a `.so` rebuild on the VM; the patch file moves with both.
- That capturer's loop paces by absolute slots (#201, `BUILDING.md` item 10): "capture, then wait
  1000/fps ms" ran at the process's TIMER RESOLUTION (a 60 fps share about 32 fps at Windows'
  15.6 ms, near 55 once anything held 1 ms, a 30 fps share about 21), so the rate swung with other
  software. Slots are read from `hollow::PaceNowUs` (steady_clock = QPC), NEVER
  `webrtc::TimeMicros` (timeGetTime on Windows: whole ticks, 15.6 ms on a quiet machine, gap sd
  ~6 ms at 60 fps). Windows waits on a high-resolution waitable timer at EVERY rate, held only
  while the capture runs, woken by Stop and the destructor; `timeBeginPeriod(1)` (above 30 fps)
  only where that timer cannot be made or fails mid-share, one release per take on every end;
  never a fixed-delay re-post again. `pace_probe` (fake capturer, both resolutions, clock grain,
  Stop latency, timer failure); `pace_probe_coarse` = the stepped-clock RED. A 30 fps share
  ENCODES 27-29 of its 30 captured frames (0.15.1's ~32 fps "60" lost 1 too): NOT the encoding's
  `maxFramerate` (a cap of 38 changed nothing, Dec 14); the dropper is still unidentified.
- Windows window AND screen shares run on Windows.Graphics.Capture (`BUILDING.md` item 13; 0.16): it
  reads a covered or background window without raising it (`noFocus`), so a window share no
  longer needs Hollow in front. `noFocus` holds only while WGC captures: the wrapper raises the
  window whenever it builds any other window capturer (`HOLLOW_SHARE_CAPTURER=legacy`, and
  Windows before 1903 or a COM failure, where WGC falls back; `capture_probe focus`), and that
  legacy capturer starts only if it can raise the window (`FocusOnSelectedSource`), i.e. Hollow
  is the foreground process, else getDisplayMedia throws `desktop capture failed to start!`.
  A closed shared window ends a WGC share only because the capture loop checks `IsWindow` on
  the source each turn and fails it `ERROR_PERMANENT`: WGC itself never fails a window that is
  gone (its item's `Closed` event never reaches the capture thread, even pumped) and keeps
  handing out the last frame, so the share froze for good (item 13, `capture_probe
  window-close`, desktop session only: over ssh WGC is unavailable and every `wgc-` probe mode
  quietly runs the legacy capturer). An unplugged screen on WGC is unproven (P2). SCREEN shares moved off DXGI duplication too (Vitalik, Dec 20: a steady 60 beats idle CPU): measured Dec 20
  (PC, 1080p panel at 144 Hz, iGPU), DXGI holds 60 fps idle but ~41 under a 1080p60 video
  (CaptureFrame 20.8 ms median, past the 16.7 ms slot), WGC holds 60 under the same load
  (9.4 ms) yet costs ~20% more of the sharer's process CPU at idle (145% vs 119% of one core;
  likely WGC delivering every 144 Hz frame; MinUpdateInterval may trim it)
  (`DesktopCaptureSupport.wgcWindowShares`/`wgcScreenShares`, the `hollowCapture` video
  constraint the plugin turns into `RTCDesktopCapturerOptions`; `HOLLOW_SHARE_CAPTURER` =
  legacy, wgc-window, wgc-screen or wgc overrides both for a measurement). WGC draws Windows'
  capture border around what is shared; Hollow never asks for borderless (that check can wait
  5 s on the calling thread). A share's capture thread logs `Hollow capture timing:` every 10 s
  (late, capture, convert, deliver ms median/p90, item 14): read it before guessing where a
  share's frame rate goes. A start that throws is
  logged (`Share capture did not open`, `Failed to start screen share`) and reaches the caller,
  which toasts "Couldn't share your screen", voice room AND DM call; never a quiet return.
- Source listing runs on the PLATFORM thread (= the Flutter UI thread on Windows) and waits
  behind the media list's queued thumbnails (each a full-size capture + JPEG). Only a full
  listing (`getDesktopSources`, the picker's first load) captures every thumbnail; the
  picker's refresh and a share start/switch re-list (`updateDesktopSources`, no thumbnails),
  and the next refresh starts only after the last one ended. A thumbnail round per 3 s tick
  while a share captured froze the app for minutes (#172, fleet stacks in `i-media` HANDOFF).
- The macOS picker offers only real windows: WebRTC keeps any on-screen layer-0 window, so an
  untitled 66x20 helper window Brave put up when a share started listed as a purple "Window"
  that vanished and could not be shared (Dec 4; Electron apps keep one up for good).
  `MacShareableWindows` (`macos/flutter_webrtc/Sources/flutter_webrtc/`) drops a window that is gone, not at layer 0, under
  100x50 points, owned by no app (WindowServer) or by an Apple background agent (Control
  Center, WindowManager, screencaptureui), on BOTH the listing and the `desktopSourceAdded`
  event; third-party menu bar apps keep theirs. Each refusal logs `Share picker leaves out
  window` at WARNING: Hollow's native log sink (`webrtc_native_log.dart`) forwards warnings and
  up only, so an `RTCLogInfo` line never reaches hollow_debug.log.
  `run_native_tests.sh share-windows-darwin`.
- That capturer's thread NEVER waits on the signaling thread (#166, `BUILDING.md` item 6): the
  signaling thread destroys a stopped share's capturer and joins the capture thread, so a
  paused/failed/resumed report is POSTED with a reference, and `Stop()` ends the loop and
  waits out a capture in flight before it returns (every owner calls it first). Proven by
  `third_party/libwebrtc/capture_probe` (`freeze`, `inflight`, `canvas`, RED on the old code).
- A share leg's fast failover (`suspect-fast`) judges inbound activity on EVERY candidate pair
  of the leg, never one picked pair: a Windows peer with several adapters holds several
  succeeded, nominated relay pairs, and judging one that carried nothing declared every healthy
  relayed leg dead 3 s after connect (in a room that re-watched the share, a visible blink).
  Only a counter that rose counts; a pair dropping out of the reading is no sign of life.
  `test/share_leg_liveness_test.dart`, wiki `services_voice_webrtc` "Share leg liveness".
- A forwarder egress leg's RTP sequence is the LEG's own: it starts in rollover 0 and never
  jumps (`forwarder/simulcast.rs` `LayerSelect`, #202). Never hand str0m the ingest's extended
  seq as is: a viewer's SRTP starts at ROC 0, so every leg attached after the share's seq wrapped
  fails authentication on every packet, forever, while its transport looks healthy. A forwarder
  fix reaches the relay's forwarder only by its own deploy (the embedded one rides the app).
- A forwarder ingest's low layer (rid q) encodes ONLY while a branch viewer rides it
  (`setLowLayerWanted`, `_FwdBranch.lowRiders`): beside q, libwebrtc's simulcast allocator
  fills q to its target (3/4 of max) first and pauses f outright on a small estimate dip.
  Never turn q off before the answer (it writes `~q` into the offer: the SDP must stay as
  0.15.2 knows it), re-assert it after every answer and cap re-apply (both turn it back on),
  and turn it on BEFORE the register that names a low viewer. The register settles q FIRST
  and builds its payload after the last await: the forwarder takes a register's allowlist
  whole, so a list read before the q await re-allows a viewer a `fwd_stream_auth` removed
  meanwhile. A viewer leaving the branch by ANY path (unwatch, refusal, rebalancer) leaves
  `lowRiders`. The forwarder sees a paused layer in ~300 ms (`PauseWatch`: quiet while another
  layer ends 8+ frames); quiet on EVERY layer (a phone's still screen sends nothing) is never
  dry, whatever its length; a fallback restarts the quiet time and the ideal layer's flow mark,
  the left layer coming back (2 frames) before the new keyframe cancels it and its gate
  penalty, and a viewer's PLI mid-switch asks every layer (m1-fps).
  Wiki `rust_voice_handler` engine layer selection, `services_voice_webrtc` capping.
- A phone's share cap fits long side to long side (`scaleDownFor(anyOrientation:)`): the
  capture turns with the phone; a box applied as given squeezed a sideways phone to 45%.
- A phone's share rate comes from `PhoneShareRate.pick` (`share_frame_rate.dart`), never a
  constant: 60 fps only on an Android whose own libwebrtc would encode VP8 1080x1920 at 60 in
  HARDWARE, else 30 (Android below 10, any error, no answer in 2 s, iPhone). Software asked for 60
  sends fewer frames than asked for 30 (18 against 21 on a Pixel 8 Pro). The native question
  (`hollowHardwareVp8Encodes`) runs libwebrtc's `HardwareVideoEncoderFactory` and reads which codec
  it took: never list codecs with our own rule, the two would drift apart. The answer is only a
  promise (libwebrtc falls back to libvpx when the hardware fails), so every outgoing leg of a
  phone above 30 watches its own stats (`SoftwareEncoderWatch`: 3 readings in a row that encoded
  frames) and `onSoftwareEncoder` drops the WHOLE share to 30 with the 30 fps bitrate cap, until it
  ends. The provider moves its fps field first, then `limitFps` on every leg (direct, ingest, DM),
  so later legs and re-offers start at 30; nothing raises a limit. Judge the encoder NAME before
  `powerEfficientEncoder`: a simulcast leg names all active layers' encoders on each layer and
  is efficient when ONE of them is. Computers are never lowered (they encode 60 in software).
  `HOLLOW_SHARE_START_FPS` (dart-define, test builds) forces the start. `test/share_frame_rate_test.dart`.
- Android's share capture thread (`SurfaceTextureHelper`) is disposed by `removeVideoCapturer`
  after the capture stopped, like the camera's; until Dec 22, 2026 each share left one behind.
  Nothing may post to it later and WAIT: `invokeAtFrontUninterruptibly` on an ended thread never
  returns (the capturer's 700 ms delayed resize checks `stopping`/`isDisposed` first).
- A watched share leg that is connected and fed but shows nothing is BLIND (`ShareBlindLeg`,
  `share_blind_leg.dart`): bytes on the pairs beyond its audio while the video receiver counts no
  packet, or frames that arrive and never decode, as a RATE within one 8 s window (a window short of
  its count starts over: a still share's RTCP must never add up to blind). Once per leg, `onBlind`:
  a VC forwarder leg walks the ladder (`_fallbackToDirect`, its own `onDisconnected` cleared first:
  the detach is not a second failure; the leg is marked so no no-show timer takes its renderer for
  the share, `_showsShare`), a direct leg or a spent ladder re-watches (`_rewatchShare`, 3 per share),
  a DM leg uses the call's 3 re-watches. The liveness watchdog can never see this: packets arrive.
  `test/share_blind_leg_test.dart`, `vc_share_stop_keeps_watch_test.dart` "#202".
- A watched share leg whose transport FAILS (`ScreenShareService.failed`: libwebrtc's `failed` after
  the setup grace, or later) gets fresh legs from the same three re-watches; the next failure stops
  the watch and says "Couldn't connect to the screen share" (`_replaceFailedShareLeg` in a room, the
  incoming leg's `onDisconnected` in a DM call). The re-watch says `want:false` first: a sharer that
  still holds its end takes a second watch for a cap change and offers nothing. The liveness
  watchdog's `onDisconnected` is only a suspicion (`failed` false) and never ends a watch: a room asks
  again and a direct leg keeps the last picture, a forwarder leg walks its ladder and then takes a
  re-watch while one is left, a DM leg is left alone, it often comes back. A failing try lasts about 23 s (15 s ICE
  and 8 s grace), so the message comes after about 1.5 min. Groups "a share whose connection
  fails" in `share_sound_call_test.dart` and `share_sound_room_test.dart`.
- A capture that fails for good (shared window closed) ends the share through the ONE existing
  path: wrapper `OnError` -> plugin `desktopCaptureEnded` -> track `muted` -> the 2 s share
  pollers -> `stopScreenShare()`. Never a second stop path. Wiki `services_voice_webrtc`.
- A voice channel share runs ONE `0x03` audio capture (`_shareAudioCapture`), every platform; each
  packet goes from the SHARER over its own data channel to `shareAudioTargets` (current watchers
  it serves, direct on a leg without the sound track or forwarder-routed), read per packet; a forwarder carries video only and is
  never a watcher. Never key audio to a video leg or a viewer. Stop paths take the capture before
  their first await, `_shareEnding` refuses watches and empties the audience, a token mutes any
  capture its share no longer owns. Never dial a general data channel to the relay's forwarder
  (Rust's J1 refuses it). #135, `test/vc_forwarder_share_audio_test.dart`.
- Two people can share to each other at once, so every share rule is per DIRECTION (#194). A
  peer's `screen_state{enabled:false}` ends only OUR watch of THEIR share (`_endWatchOfShare`),
  never our leg to them, their place in `_watchers` or on our forwarder branch (they may still
  watch or forward ours; taking them off the branch froze our share for a relayed watcher); the whole-peer `_cleanupPeerScreenShare` is for a peer that LEFT. Share cryptors are
  `screen:<peer>` in BOTH directions, so a closing leg drops only its own side
  (`_dropShareSenders`/`_dropShareReceivers`, `FrameCryptorService.disableSendersFor`/
  `disableReceiversFor`), never `disableForPeer`: that froze the share we still watched when we
  stopped ours. The drop of an incoming leg is QUEUED before its first await (`_releaseWatch`), so
  a re-watch landing during the close keeps its decryptor. A 0.15.0 member still drops both ways:
  every share SDP we send names `s=hollow-share-sframe1` (`share_sframe.dart`, offers and answers,
  meant for DM shares too), `_shareMarks` remembers who did not, and a leg such a member left
  keyless is rebuilt after `oldPeerDropSettle` (its handlers run un-awaited): its share stopping or
  our unwatch = `_reofferAfterOldDrop` (direct leg re-offered; on a branch, taken off as 0.15.0
  does); its unwatch of ours or our share ending = `_rewatchShare` (unwatch, settle, watch; focus
  kept; 3 per share). Share cryptors NEVER run the MLS heal ladder (`_onShareCryptorState`): a
  decryptor failing past `shareDecryptGrace` (4 s, per kind: an opening picture never clears a
  failing sound) re-watches its share. A share ending runs the
  same release as an unwatch (forwarder detach, assignment, early ICE), minus the `screen_watch`.
  `test/vc_share_stop_keeps_watch_test.dart`.
- A DM call's share legs are sealed on EVERY leg (R-ME-01; before, only the first leg of a call
  and none after a media rebuild: `enableFor*` kept the first `screen:<peer>` cryptor). They use
  their OWN cryptor service (`CallNotifier._shareCryptor`, never the voice session's, which a
  rebuild disposes) and a cryptor name PER LEG (`screen:<peer>/<n>`), dropped after that leg
  closes; never name a share cryptor per peer again, and never bind one through
  `_service.frameCryptor`. A share offer's session name says what its leg seals
  (`markShareSeals`, `s=hollow-share-sframe1 seals=...`; the node forwards only `call_id` and
  `sdp`, so never put it in a JSON key) and the viewer opens exactly that; answers carry the plain
  mark. A 0.15.0 peer seals and opens only its first leg of each kind per voice session, so
  toward it a leg is sealed or opened only while its holdings say it will (`_oldViewerHolds`
  from its answers, late ones too; `_oldSharerHolds` from every offer, watched or not), its legs
  after that run DTLS-only at both ends (never one end sealed). A rebuild beside a peer KNOWN to
  be 0.15.0 drops the live share cryptors and offers or watches the shares again once the call
  reconnects; while its mark is still unknown the seals stay (never drop on null), and an
  unmarked answer arriving after our own `media_restart` adds no holdings until our next offer,
  an unmarked offer none until our next `screen_watch` (both died with that peer's voice session),
  and neither past the peer's answer to our rebuild offer: it sent that only after our
  `media_restart`, so what follows was sealed by its rebuilt session (an answer naming the `o=`
  session of its connection before the rebuild is a late one and ends nothing,
  `_notePeerVoiceSdp`). Left open, an offer it sealed on a re-share went unrecorded and its next
  leg froze until the 4 s re-watch.
  The share cryptor service is tied to its call id (`_shareCryptorsEnded` set before `_cleanup`'s
  first await). Windows libwebrtc lists a TRACKLESS sender beside the screen's on a DM share
  leg, and native `frameCryptorFromRtpSender`/`FromRtpReceiver` read `track()->kind()`: a
  cryptor on a trackless one CRASHES the app (null deref). Only senders/receivers with a track
  get one (`cryptorTargets` in `frame_cryptor_service.dart`: with a track, one per native id; a
  second of a kind gets `kind#n`); a trackless sender sends nothing. The VC share path
  (`_enableSframeOnScreenSharePc`: direct legs, forwarder ingest, epoch and heal re-enables) filters
  the same way; a new share cryptor path does too. `FakeFrameCryptorFactory.nativeTrackRule` is ON by
  default and fails the test at its end (`FakeRtpSender`/`FakeRtpReceiver` carry tracks; `.trackless`
  makes one without). A voice ROOM share leg (direct or forwarder ingest) carries ONE video sender,
  the screen (simulcast layers are encodings of that one sender), and at most one sender of each
  other kind: `_enableSframeOnScreenSharePc` names its cryptors `screen:<peer>` (an ingest
  `ingest:<fwd>/<n>`) + `screen_<kind>`
  and `enableForSender` keeps the first per (name, kind), so a second video sender on that leg
  would leave UNSEALED. Only the DM path names a second sender of a kind `kind#n`. Never add a
  second video transceiver or track to a room share leg (a camera, a second window) without moving
  the room path to per-sender names first. A DM
  share answer names its offer's `o=` session id (`markShareAnswer`); one naming another leg is
  dropped. The fleet probe reads `dmShareSeal` (`CallNotifier.shareSealProbe`). A leg that must
  be sealed or opened and cannot be is not offered or answered. A
  watched decryptor failing past 4 s re-watches (3 per share). `test/dm_share_sframe_test.dart`
  (two ends plus a 0.15.0 model; its wire forwards share descriptions as the node does).
- A live share changes source without ending (#172, `switchScreenShareSource` in both
  providers, "Change what you share" beside Stop sharing): a new capture opens with the share's
  own settings, the share's stream field moves FIRST (track pollers, new legs and
  `ShareCapture.ownShares` read it), and so do the source's pid/hwnd, so a leg built during the
  switch (a re-watch) sends the new source and captures ITS audio. Every leg (direct, forwarder
  ingest, the DM leg) takes it by `replaceCaptureStream` (same sender, transceiver, SFrame
  cryptor; content hint and cap re-applied for the new size); a leg that throws, or whose
  connected sender refuses the cap at the new size (false), is offered again from the new
  capture (an ingest closed and re-ingested), never left on the old one or above its viewer's cap.
  A leg still being built swaps when its offer returns, and only then does the old capture stop.
  Session, origin and watchers stay: no offer, no `screen_state`, no new consent. The share audio
  is captured again for the new source (stop first; to an entire screen the Windows redirect arms
  before the new capture, away from one the capture stops before the disarm). A cancelled or
  failed pick leaves the share untouched; on Wayland the change always asks the portal afresh.
  `test/share_source_switch_test.dart`, `dm_share_start_test`, `dm_share_audio_test`.
- The DM share's audio (`CallNotifier._startDmShareAudio`) has the VC shape: a token per start,
  checked after EVERY await (data channel, redirect arm), packets dropped unless that start and its
  leg are current; a lost start opens nothing more and disarms a redirect armed for nobody. Every
  path drops the leg with `_takeOutgoingScreenShare()` BEFORE awaiting its close, and the leg's own
  audio generation (`ScreenShareService.startScreenAudioCapture`) stops a capture still opening when
  the leg stops or closes. A new await in that start needs its own check (`test/dm_share_audio_test.dart`).
- Wayland share = PORTAL-FIRST: NEVER enumerate desktop sources there; shares ride the
  `wayland-portal:<gen>` sentinel, same gen = silent re-share.
  `feedback_wayland_window_capture_sigsegv`.
- Per-app share audio + anti-echo (Win+Linux): window shares pass the SOURCE ID
  (`windowHwnd`/`--window-xid`), NEVER `pid`; no fallback to system audio; entire-screen
  EXCLUDEs Hollow. `project_windows_per_app_screen_audio`.
- A Windows window share's capture set is never fixed at start (#185): an app holds an audio
  session only once it plays (a browser starts its audio service on first playback), so the
  exe resolves the window again every second while the window's process lives (`RunPipeMode` ->
  `RefreshWindowSources` -> `MultiProcessCapturer::AddSources`/`RemoveSources`; a slot grows
  under `mix_mutex_`, its capture starts and stops OUTSIDE it, since frames take that lock) and
  drops a capture whose process exited. The window's SYNCHRONIZE handle is taken right after
  the hwnd resolves and the hwnd re-checked (pid reuse in between = silence); every source needs
  its own SYNCHRONIZE handle or is never captured (its exit would go unseen, its pid reusable).
  `ProcessAudioCapturer::Start` returns only once the capture runs or failed (a failed
  activation frees its slot, retried after 10 s); its activation wait also ends on Stop, so a
  hung activation never blocks a removal or the 'Q' stop. A failed EXCLUDE (entire screen)
  stays silent, NEVER plain system loopback (that carries the call voices).
- The pick is ONE platform-neutral function, `share_audio::PickShareSources`
  (`share_audio_pick.cc`), and every captured pid passes it again each look (a kept pid that
  left the snapshot or no longer matches is dropped). Only the TOP process of a family is
  captured (an INCLUDE takes the whole tree; parent and child both = the child twice, +3 to
  +6 dB). Never captured, and never walked through: Hollow and every process above it (the
  capturer's ancestor chain) plus the raw parent pid each names (a dead launcher's reused pid);
  a WINDOW there picks nothing at all (Hollow's own window, an Explorer window whose explorer.exe
  started Hollow, an editor whose terminal started it). Never captured anywhere: a process with
  Hollow's or the capturer's image (`hollow.exe`, the capturer's parent's image, its own: the
  voice and share-audio renderers) and every shell or system host (`IsShellOrSystemHost`:
  explorer, sihost, svchost, dllhost, taskhostw, RuntimeBroker, ApplicationFrameHost, dwm,
  audiodg, ...; explorer.exe's tree is most of the desktop whoever launched Hollow), and a
  host's image names no app (the image rule is off for a host's window). A parent link counts
  only when the parent is not younger than the child. A snapshot without the capturer picks
  nothing. The share picker also leaves Hollow's own windows out (`DesktopCaptureSupport
  .isOwnWindow`: the source id is the HWND, owner via `GetWindowThreadProcessId`).
  `run_native_tests.sh share-pick`, `scripts/share_audio_window_probe.ps1` (desktop session,
  `-Desktop` from ssh; stand-ins run as `hollow.exe` and `explorer.exe`; A/D/E/F/G fail on the
  0.14 exe, H/I on the first #185 build), `test/widget/screen_share_dialog_test.dart`. The
  release builds the exe first and `Assert-CapturerCurrent` refuses a stale one (it compares
  only what the WIN32 build compiles: CMakeLists' common and `if(WIN32)` lists and the headers
  they include under `_WIN32`).
- Window shares that stay silent or over-capture BY DESIGN (fail closed unless said): a UWP
  window (ApplicationFrameHost owns it, the app runs under svchost: both hosts) is silent; a
  window whose process denies SYNCHRONIZE (some elevated or protected apps, unproven on
  hardware) is silent and never re-resolved; a window above Hollow is silent (above). A
  launcher that itself plays sound (Steam, a terminal) is captured as the top of the family, so
  every app it started rides along: wider than the window, never Hollow (Hollow under it makes
  the launcher "above Hollow", picked nothing).
- A Linux window share INCLUDEs one process TREE (`PulseSinkInputCapturer`, a stream counts when
  the target is its pid or an ancestor; no climb to a top ancestor as on Windows), so the
  target alone decides what rides: `share_target_linux::WindowShareTarget` (main.cpp
  `RunPipeModeLinux`, `--window-xid`/`--window-pid`) shares SILENCE for a window of the
  capturer, Hollow or anything above them (the capturer's /proc ancestor chain: Hollow plays the
  call voices IN-PROCESS, its renderers are its children), another process with Hollow's or the
  capturer's image (exe basename or 15-char comm: a second Hollow, a renderer), any session,
  shell, WM/panel, display server, bus, portal, sandbox, login manager or file manager
  (`IsSessionOrShellHost`: their tree is most of the desktop), and when the capturer cannot read
  its own /proc entry. Inside the share a stream from Hollow's or the capturer's image or named
  "Hollow" never rides (`StreamRefused`). A pid the sandbox cannot see (flatpak, a host app) is
  NOT a host: it keeps direct pid equality, which no Hollow stream meets. /proc ppids never point
  at a reused pid (an orphan is re-parented), so the Windows raw-parent rule has no Linux twin. A
  terminal is captured with what runs in it unless it started Hollow (then it is above Hollow).
  The X11 picker leaves Hollow's own windows out (`DesktopCaptureSupport.isOwnWindow` reads
  `_NET_WM_PID` through xcb, `X11WindowOwner`: an X error comes back as a value, Xlib's
  process-wide handler would end the app). Wayland: the portal never says which window it
  granted, so every portal share sends the entire-screen mix EXCLUDING Hollow's tree
  (`--exclude-pid`), whatever was picked, Hollow's own window included: never the call voices.
  `run_native_tests.sh share-target-linux` (fake tables + the live /proc on Linux),
  `test/widget/screen_share_dialog_test.dart` "...never offered on Linux".
- While we SEND a share with audio the mic servo is held per OWNER
  (`ShareAudioLevel.setSendingShareAudio(ShareAudioOwner.voiceChannel|dmCall, on)`, held while
  any owner holds): a DM ring that ended while we shared in a room released the room's hold.
  `test/share_audio_servo_hold_owner_test.dart`.
- `WebRtcService.onScreenAudioReceived` is ONE slot the voice channel and a DM call both set:
  each keeps its own closure and lets go only via `releaseScreenAudioReceived(own)`, never a
  bare `= null` (a DM ring ending while seated in a room cleared the room's and every share in
  it went silent until a rejoin). `test/share_audio_receiver_owner_test.dart`.
- Mobile screen share: the same `0x03` Opus pipeline both ways (`api/screen_audio.rs`);
  realtime Rust crates REQUIRE `[profile.dev.package.*] opt-level=3` (else fake
  "jitter"); iOS: NEVER add message types to the `rtc_SSFD` socket.
  `project_mobile_screen_share_send`.
- iPhone share video (a17, a17-share2): the extension paces by presentation time to 30 fps (never an
  "every Nth frame" rule: ReplayKit sends only on screen change), long edge at most 1280,
  JPEG q0.85; NO video work on ReplayKit's delivery queue (it may carry app audio too): decide
  there, prepare on `prepareQueue`, write on `writeQueue` (one in flight, one waiting = busy),
  NEVER a socket write without `hasSpaceAvailable` (a write into a full socket waits for the
  app and freezes the queue; video and audio alike);
  a refused frame held and sent on the trailing edge (`FrameGate`; a still screen's last
  frame must arrive). Frames carry `Hollow-Capture-Us` and the app stamps them with it.
  `BroadcastSocketConnection` opens its streams ONLY on its network thread after scheduling
  them (opened elsewhere, `.openCompleted` was lost and that socket never wrote:
  `broadcast-socket-darwin`). A broadcast ended outside Hollow ends the share
  (`onEnded` -> `desktopCaptureEnded`, as on desktop). Video socket buffers about one frame (128 KB), the AUDIO socket
  at the default (never share a buffer size between them); the app parses with
  `HollowBroadcastFrameParser.h` (never CFHTTPMessage: it wedges once a read holds two
  frames) and decodes on the CPU (ImageIO), never CoreImage/Metal: the app is BACKGROUNDED
  for most of a share and iOS refuses background GPU work. A cap whose capture size is
  unknown assumes the cap's orientation (`captureSizeFrom`). Diagnose from the exported
  debug logs: the extension's own `push_diag/broadcast.log` (watchdog `stats` every 5 s,
  lifecycle), `broadcast in:` / `broadcast audio in:` (reader, every 5 s) and `Send stats:`
  (encoder, every 10 s). The darwin native log sink sets its severity BEFORE `start:`, and
  `initialize` never applies a missing or "none" severity (Dart sends "none" before the
  first call; it silenced every native line), `log-sink-severity-darwin`, R-ME-16. Wiki
  `services_voice_webrtc` (Sender MOBILE). Extension and NSE log files: only the THROWING
  FileHandle calls (`seekToEnd`, `write(contentsOf:)`); the legacy ones abort the process on a
  full disk (`broadcast-log-darwin`).
- A share start awaits the capture picker (Android consent, the iOS broadcast sheet, the Wayland
  portal) while the app stays usable: what it opens stays in locals until its last await and is
  closed when a leave, kick, stop or hang-up took its session meanwhile; a join into another room
  drops any share left over. HOL-SEC-195, `vc_leave_teardown_test`, `dm_share_start_test`.
- `HotkeyController` = in-call only. `project_issue38_watch_gate_ptt_grid`.

## Media tooling

- The bundled ffmpeg is MINIMAL: test flags against `vendor/ffmpeg`'s binary, NEVER the
  system ffmpeg. `project_ffmpeg_minimal_build`.
- ffmpeg never runs on a file someone else sent before the user taps it (C-FILES-02,
  `rules_files_assets.md`); the seams are `VideoThumbnailService.debugStartProcess` and
  `AudioProbeService.debugRunner`.
- FrameCryptor `ratchetWindowSize` stays 0: Hollow never ratchets, and a window makes every
  undecryptable frame cost PBKDF2 runs (HOL-SEC-139). Keys move by `rotateKey`/key index;
  a slot left behind is overwritten with random bytes 15 s after a rotation.
- Media reaches the forwarder only from a keyed cryptor (`forwarderMayCarry`); a keyless
  share takes direct legs, a keyless viewer refuses a forwarder. HOL-SEC-140.
- Server voice seats are re-judged at the loop head (`voice_handler::unseat_unqualified`):
  a kick, ban, lost channel sight or roster removal drops the device from the call at
  every member. HOL-SEC-138.
- A voice room marked NSFW while someone sits in it (#137): a computer or an open phone STAYS until
  the person leaves (everyone starts with the switch off, so leaving at once would empty the room);
  a phone with 18+ closed leaves at once (`hiddenChannelsEffectsProvider`). `_evictVoiceIfInvisible`
  asks `showsChannel(ownRoom:)`, never `meCanSee`, which is false for a hidden room; a real loss of
  access still ends the call. The phone's system call screen never names a hidden room.
- Our OWN seat ends with the server: `auto_leave_invisible_voice_channels` treats a server
  whose state is gone as one we are out of, and the kick/ban teardown, the delete op (both
  twins) and the sync-reconciled eviction all call it. A teardown that removes the state
  first and skips the call leaves a ghost call redialling the others (session 36).
- Every room that hears us leave drops our seat, and then refuses each VC signal from us as
  a non-participant. Presence follows the SOCKET, so a resumed or lost relay session says its
  seats again, against the relay's FRESH `members` (marked on `Resumed`, consumed by the next
  `RoomMembers`; `arrived` devices on every `RoomMembers`), never the peer list kept through
  the drop, and nothing while hidden. Every seat said again passes `may_hear_our_seat` (J3/D4;
  a meeting = seated in its group). Wiki `couplings_gotchas` "A resumed session must say its
  voice seat again".
- A seat and the view that judges it arrive in any order (`node/voice_seats.rs`, one `SeatBook`
  per node). A join we refuse for something our view may still learn WAITS (60 s, listed device,
  judged again by the same `join_refusal` each 500 ms sweep and right before our own join); our
  seat goes to each listed device ONCE, when `may_hear_our_seat` first lets it (never dropped
  because the device was unplaced when it arrived); a join in our own channel is ANSWERED with
  our seat, only when it newly seats the device or the device came back while still shown seated,
  and only to that device in Olm. Never answer a join over a group: every answer is a join, so
  seated meeting devices answered each other until the voice signal limit ate their offers. Every
  remote seat goes through `Seats::hear_join` or the sweep, never a direct insert into the
  participant set. Wiki `couplings_gotchas` "A seat may reach a device before it can place us".
- Log lines carrying `derived_key`/`raw_key` from libwebrtc are dropped in both sinks.
