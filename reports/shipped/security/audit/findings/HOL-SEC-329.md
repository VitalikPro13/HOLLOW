# HOL-SEC-329: On Windows and Linux a connected peer could crash the app through the WebRTC library

```
ID:          HOL-SEC-329                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact H: heap corruption in the app, at least a
                                          crash; Exploitability L: the peer needs a WebRTC
                                          connection with the user and has to hit a narrow
                                          moment, and no exploit was tried)
Category:    Data race, use after free
Component:   the C++ layer of libwebrtc that our plugin calls on Windows and Linux
             (packages/flutter_webrtc/third_party/libwebrtc): rtc_media_stream_impl.cc,
             rtc_peerconnection_impl.cc, rtc_data_channel_impl.cc
Boundary:    WebRTC callbacks driven by a remote peer
Traces to:   R-ME-18
Attacker:    anyone the user's app has a WebRTC connection with
Found:       2026-12-19 (move to a newer WebRTC), 2026-12-20 (hostile review of it)
Affected:    0.3.1 to 0.15.2 on Windows and Linux. 0.3.1 was built from a copy of the plugin
             outside the repository, with the same version number as in 0.4.0
Fix commit:  b1d33161, 444b90d6 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

HOL-SEC-296 fixed races in our plugin. This is the same kind of flaw one layer down, in the
C++ code between the plugin and WebRTC. That code comes from an open source project and had the
races before Hollow used it. The fix in 0.15.2 did not touch it.

WebRTC runs its callbacks on a thread of its own, and the plugin works on the app's platform
thread. Two places could be hit by a peer:

- When a peer adds or removes tracks in a call, the callback builds the stream's track lists
  anew. The plugin copied those lists at the same time with no lock, so it could read memory
  that was already freed.
- When a peer opened a data channel at the moment the app opened one, both threads replaced the
  same reference. The old channel could be released twice.

In both the peer picks its own moment, and the user's side is ordinary traffic. The observer of
a data channel had a lock that locked nothing. We found no way to reach freed memory through
that one and fixed it along with the rest.

A test program that runs this code outside the app crashed on both. The track lists as released
crashed it in 4 of 4 runs on Windows and in the run on Linux. The data channel code, unchanged
since 2023, crashed it in every run on both. Nobody has seen either in the running app. macOS,
iPhone and Android use other code.

## Fix

The track lists, the data channel reference and the list of remote streams change only under a
lock, which is never held over a call into WebRTC. What a change replaces is released after the
lock. Opening a data channel returns the channel that was made, and is refused once the
connection is closed. An observer is called only under its lock. The libraries shipped for
Windows and Linux were rebuilt with it.

## Residuals

People on 0.15.2 or older stay open to it until they update.

## Test

`race_probe` with `stream`, `dc-inflight`, `dc-stress`, `pc-dc`, `pc-streams` and `pc-closed`,
on Windows and Linux and under ThreadSanitizer on Linux. The old code crashes or fails in every
mode except `dc-stress`, where ThreadSanitizer reports its races. The fixed code passes all
six. Each lock was taken out in turn, and the probes noticed all but one: the lock in the
connection's close, where WebRTC has already ended its callbacks.
