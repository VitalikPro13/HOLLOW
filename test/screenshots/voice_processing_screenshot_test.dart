import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/voice_processing_editor.dart';

import '../helpers/test_app.dart';

/// Renders of the chain v2 voice settings: Settings > Audio (simple view and
/// Advanced), the Customize dialog on desktop (idle, live in a call, EQ bands,
/// light) and the phone page at 375 and 320 px.
///
/// Output: $HOLLOW_SHOT_DIR/voice_processing, else
/// build/ui_screenshots/voice_processing.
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

const _quiet = ['FlutterWebRTC.Method', 'FlutterWebRTC.Event', 'win32audio'];

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/voice_processing';
  final api = _Api();

  setUpAll(() async {
    RustLib.initMock(api: api);
    final lucide = await rootBundle.load(
      'packages/lucide_icons_flutter/assets/lucide.ttf',
    );
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      final bytes = File(face.path).readAsBytesSync();
      families.putIfAbsent(family, () => []).add(ByteData.view(bytes.buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  var frames = 0;
  setUp(() {
    api.saved.clear();
    frames = 0;
    VoiceProcessingEditor.readCaptureLevel = () async => const {};
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in _quiet) {
      m.setMockMethodCallHandler(MethodChannel(name), (_) async => null);
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir/$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
  }

  Future<void> pump(
    WidgetTester tester, {
    required Size size,
    required Widget body,
    bool touch = false,
    bool light = false,
    bool inCall = false,
  }) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(),
        callProvider.overrideWith(inCall ? _InCall.new : _IdleCall.new),
      ],
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: Scaffold(
            body: SettingsDensity(touch: touch, child: body),
          ),
        ),
      ),
    ));
    await tester.pump();
    await tester.pump();
    await tester.pumpAndSettle();
  }

  Widget page() => const SettingsScrollView(
        padding: EdgeInsets.all(HollowSpacing.xl),
        page: AudioVideoSettingsView(),
      );

  Future<void> openAdvanced(WidgetTester tester) async {
    final f = find.bySemanticsLabel('Show advanced settings');
    // A preset other than Default shows Advanced already.
    if (f.evaluate().isEmpty) return;
    await tester.ensureVisible(f);
    await tester.tap(f);
    await tester.pumpAndSettle();
  }

  testWidgets('desktop audio page', (tester) async {
    await pump(tester, size: const Size(1000, 1900), body: page());
    await openAdvanced(tester);
    await tester.drag(find.byType(SingleChildScrollView).first, const Offset(0, 4000));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_audio_page');
  });

  testWidgets('desktop audio page, manual level, custom', (tester) async {
    api.saved[kVoiceChainKey] = VoiceChainSettings.defaults
        .edit((s) => s.copyWith(
            gainDb: 4.5, leveler: s.leveler.copyWith(on: false)))
        .toJsonString();
    await pump(tester, size: const Size(1000, 1900), body: page());
    await capture(tester, 'desktop_audio_page_manual_gain');
  });

  Future<void> customize(WidgetTester tester) async {
    await openAdvanced(tester);
    await tester.ensureVisible(find.text('Customize'));
    await tester.tap(find.text('Customize'));
    await tester.pumpAndSettle();
  }

  testWidgets('desktop customize dialog', (tester) async {
    await pump(tester, size: const Size(1280, 900), body: page());
    await customize(tester);
    await capture(tester, 'desktop_customize_top');
    await tester.ensureVisible(find.text('Max boost'));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_customize_middle');
    await tester.ensureVisible(find.text('Ceiling'));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_customize_end');
  });

  testWidgets('desktop customize, EQ bands open', (tester) async {
    // Default runs no EQ; Broadcast does.
    api.saved[kVoiceChainKey] = VoiceChainSettings.broadcast.toJsonString();
    await pump(tester, size: const Size(1280, 900), body: page());
    await customize(tester);
    final show = find.descendant(
        of: find.ancestor(
            of: find.text('Bands'), matching: find.byType(SettingsExpandRow)),
        matching: find.text('Show'));
    await tester.ensureVisible(show);
    await tester.tap(show);
    await tester.pumpAndSettle();
    await tester.ensureVisible(find.text('Band 1'));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_customize_eq_bands');
  });

  testWidgets('desktop customize, live in a call', (tester) async {
    VoiceProcessingEditor.readCaptureLevel = () async {
      frames += 100;
      return {
        'voice': {
          'engine': 'dpdfnet',
          'fallback': 'none',
          'nsMs': 0.81,
          'inputDb': -27.0,
          'outputDb': -19.0,
          'levelerDb': 2.5,
          'upwardDb': 1.8,
          'compGrDb': 1.2,
          'limiterGrDb': 0.0,
          'deessGrDb': 0.6,
          'frames': frames,
        },
      };
    };
    await pump(tester, size: const Size(1280, 900), body: page(), inCall: true);
    await customize(tester);
    await tester.pump(VoiceProcessingEditor.pollInterval * 3);
    await tester.pump();
    await capture(tester, 'desktop_customize_live');
    await tester.ensureVisible(find.text('Knee'));
    await tester.pump();
    await capture(tester, 'desktop_customize_live_stages');
    await tester.tap(find.text('Done'));
    await tester.pumpAndSettle();
  });

  testWidgets('desktop customize, narrowband fallback, light', (tester) async {
    VoiceProcessingEditor.readCaptureLevel = () async {
      frames += 100;
      return {
        'voice': {
          'engine': 'rnnoise',
          'fallback': 'narrowband',
          'nsMs': 0.1,
          'inputDb': -30.0,
          'outputDb': -20.0,
          'frames': frames,
        },
      };
    };
    await pump(tester,
        size: const Size(1280, 900), body: page(), inCall: true, light: true);
    await customize(tester);
    await tester.pump(VoiceProcessingEditor.pollInterval * 3);
    await tester.pump();
    await capture(tester, 'desktop_customize_fallback_light');
    await tester.tap(find.text('Done'));
    await tester.pumpAndSettle();
  });

  for (final size in const [Size(375, 812), Size(320, 640)]) {
    final w = size.width.round();
    testWidgets('phone customize page $w', (tester) async {
      api.saved[kVoiceChainKey] =
          VoiceChainSettings.broadcast.toJsonString();
      await pump(
        tester,
        size: size,
        touch: true,
        body: Builder(
          builder: (context) => Center(
            child: TextButton(
              onPressed: () => openVoiceProcessing(context),
              child: const Text('open'),
            ),
          ),
        ),
      );
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
      await capture(tester, 'phone_${w}_top');
      await tester.ensureVisible(find.text('Curve'));
      await tester.pumpAndSettle();
      await capture(tester, 'phone_${w}_eq');
      await tester.ensureVisible(find.text('Ratio').first);
      await tester.pumpAndSettle();
      await capture(tester, 'phone_${w}_middle');
    });
  }
}
