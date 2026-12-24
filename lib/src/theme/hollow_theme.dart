import 'dart:math' show max, min, sqrt2;

import 'package:flutter/material.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'contrast.dart';
import 'corner_shape.dart';
import 'hollow_colors.dart';
import 'hollow_spacing.dart';
import 'surface_ladder.dart';

/// Hollow's custom theme extension, travelling with ThemeData. Reach it
/// through [HollowTheme.of].
class HollowTheme extends ThemeExtension<HollowTheme> {
  final Color background;
  final Color surface;
  final Color elevated;
  /// Menus, popovers, dialogs, toasts, tooltips: what floats above the app.
  final Color overlay;
  /// The hover level, one step past [overlay], for rows inside a floating
  /// surface. Controls on the canvas hover to [elevated].
  final Color hover;
  /// The flat dim behind a dialog or sheet.
  final Color scrim;
  final Color accent;
  final Color accentHover;
  final Color accentMuted;
  /// The accent as FOREGROUND, clearing ~4.5:1 on [background]. Use it wherever
  /// accent is text or an icon; raw [accent] is for fills only.
  final Color accentText;
  /// Keyboard-focus ring (a11y 2.6): the accent adjusted to clear ~3:1 against
  /// [background], so the indicator survives every custom hue. Drawn ONLY on
  /// keyboard or assistive-tech focus, never on hover or press.
  final Color focusRing;
  final Color textPrimary;
  final Color textSecondary;
  /// The faded-metadata token that still clears 4.5:1, in place of an
  /// alpha-faded textSecondary.
  final Color textTertiary;
  final Color textOnAccent;
  /// The label on [errorFill].
  final Color textOnError;
  final Color border;
  /// Error as text or an icon. A solid red behind a label is [errorFill].
  final Color error;
  final Color errorFill;
  final Color success;
  /// A calmer green for "good, not ideal" (the call delay meter's 150 to
  /// 300 ms band): green, never read as a warning.
  final Color successSoft;
  final Color warning;
  /// Series colours for a chart or a split bar, in fixed order: never cycled,
  /// never the accent, and never beside a value without its label.
  final List<Color> categorical;
  /// Badges, chips, keycaps: the smallest stop.
  final double radiusXs;
  final double radiusMd;
  final double radiusLg;
  final double radiusXl;
  /// The device's own choice (#186), never part of a theme or its code. Read
  /// it through [avatarRadius], [avatarDotInset] and [avatarDisc].
  final AvatarShape avatarShape;
  /// As [avatarShape], read through [pictureRadius] and [pictureInnerRadius].
  final PictureShape pictureShape;

  const HollowTheme({
    required this.background,
    required this.surface,
    required this.elevated,
    required this.overlay,
    required this.hover,
    required this.scrim,
    required this.accent,
    required this.accentHover,
    required this.accentMuted,
    required this.accentText,
    required this.focusRing,
    required this.textPrimary,
    required this.textSecondary,
    required this.textTertiary,
    required this.textOnAccent,
    required this.textOnError,
    required this.border,
    required this.error,
    required this.errorFill,
    required this.success,
    required this.successSoft,
    required this.warning,
    required this.categorical,
    required this.radiusXs,
    required this.radiusMd,
    required this.radiusLg,
    required this.radiusXl,
    this.avatarShape = AvatarShape.soft,
    this.pictureShape = PictureShape.soft,
  });

  factory HollowTheme.dark() => HollowTheme._build(
        ladder: SurfaceLadders.dark,
        accent: HollowColors.accent,
        accentHover: HollowColors.accentHover,
        accentMuted: HollowColors.accentMuted,
        textPrimary: HollowColors.textPrimary,
        textSecondary: HollowColors.textSecondary,
        textTertiary: HollowColors.textTertiary,
        textOnAccent: HollowColors.textOnAccent,
        border: HollowColors.border,
        error: HollowColors.error,
        errorFill: HollowColors.errorFill,
        success: HollowColors.success,
        successSoft: HollowColors.successSoft,
        warning: HollowColors.warning,
        categorical: HollowColors.categorical,
      );

