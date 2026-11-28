# HOL-SEC-271: a join ask its joiner gave up was still admitted from the join ring

```
ID:          HOL-SEC-271                 Status: Fixed in 0.15 (embargoed until release)
Severity:    Low                         (Impact L: members count a person who left
                                          before being let in, list them, and send server
                                          traffic to their devices until a kick or the
                                          departed-member eviction; Exploitability L: it
                                          happens on its own when a parked join is given up)
Category:    Access control
Component:   rust/hollow_core/src/crdt/{operations,server_state,dominance}.rs (JoinWithdrawal,
             JoinWithdrawn, withdrawal_allowed, Stamps::withdraw),
             rust/hollow_core/src/node/{join_withdrawals,sync_handler,swarm,join_lane,
             join_hold}.rs
Boundary:    TB-2 (peer <-> peer), TB-1 (the relay's join ring)
Traces to:   R-CR-20, R-CR-19, C-15
Attacker:    none needed (a stranger with an invite link for the fix's own bounds)
Found:       2026-11-27 (residual of the leave-while-pending fix, b5effce59)
Affected:    every client with parked joins (0.12 on), through 0.14.3
Fix commit:  pending (local branch security/hol-sec-271-join-withdrawal)
Disclosure:  with the release that ships it
```

## Description

A join ask made while no member is online is parked in the relay's `~join` ring, where
it stays for the ring's lifetime. When the person gave that join up, by leaving the
server while the join was pending or by discarding the pending tile, nothing told the
members. The ring copy could not be recalled, so the first member to come back read it
and admitted the ask. The person was no longer in the server's room and held no pending
join, so it never took the answer, but every member counted it from then on: it showed
in the member list, friends' shared-server lists named the server, and members fanned
server traffic to its devices until someone kicked it or the departed-member eviction
removed it.

## Fix

