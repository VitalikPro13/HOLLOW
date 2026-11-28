# HOL-SEC-238: the updater could apply a file another download was still writing, had no download cap, and replaced the macOS and Windows app without a way back

```
ID:          HOL-SEC-238                 Status: Fixed (embargoed, ships with the next release)
Severity:    Low                         (three Low items. N1: Impact H only with a hostile
                                          update host that also serves bytes for the second
                                          download, Exploitability L: the person must press
                                          Cancel and Download again while a download runs;
                                          otherwise a broken install. N2: a hostile or
                                          broken host fills the data disk or holds the
                                          download open forever. N3: availability, a failed
                                          copy leaves no working app)
Category:    Software distribution (update integrity and availability)
Component:   rust/hollow_core/src/api/updater.rs (download_update, download_to,
             claim_archive, apply_update, update_bat_script, macos_update_script),
             lib/src/core/providers/updater_provider.dart (downloadVersion,
             cancelDownload), rust/hollow_manifest (fill-hashes, sign)
Boundary:    TB-5 (the update host)
Traces to:   R-DI-01, R-DI-07, R-DI-10, C-DIST-06
Attacker:    whoever serves the update files; none for N3
Found:       2026-11-26 (review of an outside claim list, claim 5)
Affected:    every desktop client through 0.14.3
Fix commit:  pending (local branch security/hol-sec-238-updater)
Disclosure:  with the release that carries the fix
```

## Description

**N1, overlapping downloads.** Cancel only set the updater's status back to idle. The
first download's stream was never cancelled, so once a second download set the status to
downloading again, the first one's loop carried on, and when its stream ended it went on
to extract and apply the archive. Both downloads wrote one file (`updates/<version>.zip`),
and the second one's `File::create` had truncated it, so the apply step read a file the
second download was still writing. The SHA-256 was computed over each stream as it
arrived, never over the file that was extracted, so bytes no hash had covered could reach
the extractor.

**N2, no cap.** The download streamed to disk with no byte limit and no timeout, unlike
the manifest and feed fetches, which are capped. A host could send an endless body and
fill the data disk, or stop sending and hold the download open forever.

**N3, no rollback.** The macOS script deleted the installed `.app` and then copied the new
one; a copy that failed (a full disk) left no app and no relaunch, with the reason only
in a log. On Windows, `xcopy` wrote over the live folder, and closing the retry window
left a folder of mixed versions.

## Fix

**N1.** Each download writes its own file beside the destination
(`<name>.part-<pid>-<n>`) and renames it onto the destination only once its size and
SHA-256 match the signed manifest, so the destination only ever holds a whole, checked
archive. Dart gives every download a generation: a cancel or a new download stops the
old one's subscription at once (which lets go of the Rust stream) and settles it, and a
download acts on progress, failure or completion only while it is still the newest. The
apply step takes the archive by renaming it to `applying-<name>`, a name no download
writes, and hashes that file as it sits on disk against the signed manifest before
anything is extracted, on every platform (Windows zip, macOS `ditto`, Linux `tar`, the
Flatpak bundle the host installs by path). A mismatch deletes it and installs nothing.

**N2.** The signed manifest carries each platform's size (`size_windows`, `size_macos`,
`size_linux`, `size_linux_targz`), written by `hollow-manifest fill-hashes` beside the
hash; `hollow-manifest sign` refuses a hashed download without a size from 1 byte to
4 GiB. The download is refused when its announced length differs from the size, stops as
soon as it passes it, and is refused when it ends short of it. An entry without a size (a
manifest signed before this release) is capped at 1 GiB. A download that receives no
byte for 60 seconds, before the headers or during the body, ends with an error, and so
does one still running 10 minutes plus a second per 32 KiB of its cap after it started
(a host sending a byte just inside the 60 seconds could otherwise hold it open forever). The new
fields are optional and unknown to older apps, which ignore them, so the manifest stays
readable by every release (`version` and `latest` stay three-part, the full release entry
stays first).

**N3.** macOS copies the new bundle beside the installed one first; a failed copy leaves
the installed app untouched and starts it again. Both bundles then move by rename, the old
one is kept until the new one is still running after 8 seconds, and a new one that has
exited by then is replaced by the old one, which starts again. The script's `pgrep`
pattern is now an escaped literal anchored at the start of the command line: a bundle path
holding `$` or `(` never matched before, so the script neither waited for the app to close
nor could see the new one run, and without the anchor another install whose path ends in
this one's (`~/Applications/Hollow.app`) passed for the new build. A swap folder an earlier
run left that cannot be cleared stops the update before anything moves, since moving the
bundle onto an existing folder would put it inside that folder. Windows
copies the staged build into `<app>\.hollow-update-new`, then swaps each of the build's
own top-level names by rename, moving the old ones into `<app>\.hollow-update-old`. A
rename that fails puts back what was moved and tries again, so closing the window leaves
the previous version whole; the new build must still run after 8 seconds (a PowerShell
check for a `hollow.exe` at that path, where only a clear "not running" counts: a process
whose path PowerShell cannot read counts as running), or the old files move back and the
old build starts. Nothing outside the build's own names moves: the uninstaller, the
person's portable data and markers stay where they are, and a staged name that cmd could
read as an 8.3 alias of one of them (anything with `~`, a trailing dot or space, or a
non-ASCII character) refuses the update. Linux already
swapped this way.

## Test

N1: `test/updater_overlap_test.dart` ("a cancelled download never finishes into the apply
step", "cancel lets go of the Rust stream at once", "a cancel during the apply never
shows the update as ready", "the signed size and checksum reach the download and the
apply"); `integrity_tests::two_downloads_never_write_one_file`,
`a_download_lands_only_whole_and_verified`, `a_cancelled_download_leaves_nothing`,
`the_apply_rehashes_the_archive_before_extracting`,
`a_claimed_archive_no_longer_shares_the_download_name`,
`linux_updater_tests::a_flatpak_bundle_is_rehashed_before_the_install`.
N2: `integrity_tests::a_download_is_capped_at_its_signed_size`,
`an_announced_length_other_than_the_signed_size_is_refused_unread`, `a_stalled_download_ends`,
`a_trickling_download_ends_at_its_deadline`;
`hollow_manifest` `fill_hashes_writes_each_hash_with_its_size`,
`sign_refuses_a_hashed_download_without_a_usable_size`; Dart "a missing or malformed size
means none, never a wrong cap".
N3: `macos_update_script_tests::a_failed_macos_copy_leaves_the_installed_bundle`,
`the_macos_update_rolls_back_when_the_new_bundle_dies`,
`the_macos_update_swaps_the_bundle_once_the_new_one_runs`,
`the_macos_update_waits_for_the_running_app`,
`a_leftover_swap_folder_stops_the_update_before_the_swap`,
`another_install_does_not_hide_a_dead_new_build`;
`relaunch_args_tests::the_windows_update_keeps_the_old_build_until_the_new_one_runs`,
`a_staged_windows_build_names_only_its_own_files`,
`the_alive_check_quotes_the_path_for_cmd_and_powershell`;
`update_bat_tests::a_new_build_that_dies_is_swapped_back`,
`the_alive_probe_counts_a_process_whose_path_it_cannot_read`,
`a_copy_still_blocked_asks_and_tries_again_on_a_key` (a half-done swap is put back),
`update_bat_relaunches_with_every_argument_intact` (the uninstaller and data untouched).
