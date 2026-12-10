# HOL-SEC-252: A DM could take a channel post’s message id and reach its reactions

```
ID:          HOL-SEC-252                 Status: Fixed (track e15-sec247, 0.15, embargoed)
Severity:    Low
Category:    Authorization / Integrity
Component:   storage/messages.rs (insert, reconcile_dm_by_timestamp, the reaction tables), node/message_ops.rs (dm_reaction_target_ok), node/sync_handler.rs (dm_sync_items)
Boundary:    TB-2 (peer devices)
Traces to:   R-CH-21
Attacker:    a friend who is also a member of a server we share
Found:       2026-11-22 (e15-sec247 design and its review)
Affected:    every release through 0.14.4
Fix commit:  fcb2564f (track e15-sec247, 0.15)
Disclosure:  private until 0.15 ships
```

## Description

Message ids are chosen by their sender and the reaction tables are keyed by id alone. A
friend's DM reusing a channel post's id passed the DM reaction gate, so DM reaction paths
wrote that post's reactions and DM pages served them back out.

## Fix

No DM row takes an id a channel post holds (both DM id writes refuse it in the same
statement); a DM row that shares one anyway (stored before 0.15, or before its post) takes no
DM reaction, rides no DM page and is never keyed. Channel paths never read the DM tables, so
no DM can keep a post out. Residual: such a row shows the post's reactions locally.

## Tests

units `a_dm_never_takes_a_channel_posts_id_and_a_later_post_lands`, `a_dm_reaction_on_a_shared_id_is_refused_and_unkeyed`, `dm_message_id_writes_refuse_a_channel_id`.
