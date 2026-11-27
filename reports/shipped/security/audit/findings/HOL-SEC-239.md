# HOL-SEC-239: a video texture was freed while the raster thread still read it

```
ID:          HOL-SEC-239                 Status: Fixed on security/hol-sec-239-linux-texture-race
                                         (embargoed until the release that ships it)
Severity:    Medium                      (Impact M: a use-after-free or a corrupted map in
                                          the desktop app's video renderer, seen as a crash
                                          when a share stops; Exploitability L-M: renderer
                                          churn a peer causes, e.g. turning a camera or a
                                          share on and off, plus a timing window)
Category:    Memory safety (native media plugin)
Component:   packages/flutter_webrtc/common/cpp/src/flutter_video_renderer.cc
             (VideoRendererDispose, OnFrame), common/cpp/src/flutter_common.cc
             (EventChannelState), linux/flutter/core_implementations.cc
             (TextureRegistrarImpl), linux/task_runner_linux.cc,
             windows/task_runner_windows.cc
Boundary:    TB-2 (a call or voice channel peer drives renderer creation and disposal)
Traces to:   R-ME-09
Found:       2026-11-27 (#166, a Linux crash on stopping a window share; the Windows
             half by the track's hostile review)
Affected:    every desktop client with the forked flutter_webrtc through 0.14.3
             (the Windows dispose pattern and the task runners came from upstream)
Fix commit:  (lead fills in)
Disclosure:  with the release that ships the fix
```

## Description

A desktop video renderer hands its pixels to the Flutter engine through a texture. The
engine looks the texture up without holding a reference and copies its pixels on the
raster thread, while Dart disposes renderers on the platform thread and WebRTC threads
deliver frames and size events. Several pieces did not hold up under that threading:

- Linux: `VideoRendererDispose` unregistered the texture and freed the renderer and the
  texture object at once, so a copy in flight read freed memory. The wrapper's texture
  table was read from WebRTC threads (every frame marks its texture) without a lock.
- Windows: the dispose callback erased the renderer from the plugin's map, and the Windows
  engine runs that callback on the raster thread. The map was then changed on two threads,
  the renderer's destructor tore its event channel down on the raster thread (the
  messenger's handler table is not locked), and a second dispose before the callback ran
  erased the same entry twice.
- Every desktop: a new track's first frame replaced the pixel buffer struct the engine was
  still reading; the renderer's pixel array was freed with `delete` instead of `delete[]`
  (found by the Linux AddressSanitizer run of the new tests); the event channel's state was read and reset on different threads without
  a lock, and events queued before Dart listened could reach Dart after a newer event.
- Both task runners ran queued tasks while holding their queue lock, so a task that waited
  on a WebRTC thread that was itself posting a task deadlocked the platform thread, and a
  task that posted a task (Linux) deadlocked on its own lock.

## Fix

`VideoRendererDispose` stops the track, drops the renderer's last frame, takes the renderer
out of the map at once on the platform thread (a second dispose finds nothing and is
answered with an error), and hands its last reference to the registrar's callback, which
posts the release to the platform thread's task runner. The Linux registrar locks its
table and runs that callback from the main loop 2 s after the engine stops looking the
texture up, releasing the texture object then; 2 s is a margin over a copy that takes
milliseconds, not a guarantee against a stalled GPU. The pixel buffer struct is made once
per renderer and never replaced, and the pixel array is held as an array. The event channel state is locked, and while listen hands
the queued events over (outside the lock) a newer event joins the queue behind them. Both
task runners take a task under the lock and run it without it; on Linux a task posted from
inside a task runs after it, in order.

## Test

`packages/flutter_webrtc/linux/test/run_native_tests.sh` builds
`texture_registrar_race_test.cc` with the real plugin sources (renderer manager, event
channel, Linux registrar, Linux task runner) against a fake engine that keeps the real
engine's threading, under ThreadSanitizer and AddressSanitizer: modes `race`, `lifetime`,
`events`, `order` (the review's failing test), `renderer` (a disposed renderer outlives a
copy in flight, hands out no frame, dies on the platform thread), `firstframe`,
`winrenderer` (a Windows-style registrar that runs the callback on its raster thread:
churn, a double dispose, every release on the platform thread) and `runner`. Each rule has
a mutant the suite kills (`.team/mutate2.py` on the track). The Windows task runner change
is covered by the Windows build and the `regress_voice3` fleet, not by a unit test.

## Residual

The 2 s Linux release delay is a margin, not a proof; a GPU stall longer than that could
still read a released texture. A raster callback that lands after the plugin itself is
destroyed (app exit) reaches a freed task runner, as the old Windows callback reached the
freed manager. Dart's `RTCVideoRenderer.dispose` still sets its disposed flag after its
await, so two overlapping disposes now get an error answer from the second instead of a
double erase.
