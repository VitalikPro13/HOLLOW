# HOL-SEC-296: On Windows and Linux a connected peer could corrupt memory by opening data channels or streams

```
ID:          HOL-SEC-296                 Status: Fixed in 0.15.2
Severity:    Medium                      (Impact H: heap corruption in the app, at least a
                                          crash; Exploitability L: the peer needs a WebRTC
                                          connection with the user and has to hit a narrow
                                          moment, and no exploit was tried)
Category:    Data race, use after free
Component:   packages/flutter_webrtc/common/cpp (our fork of flutter_webrtc, Windows and
             Linux): flutter_peerconnection.cc, flutter_data_channel.cc,
             flutter_webrtc_base.cc, flutter_webrtc.cc, flutter_common.cc
Boundary:    WebRTC callbacks driven by a remote peer
Traces to:   R-ME-18
Attacker:    anyone the user's app has a WebRTC connection with
Found:       2026-12-17 (hostile review of the fix for HOL-SEC-294, then a sweep)
Affected:    0.4.0 to 0.15.1 on Windows and Linux (0.3.1 was built from a copy outside the
             repository and cannot be checked)
Fix commit:  8d2d7f0f (0.15.2)
Disclosure:  published with 0.15.2
```

## Description

WebRTC runs its callbacks on its own signaling thread, and Dart's calls run on the app's
platform thread. Our plugin kept its data channels in a map that the signaling thread
wrote under a lock when a peer opened a channel, while the platform thread searched and
erased in it without that lock on every send, buffer check and close. The map of a peer's
media streams had the same flaw. Opening a channel also registered a message handler from
the signaling thread, in a table of the Flutter engine that has no lock.

A peer decides when it opens a channel or adds a stream, and the user's side of the race is
ordinary traffic. A hit leaves the map or the heap corrupted.

The sweep found three more flaws in the same code. A track the peer replaced could be freed
while a sender, a transceiver or a frame capture was using it. Channels that Dart never
closed were never freed, so a peer could leave some behind on every connection. A channel
that WebRTC refused was used as a null pointer, which crashed the app; that one needs our
own call to fail.

The races were shown in a test that runs the whole plugin over a stand-in for WebRTC. They
were not seen in a running app.

## Fix

The channel map and the engine's handler table are touched on the platform thread only. A
channel the peer opens is observed at once, so no early message is lost, and is added by a
task posted to the platform thread. The stream and track maps share a lock that is never
held over a call into WebRTC. Tracks and channels that were looked up are held by reference
while in use. Channels Dart never closed go with their connection, and a refused channel is
returned as an error.

## Residual

Both items left open in 0.15.2 are fixed in 0.15.3 (7b5f1346). A peer could still open any number
of channels inside one connection, which cost memory until that connection was disposed. A
connection that holds 16 channels now refuses the peer's next one. The plugin's observer of a
closed connection was never freed. It now goes with the connection.

The WebRTC library under the plugin had races of the same kind, which this fix did not touch.
They are HOL-SEC-329, fixed in 0.15.3.

## Test

`packages/flutter_webrtc/linux/test/run_native_tests.sh data-channels`, under
ThreadSanitizer and AddressSanitizer: six of its seven cases fail on the old code.
