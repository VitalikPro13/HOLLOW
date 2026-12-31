/// AR-33, as Vitalik settled it: the service the person picked is sticky and
/// only they change it. While it is broken (a refused registration, an
/// endpoint without Web Push keys, a network error, a distributor uninstalled
/// or turned off) Google covers only with "Fall back to Google" on; off, the
/// relay keeps no Google token. The app retries on start, on return to the
/// screen, on a network change and on a backoff timer, saves a re-listed
/// distributor back to the connector, and returns to the pick by itself. Home
/// shows one item once an outage outlasts the grace, gone again on heal.
library;

import 'dart:io' show File;

import 'package:fake_async/fake_async.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/home_setup_provider.dart';
import 'package:hollow/src/core/services/push_notification_service.dart';
import 'package:hollow/src/core/services/relay_triggers.dart';
import 'package:hollow/src/core/services/unified_push_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/notification_settings_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/shell/home_inbox.dart';
import 'package:unifiedpush/unifiedpush.dart' show PushEndpoint, PushMessage;

import '../helpers/test_app.dart';

/// Saved settings in memory, and the relay token calls counted.
class _Api implements RustLibApi {
  final settings = <String, String>{};
  final tokens = <String>[];
  int unregisters = 0;

  /// What the relay was told, in order.
  final relay = <String>[];

  /// A settings store that cannot be read.
  bool unreadable = false;

  void reset() {
    settings.clear();
    tokens.clear();
    unregisters = 0;
    relay.clear();
    unreadable = false;
    held = null;
    link = null;
    waiting.clear();
  }

  /// The one token the relay holds for this device.
  String? held;

  /// Null: every call reaches the relay at once. False: it waits in the node,
  /// and dies with the app.
  bool? link;
  final waiting = <String>[];

  void _tell(String what) {
    if (link == false) {
      waiting.add(what);
      return;
    }
    relay.add(what);
    held = what == 'drop' ? null : what;
  }

  void setLink(bool up) {
    link = up;
    if (!up) return;
    final late = [...waiting];
    waiting.clear();
    late.forEach(_tell);
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (unreadable) throw StateError('locked');
    return settings[key];
  }

  @override
  Future<void> crateApiNetworkRegisterPushToken(
      {required String token, required String platform}) async {
    tokens.add(platform);
    _tell(platform);
  }

  @override
  Future<void> crateApiNetworkUnregisterPushToken() async {
    unregisters++;
    await Future<void>.delayed(Duration.zero);
    _tell('drop');
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

const _ntfy = 'io.heckel.ntfy';

/// The UnifiedPush connector: the distributor it saved and the installed ones.
class _Connector extends UnifiedPushConnector {
  String? distributor;
  List<String> installed;
  int registers = 0;
  _Connector({this.distributor, this.installed = const [_ntfy]});

  @override
  Future<void> initialize({
    required void Function(PushEndpoint, String) onNewEndpoint,
    required void Function(FailedReason, String) onRegistrationFailed,
    required void Function(String) onUnregistered,
    required void Function(PushMessage, String) onMessage,
  }) async {}

  @override
  Future<String?> getDistributor() async => distributor;

  @override
  Future<List<String>> getDistributors() async => installed;

  @override
  Future<void> saveDistributor(String distributor) async =>
      this.distributor = distributor;

  @override
  Future<void> register() async {
    registers++;
    onRegister?.call();
  }

  /// A distributor that answers from inside the call, as ntfy does.
  void Function()? onRegister;

  @override
  Future<void> unregister() async => distributor = null;

  /// ntfy's link activity closes at once.
  @override
  Future<bool> link(String distributor) async => true;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.reset();
    UnifiedPushController.supportedForTest = true;
    UnifiedPushController.googlePushForTest = true;
  });
  tearDown(() {
    UnifiedPushController.supportedForTest = null;
    UnifiedPushController.googlePushForTest = null;
  });

  /// A controller started with ntfy picked and working, Google's
  /// re-registration counted.
  Future<(UnifiedPushController, _Connector)> started(List<int> fallbacks,
      {bool fallbackOn = true}) async {
    if (!fallbackOn) api.settings[kFirebaseFallbackSetting] = '0';
    api.settings[kChosenDistributorSetting] = _ntfy;
    final connector = _Connector(distributor: _ntfy);
    final c = UnifiedPushController.forTest(connector: connector)
      ..onFallBackToFirebase = () => fallbacks.add(1);
    await c.init();
    return (c, connector);
  }

  /// The ways a picked service breaks.
  final breaks =
      <String, Future<void> Function(UnifiedPushController, _Connector)>{
    'a refused registration': (c, _) =>
        c.registrationFailedForTest(FailedReason.internalError),
    'a network error': (c, _) =>
        c.registrationFailedForTest(FailedReason.network),
    'an endpoint without Web Push keys': (c, _) =>
        c.newEndpointForTest(PushEndpoint('https://ntfy.example/up', null)),
    'the distributor uninstalled or turned off': (c, conn) {
      conn
        ..distributor = null
        ..installed = const [];
      return c.unregisteredForTest();
    },
  };

