import 'dart:ui' as ui;

import 'package:flutter/painting.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/theme/contrast.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/call/call_theme.dart';
import 'package:hollow/src/ui/settings/name_color_editor.dart';

List<Color> _surfaces(HollowTheme t) =>
    [t.background, t.surface, t.elevated, t.overlay, t.hover];

/// Where a name sits, which is what a CHOSEN colour is judged on (#140,
/// Vitalik Nov 22): chrome, canvas, raised cards; not menus or their hover.
List<Color> _nameSurfaces(HollowTheme t) =>
    [t.background, t.surface, t.elevated];

double _hueGap(double a, double b) {
  final d = (a - b).abs() % 360;
  return d > 180 ? 360 - d : d;
}

/// The name's gradient as drawn: one row of [width] pixels through its shader.
Future<List<Color>> _render(NamePaint p, {int width = 240}) async {
  final rect = Rect.fromLTWH(0, 0, width.toDouble(), 1);
  final recorder = ui.PictureRecorder();
  Canvas(recorder).drawRect(rect, Paint()..shader = p.shader(rect));
  final image = await recorder.endRecording().toImage(width, 1);
  final bytes = (await image.toByteData(format: ui.ImageByteFormat.rawRgba))!;
  return [
    for (var x = 0; x < width; x++)
      Color.fromARGB(255, bytes.getUint8(x * 4), bytes.getUint8(x * 4 + 1),
          bytes.getUint8(x * 4 + 2)), // design-ignore: a rendered test pixel
  ];
}

