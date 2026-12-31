# HOL-SEC-343: After a power cut, a device could encrypt two messages with the same key

```
ID:          HOL-SEC-343                 Status: Fixed in the release after 0.15.3
Severity:    Low                         (Impact L: whoever has both encrypted messages can
                                          tell how far their beginnings are the same; no
                                          key and no other text comes out; Exploitability
                                          L: it needs a power cut, a system crash or an
                                          empty battery right after a message was sent, and
                                          nobody can cause that from afar)
Category:    Cryptography
Component:   rust/hollow_core/src/storage/messages.rs (`open_inner`, how far a save is
             written), rust/hollow_core/src/crypto/store.rs (the saves a message waits for)
Boundary:    TB-1 (client <-> relay), TB-4 (the device's storage)
Traces to:   R-E2-03, AR-30
Attacker:    whoever keeps the encrypted messages: the relay, or the other person's devices
Found:       2026-12-26 (messages missing after an Android test device lost its power)
Affected:    Windows, macOS, Linux and Android, 0.3.1 to 0.15.3. On iPhone at most the newest
             save could be lost. Before 0.12.1 a killed app was enough (AR-30)
Fix commit:  not merged yet
Disclosure:  published with the release that carries the fix
```

## Description

In a direct message every text is encrypted with a key of its own. The app remembers which keys
it has used. Since 0.12.1 a message leaves only after that note is saved, so that an app killed
right after sending does not start again from an older note and use a key twice (AR-30). Since
0.13.0 server messages wait for their save in the same way.

The save was not final. Hollow's database runs in a mode in which a finished save may still sit
in the memory of the operating system. If only the app dies, the system writes it out later. If
the power goes, it is gone, and with it everything the app saved since the last time the
database wrote its log back, which can be minutes. The whitepaper said that the note must reach
the disk before the message leaves. After a power cut that was not true.

A device that starts again from an older note encrypts its next direct messages with keys it
has already used. Someone who has both encrypted versions can see whether the two texts begin
the same way, and up to where. They learn no key and nothing else about the text.

For server messages the encryption adds a random part each time, so nothing can be compared.
The other members' apps refused the first posts after such a start as copies and asked for them
again. In our test they were there within 8 seconds.

People noticed something else. The messages of the last minutes before the power cut were
missing from the device. Messages from others came back with the next catch-up. Direct messages
the person had written did not, because the friend's app does not hand them back. If both
devices lost power, those messages were lost.

We saw the missing messages on an Android emulator running 0.15.3 that was switched off without
warning. The reused keys come from our tests, which keep only the data that was really written.
That is the worst case, and a real system has often written more by then. We did not check it by
cutting the power of a real device.

## Fix

A save now counts as done only when the system reports that it is on the disk. On macOS the
saves of the encryption state also go past the drive's own cache. This holds for everything the
app keeps in its database, so messages, settings and server changes survive a power cut as well.

To keep slow disks usable, everything that belongs to one message is saved in one step, and one
write to the disk covers all the messages saved before it. A message still leaves only after that
write.

A received file is written to disk before the app marks it as complete, and a file that a power
cut had left incomplete is downloaded again.

## Residuals

- On an iPhone the system's report may come from the drive's cache, so a power cut at that very
  moment can still take the newest save.
- Someone on 0.15.3 or older keeps the old behaviour.
- A message somebody sent us is shown a few milliseconds before it is on the disk. A power cut at
  that moment can take it, and the next catch-up brings it back.
- Direct messages lost before the update do not come back from the friend.

## Test

`storage::power_cut`: `a_commit_is_on_disk_before_it_returns`,
`a_commit_is_on_disk_before_it_returns_with_a_rollback_journal`,
`a_checkpoint_goes_past_the_drives_cache` (macOS), `nothing_commits_without_a_sync`.
`crypto::store`: `a_save_told_stored_is_on_disk`. Harness
`e16pw_nothing_leaves_before_the_disk_has_answered`, `e16pw_a_dm_is_on_disk_before_it_is_read`,
`e16pw_a_post_is_on_disk_before_it_is_read`, `e16pw_a_message_costs_the_loop_one_commit`. Files:
`a_file_is_on_disk_before_it_takes_its_name`, `a_file_never_lands_before_its_key`,
`a_file_cut_short_is_asked_for_again`. A mutation of each rule turned its test red.
