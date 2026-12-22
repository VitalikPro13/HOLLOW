// The refused-file toast's "Open settings" while nobody may use our storage
// node: Settings opens with "Who may use my storage node" in view, on desktop
// and on a phone, though the App lock rows above it load late and push it
// down, and it never pulls the page back once the person moved it.
import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/services/app_lock_service.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart'
    show debugTouchFormOverride;
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:hollow/src/ui/storage_node/node_link_status.dart';
import 'package:hollow/src/ui/storage_node/storage_node_copy.dart';

import 'helpers/test_app.dart';

/// Rust as the page sees it: the App lock status waits for [lock], every other
/// read never answers.
class _Api implements RustLibApi {
  late Completer<identity_api.ProtectionStatus> lock;

  @override
  Future<identity_api.ProtectionStatus>
      crateApiIdentityGetIdentityProtectionStatus() => lock.future;

  @override
  Future<bool> crateApiIdentityKeychainDefaultEligible() async => true;

  @override
  Future<List<node_api.SendRouteFfi>> crateApiStorageNodeStorageNodeSendRoutes(
          {required String peerId,
          required List<node_api.SendRouteAsk> files}) async =>
      const [
        node_api.SendRouteFfi(own: true, friend: 'refused', why: 'not_offered')
      ];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _NoSecrets implements AppLockStore {
  @override
  Future<String?> read(String key) async => null;
  @override
  Future<void> write(String key, String value) async {}
  @override
  Future<void> delete(String key) async {}
  @override
  Future<Map<String, String>> readAll() async => const {};
}

class _Maya extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => const {
        'maya': FriendInfo(
            peerId: 'maya',
            status: 'accepted',
            direction: '',
            requestedAt: 1,
            updatedAt: 1),
      };
}

const _node = OwnNodeView(
  endpoint: 'https://node.example.org/',
  nodeId: 'ab',
  fingerprint: 'ab',
  health: OwnNodeHealth.ok,
);

final _chatOpen = StateProvider<bool>((_) => true);

