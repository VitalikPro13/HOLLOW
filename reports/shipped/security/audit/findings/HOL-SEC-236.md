# HOL-SEC-236: Sharing a room with us was enough to get a key request from each of our devices

```
ID:          HOL-SEC-236                 Status: Fixed in 0.14.4
Severity:    Low                         (Impact L, privacy: a stranger learned which of our
                                          devices were online and got a request signed by
                                          each device key; nothing opened to it by this
                                          alone; Exploitability H: a legacy server's room
                                          has no door and an inbox room is named by the
                                          public master id)
Category:    Information disclosure (room presence taken as a relationship)
Component:   rust/hollow_core/src/node/swarm.rs :: ensure_olm_session_and_drain (PeerJoined
             and RoomMembers), ask_related_online (loop head, 30 s Olm reconciliation
             sweep), after_welcome_joined
             rust/hollow_core/src/node/keyx_reach.rs :: may_start, Watch
             rust/hollow_core/src/node/social.rs :: card_lane
Boundary:    TB-1 (relay presence), TB-2 (peer <-> peer)
Traces to:   R-E2-15; HOL-SEC-040 (its "a stranger can still complete an Olm key exchange")
Attacker:    P-02 stranger, P-03 room peer
Found:       2026-11-26 (builder A-SOCIAL2, session A)
Affected:    every client since the WS transport, through 0.14.3
Fix commit:  36bb3d5a8
Disclosure:  published with 0.14.4
```

## Description

Every node sent a signed KeyRequest on its own to each device that joined a room it was
in, and to each device a room's member list named when it joined one. Nothing asked who
the device was. A stranger who sat in a legacy server's room, which no join lock hides,
or in our inbox room, which anyone may enter to leave a friend request, got one request
from every device of ours that was online, each signed by that device's key. The 30 s
reconciliation sweep then asked again every device present in a server room or the room
on screen, placed or not.

## Fix

- `keyx_reach::may_start` decides whom we key unasked: a device of ours by our roster
  (never the bare master id), a device a server we hold counts as a member's, a bound leaf
  of a group we hold (a meeting's, or a server's under a master that server counts), or a
  device of a friend or of someone we sent a request to; never a revoked or blocked
  device. Sharing a room is none of these.
- The PeerJoined and RoomMembers arms ask only past it, or when we queued something for
  that device; a session we already hold still drains.
- A relationship that begins after the device entered the room keys it at once: the
  event loop's head looks again whenever a group of ours takes an epoch or drops, a
  member's admission folds, a server arrives or the resolver places a device
  (`keyx_reach::Watch`, at most every 200 ms), and asks each newly related online device
  without a session. A meeting's admitted peers and a server's new co-members are keyed
  this way before their first call offer, typing signal or file header.
- A targeted call signal (offer, answer, ICE, screen offer and ICE) to a device we hold no
  session with waits for one in order and asks for it, instead of being lost.
- The sweep keys only the same peers and peers with queued sends; a half-built session
  earns nothing alone, since a stranger's unasked bundle builds one.
- After its Welcome a joiner asks for profiles only the devices in the room it can tell
  are co-members': a leaf the group seats under a member, or a device the rosters we hold
  place under one. A stranger in a legacy room is asked nothing.
- Our card to someone who sent us a friend request rides only a session that person
  built; its mailbox copy needs no session. A request of ours may still start one.
- A peer's own KeyRequest is still answered. The media forwarder's room is pairwise and
  keeps its own minimal path.

## Variants

- A KeyRequest, KeyBundle or undecryptable frame a stranger sends us is still answered:
  it already knows our device then.
- The name-ask track (`fix/names-after-reentry-friend-ask`) replaces the Welcome ask with
  `name_asks`, whose server scope still asks a device nobody places; it must take the same
  co-member rule when it merges.

## Test

Harness `t7_keyx_a_stranger_in_a_legacy_server_room_draws_no_key_request`: two members of
a legacy server who are not friends key each other, and a stranger in that room or in the
owner's inbox gets no KeyRequest on arrival, on a member's return or from the sweep, while
a friend's silent device in the same room is asked again. `g13_sweep_rekeys_a_friend_but_never_a_stranger_in_the_room`
(it replaces `g13_sweep_rekeys_an_unplaced_room_peer`, which asserted the old behaviour)
does the same for the room on screen. `t7_keyx_admitted_meeting_strangers_reach_each_others_call_at_once`
(two peers a host admits key each other within 5 s and the first call offer arrives),
`t7_keyx_a_call_offer_to_a_seat_not_yet_keyed_waits_for_the_session`,
`t7_keyx_a_joiners_welcome_asks_no_stranger_in_the_room`,
`t7_keyx_a_strangers_unasked_bundle_is_not_re_keyed_by_the_sweep` and
`t7_keyx_a_requesters_card_starts_no_key_exchange` cover the fix round. Units
`only_a_relationship_starts_a_key_exchange`, `a_seated_leaf_starts_a_key_exchange_only_where_it_may_sit`,
`a_revoked_or_blocked_device_starts_no_key_exchange`, `only_our_own_requests_count_as_a_friend`
`an_announce_gives_each_peer_what_it_may_see` and
`a_built_announce_counts_only_our_own_requests_as_asked` take each rule alone. Each harness test
fails with its rule taken out and passes with the fix.
