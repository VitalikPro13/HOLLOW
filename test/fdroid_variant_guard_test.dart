/// The F-Droid build is this tree after `scripts/fdroid/prepare.sh`: no
/// Firebase, no Google services plugin. These guards keep the script's job as
/// small as it is: Firebase behind one file, a twin that answers alike, and a
/// script that stops instead of shipping what it did not find.
library;

import 'dart:convert';
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

const _fcm = 'lib/src/core/push/fcm_link.dart';
const _fcmTwin = 'lib/src/core/push/fcm_link_fdroid.dart';
const _script = 'scripts/fdroid/prepare.sh';
const _mark = 'hollow.fdroid=true';

String _read(String path) =>
    File(path).readAsStringSync().replaceAll('\r\n', '\n');

/// The words of a list the script holds in single quotes.
List<String> _scriptList(String name) {
  final m = RegExp("^$name='([^']*)'", multiLine: true).firstMatch(_read(_script));
  expect(m, isNotNull, reason: '$name in $_script');
  return m!.group(1)!.split(RegExp(r'\s+'));
}

Iterable<File> _dartFiles(String dir) => Directory(dir)
    .listSync(recursive: true)
    .whereType<File>()
    .where((f) => f.path.endsWith('.dart'));

/// The Gradle lines of [text] that bring something closed of Google's, by the
/// script's own pattern. Only a line that starts as a comment is passed over.
Iterable<String> googleLines(String text) {
  final google = RegExp(_scriptList('GOOGLE').single, caseSensitive: false);
  return text.split('\n').where(
      (l) => !l.trimLeft().startsWith('//') && google.hasMatch(l));
}

