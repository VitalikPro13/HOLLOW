# Rust File Transfer Handler

Covers `file_handler.rs` (file send/receive orchestration, stream completion, gossip relay), `file_transfer.rs` (chunking utilities, paths, MIME), and `image_convert.rs` (WebP pipeline, avatars, banners).

---

## file_handler.rs Overview

Orchestrates all file transfer flows: sending files in DMs and channels, receiving FileHeader envelopes, completing streamed transfers (both WSS and WebRTC), gossip relay broadcast, and WebRTC failure fallback. Every public function takes individual swarm state fields as parameters (no SwarmContext struct due to borrow checker constraints with crypto helpers).

---

## handle_send_file()

`file_handler.rs:handle_send_file()` -- Entry point for `NodeCommand::SendFile`. Handles both DM and channel file sends.

### Parameters
Receives: `peer_id` (Some for DM), `server_id`+`channel_id` (Some for channel), `file_path`, `message_id`, `message_text`, `vthumb` (video thumbnail back-reference), `override_width`/`override_height` (Dart-supplied dimensions for video previews), `album` (signed album id, bound into the v3 payload), plus the full swarm state suite (event_tx, server_states, keypair, olm, mls, ws_cmd_tx, ws_room_peers, webrtc_peers, pending_webrtc_sends, gossip_overlays).

### Step-by-step flow

1. **Read file from disk.** `at_rest::read_all` (or `media_strip::read_for_send`) on the blocking pool. The channel gates (`channel_file_send_rejection`: may post, mute, room chat off, media-only, slow mode) are asked BEFORE the read (after the size limit), so a refused voice recording or phone pick is still there to send again. Every refusal goes through `not_sent`: `NetworkEvent::FileFailed { file_id: <message id> }` with the reason, always before the first row or frame, so no peer ever holds a card for it. The FFI `send_file` goes through `send_file_after_read`: the payload carries its own oneshot (`SendFilePayload.read`, a `Result`), which `SendRead::answer` fires on every way out of `handle_send_file`. `Ok(true)` = the node needs the file no more (for a plain file only once its own copy, its rows and its frames are out; for a photo or a video with a poster at the read, before the conversion hop, whose refusal only `FileFailed` tells); `Err(reason)` = refused, the file may be sent again. A command dropped unread (the node stopped) drops the sender unfired, a DM file over the limit that our own storage node takes does the same once its `large_sends` row stands (the large pass reads it later and only `FileFailed` tells its refusal; `Err` when no row could be written), and 15 s without an answer also give `false` ("not read yet"). The composers delete a voice recording's temp only on `true`; before #181 the call returned when the command was queued, so a delete that beat the node made the send fail with "Failed to open file". The waiter rides the payload, never a map keyed by message id: a map left a stopped node's caller waiting 15 s and let two sends with one id share a waiter.

2. **Extract filename and extension.** Original name preserved for metadata; extension lowercased for MIME detection.

3. **Size limit check.** Default 34 MB for DMs (`file_transfer::DEFAULT_MAX_FILE_SIZE`). For channels, `file_size_limit` reads `max_file_size_mb` from the server's CRDT settings, which can only LOWER the send limit (HOL-SEC-270). Judged on `at_rest::plaintext_len` BEFORE the file is read (no exemption since Hollow Share was removed, Nov 2026), and again on the bytes read. On violation, emits `FileFailed`.

3b. **Mint the send stamp.** `order_us = chat_clock::next_send_stamp_us()` is taken BEFORE the conversion / video-poster hop and rides `SendFileConvertedPayload` (with `album`) into `finish_send_file`, whose `timestamp` is `order_us / 1000`. Conversions finish in any order (an animated GIF encodes slowest); stamping after them reordered an album's items.

4. **WebP conversion (image pipeline).** Reads the user's `image_quality` setting from SQLCipher (`app_settings` table) to determine `WebpQuality` tier. Then branches:
   - **Convertible images** (png/jpg/jpeg/bmp): `image_convert::convert_to_webp_with_quality()`. On failure, falls back to original bytes via `std::mem::take()` (zero-copy).
   - **WebP passthrough**: Strips metadata via decode+re-encode (`image_convert::strip_webp_metadata()`). On strip failure, takes original via `std::mem::take()`.
   - **GIF**: Converts to animated WebP via `image_convert::convert_gif_to_animated_webp()` at all quality tiers (even lossless WebP beats GIF LZW). On failure, strips GIF metadata and sends as GIF.
   - **Non-images**: Uses `std::mem::take(&mut file_data)` to move the buffer (zero-copy, no 34MB clone). Uses `override_width`/`override_height` from Dart (for video preview dimensions).

5. **Generate file ID.** `file_transfer::generate_file_id()` -- 32-char hex (16 random bytes).

6. **Determine storage mode.** `use_vault_only` is decided ONCE here and passed to `send_channel_file`: a channel file on a server of 6+ members that is not an image and not in a restricted channel (the vault never takes those). The sender keeps every file whole whatever the mode (step 7). A genuine voice note (flag, `voice_*.ogg` name, ogg, <= 8 MB), plays only from a file on disk, so Dart never vaults it (the same test, `isGenuineVoiceNote`). Members pull what the vault does not hold from the sender through the FileRequest arm's `channel_readable_by` gate. Before #181 a voice note in a 6+ server was vault-only, and a restricted channel's file there was kept by nobody (two decisions in two places disagreed): every card read "Waiting for a peer who has this file".

7. **Store file locally.** Writes to `~/.hollow/files/{file_id}.{ext}`, always. A file left to the vault keeps this copy too (0.15.3; until then it went, or was never written): a failed upload, an app closed in between or too few holders online would leave members a card nobody could serve. A poster's row also notes its whole video (`vault_ops::note_kept_video`, wiki `rust_vault`). A failed write (full disk) refuses the send (`Failed to save the file: ...`): everyone who misses the live stream pulls from this copy, and until 0.15.3 the post went out anyway as a card that could never load.

8. **Save file metadata to DB.** `MessageStore::insert_file_metadata()` with context type "dm" or "channel" and context ID formatted as `server_id:channel_id` for channels, then `mark_file_complete()`. Either failing deletes the copy and refuses the send like a failed write: an ask finds the copy by this row alone.

9. **Emit sender-side FileCompleted.** Emits `NetworkEvent::FileCompleted` for every file, vaulted ones too, so the sender's UI reloads from DB and picks up the real width/height/videoThumb. Without this, the sender's optimistic FileAttachment built by `addFileMessage` in Dart would be stuck with wrong dimensions. Receivers already get this via the stream-receive code path.

10. **Sign the message.** Uses `sign_message_versioned()` over the canonical payload (v3 when `album` is set), binding mid, file_id, order_us and album exactly as they ride the envelope, `FileHeaderPayload` and the stored row. Text is `[file:{file_id}]` if `message_text` is empty. DMs sign with context=recipient, channels sign with context=`{sid}:{cid}`.

11. **DM path** (`peer_id` is Some):
    - Builds `MessageEnvelope::DirectMessage` with `file_id`.
    - Stores text message in DB via `MessageStore::insert()`.
    - If Olm session exists with peer: sends encrypted message envelope.
    - If peer is reachable (`peer_is_reachable()`): AES-encrypts file data (`vault::pipeline::aes_encrypt()`), writes ciphertext to temp file `.stream_send_{file_id}.tmp`, sends `MessageEnvelope::FileHeader` via Olm (carries AES key securely), then streams encrypted bytes via `stream_to_peer()`.
    - If peer is offline, the `file_id` is in the message -- sync will request it later.

