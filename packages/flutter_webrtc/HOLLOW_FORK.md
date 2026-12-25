# Hollow's fork of flutter_webrtc

Base: upstream flutter_webrtc **1.8.0** (tag `v1.8.0`, WebRTC 150.7871.10)
plus Hollow's changes, carried over from our 1.5.2 fork by a three-way merge
(Dec 19, 2026). The rules our changes keep are in the app's wiki rule book
`tools/hollow-memory/wiki/rules_media_calls.md` ("WebRTC plumbing", "Audio",
"Screen share"); the patched desktop libwebrtc is described in
`third_party/libwebrtc/BUILDING.md`. Apple builds take the stock
`WebRTC-SDK` 150.7871.10 framework, Android the stock
`io.github.webrtc-sdk:android` 150.7871.10 AAR.

## Upstream changes not taken, and why

- **#2160** (desktop: resolve remote tracks by id so setVolume reaches them).
  It adds a `remote_tracks_` map written in `OnAddTrack` on the signaling
  thread and read on the platform thread with no lock, and it finds a voice
  by track id, which the far peer chooses (HOL-SEC-190: a peer could aim
  our volume at another voice). Ours finds a received voice by (connection,
  receiver) under `remote_mutex_`.
- **#2194** (lock `base_` around the data channel maps). Our maps belong to
  the platform thread and have no lock on purpose: freeing a channel waits
  for the signaling thread, so a callback waiting for that lock deadlocks
  both. A channel the peer opens is counted, registered and announced by
  one task posted to the platform thread.
- **#2226** (Windows: list the host app's own windows, on a worker thread).
  Hollow leaves its own windows out of the share picker on purpose (a
  window of Hollow shares silence, and Dart filters them with
  `DesktopCaptureSupport.isOwnWindow`), and the worker re-orders the
  listing and capturer teardown our #165/#172 rules rely on.
- **#2060 and #2115** (getDisplayMedia audio through system loopback: Windows
  WASAPI, Linux PulseAudio). Plain system loopback carries the call's voices,
  and the one capturer behind it is stopped from two threads without a lock
  (an abort on a source change). Hollow's share audio is the out-of-process
  capturer that includes one process tree or excludes Hollow's. A desktop
  capture has no audio track whatever the constraints ask; the sources are
  removed.
- **#2314** (`FLUTTER_WEBRTC_LIBWEBRTC_DIR`: a libwebrtc built elsewhere).
  Kept inert: it is honoured only when it names our vendored folder, since
  another binary under our patched headers is a vtable and layout mismatch
  (`test/libwebrtc_vendored_guard_test.dart` in the app).

## Ours: a share's sound as a track (Windows, Linux)

`createShareAudioTrack`, `setShareAudioSource` and `disposeShareAudioTrack`
(`flutter_share_audio.cc`, Dart `ShareAudioTrack`) give a screen share one local
audio track fed by a capture helper process (`HelperPipe`). The events
`shareAudioEnded` (a helper that quit by itself, with the number of its run) and
`shareAudioLog` (a line of its stderr) come over the plugin's event channel. No capture's stop
and no stream's dispose touches it. `createPeerConnection` reads a `hollowShare` constraint: the
audio such a connection receives starts at volume 0.

## Android share fixes of ours (Dec 22, 2026)

- `hollowHardwareVp8Encodes` (`Helper.hardwareVp8Encodes`,
  `CustomVideoEncoderFactory`): whether a VP8 track of a size and rate is
  encoded in hardware. It runs the AAR's `HardwareVideoEncoderFactory` with
  the arguments our encoder factory uses and reads the codec it took, so a
  WebRTC bump that changes its rules changes the answer too. After a bump,
  check that its predicate is still asked last (`isSupportedCodec`).
- `GetUserMediaImpl.getDisplayMediaInner` registers its
  `SurfaceTextureHelper`, so `removeVideoCapturer` disposes it after the
  capture stopped (upstream leaves one thread behind per share), and
  `OrientationAwareScreenCapturer`'s delayed resize does nothing once the
  capture is stopping: waiting on that ended thread would freeze the app.

## Ours: camera modes (all ports)

- Darwin: `selectFormatForDevice:...targetFps:` (two copies, `FlutterRTCMediaStream.m` and
  `CameraUtils.m`, keep them alike) prefers, among the formats of the nearest size, one that reaches
  the asked rate; `_lastTargetFps` keeps the ASKED rate, so a flip to a faster lens gets it.
- Android: `HighSpeedCamera2Capturer` asks `isSupported` for the camera it is about to open and runs a
  normal `Camera2Session` where there is no high-speed size (a flip to such a front camera failed).
  A reused camera source grows to a bigger ask (`growCapture`), never shrinks.
- Windows and Linux: `GetUserVideo` returns no track when `StartCapture()` fails, so Dart sees "no
  camera" and can try another mode, instead of a track that never sends a frame.

## Ours: silence that has landed (all ports)

`silenceReceivers {peerConnectionId, mids}` (Dart `Helper.silenceReceivers`) sets whole audio sections to
volume 0 and answers once the engine holds it, an error when a mid is missing. `setVolume` answers while
its set is still queued. It reaches a section that has not fired `onTrack`. Hollow silences a new section
with it before the peer's sender id is named (`remote_audio_guard.dart` in the app).

## Upstream changes taken with a change

- **#2145** (Windows: AddTransceiver/AddTrack on a worker thread, so a first
  audio publish does not freeze the window). The worker now holds the
  connection by `scoped_refptr`; upstream captured a raw pointer, so a
  dispose landing while the blocking call ran freed the connection under it.
  The worker touches no plugin map (only the wrapper connection, the track
  it was handed and the method result), but it does read the wrapper's
  native connection, which a close on the platform thread drops: the
  patched libwebrtc hands it out under a lock and refuses a publish once
  the connection is closed (`third_party/libwebrtc/BUILDING.md` item 15).
- Taken by hand into files where ours won the merge: #2143 (sanitized source
  names), #2152 (host messenger guard), #2190 (renderer first frame), #2242
  (ScreenCaptureKit pixel size), #2253 (a closed connection refuses addTrack;
  darwin and Android), #2140 (simulator audio device), #2310 (native error
  reports), FEC methods and `usernameFragment` (Android).
