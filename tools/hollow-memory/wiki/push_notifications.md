# Push Notifications — FCM/APNs Wake-Up, Offline Buffer, Tier 1/2, iOS NSE Tier B

End-to-end push notification system for mobile (Android + iOS). The guiding
principle is **Signal-style empty wake-up**: the push payload carries ZERO
message content, only the wake block `{type:'wake', sender:<peer_id>}` (or the
channel form), and since 0.12.2 that block reaches Google and Apple only SEALED to
the device (see "Sealed wakes" below). All real content is resolved on-device by
fetching the ciphertext from OUR relay (E2EE) and decrypting locally.

## Sealed wakes (AR-26 closed, track B6, 2026-10-18)

- **Keys:** `rust/hollow_core/src/crypto/push_seal.rs`. One RFC 8291 key set per
  data root (`push_seal.key`: `HPS1` + bind tag + P-256 scalar + 16-byte auth, 0600,
  tmp + rename), made at the first FCM/APNs registration, re-made when the node's
  `local_peer_id` changes (a landing that replaced the identity). Outside the
  identity unlock ON PURPOSE: a password-locked install must still open a wake to
  show its neutral banner. In the wipe's `KEY_FILES` (zeroed first). Never in a
  backup or link snapshot (those carry only identity.key + messages.db).
- **Registration:** `api::network::register_push_token` runs
  `push_seal::token_for_relay`: android/ios tokens leave as
  `{"v":2,"fcm":<native>,"p256dh","auth"}`; unifiedpush tokens unchanged; a key
  that cannot be stored falls back to the bare token and deletes the key file (so
  plain wakes stay readable). A WIPED root (destroyed in this process, wipe marker,
  or no `identity.key`; checked under `key_file_lock()`) registers NOTHING:
  `register_push_token` errs. A repair keeps `push_seal.key` + `push_seen/`; a
  relink moves them aside (the new device id rekeys anyway).
- **Sidecar:** `push-sidecar/fcm.js` (see `relay_uws_server.md`, push sidecar
  payload). Bare tokens get exactly the 0.12.1 payload.
