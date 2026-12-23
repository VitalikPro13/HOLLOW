/// The whole desktop shell for a server our own app no longer counts us in
/// (R-CR-19), Classic and Dock: the centre says so with Leave, and nothing
/// else of the server shows (channels, voice rooms, invite, member panel).
/// The real HollowShell boots with an identity on disk, its unlock left
/// pending as tablet_first_run_test does.
library;

import 'dart:async';
import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/recovery.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/held_out_server.dart';
import 'package:hollow/src/ui/shell/member_panel.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

class _BootApi implements RustLibApi {
  @override
  Future<bool> crateApiStorageHasIdentity() async => true;
  // The launch's settle of stored picks reads these; no pick is stored.
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      null;
  @override
  Future<void> crateApiStorageMarkLinkThrowaway() async {}
  // The shell opens once the identity is unlocked and loaded; the launch
  // then waits at the start's first call.
  @override
  Future<IdentityInfo> crateApiIdentityUnlockIdentity({String? password}) =>
      Future.value(const IdentityInfo(peerId: 'me', devicePeerId: 'me-device'));
  @override
  Future<bool> crateApiStorageSettleLinkThrowaway() async => false;
  @override
  Future<bool> crateApiStorageHasPendingWipe() async => false;
  @override
  Future<void> crateApiRecoverySettleRelink() async {}
  @override
  Future<void> crateApiIdentitySettleKeychainMove() async {}
  @override
  Future<bool> crateApiStorageHasPendingLink() async => false;
  @override
  Future<String?> crateApiRecoveryRelinkWelcome() async => null;
  @override
  Future<SetAsideWelcome?> crateApiRecoverySetAsideWelcome() async => null;
  @override
  dynamic noSuchMethod(Invocation invocation) {
    if (invocation.memberName.toString().contains('crateApi')) {
      return Completer<Never>().future;
    }
    return super.noSuchMethod(invocation);
  }
}

final class _NoProfiles extends IOOverrides {
  @override
  File createFile(String path) => path.endsWith('profiles.json') ||
          path.endsWith('identity.key') ||
          path.endsWith('custom_background.img')
      ? _Missing(path)
      : super.createFile(path);
}

class _Missing implements File {
  _Missing(this.path);
  @override
  final String path;
  @override
  bool existsSync() => false;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

const _ghost = 'Ghost town';

var _heldOut = true;
var _restoring = false;

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {
        kServerId1: ServerInfo(
            serverId: kServerId1,
            name: _ghost,
            memberCount: 4,
            channelCount: 3,
            heldOut: _heldOut,
            restoring: _restoring),
        kServerId2: const ServerInfo(
            serverId: kServerId2, name: 'Book club', memberCount: 6),
      };
  @override
  Future<void> loadFromDb() async {}
}

class _Strip extends ServerStripLayoutNotifier {
  @override
  List<StripItem> build() => const [
        ServerStripItem(serverId: kServerId2),
        ServerStripItem(serverId: kServerId1),
      ];
}

class _Banners extends ServerBannerNotifier {
  @override
  Map<String, ServerBannerEntry> build() => const {};
  @override
  Future<void> loadBanner(String serverId) async {}
}

class _Layout extends LayoutModeNotifier {
  final LayoutMode mode;
  _Layout(this.mode);
  @override
  LayoutMode build() => mode;
  @override
  Future<void> load() async {}
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _BootApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  // A phone's settle of stored picks finds no folders here, so it touches none.
  setUp(() => TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
      .setMockMethodCallHandler(
          const MethodChannel('plugins.flutter.io/path_provider'),
          (_) async => null));

