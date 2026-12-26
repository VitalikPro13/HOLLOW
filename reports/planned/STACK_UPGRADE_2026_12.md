# Stack upgrade research (Dec 19, 2026): Flutter 3.50, flutter_webrtc 1.8, libwebrtc m150, Swift Package Manager

Input for the media stack migration track (memory `project_media_stack_migration_after_0152`). Gathered by web research
agents on Dec 19; raw notes with source URLs: the session scratchpad `research/flutter_350.md`, `webrtc.md`,
`spm_plugins.md` (copy kept in `~/dev/wt/_archive/stack-research-dec19/`). Items marked (unconfirmed) must be checked
against the source before the track relies on them.

## Where we are
- Step 1 done on branch m1/flutter (Dec 19): Flutter 3.50.3 / Dart 3.14.3 (`pubspec.yaml` `flutter: ">=3.50.3"`;
  the Dart language version stays ^3.10.4), CI and `release-apple.yml` pinned to it. flutter_webrtc fork of 1.5.2 +
  our patched libwebrtc m144 (Win/Linux), stock WebRTC-SDK pod on Apple, until step 2 lands.
- Android: AGP 9.3.1, Gradle 9.5.0, KGP 2.4.20 with `android.builtInKotlin=false` + `android.newDsl=false` (the 3.50
  template; built-in Kotlin waits for every plugin that applies KGP). compileSdk stays 36 with
  `android.experimental.disableCompileSdkChecks=true` (core-telecom 1.1.0 asks for 36.1; 37 breaks the cargokit
  copies in super_native_extensions/irondash). Gradle 9 dropped `Project.exec`, which all three cargokit copies call: the
  root Gradle file answers it with an `ExecOperations` shim until they move. `build_release.ps1` re-runs AGP's AAR
  check with the flag off and accepts only the core-telecom line (`scripts/android_compile_sdk_check.ps1`); R8 keeps
  AGP 8's keep-rule semantics (`android.r8.strictFullModeForKeepRules=false`) until the keep rules are audited. Material/Cupertino import deprecations (about 690) left for step 4;
  CI's analyze step lets exactly that message through.
- After the merge every release machine moves to Flutter 3.50.3: the PC (Windows + Android), the Linux VM
  (`LINUX_FLUTTER_BIN`) and the M4 Mac mini, which builds and signs every Apple release.
- Step 3 done on branch m1/spm (Dec 19), merged with step 1 on m1/integ: iOS and macOS take every plugin as a Swift
  package; since step 2 merged (Dec 20) the flutter_webrtc fork is one too, so neither app has a Podfile, a
  Podfile.lock, a Pods project or a Pods xcconfig include, and WebRTC comes from the fork's checksum-pinned binary
  target. hollow_core is our own Xcode framework target (a cargokit build phase), super_clipboard's
  Apple halves are stripped from the vendored super_native_extensions/irondash_engine_context and
  `packages/hollow_apple_clipboard` serves Apple, proximity_sensor is 1.4.0, and both `Package.resolved` files are
  committed and enforced (`scripts/apple_spm_resolve.sh`). CocoaPods trunk is read-only since Dec 2.

## Flutter 3.50 (latest stable 3.50.3, Dart 3.14.3; 3.50.0 on Nov 11)
Take **3.50.3 or later, never 3.50.0/3.50.1** (gen-l10n, Gradle config and asset packaging bugs fixed in .1/.2).

Breaking for us:
- Android build tools minimums: AGP 9.1.1, Gradle 9.3.1 (KGP 2.4.10 if builtInKotlin=false). Manual edits; `flutter upgrade` does not do them.
- Release Android builds ignore Intent extras for route/entrypoint/engine flags: re-check `hollow://` deep links + push taps on a RELEASE APK.
- Material and Cupertino deprecated in favour of the `material_ui` / `cupertino_ui` 1.0 packages; `dart fix --apply
  --code=migrate_design_widgets`. 353 lib files import material.dart (mostly for basics): mechanical, but a big diff;
  deprecation only, so it can be its own later step.
- Multi-window API renames (RegularWindow -> Window, sizedToContent -> shrinkWrap): we do not use it today.
- Soft hyphens now render; RTL WidgetSpan order changed (the new settings "i" title is a WidgetSpan-free render object, fine).
- `ignoringSemantics` removed: 0 uses in lib.

