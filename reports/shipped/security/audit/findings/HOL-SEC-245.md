# HOL-SEC-245: A change to a channel post that a device missed live never reached it

```
ID:          HOL-SEC-245
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium (Impact M: a deletion, edit or reaction removal stays undone on the devices
             that missed it, so a post its author deleted can stay readable there for good;
             Exploitability L: needs no attacker, only a device offline at the wrong time)
Category:    Integrity / Missing synchronization of changes
Component:   rust/hollow_core/src/node/sync_handler.rs (build_channel_sync_batch, the catch-up
             asker), rust/hollow_core/src/storage/messages.rs (the gap digest)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-17
Attacker:    none needed; any member device that missed a change live
Found:       2026-11-20 (history sync design review, session B)
Affected:    every release with server channels, through 0.14.4
Fix commit:  e2fcf4cb (track e15-t9t4)
Disclosure:  private until the 0.15 release
```

## Description

A change to a channel post that both copies already hold (the author's deletion, an edit, a
link card or file card, a reaction added or removed) travels live. A device that was offline
or behind when it went out only had catch-up to fall back on, and catch-up never carried it:
rows were picked by their sender's mark less 30 minutes, and the gap digest hashed each row's
id and date only, so a held row whose content had changed compared as equal. The device kept
the old text, the deleted post or the removed reaction until something else touched the row.

## Fix

Every changed row carries a convergent change key (`storage/messages/change_keys.rs`): a hash
of what the row holds (edit date and text, hidden flag, card digests, the reaction state that
can ride an item), dated at its latest change under the stored stamp limit. Triggers mark a
row dirty and only a background step computes keys, so nothing hashes on the event loop. A
catch-up ask carries a per-day digest of the keys of the last 30 days; a member serves the
rows of every day that differs, only from where it vouches and only from keys it computed,
and echoes what it compared. Each served change is judged as a live one is (the author's or
reactor's signature, the device gate past a cut, the stamp limit). Synced reaction removals
ride the page under the reactor's own signature. A responder's echo counts only when it
answers the digest the asker sent; compares are rate limited per channel and per asking
device; a day a member served that changed nothing is not asked of it again for six hours.

Tests: `hs245_a_deletion_missed_live_heals_by_catch_up`,
`gap_rows_of_a_busy_day_page_forward_by_their_cursor`,
`a_change_landing_during_a_refresh_keeps_its_row_dirty`,
`a_reactor_flooding_removals_never_hides_another_reactors_removal`,
`a_synced_removal_needs_the_reactors_signature`,
`every_change_stamp_past_its_limit_is_refused_by_the_store`,
`a_change_echo_settles_only_days_of_the_digest_we_sent`,
`one_devices_compares_are_capped_across_channels`; harness
`t9_a_deletion_missed_live_heals_on_the_next_catch_up`,
`t9_a_reaction_removal_and_an_edit_missed_live_heal`,
`t9_an_014_shaped_responder_never_stamps_and_still_catches_up`.

Residuals: a change dated more than 30 days back is never compared; a member choosing many of
its own reactions can hide one of its own changes from one comparison (the day hash is an
XOR fold); DM changes missed live heal in the DM twin's track (HOL-SEC-247).
