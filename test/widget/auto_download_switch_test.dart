import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_slider.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/storage_settings_cards.dart';

class _Api implements RustLibApi {
  final settings = <String, String>{};
  final pushes = <int>[];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  Future<void> crateApiNetworkSetAutoDownloadConfig(
      {required int thresholdMb, required String overridesJson}) async {
    pushes.add(thresholdMb);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// Settings > Files & storage: automatic downloads are one switch now that
/// nothing over the send limit can be sent.
void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.settings.clear();
    api.pushes.clear();
  });

  Future<void> pump(WidgetTester tester, {bool touch = false}) async {
    await tester.pumpWidget(ProviderScope(
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: SettingsDensity(
            touch: touch,
            child: const SingleChildScrollView(
              child: StorageDownloadsSection(),
            ),
          ),
        ),
      ),
    ));
    await tester.pumpAndSettle();
  }

  Finder toggle() => find.byWidgetPredicate(
      (w) => w is HollowToggle && w.semanticLabel == 'Download automatically');

  for (final touch in [false, true]) {
    final where = touch ? 'phone' : 'desktop';

    testWidgets('$where: the switch turns downloads off and on', (t) async {
      api.settings['auto_download_threshold_mb'] = '169';
      await pump(t, touch: touch);
      expect(toggle(), findsOneWidget);
      expect(t.widget<HollowToggle>(toggle()).value, isTrue);

      await t.tap(toggle());
      await t.pumpAndSettle();
      expect(t.widget<HollowToggle>(toggle()).value, isFalse);
      expect(api.settings['auto_download_threshold_mb'], '0');

      await t.tap(toggle());
      await t.pumpAndSettle();
      expect(t.widget<HollowToggle>(toggle()).value, isTrue);
      expect(api.pushes, [0, kAutoDownloadOnMb]);
    });

    testWidgets('$where: no size to pick and no MB figure', (t) async {
      await pump(t, touch: touch);
      // No slider is left: the server media limit (0.16) is a menu.
      expect(find.byType(HollowSlider), findsNothing);
      expect(find.text('169 MB'), findsNothing);
      expect(find.textContaining('Bigger files'), findsNothing);
    });
  }

  testWidgets('a stored 0 shows the switch off', (t) async {
    api.settings['auto_download_threshold_mb'] = '0';
    await pump(t);
    expect(t.widget<HollowToggle>(toggle()).value, isFalse);
  });
}
