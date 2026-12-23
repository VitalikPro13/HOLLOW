/// The card of a file of ours that was not sent: every kind says so with the
/// same line, on a computer and a phone, in a DM and a channel, and offers
/// nothing a post would (nobody has one).
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/services/at_rest.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/file_attachment_widget.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';

import '../helpers/large_send_rows.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _line = "This file wasn't sent.";

class _Api with LargeSendRows implements RustLibApi {
  final settings = <String, String>{};
  final sent = <String>[];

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
      [
        storage_api.StoredMessage(
          id: 1,
          peerId: peerId,
          text: 'a post',
          isMine: true,
          timestamp: 1700000000000,
          messageId: 'post',
        )
      ];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          [
            storage_api.StoredChannelMessage(
              id: 1,
              serverId: serverId,
              channelId: channelId,
              senderId: 'someone',
              text: 'a post',
              isMine: true,
              timestamp: 1700000000000,
              messageId: 'post',
            )
          ];

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  String crateApiNetworkMintDmMessageId({required String peerId}) =>
      'again${sent.length}';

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
    sent.add(filePath);
    return !takeLarge(
        peer: peerId, mid: messageId, path: filePath, text: messageText, album: album);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Unsent extends UnsentFilesNotifier {
  final List<UnsentFile> files;
  _Unsent(this.files);

  @override
  Map<String, UnsentFile> build() => {for (final f in files) f.messageId: f};
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory dir;

  setUpAll(() {
    RustLib.initMock(api: api);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    dir = Directory.systemTemp.createTempSync('hollow_unsent_card');
    api
      ..settings.clear()
      ..sent.clear()
      ..forgetLarge();
    AtRest.debugReadImage = (_) async => throw Exception('no picture');
  });
  tearDown(() {
    AtRest.debugReadImage = null;
    dir.deleteSync(recursive: true);
  });

  UnsentFile unsent(String name,
      {bool gone = false,
      String error = '',
      String? mid,
      bool channel = false,
      bool image = false}) {
    final file = File('${dir.path}/$name');
    if (!gone) file.writeAsStringSync('x');
    return UnsentFile(
      messageId: mid ?? name,
      peerId: channel ? null : kFriendPeerId1,
      serverId: channel ? kServerId1 : null,
      channelId: channel ? kChannelId1 : null,
      path: file.path,
      name: name,
      sizeBytes: 1,
      isImage: image,
      atMs: 1700000005000,
      error: error,
    );
  }

  Future<ProviderContainer> pumpCards(
      WidgetTester tester, List<UnsentFile> files, Widget child,
      {List<Override> extra = const []}) async {
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        unsentFilesProvider.overrideWith(() => _Unsent(files)),
        ...extra,
      ]),
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(body: Center(child: child)),
      ),
    ));
    await tester.pump(const Duration(milliseconds: 600));
    return ProviderScope.containerOf(tester.element(find.byType(Center).first));
  }

  Widget card(FileAttachment a, {bool mine = true}) =>
      FileAttachmentWidget(attachment: a, messageId: a.fileId, isMine: mine);

  const kinds = {
    'a file': 'notes.txt',
    'a photo Hollow shows as a file': 'scan.heic',
    'a video': 'clip.mp4',
    'a sound': 'song.m4a',
    'a voice message': 'Voice message.ogg',
    'a sticker pack': 'cats.hollow-pack',
    'a photo': 'beach.png',
  };
  for (final MapEntry(key: kind, value: name) in kinds.entries) {
    testWidgets('$kind says it was not sent', (tester) async {
      final f = unsent(name, image: name.endsWith('.png'));
      await pumpCards(tester, [f], card(f.attachment));
      expect(find.text(_line), findsOneWidget);
      expect(find.widgetWithText(HollowButton, 'Try again'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    });

    testWidgets('$kind whose file has gone offers nothing', (tester) async {
      final f = unsent(name, image: name.endsWith('.png'), gone: true);
      await pumpCards(tester, [f], card(f.attachment));
      expect(find.text(_line), findsOneWidget);
      expect(find.byType(HollowButton), findsNothing);
      expect(find.bySemanticsLabel(RegExp('^(Download|Save|Play) ')).evaluate()
          .where((e) => e.widget is! Semantics ||
              (e.widget as Semantics).properties.onTap != null), isEmpty);
      await tester.pumpWidget(const SizedBox());
      await tester.pump(const Duration(minutes: 1));
    });
  }

  testWidgets('a sent file and one received say nothing', (tester) async {
    final f = unsent('notes.txt');
    await pumpCards(
        tester,
        [f],
        Column(children: [
          card(f.attachment, mine: false),
          card(unsent('other.txt').attachment),
        ]));
    expect(find.text(_line), findsNothing);
  });

  testWidgets('no second try for what the file itself is refused for',
      (tester) async {
    final f = unsent('clip.txt', error: kRefusedDetails);
    await pumpCards(tester, [f], card(f.attachment));
    expect(
        find.text('$_line '
            "Hollow couldn't remove the location and camera details from it."),
        findsOneWidget);
    expect(find.text('Try again'), findsNothing);
  });

  testWidgets('Try again sends it', (tester) async {
    final f = unsent('notes.txt');
    final c = await pumpCards(tester, [f], card(f.attachment), extra: [
      chatProvider.overrideWith(ChatNotifier.new),
    ]);
    await tester.runAsync(() async {
      await tester.tap(find.text('Try again'));
      await Future<void>.delayed(const Duration(milliseconds: 200));
    });
    await tester.pump();
    expect(api.sent, [f.path]);
    expect(c.read(unsentFilesProvider), isEmpty);
    expect(find.text(_line), findsNothing);
  });

  /// The card of a large send through our storage node that failed for [error].
  Future<FileAttachment> largeCard(WidgetTester tester, ProviderContainer c,
      {String name = 'film.mkv', String error = kRefusedSourceChanged}) async {
    final path = '${dir.path}/$name';
    File(path).openSync(mode: FileMode.write)
      ..truncateSync(kMaxFileSendBytes + 1)
      ..closeSync();
    c.read(chatProvider.notifier).addFileMessage(
        kFriendPeerId1, name, name, kMaxFileSendBytes + 1, 'mkv', false, path);
    await tester.runAsync(() async {
      unawaited(c.read(fileTransferProvider.notifier).sendFile(
          peerId: kFriendPeerId1,
          filePath: path,
          messageId: name,
          viaNode: true));
      await Future<void>.delayed(const Duration(milliseconds: 300));
    });
    api.settleLarge(name, failed: error);
    c.read(fileTransferProvider.notifier).onFileFailed(name, error);
    await tester.pump();
    return c.read(chatProvider)[kFriendPeerId1]!.last.fileAttachment!;
  }

  testWidgets('an album counts an ordinary and a large file in one line',
      (tester) async {
    final a = unsent('one.mp4', error: 'Image conversion failed');
    late ProviderContainer c;
    final shown = ValueNotifier<List<FileAttachment>>([a.attachment]);
    c = await pumpCards(
        tester,
        [a],
        SizedBox(
          width: 340,
          child: ValueListenableBuilder(
            valueListenable: shown,
            builder: (_, files, _) => AlbumBubble(items: [
              for (final f in files)
                AlbumItem(
                    attachment: f,
                    messageId: f.fileId,
                    senderId: 'me',
                    timestampMs: 0,
                    isMine: true),
            ]),
          ),
        ),
        extra: [chatProvider.overrideWith(ChatNotifier.new)]);
    shown.value = [a.attachment, await largeCard(tester, c)];
    await tester.pump();
    expect(find.text(kNotSentMark), findsNWidgets(2));
    expect(find.text("2 files weren't sent."), findsOneWidget);
    api.sent.clear();
    await tester.runAsync(() async {
      await tester.tap(find.text('Try again'));
      await Future<void>.delayed(const Duration(milliseconds: 600));
    });
    await tester.pump();
    expect(api.sent, [a.path, '${dir.path}/film.mkv']);
    expect(c.read(unsentFilesProvider), isEmpty);
    expect(c.read(fileTransferProvider).values.where((t) => t.notSent), isEmpty);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 1));
  });

  testWidgets('an album marks the tiles and names the file', (tester) async {
    final a = unsent('one.mp4', error: kRefusedDetails);
    final b = unsent('two.mp4', error: 'Image conversion failed');
    final ok = unsent('three.mp4').attachment;
    AlbumItem item(FileAttachment f) => AlbumItem(
        attachment: f, messageId: f.fileId, senderId: 'me', timestampMs: 0, isMine: true);
    final items = [item(a.attachment), item(b.attachment), item(ok)];

    await pumpCards(tester, [a], SizedBox(width: 340, child: AlbumBubble(items: items)));
    expect(find.text(kNotSentMark), findsOneWidget);
    expect(find.textContaining('"one.mp4" wasn\'t sent.'), findsOneWidget);
    expect(find.text('Try again'), findsNothing);

    await tester.pumpWidget(const SizedBox());
    await pumpCards(tester, [a, b], SizedBox(width: 340, child: AlbumBubble(items: items)));
    expect(find.text(kNotSentMark), findsNWidgets(2));
    expect(find.text("2 files weren't sent."), findsOneWidget);
    expect(find.text('Try again'), findsOneWidget, reason: 'one of them can be');
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 1));
  });

  testWidgets('the mark stays inside a small tile at a large text size',
      (tester) async {
    final files = [for (var i = 0; i < 5; i++) unsent('$i.mp4')];
    await pumpCards(
        tester,
        files,
        MediaQuery(
          data: const MediaQueryData(textScaler: TextScaler.linear(2)),
          child: SizedBox(
            width: 248,
            child: AlbumBubble(items: [
              for (final f in files)
                AlbumItem(
                    attachment: f.attachment,
                    messageId: f.messageId,
                    senderId: 'me',
                    timestampMs: 0,
                    isMine: true),
            ]),
          ),
        ));
    final words = find.text(kNotSentMark);
    final signs = find.byIcon(LucideIcons.circleAlert);
    expect(signs, findsAtLeastNWidgets(3), reason: 'the narrow tiles');
    expect(words.evaluate().length + signs.evaluate().length, 5);
    for (final marks in [words, signs]) {
      for (var i = 0; i < marks.evaluate().length; i++) {
        final tile = tester.getRect(find.ancestor(
            of: marks.at(i), matching: find.byType(FileAttachmentWidget)));
        expect(tile.expandToInclude(tester.getRect(marks.at(i))), tile);
      }
    }
    expect(tester.widget<Icon>(signs.first).semanticLabel, kNotSentMark);
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(minutes: 1));
  });

  for (final phone in [false, true]) {
    for (final (channel, large) in [(false, false), (true, false), (false, true)]) {
      testWidgets(
          '${large ? 'a large send that failed in' : 'after a restart'} '
          '${channel ? 'a channel' : 'a DM'} on '
          '${phone ? 'a phone' : 'a computer'} still says it, and the card can '
          'only be sent again or deleted', (tester) async {
        tester.view.physicalSize =
            phone ? const Size(400, 800) : const Size(1280, 800);
        tester.view.devicePixelRatio = 1.0;
        addTearDown(tester.view.reset);
        if (!large) {
          api.settings[kUnsentFilesKey] =
              jsonEncode([unsent('notes.txt', channel: channel).toJson()]);
        }
        final ch = testChannels[kChannelId1]!;
        final nav = GlobalKey<NavigatorState>();
        await tester.pumpWidget(ProviderScope(
          overrides: hollowTestOverrides(extra: [
            chatProvider.overrideWith(ChatNotifier.new),
            channelChatProvider.overrideWith(ChannelChatNotifier.new),
            connectionStatusProvider.overrideWith(TestRelayStatus.new),
            myPermissionsProvider(kServerId1).overrideWith((_) async => 0xFFFF),
            selectedServerProvider
                .overrideWith((_) => channel ? kServerId1 : null),
            selectedChannelProvider
                .overrideWith((_) => channel ? kChannelId1 : null),
          ]),
          child: MaterialApp(
            navigatorKey: nav,
            theme: HollowThemeData.dark(),
            home: Scaffold(
              body: phone
                  ? const Text('home')
                  : channel
                      ? ChannelChatPane(
                          serverId: kServerId1,
                          channelId: kChannelId1,
                          channelName: ch.name)
                      : const ChatPane(peerId: kFriendPeerId1),
            ),
          ),
        ));
        if (phone) {
          unawaited(nav.currentState!.push(hollowMobileRoute<void>(
            settings: const RouteSettings(name: MobileChatRoute.routeName),
            builder: (_) => channel
                ? MobileChatRoute(
                    serverId: kServerId1,
                    channelId: kChannelId1,
                    channelName: ch.name)
                : const MobileChatRoute(peerId: kFriendPeerId1),
          )));
        }
        Future<void> settle() async {
          for (var i = 0; i < 8; i++) {
            await tester.pump(const Duration(milliseconds: 100));
          }
        }

        await settle();
        if (large) {
          await largeCard(
              tester, ProviderScope.containerOf(tester.element(find.byType(Scaffold).last)),
              name: 'notes.txt', error: 'the node stopped');
          await settle();
        }
        expect(find.text(_line), findsOneWidget);
        expect(find.text('Try again'), findsOneWidget);

        Future<void> menuOf(Finder row) async {
          phone
              ? await tester.longPress(row)
              : await tester.tap(row, buttons: kSecondaryButton);
          await settle();
        }

        await menuOf(find.text('a post'));
        for (final offered in [
          'Reply',
          'Message proof',
          if (!phone) 'Copy message ID',
          if (channel) 'Pin message',
        ]) {
          expect(find.text(offered), findsOneWidget, reason: offered);
        }
        phone
            ? Navigator.of(tester.element(find.text('Reply'))).pop()
            : await tester.tapAt(const Offset(5, 5));
        await settle();
        expect(find.text('Reply'), findsNothing);

        await menuOf(find.text('notes.txt'));
        for (final gone in [
          'Reply',
          'Message proof',
          'Copy message ID',
          'Pin message',
        ]) {
          expect(find.text(gone), findsNothing, reason: gone);
        }
        await tester.tap(find.textContaining('Delete').last);
        await settle();
        expect(find.text(_line), findsNothing);
        expect(find.text('a post'), findsOneWidget);
        await tester.pumpWidget(const SizedBox());
        await tester.pump(const Duration(minutes: 1));
      });
    }
  }
}
