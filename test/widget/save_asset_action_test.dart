/// "Save to my GIFs" / "Save to my stickers" on a message that shows one
/// (a18-packs): the message menu on desktop, the hold sheet on a phone.
library;

import 'package:flutter/gestures.dart' show PointerDeviceKind, kSecondaryButton;
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/rust/api/stickers.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/message_action_bar.dart';
import 'package:hollow/src/ui/chat/save_asset_action.dart';
import 'package:hollow/src/ui/mobile/mobile_message_actions.dart';

import '../helpers/fake_vault_api.dart';
import '../helpers/test_app.dart';

final _api = FakeVaultApi();
final _hash = 'ab' * 32;

Future<void> _pumpRow(WidgetTester tester, String text) async {
  tester.view.physicalSize = const Size(1280, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: MessageActionBarScope(
          child: MessageHoverWrapper(
            isMe: false,
            messageId: 'm1',
            currentText: text,
            onReply: () {},
            child: const SizedBox(height: 40, child: Text('the row')),
          ),
        ),
      ),
    ),
  ));
}

Future<void> _rightClick(WidgetTester tester) async {
  await tester.tapAt(tester.getCenter(find.text('the row')),
      buttons: kSecondaryButton, kind: PointerDeviceKind.mouse);
  await tester.pumpAndSettle();
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(_api.reset);

  group('which messages offer it', () {
    test('a GIF or a sticker, alone or with a caption', () {
      expect(savableAssetIn('[a:g:$_hash:480:270]'), (kind: 'g', hash: _hash));
      expect(savableAssetIn('look\n[a:s:$_hash:160:160]'),
          (kind: 's', hash: _hash));
    });

    test('nothing for plain text, a bad token or two assets', () {
      expect(savableAssetIn('hello'), isNull);
      expect(savableAssetIn('[a:g:$_hash:5000:10]'), isNull);
      expect(savableAssetIn('[a:g:$_hash:4:3][a:s:$_hash:4:3]'), isNull);
    });
  });

  testWidgets('the message menu saves a GIF to your GIFs', (tester) async {
    await _pumpRow(tester, '[a:g:$_hash:480:270]');
    await _rightClick(tester);
    expect(find.text('Save to my stickers'), findsNothing);
    await tester.tap(find.text('Save to my GIFs'));
    await tester.pumpAndSettle();
    expect(_api.calls, ['save gif $_hash']);
    expect(find.text('Saved to your GIFs'), findsOneWidget);
    await tester.pump(const Duration(seconds: 4));
  });

  testWidgets('a sticker message offers Save to my stickers', (tester) async {
    await _pumpRow(tester, '[a:s:$_hash:160:160]');
    await _rightClick(tester);
    await tester.tap(find.text('Save to my stickers'));
    await tester.pumpAndSettle();
    expect(_api.calls, ['save sticker $_hash']);
    await tester.pump(const Duration(seconds: 4));
  });

  testWidgets('a sticker you already keep is not kept twice', (tester) async {
    _api.stickers = [
      PersonalSticker(
          pack: 'Cats',
          hash: _hash,
          name: '',
          animated: false,
          w: 160,
          h: 160,
          source: 'upload'),
    ];
    await _pumpRow(tester, '[a:s:$_hash:160:160]');
    await _rightClick(tester);
    await tester.tap(find.text('Save to my stickers'));
    await tester.pumpAndSettle();
    expect(find.text('Already in “Cats”'), findsOneWidget);
    expect(find.text('Saved to your stickers'), findsNothing);
    expect(_api.stickers, hasLength(1));
    await tester.pump(const Duration(seconds: 4));
  });

  testWidgets('a text message offers neither', (tester) async {
    await _pumpRow(tester, 'just words');
    await _rightClick(tester);
    expect(find.textContaining('Save to my'), findsNothing);
  });

  testWidgets('the phone hold sheet carries the same row', (tester) async {
    var saved = false;
    await tester.pumpWidget(MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: Builder(
          builder: (context) => TextButton(
            onPressed: () => showMobileMessageActions(
              context: context,
              messageText: 'GIF',
              senderName: 'Ada',
              timestamp: '12:00',
              isMe: false,
              saveAsset: (label: 'Save to my GIFs', onTap: () => saved = true),
            ),
            child: const Text('hold'),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('hold'));
    await tester.pumpAndSettle();
    await tester.tap(find.text('Save to my GIFs'));
    await tester.pumpAndSettle();
    expect(saved, isTrue);
  });
}
