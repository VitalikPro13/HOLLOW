# HOL-SEC-321: A member could fill another member's disk with copies made for sending

```
ID:          HOL-SEC-321                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: the disk fills, and from 0.7.0 the
                                          storage limit then removes the person's own older
                                          files, messages stay and nothing is disclosed;
                                          Exploitability M: a member or friend who may read
                                          the files, with a modified app)
Category:    Denial of service (unbounded resource)
Component:   rust/hollow_core/src/node/file_serves.rs (new), vault_ops.rs,
             file_handler.rs, swarm.rs (FileRequest), vault/pipeline.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-AR-20, R-AR-21
Attacker:    a member who may read the files, or the other side of a DM; in the first
             versions anyone who knew a file's id
Found:       2026-12-23 (hostile review of the change that keeps a sender's files)
Affected:    v0.3.1-alpha to v0.15.2-beta. The person's own files could be removed from
             v0.7.0
Fix commit:  51a778ed (pieces of vault files), d29c07bf (files) (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

A device that is asked for a file over a direct connection writes an encrypted copy of it and
keeps that copy until the send is over. The same goes for the pieces of a file on a server of
six or more members. Nothing limited how many copies could stand at once.

A modified app could ask for everything it may read and then take nothing from the connection.
No send ever ended, so every copy stayed. From 0.12.0 each of its devices got copies of its
own.

These copies also counted toward the storage limit. That limit removes the oldest files
first, so the person's own older files went before the copies did. A removed file can be
downloaded again only while somebody else still has it.

From 0.7.0 the copies went away at the next start of Hollow. 0.14.0 put a limit on files sent
through the relay, and direct connections stayed without one.

## Fix

One person, over all their devices and both ways of sending, has at most 64 files and 408 MB
on their way from a device, and at most 16 pieces of vault files and 272 MB of them. All
copies for direct connections together stay under 1,088 MB. A request past a limit waits its
turn, and every access check is made again when it comes. Copies made for sending no longer
count toward the storage limit, and a send that never ends gives its copy back.

## Residuals

Members on 0.15.2 or older stay open to it until they update.

## Test

Harness `fac_stalled_data_channels_never_fill_the_holders_disk`,
`fac_many_stalled_members_share_one_bound_and_shut_nobody_out`,
`vk_a_stalled_data_channel_never_fills_the_authors_disk` and
`vk_held_shards_leave_under_one_share_over_both_lanes`; unit
`an_identity_has_one_share_of_our_file_sends`, `an_identity_has_one_share_of_our_shard_sends`
and `evict_dir_passes_transfer_temps_by`. A test against the 0.15.2 code showed the copies
growing and an older file of the person removed first.
