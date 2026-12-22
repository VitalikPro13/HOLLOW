// What is open from a channel as this device hides it, on a phone: the chat, a picture
// full screen, the pinned posts, the Archive, the voice room (#137, paths 21, 22, 24,
// 68, 70). It all goes, and the person is told why once.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/archive/archive_message_viewer.dart';
import 'package:hollow/src/ui/chat/pinned_messages.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/dialogs/export_archive_dialog.dart';
import 'package:hollow/src/ui/media/media_item.dart';
import 'package:hollow/src/ui/media/media_viewer_route.dart';
import 'package:hollow/src/ui/mobile/mobile_archive_viewer_route.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_navigation.dart';
import 'package:hollow/src/ui/mobile/tabs/mobile_chats_tab.dart';
import 'package:hollow/src/ui/shell/home_rail.dart' show HomeVoiceRoomTile;

import '../helpers/nsfw_world.dart';
import '../helpers/test_data.dart';

const _markedText = '#after-dark was marked NSFW and is hidden now.';
const _picture = MediaItem(
    attachment: FileAttachment(
        fileId: 'f',
        fileName: 'adult.webp',
        fileExt: 'webp',
        mimeType: 'image/webp',
        sizeBytes: 1,
        isImage: true,
        totalChunks: 1));

late WidgetRef _ref;

Future<void> _beat(WidgetTester t, [int n = 10]) async {
  for (var i = 0; i < n; i++) {
    await t.pump(const Duration(milliseconds: 80));
  }
}

NavigatorState get _nav => hollowNavigatorKey.currentState!;
BuildContext get _host => _ref.context;

Future<World> _open(WidgetTester tester,
    {bool marked = false,
    AgeGateMode mode = AgeGateMode.phoneRemote,
    Widget home = const Text('shell'),
    String? room}) async {
  final w = World();
  if (!marked) w.server.marked.clear();
  w.overrides = [
    pinnedReadProvider.overrideWithValue(
        (_, _) async => (rows: const <ChannelChatMessage>[], notShown: const <String>{})),
    archiveChannelMessagesProvider.overrideWith((ref, key) async => [
          ChannelChatMessage(
              senderId: 'p_nova',
              text: 'adult post',
              timestamp: DateTime(2026, 12),
              messageId: 'm1',
              isMe: false),
        ]),
  ];
  await w.open(mode: mode, room: room);
  tester.view.physicalSize = const Size(400, 800);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(UncontrolledProviderScope(
      container: w.c,
      child: MaterialApp(
          navigatorKey: hollowNavigatorKey,
          theme: HollowThemeData.dark(),
          home: Scaffold(body: Consumer(builder: (_, r, _) {
            _ref = r;
            return home;
          })))));
  await tester.pump();
  return w;
}

Future<void> _close(WidgetTester tester, World w) async {
  await tester.pumpWidget(const SizedBox());
  w.c.dispose();
  await tester.pump(const Duration(minutes: 1));
}

Future<void> _chat(WidgetTester tester, {String id = 'dark'}) async {
  unawaited(openMobileChannelOn(_nav,
      serverId: kServerId1, channelId: id, channelName: 'after-dark'));
  await _beat(tester);
}

void _viewer() => unawaited(_nav.push(mediaViewerRoute(
    item: _picture,
    mediaContext:
        const MediaContext(contextType: 'channel', contextId: kDark))));

void _pins({bool touch = true}) => showPinnedMessages(_host,
    serverId: kServerId1,
    channelId: 'dark',
    pinnedIds: const [],
    preview: (_) => '',
    onJump: (_) {},
    touch: touch);

void _archive(World w) {
  selectArchiveConversation(w.c.read, channel: kDark);
  unawaited(_nav.push(MaterialPageRoute<void>(
      builder: (_) => const MobileArchiveViewerRoute(
          serverId: kServerId1, channelId: 'dark'))));
}

int _pages(Type page) =>
    find.byType(page, skipOffstage: false).evaluate().length;

int _said(World w) =>
    w.server.logged.where((l) => l.contains('channel_hidden')).length;

