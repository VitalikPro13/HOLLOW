# HOL-SEC-249: A channel push wake spent the MLS keys of messages it did not show

```
ID:          HOL-SEC-249                 Status: Fixed in 0.14.2
                                          (track sec-244, 2026-11-21)
Severity:    Low                         (Impact L: availability only; a group message
                                          the fetch read but did not show could no longer
                                          be decrypted from the app's own copy, so it
                                          came back only by its Olm twin or channel sync;
                                          no confidentiality or integrity impact;
                                          Exploitability L: no attacker needed, but today
                                          only non-post group frames a fetch meets as live
                                          room broadcasts, whose other copy waits in an
                                          iOS grace session's ring, are affected)
Category:    Availability (key material spent by the wrong reader)
Component:   rust/hollow_core/src/node/fetch.rs (try_process_channel_msg, PostRead,
             save_posts_read, run_fetch)
Boundary:    TB-6 (the push fetch and extension process)
Traces to:   R-PU-08; CLAUDE.md "OpenMLS keeps NO past epochs"
Attacker:    none required
Found:       2026-11-21 (code trace while the HOL-SEC-244 fix was built and reviewed)
Affected:    every Android and iOS build with channel push wakes through 0.14.1
Fix commit:  b2225d7e (merged into 0.14.2 by 2ccdeb79)
Disclosure:  private; shipped in 0.14.2, no advisory drafted yet
```

## Description

A channel push wake decrypts every group message it meets to learn what it is, and then
saved the MLS group state whatever the message turned out to be. Saving after a decrypt
keeps the advanced secret tree, so that message's key was used up. For a message the fetch
did not show (an edit, a deletion, a reaction, a channel hint, an MLS copy of a server op, a
file header), the app's own copy of the same ciphertext could then no longer be decrypted,
and only the Olm twin or channel sync brought it back.

The hostile review weighed the reach. Topic frames never reach the fetch connection, so
channel edits, deletions and reactions do not meet it today. The frames it does meet are
live room broadcasts (channel hints, MLS copies of server ops, channel file headers) whose
same bytes also wait in an iOS grace session's ring.

## Fix

The fetch no longer saves the group state it decrypted with, and saves only the reads of
the posts it stored. `try_process_channel_msg` records a `PostRead` once `insert_channel_row` stored
or held a post's row, and `save_posts_read` (from `run_fetch`) decrypts just those posts in a
copy fresh from disk and saves it. Any frame the fetch does not show leaves the group state
as it found it: no secret-tree advance saved, no epoch moved, no past epoch captured, so the
app still opens its own copy. A post's key is spent once its row is stored, as before;
another frame's key stays only until the app reads it, as if the phone had slept through the
wake, inside the existing skipped-key window. The fix covers every route, including the
topic route that cannot happen today.

Test: harness `sec249_the_app_still_reads_its_ring_copies_after_a_channel_wake` (an edit, a
reaction and a deletion still open from the ring after a wake that read them and stored a
post; RED with the old save: "the edit the fetch read no longer opened from the ring").
