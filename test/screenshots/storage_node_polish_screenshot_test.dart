import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart' show defaultTargetPlatform;
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/profile_provider.dart';
import 'package:hollow/src/core/providers/settings_place_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/audio_probe_service.dart';
import 'package:hollow/src/core/services/audio_transcode_service.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/rust/api/network.dart' show NetworkEvent;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/message_text_parser.dart'
    show debugTouchFormOverride;
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show debugMobileMediaPlatform;
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_settings_tab.dart';
import 'package:hollow/src/ui/settings/settings_catalog.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_pages.dart';
import 'package:hollow/src/ui/settings/settings_place.dart';
import 'package:visibility_detector/visibility_detector.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The storage node polish surfaces (S9 findings), each driven the way the app
/// drives it: a large send being prepared, a card after the friend's answer
/// moved, progress in one unit, a sound file Windows cannot play, a slow Save,
/// a node nobody looked at yet, and the profile line after a failed download.
///
/// Output: $HOLLOW_SHOT_DIR/storage_node_polish, else build/ui_screenshots/...
final _desktop = TargetPlatformVariant.only(TargetPlatform.windows);
final _phone = TargetPlatformVariant.only(TargetPlatform.android);

const _maya = kFriendPeerId1;
final _now = DateTime(2026, 12, 22, 14, 30);

class _Api implements RustLibApi {
  Map<String, node_api.PlacementFfi> rows = {};
  node_api.NodeLinkFfi? link;
  Completer<void>? exporting;

  @override
  List<node_api.PlacementFfi> crateApiStorageNodeStorageNodePlacements(
          {required List<String> fileIds}) =>
      [for (final f in fileIds) if (rows[f] != null) rows[f]!];

  @override
  node_api.NodeLinkFfi crateApiStorageNodeStorageNodeLink(
          {required String friend}) =>
      friend == _maya && link != null ? link! : throw 'none';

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
    Uint8List? posterBytes,
    String? album,
  }) async =>
      false;

  @override
  Future<BigInt> crateApiAtRestExportAtRest(
      {required String srcPath, required String destPath}) async {
    await exporting?.future;
    return BigInt.one;
  }

  @override
  Future<Uint8List> crateApiAtRestReadAtRestRange(
      {required String path, required BigInt offset, required int len}) async {
    await exporting?.future;
    return Uint8List(0);
  }

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'x',
        fileExt: 'zip',
        mimeType: '',
        sizeBytes: BigInt.one,
        chunkCount: 0,
        chunksReceived: 0,
        isImage: false,
        contextType: 'dm',
        contextId: _maya,
        senderId: 'me',
        isMine: true,
        createdAt: 1,
      );

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Picker extends FilePicker {
  @override
  Future<String?> saveFile({
    String? dialogTitle,
    String? fileName,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Uint8List? bytes,
    bool lockParentWindow = false,
  }) async =>
      '/home/me/Documents/$fileName';
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

storage_api.UserProfile _profile(String id, String name) =>
    storage_api.UserProfile(
      peerId: id,
      displayName: name,
      status: '',
      aboutMe: '',
      updatedAt: 1,
      twitchUsername: '',
      showcaseBoard: '',
      avatarFrame: '',
      avatarAnim: '',
      bannerAnim: '',
      supportCreds: '',
      nameColor: '',
      background: '',
    );

class _Profiles extends ProfileNotifier {
  @override
  Map<String, storage_api.UserProfile> build() => {
        _maya: _profile(_maya, 'Maya'),
        kLocalPeerId: _profile(kLocalPeerId, 'Alex'),
      };
}

class _Friends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {
        _maya: const FriendInfo(
          peerId: _maya,
          status: 'accepted',
          direction: '',
          requestedAt: 1,
          updatedAt: 1,
        ),
      };
}

ChatMessage _msg(String id, bool me, int minutesAgo,
        {String text = '', FileAttachment? file, String? album}) =>
    ChatMessage(
      text: text,
      isMe: me,
      messageId: id,
      albumId: album,
      timestamp: _now.subtract(Duration(minutes: minutesAgo)),
      fileAttachment: file,
    );

