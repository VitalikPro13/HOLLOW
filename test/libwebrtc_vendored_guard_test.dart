import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Guard: the desktop plugin builds ONLY against the vendored, patched
/// libwebrtc (`packages/flutter_webrtc/third_party/libwebrtc`).
///
/// Upstream flutter_webrtc 1.8.0 (#2314) lets the environment variable
/// `FLUTTER_WEBRTC_LIBWEBRTC_DIR` name another folder. Another binary under
/// our patched headers is a vtable and struct layout mismatch at run time
/// (BUILDING.md: binaries and headers move together), so the variable is
/// inert unless it names the vendored folder itself.
void main() {
  const thirdParty = 'packages/flutter_webrtc/third_party';
  const vendored = '$thirdParty/libwebrtc';

  String read(String path) {
    final f = File(path);
    expect(f.existsSync(), isTrue, reason: '$path missing (run from the root)');
    return f.readAsStringSync().replaceAll('\r\n', '\n');
  }

  test('the bootstrap names only the vendored folder', () {
    final cmake = read('$thirdParty/CMakeLists.txt');
    final sets = RegExp(
      r'set\(LIBWEBRTC_DIR\s+([^)]*)\)',
    ).allMatches(cmake).map((m) => m.group(1)!.trim()).toList();
    expect(sets, [
      '"\${LIBWEBRTC_THIRD_PARTY_DIR}/libwebrtc"',
    ], reason: 'LIBWEBRTC_DIR is set once, to the vendored folder');
    // The variable is read only to compare it with that folder.
    final reads = RegExp(
      r'\$ENV\{FLUTTER_WEBRTC_LIBWEBRTC_DIR\}',
    ).allMatches(cmake).length;
    expect(reads, 1, reason: 'one read, inside the ignore check');
    expect(cmake, contains('FLUTTER_WEBRTC_LIBWEBRTC_DIR ignored'));
    for (final platform in ['windows', 'linux', 'elinux']) {
      final file = read('packages/flutter_webrtc/$platform/CMakeLists.txt');
      expect(
        file,
        isNot(contains('FLUTTER_WEBRTC_LIBWEBRTC_DIR')),
        reason: '$platform/CMakeLists.txt must not read the variable',
      );
    }
  });

  final cmakeOnPath =
      Process.runSync(Platform.isWindows ? 'where' : 'which', [
        'cmake',
      ]).exitCode ==
      0;

  // Configures the real bootstrap (no compiler needed) and prints the folder
  // it settled on.
  ProcessResult configure(Directory work, Map<String, String> env) {
    final probe = Directory('${work.path}/probe')..createSync();
    File('${probe.path}/CMakeLists.txt').writeAsStringSync('''
cmake_minimum_required(VERSION 3.14)
project(libwebrtc_guard NONE)
include("${Directory(thirdParty).absolute.path.replaceAll('\\', '/')}/CMakeLists.txt")
message(STATUS "GUARD LIBWEBRTC_DIR=\${LIBWEBRTC_DIR}")
''');
    return Process.runSync('cmake', [
      '-S',
      probe.path,
      '-B',
      '${work.path}/build',
      '-DCMAKE_SYSTEM_NAME=Linux',
    ], environment: env);
  }

  String settled(ProcessResult r) {
    final out = '${r.stdout}${r.stderr}';
    expect(r.exitCode, 0, reason: out);
    final m = RegExp(r'GUARD LIBWEBRTC_DIR=(.*)').firstMatch(out);
    expect(m, isNotNull, reason: out);
    return File(m!.group(1)!.trim()).resolveSymbolicLinksSync();
  }

  test('FLUTTER_WEBRTC_LIBWEBRTC_DIR naming another build is ignored', () {
    final work = Directory.systemTemp.createTempSync('libwebrtc_guard');
    addTearDown(() => work.deleteSync(recursive: true));
    // A complete-looking stock build elsewhere.
    final decoy = Directory('${work.path}/decoy/libwebrtc');
    Directory('${decoy.path}/lib').createSync(recursive: true);
    Directory('${decoy.path}/include').createSync(recursive: true);
    File('${decoy.path}/lib/libwebrtc.so').writeAsStringSync('');
    File('${decoy.path}/include/libwebrtc.h').writeAsStringSync('');
    final own = Directory(vendored).resolveSymbolicLinksSync();

    final r = configure(work, {'FLUTTER_WEBRTC_LIBWEBRTC_DIR': decoy.path});
    expect(settled(r), own);
    expect(
      '${r.stdout}${r.stderr}',
      contains('FLUTTER_WEBRTC_LIBWEBRTC_DIR ignored'),
    );

    // Naming the vendored folder itself changes nothing and warns nothing.
    final same = Directory('${work.path}/same')..createSync();
    final r2 = configure(same, {'FLUTTER_WEBRTC_LIBWEBRTC_DIR': own});
    expect(settled(r2), own);
    expect('${r2.stdout}${r2.stderr}', isNot(contains('ignored')));
  }, skip: cmakeOnPath ? false : 'SKIPPED: no cmake on PATH');
}
