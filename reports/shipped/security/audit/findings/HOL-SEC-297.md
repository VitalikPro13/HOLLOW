# HOL-SEC-297: On a computer, a file saved from a server's vault could open its save dialog over the app lock

```
ID:          HOL-SEC-297                 Status: Fixed in 0.15.2
Severity:    Low                         (Impact L: someone at the unattended computer sees
                                          a file's name and can save that one file in the
                                          clear; Exploitability L: it needs the owner to start
                                          a save and leave while it waits, and physical access)
Category:    Lock screen bypass
Component:   lib/src/ui/chat/channel_chat_pane.dart (the vaulted file save),
             lib/src/core/services/attachment_export.dart
Boundary:    the app lock cover
Traces to:   R-AR-17
Attacker:    someone with physical access to the unlocked computer
Found:       2026-12-17 (hostile review of the phone video save fix)
Affected:    desktop 0.12.0 to 0.15.1
Fix commit:  f904ec3c (0.15.2)
Disclosure:  published with 0.15.2
```

## Description

In a server of six or more members, a file that is not a picture lives only in the server's
vault, so saving it first asks other members for its pieces. That can take up to a minute.
The desktop app lock covers the window after a chosen idle time. When the lock came up
during that wait, the save dialog still opened once the pieces arrived, above the lock
cover. It showed the file's name, and anyone at the computer could save the decrypted file
to any folder.

Phones were not affected in a released version: they could not save a vaulted file before
0.15.2.

## Fix

No save dialog or sheet opens, and nothing is decrypted, while the app is locked. A phone
asks only once the app is back on screen, since a phone locks as it returns. On iPhone a
sheet the lock catches open is closed. A desktop dialog that is already open cannot be
closed by the app, so its answer is written only after the unlock.

## Residual

In 0.15.2 a backup, a sticker pack or a server template still opened its dialog without this
check, and a phone backup takes long enough to prepare that its sheet could open over the
cover. That is HOL-SEC-326, fixed in 0.15.3.

## Test

`test/attachment_download_test.dart` ("no sheet and no plain copy over the lock cover" and the
per-platform cases with no plain copy left), a mutation of each check.
