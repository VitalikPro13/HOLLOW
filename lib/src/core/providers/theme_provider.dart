import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

/// Dark or Light. Under a custom theme it holds the one of the two that theme
/// belongs to, so an older build, or this one once the theme is gone, still
/// opens on a sane one. What is on screen is `themeInUseProvider`.
class ThemeModeNotifier extends Notifier<ThemeMode> {
  @override
  ThemeMode build() => ThemeMode.dark;

  Future<void> load() async {
    try {
      final val = await storage_api.loadSetting(key: 'theme_mode');
      state = val == 'light' ? ThemeMode.light : ThemeMode.dark;
    } catch (e) {
      debugPrint('[HOLLOW] themeMode.load() failed: $e');
    }
  }

  /// Changes the mode on screen only; `CustomThemesNotifier` saves it.
  void show(ThemeMode mode) => state = mode;

  Future<void> setMode(ThemeMode mode) async {
    state = mode;
    await storage_api.saveSetting(
      key: 'theme_mode',
      value: mode == ThemeMode.light ? 'light' : 'dark',
    );
  }
}

final themeModeProvider =
    NotifierProvider<ThemeModeNotifier, ThemeMode>(ThemeModeNotifier.new);
