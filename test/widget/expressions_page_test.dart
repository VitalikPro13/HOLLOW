/// Settings > Stickers, GIFs & emotes (a18-packs, #192): the pack list in the
/// picker's order, one pack with every action, selecting many, the phone's
/// hold sheet and Arrange, your GIFs and the favourite lists, your emotes.
library;

import 'dart:typed_data';

import 'package:flutter/gestures.dart' show PointerDeviceKind, kSecondaryMouseButton;
import 'package:flutter/material.dart';
import 'package:flutter/services.dart' show LogicalKeyboardKey;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/emote_provider.dart';
import 'package:hollow/src/core/providers/gif_library_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/sticker_provider.dart';
import 'package:hollow/src/rust/api/emotes.dart';
import 'package:hollow/src/rust/api/own_gifs.dart';
import 'package:hollow/src/rust/api/stickers.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/emote_image.dart' show ChatAssetImage;
import 'package:hollow/src/ui/chat/expression_preview.dart'
    show kExpressionPreviewMedia;
import 'package:hollow/src/ui/components/hollow_icon_button.dart';
import 'package:hollow/src/ui/components/hollow_scroll_behavior.dart';
import 'package:hollow/src/ui/mobile/mobile_nav_bar.dart';
import 'package:hollow/src/ui/settings/pages/expressions_page.dart';
import 'package:hollow/src/ui/settings/expressions/sticker_packs_tab.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/fake_vault_api.dart';
import '../helpers/test_app.dart';

final api = FakeVaultApi();

String _h(int i) => i.toRadixString(16).padLeft(2, '0') * 32;

PersonalSticker _s(int i, String pack) => PersonalSticker(
    pack: pack,
    hash: _h(i),
    name: 'sticker $i',
    animated: false,
    w: 200,
    h: 200,
    source: 'upload');

void _seedVault() {
  api.stickers = [
    _s(1, ''),
    _s(2, 'autumn'),
    _s(3, 'autumn'),
    _s(4, 'autumn'),
    _s(5, 'winter'),
  ];
  api.gifs = [
    PersonalGif(hash: _h(20), name: 'wave', w: 480, h: 270, source: 'upload'),
    PersonalGif(hash: _h(21), name: '', w: 300, h: 300, source: 'saved'),
  ];
  api.emotes = [
    PersonalEmote(name: 'pog', hash: _h(30), animated: false, source: 'upload'),
  ];
}

Future<ProviderContainer> _pumpDesktop(WidgetTester tester,
    {ExpressionsTab tab = ExpressionsTab.stickers}) async {
  tester.view.physicalSize = const Size(1280, 1600);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final container = ProviderContainer(overrides: [
    // Every blob resolves (empty = the refused placeholder, no decode).
    emoteBytesProvider.overrideWith((ref, hash) async => Uint8List(0)),
  ]);
  addTearDown(container.dispose);
  container.read(expressionsTabProvider.notifier).state = tab;
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      scrollBehavior: const HollowScrollBehavior(),
      home: const Scaffold(
        body: SingleChildScrollView(
          padding: EdgeInsets.all(32),
          child: ExpressionsSettingsPage(),
        ),
      ),
    ),
  ));
  await tester.pumpAndSettle();
  return container;
}

Finder _iconButton(String label) =>
    find.byWidgetPredicate((w) => w is HollowIconButton && w.label == label);

/// A sticker tile, by the start of its label (the pack picture's goes on).
Finder _tile(String label) =>
    find.bySemanticsLabel(RegExp('^${RegExp.escape(label)}(\$|\n|,)'));

