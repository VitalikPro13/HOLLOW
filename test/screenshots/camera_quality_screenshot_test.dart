import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/audio_route_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/app_fonts.dart';
import '../helpers/test_app.dart';

/// The camera choices in Settings > Audio and video: a computer at 1200 px and
/// a phone at 390 and 320, dark and light, large text, the "i" open.
///
/// Output: $HOLLOW_SHOT_DIR/camera_quality, else
/// build/ui_screenshots/camera_quality.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/camera_quality';
  final api = _Api();
  var cameras = <Map<String, String>>[];

  setUpAll(() async {
    RustLib.initMock(api: api);
    await loadAppFonts();
  });

  setUp(() {
    api.rows.clear();
    cameras = [
      {
        'kind': 'videoinput',
        'deviceId': 'cam-1',
        'label': 'Logitech BRIO',
        'groupId': '',
      }
    ];
    final m = TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    for (final name in ['FlutterWebRTC.Method', 'FlutterWebRTC.Event', 'win32audio']) {
      m.setMockMethodCallHandler(MethodChannel(name),
          (call) async => call.method == 'getSources' ? {'sources': cameras} : null);
    }
  });
  tearDown(() => debugAudioVideoOnPhone = null);

  Future<void> shoot(
    WidgetTester tester,
    String name, {
    required Size size,
    required bool phone,
    bool light = false,
    double textScale = 1,
    String? info,
  }) async {
    debugDefaultTargetPlatformOverride =
        phone ? TargetPlatform.iOS : TargetPlatform.macOS;
    debugAudioVideoOnPhone = phone;
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: [
        ...hollowTestOverrides(),
        callProvider.overrideWith(_IdleCall.new),
        hasEarpieceProvider.overrideWith((_) async => phone),
      ],
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(textScale)),
            child: child!,
          ),
          home: Scaffold(
            body: SettingsDensity(
              touch: phone,
              child: Align(
                alignment: Alignment.topCenter,
                child: ConstrainedBox(
                  constraints: const BoxConstraints(maxWidth: 720),
                  child: SettingsScrollView(
                    padding: EdgeInsets.all(
                        phone ? HollowSpacing.lg : HollowSpacing.xl),
                    page: const AudioVideoSettingsView(),
                  ),
                ),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();
    final rows = find.byType(CameraQualityRows);
    if (rows.evaluate().isNotEmpty) {
      await Scrollable.ensureVisible(rows.evaluate().single, alignment: 0.5);
      await tester.pumpAndSettle();
    } else {
      await tester.ensureVisible(find.text('Call quality'));
      await tester.pumpAndSettle();
    }
    if (info != null) {
      await tester.tap(find.bySemanticsLabel('About $info'));
      await tester.pumpAndSettle();
    }
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: phone ? 2 : 1);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      final file = File('$outDir/$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data!.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
    debugDefaultTargetPlatformOverride = null;
  }

  const computer = Size(1200, 800);
  const phone = Size(390, 760);
  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';
    testWidgets('computer 1200 $theme', (tester) async {
      await shoot(tester, 'computer_1200_$theme',
          size: computer, phone: false, light: light);
    });
    testWidgets('phone 390 $theme', (tester) async {
      await shoot(tester, 'phone_390_$theme',
          size: phone, phone: true, light: light);
    });
    testWidgets('computer info $theme', (tester) async {
      await shoot(tester, 'computer_1200_info_$theme',
          size: computer, phone: false, light: light, info: 'Camera resolution');
    });
    testWidgets('phone info $theme', (tester) async {
      await shoot(tester, 'phone_390_info_$theme',
          size: phone, phone: true, light: light, info: 'Camera frame rate');
    });
  }
  testWidgets('phone 320, 1080p at 60, text at 2', (tester) async {
    api.rows
      ..['camera_resolution'] = '1080'
      ..['camera_frame_rate'] = '60';
    await shoot(tester, 'phone_320_text2_dark',
        size: const Size(320, 760), phone: true, textScale: 2);
  });
  testWidgets('computer without a camera', (tester) async {
    cameras = [];
    await shoot(tester, 'computer_1200_no_camera_dark',
        size: computer, phone: false);
  });
}

class _IdleCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

class _Api implements RustLibApi {
  final rows = <String, String>{};

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      rows[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    rows[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
