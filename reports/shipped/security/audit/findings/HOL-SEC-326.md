# HOL-SEC-326: On a phone, an export could open its save sheet over the app lock

```
ID:          HOL-SEC-326                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact L: someone holding the phone sees the
                                          export's name and can save that one file;
                                          Exploitability L: it needs the owner to start an
                                          export and leave while it is prepared, and the
                                          phone in hand)
Category:    Lock screen bypass
Component:   lib/src/ui/settings/backup_section.dart, about_section.dart,
             server_template.dart, lib/src/ui/dialogs/export_to_file.dart,
             lib/src/ui/chat/sticker_pack_actions.dart
Boundary:    the app lock cover
Traces to:   R-AR-17
Attacker:    someone with physical access to the phone
Found:       2026-12-18 (work on saving files from a phone)
Affected:    phones, 0.12.0 to 0.15.2 (0.12.0 was the first release whose app lock covers a
             running app)
Fix commit:  204cfadd (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

HOL-SEC-297 stopped a saved file from opening its save dialog over the app lock, but only for
files saved from a chat. Exports did not get the check, and its finding said so. On a phone a
backup, the debug logs, a message archive, a file of server pieces, a server template or a
sticker pack opened the system's Save sheet without asking whether the app was locked.

A backup or an archive can take long enough that its owner leaves the app and the lock is up
when they come back. The sheet then opened above the lock. It showed the export's name, and
anyone holding the phone could save the file. A backup saved that way is still encrypted with
its passphrase. An archive is not.

On a computer a backup, an archive or a sticker pack asks where to save before it is prepared,
so there is no wait in which the lock could come up.

## Fix

A phone asks whether the app is locked before it writes anything and before a sheet opens, with
the check a saved file already used. It asks once the app is back on screen, since a phone
locks as it returns. On iPhone a sheet the lock catches open is closed.

## Residuals

None known.

## Test

`save_dialogs_lock_test`: "an export under the lock writes and opens nothing" on each
platform, "saveExportFromPhone under the lock writes nothing" and "backup and sticker exports
ask the lock before they write", with a mutation of each check.
