# HOL-SEC-261: Nicknames, Twitch names and admission names had no length bound

```
ID:          HOL-SEC-261
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability M: any member sets its
                         own nickname and Twitch name, and any member can admit
                         identities it holds with a long admission name)
Category:    Resource exhaustion / Denial of service
Component:   rust/hollow_core/src/crdt/server_state.rs (op_allowed NicknameChanged /
             TwitchUsernameChanged arm, name_fits, admission_refusal_with,
             retain_bounded), crdt/limits.rs (MAX_NICKNAME_CHARS,
             MAX_TWITCH_NAME_BYTES, MAX_ADMISSION_NAME_BYTES)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-25
Attacker:    any member of the server
Found:       2026-11-23 (session B, while designing the HOL-SEC-260 fix)
Affected:    every release through 0.14.4
Fix commit:  da0efdda (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

`NicknameChanged` and `TwitchUsernameChanged` may be set by any member for itself, and
`op_allowed` checked only who wrote them, never their length. `MemberAdded.display_name`,
which the state keeps as the name of the admission event in the member's record, had no
bound either. A member could therefore store values up to the 1 MiB op bound in every
replica and every owner checkpoint, and with identities it admits, push the state past the
16 MiB checkpoint cap, with the consequences described in HOL-SEC-260.

## Fix

- **Nickname**: 0 to 64 characters (`MAX_NICKNAME_CHARS`; the app writes at most 32, and an
  empty one clears it), no control character (Unicode Cc only, so emoji with joiners pass).
- **Twitch name**: at most 25 bytes (`MAX_TWITCH_NAME_BYTES`, Twitch's own limit), no control
  character. No charset rule: no app path writes this register, so its value shape is not
  pinned.
- **Admission name**: at most 64 bytes (`MAX_ADMISSION_NAME_BYTES`). The answerer writes the
  joiner's short id (11 characters, `join_verdict::admission_name`), so no honest admission
  meets it. It is not clipped: dominance compares the admission event whole, so a clipped
  copy would stop deciding the op that wrote it.
- Each is judged by `op_allowed` (the admission by `admission_refusal`) at the op's point in
  the fold, so every replica refuses the same op; a refused rename keeps the previous value.
- **Whole states.** A checkpoint base and a legacy state on load drop nickname and Twitch
  registers past their bound (`retain_bounded`); admission names already recorded stay as
  they are (never retroactive on membership).

## Interop with 0.14.x

A 0.14.x replica (0.14.4 included) shows an over-long nickname or Twitch name where 0.15
shows the previous value; the difference is cosmetic. An admission whose name passes 64
bytes makes its joiner a member only on 0.14.x replicas (narrower on 0.15); only a
hand-made op carries one.

## Residuals

None beyond HOL-SEC-260's: a legacy (32-hex) server judges these in arrival order until its
first owner checkpoint.

## Tests

`crdt::channel_cap_tests::a_member_cannot_set_a_nickname_past_64_chars_or_a_long_twitch_name`,
`crdt::pace_tests::an_admission_name_past_64_bytes_is_refused_in_the_fold`,
`crdt::settings_tests::a_whole_state_drops_what_no_op_could_write`,
`crdt::table_014_tests::a_014_style_fold_and_ours_differ_only_where_the_table_says`.
