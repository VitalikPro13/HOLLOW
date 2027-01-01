# Area rules: desktop platforms, Android build, packaging

Moved out of CLAUDE.md on 2026-09-29, when the file was split by area. CLAUDE.md sends
every session here BEFORE it touches a platform runner (`windows/`, `linux/`, `macos/`,
`android/`), the flatpak, the updater, process lifecycle (restart, single instance) or
the rendering backend. Linux call and audio rules are in `rules_media_calls.md`; the
release pipeline is the `release` skill.

## Process lifecycle (all desktops)

- Self-restart ONLY via `relaunchApp()` (a Rust waiter; anything Dart spawns dies before
  Flutter is up). `project_profile_switcher_issue47`.
- The single-instance guard = `SingleInstanceLock` (a KERNEL file lock, never a bare pid
  file): in a flatpak EVERY launch is pid 2, so a stale pid file = a silent exit (#69).
  `feedback_flatpak_pid_namespace_instance_lock`.
- Relay triggers (resumable sessions): native code ONLY forwards `network` / `wake` on the
  `hollow/relay_triggers` channel; `lib/src/core/services/relay_triggers.dart` decides
  (coalescing, focus gap, phones in the background drop `network`) and calls `relay_nudge`.
  A new listener keeps that split; `test/relay_triggers_native_test.dart` pins the channel
  name in every runner, the two Swift copies identical and the build entries.
  `RESUMABLE_SESSIONS_PLAN.md` 3.7, 9.6.

## iOS on the real iPhone

- The iPhone 13 mini on the Mac mini's USB carries Vitalik's REAL TestFlight Hollow
  (`com.anonlisten.hollow`, his identity and data). Only the dev variant goes on it
  (`flutter run --flavor dev`, `com.anonlisten.hollow.dev`, own team, App Group and keychain
  group); never install, build to, launch or remove a `com.anonlisten.hollow` build there.
  Before a first install, read the ids from the built `.app` and both `.appex`
  (Info.plist + `codesign -d --entitlements`). Every iOS id comes from
  `ios/Flutter/Variant-{prod,dev}.xcconfig`; a new id goes there, never as a literal.
  BUILDING.md "iOS dev variant", `feedback_pixel8_debug_flutter_run_only`.

## Process secrets and stacks (0.14)

- Every process entry (app init, node start, push fetch, the iOS extension, the forwarder)
  calls `crash_dumps::keep_secrets_out` (RLIMIT_CORE 0 on Unix, heap out of Windows Error
  Reporting dumps). Never `PR_SET_DUMPABLE=0` on Linux: xdg-desktop-portal and PipeWire
  identify a flatpak client through /proc/PID/root, and the flatpak loses them (HOL-SEC-200).
- Beside it, `open_files::raise_soft_limit` lifts the open-file SOFT limit to min(hard,
  kern.maxfilesperproc on Apple, 8192), never lowering it. launchd starts processes at 256
  (the macOS app reached Rust init at 2560 on the mini, raised by something before it); with
  25 network interfaces three WebRTC connections at boot hit EMFILE on the mini (Nov 23), and
  every later open failed. Windows has no such limit for handles and sockets (no-op);
  Android starts at 32768 (no-op). A new process entry calls both; a source test pairs them.
  The authoring HTTP runtime (`get_http_runtime`) returns an error instead of panicking when
  it cannot start, and a failed start is retried on the next call.
- Windows debug builds: tokio workers have a 2048 KiB stack and a debug poll frame keeps
  every future built in it (`Box::pin(f(..))` still builds `f` in the caller). A new swarm
  loop or request arm builds its future in a short non-async helper returning `BoxedStep`,
  runs store calls via `off_worker_stack`, and gets a Windows debug harness run on the PC;
  `0xc00000fd` = stack, not logic (74dae4d6, wiki `rust_swarm_event_loop`).

## Rendering

- Windows + Linux run SKIA, not Impeller (`ImpellerSwitch::Disabled` /
  `fl_dart_project_set_enable_impeller`); `HollowShaderWarmUp` is gated to the same two,
  move both together. TEMPORARY. `project_desktop_skia_revert`.

## Windows

- Annotation mode: `window_manager` maximize/unmaximize only, never raw Win32 or
  `setFullScreen`. `feedback_annotation_window_management`.
- Wake = `WM_POWERBROADCAST` with `PBT_APMRESUMEAUTOMATIC` only (the user-input resume that
  follows would nudge twice). `NotifyIpInterfaceChange` fires without a real change (at start,
  under heavy build load; VirtualBox and Tailscale adapters), so the runner keeps at most ONE
  queued network message; each extra costs one heartbeat at most.
- `flutter_local_notifications_windows` is a VENDORED fork (`packages/`, `dependency_overrides`): every FFI
  entry point catches everything, because a WinRT throw (WPN_E_PLATFORM_UNAVAILABLE when the notification
  platform is down, or in an ssh logon session) crosses the Dart FFI boundary and terminates the app.
  `test/windows_toast_plugin_guard_test.dart` guards it; an upstream bump must re-apply the catches.
- `audioplayers_windows` is vendored the same way (`packages/audioplayers_windows`, 4.3.0): both
  method-channel handlers catch everything (a C++ throw through the embedder's C callback ends the
  process), and `RunSyncInMTA` rethrows a work item's failure on the caller, because the throw
  skipped `SetEvent` and left the platform thread waiting forever (a frozen window when Media
  Foundation fails). A sound loads on a detached thread that SHARES its player, `Dispose` ends the
  engine's callbacks first (never with `m_lock` held), and every HRESULT before `SetMediaSource`
  is checked (HOL-SEC-348/349); prove a change by hand on Windows with
  `integration_test/windows_audio_dispose_test.dart`. `local_auth_windows` awaits Windows Hello outside any try in a
  `fire_and_forget` coroutine (a WinRT failure = terminate), so App Lock calls it on phones only;
  a desktop biometric feature must fork it first. Both guarded by
  `test/windows_audio_plugin_guard_test.dart`.
- `std::time::Instant` counts from boot (Windows, macOS, Linux): `now.checked_sub(d)` fails on a
  machine up for less than `d`, and no instant that far back exists. A mark meaning "due now"
  is `node::types::Since::LongAgo` (elapsed = `Duration::MAX`), never an instant in the past;
  `earlier_by` (as far back as the clock reaches) only where a later start is harmless, e.g.
  test agers (wiki `rust_test_harness`, t15, t18). Tests pretend a fresh boot with
  `types::booted_moments_ago`.
- Known, not fixed: the vendored `setSourceUrl`/`setSourceBytes` threads hold a raw `AudioPlayer*`,
  so a dispose landing mid-set is a use-after-free (mostly unreachable: `SoundService` awaits play).

## Linux

- Updates branch on ONE detector `linux_install_kind()`: tarball = `update.sh` dir swap
  (`tar`, NEVER the `zip` crate), flatpak = the hash-verified bundle installed on the
  HOST via `flatpak-spawn`, and EVERY relaunch host-side (anything inside the sandbox dies
  with the app). `project_linux_auto_update`.
- Window close = minimize to the taskbar, never the tray; a 2nd close when minimized =
  quit. wlroots has NO minimize: poll, arm a 2nd-press quit, never on `isMinimized()`
  false alone. `project_linux_window_fix`.
- Window transparency: set the RGBA visual at window CREATION in `my_application.cc`
  (before realize, guarded on `is_composited`) + FlView bg `#00000000`; an X11 visual
  can't swap at runtime. `feedback_linux_window_transparency_annotate`.
- Flatpak: `flatpak/` + `build-flatpak.sh`; requires `--socket=x11` (NOT
  `fallback-x11`), `--socket=session-bus` + `--own-name` (else it never launches, #59),
  and a bundled libsecret. `feedback_flatpak_libsecret_and_vm_no_gui`.
- Desktop ids: the tarball is `com.anonlisten.hollow` (CMake APPLICATION_ID, its `.desktop`,
  the GApplication id, the prgname = WM_CLASS instance), the flatpak `com.anonlisten.Hollow`
  (app id, exported `.desktop` and icon); both `.desktop` files carry
  `StartupWMClass=com.anonlisten.hollow`. Toasts name the running one (`FLATPAK_ID`), and the
  WM_CLASS class is `Hollow` (what GNOME shows for a window it cannot match). Renaming any of
  these breaks dock grouping or the notification header silently; `test/linux_notifier_test.dart`
  pins them.
- `desktop_drop` is VENDORED (`packages/desktop_drop`, 0.8.4): the Linux plugin resolves a
  FileTransfer portal key BEFORE the drop finishes (async `RetrieveFiles`, finish from the reply,
  `text/uri-list`/STRING fallback); never `GTK_DEST_DEFAULT_ALL`/`_DROP` and never a Dart-side lookup
  after the drop: KDE stops its transfer when the drop ends (#169). ONE pending drop: every pending
  exit goes through `finish_pending`, newer drags are refused while it waits. An upstream bump re-applies it;
  `test/desktop_drop_linux_guard_test.dart`. Moving the package also moved its Android Kotlin, so
  `hollowKotlinFullBuild` was bumped (Android build section).
- Wake inside the flatpak needs `--system-talk-name=org.freedesktop.login1` (logind's
  `PrepareForSleep(false)`), accepted only from the bus owner of `org.freedesktop.login1`.
  Network change = `GNetworkMonitor` (sees a new default route while NetworkManager still
  says connected, works without NM, goes through the portal), not NM `StateChanged`.

## Apple builds: Swift Package Manager only (Dec 2026)

- CocoaPods trunk is read-only since Dec 2, 2026. Flutter falls back to CocoaPods for the
  WHOLE app when one plugin lacks `<ios|macos|darwin>/<name>/Package.swift`, so every Apple
  plugin must ship one: a podspec-only plugin gets a version that has it, or a vendored copy
  under `packages/` with one (or with its Apple entries removed). The build log's "do not
  support Swift Package Manager" block must stay empty, and there is no Podfile: a pod
  plugin would make Flutter write one back.
- hollow_core is NOT a plugin on Apple (`rust_builder/pubspec.yaml` lists android, linux,
  windows only): it is the `hollow_core` framework target in both `Runner.xcodeproj`s. Its
  first phase runs `rust_builder/cargokit/build_xcode.sh` (deletes the old
  `libhollow_core.a`, runs cargokit, fails without a new one), then the framework
  force-loads it. A SwiftPM binary target cannot do this: a missing local xcframework fails
  package resolution, which runs before any build phase or scheme pre-action, so it would
  link whatever xcframework sat there. Runner links + embeds it (Dart opens
  `hollow_core.framework/hollow_core`), the iOS NSE links it without embedding. Bundle path
  and install name are what the pod had, so the load gate, seal, rustc check and fleet paths
  read the same file. Long term: frb 2.13's native-assets backend (cargokit is retired
  upstream), once the NSE can take a framework the Flutter assemble phase builds.
- super_clipboard 0.9.1's native halves (`packages/super_native_extensions`,
  `packages/irondash_engine_context`) are vendored with their ios/macos entries removed; iOS
  and macOS paste and "Copy image" use `packages/hollow_apple_clipboard` (Swift package,
  pasteboard only). Past the file send limit only the size crosses to Dart: iOS reads through
  the item providers and checks the file's size before loading it, and a native encode checks
  the pixel count (`kMaxPastePixels`) before it draws or encodes (a HEIC from its header); macOS can only learn the size of an
  item once NSPasteboard has handed it over whole. Nothing on Apple may touch
  `SystemClipboard` (`usesAppleClipboard`). Paste rules: rules_ui_flutter "Composer paste".
  Their crates' locks are scanned by their own osv-scanner step (`osv-scanner-vendored.toml`,
  accepted advisories listed so a NEW one fails CI). super_native_extensions' lock is newer than
  upstream's release (Dec 26 2026, five advisories gone; glib's fix is an API break for its gtk 0.17 code), so it
  must be COMPILED: a build machine without rustup would look for a precompiled binary that does
  not exist for our lock.
