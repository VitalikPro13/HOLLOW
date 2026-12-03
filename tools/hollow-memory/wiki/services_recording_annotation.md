# Recording and Annotation Services

## RecordingService

File: `lib/src/core/services/recording_service.dart`

Singleton (`RecordingService.instance`, `debugOverride` for tests). Records a call to MP4. One recording at a time.

### What the picture is (#171, Nov 28)

Never the whole screen. `start(videoTrackId:)`:
- **Our share's video track** (`ShareCapture.ownShares`, kept PER OWNER, `ShareOwner.room` / `ShareOwner.dmCall`, each written only by its own provider whenever its capture stream changes; one owner clearing never touches the other's, so a DM ring cleaned up while a room share runs keeps that share's recording): the file shows exactly what we share, at the share's capture size. `followTrack(id)` (`hollowWin/MacRecordFollowTrack`) re-targets it when the share changes source (#172); the file, its audio and its clock carry on.
- **No track** = Hollow's own window (Windows: WGC `CreateForWindow` on the process's visible `FLUTTER_RUNNER_WIN32_WINDOW`; macOS: an SCK desktop-independent-window filter on our largest on-screen layer-0 window).

The native side looks the id up among OUR local tracks only (`LocalVideoTrackForId` / `hollowLocalVideoTrack:`), never a remote one; a gone track = `BAD_TRACK` and the start fails.

Native traps: Windows window mode does the WGC readback (device, context, staging texture) under `mtx_`, which Cleanup resets them under, so Stop's Finalize waits for a frame in flight and a later frame finds `recording_` off; the destructor joins every thread. macOS: the picture never comes from the sound stream (only `pictureStream`, our window, or the track), the sound stream's 16x16 picture is dropped unwritten, and Hollow's own sound (call, shares we watch) is mixed in-process, never through a tap.

### Platform Paths

**Windows (native):** `hollowWinStartScreenRecord` / `hollowWinRecordFollowTrack` / `hollowWinStopScreenRecord`, `packages/flutter_webrtc/windows/win_screen_recorder.cc`. A track picture is a renderer on the track (`TrackSink`) feeding a one-slot mailbox a video thread drains (newest frame wins): the capture thread never waits on the encoder, so recording cannot slow the share. The window picture is WGC, its pool remade on a resize. Both go through `SubmitBgra`: the Media Foundation writer is made at the FIRST frame, whose size (rounded down to even) fixes the output; later frames of another size (a new source, a resized window) are fitted inside with black bars. Audio is unchanged: WASAPI loopback of the device Hollow plays on + the mic it uses, mixed into ONE AAC track; the mixer drops audio until the writer exists. `RemoveRenderer` is never called under `mtx_` (a frame being delivered may wait for it). 30 fps cap.

