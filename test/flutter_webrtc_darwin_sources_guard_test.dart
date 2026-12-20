import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Guard: the fork's Swift packages compile the shared darwin sources
/// through symlinks in `ios|macos/flutter_webrtc/Sources/flutter_webrtc`
/// into `common/darwin/Classes`. A source there must be the real file: the
/// 1.8.0 carry once left the old `ios/Classes` forwarders (a file that only
/// `#include`s `../../common/darwin/Classes/<itself>`) in their place, and
/// the iOS build failed on a missing include while macOS, which does not
/// compile those two files, built fine.
void main() {
  const root = 'packages/flutter_webrtc';
  const shared = '$root/common/darwin/Classes';
  final forwarder = RegExp(r'#include\s+"(\.\./)+common/darwin/Classes/');

  test('no shared darwin source is a forwarder to common/darwin', () {
    final dir = Directory(shared);
    expect(dir.existsSync(), isTrue, reason: '$shared missing (run from the root)');
    final offenders = <String>[];
    for (final f in dir.listSync(recursive: true).whereType<File>()) {
      if (!RegExp(r'\.(m|mm|c|cc|cpp|h)$').hasMatch(f.path)) continue;
      if (forwarder.hasMatch(f.readAsStringSync())) offenders.add(f.path);
    }
    expect(offenders, isEmpty, reason: 'shared sources replaced by forwarders');
  });

  test('every package source link resolves to a real file', () {
    for (final platform in ['ios', 'macos']) {
      final sources = Directory('$root/$platform/flutter_webrtc/Sources/flutter_webrtc');
      expect(sources.existsSync(), isTrue, reason: '${sources.path} missing');
      var links = 0;
      for (final e in sources.listSync(recursive: true, followLinks: false)) {
        if (e is! Link) continue;
        links++;
        final target = File(e.resolveSymbolicLinksSync());
        expect(target.existsSync(), isTrue, reason: '${e.path} dangles');
        expect(
          forwarder.hasMatch(target.readAsStringSync()),
          isFalse,
          reason: '${e.path} reaches a forwarder, not the source',
        );
      }
      expect(links, greaterThan(10), reason: '$platform sources are links into $shared');
    }
  }, skip: Platform.isWindows ? 'a Windows checkout writes symlinks as text files' : false);
}
