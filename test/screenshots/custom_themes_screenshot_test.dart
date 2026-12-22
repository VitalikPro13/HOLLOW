import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/settings/themes/theme_code_dialogs.dart';

import '../helpers/custom_themes.dart';

/// Custom themes (#156) by eye: the Appearance tiles, the editor, sharing and
/// adding, on a computer and a phone. Output:
/// `$HOLLOW_SHOT_DIR/custom_themes/` (default `build/ui_screenshots`).
final _desktop = TargetPlatformVariant.only(TargetPlatform.macOS);
final _phone = TargetPlatformVariant.only(TargetPlatform.iOS);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/custom_themes';

  setUpAll(() async {
    final lucide = await rootBundle
        .load('packages/lucide_icons_flutter/assets/lucide.ttf');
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


  for (final (own, active) in [(0, ''), (1, 'b:plum'), (6, 'u:t1'), (12, '')]) {
    testWidgets('desktop: $own own themes', (tester) async {
      await pumpAppearance(tester,
          size: const Size(1280, 860), own: own, active: active, boundary: shotKey);
      await capture(tester, 'desktop_own_$own');
    }, variant: _desktop);
  }

  for (final width in [800.0, 2500.0]) {
    testWidgets('desktop: ${width.round()} wide', (tester) async {
      await pumpAppearance(tester,
          size: Size(width, 860), own: 6, active: 'b:sand', boundary: shotKey);
      await capture(tester, 'desktop_w${width.round()}');
    }, variant: _desktop);
  }

  for (final (name, size, active) in [
    ('dark', const Size(1280, 860), ''),
    ('sand', const Size(1280, 860), 'b:sand'),
    ('w800', const Size(800, 640), 'b:plum'),
  ]) {
    testWidgets('desktop: the editor, $name', (tester) async {
      await pumpAppearance(tester,
          size: size, own: 1, active: active, boundary: shotKey);
      await tester.tap(find.bySemanticsLabel('Options for Night train').first);
      await tester.pumpAndSettle();
      if (name == 'dark') await capture(tester, 'desktop_menu');
      await tester.tap(find.text('Edit'));
      await tester.pumpAndSettle();
      await capture(tester, 'desktop_editor_$name');
      if (name != 'dark') return;
      await tester.enterText(find.byType(HollowTextField).at(2), '#777777');
      await tester.pumpAndSettle();
      await capture(tester, 'desktop_editor_grey');
    }, variant: _desktop);
  }

  testWidgets('desktop: share and add', (tester) async {
    await pumpAppearance(tester,
        size: const Size(1280, 860), own: 1, boundary: shotKey);
    await tester.tap(find.bySemanticsLabel('Options for Night train').first);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Share'));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_share');
    await tester.tap(find.bySemanticsLabel('Close').last);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Add from a code'));
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_add_empty');
    final code = find
        .descendant(
            of: find.byType(AddThemeDialog),
            matching: find.byType(HollowTextField))
        .first;
    await tester.enterText(code, 'nope');
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_add_wrong');
    await tester.enterText(code, kTestThemeCodes[1]);
    await tester.pumpAndSettle();
    await capture(tester, 'desktop_add');
  }, variant: _desktop);

  for (final (size, scale) in [
    (const Size(375, 812), 1.0),
    (const Size(320, 568), 1.0),
    (const Size(375, 812), 2.0),
    (const Size(320, 568), 2.0),
  ]) {
    final name = 'phone_${size.width.round()}_x${scale.round()}';
    testWidgets(name, (tester) async {
      await pumpAppearance(tester,
          size: size, own: 6, phone: true, textScale: scale, active: 'u:t0', boundary: shotKey);
      await capture(tester, '${name}_page');
      await tester.scrollUntilVisible(find.text('New theme'), 200,
          scrollable: find.byType(Scrollable).last);
      await tester.pumpAndSettle();
      await capture(tester, '${name}_page_end');
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      await capture(tester, '${name}_editor');
      await tester.scrollUntilVisible(find.text('Background').last, 60,
          scrollable: find.byType(Scrollable).last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Background').last);
      await tester.pumpAndSettle();
      await capture(tester, '${name}_sheet');
    }, variant: _phone);
  }
}
