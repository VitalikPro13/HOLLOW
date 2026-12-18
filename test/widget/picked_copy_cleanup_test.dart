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
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:hollow/src/ui/chat/staged_attachments.dart' show pickFailedNotice;

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The file picker copies every phone pick in plain outside the at-rest store
/// and never deletes it (iOS `Documents/picked_images`, kept in backups and
/// missed by the wipe). The composer deletes each copy once its use is over.
class _Api implements RustLibApi {
  final sent = <String>[];

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      const [];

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
    return true;
  }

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
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });

  setUp(() {
    api.sent.clear();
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
      WidgetTester tester, List<PlatformFile> files) async {
    FilePicker.platform = _Picker(files);
    final nav = GlobalKey<NavigatorState>();
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        chatProvider.overrideWith(ChatNotifier.new),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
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
      List<Future<Object?> Function()> answers, int opens) async {
    final asked = <MethodCall>[];
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(const MethodChannel('hollow/media_pick'),
            (call) async {
      asked.add(call);
      return answers[asked.length - 1]();
    });
    debugDefaultTargetPlatformOverride = TargetPlatform.android;
    try {
      await open(tester, [pick('fallback.jpg')]);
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

  // Review R2-4: a pick that failed to copy vanished without a word.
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
