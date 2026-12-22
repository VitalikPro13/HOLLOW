import 'dart:convert';
import 'dart:math' as math;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/theme/contrast.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';

const _night = ThemePicks(
  background: Color(0xFF16181F),
  panels: Color(0xFF221A2E),
  text: Color(0xFFEDEAF2),
  accent: Color(0xFFFFB454),
);
const _paper = ThemePicks(
  background: Color(0xFFF3F1EC),
  panels: Color(0xFFE6E2D9),
  text: Color(0xFF26241F),
  accent: Color(0xFF33548C),
);

/// One device's settings, shared by the notifiers of a [_launch].
class _Store {
  final Map<String, String> values = {};
  final List<String> writes = [];
  bool readsFail = false;
  String? failOn;
  String? failOnce;
  void Function()? onWrite;

  String? read(String key) {
    if (readsFail) throw 'Message store is not open';
    return values[key];
  }

  void write(String key, String value) {
    if (key == failOn) throw 'disk full';
    if (key == failOnce) {
      failOnce = null;
      throw 'disk full';
    }
    writes.add(key);
    values[key] = value;
    onWrite?.call();
  }
}

class _Themes extends CustomThemesNotifier {
  _Themes(this.store);
  final _Store store;
  @override
  Future<String?> readSetting(String key) async => store.read(key);
  @override
  Future<void> writeSetting(String key, String value) async =>
      store.write(key, value);
}

class _Mode extends ThemeModeNotifier {
  _Mode(this.store);
  final _Store store;
  @override
  Future<void> load() async =>
      show(store.read('theme_mode') == 'light' ? ThemeMode.light : ThemeMode.dark);
  @override
  Future<void> setMode(ThemeMode mode) async {
    show(mode);
    store.write('theme_mode', mode.name);
  }
}

class _Hue extends AccentHueNotifier {
  @override
  Future<void> setHue(double hue) async => show(hue);
}

/// A started app on [store], its settings read as `_bootstrap` reads them.
Future<ProviderContainer> _launch(_Store store) async {
  final c = ProviderContainer(overrides: [
    customThemesProvider.overrideWith(() => _Themes(store)),
    themeModeProvider.overrideWith(() => _Mode(store)),
    accentHueProvider.overrideWith(_Hue.new),
  ]);
  addTearDown(c.dispose);
  await c.read(themeModeProvider.notifier).load();
  await c.read(customThemesProvider.notifier).load();
  return c;
}

