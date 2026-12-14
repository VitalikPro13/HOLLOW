// The noise suppression fallback reason crosses seam 2 as a number (Rust's
// `ns::Fallback`) and each port names it for Dart. A port whose table lags
// Rust maps a new reason to "error", and the settings line then blames a
// DPDFNet failure that never happened.
import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

/// Rust's `Fallback` variants in value order, as snake_case wire names.
List<String> _rustFallbacks() {
  final src = File('rust/hollow_voice/src/ns.rs').readAsStringSync();
  final body =
      RegExp(r'pub enum Fallback \{([^}]*)\}').firstMatch(src)!.group(1)!;
  final named = <int, String>{};
  for (final m in RegExp(r'(\w+) = (\d+),').allMatches(body)) {
    final snake = m
        .group(1)!
        .replaceAllMapped(
            RegExp(r'(?<=[a-z])([A-Z])'), (c) => '_${c.group(1)}')
        .toLowerCase();
    named[int.parse(m.group(2)!)] = snake;
  }
  return [for (var i = 0; i < named.length; i++) named[i]!];
}

/// The quoted names of the table declared at [decl] in [path], in order.
List<String> _table(String path, String decl) {
  final src = File(path).readAsStringSync();
  final at = src.indexOf(decl);
  expect(at, isNonNegative, reason: '$decl in $path');
  final end = src.indexOf('}', at);
  return [
    for (final m in RegExp(r'"(\w+)"').allMatches(src.substring(at, end)))
      m.group(1)!
  ];
}

void main() {
  test('every port names each Rust fallback reason, in Rust order', () {
    final rust = _rustFallbacks();
    expect(rust, containsAllInOrder(['none', 'narrowband', 'slow', 'error']));
    expect(rust, contains('few_cores'));
    final last = rust.length - 1;
    const ports = {
      'packages/flutter_webrtc/common/cpp/src/flutter_webrtc.cc':
          ('kFallbacks[]', 'st->fallback <= '),
      'packages/flutter_webrtc/common/darwin/Classes/CaptureGainProcessor.m':
          ('kVoiceFallbacks[]', 'st->fallback <= '),
      'packages/flutter_webrtc/android/src/main/java/com/cloudwebrtc/webrtc/audio/CaptureGainProcessor.java':
          ('FALLBACKS =', 'f <= '),
    };
    for (final MapEntry(key: path, value: (decl, bound)) in ports.entries) {
      expect(_table(path, decl), rust, reason: path);
      final src = File(path).readAsStringSync();
      expect(src, contains('$bound$last ?'), reason: '$path bound');
    }
  });
}
