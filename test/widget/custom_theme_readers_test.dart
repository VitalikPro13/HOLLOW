import 'dart:io';
import 'dart:math' as math;
import 'dart:typed_data';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/theme/contrast.dart';
import 'package:hollow/src/theme/custom_theme.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/ui/call/call_theme.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/profile_card_body.dart';
import 'package:hollow/src/ui/dialogs/avatar_frame_picker.dart';
import 'package:hollow/src/ui/mobile/mobile_image_crop_route.dart';

import '../helpers/custom_themes.dart';
import '../helpers/test_app.dart';

/// #156: what reads the theme outside the token tree follows a custom one.
void main() {
  /// [child] in an app on the theme [key], with one saved theme `u:t0`.
  Future<ProviderContainer> pumpOn(
      WidgetTester tester, String key, Widget child,
      {List<SavedTheme>? saved}) async {
    final container = ProviderContainer(
      overrides: hollowTestOverrides(extra: [
        customThemesProvider.overrideWith(
            () => FakeCustomThemes(saved: saved ?? testThemes(1), active: key)),
      ]),
    );
    addTearDown(container.dispose);
    await container.read(customThemesProvider.notifier).load();
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: container.read(themeInUseProvider).data,
        home: Scaffold(body: child),
      ),
    ));
    await tester.pump();
    return container;
  }

  group('the frame picker', () {
    Future<void> open(WidgetTester tester, String key,
        {List<SavedTheme>? saved}) async {
      await pumpOn(
          tester,
          key,
          Consumer(
            builder: (context, ref, _) => TextButton(
              onPressed: () => showAvatarFramePicker(
                  context: context, peerId: 'p', currentId: ''),
              child: const Text('open'),
            ),
          ),
          saved: saved);
      await tester.tap(find.text('open'));
      await tester.pumpAndSettle();
    }

    testWidgets('offers the accent on screen as a frame', (tester) async {
      await open(tester, 'u:t0');
      await tester.tap(find.bySemanticsLabel('Your accent color').first);
      await tester.pumpAndSettle();
      final hue = HSLColor.fromColor(testThemes(1).single.picks.accent)
          .hue
          .round();
      expect(
          tester
              .widgetList<HollowAvatar>(find.byType(HollowAvatar))
              .first
              .frameId,
          'b:$hue');
    });

    testWidgets('offers none for a grey accent', (tester) async {
      await open(tester, 'u:g', saved: [
        SavedTheme(
            id: 'g',
            name: 'Grey',
            picks: testThemes(1)
                .single
                .picks
                .withRole(ThemeRole.accent, const Color(0xFFB0B0B0))),
      ]);
      expect(find.bySemanticsLabel('Teal'), findsWidgets);
      expect(find.bySemanticsLabel('Your accent color'), findsNothing);
    });
  });

  testWidgets('the crop screen is dark with the accent on screen',
      (tester) async {
    final c = await pumpOn(
        tester,
        'b:sand',
        MobileImageCropRoute(
            imageBytes: Uint8List(4), aspectRatio: 1, title: 'Crop'));
    await tester.pumpAndSettle();
    final inside = HollowTheme.of(tester.element(find.text('Crop')));
    expect(inside.accent, c.read(mediaThemeProvider).accent);
    expect(inside.accent, isNot(HollowTheme.dark().accent));
    expect(inside.background, HollowTheme.dark().background);
  });

  test('the admin mark shows on a menu of any theme, as it was on Dark', () {
    const violet = Color(0xFFA78BFA);
    expect(profileRoleColor('admin', HollowTheme.dark()), violet);
    expect(profileRoleColor('admin', HollowTheme.light()), violet);
    var moved = 0;
    final random = math.Random(156);
    Color any() => Color(0xFF000000 | random.nextInt(1 << 24));
    for (var i = 0; i < 400; i++) {
      final theme = deriveTheme(ThemePicks(
              background: any(), panels: any(), text: any(), accent: any()))
          .theme;
      final mark = profileRoleColor('admin', theme);
      expect(Contrast.ratio(mark, theme.overlay), greaterThanOrEqualTo(2));
      if (mark != violet) moved++;
    }
    expect(moved, greaterThan(0));
  });

  test('a colour drag does not fill the call colours for good', () {
    final first = callMediaTheme(HollowTheme.darkWithHue(1));
    expect(callMediaTheme(HollowTheme.darkWithHue(1)), same(first));
    for (var hue = 2; hue < 80; hue++) {
      callMediaTheme(HollowTheme.darkWithHue(hue.toDouble()));
    }
    expect(callMediaTheme(HollowTheme.darkWithHue(1)), isNot(same(first)));
  });

  test('the app draws the theme in use and reads it at startup', () {
    String source(String path) =>
        File(path).readAsStringSync().replaceAll(RegExp(r'\s+'), ' ');
    final app = source('lib/src/ui/app.dart');
    expect(app, contains('themeData = ref.watch(appThemeProvider)'));
    expect(source('lib/src/core/providers/corner_shape_provider.dart'),
        contains('ref.watch(themeInUseProvider.select((theme) => theme.data))'));
    expect(app, contains('theme: themeData,'));
    final shell = source('lib/src/ui/shell/hollow_shell.dart');
    final themes =
        shell.indexOf('await ref.read(customThemesProvider.notifier).load();');
    expect(themes, greaterThan(0));
    // Behind the network it would be seconds of the wrong theme.
    expect(themes, lessThan(shell.indexOf('fetchRelayStatus(', themes)));
  });
}
