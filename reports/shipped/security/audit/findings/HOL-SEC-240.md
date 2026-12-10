# HOL-SEC-240: A history sync page could grow past the relay's frame limit and never arrive

```
ID:          HOL-SEC-240                 Status: Fixed in the 0.15 history epic
                                          (track T1 fix round, 2026-11-20; embargoed,
                                          unreleased)
Severity:    Low                         (Impact M: a channel's history sync stops at
                                          the page that holds the planted rows, for every
                                          joiner and every catch-up that reaches it, and
                                          the same holds for DM, sibling and guest pages;
                                          live delivery is untouched and nothing is read
                                          or changed; Exploitability L: needs a member to
                                          post many rows near the body cap in characters
                                          JSON escapes, or to pile reactions onto the rows
                                          of one page)
Category:    Uncontrolled resource consumption / Availability (an answer too large to deliver)
Component:   rust/hollow_core/src/node/sync_handler.rs (fit_page, channel_page_items,
             dm_sync_items, guest_page_items, fit_guest_page),
             rust/hollow_core/src/storage/messages.rs (channel_page_before)
Boundary:    TB-2 (other members of a server, friends)
Traces to:   R-RB-06; HOL-SEC-185 (the same page mechanics, its tie-break residual)
Attacker:    a member of a server, or a friend for DM pages
Found:       2026-11-20 (hostile code review of history sync track T1, proven by
             t1rev_a_closed_millisecond_page_fits_one_relay_frame and
             t1rev_preexisting_an_ascending_page_fits_one_relay_frame before the fix)
Affected:    every release through 0.14.4 (ascending channel pages, DM friend, DM gap,
             sibling pages, and guest pages through 0.14.3); the newest-first page track T1 added had the same
             flaw before its fix round and never shipped
Fix commit:  194c93aa (epic/0.15-history)
Disclosure:  private until 0.15 ships
```

## Description

A sync page was bounded by its row count and by the link preview budget only. Neither
measures what the page serializes to. A post at the 64 KiB body cap written in characters
that JSON escapes as `\u00XX` grows to six bytes a character, and reactions ride each item
with no count at all, so a page of such rows serialized well past the relay's 64 MiB frame
(about 84 MB for one crowded millisecond of newest-first rows and about 79 MB for an
ascending page in the review's tests). The relay refuses a frame that large, so the page
never arrived. The asker could not move past it, and every later ask for the same stretch
met the same page, so the history below it stayed out of reach for every device that asked.
The same count-only bound applied to DM friend pages, the DM gap re-serve, sibling backfill
pages and guest pages.

## Fix

Every page is cut by its serialized size in one packer, `sync_handler::fit_page`, used by
`channel_page_items` (ascending and newest-first channel pages), `dm_sync_items` (DM friend,
DM gap and sibling pages), `guest_page_items` and `fit_guest_page` (the guest page with its
sender cards). Each packed item's exact serialized length, escaping and reactions included,
is counted on top of a 4 KiB envelope allowance, and the page ends before the item that
would pass `SYNC_PAGE_WIRE_BYTES` (24 MiB of JSON, which is 32 MiB after Olm's base64, half
the relay frame). A cut sets `has_more`, so the page continues through the existing page end
mechanics as a contiguous slice. The first item of a page always rides, so every page moves
the walk forward; if that item alone passes the budget, its reactions are trimmed to fit
(every stored row already passed the body and card caps, so only reactions can make one row
that large).

The same commit gives newest-first pages a total order every holder shares, (timestamp,
message id), with the `ChannelSyncRequest.until_mid` cursor and
`MessageStore::channel_page_before` reading strictly below it, so a crowd of posts in one
millisecond can no longer hide the history below it on a newest-first walk.
`upgrade_channel_time_index` adds the message id to the channel time index in the startup
window.

Residuals, recorded in the wiki row: a reaction flood on one post can thin the reactions
that sync for it; an ascending or DM page whose single millisecond outweighs the budget
still stalls, and guest pages still page by timestamp alone (both HOL-SEC-185 class).

Tests: `t1rev_a_closed_millisecond_page_fits_one_relay_frame`,
`t1rev_preexisting_an_ascending_page_fits_one_relay_frame`,
`reactions_count_toward_the_wire_budget`, `t1f_a_row_past_the_page_budget_rides_alone`,
`a_dm_page_fits_the_wire_budget`, `a_guest_page_fits_the_wire_budget`,
`w1m_fit_page_counts_the_pin_and_the_map` (the payload v4 blob pin and extension map count
too), `t1rev_one_heavy_millisecond_never_hides_the_history_below_it`,
`desc_page_walks_one_crowded_millisecond_by_its_cursor`; harness
`t1h_a_crowded_millisecond_walks_down_by_its_cursor`.
