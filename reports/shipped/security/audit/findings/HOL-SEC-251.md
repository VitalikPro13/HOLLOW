# HOL-SEC-251: A DM sync page carried the file card of any file a row named

```
ID:          HOL-SEC-251                 Status: Fixed (track e15-sec247, 0.15, embargoed)
Severity:    Low
Category:    Information disclosure
Component:   node/sync_handler.rs (dm_sync_items)
Boundary:    TB-2 (peer devices)
Traces to:   R-CH-21
Attacker:    a friend whose signed DM names another file id
Found:       2026-11-22 (e15-sec247 design and its review)
Affected:    every release through 0.14.4
Fix commit:  fcb2564f (track e15-sec247, 0.15)
Disclosure:  private until 0.15 ships
```

## Description

`dm_sync_items` joined each row's file card by `file_id` alone. A sender chooses the file id
its signed message names, so a row naming a file id from another conversation or a channel
made our page serve that file's card (name, type, size, thumbnail) to the friend.

## Fix

A card rides only when `files.context_type = 'dm'`, its `context_id` is the row's conversation
and its `message_id` is the row's id; the DM change key hashes only that card.

## Tests

unit `a_dm_page_serves_only_what_belongs_to_its_conversation`.
