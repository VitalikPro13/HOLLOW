# Area rules: mobile UI, notifications, App Lock

Moved out of CLAUDE.md on 2026-09-29, when the file was split by area. CLAUDE.md sends
every session here BEFORE it touches `lib/src/ui/mobile/`, local notifications, push
taps, UnifiedPush or App Lock. The push PRIVACY rules (the wake block sealed to the
device, device targeting, channel push fan-out, the NSE) stay in CLAUDE.md; wiki
`push_notifications` has the whole pipeline.

## Mobile UI and lifecycle

- Mobile UI lives in `lib/src/ui/mobile/`; `MobileShell` (tabs named by `MobileTab`, never a bare
  index: Chats, Servers, Friends, Settings around the centre +) below 600px on a desktop and
  at every width on Android and iOS (tablets included, `hollow_shell.dart`); the minimised
  call DOCKS in each page's own column (shell, server page, chat), never floats over rows,
  NEVER the `app.dart` builder; selection providers are cleared in `.then()`, NOT
  `dispose()`. `feedback_mobile_ui_patterns`.
- A full-bleed phone route that rotates (the media viewer, the fullscreen share) keeps every
  control inside `MediaQuery.paddingOf`, on all four sides: in landscape the notch sits on a
  LONG edge and the home indicator on the bottom; the picture may run under them, a control
  never does. Facing margins stay even (take the wider side inset for both). Its sheets are
  `showHollowSheet`s at the 640 cap, centred, their content clear of what the sheet still overlaps,
  and its controls 44 pt targets (Dec 11, iPhone 13 mini; wiki `ui_media_viewer` "Phone layout").
- Phone keyboard (Dec 18, `ui/mobile/phone_keyboard.dart`): the keyboard is up only while the
  person types in a field of the page ON TOP. `phoneKeyboardObserver` (root navigator, `app.dart`;
  `pumpHollowMobile` adds it too) runs before every pushed route takes focus: a focused field
  under it is unfocused with the SCOPE disposition, which also clears that page's focus history.
  Without it Flutter restores the field when the route above closes, so the keyboard came back
  after a long-press sheet and rose on the Chats page when a chat opened from the Chats search was
  left. The observer also installs a FocusManager guard: a field that takes focus while its page
  is covered or gone gives it back, and the chat's own fields (`OnTopFocusNode`) refuse such a
  request before the keyboard is ever asked for (the attach picker answering after a sheet
  opened put the keyboard over the sheet). An action that goes on typing (Reply, Edit, an emoji
  picked, the expression sheet closed with no pick) asks for focus itself after the pop. Leaving a
  page needs nothing: Flutter moves focus down on a pop, and a swipe back makes the leaving page
  unfocusable as it starts. `MobileShell` wraps each hidden tab in `ExcludeFocus`: the tab being
  left takes its keyboard with it, and a late request on a hidden tab is refused. Desktops keep
  Flutter's restore (`phoneKeyboardRulesOn` is iOS and Android only). Tests
  `test/widget/mobile_keyboard_test.dart`.
- A drag that brings a page in (`HollowSwipeIn`) lands nothing once its page is no longer
  current: a route pushed mid-drag (the lock cover, a call, a dialog) cancels the finger
  as a RELEASE, and must stay on top. Its preview is a raw entry: `OverlayHosts`.
- The ONE thing meant to sit over every phone route is the connection indicator
  (`mobile_connection_indicator.dart`): a ROOT-overlay entry that `MobileShell` owns (so the
  narrow desktop layout gets it too), registered with `OverlayHosts` so the lock removes it
  before the cover rises and it returns after. Speaks after 1.5 s down ON SCREEN (the count
  restarts on every return from the background), leaves at once, never takes a tap; silent
  before an identity, while a call rings in, and over a `ConnectionIndicatorCover` (DM call
  screen, fullscreen share: their own link state, the call rides peer to peer). A new
  full-screen call surface wraps itself in the cover; any other route needs nothing.