**macOS (native):** `hollowMacStartScreenRecord` / `hollowMacRecordFollowTrack` / `hollowMacStopScreenRecord` (+ `hollowMacRecordSharePacket` / `hollowMacRecordShareEnded`), `MacScreenRecorder.m` + `MacRecordingAudio.m`. Video plus **ONE mixed AAC track**, like Windows. macOS 26 leaves the calling app AND its helpers out of every ScreenCaptureKit sound tap (replayd `excludedCallingClientAudio`, whatever `excludesCurrentProcessAudio` says): a Dec 3 hand test recorded `sys=` frames that were all exact zeros while a peer talked and shared with sound. So Hollow's own sound is taken INSIDE Hollow, in four lanes of `MacRecordingAudioMixer`:
- **call** = WebRTC's playout mix, as it reaches audio processing: a `MacRecorderAudioTap` renderer on `AudioManager.renderPreProcessingAdapter` (every remote voice at the volume we hear it; deafened = silent). It runs on WebRTC's render thread, which never waits: the mixer lock is only TRIED there (a busy mixer drops the 10 ms buffer, `rtBusy` in the diag; the mic tap on the capture thread does the same), and the resampling and allocations run outside the lock (each lane has ONE producer thread, so its resampler needs no lock). On macOS it arrives as 10 ms mono at the processing rate (16, 32 or 48 kHz), resampled to 48 kHz. Proof with SIGNAL, no TCC: `run_native_tests.sh rec-call-tap-darwin` sends a 1 kHz tone from a second factory whose audio engine renders offline (manual rendering, an `AVAudioSourceNode` where the mic would be, `configureInputFromSource:`), over a real peer connection, to a receiver built as the plugin builds it; the recording's call lane gets 0.3068 peak / 0.2106 rms at 1000 Hz (offline receiver) and 0.0011 peak at 1000 Hz on the app's CoreAudio receiver at -60 dBFS. Two factories in one process: never call one PC from the other's callback in place (each has its own signaling thread; they deadlock). A call lane of exact zeros means the Mac's WebRTC playout itself was silent: check `audio_device_buffer.cc` `[PLAY: ...] level:` in `hollow_debug.log` (0 = silent; a -60 dBFS tone reads 35).
- **share:<key>** = a share's sound we receive, ON MACOS 26 AND LATER ONLY (`MacScreenRecorder sharesInProcess`, returned by the native start): there replayd maps the calling app to its whole process list (`+[SCProcessUtility applicationProcessIdListForProcessId:hostProcessIdentifier:]`, `excludeCallingClientAudio`), so no tap hears the render helper. Earlier, `excludesCurrentProcessAudio` is per process (Apple's own wording), the system tap hears the helper play the share, and decoding it too would record it twice; and the helper cannot be named in an `excludingApplications:` filter (a CLI child with no WindowServer connection is no `SCRunningApplication`). `_DesktopAdapter.pushPacket` hands a packet over only while the helper plays it and only at the attached gain (starts at 0); `RecordingService.sharePacket` sends it; `MacRecordingShareIntake` queues at most 50 (Stop cancels them and drains off the main thread); the mixer refuses a share already 0.5 s ahead of real time before decoding, and decodes with Apple's Opus decoder (`kAudioFormatOpus`, one kept converter per packet length, at most 4 a share). The helper still plays it. Gates: wiki `security_write_gates` section 88.
- **system** = the OTHER apps (the source we share among them): an SCK stream with the share-audio capturer's own filter and settings (`MacRecordingAudio soundFilterForDisplay:` = `initWithDisplay:excludingApplications:@[] exceptingWindows:@[]`, 16x16 at 0.5 fps, queue 5, `excludesCurrentProcessAudio=YES` so Hollow is never heard twice); its picture is dropped unwritten. NEVER an app-list (`includingApplications`, filter type 2) or window (`initWithDesktopIndependentWindow`, type 3) filter (replayd taps those per process and macOS 26 refuses, "Failed to create audio tap"), and NEVER a filter that excepts windows: NEW3 (`initWithDisplay:excludingWindows:` every window) got the system tap but exact zeros, while the share-audio capturer, same app, same minute, sent real Opus (152 to 264 bytes a packet); replayd mutes the apps owning excepted windows. Proof without TCC: `rec-audio-darwin` reads the filter's private `filterType`, `excludedWindows` and `excludedApplications`.
- **mic** = our voice as WebRTC SENDS it: a `MacRecorderAudioTap` (capture) on `AudioManager.capturePostProcessingAdapter` (after processing and Voice Enhancement; a muted mic is silent, as it is to the peers). The recorder NEVER opens an audio device of its own (source guard in `test/recording_native_stop_test.dart`): NEW4 (Dec 3) opened the call's mic with an `AVCaptureSession`; on AirPods that switches Bluetooth to its call profile (HFP, 24 kHz) and WebRTC's stock macOS device module keeps pulling playout as if 48 kHz, so the live call played at half speed, an octave down (`[PLAY: ...] rate: 24000, rate diff: 50%` in `hollow_debug.log`), and the half-rate call lane chopped in the file. Proof with a tone: `rec-call-tap-darwin mic`.
- **Mixer** (`MacRecordingAudioMixer`): the stamped lane (system) lands at its host-time stamps, re-anchored on a jump over 50 ms, a stamp more than 1 s off the host clock placed by arrival; unstamped lanes (call, mic, share) land where they arrive and stay contiguous, starting again from their arrival when wholly late or 0.5 s ahead. One float ring (2 s); any rate resampled to 48 kHz (linear, state per lane); a 20 ms timer writes 100 ms behind real time, silence where nothing arrived, saturating sum to int16; stop writes up to the moment Stop was pressed. Reads LinearPCM float32 or int16, interleaved or planar, 8 to 192 kHz; anything else counts `unreadable`. Each buffer is read at the rate IT reports (WebRTC's processing rate moves between 16, 24, 32 and 48 kHz); a rate change mid-recording keeps pitch and leaves no gap, and a playout clock up to 100 ms (the read latency) behind real time never gaps (`TestPlayoutRatesAndAChangeKeepPitch`, `TestSlightlySlowPlayoutNeverGaps`). A source delivering HALF of real time (the HFP bug above) cannot be recorded gapless: the lane falls behind the reader and starts again from its arrival, so the fix is never to cause it.
- **Picture:** filming a track, track frames (a CVPixelBuffer, or I420 copied into NV12) go through a pixel buffer adaptor on a serial queue, a busy queue drops the frame, the video input is added at the first frame (its size, `AVVideoScalingModeResizeAspect` for later sizes), timestamps host time. Filming our window, a second SCK stream (`pictureStream`, window filter, no audio).
- **Start never waits on SCK:** the start runs in `getShareableContent`'s callback and SCK's start callback lands on that same queue; the old 5 s semaphore wait made every start take 5 s and ignored the start's result. Both streams start async, the Dart call returns when they did (an error stops both).
- Stop answers `{ok, diag}`; `RecordingService.nativeStop` logs the diag in `hollow_debug.log` (`[REC] native stop OK ... audio=<frames written> rtBusy=... call=<frames>(peak) share=... mic=... system=...`; call frames about HALF of system frames = the playout ran at half rate (HFP)): `call=0` in a call with voices = the playout tap never fired; the same line goes to the unified log (`[MacScreenRecorder] finishing`, public). Every append guarded on `writer.status==Writing` (corruption fix 2026-06-27). Native tests `rec-audio-darwin` (mixer exactness, resampling, the call lane in the adapter's format, Opus share packets incl. hostile ones, one audible track through a real AVAssetWriter, the filter type) and `rec-call-tap-darwin`.

**Linux:** no recorder in the call bar (`CallStageBar.recorderAvailable` is Windows and macOS). The old ffmpeg `x11grab` path in `RecordingService.start` is unreachable from the UI.

### Method Channel API

- `hollowMac/WinStartScreenRecord`: `{path, videoTrackId?, renderDeviceId?, captureDeviceId?}` (device ids Windows only; macOS takes our voice from WebRTC's capture path and opens no device), returns `{capturedSystemAudio: bool}`
- `hollowMac/WinRecordFollowTrack`: `{videoTrackId}`
- `hollowMac/WinStopScreenRecord`: no args; Windows returns `bool`, macOS `{ok, diag}` (`RecordingService.nativeStop` accepts both)
- `hollowMacRecordSharePacket`: `{key, packet (bare Opus, 1..4000 bytes), gain}`; `hollowMacRecordShareEnded`: `{key}` (macOS only, fire and forget, from `RecordingService.sharePacket`/`shareEnded`)

### Recording Output

`~/Movies/Hollow Recordings` (macOS) or `~/Videos/Hollow Recordings` (Windows/Linux), shared by every profile; each profile lists its own for the wipe. Filename `Hollow_YYYY-MM-DD_HH-MM-SS.mp4`. Under 1 KiB written = failure, the file deleted.

## RecordingProvider

File: `lib/src/core/providers/recording_provider.dart`

`NotifierProvider<RecordingNotifier, RecordingState>`. ONE rule (#171): **a recording lasts as long as the stage it was started from.**
- Started while we share (a share track exists): pins that share's OWNER (the newest live share) and films its track, follows that owner's track to a new source, stops when that owner's goes null (our share ended). Another owner's share never moves or ends it.
- Started while we only watch: films our window; in a DM it stops when the stage goes (`dmStageUp`: active call AND a camera, a share, or "Open the call" for this call id; `core/providers/dm_stage.dart`, re-exported by `call_stage_sources.dart`), in a room or meeting when we leave or move rooms.
- Either way the call ending stops it. Auto stops go through `stopRecording`, so the "Saved to" toast and the peers' `recording_stop` follow as for a press.
- The announce targets (DM peer, or server and channel) are pinned at start, so a stop after the room is gone still reaches the people the start reached.
- A stop pressed while the native start is in flight waits for it (`_starting`), else the recorder came up after the UI said it stopped. A user Stop and an auto-stop at once are ONE stop (`_stopping`): one `recording_stop`, one native stop.
- Optimistic start (Stop live at once), rolled back on failure. `remoteRecorders` for peers' REC.
- Tests: `test/recording_stage_test.dart`.

The desktop call bar shows our own REC timer WITH a Stop button (`Stop recording`, red icon) next to it, in the pane and the fullscreen stage, besides the More menu item (`test/widget/call_bar_share_record_test.dart`).

## RecordingIndicator

File: `lib/src/ui/components/recording_indicator.dart`

Pulsing red "REC" dot + elapsed timer. Three constructors: default (full), `.compact` (smaller), `.dotOnly` (just the dot). Uses `FadeTransition` for GPU-composited pulse animation. `_syncPulse` listens to `ReduceMotionController.effective`: under Reduce motion the dot holds solid, and the pulse starts or stops live when the setting changes.

## Annotation Overlay

File: `lib/src/ui/annotation/annotation_overlay.dart`

Static class. Creates a Flutter `OverlayEntry` with drawing canvas + toolbar. Manages platform-specific window state.

### Windows Flow

Enter: `windowManager.setSkipTaskbar(true)` → `setAlwaysOnTop(true)` → `setBackgroundColor(transparent)` → `maximize()`. Saves `_wasMaximized` state.

Exit: `setBackgroundColor(dark)` → `setAlwaysOnTop(false)` → `setSkipTaskbar(false)` → `unmaximize()` (only if wasn't maximized before).

**Critical:** Never use raw Win32 window manipulation or `setFullScreen` — fights with `window_manager` and causes squished layouts on restore. Maximize/unmaximize is the only safe approach.

### macOS Flow

Enter: calls `hollowMacEnterAnnotationMode` — reconfigures NSWindow to transparent + borderless + fullscreen + always-on-top.

Exit: calls `hollowMacExitAnnotationMode` — restores all saved NSWindow state.

### Annotation Canvas

File: `lib/src/ui/annotation/annotation_canvas.dart`

`Listener` widget capturing pointer down/move/up. Builds `Stroke` objects and commits to `AnnotationController`. Tools: freehand, line, arrow, eraser. Renders via `AnnotationPainter` (CustomPaint).

### Annotation Controller

File: `lib/src/ui/annotation/annotation_controller.dart`

`ChangeNotifier`. Holds stroke list with undo/redo via history index. Tool, color, width, line style state. Eraser is destructive (removes strokes from list).

### Annotation Toolbar

File: `lib/src/ui/annotation/annotation_toolbar.dart`

Floating dark panel with tool buttons, line style picker, color palette, width slider, undo/redo/clear/close. Uses LucideIcons. `AnimatedOpacity` for disabled state.

### Toggle Button

File: `lib/src/ui/annotation/annotation_toggle_button.dart`

In `WindowTitleBar`. Visible on macOS and Windows only. Uses LucideIcons.pencil (16 px) in a fixed square. Hover fades in an "Annotate" caption label that floats to the LEFT of the button (`Positioned(right: size)`, `IgnorePointer`) instead of widening it, so hover never shoves the title bar's other controls.

## WinScreenRecorder (C++)

File: `packages/flutter_webrtc/windows/win_screen_recorder.h/.cc`

Singleton. Rewritten 2026-08-05 (issue #53): video plus **ONE mixed audio track** feeding a Media Foundation Sink Writer:

- **Video:** Windows.Graphics.Capture → D3D11 staging texture → BGRA copy → MF sample → H.264 stream
- **Audio (single 48 kHz stereo AAC track):** WASAPI loopback + WASAPI mic capture each push s16/48k/stereo into a ring (`AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | SRC_DEFAULT_QUALITY` — the OS converts every device format; the old native-format capture fed 44.1k/mono PCM into fixed-format streams → pitched/dead tracks); a timeline mixer thread (60 ms jitter lag) sums with saturation and writes sample-count timestamps. **NEVER two AAC tracks** — mainstream players render only the FIRST audio track, so the old mic-as-track-2 design made recordings miss the recorder's own voice. Zero-fill for absent sources (WASAPI loopback delivers NO packets during silence — waiting on both sources would stall the track).
- **Device selection:** `Start(path, render_device_id, capture_device_id)` — Dart passes Hollow's configured win32audio endpoint ids (`audioOutputDeviceProvider`/`audioInputDeviceProvider`; win32audio ids ARE `IMMDevice::GetId()` strings) so the recorder loopbacks the device remote voices actually play on; falls back to the eConsole defaults (the old always-default behavior recorded silence when the user routed calls to a non-default headset). `WriteSample` failures log once (previously discarded — audio-less files finalized "successfully").

Shared D3D11 device (BGRA support + video support + multithread). QPC-based timestamps. Writer starts lazily on first video frame; the mixer drops buffered audio until then. Frame rate limited to 30fps via QPC interval check. macOS (`MacScreenRecorder.m`) mixes into ONE track too since Dec 3 (above). See memory `project_issue53_call_recorder`.

CMake links: `mfplat`, `mfreadwrite`, `mfuuid`, `mf`, `d3d11`, `dxgi`, `windowsapp` (WinRT), `Mmdevapi`, `Avrt`. C++20 + `/await` for C++/WinRT.
