# HOL-SEC-291: our own floor mark read as Missing when we authored nothing in the server, so the member stepped out of its own fold

```
ID:          HOL-SEC-291                 Status: Fixed in 0.15.1
Severity:    Low                         (Impact L: during an owner recovery hold, a
                                          member that never wrote an op in the server
                                          stopped counting itself until an unrelated
                                          rebuild; it fails closed, no secret or link
                                          leaves and nobody gains anything; Exploitability
                                          L: needs an owner recovery that opens a hold,
                                          and no attacker can cause it)
Category:    Availability of membership (device-proof recovery, DEVICE_PROOF_DESIGN 8.8)
Component:   rust/hollow_core/src/crdt/hold.rs (own_floor_mark, end_floor_round,
             mark_after_restart, the trigger path), crdt/fold.rs (a fold that takes
             checkpoint rosters it did not hold)
Boundary:    none (our own replica judging our own op)
Traces to:   R-CR-14, DEVICE_PROOF_DESIGN 8.8
Attacker:    none (an honest owner's recovery)
Found:       2026-12-13 (harness test sec234b on Linux, where no rebuild landed in time)
Affected:    0.14.0 to 0.15.0
Fix commit:  5f9efa36 (0.15.1)
Disclosure:  published with 0.15.1
```

## Description

When an owner's recovery drops the only device that wrote a server's checkpoint, every
member opens a recovery hold and writes a floor mark, a record of the server as it held
it. The oldest counted mark on one line is the floor, and the hold keeps every member's
seat and leaf until the recovery ends.

A member minted its own mark with a bare `create_op` and folded it at once. The authority
view is rebuilt from the authority set, so a member that had never written an op in the
server had no view entry of its own, and its own fresh mark read as Missing. The mark was
stored uncounted, the floor did not form from it, and the member's fold stepped back and
stopped counting the member itself. That member then acted as if it were outside the server: it
handed out no key or link, and on 0.15.0 it listed the server as Restoring. It stayed so
until some unrelated rebuild of the view filled its entry.

A fold that took checkpoint rosters it did not hold dropped the entry again in its
`refresh_view`, so even a filled entry could be lost mid-fold.

## Fix

`ServerState::own_floor_mark` creates the mark and fills our own view entry first, the
step `author_checked` already takes for our other ops. The end of a floor round, the mark
written after a restart and the trigger path all use it. A fold that takes new checkpoint
rosters refills the judged authors after its `refresh_view`, the rule `fold_remote` uses.

## Residual

None known.

## Test

`crdt::hold::tests::our_own_floor_mark_counts_when_our_view_held_no_entry_of_ours`,
`our_own_mark_after_a_restart_counts_when_our_view_held_no_entry_of_ours`,
`our_own_floor_mark_counts_in_a_fold_that_takes_new_checkpoint_rosters` and
`our_own_mark_at_a_trigger_without_a_round_counts_when_our_view_held_no_entry_of_ours`;
harness `sec234b_a_kept_member_and_its_newcomer_get_the_key_during_the_hold`, which no
longer waits out a step back.