FileAttachment _file(String id, String name, int bytes,
        {bool complete = true, String? path}) =>
    FileAttachment(
      fileId: id,
      fileName: name,
      fileExt: name.split('.').last,
      mimeType: '',
      sizeBytes: bytes,
      isImage: false,
      totalChunks: 0,
      isComplete: complete,
      diskPath: path,
    );

const _mb = 1024 * 1024;

class _Chat extends ChatNotifier {
  _Chat(this.files);
  final List<ChatMessage> files;

  @override
  Map<String, List<ChatMessage>> build() => {
        _maya: [
          _msg('m1', false, 50, text: 'Send me the edit before you go?'),
          _msg('m2', true, 48, text: 'On its way, it is a big one.'),
          ...files,
        ],
      };
}

final _health = StateProvider<OwnNodeHealth>((_) => OwnNodeHealth.checking);

/// The node answers the first look anyone takes at it.
class _Actions extends NodeActions {
  _Actions(this.ref) : super(onChanged: _none);
  final Ref ref;
  static void _none() {}

  @override
  Future<void> test() async =>
      ref.read(_health.notifier).state = OwnNodeHealth.ok;
}

node_api.PlacementFfi _placed(String fid, {required bool unanswered}) =>
    node_api.PlacementFfi(
      fileId: fid,
      state: 'placed',
      sent: BigInt.one,
      total: BigInt.one,
      nodeOnly: true,
      friendDeclined: false,
      friendUnanswered: unanswered,
    );

