# HOL-SEC-333: A mute during a microphone switch did not reach every microphone

```
ID:          HOL-SEC-333                 Status: Fixed in the release after 0.15.3
Severity:    Low                         (Impact M: people who were already in the call or
                                          room heard someone who read as muted;
                                          Exploitability L: the mute has to land while the
                                          app swaps two microphones, and nobody outside the
                                          computer can cause that)
Category:    Privacy, a control that did less than it showed
Component:   lib/src/core/services/voice_service.dart (the switch in a 1:1 call),
             lib/src/core/services/voice_channel_service.dart (the switch in a voice room)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-28
Attacker:    none: a race on the person's own computer
Found:       2026-12-25 (work on the fix for HOL-SEC-332, by reading the code)
Affected:    0.8.0 to 0.15.2, 1:1 calls, voice rooms and meetings, every platform
Fix commit:  not merged yet
Disclosure:  published with the release that carries the fix
```

## Description

Picking another microphone in the middle of a call replaces the audio track. For a short time
the app holds two of them, the old one and the new one, and muting has to switch off both. It
switched off only the one the app counted as current. Releasing the push-to-talk key goes
through the same function and had the same gap. Some changes to noise suppression reopen the
microphone too.

In a 1:1 call the current one was still the old track until the swap was done. The new track
had been opened before the mute and stayed on. Once the swap finished, the other person heard
the microphone while the screen said muted, and this lasted until the next mute or unmute.
The mute had to fall into the swap itself, which is a few steps in the WebRTC library.

In a voice room it was the other way round. The new track became the current one first, and
then the app went through the members and swapped the track for each in turn. A mute in that
time left the old microphone on for everyone the app had not reached yet. It ended when their
turn came, so the gap grew with the number of people in the room.

Only people who were already in the call or the room could hear it. We found this in the
source and reproduced it in our tests. Nobody has reported it, and we have not timed it on
real devices.

## Fix

In a call the mute state is applied again at the moment the new microphone takes over. In a
room a mute now also covers the microphone that is being replaced, and one that WebRTC
refuses to remove from a connection.

## Residuals

- Someone on 0.15.2 or older keeps the old behaviour for their own microphone.

## Test

`mic_seal_call_test`: "a mute that lands during a switch holds for the new one", at four
moments of the switch.
`mic_seal_room_test`: "a mute during a microphone switch holds on the legs it has not come to
yet", and "keeps it live" in the group "a leg that will not let go of the old microphone".
