# HOL-SEC-243: The channel backfill gate let in pages from a key one roster had removed

```
ID:          HOL-SEC-243                 Status: Fixed in the 0.15 history epic
                                          (history sync track T2, 2026-11-21; embargoed,
                                          unreleased)
Severity:    Low                         (Impact L: a removed device's history pages
                                          land, though each row still needs its author's
                                          signature and the author's membership when it
                                          was written, so the pages carry only posts that
                                          could have come from any member; Exploitability
                                          L: needs a device key that two identities'
                                          rosters list, one of which removed it, and then
                                          an Olm session that survived the removal or an
                                          MLS leaf not yet committed out)
Category:    Authorization / Stale authority (a revoked key judged by the master it
             resolves to)
Component:   rust/hollow_core/src/node/sync_handler.rs (page_sender_allowed,
             receive_channel_page),
             rust/hollow_core/src/node/crypto_handler.rs (channel_backfill_allowed_from,
             deleted; sync_partner),
             rust/hollow_core/src/node/swarm.rs (the Olm and MLS ChannelSyncBatch arms)
Boundary:    TB-2 (other members of a server), TB-3 (a removed device)
Traces to:   R-CH-04; CLAUDE.md "identity authority = the ROSTER (design ID-1)"
Attacker:    a device one identity's roster removed while another member's roster still
             counts the same key
Found:       2026-11-20 (design review of history sync track T2, proven RED on dfad8444
             by pre_channel_backfill_gate_refuses_a_key_another_roster_removed)
Affected:    every release with design ID-1 rosters through 0.14.4
Fix commit:  41c03071 (epic/0.15-history)
Disclosure:  private until 0.15 ships
```

## Description

A channel sync page was judged by `crypto_handler::channel_backfill_allowed_from`, which
asked whether the master the sending device resolves to is a member who may see the
channel. It never asked whether the device itself had been removed. It relied on the
resolver forgetting a removed device's link, so that the device resolves to itself, a
non-member. That holds only while no other roster counts the key. When a second identity's
roster still lists it, that roster's next fold links the device to its master again, and
the gate passed the removed device's pages. They landed on both arms, over Olm while a
session with the device survived and over MLS until its leaf was committed out. In T2's
newest-first fill such a page could also have lowered a history hole or backed a start
claim. Once T2 moved the landing into one path, the old gate had no production caller
left.

## Fix

The old gate is deleted. One gate, `sync_handler::page_sender_allowed`, is the first check
of `sync_handler::receive_channel_page`, the one landing path for channel pages: the sender
must pass `crypto_handler::sync_partner` (a current member who may see the channel, never a
key any roster removed, `resolver::is_revoked`) and must not be a bare master id
(`resolver::is_bare_master`). It runs before the ask nonce is read, so a refused page closes
no ask and claims nothing. The MLS `ChannelSyncBatch` arm lands nothing any more; pages
land only through the Olm arm as the answer to an ask this device recorded.

Tests: `pre_channel_backfill_gate_refuses_a_key_another_roster_removed` (RED on dfad8444),
`pre_channel_backfill_gate_refuses_a_bare_master`; harness
`hs_a_device_removed_mid_fill_lands_nothing_and_claims_nothing`; source guards
`channel_ingest_gates_stay_wired` (pages land in one place behind the gate, and the MLS
batch arm lands none) and `channel_pages_land_only_through_the_asked_set` (the gate keeps
both of its checks).
