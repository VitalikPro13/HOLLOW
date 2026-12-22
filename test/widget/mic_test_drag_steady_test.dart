// #203: with a microphone-test take held, dragging a voice slider re-renders
// the take, and that re-render must not change the page around it: the review
// panel keeps its shape (no row swapped for a spinner line, so nothing below it
// jumps under the pointer) and the threshold bar keeps its microphone, since an
// offline render holds no device.
import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/services/mic_level_capture.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/input_threshold_rows.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/voice_mic_test.dart';
import 'package:hollow/src/ui/settings/voice_processing_editor.dart';

import '../helpers/fake_mic.dart';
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

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  late Directory dir;
  late FakeMic mic;
  Completer<void>? gate;
  var renders = 0;

  setUp(() {
    api.saved
      ..clear()
      // Gain shows only with automatic level off.
      ..[kVoiceChainKey] = VoiceChainSettings.defaults
          .edit((s) => s.copyWith(leveler: s.leveler.copyWith(on: false)))
          .toJsonString();
    final base = Platform.environment['HOLLOW_TEST_TMP'];
    dir = (base == null ? Directory.systemTemp : Directory(base))
        .createTempSync('i203_mictest_');
    MicTestController.tempDir = () => dir.path;
    mic = FakeMic([], closeDelay: Duration.zero);
    micPcmBackendFactory = () => mic;
    gate = null;
    renders = 0;
    MicTestController.render = (inPath, outPath, s) async {
      renders++;
      final g = gate;
      if (g != null) await g.future; // a render that takes a moment
      File(outPath).writeAsBytesSync(File(inPath).readAsBytesSync());
      return true;
    };
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quiet) {
      m.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
  });
  tearDown(() {
    MicTestController.render = renderVoiceTake;
    micPcmBackendFactory = MicPcmBackend.forPlatform;
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quiet) {
      m.setMockMethodCallHandler(MethodChannel(name), null);
    }
    if (dir.existsSync()) dir.deleteSync(recursive: true);
  });

  Future<void> pumpPage(WidgetTester tester) async {
    debugOverlayMic = overlayMicOn(FakeMic([]), resumeDelay: Duration.zero);
    tester.view.physicalSize = const Size(1000, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(),
        callProvider.overrideWith(_IdleCall.new),
      ],
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const Scaffold(
          body: SingleChildScrollView(child: AudioVideoSettingsView()),
        ),
      ),
    ));
    await tester.pump();
    await tester.pump();
  }

  // The mic's open and close hop between the fake clock and real futures
  // (the overlay mic's one-at-a-time queue), so a few real turns each.
  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 4; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)));
      await tester.pump();
    }
  }

  /// Records a short take and waits for its first render.
  Future<void> recordTake(WidgetTester tester) async {
    await tester.tap(find.text('Test microphone'));
    await settle(tester);
    expect(find.text('Stop and review'), findsOneWidget);
    for (var i = 0; i < 20; i++) {
      mic.feed(8000);
    }
    await settle(tester);
    await tester.runAsync(() async {
      await tester.tap(find.text('Stop and review'));
      await Future<void>.delayed(const Duration(milliseconds: 100));
    });
    await settle(tester);
    expect(find.text('Play processed'), findsOneWidget);
    expect(renders, 1);
  }

  Finder gainSlider() => find.descendant(
      of: find
          .ancestor(of: find.text('Gain'), matching: find.byType(SettingsRow))
          .first,
      matching: find.byType(HollowSlider));

  bool thresholdMicBusy(WidgetTester tester) =>
      tester.widget<InputThresholdRows>(find.byType(InputThresholdRows)).micBusy;

  testWidgets('a held take re-renders under a gain drag without moving the page',
      (tester) async {
    await pumpPage(tester);
    await recordTake(tester);

    final slider = gainSlider();
    final sliderAt = tester.getTopLeft(slider);
    final thresholdAt = tester.getTopLeft(find.text('Input threshold'));
    expect(thresholdMicBusy(tester), isFalse);

    gate = Completer<void>();
    final drag = await tester.startGesture(tester.getCenter(slider));
    await drag.moveBy(const Offset(-40, 0));
    await tester.pump();
    // The person holds still mid-drag: the re-render starts.
    await tester.pump(const Duration(milliseconds: 450));
    await tester.pump();
    expect(renders, 2, reason: 'the held take is rendered again');

    expect(find.text('Applying voice processing'), findsNothing,
        reason: 'a re-render keeps the review panel in place');
    expect(find.text('Play processed'), findsOneWidget);
    expect(find.text('Re-record'), findsOneWidget);
    expect(tester.getTopLeft(slider), sliderAt,
        reason: 'the slider under the pointer must not move');
    expect(tester.getTopLeft(find.text('Input threshold')), thresholdAt);
    expect(thresholdMicBusy(tester), isFalse,
        reason: 'an offline render holds no microphone, so the bar keeps it');

    gate!.complete();
    await tester.pump();
    await tester.pump();
    expect(tester.getTopLeft(slider), sliderAt);

    await drag.moveBy(const Offset(-20, 0));
    await drag.up();
    await tester.pump(const Duration(milliseconds: 900));
    await tester.pump();
    expect(tester.getTopLeft(slider), sliderAt);
    expect(find.text('Play processed'), findsOneWidget);

    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('the previous take stays playable while a re-render runs',
      (tester) async {
    await pumpPage(tester);
    await recordTake(tester);

    gate = Completer<void>();
    final drag = await tester.startGesture(tester.getCenter(gainSlider()));
    await drag.moveBy(const Offset(-40, 0));
    await drag.up();
    await tester.pump(const Duration(milliseconds: 450));
    await tester.pump();
    expect(renders, 2);

    bool enabled(String label) => tester
        .widget<HollowButton>(find
            .ancestor(of: find.text(label), matching: find.byType(HollowButton))
            .first)
        .onPressed != null;
    for (final label in ['Play processed', 'Play raw', 'Re-record', 'Discard']) {
      expect(enabled(label), isTrue, reason: '$label keeps its look');
    }

    gate!.complete();
    await tester.pump();
    await tester.pump();
    expect(enabled('Play processed'), isTrue);
    final files = dir.listSync().map((f) => f.path).toList();
    expect(files, hasLength(2), reason: 'the raw take and the newest render');

    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });

  testWidgets('Customize: a stage slider drag keeps the take in place',
      (tester) async {
    final readLevel = VoiceProcessingEditor.readCaptureLevel;
    addTearDown(() => VoiceProcessingEditor.readCaptureLevel = readLevel);
    VoiceProcessingEditor.readCaptureLevel =
        () async => const {'levelDb': -100.0};
    await pumpPage(tester);
    await recordTake(tester);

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
    final dialog = find.byType(VoiceProcessingEditor);
    final panel = find.descendant(
        of: dialog, matching: find.text('Play processed'));
    expect(panel, findsOneWidget);

    final strength = find.descendant(
        of: find
            .ancestor(of: find.text('Strength'), matching: find.byType(SettingsRow))
            .first,
        matching: find.byType(HollowSlider));
    await tester.ensureVisible(strength);
    await tester.pumpAndSettle();
    final at = tester.getTopLeft(strength);

    gate = Completer<void>();
    final drag = await tester.startGesture(tester.getCenter(strength));
    await drag.moveBy(const Offset(-40, 0));
    await tester.pump(const Duration(milliseconds: 450));
    await tester.pump();
    expect(renders, 2);
    expect(find.text('Applying voice processing'), findsNothing);
    expect(panel, findsOneWidget);
    expect(tester.getTopLeft(strength), at);

    gate!.complete();
    await drag.up();
    await tester.pump(const Duration(milliseconds: 900));
    expect(tester.getTopLeft(strength), at);

    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 1));
  });
}