- Swift packages resolve ONLY from the committed `Runner.xcworkspace/xcshareddata/swiftpm/
  Package.resolved` (both apps): plugin manifests name ranges and branches (firebase-ios-sdk
  `from:`, file_picker's DK* packages at a branch). Release builds run
  `scripts/apple_spm_resolve.sh` (`-onlyUsePackageVersionsFromResolvedFile`) and
  `release-apple.yml` diffs both files. A plugin bump that moves them = re-resolve + commit
  (BUILDING.md "Swift packages"). Guard `test/apple_spm_guard_test.dart`; requirements
  R-DI-09b. Every `#include? ...Pods...` in a committed xcconfig goes with the Podfile (an old
  checkout's gitignored `Pods/` would otherwise still be linked).

## macOS release signing

- The shipped app loads code only from its own bundle and the OS (HOL-SEC-187): the release
  script runs `scripts/macos_load_gate.sh strip` + `check` BEFORE signing (prebuilt pods
  such as mdk carry `/opt/homebrew/lib`, `/usr/local/lib` and CI-home rpaths beside weak
  loads we never ship), the build stage gates a copy the same way, and `signed` runs after
  signing (every Mach-O verifies in every slice and carries our team, no executable waives
  library validation). Absolute loads only from `/usr/lib` and `/System/Library`; symlinks
  and @-paths stay in the bundle, `..` only leading. A new pod that fails it gets its
  install name fixed, never a wider gate. `scripts/macos_load_gate_test.sh`, guard
  `test/macos_load_gate_guard_test.dart`.
- Library validation admits ANY Mach-O our team signed, old Hollow libraries too: never sign
  anything with this team that loads code from a data path, a download or a plug-in folder.
- `Release.entitlements` keeps `disable-library-validation` ONLY for ad-hoc builds (a clone,
  the CI dry run): ad-hoc + library validation refuses the app's own ad-hoc frameworks
  ("different Team IDs"). The release signs with the file minus that key. Never sign a
  distributed build with the waiver: it lets any file dropped into a user-owned bundle load.
- HOL-SEC-187 keychain: the sign stage seals every nested Mach-O's cdhash into Info.plist
  (`macos_load_gate.sh seal`, after the last nested signature, before the app's), embeds
  the Developer ID profile (`MAC_PROVISION_PROFILE`, CI secret
  `DEVELOPER_ID_PROFILE_BASE64`) and adds application-identifier, team-identifier and
  `group.com.anonlisten.hollow.keys` to the shipped entitlements, never to
  `Release.entitlements`; `signed` checks the profile, the claims, the seal and refuses a
  JIT engine. Debug is ALWAYS ad-hoc (`Flutter-Debug.xcconfig` never includes
  `LocalSigning.xcconfig`) and so never opens a keychain-protected identity: develop on
  throwaway data roots. `BundleSeal.checkAtStart()` stays the first line of
  `MainFlutterWindow.awakeFromNib`. Wiki `security_write_gates` §43b.
- Library validation on means no legacy DAL camera plug-ins in Hollow (macOS 12/13 only;
  14.1+ dropped them everywhere); Camera Extensions run out of process and still work.

## Toolchain pins (0.14)

- Flutter 3.50.3 everywhere (CI `scripts/ci_install_flutter.sh` with the archive's SHA-256,
  `release-apple.yml` tag + `FLUTTER_COMMIT`, BUILDING.md, and the M4 Mac mini, which
  builds and signs every Apple release); `pubspec.yaml` says `flutter: ">=3.50.3"`, so an older SDK fails `pub get` at once
  (never 3.50.0/3.50.1). Bump all of them together. The Dart language version stays `^3.10.4`
  (a bump reflows formatting and changes lints: its own step). Flutter 3.50 deprecates importing
  `material.dart`/`cupertino.dart` (about 690 files); CI's analyze step lets exactly that message
  through and fails on any other finding until the material_ui migration lands. Wiki
  `couplings_gotchas` "Flutter 3.50.3 upgrade".
- mdk (fvp's media engine) = the 0.40.1 release asset (fvp 0.40.0) pinned by SHA-256 on
  Windows and Linux (`FVP_DEPS_URL` + `FVP_DEPS_SHA256`; a wrong digest fails the
  build); macOS takes it through fvp's checksummed Swift package, never a CocoaPods pin (it
  embedded mdk twice; fvp's podspec still says 0.39, ignore it). Never let fvp fall back to
  the SourceForge nightly. `test/mdk_pin_guard_test.dart` fails when the desktop pins and
  fvp's `Package.swift` name different mdk versions.
- **Phones ship no mdk (from 0.16):** it is closed source, 10 MB per ABI, and phone video always ran
  on `video_player`'s own ExoPlayer and AVPlayer (`registerVideoBackend` registers fvp on desktops
  only). Flutter cannot leave one platform of a plugin out, so fvp is vendored in `packages/fvp`
  (`dependency_overrides`): the 0.40.0 release as published (pub.dev archive sha256
  `1ee9df424ace41988c2e10ed01f35b170d9ef00c62330acd1b97f007ca56ec99`), minus the `android`, `ios`,
  `elinux` and `ohos` folders and pubspec entries and the example. iOS and macOS share fvp's one
  `darwin/` folder, and Flutter puts a plugin's Swift package into an app only when the plugin's
  pubspec names that platform, so the missing `ios:` entry alone keeps it (and the mdk download) out
  of the iPhone app; `Package.swift` stays as published, its `.iOS` line unused. mdk is a
  `binaryTarget`, so no `Package.resolved` ever named it. An fvp bump = the new pub.dev archive
  (check its sha256) with the same cuts, the folder digest in `test/mdk_pin_guard_test.dart`, then
  the mdk pins. fvp's CMake extracts mdk into `packages/fvp/<windows|linux>/mdk-sdk` (gitignored),
  so each checkout holds its own copy where the pub cache held one for all. Guard "phones ship no
  mdk" there; the built app: `scripts/check_ios_archive.sh` refuses an archive that names, links or
  has mdk or fvp built in (`build_ios.sh` runs it).
- Every native binary taken from outside the repo is pinned by SHA-256 and refused on a mismatch
  (tmp7 item 3, Nov 27): ffmpeg in `third_party/ffmpeg/ffmpeg_pins.txt` (win-x64 = our
  `build-ffmpeg.yml` release, the only ffmpeg we ship; the macOS/Linux lines are GPL builds
  for local tests only and are never bundled, the app on those desktops runs a system ffmpeg
  if one exists); `fetch_ffmpeg.{ps1,sh}` delete a download with another digest and have no
  fallback; `windows/CMakeLists.txt` stops on a vendor copy off the pin
  (`third_party/ffmpeg/ffmpeg_pin.cmake`). The Windows libcrypto is the build PC's Win64
  OpenSSL, pinned (version + DLL digest) in `third_party/openssl/openssl_win64_pin.txt`; an
  OpenSSL upgrade on the PC = that ONE line (CMake, the guard and the provenance all read it).
  CMake stops on any other. A Win64 OpenSSL setup run over a NEWER install left the newer DLLs
  in place (Nov 27: 3.5.9 LTS over 3.6.1 kept 3.6.1's), so uninstall first; check the DLL's
  version before bumping the pin. libssl is NOT shipped
  (dumpbin and a byte scan of every PE: nothing imports or names it). The Windows mdk DLLs
  are pinned one by one in `third_party/mdk/mdk_windows_x64_dlls.txt` (taken from the
  archive `mdk_pin.cmake` pins; its `archive` line must name that version and digest, so an
  mdk bump re-extracts it). Builds up to 0.14.3 shipped an unused libssl and the old mdk's
  `ffmpeg-8.dll`; the installer (`[InstallDelete]`) and the in-app update
  (`RETIRED_BESIDE_EXE` in `api/updater.rs`: deleted only after the alive check, never on a
  rollback, each unless the new build carries it as its own entry) remove them. The Android WebRTC AAR is pinned in `android/gradle/verification-metadata.xml`
  (every other group trusted, so Flutter/AGP/plugin bumps and F-Droid's own Flutter checkout
  never trip it); a version bump there = new digests. audioswitch is SOURCE in the fork
  (`packages/flutter_webrtc/android/third_party/audioswitch`, davidliu 89582c47, Apache-2.0):
  no JitPack, no committed binary (F-Droid's scanner fails any .aar/.jar in the tree).
  `build_release.ps1` runs `release_pins_guard.ps1` before signing: ffmpeg.exe, libcrypto
  and every pinned mdk DLL in the Release folder are compared by PE content digest
  (checksum, certificate directory and trailing signature left out, zero-padded to 8 bytes
  like signing pads), since `sign_release.ps1` re-signs every exe/dll; a leftover libssl or
  an mdk/ffmpeg-N DLL no pin names is removed (install never deletes). It names a quick
  patch's outputs `hollow-X.Y.Z-bN-*` from `APP_BUILD`, so a patch never overwrites the
  release's files in installer\Output. `release_provenance.py` records all of these (the
  Windows binaries checked inside the win64 zip; `--build N` = a patch's subset, written to
  `hollow-X.Y.Z-bN.provenance.json`), and `sign_manifest.ps1 -LocalDir` signs the statement
  of what the manifest ships (the newest patch of `latest`, else the release) with the
  manifest key under its own domain (`feed-sign --feed provenance`: exact `hollow-<tag>`
  artifact names, every subject hashing to the files beside it, no key named twice), checks
  every `url_*` of that entry is a subject, and uploads it before the manifest.
  `-SkipProvenance` is refused for a release. The storage box's two tarballs
  (`hollow-blobd-<own version>-linux-<arch>.tar.gz`, built last by
  `scripts/build_relay_binaries.sh`) are subjects too when they lie in that folder. Their
  version is `rust/hollow_blobd/Cargo.toml`'s: raise it whenever `rust/hollow_blobd` or a file
  it includes from hollow_core changes, never rebuild under a published name, and change the
  version and the release in SELF_HOSTING.md's download command with it (a test ties the
  first). `release_provenance.py` refuses files whose commit is not in HEAD's history or whose
  source, service file, settings example or LICENSE changed since. A release without a new box
  keeps the old two files in the folder, so its statement still names them. `test/build_pins_guard_test.dart`,
  `scripts/release_pins_guard_selftest.ps1`.
- `build_release.ps1` refuses to build with any `NATIVEAPI_*` variable set (tray_manager 0.7
  would bundle a WinUI runtime). Linux build deps are the X11 and Xi headers (libx11-dev,
  libxi-dev), not AppIndicator (the flatpak still carries its AppIndicator module).
- tray_manager 0.7: ONE native menu, items refreshed in place before the right-click opens
  it; the menu's modal loop never runs inside a Dart callback.
- A Windows `hollow://` launch the running copy did not take is retried once.
- SQLCipher 4.20.0 on SQLite 3.54.1 via rusqlite 0.42 (`sqlcipher-src`); every bump runs
  `scripts/sqlcipher_amalgamation_diff.py` against the upstream tag and reopens a database
  the old build wrote (WAL row included). zip 9.5.1: the ignored replay test opens every zip
  kind an older build wrote through its real import path. Wiki `rust_storage_db` "Bumping
  rusqlite / SQLCipher", `rust_archive`.

## Android build

- SQLCipher links OpenSSL 4.0.4, compiled from source for every ABI by the `openssl-src`
  crate (0.16; F-Droid's scanner refuses the four `libcrypto.a` files that lay in the tree
  before). `openssl-src = "=..."` in hollow_core's Android dependencies is the pin; the bump
  steps are wiki `rust_storage_db` "OpenSSL on Android". Needs `perl` and `make` on the build
  host, so the APK is built on the Mac (or Linux), never on Windows. Tried on the PC (Dec 26):
  OpenSSL refuses Strawberry's perl (no Unix paths); with Git's perl and a `make`, the shell
  eats the backslashes of cargokit's `CC` path; with that fixed, Git's cut-down perl cannot print
  into a string (PerlIO's `scalar` layer; it warns and carries on) and generates broken C. A full
  MSYS2 plus forward slashes in cargokit's compiler paths would be the next thing to try.
  `build_release.ps1` refuses the Android step up front on such a host (`-SkipAndroid`), Git's
  perl included, and `fleet.ps1` refuses to build an APK on Windows. No `OPENSSL_*` variable of
  the build machine picks another library: cargokit sets `<TARGET>_OPENSSL_NO_VENDOR=0`,
  `<TARGET>_OPENSSL_LIBS=ssl:crypto` and `<TARGET>_OPENSSL_STATIC=1`, which `openssl-sys` reads
  before the unprefixed names (with only the first, a machine-wide `OPENSSL_LIBS=ssl` linked a
  core without libcrypto and no error). A name with cargokit's own prefix is overwritten too, and
  the old `HOLLOW_ANDROID_OPENSSL_*` and `<TARGET>_OPENSSL_LIB_DIR` do nothing now (branches from
  before 0.16 still need them, and the files they name). Both release scripts then read the
  finished APK (`scripts/android_openssl_check.ps1`): every ABI's `libhollow_core.so` must name
  the OpenSSL that `Cargo.lock` pins and no other. That catches a stale `.so` only when it is
  from another OpenSSL version. Never bring a `.a` back: `test/android_openssl_guard_test.dart`. Rust TLS uses
  `webpki-roots`, NEVER `native-roots`. `feedback_android_platform`.
- **A failed cargokit Rust build must fail `flutter build apk`, or Gradle packages the STALE
  `.so`** (the 0.11 APK shipped 0.10.1's core). On Windows it did not: Gradle runs
  `rust_builder/cargokit/run_build_tool.cmd` through CreateProcess, and a batch file run that
  way exits with its LAST command's status, which was the `If %ERRORLEVEL% equ 253` retry
  check, so every failure exited 0. The script now ends with `exit /b %ERRORLEVEL%` (guard
  `test/toolchain_pins_guard_test.dart`; keep it on any cargokit update). The `.sh` side always
  failed. `build_release.ps1` still scans the log for cargokit errors. The vendored cargokit
  copies (`packages/super_native_extensions`, `packages/irondash_engine_context`) end the same
  way, and the guard checks every `run_build_tool.cmd` under `rust_builder/` and `packages/`.
- **Release APK signing** (`scripts/android_signing.ps1`; runbook
  the release skill): minSdk is 28 (Android 7 to 8.1 dropped, Dec 11
  2026) and Gradle leaves the release APK UNSIGNED (`signingConfig = null`; debug and profile
  keep the machine's debug key and are debuggable, never a stand-in for a release APK). Every
  APK is checked against `android/signing_pins.txt` AS COMMITTED (an edited or staged pin
  file stops the run): with only an `old` pin, v2 by the PC's debug key (b18fce37, the key
  of every APK to 0.15), which `build_release.ps1` step 6 signs itself; with a `new` pin,
  APK Signature Scheme v3 ONLY by the release key with the lineage old -> new and
  `--rotation-min-sdk-version 28` (the default 33 makes a v3.1 block), so the APK has ONE
  signer (fdroidserver refuses an APK whose v2 and v3 certificates differ; one signer lets
  IzzyOnDroid and F-Droid's developer-signed build take our APK). Traps: apksigner's
  default verify of a minSdk-28 APK does NOT report a v2 block or JAR files that are there
  (check with `--min-sdk-version 24` plus a zip scan), and it verifies a v3-only APK whose
  minSdk is 24 (check minSdk yourself). The lineage's old signer holds installed data AND
  permission (no permission = every upgrade fails with INSTALL_FAILED_DUPLICATE_PERMISSION:
  Hollow declares AndroidX's DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION, and 9+ lets the
  rotated APK redeclare it only through that capability; proven API 28/31/37) and NOT
  rollback (9+ then refuse old-key-only APKs), shared-uid or auth. Then step 6 leaves
  `hollow-<tag>-android-unsigned.apk` and Vitalik signs it in HIS OWN terminal with
  `scripts/android_sign_release.ps1`, which asks for the password: the release agent runs
  build_release in the background (no prompt possible) and an env password would reach every
  child (Gradle daemon, cargo, Inno, signtool); build_release drops
  `HOLLOW_ANDROID_RELEASE_KS_PASS` at start. Signing preserves Gradle's alignment and must pass
  `zipalign -c -P 16 4`; it writes `<out>.partial` and moves only a verified APK; both
  release names die before the Gradle build, so no failed step leaves a stale APK. The pin
  file picks the mode, never the machine; the `new` pin is never removed; release keys never
  go to CI. Self-test `pwsh scripts/android_signing_selftest.ps1` (also Windows PowerShell
  5.1; needs git).
- Build tools (Flutter 3.50.3): AGP 9.3.1, Gradle 9.5.0, KGP 2.4.20, JDK 17+ (minimums 9.1.1 /
  9.3.1 / 2.4.10; AGP 10 is refused). `gradle.properties` keeps `android.builtInKotlin=false` and
  `android.newDsl=false`, as 3.50's template writes them: with built-in Kotlin, every plugin that
  still applies `kotlin-android` (flutter_webrtc fork, firebase_messaging, file_picker, record,
  and others in Dec 2026) fails the build. The app module applies no Kotlin plugin itself
  (Flutter's Gradle plugin applies it while built-in Kotlin is off) and sets `jvmTarget` in a
  top-level `kotlin { compilerOptions }`. A move to built-in Kotlin waits for every plugin.
- Gradle 9 removed `Project.exec`, which every cargokit copy calls to build its Rust (ours in
  `rust_builder/`, and the ones super_native_extensions and irondash_engine_context ship, vendored
  under `packages/` as released): "Could not find method exec()" on `cargokitCargoBuild*`.
  `android/build.gradle.kts` gives every subproject a closure-valued `exec` extra property backed by
  `ExecOperations`, which answers the call without patching their cargokit. Keep it until all three copies use `ExecOperations`;
  `test/toolchain_pins_guard_test.dart` pins it and the Flutter/Gradle/AGP/KGP pins. Its scan
  reads every plugin's `android/build.gradle` and what it applies, found through
  `.dart_tool/package_config.json` (pub cache or a vendored `packages/` copy), and fails if it
  stops reaching the three cargokit copies.
- compileSdk stays Flutter's (36) with `android.experimental.disableCompileSdkChecks=true`: AGP 9
  checks MINOR API levels and core-telecom 1.1.0 asks for 36.1 (AGP 8.11 built 0.15 against 36
  unchecked). compileSdk 37 is blocked by cargokit: AGP 9 names it `android-37.0` and the cargokit
  copies inside super_native_extensions 0.9.1 and irondash_engine_context 0.5.5 (vendored as
  released) parse the text after `android-` as an int and fail configuration. Drop the flag once those
  parse a minor level. The flag silences every AAR compileSdk check (major, minor, extension,
  preview), so `build_release.ps1` runs `scripts/android_compile_sdk_check.ps1` after the APK
  build: `:app:checkReleaseAarMetadata` with the flag OFF, passing only when every complaint is
  the core-telecom 36.1 line (any other, or another Gradle failure, stops the release). Run it by
  hand with `pwsh scripts/android_compile_sdk_check.ps1` after a build or
  `flutter build apk --config-only`; a new allowed line gets the same look first. It takes the JDK
  from `flutter doctor -v` when JAVA_HOME is unset (Flutter never exports its own) and runs Gradle
  `--no-daemon`: a daemon left behind holds a redirected caller's output open (an ssh job hung on it).
- R8 keeps AGP 8's keep-rule semantics: `android.r8.strictFullModeForKeepRules=false`. AGP 9's
  default (strict full mode) stops a bodiless `-keep class X` from keeping X's no-argument
  constructor; on the 3.50.3 tree it dropped 26 (plugin classes, Firebase's KTX registrars that
  `ComponentRuntime` builds by reflection, AndroidX parcelables). None broke a path we use, but
  the next reflective one would fail only in a release APK. Drop the pin only after auditing
  the keep rules (diff the R8 `mapping.txt` of the two settings).
- Kotlin incremental compilation is OFF (`android/gradle.properties`, `kotlin.incremental=false`).
  Plugin sources live in version-named pub-cache dirs, so a package bump moves every file, and
  incremental Kotlin then emitted NO class for a moved file whose class kept its name: desktop_drop
  0.7.0 -> 0.8.4 built an empty jar that Gradle called up to date, and `:app` failed with
  `GeneratedPluginRegistrant.java: cannot find symbol DesktopDropPlugin` (11-15). The
  `hollowKotlinFullBuild` input in `android/build.gradle.kts` made every tree rebuild its Kotlin
  once; bump it to force that again. Never fix it by hand-editing the registrant (regenerated).
- **F-Droid build (#56): this same tree after `scripts/fdroid/prepare.sh`**, run in a copy, then
  `flutter pub get --enforce-lockfile` and `flutter build apk --dart-define=HOLLOW_FDROID=true`
  (`kFdroidBuild`, `lib/src/core/build_variant.dart`).
  - Their scanner refuses the LINES, whatever `if` stands around them, and any Firebase or GMS
    class in the APK, used or not; and every plugin in `pubspec.yaml` with Android code lands in
    the APK. So the script takes `firebase_core` and `firebase_messaging` out of `pubspec.yaml`,
    copies `fcm_link_fdroid.dart` over `fcm_link.dart`, and removes
    `android/app/play-services.gradle` and the google-services line in `settings.gradle.kts`.
    fvp needs no step: no Android build has its native side. The script's `GOOGLE` pattern is what
    counts as Google's (groups and artifact names, mlkit and billing too); its last look reads
    `android/`, `packages/*/android` and `rust_builder/android`, and passes over a line only when it
    is a comment from its first character, as fdroidserver does.
  - Google's Gradle lines live ONLY in `android/app/play-services.gradle`, applied while the
    Gradle property `hollow.fdroid` is absent. The script writes it into `gradle.properties`;
    `flutter build apk -P hollow.fdroid=true` carries it too. With that property Gradle stops unless
    `--dart-define=HOLLOW_FDROID=true` came along: Dart leaves the closed services out by that flag
    alone (`scripts/android_release_checks.sh` tries both). That file is Groovy because a Kotlin
    script applied to `:app` (beside `build.gradle.kts` or outside the folder) crashes
    `lintVitalAnalyzeRelease` ("findFirCompiledSymbol only works on compiled declarations", AGP
    9.3.1), which runs in release builds only: debug APKs built, every release APK failed. The
    CI job "Android release checks" runs that lint; by hand
    `bash scripts/android_release_checks.sh` (a minute on the Mac, no Rust).
  - `pubspec.lock` loses the same packages plus what only they pulled in (`DROP_TRANSITIVE`), so
    `--enforce-lockfile` passes and every other package keeps its version and hash. A new
    transitive one fails `test/fdroid_variant_guard_test.dart` with the list to write.
  - What that build leaves out hangs on `kFdroidBuild`, read in few places: the shop
    (`ShopAvailability.verdict`; 18+ servers stay `phoneLocal`, never a store install), KLIPY's
    GIFs and stickers, FFZ and IGDB search (`onlineCatalogsProvider`; received ones render, own ones
    upload, a game block already on the showcase keeps its line, its shelf and its place) and the
    news and status feeds until the person says yes (`noticesAskFirstProvider`, Home's one question,
    Settings > Network; no timer and no request while off, and the phone's Settings then shows no
    "All systems operational"). A text that names one of these has a second wording. **What
    `app_settings` holds counts too:** a linked computer or a backup brings its KLIPY rows and
    personal key to a phone that never ran an ordinary build, and a saved row is a web address. So
    Recent shows your own GIFs only, there is no Favourites tab and no favourite lists, the key is
    never read, and `GifThumbCache.load` and the pickers' `_pick` refuse as well. The rows and the
    key stay in the database for an ordinary build. A NEW request to a web host needs the same
    decision: F-Droid calls one nobody agreed to Tracking and one to a closed service NonFreeNet.
    Guards: `test/fdroid_gates_test.dart` lists every bridge call that fetches from the web with
    its callers and its gate, every Rust file that holds an HTTP client, every web address and HTTP
    client in `lib/`; a new one fails until it is listed. `test/widget/fdroid_gates_ui_test.dart`.
    Still asked, by decision: link previews (the sender's own device, for a link the person typed;
    Settings > Network says so) and a clip in a received card, on a tap.
    Settings search drops the rows this build lacks (`SettingsSearchEntry.online`).
  - **No Twitch there either** (`twitchAvailableProvider`): no request to id.twitch.tv,
    api.twitch.tv or the shop's `/api/twitch`, not even over a connection an ordinary build left
    (no re-verify at start). What needs no request stays: other people's credentials are judged
    offline and their marks show. Settings > Profile has the row only while a saved connection or
    our own mark is left, with Disconnect alone (`twitchRowShownProvider`). Access shows a server's
    Twitch check read only, or nothing while it is off. A join a server answers with
    `twitch_required`/`twitch_failed` opens `showTwitchElsewhereDialog`: join on a linked computer,
    and the server comes here through the sibling announce, no credential asked (harness
    `twitch_gate_*`). It gives the pending ask up as it OPENS: a device with one open skips that
    announce. Tests `test/widget/fdroid_twitch_test.dart`.
  - No Android build checks for updates (`checkForUpdates` returns at once): nothing there installs
    one, so the request only told the website the app was opened.
  - The script stops on any line it expects and does not find, writes nothing in that case, and
    looks for leftovers after every run. A new Google or closed-source package needs its own entry.
  - **It must come out byte for byte as F-Droid builds it**, else they skip the release without a
    word. `scripts/fdroid/build_apk.sh OUTDIR [abi]` (x86_64 Linux, docker) builds the commit in
    F-Droid's image under F-Droid's paths, by the steps it reads from the recipe
    `scripts/fdroid/com.anonlisten.hollow.yml`; both call `scripts/fdroid/build.sh`. Any other path
    gives another library: never "fix" a difference with remap flags alone. Build from the very
    commit the release tag will name: its time is in the library, so an amended commit is another APK. Versions come from
    `scripts/toolchain_pins.env` (guard `toolchain_pins_guard_test`).
  - Proof: `scripts/ci_remote.sh public <worktree> <run> --fdroid` runs `.github/workflows/fdroid.yml`
    on the test repo: three machines per ABI (one with fewer CPUs, one on another date) and
    F-Droid's own `fdroid build` with its scanners, compared byte for byte, with a diffoscope
    report when they part. A run name ending in `-arm64`
    builds that ABI alone.
  - Version code = 10 x pubspec's build number, plus 0 for the website's APK (from 0.16; 0.15.3 is 74)
    and 1, 2, 4 for F-Droid's (armv7, arm64, x86_64), all from `versionCodeOf` in
    `android/app/build.gradle.kts`, debug builds too. A phone goes from the website to F-Droid any
    time, back from the next website release on. A published code cannot come down again:
    `android_sign_release.ps1` refuses any other than HEAD's pubspec makes. F-Droid's split needs
    Flutter's `force-version-code-ignoring-abi`, or Flutter's own ABI x 1000 scheme wins. A debug
    build of an older branch (74) goes over a newer one (740) only with `adb install -r -d`:
    `flutter run` uninstalls instead, which wipes that phone's identity.
  - Native libraries are compressed in this build only (`useLegacyPackaging` under `hollow.fdroid`,
    which writes `extractNativeLibs="true"`); the website's stay stored and 16 KB aligned.
  - F-Droid gets full releases only: `UpdateCheckMode` skips `+N` tags, whose version name points
    `binary:` at the older APK. An urgent fix there = a small version (0.16.1).
  - Release: `scripts/fdroid/fetch_release.ps1 <run> <empty folder>` ties the APKs to a green run of
    HOLLOW's `fdroid.yml` on the checked-out commit, to four equal builds and to GitHub's
    attestation, and prints the signing commands; `android_sign_release.ps1` refuses a `-fdroid-`
    name without `-Sha256`. Never sign one fetched by hand. Steps: `F_DROID_ELIGIBILITY.md` 7.2.
    Self-test `pwsh scripts/fdroid/fetch_release_selftest.ps1` (no key, no network, 20 s).
  - A Flutter, Rust or Gradle bump brings its hash along: `FLUTTER_COMMIT`, `RUST_MANIFEST_SHA256`
    (`toolchain_pins.env`), `distributionSha256Sum` (`gradle-wrapper.properties`).
  - The recipe's `scanignore` and MaintainerNotes name every weight file that ships; a new one needs
    its line in both, in all three blocks (guard `fdroid_recipe_guard_test`).
- The OS call session (#154) needs `androidx.core:core-telecom` (1.1.0, minSdk 24),
  `MANAGE_OWN_CALLS`, `FOREGROUND_SERVICE_PHONE_CALL` + `_MICROPHONE` and `HollowCallService`
  typed `phoneCall|microphone` (not exported; Play needs the `phoneCall` FGS declaration with a
  video of a person starting a call). `OsCallBridge` registers ONLY from
  `MainActivity.configureFlutterEngine` (a background engine never gets the channel) and ends
  every OS call on the activity's `onDestroy` and on `onTaskRemoved` (no ghost call).
- One Flutter engine per process faces the Rust node (`EngineExit.kt`, Nov 25). Flutter destroys
  MainActivity's engine with the activity (a recreation too), but the node lives in Rust statics
  and a new engine meeting it was refused with "Node is already running" (the Pixel kept a swiped
  task's process because the call's foreground services were still up when Android judged the
  kill; the API 37 emulator lost that race and killed it). So:
  - the last activity destroyed for good (not a configuration change) ends the process 300 ms
    later, 1 s when a hang-up was queued (below); a launch inside the delay keeps it;
  - an engine that comes after an earlier one in the same process (that launch, a recreation)
    settles it FIRST in `_bootstrap`, before every boot gate (`settleEarlierEngine` on
    `engineRole` "replaces",
    `earlier_engine.dart`, once per engine): the gates (the wipe, a link's throwaway, a link
    landing, a relink, a set-aside) spare an identity the process holds open, so with gate work
    pending (`boot_gates_pending`, unknown counts as work) the process ends and the next launch
    runs them; otherwise the earlier node stops there (`stop_node` returns only once its loop is
    gone, and logs a timeout distinctly);
  - never two engines at once: a second MainActivity while the owner lives (a `hollow://` link
    opened from another app's task) hands its intent to it (`onNewIntent`, its task moved to
    front) and finishes from onCreate (no plugins; Flutter may still run its Dart, seen on API 37
    with a cleared task, so its one channel answers `engineRole` "forwarded" and `_bootstrap`
    stops before any gate or node start); while the owner
    is finishing the intent waits and is started from the owner's onDestroy, which then keeps the
    process; only the owner's end hangs up and detaches `OsCallBridge` (one per process);
  - Back at the task root moves the task back (`rootBack`, added before FlutterFragment's own
    callback, so it runs only once Flutter passes Back on): Android 11 and older finished the
    activity there, ending a call in the background;
  - `configChanges` lists every change an app may handle itself except `fontWeightAdjustment`
    (Flutter takes Bold text only when it rebuilds its accessibility bridge; that recreation is
    taken over like any other);
  - `flutter_deeplinking_enabled` is false: links reach Dart only through app_links. Flutter's own
    handling pushed a link with an empty path (`hollow://open`) as route "/", a second home whose
    shell started the node again and showed No connection while the node ran. iOS sets
    `FlutterDeepLinkingEnabled` false in Info.plist too (Dec 11): under UIScene the scene
    pushed every hollow:// link as a named route and crashed in `_onUnknownRoute`; the macOS
    embedder pushes no route (`application:openURLs:` reaches plugins only);
  - an engine dying with a DM call up hangs it up from Rust: Dart mirrors the live call
    (`mirrorHangUpTarget`, ids in memory only; never a call ringing IN, which rings on our other
    devices too), `onDestroy` passes it to `EngineGone.kt`, whose JNI `nativeHangUp`
    (`engine_gone.rs`) queues the same `CallSendSignal` "end" Dart's hang-up sends, never waiting
    (`try_lock`, `try_send`: the main thread).
  iOS has none of this: the app switcher ends the process, call or not, and one engine runs per
  process. Guards: `EngineExitTest`, `test/android_engine_exit_guard_test.dart`,
  `test/earlier_engine_test.dart`, `test/engine_gone_hang_up_test.dart`, Rust `boot_gate_tests`,
  `node_stop_tests`, `engine_gone::tests`.
- Pure Kotlin rules live in plain files with no Android imports (`AudioEndpointMapping.kt`, `StorageKeepAliveRules.kt`,
  `OsCallRules.kt`, `EngineExit.kt`) and are pinned by JVM tests in `android/app/src/test/kotlin/`:
  `cd android && ./gradlew :app:testDebugUnitTest --tests 'com.anonlisten.hollow.*'` (needs a
  JDK 17+ as `JAVA_HOME`, e.g. Homebrew openjdk@21 on the mini; results under
  `build/app/test-results/`; the fork's own: `:flutter_webrtc:testDebugUnitTest`). A fresh
  worktree first needs `flutter pub get` and the gitignored `android/gradlew`,
  `gradle/wrapper/gradle-wrapper.jar` and `android/app/google-services.json` copied in.
- The fork's `AudioSwitchManager` is ONE per process, made by the first engine and never
  replaced; an engine's detach gives back only that engine's call-audio holds (`releaseCallAudio`)
  and stops it at once only when it was the last engine, and device changes reach every live
  engine's own sink (#154 N5; an FCM wake engine used to orphan the
  live call's manager and steal its events).
- cargokit's Gradle plugin adds the emulator ABIs (x86, x64) to a DEBUG build only when the
  build names no `--target-platform` (`plugin.gradle`); before session 44 it always did, so the
  fleet's arm64 APK ran three Rust builds (a cold mini build: 19:36 for both phone apps).

## App icons

- One source: `assets/branding/hollow_mark.svg`. `scripts/make_app_icons.py` renders every
  platform's icon from it (Windows ICO and its runner copy, macOS on the 824/1024 tile, iOS
  full bleed with no alpha, web, installer, `hollow_logo_rounded.png`, Android sources); then
  `dart run flutter_launcher_icons`, then `scripts/make_tray_unread_icon.py`. 32 and 16 px are
  hand-drawn pixel grids in the script, keyhole included at the vector's proportion.
- `HollowMark` (`components/hollow_mark.dart`: the dock's Home tile, the About logo) draws the
  same path in Dart. Change the mark and change it too, or the dock keeps the old logo.
  `project_logo_refresh_2026_10`.

## Fonts

- Emoji font: NotoColorEmoji = an emoji-only subset (`scripts/subset_emoji_font.py`). Each OS shows its OWN emoji (#104): Windows 10 and 11 fallback = `['NotoColorEmojiFlags', 'Segoe UI Emoji', 'NotoColorEmoji']` (Segoe has no flag images, so a 64-codepoint Noto flags subset goes first; Noto fills gaps); Linux = Noto alone; macOS/phones = native. Noto is a CBDT bitmap (one 109 ppem strike) and looks jagged when Windows shrinks it; Noto COLRv1 draws BLANK in Flutter's Windows engine. Newer ZWJ emoji Segoe lacks draw as pieces (accepted); the picker cell scales them down to stay one line. Memory `project_emoji_font_native_per_os`.

## Debug builds: dependency optimization and the shared dev cache (session 43)

- Debug builds optimize every DEPENDENCY (`[profile.dev.package."*"]` opt-level 2,
  `debug = "line-tables-only"`): backtraces through deps keep file:line, a debugger shows no
  variables there. hollow_core itself stays opt-level 0 with full debuginfo; release is
  untouched.
- `scripts\flutter_win.ps1` DEBUG builds (`build windows --debug`, `run`, `test`; so also
  `fleet.ps1 -Build`) set `HOLLOW_CARGOKIT_SHARED_DIR` (default `D:\dev\cache\hollow-cargokit`,
  or under `HOLLOW_DEV_CACHE`) and, once seeded, `FIREBASE_CPP_SDK_DIR`
  (`D:\dev\cache\firebase_cpp_sdk_windows`). Release and profile builds REMOVE the variable,
  `build_release.ps1` clears it too, and cargokit ignores it for them (`SharedBuildOptions.from`).
  One debug tree on its own: `HOLLOW_CARGOKIT_SHARED_DIR=off`.
- cargokit `shared_build.dart` keys every shared build by CONTENT (`computeBuildKey`: path
  crates' files, lock, manifests, cargo configs on cargo's cwd path, toolchain, triple, flags,
  build variables). A key cargo did not build last resets the path crates' fingerprints first:
  cargo calls an OLDER tree fresh by mtime and would link another tree's code. A key built
  before is served from `dll\<key>` with NO cargo run. `build.lock` serializes cargo across
  trees, cached sets are immutable, readers hold `use.lock`, eviction keeps 3
  (`HOLLOW_CARGOKIT_SHARED_KEEP`, each set ~1.8 GB with the static lib and PDB).
- A NEW input to the Rust build outside a path crate's folder (a file `include_str!`'d from
  elsewhere in non-test code, a variable a `build.rs` reads that `_keyEnv` misses) must join
  `computeBuildKey`, or a cached DLL hides the change. Tests: `dart pub get --offline`, then
  `dart run test/shared_build_test.dart` in `rust_builder/cargokit/build_tool` (`dart test`
  cannot start on the pinned test package).
- Shared builds pin MSBuild's per-project `VSTEL_MSBuildProjectFullPath` to one value: the
  `cc` crate registers it as a build-script input, and a per-tree value rebuilt every C
  dependency (SQLCipher, ring, aws-lc, libwebp) on each switch of trees. A Rust edit that is
  slow only after ANOTHER tree built: `cargo build -v` names the variable
  ("Dirty <crate>: the env variable X changed"); pin it the same way.
- `fleet.ps1` Stage-Peer hashes the staged `hollow_core.dll` and `kernel_blob.bin` against the
  build output and throws on a mismatch (a cached DLL can carry an older timestamp).
- `scripts\dev_cache.ps1` shows the cache, `-Clear` drops the Rust part (refused while a build
  holds the lock), `-SeedFirebase [-From]` copies an extracted SDK in once, `-SeedWorktree
  <path>` gives a new worktree its gitignored configs and a warm nextest target with the
  path-crate fingerprints reset.

## Tests and logs (session 34)

- Rust test temp dirs ONLY via `crate::test_tmp::tempdir()` / `TestDir` (root
  `HOLLOW_TEST_TMP`, else `%TEMP%/hollow-tests`; leftovers named `hollow-test-*` are swept
  after 3 h); a source scan refuses any new `tempfile::`. A dropped harness `TestNode` aborts
  its loop (`AbortOnDrop`). On this box `HOLLOW_TEST_TMP=D:\dev\tmp\hollow-tests`.
- Test builds never reach the OS's own data folder: `identity::data_dir()` with no override
  and no `HOLLOW_DATA_DIR` gives a per-process root under the test temp root
  (`os_data_root`, `test_tmp::process_dir`; test `tests_never_touch_the_real_data_root`).
  Before #155's review about 120 tests (ws_client wire tests, recovery, vault, the destroy
  harness journeys, file transfer) wrote `messages.db` and `vault/<id>` into the real
  `%APPDATA%\hollow` and `~/Library/Application Support/hollow` of whoever ran the suite.
  Flutter tests get the same through `test/flutter_test_config.dart` (data root and the
  profile registry anchor in a temp folder; `test/real_profile_isolation_test.dart`); a test
  that overrides `debugDefaultDesktopDataRoot` restores the PREVIOUS value, never null.
- Release builds keep stderr quiet (`mirror_to_stderr`: debug builds and the forwarder only):
  the systemd journal would keep a copy no wipe reaches. The log file exists only while an
  identity does and is erased by the wipe. HOL-SEC-156.
- The updater accepts a manifest version only as three numeric parts (`is_release_version`),
  and Windows script paths go through `bat_quoted_path`. HOL-SEC-147.
- Every post-update relaunch carries the app's ORIGINAL argv (#155): a relaunch without
  `--portable` comes back on another profile (with a profiles.json pin, the pinned one; with
  none and an empty folder, Welcome). Windows quotes each argument with `bat_quoted_arg`
  (`%` doubled, a trailing `\` run doubled for CommandLineToArgvW) and REFUSES the update for
  one holding `"` or a control character, before anything is extracted; `update.bat` opens
  with `setlocal DisableDelayedExpansion` and `chcp 65001` (the file is UTF-8, so a non-ASCII
  username's paths decode). macOS passes `--args` and a `HOLLOW_DATA_DIR` override as
  `open --env` (LaunchServices gives the app its own environment), every path `sh_quote`d.
  Only the RUNNING build's script counts: an update FROM 0.14.1 or older still drops them.
  `update_bat_tests` runs the real script under `cmd /V:ON` on Windows. A `hollow:` link
  the app was started with is never carried (`carried_args`): the relaunch would open the
  invite or share again.
- `update.bat` waits for the pid that wrote it (`tasklist /FI "PID eq"` plus the image name),
  never for every `hollow.exe` (another install or profile held updates forever). It copies the
  staged build into `<app>\.hollow-update-new`, then swaps each of the BUILD'S OWN top-level
  names (listed by Rust, `staged_entries`) by `move`, the old ones into
  `<app>\.hollow-update-old`; nothing else in the folder moves (uninstaller, `hollow_data`,
  markers). cmd resolves a name by its 8.3 alias too (`HOLLOW~1` = `hollow_data`, review F1),
  so a staged name with `~`, a trailing dot or space, or any non-ASCII character refuses the
  update. A copy or rename that fails puts back what it moved and relaunches NOTHING: it tries
  again 5 times 2 s apart, then names the staged folder and tries again on every key press, and
  closing the window leaves the old build whole. The new build must still run 8 s after its
  start (`bat_alive_check`: PowerShell `Get-Process hollow`; exit 7 = dead ONLY when no
  `hollow` runs or every one has a readable `Path` elsewhere. Windows PowerShell reports a
  `$null` Path for another bitness, an elevated process or one security software guards, and
  that counts as running; a failing probe never rolls back), else its files move back out
  and the old build starts (HOL-SEC-238 N3). The delay is `ping`: `timeout` fails at once without console input.
  Over ssh `tasklist` answers "Access denied", so the pid-wait test returns early there and is
  run in a desktop session; the real-run tests inject `cmd /c exit 0|7` as the alive probe, and
  `the_alive_probe_counts_a_process_whose_path_it_cannot_read` runs the real line through cmd
  with a stand-in `Get-Process` function.
- macOS `update.sh` (`macos_update_script`) mirrors the Linux swap: `ditto` the staged bundle
  to `<App>.app.update-new` FIRST (a failed copy leaves the installed app and starts it again),
  rename old to `.update-old` and new into place, `open -n`, and roll back if `pgrep -f` cannot
  see it after 8 s. The `pgrep` pattern is `^` + `ere_literal`: a path holding `$` or `(`
  never matched, and an unanchored one matched another install whose path ENDS in ours
  (`~/Applications/Hollow.app`), keeping a dead build (review F3). A swap folder `rm -rf`
  cannot clear stops the update before any `mv` (`cleared`): `mv` into an existing folder
  nests the bundle, and the rollback put back the leftover (F2). The tests' fake bundles are
  `sleep`/`true` symlinks, so their command line starts with the bundle path like the app's.
- Every update archive is taken under `applying-<name>` and RE-HASHED on disk against the
  signed manifest right before ditto/tar/zip/`flatpak install` (`claim_archive`); downloads
  write their own `.part-<pid>-<n>` and rename onto the destination only once verified, capped
  at the signed `size_<platform>` (1 GiB without), 60 s stall timeout and a deadline for the
  whole download of 10 min plus a second per 32 KiB of that cap (`RELEASE_PACE`; a byte every
  59 s held it open forever, review F5) (HOL-SEC-238).
- An update never deletes the person's data in the app folder (#155 review). Linux tarball:
  the swap moves the whole folder aside, so `hollow_data` and the portable markers move into
  the new build before it starts and back on a rollback, the update stages beside the folder
  when the data root is inside it, a folder still holding data is never `rm -rf`'d, and a
  data root elsewhere inside the folder refuses the update. macOS: refuses when the data
  root is inside the `.app` (portable data sits beside it). Windows moves only the build's own
  top-level names, never the data folder or a marker.
- Windows releases 0.12.1 to 0.14.1 left a stray `<app>\hollow_data` (messages.db 475136
  bytes, SHA-256 `c69bfe50...`, and `hollow.lock`). The installer (`RemoveShippedStray`) and the
  app at start (`removeShippedStrayData`, Windows) delete only those exact bytes, only from a
  folder with no `identity.*`, and the folder if that empties it. Their uninstall logs still
  list both files, so the uninstaller moves a folder that is someone's profile (an identity,
  or a database that is not the shipped one) aside at `usUninstall` and back at
  `usPostUninstall`.
- The self-restart (`relaunchApp`, `self_restart_snippet`) hands `Start-Process` ONE command
  line (`argv_quote` + `ps_quote`): as a list, Windows PowerShell joined it unquoted and an
  argument with a space split. A non-Unicode argv refuses instead of panicking; macOS keeps
  `HOLLOW_DATA_DIR` via `open --env`.
- A release never carries profile data (#155): `build_release.ps1` refuses a Release folder
  holding `hollow_data`, a portable marker, `*.db`/`-wal`/`-shm`, `hollow.lock` or `identity.*`
  (`release_payload_guard.ps1`, self-test `release_payload_guard_selftest.ps1`, source guard
  `test/release_payload_guard_test.dart`); `hollow.iss` excludes the same; `extract_zip_to`
  skips `hollow_data/` and a marker beside the exe. `-SkipSign` builds an unsigned candidate.
- The Inno installer and uninstaller `taskkill /IM hollow.exe` EVERY copy (a portable one, a
  fleet peer): hold the `pc-fleet` lease when installing on the PC.
- Quick patches (0.12.2): the build rides `"build": N` on the version entry and `APP_BUILD`
  beside `APP_VERSION` (never pubspec's `+N`); `version` / `latest` stay three-part forever
  (0.12.1 refuses the whole manifest otherwise). Paths use `release_tag` (`0.12.2-b1`), people
  see `0.12.2+1`. New apps pick the newest (version, build) entry with a URL for THEIR
  platform and install kind (`VersionManifest.updateFor`), never `latest`; the full-platform
  entry stays FIRST (old apps and the website read the first; `hollow-manifest sign` refuses
  otherwise). A malformed `build`/`critical` skips its entry only, never the manifest.
  `size_<platform>` (HOL-SEC-238, `fill-hashes` writes it beside the hash; `sign` refuses a hash
  without one) caps the download; older apps ignore it, a malformed one reads as none.
  `status.json` and `news.json` are SIGNED (`fetch_signed_feed`, domain-separated from the
  manifest, size-capped while streaming); an unsigned feed shows nothing in 0.12.2+. Sign
  status ONLY via `scripts/sign_feeds.*` (stamp never below the live copy; over 1 h ahead is
  refused). Wiki `security_write_gates` §45.
