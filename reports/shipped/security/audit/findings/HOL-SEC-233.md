# HOL-SEC-233: Two exports at once could ship an unscrubbed database copy

```
ID:          HOL-SEC-233                 Status: Fixed in the release after 0.14.3
                                          (track a16-flakes, 2026-11-26)
Severity:    Low                         (Impact M: a link snapshot or a backup file
                                          carries this device's Olm account and sessions,
                                          MLS identity and groups and any stored recovery
                                          phrase, so whoever opens that snapshot or backup
                                          can act as this device in its sessions;
                                          Exploitability L: needs two exports at the same
                                          moment, a backup beside a device link or a second
                                          backup, crossing inside one short window)
Category:    Race condition / Sensitive data exposure
Component:   rust/hollow_core/src/api/storage.rs (scrubbed_db_copy, build_snapshot_bytes),
             rust/hollow_core/src/node/link_handler.rs (accept)
Boundary:    TB-1 (this device and what leaves it)
Traces to:   CLAUDE.md "device linking ... the snapshot rides a random key inside the
             channel through the `.hollow` pipeline"; wiki security_write_gates (the link /
             backup snapshot's database); R-AR-12, R-ID-06
Attacker:    none by itself: the person who later holds the backup file or the linked
             device's snapshot receives secrets meant to stay on this device
Found:       2026-11-26 (hostile review of track a16-flakes)
Affected:    0.12.0 through 0.14.3
Fix commit:  (lead fills in)
Disclosure:  with the release that carries the fix
```

## Description

Every export of the database (a backup through `export_backup`, a device link through
`link_handler::accept`) builds its copy in `scrubbed_db_copy`: an online backup of the live
database into a scratch file, the device's own secrets deleted from that file, then the file
read back into the snapshot. The scratch file had one fixed name, `export_scrub.db`, in the
data root, each export cleared that name before it started, and nothing kept two exports
apart. A link export runs on a blocking worker of the node and a backup on an FFI thread, so
a link and a backup, or two backups, could be in flight at once. When the second export started between the
first one's scrub and its read, it replaced the scrubbed file with a fresh unscrubbed copy
under the same name, and the first export read that copy and shipped it.

## Fix

Exports of the database run one at a time (`EXPORT_SCRUB`, a process lock held from the
copy until its scratch files are gone), and each one names its scratch copy afresh
(`export_scratch_name`, `export_scrub-<16 hex>.db`), so it reads back only the file it
scrubbed itself and removes only its own copy and the copy's journal, WAL and shared-memory
files. A copy an export cut short by a crash left behind is removed by the next export,
which runs under the same lock. The scrub itself is unchanged.

## Test

`two_exports_at_once_each_ship_their_own_scrubbed_copy` (export A pauses between its scrub
and its read while export B starts; before the fix A shipped B's unscrubbed copy and the
stored recovery phrase was in A's bytes; it also proves B makes no copy while A's is in
use, and that no scratch file is left), `an_export_names_its_copy_afresh_and_sweeps_a_cut_short_ones`
(two exports never share a name; leftovers of the old fixed name and of a cut-short export
are gone after the next export, whose own bytes are scrubbed), with the existing
`a_snapshot_whose_scrub_fails_never_lands`. The lock and the fresh name each have a test
that fails without them.

## Residual risk

- The lock is per process. Two processes exporting from one data root at once would rely on
  the fresh names alone; the app runs one instance per data root, and no other process
  (push fetch, NSE) exports.
- A link export still waits inside the node's event loop for the export to finish, as it did
  before; the lock can lengthen that wait by the length of a backup the person started at the
  same time.
