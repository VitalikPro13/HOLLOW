# HOL-SEC-284: A big server's posts were priced below the relay's charge

```
ID:          HOL-SEC-284
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Low         (Impact L: the relay closes the poster's socket with 1013 and the
                         session resumes; nothing is lost, no ladder step below 1.4M W in
                         10 min; Exploitability L: needs a big server of multi-device
                         members and a sustained post, typing or MLS broadcast rate)
Category:    Availability (client pacing against the relay's circuit breaker, design G2)
Component:   rust/hollow_core/src/node/room_bounds.rs, node/relay_pace.rs, node/swarm.rs
             (the 30 s tick and the connect turn)
Boundary:    TB-1 (our own device's writes)
Traces to:   R-RS-27, design_G2_breaker.md section 5 (H3)
Attacker:    none for the fixed part (an honest member's own posts); a member handing out
             the door is a stated residual
Found:       2026-12-05 (hostile review of HOL-SEC-282, finding L4)
Affected:    every client since the breaker was enforced (0.14)
Fix commit:  3db362b0 (track e15-pace284)
Disclosure:  private until the 0.15 release
```

## Description

The client pacer prices a broadcast into a server room by the node's device bound for it
(`WsCommand::RoomBound`, `node/room_bounds.rs`). The bound counted each member as the devices
the resolver links to it, at least one. Co-member rosters never reach the resolver: only
identities whose roster reached the global roster book are linked there (our own, friends,
admitted profiles). The relay charges a broadcast for every device of the room that shares
its audience, hidden and held sessions included (`walk_cast`), so in a big server every
silent multi-device member was priced as one device while the relay charged all of its
devices.

The 30 s tick also bounded a first join's server while its member list was still filling in:
a pending join's skeleton (only its first pages folded, our own devices at the start) and a
newly joined server whose first catch-up had not finished.

With 512 identities of three devices each, 50 rosters known and about 300 devices visible,
the bound was 615 and a post was priced at 692 W, while the relay charged up to 1,537 W. A
sustained post rate above the refill divided by 1,537 drained the bucket in minutes without
the pacer ever waiting, and the relay closed the socket with 1013.

## Fix

The relay's charge for a door room is bounded by the devices of its members that can prove
its door, and no protocol rule caps the devices of one identity (a roster holds up to 128
vouches, 64 phrase admissions and 64 legacy claims). No client-side number is a hard bound
for a member whose roster it lacks, so the fix counts what the node does know:

- each member counts as the most devices anything the node holds places under it, at least
  one: the resolver's links, the server's authority view (`ServerState.authority`, the
  counted devices of each identity in its authority set), and the bound leaves of the
  server's MLS group (`MlsManager::other_bound_leaves`, cached per epoch). Every device that
  holds a leaf is counted, hidden or not;
- our own devices are added on top, as before, with the pad (an eighth, at least 8) after.

No floor above one: counting every member as three (the reference identity of design G2
section 2.1) priced big single-device servers at about three times their room (512 members:
sustained posting fell from 1.7 to 0.58 posts a second, and typing plus posts started
waiting after about 9 minutes). A small server's price barely moves either way, because the
pad dominates there.

On a first join, a server whose member list may still grow is priced at least as the unknown
price (1,536, `UNKNOWN_SERVER_DEVICES` = 512 x `DEVICES_PER_IDENTITY`): one with a join under
way (`pending_server_joins`), or one no member's catch-up has finished for yet
(`age_gate::is_settled`, which a join start clears and the first finished digest round
sets). An unreadable store counts every server as unsettled. The tick and the connect turn
both read this before they bound a room (`room_bounds::tell`).

## Interop with 0.14.x

None: `RoomBound` never leaves the device, and nothing on the wire or in the relay changes.
`breaker_vectors.json` is unchanged (`unknown_server_devices` is still 1,536).

## Residuals

- An online device that holds no MLS leaf (one awaiting its Welcome), of a member whose
  roster we hold nowhere, is not counted. Past the pad that can price a post below the relay
  and trip a 1013 (the session resumes, nothing is lost). Closing it needs a per-identity
  device cap or the relay telling the client a room's whole device count, which decision 6
  keeps hidden.
- A device back after days still holds its servers as settled (`is_settled` is cleared only
  when a join starts), so until its catch-up lands, usually within seconds, it prices each
  room by the member list it left with. New members' hidden devices go unpriced in that
  window; the visible ones are covered by presence.
- Doors handed to strangers (pre-existing, design G2 section 11): every member holds the
  door secret and the relay's `Audience::sees` checks only the door, so a member can give
  it to fresh identities over k address groups and `walk_cast` charges every honest post up
  to 8k W more than any bound a client can compute. Posters get 1013 pauses until a kick
  moves the lock (plus its 60 s grace). No client-side fix exists; the remedy is the kick.

## Tests

Unit (`room_bounds::tests`): `members_the_resolver_cannot_place_count_their_known_devices`
(512 three-device members placed by the authority view and the MLS leaves, none by the
resolver; RED on the old resolver-only formula: 513), `a_member_counts_its_most_known_devices`
(each of the two terms raises a member), `the_node_counts_a_members_leaves_from_its_group`
(the node pass reads a real MLS group), `an_unsettled_server_is_priced_as_unknown_at_the_least`,
`unsettled_reads_pending_joins_and_the_settled_mark`. Harness
`e15_pace284_a_hidden_co_member_device_never_bounds_a_room_below_the_relay` (a member of two
real devices, the second hidden and its links blind to the owner's pass, counted by its
leaves; a reconnect tells the bound again before the tick; an unsettled server is priced as
unknown).
