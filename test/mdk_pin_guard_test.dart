import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// CI guard: every platform that ships mdk decodes peer video with the same
/// release, and Android ships none.
///
/// Windows and Linux pin mdk in `third_party/mdk/mdk_pin.cmake`, Apple through
/// the checksummed Swift package of the vendored fvp (`packages/fvp`). An fvp
/// bump that moves only one of them ships two different native parsers of
/// untrusted bytes (0.14's first builds did). Android plays video through
/// ExoPlayer; a released fvp put back in the vendored one's place would download
/// a closed, unpinned library into every APK.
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

  test('desktop and Apple pin one mdk release', () {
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
    final apple = one(
      RegExp(r'mdk-sdk/releases/download/v([0-9.]+)/mdk-sdk-apple\.zip'),
      swift,
      "fvp's Apple mdk binaryTarget",
    );

    expect(apple, desktop, reason: "fvp's Apple mdk differs from desktop");
  });

  test('Android ships no mdk', () {
    // The vendored fvp is the one that builds, and has no Android side.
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
    expect(platforms, ['ios', 'linux', 'macos', 'windows']);
    expect(Directory('packages/fvp/android').existsSync(), isFalse);

    // Nor does another plugin or our own Gradle files bring it.
    final plugins =
        jsonDecode(read('.flutter-plugins-dependencies')) as Map;
    final android = ((plugins['plugins'] as Map)['android'] as List)
        .cast<Map>()
        .map((p) => p['name']);
    expect(android, contains('video_player_android'));
    expect(android, isNot(contains('fvp')));
    for (final path in [
      'android/build.gradle.kts',
      'android/settings.gradle.kts',
      'android/app/build.gradle.kts',
    ]) {
      expect(read(path), isNot(matches(RegExp('mdk|fvp', caseSensitive: false))));
    }
  });
}