- `windowFocusedProvider` is moved by desktop window events alone and stays true on a phone. What a
  page must read again after the person was in another app listens to `appLifecycleProvider` there
  (`_onReturn` in `notification_settings_section.dart`).
- Mobile lifecycle (`RelayTriggers`, plan 3.8): away (hidden, paused, detached; `inactive` is
  still on screen) = `relay_set_background(true)` at once, `relay_suspend()` 10 s later unless
  `relayRealtimeProvider` (a call, voice channel, meeting, or a call ringing in) holds the
  socket; iOS holds a background task until the suspend returned. `relay_set_background(true)`
  HIDES the phone from everyone's presence (plan decision 6: online only while on screen), so
  while such a session is live it is NOT sent; it goes out once that session ends while still
  away, once per trip (others drop a hidden device from their voice channel on
  `PeerDisconnected`). Back = ONE `relay_set_background(false)`, never also a `foreground` nudge,
  call or not. A session that goes live while the phone is already hidden only nudges `call`
  and stays hidden until the return. A relay back while away (a
  push wake) closes again 10 s later; a session going live while away nudges `call`. No
  battery-exemption prompt, no `REQUEST_IGNORE_BATTERY_OPTIMIZATIONS`, no Wi-Fi lock (guard:
  `test/relay_triggers_native_test.dart`).
- On Android the suspend also waits for an UNSENT POST (`unsentPostHoldsRelayProvider`,
  `KeepAliveController.hasUnsentPost`; S9, Dec 22): a large file's message is signed only after
  its pass, so closing the socket at 10 s left the post on the phone until Hollow was opened
  again, with its file already on the node. It is not a call: the phone was told away and stays
  hidden, and every "on screen" gate in Rust reads that flag (`ws_client::backgrounded`), never
  the socket (`an_away_device_takes_no_mls_turn_until_its_session_is_back_and_read`). Only the
  pass and its post hold it, never the upload after them. Stored = the usual 10 s to leave;
  refused or stopped = closed at once; a wipe leaves it to the look every 15 s (its receipt
  must get out). Never on an iPhone,
  whose app freezes: a large file left there before it is prepared goes out when Hollow opens
  again, and is lost if Hollow is closed first (the card does not say so yet).
