# HOL-SEC-256: Keep & Seed could replace another attachment's file

```
ID:          HOL-SEC-256                 Status: Fixed on epic/0.15-history (embargoed),
                                          retest at release (track e15-sec254, 2026-11-23)
Severity:    Low                         (Impact M: one attachment's bytes on disk replaced
                                          by a share's and its key retired, so its card
                                          opens the share's content instead;
                                          Exploitability L: needs a member's share
                                          named like another attachment's file and a person
                                          who picks Keep & Seed on it)
Category:    Unchecked file replacement
Component:   rust/hollow_core/src/api/share.rs (share_keep_and_seed)
Boundary:    TB-2 (other members of a server)
Traces to:   R-E2-07 ("nobody can answer for a file with other bytes")
Attacker:    a member of a server the person shares
Found:       2026-11-23 (review of HOL-SEC-254, pre-existing)
Affected:    every release with Keep & Seed for channel shares
Fix commit:  pending (e15/sec254)
Disclosure:  private until the release that ships the fix
```

## Description

Keep & Seed moves a finished channel share from the vault cache into `files/`, under the
name the share landed with. That name comes from the sender's manifest. `files/` also holds
other attachments under their own names, and the at-rest move replaces whatever file the
target already names and retires its key. A share named like another attachment's file
therefore took that file's place.

## Fix

The move lands through `share_handler::unique_final_path(files/, name)`, which adds ` (n)`
before the extension while a name is taken, as a Share download already does. A name that
is still taken after that (every ` (n)` in use) is refused, and the share stays in the vault
cache. Tests: `keep_and_seed_never_replaces_an_existing_file`,
`keep_and_seed_refuses_when_no_free_name_is_left`.

## Residual

The other at-rest move, a finished Share download (`finalize_completed_download`), lands its
own `.partial` through the same `unique_final_path`. With all 999 ` (n)` names of one name
taken in that folder, it would land on the last one. That folder holds only shares and the
person's chosen files, and the name that would be replaced is itself an earlier landing of
the same name. Reported to the lead as a follow-up (fix: refuse a taken name there too).
