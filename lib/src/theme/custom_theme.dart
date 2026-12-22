import 'dart:math' as math;

import 'package:flutter/foundation.dart' show immutable;
import 'package:flutter/painting.dart';

import 'contrast.dart';
import 'hollow_colors.dart';
import 'hollow_spacing.dart';
import 'hollow_theme.dart';
import 'oklab.dart';
import 'surface_ladder.dart';

/// Six capital hex digits, no `#`.
String colorHex(Color c) => (c.toARGB32() & 0xFFFFFF)
    .toRadixString(16)
    .padLeft(6, '0')
    .toUpperCase();

/// The opaque colour of six hex digits. The caller has checked them.
Color colorOfHex(String digits) =>
    Color(0xFF000000 | int.parse(digits, radix: 16));

/// Which of a theme's four colours: what the editor's rows and the notes name.
enum ThemeRole { background, panels, text, accent }

/// The four colours a custom theme is made of (#156). Everything else on
/// screen is worked out from them by [deriveTheme], so whoever picked them
/// (a theme code comes from another person) the app stays readable.
@immutable
class ThemePicks {
  final Color background;
  final Color panels;
  final Color text;
  final Color accent;

  const ThemePicks({
    required this.background,
    required this.panels,
    required this.text,
    required this.accent,
  });

  /// The four colours [theme] shows on screen, to start a new theme from. A
  /// pick Hollow had to move is taken as drawn, so the copy needs no note.
  ThemePicks.drawnBy(HollowTheme theme)
      : background = _eightBit(theme.background.withValues(alpha: 1)),
        panels = _eightBit(theme.surface.withValues(alpha: 1)),
        text = _eightBit(theme.textPrimary),
        accent = _eightBit(theme.accent);

  Color operator [](ThemeRole role) => switch (role) {
        ThemeRole.background => background,
        ThemeRole.panels => panels,
        ThemeRole.text => text,
        ThemeRole.accent => accent,
      };

  ThemePicks withRole(ThemeRole role, Color c) => ThemePicks(
        background: role == ThemeRole.background ? c : background,
        panels: role == ThemeRole.panels ? c : panels,
        text: role == ThemeRole.text ? c : text,
        accent: role == ThemeRole.accent ? c : accent,
      );

  @override
  bool operator ==(Object other) =>
      other is ThemePicks &&
      other.background == background &&
      other.panels == panels &&
      other.text == text &&
      other.accent == accent;

  @override
  int get hashCode => Object.hash(background, panels, text, accent);
}

/// A theme that ships with Hollow besides Dark and Light.
@immutable
class BuiltInTheme {
  /// The saved name of a chosen theme. Never rename one.
  final String key;
  final String name;
  final ThemePicks picks;

  const BuiltInTheme(this.key, this.name, this.picks);
}

const kBuiltInThemes = <BuiltInTheme>[
  BuiltInTheme('midnight', 'Midnight', ThemePicks(
    background: Color(0xFF000000), panels: Color(0xFF08090C),
    text: Color(0xFFE8EAED), accent: Color(0xFF6C9BF5),
  )),
  BuiltInTheme('plum', 'Plum', ThemePicks(
    background: Color(0xFF1B1424), panels: Color(0xFF130D1A),
    text: Color(0xFFF0E9F7), accent: Color(0xFFC084FC),
  )),
  BuiltInTheme('forest', 'Forest', ThemePicks(
    background: Color(0xFF121A15), panels: Color(0xFF0C120E),
    text: Color(0xFFE9F1EA), accent: Color(0xFF7BC67E),
  )),
  BuiltInTheme('ember', 'Ember', ThemePicks(
    background: Color(0xFF1D1512), panels: Color(0xFF140E0C),
    text: Color(0xFFF6ECE6), accent: Color(0xFFF2884B),
  )),
  BuiltInTheme('harbor', 'Harbor', ThemePicks(
    background: Color(0xFF14202B), panels: Color(0xFF0D1720),
    text: Color(0xFFE8F0F6), accent: Color(0xFF4FB3E8),
  )),
  BuiltInTheme('sand', 'Sand', ThemePicks(
    background: Color(0xFFFBF6EC), panels: Color(0xFFF1E9DA),
    text: Color(0xFF3A2F24), accent: Color(0xFFB4602C),
  )),
  BuiltInTheme('rose', 'Rose', ThemePicks(
    background: Color(0xFFFFF8F9), panels: Color(0xFFFAE9ED),
    text: Color(0xFF3B2329), accent: Color(0xFFC93A62),
  )),
  BuiltInTheme('meadow', 'Meadow', ThemePicks(
    background: Color(0xFFF7FBF5), panels: Color(0xFFE7F1E3),
    text: Color(0xFF22301F), accent: Color(0xFF3A8745),
  )),
];

