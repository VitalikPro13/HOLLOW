/// F-Droid publishes our APK only when its own build is byte for byte the same,
/// and skips the version without a word to us when it is not. These guards hold
/// the recipe, the scripts it calls and the app's Gradle file together.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

const _recipe = 'scripts/fdroid/com.anonlisten.hollow.yml';

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

String _one(RegExp re, String text, String what) {
  // Not expect: main() reads the blocks before any test runs.
  final m = re.firstMatch(text);
  return m?.group(1) ?? (throw StateError('no $what found'));
}

void main() {
  final recipe = _read(_recipe);
  final builds = recipe.substring(
    recipe.indexOf('\nBuilds:\n') + '\nBuilds:\n'.length,
    recipe.indexOf('\nAllowedAPKSigningKeys:'),
  );
  // ABI -> its build block.
  final blocks = {
    for (final b in builds.split('\n\n').where((b) => b.trim().isNotEmpty))
      _one(RegExp(r'output: .*/app-(\S+)-release\.apk'), b, 'output'): b,
  };
  int code(String block) =>
      int.parse(_one(RegExp(r'versionCode: (\d+)'), block, 'versionCode'));

  test('one block per ABI, the same but for the ABI and its code', () {
    expect(blocks.keys, ['armeabi-v7a', 'arm64-v8a', 'x86_64']);
    final plain = {
      for (final MapEntry(key: abi, value: block) in blocks.entries)
        block.trim()
            .replaceAll(abi, 'ABI')
            .replaceAll('versionCode: ${code(block)}', 'versionCode: N'),
    };
    expect(plain, hasLength(1), reason: 'F-Droid builds each ABI by its own '
        'block: a step added to one only makes that APK differ from ours');
  });

  test('the version codes are the ones Gradle writes into the APK', () {
    final gradle = _read('android/app/build.gradle.kts');
    final digits = {
      for (final m in RegExp(r'"([\w-]+)" to (\d)').allMatches(
          _one(RegExp(r'val abiDigit = mapOf\((.*)\)'), gradle, 'abiDigit')))
        m.group(1)!: int.parse(m.group(2)!),
    };
    expect({for (final e in blocks.entries) e.key: code(e.value) % 10}, digits);
    expect(blocks.values.map((b) => code(b) ~/ 10).toSet(), hasLength(1));
    // F-Droid offers the highest code a phone's ABIs can run.
    final rising = [for (final b in blocks.values) code(b)];
    expect(rising, [...rising]..sort());
    expect(
      RegExp(r'^  - 10 \* %c \+ (\d)$', multiLine: true)
          .allMatches(recipe)
          .map((m) => int.parse(m.group(1)!)),
      digits.values,
      reason: 'VercodeOperation',
    );
    expect(
      _one(RegExp(r'CurrentVersionCode: (\d+)'), recipe, 'current code'),
      '${rising.last}',
    );
  });

  test('only the F-Droid build has version codes per ABI', () {
    final gradle = _read('android/app/build.gradle.kts');
    expect(gradle, contains('        versionCode = flutter.versionCode\n'));
    final start = gradle.indexOf(
        'if (project.hasProperty("hollow.fdroid")) {\n'
        '    extra["force-version-code-ignoring-abi"] = "true"\n');
    expect(start, isNonNegative);
    final end = gradle.indexOf('\n}\n', start);
    final set = gradle.indexOf('versionCode.set(');
    expect(set, allOf(greaterThan(start), lessThan(end)));
    expect(gradle.lastIndexOf('versionCode.set('), set);
  });

  test('the published APK must carry our release key and no other', () {
    final pin = _one(
      RegExp(r'^new ([0-9a-f]{64})$', multiLine: true),
      _read('android/signing_pins.txt'),
      'release key pin',
    );
    expect(
      _one(RegExp(r'AllowedAPKSigningKeys:\s+(\S+)\n'), recipe, 'signing key'),
      pin,
    );
  });

  test('what the scanner is told to ignore exists and is explained', () {
    final block = blocks.values.first;
    final ignored = RegExp(r'^      - (\S+)$', multiLine: true)
        .allMatches(_one(
            RegExp(r'scanignore:\n((?:      - \S+\n)+)'), block, 'scanignore'))
        .map((m) => m.group(1)!)
        .toList();
    expect(ignored, isNotEmpty);
    final notes = recipe.substring(recipe.indexOf('MaintainerNotes:'));
    for (final path in ignored) {
      expect(Directory(path).existsSync(), isTrue, reason: path);
      expect(notes, contains('$path (scanignore)'));
    }
  });

  test('built, signed and downloaded under one name', () {
    final built = _one(
      RegExp(r'^NAME="(\S+)"$', multiLine: true),
      _read('scripts/fdroid/build_apk.sh'),
      'APK name',
    );
    final accepted = _one(
      RegExp(r"\$leaf -notmatch '(.+)'"),
      _read('scripts/android_sign_release.ps1'),
      'name the signing script accepts',
    );
    blocks.forEach((abi, block) {
      final unsigned = '${built.replaceAll(r'$VERSION', '%v').replaceAll(r'$ABI', abi)}.apk';
      final m = RegExp(accepted).firstMatch(unsigned);
      expect(m, isNotNull, reason: 'android_sign_release.ps1 refuses $unsigned');
      expect(_one(RegExp(r'binary:\s+(\S+)'), block, 'binary'),
          endsWith('/${m!.group(1)}.apk'));
    });
  });

  test('the recipe asks for the NDK the build uses', () {
    // Google's name for the revision; F-Droid's `ndk:` knows only that one.
    const names = {'28.2.13676358': 'r28c'};
    final ndk = _one(
      RegExp(r'^NDK_VERSION=(\S+)$', multiLine: true),
      _read('scripts/toolchain_pins.env'),
      'NDK pin',
    );
    expect(names[ndk], isNotNull, reason: 'add the release name of NDK $ndk');
    for (final block in blocks.values) {
      expect(_one(RegExp(r'ndk: (\S+)'), block, 'ndk'), names[ndk]);
    }
  });

  test('the F-Droid workflow pins its actions and holds no secret', () {
    final flow = _read('.github/workflows/fdroid.yml');
    final uses = RegExp(r'uses: (\S+)').allMatches(flow).toList();
    expect(uses, isNotEmpty);
    for (final m in uses) {
      expect(m.group(1), matches(RegExp(r'^[\w./-]+@[0-9a-f]{40}$')));
    }
    expect(flow, isNot(contains('secrets.')));
    expect(flow, contains("    branches: ['fdroid-run/**']\n"));
    expect(_read('scripts/ci_remote.sh'), contains(r'branch=fdroid-run/$name'));
  });
}