- Anything that must act while the phone is AWAY listens to SOURCE providers (Notifier
  state, a `ValueNotifier`), never a derived `Provider` that watches others: under the
  app's `ProviderScope` a derived provider recomputes only on a frame, and a phone behind
  the screen draws none. `relayRealtimeProvider` is a `Notifier` that listens to its
  inputs for that reason (a call ended behind the screen never told the relay the phone
  was away, so it stayed online until it came back, Dec 11); the link keep-alive listens
  to `deviceLinkSyncProvider` itself. Prove such wiring under `UncontrolledProviderScope`
  with the lifecycle paused (`relay_triggers_test.dart` "behind the screen, with no
  frames"): a bare `ProviderContainer` flushes on a timer and hides the bug.
- "Is the person looking" for anything that must stop behind the screen = `phoneAwayProvider` (a `Notifier`
  that listens): away from `hidden` until `resumed`, so neither a system prompt nor the way back through
  `inactive` moves it. Our camera follows it in calls, rooms, meetings and Settings (R-ME-30).
- A relay switch never ends an iOS app (no sanctioned quit: `SystemNavigator.pop` does nothing
  there, `exit` reads as a crash): `switchRelay` saves the relay for the next launch
  (`relay_domain_next`, `pendingRelayProvider`), this process stays on its relay, calls stay
  up, and the copy says, before the press too, that it takes effect once Hollow is closed from
  the app switcher. Every switch (Android and desktop too) writes ONLY `relay_domain_next`; the
  launch moves it to `relay_domain`, which the push fetch reads, so the NSE never dials a relay
  the app is not on. Saving the running relay takes a switch back and drops the invite it
  parked; the access-key prompt takes back only a switch it made itself. Any new relay-change surface goes through
  `switchRelay` and handles its `false`. Android ENDS the process (`relaunchApp`), never only
  `SystemNavigator.pop()`: a finished activity kept the process and a node bound to the old
  relay, and the reopened app failed with "Node is already running" (since Nov 25 the last
  activity's destroy ends the process anyway, `EngineExit`; the explicit exit stays). Guard:
  `test/widget/relay_switch_close_test.dart`.
- A push wake on Android with the node alive goes through `rejoinThroughLiveNode`: a `push`
  nudge brings the suspended session back BEFORE the live node rejoins, or the rejoin waits in
  the queue until the app returns.
- A phone presenting a device link (`linkPresentingProvider`: showing or renewing a code,
  asking to confirm, sending) holds the relay like a call (`relayRealtimeProvider`; hidden, it
  never hears the joiner arrive) and on Android runs `LinkKeepAliveService`, a `shortService`
  foreground service (not exported, both `onTimeout` overloads stop it), so Android keeps its
  network while the code is typed on the other device. Each phase must end on its own: the
  code's 300 s countdown, `dialogGone()` for a code waiting for the relay, `kLinkSendingTimeout`
  (10 min) for a send never confirmed. Guards: `test/link_keep_alive_test.dart`,
  `test/device_link_wait_test.dart`, `test/widget/device_link_dialog_close_test.dart`.
- App Lock (mobile): the PIN via the Rust Argon2id flow; the biometric secret in
  flutter_secure_storage after `local_auth` (3.x named params); the lock-type marker is
  readable BEFORE identity unlock; MainActivity MUST extend `FlutterFragmentActivity`.
  `project_app_lock_pin_biometric`.
- App Lock entries are PER PROFILE (`<key>.<app_lock.id>`, never a path hash: an iOS
  container moves); a stored secret (launch, biometric) unlocks via
  `unlock_identity_with_stored_secret`, never `unlock_identity` (that one is paced and a
  relaunch would reset the count). The wrap is tied to the phone's hardware key
  (`HollowHwKey.kt` registered in `MainActivity`, the enclave in `AppDelegate.swift`);
  the key must never need user auth or biometry. Keys of gone profiles (a wipe in the
  push fetch or the NSE, no oracle there) go at the next lock or unlock
  (`hw_key::sweep_orphans`, phones only, never the live id or any `<root>-old-*` folder's, nothing when one cannot be read). A stored secret (launch, biometric) never fires a duress code: a match opens nothing (`Duress::Inert`). `hardware_key_missing` (the keystore
  says the key is gone) leads to the recovery phrase; `hardware_key_busy` (an op failed
  or the keystore could not say) to `HardwareKeyBusyDialog`, Try again first, and a
  stored secret (launch, biometric) is dropped ONLY on `isWrongSecret`. Wiki
  `security_write_gates` §43.
- iOS keychain groups (HOL-SEC-187): App Lock entries and the enclave key live in the
  keys app group `$(HOLLOW_APP_GROUP).keys` (Runner only, never an extension); every
  keychain call names its group (Dart via `hollow/keychain_groups`, Swift via Info.plist
  `HollowKeysGroup`/`HollowAppIdGroup`); an unnamed query matches EVERY group. Moves copy,
  read back, then delete. Wiki `security_write_gates` §43b.
- App Lock (moved from CLAUDE.md, 0.14): the cover route + `appLockedProvider`; the unlock
  secret lives in the OS keystore (`hollow_app_lock_launch_secret`) and the cover is the
  ONLY prompt; "Ask before Hollow starts" is an advanced opt-in (duress local-only).
  Locked: no cards or toasts, EVERY raw OverlayEntry host registers with `OverlayHosts`,
  NOTHING routes above the cover. Wiki `security_write_gates` §13.
- An App Lock entry that changes keychain class (macOS, and iOS builds without the keys
  group) is first COPIED under a staged name and read back; only then is the old one
  replaced. Every start finishes a staged copy and deletes it only once an entry reads
  back, every delete takes the staged copy first, and a clear waits for a migration under
  way (5da98071, `app_lock_keychain_groups_test`).
- An 18+ server a phone hides (age gate, Apple 1.2) is hidden on EVERY surface: every
  widget that opens, names, counts or notifies for a server outside the server list reads
  `serverAgeHiddenProvider`; a push isolate uses `server_age_hidden` (fails closed on a
  phone); banners name no hidden server, nor does the Android voice room notification (title
  and server picture, blanked for good if the server is hidden mid-room). Wiki `security_write_gates` §68, §71.

- Storage node uploads (S7, D15, A-S7-9): on Android a node-only upload (a DM file over 34 MB
  that reaches its friend only through our node) or a large pass holds the process through
  `StorageKeepAlive.kt` (channel `hollow/storage_keep_alive`, registered only from
  `MainActivity.configureFlutterEngine`): a user-initiated data transfer job on API 34+
  (`StorageKeepAliveJob`, `RUN_USER_INITIATED_JOBS`, any network so mobile data too, sized by
  `setEstimatedNetworkBytes` with the hold's bytes still to send, and reporting
  `updateTransferredNetworkBytes`/`updateEstimatedNetworkBytes` as it runs, since the system may
  size the job's run time by the expected transfer) and a `dataSync` foreground service below
  (`StorageKeepAliveService`). An ask refused in the background (every user-initiated job, any
  service on 12+) is asked again only on the next start, when the activity resumes, or on a
  progress update while Hollow is on screen (a cold start can be refused while still coming up),
  never per update from the background; a stop ends the service from outside only once it called `startForeground`
  (else Android kills the app), one still starting ends itself. The rules live in
  `StorageKeepAliveRules.kt`. Dart: `KeepAliveController` (fed by `FilePlacement`/`LargePass`
  events) drives `AndroidKeepAlive` (`storage_keep_alive.dart`), put in place by
  `storageKeepAliveProvider`, which `relayTriggersProvider` watches; the notification "Copying to
  your storage node" ("Preparing to send" while a large send's own pass runs, before any byte goes
  to the node), "{file}, {percent}%" follows the OLDEST running upload (never flips between
  two); while `osContentAllowedProvider` says no (App Lock, unknown protection) its title is a
  plain "Hollow" and it shows the percent only (HOL-SEC-155); the lock screen never shows the
  name. Ends: the last upload's end; per-key ends are NOT trusted alone (a lost one held the
  process for its life): Rust sends every end with a bounded wait (`blob_place` `emit_end`, an
  upload the app was told of always ends with a terminal state, `dropped` when a hide, kill or
  prune took its row) and Dart checks its holds against Rust's queue (`storage_node_placements`)
  on new keys, ends, progress at most every 5 s and a 60 s timer, and lets go of any key silent
  for 10 minutes. The hold NEVER lets go between two steps of a send, since Android refuses a new
  one from the background and the app then freezes: a finished pass keeps it until its file is
  stored (`onFileStored`, on `FileCompleted`) and Rust has it queued, the file then keeps it
  however late its upload starts, and an upload that ends passes it on to a file known to be
  queued. A refused send (`onLargeSendFailed`), a node that puts the upload off (`waiting`), the
  person's stop and the wipe let go at once; a pass nothing follows after 15 s. The wipe (`clearLocalSecretsAfterDestroy` calls `stopAll()` first, no network
  wait) LATCHES: Dart's controller and Kotlin's `wipe` refuse every later start in the process,
  so a queued upload event never re-holds or names a file after a duress code or a remote
  destroy. Disposal of the providers uses `release()` (no latch). A Task Manager stop is told to
  Dart (`stoppedByUser`): the uploads it held stay off, a new one holds. The engine going ends
  it too (`onEngineWillDestroy` cancels the job; EngineExit then ends the process); a job the
  system restarts in a fresh process finds nothing held and ends. Without the notification
  permission (33+) the job or service still runs and shows only in the Task Manager. Android
  ships as a direct APK for now; IF Hollow is ever distributed on Google Play, the `dataSync`
  type needs the Console's foreground service declaration (video of a person starting the
  transfer); no form exists for user-initiated jobs, their use is held to the policy
  (user-initiated network transfers only). Small files and own-only copies get none; iOS and
  desktops hold nothing (`NoKeepAlive`): iOS uploads only while Hollow is open plus the OS grace
  (a background URLSession cannot stream the re-seal source), and the card says keep Hollow
  open. Guards: `test/storage_keep_alive_test.dart`, `test/keep_alive_controller_test.dart`,
  `StorageKeepAliveRulesTest`, `blob_place_tests` `e16ka_*`.

