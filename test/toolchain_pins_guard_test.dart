import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// CI guard: the Flutter and Android build-tool pins move together.
///
/// The versions live in scripts/toolchain_pins.env, which the F-Droid build
/// reads, and in the files that name them on their own (CI, the Apple release
/// workflow, the test repo's workflow, pubspec's lower bound, BUILDING.md, the
/// F-Droid recipe); a bump that misses one builds a release with another SDK. The Android rules pin what Gradle 9 / AGP 9
/// break silently (wiki `rules_platforms` "Android build").
void main() {
  String read(String path) {
    final f = File(path);
    expect(f.existsSync(), isTrue, reason: '$path missing (run from the root)');
    return f.readAsStringSync().replaceAll('\r\n', '\n');
  }

  String one(RegExp re, String text, String what) {
    final m = re.firstMatch(text);
    expect(m, isNotNull, reason: 'no $what found');
    return m!.group(1)!;
  }

  List<int> version(String v) => v.split('.').map(int.parse).toList();

  int compare(String a, String b) {
    final x = version(a), y = version(b);
    for (var i = 0; i < 3; i++) {
      final d = (i < x.length ? x[i] : 0) - (i < y.length ? y[i] : 0);
      if (d != 0) return d;
    }
    return 0;
  }

  test(
    'one Flutter version in CI, the Apple workflow, pubspec and BUILDING.md',
    () {
      final ci = read('scripts/ci_install_flutter.sh');
      final ciVersion = one(
        RegExp(r'^FLUTTER_VERSION=(\S+)$', multiLine: true),
        ci,
        'CI pin',
      );
      expect(
        RegExp(r'^FLUTTER_SHA256=[0-9a-f]{64}$', multiLine: true).hasMatch(ci),
        isTrue,
        reason: 'the CI archive needs its SHA-256 pin',
      );

      final apple = read('.github/workflows/release-apple.yml');
      expect(
        one(RegExp(r'FLUTTER_VERSION: "([^"]+)"'), apple, 'Apple pin'),
        ciVersion,
      );
      expect(
        RegExp(r'FLUTTER_COMMIT: [0-9a-f]{40}\n').hasMatch(apple),
        isTrue,
        reason: 'the Apple workflow checks the tag against a full commit',
      );

      final pubspec = read('pubspec.yaml');
      expect(
        one(
          RegExp(r'^  flutter: ">=([0-9.]+)"$', multiLine: true),
          pubspec,
          'pubspec flutter bound',
        ),
        ciVersion,
        reason: 'pubspec must refuse an SDK older than the pinned one',
      );

      expect(read('BUILDING.md'), contains('stable channel, $ciVersion'));
    },
  );

  test('every place that names a build tool agrees with the pins file', () {
    final pins = {
      for (final m in RegExp(r'^([A-Z0-9_]+)=(\S+)$', multiLine: true)
          .allMatches(read('scripts/toolchain_pins.env')))
        m.group(1)!: m.group(2)!,
    };
    expect(pins.keys, [
      'FLUTTER_VERSION',
      'FLUTTER_COMMIT',
      'RUST_VERSION',
      'RUST_MANIFEST_SHA256',
      'NDK_VERSION',
      'CMAKE_VERSION',
    ]);

    expect(pins['RUST_MANIFEST_SHA256'], matches(RegExp(r'^[0-9a-f]{64}$')));
    expect(
      read('android/gradle/wrapper/gradle-wrapper.properties'),
      contains(RegExp(r'\ndistributionSha256Sum=[0-9a-f]{64}\n')),
      reason: 'gradle.org/release-checksums lists the hash of each version',
    );

    final apple = read('.github/workflows/release-apple.yml');
    expect(
      one(
        RegExp(r'^FLUTTER_VERSION=(\S+)$', multiLine: true),
        read('scripts/ci_install_flutter.sh'),
        'CI pin',
      ),
      pins['FLUTTER_VERSION'],
    );
    expect(
      one(RegExp(r'FLUTTER_COMMIT: ([0-9a-f]{40})\n'), apple, 'Apple commit'),
      pins['FLUTTER_COMMIT'],
    );
    for (final path in [
      '.github/workflows/release-apple.yml',
      '.github/workflows/ci.yml',
      'scripts/ci_remote/suite.yml',
    ]) {
      expect(
        one(RegExp(r'HOLLOW_RUST_TOOLCHAIN: "([^"]+)"'), read(path), path),
        pins['RUST_VERSION'],
        reason: path,
      );
    }
    expect(read('BUILDING.md'), contains('NDK ${pins['NDK_VERSION']},'));

    // The Gradle build takes the NDK from the Flutter SDK running this test.
    final sdk = Platform.environment['FLUTTER_ROOT'];
    if (sdk != null) {
      expect(
        one(
          RegExp(r'val ndkVersion: String = "([^"]+)"'),
          read(
            '$sdk/packages/flutter_tools/gradle/src/main/kotlin/FlutterExtension.kt',
          ),
          'ndkVersion of the Flutter SDK',
        ),
        pins['NDK_VERSION'],
      );
    }
  });

  test('Android build tools meet Flutter 3.50 and stay below AGP 10', () {
    final settings = read('android/settings.gradle.kts');
    final agp = one(
      RegExp(r'id\("com\.android\.application"\) version "([0-9.]+)"'),
      settings,
      'AGP version',
    );
    final kgp = one(
      RegExp(r'id\("org\.jetbrains\.kotlin\.android"\) version "([0-9.]+)"'),
      settings,
      'KGP version',
    );
    final gradle = one(
      RegExp(r'gradle-([0-9.]+)-(?:all|bin)\.zip'),
      read('android/gradle/wrapper/gradle-wrapper.properties'),
      'Gradle version',
    );
    expect(compare(agp, '9.1.1'), greaterThanOrEqualTo(0), reason: 'AGP $agp');
    expect(version(agp).first, lessThan(10), reason: 'Flutter refuses AGP 10');
    expect(compare(kgp, '2.4.10'), greaterThanOrEqualTo(0), reason: 'KGP $kgp');
    expect(
      compare(gradle, '9.3.1'),
      greaterThanOrEqualTo(0),
      reason: 'Gradle $gradle',
    );
  });

  test('built-in Kotlin stays off while a vendored plugin applies KGP', () {
    final appliesKgp =
        [
              'packages/flutter_webrtc/android/build.gradle',
              'packages/desktop_drop/android/build.gradle',
            ]
            .where((p) => File(p).existsSync())
            .where(
              (p) => RegExp(
                r"apply plugin: '(kotlin-android|org\.jetbrains\.kotlin\.android)'",
              ).hasMatch(read(p)),
            );
    if (appliesKgp.isEmpty) return;
    final props = read('android/gradle.properties');
    expect(
      props,
      contains('\nandroid.builtInKotlin=false\n'),
      reason: 'AGP 9 built-in Kotlin fails ${appliesKgp.join(', ')}',
    );
    expect(props, contains('\nandroid.newDsl=false\n'));
  });

  // What Gradle loads for each Android plugin: its build script and every
  // script that applies, wherever pub put the package (pub cache, or a vendored
  // copy under packages/). The app's own scripts are left out: they define the
  // shim.
  List<String> pluginGradleScripts() {
    final config = File('.dart_tool/package_config.json');
    expect(
      config.existsSync(),
      isTrue,
      reason: 'run `flutter pub get` first: the scan reads package_config',
    );
    final base = config.absolute.uri;
    final packages =
        (jsonDecode(config.readAsStringSync())
                as Map<String, dynamic>)['packages']
            as List<dynamic>;
    final app = Directory.current.absolute.uri;
    final scripts = <String>[];
    for (final p in packages.cast<Map<String, dynamic>>()) {
      final rootUri = p['rootUri'] as String;
      final root = base.resolve(rootUri.endsWith('/') ? rootUri : '$rootUri/');
      if (root.toFilePath() == app.toFilePath()) continue;
      for (final name in ['build.gradle', 'build.gradle.kts']) {
        final script = File.fromUri(root.resolve('android/$name'));
        if (!script.existsSync()) continue;
        scripts.add(script.path);
        final applied = RegExp(
          r'''apply\s*\(?\s*from\s*[:=]\s*["']([^"']+)["']''',
        );
        for (final m in applied.allMatches(script.readAsStringSync())) {
          final target = File.fromUri(script.uri.resolve(m.group(1)!));
          expect(
            target.existsSync(),
            isTrue,
            reason: '${script.path} applies ${m.group(1)}, not found',
          );
          scripts.add(target.path);
        }
      }
    }
    return scripts;
  }

  test('Gradle 9 answers every plugin script that calls project.exec', () {
    final scripts = pluginGradleScripts();
    // Our cargokit and the two pub copies must be in what the scan reads, or a
    // moved package would switch the check off without a word.
    for (final copy in [
      'rust_builder/cargokit/gradle/plugin.gradle',
      'super_native_extensions',
      'irondash_engine_context',
    ]) {
      expect(
        scripts.any(
          (s) =>
              s.replaceAll(r'\', '/').contains(copy) &&
              s.endsWith('plugin.gradle'),
        ),
        isTrue,
        reason: 'the scan no longer reaches the cargokit of $copy',
      );
    }
    final callers = scripts
        .where(
          (s) => RegExp(
            r'(?<![\w.])exec\s*[{(]|\bproject\.exec\b',
          ).hasMatch(File(s).readAsStringSync()),
        )
        .toList();
    if (callers.isEmpty) return;
    // Without the shim Gradle 9 fails every Rust build in these with "Could
    // not find method exec()".
    final root = read('android/build.gradle.kts');
    expect(
      root,
      contains('extra["exec"]'),
      reason: 'project.exec is still called by ${callers.join(', ')}',
    );
    expect(root, contains('org.gradle.process.ExecOperations'));
  });

  test('a failed cargokit build fails the Windows Gradle build', () {
    // A batch file run through CreateProcess (Gradle's exec) exits with its
    // last command's status: cargokit's script ended on an IF, so a Rust
    // compile error exited 0 and Gradle packaged the stale library.
    // Every cargokit copy in the repo: ours and the vendored
    // super_native_extensions and irondash_engine_context ones.
    final scripts = [
      for (final dir in ['rust_builder', 'packages'])
        ...Directory(dir)
            .listSync(recursive: true, followLinks: false)
            .whereType<File>()
            .where((f) => f.uri.pathSegments.last == 'run_build_tool.cmd'),
    ];
    final paths = scripts.map((f) => f.path.replaceAll('\\', '/')).toList();
    for (final want in [
      'rust_builder/cargokit/',
      'packages/super_native_extensions/cargokit/',
      'packages/irondash_engine_context/cargokit/',
    ]) {
      expect(
        paths.any((p) => p.startsWith(want)),
        isTrue,
        reason: 'the scan no longer finds ${want}run_build_tool.cmd',
      );
    }
    for (final f in scripts) {
      expect(
        f.readAsStringSync().trimRight().endsWith('exit /b %ERRORLEVEL%'),
        isTrue,
        reason: '${f.path} must end with exit /b %ERRORLEVEL%',
      );
    }
  });

  test('CI analyze fails when the analyzer itself fails', () {
    // GitHub runs a step with no `shell:` as `bash -e` without pipefail, and
    // the analyze output goes through tee.
    final ci = read('.github/workflows/ci.yml');
    expect(ci, contains('      - name: Analyze\n        shell: bash\n'));
  });

  test('R8 keeps the keep-rule semantics 0.15.2 shipped with', () {
    // AGP 9's strict full mode drops the no-argument constructor a bodiless
    // `-keep class` used to keep (26 in the release APK, Firebase's
    // reflectively built registrars among them).
    expect(
      read('android/gradle.properties'),
      contains('\nandroid.r8.strictFullModeForKeepRules=false\n'),
    );
  });

  test('the compileSdk flag is checked to hide only core-telecom', () {
    final props = read('android/gradle.properties');
    if (!props.contains(
      '\nandroid.experimental.disableCompileSdkChecks=true\n',
    )) {
      return;
    }
    final check = read('scripts/android_compile_sdk_check.ps1');
    expect(
      check,
      contains('-Pandroid.experimental.disableCompileSdkChecks=false'),
    );
    expect(check, contains(':app:checkReleaseAarMetadata'));
    final allowed = RegExp(
      r'^\s+"Dependency .*"$',
      multiLine: true,
    ).allMatches(check).map((m) => m.group(0)!.trim()).toList();
    expect(allowed, [
      '"Dependency \'androidx.core:core-telecom:1.1.0\' requires libraries and '
          'applications that depend on it to compile against version 36.1 or '
          'later of the Android APIs."',
    ], reason: 'a new allowed compileSdk complaint needs its own review');
    expect(
      read('scripts/build_release.ps1'),
      contains("'android_compile_sdk_check.ps1') -Repo \$repo"),
    );
  });
}
