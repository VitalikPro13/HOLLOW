import 'dart:async';
import 'dart:io';

// fake_async ships with flutter_test (a transitive dependency).
// ignore: depend_on_referenced_packages
import 'package:fake_async/fake_async.dart';
import 'package:flutter/widgets.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/ios_push_heartbeat.dart';

/// The iOS extension trusts a heartbeat younger than this (`appIsActive` in
/// NotificationService.swift).
const _nseFresh = Duration(seconds: 10);

void main() {
  late List<String> calls;
  late IosPushHeartbeat beat;

  setUp(() {
    calls = [];
    beat = IosPushHeartbeat(
      touch: () async => calls.add('touch'),
      clear: () async => calls.add('clear'),
    );
  });

  test('stays fresh for as long as the app is resumed', () {
    fakeAsync((async) {
      beat.onLifecycle(AppLifecycleState.resumed);
      async.flushMicrotasks();
      expect(calls, ['touch']);
      // A push one minute into a chat still finds the app on screen.
      for (var i = 0; i < 12; i++) {
        final before = calls.length;
        async.elapse(_nseFresh - const Duration(seconds: 1));
        expect(calls.length, greaterThan(before),
            reason: 'the heartbeat went stale while on screen');
      }
      beat.stop();
    });
  });

  // The app switcher is inactive, and a swipe from it ends the app with no later
  // turn: the mark must already be gone.
  for (final away in [
    AppLifecycleState.inactive,
    AppLifecycleState.hidden,
    AppLifecycleState.paused,
    AppLifecycleState.detached,
  ]) {
    test('$away clears it and stops it', () {
      fakeAsync((async) {
        beat.onLifecycle(AppLifecycleState.resumed);
        async.elapse(const Duration(seconds: 7));
        beat.onLifecycle(away);
        async.flushMicrotasks();
        expect(calls.last, 'clear');
        calls.clear();
        async.elapse(const Duration(minutes: 1));
        expect(calls, isEmpty, reason: 'touched while away');
      });
    });
  }

  test('a write in flight lands before the clear, and none after it', () {
    fakeAsync((async) {
      final slow = Completer<void>();
      final order = <String>[];
      var first = true;
      final b = IosPushHeartbeat(
        touch: () {
          order.add('touch');
          if (first) {
            first = false;
            return slow.future.then((_) => order.add('touch landed'));
          }
          return Future.value();
        },
        clear: () async => order.add('clear'),
      );
      b.onLifecycle(AppLifecycleState.resumed);
      async.flushMicrotasks();
      b.onLifecycle(AppLifecycleState.inactive);
      async.flushMicrotasks();
      expect(order, ['touch'], reason: 'the clear waits for the write');
      slow.complete();
      async.flushMicrotasks();
      expect(order, ['touch', 'touch landed', 'clear']);
      async.elapse(const Duration(minutes: 1));
      expect(order, ['touch', 'touch landed', 'clear']);
    });
  });

  test('a second resume keeps one beat', () {
    fakeAsync((async) {
      beat.onLifecycle(AppLifecycleState.resumed);
      beat.onLifecycle(AppLifecycleState.resumed);
      async.flushMicrotasks();
      calls.clear();
      async.elapse(kIosPushHeartbeatEvery);
      expect(calls, ['touch']);
      beat.stop();
      async.elapse(const Duration(minutes: 1));
      expect(calls, ['touch']);
    });
  });

  test('the extension trusts two beats', () {
    final nse = File('ios/NotificationService/NotificationService.swift')
        .readAsStringSync();
    expect(nse, contains('return age >= 0 && age < 10.0'));
    expect(kIosPushHeartbeatEvery * 2, _nseFresh);
  });
}
