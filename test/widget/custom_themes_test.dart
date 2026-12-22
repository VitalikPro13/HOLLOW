import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_color_picker.dart';
import 'package:hollow/src/ui/components/hollow_copy_field.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/settings/themes/theme_code_dialogs.dart';
import 'package:hollow/src/ui/settings/themes/theme_editor.dart';
import 'package:hollow/src/ui/settings/themes/theme_sample.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';

import '../helpers/custom_themes.dart';

/// #156: the Appearance tiles, the editor and sharing, on both shells.
final _desktop = TargetPlatformVariant.only(TargetPlatform.macOS);
final _phone = TargetPlatformVariant.only(TargetPlatform.iOS);
const _wide = Size(1280, 800);

Color _canvas(WidgetTester tester) => HollowTheme.of(
        tester.element(find.text('Background image', skipOffstage: false)))
    .background;

ThemeSample _sample(WidgetTester tester) =>
    tester.widget<ThemeSample>(find.byType(ThemeSample));

Finder _field(int i) => find.descendant(
    of: find.byType(ThemeEditorDialog), matching: find.byType(HollowTextField)).at(i);

Future<void> _openMenu(WidgetTester tester, String theme) async {
  await tester.tap(find.bySemanticsLabel('Options for $theme').first);
  await tester.pumpAndSettle();
}

