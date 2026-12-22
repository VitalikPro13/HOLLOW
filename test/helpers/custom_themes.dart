import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/core/theme_code.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';

import 'test_app.dart';

/// Six themes a person might make, the last name as long as they get.
const kTestThemeCodes = [
  'Night train HT1-16181F-221A2E-EDEAF2-FFB454',
  'Seafoam HT1-F4FBFA-DDF0EE-17302E-0E8C80',
  'Old terminal HT1-0A0F0A-060906-B8F5B8-39D353',
  'Blueberry pie with cream HT1-1A1B3A-121330-F2E9DC-8F9BFF',
  'Paper HT1-F3F1EC-E6E2D9-26241F-33548C',
  'Cherry cola HT1-210D12-17080C-F9E8EA-F0526A',
];

List<SavedTheme> testThemes(int n) => [
      for (var i = 0; i < n; i++)
        () {
          final code = parseThemeCode(kTestThemeCodes[i % 6]);
          return SavedTheme(id: 't$i', name: code.name, picks: code.picks!);
        }(),
    ];

/// The notifier over a plain map instead of the message store.
class FakeCustomThemes extends CustomThemesNotifier {
  FakeCustomThemes({List<SavedTheme> saved = const [], String active = ''})
      : store = {
          'custom_themes': CustomThemesNotifier.encodeSaved(saved),
          'active_theme': active,
        };

  final Map<String, String> store;
  int writes = 0;
  bool failWrites = false;

  /// A store that takes its time: writes wait for it.
  Future<void>? gate;

  @override
  Future<String?> readSetting(String key) async => store[key];

  @override
  Future<void> writeSetting(String key, String value) async {
    await gate;
    if (failWrites) throw 'disk full';
    writes++;
    store[key] = value;
  }
}

class FakeThemeMode extends ThemeModeNotifier {
  @override
  Future<void> setMode(ThemeMode mode) async => show(mode);
}

class FakeAccentHue extends AccentHueNotifier {
  int saves = 0;
  @override
  Future<void> setHue(double hue) async {
    show(hue);
    saves++;
  }
}

/// Settings > Appearance as each shell hosts it, in a real app whose theme
/// follows the providers.
Future<(ProviderContainer, FakeCustomThemes)> pumpAppearance(
  WidgetTester tester, {
  required Size size,
  int own = 0,
  String active = '',
  double textScale = 1,
  bool phone = false,
  Key? boundary,
  Widget Function(Widget page)? wrap,
  List<Override> extra = const [],
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final themes = FakeCustomThemes(saved: testThemes(own), active: active);
  final container = ProviderContainer(
    overrides: hollowTestOverrides(extra: [
      customThemesProvider.overrideWith(() => themes),
      themeModeProvider.overrideWith(FakeThemeMode.new),
      accentHueProvider.overrideWith(FakeAccentHue.new),
      ...extra,
    ]),
  );
  addTearDown(container.dispose);
  openSettings(container.read, category: SettingsCategory.appearance);
  await container.read(customThemesProvider.notifier).load();
  final Widget page = phone
      ? Builder(
          builder: (context) => Scaffold(
            body: TextButton(
              onPressed: () =>
                  openMobileSettingsPage(context, SettingsCategory.appearance),
              child: const Text('open'),
            ),
          ),
        )
      : const Scaffold(body: SettingsPlace());
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: RepaintBoundary(
      key: boundary,
      child: Consumer(
        builder: (context, ref, _) => MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: ref.watch(themeInUseProvider).data,
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context).copyWith(
              textScaler: TextScaler.linear(textScale),
              padding: phone ? const EdgeInsets.only(top: 20) : null,
            ),
            child: child!,
          ),
          home: wrap == null ? page : wrap(page),
        ),
      ),
    ),
  ));
  await tester.pump(const Duration(milliseconds: 300));
  if (phone) {
    await tester.tap(find.text('open'));
    await tester.pumpAndSettle();
  }
  return (container, themes);
}
