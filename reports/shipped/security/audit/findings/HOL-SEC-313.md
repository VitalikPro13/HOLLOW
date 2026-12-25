# HOL-SEC-313: A voice sent under an undeclared sender id ignored deafen, volume and encryption

```
ID:          HOL-SEC-313                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: a participant could keep playing for a
                                          listener who deafened or silenced them, and shows
                                          as muted meanwhile; Exploitability M: any
                                          participant of a call, voice room or meeting, with
                                          a modified app)
Category:    Access control (control bound to a name the peer chooses)
Component:   lib/src/core/services/remote_audio_guard.dart (new), voice_service.dart,
             voice_channel_service.dart; the native silenceReceivers call in
             packages/flutter_webrtc
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-04, C-21
Attacker:    a participant of a direct call, a voice room or a meeting
Found:       2026-12-22 (work on share sound as a real audio track)
Affected:    v0.3.1-alpha to v0.15.2-beta
Fix commit:  e2a871f0 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

When a voice connection is set up, each side names the sender id its voice will carry. Our
volume, our deafen and the SFrame decryptor all follow that id. The engine also plays sound
that arrives under an id nobody named, and gives it a stream of its own at full level.

A modified app could name one id and send under another. The listener heard it while
deafened, with that person's volume at zero, and without the SFrame layer. The connection
itself stays encrypted between the two devices, so neither the relay nor a TURN server could
use this. The listener's only way out was to leave.

It was measured in the app on Linux in rooms and in DM calls. Meetings share the code.

HOL-SEC-190 was another way to the same result. That one went through the track id.

## Fix

Every description of a voice connection passes a guard before the engine sees it. A new
sound section starts silent, and it plays only while the far end names one sender id for it
and a decryptor of ours sits on it. The ids the app acts on are its own, never the peer's. A
description the guard cannot read, or a section it cannot silence, fails the connection.

## Residuals

Members on 0.15.2 or older stay open to it until they update.

## Test

`remote_audio_guard_test`, `remote_audio_guard_edges_test`, `voice_leg_audio_guard_test`
and `voice_opens_test` on the services' real paths, and the native case `silence` in
`run_native_tests.sh data-channels`.
