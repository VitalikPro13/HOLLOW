# HOL-SEC-248: A friend's removed device could end the friendship

```
ID:          HOL-SEC-248                 Status: Fixed in 0.14.2
                                          (track sec-244, 2026-11-21)
Severity:    Low                         (Impact L: the friendship ends on our side
                                          and has to be made again; nothing is read
                                          and no message changes; Exploitability L:
                                          needs a device the friend's roster removed
                                          that kept its device key, such as a lost or
                                          stolen one)
Category:    Authorization / Stale authority (a removed device judged by the master it
             resolves to)
Component:   rust/hollow_core/src/node/swarm.rs (FriendRemove and FriendReject arms),
             rust/hollow_core/src/node/social.rs (removal_sender_refused)
Boundary:    TB-2 (friends), TB-3 (a removed device)
Traces to:   R-CH-14; CLAUDE.md "identity authority = the ROSTER (design ID-1)" and
             "a FriendAccept lands ONLY on our own pending OUTGOING row"
Attacker:    whoever holds a friend's removed device
Found:       2026-11-21 (code trace during the hostile review of HOL-SEC-244; the
             FriendReject half by that track's second review)
Affected:    every release with design ID-1 rosters through 0.14.1
Fix commit:  12cea33b (merged into 0.14.2 by 2ccdeb79)
Disclosure:  private; shipped in 0.14.2, no advisory drafted yet
```

## Description

The live `FriendRemove` handler judged its sender only by the master the device resolves
to, with no check that the device itself was still counted. A friend's removed device that
still resolved to its master could therefore end the friendship live. `FriendReject` had
the same gap. In the race where both sides request at once it can end an accepted
friendship, and neither of its branches (with or without a carried roster) refused a
removed device. Friend requests and our own devices' friend lists already refused a removed
device.

## Fix

Every arm that ends a friendship, `FriendRemove` and `FriendReject` (both of its branches,
before any carried roster is taken in), first asks `social::removal_sender_refused`, which
refuses a device any roster removed (`resolver::is_revoked`) and a bare master id
(`resolver::is_bare_master`), with a log and before any write. The bare-master half is
defence in depth: `roster_book::heard_from` already drops a bare master's frames before
dispatch. The sibling friend list path (`FriendListSync`, own devices only) refuses a
removed device itself, and the push fetch never applies these frames itself (it keeps them
for the app, HOL-SEC-244, where they meet the same arms).

Tests: harness `sec248_a_removed_device_cannot_end_a_friendship_live`,
`sec248_a_removed_device_cannot_end_a_friendship_by_a_reject` (each with a control in which
a device the roster counts does end it); unit
`social::tests::a_removal_from_a_removed_device_or_a_bare_master_is_refused`.
