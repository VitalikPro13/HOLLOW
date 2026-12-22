// The phone keyboard follows one rule (Vitalik, Dec 18: it stayed up over a
// message's long-press sheet and on the Chats page): it is up only while the
// person types in a field of the page on top. Each group below is one part of
// that rule; `lib/src/ui/mobile/phone_keyboard.dart` holds it.
import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_text_field.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/mobile_shell.dart';
import 'package:hollow/src/ui/mobile/phone_keyboard.dart';
import 'package:hollow/src/ui/shell/mobile_nav.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

/// Opening a DM clears its banners, which iOS does through `cancel`.
class _QuietTray extends FlutterLocalNotificationsPlatform {
  @override
  Future<void> cancel(int id) async {}

  @override
  Future<List<ActiveNotification>> getActiveNotifications() async => const [];
}

/// [count] messages, newest last; 40 scroll, 3 do not.
class _Chats extends ChatNotifier {
  _Chats(this.count);
  final int count;

  @override
  Map<String, List<ChatMessage>> build() => {
        kFriendPeerId1: [
          for (var i = 0; i < count; i++)
            ChatMessage(
              text: 'hello $i',
              isMe: i.isOdd,
              messageId: 'm$i',
              timestamp: DateTime(2026, 12, 18, 9).add(Duration(minutes: i)),
            ),
        ],
      };

  @override
  Future<bool> loadHistory(String peerId) async => true;
}

final _nav = GlobalKey<NavigatorState>();
const _homeSearch = Key('home-search');

/// A home page with its own search field (the Chats page's shape) and the DM
/// chat pushed over it, as the app does.
Future<void> _pumpHome(WidgetTester tester, {int messages = 40}) async {
  tester.view.physicalSize = const Size(400, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      chatProvider.overrideWith(() => _Chats(messages)),
    ]),
    child: MaterialApp(
      navigatorKey: _nav,
      navigatorObservers: [phoneKeyboardObserver],
      theme: HollowThemeData.dark(),
      home: const Scaffold(
        body: Column(children: [
          Text('Chats home'),
          HollowTextField(key: _homeSearch, hintText: 'Search conversations'),
        ]),
      ),
    ),
  ));
}

Future<void> _pushChat(WidgetTester tester) async {
  unawaited(_nav.currentState!.push(hollowMobileRoute<void>(
    settings: const RouteSettings(name: MobileChatRoute.routeName),
    builder: (_) => const MobileChatRoute(peerId: kFriendPeerId1),
  )));
  await _settle(tester);
}

Future<void> _openChat(WidgetTester tester, {int messages = 40}) async {
  await _pumpHome(tester, messages: messages);
  await _pushChat(tester);
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump(const Duration(milliseconds: 200));
  }
}

Finder get _composer => find
    .descendant(
        of: find.byType(MobileChatRoute), matching: find.byType(EditableText))
    .last;

FocusNode _composerNode(WidgetTester tester) =>
    tester.widget<EditableText>(_composer).focusNode;

bool _keyboardUp(WidgetTester tester) => tester.testTextInput.isVisible;

/// Taps into the composer, as a person does, and checks the keyboard rose.
Future<void> _type(WidgetTester tester) async {
  await tester.tap(_composer);
  await tester.pump();
  expect(_composerNode(tester).hasFocus, isTrue);
  expect(_keyboardUp(tester), isTrue);
}

const _phones = TargetPlatformVariant(
    {TargetPlatform.iOS, TargetPlatform.android});