  group('the pick is sticky', () {
    for (final way in breaks.entries) {
      for (final on in [true, false]) {
        test('${way.key} keeps ntfy with the fallback ${on ? 'on' : 'off'}',
            () async {
          final fallbacks = <int>[];
          final (c, conn) = await started(fallbacks, fallbackOn: on);

          await way.value(c, conn);

          expect(c.status.value.phase, UnifiedPushPhase.failed);
          expect(c.status.value.distributor, _ntfy);
          expect(api.settings[kChosenDistributorSetting], _ntfy);
          if (on) {
            expect(fallbacks, hasLength(1), reason: 'Google covers');
            expect(c.isActive, isFalse);
          } else {
            expect(fallbacks, isEmpty);
            expect(c.isActive, isTrue,
                reason: 'a later Google token must not reach the relay');
            expect(api.unregisters, 1,
                reason: 'the relay drops a token this run did not send');
            expect(api.tokens, isEmpty);
          }
        });
      }
    }

    test('a start with the distributor gone keeps it, Google off', () async {
      api.settings[kFirebaseFallbackSetting] = '0';
      api.settings[kChosenDistributorSetting] = _ntfy;
      final conn = _Connector(installed: const []);
      final c = UnifiedPushController.forTest(connector: conn);

      await c.init();

      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.distributor, _ntfy);
      expect(api.unregisters, 1);
      expect(conn.registers, 0);
    });

    test('with the fallback off an endpoint sent this run stays', () async {
      final (c, _) = await started([], fallbackOn: false);
      c.endpointForTest();
      expect(api.tokens, ['unifiedpush']);

      await c.registrationFailedForTest(FailedReason.network);

      expect(api.unregisters, 0);
    });

    test('a repeated report of one outage acts once', () async {
      final (c, _) = await started([], fallbackOn: false);
      await c.registrationFailedForTest(FailedReason.network);
      await c.registrationFailedForTest(FailedReason.internalError);
      await c.unregisteredForTest();
      expect(api.unregisters, 1);
    });

    test('only the person picks Google, and only they pick again', () async {
      final (c, _) = await started([]);
      await c.registrationFailedForTest(FailedReason.network);

      await c.useFirebase();
      expect(c.status.value.phase, UnifiedPushPhase.off);
      expect(api.settings[kChosenDistributorSetting], '');

      await c.use(_ntfy);
      expect(c.status.value.distributor, _ntfy);
      expect(api.settings[kChosenDistributorSetting], _ntfy);
    });

    test('an install from before learns the pick at its next start',
        () async {
      final conn = _Connector(distributor: _ntfy);
      await UnifiedPushController.forTest(connector: conn).init();
      expect(api.settings[kChosenDistributorSetting], _ntfy);
      expect(conn.registers, 1);
    });
  });

  group('it heals by itself', () {
    test('Google covers, then the pick takes the relay back', () async {
      final fallbacks = <int>[];
      final (c, _) = await started(fallbacks);
      await c.registrationFailedForTest(FailedReason.network);
      expect(fallbacks, hasLength(1));

      c.endpointForTest();

      expect(c.status.value.phase, UnifiedPushPhase.active);
      expect(c.status.value.distributor, _ntfy);
      expect(c.isActive, isTrue);
      expect(api.tokens, ['unifiedpush']);
    });

    final triggers = <String, void Function(UnifiedPushController)>{
      'a network change': (c) => c.networkChangedForTest(),
      'a return to the screen': (c) =>
          c.didChangeAppLifecycleState(AppLifecycleState.resumed),
    };
    for (final t in triggers.entries) {
      test('${t.key} registers the broken pick again', () async {
        final (c, conn) = await started([]);
        await c.registrationFailedForTest(FailedReason.network);
        final before = conn.registers;

        t.value(c);
        await pumpEventQueue();

        expect(conn.registers, before + 1);
      });
    }

    testWidgets('a native network change reaches the retry', (tester) async {
      late UnifiedPushController c;
      late _Connector conn;
      await tester.runAsync(() async {
        (c, conn) = await started([]);
      });
      await c.registrationFailedForTest(FailedReason.network);
      final triggers = RelayTriggers(
        phone: true,
        nudge: (_) {},
        setBackground: (_) {},
        suspend: () async {},
        log: (_) {},
      )..start();
      addTearDown(triggers.dispose);
      final before = conn.registers;

      await tester.binding.defaultBinaryMessenger.handlePlatformMessage(
          RelayTriggers.channelName,
          const StandardMethodCodec()
              .encodeMethodCall(const MethodCall('network')),
          (_) {});
      await tester.pump();

      expect(conn.registers, before + 1);
      c.endpointForTest();
      // Earlier tests' controllers heard the same change; let their waits end.
      await tester.pump(kPushAnswerWait * 2);
    });

    test('a working pick that went away silently is noticed on return',
        () async {
      final (c, conn) = await started([], fallbackOn: false);
      c.endpointForTest();
      conn
        ..distributor = null
        ..installed = const [];

      c.didChangeAppLifecycleState(AppLifecycleState.resumed);
      await pumpEventQueue();

      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.distributor, _ntfy);
    });

    test('nothing retries while a registration waits for its answer',
        () async {
      final (c, conn) = await started([]);
      expect(c.status.value.phase, UnifiedPushPhase.registering);
      c.networkChangedForTest();
      await pumpEventQueue();
      expect(conn.registers, 1);
    });

    test('nothing retries while the pick works', () async {
      final (c, conn) = await started([]);
      c.endpointForTest();
      final before = conn.registers;
      c.networkChangedForTest();
      c.didChangeAppLifecycleState(AppLifecycleState.resumed);
      await pumpEventQueue();
      expect(conn.registers, before);
    });

    testWidgets('the backoff timer registers it again', (tester) async {
      late UnifiedPushController c;
      late _Connector conn;
      await tester.runAsync(() async {
        (c, conn) = await started([]);
      });
      await c.registrationFailedForTest(FailedReason.network);
      final before = conn.registers;
      await tester.pump(kPushRetryDelays.first);
      await tester.pump();
      expect(conn.registers, before + 1);
      await tester.pump(kPushRetryDelays[1]);
      await tester.pump();
      expect(conn.registers, before + 2);
      c.endpointForTest();
    });

    test('a re-listed distributor is saved back and registered', () async {
      final (c, conn) = await started([], fallbackOn: false);
      conn
        ..distributor = null
        ..installed = const [];
      await c.unregisteredForTest();
      final before = conn.registers;

      c.networkChangedForTest();
      await pumpEventQueue();
      expect(conn.registers, before, reason: 'still gone');

      conn.installed = const [_ntfy];
      c.networkChangedForTest();
      await pumpEventQueue();
      expect(conn.distributor, _ntfy);
      expect(conn.registers, before + 1);
    });

    test('a start registers the pick', () async {
      final (_, conn) = await started([]);
      expect(conn.registers, 1);
    });
  });

  group('a reinstalled distributor that stays silent', () {
    /// ntfy uninstalled while picked, the fallback off: the outage is on.
    Future<(UnifiedPushController, _Connector)> gone(
        WidgetTester tester) async {
      late UnifiedPushController c;
      late _Connector conn;
      await tester.runAsync(() async {
        (c, conn) = await started([], fallbackOn: false);
      });
      conn
        ..distributor = null
        ..installed = const [];
      await c.unregisteredForTest();
      return (c, conn);
    }

    Future<void> retryNow(WidgetTester tester, UnifiedPushController c) async {
      c.networkChangedForTest();
      await tester.pump();
    }

    testWidgets('shows the hint once a retry registered and nothing came',
        (tester) async {
      final (c, conn) = await gone(tester);
      conn.installed = const [_ntfy];
      await retryNow(tester, c);
      expect(conn.distributor, _ntfy, reason: 'saved back and registered');
      expect(c.status.value.unanswered, isFalse);

      await tester.pump(kPushAnswerWait + const Duration(seconds: 1));
      expect(c.status.value.unanswered, isTrue);
      expect(c.status.value.distributor, _ntfy);

      c.endpointForTest();
      expect(c.status.value.phase, UnifiedPushPhase.active);
      expect(c.status.value.unanswered, isFalse);
      await tester.pump(kPushRetryDelays.last * 2);
    });

    testWidgets('never while it is uninstalled', (tester) async {
      final (c, _) = await gone(tester);
      await retryNow(tester, c);
      await tester.pump(kPushAnswerWait + const Duration(seconds: 1));
      expect(c.status.value.unanswered, isFalse);
      c.endpointForTest();
      await tester.pump(kPushRetryDelays.last * 2);
    });

    testWidgets('never on a first failure before any retry', (tester) async {
      late UnifiedPushController c;
      await tester.runAsync(() async {
        (c, _) = await started([], fallbackOn: false);
      });
      await c.registrationFailedForTest(FailedReason.network);
      await tester.pump(kPushRetryDelays.first - const Duration(seconds: 1));
      expect(c.status.value.unanswered, isFalse);
      c.endpointForTest();
      await tester.pump(kPushRetryDelays.last * 2);
    });

    testWidgets('a refusal inside the wait counts as an answer',
        (tester) async {
      final (c, conn) = await gone(tester);
      conn.installed = const [_ntfy];
      await retryNow(tester, c);
      await c.registrationFailedForTest(FailedReason.network);

      await tester.pump(kPushAnswerWait + const Duration(seconds: 1));

      expect(c.status.value.unanswered, isFalse);
      c.endpointForTest();
      await tester.pump(kPushRetryDelays.last * 2);
    });

    testWidgets('an answer from the distributor takes it away',
        (tester) async {
      final (c, conn) = await gone(tester);
      conn.installed = const [_ntfy];
      await retryNow(tester, c);
      await tester.pump(kPushAnswerWait + const Duration(seconds: 1));
      expect(c.status.value.unanswered, isTrue);

      await c.registrationFailedForTest(FailedReason.network);
      expect(c.status.value.unanswered, isFalse);
      c.endpointForTest();
      await tester.pump(kPushRetryDelays.last * 2);
    });
  });

  group('the Home item', () {
    testWidgets('shows after the grace, not before, and clears on heal',
        (tester) async {
      late UnifiedPushController c;
      await tester.runAsync(() async {
        (c, _) = await started([], fallbackOn: false);
      });
      await c.registrationFailedForTest(FailedReason.network);
      await tester.pump(kPushAttentionGrace - const Duration(seconds: 1));
      expect(c.needsAttention.value, isFalse);
      await tester.pump(const Duration(seconds: 2));
      expect(c.needsAttention.value, isTrue);

      c.endpointForTest();
      expect(c.needsAttention.value, isFalse);
    });

    testWidgets('a blip healed inside the grace never shows', (tester) async {
      late UnifiedPushController c;
      await tester.runAsync(() async {
        (c, _) = await started([]);
      });
      await c.registrationFailedForTest(FailedReason.network);
      await tester.pump(kPushAttentionGrace - const Duration(seconds: 5));
      c.endpointForTest();
      await tester.pump(kPushAttentionGrace * 2);
      expect(c.needsAttention.value, isFalse);
    });

    Future<void> pumpHome(WidgetTester tester, PushAttention? push) async {
      tester.view.physicalSize = const Size(1000, 900);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(extra: [
          homeSetupProvider.overrideWith(_Setup.new),
          pushAttentionProvider.overrideWithValue(push),
        ]),
        child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: const Scaffold(body: HomeAttention()),
        ),
      ));
      await tester.pump(const Duration(milliseconds: 100));
    }

    testWidgets('says notifications are off with the fallback off',
        (tester) async {
      await pumpHome(
          tester, (distributor: _ntfy, googleWakes: false, unanswered: false));
      expect(find.text('Notifications are off'), findsOneWidget);
      expect(find.textContaining("ntfy isn't working right now"),
          findsOneWidget);
      expect(find.text('Open settings'), findsOneWidget);
    });

    testWidgets('says Google covers with the fallback on', (tester) async {
      await pumpHome(
          tester, (distributor: _ntfy, googleWakes: true, unanswered: false));
      expect(find.text('Google is waking this phone'), findsOneWidget);
    });

    testWidgets('asks to open a silent reinstalled distributor once',
        (tester) async {
      await pumpHome(
          tester, (distributor: _ntfy, googleWakes: false, unanswered: true));
      expect(find.text('Notifications are off'), findsOneWidget);
      expect(find.text('Connect ntfy'), findsOneWidget);
      expect(find.text('Open settings'), findsNothing);
      expect(
          find.text(
              "ntfy isn't answering yet. Connect it and it starts working."),
          findsOneWidget);
    });

    testWidgets('is absent while nothing is broken', (tester) async {
      await pumpHome(tester, null);
      expect(find.text('Notifications are off'), findsNothing);
      expect(find.text('Google is waking this phone'), findsNothing);
    });
  });

  group('the fallback setting', () {
    test('turning it on while broken covers at once, off withdraws Google',
        () async {
      final fallbacks = <int>[];
      final (c, _) = await started(fallbacks, fallbackOn: false);
      await c.registrationFailedForTest(FailedReason.network);
      expect(api.unregisters, 1);

      await c.setFirebaseFallback(true);
      expect(fallbacks, hasLength(1));
      expect(c.isActive, isFalse);

      await c.setFirebaseFallback(false);
      expect(api.unregisters, 2);
      expect(c.isActive, isTrue);
      expect(c.status.value.distributor, _ntfy);
    });

    test('an unread setting never lets Google cover', () async {
      final fallbacks = <int>[];
      final (c, _) = await started(fallbacks);
      c.firebaseFallback.value = null;
      api.unreadable = true;

      await c.registrationFailedForTest(FailedReason.internalError);

      expect(fallbacks, isEmpty);
      expect(c.isActive, isTrue);
    });

    test('the choice survives a restart and defaults to on', () async {
      expect(await UnifiedPushController.forTest().loadFirebaseFallback(),
          isTrue);
      await UnifiedPushController.forTest().setFirebaseFallback(false);
      expect(await UnifiedPushController.forTest().loadFirebaseFallback(),
          isFalse);
    });
  });

  group('a build without Google (F-Droid)', () {
    setUp(() => UnifiedPushController.googlePushForTest = false);

    for (final way in breaks.entries) {
      test('${way.key} ends in no push, never in Google', () async {
        // The saved choice of an ordinary build this one was installed over.
        api.settings[kFirebaseFallbackSetting] = '1';
        final fallbacks = <int>[];
        final (c, conn) = await started(fallbacks);

        await way.value(c, conn);

        expect(c.status.value.phase, UnifiedPushPhase.failed);
        expect(c.status.value.distributor, _ntfy);
        expect(fallbacks, isEmpty);
        expect(c.isActive, isTrue, reason: 'no Google token may follow');
        await pumpEventQueue();
        expect(api.relay.toSet(), {'drop'});
      });
    }

    test('it still heals by itself', () async {
      final (c, _) = await started([]);
      await c.registrationFailedForTest(FailedReason.network);
      c.endpointForTest();
      expect(c.status.value.phase, UnifiedPushPhase.active);
      expect(api.tokens, ['unifiedpush']);
    });

    test('Off takes the endpoint back from the relay', () async {
      final fallbacks = <int>[];
      final (c, conn) = await started(fallbacks);
      c.endpointForTest();

      await c.useFirebase();
      await pumpEventQueue();

      expect(c.status.value.phase, UnifiedPushPhase.off);
      expect(conn.distributor, isNull);
      expect(api.relay, ['drop', 'unifiedpush', 'drop']);
      expect(fallbacks, isEmpty);
    });

    test('a start with nothing picked takes back what the relay still holds',
        () async {
      await UnifiedPushController.forTest(connector: _Connector()).init();
      expect(api.unregisters, 1);
    });

    test('a service that worked is remembered over a restart', () async {
      final (c, _) = await started([]);
      expect(c.worked.value, isFalse);
      c.endpointForTest();
      expect(c.worked.value, isTrue);

      final next = UnifiedPushController.forTest(
          connector: _Connector(distributor: _ntfy));
      await next.loadWorked();
      expect(next.worked.value, isTrue, reason: 'before push starts');
      await next.init();
      await next.registrationFailedForTest(FailedReason.network);
      expect(next.worked.value, isTrue, reason: 'an outage is its own item');
    });

    for (final (what, act) in [
      ('Off', (UnifiedPushController c) => c.useFirebase()),
      ('another service', (UnifiedPushController c) => c.use('org.other')),
      ('a wipe', (UnifiedPushController c) => c.forget()),
    ]) {
      test('$what starts the setup step over', () async {
        final (c, _) = await started([]);
        c.endpointForTest();
        await act(c);
        expect(c.worked.value, isFalse);
      });
    }

    /// A controller after a start: what Home may offer.
    Future<UnifiedPushController> launch([_Connector? connector]) async {
      final c = UnifiedPushController.forTest(connector: connector ?? _Connector());
      await c.loadWorked();
      expect(c.offerPick.value, isFalse, reason: 'the pick is not read yet');
      await c.init();
      return c;
    }

    // Installed over an ordinary build, where Google woke the phone.
    test('nothing picked is offered on Home, until a service is', () async {
      final c = await launch();
      expect(c.offerPick.value, isTrue);
      await c.use(_ntfy);
      expect(c.offerPick.value, isFalse, reason: 'before it even answers');
      expect((await launch(_Connector(distributor: _ntfy))).offerPick.value,
          isFalse);
    });

    test('a service picked in the ordinary build counts', () async {
      api.settings[kChosenDistributorSetting] = _ntfy;
      expect((await launch()).offerPick.value, isFalse);
    });

    test('Google picked over a service there leaves nothing to wake the phone',
        () async {
      api.settings[kChosenDistributorSetting] = '';
      expect((await launch()).offerPick.value, isTrue);
    });

    for (final (what, say) in [
      ('No thanks', (UnifiedPushController c) => c.declinePick()),
      ('Off in Settings', (UnifiedPushController c) => c.useFirebase()),
    ]) {
      test('"$what" is remembered', () async {
        final c = await launch();
        await say(c);
        expect(c.offerPick.value, isFalse);
        expect((await launch()).offerPick.value, isFalse);
      });
    }

    test('a wiped install offers nothing', () async {
      final c = await launch();
      await c.forget();
      expect(c.offerPick.value, isFalse);
    });

    test('an answer that cannot be read asks nothing', () async {
      api.unreadable = true;
      expect((await launch()).offerPick.value, isFalse);
    });

    test('an ordinary build offers nothing and keeps no answer', () async {
      UnifiedPushController.googlePushForTest = true;
      final c = await launch();
      expect(c.offerPick.value, isFalse);
      await c.declinePick();
      await c.useFirebase();
      expect(api.settings.containsKey(kPickDeclinedSetting), isFalse);
    });

    test('an ordinary build keeps no such mark', () async {
      UnifiedPushController.googlePushForTest = true;
      final (c, _) = await started([]);
      c.endpointForTest();
      await c.loadWorked();
      expect(c.worked.value, isFalse);
      expect(api.settings.containsKey(kDistributorWorkedSetting), isFalse);
    });

    // Installed over an ordinary build whose Google token the relay holds.
    test('a pick that stays silent leaves no Google token at the relay',
        () async {
      final (c, conn) = await started([]);
      expect(conn.registers, 1);
      expect(c.status.value.phase, UnifiedPushPhase.registering);
      expect(api.relay, ['drop']);
    });

    test('the endpoint lands behind the drop, however fast the answer',
        () async {
      api.settings[kChosenDistributorSetting] = _ntfy;
      final conn = _Connector(distributor: _ntfy);
      final c = UnifiedPushController.forTest(connector: conn);
      conn.onRegister = c.endpointForTest;
      await c.init();
      await pumpEventQueue();
      expect(api.relay, ['drop', 'unifiedpush']);
      expect(c.status.value.phase, UnifiedPushPhase.active);
    });

    test('an ordinary build with a pick keeps what the relay holds', () async {
      UnifiedPushController.googlePushForTest = true;
      await started([]);
      expect(api.relay, isEmpty);
    });

    test('Hollow asks for the notification permission itself', () async {
      final did = <String>[];
      Future<void> start({required bool google}) =>
          PushNotificationService.startGoogleOrAsk(
            google: google,
            startGoogle: () async => did.add('google'),
            ask: () async => did.add('ask'),
          );
      await start(google: false);
      expect(did, ['ask']);
      await start(google: true);
      expect(did, ['ask', 'google'], reason: 'Firebase asks there');
      final source = File('lib/src/core/services/push_notification_service.dart')
          .readAsStringSync()
          .replaceAll('\r\n', '\n');
      expect(
          source,
          contains('await startGoogleOrAsk(\n'
              '      google: fcmLink.available,\n'
              '      startGoogle: _startFirebase,\n'
              '      ask: requestMobileNotificationPermission,'));
    });

    test('an ordinary build with nothing picked keeps its Google token',
        () async {
      UnifiedPushController.googlePushForTest = true;
      await UnifiedPushController.forTest(connector: _Connector()).init();
      expect(api.unregisters, 0);
    });
  });

  // One phone over several starts, of this build and of an ordinary one.
  group('F-Droid, what survives a start', () {
    const other = 'org.unifiedpush.distributor.sunup';
    late _Connector phone;
    UnifiedPushController? running;
    setUp(() => phone = _Connector(installed: const [_ntfy, other]));
    tearDown(() => running?.killForTest());

    /// Kills what runs and starts [google]'s build, as the app does: the store,
    /// then push, then Google's own token.
    UnifiedPushController start(FakeAsync async,
        {bool google = false, bool online = true}) {
      running?.killForTest();
      api.waiting.clear();
      api.relay.clear();
      api.setLink(online);
      UnifiedPushController.googlePushForTest = google;
      final c = UnifiedPushController.forTest(connector: phone);
      void token() {
        if (!c.isActive) api._tell('google');
      }

      c.onFallBackToFirebase = token;
      running = c;
      c.loadWorked();
      async.flushMicrotasks();
      c.init().then((_) {
        if (google) token();
      });
      if (online) c.relayLink(true);
      async.elapse(const Duration(milliseconds: 100));
      return c;
    }

    void answer(FakeAsync async, UnifiedPushController c) {
      c.endpointForTest();
      async.flushMicrotasks();
    }

    void run(Future<void> Function() act, FakeAsync async) {
      act();
      async.elapse(kReregisterPause + const Duration(milliseconds: 100));
    }

    /// A phone on which ntfy woke this build.
    void ntfyWorked(FakeAsync async) {
      final c = start(async);
      run(() => c.use(_ntfy), async);
      answer(async, c);
      expect(c.worked.value, isTrue);
      expect(api.held, 'unifiedpush');
    }

    void cases(String name, void Function(FakeAsync) body) =>
        test(name, () => fakeAsync((async) {
              body(async);
              running?.killForTest();
              async.flushMicrotasks();
            }));

    cases('a fresh install: the step is done once the pick answers', (async) {
      final c = start(async);
      expect(c.worked.value, isFalse);
      expect(c.offerPick.value, isTrue);
      run(() => c.use(_ntfy), async);
      expect(c.worked.value, isFalse, reason: 'picked is not answered');
      expect(api.held, isNull);
      answer(async, c);
      expect(c.worked.value, isTrue);
      expect(api.held, 'unifiedpush');
    });

    cases('a start leaves a working endpoint at the relay', (async) {
      ntfyWorked(async);
      final c = start(async);
      expect(c.worked.value, isTrue);
      expect(api.relay, isEmpty, reason: 'nothing of Google can be there');
      expect(api.held, 'unifiedpush', reason: 'killed before the answer');
      answer(async, c);
      expect(api.relay, ['unifiedpush']);
    });

    for (final picked in [true, false]) {
      cases("over an ordinary build Google's token goes first, a service "
          '${picked ? '' : 'not '}picked there', (async) {
        final before = start(async, google: true);
        if (picked) {
          run(() => before.use(_ntfy), async);
          run(() => before.registrationFailedForTest(FailedReason.network),
              async);
        }
        expect(api.held, 'google');

        final c = start(async);
        expect(api.relay, ['drop']);
        expect(api.held, isNull);
        expect(c.worked.value, isFalse);
        expect(c.offerPick.value, !picked);
      });
    }

    cases('killed before the first answer: no Google token comes back, and the '
        'next start asks again', (async) {
      start(async, google: true);
      run(() => start(async).use(_ntfy), async);
      final c = start(async);
      expect(api.held, isNull);
      expect(c.worked.value, isFalse);
      answer(async, c);
      expect(api.held, 'unifiedpush');
      start(async);
      expect(api.held, 'unifiedpush');
    });

    cases('an ordinary build with Google picked in between', (async) {
      ntfyWorked(async);
      final google = start(async, google: true);
      run(google.useFirebase, async);
      expect(api.held, 'google');

      final c = start(async);
      expect(api.held, isNull);
      expect(c.worked.value, isFalse, reason: 'nothing wakes the phone');
      expect(c.offerPick.value, isTrue);
    });

    cases('an ordinary build in between, the pick kept, Google covering',
        (async) {
      ntfyWorked(async);
      final google = start(async, google: true);
      run(() => google.registrationFailedForTest(FailedReason.network), async);
      expect(api.held, 'google');

      final c = start(async);
      expect(api.held, isNull);
      expect(c.worked.value, isFalse, reason: 'ntfy did not answer here since');
      answer(async, c);
      expect(c.worked.value, isTrue);
      expect(api.held, 'unifiedpush');
    });

    cases('marks left from another pick count for nothing', (async) {
      ntfyWorked(async);
      api.settings[kChosenDistributorSetting] = other;
      phone.distributor = other;
      expect(start(async).worked.value, isFalse, reason: 'Sunup never answered');
      expect(api.held, isNull, reason: "ntfy's endpoint is not the pick's");
    });

    cases('a service the connector names and the setting does not', (async) {
      ntfyWorked(async);
      phone.distributor = other;
      final c = start(async);
      expect(api.settings[kChosenDistributorSetting], other);
      expect(c.worked.value, isFalse);
      expect(api.held, isNull);
    });

    cases('Off, then the same service again, starts over', (async) {
      ntfyWorked(async);
      var c = start(async);
      run(c.useFirebase, async);
      expect(api.held, isNull);
      run(() => c.use(_ntfy), async);
      expect(c.worked.value, isFalse);
      c = start(async);
      expect(c.worked.value, isFalse, reason: 'it has not answered since');
      expect(api.relay, ['drop']);
    });

    cases('another service starts over, the old endpoint gone', (async) {
      ntfyWorked(async);
      var c = start(async);
      run(() => c.use(other), async);
      c
        ..relayLink(false)
        ..relayLink(true);
      async.flushMicrotasks();
      c = start(async);
      expect(c.worked.value, isFalse);
      expect(api.held, isNull);
    });

    cases('another service that says nothing takes the old endpoint along',
        (async) {
      ntfyWorked(async);
      final c = start(async);
      run(() => c.use(other), async);
      async.elapse(kPushAnswerWait);
      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(api.held, isNull, reason: 'ntfy was told to forget it');
    });

    cases('an endpoint the relay never heard of counts as not held', (async) {
      start(async, google: true);
      var c = start(async, online: false);
      run(() => c.use(_ntfy), async);
      answer(async, c);
      expect(c.worked.value, isTrue);
      expect(api.held, 'google', reason: 'offline all along');

      c = start(async);
      expect(api.held, isNull);
      expect(c.worked.value, isTrue);
    });

    cases('an endpoint the relay hears of later counts from then on', (async) {
      var c = start(async, online: false);
      run(() => c.use(_ntfy), async);
      answer(async, c);
      api.setLink(true);
      c.relayLink(true);
      async.flushMicrotasks();
      expect(api.held, 'unifiedpush');
      c = start(async);
      expect(api.relay, isEmpty);
    });

    cases('a link lost before the answer keeps it from counting', (async) {
      start(async, google: true);
      final c = start(async);
      run(() => c.use(_ntfy), async);
      c.relayLink(false);
      answer(async, c);
      start(async);
      expect(api.relay, ['drop']);
    });

    cases('another relay may still hold what an ordinary build left there',
        (async) {
      ntfyWorked(async);
      api.settings['relay_domain'] = 'relay.example.net';
      api.held = 'google';
      final c = start(async);
      expect(api.held, isNull);
      answer(async, c);
      start(async);
      expect(api.held, 'unifiedpush');
    });

    cases('marks that cannot be read count as nothing held', (async) {
      ntfyWorked(async);
      api.unreadable = true;
      start(async);
      expect(api.held, isNull);
    });

    cases('a service that says nothing is an outage, and heals', (async) {
      final c = start(async);
      run(() => c.use(_ntfy), async);
      async.elapse(kPushAnswerWait);
      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.unanswered, isTrue, reason: 'open it once');
      async.elapse(kPushAttentionGrace);
      expect(c.needsAttention.value, isTrue);
      expect(phone.registers, greaterThan(1), reason: 'it is asked again');
      expect(c.worked.value, isFalse);

      answer(async, c);
      expect(c.status.value.phase, UnifiedPushPhase.active);
      expect(c.needsAttention.value, isFalse);
      expect(c.status.value.waitsForTap, isTrue,
          reason: 'it answered a retry nobody tapped');
      expect(c.worked.value, isFalse);
    });

    cases('a wiped install leaves no mark behind', (async) {
      final c = start(async);
      run(() => c.use(_ntfy), async);
      answer(async, c);
      run(c.forget, async);
      api.settings.clear();
      c.relayLink(true);
      async.flushMicrotasks();
      expect(api.settings, isEmpty);
    });

    cases('a silent start is one too, and keeps the endpoint', (async) {
      ntfyWorked(async);
      final c = start(async);
      async.elapse(kPushAnswerWait);
      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.unanswered, isTrue);
      expect(c.worked.value, isTrue, reason: 'an outage is its own item');
      expect(api.held, 'unifiedpush');
    });

    cases('a service that is gone is no silent one', (async) {
      ntfyWorked(async);
      phone
        ..distributor = null
        ..installed = const [];
      final c = start(async);
      // Before the first retry, which would tell the two apart again.
      async.elapse(kPushAnswerWait);
      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.unanswered, isFalse);
    });

    cases('an answer in time is no outage', (async) {
      ntfyWorked(async);
      final c = start(async);
      answer(async, c);
      async.elapse(kPushAnswerWait * 2);
      expect(c.status.value.phase, UnifiedPushPhase.active);
    });

    cases('an ordinary build waits no longer for its pick at a start', (async) {
      phone.distributor = _ntfy;
      final c = start(async, google: true);
      expect(c.status.value.phase, UnifiedPushPhase.registering);
      async.elapse(kPushAnswerWait);
      expect(c.status.value.phase, UnifiedPushPhase.failed);
      expect(c.status.value.unanswered, isTrue);
      expect(api.held, 'google');
      async.elapse(kPushAttentionGrace);
      expect(c.needsAttention.value, isTrue);
      answer(async, c);
      expect(c.status.value.phase, UnifiedPushPhase.active);
      expect(c.status.value.needsConnect, isFalse);
      expect(c.needsAttention.value, isFalse);
      expect(api.held, 'unifiedpush');
    });

    cases('an ordinary build keeps no mark, and takes back what it finds',
        (async) {
      var c = start(async, google: true);
      run(() => c.use(_ntfy), async);
      answer(async, c);
      expect(api.settings.keys,
          unorderedEquals([
            kChosenDistributorSetting,
            kPickWaitsSetting,
            kPickEndpointSetting,
          ]));
      expect(api.settings[kPickWaitsSetting], '');
      expect(api.relay, isNot(contains('drop')));

      ntfyWorked(async);
      start(async, google: true);
      expect(api.settings[kDistributorWorkedSetting], '');
      expect(api.settings[kRelayHoldsEndpointSetting], '');
    });

    test('the node says when the relay is up', () {
      final source = File('lib/src/core/providers/event_provider.dart')
          .readAsStringSync()
          .replaceAll('\r\n', '\n');
      for (final (event, up) in [
        ('NetworkEvent_RelayDisconnected()', false),
        ('NetworkEvent_RelayConnected()', true),
        ('NetworkEvent_RelayConnecting() || NetworkEvent_RelaySuspended()',
            false),
      ]) {
        expect(
            source,
            contains('case $event:\n'
                '        UnifiedPushController.instance.relayLink($up);'));
      }
    });
  });

  group('Settings', () {
    final controller = UnifiedPushController.instance;
    setUp(() {
      controller.status.value = UnifiedPushStatus.off;
      controller.firebaseFallback.value = null;
      controller.onFallBackToFirebase = null;
    });

    Future<void> pump(WidgetTester tester) async {
      tester.view.physicalSize = const Size(400, 1600);
      tester.view.devicePixelRatio = 1.0;
      addTearDown(tester.view.resetPhysicalSize);
      addTearDown(tester.view.resetDevicePixelRatio);
      await tester.pumpWidget(ProviderScope(
        overrides: hollowTestOverrides(),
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
    }

    // On Linux the system row asks the session bus for a notification server
    // under a 5 s timeout; it runs out here rather than outliving the tree.
    void settingsTest(String name, Future<void> Function(WidgetTester) body) =>
        testWidgets(name, (tester) async {
          await body(tester);
          await tester.pump(const Duration(seconds: 6));
        });

    Finder toggle() => find.byWidgetPredicate(
        (w) => w is HollowToggle && w.semanticLabel == 'Fall back to Google');

    settingsTest('the row is on by default and saves a change', (tester) async {
      await pump(tester);
      expect(tester.widget<HollowToggle>(toggle()).value, isTrue);
      await tester.tap(toggle());
      await tester.pump();
      await tester.pump();
      expect(api.settings[kFirebaseFallbackSetting], '0');
      expect(tester.widget<HollowToggle>(toggle()).value, isFalse);
    });

    settingsTest('a broken pick stays selected, even when not installed',
        (tester) async {
      api.settings[kFirebaseFallbackSetting] = '0';
      controller.status.value = const UnifiedPushStatus(
          UnifiedPushPhase.failed,
          distributor: _ntfy,
          failure: FailedReason.network);
      await pump(tester);
      final chip = tester.widget<HollowChip>(find.byWidgetPredicate(
          (w) => w is HollowChip && w.label == 'ntfy'));
      expect(chip.selected, isTrue);
      expect(
          find.text("ntfy isn't working right now. "
              "Notifications are off until it's back."),
          findsOneWidget);
    });

    settingsTest('a silent reinstalled pick asks to be connected',
        (tester) async {
      controller.status.value = const UnifiedPushStatus(
          UnifiedPushPhase.failed,
          distributor: _ntfy,
          failure: FailedReason.internalError,
          unanswered: true);
      await pump(tester);
      expect(
          find.text(
              "ntfy isn't answering yet. Google wakes this phone until you "
              'connect it.'),
          findsOneWidget);
    });

    settingsTest('with the fallback on it says Google covers', (tester) async {
      controller.status.value = const UnifiedPushStatus(
          UnifiedPushPhase.failed,
          distributor: _ntfy,
          failure: FailedReason.network);
      await pump(tester);
      expect(
          find.text("ntfy isn't working right now. "
              "Google wakes the phone until it's back."),
          findsOneWidget);
    });

    settingsTest('without Google there is Off and no word of Google',
        (tester) async {
      UnifiedPushController.googlePushForTest = false;
      await pump(tester);
      final off = tester.widget<HollowChip>(find.byWidgetPredicate(
          (w) => w is HollowChip && w.label == 'Off'));
      expect(off.selected, isTrue);
      expect(
          find.text('Nothing wakes this phone yet. Install a UnifiedPush app '
              'such as ntfy, then pick it here.'),
          findsOneWidget,
          reason: 'no such app here: the way on, in the row itself');
      SettingsRow row() => tester.widget<SettingsRow>(find.byWidgetPredicate(
          (w) => w is SettingsRow && w.title == 'Wake-up service'));
      expect(row().info, contains('messages wait until you open Hollow'));

      // Someone installs ntfy and comes back.
      controller.connector = _Connector();
      await tester.pumpWidget(const SizedBox());
      await pump(tester);
      await tester.pump();
      expect(find.text('ntfy'), findsOneWidget);
      expect(
          find.text(
              'Nothing wakes this phone. Messages wait until you open Hollow.'),
          findsOneWidget);
      expect(row().info, isNull);
      controller.connector = _Connector(installed: const []);
      await tester.pumpWidget(const SizedBox());
      await pump(tester);
      expect(toggle(), findsNothing);
      expect(find.textContaining('Google'), findsNothing);

      controller.firebaseFallback.value = true;
      controller.status.value = const UnifiedPushStatus(
          UnifiedPushPhase.failed,
          distributor: _ntfy,
          failure: FailedReason.network);
      await tester.pump();
      expect(
          find.text("ntfy isn't working right now. "
              "Notifications are off until it's back."),
          findsOneWidget);
      expect(find.textContaining('Google'), findsNothing);
    });

    settingsTest('never shows where UnifiedPush does not exist',
        (tester) async {
      UnifiedPushController.supportedForTest = false;
      await pump(tester);
      expect(find.text('Fall back to Google'), findsNothing);
      expect(find.text('Push delivery'), findsNothing);
    });
  });
}

class _Setup extends HomeSetupNotifier {
  @override
  HomeSetupState build() =>
      const HomeSetupState(loaded: true, hidden: true, phraseSaved: true);
}
