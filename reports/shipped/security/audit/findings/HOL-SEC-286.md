# HOL-SEC-286: a member an owner's restore dropped guessed its own standing, and its Leave could strand its seat

```
ID:          HOL-SEC-286
Status:      Fixed in 0.15 (embargoed, unreleased)
Severity:    Low         (Impact L: a member the restore keeps is told it may no longer be a
                         member and its Leave drops the server with no op, so every other
                         member keeps its seat and leaf (a stranded seat, R-CR-19); a member
                         the restore drops cannot tell either; Exploitability L: needs an
                         owner recovery that steps a member's base back, which an honest
                         owner causes by losing the device that wrote the checkpoint)
Category:    Integrity of membership (device-proof recovery, DEVICE_PROOF_DESIGN 8.8)
Component:   rust/hollow_core/src/node/settled_out.rs (new), node/sync_handler.rs
             (own_listing, leaves_without_op, discard_drops_state), crdt/hold.rs
             (counts_on_own), node/swarm.rs (SettledOut and SettledAsk arms, LeaveServer,
             the desk tick, settle_lost_devices hooks, heard routes, lock reads),
             node/restore_flow.rs, node/olm_lane.rs (NoSession::Reach), node/age_gate.rs
             (relay_muted), api/crdt.rs (ServerFfi.restoring, me_can_post), Dart
             held_out_server.dart, server_recovery_notices.dart
Boundary:    TB-1 (an owner device's statement about our membership), TB-3 (relay routing)
Traces to:   R-CR-19, R-CR-35, DEVICE_PROOF_DESIGN 8.8
Attacker:    none for the fixed part (an honest owner's recovery); an owner device on its
             own settled line that signs a false notice is a stated residual
Found:       2026-12-07 (b/joinfix: the a16g floor test made honest; it had passed only
             because the kept device happened to write the checkpoint)
Affected:    every client since 0.14.4 (ae7ab08e, the held-out listing)
Fix commit:  6662df59 (track b/joinfix)
Disclosure:  private until the 0.15 release
```

## Description

Owner M has devices D1 and D2. D1 writes the server's checkpoint and then admits member
K. M's recovery drops D1 and keeps D2. At K, D1's checkpoint is no longer eligible, the
base steps back (8.8 item 1), and K's fold no longer counts K, while K's 8.8 hold keeps
K's seat. 0.14.4 listed the server held out ("You may no longer be a member") and a
Leave dropped it with no op. D2's settling then kept K: every other member still seated
K, so K's leave never reached anyone (R-CR-19's stranded seat).

During the hold, a member the settling will keep and a member it drops hold the same
local state. A settling never reaches the members it drops (HOL-SEC-234), and no clock
ends a hold, so the member cannot work out its own standing.

## Fix

The member stops guessing. While its hold is open and its fold does not count it on its
own, the server is listed RESTORING: no channels, members, invites or composer, and copy
that says it waits to learn whether it is still a member.

An owner device tells it the outcome in a new Olm-carried message, `SettledOut`, signed by
that device over `hollow-settled-out1` and binding the server, the member's master, the
settling's stamp id, the settled checkpoint, the device and a time. The settler sends it
right after its settling folds, one notice per device of each dropped member, 16 a
second, pinned to the server room so the relay buffers it for a device that is away. Any
owner device on screen, caught up and on its own settled line also answers the member's
`SettledAsk`. The ask carries the member's owner-signed admission, and the answerer
requires that a device its settling dropped proved it. Asks go 30 s after the hold opens or
the app starts, then the gap doubles to 6 h. A change of the owner's roster or a join-lock move
brings the next round within seconds, at most once per first gap. Answers are limited to one per asker and server per 10 min,
60 a minute and 1024 askers. The answerer reads its checkpoints for the settlings on
its line once per base, so no ask, whatever devices it names, makes it read them again.

The member judges a notice against its own hold. The server must be anchored. The signer
must be a device the server's roster view places under the owner, never a bare master.
Both signatures must verify, and every device that opened the hold must be the owner's,
named in the stamp and no longer counted by the member's held owner roster. An opener it
cannot name, one of another identity, or a roster it does not hold fails closed. A good notice is kept in a local row bound to
that hold, never on the server state, and lists the server held out. It never closes the
hold, so a later settling that keeps the member still lands. A member whose fold counts it
on its own ignores every notice, so a notice cannot evict anyone.

