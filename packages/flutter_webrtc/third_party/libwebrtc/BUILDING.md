# Building Hollow's Custom libwebrtc

Hollow does **not** use stock webrtc-sdk prebuilt binaries on Windows/Linux
desktop. The `libwebrtc.dll` / `libwebrtc.so` in `lib/` (and the headers in
`include/`) are a **custom build** carrying Hollow patches, and they are
**committed to git** — a normal `flutter build` never needs anything from this
document. Read on only if you need to *rebuild* libwebrtc itself (new upstream
milestone, new wrapper patch, new architecture).

Both binaries were built 2026-07-19 from the same pinned sources: Windows on
the maintainer machine (`D:\libwebrtc-build`), Linux on the build VM
(`~/libwebrtc-build`) — both trees remain warm for incremental rebuilds. The
Linux binary was relinked 2026-09-10 with `hollow-pulse-reinit.patch` (below).
Both were rebuilt 2026-11-27 with items 5 and 6 of `hollow-screencast.patch`
(issues #165, #166), then 2026-11-28 with items 7 and 8: `libwebrtc.dll`
sha256 `9f162edd…fb2f` (its import library unchanged, `b9e7d1c9…4ac6`),
`libwebrtc.so` sha256 `971369e7…1afa` (same 65 exports).
The Windows DLL was rebuilt 2026-12-12 with `hollow-win-capture.patch`
(below): `libwebrtc.dll` sha256 `56999751…4706`, import library unchanged
(`b9e7d1c9…4ac6`). The Linux binary was not rebuilt: of that patch it would
only compile the transport hunk and the header, which do nothing without the
Windows device module.
Both were rebuilt 2026-12-14 with items 9 (#205) and 10 (#201) of
`hollow-screencast.patch` (item 10 after its review round): `libwebrtc.dll`
sha256 `3331f0b2…cf13`, import
library unchanged (`b9e7d1c9…4ac6`); `libwebrtc.so` sha256 `4bfd703f…3f0e` (same 65 exports).

**2026-12-19: moved to m150** (flutter_webrtc 1.8.0's WebRTC 150.7871.10): core
`45da21b2`, wrapper `584149477` + `hollow-screencast.patch` items 1-14, built in
NEW trees beside the m144 ones (`D:\libwebrtc-m150`, `~/libwebrtc-m150`; the m144
trees stay as the rollback): `libwebrtc.dll` `2d37d461…6fc6`, `libwebrtc.so`
`9306e63a…d01f`. Rebuilt 2026-12-20 with item 15 and item 13's focus and closed-window rules:
Rebuilt again 2026-12-20 with item 16: Windows `libwebrtc.dll` sha256
`5532b1227486a12e7c2716dd804be18b4f99baa4d77ccf99cc72d3422b6b3bf7`,
`libwebrtc.dll.lib` sha256 (unchanged)
`9b3f51567245cc1e03370ea9038a9534db7b5ca7addf45b276c01d46b182fb54`.
Linux `libwebrtc.so` sha256
`1bf348da556cc06113197c1da24772e9e7e139ff61ab1ca82a9165588a681d98` (78 exports:
the 65 before plus `RTCFieldTrials`, `RTCRtpFecProtection::Create`,
`LibWebRTC::InitializeWithFieldTrials` and the sized `operator delete`s; newest
glibc symbol 2.17; built from the whole patch, whose closed-window rule is
Windows-only code). The patch file's sha256 is
`28e2b026e4f96e35456b3403b543efe3716e9a9b7c2bc8c4090106da67c11efe`.

## What the custom build changes

Three patch files in this folder, ALL required, on top of the core patches
the wrapper itself carries in its `patches/` folder (the same set
webrtc-sdk/webrtc-build applies at m150): `add_libwebrtc_build_target.patch`
(wires the wrapper into the root `BUILD.gn`), `custom_audio_source_m150.patch`
(the `AudioTransport` additions the wrapper's custom audio source needs),
`allow_176k4_192k_shared_mode_formats.patch` (Windows: 176.4 and 192 kHz on the
recording rate ladder) and, on Linux, `fix_desktop_capture_compile.patch`. Apply
all four on both platforms (the Windows-only ones change nothing on Linux), then
ours.

`hollow-core-audio.patch` (m144) is retired: it was the wrapper's own
`custom_audio_source_m144.patch` minus that patch's one-line fix initialising
`audio_transport_factory_`; `custom_audio_source_m150.patch` replaces it.

**[`hollow-pulse-reinit.patch`](hollow-pulse-reinit.patch)** (Linux core, one
hunk in `modules/audio_device/linux/audio_device_pulse_linux.cc`). Upstream
`AudioDeviceLinuxPulse::Terminate()` sets `quit_` and `Init()` never clears it,
so after the module is terminated once (libwebrtc does that whenever the LAST
PeerConnection dies) the audio threads of every later `Init()` exit on their
first wake and `StartRecording()`/`StartPlayout()` time out at 10 s each
("failed to activate recording"): the silent Linux calls of issue #72. The
patch clears the flag before the threads spawn. Reproduced and proved with the
harness in [`adm_probe/`](adm_probe/) (Init, Terminate, Init, StartRecording:
21 ms, then 10010 ms and -1 before the fix; 3 cycles at 8 ms after). To run it,
copy that folder to `src/hollow_adm_probe/`, add `"hollow_adm_probe:adm_probe"`
to the root `BUILD.gn` default group, `ninja -C out/Linux-x64 adm_probe`, then
`./out/Linux-x64/adm_probe 3` inside a PipeWire or PulseAudio session (a
headless box needs one source: `pw-cli create-node adapter
'{ factory.name=support.null-audio-sink node.name=fake-mic
media.class=Audio/Source/Virtual object.linger=true }'`). Exit 0 = PASS. The
plugin's anchor PeerConnection (`flutter_webrtc_base.cc`) stays as belt and
braces. Upstream WebRTC main still carries the bug as of 2026-09-10.

**[`hollow-win-capture.patch`](hollow-win-capture.patch)** (Windows capture:
`modules/audio_device/win/audio_device_core_win.{cc,h}`,
`audio/audio_transport_impl.{cc,h}`, new `api/audio/hollow_loopback_reverse.h`
and `modules/audio_device/win/hollow_loopback_frames.h`; apply AFTER the
wrapper's `custom_audio_source_m150.patch` and
`allow_176k4_192k_shared_mode_formats.patch`, which edit the same files). The
legacy Windows audio device module created Microsoft's Voice Capture DMO
(`CLSID_CWMAudioAEC`) and reported it as a built-in echo canceller, and
`WebRtcVoiceEngine::ApplyOptions` swaps AEC3 for any built-in AEC whenever
`echoCancellation` is on ("Disabling EC since built-in EC will be used
instead"). The DMO's output is fixed at 16 kHz mono, so every Windows mic
reached the capture post-processor narrowband (rate 16000, nothing above
8 kHz). The patch:

1. Never creates the DMO: `BuiltInAECIsAvailable()` is false, AEC3 runs in
   the APM and capture runs at the device's own rate (48 kHz, three bands on a
   48 kHz mic; the APM's internal rate stays upstream's 32 kHz, so content
   reaches 16 kHz instead of 8). A mic whose shared-mode rate is off
   libwebrtc's ladder (88.2, 24, 22.05 kHz; 176.4 and 192 kHz are on it since
   m150), which only the DMO could open, is opened at 48 kHz with
   `AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM`.
2. Gives AEC3 the render endpoint's WASAPI LOOPBACK as its reference, as the
   DMO did: `HollowLoopbackReference` (in the device module) captures the
   endpoint Hollow plays to while playout runs (started after `StartPlayout`,
   stopped in `StopPlayout` and the destructor). `hollow::LoopbackFrames`
   turns any endpoint rate into 10 ms frames at 48 kHz in the playout mix's
   layout (FL/FR, `PushResampler`), so the reverse stream never changes format
   when the reference moves; an endpoint rate without a whole 10 ms frame
   (22.05 kHz) is never fed. The frames go through the process-wide hook in
   `hollow_loopback_reverse.h` to `AudioTransportImpl`, which skips
   `ProcessReverseStream` of its own mix only while the APM TAKES them: any
   refusal (an APM error, no transport) or a loopback without packets for
   120 ms makes its own mix the reference again at once. Without the loopback
   AEC3 only heard Hollow's own mix and cancelled nothing another process
   plays on the same speakers: other apps, the entire-screen share's voice
   render child, received share audio.

`loopback_probe/` proves the converter and the hook's contract (44.1 to
192 kHz to 48 kHz frames at level and pitch, 22.05 kHz never fed, 5.1 takes
FL/FR at full level, an APM error hands the reference back, the owner's
`Detach` clears it): copy the folder to `src/hollow_loopback_probe/`, add
`"hollow_loopback_probe:loopback_probe"` to the root `BUILD.gn` default
group, `ninja -C out/Windows-x64 loopback_probe`, run `loopback_probe.exe`
(exit 0 = PASS). Fleet proof on the PC: `v2h1_win_share_speaker` (real
speakers: the laptop's HD Audio speakers and a C920 webcam mic, quiet room),
echo ERLE energy / median in dB. Speakers at 48 kHz: plain call 45.2 / 45.3,
another app playing 44.6 / 43.1, entire-screen share with audio 46.3 / 43.6
(the DMO: 49.1 / 47.2, 42.6 / 40.8, 43.8 / 41.0). Speakers at 44.1 kHz:
39.4 / 44.4, 18.5 / 43.1, 34.2 / 43.1 (a few leaks of up to 0.4 s pull the
energy figure down), where the first loopback build, which fed 44.1 kHz frames
the APM refused, cancelled nothing (0.3 / 0.3). AEC3 on its own mix alone
gave 0.3 dB for another app and the share. `v2h1_win_duck` (#118) stays clean;
5.1% of a core against the DMO's 11.4%. Known weakness, shared in kind with
the DMO: on a zero-latency VIRTUAL output that loops digitally into the mic
(the VB-Audio cable rig, `v2h1_win_capture`) the loopback arrives no earlier
than the echo: echo ERLE energy 4.5 dB, the first gaps uncancelled before AEC3
settles (the DMO with AEC3 on top: 17.8).

**[`hollow-screencast.patch`](hollow-screencast.patch)** — the wrapper patch:

1. **`ScreenCapturerTrackSource::is_screencast()` returns `true`**
   (`src/internal/desktop_capturer.h`). Without it, desktop screen shares
   encode as *camera* video: denoising on, the QP quality scaler silently
   downscaling resolution, and none of the codecs' screen-content modes (VP8
   screen mode, VP9 screen tune, AV1 palette) active — the historical "blocky
   text" screen share. macOS/iOS/Android set this flag natively; the patch
   brings the Windows/Linux wrapper in line.
2. **`RTCVideoTrack::SetContentHint(kNone|kFluid|kDetailed|kText)`**
   (`include/rtc_video_track.h` + impl). Exposes the W3C contentHint so the
   app can switch text/motion encoding profiles at runtime. Reached from Dart
   via `Helper.setVideoContentHint` → plugin method `videoTrackSetContentHint`.
3. **Desktop-capturer null-safety** (issue #30). On any Wayland session
   `CreateWindowCapturer()` returns nullptr (the X11 fallback is skipped there
   and `allow_pipewire` was set for screens only) and the wrapper used to call
   `capturer_->Start()` on it, so opening the share picker SIGSEGV'd inside
   `libwebrtc.so`. A missing backend now becomes an empty source list /
   `CS_FAILED` start. The plugin additionally predicts what the session can
   produce (`flutter_screen_capture.cc`) so the crash never armed even against
   the pre-fix binaries.
4. **Wayland portal-first capture** (issue #30 follow-up — window sharing).
   `DesktopType` gains `kAnyScreenContent`, and `RTCDesktopDevice` gains an
   appended-virtual `CreateDesktopCapturer(DesktopType, int64_t source_id,
   bool show_cursor)` that builds webrtc's *generic* capturer
   (`BaseCapturerPipeWire` with `CaptureType::kAnyScreenContent`) without any
   media list: ONE xdg-desktop-portal prompt where the user picks a screen OR
   a window. `source_id` is the caller's restore-token bucket — webrtc's
   `RestoreTokenManager` banks the portal token under it, so re-sharing with
   the same id skips the portal prompt for the rest of the process lifetime,
   and a fresh id forces a fresh prompt. Reached from the plugin's
   `GetDisplayMedia` via the `wayland-portal:<generation>` deviceId sentinel.
5. **Desktop frames drawn from the frame itself, at one size** (issue #165,
   `src/rtc_desktop_capturer_impl.{h,cc}`). Upstream converted each frame
   with the SOURCE WINDOW'S CURRENT RECT as its width and stride
   (`GetWindowRect` on Windows), which stops matching the captured frame the
   moment a shared window is resized: the picture skews diagonally and libyuv
   can read past the frame. Frames are now read with their own size and
   `stride()`. The first real frame fixes the share's output size; a later
   frame of another size (resized, maximized, minimized to the GDI capturer's
   1x1) is scaled to fit inside it, aspect kept, with black bars, so the
   encoder never reconfigures mid-share. Output buffers come from a pool
   (8) and are never rewritten while an encoder or a renderer still holds
   them; when all are held (one stalled watcher's encoder queue can pin
   them) the frame gets a one-off buffer and a warning is logged at most
   every 10 s, so one slow watcher never freezes the preview or the other
   watchers. A capturer that fails for good (the
   window closed) still reports `OnError`; the plugin turns that into the
   `desktopCaptureEnded` event (not part of the binary). Upstream also kept
   one output buffer and reused it whenever the AREA matched, so a 1280x720
   share whose window turned 720x1280 was written past the buffer's end.
6. **The capture thread never waits on the signaling thread** (issue #166,
   same files). Upstream reported a paused, failed or resumed capture with a
   `BlockingCall` into the signaling thread, while the signaling thread
   destroys a stopped share's capturer (its track source dies there) and
   joins the capture thread: a share stopped while a PipeWire stream
   renegotiated its size froze both threads, and the app with them. Those
   reports are now posted, each holding a reference so the capturer outlives
   the observer call. `Stop()` ends the loop and waits out a capture already
   running before it returns, so no frame reaches a sink its owner tears
   down after it; every owner (`ScreenCapturerTrackSource`) calls `Stop()`
   before it drops its reference. `capture_state_` and `observer_` are
   atomic.
7. **`portable::vector` frees its array** (`include/base/portable.h`, a
   template, so the plugin compiles the same code from `include/`).
   Upstream destroyed a vector's elements but never `delete[]`d the
   array, so every vector the plugin got back
   (`video_tracks()`, `tracks()`, `stream_ids()`, `encodings()`, ...)
   leaked its array, and the copy assignment leaked the old one. The array
   is now freed by a function pointer the ALLOCATING library stored with it
   (`m_free`), because a vector made in libwebrtc dies in the plugin and the
   reverse (MSVC destroys a by-value argument in the callee), and the two do
   not share a CRT: libwebrtc links the static release CRT, a debug plugin
   the debug one, so a plain `delete[]` on the wrong side corrupts the heap.
   The move constructor also no longer leaves its source owning the same
   array. A fresh array is held by `new_array_guard` while its elements are
   copied or converted, so a throwing element (or converter) frees it
   (`vector` and `map` alike), and a throwing copy assignment leaves its
   target as it was. `portable::string`'s copy assignment skips a
   self-assignment, which used to free the buffer and then copy from it.
   This adds a member to `portable::vector` (24 bytes, was 16): the header
   and both binaries must change together, and nothing may pair the new
   header with an older binary.
8. **A stream lists each track once, as the caller's object**
   (`src/rtc_media_stream_impl.cc`). The native `AddTrack` runs the
   stream's `OnChanged` before it returns, and upstream `OnChanged` rebuilt
   `audio_tracks_`/`video_tracks_` from new wrapper objects; `AddTrack` then
   appended the caller's object too, so one `AddTrack` listed the track
   twice, and every change swapped the listed objects for new ones.
   `OnChanged` now keeps the wrapper already listed for a native track and
   makes one only for a new track, and `AddTrack` lists the caller's object
   in place of the one `OnChanged` made. `RemoveTrack` is unchanged
   (`OnChanged` already dropped the track). A remote stream's `OnChanged`
   runs on the signaling thread while the plugin reads the lists on its
   own: item 12 locks them.
9. **The voice chain's channel 0 reaches every capture channel**
   (`src/rtc_audio_processing_impl.cc`, #205). The capture post-processor
   (Hollow's voice chain) is handed `channels()[0]` only. A 48 kHz capture
   runs it on the APM's fullband buffer, which keeps the stream's channel
   count, so a stereo send (stereo Opus from the Music or Hi-Fi call
   quality, with a device WebRTC opens in stereo: every Windows mic since
   the DMO went in 0.15.1, a stereo Pulse source on Linux) carried the
   processed voice on the left and the unprocessed capture on the right,
   about 50 ms apart with DPDFNet: a doubled, "fake spatial" voice. The
   capture adapter now copies channel 0 to every other channel after the
   processor ran, so the voice stays mono end to end, as darwin's
   `CaptureGainProcessor.m` does; the render pre-processor's adapter copies
   nothing. Its `custom_processor_` also starts null (a processor-less
   adapter read an uninitialized pointer).
10. **The share's capture loop keeps its frame rate** (#201,
   `src/rtc_desktop_capturer_impl.{h,cc}`, `src/internal/hollow_frame_pacer.h`).
   The loop was "capture, then wait 1000/fps ms" on the capture thread, so
   its rate was the capture time plus a wait rounded up to the process's
   timer resolution: a 60 fps share ran about 32 fps at Windows' default
   15.6 ms and jumped toward 55 fps whenever something in the process held
   1 ms, so the rate swung with other software (a 30 fps share ran about
   21 fps). Captures now sit on absolute slots (`NextPaceSlot`: slot k due at
   start + k/fps; a slot more than half an interval past is skipped, never
   bunched), read from `PaceNowUs` (steady_clock, QueryPerformanceCounter on
   Windows). Never `webrtc::TimeMicros` there: on Windows it is
   `timeGetTime`, which moves in whole ticks (15.6 ms on a quiet machine), so
   slots would land up to a tick off. At every rate Windows waits on a
   high-resolution waitable timer (`CREATE_WAITABLE_TIMER_HIGH_RESOLUTION`,
   Windows 10 1803+), which leaves the timer resolution alone; Stop and the
   destructor wake that wait, so neither sits out an interval. Only where the
   timer cannot be made, or fails mid-share, does pacing fall back to the
   thread's delayed task, holding `timeBeginPeriod(1)` above 30 fps (30 and
   below keep the coarse waits, right on average). Whatever is taken is
   released in `EndPacing` on every end (Stop, the destructor, a failed
   capture's next turn, a restart), one release per take. Linux paces on the
   delayed task the same way (its waits are already fine-grained).
11. **A data channel's observer is read under its lock**
   (`src/rtc_data_channel_impl.{h,cc}`). Upstream wrote
   `webrtc::MutexLock(crit_sect_.get());`, which locks a temporary and
   releases it at once, and `OnMessage`/`OnBufferedAmountChange` took no
   lock at all, so `observer_` was read on the signaling thread while the
   plugin set it on its own. Every observer call now holds the lock, so
   `UnregisterObserver` returns only once a call in flight has ended (the
   plugin's observer only posts or sends, so holding the lock there waits on
   no other thread). `state_` is atomic (`state()` is read on any thread).
12. **A stream's track lists change under a lock**
   (`src/rtc_media_stream_impl.{h,cc}`). `OnChanged` (signaling thread,
   driven by the peer's renegotiation) swapped in new lists while the
   plugin copied them on the platform thread: a copy racing a reallocation
   read freed memory. `tracks_mutex_` guards both lists in every reader and
   writer; it is never held across a native stream call, and the wrappers a
   change drops are released after it.
13. **Windows.Graphics.Capture (WGC), wrapper #155 merged** (Windows,
   `src/rtc_desktop_capturer_impl.{h,cc}`, `include/rtc_desktop_device.h`,
   `include/rtc_desktop_capturer.h`). `RTCDesktopDevice::
   CreateDesktopCapturerWithOptions` takes `RTCDesktopCapturerOptions`:
   `show_cursor`, `focus_window` (raise a shared window at start; WGC reads a
   covered window, so it may be off there, and it is honoured off ONLY while
   WGC captures: the constructor turns it back on for any other window
   capturer, WGC's fallback included, which streams only what is on top),
   `allow_wgc_window_capturer`,
   `wgc_border_required` (borderless only where Windows grants it; the
   check waits up to 5 s on the calling thread, so Hollow keeps the border)
   and, appended by Hollow, `allow_wgc_screen_capturer` (WGC for screens;
   core m150 has the option, #155 exposed only windows). WGC frames go
   through item 5 like every other frame (#155's own converter is dropped);
   its backend, COM apartment and their teardown live on the capture thread
   (`BlockingCall` INTO the capture thread from the constructor, `Start` and
   the destructor; item 6 forbids only the reverse). WGC's frame pool is
   free-threaded, so item 10's waitable-timer wait pumps nothing. WGC never
   fails a window that is gone: its capture item's `Closed` event does not
   reach the capture thread (pumping that thread's Win32 messages each turn
   did not change it), and a window that is not "valid and visible" makes
   `GetFrame` hand out the last frame, so a closed window's share sent its
   last frame forever (Dec 20 fleet: `CaptureFrame` 0.0 ms at 60/s after the
   close). Each WGC window turn therefore first checks `IsWindow` on the
   source and, once the window is gone, fails `ERROR_PERMANENT` as the legacy
   window capturer does, which ends the share. A minimized or hidden window
   still exists and keeps its share.
   `IsCaptureBorderHidden` tells whether the border is off. New virtuals
   are appended after the existing ones (`CreateDesktopCapturerWithOptions`
   before item 4's overload: MSVC groups overloads, which both sides compile
   the same way since header and binary move together).
14. **Capture timing split** (same files). Every 10 s while a share runs the
   capture thread logs at warning level `Hollow capture timing: N captures
   in T s (R/s), K slots skipped; ms median/p90 late a/b, capture c/d,
   convert e/f, deliver g/h` (`(WGC)` when it captures with WGC): `late` =
   how far past its slot a capture began, `capture` = the backend's
   `CaptureFrame` (DXGI/WGC readback, cursor compose), `convert` = item 5's
   scale and I420 conversion, `deliver` = the hand-off to the track. It says
   where a share below its frame rate spends its time.
15. **A connection's native peer connection is handed out under a lock**
   (`src/rtc_peerconnection_impl.{h,cc}`). The plugin's Windows publish
   worker (upstream flutter_webrtc #2145) calls `AddTrack`/`AddTransceiver`
   on its own thread while the platform thread may run `Close()`, which
   dropped `rtc_peerconnection_` with no lock: a close handled before the
   worker reached the call made it call through null (the process died).
   `native_pc()` copies the pointer under `native_mutex_`, every
   `AddTrack`/`AddTransceiver` overload refuses (returns null) once it is
   gone, and `Close()` swaps it out under the same lock, then closes the
   native connection itself, so a worker still holding a reference keeps
   only a closed connection (after `Close()` it calls no observer). The lock
   is never held across a native call. `OnIceCandidate` (signaling thread)
   only null-checks under the lock: a reference taken there could become the
   last one and destroy the connection inside its own callback.
16. **A connection's data channel and remote stream members are locked**
   (`src/rtc_peerconnection_impl.{h,cc}`). `OnDataChannel` (signaling
   thread, a peer opening a channel) and `CreateDataChannel`/`Close()`
   (platform thread) all replaced `data_channel_`, and `OnAddStream`/
   `OnRemoveStream` changed `remote_streams_` while `Close()` and
   `remote_streams()` read it, with no lock: two threads replacing the
   reference released the old channel twice, and `CreateDataChannel` answered
   whatever the member held by then (a peer's channel, or a freed one).
   Both members now change only under `members_mutex_`; a replaced channel
   and removed streams are released after the lock (their release calls into
   the native objects), and `CreateDataChannel` answers the channel it made.
   It also takes the native connection through `native_pc()` and refuses
   (null) once `Close()` ran, as item 15's calls do (the plugin answers Dart
   with an error). Never held across a native call.

The probe in [`capture_probe/`](capture_probe/) proves items 5, 6 and 13
from the wrapper source itself (no display needed): copy the folder to
`src/hollow_capture_probe/`, add `"hollow_capture_probe:capture_probe"` to
the root `BUILD.gn` default group, `ninja -C out/Linux-x64 capture_probe`
(or `out/Windows-x64`), then run `capture_probe canvas`, `capture_probe
freeze 20` and `capture_probe inflight 20`, and on Windows the same with a
`wgc-` prefix (`wgc-freeze 20`: the capturer built with the WGC options, so
its backend and COM are made and freed on the capture thread). Exit 0 =
PASS. On the pre-#165 wrapper `canvas` crashes (the area-only reuse) and
`freeze` deadlocks; with item 5 alone `freeze` and `inflight` still
deadlock. The probe compiles the capturer's source inside its own file
(MSVC mangles a member's access into its name, so the `private`/`public`
trick needs both in one translation unit). Since m150 every probe's
`BUILD.gn` drops `//build/config/clang:unsafe_buffers` under clang, as the
wrapper target does (remove that line to build a probe in an m144 tree).

The probe in [`race_probe/`](race_probe/) proves items 11 and 12 with the
wrapper's real data channel and media stream code (a fake native channel, a
real `webrtc::MediaStream`): copy the folder to `src/hollow_race_probe/`,
add `"hollow_race_probe:race_probe"` (and on Linux
`"hollow_race_probe:race_probe_tsan"`, the same probe with its own code and
the wrapper files under ThreadSanitizer) to the default group, build, run
`race_probe dc-inflight` (deterministic: `UnregisterObserver` must wait out
a running observer call), `race_probe dc-stress 200000` and `race_probe
stream 3000` (one thread renegotiates 48 tracks in and out, another copies
the audio, video and whole lists; every copy must be a list `OnChanged`
published). Exit 0 = PASS; under `race_probe_tsan` any race report also
fails it. Mutation pass (Dec 19, hollowvm): each of the seven locks of items
11 and 12 taken out alone is caught (7/7; the video list copy only once the
reader copied it too). Against the m144
wrapper (built with `RACE_PROBE_OLD`, Dec 19) `dc-inflight` FAILS ("returned
while an observer call ran") and `stream 3000` crashed in 4 of 4 Windows runs
(access violation, fail-fast); item 11 and 12 pass 4 of 4. On Linux (the
m144 files on the m150 core) `stream` segfaulted and `race_probe_tsan`
reported 2 data races in `dc-stress` and 6 in `stream`; with items 11 and 12,
none. `pace_probe` fails its rate checks on the VirtualBox build VM (its own
sleeps jitter, as noted above) and passes on the PC.

The same probe proves item 16 with the wrapper's real connection code over
gmock's native connection (`//api:mock_peerconnectioninterface`):
`race_probe pc-dc 200000` (a peer's channels arrive on one thread while
another creates its own; each create must answer the channel it made),
`race_probe pc-streams 3000` (a peer's streams in and out while another
thread copies `remote_streams()`) and `race_probe pc-closed` (a closed
connection refuses a channel). On the item 15
wrapper all three crash on Windows (fail-fast, access violation) and Linux
(SIGSEGV, abort; `race_probe_tsan` reports races in `CreateDataChannel` and
`remote_streams()`), 3 of 3 runs each; with item 16 all pass, TSan clean.
Mutation pass (Dec 20, hollowvm): each of the four locks a peer's thread
meets, the answer from the member and the closed-connection refusal taken out
alone is caught (6 of 7). The lock in `Close()` survives by design: the
native close before it waits out the signaling thread, so no callback runs
while `Close()` takes the members.

The probe in [`publish_probe/`](publish_probe/) proves item 15 against a
vendored binary, built like `vector_probe` (below; `publish_probe/publish_probe.cc`,
on Linux also `-pthread`): `publish_probe closed` closes a connection, then
makes every publish call the worker makes (`AddTrack` and the four
`AddTransceiver` overloads) from another thread, each of which must be
refused; `publish_probe race 500` lets a worker publish while the main thread
closes after 0 to 2 ms. Exit 0 = PASS. Against the item 14 binaries (Dec 20)
both modes crash (Windows access violation, Linux SIGSEGV); with item 15
both pass. Mutation pass (Dec 20, hollowvm): each of the five refusals taken
out alone crashes `closed` (5/5). The lock itself has no probe that fails
without it (the release binary is not instrumented, and the window is a
pointer copy); its review is the proof.

`capture_probe window-close` proves item 13's closed-window rule: a WGC share of a
real window must report an error within 3 s of the window closing. It needs
WGC, so it runs only in an interactive desktop session (over ssh, session 0,
WGC is unavailable and it exits 3, "SKIP"); the same holds for the `wgc-`
modes, which over ssh silently run the legacy capturer. Without the check it
fails ("the share kept running after its window closed").

`capture_probe focus` proves item 13's focus rule: a window capturer told
not to raise its window keeps that only while WGC captures (Windows: WGC
used and the window left alone; the legacy capturer, and on Linux every
window capturer, raises it). The item 14 wrapper fails it ("the legacy
window capturer was told not to raise").

The probe in [`capture_channels_probe/`](capture_channels_probe/) proves
item 9 with the wrapper's real adapter inside a real APM (AEC3 on, as in a
call) and a marker processor: copy the folder to
`src/hollow_capture_channels_probe/`, add
`"hollow_capture_channels_probe:capture_channels_probe"` to the root
`BUILD.gn` default group, `ninja -C out/Windows-x64 capture_channels_probe`,
run `capture_channels_probe.exe` (exit 0 = PASS). On the item 8 wrapper both
48 kHz stereo cases FAIL (channel 1 unprocessed); 16 kHz and 44.1 kHz stereo,
48 kHz mono and a processor-less stereo stream pass either way.

The probe in [`pace_probe/`](pace_probe/) proves item 10 with the real
capture loop and a fake capturer that costs a set time per frame: copy the
folder to `src/hollow_pace_probe/`, add `"hollow_pace_probe:pace_probe"` to
the root `BUILD.gn` default group, `ninja -C out/Windows-x64 pace_probe`, run
`pace_probe.exe` (exit 0 = PASS). It asks 60 and 30 fps at the default timer
resolution and with 1 ms held elsewhere in the process, and checks the
delivered rate, its steadiness, that a high-resolution wait is held while a
share runs, that the timer resolution is left alone, and that every stop
releases it. It also checks that the pacing clock moves in microseconds and
the first slot is read from it (a `timeGetTime` reading falls on whole
milliseconds), that Stop returns at once from a 1 fps share's wait, and that
a timer failing mid-share falls back to bounded, coarse pacing holding 1 ms.
`pace_probe_period` (Windows) is the same probe with the
high-resolution timer unavailable, as before Windows 10 1803: the paired
`timeBeginPeriod(1)` above 30 fps, nothing at 30. `pace_probe_coarse` is the
RED for the clock: slots read from a clock stepping every 15.625 ms, as
`timeGetTime` does on a quiet machine, give 60.0 fps with a gap sd of 6 to
7 ms and gaps up to 31 ms (it fails the clock and steadiness checks; the
machine's own tick does not matter, since a machine where anything holds 1 ms
hides the fault). Built with `PACE_PROBE_OLD`
against the item 9 wrapper it fails the rates: 60 fps asked gave 32.4 fps at
the default resolution and 54.5 with 1 ms held elsewhere, 30 fps gave 21.4
and 28.3. Item 10 gives 60.0 and 30.0 at both (gap sd under 1 ms, also with
a 9 ms capture). On Linux, run it on real hardware or KVM: a VirtualBox
guest's own sleeps jitter by 10 to 36 ms (sd) and fail the steadiness checks
whatever the code (the build VM's binary passed on the OVH VM, Dec 14).

The probe in [`vector_probe/`](vector_probe/) proves items 7 and 8 against
a vendored binary, built the way the plugin is (system compiler, `include/`,
`lib/`): on Linux `clang++ -std=c++17 -DRTC_DESKTOP_DEVICE -I include
vector_probe/vector_probe.cc lib/libwebrtc.so -Wl,-rpath,$PWD/lib -o
vector_probe`, on Windows `cl /std:c++17 /EHsc /MDd /DLIB_WEBRTC_API_DLL
/DRTC_DESKTOP_DEVICE /I include vector_probe\vector_probe.cc /link
lib\libwebrtc.dll.lib` with the DLL beside the exe (the debug CRT turns a
wrong-heap free into an abort). Then `vector_probe 100000`; exit 0 = PASS.
With the item 6 headers and binaries the heap grows by about 1.1 KB a
round on Linux (1.5 KB under the Windows debug CRT): the leaked arrays.
With item 7 it grows by none, and a caller-side plain `delete[]` aborts on
`_CrtIsValidHeapPointer` in the debug build. Before the rounds it checks
item 8 (one audio track after one `AddTrack`, the listed objects are the
caller's through video adds and removes and 200 remove and re-add cycles)
and a `portable::string` self-assignment; the item 7 binary fails the
item 8 checks. Any change to `include/base/portable.h` re-runs the probe
under `/MDd` on Windows: a wrong-heap free passes everywhere else (one
glibc heap on Linux, a shared process heap under the release UCRT).

Related but *not* in the binary: the flutter_webrtc plugin's
`updateRtpParameters` (`common/cpp/src/flutter_peerconnection.cc`) must call
`parameters->set_encodings(params)` after mutating encodings — the wrapper's
`encodings()` getter returns copies, and without the write-back every
per-encoding field (`maxBitrate`, `minBitrate`, `scaleResolutionDownBy`, …) is
a silent no-op. That fix lives in the plugin source (in git), not here.

## DTLS at m150 (unpatched, upstream defaults)

The core offers DTLS 1.3 (`PeerConnectionFactoryInterface::Options::ssl_max_version`
defaults to `SSL_PROTOCOL_DTLS_13`; the wrapper's `SetOptions` leaves it) and
puts the hybrid group X25519MLKEM768 first: `CryptoOptions` starts classical and
every `PeerConnection` re-reads the default list with the real field trials,
where PQ is on unless `WebRTC-EnableDtlsPqc/Disabled/` is set (Hollow sets no
such trial). An end that offers less (m144, the relay's forwarder) settles on
what both support. Checked on this tree (hollowvm, Dec 19): `ninja -C
out/Linux-x64 peerconnection_unittests`, then
`--gtest_filter='*DtlsPqc*:*Dtls13*:*Dtls12*:*DtlsVersion*'`, 10 of 10 pass
(PQ negotiated with the trial on, DTLS 1.2 and 1.0 interop); live interop with
0.15.2 (m144) peers and the forwarder: the fleet lanes in the m1-webrtc report.

## Source pins (reproducibility)

| Component | Repo | Revision |
|---|---|---|
| WebRTC core | `https://github.com/webrtc-sdk/webrtc.git` | `45da21b2e48019b9b7c4ef158e73aad7cfb7793e` (WEBRTC_VERSION 150.7871.10) |
| C++ wrapper | `https://github.com/webrtc-sdk/libwebrtc.git` | `584149477d9c9232fc4ea47229d88a69e8201d10` (main) + `hollow-screencast.patch` |

These are the pins of webrtc-sdk/webrtc-build release `m150.7871.10`, which
flutter_webrtc 1.8.0 downloads; the libwebrtc repo's own tags stop at
m150.7871.07. Until Dec 19, 2026 Hollow built m144 (`aaeeee80`, wrapper
`be9743f` = pull request 138).

**Binaries and headers must always move together** — `SetContentHint` is a
vtable slot; a stock binary paired with patched headers (or vice versa) is
undefined behavior at runtime or a compile error. When extending the wrapper
API, append new virtuals at the **end** of the class so existing slot indices
stay valid.

**Never push Hollow patches to the upstream webrtc-sdk repos.** Keep local
wrapper clones without a configured remote (or with pushes disabled) so an
accidental `git push`/PR cannot leak the patch upstream.

## Build steps (Windows and Linux)

Requires ~30 GB disk, Python 3, git, curl. On Windows additionally Visual
Studio 2022 with the C++ workload and Windows SDK.

### 1. depot_tools + source checkout

```bash
mkdir libwebrtc-build && cd libwebrtc-build
git clone --depth 1 https://chromium.googlesource.com/chromium/tools/depot_tools.git
export PATH="$PWD/depot_tools:$PATH"        # Windows: $env:PATH = "$PWD\depot_tools;$env:PATH"

cat > .gclient <<'EOF'
solutions = [
  {
    "name"        : 'src',
    "url"         : 'https://github.com/webrtc-sdk/webrtc.git',
    "deps_file"   : 'DEPS',
    "managed"     : False,
    "custom_deps" : {},
    "custom_vars": {},
  },
]
target_os  = ['linux']    # or ['win']
EOF

# fetch the pinned core first (gclient cannot shallow-fetch a bare SHA):
git init src && git -C src remote add origin https://github.com/webrtc-sdk/webrtc.git
git -C src fetch --depth 1 origin 45da21b2e48019b9b7c4ef158e73aad7cfb7793e
git -C src checkout FETCH_HEAD
gclient sync --no-history --nohooks && gclient runhooks
```

Windows only, before any gn/ninja step:
`set DEPOT_TOOLS_WIN_TOOLCHAIN=0` and `set GYP_MSVS_VERSION=2022`.

Gotchas learned the hard way (2026-07-19 Linux bring-up):

- gclient cannot shallow-fetch a bare commit SHA from GitHub — clone the
  branch shallow, `git fetch --deepen=300` until the pinned commit exists,
  then check it out (and drop the `@pin` from `.gclient`; `managed: False`
  means gclient won't move your checkout).
- If GitHub is slow/flaky from the build box, set
  `git config --global http.version HTTP/1.1` and retry; or transfer an
  existing checkout over the LAN — after a cross-OS transfer run
  `git reset --hard` in EVERY repo (CRLF working trees read as dirty on
  Linux and gclient refuses to sync). Never `git clean` (it would delete
  the planted toolchain below).
- The clang + sysroot hooks can be pre-seeded offline: extract the clang
  tarball to `src/third_party/llvm-build/Release+Asserts/` and write the
  package version into `cr_build_revision` there; extract the sysroot to
  `src/build/linux/debian_bullseye_amd64-sysroot/` and write the exact
  download URL into `.stamp` inside it. Both hooks then no-op.

Windows, after the sync: write `src/build/util/LASTCHANGE.committime` by hand
(the commit time of the pinned core in Unix seconds, `git -C src log -1
--format=%ct`), else lld-link fails with "invalid timestamp" (a shallow
`--nohooks` checkout leaves it unset).

### 2. Patched wrapper, then the core patches

```bash
git clone https://github.com/webrtc-sdk/libwebrtc.git wrapper
cd wrapper && git checkout 584149477d9c9232fc4ea47229d88a69e8201d10
git remote set-url --push origin no_push
git apply /path/to/hollow-screencast.patch
cd ../src
# the wrapper's own core patches (add_libwebrtc_build_target also adds
# "//libwebrtc" to the root BUILD.gn's default group), then ours, in this order:
for p in add_libwebrtc_build_target custom_audio_source_m150 \
         allow_176k4_192k_shared_mode_formats fix_desktop_capture_compile; do
  git apply --ignore-space-change --ignore-whitespace ../wrapper/patches/$p.patch
done                                              # fix_desktop_capture_compile: Linux
git apply --ignore-whitespace /path/to/hollow-pulse-reinit.patch   # both
git apply --ignore-whitespace /path/to/hollow-win-capture.patch    # both
cd ..
# copy the wrapper INTO the WebRTC tree (exclude .git)
rsync -a --exclude=.git wrapper/ src/libwebrtc/      # Windows: robocopy wrapper src\libwebrtc /E /XD .git
```

### 3. Generate + build

**Do NOT use the wrapper README's Linux args** — its
`use_custom_libcxx=false use_rtti=true` combination breaks against modern
chromium's libc++-modules build machinery. Chromium's custom libc++ is fine:
the wrapper API deliberately uses its own portable string/vector types, so
the consuming plugin's stdlib never crosses the ABI. Since m150 the Linux
args start from webrtc-build's proven set (no clang modules, RTTI, PipeWire
and X11 on). `rtc_include_tests=true` is REQUIRED at m150 (the wrapper's
`libwebrtc_cpp_api_unittests` target needs `//test:test_main`), and
`rtc_use_h265=false` keeps the H.265 decoder of peer bitstreams out (Hollow
never negotiates H.265):

```bash
cd src
gn gen out/Linux-x64 --args='target_os="linux" target_cpu="x64" is_debug=false is_component_build=false rtc_use_h264=true rtc_use_h265=false ffmpeg_branding="Chrome" rtc_include_tests=true rtc_build_examples=false treat_warnings_as_errors=false use_llvm_libatomic=false use_custom_libcxx=true use_custom_libcxx_for_host=true use_clang_modules=false rtc_use_pipewire=true use_rtti=true rtc_use_x11=true'
ninja -C out/Linux-x64 libwebrtc
```

Windows:

```powershell
cd src
gn gen out/Windows-x64 --args='target_os=\"win\" target_cpu=\"x64\" is_debug=false is_component_build=false rtc_use_h264=true rtc_use_h265=false ffmpeg_branding=\"Chrome\" rtc_include_tests=true rtc_build_examples=false'
ninja -C out/Windows-x64 libwebrtc
```

### 4. Vendor the artifacts back into this folder

Copy into `packages/flutter_webrtc/third_party/libwebrtc/`:

- Windows: `out/Windows-x64/libwebrtc.dll` + `libwebrtc.dll.lib` → `lib/`
- Linux: `out/Linux-x64/libwebrtc.so` → `lib/`
- Any changed wrapper header (e.g. `wrapper/include/rtc_video_track.h`) → `include/`

Then delete the app's stale plugin build cache before rebuilding
(`build/windows/x64/plugins/flutter_webrtc/` on Windows), and commit the
binaries + headers together. The include folder is the wrapper's `include/`
whole (`rsync -a --delete`); m150 added `rtc_field_trials.h` and
`rtc_video_processor.h`.

Note: `../CMakeLists.txt` (the third_party bootstrap) detects the vendored
build and skips its stock-zip download — do not remove that guard; the stock
extract step would *replace* this folder.

Upstream 1.8.0's `FLUTTER_WEBRTC_LIBWEBRTC_DIR` (a libwebrtc built elsewhere)
is inert here: the bootstrap warns and keeps this folder unless the variable
names this very folder, since another binary under these headers is a vtable
and layout mismatch. Guard: `test/libwebrtc_vendored_guard_test.dart` (in the
app; it configures the real bootstrap with cmake when cmake is on PATH).
