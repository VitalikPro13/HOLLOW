import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/storage_section.dart';
import 'package:hollow/src/ui/settings/storage_settings_cards.dart';

import '../helpers/test_app.dart';

/// S10 renders: Settings > Files & storage with the server media limit row, its
/// menu and the Storage Manager's budget lines, and the evicted file cards.
///
/// Output: $HOLLOW_SHOT_DIR/s10_media_budget, else build/ui_screenshots/s10_media_budget.
class _Api implements RustLibApi {
  @override
  Future<storage_api.MediaBudget> crateApiStorageMediaBudget() async =>
      storage_api.MediaBudget(limitMb: BigInt.from(25600), isDefault: true);

  @override
  Future<storage_api.StorageBreakdown> crateApiStorageGetStorageBreakdown() async => _usage;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async => null;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

const _gb = 1024 * 1024 * 1024;
BigInt _b(double gb) => BigInt.from((gb * _gb).round());

final _usage = storage_api.StorageBreakdown(
  totalDbBytes: _b(0.4),
  totalDiskBytes: _b(15.5),
  vaultCacheBytes: _b(1.2),
  vaultShardBytes: _b(2.1),
  assetBlobBytes: _b(0.3),
  assetBlobCount: 812,
  serverMessageCount: 48210,
  contexts: const [],
  partialBytes: BigInt.zero,
  partialCount: 0,
  serverMediaBytes: _b(12.4),
  keptMediaBytes: _b(3.1),
  mediaLimitMb: BigInt.from(25600),
);

FileAttachment _file({required bool image}) => FileAttachment(
      fileId: image ? 'img-1' : 'doc-1',
      fileName: image ? 'harbour.jpg' : 'site-plan-v3.pdf',
      fileExt: image ? 'jpg' : 'pdf',
      mimeType: image ? 'image/jpeg' : 'application/pdf',
      sizeBytes: image ? 3400000 : 4400000,
      isImage: image,
      width: image ? 1600 : null,
      height: image ? 1000 : null,
      totalChunks: 0,
      evictedAt: 1764000000000,
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}s10_media_budget';

  setUpAll(() async {
    RustLib.initMock(api: _Api());
    final lucide = await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')..addFont(Future.value(lucide))).load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest') ? 'Onest' : name.startsWith('GeistMono') ? 'GeistMono' : null;
      if (family == null) continue;
      families.putIfAbsent(family, () => []).add(ByteData.view(File(face.path).readAsBytesSync().buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary = tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
  }

  Future<void> pump(WidgetTester tester, Widget body, {required Size size, bool light = false, bool touch = false}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(const SizedBox());
    await tester.pumpWidget(
      RepaintBoundary(
        key: shotKey,
        child: ProviderScope(
          overrides: hollowTestOverrides(),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
            home: Scaffold(body: SettingsDensity(touch: touch, child: body)),
          ),
        ),
      ),
    );
    for (var i = 0; i < 4; i++) {
      await tester.runAsync(() => Future<void>.delayed(const Duration(milliseconds: 80)));
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  Widget settings() => const SettingsScrollView(
        padding: EdgeInsets.all(HollowSpacing.lg),
        page: Column(
          crossAxisAlignment: CrossAxisAlignment.stretch,
          children: [StorageBreakdownView(), StorageDownloadsSection(), StorageAdvancedSettings()],
        ),
      );

  Widget cards() => Padding(
        padding: const EdgeInsets.all(HollowSpacing.lg),
        child: Column(
          crossAxisAlignment: CrossAxisAlignment.start,
          children: [
            FileAttachmentWidget(attachment: _file(image: false)),
            const SizedBox(height: HollowSpacing.lg),
            FileAttachmentWidget(attachment: _file(image: true)),
          ],
        ),
      );

  for (final (name, size, light, touch) in [
    ('desktop_1280_dark', const Size(1280, 1000), false, false),
    ('desktop_800_light', const Size(800, 1000), true, false),
    ('phone_375_dark', const Size(375, 1300), false, true),
    ('phone_320_light', const Size(320, 1400), true, true),
  ]) {
    testWidgets('settings $name', (tester) async {
      await pump(tester, settings(), size: size, light: light, touch: touch);
      await capture(tester, 'settings_$name');
      await tester.tap(find.text('25 GB').last);
      for (var i = 0; i < 4; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
      await capture(tester, 'settings_menu_$name');
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 2));
    });

    testWidgets('evicted cards $name', (tester) async {
      await pump(tester, cards(), size: Size(size.width, 700), light: light, touch: touch);
      await capture(tester, 'cards_$name');
      await tester.pumpWidget(const SizedBox());
    });
  }
}
