# HOL-SEC-242: A copy of a held message moved its signature onto the row without naming the row's other signed fields

```
ID:          HOL-SEC-242                 Status: Fixed in the 0.15 history epic
                                          (track e15-sec242, 2026-11-20; embargoed,
                                          unreleased)
Severity:    Low                         (Impact L: a held message stops verifying
                                          under its own fields, so it no longer
                                          replicates and its proof checks fail; nothing
                                          is read and no one else's words are forged;
                                          Exploitability L: needs the author's
                                          master key, so the author or a removed device
                                          that kept it, or for cards a stale honest copy
                                          of an edit that was later undone)
Category:    Integrity (a signature bound to fields the row does not hold)
Component:   rust/hollow_core/src/node/message_ops.rs (copy_names_held_dm_row,
             dm_copy_names_row, row_signed_at, stamp_same_words_dm_edit, signed_slot,
             handle_envelope_link_preview_set),
             rust/hollow_core/src/node/swarm.rs (DmSyncBatch, DmSiblingSyncBatch arms),
             rust/hollow_core/src/node/fetch.rs (persist_direct_message,
             handle_link_preview_set, handle_edit_message),
             rust/hollow_core/src/node/sync_handler.rs (item_matches_row,
             apply_synced_channel_card, repair_wedged_sender),
             rust/hollow_core/src/storage/messages.rs (reconcile_dm_by_timestamp,
             stored_stamp)
Boundary:    TB-2 (friends and other members of a server), TB-3 (a removed device
             that kept the master key)
Traces to:   R-E2-04; CLAUDE.md "message signing = sign_message_versioned ... Edit/delete
             sigs bind the row's FULL extras"
Attacker:    a holder of the author's master key: the author, or one of the author's
             devices that was removed and kept the key
Found:       2026-11-20 (fix round of the payload v4 track W1, whose review found the
             pin and map half of the same class)
Affected:    every release with v2 message signatures through 0.14.4
Fix commit:  64115ea8 (epic/0.15-history)
Disclosure:  private until 0.15 ships
```

## Description

When a copy of a DM we already held came back through the friend's DM sync, a sibling's
backfill or the push fetch's caption promotion, its signature, edit stamp or link card
could land on the stored row after a compare of only the payload v4 blob pin and extension
map. The copy's post date, reply target, attachment, ordering stamp and album were never
compared with the row, unlike the channel side's `item_matches_row`. A holder of the
author's master key could so leave a held row whose signature covered fields the row does
not hold. Such a row verifies under none of its own fields, stops replicating and fails its
proof checks.

The date was a second gap. A write that keeps the row's words (a link card, an edit mark, a
late caption, a sender repair) landed a signature over whatever date the frame named. Live
and pushed cards verified over the frame's date rather than the row's, and a pushed edit
with the same words stamped `edited_at` while keeping the old signature. Each of these left
a row that no longer verified. On the channel side, synced cards and sender repairs had the
same date gap.

## Fix

A copy counts as the held row only when it names the same reply target, attachment,
ordering stamp, album, blob pin and extension map, and for a channel post the same post
date (`message_ops::copy_names_held_dm_row`, which calls `dm_copy_names_row`, is the DM
twin of `sync_handler::item_matches_row`). An empty reply, file or album slot counts as
absent on both ends, read the way the signature reads it (`message_ops::signed_slot`,
shared with channel sync), and the ordering stamp compares exactly. A copy that fails the
compare is another version and is dropped whole, with its edit, card, deletion, file card
and reactions, never used to rewrite the row. An edit with new words still applies, since
its signature covers its own words and date. A DM's post date is not compared, because a
DM edited while it waited in the pending queue leaves with its edit's date and signature
(`rewrite_pending_entry_if_edited`), and no device proof binds a DM's post date.

Anything that lands without new words must be signed over the date the row verifies under,
`message_ops::row_signed_at` (its last edit, else its post date): synced DM cards
(`apply_synced_link_preview`), the push caption promotion, synced channel cards
(`sync_handler::apply_synced_channel_card`) and sender repairs
(`sync_handler::repair_wedged_sender`, which now runs only for the version the row holds).
Live and pushed cards (`message_ops::handle_envelope_link_preview_set`,
`fetch::handle_link_preview_set`) verify over the row's date and ignore the frame's, which
is what the honest signer `sign_attached_preview` signs. A same-words edit mark
(`stamp_same_words_dm_edit`, used by sync and by `fetch::handle_edit_message`) lands only on
a row already holding that signature.

Two store changes keep rows verifiable: `MessageStore::reconcile_dm_by_timestamp` keeps the
words it replaces as an edit, and a signed row keeps exactly the ordering stamp its
signature binds, none included (`stored_stamp`), where an insert used to invent one. The
HOL-SEC-241 id check still runs first at the shared channel insert.

One legacy shape stays refused: a row whose stamp an old insert defaulted while its
signature binds none. It never verified under its own fields, and a synced edit of it would
not either.

Tests: `a_dm_copy_names_the_held_row_only_with_every_signed_field`,
`legacy_dm_rows_meet_their_honest_copies`, `sec242_a_drained_edit_meets_the_authors_copy`,
`sec242_a_signature_lands_only_over_the_rows_date`,
`sec242_a_live_card_verifies_over_the_rows_date` (DM and channel),
`reconcile_keeps_replaced_words_as_an_edit`, `reconcile_keeps_a_stampless_items_stamp_absent`,
`a_signed_stampless_channel_post_keeps_its_stamp_absent`,
`a_caption_naming_another_file_or_stamp_never_promotes_the_sentinel`,
`sec242_a_pushed_card_signed_over_another_date_never_lands`,
`sec242_a_pushed_same_words_edit_never_breaks_the_row`,
`legacy_channel_rows_meet_their_honest_copies`,
`sec242_a_synced_channel_card_signed_over_another_date_never_lands`,
`sec242_a_wedged_row_repair_takes_only_its_own_version`; harness
`a_synced_dm_with_another_file_or_stamp_leaves_the_held_row`,
`sec242_a_synced_copy_with_another_edit_date_leaves_the_held_row_verifying`,
`sec242_a_drained_dm_takes_later_synced_changes` (friend and sibling arms each).
