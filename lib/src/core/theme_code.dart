import 'package:flutter/foundation.dart' show immutable;
import 'package:flutter/widgets.dart' show StringCharacters;
import 'package:hollow/src/theme/custom_theme.dart';

/// Longest theme name, in characters a person sees.
const int kMaxThemeNameLength = 24;

/// Longest theme name in code points. One seen character can hold any number of
/// them (skin tones, voicing marks), so [kMaxThemeNameLength] alone bounds
/// neither the width of a name nor the length of its share line.
const int kMaxThemeNameCodePoints = 64;

/// Longest text the "Add a theme" field takes: a line somebody copied out of a
/// chat, never a document.
const int kMaxThemeCodeInput = 400;

const String kDefaultThemeName = 'My theme';

// Control, format (bidi marks, zero widths), private, lone surrogate and
// unassigned code points, line separators, and the letters and marks that draw
// nothing: a name built from them is blank or reorders the text beside it.
final _invisible = RegExp(
  r'[\p{C}\p{Zl}\p{Zp}\u034F\u115F\u1160\u17B4\u17B5\u180B-\u180F\u2800'
  r'\u3164\uFE00-\uFE0F\uFFA0\uFFFC\u{13441}\u{13442}\u{16FE4}\u{1D159}'
  r'\u{E0100}-\u{E01EF}]',
  unicode: true,
);
final _space = RegExp(r'\s');
final _mark = RegExp(r'\p{M}', unicode: true);
// The lint knows no emoji properties; the engine does.
// ignore: valid_regexps
final _pictograph = RegExp(r'\p{Extended_Pictographic}', unicode: true);
final _keycapBase = RegExp(r'[0-9#*]');

const _zwnj = 0x200C, _zwj = 0x200D;
const _emojiForm = 0xFE0F, _keycap = 0x20E3;

// A real script stacks two or three marks on a letter; more is there to spill
// over the rows above and below.
const _maxMarks = 3;

/// [raw] as a theme's name: visible plain text on one line, at most
/// [kMaxThemeNameLength] characters and [kMaxThemeNameCodePoints] code points,
/// '' when nothing is left. Every name goes through here, typed, pasted or
/// read back from the store.
String cleanThemeName(String raw) {
  final runes = raw.runes.toList();
  final out = StringBuffer();
  // The last code point kept, null at the start and after a space.
  int? last;
  int? joiner;
  var space = false;
  var marks = 0;
  var drawn = false;
  for (var i = 0; i < runes.length; i++) {
    final rune = runes[i];
    final char = String.fromCharCode(rune);
    if (rune == _zwj || rune == _zwnj) {
      // Joined emoji, Persian and Indic words need theirs; it stays only
      // between two code points that are kept.
      if (last != null) joiner ??= rune;
      continue;
    }
    if (rune == _emojiForm) {
      final before = last == null ? '' : String.fromCharCode(last);
      final keycap = i + 1 < runes.length &&
          runes[i + 1] == _keycap &&
          _keycapBase.hasMatch(before);
      if (keycap || _pictograph.hasMatch(before)) {
        out.writeCharCode(rune);
        last = rune;
      }
      continue;
    }
    if (rune != 0xFEFF && _space.hasMatch(char)) {
      space = out.isNotEmpty;
      last = joiner = null;
      marks = 0;
      continue;
    }
    if (_invisible.hasMatch(char)) continue;
    if (_mark.hasMatch(char)) {
      if (++marks > _maxMarks) continue;
    } else {
      marks = 0;
      drawn = true;
    }
    if (space) out.write(' ');
    if (joiner != null) out.writeCharCode(joiner);
    out.writeCharCode(rune);
    last = rune;
    joiner = null;
    space = false;
  }
  // Marks with no letter under them read as an empty name.
  if (!drawn) return '';

  final name = StringBuffer();
  var room = kMaxThemeNameCodePoints;
  for (final char in out.toString().characters.take(kMaxThemeNameLength)) {
    room -= char.runes.length;
    if (room < 0) break;
    name.write(char);
  }
  return name.toString().trimRight();
}

