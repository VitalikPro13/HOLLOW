# HOL-SEC-319: A shard's own header decided how much memory a rebuild reserved

```
ID:          HOL-SEC-319                 Status: Fixed in 0.15.3
Severity:    Medium                      (Impact M: the app of the person who downloads the
                                          file closes or its node stops, no data lost or
                                          exposed; Exploitability M: a member who may post
                                          files, with a modified app, and somebody has to
                                          download the file)
Category:    Denial of service (unchecked length)
Component:   rust/hollow_core/src/vault/erasure.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-RB-11
Attacker:    a member who posts a file; for a file whose manifest pins no hashes, a member
             asked for a shard of it
Found:       2026-12-23 (sweep after HOL-SEC-318)
Affected:    v0.3.1-alpha to v0.15.2-beta
Fix commit:  filled in when the fix is committed
Disclosure:  published with 0.15.3
```

## Description

Each shard of a vault file starts with a header that names the size of the whole file. A
rebuild reserved that much memory before it looked at anything else. The gates in front of
it judge a shard's real length and its hash, but the hash comes from the manifest, and the
file's creator writes both. A shard could pass every gate and still claim any size.

A claim large enough stopped the node or closed the app during the download.

## Fix

A rebuild takes the size only when the shards that arrived are as long as a file of that
size makes them, and those real lengths are what the gates judged against the manifest and
the file limit. It makes room only for the bytes it holds. Such a file now fails its own
download and nothing else.

The other counts beside it were checked in the same pass: a header's own length no longer
wraps on a 32-bit phone, and the shard counts of a manifest stored before 0.14.4 checked
them are added without wrapping.

## Residuals

Members on 0.15.2 or older stay open to it until they update.

## Test

`shards_claiming_an_absurd_size_fail_only_their_download` plants such shards past the gates
and downloads the file; it failed on the old code, as did
`a_shard_claiming_more_than_can_exist_breaks_no_decode` and
`a_shard_claiming_more_than_there_is_memory_breaks_no_decode`, with release arithmetic too.
`a_shard_claiming_another_size_than_its_own_is_refused` and
`a_raw_decode_makes_room_only_for_its_shards` cover the two layers.
