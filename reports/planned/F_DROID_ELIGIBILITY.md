# F-Droid eligibility for the Hollow Android app (issue #56)

Researched Nov 25, 2026 against main at `6ab4b8e29` (0.14.3, versionCode 64). Scope: the Android APK only. Decisions already taken and not revisited here: one codebase (no long-lived F-Droid branch), and UnifiedPush as the only push in the F-Droid build.

Items marked UNVERIFIED could not be confirmed from a primary source.

---

## 1. Verdict

**Eligible, after four code changes and some hygiene. WebRTC is not a blocker.**

- **WebRTC is acceptable as it is.** F-Droid builds and signs FluffyChat 2.11.6 (added Nov 23, 2026). That build uses `flutter_webrtc` 1.6.3, which pulls the same prebuilt artifact family we use (`io.github.webrtc-sdk:android:150.7871.04` from Maven Central), and the recipe does nothing special about it. Conversations ships a prebuilt WebRTC AAR from Maven Central too, and Jitsi Meet's recipe says WebRTC binaries are "currently deemed acceptable". What F-Droid rejects is a WebRTC AAR committed to the repo or downloaded from an arbitrary URL at build time.
- **What actually blocks today:**
  1. **Firebase** in `pubspec.yaml`, in the app Gradle file (google-services plugin, firebase-bom, firebase-messaging) and in Dart (`main.dart`, `push_notification_service.dart`). The scanner treats it as a hard error.
  2. **fvp / MDK**, newly found in this research. `fvp` 0.40.0 is a direct dependency. Its Android Gradle build downloads the prebuilt **mdk-sdk** (`libmdk.so`, `libffmpeg.so`, `libass.so`, `libdav1d.so`) from GitHub at build time. MDK is a closed-source SDK that is free of charge for open source, but it is not open source itself. These libraries are inside every Android APK we ship today (about 30 MB across ABIs in the 0.14.3 APK), even though `registerVideoBackend()` only uses fvp on desktop.
  3. **Prebuilt OpenSSL.** The Android SQLCipher build links four committed static libraries, `rust/hollow_core/.cargo/android-openssl-headers/lib/*/libcrypto.a`. The scanner fails `.a` files, and a recipe that deletes them breaks our build. **Done Dec 26 2026 (track fdroid/openssl), see 2.4.**
  4. **Other committed binaries** (desktop `libwebrtc.so` and `.dll`, relay fuzz corpus `.tar.gz`, test fixtures). These are trivial to handle with `rm:` in the recipe.
- **Anti-features we would get without changes:** NonFreeNet (the shop, Klipy GIF search, IGDB, FFZ, Twitch), possibly NonFreeAdd (the shop), possibly Tracking (Android fetches the update manifest at startup without asking), and possibly NonFreeAssets (sounds with no written license, and branding the README excludes from the open-source license). Each one can be avoided with a `HOLLOW_FDROID` compile-time gate, most of which mirror gates we already have for store builds.
- **Recommended path:** an `fdroid` build variant driven by one script in our repo (`scripts/fdroid/prepare.sh`), a `--dart-define=HOLLOW_FDROID=true` gate and a Gradle property, built per ABI, **developer-signed** with our release key as a reproducible build (decided Dec 11 2026, section 7), so every source carries one signer. Submit as a merge request to fdroiddata, modelled on FluffyChat (Flutter + Rust through cargokit + flutter_webrtc + UnifiedPush) and Obtainium (Flutter `fdroid` flavor + per-ABI splits).

---

## 2. Blockers, options and a recommendation for each

### 2.1 WebRTC (`io.github.webrtc-sdk:android:144.7559.01`)

**What we ship.** `packages/flutter_webrtc/android/build.gradle` declares `implementation 'io.github.webrtc-sdk:android:144.7559.01'` (Maven Central); audioswitch (davidliu 89582c47, Apache-2.0) is vendored as Kotlin source in `packages/flutter_webrtc/android/src/main/java/com/twilio/audioswitch`, so the build uses no JitPack. The AAR carries the prebuilt `libjingle_peerconnection_so.so`, which is 11.8 MB for arm64 in the 0.14.3 APK. Its POM declares the BSD 3-Clause license, with SCM at github.com/webrtc-sdk/android. Our fork also calls webrtc-sdk-only APIs: `org.webrtc.FrameCryptor*` (SFrame E2EE) and `ExternalAudioProcessingFactory` (`FlutterRTCFrameCryptor.java`, `FlutterDataPacketCryptor.java`, `MethodCallHandlerImpl.java`). Plain Google WebRTC builds do not have these.

**What F-Droid's rules and practice say.**
- Inclusion Policy: binary dependencies must be built from source or come from Debian, except artifacts from trusted Maven repositories (Maven Central, Google Maven, OSS Sonatype, OSS JFrog, JitPack.io, Clojars), which "must still be freely licensed".
- `fdroidserver/scanner.py` allows `repo1.maven.org/maven2` and `jitpack.io` among others. It fails on `.a`, `.aar`, `.so`, `.jar`, `.class`, `.dex`, `.gz`, `.zip` and binary files found in the **source tree**, and on Gradle dependencies that match the SUSS "usual suspects" (Firebase, GMS, ML Kit, billing, and so on). The SUSS list (fdroid-suss `suss.json`, 104 signatures) has **no WebRTC entry**. Hollow no longer uses JitPack (Nov 27).
- FluffyChat, the precedent closest to us. In `metadata/chat.fluffy.fluffychat.yml`, builds 2.11.5 and 2.11.6 use `srclibs: flutter@stable`, `rustup`, `flutter pub get --enforce-lockfile` with `PUB_CACHE` inside the build dir, and `scandelete: .pub-cache`. There is no WebRTC handling. FluffyChat's lock at commit `6bad490e` pins `flutter_webrtc 1.6.3`, whose Android Gradle file pulls `io.github.webrtc-sdk:android:150.7871.04` and JitPack `audioswitch`. The f-droid.org page says 2.11.6 is "built and signed by F-Droid" and lists no anti-features.
- Conversations (`metadata/eu.siacs.conversations.yml`, current 2.21.4) builds against `im.conversations.webrtc:webrtc-android:149.0.0`, a prebuilt AAR on Maven Central built by its developer from public scripts (codeberg.org/iNPUTmice/webrtc-android). Older builds swapped in `org.webrtc:google-webrtc:1.0.32006`.
- Jitsi Meet (`metadata/org.jitsi.meet.yml`) MaintainerNotes: "3 directories are currently (scan)ignored as they contain binaries which are currently deemed acceptable for inclusion ... WebRTC".
- Forum thread "How to use WebRTC with a patch?" (July 2024): a committed WebRTC `.aar` was rejected by the build bot. One reply said "The currently utilized WebRTC prebuilt used by F-Droid is exempted". linsui answered "This is OK" about publishing a patched build to Maven. Licaon_Kter said there is no other way "if you NEED to use a modified webrtc lib" and pointed at Conversations (unmodified build), Threema (patched build) and Jitsi (react-native-webrtc).
- Nextcloud Talk issue #2972 (Apr 2023), opened by F-Droid's licaon-kter, "webrtc should be either built from source or pulled from maven". Talk downloaded WebRTC from its own server during the build, and F-Droid disabled those builds until Talk changed.

**Options and cost.**

| Option | What | Cost | Verdict |
|---|---|---|---|
| (a) As is | Keep `io.github.webrtc-sdk:android` from Maven Central | Zero | **Accepted in practice today** (FluffyChat). Risk: F-Droid's 2022 Maven Central post says they "may scan the dependency map" in future, and the "Freed By F-Droid" effort (fdroid/admin #364) wants F-Droid-built WebRTC. Low to medium long-term risk; we would get warning before builds were disabled. |
| (b) Build libwebrtc in the recipe | depot_tools + `gclient sync` + `build_aar.py` in `prebuild` | Per fdroid/admin #364: "takes 1h to build, downloads >20Gb from Google during the first 30 mins", build folder "grows up to 30GB". fdroiddata #2064 estimated the checkout at 21 GB per app. Default build timeout is 7200 s (`timeout:` can raise it). Repeated for every ABI block on every release. `gclient sync` is known to hang on non-interactive prompts (webrtc issue 42230602). | Not recommended. No fdroiddata recipe builds WebRTC from source today (UNVERIFIED as an exhaustive claim; none found). |
| (c) Other FOSS artifact | `im.conversations.webrtc:webrtc-android`, Threema's or Snikket's Maven builds | Swap one Gradle line, but they are plain Google WebRTC. Our SFrame path needs `org.webrtc.FrameCryptor` and `ExternalAudioProcessingFactory`, which only webrtc-sdk has. | **Not a drop-in.** Would break E2EE media. |
| (d) Our own reproducible build on Maven Central | Build webrtc-sdk m144 (plus any Hollow patches) from public scripts on the OVH VM, publish to Maven Central under a namespace we verify through anonlisten.com DNS, GPG-signed | Maven Central account, GPG key, about 1 h and 30 GB per build on a big VM, re-run on every WebRTC bump. F-Droid accepts this pattern (linsui, Licaon_Kter above; Conversations does it). | Only needed if Android ever needs Hollow-patched WebRTC, as desktop already does. |

