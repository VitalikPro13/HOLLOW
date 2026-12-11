import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/stickers.dart' as stickers_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';

/// The sticker picker's Mine tab with a pack shown (#192): its Save and Share
/// sit behind a visible "Pack options" button, opened here, on a desktop panel
/// and a phone-wide one, dark and light.
///
/// Output: $HOLLOW_SHOT_DIR/sticker_pack_options, else
/// build/ui_screenshots/sticker_pack_options. $HOLLOW_SHOT_TAG names the run
/// (before / after), so a build without the button can be shot the same way.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

class _Autoplay extends GifAutoplayNotifier {
  @override
  bool build() => false;
}

stickers_api.PersonalSticker _mine(int i, {String pack = ''}) =>
    stickers_api.PersonalSticker(
      pack: pack,
      hash: i.toRadixString(16) * 64,
      name: 'sticker $i',
      animated: false,
      w: 200,
      h: 200,
      source: 'upload',
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}sticker_pack_options';
  final tag = Platform.environment['HOLLOW_SHOT_TAG'] ?? 'after';

  setUpAll(() async {
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final onest = FontLoader('Onest');
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.startsWith('Onest') || !name.endsWith('.ttf')) continue;
      onest.addFont(
          Future.value(ByteData.view(File(face.path).readAsBytesSync().buffer)));
    }
    await onest.load();
  });

  Future<void> shoot(WidgetTester tester,
      {required double width, required bool dark, required String name}) async {
    tester.view.physicalSize = Size(width, 520);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(ProviderScope(
      overrides: [
        emoteBytesProvider.overrideWith((ref, hash) async => Uint8List(0)),
        personalStickersProvider.overrideWith((ref) async => [
              for (var i = 1; i <= 7; i++) _mine(i, pack: 'autumn'),
              _mine(9),
            ]),
        gifAutoplayProvider.overrideWith(_Autoplay.new),
      ],
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: dark ? HollowThemeData.dark() : HollowThemeData.light(),
          home: Scaffold(
            body: Align(
              alignment: Alignment.topLeft,
              child: SizedBox(
                width: width,
                height: 520,
                child: StickerPickerBody(
                    key: UniqueKey(),
                    onSelect: (_) {},
                    onSharePack: (_, _) async {}),
              ),
            ),
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Mine'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('All packs'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('autumn').last);
    await tester.pumpAndSettle();
    final button = find.byWidgetPredicate(
        (w) => w is HollowIconButton && w.label == 'Pack options');
    if (button.evaluate().isNotEmpty) {
      await tester.tap(button);
      await tester.pumpAndSettle();
    }

    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      try {
        final image = await boundary.toImage();
        final data = await image.toByteData(format: ui.ImageByteFormat.png);
        image.dispose();
        if (data == null) return;
        final file = File('$outDir$sep${name}_$tag.png');
        file.parent.createSync(recursive: true);
        file.writeAsBytesSync(data.buffer.asUint8List());
        debugPrint('[screenshot] wrote ${file.path}');
      } catch (e) {
        debugPrint('[screenshot] skipped: $e');
      }
    });
    // Close the menu so no overlay outlives the shot.
    await tester.tapAt(const Offset(2, 510));
    await tester.pumpAndSettle();
  }

  testWidgets('pack options, desktop', (tester) async {
    await shoot(tester, width: 360, dark: true, name: 'desktop_dark');
    await shoot(tester, width: 360, dark: false, name: 'desktop_light');
  }, variant: _desktop);

  testWidgets('pack options, phone', (tester) async {
    await shoot(tester, width: 390, dark: true, name: 'phone_dark');
    await shoot(tester, width: 320, dark: true, name: 'phone_320_dark');
  }, variant: _phone);
}
