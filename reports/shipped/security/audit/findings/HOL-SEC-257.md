# HOL-SEC-257: A guest checked every post and reaction of a public page with no bound

```
ID:          HOL-SEC-257
Status:      Fixed in the 0.15 history epic (embargoed, unreleased); moot since 0.14.4,
             which removed public channels and the guest view (HOL-SEC-272)
Severity:    Medium (Impact M: the guest's event loop stalls for seconds per page,
             so its node stops reading and sending until the page is done;
             Exploitability M: needs only a device that can reach the guest room of a
             server with a public channel, no membership and no ask of the guest)
Category:    Denial of service / Unbounded work on untrusted input
Component:   rust/hollow_core/src/node/swarm.rs (the PublicChannelSyncResponse arm),
             rust/hollow_core/src/node/message_ops.rs (guest_item_accepted,
             sync_reaction_accepted)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-03, the HOL-SEC-255 page budget (R-CH-17)
Attacker:    any device that can send into a guest room
Found:       2026-11-23 (hostile review of track e15-t9t4, the twin of HOL-SEC-255)
Affected:    every release with public channels and guest views, through 0.14.3
Fix commit:  e2fcf4cb (track e15-t9t4)
Disclosure:  private until the 0.15 release
```

## Description

A guest viewing a public channel accepts `PublicChannelSyncResponse` pages and judges every
item before it shows anything: the post's signature, its hidden-flag proof and the signature
of every reaction it carries. The handler ran that loop on the node's event loop with no cap
on the number of items, no cap on the reactions of one item and no budget for the page. A
guest keeps no asked-set for these pages, so the only bound was the relay's 64 MiB message
size. The member-side twin (HOL-SEC-255) measured one item padded to that size, about 275,000
reactions, at 14.3 seconds of verification on one core; the guest arm did the same work for
any sender in its room.

## Fix

`sync_handler::bound_guest_page` runs first in the arm, before any check. A page of more than
`PAGE_ITEMS_MAX` (2,048) items is refused whole. Any other page goes through
`cap_page_changes`, the member page's bound: three reactions per reactor spelling and 1,536
in all per item, 64 removals per item, and a budget of 4,096 signature checks per page,
spent from the newest post down as a guest walks. A post that does not fit ends the page
there and the page reads as having more, so the guest asks for the rest as it scrolls. Guests
store nothing, so a cut page only shows fewer posts at once. Honest members pack their pages
under the same budget (`fit_page`), so an honest page is never cut.

Tests: `a_guests_public_page_is_bounded_before_any_check` (the item cap, the per-item and page
budgets, and a source-order check that the arm bounds the page before `guest_item_accepted`).
Mutants MF4a (the item cap removed) and MF4b (the arm skipping the bound) are killed.