Future<void> _rightClick(WidgetTester tester, Finder target) async {
  await tester.tap(target,
      buttons: kSecondaryMouseButton, kind: PointerDeviceKind.mouse);
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    api.reset();
    _seedVault();
  });

  group('desktop', () {
    testWidgets('the pack list follows the picker order, Ungrouped first',
        (tester) async {
      final container = await _pumpDesktop(tester);
      container
          .read(stickerPackOrderProvider.notifier)
          .setOrder(['winter', 'autumn']);
      await tester.pumpAndSettle();

      expect(find.text(kExpressionsTitle), findsOneWidget);
      expect(find.text('2 of 50'), findsOneWidget);
      double y(String t) => tester.getCenter(find.text(t).first).dy;
      expect(y('Ungrouped'), lessThan(y('winter')));
      expect(y('winter'), lessThan(y('autumn')));
      expect(find.text('3 stickers'), findsOneWidget);
      expect(find.text('1 sticker in no pack'), findsOneWidget);
      // Ungrouped has no options and no handle; every named pack has both.
      expect(_iconButton('Options for winter'), findsOneWidget);
      expect(_iconButton('Options for autumn'), findsOneWidget);
      expect(find.bySemanticsLabel('Drag to reorder winter'), findsOneWidget);
      expect(find.text('New pack'), findsOneWidget);
      expect(find.text('Add pack from file'), findsOneWidget);
    });

    testWidgets('every pack action stays reachable (#192)', (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(_iconButton('Options for autumn'));
      await tester.pumpAndSettle();
      expect(find.text('Rename'), findsOneWidget);
      expect(find.text('Save to file'), findsOneWidget);
      expect(find.text('Delete pack'), findsOneWidget);
    });

    testWidgets('dragging a pack by its handle saves the new order',
        (tester) async {
      final container = await _pumpDesktop(tester);
      final handle = find.bySemanticsLabel('Drag to reorder winter');
      final gesture = await tester.startGesture(tester.getCenter(handle),
          kind: PointerDeviceKind.mouse);
      await tester.pump(const Duration(milliseconds: 50));
      await gesture.moveBy(const Offset(0, -120));
      await tester.pump(const Duration(milliseconds: 50));
      await gesture.up();
      await tester.pumpAndSettle();
      expect(container.read(stickerPackOrderProvider), ['winter', 'autumn']);
    });

    testWidgets('a pack opens with its stickers in order and its own actions',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();

      expect(find.text('Sticker packs'), findsOneWidget, reason: 'back link');
      expect(find.text('3 of 120'), findsOneWidget);
      for (final action in ['Upload', 'Select', 'Rename', 'Save to file']) {
        expect(find.text(action), findsOneWidget, reason: action);
      }
      expect(find.text('Delete this pack'), findsOneWidget);
      expect(find.text('Delete pack'), findsOneWidget);
      // The first sticker is the pack's picture.
      expect(_tile('sticker 2, the pack picture'), findsOneWidget);

      await tester.tap(find.text('Sticker packs'));
      await tester.pumpAndSettle();
      expect(find.text('Add pack from file'), findsOneWidget);
    });

    testWidgets('a click shows a sticker larger, a drag still reorders (#204)',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      await tester.tap(_tile('sticker 3'));
      await tester.pumpAndSettle();
      final card = find.bySemanticsLabel(RegExp('^Preview of sticker 3'));
      expect(card, findsOneWidget);
      expect(
          tester
              .widgetList<ChatAssetImage>(find.descendant(
                  of: card, matching: find.byType(ChatAssetImage)))
              .single
              .width,
          kExpressionPreviewMedia);
      expect(
          tester
              .getCenter(find.descendant(
                  of: card, matching: find.byType(ChatAssetImage)))
              .dx,
          tester.getCenter(card).dx,
          reason: 'no scrollbar gutter pushes the picture off centre');
      expect(find.text('Send'), findsNothing);
      await tester.sendKeyEvent(LogicalKeyboardKey.escape);
      await tester.pumpAndSettle();
      expect(card, findsNothing);

      await tester.timedDragFrom(
          tester.getCenter(_tile('sticker 4')),
          tester.getCenter(_tile('sticker 2')) -
              tester.getCenter(_tile('sticker 4')),
          const Duration(milliseconds: 400),
          pointer: 7);
      await tester.pumpAndSettle();
      expect(api.stickers.where((s) => s.pack == 'autumn').first.hash, _h(4));
      expect(find.bySemanticsLabel(RegExp('^Preview of')), findsNothing);

      // While selecting, a click picks.
      await tester.tap(find.text('Select'));
      await tester.pumpAndSettle();
      await tester.tap(_tile('sticker 3'));
      await tester.pumpAndSettle();
      expect(find.text('1 selected'), findsOneWidget);
      expect(find.bySemanticsLabel(RegExp('^Preview of')), findsNothing);
    }, variant: TargetPlatformVariant.only(TargetPlatform.macOS));

    testWidgets('leaving the pack takes the larger sticker with it',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      await tester.tap(_tile('sticker 3'));
      await tester.pumpAndSettle();
      tester.widget<StickerPackDetail>(find.byType(StickerPackDetail)).onBack();
      await tester.pumpAndSettle();
      expect(find.bySemanticsLabel(RegExp('^Preview of')), findsNothing);
    });

    testWidgets('Make it the pack picture moves a sticker first',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      await _rightClick(tester, _tile('sticker 4'));
      expect(find.text('Delete everywhere'), findsOneWidget);
      await tester.tap(find.text('Make it the pack picture'));
      await tester.pumpAndSettle();
      expect(api.calls, contains('reorder autumn ${_h(4)}'));
      expect(_tile('sticker 4, the pack picture'), findsOneWidget);
    });

    testWidgets('Select moves several stickers to another pack',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Select'));
      await tester.pumpAndSettle();
      expect(find.text('0 selected'), findsOneWidget);
      expect(find.text('Delete this pack'), findsNothing,
          reason: 'destructive actions stay out of reach while selecting');
      await tester.tap(_tile('sticker 3'));
      await tester.tap(_tile('sticker 4'));
      await tester.pumpAndSettle();
      expect(find.text('2 selected'), findsOneWidget);

      await tester.tap(find.text('Move to pack'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('winter').last);
      await tester.pumpAndSettle();
      expect(api.calls, containsAll([
        'add winter ${_h(3)}',
        'remove autumn ${_h(3)}',
        'add winter ${_h(4)}',
        'remove autumn ${_h(4)}',
      ]));
      expect(find.text('Stickers'), findsOneWidget, reason: 'selection ended');
      expect(find.text('1 of 120'), findsOneWidget);
      await tester.pump(const Duration(seconds: 4)); // the toast leaves
    });

    testWidgets(
        'Select, Remove from a named pack moves what no other pack holds to '
        'Ungrouped, unasked', (tester) async {
      api.stickers = [...api.stickers, _s(3, 'winter')];
      await _pumpDesktop(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Select'));
      await tester.pumpAndSettle();
      await tester.tap(_tile('sticker 3'));
      await tester.tap(_tile('sticker 4'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Remove from “autumn”'));
      await tester.pumpAndSettle();
      expect(find.text('Remove from Ungrouped?'), findsNothing,
          reason: 'nothing leaves your stickers, so nothing to ask');
      expect(api.calls, contains('remove from autumn ${_h(3)},${_h(4)}'));
      expect(api.stickers.where((s) => s.hash == _h(4)).map((s) => s.pack),
          [''], reason: 'in no other pack, so kept in Ungrouped');
      expect(api.stickers.where((s) => s.hash == _h(3)).map((s) => s.pack),
          ['winter']);
      expect(find.text('Moved to Ungrouped, since no other pack has it'),
          findsOneWidget);
      await tester.pump(const Duration(seconds: 4));
    });

    testWidgets('a single Remove from a named pack keeps the sticker too',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('winter'));
      await tester.pumpAndSettle();
      await _rightClick(tester, _tile('sticker 5'));
      await tester.tap(find.text('Remove from “winter”'));
      await tester.pumpAndSettle();
      expect(api.stickers.where((s) => s.hash == _h(5)).map((s) => s.pack),
          ['']);
      await tester.pump(const Duration(seconds: 4));
    });

    testWidgets('Ungrouped has no pack picture to mark or explain',
        (tester) async {
      api.stickers = [...api.stickers, _s(6, ''), _s(2, '')];
      await _pumpDesktop(tester);
      await tester.tap(find.text('Ungrouped'));
      await tester.pumpAndSettle();
      expect(find.bySemanticsLabel(RegExp('the pack picture')), findsNothing);
      expect(find.textContaining('by its first sticker'), findsNothing);
      await _rightClick(tester, _tile('sticker 2'));
      expect(find.text('Delete everywhere'), findsOneWidget);
      expect(find.text('Make it the pack picture'), findsNothing);
    });

    testWidgets('removing from Ungrouped asks first, with a count',
        (tester) async {
      api.stickers = [...api.stickers, _s(6, ''), _s(2, '')];
      await _pumpDesktop(tester);
      await tester.tap(find.text('Ungrouped'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Select'));
      await tester.pumpAndSettle();
      await tester.tap(_tile('sticker 1'));
      await tester.tap(_tile('sticker 6'));
      await tester.tap(_tile('sticker 2'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Remove from “Ungrouped”'));
      await tester.pumpAndSettle();
      expect(find.text('Remove from Ungrouped?'), findsOneWidget);
      expect(find.textContaining('2 stickers leave your stickers.'),
          findsOneWidget,
          reason: 'sticker 2 is still in autumn, so only two leave');
      expect(api.calls.where((c) => c.startsWith('remove')), isEmpty);
      await tester.tap(find.text('Cancel').last); // the dialog's
      await tester.pumpAndSettle();
      expect(api.stickers.where((s) => s.pack == ''), hasLength(3),
          reason: 'Cancel keeps them');

      // One sticker by its menu asks the same.
      await tester.tap(find.text('Cancel')); // ends selecting
      await tester.pumpAndSettle();
      await _rightClick(tester, _tile('sticker 1'));
      await tester.tap(find.text('Remove from “Ungrouped”'));
      await tester.pumpAndSettle();
      expect(find.textContaining('This sticker leaves your stickers.'),
          findsOneWidget);
      await tester.tap(find.text('Remove'));
      await tester.pumpAndSettle();
      expect(api.stickers.where((s) => s.hash == _h(1)), isEmpty);
    });

    testWidgets('deleting a pack asks first and says what stays',
        (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('winter'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Delete pack'));
      await tester.pumpAndSettle();
      expect(find.textContaining('also in another pack stay there'),
          findsWidgets);
      expect(find.textContaining('This sticker leaves your stickers.'),
          findsOneWidget,
          reason: 'the confirm counts what leaves for good');
      expect(api.calls, isNot(contains('remove pack winter')));
      await tester.tap(find.text('Delete pack').last);
      await tester.pumpAndSettle();
      expect(api.calls, contains('remove pack winter'));
      expect(find.text('Add pack from file'), findsOneWidget,
          reason: 'back on the pack list');
    });

    testWidgets('a finger drag on the handle saves the new order too',
        (tester) async {
      final container = await _pumpDesktop(tester);
      final handle = find.bySemanticsLabel('Drag to reorder winter');
      await tester.timedDragFrom(tester.getCenter(handle), const Offset(0, -60),
          const Duration(milliseconds: 700));
      await tester.pumpAndSettle();
      expect(container.read(stickerPackOrderProvider), ['winter', 'autumn']);
    });

    testWidgets('a new pack refuses a name already in use', (tester) async {
      await _pumpDesktop(tester);
      await tester.tap(find.text('New pack'));
      await tester.pumpAndSettle();
      expect(find.text('Create'), findsOneWidget);
      await tester.enterText(find.byType(EditableText).last, 'Autumn');
      await tester.pump();
      await tester.tap(find.text('Create'));
      await tester.pumpAndSettle();
      expect(find.text('You already have a pack with that name'),
          findsOneWidget);
    });

    testWidgets('GIFs: your GIFs with private names, then favourite lists',
        (tester) async {
      final container = await _pumpDesktop(tester, tab: ExpressionsTab.gifs);
      final lib = container.read(gifLibraryProvider.notifier);
      lib.createCollection('Reactions');
      await tester.pumpAndSettle();

      expect(find.text('2 of 100'), findsOneWidget);
      expect(find.text('wave'), findsOneWidget);
      expect(find.text('No name'), findsOneWidget);
      expect(find.text('Upload GIFs'), findsOneWidget);
      expect(find.textContaining('Only you see these names'), findsOneWidget);

      await _rightClick(tester, find.text('wave'));
      expect(find.text('Rename'), findsOneWidget);
      await tester.tap(find.text('Remove from my GIFs'));
      await tester.pumpAndSettle();
      expect(api.calls, contains('remove gif ${_h(20)}'));
      expect(find.text('wave'), findsNothing);

      // Rename and delete for lists moved here from the picker.
      await tester.tap(_iconButton('Options for Reactions'));
      await tester.pumpAndSettle();
      expect(find.text('Rename'), findsOneWidget);
      expect(find.text('Delete list'), findsOneWidget);
    });

    testWidgets('Emotes: your emotes by name', (tester) async {
      await _pumpDesktop(tester, tab: ExpressionsTab.emotes);
      expect(find.text(':pog:'), findsWidgets);
      expect(find.text('Upload emote'), findsOneWidget);
      await tester.tap(_iconButton('Options for pog'));
      await tester.pumpAndSettle();
      expect(find.text('Rename'), findsOneWidget);
      expect(find.text('Remove from my emotes'), findsOneWidget);
    });
  });

  group('phone', () {
    Future<void> openPage(WidgetTester tester) async {
      await pumpHollowMobile(tester,
          viewportSize: const Size(400, 1400),
          extraOverrides: [
            emoteBytesProvider.overrideWith((ref, hash) async => Uint8List(0)),
          ]);
      await tester.tap(find.descendant(
          of: find.byType(MobileNavBar), matching: find.text('Settings')));
      await tester.pumpAndSettle();
      await tester.tap(find.text(kExpressionsTitle));
      await tester.pumpAndSettle();
    }

    testWidgets('the page opens at touch density from Settings',
        (tester) async {
      await openPage(tester);
      expect(find.byType(ExpressionsSettingsPage), findsOneWidget);
      final density = tester.widget<SettingsDensity>(find
          .ancestor(
              of: find.byType(ExpressionsSettingsPage),
              matching: find.byType(SettingsDensity))
          .first);
      expect(density.touch, isTrue);
      expect(find.text('autumn'), findsOneWidget);
    });

    testWidgets('a pack opens as its own page with a hold sheet and Arrange',
        (tester) async {
      await openPage(tester);
      await tester.tap(find.text('autumn'));
      await tester.pumpAndSettle();
      expect(find.text('Arrange'), findsOneWidget);
      expect(_iconButton('More pack actions'), findsOneWidget);

      await tester.tap(_tile('sticker 3'));
      await tester.pumpAndSettle();
      final larger = find.bySemanticsLabel(RegExp('^Preview of sticker 3'));
      expect(larger, findsOneWidget);
      await tester.tapAt(const Offset(200, 600));
      await tester.pumpAndSettle();
      expect(larger, findsNothing);

      await tester.longPress(_tile('sticker 3'));
      await tester.pumpAndSettle();
      for (final row in [
        'Make it the pack picture',
        'Add to another pack',
        'Remove from “autumn”',
        'Delete everywhere',
      ]) {
        expect(find.text(row), findsOneWidget, reason: row);
      }
      await tester.tapAt(const Offset(200, 100));
      await tester.pumpAndSettle();

      await tester.tap(find.text('Arrange'));
      await tester.pumpAndSettle();
      expect(find.text('Done'), findsOneWidget);
      expect(find.text('Upload'), findsNothing, reason: 'Arrange shows only the grid');
      expect(find.textContaining('Tap Done when it looks right'), findsOneWidget);
      await tester.tap(_tile('sticker 3'));
      await tester.pumpAndSettle();
      expect(larger, findsOneWidget, reason: 'close ups while arranging too');
      await tester.tapAt(const Offset(200, 600));
      await tester.pumpAndSettle();
      await tester.tap(find.text('Done'));
      await tester.pumpAndSettle();
      expect(find.text('Upload'), findsOneWidget);
    });
  });
}
