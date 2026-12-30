/// Picking a UnifiedPush service has to end in one that LISTENS: Android
/// refuses a service in the background its listener, so a tap runs the
/// service's link activity first and then registers anew. A registration made
/// without a tap (a restored backup, a linked phone, a service installed again)
/// says so until the person connects it, in both kinds of build, over a kill,
/// and never on an install whose pick already works. Until then Google keeps
/// the relay's one token where the person lets it cover.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io' show File;

import 'package:fake_async/fake_async.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/services/notification_permission.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/settings/notification_settings_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:unifiedpush/unifiedpush.dart' show PushEndpoint, PushMessage;

import '../helpers/test_app.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};

  /// The one token the relay holds for this device.
  String? held;

  /// How long a save takes.
  Duration? slow;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
    if (slow case final slow?) await Future<void>.delayed(slow);
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiNetworkRegisterPushToken(
      {required String token, required String platform}) async {
    held = platform;
  }

  @override
  Future<void> crateApiNetworkUnregisterPushToken() async => held = null;

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _ntfy = 'io.heckel.ntfy';
const _sunup = 'org.unifiedpush.distributor.sunup';

/// A phone: the connector's memory, the installed services, what was done.
class _Phone extends UnifiedPushConnector {
  /// The service the connector names, which it does only once one has answered.
  String? distributor;
  List<String> installed = [_ntfy, _sunup];
  String? _saved;
  final did = <String>[];

  /// What the link activity does; null closes at once, as ntfy's.
  Future<bool> Function()? onLink;
  bool opens = true;
  Future<bool> Function()? onOpen;
  void Function()? beforeUnregister;
  bool registers = true;
  late void Function(PushMessage, String) message;

  /// How long each call takes to answer; what it does happens at once.
  Duration? slow;

  /// How long leaving a service takes, beside [slow].
  Duration? slowLeave;
  Future<T> _after<T>(T value) async {
    if (slow case final slow?) await Future<void>.delayed(slow);
    return value;
  }

  @override
  Future<void> initialize({
    required void Function(PushEndpoint, String) onNewEndpoint,
    required void Function(FailedReason, String) onRegistrationFailed,
    required void Function(String) onUnregistered,
    required void Function(PushMessage, String) onMessage,
  }) async =>
      message = onMessage;

  @override
  Future<String?> getDistributor() => _after(distributor);
  @override
  Future<List<String>> getDistributors() => _after(installed);
  @override
  Future<void> saveDistributor(String distributor) async {
    _saved = distributor;
    await _after(null);
  }

  @override
  Future<void> register() async {
    if (!registers) throw StateError('no');
    did.add('register');
    await _after(null);
  }

  @override
  Future<void> unregister() async {
    beforeUnregister?.call();
    did.add('unregister');
    distributor = null;
    _saved = null;
    await _after(null);
    if (slowLeave case final slow?) await Future<void>.delayed(slow);
  }

  @override
  Future<bool> link(String distributor) async {
    did.add('link ${distributorLabel(distributor)}');
    return await onLink?.call() ?? true;
  }

