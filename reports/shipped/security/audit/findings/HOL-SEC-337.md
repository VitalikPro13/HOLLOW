# HOL-SEC-337: Posts dropped in a rush of messages were not always asked for again

```
ID:          HOL-SEC-337                 Status: Fixed in 0.16.0
Severity:    Low                         (Impact L: some posts of a busy moment are missing
                                          on other members' devices, with nothing to show
                                          it, until a later catch-up brings them;
                                          Exploitability L: a member can only make the loss
                                          last longer, and only the person who posts can
                                          cause it)
Category:    Availability (lost delivery)
Component:   rust/hollow_core/src/node/sync_handler.rs (`repair_after_drops`),
             rust/hollow_core/src/node/types.rs (`SyncCoordinator::register_peer`),
             rust/hollow_core/src/node/frame_budget.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-CH-33
Attacker:    a member of the server; it also happened with nobody meaning harm
Found:       2026-12-24 (a check in the real app with 225 posts in one go)
Affected:    0.12.1 to 0.15.3, every platform. Earlier versions have the same limit and never
             asked again at all
Fix commit:  40cdfbe0, 85124786, bac2dd1e (0.16.0)
Disclosure:  published with 0.16.0
```

## Description

A device accepts a limited number of frames a second from each sender, so that nobody can flood
it. A post in a server channel takes two frames, and the limit is reached after about 50 posts
sent in one go. What came past it was dropped, and since 0.12.1 the app asks for it again a few
seconds later.

For channels, that request went onto a list of catch-ups with one entry per server. An entry
that had already been worked off stayed on the list for 30 seconds, and a request that landed
on it was never sent. Every member who comes online starts such a catch-up, and so does the
repair for another busy sender. The posts then stayed missing until some later catch-up asked a
member who had them, and nothing in the channel showed that anything was missing. Sometimes
only the sender still had them, because every other member had dropped much the same posts.

A member who comes and goes at the right moments could keep the request from being sent. They
could not cause the loss itself. The limit counts each sending device by itself, and we found
no way to use up someone else's. Nothing was exposed, and no post could be changed or
forged.

The same versions were also wasteful in this case. Every member asked the sender at about the
same moment, and each of them for everything the channel had seen in the last half hour.

We saw the lost posts in the Mac app and reproduced them in tests with the code before the fix.
What a member could do on purpose comes from reading the code. We did not build it.

## Fix

Posts that come faster than the limit now wait on the receiving device and appear in order, at
the rate the device accepts. Nobody has to ask for them. A reaction, edit or deletion that
arrives before its post waits for it.

What waits is limited to 1,024 frames or 2 MB for one person, and to 16 MB in all (4 MB on a
phone). What does not fit is asked for again, from the sender first and then from another
member, and that request can no longer get lost behind a catch-up. In a large server the members
spread their requests over time, and each asks only for the posts it lost.

## Residuals

- Someone on 0.15.3 or older keeps losing posts this way on their own device.
- The list of lost posts is kept in memory. After a restart the ordinary catch-up has to bring
  them.

## Test

Harness `bulk_burst_all_comes_live_and_nobody_asks_for_it`,
`bulk_drop_of_a_second_member_is_asked_for_again`,
`bulk_drop_just_after_another_member_came_online_is_asked_for_again`,
`bulk_drops_of_two_members_at_once_are_asked_for_again`,
`bulk_gap_during_a_catch_up_round_is_owed_the_next_one`,
`bulk_drop_of_a_sender_that_left_comes_from_another_member`. The second, third and fourth
failed on the code before the fix in every one of three runs. Unit tests in
`frame_hold::tests`, `early_changes::tests` and `drop_repair::tests`.
