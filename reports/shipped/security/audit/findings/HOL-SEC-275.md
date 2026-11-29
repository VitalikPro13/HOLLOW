# HOL-SEC-275: a deleted access label could be assigned again and still opened its channel

```
ID:          HOL-SEC-275                 Status: Fixed in 0.15 (embargoed until release)
Severity:    Low                         (Impact M: a plain member reads and posts in a
                                          restricted channel, takes its subgroup key and
                                          is served its history, while every screen says
                                          the channel is Admin+ only with no labels;
                                          Exploitability L: needs a member holding Manage
                                          roles who runs a modified client)
Category:    Access control
Component:   rust/hollow_core/src/crdt/server_state.rs (op_allowed LabelAssigned arm,
             holds_any_label)
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-CH-25, R-CH-01
Attacker:    a member with the Manage roles permission and a modified client
Found:       2026-11-28 (hostile review of the issues wave track i-ui, #174, finding F2)
Affected:    every client since access labels (#32), through 0.14.3
Fix commit:  pending (local branch fix/issues-ui)
Disclosure:  with the release that ships it
```

## Description

Deleting a label removes it and its assignments, but its id stays in every channel gate
that named it until an admin rewrites the gate. A gate whose ids are all gone still
replaces the role ladder, so the channel is Admin+ only, and since #174 the channel
settings say exactly that and list no label.

Nothing stopped the dead id from being assigned again. An assignment dated after the
delete applied, the rule that judges every remote op checked only that the author held
Manage roles and that the target was a member, and the check behind every channel gate
matched any id the member held, existing or not. A member with Manage roles and a
modified client could sign such an assignment and give a plain member read and post
access to the channel, its MLS subgroup and its history. The member list shows only
labels that exist, so no screen showed the access.

## Fix

Two layers. In the fold, an assignment must name a label the server holds at the
assignment's own point: one made after the delete is refused for every author, while one
made before it is judged where it was made and is then removed by the delete, in either
arrival order. A label created again under the same id takes fresh assignments only:
creating it strips every assignment of the id held from before the create. The
check behind the visibility and posting gates counts only labels that exist, so an
assignment that reaches a state anyway (from an older member's fold or a checkpoint)
opens nothing, and with it the subgroup and history serving that ask the same check.
Such an assignment can reach a state three ways: on a replica that applies ops in
arrival order (a server with no anchor), when an assignment dated after the delete
arrives before the delete, so the label still exists and the delete cannot undo the
later stamp; from an older member's fold; or from a checkpoint (an older owner's, or an
updated owner's that held one the first way).

## Test

Harness `hs275_a_deleted_label_assigned_again_opens_nothing`: an admin's signed
assignment of the deleted id, and one it signed before the delete and carried in after
it, reach the owner and the member; neither is held, the member cannot see the channel
and is not a subgroup leaf, while the same forged assignment of a live label lands.
Unit `crdt::server_state::tests::hs275_a_deleted_label_cannot_be_assigned` (refused
after the delete, allowed before it and after the label is made again) and
`hs275_a_dead_label_assignment_opens_no_gate` (a held dead assignment opens neither
axis and serves no history). Both fail with the fix removed. From the second review:
`review2_a_dead_assignment_a_re_creation_revives_diverges_legacy_replicas` (two
arrival-order replicas agree and neither revives a dead assignment when the id is made
again) and `review2_a_checkpoint_carries_a_dead_assignment_a_re_creation_revives` (a
dead assignment a checkpoint carried stays dead after the re-creation) fail without the
strip on re-creation; `hs275_a_create_between_the_delete_and_an_assignment_keeps_it_in_every_order`
keeps an assignment dated after the re-creation in all six arrival orders.

## Residuals

- A member still on 0.14.3 or older keeps applying such an assignment and admitting its
  holder until it updates: it serves that member the channel's history, and if it leads
  the channel's subgroup it can add the member's device. Updated members refuse the op,
  hold that subgroup commit and let it lapse unmerged, and refuse the device's Welcome,
  so they never encrypt to it or serve it: the channel's subgroup stays held or forked
  while an old member leads, until an updated leader removes the device.
- A later change to the `LabelCreated` payload that old builds cannot read leaves the
  label absent on those builds, so its holders lose access there. This fails closed, but
  the signed shape has to stay readable.