void main() {
  test('a theme in use survives a restart, and an older build gets its mode',
      () async {
    final store = _Store();
    var c = await _launch(store);
    await c.read(customThemesProvider.notifier).add('Paper', _paper);
    expect(c.read(themeInUseProvider).dark, isFalse);
    expect(store.values['theme_mode'], 'light',
        reason: 'what a build without custom themes reads');

    c = await _launch(store);
    final inUse = c.read(themeInUseProvider);
    expect(inUse.isFixed, isFalse);
    expect(inUse.hollow.background, _paper.background);
    expect(inUse.data.brightness, Brightness.light);
    expect(c.read(customThemesProvider).saved.single.name, 'Paper');
  });

  test('a built-in theme survives a restart too', () async {
    final store = _Store();
    await (await _launch(store))
        .read(customThemesProvider.notifier)
        .use('b:sand');
    final c = await _launch(store);
    expect(c.read(themeInUseProvider).key, 'b:sand');
    expect(c.read(themeInUseProvider).dark, isFalse);
  });

  test('Dark and Light are the same themes as before, with their hue',
      () async {
    final c = await _launch(_Store());
    expect(c.read(themeInUseProvider).hollow.accentText,
        HollowTheme.dark().accentText);
    c.read(accentHueProvider.notifier).show(240);
    expect(c.read(themeInUseProvider).hollow.accentText,
        HollowTheme.darkWithHue(240).accentText);
    expect(c.read(mediaThemeProvider).accentText,
        HollowTheme.darkWithHue(240).accentText);
    await c.read(customThemesProvider.notifier).useFixed(ThemeMode.light);
    expect(c.read(themeInUseProvider).hollow.accentText,
        HollowTheme.lightWithHue(240).accentText);
    expect(c.read(accentHueInUseProvider), 240);
  });

  test('a custom theme ignores the hue bar and brings its own accent',
      () async {
    final c = await _launch(_Store());
    await c.read(customThemesProvider.notifier).add('Night', _night);
    c.read(accentHueProvider.notifier).show(240);
    expect(c.read(themeInUseProvider).hollow.accent, _night.accent);
    expect(c.read(mediaThemeProvider).accent, _night.accent);
    expect(c.read(mediaThemeProvider).background,
        HollowTheme.dark().background);
    expect(c.read(accentHueInUseProvider),
        HSLColor.fromColor(_night.accent).hue);
    await c.read(customThemesProvider.notifier).add(
        'Grey',
        ThemePicks(
            background: _night.background,
            panels: _night.panels,
            text: _night.text,
            accent: const Color(0xFFB0B0B0)));
    expect(c.read(accentHueInUseProvider), isNull);
  });

  test('over a picture an own accent stands out, the hue bar\'s is as picked',
      () async {
    final c = await _launch(_Store());
    final themes = c.read(customThemesProvider.notifier);
    double worst() {
      final media = c.read(mediaThemeProvider);
      return [
        media.background,
        media.surface,
        media.elevated,
        media.overlay,
        media.hover,
      ].map((s) => Contrast.ratio(media.accent, s)).reduce(math.min);
    }

    // A pale theme with a near black accent: 1.01:1 on Dark's canvas as is.
    await themes.add('Ink', parseThemeCode('HT1-5CBEF2-F0A711-BF6E16-220B28').picks!);
    expect(worst(), greaterThanOrEqualTo(3));
    expect(Contrast.ratio(c.read(mediaThemeProvider).textOnAccent,
        c.read(mediaThemeProvider).accent), greaterThanOrEqualTo(4.5));
    // A selected row's fill is the lifted accent too, not the one it replaced.
    final lifted = c.read(mediaThemeProvider);
    expect(lifted.accentMuted,
        lifted.accent.withValues(alpha: lifted.accentMuted.a));
    await themes.add('Night', _night);
    expect(c.read(mediaThemeProvider).accent, _night.accent);

    // Deep blue is under 3:1 too, and stays as it always was.
    await themes.useFixed(ThemeMode.dark);
    c.read(accentHueProvider.notifier).show(240);
    expect(worst(), lessThan(3));
    expect(c.read(mediaThemeProvider).accent,
        HollowTheme.darkWithHue(240).accent);
  });

  test('deleting the theme in use falls back to its side', () async {
    final store = _Store();
    final c = await _launch(store);
    final themes = c.read(customThemesProvider.notifier);
    await themes.add('Paper', _paper);
    final id = c.read(customThemesProvider).saved.single.id;
    await themes.delete(id);
    expect(c.read(themeInUseProvider).isFixed, isTrue);
    expect(c.read(themeInUseProvider).dark, isFalse);
    expect(c.read(customThemesProvider).saved, isEmpty);
    expect(store.values['active_theme'], '');
  });

  test('an active theme that is gone falls back to Dark or Light', () async {
    final store = _Store()
      ..values.addAll({'active_theme': 'u:gone', 'theme_mode': 'light'});
    final c = await _launch(store);
    expect(c.read(themeInUseProvider).isFixed, isTrue);
    expect(c.read(themeInUseProvider).dark, isFalse);
    store.values['active_theme'] = 'b:from_a_newer_build';
    expect((await _launch(store)).read(themeInUseProvider).isFixed, isTrue);
  });

  test('editing the theme in use moves the app, another one does not',
      () async {
    final c = await _launch(_Store());
    final themes = c.read(customThemesProvider.notifier);
    await themes.add('Night', _night);
    final id = c.read(customThemesProvider).saved.single.id;
    await themes.update(id, 'Day', _paper);
    expect(c.read(themeInUseProvider).dark, isFalse);
    expect(c.read(themeModeProvider), ThemeMode.light);
    await themes.useFixed(ThemeMode.dark);
    await themes.update(id, 'Day', _paper);
    expect(c.read(themeInUseProvider).isFixed, isTrue);
    expect(c.read(themeInUseProvider).dark, isTrue);
  });

  test('a copy sits after its original and is not put in use', () async {
    final c = await _launch(_Store());
    final themes = c.read(customThemesProvider.notifier);
    await themes.add('Blueberry pie with cream', _night);
    await themes.add('Paper', _paper);
    await themes.duplicate(c.read(customThemesProvider).saved.first);
    final saved = c.read(customThemesProvider).saved;
    expect(saved.map((t) => t.name),
        ['Blueberry pie with cream', 'Blueberry pie with copy', 'Paper']);
    expect(saved.map((t) => t.id).toSet(), hasLength(3));
    expect(c.read(themeInUseProvider).key, saved.last.key);
  });

  test('the list is capped', () async {
    final c = await _launch(_Store());
    final themes = c.read(customThemesProvider.notifier);
    for (var i = 0; i < kMaxSavedThemes; i++) {
      await themes.add('T$i', _night);
    }
    expect(themes.isFull, isTrue);
    await expectLater(themes.add('one more', _night), throwsStateError);
    expect(c.read(customThemesProvider).saved, hasLength(kMaxSavedThemes));
  });

  group('a save that fails', () {
    for (final key in ['custom_themes', 'active_theme', 'theme_mode']) {
      test('on $key puts the old theme back and says so', () async {
        final store = _Store();
        final c = await _launch(store);
        store.failOn = key;
        await expectLater(
            c.read(customThemesProvider.notifier).add('Paper', _paper),
            throwsA('disk full'));
        expect(c.read(themeInUseProvider).isFixed, isTrue);
        expect(c.read(themeInUseProvider).dark, isTrue);
        expect(c.read(customThemesProvider).saved, isEmpty);

        // Nothing half written: the next start opens on the same theme.
        store.failOn = null;
        final next = await _launch(store);
        expect(next.read(themeInUseProvider).isFixed, isTrue);
        expect(next.read(themeInUseProvider).dark, isTrue);
        expect(next.read(customThemesProvider).saved, isEmpty);
      });

      test('on $key leaves the theme in use for the next start', () async {
        final store = _Store();
        final c = await _launch(store);
        final themes = c.read(customThemesProvider.notifier);
        await themes.add('Night', _night);
        final before = Map.of(store.values);
        store.failOn = key;
        await expectLater(themes.add('Paper', _paper), throwsA('disk full'));
        store.failOn = null;
        expect(store.values, before);
        final next = await _launch(store);
        expect(next.read(themeInUseProvider).hollow.background,
            _night.background);
        expect(next.read(customThemesProvider).saved.single.name, 'Night');
      });
    }

    test('stopped part way through never opens on a side nobody chose',
        () async {
      final store = _Store();
      final c = await _launch(store);
      final stages = <Map<String, String>>[];
      store.onWrite = () => stages.add(Map.of(store.values));
      await c.read(customThemesProvider.notifier).add('Paper', _paper);
      expect(stages, hasLength(3));
      for (final stage in stages) {
        final next = await _launch(_Store()..values.addAll(stage));
        final inUse = next.read(themeInUseProvider);
        expect(inUse.isFixed ? inUse.dark : !inUse.dark, isTrue,
            reason: '$stage');
      }
    });
  });

  test('a change waits for the one before it, which may still fail', () async {
    final store = _Store();
    final c = await _launch(store);
    final themes = c.read(customThemesProvider.notifier);
    store.failOnce = 'custom_themes';
    final first = themes.add('Paper', _paper);
    final second = themes.add('Night', _night);
    await expectLater(first, throwsA('disk full'));
    await second;
    expect(c.read(customThemesProvider).saved.map((t) => t.name), ['Night']);
    final next = await _launch(store);
    expect(next.read(customThemesProvider).saved.map((t) => t.name), ['Night']);
    expect(next.read(themeInUseProvider).dark, isTrue);
  });

  test('a list that could not be read is never written over', () async {
    final store = _Store();
    await (await _launch(store))
        .read(customThemesProvider.notifier)
        .add('Paper', _paper);
    final before = store.values['custom_themes'];

    store.readsFail = true;
    final c = ProviderContainer(overrides: [
      customThemesProvider.overrideWith(() => _Themes(store)),
      themeModeProvider.overrideWith(() => _Mode(store)),
    ]);
    addTearDown(c.dispose);
    final themes = c.read(customThemesProvider.notifier);
    await themes.load();
    await expectLater(themes.add('Night', _night), throwsA(anything));
    expect(store.values['custom_themes'], before);

    store.readsFail = false;
    await themes.add('Night', _night);
    expect(c.read(customThemesProvider).saved.map((t) => t.name),
        ['Paper', 'Night']);
  });

  group('a damaged list', () {
    String row(String id, {Object? name = 'Fine', Object? c}) =>
        jsonEncode({'id': id, 'name': name, 'c': c ?? encodeThemePicks(_night)});
    List<SavedTheme> read(String raw) =>
        CustomThemesNotifier.decodeSaved(raw).saved;

    test('loses only its damaged entries', () {
      final saved = read('[${[
        row('a'),
        '7',
        'null',
        '[]',
        '{}',
        row('b', c: 'zz'),
        row('c', c: 12),
        row('../d'),
        '{"id":5,"name":"x","c":"${encodeThemePicks(_night)}"}',
        row('a', name: 'same id again'),
        row('e', name: null),
        row('f', name: '\u202E${'long ' * 40}'),
      ].join(',')}]');
      expect(saved.map((t) => t.id), ['a', 'e', 'f']);
      expect(saved[1].name, kDefaultThemeName);
      expect(saved[2].name.characters.length,
          lessThanOrEqualTo(kMaxThemeNameLength));
      expect(saved[2].name, startsWith('long'));
      expect(saved.first.picks, _night);
    });

    test('that is no list at all reads as none', () {
      for (final raw in ['', 'x', '{', '{}', '"a"', 'null']) {
        expect(read(raw), isEmpty, reason: raw);
      }
      expect(CustomThemesNotifier.decodeSaved(null).saved, isEmpty);
    });

    test('never grows past the cap', () {
      expect(read('[${[for (var i = 0; i < 500; i++) row('t$i')].join(',')}]'),
          hasLength(kMaxSavedThemes));
    });

    test('keeps a newer build\'s entries through a save, never shown',
        () async {
      final newer = '{"id":"n1","name":"New","c":'
          '"${encodeThemePicks(_night)}-112233","font":{"size":3}}';
      final store = _Store()
        ..values.addAll({
          'custom_themes': '[${row('a')},$newer,7,null,"x",${row('b')}]',
          'active_theme': 'u:n1',
        });
      final c = await _launch(store);
      final themes = c.read(customThemesProvider.notifier);
      expect(c.read(customThemesProvider).saved.map((t) => t.id), ['a', 'b']);
      expect(c.read(themeInUseProvider).isFixed, isTrue);
      await themes.add('Paper', _paper);
      await themes.delete('a');
      final kept = jsonDecode(store.values['custom_themes']!) as List;
      expect(kept, hasLength(3));
      expect(kept, contains(equals(jsonDecode(newer))));

      final next = await _launch(store);
      expect(next.read(customThemesProvider).saved.map((t) => t.name),
          ['Fine', 'Paper']);
      await next.read(customThemesProvider.notifier).delete('b');
      expect(store.values['custom_themes'], contains('112233'));
    });

    test('keeps no more unread entries than there is room for', () {
      String odd(int i, [String pad = '']) => '{"id":"n$i","c":"new$pad"}';
      final read = CustomThemesNotifier.decodeSaved('[${[
        row('a'),
        '{"id":"big","c":"${'z' * 5000}"}',
        odd(0),
        odd(0),
        for (var i = 1; i < 500; i++) odd(i),
      ].join(',')}]');
      expect(read.saved.single.id, 'a');
      expect(read.unread, hasLength(kMaxSavedThemes));
      expect(jsonEncode(read.unread), isNot(contains('zzz')));
      expect((read.unread[1] as Map)['id'], 'n1', reason: 'one per id');
    });

    test('reads back what was written', () {
      const themes = [
        SavedTheme(id: 'a1', name: 'Night "train"', picks: _night),
        SavedTheme(id: 'b2', name: '夜行列車', picks: _paper),
      ];
      final back = read(CustomThemesNotifier.encodeSaved(themes));
      expect(back.map((t) => (t.id, t.name, t.picks)),
          themes.map((t) => (t.id, t.name, t.picks)));
    });
  });
}
