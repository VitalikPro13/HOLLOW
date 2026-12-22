import 'dart:ui';

/// Hollow color palette, deep dark with a teal accent.
///
/// Teal reads as calm and shelter, and is distinct from Discord's purple,
/// Signal's blue and WhatsApp's green.
abstract final class HollowColors {
  // Surfaces live in surface_ladder.dart: five levels per theme.

  static const accent = Color(0xFF00BFA6);
  static const accentHover = Color(0xFF00D9BB);
  static const accentMuted = Color(0x3300BFA6);

  static const textPrimary = Color(0xFFF1F3F5);
  static const textSecondary = Color(0xFF8B919A);
  // The faded-metadata token (timestamps, "(edited)", counters): clears 4.5:1
  // on every dark surface, unlike the 0.4 alpha on textSecondary it replaces
  // (~2:1). It still reads as quieter because brighter text sits next to it.
  static const textTertiary = Color(0xFF808690);
  static const textOnAccent = Color(0xFF0D0F14);
  static const textOnDeepAccent = Color(0xFFFFFFFF);
  static const textOnError = Color(0xFFFFFFFF);

  static const border = Color(0x14FFFFFF); // ~8% white

  // Over live video, in both themes: a picture is not a theme surface, so a
  // label on it sits on a dark scrim with white text whatever the app theme.
  static const mediaScrim = Color(0x9E000000); // ~62% black
  static const onMedia = Color(0xFFFFFFFF);
  static const mediaBlack = Color(0xFF000000);

  static const error = Color(0xFFEF4444);
  // A solid red behind white (danger button, end call, mention count): the
  // text red is too light for white ink, so fills take a deeper step.
  static const errorFill = Color(0xFFDC2626); // white 4.83:1
  static const success = Color(0xFF10B981);
  // Calmer than success (sage, about half its saturation), same hue family.
  static const successSoft = Color(0xFF7FC8A0);
  static const warning = Color(0xFFFBBF24);

  static const accentMutedLight = Color(0x1A00BFA6); // ~10% teal on white

  // Foreground use on light surfaces (text, icons, links): the shared teal is
  // 2.33:1 on white and fails. Fills keep the raw accent.
  // HollowTheme darkens it further until it clears every light surface.
  static const accentTextLight = Color(0xFF00796B); // 5.32:1 on white

  static const textPrimaryLight = Color(0xFF1A1C1E);
  static const textSecondaryLight = Color(0xFF5C6370);
  // Reuses secondary's luminance; the quieter read is relative to nearby
  // primary text.
  static const textTertiaryLight = Color(0xFF5C6370);
  static const textOnAccentLight = Color(0xFF0D0F14); // dark text on teal

  // Light-theme variants: the shared dark ones fail on white.
  static const errorLight = Color(0xFFB91C1C);   // 6.47:1 on white
  static const errorFillLight = Color(0xFFB91C1C);
  static const successLight = Color(0xFF047857); // 5.48:1 on white
  static const successSoftLight = Color(0xFF37694E); // 5.4:1 on the lightest
  static const warningLight = Color(0xFF92600A); // 5.38:1 on white

  static const borderLight = Color(0x14000000); // ~8% black
  // A custom light theme's surfaces are tinted, and 8% sinks into them.
  static const borderTinted = Color(0x17000000); // ~9% black

  // Categorical series (a storage bar's kinds): blue, orange, aqua, then a
  // neutral for "the rest". The three hues stay apart under every colour
  // vision deficiency with ALL pairs adjacent (OKLab dE >= 9), since a zero
  // segment drops out and brings two others together. Stepped per theme, not
  // flipped; HollowTheme lifts each to 3:1 on every surface.
  static const categorical = [
    Color(0xFF3987E5),
    Color(0xFFD95926),
    Color(0xFF199E70),
    Color(0xFF8B919A),
  ];
  static const categoricalLight = [
    Color(0xFF2A78D6),
    Color(0xFFEB6834),
    Color(0xFF1BAF7A),
    Color(0xFF6B7280),
  ];
}
