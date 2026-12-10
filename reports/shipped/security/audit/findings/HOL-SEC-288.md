# HOL-SEC-288: a witness count flood keeps the honest restore point out of the check, and the thief's line becomes the pick

```
ID:          HOL-SEC-288
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Medium      (Impact H: an owner's restore after a stolen device offers the
                         thief's checkpoint as the clear answer and does not list the honest
                         point at all, so restoring it keeps what the thief did after the
                         loss; Exploitability L: needs the stolen owner device, 16 or more
                         puppet identities the thief admitted as members and that answer
                         online, and honest members who are not the owner's contacts; the
                         ask-slot residual below needs 64 online puppets)
Category:    Integrity of ownership recovery (device-proof restore, DEVICE_PROOF_DESIGN 8.4)
Component:   rust/hollow_core/src/node/witness.rs (content_order, WitnessDesk::receive,
             take, keep_record, hold), node/restore_flow.rs (checked_contents, rejudge,
             the kept rows), node/swarm.rs (SyncResponse witness arm),
             storage/messages.rs (scrubs)
Boundary:    TB-1 (member witnesses answering a fresh install's restore asks)
Traces to:   R-CR-12, DEVICE_PROOF_DESIGN 8.4 step 2, wiki security_write_gates section 63
Attacker:    a thief holding the owner's stolen device (so it signs checkpoints with that
             device's proof) plus puppet identities it admitted to the server after the
             loss, before the owner's recovery reached the members
Found:       2026-12-10 (hostile review 3 of fix/015-sec234b; pre-existing check by the
             fix builder on v0.14.4-beta and integ/0.15)
Affected:    v0.14.0-beta to v0.14.4-beta and integ/0.15 a86d1038 (checkpoint ranking and
             the 16-content check since 0.14.0, the record flood since 0.14.3 when records
             shipped)
Fix commit:  ff8cdda2, c18351a1, 032e5750 (fix/015-sec234b follow-up)
Disclosure:  private until the 0.15 release
```

## Description

A person whose only device was stolen recovers on a fresh install F, which restores each
server it owns from what members witnessed before the moment T the person last had the
device (section 8.4). Each witness names the newest checkpoint it folded before T, and the
judgment rests on one guarantee: one honest witness blocks a puppet line, because puppets the
thief admits after T are never members of a checkpoint written before T.

That guarantee only holds when the honest point X is checked. Step 2 checked at most 16
distinct contents, ranked by `content_order`: named by a contact first, then by how many
identities name them, then the newest. The ranking counted every device of an identity
toward every content it named, counted witnesses the view never counts, and broke ties on
the newer date a witness claims. The thief holds the owner's device, so it can sign any
number of checkpoints that check as bases, chain them on X and list its puppets as members.
F asks those puppets, because honest members' states and join answers list them after the
thief admitted them (up to 64 identities, three devices each).

With 16 such checkpoints each named by three puppet devices (16 puppets), X, named by two
honest members who are not F's contacts, ranked 17th and was never checked. A witness
naming an unchecked content does not count, so the honest witnesses dropped out of the
judgment, the thief checkpoints formed one continuous line, and the newest became the PICK.
The chooser then showed "restore it as it was", naming puppets as the members who
confirmed it, and X was not even in the list of points. Choosing it writes a settling that
stands on the thief's checkpoint.

Records (a member with no checkpoint before T names a record of the owner ops it stored,
0.14.3) had the same shape: at most 16 kept per server, a new one entering only by evicting
one named by at most one witness DEVICE. Eleven puppets with three devices each filled the
16 slots two devices apiece, and an honest member's record never got in, so its witness never
counted.

The 0.15 branch that kept witness answers across a restart (review 3 of fix/015-sec234b)
moved the content copies into one held set ranked the same way (16 slots, distinct asked
identities, the smaller content winning ties), so the flood also evicted X from the held set
live and after a restart.

## Fix

- One charge per identity (`WitnessDesk::charges`): each asked identity is charged exactly
  one content or record: of its answers that name one, the one folded longest ago (then the
  newest received). Step 1 takes the oldest of devices that disagree, so the charge does
  too; a newer sibling answer never moves it, and an answer naming nothing adds nothing. A
  content or record stays held only while some identity is charged with it. (Review 4: the
  first version charged an identity its newest answer even when that answer named nothing,
  so an honest member's phone answering "none" after its desktop named X released X, and the
  thief line became the pick.)
- At most 3 answers per asked identity (`take`, `retire_round::ASKED`), that identity's
  oldest giving way: the book holds at most 192 answers a server (64 identities) and never
  refuses a member that answers late, however many devices puppets bring each ask round.
