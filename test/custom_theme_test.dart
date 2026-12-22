import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/color_utils.dart';
import 'package:hollow/src/theme/contrast.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';

/// Custom themes (#156): four picks in, a readable app out, whatever the picks
/// are. A theme code comes from another person, so "nobody would pick that" is
/// no argument here.

/// What the approved mock-up draws for each built-in theme: the picks, then
/// canvas, chrome, raised, overlay, hover, the three text tiers, accent, its
/// hover, accent text, ink on the accent, warning, error.
const _approved = {
  'Midnight': (
    '000000-08090C-E8EAED-6C9BF5',
    '000000 08090C 0F0F11 141518 1C1D20 E8EAED 878889 838487 '
        '6C9BF5 86AFFD 6E9DF7 0D0F14 FBBF24 F04545',
  ),
  'Plum': (
    '1B1424-130D1A-F0E9F7-C084FC',
    '1B1424 130D1A 221B2A 201927 282130 F0E9F7 97909E 8E8898 '
        'C084FC CCA1FB C48FFB 0D0F14 FBBF24 F74C4B',
  ),
  'Forest': (
    '121A15-0C120E-E9F1EA-7BC67E',
    '121A15 0C120E 19211C 181F1A 202722 E9F1EA 8F9791 878E89 '
        '7BC67E 8EDA91 7BC67E 0D0F14 FBBF24 FA4F4D',
  ),
  'Ember': (
    '1D1512-140E0C-F6ECE6-F2884B',
    '1D1512 140E0C 241C19 211A18 292220 F6ECE6 9B928D 918883 '
        'F2884B FDA16F F58B4E 0D0F14 FBBF24 F74C4B',
  ),
  'Harbor': (
    '14202B-0D1720-E8F0F6-4FB3E8',
    '14202B 0D1720 1C2732 19242D 212D36 E8F0F6 8F99A1 89939D '
        '4FB3E8 64C6FC 58BCF1 0D0F14 FBBF24 FC5B57',
  ),
  'Sand': (
    'FBF6EC-F1E9DA-3A2F24-B4602C',
    'FBF6EC F1E9DA E8E0D2 F8F0E1 E7DFD1 3A2F24 696157 6A6258 '
        'B4602C A4511A 964505 FFFFFF 8A5800 B91C1C',
  ),
  'Rose': (
    'FFF8F9-FAE9ED-3B2329-C93A62',
    'FFF8F9 FAE9ED F1E1E4 FFF0F4 EEDFE3 3B2329 706064 706264 '
        'C93A62 B72754 B1204F FFFFFF 8B5A00 B91C1C',
  ),
  'Meadow': (
    'F7FBF5-E7F1E3-22301F-3A8745',
    'F7FBF5 E7F1E3 DFE8DB EEF8EA DEE7DA 22301F 5F695D 61685E '
        '388544 277636 1B6C2C FFFFFF 8D5B00 B91C1C',
  ),
};

Color _c(String hex) => Color(0xFF000000 | int.parse(hex, radix: 16));

String _h(Color c) =>
    (c.toARGB32() & 0xFFFFFF).toRadixString(16).padLeft(6, '0').toUpperCase();

ThemePicks _picks(String joined) {
  final p = joined.split('-').map(_c).toList();
  return ThemePicks(background: p[0], panels: p[1], text: p[2], accent: p[3]);
}

List<Color> _surfaces(HollowTheme t) =>
    [t.background, t.surface, t.elevated, t.overlay, t.hover];

/// A selected row's fill on each surface, as the screen shows it (8 bits).
List<Color> _selected(HollowTheme t) => [
      for (final s in _surfaces(t))
        Color(Color.alphaBlend(t.accentMuted, s).toARGB32()),
    ];

double _worst(Color c, List<Color> on) =>
    on.map((s) => Contrast.ratio(c, s)).reduce(min);

/// Every bound a theme has to hold, as (what, how much it has, how much it
/// needs).
List<(String, double, double)> _bounds(HollowTheme t) {
  final surfaces = _surfaces(t);
  final selected = _selected(t);
  return [
    ('textPrimary', _worst(t.textPrimary, surfaces), 7),
    ('textPrimary selected', _worst(t.textPrimary, selected), 4.5),
    ('textSecondary', _worst(t.textSecondary, surfaces), 4.5),
    ('textSecondary selected', _worst(t.textSecondary, selected), 3),
    ('textTertiary', _worst(t.textTertiary, surfaces), 4.5),
    ('textTertiary selected', _worst(t.textTertiary, selected), 3),
    ('accentText', _worst(t.accentText, surfaces), 4.5),
    ('accentText selected', _worst(t.accentText, selected), 4.5),
    ('focusRing', _worst(t.focusRing, surfaces), 3),
    ('error', _worst(t.error, surfaces), 4.5),
    ('success', _worst(t.success, surfaces), 4.5),
    ('successSoft', _worst(t.successSoft, surfaces), 4.5),
    ('warning', _worst(t.warning, surfaces), 4.5),
    ('textOnAccent', Contrast.ratio(t.textOnAccent, t.accent), 4.5),
    ('textOnAccent hover', Contrast.ratio(t.textOnAccent, t.accentHover), 4.5),
    ('textOnError', Contrast.ratio(t.textOnError, t.errorFill), 4.5),
    ('accent', _worst(t.accent, [t.background, t.overlay]), 2),
    for (final (i, c) in t.categorical.indexed)
      ('categorical $i', _worst(c, surfaces), 3),
  ];
}