## Notifications

- The relay buffers offline DMs in RAM and replays them on the DM-room join (moved from
  CLAUDE.md, 0.14). The push fetch (iOS NSE, a cold Android process) dials the relay this
  install uses and refuses when it cannot read that choice (HOL-SEC-204): a push process
  never heard `set_relay_url`, so it passes "" and `fetch::fetch_relay_domain` reads the
  install's relay; never hardcode the official relay there.
- A wake for an 18+ server the phone hides, or one it cannot read yet, names nothing; a
  computer's `mute_siblings` marks keep a sleeping phone from waking at all (5965e6b9).
- Local notifications (distinct from FCM): ONE surface per message; a desktop toast when
  hidden/unfocused, the in-app card only when visible AND focused; mobile foreground =
  `MobileInChatBanner` only. macOS toasts = `MacOSFlutterLocalNotificationsPlugin`
  (NEVER `local_notifier`, dead on macOS 26), Linux = `LinuxNotifier` (D-Bus `Notify` with
  the artifact's `desktop-entry` hint; wiki `providers_event_settings`).
  `project_local_notifications_desktop_mobile`.
- Every FCM/APNs wake goes through `openFirebaseWake` (Rust `open_push_wake`) before
  anything reads it, the tap router included; the NSE through `hollow_push_open_wake`.
  Never read `message.data[...]` directly: a phone with a key set drops what is not
  sealed to it, stale (`ts` past 24 h) or already opened by that reader (AR-26). The
  tap router passes `tap: true` (routes only, never spends the blob). Guard:
  `test/push_wake_seal_test.dart`.
- iOS banners of a sealed wake group and replace ON THE PHONE (no
  `apns-collapse-id`): NSE thread = person (hints `master`) or `server:channel`,
  matching Dart's `iosDmThreads`/`iosChannelThread`; a new thread key must change
  both sides and the AppDelegate `removeDeliveredInThreads` call. A new banner leaves an older
  one of its thread that tells something no newer one does (`BannerThread`, `banner_told`).
- A userInfo key the extension writes and the app or the next banner trusts goes into
  `ChannelBanner.withoutOwnKeys`, which runs before ANY delivery: a push's userInfo is
  whatever its writer chose. Peer text and names enter a banner only through `BannerText.line`;
  a channel name inside the subtitle's sentence only through `BannerText.word` (one word, no
  `#` or `,`), or a name can read as a mention.
