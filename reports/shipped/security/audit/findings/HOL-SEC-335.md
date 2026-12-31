# HOL-SEC-335: After a restart, a removed device could keep the key to a server's room

```
ID:          HOL-SEC-335                 Status: Fixed in 0.16.0
Severity:    Low                         (Impact M: the removed device still sees who is in
                                          the room and when, and can answer people who are
                                          joining; it reads no message; Exploitability L:
                                          every staff app that heard of the removal has to
                                          stop in a wait of seconds to minutes, and the
                                          device needs a modified app)
Category:    Access control
Component:   rust/hollow_core/src/node/lock_keeper.rs (`removal_due`, the moves still owed),
             rust/hollow_core/src/node/roster_book.rs (devices a recovery left out)
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-RS-06
Attacker:    whoever holds a lost or stolen device that its owner has removed
Found:       2026-12-25 (by reading the code)
Affected:    0.14.0 to 0.15.3, every platform. In 0.13.0 and earlier the removal of a device
             moved no lock at all, which was fixed with HOL-SEC-188
Fix commit:  b01dcc7f (0.16.0)
Disclosure:  published with 0.16.0
```

## Description

Each server has a join lock on the relay. Whoever holds the newest key of that lock sees who
is in the server's room, receives what is broadcast there and can read requests to join. When
a member removes one of their devices, an app of the server's staff has to give the lock a new
key, so that the removed device is left with an old one.

The app cannot do that at once. It first waits until the device is out of the server's
encryption group, because the new key travels through that group. Usually this takes seconds.
It takes longer while a phone with Hollow is in the background, and a second removal by the
same person waits up to 10 minutes.

The app kept what it still had to do in memory only. If it was closed or killed during the
wait, the next start knew nothing about it. When that happened to every staff app that had
heard of the removal, the lock kept its key, and nobody was told.

A staff member's own app also moves the lock right before it removes a device of theirs. That
move closed the gap only since 0.14.4, and only when the app was online and held the key that
changes the lock. Until 0.14.3 the new key could still reach the removed device.

The holder of the removed device could then use a modified app to see

- who was in the room and when, and how much each device sent, but no message text,
- requests to join and the profile card in them, if the device also held the invite key, as
  members do.

It could also answer such a request. The person joining would then see themselves in a server
whose members did not know about them, until a newer list of that member's devices reached
them. A device that had belonged to staff might also hold the key that controls how long the
relay keeps messages for offline members, and could switch that off.

All of it ended with the next move of the lock for any other reason, such as a kick, a ban, a
member leaving or a reset invite link.

We found this by reading the code of the released versions. Our tests reproduce the forgotten
move and that the relay keeps showing the room to the removed device. What the device could do
to people who are joining was read and not tried. Nobody has reported it.

## Fix

The app writes down every move it still owes and reads the list back when it starts. A device
that a recovery left out is stored together with the recovery. At a start the app also looks
for removed devices that are still in the encryption group and adds them.

Servers that were hit before the update cannot be told apart from the others. Where a member
has ever lost a device and the lock is older than the release, a staff app therefore moves the
lock once.

## Residuals

- A server is safe again once one of its staff runs the new version. Staff who all stay on
  0.15.3 or older keep the old behaviour.
- If the saved state of a server cannot be read at a start, the move owed for it is lost.

## Test

Harness `e16ld_a_due_lock_move_survives_a_restart`,
`e16ld_a_lock_move_nobody_noted_is_found_by_the_leaf`,
`e16ld_a_move_the_gap_holds_back_survives_a_restart`,
`e16ld_an_older_door_moves_once_where_a_member_lost_a_device`. Unit tests in
`lock_keeper::tests`: `a_due_lock_move_survives_a_restart`,
`a_start_notes_a_removed_device_only_where_its_leaf_is_still_listed`,
`a_start_notes_the_devices_a_recovery_dropped`,
`a_server_that_lost_a_device_before_moves_its_lock_once`. Each rule was switched off in turn,
and its test failed.
