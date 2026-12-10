# HOL-SEC-259: A friend's DM sync pages landed whether we asked for them or not, with no limit

```
ID:          HOL-SEC-259
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Low (Impact L: the node's event loop spends up to 4,096 signature
             checks on every page, so a steady stream of pages slows its reading
             and sending; Exploitability L: needs a device we hold an Olm session
             with, in practice a friend's device or one of our own)
Category:    Denial of service / Unbounded work on untrusted input
Component:   rust/hollow_core/src/node/dm_sync.rs (receive_friend_batch),
             rust/hollow_core/src/node/dm_change_asks.rs (the page credits)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-20, the HOL-SEC-255 page budget (R-CH-17)
Attacker:    a friend's device (or any device holding an Olm session with us)
Found:       2026-11-23 (hostile review of the merged 0.15 history epic)
Affected:    every release with DM catch-up, through 0.14.4
Fix commit:  a96e7c9e, 0dd763a9 (track e15-mfix)
Disclosure:  private until the 0.15 release
```

## Description

`receive_friend_batch` lands every `DmSyncBatch` that reaches it: each post's signature,
each reaction and each removal it carries is checked on the event loop. Since HOL-SEC-255's
DM twin a page costs at most 4,096 checks, but nothing tied a page to an ask of ours or
limited how many pages one device could send. A friend's device could send page after page
and keep our loop busy verifying for as long as it kept sending. Channel pages have needed an
ask of ours since the 0.15 history tracks T1 and T2; DM pages did not.

## Fix

A DM page lands only as an answer to an ask we sent that device, and the check runs before
any verify. Every DM sync ask we build gives the device it goes to page credits
(`DmChangeAsks::grant_pages`): four for the routine ask, a change-only ask, a continuation or
an ask back, one for each next page we ask for. Credits last 30 minutes and a device holds at
most 16 at a time. A page from a device with no credit left is refused whole
(`DmChangeAsks::admit_page`). Credit alone decides, so a page we asked for is never refused.

What a friend can make us verify is bounded where we ask, never where its answers land:

- Next pages are paced per friend IDENTITY (`resolver::resolve`), over all its devices: at
  most 24 next-page asks a minute (`DmChangeAsks::next_page`). One past that waits in a
  bounded per-device hold (4) and goes, credited, once the window frees
  (`due_next_pages`, on the change-key tick); a long honest chain is slowed, never cut.
- The ask back (#152) that answers a friend's catch-up ask still goes once per ask (a new
  anchor is asked back at once, or a friend back within the minute is missed), but at most
  three times a minute per device whatever its `since` or digest (`should_ask_dm_back`,
  `DM_ASK_BACKS_PER_GAP`), so a friend varying its asks never buys an ask back, and its
  credit, per request.

So one friend identity gets at most 24 next pages a minute plus four pages per ask of ours
(routine, ask back, change-only, continuation) to each of its devices. The credits live in the
process-wide DM book, keyed by device, the pacing keyed by identity, in bounded tables where a
full one drops a key of the identity holding the most. A device we never asked writes nothing
there.

Our own devices (`DmSiblingSyncBatch`, re-review follow-up): a sibling page lands only within
30 minutes of a backfill ask or next page we sent that device (`grant_sibling` /
`admit_sibling_page`). One sibling ask serves every conversation the sibling holds, so the
window is a time, not a page count.

0.14.x interop: a 0.14.x friend or sibling sends a DM page only when it answers our ask (at
most a gap page and a main page per conversation), and 0.15 sends at most four pages for one
friend ask (gap, main, change and a parked change part). Neither carries a nonce on its next
pages, so the credit is counted per device, not per nonce. An answer delivered more than 30
minutes after our ask is refused, and the next catch-up asks again.

Tests: `an_unasked_dm_page_lands_nothing` (RED without the check: the page landed),
`an_asked_dm_page_and_its_next_pages_land`, `a_device_lands_at_most_its_credit`,
`next_page_asks_to_one_identity_are_paced_to_the_window`,
`an_ask_back_goes_at_most_a_few_times_per_device_a_window`, `an_unasked_sibling_dm_page_lands_nothing`, and
the re-review's `rr_an_honest_long_dm_chain_is_never_cut` (RED on the first fix: page 25 of 28
was refused) and `rr_one_friend_identity_lands_at_most_one_window_over_its_devices` (RED on
the first fix: 48 pages over two devices). The first fix's per-device window refused honest
pages and multiplied by the friend's devices; the re-review (Nov 23) replaced it with the
pacing above.
