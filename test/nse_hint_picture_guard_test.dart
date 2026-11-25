/// The iOS Notification Service Extension hands a banner picture to ImageIO, so
/// it may only ever attach the app's own PNG: `push_hints/<master>.png` in the
/// group container, starting with the PNG signature, whatever path a hint names.
/// An older build's hints named `<master>.img`, the peer's own bytes, and an
/// update installs the extension before the app's first pass removes them.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

const _nse = 'ios/NotificationService/NotificationService.swift';

String _code() => File(_nse)
    .readAsStringSync()
    .replaceAll('\r\n', '\n')
    .split('\n')
    .map((l) => l.replaceFirst(RegExp(r'//.*$'), ''))
    .join('\n');

/// The body of `static func hintPicture`, up to the next declaration.
String _hintPicture(String code) {
  final at = code.indexOf('static func hintPicture(');
  expect(at, isNonNegative, reason: 'the one reader of a hint picture');
  final end = code.indexOf(
    RegExp(r'\n  (?:private |static |override )*func '),
    at + 1,
  );
  return code.substring(at, end < 0 ? code.length : end);
}

void main() {
  test('only hintPicture\'s bytes become an attachment', () {
    final code = _code();
    expect(
      RegExp(r'\.attachments\s*=\s*\[\s*[^\]\s]').allMatches(code).length,
      1,
      reason: 'one site attaches anything; clearing them is fine',
    );
    expect(
      code,
      contains('if let bytes = Self.hintPicture(entry, in: container),'),
    );
    expect(code, contains('let attachment = makeAvatarAttachment(bytes)'));
    expect(
      RegExp(r'makeAvatarAttachment\(\s*_\s+bytes:\s*Data\s*\)').hasMatch(code),
      isTrue,
      reason: 'the attachment takes checked bytes, never a path',
    );
    expect(
      code,
      isNot(contains('entry["avatar"] as? String,\n')),
      reason: 'a hint\'s path is never opened as given',
    );
  });

  test(
    'hintPicture reads only <master>.png under push_hints and checks the PNG signature',
    () {
      final body = _hintPicture(_code());
      expect(
        body,
        contains('appendingPathComponent("push_hints", isDirectory: true)'),
      );
      expect(body, contains(r'let name = "\(master).png"'));
      expect(body, contains('named.hasSuffix(".png")'));
      expect(body, contains('(named as NSString).lastPathComponent == name'));
      expect(
        body,
        contains('CharacterSet.alphanumerics.contains(\$0) && \$0.isASCII'),
      );
      expect(body, contains('bytes.starts(with: pngSignature)'));
      expect(
        body,
        isNot(contains('fileURLWithPath')),
        reason: 'the hint\'s own path is never read',
      );
      expect(
        _code(),
        contains('[0x89, 0x50, 0x4E, 0x47, 0x0D, 0x0A, 0x1A, 0x0A]'),
      );
    },
  );
}
