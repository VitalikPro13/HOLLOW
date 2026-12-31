// Where a channel post stands that comes after later ones of its sender: a burst waits in
// the node while a catch-up brings its end first, and the open channel must read right
// without being opened again.
import 'dart:async';
import 'dart:math';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/album_grouping.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _ann = kFriendPeerId1;
const _bob = 'bob';
const _t0 = 1700000000000;
const _key = '$kServerId1:$kChannelId1';

typedef _Post = ({String who, String mid, int ms});

/// The posts of one channel on this device, in the order the store reads them.
class _Db implements RustLibApi {
  final rows = <_Post>[];

  void put(_Post p) {
    final at = rows.indexWhere((o) => o.ms > p.ms);
    rows.insert(at < 0 ? rows.length : at, p);
  }

  static storage_api.StoredChannelMessage _stored(_Post p) =>
      storage_api.StoredChannelMessage(
        id: 1,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: p.who,
        text: p.mid,
        isMine: false,
        timestamp: _t0 + p.ms,
        messageId: p.mid,
      );

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          [for (final p in rows.skip(max(0, rows.length - limit))) _stored(p)];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
          {required String serverId,
          required String channelId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async {
    final end = max(0, rows.indexWhere((p) => p.mid == beforeMid));
    return [for (final p in rows.sublist(max(0, end - limit), end)) _stored(p)];
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesAfter(
          {required String serverId,
          required String channelId,
          required int afterTs,
          String? afterMid,
          required int limit}) async {
    final from = rows.indexWhere((p) => p.mid == afterMid) + 1;
    return [for (final p in rows.skip(from).take(limit)) _stored(p)];
  }

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

final _db = _Db();

class _AllOn extends NotificationSettingsNotifier {
  @override
  NotificationSettingsState build() => const NotificationSettingsState();
}

class _Quiet implements OsNotificationSink {
  @override
  dynamic noSuchMethod(Invocation invocation) => Future<void>.value();
}

/// The channel open on screen, at its bottom.
Future<ProviderContainer> _open(WidgetTester tester) async {
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      osNotificationSinkProvider.overrideWithValue(_Quiet()),
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
      notificationSettingsProvider.overrideWith(_AllOn.new),
      unreadProvider.overrideWith(UnreadNotifier.new),
    ]),
    child: const SizedBox(),
  ));
  final c = ProviderScope.containerOf(tester.element(find.byType(SizedBox)));
  c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
  c.read(chatAtBottomProvider.notifier).state = true;
  c.read(selectedServerProvider.notifier).state = kServerId1;
  c.read(selectedChannelProvider.notifier).state = kChannelId1;
  _chats(c).paneOpened(kServerId1, kChannelId1);
  return c;
}

ChannelChatNotifier _chats(ProviderContainer c) =>
    c.read(channelChatProvider.notifier);

List<String?> _ids(ProviderContainer c) => [
      for (final m in c.read(channelChatProvider)[_key] ?? const [])
        m.messageId,
    ];

/// What the channel shows once it is left and opened again.
Future<List<String?>> _reopened(ProviderContainer c) async {
  await _chats(c).loadHistory(kServerId1, kChannelId1, reopen: true, sync: false);
  return _ids(c);
}

_Post _post(int i, {String who = _ann, int? ms}) =>
    (who: who, mid: '$who$i', ms: ms ?? i * 10);

/// The node stores a post, then says so.
bool _live(ProviderContainer c, _Post p) {
  _db.put(p);
  return _chats(c).receiveMessage(
      kServerId1, kChannelId1, p.who, p.mid, _t0 + p.ms, p.mid, '');
}

/// A catch-up's page lands.
Future<void> _page(ProviderContainer c, Iterable<_Post> posts) async {
  posts.forEach(_db.put);
  await _chats(c).mergeFromDb(kServerId1, kChannelId1);
}

Iterable<_Post> _posts(int from, int to) =>
    [for (var i = from; i <= to; i++) _post(i)];

