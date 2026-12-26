import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// CI guard: Android's OpenSSL (SQLCipher's crypto) is compiled from the
/// source the lockfile pins, never linked from a prebuilt library.
///
/// F-Droid's scanner fails any `.a` in the tree, and a prebuilt one has no
/// version a lockfile, a reviewer or Dependabot can see. A bump follows wiki
/// `rust_storage_db` "OpenSSL on Android".
void main() {
  String read(String path) {
    final f = File(path);
    expect(f.existsSync(), isTrue, reason: '$path missing (run from the root)');
    return f.readAsStringSync().replaceAll('\r\n', '\n');
  }

  /// [source] without its comments, so a line somebody commented out neither
  /// satisfies a check nor fails one. Markdown is returned whole: its
  /// instructions are what people follow.
  String code(String path, String source) {
    switch (path.split('.').last) {
      case 'dart' || 'rs' || 'gradle' || 'kts' || 'java' || 'kt':
        return source
            .replaceAll(RegExp(r'/\*.*?\*/', dotAll: true), '')
            // Not the slashes of a URL.
            .replaceAll(RegExp(r'(?<!:)//.*'), '');
      case 'md':
        return source;
      case 'cmd' || 'bat':
        return source.replaceAll(
          RegExp(r'^\s*(rem\b|::).*', multiLine: true, caseSensitive: false),
          '',
        );
      default:
        return source
            .replaceAll(RegExp(r'<#.*?#>', dotAll: true), '')
            .replaceAll(RegExp(r'(^|\s)#.*', multiLine: true), '');
    }
  }

  /// Tracked files plus new ones git does not ignore, so a library fails here
  /// before it is committed. Build output is ignored and never listed.
  List<String> treeFiles() {
    final r = Process.runSync('git', [
      'ls-files',
      '--cached',
      '--others',
      '--exclude-standard',
    ]);
    expect(r.exitCode, 0, reason: 'git ls-files failed: ${r.stderr}');
    final files = (r.stdout as String)
        .split('\n')
        .where((p) => p.isNotEmpty && File(p).existsSync())
        // A worktree's scratch folder, never committed.
        .where((p) => !p.startsWith('.team/'))
        .toList();
    expect(files, contains('pubspec.yaml'), reason: 'git lists another tree');
    return files;
  }

  final inGit =
      FileSystemEntity.typeSync('.git') != FileSystemEntityType.notFound;

  test('no prebuilt object, static library or OpenSSL is in the tree', () {
    // A shared libcrypto counts under any suffix (.so.3, .so.4.0), and so does
    // the libssl beside it. Other shared libraries have their own pins.
    final prebuilt = RegExp(
      r'\.(a|o)$|(^|/)lib(crypto|ssl)[^/]*\.(so|dylib)(\.[0-9.]+)?$',
      caseSensitive: false,
    );
    expect(
      treeFiles().where(prebuilt.hasMatch),
      isEmpty,
      reason:
          'F-Droid refuses a tree holding prebuilt code, and nobody can '
          'check an OpenSSL without its source',
    );
  }, skip: inGit ? false : 'not a git checkout');

  test('nothing points an Android build at a prebuilt OpenSSL', () {
    // Split, so this file does not match itself.
    final plumbing = RegExp(
      'HOLLOW_ANDROID_'
      'OPENSSL|android-'
      'openssl-headers|LINUX_ANDROID(EABI)?_'
      'OPENSSL_(DIR|LIB_DIR|INCLUDE_DIR|STATIC|LIBS|NO_VENDOR)',
    );
    const readByBuilds = [
      'rust_builder/',
      'rust/',
      'android/',
      'scripts/',
      '.github/',
      'BUILDING.md',
      'CONTRIBUTING.md',
    ];
    // The cargokit cache-key test only needs a variable name of that shape.
    const allowed = {
      'rust_builder/cargokit/build_tool/test/shared_build_test.dart',
    };
    const text = {
      'dart', 'rs', 'toml', 'example', 'gradle', 'kts', 'properties', 'md', //
      'ps1', 'psm1', 'sh', 'cmd', 'bat', 'py', 'yml', 'yaml', 'env',
    };
    final scanned = treeFiles()
        .where((p) => readByBuilds.any(p.startsWith))
        .where((p) => text.contains(p.split('.').last))
        .where((p) => !allowed.contains(p))
        .toList();
    expect(
      scanned,
      contains(
        'rust_builder/cargokit/build_tool/lib/src/android_environment.dart',
      ),
    );
    expect(
      scanned.where((p) => plumbing.hasMatch(code(p, read(p)))),
      isEmpty,
      reason: 'openssl-src compiles OpenSSL; no variable or folder replaces it',
    );
  }, skip: inGit ? false : 'not a git checkout');

  test('only Android takes the vendored OpenSSL, and cargokit insists', () {
    const path = 'rust/hollow_core/Cargo.toml';
    final manifest = code(path, read(path));
    final android = RegExp(
      r'''^\[target\.'cfg\(target_os = "android"\)'\.dependencies\]\n((?:(?!\[).*\n)*)''',
      multiLine: true,
    ).firstMatch(manifest)?.group(1);
    expect(android, isNotNull, reason: 'no Android dependency section');
    expect(
      android,
      matches(
        RegExp(
          r'^rusqlite = .*"bundled-sqlcipher-vendored-openssl"',
          multiLine: true,
        ),
      ),
    );
    // Desktop and Apple keep their own providers: a second mention would
    // change what encrypts the databases there.
    expect('vendored-openssl'.allMatches(manifest), hasLength(1));
    const env =
        'rust_builder/cargokit/build_tool/lib/src/android_environment.dart';
    final cargokit = code(env, read(env));
    expect(
      cargokit,
      contains(
        r"final openssl = "
        r"'${target.rust.replaceAll('-', '_').toUpperCase()}_OPENSSL';",
      ),
      reason: 'openssl-sys reads these names, prefixed by the Rust target',
    );
    for (final (line, why) in [
      (r"'${openssl}_NO_VENDOR': '0',", 'would link the build machine library'),
      (r"'${openssl}_LIBS': 'ssl:crypto',", 'could leave libcrypto out'),
      (r"'${openssl}_STATIC': '1',", 'could ask for a shared libcrypto'),
    ]) {
      expect(cargokit, contains(line), reason: 'the unprefixed variable $why');
    }
  });

  test('both release scripts check the OpenSSL inside the finished APK', () {
    void before(String path, String check, String handOver) {
      final src = code(path, read(path));
      expect(check.allMatches(src), hasLength(1), reason: path);
      expect(
        src.indexOf('flutter build apk --release'),
        allOf(isNot(-1), lessThan(src.indexOf(check))),
        reason: '$path checks an APK it has not built yet',
      );
      expect(
        src.indexOf(handOver),
        greaterThan(src.indexOf(check)),
        reason: '$path hands the APK over unchecked',
      );
    }

    before(
      'scripts/build_android_release.sh',
      r'scripts/android_openssl_check.ps1 -Repo "$ROOT" -Apk "$BUILT"',
      r'cp "$BUILT" "$UNSIGNED"',
    );
    before(
      'scripts/build_release.ps1',
      r"'android_openssl_check.ps1') -Repo $repo -Apk "
          r"(Join-Path $repo 'build\app\outputs\flutter-apk\app-release.apk')",
      r'Invoke-AndroidReleaseStep -Repo',
    );
  });

  test('the APK check refuses a wrong, missing or second OpenSSL', () {
    final ProcessResult r;
    try {
      r = Process.runSync('pwsh', [
        '-NoProfile',
        '-File',
        'scripts/android_openssl_check_selftest.ps1',
      ]);
    } on ProcessException {
      markTestSkipped('needs PowerShell 7 (pwsh)');
      return;
    }
    expect(r.exitCode, 0, reason: '${r.stdout}\n${r.stderr}');
    expect(r.stdout, contains('self-test: all passed'));
  });

  test('the pinned OpenSSL is one version in the manifest, locks and docs', () {
    final pin = RegExp(
      r'^openssl-src = "=(\d+\.\d+\.\d+)"$',
      multiLine: true,
    ).firstMatch(read('rust/hollow_core/Cargo.toml'))?.group(1);
    expect(pin, isNotNull, reason: 'openssl-src needs an exact pin');
    final locked = <String>{};
    final checksums = <String>{};
    for (final lock in [
      'rust/hollow_core/Cargo.lock',
      'rust/hollow_core/fuzz/Cargo.lock',
    ]) {
      final m = RegExp(
        r'name = "openssl-src"\nversion = "([0-9.]+)\+([0-9.]+)"\n((?:.+\n)*)',
      ).allMatches(read(lock)).toList();
      expect(m, hasLength(1), reason: '$lock holds one openssl-src');
      expect(m.single.group(1), pin, reason: lock);
      locked.add(m.single.group(2)!);
      // A [patch] or a git or path source has no checksum cargo holds it to.
      final from = RegExp(
        r'^source = "registry\+https://github\.com/rust-lang/crates\.io-index"\n'
        r'checksum = "([0-9a-f]{64})"\n',
      ).firstMatch(m.single.group(3)!);
      expect(from, isNotNull, reason: '$lock takes it from outside crates.io');
      checksums.add(from!.group(1)!);
    }
    expect(locked, hasLength(1));
    expect(checksums, hasLength(1));
    // The docs carry the bump steps, so whoever moves the pin reads them.
    for (final doc in [
      'BUILDING.md',
      'tools/hollow-memory/wiki/rules_platforms.md',
      'tools/hollow-memory/wiki/rust_storage_db.md',
    ]) {
      expect(
        read(doc),
        contains('OpenSSL ${locked.single}'),
        reason:
            '$doc names another version: follow rust_storage_db '
            '"OpenSSL on Android" for the bump, then update it',
      );
    }
  });
}
