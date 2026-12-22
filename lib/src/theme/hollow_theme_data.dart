import 'package:flutter/material.dart';
import 'hollow_spacing.dart';
import 'hollow_theme.dart';
import 'hollow_typography.dart';

/// Factory for creating Flutter ThemeData with Hollow's design system.
abstract final class HollowThemeData {
  static ThemeData dark({double? accentHue}) => of(
        accentHue != null
            ? HollowTheme.darkWithHue(accentHue)
            : HollowTheme.dark(),
        Brightness.dark,
        // Dark's text roles carry their own colours from HollowTypography.
        inkFromRoles: true,
      );

  static ThemeData light({double? accentHue}) => of(
        accentHue != null
            ? HollowTheme.lightWithHue(accentHue)
            : HollowTheme.light(),
        Brightness.light,
      );

  /// The Material side of [hollow]. With [inkFromRoles] the text theme keeps
  /// the colours the typography roles come with instead of [hollow]'s.
  static ThemeData of(
    HollowTheme hollow,
    Brightness brightness, {
    bool inkFromRoles = false,
  }) {
    TextStyle ink(TextStyle role, Color color) =>
        inkFromRoles ? role : role.copyWith(color: color);
    // Both constructors fill the roles left out here from these, which a
    // copyWith on a finished scheme would not.
    final scheme = brightness == Brightness.dark
        ? ColorScheme.dark
        : ColorScheme.light;

    return ThemeData(
      brightness: brightness,
      fontFamily: HollowTypography.sansFamily,
      scaffoldBackgroundColor: hollow.background,
      canvasColor: hollow.surface,

      colorScheme: scheme(
        primary: hollow.accent,
        onPrimary: hollow.textOnAccent,
        secondary: hollow.accent,
        onSecondary: hollow.textOnAccent,
        surface: hollow.surface,
        onSurface: hollow.textPrimary,
        error: hollow.error,
        onError: hollow.textOnError,
      ),

      textTheme: TextTheme(
        displayLarge: ink(HollowTypography.display, hollow.textPrimary),
        headlineMedium: ink(HollowTypography.heading, hollow.textPrimary),
        titleMedium: ink(HollowTypography.subheading, hollow.textPrimary),
        bodyLarge: ink(HollowTypography.body, hollow.textPrimary),
        bodyMedium: ink(HollowTypography.body, hollow.textPrimary),
        bodySmall: ink(HollowTypography.bodySmall, hollow.textSecondary),
        labelLarge: ink(HollowTypography.label, hollow.textPrimary),
        labelSmall: ink(HollowTypography.caption, hollow.textSecondary),
      ),

      dividerTheme: DividerThemeData(
        color: hollow.border,
        thickness: 1,
        space: 1,
      ),

      inputDecorationTheme: InputDecorationTheme(
        filled: true,
        fillColor: hollow.elevated,
        contentPadding: const EdgeInsets.symmetric(
          horizontal: HollowSpacing.md,
          vertical: HollowSpacing.sm,
        ),
        border: OutlineInputBorder(
          borderRadius: BorderRadius.circular(HollowRadius.md),
          borderSide: BorderSide(color: hollow.border),
        ),
        enabledBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(HollowRadius.md),
          borderSide: BorderSide(color: hollow.border),
        ),
        focusedBorder: OutlineInputBorder(
          borderRadius: BorderRadius.circular(HollowRadius.md),
          borderSide: BorderSide(color: hollow.accent, width: 1.5),
        ),
        hintStyle: HollowTypography.body.copyWith(
          color: hollow.textSecondary,
        ),
        labelStyle: HollowTypography.body.copyWith(
          color: hollow.textSecondary,
        ),
      ),

      filledButtonTheme: FilledButtonThemeData(
        style: ButtonStyle(
          backgroundColor: WidgetStatePropertyAll(hollow.accent),
          foregroundColor: WidgetStatePropertyAll(hollow.textOnAccent),
          shape: WidgetStatePropertyAll(
            RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(HollowRadius.md),
            ),
          ),
          textStyle: WidgetStatePropertyAll(HollowTypography.label),
          padding: const WidgetStatePropertyAll(
            EdgeInsets.symmetric(
              horizontal: HollowSpacing.lg,
              vertical: HollowSpacing.sm,
            ),
          ),
        ),
      ),
      outlinedButtonTheme: OutlinedButtonThemeData(
        style: ButtonStyle(
          foregroundColor: WidgetStatePropertyAll(hollow.accent),
          side: WidgetStatePropertyAll(
            BorderSide(color: hollow.accent.withValues(alpha: 0.5)),
          ),
          shape: WidgetStatePropertyAll(
            RoundedRectangleBorder(
              borderRadius: BorderRadius.circular(HollowRadius.md),
            ),
          ),
          textStyle: WidgetStatePropertyAll(HollowTypography.label),
          padding: const WidgetStatePropertyAll(
            EdgeInsets.symmetric(
              horizontal: HollowSpacing.lg,
              vertical: HollowSpacing.sm,
            ),
          ),
        ),
      ),
      textButtonTheme: TextButtonThemeData(
        style: ButtonStyle(
          foregroundColor: WidgetStatePropertyAll(hollow.accent),
          textStyle: WidgetStatePropertyAll(HollowTypography.label),
        ),
      ),
      iconButtonTheme: IconButtonThemeData(
        style: ButtonStyle(
          foregroundColor: WidgetStatePropertyAll(hollow.textSecondary),
        ),
      ),

      dialogTheme: DialogThemeData(
        backgroundColor: hollow.overlay,
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(HollowRadius.lg),
        ),
        titleTextStyle: ink(HollowTypography.heading, hollow.textPrimary),
        contentTextStyle: ink(HollowTypography.body, hollow.textPrimary),
      ),

      snackBarTheme: SnackBarThemeData(
        backgroundColor: hollow.overlay,
        contentTextStyle: ink(HollowTypography.body, hollow.textPrimary),
        shape: RoundedRectangleBorder(
          borderRadius: BorderRadius.circular(HollowRadius.md),
        ),
        behavior: SnackBarBehavior.floating,
      ),

      // Hover only: no long-press tooltips on touch, a control explains
      // itself (Material ones still ride in the date and time pickers).
      tooltipTheme: TooltipThemeData(
        triggerMode: TooltipTriggerMode.manual,
        decoration: BoxDecoration(
          color: hollow.overlay,
          borderRadius: BorderRadius.circular(HollowRadius.md),
          border: Border.all(color: hollow.border),
        ),
        textStyle: HollowTypography.bodySmall.copyWith(
          color: hollow.textPrimary,
        ),
      ),

      scrollbarTheme: ScrollbarThemeData(
        thumbColor: WidgetStatePropertyAll(
          hollow.textSecondary.withValues(alpha: 0.3),
        ),
        radius: const Radius.circular(HollowRadius.xs),
        thickness: const WidgetStatePropertyAll(6),
      ),

      extensions: [hollow],
    );
  }
}
