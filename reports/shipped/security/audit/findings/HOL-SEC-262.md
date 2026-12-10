# HOL-SEC-262: Server settings took any key with any value

```
ID:          HOL-SEC-262
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Medium      (Impact M: the same checkpoint-cap consequences as HOL-SEC-260,
                         permanent for the server; Exploitability L: needs MANAGE_SERVER)
Category:    Resource exhaustion / Input validation
Component:   rust/hollow_core/src/crdt/limits.rs (SETTINGS, setting_bound,
             MAX_SERVER_NAME_CHARS, MAX_LAYOUT_ITEMS, MAX_UNKNOWN_SETTING_BYTES),
             crdt/server_state.rs (setting_allowed_for, the ServerRenamed and
             ChannelLayoutUpdated arms of op_allowed, layout_fits, retain_bounded)
Boundary:    TB-2 (peer to device)
Traces to:   R-CR-26
Attacker:    a member whose role holds MANAGE_SERVER
Found:       2026-11-23 (session B, while designing the HOL-SEC-260 fix)
Affected:    every release through 0.14.4
Fix commit:  c7cd07fd, 9abc2d69 (track e15-sec260)
Disclosure:  private until the 0.15 release
```

## Description

`setting_allowed_for` checked a handful of known keys and let every other key through
under MANAGE_SERVER, so an admin could write any number of setting keys, each with a value
up to the 1 MiB op bound. `ServerRenamed` took a name of any length, and
`ChannelLayoutUpdated` took any string as the layout. All of it rode every owner
checkpoint, with the consequences described in HOL-SEC-260.

## Fix

- **Allowlist.** A setting names a key on `limits::SETTINGS`, the 24 keys this build reads
  or writes (found by a sweep of the app's `updateServerSetting` callers, every Rust author
  and reader), each with a maximum value length set above every value its reader accepts.
  An unknown key, or a value past its key's bound, is refused at the op's point in the fold
  and the previous value stays. Format checks that existed (retention, home relay, voice
  text chat) stay where they were. The still icon (`server_avatar`) takes standard base64
  only, all its reader decodes, so its 256 KiB bound never doubles by escaping in a
  checkpoint. The new owner-only `fresh_member_pace` (HOL-SEC-264) is on
  the list, 1 to 5,000.
- **Server name**: 1 to 100 characters, no control character. A founding op naming any other founds the server unnamed: older builds never bounded the founding name, and refusing a founding op that cannot be re-signed would orphan the server.
- **Channel layout**: must parse, at most `MAX_LAYOUT_ITEMS` = 700 entries (the channel cap
  plus 200), a category name at most 100 characters, each channel entry a valid channel id.
- **Whole states.** A checkpoint base and a legacy state on load drop a listed setting whose
  value passes its bound or shape, and keep unknown keys in key order while their keys and
  values together stay within 4 KiB (`retain_bounded`); a newer build's small unknown key
  stays in a base it wrote.
- **Guard.** A source test checks that every key the app writes is on the list, so a new
  setting cannot ship without its bound.
- **Rule for whoever adds a key** (wiki `rust_crdt.md`): add it to the list with its bound
  in the same diff, give it a default that is safe while older replicas refuse it, never
  let authority depend on a key an older member cannot read, and bump the fold-rules
  generation.

## Interop with 0.14.x

A 0.14.x replica (0.14.4 included) keeps unknown keys and over-long values; its readers
parse an over-long value as garbage and fall back to the default, while 0.15 keeps the
previous valid value, so 0.15 is never looser. A 0.14.x replica stores
`fresh_member_pace` without effect.

## Residuals

- A key a newer build adds is refused on 0.15. The refused op is held in memory, not
  stored: a rebuild in the same run does not judge it again and a second copy in that run
  is dropped as a duplicate, so after the replica updates it lands only once a catch-up
  hands it over again (after a restart). A 0.15 owner's checkpoint carries no register for
  that key, so newer replicas fold the op on top of it and keep the key.
- A legacy (32-hex) server judges these in arrival order until its first owner checkpoint.

## Tests

`crdt::settings_tests`: `an_unknown_setting_key_is_refused`,
`each_listed_setting_takes_values_up_to_its_bound`,
`an_over_long_setting_value_keeps_the_previous_one`, `server_names_and_layouts_are_bounded`, `a_founding_name_past_the_bound_founds_the_server_unnamed`,
`a_whole_state_drops_what_no_op_could_write`, `every_setting_the_app_writes_is_on_the_list`,
`a_newer_builds_setting_parks_here_and_lands_after_the_upgrade`,
`the_still_icon_takes_only_the_base64_its_reader_decodes`,
`unknown_settings_share_one_budget_in_key_order`;
`crdt::pace_tests::the_owner_sets_the_pace_within_its_bounds`;
`crdt::table_014_tests::a_014_style_fold_and_ours_differ_only_where_the_table_says`.
