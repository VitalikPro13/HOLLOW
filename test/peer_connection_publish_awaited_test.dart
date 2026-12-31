import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Guard: every `addTrack`/`addTransceiver` on a peer connection is awaited,
/// and so is every private helper that awaits one.
///
/// Since flutter_webrtc 1.8.0 (#2145) Windows runs both on a worker thread
/// and answers Dart when the native call returns, so a call that is not
/// awaited no longer finishes before the next one: an un-awaited mic
/// `addTrack` let `createOffer` overtake it (an offer with no mic, a silent
/// call; regression gate G4) and let the SFrame sender bind before the sender
/// existed. The other platforms still finish in order, so only Windows shows it.
/// A helper's publish is awaited inside it, which helps nobody if its caller
/// does not await the helper: the P0 above was exactly that shape.
void main() {
  // A stream's `addTrack` only lists the track; a connection's publishes.
  final publish = RegExp(r'([A-Za-z0-9_]+!?)\.(addTrack|addTransceiver)\(');
  final streamReceiver = RegExp(r'[sS]tream!?$');
  final declaration = RegExp(
    r'^\s*(?:static\s+)?(?:Future(?:<[^(]*>)?|void)\s+(\w+)\s*(?:<[^>(]*>)?\(',
  );
  final awaited = RegExp(r'\bawait\s*$');
  // `_chain = _chain.then((_) => helper())` runs the helper after the one
  // before it: the chain is the ordering.
  final chained = RegExp(r'\.then\(\(\w*\)\s*=>\s*$');

  final sources = <String, List<String>>{};
  for (final f in Directory('lib').listSync(recursive: true).whereType<File>()) {
    if (f.path.endsWith('.dart')) sources[f.path] = f.readAsLinesSync();
  }
  bool isComment(String line) => line.trimLeft().startsWith('//');
  String? enclosing(List<String> lines, int i) {
    for (var j = i; j >= 0; j--) {
      final m = declaration.firstMatch(lines[j]);
      if (m != null) return m.group(1);
    }
    return null;
  }

  // Private helpers whose own body awaits a publish.
  final helpers = <String>{};
  final offenders = <String>[];
  sources.forEach((path, lines) {
    for (var i = 0; i < lines.length; i++) {
      final line = lines[i];
      if (isComment(line)) continue;
      for (final m in publish.allMatches(line)) {
        if (streamReceiver.hasMatch(m.group(1)!)) continue;
        if (!awaited.hasMatch(line.substring(0, m.start))) {
          offenders.add('$path:${i + 1}: ${line.trim()}');
        }
        final name = enclosing(lines, i);
        if (name != null && name.startsWith('_')) helpers.add(name);
      }
    }
  });

  test('peer connection publishes are awaited in lib/', () {
    expect(offenders, isEmpty, reason: 'await these:\n${offenders.join('\n')}');
  });

  test('helpers that publish are awaited by their callers', () {
    expect(helpers, containsAll(['_sendMic', '_sendMicTo']),
        reason: 'the helper scan no longer finds the mic publish');
    final unawaited = <String>[];
    sources.forEach((path, lines) {
      for (var i = 0; i < lines.length; i++) {
        final line = lines[i];
        if (isComment(line) || declaration.hasMatch(line)) continue;
        for (final name in helpers) {
          for (final m in RegExp('(?<![\\w.])$name\\(').allMatches(line)) {
            final before = line.substring(0, m.start);
            if (awaited.hasMatch(before) || chained.hasMatch(before)) continue;
            unawaited.add('$path:${i + 1}: ${line.trim()}');
          }
        }
      }
    });
    expect(unawaited, isEmpty,
        reason: 'await these publishing helpers:\n${unawaited.join('\n')}');
  });
}
