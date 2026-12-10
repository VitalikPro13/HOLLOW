# HOL-SEC-266: Kick, ban and mute targets took any string

```
ID:          HOL-SEC-266
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability L: needs KICK_MEMBERS)
Category:    Resource exhaustion / Input validation
Component:   rust/hollow_core/src/crdt/mod.rs (peer_id_shape, moved from
             node/witness.rs, which re-exports it), crdt/server_state.rs (the
             MemberRemoved, MemberBanned, MemberMuted, MemberUnmuted and
             MemberUnbanned arms of op_allowed, has_record, withdrawal_allowed)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-31, R-CR-20
Attacker:    a member whose role holds KICK_MEMBERS
Found:       2026-11-23 (the HOL-SEC-260 design review)
Affected:    every release through 0.14.4
Fix commit:  53897788 (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

A kick, ban, mute, unmute or unban named its target as a plain string. Any string up to
the 1 MiB op bound passed, a kick or a mute needed no record of the target, and an unmute
needed no mute, so each op could leave a register or an event under a made-up key in every
replica and every owner checkpoint.

## Fix

- Every target of a kick, ban, mute, unmute or unban passes `peer_id_shape` (the relay's
  rule, now a crdt helper).
- A kick or a mute names an identity with a record, a current member or a departed one
  (concurrent kicks of a member who just left stay legal; HOL-SEC-265's one-closer rule then
  refuses the second).
- An unmute needs a mute in force, an unban a ban in force (HOL-SEC-264), each on the raw id
  as stored.
- A ban of an identity with no record is a pre-ban, bounded per staff author (HOL-SEC-264).
- Mutes stay through a leave and rejoin, so a muted member cannot drop the mute by leaving.
- The record rule sits in the `op_allowed` arms, never in `kick_allowed`: a join
  withdrawal (HOL-SEC-271) judges joiners that have no record yet through `kick_allowed`,
  and `withdrawal_allowed` uses the same shape helper. No new clause reads the local
  resolver.

## Interop with 0.14.x

A 0.14.x replica (0.14.4 included) keeps registers and events for malformed targets, kicks
and mutes of ids with no record, and unmutes or unbans with nothing to lift. They name no
identity, so no authority decision differs.

## Residuals

None.

## Tests

`crdt::member_bounds_tests`: `sanction_targets_pass_the_peer_id_shape`,
`a_kick_or_mute_names_a_recorded_peer_id`, `an_unmute_names_a_mute`,
`a_mute_survives_a_leave_and_rejoin`, `a_withdrawal_of_a_recordless_joiner_still_folds_after_266`;
`crdt::channel_cap_tests::an_unban_names_a_ban`;
`crdt::table_014_tests::a_014_style_fold_and_ours_differ_only_where_the_table_says`.
