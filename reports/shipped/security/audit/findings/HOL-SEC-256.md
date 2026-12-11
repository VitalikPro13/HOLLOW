# HOL-SEC-256: Keep & Seed could replace another attachment's file

```
ID:          HOL-SEC-256                 Status: Fixed on epic/0.15-history (embargoed),
                                          retest at release (track e15-sec254, 2026-11-23)
                                          Moot since 0.14.4: Hollow Share was removed
                                          (HOL-SEC-270), with Keep & Seed
Severity:    Low                         (Impact M: one attachment's bytes on disk replaced
                                          by a share's and its key retired, so its card
                                          opens the share's content instead;
                                          Exploitability L: needs a member's share
                                          named like another attachment's file and a person
                                          who picks Keep & Seed on it)
Category:    Unchecked file replacement
Component:   rust/hollow_core/src/api/share.rs (share_keep_and_seed),
             rust/hollow_core/src/node/share_handler.rs (finalize_completed_download)
Boundary:    TB-2 (other members of a server)
Traces to:   R-E2-07 ("nobody can answer for a file with other bytes")
Attacker:    a member of a server the person shares
Found:       2026-11-23 (review of HOL-SEC-254, pre-existing)
Affected:    every release with Keep & Seed for channel shares
Fix commit:  5229c3ec, 0c7cda15 (e15/sec254)
Disclosure:  private until the release that ships the fix
```

## Description

Keep & Seed moves a finished channel share from the vault cache into `files/`, under the
name the share landed with. That name comes from the sender's manifest. `files/` also holds
other attachments under their own names, and the at-rest move replaces whatever file the
target already names and retires its key. A share named like another attachment's file
therefore took that file's place. A finished Share download had a narrower form of the same
edge: with every ` (n)` form of its name already taken in its folder, it landed on the last
one.

## Fix

Both at-rest moves of a share's file land through `share_handler::unique_final_path`,
which adds ` (n)` before the extension while a name is taken, and both refuse a name that
is still taken after that (every ` (n)` in use):

- Keep & Seed (`share_keep_and_seed`): the share stays in the vault cache.
- A finished Share download (`finalize_completed_download`, via `land_partial`): the
  download stays a `.partial`.

Tests: `keep_and_seed_never_replaces_an_existing_file`,
`keep_and_seed_refuses_when_no_free_name_is_left`, `a_finished_share_never_lands_on_a_taken_name`.
