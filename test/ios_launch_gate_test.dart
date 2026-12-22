/// An iOS push may launch a dead app behind the screen. That launch must not
/// boot: the Notification Service Extension shows and stores the push, and a
/// boot there started the node, joined the relay as an on-screen session,
/// posted a second banner and was frozen holding the shared database's lock
/// (RUNNINGBOARD 0xdead10cc, build 0.15.0 (67)).
library;

import 'dart:io';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/ios_launch_gate.dart';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  test('off iOS nothing is asked and nothing waits', () async {
    var asked = 0;
    final held = await IosLaunchGate.waitUntilOnScreen(
      ios: false,
      behindScreen: () async {
        asked++;
        return true;
      },
    );
    expect(held, isNull);
    expect(asked, 0);
  });

  test('an iOS launch on screen boots at once', () async {
    final held = await IosLaunchGate.waitUntilOnScreen(
      ios: true,
      behindScreen: () async => false,
    );
    expect(held, isNull);
  });

  test('a launch behind the screen waits until the app is shown', () async {
    var behind = true;
    var done = false;
    final wait = IosLaunchGate.waitUntilOnScreen(
      ios: true,
      behindScreen: () async => behind,
      poll: const Duration(milliseconds: 10),
    ).then((held) {
      done = true;
      return held;
    });
    await Future<void>.delayed(const Duration(milliseconds: 100));
    expect(done, isFalse, reason: 'no boot while behind the screen');
    behind = false;
    final held = await wait.timeout(const Duration(seconds: 5));
    expect(held, isNotNull);
  });

  test('a lifecycle change releases it without waiting for the poll', () async {
    var behind = true;
    final wait = IosLaunchGate.waitUntilOnScreen(
      ios: true,
      behindScreen: () async => behind,
      poll: const Duration(hours: 1),
    );
    await Future<void>.delayed(const Duration(milliseconds: 20));
    behind = false;
    WidgetsBinding.instance.handleAppLifecycleStateChanged(
      AppLifecycleState.resumed,
    );
    expect(await wait.timeout(const Duration(seconds: 5)), isNotNull);
  });

  test('a platform that cannot answer boots as before, and says so', () async {
    final held = await IosLaunchGate.waitUntilOnScreen(
      ios: true,
      behindScreen: () async => throw MissingPluginException(),
    );
    expect(held, isNull);
    expect(IosLaunchGate.unanswered, isTrue);
    await IosLaunchGate.waitUntilOnScreen(
      ios: true,
      behindScreen: () async => false,
    );
    expect(IosLaunchGate.unanswered, isFalse);
  });

  test('main() logs a gate that got no answer', () {
    final src = File('lib/main.dart').readAsStringSync();
    expect(
      src,
      matches(
        RegExp(
          r'if \(IosLaunchGate\.unanswered\)[\s\S]{0,120}gate channel missing',
        ),
      ),
    );
  });

  test('main() waits behind the screen before any boot step', () {
    final src = File('lib/main.dart').readAsStringSync();
    final gate = src.indexOf('await IosLaunchGate.waitUntilOnScreen()');
    expect(gate, isNonNegative);
    for (final step in [
      'initHollowDataDir(',
      'IosDataDirMigration.resolveAndMigrate(',
      'await RustLib.init()',
      'Firebase.initializeApp()',
      'runApp(',
    ]) {
      final at = src.indexOf(step);
      expect(at, isNonNegative, reason: step);
      expect(gate, lessThan(at), reason: '$step runs before the gate');
    }
  });

  test('the app answers whether iOS launched it behind the screen', () {
    final src = File('ios/Runner/AppDelegate.swift').readAsStringSync();
    expect(src, contains('name: "${IosLaunchGate.channelName}"'));
    expect(
      src,
      matches(
        RegExp(
          r'"behindScreen"[\s\S]{0,200}applicationState == \.background',
        ),
      ),
    );
  });
}
