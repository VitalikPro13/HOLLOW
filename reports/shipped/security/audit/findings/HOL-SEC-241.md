# HOL-SEC-241: A channel post with no message id was stored again each time sync served it

```
ID:          HOL-SEC-241                 Status: Fixed in the 0.15 history epic
                                          (track e15-sec241, 2026-11-20; embargoed,
                                          unreleased)
Severity:    Low                         (Impact L: every holder's channel table gains
                                          one copy of such a post at each catch-up that
                                          serves it again, and the post shows duplicated;
                                          nothing is read or forged; Exploitability M: any
                                          member with a modified client, since honest
                                          clients always mint an id)
Category:    Resource exhaustion / Missing de-duplication key
Component:   rust/hollow_core/src/storage/messages.rs (is_row_message_id,
             insert_channel_message_judged, SERVED_CHANNEL_ROW,
             collapse_id_less_channel_copies),
             rust/hollow_core/src/node/message_ops.rs (handle_envelope_channel_message,
             guest_item_accepted),
             rust/hollow_core/src/node/sync_handler.rs (ingest_synced_channel_item_judged),
             rust/hollow_core/src/node/fetch.rs (try_process_channel_msg)
Boundary:    TB-2 (other members of a server)
Traces to:   R-CH-15; CLAUDE.md "message dedup is by message_id, NEVER content"
Attacker:    a member of a server running a modified client
Found:       2026-11-20 (history sync track T1, reported out of scope by its builder
             while checking which rows a newest-first page can name)
Affected:    releases whose channel table de-duplicates only by message id, through
             0.14.4 (the content key earlier builds used was dropped in 0.14)
Fix commit:  8a5fee5a (epic/0.15-history)
Disclosure:  private until 0.15 ships
```

## Description

Channel rows are de-duplicated by message id, and every ingest path checks for an existing
row by that id. The unique index `idx_channel_msgs_msg_id` keys only rows whose id is not
NULL, and a post signed with no id was accepted (the signature's field check allows an
absent slot) by the live, sync and push fetch paths. Such a post therefore landed again
every time a sync page served it, and ascending pages re-serve their last millisecond on
purpose. A member with a modified client could make every holder's table grow with each
catch-up, and holders served their copies on to other devices. An empty id was keyed by
the index and so could hold at most one row, but it was accepted too.

## Fix

Every path that takes a channel post refuses one whose id is absent, empty or not the
signed id shape (`storage::messages::is_row_message_id`, which reuses
`crypto_handler::is_signed_id_shape`), first, before any write, event, banner or vouch:
live `message_ops::handle_envelope_channel_message` (the Olm, MLS and public arms, members
and guests), sync `sync_handler::ingest_synced_channel_item_judged`, both channel arms of
the push fetch's `fetch::try_process_channel_msg`, and the guest page's
`message_ops::guest_item_accepted`. `MessageStore::insert_channel_message_judged` refuses
such a row again as a backstop, so a future path cannot store one. The peer's value is
never logged.

Every read that serves, digests or counts a channel row for another device takes one
predicate, `SERVED_CHANNEL_ROW`: `get_channel_messages_since`, both reads of
`get_channel_messages_since_per_sender`, `channel_page_before`, `get_channel_gap_messages`
and both gap digests, the guest answer `get_visible_channel_messages_before`, and the two
counts behind a page's `total` and `has_more`. A holder therefore never hands its old copies
to a client without the fix, and a held empty id never makes a digest day differ.

`collapse_id_less_channel_copies` runs once per database in the startup window. It keeps
the oldest row per (server, channel, sender, timestamp, text), the content key from before
0.14, deletes the other copies, and sets its mark in `app_settings` in the same transaction.
Message ids predate the first release, so every id-less copy from a released client came
from a modified one, and collapsing by the content key keeps one copy of any genuine row.
A held row with an empty id is kept, since it is the only copy of its post.

Direct messages were checked and need no change: an id-less DM is de-duplicated by the
partial content index `idx_messages_dedup_legacy`, an empty id by the `dm_message_exists`
check every DM ingest path runs, and any other shape fails the signature's field check, so
no DM table grows. That same check dropping every later empty-id DM as a duplicate is a
separate finding, HOL-SEC-253.

Tests: `a_channel_post_without_a_message_id_is_stored_by_no_path` (live, sync, guest and
both push arms, each with an honest control),
`sec241_the_store_takes_no_channel_row_without_a_well_formed_id`,
`sec241_id_less_rows_ride_no_page_and_their_copies_collapse_once`,
`sec241_the_guest_answer_serves_no_id_less_row`,
`sec241_a_held_empty_id_rides_no_page_digest_or_count`; harness
`sec241_an_id_less_post_served_twice_by_sync_never_grows_the_holder`.
