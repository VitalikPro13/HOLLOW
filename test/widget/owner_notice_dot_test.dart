import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_count_badge.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';
import 'package:hollow/src/ui/settings/settings_place_frame.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/device_proof_fixtures.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

// While an owner notice stands (HOL-SEC-260/264) the way to it carries the
// notice dot: the server's settings gear, then the Access row, on desktop and
// phone. Owner only; the dot goes with the notice. The phone's More button and
// sheet row are in mobile_server_page_test.

class _Api implements RustLibApi {
  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) async =>
      crdt_api.InviteLinkFfi(ours: true, paused: false, key: 'K' * 43);

  @override
  String? crateApiCrdtServerInviteKey({required String serverId}) => 'K' * 43;

  @override
  String? crateApiCrdtServerInviteOwner({required String serverId}) => null;

  @override
  String? crateApiCrdtServerHomeRelay({required String serverId}) => null;

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

final _dot = find.byWidgetPredicate(
    (w) => w is HollowCountBadge && w.semanticLabel == kOwnerNoticeDotLabel);

Finder _dotIn(Finder row) => find.descendant(of: row, matching: _dot);

List<Override> _overrides(String role) => hollowTestOverrides(extra: [
      ...deviceProofOverrides(),
      myPermissionsProvider(kServerId1).overrideWith((_) async => Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => role),
      serverSettingProvider.overrideWith((ref, _) async => ''),
      serverCapacityProvider.overrideWith((ref, _) => null),
    ]);

Future<ProviderContainer> _pump(WidgetTester tester, Widget home,
    {String role = 'owner', bool notice = true, Size size = const Size(1280, 800),
    void Function(ProviderContainer)? before}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final c = ProviderContainer(overrides: _overrides(role));
  addTearDown(c.dispose);
  _last = c;
  if (notice) {
    c.read(ownerNoticeProvider.notifier).show(kServerId1, OwnerNotice.joinsWaiting);
  }
  before?.call(c);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: c,
    child: MaterialApp(theme: HollowThemeData.dark(), home: home),
  ));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 100));
  return c;
}

ProviderContainer? _last;

/// Ends the notices the last pump showed: each holds a timer, and fake time
/// refuses a test that leaves one pending.
void _endNotices() {
  for (final n in OwnerNotice.values) {
    _last?.read(ownerNoticeProvider.notifier).dismiss(kServerId1, n);
  }
}

Widget get _sidebar => Scaffold(
      body: ChannelSidebar(
        peers: const {},
        lastMessages: const {},
        selectedPeerId: null,
        nodeStatus: NodeStatus.connected,
        onPeerSelected: (_) {},
        lastMessage: (_) => null,
        formatTime: (_) => '',
        selectedServer:
            const ServerInfo(serverId: kServerId1, name: 'Test Server'),
        channels: testChannels,
        selectedChannelId: kChannelId1,
        showUserBar: false,
      ),
    );

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));

  group('who gets the dot', () {
    Future<bool> dot(String role, {bool notice = true}) async {
      final c = ProviderContainer(overrides: [
        myRoleProvider(kServerId1).overrideWith((_) async => role),
      ]);
      addTearDown(c.dispose);
      if (notice) {
        c.read(ownerNoticeProvider.notifier)
            .show(kServerId1, OwnerNotice.checkpointTooLarge);
      }
      await c.read(myRoleProvider(kServerId1).future);
      return c.read(ownerNoticeDotProvider(kServerId1));
    }

    test('the owner with a notice', () async => expect(await dot('owner'), isTrue));
    test('never an admin', () async => expect(await dot('admin'), isFalse));
    test('never without a notice',
        () async => expect(await dot('owner', notice: false), isFalse));
  });

  group('desktop', () {
    testWidgets('the settings gear carries the dot and says so', (tester) async {
      final c = await _pump(tester, _sidebar, size: const Size(400, 700));
      final dotted =
          find.bySemanticsLabel('Server settings. $kOwnerNoticeDotLabel');
      expect(dotted, findsOneWidget);
      expect(find.descendant(of: dotted, matching: find.byType(HollowCountBadge)),
          findsOneWidget);
      c.read(ownerNoticeProvider.notifier)
          .dismiss(kServerId1, OwnerNotice.joinsWaiting);
      await tester.pump();
      final plain = find.bySemanticsLabel('Server settings');
      expect(plain, findsOneWidget, reason: 'the dot goes with the notice');
      expect(find.descendant(of: plain, matching: find.byType(HollowCountBadge)),
          findsNothing);
    });

    testWidgets('an admin gear has no dot', (tester) async {
      await _pump(tester, _sidebar, role: 'admin', size: const Size(400, 700));
      final plain = find.bySemanticsLabel('Server settings');
      expect(plain, findsOneWidget);
      expect(find.descendant(of: plain, matching: find.byType(HollowCountBadge)),
          findsNothing);
      expect(find.bySemanticsLabel('Server settings. $kOwnerNoticeDotLabel'),
          findsNothing);
      _endNotices();
    });

    Future<void> place(WidgetTester tester, {String role = 'owner'}) =>
        _pump(tester, const Scaffold(body: ServerSettingsPlace()),
            role: role, size: const Size(1440, 900), before: (c) {
          c.read(selectedServerProvider.notifier).state = kServerId1;
          openServerSettings(c.read, kServerId1,
              page: ServerSettingsPage.overview);
        });

    testWidgets('only the Access row carries it', (tester) async {
      await place(tester);
      await tester.pump(const Duration(milliseconds: 300));
      expect(_dotIn(find.widgetWithText(SettingsRailItem, 'Access')),
          findsOneWidget);
      expect(_dot, findsOneWidget, reason: 'no other row');
      _endNotices();
    });

    testWidgets('an admin Access row has none', (tester) async {
      await place(tester, role: 'admin');
      await tester.pump(const Duration(milliseconds: 300));
      expect(find.widgetWithText(SettingsRailItem, 'Access'), findsOneWidget);
      expect(_dot, findsNothing);
      _endNotices();
    });
  });

  group('phone', () {
    for (final owner in [true, false]) {
      testWidgets(owner ? 'the Access row carries it' : 'an admin sees none',
          (tester) async {
        await _pump(tester,
            const MobileServerSettingsRoute(serverId: kServerId1),
            role: owner ? 'owner' : 'admin', size: const Size(390, 844));
        await tester.pump(const Duration(milliseconds: 300));
        final access = find.widgetWithText(MobileSettingsNavRow, 'Access');
        expect(access, findsOneWidget);
        expect(_dotIn(access), owner ? findsOneWidget : findsNothing);
        expect(_dot, owner ? findsOneWidget : findsNothing,
            reason: 'no other row');
        _endNotices();
      }, variant: TargetPlatformVariant.only(TargetPlatform.android));
    }
  });
}
