/// F-Droid publishes our APK only when its own build is byte for byte the same,
/// and skips the version without a word to us when it is not. These guards hold
/// the recipe, the scripts it calls and the app's Gradle file together.
library;

import 'dart:convert';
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

  test('the release scripts expect the same codes', () {
    Map<String, String> digits(String path, RegExp list, RegExp entry) => {
      for (final m in entry.allMatches(_one(list, _read(path), 'ABI digits')))
        m.group(1)!: m.group(2)!,
    };
    expect(
      digits(
        'scripts/android_signing.ps1',
        RegExp(r'FdroidAbiDigit = \[ordered\]@\{(.*)\}'),
        RegExp(r"'([\w-]+)' = (\d)"),
      ),
      digits(
        'android/app/build.gradle.kts',
        RegExp(r'val abiDigit = mapOf\((.*)\)'),
        RegExp(r'"([\w-]+)" to (\d)'),
      ),
    );
  });

  test('one formula makes every version code, the website digit is 0', () {
    // 0.15.3 went out with the plain build number, 74. A scheme that gives a
    // lower code than one published before leaves every phone on the old app.
    final gradle = _read('android/app/build.gradle.kts');
    expect(
      gradle,
      contains('\nfun versionCodeOf(abi: String? = null) = '
          '10 * flutter.versionCode + if (abi == null) 0 else abiDigit.getValue(abi)\n'),
    );
    expect(
      RegExp(r'^ +(\S*versionCode(?: = |\.set\().*)$', multiLine: true)
          .allMatches(gradle)
          .map((m) => m.group(1)),
      [
        'versionCode = versionCodeOf()',
        'output.versionCode.set(versionCodeOf(abi))',
      ],
      reason: 'the website, then F-Droid',
    );
    expect(RegExp(r'flutter\.versionCode').allMatches(gradle), hasLength(1));
    // The signing script takes the website's APK only with this code.
    expect(
      _read('scripts/android_signing.ps1'),
      contains(
        r'    $digit = if ($Abi) { $script:FdroidAbiDigit[$Abi] } else { 0 }'
        '\n'
        r'    return 10 * (Read-CommittedVersion $Repo).Build + $digit'
        '\n',
      ),
    );
  });

  test('only the F-Droid build has codes per ABI and packed libraries', () {
    final gradle = _read('android/app/build.gradle.kts');
    final start =
        gradle.indexOf('\nif (project.hasProperty("hollow.fdroid")) {\n');
    expect(start, isNonNegative);
    final end = gradle.indexOf('\n}\n', start);
    // The website's APK keeps its libraries stored and 16 KB aligned.
    for (final (word, line) in [
      ('versionCode.set(', 'output.versionCode.set('),
      ('force-version-code-ignoring-abi',
          '\n    extra["force-version-code-ignoring-abi"] = "true"\n'),
      ('useLegacyPackaging',
          '\n    android.packaging.jniLibs.useLegacyPackaging = true\n'),
    ]) {
      final at = gradle.indexOf(word);
      expect(at, allOf(greaterThan(start), lessThan(end)), reason: word);
      expect(gradle.lastIndexOf(word), at, reason: word);
      expect(gradle, contains(line));
    }
    expect(_read('android/app/src/main/AndroidManifest.xml'),
        isNot(contains('extractNativeLibs')));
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

  test("F-Droid's scanner finds nothing the recipe does not name", () {
    // scan_source in fdroidserver's scanner.py: one such file ends F-Droid's
    // build, and CI sees it only when fdroid.yml runs.
    final library = RegExp(r'\.(a|aar|class|dex|gz|tgz|zip|jar|wasm)$|\.so(\..+)*$');
    const removed = {
      'gradle-wrapper.jar',
      'gradlew',
      'gradlew.bat',
      'gradle-daemon-jvm.properties',
    };
    bool isText(int b) =>
        b >= 0x20 && b != 0x7f || (b >= 7 && b <= 10) || {12, 13, 27}.contains(b);
    const locks = {
      'Cargo.toml': ['Cargo.lock'],
      'pubspec.yaml': ['pubspec.lock'],
      'package.json': [
        'package-lock.json', 'yarn.lock', 'pnpm-lock.yaml', 'bun.lock', //
      ],
    };
    bool locked(String path, List<String> names) {
      for (var d = File(path).parent.path;; d = File(d).parent.path) {
        if (names.any((n) => File('$d/$n').existsSync())) return true;
        if (d == '.') return false;
      }
    }

    bool found(String path) {
      final name = path.split('/').last;
      if (locks[name] case final names?) return !locked(path, names);
      if (name.endsWith('.java')) {
        return File(path)
            .readAsStringSync(encoding: latin1)
            .contains('DexClassLoader');
      }
      if (removed.contains(name) || name.endsWith('.apk')) return false;
      if (library.hasMatch(name)) return true;
      final dot = name.lastIndexOf('.');
      final ext = dot <= 0 ? '' : name.substring(dot);
      if (!{'', '.bin', '.out', '.exe'}.contains(ext)) return false;
      final file = File(path).openSync();
      try {
        return !file.readSync(1024).every(isText);
      } finally {
        file.closeSync();
      }
    }

    final block = blocks.values.first;
    List<String> paths(String field) => [
      for (final m in RegExp(r'^      - (\S+)$', multiLine: true).allMatches(
          _one(RegExp('\n    $field:\n((?:      - \\S+\n)+)'), block, field)))
        m.group(1)!,
    ];
    final deleted = paths('rm'), ignored = paths('scanignore');
    bool under(String path, List<String> dirs) =>
        dirs.any((d) => path == d || path.startsWith('$d/'));
    final tracked = Process.runSync('git', ['ls-files', '-z'],
        stdoutEncoding: utf8).stdout as String;
    final hits = [
      for (final path in tracked.split('\x00'))
        if (path.isNotEmpty &&
            !under(path, deleted) &&
            FileSystemEntity.typeSync(path, followLinks: false) ==
                FileSystemEntityType.file &&
            found(path))
          path,
    ];
    expect(hits.where((p) => !under(p, ignored)), isEmpty,
        reason: 'delete it in the recipe (rm) or name it (scanignore) and '
            'explain it in MaintainerNotes');
    // A path the scanner had no use for ends the build as well.
    for (final dir in ignored) {
      expect(hits.where((p) => under(p, [dir])), isNotEmpty, reason: dir);
    }
  });

  test('a run on a tag takes its source from the tag, its recipe from here', () {
    final flow = _read('.github/workflows/fdroid.yml');
    expect(flow,
        contains(r'COMMIT="$(bash scripts/fdroid/source_commit.sh "$TAG")"' '\n'));
    expect(flow, contains(r'fdroidserver_build.sh "$REPO" "$COMMIT" "$ABI"' '\n'));
    final build = _read('scripts/fdroid/build_apk.sh');
    expect(build, contains(r'${HOLLOW_FDROID_TAG:+--branch "$HOLLOW_FDROID_TAG"}'));
    expect(build, contains(r'-v "$ROOT/scripts/fdroid:/recipe:ro"'));
    expect(build, isNot(contains('/hollow/scripts/')));
    // fetch_release.ps1 reads which source each of the four builds names.
    expect(build, contains(r'  echo "commit $(git -C "$APP" rev-parse HEAD)"' '\n'));
    expect(_read('scripts/fdroid/fdroidserver_build.sh'),
        contains(r'echo "commit $COMMIT" > "/out/fdroidserver-$ABI.txt"' '\n'));
  });

  test('every path the recipe deletes is in the tree', () {
    // F-Droid's tool stops at one that is gone.
    for (final block in blocks.values) {
      final paths = RegExp(r'^      - (\S+)$', multiLine: true)
          .allMatches(
              _one(RegExp(r'\n    rm:\n((?:      - \S+\n)+)'), block, 'rm'))
          .map((m) => m.group(1)!)
          .toList();
      expect(paths, isNotEmpty);
      for (final path in paths) {
        expect(FileSystemEntity.typeSync(path),
            isNot(FileSystemEntityType.notFound),
            reason: path);
      }
    }
  });

  test('F-Droid takes full releases and finds their version', () {
    final tags = RegExp(_one(
        RegExp(r'\nUpdateCheckMode: Tags (\S+)\n'), recipe, 'tag pattern'));
    for (final tag in ['v0.15.3-beta', 'v0.16.0-beta', 'v1.0.0']) {
      expect(tags.hasMatch(tag), isTrue, reason: tag);
    }
    // A quick patch keeps the version name, so `binary` names the older APK.
    for (final tag in [
      'v0.12.2+1-beta',
      'v0.16.0+1',
      'v0.9.4-alpha',
      '0.16.0',
      'xv0.16.0-beta',
    ]) {
      expect(tags.hasMatch(tag), isFalse, reason: tag);
    }

    final data = _one(RegExp(r'\nUpdateCheckData: (.+)\n'), recipe, 'data')
        .split('|');
    expect(data, hasLength(4));
    expect(data[2], '.', reason: 'the name is in the same file');
    final version =
        RegExp(r'^version: (\d+\.\d+\.\d+)\+(\d+)$', multiLine: true)
            .firstMatch(_read('pubspec.yaml'))!;
    final file = _read(data[0]);
    expect(_one(RegExp(data[1]), file, 'code'), version.group(2));
    expect(_one(RegExp(data[3]), file, 'name'), version.group(1));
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
      expect(
        _one(RegExp(r'binary:\s+(\S+)'), block, 'binary'),
        'https://github.com/VitalikPro13/HOLLOW/releases/download/v%v-beta/'
        '${m!.group(1)}.apk',
      );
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

  test('the build takes only what the tree names', () {
    expect(
      _read('scripts/fdroid/build_apk.sh'),
      matches(RegExp(r'\nIMAGE="registry\.gitlab\.com/fdroid/fdroidserver:'
          r'buildserver-trixie@sha256:[0-9a-f]{64}"\n')),
    );
    final build = _read('scripts/fdroid/build.sh');
    for (final line in [
      r'[ "$(git -C "$2" rev-parse HEAD)" = "$FLUTTER_COMMIT" ] || die ',
      "echo 'use_precompiled_binaries: false' > cargokit_options.yaml\n",
      r'SOURCE_DATE_EPOCH="$(git log -n1 --pretty=%ct)"' '\n',
      'export SOURCE_DATE_EPOCH\n',
      r'export HOLLOW_RUST_TOOLCHAIN="$RUST_VERSION"' '\n',
      r'[ "$got" = "${RUST_MANIFEST_SHA256:0:20}" ] || die ',
      r'retry "$FLUTTER" pub get --enforce-lockfile' '\n',
    ]) {
      expect(build, contains('\n    $line'));
    }
  });

  test("F-Droid's own tool is part of every comparison", () {
    final flow = _read('.github/workflows/fdroid.yml');
    expect(flow, contains('\n        side: [a, b, c]\n'));
    expect(flow, contains('\n    needs: [build, fdroidserver]\n'));
    expect(flow, contains(r'name: apk-${{ matrix.abi }}-fdroidserver' '\n'));
    expect(_read('scripts/fdroid/compare_builds.sh'),
        contains('\nfor pair in "a b" "a c" "a fdroidserver"; do\n'));
    expect(flow, contains(r'"apk-$abi"-{a,b,c,fdroidserver}/*.apk'));
    expect(_read('scripts/fdroid/fetch_release.ps1'),
        contains("\n\$builds = @('a', 'b', 'c', 'fdroidserver')\n"));
  });

  test('only the attest job may write, on HOLLOW, without the tree', () {
    final flow = _read('.github/workflows/fdroid.yml');
    final at = flow.indexOf('\n  attest:\n');
    expect(at, isNonNegative);
    final others = flow.substring(0, at), job = flow.substring(at);
    expect(RegExp(r'\n  [\w-]+:\n').allMatches(job), hasLength(1),
        reason: 'attest is the last job, so `others` holds all the others');
    expect(others, contains('\npermissions:\n  contents: read\n\njobs:\n'));
    expect(RegExp(r'permissions:').allMatches(others), hasLength(1));
    expect(job, contains(RegExp(r'\n    permissions:\n'
        r'      contents: read\n'
        r'      id-token: write #.*\n'
        r'      attestations: write #.*\n'
        r'    steps:\n')));
    expect(job, contains('\n    needs: compare\n'
        "    if: github.repository == 'VitalikPro13/HOLLOW'\n"));
    expect(job, isNot(contains('actions/checkout@')));
    expect(job, isNot(contains('scripts/')));
  });

  test('the F-Droid workflow pins its actions and holds no secret', () {
    final flow = _read('.github/workflows/fdroid.yml');
    final uses = RegExp(r'uses: (\S+)').allMatches(flow).toList();
    expect(uses, isNotEmpty);
    for (final m in uses) {
      expect(m.group(1), matches(RegExp(r'^[\w./-]+@[0-9a-f]{40}$')));
    }
    expect(
        flow, isNot(contains(RegExp(r'secrets\b|github\.token|GITHUB_TOKEN'))));
    expect(
      flow,
      contains("\non:\n  push:\n    branches: ['fdroid-run/**']\n"
          '  workflow_dispatch:\n    inputs:\n      tag:\n'),
      reason: 'no trigger a stranger can pull',
    );
    // An input inside a script would be code; as a variable it is only text.
    expect(
      RegExp(r'^ *(\S+): \$\{\{ inputs\.tag \}\}$', multiLine: true)
          .allMatches(flow)
          .map((m) => m.group(1)),
      ['HOLLOW_FDROID_TAG', 'TAG'],
    );
    expect(RegExp(r'inputs\.').allMatches(flow), hasLength(2));
    expect(_read('scripts/ci_remote.sh'), contains(r'branch=fdroid-run/$name'));
  });
}