void main() {
  setUpAll(() => RustLib.initMock(api: _db));
  setUp(_db.rows.clear);

  testWidgets('a burst overtaken by its own end stands in order at once',
      (tester) async {
    final c = await _open(tester);
    for (final p in _posts(1, 142)) {
      _live(c, p);
    }
    await _page(c, _posts(196, 225));
    for (final p in _posts(143, 195)) {
      expect(_live(c, p), isTrue);
    }
    expect(_ids(c), [for (var i = 1; i <= 225; i++) '$_ann$i']);
  });

  testWidgets("others' posts in between stand where reopening puts them",
      (tester) async {
    final c = await _open(tester);
    for (final p in _posts(1, 142)) {
      _live(c, p);
    }
    // Not part of the burst, so they did not wait.
    _live(c, _post(1, who: _bob, ms: 1505));
    _live(c, _post(2, who: _bob, ms: 1805));
    await _page(c, _posts(196, 225));
    _live(c, _post(3, who: _bob, ms: 9000));
    for (final p in _posts(143, 195)) {
      _live(c, p);
    }
    final shown = _ids(c);
    expect(shown.indexOf('${_bob}1'), shown.indexOf('${_ann}150') + 1);
    expect(shown.last, '${_bob}3');
    final again = await _reopened(c);
    expect(again, hasLength(ChannelChatNotifier.firstLoad));
    expect(shown.skip(shown.length - again.length), again);
  });

  testWidgets('two people whose clocks differ stay as they came',
      (tester) async {
    final c = await _open(tester);
    // Bob's clock is a minute behind.
    for (var i = 1; i <= 5; i++) {
      _live(c, _post(i, ms: 60000 + i * 1000));
      _live(c, _post(i, who: _bob, ms: i * 1000 + 500));
    }
    expect(_ids(c), [
      for (var i = 1; i <= 5; i++) ...['$_ann$i', '$_bob$i'],
    ]);
  });

  testWidgets("another's fast clock never pulls a late post up", (tester) async {
    final c = await _open(tester);
    _live(c, _post(1, ms: 1000));
    _live(c, _post(1, who: _bob, ms: 60000));
    _live(c, _post(2, who: 'cid', ms: 2000));
    _live(c, _post(3, ms: 4000));
    _live(c, _post(2, ms: 3000));
    expect(_ids(c), ['${_ann}1', '${_bob}1', 'cid2', '${_ann}2', '${_ann}3']);
  });

  testWidgets('nor does one of theirs from a device whose clock is ahead',
      (tester) async {
    final c = await _open(tester);
    final gap = ChannelChatNotifier.lateWithin.inMilliseconds;
    _live(c, _post(1, ms: gap + 5000));
    _live(c, _post(1, who: _bob, ms: 1000));
    _live(c, _post(3, ms: 3000));
    _live(c, _post(2, ms: 2000));
    expect(_ids(c), ['${_ann}1', '${_bob}1', '${_ann}2', '${_ann}3']);
  });

  testWidgets('posts of one millisecond keep the order they came in',
      (tester) async {
    final c = await _open(tester);
    _live(c, _post(1, ms: 10));
    _live(c, _post(2, ms: 10));
    await _page(c, [_post(9, ms: 50)]);
    for (final i in [3, 4, 5]) {
      _live(c, _post(i, ms: 10));
    }
    expect(_ids(c), [for (final i in [1, 2, 3, 4, 5, 9]) '$_ann$i']);
  });

  testWidgets('one above the window stays out of it', (tester) async {
    final c = await _open(tester);
    _posts(1, 300).forEach(_db.put);
    await _reopened(c);
    expect(_ids(c).first, '${_ann}101');
    expect(_live(c, _post(500, ms: 505)), isFalse);
    expect(_ids(c), hasLength(200));
    expect(await _chats(c).loadOlder(kServerId1, kChannelId1), 100);
    expect(_ids(c).indexOf('${_ann}500'), _ids(c).indexOf('${_ann}50') + 1);
  });

  testWidgets('one written long before stands at the end, where it is seen',
      (tester) async {
    final c = await _open(tester);
    final gap = ChannelChatNotifier.lateWithin.inMilliseconds;
    _live(c, _post(1, ms: 0));
    _live(c, _post(3, ms: 5 + gap));
    _live(c, _post(4, ms: 6 + gap));
    // Two minutes behind the newest of its sender, not behind the next one.
    _live(c, _post(2, ms: 5));
    expect(_ids(c), ['${_ann}1', '${_ann}3', '${_ann}4', '${_ann}2']);
    _live(c, _post(6, ms: 9 + gap));
    _live(c, _post(5, ms: 9));
    expect(_ids(c).skip(4), ['${_ann}5', '${_ann}6']);
  });

  testWidgets('a post of ours stands at the end, whatever another device wrote',
      (tester) async {
    final c = await _open(tester);
    final now = DateTime.now().millisecondsSinceEpoch - _t0;
    final me = c.read(identityProvider).peerId!;
    _live(c, _post(1, who: me, ms: now + 60000));
    _chats(c).addFileMessage(
        kServerId1, kChannelId1, 'file', 'a.txt', 1, 'txt', false, '/tmp/a');
    expect(_ids(c), ['${me}1', 'file']);
  });

  testWidgets('a late photo joins its album in its place', (tester) async {
    final c = await _open(tester);
    for (final i in [1, 3, 2]) {
      _chats(c).receiveMessage(
          kServerId1, kChannelId1, _ann, '', _t0 + i, 'p$i', '',
          albumId: 'album');
    }
    final rows = <ChannelChatMessage>[
      for (final m in c.read(channelChatProvider)[_key]!)
        m.copyWith(
            fileAttachment: FileAttachment(
                fileId: m.messageId!,
                fileName: 'a.png',
                fileExt: 'png',
                mimeType: 'image/png',
                sizeBytes: 1,
                isImage: true,
                totalChunks: 0,
                isComplete: true)),
    ];
    final albums = collapseChannelAlbums(rows, identityOf: (id) => id);
    expect(albums.itemsFor('p1')!.map((m) => m.messageId), ['p1', 'p2', 'p3']);
  });

  group('what was read last', () {
    Future<void> said(WidgetTester tester, ProviderContainer c, _Post p,
        {bool own = false}) async {
      _db.put(p);
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.channelMessageReceived(
              serverId: kServerId1,
              channelId: kChannelId1,
              fromPeer: p.who,
              text: p.mid,
              timestamp: _t0 + p.ms,
              messageId: p.mid,
              replyToMid: '',
              mentionsMe: false,
              duplicate: false,
              isOwn: own));
      await tester.pump(const Duration(milliseconds: 20));
    }

    String? seen(ProviderContainer c) =>
        c.read(unreadProvider).channelLastSeen[_key];
    int unread(ProviderContainer c) =>
        c.read(unreadProvider).channelUnreadCounts[_key] ?? 0;

    testWidgets('stays the newest when a late one is read', (tester) async {
      final c = await _open(tester);
      await said(tester, c, _post(1));
      await _page(c, _posts(8, 9));
      await said(tester, c, _post(2));
      expect(_ids(c), ['${_ann}1', '${_ann}2', '${_ann}8', '${_ann}9']);
      expect(seen(c), '${_ann}9');
      expect(unread(c), 0);
      await tester.pump(const Duration(seconds: 1));
    });

    testWidgets('a late one counts for a reader further up, and is not the newest',
        (tester) async {
      final c = await _open(tester);
      await said(tester, c, _post(1));
      await _page(c, _posts(8, 9));
      c.read(chatAtBottomProvider.notifier).state = false;
      await said(tester, c, _post(10));
      await said(tester, c, _post(2));
      expect(unread(c), 2);
      expect(c.read(unreadProvider).channelLatestId[_key], '${_ann}10');
      await tester.pump(const Duration(seconds: 1));
    });

    testWidgets('our own late post reads nothing below it', (tester) async {
      final c = await _open(tester);
      await said(tester, c, _post(1, who: 'me'), own: true);
      expect(seen(c), 'me1');
      await _page(c, [_post(9, who: 'me')]);
      c.read(chatAtBottomProvider.notifier).state = false;
      await said(tester, c, _post(20));
      await said(tester, c, _post(2, who: 'me'), own: true);
      expect(unread(c), 1);
      expect(seen(c), 'me1');
      await tester.pump(const Duration(seconds: 1));
    });
  });
}