const _usingIt = node_api.NodeLinkFfi(
  weOffer: false,
  theyOffer: true,
  weAccepted: true,
  theirNodeHome: false,
  ourHost: '',
  theirHost: 'files.maya.example',
);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  const shotKey = Key('screenshot-boundary');
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/storage_node_polish';
  final api = _Api();
  late Directory tmp;

  setUpAll(() async {
    RustLib.initMock(api: api);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    FilePicker.platform = _Picker();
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

  setUp(() {
    api
      ..rows = {}
      ..link = null
      ..exporting = null;
    tmp = Directory.systemTemp.createTempSync('node_polish');
  });
  tearDown(() => tmp.deleteSync(recursive: true));

  /// A file of [bytes] on disk without writing them.
  String big(String name, int bytes) {
    final f = File('${tmp.path}/$name');
    f.openSync(mode: FileMode.write)
      ..truncateSync(bytes)
      ..closeSync();
    return f.path;
  }

  Future<void> capture(WidgetTester tester, String name) async {
    final boundary =
        tester.renderObject<RenderRepaintBoundary>(find.byKey(shotKey));
    await tester.runAsync(() async {
      final image = await boundary.toImage();
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      image.dispose();
      if (data == null) return;
      final file = File('$outDir/$name.png');
      file.parent.createSync(recursive: true);
      file.writeAsBytesSync(data.buffer.asUint8List());
    });
  }

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 20)));
      await tester.pump(const Duration(milliseconds: 100));
    }
  }

  ProviderContainer? live;
  Future<void> finish(WidgetTester tester) async {
    HollowToast.dismissCurrent();
    await tester.pumpWidget(const SizedBox());
    live?.dispose();
    live = null;
    await tester.pump(const Duration(hours: 2));
  }

  List<Override> overrides(List<ChatMessage> files,
          {bool node = false,
          NodeSharingView sharing = const NodeSharingView(mode: 'all')}) =>
      hollowTestOverrides(extra: [
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        profileProvider.overrideWith(_Profiles.new),
        friendsProvider.overrideWith(_Friends.new),
        chatProvider.overrideWith(() => _Chat(files)),
        nodeSharingProvider.overrideWithValue(sharing),
        ownNodeReadFailedProvider.overrideWithValue(false),
        nodeActionsProvider.overrideWith(_Actions.new),
        ownNodeViewProvider.overrideWith((ref) => node
            ? OwnNodeView(
                endpoint: 'https://node.vitalii.example',
                nodeId: '7f3ac1e09b2d48f6a5c3e71d0b9f42a8',
                fingerprint: '7f3a-c1e0-9b2d-48f6-a5c3-e71d-0b9f-42a8',
                health: ref.watch(_health),
                checkedAt: ref.watch(_health) == OwnNodeHealth.checking
                    ? null
                    : DateTime.now(),
                usedBytes: ref.watch(_health) == OwnNodeHealth.checking
                    ? null
                    : 12 * 1024 * _mb,
                quotaBytes: ref.watch(_health) == OwnNodeHealth.checking
                    ? null
                    : 500 * 1024 * _mb,
              )
            : null),
      ]);

  Future<ProviderContainer> pump(WidgetTester tester,
      {required Size size,
      required bool light,
      required List<Override> with_,
      required Widget home,
      GlobalKey<NavigatorState>? nav}) async {
    tester.view.physicalSize = size;
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    debugTouchFormOverride = defaultTargetPlatform == TargetPlatform.android;
    debugMobileMediaPlatform = debugTouchFormOverride;
    addTearDown(() {
      debugTouchFormOverride = null;
      debugMobileMediaPlatform = null;
    });
    final c = live = ProviderContainer(overrides: with_);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: RepaintBoundary(
        key: shotKey,
        child: MaterialApp(
          navigatorKey: nav,
          debugShowCheckedModeBanner: false,
          theme: light ? HollowThemeData.light() : HollowThemeData.dark(),
          home: home,
        ),
      ),
    ));
    await settle(tester);
    return c;
  }

  const desk = Size(900, 640);
  const phoneSize = Size(375, 667);

  /// The DM with Maya, in the pane or in the phone's route.
  Future<ProviderContainer> dm(
      WidgetTester t, bool phone, bool light, List<Override> with_) async {
    if (!phone) {
      return pump(t,
          size: desk,
          light: light,
          with_: with_,
          home: const Scaffold(body: ChatPane(peerId: _maya)));
    }
    final nav = GlobalKey<NavigatorState>();
    final c = await pump(t,
        size: phoneSize,
        light: light,
        with_: with_,
        nav: nav,
        home: const Scaffold(body: SizedBox()));
    unawaited(nav.currentState!.push(hollowMobileRoute<void>(
      settings: const RouteSettings(name: MobileChatRoute.routeName),
      builder: (_) => const MobileChatRoute(peerId: _maya),
    )));
    await t.pump();
    await t.pump(const Duration(milliseconds: 400));
    await settle(t);
    return c;
  }

  for (final (look, phone, light) in [
    ('desktop_dark', false, false),
    ('desktop_light', false, true),
    ('phone_dark', true, false),
    ('phone_light', true, true),
  ]) {
    final variant = phone ? _phone : _desktop;

    testWidgets('1 preparing, $look', (t) async {
      final zip = big('Studio session raw takes.zip', 860 * _mb);
      final a = big('dawn.mp4', 400 * _mb), b = big('ridge.mp4', 700 * _mb);
      final c = await dm(t, phone, light, overrides([
        _msg('p1', true, 40,
            text: 'All the takes, unedited.',
            file: _file('p1', 'Studio session raw takes.zip', 860 * _mb)),
        _msg('p2', true, 30,
            file: _file('p2', 'dawn.mp4', 400 * _mb, path: a), album: 'al'),
        _msg('p3', true, 30,
            file: _file('p3', 'ridge.mp4', 700 * _mb, path: b), album: 'al'),
      ]));
      final n = c.read(fileTransferProvider.notifier);
      for (final (id, path) in [('p1', zip), ('p2', a), ('p3', b)]) {
        unawaited(n.sendFile(
            peerId: _maya, filePath: path, messageId: id, viaNode: true));
      }
      await settle(t);
      final events = c.read(eventStreamProvider.notifier);
      for (final (id, sent) in [('p1', 38), ('p2', 70), ('p3', 20)]) {
        events.debugDispatch(NetworkEvent.largePass(
            messageId: id,
            name: 'x',
            sent: BigInt.from(sent),
            total: BigInt.from(100),
            done: false));
      }
      await settle(t);
      await capture(t, '1_preparing_$look');
      for (final id in ['p1', 'p2', 'p3']) {
        events.debugDispatch(
            NetworkEvent.fileFailed(fileId: id, error: 'over'));
      }
      await finish(t);
    }, variant: variant);

    testWidgets('8 a large send that did not go out, $look', (t) async {
      final zip = big('Studio session raw takes.zip', 860 * _mb);
      final a = big('dawn.mp4', 400 * _mb), b = big('ridge.mp4', 700 * _mb);
      final c = await dm(t, phone, light, overrides([
        _msg('p1', true, 40,
            text: 'All the takes, unedited.',
            file: _file('p1', 'Studio session raw takes.zip', 860 * _mb,
                path: zip)),
        _msg('p2', true, 30,
            file: _file('p2', 'dawn.mp4', 400 * _mb, path: a), album: 'al'),
        _msg('p3', true, 30,
            file: _file('p3', 'ridge.mp4', 700 * _mb, path: b), album: 'al'),
      ]));
      final n = c.read(fileTransferProvider.notifier);
      for (final (id, path) in [('p1', zip), ('p2', a), ('p3', b)]) {
        unawaited(n.sendFile(
            peerId: _maya, filePath: path, messageId: id, viaNode: true));
      }
      await settle(t);
      final events = c.read(eventStreamProvider.notifier);
      for (final (id, error) in [
        ('p1', 'storage_node:source_changed'),
        ('p3', 'storage_node:no_space'),
      ]) {
        events.debugDispatch(NetworkEvent.fileFailed(fileId: id, error: error));
      }
      await settle(t);
      await capture(t, '8_not_sent_$look');
      await finish(t);
    }, variant: variant);

    // Ordinary files and ones for our storage node, refused side by side.
    testWidgets('9 one card for both ways to fail, $look', (t) async {
      // No posters: a real decoder's timeout outlives the test.
      VideoThumbnailService.debugNativeFrames = false;
      VideoThumbnailService.debugFfmpegPath = '/no/ffmpeg';
      addTearDown(() {
        VideoThumbnailService.debugNativeFrames = null;
        VideoThumbnailService.debugFfmpegPath = null;
      });
      Future<void> shoot(String name,
          List<(String, String, int, String?, String?)> files) async {
        final paths = {
          for (final (id, file, mb, _, _) in files) id: big(file, mb * _mb)
        };
        final c = await dm(t, phone, light, overrides([
          for (final (id, file, mb, _, album) in files)
            _msg(id, true, 40,
                text: id == 'l1' ? 'All the takes, unedited.' : '',
                file: _file(id, file, mb * _mb, path: paths[id]),
                album: album),
        ]));
        final n = c.read(fileTransferProvider.notifier);
        for (final (id, _, mb, _, album) in files) {
          unawaited(n.sendFile(
              peerId: _maya,
              filePath: paths[id]!,
              messageId: id,
              album: album,
              viaNode: mb > 34));
        }
        await settle(t);
        final events = c.read(eventStreamProvider.notifier);
        for (final (id, _, _, error, _) in files) {
          events.debugDispatch(error == null
              ? NetworkEvent.largePass(
                  messageId: id,
                  name: 'x',
                  sent: BigInt.from(62),
                  total: BigInt.from(100),
                  done: false)
              : NetworkEvent.fileFailed(fileId: id, error: error));
        }
        HollowToast.dismissCurrent();
        await settle(t);
        await capture(t, '9_${name}_$look');
        KeepAliveController.instance.resetForTest();
        await finish(t);
      }

      await shoot('single', [
        ('l1', 'Studio session raw takes.zip', 860, kRefusedNodeFriend, null),
        ('o1', 'passport scan.heic', 2, kRefusedDetails, null),
        ('l2', 'Panorama, full size.tif', 300, kRefusedTooBigToClean, null),
        ('l3', 'dawn over the lake.mp4', 700, null, null),
      ]);
      await shoot('album', [
        ('a1', 'dawn.mp4', 400, null, 'al'),
        ('a2', 'ridge.mp4', 700, kRefusedNoSpace, 'al'),
        ('a3', 'beach.mp4', 4, 'Image conversion failed', 'al'),
        ('a4', 'notes.pdf', 2, kRefusedDetails, 'al'),
      ]);
      await shoot('album_one', [
        ('a1', 'dawn.mp4', 400, null, 'al'),
        ('a2', 'ridge at the very end of the valley.mp4', 700,
            kRefusedSourceChanged, 'al'),
      ]);
    }, variant: variant);

    // What a restart shows of the sends the last run left (`large_sends`).
    testWidgets('10 after a restart, $look', (t) async {
      VideoThumbnailService.debugNativeFrames = false;
      VideoThumbnailService.debugFfmpegPath = '/no/ffmpeg';
      addTearDown(() {
        VideoThumbnailService.debugNativeFrames = null;
        VideoThumbnailService.debugFfmpegPath = null;
      });
      const files = [
        ('r1', 'Studio session raw takes.zip', 860, 'waits', null),
        ('r2', 'dawn over the lake.zip', 700, kRefusedSourceGone, null),
        ('r3', 'Panorama, full size.zip', 300, kRefusedTooOld, null),
        ('a1', 'dawn.mp4', 4, 'sent', 'al'),
        ('a2', 'beach.mp4', 4, 'Image conversion failed', 'al'),
        ('a3', 'ridge.mp4', 700, 'waits', 'al'),
      ];
      final paths = {
        for (final (id, name, mb, how, _) in files)
          id: how == kRefusedSourceGone
              ? '${tmp.path}/none/$name'
              : big(name, mb * _mb)
      };
      final c = await dm(t, phone, light, overrides([
        for (final (id, name, mb, _, album) in files)
          _msg(id, true, 40,
              text: id == 'r1' ? 'All the takes, unedited.' : '',
              file: _file(id, name, mb * _mb, path: paths[id]),
              album: album),
      ]));
      final n = c.read(fileTransferProvider.notifier);
      for (final (id, name, mb, how, album) in files) {
        if (mb < 34) continue;
        n.restoreSend(node_api.LargeSendFfi(
          messageId: id,
          peerId: _maya,
          text: '',
          fileName: name,
          fileExt: name.split('.').last,
          isImage: false,
          sizeBytes: BigInt.from(mb * _mb),
          album: album,
          timestamp: 0,
          path: paths[id],
          failed: how == 'waits' ? null : how,
          running: false,
          previewDue: false,
        ));
      }
      unawaited(n.sendFile(
          peerId: _maya, filePath: paths['a2']!, messageId: 'a2', album: 'al'));
      await settle(t);
      n.onFileFailed('a2', 'Image conversion failed');
      await settle(t);
      await capture(t, '10_after_restart_$look');
      await finish(t);
    }, variant: variant);

    testWidgets('2 a node nobody looked at yet, $look', (t) async {
      final with_ = overrides(const [], node: true);
      if (phone) {
        await pump(t,
            size: phoneSize,
            light: light,
            with_: with_,
            home: MobileSettingsSubPage(
              title: SettingsCategory.storageNode.label,
              child: SettingsDensity(
                touch: true,
                child: SingleChildScrollView(
                  padding: const EdgeInsets.fromLTRB(HollowSpacing.lg,
                      HollowSpacing.sm, HollowSpacing.lg, HollowSpacing.xl),
                  child: settingsPageFor(SettingsCategory.storageNode),
                ),
              ),
            ));
      } else {
        final c = await pump(t,
            size: desk,
            light: light,
            with_: with_,
            home: const Scaffold(body: SettingsPlace()));
        openSettings(c.read, category: SettingsCategory.storageNode);
        await settle(t);
      }
      await capture(t, '2_status_$look');
      await finish(t);
    }, variant: variant);

    testWidgets('3 the friend answered, or is offered nothing, $look',
        (t) async {
      for (final (name, sharing) in [
        ('accepted', const NodeSharingView(mode: 'all')),
        ('nobody', const NodeSharingView()),
      ]) {
        api
          ..link = const node_api.NodeLinkFfi(
              weOffer: true,
              theyOffer: false,
              theirNodeHome: false,
              ourHost: '',
              theirHost: '')
          ..rows = {'own': _placed('own', unanswered: true)};
        final c = await dm(t, phone, light, overrides([
          _msg('m3', true, 40,
              file: _file('own', 'Studio session raw takes.zip', 860 * _mb)),
        ], node: true, sharing: sharing));
        if (name == 'accepted') {
          api.rows = {'own': _placed('own', unanswered: false)};
        } else {
          api.link = const node_api.NodeLinkFfi(
              weOffer: false,
              theyOffer: false,
              theirNodeHome: false,
              ourHost: '',
              theirHost: '');
        }
        c.read(eventStreamProvider.notifier).debugDispatch(
            const NetworkEvent.nodeLinkChanged(peer: _maya));
        await settle(t);
        await capture(t, '3_${name}_$look');
        await finish(t);
      }
    }, variant: variant);

    testWidgets('4 a sound file Windows cannot play, $look', (t) async {
      AudioProbeService.debugRunner =
          (_, _) async => ProcessResult(0, 1, '', '');
      AudioTranscodeService.debugRunner =
          (_, _) async => ProcessResult(0, 1, '', '');
      AudioTranscodeService.debugIsWindows = true;
      addTearDown(() {
        AudioProbeService.debugRunner = null;
        AudioTranscodeService.debugRunner = null;
        AudioTranscodeService.debugIsWindows = null;
      });
      final ogg = big('Rehearsal.ogg', 51 * _mb);
      await dm(t, phone, light, overrides([
        _msg('m3', false, 40,
            file: _file('ogg', 'Rehearsal.ogg', 51 * _mb, path: ogg)),
      ]));
      await t.tap(find.bySemanticsLabel('Play Rehearsal.ogg'));
      for (var i = 0; i < 4; i++) {
        await settle(t);
      }
      await capture(t, '4_ogg_$look');
      await finish(t);
    }, variant: variant);

    testWidgets('5 a slow Save, $look', (t) async {
      api.exporting = Completer<void>();
      t.binding.defaultBinaryMessenger.setMockMethodCallHandler(
          const MethodChannel('hollow/save_sheet'), (_) async => 'content://x');
      final path = big('takes.zip', 188 * _mb);
      await dm(t, phone, light, overrides([
        _msg('m3', false, 40,
            file: _file('zip', 'Studio session raw takes.zip', 188 * _mb,
                path: path)),
      ]));
      await t.tap(
          find.bySemanticsLabel('Save Studio session raw takes.zip').last);
      await settle(t);
      await t.pump(kPreparingAfter);
      await settle(t);
      await capture(t, '5_saving_$look');
      api.exporting!.complete();
      await settle(t);
      await finish(t);
    }, variant: variant);

    testWidgets('6 progress, $look', (t) async {
      final c = await dm(t, phone, light, overrides([
        _msg('m3', false, 40,
            file: _file('gb', 'Studio session raw takes.zip', 1024 * _mb,
                complete: false)),
        _msg('m4', false, 30,
            file: _file('snd', 'Rehearsal.wav', 1536 * _mb, complete: false)),
        _msg('m5', false, 20,
            file: _file('mb', 'color_grade.drp', 120 * _mb, complete: false)),
      ]));
      c.read(fileTransferProvider.notifier)
        ..onFileProgress('gb', 1000, 1024)
        ..onFileProgress('snd', 300, 1536)
        ..onFileProgress('mb', 1, 240);
      await settle(t);
      await capture(t, '6_progress_$look');
      await finish(t);
    }, variant: variant);

    testWidgets('7 the profile line after a failed download, $look',
        (t) async {
      api.link = _usingIt;
      final c = await dm(t, phone, light, overrides([
        _msg('m3', false, 40,
            file: _file('gb', 'Studio session raw takes.zip', 860 * _mb,
                complete: false)),
      ]));
      if (phone) {
        await t.tap(find.bySemanticsLabel(RegExp('^Profile of Maya')));
      } else {
        c.read(dmProfilePanelProvider.notifier).state = true;
      }
      await settle(t);
      api.link = const node_api.NodeLinkFfi(
        weOffer: false,
        theyOffer: true,
        weAccepted: true,
        weReachTheirs: false,
        theirNodeHome: false,
        ourHost: '',
        theirHost: 'files.maya.example',
      );
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.fileAvailability(
              fileId: 'gb',
              state: FileAvailabilityState.nodeWaiting,
              peerId: _maya));
      await settle(t);
      await capture(t, '7_profile_$look');
      await finish(t);
    }, variant: variant);
  }

  test('the big files stand over the send limit', () {
    expect(fileTooLargeToSend(51 * _mb), isTrue);
    expect(FileAttachmentWidget, isNotNull);
  });
}
