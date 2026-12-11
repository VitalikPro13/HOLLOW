# HOL-SEC-246: Synced reactions and live removals skipped the emoji check

```
ID:          HOL-SEC-246
Status:      Fixed in the 0.15 history epic (embargoed, unreleased)
Severity:    Low (Impact L: a member could store a reaction "emoji" of many kilobytes on every
             member's device, re-served with every page that carries the post;
             Exploitability M: any member of the channel)
Category:    Input validation / Missing check on one ingest path
Component:   rust/hollow_core/src/node/sync_handler.rs (synced reaction adds), the live removal arms,
             rust/hollow_core/src/storage/messages.rs (add_reaction, remove_reaction)
Boundary:    TB-2 (peer to device)
Traces to:   R-CH-12
Attacker:    a member of a channel
Found:       2026-11-20 (history sync design review, session B)
Affected:    every release with reaction sync, through 0.14.4
Fix commit:  e2fcf4cb (track e15-t9t4)
Disclosure:  private until the 0.15 release
```

## Description

The live reaction arm checked the emoji with `emotes::valid_reaction_emoji`, but synced
reaction adds and both live removal arms did not. A member could sign a reaction whose emoji
field held kilobytes of text; every member stored it and served it again in every sync page
carrying that post.

## Fix

The check moved into the store: `MessageStore::add_reaction` and `remove_reaction` refuse
any emoji `valid_reaction_emoji` refuses, for channels and DMs, on every path (live, sync,
push, our own sends). The same writes enforce the stamp limit (refuse, never clamp), keep the
three latest reactions per reactor and store each reactor under its master identity. A
startup step drops held rows with a malformed emoji or a date past the stored limit.

Tests: `an_invalid_emoji_is_refused_by_the_store`,
`the_startup_step_drops_planted_future_reactions_and_removals`,
`the_reaction_cap_keeps_the_three_latest_in_any_order`,
`a_synced_reaction_is_stored_under_its_reactors_master`.

Residuals: none known.
