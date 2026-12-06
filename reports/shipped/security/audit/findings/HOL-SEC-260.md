# HOL-SEC-260: Channels, their tombstones, pins and grants could grow a server past its checkpoint cap

```
ID:          HOL-SEC-260
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: once a server's state no longer fits the 16 MiB
                         checkpoint cap, the owner never writes a base again, the
                         undecided log only grows, and a lost or stolen device can no
                         longer be settled on that server; permanent short of deleting
                         the server. Exploitability L: needs MANAGE_CHANNELS)
Category:    Resource exhaustion / Denial of service
Component:   rust/hollow_core/src/crdt/limits.rs (new), crdt/server_state.rs
             (op_allowed channel, layout, pin and grant arms, channel_fits, pin_fits,
             grant_fits, grant_moot, compact_removed, the apply head and the
             ChannelAdded / ChannelRemoved / grant arms, retain_bounded),
             crdt/dominance.rs (Floors, element_op, Judge::dominates, Stamps.{pin_floor,
             emote_floor, sticker_floor}), crdt/fold.rs (Base floors, base_of and
             floors_behind, checkpoint_json_at, author_due_checkpoint, part_a_keeps,
             accept_join_snapshot, checkpoint_overflows), node/sync_handler.rs
             (author_due_checkpoints, the grant handlers), node/join_verdict.rs
             (owner_notice_due), node/types.rs and api/network.rs (CheckpointTooLarge)
             session A's families: crdt/lock_state.rs, node/lock_keeper.rs,
             crdt/dominance.rs (JoinLock arm), crdt/refold.rs, crdt/refold_write.rs,
             crdt/operations.rs (MAX_ENDORSED_REFS, MAX_POSTS_UNTIL)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-22, R-CR-23, R-CR-24, R-CR-32, R-CR-33, R-CR-34
Attacker:    a member whose role holds MANAGE_CHANNELS
Found:       2026-11-23 (session A's CRDT review, designed and built by session B)
Affected:    every release through 0.14.4
Fix commit:  pending (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

A server's state had no limit on its channels. `ChannelAdded` took any number of channels
with names and categories of any length up to the 1 MiB op bound, the visibility and
posting label lists of a channel had no length limit, and `ChannelRemoved` of an id that
never existed still minted a tombstone stamp under that string. Every removed channel
kept its stamps for the server's life, so add and remove churn grew the state without
bound even when few channels were live. Channel grants took any channel string and any
peer string, were never cleared with their channel, and had no count limit; pins had a
per-channel cap (HOL-SEC-258) but none across the server.

All of it rides every owner checkpoint, whose state is capped at 16 MiB. Once the state
no longer fits, `author_due_checkpoint` fails every hour and the owner never writes a new
base: the undecided log only grows until its byte quota refuses new ops, every late op
rebuilds over the whole log, and settling a lost or stolen device on that server, which
needs a checkpoint, stops working. Nothing short of deleting the server brought it back
under the cap, and the owner was not told.

## Fix

- **Declared standard.** Every bound the fold puts on a server lives in `crdt/limits.rs`,
  and a new growable table joins it with its bound.
- **Channels.** At most 500 live channels (`MAX_CHANNELS`, text and voice alike). A channel
  id the state has never stamped also needs a free slot under `MAX_CHANNEL_SLOTS` = 1,000
  (live plus removed ones still remembered); re-adding a remembered id needs none, and
  nothing is ever evicted to make room. A name or category is 1 to 100 characters with no
  control character (Unicode Cc), a label list at most 16 label ids with no repeats, and a
  removal names a live channel. `op_allowed` judges each at the op's point in the fold, and
  the apply arm repeats the channel cap for the re-fold path, so every replica refuses the
  same op.
- **Pins and grants.** Besides 50 per channel, at most 1,000 live pins per server
  (`MAX_PINS_PER_SERVER`; a re-pin passes). A grant names a live channel and a target of
  peer-id shape whose member record is held under that raw id (never the local resolver);
  a grant set also needs a current member, and a fresh register needs room under
  `MAX_GRANTS` = 2,048 (revoked ones included). A channel's removal sets its grant registers
  to 0 at its clock (a register write, nothing deleted), and an older grant op on a channel
  removed or made again later changes nothing (`grant_moot`). The app resolves a grant's
  target to its master before authoring.
- **The element floor.** The owner's cadence checkpoint (`author_due_checkpoint`, never a
  settling) sets `cp_elem_floor` to 90 days behind the lower of its wall clock and its HLC,
  never below its parent's. Every element op (`dominance::element_op`, an exhaustive match:
  channel, layout, pin, pin companion, label, assignment, emote, sticker and grant ops, and
  a public channel's closing; never an opening, a membership op or a withdrawal) dated at
  or below it is decided by the base: it drops at the door and the apply head ignores it.
  The door, the digest and the voids read one effective value per base (`Floors::over`, the
  newest of the base's own and its parent's). A checkpoint whose element floor sits less
  than 90 days behind its own clock, or whose count floor sits ahead of it, is no base
  (`floors_behind`). A join snapshot carries no floor. A row a part A recovery hold keeps is
  stored dormant, never dropped (`part_a_keeps`).
- **Count floors for cosmetic tables.** The cadence checkpoint keeps the stamps of the
  newest 5 unpinned messages per channel and the newest 100 removed emotes and stickers;
  the newest stamp it drops becomes that scope's floor, which decides late adds only
  (`MessagePinned`, `EmojiAdded`, `StickerAdded`, and a pin companion whose pin was
  dropped). An unpin or removal is never decided by a count floor, so an admin's churn can
  only suppress a late cosmetic add. A removed channel takes its pin floor with it.
- **No access compaction in 0.15.** Channel, label, assignment and grant tombstones are
  never dropped in this release; the slot caps above are lifetime budgets until 0.16
  compacts under the element floor, gated on the 0.16 relay floor.
- **Owner notice.** When a checkpoint does not fit, the owner's device emits
  `NetworkEvent::CheckpointTooLarge` at most once a day per server
  (`join_verdict::owner_notice_due`, a RAM map bounded at 256).
- **Session A's families (R-CR-33, R-CR-34).** The join lock keeps grants only for its two
  newest change keys, 256 grant keys each (the holder with the most keys loses first, the
  owner's first 8 keys always stay), the owner's 4 newest grants per key and anyone else's
  newest; the keeper grants only what the fold keeps, so no grant is handed back and forth.
  The chain (256 links) is unchanged: the relay re-verifies it from its base. A checkpoint
  carries 256 endorsed refs, 256 post windows, at most 128 answered re-fold entries beside
  the 256 unanswered, 64 review items a page with the continuation, and 1,024 answer keys
  in all. The signed shapes (`hollow-refold1`, `hollow-refold-answer1`) are unchanged.
- **Upgrade.** These rules ship under one fold-rules generation bump (`FOLD_RULES` 3, shared
  with HOL-SEC-261..266 and the 0.14.4 rules; R-CR-32), so the first start of this build
  folds every anchored server once, and a legacy state has its stamp keys trimmed on load
  (`retain_bounded`).

## Interop with 0.14.x

A 0.14.x replica (0.14.4 included) keeps the 501st channel, a fresh id past 1,000,
over-long names and categories, label lists past 16, grants on a missing channel, a
non-member or past 2,048, and folds an element op more than 90 days late. Beside a 0.15
replica it can therefore show more channels and grants; the grant difference is narrower
on 0.15 (a grant 0.15 refuses opens nothing there). A 0.14.x replica holds no floor; a
0.14.x owner's cadence child carries none, and the base keeps its parent's floor for one
generation. A 0.14.x owner's checkpoint makes every replica take that owner's verdicts, as
before. Ops are unchanged on the wire.

For session A's families: a 0.14.x replica keeps more lock grants (nine change keys, four
per key, no key cap), so a staff device past the cap can still open a change key there; a
0.14.x owner device in a mixed owner shows a continuation's earlier items again (it walks
with no `below` filter) and keeps up to 1,024 answered entries in the checkpoints it
writes, which the next 0.15 owner checkpoint bounds again. A 0.14 entry listed with up to
256 items keeps them until answered.

## Residuals

- OPEN (session A's families, a cap decision pending): with session A's caps the join key
  and lock measure 0.442 MiB (was 53.36), the carried retires and re-folds 1.008 MiB (was
  123.18), the settling 0.266 MiB, together 1.716 MiB against the 1.49 MiB A's shares may
  take; the whole state at every cap with the largest settling is 11.975 MiB, inside the
  12 MiB budget only through the slack in this track's shares.
  `the_whole_state_at_every_cap_fits_the_budget` stays ignored until Vitalik picks the
  rest. What the caps built so far cost:
  - a staff device past the 256 grant keys of a change key holds no change key and cannot
    move the lock itself (with 8 devices each, more than 31 staff identities besides the
    owner); it asks no one, the fold simply never keeps its grant, and no keeper offers it;
  - the protection against a garbage grant (a mod sealing junk under another staff key) is
    4 grants deep for the owner's keys and 1 for everyone else's, and a mod can file grants
    under any staff identity, the owner's included, and push that identity's real grants
    out of the cap; the owner then starts the chain over;
  - grants of change keys older than the two newest are gone, so a mod extends at most the
    lock just below the relay's newest one (`fork_point`); past that the owner resets;
  - re-fold reviews list 64 items a page; a person's answer to a full page opens the next
    page (the continuation, now built), a 30-day timeout does not;
  - at most 128 answered re-fold entries ride a checkpoint (the oldest `at` going), and
    past 1,024 answer keys in all the oldest answers keep only their outcome, signed again
    by the writing owner device (their history shows that device and no item lists);
  - 256 endorsed refs and 256 post windows in all. Endorsed refs live only until the ops
    they name are folded into a checkpoint, so the cap limits ops of retired devices the
    owner has not received yet. Post windows do NOT age out between bases: every removed
    device keeps one for the server's life, so once 256 newer windows exist an old one is
    dropped, and a replica that holds neither that window nor the retire refuses that
    device's posts dated after the cut (in a busy server, roughly half a year of device
    removals). Open for Vitalik: a per-window age bound or 0.16 compaction.
- Member records have no count bound in 0.15 (the span cap is the answerer's, `FOLD_PACE`):
  what the budget leaves (3.98 MiB) holds about 4,080 departed identities at a typical 1 KB
  (8 days of full default pace) or 617 at the worst single span (6.8 KB); 0.16 evicts
  departed members.
- An element op that reaches a replica more than 90 days late is decided by the floor and
  lost, an access-tightening one (a restriction, a revocation, an unassignment) included.
  On that point 0.15 is looser than a 0.14.x replica, which still folds it. Accepted by
  Vitalik.
- The slot caps are lifetime until 0.16: a server that reaches 1,000 channel ids or 2,048
  grant registers refuses fresh ones of that table until 0.16 compacts removed ones.
- A grant cannot be revoked for an id that has no member record; a legacy register for such
  an id stays until its channel is removed.
- Near a cap, a late older op can push a newer one out at its point, as with HOL-SEC-258.
- A legacy (32-hex, not yet checkpointed) server judges the caps in arrival order until its
  first owner checkpoint (AR-10).
- The owner's checkpoint notice exists as an event; its owner-only line in the server's
  access settings is built separately.

## Tests

`crdt::channel_cap_tests`: `channels_are_capped_in_the_fold`,
`a_removal_frees_a_live_place_and_a_fresh_id_needs_a_slot`, `a_removal_names_a_live_channel`,
`channel_names_categories_and_label_lists_are_bounded`,
`apply_lands_no_channel_past_the_cap_or_the_slots`; `crdt::floor_tests`:
`element_op_classifies_every_payload`, `a_cadence_floor_decides_late_element_ops_only`,
`a_settling_never_advances_a_floor_and_compacts_nothing`, `a_floor_ahead_of_its_writer_is_no_base`,
`a_join_snapshot_dates_nothing`, `every_judge_site_reads_the_same_floor`,
`pin_compaction_keeps_the_newest_unpins_and_decides_adds_only`,
`emote_and_sticker_floors_decide_adds_only`, `a_removed_channel_takes_its_pin_floor`,
`pins_are_capped_per_server`, `a_grant_needs_a_live_channel_a_recorded_member_and_room`,
`a_removed_channel_lifts_its_grants_and_decides_older_ones`,
`a_grant_verdict_ignores_the_local_resolver`, `no_new_fold_clause_reads_the_resolver`;
`crdt::record::tests::records_never_carry_a_pin_companion`; `join_verdict::notice_tests::an_owner_notice_shows_once_a_day_per_server_and_kind`;
`crdt::table_014_tests::a_014_style_fold_and_ours_differ_only_where_the_table_says`;
`crdt::hold::tests::a_part_a_hold_keeps_its_rows_through_a_floor_advance`.
`crdt::limits_tests::the_whole_state_at_every_cap_fits_the_budget`; join lock (R-CR-33):
`crdt::lock_state::tests::{a_grant_flood_keeps_the_lock_within_its_bounds,
the_kept_grants_do_not_depend_on_the_order_ops_fold_in,
decides_is_true_exactly_when_folding_the_op_changes_nothing,
a_tie_between_holders_is_not_broken_by_their_ids}`,
`node::lock_keeper::tests::grants_past_the_key_cap_settle_with_no_churn`, harness
`a260_grants_past_the_key_cap_never_churn`; carried sets (R-CR-34):
`crdt::refold::tests::{answered_entries_past_the_cap_go_oldest_first,
answers_past_the_key_budget_keep_their_outcome}`,
`crdt::refold_write::tests::{a_full_page_answered_continues_below_it,
a_checkpoint_bounds_the_answers_it_carries}`.
*Planned*: `a_backdated_public_opening_under_the_floor_is_still_named_and_closed`,
`a_014_replica_on_a_compacted_base_regains_nothing_by_replay`.