- Room for every charge: at most 64 contents and 64 records a server (`CONTENTS_MAX` =
  `MAX_ASKED`), and `checked_contents` checks all of them. F asks at most 64 identities, so
  a count flood can never evict or leave unchecked the point an honest member names.
- Bytes give way fairly: past 64 MiB of contents the heaviest share gives way (`gives_way`:
  bytes split across the identities naming a content, then the fewest namers, then one no
  contact or friend's entry lists, then the newcomer), never by age, size alone or device
  count. A share of at most 1 MiB (64 MiB over 64 identities) never gives way, and an honest
  X lighter than every puppet share always stays. The checkpoint wire cap (16 MiB) is below
  the budget, so X alone always fits.
- A content is checked as a base of our replica when it is held (`base_of_content`), so a
  checkpoint that is no restore point takes no room. Its facts are kept with it and checked
  again only if the anchor owner changes. A content our replica cannot judge yet (it names
  no anchor owner) is held unchecked and checked at each judgment, never refused for good.
- Checking every point: held contents are judged from their kept facts. A record check whose
  every op we hold verifies them and folds our whole replica, whatever the record's length,
  so at most one such fold runs a tick (`RECORD_FOLDS_PER_TICK`); a record listing an op we
  do not hold costs only lookups in one held-op index built once a tick and never waits.
  Never-checked records go first, fewest ids first, then the oldest check. A check stands
  until our replica changes. The restore does not leave its wait, even past the 2-minute
  bound, while a record named by an answer that arrived within those 2 minutes was never
  checked (`WitnessDesk::stage`), so puppet records that answer first cannot get a pick
  shown before an honest record counts. That hold ends at `RECORD_WAIT_MAX_MS` (the wait
  plus one 2-second tick per answer the wait can bring, 3 devices of each of 64 asked
  identities, 504 s, so puppet records arriving in the wait never push an honest one past
  it); past it, and for an answer that arrived
  after the wait, a never-checked record still counts for nothing (`restore_flow::seen_of`:
  no identity counted, no point) until a check of it runs. Each ask takes ONE answer: the
  first answer to a nonce uses it up, so a device cannot re-answer one ask with a fresh
  record every tick (review 5: two puppets doing so kept one record unchecked, and the
  restore waiting, forever).
  The fold still runs on the event loop: one batch tick can carry one fold of the server
  (about 200 ms on a 5,000-op server in a release build). Moving record checks off the
  event loop (`spawn_blocking` on a snapshot) is planned after 0.15.
- Ask order: the identities passed on for asks are the 129 smallest the checked contents
  name that have a device online and are not counted yet, filtered before the cut. Members
  named by equally many sources are asked in the order of a hash salted per list (random,
  RAM only), never by their id, which is free to grind.
- Answers per identity: at most 3; its oldest "none" gives way first, else its oldest, and
  a "none" never takes the place of an answer naming something (it is refused), so later
  "none" answers from an identity's other devices never release the record or content it
  named (review 5).
- Kept rows: each record now lives in its own row (`restore_witness_rec:{sid}:{id}`), written
  once like the content rows, size-checked before it is read and dropped when its ids do
  not recompute its id. Both scrubs clear the new prefix.

## Residual

- Bytes: an honest point is safe from byte eviction while its share is at most 64 MiB over
  64 identities, so a point named by n honest members is safe up to n MiB. A point named by
  ONE member whose checkpoint is larger than 1 MiB can give way to 63 puppet checkpoints
  padded to its size. The thief needs 63 admitted puppets and a server whose checkpoint is
  above 1 MiB, and a tie resolves for a point a contact or a friend's entry names. Keeping
  the checked facts of an evicted content (so it still counts) is planned after 0.15.
- Ask slots (pre-existing since 0.14.0): F asks at most 64 identities a server. Puppets the
  stolen device admitted are listed by every honest member's join answer (those members
  folded the admissions) and by the thief's own answer, so each puppet has one more source
  than an honest member who is not F's contact and whom no friend's entry names. With 64
  or more puppets ONLINE when F asks, every ask goes to a puppet, no honest witness answers,
  and the puppet line is the pick. Grinding ids no longer helps (ties are salted), but the
  source count does. An honest member a contact or a friend's entry names is always asked
  first. Pinned by `review4_residual_puppets_named_by_more_sources_take_every_ask_slot`.
- Waiting: puppet records naming ops we hold each cost one fold, one a tick, so 64 of them
  hold the restore at "Checking" for about two minutes (64 batch ticks) before any record is
  judged; the restore waits, it never shows a wrong pick. Past `RECORD_WAIT_MAX_MS` it goes
  on with what was checked: an honest record still unchecked then counts for nothing until
  its check runs, so the screen may first show the points the checked answers name and
  follow once it counts (as any witness arriving late).