void main() {
  setUpAll(() {
    RustLib.initMock(api: _PendingApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  group('anything over the chat takes the keyboard', () {
    testWidgets('a long-press sheet opens with no keyboard, and closing it '
        'leaves it down', (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.longPress(find.text('hello 39'));
      await _settle(tester);
      expect(find.text('Copy text'), findsOneWidget);
      expect(_keyboardUp(tester), isFalse);
      _nav.currentState!.pop();
      await _settle(tester);
      expect(_composerNode(tester).hasFocus, isFalse,
          reason: 'the chat forgot its field while the sheet covered it');
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('a late refocus while the sheet is up stays down',
        (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.longPress(find.text('hello 39'));
      await _settle(tester);
      // A picker answering after the sheet opened asks for the composer.
      tester.testTextInput.log.clear();
      _composerNode(tester).requestFocus();
      await tester.pump();
      expect(_composerNode(tester).hasFocus, isFalse);
      expect(_keyboardUp(tester), isFalse);
      // Refused outright, never raised and then put away (a flash on iOS).
      expect(tester.testTextInput.log.map((c) => c.method),
          isNot(contains('TextInput.show')));
      _nav.currentState!.pop();
      await _settle(tester);
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('any field on a covered page gives a late focus back',
        (tester) async {
      await _pumpHome(tester);
      await _pushChat(tester);
      // The home page's field, under the chat, asked from a timer.
      tester
          .widget<EditableText>(find.descendant(
              of: find.byKey(_homeSearch, skipOffstage: false),
              matching: find.byType(EditableText, skipOffstage: false)))
          .focusNode
          .requestFocus();
      await tester.pump();
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('Reply goes on typing: the keyboard comes up for it',
        (tester) async {
      await _openChat(tester);
      await tester.longPress(find.text('hello 38'));
      await _settle(tester);
      await tester.tap(find.text('Reply'));
      await _settle(tester);
      expect(_composerNode(tester).hasFocus, isTrue);
      expect(_keyboardUp(tester), isTrue);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('the emoji panel closed without a pick gives the keyboard '
        'back', (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.tap(find.bySemanticsLabel('Emoji, GIFs and stickers'));
      await _settle(tester);
      expect(_composerNode(tester).hasFocus, isFalse);
      _nav.currentState!.pop();
      await _settle(tester);
      expect(_composerNode(tester).hasFocus, isTrue);
      expect(_keyboardUp(tester), isTrue);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);
  });

  group('leaving the chat leaves no keyboard anywhere', () {
    testWidgets('back to a page whose field was typed in before the chat '
        'opened does not raise it there', (tester) async {
      await _pumpHome(tester);
      await tester.tap(find.byKey(_homeSearch));
      await tester.pump();
      expect(_keyboardUp(tester), isTrue);
      // Opened from the search results.
      await _pushChat(tester);
      expect(_keyboardUp(tester), isFalse);
      _nav.currentState!.pop();
      await _settle(tester);
      expect(find.text('Chats home'), findsOneWidget);
      expect(_keyboardUp(tester), isFalse);
      expect(FocusManager.instance.primaryFocus?.context
              ?.findAncestorStateOfType<EditableTextState>(),
          isNull);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('a swipe back takes the keyboard as the page goes',
        (tester) async {
      await _openChat(tester);
      await _type(tester);
      final gesture = await tester.startGesture(const Offset(5, 400));
      for (var i = 0; i < 10; i++) {
        await gesture.moveBy(const Offset(30, 0));
        await tester.pump(const Duration(milliseconds: 16));
      }
      await gesture.up();
      // The page is still sliding away: the keyboard is already going.
      await tester.pump();
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await _settle(tester);
      expect(find.byType(MobileChatRoute), findsNothing);
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: TargetPlatformVariant.only(TargetPlatform.iOS));

    testWidgets('switching tabs puts a hidden tab\'s keyboard away',
        (tester) async {
      await pumpHollowMobile(tester);
      final field = find.descendant(
          of: find.byType(MobileShell), matching: find.byType(EditableText));
      expect(field, findsWidgets);
      await tester.tap(field.first);
      await tester.pump();
      expect(_keyboardUp(tester), isTrue);
      ProviderScope.containerOf(tester.element(find.byType(MobileShell)))
          .read(mobileTabProvider.notifier)
          .state = MobileTab.friends;
      await tester.pump();
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);
  });

  testWidgets('a hidden tab\'s field takes no late focus', (tester) async {
    await pumpHollowMobile(tester);
    final field = find.descendant(
        of: find.byType(MobileShell), matching: find.byType(EditableText));
    final node = tester.widget<EditableText>(field.first).focusNode;
    ProviderScope.containerOf(tester.element(find.byType(MobileShell)))
        .read(mobileTabProvider.notifier)
        .state = MobileTab.friends;
    await tester.pump();
    node.requestFocus();
    await tester.pump();
    await tester.pump();
    expect(node.hasFocus, isFalse);
    expect(_keyboardUp(tester), isFalse);
    await tester.pump(const Duration(seconds: 3));
  }, variant: _phones);

  group('touching the conversation', () {
    testWidgets('a tap on a message puts the keyboard away', (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.tap(find.text('hello 37'));
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('dragging back through older messages puts it away',
        (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.drag(find.text('hello 36'), const Offset(0, 200),
          kind: PointerDeviceKind.touch);
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('a chat too short to scroll: the same pull puts it away',
        (tester) async {
      await _openChat(tester, messages: 3);
      await _type(tester);
      await tester.drag(find.text('hello 1'), const Offset(0, 200),
          kind: PointerDeviceKind.touch);
      await tester.pump();
      expect(_keyboardUp(tester), isFalse);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('a short chat keeps it on a pull toward the newest',
        (tester) async {
      await _openChat(tester, messages: 3);
      await _type(tester);
      await tester.drag(find.text('hello 1'), const Offset(0, -200),
          kind: PointerDeviceKind.touch);
      await tester.pump();
      expect(_keyboardUp(tester), isTrue);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('dragging toward the newest keeps it', (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.drag(find.text('hello 36'), const Offset(0, -200),
          kind: PointerDeviceKind.touch);
      await tester.pump();
      expect(_keyboardUp(tester), isTrue);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);

    testWidgets('sending keeps the keyboard up for the next message',
        (tester) async {
      await _openChat(tester);
      await _type(tester);
      await tester.enterText(_composer, 'hi');
      await tester.pump();
      await tester.tap(find.bySemanticsLabel('Send message'));
      await tester.pump();
      expect(_composerNode(tester).hasFocus, isTrue);
      expect(_keyboardUp(tester), isTrue);
      await tester.pump(const Duration(seconds: 3));
    }, variant: _phones);
  });
}