void main() {
  testWidgets('a tile puts its theme in use; the hue bar is for Dark and Light',
      (tester) async {
    final (c, _) = await pumpAppearance(tester, size: _wide, own: 1);
    expect(find.text('Accent color'), findsOneWidget);
    await tester.tap(find.bySemanticsLabel('Plum theme'));
    await tester.pumpAndSettle();
    expect(_canvas(tester), const Color(0xFF1B1424));
    expect(find.text('Accent color'), findsNothing);
    await tester.tap(find.bySemanticsLabel('Night train theme'));
    await tester.pumpAndSettle();
    expect(c.read(themeInUseProvider).key, 'u:t0');
    await tester.tap(find.bySemanticsLabel('Light theme'));
    await tester.pumpAndSettle();
    expect(_canvas(tester), HollowTheme.light().background);
    expect(find.text('Accent color'), findsOneWidget);
  }, variant: _desktop);

  testWidgets('the tile in use says so to a screen reader', (tester) async {
    final handle = tester.ensureSemantics();
    await pumpAppearance(tester, size: _wide, active: 'b:sand');
    expect(
      tester.getSemantics(find.bySemanticsLabel('Sand theme')),
      isSemantics(isSelected: true, isButton: true, hasTapAction: true),
    );
    expect(
      tester.getSemantics(find.bySemanticsLabel('Dark theme')),
      isSemantics(isSelected: false),
    );
    handle.dispose();
  }, variant: _desktop);

  testWidgets('only a drag\'s end saves the accent hue', (tester) async {
    final (c, _) = await pumpAppearance(tester, size: _wide);
    final hue = c.read(accentHueProvider.notifier) as FakeAccentHue;
    final before = c.read(accentHueProvider);
    final gesture =
        await tester.startGesture(tester.getCenter(find.byType(Slider).first));
    for (var i = 0; i < 12; i++) {
      await gesture.moveBy(const Offset(9, 0));
      await tester.pump();
    }
    expect(c.read(accentHueProvider), isNot(before));
    expect(hue.saves, 0);
    await gesture.up();
    await tester.pumpAndSettle();
    expect(hue.saves, 1);
  }, variant: _desktop);

  testWidgets('a right click on your own tile opens its menu, a built-in has '
      'none', (tester) async {
    await pumpAppearance(tester, size: _wide, own: 1);
    await tester.tap(find.bySemanticsLabel('Plum theme'),
        buttons: kSecondaryButton);
    await tester.pumpAndSettle();
    expect(find.text('Duplicate'), findsNothing);
    await tester.tap(find.bySemanticsLabel('Night train theme'),
        buttons: kSecondaryButton);
    await tester.pumpAndSettle();
    for (final item in ['Edit', 'Share', 'Duplicate', 'Delete']) {
      expect(find.text(item), findsOneWidget);
    }
  }, variant: _desktop);

  testWidgets('Delete asks first, and falls back when the theme is in use',
      (tester) async {
    final (c, _) =
        await pumpAppearance(tester, size: _wide, own: 2, active: 'u:t1');
    await _openMenu(tester, 'Seafoam');
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    expect(find.text('Delete Seafoam?'), findsOneWidget);
    expect(find.textContaining('goes back to Light'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    expect(c.read(customThemesProvider).saved, hasLength(2));

    await _openMenu(tester, 'Seafoam');
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Delete'));
    await tester.pumpAndSettle();
    expect(c.read(customThemesProvider).saved.map((t) => t.name),
        ['Night train']);
    expect(_canvas(tester), HollowTheme.light().background);
  }, variant: _desktop);

  testWidgets('a full list says so instead of opening the editor',
      (tester) async {
    await pumpAppearance(tester,
        size: const Size(1280, 1600), own: kMaxSavedThemes);
    await tester.tap(find.text('New theme'));
    await tester.pump(const Duration(milliseconds: 400));
    expect(find.byType(ThemeEditorDialog), findsNothing);
    expect(find.textContaining('Delete one to make room'), findsOneWidget);
    await tester.pump(const Duration(seconds: 8));
    await tester.pumpAndSettle();
  }, variant: _desktop);

  group('the editor', () {
    testWidgets('changes only the sample until Save, and writes nothing while '
        'a colour is dragged', (tester) async {
      final (c, themes) =
          await pumpAppearance(tester, size: _wide, active: 'b:plum');
      final writes = themes.writes;
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      // Starts from the theme in use.
      expect(_sample(tester).theme.theme.background, const Color(0xFF1B1424));

      final square = tester.getRect(find.byType(HollowColorPicker));
      final gesture = await tester.startGesture(square.topLeft + const Offset(20, 100));
      for (var i = 0; i < 20; i++) {
        await gesture.moveBy(const Offset(8, 1));
        await tester.pump();
      }
      await gesture.up();
      await tester.pumpAndSettle();
      expect(_sample(tester).theme.theme.background,
          isNot(const Color(0xFF1B1424)));
      expect(_canvas(tester), const Color(0xFF1B1424));
      expect(themes.writes, writes);

      await tester.enterText(_field(0), 'Mine');
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.byType(ThemeEditorDialog), findsNothing);
      final saved = c.read(customThemesProvider).saved.single;
      expect(saved.name, 'Mine');
      expect(c.read(themeInUseProvider).key, saved.key);
      expect(_canvas(tester), isNot(const Color(0xFF1B1424)));
    }, variant: _desktop);

    testWidgets('never moves under a drag, whatever its notes say',
        (tester) async {
      await pumpAppearance(tester, size: _wide);
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      Rect picker() => tester.getRect(find.byType(HollowColorPicker));
      final before = picker();
      final gesture = await tester
          .startGesture(before.topLeft + const Offset(4, 128));
      // Up the grey edge: past where the background has to be darkened.
      await gesture.moveBy(const Offset(-10, -60));
      await tester.pump();
      expect(find.text('Darkened so text stays readable'), findsOneWidget);
      expect(picker(), before);
      await gesture.up();
      await tester.pumpAndSettle();
      expect(picker(), before);
    }, variant: _desktop);

    testWidgets('takes a typed hex code, and a half one goes back',
        (tester) async {
      await pumpAppearance(tester, size: _wide);
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      await tester.enterText(_field(1), '#1A1B3A');
      await tester.pumpAndSettle();
      expect(_sample(tester).theme.theme.background, const Color(0xFF1A1B3A));
      await tester.enterText(_field(1), '#1A1');
      await tester.pumpAndSettle();
      expect(_sample(tester).theme.theme.background, const Color(0xFF1A1B3A));
      await tester.tap(_field(0));
      await tester.pumpAndSettle();
      expect(find.text('#1A1B3A'), findsWidgets);
      expect(find.text('#1A1'), findsNothing);
      // Copied from somewhere without its #.
      await tester.enterText(_field(1), 'aa3311');
      await tester.pumpAndSettle();
      expect(find.text('Darkened so text stays readable'), findsOneWidget);
      expect(find.text('#AA3311'), findsWidgets);
    }, variant: _desktop);

    for (final (way, leave) in [
      ('Cancel', (WidgetTester t) => t.tap(find.text('Cancel'))),
      (
        'Escape',
        (WidgetTester t) async {
          await t.sendKeyEvent(LogicalKeyboardKey.escape);
        }
      ),
      ('a press outside', (WidgetTester t) => t.tapAt(const Offset(5, 5))),
    ]) {
      testWidgets('$way asks before it drops an edit, and not without one',
          (tester) async {
        final (c, _) = await pumpAppearance(tester, size: _wide, own: 1);
        Future<void> open() async {
          await _openMenu(tester, 'Night train');
          await tester.tap(find.text('Edit'));
          await tester.pumpAndSettle();
          expect(find.byType(ThemeEditorDialog), findsOneWidget);
        }

        await open();
        await leave(tester);
        await tester.pumpAndSettle();
        expect(find.byType(ThemeEditorDialog), findsNothing);

        await open();
        await tester.enterText(_field(0), 'Changed');
        await tester.pumpAndSettle();
        await leave(tester);
        await tester.pumpAndSettle();
        expect(find.text('Discard your changes?'), findsOneWidget);
        expect(find.byType(ThemeEditorDialog), findsOneWidget);
        await tester.tap(find.text('Discard'));
        await tester.pumpAndSettle();
        expect(find.byType(ThemeEditorDialog), findsNothing);
        expect(c.read(customThemesProvider).saved.single.name, 'Night train');
      }, variant: _desktop);
    }

    testWidgets('a save that fails keeps the edit and says why',
        (tester) async {
      final (c, themes) = await pumpAppearance(tester, size: _wide);
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      await tester.enterText(_field(0), 'Mine');
      themes.failWrites = true;
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(find.byType(ThemeEditorDialog), findsOneWidget);
      expect(
          tester
              .widget<HollowDialog>(find.byType(HollowDialog).first)
              .error,
          isNotEmpty);
      expect(c.read(customThemesProvider).saved, isEmpty);
      themes.failWrites = false;
      await tester.tap(find.text('Save'));
      await tester.pumpAndSettle();
      expect(c.read(customThemesProvider).saved.single.name, 'Mine');
    }, variant: _desktop);
  });

  group('a scroll over the picker', () {
    for (final (area, at) in [
      ('square', const Offset(200, 20)),
      ('hue bar', const Offset(200, 132 + 4 + 14)),
    ]) {
      Future<(Offset, Color Function())> open(WidgetTester tester) async {
        await pumpAppearance(tester,
            size: const Size(1280, 640), active: 'b:plum');
        await tester.tap(find.text('New theme'));
        await tester.pumpAndSettle();
        return (
          tester.getTopLeft(find.byType(HollowColorPicker)) + at,
          () => _sample(tester).theme.theme.background,
        );
      }

      testWidgets('with two fingers on a trackpad scrolls and leaves the '
          'colour alone ($area)', (tester) async {
        final (start, colour) = await open(tester);
        final before = colour();
        final top = tester.getTopLeft(find.byType(HollowColorPicker)).dy;
        final gesture =
            await tester.createGesture(kind: PointerDeviceKind.trackpad);
        await gesture.panZoomStart(start);
        await tester.pump();
        for (var i = 1; i <= 10; i++) {
          await gesture.panZoomUpdate(start, pan: Offset(-4.0 * i, -12.0 * i));
          await tester.pump();
        }
        await gesture.panZoomEnd();
        await tester.pumpAndSettle();
        expect(colour(), before);
        expect(tester.getTopLeft(find.byType(HollowColorPicker)).dy,
            lessThan(top - 20));
      }, variant: _desktop);

      testWidgets('with a wheel leaves the colour alone ($area)',
          (tester) async {
        final (start, colour) = await open(tester);
        final before = colour();
        await tester.sendEventToBinding(PointerScrollEvent(
            position: start, scrollDelta: const Offset(0, 60)));
        await tester.pumpAndSettle();
        expect(colour(), before);
      }, variant: _desktop);

      for (final kind in [
        // What a press and drag on a trackpad arrives as.
        PointerDeviceKind.mouse,
        PointerDeviceKind.touch,
        PointerDeviceKind.stylus,
      ]) {
        testWidgets('is no drag: a ${kind.name} drag still picks ($area)',
            (tester) async {
          final (start, colour) = await open(tester);
          final gesture = await tester.startGesture(start, kind: kind);
          await tester.pump();
          final pressed = colour();
          await gesture.moveBy(const Offset(-120, 0));
          await tester.pump();
          expect(colour(), isNot(pressed));
          await gesture.up();
          await tester.pumpAndSettle();
        }, variant: _desktop);
      }
    }
  });

  group('the colour picker', () {
    Future<List<Color>> pump(WidgetTester tester, Color start) async {
      final picked = <Color>[start];
      await tester.pumpWidget(MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Center(
            child: SizedBox(
              width: 300,
              child: StatefulBuilder(
                builder: (context, setState) => HollowColorPicker(
                  color: picked.last,
                  label: 'Accent',
                  onChanged: (c) => setState(() => picked.add(c)),
                ),
              ),
            ),
          ),
        ),
      ));
      return picked;
    }

    testWidgets('works from the keyboard', (tester) async {
      final picked = await pump(tester, const Color(0xFF804040));
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
      await tester.pump();
      double value(Color c) => HSVColor.fromColor(c).value;
      double sat(Color c) => HSVColor.fromColor(c).saturation;
      expect(value(picked.last), closeTo(0.51, 0.005));
      await tester.sendKeyDownEvent(LogicalKeyboardKey.shiftLeft);
      await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      await tester.sendKeyUpEvent(LogicalKeyboardKey.shiftLeft);
      await tester.pump();
      expect(sat(picked.last), closeTo(0.6, 0.01));
      await tester.sendKeyEvent(LogicalKeyboardKey.tab);
      for (var i = 0; i < 10; i++) {
        await tester.sendKeyEvent(LogicalKeyboardKey.arrowRight);
      }
      await tester.pump();
      expect(HSVColor.fromColor(picked.last).hue, closeTo(10, 1.5));
    }, variant: _desktop);

    testWidgets('reads and moves as three sliders for a screen reader',
        (tester) async {
      final handle = tester.ensureSemantics();
      final picked = await pump(tester, const Color(0xFF804040));
      for (final (label, value) in [
        ('Accent, saturation', '50%'),
        ('Accent, brightness', '50%'),
        ('Accent, hue', '0°'),
      ]) {
        expect(
          tester.getSemantics(find.bySemanticsLabel(label)),
          isSemantics(
            isSlider: true,
            value: value,
            hasIncreaseAction: true,
            hasDecreaseAction: true,
          ),
          reason: label,
        );
      }
      // The keyboard stops on the square and on the bar, and each says what
      // it is and where it stands.
      for (final (label, value) in [
        ('Accent, saturation and brightness', '50%, 50%'),
        ('Accent, hue bar', '0°'),
      ]) {
        await tester.sendKeyEvent(LogicalKeyboardKey.tab);
        await tester.pump();
        expect(
          tester.getSemantics(find.bySemanticsLabel(label)),
          isSemantics(isFocusable: true, isFocused: true, value: value),
          reason: label,
        );
      }
      tester.semantics.increase(find.semantics.byLabel('Accent, brightness'));
      await tester.pump();
      expect(HSVColor.fromColor(picked.last).value, closeTo(0.55, 0.01));
      handle.dispose();
    }, variant: _desktop);

    testWidgets('keeps the hue through grey and black', (tester) async {
      final picked = await pump(tester, const Color(0xFF2040C0));
      final hue = HSVColor.fromColor(picked.first).hue;
      final box = tester.getRect(find.byType(HollowColorPicker));
      // Down to black along the left edge, then back out to a full colour.
      final gesture =
          await tester.startGesture(box.topLeft + const Offset(1, 100));
      await gesture.moveTo(box.topLeft + const Offset(1, 150));
      await tester.pump();
      expect(picked.last, const Color(0xFF000000));
      await gesture.moveTo(box.topLeft + const Offset(299, 1));
      await tester.pump();
      expect(HSVColor.fromColor(picked.last).hue, closeTo(hue, 1));
      await gesture.up();
    }, variant: _desktop);

    testWidgets('the hue bar does something on a grey', (tester) async {
      final picked = await pump(tester, const Color(0xFF808080));
      final box = tester.getRect(find.byType(HollowColorPicker));
      await tester.tapAt(box.topLeft + const Offset(150, 132 + 4 + 14));
      await tester.pump();
      expect(picked.last, isNot(const Color(0xFF808080)));
    }, variant: _desktop);
  });

  group('sharing', () {
    testWidgets('Share shows the one line, to copy', (tester) async {
      await pumpAppearance(tester, size: _wide, own: 1);
      await _openMenu(tester, 'Night train');
      await tester.tap(find.text('Share'));
      await tester.pumpAndSettle();
      expect(tester.widget<HollowCopyField>(find.byType(HollowCopyField)).value,
          kTestThemeCodes.first);
    }, variant: _desktop);

    testWidgets('Add shows the theme first, under a name you can change',
        (tester) async {
      final (c, _) = await pumpAppearance(tester, size: _wide);
      await tester.tap(find.text('Add from a code'));
      await tester.pumpAndSettle();
      Finder field(int i) => find
          .descendant(
              of: find.byType(AddThemeDialog),
              matching: find.byType(HollowTextField))
          .at(i);
      expect(find.byType(ThemeSample), findsNothing);
      await tester.enterText(field(0), 'nonsense');
      await tester.pumpAndSettle();
      expect(find.textContaining("isn't a theme code"), findsOneWidget);
      await tester.enterText(field(0), 'X HT2-abc');
      await tester.pumpAndSettle();
      expect(find.text('This theme needs a newer Hollow.'), findsOneWidget);

      await tester.enterText(
          field(0), 'look\n\u202E${kTestThemeCodes[1]}');
      await tester.pumpAndSettle();
      expect(_sample(tester).theme.theme.background, const Color(0xFFF4FBFA));
      expect(tester.widget<HollowTextField>(field(1)).controller!.text,
          'Seafoam');
      expect(c.read(customThemesProvider).saved, isEmpty);
      expect(_canvas(tester), HollowTheme.dark().background);

      await tester.enterText(field(1), 'Harbour mist');
      await tester.tap(find.text('Add theme'));
      await tester.pumpAndSettle();
      expect(c.read(customThemesProvider).saved.single.name, 'Harbour mist');
      expect(_canvas(tester), const Color(0xFFF4FBFA));
    }, variant: _desktop);

    testWidgets('the sample on a phone cuts no line in half', (tester) async {
      await pumpAppearance(tester, size: const Size(412, 924), phone: true);
      await tester.scrollUntilVisible(find.text('Add from a code'), 200,
          scrollable: find.byType(Scrollable).last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Add from a code'));
      await tester.pumpAndSettle();
      await tester.enterText(
          find.byType(HollowTextField).last, kTestThemeCodes[1]);
      await tester.pumpAndSettle();
      Finder inSample(Finder f) =>
          find.descendant(of: find.byType(ThemeSample), matching: f);
      final last = tester.getRect(
          inSample(find.textContaining('the new page', findRichText: true)));
      final composer =
          tester.getRect(inSample(find.textContaining('Message gen')));
      expect(last.bottom, lessThanOrEqualTo(composer.top - HollowSpacing.sm));
    }, variant: _phone);

    testWidgets('a code with no name is called My theme', (tester) async {
      final (c, _) = await pumpAppearance(tester, size: _wide);
      await tester.tap(find.text('Add from a code'));
      await tester.pumpAndSettle();
      await tester.enterText(find.byType(HollowTextField).last,
          kTestThemeCodes[1].split(' ').last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Add theme'));
      await tester.pumpAndSettle();
      expect(c.read(customThemesProvider).saved.single.name, kDefaultThemeName);
    }, variant: _desktop);
  });

  group('on a phone', () {
    for (final (size, scale) in [
      (const Size(375, 667), 1.0),
      (const Size(320, 568), 1.0),
      (const Size(320, 568), 2.0),
      (const Size(375, 812), 2.0),
    ]) {
      testWidgets('page, editor and sheet fit ${size.width.round()} at '
          'text x$scale', (tester) async {
        final (c, _) = await pumpAppearance(tester,
            size: size, own: 6, phone: true, textScale: scale);
        await tester.scrollUntilVisible(find.text('New theme'), 200,
            scrollable: find.byType(Scrollable).last);
        await tester.pumpAndSettle();
        await tester.tap(find.text('New theme'));
        await tester.pumpAndSettle();
        expect(find.byType(ThemeEditorPage), findsOneWidget);
        await tester.scrollUntilVisible(find.text('Accent'), 100,
            scrollable: find
                .descendant(
                    of: find.byType(ThemeEditorPage),
                    matching: find.byType(Scrollable))
                .first);
        await tester.pumpAndSettle();
        await tester.tap(find.text('Accent'));
        await tester.pumpAndSettle();
        expect(find.byType(HollowColorPicker), findsOneWidget);
        // The sample is back on screen, most of it above the sheet.
        final sample = tester.getRect(find.byType(ThemeSample));
        final sheet = tester.getRect(find.byType(HollowColorPicker));
        expect(sample.top, greaterThanOrEqualTo(0));
        if (scale == 1) {
          expect(sheet.top, greaterThan(sample.center.dy));
        }

        // A downward drag on the square picks; it never pulls the sheet shut.
        final before = _sample(tester).theme.theme.accent;
        final at = sheet.topLeft + const Offset(150, 10);
        await tester.dragFrom(at, const Offset(20, 70));
        await tester.pumpAndSettle();
        expect(find.byType(HollowColorPicker), findsOneWidget);
        expect(_sample(tester).theme.theme.accent, isNot(before));

        // Back asks, Save keeps.
        Navigator.of(tester.element(find.byType(HollowColorPicker))).pop();
        await tester.pumpAndSettle();
        await tester.tap(find.bySemanticsLabel('Back').last);
        await tester.pumpAndSettle();
        expect(find.text('Discard your changes?'), findsOneWidget);
        await tester.tap(find.text('Cancel'));
        await tester.pumpAndSettle();
        await tester.tap(find.text('Save'));
        await tester.pumpAndSettle();
        expect(find.byType(ThemeEditorPage), findsNothing);
        expect(c.read(customThemesProvider).saved, hasLength(7));
      }, variant: _phone);
    }
  });

  group('the picker sheet on a phone', () {
    Future<void> openSheet(WidgetTester tester, Size size,
        {double textScale = 1, String active = ''}) async {
      await pumpAppearance(tester,
          size: size, phone: true, textScale: textScale, active: active);
      await tester.scrollUntilVisible(find.text('New theme'), 200,
          scrollable: find.byType(Scrollable).last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      await tester.scrollUntilVisible(find.text('Accent'), 100,
          scrollable: find
              .descendant(
                  of: find.byType(ThemeEditorPage),
                  matching: find.byType(Scrollable))
              .first);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Accent'));
      await tester.pumpAndSettle();
    }

    for (final (size, keyboard, scale) in [
      (const Size(320, 568), 253.0, 1.0),
      (const Size(360, 640), 280.0, 1.0),
      (const Size(360, 780), 300.0, 1.0),
      (const Size(360, 800), 300.0, 1.0),
      (const Size(360, 800), 300.0, 1.3),
      (const Size(375, 667), 216.0, 1.0),
      (const Size(375, 667), 260.0, 1.0),
      (const Size(375, 667), 260.0, 2.0),
      (const Size(375, 812), 291.0, 1.0),
      (const Size(375, 812), 291.0, 1.3),
      (const Size(375, 812), 336.0, 1.0),
      (const Size(390, 844), 291.0, 1.5),
      (const Size(390, 844), 336.0, 1.0),
      (const Size(393, 852), 336.0, 1.0),
      (const Size(393, 852), 336.0, 1.3),
    ]) {
      testWidgets('keeps the hex code above the keyboard, '
          '${size.width.round()}x${size.height.round()} with '
          '${keyboard.round()} at text x$scale', (tester) async {
        await openSheet(tester, size, textScale: scale);
        final field = find.descendant(
            of: find.byType(HollowColorPicker),
            matching: find.byType(HollowTextField));
        await tester.ensureVisible(field);
        await tester.pumpAndSettle();
        await tester.tap(field);
        await tester.pump();
        addTearDown(tester.view.resetViewInsets);
        for (var k = 1; k <= 10; k++) {
          tester.view.viewInsets = FakeViewPadding(bottom: keyboard * k / 10);
          await tester.pump(const Duration(milliseconds: 25));
        }
        await tester.pumpAndSettle();
        final top = size.height - keyboard;
        expect(tester.getRect(field).bottom, lessThanOrEqualTo(top));
        final typed = find.descendant(
            of: field, matching: find.byType(EditableText));
        await tester.enterText(typed, '#12AB34');
        await tester.pumpAndSettle();
        expect(tester.getRect(field).bottom, lessThanOrEqualTo(top));
        expect(_sample(tester).theme.theme.accent, const Color(0xFF12AB34));
        expect(tester.takeException(), isNull);
      }, variant: _phone);
    }

    testWidgets('two presses of Save before the page can say it is saving '
        'keep one theme', (tester) async {
      final (c, themes) =
          await pumpAppearance(tester, size: const Size(375, 812), phone: true);
      await tester.scrollUntilVisible(find.text('New theme'), 200,
          scrollable: find.byType(Scrollable).last);
      await tester.pumpAndSettle();
      await tester.tap(find.text('New theme'));
      await tester.pumpAndSettle();
      final store = Completer<void>();
      themes.gate = store.future;
      await tester.tap(find.text('Save'));
      await tester.tap(find.text('Save'));
      store.complete();
      await tester.pumpAndSettle();
      expect(c.read(customThemesProvider).saved, hasLength(1));
    }, variant: _phone);

    testWidgets('leaves air between the hex code and its note, and Save as far '
        'from the edge as the page', (tester) async {
      await openSheet(tester, const Size(375, 812));
      await tester.enterText(
          find.descendant(
              of: find.byType(HollowColorPicker),
              matching: find.byType(EditableText)),
          '#000000');
      await tester.pumpAndSettle();
      final note = find.descendant(
          of: find.byType(BottomSheet),
          matching: find.text('Adjusted so buttons stand out'));
      final field = find.descendant(
          of: find.byType(HollowColorPicker),
          matching: find.byType(HollowTextField));
      expect(
          tester.getTopLeft(note).dy - tester.getBottomLeft(field).dy,
          greaterThanOrEqualTo(HollowSpacing.sm));
      Navigator.of(tester.element(field)).pop();
      await tester.pumpAndSettle();
      expect(
          375 -
              tester
                  .getTopRight(find.ancestor(
                      of: find.text('Save'),
                      matching: find.byType(HollowButton)))
                  .dx,
          375 - tester.getTopRight(find.byType(ThemeSample)).dx);
    }, variant: _phone);
  });

  testWidgets('a search finds the accent colour only where its row shows',
      (tester) async {
    Future<Finder> search(String active) async {
      await pumpAppearance(tester, size: _wide, active: active);
      await tester.enterText(find.byType(EditableText).first, 'accent col');
      await tester.pumpAndSettle();
      return find.text('Accent color');
    }

    expect(await search(''), findsOneWidget);
    expect(await search('b:plum'), findsNothing);
  }, variant: _desktop);

  for (final width in [700.0, 800.0, 1280.0, 2500.0]) {
    for (final scale in [1.0, 2.0]) {
      testWidgets('the desktop page and editor fit $width at text x$scale',
          (tester) async {
        await pumpAppearance(tester,
            size: Size(width, 640), own: 12, textScale: scale);
        final button = find.text('New theme');
        await tester.scrollUntilVisible(button, 200,
            scrollable: find.byType(Scrollable).last);
        await tester.pumpAndSettle();
        await tester.tap(button);
        await tester.pumpAndSettle();
        expect(find.byType(ThemeEditorDialog), findsOneWidget);
        expect(find.byType(ThemeSample), findsOneWidget);
      }, variant: _desktop);
    }
  }

  testWidgets('a switch keeps a white knob except on an accent too pale for it',
      (tester) async {
    Future<Color> knob(Color accent) async {
      await tester.pumpWidget(MaterialApp(
        theme: HollowThemeData.of(
            HollowTheme.dark().copyWith(
                accent: accent, textOnAccent: const Color(0xFF0D0F14)),
            Brightness.dark),
        home: Center(
            child: HollowToggle(
                value: true, onChanged: (_) {}, semanticLabel: 'x')),
      ));
      await tester.pumpAndSettle();
      final box = tester.widget<Container>(find.descendant(
          of: find.byType(HollowToggle), matching: find.byType(Container)));
      return (box.decoration! as BoxDecoration).color!;
    }

    expect(await knob(HollowTheme.dark().accent), Colors.white);
    expect(await knob(const Color(0xFFF5F0E0)), const Color(0xFF0D0F14));
  });
}
