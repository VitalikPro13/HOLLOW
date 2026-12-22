import 'dart:convert';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';

/// Most themes of their own a person keeps: each is a tile on the page.
const int kMaxSavedThemes = 24;

const _kThemesKey = 'custom_themes';

/// '' = Dark or Light (`theme_mode` says which), `b:<key>` = a built-in,
/// `u:<id>` = one of the person's own.
const _kActiveKey = 'active_theme';

/// A theme a person made or added (#156). Local to the device.
@immutable
class SavedTheme {
  final String id;
  final String name;
  final ThemePicks picks;

  const SavedTheme({required this.id, required this.name, required this.picks});

  /// What [CustomThemesNotifier.use] takes.
  String get key => 'u:$id';
}

@immutable
class CustomThemes {
  final List<SavedTheme> saved;

  /// The key of the custom theme in use, '' for Dark or Light. It may name a
  /// theme that is gone; [picks] is then null and Dark or Light shows.
  final String active;

  const CustomThemes({this.saved = const [], this.active = ''});

  SavedTheme? savedByKey(String key) {
    for (final t in saved) {
      if (t.key == key) return t;
    }
    return null;
  }

  ThemePicks? picksOf(String key) {
    for (final t in kBuiltInThemes) {
      if ('b:${t.key}' == key) return t.picks;
    }
    return savedByKey(key)?.picks;
  }

  /// The four colours in use, null for Dark or Light.
  ThemePicks? get picks => picksOf(active);

  CustomThemes copyWith({List<SavedTheme>? saved, String? active}) =>
      CustomThemes(saved: saved ?? this.saved, active: active ?? this.active);
}

/// The saved themes and which one is in use. Loaded from `_bootstrap`: the
/// store opens after the first providers build (#58).
final customThemesProvider =
    NotifierProvider<CustomThemesNotifier, CustomThemes>(
        CustomThemesNotifier.new);

class CustomThemesNotifier extends Notifier<CustomThemes> {
  /// True once the stored list was read: a save before that would write a
  /// list without it.
  bool _loaded = false;

  /// Entries of the stored list this build cannot read, written back with
  /// every save.
  List<Object> _unread = const [];

  /// Reads and writes run in order on this chain.
  Future<void> _chain = Future<void>.value();

  @override
  CustomThemes build() => const CustomThemes();

  @visibleForTesting
  static String encodeSaved(List<SavedTheme> themes,
          [List<Object> unread = const []]) =>
      jsonEncode([
        for (final t in themes)
          {'id': t.id, 'name': t.name, 'c': encodeThemePicks(t.picks)},
        ...unread,
      ]);

  static final _id = RegExp(r'^[0-9a-z]{1,32}$');

  /// Longest entry kept unread, as JSON: a newer build's theme, not a dump.
  static const _maxUnread = 1024;

  /// The stored list. An entry this build cannot read is skipped, never the
  /// ones beside it, and comes back in `unread` as it was: a newer Hollow may
  /// have written it, and the next save would lose it (#156).
  @visibleForTesting
  static ({List<SavedTheme> saved, List<Object> unread}) decodeSaved(String? raw) {
    if (raw == null || raw.isEmpty) return (saved: const [], unread: const []);
    final Object? list;
    try {
      list = jsonDecode(raw);
    } on FormatException {
      return (saved: const [], unread: const []);
    }
    if (list is! List) return (saved: const [], unread: const []);
    final out = <SavedTheme>[];
    final unread = <Object>[];
    final seen = <String>{};
    for (final entry in list) {
      if (entry is! Map) continue;
      final id = entry['id'];
      if (id is! String || !_id.hasMatch(id) || seen.contains(id)) continue;
      final colours = entry['c'];
      final picks = colours is String ? decodeThemePicks(colours) : null;
      if (picks == null) {
        if (unread.length < kMaxSavedThemes &&
            jsonEncode(entry).length <= _maxUnread) {
          seen.add(id);
          unread.add(entry);
        }
        continue;
      }
      if (out.length >= kMaxSavedThemes) continue;
      seen.add(id);
      final rawName = entry['name'];
      final name = cleanThemeName(rawName is String ? rawName : '');
      out.add(SavedTheme(
          id: id, name: name.isEmpty ? kDefaultThemeName : name, picks: picks));
    }
    return (saved: out, unread: unread);
  }

