# HOL-SEC-264: Unbans needed no ban, pre-bans had no limit, and member records grew with every identity admitted

```
ID:          HOL-SEC-264
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability M: 264a needs
                         KICK_MEMBERS, 264b any member, with identities that are free to
                         make and an invite link)
Category:    Resource exhaustion / Denial of service
Component:   rust/hollow_core/src/crdt/server_state.rs (op_allowed MemberBanned /
             MemberUnbanned arms, preban_fits, AdmissionRefusal,
             admission_refusal / admission_refusal_answering / admission_refusal_with,
             fresh_in_window, fresh_member_pace, admission_probe), crdt/limits.rs
             (PREBANS_PER_AUTHOR, MAX_SPANS_PER_IDENTITY, DEFAULT_FRESH_MEMBER_PACE,
             FRESH_MEMBER_PACE_RANGE, PACE_WINDOW_MS, BACKDATE_MS, FOLD_PACE,
             PACE_FROM_MS, JOIN_WAIT_*, join_wait_ms), node/join_verdict.rs (verdict,
             Verdict::Wait, REJOIN_LIMIT, staff, owner_notice_due), node/swarm.rs
             (ServerJoinRequest arm: the Wait answer, the join stash, the base witness
             before authoring an admission), node/types.rs (PendingJoin next_ask_at,
             wait_step, live_reask, waits_to_ask, start_wait, clear_wait),
             node/sync_handler.rs (ask_waiting_joins_again, handle_check_pending_join_timeout,
             send_pending_request, handle_retry_pending_join, handle_join_lock_chain,
             handle_join_refused, reask_join, handle_leave_server),
             storage/messages.rs (pending join columns), lib/src/core/models/
             pending_join_info.dart and providers/owner_notice_provider.dart
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-28, R-CR-29, R-CR-20, R-CR-19
Attacker:    264a: a member whose role holds KICK_MEMBERS; 264b: any member who admits
             identities it controls, or anyone holding an invite link
Found:       2026-11-23 (session B, while designing the HOL-SEC-260 fix)
Affected:    every release through 0.14.4
Fix commit:  da0efdda, b2c01039, 3834d985, a9946ac5 and follow-ups (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

**264a.** `MemberUnbanned` passed for a target with no ban register (the authority check
read an absent register as liftable), and its apply minted a register under any string. A
ban could name any string too, and bans of identities that never joined had no limit, so a
moderator could fill the state with ban registers.

**264b.** A server keeps a record for every identity it ever admitted: its membership
spans and the events that made them. These records are the membership tombstones, the
backfill gate for a departed member's posts and an input to standing, so they cannot
simply be dropped. Nothing bounded how many spans one identity's record held, nor how many
brand-new identities a server took in, and identities are free. Any member could admit
puppets it made, or join and leave over and over, and grow every replica's state and every
owner checkpoint past the 16 MiB cap, with the consequences described in HOL-SEC-260.

## Fix

**264a.**
- An unban needs a ban in force on that raw id and a target of peer-id shape.
- A ban names a target of peer-id shape (HOL-SEC-266). A ban of an identity with no record
  is a pre-ban: each staff author holds at most 64 pre-bans in force
  (`PREBANS_PER_AUTHOR`, counted from the register's writer) and all staff together 2,048
  (`MAX_STAFF_PREBANS`), the owner any number. An unban
  frees its author's room; a lifted register stays as the tombstone that keeps an older ban
  from returning. Judged at the op's point in the fold.

**264b.** Vitalik's decision: no lifetime member cap in 0.15; bound each record, pace
brand-new identities, and leave the eviction of departed members to a later release.
- **Per record.** At most 32 spans per identity (`MAX_SPANS_PER_IDENTITY`), and per span the
  event rules of HOL-SEC-265; an admission name at most 64 bytes (HOL-SEC-261).
- **The pace.** At most `fresh_member_pace` brand-new identities (no record at the
  admission's point) per 24 hours of fold clock, counted from the first span of each
  record, for every admitter including the owner. Default 500 (the MLS live cap is 512, so
  more brand-new identities in a day than the whole live membership is churn rather than
  growth); the owner sets it with the owner-only setting `fresh_member_pace`, 1 to 5,000.
  Only admissions dated from `PACE_FROM_MS` (the 0.15 release) count or are judged, so no
  fold re-judges an earlier burst. A rejoin, a member from before records and a sibling
  device are never charged. A fresh admission dated more than 72 hours before the held base
  is refused (the backdating clause), and an answerer witnesses the base's clock before it
  authors, so it never stamps an admission below it.
- **One ordered list.** `ServerState::admission_refusal` tries the admission rules in one
  order: the ask's signature, the name bound, ban, an admission dated before its own ask,
  the record rules (HOL-SEC-265), the joiner's withdrawal (HOL-SEC-271), HOL-SEC-207, a reset invite link, the early accept of a
  span already open, private, member cap, Twitch and owner verify, then the span cap, the
  backdating clause and the pace last.
- **Answer-side in 0.15.** A 0.14.x answerer admits past the pace and the span cap, and
  with them in the fold, 0.15 members held its MLS add of that leaf for good and the group
  split (the harness gate `sec264_a_014_admission_over_the_pace_forks_no_group` failed so;
  it passes with the rules at the answer).
  So the fold leaves the span cap, the backdating clause and the pace dormant
  (`limits::FOLD_PACE` = false) until a later release turns them on, and the
  member answering a join judges them on the same list (`admission_refusal_answering`, on
  a probe admission at the clock it would author).
- **The span cap at the answer.** Past 32 spans a member whose role is below moderator
  refuses with `rejoin_limit` and does not settle the ask: it records no resolution and
  writes none into the join ring (`send_join_rejection` publishes one only for a refusal
  that settles), so a moderator or the owner reading the parked copy still answers it. The
  app tells the joiner that a moderator or the owner can still let them in. A moderator,
  admin or owner answering admits.
- **The silent wait.** Over the pace the verdict is `Wait`, tried last, after a reset link,
  a paused key (`Later`), a ban and a withdrawal. The member sends nothing: no reply, no
  ring resolution, no resolution entry, and the ask keeps nothing on its disk or in RAM (no
  roster, no card, no stash entry); the joiner's own next ask brings them again. A
  withdrawal the member noted outranks the wait: the ask is refused (`join_withdrawn`) and
  resolved, but no `JoinWithdrawn` op is written, since over the pace the admission would
  have cost nothing.
- **The joiner's wait.** A join whose live window ends unanswered parks (its ring copy
  stays, re-deposited as before) and starts a wait persisted in the pending join row
  (`next_ask_at`, `wait_step`, an additive migration): full jitter up to 15, 30, 60, 120,
  240 minutes, then 6 hours. Every live ask path checks `PendingJoin::waits_to_ask`
  (a reconnect, a peer arriving, a retry, the first lock read), so a restart or reconnect
  inside the wait asks nothing. When the wait ends, the batch tick re-signs the ask and its
  withdrawal for a new nonce, reads the join lock first and sends the ask live once, with
  no ring copy and without spending the stale-door re-ask. Any real answer (a refusal, an
  answer from an older door) clears the wait. A give-up withdraws at once whatever the wait,
  a leaving row never waits and its owed ask still goes, and a sibling's announce and a
  re-entry never wait.
- **The owner's notice.** An owner device whose verdict is `Wait` emits
  `NetworkEvent::JoinsWaiting` at most once a day per server; a member's `Wait` emits
  nothing. The app keeps one owner notice per server, joins waiting before a checkpoint
  that does not fit (HOL-SEC-260), shows it on the server's Access page with a dot on the
  way there, and drops it 31 hours after the node last said it: the node says it again
  within that while its reason holds.
- **Past the span cap, staff answer.** A member below moderator whose verdict meets the
  span cap steps aside (`Verdict::StaffsCall`, as for an owner-verified server) when a
  moderator, an admin or the owner is online, so the joiner's retry inside the serve
  window reaches them past the coordinator gate; with none online it answers
  `rejoin_limit` and leaves the ask open for staff to read in the ring.

## Interop with 0.14.x

- 264a: an unban with no ban, a malformed ban target and an author's 65th pre-ban in force
  are kept on 0.14.x replicas (0.14.4 included). The pre-ban difference is the one case where
  0.15 is looser: an identity a moderator pre-banned past its 64th is banned only on 0.14.x
  replicas, and still needs a member to admit it with its own signed ask.
- 264b: a 0.14.x answerer admits past the pace and the span cap, and since the fold does not
  judge them in 0.15, every replica keeps its admission and the MLS group stays one. A
  0.14.x joiner over the pace hears nothing and stays parked, as when nobody is online.
  0.14.0 to 0.14.3 members do not know withdrawals (HOL-SEC-271), so an over-pace ask
  withdrawn while no 0.15 member held the note may still be admitted by one of them reading
  the ring first.

## Residuals

- In 0.15 the pace and the span cap are judged only by the member answering: a modified
  client, or a 0.14.x one, can admit puppets past them. The fold takes them over in a
  later release.
- Records have no count bound in 0.15: a campaign at the full pace still grows the state,
  only slower; the owner can lower the pace, and a later release evicts departed members.
- One member or invite holder can fill the day's pace every day and keep honest newcomers
  waiting; the owner's notice says to raise the limit, reset the invite link or remove the
  admitter.
- Two members answering at the window's edge, neither yet holding the other's admission,
  both admit, and every replica keeps both: the day overshoots the pace by the race, and no
  joiner is stranded. The fold takes the pace over in a later release.
- A parked join whose members never read its ring copy waits up to 6 hours after a member
  comes online, since the joiner's live asks wait.
- The backdating room is the time since the owner's last cadence checkpoint minus 72 hours.
- Lifted pre-ban registers stay until a later release compacts them, so one moderator's ban and unban
  churn grows them.
- A rejoiner past the span cap whose live ask meets no staff online waits for a staff
  member's next ring catch-up.

## Tests

264a: `crdt::channel_cap_tests::an_unban_names_a_ban`,
`prebans_are_a_share_per_staff_author_and_the_owner_always_prebans`;
`crdt::member_bounds_tests::sanction_targets_pass_the_peer_id_shape`.
264b: `crdt::pace_tests`: `fresh_identities_per_window_are_charged_and_the_window_frees`,
`the_fold_leaves_the_pace_and_the_span_cap_to_the_answerer`, `a_rejoin_is_not_charged`,
`admissions_before_the_rule_are_not_charged`, `one_identity_keeps_at_most_32_spans`,
`a_backdated_fresh_admission_before_the_base_window_is_refused`,
`a_fresh_admission_is_never_stamped_below_the_held_base`,
`the_owner_sets_the_pace_within_its_bounds`, `a_paced_ask_waits_and_keeps_nothing`,
`invite_reset_outranks_the_pace_at_the_answerer`, `a_withdrawn_ask_is_refused_before_the_pace`,
`a_014_answerer_never_waits`, `past_the_span_cap_only_staff_admit`;
`node::sync_handler::sec264_wait_tests::a_refusal_that_leaves_the_ask_open_writes_no_ring_resolution`;
`node::sync_handler::sec264_wait_tests`: `the_wait_doubles_from_15_minutes_to_6_hours_with_full_jitter`,
`a_reconnect_during_the_wait_sends_no_ask`, `the_wait_survives_a_restart`,
`a_waiting_join_reasks_through_the_lock_without_a_ring_deposit` (the withdrawal re-signed
for the new nonce, a second wait under the same lock),
`a_give_up_while_waiting_withdraws_at_once_and_a_leaving_row_never_waits`,
`a_real_answer_clears_the_wait`; `node::join_verdict::notice_tests::an_owner_notice_shows_once_a_day_per_server_and_kind`;
`crdt::pace_tests::past_the_span_cap_a_member_steps_aside_for_staff_online`;
`node::join_verdict::wait_tests::a_wait_keeps_nothing_and_a_banned_asker_never_waits`;
harness `sec264_a_014_admission_over_the_pace_forks_no_group`,
`sec264_only_the_owner_hears_that_joins_wait_once_a_day`,
`sec264_a_joiner_that_gives_up_while_waiting_is_never_admitted`,
`sec264_a_member_answering_with_a_wait_raises_no_notice`,
`sec264_a_waiting_ask_with_a_noted_withdrawal_is_refused_and_resolved_but_not_recorded`
(a moderator answers, so only the Wait arm keeps it from recording),
`sec264_a_restarted_joiner_keeps_its_wait`,
`rev260_a_waiting_joiner_is_admitted_when_the_window_frees` (the queue's liveness); Flutter
`test/pending_join_test.dart` (the rejoin limit names who can still let you in),
`test/owner_notice_life_test.dart`, `test/widget/owner_notice_access_test.dart`,
`test/widget/owner_notice_dot_test.dart`.
Also: `crdt::pace_tests::{the_answer_order_is_reset_later_ban_withdrawn_then_the_pace,
a_paused_key_is_later_never_wait}`; added after release review,
`crdt::pace_tests::an_owner_reentry_and_a_rejoin_are_never_charged`, harness
`a_wait_with_no_note_sends_nothing`,
`sec264_a_hidden_or_returning_member_sends_no_wait_answer`,
`sec264_over_pace_asks_leave_no_card_or_roster_on_members`,
`sec264_queued_joiners_spread_their_reasks`, `sec264_a_014_joiner_over_the_pace_stays_parked`,
`sec264_two_answerers_at_the_window_edge_admit_both_and_strand_neither`.
