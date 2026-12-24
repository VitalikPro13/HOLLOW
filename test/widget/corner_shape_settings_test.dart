/// Settings > Appearance > Chat shapes (#186), and that a choice reaches what
/// is open above the app without anything watching it there.
library;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/accent_color_provider.dart';
import 'package:hollow/src/core/providers/corner_shape_provider.dart';
import 'package:hollow/src/core/providers/custom_themes_provider.dart';
import 'package:hollow/src/core/providers/theme_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/corner_shape.dart';
import 'package:hollow/src/ui/components/hollow_avatar.dart';
import 'package:hollow/src/ui/components/hollow_chip.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_sheet.dart';
import 'package:hollow/src/ui/components/server_avatar.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/app_fonts.dart';
import '../helpers/custom_themes.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

class _Api implements RustLibApi {
  final saved = <String, String>{};

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    saved[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Future.value(null);
}

void main() {
  final api = _Api();
  setUpAll(() async {
    RustLib.initMock(api: api);
    await loadAppFonts();
  });
  setUp(api.saved.clear);

  Finder chip(String row, String label) => find.descendant(
      of: find.ancestor(
          of: find.text(row), matching: find.byType(SettingsRow)),
      matching: find.widgetWithText(HollowChip, label));

  bool selected(WidgetTester tester, String row, String label) =>
      tester.widget<HollowChip>(chip(row, label)).selected;

  for (final phone in [false, true]) {
    testWidgets('two rows, saved on the press, on a ${phone ? 'phone' : 'computer'}',
        (tester) async {
      final (c, _) = await pumpAppearance(tester,
          size: phone ? const Size(375, 2600) : const Size(1280, 2000),
          phone: phone);
      await tester.pumpAndSettle();
      expect(find.text('Chat shapes'), findsOneWidget);
      expect(selected(tester, 'Avatars', 'Soft'), isTrue);
      expect(selected(tester, 'Pictures and cards', 'Soft'), isTrue);
      expect(chip('Avatars', 'Circle'), findsOneWidget);
      expect(chip('Pictures and cards', 'Circle'), findsNothing);

      await tester.tap(chip('Avatars', 'Circle'));
      await tester.pumpAndSettle();
      expect(c.read(avatarShapeProvider), AvatarShape.circle);
      expect(c.read(pictureShapeProvider), PictureShape.soft);
      expect(selected(tester, 'Avatars', 'Circle'), isTrue);
      expect(selected(tester, 'Avatars', 'Soft'), isFalse);
      expect(api.saved, {'avatar_shape': 'circle'});

      await tester.tap(chip('Pictures and cards', 'Square'));
      await tester.pumpAndSettle();
      expect(c.read(pictureShapeProvider), PictureShape.square);
      expect(c.read(avatarShapeProvider), AvatarShape.circle);
      expect(api.saved, {'avatar_shape': 'circle', 'picture_shape': 'square'});
    });
  }

  for (final (width, scale) in [(320.0, 1.0), (320.0, 2.0), (375.0, 1.5)]) {
    testWidgets('the rows fit a $width px phone at text x$scale',
        (tester) async {
      await pumpAppearance(tester,
          size: Size(width, 3600), phone: true, textScale: scale);
      await tester.pumpAndSettle();
      for (final row in ['Avatars', 'Pictures and cards']) {
        for (final shape in ['Square', 'Soft', 'Rounder']) {
          final box = tester.getRect(chip(row, shape));
          expect(box.left, greaterThanOrEqualTo(0));
          expect(box.right, lessThanOrEqualTo(width));
        }
      }
      expect(tester.takeException(), isNull);
    });
  }

  for (final (width, scale) in [(700.0, 1.0), (700.0, 2.0), (1280.0, 1.0)]) {
    testWidgets('the rows fit a $width px window at text x$scale',
        (tester) async {
      await pumpAppearance(tester, size: Size(width, 2600), textScale: scale);
      await tester.pumpAndSettle();
      for (final row in ['Avatars', 'Pictures and cards']) {
        final title = tester.getRect(find.text(row));
        final first = tester.getRect(chip(row, 'Square'));
        // A wide window keeps the chips beside the name.
        if (width > 1000) expect(first.top, lessThan(title.bottom));
        expect(tester.getRect(chip(row, 'Rounder')).right,
            lessThanOrEqualTo(width));
      }
      expect(tester.takeException(), isNull);
    });
  }

  testWidgets('a dialog and a sheet that are open follow a new choice',
      (tester) async {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      customThemesProvider.overrideWith(FakeCustomThemes.new),
      themeModeProvider.overrideWith(FakeThemeMode.new),
      accentHueProvider.overrideWith(FakeAccentHue.new),
    ]));
    addTearDown(c.dispose);
    late BuildContext home;
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: Consumer(
        builder: (context, ref, _) => MaterialApp(
          theme: ref.watch(appThemeProvider),
          home: Scaffold(body: Builder(builder: (context) {
            home = context;
            return const HollowAvatar(peerId: kFriendPeerId1, size: 40);
          })),
        ),
      ),
    ));

    double corner(Finder avatar) {
      final box = tester.widget<Container>(find
          .descendant(of: avatar, matching: find.byType(Container))
          .first);
      return ((box.decoration! as BoxDecoration).borderRadius! as BorderRadius)
          .topLeft
          .x;
    }

    showHollowDialog<void>(
      context: home,
      builder: (_) => const HollowDialog(
          title: 'Person',
          content: HollowAvatar(peerId: kFriendPeerId2, size: 40)),
    );
    await tester.pumpAndSettle();
    showHollowSheet<void>(
      context: home,
      builder: (_) =>
          const ServerAvatar(serverId: 's', name: 'Server', size: 40),
    );
    await tester.pumpAndSettle();
    expect(find.byType(HollowAvatar, skipOffstage: false), findsNWidgets(2));
    expect(corner(find.byType(ServerAvatar)), 8);

    await c.read(avatarShapeProvider.notifier).set(AvatarShape.circle);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 20));
    for (final avatar in [
      find.byType(HollowAvatar).first,
      find.byType(HollowAvatar).last,
      find.byType(ServerAvatar),
    ]) {
      expect(corner(avatar), 20);
    }
    await tester.pumpAndSettle();
  });
}
