# HOL-SEC-318: One member's storage pledge could stop the app of anyone opening a vault file

```
ID:          HOL-SEC-318                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: the node of the person who opens a file
                                          stops until the app is restarted, no data lost or
                                          exposed; Exploitability M: any member of the
                                          server, with a modified app)
Category:    Denial of service (arithmetic on a member's number)
Component:   rust/hollow_core/src/vault/placement.rs, crdt/server_state.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-RB-10
Attacker:    any member of a server of six or more
Found:       2026-12-23 (hostile review of the vault part of a file change)
Affected:    v0.3.1-alpha to v0.15.2-beta
Fix commit:  filled in when the fix is committed
Disclosure:  published with 0.15.3
```

## Description

On a server of six or more, files are split into shards, and each device works out alone
which members hold them. The share of each member follows the storage it pledged. A member
sets its own pledge, and nothing checked the number.

The pledges were added up in a width a member could overflow, and the result was used as a
divisor. With the wrong number in the server, a device that worked out a file's holders
stopped its node. That happened when a person downloaded a file from the vault, and when the
device that looks after the vault rebalanced it. An upload caught the failure, so a plain
file was still sent, and a video was refused.

An audit note from September 2026 had seen the overflow and called it a problem of debug
builds only. It had looked at a total the app shows, not at this divisor.

## Fix

A pledge counts for at most 1 PiB wherever it is read, and the pledges are added up in a
width that cannot wrap. An uploader and a reader read them through one function, since two
readings would look for a shard at different members. For the pledges the app offers, every
file stays where 0.15.2 looks for it.

## Residuals

- Members on 0.15.2 or older stay open to it until they update.
- A pledge over 1 PiB is still kept as the member signed it. In a server that holds one,
  older apps and newer ones can disagree about where a file's shards are.

## Test

`a_huge_pledge_breaks_no_placement`, `a_members_pledge_breaks_no_download` and
`huge_pledges_add_up_without_wrapping` failed on the old code, with release arithmetic too.
`honest_pledges_place_as_0_15_2_does` pins the placements of 0.15.2 by digest;
`vault_gates_stay_wired` refuses a pledge read past the one function.