final _row = find.ancestor(
    of: find.text(kNodeWhoTitle), matching: find.byType(SettingsRow));

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    AppLockService.debugReplace(
        store: _NoSecrets(),
        profileId: (_) => 'p',
        opensIdentity: (_) async => false);
  });

  /// A chat that refuses one large file: a page on a phone, on desktop what
  /// Settings covers. Returns the container.
  Future<ProviderContainer> openFromToast(
      WidgetTester tester, Size size, bool phone,
      {bool press = true, bool leaveFirst = false}) async {
    // Made here: a future from outside the test's clock never lands in it.
    api.lock = Completer();
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    debugTouchFormOverride = phone;
    addTearDown(() => debugTouchFormOverride = null);
    final container = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      peerBlockedProvider.overrideWith((_, _) => false),
      nodeLinkViewProvider.overrideWith((_, _) => const NodeLinkView()),
      nodeSharingProvider.overrideWithValue(const NodeSharingView(mode: 'none')),
      ownNodeViewProvider.overrideWithValue(_node),
      friendsProvider.overrideWith(_Maya.new),
    ]));
    addTearDown(container.dispose);
    final chat = Consumer(
      builder: (context, ref, _) => Center(
        child: TextButton(
          onPressed: () => admitStagedAttachments(context,
              current: const [],
              incoming: const [
                StagedAttachment(
                    path: '/tmp/a.zip',
                    name: 'Archive.zip',
                    sizeBytes: 200 * 1024 * 1024)
              ],
              dmPeerId: 'maya',
              friendName: 'Maya',
              openNodeSetting:
                  openNodeSettingFrom(ref, 'maya', phone: phone)),
          child: const Text('attach'),
        ),
      ),
    );
    await tester.pumpWidget(UncontrolledProviderScope(
      container: container,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(
            builder: (_, ref, _) => ref.watch(settingsTabOpenProvider)
                ? const SettingsPlace()
                : ref.watch(_chatOpen)
                    ? chat
                    : const SizedBox(),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('attach'));
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    if (leaveFirst) {
      container.read(_chatOpen.notifier).state = false;
      await tester.pump();
      expect(find.text('attach'), findsNothing);
    }
    if (press) {
      await tester.tap(find.text(kNodeOpenSettings));
      // The page opens with its App lock rows still loading.
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(find.text('Security'), findsWidgets);
    }
    return container;
  }

  Future<void> appLockLands(WidgetTester tester) async {
    final before = _contentTop(tester);
    api.lock.complete(const identity_api.ProtectionStatus(
        isEncrypted: true,
        hasPassword: true,
        hasOsKeychain: false,
        osKeychainAvailable: true));
    for (var i = 0; i < 5; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
    expect(_contentTop(tester), greaterThan(before),
        reason: 'the late rows push the setting down');
  }

  void expectInView(WidgetTester tester, String when) {
    final view = tester.getRect(find.byWidget(_page(tester).widget));
    final row = tester.getRect(_row);
    expect(row.top, greaterThanOrEqualTo(view.top), reason: when);
    expect(row.bottom, lessThanOrEqualTo(view.bottom), reason: when);
  }

  Future<void> finish(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 1));
  }

  for (final (size, phone) in const [
    (Size(390, 844), true),
    (Size(320, 568), true),
    (Size(1280, 720), false),
  ]) {
    testWidgets(
        'the setting is in view, before and after the late rows: '
        '${size.width.toInt()}x${size.height.toInt()}', (tester) async {
      final container = await openFromToast(tester, size, phone);
      expect(find.byType(MobileSettingsSubPage),
          phone ? findsOneWidget : findsNothing);
      expect(container.read(settingsTabOpenProvider), !phone);
      expectInView(tester, 'while App lock loads');
      await appLockLands(tester);
      expectInView(tester, 'once App lock landed');
      await finish(tester);
    });
  }

  for (final (size, phone) in const [
    (Size(390, 844), true),
    (Size(1280, 720), false),
  ]) {
    testWidgets('pressed after leaving the chat, phone $phone', (tester) async {
      await openFromToast(tester, size, phone, leaveFirst: true);
      expectInView(tester, 'the toast outlives the chat');
      await finish(tester);
    });
  }

  for (final (how, move) in <(String, Future<void> Function(WidgetTester))>[
    ('a drag', (t) async => t.drag(_row, const Offset(0, 150))),
    // The wheel, the keyboard and a screen reader scroll without a press.
    ('the wheel', (t) async {
      final mouse = TestPointer(1, PointerDeviceKind.mouse);
      mouse.hover(t.getCenter(_row));
      await t.sendEventToBinding(mouse.scroll(const Offset(0, -150)));
    }),
    ('a press', (t) async => t.tapAt(t.getTopLeft(_row))),
  ]) {
    testWidgets('$how leaves the page to the person', (tester) async {
      await openFromToast(tester, const Size(1280, 720), false);
      await move(tester);
      await tester.pump();
      final at = _page(tester).position.pixels;
      await appLockLands(tester);
      expect(_page(tester).position.pixels, at);
      await finish(tester);
    });
  }

  testWidgets('a later visit to the page starts at its top', (tester) async {
    final container =
        await openFromToast(tester, const Size(1280, 720), false);
    expect(container.read(settingsTargetProvider), isNull, reason: 'taken');
    toggleSettings(container.read);
    await tester.pump();
    openSettings(container.read, category: SettingsCategory.security);
    await tester.pump();
    await tester.pump();
    expect(_page(tester).position.pixels, 0);
    await finish(tester);
  });

  testWidgets('Security already open: the toast still finds the setting',
      (tester) async {
    final container = await openFromToast(
        tester, const Size(1280, 720), false, press: false);
    openSettings(container.read, category: SettingsCategory.security);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 400));
    expect(_page(tester).position.pixels, 0);
    await tester.tap(find.text(kNodeOpenSettings));
    await tester.pump();
    await tester.pump();
    expectInView(tester, 'on the open page');
    await finish(tester);
  });
}

ScrollableState _page(WidgetTester tester) =>
    Scrollable.of(tester.element(_row));

/// Where the setting starts within the page, wherever the page is scrolled.
double _contentTop(WidgetTester tester) =>
    tester.getTopLeft(_row).dy + _page(tester).position.pixels;
