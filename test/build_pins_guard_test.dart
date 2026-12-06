import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// CI guard: the native binaries Hollow takes from outside the repo stay pinned.
///
/// ffmpeg (decodes peer media after a tap), the Windows OpenSSL libcrypto
/// (SQLCipher), the Windows mdk DLLs and the Android WebRTC AAR (peer audio and
/// video) are fetched or copied at build time. Each is pinned by SHA-256, refused on a mismatch, and
/// recorded in the signed release provenance. mdk has its own guard
/// (`mdk_pin_guard_test.dart`).
void main() {
  String read(String path) {
    final f = File(path);
    expect(f.existsSync(), isTrue, reason: '$path missing (run from the root)');
    return f.readAsStringSync().replaceAll('\r\n', '\n');
  }

  List<List<String>> pinLines(String text) => text
      .split('\n')
      .map((l) => l.trim())
      .where((l) => l.isNotEmpty && !l.startsWith('#'))
      .map((l) => l.split(RegExp(r'\s+')))
      .toList();

  test(
    'every ffmpeg pin is one https URL with a SHA-256, ours for Windows',
    () {
      final pins = pinLines(read('third_party/ffmpeg/ffmpeg_pins.txt'));
      final platforms = pins.map((p) => p.first).toList();
      expect(platforms.toSet(), {
        'win-x64',
        'macos-arm64',
        'macos-x64',
        'linux-x64',
      });
      expect(
        platforms,
        hasLength(platforms.toSet().length),
        reason: 'a platform pinned twice',
      );
      for (final p in pins) {
        expect(
          p,
          hasLength(3),
          reason: '${p.first}: <platform> <sha256> <url>',
        );
        expect(
          p[1],
          matches(RegExp(r'^[0-9a-f]{64}$')),
          reason: '${p.first} digest',
        );
        expect(p[2], startsWith('https://'), reason: '${p.first} url');
        expect(
          p[2],
          isNot(contains('latest')),
          reason: '${p.first} url floats',
        );
      }
      final win = pins.firstWhere((p) => p.first == 'win-x64');
      expect(
        win[2],
        startsWith('https://github.com/VitalikPro13/HOLLOW/releases/download/'),
        reason: 'the only ffmpeg Hollow ships is our own minimal build',
      );
    },
  );

  test('the fetch scripts read the pins and have no other source', () {
    final ps1 = read('scripts/fetch_ffmpeg.ps1');
    final sh = read('scripts/fetch_ffmpeg.sh');
    for (final (name, src) in [
      ('fetch_ffmpeg.ps1', ps1),
      ('fetch_ffmpeg.sh', sh),
    ]) {
      expect(src, contains('ffmpeg_pins.txt'), reason: name);
      expect(
        RegExp(r'https?://[a-z0-9-]+\.[a-z0-9.-]+').allMatches(src),
        isEmpty,
        reason:
            '$name names a download URL of its own; it belongs in ffmpeg_pins.txt',
      );
      expect(src.toLowerCase(), isNot(contains('gyan')), reason: name);
    }
    // A wrong digest deletes the download before it can take the vendor name.
    expect(ps1, contains(r'Remove-Item -LiteralPath $part -Force'));
    expect(ps1, contains(r'$got -ne $Sha256'));
    expect(sh, contains(r'"${GOT}" != "${SHA256}"'));
  });

  test(
    'the Windows build bundles only the pinned ffmpeg and libcrypto, no libssl',
    () {
      final cmake = read('windows/CMakeLists.txt');
      final pin = cmake.indexOf('third_party/ffmpeg/ffmpeg_pin.cmake');
      expect(pin, isNot(-1));
      expect(
        pin,
        lessThan(cmake.indexOf('add_subdirectory("runner")')),
        reason: 'the runner reads HOLLOW_FFMPEG_EXE',
      );
      expect(cmake, contains('third_party/openssl/openssl_win64_pin.cmake'));
      expect(cmake, isNot(contains('libssl')));
      expect(
        cmake,
        isNot(contains('vendor/ffmpeg')),
        reason: 'only via HOLLOW_FFMPEG_EXE',
      );
      expect(
        read('windows/runner/CMakeLists.txt'),
        isNot(contains('vendor/ffmpeg')),
      );
      // A digest off the pin stops the configure; it never just warns.
      expect(
        read('third_party/ffmpeg/ffmpeg_pin.cmake'),
        matches(
          RegExp(
            r'file\(SHA256 "\$\{_hollow_ffmpeg_src\}" _hollow_ffmpeg_got\)\s*'
            r'if\(NOT "\$\{_hollow_ffmpeg_got\}" STREQUAL "\$\{_hollow_ffmpeg_sha256\}"\)\s*'
            r'message\(FATAL_ERROR',
          ),
        ),
      );
      expect(
        read('third_party/openssl/openssl_win64_pin.cmake'),
        matches(
          RegExp(
            r'file\(SHA256 "\$\{HOLLOW_LIBCRYPTO_DLL\}" _hollow_ossl_got\)\s*'
            r'if\(NOT "\$\{_hollow_ossl_got\}" STREQUAL "\$\{_hollow_ossl_sha256\}"\)\s*'
            r'message\(FATAL_ERROR',
          ),
        ),
      );
      final osPins = pinLines(
        read('third_party/openssl/openssl_win64_pin.txt'),
      );
      expect(osPins, hasLength(1));
      expect(osPins.single[0], matches(RegExp(r'^\d+\.\d+\.\d+$')));
      expect(osPins.single[1], matches(RegExp(r'^[0-9a-f]{64}$')));
    },
  );

  test('the release script checks the pins before it signs or packs', () {
    final src = read('scripts/build_release.ps1');
    final check = src.indexOf(r'Assert-ReleasePins $releaseDir $repo');
    expect(check, isNot(-1));
    expect(
      src.indexOf(". (Join-Path \$PSScriptRoot 'release_pins_guard.ps1')"),
      allOf(isNot(-1), lessThan(check)),
    );
    expect(
      check,
      lessThan(src.indexOf("'sign_release.ps1') -Path \$releaseDir")),
    );
  });

  test('the release builds the share audio capturer and ships that build',
      () {
    // #185: flutter build only copies whatever capturer build it finds.
    final src = read('scripts/build_release.ps1');
    final build = src.indexOf("'build_screen_audio.ps1')");
    expect(build, isNot(-1));
    expect(build, lessThan(src.indexOf("'flutter_win.ps1') build windows")));
    final check = src.indexOf(r'Assert-CapturerCurrent $releaseDir $repo');
    expect(check, isNot(-1));
    expect(
      check,
      lessThan(src.indexOf("'sign_release.ps1') -Path \$releaseDir")),
    );
    expect(
      read('scripts/build_screen_audio.ps1'),
      contains(r'if ($LASTEXITCODE -ne 0)'),
      reason: 'a failed build must not report the previous exe',
    );
  });

  test('Gradle verifies the WebRTC AAR the fork asks for', () {
    final gradle = read('packages/flutter_webrtc/android/build.gradle');
    final xml = read('android/gradle/verification-metadata.xml');
    final webrtc = RegExp(
      r"implementation 'io\.github\.webrtc-sdk:android:([^']+)'",
    ).firstMatch(gradle)!.group(1)!;
    final c = RegExp(
      '<component group="io\\.github\\.webrtc-sdk" name="android" '
      'version="${RegExp.escape(webrtc)}">(.*?)</component>',
      dotAll: true,
    ).firstMatch(xml);
    expect(c, isNotNull, reason: 'webrtc-sdk $webrtc has no verified component');
    final digests = RegExp(
      r'<artifact name="([^"]+)">\s*<sha256 value="([0-9a-f]{64})"',
    ).allMatches(c!.group(1)!).map((m) => m.group(1)!).toSet();
    expect(digests, {'android-$webrtc.aar', 'android-$webrtc.pom'});
    expect(xml, contains('<verify-metadata>true</verify-metadata>'));
    final trusts = RegExp(
      r'<trust ([^/]*)/>',
    ).allMatches(xml).map((m) => m.group(1)!).toList();
    expect(trusts, [
      r'group="^(?!io[.]github[.]webrtc-sdk$).*$" regex="true"',
    ], reason: 'only the trust that leaves the WebRTC group verified');
  });

  test('audioswitch is vendored source: no JitPack, no binary', () {
    const fork = 'packages/flutter_webrtc/android';
    final gradle = read('$fork/build.gradle');
    for (final f in [
      '$fork/build.gradle',
      'android/build.gradle.kts',
      'android/settings.gradle.kts',
      'android/app/build.gradle.kts',
    ]) {
      expect(read(f).toLowerCase(), isNot(contains('jitpack.io')), reason: f);
    }
    expect(gradle, isNot(contains('com.github.davidliu')));
    final src = Directory('$fork/src/main/java/com/twilio/audioswitch');
    final kt = src
        .listSync(recursive: true)
        .whereType<File>()
        .where((f) => f.path.endsWith('.kt'));
    expect(kt.length, 25, reason: 'the 25 sources of audioswitch 89582c47');
    expect(
      src.listSync(recursive: true).whereType<File>().where(
            (f) => RegExp(r'\.(aar|jar|class|so)$').hasMatch(f.path),
          ),
      isEmpty,
    );
    expect(
      read('$fork/third_party/audioswitch/LICENSE.txt'),
      contains('Apache License'),
    );
    expect(
      read('$fork/third_party/audioswitch/README.md'),
      contains('89582c47c9a04c62f90aa5e57251af4800a62c9a'),
    );
    // Its own manifest's permissions, merged unchanged.
    final manifest = read('$fork/src/main/AndroidManifest.xml');
    expect(
      manifest,
      contains(
        '<uses-permission android:name="android.permission.BLUETOOTH" '
        'android:maxSdkVersion="30" />',
      ),
    );
    expect(
      manifest,
      contains(
        '<uses-permission android:name="android.permission.MODIFY_AUDIO_SETTINGS" />',
      ),
    );
  });

  test('the Windows mdk DLL pins come from the archive mdk_pin.cmake pins', () {
    final cmake = read('third_party/mdk/mdk_pin.cmake');
    final version = RegExp(
      r'set\(HOLLOW_MDK_VERSION "([0-9.]+)"\)',
    ).firstMatch(cmake)!.group(1)!;
    final win = RegExp(
      r'if\(WIN32\)\s*set\(_hollow_mdk_asset "[^"]+"\)\s*'
      r'set\(_hollow_mdk_file "[^"]+"\)\s*set\(_hollow_mdk_sha256 "([0-9a-f]{64})"\)',
    ).firstMatch(cmake)!.group(1)!;
    final pins = pinLines(read('third_party/mdk/mdk_windows_x64_dlls.txt'));
    expect(pins.first, ['archive', version, win]);
    final dlls = pins.skip(1).toList();
    expect(dlls.map((p) => p.first).toSet(), hasLength(dlls.length));
    expect(dlls.map((p) => p.first), contains('mdk.dll'));
    for (final p in dlls) {
      expect(p, hasLength(2));
      expect(p[0], endsWith('.dll'));
      expect(p[1], matches(RegExp(r'^[0-9a-f]{64}$')));
    }
  });

  test('an upgrade removes what older releases shipped and nothing loads', () {
    final iss = read('installer/hollow.iss');
    final updater = read('rust/hollow_core/src/api/updater.rs');
    for (final dll in ['libssl-3-x64.dll', 'ffmpeg-8.dll']) {
      expect(iss, contains('Type: files; Name: "{app}\\$dll"'), reason: dll);
      expect(
        RegExp(
          r'const RETIRED_BESIDE_EXE: &\[&str\] = &\[([^\]]*)\]',
        ).firstMatch(updater)!.group(1),
        contains('"$dll"'),
        reason: dll,
      );
    }
    final pinned = pinLines(
      read('third_party/mdk/mdk_windows_x64_dlls.txt'),
    ).map((p) => p.first);
    expect(pinned, isNot(contains('ffmpeg-8.dll')));
  });

  test(
    'the provenance is signed under its own name and goes up before the manifest',
    () {
      final src = read('scripts/sign_manifest.ps1');
      final sign = src.indexOf(
        r'feed-sign $provenance --feed provenance --key $keyPath --artifacts $LocalDir',
      );
      expect(sign, isNot(-1));
      final provUp = src.indexOf(r'scp -q $provenance ');
      final manifestUp = src.indexOf(r'scp -q $manifest ');
      expect(provUp, allOf(isNot(-1), lessThan(manifestUp)));
      final prov = read('scripts/release_provenance.py');
      for (final pin in [
        'third_party/ffmpeg/ffmpeg_pins.txt',
        'third_party/openssl/openssl_win64_pin.txt',
        'android/gradle/verification-metadata.xml',
        'third_party/mdk/mdk_windows_x64_dlls.txt',
      ]) {
        expect(prov, contains(pin));
      }
      // A release always signs its statement; only a patch manifest may skip
      // it, and the refusal comes before anything is hashed or signed.
      final refuse = src.indexOf(
        r'if ($SkipProvenance -and $patches.Count -eq 0) {',
      );
      expect(refuse, allOf(isNot(-1), lessThan(src.indexOf("'fill-hashes'"))));
      // A patch signs hollow-X.Y.Z-bN.provenance.json, which build_release names.
      expect(src, contains(r'$tag = "$latest-b$([int]$entry.build)"'));
      expect(
        read('scripts/build_release.ps1'),
        contains(r'$Tag = if ($AppBuild -gt 0) { "$Version-b$AppBuild" }'),
      );
    },
  );
}
