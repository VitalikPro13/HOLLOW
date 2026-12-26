# HOL-SEC-332: The microphone kept sending when its SFrame layer could not be set up

```
ID:          HOL-SEC-332                 Status: Fixed in the release after 0.15.3
Severity:    Low                         (Impact L: the voice lost one of its two layers of
                                          encryption and kept the other, which ends at the
                                          person called or the member of the room;
                                          Exploitability L: the native SFrame object has to
                                          fail to build, and nobody outside the computer is
                                          known to be able to cause that)
Category:    Cryptography, fail open
Component:   lib/src/core/services/frame_cryptor_service.dart (a failure became an answer
             nobody read), lib/src/core/services/voice_service.dart and
             lib/src/core/services/voice_channel_service.dart (every place that puts the
             microphone on a connection)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-28
Attacker:    none known: a local failure, not something a peer or the relay triggers
Found:       2026-12-25 (review of the fix for HOL-SEC-331, by reading the code)
Affected:    1:1 calls 0.3.1 to 0.15.3, voice rooms and meetings 0.9.0 to 0.15.3, every
             platform
Fix commit:  not merged yet
Disclosure:  published with the release that carries the fix
```

## Description

Hollow seals a voice twice. SFrame is the inner layer: in a 1:1 call its key travels through
the encrypted chat, and in a voice room it comes from the group's MLS key. DTLS-SRTP is the
outer one, which WebRTC sets up between two devices.

When the app could not build the SFrame part for the microphone, it wrote a line to the log
and sent the voice anyway, under DTLS-SRTP alone. Nothing on the screen said so. It could
happen when a call or a room connection was set up, after a microphone switch, and when the
microphone was sent again because the other side had closed its section. In a call it could
also happen after an ICE restart. HOL-SEC-331 is the same mistake for the camera.

Nobody new could listen. DTLS-SRTP runs from one device to the other even when the relay
carries the connection, so the relay and its TURN server saw only encrypted data, and the
media forwarder never carries a microphone. The other end was the person called or a member
of the room.

Three more cases came out of the work on the fix:

- After an ICE restart in a call the app took the SFrame part off the running microphone and
  then built a new one. The voice went out without it in between, for as long as that took.
- That repair looked up the microphone first and used it a moment later. If the microphone was
  switched in between, the new one could stay without SFrame. In our tests the repair also
  tried to seal a sender that no longer had a track, which crashes the app in the native code.
- In a voice room, a microphone went out without SFrame until the room's key arrived. Usually
  the app holds the key before it connects to anyone. Someone who has just joined a server
  waits for it, and in a room that never gets a key it never came. A 1:1 call had no such gap,
  because the app sets the key before it sends its connection details.

Room voices before 0.9.0 are outside this finding: SFrame did not work there at all until
issue #27 was fixed.

## Fix

A microphone now carries sound only under SFrame. Each service has one function that puts it
on a connection, and that function seals it before anything else happens. The SFrame part is
made before there is a key. WebRTC's own code drops every frame while the key is missing, so
the voice starts when the key arrives and nothing has to be negotiated again.

If the SFrame part cannot be built, the microphone comes off that connection. In a room the
other members keep hearing it. The app tries again after 1 second and after 4 more, then
builds a new connection once. After that it stops, and the person shows as muted to
themselves and to the others. A step on the way that fails or gives no answer for 20 seconds
counts as a failed try. In a 1:1 call unmuting starts another round. In a room it does so only
while nobody hears the person. When some members hear them and one does not, that member's
tile says "Connection lost" and nobody is muted; a new microphone or a new connection to that
member is what tries again.

After an ICE restart the app leaves the microphone's SFrame part alone. We read the source of
the WebRTC version we ship: a restart keeps the sender, its stream number and the encryption
attached to it. Taking it off was what opened the gap. That a restarted call still sounds
right on each platform is on our list of device checks.

## Residuals

- Someone on 0.15.3 or older keeps the old behaviour for the voice they send.
- In a room without a key, someone on 0.15.3 or older no longer hears a newer version. Until
  now they heard it without SFrame. Newer versions already refused to play such a voice
  (HOL-SEC-313).

## Test

`mic_seal_call_test`: "before there is a key nothing goes out in clear, and the key alone opens
the voice", the groups "a microphone that cannot be sealed is on no sender", "an ICE restart,
which keeps the sender and its cryptor", "a microphone on its way to its cryptor" and "a
microphone that is off for want of a cryptor".
`mic_seal_room_test`: the same for rooms, with "after a microphone switch, and the others hear
us on", "given up on while others hear us marks that member alone", and the group "an offer
that lands while our microphone is being sealed".
`mic_seal_provider_test`: "given up on, we read as muted on both ends".
`sframe_camera_gossip_test`: "every microphone sender goes through the one door that seals it".
