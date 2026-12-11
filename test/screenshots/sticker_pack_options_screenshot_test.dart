import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/gif_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/gifs.dart' as gifs_api;
import 'package:hollow/src/rust/api/stickers.dart' as stickers_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/gif_picker.dart';
import 'package:hollow/src/ui/chat/sticker_picker.dart';
import 'package:hollow/src/ui/components/hollow_icon_button.dart';

/// The picker list rows (#192): the sticker picker's Mine tab on "All packs"
/// and on a pack (its "Pack options" button opened), and the GIF picker's
/// Favourites list row, on a desktop panel and phone-wide ones, dark and light.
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

class _EmptyCatalog extends GifCatalog {
  @override
  gifs_api.GifPage? peek(String query, int page, String rating) => null;

  @override
  Future<gifs_api.GifPage> page(String query, int page, String rating) async =>
      gifs_api.GifPage(
          items: const [], page: page, hasNext: false, backoffUntil: 0);

  @override
  Future<List<String>> categories() async => const [];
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

  Future<void> capture(WidgetTester tester, String name) async {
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
  }

  Widget frame(
      {required double width, required bool dark, required Widget child}) {
    return RepaintBoundary(
      key: shotKey,
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: dark ? HollowThemeData.dark() : HollowThemeData.light(),
        home: Scaffold(
          body: Align(
            alignment: Alignment.topLeft,
            child: SizedBox(width: width, height: 520, child: child),
          ),
        ),
      ),
    );
  }

  /// [pack] null stays on "All packs"; a pack opens its options menu too.
  Future<void> shootStickers(WidgetTester tester,
      {required double width,
      required bool dark,
      required String name,
      String? pack}) async {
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
      child: frame(
        width: width,
        dark: dark,
        child: StickerPickerBody(
            key: UniqueKey(), onSelect: (_) {}, onSharePack: (_, _) async {}),
      ),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Mine'));
    await tester.pumpAndSettle();
    if (pack != null) {
      await tester.tap(find.text('All packs'));
      await tester.pumpAndSettle();
      await tester.tap(find.text(pack).last);
      await tester.pumpAndSettle();
      final button = find.byWidgetPredicate(
          (w) => w is HollowIconButton && w.label == 'Pack options');
      if (button.evaluate().isNotEmpty) {
        await tester.tap(button);
        await tester.pumpAndSettle();
      }
    }
    await capture(tester, name);
    // Close any menu so no overlay outlives the shot.
    await tester.tapAt(const Offset(2, 510));
    await tester.pumpAndSettle();
  }

  /// The Favourites tab, on "All lists" or on one list.
  Future<void> shootGifs(WidgetTester tester,
      {required double width,
      required bool dark,
      required String name,
      required bool onList}) async {
    tester.view.physicalSize = Size(width, 520);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);

    final container = ProviderContainer(overrides: [
      gifCatalogProvider.overrideWithValue(_EmptyCatalog()),
      gifAutoplayProvider.overrideWith(_Autoplay.new),
    ]);
    addTearDown(container.dispose);
    container.read(gifLibraryProvider.notifier).createCollection('Reactions');

    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: frame(
        width: width,
        dark: dark,
        child: GifPickerBody(key: UniqueKey(), onSelect: (_) {}),
      ),
    ));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Favourites'));
    await tester.pumpAndSettle();
    if (onList) {
      await tester.tap(find.text('All lists'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Reactions').last);
      await tester.pumpAndSettle();
    }
    await capture(tester, name);
  }

  testWidgets('picker list rows, desktop', (tester) async {
    await shootStickers(tester,
        width: 360, dark: true, name: 'desktop_dark', pack: 'autumn');
    await shootStickers(tester,
        width: 360, dark: false, name: 'desktop_light', pack: 'autumn');
    await shootStickers(tester, width: 360, dark: true, name: 'desktop_all');
    await shootGifs(tester,
        width: 360, dark: true, name: 'desktop_gif_all', onList: false);
    await shootGifs(tester,
        width: 360, dark: true, name: 'desktop_gif_list', onList: true);
  }, variant: _desktop);

  testWidgets('picker list rows, phone', (tester) async {
    await shootStickers(tester,
        width: 390, dark: true, name: 'phone_dark', pack: 'autumn');
    await shootStickers(tester,
        width: 390, dark: false, name: 'phone_light', pack: 'autumn');
    await shootStickers(tester, width: 390, dark: false, name: 'phone_all');
    await shootStickers(tester,
        width: 320, dark: true, name: 'phone_320_dark', pack: 'autumn');
    await shootGifs(tester,
        width: 390, dark: false, name: 'phone_gif_list', onList: true);
  }, variant: _phone);
}