  factory HollowTheme.light() => HollowTheme._build(
        ladder: SurfaceLadders.light,
        // The raw accent is ~2.3:1 on white, too light for text or a focus
        // ring, so both start from the darker foreground variant here.
        accent: HollowColors.accent,
        accentForeground: HollowColors.accentTextLight,
        accentHover: HollowColors.accentHover,
        accentMuted: HollowColors.accentMutedLight,
        textPrimary: HollowColors.textPrimaryLight,
        textSecondary: HollowColors.textSecondaryLight,
        textTertiary: HollowColors.textTertiaryLight,
        textOnAccent: HollowColors.textOnAccentLight,
        border: HollowColors.borderLight,
        error: HollowColors.errorLight,
        errorFill: HollowColors.errorFillLight,
        success: HollowColors.successLight,
        successSoft: HollowColors.successSoftLight,
        warning: HollowColors.warningLight,
        categorical: HollowColors.categoricalLight,
      );

  factory HollowTheme.darkWithHue(double hue) => HollowTheme.dark().copyWithAccent(
        accentFromHue(hue),
        accentHoverFromHue(hue),
        accentMutedFromHue(hue),
      );

  factory HollowTheme.lightWithHue(double hue) =>
      HollowTheme.light().copyWithAccent(
        accentFromHue(hue),
        accentHoverFromHue(hue),
        accentMutedLightFromHue(hue),
      );

  /// Every foreground token is validated against ALL five surfaces rather than
  /// the one it usually sits on: a label on a hovered row or inside a menu is
  /// on the brightest (dark) or dimmest (light) level, and that is the case
  /// that fails first.
  factory HollowTheme._build({
    required SurfaceLadder ladder,
    required Color accent,
    Color? accentForeground,
    required Color accentHover,
    required Color accentMuted,
    required Color textPrimary,
    required Color textSecondary,
    required Color textTertiary,
    required Color textOnAccent,
    required Color border,
    required Color error,
    required Color errorFill,
    required Color success,
    required Color successSoft,
    required Color warning,
    required List<Color> categorical,
  }) {
    final surfaces = ladder.all;
    Color legible(Color c, [double ratio = 4.5]) =>
        Contrast.ensureContrastOnAll(c, surfaces, targetRatio: ratio);
    final foreground = accentForeground ?? accent;
    return HollowTheme(
      background: ladder.canvas,
      surface: ladder.chrome,
      elevated: ladder.raised,
      overlay: ladder.overlay,
      hover: ladder.hover,
      scrim: ladder.scrim,
      accent: accent,
      accentHover: accentHover,
      accentMuted: accentMuted,
      accentText: _accentText(foreground, accentMuted, surfaces),
      focusRing: legible(foreground, 3.0),
      textPrimary: textPrimary,
      textSecondary: legible(textSecondary),
      textTertiary: legible(textTertiary),
      textOnAccent: textOnAccent,
      textOnError: HollowColors.textOnError,
      border: border,
      error: legible(error),
      errorFill: errorFill,
      success: success,
      successSoft: legible(successSoft),
      warning: warning,
      categorical: [for (final c in categorical) legible(c, 3.0)],
      radiusXs: HollowRadius.xs,
      radiusMd: HollowRadius.md,
      radiusLg: HollowRadius.lg,
      radiusXl: HollowRadius.xl,
    );
  }

  /// A custom hue re-derives only the accent family, validated like the rest.
  HollowTheme copyWithAccent(Color accent, Color hover, Color muted) {
    final surfaces = [background, surface, elevated, overlay, this.hover];
    return copyWith(
      accent: accent,
      accentHover: hover,
      accentMuted: muted,
      accentText: _accentText(accent, muted, surfaces),
      focusRing:
          Contrast.ensureContrastOnAll(accent, surfaces, targetRatio: 3.0),
      textOnAccent: _inkOn([accent, hover]),
    );
  }

