# HOL-SEC-207: A member could re-admit someone who left, on a spare ask from before their second leave

```
ID:          HOL-SEC-207                 Status: Fixed in 0.14.1
                                          0.15 update: track a15-kick (local, not
                                          released); the kick residual stays open
Severity:    Low                         (Impact L: a former member is listed as a member
                                          again against their will, so members' fan-out
                                          reaches their devices until someone removes them;
                                          Exploitability L: needs a malicious member, a
                                          joiner whose clock ran ahead of the wall and a
                                          spare re-ask of an earlier rejoin)
Category:    Authorization / Write gate bypass
Component:   rust/hollow_core/src/crdt/server_state.rs (admission_allowed),
             rust/hollow_core/src/crdt/operations.rs (JoinAsk)
Boundary:    TB-2 (other members of a server)
Traces to:   CLAUDE.md "MemberAdded carries the joiner's OWN master-signed JoinAsk ...
             each ask admits once"; wiki security_write_gates §55c; R-CR-16
Attacker:    a member of the server with a modified client
Found:       2026-11-16 (track t15-verify-probe, the w2-d follow-up "sign follows_leave
             into JoinAsk")
Affected:    0.14.0
Fix commit:  not committed (t15-verify-probe worktree)
Disclosure:  with the next release's notes
```

## Description

Since w2-d, a rejoin's ask is stamped just past the joiner's own last leave, which can sit
ahead of the wall clock when a co-member's clock carried the joiner's HLC forward. The
live gate (the swarm `ServerJoinRequest` arm) counts that stamp only when the request's
sealed `follows_leave` names the leave that ended the last membership; otherwise it counts
the frame's seal. The fold had no such rule: `members::opens` only asks that the ask be
newer than the last leave, and the leave it named was not signed into the ask. A spare
re-ask from an earlier rejoin, stamped past a second leave made inside the same clock
lead, therefore re-opened a membership in the fold whenever a member authored a
`MemberAdded` with it, although no honest member's live gate would.


## Fix

