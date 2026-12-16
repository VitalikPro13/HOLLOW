/// A wake with nothing new behind it (the app on screen already has it, the
/// fetch read only what this phone holds, a stranger's or unsealed wake, a
/// server this phone hides) shows NOTHING where the extension holds Apple's
/// filtering entitlement (production only). Elsewhere it goes into the list
/// QUIETLY: passive, no sound, the neutral text, and never through the handler
/// that removes the conversation's older banners (a quiet entry must not take
/// an unread banner's place). App Lock, a fetch that read nothing and anything
/// Rust could not read (a locked key file, an unreadable age gate) keep the
/// generic or neutral banner: they may hide a real message.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';

const _nse = 'ios/NotificationService/NotificationService.swift';

String _read(String path) => File(path).readAsStringSync().replaceAll('\r\n', '\n');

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

  test('nothing is shown only where the build holds the filtering entitlement', () {
    final mayFilter = code.substring(code.indexOf('static let mayFilter'));
    expect(
      mayFilter.substring(0, mayFilter.indexOf('\n\n')),
      contains('forInfoDictionaryKey: "HollowNseFiltering") as? String) == "YES"'),
    );
    final show = _block(code, code.indexOf('private func showNothing('));
    final drop = _block(show, show.indexOf('if Self.mayFilter {'));
    expect(drop, contains('handler(UNNotificationContent())'));
    expect(show, contains('fallback()'));
    expect('UNNotificationContent()'.allMatches(code), hasLength(1),
        reason: 'an empty content anywhere else drops a push unguarded');
  });

  test('a refused wake shows nothing; no group, no identity or an unread wake alerts', () {
    // No App Group container, then no identity in it: nothing was read, so the
    // push shows as APNs sent it (a group missing from the profile, an app whose
    // data stayed in its own folder).
    final groupAt = code.indexOf('forSecurityApplicationGroupIdentifier: appGroupId)\n    else');
    final identityAt = code.indexOf('guard identityPresent() else');
    expect(groupAt, isNot(-1));
    expect(identityAt, greaterThan(groupAt), reason: 'the container is resolved first');
    expect(identityAt, lessThan(code.indexOf('switch openWake(')));
    for (final at in [groupAt, identityAt]) {
      final arm = _block(code, code.indexOf('else {', at));
      expect(arm, contains('contentHandler(content)'));
      expect(arm, isNot(contains('showNothing')));
    }
    // No branch on the identity withholds a push.
    for (final m in RegExp(r'identityPresent\(\)').allMatches(code)) {
      final line = code.substring(m.start, code.indexOf('\n', m.start));
      expect(line, isNot(contains('showNothing')));
      if (line.contains('{')) {
        expect(_block(code, m.start), isNot(contains('showNothing')), reason: line);
      }
    }
    expect(RegExp(r'contentHandler\(identityPresent\(\) \? content : request\.content\)').allMatches(code),
        hasLength(2), reason: 'an install wiped mid-fetch: the push as APNs sent it');

    final verdicts = _block(code, code.indexOf('switch openWake(request.content.userInfo, groupRoot)'));
    String arm(String name) {
      final from = verdicts.indexOf('case .$name');
      expect(from, isNot(-1), reason: 'no .$name arm');
      final next = verdicts.indexOf('case .', from + 1);
      return verdicts.substring(from, next == -1 ? verdicts.length : next);
    }

    expect(arm('refused'), contains('showNothing(contentHandler) { contentHandler(content) }'));
    final unreadable = arm('unreadable');
    expect(unreadable, contains('contentHandler(content)'));
    expect(unreadable, contains('return'));
    expect(unreadable, isNot(contains('showNothing')),
        reason: 'a key file that will not read (before the first unlock) is no empty wake');

    // Only Rust's refused status reads as refused; anything else did not judge it.
    final open = _block(code, code.indexOf('func openWake('));
    expect(open, contains('var status = Int32(HOLLOW_WAKE_UNREADABLE)'));
    expect(open, contains('hollow_push_open_wake(dataDir, json, &status)'));
    expect(open, contains('return status == Int32(HOLLOW_WAKE_REFUSED) ? .refused : .unreadable'));
    expect(RegExp(r'return \.refused').allMatches(open), isEmpty);
    expect('.refused'.allMatches(open), hasLength(1));
  });

  test('a wake with nothing new behind it shows nothing', () {
    final blocks = [
      ..._blocks(code, RegExp(r'if Self\.nothingNew\(json\)')),
      ..._blocks(code, RegExp(r'if appIsActive\(container\) \{')),
    ];
    expect(blocks, hasLength(4));
    for (final b in blocks) {
      expect(b, contains('showNothing(plainHandler) { deliverQuiet(content, plainHandler) }'));
    }
  });

  test('only a server Rust KNOWS this phone hides shows nothing', () {
    final fnChannel = code.indexOf('private func handleChannelWake(');
    final afterLock = code.indexOf('if appLockOn(container) {', fnChannel);
    final hiddenAt = code.indexOf('let hidden = identityPresent()', afterLock);
    expect(hiddenAt, isNot(-1));
    final definite = code.indexOf('if hidden == Int32(HOLLOW_SERVER_HIDDEN) {', hiddenAt);
    final maybe = code.indexOf('if hidden != Int32(HOLLOW_SERVER_SHOWN) {', hiddenAt);
    expect(definite, isNot(-1));
    expect(maybe, greaterThan(definite));
    final drop = _block(code, definite);
    expect(drop, contains('showNothing(plainHandler) { deliverHidden(content, contentHandler) }'));
    final unknown = _block(code, maybe);
    expect(unknown, contains('deliverHidden(content, contentHandler)'));
    expect(unknown, contains('content.userInfo = [:]'));
    expect(unknown, contains('content.threadIdentifier = "hollow"'));
    expect(unknown, isNot(contains('showNothing')), reason: 'an unreadable gate is no hidden server');
    expect(maybe, lessThan(code.indexOf('hollow_push_fetch_and_decrypt(', fnChannel)));
    // On screen, anything but a definite shown strips what a tap could open.
    final onScreen = _block(code, code.indexOf('if appIsActive(container) {', fnChannel));
    expect(onScreen, contains('hollow_push_server_hidden(dataDirPath, server) != Int32(HOLLOW_SERVER_SHOWN) {'));
  });

  test('a fetch that read nothing keeps the generic banner', () {
    final fnChannel = code.indexOf('private func handleChannelWake(');
    for (final at in [code.indexOf('hollow_push_fetch_and_decrypt('),
        code.indexOf('hollow_push_fetch_and_decrypt(', fnChannel)]) {
      final fetched = _block(code, at);
      final rest = code.substring(code.indexOf(fetched, at) + fetched.length);
      expect(rest.trimLeft(), startsWith('else {'), reason: 'the NULL arm moved');
      final nullArm = _block(rest, 0);
      expect(nullArm, isNot(contains('showNothing')));
      expect(nullArm, isNot(contains('deliverQuiet')));
      // What follows the NULL arm: the generic banner, or the push as APNs sent it.
      final tail = rest.indexOf('contentHandler(identityPresent() ? content : request.content)');
      expect(tail, isNot(-1));
      expect(rest.substring(nullArm.length, tail), isNot(contains('showNothing')));
    }
    final unread = _block(code, code.indexOf('if !shown && identityPresent()'));
    expect(unread, contains('deliverHidden(content, contentHandler)'));
    expect(unread, isNot(contains('showNothing')));
  });

  test('App Lock keeps the generic banner', () {
    final blocks = _blocks(code, RegExp(r'if appLockOn\(container\) \{'));
    expect(blocks, hasLength(2));
    for (final b in blocks) {
      expect(b, isNot(contains('showNothing')));
      expect(b, contains('deliverHidden(content, contentHandler)'));
    }
  });

  test('a heartbeat from the future is no proof the app is on screen', () {
    final fresh = _block(code, code.indexOf('static func heartbeatFresh(age: Double)'));
    expect(fresh, contains('return age >= 0 && age < 10.0'));
    final active = _block(code, code.indexOf('private func appIsActive('));
    expect(active, contains('Self.heartbeatFresh(age: Date().timeIntervalSince1970 - ts)'));
  });

  test('every withhold point is one of the cases above', () {
    // Refused wake, two on screen, two empty fetches, a hidden server, and the
    // function itself.
    expect('showNothing('.allMatches(code), hasLength(7),
        reason: 'a new withhold point needs its own case in this file');
  });

  test('only the production extension signs with the filtering entitlement', () {
    const key = 'com.apple.developer.usernotifications.filtering';
    expect(_read('ios/NotificationService/NotificationService.entitlements'),
        contains('<key>$key</key>\n\t<true/>'));
    expect(_read('ios/NotificationService/NotificationServiceDev.entitlements'),
        isNot(contains(key)));
    final dev = _read('ios/Flutter/Variant-dev.xcconfig');
    expect(dev, contains('HOLLOW_NSE_ENTITLEMENTS_full = NotificationService/NotificationServiceDev.entitlements'));
    expect(dev, contains('HOLLOW_NSE_FILTERING = NO'));
    expect(_read('ios/Flutter/Variant-prod.xcconfig'), contains('HOLLOW_NSE_FILTERING = YES'));
    expect(_read('ios/NotificationService/Info.plist'),
        contains('<key>HollowNseFiltering</key>\n\t<string>\$(HOLLOW_NSE_FILTERING)</string>'));
    final pbx = _read('ios/Runner.xcodeproj/project.pbxproj');
    expect('CODE_SIGN_ENTITLEMENTS = NotificationService/NotificationService.entitlements;'
        .allMatches(pbx), hasLength(3), reason: 'Debug, Release, Profile');
    expect(r'CODE_SIGN_ENTITLEMENTS = "$(HOLLOW_NSE_ENTITLEMENTS_$(HOLLOW_DEV_CAPABILITIES))";'
        .allMatches(pbx), hasLength(3), reason: 'the three dev configs');
  });
}
