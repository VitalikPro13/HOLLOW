# HOL-SEC-294: On Mac and iPhone, closing a data connection at the wrong moment could corrupt memory

```
ID:          HOL-SEC-294                 Status: Fixed in 0.15.2
Severity:    Medium                      (Impact H: heap corruption in the app, at least a
                                          crash; Exploitability L: the peer needs a WebRTC
                                          connection with the user and has to hit a narrow
                                          moment, and no exploit was tried)
Category:    Use after free, data race
Component:   packages/flutter_webrtc/common/darwin (our fork of flutter_webrtc, macOS and
             iOS): FlutterRTCDataChannel.m, FlutterRTCPeerConnection.m, FlutterWebRTCPlugin.m
Boundary:    WebRTC callbacks driven by a remote peer
Traces to:   R-ME-17
Attacker:    anyone the user's app has a WebRTC connection with
Found:       2026-12-17 (a crash report from 2026-12-13, then a hostile review)
Affected:    0.4.0 to 0.15.1 on macOS and iOS
Fix commit:  1308e944 (0.15.2)
Disclosure:  published with 0.15.2
```

## Description

When two people connect to each other at the same moment, one side drops the connection it
had just started. On December 13 the Mac app aborted at that point, inside Flutter's own
task runner.

Two flaws in our plugin could cause it. Events from a data channel were handed to Dart from
WebRTC's signaling thread, which read the channel's event sink and queue while the main
thread freed them. And a closed channel was released while one of its WebRTC callbacks could
still be running. The stock WebRTC library writes to the channel's adapter after such a
callback returns, so that write landed in freed memory.

A peer can provoke both by opening, filling and closing data channels, or by dialling at the
same time as the user.

Outside the app, the old plugin gave the exact signature of the December 13 crash in 4 of 22
runs and crashed in other ways in 9 more. The crash report holds no heap, so it cannot prove
that this was the cause that day.

## Fix

A channel's event sink and queue are used on the main thread only. A closed channel stays
on its connection until WebRTC reports it closed and its last callback has ended. The other
channels go only after the connection has closed, which ends every callback first. The
channel, track and stream dictionaries are locked, and every other event sink that another
thread reads is atomic. A connection that already holds 16 channels refuses the peer's next
one, so a peer cannot grow the app's memory that way.

## Residual

None since 0.15.3 (7b5f1346). In 0.15.2 the limit of 16 channels existed on macOS and iOS only,
so on Android, Windows and Linux a connected peer could still cost the app memory until the
connection closed. The event handler of a closed connection was never removed either, so that
connection object stayed in memory until the app quit. Now every platform has the limit, and
closing a connection removes its event handlers and lets its channels go.

## Test

`packages/flutter_webrtc/linux/test/run_native_tests.sh event-race-darwin` runs the real
plugin classes against the real WebRTC library. It counts channels freed inside one of their
own callbacks. The released plugin let go of the channel during a callback in 25 of 25
closes, the fixed one in none of 83,793.
