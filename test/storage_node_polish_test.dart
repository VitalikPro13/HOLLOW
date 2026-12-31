// The storage node polish list (S9 findings, Dec 22): what a large send says
// before its post exists, a node status that resolves by itself, a card that
// follows the friend's answer, and four smaller silences.

import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/friends_provider.dart';
import 'package:hollow/src/core/providers/node_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/services/attachment_export.dart';
import 'package:hollow/src/core/services/audio_probe_service.dart';
import 'package:hollow/src/core/services/audio_transcode_service.dart';
import 'package:hollow/src/core/services/keep_alive_controller.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/rust/api/network.dart' show NetworkEvent;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/attachment_actions.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/chat/own_placement_line.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart';
import 'package:hollow/src/ui/components/attachment_image.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/media/fullscreen_media_chrome.dart'
    show debugMobileMediaPlatform;
import 'package:hollow/src/ui/storage_node/storage_node_settings.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:visibility_detector/visibility_detector.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _preparing = 'Preparing to send';
const _waiting = 'Waiting to send';
const _noSpace =
    "This file wasn't sent. This device didn't have enough free space.";
const _placedLine = 'On your storage box';
const _mb = 1024 * 1024;

class _Api implements RustLibApi {
  Map<String, node_api.PlacementFfi> rows = {};
  node_api.NodeLinkFfi link = _link();
  /// Null: the store cannot be read.
  List<storage_api.StoredMessage>? messages = const [];

  /// The post a stored file belongs to.
  Map<String, String> posts = {};
  Completer<void>? exporting;

  /// Every send handed to the node, and what the node was asked to delete.
  final sent = <({String mid, String path, String text, String? album})>[];
  final deleted = <String>[];
  Object? sendFails;
  int minted = 0;

  /// Rust's rows of large sends without a post, and the ones it was told to
  /// end. Null: they cannot be read.
  List<node_api.LargeSendFfi>? sends = [];
  final ended = <String>[];

  /// The previews the app handed over for its large sends.
  final previews = <({String mid, int? width, int? height, int poster})>[];

  @override
  Future<void> crateApiStorageNodeStorageNodeLargeSendPreview(
      {required String messageId,
      int? width,
      int? height,
      Uint8List? poster}) async {
    previews.add((
      mid: messageId,
      width: width,
      height: height,
      poster: poster?.length ?? 0
    ));
  }

  /// False while the database cannot say whether a post is stored.
  bool postsRead = true;

  @override
  Future<bool> crateApiStorageNodeStorageNodeLargeSendStored(
          {required String messageId}) async =>
      postsRead
          ? posts.containsValue(messageId) ||
              (messages ?? const []).any((m) => m.messageId == messageId)
          : throw 'locked';

  /// Holds the node's answer to a send.
  Completer<void>? sending;

  @override
  Future<List<node_api.LargeSendFfi>>
      crateApiStorageNodeStorageNodeLargeSends() async =>
          [...sends ?? (throw 'locked')];

  @override
  Future<bool> crateApiStorageNodeStorageNodeEndLargeSend(
      {required String messageId}) async {
    ended.add(messageId);
    final held = sends!.any((s) => s.messageId == messageId);
    sends!.removeWhere((s) => s.messageId == messageId);
    return held;
  }

  @override
  String crateApiNetworkMintDmMessageId({required String peerId}) =>
      'again-${++minted}';

  @override
  Future<void> crateApiNetworkDeleteDmMessage(
          {required String peerId, required String messageId}) async =>
      deleted.add(messageId);

  @override
  Future<String> crateApiNetworkStartNode() async => kLocalPeerId;

  @override
  Future<int> crateApiStorageResetStaleFiles() async => 0;

  @override
  List<node_api.PlacementFfi> crateApiStorageNodeStorageNodePlacements(
          {required List<String> fileIds}) =>
      [for (final f in fileIds) if (rows[f] != null) rows[f]!];

  @override
  node_api.NodeLinkFfi crateApiStorageNodeStorageNodeLink(
          {required String friend}) =>
      link;

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'takes.zip',
        fileExt: 'zip',
        mimeType: '',
        sizeBytes: BigInt.from(200 * _mb),
        chunkCount: 0,
        chunksReceived: 0,
        isImage: false,
        messageId: posts[fileId],
        contextType: 'dm',
        contextId: kFriendPeerId1,
        senderId: 'me',
        isMine: true,
        createdAt: 1,
      );

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async {
    await loading?.future;
    return messages ?? (throw 'locked');
  }

  /// Holds the answer to a chat being loaded.
  Completer<void>? loading;

  /// What a scroll-up answers, and the post it asked from.
  List<storage_api.StoredMessage> older = const [];
  String? olderBefore;

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
      {required String peerId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    olderBefore = beforeMid;
    return older;
  }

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
  }) async {
    if (sendFails case final e?) throw e;
    await sending?.future;
    sent.add(
        (mid: messageId, path: filePath, text: messageText, album: album));
    return false;
  }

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
  Future<void> crateApiAtRestHoldMedia(
      {required String path, required bool held}) async {}

  @override
  String crateApiStorageSafeSaveName({required String raw}) => raw;

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  Future<void> crateApiNetworkSyncReadMarker(
      {required String key, required String messageId}) async {}

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

node_api.NodeLinkFfi _link({bool weOffer = true}) => node_api.NodeLinkFfi(
    weOffer: weOffer,
    theyOffer: false,
    theirNodeHome: false,
    ourHost: '',
    theirHost: '');

node_api.PlacementFfi _row(String fid, String state,
        {int sent = 0,
        int total = 0,
        bool declined = false,
        bool unanswered = false}) =>
    node_api.PlacementFfi(
      fileId: fid,
      state: state,
      sent: BigInt.from(sent),
      total: BigInt.from(total),
      nodeOnly: true,
      friendDeclined: declined,
      friendUnanswered: unanswered,
    );

FileAttachment _file(String id, String name, int bytes,
        {String? path, bool complete = true}) =>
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

const _node = OwnNodeView(
  endpoint: 'https://node.example.org/',
  nodeId: '7f3ac1e09b2d48f6a5c3e71d0b9f42a8',
  fingerprint: '7f3a-c1e0-9b2d-48f6-a5c3-e71d-0b9f-42a8',
);

OwnNodeView _seen(OwnNodeHealth h) => OwnNodeView(
      endpoint: _node.endpoint,
      nodeId: _node.nodeId,
      fingerprint: _node.fingerprint,
      health: h,
      checkedAt: h == OwnNodeHealth.checking ? null : DateTime(2026, 12, 22),
    );

/// Our node as the settings page sees it; a look answers with [answer].
final _own = StateProvider<OwnNodeView?>((_) => _node);

class _Looks extends NodeActions {
  _Looks(this.ref) : super(onChanged: _none);
  final Ref ref;
  static void _none() {}

  static int looks = 0;
  static OwnNodeHealth? answer = OwnNodeHealth.ok;
  static bool fails = false;
  static Completer<void>? hold;

  @override
  Future<void> test() async {
    looks++;
    await hold?.future;
    if (fails) throw 'No storage box is set';
    // As the real one: every action makes the views read again.
    ref.read(_own.notifier).state =
        _seen(answer ?? ref.read(_own)?.health ?? OwnNodeHealth.checking);
  }
}

