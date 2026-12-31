import 'dart:async';
import 'dart:io';
import 'dart:math';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/dm_older_progress_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// A DM scrolled up past the newest 200 rows while its older history still
/// arrives (a-dmhist, 0.15.1): the header's "Loading older messages" line on
/// the desktop pane and the phone route, with the spinner (floor unknown) and
/// the bar (a return after a long absence), dark and light.
///
/// Output: $HOLLOW_SHOT_DIR/dm_scroll_up, else build/ui_screenshots/dm_scroll_up.
const _t0 = 1765000000000;
const _peer = kFriendPeerId1;

const _lines = [
  'did you get the photos from saturday',
  'yes, the one by the lake came out great',
  'I still have the map you drew for the trail',
  'ha, keep it, we will need it in spring',
  'are you around this weekend?',
  'probably, after lunch on sunday',
  'the bakery on the corner closed, by the way',
  'no way, where do we get bread now',
];

class _Db implements RustLibApi {
  final rows = [
    for (var i = 0; i < 600; i++)
      storage_api.StoredMessage(
        id: i + 1,
        peerId: _peer,
        text: _lines[i % _lines.length],
        isMine: i % 3 == 0,
        timestamp: _t0 + i * 7 * 60 * 1000,
        messageId: 'mid$i',
      ),
  ];

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      rows.sublist(max(0, rows.length - limit));

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
      {required String peerId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    final end = rows.indexWhere((r) => r.messageId == beforeMid);
    return rows.sublist(max(0, end - limit), max(0, end));
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      null;

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<List<node_api.LargeSendFfi>>
      crateApiStorageNodeStorageNodeLargeSends() async => const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}dm_scroll_up';

  setUpAll(() async {
    RustLib.initMock(api: _Db());
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    for (final family in ['Onest', 'GeistMono']) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.startsWith(family) || !name.endsWith('.ttf')) continue;
        loader.addFont(Future.value(
            ByteData.view(File(face.path).readAsBytesSync().buffer)));
      }
      await loader.load();
    }
  });

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir$sep$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
      debugPrint('[screenshot] wrote ${file.path}');
    });
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  Future<void> shoot(WidgetTester tester,
      {required bool phone, required bool dark, required double? reached}) async {
    final size = phone ? const Size(375, 720) : const Size(1280, 720);
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    final nav = GlobalKey<NavigatorState>();
    await tester.pumpWidget(RepaintBoundary(
      key: shotKey,
      child: ProviderScope(
        key: UniqueKey(),
        overrides: hollowTestOverrides(extra: [
          chatProvider.overrideWith(ChatNotifier.new),
          connectionStatusProvider.overrideWith(TestRelayStatus.new),
        ]),
        child: MaterialApp(
          debugShowCheckedModeBanner: false,
          navigatorKey: nav,
          theme: dark ? HollowThemeData.dark() : HollowThemeData.light(),
          home: phone
              ? const Scaffold(body: SizedBox())
              : const Scaffold(body: ChatPane(peerId: _peer)),
        ),
      ),
    ));
    if (phone) {
      unawaited(nav.currentState!.push(hollowMobileRoute<void>(
        settings: const RouteSettings(name: MobileChatRoute.routeName),
        builder: (_) => const MobileChatRoute(peerId: _peer),
      )));
    }
    await settle(tester);
    final list = find.byType(ScrollablePositionedList);
    final c = ProviderScope.containerOf(tester.element(list));
    // Up past the newest 200 rows this device held at open.
    for (var i = 0; i < 40 && (c.read(chatProvider)[_peer]?.length ?? 0) < 300; i++) {
      await tester.drag(list, const Offset(0, 2500));
      await settle(tester);
    }
    await tester.drag(list, const Offset(0, -400));
    await settle(tester);
    c.read(dmOlderProgressProvider.notifier).update(_peer, 340, reached);
    await settle(tester);
    await capture(tester,
        '${phone ? 'phone' : 'desktop'}_${dark ? 'dark' : 'light'}_${reached == null ? 'spinner' : 'bar'}');
  }

  testWidgets('DM scrolled up with older history loading', (tester) async {
    for (final phone in [false, true]) {
      await shoot(tester, phone: phone, dark: true, reached: null);
      await shoot(tester, phone: phone, dark: true, reached: 0.45);
      await shoot(tester, phone: phone, dark: false, reached: null);
    }
  });
}
