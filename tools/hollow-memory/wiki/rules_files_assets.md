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
- A declined push and the answer to a later ask share ONE stream id (`file_stream_id`), so
  everything that un-declines goes through `DeclinedFiles::lift`, never `remove`: it remembers
  a push whose bytes are still on their way, and the answering Olm header names those exact
  bytes (`declined_push_bytes`, a temp path in `PendingFileStream.stale_push`; none found =
  no mark), so only they are dropped without the safety re-request. Never skip "the next
  failure": the push may already be gone and the failure the answer's own. On the sender, a
  peer's ask REPLACES our own push of that stream (`relay_plan`); only a running answer meets
  `Running`. Fixed Nov 26 (a16-flakes), wiki `rust_file_handler` "A declined push still on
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
- FFI `send_file` answers whether the node has READ the file (`send_file_after_read`, the
  waiter rides `SendFilePayload.read`; a dropped command or 15 s = `false`). A caller
  deletes a temp it sent ONLY on `true` (the three composers' voice recording, the vault
  video's poster): a queued send that lost that race failed silently (#181).
- Vault-only is decided ONCE (`finish_send_file`, passed to `send_channel_file`); the
  sender keeps whole every file the vault will not hold (`store_full_file =
  !use_vault_only || voice note`). A restricted channel's file and a genuine voice note
  (`is_voice_note_exempt` = Dart `isGenuineVoiceNote`, never vaulted by Dart either: nothing
  plays one from the vault) are pulled from the sender. Two decisions in two places once
  left a restricted file on a 6+ server held by nobody.
- Sender stream temps (`.stream_send_*.tmp`) are deleted after WS-relay sends unless
  `pending_webrtc_sends` owns them; a boot-time sweep mops orphans.
  `feedback_stream_send_temp_cleanup`.
- Storage Manager: caps ENFORCED via `enforce_storage_caps` on `FileCompleted`.
  `project_storage_manager`.
- `get_missing_file_ids()` checks DISK, not just the DB: files can exist without
  `completed_at`.
- A file only the vault holds (a content id, not a picture) is never ASKED of a person: from
  six members on its sender keeps no whole copy either, so every ask ends as "gone". Manual
  downloads go through `startManualAttachmentDownload`, which picks vault or holder; the
  viewport sweep skips such files (`sweepTakes(vaulted:)`). A landed plain file offers Save on
  its own card: it is ciphertext under its file id, so nobody can find it on disk (#206).
  Wiki `ui_message_bubbles`. The content id reaches a member only with the vault manifest,
  which rides the channel's relay ring beside the card (0.15.2). A member who was away gets it
  only if the server's catch-up is on, the ring still holds it, the MLS epoch has not moved and
  no later post was stored by a push fetch; channel sync never hands it over, so past those the
  card's Download is dead. Wiki `rust_vault`.
- A vault upload asks `channel_uses_subgroup` twice: when it starts and in
  `handle_vault_upload_prepared`, because the encode runs off the loop. Refused there, nothing
  leaves and the local shards go; the sender reads "Members can't open ..." when no whole copy
  is left here for members to pull (`UPLOAD_LOST`, matched by Dart's `kVaultUploadLost`).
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
- No Save sheet or dialog opens, and nothing is decrypted, while the app is locked:
  `saveFromPhone`, `saveBytesFromPhone` and `pickSavePathFor` ask, on a phone only once it is on
  screen again (`rules_mobile_push`, App Lock). A new Save calls one of them.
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
  animation becomes an APNG or animated GIF, never frame 0 (#195), capped at 128 MiB. Phones
  never convert a moving WebP: they save the stored bytes as `.webp` (`phoneSaveCopy`), and a
  still that cannot become a PNG saves as WebP too. Desktop defaults follow the sent name
  (`saveAsDefaultName`: `.gif` stays GIF, `.webp` stays WebP, else PNG).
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
- Any zip we unpack names entries via `enclosed_name()` against an allowlist and a size
  budget (snapshot import, archive viewer, updater). HOL-SEC-129. The budget is a cap PER
  ENTRY plus one for the whole zip, counted in bytes actually inflated (`Read::take`,
  `zip_budget::UnpackBudget`), never the header's size: sticker packs (`open_pack`, which
  the chat card runs on every received pack unasked), shard bundles (`check_shard_bundle`),
  `.hollowpack`. A hostile fixture needs a VALID manifest, or the entry checks never run.
  HOL-SEC-205, wiki `security_write_gates` §73.
