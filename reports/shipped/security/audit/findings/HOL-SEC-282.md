# HOL-SEC-282: A new server's posts were priced as the biggest server's until the first tick

```
ID:          HOL-SEC-282
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Low         (Impact L: the owner's own frames wait behind its own burst, a
                         join answer included, for minutes; nothing is lost, the relay
                         never trips; Exploitability L: needs the owner itself to post
                         thousands of messages within 30 s of creating the server)
Category:    Availability (client pacing against the relay's circuit breaker, design G2)
Component:   rust/hollow_core/src/node/room_bounds.rs, node/sync_handler.rs
             (handle_create_server), node/relay_pace.rs
Boundary:    TB-1 (our own device's writes)
Traces to:   R-RS-27, design_G2_breaker.md section 5 (H3)
Attacker:    none; the owner's own burst
Found:       2026-12-05 (track e15-t8, harness re-measure `t8_remeasure_history_sync`)
Affected:    every client since the pacer shipped (0.13)
Fix commit:  pending (track e15-pace30)
Disclosure:  private until the 0.15 release
```

## Description

The client pacer prices a broadcast into a room by the node's device bound for it
(`WsCommand::RoomBound`), and a server-shaped room it has no bound for as the biggest
server (1,536 devices, 1,729 W a post). The node told ws_client its bounds only on connect
and on the 30 s tick, so for up to 30 s after `CreateServer` every post into the new room
cost the biggest server's price. In the T8 re-measure 10,000 posts sent right after creation
held the owner's later frames, a joiner's join answer among them, past two minutes, and the
join parked.

## Fix

`handle_create_server` tells ws_client the new room's bound before the room's join and
first frame (`room_bounds::send_founded`), from the same formula the tick uses (each
member's devices, at least one, and ours again): at creation the only member is our own
identity. This never prices below the relay. The id is fresh and self-certifying (our
master key and the founding op's nonce), so no one else can be in the room yet; the room
holds only our own devices, all of them counted, and the pad of at least 8 deliveries
stays on top.

A joined server gets no early bound. Its state lands from a skeleton or one responder's
snapshot and its members fill in by catch-up pages, and the relay's member list shows only
visible devices. No number known at join time is an upper bound on the room, so a joiner
keeps the unknown price (1,536) until the tick computes it from what it holds.

Review round (L1): ws_client kept a room's bound after a leave, so a server left and joined
again in one run was priced by its old bound until the tick. Once a server leaves the node's
states, the node now sends `WsCommand::RoomUnbound` and forgets the value it sent
(`room_bounds::forget_gone`, each event-loop turn), so the rejoin is priced as unknown and its
next bound always goes. ws_client keeps a bound across a bare `LeaveRoom`, because a server we
still hold leaves its room for other reasons too.

## Interop with 0.14.x

None: `RoomBound` never leaves the device, and nothing on the wire or in the relay changes.
`breaker_vectors.json` is unchanged.

## Residuals

Pre-existing, not introduced here, follow-up track (review L4): `room_bounds::server_bound`
counts each member as the devices the resolver links to it, at least one. Co-member rosters
never reach the resolver (only identities whose roster reached the global roster book do:
friends, admitted profiles), so in a big server every silent multi-device member counts as one
device, in steady state and while catch-up is still folding. A sustained burst into such a room
can be priced below the relay's charge and trip the breaker (a 1013 close and a resume; nothing
is lost). The fix counts members from the server's authority view where held, and keeps a room
at the unknown price while too many members are unplaced.

## Tests

Harness `e15_pace30_a_founded_server_is_bounded_before_its_first_frame` (RED before the
fix: the new room's join went out before any bound for it; the bound came with the tick),
unit `relay_pace::tests::a_burst_into_a_founded_server_holds_nothing_behind_it` (10,000
posts at the founded bound leave the frame behind them unheld; at the unknown price it
waits past two minutes). Review round: `ws_client::tests::review_pace30_a_rejoined_server_is_priced_as_unknown`
and `room_bounds::tests::a_server_left_and_joined_again_is_unbound_then_bound_anew`.
