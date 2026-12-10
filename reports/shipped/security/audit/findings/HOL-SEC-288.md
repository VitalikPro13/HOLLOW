# HOL-SEC-288: a witness count flood keeps the honest restore point out of the check, and the thief's line becomes the pick

```
ID:          HOL-SEC-288
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Medium      (Impact H: an owner's restore after a stolen device offers the
                         thief's checkpoint as the clear answer and does not list the honest
                         point at all, so restoring it keeps what the thief did after the
                         loss; Exploitability L: needs the stolen owner device, 16 or more
                         puppet identities the thief admitted as members and that answer
                         online, and honest members who are not the owner's contacts)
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
Fix commit:  pending (fix/015-sec234b follow-up)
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
  one content or record, the one its newest answer names. Its other devices add nothing, an
  answer naming nothing adds nothing, and a content or record stays held only while some
  identity is charged with it.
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
- Checking every point stays cheap: held contents are judged from their kept facts. Record
  checks (each folds up to 4,096 ops) run within 4,096 ops a tick, unchecked first, then the
  oldest. A check stands until our replica changes. The identities passed on for asks are
  the 129 smallest the checked contents name.
- Kept rows: each record now lives in its own row (`restore_witness_rec:{sid}:{id}`), written
  once like the content rows, size-checked before it is read and dropped when its ids do
  not recompute its id. Both scrubs clear the new prefix.

Residual: an honest point named by ONE member whose checkpoint is larger than 1 MiB can give
way to 63 puppet checkpoints padded to exactly its size. The thief needs 63 admitted puppets
and a server whose checkpoint is above 1 MiB, and a tie resolves for a point a contact or a
friend's entry names.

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
room, an identity counts once, its newest answer is its charge),
`a_held_content_is_checked_again_when_the_owner_changed`,
`a_content_our_replica_cannot_judge_yet_is_held_unchecked`,
`every_asked_identity_keeps_its_own_record_past_sixteen`,
`a_record_an_identitys_newer_answer_dropped_is_not_kept_after_a_restart`,
`a_contents_namers_note_a_listed_member`,
`record_checks_are_paced_and_kept_until_the_replica_changes`,
`the_named_identities_are_the_smallest_each_once`, `kept_rows_over_their_caps_keep_the_answers`
(record rows), the scrub tests; harness
`pr216_a_device_that_held_nothing_before_t_keeps_what_the_lost_device_did_before_t`.
