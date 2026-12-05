import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/owner_notice_provider.dart';
import 'package:hollow/src/core/providers/server_banner_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_channels.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_navigation.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/device_proof_fixtures.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Before|after of the owner notice dot (HOL-SEC-260/264): the desktop
/// sidebar's settings gear and the settings rail's Access row; the phone's
/// More button, its sheet and the server settings list. Plus the paused
/// invite row (HOL-SEC-235) at 320 px with text at 2x. Every shot has a joins
/// waiting notice standing for an owner.
///
/// Run with SHOT_MODE=before on the tree before the dot, then SHOT_MODE=after;
/// the after run combines. Output: $HOLLOW_SHOT_DIR/owner_dot, else
/// build/ui_screenshots/owner_dot.
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

class _Api implements RustLibApi {
  bool paused = false;

  @override
  Future<crdt_api.InviteLinkFfi?> crateApiCrdtInviteLink(
          {required String serverId}) async =>
      crdt_api.InviteLinkFfi(
          ours: true, paused: paused, key: paused ? null : 'K' * 43);

  @override
  String? crateApiCrdtServerInviteKey({required String serverId}) => 'K' * 43;

  @override
  String? crateApiCrdtServerInviteOwner({required String serverId}) => null;

  @override
  String? crateApiCrdtServerHomeRelay({required String serverId}) => null;

  // Anything else stays pending: never a wrong-typed answer.
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Banners extends ServerBannerNotifier {
  @override
  Map<String, ServerBannerEntry> build() => const {};

  @override
  Future<void> loadBanner(String serverId) async {}
}

class _UnusedRef implements WidgetRef {
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      throw UnimplementedError('${invocation.memberName}');
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}${sep}build${sep}ui_screenshots'}'
      '${sep}owner_dot';
  final mode = Platform.environment['SHOT_MODE'] ?? 'after';
  final api = _Api();

