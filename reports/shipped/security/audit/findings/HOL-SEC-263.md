# HOL-SEC-263: Emotes, stickers and labels had no stored cap, and removals minted stamps

```
ID:          HOL-SEC-263
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability L: needs MANAGE_EMOTES
                         or MANAGE_ROLES)
Category:    Resource exhaustion / Denial of service
Component:   rust/hollow_core/src/crdt/server_state.rs (op_allowed Emoji*, Sticker*,
             Label* arms, emote_fits, sticker_fits, label_fits, assignment_fits,
             label_fields_fit, the EmojiAdded and StickerAdded apply arms, rederive's
             leave arm, compact_removed), crdt/limits.rs (MAX_LABELS,
             MAX_LABEL_SLOTS, MAX_LABELS_PER_MEMBER,
             MAX_REMEMBERED_LABELS_PER_MEMBER, MAX_LABEL_COLOR_BYTES)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-27, R-CH-25
Attacker:    a member whose role holds MANAGE_EMOTES or MANAGE_ROLES
Found:       2026-11-23 (session B, while designing the HOL-SEC-260 fix)
Affected:    every release through 0.14.4
Fix commit:  3c67df5d, 7a886ce1 (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

The state kept every emote and sticker added; the limit of 50 was a cut taken when the
list was read, not a limit on what was stored. Labels had no count limit and no bound on
their name or color. `EmojiRemoved`, `StickerRemoved` and `LabelDeleted` of something
that did not exist, and `LabelUnassigned` of a label the member did not hold, still minted
a stamp under the string they named. Every removed element kept its stamp for the server's
life. Together these let a member with those permissions grow the state and every owner
checkpoint past the 16 MiB cap, with the consequences described in HOL-SEC-260.

## Fix

- **Emotes and stickers.** A fresh name or hash past `MAX_SERVER_EMOTES` /
  `MAX_SERVER_STICKERS` (50, what the list already showed) is refused at its point in the
  fold, and the apply arm repeats the cap for the re-fold path; a re-add of a live one
  passes. A removal names a live one. Removed ones are remembered up to the newest 100 by
  each cadence checkpoint, with a count floor that decides late adds only (HOL-SEC-260).
- **Labels.** At most 100 live labels and 200 label ids remembered, live or deleted
  (`MAX_LABELS`, `MAX_LABEL_SLOTS`, a lifetime budget until a later release); a label id has the
  channel id characters and at most 16 bytes (the app writes 12), a name 1 to 100 characters with no control character, a color at most
  16 bytes. A delete names a live label.
- **Assignments.** An assignment needs a live label and a current member (the live-label
  rule is HOL-SEC-275's, R-CH-25), and each member holds at most 16 live labels
  (`MAX_LABELS_PER_MEMBER`, counting live labels only, so dead assignments never fill it)
  and has at most 20 labels remembered (`MAX_REMEMBERED_LABELS_PER_MEMBER`, assigned or
  not). A member's own toggles may fill only 12 of them (`MAX_SELF_REMEMBERED_LABELS`):
  the other 8 take fresh labels only from an author with Manage Roles, so a member
  cannot use up the room staff need to give it an access label. An unassignment needs
  that label held by that member at its point, live or dead, so a dead assignment stays
  removable.
- **Leave.** A member's leave or removal clears every label it holds, dead ones included,
  as unassignments stamped at the leave's clock, so a late assignment from the span that
  ended stays decided and a rejoined member starts with no labels.
- All are judged by `op_allowed` at the op's point in the fold, so every replica refuses
  the same op.

## Interop with 0.14.x

On 0.14.x replicas emotes and stickers past 50 are stored (and still shown only up to 50),
the 101st label, an assignment past 16 per member and labels after a leave are kept. The
emote and sticker difference is cosmetic. The label and assignment ones are narrower on
0.15: a label 0.15 refuses grants nothing there. 0.14.4 already refuses an assignment of a
missing label (HOL-SEC-275); 0.14.0 to 0.14.3 keep it.

## Residuals

- The label slot cap and the 20 remembered labels per member are lifetime budgets until a
  later release compacts removed ones: a server that reaches 200 label ids refuses fresh ones until then.
  A member whose 20 are used up can be given only labels it already remembers, so staff
  who themselves churn 8 fresh labels through one member lose the way to give it a new
  access label until then (a channel grant still opens one channel to it).
- Product change: labels no longer survive a leave and rejoin, as roles never did; on
  0.14.x replicas they still do.
- Near a cap, a late older op can push a newer one out at its point, as with HOL-SEC-258.

## Tests

`crdt::channel_cap_tests`: `emotes_past_50_are_refused_in_the_fold_and_a_readd_passes`,
`stickers_past_50_are_refused_in_the_fold`, `emote_sticker_and_label_removals_name_live_elements`,
`labels_are_capped_and_their_fields_bounded`, `a_fresh_label_id_needs_a_slot`,
`an_unassignment_names_an_assigned_label`, `a_dead_assignment_can_be_unassigned`,
`a_members_labels_are_capped_and_dead_ones_never_fill_it`,
`a_members_remembered_labels_are_capped`, `a_members_own_toggles_leave_staff_room_for_an_access_label`,
`a_leave_clears_the_members_labels_and_a_rejoin_has_none`;
`crdt::floor_tests::emote_and_sticker_floors_decide_adds_only`;
`crdt::server_state::tests::hs275_a_deleted_label_cannot_be_assigned` (the live-label rule);
`crdt::table_014_tests::a_014_style_fold_and_ours_differ_only_where_the_table_says`.
Added after release review: `crdt::channel_cap_tests::two_replicas_agree_on_emotes_and_labels_in_different_orders`.