void main() {
  testWidgets('path 24: a page leaves a channel marked under it, and says so once',
      (tester) async {
    final w = await _open(tester);
    await _chat(tester);
    expect(_pages(MobileChatRoute), 1, reason: 'control');
    await w.mark('dark');
    await _beat(tester);
    final got = (
      _pages(MobileChatRoute),
      find.text(_markedText).evaluate().length,
      _said(w)
    );
    await _close(tester, w);
    expect(got, (0, 1, 1));
  });

  for (final (what, closes) in [('a mark', false), ('a closing gate', true)]) {
    testWidgets('$what takes the picture, the pinned posts and the Archive along',
        (tester) async {
      final w = await _open(tester, marked: closes);
      if (closes) await w.show(true);
      await _chat(tester);
      _viewer();
      await _beat(tester);
      _pins();
      await _beat(tester);
      _archive(w);
      await _beat(tester);
      showExportArchiveDialog(_host,
          isDm: false,
          serverId: kServerId1,
          channelId: 'dark',
          name: '#after-dark',
          messageCount: 1);
      await _beat(tester);
      int left() => [
            _pages(MobileChatRoute),
            _pages(MediaViewerView),
            find.text('Pinned messages', skipOffstage: false).evaluate().length,
            _pages(MobileArchiveViewerRoute),
            find.textContaining('after-dark').evaluate().length,
          ].reduce((a, b) => a + b);
      expect(left(), greaterThanOrEqualTo(5), reason: 'control');
      if (closes) {
        w.server.closeGate();
        await w.c.read(ageGateProvider.notifier).load();
      } else {
        await w.mark('dark');
      }
      await _beat(tester);
      final toast = find.textContaining('after-dark').evaluate().length;
      final got = (left() - toast, w.c.read(archiveSelectedChannelProvider), _said(w));
      await _close(tester, w);
      expect(got, (0, null, 1));
    });
  }

  testWidgets('an ordinary channel keeps its picture and pinned posts, and so '
      'does a phone that is only waiting for the relay', (tester) async {
    final w = await _open(tester, marked: true);
    await w.show(true);
    await _chat(tester);
    _viewer();
    await _beat(tester);
    w.server.marked.add('photos');
    await w.c.read(ageGateProvider.notifier).load();
    w.c.read(ageGateProvider.notifier).hold();
    await _beat(tester);
    final n = _pages(MediaViewerView);
    await _close(tester, w);
    expect(n, 1);
  });

  testWidgets('an export dialog goes with its channel, and one of a hidden channel '
      'never opens', (tester) async {
    final w = await _open(tester);
    final dialog = find.byType(HollowDialog);
    Future<void> export() async {
      showExportArchiveDialog(_host,
          isDm: false,
          serverId: kServerId1,
          channelId: 'dark',
          name: '#after-dark',
          messageCount: 1);
      await _beat(tester, 60);
    }

    await export();
    expect(dialog, findsOneWidget, reason: 'control');
    await w.mark('dark');
    await _beat(tester);
    final left = dialog.evaluate().length;
    await export();
    final late_ = dialog.evaluate().length;
    await _close(tester, w);
    expect((left, late_), (0, 0));
  });

  testWidgets('a whole server that hides takes the picture along',
      (tester) async {
    final w = await _open(tester);
    _viewer();
    await _beat(tester);
    expect(_pages(MediaViewerView), 1, reason: 'control');
    w.server.hiddenServers.add(kServerId1);
    await w.c.read(ageGateProvider.notifier).load();
    await _beat(tester);
    final n = _pages(MediaViewerView);
    await _close(tester, w);
    expect(n, 0);
  });

  testWidgets('a closed phone in the room, with its chat open, is told once',
      (tester) async {
    final w = await _open(tester, marked: true, room: 'lounge');
    await w.show(true);
    await _chat(tester, id: 'lounge');
    w.server.closeGate();
    await w.c.read(ageGateProvider.notifier).load();
    await _beat(tester);
    final got = (w.voice.left, _pages(MobileChatRoute), _said(w));
    await _close(tester, w);
    expect(got, (1, 0, 1));
  });

  testWidgets('the computer viewer of the Archive leaves too, saying why only '
      'for a mark', (tester) async {
    for (final mark in [true, false]) {
      final w = await _open(tester,
          marked: !mark,
          mode: AgeGateMode.desktop,
          home: const ArchiveMessageViewer());
      tester.view.physicalSize = const Size(1200, 900);
      if (!mark) await w.show(true);
      selectArchiveConversation(w.c.read, channel: kDark);
      await _beat(tester);
      final post = find.textContaining('adult post', findRichText: true);
      expect(post, findsWidgets, reason: 'control');
      // As a picture of the list opens it: the Archive has no media of its own to
      // page through.
      unawaited(openMediaViewer(tester.element(post.first), _picture));
      await _beat(tester);
      expect(_pages(MediaViewerView), 1, reason: 'control');
      mark ? await w.mark('dark') : await w.show(false);
      await _beat(tester);
      final got = (
        post.evaluate().length + _pages(MediaViewerView),
        w.c.read(archiveSelectedChannelProvider),
        find.text(_markedText).evaluate().length,
        _said(w)
      );
      await _close(tester, w);
      expect(got, (0, null, mark ? 1 : 0, mark ? 1 : 0));
    }
  });

  testWidgets('path 21 and 22: a phone opens no hidden voice room, from a list or '
      'the Chats page', (tester) async {
    final w = await _open(tester, marked: true);
    final room = w.c.read(channelListProvider)['lounge']!;
    unawaited(openMobileVoiceChannel(_host, _ref, kServerId1, room)
        .catchError((_) {}));
    await _beat(tester);
    final direct = (_nav.canPop(), w.voice.joined.length);
    await _close(tester, w);
    expect(direct, (false, 0));

    final c = await _open(tester, marked: true, home: const MobileChatsTab());
    await _beat(tester);
    final tile = find.byType(HomeVoiceRoomTile);
    expect(tile, findsNothing);
    await c.show(true);
    await _beat(tester);
    final row = tester.widget<HomeVoiceRoomTile>(tile);
    // Tapped in the moment it went: the row was still there, the room is not.
    await c.show(false);
    unawaited(row.onOpen!(row.room).catchError((_) {}));
    await _beat(tester);
    final late_ = (_nav.canPop(), c.voice.joined.length);
    await c.show(true);
    unawaited(row.onOpen!(row.room).catchError((_) {}));
    await _beat(tester);
    final control = List.of(c.voice.joined);
    await _close(tester, c);
    expect(late_, (false, 0));
    expect(control, ['lounge']);
  });
}