- **Opening:** `push_seal::open_wake(root, fields, Reader)`, ONE rule for every caller:
  no key file = plain fields pass (legacy), a `sealed` field with no key = drop;
  key file present = only a block sealed to it counts (plain, tampered, oversized
  over 4096 b64 chars, multi-record, wrong keyid length, bad padding = drop), inner
  fields shape-checked (`type` wake|channel_wake, ids `[A-Za-z0-9_:.#-]` up to 160,
  mention 0|1, `ts` REQUIRED integer seconds); a broken key file drops everything.
  **Replay:** App and Extension readers drop a block sealed > 24 h + 10 min ago
  (relay `OFFLINE_BUFFER_TTL_SECS`) or as far ahead (`WINDOW_SECS`, symmetric: phones
  behind the sidecar are real, #107), and one that reader opened
  before: `push_seen/{ts:011}-{salt hex}.{a|n}`, `create_new` (app and NSE are two
  processes on one App Group root), pruned past the window, cap 2048 oldest-out.
  The Tap reader only routes: no window, no record. Callers: Dart FFI
  `api::push::open_push_wake(fields, tap)` (`openFirebaseWake` in
  push_notification_service.dart: the background handler, and the tap router
  `_deliverFromRemote` with `tap: true`), iOS C-ABI `hollow_push_open_wake` (NSE
  `openWake`, via `judge_wake`: status `WAKE_REFUSED` shows nothing in production,
  `WAKE_UNREADABLE` (key file or replay record will not read, e.g. before the first
  unlock, or ours but outside the time window) keeps the generic "Hollow / New message"; Hollow Dev keeps it for both).
- **iOS grouping lives on the phone:** a sealed APNs wake has NO
  `apns-collapse-id` (Apple links nothing). The NSE sets `threadIdentifier` =
  the person (hints `master`, written by `PushHintsCache`, else the sender
  device) or `server:channel`, and its handler (`replacingOlder`) removes the
  older DELIVERED banners of that thread before delivering. Dart clears the same
  threads (`iosDmThreads`, `iosChannelThread`) through `hollow/app_group`
  `removeDeliveredInThreads` (AppDelegate; skips the plugin's own posts, which
  Dart replaces by id) before it posts, plus the FNV id for a plain wake. Swift
  logic proven in the Simulator harness (`conversationThread`, `olderBanners`);
  NOT yet on a real iPhone.
- **Proof tools:** sidecar `test/sealed_wake.test.js` writes
  `test/sealed_wake_vectors.json` (`HOLLOW_WRITE_PUSH_VECTORS=1`, with
  `sealed_at`), which Rust opens at that time
  (`push_seal_opens_the_sidecars_dm_and_channel_wakes`). Debug builds log
  `[HOLLOW-PUSH] FCM data fields: {sealed: N}` (names and sizes only).

Why pushes at all: mobile OSes kill background processes, so no persistent WS is
possible when the app is closed. FCM (Android) / APNs (iOS) are the only way to
wake a killed app.

---

## Components & data flow

```
sender app ──DM──> relay (target offline) ──buffers ciphertext in RAM──┐
                         │                                              │
                         └─ HTTP /push {token, platform, sender} ─> push-sidecar
                                                                        │
                                                          FCM / APNs (empty wake)
                                                                        │
                                                                   recipient device
                                                                        │
                  ┌──────────── Android ────────────┐   ┌──────────── iOS ───────────┐
                  │ Dart onBackgroundMessage handler │   │ Notification Service Ext.  │
                  │  (runs even when killed)         │   │  (runs; Dart bg does NOT   │
                  │                                  │   │   run when force-killed)   │
                  └───────────────┬──────────────────┘   └─────────────┬──────────────┘
                                  │                                     │
                       start_fetch_node() FFI            hollow_push_fetch_and_decrypt() C-ABI
                                  │                                     │
                                  └──────── both join the DM room on the relay,
                                            drain the replayed buffered ciphertext,
                                            decrypt via Olm, persist to SQLCipher,
                                            post a populated local notification ─────┘
```

---

## Relay — offline buffer (state-and-forward)

`relay-uws/src/{state.h,ws_handler.cpp}`. The relay is normally a dumb pipe, but
to make push content deliver it briefly buffers offline DMs in RAM (ciphertext
ONLY — E2EE preserved).

- `RelayState::offline_buffer`: `target_peer_id -> deque<BufferedMsg>`, **100 text
  + 1 image per peer**, **24h TTL**, swept every 5 min (`sweep_offline_buffer`).
- `handle_binary_direct_msg` / `handle_direct`: when the target peer is offline,
  buffer the raw `0x06` (text) / `0x08` (image) frame.
- `handle_join`: on DM-room join (full node OR fetch peer), **replay + drain** the
  buffer back-to-back. This is why one fetch usually returns the whole unread
  burst as an array.
- `try_push_notify` → `g_push_queue` (`push_queue.h`): fires the push, paced per device
  (`wake_pace.h`: 10 s gaps for the first 30 wakes an hour, then 2 min; a wake
  asked for inside a gap waits for its end, one per waiting sender). A 410 from the sidecar
  (FCM or the UnifiedPush endpoint no longer knows the token) takes the token off the loop's
  next 1 s tick, if it is still the stored one (`drop_gone_tokens`); a UnifiedPush endpoint
  only at a second one 1 to 24 h later (`push_gone.h`, its server 404s while it restarts). Only has peer IDs — **does NOT include ciphertext** (that
  would leak metadata; see iOS section). `push_tokens: peer_id -> {token,platform}`.
- The buffer is **latency glue, not durability** — DM-sync owns durability.

## push-sidecar — FCM/APNs sender

`push-sidecar/index.js` (Node, on the VPS, `hollow-push` systemd service, port
3001 localhost; its `PUSH_PORT` and the relay's `HOLLOW_PUSH_PORT` must agree). Receives `POST /push {token, platform, sender}`.

- Data block is `{type:'wake', sender}` for a bare (0.12.1) token and one
  `sealed` field for a keyed token (see "Sealed wakes") — **no content** either way.
- **Logging (2026-09-29):** no token (not even a prefix), no per-push "sent" line;
  errors carry only platform, status and code. `feedback_relay_no_metadata_logging`.
- **Android:** `android: {priority:'high'}`.
- **iOS:** a VISIBLE ALERT push (NOT a pure silent/background push — Apple
  throttles those to ~2-3/hr). Headers: `apns-priority:10`, `apns-push-type:alert`,
  `apns-collapse-id: iosCollapseId(sender)` for a BARE token only (a keyed token
  gets none, see "Sealed wakes"). Payload aps: generic
  `alert:{title:'Hollow', body:'New message'}`, `sound:'default'`,
  `mutable-content:1` (triggers the NSE). NO `content-available` (dropped Dec 11): it made
  iOS launch a dead app behind the screen for every push (see the iOS crux below).
- `iosCollapseId(peerId)`: deterministic FNV-1a 31-bit hash → used as the APNs
  notification identifier of a plain (0.12.1-style) wake so a new push REPLACES the peer's banner. **Must match
  the Dart `_iosCollapseId` byte-for-byte** (push_notification_service.dart).

## UnifiedPush — Android alternative to FCM (#75, 2026-09-17)

Plan `reports/shipped/relay-and-sync/UNIFIEDPUSH_PLAN.md`. Android users pick a
UnifiedPush distributor (ntfy etc.) in Settings > Notifications > Push Delivery.

- **Relay unchanged.** `register_push_token` with `platform:"unifiedpush"`,
  `token` = JSON `{"v":1,"endpoint","p256dh","auth"}`; one token per peer, so it
  REPLACES the FCM token (and FCM re-registers when UnifiedPush falls back).
- **Sidecar** `push-sidecar/unifiedpush.js`: Web Push `aes128gcm` via `web-push`,
  TTL 24h, urgency high. SSRF guard: https only, host must resolve to a PUBLIC
  address, checked inside the socket's `lookup` (custom `https.Agent`) AND for IP
  literals in `parseToken` (sockets skip lookup for literals).
  `UNIFIEDPUSH_ALLOW_PRIVATE=1` opts out. Logs nothing from the endpoint (2026-09-29: a
  self-hosted distributor's host names its owner). Firebase is
  optional (no service account = FCM/APNs answer 503); `firebase-admin` is an
  optionalDependency. Docker: `push` service, `network_mode: service:relay`.
- **App** `lib/src/core/services/unified_push_service.dart`: the choice is our own setting
  (`push_unifiedpush_distributor`); the connector (`UnifiedPush.getDistributor()`) names a
  distributor only once it has ANSWERED and forgets one that is uninstalled. Registration without a Web Push key set is REFUSED (the push
  server would read the sender id). `_registerTokenWithRelay` (FCM) no-ops while
  `UnifiedPushController.isActive`.
- **Delivery:** process alive → main isolate `onMessage` (ignored when resumed);
  process dead → the plugin runs `main()` with `--unifiedpush-bg`, which
  short-circuits to `runUnifiedPushBackground()` before any UI/lock/Rust init.
  Both call `handlePushWake(Map)`, the same handler the FCM background isolate
  uses. Undecrypted messages are dropped (the sidecar always encrypts).
- **A pick is put on screen BEFORE it is registered (Dec 30, all Android builds)**: `use()` runs the
  picked distributor's link activity (`unifiedpush://link`, explicit to that package, nothing about
  the person in it; `DistributorLink.kt`, channel `hollow/distributor`), then registers. Android
  refuses an app in the background its foreground listener, and ntfy asks for the listener only when
  it takes a registration, in the background, about 20 ms after our broadcast. Registered plainly it
  answers with an endpoint and never listens (`Background started FGS: Disallowed`), and neither a
  restart of Hollow nor a second registration helps, because ntfy does nothing for a token it knows:
  before Dec 30 the usual order (install ntfy, open it, go back, pick it) left ntfy deaf in 4 of 4 tries
  while Settings said it worked. An activity that was just on screen lifts the ban
  (`code:ACTIVITY_STARTER`, `BFGS denied: false`): ntfy 1.25.2 on API 37 listened in 4 of 4 with 1.5
  to 9 s between link and registration, never opened by hand, and from inside Hollow in 7 of 7 picks
  and connects over both flavours, each ending in a DM that woke the killed app. `kLinkHolds` (10 s)
  is how long we count on it. ntfy's link activity draws nothing and closes at once (Hollow is paused
  for about 0.2 s, never stopped); only a service with no process yet shows its white start window
  for that long.
  - Only a NEW registration starts ntfy's listener, so a pick made again is unregistered first, with
    `kReregisterPause` (1 s) in between: ntfy settles its listener in a WorkManager job enqueued with
    KEEP, so the stop still running for the old registration would swallow the start for the new one.
    Without a link activity an existing registration is left alone.
  - Once unregistered the old endpoint is dead: Google's token goes out first where it may cover, and a
    distributor that then stays silent for `kPushAnswerWait` (every build, after a tap) or a step that
    throws leaves the pick `failed`, so Google covers or the relay's token is dropped.
  - `_turn` counts what the person decided (a pick, Google or Off, a wipe). `use()`, `useFirebase()`,
    a start and a retry look at it before each connector call that changes something, and an earlier
    decision stops there: the last tap wins. Both save the pick and the mark before their first await,
    so a slow save never lands on a later one. While
    `_switching` (up to our own `register()`) an endpoint or a refusal is about the registration being
    left and is ignored. The silence timer is armed before `register()`, since ntfy can answer inside
    the call. `forget()` (a wipe) ends every turn, clears every field and always unregisters: the
    connector names a distributor only once it answered, so asking it first missed one on its way.
  - A link activity that never closes is given up after `kLinkWait` (8 s), one that is missing or
    throws at once; the pick then goes on without it and waits (next point). `DistributorLink.kt` gives
    each ask its own launcher, so a result that comes late answers nobody (`LinkAsks`,
    `LinkAsksTest.kt`).
  - **Registered without a tap** (`push_unifiedpush_waits` = the pick, `UnifiedPushStatus.waitsForTap`):
    nothing may open another app unasked, so a start that finds the connector without a registration (a
    restored backup, a linked phone, a distributor uninstalled while Hollow looked) registers plainly
    and says so. A distributor installed again behind Hollow's back keeps its place in the connector,
    so the answer tells: an endpoint other than the last one (`push_unifiedpush_endpoint`, a digest;
    none kept yet = an install from before, which counts as working) is a new registration too. A
    distributor that changes its endpoints by itself costs one needless tap. The
    mark is written before every new registration and cleared only by an answer within `kLinkHolds` of
    the link activity (every answer in that time: some send a temporary endpoint first), by a wake the running app received, or by the return from the distributor when
    it had to be opened instead. Settings then says who wakes the phone meanwhile, with
    a Connect button (`connectPick()` = the same link and registration), Home has one item or, where
    the setup list shows the F-Droid step, that step (a silent or broken pick the same way, never both:
    `_setupAsksForWake`). An install whose pick already works has a
    registration and no mark, so an update never asks. The mark and the digest travel in a backup, which
    is harmless: the phone they land on has no registration and writes them anew (R-AR-12).
  - **Who has the relay's one token meanwhile** (`_tellRelay()`, the only place that decides): while the
    pick waits or is broken and "Fall back to Google" is on, Google's; the endpoint is held in the app
    and goes out once the pick is connected. `googleAnswered()` (from `_startFirebase`) says whether
    Firebase has a token at all: a phone without Play services never gets one, so there the endpoint goes
    even while it waits, and until Firebase has answered nothing changes at the relay. With the fallback off, and on
    F-Droid, the endpoint goes at once, since nothing better exists. The switch takes effect at once both ways.
    A pick that says nothing at a start turns `failed` + `unanswered` after `kPushAnswerWait` in every
    build, a working one too (its service may have been installed again and never opened); a late answer
    with the same endpoint heals it and asks nothing. With the fallback off the relay keeps what it has
    then, which may be a good endpoint.
- **A build without Google (F-Droid, Dec 26)**: `UnifiedPushController.googlePush` is
  `fcmLink.available`. False = no "Google" chip (an "Off" chip stands there) and no "Fall back
  to Google" row; a broken pick ends in no push whatever `push_firebase_fallback` says (an
  ordinary build it was installed over may have saved it on). "Off" sends `unregisterPushToken`, and
  so does a start unless the relay is known to hold the pick's endpoint: no Google token comes to
  replace the old one, so the relay would keep pushing to a dead endpoint, or to the Google token the
  ordinary build left there. The start awaits it before it connects, so the endpoint lands behind it
  and a distributor that never answers leaves nothing of Google's.
  **Two marks say what is known**, both written by this build alone: `push_unifiedpush_worked` = the
  distributor that answered while it was the pick, `push_unifiedpush_relay` = the relay (its domain)
  that heard the endpoint, written only while the session is up (`relayLink`, from the node's
  events: a command sent offline dies with the app). Off, another pick, a pick the marks do not name
  and ANY start of an ordinary build (`init()`, before Google's token goes out) take both back. They
  and the "No thanks" stay on their phone (`scrub_device_secrets`). The pick itself travels in link
  snapshots and backups: without it a restored phone would take Google's wake-ups without a word.
  A pick that says nothing for `kPushAnswerWait` is an outage there (failed + `unanswered`, retried,
  on Home after the grace), as in an ordinary build, where Google may cover meanwhile.
  `startGoogleOrAsk`: that build asks for the notification
  permission itself (Firebase does elsewhere). Home's setup list has "Pick a wake-up service" there
  (`wakeServiceStepProvider`, null in a Google build and for someone who said no and has no pick,
  `pickTurnedDown`), done once the pick answered with an endpoint and does not wait for a tap
  (`worked`, read from the mark so it shows done before push starts); Off or another
  pick starts it over, an outage does not (that is Home's own item). That list is gone once there
  is a friend and a server, so someone who installs this build over an ordinary one would lose
  Google's wake-ups without a word: Needs Attention then offers the same step
  (`wakeServiceOfferProvider`, `UnifiedPushController.offerPick`: no pick after `init()`, never
  turned down), before the news question and never beside the list. "No thanks", "Off" in Settings
  and hiding the list while it SHOWED the open step all answer it for good
  (`push_unifiedpush_declined`). Tests in `test/widget/push_firebase_fallback_test.dart` set `googlePushForTest`.
- ntfy.sh answers 507 to a Web Push POST for a topic with no active subscriber,
  so it needs a phone subscribed through the ntfy app. An emulator does (Dec 26, API 37):
  install ntfy's F-Droid APK, pick ntfy in Hollow (no battery exemption: it hides whether ntfy may
  start its listener), check `dumpsys activity services io.heckel.ntfy` for `isForeground=true`,
  HOME, `am kill`; the wake starts the app through the
  connector's `RaiseToForegroundService` and the banner came in 10 s. Use the real `lib/main.dart`
  APK: the probe's `main()` knows no `--unifiedpush-bg`.

## Firebase sits behind one file: `lib/src/core/push/`

- `fcm_api.dart` = the interface `FcmLink` and `FcmPush` (id + data), the only shape a push has
  outside; `fcm_link.dart` = the real one and the ONLY file that may import `firebase_*`;
  `fcm_link_fdroid.dart` = the twin that does nothing. Both export just `const FcmLink fcmLink`,
  so the analyzer holds them to one interface. `scripts/fdroid/prepare.sh` copies the twin over
  the real one (wiki `rules_platforms` "F-Droid build").
- **`_firebaseBackgroundHandler` stays in `push_notification_service.dart` under that name.**
  Firebase stores the handler as a hash of function name + library URI on the phone, and after an
  app update uses the stored one for every push until the app is opened. Moved or renamed, the
  lookup finds nothing and those pushes show no banner. It takes an `Object`
  (a `Future<void> Function(Object)` passes the plugin's cast to `Function(RemoteMessage)`), and
  `fcmLink.backgroundMessage` starts Firebase in the isolate and reads the message.
- Tests: `test/fcm_link_test.dart` runs the real link against the plugin's Dart side (the
  background handle included), `test/fdroid_variant_guard_test.dart` the import rule.

## Rust fetch — node/fetch.rs

`run_fetch(relay_domain, peer_id, local_master, keypair_proto, pub_key_b64, license,
sender, server_room, timeout, &mut olm, &mut mls, &crypto_store, db_path,
db_passphrase) -> Vec<FetchedDm>`.

- Connects to the relay in **fetch-peer mode** (`is_fetch=true` in `ClientMsg::Auth`
  → excluded from `peer_sockets`, no `PeerJoined`, invisible to member lists).
- **Multi-device (Step 9A): auths as the DEVICE, rooms by the MASTER.** `peer_id` /
  `keypair_proto` / `pub_key_b64` are the **device** key — the relay keyed this
  device's push token + offline buffer by its device id, and replays a buffered
  frame ONLY to a socket presenting that exact device id (so the fetch MUST auth as
  the device, not the master, or it joins as a different id and finds nothing). The
  DM room is `dm_room_code(local_master, resolve(sender))` — master-paired (rooms
  are derived from masters and keyed by the master key, so both callers run
  `dm_room::register(&id.keypair)` first). The DB passphrase stays
  MASTER-derived (a device-derived one opens an empty DB). The callers
  (`start_fetch_node`, NSE `fetch_and_decrypt`) warm the resolver from the persisted
  device links + `seed_self` before calling, so `resolve(sender)`→master works; the
  decrypted DM is stored under `resolve(sender)` (the master) so a multi-device
  sender lands in the one shared thread. Single-device → every resolve is identity.
- Joins exactly one DM room (DM wake) or the server room (`server_room` Some =
  channel wake), parses binary `0x06` (text) + `0x08` (image) frames + `EditMessage`
  (DM) / MLS channel posts (channel; public channels are gone since 0.14.4, and an old
  client's `pub_ch_msg` parses as `RetiredPublic` and is skipped).
- **Keeps what it does not show (HOL-SEC-244, 0.14.2).** The relay DELETES what it
  buffered for the room as it hands it to the fetch socket (`replay_buffered_msgs`),
  so a frame the fetch reads and drops is gone for the app too. The fetch shows DMs,
  edits, DM link cards and file headers (and keeps a carried `RosterSync`'s roster);
  every other `0x06` frame whose class is durable (`fetch_keep::durable`: relay lane,
  not `live_only`) goes to `fetch_kept` in the message DB: deletions, reactions,
  `DmSyncBatch`, carried `ProfileCard`/`SyncResponse`/CRDT twins, the Olm
  `DestroyIdentityOrder` copy, `FriendAccept`/`FriendRemove`, a channel `LinkPreviewSet`,
  own-sibling frames (never decrypted here) and Olm frames no session opened (key
  unspent). A channel wake keeps its non-post directs from members (posts ride the
  ring). An Olm frame the fetch DECRYPTED keeps its plaintext with the SHA-256 of its
  `body` (its key is spent), so the app never decrypts it again; a later read of a
  frame kept as it came attaches its plaintext to that row, in place.
- **Who is kept.** DM wake: only a device the roster counts for one of the room's two
  masters (`dm_sender_placed`: `resolver::is_device_of(from, ours)` or the wake's
  friend, `fetch::Wake`); a bare master is dropped before (G1). Channel wake: a member
  of the stored state (read ONCE per wake, `Wake::server_state`). Never: a device any
  roster removed (`is_revoked`, checked before any decrypt; its `RosterNotice` is still
  heard, never kept), a blocked identity, a refused PreKey, live-only envelopes (stale
  by replay time), oversized frames. **Trap (fixed Dec 16, lg-push35):** the block list
  is a process-global mirror, and a push process (the iOS extension above all) serves
  many wakes in ONE process and never hears the app's unblock; `warm_from_store` used to
  only ADD, so a wake that came while a friend was blocked kept that friend blocked in
  the extension until iOS ended it, and every later DM wake of theirs read as `[]`
  (production shows nothing). Each warm now also removes what the store's liftings
  (`block_lifted:` settings) name, and reads the store UNDER the list's lock
  (`blocklist::warm(read)`): a reading taken outside it could be older than a block just
  made and lift it. The log says "DM wake from someone who is blocked" vs "not a friend".
  Removed devices had the same trap (a friend's recovery brings one back):
  `push_enrich` alone calls `resolver::take_revoked_from`, which makes the marks exactly
  the store's. Never move that into `warm_from_store`: harness nodes share the map. A read frame that cannot be kept is LOGGED (its
  key is spent; sync is what brings it back).
- **Bounds** (`storage/messages/fetch_kept.rs`): DM rooms 384 rows / 6 MiB, server rooms
  128 rows / 2 MiB, separate budgets so no server member ever evicts what a friend sent;
  1 MiB per frame, 30-day TTL, one row per frame hash. Inside a budget each ROOM is one
  share (`scope`: the friend's master, or the server id), since identities are free: a
  full budget gives up the oldest frame of the heaviest SENDER in the heaviest ROOM; a
  newcomer room (or, within its room, a newcomer sender) that would be heaviest with
  nothing held is turned away. Purged with the room: `save_friend` to anything but
  accepted, `remove_friend`, `delete_server_state` (leave), `clear_history_in`; expired
  rows are swept at node start (`KeptQueue::new`) and by every keep.
- **Saves come after the keep.** A PreKey's new session (`persist_crypto_state`) and the
  read (`persist_olm_read`) are queued only once the row committed
  (`olm_decrypt_payload` no longer saves; `handle_binary_frame` does), so no crash leaves
  a key spent on disk with its frame gone.
- **The app replays them as relay frames** (`fetch_keep::KeptQueue`): on the room's
  `members` answer (a fresh join and a resumed session both get one) the rows are read
  (a row already queued is not queued twice) and fed ahead of the relay's own events as
  `WsEvent::DirectMessage` through the whole live path: own-echo drop, seal
  (`frame_auth::open`, room + route), bare-master drop, live-only/lane checks,
  `handle_incoming_request`, every handler gate. Only the frame budget is skipped (the
  keep caps bound it). A row is forgotten when the loop asks for the next event, i.e.
  once its replay returned: a stop mid-queue keeps the rest (and the one in flight). A
  decrypted Olm frame's plaintext stands in for the decrypt only inside its own replay
  (`fetch_keep::OPENED` task-local, matched by device + body hash); the ratchet and read
  mark stay as the fetch saved them. Duplicates (a resumed session's ring delivering the
  same frame, or a replay cut short and handed back after a restart) fall to
  `already_decrypted`, the read mark, and each durable handler's own id dedup.
- **Not affected:** `own_room`/`inbox:` traffic (the fetch never joins those rooms; the
  mailbox replay is TTL-only) and a session-in-grace's ring (`replay_grace_directs`
  copies, never deletes). On a resume the ring hands the same frames back, but their
  keys are spent in the copy the app takes, so the kept rows are what carries them.
- **Trap (stack):** the app takes the fetch's newer Olm copy (`take_newer_if_answered`)
  at the top of the WS frame arm. Taken inside the Olm arm, the pickle restore overran a
  2 MiB debug worker stack (measured Nov 21: event loop poll frame ~1.05 MiB, the
  handler ~755 KiB, the restore ~200 KiB); harness
  `sec244_a_resumed_app_takes_its_fetchs_copy_before_it_reads_the_ring`.
- **Only a first copy banners (Dec 11, a17-pushpres).** A DM or channel post whose
  row this device held before that copy (`Persisted::Held`, `ChannelInsert::Duplicate`)
  is marked `FetchedDm.held` and `merge_fetched_messages` drops it: the app read it
  live, or an earlier wake showed it (a session's unacked ring moves to the offline
  buffer when its grace ends, `hand_off`, and the next wake replays it). Two copies
  inside ONE fetch (an image header and its caption) merge first and banner once.
  The row work is unchanged (a caption still completes its sentinel). Edits still
  banner as before. An Olm frame that fails at or before the sender's read mark
  (`OlmManager::read_past`, or a ciphertext already decrypted) is a replay, nothing new.
  **A channel post already read never opens again** (its MLS key is spent), so no row
  check can tell: the phone remembers the SHA-256 of each channel post's ciphertext it
  stored (`channel_posts_read`, newest 1024, written by `fetch::note_post_read` from the live
  MLS arm on phones and from the fetch), and the fetch drops an exact repeat before it
  decrypts (0.15.2; in 0.15.1 that copy read as unread, the loud banner). **Trap:**
  `Decrypted::Replay` (OpenMLS `SecretReuseError`) is NOT that proof: OpenMLS takes the key
  out before it checks the content or the signature, so a damaged copy, or a member forging
  frames for keys the author has not used yet, makes a post nobody read look like a replay.
  It stays unread. Tests `lgpush2_*`.
  Everything the fetch could not read is `FetchedDm.unread` (see the NSE step 4), and
  `fetch::banner_answer` turns "unread and nothing readable" into an error for BOTH
  push processes: `start_fetch_node` errs (so does a missing identity or Olm account),
  and Android's DM wake then posts the name-only fallback; an empty `Ok` means nothing
  new and Android posts nothing. Residual: `held` means "the row existed", not "the
  person was told" (an app frozen between Rust's insert and Dart's banner). The Android
  live-node path still posts its fallback after 10 s with no new row. Tests `a17_*`,
  `rev_a17_*` in `node/fetch.rs`.
- `IDLE_AFTER_FIRST = 1200ms`: once the relay answered the join (the Pong behind it,
  which follows the whole replayed burst), wait only this between frames for a sender
  still online, then return PROMPTLY (the banner can't render until this returns).
  Until the answer the wait runs to the deadline. `outstanding_image` holds to the
  full deadline when a referenced image's bytes haven't arrived yet.
- **Persists the advanced Olm session + inserts message rows after each decrypt**
  (`persist_olm_session` / `persist_crypto_state`). On Android the bg isolate, and
  on iOS the NSE when force-killed, are the SOLE DB writer — single-writer-safe.
- **Which relay (HOL-SEC-204, 0.14):** a push process (the NSE, a cold Android fetch
  process) never heard Dart's `set_relay_url`, so callers pass "" and
  `fetch::fetch_relay_domain` dials the relay given, else this install's saved
  `relay_domain`; only a database that reads and holds no choice means the official
  relay, and any read error refuses the fetch. A relay switch writes
  `relay_domain_next`, never `relay_domain`: the app's next launch moves it over
  (`RelayDomainNotifier.loadCached`, before `setRelayUrl`), so a wake between the
  switch and that launch still fetches from the relay holding the push token. Before this, a self-hosted install's
  UnifiedPush wake with the app killed dialled the official relay with its device key.
- **Age-restricted servers on a phone (0.14):** a wake for a server the phone hides
  fetches nothing (`wake_age_hidden`); `push_channel_meta_in` treats a hidden server as
  one we do not hold, the NSE shows a neutral banner for a hidden server
  (`hollow_push_server_hidden`), and asks `hollow_push_server_age_restricted` so a wake
  whose posts could not be read names nothing (no server ids in userInfo) when the
  server is flagged 18+ or not yet known not to be.
- **A channel this device hides as NSFW (#137, 0.15.3):** the wake fetches and stores as
  always (members host each other's history, and the switch must not open on a hole), then
  `try_process_channel_msg` reports the post as nothing new, a mention too.
  `channel_notification_level` takes the stored server state and answers "nothing" for a
  hidden channel, which also covers a post it could not open but whose frame names the
  channel; the stored `notif:` choice is never touched, so nothing reaches the relay's
  filters. A switch that will not read is not "hidden": the post comes back as the nameless
  unread entry. `push_channel_meta_in` gives no channel name. One wake covers the server, so
  another channel's post still banners from it. The iPhone extension needed no Swift change
  (its nothing-new branch), Android no Kotlin change. Wiki `security_write_gates` §111.
- A denied login (`account_denied`,
  `network_denied`) is a quiet empty fetch.

## FFI surface — api/network.rs

- `register_push_token(token, platform)` — stored on the relay; re-sent on every
  WS reconnect (`swarm.rs`).
- `set_push_prefs(prefs_json)` — channel push filters; since 0.14.1 the reserved `~default` entry (`pushPrefsForRelay`, always `mentions`) is the level of every server never set, so the prefs name only the servers the person set (even to the default) and channels that differ from their server (in a server never set, every channel choice, so a relay older than `~default` honours it); a relay older than it drops just that key and wakes never-set servers on every post. The reserved `~dm` entry carries muted DM senders as device ids → "nothing" (relay `dm_push_muted()` skips only the wake-up, the deposit stays buffered; synced on `setDmEnabled` and on device-list or own-device-id changes, only after `loadAll`). It ALSO lists our OWN sibling device ids (#90), because a sibling now leaves a relay-buffered copy of our own DMs for an offline phone and that must never wake it; channel push filters
  (`{server: {level, channels{cid: level}}}`) registered with the relay; cached
  in swarm.rs and re-sent on every reconnect like the token.
- Age-restricted servers (0.14, `sib_mute.h`, gates wiki `security_write_gates`
  "Push wakes of age-restricted servers"): a phone mutes what it hides in its own
  filters (`age_gate::Sent`), but asleep it cannot hear its computer's OFF, so a
  computer sends `mute_siblings` and the relay keeps marks in the reserved `~sib`
  entry of each sibling's prefs. Order = (`at` the choice, `set_at` the newest
  `is_nsfw`/admission clock it holds, data only); equal stamps only add. A phone's
  own prefs carry `sib_local` (its sideload toggle) and `sib_view` (the view it
  caught up to): a view at or past the marks lifts them, its own filters cover the
  rest. Traps: the relay judges both stamps by ITS clock (`relay_clock`), a frame it
  would refuse is never recorded as sent; marks go with a writer the fold stops
  counting and with an evicted roster record.
- `get_push_profile(peer_id) -> PushProfile` — opens its OWN SQLCipher connection,
  reads `load_profile_light` + `load_avatar`. Tier 1 (name + avatar, no node).
  `with_avatar` false (a channel wake's sender name; any DM banner while App Lock
  hides banners) reads and decodes no image. With it, the avatar is never the
  stored bytes: `image_gate::notification_icon_in` runs the check, then renders
  `image_convert::notification_icon` (first frame, centre-cropped through a view,
  shrunk before any RGBA8 copy, at most 192 px square, our PNG) in the check's own
  slots and deadline (10 s). The PNG is kept in memory by the avatar's digest (32
  entries), and the render's mark sits in `image_verdicts` under `icon1:<digest>`
  (rule `ICON_RULE`). A check or render the process died in (an OOM, or iOS
  suspending and killing the app mid-way) walks one ladder (`image_gate::step`):
  tried once more, a second death holds the bytes off a day, the try after it is
  the last, a third death is for good. The mark goes down only once a slot is
  taken (no slot = the row untouched), and never over an icon row already PASS,
  so a redraw after the memory cache forgot an icon is no new death exposure. Every read answers `image_gate::Icon`: Drawn, None
  (no avatar, refused, undecodable) or PENDING (no free slot, or the check or the
  render under way in another thread). `PushProfile.avatar_pending` and
  `NotificationAvatar.pending` carry PENDING to Dart, which never remembers it as
  "no picture": `systemNotificationProvider._avatarFor` caches only a final answer.
  Every OS notification avatar is ours: Android `ByteArrayAndroidBitmap` (push AND
  the live node's banner via `systemNotificationProvider._avatarFor`), macOS and
  Windows toasts, the iOS NSE attachment (`PushHintsCache`, below), and the
  iOS DM banners Dart posts itself (the live node's while backgrounded, and the
  push isolate's content banner that replaces the NSE one): `_showNotification`
  writes the same `getPushProfile` PNG to a FRESH file per banner
  (`<caches>/hollow_banner_pictures/<micros>_<rand>.png`, exclusive create, PNG
  signature checked first) and attaches it as `DarwinNotificationAttachment`.
  iOS MOVES an attached file into its own store, so a copy is never shared; an
  attachment iOS refuses fails the plugin's whole post, so the banner is posted
  again without it (same flags) and the copy deleted. The push isolate writes
  the copy BEFORE it cancels the NSE banner (`_prepareBannerPicture`, passed in
  as `prepared`), so the gap with no banner stays short. The identity is checked
  again after the write (gone = copy deleted, nothing posts) and after the post
  (gone = `cancel(id)`), since a wipe in the main isolate can land in between. A
  copy gone before the post means no picture (the plugin replies twice to an
  attachment it cannot create). Each write, and every iOS launch
  (`sweepBannerPicturesAtLaunch`), sweeps copies older than 5 min (younger ones
  may be another isolate's in flight). `forgetPushRegistration` deletes copies
  still waiting in the folder; one iOS took lives with its notification and
  goes with the wipe's `cancelAll`. Channel banners carry no picture on either
  platform; App Lock's neutral banner never one. The
  Android call face is raw RGBA Dart drew (`renderOsCallAvatar`, wiki
  `rules_media_calls`). Done in Rust, not Flutter, so it works in the push isolate
  and the UnifiedPush background engine without asking them to rasterize. A new OS
  image site is listed in `test/image_file_decode_guard_test.dart`, whose
  allow-list keeps the notification files to `getPushProfile` results and
  `getNotificationAvatar`.
- `get_push_channel_meta(server_id, channel_id) -> PushChannelMeta` — server +
  channel names and the effective LOCAL notification level, straight from
  SQLCipher (no node). Used by the Android channel-wake handler. The channel name is
  empty for a channel we may not see now, so the fallback names the server alone.
- `start_fetch_node(sender, timeout_secs, server_room) -> Vec<FetchedMessage>` —
  the Dart-facing Tier 2 fetch. `server_room = null` → DM wake (Olm);
  `server_room = server_id` → channel wake (MLS, joins the server room).
  `FetchedMessage` carries `server_id`/`channel_id` for channel entries.
  `FETCH_ACTIVE` AtomicBool guards against concurrency; refuses to run while the
  full node is up. Uses `load_existing_identity()` (NEVER generate).

---

## Android — Dart background handler

`lib/src/core/services/push_notification_service.dart`,
`_firebaseBackgroundHandler` (`@pragma('vm:entry-point')`, never moved or renamed, see
"Firebase sits behind one file"). Runs even when the app
is force-killed (Android relaunches the isolate for a high-priority data message).

Order (happy path): init Rust → `getPushProfile` (name+avatar, don't post yet) →
`startFetchNode` → post ONE already-populated banner (no generic flash). Fallback
to name+avatar/generic only on empty/error/locked-identity.

Notification UX: per-peer card (`sender.hashCode`), InboxStyle last-3 +
"+N more · X new messages", Android-painted count, `groupKey:'hollow_dm_group'` +
silent group summary (`GroupAlertBehavior.children`) bundling multiple peers,
`dismissPeerNotification()` clears the summary when no children remain. Status-bar
icon MUST be the monochrome `@drawable/ic_stat_hollow`.

Background-isolate gotchas: `RustLib.init()` is NOT idempotent (reused isolate
throws "twice" → treat as ready); NEVER `load_or_create_identity()` (use
`load_existing_identity()`); `log_path()` honors `set_data_dir()`. Lines
accumulate across separate pushes via `_accumulateLines` (keyed by message_id so
edits replace; cleared on chat open via `clearNotificationLines`).

---

## iOS — Notification Service Extension (Tier B, LIVE)

**The crux:** iOS does NOT run the Dart `content-available` background handler when
the app is **force-killed** (Apple won't relaunch a user-terminated app). Only the
**NSE** (a separate process iOS always spawns for `mutable-content:1`) runs. So all
iOS content resolution happens in the NSE.

**The app adds nothing to an iOS push (Dec 11, build 0.15.0 (67) fix).** The sidecar's
alert carried `content-available` too (dropped in the same fix; a relay whose sidecar
predates it still sends it), so iOS also woke a suspended app and LAUNCHED a dead (not
user-closed) one BEHIND THE SCREEN. That launch used to run all of `main()`:
App Lock keys, `=== Node starting ===`, a relay session RelayTriggers took for on screen
(a background launch reports `inactive` from `viewWillAppear`, never `paused`), topic
and channel catch-up, WebRTC with the sender, and the live `notifyDm` posted a SECOND,
neutral "Hollow / New message" (lifecycle `inactive` = background, protection state not
loaded yet = hidden). Firebase then completed, iOS froze the app mid-sync holding the
shared database's lock, and RunningBoard ended it (`0xdead10cc`, 2.3 s after launch),
so the next push launched it again: two banners and a kill per push. Now:
- `main()` first awaits `IosLaunchGate.waitUntilOnScreen()` (`ios_launch_gate.dart`,
  AppDelegate channel `hollow/launch` `behindScreen` = `applicationState == .background`):
  nothing (data dir, Rust, Firebase, `runApp`) runs until the app is shown; a lifecycle
  change or a 500 ms poll releases it, a channel failure boots as before. Logged after
  Rust starts: `[HOLLOW-LAUNCH] launched behind the screen, waited N s`.
- `firebaseWake` on iOS only checks the identity is still here (else forgets the push
  registration) and returns: no wake open, no profile read, no fetch, no banner. Every
  logged iOS wake had ended in "Full node is running" anyway; the iOS replace paths in
  `handlePushWake` stay only as guarded defence (`_wakeOnIos`, no generic post on iOS).
- A wake never re-resolves a data root its isolate already has (`hollowDataDirResolved`):
  on iOS it ran in the app's isolate and reset `hollowDataDir` to the private
  `Documents/hollow` (log: "The data folder was set already, so ... was not used"),
  which moved the NSE heartbeat and push log out of the App Group.
- Banner taps: firebase_messaging hands a tap to Dart through a ONE-SLOT channel buffer,
  so a foreground push that lands while the app is held or booting (push init runs after
  unlock and node start) displaces it, and it never reports a tap on the push that
  launched the process (`_initialNotificationID`). `ForegroundBannerPresenter` (firebase
  forwards every response to it) keeps each remote tap (no `NotificationId`, default
  action, last 8); Dart takes them over `hollow/launch` `takeTaps` at push init and on
  every `resumed` (`deliverHeldIosTaps`) and routes them through `_deliverTap` with
  firebase's own taps: `openFirebaseWake(tap: true)`, each FCM message id once.
  `onMessageOpenedApp` is still listened BEFORE `onBackgroundMessage` registers.
- If `hollow/launch` does not answer (the channel is registered only when the root view
  is a FlutterViewController) the gate boots ungated and logs
  `[HOLLOW-LAUNCH] gate channel missing, booting`.
Guards: `test/ios_launch_gate_test.dart`, `test/ios_push_wake_banner_test.dart`,
`test/ios_held_tap_test.dart`, `test/fcm_link_test.dart` (the displaced tap, on the real
plugin), sidecar `test/fcm_message.test.js`.

### Files
- `ios/NotificationService/NotificationService.swift` — the NSE.
- `ios/NotificationService/HollowPushBridge.h` — bridging header exposing the C-ABI.
- `rust/hollow_core/src/push_enrich.rs` — the Rust C-ABI (OUTSIDE `crate::api` so
  flutter_rust_bridge codegen never scans it; `pub mod push_enrich;` in lib.rs).

### NSE flow (`didReceive`)
1. Set `content.threadIdentifier = sender` (native per-peer grouping).
2. **Tier A (instant):** read the App Group `push_hints/hints.json` cache (written
   by `lib/src/core/services/push_hints_cache.dart`) → set title=name, attach
   avatar, body="Sent you a message". Writer & reader paths MUST match
   (`push_hints/`, NO `hollow/` prefix). The avatar is the file the hint's
   `avatar` path names, `push_hints/<master>.png`, ImageIO decodes it, so it is
   only ever `get_notification_avatar`'s PNG. The writer (`PushHintsCache.writeNow`,
   at every friend list load and profile update, 1.5 s debounce) runs ONE pass at a
   time (a call during a pass queues the newest list), hands Rust the digest the
   existing file was drawn from (`avatar_of` in hints.json): still that avatar =
   UNCHANGED, no draw. Otherwise it writes each picture to a
   `.tmp` and renames it, and on a PENDING answer (or a read that throws) KEEPS the
   last `<master>.png` and rewrites after 3 s, 10 s, 30 s, 1 min, 3 min (the FFI read
   has started a background draw meanwhile, at most 4 at once, each waiting the
   60 s background slot wait); None removes it. Every `.img` (0.14.3 and older,
   which could hold the peer's own bytes) is removed on every pass. A pass logs
   `[HOLLOW-PUSHHINTS] wrote N hint(s), P picture(s), Q not drawn yet` to
   `hollow_debug.log` (counts only). Trap (0.14.3, fixed after): the first version
   took any "no icon" as final and pruned the file, so a busy slot at the one write
   after launch (image checks of a sync burst hold both slots) lost the picture
   until the next profile event. The NSE attaches only `push_hints/<master>.png`
   (`hintPicture`: that fixed name in its own container, whatever path the hint
   names, and only with the PNG signature): an update installs the extension before
   the app's first pass, so the old hints still name the old `.img`. A wipe
   (`forget`) drops the queued list, waits for the pass under way, which writes
   nothing more, then deletes; guard `test/nse_hint_picture_guard_test.dart`.
3. **App-active heartbeat check, FIRST (before App Lock and the hints):** if
   `<AppGroup>/push_diag/app_active.txt` is younger than 10 s the app is resumed on
   screen and its live node has the message: no fetch (it would race the live node),
   nothing at all (`showNothing`, below; a quiet entry without the entitlement), App
   Lock on or not. App Lock on and off screen: the generic banner, loud, nothing
   fetched (a stranger's sealed wake too: nothing is opened then).
   Hints: name, avatar and "Sent you a message" when the sender is hinted; a sender the
   hints do not name (our own devices, a friend device not hinted yet) keeps "Hollow /
   New message" and is STILL fetched (Rust joins only our own room or a friend's).
4. **Tier B (force-killed):** call
   `hollow_push_fetch_and_decrypt(data_dir, relay, sender, license, timeout)`
   pointing at `<AppGroup>/hollow_data`. Returns JSON
   `[{text,message_id,timestamp,has_image}]`, or NULL. `"[]"` is the ONE answer for
   "nothing new" (`fetch::banner_answer`): the join was answered, the socket then went
   quiet, and every frame was a held copy, a replay at or before the read mark, or no
   message. **No relay version sends a fetch socket `members`** (it learns nothing about
   the room, pinned by live `test_fetch`), so the fetch sends a WebSocket Ping right
   behind its join and the matching Pong is the answer (`JoinAnswer`): uWS handles the
   join, its replay (offline buffer and grace ring) written, before it reads the Ping,
   so the Pong comes after every replayed frame (live `fetch: the pong to a ping behind
   the join ...`, also run against the 0.15.0 relay). A `room_denied` for our room or an
   `error` frame is no answer. Once answered the fetch waits only the 1.2 s idle window
   for a sender still online, so a nothing-new fetch ends in about a second, not 18 s.
   Anything the fetch could not read (no session opens it, a stale or missing MLS group,
   a DM or post this build opens but cannot parse, a header-only file, a storage-node
   header, a broken socket, a refused login, no identity or Olm account) is
   `FetchedDm.unread`; with nothing readable beside it the answer is NULL, and NULL
   keeps the loud Tier A / generic banner.

**Nothing shown (Dec 16, 0.15.2).** Apple granted the filtering entitlement to the
PRODUCTION extension id only (`NotificationService.entitlements`; Hollow Dev signs
with `NotificationServiceDev.entitlements`). `HOLLOW_NSE_FILTERING` (Variant-prod
YES, Variant-dev NO) reaches Swift as Info.plist `HollowNseFiltering`
(`NotificationService.mayFilter`); `showNothing` delivers `UNNotificationContent()`
(drops the push) only then, else its fallback. RULE: nothing is shown only for a
wake KNOWN to hold nothing; anything merely UNREAD keeps today's banner. It drops: a
wake Rust REFUSES (`hollow_push_open_wake` status `WAKE_REFUSED`: unsealed once
keyed, altered, replayed), the app on screen
(heartbeat age 0 to 10 s; a future stamp is not fresh), a fetch answering `"[]"` (DM
and channel; strangers and blocked senders read as `[]`), a server Rust KNOWS this
phone hides (`hollow_push_server_hidden` = 1, a server not held counts). It NEVER
drops: no App Group container or no identity in it (container resolved FIRST, then
the identity; both loud: a group missing from the profile after the Dec 9 team
transfer, or `ios_data_dir_migration` leaving the data in the app's own folder, would
otherwise silence every push), an install wiped mid-fetch (the push as APNs sent it),
App Lock wakes, a NULL fetch, `WAKE_UNREADABLE` (a key file or replay record that
will not read, or a wake of ours outside the time window; an iPhone after a restart
and before its first unlock cannot read its data-protected files, and every wake must
still alert; generic banner), `SERVER_UNKNOWN` (-1, the gate will not read: neutral banner,
no thread or tap data), the `!shown` age-restricted fallback. Rust keeps `[]` honest:
the fetch errors (NULL) when the server state, the age gate or the friend list will
not read (`stored_server_state`, `wake_age_hidden`, `dm_wake_room` return `Err`), and
a notification level that will not read is "all" (`channel_notification_level`).
Accepted residual (Vitalii, Dec 16): a friend's brand-new device this phone has not
learned yet resolves to itself and reads as a stranger (`[]`), so its first wake
shows nothing in production; the message arrives when the app opens, and opening the
chat teaches the phone the device.
Guard `test/nse_quiet_entry_guard_test.dart` pins every site (and a count as a
tripwire).
The CI release flow signs with stored profiles: its NotificationService profile
must carry the capability.

**Quiet entries (Dec 11, a17-pushpres; now the no-entitlement fallback).** Without
Apple's filtering entitlement the extension must deliver every push, and empty
content shows the original alert. What it can do:
`deliverQuiet` = `quiet` (`interruptionLevel = .passive`, no sound: into the list, no
screen light; no entitlement needed) + the neutral "Hollow / New message", through the
PLAIN handler (never `replacingOlder`, so it never removes an unread banner), after
removing the conversation's earlier quiet entries (`olderQuiet`: passive AND same
thread; nothing else Hollow posts is passive), so they never stack. Used for the app
resumed on screen and for `"[]"` (DM and channel). App Lock on and the app off screen:
the extension cannot look inside, so every wake there is a loud neutral banner. Guard
`test/nse_quiet_entry_guard_test.dart`. The relay wakes a device for ANY direct frame
it deposits while the device is offline or its session in grace (`try_push_notify`),
whatever the frame is, so wakes with nothing new behind them are normal. So a client
sends no direct a sleeping phone does not need: a settled friend request's mailbox
replay is answered once per request frame (`social::settled_request_answered`, x2-wakes
Dec 18; it used to re-answer on every connect for a day, a loud banner each under App
Lock; a DM from the requester proves nothing, a pending requester may write). A live-only
frame that has to be sent to a device that may be away goes as a QUIET direct (0x0B, only
to a relay whose `auth_ok`/`resumed` says `quiet_direct`, else 0x04): the relay delivers
it to a device that is up (in the room, in grace, or logged in and not joined yet) but
never parks it for one that is away, never wakes for it, and never hands it from a ring
to the mailbox. A copy kept for an app that was up (`BufferedMsg::quiet`) never keeps a
held wake alive either: not as unread at `go_offline`, not when a push fetch takes it, not
from a ring it was replayed into, and no snapshot keeps it. Today that is a storage node's health note (`NodeHealth`, `NoSession::DropQuiet`), and
the restore hold's ask (`settled_out`, HOL-SEC-286, through
the pinned server room, `NoSession::Reach`) and its key request: the member often cannot
see the owner's devices (the locked room hides them), and the owner drops a late ask
unread, so a parked copy only woke the phone (about 10 wakes in 8.5 h, then 4 a day).
A storage node OFFER and its answer (`NodeOffer`, `NodeChoice`) are ordinary directs on purpose
(Dec 22): each waits at the relay for a friend who is away, which wakes that phone once. The fetch
keeps them and shows nothing; with App Lock on the extension fetches nothing, so the wake shows
as the neutral "New message". Our own node settings (`NodeBookSync`) go only to our own devices,
whose phones list our device ids in `~dm`. Harness
`e16cu_offers_and_answers_wake_a_phone_health_and_own_statements_do_not`.
Traps: decide quiet where the message is typed (`olm_lane::deliver`, `OlmFrame::direct_as`),
the relay cannot read inside Olm; never make a call signal or anything the phone must act
on quiet (an away phone hears of a call only through the deposited `CallSignal`'s wake); a quiet
frame to a relay rolled back to one without 0x0B under a resumed session is dropped
(unknown opcode). Own siblings' directs wake nothing while the phone's `~dm`
prefs list them (below). A device whose app logged in but has not joined the room yet
has the wake held (`judge_held`): it goes only if that app dies first. The relay
paces them and never goes silent (`wake_pace.h`, Dec 16 2026): a device's gap is 10 s
for its first 30 wakes of an hour, then 2 min. A wake asked for inside the gap WAITS,
once per (device, sender), and at the gap's end (`send_held_wakes`, 1 s timer) every
waiting sender gets a wake of its own, at most 3 a gap, address shares in turn
(`turns.h`), the rest at the next gap (a wake names ONE sender and its fetch joins only
that conversation's room, so each waiting conversation needs its own; the cap keeps a
flood of fresh identities from multiplying wakes). Worst case for a friend while N other
addresses wait on the phone: ceil((N + 1) / 3) gaps, so two minutes against one or two
addresses. A wait ends when the device lost its token or was online for
`ONLINE_SETTLED` (60 s, time to join its rooms and read); a login that dies sooner leaves
every wait whose DM is still unread (offline queue, or session ring not acked), and
nothing is sent while a socket is up. It also ends when a fetch READ its messages (below).
A muted or denied sender is skipped. Waiting senders
are charged to the depositor's address share (16 MiB of real heap, 32 per device,
heaviest share shed first). RAM only: a stopping relay hands every waiting wake to the push
workers, DMs before channel pushes, and stays up to 5 s for them (`drain_pushes`); what is
not posted by then gets no wake, its message is in the snapshot. Residual: a stranger's
wake is still a wake (its fetch reads as nothing new), and 31 or more other addresses
waiting at once can shed a friend's single wait.
   **A fetch ends the wakes it answered** (`unread.h`, `begin_fetch_read`, `end_fetch_reads`,
   Dec 17 2026). One fetch drains the whole room, so a second message sent inside the gap is
   usually read by the first wake's fetch; its own wake then found nothing, and released
   Android replaced the readable banner with "X sent a message". Each wait and held push now
   remembers the stamps (`OfflineIndex` seqs) of the copies behind it, in `offline_buffer` or
   the ring of a session in grace. Written is not read, so it ends only on proof: the relay
   sends a WebSocket ping behind the copies, the pong comes back once the app's library read
   past them (tungstenite answers by itself, so every released client does), AND the socket
   then closes with a close frame (`run_fetch` ends with one; a killed process does not).
   While the fetch runs (30 s at most, `FETCH_READ_WAIT`) the wake waits for it. Never ended:
   a fetch that died, hung up early or joined another room; a message with no copy here
   (a 0x09 without payload, a copy evicted or moved out of the ring at the end of grace). The pace stays: a fetch is not the app opening.
   **A message that meets only the fetch's socket** (w2-push, Dec 17 2026; until then it went
   to that socket alone, with no copy and no wake, so a fetch that had stopped reading lost
   it to silence until the app opened). `fetch_slot` finds that the room slot is held by a
   fetch: the message is written to it (a JSON `direct` in its 0x06 form, the only one
   `run_fetch` reads), a copy is kept (`offline_buffer`, or the ring of a session in grace),
   a ping goes behind it, and the deposit ASKS for a wake like any other, marked as being
   read (`Pace::reading`) BEFORE `due()` runs, so a message during a fetch never posts a
   second wake at once. Read (that ping or a later one answered, then a close in order): the
   wait ends and the copy leaves the queue (`drop_read_copies`). Not read: the wake goes when
   the socket is gone, or 30 s after the oldest message the fetch owes an answer for, and the
   next fetch is replayed the copy. That join takes the copy off the queue unproved, so the
   wait is marked (`Pace::taken`): an app that opens and dies beside a dead fetch used to drop
   it. What a grace ring cannot keep is buffered, and a direct to a device whose fetch sits in
   an `inbox:` room is buffered and wakes it, never handed to the fetch. `FetchProof` (`unread.h`) holds what one fetch was
   written: 64 unanswered batches, 8192 stamps; past either a message proves nothing and
   wakes the phone. A server room the fetch cannot SEE (a locked server, whose door a fetch
   never proves) hands it nothing live, as before: the post is buffered and pushed as for a
   phone with no fetch. No app change: every released fetch answers pings and closes in order.
5. `bannerContent`: render the LAST 3 messages as a multi-line body + "N new
   messages" subtitle. Image/sentinel texts → "📷 Image".
6. Sample `task_vm_info.phys_footprint`, log to `<AppGroup>/push_diag/nse_metrics.log`
   (capped 64KB). Deliver. `serviceExtensionTimeWillExpire` delivers best attempt.
   **PRIVACY (2026-07-02):** the fetch-ok log lines log only `jsonLen=` — never the
   decrypted JSON itself (it contains message plaintext and used to be logged as a
   160-char prefix). Same rule Dart-side: `_firebaseBackgroundHandler` logs only
   whitelisted routing keys (type/sender/server/channel), never the whole payload map.

### Rust C-ABI — push_enrich.rs
- `hollow_push_fetch_and_decrypt(...) -> *mut c_char` (JSON; free with
  `hollow_push_string_free`). Wraps `node::fetch::run_fetch` with its OWN
  `current_thread` tokio runtime (no Dart isolate / global runtime in the NSE).
  `set_data_dir(data_dir)` first so identity + DB resolve to the App Group copy.
- The old `hollow_push_decrypt` fork-decrypt export was DELETED (audit 2026-09-26,
  candidate O4): unused, and it built first-contact sessions on an unauthenticated key.
- Edition 2024: `#[unsafe(no_mangle)]` + explicit `unsafe {}` inside `unsafe fn`.

### Data-dir migration & shared DB
`lib/src/core/services/ios_data_dir_migration.dart` MOVES the data dir from the
private sandbox to `<AppGroup>/hollow_data` (copy-verify-delete, idempotent, falls
back on failure) so app + NSE share ONE SQLCipher DB. Runs in `main.dart` BEFORE
RustLib opens the DB. The App Group container path is also stable across reinstalls.

**CRITICAL — shared DB MUST use `journal_mode=TRUNCATE` on iOS, not WAL.** WAL's
persistent `-shm` lock in a shared container makes RunningBoard kill the suspended
app with `EXC_CRASH 0xdead10cc`. `busy_timeout=4000` lets app+NSE coexist. Set in
`storage/messages.rs` behind `#[cfg(target_os="ios")]`.

Heartbeat: `IosPushHeartbeat` (`ios_push_heartbeat.dart`, driven by
`hollow_shell.dart`'s lifecycle and started at bootstrap) rewrites `app_active.txt`
every 5 s ONLY while the app is `resumed` and clears it on any other state; writes and
clears run in order on one queue, and a write still queued after the app left does
nothing. The NSE trusts it for 10 s (two beats). `inactive` does not beat: the app
switcher is inactive, and a swipe-kill from there leaves no later turn to clear it.
Trap (fixed Dec 11): it used to be written ONCE per resume, so 12 s into a chat a
push the app already showed was fetched by the NSE (racing the live node) and
delivered up to 18 s later, after the person had closed the app, as "Sent you a
message". Guard `test/ios_push_heartbeat_test.dart`.

### Build wiring (no manual Build Phases)
The Rust lib ships as `hollow_core.framework`, the `hollow_core` framework target of
`ios/Runner.xcodeproj` (since the Swift Package Manager move, Dec 2026; no CocoaPods):
its first phase runs cargokit (`rust_builder/cargokit/build_xcode.sh`) and force-loads
`libhollow_core.a`. Runner links + embeds it; the NSE target depends on it and LINKS it
without embedding (runpath `@executable_path/../../Frameworks` finds the app's copy), and
links nothing else (Firebase/WebRTC would blow the ~24MB NSE cap). One copy of the core
for app and NSE. Bridging header set via `SWIFT_OBJC_BRIDGING_HEADER` on every NSE
config. `test/apple_spm_guard_test.dart` pins the wiring.

NSE measured footprint **~3MB vs the 24MB cap** — the whole networking+SQLCipher+
vodozemac stack fits (phys_footprint counts touched pages + dead-strip).

### Diagnostics
The "Export Push Diagnostics" button was REMOVED from mobile settings (2026-07-02,
HOLLOW_PLAN 1976) — the NSE still writes `push_diag/nse_metrics.log` (now
content-free, lengths only) and the Dart side writes `push_debug.log`. Settings >
About > Diagnostics > "Debug logs" exports them in one redacted file, with the debug
and crash log tails (iOS, and Android since 2026-10-07, where the NSE parts are
skipped), plus the screen share extension's `push_diag/broadcast.log` on iOS. Both
extensions append with the THROWING FileHandle calls (`seekToEnd`,
`write(contentsOf:)`) and drop a line that fails: the legacy calls raise an exception
Swift cannot catch, so a full disk aborted the extension (Dec 11, a17-share2).

### Other iOS facts
- UIScene lifecycle since Dec 11 (Xcode 27 needs it), with plugins still registered in
  didFinishLaunching on the engine AppDelegate owns: firebase_messaging 15 does its
  APNs setup on `UIApplicationDidFinishLaunchingNotification`, which a
  `FlutterImplicitEngineDelegate` registration misses. firebase stays pinned below the
  iOS-SDK-v12 break (`firebase_core ^3.15.2`, `firebase_messaging ^15.2.10`); a bump
  moves Android, macOS and the Windows C++ SDK too. Wiki `rules_mobile_push`.
- `aps-environment=production` for TestFlight (release-signed).
- **Vitalik builds iOS via Xcode Archive himself — NEVER run `flutter build ios`.**

---

## Channel push notifications (server channels, 2026-06-10)

DM push extended to server channels. Same privacy invariants: push payload =
opaque IDs only (`{type:'channel_wake', sender, server, channel, mention:'1'/'0'}`),
relay never learns server membership, content decrypted on-device.

### Sender fan-out (message_ops.rs `handle_send_channel_message`)
After the room/topic broadcast, the sender filters `server.members` by
`!same_identity(self)` + `!peer_is_reachable` (offline members, excluding our own
siblings) and **expands each offline MASTER member to its real DEVICE ids** —
`devices_for(master)` ∩ has-session ∩ not-in-room (the same offline-real predicate
as DM fan-out; falls back to the master id for a single-device member). The relay
keys the push token + buffer by DEVICE id, so targeting the bare master would buffer
under an id no device authenticates as → no push reaches any device (Step 9A fix).
Each target device gets a **0x09 frame**:
`[0x09][room\0][target\0][channel\0][flags:1][payload]` (flags bit0 = mention; the
mention is computed once per master and applied to all its device frames).
Payload = the SAME wire bytes the room broadcast carried — MLS group ciphertext
is decryptable by every member, so one encryption serves both paths
(`send_mls_broadcast_topic` now returns the serialized `MlsChannelMessage` bytes).
A sender with no group to
encrypt with (its Welcome still on the way, an MLS failure) fans the post out over Olm to
who is online; pairwise Olm can't pre-encrypt for offline peers without burning ratchet
slots, so their 0x09 carries an `MlsChannelMessage` with an EMPTY `body`, which every
fetch (0.15.1's too) reads as a post it cannot open: the generic banner. Until 0.15.2 the
payload itself was empty, so the relay buffered nothing and the phone found an empty
room, which reads as nothing new (silent on iOS since the filtering entitlement). Residual: such a
post from an older sender shows nothing on a 0.15.2 phone (it arrives when the app opens).

Who a post mentions is ONE rule, `node/mentions.rs` (`PostMentions::read` once per post,
`include(member)` per member), read by the sender (the 0x09 flag and the hint), a live post
(`ChannelMessageReceived.mentions_me`), a received hint (`hint_names_member`), the woken
device (`fetch::fetched_post_mentions`), and since 0.15.2 the unread recount
(`count_unread_channels_with_mentions`) and the highlight (`posts_mention_me`), both through
`StoredPostJudge`, which reads the server's names from the store once per call and only for a
post with an `@`. Dart only follows the verdict: never search a post's text for a name there.
The one exception is the coloured "@name" tag, drawn for every member's name by
`lib/src/core/mention_names.dart`, held to this rule by the shared `test/mention_vectors.json`.
Both calls take our master from Dart (the first recount runs before the node starts). A meeting
has no stored server, so there only our own names are known. A mention is
`@everyone`, a reply to that member's post (`get_channel_message_sender(reply_to_mid)`), or
`@name` for any of the member's names: PROFILE name (`profile_display_names()`, one query,
only for a post with an `@` and no `@everyone`), server nickname, the server state's name,
and the short id Dart writes for someone with no known name (`short_label` =
`shortPeerLabel`). `@name` matches the name as written (spaces included), any case, not
inside a longer word on either side: "@Vitalik Pro," counts, "@Vitalik Professional" does
not count for "Vitalik Pro". **The longest member name at an `@` wins**, so "@Alex Smith"
does not mention Alex. A phone knows only the co-member names it stores; a longer name it
never learned outranks nothing, so it shows a banner too many, never one too few.
**Trap (fixed Dec 16, lg-push35):** the server state's `members[].display_name` is not
reliably a person's name: persisted it is `short_name(owner)` ("12D3KooWabcd...") or
`admission_name` ("abcd...wxyz"), and only a live profile arrival writes the profile name
there, in memory. The old rule compared whitespace-split tokens to it and the nickname, so
an `@name` rarely flagged a push or kept a banner in a mentions-only channel (`@everyone`
and replies worked; unit fixtures had named members "Alice"). Both ends need the fix: an
older SENDER still sends `mention=0`, and the relay never wakes a mentions-only channel.
**Limit, a rename:** each end judges with the names it holds. Until the phone holds the new
name (rename on the desktop, phone app not opened since), "@NewName" wakes it and shows
nothing; a sender still holding the old name writes "@OldName", with the same end.

**The hint** (`ch_hint` / `notif_hint`) keeps its wire fields. `mentioned_names` lists a
member's WHOLE name as the sender holds it where one stands after the `@`, else the bare
word as before 0.15.2, so an older app (which looks its own name up in the list as it is)
now counts names with spaces or a comma behind them too. From an older sender a name with a
space still arrives as its first word and does not count; the live post does.

### Relay (`handle_binary_channel_direct`, ws_handler.cpp)
Only acts when the target is FULLY offline (online members got the broadcast):
buffers the payload (separate cap `MAX_BUFFERED_CHANNEL_MSGS_PER_PEER=30`,
replayed as 0x06 on room join exactly like DMs) and calls
`try_channel_push_notify`, which filters by:
1. **Push prefs registry** (`set_push_prefs` text msg → `RelayState::push_prefs`,
   `peer → server → {level, channels{cid→level}}`, RAM only, replaced wholesale).
   Lookup (`push_pref::level_for`, `push_pref.h`): a sibling's mark, then the
   server's channel override, its level, then the phone's `~default` entry
   (0.14.1, the level of servers it never set), else "all" (unregistered peer
   or an older client, backward compatible). DM wakes read only `~dm`. Filtering MUST be relay-side: iOS alert pushes cannot
   be suppressed after delivery. The app syncs prefs via
   `notification_provider._syncPushPrefsToRelay()` on loadAll/setServerLevel/
   setChannelOverride — **MOBILE-ONLY** (desktop sync would overwrite the
   phone's filters); swarm.rs caches + re-sends on every reconnect like the token.
2. **Pacing, never silence** (`chan_pace.h`, Dec 16 2026): a post that is no
   mention pushes once per 2 min per (device, server) for the first 3, then once
   per 10 min, until the full non-fetch app rejoins that server room
   (`handle_join`, or a resumed session; deliberately NOT reset on disconnect); a
   mention once per 10 s, spending none of the three; any two pushes to one
   device 5 s apart. A post inside a gap is HELD, the latest standing in (a held
   mention gives way only to another mention), and pushed when the gap ends, so
   the last post of a burst always notifies (until Dec 16 it was dropped, and a
   server went silent after three). When several are ready, address shares take
   turns, a mention counted as ready 30 s earlier: against N other addresses a
   post goes 30 s + 5 s x (N + 1) after its own gap at the latest (40 s against
   one), a mention 5 s x (N + 1), for N up to 32. Held entries are charged to the lightest of
   their writers' address shares (64 MiB of real heap, 256 servers per device,
   heaviest share shed first). A push fetch that proved it read every post
   behind a hold ends it and leaves the pace (see "A fetch ends the wakes it
   answered"). A login that dies before it joined the server leaves the hold; a stopping relay sends held pushes after the DM wakes, best
   effort within the same 5 s.

Sidecar: `channel_wake` data type (FCM data values must be STRINGS — mention is
'1'/'0'); for a bare token iOS `apns-collapse-id = iosCollapseId("server:channel")`
→ one replaceable banner per channel; a keyed token's banner is replaced on the
phone (thread `server:channel`); same generic alert body.

### Fetch + MLS decrypt (fetch.rs)
`run_fetch` gained `server_room: Option<&str>` + `mls: &mut Option<MlsManager>`.
Channel wake joins the SERVER room (fetch=true, invisible), parses 0x06 replays
+ live 0x05/0x08 frames, decrypts `MlsChannelMessage` with the state
`fetch::channel_wake_mls` loads (the server's group plus, within a byte budget, the own
group of each channel the stored state restricts and lets us see; Android's fetch and the
iOS extension both call it, and it holds no other server's rows), inserts
channel rows (dedup `channel_message_exists`). **It saves the reads of stored posts
ONLY (HOL-SEC-249, 0.14.2):** the copy that decrypted every frame (to learn what it
was) is dropped unsaved; `save_posts_read` reloads the group from disk, decrypts again
just the posts whose row was stored (`PostRead`) and saves that (single-writer-safe,
same heartbeat/FETCH_ACTIVE guards as Olm). Every other frame it read (an edit, a
deletion, a reaction, a hint, a CRDT op, a file header) keeps its message key for the
app, which reads the SAME ciphertext from the channel's ring or its resumed session;
before, the save spent those keys and the app's copy never opened. No commit is
processed, so no epoch moves and no past epoch is captured (`mls_past` rules hold).
Reach today: topic frames (`0x08`, where edits/deletes/reactions ride) go only to
sockets SUBSCRIBED to the topic (relay `Cast::reaches`), and the fetch socket never
subscribes, so what it meets live are `0x05` room broadcasts (hints, MLS CRDT ops,
channel file headers) whose copy waits in an iOS grace session's ring. Harness
`sec249_the_app_still_reads_its_ring_copies_after_a_channel_wake` feeds it an edit, a
reaction, a post and a deletion and checks the app opens the ring's copies.
**Stale MLS epoch (missed a commit while
offline) = graceful**: decrypt fails → content-free banner → app self-heals via
channel sync + MLS recovery on next open. `FetchedDm`/`FetchedMessage` carry
`server_id`/`channel_id` (None for DMs).

### Android (`_handleChannelWake`)
Local re-check via `get_push_channel_meta(server_id, channel_id)` (new FFI: opens
its own SQLCipher like get_push_profile, returns server/channel names + the
effective LOCAL level resolved from `notif:` keys — catches stale relay prefs).
Fetch → group the replay burst by channel (it spans the whole server room; Rust
filtered each post by its own channel's level and judged mentions itself) →
per-channel banner "ServerName • #channel" / "Name: text", InboxStyle,
own group `hollow_channel_group` + silent summary (id 0x40000002), notif id =
`_iosCollapseId('$server:$channel')` (shared FNV impl). The generic fallback banner
(`channelWakeShowsFallback`) is for a fetch that did not answer only: `_fetchChannelWakeMessages`
is null when it failed (Rust errs for anything unread, `banner_answer`), and an empty map is
nothing new, no banner. Until 0.15.2 both came back as an empty map, so in a server set to
every message a wake with nothing behind it said "X sent a message" for a post already shown.
Since Dec 17 2026 the relay's held pushes meet that case: two quick posts, the first push's
fetch takes both, and the held second push fires two minutes later to an empty room. Tap payload
`channel:<sid>:<cid>` → `registerOpenChannelHandler` (MobileShell, cold-start
buffered). `dismissChannelNotification(server, channel)` wired in
MobileChatRoute's channel branch. A wake whose OWN channel is muted here still fetches
(w2-push): one push stands in for every post the relay held in the server, and returning
early left the other channels' posts stored by nobody and announced never.

### iOS NSE (`handleChannelWake`)
`hollow_push_fetch_and_decrypt` gained a **6th param `server_room`** ("" = DM
mode) — bridging header + BOTH call sites updated. Channel entries additionally
carry `server_name/channel_name/sender_name` resolved in Rust
(`push_enrich.rs`: parses `load_server_state` JSON + `load_profile_light`) — NOT
via PushHintsCache. `threadIdentifier = "server:channel"`; renders "Server • #channel" +
last-3 "Name: text" lines; app-active heartbeat skips the fetch as with DMs.

**One banner for several channels (`ChannelBanner`, w2-push, Dec 17 2026).** The fetch takes
every post waiting in the server and the relay pushes no second time for what it read, but
the extension may show one banner per push. It used to show only the wake's channel, so a
post or a mention elsewhere was stored and never announced. Now a mention leads whichever
channel it is in (the wake's own first, then the newest), else the wake's channel, else the
newest post's. Its three lines: the newest mention first, then the mentions before it, then
the last posts since. The subtitle names the rest ("3 new messages, more in #random and
#dev", "Also mentioned in #dev"), two by name, a nameless one counted and never shown by its
id. `mentions_me` in the JSON is Rust's own reading of the decrypted post, and only posts of
the wake's server count (the one the age gate judged). A banner led by another channel sits
in THAT channel's thread and carries `banner_channel` in userInfo for the tap
(`_bannerChannel`, iOS only).

**What the next banner may take away (`BannerThread`).** A banner replaces the older ones of
its thread, and that was the only word of a mention elsewhere: "Also mentioned in #random",
led by #a, was gone with the next post in #a. So each banner carries `banner_told` in
userInfo, one "weight:channel" per thing it tells besides new posts in its own channel (bit 1
= by name, bit 2 = a mention; a mention in its own channel counts; "0:" = posts it could not
read). An older banner goes once everything it tells is told at least as plainly by newer
ones in the thread. Each one kept says something no newer one does, which bounds a thread by
the server's channels however long the night. Under App Lock the neutral banner takes them
all away (one from before the lock still quotes a post). Opening the channel clears its thread
(`dismissChannelNotification` -> `removeIosThreadBanners`; before, nothing in the app did).

**Our own userInfo keys** (`banner_channel`, `banner_told`) are stripped in `didReceive`
before anything can deliver (`ChannelBanner.withoutOwnKeys`), and the push "as APNs sent it"
for a wiped install is that stripped copy: whoever writes the push outside the sealed block
(relay, Google, Apple) could write them too. A push without `mutable-content` never meets the
extension, so `_openChannelFromPush` also opens only a channel `meCanSee`, else the server's
page. A new key joins the list in `withoutOwnKeys`.

**Posts the phone cannot place or read.** Nothing is shown only for a wake KNOWN to hold
nothing new, so an uncertain post is told and never named:
- a restricted channel the STORED state hides from us (a grant renewed or a role regained
  while the phone slept, or access really lost): its group is not loaded (x2-push), so the post
  is unread and not stored, and the wake ends in the nameless banner;
- opened by our leaf in a channel the stored state hides only by the time the post is judged
  (it changed between the load and the judging, a narrow window): the row is stored as the
  live node stores it, and `unplaced_post` hands back an unread entry with no channel;
- opened in the server's group while the stored state gives the channel a group of its own (it
  was opened to everyone meanwhile): the same entry, and the row is NOT stored, since the post's
  group does not fit its channel. Sync brings it once the state does;
- both are judged first for what we do know: already held, blocked author, the channel's level
  on the text we read (and a muted author in the second case) = nothing new;
- unread posts beside readable ones: `banner_answer` ends the list with ONE entry that has a
  server and no channel (JSON `{"server_id","unread":true}`; on Android a `FetchedMessage`
  with no `channelId`). iOS adds "more waiting in Hollow" to the subtitle; Android posts a
  banner "Crew / New channel messages", silent when others sounded, which any channel of that
  server opened in the app clears. Nothing readable at all is still an error and the generic
  banner.
- Restricted channels (per-channel subgroups): both push processes load their groups through
  ONE helper, `fetch::channel_wake_mls` (x2-push, Dec 18). Until then the iPhone extension loaded
  only the server's group, so every restricted-channel post was unread there ("more waiting",
  or the generic banner), mentions included, while Android read them. A post opened in a
  subgroup goes through the same gates as any other (`mls_envelope_fits_group`, signature,
  `fetch_post_refused`, then `can_see_channel` -> `unplaced_post`), so a channel the stored
  state hides is still told and never named (HOL-SEC-295). A channel restricted while the phone
  slept is not in the stored list: its group is not loaded and its posts are unread.
- What a channel wake loads (x2-push round 2, memory): only the groups it can show. A channel
  the stored state hides is not loaded (its post is unread: the same nameless banner as
  `unplaced_post`). The rest load smallest first while the stored bytes fit `WAKE_MLS_BYTES`
  (iOS 4 MiB, elsewhere 24 MiB), the server's group counted first; past that, unread. A server
  group over `WAKE_SERVER_MLS_BYTES` (iOS 5 MiB, about 1.5k members; elsewhere 64 MiB) loads
  nothing: unread, never a killed extension. Measured (round 3): a 1.5k-member group (4.4 MiB
  stored) costs +10.7 MB, +15.6 MB while a late frame opens one of its past epochs (a past
  epoch unpacks the group's rows again), beside the real extension's ~3 MB. `MlsManager::load_groups` reads of the live store only those groups' rows
  and the rows of no group (KeyPackages, key pairs: `mls_storage::live_row_group` tells them by
  key), through a 256 KB page cache (`load_mls_rows_lean`). Until then every push fetch held
  EVERY group's live rows (`load_from`, `scope_wanted`) and SQLite's 8 MB page cache filled with
  them: measured on a Mac with the extension's metric (phys_footprint, `x2push_footprint_probe`),
  a phone in three 1k-member servers took +18 MB for a wake of a 200-member one (0.15.2), +20 MB
  with round 1's channel groups; now +5 MB for the same wake with 40 channel groups. Traps: a
  scan that NAMES `v` pages in every value even when the row is skipped (`load_mls_rows_where`
  reads keys first, then each kept value in one savepoint snapshot); a partial copy refuses a
  whole save (`MlsManager.partial`), which would erase every group it did not load, so a failed
  save ENDS its saving (every later save errs and the store keeps the snapshot it loaded; a
  later delta would mix two generations of a group) and it never encrypts (an unsaved ratchet
  step must not leave): drop it after one save. A RELEASE of the read's savepoint that fails
  rolls back to it and releases it, else a pooled connection stays in that transaction. A
  pre-0.13 blob still loads whole. `save_posts_read` reloads the same groups the same way.
- The extension's page cache (round 3): `hollow_push_fetch_and_decrypt`, the extension's only
  fetch entry and a process of its own, calls `messages::use_lean_page_cache` first, so every
  connection that process opens (`MessageStore::open`, and so the lease pool) gets a 256 KB
  cache instead of 8 MB, which SQLite fills and malloc keeps after the close. Never in
  Android's `start_fetch_node` or the shared fetch code: that can run inside the app's process
  (guard `x2push_only_the_extension_entry_makes_its_process_connections_lean`). Measured: the
  0.15.2 full read of a 1k-member server fell from +23 MB to +13 MB; the scoped load gains
  nothing (it already read lean, and the size scan reads no value pages).
- Android, a mentions-only channel and a fetch that read nothing: still no banner
  (`channelWakeShowsFallback`), since the push's mention flag is the sender's word. iOS shows
  its generic one. Changed by x2-push: a mention in a restricted channel the stored state
  hides used to alert on Android through `unplaced_post`; that group is no longer loaded, so
  the post is unread and a mentions-only server stays silent. Accepted: that stored state
  means access was lost (or regained while the phone slept, and the app shows it on open).

**Peer text in a banner (`BannerText.line`).** Every line break (U+2028/2029 too) and run of
spaces becomes one space, so a post cannot fake a second sender's line, and the direction
overrides and isolates go. U+200E/200F/061C stay (ordinary in Hebrew and Arabic), as do ZWJ
and ZWNJ. Used for DM and channel text, the hint's name, sender, server and channel names;
names in the subtitle are cut at 30 characters. A channel name is free text, so in the
subtitle it is ONE word (`BannerText.word`: every gap and blank-drawing character a hyphen,
`#` and `,` gone, with their wide, small and lookalike forms such as `‚` `،` `♯`): "dev, also mentioned in #legal" shows as
`#dev-also-mentioned-in-legal`, and only a real mention reads as one. The title keeps the
lead channel's name as written.

Tests: `scripts/nse_channel_banner_test.sh` (the marked part of the file, compiled alone),
`test/nse_channel_banner_test.dart`, `test/ios_held_tap_test.dart`, Rust `w2push_*`.

Scope: TEXT channel messages only in v1 — channel files/images and
edits/deletes/reactions don't push (reconciled by channel sync).

Observed latency (Pixel, 2026-06-10): handler start → populated banner ~2.5s
(0.4s Rust init when cold + ~1s relay TLS connect + 1.2s `IDLE_AFTER_FIRST`
drain window); plus 1-3s FCM delivery upstream.

---

## Related
- `relay_uws_server.md` — relay offline buffer details.
- `rust_ffi_network.md` — FFI signatures.
- `rust_networking.md` — fetch.rs / ws_client.rs.
- Memory: `project_channel_push_notifications.md` (channel push),
  `project_ios_push_tier_b_disposable_nse.md`,
  `project_push_notification_implementation.md`, `feedback_app_group_path_match.md`,
  `feedback_ios_appgroup_sqlite_wal_crash.md`, `feedback_no_ios_build_command.md`,
  `feedback_fcm_image_invisible_bubble.md`, `feedback_rustlib_init_not_idempotent.md`.
```

## Notification tap → chat navigation (2026-06)

Tapping any Hollow notification opens the sender's DM chat. Three entry points, ALL required (push_notification_service.dart):
1. `fcmLink.onMessageOpenedApp` (`FirebaseMessaging.onMessageOpenedApp`) — system/APNs banner tapped while backgrounded (covers iOS NSE banners; payload `data['sender']`).
2. `fcmLink.getInitialMessage()` — app COLD-STARTED by a push tap.
3. flutter_local_notifications (Android bg-fetch banners): `onDidReceiveNotificationResponse` (app alive) + `getNotificationAppLaunchDetails()` (cold start). Every per-peer `plugin.show()` must pass `payload: sender` or the tap carries no target (the group summary intentionally has none → just opens the app).

Routing: `PushNotificationService.registerOpenChatHandler` (and `registerOpenChannelHandler` for channel pushes) is called from `_MobileShellState.initState`. Taps arriving BEFORE registration (cold start: push init runs in node start, shell mounts after identity unlock) are buffered (`_pendingOpenChatPeer`) and delivered on registration. The handler `_openChatFromPush` (mobile_shell.dart) mirrors the in-app banner: set `selectedPeerProvider`, null `selectedServerProvider`, `markDmSeen`, push `MobileChatRoute` via rootNavigator, clear selection in `.then()`.

**Multi-device device→master resolution — the iOS cold-tap fix (2026-07-02, awaiting device confirm).** A DM push `sender` can be the friend's DEVICE id, but every DM thread/provider keys on the MASTER. The 2026-06-20 attempt used the plain `identityFor` FFI — which reads ONLY the in-memory resolver, and swarm.rs warms that resolver *asynchronously* inside the spawned event-loop task. A buffered cold-start tap fires the instant MobileShell mounts (before the warm), so the device id resolved to ITSELF with **no error** — the `deviceLinkProvider` fallback never triggered → device-keyed empty thread. (The NSE always filed the same DM correctly because it warms from the `device_links` table directly — proof the link IS on disk at tap time.) Fix: `_openChatFromPush` now calls **`identityForPersisted`** (`identity_for_persisted` in api/network.rs, next to `identity_for`): in-memory resolve first; if it returns the input unchanged, open SQLCipher (same identity/passphrase pattern as `get_push_profile`), `warm_from_links`, resolve again; any failure degrades to passthrough. Logs `[HOLLOW-PUSH] identity_for_persisted: <raw> -> <resolved> (memory|db)` to hollow_debug.log — if raw==resolved on a `(db)` line, the link genuinely isn't in `device_links` on that phone (then the fallback plan is carrying the master in the push payload / NSE userInfo). Android was always fine (it taps the Dart-posted local banner whose payload is already the resolved master `personKey`); channels are identity-independent (`server:channel`).

**Every friend gets a hint (10-19).** A friend with no display name AND no avatar used to get NO entry, so the NSE kept the generic "New message" and fetched no text. `PushHintsCache.hintEntry` always writes `master` + a name, falling back to `shortPeerLabel(master)`; Android's banner uses the same label for the resolved master (never the sending device's id). Blocked friends still get no entry. Under App Lock every banner stays the neutral "Hollow / New message" on purpose (C-35), which is not this bug. `test/push_hints_entry_test.dart`.

**iOS hints-cache device aliasing (push_hints_cache.dart, 2026-06-20).** The NSE does a raw `map[sender]` lookup against `hints.json` to show name/avatar, with no resolver. Since a sender can be a device id, `writeNow` keys each friend's hint under the MASTER **and every device id** that resolves to it (`getDeviceLinks()`), so `map[sender]` hits regardless of which device sent — else the banner degrades to a content-free "New message". Avatar file stays one-per-person (master-keyed); alias entries point at it.

## Android nudge-the-live-node path (2026-07-03)

Android keeps the FULL node registered while backgrounded, so `start_fetch_node` refused ("Full node is running") and every backgrounded push degraded to the placeholder. The handler now tries a nudge first, for BOTH wake types:

- DM: `nudge_live_dm_fetch(sender)` (api/network.rs) — resolves masters, computes `dm_room_code`, sends `NodeCommand::JoinRoom` to the LIVE node. Channel wake: `nudge_live_room_join(server)` joins the server room. Ok(false) = no node running → normal fetch-node path.
- The relay replays buffered ciphertext on room join; a doze-killed zombie WS reconnects via the queued command. The live node decrypts + persists + emits; the MAIN isolate posts the real notification through normal routing (mute/prefs/mentions + message-id dedup respected).
- **The wake is silent because a row landed, so every row a live frame makes must be told to the app** (Dec 23, 0.15.3). A photo with no caption sent to a sleeping device travels as its FileHeader alone; the live node filed the row and emitted only `FileCompleted`/`FileHeaderReceived`, so the wake saw the row, stayed quiet, and nobody posted a banner or counted it unread (v0.8.0 to 0.15.2). The FileHeader arm now emits `MessageReceived` for the copy that made the row, after `FileHeaderReceived`; a held row, a refused signature, a blocked sender and a sibling's copy tell nothing. The event's text is the `[file:id]` marker, so `EventStreamNotifier._notifyDm` reads the card and says "Photo", as the fetch's banner does ("File" when the card is not there yet). Harness `photo_alert_*`, `test/dm_photo_announce_test.dart`.
- **Resumable sessions (wave 2):** a backgrounded phone suspends its socket 10 s after leaving the screen and stays closed until told otherwise, so both nudges go through `rejoinThroughLiveNode`, which sends `relay_nudge('push')` FIRST: the session resumes, the relay replays its ring (where a DM to a device in grace lands, not `offline_buffer`), and `RelayTriggers.onRelayConnected` closes the socket again 10 s later. A fetch socket (iOS NSE, an Android fetch node in a dead process) finds a DM to a device in grace only once the relay shows it that session's ring (a relay change requested in wave 2); until then it gets nothing and the banner falls back to name only.
- The handler only CONFIRMS delivery and stays silent on success: 500ms poll up to 10s, and an already-arrived check over the last 60s. A DM (`_waitForLiveDmArrival` in push_notification_service.dart) asks the live node, below; a channel post (`_waitForLiveChannelArrival`) is looked for in SQLCipher (baseline max rowid). Placeholder = timeout fallback only.
- For a DM both the already-arrived check and every poll ask `dm_landed_live_within` (`node/live_dm.rs`, 0.16): when the live node handed Dart a new DM of that friend, the event Dart posts its banner for. Never the message's own time: a large file's DM carries the time its upload began, so a pass over a minute gave a second alert over the real banner. And never a new row in the store: a row a catch-up page landed was never announced (the live copy that follows is a duplicate, which posts nothing), and counting it during the wait left the DM with no alert at all (v0.8.0 to 0.15.2). Rust notes the DM just before the event goes to Dart, so the note is there before the banner. A DM held in the event queue past the 10 s gets the fallback first; its real banner then replaces it (same notification id). The channel check still judges by the post's own time.
