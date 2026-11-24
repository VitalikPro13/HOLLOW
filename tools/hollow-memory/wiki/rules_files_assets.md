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
  evidence. Wiki `security_write_gates` §82.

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

## Storage nodes, client side (0.16, tracks S3, S4)

Gates and tests: `security_write_gates.md` section 87 (the node itself: section 86; the HTTP client: section 88). Traps:
- Anything naming a node endpoint (an offer, a NodeBook page, an own node setting) goes only to devices `Roster::authority()` counts (`node_offer::endpoint_audience`), never by the DM fan-out's or `devices_for`'s list alone: those hold devices that only waited seven days.
- The node's clock comes only from a `/status` signed over OUR challenge (`storage_nodes::fresh_status`); `Hbp-Time` and pass times are node time, so a skewed phone still writes. Passes live in RAM, one per device and node, minted again under 7 days left.
- Request bytes are signed in ONE place, `storage_nodes::signed_headers`, over `hbp_auth::req_bytes` (S2's file, copied unchanged; never edit it here).
- The pusher (`storage_nodes::tick` on a 30 s timer, a background task per device) sends our roster to the current node while it lacks it and to a node used in 30 days (`node_endpoints_seen`) that lacks a removal, while a device that named it still counts (three tries a day); it needs `storage_nodes::set_transport` (S4's HTTP client), and does nothing until one is set. A served roster lands with no transport sender and no pending joins (`ingest_node_served`).
- An answer (`NodeChoiceStmt`) names the exact offer it answers (`offer_hash`); read answers only through `node_offer::current_choice`, never `row.choice()` with an address compare: an answer to a withdrawn offer of the same address answers nothing, and a re-signed offer is asked about again.
- An old node (not our current one) is pushed to only while a device that named it still counts, at most three times a day; a removed device's own node gets nothing.
- Periodic offer passes sign only on our lowest counted online device and start a full period after launch; the person's own change signs on the device it was made on.
- Log lines name no endpoint, node key or blob id.
- Talk to a node ONLY through `node/hbp_client.rs` (S4): it pins judged addresses (a friend's node: public only), never follows redirects, proves the node's key by a challenge-signed status before every use, and hands up only chunks that verified. A new caller passes `NodeTarget { own }` honestly (`own` = our identity's own node; it lifts the address rule only). `ReadFailure::bad_ref()` = strip the BlobRef; `gone_everywhere()` = honest "gone"; anything else = try another way. The pusher's transport is installed at swarm start (`hbp_client::install`, not under `cfg(test)`).
- The log scan (`hbp_client_scan.rs`) reads every `hollow_log!` in the crate: nowhere `url`, `uri`, `host`, `reqwest` or an `id.hex()`; in the storage files only `why`, `sender`, `n`, `count`, `code`, `status`, never inside a `map_err` closure (map a reqwest error to `HbpError` first; its text names the URL). A new storage-node file (S5, S6) joins `STORAGE_FILES` when it lands; a type carrying an endpoint, key or pass gets a redacted `Debug`.
- No client-wide read timeout on a node's reqwest client (it runs from the request's start and cuts slow uploads): body reads time out per read (`next_piece`), a range read per chunk at the rate floor.
- The pusher skips its store lease while this device has no node of its own and none used, until an own node setting lands (`storage_nodes::nodes_moved`, called by `node_offer::ingest_own`), the roster moves, or 10 minutes pass.

## Storage node blobs (0.16, track S5)

Gates and tests: `security_write_gates.md` section 89. Traps:
- A blob ref is a claim: it is used only through `blob_ref::bound_blob` (pin recomputed against the author's own v4 row at every read). Never read `files.blob_json` anywhere else and never add it to FILE_COLS or StoredFile (source guard).
- A bad ref is STRIPPED (`blob_ref::lenient`, `ingest_*`), never a refusal of its header, card or item; any new carrier of a `blob` slot uses `deserialize_with = "blob_ref::lenient"`.
- The supply rule and the serve rule are the same rule: a holder serves a ref only to devices that would accept it from that holder (`serve_for`); keep them in step.
- A new Relay-lane carrier of a file card uses `PublicFileMeta` / `PublicSyncItem`, never `SyncFileMetaItem`.
- v4 only behind `blob_send::sends_allowed(device)` (the relay's stated floor on THIS session); a seal and the file id come from ONE pass (`seal_for_send`).
- A node-only card (`blob_ref::node_only`) takes bytes only from a node: every new peer-bytes path asks it. Node-only is a RECORDED mark (`files.node_only`, set where a ref landed the card), never "over the limit and no share ref": a Share card synced by catch-up has no share ref and must stay pullable.
- Our own post's placement job goes to the placer only after its DM row is written; the placer re-checks `bound_blob` first.
- The relay floor (`blob_send::note_relay_floor`) is written only by the main node's session: the push fetch logs in as the same device.

## Storage node fills (0.16, track S6)

Gates and tests: `security_write_gates.md` section 90. Traps:
- A fill reads its ref only through `bound_blob` (source guard `s6_only_bound_blob_feeds_a_fill`) and re-judges ref, node and block before every window and at completion.
- A node can never strip a ref: only a Ref fault or bytes whose hash differs from the committed one do. A gate refusal of bytes that hash right is OUR slip (`Local`).
- The partial's name is bound to (file id, blob key); never reopen a partial for another ref (GCM nonce reuse). The path route refuses only partials and transfer temps by their exact prefixes (`at_rest_server::in_flight_name`); a dot-named user file plays, so never refuse dot-files wholesale (HOL-SEC-254). Only the `~fill/` stream serves a partial.
- A partial whose ref no longer binds (prune, clear, strip, re-pin) is unlinked at the fill's next window (`Halt::Unbound`); a block or withdrawn offer (`Halt::Paused`) keeps it. A file that lands any other way moves its live stream to the final file (`blob_stream::file_landed`, from `to_ffi_event` and the fill's own re-checks), so a player mid-file goes on.
- A fill's `NodeFillEnded` applies only while its leg is `Running` with the same fill generation (`NodeAsk.fill_gen`, from `blob_fill::start_fill`): a cancelled fill learns of the cancel only at its next window (up to 16 MiB later), and its late end must not decide the new tap's leg, even when the new tap's own fill already runs. Its guard frees only its own generation's slot. Clear downloads sends `ForgetFileAsks` so neither a peer retry nor a node leg brings a cleared file back.
- While a node leg runs, no peer is asked (one holder at a time); with no free fill slot the peers go first. Only a TAP (`RequestFileTapped`, Dart `explicit: true`) may start a fill above the auto-download size or reset a backed-off leg.
- A leg's failed tries live in `NodeAsk.tries` while its fill runs (the leg itself is `Running` then): drop that and a dead node is retried at the first backoff step forever, never reaching `node_unreachable`. A NEW offer (`node_offer::ingest_offer`) or a change of our own node (`ingest_own`) calls `blob_fill::note_node_changed`, which moves the author's generation (re-arming `Changed` legs) and clears its breaker.
- The harness block `// e16-s6` drives the ladder end to end against a scripted TLS node (`S6Node`: evict, down, tamper, key swap, hold a window); a ref the author never posted is planted with `s6_plant`. `blob_stream::FillStream::url` may start the loopback, which blocks on the runtime: call it off a tokio worker (`node_stream_url` is an async frb fn and runs it in `spawn_blocking`). The fill marks each chunk present inside its sink right after the write (tests use 2-chunk windows, production 16, which hid a per-window delay).
- `file_asks::advance` and `file_handler::handle_request_file` return boxed futures (`BoxedStep`): the swarm awaits them inline in its RequestFile and retry arms, and the S6 growth of `advance` overflowed the 2 MiB Windows debug worker stack in 19 harness tests (calls, servers, rosters) until they were boxed. Keep new work in them behind that box.
- Every hide reaches the partial through `drop_blobs_after_hide` -> `blob_fill::forget_partials` (no store access there: it runs inside the hide). The wipe calls `blob_fill::stop_for_wipe`, which only SIGNALS (flags, `STOPPED`, revoke): it never waits on a fill, a node read, a lease or a lock, and no book lock (`blob_fill::with`, the `blob_stream` book) is held across an await, a network call or disk I/O (`a_wipe_returns_at_once_while_a_fill_is_mid_chunk`).
- Play hands the player the loopback URL only once the first and last chunks are here (`node_stream_url`, `READY_WAIT`); the loopback's waits (`FILL_HEAD_WAIT`, `FILL_CHUNK_WAIT`, 19 s, then a CUT, never a 503) come from the player measurements (Nov 23: AVPlayer, ExoPlayer, and fvp on macOS and Windows all hold 20 s and reconnect after a cut, mid-body and after a seek; only AVPlayer fails a 503 on its first request).
- Under `cfg(test)` a device with no `blob_fill::set_client` gets no node leg, so harness nodes never reach a node.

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
  on screen; share auto-start asks the same; a cut push is re-asked only while on screen;
  the post-link `recent_files_sweep` takes DM files only. The push fetch node keeps no channel bytes. A
  new path that writes peer content from a server to disk asks the same question. The set
  (`node/on_screen.rs`) is process-global and defaults to "nothing" in builds, "everything" under `cfg(test)`
  (tests that predate it); its own tests set channels under `OnScreenReset`. Wiki
  `security_write_gates` §77.
- The sender side needs the `FileCompleted` emit too: a new `FileHeader`/`StoredFile`
  field misses the sender's UI unless the send path emits it. `feedback_sender_file_completed`.
- Share-backed large files (>34 MB): `FileHeader.share_ref` bypasses the size checks in 3
  places; skip `PendingFileStream` when `share_ref.is_some()`; >34 MB prompts
  `confirmLargeFileShare`. `feedback_share_backed_files`.
  DM headers carry it too (`DmFileMsg.share_ref`; a share-backed DM file sends the caption
  and a metadata-only header, never bytes): until 2026-10-01 `build_dm_file_header` dropped it,
  so a DM file over 34 MB was refused for its size. Harness
  `a_share_backed_dm_file_reaches_the_friend_as_a_share`; fleet `regress_media`.
- Sender stream temps (`.stream_send_*.tmp`) are deleted after WS-relay sends unless
  `pending_webrtc_sends` owns them; a boot-time sweep mops orphans.
  `feedback_stream_send_temp_cleanup`.
- Storage Manager: `enforce_storage_caps` on `FileCompleted` enforces the emotes and GIFs cap
  only; server media has the media budget (below). `project_storage_manager`.
- **Media budget (0.16, track S10, `node/media_budget.rs`, wiki `security_write_gates` §91):** the
  ONLY evictor of server media (files/, shares/, vault_cache/; audio_cache trimmed by age and size).
  Traps: stamp a view only at DISPLAY entry points (`read_at_rest_image`, `at_rest_media_url`,
  `export_at_rest`, `convert_image_format`, cached `vault_download_file`, each at-rest server
  request), never in `node/at_rest.rs` (sends and peer requests read too). Mark the row
  (compare-and-set) THEN remove via `at_rest::remove_if_uid` with the uid read before the mark,
  never `fs::remove_file`. The exempt set (streams, asks, sends, live shares) is built ON the
  event loop, the pass runs in `spawn_blocking`. Own posts are judged by identity (`own_ids`: the
  stored roster's devices, removed ones too), never `is_mine` alone (sibling posts land with
  `is_mine = 0`). Count `disk_bytes`, never `size_bytes`. An evicted row refills only through a
  TAP (`FileReceipt.tapped`) or a stream that tap let in (`tap_admitted`); a new pull path that
  is not a tap must stay non-tapped, and a new header arm must call `evicted_refill_refused`. Only
  bytes that are there count (`candidates`, shared with the usage line: never a second count). A
  `vault_cache/` name is a content key only when `is_content_id` (sender-named share downloads
  are paths). A pass step that fails skips its file and still reports the rest; bytes that stay
  put the row back. Never flush the view book on a display call's or the at-rest server's thread.
  Clear vault cache takes only spare reconstructions (no row or share names them, not in use);
  Keep & Seed moves the card rows with the bytes. A harness test shares one files folder across
  nodes: write a holder's copy back by hand after a pass.
- `get_missing_file_ids()` checks DISK, not just the DB: files can exist without
  `completed_at`.
- File card wording = ONE helper `file_card_status.dart`, mirrored by the hover bar,
  menu and sheet via `fileBarAction` (stop = `cancel_file_request`).
  `project_file_card_honest_states`.
- A photo or video leaves WITHOUT its location (C-FILES-03): every read of a file being
  sent goes through `media_strip::read_for_send` (`handle_send_file` for videos and HEIF,
  `vault_upload_file`, `share_create_for_send`, which shares a cleaned copy from
  `shares/send_*/`); the image conversion's fallback arms strip the container too. A video
  keeps every byte position (metadata becomes `free`/Void/JUNK padding), so the file id,
  `vthumb.size` and the share manifest still match. Media that does not parse is REFUSED
  (`media_strip::REFUSED`), never sent raw; other files keep their bytes. Harness
  `dm_video_send_strips_location_before_it_leaves`.
- A received file reaches NO decoder before a tap (C-FILES-02): `VideoMessageBubble` cuts
  its own poster only for `isMine` or after the user opens it (the sender's header poster
  stands in); a voice note's duration comes from its Ogg pages in Dart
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
- User avatar/banner ANIMATION rides the rail (`AssetKind::Profile`), only the STILL
  rides the push: hash absent = PRESERVE, `""` = clear; the hash is signed with every
  other profile field (`hollow-profile2`, 0.12); ceilings
  (512; 1200x480 **2.5:1**, the SERVER banner stays 3:1; frames square ≤512) never
  upscale; render `imageBytes` > rail > still. `project_profile_media_asset_rail`.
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
  Since 0.13 every peer image that renders without a tap passes `node/image_gate.rs` (a pure-Rust full decode) before Skia sees it (AR-28 closed); HEIC and AVIF are never drawn as images, they go as plain file cards (convert on send = follow-up). HOL-SEC-151.
- Every place lib/ hands bytes to Skia (`Image.memory`, `MemoryImage`, `Image.network`,
  `FadeInImage.memory*`, `instantiateImageCodec*`, `decodeImageFromList`, `ImmutableBuffer.from*`,
  `ImageDescriptor`, the byte-taking widgets `AnimatedGifImage`, `HollowAvatar(imageBytes:)`,
  the showcase views, and the caches those widgets paint from: `setAvatar`, frame and profile
  animation `seed`, the server icon/banner `applyLocalWrite`, the `guestServer*Provider` writes;
  tear-offs and calls split across lines count too) is counted per file in
  `test/image_file_decode_guard_test.dart`, each file
  with where its bytes come from (gated, own, or a catalog our own search asked). A new site
  fails CI until it is listed; peer bytes get there only through a gated getter
  (`AttachmentImage`, `emoteBytesProvider`, `get_avatar`/`get_banner`, the server and showcase
  getters). Swept 2026-10-31 (track b14-images): no peer site bypassed the gate.
- Sender-side link-preview fetches go through the `PublicResolver` client: no loopback,
  private, link-local or metadata address on any hop, no proxy. HOL-SEC-148.
- Vault shard streams ride `vault_ops::shard_stream_id(cid, si, from, to)`, never the
  content id (one id per transfer, both ends derive it).
- File streams likewise ride `file_handler::file_stream_id(fid, from_device, to_device)`
  (session 35, decision E): never the file id on the wire, a send temp per transfer
  (`.stream_send_{stream_id}.tmp`), bytes complete only the file whose pending header their
  own sender gave us (`file_of_stream`), early bytes wait under their stream id. Dart sends a
  file or shard only on that exact device's data channel, never a sibling's.
- Any zip we unpack names entries via `enclosed_name()` against an allowlist and a size
  budget (snapshot import, archive viewer, updater). HOL-SEC-129. The budget is a cap PER
  ENTRY plus one for the whole zip, counted in bytes actually inflated (`Read::take`,
  `zip_budget::UnpackBudget`), never the header's size: sticker packs (`open_pack`, which
  the chat card runs on every received pack unasked), shard bundles (`check_shard_bundle`),
  `.hollowpack`. A hostile fixture needs a VALID manifest, or the entry checks never run.
  HOL-SEC-205, wiki `security_write_gates` §73.
