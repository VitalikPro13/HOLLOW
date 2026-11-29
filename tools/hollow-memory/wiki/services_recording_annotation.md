# Recording and Annotation Services

## RecordingService

File: `lib/src/core/services/recording_service.dart`

Singleton (`RecordingService.instance`, `debugOverride` for tests). Records a call to MP4. One recording at a time.

### What the picture is (#171, Nov 28)

Never the whole screen. `start(videoTrackId:)`:
- **Our share's video track** (`ShareCapture.ownShares`, kept PER OWNER, `ShareOwner.room` / `ShareOwner.dmCall`, each written only by its own provider whenever its capture stream changes; one owner clearing never touches the other's, so a DM ring cleaned up while a room share runs keeps that share's recording): the file shows exactly what we share, at the share's capture size. `followTrack(id)` (`hollowWin/MacRecordFollowTrack`) re-targets it when the share changes source (#172); the file, its audio and its clock carry on.
- **No track** = Hollow's own window (Windows: WGC `CreateForWindow` on the process's visible `FLUTTER_RUNNER_WIN32_WINDOW`; macOS: an SCK desktop-independent-window filter on our largest on-screen layer-0 window).

The native side looks the id up among OUR local tracks only (`LocalVideoTrackForId` / `hollowLocalVideoTrack:`), never a remote one; a gone track = `BAD_TRACK` and the start fails.

Native traps: Windows window mode does the WGC readback (device, context, staging texture) under `mtx_`, which Cleanup resets them under, so Stop's Finalize waits for a frame in flight and a later frame finds `recording_` off; the destructor joins every thread. macOS track mode keeps an SCK stream for the system audio only: its filter includes every running app but excepts all their windows (no picture, no cursor), and its screen samples drop on `audioOnlyStream`, fixed at start (never on `filmedTrack`, which goes nil at stop while SCK still delivers).

### Platform Paths

**Windows (native):** `hollowWinStartScreenRecord` / `hollowWinRecordFollowTrack` / `hollowWinStopScreenRecord`, `packages/flutter_webrtc/windows/win_screen_recorder.cc`. A track picture is a renderer on the track (`TrackSink`) feeding a one-slot mailbox a video thread drains (newest frame wins): the capture thread never waits on the encoder, so recording cannot slow the share. The window picture is WGC, its pool remade on a resize. Both go through `SubmitBgra`: the Media Foundation writer is made at the FIRST frame, whose size (rounded down to even) fixes the output; later frames of another size (a new source, a resized window) are fitted inside with black bars. Audio is unchanged: WASAPI loopback of the device Hollow plays on + the mic it uses, mixed into ONE AAC track; the mixer drops audio until the writer exists. `RemoveRenderer` is never called under `mtx_` (a frame being delivered may wait for it). 30 fps cap.

**macOS (native):** `hollowMacStartScreenRecord` / `hollowMacRecordFollowTrack` / `hollowMacStopScreenRecord`, `MacScreenRecorder.m`. The SCK stream stays for the system audio (`excludesCurrentProcessAudio=NO`) and the mic is a separate `AVCaptureSession` (two AAC tracks). Filming a track: the stream's own picture is 64x64 at 1 fps and ignored; track frames (a CVPixelBuffer, or I420 copied into NV12) are appended through a pixel buffer adaptor on a serial queue, a busy queue drops the frame, the video input is added at the first frame (its size, `AVVideoScalingModeResizeAspect` for later sizes), timestamps are host time like SCK's. Filming our window: the window is the SCK filter, so its audio is Hollow's own, which is the whole call. **Corruption fix (2026-06-27):** every append is guarded on `writer.status==Writing`; the stop path surfaces `firstFail`/`asbd` to `hollow_debug.log`.

**Linux:** no recorder in the call bar (`CallStageBar.recorderAvailable` is Windows and macOS). The old ffmpeg `x11grab` path in `RecordingService.start` is unreachable from the UI.

### Method Channel API

- `hollowMac/WinStartScreenRecord`: `{path, videoTrackId?, renderDeviceId?, captureDeviceId?}` (device ids Windows only), returns `{capturedSystemAudio: bool}`
- `hollowMac/WinRecordFollowTrack`: `{videoTrackId}`
- `hollowMac/WinStopScreenRecord`: no args, returns `bool`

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

Shared D3D11 device (BGRA support + video support + multithread). QPC-based timestamps. Writer starts lazily on first video frame; the mixer drops buffered audio until then. Frame rate limited to 30fps via QPC interval check. macOS (`MacScreenRecorder.m`) still has the OLD two-track design — fix pending (HOLLOW_PLAN checkbox ~2069). See memory `project_issue53_call_recorder`.

CMake links: `mfplat`, `mfreadwrite`, `mfuuid`, `mf`, `d3d11`, `dxgi`, `windowsapp` (WinRT), `Mmdevapi`, `Avrt`. C++20 + `/await` for C++/WinRT.
