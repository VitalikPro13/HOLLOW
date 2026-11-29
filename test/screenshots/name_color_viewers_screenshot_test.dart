import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/theme/hollow_typography.dart';
import 'package:hollow/src/ui/components/name_text.dart';

/// Screenshot sheet for #168: the reporters' picks (a red, red, orange
/// gradient and two oranges) as three viewers with different accents see
/// them. "Before" re-creates the removed turn of a pick in the viewer's accent
/// band; "After" is what every viewer draws now.
///
/// Output dir: $HOLLOW_SHOT_DIR, falling back to build/ui_screenshots.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const shotKey = Key('screenshot-boundary');
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${Platform.pathSeparator}build'
          '${Platform.pathSeparator}ui_screenshots';

  setUpAll(() async {
    final onest = FontLoader('Onest');
    for (final w in [400, 500, 600]) {
      onest.addFont(rootBundle.load('assets/fonts/Onest-$w.ttf'));
    }
    await onest.load();
  });

  const red = Color(0xffe02424); // design-ignore: the reporter's pick
  const orange = Color(0xffff8c1a); // design-ignore: the reporters' pick
  final people = [
    ('RongYao', nameColorField([red, red, orange])),
    ('Nhox', nameColorField([orange])),
    ('LikoSWF', nameColorField([orange])),
  ];

  /// The 0.14.3 turn: a stop within 35 degrees of the viewer's accent moved
  /// to the band's nearest edge.
  NamePaint before(HollowTheme t, String field, {required bool self}) {
    final now = namePaintFor('x', t, field: field);
    if (self) return now;
    final a = HSLColor.fromColor(t.accent).hue;
    return NamePaint([
      for (final c in now.stops)
        () {
          final hsl = HSLColor.fromColor(c);
          final gap = (hsl.hue - a + 540) % 360 - 180;
          if (gap.abs() >= 35) return c;
          return hsl.withHue((a + (gap < 0 ? -35 : 35) + 360) % 360).toColor();
        }(),
    ]);
  }

  Widget sheet(String viewer, double hue) {
    final t = HollowTheme.darkWithHue(hue);
    final style = HollowTypography.subheading;
    Widget cell(String name, NamePaint paint) => SizedBox(
          width: 170,
          child: NameText(name, paint: paint, style: style, maxLines: 1),
        );
    return Container(
      color: t.background,
      padding: const EdgeInsets.all(HollowSpacing.lg),
      child: Column(
        crossAxisAlignment: CrossAxisAlignment.start,
        mainAxisSize: MainAxisSize.min,
        children: [
          Text('$viewer sees, accent hue ${hue.round()}',
              style: HollowTypography.label.copyWith(color: t.accentText)),
          const SizedBox(height: HollowSpacing.sm),
          Row(children: [
            for (final h in ['Before', 'After'])
              SizedBox(
                width: 170,
                child: Text(h,
                    style: HollowTypography.caption
                        .copyWith(color: t.textTertiary)),
              ),
          ]),
          for (final (name, field) in people)
            Row(children: [
              cell(name, before(t, field, self: name == viewer)),
              cell(name, namePaintFor(name, t, field: field)),
            ]),
        ],
      ),
    );
  }

  testWidgets('the reporters\' name colours as three viewers see them',
      (tester) async {
    tester.view.physicalSize = const Size(2400, 560);
    tester.view.devicePixelRatio = 2.0;
    addTearDown(tester.view.reset);

    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: Material(
          type: MaterialType.transparency,
          child: Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              sheet('RongYao', 0),
              sheet('Nhox', 28),
              sheet('LikoSWF', 32),
            ],
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();

    final boundary = tester.renderObject<RenderRepaintBoundary>(
        find.byKey(shotKey));
    final image = await tester.runAsync(() async {
      final img = await boundary.toImage(pixelRatio: 2.0);
      return img.toByteData(format: ui.ImageByteFormat.png);
    });
    Directory(outDir).createSync(recursive: true);
    File('$outDir${Platform.pathSeparator}name_color_viewers_168.png')
        .writeAsBytesSync(image!.buffer.asUint8List());
  });
}
