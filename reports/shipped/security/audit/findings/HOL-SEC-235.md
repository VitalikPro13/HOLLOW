# HOL-SEC-235: A key in force before the loss kept admitting during a recovery hold

```
ID:          HOL-SEC-235                 Status: Fixed in the release after 0.14.3
                                          (track a16-sec235, 2026-11-27)
Severity:    Medium                      (Impact M: whoever holds the owner's lost device
                                          knows the invite key in force, so the people it
                                          hands the link to join while the restore waits,
                                          and they stay members after the settling, which
                                          exists to cut that device's reach; Exploitability
                                          M: needs the owner to have a second device that
                                          set the key and still counts, and a recovery
                                          whose settling waits, the normal F5 timeline)
Category:    Authorization / Key management
Component:   rust/hollow_core/src/crdt/hold.rs (join_key_waits, owner_cut_ms,
             stale_admission, takes_secrets), rust/hollow_core/src/node/join_verdict.rs
             (verdict, Verdict::Later), rust/hollow_core/src/node/roster_book.rs
             (remove, cut_record_ms), rust/hollow_core/src/crdt/settle.rs
             (settling_input)
Boundary:    TB-2 (other members of a server)
Traces to:   CLAUDE.md "server joins = the JOIN LOCK ... Invite reset (JoinKeySet, owner
             only) retires the old key="; wiki security_write_gates §80 ("Who a key from
             before the loss admits"); R-CR-10
Attacker:    whoever holds the owner's lost or stolen device, and the people it hands the
             server's invite link to, all with unmodified clients
Found:       2026-11-26 (HOL-SEC-234 fix round, by reading; proven by the harness test below)
Affected:    0.14.3
Fix commit:  (lead fills in)
Disclosure:  with the release that carries the fix
```

## Description

Every owner device holds the server's join key, so the device the person lost knows the
key in force when it was lost. During the recovery hold (from the moment a member learns of
the recovery until the owner's settling lands) members refused only a key the lost device
had set itself (`join_key_dropped`). A key set before the loss by an owner device the
recovery keeps (a second laptop) went on admitting newcomers, although the lost device knew
it too: a link its holder handed out let people in until the person picked the restore
point. The settling then replaced the key but kept those members, since a member the view
counts had admitted them. The owner's own devices never enter a recovery hold, so they
admitted on that key too.

## Fix

The join key is judged by its stamp against the owner identity's newest cut, the same rule on
members and on the owner's devices (Vitalik, Nov 27). The cut (`ServerState::owner_cut_ms`)
is the owner roster's newest recovery time (`Authority::cut_ms`); on the owner's own devices
the view raises it to the newest cut their HOL-SEC-229 cut-off record holds, which a
lost-or-stolen removal now also writes (`roster_book::remove`), since a removal statement
carries no time; and a member holding a recovery of the owner's devices also counts the
moment it learned of it (`Recovery.owner_at`: the trigger, or when a part A hold first grew by
an owner device). While the key in force was set at or before that cut, a newcomer's ask
waits (`ServerState::join_key_waits`, read in `join_verdict::verdict` after the reset-link
gate and before every gate that names the server): `Verdict::Later` sends no answer, writes
no ring resolution and no `join_resolutions` mark, and keeps nothing of the ask (`may_keep`).
The joiner's ask stays open (a refusal never ends a join). However a hold ends (a settling,
a counted retire, a kept owner device's checkpoint), the old key keeps waiting until a key set
after the cut replaces it, or the base is a settling written after the cut that put the key
in force (`key_from_settling_after_cut`), so old links stay paused until an invite reset. A
key set after the cut admits as before, so the server stays joinable by new links.

A newcomer let in after the cut on a key from before it (by an older client or a member that
had not heard of the cut, `hold::stale_admission`) takes no join key, door or checkpoint: not
from a member during a hold (`admitted_by_view`, through every admitter), and not from an owner
device until a checkpoint of theirs follows the cut. The owner's settling drops such
admissions (`settling_input`, with the cut-off record's time, so a lost removal's settling
drops them too); this fold-side drop is deterministic, and no per-replica state enters
`admission_allowed`.

## Test

Harness `a_key_in_force_at_the_trigger_admits_nobody_during_the_hold` (F5 restore keeping
the laptop that set the key: before the fix J admitted the newcomer by that key during the
hold; after it neither J nor the restoring install admits it, the ask is never answered or
resolved, and after the settling the same ask is answered as a reset link). Units in
`crdt::hold::tests`: `a_key_in_force_at_the_owners_recovery_waits_until_a_new_one_is_set`,
`a_hold_that_ends_without_a_settling_keeps_the_old_key_waiting`,
`on_a_server_we_own_a_key_from_before_our_cut_off_waits`,
`a_pre_loss_key_folded_after_the_trigger_waits`,
`a_hold_grown_by_the_owners_loss_judges_by_when_it_grew`,
`a_step_back_that_restores_an_older_key_keeps_it_waiting`,
`a_stale_admission_during_the_hold_takes_no_fresh_key`,
`an_owner_device_hands_no_secret_to_a_newcomer_let_in_on_a_key_from_before_the_cut`,
`the_settlings_own_key_never_waits_on_a_recovery_dated_ahead`,
`a_key_the_cut_off_phone_set_after_the_cut_is_no_fresh_key`,
`keys_set_after_reads_the_keys_a_base_brought_by_their_stamps`; and
`join_verdict::tests::a_key_from_before_the_owners_cut_leaves_a_newcomer_unanswered`,
`roster_book::tests::{a_lost_removal_records_its_cut_for_the_settling_and_the_join_gate,
a_retire_records_no_cut, cut_record_ms_is_the_latest_cut_or_mark}`,
`authority_view::tests::an_entrys_cut_is_the_recovery_raised_by_our_own_record`,
`record::tests::a_settling_keeps_no_newcomer_let_in_after_the_cut_off_on_an_older_key`.

## Residual risk

- A removal statement carries no time. A member learns of an owner device's lost removal
  only through its own hold; a member that opens none (the lost device wrote nothing it
  holds) admits on the old key until the settling, which drops what it admitted after the
  cut. Owner devices other than the remover hold no record of the removal and do the same.
  A signed removal time in the roster would close this.
- A member's view of a lost removal ends with its hold. Such a hold ends only by the
  settling (which replaces the key) unless a counted retire or the view counting the device
  again decides it first; then the old key admits there again, and a later settling drops
  whom it admitted.
- Wall clocks: a recovery may be dated up to 10 minutes ahead and op stamps drift up to 5
  minutes, so a key or an admission stamped that close to the cut is judged by its stamp
  alone. A key set by the person right after a recovery dated ahead may wait until a later
  one; the settling's own key never does. An admission stamped just before the cut by a
  clock behind survives the settling.
- A member that learned of the owner's recovery late treats keys set before it learned as
  from before the cut, until its hold ends.
- Invite links shared before the loss stop working until the person sets a new link or a
  settling does; this also holds for an identity that recovered before this fix and never
  settled its servers.
- A part A hold of another member's lost device leaves the key alone: that device's link
  keeps working until the owner resets the invite link.
- The chooser's trial fold (`record_input`) does not apply the settling's drop, so the pick
  screen may list a member the settling then drops.
