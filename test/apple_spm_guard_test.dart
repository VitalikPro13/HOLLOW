/// iOS and macOS build with Swift Package Manager alone: every Flutter plugin
/// they use has a Package.swift, hollow_core is the apps' own framework target
/// (cargokit in its first phase, so a failed Rust build fails Xcode), and
/// Swift packages resolve only from the committed Package.resolved.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

String _read(String path) => File(path).readAsStringSync().replaceAll('\r\n', '\n');

/// The pbxproj object [id] (its `= { ... };` body).
String _object(String pbx, String id) {
  final start = pbx.indexOf(RegExp('\\t\\t$id /\\*[^*]*\\*/ = \\{'));
  expect(start, isNot(-1), reason: 'object $id');
  return pbx.substring(start, pbx.indexOf('\n\t\t};', start));
}

String _targetId(String pbx, String name) {
  final m = RegExp('\\t\\t([0-9A-F]{24}) /\\* $name \\*/ = \\{\\n\\t\\t\\tisa = PBXNativeTarget;')
      .firstMatch(pbx);
  expect(m, isNotNull, reason: 'target $name');
  return m!.group(1)!;
}

/// The ids listed under [key] in [object].
List<String> _list(String object, String key) {
  final m = RegExp('$key = \\(([^)]*)\\);').firstMatch(object);
  return m == null
      ? const []
      : RegExp('([0-9A-F]{24})').allMatches(m.group(1)!).map((m) => m.group(1)!).toList();
}