- A channel hidden as NSFW is judged ONLY by Rust's `age_gate::channel_hidden` (§111); a
  notifier reads its result and never writes "nothing" into the stored `notif:` levels for
  it, or `_syncPushPrefsToRelay` tells the relay which channel is NSFW.
- Push tap -> chat: all 3 entry points (onMessageOpenedApp / getInitialMessage /
  local-notif payload + launch); `plugin.show()` MUST set `payload: sender`; cold-start
  taps are buffered. `feedback_push_tap_navigation`.
- Android push provider = the USER's choice (#75): ONE relay token per device, so a
  UnifiedPush endpoint REPLACES the FCM one and FCM re-registration no-ops while it is
  active; the sidecar = Web Push to PUBLIC https only; a killed app = `main()`
  `--unifiedpush-bg`. `project_unifiedpush_android`.
- Firebase is asked for ONLY through `fcmLink` (`lib/src/core/push/fcm_link.dart`, the one file
  that imports it; a new call goes into `FcmLink` and BOTH twins). The F-Droid build has no
  Google: everything that offers or falls back to Google asks `UnifiedPushController.googlePush`
  first, and copy about push must stay true with it false. Guard
  `test/fdroid_variant_guard_test.dart`.
- `_firebaseBackgroundHandler` never moves out of `push_notification_service.dart` and never
  changes its name: Firebase keeps both on the phone and calls them after an app update until the
  app is opened once; a miss there loses every push in between. Guard `test/push_wake_seal_test.dart`.