  /// The accent as text also labels a selected chip, which sits on
  /// [muted] laid over a surface, so it clears those as well.
  static Color _accentText(Color accent, Color muted, List<Color> surfaces) =>
      Contrast.ensureContrastOnAll(
        accent,
        [...surfaces, for (final s in surfaces) Color.alphaBlend(muted, s)],
        targetRatio: 4.5,
      );

  /// Dark or white ink, whichever reads better on every one of [fills]: a
  /// deep custom hue (blue, purple, red) needs white where teal takes dark.
  static Color _inkOn(List<Color> fills) {
    double worst(Color ink) =>
        fills.map((f) => Contrast.ratio(ink, f)).reduce(min);
    return worst(HollowColors.textOnAccent) >= worst(HollowColors.textOnDeepAccent)
        ? HollowColors.textOnAccent
        : HollowColors.textOnDeepAccent;
  }

  /// The one dim laid over a wallpaper for Appearance's Darken (0.4 to 1.0).
  /// Every step of the slider changes it. At its lowest, primary text still
  /// clears 4.5:1 over a pure white or black picture; at full, the muted tiers
  /// do too (#144). Dark and Light run 0.62 to 0.92; a custom theme with a
  /// canvas nearer mid grey starts and ends denser (#156).
  double wallpaperDim(double darken) {
    final t = ((darken - 0.4) / 0.6).clamp(0.0, 1.0);
    final low = _dimReading(textPrimary, 0.62);
    final high = [textSecondary, textTertiary]
        .map((c) => _dimReading(c, max(0.92, low)))
        .reduce(max);
    return low + t * (high - low);
  }

  /// The thinnest dim from [from] up that keeps [ink] at 4.5:1 whatever the
  /// picture under it.
  double _dimReading(Color ink, double from) {
    for (var dim = from; dim < 1; dim += 0.01) {
      final canvas = background.withValues(alpha: dim);
      if (const [HollowColors.onMedia, HollowColors.mediaBlack].every((p) =>
          Contrast.ratio(ink, Color.alphaBlend(canvas, p)) >= 4.5)) {
        return dim;
      }
    }
    return 1;
  }

  /// This theme over a wallpaper that already wears [wallpaperDim].
  ///
  /// The canvas is clear, so canvases nested in each other (a chat inside its
  /// pane) or side by side (Settings, the chat) all show the picture under the
  /// same single dim instead of stacking their own (#144). Chrome and raised
  /// surfaces keep a translucent step above it.
  HollowTheme overWallpaper(double darken) {
    final base = darken.clamp(0.3, 0.95);
    return copyWith(
      background: background.withValues(alpha: 0),
      surface: surface.withValues(alpha: (base * 0.85).clamp(0.4, 0.92)),
      elevated: elevated.withValues(alpha: (base * 0.95).clamp(0.5, 0.95)),
    );
  }

  /// A dark-family theme: [background] under mid grey, as every ladder is
  /// wholly on one side of it.
  bool get isDark => Contrast.relativeLuminance(background) < 0.5;

  /// This theme's accent on Dark's own surfaces: for anything drawn over a
  /// picture or a video, which is dark in every theme.
  HollowTheme get overMedia =>
      HollowTheme.dark().copyWithAccent(accent, accentHover, accentMuted);

  /// This theme with an accent fill that clears 3:1 on each of its surfaces.
  HollowTheme get withAccentStandingOut {
    final surfaces = [background, surface, elevated, overlay, hover];
    Color lift(Color c) =>
        Contrast.ensureContrastOnAll(c, surfaces, targetRatio: 3.0);
    final lifted = lift(accent);
    if (lifted == accent) return this;
    return copyWithAccent(
        lifted, lift(accentHover), lifted.withValues(alpha: accentMuted.a));
  }

  /// The background at full opacity, for bars that must stay opaque.
  Color get opaqueBackground => background.withValues(alpha: 1.0);