void main() {
  test('hollow_core is no Flutter plugin on Apple', () {
    final pubspec = _read('rust_builder/pubspec.yaml');
    expect(pubspec, isNot(contains('ios:')));
    expect(pubspec, isNot(contains('macos:')));
    for (final platform in ['android', 'linux', 'windows']) {
      expect(pubspec, contains('      $platform:\n        ffiPlugin: true'));
    }
    final podspecs = Directory('rust_builder')
        .listSync(recursive: true)
        .where((e) => e.path.endsWith('.podspec'));
    expect(podspecs, isEmpty);
  });

  for (final platform in ['ios', 'macos']) {
    group('$platform/Runner.xcodeproj', () {
      final pbx = _read('$platform/Runner.xcodeproj/project.pbxproj');

      test('the hollow_core target builds Rust first and fails loudly', () {
        final target = _object(pbx, _targetId(pbx, 'hollow_core'));
        expect(target, contains('productType = "com.apple.product-type.framework";'));
        final first = _object(pbx, _list(target, 'buildPhases').first);
        expect(first, contains('isa = PBXShellScriptBuildPhase;'));
        expect(first, contains('alwaysOutOfDate = 1;'));
        expect(first, contains(r'rust_builder/cargokit/build_xcode.sh'));
        expect(first, contains(r'"$(BUILT_PRODUCTS_DIR)/libhollow_core.a"'));
        // Every configuration force-loads the library cargo just wrote.
        final configs = RegExp(r'PRODUCT_NAME = hollow_core;').allMatches(pbx).length;
        expect(configs, platform == 'ios' ? 6 : 3);
        expect(
            RegExp(r'"-force_load",\s*"\$\(BUILT_PRODUCTS_DIR\)/libhollow_core.a",')
                .allMatches(pbx)
                .length,
            configs);
      });

      test('Runner links and embeds hollow_core.framework', () {
        final runner = _object(pbx, _targetId(pbx, 'Runner'));
        expect(runner, isNot(contains('hollow_core')),
            reason: 'linked through its phases, not a setting');
        expect(pbx, contains('hollow_core.framework in Frameworks */,'));
        expect(
            pbx,
            matches(RegExp(r'hollow_core\.framework in (Embed Frameworks|Bundle Framework) \*/ = '
                r'\{isa = PBXBuildFile; fileRef = [0-9A-F]{24} /\* hollow_core\.framework \*/; '
                r'settings = \{ATTRIBUTES = \(CodeSignOnCopy, RemoveHeadersOnCopy, \); \}; \};')));
        final deps = _list(runner, 'dependencies')
            .map((id) => _object(pbx, id))
            .where((d) => d.contains('/* hollow_core */'));
        expect(deps, hasLength(1));
      });
    });
  }

  test('the push extension links the same framework, never embeds it', () {
    final pbx = _read('ios/Runner.xcodeproj/project.pbxproj');
    final nse = _object(pbx, _targetId(pbx, 'NotificationService'));
    final frameworks = _object(
        pbx,
        _list(nse, 'buildPhases')
            .firstWhere((id) => _object(pbx, id).contains('isa = PBXFrameworksBuildPhase;')));
    expect(frameworks, contains('hollow_core.framework in Frameworks'));
    expect(nse, isNot(contains('[CP]')));
    expect(pbx, isNot(contains('Pods_NotificationService')));
    expect(
        _list(nse, 'dependencies')
            .map((id) => _object(pbx, id))
            .where((d) => d.contains('/* hollow_core */')),
        hasLength(1));
    final podfile = File('ios/Podfile');
    if (podfile.existsSync()) {
      expect(podfile.readAsStringSync(), isNot(contains('hollow_core')));
    }
  });

  test('a cargokit run that produced nothing never links an old library', () {
    final script = _read('rust_builder/cargokit/build_xcode.sh');
    expect(script, contains('set -euo pipefail'));
    final remove = script.indexOf(r'rm -f "$OUT"');
    final build = script.indexOf('run_build_tool.sh" build-pod');
    expect(remove, greaterThan(0));
    expect(build, greaterThan(remove));
    expect(script.indexOf(r'[[ ! -s "$OUT" ]]'), greaterThan(build));
  });

  test("super_clipboard's native halves carry no Apple plugin", () {
    final pubspec = _read('pubspec.yaml');
    for (final pkg in ['super_native_extensions', 'irondash_engine_context']) {
      expect(pubspec, contains('  $pkg:\n    path: packages/$pkg\n'));
      final vendored = _read('packages/$pkg/pubspec.yaml');
      expect(vendored, isNot(contains('      ios:')));
      expect(vendored, isNot(contains('      macos:')));
      expect(Directory('packages/$pkg/ios').existsSync(), isFalse);
      expect(Directory('packages/$pkg/macos').existsSync(), isFalse);
    }
    expect(
        File('packages/hollow_apple_clipboard/darwin/hollow_apple_clipboard/Package.swift')
            .existsSync(),
        isTrue);
  });

  test('no CocoaPods anywhere in the Apple apps', () {
    for (final platform in ['ios', 'macos']) {
      expect(File('$platform/Podfile').existsSync(), isFalse);
      expect(File('$platform/Podfile.lock').existsSync(), isFalse);
      expect(_read('$platform/Runner.xcodeproj/project.pbxproj'), isNot(contains('Pods')));
      expect(_read('$platform/Runner.xcworkspace/contents.xcworkspacedata'),
          isNot(contains('Pods')));
    }
    expect(Directory('third_party/apple_pods').existsSync(), isFalse);
    // A Pods include left in any xcconfig links whatever a stale, gitignored
    // Pods/ folder in an old checkout still holds.
    final configs = [
      for (final dir in ['ios', 'macos'])
        for (final f in Directory(dir).listSync(recursive: true, followLinks: false))
          if (f is File && f.path.endsWith('.xcconfig'))
            if (!RegExp(r'[/\\](Pods|\.symlinks|ephemeral)[/\\]').hasMatch(f.path)) f,
    ];
    expect(configs.length, greaterThanOrEqualTo(12));
    for (final config in configs) {
      expect(config.readAsStringSync(), isNot(contains('Pods')), reason: config.path);
    }
    for (final script in ['scripts/build_macos_release.sh', 'scripts/build_ios.sh']) {
      expect(_read(script), isNot(contains('pod install')));
    }
  });

  test('Swift packages resolve only from the committed lock', () {
    final ignore = _read('.gitignore');
    final resolve = _read('scripts/apple_spm_resolve.sh');
    expect(resolve, contains('-onlyUsePackageVersionsFromResolvedFile'));
    final workflow = _read('.github/workflows/release-apple.yml');
    for (final platform in ['ios', 'macos']) {
      final lock = '$platform/Runner.xcworkspace/xcshareddata/swiftpm/Package.resolved';
      expect(File(lock).existsSync(), isTrue, reason: lock);
      expect(ignore, contains('!$lock'));
      expect(workflow,
          matches(RegExp('name: Locks unchanged\\n\\s+run: git diff --exit-code -- [^\\n]*$lock')));
    }
    final ios = _read('scripts/build_ios_release.sh');
    expect(ios, contains('apple_spm_resolve.sh" ios'));
    expect(ios, contains('-onlyUsePackageVersionsFromResolvedFile'));
    final mac = _read('scripts/build_macos_release.sh');
    expect(mac.indexOf('apple_spm_resolve.sh" macos'), greaterThan(0));
    expect(mac.indexOf('apple_spm_resolve.sh" macos'),
        lessThan(mac.indexOf('\n  flutter build macos --release\n')));
    expect(_read('scripts/build_ios.sh'), contains('apple_spm_resolve.sh ios'));
  });
}
