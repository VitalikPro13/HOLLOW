# HOL-SEC-323: A screen share could reach the relay's forwarder without its own encryption

```
ID:          HOL-SEC-323                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact H: whoever runs the forwarder could see
                                          the shared screen; Exploitability L: it takes a
                                          new connection to the forwarder while the old one
                                          is still closing, and the forwarder's operator
                                          reading what passes)
Category:    Missing encryption layer
Component:   lib/src/core/providers/voice_channel_provider.dart,
             lib/src/core/services/frame_cryptor_service.dart, share_sframe.dart
Boundary:    TB-1 (client <-> relay)
Traces to:   R-ME-01, C-21
Attacker:    the operator of the relay whose forwarder carries the share, or a friend's
             app that forwards it, though that friend may watch the share anyway
Found:       2026-12-23 (hostile review of the fix for HOL-SEC-322)
Affected:    v0.10.0-beta to v0.15.2-beta, read in ten tags and run on v0.15.2
Fix commit:  ac5853e1 (an unsealed connection is never offered), e76b5a80 (a seal for each
             connection) (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

A share that goes through a forwarder is encrypted twice. The connection to the forwarder
ends there, and under it the picture is sealed with a key only the people in the room hold.

The app kept one seal per forwarder, under one name. When a new connection to a forwarder was
made while the old one was still closing, for example after a change of size or a lost
connection, the name was taken and the new connection got no seal. The forwarder could then
read the picture. The viewers behind it saw nothing, since their apps expect the seal. It
lasted until the next key change in the room.

A test on the 0.15.2 code showed such a connection offered without its seal. Nobody has seen it
on a real network, and how often it happened is not known.

## Fix

Each connection to a forwarder has a seal of its own. A connection that cannot be sealed is
never offered. It takes an answer only after its sealed offer has left, and it keeps its seal
until it is closed.

## Residuals

A person on 0.15.2 or older can still send a share this way until they update.

## Test

`share_leg_close_race_test`, among others "a new ingest stays sealed when the old one closes
late", "an ingest that fails to close keeps its seal", "an answer that arrives before our
offer left is ignored" and "a leave waits for an ingest still closing before the seals go".