**Recommendation: (a).** Change nothing for F-Droid. Keep the Android WebRTC unpatched and on Maven Central. If Android ever needs our patches, do (d), never a committed AAR or a build-time download. Bumping to a newer webrtc-sdk (150.x, as FluffyChat uses) is a separate media-stack decision and is not required by F-Droid.

### 2.2 Firebase (FCM)

**Built Dec 26, 2026** (`fdroid/push`): `lib/src/core/push/`, `android/app/play-services.gradle`, `scripts/fdroid/prepare.sh`; wiki `rules_platforms` "F-Droid build".

Where it lives:
- `pubspec.yaml`: `firebase_core: ^3.15.2`, `firebase_messaging: ^15.2.10`. Their Android plugin modules depend on `com.google.firebase:firebase-common` and `firebase-messaging`. SUSS matches both the Gradle form (`com(\.google)?\.firebase[.:]`) and the compiled code (`com/google/firebase`), so even unused classes in the APK fail.
- `android/app/build.gradle.kts`: `id("com.google.gms.google-services")`, `implementation(platform("com.google.firebase:firebase-bom:33.7.0"))`, `implementation("com.google.firebase:firebase-messaging")`. `android/settings.gradle.kts` declares the plugin `version "4.4.2" apply false`.
- Dart: `lib/main.dart` (`Firebase.initializeApp()`), `lib/src/core/services/push_notification_service.dart` (`FirebaseMessaging.*`, `RemoteMessage`, background handler), `integration_test/ui_probe_test.dart`. Firebase UI copy and fallback logic sit in `notification_settings_section.dart` and `unified_push_service.dart` (`kFirebaseFallbackSetting`, `useFirebase()`, `onFallBackToFirebase`).

A Gradle flavor alone cannot fix this. Flutter has no per-flavor dependencies, and every plugin in `pubspec.yaml` with Android code becomes a Gradle subproject and lands in the APK. The F-Droid build has to **drop the two packages from `pubspec.yaml`** and compile Dart that **never imports them**.

Fix (one codebase):
1. Move every Firebase call into one file, for example `lib/src/core/push/fcm_link.dart`, behind a small API (`init`, `token`, `deleteToken`, `onMessage`, `onOpened`, `initialMessage`, `registerBackgroundHandler`). Add a sibling `fcm_link_fdroid.dart` with the same API that does nothing. `openFirebaseWake` stays where it is, since it is pure Dart over a map. `main.dart` calls `FcmLink.init()` instead of `Firebase.initializeApp()`.
2. `scripts/fdroid/prepare.sh` removes the `firebase_core`/`firebase_messaging` lines (and `fvp`, see 2.3) from `pubspec.yaml` and copies the `_fdroid` files over their real counterparts.
3. Move the Play-only Gradle lines into `android/app/play-services.gradle` (the plugin apply plus the two Firebase dependencies), applied only when the Gradle property `hollow.fdroid` is absent. The recipe also `rm`s that file, so a reviewer can see Firebase is gone. The scanner reads every `implementation(...)` line in any `.gradle.kts` regardless of `if`s, so the lines must physically leave the tree.
4. Under `HOLLOW_FDROID`, hide the "Use Google" / "Fall back to Google" settings and have the UnifiedPush failure path fall back to "no push" instead of Firebase. Without a distributor the app only receives while open, the same as a Play phone today with Firebase turned off. Picking the distributor in Hollow is enough, it need not be opened first: Hollow puts it on screen for a moment through its link activity, without which Android keeps ntfy from listening (Dec 30, 2026, wiki `push_notifications`).

### 2.3 fvp / MDK (proprietary native SDK fetched at build time)

**Built Dec 26, 2026**, for every Android build and not by a stub: fvp is vendored in `packages/fvp` without its Android plugin, so `prepare.sh` has no fvp step and there is no `video_backend_fdroid.dart`.

- `pubspec.yaml`: `fvp: ^0.40.0`. `android/build.gradle.kts` pins `-DFVP_DEPS_URL=https://github.com/wang-bin/mdk-sdk/releases/download/v0.40.1` with a sha256.
- The 0.14.3 release APK, read from its zip central directory, contains `lib/*/libmdk.so`, `libffmpeg.so`, `libass.so` and `libfvp.so` for every ABI.
- MDK's terms: free for open source, non-commercial and Flutter users with an embedded key, commercial licence otherwise, with source not published. That makes it non-free, and downloading binaries during the build is a policy breach on its own.
- At runtime Android never uses it: `lib/src/core/services/video_backend.dart` returns early unless the platform is Windows, Linux or macOS. Android video already plays through `video_player_android` (androidx.media3 ExoPlayer, Apache-2.0).

Fix: `prepare.sh` removes `fvp` from `pubspec.yaml` and swaps `video_backend.dart` for a no-op stub (the only file that imports `package:fvp`). The `subprojects { if (name == "fvp") ... }` block in `android/build.gradle.kts` is harmless once fvp is gone, but `prepare.sh` can delete it for clarity. No functional loss on Android.

Worth considering for the Play/website APK too: dropping MDK from Android saves about 10 MB per ABI and removes a closed-source library from every Android install. Flutter cannot exclude a plugin per platform, so this would need the same swap in the regular release build.

### 2.4 Prebuilt OpenSSL `libcrypto.a` for SQLCipher

`rusqlite = { features = ["bundled-sqlcipher"] }` compiles SQLCipher's OpenSSL provider on Android. The patched cargokit (`rust_builder/cargokit/build_tool/lib/src/android_environment.dart`) points the build at committed headers and **four committed static libraries** through `HOLLOW_ANDROID_OPENSSL_INCLUDE`/`_LIB`. The README there says they were built from `openssl-3.5.8.tar.gz` with NDK r27c. The scanner fails `.a` files ("static library"), and deleting them breaks the build.

| Option | Change | Cost |
|---|---|---|
| A. Vendored OpenSSL (recommended) | In `rust/hollow_core/Cargo.toml` add `[target.'cfg(target_os = "android")'.dependencies] rusqlite = { version = "0.42.0", features = ["bundled-sqlcipher-vendored-openssl"] }`. This adds `openssl-src`, which compiles OpenSSL from source inside the crate and supports the Android triples by mapping them to `linux-aarch64`, `linux-armv4`, `linux-x86_64`. Then delete `android-openssl-headers/lib` and the env plumbing. | Needs `perl` and `make` on the APK build host. Fine on the Mac, the VM, CI and F-Droid. On the Windows PC it needs an MSYS2 perl/make (UNVERIFIED that `openssl-src` cross-builds Android from a Windows host cleanly), which is another reason to move APK builds to CI. Adds a few minutes per ABI. One code path for every Android build. |
| B. Recipe builds OpenSSL | The recipe uses the fdroiddata `OpenSSL` srclib (github.com/openssl/openssl), checks out `openssl-3.5.8`, runs the exact `./Configure android-arm64 -D__ANDROID_API__=21 no-shared no-module no-tests no-apps no-docs` from our README with the NDK on `PATH`, and exports `HOLLOW_ANDROID_OPENSSL_INCLUDE`/`_LIB` to the output. | No app change, but about 10 recipe lines per ABI. F-Droid then builds differently from us, which rules out reproducible builds later. |

Recommendation: **A**, landing well before submission so a full release cycle proves it.

