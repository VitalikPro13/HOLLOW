# HOL-SEC-255: A padded channel sync page could stall a member's event loop

```
ID:          HOL-SEC-255
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium (Impact M: the node stops reading and sending for seconds per page while it
             verifies; Exploitability M: any member device the victim asks for a fill,
             catch-up or peek)
Category:    Denial of service / Unbounded work on untrusted input
Component:   rust/hollow_core/src/node/sync_handler.rs (receive_channel_page, the responder's
             fit_page)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-17
Attacker:    a member device the victim asks for history
Found:       2026-11-22 (T5 design review, session B)
Affected:    every release with channel sync, through 0.14.4
Fix commit:  e2fcf4cb (track e15-t9t4); DM twin fcb2564f (track e15-sec247)
Disclosure:  private until the 0.15 release
```

## Description

A received channel page was bounded only by the relay's 64 MiB message. Removals per item
were capped, but reaction adds per item were not, and each costs a signature verification
and a post-gate judgement inline on the event loop. Measured on cloud-build (release build,
one AMD EPYC-Milan core): one item padded to the 64 MiB limit, 275,036 reactions, held
`ingest_synced_channel_item_judged` 14.3 s; with the cap, 14.8 ms. The number of items on a
page was unbounded on receive too.

## Fix

`cap_page_changes` runs in `receive_channel_page` right after the page is matched to our ask
and before anything is judged: per item at most three reactions per reactor spelling, 1,536
in all and 64 removals; per page a budget of 4,096 signature checks, spent in walk order.
The post that does not fit and every post past it are dropped whole, so no post lands without
the changes it carried, and the page reads as having more: the rest is asked again from the
last post kept. A page with more than 2,048 items is refused whole. Responders pack every page
under the same budget in the same order (`fit_page`), so an honest page is never cut. The
guest twin is HOL-SEC-257.

DM twin fixed in e15-sec247 (dm_sync::cap_dm_page_changes).

Tests: `an_item_with_too_many_reactions_keeps_only_its_cap`,
`a_page_padding_reactions_costs_at_most_its_verify_budget`,
`a_capped_page_never_stamps_the_check`, `a_page_past_the_item_cap_is_refused_whole`,
`rev_a_capped_fill_page_never_loses_reactions_for_good`,
`an_honest_page_of_busy_posts_fits_the_receivers_budget`; bench
`bench_a_page_padded_to_the_wire_limit` (#[ignore]).

Residuals: an honest post with reactions from more than 512 distinct identities would lose the
surplus on sync (the server's MLS group holds at most 512 members at a time).
