import 'dart:convert';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';

/// Every colour of Dark and Light, custom hues included, to the last bit of
/// each channel: custom themes (#156) are built beside them and must never
/// move them. A deliberate change of a token rewrites the fixture with
/// `HOLLOW_THEME_PIN=write flutter test test/theme_pin_test.dart`.
const _fixture = 'test/fixtures/theme_pins.json';

String _bits(Color c) => [c.a, c.r, c.g, c.b].map((v) => '$v').join(' ');

Map<String, String> _tokens(HollowTheme t) => {
      'background': _bits(t.background),
      'surface': _bits(t.surface),
      'elevated': _bits(t.elevated),
      'overlay': _bits(t.overlay),
      'hover': _bits(t.hover),
      'scrim': _bits(t.scrim),
      'accent': _bits(t.accent),
      'accentHover': _bits(t.accentHover),
      'accentMuted': _bits(t.accentMuted),
      'accentText': _bits(t.accentText),
      'focusRing': _bits(t.focusRing),
      'textPrimary': _bits(t.textPrimary),
      'textSecondary': _bits(t.textSecondary),
      'textTertiary': _bits(t.textTertiary),
      'textOnAccent': _bits(t.textOnAccent),
      'textOnError': _bits(t.textOnError),
      'border': _bits(t.border),
      'error': _bits(t.error),
      'errorFill': _bits(t.errorFill),
      'success': _bits(t.success),
      'successSoft': _bits(t.successSoft),
      'warning': _bits(t.warning),
      for (var i = 0; i < t.categorical.length; i++)
        'categorical$i': _bits(t.categorical[i]),
      'radii': '${t.radiusXs} ${t.radiusMd} ${t.radiusLg} ${t.radiusXl}',
    };

String _style(TextStyle? t) => [
      _bits(t!.color!),
      t.fontSize,
      t.fontWeight?.value,
      t.height,
      t.letterSpacing,
      t.fontFamily,
      t.fontFeatures,
      t.decoration,
    ].join(' ');

String _side(BorderSide s) => '${_bits(s.color)} ${s.width} ${s.style.name}';

String _corners(BorderRadiusGeometry r) => '$r';

String _input(InputBorder? b) {
  final o = b! as OutlineInputBorder;
  return '${_side(o.borderSide)} ${_corners(o.borderRadius)}';
}

String _shape(ShapeBorder? b) {
  final o = b! as RoundedRectangleBorder;
  return '${_side(o.side)} ${_corners(o.borderRadius)}';
}

/// A button's colours, edge, corners, text and padding at rest.
String _button(ButtonStyle? style) {
  const rest = <WidgetState>{};
  final s = style!;
  final back = s.backgroundColor?.resolve(rest);
  final ink = s.foregroundColor?.resolve(rest);
  final side = s.side?.resolve(rest);
  final text = s.textStyle?.resolve(rest);
  return [
    back == null ? '-' : _bits(back),
    ink == null ? '-' : _bits(ink),
    side == null ? '-' : _side(side),
    s.shape == null ? '-' : _shape(s.shape!.resolve(rest)),
    text == null ? '-' : _style(text),
    '${s.padding?.resolve(rest)}',
  ].join(' | ');
}

