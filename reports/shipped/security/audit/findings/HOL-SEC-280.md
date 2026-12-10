# HOL-SEC-280: A late retire after a checkpoint ignored the window its base carried

```
ID:          HOL-SEC-280
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Low         (Impact L: the remover publishes a retire whose post window is
                         below the one already carried, or the same window again; the
                         post gate keeps the newest window per device, so no post changes
                         verdict, and the extra retires cost the author's quota group;
                         Exploitability L: needs a checkpoint between a retire and its
                         late mint, and for the lower window a remover that cleared the
                         device's rows)
Category:    Integrity (device proof, DEVICE_PROOF_DESIGN sections 8.2 and 13)
Component:   rust/hollow_core/src/crdt/verdict.rs (ServerState::retire_payloads)
Boundary:    TB-1 (our own device's writes)
Traces to:   R-CH-12, C-17
Attacker:    none; a remover's own late mint after its retire was compacted
Found:       2026-12-06 (track e15-ar41 diagnosis, F2)
Affected:    every client since 0.14.0 (no release read the base's window here)
Fix commit:  7e0e8c4f (track e15-ar41b)
Disclosure:  private until the 0.15 release
```

## Description

A retire carries the device's post window, the later of the removal time and the newest
date the remover holds of what that device proved (AR-41). A late mint (a retire round
that minted again) writes the larger of the window it computes and what our counted
retires already hold, so it never narrows. `retire_payloads` read "what our retires hold"
from the log, stored rows and held ops only.

Once the owner's checkpoint folded our retire into its base, the retire left the log and
its window lived only in the base's `cp_posts_until`. A late mint then saw no held window:
it wrote the window again on every chunk, and when the remover had cleared the device's
rows in the meantime, its window fell back to the removal time and the mint wrote that
lower date, alone in a retire of its own when nothing else was named.

## Fix

`retire_payloads` also takes the window the base carries for (us, that device), counted
only when the view counts the device that signed it, the same rule the gate and the next
checkpoint apply (`carried_posts_until`). Every chunk carries the largest of the three, and
a lone retire is minted only for a date past all of them.

## Interop with 0.14.x

No wire or fold change. A 0.14.x replica reads windows the same way, newest per device.

## Residuals

None known.

## Tests

`crdt::verdict::tests::review_a_late_mint_after_a_checkpoint_never_writes_below_the_base`
(RED before the fix: the chunk carried 900 under the base's 9,000) and
`review_a_window_the_remover_cleared_is_not_minted_again_below_the_base` (RED before the
fix: a lone retire at the removal time; also: a later date still moves it, and a base
window by a signer the view no longer counts, or of another device or another identity,
holds nothing).
