# HOL-SEC-324: A second connection of a screen share could stay open after Stop sharing

```
ID:          HOL-SEC-324                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact H: on Windows and Linux someone who was
                                          allowed to watch could go on seeing the screen
                                          after the share ended; Exploitability L: a viewer
                                          with a modified app who also wins a race)
Category:    State not cleaned up (race)
Component:   lib/src/core/providers/call_provider.dart, voice_channel_provider.dart
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-19, C-22
Attacker:    someone who was allowed to watch the share, in a direct call or a voice room
Found:       2026-12-24 (hostile review of share sound as a real audio track)
Affected:    voice rooms v0.9.0-beta to v0.15.2-beta, direct calls v0.9.4-beta to
             v0.15.2-beta; run on v0.15.2, older tags by reading
Fix commit:  632e1f7d (direct calls), ac5853e1 (voice rooms) (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

When a viewer asks for a share again, for example in another size, the app closes that
viewer's connection and builds a new one. If two such requests came close together, both could
build one while the old one was still closing. The app remembered only the last. The other was
never closed, not by Stop sharing and not by the end of the call or by leaving the room.

Tests on the 0.15.2 code, with stand-ins for the network connections, showed that second
connection open and accepted after Stop sharing, in a direct call and in a voice room.

What it still carried is known from reading the code. On Windows and Linux the capture runs as
long as a connection uses it, so the picture would have gone on. On Android, iPhone and Mac the
capture itself stops with the share. The relay and a TURN server saw only encrypted traffic.

A regular app does not hold such a connection open. A modified one that was allowed to watch
could try for it, and how often it would win the race is not known.

## Fix

The place for a viewer's connection is checked again after the old one has closed, so two
requests leave one connection, and none is built while Stop sharing runs. Every open sound
capture of a share is kept in a list that Stop sharing and the end of the call empty.

## Residuals

A person who shares from 0.15.2 or older stays open to it until they update.

## Test

`share_sound_call_test`, group "nothing captures after Stop sharing" (two watches at once, a
watch that comes while Stop sharing or the end of the call still closes the connection), and
`share_leg_close_race_test` "two size changes at once leave no ingest behind".