/// What [deriveTheme] made of four picks.
class DerivedTheme {
  final HollowTheme theme;
  final bool dark;

  /// Which picks are not drawn as picked, as a short line for the editor.
  final Map<ThemeRole, String> notes;

  const DerivedTheme(this.theme, {required this.dark, required this.notes});
}

/// The one way four picks become a theme.
///
/// Hollow keeps the picks wherever it can and moves only lightness where text
/// would stop reading: all five surfaces land on one side of mid grey, body
/// text clears 7:1 and every other text tier 4.5:1 on each of them, the accent
/// also as text on a selected row's fill. `custom_theme_test` holds this for
/// thousands of random picks.
DerivedTheme deriveTheme(ThemePicks picks) {
  final notes = <ThemeRole, String>{};
  final dark = _lum(picks.background) < _darkBelow;

  final canvas = _fitSurface(picks.background, dark);
  if (canvas != picks.background) {
    notes[ThemeRole.background] = dark
        ? 'Darkened so text stays readable'
        : 'Lightened so text stays readable';
  }
  final chrome = _fitSurface(picks.panels, dark);
  if (chrome != picks.panels) {
    notes[ThemeRole.panels] = dark
        ? 'Darkened to match the background'
        : 'Lightened to match the background';
  }

  final canvasLab = Oklab.of(canvas);
  final chromeLab = Oklab.of(chrome);
  // A card sits on the canvas and on the panels, so it steps past whichever
  // is further out and takes its tint from between them.
  final towardPanels = dark ? 0.5 : 0.9;
  final raised = Oklab(
    dark
        ? math.max(canvasLab.l, chromeLab.l) + 0.03
        : math.min(canvasLab.l, chromeLab.l) - 0.026,
    canvasLab.a + (chromeLab.a - canvasLab.a) * towardPanels,
    canvasLab.b + (chromeLab.b - canvasLab.b) * towardPanels,
  ).toColor();
  final overlay = _step(chrome, dark ? 0.055 : 0.02);
  final hover = _step(overlay, dark ? 0.035 : -0.05);
  final surfaces = [canvas, chrome, raised, overlay, hover];

  var accent = _legible(picks.accent, [canvas, overlay], 2, dark);
  // Neither ink clears 4.5:1 on a narrow band of mid tones.
  for (var i = 0; i < 20 && _bestInk(accent) < 4.5; i++) {
    accent = _step(accent, dark ? 0.005 : -0.005);
  }
  if (accent != picks.accent) {
    notes[ThemeRole.accent] = 'Adjusted so buttons stand out';
  }
  final ink = Contrast.ratio(HollowColors.textOnAccent, accent) >=
          Contrast.ratio(HollowColors.textOnDeepAccent, accent)
      ? HollowColors.textOnAccent
      : HollowColors.textOnDeepAccent;
  var accentHover = _step(accent, dark ? 0.06 : -0.05);
  if (Contrast.ratio(ink, accentHover) < 4.5) {
    accentHover = _step(accent, dark ? -0.06 : 0.05);
  }
  final accentMuted = accent.withValues(alpha: dark ? 0.2 : 0.1);
  final selected = [
    for (final s in surfaces) _eightBit(Color.alphaBlend(accentMuted, s)),
  ];

  final textPrimary = _legible(
      _legible(picks.text, surfaces, 7, dark), selected, 4.5, dark);
  if (textPrimary != picks.text) {
    notes[ThemeRole.text] = dark
        ? 'Lightened so it stays readable'
        : 'Darkened so it stays readable';
  }
  Color quieter(double towardCanvas) => _legible(
      _legible(_mix(textPrimary, canvas, towardCanvas), surfaces, 4.5, dark),
      selected,
      _quietOnSelected,
      dark);
  Color readable(Color c, [double ratio = 4.5]) =>
      _legible(c, surfaces, ratio, dark);

  return DerivedTheme(
    HollowTheme(
      background: canvas,
      surface: chrome,
      elevated: raised,
      overlay: overlay,
      hover: hover,
      scrim: dark ? SurfaceLadders.dark.scrim : SurfaceLadders.light.scrim,
      accent: accent,
      accentHover: accentHover,
      accentMuted: accentMuted,
      accentText: _legible(accent, [...surfaces, ...selected], 4.5, dark),
      focusRing: readable(accent, 3),
      textPrimary: textPrimary,
      textSecondary: quieter(0.42),
      textTertiary: quieter(0.5),
      textOnAccent: ink,
      textOnError: HollowColors.textOnError,
      border: dark ? HollowColors.border : HollowColors.borderTinted,
      error: readable(dark ? HollowColors.error : HollowColors.errorLight),
      errorFill:
          dark ? HollowColors.errorFill : HollowColors.errorFillLight,
      success:
          readable(dark ? HollowColors.success : HollowColors.successLight),
      successSoft: readable(
          dark ? HollowColors.successSoft : HollowColors.successSoftLight),
      warning:
          readable(dark ? HollowColors.warning : HollowColors.warningLight),
      categorical: [
        for (final c
            in dark ? HollowColors.categorical : HollowColors.categoricalLight)
          readable(c, 3),
      ],
      radiusXs: HollowRadius.xs,
      radiusMd: HollowRadius.md,
      radiusLg: HollowRadius.lg,
      radiusXl: HollowRadius.xl,
    ),
    dark: dark,
    notes: notes,
  );
}