  setUpAll(() async {
    RustLib.initMock(api: api);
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

  Future<void> settle(WidgetTester tester, {int rounds = 6}) async {
    for (var i = 0; i < rounds; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 120)));
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  Future<void> capture(WidgetTester tester, String name) async {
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

  // The container goes before the test ends: its providers hold timers the
  // binding's pending-timer check would otherwise trip on.
  ProviderContainer? live;

  Future<void> finish(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    live?.dispose();
    live = null;
    await tester.pump(const Duration(minutes: 2));
  }

  Future<ProviderContainer> pump(WidgetTester tester, Widget home,
      {required Size size,
      bool light = false,
      double scale = 1,
      void Function(ProviderContainer)? setup}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      ...deviceProofOverrides(),
      myPermissionsProvider(kServerId1).overrideWith((_) async => Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => 'owner'),
      serverSettingProvider.overrideWith((ref, _) async => ''),
      serverCapacityProvider.overrideWith((ref, _) => null),
      serverBannerProvider.overrideWith(_Banners.new),
      mobileServerChannelsProvider.overrideWith((ref, _) async => [
            MobileChannelRowEntry(testChannels[kChannelId1]!, null),
            MobileChannelRowEntry(testChannels[kChannelId2]!, null),
          ]),
      serverListLoadStateProvider
          .overrideWith((_) => (loaded: true, error: null)),
    ]));
    live = c;
    c.read(ownerNoticeProvider.notifier)
        .show(kServerId1, OwnerNotice.joinsWaiting);
    setup?.call(c);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
            data: MediaQuery.of(context)
                .copyWith(textScaler: TextScaler.linear(scale)),
            child: child!,
          ),
          home: home,
        ),
      ),
    ));
    await settle(tester, rounds: 4);
    return c;
  }

  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';

    testWidgets('$mode desktop sidebar $theme', (t) async {
      await pump(
          t,
          Scaffold(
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
          ),
          size: const Size(300, 260),
          light: light);
      await capture(t, 'desktop_sidebar_$theme');
      await finish(t);
    }, variant: _desktop);

    testWidgets('$mode desktop rail $theme', (t) async {
      await pump(t, const Scaffold(body: ServerSettingsPlace()),
          size: const Size(1100, 560), light: light, setup: (c) {
        c.read(selectedServerProvider.notifier).state = kServerId1;
        openServerSettings(c.read, kServerId1,
            page: ServerSettingsPage.overview);
      });
      await capture(t, 'desktop_rail_$theme');
      await finish(t);
    }, variant: _desktop);

    testWidgets('$mode phone header and sheet $theme', (t) async {
      await pump(t, const Scaffold(body: Text('shell')),
          size: const Size(390, 844), light: light);
      unawaited(openMobileServer(
          t.element(find.text('shell')), _UnusedRef(), kServerId1));
      await settle(t);
      await capture(t, 'phone_header_$theme');
      await t.tap(find.bySemanticsLabel(RegExp('^Server options')));
      await settle(t);
      await capture(t, 'phone_sheet_$theme');
      await finish(t);
    }, variant: _phone);

    testWidgets('$mode phone settings list $theme', (t) async {
      await pump(t, const MobileServerSettingsRoute(serverId: kServerId1),
          size: const Size(390, 844), light: light);
      await capture(t, 'phone_list_$theme');
      await finish(t);
    }, variant: _phone);
  }

  testWidgets('$mode paused invite row 320 x2', (t) async {
    api.paused = true;
    addTearDown(() => api.paused = false);
    await pump(t, const MobileServerSettingsRoute(serverId: kServerId1),
        size: const Size(320, 844), scale: 2);
    await t.scrollUntilVisible(find.text('Access'), 200,
        scrollable: find.byType(Scrollable).first);
    await t.tap(find.text('Access'));
    await settle(t);
    await t.scrollUntilVisible(find.text('Invite links are paused'), 200,
        scrollable: find.byType(Scrollable).first);
    await settle(t, rounds: 2);
    await capture(t, 'phone_paused_320x2');
    await finish(t);
  }, variant: _phone);

  Future<ui.Image?> load(String m, String name) async {
    final f = File('$outDir$sep$m$sep$name.png');
    if (!f.existsSync()) return null;
    final codec = await ui.instantiateImageCodec(f.readAsBytesSync());
    return (await codec.getNextFrame()).image;
  }

  Future<void> sheet(List<List<String>> rows, String file) async {
    const gap = 24.0;
    final images = <List<ui.Image>>[];
    for (final r in rows) {
      final row = <ui.Image>[];
      for (final key in r) {
        final i = key.indexOf(':');
        final img = await load(key.substring(0, i), key.substring(i + 1));
        if (img != null) row.add(img);
      }
      if (row.isNotEmpty) images.add(row);
    }
    if (images.isEmpty) return;
    double width = 0, height = 0;
    for (final r in images) {
      final w = r.fold<double>(0, (a, i) => a + i.width + gap) - gap;
      width = w > width ? w : width;
      height += r.fold<int>(0, (a, i) => i.height > a ? i.height : a) + gap;
    }
    final recorder = ui.PictureRecorder();
    final canvas = Canvas(recorder);
    // design-ignore: a neutral mat between screenshots, not app UI
    canvas.drawRect(Rect.fromLTWH(0, 0, width, height), Paint()..color = const Color(0xFF808080));
    double y = 0;
    for (final r in images) {
      double x = 0;
      var h = 0;
      for (final i in r) {
        canvas.drawImage(i, Offset(x, y), Paint());
        x += i.width + gap;
        if (i.height > h) h = i.height;
      }
      y += h + gap;
    }
    final image = await recorder
        .endRecording()
        .toImage(width.toInt(), (height - gap).toInt());
    final data = await image.toByteData(format: ui.ImageByteFormat.png);
    final out = File('$outDir$sep$file');
    out.writeAsBytesSync(data!.buffer.asUint8List());
    debugPrint('[screenshot] wrote ${out.path}');
  }

  testWidgets('combine before|after', (t) async {
    if (mode != 'after') return;
    List<String> pair(String n) => ['before:$n', 'after:$n'];
    await t.runAsync(() async {
      await sheet([
        [...pair('desktop_sidebar_dark'), ...pair('desktop_sidebar_light')],
        pair('desktop_rail_dark'),
        pair('desktop_rail_light'),
      ], 'owner_dot_desktop_before_after.png');
      await sheet([
        [...pair('phone_header_dark'), ...pair('phone_header_light')],
        [...pair('phone_sheet_dark'), ...pair('phone_sheet_light')],
        [...pair('phone_list_dark'), ...pair('phone_list_light')],
      ], 'owner_dot_phone_before_after.png');
      await sheet([pair('phone_paused_320x2')],
          'paused_invite_320x2_before_after.png');
    });
  });
}