A Leave or Discard of a pending join that made an ask of its own now sends, once, the
joiner's own withdrawal: signed by its master key in its own domain
(`hollow-join-withdraw1`, over the server, the ask's stamp and the invite key), sealed to
the door and invite key exactly like the ask, into the `~join` ring and live. A member
notes a withdrawal the moment it reads one and never holds it with the asks, so the
hold's per-server cap never costs a withdrawal. A parked ask waits for its ring's replay
to end, at most 60 s for a relay that never marks the end, so the withdrawal later in
that ring is read before the ask is judged; live asks keep HOL-SEC-121's 10 s wait.

A member never writes anything when it hears a withdrawal. It keeps a verified one, from
a sender nobody revoked, in a bounded RAM table (512 notes, 4 per joiner, a day each;
past the bound the server holding the most gives way). When an ask of that joiner at or
before the withdrawn one reaches it, and every other admission gate would let the ask
in, the member refuses it (`join_withdrawn`, with a resolution into the ring), counting
the note only when its sender is a non-revoked device the ask's own carried roster
lists, or, for an ask that carries no roster, the very device that sealed the ask. A member who may kick the joiner also records the withdrawal as a `JoinWithdrawn`
op. So a withdrawal costs a member no op unless it meets an ask that would have cost an
admission.

In the fold, a `JoinWithdrawn` op counts only from an author who may kick the joiner at
the op's point, names no ask past the op's own clock, and verifies for that joiner and
server while the joiner is out. From its point no admission on a covered ask opens; one
folded before it stands, and a newer ask is never spent. Because the author picks the
op's point, the record can do no more than a kick the same author could backdate there.
At most 8 withdrawals per joiner and 1024 in all are kept, past which the recorder
holding the most gives up its oldest. Checkpoints carry them. A 0.14 member cannot read a
withdrawal; it skips the parked ask when it reads a newer member's refusal resolution
first, and an admission it makes stands wherever it folds before a record.

The hostile review of the first version found that it wrote an op for every withdrawal
heard (minted identities grew every member's log without bound), that any member's
record counted at a point of its choosing (a backdated one voided a standing admission
and what that member later did), that `at` could sit up to the clock drift past the
op's clock, and that one expiry path sealed the withdrawal under an empty sender. All
four are fixed above. The second review found that withdrawals counted against the
hold's 200-ask cap with the asks, so a full hold dropped a withdrawal and kept the ask it
spends; that the 10 s hold released a parked ask before a slow ring replay reached its
withdrawal; and that a roster-less ask fell back to the resolver, which never places a
stranger's device. All three are fixed above.

## Residuals

- A 0.14 member that reads the ring before any 0.15 member admits still admits the ask;
  its admission stands wherever it folds before a record and is void where a record
  folds first. With only 0.14 members back, the ask admits as before.
- A withdrawal is recorded only where a member with kick rights meets the ask. Where none
  ever does, the live refusals hold, but the fold has no record for a later 0.14
  admission to meet.
- A member with kick rights can backdate a record to void an admission and what that
  span authored, as a backdated kick can.
- A joiner whose clock runs ahead of the member's gets the live refusal only; one whose
  clock stepped back can stamp a new ask at or below its own withdrawal, which is then
  refused.
- A flood of notes past the bound through one server's door can push out an honest note
  there, including between the withdrawal and the ring's end. Notes are lost on restart
  (the ring copy is read again on return).
- A ring replay slower than 60 s, or a relay that never marks its end, judges a parked
  ask then, before a withdrawal not yet read.
- A roster-less ask from a stranger is attributed to its sending device, so its
  master-signed withdrawal never matches it; such an ask cannot be admitted either (its
  own signed ask names the master), so nothing stands on it.
- The relay sees one more sealed join box from the joiner.

## Test

Units `authz_a_join_withdrawal_stands_only_for_its_own_signer`,
`a_withdrawn_ask_admits_nobody_after_the_withdrawal_in_any_order`,
`rev_a_backdated_record_voids_a_standing_admission_and_its_cascade`,
`rev_a_backdated_record_converges_across_checkpoint_and_log_replicas`,
`a_checkpoint_carries_the_withdrawals_it_folded`, `withdrawals_per_joiner_stay_bounded`,
`t7w_withdrawals_across_joiners_stay_bounded_and_a_flooding_recorder_pays`,
`a_withdrawn_ask_is_refused_and_settles`,
`a_parked_withdrawal_is_judged_before_the_asks_it_may_spend`,
`rev2_a_full_hold_drops_the_withdrawal_and_keeps_the_ask_it_spends`,
`rev2_a_slow_ring_replay_releases_a_parked_ask_before_its_withdrawal`,
`nothing_waits_past_the_hold`,
`t7w_a_withdrawal_counts_only_from_a_device_the_asks_roster_counts`,
`a_withdrawal_opens_only_under_the_invite_key_it_names`,
`t7w_a_note_spends_only_its_joiners_asks_up_to_its_own_from_a_bound_sender`,
`t7w_notes_stay_bounded_and_a_flood_pushes_out_its_own`,
`t7w_an_expired_leaving_join_withdraws_as_our_own_device`; harness
`rv2_a_leave_of_a_parked_join_leaves_no_member_at_the_owner`,
`t7w_a_discarded_parked_join_leaves_no_member_at_the_owner`,
`t7w_a_forged_withdrawal_spends_no_ask`,
`t7w_a_withdrawal_after_the_admission_changes_nothing`,
`t7w_a_replayed_withdrawal_never_spends_a_newer_ask`,
`t7w_an_old_members_admission_of_a_withdrawn_ask_counts_nowhere_the_withdrawal_is_held`,
`t7w_a_server_that_admits_nobody_records_no_withdrawal`,
`t7w_a_member_without_kick_rights_refuses_a_withdrawn_ask_and_records_nothing`,
`t7w_a_withdrawal_from_a_device_outside_the_joiners_roster_spends_no_ask`,
`t7w_a_rosterless_ask_counts_a_withdrawal_only_from_the_device_that_sealed_it`,
`parked_join_is_judged_when_the_relay_never_marks_the_rings_end`,
`rev_a_strangers_minted_withdrawals_grow_the_owners_log_without_bound`,
`t7w_a_leave_that_waits_withdraws_its_ask_and_still_reaches_the_owner`.
