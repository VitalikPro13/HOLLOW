# HOL-SEC-274: unbounded media sections in an inbound voice or call offer

```
ID:          HOL-SEC-274                 Status: Fixed in 0.14.4
Severity:    Medium                      (Impact M: every member a hostile participant has
                                          a leg to holds a transceiver per media section of
                                          its offer for the leg's life, about 1 MB each on
                                          desktop, 400 to 600 sections in one 64 KiB offer:
                                          memory exhaustion, an iPhone jetsam, and a track
                                          event with SFrame setup per section;
                                          Exploitability M: any seated server member, any
                                          admitted meeting guest, any DM friend)
Category:    Resource exhaustion
Component:   rust/hollow_core/src/node/sdp_gate.rs (new), node/voice_handler.rs
             (emit_vc_sdp_signal, emit_vc_screen_sdp_signal, the Call SDP arms),
             node/swarm.rs (the Olm VC SDP arms, RtcOffer/RtcAnswer, the forwarder
             answers), forwarder/engine.rs, lib/src/core/services/sdp_sections.dart and
             the Dart lanes that apply a remote description
Boundary:    TB-3 (peer <-> peer, signals over the relay)
Traces to:   R-ME-11
Attacker:    P-03 a seated member, an admitted meeting guest or a DM friend
Found:       2026-11-29 (hostile review of the #176 memory leak track)
Affected:    every client since voice channels, through 0.14.3
Fix commit:  1658af7b4
Disclosure:  published with 0.14.4
```

## Description

Nothing bounded how many media sections ("m=" lines) a peer's offer or answer
opened. The node checked only that the sender sat in the call and that the SDP
was under 64 KiB, and the app applied the description as it came, on voice
channel legs, meetings, DM calls, screen shares and data channels. Every
section of an applied offer becomes a transceiver on our side, and every later
offer on that leg must repeat it, so the transceivers live as long as the leg.
The #176 soak measured about 0.9 MB per idle transceiver on the listening side.
One offer of 64 KiB carries 400 to 600 sections, so a single participant could
add several hundred megabytes to every member it had a leg to. Each section the
sender may send on also fires a track event, which rebuilds a frame cryptor
and walks the speaking poll's stats.

An honest peer on 0.14.3 or older grows its leg by one section per mic re-capture (the leak
#176 fixes), so after a long session it carries 50 to 120 idle sections. A plain
drop at a low cap would have left such a peer's offer unanswered and its leg
silent.

## Fix

One gate in the node, `node::sdp_gate::refusal`, judges every inbound SDP before
it reaches Dart or the embedded forwarder: over 64 KiB, more than 64 media
sections, or more than 32 that are not rejected (port 0 without a bundle-only
attribute as libwebrtc reads one: `a=bundle-only` followed by the end of the line,
`:` or a space; the Rust and Dart parsers read the same shared vectors). Every
arm asks it: the voice channel SDP arms over MLS and Olm
(the Olm arms now call the shared handlers), screen share offers and answers, DM
call and call screen SDPs, data channel offers and answers, the forwarder's
ingest answer and egress offer to a client, and the forwarder engine's ingest
offer and egress answer.

A refused voice leg or DM call description is never applied. The node hands the
app `sdp_over_cap` instead (the signal type only, no SDP), and the app rebuilds
the leg: a voice channel member that dials redials, the other side sends
`leg_restart`, a DM call rebuilds its media session. A fresh connection has a
few sections, so an honest peer on 0.14.3 or older keeps its voice and is rebuilt about once
every 30 mic re-captures. The rebuilds a peer can cause are spaced by
`RebuildBackoff`: the first runs at once, each further one waits twice as long
(30 s, then 60 s, up to 5 minutes), and a quiet 10 minutes starts over, so a
hostile peer gets one rebuild per growing interval and never a loop. Share,
data channel and forwarder SDPs over the cap are dropped: an honest one never
comes near it.

The app checks the same numbers before every `setRemoteDescription` of a peer
description (`sdp_sections.dart`, a source test pins both copies to the same
constants), so a description that reached Dart some other way is refused too.

The numbers: an honest leg holds the shared audio section, a camera, at most one
retired mic section waiting for its stop, and, if gossip forwarding is ever
turned on, one section per forwarded voice (15 in a full mesh of 16), well under
32 live. Rejected sections stay in later offers until a new transceiver recycles
their slot, so the total allows 64.

## Test

`node::sdp_gate::tests::an_sdp_over_either_section_cap_is_refused` and
`counts_every_section_and_the_live_ones` pin the gate;
`node::voice_handler::tests::an_sdp_over_the_section_cap_never_reaches_a_peer_connection`
drives every voice channel and DM call arm with a 33-section SDP (Dart hears
`sdp_over_cap` without the SDP; share legs and non-participants hear nothing);
`every_inbound_sdp_arm_asks_the_section_gate` checks each arm in `swarm.rs` and
the forwarder engine asks the gate, and `the_dart_mirror_names_the_same_caps`
pins the Dart constants. In Dart, `test/sdp_section_cap_test.dart` checks the
mirror and the spacing, that an over-cap description never reaches a voice leg
and causes exactly one rebuild however many arrive, and that a scripted 0.14.x
peer re-capturing 38 times keeps its voice through one rebuild, dialing or not;
`test/voice_mic_section_test.dart` covers the DM call.
