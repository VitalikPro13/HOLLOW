# HOL-SEC-336: Two devices that removed each other could keep a server's join lock moving without end

```
ID:          HOL-SEC-336                 Status: Fixed in 0.16.0
Severity:    Low                         (Impact M: once the lock is full, someone who is
                                          kicked or banned keeps seeing who is in the
                                          server's room, and every member's app is kept
                                          busy; no message is exposed; Exploitability L: it
                                          takes an owner, admin or moderator with two
                                          devices, or a device stolen from one)
Category:    Denial of service
Component:   rust/hollow_core/src/node/lock_keeper.rs (`removal_due_now`, `tick_server`)
Boundary:    TB-2 (peer <-> peer), TB-3 (own identity and its devices)
Traces to:   R-RS-06
Attacker:    a moderator or above, or whoever holds a device stolen from one
Found:       2026-12-25 (work on the fix for HOL-SEC-335, by reading the code)
Affected:    0.14.0 to 0.15.3, every platform
Fix commit:  b01dcc7f (0.16.0)
Disclosure:  published with 0.16.0
```

## Description

When someone removes a device, an app of the server's staff gives the server's join lock a new
key that the removed device does not get. The move counts as done once the newest key was
handed to no device marked as removed.

Two devices of one person can remove each other. A stolen phone can answer its own removal by
removing the honest device. Both are then marked as removed, but the rule that hands out the
key still counts one of them, as it should. If the person is an owner, admin or moderator,
that device receives every new key, so the move never counted as done.

The other staff apps then moved the lock again as soon as the relay had accepted the last move.
Each move is a signed change that goes to every member. This went on until the apps were
closed, and it began again with the next news about that person's devices.

The relay keeps at most 256 moves of one lock. The owner's app normally shortens the list, but
that step came after the move that was never done, so it was not reached. With a full list the
lock could not move for anyone. Somebody kicked or banned after that kept the key to the
server's room and could see who was there and when. They could not read new messages, since
those are encrypted with another key that a kick or ban does change.

We found this by reading the code of the released versions. Our tests reproduce it when the fix
is switched off. We did not run it against a released version, and nobody has reported it.

## Fix

The app now asks the rule that hands out the key which devices count, so a mutual removal moves
the lock once. Whatever else might keep a move open gets one move in 10 minutes from the second
one on. The owner's app shortens a full list before it adds to it. A server whose list is
already full recovers when its owner's app is updated.

## Residuals

- A staff app on 0.15.3 or older still repeats the move while it runs.
- Only the owner can shorten the list. If the owner stays away long enough for 256 ordinary
  moves, the other staff cannot move the lock until the owner is back. That is older than this
  finding and stays open.

## Test

Unit tests in `lock_keeper::tests`: `a_mutual_removal_moves_the_lock_once`,
`a_due_nothing_settles_never_takes_every_turn_of_the_lock`,
`the_owner_shortens_a_full_chain_before_it_moves_the_lock`. Harness
`e16ld_a_mutual_removal_lets_the_lock_rest`. Each rule was switched off in turn, and its test
failed.