/// The Material side: every value `HollowThemeData.of` sets, and what a stock
/// widget under the theme picks up from them.
Map<String, String> _material(ThemeData d) => {
      'brightness': d.brightness.name,
      'scaffold': _bits(d.scaffoldBackgroundColor),
      'canvas': _bits(d.canvasColor),
      'primary': _bits(d.colorScheme.primary),
      'onPrimary': _bits(d.colorScheme.onPrimary),
      'tertiary': _bits(d.colorScheme.tertiary),
      'secondaryContainer': _bits(d.colorScheme.secondaryContainer),
      'csSurface': _bits(d.colorScheme.surface),
      'onSurface': _bits(d.colorScheme.onSurface),
      'csError': _bits(d.colorScheme.error),
      'onError': _bits(d.colorScheme.onError),
      'displayLarge': _bits(d.textTheme.displayLarge!.color!),
      'headlineMedium': _bits(d.textTheme.headlineMedium!.color!),
      'titleMedium': _bits(d.textTheme.titleMedium!.color!),
      'bodyLarge': _bits(d.textTheme.bodyLarge!.color!),
      'bodyMedium': _bits(d.textTheme.bodyMedium!.color!),
      'bodySmall': _bits(d.textTheme.bodySmall!.color!),
      'labelLarge': _bits(d.textTheme.labelLarge!.color!),
      'labelSmall': _bits(d.textTheme.labelSmall!.color!),
      'dialogTitle': _bits(d.dialogTheme.titleTextStyle!.color!),
      'dialogBody': _bits(d.dialogTheme.contentTextStyle!.color!),
      'snackBody': _bits(d.snackBarTheme.contentTextStyle!.color!),
      'divider': _bits(d.dividerTheme.color!),
      'dividerSize': '${d.dividerTheme.thickness} ${d.dividerTheme.space}',
      'inputFill': _bits(d.inputDecorationTheme.fillColor!),
      'inputBorder': _input(d.inputDecorationTheme.border),
      'inputEnabled': _input(d.inputDecorationTheme.enabledBorder),
      'inputFocused': _input(d.inputDecorationTheme.focusedBorder),
      'inputPadding': '${d.inputDecorationTheme.contentPadding}',
      'inputHint': _style(d.inputDecorationTheme.hintStyle),
      'inputLabel': _style(d.inputDecorationTheme.labelStyle),
      'inputFilled': '${d.inputDecorationTheme.filled}',
      'secondary': _bits(d.colorScheme.secondary),
      'onSecondary': _bits(d.colorScheme.onSecondary),
      'filledButton': _button(d.filledButtonTheme.style),
      'outlinedButton': _button(d.outlinedButtonTheme.style),
      'textButton': _button(d.textButtonTheme.style),
      'iconButton': _button(d.iconButtonTheme.style),
      'dialogFill': _bits(d.dialogTheme.backgroundColor!),
      'dialogShape': _shape(d.dialogTheme.shape),
      'snackFill': _bits(d.snackBarTheme.backgroundColor!),
      'snackShape': _shape(d.snackBarTheme.shape),
      'snackBehavior': '${d.snackBarTheme.behavior?.name}',
      'tooltipText': _style(d.tooltipTheme.textStyle),
      'tooltipFill': () {
        final box = d.tooltipTheme.decoration! as BoxDecoration;
        return '${_bits(box.color!)} ${_side((box.border! as Border).top)} '
            '${_corners(box.borderRadius!)}';
      }(),
      'tooltipTrigger': '${d.tooltipTheme.triggerMode?.name}',
      'scrollbarThumb':
          _bits(d.scrollbarTheme.thumbColor!.resolve(const {})!),
      'scrollbarSize': '${d.scrollbarTheme.radius} '
          '${d.scrollbarTheme.thickness!.resolve(const {})}',
      for (final (name, style) in [
        ('displayLarge', d.textTheme.displayLarge),
        ('headlineMedium', d.textTheme.headlineMedium),
        ('titleMedium', d.textTheme.titleMedium),
        ('bodyLarge', d.textTheme.bodyLarge),
        ('bodyMedium', d.textTheme.bodyMedium),
        ('bodySmall', d.textTheme.bodySmall),
        ('labelLarge', d.textTheme.labelLarge),
        ('labelSmall', d.textTheme.labelSmall),
        ('dialogTitle', d.dialogTheme.titleTextStyle),
        ('dialogBody', d.dialogTheme.contentTextStyle),
        ('snackBody', d.snackBarTheme.contentTextStyle),
      ])
        '${name}Style': _style(style),
    };

Map<String, Map<String, String>> _all() => {
      for (final (name, data) in [
        ('dark', HollowThemeData.dark()),
        ('light', HollowThemeData.light()),
        for (final h in [0.0, 33.5, 60.0, 120.0, 168.0, 200.0, 240.0, 300.0])
          ...[
            ('dark@$h', HollowThemeData.dark(accentHue: h)),
            ('light@$h', HollowThemeData.light(accentHue: h)),
          ],
      ])
        name: {
          ..._tokens(data.extension<HollowTheme>()!),
          ..._material(data),
        },
    };

void main() {
  test('Dark and Light keep every token to the bit, custom hues included', () {
    final now = _all();
    final file = File(_fixture);
    if (Platform.environment['HOLLOW_THEME_PIN'] == 'write') {
      file
        ..parent.createSync(recursive: true)
        ..writeAsStringSync(
            '${const JsonEncoder.withIndent(' ').convert(now)}\n');
      return;
    }
    final pinned =
        (jsonDecode(file.readAsStringSync()) as Map).cast<String, dynamic>();
    expect(now.keys, unorderedEquals(pinned.keys));
    for (final e in now.entries) {
      expect(e.value, pinned[e.key], reason: e.key);
    }
  });
}