- The pick STICKS (AR-33, 0.12.1): `push_unifiedpush_distributor` is changed only by `use()` /
  `useFirebase()`, never by a failure; "Fall back to Google" (`push_firebase_fallback`, default
  on) lets Google cover only WHILE the pick is broken or waits for its tap, off = no Google token at
  the relay. The
  controller heals itself (start, resume `_recheck`, `RelayTriggers.networkChanges`, backoff)
  and shows a Home Needs Attention item after 20 s; `UnregisterPushToken` also clears the
  node's held token, else a fresh session re-sends it.
- A UnifiedPush service is registered only right after its link activity, from a tap (`use()`,
  `connectPick()`): registered from the background ntfy answers but never listens. Any other new
  registration sets `push_unifiedpush_waits`, and no text or step may call such a pick working. While it
  waits Google keeps the relay's token where the fallback allows and Firebase has one; the endpoint is
  held back. Only `_tellRelay()` decides which token goes. `use()`, `useFirebase()`, a start and a
  retry look at `_turn` before each connector call that changes something: a later decision or a wipe
  ends the earlier one. Wiki
  `push_notifications` "A pick is put on screen BEFORE it is registered".
- A wake with nothing new behind it never alerts, and anything new or unreadable still
  does: the push fetch drops a message the phone already holds (`FetchedDm.held`) and
  marks what it could not read (`FetchedDm.unread`); only an empty answer means nothing
  new (`fetch::banner_answer`). A channel post it read before is known by its exact
  ciphertext (`channel_posts_read`), never by MLS saying the key is used up
  (`Decrypted::Replay`: a damaged or forged frame uses keys up too). Android then posts
  nothing, DM and channel alike (a null fetch result is a failure, an empty one is not); so does the iOS NSE in
  production (filtering entitlement, `showNothing`; also for a wake Rust REFUSES or
  a server Rust KNOWS is hidden), never for what it could not READ (no App Group or
  no identity in it, `WAKE_UNREADABLE` incl. a stale wake of ours, `SERVER_UNKNOWN`, a
  NULL fetch: an iPhone before its first unlock
  reads nothing and must still alert; a store read error is an `Err`, never `[]`),
  while a build without it (Hollow Dev) files one QUIET
  (passive, silent) neutral entry per conversation, as it does while the app is resumed on screen
  (heartbeat every 5 s only while resumed, trusted 10 s, `IosPushHeartbeat`). A quiet
  entry goes through the plain handler and replaces only an earlier quiet entry. The
  relay holds a wake asked for inside the debounce to its end (`wake_pace.h`). Wiki
  `push_notifications` "Quiet entries".
- Every direct the relay parks wakes a phone (under App Lock a loud banner), so send none a
  sleeping phone does not need. A live-only frame that must reach a device that may be away
  goes QUIET (`SendDirect { quiet: true }`, 0x0B only to a relay that says `quiet_direct`):
  delivered if the device is up, never parked, never a wake. Decide it where the message is
  typed (`olm_lane::deliver` for `NoSession::Reach` carries); never for anything the phone
  must act on (call signals, messages). Wiki `push_notifications`, gate row "A quiet direct".
- A fetch socket is told NOTHING about the room it joins: no relay version sends it
  `members`. Never wait for a join answer by JSON; the push fetch's answer is the Pong to
  the Ping it sends right behind the join (`fetch::JoinAnswer`), which the relay writes
  after everything the join replayed. A test that feeds a fetch a `members` frame tests a
  relay that does not exist (review R2-1).
