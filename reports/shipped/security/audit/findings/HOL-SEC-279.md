# HOL-SEC-279: A first checkpoint let a removed device's posts in after the fact

```
ID:          HOL-SEC-279
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Medium      (Impact M: on a server founded under the cut, every replica that
                         takes the owner's first checkpoint admits and serves the posts a
                         removed or stolen device dates between its post window and that
                         checkpoint, posts the same replica refused the moment before;
                         Exploitability M: needs the removed device's keys and a
                         checkpoint after its removal, which part C writes soon after
                         any retire)
Category:    Authorization (device proof, DEVICE_PROOF_DESIGN section 13)
Component:   rust/hollow_core/src/crdt/verdict.rs (PostGate::allows,
             ServerState::post_cut_ms)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-12, C-03, C-17
Attacker:    whoever holds a device its owner removed (retired, lost or stolen),
             through any replica that relays or serves its posts
Found:       2026-12-06 (track e15-ar41 diagnosis, F1)
Affected:    every client since 0.14.0
Fix commit:  7e0e8c4f (track e15-ar41b)
Disclosure:  private until the 0.15 release
```

## Description

Past a server's cut, a channel post counts only from a device its author's roster counts
(rule 1), under a post window a retire carries (rule 2), or when it is dated before the
lineage's cut clock (rule 3). Rule 3 read the base's `cp_cut`, else the stamped base's own
clock. That clock is right for a server founded before 0.14: its cut is the owner's first
stamped checkpoint, and posts written before it carry no device proof.

A server founded with a committing nonce is cut at its founding. Until its first checkpoint
no stamped base exists and rule 3 admits nothing. The first checkpoint, generation 0, has no
`cp_cut`, so rule 3 read its own clock, and its children copy that clock as theirs. From
then on every replica admitted, live and in backfill, every post a removed device dated
before that checkpoint, however long after its removal. Part C (HOL-SEC-230) has the owner
checkpoint soon after any cadence op, a retire included, so the checkpoint that widened the
gate usually came right after the removal it should have enforced.

## Fix

`ServerState::post_cut_ms` gives rule 3 its clock. On a lineage cut at its founding (the
founding op this id self-certifies, with a nonce that commits to a recovery key) rule 3
admits nothing at all: no honest post predates that cut, so no clock is read. Every
founding op of one id carries the same nonce (the id is derived from the owner and the
nonce), so the answer does not depend on which founding op HOL-SEC-222 keeps. A
self-certifying id whose founding op this replica does not hold yet admits nothing by rule 3
either: the id alone does not show whether its nonce commits. Any other lineage (a
self-certifying server founded before the cut, or a legacy id) reads `cp_cut`, else the
stamped base's own clock, as before. Rule 3 still needs a stamped base, so the change only
narrows: nothing a replica refused before is admitted now. Only the reading changed:
checkpoints write `cp_cut` exactly as before, so a 0.14 replica's parent check
(`agrees_with_parent`) and `base_of` still match every 0.15 checkpoint.

## Interop with 0.14.x

A 0.14.x replica holding the first checkpoint of a server founded under the cut still reads
that checkpoint's clock: it admits and serves the posts a removed device dates before that
checkpoint, and a proof-less post any holder of the master key dates there. A 0.15 replica
refuses them live and in backfill. The two copies of the channel then differ by those posts.
A 0.15 catch-up served such a post filters it like any forged row; the landing applied
nothing, so it settles the compared days with that holder and asks nothing again for it. A
server founded before the cut reads its first checkpoint's clock in both versions.

## Residuals

- Rules 2 and 3 compare a date the author picks (design section 13). On a lineage cut at
  its founding rule 3 no longer reads a date, so only rule 2's window remains, and a removed
  device's own clock running behind is covered by its window, never earlier than its
  removal.
- A replica that holds a stamped base of a self-certifying server but not its founding op
  admits nothing by rule 3 until the op lands. On a server founded before the cut that
  delays its pre-cut history on that replica (a backfill page refused for it settles those
  days and is asked again once the settle lapses); no honest replica gets there, since the
  founding op is never pruned and every join answer carries it.

## Tests

`crdt::verdict::tests::hol279_a_lineage_cut_at_its_founding_admits_nothing_by_rule_3_before_or_after_its_first_checkpoint`
(the review's test: RED before this round, all four probes flipped to admitted at the first
checkpoint), `hol279_a_first_checkpoint_never_widens_rule_3_on_a_lineage_cut_at_its_founding`
(RED before the fix: the removed device past its window, dated before the first
checkpoint, was admitted; a date before the founding is now refused too),
`hol279_a_self_certifying_base_without_its_founding_op_admits_nothing_by_rule_3` (a base
with no founding op refuses a pre-cut date; once the op lands, a lineage cut later admits it
and one cut at its founding still refuses it), `hol279_which_founding_op_of_an_id_is_held_never_moves_rule_3`
(the founder's founding op, a later one signed with the owner's key, or both: one verdict),
`hol279_a_legacy_lineage_reads_its_cut_clock_without_a_founding_op` and
`hol279_a_lineage_founded_before_the_cut_keeps_its_first_checkpoints_clock` (rule 3
unchanged where the cut is the first checkpoint),
`a_post_after_the_cut_needs_a_counted_device_a_window_or_a_pre_cut_date`; harness
`ar41_a_first_checkpoint_never_admits_a_retired_devices_posts_past_its_window` (the gate at
the owner and at the remover, a live post and a backfilled one; RED before the fix on all
four) and `ar41_a_catch_up_settles_on_a_post_only_an_old_replica_admits` (two replicas
whose copies differ by such a post: the post never lands, and two catch-ups each end
without further asks).
