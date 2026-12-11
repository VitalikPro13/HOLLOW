/// Without Apple's filtering entitlement the iOS Notification Service Extension
/// must deliver every push, so a wake with nothing new behind it (the app on
/// screen already has it, or the fetch read only what this phone holds) goes into
/// the notification list QUIETLY: passive, no sound, the neutral text, and never
/// through the handler that removes the conversation's older banners (a quiet
/// entry must not take an unread banner's place).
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

/// The statements of the `if <condition> {` block that starts at [from].
String _block(String code, int from) {
  final open = code.indexOf('{', from);
  var depth = 0;
  for (var i = open; i < code.length; i++) {
    if (code[i] == '{') depth++;
    if (code[i] == '}' && --depth == 0) return code.substring(open, i + 1);
  }
  fail('unbalanced block at $from');
}

List<String> _blocks(String code, Pattern condition) =>
    condition.allMatches(code).map((m) => _block(code, m.start)).toList();

void main() {
  final code = _code();

  test('a quiet entry is passive and silent', () {
    final quiet = _block(code, code.indexOf('static func quiet('));
    expect(quiet, contains('content.interruptionLevel = .passive'));
    expect(quiet, contains('content.sound = nil'));
  });

  test('a fetch that read nothing new delivers a quiet neutral entry', () {
    final blocks = _blocks(code, RegExp(r'if Self\.nothingNew\(json\)'));
    expect(blocks, hasLength(2), reason: 'the DM and the channel fetch');
    for (final b in blocks) {
      expect(b, contains('deliverQuiet(content, plainHandler)'));
      expect(b, contains('return'));
    }
  });

  test('the app on screen gets a quiet neutral entry first, and no fetch', () {
    final blocks = _blocks(code, RegExp(r'if appIsActive\(container\) \{'));
    expect(blocks, hasLength(2), reason: 'the DM and the channel wake');
    for (final b in blocks) {
      expect(b, contains('deliverQuiet(content, plainHandler)'));
      expect(b, isNot(contains('hollow_push_fetch_and_decrypt')));
    }
    // Before App Lock and before the hints, in both paths.
    final dm = code.indexOf('if appIsActive(container) {');
    final channel = code.indexOf('if appIsActive(container) {', dm + 1);
    final fnChannel = code.indexOf('private func handleChannelWake(');
    expect(dm, lessThan(fnChannel));
    expect(dm, lessThan(code.indexOf('if appLockOn(container) {')));
    expect(dm, lessThan(code.indexOf('push_hints/hints.json")\n')));
    expect(channel, greaterThan(fnChannel));
    expect(channel, lessThan(code.indexOf('if appLockOn(container) {', fnChannel)));
  });

  test('on screen, a server this phone hides keeps nothing a tap could open', () {
    final fnChannel = code.indexOf('private func handleChannelWake(');
    final onScreen = code.indexOf('if appIsActive(container) {', fnChannel);
    final block = _block(code, onScreen);
    final hidden = block.indexOf('hollow_push_server_hidden(');
    expect(hidden, isNot(-1), reason: 'the on-screen entry skips the age gate');
    final strip = _block(block, hidden);
    expect(strip, contains('content.threadIdentifier = "hollow"'));
    expect(strip, contains('content.userInfo = [:]'));
    expect(hidden, lessThan(block.indexOf('deliverQuiet(content, plainHandler)')));
  });

  test('a sender without a hint is still fetched', () {
    expect(code, contains('let entry = map[sender] as? [String: Any] {'));
  });

  test('a quiet entry is neutral and replaces only earlier quiet ones', () {
    final quiet = _block(code, code.indexOf('private func deliverQuiet('));
    expect(quiet, contains('Self.quiet(content)'));
    expect(quiet, contains('deliverHidden(content)'));
    expect(quiet, contains('Self.olderQuiet('));
    expect(quiet, contains('interruptionLevel == .passive'));
    final older = _block(code, code.indexOf('static func olderQuiet('));
    expect(older, contains(r'$0.quiet && $0.thread == thread'));
  });

  test('only an empty array counts as nothing new', () {
    final body = _block(code, code.indexOf('static func nothingNew('));
    expect(body, contains('as? [Any]'));
    expect(body, contains('return arr.isEmpty'));
  });
}