  /// The stored values; tests override the pair to stand in for the store.
  @protected
  Future<String?> readSetting(String key) => storage_api.loadSetting(key: key);

  @protected
  Future<void> writeSetting(String key, String value) =>
      storage_api.saveSetting(key: key, value: value);

  Future<void> _enqueue(Future<void> Function() op) {
    final run = _chain.then((_) => op());
    _chain = run.catchError((Object _) {});
    return run;
  }

  Future<void> _read() async {
    final stored = decodeSaved(await readSetting(_kThemesKey));
    final active = await readSetting(_kActiveKey) ?? '';
    _unread = stored.unread;
    state = CustomThemes(saved: stored.saved, active: active);
    _loaded = true;
  }

  Future<void> load() => _enqueue(() async {
        try {
          await _read();
        } catch (e) {
          debugPrint('[HOLLOW] customThemes.load() failed: $e');
        }
      });

  /// Applies [next] at once and saves it; a failed save puts the old state
  /// back, on screen and in the store, and throws, so a theme never looks kept
  /// when it is not.
  Future<void> _change(
      ({CustomThemes themes, ThemeMode mode}) Function(CustomThemes now) next) {
    return _enqueue(() async {
      if (!_loaded) await _read();
      final before = state;
      final modeBefore = ref.read(themeModeProvider);
      final to = next(before);
      state = to.themes;
      final mode = ref.read(themeModeProvider.notifier)..show(to.mode);
      Future<void> themes(CustomThemes t) =>
          writeSetting(_kThemesKey, encodeSaved(t.saved, _unread));
      Future<void> active(CustomThemes t) =>
          writeSetting(_kActiveKey, t.active);
      final undo = <Future<void> Function()>[];
      try {
        // Dark or Light last: it shows only once no custom theme is in use, so
        // a save cut short by a crash never opens on the other of the two.
        if (to.themes.saved != before.saved) {
          await themes(to.themes);
          undo.add(() => themes(before));
        }
        if (to.themes.active != before.active) {
          await active(to.themes);
          undo.add(() => active(before));
        }
        if (to.mode != modeBefore) await mode.setMode(to.mode);
      } catch (_) {
        state = before;
        mode.show(modeBefore);
        for (final step in undo.reversed) {
          try {
            await step();
          } catch (e) {
            debugPrint('[HOLLOW] customThemes undo failed: $e');
          }
        }
        rethrow;
      }
    });
  }

  ({CustomThemes themes, ThemeMode mode}) _with(CustomThemes themes) {
    final picks = themes.picks;
    return (
      themes: themes,
      mode: picks == null
          ? ref.read(themeModeProvider)
          : deriveTheme(picks).dark
              ? ThemeMode.dark
              : ThemeMode.light,
    );
  }

  /// Puts Dark or Light in use.
  Future<void> useFixed(ThemeMode mode) => _change(
      (now) => (themes: now.copyWith(active: ''), mode: mode));

  /// Puts the theme named by [key] in use, a built-in or a saved one.
  Future<void> use(String key) =>
      _change((now) => _with(now.copyWith(active: key)));

  bool get isFull => state.saved.length >= kMaxSavedThemes;

  /// Saves a new theme after [after] (at the end without one) and, when
  /// [apply], puts it in use.
  Future<void> add(String name, ThemePicks picks,
      {bool apply = true, String? after}) {
    final theme =
        SavedTheme(id: _newId(), name: _named(name), picks: picks);
    return _change((now) {
      if (now.saved.length >= kMaxSavedThemes) {
        throw StateError('$kMaxSavedThemes themes are saved already');
      }
      final at = now.saved.indexWhere((t) => t.id == after);
      final saved = [...now.saved]
        ..insert(at < 0 ? now.saved.length : at + 1, theme);
      return _with(
          now.copyWith(saved: saved, active: apply ? theme.key : null));
    });
  }