Worth having:
- iOS touch latency 16 ms lower at 60 Hz, 8 ms at 120 Hz.
- Desktop: SDF text/shape renderer on all three; Linux custom title bar + transparent windows; Escape closes tooltips; slider semantics role.
- Dart 3.14: primary constructors, analyzer speedups.
- Native assets: `record_use` 1.0; no build-hook breaking change found (cargokit/frb: verify on a branch).

Watch (3.50.3 changelog): accessibility freeze with an OverlayPortal-backed Slider in pushed routes/dialogs on Windows,
macOS and iOS (flutter#190357; we have sliders in dialogs); Android Impeller/Vulkan blank image from toByteData
(flutter#196980). Both are FIXED in 3.50.3 (listed in the 3.50.3 hotfix section of the SDK's CHANGELOG.md; #196980
cherry-picked as flutter#196985), so no workaround in our code.

## flutter_webrtc 1.5.2 -> 1.8.0 (Dec 14) and libwebrtc m144 -> m150
- Win/Linux crash fixes we want (1.6.x): init order before EnsureWebRTCInitialized, PeerConnection observer lifetime,
  observer map sync, renderer double release. setParameters writes encodings back (#2211, 1.6.3).
- Windows.Graphics.Capture (wrapper PR #155, merged Oct 19): `CreateDesktopCapturerWithOptions`, OPT-IN via
  `allow_wgc_window_capturer` (default false): we must turn it on, then measure the 60 fps share stall on the PC.
- 1.8.0: Apple WebRTC updates ship ONLY via SPM (CocoaPods frozen at WebRTC-SDK 150.7871.09); post-quantum DTLS
  (X25519MLKEM768) on by default; addTrack on a closed PC rejected; FlexFEC opt-in; prebuilt libwebrtc dir via
  `FLUTTER_WEBRTC_LIBWEBRTC_DIR` (#2314; may simplify pointing the plugin at OUR patched build).
- Wrapper tags m150.7871.00-.07 confirmed; .08-.10 (1.8.0 pins .10) (unconfirmed). Apple SPM binary URL/naming (unconfirmed).
- Upstream WebRTC M145-M150 notes: not read yet (read the discuss-webrtc PSAs before the bump).
- Open issues to keep in mind: #2146 Windows libwebrtc.dll access violation on audio capture start; #1953 Windows crash
  starting a screen share; #1364 Win/Linux crash with more than 8 ICE servers (count our TURN/STUN list); #1241 Linux .so lookup.
- Our fork carries hollow-screencast.patch (share audio, SFrame, loopback, pacing, channel copy) + the HOL-SEC-294 data
  channel caps (darwin/Android/C++): all must be carried onto 1.8.0, and the patched libwebrtc rebuilt at m150. The two
  wrapper races left from w2-cpp (MutexLock temp, MediaStreamImpl) ride this rebuild.

## Swift Package Manager per plugin (blockers only; full table in spm_plugins.md)
- flutter_webrtc: upstream has SPM since 1.6.0, so the fork gets it by rebasing onto 1.8.0.
- hollow_core: cargokit/frb ship a podspec only, no SPM support upstream (frb 2.13.0): we write our own Package.swift
  (binary target from the cargokit-built xcframework, or a build-tool plugin). The real work item.
- super_clipboard/super_native_extensions/irondash: SPM only on their dev line, not in the published 0.9.1: wait, pin a
  git ref, or keep CocoaPods for them one more round.
- proximity_sensor: no SPM; small plugin, vendor it with a Package.swift or replace (phone-call earpiece blanking).
- local_notifier: CocoaPods only, but macOS-only and not in the iOS list (check the macOS build's list too).
- Firebase: FlutterFire moves to SPM automatically when updated.
Until every one of these has a Package.swift, Flutter keeps falling back to CocoaPods for the WHOLE app.

## Suggested order (next session)
1. Flutter 3.50.3 on a branch: Android build tools bump, analyzer/`dart fix` (deprecations left for later), full suites,
   release APK deep link + push tap check, iPhone release dev build, desktop smoke on all three.
2. flutter_webrtc fork rebased onto 1.8.0 + libwebrtc m150 rebuild with our patch set (Win/Linux), WGC on, the two
   wrapper races; regression gate + two-machine 60 fps share measure.
3. SPM: hollow_core Package.swift, then proximity_sensor and super_* (or keep them on CocoaPods for one round); the
   build log must list no plugins.
4. Later, separate: material_ui/cupertino_ui migration (353 files, mechanical).
5. Later: hollow_core through frb 2.13's native-assets backend (native_toolchain_rust; cargokit is retired upstream),
   once the iOS NSE can link a framework built in Flutter's assemble phase (today it links at build time).
