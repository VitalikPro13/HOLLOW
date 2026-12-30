# Area rules: file transfer mechanics, images, emotes, stickers, frames

Moved out of CLAUDE.md on 2026-09-29, when the file was split by area. CLAUDE.md sends
every session here BEFORE it touches file sending/receiving, storage caps, image
encoding, avatars/banners/frames, the showcase board, stickers, GIFs or emotes. The
file SECURITY rules (`file_header_refused`, `file_asks`, self-certifying ids, at-rest
encryption, the auto-download gate, `safe_file_name`) and the asset-rail privacy rules
stay in CLAUDE.md. Wiki `rust_file_handler`, `emotes`, `hollowpack`.

## At-rest writes and zips from others (0.14)

- Every at-rest byte change (replace, chunked create, remove, move, the boot sweep's swap)
  runs under `at_rest::swap_lock` together with the read of the key it retires; each write
  seals into a temp named by its own key; a read takes the header and the bytes from ONE
  handle. Two writers sharing one temp lost a file's key and a member was told "gone" for a
  file the poster held (9dca9022).
- A zip from someone else goes through `zip_budget.rs`: a per-entry cap plus a whole-file
  budget counted in the bytes entries YIELD, and the index walked from the tail and refused
  before `ZipArchive::new` (HOL-SEC-205). A shards bundle names no sender: manifests only
  fill where none is held, shards land only through the vault's shard-write checks
  (HOL-SEC-206). Wiki `security_write_gates` §73.
- A history window or retention prune (T4, 0.15) takes a pruned channel row's files the way a
  clear does and nothing else: `CLEAR_BATCH_DELETE` drops the `files`/`file_chunks` rows of
  `context_type = 'channel'`, names them in `channel_cleared_files`, and
  `api::storage::unlink_cleared_files` removes only our own download directly inside
  `files/` (through `at_rest::remove`) before the names are forgotten. vault_cache/, shards
  and anything held for other members are never touched; a DM sharing the id keeps its
  evidence. Wiki `security_write_gates` §91.

## Packs, support credentials, shop codes (moved from CLAUDE.md, 0.14)

- `.hollowpack`: identity = sha256 of the PROCESSED bytes; `import_hollowpack` verifies,
  NEVER re-encodes. `support_creds`: ONE validator `sanitize_incoming_support_creds`
  (OFFLINE against the PINNED root, chain + THIS master, BEFORE spending) and a master
  signature REQUIRED, unsigned = REFUSE and preserve; `support_creds_own` is PER DEVICE
  (UNION minus tombstones). Twitch = the SAME credential: chip t=3, join gate t=4 against
  the joiner's MASTER; one CREDENTIAL per listing. Shop codes are minted by the artist's
  Ko-fi webhook (`kofi.js`): `redeem_codes` = the authority, `burnKey` = ONE lock; a live
  listing needs `kofi_code`. `project_shop_kofi_code_model`,
  `project_support_credentials_phase2`, `project_twitch_signed_credential`; wiki
  `hollowpack`, `support_credentials`.

## File transfer mechanics

- A pushed SERVER-CHANNEL file registers its stream only for a channel ON SCREEN on this
  device (0.14.1, Vitalik: nothing a peer posts lands on disk unseen): Rust
  `file_handler::channel_push_allows` (MLS arm + Olm arm), fed by FFI
  `set_channels_on_screen` from Dart `channelsOnScreenProvider` (desktop selection + split
  pane, the phone chat route whose page is on top; nothing while hidden, minimized,
  backgrounded or locked, or under any centre tab incl. Settings; meetings and guest views
  never). Otherwise it is declined like #41 (card kept, bytes
  deleted, `auto_download_off` pin); the viewport sweep (`requestVisibleFiles`, desktop pane
  AND phone route) pulls on view within the limit and re-runs when the channel comes back
  on screen; a cut push is re-asked only while on screen;
  the post-link `recent_files_sweep` takes DM files only. The push fetch node keeps no channel bytes. A
  new path that writes peer content from a server to disk asks the same question. The set
  (`node/on_screen.rs`) is process-global and defaults to "nothing" in builds, "everything" under `cfg(test)`
  (tests that predate it); its own tests set channels under `OnScreenReset`. Wiki
  `security_write_gates` §77.
- The data channel tells the node of a stream's bytes at its first frame, every 512 KB, and on
  a slower channel every 2 s while bytes come (`rtcProgressDue`; no timer, so a stalled stream
  is silent). The node reads silence as a push that died, so never thin these reports out.
