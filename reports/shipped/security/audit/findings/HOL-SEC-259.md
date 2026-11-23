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
Affected:    every release with DM catch-up, through 0.14.3
Fix commit:  pending (track e15-mfix)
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

A DM page lands only as an answer to an ask we sent that device, and only up to a budget, and
the check runs before any verify. Every DM sync ask we build gives the device it goes to page
credits (`DmChangeAsks::grant_pages`): four for the routine ask, a change-only ask or a
continuation, one for the next page of a chain. Credits last 30 minutes and a device holds
at most 16 at a time. A page from a device with no credit left, or past 24 pages in a minute, is refused
whole (`DmChangeAsks::admit_page`). A friend that asks us is asked back once per ask, so
asking us buys a friend more credit; the per-minute limit bounds that, so one device never
gets more than 24 pages a minute verified. The credits live in the process-wide DM book, keyed
by device, in a bounded table where a full one drops a key of the identity holding the most.
A device we never asked writes nothing there.

0.14.x interop: a 0.14.x friend sends `DmSyncBatch` only when it answers our
`DmSyncRequest` (at most a gap page and a main page), and 0.15 sends at most four pages for
one ask (gap, main, change and a parked change part). Neither carries a nonce on its next
pages, so the credit is counted per device, not per nonce. An honest page is never refused.
An answer delivered more than 30 minutes after our ask is refused, and the next catch-up asks
again.

Tests: `an_unasked_dm_page_lands_nothing` (RED without the check: the page landed),
`an_asked_dm_page_and_its_next_pages_land` (a chain of next pages keeps landing),
`a_device_lands_at_most_its_window_of_pages` (credits refilled by asks never pass the
per-minute limit; a device never asked is refused). Mutants M15 (a device never asked is
admitted), M15b (the receive arm skips the check), M16 (no per-minute limit), M17 (a next
page grants nothing) and M18 (a routine ask grants nothing) are killed.
