# HOL-SEC-331: A 1:1 call kept sending the camera when its SFrame layer could not be set up

```
ID:          HOL-SEC-331                 Status: Fixed in the release after 0.15.3
Severity:    Low                         (Impact L: the camera lost one of its two layers of
                                          encryption and kept the other, which ends at the
                                          person called; Exploitability L: the native SFrame
                                          object has to fail to build, and nobody outside
                                          the computer can cause that)
Category:    Cryptography, fail open
Component:   lib/src/core/services/voice_service.dart (every place that puts the camera on
             the call's connection, and the repair after an ICE restart),
             lib/src/core/services/voice_channel_service.dart (closing a room connection)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-13
Attacker:    none known: a local failure, not something a peer or the relay triggers
Found:       2026-12-25 (work on the camera quality setting, and its review)
Affected:    0.14.0 to 0.15.3, every platform
Fix commit:  not merged yet
Disclosure:  published with the release that carries the fix
```

## Description

Since 0.14.0 a 1:1 call seals camera frames twice. SFrame is the inner layer, with a key the
two people exchange over their encrypted chat. DTLS-SRTP is the outer one, which WebRTC sets
up between the two devices.

When the app could not build the SFrame part for a camera, it wrote a line to the log and
sent the camera anyway, under DTLS-SRTP alone. The screen showed the camera as on. Voice
rooms already turned the camera off in that case (HOL-SEC-276). Calls between two people did
not.

Nobody new could watch. DTLS-SRTP runs from one device to the other even when the relay
carries the call, so the relay and its TURN server saw only encrypted data. The other end is
the person who was called and was meant to see the camera. From reading the code, their app
should drop frames that lack the inner layer, so they most likely saw a black picture. We
have not reproduced that on real devices.

The review found three more ways to the same state in a 1:1 call:

- After an ICE restart the app removes the camera's SFrame part and builds a new one. A
  failure there was ignored too.
- That repair picked the camera's sender first and used it a moment later. If the camera was
  switched in between, the new one could lose its SFrame part.
- A camera was added to the connection a moment before it was sealed. An offer from the other
  side answered in that moment could let it out early.

A voice room had one such gap, for the microphone as well. If someone left and came back while
their old connection was still closing, the end of that close removed the SFrame parts of the
new connection. The person at the other end of it is a member of the room.

## Fix

A camera is now sealed or it is off. Every way of putting it on a connection goes through one
function per service, which seals it before doing anything else, and one camera change runs at
a time. If the seal fails, the camera comes off the connection before it is offered and the
button shows it as off. Until there is a key, no camera is sent at all: a voice room sends it
once the key arrives.

The app holds back its own offers and answers while a camera is between being added and being
sealed. An ICE restart no longer touches the camera's SFrame part. The WebRTC source shows
that a restart keeps the camera's sender and the encryption attached to it, so replacing it
only opened the gap. A room connection that closes late no longer touches the one that
replaced it.

## Residuals

- Someone on 0.15.3 or older keeps the old behaviour for the camera they send.

## Test

`camera_mode_call_test`: the groups "a camera that cannot be sealed is off, never out in
clear", "after an ICE restart", "a camera that is on its way to its cryptor" and "a camera sent
again after its section was lost", and "without a key there is no camera".
`camera_mode_room_test`: the groups "a camera on its way to its cryptor" and "before the room
has a key", and "a leg that closes slowly takes no seal off the next one".
`sframe_camera_gossip_test`: "a room has one door for camera senders, and descriptions wait for
it", "every camera sender and receiver of a 1:1 call is bound".