  Future<void> pumpShell(WidgetTester tester, LayoutMode mode) async {
    IOOverrides.global = _NoProfiles();
    addTearDown(() => IOOverrides.global = null);
    const size = Size(2500, 900);
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1;
    tester.view.display.size = size;
    tester.view.display.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    addTearDown(tester.view.display.reset);
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        serverListProvider.overrideWith(_Servers.new),
        serverStripLayoutProvider.overrideWith(_Strip.new),
        serverBannerProvider.overrideWith(_Banners.new),
        layoutModeProvider.overrideWith(() => _Layout(mode)),
        shopAvailableProvider.overrideWithValue(true),
        overallConnectionProvider
            .overrideWithValue(OverallConnection.connected),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        myPermissionsProvider.overrideWith((ref, serverId) async => 0),
        myRoleProvider.overrideWith((ref, serverId) async => 'member'),
        selectedServerProvider.overrideWith((_) => kServerId1),
        selectedChannelProvider.overrideWith((_) => kChannelId1),
      ]),
      child: MaterialApp(
        debugShowCheckedModeBanner: false,
        theme: HollowThemeData.dark(),
        home: const HollowShell(),
      ),
    ));
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
  }

  /// The Dock's chrome claim clears itself after the scope is gone; Classic
  /// first lets it clear while the scope lives.
  Future<void> leaveDock(WidgetTester tester) async {
    final container =
        ProviderScope.containerOf(tester.element(find.byType(HollowShell)));
    container.read(layoutModeProvider.notifier).state = LayoutMode.classic;
    await tester.pump();
    await tester.pump();
  }

  for (final mode in [LayoutMode.classic, LayoutMode.dock]) {
    for (final (heldOut, restoring) in [(true, false), (false, true), (false, false)]) {
      testWidgets(
          '${mode.name}: ${heldOut ? 'a held-out server shows only its Leave' : restoring ? 'a restoring server shows only its wait and Leave (HOL-SEC-286)' : 'a member server shows its channels and members'}',
          (tester) async {
        _heldOut = heldOut;
        _restoring = restoring;
        final withheld = heldOut || restoring;
        await pumpShell(tester, mode);
        expect(find.byType(HeldOutServerPane),
            withheld ? findsOneWidget : findsNothing);
        expect(find.byType(MemberPanel), withheld ? findsNothing : findsOneWidget,
            reason: 'the member panel');
        expect(find.text('random'), withheld ? findsNothing : findsOneWidget,
            reason: 'the channel list');
        expect(find.text('Voice'), withheld ? findsNothing : findsOneWidget,
            reason: 'a voice room to join');
        expect(find.bySemanticsLabel('Invite people'),
            withheld ? findsNothing : findsOneWidget);
        expect(find.text(_ghost), findsWidgets, reason: 'its name stays');
        if (mode == LayoutMode.dock) await leaveDock(tester);
      });
    }
  }
  // Opt-in channels (#137): the switch that closes a channel sits in the
  // server's settings, over the very channel it closes.
  for (final mode in [LayoutMode.classic, LayoutMode.dock]) {
    testWidgets(
        '${mode.name}: closing the settings leaves a channel closed to us '
        'meanwhile', (tester) async {
      _heldOut = false;
      _restoring = false;
      await pumpShell(tester, mode);
      final c =
          ProviderScope.containerOf(tester.element(find.byType(HollowShell)));
      void sees(bool see) => c.read(channelListProvider.notifier).setChannels({
            for (final e in testChannels.entries)
              e.key: e.key == kChannelId1
                  ? e.value.copyWith(meCanSee: see)
                  : e.value,
          }, serverId: kServerId1);

      openServerSettings(c.read, kServerId1);
      await tester.pump();
      sees(false);
      await tester.pump();
      expect(c.read(selectedChannelProvider), kChannelId1,
          reason: 'nothing moves under the open settings');
      closeServerSettings(c.read);
      await tester.pump();
      await tester.pump();
      expect(c.read(selectedChannelProvider), kChannelId2);
      expect(c.read(lastChannelPerServerProvider)[kServerId1], kChannelId2);

      // One still open to us stays.
      openServerSettings(c.read, kServerId1);
      await tester.pump();
      closeServerSettings(c.read);
      await tester.pump();
      await tester.pump();
      expect(c.read(selectedChannelProvider), kChannelId2);
      if (mode == LayoutMode.dock) await leaveDock(tester);
    });

    testWidgets(
        '${mode.name}: a server switch that closes the settings keeps its own '
        'channel', (tester) async {
      _heldOut = false;
      _restoring = false;
      await pumpShell(tester, mode);
      final c =
          ProviderScope.containerOf(tester.element(find.byType(HollowShell)));
      openServerSettings(c.read, kServerId1);
      await tester.pump();
      // Whatever order a switch writes in, nothing looks before it is done.
      c.read(selectedChannelProvider.notifier).state = 'club-general';
      c.read(serverSettingsOpenProvider.notifier).state = false;
      c.read(selectedServerProvider.notifier).state = kServerId2;
      c.read(channelListProvider.notifier).setChannels(const {
        'club-lobby': ChannelInfo(channelId: 'club-lobby', name: 'lobby'),
        'club-general': ChannelInfo(channelId: 'club-general', name: 'general'),
      }, serverId: kServerId2);
      await tester.pump();
      await tester.pump();
      expect(c.read(selectedChannelProvider), 'club-general');
      expect(c.read(lastChannelPerServerProvider)[kServerId1], isNull);
      if (mode == LayoutMode.dock) await leaveDock(tester);
    });
  }
}
