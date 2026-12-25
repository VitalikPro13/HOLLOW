# HOL-SEC-328: A member's vault manifest, sent first, could block another member's file

```
ID:          HOL-SEC-328                 Status: Fixed in 0.15.3
Severity:    Low                         (Impact L: one vault file cannot be downloaded by
                                          the members the attacker reaches first, nothing is
                                          exposed; Exploitability M: a member who may read
                                          the channel, with a modified app, and a member who
                                          was away when the file was posted)
Category:    Missing authorization (first come, first served), availability
Component:   rust/hollow_core/src/node/vault_ops.rs, node/file_commit.rs,
             vault/content_store.rs
Boundary:    TB-2 (peer <-> peer)
Traces to:   R-AR-16, HOL-SEC-024, HOL-SEC-117, AR-20
Attacker:    a member of a server of six or more
Found:       2026-12-18 (work on vault downloads, then two hostile reviews of it). The first
             half was known: HOL-SEC-117 named it as a residual, and AR-20 accepted it
Affected:    0.12.0 to 0.15.2. Before that any member could replace a manifest outright
             (HOL-SEC-024)
Fix commit:  54b52853 (0.15.3)
Disclosure:  published with 0.15.3
```

## Description

On a server of six or more members, a file is split into shards that the members hold. A
manifest names the file's content, its key and the post it belongs to. Since the fix for
HOL-SEC-024 a manifest is taken only from the member it names as its creator, and never over
one another creator sent for the same content. So the first manifest a device hears wins,
whoever sent it.

Every member who reads the channel knows a file's content id and key. A modified app could make
a manifest of its own for somebody else's file and send it to a member who did not have the
real one yet, for example because they were away when the file was posted. The real manifest
was then refused, and that member could not download the file.

The same manifest could also cost stored copies. It lists the hash of each shard, and a
download deletes every stored copy that does not match, a rule HOL-SEC-117 added. If the member
then pressed Download on the attacker's own post, wrong hashes made their device delete its
copies of the real file, and other members pull from those copies.

Nothing was exposed, since the attacker already had the key as a member. The file stayed
available to everyone who had heard the real manifest first, as long as enough shards were left
on other devices.

## Fix

A second creator's manifest for the same content is kept as a candidate for that creator's own
post. A download from the post tries it, and it replaces the first one only when the shards
rebuild the content and the result is the file the post was signed for. A post whose signed
file is something else is cut loose from the content and no longer blocks the others.

No manifest deletes a stored copy on its word alone. A copy its hashes contradict is set aside,
and the shard asked for in its place waits next to it. Only once a rebuild has proven the
content is a wrong copy replaced.

## Residuals

- A member can still be first with a post of their own for another member's file. The first
  download that meets it fails, and the next one works.
- A wrong shard planted before any manifest came can make a good candidate look bad. It is
  dropped, and the next press on Download asks again.
- Members on 0.15.2 or older stay open to it until they update.

## Test

`rr2_a_live_manifest_for_another_files_content_never_keeps_the_real_one_out`,
`a_squatting_manifest_and_its_card_give_way_to_the_proven_card`,
`a_squatters_pins_never_delete_held_copies`, each failing with its rule removed. HOL-SEC-117
still holds: `a_planted_shard_is_still_dropped_once_a_rebuild_proves_its_content`, harness
`r4_planted_copies_give_way_to_the_answers_a_rebuild_proves` and
`a_planted_vault_shard_is_dropped_and_the_real_one_pulled`.