void main() {
  final ids = List.generate(200, (i) => '12D3KooWpeer${i * 7919}');

  test('the hash is fixed, so a name keeps its colour across platforms', () {
    expect(stableHash(''), 0x811c9dc5);
    expect(stableHash('a'), 0xe40c292c);
    expect(stableHash('foobar'), 0xbf9cf968);
  });

  for (final hue in [null, 0.0, 90.0, 173.0, 260.0, 330.0]) {
    for (final dark in [true, false]) {
      final t = hue == null
          ? (dark ? HollowTheme.dark() : HollowTheme.light())
          : (dark
              ? HollowTheme.darkWithHue(hue)
              : HollowTheme.lightWithHue(hue));
      final label = '${dark ? 'dark' : 'light'}, accent hue ${hue ?? 'default'}';
      final accentHue = HSLColor.fromColor(t.accent).hue;

      test('names clear contrast on every surface ($label)', () {
        final min = dark ? 7.0 : 5.0;
        for (final id in ids) {
          final c = nameColorFor(id, t);
          for (final bg in _surfaces(t)) {
            expect(Contrast.ratio(c, bg), greaterThanOrEqualTo(min - 0.01),
                reason: '$id on $bg');
          }
        }
      });

      test('no name lands in the accent band ($label)', () {
        for (final id in ids) {
          final h = HSLColor.fromColor(nameColorFor(id, t)).hue;
          expect(_hueGap(h, accentHue), greaterThanOrEqualTo(kNameAccentBand - 1),
              reason: id);
        }
      });
    }
  }

  test('names spread across the spectrum', () {
    final t = HollowTheme.dark();
    final buckets = <int>{};
    for (final id in ids) {
      buckets.add(HSLColor.fromColor(nameColorFor(id, t)).hue ~/ 30);
    }
    expect(buckets.length, greaterThanOrEqualTo(9));
  });

  // -- #140: a person's own name colour ------------------------------------

  group('chosen name colours', () {
    test('the field reads only the version 1 grammar', () {
      expect(nameColorStops('1:ff8800'), [const Color(0xffff8800)]); // design-ignore: test fixture colour
      expect(nameColorStops('1:ff8800,00aaff,7755ff')?.length, 3);
      for (final bad in [
        '', '1:', '1:FF8800', '1:ff880', '1:ff8800,', '2:anything', 'ff8800',
        '1:ff8800,00aaff,7755ff,000000', '1: ff8800',
      ]) {
        expect(nameColorStops(bad), isNull, reason: bad);
      }
      final stops = [
        const Color(0xff123456), // design-ignore: test fixture colour
        const Color(0x80abcdef), // design-ignore: test fixture colour, alpha dropped
      ];
      expect(nameColorField(stops), '1:123456,abcdef');
      expect(nameColorStops(nameColorField(stops))?.first,
          const Color(0xff123456)); // design-ignore: test fixture colour
    });

    test('no field is the hashed colour', () {
      final t = HollowTheme.dark();
      expect(namePaintFor('12D3KooWx', t).stops, [nameColorFor('12D3KooWx', t)]);
      expect(namePaintFor('12D3KooWx', t, field: '2:later').stops,
          [nameColorFor('12D3KooWx', t)]);
      expect(chosenNamePaint(t, ''), isNull);
    });

    // #140, Rong-Yao: a picked #C92222 showed as #F49D9D (pink) on dark; he
    // wants his true colour (Vitalik, Nov 22).
    test('the reporter\'s red is drawn exactly as picked on both themes', () {
      const red = Color(0xffc92222); // design-ignore: the reporter's pick
      final field = nameColorField([red]);
      for (final t in [HollowTheme.dark(), HollowTheme.light()]) {
        expect(namePaintFor('x', t, field: field).color, red);
        expect(namePaintFor('x', t, field: field).color, red);
        expect(callRingColor(t, isSelf: true, master: 'x', field: field), red,
            reason: 'his speaking ring and share border');
        expect(callRingColor(t, isSelf: false, master: 'x', field: field), red);
        expect(chosenNameShifts(t, field), [0]);
      }
      // The preset red of 0.14.1 he picked first turned exactly that pink.
      final preset = nameColorField([const Color(0xffe83030)]); // design-ignore: the 0.14.1 preset red
      final presetDark = namePaintFor('x', HollowTheme.dark(), field: preset).color;
      expect(presetDark, isNot(const Color(0xfff49d9d))); // design-ignore: the reported pink
      expect(HSLColor.fromColor(presetDark).lightness, lessThan(0.7));
    });

    test('a chosen colour is judged on where names sit, not on menus', () {
      for (final t in [HollowTheme.dark(), HollowTheme.light()]) {
        expect(chosenNameSurfaces(t), unorderedEquals(_nameSurfaces(t)));
      }
      // #C92222 reads at 3:1 on the dark canvas, chrome and cards, not on the
      // lighter menu and hover surfaces; it stays exact anyway.
      const red = Color(0xffc92222); // design-ignore: the reporter's pick
      final dark = HollowTheme.dark();
      expect(Contrast.ratio(red, dark.hover), lessThan(kChosenNameContrast));
      expect(
          _nameSurfaces(dark)
              .every((bg) => Contrast.ratio(red, bg) >= kChosenNameContrast),
          isTrue);
    });

    // A selected row lays the accent-muted fill under the name. Lifting every
    // chosen colour for that fill would turn a red pink everywhere, so only
    // the selected row lifts it, and only as far as that fill needs.
    test('a picked red is lifted on a selected row only', () {
      const red = Color(0xffc92222); // design-ignore: the reporter's pick
      for (final t in [HollowTheme.dark(), HollowTheme.light()]) {
        final plain = namePaintFor('x', t, field: nameColorField([red]));
        final selected = namePaintOnSelected(plain, t);
        final worst = selectedNameSurfaces(t)
            .map((bg) => Contrast.ratio(selected.color, bg))
            .reduce((a, b) => a < b ? a : b);
        final plainWorst = selectedNameSurfaces(t)
            .map((bg) => Contrast.ratio(plain.color, bg))
            .reduce((a, b) => a < b ? a : b);
        if (plainWorst >= kChosenNameContrast) {
          expect(selected.color, plain.color,
              reason: 'a red that reads on the fill is not moved');
        } else {
          expect(worst,
              inInclusiveRange(kChosenNameContrast, kChosenNameContrast + 0.1));
        }
        final hsl = HSLColor.fromColor(selected.color);
        expect(_hueGap(hsl.hue, 0), lessThan(1));
        expect((hsl.saturation - HSLColor.fromColor(red).saturation).abs(),
            lessThan(0.02));
      }
      // Off the selected row the red keeps the plain floor's tone: the lift
      // never reaches the chat.
      final dark = HollowTheme.dark();
      final chat = namePaintFor('x', dark, field: nameColorField([red])).color;
      expect(HSLColor.fromColor(chat).lightness, lessThan(0.67));
    });

    // Reviewer case (UI review, Nov 20): every hue the editor offers, on the
    // selected fill over each surface.
    for (final (label, t) in [
      ('dark', HollowTheme.dark()),
      ('light', HollowTheme.light()),
      ('dark, accent 0', HollowTheme.darkWithHue(0)),
      ('light, accent 200', HollowTheme.lightWithHue(200)),
    ]) {
      test('a chosen name on a selected row clears 4.5:1 on the fill ($label)',
          () {
        for (var h = 0.0; h < 360; h += 5) {
          final shown = namePaintOnSelected(
              namePaintFor('x', t, field: nameColorField([nameColorFromHue(h)])),
              t);
          for (final stop in shown.stops) {
            for (final bg in selectedNameSurfaces(t)) {
              expect(Contrast.ratio(stop, bg),
                  greaterThanOrEqualTo(kChosenNameContrast - 0.01),
                  reason: 'hue $h: $stop on $bg');
            }
          }
        }
      });
    }

    test('each preset swatch still looks like itself on both themes', () {
      for (final t in [HollowTheme.dark(), HollowTheme.light()]) {
        final shown = <HSLColor>[];
        for (final h in kNameColorPresetHues) {
          final pick = nameColorFromHue(h);
          final c = HSLColor.fromColor(
              namePaintFor('x', t, field: nameColorField([pick]))
                  .color);
          expect(_hueGap(c.hue, h), lessThan(2), reason: 'hue $h');
          expect(c.saturation, greaterThanOrEqualTo(0.85), reason: 'hue $h');
          // Neither washed out to a pastel nor sunk to a near-black.
          expect(c.lightness, inInclusiveRange(0.22, 0.75), reason: 'hue $h');
          shown.add(c);
        }
        // Ten swatches, ten different hues as drawn.
        for (var i = 0; i < shown.length; i++) {
          for (var j = i + 1; j < shown.length; j++) {
            expect(_hueGap(shown[i].hue, shown[j].hue), greaterThan(15));
          }
        }
      }
    });

    final hues = [for (var h = 0.0; h < 360; h += 15) h];
    for (final dark in [true, false]) {
      for (final accent in [null, 0.0, 200.0]) {
        final t = accent == null
            ? (dark ? HollowTheme.dark() : HollowTheme.light())
            : (dark
                ? HollowTheme.darkWithHue(accent)
                : HollowTheme.lightWithHue(accent));
        final label = '${dark ? 'dark' : 'light'}, accent ${accent ?? 'default'}';

        test('every chosen stop clears the name floor ($label)', () {
          const min = kChosenNameContrast;
          final picks = [
            for (final h in hues) HSLColor.fromAHSL(1, h, 0.8, 0.55).toColor(),
            const Color(0xff000000), // design-ignore: worst-case pick
            const Color(0xffffffff), // design-ignore: worst-case pick
            const Color(0xff0000ff), // design-ignore: worst-case pick
            const Color(0xffffff00), // design-ignore: worst-case pick
          ];
          for (var i = 0; i + 2 < picks.length; i += 3) {
            final paint = namePaintFor('x', t,
                field: nameColorField(picks.sublist(i, i + 3)));
            expect(paint.stops, hasLength(3));
            for (final stop in paint.stops) {
              for (final bg in _nameSurfaces(t)) {
                expect(Contrast.ratio(stop, bg),
                    greaterThanOrEqualTo(min - 0.01),
                    reason: '$stop on $bg');
              }
            }
          }
        });

        test('a chosen colour keeps its hue ($label)', () {
          for (final h in hues) {
            final pick = HSLColor.fromAHSL(1, h, 0.8, 0.55).toColor();
            final shown = namePaintFor('x', t,
                    field: nameColorField([pick]))
                .color;
            final shownHsl = HSLColor.fromColor(shown);
            // Near white or black the hue is barely defined; skip those.
            if (shownHsl.lightness > 0.95 || shownHsl.lightness < 0.05) continue;
            expect(_hueGap(shownHsl.hue, h), lessThan(3), reason: 'hue $h');
          }
        });
      }
    }

    // #168: three people with orange-ish accents each saw the others' orange
    // turned to yellow or red, because a pick near the VIEWER's accent was
    // turned away from it. A chosen colour is the same for everyone.
    test('a chosen colour is the same for every viewer, whatever their accent',
        () {
      const orange = Color(0xffff8c1a); // design-ignore: the reporters' orange
      const red = Color(0xffe02424); // design-ignore: the reporter's red
      for (final field in [
        nameColorField([orange]),
        nameColorField([red, red, orange]),
      ]) {
        for (final theme in [HollowTheme.darkWithHue, HollowTheme.lightWithHue]) {
          final seen = {
            for (final h in [0.0, 15.0, 28.0, 40.0, 168.0])
              namePaintFor('x', theme(h), field: field).stops.join(),
          };
          expect(seen, hasLength(1), reason: 'every accent draws $field alike');
        }
      }
    });

    test('a gradient is drawn through its stops as picked, end to end',
        () async {
      const red = Color(0xffe02424); // design-ignore: the reporter's red
      const orange = Color(0xffff8c1a); // design-ignore: the reporters' orange
      final drawn = await _render(namePaintFor('x', HollowTheme.darkWithHue(28),
          field: nameColorField([red, red, orange])));
      int gap(Color a, Color b) => [
            ((a.r - b.r) * 255).abs(),
            ((a.g - b.g) * 255).abs(),
            ((a.b - b.b) * 255).abs(),
          ].reduce((x, y) => x > y ? x : y).round();
      expect(gap(drawn.first, red), lessThan(3));
      expect(gap(drawn[drawn.length ~/ 2], red), lessThan(3),
          reason: 'the first half is the doubled red');
      expect(gap(drawn.last, orange), lessThan(3));
    });

    test('the paint is cached on the raw field, parsed once', () {
      final t = HollowTheme.dark();
      final a = namePaintFor('x', t, field: '1:ff8800,00aaff');
      expect(identical(namePaintFor('y', t, field: '1:ff8800,00aaff'), a), isTrue);
      expect(identical(namePaintFor('x', t, field: '2:later'),
          namePaintFor('x', t, field: '2:later')), isTrue);
      expect(namePaintFor('x', t, field: '2:later').stops, [nameColorFor('x', t)]);
    });
  });

  // #140, Rong-Yao on 0.14.2: the swatch, the name on light, the name on dark,
  // the speaking ring and the share border were four different reds. A pick
  // that reads is drawn as picked; only one below the floor moves.
  group('a chosen colour shows as picked', () {
    final themes = [
      ('dark', HollowTheme.dark()),
      ('light', HollowTheme.light()),
    ];

    bool clearsFloor(Color c, HollowTheme t) => _nameSurfaces(t)
        .every((bg) => Contrast.ratio(c, bg) >= kChosenNameContrast);

    test('the floor is 3:1, a product choice for a picked colour', () {
      expect(kChosenNameContrast, 3.0);
    });

    for (final (label, t) in themes) {
      test('the preset red is the same red everywhere ($label)', () {
        final red = nameColorFromHue(0);
        final field = nameColorField([red]);
        expect(namePaintFor('x', t, field: field).color, red);
        expect(namePaintFor('x', t, field: field).color, red);
        expect(chosenNamePaint(t, field)!.color, red);
        expect(callRingColor(t, isSelf: true, master: 'x', field: field), red,
            reason: 'your speaking ring and share border');
        expect(callRingColor(t, isSelf: false, master: 'x', field: field), red);
        expect(
            callRingColor(callMediaTheme(t),
                isSelf: false, master: 'x', field: field),
            red,
            reason: 'a ring over video measures on the dark ladder');
      });

      test('every editor hue that reads is drawn untouched ($label)', () {
        var untouched = 0;
        for (var h = 0.0; h < 360; h += 5) {
          final pick = nameColorFromHue(h);
          final shown = namePaintFor('x', t,
                  field: nameColorField([pick]))
              .color;
          if (clearsFloor(pick, t)) {
            expect(shown, pick, reason: 'hue $h');
            untouched++;
          } else {
            // Moved only as far as the worst surface needs.
            final worst = _nameSurfaces(t)
                .map((bg) => Contrast.ratio(shown, bg))
                .reduce((a, b) => a < b ? a : b);
            expect(worst,
                inInclusiveRange(kChosenNameContrast, kChosenNameContrast + 0.1),
                reason: 'hue $h');
            expect(_hueGap(HSLColor.fromColor(shown).hue, h), lessThan(2),
                reason: 'hue $h');
          }
        }
        expect(untouched, greaterThan(24),
            reason: 'at least a third of the wheel needs no help on $label');
      });

      test('a gradient draws each stop as that colour alone does ($label)', () {
        final picks = [nameColorFromHue(0), nameColorFromHue(250),
          nameColorFromHue(40)];
        final gradient =
            namePaintFor('x', t, field: nameColorField(picks));
        for (var i = 0; i < picks.length; i++) {
          expect(gradient.stops[i],
              namePaintFor('x', t, field: nameColorField([picks[i]]))
                  .color,
              reason: 'stop $i');
        }
      });
    }

    test('a pick below the floor is lifted on dark only as far as 3:1', () {
      const blue = Color(0xff0000ff); // design-ignore: worst-case pick
      final dark = HollowTheme.dark();
      final shown =
          namePaintFor('x', dark, field: nameColorField([blue]))
              .color;
      expect(shown, isNot(blue));
      final worst = _nameSurfaces(dark)
          .map((bg) => Contrast.ratio(shown, bg))
          .reduce((a, b) => a < b ? a : b);
      expect(worst, inInclusiveRange(3.0, 3.1));
      // Indigo and near-black vanish on dark: still lifted, hue kept.
      for (final pick in const [
        Color(0xff4b0082), // design-ignore: indigo pick
        Color(0xff141414), // design-ignore: near-black pick
      ]) {
        final drawn =
            namePaintFor('x', dark, field: nameColorField([pick]))
                .color;
        expect(drawn, isNot(pick));
        expect(
            _nameSurfaces(dark)
                .map((bg) => Contrast.ratio(drawn, bg))
                .reduce((a, b) => a < b ? a : b),
            inInclusiveRange(3.0, 3.1));
        expect(chosenNameShifts(dark, nameColorField([pick])), [1]);
      }
    });
  });
}