/// The Gradle files of our own Android code outside `android/`.
Iterable<String> _packageGradle() => [
      for (final d in Directory('packages').listSync()) '${d.path}/android',
      'rust_builder/android',
    ]
        .where((d) => Directory(d).existsSync())
        .expand((d) => Directory(d).listSync(recursive: true))
        .whereType<File>()
        .map((f) => f.path.replaceAll(r'\', '/'))
        .where((p) =>
            RegExp(r'\.(gradle|kts|properties|toml)$').hasMatch(p) &&
            !p.contains('/build/'));

void main() {
  // Run in the F-Droid tree too, where only the result is left to judge.
  final prepared = _read('android/gradle.properties').split('\n').contains(_mark);
  final skip = prepared ? 'the script already ran here' : false;

  test('one file imports firebase', () {
    final allowed = {if (!prepared) _fcm};
    final dropped = _scriptList('DROP_TESTS');
    for (final dir in ['lib', 'integration_test', 'test']) {
      for (final file in _dartFiles(dir)) {
        final path = file.path.replaceAll(r'\', '/');
        final imports = RegExp(
          r'''^\s*(?:import|export)\s[^;]*?['"]package:firebase''',
          multiLine: true,
        ).hasMatch(file.readAsStringSync());
        expect(imports && !allowed.contains(path) && !dropped.contains(path),
            isFalse,
            reason: '$path imports firebase: ask fcmLink '
                '(a test of the link itself goes into DROP_TESTS)');
      }
    }
  });

  test('the link and its F-Droid twin offer the same', () {
    // The class behind it is private and typed FcmLink, so the analyzer holds
    // both to the interface; only the one name may be public.
    List<String> public(String path) => RegExp(
          r'^(?!import|export|class _|@|//|\}|\s)(\S.*?)\s*(?:=|\{|;|=>)',
          multiLine: true,
        ).allMatches(_read(path)).map((m) => m.group(1)!).toList();
    expect(public(_fcm), ['const FcmLink fcmLink']);
    expect(public(_fcmTwin), public(_fcm));
    expect(_read(_fcmTwin), isNot(contains('package:firebase')));
  });

  test('the Google lines stay out of the shared Gradle file', () {
    final app = _read('android/app/build.gradle.kts');
    expect(app, isNot(contains('com.google.gms')));
    expect(app, isNot(contains('com.google.firebase')));
    expect(
      app,
      contains('if (!project.hasProperty("hollow.fdroid")) {\n'
          '    apply(from = "play-services.gradle")\n}'),
    );
    final play = File('android/app/play-services.gradle');
    expect(play.existsSync(), !prepared);
    if (prepared) return;
    for (final line in [
      "apply plugin: 'com.google.gms.google-services'",
      "implementation platform('com.google.firebase:firebase-bom:",
      "implementation 'com.google.firebase:firebase-messaging'",
    ]) {
      expect(play.readAsStringSync(), contains(line));
    }
    // A Kotlin script applied to the app crashes lintVital, so every release
    // build fails while debug builds and analyze stay green.
    expect(app, isNot(matches(RegExp(r'apply\([^)]*\.kts'))));
  });

  test('Gradle refuses the F-Droid build without its Dart flag', () {
    expect(
      _read('android/app/build.gradle.kts'),
      contains('if (project.hasProperty("hollow.fdroid")) {\n'
          '    val flag = "HOLLOW_FDROID="'),
    );
    // What runs it for real, in CI.
    expect(_read('scripts/android_release_checks.sh'),
        contains(r'if out="$(fdroid)" || ! grep -qF'));
    expect(_read('.github/workflows/ci.yml'),
        contains('bash scripts/android_release_checks.sh'));
  });

  test('no other plugin brings Google or Firebase to Android', () {
    final gone = {..._scriptList('DROP_DIRECT'), ..._scriptList('DROP_TRANSITIVE')};
    final config =
        jsonDecode(_read('.dart_tool/package_config.json')) as Map;
    final base = File('.dart_tool/package_config.json').absolute.uri;
    var seen = 0;
    for (final p in (config['packages'] as List).cast<Map>()) {
      if (gone.contains(p['name'])) continue;
      final root = base.resolve(p['rootUri'] as String).toFilePath();
      for (final name in ['build.gradle', 'build.gradle.kts']) {
        final gradle = File('$root/android/$name');
        if (!gradle.existsSync()) continue;
        seen++;
        expect(googleLines(gradle.readAsStringSync()), isEmpty,
            reason: '${p['name']}: F-Droid refuses it');
      }
    }
    expect(seen, greaterThan(10), reason: 'the scan found the plugins');

    final ours = _packageGradle().toList();
    expect(ours, contains('rust_builder/android/build.gradle'));
    expect(ours, contains('packages/flutter_webrtc/android/build.gradle'));
    for (final path in ours) {
      expect(googleLines(_read(path)), isEmpty, reason: path);
    }
  });

  // One line per artifact family their scanner or a reviewer refuses.
  for (final (line, caught) in [
    ('implementation("com.google.mlkit:barcode-scanning:17.3.0")', true),
    ('implementation("com.android.billingclient:billing:7.0.0")', true),
    ('implementation("com.google.android.play:review:2.0.1")', true),
    ('implementation("me.example:play-services-shim:1.0")', true),
    ('/* maps */ implementation("com.google.android.gms:play-services-maps:1")', true),
    ('val x = 1 // com.google.firebase:firebase-bom', true),
    ('// implementation("com.google.firebase:firebase-bom")', false),
    ('implementation("com.google.android.material:material:1.12.0")', false),
    ('implementation("com.google.code.gson:gson:2.11.0")', false),
  ]) {
    test('the Google pattern ${caught ? 'catches' : 'passes'} $line', () {
      expect(googleLines(line), caught ? [line] : isEmpty);
    });
  }

  test('the script drops from the lockfile just what nothing else needs', () {
    final graph = File('.dart_tool/package_graph.json');
    final json = jsonDecode(graph.readAsStringSync()) as Map;
    final deps = <String, List<String>>{
      for (final p in (json['packages'] as List).cast<Map>())
        p['name'] as String: [
          ...(p['dependencies'] as List).cast<String>(),
          ...((p['devDependencies'] as List?) ?? const []).cast<String>(),
        ],
    };
    final direct = _scriptList('DROP_DIRECT').toSet();
    final kept = <String>{};
    final queue = ['hollow'];
    while (queue.isNotEmpty) {
      final name = queue.removeLast();
      if (direct.contains(name) || !kept.add(name)) continue;
      queue.addAll(deps[name] ?? const []);
    }
    expect(
      deps.keys.toSet().difference(kept),
      {...direct, ..._scriptList('DROP_TRANSITIVE')},
      reason: 'DROP_TRANSITIVE in $_script is out of date',
    );
  }, skip: skip);

  group('prepare.sh', () {
    late Directory tree;

    /// What the script reads and writes, copied aside.
    setUp(() {
      tree = Directory.systemTemp.createTempSync('fdroid_prepare');
      final files = [
        'pubspec.yaml',
        'pubspec.lock',
        'android/build.gradle.kts',
        'android/settings.gradle.kts',
        'android/gradle.properties',
        'android/app/build.gradle.kts',
        'android/app/play-services.gradle',
        ..._scriptList('DROP_TESTS'),
        for (final f in _dartFiles('lib')) f.path,
        for (final f in _dartFiles('integration_test')) f.path,
        ..._packageGradle(),
      ];
      for (final path in files) {
        File('${tree.path}/$path')
          ..parent.createSync(recursive: true)
          ..writeAsStringSync(_read(path));
      }
    });
    tearDown(() => tree.deleteSync(recursive: true));

    ProcessResult run() => Process.runSync('bash', [_script, tree.path]);

    Map<String, String> snapshot() => {
          for (final f in tree.listSync(recursive: true).whereType<File>())
            f.path: f.readAsStringSync(),
        };

    String at(String path) => File('${tree.path}/$path').readAsStringSync();

    test('leaves no firebase or google-services line behind', () {
      final before = _read('pubspec.lock');
      final r = run();
      expect(r.exitCode, 0, reason: '${r.stderr}');

      final needle = RegExp('firebase|flutterfire|google.services',
          caseSensitive: false);
      for (final path in [
        'pubspec.yaml',
        'pubspec.lock',
        'android/build.gradle.kts',
        'android/settings.gradle.kts',
      ]) {
        expect(at(path), isNot(matches(needle)), reason: path);
      }
      final app = at('android/app/build.gradle.kts')
          .split('\n')
          .where((l) => !l.trimLeft().startsWith('//'));
      expect(app.join('\n'), isNot(matches(RegExp('firebase|google-services'))));
      for (final gone in [
        'android/app/play-services.gradle',
        ..._scriptList('DROP_TESTS'),
      ]) {
        expect(File('${tree.path}/$gone').existsSync(), isFalse, reason: gone);
      }
      expect(at(_fcm), _read(_fcmTwin));
      expect(at('android/gradle.properties'), endsWith('\n$_mark\n'));

      // Nothing else moved: each lockfile entry left is one it had, whole.
      final entry = RegExp(r'^  (\w+):\n(?:    .*\n)+', multiLine: true);
      Map<String, String> entries(String lock) => {
            for (final m in entry.allMatches(lock)) m.group(1)!: m.group(0)!,
          };
      final was = entries(before), now = entries(at('pubspec.lock'));
      expect(was.length - now.length,
          _scriptList('DROP_DIRECT').length + _scriptList('DROP_TRANSITIVE').length);
      for (final e in now.entries) {
        expect(e.value, was[e.key]);
      }
      // The neighbours of what went keep their own lines and comments.
      expect(at('pubspec.yaml'), contains('\n  path_provider: '));
      expect(at('pubspec.yaml'), contains('\n  flutter_local_notifications: '));
      expect(at('android/settings.gradle.kts'),
          contains('\n    id("com.android.application") version '));
    });

    test('a second run changes nothing', () {
      expect(run().exitCode, 0);
      final once = snapshot();
      final r = run();
      expect(r.exitCode, 0, reason: '${r.stderr}');
      expect(snapshot(), once);
    });

    // Each line it takes out, missing: it stops, and leaves the tree alone.
    for (final (path, line) in [
      ('pubspec.yaml', '  firebase_core: '),
      ('pubspec.yaml', '  firebase_messaging: '),
      ('pubspec.lock', '  _flutterfire_internals:'),
      ('pubspec.lock', '  firebase_messaging_web:'),
      ('android/settings.gradle.kts', '    id("com.google.gms.google-services")'),
      ('android/app/build.gradle.kts',
          '    apply(from = "play-services.gradle")'),
    ]) {
      test('stops when $path has no "${line.trim()}"', () {
        final file = File('${tree.path}/$path');
        final lines = file.readAsStringSync().split('\n');
        final at = lines.indexWhere((l) => l.startsWith(line));
        expect(at, isNonNegative);
        lines.removeAt(at);
        file.writeAsStringSync(lines.join('\n'));
        final before = snapshot();
        final r = run();
        expect(r.exitCode, isNot(0));
        expect('${r.stderr}', contains(path));
        expect(snapshot(), before);
      });
    }

    // Lines it knows nothing about: the last look finds them.
    for (final (path, line) in [
      ('pubspec.yaml', '  firebase_analytics: ^11.0.0'),
      ('pubspec.lock', '  firebase_analytics:'),
      ('android/app/build.gradle.kts',
          'dependencies { implementation("com.google.firebase:firebase-crashlytics") }'),
      ('android/build.gradle.kts', 'val x = "com.google.android.gms"'),
      ('android/app/build.gradle.kts',
          '/* scan */ dependencies { implementation("com.google.mlkit:x:1") }'),
      ('android/app/build.gradle.kts',
          'dependencies { implementation("com.android.billingclient:billing:7.0.0") }'),
      ('android/app/build.gradle.kts',
          'apply(from = "play-services.gradle.kts") // com.google.gms:x'),
      ('packages/flutter_webrtc/android/build.gradle',
          'dependencies { implementation "me.example:play-services-shim:1.0" }'),
      ('rust_builder/android/build.gradle',
          'dependencies { implementation "com.google.firebase:firebase-perf:1" }'),
      ('lib/main.dart', "import 'package:firebase_core/firebase_core.dart';"),
      ('integration_test/ui_probe_test.dart',
          "import 'package:firebase_messaging/firebase_messaging.dart';"),
    ]) {
      test('never says done with $line in $path', () {
        final file = File('${tree.path}/$path');
        final text = file.readAsStringSync();
        final target = path == 'pubspec.lock' ? '\nsdks:' : null;
        file.writeAsStringSync(target == null
            ? path == 'pubspec.yaml'
                ? text.replaceFirst('\ndependencies:\n', '\ndependencies:\n$line\n')
                : '$line\n$text'
            : text.replaceFirst(target, '\n$line$target'));
        final r = run();
        expect(r.exitCode, isNot(0));
        expect('${r.stderr}', contains('still'));
        expect(run().exitCode, isNot(0), reason: 'nor on a second run');
      });
    }
  },
      skip: Platform.isWindows ? 'bash, for a Linux build host' : skip);
}
