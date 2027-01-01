# HOL-SEC-345: A stolen device could settle its own loss

```
ID:          HOL-SEC-345                 Status: Fixed in 0.16.0
Severity:    Low                          (Impact M: a member who was away can lose the
                                          server, or miss work the device did before it was
                                          stolen, until the owner's real decision arrives;
                                          Exploitability L: a device stolen from the owner
                                          while usable, a modified app, a checkpoint of the
                                          owner on top of it and a member who was away in
                                          that time)
Category:    Access control
Component:   rust/hollow_core/src/crdt/hold.rs (`device_decided`)
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-CR-13
Attacker:    whoever holds a stolen device of the owner that is not removed yet
Found:       2026-12-26 (second review of the fix for HOL-SEC-338 to 342)
Affected:    0.14.3 to 0.15.3, every platform
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

After an owner loses a device, a checkpoint of theirs decides which of its changes count (a
settling, see HOL-SEC-338). Until then members keep the server as it was. The code asked
whether the newest settling named the lost device. It did not ask who had signed that
settling.

A stolen device that had not been removed yet could therefore write a settling that named
itself. If another device of the owner then wrote its next checkpoint on top, as devices do
every now and then, that settling became part of the server's history. When the owner later
removed the stolen device,

- a member who had been away took the loss as decided and ended the recovery state on the
  thief's word. If the thief had also kicked that member, their app dropped the server,
- the owner's own devices took it as decided too. They could write a checkpoint without the
  honest work the device had done before it was stolen.

The device that removes the stolen one still writes the real settling, and that puts things
right. It can take days when the person first has to choose a restore point.

We reproduced both effects in tests on the released code. Nobody has reported it.

## Fix

A settling counts only if a device that still counts signed it, and that device may not be
one that the settling itself names. This holds for the newest settling and for every earlier
one, for members and for the owner's devices.

## Residuals

- A member on 0.15.3 or older keeps the old behaviour until they update.

## Test

Unit `a_device_that_settles_itself_settles_nothing`,
`a_settling_that_names_its_signer_decides_nobody` and
`a_recovery_is_settled_only_by_a_device_that_counts` in `settle_again_tests`;
`a_settling_only_a_removed_device_signed_decides_nothing_under_a_later_one` in `hold`.