A rejoin's ask whose stamp leads the joiner's own wall clock signs what it follows
(`JoinAsk.follows`: the named leave and `made`, the joiner's wall clock at signing;
`hollow-join-ask3`). Every other ask, a first join's and a rejoin's with no clock lead
(`at <= made`), signs the exact 0.14.0 `hollow-join-ask2`/`ask1` bytes: the old rule
(`members::opens`, the ask newer than the joiner's last leave) already judges an ask
stamped no later than it was signed, and a 0.14.0 replica reads it whole and counts the
joiner. `admission_allowed` refuses an admission whose ask names a leave older than the
leave or removal that closed the joiner's last span before the admission
(`members::closer_before`), unless `made` is past it; the check runs only when `follows`
is present. The signature covers the head, so an ask3 cannot be stripped to an ask2 or
moved to another leave; an ask never carries both signatures (a 0.14.0 `read_op` would
still keep it unread, and a strip would re-open the hole). The joiner signs it at the
first ask, every re-ask and a restored parked row. The actor of the named leave must be a
peer id at signer and verifier (HOL-SEC-143).

## Test

`a_spare_reask_folds_out_after_a_second_leave` (failed with the fold check removed),
`a_spare_reask_folds_out_whichever_arrives_first`, `a_spare_reask_folds_out_on_a_checkpoint_base`,
`a_spare_reask_folds_out_after_a_leave_in_the_admissions_millisecond`,
`a_rejoin_ask_binds_the_leave_it_follows`, `a_rejoin_ask_names_a_leave_by_a_peer_id`,
`a_rejoin_ask_payload_is_pinned`, `a_rejoin_without_a_clock_lead_signs_the_0140_ask`,
`t15_asking_again_signs_the_leave_the_join_follows`; harness
`t15_a_member_readmits_no_leaver_on_a_spare_ask` (failed with the fold check removed; its
control admits on an ask signed after the second leave) and
`t15_a_rejoin_without_a_clock_lead_signs_the_0140_ask` (the harness runs one build: the
0.14.0 replica is modelled by the ask's bytes, `JoinAsk::reads_as_0140`, which re-reads
them through 0.14.0's `JoinAsk` shape and payload). Mutation passes: 11 of 12, then 8 of 8
after the compatibility fix (a signer that always signs ask3, one that never does, the
`at > made` boundary, the fold check off, `made` and the closer's boundaries, the first
ask and a re-ask naming nothing); the one survivor is the restored-row signer named under
Residual risk.

## Residual risk

As of 0.14.1; the 0.15 update below keeps the first three open (the second on purpose)
and closes the fourth.

- Only asks that carry `follows` are judged by it: rejoin asks an updated client signed
  with a clock lead. Ask2 spares that 0.14.0 joiners already signed, and every ask with
  no lead, stay under the 0.14.0 rule. For a rejoin with no lead that rule holds: a later
  leave of ours is stamped past the moment the ask was signed, so the ask is not newer
  than it. The gap left is clock skew between two devices of one identity (a sibling
  whose clock runs behind leaves with a stamp below the ask's), the bound the live gate
  already accepts.
- Kicks are covered only for asks carrying `follows`. `members::derive` sets no last leave
  on a removal, so a spare of a FIRST join's ask (or of any ask without `follows`) made
  before a kick still opens a span when a member authors the admission (reviewer test
  `review207_a_first_join_spare_after_a_kick`). Making `opens` count a removal forks from
  0.14.x replicas, so it was planned for 0.15 (Vitalii, 2026-11-16) and then deferred to
  the first release that drops 0.14.x interop (below).
- Mixed with 0.14.0 members: a rejoin made inside a clock lead signs ask3, which a 0.14.0
  member refuses live and keeps unread in the fold until it updates, so it never counts
  the joiner or takes its MLS leaf. This lasts only while the lead does (at most
  `MAX_DRIFT_MS`): a re-ask once the wall clock has passed the stamp signs ask2.
- A rejoin pending across a restart re-signs its ask from the leave book. No test reached
  that path, and a mutant naming no leave there survived.

## Update: 0.15 (track a15-kick, local, not released)

The kick residual stays OPEN (Low, as in 0.14.1). A fold in which a removal sets a floor
for the next ask, as a leave does, was built and works, but 0.15 must interoperate with
0.14.x clients on shared servers, and 0.14.x replicas fold an ask made before a kick as
newer than nothing. With different folds, an admission on such an ask (a member that had
not heard the kick answering a pending spare, or one doing it on purpose) would count the
joiner on 0.14.x replicas only: CRDT catch-up would re-send the refused op on every round,
and the server's MLS group would wedge (0.15 replicas hold a commit adding a leaf whose
master they do not count, 0.14.x replicas hold any commit removing it, and neither side
can take the other's Welcome). So 0.15 folds a removal exactly as 0.14.x does (it closes
the span and sets no floor), pinned by `a_pre_kick_spare_admission_counts_as_on_a_0140_replica`
and `a_rejoin_after_a_kick_without_a_clock_lead_counts_on_a_0140_replica`. The floor ships
with the first release that drops 0.14.x interop; its tests are kept, ignored with that
reason (`a_removal_closes_like_a_leave`, `a_held_span_opened_before_its_kick_folds_back_unchanged`,
`a_first_join_spare_folds_out_after_a_kick`, `a_first_join_spare_folds_out_after_a_kick_on_a_checkpoint_base`,
`a_014_era_readmission_on_a_pre_kick_ask_folds_out_after_the_upgrade`, harness
`a15_kick_a_member_readmits_no_kicked_member_on_a_spare_ask`,
`a_spare_of_a_kicked_rejoin_folds_out_after_a_second_kick`). For the same reason a signed
ask names only our identity's own leave (its clock's actor is our master), never a kick:
an ask3 naming a kick would be kept unread by a 0.14.0 replica. A rejoin after a kick is
the 0.14.0 ask, stamped past the kick (`a_kicked_rejoin_with_a_lead_reads_on_0140`).

When 0.14.x interop ends: set the floor on a removal in `members::derive` (with the
exemption for spans whose opening has no author), let `JoinAsk::sign_rejoin` name a kick
again (drop its own-leave filter), un-ignore the tests above, and flip the two interop
pins (`a_pre_kick_spare_admission_counts_as_on_a_0140_replica`,
`a_rejoin_after_a_kick_without_a_clock_lead_counts_on_a_0140_replica`).

What 0.15 does close:

- A kicked member's rejoin behind the kicker's clock. The kicked device notes the removal
  in its leave book when it tears the server down (`LeaveBook::note_removed` via
  `note_torn_down`, on the apply, sync reconcile and eviction teardown paths; the last
  covers a removal heard over MLS, a resync page and a view that stops counting our
  admission), naming this device as the one that heard it. Its next ask is stamped past
  the kick and its sealed request names the kick (`follows_leave`), so the live gate counts
  its stamp and a remover's clock running ahead no longer refuses the rejoin.
- A membership from before the kick answering the rejoin. The mark keeps the removal op
  itself (at most 64 KiB, the newest one), which a join folds in beside our own leave
  (`LeaveBook::closing_ops`): a member that never heard the kick answers no rejoin with
  the membership the kick ended, and the book keeps the kick until a real admission lands.
  A join a sibling announced ends only when the closer is our identity's own leave; a
  removal says nothing of a rejoin the sibling made after it, so that join waits on
  (`a15_kick_a_kick_ends_no_join_a_sibling_announced`). The kept ops of the whole book
  weigh at most 1 MiB; past it the oldest lose their op and keep their clock
  (`the_kept_kicks_fit_the_books_budget`).
- The restart residual: a restored parked row signs from the same book, now tested.

The rejoin's ask is signed as in 0.14.1: it names our own leave (ask3) only when its stamp
leads the joiner's wall clock, else it is the exact 0.14.0 ask2 or ask1, which 0.14.0 and
0.14.1 replicas read whole and count. An always-ask3 rejoin (which a 0.14.0 replica never
counts) was built and reverted.

Tests: units `a_rejoin_without_a_clock_lead_signs_the_0140_ask` (now with a kick),
`a_rejoin_after_a_kick_without_a_clock_lead_counts_on_a_0140_replica` (re-reads the ask
through 0.14.0's `JoinAsk` and folds it with v0.14.0-beta's `derive`, `members::spans_0140`),
`a_pre_kick_spare_admission_counts_as_on_a_0140_replica`,
`a_kicked_members_rejoin_opens_behind_the_removers_clock`, `a_banned_member_stays_out_on_any_ask`,
`a_new_ask_names_the_removal_that_ended_our_membership`, `a_kick_is_kept_for_a_join_to_fold_in`,
`a_teardown_notes_the_kick_and_this_device`; harness
`a15_kick_a_kicked_member_rejoins_behind_the_kickers_clock`,
`a15_kick_a_member_kicked_while_away_rejoins_behind_the_kickers_clock`,
`a15_kick_a_rejoin_restored_after_a_restart_names_its_kick`,
`a15_kick_a_kick_heard_over_mls_is_noted_for_the_rejoin`,
`a15_kick_a_membership_from_before_the_kick_answers_no_rejoin`,
`t15_a_rejoin_without_a_clock_lead_signs_the_0140_ask`.

Residual risk (0.15): the first three items above, unchanged. For the first, a spare
reopens a membership after a later leave only when that leave is stamped at or below the
spare, that is when a sibling of the joiner leaves from a clock running behind the one that
stamped the ask; a later leave by the device that signed the ask never does, since it is
stamped past that device's wall clock and the ask at or before it. A kick sets no floor, so
any spare newer than the ask that last admitted the member may reopen after a kick when a
member authors the admission (the second item).
