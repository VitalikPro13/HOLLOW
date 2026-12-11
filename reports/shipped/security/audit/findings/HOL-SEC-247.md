# HOL-SEC-247: A change to a direct message a device missed live never came back by catch-up

```
ID:          HOL-SEC-247                 Status: Fixed (track e15-sec247, 0.15, embargoed)
Severity:    Low
Category:    Availability / Integrity of a held copy
Component:   node/swarm.rs (DmSyncRequest and DmSiblingSyncRequest responders), storage/messages.rs (get_dm_messages_since, get_dm_messages_for_sibling, dm_gap_digest)
Boundary:    TB-2 (peer devices)
Traces to:   R-CH-20
Attacker:    a friend or our own device that missed a frame; no attacker needed
Found:       2026-11-22 (e15-sec247 design and its review)
Affected:    every release through 0.14.4
Fix commit:  fcb2564f, 0518a4b4 (track e15-sec247, 0.15)
Disclosure:  private until 0.15 ships
```

## Description

A device away when a direct message changed (the author deleted, edited or carded it, or
either person added or took back a reaction) never got the change unless a pending queue
flushed it. Catch-up did not heal it: the friend's responder served only rows it SENT, newer
than the asker's newest minus 30 minutes or with a newer `updated_at`; a reaction never
touches `updated_at`, no reaction removal rode a sync item, and the gap digest hashes ids and
dates only, so a deletion or edit dated before that point and any reaction on the asker's own
message stayed missing. The sibling backfill picked rows the same way.

## Fix

Every changed DM row carries a convergent change key over what the two people did
(`storage/messages/dm_change_keys.rs`). A catch-up ask carries a per-day digest of the keys;
the responder serves the rows of each differing day in both directions, each change under its
own proof, removals included (`DmSyncItem.unreacts`), with the nonce-bound settle,
continuation and parking rules of `node/dm_sync.rs` and `node/dm_change_asks.rs`. Every DM
change stamp is refused past its ceiling. Wiki `security_write_gates` section 92.

## Tests

harness `s247_a_friends_reaction_on_our_message_heals_by_catch_up` and its three twins (RED before the fix on cloud-build), `sec244_dm_catch_up_alone_restores_a_lost_deletion_and_a_lost_reaction`.
The hostile review's fix round (F1-F7) bounds what an echo can settle (only days of the digest
we sent, at most 64 per device and conversation, a full book evicting the heaviest identity),
keeps every store read out of the shared book's lock and off the event loop, announces every
page that wrote a row, keeps a cut page's cursor when the gap page took its rows, settles
nothing for an item skipped for a future stamp, and writes no file card for an item whose row
did not land. Every RAM table of the compares (the responder's budget, our sent records,
chain counts, parked answers and asks, settled days) is bounded and fair by identity the same
way: a full table drops the first-written key of the identity holding the most (ties: the
identity that came last), in O(log n), and no write scans a table. Units `rev_an_echo_settles_only_days_we_compared_and_never_evicts_another_responder`,
`an_echo_settles_only_days_of_the_digest_we_sent`,
`settled_days_are_bounded_per_conversation_and_a_flood_evicts_only_its_own`,
`dm_compare_store_reads_never_run_inside_the_book`,
`rev_rows_a_page_inserted_are_announced_when_its_chain_stops`,
`rev_a_change_page_emptied_by_the_gap_page_still_names_its_cursor`,
`rev_a_page_whose_item_was_skipped_for_a_future_stamp_does_not_settle`,
`a_dm_item_whose_row_did_not_land_writes_no_file_card`,
`the_compare_budget_evicts_only_the_flooding_identity`,
`fresh_identities_flooding_a_table_displace_one_another`,
`the_chain_counts_evict_only_the_flooding_identity`,
`parked_answers_evict_only_the_flooding_identity`,
`sent_records_evict_the_flooding_identitys_oldest`.

## Residuals

- A reaction signature (`reaction:{mid}:{e}:{ts}`) binds no conversation or channel. A friend
  who is also a co-member can replay our master's channel reaction on post X onto a DM row X
  we hold once we no longer hold the post (for example after leaving the server). Display-only
  attribution of an emoji (Info, extends D-T13); the root cause is sender-chosen message ids.
  Fix in a later wire version by domain-separating DM reaction signatures.
- Wiki `security_write_gates` section 92 lists the rest (D-T7, D-T8, DM-R1, 0.14 peers).
