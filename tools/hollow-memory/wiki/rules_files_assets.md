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
- A content file's bytes are synced BEFORE it takes its name (0.16, `storage/durable.rs`): its
  row says complete at once, and nobody asks for a complete file again. A new way for a file to
  land goes through `at_rest::{write_all, seal_from, rename}`. Files left short by a power cut
  heal at start (`reset_stale_file_paths`, `rust_storage_db`).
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

## Storage nodes, client side (0.16, tracks S3, S4)

Gates and tests: `security_write_gates.md` section 121 (the node itself: section 101; the HTTP client: section 103). Traps:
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

Gates and tests: `security_write_gates.md` section 104. Traps:
- A blob ref is a claim: it is used only through `blob_ref::bound_blob` (pin recomputed against the author's own v4 row at every read). Never read `files.blob_json` anywhere else and never add it to FILE_COLS or StoredFile (source guard).
- A bad ref is STRIPPED (`blob_ref::lenient`, `ingest_*`), never a refusal of its header, card or item; any new carrier of a `blob` slot uses `deserialize_with = "blob_ref::lenient"`.
- The supply rule and the serve rule are the same rule: a holder serves a ref only to devices that would accept it from that holder (`serve_for`); keep them in step.
- A friend may hand back the ref of OUR own post (by DM catch-up only: we may have lost every device). It is LENT (`files.blob_lent`, R-SN-34): our own device's ref replaces it, `serve_for` gives it to nobody, and only a completed fill proves it, in the write that completes the file (`complete_from_blob`: two writes left a good ref lent for ever after a crash between them). A lent ref that names no node of ours is never fetched, so it never fails: a later one that names our node takes its place, and the friend stays on the ask list until one does. A new path that binds, serves or strips a ref must ask which it is; strip through `strip_blob` with the failed partial's tag, never by file id alone. The pin does NOT cover the key, so a bound ref can still be false.
- A device holding a large post without its ref asks for it in its next DM ask (`refs`, R-SN-35). Do not put the ref into the DM change key: a copy that may never have the ref (a friend who declined our node, any 0.15 app) would differ at every connect.
- No Relay-lane frame carries a file card (public channels are gone, 0.14.4); a new one would need a type that can never hold a `blob` ref.
- v4 only behind `blob_send::sends_allowed(device)` (the relay's stated floor on THIS session); a seal and the file id come from ONE pass (`seal_for_send`).
- A node-only card (`blob_ref::node_only`) takes bytes only from a node: every new peer-bytes path asks it. Node-only is a RECORDED mark (`files.node_only`, set where a ref landed the card), never "over the limit": a card over the limit that came without a ref stays pullable from its holder. Only an UNASKED header takes the node exemption; an asked holder's answer is held to the send limit (MR-1).
- Our own post's placement job goes to the placer only after its DM row is written; the placer re-checks `bound_blob` first.
- The relay floor (`blob_send::note_relay_floor`) is written only by the main node's loop, from `WsEvent::RelayFloor` (the relay's `client_floor` at login and resume, e16-a9): the push fetch logs in as the same device. `SessionLost` and the loop's start clear it (`forget_relay_floor`): "no session" and "a relay that told no floor" are different answers (`relay_answered`), since a large send waits for the first and is refused by the second; never read a floor through `ws_client::relay_domain()` (a node-loop task-local the staging FFI cannot see).

## Storage node fills (0.16, track S6)

Gates and tests: `security_write_gates.md` section 105. Traps:
- A fill reads its ref only through `bound_blob` (source guard `s6_only_bound_blob_feeds_a_fill`) and re-judges ref, node and block before every window and at completion.
- A node can never strip a ref: only a Ref fault or bytes whose hash differs from the committed one do. A gate refusal of bytes that hash right is OUR slip (`Local`).
- The partial's name is bound to (file id, blob id, key and nonce prefix: `part_tag`); never reopen a partial for another ref (GCM nonce reuse). The path route refuses only partials and transfer temps by their exact prefixes (`at_rest_server::in_flight_name`); a dot-named user file plays, so never refuse dot-files wholesale (HOL-SEC-254). Only the `~fill/` stream serves a partial.
- A partial whose ref no longer binds (prune, clear, strip, re-pin) is unlinked at the fill's next window (`Halt::Unbound`); a block or withdrawn offer (`Halt::Paused`) keeps it. A file that lands any other way moves its live stream to the final file (`blob_stream::file_landed`, from `to_ffi_event` and the fill's own re-checks), so a player mid-file goes on.
- A fill's `NodeFillEnded` applies only while its leg is `Running` with the same fill generation (`NodeAsk.fill_gen`, from `blob_fill::start_fill`): a cancelled fill learns of the cancel only at its next window (up to 16 MiB later), and its late end must not decide the new tap's leg, even when the new tap's own fill already runs. Its guard frees only its own generation's slot. Clear downloads sends `ForgetFileAsks` so neither a peer retry nor a node leg brings a cleared file back.
- **No message says that a copy to the node has ended** (a placement row is the sending device's own; the ref reaches our other devices with the post, before the copy), so a device that asked too early asks again (`file_asks::pending_due`, at most two files of one author at a time, as many as load at once). While a device of the author is online it waits an eighth of the time waited so far, 15 s to an hour (`pending_wait`, about 200 rounds in a week on a steady connection; the retry tick is 20 s in the app, so the real waits are 20, 40, 60 s: after a copy of 3 to 5 minutes up to about 40 s; counted from when they came online or the author's newest waiting file was asked for); with none online nothing is being copied and the old steps hold (1, 5, 15, 30, 60 min). The files waiting on one node take turns (`NodeAsk.probed`), so a copy that never comes holds back no other. A running one that is stopped never says it ended (`cancel` drops the ask), so the next look notices that none runs and goes on. Reads have no budget on the box; do not go under 15 s.
- Our own post on a node this identity has not set (a phrase restore) reads `own_node_unset`: "Connect your storage node to download this file.", and a tap on the card opens Settings > Storage node. Only when that is the cause (`blob_ref::wants_own_node`: ours, pinned, no node set) and no peer can help (over the send limit, or a peer said it has no copy). `NodeAsk.unset` holds our node's generation. Any statement about our node moves it, a removal too, so the retry tick (`file_asks::rearm_node_legs`, the one place that acts on it) reads `own_node` before it clears the mark, asks again and corrects the card. Whatever clears it must leave a new state on the card: with both fill slots busy the leg only queues, which says nothing by itself, so the tick says `requesting`.
- A peer may answer an ask after minutes (its queue, wiki `security_write_gates` §117), when the node already fills the file: the fill gives way to its BYTES (`fills_give_way`), never to a header on the relay, and never while played. A new path that brings a file's bytes from a peer calls `blob_fill::give_way`; one that asks a peer by itself checks `blob_fill::fills` first. The re-ask of a cut stream goes to the node first, so a friend who left half way costs nothing.
- While a node leg runs, no peer is asked (one holder at a time); with no free fill slot the peers go first. Only a TAP (`RequestFileTapped`, Dart `explicit: true`) may start a fill above the auto-download size or reset a backed-off leg. A tap that found no ref counts later too: when the ref lands (a DM catch-up), the retry tick starts that ask's leg; one only a sweep asked for waits for the next sweep.
- A leg's failed tries live in `NodeAsk.tries` while its fill runs (the leg itself is `Running` then): drop that and a dead node is retried at the first backoff step forever, never reaching `node_unreachable`. A NEW offer (`node_offer::ingest_offer`) or a change of our own node (`ingest_own`) calls `blob_fill::note_node_changed`, which moves the author's generation (re-arming `Changed` legs) and clears its breaker.
- The harness block `// e16-s6` drives the ladder end to end against a scripted TLS node (`S6Node`: evict, down, tamper, key swap, hold a window); a ref the author never posted is planted with `s6_plant`. `blob_stream::FillStream::url` may start the loopback, which blocks on the runtime: call it off a tokio worker (`node_stream_url` is an async frb fn and runs it in `spawn_blocking`). The fill marks each chunk present inside its sink right after the write (tests use 2-chunk windows, production 16, which hid a per-window delay).
- `file_asks::advance` and `file_handler::handle_request_file` return boxed futures (`BoxedStep`): the swarm awaits them inline in its RequestFile and retry arms, and the S6 growth of `advance` overflowed the 2 MiB Windows debug worker stack in 19 harness tests (calls, servers, rosters) until they were boxed. Keep new work in them behind that box.
- Every hide reaches the partial through `drop_blobs_after_hide` -> `blob_fill::forget_partials` (no store access there: it runs inside the hide). The wipe calls `blob_fill::stop_for_wipe`, which only SIGNALS (flags, `STOPPED`, revoke): it never waits on a fill, a node read, a lease or a lock, and no book lock (`blob_fill::with`, the `blob_stream` book) is held across an await, a network call or disk I/O (`a_wipe_returns_at_once_while_a_fill_is_mid_chunk`).
- Rust says `node`/`own_node` ONCE, when a fill starts, then sends only progress. Dart keeps that state through the progress (`onFileProgress`, `_fillsFromNode`), because it is what offers Play during the download; clearing it like every other state left the video unplayable until the last byte. Stopping such a download marks the card declined, since the fill hears of the cancel only at its next window and its late progress would bring the bar back. A test of a fill sends the state AND progress.
- Play hands the player the loopback URL only once the first and last chunks are here (`node_stream_url`, `READY_WAIT`); the loopback's waits (`FILL_HEAD_WAIT`, `FILL_CHUNK_WAIT`, 19 s, then a CUT, never a 503) come from the player measurements (Nov 23: AVPlayer, ExoPlayer, and fvp on macOS and Windows all hold 20 s and reconnect after a cut, mid-body and after a seek; only AVPlayer fails a 503 on its first request).
- Under `cfg(test)` a device with no `blob_fill::set_client` gets no node leg, so harness nodes never reach a node.
- A friend's node whose name resolves into a home network (S9 BUG B) is refused as `HbpError::Refused(hbp_client::HOME)`, never the generic "address", and reads `Outcome::HomeNetwork` -> `NodeLeg::Home { generation }` -> card state `node_home` ("...is on their home network, so you can't reach it from here", Try again). Nothing was dialled, so no breaker (`mark_down`) and no backoff retry: only a tap or a new offer (`note_node_changed` moves the generation) tries again; an ordinary card still goes to the peers. Read as Unreachable, it promised "will try again" forever and the owner kept reading "uses it".
- A real download from a friend's node (completed, or refused for a home address) leaves a verdict (`blob_fill::tell_owner`), kept in RAM (`blob_place::keep_health`) and told to each of the owner's counted devices once it is on screen (`node_offer_wire::send_health`, a quiet direct that never parks or wakes a phone: when found, on arrival, on the five minute pass), only while we use that node at that very address, again on a change or after six hours per device. The note names the address by digest, so a moved node starts with no verdict, and carries its age, so an old one told late never replaces a newer find. Never a probe (R-SN-31). Because that stamp is spent once sent, the receiver must never drop a note that changes the answer: `node_offer::take_health` takes every change and paces only the `NodeLinkChanged` notices, the last of which always fires (`security_write_gates` §121 "Health bits"). A limiter on the notes themselves left "can't reach it" up for six hours after a download worked.