  /// Chrome at full opacity: the title bar and the dock over a wallpaper.
  Color get opaqueSurface => surface.withValues(alpha: 1.0);

  /// Background for a notice strip tinted by [tint].
  ///
  /// A bare `tint.withValues(alpha: …)` is transparent, so over the chat the
  /// bar shows the user's wallpaper and stops reading as part of the app
  /// (issue #54). Blending onto an opaque [elevated] keeps it a solid raised
  /// strip on the canvas, the chrome or a wallpaper at any Darken.
  Color noticeSurface(Color tint, {double alpha = 0.14}) =>
      Color.alphaBlend(
          tint.withValues(alpha: alpha), elevated.withValues(alpha: 1));

  /// A message row's hover on the canvas: half a step toward [elevated], so a
  /// card or file inside the row, which IS elevated, still stands out. Over a
  /// wallpaper it is a state layer of the ink instead: the same small lift on
  /// any picture, where a step toward [elevated] darkens a light one into a
  /// slab (#144).
  Color get rowHover => background.a < 1
      ? textPrimary.withValues(alpha: 0.06)
      : Color.lerp(background, elevated, 0.5)!;

  /// The corner of a person's or a server's picture [size] px wide, or of an
  /// outline running [ring] px outside it. [soft] is what the surface draws on
  /// Soft, [radiusMd] around the picture unless it says otherwise.
  double avatarRadius(double size, {double? soft, double ring = 0}) {
    final today = soft ?? radiusMd + ring;
    return switch (avatarShape) {
      AvatarShape.square => 0,
      AvatarShape.soft => today,
      AvatarShape.rounder => max(today, size * 0.34 + ring),
      AvatarShape.circle => size / 2 + ring,
    };
  }

  /// How much further in a dot on the corner of a [size] px avatar sits than
  /// on Soft, so a rounder corner never leaves it hanging in the air.
  double avatarDotInset(double size) {
    // How far a corner of radius r pulls the edge in, along each side.
    const pull = 1 - 1 / sqrt2;
    return max(0, (avatarRadius(size) - radiusMd) * pull).roundToDouble();
  }

  /// The fill of a [size] px glyph or placeholder standing in for an avatar:
  /// a disc on Soft, the shape of the faces beside it on the others.
  BoxDecoration avatarDisc(double size, Color color) => switch (avatarShape) {
        AvatarShape.soft ||
        AvatarShape.circle =>
          BoxDecoration(color: color, shape: BoxShape.circle),
        _ => BoxDecoration(
            color: color,
            borderRadius: BorderRadius.circular(avatarRadius(size))),
      };

  /// The corner of a picture or card in chat that draws [soft] on Soft.
  /// [shortest] is its shorter side where it can be small: Rounder takes at
  /// most a quarter of it, so a thumbnail never turns into a blob.
  double pictureRadius(double soft, {double? shortest}) =>
      switch (pictureShape) {
        PictureShape.square => 0,
        PictureShape.soft => soft,
        PictureShape.rounder => shortest == null
            ? radiusXl
            : max(soft, min(radiusXl, shortest / 4)),
      };

  /// The corner of a picture inside a card or between the tiles of an album,
  /// always the smaller stop of the two.
  double pictureInnerRadius(double soft) =>
      pictureShape == PictureShape.square ? 0 : soft;

  static HollowTheme of(BuildContext context) =>
      Theme.of(context).extension<HollowTheme>()!;

