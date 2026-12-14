// Chain v2 settings UI: the simple Voice rows, Advanced > Voice processing,
// and the Customize dialog (desktop) or page (phone) with presets, Reset and
// the live readouts the capture processor reports.
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/voice/voice_live_stats.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/voice_processing_editor.dart';

import '../helpers/test_app.dart';

const _quiet = ['FlutterWebRTC.Method', 'FlutterWebRTC.Event', 'win32audio'];

class _Api implements RustLibApi {
  final saved = <String, String>{};

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      saved[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    saved[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _IdleCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

class _InCall extends CallNotifier {
  @override
  CallState build() => const CallState(status: CallStatus.active);
}

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  var frames = 0;
  Map<String, dynamic>? voice;

  setUp(() {
    api.saved.clear();
    frames = 0;
    voice = null;
    VoiceProcessingEditor.readCaptureLevel = () async {
      final v = voice;
      if (v == null) return const {'levelDb': -100.0};
      frames += 100;
      return {
        'levelDb': -30.0,
        'voice': {...v, 'frames': frames},
      };
    };
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quiet) {
      m.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
  });
  tearDown(() {
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quiet) {
      m.setMockMethodCallHandler(MethodChannel(name), null);
    }
  });

  VoiceChainSettings stored() =>
      VoiceChainSettings.fromJsonString(api.saved[kVoiceChainKey]);

  late ProviderContainer container;
  VoiceChainSettings current() =>
      container.read(voiceChainSettingsProvider).valueOrNull!;

  Future<void> pump(
    WidgetTester tester, {
    Size size = const Size(1000, 2400),
    bool touch = false,
    bool inCall = false,
    double textScale = 1.0,
    Widget? home,
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(),
        callProvider.overrideWith(inCall ? _InCall.new : _IdleCall.new),
      ],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        builder: (context, child) => MediaQuery(
          data: MediaQuery.of(context)
              .copyWith(textScaler: TextScaler.linear(textScale)),
          child: child!,
        ),
        home: Scaffold(
          body: Consumer(builder: (context, ref, _) {
            container = ProviderScope.containerOf(context);
            return SettingsDensity(
              touch: touch,
              child: home ??
                  const SingleChildScrollView(child: AudioVideoSettingsView()),
            );
          }),
        ),
      ),
    ));
    await tester.pump();
    await tester.pump();
  }

  Finder toggleOf(String title) => find.descendant(
      of: find.ancestor(of: find.text(title), matching: find.byType(SettingsSwitchRow)).first,
      matching: find.byType(HollowToggle));

  Future<void> openCustomize(WidgetTester tester) async {
    final advanced = find.bySemanticsLabel('Show advanced settings');
    if (advanced.evaluate().isNotEmpty) {
      await tester.ensureVisible(advanced);
      await tester.pump();
      await tester.tap(advanced);
      await tester.pump();
    }
    await tester.ensureVisible(find.text('Customize'));
    await tester.tap(find.text('Customize'));
    await tester.pumpAndSettle();
  }

  group('simple view', () {
    testWidgets('shows the three switches, Gain only without automatic level',
        (tester) async {
      await pump(tester);
      for (final t in ['Noise suppression', 'Voice enhancement', 'Automatic level']) {
        expect(find.text(t), findsOneWidget, reason: t);
        expect(tester.widget<HollowToggle>(toggleOf(t)).value, isTrue);
      }
      expect(find.text('Gain'), findsNothing);
      // The pre-v2 rows are gone.
      expect(find.text('Enhancement strength'), findsNothing);
      expect(find.text('Noise suppression engine'), findsNothing);

      await tester.tap(toggleOf('Automatic level'));
      await tester.pump();
      expect(find.text('Gain'), findsOneWidget);
      expect(stored().leveler.on, isFalse);
      expect(api.saved.keys.where((k) => k != kVoiceChainKey), isEmpty,
          reason: 'old keys are never written');
    });

    testWidgets('voice enhancement switches the EQ and both compressors',
        (tester) async {
      await pump(tester);
      await tester.tap(toggleOf('Voice enhancement'));
      await tester.pump();
      final s = stored();
      expect(s.eq.on || s.deess.on || s.upward.on || s.comp.on, isFalse);
      expect(s.ns.on && s.leveler.on && s.limiter.on, isTrue);
      expect(s.preset, VoicePreset.custom);
      await tester.tap(toggleOf('Voice enhancement'));
      await tester.pump();
      expect(stored().preset, VoicePreset.defaults);
    });

    testWidgets('Advanced names the preset and opens Customize',
        (tester) async {
      await pump(tester);
      await tester.tap(find.bySemanticsLabel('Show advanced settings'));
      await tester.pump();
      expect(find.text('Using the Default preset'), findsOneWidget);
      await openCustomize(tester);
      expect(find.byType(HollowDialog), findsOneWidget);
      expect(find.byType(VoiceProcessingEditor), findsOneWidget);
    });

    testWidgets('a custom setup opens Advanced by itself', (tester) async {
      api.saved[kVoiceChainKey] = VoiceChainSettings.broadcast.toJsonString();
      await pump(tester);
      await tester.pump();
      expect(find.text('Using the Broadcast preset'), findsOneWidget);
    });
  });

  group('Customize', () {
    testWidgets('desktop: a preset applies, an edit makes it Custom, Reset',
        (tester) async {
      await pump(tester);
      await openCustomize(tester);

      await tester.tap(find.widgetWithText(HollowChip, 'Broadcast'));
      await tester.pump();
      expect(current().preset, VoicePreset.broadcast);
      expect(stored(), current());
      expect(
          find.text(
              'Firmer compression and a gentle EQ for an even, radio-style voice.'),
          findsOneWidget);

      // Any edit: the Custom chip appears selected.
      final hpf = find.widgetWithText(HollowChip, '120 Hz');
      await tester.ensureVisible(hpf);
      await tester.tap(hpf);
      await tester.pump();
      expect(current().preset, VoicePreset.custom);
      expect(current().hpf.hz, 120);
      final custom =
          tester.widget<HollowChip>(find.widgetWithText(HollowChip, 'Custom'));
      expect(custom.selected, isTrue);

      await tester.tap(find.text('Reset'));
      await tester.pump();
      expect(current(), VoiceChainSettings.defaults);
      expect(find.widgetWithText(HollowChip, 'Custom'), findsNothing);

      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
      expect(find.byType(HollowDialog), findsNothing);
    });

    testWidgets('desktop: the dialog lays out at 800 px and text scale 1.5',
        (tester) async {
      // Broadcast runs every stage, so every section lays out.
      api.saved[kVoiceChainKey] = VoiceChainSettings.broadcast.toJsonString();
      await pump(tester, size: const Size(800, 700), textScale: 1.5);
      await openCustomize(tester);
      for (final t in [
        'Keep laughter',
        'Cutoff',
        'Curve',
        'Amount',
        'Max boost',
        'Knee',
        'Ceiling',
      ]) {
        await tester.ensureVisible(find.text(t).last);
        await tester.pump();
      }
      expect(tester.takeException(), isNull);
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
    });

    testWidgets('Reset is on exactly when the stages differ from Default',
        (tester) async {
      api.saved[kVoiceChainKey] = VoiceChainSettings.defaults
          .edit((s) => s.copyWith(gainDb: 6, leveler: s.leveler.copyWith(on: false)))
          .toJsonString();
      await pump(tester);
      await openCustomize(tester);
      HollowButton reset() => tester.widget<HollowButton>(
          find.ancestor(of: find.text('Reset'), matching: find.byType(HollowButton)));
      expect(reset().onPressed, isNotNull, reason: 'automatic level is off');
      await tester.tap(find.text('Reset'));
      await tester.pump();
      expect(reset().onPressed, isNull);
      expect(current().gainDb, 6, reason: 'Reset keeps the mic gain');
      // Default with only the gain moved: nothing to reset.
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
    });

    testWidgets('a slider applies while it moves and saves on release',
        (tester) async {
      await pump(tester);
      await openCustomize(tester);
      final strength = find.descendant(
          of: find.ancestor(of: find.text('Strength'), matching: find.byType(SettingsRow)).first,
          matching: find.byType(HollowSlider));
      await tester.ensureVisible(strength);
      final gesture = await tester.startGesture(tester.getCenter(strength));
      await gesture.moveBy(const Offset(-60, 0));
      await tester.pump();
      expect(current().ns.strength, lessThan(1.0));
      expect(stored().ns.strength, 1.0, reason: 'nothing saved mid-drag');
      await gesture.up();
      await tester.pump();
      expect(stored().ns.strength, current().ns.strength);
      expect(current().preset, VoicePreset.custom);
    });

    testWidgets('Keep laughter is off by default and sets the loud keep',
        (tester) async {
      await pump(tester);
      await openCustomize(tester);
      final keep = toggleOf('Keep laughter');
      await tester.ensureVisible(keep);
      expect(tester.widget<HollowToggle>(keep).value, isFalse);
      await tester.tap(keep);
      await tester.pump();
      expect(stored().ns.keepLoud, kKeepLaughterAmount);
      expect(current().preset, VoicePreset.custom);
      expect(tester.widget<HollowToggle>(toggleOf('Keep laughter')).value,
          isTrue);
      await tester.tap(toggleOf('Keep laughter'));
      await tester.pump();
      expect(stored().ns.keepLoud, 0);
      expect(current().preset, VoicePreset.defaults);
    });

    testWidgets('a stage switched off hides its settings', (tester) async {
      await pump(tester);
      await openCustomize(tester);
      expect(find.text('Ceiling'), findsOneWidget);
      final limiter = toggleOf('Limiter');
      await tester.ensureVisible(limiter);
      await tester.tap(limiter);
      await tester.pump();
      expect(find.text('Ceiling'), findsNothing);
      expect(stored().limiter.on, isFalse);
    });

    testWidgets('EQ: a curve applies its bands and a band can go',
        (tester) async {
      await pump(tester);
      await openCustomize(tester);
      final eq = toggleOf('EQ');
      await tester.ensureVisible(eq);
      await tester.tap(eq);
      await tester.pump();
      expect(current().eq.curve, EqCurve.gentle, reason: 'EQ starts Gentle');
      final warm = find.widgetWithText(HollowChip, 'Warm');
      await tester.ensureVisible(warm);
      await tester.tap(warm);
      await tester.pump();
      expect(current().eq.curve, EqCurve.warm);
      final show = find.descendant(
          of: find.ancestor(of: find.text('Bands'), matching: find.byType(SettingsExpandRow)),
          matching: find.text('Show'));
      await tester.ensureVisible(show);
      await tester.tap(show);
      await tester.pump();
      await tester.ensureVisible(find.bySemanticsLabel('Remove band 1'));
      await tester.tap(find.bySemanticsLabel('Remove band 1'));
      await tester.pump();
      expect(current().eq.bands.length, kWarmEqBands.length - 1);
      expect(current().eq.curve, EqCurve.custom);
    });

    testWidgets('phone: a page with Reset in its bar, no overflow at 320 px',
        (tester) async {
      for (final (width, scale) in [(375.0, 1.0), (320.0, 1.0), (375.0, 2.0)]) {
        api.saved.clear();
        await pump(tester,
            size: Size(width, 800),
            touch: true,
            textScale: scale,
            home: Builder(
              builder: (context) => Center(
                child: TextButton(
                  onPressed: () => openVoiceProcessing(context),
                  child: const Text('open'),
                ),
              ),
            ));
        await tester.tap(find.text('open'));
        await tester.pumpAndSettle();
        expect(find.byType(MobileSettingsSubPage), findsOneWidget);
        expect(find.byType(HollowDialog), findsNothing);
        expect(find.text('Live'), findsNothing,
            reason: 'nothing live on a phone outside a call');
        // Scroll the whole page: every row lays out at this width.
        await tester.drag(find.byType(SingleChildScrollView).last,
            const Offset(0, -4000));
        await tester.pump();
        expect(tester.takeException(), isNull,
            reason: 'width $width at text scale $scale');

        await tester.drag(find.byType(SingleChildScrollView).last,
            const Offset(0, 8000));
        await tester.pump();
        await tester.tap(find.widgetWithText(HollowChip, 'Natural'));
        await tester.pump();
        expect(current().preset, VoicePreset.natural);
        await tester.tap(find.text('Reset'));
        await tester.pump();
        expect(current().preset, VoicePreset.defaults);
        await tester.pumpWidget(const SizedBox());
      }
    });
  });

  group('live readouts', () {
    testWidgets('show the engine and stage readouts while the chain runs',
        (tester) async {
      voice = {
        'engine': 'dpdfnet',
        'fallback': 'none',
        'nsMs': 0.83,
        'inputDb': -24.0,
        'outputDb': -18.0,
        'levelerDb': 3.0,
        'compGrDb': 2.0,
        // upwardDb, limiterGrDb, deessGrDb missing: nothing shows for them.
      };
      await pump(tester, inCall: true);
      await openCustomize(tester);
      await tester.pump(VoiceProcessingEditor.pollInterval * 2);
      await tester.pump();
      expect(find.text('Running DPDFNet (0.8 ms per frame)'), findsOneWidget);
      expect(find.text('Input'), findsOneWidget);
      expect(find.text('Output'), findsOneWidget);
      expect(find.text('+3.0 dB'), findsOneWidget, reason: 'leveler boost');
      expect(find.text('-2.0 dB'), findsOneWidget, reason: 'compressor cut');
      expect(find.text('Silent'), findsNothing);

      // The chain stops: the readouts go.
      voice = null;
      await tester.pump(VoiceProcessingEditor.pollInterval * 2);
      await tester.pump();
      expect(find.textContaining('Running'), findsNothing);
      expect(find.text('+3.0 dB'), findsNothing);
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
    });

    testWidgets('a frame count that stops moving shows no readouts',
        (tester) async {
      VoiceProcessingEditor.readCaptureLevel = () async => {
            'voice': {'engine': 'dpdfnet', 'nsMs': 0.8, 'inputDb': -20.0, 'frames': 500},
          };
      await pump(tester, inCall: true);
      await openCustomize(tester);
      await tester.pump(VoiceProcessingEditor.pollInterval * 3);
      await tester.pump();
      expect(find.textContaining('Running'), findsNothing,
          reason: 'a stale map from a stopped chain is not live');
      expect(find.text('Input'), findsNothing);
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
    });

    testWidgets('outside a call the desktop offers the microphone test',
        (tester) async {
      await pump(tester);
      await openCustomize(tester);
      final dialog = find.byType(HollowDialog);
      expect(find.descendant(of: dialog, matching: find.text('Test microphone')),
          findsOneWidget);
      expect(find.text("Stage readouts show while you're in a call."),
          findsOneWidget);
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
    });
  });

  group('engine line', () {
    VoiceLiveStats st(String engine, [String fallback = 'none', double? ms]) =>
        VoiceLiveStats(engine: engine, fallback: fallback, nsMs: ms);
    test('names the engine and its time', () {
      expect(engineStatusLine(true, st('rnnoise', 'none', 0.12)),
          'Running RNNoise (0.1 ms per frame)');
      expect(engineStatusLine(true, st('dpdfnet')), 'Running DPDFNet');
    });
    test('says why it fell back, in plain words', () {
      expect(engineStatusLine(true, st('rnnoise', 'narrowband')),
          contains('narrowband audio'));
      expect(engineStatusLine(true, st('rnnoise', 'slow')),
          "Using RNNoise because this device can't keep up with DPDFNet.");
      expect(engineStatusLine(true, st('rnnoise', 'few_cores')),
          'Using RNNoise because this device has few processor cores.');
      expect(engineStatusLine(true, st('rnnoise', 'error')),
          contains('stopped with an error'));
      expect(engineStatusLine(true, st('off', 'error')),
          contains("couldn't start"));
    });
    test('never gives a timing or mic reason against a choice by name', () {
      for (final why in ['slow', 'narrowband', 'few_cores']) {
        final line = engineStatusLine(true, st('rnnoise', why, 0.3),
            chosen: NsEngine.dpdfnet);
        expect(line, 'Running RNNoise (0.3 ms per frame)', reason: why);
      }
      expect(
          engineStatusLine(true, st('rnnoise', 'error'),
              chosen: NsEngine.dpdfnet),
          'Using RNNoise because DPDFNet stopped with an error.');
      expect(
          engineStatusLine(true, st('dpdfnet', 'none', 2.4),
              chosen: NsEngine.dpdfnet),
          'Running DPDFNet (2.4 ms per frame)');
      expect(
          engineStatusLine(true, st('rnnoise', 'slow'),
              chosen: NsEngine.rnnoise),
          'Running RNNoise');
      expect(
          engineStatusLine(true, st('rnnoise', 'error', 0.3),
              chosen: NsEngine.rnnoise),
          'Running RNNoise (0.3 ms per frame)',
          reason: 'a stale DPDFNet error under RNNoise by name');
    });
    test('DPDFNet by name on a device too slow for it says so', () {
      const slow = "This device can't keep up with DPDFNet, so others may hear "
          'your voice break up. Automatic would switch to RNNoise.';
      expect(
          engineStatusLine(true, st('dpdfnet', 'slow', 9.1),
              chosen: NsEngine.dpdfnet),
          slow);
      expect(engineStatusLine(true, st('dpdfnet', 'slow', 9.1)),
          'Running DPDFNet (9.1 ms per frame)',
          reason: 'a stale readout under Automatic');
    });
    test('nothing while off, or for an engine it does not know', () {
      expect(engineStatusLine(false, st('dpdfnet')), isNull);
      expect(engineStatusLine(true, st('krisp')), isNull);
      expect(engineStatusLine(true, const VoiceLiveStats()), isNull);
    });
    test('a voice map with wrong types reads as missing fields', () {
      final s = VoiceLiveStats.fromCaptureLevel({
        'voice': {'engine': 3, 'nsMs': 'fast', 'frames': 12.0, 'inputDb': double.nan},
      })!;
      expect(s.engine, isNull);
      expect(s.nsMs, isNull);
      expect(s.inputDb, isNull);
      expect(s.frames, 12);
      expect(VoiceLiveStats.fromCaptureLevel({'levelDb': -3}), isNull);
    });
  });

  group('EQ curve', () {
    test('flat is 0 dB everywhere, a peak reaches its gain', () {
      for (final hz in [20.0, 1000.0, 15000.0]) {
        expect(eqResponseDb(const [], hz), 0);
      }
      const peak = EqBand(kind: EqKind.peak, hz: 1000, gainDb: 6, q: 1);
      expect(eqResponseDb(const [peak], 1000), closeTo(6, 0.01));
      expect(eqResponseDb(const [peak], 20), closeTo(0, 0.1));
    });
    test('shelves lift their own end', () {
      const low = EqBand(kind: EqKind.lowShelf, hz: 110, gainDb: 6, q: 0.7071);
      const high = EqBand(kind: EqKind.highShelf, hz: 8000, gainDb: -4, q: 0.7071);
      expect(eqResponseDb(const [low], 20), closeTo(6, 0.3));
      expect(eqResponseDb(const [low], 5000), closeTo(0, 0.1));
      expect(eqResponseDb(const [high], 20000), closeTo(-4, 0.5));
      expect(eqResponseDb(const [high], 100), closeTo(0, 0.1));
    });
  });

  test('the stored value is plain JSON with the seam keys', () {
    final m = jsonDecode(VoiceChainSettings.defaults.toJsonString()) as Map;
    expect(m.keys, containsAll(['v', 'preset', 'ns', 'hpf', 'eq', 'limiter']));
  });
}