- App Lock on: every notification (desktop toast, phone banner live or push, iOS NSE) is
  ONE neutral "Hollow / New message" with no avatar and no reply action; replies are
  refused while locked, earlier toasts withdrawn when the lock rises; the iOS hints hold
  only the `~locked` marker. Protection state unknown counts as on. HOL-SEC-155.
- A `hollow://` link arriving while locked is buffered and replayed after unlock.
- System sheets sit above the cover too. A phone locks as it comes BACK on screen, after
  anything that ended in the background, so code that waited asks for the lock only once the app
  is `resumed` (`_coveredByLock`, attachment_export.dart). Android's picker answers before that
  `resumed`: the writing then waits for the unlock (`untilUnlocked`), because choosing a folder
  easily outlasts the 15 s relock span. iOS closes an open Save sheet when the lock rises; the
  Photos access prompt cannot be closed, so a Save asks it before decrypting anything and asks
  the lock again after its answer, after a picture's conversion and after a Photos refusal. A
  desktop's native dialog cannot be closed: it stays up, and its answer waits for the unlock.
- A banner's avatar (large icon, push or live) is ONLY `getPushProfile`'s (the iOS push
  hints: `getNotificationAvatar`): a PNG Rust drew from the checked still. A name-only read
  or a hidden banner passes `withAvatar: false` (no decode). "Not drawn yet"
  (`avatarPending`/`pending`) is never kept as "no picture": the live cache skips it, the
  iOS hints keep their last `<master>.png` and rewrite on a backoff; only None removes it. Never hand `getAvatar` or any peer bytes to
  `ByteArrayAndroidBitmap`/a Person icon/BigPicture (BitmapFactory would parse them);
  guard `test/image_file_decode_guard_test.dart`, wiki `push_notifications`. The live app caches
  that PNG per person (`SystemNotificationNotifier._avatarFor`) until `ProfileUpdated`
  (`forgetAvatar`); a miss is asked again after 30 s (`notification_avatar_cache_test`).
  iOS DM banners Dart posts carry it as an attachment: a fresh PNG copy per banner
  (iOS moves the file), only bytes with the PNG signature, a refused attachment
  re-posts the banner without it, the identity re-checked after the write and
  after the post, leftovers past 5 min swept at each write and each launch, the
  wipe deletes copies still waiting (`ios_banner_picture_test`). Plugin quirk
  (flutter_local_notifications 19.5.0, `FlutterLocalNotificationsPlugin.m`
  `buildStandardNotificationContent` + `show`): an attachment it cannot create
  answers the error AND then still posts nil content, a second reply; so check
  the file exists right before `show` and never hand it a path that may be gone.
- A wipe deletes the push token LOCALLY (FCM `deleteToken`, APNs unregister, UnifiedPush
  unregister) and at the relay, fire-and-forget; with no identity the wake handlers and the
  NSE show and write nothing. HOL-SEC-156.
- iOS: the App Group data, push hints and caches are excluded from device backups at every
  start; keychain items use this-device-only classes. HOL-SEC-158.