- Charge order against step 1 (review 5, planned after 0.15): an identity is charged the
  answer folded longest ago, while step 1 takes the OLDER POINT by generation. An honest
  member whose second device holds a thief checkpoint it cannot date (upgraded to 0.14
  after T, so it answers -1, ranked oldest) is charged the thief point, and its dated X is
  released when it is the only honest namer. Needs T before 0.14 reached that device and a
  sole honest namer; not a regression. Pinned (ignored in the default run) by
  `review5_an_honest_undated_sibling_naming_a_thief_point_drops_x`.

## Test

RED on v0.14.4-beta and on integ/0.15 a86d1038 (the test code added to an export of each,
logs `.team/r4/pre_v0144.log`, `.team/r4/pre_a86d.log`):
`restore_flow::tests::a_count_flood_never_keeps_the_honest_point_out_of_the_check` ("the
honest point was kept out of the check (pick Some(<newest thief checkpoint>))") and
`witness::tests::a_record_flood_never_keeps_an_honest_record_out` ("the honest member's
record was kept out by puppet records"). RED on 7aa0dd3e as well, with review 3's
`review3_puppet_named_thief_checkpoints_never_evict_the_honest_point`.

Green with the fix, plus `review3_tie_by_size_with_as_many_puppets_as_honest_namers`,
`a_byte_flood_gives_way_by_heaviest_share`,
`the_heaviest_share_gives_way_then_the_fewest_namers_then_the_unlisted_then_the_newcomer`,
`held_contents_are_ours_bounded_and_fair` (rewritten: a checkpoint that is no base takes no
room, an identity counts once, a "none" never moves its charge),
`a_held_content_is_checked_again_when_the_owner_changed`,
`a_content_our_replica_cannot_judge_yet_is_held_unchecked`,
`every_asked_identity_keeps_its_own_record_past_sixteen`,
`a_record_an_identitys_newer_answer_dropped_is_not_kept_after_a_restart`,
`a_contents_namers_note_a_listed_member`,
`record_checks_are_paced_and_kept_until_the_replica_changes`,
`the_named_identities_are_the_smallest_each_once`, `kept_rows_over_their_caps_keep_the_answers`
(record rows), the scrub tests; harness
`pr216_a_device_that_held_nothing_before_t_keeps_what_the_lost_device_did_before_t`.

Review 4 (hostile review of ff8cdda2), RED on ff8cdda2 (`.team/review4/r4_run2.log`):
`review4_a_sibling_devices_none_never_drops_the_honest_point` ("the honest member's phone
answering none 10 ms after its desktop named X made the newest thief checkpoint the pick"),
`review4_puppet_records_never_hold_an_honest_record_unchecked_past_a_tick` (first checked
on tick 63, about 126 s), `review4_one_tick_of_record_checks_stays_near_one_fold` (64
one-op records folded in one tick: 1,771 ms against 195 ms for one full record),
`review4_puppets_never_take_every_ask_slot` and
`review4_puppet_devices_never_fill_the_book_against_a_late_honest_member` (the late honest
answer was refused). Green with the fix round, plus
`review4_a_sibling_naming_a_newer_point_never_moves_the_charge_off_the_oldest`,
`review4_a_never_checked_record_keeps_the_restore_waiting`,
`review4_an_identity_keeps_its_three_newest_answers`,
`review4_an_undated_fold_ranks_oldest_in_the_charge`,
`review4_ground_puppet_ids_never_take_every_ask_slot`,
`equal_names_rank_by_the_lists_salt_never_by_id`; the ask-slot residual is pinned by
`review4_residual_puppets_named_by_more_sources_take_every_ask_slot` (the reviewer's
scenario, which the salt does not change).

Review 5 (hostile review of c18351a1), RED on c18351a1 (`.team/review5/r5_run1.log`):
`review5_puppets_reanswering_with_fresh_records_hold_the_restore_forever` (two puppets
re-answering one ask with a fresh record every tick kept the restore waiting on all 200
ticks, 400 s past the wait) and `review5_three_later_nones_evict_the_identitys_naming_answer`
(three later "none" answers of one identity evicted its naming answer and dropped X).
Green with the fix, plus `review5_a_reanswer_to_the_same_ask_is_dropped`,
`review5_a_record_answered_past_the_wait_never_holds_it`,
`review5_an_unchecked_record_past_the_bound_counts_for_nothing` and
`review5_a_none_never_takes_a_naming_answers_place`.