A Leave during the hold, by a member the hold keeps without its fold seating it, is
kept. The server is hidden at once and muted (no notifications,
push filters at "nothing" at the relay, no live content or files stored), and nothing is
sent. Once the fold counts the member, its one signed leave goes, also across a restart.
Once the hold ends without it, or a notice applies, the server just drops. An explicit join
cancels a kept leave. A member the hold's kept ops seat sends its signed leave at once,
which is right whichever way the settling goes.

When the owner and the member are hidden from each other by the door room, a carry with no
Olm session asks for keys through the pinned server room, at most once per device per
10 min. The owner keeps a way back only to a hidden former member that a settling of its own
dropped (not one it kicked or banned, and not one that left), and a member in question
keeps one only to the owner devices its held roster counts. Nobody else gains reach, and
the signed key exchange is unchanged.

### Residuals

- A member whose owner runs 0.14.x (it settles but never tells or answers) stays
  RESTORING until it leaves, and that leave never resolves: the server is hidden, nothing
  is sent, and the room join, door proving and one ask round per start and per 6 h stay.
- An owner device on its own settled line that signs a false notice makes a step-back
  member's Leave drop the server with nothing sent. If a later settling keeps that member, the others keep
  a ghost seat for someone who asked to leave. The notice closes no hold and moves no
  member its fold counts on its own.
- Between the members' settling and the notice reaching a dropped member that its kept
  ops still list as a member, that member's posts are refused by its peers.

## Test

Unit `settled_out::tests::{the_signed_bytes_are_pinned,
a_good_notice_is_accepted_and_every_rule_refuses_alone, an_opener_we_cannot_place_fails_closed,
a_row_marks_only_the_hold_it_was_judged_against, only_a_settled_owner_on_the_settlings_line_answers,
an_ask_never_rereads_our_checkpoints, the_answer_book_is_bounded, the_outbox_leaves_at_sixteen_a_second,
asks_back_off_to_a_ceiling, news_brings_the_next_ask_forward_once_per_first_gap,
a_lock_move_brings_the_next_ask_soon, the_way_back_is_kept_only_for_whom_the_hold_names,
review286_the_owner_keeps_no_way_back_to_a_member_it_banned}`,
`hold::tests::review286_a_part_a_member_admitted_by_a_members_lost_device_leaves_at_once`,
`message_ops::hs286_tests::a_kept_leave_server_takes_no_live_post`,
`fetch::tests::a_kept_leave_server_takes_no_pushed_post`,
`api::crdt::tests::a_notice_that_we_were_dropped_posts_nowhere`,
`olm_lane::tests::a_reach_carry_asks_for_keys_through_its_pinned_room_once_per_gap`,
`age_gate::tests::hs286_a_kept_leave_is_muted_at_the_relay_and_no_age_move`,
`api::crdt::tests::the_stored_list_marks_only_a_settled_drop_held_out`; harness
`a16g_a_member_past_the_floor_the_in_app_settling_keeps_is_never_listed_held_out` (made
honest: D1 writes the checkpoint; RED before the fix),
`a16g_a_member_a_settling_dropped_lists_its_server_held_out`,
`f5lr_a_member_a_settling_dropped_leaves_the_server_without_an_op`, and the `hs286_*`
block: `a_restoring_member_rejoins_the_server_room_at_start`,
`a_kept_member_goes_restoring_then_member`, `a_kept_member_sends_one_leave_once_counted`,
`a_dropped_member_online_gets_the_proactive_notice`,
`a_dropped_member_offline_learns_it_on_return`,
`a_dropped_kept_leave_resolves_by_ask_after_restart`, `a_hidden_owner_device_answers_nothing`,
`forged_wrong_signer_notices_change_nothing`, `a_strangers_ask_is_never_answered`,
`an_admittee_of_a_long_retired_owner_device_gets_no_answer`,
`a_leave_after_a_lying_notice_drops_at_once_and_sends_nothing`,
`a_lock_move_brings_the_next_ask_soon`, `a_repeated_owner_roster_does_not_speed_the_asks`; widget `test/widget/restoring_server_test.dart`,
`mobile_server_page_test` ("a server a restore holds us in opens to the wait, not
channels").
