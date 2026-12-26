import 'dart:convert';
import 'dart:io';

import 'package:crypto/crypto.dart';
import 'package:flutter_test/flutter_test.dart';

/// CI guard: every platform that ships mdk decodes peer video with the same
/// release, and phones ship none.
///
/// Windows and Linux pin mdk in `third_party/mdk/mdk_pin.cmake`, macOS through
/// the checksummed Swift package of the vendored fvp (`packages/fvp`). An fvp
/// bump that moves only one of them ships two different native parsers of
/// untrusted bytes (0.14's first builds did). Phones play video through the
/// platform's own player; a released fvp put back in the vendored one's place
/// would bring the closed library into both apps again, unpinned on Android.
void main() {
  String read(String path) {
    final f = File(path);
    expect(f.existsSync(), isTrue, reason: '$path missing (run from the root)');
    return f.readAsStringSync().replaceAll('\r\n', '\n');
  }

  String one(RegExp re, String text, String what) {
    final m = re.allMatches(text).toList();
    expect(m, hasLength(1), reason: 'expected exactly one $what');
    return m.single.group(1)!;
  }

  /// The fvp pub resolved, which every platform's build takes.
  Uri fvpRoot() {
    final config = jsonDecode(read('.dart_tool/package_config.json')) as Map;
    final fvp = (config['packages'] as List).cast<Map>().firstWhere(
      (p) => p['name'] == 'fvp',
    );
    var rootUri = fvp['rootUri'] as String;
    if (!rootUri.endsWith('/')) rootUri = '$rootUri/';
    return Directory('.dart_tool').absolute.uri.resolve(rootUri);
  }

  /// What `packages/fvp` holds: fvp 0.40.0 from pub.dev (rules_platforms names
  /// the archive's sha256) without its phone plugins and example. A change to
  /// this code, which parses and downloads for every desktop, is a decision:
  /// check it against the archive, then write the digest this test reports.
  const vendoredFvp =
      'c885d916e9458ed6920f0d7a9b1b091ff82bcac6bb24e12aab99b47942385682';

  test('the vendored fvp is the released one, minus the cuts', () {
    // What builds write there (.gitignore, "What fvp's CMake writes").
    final generated = RegExp(
      r'^(?:\w+/(?:mdk-sdk|fvp-deps\.lock|\.fvp-mdk-)|lib/src/version\.h$|'
      r'\.dart_tool/|pubspec\.lock$|(?:.*/)?\.DS_Store$|(?:.*/)?\.(?:build|swiftpm)/)',
    );
    const root = 'packages/fvp/';
    final files = [
      for (final f in Directory(root).listSync(recursive: true))
        if (f is File)
          f.path.replaceAll(r'\', '/').substring(root.length),
    ]..removeWhere(generated.hasMatch);
    files.sort();
    final lines = [
      // Line endings follow the checkout, never the code.
      for (final f in files)
        '$f ${sha256.convert(latin1.encode(latin1.decode(File('$root$f').readAsBytesSync()).replaceAll('\r\n', '\n')))}',
    ];
    expect(files, contains('cmake/deps.cmake'));
    expect('${sha256.convert(utf8.encode(lines.join('\n')))}', vendoredFvp);
  });

  test('desktop and macOS pin one mdk release', () {
    final cmake = read('third_party/mdk/mdk_pin.cmake');
    final desktop = one(
      RegExp(r'set\(HOLLOW_MDK_VERSION "([0-9.]+)"\)'),
      cmake,
      'HOLLOW_MDK_VERSION',
    );
    final digests = RegExp(
      r'set\(_hollow_mdk_sha256 "([0-9a-f]+)"\)',
    ).allMatches(cmake).map((m) => m.group(1)!).toList();
    expect(
      digests,
      hasLength(2),
      reason: 'one digest for Windows, one for Linux',
    );
    for (final d in digests) {
      expect(d, hasLength(64));
    }

    final root = fvpRoot();
    final swift = read(root.resolve('darwin/fvp/Package.swift').toFilePath());
    final macos = one(
      RegExp(r'mdk-sdk/releases/download/v([0-9.]+)/mdk-sdk-apple\.zip'),
      swift,
      "fvp's Apple mdk binaryTarget",
    );

    expect(macos, desktop, reason: "fvp's macOS mdk differs from desktop");
  });

  test('an iPhone archive that holds mdk is refused by name', () {
    final app = Directory.systemTemp.createTempSync('mdk_archive_');
    addTearDown(() => app.deleteSync(recursive: true));
    ProcessResult check() =>
        Process.runSync('bash', ['scripts/check_ios_archive.sh', app.path]);
    final frameworks = '${app.path}/Products/Applications/Runner.app/Frameworks';
    Directory('$frameworks/WebRTC.framework').createSync(recursive: true);
    expect(check().stderr, contains('no binaries'), reason: 'past the names');
    for (final name in ['mdk.framework', 'fvp.framework', 'fvp_fvp.bundle']) {
      final found = Directory('$frameworks/$name')..createSync();
      final r = check();
      expect(r.exitCode, 1);
      expect(r.stderr, allOf(contains('MDK'), contains(name)));
      found.deleteSync();
    }
    // What a renamed or built-in copy leaves; proven on the 0.15.3 archive.
    final script = read('scripts/check_ios_archive.sh');
    expect(script, contains(r"grep -qiE 'mdk|fvp' <<<"));
    expect(script, contains(r'grep -aq FvpPlugin "$bin"'));
    expect(read('scripts/build_ios.sh'),
        contains('bash scripts/check_ios_archive.sh'));
  }, skip: Platform.isWindows ? 'bash' : false);

  test('phones ship no mdk', () {
    // The vendored fvp is the one that builds, and has no phone side.
    final vendored = Directory('packages/fvp').absolute.uri;
    expect(fvpRoot().path, vendored.path);
    expect(
      read('pubspec.yaml'),
      contains('\n  fvp:\n    path: packages/fvp\n'),
    );
    final platforms = RegExp(
      r'^      (\w+):$',
      multiLine: true,
    ).allMatches(read('packages/fvp/pubspec.yaml')).map((m) => m.group(1));
    expect(platforms, ['linux', 'macos', 'windows']);
    expect(Directory('packages/fvp/android').existsSync(), isFalse);
    expect(Directory('packages/fvp/ios').existsSync(), isFalse);

    // Nor does another plugin or our own Gradle files bring it.
    final plugins =
        jsonDecode(read('.flutter-plugins-dependencies')) as Map;
    Iterable<Object?> names(String platform) =>
        ((plugins['plugins'] as Map)[platform] as List)
            .cast<Map>()
            .map((p) => p['name']);
    expect(names('android'), contains('video_player_android'));
    expect(names('android'), isNot(contains('fvp')));
    expect(names('ios'), contains('video_player_avfoundation'));
    expect(names('ios'), isNot(contains('fvp')));
    expect(names('macos'), contains('fvp'));
    for (final path in [
      'android/build.gradle.kts',
      'android/settings.gradle.kts',
      'android/app/build.gradle.kts',
    ]) {
      expect(read(path), isNot(matches(RegExp('mdk|fvp', caseSensitive: false))));
    }
  });
}