**Done as A (Dec 26 2026).** Every Android build compiles OpenSSL 4.0.4 with `openssl-src` 400.0.3, pinned exactly in `rust/hollow_core/Cargo.toml`; the four `.a` files, their headers and the cargokit variables are gone, and `test/android_openssl_guard_test.dart` keeps them out. The 3.5 LTS was not on offer (the crate's 3.5 line stops at 3.5.5). Why 4.0.4 and how to bump: wiki `rust_storage_db` "OpenSSL on Android". What it left for the reproducible build: section 7.

### 2.5 Committed binaries elsewhere in the tree

A dry run of the scanner's rules over `git ls-files` flags only these:

| Path | Why flagged | Handling |
|---|---|---|
| `packages/flutter_webrtc/third_party/libwebrtc/lib/libwebrtc.so` (+ `.dll`, `.dll.lib`) | shared library (desktop patched m144) | `rm:` (Android never uses it) |
| `rust/hollow_core/.cargo/android-openssl-headers/lib/*/libcrypto.a` | static library | gone (2.4) |
| `relay-uws/test/release_feed/corpus/*.tar.gz`, `relay-uws/fuzz/regressions/*` | gzip, binary | `rm: relay-uws` |
| `rust/hollow_core/fuzz/regressions/*` | binary | `rm: rust/hollow_core/fuzz` |
| `rust/hollow_core/src/crypto/fixtures/mls_persisted_0_8_1/storage.bin` | binary (read by a test at runtime, not `include_bytes!`) | `rm:` |
| `scripts/macos_dmg/layout/DS_Store` | binary | `rm: scripts/macos_dmg` |

Also checked: every `Cargo.toml`, `pubspec.yaml` and `package.json` has a lock file at or above it, which the scanner requires. There are no git submodules the Android build needs (the two in `relay-uws/` are skipped unless a recipe sets `submodules: true`). The Gradle wrapper jar is not tracked, and Flutter supplies it. FRB and freezed outputs are committed, so no codegen runs at build time. The packed repo is 1.7 GiB, which F-Droid clones in full: heavy but not a blocker.

### 2.6 Licensing of assets and branding (likely reviewer questions)

- `assets/sounds/*.wav` (ringtone and UI pack, about 5 MB) came from GitHub user Rong-Yao as "free to use" (issues #39, #55). There is no license file. The Inclusion Policy requires non-functional assets to carry a valid license, so a reviewer may apply **NonFreeAssets** or ask. Fix: ask Rong-Yao to state CC0 or CC-BY-4.0 in the issue, and add `assets/sounds/LICENSE`.
- The README says "The Hollow name, logo, and branding are trademarks of AnonListen and are not covered by the open-source license." Trademark reservation is normal, but "not covered by the open-source license" can read as a non-free logo file. Fix: license the artwork files (icon, mark) under CC-BY-SA-4.0 or the AGPL for copyright, keep the trademark reserved, and say that unmodified builds from the official F-Droid recipe may use the name. The recipe's source edits come from our own `prepare.sh`, so the F-Droid build is an official variant, not a third-party modification (compare the Firefox/Fennec history).
- License field: the README says AGPL v3. Confirm whether that means `AGPL-3.0-only` or `AGPL-3.0-or-later`, since fdroiddata needs the SPDX id. No SPDX headers exist in `lib/` or `rust/hollow_core/src/`.
- Fonts (Onest, Geist Mono, Noto Color Emoji under OFL; Simple Icons under CC0) and icons (Lucide, ISC) are fine.
- DPDFNet-2 weights (since 0.15.1): `hollow_dpdf` embeds its f16 weights with `include_bytes!` from files committed in this repo (Apache-2.0, Ceva; NOTICE in `rust/hollow_dpdf`), so the scanner sees them in the build dir. F-Droid's policy says nothing about pre-trained model weights (UNVERIFIED). Disclose it in MaintainerNotes. If a reviewer objects, the fallback is to drop `hollow_dpdf` in the F-Droid build and keep RNNoise (`nnnoiseless`), which the chain already uses on slow devices.

### 2.7 Build plumbing that has to exist (not policy, but the build fails without it)

- **Pin Flutter in the repo.** Done Dec 26 2026, with Rust, NDK and CMake: `scripts/toolchain_pins.env`. Before: add `.flutter-version` (or `.fvmrc`) containing `3.50.3`. FluffyChat's recipe reads `.fvmrc` and checks out that tag in the `flutter` srclib. Today the version lives only in `release-apple.yml`.
- **Pin Rust.** Our cargokit already honours `HOLLOW_RUST_TOOLCHAIN` (`builder.dart`). Put `1.99.1` in a repo file (for example `rust/rust-version`) that the recipe exports. The third-party cargokit copies in `super_native_extensions` and `irondash_engine_context` use `'stable'`. FluffyChat seds the same string in `flutter_vodozemac`, and we should do the same for these two.
- **Stop cargokit from downloading prebuilt `.so` files.** `super_native_extensions` 0.9.1 and `irondash_engine_context` 0.5.5 ship `precompiled_binaries` (GitHub release URLs plus a signing key). Cargokit uses them whenever `rustup` is missing (`defaultUsePrecompiledBinaries() => Rustup.executablePath() == null`). Install rustup in the recipe and write `cargokit_options.yaml` with `use_precompiled_binaries: false` at the repo root, so a missing toolchain fails loudly instead of fetching binaries.
- **Per-ABI version codes.** F-Droid wants one build block per ABI, each with its own versionCode, the ABI digit lowest, ordered armeabi-v7a < arm64-v8a < x86 < x86_64 (Quick Start Guide). Flutter's `--split-per-abi` default (ABI×1000 + code) does not fit that rule. Copy Obtainium's `versionCodeOverride = versionCode * 10 + abi` in `android/app/build.gradle.kts`, active only under `hollow.fdroid`. Done, and the website's APK takes the same scheme with a 0 (section 7).
- **APK size.** The 0.14.3 universal APK is 370 MB. Native libraries are stored uncompressed. `libhollow_core.so` alone is 60 MB for arm64 and carries `debug = "line-tables-only"` symbols. MDK adds about 10 MB per ABI. `NotoColorEmoji.ttf` (10 MB) is only used on Windows and Linux. Splits bring one ABI to roughly 100 MB. Stripping Rust symbols for Android (`strip = "debuginfo"` in an Android-only profile or cargokit flags) and compressing native libraries (`packaging.jniLibs.useLegacyPackaging = true` for the F-Droid build) should cut that a lot. F-Droid has no hard size limit, but reviewers and users notice; IzzyOnDroid's rule of thumb is 30 MB.
- **Gradle heap.** `android/gradle.properties` asks for `-Xmx8G`. The F-Droid build VM's RAM is UNVERIFIED. If the first CI build runs out of memory, the recipe can lower it with sed.
- **Signing config.** Done on `feat/android-key-rotation`: the release build type has no signing config, so Gradle writes an unsigned APK (Obtainium's recipe deletes the `buildTypes` block for the same reason); our releases are signed afterwards by `scripts/android_signing.ps1`.

---

## 3. Dependency table (everything that reaches the Android APK)

| Component | What it is | F-Droid status | Fix |
|---|---|---|---|
| `flutter_webrtc` (fork of 1.5.2, `packages/flutter_webrtc`) | WebRTC plugin, our Java/Kotlin + `VoiceBridge` JNI into hollow_core | Source in repo: OK | none |
| `io.github.webrtc-sdk:android:144.7559.01` | Prebuilt libwebrtc AAR, Maven Central, BSD-3 | Accepted in practice (FluffyChat, Conversations, Jitsi) | none (see 2.1) |
| audioswitch (davidliu 89582c47) | Audio routing, vendored Kotlin source, Apache-2.0 | Built from source, no JitPack, no binary | none |
| `firebase_core` 3.15.2, `firebase_messaging` 15.2.10 | FCM | **Non-free, scanner error** | Remove in F-Droid variant (2.2) |
| `com.google.gms.google-services` 4.4.2, `firebase-bom` 33.7.0, `firebase-messaging` | Gradle plugin + deps in `android/app` | **Non-free** | Move to `play-services.gradle`, `rm` in recipe |
| `android/app/google-services.json` | Firebase config | Gitignored, not in repo | none |
| `fvp` 0.40.0 → mdk-sdk v0.40.1 (`libmdk`, `libffmpeg`, `libass`, `libdav1d`) | Desktop video backend; Android build downloads closed MDK | **Non-free + build-time download** | Remove in F-Droid variant (2.3) |
| `video_player` / `video_player_android` | ExoPlayer (androidx.media3), Apache-2.0 | OK (media3-cast and -ima are SUSS-flagged; we use neither) | none |
| `unifiedpush` 6.2.0 / `unifiedpush_android` 3.5.0 → `org.unifiedpush.android:connector:3.3.5` + tink | UnifiedPush | OK | none |
| `webcrypto` 0.6.1 (via `unifiedpush_linux` → `webpush_encryption`) | Builds BoringSSL from bundled source in a Dart build hook (CMake) | OK (source), 1.5 to 2.6 MB of dead weight per ABI | Optional: nothing |
| `super_clipboard` / `super_native_extensions` 0.9.1, `irondash_engine_context` 0.5.5 | Rust via their own cargokit, with `precompiled_binaries` configured | OK **only if built from source** | rustup in recipe, `cargokit_options.yaml`, pin toolchain (2.7) |
| `tray_manager` → `cnativeapi` 0.3.0 | Desktop tray; Android builds its C++ from source | OK (1.6 MB dead weight per ABI) | none |
| `flutter_secure_storage` 10.3.1 → `tink-android` (forced 1.23.0) | Keystore storage | OK | none |
| `local_auth_android` → `androidx.biometric` | App lock | OK | none |
| `file_picker` → `org.apache.tika:tika-core` | Picker | OK | none |
| `flutter_local_notifications` → gson, androidx | Notifications | OK | none |
| `url_launcher_android` → `androidx.browser` | Links | OK | none |
| `audioplayers_android`, `record_android`, `path_provider_android`, `package_info_plus`, `device_info_plus`, `proximity_sensor`, `wakelock_plus`, `app_links`, `flutter_plugin_android_lifecycle` | AndroidX/Kotlin only | OK | none |
| `window_manager`, `desktop_drop`, `local_notifier`, `win32audio`, `super_clipboard` desktop parts | Desktop | No Android code or harmless | none |
| `androidx.core:core-telecom` 1.1.0, `desugar_jdk_libs` 2.1.4 | OS calls (#154), desugaring | OK | none |
| Flutter engine artifacts (storage.googleapis.com) | Flutter SDK | Allowed by policy ("Android SDK, Flutter SDK") | `srclibs: flutter@<tag>` |
| hollow_core via `rust_builder/cargokit` | Our Rust core, built from source by cargokit | OK; precedent: FluffyChat's `flutter_vodozemac` | Pin toolchain (2.7) |
| `rusqlite` `bundled-sqlcipher-vendored-openssl` + `openssl-src` | SQLCipher crypto | OK (compiled from source since Dec 26 2026) | none |
| `hollow_dpdf` (in repo) + DPDFNet-2 f16 weights | AI noise suppression | Source + weights in repo; weights Apache-2.0; policy silent (UNVERIFIED) | Disclose; fallback drop |
| `libwebp-sys2`, `ring`, `unsafe-libopus`, `symphonia`, `openmls`, `vodozemac`, `reqwest`/`rustls`/`webpki-roots`, `jni`, `socket2` | Rust crates from crates.io | OK (compiled from source; `ring` ships pregenerated asm, accepted widely) | none |
| `str0m`, `aws-lc-sys`, `toml` (forwarder) | Desktop only, target-scoped | Not built for Android | none |
| Fonts, Lucide icons | OFL, CC0, ISC | OK | none |
| `assets/sounds/*.wav` | "Free to use", no license file | **Risk: NonFreeAssets** | Get CC0/CC-BY in writing (2.6) |
| Logo and branding | README excludes them from the open-source license | **Risk: reviewer question** | Clarify license (2.6) |
| Proprietary SDKs: Play Core, in-app review, install referrer, ML Kit, analytics, crash reporting, ads, Google Fonts runtime fetching | none found (no SUSS match in plugin Gradle files; fonts are bundled; no telemetry package in `pubspec.lock`) | OK | none |

---

## 4. Anti-features

**Built Dec 26, 2026:** the gates of this section, all on `kFdroidBuild` (wiki `rules_platforms` "F-Droid build"). The update check left every Android build, and the F-Droid build asks before it fetches news and outage notices.

**The goal is no label at all (Vitalik, Dec 26, 2026), so Twitch is out too.** The F-Droid build never asks id.twitch.tv, api.twitch.tv or the shop's `/api/twitch`. A server that checks new members on Twitch is joined from Hollow on a computer linked to the same identity and then appears on the phone, like NSFW servers on iPhone; a connection an ordinary build left can only be disconnected; Access shows a server's Twitch check without its controls. Members still judge other people's credentials, which are signed and need no request.

**What a linked computer or a backup brings along counts too** (review of Dec 26, 2026). The database holds KLIPY favourites, recent GIFs and a personal KLIPY key, each a request waiting for a tap. This build shows only the person's own GIFs, never reads the key, and refuses in the two places that fetch. `test/fdroid_gates_test.dart` lists every call, HTTP client and web address in the app with its gate, so a new one fails until someone decides. A prepared tree built without `--dart-define=HOLLOW_FDROID=true` stops in Gradle.

**Link previews stay on (lead's decision, Dec 26, 2026).** Have this answer ready for a reviewer: while a person writes a message with a link in it, their own device opens that link to make the card. It is the page they typed, no Hollow server and no catalogue. Two sites go through another address: an X link asks `api.fxtwitter.com`, a TikTok link TikTok's own oEmbed service. The people who receive the message never open the link. Settings, Network has the switch and says "Your device opens the link to make the card, so that site sees your IP address". A clip in a received card loads only on a tap. If F-Droid still wants a label, off by default in this build is one line (`link_preview_settings_provider.dart`).

The current fdroiddata `config/antiFeatures.yml` defines exactly ten: Ads, DisabledAlgorithm, KnownVuln, NoSourceSince, NonFreeAdd, NonFreeAssets, NonFreeDep, NonFreeNet, Tracking, TetheredNet. UpstreamNonFree and NSFW are not in it.

| Anti-feature | Applies? | Why | How to avoid |
|---|---|---|---|
| Ads | No | None in the app | none |
| Tracking | **Possibly** | `newsProvider` calls `checkForUpdates()` at startup on every platform, so Android fetches `anonlisten.com/hollow/releases/manifest.json` even though only desktop can install updates. F-Droid's own example of Tracking is "checking for updates without your knowledge or permission". The signed `news.json`/`status.json` fetches carry no identifiers and are a lower risk. | Under `HOLLOW_FDROID`, skip the manifest check entirely. Mention the news/status feeds in the description. Optionally put them behind the existing Network settings. |
| NonFreeNet | **Yes, unless gated** | `shop.anonlisten.com` (the shop site lives in a private repo); Klipy GIF search through `hollow.anonlisten.com/gifs/` (Klipy's API is proprietary); IGDB game search and covers (`/igdb`, Twitch-owned and proprietary); FFZ emote search (`/ffz`, server code UNVERIFIED as open); Twitch sign-in and the shop's Twitch check. Element got NonFreeNet for just a button linking a proprietary integration manager. | Under `HOLLOW_FDROID`, hide shop surfaces, the GIF search tab, IGDB search in the showcase editor, FFZ import and the Twitch connection. Content received from other people still renders, because it arrives as peer WebP through the asset rail. |
| NonFreeAdd | **Possibly** | The shop sells artist art packs (`.hollowpack`) through a closed site | Same shop gate |
| NonFreeDep | No (after Firebase removal) | ntfy and other distributors are FOSS | none |
| NonFreeAssets | **Possibly** | Sounds without a license; branding wording | 2.6 |
| TetheredNet | No | The relay URL is a setting (`relayDomainProvider`, Network settings), the relay is MIT in `relay-uws/`, and `SELF_HOSTING.md` exists. The definition exempts apps with "a simple configuration option" pointing at a self-hostable server. | Say this in the description |
| KnownVuln | No | `fdroid update`'s check only reads `libcrypto*.so` and `libssl*.so` for an OpenSSL version string; our OpenSSL is static inside `libhollow_core.so` | Keep OpenSSL current anyway |
| DisabledAlgorithm | No | F-Droid signs with v2/v3 | none |
| NoSourceSince | No | none | none |

The existing gates do not fit F-Droid as they are. `ShopAvailability.prime()` treats any installer that is not a known store as a sideload (F-Droid's installer is `org.fdroid.fdroid`), so an F-Droid install would show the shop. And `AgeGate.prime()` derives its Android mode from the shop verdict. Under `HOLLOW_FDROID` the shop must be off while the age gate stays `phoneLocal`: F-Droid has no Apple 1.2 / Play-style rule, and this matches today's sideload behaviour. Both need an explicit `kFdroidBuild` branch rather than reusing `HOLLOW_STORE_BUILD`.

---

## 5. Build recipe sketch

### 5.1 Draft `metadata/com.anonlisten.hollow.yml` (fdroiddata)

**The draft is a file now (Dec 26 2026): `scripts/fdroid/com.anonlisten.hollow.yml`.** One block per ABI; its two steps call `scripts/fdroid/build.sh` in our repo, because F-Droid copies the last block for every new tag, so a changed step has to travel with the tag. `fdroid lint` passes against their current fdroiddata. The version numbers and the commit in it are placeholders until a tag holds these scripts.

Notes on the sketch:
- **Tags.** F-Droid gets full releases only (Vitalik, Dec 26 2026): `UpdateCheckMode` matches `v0.16.0-beta` and not a quick patch like `v0.12.2+1-beta`. A quick patch keeps the version name of the release it patches, so `binary:` would name the older APK. An urgent fix for F-Droid is a normal small version (0.16.1). `UpdateCheckData` reads code and name from `pubspec.yaml` (`0.14.3+64` gives name 0.14.3, code 64).
- **The property.** `prepare.sh` writes `hollow.fdroid=true` into `android/gradle.properties`.
- **`binary:`.** The recipe names one APK per ABI on our GitHub release, `v%v-beta/hollow-%v-fdroid-<abi>-android.apk`.
- **Changelogs.** F-Droid reads `changelogs/<versionCode>.txt` "literally". Conversations names each file after its highest ABI code (for example `4218704.txt`). For us that is `10 * c + 4`, or `+ 2` if x86_64 is dropped.

### 5.2 What the F-Droid variant changes in our repo

| File | Change |
|---|---|
| `scripts/fdroid/prepare.sh` (new) | Removes the `firebase_core`, `firebase_messaging`, `fvp` lines (and their comment blocks) from `pubspec.yaml`. Copies `lib/src/core/push/fcm_link_fdroid.dart` over `fcm_link.dart` and `video_backend_fdroid.dart` over `video_backend.dart`. Optionally drops the fvp block from `android/build.gradle.kts`. Idempotent; exits non-zero if any target line is missing, so a pubspec edit cannot silently ship Firebase. |
| `lib/src/core/push/fcm_link.dart` + `fcm_link_fdroid.dart` (new) | Every Firebase API call lives here (2.2) |
| `lib/main.dart`, `push_notification_service.dart`, `unified_push_service.dart`, `notification_settings_section.dart` | Call `FcmLink`; under `HOLLOW_FDROID` hide Google choices; fallback = no push |
| `lib/src/core/services/video_backend_fdroid.dart` (new) | `void registerVideoBackend() {}` |
| `lib/src/core/build_variant.dart` (new) | `const bool kFdroidBuild = bool.fromEnvironment('HOLLOW_FDROID');` |
| `shop_availability.dart`, `age_gate.dart` | `kFdroidBuild` gives shop off and age gate `phoneLocal` |
| `news_provider.dart` / `updater_provider.dart` | No manifest fetch when `kFdroidBuild` (and ideally on all of Android, since nothing there uses it) |
| GIF picker, showcase IGDB search, FFZ import, Twitch | Hidden when `kFdroidBuild` |
| `android/app/build.gradle.kts` | Remove the google-services plugin and Firebase deps from this file. `if (!project.hasProperty("hollow.fdroid")) apply(from = "play-services.gradle")`. Version code 10 x build + 0 for the website, + 1, 2, 4 per ABI under `hollow.fdroid`; there also no signing config, compressed native libraries (`useLegacyPackaging`). |
| `android/app/play-services.gradle` (new) | `apply plugin: 'com.google.gms.google-services'` + `firebase-bom` + `firebase-messaging`. Groovy, since a Kotlin script here crashes lint in every release build (wiki `rules_platforms`). |
| `android/settings.gradle.kts` | Keep `id("com.google.gms.google-services") version "4.4.2" apply false`. It matches no SUSS pattern, but `prepare.sh` can delete it for tidiness. |
| `rust/hollow_core/Cargo.toml` | Android-only `bundled-sqlcipher-vendored-openssl` (2.4 A). Optionally strip debuginfo for Android. |
| `rust/hollow_core/.cargo/android-openssl-headers/` | Deleted with the env plumbing in cargokit and BUILDING.md (Dec 26 2026) |
| `scripts/toolchain_pins.env` (new) | Every tool version the F-Droid build uses, Flutter's commit and the hash of Rust's release manifest; `test/toolchain_pins_guard_test.dart` holds the other places that name a version to it |
| CI (`ci.yml`) | A job that runs `prepare.sh` in a scratch checkout, then `flutter analyze`, `flutter build apk --debug --split-per-abi --target-platform android-arm64 --dart-define=HOLLOW_FDROID=true -Phollow.fdroid=true`, then `fdroid scanner` on the tree (fdroidserver image), and fails on any SUSS hit. This keeps main buildable as the F-Droid source every week. |

A Gradle `productFlavors { play; fdroid }` setup (Obtainium style, with Flutter's `default-flavor` in pubspec) would also work. It forces a flavor on every `flutter run` and changes output paths, while the Gradle property is invisible to normal builds. Prefer the property.

---

## 6. The store page (`fastlane/metadata/android/en-US/`)

**Built Dec 26, 2026.** F-Droid reads these files from the app repo at the tagged commit, and only from the latest release. `test/store_listing_guard_test.dart` holds the limits, because fdroidserver cuts a text that is too long without a word (title 50, summary 80, description 4000, changelog 500 characters).

| File | What it is |
|---|---|
| `title.txt`, `short_description.txt` | One plain line each, no dot at the end |
| `full_description.txt` | The approved App Store text, adapted: no Google service needed, UnifiedPush for wake-ups, members host the server, the relay can be your own (keeps TetheredNet off), what this build leaves out, that it installs over the website's version |
| `images/icon.png` | 512x512, the app's own tile, drawn by `scripts/make_app_icons.py` |
| `images/featureGraphic.png` | 1024x500, the approved header (mark, name, teal lines) |
| `images/phoneScreenshots/1.png` to `8.png` | 1080x2340, the approved captions over captures of the F-Droid release APK |
| `changelogs/<versionCode>.txt` | Written at the release, see 7.2 |

- **Bullets are "•" on lines of their own, never `<ul>`.** The website turns every newline into `<br>`, inside a list too; the app does not. Plain lines look the same in both. Headings are `<b>`. Allowed tags are in the guard.
- **What this build lacks is named in one paragraph only.** The guard refuses the shop, GIF search, Twitch and the like anywhere else in the text. A feature that joins or leaves the F-Droid build (`kFdroidBuild`) changes that paragraph and the guard's list.
- **The pictures** are made by `scripts/store_shots/` (its README says how to retake them): throwaway people on an Android emulator, plain vector art drawn for this repo. No commissioned art goes in here. A slide is retaken when the screen it shows changes.
- All of this is user-facing copy: `sepia`, plain words, no em dashes.
- Optional later: other locales (`fastlane/metadata/android/<locale>/`), `sevenInchScreenshots/`, `video.txt`.

---

## 7. Signing and reproducible builds

**Where we stand.** Every website APK up to 0.15 is signed with a machine-local Android **debug** keystore (cert SHA-256 `b18fce37...`, see `reference_android_debug_keystore_signing`; audit finding C-DIST-03), v2 only, minSdk 24. From 0.15.1 (the key ceremony, the release skill) every release APK is minSdk 28 and signed with APK Signature Scheme **v3 only** by a real release key, carrying a signed lineage from the debug key, so existing installs on Android 9+ update in place. Android 7 to 8.1 get no further update.

**Decision (Vitalik, Dec 11 2026): developer-signed, one signer everywhere.** Our download, IzzyOnDroid and F-Droid's reproducible developer-signed build all carry the release key, so users can move between the three sources without an uninstall (which on Hollow wipes the device identity and local DB).

Why v3 only: fdroidserver's `get_first_signer_certificate` (common.py) collects the v3 and the v2 certificate and refuses the APK ("APK signatures have different certificates") when they differ. A rotation that kept Android 7 to 8.1 would need v2 by the old key next to v3 by the new one, which both IzzyOnDroid and F-Droid refuse. Checked with fdroidserver 2.4.6 on test APKs: the v3-only rotated APK yields exactly one certificate, the release key's; the v2-old + v3-new layout yields none.

**The two F-Droid modes, for the record:**

| | F-Droid-signed (not chosen) | Developer-signed reproducible (chosen) |
|---|---|---|
| How | F-Droid builds, signs with its own per-app key | F-Droid builds, compares with our APK (`Binaries:`/`binary:`), publishes **ours** if identical apart from the signature; `AllowedAPKSigningKeys: <release cert sha256>` |
| Our work | None beyond the recipe | Per-ABI F-Droid-variant APKs built in an environment that matches F-Droid byte for byte: same Flutter commit, NDK r28c, Rust 1.99.1 with `--remap-path-prefix`, same `CARGO_HOME` and build path, `codegen-units = 1`, `--build-id=none`, zipalign page-size 16 (Obtainium uses `reproducible-apk-tools`). Everything Rust and C in a 100 MB native payload has to be deterministic. |
| On a mismatch | n/a | "F-Droid will skip publishing this version" |
| Switching source | Different signers: moving means uninstall + reinstall | Same key everywhere, so users move freely between GitHub, website, IzzyOnDroid and F-Droid |
| Google developer verification (enforcement began Sep 30, 2026 in BR/ID/SG/TH; wider in 2027) | F-Droid's open letter names its own signing of apps as a key problem; how F-Droid-signed apps fare is unresolved (UNVERIFIED for late 2026) | Our registered key covers the F-Droid copy too |
| versionCodes | Independent of ours | One scheme for both (Vitalik, Dec 26 2026): 10 x the build number, plus 0 for the website's APK and 1, 2, 4 for F-Droid's (0.16 with build 75: 750, and 751, 752, 754). The website changes with 0.16 (0.15.3 is 74). A phone can go from the website to F-Droid at any time, and back from the next website release on |

**What is left for the F-Droid listing.** The reproducible build is the long tail: Flutter + Rust + cargokit with a 60 MB Rust library, where one non-deterministic byte silently skips a release (painful at a weekly cadence, especially across protocol breaks). F-Droid's signature copy carries our v3 block with its lineage intact (7.1). Signing no longer blocks IzzyOnDroid either; what it still needs is in step 15 of section 8 (the F-Droid variant, per-ABI APKs, size).

### 7.1 Measured on Linux (Dec 26 2026)

`scripts/fdroid/build_apk.sh` builds the unsigned APKs in F-Droid's image (`fdroidserver:buildserver-trixie`) under `/home/vagrant/build/com.anonlisten.hollow`. `.github/workflows/fdroid.yml` compares that with the same build on other machines and with F-Droid's own `fdroid build --on-server` (fdroidserver master of Dec 16, source and APK scanner on, today's image instead of our pinned one).

| ABI | Size | Build | Version code | 4 against 2 CPUs | Clock 40 h ahead | `fdroid build` |
|---|---|---|---|---|---|---|
| armeabi-v7a | 62.8 MB | 18 to 26 min | 741 | identical | identical | identical |
| arm64-v8a | 67.0 MB | 19 to 34 min | 742 | identical | identical | identical |
| x86_64 | 69.7 MB | 20 to 32 min | 744 | identical | identical | identical |

Run 51974138501 of `hollow-testing`, compressed libraries, four equal builds of each ABI; the earlier runs with stored libraries were equal too. Signed with a throwaway key, our APK of run 51946500127 also passes fdroidserver's check against the APK its own tool built, for each ABI. F-Droid's limit is 120 min per ABI.

**Memory.** F-Droid's production VM has 30 CPUs and 65536 MB (`guestVagrantVmCpus`, `guestVagrantVmMemory` in `https://f-droid.org/repo/status/build.json`, build cycle that ended Dec 26 2026; the unit is the Vagrantfile's), and it ran the same fdroidserver commit we compared with. A build fits a 16 GB GitHub runner and dies in 8 and in 10 GB. With the 8 GB Gradle heap from `gradle.properties` the peak was 9 to 12.5 GB (file cache not counted); `build.sh` gives Gradle 3 GB in the F-Droid tree, which makes 8.6 to 10.6: rustc 2.8 to 4.4, the Gradle daemon 2.2 to 3.8, other Java processes 1 to 2.2, cargo 0.3. Samples were 5 s apart, so short peaks above that are likely. If a smaller machine ever has to do it, build the Rust library before Gradle starts (not built, not measured).

**Still unproven:** a build by F-Droid's production server itself, above all with its 30 CPUs (we compared 2 and 4); the recipe against the HOLLOW repository and a real tag (the runs used the test repo and its commit); `fdroid checkupdates` on our tags; the attestation, which only HOLLOW makes (7.2); the APK on a real phone. On an arm64 emulator (API 37), signed with a throwaway key, it starts, makes an identity, shows Home and opens a meeting, with hollow_core and WebRTC loaded from the unpacked libraries.

**The signature gets on.** fdroidserver's `verify_apks` (master of Dec 16) accepts our v3-only signature with a lineage: with throwaway keys on the arm64 APK above, signed from machine a and checked against machine b's build, and with the published 0.15.3 APK against its own unsigned build. It finds one signer, and the copied signature gives back our APK byte for byte (apksigner 31.0.2, 35.0.2, 36). One flipped byte is refused.

**What can make two builds differ, and what holds it:**

| Source | State |
|---|---|
| Absolute paths: cargo hashes them into symbols; about 900 cargo paths in `libhollow_core.so`, 182 in `libwebcrypto.so` (BoringSSL), one in `libapp.so` | F-Droid's own paths. Remapping alone was not enough (measured on a Mac) |
| OpenSSL's build date, the only date found inside the APK | `build.sh` sets `SOURCE_DATE_EPOCH` from the commit. fdroidserver's own value cannot be relied on: it can ask for the date before the source is cloned |
| Compiler and SDK versions | `scripts/toolchain_pins.env`, with a guard test over every place that names one |
| `'stable'` Rust in two vendored cargokit copies | `build.sh` writes the pinned version, in the F-Droid tree only |
| Ready-made libraries cargokit downloads when rustup is missing | rustup in the recipe, `use_precompiled_binaries: false` |
| JDK, perl, make, host gcc | F-Droid's image, pinned by digest for our build |
| CPU count, the day of the build, dex and zip order, zip dates, resources, library alignment | nothing to do: identical on 4 and 2 CPUs and on another date, zip dates are fixed at 1981, 16 KB alignment passes |
| Compressed libraries | the deflate of the JDK in F-Droid's image, which packs the dex files and resources too |
| Git revision | AGP writes only `NO_SUPPORTED_VCS_FOUND`, because `android/` is not the repository root |

**Size (Vitalik, Dec 26 2026): the native libraries are compressed, in the F-Droid build only.** `useLegacyPackaging` under `hollow.fdroid` also writes `extractNativeLibs="true"`, so Android unpacks them at install: a phone keeps the APK and 72 / 93 / 106 MB of libraries beside it (armv7, arm64, x86_64). The downloads were 95.9 / 117.2 / 129.9 MB before. The website's APK keeps them stored and 16 KB aligned. `zipalign -P 16` passes both. Stripping debug lines saves nothing: Gradle already strips them from the APK. The largest parts of the arm64 APK, unpacked, are `libhollow_core.so` 47.7 MB, Flutter's assets 18.9 MB, `libapp.so` 17.0 MB and WebRTC 12.3 MB.

**What equal builds do not prove.** All machines download from the same places, so a bad file there would be in every build alike. Held by a hash in our tree: Flutter (commit), Rust (the release manifest, which names the hash of every part), Gradle, WebRTC, F-Droid's image, pub and cargo packages (lock files). Not held by us: Flutter's engine and Dart SDK (named by the Flutter commit, no hash), the Maven packages besides WebRTC, the Android SDK, NDK and CMake, the Debian packages, and the Dart packages of cargokit's own build tool. A build machine of GitHub's that turned bad is only caught by a build elsewhere: `build_apk.sh` on an x86_64 Linux of our own, compared with the signed hash.

**First measurement: the Rust library (Dec 26 2026, track fdroid/openssl).** arm64 `libhollow_core.so` in release mode, cargokit's flags, on the Mac, five clean builds of one source (stripped size 47.9 MB, 5 to 6 minutes each):

| Built | Compared with | Result |
|---|---|---|
| directory A, `SOURCE_DATE_EPOCH` + path-remap flags | the same directory A, the same flags, later | **byte for byte identical**, debug info included |
| directory A, plain | directory B, plain | differ, `.text` included |
| directory A, `SOURCE_DATE_EPOCH` + remap flags | directory B, same flags | still differ, `.text` included |

- **The build is deterministic; the path is the input that moves it.** Sixteen codegen units are fine, and the linker writes no build id. But cargo hashes the absolute path of our path crates (`hollow_core`, `hollow_voice`, `hollow_dpdf`) into their symbol names, which reorders code; `--remap-path-prefix` cleans the strings and cannot undo that. So the release has to be built at the same absolute path F-Droid uses.
- **OpenSSL adds two things of its own,** both in one object file (`crypto/cversion.o`; the other 996 are identical once paths are mapped): `built on: <date>`, which follows `SOURCE_DATE_EPOCH`, and `compiler: <full path of clang> <flags>`, which follows the NDK's location. SQLCipher reads the version string, so the object is linked in.
- Also in the file: the Rust sysroot's path (`~/.rustup/toolchains/<name>-<host>/...`, so the host triple too) and `CARGO_HOME`.
- **Proposal:** build the F-Droid-variant release APK in a Linux container that copies F-Droid's layout (same source path, `CARGO_HOME`, rustup toolchain, NDK path), with `SOURCE_DATE_EPOCH` set to the commit's time (fdroidserver should do the same, UNVERIFIED). Then no remap flags are needed. Not measured yet: a Linux host against this Mac, armv7 and x86_64, and the rest of the APK (`libapp.so`, the other native libraries, resources).

### 7.2 Release day

Nothing between GitHub's machines and the signature is taken on trust: `fetch_release.ps1` refuses a run that is not green, not of `fdroid.yml`, not of HOLLOW or not of the commit checked out here, builds that differ, an APK of another package, version, code or ABI, and one GitHub has not attested for this workflow and commit. `android_sign_release.ps1` takes an F-Droid APK only with the hash the first script printed. A quick patch (+N) skips all of this.

0. Before the release commit: write `fastlane/metadata/android/en-US/changelogs/<code>.txt`, where the code is 10 x pubspec's build number + 4 (build 76 makes `764.txt`): F-Droid shows the file of the highest ABI code for all three APKs. At most 500 characters, plain lines, the few changes an Android user notices, taken from `changelog.txt` through `sepia`, nothing this build leaves out. The last line links to the release on GitHub for the rest. `flutter test test/store_listing_guard_test.dart`. F-Droid reads the file from the tag, so a later one is too late.
1. The commit the tag will name (today the "Publish" commit, the second of a release) is final and pushed to `main`. Its time is in the library, so an amended commit is another APK. A security release is public from this push on, before any APK is out: push when everything else is ready.
2. `gh workflow run fdroid.yml -R VitalikPro13/HOLLOW --ref main`, then `gh run list -R VitalikPro13/HOLLOW -w fdroid.yml -L 1` for the run id. About 40 minutes.
   - A job that died on a download: `gh run rerun <run> -R VitalikPro13/HOLLOW --failed`. The id stays the same.
   - A red Compare job is a real difference, never bad luck: read its report, do not run it again.
   - The recipe was wrong and the tag is already out (0.16.0: the blur's weights were not in `scanignore`): fix the recipe on a later commit with the same version, run with `-f tag=v<version>-beta` from that commit, and give `fetch_release.ps1` the same `-Tag`. The tag's source is built with the fixed recipe, as F-Droid does it.
3. In the checkout of that commit: `pwsh scripts/fdroid/fetch_release.ps1 <run> installer/Output/fdroid`. The folder must be new or empty. It downloads about 1 GB, leaves the three unsigned APKs and prints three commands. The files on GitHub live 7 days.
4. Vitalik runs the three commands in his own terminal. Each shows the hash, package, version, code and ABI before it asks for the password, and leaves `hollow-<version>-fdroid-<abi>-android.apk`.
5. Draft GitHub release `v<version>-beta`: add the three signed APKs beside the other assets, names unchanged. F-Droid's recipe spells out this address. The day `-beta` leaves our tags, `binary:` has to lose it too, here and in fdroiddata.
6. Push the signed tag on that same commit and publish the draft at once: F-Droid downloads our APK while it builds.
7. If `scripts/fdroid/com.anonlisten.hollow.yml` changed since the last release (other than versions), fdroiddata needs the same change by merge request before their next build: they build from their copy.
8. F-Droid finds the tag, builds, compares and publishes OUR APK. A difference means that version is skipped, without a message: look at their build monitor.

Rehearse with a test run: `pwsh scripts/fdroid/fetch_release.ps1 <run> <folder> -TestRepo VitalikPro13/hollow-testing`. Its files carry names the signing script refuses. The attestation exists only in HOLLOW, so run the workflow there once before the first release that needs it.

**Open item, investigate with the F-Droid work (Vitalik, Dec 11 2026): the old key keeps the PERMISSION capability in the lineage.** The key-rotation review asked for a lineage where the old debug key keeps only `installed-data` (permission, shared-uid, auth and rollback off). That broke every upgrade on API 28, 31 and 37 with `INSTALL_FAILED_DUPLICATE_PERMISSION ... redeclare permission com.anonlisten.hollow.DYNAMIC_RECEIVER_NOT_EXPORTED_PERMISSION`: AndroidX core declares that signature permission in our merged manifest (it protects receivers registered with `ContextCompat.registerReceiver(..., RECEIVER_NOT_EXPORTED)` below API 33), and Android 9+ lets the rotated APK redeclare it only if the old signer keeps the permission capability. So the shipped lineage keeps `installed-data` + `permission`; rollback, shared-uid and auth are off, and `Assert-AndroidLineage` (`scripts/android_signing.ps1`) refuses a lineage WITHOUT permission so the broken variant cannot ship.
- Residual: on Android 9 to 12 an app signed by the old debug key can be granted that permission and send broadcasts to Hollow's "not exported" dynamic receivers (Android 13+ enforces `RECEIVER_NOT_EXPORTED` itself). It needs the old keystore file; after the ceremony that file lives only in the backups (mini `~/.signing-backup-pc`, Vitalik's external drive), never on the PC's default debug-key path (runbook the release skill 4.5).
- Accepted for 0.15.1 by Vitalik; to be investigated together with the F-Droid build. Questions: which of our receivers (and which plugins') rely on that permission below 33; whether the declaration can be dropped or renamed (`tools:node="remove"` plus the receivers registered another way) without leaving them exported; and whether a later lineage update can then turn the capability off for the old key. Prove any change with the API 28/31/37 upgrade run from runbook §8.

---

## 8. Step-by-step plan, now to listed

1. **Decide** the two open choices: (a) DECIDED Dec 26 2026: the shop, Klipy, IGDB, FFZ and Twitch are gated out of the F-Droid build, which aims for no label; (b) signing: DECIDED Dec 11 2026, developer-signed reproducible with the release key (section 7).
2. **Licensing hygiene:** written CC0/CC-BY for the sounds from Rong-Yao plus `assets/sounds/LICENSE`; branding license wording; SPDX id for the app.
3. **OpenSSL from source** (2.4 A) and deletion of the committed `libcrypto.a`. DONE Dec 26 2026; the next Android release proves it.
4. **Firebase isolation:** `FcmLink` + stub, Gradle split into `play-services.gradle`, UI and fallback gates. Prove the Play/website APK still gets FCM pushes on a phone and the stub build still gets UnifiedPush pushes (ntfy) on a phone, both ways (smoke both directions after a fresh join).
5. **fvp removal** for the F-Droid build (stub), and decide whether the website APK drops MDK too.
6. **`HOLLOW_FDROID` gates:** shop off, age gate `phoneLocal`, no manifest fetch, NonFreeNet features off (per step 1).
7. **Build plumbing:** done Dec 26 2026: `scripts/toolchain_pins.env`, `scripts/fdroid/` (`prepare.sh`, `build.sh`, `build_apk.sh`), the version code per ABI under `hollow.fdroid`. Native libraries are compressed in this build only (7.1).
8. **CI job:** `.github/workflows/fdroid.yml` builds, scans and compares; it runs on the test repo (`ci_remote.sh ... --fdroid`) or by hand on the release commit, not on every push to main (about 40 min, up to 13 runners at once).
9. **Fastlane metadata:** done Dec 26 2026 (section 6). Each release adds its changelog file (7.2, step 0).
10. **Tag a release** containing all of the above (for example v0.15.x-beta).
11. **Local recipe run** in the fdroidserver buildserver container: `fdroid readmeta`, `fdroid rewritemeta com.anonlisten.hollow`, `fdroid checkupdates --allow-dirty com.anonlisten.hollow`, `fdroid lint com.anonlisten.hollow`, `fdroid build -v -l com.anonlisten.hollow`. Measure build time per ABI against the 7200 s default (raise with `timeout:` if needed) and watch Gradle heap.
12. **Merge request** to gitlab.com/fdroid/fdroiddata from a branch named `com.anonlisten.hollow`, commit and merge request titled "New app: Hollow" (their form, read Dec 30 2026), with MaintainerNotes as in 5.1. Their form also wants the full commit hash in every `commit:`, not the tag our draft names, and only the newest version in the file. The author opens it himself. Developers are expected to open the MR themselves. An RFP issue on gitlab.com/fdroid/rfp waits for a volunteer packager and is slower. Answer reviewer questions quickly. Review typically takes weeks (UNVERIFIED: no published SLA).
13. **After merge:** "about 24 to 48 hours" to publish (Quick Start Guide). From then on every matching tag auto-updates. Watch the F-Droid build monitor after each release, and give F-Droid users the same "update" message the status feed gives others.
14. **Operations:** F-Droid users get each release days after our tag (UNVERIFIED lag: build cycle plus signing). Relay deploys that break the wire format (like 0.14) need a compatibility window at least that long, or F-Droid users get cut off. Note this in the `release` skill.
15. **Optional, in parallel:**
    - Our own F-Droid repo on anonlisten.com (`fdroid update` with our key), carrying the same F-Droid-variant APKs. Listed in a day, no review, users add the repo URL. This mirrors what we already do for Flatpak.
    - **IzzyOnDroid** as an interim. It needs per-ABI APKs on GitHub releases, a release key (done with 0.15.1: v3 only, one signer), "no proprietary components" (so the F-Droid variant, not today's APK), and fits under its 30 MB-per-app rule of thumb only with an exception (we are at about 100 MB per ABI). It scans for trackers and runs its own reproducible-build checks. Not easier than F-Droid for us until the size is fixed.

---

## 9. Sources

F-Droid documentation:
- Inclusion Policy: https://f-droid.org/en/docs/Inclusion_Policy/
- Submitting to F-Droid Quick Start Guide: https://f-droid.org/en/docs/Submitting_to_F-Droid_Quick_Start_Guide/
- Build Metadata Reference: https://f-droid.org/en/docs/Build_Metadata_Reference/
- Anti-Features: https://f-droid.org/en/docs/Anti-Features/
- Reproducible Builds: https://f-droid.org/en/docs/Reproducible_Builds/
- All About Descriptions, Graphics, and Screenshots: https://f-droid.org/en/docs/All_About_Descriptions_Graphics_and_Screenshots/
- "Maven Central is not as free as it looks" (Jul 22, 2022): https://f-droid.org/en/2022/07/22/maven-central.html
- "Reproducible builds, signing keys, and binary repos" (Sep 3, 2023): https://f-droid.org/en/2023/09/03/reproducible-builds-signing-keys-and-binary-repos.html
- Open letter opposing Android developer verification (Feb 24, 2026): https://f-droid.org/2026/02/24/open-letter-opposing-developer-verification.html

fdroidserver and fdroiddata:
- Scanner (allowed repos, binary rules, lockfile rule): https://gitlab.com/fdroid/fdroidserver/-/raw/master/fdroidserver/scanner.py
- Build timeout default 7200 s: https://gitlab.com/fdroid/fdroidserver/-/raw/master/fdroidserver/build.py
- KnownVuln check: https://gitlab.com/fdroid/fdroidserver/-/raw/master/fdroidserver/update.py
- SUSS signatures: https://fdroid.gitlab.io/fdroid-suss/suss.json
- Anti-features config: https://gitlab.com/fdroid/fdroiddata/-/raw/master/config/antiFeatures.yml
- Categories config: https://gitlab.com/fdroid/fdroiddata/-/raw/master/config/categories.yml
- FluffyChat recipe: https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/chat.fluffy.fluffychat.yml ; its lock at the built commit: https://raw.githubusercontent.com/krille-chan/fluffychat/6bad490e63759f45a9ca0c08f4689d519abe72a9/pubspec.lock ; flutter_webrtc 1.6.3 Android Gradle (pub.dev archive) ; F-Droid page: https://f-droid.org/en/packages/chat.fluffy.fluffychat/
- Obtainium recipe (Flutter `fdroid` flavor, per-ABI, reproducible): https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/dev.imranr.obtainium.fdroid.yml ; its Gradle: https://raw.githubusercontent.com/ImranR98/Obtainium/main/android/app/build.gradle.kts
- Conversations recipe: https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/eu.siacs.conversations.yml ; its WebRTC dep: https://codeberg.org/iNPUTmice/Conversations/raw/branch/master/build.gradle ; changelog naming: https://codeberg.org/iNPUTmice/Conversations/src/branch/master/fastlane/metadata/android/en-US/changelogs
- Jitsi Meet recipe (MaintainerNotes on WebRTC): https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/org.jitsi.meet.yml
- Element (NonFreeNet precedent): https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/im.vector.app.yml ; Threema Libre (NonFreeNet + TetheredNet): https://gitlab.com/fdroid/fdroiddata/-/raw/master/metadata/ch.threema.app.libre.yml
- srclibs used: https://gitlab.com/fdroid/fdroiddata/-/raw/master/srclibs/flutter.yml , https://gitlab.com/fdroid/fdroiddata/-/raw/master/srclibs/OpenSSL.yml , https://gitlab.com/fdroid/fdroiddata/-/raw/master/srclibs/rustup.yml
- fdroiddata issue #2064 "webrtc - how to proceed?": https://gitlab.com/fdroid/fdroiddata/-/issues/2064
- fdroid/admin #364 "Freed By F-Droid - upload artefacts to maven": https://gitlab.com/fdroid/admin/-/issues/364

Forum and other projects:
- "How to use WebRTC with a patch?" (Jul 2024): https://forum.f-droid.org/t/how-to-use-webrtc-with-a-patch/26752
- Nextcloud Talk #2972: https://github.com/nextcloud/talk-android/issues/2972
- Threnody #86 (prebuilt LiveKit jar not usable, calls dropped for F-Droid): https://github.com/larrydewey/threnody/pull/86
- Flutter per-ABI builds on F-Droid: https://forum.f-droid.org/t/does-f-droid-allow-building-architecture-specific-apks/16734
- webrtc-sdk Android POM (BSD-3): https://repo1.maven.org/maven2/io/github/webrtc-sdk/android/144.7559.01/android-144.7559.01.pom
- gclient sync hang: https://issues.webrtc.org/issues/42230602
- MDK SDK licensing: https://github.com/wang-bin/mdk-sdk (wiki, licensing section)
- openssl-src Android target mapping: https://github.com/alexcrichton/openssl-src-rs/blob/main/src/lib.rs
- IzzyOnDroid inclusion policy: https://izzyondroid.org/docs/general/AppInclusionPolicy/
- F-Droid search for name clashes (no app named Hollow): https://search.f-droid.org/?q=hollow
- Android developer verification coverage: https://android.gadgethacks.com/news/how-android-sideloading-verification-rules-affect-f-droid-and-privacy-tools/

Repo evidence (this checkout): `pubspec.yaml`, `pubspec.lock`, `android/app/build.gradle.kts`, `android/build.gradle.kts`, `android/settings.gradle.kts`, `android/gradle.properties`, `packages/flutter_webrtc/android/build.gradle`, `rust/hollow_core/Cargo.toml`, `rust/hollow_core/cargokit.yaml`, `rust/hollow_dfn/Cargo.toml`, `rust/hollow_core/.cargo/android-openssl-headers/README.md`, `rust_builder/cargokit/build_tool/lib/src/{android_environment,builder}.dart`, `lib/main.dart`, `lib/src/core/services/{push_notification_service,unified_push_service,video_backend}.dart`, `lib/src/core/{shop_availability,age_gate,android_platform}.dart`, `lib/src/core/providers/{updater_provider,news_provider,status_provider}.dart`, `BUILDING.md`, `README.md`; the central directory of the v0.14.3-beta release APK (read by HTTP range request); GitHub issue #56.