/// Corners and near-misses a random draw rarely lands on.
final _nasty = [
  for (final v in ['000000', 'FFFFFF', '808080', '7F7F7F', '777777', '838383'])
    for (final a in ['000000', 'FFFFFF', '808080', 'FF0000', '0000FF', 'FFFF00'])
      for (final p in ['000000', 'FFFFFF', '00FF00', v]) _picks('$v-$p-$v-$a'),
];

List<ThemePicks> _random(int n) {
  final r = Random(156);
  Color any() => Color(0xFF000000 | r.nextInt(0x1000000));
  return [
    for (var i = 0; i < n; i++)
      ThemePicks(background: any(), panels: any(), text: any(), accent: any()),
  ];
}

String _name(ThemePicks p) =>
    ThemeRole.values.map((r) => _h(p[r])).join('-');

void main() {
  test('the eight built-in themes draw what the approved mock-up draws', () {
    expect(kBuiltInThemes.map((t) => t.name), _approved.keys);
    for (final theme in kBuiltInThemes) {
      final (picks, colours) = _approved[theme.name]!;
      expect(_name(theme.picks), picks, reason: theme.name);
      final d = deriveTheme(theme.picks);
      final t = d.theme;
      expect(
        [
          t.background, t.surface, t.elevated, t.overlay, t.hover, //
          t.textPrimary, t.textSecondary, t.textTertiary,
          t.accent, t.accentHover, t.accentText, t.textOnAccent,
          t.warning, t.error,
        ].map(_h).join(' '),
        colours,
        reason: theme.name,
      );
      // What New theme starts from: a copy that opens with nothing to correct.
      final copy = deriveTheme(ThemePicks.drawnBy(t));
      expect(copy.notes, isEmpty, reason: theme.name);
      expect(_h(copy.theme.accentText), _h(t.accentText), reason: theme.name);
      for (final (what, has, needs) in _bounds(t)) {
        expect(has, greaterThanOrEqualTo(needs), reason: '${theme.name} $what');
      }
    }
  });

  test('any four colours make a readable theme', () {
    final failures = <String>[];
    for (final picks in [..._nasty, ..._random(6000)]) {
      final d = deriveTheme(picks);
      for (final (what, has, needs) in _bounds(d.theme)) {
        if (has < needs) failures.add('${_name(picks)} $what $has < $needs');
      }
      // All five on one side of mid grey, the side the theme says it is on.
      for (final s in _surfaces(d.theme)) {
        if (s.a != 1) failures.add('${_name(picks)} a see-through surface');
        if ((Contrast.relativeLuminance(s) < 0.5) != d.dark) {
          failures.add('${_name(picks)} a surface on the other side');
        }
      }
      if (d.theme.isDark != d.dark) failures.add('${_name(picks)} isDark');
    }
    expect(failures, isEmpty,
        reason: '${failures.length} broken, e.g. ${failures.take(8)}');
  });

  test('a pick that already works is drawn as picked, and says nothing', () {
    final d = deriveTheme(_picks('16181F-221A2E-EDEAF2-FFB454'));
    expect(_h(d.theme.background), '16181F');
    expect(_h(d.theme.surface), '221A2E');
    expect(_h(d.theme.textPrimary), 'EDEAF2');
    expect(_h(d.theme.accent), 'FFB454');
    expect(d.notes, isEmpty);
  });

  test('a pick that cannot work is moved, and its note says which way', () {
    final grey = deriveTheme(_picks('777777-FF00AA-787878-777777'));
    expect(grey.dark, isTrue, reason: '#777777 is under the switch at 0.22');
    expect(grey.notes, {
      ThemeRole.background: 'Darkened so text stays readable',
      ThemeRole.panels: 'Darkened to match the background',
      ThemeRole.text: 'Lightened so it stays readable',
      ThemeRole.accent: 'Adjusted so buttons stand out',
    });
    final pale = deriveTheme(_picks('B0B0B0-101010-F0F0F0-FFFFFF'));
    expect(pale.dark, isFalse);
    expect(pale.notes, {
      ThemeRole.background: 'Lightened so text stays readable',
      ThemeRole.panels: 'Lightened to match the background',
      ThemeRole.text: 'Darkened so it stays readable',
      ThemeRole.accent: 'Adjusted so buttons stand out',
    });
  });

  test('a moved surface keeps its hue and moves no further than it has to', () {
    for (final (pick, dark) in [('2456C8', true), ('D98A8A', false)]) {
      final d = deriveTheme(_picks('$pick-$pick-FFFFFF-00BFA6'));
      expect(d.dark, dark);
      expect(d.notes, contains(ThemeRole.background));
      final from = HSLColor.fromColor(_c(pick));
      for (final moved in [d.theme.background, d.theme.surface]) {
        final to = HSLColor.fromColor(moved);
        expect((to.hue - from.hue).abs(), lessThan(12), reason: pick);
        expect(to.saturation, greaterThan(0.2), reason: '$pick went grey');
      }
      // The next step back would already break the rule for text.
      final lum = Contrast.relativeLuminance(d.theme.hover);
      expect(lum, dark ? inInclusiveRange(0.06, 0.09) : inInclusiveRange(0.5, 0.62));
    }
  });

  test('names stay readable in any theme, chosen ones too', () {
    final failures = <String>[];
    const chosen = '1:ffff00,0000ff,777777';
    for (final picks in [..._nasty, ..._random(600)]) {
      final t = deriveTheme(picks).theme;
      final hashed = nameColorFor('12D3KooWsomeone', t);
      final floor = t.isDark ? 7.0 : 5.0;
      if (_worst(hashed, _surfaces(t)) < floor) {
        failures.add('${_name(picks)} hashed');
      }
      final paint = chosenNamePaint(t, chosen)!;
      for (final stop in paint.stops) {
        if (_worst(stop, chosenNameSurfaces(t)) < kChosenNameContrast) {
          failures.add('${_name(picks)} chosen');
        }
      }
      for (final stop in namePaintOnSelected(paint, t).stops) {
        if (_worst(stop, selectedNameSurfaces(t)) < kChosenNameContrast) {
          failures.add('${_name(picks)} chosen, selected row');
        }
      }
    }
    expect(failures, isEmpty,
        reason: '${failures.length} broken, e.g. ${failures.take(8)}');
  });

  test('two themes that differ only in their panels get their own names', () {
    // The hashed colour is judged on all five surfaces, so a cache that knew
    // only the accent handed one theme the other's colour.
    final plain = deriveTheme(_picks('3A3A3A-000000-FFFFFF-6C9BF5')).theme;
    final lifted = deriveTheme(_picks('000000-3A3A3A-FFFFFF-6C9BF5')).theme;
    for (var i = 0; i < 40; i++) {
      for (final t in [plain, lifted]) {
        expect(_worst(nameColorFor('peer$i', t), _surfaces(t)),
            greaterThanOrEqualTo(7.0));
      }
    }
  });

  test('dragging a colour never fills the name colour caches', () {
    for (var i = 0; i < kThemedCacheCap + 500; i++) {
      final t = HollowTheme.dark().copyWith(
          accent: Color(0xFF000000 | i * 37), background: Color(0xFF000000 | i));
      namePaintFor('someone', t);
      chosenNamePaint(t, '1:ff0000');
    }
    for (final size in themedCacheSizes()) {
      expect(size, lessThanOrEqualTo(kThemedCacheCap));
    }
  });

  test('any theme reads over any wallpaper at every Darken', () {
    const pictures = [Color(0xFFFFFFFF), Color(0xFF000000)];
    final failures = <String>[];
    for (final picks in [..._nasty, ..._random(600)]) {
      final t = deriveTheme(picks).theme;
      double onPicture(Color ink, double darken) => _worst(ink, [
            for (final p in pictures)
              Color.alphaBlend(
                  t.background.withValues(alpha: t.wallpaperDim(darken)), p),
          ]);
      if (onPicture(t.textPrimary, 0.4) < 4.5) {
        failures.add('${_name(picks)} primary at the lowest');
      }
      if (onPicture(t.textSecondary, 1) < 4.5 ||
          onPicture(t.textTertiary, 1) < 4.5) {
        failures.add('${_name(picks)} muted at full');
      }
      if (t.wallpaperDim(0.4) > t.wallpaperDim(0.7) ||
          t.wallpaperDim(0.7) > t.wallpaperDim(1)) {
        failures.add('${_name(picks)} Darken runs backwards');
      }
    }
    expect(failures, isEmpty,
        reason: '${failures.length} broken, e.g. ${failures.take(8)}');
  });

  test('Dark and Light keep their dim over a wallpaper', () {
    for (final t in [HollowTheme.dark(), HollowTheme.light()]) {
      expect(t.wallpaperDim(0.4), 0.62);
      expect(t.wallpaperDim(1), 0.92);
    }
  });

  test('controls over a video wear Dark with the theme\'s accent', () {
    for (final picks in _random(300)) {
      final t = deriveTheme(picks).theme.overMedia;
      expect(t.background, HollowTheme.dark().background);
      expect(_worst(t.accentText, _surfaces(t)), greaterThanOrEqualTo(4.5));
      expect(Contrast.ratio(t.textOnAccent, t.accent),
          greaterThanOrEqualTo(4.0));
    }
  });
}
