import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_place.dart'
    show settingsSearchHits;

import '../helpers/app_fonts.dart';
import '../helpers/test_app.dart';

/// Settings > Audio and video: "Camera resolution" and "Camera frame rate", on
/// every computer that has a camera and on every phone, each choice reachable.
void main() {
  final api = _Api();
  setUpAll(() async {
    RustLib.initMock(api: api);
    await loadAppFonts();
  });

  const camera = {
    'kind': 'videoinput',
    'deviceId': 'cam-1',
    'label': 'HD Webcam',
    'groupId': '',
  };
  List<Map<String, String>>? cameras;

  const channels = ['FlutterWebRTC.Method', 'FlutterWebRTC.Event', 'win32audio'];
  setUp(() {
    cameras = [camera];
    api
      ..rows.clear()
      ..open = true
      ..failing = false;
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in channels) {
      m.setMockMethodCallHandler(MethodChannel(name), (call) async {
        if (call.method != 'getSources') return null;
        if (cameras == null) throw PlatformException(code: 'no list');
        return {'sources': cameras};
      });
    }
  });
  tearDown(() {
    debugDefaultTargetPlatformOverride = null;
    debugAudioVideoOnPhone = null;
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in channels) {
      m.setMockMethodCallHandler(MethodChannel(name), null);
    }
  });

  const resolution = 'Camera resolution';
  const frameRate = 'Camera frame rate';

  List<Override> overrides() => [
        ...hollowTestOverrides(),
        callProvider.overrideWith(_IdleCall.new),
      ];

  Future<void> pump(WidgetTester tester,
      {required TargetPlatform on,
      Size? size,
      double textScale = 1,
      ProviderContainer? existing}) async {
    final phone = on == TargetPlatform.iOS || on == TargetPlatform.android;
    debugDefaultTargetPlatformOverride = on;
    debugAudioVideoOnPhone = phone;
    tester.view.physicalSize = size ?? const Size(1000, 2400);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final app = MaterialApp(
      theme: HollowThemeData.dark(),
      builder: (context, child) => MediaQuery(
        data: MediaQuery.of(context)
            .copyWith(textScaler: TextScaler.linear(textScale)),
        child: child!,
      ),
      home: Scaffold(
        body: SettingsDensity(
          touch: phone,
          child: const SettingsScrollView(
            padding: EdgeInsets.all(HollowSpacing.lg),
            page: AudioVideoSettingsView(),
          ),
        ),
      ),
    );
    await tester.pumpWidget(existing != null
        ? UncontrolledProviderScope(container: existing, child: app)
        : ProviderScope(overrides: overrides(), child: app));
    await tester.pumpAndSettle();
  }

  Finder rowOf(String title) =>
      find.ancestor(of: find.text(title), matching: find.byType(SettingsRow));
  Finder chip(String title, String label) => find.descendant(
      of: rowOf(title), matching: find.widgetWithText(HollowChip, label));
  String chosen(WidgetTester tester, String title) => tester
      .widgetList<HollowChip>(find.descendant(
          of: rowOf(title), matching: find.byType(HollowChip)))
      .where((c) => c.selected)
      .map((c) => c.label)
      .join(',');

  // The binding checks the platform override before tearDown runs.
  void done() => debugDefaultTargetPlatformOverride = null;

  for (final (on, label) in [
    (TargetPlatform.macOS, '1080p'),
    (TargetPlatform.iOS, '720p'),
    (TargetPlatform.android, '720p'),
  ]) {
    testWidgets('${on.name} shows both rows, $label at 30 fps until chosen',
        (tester) async {
      await pump(tester, on: on);
      expect(chosen(tester, resolution), label);
      expect(chosen(tester, frameRate), '30 fps');
      for (final r in CameraResolution.values) {
        await tester.ensureVisible(chip(resolution, r.label));
        await tester.tap(chip(resolution, r.label));
        await tester.pumpAndSettle();
        expect(api.rows[kCameraResolutionKey], r.key);
        expect(chosen(tester, resolution), r.label);
      }
      for (final f in CameraFrameRate.values.reversed) {
        await tester.ensureVisible(chip(frameRate, f.label));
        await tester.tap(chip(frameRate, f.label));
        await tester.pumpAndSettle();
        expect(api.rows[kCameraFrameRateKey], f.key);
        expect(chosen(tester, frameRate), f.label);
      }
      done();
    });
  }

  for (final width in [390.0, 320.0]) {
    for (final scale in [1.0, 1.5, 2.0]) {
      testWidgets(
          'every choice can be reached and read on a phone $width wide, text '
          'at $scale', (tester) async {
        await pump(tester,
            on: TargetPlatform.iOS,
            size: Size(width, 700),
            textScale: scale);
        for (final (title, labels) in [
          (resolution, [for (final r in CameraResolution.values) r.label]),
          (frameRate, [for (final f in CameraFrameRate.values) f.label]),
        ]) {
          for (final label in labels) {
            final c = chip(title, label);
            await tester.ensureVisible(c);
            await tester.pumpAndSettle();
            final box = tester.getRect(c);
            expect(box.left, greaterThanOrEqualTo(0));
            expect(box.right, lessThanOrEqualTo(width));
            final text = tester.renderObject<RenderParagraph>(find.descendant(
                of: c, matching: find.byType(RichText)));
            expect(text.didExceedMaxLines, isFalse,
                reason: '"$label" is cut off');
            await tester.tap(c);
            await tester.pumpAndSettle();
            expect(chosen(tester, title), label);
          }
        }
        done();
      });
    }
  }

  testWidgets('a computer without a camera has nothing to choose',
      (tester) async {
    cameras = [];
    await pump(tester, on: TargetPlatform.macOS);
    expect(find.text('No camera found'), findsOneWidget);
    expect(find.text(resolution), findsNothing);
    expect(find.text(frameRate), findsNothing);
    done();
  });

  testWidgets('a camera plugged in shows them after a fresh look',
      (tester) async {
    cameras = [];
    await pump(tester, on: TargetPlatform.macOS);
    cameras = [camera];
    await tester.tap(find.bySemanticsLabel('Look for devices again').first);
    await tester.pumpAndSettle();
    expect(find.text(resolution), findsOneWidget);
    expect(find.text(frameRate), findsOneWidget);
    done();
  });

  testWidgets('a camera list that failed is not a computer without one',
      (tester) async {
    cameras = null;
    await pump(tester, on: TargetPlatform.macOS);
    expect(find.text(resolution), findsOneWidget);
    expect(find.text(frameRate), findsOneWidget);
    done();
  });

  testWidgets('a save that fails is said, and the old choice stays',
      (tester) async {
    await pump(tester, on: TargetPlatform.macOS);
    api.failing = true;
    await tester.tap(chip(resolution, '480p'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    expect(find.text("Couldn't save that setting. Try again."), findsOneWidget);
    expect(chosen(tester, resolution), '1080p');
    await tester.pumpAndSettle(const Duration(seconds: 6));
    done();
  });

  testWidgets('a read made before the store opened shows the stored choice, '
      'not the default', (tester) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    api
      ..open = false
      ..rows[kCameraResolutionKey] = '1080'
      ..rows[kCameraFrameRateKey] = '60';
    final early = ProviderContainer(overrides: overrides());
    addTearDown(early.dispose);
    await tester.runAsync(() async {
      for (final f in [
        early.read(cameraResolutionProvider.future),
        early.read(cameraFrameRateProvider.future),
      ]) {
        await f.then<void>((_) {}, onError: (_) {});
      }
    });
    expect(early.read(cameraResolutionProvider).hasError, isTrue);
    api.open = true;
    await pump(tester, on: TargetPlatform.iOS, existing: early);
    expect(chosen(tester, resolution), '1080p');
    expect(chosen(tester, frameRate), '60 fps');
    done();
  });

  testWidgets('the "i" says what a room and a smaller camera get',
      (tester) async {
    await pump(tester, on: TargetPlatform.macOS);
    await tester.tap(find.bySemanticsLabel('About $resolution'));
    await tester.pumpAndSettle();
    expect(find.textContaining('four or more'), findsOneWidget);
    expect(find.textContaining('nearest'), findsOneWidget);
    done();
  });

  test('search finds both rows by what people type', () {
    for (final (query, label) in [
      ('resolution', resolution),
      ('1080p', resolution),
      ('webcam', resolution),
      ('hd', resolution),
      ('fps', frameRate),
      ('60', frameRate),
      ('smooth', frameRate),
    ]) {
      expect(
          settingsSearchHits(query, AgeGateMode.desktop).map((e) => e.label),
          contains(label),
          reason: query);
    }
  });

  testWidgets('Linux says a bigger mode waits for the next call, in a call',
      (tester) async {
    Future<void> open(TargetPlatform on, CallStatus status) async {
      final c = ProviderContainer(overrides: [
        ...hollowTestOverrides(),
        callProvider.overrideWith(() => _CallAt(status)),
      ]);
      addTearDown(c.dispose);
      await pump(tester, on: on, existing: c);
    }

    Finder says(String title) => find.descendant(
        of: rowOf(title), matching: find.textContaining('waits for your next call'));

    await open(TargetPlatform.linux, CallStatus.active);
    expect(says(resolution), findsOneWidget);
    expect(says(frameRate), findsOneWidget);
    await tester.pumpWidget(const SizedBox());
    await open(TargetPlatform.linux, CallStatus.idle);
    expect(says(resolution), findsNothing);
    await tester.pumpWidget(const SizedBox());
    await open(TargetPlatform.windows, CallStatus.active);
    expect(says(resolution), findsNothing);
    done();
  });
}

class _CallAt extends CallNotifier {
  _CallAt(this._status);
  final CallStatus _status;

  @override
  CallState build() => CallState(status: _status, peerId: 'p', callId: 'c');
}

class _IdleCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

class _Api implements RustLibApi {
  final rows = <String, String>{};
  bool open = true;
  bool failing = false;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (!open) throw 'Message store is not open';
    return rows[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (failing) throw StateError('no');
    rows[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
