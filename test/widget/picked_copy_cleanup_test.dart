import 'dart:async';
import 'dart:io';

import 'package:file_picker/file_picker.dart';
import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/storage_node_provider.dart';
import 'package:hollow/src/core/models/storage_node_view.dart';
import 'package:hollow/src/rust/api/network.dart' show NetworkEvent;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart' show pickFailedNotice;
import 'package:visibility_detector/visibility_detector.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The file picker copies every phone pick in plain outside the at-rest store
/// and never deletes it (iOS `Documents/picked_images`, kept in backups and
/// missed by the wipe). The composer deletes each copy once its use is over.
class _Api implements RustLibApi {
  final sent = <String>[];
  String? sentMid;

  /// Where a file over the send limit goes: refused unless a test's node takes it.
  String route = 'refused';

  @override
  Future<List<node_api.SendRouteFfi>> crateApiStorageNodeStorageNodeSendRoutes(
          {required String peerId,
          required List<node_api.SendRouteAsk> files}) async =>
      [
        for (final _ in files)
          node_api.SendRouteFfi(
              own: route == 'node',
              friend: route,
              why: route == 'node' ? null : 'no_node'),
      ];

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'trip.mov',
        fileExt: 'mov',
        mimeType: 'video/quicktime',
        sizeBytes: BigInt.from(3),
        chunkCount: 0,
        chunksReceived: 0,
        isImage: false,
        messageId: fileId == 'landed' ? sentMid : 'another-post',
        contextType: 'dm',
        contextId: kFriendPeerId1,
        senderId: 'me',
        isMine: true,
        createdAt: 0,
      );

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      const [];

  @override
  Future<void> crateApiNetworkDeleteDmMessage(
      {required String peerId, required String messageId}) async {}

  @override
  String crateApiNetworkMintDmMessageId({required String peerId}) =>
      'm${sent.length}-${DateTime.now().microsecondsSinceEpoch}';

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
    sent.add(filePath);
    sentMid = messageId;
    // The large pass answers before it has read the file.
    return route != 'node';
  }

  @override
  Future<List<node_api.LargeSendFfi>>
      crateApiStorageNodeStorageNodeLargeSends() async => const [];

  @override
  Future<bool> crateApiStorageNodeStorageNodeLargeSendStored(
          {required String messageId}) async =>
      false;

  @override
  Future<bool> crateApiStorageNodeStorageNodeEndLargeSend(
          {required String messageId}) async =>
      false;

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {
  @override
  Future<void> cancel(int id) async {}

  @override
  Future<void> cancelAll() async {}
}

class _Picker extends FilePicker {
  _Picker(this.files);
  final List<PlatformFile> files;

  @override
  Future<FilePickerResult?> pickFiles({
    String? dialogTitle,
    String? initialDirectory,
    FileType type = FileType.any,
    List<String>? allowedExtensions,
    Function(FilePickerStatus)? onFileLoading,
    bool allowCompression = false,
    int compressionQuality = 0,
    bool allowMultiple = false,
    bool withData = false,
    bool withReadStream = false,
    bool lockParentWindow = false,
    bool readSequential = false,
  }) async =>
      FilePickerResult(files);
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory docs;
  late Directory picked;

