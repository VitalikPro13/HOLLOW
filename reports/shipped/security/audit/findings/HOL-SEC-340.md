# HOL-SEC-340: With an owner's master key, made-up devices could keep a server waiting without end

```
ID:          HOL-SEC-340                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact M: the owner's servers get no more
                                          checkpoints, a new device of the owner stays
                                          outside their encryption groups, and members can
                                          be put into the recovery state; Exploitability M:
                                          it needs a device stolen from the owner while it
                                          was usable, then only a modified app, and removing
                                          the device does not end it)
Category:    Availability / resource and state control
Component:   rust/hollow_core/src/crdt/fold.rs (`restore_classified`, `settle_owed`),
             rust/hollow_core/src/crdt/hold.rs (`kept_candidates`)
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-CR-13, R-CR-14
Attacker:    whoever took a device of the owner and holds the master key on it
Found:       2026-12-26 (work on the repair for HOL-SEC-338, and its review)
Affected:    0.14.3 to 0.15.3, every platform
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

Every device of a person holds their master key. A device that was stolen while it was
usable keeps that key after its owner removes it. Whoever has the key can make up any number
of new device ids and sign server changes in their name. Such a change never takes effect,
because the owner's list of devices does not name the device.

Two places still gave it weight.

- **The owner's devices.** They write no checkpoint while a lost device of theirs is not
  decided yet. The check asked whether any uncounted device had signed a change of ours that
  we hold. One change of a made-up device was enough, and after every settling the thief
  could send another. The owner's servers then got no more checkpoints, and a newly linked
  device of the owner did not enter their encryption groups.
- **Members after a restart.** When the app folds a server's saved changes again at its
  start, which every new version of the rules makes it do, it treated each saved change as
  if it had taken effect before. A stored change of a made-up device put the server into the
  recovery state for a device that never existed, and nothing ended that.

The thief needs a member of the server who passes the change on. Reading messages was not
possible this way. We reproduced both parts in tests of the server code and not between
running apps. Nobody has reported it.

## Fix

The owner's app now waits only for a device the owner can really have lost: one that was
removed, one that this device once counted, or one that the current recovery left out and no
settling under it has decided yet. A restart counts only what had taken effect before the
app stopped.

## Residuals

- While a recovery is not settled yet, a made-up device cannot be told from a lost one. A
  settling names up to 64 devices, and at most three further ones follow per server and
  recovery.
- On a server that has no checkpoint by a 0.14 or later app yet, the first one can still put
  a member into the recovery state for such a device.

## Test

Unit `one_op_of_a_made_up_device_never_stops_the_owners_checkpoints`,
`a_made_up_device_owes_nothing_and_a_lost_one_does` and
`made_up_devices_take_no_place_in_the_owners_memory` in `settle_again_tests`;
`a_restart_opens_no_hold_for_a_device_that_never_folded`,
`a_restart_opens_no_hold_for_the_writer_of_a_mark` and
`a_restart_opens_no_hold_for_the_writer_of_a_spare_founding_op` in `hold`.