## Storage node placement (0.16, track S7)

Gates and tests: `security_write_gates.md` section 107 (the streaming strip it calls: section 108). Traps:
- ONE uploader: only `blob_place` uploads to or aborts on our node (`s7_only_the_placer_uploads_or_aborts`), and only the device that sent the post (rows are device-scoped; a row with no device is dropped, never adopted).
- Never a key from the placement row: every start reads key and nonce prefix through `bound_blob`; the row holds the index only, and the source checks it against the ref's id (`ResealSource`).
- Over 34 MB a file goes ONLY through our node (Hollow Share is gone): a DM or Saved messages file whose route is not Node (`FriendPath::Refused(RefuseWhy)`) is NOT sent, at staging (one toast naming why; no route answer = every large file left out), at the send site (`file_over_limit` from the at-rest header, then the large branch only with a node of ours, `has_own_node`, else 0.14.4's refusal: MR-2) and at the last judge. Never add a fallback lane: a refusal is a `FileFailed`/toast. Our own large post is served to no peer, our siblings included (`file_unservable` = `too_large`, MR-4): they fill from the node.
- The route lives ONLY in `blob_send::send_route` (and its friend half `friend_takes_node`, which `ref_targets` calls): never decide own upload or friend delivery anywhere else, in Rust or Dart. The node's limit is compared to the PADDED size and the quota and budgets to what the node RESERVES (`reservation`).
- The large path never reads a file whole (source guard): one pass through one `at_rest::Reader` handle feeds the sealer, the hash and `at_rest::Writer`; its temp `files/.send_*.tmp` must stay an `in_flight_name` shape (loopback and Clear downloads skip it), so the node start's sweep removes one an earlier process left (`sweep_orphan_temps_at_boot`, only temps older than this process's first node start: a swarm restarted in-process keeps a live pass's temp). Every file is cleaned in that pass by its bytes (`strip_stream::large_clean`: a movie or a movie of sound streamed, a photo or raw through the send strip in memory up to 256 MiB and refused above it as `storage_node:too_big_to_clean` at staging and in the pass, a file the strip cannot clean refused): everything downstream (Writer length, blob size, file id) uses `out_len()`, never the source length (a GIF shrinks), and `finish()` runs after the pass (the Tee reads exactly the length, so nothing else sees a source that grew).
- **Never read a stored file whole without a limit:** one a storage node carried can be gigabytes. Dart: `AtRest.read` refuses a file over 34 MB (`FileTooLargeToRead`, judged by a stat); a caller with its own bound passes `maxBytes`, `null` is only for a file the app wrote from memory, and a new caller joins the judged list in `whole_file_read_test`. Past the limit take `readRange`, `exportTo` or the loopback URL, or do without. Never put that URL on a command line (ffmpeg): any program can read it, and its token opens every stored file; the ffmpeg we ship has no http protocol anyway. So over the limit there is no local poster (the card's stands), no length before play, and no Ogg playback on Windows; a failed poster cut is not repeated in that run. Rust: a picture is read only through `image_gate::file_bytes` (128 MiB, the gate's own limit, judged before the read), and an archive export keeps a file over the send limit as a card (`read_file_for_archive`), since the zip sits in memory on both ends.
- A Save that reads after a system sheet holds the file with `AtRest.keep` (holders counted, refreshed each minute), never a bare `AtRest.hold`: Rust knows one hold a file, so a second holder's release would drop the first's. `saveFromPhone` holds from the tap to its last exit.
- Size a send's source with `large_send::source_len` (plaintext), never the file's length on disk: a source sealed at rest is larger.
- A pass's disk reservation (`Pass.need`) is `disk_space::may_grow` of its copy once the copy exists, never `total - sent` (NTFS allocates the whole length at `set_len`, so free space already lacks it). Never read the store under the `passes()` lock: the event loop, the wipe and the quit guard take it.
- A full disk reads in the at-rest writer's own words (`at_rest::write_error`/`is_disk_full`); every matcher of disk-full text (`blob_fill::disk_full`, Dart `friendly_error`) asks for those words as well as the OS's.
- The send call answers "kept, not read" for a large file once its row stands (`SendRead` is dropped unanswered after `start_large_send`; an answer of `Ok` says "read" and the caller deletes the file), and `Err` when no row could be written, which no restart will tell of: never make it wait on the pass (the composer sends an album one file at a time).
- The large copy keeps its temp name until `finish_large_send` has written its rows (`PassCopy::keep`); a `LargeSealed` dropped before that removes its copy, so never hold one past a refusal expecting the file to stay.
- The large pass reports `NetworkEvent::LargePass` (start, once a second, done) for the keep-alive (`KeepAliveController.onLargePassEvent`) and for the card. Until the post is stored the chat shows only Dart's optimistic card, whose file id IS the message id: `FileTransferState.preparing` on that id draws "Preparing to send" (`PreparingSendLine`; one line for an album's mosaic; "Waiting to send" for one an earlier run left that has no pass yet) from the press until `FileFailed` or the stored card. The first node-only `FilePlacement` reloads the chat for sure (`_largeSendStored`). One that fails instead keeps its card (`FileTransferState.notSent`, only for `viaNode` sends): the same card as any file that was not sent ("One card" below), with Try again (`ChatNotifier.resendFile`: the same file, caption and album under a FRESH message id, never the old one, whose half-written rows Rust still clears; the old row ends only once the new send has one). Deleting such a card, or one still being prepared, ends the send in Rust (`storage_node_end_large_send`) and is local: never a deletion on the wire for a post nobody has; "false" from it means the post may be stored, so the ordinary delete follows. **Never infer "no post" from the chat's loaded page:** it holds the newest 200 rows and a send can be a day old; ask `storage_node_large_send_stored`, and claim nothing when it errors.
- **A large send survives a kill (R-SN-36, `node/large_resume.rs`):** the row in `large_sends` IS the send. Never post one except through `large_send_post`, never start a pass without `large_send::begin` taken BEFORE the row is written or taken up, never report a failure except through `large_resume::fail` (it marks the row first; if the row cannot be written it stays silent, since a card offering Try again beside a pending row could send the file twice). A pass answers to whichever loop runs (`large_resume::node_started`, weak senders), so never capture a loop's channel in it. After a restart the scan (`tick`, 30 s and on the relay's floor) waits for the floor and the node's status, which no start knows yet: judging the route before that would fail every send. A new thing that ends a conversation or a friendship ends its rows too (`large_sends_end_with`). A source path is stored relative to the data root or a picker folder (`storage_node_pick_folders`, told by `main.dart` before anything reads a row): file numbers are compared only within one device number, since a reboot or remount renumbers both.
- **A movie's preview comes after its row.** Dart hands a large movie to Rust uncut (a kill during the cut used to lose the send without a word) and cuts it in `FileTransferNotifier.onSendPrepared`, at the first `LargePass` of its pass, for a new send and one an earlier run left alike (`LargeSendFfi.previewDue`). Never cut one at a start, from `restoreSend` or from its card (`VideoMessageBubble` asks `mayCutForCard`: only after a pass's cut went through): only passes are counted, so a movie whose frame crashes the app would crash it at every start. `storage_node_large_send_preview` must always answer, with nothing when no frame came: the finished pass waits up to 15 s for it. The still rides the header's `thumb` as a small video's does (receivers take it for the kinds `mime_from_ext` calls video, so not for a `.mov`), and `PREVIEWED` in Rust and `_videoExtensions` in Dart are one list (a test reads both).
- **A large send waits for silence, never for a refusal** (`blob_send::unanswered`: no relay session, or our node silent). Silent is `hbp_client::silent`: the last TWO status asks got no answer (5 s each in `large_send::refresh_target`, a proxy's 5xx included), whatever the age of the last status; `route_facts` drops the status of a node that is silent or turned us away, so never read `fresh_status_body` alone to judge a send. One missed ask, or one refusal (a proxy's 404 while the node behind it starts again), only means "ask again": staging asks once more and refuses at once, a pass asks up to twice. Anything the node does for us (`note_worked`) ends it. A DROPPED connection is not the relay case: the session stays held (`Suspended`, floor kept) until the next login, so the post is stored and queued and the card goes on to "On your storage node", which speaks of the copy, not of the friend; only an app that has not reached the relay since its start (or whose next login could not take the session up) waits. Judged before sealing, the pass ends and the scan takes the row up later; judged at the last judge, `large_send::hold` keeps the sealed pass (copy under its temp name, key and index in RAM) and hands the same one over when `large_resume::wake` rings (the relay's answer, the 30 s tick, a send ended, a preview). The same wait takes a database that cannot be read, a clock that is behind the send, and a device its owner removed: none of them says the send is over. Both take the counted try back. Never seal again for a wait, and never drop a held pass into a loop that is gone (`answered` looks for one). The card reads the row at each `LargePass done`: pending and not `running` = "Waiting to send".
- The chat adds the cards of rows without a post in `ChatNotifier.loadHistory` (rows read BEFORE the posts, so a send that becomes a post in between is never missing); `settleInterruptedSends` (from `NodeNotifier.start`, before it listens) takes them up for the toast, the keep-alive and the picks. A send with neither row nor post was ended elsewhere (friend removed or blocked, by a sibling too): `LargePass done` says so, also when no pass ran (`large_resume::tell_ended`), and `loadHistory` settles every such send of its chat (`_endedSends`): the card goes, or gives way to the stored post when it stands among the rows read (above them it only goes, so the scroll-up still starts at the oldest post). It drops only a send Rust is known to have held (`keptSends`, taken BEFORE the rows are read), since a fresh one has no row for a moment. An album's later files are not Rust's yet while an earlier one is taken: deleting such a card calls the send off in Dart (`FileTransferNotifier.callOff`, only for a file `addFileMessage` queued, `FileTransferState.queued`, and `sendFile` has not taken yet, its length read included), or it would go out after its card is gone. A card without a post (`notSentIdsProvider`) is no row to page up from and no read marker (`markDmSeen` takes the newest post instead). A failed card stands where it failed (an album's file keeps its place).
- Both `stop_for_wipe` only SIGNAL. In the large pass check STOPPED before anything names the files folder (`files_dir()` creates it).
- Clear downloads keeps what our placement still needs (`NOT_COPYING`, built from the one `copying_ids!` query); a new disk-path helper there must keep the clause. The Storage Manager names what it kept from `storage_node_kept_files` (the same query, read after the clear). A node-only post's line reads the friend's answer from `blob_send::friend_answer_of` (declined = string 18 with no action: nothing can bring it to them; unanswered = waits for their accept, string 16). That answer comes only with a read, never with a `FilePlacement` event, so `OwnPlacementsNotifier.friendsAnswered` reads it again on every `storageNodeRevisionProvider` change and takes ONLY the answer (the stored row runs behind the events). Unanswered also covers "no offer at all", so the line asks `nodeOfferedToProvider` too: with Nobody, a left-out or unpicked friend it says our node isn't offered to them.
- Calls THROTTLE uploads (`blob_pace`), never pause them; the cap reads call STATE only, and Dart's call-load report is fire-and-forget on samples the stats loops already take. While throttled ONE body runs per device (`body_turn`): a new upload path must call the observer's `before_body` before each body request and `between_bodies` after each body that lands, or two bodies split the bucket under the node's floor and both get cut. The line's speed is learned from every body the node took with no call slowing it (`free_since`), so a call can start inside the first large file. With nothing learned yet, the call's own estimate counts only when the call comes near it (`blob_pace::estimate`): WebRTC raises it little past what it sends, so a voice call reads about 300 kbit/s on any line, and taken as the uplink that held an upload at the floor for the whole call (S9 J8). The other way round, a guess or a speed measured on another network is corrected by the call itself: as trouble begins, what call and upload really got through becomes the line's speed (`Throttle::found`), won back by 0.5 % a clean sample. Without it the upload ramps back into the same trouble every few seconds.
- Only a deletion for everyone deletes from our node (R-SN-32): a blob that lands after its post stopped binding is deleted again only when the row is hidden or the hide's tombstone is still queued (`placements::landed_blob_goes`, read by `finish_placed`). A new path that drops a placement row or unbinds a ref (prune, expiry, strip) deletes only `kind = 'place'` rows, never a tombstone, and writes no tombstone itself (`e16pr_*`). Read an abort's "no such upload" as "maybe committed": DELETE the blob before forgetting the tombstone. A decision about a landed blob and its outcome share one `placement_tx`.
- The send writes the placement job BEFORE the DM row: an unbound post with no DM row yet is waited for (`unbound`), never dropped, until F13's 10-minute bound.
- A dropped row of a node-only post shows string 9 with no action (no Try again: a dropped job never resumes); a placed row stays (its index dropped after 90 days) while its card does, for later deletions, and the health probe samples only placed rows.
- Harness upload tests are Unix-only (a real in-process `hollow-blobd`, `node/blobd_fixture.rs`); claims need a phrase-rooted roster (`roster_book::recover`, as `s7_pair` does). The placer starts on `storage_nodes::tick` (30 s), so harness waits are long.

## Storage node screens (0.16, track S8)

Gates and tests: `security_write_gates.md` section 103 (connect, health reads), section 121 (the foreign offer alert). Traps:
- People read "storage box" (then "box"), the code says storage node: names, keys and wire words keep `node`, no text a person sees does (`test/storage_box_words_test.dart`; Dec 25).
- Every line of the node settings and the privacy rows follows the settings rule: ONE short line that carries the privacy cost, details in the row's `info:` (the "i"), a search entry where the words moved there.
- A node key becomes ours ONLY through `NodeConnectDialog` -> `storage_node_probe` -> the compare step -> `storage_node_connect(endpoint, node_id, token)`, with the node id the probe returned and the dialog showed. Never pass an id from anywhere else (the health book, a typed value), never call connect without the compare step on screen, and never follow a changed key on its own: the key-changed status opens the same dialog, which shows both fingerprints. Rust refuses any other id (`node_connect::compared`) and no FFI sets a node directly (only removal; a source guard pins `spawn_connect` as the one setter), so a Dart slip fails closed, but the Dart tests (`storage_node_ui_test` "first trust") pin the UI half too. The setup token stays on the device: Rust sends only a proof of it.
- **A bad reading of a node must be able to end.** `NodeHealth` is written by status asks AND by what the node does (`note_worked`: a 2xx write, a verified index or chunk); a friend's "not working" note older than that is dropped (`link_health_since`). Dart re-reads the lines on `storageNodeRevisionProvider`, which `FilePlacement` bumps when a placement's state or reason changes (never per percent) and every card state of a node try bumps, ours included (`_heardFromNode`): a new event that proves a node up or down bumps it too. The `node`/`own_node` card state follows `HbpClient::open`, so the reading must be written there, not at the first chunk. `holds: false` survives an upload on purpose (the node lost files), so a probe writes it only from an honest answer.
- After a connect lands, `spawn_connect` calls `HbpClient::trust_again` (clears the changed mark, then reads a judged status), so Settings reads the node's own answer at once. `forget_key_changed` DROPS the health entry; never write a health entry with nothing seen (`note_health` stamps `at_ms` now, and `answers` defaults false): that read as "Not answering. Checked just now." right after a successful connect (S9 ISSUE A). Every failed `/status` logs its `HbpError::kind()` only (`status_failed`).
- A claimed node asks for no token: after a restore from the phrase the person types the address, compares the fingerprint `hollow-blobd node-key` prints (`setup-token` refuses a claimed node) and presses "They match"; Rust shows the node this device's own statements once (R-SN-33). Never send a restored person to `release-owner`: the node keeps its files either way, but it is a trip to the node's computer for nothing.
- **What a person reads when a box can't be reached or refuses is a line of `hbp_client::say`**: what happened and what to do, never the client's word (`connect`, `timeout`), an HTTP status or the box's code; those go to the log (`HbpError::kind`, `refused`). A 429 is three waits: `too_many_refused` (32 refusals from one address, an hour), `daily_writes`/`daily_bytes` (tomorrow), anything else such as `slow_down` or a proxy's own (a minute). `HbpError`'s and `StatusFault`'s Display and `storage_nodes::refused` map to them. A new line is under 160 characters and clear of `friendlyError`'s needles ("timeout", "too long", "not found", "relay"), or people read another sentence (`storage_box_words_test`). A connect whose box went silent after the compare says so; only a key fault reads "a different key".
- The fingerprint is Rust's (`OwnNodeFfi.fingerprint`, `NodeProbeFfi.fingerprint`, `hbp_auth::node_fingerprint`), never re-spelled in Dart.
- Views come only from `storage_node_provider.dart` (sync FFI reads, null on failure); a failed read of our own node is `ownNodeReadFailedProvider`, which Settings shows as a retry row, never as "No node connected" with Connect; events and actions bump `storageNodeRevisionProvider` and every view re-reads. The settings page re-reads every 30 s while open (a `Timer`, never a ticker).
- **The space figures are the last status's, and a write brings none.** After an upload landed, `blob_place::read_figures_after` reads our box's status again, once for all that land within `FIGURES_WAIT` (6 s: the box repeats one status for 5 s, so a read sooner shows the number from before), and tells the app with `NodeLinkChanged` naming our own master id: an open page shows the new number, a page opened later has it. Our other device learns it when its own page opens. No wire message carries it.
- A device that does not lead never looks at our node by itself, so its status is "Checking..." until
  something asks: the settings page does (the Test connection call), once as it opens whatever is known
  (`_look`: the space figures can be from before another device's upload), and while the health is
  `checking` with the 30 s refresh and when a node arrives (`_lookIfUnseen`). Never drive it from
  `build`: a throttled test answers at once and changes nothing, so it would loop.
- A try at a friend's node moves their profile line with no event of its own: the `FileAvailability` states
  of a node leg bump `storageNodeRevisionProvider` (`_heardFromFriendNode`).
- "Can this device reach a friend's node" is what the last real download left in `hbp_client`'s health book; `NodeLinkFfi.their_node_home` adds why (`hbp_client::resolves_home`, the RAM note of this device's last lookup of a name: any address no friend may dial). Settings warns under Address when our own node's address is a home network literal or this device last resolved its name to one (`OwnNodeHealthFfi.home_network`, `kNodeHomeWarning`), only while friends may use the node (mode not `none`); it never blocks (split-horizon DNS, own devices on the LAN). Never add a probe of a friend's node for the UI (R-SN-31: no background contact, no IP exposure).
- A friend's offer is a `DmTimelineMark` (`NodeOfferView`) placed by `dmTimelineMarksProvider` beside the call lines, drawn by `dmTimelineMarkRow` as a `HollowNoteRow` (Hollow mark, the name Hollow, no profile). A new kind of timeline note implements `DmTimelineMark` and joins that switch; never a floating card or a fake message row. A blocked person's offer is not shown and never notifies.
- Grants: under "All friends" the list is who is LEFT OUT (`NodeSharingView.leftOut`), so "Stop offering" for one friend never turns the choice into "Picked friends" and later friends still get offers. Each choice keeps its own list (S9 BUG F): every `setGrants` call sends BOTH lists (`picks:` and `leftOut:` are required), and Rust signs both (`OwnBody::Grants { picks, left_out: Some(..) }`, `node_offer::grants_body`; `grants()` returns `GrantLists`). A switch that sent only the new mode's list wiped the left-out friends, who then got the node after a switch back. A statement with `left_out: None` predates this: its one list `picks` belongs to its mode (`GrantLists::of`), and its signed bytes are unchanged.
- Offer (S9 FINDING C, Dec 4 decision): a friend our choice keeps out (left out under All friends, not picked under Picked friends; never under Nobody, below) gets a "Your node / Not offered to X." row with Offer in their profile (panel and phone sheet), and a DM file refused as `not_offered` gets Offer on its toast (`HollowToast.show(actionLabel:, onAction:)`) only then. Both read ONE rule, `nodeOfferableProvider` (own node, accepted unblocked friend, no live offer, `nodeCanOfferTo`), and act through `NodeActions.offerTo`, which keeps both lists. The file itself is not sent; the toast after Offer says to send it again once they accept. Under Nobody there is NO Offer anywhere (Vitalik, Dec 11: one Offer would bring back every kept pick); `nodeForNobodyProvider` (the same conditions, mode `none`) gives the refusal's toast "Open settings" instead (`openNodeSettingFrom`), and a friend's profile shows nothing about our node (Vitalik, Dec 21: the choice is not about that friend). The toast outlives its chat and the choice it was shown under: its actions keep the app's container, navigator and overlay, never the chat's `ref` or `context`, and `offerTo` checks `nodeCanOfferTo` again at the press and answers false when it changed nothing (then no "You offered" toast).
- Opening Settings ON one setting: `openSettings(target:)` / `openMobileSettingsPage(target:)` with a `SettingsTarget`, and the setting wrapped in `SettingsTargetRow` (`settings/settings_target.dart`). It holds the row in view while late rows above it (App lock) land, until the first press or scroll; a one-time `ensureVisible` lands on the wrong place. Test `settings_target_test`.
- An unanswered offer notifies ONCE (Rust `defaults_due` marks the offer it notified about, `node_offer_asked:{owner}`); only a new offer statement notifies again. The note and the profile row (Not now / Use it, the note's own calls) stay until answered, so an offer whose note scrolled out of the loaded chat is still answerable.
- Every node action button shows `loading:` while its call runs and the row's other actions wait (no double send).
- Phone screenshots must draw the phone form: `debugTouchFormOverride` (message_text_parser) drives `isTouchForm`, which `TargetPlatformVariant` alone cannot reach.
- The node link sits FIRST in the DM profile panel and in the phone profile sheet's `aboveAbout` slot, so a long About never buries it; its problem state is the `NodeLinkWarningDot` on the profile button (desktop, panel closed) or the phone header avatar, plus `kNodeLinkProblemLabel` on that control's label.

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
- Nothing sends a file over 34 MB (Hollow Share REMOVED Nov 2026; 0.16's own-node large send comes with S7): a
  notice at every Dart send site (`admitStagedAttachments` covers picker, drop and paste; the
  three voice sites), `FileTransferNotifier.sendFile` throws the same sentence for any path
  that skips them, and Rust `handle_send_file` refuses before reading. Every header arm
  refuses a size over the limit, a server's own limit can only LOWER it, an explicit pull is held to the send limit, a stream with no
  header of its own never declares past it, and a holder answers a pull of a bigger held file as unavailable (HOL-SEC-270); an old client's
  `share_ref` is ignored at parse. Device linking is not a file send. Wiki
  `security_write_gates` §84.
- 0.15's node-pinned cards (W2): 0.16 lands an over-limit DM header only by a ref of its size
  (S5), never by a pin alone. The refs 0.15 kept in `files.held_blob_ref` are judged ONCE at node
  start (`blob_ref::ingest_held_refs`, the live sync rules, after the resolver warms) and erased;
  bind, node-only mark and erasure are one transaction (`bind_held_blob_ref`);
  0.15's `node_pinned` mark grants nothing. Wiki `security_write_gates` §94.
- **A file of ours the node did not send** (metadata that cannot be removed, a broken photo,
  slow mode, mute, media-only, no permission, unreadable, no room for our own copy) has NO row
  anywhere and nobody heard of it. For a file up to the send limit `unsentFilesProvider` (`unsent_files_provider.dart`) is its only record: one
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
  in `file_handler.rs` or `large_send.rs` updates `file_card_status.dart`.
- **One card for every file that was not sent, two stores behind it.** A large send through our own
  node is never in that list and never copied to `files/unsent/` (nor is any other file over the
  send limit): Rust's `large_sends` row brings its card back after a restart, and
  `FileTransferNotifier` follows it (`FileTransferState.notSent`, for `viaNode` sends only).
  `sendFile` puts a send in exactly ONE of the two (`large`). Two questions, never one store asked
  alone: whether a ROW has a post is `hasNoPost` (wiki `providers_chat`), which knows both kinds
  and an ordinary file on its way by the card itself; whether an ID may be used by a read marker,
  a menu or the chat list is `notSentIdsProvider`, which holds both kinds, and large sends on
  their way and files waiting for their turn too, so it is wider than "was not sent", which is
  `unsentFileOf` (the red line). `UnsentFilesLine` draws both, `notSentCaption`/`notSentLine` word
  both (the toast too), `canSendAgain` answers for both, `UnsentFilesNotifier.sendAgain` sends
  both (a large one through `ChatNotifier.resendFile`) and `ChatNotifier.deleteMessage` deletes
  both. No such card is a read marker, a DM's last word or the row `loadOlder` reads from, and
  each is woven in by time at every read. A large send is forgotten (`forgetSend`) or restored
  (`restoreSend`) BEFORE `loadHistory` moves the read marker. Its row's picks and the sealed
  copies in `files/unsent/` have a sweep each at launch, and neither folder is the
  other's (`PickedCopies.sweep` / `UnsentCopies.sweep`).
- FFI `send_file` answers whether the node is done with the file (`send_file_after_read`, the
  waiter rides `SendFilePayload.read`; a dropped command, a large send or 15 s = `false`; refused = `Err`). A caller
  deletes a temp it sent ONLY on `true` (the three composers' voice recording, the vault
  video's poster): a queued send that lost that race failed silently (#181) A large
  send through our node (0.16) answers `false` at once and reads its source until
  `LargePass { done: true }`; the upload, its retries and its resume after a restart read the
  at-rest copy the pass wrote (`files.disk_path`), never the source.
- Vault-only is decided ONCE (`finish_send_file`, passed to `send_channel_file`); the
  sender keeps EVERY file it sends whole, vaulted or not (0.15.3): a plain file under its card
  as anywhere, a vaulted VIDEO as `files/{content id}.{ext}`, noted on its poster's row
  (`files.kept_video`, set only by our own send). Whatever takes a card's bytes takes the video
  too (clear, prune, retention, the counts); the media budget takes neither (our own posts). A new path
  that lists or erases `disk_path` handles `kept_video` as well. The video is kept as the exact bytes that were encrypted, never the picked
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
  The media budget neither counts nor removes a transfer temp:
  what others ask of us must never push our files out.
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
  (`note_asked_by_hand`) clears them. Whatever ends a wait goes through `note_stopped`, which
  also withdraws the tap, else a late header refills a file the media budget took.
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
- That repair and the storage epic (0.16): a file its storage node fills here is neither
  repaired, kept waiting for a push nor called "cut" (`blob_fill::fills`, `file_asks::node_brings`);
  a repair is an ordinary ask, so the node goes first by the pull's size rule. A kept ask carries
  its tap (`PendingFileStream.tapped`): untapped, a push that merely stays silent is asked for only
  while its channel is on screen (one known lost, or whose sender or our session is new, always),
  and an evicted file is repaired for a tap alone (`reask_refused`). A node-only card and one
  whose sender still prepares it never register a header with a key, so nothing waits for them. A
  file the node brought ends the header held for it (`note_landed_elsewhere`), else each keeps one
  of the 8 repair places for 150 s.
- Storage Manager: `enforce_storage_caps` on `FileCompleted` enforces the emotes and GIFs cap
  only; server media has the media budget (below). `project_storage_manager`.
- **Media budget (0.16, track S10, `node/media_budget.rs`, wiki `security_write_gates` §106):** the
  ONLY evictor of server media (files/, vault_cache/; audio_cache trimmed by age and size).
  Traps: stamp a view only at DISPLAY entry points (`read_at_rest_image`, `at_rest_media_url`,
  `export_at_rest`, `export_at_rest_converted`, `convert_image_format`, cached `vault_download_file`, each at-rest server
  request), never in `node/at_rest.rs` (sends and peer requests read too). Mark the row
  (compare-and-set) THEN remove via `at_rest::remove_if_uid` with the uid read before the mark,
  never `fs::remove_file`. The exempt set (streams, asks, sends) is built ON the
  event loop, the pass runs in `spawn_blocking`. Own posts are judged by identity (`own_ids`: the
  stored roster's devices, removed ones too), never `is_mine` alone (sibling posts land with
  `is_mine = 0`). Count `disk_bytes`, never `size_bytes`. An evicted row refills only through a
  TAP (`FileReceipt.tapped`) or a stream that tap let in (`tap_admitted`); a new pull path that
  is not a tap must stay non-tapped, and a new header arm must call `evicted_refill_refused`. Only
  bytes that are there count (`candidates`, shared with the usage line: never a second count). A
  `vault_cache/` name is a content key only when `is_content_id`; only `files/{fid}.{ext}` and
  `vault_cache/{content_id}.{ext}` named by THAT row's own `content_id` are counted (`removable_path`), so an old Keep & Seed copy or an
  old Share download a sender named stays until cleared (decision 4, Dec 4). A pass step that fails skips its file and still reports the rest; bytes that stay
  put the row back. Never flush the view book on a display call's or the at-rest server's thread.
  Clear vault cache takes only spare reconstructions (no row names them, not in use). A harness test shares one files folder across
  nodes: write a holder's copy back by hand after a pass.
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
- Every Save goes through `saveAttachment` (the desktop DM pane too since 0.16). A step that takes over
  a second says so (`sayingWhenSlow`): a toast for a few seconds, never for the whole write since it
  sits over the composer, and a spinner in place of the file card's Save (`savingFileProvider`). The media viewer's
  Save in a DM goes through `saveFromViewer`, which wraps it and says
  "still downloading" while a storage node fills the video (`saveAttachment` answers false). A
  Save on a file with no bytes here (node-only, or removed by the media budget) asks for the file
  as a tap and opens nothing. A photo over 34 MB is stored in its own format, so its Save keeps
  its own ending. A vaulted video's row holds just its preview picture, and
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
  launch sweeps what a kill left. Size limit: none of its own. A file a peer sends is bounded
  by the 34 MB send limit, but a DM file from a storage node (0.16) can be far larger, and the
  iOS stage needs that much free space again.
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
  `at_rest::Reader::open` (at most three chunks in memory; an hour of WAV whole got the app killed, rr4 F6),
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
  (`copyAtMost`; a provider's SIZE can be missing or wrong), which in a DM our storage node
  carries is that node's file limit (`dmPickMaxBytesProvider`: our node set, the friend offered it
  and not declined, or Saved messages; else 34 MB; Rust still routes the staged file). A pick over
  the limit comes back with a size and NO path and is never routed to the node. The picker's plain
  copy behind a large send stays marked (`PickedCopies.noteLargeSend`, by message id) and goes once
  the post is stored and the chat shows the stored copy (the send's first node-only
  `FilePlacement`), never at `LargePass` done: the bubble still points at the pick then. When that
  send fails (`largeSendFailed`) the copy is held like a staged pick, for Try again: until its card is
  deleted or its chat closes (`chatOpened`/`chatClosed`, the phone route), at once if it is closed already. Android's picker also asks for at most the album's room,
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
  fallback arms strip the container too. A DM or Saved messages file over 34 MB that our
  storage node takes (the large send pass, `node/strip_stream.rs`) is judged by its bytes the
  same way (`kind_of`): a movie goes through the streaming walker (`large_clean` then
  `ZeroingReader` over ONE open handle, then `rewalk_clean` of the finished temp), whose edits
  must EQUAL `media_strip::strip_video` (a test-build parity hook checks it on every strip
  test, so a change to the movie strip lands in BOTH or the strip tests fail); a movie of sound
  streams the same way at any size through the sound walker, whose edits must EQUAL
  `strip_sound` (its own parity hook, so the sound strip also changes in BOTH); a photo or
  raw goes through `strip_for_send` itself in memory up to `WHOLE_MAX` (256 MiB,
  refused above with its OWN code `storage_node:too_big_to_clean`, at staging too: the route
  reads the staged file, `staged_route`); wiki `security_write_gates` §108. The strip is chosen by the file's BYTES
  (`content_of`), never its name (HOL-SEC-283): `.heics`, `.jfif`, `.mpo`, `.qt`, no
  extension or a wrong one all clean. A signature alone claims NOTHING: each format also
  checks its header (a text starting "MMORPG", "GIF89a" or "8BPS" stays a text, swept with
  every signature in front of the repo's text files); a failed check falls back to the
  by-name answer. An ISO movie is SOUND when every track is `soun`/`text` (damaged: the
  handler boxes left, else a sound brand, else `SOUND_EXTS`): it keeps its iTunes tags,
  `ilst` `©day` (a song's year) included, and loses (`strip_sound`) `©xyz`, `loci`, the
  `mdta` capture keys (location, make, model, and every date: `creation_time`, `date`, any
  `...creationdate`), the date boxes in user data (`SOUND_DATES`: `©day`, `date`, 3GPP
  `yrrc`), an XMP `uuid`, a top-level `prft` and its `mvhd`/`tkhd`/`mdhd` times (0.16).
  TRAPS: `udta` `©day` and `ilst` `©day` are two boxes, one a recording date, one a year (KEPT, decided:
  though an Apple app writing a QuickTime creation date into an M4A puts the whole time there; its
  common creation date lands in `udta` `date`, which goes);
  a song a converter tagged the QuickTime, 3GPP or key-list way (ffmpeg `-f mov`, `-f 3gp`,
  `use_metadata_tags`) loses its year with the date; NEVER free every `uuid` in sound as
  the video walk does (PIFF keeps the licence data in one). A sound walk that FAILS
  REFUSES (a key list or `meta` that parses to no handler too): the byte scan
  `names_a_place` (`©xyz`/`loci` headers, any location key) is a second guard, never what
  lets a file through; a `moov` past the end makes a CUT movie (`known_box`, as `mdat` did;
  the walk refuses it) and a sound name over unclaimed bytes refuses (not `.aac`); the only cut
  read as whole is a last `mdat` past the end AFTER a walked `moov`, sent (its dates still
  removed) only when the walk found no `©xyz`/`loci`/key list; top-level user data is walked too (HOL-SEC-287). A GIF is never cut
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
  A stored picture over 8 MiB takes its check slot BEFORE it is read (`image_gate::file_for_ffi`): with none free,
  a thread of ours waits holding no bytes and Dart asks again. The read has a deadline of its own, so a dead disk
  never keeps a slot; one judged this run is read at once.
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
