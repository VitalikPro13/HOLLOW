# HOL-SEC-320: A meeting guest could keep the other participants from connecting to each other

```
ID:          HOL-SEC-320                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact L: new connections, mute marks and repairs
                                          between the others are lost while it lasts,
                                          connected voices go on; Exploitability M: a guest
                                          admitted to the meeting, with a modified app)
Category:    Denial of service (shared limit spent by a third party)
Component:   rust/hollow_core/src/node/voice_seats.rs, voice_handler.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-ME-14
Attacker:    a guest who was let into the meeting
Found:       2026-12-23 (hostile review of a voice room fix)
Affected:    v0.12.0-beta to v0.15.2-beta
Fix commit:  c81f0a0c (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

When a device joins the voice of a meeting, each participant answers with its own place in it.
That answer went to the whole meeting, and each answer counts toward the limit on voice
signals its sender has at everyone else.

A guest whose app joined over and over, within its own limit, made every participant spend
theirs on answers. The offers, network candidates and mute marks the others sent to each other
were then dropped by that limit. People who came in could not connect, and a lost connection
could not be repaired. Voices already connected went on.

Two seated devices could start it without an attacker too, because each answer was treated as
a join of its own. The deliberate use was read from the code and not demonstrated.

## Fix

The answer to a join goes to the joining device alone, sealed to it, and is not answered
again.

## Residuals

A participant on 0.15.2 or older still answers to the whole meeting, and that spends its own
limit only.

## Test

Harness `seatlag_two_in_a_meeting_lose_no_offer_to_their_joins` and
`seatlag_three_in_a_meeting_lose_no_offer_to_their_joins`.