/// A background dimmer than this makes a dark theme. Below mid grey on
/// purpose: a mid grey reads better taken light than taken dark.
const double _darkBelow = 0.22;

/// What the quiet tiers keep on a selected row's fill, about what Dark gives
/// them there: the row's name is the text that has to clear 4.5:1.
const double _quietOnSelected = 3;

double _lum(Color c) => Contrast.relativeLuminance(c);

Color _step(Color c, double by) {
  final lab = Oklab.of(c);
  return Oklab((lab.l + by).clamp(0.0, 1.0), lab.a, lab.b).toColor();
}

Color _mix(Color a, Color b, double t) {
  int channel(double x, double y) => ((x + (y - x) * t) * 255).round();
  return Color.fromARGB(
      255, channel(a.r, b.r), channel(a.g, b.g), channel(a.b, b.b));
}

Color _eightBit(Color c) => Color(c.toARGB32());

double _bestInk(Color fill) => math.max(
    Contrast.ratio(HollowColors.textOnAccent, fill),
    Contrast.ratio(HollowColors.textOnDeepAccent, fill));

/// [picked] moved until even the hover step above it leaves room for text.
Color _fitSurface(Color picked, bool dark) {
  bool fits(Color c) => dark
      ? _lum(_step(c, 0.092)) <= 0.08
      : _lum(_step(c, -0.057)) >= 0.52;
  final own = _eightBit(picked.withValues(alpha: 1));
  if (fits(own)) return own;
  // Always from the pick itself: a step of 0.01 from black rounds back to
  // black, so stepping the rounded colour never leaves it.
  final lab = Oklab.of(own);
  for (var i = 1; i <= 100; i++) {
    final l = (lab.l + (dark ? -0.01 : 0.01) * i).clamp(0.0, 1.0);
    final moved = Oklab(l, lab.a, lab.b).toColor();
    if (fits(moved)) return moved;
  }
  return dark ? const Color(0xFF000000) : const Color(0xFFFFFFFF);
}

/// [c] moved in lightness, away from the surfaces, until it clears [ratio] on
/// every one of [on]; white or black when no shade of it does.
Color _legible(Color c, List<Color> on, double ratio, bool dark) {
  bool clears(Color x) => on.every((s) => Contrast.ratio(x, s) >= ratio);
  if (clears(c)) return c;
  final lab = Oklab.of(c);
  for (var i = 1; i <= 100; i++) {
    final l = dark ? lab.l + (1 - lab.l) * i / 100 : lab.l * (1 - i / 100);
    final moved = Oklab(l, lab.a, lab.b).toColor();
    if (clears(moved)) return moved;
  }
  return dark ? const Color(0xFFFFFFFF) : const Color(0xFF000000);
}
