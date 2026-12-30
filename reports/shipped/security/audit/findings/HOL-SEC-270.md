# HOL-SEC-270: file size caps bypassed by an asked holder's stream and a raised server limit

```
ID:          HOL-SEC-270                 Status: Fixed in 0.14.4
Severity:    Medium                      (Impact M: a peer fills the receiver's disk with a
                                          file of any size, or a server admin lifts every
                                          member's receive limit; Exploitability M: the
                                          holder has to be one the receiver asked for a
                                          file, or the admin has to set a hidden setting)
Category:    Resource exhaustion (size limits on peer-supplied files)
Component:   rust/hollow_core/src/node/file_handler.rs (stream_ceiling, header_size_refused,
             handle_send_file), node/swarm.rs (the FileRequest serve arm), api/crdt.rs
             (vault_upload_file)
Boundary:    TB-2 (a peer's file on our device), TB-3 (a server admin over its members)
Traces to:   R-AR-13, C-24
Attacker:    a device we asked for a file; a server owner or admin
Found:       2026-11-28 (hostile review of the Hollow Share removal, session A)
Affected:    every release through 0.14.3
Fix commit:  cd1b2c8f9
Disclosure:  published with 0.14.4
```

## Description

Removing Hollow Share made 34 MB the largest file anything sends, but two paths still let
a larger one in:

- A file stream from a device we had asked for that file could declare any size before
  its header arrived, so the bytes were written to a stream temp with no ceiling at all.
  The header that followed would be refused for its size, but only after the disk had
  taken whatever the holder chose to send.
- A server's `max_file_size_mb` had no upper bound. It is set only through a server
  setting with no screen of its own, yet every member's receive gate, and the sender's
  own send check, took whatever value an admin wrote, so a raised value let pushes and
  pulls of any size through.

Two smaller gaps went with them: the vault upload read a whole file before any size
check, and a holder answered a pull of an over-limit file (an old Share download) by
streaming it, so each holder the asker moved on to streamed it again.

The limit also closed a third gap, noticed only in December 2026 while reading the code for
0.16. Through 0.14.3 a chat read a downloaded picture whole before anything judged its size,
so a Share download of gigabytes named as a picture could exhaust the app's memory each time
its chat opened. Since 0.14.4 no file that large arrives. This was read from the code of the
releases and not reproduced on one.

## Fix

- A file stream with no header of its own is held to the send limit, a pull we asked for
  included, and a stream under a header never exceeds the send limit either.
- The server limit can only lower the send limit (`file_size_limit`), wherever it is read:
  the Olm and MLS header arms, the push fetch and `handle_send_file`. An explicit pull is
  held to the send limit, so an older file under a server limit lowered later still comes.
- `vault_upload_file` refuses a file over the limit before reading it, then again on the
  bytes it read.
- A holder answers a pull of a file over the limit as unavailable, judged on the size it
  recorded and on the bytes on disk before reading them (`servable_file_bytes`), so no
  such file leaves and the asker's pull ends. That judgement comes before the holder takes a
  relay place for the stream (`file_unservable`), so the answer never waits as busy.
- A vault manifest for a file over the limit, or with a shard count no upload makes, is
  refused at live ingest and bundle import, and starts no download or repair if one was
  stored earlier (`VaultManifest::shape_refused`).
- A manifest's creator pins its shard hashes, so it could pin shards far larger than its
  file makes and have each download pull up to k of them at the send limit. Each shard pull
  now records the size the manifest's file makes of that shard (`VaultManifest::shard_len_bound`,
  derived from `erasure::packed_shard_len`, the length `encode` packs): a stream answering
  it may declare no more, on the relay lane (`stream_ceiling`) and the data channel lane
  (Dart asks `webrtc_shard_stream_ceiling` before it opens one), and once the manifest is
  held no copy larger than that lands, whatever its hash (`shard_bytes_refused`).
- Removing Share decrypts the downloads it saved to a folder the user picked, so they stay
  readable once their keys go (`at_rest::unseal_retired_share_downloads`). The update's
  first open notes each such path with the key id of the file it holds then
  (`note_share_downloads`), and a start unseals a path only when its file, judged on one
  handle opened without following a link, has one name, carries that key id, opens with a
  key we hold, and shares its key id with no data-root file (nor a file a link there names). The data
  root is walked only when a note gets that far, and anything the walk cannot read defers
  the note. What can never pass is forgotten at once, a note whose folder is absent (a
  drive not mounted) waits uncounted, and any other failure is retried for five starts;
  every such outcome keeps the key row.

## Residual

A root file placed at a noted path before the update first opened the database, with no
name or link left in the data root, passes as the download: the older app already served
that path's bytes as the share, so this adds no reader it did not have. The same holds for
a path the update could not read when it noted it (its folder absent), until it is judged.
On FAT and exFAT the identity check before the swap is weaker (the file index comes from
the directory slot and the link count means nothing), so there the key-id binding and the
root walk are what guard data-root files.

## Tests

`file_handler::tests::review_an_asked_holder_cannot_declare_past_the_pull_limit` and
`review_a_raised_server_limit_does_not_lift_the_send_limit` (the hostile review's proof
tests), `a_stream_ceiling_follows_the_header_the_ask_or_the_link`,
`an_explicit_pull_takes_no_size_exemption`, `a_held_file_over_the_send_limit_is_not_served`,
`ws_stream_transfer::tests::a_stream_cannot_declare_past_its_ceiling`,
`api::crdt::tests::vault_upload_refuses_a_file_over_the_send_limit`, harness
`a_file_over_the_limit_is_never_served` and `a_file_over_the_limit_is_refused_at_send`. Round 3: `vault::pipeline::tests::a_manifest_shape_is_judged_against_the_send_limit_and_its_geometry`,
`vault_ops::tests::a_vault_manifest_over_the_send_limit_never_lands`,
`rebalancer::tests::repair_plan_refuses_a_manifest_over_the_send_limit`,
`archive::tests::a_bundle_manifest_is_judged_like_a_live_one`, harness
`a_vault_manifest_over_the_send_limit_pulls_nothing` (and the busy-sender case in
`a_file_over_the_limit_is_never_served`). Round 4: `erasure::tests::a_packed_shard_is_exactly_the_length_its_geometry_names`
and `pipeline::tests::a_manifest_bounds_each_shard_at_the_length_its_upload_made` (k = 1,
replication, the widest geometry), `vault_ops::tests::a_shard_stream_is_held_to_the_shard_our_pull_expects`,
`vault_ops::tests::a_pinned_shard_larger_than_its_manifest_names_is_refused`, harness
`a_pinned_oversized_shard_is_refused_at_its_ceiling`, and in `test/rtc_stream_intake_test.dart`
"a shard stream past the size Rust expects of it is refused" and "the data channel asks Rust
for the size of every shard stream". Round 5 (picked-folder unseal): `at_rest::tests::review3_a_root_file_moved_to_a_noted_path_keeps_its_key`,
`review3_a_root_file_moved_to_a_noted_partial_is_not_erased`,
`review3_a_root_file_the_walk_cannot_open_still_guards_its_copy`,
`review3_a_share_download_on_an_absent_drive_is_unsealed_once_it_is_back`,
`a_noted_download_replaced_by_a_root_file_stays_sealed`, `a_note_binds_the_key_of_the_file_it_names`,
`a_share_download_that_cannot_unseal_is_given_up_with_its_key_kept`,
`the_root_walk_counts_linked_files_and_fails_closed` and, on Windows,
`a_junction_at_a_noted_path_is_left_alone`.
