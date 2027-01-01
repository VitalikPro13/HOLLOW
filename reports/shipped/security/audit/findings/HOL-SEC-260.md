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
Fix commit:  3c67df5d, 6401d030, c920757b, 36ca8be4 and follow-ups (track e15-sec260)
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
  never dropped in this release; the slot caps above are lifetime budgets until a later
  release compacts under the element floor.
- **Owner notice.** When a checkpoint does not fit, the owner's device emits
  `NetworkEvent::CheckpointTooLarge` at most once a day per server
  (`join_verdict::owner_notice_due`, a RAM map bounded at 256).
- **Session A's families (R-CR-33, R-CR-34).** A grant key passes the gate only with a
  holder and a device part of peer id shape. The join lock keeps grants only for the change
  keys of its two newest links whose door it holds (a door-less sibling never counts). Per
  change key the owner's pool holds what ops the owner authored filed for its own devices
  (8 keys, 4 newest grants each), and the shared pool everything else and copies of those,
  256 keys less the owner pool's, the newest grant each (the holder with the most keys
  loses first). A grant is dated by the newest op that carried it under its pool, change
  key and grant key, so the fold is a function of its ops whatever their order; a base
  decides an op exactly when folding it changes nothing, and a base's lock is bounded when
  adopted. The keeper grants only what the fold keeps, so no grant is handed back and
  forth. The chain (256 links) is unchanged: the relay re-verifies it from its base. A
  checkpoint carries 256 endorsed refs (fair by author; a ref dated after its retire is
  refused), 1,024 post windows (authors by standing), at most 128 answered re-fold entries
  (lowest standing going first) beside the 256 unanswered, 64 review items a page with the
  continuation (which resumes inside a stamp group one op wrote past the page), and 1,024
  answer keys in all. The signed shapes (`hollow-refold1`, `hollow-refold-answer1`) are
  unchanged.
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

Because a 0.14.x replica reads no floor, compaction leaves it one cosmetic gap. Once a
cadence checkpoint drops the stamps of the oldest removed pins, emotes and stickers, only
the count floor still decides their adds, so a replay of such an old add folds back on a
0.14.x replica: an old pin, emote or sticker can reappear there until it updates, while
0.15 replicas refuse it. It reaches pins, emotes and stickers only, never access: no
channel, label, assignment or grant tombstone is dropped yet.

For session A's families: a 0.14.x replica keeps more lock grants (nine change keys, four
per key, no key cap), so a staff device past the cap can still open a change key there; it
reads no owner pool, only the shared pool's copies of those grants. A 0.14.x owner device in
a mixed owner shows a continuation's earlier items again (it walks with no `below` filter),
skips the rest of a stamp group cut by a page (it reads no start item) and keeps up to
1,024 answered entries in the checkpoints it writes, which the next 0.15 owner checkpoint
bounds again. A 0.14 entry listed with up to 256 items keeps them until answered.

## Residuals

