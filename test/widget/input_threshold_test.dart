// #160: the input threshold in Settings. Off by default and then nothing new
// runs; on, a slider sets the line over a live bar of the mic's level. The
// bar opens the microphone only while the rows are on screen and the switch
// is on, never during a call (it reads the call's capture processor then),
// and never beside the microphone test.
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/input_gate.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/input_threshold_rows.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/fake_mic.dart';
import '../helpers/test_app.dart';

const _quietChannels = ['FlutterWebRTC.Method', 'FlutterWebRTC.Event', 'win32audio'];

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _NoInput extends AudioInputDeviceNotifier {
  @override
  Future<String?> build() async => null;
}

class _IdleCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

var _startOn = false;
var _inRoom = false;
var _muted = false;

class _Lock extends AppLockedNotifier {
  @override
  bool build() => false;

  void cover() => state = true;
}

class _Enabled extends InputThresholdEnabledNotifier {
  @override
  Future<bool> build() async {
    InputGate.update(enabled: _startOn);
    return _startOn;
  }

  @override
  Future<void> setEnabled(bool enabled) async {
    InputGate.update(enabled: enabled);
    state = AsyncData(enabled);
  }
}

class _Db extends InputThresholdDbNotifier {
  @override
  Future<double> build() async => kInputThresholdDefaultDb;

  @override
  Future<void> setThreshold(double db, {bool persist = true}) async {
    InputGate.update(thresholdDb: db);
    state = AsyncData(db);
  }
}

