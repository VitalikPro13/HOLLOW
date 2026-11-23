# HOL-SEC-244: A push-woken phone's background fetch dropped every DM-room frame it did not show

```
ID:          HOL-SEC-244                 Status: Fixed in 0.14.2
                                          (track sec-244, 2026-11-21)
Severity:    Medium                      (Impact M: a friend's deletion of a message,
                                          reactions, DM sync pages, carried profile cards
                                          and the encrypted copy of a destruction order
                                          sent while the phone slept never reached the
                                          app, so a message its sender deleted stayed
                                          readable there, and DM catch-up brings back
                                          only part of it; Exploitability M: no attacker
                                          needed, it happens on its own on every push
                                          wake that finds such frames buffered)
Category:    Integrity (lost update) / Availability
Component:   rust/hollow_core/src/node/fetch.rs (handle_binary_frame, try_decrypt_dm,
             dm_sender_placed, channel_wake_keeps),
             rust/hollow_core/src/node/fetch_keep.rs (new),
             rust/hollow_core/src/storage/messages/fetch_kept.rs (new),
             rust/hollow_core/src/node/swarm.rs (replay on a room's members answer)
Boundary:    TB-1 (client and relay), TB-6 (the push fetch and extension process)
Traces to:   R-PU-07; CLAUDE.md "multi-device push" and "every relay frame is
             DEVICE-SEALED"
Attacker:    none required (honest traffic is lost); the fix adds a store a peer can
             fill, bounded and fair
Found:       2026-11-21 (design review of storage track S3, by reading the fetch and the
             relay's buffer hand-off; proven afterwards by
             fetch_keeps_a_durable_carried_frame_for_the_app)
Affected:    every Android and iOS build with the push fetch (the iOS notification
             extension shares it) through 0.14.1
Fix commit:  fad4026e (merged into 0.14.2 by 2ccdeb79)
Disclosure:  private; shipped in 0.14.2, no advisory drafted yet
```

## Description

When a push wakes a phone whose app is not running, its background fetch connects to the
relay, joins the waking conversation's room and reads what the relay buffered there. The
relay lets go of a room's buffered frames as it hands them to that fetch connection. The
fetch handled only direct messages, edits, DM link cards, file headers and roster notices,
and dropped every other frame it read: deletions, both kinds of reaction, DM and sibling
sync pages, carried envelopes such as profile cards, the Olm copy of a destruction order,
plaintext friend frames, frames from our own siblings, and Olm frames whose decrypt failed.
A channel wake dropped non-post direct frames in the server room the same way. None of
these reached the app afterwards. DM catch-up restores only what a friend sent and still
serves in its window (`sec244_dm_catch_up_alone_restores_a_lost_deletion_but_not_a_lost_reaction`),
never a reaction on our message or the other envelopes. Our own inbox and own-devices rooms
were not affected, since the fetch never joins them and the relay replays those without
deleting.

## Fix

The fetch keeps every durable frame it does not show (`fetch_keep::durable`: the relay lane
and not `live_only`) in a new `fetch_kept` table in the encrypted message database, and the
app replays each one through its usual receive path.

What is kept: only a frame whose seal opened against the sender's device key for our room
and route, never our own device and never a bare master id. On a DM wake the sender must be
a device the roster counts for us or for the waking friend (`fetch::dm_sender_placed`,
`resolver::is_device_of`); on a channel wake, a member in our stored server state
(`fetch::channel_wake_keeps`). A device any roster removed (`resolver::is_revoked`, checked
before any decrypt on both wakes), a blocked identity and a refused PreKey are never kept.
`fetch::try_decrypt_dm` returns `Keep::Raw` for a frame it never decrypted and
`Keep::Opened` for an Olm frame it did, since that frame's key is then spent. An opened row
holds the plaintext and the SHA-256 of the Olm body, and it commits before the PreKey session save and
the read mark (`persist_crypto_state`, `persist_olm_read`), so a crash never leaves the key
spent and the frame gone.

Bounds (`MessageStore::keep_fetched_frame`): DM rooms 384 rows and 6 MiB, server rooms 128
rows and 2 MiB, the two budgets apart; 1 MiB per frame; 30 days; one row per frame hash.
Within a budget each room is one share. A full budget evicts the oldest frame of the
heaviest sender in the heaviest room, and a room or sender that would be the heaviest with
nothing held is turned away. Rows go with their room when the friendship ends, the server is
left or the history is cleared, and expired rows are swept at node start.

Replay (`fetch_keep::KeptQueue`, swarm.rs): on a room's `members` answer, after a fresh join
or a resume, the app queues the kept rows and feeds them ahead of the relay as ordinary
relay frames, through the same checks a relay frame gets: own-echo drop, `frame_auth::open`
against the kept bytes, `roster_book::heard_from`, live-only staleness, the lane check and
every handler gate. Only the per-sender frame budget is skipped. A row is forgotten only
after its replay returned. A decrypted frame's plaintext stands in for the decrypt only
inside its own replay and only for the ciphertext it came from (`fetch_keep::opened_for`,
matched by device and body hash); `already_decrypted` still drops a repeat and the ratchet
is not saved again.

A related debug-build stack overflow found while testing (the app taking the fetch's newer
Olm session deep in a frame handler) was fixed in the same release by ba51b966; it is not a
security finding.

Tests: harness `fetch_keeps_a_durable_carried_frame_for_the_app`,
`sec244_a_resumed_app_replays_what_its_push_fetch_kept`,
`sec244_a_replay_past_the_frame_budget_lands_whole`; unit
`sec244_the_fetch_keeps_a_durable_envelope_it_does_not_show`,
`sec244_the_fetch_keeps_an_unread_durable_frame_as_it_came`,
`sec244_a_channel_wake_keeps_a_members_direct_but_never_a_post`,
`rev244_a_dm_wake_keeps_nothing_from_a_device_no_side_counts`,
`rev244_a_removed_devices_frame_is_never_kept`,
`sec244_a_channel_wake_keeps_nothing_from_a_removed_device`,
`sec244_a_prekey_session_is_saved_only_after_its_frame_is_kept`,
`only_durable_relay_lane_frames_are_kept`, `rev244_one_frame_sybils_evict_a_friends_kept_frames`,
`a_crowd_in_one_room_evicts_only_its_own_room`, `a_server_room_never_evicts_a_dm_room`,
`a_full_table_evicts_the_heaviest_sender_never_another`,
`a_sender_that_would_hold_most_with_nothing_kept_is_turned_away`,
`a_frame_kept_as_it_came_takes_the_plaintext_of_a_later_read`,
`a_rooms_frames_go_with_the_friendship_the_server_and_the_history`,
`a_kept_frame_comes_back_once_whole_and_in_order`, `a_frame_kept_past_its_time_is_gone`,
`a_kept_frame_is_forgotten_only_after_its_replay`,
`kept_plaintext_opens_only_its_own_frame_inside_its_replay`.