- The budget (Vitalik, Dec 6): the capped families, 512 live members and the largest
  settling may weigh 12.5 MiB together (was 12). With session A's caps the join key and
  lock measure 0.407 MiB (was 53.36), the carried retires and re-folds 1.367 MiB (was
  123.18), the settling 0.266 MiB, together 2.040 MiB of the 2.06 MiB A's shares take
  (lock 0.42, carried 1.37, settling 0.27; by agreement with session B pins gave 0.03 MiB
  of its share, bans and withdrawn asks 0.02 MiB each: shares, not caps); the whole state at every cap with the largest
  settling is 12.299 MiB (`the_whole_state_at_every_cap_fits_the_budget`). What session
  A's caps cost:
  - a staff device past the 256 grant keys of a change key holds no change key and cannot
    move the lock itself (with 8 devices each, more than 31 staff identities besides the
    owner); it asks no one, the fold simply never keeps its grant, and no keeper offers it;
  - the owner pool keeps the owner's own grants for its own devices out of everyone else's
    reach, but an owner whose devices only mods granted has none, and a mod can file grants
    under any staff identity's key in the shared pool and push that identity's real grants
    out (one grant a key); the owner can always start the chain over;
  - grants of change keys older than the two newest door-holding links are gone, so a mod
    extends at most the lock just below the relay's newest one (`fork_point`); past that
    the owner resets. A grant folded before its lock's door is held is dropped (the keeper
    grants again). A mod holding a kept change key can still fork the lock with siblings
    that hold their doors, or extend it, as it always could; a door-less sibling counts for
    nothing;
  - re-fold reviews list 64 items a page; a person's answer to a full page opens the next
    page (the continuation), a 30-day timeout does not. When the answering device cannot
    walk the lane, a stamp group's last listed item is listed once more;
  - at most 128 answered re-fold entries ride a checkpoint (the lowest-standing author's
    going first, then the oldest `at`), and past 1,024 answer keys in all the oldest answers
    keep only their outcome, signed again by the writing owner device (their history shows
    that device and no item lists);
  - 256 endorsed refs, fair by author. They live only until the ops they name are folded
    into a checkpoint, so the cap limits ops of retired devices the owner has not received
    yet;
  - 1,024 post windows in all, 16 per author, authors by standing. Windows do not age out
    between bases: every removed device keeps one for the server's life, so the bound
    counts removed devices, not time, and an author who is no longer a member ranks after
    every member.
- Member records have no count bound in 0.15 (the span cap is the answerer's, `FOLD_PACE`):
  what the budget leaves (3.48 MiB) holds about 3,570 departed identities at a typical 1 KB
  (7 days of full default pace) or 540 at the worst single span (6.8 KB); evicting
  departed members is left to a later release.
- An element op that reaches a replica more than 90 days late is decided by the floor and
  lost, an access-tightening one (a restriction, a revocation, an unassignment) included.
  On that point 0.15 is looser than a 0.14.x replica, which still folds it. Accepted by
  Vitalik.
- The slot caps are lifetime budgets: a server that reaches 1,000 channel ids or 2,048 grant
  registers refuses fresh ones of that table until a later release compacts removed ones.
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
a_tie_between_holders_is_not_broken_by_their_ids,
a_mods_grants_under_the_owner_get_no_owner_allowance, a_base_lock_is_bounded_when_adopted}`,
`crdt::lock_state::review_tests::{review_two_doorless_siblings_evict_the_tips_grants,
review_garbage_keys_under_the_owner_push_out_its_real_device,
review_a_replayed_grant_string_folds_differently_on_a_base}`,
`crdt::server_state::tests::{review_a_mods_grant_keys_are_unbounded_in_width,
an_adopted_bases_lock_is_bounded}`,
`node::lock_keeper::tests::grants_past_the_key_cap_settle_with_no_churn`, harness
`a260_grants_past_the_key_cap_never_churn`; carried sets (R-CR-34):
`crdt::verdict::tests::{review_one_members_retire_evicts_every_other_endorsement,
a_retire_naming_an_op_after_its_own_clock_is_refused, post_windows_past_the_cap_go_by_standing}`,
`crdt::refold::tests::{answered_entries_past_the_cap_go_oldest_first,
answered_entries_past_the_cap_go_by_standing, answers_past_the_key_budget_keep_their_outcome}`,
`crdt::refold_write::tests::{a_full_page_answered_continues_below_it,
a_checkpoint_bounds_the_answers_it_carries,
review_a_page_cut_inside_one_ops_items_lists_the_rest_later,
a_group_larger_than_a_page_lists_page_by_page}`.
Added after release review: `crdt::floor_tests::{a_backdated_public_opening_under_the_floor_is_still_named_and_closed,
a_014_replica_on_a_compacted_base_regains_no_access_element_by_replay,
a_014_replica_may_regain_a_compacted_cosmetic_add}`.