/// `RRGGBB-RRGGBB-RRGGBB-RRGGBB`: background, panels, text, accent. Both the
/// share code's body and the saved form.
String encodeThemePicks(ThemePicks picks) =>
    ThemeRole.values.map((r) => colorHex(picks[r])).join('-');

final _body = RegExp(r'^[0-9A-Fa-f]{6}(?:-[0-9A-Fa-f]{6}){3}$');

/// The picks [encodeThemePicks] wrote, or null for anything else.
ThemePicks? decodeThemePicks(String body) {
  if (!_body.hasMatch(body)) return null;
  final c = [
    for (final part in body.split('-'))
      colorOfHex(part),
  ];
  return ThemePicks(background: c[0], panels: c[1], text: c[2], accent: c[3]);
}

/// The line people share: the name as plain text, then the code.
String themeShareLine(String name, ThemePicks picks) {
  // A name that carries a code of its own would make the line hold two, and
  // taking one out can close the gap around another.
  var plain = cleanThemeName(name);
  for (var before = ''; before != plain;) {
    before = plain;
    plain = cleanThemeName(plain.replaceAll(RegExp('HT[0-9]+-'), ''));
  }
  final code = 'HT1-${encodeThemePicks(picks)}';
  return plain.isEmpty ? code : '$plain $code';
}

enum ThemeCodeProblem {
  /// Nothing typed yet.
  empty,

  /// No theme code in the text, or a broken one.
  none,

  /// More than one code: which one was meant is a guess.
  several,

  /// A code from a newer Hollow.
  newer,
}

/// What a pasted line holds: a theme, or why it holds none.
@immutable
class ThemeCodeResult {
  /// The name on the code's line, '' when there is none.
  final String name;
  final ThemePicks? picks;
  final ThemeCodeProblem? problem;

  const ThemeCodeResult.found(this.name, ThemePicks this.picks)
      : problem = null;

  const ThemeCodeResult.problem(ThemeCodeProblem this.problem)
      : name = '',
        picks = null;
}

// A word of its own, ASCII only: nothing glued to it, so a link that ends in a
// code is no code.
final _anyCode = RegExp(r'(?<!\S)HT([0-9]{1,3})-(\S*)');

/// Reads the ONE theme code in [input], text that came from another person.
/// It never opens, fetches or follows anything: a code is 31 ASCII characters
/// and the rest of its line is a name.
ThemeCodeResult parseThemeCode(String input) {
  if (input.trim().isEmpty) {
    return const ThemeCodeResult.problem(ThemeCodeProblem.empty);
  }
  if (input.length > kMaxThemeCodeInput) {
    return const ThemeCodeResult.problem(ThemeCodeProblem.none);
  }
  final codes = _anyCode.allMatches(input).toList();
  if (codes.isEmpty) {
    return const ThemeCodeResult.problem(ThemeCodeProblem.none);
  }
  if (codes.length > 1) {
    return const ThemeCodeResult.problem(ThemeCodeProblem.several);
  }
  final code = codes.single;
  if (code[1] != '1') {
    // Only a higher number is a newer Hollow; HT0 and HT01 never existed.
    final newer = !code[1]!.startsWith('0');
    return ThemeCodeResult.problem(
        newer ? ThemeCodeProblem.newer : ThemeCodeProblem.none);
  }
  final picks = decodeThemePicks(code[2]!);
  if (picks == null) {
    return const ThemeCodeResult.problem(ThemeCodeProblem.none);
  }
  final before = input.substring(0, code.start);
  final line = before.substring(before.lastIndexOf(RegExp(r'[\r\n]')) + 1);
  return ThemeCodeResult.found(cleanThemeName(line), picks);
}
