# HOL-SEC-325: On a phone, picked and exported files stayed behind as plain copies

```
ID:          HOL-SEC-325                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: photos, documents and message exports
                                          stay readable outside the encrypted store, on
                                          iPhone also in device backups and after a wipe;
                                          Exploitability M: it needs the unlocked phone, a
                                          backup of it or its iCloud backup)
Category:    Data left at rest
Component:   lib/src/core/services/picked_copies.dart (new), attachment_export.dart,
             destroy_flow.dart, every place that picks a file,
             rust/hollow_core/src/api/wipe.rs
Boundary:    the at-rest store and the wipe
Traces to:   R-AR-18, R-AR-17
Attacker:    someone with the phone, a backup of it, or its iCloud backup
Found:       2026-12-18 (hostile review of the iPhone media save work)
Affected:    Android 0.4.2 to 0.15.2, iPhone 0.8.0 to 0.15.2 (the first public build of
             each)
Fix commit:  204cfadd (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

When you pick a file on a phone, the file picker Hollow uses makes a plain copy of it and
never deletes that copy. Android kept every pick in the app's cache. An iPhone kept a picture
from the photo library in the app's Documents folder, and a file from the Files app in its
temporary folder. So what you picked to send stayed on the phone in the clear, and so did an
archive, a template or a sticker pack you picked to import. The system may clear a cache or a
temporary folder at some point. It never clears Documents.

Saving left copies as well, on iPhone only. A message archive, the debug logs, a server
template, a sticker pack or a backup was first written to Documents, where it stayed. The
backup is encrypted with its passphrase, the others are not. Up to 0.12.0 a received file
saved from a chat went the same way.

Hollow has encrypted its own files on disk since 0.12.0 and keeps them out of device backups.
These copies had neither protection. Documents is part of iCloud and computer backups, so what
lay there left the phone with every backup.

Destroy and the duress code came with 0.12.0. They emptied Android's cache and the iPhone's
temporary folder but not Documents, so pictures and exports outlived a wipe that was meant to
leave nothing. A remote destroy order carried out in the background left every copy on both
phones.

## Fix

A copy goes as soon as its use is over: once the file is sent or taken off the message, once
an import has been read, or once the dialog for restoring a backup closes. Every launch and
every wipe empties the folders the picker copies into and deletes the files its Save left in
Documents. The first launch after a wipe in the background does the same. The iPhone keeps the
picker's folder out of device backups.

Hollow no longer uses the picker's Save on a phone. An export lies in a private folder only
while the Save sheet is open. A ringtone and an imported archive are needed again later, so
they're encrypted into Hollow's own folder, where every wipe reaches them.

## Residuals

- Copies made before the update stay until 0.15.3 has moved the kept ringtone and archives,
  normally on its first launch. If that fails three times, Hollow drops the entry, says so and
  deletes the copy.
- When the iPhone's notification extension carries out a remote destroy order, it cannot reach
  the app's own folders. A copy there stays until Hollow is next opened.
- A copy already in an iCloud or computer backup stays in that backup until it is deleted.

## Test

`picked_copies_test`, `kept_picks_test`, `stored_picks_test`, `rr2_findings_test`,
`save_dialogs_lock_test`, `sticker_pack_share_stage_test` and `picked_copy_cleanup_test`;
Rust `x1_a_wipe_takes_the_android_pickers_copies` and
`x1_r5_a_kept_pick_lands_sealed_in_the_data_root`. The old behaviour was read in the picker's
source, which is the same version (10.3.10) in every affected release we checked.
