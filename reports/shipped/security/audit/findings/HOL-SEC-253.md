# HOL-SEC-253: A DM with an empty message id was stored and swallowed every later one

```
ID:          HOL-SEC-253                 Status: Fixed (track e15-sec247, 0.15, embargoed)
Severity:    Low
Category:    Availability
Component:   node/swarm.rs (DirectMessage arm, FileHeader sentinel), node/fetch.rs (handle_direct_message, persist_inline_image), the DM batch arms, storage/messages.rs (insert)
Boundary:    TB-2 (peer devices)
Traces to:   R-CH-21
Attacker:    a friend
Found:       2026-11-22 (e15-sec247 design and its review)
Affected:    every release through 0.14.4
Fix commit:  fcb2564f (track e15-sec247, 0.15)
Disclosure:  private until 0.15 ships
```

## Description

DM ingest took an empty message id. The row was stored under "", and `dm_message_exists("")`
then dropped every later DM with an empty id as a duplicate: the DM twin of HOL-SEC-241.

## Fix

Every DM ingest path (live Olm, the FileHeader sentinel row in the node and the push fetch,
the friend and sibling sync landings, the push fetch's DM insert) refuses an absent, empty or
malformed id before any write or event; the store refuses an empty or malformed one too.

## Tests

harness `s247_an_empty_id_dm_is_refused_and_a_later_honest_dm_still_lands`, unit `a_dm_with_an_empty_message_id_is_refused_on_every_ingest_path`.