- Push prefs to the relay carry only non-default entries (`pushPrefsForRelay`). HOL-SEC-160.
- An Android resource named only from Dart (`@drawable/ic_stat_hollow`) is STRIPPED from
  release APKs unless `res/raw/keep.xml` lists it; a missing notification icon fails EVERY
  local banner with `invalid_icon` (#96). Guard: `test/android_resource_keep_test.dart`;
  proof: `aapt2 dump resources <apk>`.
- An iOS push never boots the app: a launch behind the screen waits in `main()` at
  `IosLaunchGate.waitUntilOnScreen()` until the app is shown (no Rust, no database, no
  node), and the Firebase wake on iOS reads and posts nothing; the NSE shows and stores
  every push. A boot there joined the relay as an on-screen session, posted a second
  banner and was frozen holding the App Group database lock (0xdead10cc). Nothing new
  may run before that gate; guards `test/ios_launch_gate_test.dart`,
  `test/ios_push_wake_banner_test.dart`, wiki `push_notifications`. The sidecar sends no
  `content-available`, so iOS has no reason to launch or wake the app for a push.
- iOS banner taps are kept natively (`ForegroundBannerPresenter`) and taken over
  `hollow/launch` `takeTaps` at push init, every resume, and whenever the app says
  `tapsWaiting` (with scenes iOS reports a tap AFTER the scene is active, past the
  resume ask); routed with firebase's own once per FCM message id: firebase's one-slot
  buffer loses a tap a foreground push displaces while the app is held or booting, and
  the launching push's tap entirely. A banner the app posted itself (the live node's
  banner while away, which replaces the extension's) reaches nobody else, since nothing
  forwards a response to flutter_local_notifications: its tap is kept as `local` + its
  payload and routed by that payload (before Dec 11 such taps opened nothing). "Own banner"
  is the request's trigger (not a `UNPushNotificationTrigger`) plus NotificationId, NEVER
  userInfo alone: a push writes any userInfo keys it likes, so a push's own `local`/`payload`
  keys are dropped natively and Dart routes by payload only a tap of exactly those two keys. The
  `onTap` closure holds the launch channel STRONGLY (a weak capture is nil once setup
  returns). Guards `test/ios_held_tap_test.dart`, `test/fcm_link_test.dart`.
- iOS runs on the UIScene lifecycle (Dec 11; an app built with the iOS 27 SDK and no
  scene manifest ends at launch, memory `project_ios_uiscene_migration`). AppDelegate
  OWNS the one `FlutterEngine` (`flutterEngine`, headless allowed): didFinishLaunching
  sets `ForegroundBannerPresenter` as the notification center delegate, runs the engine,
  registers the plugins on it, then every app channel (`registerChannels`), all in one
  turn, so `hollow/launch` answers main()'s first ask. `SceneDelegate` (a
  `FlutterSceneDelegate`, no storyboard) puts AppDelegate's ONE `flutterController` into each
  scene's window before `super` connects, and on disconnect only takes it out of the window
  (`rootViewController = nil`): a scene iOS reconnects never starts a second engine or main(),
  and Dart keeps its orientation and overlay settings and never sees the `detached` a
  dealloc sends (the framework turns it into an off-screen `resumed` that spends App Lock's
  relock; `test/ios_scene_reconnect_lifecycle_test.dart`). AppDelegate's plugin lookups
  (`registrar(forPlugin:)`, `hasPlugin`, `valuePublished`) go to the engine: Flutter's own
  answer starts a hidden launch engine, a second ungated main(), so never
  `register(with: self)`. Three traps: `AppDelegate.window` is nil
  (anything native that needs a window takes the scene's); plugins must NOT move to
  `FlutterImplicitEngineDelegate` (it registers at scene connect, after
  `UIApplicationDidFinishLaunchingNotification`, where firebase_messaging 15 swizzles
  and registers for APNs: no token, no push); hollow:// links arrive through the scene
  (app_links 7.2.2's scene delegate), not `application:openURL`, and
  `FlutterDeepLinkingEnabled` is false (else the scene pushes each link as a route).
  AppDelegate sets `AppLinks.shared.defaultUrlHandling = .availability` before plugins
  register: an unclaimed scene link also goes through Flutter's fallback to app_links'
  app-delegate openURL and reached Dart twice (two join dialogs). DeepLinkService also
  drops the same OS link repeated within 1 s (`_osRepeat`; replays pass `replay: true`). The switcher cover
  rises in `sceneWillResignActive` and again in `sceneDidEnterBackground` (a scene a
  permission sheet held inactive from launch never resigns); a disconnect takes it down, and
  a cover in another window counts as none. A missing channel boots ungated and logs
  `[HOLLOW-LAUNCH] gate channel missing, booting`: treat that line as a bug. Guard
  `test/ios_uiscene_guard_test.dart`.
- iOS foreground presentation = `ForegroundBannerPresenter` (AppDelegate), set before the
  engine runs in didFinishLaunching so firebase_messaging adopts it as its forward target: pushes stay silent, banners
  Hollow posts itself show by their flags. With no delegate, firebase shows nothing (#96).