  @override
  HollowTheme copyWith({
    Color? background,
    Color? surface,
    Color? elevated,
    Color? overlay,
    Color? hover,
    Color? scrim,
    Color? accent,
    Color? accentHover,
    Color? accentMuted,
    Color? accentText,
    Color? focusRing,
    Color? textPrimary,
    Color? textSecondary,
    Color? textTertiary,
    Color? textOnAccent,
    Color? textOnError,
    Color? border,
    Color? error,
    Color? errorFill,
    Color? success,
    Color? successSoft,
    Color? warning,
    List<Color>? categorical,
    double? radiusXs,
    double? radiusMd,
    double? radiusLg,
    double? radiusXl,
    AvatarShape? avatarShape,
    PictureShape? pictureShape,
  }) {
    return HollowTheme(
      background: background ?? this.background,
      surface: surface ?? this.surface,
      elevated: elevated ?? this.elevated,
      overlay: overlay ?? this.overlay,
      hover: hover ?? this.hover,
      scrim: scrim ?? this.scrim,
      accent: accent ?? this.accent,
      accentHover: accentHover ?? this.accentHover,
      accentMuted: accentMuted ?? this.accentMuted,
      accentText: accentText ?? this.accentText,
      focusRing: focusRing ?? this.focusRing,
      textPrimary: textPrimary ?? this.textPrimary,
      textSecondary: textSecondary ?? this.textSecondary,
      textTertiary: textTertiary ?? this.textTertiary,
      textOnAccent: textOnAccent ?? this.textOnAccent,
      textOnError: textOnError ?? this.textOnError,
      border: border ?? this.border,
      error: error ?? this.error,
      errorFill: errorFill ?? this.errorFill,
      success: success ?? this.success,
      successSoft: successSoft ?? this.successSoft,
      warning: warning ?? this.warning,
      categorical: categorical ?? this.categorical,
      radiusXs: radiusXs ?? this.radiusXs,
      radiusMd: radiusMd ?? this.radiusMd,
      radiusLg: radiusLg ?? this.radiusLg,
      radiusXl: radiusXl ?? this.radiusXl,
      avatarShape: avatarShape ?? this.avatarShape,
      pictureShape: pictureShape ?? this.pictureShape,
    );
  }

  @override
  HollowTheme lerp(covariant HollowTheme? other, double t) {
    if (other == null) return this;
    return HollowTheme(
      background: Color.lerp(background, other.background, t)!,
      surface: Color.lerp(surface, other.surface, t)!,
      elevated: Color.lerp(elevated, other.elevated, t)!,
      overlay: Color.lerp(overlay, other.overlay, t)!,
      hover: Color.lerp(hover, other.hover, t)!,
      scrim: Color.lerp(scrim, other.scrim, t)!,
      accent: Color.lerp(accent, other.accent, t)!,
      accentHover: Color.lerp(accentHover, other.accentHover, t)!,
      accentMuted: Color.lerp(accentMuted, other.accentMuted, t)!,
      accentText: Color.lerp(accentText, other.accentText, t)!,
      focusRing: Color.lerp(focusRing, other.focusRing, t)!,
      textPrimary: Color.lerp(textPrimary, other.textPrimary, t)!,
      textSecondary: Color.lerp(textSecondary, other.textSecondary, t)!,
      textTertiary: Color.lerp(textTertiary, other.textTertiary, t)!,
      textOnAccent: Color.lerp(textOnAccent, other.textOnAccent, t)!,
      textOnError: Color.lerp(textOnError, other.textOnError, t)!,
      border: Color.lerp(border, other.border, t)!,
      error: Color.lerp(error, other.error, t)!,
      errorFill: Color.lerp(errorFill, other.errorFill, t)!,
      success: Color.lerp(success, other.success, t)!,
      successSoft: Color.lerp(successSoft, other.successSoft, t)!,
      warning: Color.lerp(warning, other.warning, t)!,
      categorical: [
        for (var i = 0; i < categorical.length; i++)
          Color.lerp(categorical[i], other.categorical[i], t)!,
      ],
      radiusXs: radiusXs + (other.radiusXs - radiusXs) * t,
      radiusMd: radiusMd + (other.radiusMd - radiusMd) * t,
      radiusLg: radiusLg + (other.radiusLg - radiusLg) * t,
      radiusXl: radiusXl + (other.radiusXl - radiusXl) * t,
      avatarShape: t > 0 ? other.avatarShape : avatarShape,
      pictureShape: t > 0 ? other.pictureShape : pictureShape,
    );
  }
}
