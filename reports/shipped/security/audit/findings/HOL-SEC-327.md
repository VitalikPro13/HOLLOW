# HOL-SEC-327: The archive viewer left an imported archive's files in plain in the temporary folder

```
ID:          HOL-SEC-327                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact M: the pictures and files of an imported
                                          archive stay readable outside the encrypted store,
                                          with the Linux tarball also for other accounts on
                                          the computer; Exploitability L: it needs the disk
                                          or an account on the same computer)
Category:    Data left at rest
Component:   rust/hollow_core/src/archive/loader.rs, api/archive.rs
Boundary:    the at-rest store
Traces to:   R-AR-19
Attacker:    someone with the computer's disk or the person's account; with the Linux
             tarball, another account on the same computer
Found:       2026-12-18 (work on saving files from a phone)
Affected:    Windows, macOS and Linux 0.3.1 to 0.15.2, iPhone 0.8.0 to 0.15.2
Fix commit:  204cfadd (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

Opening an imported message archive unpacked every picture, video and file in it into a new
folder in the system's temporary folder, and Hollow never deleted that folder. Adding an
archive to the Imported list, or only showing the list, did it as well, because the check of
an archive ran the same code. Hollow has encrypted its own files on disk since 0.12.0. These
stayed readable after the app closed.

Who could read them depends on the system. On Windows and macOS the temporary folder belongs to
the person's account. With the Linux tarball it is the `/tmp` all accounts share, and the files
got the usual default permissions, so another account on the computer could read them until
`/tmp` was cleaned. The Flatpak has a `/tmp` of its own. On an iPhone the folder is the app's
own and iOS clears it at some point. On Android we expect nothing landed, because the folder
the code names is not writable there. We did not try that on a device.

From 0.12.0 Destroy and the duress code deleted these folders. Closing the archive or the app
did not.

## Fix

The viewer encrypts each file into a folder inside Hollow's own data folder, with a key per
file, and deletes the folder and the keys when it closes. The next start and every wipe delete
what a closed app left. Checking an archive unpacks nothing.

## Residuals

- Folders an older version left go when 0.15.3 first starts its node, not when it is installed.
- A copy already in a backup of the temporary folder stays there.

## Test

`x1_r4_an_archive_view_seals_its_files_in_the_data_root_temp`,
`x1_r4_verifying_an_archive_unpacks_nothing`,
`x1_r4_the_boot_wipe_takes_an_archive_view_a_kill_left`,
`x1_r4_the_old_os_temp_unpacks_are_swept`, and `stored_picks_test` (group "archive viewer
copies"), with a mutation of each rule.

Related: HOL-SEC-325 left plain copies on phones too, but through the file picker.