class _Friend extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => {
        kFriendPeerId1: const FriendInfo(
          peerId: kFriendPeerId1,
          status: 'accepted',
          direction: '',
          requestedAt: 1,
          updatedAt: 1,
        ),
      };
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

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory tmp;

  setUpAll(() {
    RustLib.initMock(api: api);
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    FilePicker.platform = _Picker();
  });
  setUp(() {
    api
      ..rows = {}
      ..link = _link()
      ..messages = const []
      ..posts = {}
      ..postsRead = true
      ..older = const []
      ..olderBefore = null
      ..exporting = null
      ..sendFails = null
      ..sends = []
      ..sending = null
      ..loading = null
      ..minted = 0;
    api.ended.clear();
    api.previews.clear();
    api.sent.clear();
    api.deleted.clear();
    _Looks.looks = 0;
    _Looks.answer = OwnNodeHealth.ok;
    _Looks.fails = false;
    _Looks.hold = null;
    tmp = Directory.systemTemp.createTempSync('node_polish');
  });
  tearDown(() {
    KeepAliveController.instance.resetForTest();
    tmp.deleteSync(recursive: true);
  });

  String big(String name, int bytes) {
    final f = File('${tmp.path}/$name');
    f.openSync(mode: FileMode.write)
      ..truncateSync(bytes)
      ..closeSync();
    return f.path;
  }

  Future<void> settle(WidgetTester tester, {int turns = 6}) async {
    for (var i = 0; i < turns; i++) {
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 5)));
      await tester.pump();
    }
  }

  Future<ProviderContainer> pump(WidgetTester tester, Widget child,
      {List<Override> extra = const []}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        friendsProvider.overrideWith(_Friend.new),
        ...extra,
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
            body: Align(alignment: Alignment.topLeft, child: child)),
      ),
    ));
    await tester.pump();
    return ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
  }

  NetworkEvent pass(String id, int sent) => NetworkEvent.largePass(
      messageId: id,
      name: 'x',
      sent: BigInt.from(sent),
      total: BigInt.from(100),
      done: false);
  NetworkEvent failed(String id) =>
      NetworkEvent.fileFailed(fileId: id, error: 'storage_node:no_space');

  group('1. a large send says it is being prepared', () {
    Future<void> send(ProviderContainer c, WidgetTester tester, String id,
        String path,
        {bool viaNode = true}) async {
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: id,
          viaNode: viaNode));
      await settle(tester);
    }

    testWidgets('from the press on, until the send fails', (tester) async {
      final path = big('takes.zip', 200 * _mb);
      final c = await pump(
          tester,
          FileAttachmentWidget(
              attachment: _file('m1', 'takes.zip', 200 * _mb), isMine: true));
      expect(find.text(_preparing), findsNothing);
      await send(c, tester, 'm1', path);
      expect(find.text(_preparing), findsOneWidget,
          reason: 'before the first report of the pass');

      final events = c.read(eventStreamProvider.notifier);
      events.debugDispatch(pass('m1', 38));
      await tester.pump();
      expect(find.text(_preparing), findsOneWidget);
      expect(find.bySemanticsLabel(RegExp('38%')), findsOneWidget);

      events.debugDispatch(failed('m1'));
      await tester.pump();
      expect(find.text(_preparing), findsNothing);
      // A report still on its way when the send failed.
      events.debugDispatch(pass('m1', 60));
      await tester.pump();
      expect(find.text(_preparing), findsNothing);
      events.debugDispatch(failed('m1'));
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('one line for an album, until its last file is through',
        (tester) async {
      final a = big('a.mp4', 50 * _mb), b = big('b.mp4', 60 * _mb);
      AlbumItem item(String id, String path, int mb) => AlbumItem(
            attachment: _file(id, '$id.mp4', mb * _mb, path: path),
            messageId: id,
            senderId: kLocalPeerId,
            timestampMs: 1,
            isMine: true,
          );
      final c = await pump(
          tester,
          SizedBox(
              width: 320,
              child: AlbumBubble(items: [item('a', a, 50), item('b', b, 60)])));
      await send(c, tester, 'a', a);
      await send(c, tester, 'b', b);
      expect(find.text(_preparing), findsOneWidget);
      final events = c.read(eventStreamProvider.notifier);
      events
        ..debugDispatch(pass('a', 90))
        ..debugDispatch(pass('b', 20));
      await tester.pump();
      expect(find.bySemanticsLabel(RegExp('20%')), findsOneWidget,
          reason: 'the file furthest from done');
      events.debugDispatch(failed('a'));
      await tester.pump();
      expect(find.text(_preparing), findsOneWidget);
      events.debugDispatch(failed('b'));
      await tester.pump();
      expect(find.text(_preparing), findsNothing);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    });

    testWidgets('an album of one video and a file has no line of its own',
        (tester) async {
      final a = big('a.mp4', 50 * _mb), z = big('z.zip', 60 * _mb);
      AlbumItem item(String id, String path) => AlbumItem(
            attachment: _file(id, path.split('/').last, 50 * _mb, path: path),
            messageId: id,
            senderId: kLocalPeerId,
            timestampMs: 1,
            isMine: true,
          );
      final c = await pump(
          tester,
          SizedBox(
              width: 320,
              child: AlbumBubble(items: [item('a', a), item('z', z)])));
      await send(c, tester, 'a', a);
      await send(c, tester, 'z', z);
      expect(find.text(_preparing), findsNWidgets(2), reason: 'one a file');
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(seconds: 10));
    });

    testWidgets('it ends when the stored post takes the card over, however '
        'the file was attached', (tester) async {
      final path = big('takes.zip', 200 * _mb);
      api
        ..posts = {'f1': 'm1'}
        ..rows = {'f1': _row('f1', 'queued')};
      final c = await pump(
        tester,
        Consumer(builder: (context, ref, _) {
          final list = ref.watch(chatProvider)[kFriendPeerId1] ?? const [];
          return Column(children: [
            for (final m in list)
              if (m.fileAttachment case final a?)
                FileAttachmentWidget(attachment: a, isMine: true),
          ]);
        }),
        extra: [chatProvider.overrideWith(ChatNotifier.new)],
      );
      c.read(chatProvider.notifier).addFileMessage(
          kFriendPeerId1, 'm1', 'takes.zip', 200 * _mb, 'zip', false, path);
      await send(c, tester, 'm1', path);
      expect(find.text(_preparing), findsOneWidget);

      // The row lands after `FileCompleted`, so only the placement is sure to
      // find it.
      api.messages = [_stored('m1', 'f1')];
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.filePlacement(
              fileId: 'f1',
              state: 'queued',
              sent: BigInt.zero,
              total: BigInt.one,
              nodeOnly: true));
      await settle(tester);
      expect(find.text(_preparing), findsNothing);
      expect(find.textContaining('Copying to your storage box'),
          findsOneWidget);
      expect(c.read(chatProvider)[kFriendPeerId1], hasLength(1));
      expect(c.read(fileTransferProvider)['m1'], isNull,
          reason: 'nothing is left of the send');
      KeepAliveController.instance.resetForTest();
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    });

    testWidgets('never for a file sent the ordinary way', (tester) async {
      final path = big('notes.zip', _mb);
      final c = await pump(
          tester,
          FileAttachmentWidget(
              attachment: _file('m1', 'notes.zip', _mb), isMine: true));
      await send(c, tester, 'm1', path);
      expect(find.text(_preparing), findsNothing);
      await send(c, tester, 'm1', path, viaNode: false);
      expect(find.text(_preparing), findsNothing);
    });
  });

  group('1b. a large send that did not go out', () {
    const tryAgain = 'Try again';

    /// The DM's own files, as the pane folds them, over the real chat list.
    Widget chat() => Consumer(builder: (context, ref, _) {
          final list = ref.watch(chatProvider)[kFriendPeerId1] ?? const [];
          final album = [for (final m in list) if (m.albumId != null) m];
          return SingleChildScrollView(
            child: SizedBox(
              width: 340,
              child: Column(children: [
                for (final m in list)
                  if (m.albumId == null || album.length < 2) ...[
                    if (m.text.isNotEmpty) Text(m.text),
                    if (m.fileAttachment case final a?)
                      FileAttachmentWidget(attachment: a, isMine: true),
                  ],
                if (album.length > 1)
                  AlbumBubble(
                      items: dmAlbumItems(album,
                          localPeerId: kLocalPeerId, peerId: kFriendPeerId1)),
              ]),
            ),
          );
        });

    Future<ProviderContainer> open(WidgetTester tester) =>
        pump(tester, chat(), extra: [
          chatProvider.overrideWith(ChatNotifier.new),
        ]);

    Future<String> send(WidgetTester tester, ProviderContainer c, String id,
        String name,
        {String text = '', String? album, bool image = false}) async {
      final path = big(name, 50 * _mb);
      c.read(chatProvider.notifier).addFileMessage(kFriendPeerId1, id, name,
          50 * _mb, name.split('.').last, image, path,
          text: text, albumId: album);
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: id,
          messageText: text,
          album: album,
          viaNode: true));
      await settle(tester);
      return path;
    }

    void fail(ProviderContainer c, String id,
            [String error = 'storage_node:no_space']) =>
        c.read(eventStreamProvider.notifier).debugDispatch(
            NetworkEvent.fileFailed(fileId: id, error: error));

    Future<void> done(WidgetTester tester) async {
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    }

    testWidgets('its card says why, and Try again sends the same file and '
        'caption as a new post', (tester) async {
      final c = await open(tester);
      final path =
          await send(tester, c, 'm1', 'takes.zip', text: 'All the takes');
      expect(find.text(tryAgain), findsNothing);
      fail(c, 'm1');
      await settle(tester);
      expect(find.text(_preparing), findsNothing);
      expect(find.text(_noSpace),
          findsOneWidget);
      expect(find.text('All the takes'), findsOneWidget);

      await tester.tap(find.text(tryAgain));
      await settle(tester);
      expect(api.sent, [
        (mid: 'm1', path: path, text: 'All the takes', album: null),
        (mid: 'again-1', path: path, text: 'All the takes', album: null),
      ]);
      final list = c.read(chatProvider)[kFriendPeerId1]!;
      expect([for (final m in list) m.messageId], ['again-1'],
          reason: 'one card, not two');
      expect(find.text(_preparing), findsOneWidget);
      expect(find.text(tryAgain), findsNothing);
      expect(c.read(fileTransferProvider)['m1'], isNull);

      fail(c, 'again-1');
      await settle(tester);
      expect(find.text(tryAgain), findsOneWidget, reason: 'as often as needed');
      await done(tester);
    });

    testWidgets('a failure with no words of its own still says it was not sent',
        (tester) async {
      final c = await open(tester);
      await send(tester, c, 'm1', 'takes.zip');
      fail(c, 'm1', 'the pass went missing');
      await settle(tester);
      expect(find.text("This file wasn't sent."), findsOneWidget);
      expect(find.text(tryAgain), findsOneWidget);
      await done(tester);
    });

    testWidgets('the node refusing the call reads the same', (tester) async {
      api.sendFails = 'Node is not running';
      final c = await open(tester);
      await send(tester, c, 'm1', 'takes.zip');
      expect(find.text(_preparing), findsNothing);
      expect(find.text("This file wasn't sent."), findsOneWidget);
      expect(find.text(tryAgain), findsOneWidget);
      await done(tester);
    });

    testWidgets('no Try again where the same file can only fail again',
        (tester) async {
      final c = await open(tester);
      await send(tester, c, 'm1', 'pano.zip');
      fail(c, 'm1', 'storage_node:too_big_to_clean');
      await settle(tester);
      expect(find.textContaining("This file wasn't sent."), findsOneWidget);
      expect(find.text(tryAgain), findsNothing);
      await done(tester);
    });

    testWidgets('nor once the file is gone', (tester) async {
      final c = await open(tester);
      final path = await send(tester, c, 'm1', 'takes.zip');
      File(path).deleteSync();
      fail(c, 'm1');
      await settle(tester);
      expect(find.text(_noSpace),
          findsOneWidget);
      expect(find.text(tryAgain), findsNothing);
      await done(tester);
    });

    testWidgets('an album names the file, marks it, and sends it again alone',
        (tester) async {
      final c = await open(tester);
      await send(tester, c, 'a', 'dawn.mp4', text: 'Morning', album: 'al');
      final ridge = await send(tester, c, 'b', 'ridge.mp4', album: 'al');
      expect(find.text('Not sent'), findsNothing);
      fail(c, 'b');
      await settle(tester);
      expect(find.textContaining('"ridge.mp4" wasn\'t sent.'), findsOneWidget);
      expect(find.textContaining('dawn.mp4'), findsNothing);
      expect(find.text('Not sent'), findsOneWidget);
      expect(find.text(_preparing), findsOneWidget,
          reason: 'the other one goes on');

      await tester.tap(find.text(tryAgain));
      await settle(tester);
      expect(api.sent.last,
          (mid: 'again-1', path: ridge, text: '', album: 'al'));
      expect(api.sent, hasLength(3));
      expect(find.text('Not sent'), findsNothing);
      expect(c.read(chatProvider)[kFriendPeerId1], hasLength(2));
      await done(tester);
    });

    testWidgets('a photo keeps its picture and never shows the raw code',
        (tester) async {
      final c = await open(tester);
      await send(tester, c, 'm1', 'pano.png', image: true);
      fail(c, 'm1');
      await settle(tester);
      expect(find.textContaining('storage_node:'), findsNothing);
      expect(
          find.byWidgetPredicate((w) => w is CantShowImage && w.caption != null),
          findsNothing,
          reason: 'the picture is not replaced by the reason');
      expect(find.text(_noSpace),
          findsOneWidget);
      await done(tester);
    });

    testWidgets('deleting it takes the card away and asks nobody',
        (tester) async {
      final c = await open(tester);
      await send(tester, c, 'm1', 'takes.zip');
      fail(c, 'm1');
      await settle(tester);
      final chats = c.read(chatProvider.notifier);
      await chats.deleteMessage(kFriendPeerId1, 'm1');
      await settle(tester);
      expect(c.read(chatProvider)[kFriendPeerId1], isEmpty);
      expect(c.read(fileTransferProvider)['m1'], isNull);
      expect(api.deleted, isEmpty, reason: 'nobody ever had it');
      await chats.deleteMessage(kFriendPeerId1, 'other');
      expect(api.deleted, ['other']);

      // Whatever its card says, a stored post is deleted for the friend too.
      await send(tester, c, 'm2', 'cuts.zip');
      fail(c, 'm2');
      await settle(tester);
      api.posts = {'f2': 'm2'};
      await chats.deleteMessage(kFriendPeerId1, 'm2');
      expect(api.deleted, ['other', 'm2']);
      await done(tester);
    });

    testWidgets('a file sent the ordinary way has the same card and is kept',
        (tester) async {
      final path = big('notes.zip', _mb);
      final c = await open(tester);
      c.read(chatProvider.notifier).addFileMessage(
          kFriendPeerId1, 'm1', 'notes.zip', _mb, 'zip', false, path);
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1, filePath: path, messageId: 'm1'));
      await settle(tester);
      fail(c, 'm1', 'Transfer failed');
      await settle(tester);
      expect(c.read(unsentFilesProvider).keys, ['m1']);
      expect(find.text("This file wasn't sent."), findsOneWidget);
      expect(find.text(tryAgain), findsOneWidget);
      await tester.runAsync(() =>
          c.read(chatProvider.notifier).deleteMessage(kFriendPeerId1, 'm1'));
      expect(api.deleted, isEmpty, reason: 'nobody ever had it');
      await done(tester);
    });

    group('a node that starts again inside the app', () {
      testWidgets('lost what the last one was preparing', (tester) async {
        final c = await open(tester);
        await send(tester, c, 'm1', 'takes.zip');
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        expect(find.text(_preparing), findsNothing);
        expect(find.text("This file wasn't sent."), findsOneWidget);
        expect(find.text(tryAgain), findsOneWidget);
        await done(tester);
      });

      testWidgets('but not a post that was stored just before',
          (tester) async {
        final c = await open(tester);
        await send(tester, c, 'm1', 'takes.zip');
        api
          ..posts = {'f1': 'm1'}
          ..rows = {'f1': _row('f1', 'queued')}
          ..messages = [_stored('m1', 'f1')];
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        expect(find.text("This file wasn't sent."), findsNothing);
        expect(find.textContaining('Copying to your storage box'),
            findsOneWidget);
        expect(c.read(fileTransferProvider)['m1'], isNull);
        await done(tester);
      });

      testWidgets('and claims nothing while the chat cannot be read',
          (tester) async {
        final c = await open(tester);
        await send(tester, c, 'm1', 'takes.zip');
        api
          ..messages = null
          ..postsRead = false;
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        expect(find.text(_preparing), findsOneWidget);
        await done(tester);
      });

      test('every start settles them before it listens', () async {
        final events = _Events();
        final c = ProviderContainer(overrides: [
          eventStreamProvider.overrideWith(() => events),
        ]);
        addTearDown(c.dispose);
        await c.read(nodeProvider.notifier).start();
        expect(events.calls, ['settle', 'listen']);
      });
    });
  });

  group('1c. a large send an earlier run left', () {
    const tryAgain = 'Try again';

    node_api.LargeSendFfi left(String id, String name,
            {String text = '',
            String? album,
            String? failed,
            bool running = false,
            bool previewDue = false,
            int at = 1000,
            String? path}) =>
        node_api.LargeSendFfi(
          messageId: id,
          peerId: kFriendPeerId1,
          text: text,
          fileName: name,
          fileExt: name.split('.').last,
          isImage: false,
          sizeBytes: BigInt.from(50 * _mb),
          album: album,
          timestamp: at,
          path: path ?? big(name, 50 * _mb),
          failed: failed,
          running: running,
          previewDue: previewDue,
        );

    NetworkEvent over(String id) => NetworkEvent.largePass(
        messageId: id,
        name: '',
        sent: BigInt.zero,
        total: BigInt.zero,
        done: true);

    Widget chat() => Consumer(builder: (context, ref, _) {
          final list = ref.watch(chatProvider)[kFriendPeerId1] ?? const [];
          return SingleChildScrollView(
            child: Column(children: [
              for (final m in list) ...[
                if (m.text.isNotEmpty) Text(m.text),
                if (m.fileAttachment case final a?)
                  FileAttachmentWidget(attachment: a, isMine: true),
              ],
            ]),
          );
        });

    Future<ProviderContainer> open(WidgetTester tester) async {
      final c = await pump(tester, chat(), extra: [
        chatProvider.overrideWith(ChatNotifier.new),
      ]);
      await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
      await settle(tester);
      return c;
    }

    Future<void> done(WidgetTester tester) async {
      KeepAliveController.instance.resetForTest();
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    }

    List<String?> cards(ProviderContainer c) => [
          for (final m in c.read(chatProvider)[kFriendPeerId1] ?? const [])
            m.messageId
        ];

    // Both the desktop pane and the phone route open a DM through loadHistory.
    for (final platform in [TargetPlatform.macOS, TargetPlatform.android]) {
      testWidgets('has its card back and goes on (${platform.name})',
          (tester) async {
        debugDefaultTargetPlatformOverride = platform;
        api.sends = [left('m1', 'takes.zip', text: 'All the takes')];
        final c = await open(tester);
        expect(find.text('All the takes'), findsOneWidget);
        expect(find.text('takes.zip'), findsOneWidget);
        expect(find.text(_waiting), findsOneWidget);
        expect(find.text(tryAgain), findsNothing);
        c.read(eventStreamProvider.notifier).debugDispatch(pass('m1', 40));
        await settle(tester);
        expect(find.text(_preparing), findsOneWidget);
        expect(find.text(_waiting), findsNothing);
        await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
        await settle(tester);
        expect(cards(c), ['m1'], reason: 'one card however often it loads');
        expect(c.read(fileTransferProvider)['m1']!.preparing, 0.4,
            reason: 'a reload never moves the progress back');
        debugDefaultTargetPlatformOverride = null;
        await done(tester);
      });

      testWidgets('or says why not, with Try again (${platform.name})',
          (tester) async {
        debugDefaultTargetPlatformOverride = platform;
        final row = left('m1', 'takes.zip',
            text: 'All the takes', album: 'al', failed: 'storage_node:too_old');
        api.sends = [row];
        final c = await open(tester);
        expect(
            find.text(
                "This file wasn't sent. It waited for more than a day."),
            findsOneWidget);
        await tester.tap(find.text(tryAgain));
        await settle(tester);
        expect(api.sent, [
          (mid: 'again-1', path: row.path, text: 'All the takes', album: 'al')
        ]);
        expect(api.ended, ['m1'], reason: 'the old row ends with the new send');
        expect(cards(c), ['again-1']);
        debugDefaultTargetPlatformOverride = null;
        await done(tester);
      });
    }

    testWidgets('each reason has words of its own', (tester) async {
      for (final (code, words) in [
        ('source_changed',
            'The file changed before Hollow could send it.'),
        ('source_gone', "Hollow can't find the file any more."),
        ('interrupted', 'Hollow kept closing before it was ready.'),
      ]) {
        expect(notSentReason('storage_node:$code'), words);
      }
      api.sends = [
        left('m1', 'takes.zip',
            failed: 'storage_node:source_gone', path: '${tmp.path}/none.zip')
      ];
      await open(tester);
      expect(find.text(tryAgain), findsNothing, reason: 'nothing to send');
      await done(tester);
    });

    testWidgets('an album\'s file comes back in its place in the album',
        (tester) async {
      api
        ..messages = [
          _stored('p1', 'f1', at: 1000, album: 'al'),
          _stored('p3', 'f3', at: 3000, album: 'al'),
          _stored('p4', 'f4', at: 4000),
        ]
        ..sends = [left('m2', 'ridge.zip', album: 'al', at: 2000)];
      final c = await open(tester);
      expect(cards(c), ['p1', 'm2', 'p3', 'p4']);
      expect(c.read(chatProvider)[kFriendPeerId1]![1].albumId, 'al');
      await done(tester);
    });

    testWidgets('never beside its own post, nor in another chat',
        (tester) async {
      api
        ..messages = [_stored('m1', 'f1')]
        ..sends = [left('m1', 'takes.zip')];
      final c = await open(tester);
      expect(cards(c), ['m1']);
      expect(c.read(fileTransferProvider)['m1'], isNull);
      api.messages = const [];
      await c.read(chatProvider.notifier).loadHistory(kFriendPeerId2);
      expect(c.read(chatProvider)[kFriendPeerId2], isEmpty);
      await done(tester);
    });

    testWidgets('a reload while it is sent again never shows two',
        (tester) async {
      api.sends = [
        left('m1', 'takes.zip', failed: 'storage_node:too_old'),
      ];
      final c = await open(tester);
      api.sending = Completer();
      await tester.tap(find.text(tryAgain));
      await settle(tester);
      await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
      await settle(tester);
      expect(cards(c), ['again-1']);
      expect(api.ended, isEmpty,
          reason: 'killed now, the next start still has the old one');
      api.sending!.complete();
      await settle(tester);
      expect(api.ended, ['m1']);
      await done(tester);
    });

    testWidgets('sending it again fails: the old row stays for the next start',
        (tester) async {
      api
        ..sends = [left('m1', 'takes.zip', failed: 'storage_node:too_old')]
        ..sendFails = 'Node is not running';
      await open(tester);
      await tester.tap(find.text(tryAgain));
      await settle(tester);
      expect(api.ended, isEmpty);
      expect(find.text("This file wasn't sent."), findsOneWidget);
      await done(tester);
    });

    testWidgets('deleting it while it is prepared ends it and tells nobody',
        (tester) async {
      api.sends = [left('m1', 'takes.zip', running: true)];
      final c = await open(tester);
      final chats = c.read(chatProvider.notifier);
      await chats.deleteMessage(kFriendPeerId1, 'm1');
      expect(api.ended, ['m1']);
      expect(cards(c), isEmpty);
      expect(api.deleted, isEmpty);
      expect(c.read(fileTransferProvider)['m1'], isNull);

      // Its post was stored a moment before: that is deleted as any other.
      api.sends = [left('m2', 'takes.zip', running: true)];
      await chats.loadHistory(kFriendPeerId1);
      api.sends = [];
      await chats.deleteMessage(kFriendPeerId1, 'm2');
      expect(api.deleted, ['m2']);
      await done(tester);
    });

    testWidgets('one deleted before Rust has it never goes out',
        (tester) async {
      final c = await open(tester);
      final chats = c.read(chatProvider.notifier);
      final transfers = c.read(fileTransferProvider.notifier);
      final items = [
        for (final name in ['a.zip', 'b.zip', 'c.zip'])
          StagedAttachment.fromPath(big(name, 50 * _mb)).throughNode(),
      ];
      final ids = ['a', 'b', 'c'];
      // The node still takes the album's first file; the others wait for it.
      api.sending = Completer();
      unawaited(sendStagedAttachments(
        items: items,
        caption: '',
        mintId: () => ids[api.minted++],
        addOptimistic: (item, id, text, albumId) => chats.addFileMessage(
            kFriendPeerId1, id, item.name, item.sizeBytes, item.ext, false,
            item.path,
            text: text, albumId: albumId),
        send: (item, id, text, albumId) => transfers.sendFile(
            peerId: kFriendPeerId1,
            filePath: item.path,
            messageId: id,
            album: albumId,
            viaNode: true),
      ));
      await settle(tester);
      expect(cards(c), ids);
      await chats.deleteMessage(kFriendPeerId1, 'b');
      api.sending!.complete();
      await settle(tester, turns: 20);
      expect([for (final s in api.sent) s.mid], ['a', 'c']);
      expect(cards(c), ['a', 'c']);
      expect(api.deleted, isEmpty, reason: 'nobody ever had it');
      await done(tester);
    });

    testWidgets('one deleted while its length is read never goes out',
        (tester) async {
      final c = await open(tester);
      final chats = c.read(chatProvider.notifier);
      final path = big('takes.zip', 50 * _mb);
      chats.addFileMessage(kFriendPeerId1, 'm1', 'takes.zip', 50 * _mb, 'zip',
          false, path);
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: 'm1',
          viaNode: true));
      await chats.deleteMessage(kFriendPeerId1, 'm1');
      await settle(tester, turns: 12);
      expect(api.sent, isEmpty);
      expect(cards(c), isEmpty);
      expect(c.read(fileTransferProvider)['m1'], isNull);
      expect(api.deleted, isEmpty, reason: 'nobody ever had it');
      await done(tester);
    });

    testWidgets('one deleted as Rust takes it is deleted there, after the send',
        (tester) async {
      final c = await open(tester);
      final chats = c.read(chatProvider.notifier);
      final path = big('takes.zip', 50 * _mb);
      chats.addFileMessage(kFriendPeerId1, 'm1', 'takes.zip', 50 * _mb, 'zip',
          false, path);
      expect(c.read(notSentIdsProvider), {'m1'},
          reason: 'not a read marker while it waits for its turn either');
      api.sending = Completer();
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: 'm1',
          viaNode: true));
      await settle(tester);
      // Its row does not stand yet, so ending it finds nothing.
      await chats.deleteMessage(kFriendPeerId1, 'm1');
      expect(api.ended, ['m1']);
      expect(api.deleted, ['m1']);
      expect(c.read(fileTransferProvider)['m1'], isNull);
      api.sending!.complete();
      await settle(tester);
      await done(tester);
    });

    group('a movie', () {
      const channel = MethodChannel(VideoThumbnailService.nativeChannelName);
      final messenger =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      final cuts = <String>[];
      Object? answer;

      setUp(() {
        cuts.clear();
        answer = {
          'image': Uint8List(9),
          'width': 1920,
          'height': 1080,
          'durationMs': 1000,
        };
        VideoThumbnailService.debugNativeFrames = true;
        messenger.setMockMethodCallHandler(channel, (call) async {
          if (call.method != 'frame') return null;
          cuts.add((call.arguments as Map)['path'] as String);
          return answer;
        });
      });
      tearDown(() {
        messenger.setMockMethodCallHandler(channel, null);
        VideoThumbnailService.debugNativeFrames = null;
      });

      testWidgets('is with Rust before its preview is cut, once its pass runs',
          (tester) async {
        final c = await pump(tester, const SizedBox());
        final path = big('clip.mp4', 50 * _mb);
        unawaited(c.read(fileTransferProvider.notifier).sendFile(
            peerId: kFriendPeerId1,
            filePath: path,
            messageId: 'm1',
            viaNode: true));
        await settle(tester);
        expect([for (final s in api.sent) s.mid], ['m1']);
        expect(cuts, isEmpty,
            reason: 'a cut that takes the app down must not lose the send');
        final events = c.read(eventStreamProvider.notifier);
        events
          ..debugDispatch(pass('m1', 0))
          ..debugDispatch(pass('m1', 40));
        await settle(tester);
        expect(cuts, [path], reason: 'one cut a send');
        expect(api.previews,
            [(mid: 'm1', width: 1920, height: 1080, poster: 9)]);
        await done(tester);
      });

      testWidgets('left by an earlier run gets it when its pass runs again',
          (tester) async {
        final row = left('m1', 'clip.mp4', previewDue: true);
        api.sends = [
          row,
          left('m2', 'cut.mp4'),
          left('m3', 'no.mp4', previewDue: true, failed: 'storage_node:x'),
        ];
        final c = await pump(tester, const SizedBox());
        final events = c.read(eventStreamProvider.notifier);
        await events.settleInterruptedSends();
        await settle(tester);
        expect(cuts, isEmpty,
            reason: 'opened at every start, one bad movie would never let the '
                'app start');
        for (final id in ['m1', 'm2', 'm3']) {
          events.debugDispatch(pass(id, 0));
        }
        await settle(tester);
        expect(cuts, [row.path]);
        expect([for (final p in api.previews) p.mid], ['m1']);
        // The row is read again before Rust has the preview.
        await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
        await events.settleInterruptedSends();
        events.debugDispatch(pass('m1', 50));
        await settle(tester);
        expect(cuts, [row.path]);
        await done(tester);
      });

      testWidgets('its chat opened after a restart cuts nothing by itself',
          (tester) async {
        final row = left('m1', 'clip.mp4', previewDue: true);
        api.sends = [row];
        final c = await open(tester);
        await settle(tester, turns: 12);
        expect(cuts, isEmpty, reason: 'no counted pass runs');
        final events = c.read(eventStreamProvider.notifier)
          ..debugDispatch(pass('m1', 0));
        await settle(tester, turns: 12);
        expect(api.previews, hasLength(1), reason: 'its pass had it cut');
        events.debugDispatch(pass('m1', 50));
        await settle(tester, turns: 12);
        expect(cuts, [row.path, row.path],
            reason: 'a cut that went well once may be made for the card');
        await done(tester);
      });

      testWidgets('waiting for its turn is not opened by its card',
          (tester) async {
        final c = await open(tester);
        final path = big('clip.mp4', _mb);
        c.read(chatProvider.notifier).addFileMessage(
            kFriendPeerId1, 'm1', 'clip.mp4', _mb, 'mp4', false, path);
        await settle(tester, turns: 12);
        expect(cuts, isEmpty, reason: 'Rust knows nothing of it yet');
        // One sent the ordinary way has nothing to wait for.
        unawaited(c.read(fileTransferProvider.notifier).sendFile(
            peerId: kFriendPeerId1, filePath: path, messageId: 'm1'));
        await settle(tester, turns: 12);
        expect(cuts, contains(path));
        await done(tester);
      });

      testWidgets('that was not sent is not opened by its card', (tester) async {
        api.sends = [
          left('m1', 'clip.mp4',
              previewDue: true, failed: 'storage_node:interrupted')
        ];
        final c = await open(tester);
        await settle(tester, turns: 12);
        expect(cuts, isEmpty, reason: 'it may be what took the app down');
        // Rust has the preview of this one: a pass of an earlier run cut it.
        final cut = left('m2', 'cut.mp4');
        api.sends!.add(cut);
        await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
        await settle(tester, turns: 12);
        expect(cuts, [cut.path]);
        await done(tester);
      });

      testWidgets('with no frame to cut says so, and Rust stops waiting',
          (tester) async {
        answer = null;
        final c = await pump(tester, const SizedBox());
        unawaited(c.read(fileTransferProvider.notifier).sendFile(
            peerId: kFriendPeerId1,
            filePath: big('clip.mp4', 50 * _mb),
            messageId: 'm1',
            viaNode: true));
        await settle(tester);
        c.read(eventStreamProvider.notifier).debugDispatch(pass('m1', 0));
        await settle(tester, turns: 12);
        expect(api.previews, [(mid: 'm1', width: null, height: null, poster: 0)]);
        await done(tester);
      });
    });

    testWidgets('one the relay is not there for says it waits',
        (tester) async {
      api.sends = [left('m1', 'takes.zip', running: true)];
      final c = await open(tester);
      final events = c.read(eventStreamProvider.notifier)
        ..debugDispatch(pass('m1', 100))
        ..debugDispatch(over('m1'));
      await settle(tester);
      expect(find.text(_preparing), findsOneWidget,
          reason: 'its post is being written');
      api.sends = [left('m1', 'takes.zip')];
      events.debugDispatch(over('m1'));
      await settle(tester);
      expect(find.text(_waiting), findsOneWidget);
      expect(find.text(_preparing), findsNothing);
      events.debugDispatch(pass('m1', 5));
      await settle(tester);
      expect(find.text(_preparing), findsOneWidget);
      await done(tester);
    });

    testWidgets('one ended elsewhere takes its card along', (tester) async {
      final row = left('m1', 'takes.zip', running: true);
      api.sends = [row];
      final c = await open(tester);
      final events = c.read(eventStreamProvider.notifier);
      events.debugDispatch(over('m1'));
      await settle(tester);
      expect(cards(c), ['m1'], reason: 'its pass is over, its post is not yet');
      api.sends = [];
      events.debugDispatch(over('m1'));
      await settle(tester);
      expect(cards(c), isEmpty);
      expect(c.read(fileTransferProvider)['m1'], isNull);
      await done(tester);
    });

    group('at a start', () {
      testWidgets('one Rust still holds goes on, one it gave up says so',
          (tester) async {
        final c = await open(tester);
        api.sends = [
          left('m1', 'takes.zip', running: true),
          left('m2', 'cuts.zip', failed: 'storage_node:too_old'),
        ];
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        final transfers = c.read(fileTransferProvider.notifier);
        expect(transfers.isPreparing('m1') && transfers.isNotSent('m2'), isTrue);
        expect(cards(c), containsAll(['m1', 'm2']),
            reason: 'a chat open already shows them');
        expect(transfers.sendPeerOf('m1'), kFriendPeerId1);
        expect(transfers.isRestored('m1'), isTrue);
        await done(tester);
      });

      testWidgets('the toast names a file the app opened to, never this run\'s',
          (tester) async {
        await tester.pumpWidget(ProviderScope(
          overrides: hollowTestOverrides(extra: [
            friendsProvider.overrideWith(_Friend.new),
            chatProvider.overrideWith(ChatNotifier.new),
          ]),
          child: MaterialApp(
            navigatorKey: hollowNavigatorKey,
            theme: HollowThemeData.dark(),
            home: const Scaffold(),
          ),
        ));
        final c = ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
        final events = c.read(eventStreamProvider.notifier);
        api.sends = [left('m1', 'takes.zip', running: true)];
        await events.settleInterruptedSends();
        unawaited(c.read(fileTransferProvider.notifier).sendFile(
            peerId: kFriendPeerId1,
            filePath: big('cuts.zip', 50 * _mb),
            messageId: 'm2',
            viaNode: true));
        await settle(tester);
        for (final (id, words) in [
          ('m1', '"takes.zip" wasn\'t sent. It waited for more than a day.'),
          ('m2', "This file wasn't sent. It waited for more than a day."),
        ]) {
          events.debugDispatch(NetworkEvent.fileFailed(
              fileId: id, error: 'storage_node:too_old'));
          await settle(tester);
          expect(find.text(words), findsOneWidget);
          HollowToast.dismissCurrent();
          await settle(tester);
        }
        await done(tester);
      });

      testWidgets('nothing is claimed while the rows cannot be read',
          (tester) async {
        api.sends = [left('m1', 'takes.zip', running: true)];
        final c = await open(tester);
        api.sends = null;
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        expect(find.text(_waiting).evaluate().length +
            find.text(_preparing).evaluate().length, 1);
        await done(tester);
      });
    });

    group('its post lies above the newest 200', () {
      Future<ProviderContainer> stored(WidgetTester tester) async {
        api
          ..messages = [
            for (var i = 0; i < 200; i++) _stored('p$i', 'fp$i', at: 5000 + i)
          ]
          ..posts = {'f1': 'm1'}
          ..sends = [left('m1', 'takes.zip', running: true, at: 1000)];
        final c = await open(tester);
        expect(cards(c).first, 'm1', reason: 'premise: its card is there');
        api
          ..sends = []
          ..older = [_stored('m1', 'f1', at: 1000)];
        c.read(eventStreamProvider.notifier).debugDispatch(
            NetworkEvent.filePlacement(
                fileId: 'f1',
                state: 'queued',
                sent: BigInt.zero,
                total: BigInt.one,
                nodeOnly: true));
        await settle(tester, turns: 12);
        expect(c.read(fileTransferProvider)['m1'], isNull,
            reason: 'premise: the send is over');
        return c;
      }

      testWidgets('deleting it deletes the post', (tester) async {
        final c = await stored(tester);
        await c.read(chatProvider.notifier).deleteMessage(kFriendPeerId1, 'm1');
        expect(api.deleted, ['m1'], reason: 'the friend has this post');
        await done(tester);
      });

      testWidgets('scrolling up skips nothing', (tester) async {
        final c = await stored(tester);
        await c.read(chatProvider.notifier).loadOlder(kFriendPeerId1);
        expect(api.olderBefore, 'p0');
        await done(tester);
      });

      testWidgets('its post stands in its place among the rows scrolled up to',
          (tester) async {
        api
          ..messages = [
            for (var i = 0; i < 200; i++) _stored('p$i', 'fp$i', at: 5000 + i)
          ]
          ..sends = [left('m1', 'takes.zip', running: true, at: 1000)];
        final c = await open(tester);
        api.older = [
          _stored('o1', 'fo1', at: 900),
          _stored('o2', 'fo2', at: 1100),
        ];
        final chats = c.read(chatProvider.notifier);
        await chats.loadOlder(kFriendPeerId1);
        // A reload keeps the rows up there for a reader among them only.
        chats.paneOpened(kFriendPeerId1, () => true);
        expect(cards(c).take(4), ['o1', 'm1', 'o2', 'p0'], reason: 'premise');
        api
          ..sends = []
          ..posts = {'f1': 'm1'}
          ..older = [
            _stored('o1', 'fo1', at: 900),
            _stored('m1', 'f1', at: 1000),
          ];
        c.read(eventStreamProvider.notifier).debugDispatch(over('m1'));
        await settle(tester, turns: 12);
        expect(cards(c).take(4), ['o1', 'm1', 'o2', 'p0']);
        final post = c.read(chatProvider)[kFriendPeerId1]![1];
        expect(post.fileAttachment?.fileId, 'f1');
        expect(c.read(fileTransferProvider)['m1'], isNull);
        await done(tester);
      });

      testWidgets('nothing is claimed while the database cannot say',
          (tester) async {
        api.sends = [left('m1', 'takes.zip', running: true)];
        final c = await open(tester);
        api
          ..sends = []
          ..postsRead = false;
        final events = c.read(eventStreamProvider.notifier)
          ..debugDispatch(over('m1'));
        await settle(tester, turns: 12);
        await events.settleInterruptedSends();
        await settle(tester);
        expect(cards(c), ['m1']);
        expect(c.read(fileTransferProvider.notifier).isPreparing('m1'), isTrue);
        await done(tester);
      });

      testWidgets('a node started again calls no stored post unsent',
          (tester) async {
        api
          ..messages = [
            for (var i = 0; i < 200; i++) _stored('p$i', 'fp$i', at: 5000 + i)
          ]
          ..posts = {'f1': 'm1'}
          ..sends = [left('m1', 'takes.zip', running: true, at: 1000)];
        final c = await open(tester);
        api.sends = [];
        await c.read(eventStreamProvider.notifier).settleInterruptedSends();
        await settle(tester);
        expect(c.read(fileTransferProvider.notifier).isNotSent('m1'), isFalse,
            reason: 'Try again would send it twice');
        await done(tester);
      });
    });

    group('an album keeps its order while it is sent', () {
      Future<void> sends(ProviderContainer c, WidgetTester tester, String id,
          String name) async {
        unawaited(c.read(fileTransferProvider.notifier).sendFile(
            peerId: kFriendPeerId1,
            filePath: '${tmp.path}/$name',
            messageId: id,
            album: 'al',
            viaNode: name.endsWith('.zip')));
        await settle(tester);
      }

      Future<ProviderContainer> sending(WidgetTester tester) async {
        final c = await open(tester);
        final chats = c.read(chatProvider.notifier);
        for (final (id, name, bytes) in [
          ('p', 'photo.jpg', 1000),
          ('l1', 'a.zip', 50 * _mb),
          ('l2', 'b.zip', 60 * _mb),
        ]) {
          chats.addFileMessage(kFriendPeerId1, id, name, bytes,
              name.split('.').last, id == 'p', big(name, bytes),
              albumId: 'al');
        }
        await sends(c, tester, 'p', 'photo.jpg');
        expect(cards(c), ['p', 'l1', 'l2'], reason: 'premise');
        return c;
      }

      // The node dates a post as it takes it, after every card was drawn.
      int later(int ms) => DateTime.now().millisecondsSinceEpoch + ms;

      testWidgets('its photo stays first when the node dates it',
          (tester) async {
        final c = await sending(tester);
        final at = later(400);
        c.read(eventStreamProvider.notifier).debugDispatch(
            NetworkEvent.messageSent(
                toPeer: kFriendPeerId1, messageId: 'p', timestamp: at));
        // Rows scrolled up to are put in order with the ones there.
        api.older = [_stored('o', 'fo', at: 900)];
        final chats = c.read(chatProvider.notifier);
        await chats.loadOlder(kFriendPeerId1);
        expect(cards(c), ['o', 'p', 'l1', 'l2']);
        api.messages = [
          _stored('o', 'fo', at: 900),
          _stored('p', 'fp', at: at, album: 'al'),
        ];
        await chats.loadHistory(kFriendPeerId1);
        expect(cards(c), ['o', 'p', 'l1', 'l2']);
        await done(tester);
      });

      testWidgets('also when a reload comes first, and for the next file',
          (tester) async {
        final c = await sending(tester);
        final chats = c.read(chatProvider.notifier);
        final at = later(400);
        api.messages = [_stored('p', 'fp', at: at, album: 'al')];
        await chats.loadHistory(kFriendPeerId1);
        expect(cards(c), ['p', 'l1', 'l2']);
        // The first large one becomes a post, dated later still.
        await sends(c, tester, 'l1', 'a.zip');
        api
          ..posts = {'f1': 'l1'}
          ..messages = [
            _stored('p', 'fp', at: at, album: 'al'),
            _stored('l1', 'f1', at: at + 400, album: 'al'),
          ];
        await chats.loadHistory(kFriendPeerId1);
        expect(cards(c), ['p', 'l1', 'l2']);
        await done(tester);
      });
    });

    testWidgets('a waiting one whose friend was removed or blocked loses its card',
        (tester) async {
      api.sends = [left('m1', 'takes.zip')];
      final c = await open(tester);
      expect(find.text(_waiting), findsOneWidget);
      // Rust deleted the row; no pass runs, so no event says so.
      api.sends = [];
      await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
      await settle(tester);
      expect(find.text(_waiting), findsNothing);
      await done(tester);
    });

    testWidgets('one of this run ended while it waits loses its card too',
        (tester) async {
      final c = await open(tester);
      final path = big('takes.zip', 50 * _mb);
      c.read(chatProvider.notifier).addFileMessage(
          kFriendPeerId1, 'm1', 'takes.zip', 50 * _mb, 'zip', false, path);
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: 'm1',
          viaNode: true));
      await settle(tester);
      // Offline from the press on: no pass ever reported anything.
      api.sends = [left('m1', 'takes.zip')];
      final events = c.read(eventStreamProvider.notifier)
        ..debugDispatch(over('m1'));
      await settle(tester);
      expect(find.text(_waiting), findsOneWidget);
      api.sends = [];
      events.debugDispatch(over('m1'));
      await settle(tester);
      expect(cards(c), isEmpty);
      await done(tester);
    });

    testWidgets('one Rust takes while its chat is loaded keeps its card',
        (tester) async {
      final c = await open(tester);
      final path = big('takes.zip', 50 * _mb);
      c.read(chatProvider.notifier).addFileMessage(
          kFriendPeerId1, 'm1', 'takes.zip', 50 * _mb, 'zip', false, path);
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: 'm1',
          viaNode: true));
      await settle(tester);
      api.loading = Completer();
      final load = c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
      await settle(tester);
      // The rows were read a moment before its own was written.
      api.sends = [left('m1', 'takes.zip', running: true)];
      c.read(eventStreamProvider.notifier).debugDispatch(pass('m1', 1));
      api.loading!.complete();
      await load;
      await settle(tester);
      expect(cards(c), ['m1']);
      expect(c.read(fileTransferProvider.notifier).isPreparing('m1'), isTrue);
      await done(tester);
    });

    testWidgets('a failed card is never the read marker', (tester) async {
      api
        ..messages = [_stored('p1', 'f1', at: 5000)]
        ..sends = [left('m1', 'takes.zip', failed: 'storage_node:too_old', at: 9000)];
      final c = await open(tester);
      String? seen() => c.read(unreadProvider).dmLastSeen[kFriendPeerId1];
      expect(seen(), 'p1', reason: 'the newest post is our own');
      // The pane marks the newest row it shows.
      await c.read(unreadProvider.notifier).markDmSeen(kFriendPeerId1, 'm1');
      expect(seen(), 'p1');
      // Loading the chat behind the scenes reads nothing for the person.
      api.messages = [
        _stored('p1', 'f1', at: 5000),
        _stored('p2', 'f2', at: 6000, isMine: false),
      ];
      await c.read(chatProvider.notifier).loadHistory(kFriendPeerId1);
      expect(seen(), 'p1');
      await c.read(unreadProvider.notifier).markDmSeen(kFriendPeerId1, 'm1');
      expect(seen(), 'p2', reason: 'the chat on screen is read to its last post');
      await done(tester);
    });

    testWidgets('scrolling up reads on from the oldest post, not from its card',
        (tester) async {
      api
        ..messages = [_stored('p1', 'f1', at: 5000)]
        ..sends = [left('m1', 'takes.zip', at: 1000)];
      final c = await open(tester);
      expect(cards(c), ['m1', 'p1']);
      api.older = [_stored('p0', 'f0', at: 3000)];
      await c.read(chatProvider.notifier).loadOlder(kFriendPeerId1);
      expect(api.olderBefore, 'p1');
      expect(cards(c), ['m1', 'p0', 'p1'], reason: 'nothing is skipped');
      await done(tester);
    });
  });

  group('2. our node\'s status resolves by itself', () {
    Future<ProviderContainer> open(WidgetTester tester, OwnNodeView? node) =>
        pump(tester,
            const SingleChildScrollView(child: StorageNodeSettingsPage()),
            extra: [
              _own.overrideWith((_) => node),
              ownNodeViewProvider.overrideWith((ref) {
                ref.watch(storageNodeRevisionProvider);
                return ref.watch(_own);
              }),
              ownNodeReadFailedProvider.overrideWithValue(false),
              nodeSharingProvider.overrideWithValue(const NodeSharingView()),
              nodeActionsProvider.overrideWith(_Looks.new),
            ]);

    testWidgets('opening the page looks once at a node never seen',
        (tester) async {
      await open(tester, _node);
      await tester.pump();
      await tester.pump();
      expect(_Looks.looks, 1);
      expect(find.text('Checking...'), findsNothing);
      expect(find.textContaining('Working.'), findsOneWidget);
      await tester.pump(const Duration(minutes: 5));
      expect(_Looks.looks, 1, reason: 'it is known now');
    });

    for (final h in OwnNodeHealth.values) {
      if (h == OwnNodeHealth.checking) continue;
      testWidgets('a node seen as ${h.name} is looked at as the page opens',
          (tester) async {
        await open(tester, _seen(h));
        await tester.pump(const Duration(minutes: 2));
        expect(_Looks.looks, 1, reason: 'once, not with every refresh');
      });
    }

    // Vitalik's hand test: 0 KB after an upload until the app was started again.
    testWidgets('the page shows what the box holds now', (tester) async {
      var used = 0;
      final asked = Completer<void>();
      _Looks.hold = asked;
      final c = await pump(tester,
          const SingleChildScrollView(child: StorageNodeSettingsPage()),
          extra: [
            ownNodeViewProvider.overrideWith((ref) {
              ref
                ..watch(storageNodeRevisionProvider)
                ..watch(_own);
              return OwnNodeView(
                  endpoint: _node.endpoint,
                  nodeId: _node.nodeId,
                  fingerprint: _node.fingerprint,
                  health: OwnNodeHealth.ok,
                  checkedAt: DateTime.now(),
                  usedBytes: used,
                  quotaBytes: 500 * _mb);
            }),
            ownNodeReadFailedProvider.overrideWithValue(false),
            nodeSharingProvider.overrideWithValue(const NodeSharingView()),
            nodeActionsProvider.overrideWith(_Looks.new),
          ]);
      expect(find.text('0 KB of 500 MB used'), findsOneWidget);
      used = 40 * _mb;
      asked.complete();
      await settle(tester);
      expect(find.text('40 MB of 500 MB used'), findsOneWidget,
          reason: 'what the look on opening found');
      // Rust read the box again after an upload of ours, the page still open.
      used = 80 * _mb;
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.nodeLinkChanged(peer: kFriendPeerId1));
      await settle(tester);
      expect(find.text('80 MB of 500 MB used'), findsOneWidget);
    });

    testWidgets('no answer yet is asked again with the page, never in a loop',
        (tester) async {
      _Looks.answer = null;
      await open(tester, _node);
      for (var i = 0; i < 20; i++) {
        await tester.pump(const Duration(seconds: 1));
      }
      expect(_Looks.looks, 1);
      await tester.pump(const Duration(seconds: 11));
      expect(_Looks.looks, 2);
    });

    testWidgets('one look at a time', (tester) async {
      _Looks.hold = Completer<void>();
      await open(tester, _node);
      await tester.pump(const Duration(seconds: 70));
      expect(_Looks.looks, 1);
      _Looks.hold!.complete();
      await tester.pump();
      await tester.pump();
      expect(find.textContaining('Working.'), findsOneWidget);
    });

    testWidgets('a look that fails says nothing over the page',
        (tester) async {
      _Looks.fails = true;
      await open(tester, _node);
      await tester.pump(const Duration(seconds: 1));
      expect(_Looks.looks, 1);
      expect(tester.takeException(), isNull);
      expect(find.text('Checking...'), findsOneWidget);
      expect(find.text('No storage box is set'), findsNothing);
    });

    testWidgets('without a node nothing is looked at; one that arrives is',
        (tester) async {
      final c = await open(tester, null);
      await tester.pump(const Duration(minutes: 1));
      expect(_Looks.looks, 0);
      c.read(_own.notifier).state = _node;
      await tester.pump();
      await tester.pump();
      expect(_Looks.looks, 1);
      expect(find.textContaining('Working.'), findsOneWidget);
    });

    testWidgets('a closed page looks at nothing', (tester) async {
      _Looks.answer = null;
      await open(tester, _node);
      await tester.pump();
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 2));
      expect(_Looks.looks, 1);
    });
  });

  group('3. the card follows the friend\'s answer', () {
    final sharing = StateProvider<NodeSharingView>(
        (_) => const NodeSharingView(mode: 'all'));
    final name = RegExp('gets this file once they accept your offer');
    final notOffered = RegExp("^You don't offer .* your storage box, "
        "so they can't get this file\$");

    Future<ProviderContainer> open(WidgetTester tester,
        {NodeSharingView mode = const NodeSharingView(mode: 'all')}) async {
      final c = await pump(
          tester,
          OwnPlacementLine(attachment: _file('f1', 'takes.zip', 200 * _mb)),
          extra: [
            sharing.overrideWith((_) => mode),
            nodeSharingProvider.overrideWith((ref) => ref.watch(sharing)),
            ownNodeViewProvider.overrideWithValue(_seen(OwnNodeHealth.ok)),
          ]);
      await settle(tester);
      return c;
    }

    void moved(ProviderContainer c) =>
        c.read(eventStreamProvider.notifier).debugDispatch(
            const NetworkEvent.nodeLinkChanged(peer: kFriendPeerId1));

    testWidgets('accepting ends the wait', (tester) async {
      api.rows = {'f1': _row('f1', 'placed', unanswered: true)};
      final c = await open(tester);
      expect(find.textContaining(name), findsOneWidget);
      api.rows = {'f1': _row('f1', 'placed')};
      moved(c);
      await settle(tester);
      expect(find.text(_placedLine), findsOneWidget);
    });

    testWidgets('a decline, and an accept after it, show too', (tester) async {
      api.rows = {'f1': _row('f1', 'placed', unanswered: true)};
      final c = await open(tester);
      api.rows = {'f1': _row('f1', 'placed', declined: true)};
      moved(c);
      await settle(tester);
      expect(find.textContaining("doesn't use your storage box"),
          findsOneWidget);
      api.rows = {'f1': _row('f1', 'placed')};
      moved(c);
      await settle(tester);
      expect(find.text(_placedLine), findsOneWidget);
    });

    for (final (why, mode) in [
      ('Nobody', const NodeSharingView()),
      ('left out',
          const NodeSharingView(mode: 'all', leftOut: [kFriendPeerId1])),
      ('not picked', const NodeSharingView(mode: 'picked')),
    ]) {
      testWidgets('$why: there is no offer to accept', (tester) async {
        api
          ..rows = {'f1': _row('f1', 'placed', unanswered: true)}
          // The withdrawal goes out a moment after the choice is made.
          ..link = _link(weOffer: true);
        final c = await open(tester);
        expect(find.textContaining(name), findsOneWidget);
        c.read(sharing.notifier).state = mode;
        await settle(tester);
        expect(find.textContaining(name), findsNothing);
        expect(find.textContaining(notOffered), findsOneWidget);

        c.read(sharing.notifier).state = const NodeSharingView(
            mode: 'picked', picks: [kFriendPeerId1]);
        api.link = _link(weOffer: false);
        moved(c);
        await settle(tester);
        expect(find.textContaining(name), findsOneWidget,
            reason: 'offered again, even before the offer went out');
      });
    }

    for (final (why, extra) in [
      ('no longer a friend', friendsProvider.overrideWith(_NoFriends.new)),
      ('a blocked friend',
          peerBlockedProvider.overrideWith((ref, id) => true)),
      ('a removed node', ownNodeViewProvider.overrideWithValue(null)),
    ]) {
      testWidgets('$why: nothing is offered once the offer is withdrawn',
          (tester) async {
        api
          ..rows = {'f1': _row('f1', 'placed', unanswered: true)}
          ..link = _link(weOffer: false);
        await pump(
            tester,
            OwnPlacementLine(attachment: _file('f1', 'takes.zip', 200 * _mb)),
            extra: [
              nodeSharingProvider
                  .overrideWithValue(const NodeSharingView(mode: 'all')),
              if (why != 'a removed node')
                ownNodeViewProvider.overrideWithValue(_seen(OwnNodeHealth.ok)),
              extra,
            ]);
        await settle(tester);
        expect(find.textContaining(notOffered), findsOneWidget);
      });
    }

    testWidgets('the copy comes first while it runs', (tester) async {
      api.rows = {
        'f1': _row('f1', 'uploading', sent: 5, total: 10, unanswered: true)
      };
      await open(tester, mode: const NodeSharingView());
      expect(find.textContaining('Copying to your storage box'),
          findsOneWidget);
    });

    testWidgets('an answer never moves the copy back', (tester) async {
      api.rows = {'f1': _row('f1', 'uploading', sent: 1, total: 100)};
      final c = await open(tester);
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.filePlacement(
              fileId: 'f1',
              state: 'uploading',
              sent: BigInt.from(60),
              total: BigInt.from(100),
              nodeOnly: true));
      await settle(tester);
      expect(find.bySemanticsLabel(RegExp('60%')), findsOneWidget);
      // The stored row is behind the events.
      moved(c);
      await settle(tester);
      expect(find.bySemanticsLabel(RegExp('60%')), findsOneWidget);
      KeepAliveController.instance.resetForTest();
    });

    testWidgets('a post first heard of from an event still names the wait',
        (tester) async {
      final onScreen = StateProvider<bool>((_) => false);
      final c = await pump(
          tester,
          Consumer(
              builder: (_, ref, _) => ref.watch(onScreen)
                  ? OwnPlacementLine(
                      attachment: _file('f1', 'takes.zip', 200 * _mb))
                  : const SizedBox()),
          extra: [
            nodeSharingProvider
                .overrideWithValue(const NodeSharingView(mode: 'all')),
            ownNodeViewProvider.overrideWithValue(_seen(OwnNodeHealth.ok)),
          ]);
      api.rows = {'f1': _row('f1', 'placed', unanswered: true)};
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.filePlacement(
              fileId: 'f1',
              state: 'placed',
              sent: BigInt.one,
              total: BigInt.one,
              nodeOnly: true));
      c.read(onScreen.notifier).state = true;
      await settle(tester);
      expect(find.textContaining(name), findsOneWidget);
      KeepAliveController.instance.resetForTest();
    });
  });

  group('4. a sound file that cannot be played here', () {
    void decoder({required bool windows}) {
      AudioProbeService.debugRunner =
          (_, _) async => ProcessResult(0, 1, '', '');
      AudioTranscodeService.debugRunner =
          (_, _) async => ProcessResult(0, 1, '', '');
      AudioTranscodeService.debugIsWindows = windows;
      addTearDown(() {
        AudioProbeService.debugRunner = null;
        AudioProbeService.debugResetCache();
        AudioTranscodeService.debugRunner = null;
        AudioTranscodeService.debugIsWindows = null;
      });
    }

    Future<void> play(WidgetTester tester, String name, int bytes) async {
      final path = big(name, bytes);
      await pump(
          tester,
          FileAttachmentWidget(attachment: _file('s', name, bytes, path: path)));
      await tester.tap(find.bySemanticsLabel('Play $name'));
      await settle(tester, turns: 40);
    }

    const tooBig =
        'This file is too big to play here. Save it to play it in another app.';

    testWidgets('Windows: a large .ogg says so and points at Save',
        (tester) async {
      decoder(windows: true);
      await play(tester, 'song.ogg', 51 * _mb);
      expect(find.text(tooBig), findsOneWidget);
      await tester.pump(const Duration(minutes: 1));
      await tester.pumpAndSettle();
    });

    testWidgets('a small one that will not open keeps its own words',
        (tester) async {
      decoder(windows: true);
      await play(tester, 'song.ogg', 1000);
      expect(find.text('Could not open this audio file'), findsOneWidget);
      await tester.pump(const Duration(minutes: 1));
      await tester.pumpAndSettle();
    });

    testWidgets('a player that refuses the file is not silent either',
        (tester) async {
      decoder(windows: false);
      // The player itself opens; what it is handed is what fails.
      final messenger = tester.binding.defaultBinaryMessenger;
      messenger.allMessagesHandler = (channel, handler, message) =>
          channel.startsWith('xyz.luan/')
              ? Future.value(const StandardMethodCodec()
                  .encodeSuccessEnvelope(null))
              : handler?.call(message) ?? Future.value();
      addTearDown(() => messenger.allMessagesHandler = null);
      await play(tester, 'song.ogg', 51 * _mb);
      expect(find.text(tooBig), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    });
  });

  group('5. a slow Save says it is saving', () {
    const saving = 'Saving the file...';
    void Function()? elapse;

    setUp(() {
      elapse = null;
      // The threshold's timer is ours to run.
      debugPreparingTimer = (d, callback) {
        expect(d, kPreparingAfter);
        elapse = callback;
        return Timer(const Duration(days: 1), () {});
      };
    });
    tearDown(() {
      debugPreparingTimer = Timer.new;
      debugMobileMediaPlatform = null;
    });

    Future<void> press(WidgetTester tester) async {
      await tester.tap(find.bySemanticsLabel('Save takes.zip'));
      await settle(tester, turns: 12);
    }

    Future<void> card(WidgetTester tester) async {
      final path = big('takes.zip', 188 * _mb);
      await pump(
          tester,
          FileAttachmentWidget(
              attachment: _file('z', 'takes.zip', 188 * _mb, path: path)));
    }

    Future<void> done(WidgetTester tester) async {
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(days: 2));
    }

    testWidgets('on a computer, until the result replaces it', (tester) async {
      api.exporting = Completer<void>();
      await card(tester);
      await press(tester);
      expect(find.text(saving), findsNothing, reason: 'a quick one is silent');
      elapse!();
      await tester.pump();
      expect(find.text(saving), findsOneWidget);
      expect(find.bySemanticsLabel('Save takes.zip'), findsNothing);
      expect(find.byType(HollowSpinner), findsOneWidget);
      await tester.pump(const Duration(minutes: 5));
      await tester.pump(const Duration(seconds: 1));
      expect(find.text(saving), findsNothing,
          reason: 'never over the composer for minutes');
      expect(find.byType(HollowSpinner), findsOneWidget,
          reason: 'the card shows it as long as it takes');

      // The message menu can still ask: it hears the same answer.
      final at = tester.element(find.byType(FileAttachmentWidget));
      await tester.runAsync(() => saveAttachment(
          at, at as WidgetRef, _file('z', 'takes.zip', 1, path: 'x')));
      await tester.pump();
      expect(find.text(saving), findsOneWidget);

      api.exporting!.complete();
      await settle(tester, turns: 12);
      expect(find.text(saving), findsNothing);
      expect(find.byType(HollowSpinner), findsNothing);
      expect(find.textContaining('Saved an unprotected copy'), findsOneWidget);
      await done(tester);
    });

    testWidgets('android: while the document is written', (tester) async {
      debugMobileMediaPlatform = true;
      debugDefaultTargetPlatformOverride = TargetPlatform.android;
      try {
        final picked = Completer<String>();
        tester.binding.defaultBinaryMessenger.setMockMethodCallHandler(
            const MethodChannel('hollow/save_sheet'),
            (call) async => call.method == 'pick' ? picked.future : null);
        api.exporting = Completer<void>();
        await card(tester);
        await press(tester);
        expect(elapse, isNull, reason: 'the sheet is open, nothing is saved');
        picked.complete('content://doc');
        await settle(tester, turns: 12);
        elapse!();
        await tester.pump();
        expect(find.text(saving), findsOneWidget);
        api.exporting!.complete();
        await settle(tester, turns: 12);
        expect(find.text(saving), findsNothing);
        expect(find.text('File saved'), findsOneWidget);
        await done(tester);
      } finally {
        debugDefaultTargetPlatformOverride = null;
      }
    });

    testWidgets('iOS: while the copy for the sheet is made', (tester) async {
      debugMobileMediaPlatform = true;
      debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
      try {
        final messenger = tester.binding.defaultBinaryMessenger;
        messenger.setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => tmp.path);
        final sheet = Completer<String?>();
        messenger.setMockMethodCallHandler(
            const MethodChannel('hollow/save_sheet'),
            (call) async => call.method == 'save' ? sheet.future : null);
        api.exporting = Completer<void>();
        await card(tester);
        await press(tester);
        await settle(tester, turns: 20);
        elapse!();
        await tester.pump();
        expect(find.text('Preparing the file...'), findsOneWidget);
        api.exporting!.complete();
        await settle(tester, turns: 20);
        expect(find.text('Preparing the file...'), findsNothing,
            reason: 'the sheet is up');
        sheet.complete(null);
        await settle(tester, turns: 12);
        expect(find.text('File saved'), findsNothing);
        await done(tester);
      } finally {
        debugDefaultTargetPlatformOverride = null;
      }
    });
  });

  group('6. progress uses one unit', () {
    Future<void> shows(WidgetTester tester, String name, int bytes, int have,
        int total, String text) async {
      final c = await pump(
          tester,
          FileAttachmentWidget(
              attachment: _file('p', name, bytes, complete: false)));
      c.read(fileTransferProvider.notifier).onFileProgress('p', have, total);
      await tester.pump();
      expect(find.text(text), findsOneWidget);
    }

    testWidgets('a gigabyte file', (tester) async => shows(tester, 'a.zip',
        1024 * _mb, 1023, 1024, '1.00 GB / 1.00 GB'));
    testWidgets('its first megabytes', (tester) async => shows(
        tester, 'a.zip', 1536 * _mb, 300, 1536, '0.29 GB / 1.50 GB'));
    testWidgets('a megabyte file from its first kilobytes', (tester) async =>
        shows(tester, 'a.zip', 120 * _mb, 1, 240, '0.5 MB / 120.0 MB'));
    testWidgets('a sound file', (tester) async => shows(
        tester, 'a.wav', 1536 * _mb, 300, 1536, '0.29 GB / 1.50 GB'));

    test('a card names a large size in GB', () {
      expect(_file('a', 'a.zip', 1024 * _mb).formattedSize, '1.00 GB');
      expect(_file('a', 'a.zip', 860 * _mb).formattedSize, '860.0 MB');
      expect(_file('a', 'a.zip', 1536).formattedSize, '1.5 KB');
      expect(_file('a', 'a.zip', 12).formattedSize, '12 B');
    });
  });

  group('7. a download from a friend\'s node moves their profile line', () {
    for (final (state, moves) in [
      (FileAvailabilityState.node, true),
      (FileAvailabilityState.nodePending, true),
      (FileAvailabilityState.nodeGone, true),
      (FileAvailabilityState.nodeWaiting, true),
      (FileAvailabilityState.nodeUnreachable, true),
      (FileAvailabilityState.nodeHome, true),
      (FileAvailabilityState.nodeChanged, true),
      (FileAvailabilityState.ownNode, true),
      (FileAvailabilityState.ownNodeUnreachable, true),
      (FileAvailabilityState.ownNodeGone, true),
      (FileAvailabilityState.ownNodeWaiting, true),
      (FileAvailabilityState.ownNodePending, true),
      (FileAvailabilityState.ownNodeChanged, true),
      (FileAvailabilityState.requesting, false),
      (FileAvailabilityState.waiting, false),
      (FileAvailabilityState.nodeOffer, false),
    ]) {
      testWidgets('$state: ${moves ? 'read again' : 'says nothing of it'}',
          (tester) async {
        final c = await pump(tester, const SizedBox());
        final before = c.read(storageNodeRevisionProvider);
        c.read(eventStreamProvider.notifier).debugDispatch(
            NetworkEvent.fileAvailability(
                fileId: 'f', state: state, peerId: kFriendPeerId1));
        expect(c.read(storageNodeRevisionProvider) != before, moves);
      });
    }

    testWidgets('an upload to our node moves our own line, its progress not',
        (tester) async {
      final c = await pump(tester, const SizedBox());
      var read = 0;
      c.listen(storageNodeRevisionProvider, (_, _) => read++);
      void event(String state, {String? why, int sent = 0}) => c
          .read(eventStreamProvider.notifier)
          .debugDispatch(NetworkEvent.filePlacement(
              fileId: 'f',
              state: state,
              why: why,
              sent: BigInt.from(sent),
              total: BigInt.from(100),
              nodeOnly: false));
      event('waiting', why: 'unreachable');
      event('uploading', sent: 1);
      expect(read, 2);
      event('uploading', sent: 50);
      event('uploading', sent: 90);
      expect(read, 2, reason: 'every percent would read the store again');
      event('placed', sent: 100);
      expect(read, 3);
    });
  });
}

class _Events extends EventStreamNotifier {
  final calls = <String>[];

  @override
  bool build() => false;

  @override
  Future<void> settleInterruptedSends() async => calls.add('settle');

  @override
  void start() => calls.add('listen');
}

class _NoFriends extends FriendsNotifier {
  @override
  Map<String, FriendInfo> build() => const {};
}

storage_api.StoredMessage _stored(String mid, String fid,
        {int? at, String? album, bool isMine = true}) =>
    storage_api.StoredMessage(
      id: 1,
      peerId: kFriendPeerId1,
      text: '[file:$fid]',
      isMine: isMine,
      timestamp: at ?? DateTime.now().millisecondsSinceEpoch,
      messageId: mid,
      fileId: fid,
      albumId: album,
    );
