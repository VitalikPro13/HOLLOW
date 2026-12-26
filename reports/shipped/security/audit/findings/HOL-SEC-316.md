# HOL-SEC-316: A restricted voice room could be sealed with the key of the whole server

```
ID:          HOL-SEC-316                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact H: a screen share in a restricted room
                                          could be opened by someone who is not in it;
                                          Exploitability L: it takes the operator of the
                                          relay together with the key any member of the
                                          server holds, a share that goes through the
                                          relay's forwarder, and a moment nobody outside can
                                          cause)
Category:    Wrong key selection
Component:   lib/src/core/providers/voice_channel_provider.dart, event_provider.dart
Boundary:    TB-1 (client <-> relay)
Traces to:   R-ME-23, C-14, C-21
Attacker:    the relay's operator, holding the key of the server as one of its members or
             from one
Found:       2026-12-22 (sweep after HOL-SEC-317)
Affected:    v0.7.0-alpha to v0.15.2-beta
Fix commit:  96894319 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

A voice room that only some members may see has its own encryption key. To decide which key a
room needs, the app looked at the channel list of the server on screen. With another server
or a direct message open, the room was not on that list, so it counted as an open one. At the
next key change the app sealed that person's voice, camera and shares with the key every
member of the server has. Before 0.9.0 it happened with the room's own server open as well.

In practice people noticed it as silence. The others in the room could not open that voice
until the app repaired the key, about 19 seconds in a test.

The exposure is narrower. Voice, cameras and direct shares travel straight between the
people in the room under a second layer of encryption, so an outsider had nothing to open. A
share that went through the relay's forwarder ends that second layer at the relay. Its
operator, with the server's key, could have opened the share for as long as the wrong key was
on.

## Fix

One place sets a room's key now. It asks the node about the room's own server, whatever is on
screen, and a room it cannot look up counts as restricted. An older answer never lands after a
newer one. A room that is restricted or opened while people sit in it changes key with it.

## Residuals

Members on 0.15.2 or older still do it to their own voice and shares until they update.

## Test

`vc_room_key_test`, among others "a server key arriving never seals it", "the first key at
join is its own or none", "a heal never reaches for the server key" and "a room we cannot look
up takes no server key". In the app a room kept its own key when a third person joined.