  setUpAll(() {
    RustLib.initMock(api: api);
    // A sent video's bubble watches its visibility on a timer of its own.
    VisibilityDetectorController.instance.updateInterval = Duration.zero;
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  setUp(() {
    api.sent.clear();
    api.route = 'refused';
    docs = Directory.systemTemp.createTempSync('picked_docs');
    picked = Directory('${docs.path}/picked_images')..createSync();
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => docs.path);
  });
  tearDown(() => docs.deleteSync(recursive: true));

  /// A library pick the way file_picker leaves it on an iPhone.
  PlatformFile pick(String name, {int? size}) {
    final f = File('${picked.path}/$name')..writeAsBytesSync([1, 2, 3]);
    return PlatformFile(path: f.path, name: name, size: size ?? 3);
  }

  final outside = File('${Directory.systemTemp.path}/x1_not_a_pick.png');

  Future<GlobalKey<NavigatorState>> open(
      WidgetTester tester, List<PlatformFile> files,
      {List<Override> extra = const []}) async {
    FilePicker.platform = _Picker(files);
    final nav = GlobalKey<NavigatorState>();
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        chatProvider.overrideWith(ChatNotifier.new),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        ...extra,
      ]),
      child: MaterialApp(
        navigatorKey: nav,
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: SizedBox()),
      ),
    ));
    unawaited(nav.currentState!.push(hollowMobileRoute<void>(
      settings: const RouteSettings(name: MobileChatRoute.routeName),
      builder: (_) => const MobileChatRoute(peerId: kFriendPeerId1),
    )));
    await pumpFor(tester);
    await tester.tap(find.bySemanticsLabel('Attach a file'));
    await pumpFor(tester);
    await tester.tap(find.text('Photo or video'));
    await settleIo(tester);
    return nav;
  }

  List<String> left() =>
      [for (final e in picked.listSync()) e.uri.pathSegments.last];

  Future<void> asIos(WidgetTester tester, Future<void> Function() body) async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    try {
      await body();
      // The toasts' own timers.
      await tester.pump(const Duration(seconds: 10));
      await tester.pumpWidget(const SizedBox());
      await tester.runAsync(
          () => Future<void>.delayed(const Duration(milliseconds: 200)));
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
  }

  /// The Android composer's "Photo or video" row against the photo picker
  /// [answer]s, one per open; records what each open asked for.
  Future<List<MethodCall>> androidPicks(WidgetTester tester,
      List<Future<Object?> Function()> answers, int opens,
      {List<Override> extra = const []}) async {
    final asked = <MethodCall>[];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('hollow/media_pick'),
            (call) async {
      asked.add(call);
      return answers[asked.length - 1]();
    });
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    try {
      await open(tester, [pick('fallback.jpg')], extra: extra);
      for (var i = 1; i < opens; i++) {
        await tester.tap(find.bySemanticsLabel('Attach a file'));
        await pumpFor(tester);
        await tester.tap(find.text('Photo or video'));
        await settleIo(tester);
      }
    } finally {
      debugDefaultTargetPlatformOverride = null;
    }
    return asked;
  }

  Map<String, Object?> copied(String name) {
    final f = File('${docs.path}/file_picker/1/$name')
      ..createSync(recursive: true)
      ..writeAsBytesSync([1]);
    return {'path': f.path, 'name': name, 'size': 1};
  }

  Future<void> drainToasts(WidgetTester tester) async {
    await tester.pump(const Duration(seconds: 10));
    await tester.pumpWidget(const SizedBox());
  }

  // Review nit: the picker let a person choose ten while seven were staged,
  // and copied all ten before Dart dropped three.
  testWidgets('Android: the photo picker offers only the room left',
      (tester) async {
    final asked = await androidPicks(tester, [
      () async => [copied('a.jpg'), copied('b.jpg'), copied('c.jpg')],
      () async => null,
    ], 2);
    expect([for (final c in asked) (c.arguments as Map)['maxItems']], [10, 7]);
    await drainToasts(tester);
  });

  // The storage node epic sends files over the limit in a DM; the photo picker
  // copied nothing past the limit, so a long video could never be picked there.
  group('Android: the photo picker copies as much as this chat can send', () {
    const own = OwnNodeView(
        endpoint: 'https://n.example',
        nodeId: 'ab',
        fingerprint: 'ab',
        health: OwnNodeHealth.ok,
        maxFileBytes: 2 * 1024 * 1024 * 1024);
    final cases = <String, (OwnNodeView?, NodeLinkView, int)>{
      'no node of ours': (null, const NodeLinkView(weOffer: true), kMaxFileSendBytes),
      'offered, not answered': (own, const NodeLinkView(weOffer: true), own.maxFileBytes!),
      'accepted': (own, const NodeLinkView(weOffer: true, theyAccepted: true), own.maxFileBytes!),
      'declined': (own, const NodeLinkView(weOffer: true, theyAccepted: false), kMaxFileSendBytes),
      'not offered': (own, const NodeLinkView(), kMaxFileSendBytes),
    };
    for (final MapEntry(key: name, value: (node, link, max)) in cases.entries) {
      testWidgets(name, (tester) async {
        final asked = await androidPicks(tester, [() async => null], 1, extra: [
          ownNodeViewProvider.overrideWithValue(node),
          nodeLinkViewProvider.overrideWith((_, _) => link),
        ]);
        expect((asked.single.arguments as Map)['maxBytes'], max);
        await drainToasts(tester);
      });
    }
  });

  // A large send answers "kept, not read", so nothing deleted its picker copy: a
  // plain video of any size stayed on the phone until the next launch.
  testWidgets('a pick sent through the node goes once its post is stored',
      (tester) async {
    await asIos(tester, () async {
      api.route = 'node';
      final nav = await open(
          tester, [pick('trip.mov', size: kMaxFileSendBytes + 1)]);
      expect(left(), ['trip.mov']);
      await tester.tap(find.bySemanticsLabel('Send message'));
      await settleIo(tester);
      expect(api.sent, hasLength(1));
      expect(left(), ['trip.mov'], reason: 'the pass is still reading it');

      final events = ProviderScope.containerOf(nav.currentContext!)
          .read(eventStreamProvider.notifier);
      NetworkEvent placement(String id, [String state = 'queued']) =>
          NetworkEvent.filePlacement(
          fileId: id,
          state: state,
          sent: BigInt.zero,
          total: BigInt.one,
          nodeOnly: true);
      events.debugDispatch(placement('another'));
      await settleIo(tester);
      expect(left(), ['trip.mov'], reason: 'that was another post');
      events.debugDispatch(placement('landed'));
      await settleIo(tester);
      expect(left(), isEmpty, reason: 'the post has its own sealed copy now');
      // Both done, so the keep-alive's hold on the process ends with the test.
      events
        ..debugDispatch(placement('another', 'placed'))
        ..debugDispatch(placement('landed', 'placed'));
    });
  });

  /// A pick sent through the node whose send then failed, its chat still open.
  Future<GlobalKey<NavigatorState>> failedSend(WidgetTester tester) async {
    api.route = 'node';
    final nav =
        await open(tester, [pick('trip.mov', size: kMaxFileSendBytes + 1)]);
    // The bytes on disk say it is a large file too.
    File('${picked.path}/trip.mov').openSync(mode: FileMode.append)
      ..truncateSync(kMaxFileSendBytes + 1)
      ..closeSync();
    await tester.tap(find.bySemanticsLabel('Send message'));
    await settleIo(tester);
    final events = ProviderScope.containerOf(nav.currentContext!)
        .read(eventStreamProvider.notifier);
    events.debugDispatch(const NetworkEvent.fileFailed(
        fileId: 'another', error: 'storage_node:no_space'));
    await settleIo(tester);
    expect(left(), ['trip.mov']);
    events.debugDispatch(NetworkEvent.fileFailed(
        fileId: api.sentMid!, error: 'storage_node:no_space'));
    await settleIo(tester);
    return nav;
  }

  testWidgets('a pick whose send failed waits for Try again, and goes with the '
      'chat', (tester) async {
    await asIos(tester, () async {
      final nav = await failedSend(tester);
      expect(left(), ['trip.mov'], reason: 'Try again reads it');
      expect(find.text('Try again'), findsOneWidget);
      nav.currentState!.pop();
      await settleIo(tester);
      await tester.pump(const Duration(seconds: 1));
      await settleIo(tester);
      expect(left(), isEmpty, reason: 'as a staged pick does');
    });
  });

  testWidgets('a pick whose failed send is deleted goes at once',
      (tester) async {
    await asIos(tester, () async {
      final nav = await failedSend(tester);
      final c = ProviderScope.containerOf(nav.currentContext!);
      await tester.runAsync(() => c
          .read(chatProvider.notifier)
          .deleteMessage(kFriendPeerId1, api.sentMid!));
      await settleIo(tester);
      expect(left(), isEmpty);
    });
  });

  testWidgets('a pick sent again goes once that post is stored',
      (tester) async {
    await asIos(tester, () async {
      final nav = await failedSend(tester);
      final first = api.sentMid;
      await tester.tap(find.text('Try again'));
      await settleIo(tester);
      expect(api.sent, hasLength(2));
      expect(api.sentMid, isNot(first));
      expect(left(), ['trip.mov']);
      final events = ProviderScope.containerOf(nav.currentContext!)
          .read(eventStreamProvider.notifier);
      for (final state in ['queued', 'placed']) {
        events.debugDispatch(NetworkEvent.filePlacement(
            fileId: 'landed',
            state: state,
            sent: BigInt.zero,
            total: BigInt.one,
            nodeOnly: true));
        await settleIo(tester);
      }
      expect(left(), isEmpty);
    });
  });

  testWidgets('a send that fails after its chat closed leaves no copy',
      (tester) async {
    await asIos(tester, () async {
      api.route = 'node';
      final nav = await open(
          tester, [pick('trip.mov', size: kMaxFileSendBytes + 1)]);
      final c = ProviderScope.containerOf(nav.currentContext!);
      await tester.tap(find.bySemanticsLabel('Send message'));
      await settleIo(tester);
      nav.currentState!.pop();
      await settleIo(tester);
      await tester.pump(const Duration(seconds: 1));
      await settleIo(tester);
      expect(left(), ['trip.mov'], reason: 'the pass is still reading it');
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.fileFailed(
              fileId: api.sentMid!, error: 'storage_node:no_space'));
      await settleIo(tester);
      expect(left(), isEmpty);
    });
  });

  testWidgets('Android: a pick that could not be copied says so',
      (tester) async {
    await androidPicks(tester, [
      () async => [
            copied('a.jpg'),
            {'name': 'cloud.mov', 'path': null, 'failed': true},
          ],
    ], 1);
    expect(find.text(pickFailedNotice(1)), findsOneWidget);
    await drainToasts(tester);
  });

  testWidgets('Android: a picker already open is no error', (tester) async {
    final asked = await androidPicks(tester, [
      () async => throw PlatformException(code: 'busy'),
    ], 1);
    expect(asked, hasLength(1));
    expect(find.textContaining("Couldn't"), findsNothing,
        reason: 'the open picker answers for itself');
    expect(find.text('fallback.jpg'), findsNothing);
    await drainToasts(tester);
  });

  testWidgets('Android: a picker already open is no error, a missing one '
      'falls back to the file picker', (tester) async {
    final asked = await androidPicks(tester, [
      () async => throw PlatformException(code: 'busy'),
      () async => throw PlatformException(code: 'no_picker'),
    ], 2);
    expect(asked, hasLength(2));
    expect(find.textContaining("Couldn't"), findsNothing);
    expect(find.text('fallback.jpg'), findsOneWidget,
        reason: 'the plugin took over where no system picker exists');
    await drainToasts(tester);
  });

  testWidgets('a pick refused for its size leaves no copy behind',
      (tester) async {
    await asIos(tester, () async {
      await open(tester, [
        pick('ok.jpg'),
        pick('huge.mov', size: kMaxFileSendBytes + 1),
      ]);
      expect(left(), ['ok.jpg'], reason: 'the refused copy stays on disk');
    });
  });

  testWidgets('an unstaged pick leaves no copy behind', (tester) async {
    await asIos(tester, () async {
      await open(tester, [pick('a.jpg'), pick('b.jpg')]);
      await tester.tap(find.bySemanticsLabel('Remove a.jpg'));
      await settleIo(tester);
      expect(left(), ['b.jpg']);
    });
  });

  testWidgets('a sent pick goes once the node has read it', (tester) async {
    await asIos(tester, () async {
      outside.writeAsBytesSync([1]);
      await open(tester, [
        pick('a.jpg'),
        PlatformFile(path: outside.path, name: 'x1_not_a_pick.png', size: 1),
      ]);
      expect(left(), ['a.jpg']);
      await tester.tap(find.bySemanticsLabel('Send message'));
      await settleIo(tester);
      expect(api.sent, hasLength(2));
      expect(left(), isEmpty, reason: 'a sent copy stays on disk');
      expect(outside.existsSync(), isTrue,
          reason: 'only the picker\'s own copies go');
      outside.deleteSync();
    });
  });

  testWidgets('a pick still staged when the chat closes leaves no copy',
      (tester) async {
    await asIos(tester, () async {
      final nav = await open(tester, [pick('a.jpg')]);
      expect(left(), ['a.jpg']);
      nav.currentState!.pop();
      await tester.pump(const Duration(seconds: 1));
      await settleIo(tester);
      expect(left(), isEmpty);
    });
  });
}

Future<void> pumpFor(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

/// Lets real file and channel work finish and its answers land.
Future<void> settleIo(WidgetTester tester) async {
  for (var i = 0; i < 5; i++) {
    await pumpFor(tester);
    await tester
        .runAsync(() => Future<void>.delayed(const Duration(milliseconds: 60)));
  }
}