  @override
  Future<bool> open(String distributor) async {
    did.add('open ${distributorLabel(distributor)}');
    return await onOpen?.call() ?? opens;
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  late _Phone phone;
  UnifiedPushController? running;
  setUp(() {
    api.settings.clear();
    api
      ..held = null
      ..slow = null;
    phone = _Phone();
    UnifiedPushController.supportedForTest = true;
  });
  tearDown(() {
    UnifiedPushController.supportedForTest = null;
    UnifiedPushController.googlePushForTest = null;
  });

  /// Firebase's token reaches the relay, as push_notification_service sends it.
  void googleToken(UnifiedPushController c) {
    if (!c.isActive) api.held = 'google';
  }

  /// Kills what runs and starts the app again on the same phone. [play]: it has
  /// Play services; null leaves Firebase without an answer.
  UnifiedPushController start(FakeAsync async, {bool? play = true}) {
    running?.killForTest();
    phone.did.clear();
    final c = UnifiedPushController.forTest(connector: phone);
    if (play == true) c.onFallBackToFirebase = () => googleToken(c);
    running = c;
    c.loadWorked();
    async.flushMicrotasks();
    c
      ..relayLink(true)
      ..init();
    async.flushMicrotasks();
    if (UnifiedPushController.googlePush && play != null) {
      if (play) googleToken(c);
      c.googleAnswered(hasToken: play);
    }
    return c;
  }

  /// The service answers with an endpoint, and the connector knows it from then.
  void answer(FakeAsync async, UnifiedPushController c, [String topic = 'a']) {
    phone.distributor = phone._saved ?? phone.distributor;
    c.endpointForTest('https://ntfy.example/$topic');
    async.flushMicrotasks();
  }

  /// Runs [act] to its end; what it threw, if anything.
  Object? run(FakeAsync async, Future<void> Function() act,
      {Duration within = const Duration(milliseconds: 1500)}) {
    Object? thrown;
    var done = false;
    () async {
      try {
        await act();
      } catch (e) {
        thrown = e;
      }
      done = true;
    }();
    async.elapse(within);
    expect(done, isTrue, reason: 'still at it');
    return thrown;
  }

  void resume(FakeAsync async, UnifiedPushController c) {
    c.didChangeAppLifecycleState(AppLifecycleState.resumed);
    async.flushMicrotasks();
  }

  /// An install whose ntfy has worked since before any of this.
  void worksAlready() {
    api.settings[kChosenDistributorSetting] = _ntfy;
    phone
      ..distributor = _ntfy
      .._saved = _ntfy;
  }

  for (final google in [false, true]) {
    group(google ? 'an ordinary build' : 'F-Droid', () {
      setUp(() => UnifiedPushController.googlePushForTest = google);

      void cases(String name, void Function(FakeAsync) body) =>
          test(name, () => fakeAsync((async) {
                body(async);
                running?.killForTest();
                running = null;
                async.flushMicrotasks();
              }));

      void connected(UnifiedPushController c, [String pick = _ntfy]) {
        expect(c.status.value.phase, UnifiedPushPhase.active);
        expect(c.status.value.distributor, pick);
        expect(c.status.value.needsConnect, isFalse);
        expect(c.worked.value, !google, reason: "Home's step");
        expect(api.held, 'unifiedpush');
        expect(api.settings[kPickWaitsSetting] ?? '', '');
      }

      void waits(UnifiedPushController c) {
        expect(c.status.value.phase, UnifiedPushPhase.active);
        expect(c.status.value.waitsForTap, isTrue);
        expect(c.worked.value, isFalse, reason: "Home's step stays open");
        expect(api.settings[kDistributorWorkedSetting] ?? '', '');
        final covers = google && api.settings[kFirebaseFallbackSetting] != '0';
        expect(c.googleWakes, covers);
        expect(api.held, covers ? 'google' : 'unifiedpush');
      }

      cases('a pick is put on screen, then registered, and is done', (async) {
        final c = start(async);
        run(async, () => c.use(_ntfy));
        expect(phone.did, ['link ntfy', 'register']);
        expect(c.status.value.phase, UnifiedPushPhase.registering);
        answer(async, c);
        connected(c);
        final again = start(async);
        answer(async, again);
        connected(again);
      });

      cases('an install whose pick works is asked nothing after the update',
          (async) {
        worksAlready();
        final c = start(async);
        answer(async, c);
        connected(c);
        expect(phone.did, ['register']);
      });

      /// A phone that got the pick from a backup or another device.
      UnifiedPushController restored(FakeAsync async) {
        api.settings[kChosenDistributorSetting] = _ntfy;
        final c = start(async);
        expect(phone.did, ['register'], reason: 'nothing opens without a tap');
        answer(async, c);
        return c;
      }

      cases('a pick that came with a backup waits, over a kill, until the tap',
          (async) {
        waits(restored(async));
        final c = start(async);
        answer(async, c);
        waits(c);

        phone.did.clear();
        run(async, c.connectPick);
        expect(phone.did, ['link ntfy', 'unregister', 'register']);
        answer(async, c);
        connected(c);
        final again = start(async);
        answer(async, again);
        connected(again);
      });

      for (final (what, waits, endpoint) in [
        ('a working pick', '', 'a digest of the old phone'),
        ('a waiting pick', _ntfy, 'a digest of the old phone'),
      ]) {
        cases("a backup brings the old phone's marks of $what: it waits here",
            (async) {
          api.settings
            ..[kPickWaitsSetting] = waits
            ..[kPickEndpointSetting] = endpoint;
          final c = restored(async);
          expect(c.status.value.waitsForTap, isTrue);
          expect(c.status.value.needsConnect, isTrue);
          final next = start(async);
          answer(async, next);
          expect(next.status.value.needsConnect, isTrue, reason: 'over a kill');
          run(async, next.connectPick);
          answer(async, next, 'b');
          connected(next);
        });
      }

      cases('killed between the registration and its answer', (async) {
        final c = start(async);
        run(async, () => c.use(_ntfy));
        final next = start(async);
        answer(async, next);
        waits(next);
      });

      cases('an answer long after the service was on screen', (async) {
        final c = start(async);
        run(async, () => c.use(_ntfy));
        async.elapse(kLinkHolds);
        answer(async, c);
        waits(c);
      });

      cases('a message it carried settles it', (async) {
        TestWidgetsFlutterBinding.instance
            .handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        final c = restored(async);
        phone.message(PushMessage(utf8.encode('{}'), false), '');
        waits(c);
        phone.message(PushMessage(utf8.encode('{}'), true), '');
        async.flushMicrotasks();
        connected(c);
        final again = start(async);
        answer(async, again);
        connected(again);
      });

      cases('another service: the old one is left, the new one is done',
          (async) {
        worksAlready();
        final c = start(async);
        answer(async, c);
        phone.did.clear();
        run(async, () => c.use(_sunup));
        expect(phone.did, ['link Sunup', 'unregister', 'register']);
        expect(c.worked.value, isFalse);
        answer(async, c);
        connected(c, _sunup);
      });

      cases('uninstalled, then installed again', (async) {
        worksAlready();
        api.settings[kFirebaseFallbackSetting] = '0';
        final c = start(async);
        answer(async, c);
        phone
          ..distributor = null
          ..installed = [];
        c.unregisteredForTest();
        async.flushMicrotasks();
        expect(c.status.value.phase, UnifiedPushPhase.failed);
        expect(c.status.value.needsConnect, isFalse,
            reason: 'nothing there to connect');

        phone.installed = [_ntfy];
        resume(async, c);
        async.elapse(kPushAnswerWait);
        expect(c.status.value.unanswered, isTrue);
        expect(c.status.value.needsConnect, isTrue);
        phone.did.clear();
        run(async, c.connectPick);
        expect(phone.did.first, 'link ntfy');
        answer(async, c);
        connected(c);
      });

      cases('installed again and answering on its own', (async) {
        worksAlready();
        final c = start(async);
        answer(async, c);
        phone
          ..distributor = null
          ..installed = [];
        c.unregisteredForTest();
        async.flushMicrotasks();
        phone.installed = [_ntfy];
        resume(async, c);
        answer(async, c);
        waits(c);
      });

      cases('installed again behind our back: a new endpoint tells', (async) {
        worksAlready();
        answer(async, start(async));
        final same = start(async);
        answer(async, same);
        connected(same);

        // The connector still names it, and registers under the old token.
        final c = start(async);
        answer(async, c, 'b');
        waits(c);
        final next = start(async);
        answer(async, next, 'b');
        waits(next);
        run(async, next.connectPick);
        answer(async, next, 'c');
        connected(next);
        final again = start(async);
        answer(async, again, 'c');
        connected(again);
      });

      cases('the endpoint it had stays dead to the end of a switch', (async) {
        worksAlready();
        api.settings[kFirebaseFallbackSetting] = '0';
        final c = start(async);
        answer(async, c);
        // The old service speaks up once more on the way out.
        phone.beforeUnregister = () {
          c.endpointForTest('https://ntfy.example/a');
          c.registrationFailedForTest(FailedReason.network);
        };
        run(async, () => c.use(_sunup));
        expect(c.status.value.phase, UnifiedPushPhase.registering);
        expect(c.status.value.distributor, _sunup);
        async.elapse(kPushAnswerWait);
        expect(c.status.value.phase, UnifiedPushPhase.failed,
            reason: 'Sunup never answered');
        expect(c.status.value.unanswered, isTrue);
        expect(api.held, isNull);
      });

      cases('a temporary endpoint first, the real one next', (async) {
        final c = start(async);
        run(async, () => c.use(_sunup));
        answer(async, c, 'temporary');
        async.elapse(const Duration(seconds: 2));
        answer(async, c, 'real');
        connected(c, _sunup);
        async.elapse(kLinkHolds);
        answer(async, c, 'other');
        waits(c);
      });

      /// Runs [body] with [act] landing in every gap of a switch from a working
      /// ntfy to [pick], each call and save of which takes 10 ms.
      void everywhere(FakeAsync async, String pick,
          Future<void> Function(UnifiedPushController) act,
          void Function(UnifiedPushController, List<String> before, int at)
              body) {
        const slow = Duration(milliseconds: 10);
        for (var at = 0; at < 1300; at += at < 200 || at > 1000 ? 5 : 400) {
          api.settings.clear();
          phone = _Phone();
          worksAlready();
          final c = start(async);
          answer(async, c);
          api.slow = phone.slow = slow;
          phone.did.clear();
          c.use(pick).ignore();
          async.elapse(Duration(milliseconds: at));
          final before = [...phone.did];
          act(c).ignore();
          async.elapse(const Duration(seconds: 3));
          api.slow = phone.slow = null;
          body(c, before, at);
        }
      }

      for (final (what, act) in [
        ('a wipe', (UnifiedPushController c) => c.forget()),
        ('Google or Off', (UnifiedPushController c) => c.useFirebase()),
      ]) {
        for (final pick in [_ntfy, _sunup]) {
          cases('$what ends a switch to ${distributorLabel(pick)} for good, '
              'wherever it was', (async) {
            everywhere(async, pick, act, (c, before, at) {
              final after = phone.did.sublist(before.length);
              expect(after, isNotEmpty, reason: '$at ms');
              expect(after.toSet(), {'unregister'}, reason: '$at ms');
              expect(phone._saved, isNull, reason: '$at ms');
              if (what != 'a wipe') {
                expect(api.settings[kChosenDistributorSetting], '',
                    reason: '$at ms');
              }
              async.elapse(const Duration(seconds: 20));
              resume(async, c);
              expect(phone.did.last, 'unregister', reason: '$at ms');
              expect(c.status.value.phase, UnifiedPushPhase.off,
                  reason: '$at ms');
              expect(c.needsAttention.value, isFalse, reason: '$at ms');
            });
          });
        }

        cases('$what over a pick that has not answered', (async) {
          final c = start(async);
          run(async, () => c.use(_ntfy));
          act(c);
          async.elapse(const Duration(seconds: 20));
          expect(phone.did, ['link ntfy', 'register', 'unregister']);
          expect(c.status.value.phase, UnifiedPushPhase.off);
          answer(async, c);
          expect(c.status.value.phase, UnifiedPushPhase.off);
        });
      }

      cases('Google or Off chosen meanwhile holds over a restart', (async) {
        worksAlready();
        var c = start(async);
        answer(async, c);
        c.use(_ntfy).ignore();
        async.elapse(const Duration(milliseconds: 500));
        run(async, c.useFirebase);
        c = start(async);
        expect(c.status.value.phase, UnifiedPushPhase.off);
        expect(api.held, google ? 'google' : isNull);
      });

      cases('a pick over another one ends in the last, wherever that was',
          (async) {
        void check(UnifiedPushController c, List<String> before, int at) {
          final after = phone.did.sublist(before.length);
          expect(after.where((d) => d.startsWith('link')), ['link Sunup'],
              reason: '$at ms');
          expect(after.where((d) => d == 'register'), hasLength(1),
              reason: '$at ms');
          expect(phone.did.last, 'register', reason: '$at ms');
          expect(phone._saved, _sunup, reason: '$at ms');
          expect(api.settings[kChosenDistributorSetting], _sunup,
              reason: '$at ms');
          answer(async, c, 'b');
          connected(c, _sunup);
        }

        everywhere(async, _ntfy, (c) => c.use(_sunup), check);
        // One that is not even there.
        everywhere(async, 'org.gone', (c) => c.use(_sunup), check);
      });

      for (final (what, saves, calls, leaving) in [
        ('all of it slow', 10, 10, 0),
        ('slow saves', 60, 0, 0),
        ('a slow leaving', 0, 0, 200),
      ]) {
        cases('a pick right behind Google or Off, wherever that was, $what',
            (async) {
          for (final pick in [_ntfy, _sunup]) {
            for (var at = 0; at < 250; at += 5) {
              api.settings.clear();
              phone = _Phone();
              worksAlready();
              final c = start(async);
              answer(async, c);
              api.slow = Duration(milliseconds: saves);
              phone
                ..slow = Duration(milliseconds: calls)
                ..slowLeave = Duration(milliseconds: leaving);
              c.useFirebase().ignore();
              async.elapse(Duration(milliseconds: at));
              c.use(pick).ignore();
              async.elapse(const Duration(seconds: 3));
              api.slow = phone.slow = phone.slowLeave = null;
              expect(phone.did.last, 'register', reason: '$at ms');
              expect(api.settings[kChosenDistributorSetting], pick,
                  reason: '$at ms');
              expect(c.status.value.phase, UnifiedPushPhase.registering,
                  reason: '$at ms');
              answer(async, c, 'b');
              connected(c, pick);
            }
          }
        });
      }

      cases('a pick that is gone, overtaken by another, reports nothing',
          (async) {
        final c = start(async);
        api.slow = phone.slow = const Duration(milliseconds: 10);
        c.use('org.gone').ignore();
        async.elapse(const Duration(milliseconds: 25));
        phone.onLink = () => Completer<bool>().future;
        c.use(_sunup).ignore();
        async.elapse(const Duration(milliseconds: 100));
        expect(c.status.value.phase, isNot(UnifiedPushPhase.failed));
      });

      cases('Google or Off takes the endpoint along', (async) {
        worksAlready();
        api.settings[kFirebaseFallbackSetting] = '0';
        final c = start(async);
        answer(async, c);
        run(async, c.useFirebase);
        run(async, () => c.use(_ntfy));
        async.elapse(kPushAnswerWait);
        expect(c.status.value.unanswered, isTrue);
        expect(api.held, isNull, reason: 'the old one is dead');
      });

      cases('a pick while push still starts', (async) {
        for (var at = 0; at < 100; at += 5) {
          api.settings.clear();
          phone = _Phone();
          worksAlready();
          phone.slow = const Duration(milliseconds: 10);
          final c = UnifiedPushController.forTest(connector: phone);
          c.init().ignore();
          async.elapse(Duration(milliseconds: at));
          c.use(_sunup).ignore();
          async.elapse(const Duration(seconds: 3));
          phone.slow = null;
          expect(phone.did, ['register', 'link Sunup', 'unregister', 'register'],
              reason: '$at ms');
          answer(async, c, 'b');
          connected(c, _sunup);
          c.killForTest();
        }
      });

      for (final known in [true, false]) {
        cases('a wipe while push starts, the pick ${known ? '' : 'not '}known to '
            'the connector', (async) {
          for (var at = 0; at < 200; at += 5) {
            api.settings.clear();
            phone = _Phone();
            worksAlready();
            if (!known) phone.distributor = phone._saved = null;
            api.settings[kPickWaitsSetting] = 'org.other';
            api.slow = phone.slow = const Duration(milliseconds: 10);
            final c = UnifiedPushController.forTest(connector: phone);
            c.init().ignore();
            async.elapse(Duration(milliseconds: at));
            final before = phone.did.length;
            c.forget().ignore();
            api.settings.clear();
            async.elapse(const Duration(seconds: 20));
            expect(phone.did.sublist(before), ['unregister'],
                reason: '$at ms');
            expect(phone._saved, isNull, reason: '$at ms');
            expect(api.settings.containsKey(kPickWaitsSetting), isFalse,
                reason: '$at ms');
            c.endpointForTest();
            expect(c.status.value.phase, UnifiedPushPhase.off,
                reason: '$at ms');
            expect(c.offerPick.value, isFalse, reason: '$at ms');
            c.killForTest();
          }
        });
      }

      cases('the last tap wins', (async) {
        final first = Completer<bool>();
        phone.onLink = () => first.future;
        final c = start(async);
        c.use(_ntfy).ignore();
        async.flushMicrotasks();
        phone.onLink = null;
        run(async, () => c.use(_sunup));
        first.complete(true);
        async.elapse(kLinkWait);
        expect(phone.did, ['link ntfy', 'link Sunup', 'register']);
        expect(api.settings[kChosenDistributorSetting], _sunup);

        // A pick right behind Google or Off.
        c.useFirebase().ignore();
        run(async, () => c.use(_ntfy));
        expect(api.settings[kChosenDistributorSetting], _ntfy);
        answer(async, c);
        connected(c);
      });

      cases('a wiped install knows nothing of the pick', (async) {
        phone.onLink = () async => false;
        var c = start(async);
        run(async, c.declinePick);
        run(async, () => c.use(_ntfy));
        answer(async, c);
        run(async, c.connectPick);
        run(async, c.forget);
        api.settings.clear();
        phone.did.clear();
        resume(async, c);
        async.elapse(const Duration(minutes: 1));
        expect(phone.did, isEmpty);
        expect(api.settings, isEmpty);
        expect(c.firebaseFallback.value, isNull);
        expect(c.googleHasToken.value, isNull);
        expect(c.offerPick.value, isFalse);

        // The next identity: its answers are its own.
        c.loadWorked();
        async.flushMicrotasks();
        expect(c.pickTurnedDown.value, isFalse);
        phone.onLink = null;
        run(async, () => c.use(_ntfy));
        answer(async, c);
        expect(c.status.value.waitsForTap, isFalse);
        expect(api.settings[kPickEndpointSetting], isNotNull);
        c = start(async);
        run(async, c.useFirebase);
        expect(c.pickTurnedDown.value, !google);
        run(async, c.forget);
        expect(c.pickTurnedDown.value, isFalse);
      });

      cases('silent at a start, still waiting: a way on, and the relay keeps '
          'what it has', (async) {
        api.settings[kFirebaseFallbackSetting] = '0';
        waits(restored(async));
        final c = start(async);
        expect(c.status.value.phase, UnifiedPushPhase.registering);
        expect(c.status.value.waitsForTap, isTrue);
        expect(c.status.value.needsConnect, isFalse, reason: 'give it a moment');
        async.elapse(kPushAnswerWait);
        expect(c.status.value.phase, UnifiedPushPhase.failed);
        expect(c.status.value.needsConnect, isTrue);
        expect(c.status.value.waitsForTap, isFalse, reason: 'one thing to say');
        expect(api.held, 'unifiedpush');
      });

      cases('a pick that is not installed is broken, and opens nothing',
          (async) {
        worksAlready();
        api.settings[kFirebaseFallbackSetting] = '0';
        phone.installed = [_ntfy];
        final c = start(async);
        answer(async, c);
        phone.did.clear();
        run(async, () => c.use(_sunup));
        expect(c.status.value.phase, UnifiedPushPhase.failed);
        expect(c.status.value.distributor, _sunup);
        expect(phone.did, ['unregister']);
        expect(api.held, isNull, reason: "ntfy's endpoint is dead");

        // Installed after all.
        phone.installed = [_ntfy, _sunup];
        resume(async, c);
        expect(phone.did, ['unregister', 'register']);
        expect(phone._saved, _sunup);
        answer(async, c, 'b');
        expect(c.status.value.waitsForTap, isTrue);
      });

      for (final fallback in [false, true]) {
        final meanwhile = google && fallback ? 'google' : 'unifiedpush';

        /// A pick that worked says nothing at a start, for longer than 5 s.
        UnifiedPushController silent(FakeAsync async) {
          api.settings[kFirebaseFallbackSetting] = fallback ? '1' : '0';
          worksAlready();
          answer(async, start(async));
          final c = start(async);
          expect(api.held, 'unifiedpush');
          async.elapse(kPushAnswerWait - const Duration(milliseconds: 1));
          expect(api.held, 'unifiedpush');
          expect(c.status.value.phase, UnifiedPushPhase.registering);
          async.elapse(const Duration(milliseconds: 1));
          expect(c.status.value.phase, UnifiedPushPhase.failed);
          expect(c.status.value.needsConnect, isTrue);
          expect(api.held, meanwhile);
          return c;
        }

        void heals(FakeAsync async, UnifiedPushController c) {
          answer(async, c);
          connected(c);
          expect(phone.did.toSet(), {'register'}, reason: 'nothing opened');
          async.elapse(const Duration(minutes: 5));
          connected(c);
        }

        cases('a working pick silent at a start, then a late answer, the '
            'fallback ${fallback ? 'on' : 'off'}', (async) {
          final c = silent(async);
          async.elapse(const Duration(minutes: 1));
          expect(api.held, meanwhile);
          heals(async, c);
        });

        cases('a start without a network heals when it is back, the fallback '
            '${fallback ? 'on' : 'off'}', (async) {
          final c = silent(async);
          phone.did.clear();
          c.networkChangedForTest();
          async.flushMicrotasks();
          expect(phone.did, ['register']);
          heals(async, c);
        });

        cases('killed after a silent start, before the late answer, the '
            'fallback ${fallback ? 'on' : 'off'}', (async) {
          silent(async);
          final next = start(async);
          expect(api.held, meanwhile);
          async.elapse(kPushAnswerWait);
          expect(api.held, meanwhile);
          final again = start(async);
          expect(api.held, meanwhile);
          heals(async, again);
          expect(next.status.value.phase, UnifiedPushPhase.failed);
        });
      }

      cases('a switch that fails half-way is retried', (async) {
        worksAlready();
        final c = start(async);
        answer(async, c);
        phone.beforeUnregister = () => throw StateError('no');
        expect(run(async, () => c.use(_ntfy)), isNotNull);
        expect(c.status.value.phase, UnifiedPushPhase.failed);
        phone.did.clear();
        resume(async, c);
        expect(phone.did, ['register']);
      });

      cases('a message before the answer settles nothing yet', (async) {
        TestWidgetsFlutterBinding.instance
            .handleAppLifecycleStateChanged(AppLifecycleState.resumed);
        waits(restored(async));
        final held = api.held;
        final c = start(async);
        phone.message(PushMessage(utf8.encode('{}'), true), '');
        async.flushMicrotasks();
        expect(c.status.value.phase, UnifiedPushPhase.registering);
        expect(api.held, held);
        answer(async, c);
        waits(c);
      });

      for (final opening in [false, true]) {
        cases('${opening ? 'opening' : 'opened'}, then another pick: coming '
            'back settles nothing', (async) {
          phone.onLink = () async => false;
          final c = start(async);
          run(async, () => c.use(_ntfy));
          answer(async, c);
          final open = Completer<bool>();
          phone.onOpen = () => open.future;
          c.connectPick().ignore();
          async.elapse(const Duration(milliseconds: 100));
          expect(phone.did.last, 'open ntfy');
          if (!opening) open.complete(true);
          run(async, () => c.use(_sunup));
          if (opening) open.complete(true);
          answer(async, c);
          resume(async, c);
          waits(c);
        });
      }

      cases('Off takes the mark along', (async) {
        final c = restored(async);
        run(async, c.useFirebase);
        expect(api.settings[kPickWaitsSetting], '');
        expect(c.status.value.phase, UnifiedPushPhase.off);
        // The same pick again starts clean.
        run(async, () => c.use(_ntfy));
        answer(async, c);
        connected(c);
      });

      cases('the working pick tapped again ends in a working one', (async) {
        worksAlready();
        final c = start(async);
        answer(async, c);
        phone.did.clear();
        final tap = c.use(_ntfy);
        async.elapse(const Duration(milliseconds: 500));
        // The echo of our own leaving.
        c.unregisteredForTest();
        async.elapse(kReregisterPause - const Duration(milliseconds: 501));
        expect(c.status.value.phase, UnifiedPushPhase.registering);
        expect(phone.did, ['link ntfy', 'unregister'],
            reason: "ntfy's stop has to be over before the new registration");
        async.elapse(const Duration(milliseconds: 10));
        expect(phone.did, ['link ntfy', 'unregister', 'register']);
        tap.ignore();
        expect(c.status.value.phase, UnifiedPushPhase.registering,
            reason: 'the old endpoint is dead');
        answer(async, c, 'b');
        connected(c);
      });

      cases('tapped again without a link activity it is left alone', (async) {
        worksAlready();
        phone.onLink = () async => false;
        final c = start(async);
        answer(async, c);
        phone.did.clear();
        run(async, () => c.use(_ntfy));
        expect(phone.did, ['link ntfy', 'register']);
        expect(api.held, 'unifiedpush');
        answer(async, c);
        connected(c);
      });

      for (final fallback in [false, true]) {
        final left = google && fallback ? 'google' : null;
        cases('tapped again and silent, the fallback ${fallback ? 'on' : 'off'}'
            ': broken, the dead endpoint gone', (async) {
          worksAlready();
          api.settings[kFirebaseFallbackSetting] = fallback ? '1' : '0';
          final c = start(async);
          answer(async, c);
          run(async, () => c.use(_ntfy));
          async.elapse(kPushAnswerWait);
          expect(c.status.value.phase, UnifiedPushPhase.failed);
          expect(c.status.value.needsConnect, isTrue);
          expect(api.held, left);
        });

        cases('a registration that throws, the fallback '
            '${fallback ? 'on' : 'off'}: broken, never working', (async) {
          worksAlready();
          api.settings[kFirebaseFallbackSetting] = fallback ? '1' : '0';
          final c = start(async);
          answer(async, c);
          phone.registers = false;
          expect(run(async, () => c.use(_ntfy)), isNotNull);
          async.flushMicrotasks();
          expect(c.status.value.phase, UnifiedPushPhase.failed);
          expect(c.status.value.distributor, _ntfy);
          expect(api.held, left);
          phone.registers = true;
          resume(async, c);
          expect(phone.did.last, 'register', reason: 'retried as ever');
        });
      }

      cases('a link activity that never closes', (async) {
        phone.onLink = () => Completer<bool>().future;
        final c = start(async);
        run(async, () => c.use(_ntfy),
            within: kLinkWait + const Duration(milliseconds: 100));
        expect(phone.did, ['link ntfy', 'register']);
        answer(async, c);
        waits(c);
      });

      cases('a link activity that throws', (async) {
        phone.onLink = () async => throw StateError('no');
        final c = start(async);
        expect(run(async, () => c.use(_ntfy)), isNull);
        answer(async, c);
        waits(c);
      });

      cases('without a link activity the service is opened, and coming back '
          'settles it', (async) {
        phone.onLink = () async => false;
        final c = start(async);
        run(async, () => c.use(_ntfy));
        answer(async, c);
        waits(c);
        resume(async, c);
        waits(c);

        phone.did.clear();
        run(async, c.connectPick);
        expect(phone.did.last, 'open ntfy');
        expect(phone.did, isNot(contains('unregister')));
        answer(async, c);
        waits(c);
        resume(async, c);
        connected(c);
      });

      cases('killed while the person was in the service', (async) {
        phone.onLink = () async => false;
        final c = start(async);
        run(async, () => c.use(_ntfy));
        answer(async, c);
        run(async, c.connectPick);
        final next = start(async);
        answer(async, next);
        waits(next);
      });

      cases('a service that cannot even be opened', (async) {
        phone
          ..onLink = (() async => false)
          ..opens = false;
        final c = start(async);
        run(async, () => c.use(_ntfy));
        answer(async, c);
        expect(run(async, c.connectPick), isNotNull);
        answer(async, c);
        waits(c);
      });

      cases('the return from the link activity registers nothing by itself',
          (async) {
        worksAlready();
        final c = start(async);
        c.registrationFailedForTest(FailedReason.network);
        async.flushMicrotasks();
        phone.did.clear();
        phone.onLink = () async {
          resume(async, c);
          return true;
        };
        run(async, () => c.use(_ntfy));
        expect(phone.did, ['link ntfy', 'unregister', 'register']);
      });

      cases('nothing but a tap puts a service on screen', (async) {
        worksAlready();
        final c = start(async);
        c.registrationFailedForTest(FailedReason.network);
        async.flushMicrotasks();
        resume(async, c);
        c.networkChangedForTest();
        async.elapse(kPushRetryDelays.last);
        expect(phone.did.toSet(), {'register'});
      });
    });
  }

  group('Google keeps the token while the pick waits', () {
    setUp(() => UnifiedPushController.googlePushForTest = true);

    void cases(String name, void Function(FakeAsync) body) =>
        test(name, () => fakeAsync((async) {
              body(async);
              running?.killForTest();
              running = null;
              async.flushMicrotasks();
            }));

    /// A pick no tap stands behind, [play] services or not, answered.
    UnifiedPushController waiting(FakeAsync async, {bool? play = true}) {
      api.settings[kChosenDistributorSetting] = _ntfy;
      final c = start(async, play: play);
      answer(async, c);
      expect(c.status.value.waitsForTap, isTrue);
      return c;
    }

    void connect(FakeAsync async, UnifiedPushController c) {
      run(async, c.connectPick);
      expect(api.held, 'google', reason: 'the old endpoint is dead');
      answer(async, c, 'connected');
      expect(api.held, 'unifiedpush');
      expect(c.isActive, isTrue);
      expect(c.googleWakes, isFalse);
    }

    cases('installed again while Google covers: Google goes on covering',
        (async) {
      worksAlready();
      final c = start(async);
      answer(async, c);
      expect(api.held, 'unifiedpush');
      phone
        ..distributor = null
        ..installed = [];
      c.unregisteredForTest();
      async.flushMicrotasks();
      expect(api.held, 'google');
      phone.installed = [_ntfy];
      resume(async, c);
      answer(async, c, 'b');
      expect(c.status.value.waitsForTap, isTrue);
      expect(api.held, 'google');
      connect(async, c);
    });

    cases('installed again behind our back: Google takes over', (async) {
      worksAlready();
      answer(async, start(async));
      final c = start(async);
      expect(api.held, 'unifiedpush');
      answer(async, c, 'b');
      expect(api.held, 'google');
      connect(async, c);
    });

    cases('restored and silent: Google at once, then a way on', (async) {
      api.settings[kChosenDistributorSetting] = _ntfy;
      final c = start(async);
      expect(api.held, 'google');
      expect(phone.did, ['register']);
      async.elapse(kPushAnswerWait);
      expect(c.status.value.needsConnect, isTrue);
      expect(c.googleWakes, isTrue);
      async.elapse(const Duration(minutes: 10));
      expect(c.status.value.needsConnect, isTrue);
      expect(api.held, 'google');
      connect(async, c);
    });

    cases('a tap on a working pick leaves no gap', (async) {
      worksAlready();
      final c = start(async);
      answer(async, c);
      c.use(_ntfy).ignore();
      async.elapse(const Duration(milliseconds: 500));
      expect(phone.did.last, 'unregister');
      expect(api.held, 'google');
      async.elapse(const Duration(seconds: 1));
      answer(async, c, 'b');
      expect(api.held, 'unifiedpush');
    });

    cases('the switch holds at once, both ways', (async) {
      final c = waiting(async);
      expect(api.held, 'google');
      for (var i = 0; i < 2; i++) {
        run(async, () => c.setFirebaseFallback(false));
        expect(api.held, 'unifiedpush');
        expect(c.isActive, isTrue);
        run(async, () => c.setFirebaseFallback(true));
        expect(api.held, 'google');
        expect(c.isActive, isFalse);
      }
      run(async, () => c.setFirebaseFallback(false));
      run(async, c.connectPick);
      answer(async, c, 'b');
      expect(api.held, 'unifiedpush');
      run(async, () => c.setFirebaseFallback(true));
      expect(api.held, 'unifiedpush', reason: 'the pick works');
    });

    cases('and before the pick answered', (async) {
      api.settings[kChosenDistributorSetting] = _ntfy;
      final c = start(async);
      run(async, () => c.setFirebaseFallback(false));
      expect(api.held, isNull, reason: 'Google is out');
      run(async, () => c.setFirebaseFallback(true));
      expect(api.held, 'google');
      run(async, () => c.setFirebaseFallback(false));
      answer(async, c);
      expect(api.held, 'unifiedpush');
    });

    cases('a phone without Play services has only the endpoint', (async) {
      final c = waiting(async, play: false);
      expect(api.held, 'unifiedpush');
      expect(c.googleWakes, isFalse);
      expect(c.isActive, isFalse, reason: 'a token that comes later may go in');
      c.registrationFailedForTest(FailedReason.network);
      async.flushMicrotasks();
      expect(api.held, 'unifiedpush');
      answer(async, c);

      googleToken(c);
      c.googleAnswered(hasToken: true);
      expect(api.held, 'google');
      expect(c.googleWakes, isTrue);
      run(async, () => c.setFirebaseFallback(false));
      expect(api.held, 'unifiedpush');
    });

    cases('the endpoint waits for what Firebase says', (async) {
      final c = waiting(async, play: null);
      expect(api.held, isNull);
      c.googleAnswered(hasToken: false);
      expect(api.held, 'unifiedpush');
    });

    cases('no Google token is no reason to drop what the relay has', (async) {
      worksAlready();
      final c = start(async, play: false);
      api.held = 'unifiedpush';
      c.registrationFailedForTest(FailedReason.network);
      async.flushMicrotasks();
      expect(api.held, 'unifiedpush');
    });

    cases('back from the service itself: the endpoint goes', (async) {
      phone.onLink = () async => false;
      final c = waiting(async);
      run(async, c.connectPick);
      answer(async, c);
      expect(api.held, 'google');
      resume(async, c);
      expect(api.held, 'unifiedpush');
    });

    cases('silent after a tap, then a late answer', (async) {
      final c = start(async);
      run(async, () => c.use(_ntfy));
      async.elapse(kPushAnswerWait);
      expect(api.held, 'google');
      answer(async, c);
      expect(api.held, 'unifiedpush');
      expect(c.isActive, isTrue);
    });

    test('push_notification_service says what Firebase answered', () {
      final source = File('lib/src/core/services/push_notification_service.dart')
          .readAsStringSync()
          .replaceAll('\r\n', '\n');
      expect(
          source,
          contains('await _requestPermissionAndToken();\n'
              '      UnifiedPushController.instance\n'
              '          .googleAnswered(hasToken: _currentToken != null);'));
      expect(
          source,
          contains('UnifiedPushController.instance.googleAnswered(hasToken: true);\n'
              '        _registerTokenWithRelay(newToken);'));
      expect(
          source,
          contains(r"unavailable: $e');"
              '\n      UnifiedPushController.instance\n'
              '          .googleAnswered(hasToken: _currentToken != null);'));
    });
  });

  group('Off is an answer', () {
    setUp(() => UnifiedPushController.googlePushForTest = false);

    test("the setup list's step goes, and comes back with a pick", () {
      fakeAsync((async) {
        var c = start(async);
        expect(c.pickTurnedDown.value, isFalse, reason: 'never asked');
        run(async, () => c.use(_ntfy));
        run(async, c.useFirebase);
        expect(c.pickTurnedDown.value, isTrue);

        // Read before push starts, so the step never flashes up.
        running?.killForTest();
        c = UnifiedPushController.forTest(connector: phone);
        c.loadWorked();
        async.flushMicrotasks();
        expect(c.pickTurnedDown.value, isTrue);
        running = c;

        run(async, () => c.use(_ntfy));
        expect(c.pickTurnedDown.value, isFalse);
        running?.killForTest();
      });
    });

    test('a no from before does not hide the step of a pick', () {
      fakeAsync((async) {
        api.settings[kPickDeclinedSetting] = '1';
        api.settings[kChosenDistributorSetting] = _ntfy;
        final c = UnifiedPushController.forTest(connector: phone);
        c.loadWorked();
        async.flushMicrotasks();
        expect(c.pickTurnedDown.value, isFalse);
      });
    });
  });

  group('Settings', () {
    final controller = UnifiedPushController.instance;
    var permissionReads = 0;
    setUp(() {
      UnifiedPushController.googlePushForTest = false;
      controller
        ..connector = phone
        ..status.value = UnifiedPushStatus.off
        ..firebaseFallback.value = null
        ..googleHasToken.value = null;
      permissionReads = 0;
      checkPermissionForRow = () async {
        permissionReads++;
        return const NotificationPermissionInfo(
            state: NotificationPermissionState.granted, detail: '');
      };
    });
    tearDown(() {
      checkPermissionForRow = checkNotificationPermission;
      controller
        ..connector = const UnifiedPushConnector()
        ..status.value = UnifiedPushStatus.off;
    });

    Future<ProviderContainer> pump(WidgetTester tester) async {
      tester.view.physicalSize = const Size(400, 1600);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.reset);
      final c = ProviderContainer(overrides: hollowTestOverrides());
      addTearDown(c.dispose);
      await tester.pumpWidget(UncontrolledProviderScope(
        container: c,
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: const Scaffold(
            body: SettingsDensity(
              touch: true,
              child: SingleChildScrollView(child: NotificationSettingsView()),
            ),
          ),
        ),
      ));
      await tester.pump();
      await tester.pump();
      return c;
    }

    Finder chip(String label) =>
        find.byWidgetPredicate((w) => w is HollowChip && w.label == label);
    final connect = find.widgetWithText(HollowButton, 'Connect ntfy');

    /// Away to install ntfy and allow notifications, and back.
    Future<void> awayAndBack(WidgetTester tester, ProviderContainer c) async {
      permissionReads = 0;
      phone.installed = [_ntfy];
      for (final life in [
        AppLifecycleState.inactive,
        AppLifecycleState.paused,
        AppLifecycleState.inactive,
        AppLifecycleState.resumed,
      ]) {
        c.read(appLifecycleProvider.notifier).state = life;
        await tester.pump();
      }
      await tester.pump();
    }

    testWidgets('both rows look again when a phone comes back', (tester) async {
      phone.installed = [];
      final c = await pump(tester);
      expect(chip('ntfy'), findsNothing);
      await awayAndBack(tester, c);
      expect(chip('ntfy'), findsOneWidget);
      expect(permissionReads, 1);
    }, variant: const TargetPlatformVariant(
        {TargetPlatform.android, TargetPlatform.iOS}));

    testWidgets('a desktop goes by its window focus alone', (tester) async {
      phone.installed = [];
      final c = await pump(tester);
      await awayAndBack(tester, c);
      expect(chip('ntfy'), findsNothing);
      expect(permissionReads, 0);
    }, variant: TargetPlatformVariant.desktop());

    for (final google in [false, true]) {
      testWidgets('a waiting pick has its button, ${google ? 'ordinary' : 'F-Droid'}',
          (tester) async {
        UnifiedPushController.googlePushForTest = google;
        controller.status.value = const UnifiedPushStatus(
            UnifiedPushPhase.active,
            distributor: _ntfy,
            waitsForTap: true);
        await pump(tester);
        expect(
            find.text(google
                ? 'Google wakes this phone until you connect ntfy.'
                : 'ntfy may not wake this phone until you connect it.'),
            findsOneWidget);
        expect(find.textContaining('Wake-ups come through'), findsNothing);
        expect(connect, findsOneWidget);

        controller.status.value = const UnifiedPushStatus(
            UnifiedPushPhase.active,
            distributor: _ntfy);
        await tester.pump();
        expect(find.text('Wake-ups come through ntfy.'), findsOneWidget);
        expect(connect, findsNothing);
      });
    }

    for (final (what, status, google, alone) in [
      (
        'waits',
        const UnifiedPushStatus(UnifiedPushPhase.active,
            distributor: _ntfy, waitsForTap: true),
        'Google wakes this phone until you connect ntfy.',
        'ntfy may not wake this phone until you connect it.',
      ),
      (
        'is silent',
        const UnifiedPushStatus(UnifiedPushPhase.failed,
            distributor: _ntfy, unanswered: true),
        "ntfy isn't answering yet. Google wakes this phone until you "
            'connect it.',
        "ntfy isn't answering yet. Connect it and it starts working.",
      ),
    ]) {
      testWidgets('while the pick $what the row says who wakes the phone',
          (tester) async {
        UnifiedPushController.googlePushForTest = true;
        controller
          ..status.value = status
          ..firebaseFallback.value = true;
        await pump(tester);
        expect(find.text(google), findsOneWidget);
        expect(connect, findsOneWidget);

        controller.googleHasToken.value = false;
        await tester.pump();
        expect(find.text(alone), findsOneWidget);
        controller
          ..googleHasToken.value = true
          ..firebaseFallback.value = false;
        await tester.pump();
        expect(find.text(alone), findsOneWidget);
      });
    }

    testWidgets('no button while the pick may still answer', (tester) async {
      controller.status.value = const UnifiedPushStatus(
          UnifiedPushPhase.registering,
          distributor: _ntfy,
          waitsForTap: true);
      await pump(tester);
      expect(find.text('Connecting to ntfy…'), findsOneWidget);
      expect(connect, findsNothing);
    });

    testWidgets('the button connects, and says when it could not',
        (tester) async {
      await tester.runAsync(() => controller.use(_ntfy));
      controller.endpointForTest();
      expect(phone.did, ['link ntfy', 'register']);
      controller.status.value = const UnifiedPushStatus(UnifiedPushPhase.active,
          distributor: _ntfy, waitsForTap: true);
      await pump(tester);
      final link = Completer<bool>();
      phone
        ..did.clear()
        ..onLink = (() => link.future)
        ..opens = false;
      await tester.tap(connect);
      await tester.pump();
      expect(tester.widget<HollowButton>(connect).loading, isTrue);
      link.complete(false);
      await tester.pump();
      await tester.pump();
      expect(phone.did, ['link ntfy', 'register', 'open ntfy']);
      expect(
          find.text("Couldn't reach ntfy. Check that it's still installed, "
              'then try again.'),
          findsOneWidget);
      controller.killForTest();
      await tester.pump(const Duration(seconds: 10));
    });
  });
}
