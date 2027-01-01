# HOL-SEC-339: Settling a second lost device reopened the first

```
ID:          HOL-SEC-339                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact M: the owner writes no checkpoint for the
                                          server again and members go back to the recovery
                                          state for a device that was already decided;
                                          Exploitability: no attacker needed, it follows two
                                          losses at different times)
Category:    Availability / lost and diverging state
Component:   rust/hollow_core/src/crdt/hold.rs (`device_decided`),
             rust/hollow_core/src/crdt/settle.rs
Boundary:    TB-3 (own identity and its devices), TB-2 (peer <-> peer)
Traces to:   R-CR-13, R-CR-14
Attacker:    none
Found:       2026-12-26 (work on the repair for HOL-SEC-338, by unit test)
Affected:    0.14.3 to 0.15.3, every platform
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

After an owner loses a device, a checkpoint of theirs decides which of its changes count.
That is a settling (HOL-SEC-338 describes it).

Every app read only the newest settling. If the owner lost a phone in spring and a laptop in
autumn, the second settling named the laptop alone. From then on the phone counted as
undecided again. Members could go back to keeping what the phone had done. The owner's
devices waited for a settling of the phone that nobody was going to write, and in the
meantime wrote no checkpoint and asked for no place in the encryption group.

A device could also be lost twice: removed in a recovery, approved again by its owner, and
lost for real later. An older settling said nothing about the time in between, and the code
had no way to tell the two losses apart.

## Fix

The app follows the settlings back along the line of checkpoints, so a later one leaves the
earlier ones in force. A settling decides one loss. A device that was let back in and then
lost again is open until that second loss is settled.

A settling counts only when a device that still counts signed it (HOL-SEC-345).

## Residuals

- A member on 0.15.3 or older keeps reading the newest settling alone until they update.

## Test

Unit `a_later_settling_keeps_the_earlier_ones_devices_decided`,
`a_settling_on_an_older_point_leaves_the_earlier_ones_device_open` and
`a_merge_of_two_settlings_takes_nothing_back_in_from_an_earlier_ones_device` in `hold`;
`a_device_lost_again_after_a_later_settling_opens_a_hold`,
`a_device_lost_again_owes_its_settling` and
`a_device_lost_again_keeps_the_posts_from_when_it_counted_again` in `settle_again_tests`.