  /// A copy beside the original, not put in use.
  Future<void> duplicate(SavedTheme theme) {
    const suffix = ' copy';
    final room = kMaxThemeNameLength - suffix.length;
    return add('${theme.name.characters.take(room)}$suffix', theme.picks,
        apply: false, after: theme.id);
  }

  /// Changes a saved theme in place; the app follows when it is in use.
  Future<void> update(String id, String name, ThemePicks picks) =>
      _change((now) => _with(now.copyWith(saved: [
            for (final t in now.saved)
              t.id == id
                  ? SavedTheme(id: id, name: _named(name), picks: picks)
                  : t,
          ])));

  /// Deletes a saved theme. When it is in use the app falls back to Dark or
  /// Light, whichever it was closer to.
  Future<void> delete(String id) => _change((now) {
        final saved = [
          for (final t in now.saved)
            if (t.id != id) t,
        ];
        return now.active == 'u:$id'
            ? (
                themes: CustomThemes(saved: saved),
                mode: _with(now).mode,
              )
            : _with(now.copyWith(saved: saved));
      });

  static String _named(String name) {
    final clean = cleanThemeName(name);
    return clean.isEmpty ? kDefaultThemeName : clean;
  }

  static final _random = Random();

  static String _newId() =>
      '${DateTime.now().microsecondsSinceEpoch.toRadixString(36)}'
      '${_random.nextInt(1 << 20).toRadixString(36)}';
}

/// The theme on screen, whatever kind it is. Anything that needs the app's
/// accent or its brightness outside a widget reads this, never the mode or
/// the hue: those two describe Dark and Light only.
@immutable
class ThemeInUse {
  /// '' for Dark and Light, else the custom theme's key.
  final String key;
  final bool dark;
  final ThemeData data;

  const ThemeInUse({required this.key, required this.dark, required this.data});

  HollowTheme get hollow => data.extension<HollowTheme>()!;

  /// Dark and Light take their accent from the hue bar; every other theme
  /// brings its own.
  bool get isFixed => key.isEmpty;
}

final themeInUseProvider = Provider<ThemeInUse>((ref) {
  final themes = ref.watch(customThemesProvider);
  final picks = themes.picks;
  if (picks != null) {
    final derived = deriveTheme(picks);
    return ThemeInUse(
      key: themes.active,
      dark: derived.dark,
      data: HollowThemeData.of(derived.theme,
          derived.dark ? Brightness.dark : Brightness.light),
    );
  }
  final dark = ref.watch(themeModeProvider) == ThemeMode.dark;
  final hue = ref.watch(accentHueProvider);
  final custom = (hue - defaultAccentHue).abs() > 1 ? hue : null;
  return ThemeInUse(
    key: '',
    dark: dark,
    data: dark
        ? HollowThemeData.dark(accentHue: custom)
        : HollowThemeData.light(accentHue: custom),
  );
});

/// Dark's surfaces with the accent in use, for what is drawn over a picture
/// or a video whatever the app's theme (the crop screen, the stream overlay).
/// A custom theme's accent is lifted where Dark's surfaces would swallow it;
/// a hue from the bar is drawn as it always was.
final mediaThemeProvider = Provider<HollowTheme>((ref) {
  final inUse = ref.watch(themeInUseProvider);
  return inUse.isFixed
      ? HollowTheme.darkWithHue(ref.watch(accentHueProvider))
      : inUse.hollow.overMedia.withAccentStandingOut;
});

/// The hue of the accent in use, null for a grey that has none.
final accentHueInUseProvider = Provider<double?>((ref) {
  final inUse = ref.watch(themeInUseProvider);
  if (inUse.isFixed) return ref.watch(accentHueProvider);
  final hsl = HSLColor.fromColor(inUse.hollow.accent);
  return hsl.saturation < 0.08 ? null : hsl.hue;
});