- The viewport sweep (`ViewportFileSweep`, one for the desktop pane and the phone route, over
  `requestVisibleFiles`) takes the files of the rows ON SCREEN and of 15 rows either side. An
  album is one row in the list the pane draws, its other photos folded out of it, so the sweep
  is handed the `AlbumCollapse` too: on screen an album brings every photo, the ones behind
  "+N" included, beside the screen only its first (0.12.0 to 0.15.2 never asked for the rest).
  Never unfold them into the drawn list instead (`ui_chat_pane_shared` "One live row per
  index"). Every photo passes the gates on its own: channel on screen (asked again before each
  ask), the server's auto-download setting and size, voice notes, vaulted files, expired,
  arriving or landed, and "Stop waiting" (`FileTransferNotifier.isStopped`, until the person
  asks for the file or the app restarts), and "gone" (`_askedAmong`: asked for again only once a
  member is online who was not there at an earlier ask, else every visit asked everybody, #223).
  A pass runs 300 ms after the list last scrolled or
  was built again (the vendored list reports its positions on every build, so a seventh photo,
  which changes no tile, counts), and when the channel comes back on screen. It asks for 64 files at most; one that
  stopped there is followed by another 2 s later. Each file is asked for once a channel visit,
  and never again once it landed in this run, so a storage limit smaller than the screen
  cannot make it fetch in circles. The sweep cannot tell a push already on its way from a
  synced card (both are a `FileHeaderReceived`).
- `isDownloading` holds off the sweep AND a tap ("File is already downloading..."), so whatever
  ends a download must clear it with its counts (a video reads `totalChunks > 0` as under way):
  every availability state but "requesting", `onFileFailed` and "Stop waiting"
  (`FileTransferNotifier._notComing`; until 0.15.3 a photo cut half way kept its spinner until
  the app restarted). The node says `FileAvailability` "cut", with no peer, when it drops a
  stream and asks for it no more: the card is the plain Download. Progress after any of these
  is a running download again, except on a stopped file: what is still on its way for it may
  land, but shows no spinner until the person asks.
- A declined push and the answer to a later ask share ONE stream id (`file_stream_id`), as do
  all copies one device sends us of a file, each under its own key. So a new header never
  makes a copy on its way worthless (0.15.3): the held header keeps the keys it replaced
  (`PendingFileStream.old_keys`, `keys_before`: same device and file, 4 at most, the middle
  goes first), and everything that un-declines goes through `DeclinedFiles::lift`, never
  `remove`, which hands the push's key on. The first copy to finish lands, the file id judging
  it; the others are deleted as they arrive (`EarlyStreams.landed`). The keys go when the file
  lands, is stopped, expired or deleted, and a stopped file's late copy asks for nothing. Bytes no key opens wait for ONE more header, never a
  third (`EarlyStream.tried`), and the held header stays, else neither a tap nor the repair
  can bring the file. A lifted push evicted from the shelf does not mark the answer's header
  `lost`. On the sender, a peer's ask REPLACES our own push of that stream on the relay
  (`relay_plan`); over a data channel it gets a second copy (`rides_relay`), so the asker's
  `keep_ask` is what saves the transfer. Wiki `rust_file_handler` "A declined push still on
  its way".
- The sender side needs the `FileCompleted` emit too: a new `FileHeader`/`StoredFile`
  field misses the sender's UI unless the send path emits it. `feedback_sender_file_completed`.
- Nothing sends a file over 34 MB (Hollow Share REMOVED Nov 2026, until Storage Nodes): a
  notice at every Dart send site (`admitStagedAttachments` covers picker, drop and paste; the
  three voice sites), `FileTransferNotifier.sendFile` throws the same sentence for any path
  that skips them, and Rust `handle_send_file` refuses before reading. Every header arm
  refuses a size over the limit, a server's own limit can only LOWER it, an explicit pull is held to the send limit, a stream with no
  header of its own never declares past it, and a holder answers a pull of a bigger held file as unavailable (HOL-SEC-270); an old client's
  `share_ref` is ignored at parse. Device linking is not a file send. Wiki
  `security_write_gates` §84.
- Node-pinned DM files (0.16 sends them over 34 MB with a v4 `blob_pin` and maybe a `blob` ref):
  0.15 lands the card only for the author's own stored pinned post naming the file
  (`node_placeholder::lands`) and marks it `files.node_pinned` (W2's column, NEVER 0.16's
  `node_only`). Only an unasked header lands card-only past the send limit; an explicit pull is
  held to the send limit like any file (HOL-SEC-270), so the card ends at the update wording. The
  ref is kept unread in `files.held_blob_ref` for 0.16 and dies with its post. Dart shows "Update
  Hollow to download this file" only when the ask walk found no holder (`FileAttachment.nodePinned`).
  Wiki `security_write_gates` §94.
- **A file of ours the node did not send** (metadata that cannot be removed, a broken photo,
  slow mode, mute, media-only, no permission, unreadable, no room for our own copy) has NO row
  anywhere and nobody heard of it. `unsentFilesProvider` (`unsent_files_provider.dart`) is its only record: one
  setting `unsent_files` (max 100, dropped from every database copy by `scrub_device_secrets`,
  since it names local paths), written by `FileTransferNotifier._notSent` from the call's `Err`
  or the `FileFailed` event, whichever comes first. A card deleted while its photo converts, or
  whose server, channel or days went meanwhile, is not recorded. `loadHistory` / `loadOlder` / `loadNewer` weave its
  rows in by time from that record alone (`placeUnsent` redraws the one in memory), never above the
  oldest SENT row in memory (a scroll-up would page from it past the rows between). It is not a post: `deleteMessage` discards it locally, no reply, reaction,
  pin or proof, never a read marker (`newestSentId`), no slow-mode start, not a DM's last
  message. Try again (`sendAgain`) mints a NEW id, and only where `canSendAgain(error)` and the
  file still exists; the old entry stays stored until the send is answered. A file only Hollow has
  (a recording or pasted picture in `temp/`, a phone picker's copy) moves at the refusal into
  `files/unsent/<n>/`, SEALED (`UnsentCopies`), since every launch empties where it lay; it goes
  with its card or once sent, and a launch deletes what no entry names. A subfolder of `files/`,
  so players may read it while backups, the storage cap and the cache clear skip it; stored
  relative to the data root, which a phone's update moves. The reasons are
  matched on Rust's exact words (guard `test/unsent_file_test.dart`): a reworded or new refusal
  in `file_handler.rs` updates `file_card_status.dart`.
- FFI `send_file` answers whether the node is done with the file (`send_file_after_read`, the
  waiter rides `SendFilePayload.read`; a dropped command or 15 s = `false`; refused = `Err`). A caller
  deletes a temp it sent ONLY on `true` (the three composers' voice recording, the vault
  video's poster): a queued send that lost that race failed silently (#181).
- Vault-only is decided ONCE (`finish_send_file`, passed to `send_channel_file`); the
  sender keeps EVERY file it sends whole, vaulted or not (0.15.3): a plain file under its card
  as anywhere, a vaulted VIDEO as `files/{content id}.{ext}`, noted on its poster's row
  (`files.kept_video`, set only by our own send). Whatever takes a card's bytes takes the video
  too (clear, prune, retention, the cap, the counts): a new path that lists or erases
  `disk_path` handles `kept_video` as well. The video is kept as the exact bytes that were encrypted, never the picked
  file (its metadata is stripped first). An upload too few members are here for (the
  `fallback_info` whole copies nobody who was away can find, or `lands_whole`) fails, so a plain
  card stays unlinked and is asked of its sender whole. A row that cannot be written refuses the
  send as a copy that cannot be written does. A restricted channel's file and a genuine voice note
  (`is_voice_note_exempt` = Dart `isGenuineVoiceNote`, never vaulted by Dart either: nothing
  plays one from the vault) are pulled from the sender. Two decisions in two places once
  left a restricted file on a 6+ server held by nobody.
- Sender stream temps (`.stream_send_*.tmp`) are deleted after WS-relay sends unless
  `pending_webrtc_sends` owns them; a boot-time sweep mops orphans. A send Dart never reports
  ended loses its temp after 10 min (a shard a member asked for) or 1 h (`drop_outlived_sends`).
  The storage limit neither counts nor removes a transfer temp (`file_transfer::is_transfer_temp`):
  what others ask of us must never push our own files out.
  `feedback_stream_send_temp_cleanup`.
- A new send that answers a PEER'S ask passes a share before it writes: whole files
  `WaitingFileAsks::judge` (past it the ask waits here, since nobody asks us twice), shards
  `shard_admits` (past it silence, the reader walks on). Rank Member = an answer, counted;
  rank Own = our own send, never. Pass `stream_to_peer` the asked file: an answer cut short
  (its channel died, its relay stream was displaced) must wait again, since its asker holds
  our header and asks nobody else. Wiki `security_write_gates` §117.
- A held file header (`PendingFileStream`) carries `stopped` and `reasks`: every place that
  registers one again keeps them from the header it replaces, else "Stop waiting" ends with
  the next header and a file that never gets through is sent for ever. Only a person's ask
  (`note_asked_by_hand`) clears them.
- A header with no bytes behind it (0.15.3, `node/push_repair.rs`): bytes that came first and
  were evicted (`EarlyStreams`, 16 per sender; their stream ids are remembered), or a header
  from before our own session came back, pushed or asked for, whose bytes our outage took
  (`SessionLost` throws every open stream away, and a resume past a gap can bring the tail of a
  stream without its first chunk, which is ignored). The node asks for both by itself, on the
  500 ms tick: the lost ones at once, the others after 15 silent seconds counted from OUR
  return and once a session, 8 open per holder and 24 in all, inside the rules of every re-ask
  (on screen, `stopped`, five times). A file whose ask has no header yet is the ask table's
  alone. A holder keeps one entry or one stream per asker and file, so an ask it still has
  queued and ours after an outage end in one copy. A relay stream is heard by its latest
  chunk (`hear_running`), not by its first: 256 KB can take seconds. Silence counts only while
  our session is up, and must last until a second look: a busy node looks before it reads what
  waits for it. Silence is judged by ORDER: every version starts its streams in the order of their
  headers on either lane, so bytes of an EARLIER file keep a later one waiting (10 min at most)
  and bytes of a LATER one say it was passed over. A new lane or a parallel sender that breaks
  that order breaks this. A vaulted file's header, and every header on a server with a gossip
  overlay, comes with no bytes ON PURPOSE (`pushed_without_bytes` mirrors the sender's choice; only a
  PUSHED header, the answer to an ask always has its bytes, and there every photo is one):
  a new kind of byteless header joins it, else each resume pulls whole files.
- `RequestFile` for a push, or the answer to an earlier ask, that may still come sends NOTHING: the ask is kept
  (`PendingFileStream.soon`), the card says "Requesting...", and it goes out after 5 silent
  seconds, at once when the bytes are known to be gone. So Dart's sweeps may ask liberally; Dart
  itself cannot tell a let-in push from a synced card (both send `FileHeaderReceived`). For a
  file that is whole and readable on disk (`whole_on_disk`: length and key checked) it sends
  nothing either and answers with `FileCompleted`, since a sweep can run before Dart heard it. The node
  hears a data channel only through `webrtcTransferProgress`, every 512 KB or 2 s.
- Storage Manager: caps ENFORCED via `enforce_storage_caps` on `FileCompleted`.
  `project_storage_manager`.
- `get_missing_file_ids()` checks DISK, not just the DB: files can exist without
  `completed_at`.
- A vaulted file (a content id, not a picture) is never asked of a person with a FileRequest: a press
  pulls its shards, and those no holder gives come from its AUTHOR, who makes them again from the
  kept copy (wiki `rust_vault`, "Shards from the author"). The node decides that, Dart only waits
  (`ui/chat/vault_fetch.dart`, the ONE wait: until the node says how it ended, never a fixed
  minute). Manual downloads go through `startManualAttachmentDownload`, which picks vault or holder; the
  viewport sweep skips such files (`sweepTakes(vaulted:)`). A landed plain file offers Save on
  its own card: it is ciphertext under its file id, so nobody can find it on disk (#206).
  Wiki `ui_message_bubbles`. The content id reaches a member only with the vault manifest,
  which rides the channel's relay ring beside the card (0.15.2); a member who missed it there
  (catch-up off, ring expired or evicted, the MLS epoch moved, a push-fetched later post) gets
  it from channel sync, which hands the creator's manifest over with each card it serves
  (0.15.3, `vault_ops::attach_handed_manifests`, never for a restricted channel, inside the
  page budget, never for a deleted post except to our own devices). The receiver keeps it only as a CANDIDATE of the card it came with
  (`vault_heard_manifests`, one per giving member, 4 per card), judged against the card WE
  STORED (`handed_manifest_refused`), with the card's name and type; it writes NOTHING to
  `files`, and `press_vault_card` names LINKED content only. ONE press on such a card (that
  FFI, the only one Dart calls on Download) downloads by its candidate (author's first), or
  asks a member and waits up to 10 s for the answer to hand one; Dart only waits for the
  node's download (`Pulling`) with the card on "Requesting...", and asks the holder only when
  the vault has nothing (`NotVaulted`); a candidate is read only by that card's downloads, with no erasure pins,
  never handed on, deletes only copies its own download pulled, and becomes ours (linking THAT
  card alone, replacing another creator's first-come manifest) only after a rebuild that card
  accepts (`rebuild_checked` -> `promote_heard`). Another linked card that refuses the bytes is
  unlinked, never a veto; that try completes nothing. A cache hit is judged again (the cache is
  keyed by content alone). A press on a card with no candidate asks the next member for its
  post (`ask_card_manifests`; author first, then by standing; vault servers only, never a voice
  note, never an auto-pull). Wiki `rust_vault`.
- A manifest's erasure pins never DELETE a held shard copy until a rebuild proves the
  manifest: a contradicted copy is set aside and the asked answer staged beside it
  (`vault/.staged/`); `settle_proven` then replaces copies that are not the content's shards.
  Never delete stored data on a peer's unverified word (round-4 pins finding). Wiki `rust_vault`.
- A deleted channel post's file leaves only for other devices of the identity that holds it
  (sr-t0): whole (`FileRequest` arm, `gone`, after the access gate), as shards
  (held: `shard_serve_refused`; made again: `own_copy_for`) and as the manifest (`attach_handed_manifests`). A new
  way a channel file, a shard or its key leaves asks `file_handler::withheld_from` (or
  `only_deleted_posts`) too, and so does a send that is repeated later (`WebrtcSend` carries
  `asked_file` or `shard_of` for that). Our own other devices are the LAST holders asked, outside
  the four asks of a connection, and their "gone" never ends a card. Wiki
  `security_write_gates` §60.
- A vault download asks ONE holder per shard at a time (a shard whose bytes stream counts as
  asked until the stream lands or is refused: `settle_streams` after EVERY shard completion on
  both lanes, before any repull); a holder silent for `SHARD_SILENT_AFTER` (8 s), answering
  `found: false`, whose stream brings no new byte for `SHARD_STREAM_WAIT` (120 s) or ends
  without its shard, or who left every room (`GONE_AFTER`, 15 s) is passed
  over for the next one at the next 500 ms sweep (`vault_ops::quiet_pulls`), its late answer
  refused by the ask book. The sweep only asks again: never a rebuild on the event loop.
  The person's next press asks everyone again. Never fan out a shard ask: two answers for one
  slot race the one-copy rule.
- A vault upload asks `channel_uses_subgroup` twice: when it starts and in
  `handle_vault_upload_prepared`, because the encode runs off the loop; there it also asks whether
  the post was deleted and whether the relay refuses the server. Refused there, nothing
  leaves and the local shards go. FFI `vault_upload_file` answers only once the upload left this
  device or failed (`VaultUploadFilePayload.ended`, 60 s), so a video, whose post names the
  upload, is refused BEFORE its post and its card says it wasn't sent.
- Every Save goes through `saveAttachment` (channels, phones, archives, the media viewer; only
  the desktop DM pane keeps its own). A vaulted video's row holds just its preview picture, and
  each surface with a Save of its own saved that picture as if it were the video (0.15.2):
  `saveAttachment` fetches the video behind `videoThumb` first, and never falls back to the
  picture. A new surface calls it, with `serverId:` where this device has no row for the file
  (an imported archive). Guard `test/attachment_download_test.dart`.
- A phone Save goes through our own sheet (`hollow/save_sheet`), never the file picker plugin,
  which takes a whole video as bytes. Android (`SaveSheet.kt`): the system makes the document
  first and Dart writes into it 1 MB at a time, so no decrypted copy ever sits in the app's
  folders, where a kill would leave it and a wipe run by the push fetch would not find it. A
  document whose Save never finished is deleted (on a failure, when its answer finds a new
  process, at the next start through the persisted grant). iOS (`SaveSheet.swift`): the sheet
  needs a real file, so a decrypted stage sits in the app's temp folder while it is open and a
  launch sweeps what a kill left. Size limit: none of its own, so the 34 MB send limit is what
  bounds a saved file.
- On an iPhone a picture or a video goes to Photos through the same channel (`photosAccess`,
  then `photos`: `PHAssetCreationRequest` by file URL, add-only access, no read of the library);
  Vitalik Dec 18: ONE Save, pictures and videos to Photos, every other file to Files, no "Save to
  Files" row. Access is asked BEFORE anything is decrypted (the first ask is a system prompt,
  judged like a sheet: `_coveredByLock` after its answer too). A picture (`isImage`) reaches
  Photos ONLY as our own re-encode through the image gate (`export_at_rest_converted` =
  `image_gate::save_as` written by Rust straight into the stage, so a 128 MiB GIF never crosses to
  Dart): GIF when its head says it moves, JPEG when it was sent as one, else PNG; a stored picture
  that is not WebP is converted too. The gate refusing it or any failure sends it to the Files
  sheet as before (a moving WebP as itself, a still as PNG or WebP), never raw bytes to Photos:
  Photos decodes at once and again on every device of the iCloud library, where Files decoded
  only when browsed (BLASTPASS class). A conversion past 1 s shows "Preparing the picture...".
  A video goes as itself (in-app playback already parses it in our process, no Rust video gate),
  only for `mp4`/`m4v`/`mov`/`3gp`/`3g2` and only when `UIVideoAtPathIsCompatibleWithSavedPhotosAlbum`
  agrees (asked off the main thread); what Photos refuses, and everything while access is off or
  restricted, goes to the Files sheet, with a toast naming Settings > Privacy & Security > Photos
  for off and none for restricted (Screen Time or a management profile: no setting to change).
  Android keeps the Files sheet. No gallery plugin (guard `save_name_guard_test.dart`): they skip
  the lock and stage rules.
- The file picker copies every phone pick in plain outside the at-rest store and never deletes
  it (file_picker 10.3.10): iOS `Documents/picked_images` for library picks (device backups
  included), `tmp/<name>` for Files picks (the next pick of that name REPLACES it), Android
  `<cache>/file_picker/<ms>/`. Every pick goes through `PickedCopies.pickFiles` (guard in
  `picked_copies_test.dart`: never `FilePicker.platform.pickFiles` elsewhere, and every file
  that picks forgets or keeps), which on iOS moves each Files pick into `tmp/pick_<us>_<n>/`, so
  two open chats never share one copy. `PickedCopies.forget` deletes a copy once its use is over:
  the composers (phone route AND desktop panes) mark picks `StagedAttachment.picked` and
  `forgetPickedCopies` runs on a refusal at admit, an unstage, a send the node has READ, and the
  route's dispose; every other pick site right after its read, or when its dialog closes (backup
  restore). A pick used AFTER a relaunch (the ringtone, an imported archive's list entry) is
  `PickedCopies.keep`-SEALED into `<data root>/kept/<us>_<n>/`, a ringtone into
  `kept/ringtone/<us>_<n>/` (`keepRingtone`, which refuses a pick over 50 MiB and forgets its
  copy), by Rust `seal_into_at_rest`: it streams the plain copy into an HFE1 file with its own key
  row, lands ONLY below `kept/` and refuses a source inside the root or a link (a root file sealed
  where the loopback plays would go out decrypted, rr4 F4), and the picker's copy is deleted.
  Readers go through the ring: Rust `load_archive`/`verify_archive` via `at_rest::read_all` (a
  computer's own plain archive passes through), the trim dialog's waveform via `decode_peaks` on
  `at_rest::open_reader` (one chunk in memory; an hour of WAV whole got the app killed, rr4 F6),
  and every ringtone player via `setRingtoneSource`/`playRingtoneFile` (`call_ringtone.dart`: the
  loopback URL, since iOS's audioplayers takes no bytes, else `AtRest.read`, never past the cap;
  `kept/ringtone` is the one kept `at_rest_server` content folder, a kept archive is never served).
  Living in the root it is out of backups, every wipe takes it (the iPhone extension's and the
  Android push fetch's remote kill too) and it moves with the identity on relink/set-aside;
  replacing it or taking it off the list removes it WITH its key (`AtRest.remove`), and
  `settleStoredPicks` deletes at every launch what no setting names (a relink, link landing or
  backup restore left it), sparing what this run kept (`_keptThisRun`: an import mid-settle is
  not named yet). `sweep` empties the picker's own folders,
  on iOS the WHOLE temp folder (nothing of Hollow's lives there across launches: the archive
  viewer seals into the data root's temp since 0.15.3, the push extension has its own
  container), awaited at launch before `RustLib.init` (`sweepAtLaunch`), in every app wipe
  (`_emptyAppTempDirs`) and when a launch finds no identity (awaited before Welcome). Through
  0.15.2 the ringtone and imported archives were stored by the PICKER's path, inside those
  folders: until `stored_picks_kept` (a marker in the app support folder, outside every swept
  folder) exists, the launch sweeps only Save stages, and so does a Save's own `_newStage`
  sweep. `_bootstrap` runs `settleStoredPicks` right after the identity load (database open)
  and BEFORE the shell opens on it, on EVERY launch (also `_afterRepair`): an existing
  identity's shell once opened before the unlock, so an update's first launch had Settings and
  Imported live while it sealed (rr4 F1); the guard in `picked_copies_test.dart` allows an
  earlier `_openShell()` only right before `return`/`rethrow`, and before the unlock only the
  bare canvas (and `_UnlockingOverlay`) shows. `keepPicksStoredBeforeThisVersion` seals each
  stored pick lying in a swept folder to `kept/from_<sha256 of the stored path>/` (the ringtone
  under `kept/ringtone/`; a crash between the seal and the setting rewrite finds it there again)
  and rewrites each ENTRY read-modify-write through `editSetting` (`setting_edits.dart`: one edit
  per key at a time, on the value stored then), so a ringtone picked or an archive imported
  meanwhile stays; ONLY when every one was kept does it write the marker and run the held-back
  sweep, which spares every pick this run already handed out (`PickedCopies.notePicked`, fed by
  `pickFiles` and Android's photo picker); one failure = no marker, no sweep, the next launch
  retries (review rr3 F1), at most `kStoredPickTries` (3) launches, counted in
  `stored_picks_kept_failed_launches` beside the marker: then the failed entries go (the
  ringtone rings as the default, the archive leaves Imported), the person is told once
  (`takeStoredPicksNotice`, a toast once unlocked) and the marker and sweep run, so the plain
  copy never stays outside the root (rr4 F3). The ringtone and archive-list providers filter
  what they read and NEVER save it (one built mid-migration saved its filtered list over the
  migrated one, rr3 F4); `addPath`/`removePath`/`setPath` edit the STORED setting through
  `editSetting`, never the list or path they hold (rr4 F1).
  A launch that finds no identity writes the marker too. A new setting that stores a picked path
  joins `keepPicksStoredBeforeThisVersion` AND `_namedPicks`. iOS can move the app's container on
  an update, so a stored absolute path is read through `PickedCopies.resolveStored` (same file
  under this container's `tmp`/`Documents`/`Library`, never outside it). "Is this a picker copy"
  compares paths the OS resolved (`PickedCopies.resolved`/`resolvedFolder`): the picker and Dart
  may name one iPhone folder `/var/...` and `/private/var/...` (rr3 F6). The Android push
  fetch's Rust wipe removes `<cache>/file_picker` (`Outside::picker_copies`); `AppDelegate` keeps
  `picked_images` out of
  backups. `forget`/`keep` only touch paths inside those folders (a desktop pick is the person's
  own file); a test on a computer never treats its own temp folder as iOS's (`debugIosTemp`).
  Android's photo picker (`MediaPick.kt`) counts copied bytes against the send limit
  (`copyAtMost`; a provider's SIZE can be missing or wrong), asks for at most the album's room,
  and answers a failed copy as `failed` for the composer to name. A new pick site uses
  `PickedCopies.pickFiles` and forgets or keeps the copy. R-AR-18.
- Import pickers (Dec 19, y1-imports): every Hollow file a person imports (backup, archive,
  shards, `.hollowpack`, sticker pack, server template, message proof, ringtone) is asked for
  through `PickedCopies.pickImport(ImportKind.x)` (`import_kinds.dart`): `FileType.custom` with the
  kind's endings on EVERY platform. A kind whose import checks the bytes (backup, archive, shards,
  `.hollowpack`, sticker pack) is NEVER refused by name: on Android a valid file arrives renamed
  (`x.hollow.zip`, a provider's `unamed`) and the import decides (the `.hollowpack` pick skips
  `looksLikeHollowpack`, drops keep it). The others (template, proof, ringtone) are checked by name
  again (`ImportKind.refusesByName`, `accepts`, any case): another name is forgotten and answered
  `ImportPick.wrong`, shown as `ImportKind.wrongFile`. Never `FileType.any` "for phones": iOS needs a type per ending, so
  `ios/Runner/Info.plist` EXPORTS one (`UTExportedTypeDeclarations`, `$(HOLLOW_BUNDLE_ID).*`,
  so each variant names its own, as every iOS id) for each Hollow ending; file_picker drops an ending iOS resolves only to a
  `dyn.` type, and with none left greys every file out (the .hollow-archive Vitalik could not
  pick, Dec 18). The types conform to `public.data` only: the Files app expands a
  `public.zip-archive` type on a tap. Android filters by MIME, which it knows only for common
  endings (json, zip, audio); for Hollow's own it shows every file. The name check is no security
  gate: each import still validates the bytes. A new Hollow ending adds an
  `ImportKind` AND an exported type (guard `test/import_kinds_test.dart`).
- No Save sheet or dialog opens, and nothing is decrypted, while the app is locked:
  `saveFromPhone`, `saveBytesFromPhone`, `saveFileFromPhone` and `pickSavePathFor` ask, on a
  phone only once it is on screen again (`rules_mobile_push`, App Lock). A new Save calls one of
  them, and an export that writes before its sheet (backup, archive, file pieces, sticker pack)
  asks `coveredByLock` before the write; an export Rust writes for the sheet goes through
  `saveExportFromPhone`, which writes it INSIDE a `.save_<n>` stage (a loose temp file beside the
  stage outlived a kill until a wipe). The sweep spares stages this run still uses
  (`_liveStages`): `_newStage` sweeps first, and a second Save once deleted the first one's open
  copy. A Photos save every image check slot is busy for saves nothing and says `kSaveBusy`
  (= Rust `SAVE_BUSY`) instead of going to the Files sheet. Only `attachment_export.dart` calls
  `FilePicker.platform.saveFile` (guard `save_name_guard_test.dart`): on iOS the plugin's Save
  writes `Documents/<name>` first and never deletes it, so every backup, archive export, debug-log
  export, template and sticker pack through 0.15.2 left a copy there (device backups included,
  missed by the wipe). `sweepStaleSaveStages` deletes every loose FILE directly in iOS Documents
  (Hollow keeps only folders there; guard "Hollow keeps no loose file in iOS Documents") and
  every loose `.hollow-archive`/`.hollow-shards`/`.hollow-pack` in the temp folder (what 0.15.2's
  exports left), at launch, before each stage and in every wipe, ON A PHONE ONLY: a
  computer's temp folder is shared with its other programs (the Linux tarball's is `/tmp`) and
  holds another Hollow profile's live stages, so `sweepStaleSaveStages` does nothing there
  (rr4 F2). A sticker pack shared into a chat is written into a stage of its own
  (`withStagedFile`) that goes once the chat has read it: a phone's Save stage, a computer's
  `.save_<n>` in the data root's `temp/` (every node start empties it, every wipe takes it)
  (through round 4 it sat in `<cache>/pack_share/` until a wipe, rr3 F7).
- File card wording = ONE helper `file_card_status.dart`, mirrored by the hover bar,
  menu and sheet via `fileBarAction` (stop = `cancel_file_request`).
  `project_file_card_honest_states`.
- A photo or video leaves WITHOUT its location (C-FILES-03): every read of a file being
  sent goes through `media_strip::read_for_send` (`handle_send_file` for EVERY file the image
  path does not convert, `converts_as_image`; `vault_upload_file`); the image conversion's
  fallback arms strip the container too. The strip is chosen by the file's BYTES
  (`content_of`), never its name (HOL-SEC-283): `.heics`, `.jfif`, `.mpo`, `.qt`, no
  extension or a wrong one all clean. A signature alone claims NOTHING: each format also
  checks its header (a text starting "MMORPG", "GIF89a" or "8BPS" stays a text, swept with
  every signature in front of the repo's text files); a failed check falls back to the
  by-name answer. An ISO movie is SOUND when every track is `soun`/`text` (damaged: the
  handler boxes left, else a sound brand, else `SOUND_EXTS`): it keeps its tags and loses
  only `©xyz`, `loci` and the `mdta` capture keys (`strip_sound`). A sound walk that FAILS
  REFUSES (a key list or `meta` that parses to no handler too): the byte scan
  `names_a_place` (`©xyz`/`loci` headers, any location key) is a second guard, never what
  lets a file through; a `moov` past the end makes a CUT movie (`known_box`, as `mdat` did;
  the walk refuses it) and a sound name over unclaimed bytes refuses (not `.aac`); the only cut
  read as whole is a last `mdat` past the end AFTER a walked `moov`, sent untouched only when
  the walk found no `©xyz`/`loci`/key list; top-level user data is walked too (HOL-SEC-287). A GIF is never cut
  (a broken block or junk past `;` refuses), a JPEG keeps an ALLOWLIST of blocks
  (`keeps_jpeg_segment`: SOFn, DHT, DAC, DQT, DRI, SOS, DNL, JFIF/AVI1 APP0, ICC APP2,
  Adobe APP14): tables and headers exactly as long as their fields say (`jpeg_segment_fits`,
  libjpeg's own checks), JFIF/AVI1/Adobe CUT to their fields (`jpeg_fields_len`; a damaged
  length otherwise carries the next block out; Apple's `AMPF` stays), ICC chunks add up
  (`IccChunks`), no `METADATA_MARKS` in a kept APPn; drops other APPn (JFXX too)/COM, and
  REFUSES any other marker, `FF D8` inside a picture included (`jpeg_segment_judged`,
  picture walk AND `embedded_jpeg`, which zeroes instead of cutting). `jpeg_header` tells a
  JPEG by its first payload whatever its marker bytes; a picture without EOI whose last scan
  run holds a trailer mark refuses (HOL-SEC-289). A Motion JPEG keeps every frame (a later frame
  whose walk FAILS ends the stream where the walk stopped if a kept kind was cut, goes on at
  the next picture if one starts there (HOL-SEC-289); any other failure refuses; unwalked
  bytes never leave, HOL-SEC-287), a PSB
  cleans like a PSD, a file ending in Insta360's trailer magic refuses. A video
  keeps every byte position (metadata becomes `free`/Void/JUNK padding), so the file id
  and `vthumb.size` still match. A timed GPS track goes with its
  samples; in a fragmented file it keeps its `trak` and loses the samples its own tables
  list (ffmpeg's `frag_keyframe` first fragment) and its `moof` runs (HOL-SEC-305); a HEIF
  holding a movie has the movie walked too (HOL-SEC-307), and so is a HEIC motion photo's clip
  (top-level `mpvd`, offsets from the clip's start, one budget, unparseable = refused); a JPEG
  motion photo's clip after EOI never leaves (WebP decode, or `strip_jpeg` ends the file at the
  first EOI) (HOL-SEC-308); a `udta`/`meta`/`meco` the movie walk frees first loses the Exif/XMP
  ITEMS it names (their bytes sit in `mdat`, outside the box: freeing the list alone leaves them),
  an `mpvd` inside a movie becomes padding, and a HEIF still holding an Exif/XMP start (or XMP's
  namespaces, any prefix) outside its primary `iinf` is REFUSED; a freed box naming an `iinf` the
  walk did not read, a second `iinf`/`iloc`, a second HEIF `meta` and an unplaced Exif/XMP item
  REFUSE; a new walk site that frees an item-bearing box calls `free_meta`, never `to_free`
  (HOL-SEC-310); Samsung's `sefd` box (capture time, country code, path hash, embedded media) becomes `free` at a video's, a clip's or a HEIF's top level and inside `moov`, unread (HOL-SEC-309); `camm` tracks, `gps ` boxes and
  Matroska attached files that are not fonts go too, fonts and Chapters STAY (Vitalik,
  HOL-SEC-306). TIFF/DNG are cleaned in place by an ALLOWLIST (`TIFF_KEEP`; a new tag stays
  out unless it only lays out or colours a picture; a JPEG it keeps, thumbnail, JPEG strips/tiles or
  `JPEGTables`, loses its APPn/COM payloads in place via `embedded_jpeg`, unwalkable = refused; the
  IFD walk charges every pointer array to a `Budget`, since zero pointers reach no IFD and dodge
  `MAX_IFDS`), JPEG XL keeps its codestream boxes (bare `FF 0A` codestream only as `.jxl`), PSD its
  picture resources (smart objects and PSB refused), 3GP/3G2 ride the MP4 strip (HOL-SEC-277).
  Camera RAW (`RAW_EXTS`, HOL-SEC-278) loses location AND who/when outside the maker note (`RAW_IDENTITY_TAGS`: times, offsets, artist/copyright/owner, serials, image id; Make/Model stay, decoders key on them), never the `TIFF_KEEP` clean: a raw's
  maker note and private tags hold its curves, white balance and black levels, so zeroing them
  breaks its colours. `strip_raw_tiff` (NEF/NRW, CR2, ARW/ARQ/SR2/SRF, PEF, SRW, ORF/ORI) empties
  every GPS IFD in place, zeroes `RAW_PLACE_TAGS` values (XMP, IPTC, Photoshop, GeoTIFF,
  description and the other free text: document/page name, host computer, Exif 3.0 title/photographer/editor, user comment, XP*) and walks every kept JPEG like `embedded_jpeg`; the maker note
  is judged by the format's maker (`maker_note`: Canon/Sony by Make, Pentax/Olympus by header,
  Nikon's own TIFF loses `0x0039`/`0x00C3`, an Olympus/OM note its manometer `0x2020`->`0x0900`/`0x0901` at the note's base (old `OLYMP\0` whole), a Samsung note naming a place REFUSES, any other note
  refuses). `strip_cr3` empties CMT4 to a valid empty GPS TIFF, cleans CMT1/CMT2 the same way, frees
  the XMP `uuid`, keeps CMT3 and the raw. Every cleaned raw then passes `metadata_left` (a `METADATA_MARKS` start left anywhere,
  e.g. a preview inside a maker note, REFUSES; JPEG comments and bare IPTC records are too short to check, a residual). Every other raw
  (RAF, RW2/RWL, 3FR, DCR/KDC, MOS, IIQ, X3F, MRW, CRW...) is refused; a `.raw` refuses only when
  its bytes start like a camera file. A GPR is a DNG (`IMAGE_EXTS`). A new raw format joins
  `raw_maker` only with ExifTool's tag tables checked for maker-note place tags. A
  file is covered when `content_of` claims its bytes; `IMAGE_EXTS`/`VIDEO_EXTS` only refuse
  bytes no format claims under a media name, `RAW_EXTS` picks a raw's maker clean (a new format
  joins `content_of` by signature AND a header check, never by name only; run the
  text sweep). Residuals: subtitle tracks, dashcam GPS blocks inside `mdat`, chapter
  titles, MPEG-TS/AVCHD, WMV, FLV, JPEG 2000, WAV/AIFF chunks, a photo inside an SVG. Media that does not parse is REFUSED
  (`media_strip::REFUSED`), never sent raw; other files keep their bytes. Harness
  `dm_video_send_strips_location_before_it_leaves`. The strip parses a stranger's
  bytes (a received file sent on): it never panics, never recurses or walks a table
  without a bound, holds nothing per sample (HOL-SEC-267..269, 301, 302), never adds
  an offset or size the file chose without a check (a 64-bit box size wrapped `known_box`
  in release; a `moov`/`mdat` size is never summed; reads go through `bytes_at`, sums through `checked_add`, and a sum past the
  end of memory is damage, on 32-bit arm too: `offset_sums` tests), and an honest file's output stays byte for byte
  what it was (`strip_answers_as_0_14_did` digests every answer; change it only with
  a reason).
- A received file reaches NO decoder before a tap (C-FILES-02): `VideoMessageBubble` cuts
  its own poster only for `isMine` or after the user opens it (the sender's header poster
  stands in); a video in an archive view waits for the tap whatever `isMine` says (the archive's
  claim, its exporter's bytes; review y1-archvideo P2); a voice note's duration comes from its Ogg pages in Dart
  (`AudioProbeService.oggDurationMs`), ffmpeg waits for play. `video_thumb_gate_test`,
  `audio_probe_gate_test`.
- A video's poster is the first sampled frame that is lit and past any fade-in (one Dart rule,
  `pickPosterMs`, for ffmpeg and the platform decoders). Phones and macOS cut it with
  AVFoundation / `MediaMetadataRetriever` (channel `hollow/video_poster`), and ONLY for a file
  outside the data root (`AtRest.isManaged`: resolved like `under_data_root`, unsure = managed):
  an attachment there is ciphertext, never copied out in plain, so it goes to ffmpeg's pipe or
  gets no local poster. Every native call has its own deadline on both sides; a hung decode never
  blocks the next poster. The minimal ffmpeg has only `scale`.
  `video_poster_pick_test`, `video_poster_ffmpeg_test`, wiki `services_media_storage`.

## Profile media, frames, showcase

- Avatar frames (#54): the profile carries an ID (`""` / `b:<hue>` / 64-hex), the art
  rides the ASSET RAIL (`AssetKind::Frame`), NEVER the push. Zero layout cost, none on
  voice/call surfaces, hover = the ROW (3 CI guards). `project_avatar_frames`.
- The frame encoder's `FRAME_LADDER` sizes are fractions of the SOURCE's own square (capped
  at 512), floored at `FRAME_MIN_SIDE` 128: ceilings on 512 never shrank a 224 px source, so
  a busy animation only lost quality and was refused (#196). Every rung is tried: what a lower
  quality saves depends on the art (fine noise lost three quarters from 80 to 50, coarse noise
  a fifth), so no size over the cap rules out a later rung. The 1 MiB cap is the `AssetKind::Frame` receipt cap: NEVER
  raise it (0.15.0 receivers enforce it). Refusal copy names the limit and the fix and avoids
  "too large"/"too big"/"too long"/"exceeds", which `friendlyError` swaps for a generic line.
- Save as of a stored picture goes through `image_gate::save_as` (FFI `convert_image_format`):
  the check's verdict first (refused or died twice = never decoded), then
  `image_convert::convert_for_save` as an image-slot job with its own death marks (`save1:` rows,
  rule 2), keyed by DECODE ROUTE (still, or frame by frame), never by format: every format of a
  still decodes alike, so deaths count once for all. One run per route; a run whose caller gave
  up keeps its mark and key until its THREAD ends (never a second decode, a death meanwhile
  still counts). Stopped between frames at 30 s, a still after its decode. Suggested Save names
  keep their extension: the base is shortened under `safe_file_name`'s 200-byte cut. An
  animation becomes an APNG or animated GIF, never frame 0 (#195), capped at 128 MiB. The Files
  sheet on a phone never gets a moving WebP converted: it saves the stored bytes as `.webp`
  (`phoneSaveCopy`), and a still that cannot become a PNG saves as WebP too; only an iPhone's
  Photos save converts an animation (to GIF, see the phone Save bullet). Desktop defaults follow the sent name
  (`saveAsDefaultName`: `.gif` stays GIF, `.webp` stays WebP, else PNG).
- User avatar/banner ANIMATION rides the rail (`AssetKind::Profile`), only the STILL
  rides the push: hash absent = PRESERVE, `""` = clear; the hash is signed with every
  other profile field (`hollow-profile2`, 0.12); ceilings
  (512; 1200x480 **2.5:1**, the SERVER banner stays 3:1; frames square ≤512) never
  upscale; render `imageBytes` > rail > still. `project_profile_media_asset_rail`.
- Profile background (#187): value `1:<still>[:<animation>]` under its OWN signature, both blobs on the
  rail, fetched when a card opens ONLY through `request_profile_background` (`node/background_asks.rs`), never
  `request_assets`: whoever is asked (the owner, or people who share a server) learns that this card is being
  opened, so never call it for a list, a chat or a blocked person. NULL in the store = never heard of, which
  our own announce passes over in silence; `""` = removed. The field carries the stamp of the edit that
  CHOSE the value (`at`), and the later choice wins on every row, or a device that missed a Remove brings the
  picture back. Dart reads it through `profileBackgroundProvider`
  alone. Wiki `emotes`,
  `ui_profile_card`, `security_write_gates` §118.
- Lossy WebP = `node/webp_anim.rs` (`method` 4 everywhere; stills via `encode_still`,
  NEVER the anim encoder). Decide animation from BYTES via `is_animated_image`; a
  `GIF8`/extension branch silently FLATTENS APNG. `project_animated_avatar_encoding`.
- Profile Showcase Board: the wire field is `Option<String>` (absent = PRESERVE, `""` =
  clear); NO relational blocks (VETOED); IGDB authoring-only. `project_showcase_board_impl`.

## Stickers, GIFs, packs, shop UI

- Stickers/GIFs: identity = HASH, not name; Klipy sticker ids carry `~` EVERYWHERE, GIF
  ids are BARE. **ONE block asset per message**, gated at send (`exceedsAssetLimit`),
  never on receive. Pack import re-hashes, never re-encodes. `project_stickers_phase5`,
  `feedback_antialiased_seam_bleed`.
- A file picked to become a sticker, an own GIF or an emote is stranger bytes (a18-packs):
  handed to Rust by PATH (never `withData`, never decoded in Dart), refused over 25 MB before
  it is read, header-checked, then decoded whole by the pure-Rust check under `Budget::UPLOAD`
  (300 frames, 40 M pixels for the transcode, counted at the SOURCE size where the transcoder
  holds whole frames: APNG, and GIF on the emote path) BEFORE any transcoder decoder
  (`node/upload_gate.rs`). Avatars, banners and frames are not on this gate. Removing a
  sticker from a named pack never deletes it (no other pack = Ungrouped); only Ungrouped,
  Delete everywhere and Delete pack take artwork, each after a confirm with a count. Keeping one from a
  message moves no bytes: only a blob already stored AS that kind. Own GIFs ride
  `[a:g:hash:w:h]`, NEVER a new token or `AssetKind` (0.15.0 would show raw text). Pack
  management lives on Settings > Stickers, GIFs & emotes; the picker keeps pick, upload, share
  to this chat and Manage. Wiki `emotes` "Pack management and own GIFs", `security_write_gates` §98.
- Shop UI ONLY behind `shopAvailableProvider` (the store verdict, always on elsewhere
  since 0.12). CLI for packs: `rust/hollow_art`. `project_shop_app_client`.
- The item dialog mirrors the website's item sheet (same content, same order; change both).
  Buy on Ko-fi stays DISABLED until the right-to-cancel box is ticked, unticked on every
  open (EU consent before paying; the app's Buy skips the shop's own page). Artist links,
  face, name, bio come from Rust already cleaned (`sanitize_link`, `clean_line`/`clean_block`)
  and open only via `openUntrustedUrl`. Wiki `hollowpack`, `security_write_gates` §72.
- A thumbnail from a peer (file-card blur, video poster, link-card thumb) reaches Dart
  ONLY via `image_convert::peer_thumb_for_display` (pure-Rust decode + our own re-encode,
  or dropped); never change the stored bytes, they sit inside the author's signature.
  Since 0.13 every peer image that renders without a tap passes `node/image_gate.rs` (a pure-Rust full decode) before Skia sees it (AR-28 closed; a check the process died in is tried once more, two deaths hold the bytes a day, a third refuses them for good: `image_gate::step`); HEIC and AVIF are never drawn as images, they go as plain file cards (convert on send = follow-up). HOL-SEC-151.
- Every place lib/ hands bytes to Skia (`Image.memory`, `MemoryImage`, `Image.network`,
  `FadeInImage.memory*`, `instantiateImageCodec*`, `decodeImageFromList`, `ImmutableBuffer.from*`,
  `ImageDescriptor`, the byte-taking widgets `AnimatedGifImage`, `HollowAvatar(imageBytes:)`,
  the showcase views, and the caches those widgets paint from: `setAvatar`, frame and profile
  animation `seed`, the server icon/banner `applyLocalWrite`;
  tear-offs and calls split across lines count too) is counted per file in
  `test/image_file_decode_guard_test.dart`, each file
  with where its bytes come from (gated, own, or a catalog our own search asked). A new site
  fails CI until it is listed; peer bytes get there only through a gated getter
  (`AttachmentImage`, `emoteBytesProvider`, `get_avatar`/`get_banner`, the server and showcase
  getters). Swept 2026-10-31 (track b14-images): no peer site bypassed the gate.
- No OS decoder parses a peer's image (#154): an OS notification gets only bytes or pixels we
  made. Message banners and desktop toasts take `get_push_profile`'s avatar, the iOS
  push hints `get_notification_avatar` (Rust `notification_icon`: our PNG of the checked
  still, rendered in the check's slots, cached by digest; the hints file `<master>.png`
  holds only that PNG and the NSE attaches nothing else, by name and PNG signature), the
  Android call face and a voice room's server picture raw RGBA (`renderOsCallAvatar` from
  `get_avatar` / `get_server_avatar`, the only reads `os_call_service.dart` may make, pinned
  by the guard; a still over 4x the side decodes scaled, aspect kept, `osCallDecodeSize`).
  A new site is listed in `image_file_decode_guard_test.dart`.
- Sender-side link-preview fetches go through the `PublicResolver` client: no loopback,
  private, link-local or metadata address on any hop, no proxy. HOL-SEC-148.
- Vault shard streams ride `vault_ops::shard_stream_id(cid, si, from, to)`, never the
  content id (one id per transfer, both ends derive it).
- File streams likewise ride `file_handler::file_stream_id(fid, from_device, to_device)`
  (session 35, decision E): never the file id on the wire, a send temp per transfer
  (`.stream_send_{stream_id}.tmp`), bytes complete only the file whose pending header their
  own sender gave us (`file_of_stream`), early bytes wait under their stream id. Dart sends a
  file or shard only on that exact device's data channel, never a sibling's.
- The archive viewer's attachments are content files: each load seals them into
  `data_dir()/temp/archive_view_<random>/` (at_rest, never plain; nothing lands without the key
  ring), the viewer reads them through `AtRest`/`AttachmentImage`, its videos and voice notes play
  through the loopback (`atRestMediaUrl`; `at_rest_server` serves `temp/archive_view_<hex>/<file>`
  ONLY while a load holds that folder, never the rest of temp/; it once served none of temp/,
  and through 0.15.2 the plain OS temp copies lay outside the data root, so no archived video
  played from v0.12.0 to Dec 19; voice notes fell back to the bytes), a video's poster is cached in that same
  folder (`VideoThumbnailService.thumbCachePathFor`, never files/; `at_rest` refuses any write
  into a view folder no load holds and never makes one, so a cut ending after close cannot bring
  it back), and with no poster the card names the file. They go with their key
  rows when `importedArchiveDataProvider` is disposed (`close_archive_view`, which refuses any
  other folder), at a process's first node start (`wipe_temp_dir`; a node restart inside a
  running app spares a folder an open viewer holds, `at_rest::hold_in_temp`, rr3 F8) and in
  every wipe. An imported archive itself is a kept pick: sealed in `kept/` on a phone, read via
  `at_rest::read_all`. Verifying an archive
  writes nothing. Through 0.15.2 they sat in plain in the OS temp, never deleted (a node start
  removes those). R-AR-19, wiki `rust_archive`.
- Any zip we unpack names entries via `enclosed_name()` against an allowlist and a size
  budget (snapshot import, archive viewer, updater). HOL-SEC-129. The budget is a cap PER
  ENTRY plus one for the whole zip, counted in bytes actually inflated (`Read::take`,
  `zip_budget::UnpackBudget`), never the header's size: sticker packs (`open_pack`, which
  the chat card runs on every received pack unasked), shard bundles (`check_shard_bundle`),
  `.hollowpack`. A hostile fixture needs a VALID manifest, or the entry checks never run.
  HOL-SEC-205, wiki `security_write_gates` §73.
