import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Files of ours the node refused to send, in a DM on a computer and a phone,
/// dark and light. Builds on the code before the fix too, for a before shot.
/// Output: HOLLOW_SHOT_DIR, else build/ui_screenshots/unsent_files.
const _details =
    'Could not remove the location and camera details from this file, so it was not sent';
const _slow = 'Slow mode is on. Wait 9s before sending again';

class _Api implements RustLibApi {
  final refusals = <String, String>{};
  final settings = <String, String>{};
  late Uint8List picture;

  @override
  Future<bool> crateApiNetworkSendFile({
    String? peerId,
    String? serverId,
    String? channelId,
    required String filePath,
    required String messageId,
    required String messageText,
    dynamic vthumb,
    int? overrideWidth,
    int? overrideHeight,
    bool? isVoice,
    dynamic posterBytes,
    String? album,
  }) async {
    if (refusals[messageId] case final why?) throw AnyhowException(why);
    return true;
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      settings[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
  }

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}unsent_files';
  final api = _Api();
  late Directory dir;

  setUpAll(() async {
    RustLib.initMock(api: api);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
    dir = Directory.systemTemp.createTempSync('hollow_unsent_shot');
    api.picture = File('assets/Home_Screenshot_v0120.png').readAsBytesSync();
    AtRest.debugReadImage = (_) async => api.picture;
    final lucide =
        await rootBundle.load('packages/lucide_icons_flutter/assets/lucide.ttf');
    await (FontLoader('packages/lucide_icons_flutter/Lucide')
          ..addFont(Future.value(lucide)))
        .load();
    for (final family in ['Onest', 'GeistMono']) {
      final loader = FontLoader(family);
      for (final face in Directory('assets/fonts').listSync()) {
        final name = face.uri.pathSegments.last;
        if (!name.endsWith('.ttf') || !name.startsWith(family)) continue;
        loader.addFont(Future.value(
            ByteData.view(File(face.path).readAsBytesSync().buffer)));
      }
      await loader.load();
    }
  });
  tearDownAll(() {
    AtRest.debugReadImage = null;
    dir.deleteSync(recursive: true);
  });

  for (final phone in [false, true]) {
    for (final light in [false, true]) {
      final name = '${phone ? 'phone' : 'desktop'}_${light ? 'light' : 'dark'}';
      testWidgets(name, (tester) async {
        tester.view.physicalSize =
            phone ? const Size(780, 1688) : const Size(1000, 900);
        tester.view.devicePixelRatio = phone ? 2.0 : 1.0;
        addTearDown(tester.view.reset);
        api.settings.clear();
        final nav = GlobalKey<NavigatorState>();
        await tester.pumpWidget(RepaintBoundary(
          key: shotKey,
          child: ProviderScope(
            overrides: hollowTestOverrides(extra: [
              chatProvider.overrideWith(ChatNotifier.new),
              connectionStatusProvider.overrideWith(TestRelayStatus.new),
            ]),
            child: MaterialApp(
              debugShowCheckedModeBanner: false,
              navigatorKey: nav,
              theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
              home: Scaffold(
                body: phone
                    ? const SizedBox()
                    : const ChatPane(peerId: kFriendPeerId1),
              ),
            ),
          ),
        ));
        final c = ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
        if (phone) {
          unawaited(nav.currentState!.push(hollowMobileRoute<void>(
            settings: const RouteSettings(name: MobileChatRoute.routeName),
            builder: (_) => const MobileChatRoute(peerId: kFriendPeerId1),
          )));
        }
        for (var i = 0; i < 6; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }

        Future<void> send(String mid, String file, String text, String? why,
            {bool image = false, bool video = false, String? album}) async {
          final path = '${dir.path}$sep$file';
          File(path).writeAsStringSync('x' * 2400000);
          if (why != null) api.refusals[mid] = why;
          c.read(chatProvider.notifier).addFileMessage(kFriendPeerId1, mid, file,
              2400000, file.split('.').last, image, path,
              text: text, albumId: album);
          final transfers = c.read(fileTransferProvider.notifier);
          // A video first looks for its poster, which no test has.
          if (video) {
            unawaited(transfers
                .sendFile(peerId: kFriendPeerId1, filePath: path, messageId: mid)
                .catchError((_) => false));
            await tester.runAsync(
                () => Future<void>.delayed(const Duration(milliseconds: 100)));
            await tester.pump();
            if (why != null) transfers.onFileFailed(mid, why);
            return;
          }
          await tester.runAsync(() => transfers.sendFile(
              peerId: kFriendPeerId1,
              filePath: path,
              messageId: mid,
              messageText: text));
          await tester.pump();
        }

        await send('m1', 'report final.pdf', 'here is the report', null);
        await send('m2', 'passport scan.heic', 'and the scan', _details);
        await send('m3', 'Voice message.ogg', '', _slow);
        await send('m4', 'beach.png', 'the weekend', null, image: true, album: 'al');
        await send('m5', 'surfing at dusk.mp4', '', _details, video: true, album: 'al');
        await tester.runAsync(
            () => Future<void>.delayed(const Duration(milliseconds: 300)));
        for (var i = 0; i < 6; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        final boundary =
            tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
        await tester.runAsync(() async {
          final image =
              await boundary.toImage(pixelRatio: tester.view.devicePixelRatio);
          final data = await image.toByteData(format: ui.ImageByteFormat.png);
          image.dispose();
          final file = File('$outDir$sep$name.png');
          file.parent.createSync(recursive: true);
          file.writeAsBytesSync(data!.buffer.asUint8List());
        });
        await tester.pumpWidget(const SizedBox());
        await tester.pump(const Duration(minutes: 1));
      });
    }
  }
}