12. **Channel path** (`server_id` + `channel_id` are Some):
    - Builds `MessageEnvelope::ChannelMessage` with `file_id`.
    - Stores text message in DB via `MessageStore::insert_channel_message()`.
    - Sends text message via MLS single encrypt + relay fan-out to all reachable members.
    - **Vault-only optimization:** When `use_vault_only` (the caller's decision, step 6), calls `pipeline::aes_generate_key_nonce()` to generate only the key+nonce WITHOUT encrypting the file. Skips temp file write entirely. The actual encryption happens later in the vault upload path (`crdt.rs`).
    - **Normal path:** AES-encrypts file data via `pipeline::aes_encrypt()`, writes ciphertext to `.stream_send_{file_id}.tmp`.
    - Builds `MessageEnvelope::FileHeader` with AES key/nonce.
    - Broadcasts FileHeader via MLS (`send_mls_broadcast()`) or Olm fallback.
    - **Binary streaming decision:**
      - `use_vault_only`: Skip streaming (vault shards distribute separately; a voice note is pulled from the sender's own copy). No temp file created.
      - Gossip overlay exists: Gossip broadcast to neighbors. Sends `BroadcastMeta` via MLS, then `broadcast_to_gossip_neighbors()`.
      - Small server (no gossip): Full replication -- stream to each reachable member via `stream_to_peer()`.

---

## handle_request_file() and the pending ask table (node/file_asks.rs)

`file_handler.rs:handle_request_file()` -- Handles `NodeCommand::RequestFile` (the Download button, the DM chat-open sweep, the channel viewport sweep). Since 2026-09-05 ("honest file card states", tmp.txt item 1, memory `project_file_card_honest_states`) it is the front door of the asker-side PENDING ASK TABLE: whenever we hold a row for the file it upserts a `PendingFileAsk` (context read off OUR row: DM counterparty master, or server+channel; plus the sender master; ONE store open, raw-key SQLCipher so cheap) and dispatches to ONE holder. Without a row (a guest pull) it keeps the old single direct send.

**Multi-device (CRITICAL):** `peer_id_str` is the conversation MASTER, which no socket authenticates as. Candidates are DEVICE ids (`crypto_handler::online_devices_for`), ascending, and exactly ONE is asked at a time: every holder re-encrypts its stream with its OWN random AES key, the receiver keeps one FileHeader key, so two parallel streams can only fail AES-GCM decrypt and loop (the old "stuck at 16.2/16.2 KB" bug).

**Candidate order** (`file_asks::ask_candidates`): the explicit device from the command when live; DM = the counterparty's online devices, then our own online siblings (fanned the same bytes at send time); channel = the sender's devices, asked first and UNCHECKED (the poster held the bytes; its `FileRequest` arm gates, so an ask for a channel we no longer see or a server we left gets silence), then `channel_holder_candidates()` (the renamed `channel_fallback_holder`: every online device of a member that passes `channel_readable_by`, the ONE home of that predicate at candidate choice; every responder gates again), then our own other online devices (sr-t0: after a deletion nobody else gives a member the file; outside the 4 holders, and their miss neither names anybody nor turns the card to `gone`, `PendingFileAsk::last_resort`). Caps: 256 asks, 4 holders per connection, 8 dispatches per sweep, `FILE_ASK_TIMEOUT_SECS` 15 (1 under cfg(test)).

**Every dispatch RE-STAMPS `requested_file_receipts` and clears `declined_file_ids`.** The receipt is cleared on `WsEvent::SessionLost` and CONSUMED at header time, so a retry that did not re-stamp would have its own answer refused by the auto-download gate, which is exactly the silent failure the table exists to end. The harness bounces the asker's socket between the command and the retry to make this load-bearing.

**A refused answer never ends the pull.** The Olm header arm only peeks at the receipt while it judges; the receipt is spent and the ask retired (`file_asks::retire`) only once every gate passed (`file_header_refused`, the claim check, the m1 card rule `file_commit::card_mid_refused`, the card gate `header_meta_judged`, size, mute, channel, media-only, block).

**Cards under an m1 id are their author's (HOL-SEC-300).** `file_commit::card_mid_refused` runs on the Olm (K1, swarm), MLS (K2, `handle_envelope_file_header`) and push (K3, fetch `handle_file_header`) FileHeader arms and in `synced_file_meta` (K4: sync, DM sync, peek): a card under an m1 id lands only when the id names the card's author (`header_card_author`: the committed author, else the sender's master) in the card's context (`header_card_context`: the channel, or in a DM our master unless the card is ours). So the author's vault relink and shards-bundle relink (every card under the mid the creator's) land (`s300_a_file_card_under_another_authors_id_is_refused_and_the_vault_relink_lands`). A SIBLING's DM header names no recipient: K1 files its card under the conversation of the row it hangs under, which the companion DM (sent first, with `convo`) already landed; with no held row it falls back to the sender's master (`a_siblings_dm_card_files_under_the_friend`). A refused answer writes no card and registers no key, so its stream parks as an undecryptable early temp (bounded, `MAX_EARLY_STREAMS_PER_SENDER`); the ask stays in flight with that holder in `asked`, and the retry sweep moves it to the next holder after `FILE_ASK_TIMEOUT_SECS` (nobody left = the card hears `waiting`; a holder appearing later is asked). Before 0.14 round 2 the receipt and ask went first, so one refused answer ended the pull with no event (harness `t14_a_wrong_proof_answer_is_refused_and_the_pull_goes_on`, order guard `file_header_gate_stays_wired`).

**The negative answer.** The FileRequest RESPONDER (swarm.rs) answers `HavenMessage::FileUnavailable { file_id, reason: gone | expired }` (`file_unavail`; like `file_req` it rides the Olm lane, `olm_lane::carry`, since 2026-09-28, so the relay reads no file id) ONLY after the same entitlement gate the positive answer passes and only when a row exists; blocked, unknown id and non-entitled requesters keep getting silence (an answer to "unknown" would let a stranger tell "holds a row for X" from "does not": a membership leak). Not servable = `expired_at` set, `disk_path` None, the read fails, or the file is over the send limit by its recorded size or its bytes on disk, judged before a relay place is taken and before the read (`file_unservable`, then `servable_file_bytes` judges the length read again; reason `too_large`, counted as gone by the asker; an old Hollow Share download, HOL-SEC-270). Judging before relay admission matters: an over-limit file asked while the asker's relay places are full would otherwise sit as a silent `Busy` instead of ending the ask. A channel file's positive answer header carries the card's kept device proof (`meta_dev`, from `files.meta_dev`): the asker judges that header with `header_meta_judged` like a live one, so past the server's cut a proof-less answer is refused and the bytes never land (0.14 fleet `fleet_channel_file_catchup` G3, `fleet_file_card_states` G4). A 0.13 holder serves no proof: when the asker asked that holder and keeps a proof for the file, it judges the answer by its own proof, which counts only when it signs the answer's exact card (`header_meta_judged(.., pulled)`); a carried proof is always judged alone, and a holder whose proof fails is refused like any other.

**A share per asker, and a queue (0.15.3, `node/file_serves.rs`, wiki `security_write_gates` §117).** Every answer stands encrypted in `files/` until its lane has taken it, and a data channel that takes nothing never does. So one identity gets 64 files and 408 MB at a time over both lanes, 8 of its 16 places on the relay (the rest are for vault shards, which have a share of their own on the data channels), and all answers together 1,088 MB on the data channels; past that total an answer rides the relay. What does not fit WAITS on the holder (`WaitingFileAsks`, in `ShardAsks.files`): an asker is told nothing, its ask table moves on after 15 s and never asks the same device again on that connection, so silence would leave its card at "waiting" for good. That is what happened over the relay up to 0.15.2, from the 17th picture on. The swarm loop hands a waiting ask back to the `FileRequest` arm once there is room, two a turn, so every gate runs again; the header it then sends is taken as the answer to a pull for 300 s after the ask, and later as a push the auto-download gate judges (a file the media budget took still lands while the tap's ask is in the table). The queue also takes back an answer cut short, since that asker holds our header and turns to nobody else: one its data channel dropped while the relay had no place or the device was away (`dropped`), and one whose relay stream was displaced or ended by its device's fresh session (`RelayEntry.asked`, `take_back`, each loop turn). An ask waits as long as its asker is here or has anything on its way from us, and 10 min past that. Never bound it by who else is online: a member who may read the channel rarely has the file, and the asker who hears "gone" there never returns to us. A file comes back five times for one ask, over both lanes, and is dropped then: a device that reconnects on purpose would otherwise have us encrypt and write it for ever. An asker who did get the file elsewhere meanwhile is sent it again (nothing on the wire tells us).

**Whose turn it is.** Only a NEW ask may displace a relay stream; one that waited or was dropped displaces nobody, else the queue keeps cutting files off to send others. A file is displaced at most once. Turns go to whoever has least on its way and, among equals, was served longest ago: with more askers than the relay has room for, several always have nothing on their way, and by the age of their asks a newcomer's picture waited behind hundreds of files. The relay's next room is kept for the first one it has no room for, so small files of a heavy asker never keep a big one of an asker with nothing from starting. An ask that waited also leaves room for the shards one video asks an author for at once (4 places, 45 MB), because the queue otherwise keeps the relay full and a refused shard ends the video. That costs a single asker no time: the uplink is never idle while anything waits. The price: that asker waits for running streams to end where, before, it displaced one at once, but only when every stream of the heaviest asker was displaced before.

**Non-members get silence (HOL-SEC-194, 0.14; public channels removed in 0.14.4):** the channel arm serves only a member who may read the channel (`crypto_handler::channel_readable_by` = `is_member` AND `can_see_channel`, no public carve-out); anyone else asking for any channel file, a deleted post's included, gets silence, never bytes and never `file_unavail`. **A deleted post's file (sr-t0, 0.16):** past that gate a member hears `gone`, and only our own identity's other devices are served; the asker's walk ends in the ordinary `gone` card. DM files are not judged by it. A read failing because a concurrent write retired the key no longer reads as "gone" (the at-rest race below, 9dca9022).

**Ingest (`file_asks::handle_file_unavailable`)**: HARD DROP unless the sender device is in the ask's `asked` set (the asset rail's asked-set rule). `gone` clears `in_flight` and rotates to the next candidate; nobody left = the card hears `gone` naming the sender's master (when one of its devices answered) else the last answerer. `expired` is verified LOCALLY first (channel row, our CRDT `retention_files` parses to days, our row's `created_at` past the window) before `mark_file_expired` on our own row; otherwise it is downgraded to `gone`. Wiki `security_write_gates` has the row.

**Retry points:** `PeerJoined` (a DM counterparty device or own sibling, or a member of the ask's server room), `RoomMembers` (every ask whose candidate list is now non-empty), the `asset_retry_timer` tick (a stale `in_flight` is a silent miss from an old client or a dropped frame: rotate, and announce `gone`/`waiting` when nobody is left; also retires asks whose row completed by another route), `Disconnected` (keep every entry, clear `asked`/`negatives`/`in_flight`). A settled ask keeps its entry so a newly joining device re-walks it; an explicit RequestFile on a settled ask resets the walk (the user asking again). The answering FileHeader (the explicit-pull path in `handle_incoming_request`) retires the ask.

**Cancel (`NodeCommand::CancelFileRequest` / FFI `cancel_file_request`, 2026-09-06):** the hover bar mirrors the card, so "Stop waiting for this file" calls `file_asks::cancel`, which drops the pending ask AND the file's `requested_file_receipts` entry. The receipt goes on purpose: an answer already on its way then arrives as an ordinary unsolicited push and the size cap plus the auto-download gate judge it as one. `declined_file_ids` is untouched (it records what the SETTING did to a push, not what the user did to a request), and a header already held is marked `stopped` and loses its tap (`note_stopped`, as "Clear downloads" does through `ForgetFileAsks`), so its cut stream is not asked for again and a late header refills no evicted file. Nothing is emitted because Dart clears the card on the tap and an event would race it. Guard test `cancel_file_request_drops_the_queued_ask_and_its_receipt` (the holder returning proves the queue is gone; the refused answering header proves the receipt is).

**Events to Dart:** `NetworkEvent::FileAvailability { file_id, state, peer_id }`, state `requesting` | `waiting` | `gone` | `expired`, `peer_id` the MASTER the state is about. Dart's `lib/src/ui/chat/file_card_status.dart` is the single decision point for caption + control on every file surface.

**Evicted (S10, 0.16).** The media budget (`node/media_budget.rs`) may take the bytes of a server file another member posted: the row keeps its card with `evicted_at` set (in `FILE_COLS`, `StoredFileInfo.evicted_at`), `NetworkEvent::MediaEvicted { file_ids }` (64 per event) makes Dart drop the transfer state and reload the chat. The card says "Removed from this device to save space" with a Download control only while nothing is live on the row (expired and the availability captions win). Only a tap refills it: receipts are `file_asks::FileReceipt { at, tapped }`, both header arms call `evicted_refill_refused`, the swarm drops a non-tapped `RequestFile` / `RequestPublicFile` for an evicted row, and an evicting holder answers `gone`. Wiki `security_write_gates` §106.

**Retention unit bug fixed the same day:** `files.created_at` is MILLISECONDS (`order_us / 1000`), the sweep's cutoff is SECONDS, so `find_expirable_channel_files` never matched and channel-file retention had never fired. It now normalises units and also returns never-fetched rows (marked, not deleted); every `get_missing_*` query skips `expired_at IS NOT NULL`.

Guard tests: `dm_file_request_gets_honest_gone_answer_when_holder_lost_bytes`, `dm_file_request_waits_for_offline_holder_then_fetches_on_return`, `file_unavailable_from_unasked_device_changes_nothing`, `file_unavailable_never_answers_a_non_entitled_requester`, `channel_file_request_rotates_to_next_holder_after_gone`, `expired_answer_is_verified_locally_before_marking_our_row`, `retention_query_includes_never_fetched_rows`, `cancel_file_request_drops_the_queued_ask_and_its_receipt`, plus the older `channel_file_request_reroutes_to_online_holder_when_sender_offline`. Fleet: `scripts/fleet_file_card_states.ps1`.

**`online_devices_for` legacy note (2026-07-16):** the helper keeps the bare master in its result when the master id itself IS a live room socket (legacy pre-multi-device identity, device == master). It used to strip it unconditionally, so fan-outs without a raw-id fallback, including `replicate_channel_file_full`, silently skipped legacy members entirely (channel file bytes never streamed to them). See memory `feedback_online_devices_for_legacy_master`.

---

## stream_to_peer()

`file_handler.rs:stream_to_peer()` -- Routes file/shard data from a file on disk to a peer. Prefers WebRTC data channel if peer is in `webrtc_peers` set; falls back to WSS relay binary frames. `rides_relay` decides: also the relay while the same transfer still stands on the channel, and for an ANSWER (rank Member) once all answers fill the data channels' total (`file_serves::channels_full`). For WebRTC: emits `NetworkEvent::WebRtcSendFile` (Dart handles the actual data channel send), stores in `pending_webrtc_sends` for fallback on failure. For WSS: calls `ws_stream_transfer::ws_stream_send()`.

### Sender-side temp cleanup (`.stream_send_*.tmp`, fixed 2026-06-22)

A file send AES-encrypts the plaintext into a `.stream_send_{file_id}*.tmp` ciphertext in `files/` purely to feed the byte stream. This temp's lifetime is "long enough to stream to whoever is ONLINE now" — offline members are skipped (`online_devices_for` returns nothing) and re-fetch a freshly-encrypted copy on demand later via the swarm.rs re-serve path. Previously the temp was only deleted on `WebRtcTransferComplete`; the WSS-relay branch (`ws_stream_send`, which reads the whole file synchronously before returning) never deleted it, so every WS-relay send (incl. send-to-fully-offline-server) leaked a duplicate, doubling on-disk usage. Fix: after the awaited WS-relay stream completes, delete the temp **unless** `pending_webrtc_sends` still holds `file_id` (a concurrent WebRTC send owns it and removes it on completion). Applied in 3 send paths — DM (`file_handler.rs` ~462), small-server <6 member loop (~745), and the swarm.rs file re-serve (~9324). The gossip (6+ image) path keeps the temp (handed to an async Dart `GossipRelayFile` event; cleaned via `WebRtcTransferComplete`). Vault-only (6+ non-image) and share-backed sends write no temp. **Backstop:** a boot-time sweep in `swarm.rs` (right after `pending_webrtc_sends` is declared) deletes any orphaned `.stream_send_*`/`.stream_shard_*` left by a crash/prior run — safe because no transfer can be in flight at startup. The Storage dashboard's `dir_size_bytes` (api/storage.rs) skips these temps so an in-flight send never inflates the reported total.

## stream_to_peer_bytes()

`file_handler.rs:stream_to_peer_bytes()` -- Routes data from an in-memory buffer to a peer. Same routing logic as `stream_to_peer()`. For WSS: streams directly from memory via `ws_stream_transfer::ws_stream_send_bytes()` (no disk write). For WebRTC: writes a temp file (Dart needs a file path) then emits `WebRtcSendFile`. Used by vault_ops.rs for shard distribution to eliminate the write-then-read disk round-trip (~44MB saved per vault upload).

---

## handle_webrtc_transfer_complete()

`file_handler.rs:handle_webrtc_transfer_complete()` -- Handles `NodeCommand::WebRtcTransferComplete`. Called when Dart reports a completed WebRTC binary transfer. Constructs a `StreamRequest` from the temp file path, then delegates to `handle_completed_stream()`. After completion, checks gossip overlays for pending relay -- if a relay exists with TTL > 0, forwards the file to gossip neighbors via `broadcast_to_gossip_neighbors()`.

---

## handle_webrtc_send_complete()

`file_handler.rs:handle_webrtc_send_complete()` -- Handles `NodeCommand::WebRtcSendComplete`. Cleans up after a successful send: removes the entry from `pending_webrtc_sends`, deletes temp `.stream_send_*` files.

---

## handle_webrtc_transfer_failed()

`file_handler.rs:handle_webrtc_transfer_failed()` -- Handles `NodeCommand::WebRtcTransferFailed`. Removes the peer from `webrtc_peers`. Two retry paths:
- **Sender-side:** If the transfer is in `pending_webrtc_sends`, retries via `stream_to_peer()` (WSS relay fallback), once it is judged again: an asked file's post may have been deleted or its server refused by the relay since (`withheld_from`), a shard goes by the rules of a new ask (`shard_repeat_refused`, from `WebrtcSend::shard_of`); refused = the temp goes and nothing is sent. A dying channel fails every file on it at once, more than the relay takes, and often dies with its peer's relay session: an answer to a `FileRequest` (`WebrtcSend::asked_file`) is judged first by `WaitingFileAsks::dropped`, and one with no relay place or an absent device drops its temp and waits as an ask, to be answered afresh by the `FileRequest` arm. The asker takes that second header because it still holds the first one from the same device (`pending_file_streams`), however long it waited. Up to 0.15.2 those files were dropped after their header had gone out, so their cards stayed on loading.
- **Receiver-side:** its parked bytes go, and a file whose held header names the transfer is marked `lost`: `push_repair` asks for it again through the ask table, within the rules of every re-ask (0.15.3; it used to send a raw `FileRequest`, also for a file the person had stopped).

---

## Relay stream liveness and re-asks (0.14, 58c79ce8)

A relay file stream is never judged dead by presence: the relay reports a sender gone while its session only waits in grace or is hidden. `reask_dead_file_streams` ends a stream only when no frame follows the sender's return from a session gap, or when it is quiet past its stall cutoff; the partial bytes go and the file is asked for again, as a Download press would. Only a file still wanted is re-asked: one somebody asked for (up to 0.15.2 such a file never came back once its header was here, and its card stayed on loading), or a push the auto-download gate let in, a channel's only while that channel is on screen, also after an earlier re-ask of ours (`header_is_push`). "Stop waiting" and a declined push stay so: `CancelFileRequest` marks the held header `stopped`, so nothing asks for it again and a header that comes all the same is judged by the gate as a push (`stream_let_in`). `reask_refused` leaves out a file that is expired or deleted here, or in a channel this device may not read or does not show (age gate, NSFW), one the media budget took unless a tap let its stream in, and a node-only one. A direct message's file with a storage node behind it is asked of the node first, and not at all while the node fills it (`blob_fill::fills`). Between two presses a file is asked for again at most five times (`FILE_STREAM_REASKS`), since each time its holder sends the whole of it; a press starts the count anew, and a file riding the sender's live data channel is never asked for again over the relay. A re-asked file streams whole under its fresh key and the receiver starts that stream over, so old bytes never prefix new ones. Frames name only the stream id, so the receiver cannot tell the old stream's chunks from the new one's: the SENDER keeps them apart. A stream replaced while it was reading its next chunk sends nothing more, because every chunk leaves only while its stream still holds its place, checked under the lock its successor takes the place under (`ws_stream_transfer::send_while_placed`); a 0.14.0 sender can still slip one late chunk in, which fails the GCM check and costs a re-ask. `header_is_push` decides push vs answer (a header answering our ask is no push, nor any later copy of it). A data-channel send that fails falls back to the relay from its own temp, or for an asked file with no relay place waits its turn (`handle_webrtc_transfer_failed`), at the rank it was admitted at (`RelayRank`: Member, or Own outside the caps; the Guest rank went with public channels in 0.14.4). Debug only: `<data dir>/debug_files_relay_only` forces the relay lane for LAN fleet runs.

## handle_completed_stream()

`file_handler.rs:handle_completed_stream()` -- Core handler for completed stream transfers. Dispatches on `StreamKind`:

### StreamKind::File
1. Looks up `PendingFileStream` by file_id.
2. Reads ciphertext from temp file.
3. AES-256-GCM decrypts using the key/nonce from the PendingFileStream.
4. Writes plaintext to `~/.hollow/files/{file_id}.{ext}`.
5. Marks file complete in DB (`MessageStore::mark_file_complete()`).
6. Emits `NetworkEvent::FileCompleted`.
7. Cleans up temp file.
8. **Early arrival handling:** If no PendingFileStream exists (WebRTC bytes arrived before FileHeader), saves the temp file in `early_file_streams` (`EarlyStreams`) for later processing when the FileHeader arrives. Past 16 per sender the oldest is evicted; its stream id is remembered, so its header is asked for at once when it comes (`push_repair`).

### StreamKind::Shard
1. Looks up `PendingShardStream` by `{content_id}:{shard_index}`.
2. Reads shard bytes from temp file.
3. Stores shard via `ContentStore::store_shard()`.
4. Emits `NetworkEvent::ShardStored`.
5. **Vault download trigger:** If a `pending_vault_download` exists for this content_id, attempts reconstruction. Loads manifest, collects available shards, checks if `available >= k`. If so, reconstructs file via `vault::pipeline::reconstruct_file()`, writes to vault cache, emits `VaultDownloadComplete`. Otherwise, re-inserts the pending download entry.

---

## handle_envelope_file_header() (MLS channel path)

`file_handler.rs:handle_envelope_file_header()` -- Handles `MessageEnvelope::FileHeader` received via MLS decryption in the channel path.

### Size check
Every header is judged against `file_size_limit` (the server's `max_file_size_mb` where it is lower than the send limit; `mls_file_header_exceeds_cap` -> `header_size_refused`); an explicit pull is judged against the send limit, so a limit lowered later never strands an old file and a raised one lifts nothing (HOL-SEC-270). An older client's `share_ref` key is ignored at parse.

### Flow
1. Logs the FileHeader.
2. Explicit-pull receipt check (`requested_file_receipts.get(fid)`, 300s TTL) — a matching receipt bypasses the auto-download gate and is held to the send limit.
3. Size validation, the mute and media-only drop, then the card gate (`header_meta_judged`, no kept-proof borrowing: a push is never an answer we asked for). Only now is the receipt spent and the decline pin cleared: a refused push used to spend them, so the asked holder's answer then met the auto-download gate and was declined (unit `a_refused_mls_push_keeps_the_pull_receipt`, order guard `file_header_gate_stays_wired`). The MLS arm keeps no ask table, so it never ends an ask; the retry sweep retires one whose bytes landed.
4. Saves file metadata to DB (`insert_file_metadata()`).
5. **Auto-download gate (issue #41):** `auto_ok = explicitly_requested || pending_file_streams.contains_key(fid) || auto_download_allows(size, name, "server:{sid}", voice)`. When gated: fid → `declined_file_ids`, early-arrival temp deleted, `FileFailed { error: "auto_download_off" }` emitted (Dart pins the bubble on its Download button), NO stream registration.
6. **PendingFileStream registration:** When `auto_ok` and AES key/nonce are present, registers a `PendingFileStream` for binary stream completion.
7. **Early arrival check:** If an early file stream exists (WebRTC bytes arrived before header), immediately processes it via `handle_completed_stream()`.
8. Emits `NetworkEvent::FileHeaderReceived`.

---

## Auto-download gate (issue #41)

Config global lives at the top of `file_handler.rs`: `AutoDownloadConf { threshold_mb, overrides }` behind a `OnceLock<Mutex<_>>`, default ON (`AUTO_DOWNLOAD_DEFAULT_MB` = the send limit in MB, 34) until Dart pushes via the `set_auto_download_config` FFI (api/network.rs, runtime-effective). The setting is a plain on/off switch since nothing over 34 MB can be sent: Dart pushes 34 or 0, and an old stored size reads as on (`auto_download_mb_from_setting`, also the push fetch's reading). `threshold_mb == 0` = off. Overrides keyed `dm:{master}` / `server:{server_id}`; `false` = never auto, `true` = auto even when global is 0 (falls back to 34). Helpers: `global_auto_download_mb()`, `effective_auto_download_mb(context_key)`, `auto_download_allows(size, file_name, context_key, voice)` — voice messages exempt via the header's `voice: bool` flag (0.9.4+, from the `send_file` FFI `is_voice` param) OR the legacy filename pattern `is_voice_message_name()` (`voice_*.ogg` recorder temp basename / `"Voice message.ogg"`; the Dart twin is `isVoiceMessageFile` in settings_provider.dart — gated Dart sweeps still pull voice files).

The gate applies to PUSHED streams only (metadata always lands so the card renders). Pull paths (DM/channel sweeps) are gated in **Dart** before any request is made. The FCM background-fetch node loads the same config from the SQLCipher settings table at fetch start (`fetch.rs::load_auto_download_conf_from_settings`) and gates its inline-image write. Event-loop state: `requested_file_receipts` (explicit pulls; cleared on WS disconnect) and `declined_file_ids` (RAM, survives reconnect). Declined bytes that arrive anyway are deleted at BOTH stream-completion entry points (WsEvent::BinaryDirect intercept + WebRtcTransferComplete arm) with a `FileFailed("auto_download_off")` emit; the 500ms stream-progress poll also skips declined fids.

**Sender-side pre-negotiation (0.9.4):** each device advertises its effective threshold to DM peers via `HavenMessage::AutoDownloadPref { mb }` over the Olm lane — on `is_new` DM-room join (both PeerJoined and RoomMembers paths, `advertise_auto_dl_pref_to_peer`) and re-broadcast on config change (`set_auto_download_config` enqueues `NodeCommand::ReadvertiseAutoDlPref` → `advertise_auto_dl_pref_to_all`). Counterparty devices get `effective("dm:{their_master}")`; own siblings get the global. The receive arm clamps to 0..=2048 and stores into `peer_auto_dl: HashMap<device, u32>` (swarm local, cleared on `WsEvent::SessionLost`). `send_dm_file_to_device` consults it via `receiver_pref_declines()`: gated live target → metadata-only header (no AES material, no bytes on the wire); gated offline image → companion envelope + metadata-only card instead of inlined bytes. Voice bypasses. No advert (old client / server-room-only peer) → push as before; the receive gate stays as enforcement.

**A pushed stream cannot be cancelled mid-flight:** `ws_stream_send` queues the whole file into the unbounded WS command channel within one event-loop turn — no decline signal can beat it, which is why no FileDecline wire variant exists (pre-negotiation prevents the push BEFORE it starts instead). See memory `project_autodownload_gate`.

**Envelope-borne thumbnails (`FileHeaderPayload.thumb`, `files.thumb_b64`):** images carry a ≤32 px lossy WebP blur placeholder (generated from the ORIGINAL bytes in `convert_image_for_send`); videos carry a CRISP poster — Dart passes the ffmpeg-extracted frame via `send_file(posterBytes:)`, `spawn_video_poster_encode` re-encodes it 400→320→256 px until ≤24 KB (`encode_video_poster`), and the poster's aspect-true dims double as the header w/h fallback when the ffmpeg probe yielded none. `accept_header_thumb(thumb, img, mime)` is the ONE receive filter (img OR `video/*` mime, 48 KB b64 cap) used by every ingest path (Olm arm, MLS twin, 3 sync batches via `SyncFileMetaItem.thumb`, fetch node). Persisted via the `insert_file_metadata` UPSERT (COALESCE — a thumb-less re-header never blanks it) → `StoredFileInfo.thumbB64` → `FileAttachment.thumbB64`; also on `FileHeaderReceived.thumb_b64`.

---

## DM FileHeader handler in swarm.rs

`swarm.rs` -- Handles `MessageEnvelope::FileHeader` received via Olm decryption in the DM path, mirroring the MLS path:

1. **Size check:** `header_size_refused` against the server setting (`file_size_limit`: the send limit for a DM, the server's limit where lower; the send limit for an explicit pull).
2. **Auto-download gate** (context key `dm:{master}` / `server:{sid}`), mirroring the MLS arm; the inline-image (0x08 relay-buffered) branch stores the sentinel MESSAGE row regardless but drops the ciphertext when gated (manual download re-pulls from the sender). No companion DM announces that row, so the arm emits `MessageReceived` itself, after `FileHeaderReceived`, only when its insert made the row and never for a sibling's copy (filed as ours).
3. **PendingFileStream registration:** `if auto_ok && let (Some(ak), Some(an)) = (aes_key, aes_nonce)`.
4. Emits `FileHeaderReceived`.

---

## FileChunk (deleted 2026-09-27)

`MessageEnvelope::FileChunk` had no sender and wrote chunks for any file id with no check, so a single chunk could mark a received file complete as an empty file. The type, both arms and `handle_envelope_file_chunk` are gone (HOL-SEC-022); a frame of it fails to parse. Every FileHeader arm now runs `file_header_refused` and `file_bytes_on_disk` first (wiki `security_write_gates` §14).

## handle_envelope_broadcast_meta()

`file_handler.rs:handle_envelope_broadcast_meta()` -- Gossip relay tree metadata. Validates TTL (capped at `MAX_BROADCAST_TTL`), marks broadcast seen in the gossip overlay, and registers a pending relay if TTL > 0 and origin is not local peer. The actual relay happens in `handle_webrtc_transfer_complete()` after the file bytes arrive.

---

## broadcast_to_gossip_neighbors()

`file_handler.rs:broadcast_to_gossip_neighbors()` -- Sends a file to all gossip overlay neighbors (minus optional exclude peer). Gets relay targets from `GossipOverlay::get_relay_targets()`. For each target with a WebRTC data channel, emits `NetworkEvent::GossipRelayFile` (Dart sends via data channel with broadcast header). Peers without data channels are skipped.

---

# file_transfer.rs -- Chunking Utilities

## Constants

- `DEFAULT_MAX_FILE_SIZE`: 34 MB (34 * 1024 * 1024). Hard cap on the default relay.

## generate_file_id()

`file_transfer.rs:generate_file_id()` -- Generates a 32-char hex file ID from 16 random bytes via `getrandom`. Same format as message IDs.

## files_dir()

`file_transfer.rs:files_dir()` -- Returns `~/.hollow/files/`. Creates the directory if missing.

## write_chunk()

`file_transfer.rs:write_chunk()` -- Writes a single chunk to `{files_dir}/{safe_id}.chunk.{chunk_index}`.

## assemble_file()

`file_transfer.rs:assemble_file()` -- Reads chunk files 0..total_chunks in order, concatenates to the final path, then cleans up chunk files.

## sanitize_path_component()

`file_transfer.rs:sanitize_path_component()` -- Security: strips all non-alphanumeric characters from file IDs and extensions to prevent path traversal attacks. Used by `chunk_path()` and `final_file_path()`.

## final_file_path()

`file_transfer.rs:final_file_path()` -- Returns `{files_dir}/{safe_id}.{safe_ext}`. Both components are sanitized.

## mime_from_ext()

`file_transfer.rs:mime_from_ext()` -- Maps file extensions to MIME types. Covers: png, jpg/jpeg, gif, bmp, webp, svg, mp4, webm, mp3, ogg, wav, pdf, zip, txt. Unknown extensions map to `application/octet-stream`.

## is_image_mime()

`file_transfer.rs:is_image_mime()` -- Returns true if MIME starts with `image/`.

---

# image_convert.rs -- WebP Image Pipeline

## WebpQuality Enum

Three user-configurable tiers stored in `app_settings`:

| Tier | Setting string | WebP mode | Quality value | Use case |
|------|---------------|-----------|--------------|----------|
| Lossless | `"lossless"` | Lossless WebP via `image` crate | N/A | Pixel art, screenshots with tiny text, diagrams |
| Balanced | `"balanced"` (default) | Lossy WebP via `webp` crate | Q=50 | Photographic content, ~95-98% smaller than PNG |
| Small | `"small"` | Lossy WebP via `webp` crate | Q=30 | Low-bandwidth situations, noticeable on gradients |

- `WebpQuality::from_setting(s)` -- parses from DB string; unknown/missing falls back to Balanced.
- `WebpQuality::as_setting()` -- serializes for DB storage.
- Default impl returns Balanced.

## should_convert_to_webp()

`image_convert.rs:should_convert_to_webp()` -- Returns true for: png, jpg, jpeg, bmp (TIFF has no image MIME and is cleaned in place by `media_strip`, HOL-SEC-277). GIFs excluded (handled separately for animation). WebP excluded (already encoded).

## convert_to_webp_with_quality()

`image_convert.rs:convert_to_webp_with_quality()` -- Main entry point for the user-configurable image send pipeline. Preserves original dimensions (no resize).
- Lossless: delegates to `convert_to_webp_lossless()` (uses `image` crate's WebP writer).
- Balanced/Small: decodes via `image` crate, converts to RGBA8, encodes via `webp::Encoder::from_rgba()` at Q=50 or Q=30.
- Returns `(webp_bytes, width, height)`.

## convert_to_webp_lossless()

`image_convert.rs:convert_to_webp_lossless()` -- Decodes any supported image format, writes as lossless WebP via `image::ImageFormat::WebP`. ~20-40% smaller than PNG.

## convert_to_webp_preview()

`image_convert.rs:convert_to_webp_preview()` -- For link preview thumbnails and small preview images. Always lossy Q=50, resized so max dimension is `max_dim_px` (preserves aspect ratio, Lanczos3 filter). NOT affected by user quality setting. Returns `(webp_bytes, width, height)`.

## convert_gif_to_animated_webp()

`image_convert.rs:convert_gif_to_animated_webp()` -- Converts animated GIF to animated WebP. Uses `image::codecs::gif::GifDecoder` for frame extraction, `webp_animation::Encoder` for output.

- Decodes all frames via `GifDecoder::into_frames().collect_frames()`.
- Encoding config per quality tier: Lossless uses `EncodingType::Lossless`, Balanced uses Lossy Q=50, Small uses Lossy Q=30.
- Frame delays preserved with browser convention: delays < 20ms treated as 100ms (matching `animated_gif_image.dart`).
- `encoder.finalize(timestamp_ms)` produces the WebP bytes.
- Returns `(webp_bytes, width, height)`.

## strip_webp_metadata()

`image_convert.rs:strip_webp_metadata()` -- Strips EXIF/XMP metadata from WebP by decoding to pixels and lossless re-encoding. Used for WebP passthrough in the send pipeline to remove privacy-leaking metadata.

## strip_gif_metadata()

`image_convert.rs:strip_gif_metadata()` -- Strips metadata from GIF without re-encoding (preserves animation). Manual binary parser that:
- Copies: Header, Logical Screen Descriptor, Global Color Table, Image Descriptors, Local Color Tables, LZW data, Graphic Control Extensions, NETSCAPE2.0 Application Extension (animation loop control).
- Strips: Comment Extension blocks (0xFE), non-NETSCAPE Application Extension blocks (EXIF, XMP, ICC profiles).
- Returns the original bytes if the file does not start like a GIF; one cut inside its 13-byte header or its global colour table refuses (HOL-SEC-304); a block it keeps (unknown extension, NETSCAPE) that runs past the end refuses the whole file (HOL-SEC-267); a dropped block cut short ends the copy there.

## get_image_dimensions()

`image_convert.rs:get_image_dimensions()` -- Decodes image and returns `(width, height)` without conversion. Used for dimension extraction when WebP conversion fails.

## convert_from_webp()

`image_gate::save_as()` -> `image_convert.rs:convert_for_save()` -- Converts a stored picture (WebP after the send conversion) to another format for Save as. Targets: png, jpg/jpeg, bmp, gif (`save_format`). An ANIMATION stays one where the format can carry it (#195, a18): PNG becomes an APNG (`encode_saved_apng`, `png` crate, full-canvas frames, delays in ms over 1000, loops forever; the count heading it = the WebP's `ANMF` chunks, else one decoder pass, and frames that disagree are an error), GIF an animated GIF (`encode_saved_gif`, speed 10); JPEG and BMP get the first frame. Every send converts an APNG or GIF to animated WebP while the card keeps the original name, so Save's default `.png` once wrote frame 0 alone. The bytes are a PEER's, so the conversion runs only through `image_gate::save_with`: the check's verdict (refused or died twice = refused, never decoded), then an image-slot job (`run_job`) under its own death ladder (`save_key` rows, `SAVE_RULE` 2, keyed by decode route, still or frame by frame (`save_decodes_frames`), never by format, since every format of a still decodes alike), one per picture and route (`in_flight`). The key and the mark sit in a `SaveHold` shared with the job thread: a caller that stops waiting at the deadline plus slack leaves both to the thread, which clears the mark and frees the key when it ends, so a re-tap meanwhile is "already saving" and a process death meanwhile still counts. Stopped between frames at `SAVE_MAX_TIME` (30 s, the same `Budget::PEER.max_time` every peer-image job gets), a still checked once after its one-call decode, with a sentence suggesting WebP; output stops at 128 MiB (`SaveSink`). Every Save sentence passes `friendlyError` word for word (`save_sentences_pass_friendly_error_word_for_word`). A certain early size estimate does not exist (deflate and LZW best cases sit far under any canvas the check allows), so time is bounded by the deadline. Units in `image_convert` (`saving_a_sent_animation_as_png_keeps_it_moving`, `a_save_past_its_deadline_stops_between_frames_and_suggests_webp`, `a_webp_frame_count_walks_only_what_the_file_holds`) and `image_gate::save_tests`.

## process_avatar_image()

`image_convert.rs:process_avatar_image()` -- Processes raw image into avatar format:
1. Center-crops to square (smallest dimension).
2. Resizes to **`AVATAR_DIM` = 512x512** with Lanczos3 -- **skipped entirely when the
   crop is already 512**, because resampling flat art manufactures intermediate
   colours that cost real bytes. The still resizes TO the dim (a predictable square
   for the pushed blob old clients read); the ANIMATED path, frames and the pack
   importer treat `AVATAR_DIM` as a CEILING that never upscales.
3. Encodes as LOSSY WebP through `STILL_QUALITY_LADDER` (Q80 -> 75 -> 70), ART preset.
4. Rejects if every rung lands over `MAX_AVATAR_STILL_BYTES` (250 KB). Measured
   2026-09-01: real art and photos land 2.8-27 KB at 512 Q80, so the ladder is
   insurance, not a working path.

512 is the artist-shop ceiling (2026-09-01 encoder bump, memory
`project_encoder_ceilings_bump`): shop art must survive the largest surface Hollow
paints (110 logical px in the profile card, times DPR and interface zoom). Earlier
rationale and encoder measurements: memory `project_animated_avatar_encoding`.

The shared body is `process_still_square(data, dim, max_bytes, qualities, label)`.
`process_still_avatar(data, dim)` is now the SERVER-ICON entry point only: 100 KB,
single Q80, and **`set_server_avatar` passes `SERVER_ICON_DIM` = 128**, NOT
`AVATAR_DIM` -- a server still is base64 INSIDE the CRDT, so every extra kilobyte
replicates to every member, and a server renders far smaller than a profile card.

## process_banner_image()

`image_convert.rs:process_banner_image()` -- Processes raw image into a PERSON's
banner:
1. Center-crops to **2.5:1** (`crop_rect_5to2`; the profile dialog's own 560x224
   shape -- the SERVER banner is a different role and stays 3:1 at 960x320 via
   `crop_rect_3to1`).
2. Shrinks to at most **`BANNER_W` x `BANNER_H` = 1200x480** -- a CEILING, never a
   resize target; a smaller source keeps its own size.
3. Encodes as LOSSY WebP through `STILL_QUALITY_LADDER` (ART preset).
4. Rejects over `MAX_BANNER_STILL_BYTES` (400 KB) after the last rung.

## webp_anim.rs -- ALL animated WebP encoding

`node/webp_anim.rs` drives libwebp's `WebPAnimEncoder` directly. **Every animated
encode in the app goes through it** (server icons, server banners, emotes, stickers,
GIF sends, avatar frames) plus the single-frame still path via
`encode_lossy_webp_still`.

It exists because **`webp-animation` 0.9 drops two knobs on the floor**:
- **`EncodingConfig.method` is a DEAD FIELD** -- its `apply_to()` writes only
  `lossless` and `quality` into the `WebPConfig`, so method 6 was *unreachable*.
- **`LossyEncodingConfig::default()` sets `segments: 1`**; libwebp's default is 4.

`AnimParams::default()` mirrors **libwebp's** defaults, not that crate's, so a bare
`..Default::default()` cannot silently reintroduce the deviation. A regression test
(`method_and_segments_reach_libwebp`) fails if the knobs ever stop arriving.

Presets:
- **`art(q)`** -- user artwork (avatars, banners, icons, emotes, stickers, frames).
  libwebp's drawing tuning (sns 25 / filter strength 10 / sharpness 6) + method 6 +
  segments 4 + **`use_sharp_yuv`**, which was the best quality-per-byte knob measured:
  it beat Q95 on PSNR at 15-30% fewer bytes because it fixes edge chroma bleed on
  saturated hard edges, which is what makes lossy WebP read as "damaged" on line art.
- **`plain(q)`** -- the file-send pipeline, where content is arbitrary and the user
  picked a quality tier. Keeps libwebp's general tuning.
- **`lossless(effort)`** -- the explicit Lossless tier only. Measured 5-8x LARGER than
  lossy on real animated avatars, and `allow_mixed` never once picked it.

Uploads are one-off, so trading encode CPU for permanently smaller, better-looking
bytes is the right side of that deal every time.

## Animation detection: BYTES, never a filename

- **`is_animated_image(data)`** -- GIF magic, animated-WebP VP8X flag, **or an APNG
  `acTL` chunk**. The "does this move at all" question.
- **`is_animated_webp(data)`** -- VP8X flag only. **Separate on purpose**: four call
  sites ask the narrower "is this ALREADY an animated WebP I can pass through or hand
  to the WebP decoder". Answering the broad question there would route a GIF or an
  APNG into the WebP decoder and put a non-WebP blob on a rail whose readers all
  assume WebP.
- **APNG detection walks the chunk table BY LENGTH**, not by searching for literal
  `acTL` bytes (those can occur inside compressed pixel data); it stops at IDAT, which
  `acTL` is required to precede. Mirrored exactly in Dart `_isApng`
  (`animated_gif_image.dart`), which backs `isAnimatedImageBytes`.
- **`decode_animation_frames(data)`** -- GIF, animated WebP and APNG to
  `(RgbaImage, duration_ms)` in one place. Delays under 20ms become 100ms (browser
  convention). `process_server_avatar_anim` runs everything except an
  already-correct-size animated WebP through it, so an APNG now re-encodes instead of
  uploading as a frozen first frame.
- **The pickers gate on `isAnimatedImageBytes`, NOT on a `.gif` extension.** Both
  `user_settings_dialog.dart` and `mobile_settings_tab.dart` used to branch on the
  extension, so an animated WebP or APNG went through the still cropper, got
  rasterised, and came out frozen with no error shown.

---

## Key Types (from types.rs)

### PendingFileStream
Stored in `pending_file_streams: HashMap<String, PendingFileStream>` keyed by file_id. Holds AES key/nonce, file metadata, and sender info. Created when a FileHeader arrives with AES key. Consumed when the binary stream completes.

Fields: `aes_key`, `aes_nonce`, `file_name`, `ext`, `sender`, `server_id`, `channel_id`, `message_id`, `is_image`, `width`, `height`.

### VideoThumbRef
Back-reference from a thumbnail image to the underlying video stored in the vault. Carried in `MessageEnvelope::FileHeader`. Fields: `cid` (vault content_id), `ext`, `name`, `size`, `dur_ms`.

---

## Transport Priority

`stream_to_peer()` implements the transport preference:
1. **WebRTC data channel** -- if peer is in `webrtc_peers` set. Emits `WebRtcSendFile` for Dart to handle.
2. **WSS relay binary frames** -- fallback via `ws_stream_transfer::ws_stream_send()`.

On WebRTC failure, `handle_webrtc_transfer_failed()` retries via WSS (sender) or sends FileRequest (receiver).

---

## Storage Paths

| Path | Content | Lifetime |
|------|---------|----------|
| `~/.hollow/files/{file_id}.{ext}` | Full file (DMs, <6 servers, all images) | Persistent |
| `~/.hollow/files/.stream_send_{stream_id}.tmp` | AES-encrypted ciphertext staged for one data-channel send (`file_stream_id`, session 35) | Deleted on `WebRtcSendComplete`, or after the relay retry |
| `~/.hollow/files/{file_id}.chunk.{idx}` | Individual chunks during assembly | Deleted after assembly |
| `~/.hollow/vault/{server_id}/{shard_key}.shard` | Erasure-coded shards (6+ servers) | Retention-based |
| `~/.hollow/vault_cache/{content_id}.{ext}` | Decrypted cache | Counted in the media budget (S10) |

---

## Early Arrival Race Condition (and the decrypt-loop fix)

WebRTC binary data can arrive before the FileHeader (the key travels via Olm/relay, slower than the P2P data channel). `early_file_streams: HashMap<String, (PathBuf, u64, String)>` stores the temp path, size, and sender peer ID. When the FileHeader later arrives, both `handle_envelope_file_header()` and the swarm.rs DM handler re-insert the `PendingFileStream` (with the header's key) THEN check for early arrivals and process them via `handle_completed_stream()`.

**THE DECRYPT-LOOP ROOT CAUSE (fixed 2026-06-17).** The bytes routinely BEAT the header (logs show `FileHeader received` the line AFTER `decrypt failed`). When bytes arrived, `handle_completed_stream()` popped whatever `pending_file_streams[fid]` was present — a STALE entry from a PRIOR request (wrong key) — so AES-GCM failed while the bytes' OWN header was still in flight. The old failure path **deleted the bytes and immediately re-requested**, which made the sender re-encrypt with a NEW key and stream again → ANOTHER crossed header/stream pair → an endless `decrypt failed` loop (the "stuck loading 16.2/16.2 KB, 4,500 log lines, only works after restart" bug; a restart serializes one clean pair). See memory `feedback_file_decrypt_header_race`.

**Fix — hold-and-reconcile, don't drop-and-redo.** On decrypt failure, `handle_completed_stream()` now **PRESERVES the assembled ciphertext as an `early_file_streams[fid]` entry and does NOT immediately re-request.** The header that was already in flight lands a moment later and its early-arrival path reprocesses those exact bytes against the CORRECT key → success, no loop. A bounded safety re-request (`retry_count < FILE_DECRYPT_MAX_RETRIES`) covers a genuinely-lost (not just late) header. Since 0.15.3 bytes that failed one header's key wait for one more header only (`EarlyStream.tried`), and the held header stays when the retries are used up. Supporting fixes: the FileHeader handler now **carries `retry_count` forward** across re-registration (was hardcoded `0`, so the bounded retry never fired → infinite loop); and `handle_request_file` requests from ONE device (see above), so streams don't arrive with mismatched per-device keys.

**Copies that cross an ask land (0.15.3).** An ask cannot recall a copy already on its way, and on a data channel the holder even adds one over the relay (`rides_relay`). The new header used to replace the key, so the running copy failed, asked again and could end with no header held at all (three to four transfers of one photo, sometimes none landing). Now `PendingFileStream.old_keys` keeps the keys of the headers replaced (`keys_before`: same device and file, at most 4, wiped when let go), `DeclinedFiles` hands the key of a lifted push on, and `try_decrypt_file_stream` tries them after the current one while the row is still wanted (`no_more_use`). The file id judges the content whichever key opened it. The first copy lands, `EarlyStreams.landed` deletes the others as they arrive, and `keep_ask` does not send an ask at all while the answer to an earlier one may still come. So the push's bytes described below now mostly complete the file; `stale_push` is for those whose key is gone.

**A declined push still on its way when the person asks (Nov 26, a16-flakes).** The push and the answer to the ask share one stream id (`file_stream_id(fid, from, to)`), and the ask lifts the decline pin so the answer can pass. The push's bytes landing after that used to park as an early arrival, fail the answer's key and fire the safety re-request, and every further header reprocessed them and asked again: one to three extra full transfers, and on a small file the answers could chase each other's keys until the retries ran out (the flakes `a_cancelled_ask_is_not_asked_again_when_its_stream_dies` and `t14_a_pulled_channel_file_lands_past_the_cut`). Now `DeclinedFiles` remembers a pin whose pushed bytes are still owed (`owed`), everything that un-declines goes through `lift` (the `RequestFile` command, `file_asks::dispatch_one`, both header arms), and the Olm header arm takes the lift once and names the push's EXACT bytes (`declined_push_bytes`: that device's bytes parked under the stream id unless they displaced other parked bytes, else its stream arriving now) as `PendingFileStream.stale_push` (a temp path). Only bytes at that path are deleted without a re-request; anything else failing the answer's key keeps the safety re-request. No bytes found = no mark: a push the answer's first frame (or `drop_file_streams`, an overflow abandon, a session loss) already dropped leaves nothing to skip. The answer's completion deletes any bytes still parked under its stream id. Traps: a new path that un-declines a file must call `lift`, not `remove`; a skip must name the bytes it skips, never "the next failure" (the first cut, a flag, ate the answer's own retry when the push was already gone, and on mixed lanes a data-channel push parked in place of the answer's relay bytes and hung the file). The sender's half: an ask arriving while our push of that same stream still runs used to meet `RelayAdmit::Running` and get SILENCE ("left for a later ask"), so a pull during a slow declined push waited for a reconnect; `relay_plan` now lets a peer's ask replace our own push (rank `Own`), and only a running ANSWER keeps a repeat ask out.

NOTE: file caps (34 MB default, 64 MB relay payload) are unrelated — files transfer P2P over WebRTC, not through the relay.

---

## Gossip File Distribution

For servers with gossip overlays (large servers), files are distributed via a gossip relay tree instead of full replication:

1. Sender calls `broadcast_to_gossip_neighbors()` with a new `broadcast_id`.
2. `BroadcastMeta` sent via MLS so all peers know the file is coming.
3. Gossip neighbors receive file via WebRTC data channel.
4. On receive completion (`handle_webrtc_transfer_complete()`), each peer checks for pending relays and forwards to their own neighbors with decremented TTL.
5. TTL capped at `MAX_BROADCAST_TTL` for security. TTL=0 messages are not relayed.

## At-rest encryption (2026-09-11)

Every path above that lands bytes in `files/` (`write_chunk`, `assemble_file`, the decrypted stream at `try_decrypt_file_stream`, the own-copy write in `handle_send_file`, the fetch node inline image) now goes through `node/at_rest.rs` (`write_all` or a `Writer`), every read back (FileRequest serving, re-sends, the archive exporter) through `read_all`/`read_range`, and every unlink through `at_rest::remove`, which deletes the key row. File names are unchanged; the bytes carry the `HFE1` header. Dart never opens these files with dart:io (`AtRest`, `AttachmentImage`, the loopback media server). See `security_write_gates.md` §12 and memory `project_at_rest_file_encryption_plan`.

**Two writers of one path (0.14, 9dca9022).** Each write seals into a temp named by its OWN key (`tmp_sibling(path, uid)`), never one shared temp, and every change to a file's bytes (replace, chunked create, `remove`, `rename`, the boot sweep's swap) runs under one process-wide `swap_lock` together with the read of the key it retires, so the retired key is always the replaced file's and no key row outlives its file; a `rename` over a sealed file retires that file's key. A read takes the header and the bytes from ONE handle (`open_for_read`); when the key it names was just retired it reads the newer file the path now names (bounded), and a key that is really gone is still an error. A key missing from the ring is looked up once in the database (`load_one_key`) before it counts as missing, so a file the iOS NSE or a push fetch sealed after the app loaded its keys reads back. The boot sweep re-checks under the lock that a legacy file is still the plaintext it sealed, takes as orphans only temps older than this process, matches a loose file's temps by exact name, and sweeps the cleaned send-copy folders. Symptom it fixed: the FileRequest arm answered "gone" (`file_unavail`) for a file we held, because a fresh copy replaced it mid-read. The harness shows the race readily because every node shares one files folder.
