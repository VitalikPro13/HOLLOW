import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/layout_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/identity.dart';
import 'package:hollow/src/rust/api/recovery.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_route.dart';
import 'package:hollow/src/ui/shell/hollow_shell.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Before|after of what a member sees while its owner's restore may have
/// dropped it (HOL-SEC-286). Before: the app guessed and said "You may no
/// longer be a member" (held out). After: it waits to learn ("Restoring").
/// Desktop = the real HollowShell (Dock, 1440x900); phone = the server page at
/// 390x844 on Android and iOS; dark and light.
///
/// Output: `$HOLLOW_SHOT_DIR/restoring/{before,after}/<name>.png`, else
/// build/ui_screenshots/restoring. Pair them with `.team/combine.py`.
class _BootApi implements RustLibApi {
  @override
  Future<bool> crateApiStorageHasIdentity() async => true;
  @override
  Future<void> crateApiStorageMarkLinkThrowaway() async {}
  @override
  Future<IdentityInfo> crateApiIdentityUnlockIdentity({String? password}) =>
      Completer<IdentityInfo>().future;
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

var _after = true;

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => {
        kServerId1: ServerInfo(
            serverId: kServerId1,
            name: 'Synth Lab',
            memberCount: 4,
            channelCount: 3,
            heldOut: !_after,
            restoring: _after),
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
  @override
  LayoutMode build() => LayoutMode.dock;
  @override
  Future<void> load() async {}
}

typedef _Shot = ({String name, bool phone, bool light, TargetPlatform platform});

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}restoring';

  setUpAll(() async {
    RustLib.initMock(api: _BootApi());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    final families = <String, List<ByteData>>{};
    for (final face in Directory('assets/fonts').listSync()) {
      final name = face.uri.pathSegments.last;
      if (!name.endsWith('.ttf')) continue;
      final family = name.startsWith('Onest')
          ? 'Onest'
          : name.startsWith('GeistMono')
              ? 'GeistMono'
              : null;
      if (family == null) continue;
      final bytes = File(face.path).readAsBytesSync();
      families.putIfAbsent(family, () => []).add(ByteData.view(bytes.buffer));
    }
    for (final e in families.entries) {
      final loader = FontLoader(e.key);
      for (final b in e.value) {
        loader.addFont(Future.value(b));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String mode, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      final out = File('$outDir$sep$mode$sep$name.png');
      out.parent.createSync(recursive: true);
      out.writeAsBytesSync(data!.buffer.asUint8List());
    });
  }

  Future<void> pump(WidgetTester tester, _Shot s) async {
    IOOverrides.global = _NoProfiles();
    addTearDown(() => IOOverrides.global = null);
    final size = s.phone ? const Size(390, 844) : const Size(1440, 900);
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
        layoutModeProvider.overrideWith(_Layout.new),
        shopAvailableProvider.overrideWithValue(true),
        overallConnectionProvider
            .overrideWithValue(OverallConnection.connected),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        myPermissionsProvider.overrideWith((ref, serverId) async => 0),
        myRoleProvider.overrideWith((ref, serverId) async => 'member'),
        serverChannelsProvider.overrideWith((ref, serverId) async =>
            serverId == kServerId1 ? testChannels : const {}),
        serverMembersProvider.overrideWith((ref, serverId) async => const []),
        serverListLoadStateProvider
            .overrideWith((_) => (loaded: true, error: null)),
        selectedServerProvider.overrideWith((_) => kServerId1),
        selectedChannelProvider.overrideWith((_) => kChannelId1),
      ]),
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: s.light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: s.phone
              ? const MobileServerRoute(serverId: kServerId1)
              : const HollowShell(),
        ),
      ),
    ));
    for (var i = 0; i < 20; i++) {
      await tester.pump(const Duration(milliseconds: 50));
    }
  }

  const shots = <_Shot>[
    (name: 'desktop_dark', phone: false, light: false, platform: TargetPlatform.windows),
    (name: 'desktop_light', phone: false, light: true, platform: TargetPlatform.windows),
    (name: 'android_dark', phone: true, light: false, platform: TargetPlatform.android),
    (name: 'ios_dark', phone: true, light: false, platform: TargetPlatform.iOS),
    (name: 'ios_light', phone: true, light: true, platform: TargetPlatform.iOS),
  ];

  for (final s in shots) {
    for (final after in [false, true]) {
      final mode = after ? 'after' : 'before';
      testWidgets('$mode ${s.name}', (t) async {
        _after = after;
        await pump(t, s);
        await capture(t, mode, s.name);
        if (!s.phone) {
          final container =
              ProviderScope.containerOf(t.element(find.byType(HollowShell)));
          container.read(layoutModeProvider.notifier).state = LayoutMode.classic;
          await t.pump();
          await t.pump();
        }
        await t.pumpWidget(const SizedBox());
        await t.pump(const Duration(minutes: 2));
      }, variant: TargetPlatformVariant.only(s.platform));
    }
  }
}
