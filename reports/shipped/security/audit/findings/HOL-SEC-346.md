# HOL-SEC-346: After a second loss, an invite link the lost device knew kept admitting people

```
ID:          HOL-SEC-346                 Status: Fixed in 0.16.0
Severity:    Medium                       (Impact M: people whom the holder of the lost
                                          device sends the link to can join, and they stay
                                          members; Exploitability M: it needs an owner who
                                          loses a second device while a first loss is still
                                          open and a key set in between, then an ordinary
                                          invite link is enough)
Category:    Access control / key management
Component:   rust/hollow_core/src/crdt/hold.rs (`kept_trigger`, `owner_at`)
Boundary:    TB-2 (other members of a server), TB-3 (own identity and its devices)
Traces to:   R-CR-10, R-CR-13
Attacker:    whoever holds the second lost device, and the people it gives the invite link
             to, all with ordinary apps
Found:       2026-12-26 (a harness test for the fix of HOL-SEC-338 to 342)
Affected:    0.14.4 to 0.15.3, every platform. 0.14.3 has the wider flaw, HOL-SEC-235
Fix commit:  5a52339e (0.16.0)
Disclosure:  published with 0.16.0
```

A lost device of the owner knows the server's invite key. Since 0.14.4 a member's app
therefore admits nobody on a key from before the loss until the owner has decided what the
lost device's changes count for (HOL-SEC-235). To judge that, it notes the moment it learned
of the loss.

When a second device of the owner was lost while the first loss was still open, the app
added that device but kept the first moment. An invite key set between the two losses still
counted as fresh, although the second device knew it. Whoever held that device could hand
out the link, and members let those people in.

The review found two more ways to the same result. A device that was let back in and lost
again during the same recovery did not move the moment either. And a member whose clock had
been set back between two losses noted a moment that was too early.

HOL-SEC-338 and 339 could keep a first loss open for a long time, which made this easier to
run into. People let in this way were ordinary members, visible in the member list, and
could be kicked.

## Fix

The moment moves with every device of the owner that is lost, a device lost for the second
time included, and it never moves back. A key set before it admits nobody until the owner
sets another or their settling arrives.

## Residuals

- Members on 0.15.3 or older keep admitting on such a key until they update.

## Test

Unit `a_hold_that_grows_by_a_device_makes_the_key_it_knew_wait`,
`a_device_lost_again_inside_one_hold_moves_the_cut`,
`a_clock_set_back_never_moves_the_cut_back` and
`made_up_devices_and_a_lost_devices_late_ops_never_move_the_cut` in `settle_again_tests`;
harness `a_further_settling_waits_for_the_remover_of_another_lost_device`.
