import 'package:flutter/material.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/theme/custom_theme.dart';

const _code = 'HT1-16181F-221A2E-EDEAF2-FFB454';
const _picks = ThemePicks(
  background: Color(0xFF16181F),
  panels: Color(0xFF221A2E),
  text: Color(0xFFEDEAF2),
  accent: Color(0xFFFFB454),
);

void main() {
  group('a shared line', () {
    test('is the name and a 31 character code, and reads back', () {
      final line = themeShareLine('Night train', _picks);
      expect(line, 'Night train $_code');
      expect(_code, hasLength(31));
      final read = parseThemeCode(line);
      expect(read.name, 'Night train');
      expect(read.picks, _picks);
      expect(read.problem, isNull);
    });

    test('reads out of a copied message, name from its own line only', () {
      final read = parseThemeCode('try this one!\nNight train $_code\nbye');
      expect(read.name, 'Night train');
      expect(read.picks, _picks);
    });

    test('works with no name and in lower case hex', () {
      final read = parseThemeCode(_code.toLowerCase().replaceFirst('ht1', 'HT1'));
      expect(read.name, '');
      expect(read.picks, _picks);
    });

    test('never holds two codes, whatever the theme is called', () {
      final line = themeShareLine('a HT1-000000 $_code', _picks);
      expect(parseThemeCode(line).problem, isNull);
      expect(parseThemeCode(line).picks, _picks);
      // Taking a code out of these leaves another one behind.
      for (final name in [
        'HTHT1-1-a',
        'my HTHT2-9- x',
        'HTHTHT1-1-1-z',
        'H\u200BT1-a',
        'HT1-',
        'HT1- x',
      ]) {
        final read = parseThemeCode(themeShareLine(name, _picks));
        expect(read.problem, isNull, reason: name);
        expect(read.picks, _picks, reason: name);
      }
    });

    test('of the longest name still fits what a paste may be', () {
      for (final longest in ['🇵🇱' * 40, '👨‍👩‍👧' * 40, '\u1100' * 400]) {
        final line = themeShareLine(cleanThemeName(longest), _picks);
        expect(line.length, lessThan(kMaxThemeCodeInput));
        expect(parseThemeCode(line).picks, _picks);
      }
    });
  });

  group('a pasted text is refused', () {
    void refused(String text, ThemeCodeProblem why) {
      final read = parseThemeCode(text);
      expect(read.problem, why, reason: text);
      expect(read.picks, isNull, reason: text);
      expect(read.name, '', reason: text);
    }

    test('with no code or a broken one', () {
      refused('  \n ', ThemeCodeProblem.empty);
      for (final bad in [
        'hello',
        'HT1-',
        'HT1-16181F-221A2E-EDEAF2',
        '$_code-000000',
        '${_code}0',
        '$_code.',
        _code.replaceFirst('16181F', '16181G'),
        _code.replaceFirst('-', '_'),
        // Digits and letters of other alphabets.
        _code.replaceFirst('16181F', '１６１８１Ｆ'),
        _code.replaceFirst('16181F', '٠٠٠٠٠٠'),
        _code.replaceFirst('HT1', 'ht1'),
        _code.replaceFirst('HT1', 'НT1'),
        'HT01${_code.substring(3)}',
        'HT0${_code.substring(3)}',
      ]) {
        refused(bad, ThemeCodeProblem.none);
      }
    });

    test('when the code is part of a link or another word', () {
      refused('https://example.com/$_code', ThemeCodeProblem.none);
      refused('hollow://theme?c=$_code', ThemeCodeProblem.none);
      refused('x$_code', ThemeCodeProblem.none);
    });

    test('with two codes', () {
      refused('A $_code B $_code', ThemeCodeProblem.several);
      refused('A $_code\nB HT2-x', ThemeCodeProblem.several);
    });

    test('from a newer Hollow, and says so', () {
      refused('Aurora HT2-anything', ThemeCodeProblem.newer);
      refused('Aurora HT12-16181F', ThemeCodeProblem.newer);
    });

    test('past the length cap, code or not', () {
      refused('${'a' * kMaxThemeCodeInput} $_code', ThemeCodeProblem.none);
    });
  });

  group('a name from another person', () {
    test('loses what cannot be seen or turns text around', () {
      expect(cleanThemeName('\u202Eevil\u202C\u200B name\u0007'), 'evil name');
      expect(cleanThemeName('\u2066a\u2069\uFEFFb'), 'ab');
      expect(cleanThemeName('\u200B\u3164\u2800\u00AD\u{E0041}'), '');
      expect(cleanThemeName('a\u{E0101}\uFE0Fb\uE000'), 'ab');
    });

    test('is one line with single spaces', () {
      expect(cleanThemeName('  Night \t\u00A0\u3000 train\n'), 'Night train');
    });

    test('stops at 24 characters without cutting one in half', () {
      final flags = '🇵🇱' * 30;
      final cut = cleanThemeName(flags);
      expect(cut.characters.length, kMaxThemeNameLength);
      expect(cut, '🇵🇱' * kMaxThemeNameLength);
      expect(cleanThemeName('${'a' * 23} b'), 'a' * 23,
          reason: 'no trailing space at the cut');
    });

    test('is bounded in code points where one character has no end', () {
      for (final raw in [
        '\u{1F44D}${'\u{1F3FB}' * 150}',
        '\u1100' * 300,
        '\uFF76${'\uFF9E' * 300}',
        'ok \u{1F44D}${'\u{1F3FB}' * 150}',
        '👨‍👩‍👧‍👦' * 24,
      ]) {
        expect(parseThemeCode('$raw $_code').name.runes.length,
            lessThanOrEqualTo(kMaxThemeNameCodePoints));
        expect(cleanThemeName(raw).runes.length,
            lessThanOrEqualTo(kMaxThemeNameCodePoints));
      }
      expect(cleanThemeName('ok \u{1F44D}${'\u{1F3FB}' * 150}'), 'ok');
      // Cut between two people, never inside one.
      expect(cleanThemeName('👨‍👩‍👧‍👦' * 24), '👨‍👩‍👧‍👦' * 9);
    });

    test('is empty when nothing in it can be seen', () {
      for (final blank in [
        '\u{1D159}',
        '\u{13441}\u{13442}',
        '\u{16FE4}',
        '\uFFFC',
        '\u0301',
        '\u20DD \u0301',
        '\u200D\u200C\uFE0F',
        ' \u200D ',
      ]) {
        expect(cleanThemeName(blank), '', reason: blank.runes.join(' '));
      }
      expect(cleanThemeName('a\u{1D159}b'), 'ab');
    });

    test('cannot pile marks over the rows around it', () {
      final zalgo = 'a${'\u0301' * 200}b';
      expect(cleanThemeName(zalgo), 'a${'\u0301' * 3}b');
      // A joiner between two marks does not start the count again.
      final joined = 'a${'\u0301\u200D' * 200}b';
      expect(RegExp('\u0301').allMatches(cleanThemeName(joined)), hasLength(3));
    });

    test('keeps the joiners that shape a word or an emoji', () {
      for (final name in [
        '👨‍👩‍👧',
        '❤️',
        '❤️‍🔥 night',
        '👩🏽‍🚀',
        '1️⃣ two',
        'می‌خواهم',
        'ক্‍ষ',
        'র‍্যা',
      ]) {
        expect(cleanThemeName(name), name);
      }
    });

    test('keeps no joiner that joins nothing', () {
      expect(cleanThemeName('\u200Da\u200C \u200Db\u200D'), 'a b');
      expect(cleanThemeName('a\u200D\u200D\u200Db'), 'a\u200Db');
      expect(cleanThemeName('a\u200D\uFE0Fb'), 'a\u200Db');
    });

    test('keeps other scripts and emoji', () {
      for (final name in ['Nocny pociąg', '夜行列車', 'رحلة', 'ভোর', 'Night 🚂']) {
        expect(cleanThemeName(name), name);
      }
    });
  });
}