class _Room extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => _inRoom
      ? VoiceChannelState(
          currentServerId: 's', currentChannelId: 'v', isMuted: _muted)
      : const VoiceChannelState();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  late List<String> events;
  late FakeMic mic;
  late List<(bool, double)> sent;
  var processorReads = 0;

  setUp(() {
    _startOn = false;
    _inRoom = false;
    _muted = false;
    InputThresholdRows.onPhone = () => false;
    events = [];
    mic = FakeMic(events, closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    sent = [];
    InputGate.debugReset();
    InputGate.setter = (on, db) async => sent.add((on, db));
    processorReads = 0;
    // A live processor's peak-hold moves every frame.
    InputThresholdRows.readCaptureLevel = () async {
      processorReads++;
      return {'inputDb': -30.0 - (processorReads % 2) * 0.01, 'gateOpen': true};
    };
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quietChannels) {
      messenger.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
  });
  tearDown(() {
    InputThresholdRows.onPhone = InputThresholdRows.debugOnPhoneDefault;
    micPcmBackendFactory = MicPcmBackend.forPlatform;
    InputGate.debugReset();
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quietChannels) {
      messenger.setMockMethodCallHandler(MethodChannel(name), null);
    }
  });

  // The mic's open and close hop between the fake clock and real futures
  // (the overlay mic's one-at-a-time queue), so a few real turns each.
  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 3; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)));
      await tester.pump();
    }
    await tester.pump(const Duration(milliseconds: 120));
  }

  Future<void> pump(WidgetTester tester, {Widget? child}) async {
    // Made inside the test's fake clock, so its one-at-a-time queue runs on it.
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    tester.view.physicalSize = const Size(900, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    // The page's dispose closes the meter through real futures, and its
    // release arms the resume timer; Flutter 3.50 checks for pending timers
    // after teardowns, so let that close finish on the fake clock first.
    addTearDown(() => settle(tester));
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        audioInputDeviceProvider.overrideWith(_NoInput.new),
        callProvider.overrideWith(_IdleCall.new),
        voiceChannelProvider.overrideWith(_Room.new),
        inputThresholdEnabledProvider.overrideWith(_Enabled.new),
        inputThresholdDbProvider.overrideWith(_Db.new),
        appLockedProvider.overrideWith(_Lock.new),
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: SingleChildScrollView(
              child: child ?? const AudioVideoSettingsView()),
        ),
      ),
    ));
    await settle(tester);
  }

  Finder toggle() => find.descendant(
      of: find.ancestor(
          of: find.text('Input threshold'),
          matching: find.byType(SettingsSwitchRow)),
      matching: find.byType(HollowToggle));

  HollowSlider thresholdSlider(WidgetTester tester) => tester
      .widgetList<HollowSlider>(find.byType(HollowSlider))
      .firstWhere((s) => s.meter != null);

  testWidgets('off by default: no line, no microphone, the gate stays off',
      (tester) async {
    await pump(tester);
    expect(find.text('Input threshold'), findsOneWidget);
    expect(find.text('Threshold'), findsNothing);
    expect(mic.opens, 0);
    expect(InputGate.enabled, isFalse);
    expect(sent.every((s) => !s.$1), isTrue,
        reason: 'nothing ever switched the gate on');
  });

  testWidgets('switched on, the line shows over the live level and the gate '
      'takes it', (tester) async {
    await pump(tester);
    await tester.tap(toggle());
    await settle(tester);

    expect(find.text('Threshold'), findsOneWidget);
    expect(find.text('-45 dB'), findsOneWidget);
    expect(sent.last, (true, -45.0));
    expect(mic.isOpen, isTrue, reason: 'the bar listens to the mic');

    // A chunk at about -30 dBFS fills the bar to (−30 − −70) / 60.
    mic.feed(1036);
    await settle(tester);
    expect(thresholdSlider(tester).meter!.value, closeTo(40 / 60, 0.03));

    await tester.tap(toggle());
    await settle(tester);
    expect(find.text('Threshold'), findsNothing);
    expect(mic.isOpen, isFalse, reason: 'switched off, the mic is let go');
    expect(sent.last.$1, isFalse);
  });

  testWidgets('leaving the page lets the microphone go', (tester) async {
    _startOn = true;
    await pump(tester);
    expect(mic.isOpen, isTrue);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
    expect(mic.isOpen, isFalse);
  });

  testWidgets('in a call the bar reads the call, never a second microphone',
      (tester) async {
    _startOn = true;
    _inRoom = true;
    await pump(tester);
    await tester.pump(const Duration(milliseconds: 200));
    await settle(tester);
    expect(mic.opens, 0);
    expect(processorReads, greaterThan(0));
    expect(thresholdSlider(tester).meter!.value, closeTo(40 / 60, 0.01));
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('the microphone test takes the mic from the bar', (tester) async {
    _startOn = true;
    await pump(
      tester,
      child: const Column(children: [InputThresholdRows(micBusy: true)]),
    );
    expect(mic.opens, 0);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('a page pushed over Settings lets the microphone go',
      (tester) async {
    _startOn = true;
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    final nav = GlobalKey<NavigatorState>();
    tester.view.physicalSize = const Size(900, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    // The page's dispose closes the meter through real futures, and its
    // release arms the resume timer; Flutter 3.50 checks for pending timers
    // after teardowns, so let that close finish on the fake clock first.
    addTearDown(() => settle(tester));
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        audioInputDeviceProvider.overrideWith(_NoInput.new),
        callProvider.overrideWith(_IdleCall.new),
        voiceChannelProvider.overrideWith(_Room.new),
        inputThresholdEnabledProvider.overrideWith(_Enabled.new),
        inputThresholdDbProvider.overrideWith(_Db.new),
      ]),
      child: MaterialApp(
        navigatorKey: nav,
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: SingleChildScrollView(
              child: Column(children: [InputThresholdRows()])),
        ),
      ),
    ));
    await settle(tester);
    expect(mic.isOpen, isTrue);
    // A chat opened on top (a notification tap): Settings is no longer seen.
    nav.currentState!.push(MaterialPageRoute<void>(
        builder: (_) => const Scaffold(body: Text('chat'))));
    await tester.pumpAndSettle();
    await settle(tester);
    expect(mic.isOpen, isFalse,
        reason: 'the bar keeps the microphone open under a covering page');
    // Back on Settings, the bar listens again.
    nav.currentState!.pop();
    await tester.pumpAndSettle();
    await settle(tester);
    expect(mic.isOpen, isTrue);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('the lock cover lets the microphone go', (tester) async {
    _startOn = true;
    await pump(tester);
    expect(mic.isOpen, isTrue);
    final container = ProviderScope.containerOf(
        tester.element(find.byType(InputThresholdRows)));
    (container.read(appLockedProvider.notifier) as _Lock).cover();
    await settle(tester);
    expect(mic.isOpen, isFalse, reason: 'the mic listens behind the lock');
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('built while the app is in the background, it opens nothing',
      (tester) async {
    _startOn = true;
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.paused);
    addTearDown(() => tester.binding
        .handleAppLifecycleStateChanged(AppLifecycleState.resumed));
    await pump(tester);
    expect(mic.opens, 0);
    tester.binding.handleAppLifecycleStateChanged(AppLifecycleState.resumed);
    await settle(tester);
    expect(mic.isOpen, isTrue);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('on a phone, outside a call the bar opens no microphone',
      (tester) async {
    InputThresholdRows.onPhone = () => true;
    _startOn = true;
    await pump(tester);
    expect(mic.opens, 0);
    expect(processorReads, 0);
    expect(find.text(InputThresholdRows.phoneIdleLine), findsOneWidget);
    expect(thresholdSlider(tester).meter!.value, 0);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('on a phone in a call the bar reads the call', (tester) async {
    InputThresholdRows.onPhone = () => true;
    _startOn = true;
    _inRoom = true;
    await pump(tester);
    await tester.pump(const Duration(milliseconds: 200));
    await settle(tester);
    expect(mic.opens, 0);
    expect(processorReads, greaterThan(0));
    expect(find.text(InputThresholdRows.phoneIdleLine), findsNothing);
    expect(thresholdSlider(tester).meter!.value, closeTo(40 / 60, 0.01));
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('a call reading that stops moving lets the bar fall',
      (tester) async {
    _startOn = true;
    _inRoom = true;
    // The capture stopped (a mute released the device): the processor's
    // last reading stays put.
    InputThresholdRows.readCaptureLevel = () async {
      processorReads++;
      return {'inputDb': -20.0, 'gateOpen': true};
    };
    await pump(tester);
    for (var i = 0; i < 40; i++) {
      await tester.pump(const Duration(milliseconds: 50));
      await tester.runAsync(() => Future<void>.delayed(Duration.zero));
    }
    expect(thresholdSlider(tester).meter!.value, lessThan(0.05),
        reason: 'the bar froze on a stale reading');
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('muted in a call, the bar is empty', (tester) async {
    _startOn = true;
    _inRoom = true;
    _muted = true;
    await pump(tester);
    await tester.pump(const Duration(milliseconds: 200));
    await settle(tester);
    expect(thresholdSlider(tester).meter!.value, 0);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });

  testWidgets('a call taking the mic waits until the bar has let it go',
      (tester) async {
    _startOn = true;
    await pump(tester);
    expect(mic.isOpen, isTrue);
    await tester.runAsync(
        () => overlayMic.yieldToCall(OverlayMicHold.dmCall));
    expect(mic.isOpen, isFalse,
        reason: 'the call opened its mic while the bar still held one');
    await settle(tester);
    expect(mic.isOpen, isFalse, reason: 'the bar reopened under the call');
    overlayMic.release(OverlayMicHold.dmCall);
    await settle(tester);
    expect(mic.isOpen, isTrue);
    await tester.pumpWidget(const SizedBox());
    await settle(tester);
  });
}
