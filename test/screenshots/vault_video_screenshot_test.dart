import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/vault_status_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/network.dart' show VideoThumbRef;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/video_message_bubble.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// A video of a big server on its way, and one that cannot come: wide, square and
/// upright, dark and light, and at twice the text size; and Stop under the pointer. Builds on the code before
/// the change too, for a before shot.
/// Output: HOLLOW_SHOT_DIR, else build/ui_screenshots/vault_video.
class _Api implements RustLibApi {
  @override
  Future<String> crateApiCrdtVaultDownloadFile({
    required String serverId,
    required String contentId,
  }) async =>
      '';

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => const {
        kFriendPeerId1: storage_api.UserProfile(
          peerId: kFriendPeerId1,
          displayName: 'Marta',
          status: '',
          aboutMe: '',
          updatedAt: 0,
          twitchUsername: '',
          showcaseBoard: '',
          avatarFrame: '',
          avatarAnim: '',
          bannerAnim: '',
          supportCreds: '',
          nameColor: '',
          background: '',
        ),
      };
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final sep = Platform.pathSeparator;
  final outDir = Platform.environment['HOLLOW_SHOT_DIR'] ??
      '${Directory.current.path}${sep}build${sep}ui_screenshots${sep}vault_video';
  late Directory dir;
  late String posterPath;

  setUpAll(() async {
    RustLib.initMock(api: _Api());
    dir = Directory.systemTemp.createTempSync('hollow_vault_shot');
    final picture = File('assets/Home_Screenshot_v0120.png').readAsBytesSync();
    AtRest.debugReadImage = (_) async => picture;
    posterPath = '${dir.path}${sep}poster.webp';
    File(posterPath).writeAsBytesSync([0]);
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

  FileAttachment video(String cid, int w, int h) => FileAttachment(
        fileId: 'f-$cid',
        fileName: 'holiday.mp4',
        fileExt: 'webp',
        mimeType: 'image/webp',
        sizeBytes: 9000,
        isImage: true,
        totalChunks: 0,
        isComplete: true,
        width: w,
        height: h,
        diskPath: posterPath,
        videoThumb: VideoThumbRef(
          cid: cid,
          ext: 'mp4',
          name: 'holiday.mp4',
          size: BigInt.from(27400000),
          durMs: 48000,
        ),
      );

  Future<void> shoot(WidgetTester tester, String name) async {
    await tester.runAsync(() async {
      final boundary =
          tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
      final image = await boundary.toImage(pixelRatio: 2);
      final png = await image.toByteData(format: ui.ImageByteFormat.png);
      Directory(outDir).createSync(recursive: true);
      File('$outDir$sep$name.png').writeAsBytesSync(png!.buffer.asUint8List());
    });
  }

  for (final (name, light, scale) in [
    ('dark', false, 1.0),
    ('light', true, 1.0),
    ('dark_x2', false, 2.0),
  ]) {
    testWidgets(name, (tester) async {
      tester.view.physicalSize = const Size(1600, 1160);
      tester.view.devicePixelRatio = 2.0;
      addTearDown(tester.view.reset);
      const shapes = [('wide', 1280, 720), ('square', 800, 800), ('tall', 720, 1280)];
      Widget row(String state) => Row(
            crossAxisAlignment: CrossAxisAlignment.start,
            children: [
              for (final (shape, w, h) in shapes)
                Padding(
                  padding: const EdgeInsets.all(8),
                  child: VideoMessageBubble(
                    serverId: 'srv',
                    attachment: video('$state-$shape', w, h),
                    senderId: kFriendPeerId1,
                  ),
                ),
            ],
          );
      await tester.pumpWidget(RepaintBoundary(
        key: shotKey,
        child: ProviderScope(
          overrides: hollowTestOverrides(
              extra: [profileProvider.overrideWith(_Profiles.new)]),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
            builder: (context, child) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: TextScaler.linear(scale)),
              child: child!,
            ),
            home: Scaffold(
              body: Column(
                crossAxisAlignment: CrossAxisAlignment.start,
                children: [row('going'), row('failed')],
              ),
            ),
          ),
        ),
      ));
      final c = ProviderScope.containerOf(
          tester.element(find.byType(VideoMessageBubble).first));
      c.read(selectedServerProvider.notifier).state = 'srv';
      final vault = c.read(vaultStatusProvider.notifier);
      Future<void> settle() async {
        for (var i = 0; i < 4; i++) {
          await tester.runAsync(
              () => Future<void>.delayed(const Duration(milliseconds: 60)));
          await tester.pump(const Duration(milliseconds: 300));
        }
      }

      await settle();
      final bubbles = find.byType(VideoMessageBubble);
      // One playback slot: a later press only ends a video that plays.
      for (var i = 0; i < 6; i++) {
        await tester.tapAt(tester.getCenter(bubbles.at(i)));
        await tester.pump(const Duration(milliseconds: 50));
      }
      await tester.pump(const Duration(milliseconds: 600));
      for (final (shape, _, _) in shapes) {
        vault.onDownloadProgress('srv', 'going-$shape', 'fetching', 0.45);
        vault.onDownloadFailed(
            'srv', 'failed-$shape', '1/3 shard holders online, author offline');
      }
      await settle();
      expect(tester.takeException(), isNull);

      await shoot(tester, name);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 3));
    });
  }
  for (final light in [false, true]) {
    final name = light ? 'hover_light' : 'hover_dark';
    testWidgets(name, (tester) async {
      tester.view.physicalSize = const Size(720, 420);
      tester.view.devicePixelRatio = 2.0;
      addTearDown(tester.view.reset);
      await tester.pumpWidget(RepaintBoundary(
        key: shotKey,
        child: ProviderScope(
          overrides: hollowTestOverrides(),
          child: MaterialApp(
            debugShowCheckedModeBanner: false,
            theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
            home: Scaffold(
              body: Center(
                child: VideoMessageBubble(
                    serverId: 'srv',
                    attachment: video('hover', 1280, 720),
                    senderId: kFriendPeerId1),
              ),
            ),
          ),
        ),
      ));
      final bubble = find.byType(VideoMessageBubble);
      final c = ProviderScope.containerOf(tester.element(bubble));
      c.read(selectedServerProvider.notifier).state = 'srv';
      Future<void> settle() async {
        for (var i = 0; i < 4; i++) {
          await tester.runAsync(
              () => Future<void>.delayed(const Duration(milliseconds: 60)));
          await tester.pump(const Duration(milliseconds: 300));
        }
      }

      await settle();
      await tester.tap(bubble);
      await tester.pump(const Duration(milliseconds: 600));
      c
          .read(vaultStatusProvider.notifier)
          .onDownloadProgress('srv', 'hover', 'fetching', 0.45);
      await settle();
      final mouse = await tester.createGesture(kind: PointerDeviceKind.mouse);
      await mouse.addPointer(location: tester.getCenter(find.text('Stop')));
      await settle();
      expect(tester.takeException(), isNull);
      await shoot(tester, name);
      await mouse.removePointer();
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 3));
    });
  }
}
