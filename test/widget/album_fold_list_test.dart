// An album's photos stand as rows of their own until their file cards land, so
// one read can fold several rows ON SCREEN into the first. Two live rows that
// answer one index leave one of them stuck in the sliver, and the list is dead
// until the chat is opened again: no two live rows may ever name one index,
// however an album folds, unfolds or changes its first photo.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/large_send_rows.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _peer = kFriendPeerId1;

/// One stored post: a text, or a photo of [album].
typedef _Post = ({int n, String? album, String? replyTo});

/// One conversation on "this device", served as a DM and as a channel; every
/// other FFI call stays pending so the panes sit still around it.
class _Db with LargeSendRows implements RustLibApi {
  final posts = <_Post>[];

  /// Photos whose file card is stored.
  final cards = <int>{};

  void text(int n, {String? replyTo}) =>
      posts.add((n: n, album: null, replyTo: replyTo));

  void photos(Iterable<int> ns, {String album = 'a'}) {
    for (final n in ns) {
      posts.add((n: n, album: album, replyTo: null));
    }
  }

  /// A post that lands late, in its place by time.
  void late(int n, {String? album}) {
    final at = posts.indexWhere((p) => p.n > n);
    posts.insert(
        at < 0 ? posts.length : at, (n: n, album: album, replyTo: null));
  }

  /// The rows the list must show, oldest first, as the ids that key them.
  List<String> get rows {
    final first = <String, int>{};
    final out = <String>[];
    for (final p in posts) {
      if (p.album != null && cards.contains(p.n)) {
        if (first.containsKey(p.album)) continue;
        first[p.album!] = p.n;
      }
      out.add('mid${p.n}');
    }
    return out;
  }

  String _text(_Post p) {
    final n = p.n.toString().padLeft(4, '0');
    return p.album == null ? 'm$n' : 'p$n [file:f${p.n}]';
  }

  List<_Post> _newest(int limit) =>
      posts.sublist(max(0, posts.length - limit));

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      [
        for (final p in _newest(limit))
          storage_api.StoredMessage(
            id: p.n + 1,
            peerId: _peer,
            text: _text(p),
            isMine: false,
            timestamp: _t0 + p.n * 1000,
            messageId: 'mid${p.n}',
            fileId: p.album == null ? null : 'f${p.n}',
            albumId: p.album,
            replyToMid: p.replyTo,
          ),
      ];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          [
            for (final p in _newest(limit))
              storage_api.StoredChannelMessage(
                id: p.n + 1,
                serverId: kServerId1,
                channelId: kChannelId1,
                senderId: _peer,
                text: _text(p),
                isMine: false,
                timestamp: _t0 + p.n * 1000,
                messageId: 'mid${p.n}',
                fileId: p.album == null ? null : 'f${p.n}',
                albumId: p.album,
                replyToMid: p.replyTo,
              ),
          ];

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
          {required String peerId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async =>
      const [];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
              {required String serverId,
              required String channelId,
              required int beforeTs,
              String? beforeMid,
              required int limit}) async =>
          const [];

  @override
  Future<int> crateApiStorageCountUnreadDm(
          {required String peerId, required String lastSeenMessageId}) async =>
      0;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {}

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      !cards.contains(int.parse(fileId.substring(1)))
          ? null
          : storage_api.StoredFileInfo(
              fileId: fileId,
              fileName: '$fileId.png',
              fileExt: 'png',
              mimeType: 'image/png',
              sizeBytes: BigInt.from(10),
              chunkCount: 0,
              chunksReceived: 0,
              isImage: true,
              width: 400,
              height: 300,
              contextType: 'dm',
              contextId: _peer,
              senderId: _peer,
              isMine: false,
              createdAt: 1,
            );

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

final _db = _Db();

/// One of the four chat lists.
class _Surface {
  const _Surface(this.name, {required this.phone, required this.channel});
  final String name;
  final bool phone;
  final bool channel;

  Widget get _pane => switch ((phone, channel)) {
        (false, false) => const Scaffold(body: ChatPane(peerId: _peer)),
        (true, false) => const MobileChatRoute(peerId: _peer),
        (false, true) => const Scaffold(
            body: ChannelChatPane(
                serverId: kServerId1,
                channelId: kChannelId1,
                channelName: 'general')),
        (true, true) => const MobileChatRoute(
            serverId: kServerId1,
            channelId: kChannelId1,
            channelName: 'general'),
      };

  Future<ProviderContainer> pump(WidgetTester tester) async {
    tester.view.physicalSize =
        phone ? const Size(400, 800) : const Size(1280, 800);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    await tester.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: [
        chatProvider.overrideWith(ChatNotifier.new),
        channelChatProvider.overrideWith(ChannelChatNotifier.new),
        unreadProvider.overrideWith(UnreadNotifier.new),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        if (channel) ...[
          selectedServerProvider.overrideWith((_) => kServerId1),
          selectedChannelProvider.overrideWith((_) => kChannelId1),
        ],
      ]),
      child: MaterialApp(theme: HollowThemeData.dark(), home: _pane),
    ));
    await _settle(tester);
    final c = ProviderScope.containerOf(tester.element(_list));
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
    await _settle(tester);
    return c;
  }

  /// What a file event does: the conversation is read again from this device.
  Future<void> read(WidgetTester tester, ProviderContainer c) async {
    unawaited(channel
        ? c.read(channelChatProvider.notifier).loadHistory(
            kServerId1, kChannelId1,
            sync: false)
        : c.read(chatProvider.notifier).loadHistory(_peer));
    await _settle(tester);
  }

  /// What a deletion does: gone from the store and from memory.
  void delete(ProviderContainer c, int n) {
    _db.posts.removeWhere((p) => p.n == n);
    channel
        ? c.read(channelChatProvider.notifier).applyDelete(
            kServerId1, kChannelId1, 'mid$n', _t0)
        : c.read(chatProvider.notifier).applyDelete(_peer, 'mid$n', _t0);
  }
}

const _surfaces = [
  _Surface('desktop DM', phone: false, channel: false),
  _Surface('phone DM', phone: true, channel: false),
  _Surface('desktop channel', phone: false, channel: true),
  _Surface('phone channel', phone: true, channel: true),
];

Finder get _list => find.byType(ScrollablePositionedList);

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
  }
}

/// The ids of the rows laid out, top to bottom, with where each one starts.
Map<String, double> _laidOut(WidgetTester tester) {
  final rows = <(double, String)>[];
  for (final e in find
      .descendant(of: _list, matching: find.byType(KeyedSubtree))
      .evaluate()) {
    final key = e.widget.key;
    if (key is! ValueKey<Object> || !'${key.value}'.startsWith('mid')) continue;
    final box = e.renderObject! as RenderBox;
    rows.add((box.localToGlobal(Offset.zero).dy, '${key.value}'));
  }
  rows.sort((a, b) => a.$1.compareTo(b.$1));
  return {for (final r in rows) r.$2: r.$1};
}

/// The list is alive: nothing threw, its rows are an unbroken run of the
/// conversation in order, and it still answers a drag.
Future<void> _expectAlive(WidgetTester tester, String when,
    {bool drag = true}) async {
  expect(tester.takeException(), isNull, reason: when);
  final shown = _laidOut(tester).keys.toList();
  expect(shown, isNotEmpty, reason: '$when: no rows');
  final all = _db.rows;
  final from = all.indexOf(shown.first);
  expect(shown, all.skip(max(0, from)).take(shown.length), reason: when);
  if (!drag) return;
  final before = _laidOut(tester)[shown.last]!;
  final g = await tester.startGesture(tester.getCenter(_list));
  await g.moveBy(const Offset(0, 60));
  await g.moveBy(const Offset(0, 60));
  await tester.pump();
  final after = _laidOut(tester)[shown.last];
  expect(after, isNot(before), reason: '$when: the list ignores a drag');
  await g.moveBy(const Offset(0, -200));
  await g.up();
  await _settle(tester);
  expect(tester.takeException(), isNull, reason: '$when, after the drag');
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _db);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    _db.posts.clear();
    _db.cards.clear();
    for (var i = 0; i < 40; i++) {
      _db.text(i);
    }
  });

  for (final s in _surfaces) {
    /// The read marker's timer runs out before a test ends.
    void surfaceTest(String what,
            Future<void> Function(WidgetTester, ProviderContainer) body,
            {required void Function() given}) =>
        testWidgets('${s.name}: $what', (tester) async {
          given();
          final c = await s.pump(tester);
          await _expectAlive(tester, 'at open');
          await body(tester, c);
          await tester.pump(const Duration(seconds: 1));
        });

    surfaceTest('photos on screen fold into one album in one read', given: () {
      _db.photos([40, 41, 42]);
      _db.text(43);
    }, (tester, c) async {
      expect(find.byType(AlbumBubble), findsNothing);
      _db.cards.addAll([40, 41, 42]);
      await s.read(tester, c);
      await _expectAlive(tester, 'folded');
      expect(find.byType(AlbumBubble), findsOneWidget);
    });

    surfaceTest('two photos fold as a message lands', given: () {
      _db.photos([40, 41]);
      _db.text(42);
    }, (tester, c) async {
      _db.cards.addAll([40, 41]);
      _db.text(43);
      _db.text(44);
      await s.read(tester, c);
      await _expectAlive(tester, 'folded');
      expect(find.byType(AlbumBubble), findsOneWidget);
    });

    surfaceTest('two albums fold at once', given: () {
      _db.photos([40, 41, 42, 43]);
      _db.photos([44, 45, 46, 47], album: 'b');
      _db.text(48);
    }, (tester, c) async {
      _db.cards.addAll([for (var n = 40; n < 48; n++) n]);
      await s.read(tester, c);
      await _expectAlive(tester, 'folded');
      expect(find.byType(AlbumBubble), findsNWidgets(2));
    });

    surfaceTest('an album comes apart when its cards are gone', given: () {
      _db.photos([40, 41, 42, 43, 44]);
      _db.cards.addAll([40, 41, 42, 43, 44]);
      _db.text(45);
    }, (tester, c) async {
      expect(find.byType(AlbumBubble), findsOneWidget);
      _db.cards.clear();
      await s.read(tester, c);
      await _expectAlive(tester, 'apart');
      _db.cards.addAll([40, 41, 42, 43, 44]);
      await s.read(tester, c);
      await _expectAlive(tester, 'folded again');
      expect(find.byType(AlbumBubble), findsOneWidget);
    });

    surfaceTest('the first photo of an album changes', given: () {
      _db.photos([41, 42, 43, 44]);
      _db.cards.addAll([42, 43]);
      _db.text(45);
    }, (tester, c) async {
      // An earlier photo lands: 42 was the album's row, and 41 and 44 stood alone.
      _db.late(40, album: 'a');
      _db.cards.addAll([40, 41, 44]);
      await s.read(tester, c);
      await _expectAlive(tester, 'an earlier photo is first');
      expect(_laidOut(tester), contains('mid40'));
      // The first one is deleted: the next takes its place.
      s.delete(c, 40);
      await s.read(tester, c);
      await _expectAlive(tester, 'the first photo is deleted');
    });

    for (final photos in [2, 5]) {
      for (final (where, older, newer) in [
        ('below the screen', 40, 6),
        ('on screen', 0, 44),
        ('above the screen', 0, 90),
      ]) {
        surfaceTest('$photos photos fold $where of a reader scrolled up',
            given: () {
          for (var n = 40; n < 40 + older; n++) {
            _db.text(n);
          }
          final first = 40 + older;
          _db.photos([for (var n = first; n < first + photos; n++) n]);
          for (var n = 0; n < newer; n++) {
            _db.text(first + photos + n);
          }
        }, (tester, c) async {
          final g = await tester.startGesture(tester.getCenter(_list));
          for (var i = 0; i < 12; i++) {
            await g.moveBy(const Offset(0, 50));
            await tester.pump(const Duration(milliseconds: 16));
          }
          await tester.pump(const Duration(milliseconds: 300));
          await g.up();
          await _settle(tester);
          final box = tester.getRect(_list);
          final album = [for (final p in _db.posts) if (p.album != null) p.n];
          bool isPhoto(String id) => album.contains(int.parse(id.substring(3)));
          final before = _laidOut(tester)
            ..removeWhere((_, y) => y < box.top || y > box.bottom);
          expect(before.keys.any(isPhoto), where == 'on screen');

          _db.cards.addAll(album);
          await s.read(tester, c);
          await _expectAlive(tester, 'folded', drag: false);
          final after = _laidOut(tester);
          // Only channels hold a reader's place as rows below it go. An album
          // growing on screen pushes the newer rows down there, never the ones
          // being read above it.
          for (final e in before.entries) {
            if (!s.channel && where != 'above the screen') break;
            if (isPhoto(e.key)) continue;
            final n = int.parse(e.key.substring(3));
            if (where == 'on screen' && n > album.last) continue;
            expect(after[e.key], closeTo(e.value, 1), reason: e.key);
          }
          await _expectAlive(tester, 'after');
        });
      }
    }

    surfaceTest('a reader held in place scrolls down to the newest message',
        given: () {
      for (var n = 40; n < 80; n++) {
        _db.text(n);
      }
      _db.photos([80, 81, 82, 83, 84]);
      _db.text(85);
      _db.photos([86, 87, 88, 89, 90], album: 'b');
      _db.text(91);
    }, (tester, c) async {
      final g = await tester.startGesture(tester.getCenter(_list));
      for (var i = 0; i < 20; i++) {
        await g.moveBy(const Offset(0, 50));
        await tester.pump(const Duration(milliseconds: 16));
      }
      await tester.pump(const Duration(milliseconds: 300));
      await g.up();
      await _settle(tester);
      _db.cards.addAll([for (var n = 80; n < 91; n++) n]);
      for (var n = 92; n < 130; n++) {
        _db.text(n);
      }
      await s.read(tester, c);
      await _expectAlive(tester, 'held', drag: false);

      final seen = <String>{};
      final box = tester.getRect(_list);
      for (var i = 0; i < 60 && !seen.contains('mid129'); i++) {
        seen.addAll([
          for (final e in _laidOut(tester).entries)
            if (e.value >= box.top - 300 && e.value < box.bottom) e.key
        ]);
        final d = await tester.startGesture(tester.getCenter(_list));
        for (var k = 0; k < 4; k++) {
          await d.moveBy(const Offset(0, -50));
          await tester.pump(const Duration(milliseconds: 16));
        }
        await tester.pump(const Duration(milliseconds: 300));
        await d.up();
        await _settle(tester);
        await _expectAlive(tester, 'on the way down', drag: false);
      }
      // The end of what was held back releases it: the list goes to the newest.
      expect(seen, containsAll(['mid80', 'mid85', 'mid86', 'mid129']));
    });

    surfaceTest('photos fold across the top edge of the screen', given: () {
      _db.photos([40, 41, 42, 43, 44]);
      for (var n = 45; n < 90; n++) {
        _db.text(n);
      }
      // One more folds below, or nothing would move the rows on screen.
      _db.photos([90, 91, 92], album: 'b');
      _db.text(93);
    }, (tester, c) async {
      final box = tester.getRect(_list);
      List<String> onScreen() => [
            for (final e in _laidOut(tester).entries)
              if (e.value >= box.top && e.value < box.bottom) e.key
          ];
      final g = await tester.startGesture(tester.getCenter(_list));
      for (var i = 0; i < 400 && onScreen().first != 'mid43'; i++) {
        await g.moveBy(const Offset(0, 6));
        await tester.pump(const Duration(milliseconds: 16));
      }
      await tester.pump(const Duration(milliseconds: 300));
      await g.up();
      await _settle(tester);
      expect(onScreen().first, 'mid43');
      _db.cards.addAll([40, 41, 42, 43, 44, 90, 91, 92]);
      await s.read(tester, c);
      await _expectAlive(tester, 'folded');
    });

    surfaceTest('rows and albums on screen are kept as messages land',
        given: () {
      _db.text(40);
      _db.photos([41, 42, 43]);
      _db.cards.addAll([41, 42, 43]);
      _db.text(44);
      _db.text(45);
    }, (tester, c) async {
      Element row(String id) =>
          find.byKey(ValueKey<Object>(id)).evaluate().first;
      final album = tester.element(find.byType(AlbumBubble));
      final text = row('mid40');
      _db.text(46);
      _db.text(47);
      await s.read(tester, c);
      await _expectAlive(tester, 'landed');
      expect(tester.element(find.byType(AlbumBubble)), same(album),
          reason: 'the album was built anew');
      expect(row('mid40'), same(text), reason: 'the row was built anew');
    });

    surfaceTest('photos folding above a reader leave a drag under way alone',
        given: () {
      _db.photos([40, 41, 42]);
      for (var n = 43; n < 130; n++) {
        _db.text(n);
      }
    }, (tester, c) async {
      final g = await tester.startGesture(tester.getCenter(_list));
      for (var i = 0; i < 12; i++) {
        await g.moveBy(const Offset(0, 50));
        await tester.pump(const Duration(milliseconds: 16));
      }
      _db.cards.addAll([40, 41, 42]);
      await s.read(tester, c);
      final before = _laidOut(tester);
      await g.moveBy(const Offset(0, 40));
      await tester.pump();
      final after = _laidOut(tester);
      final row = before.keys.elementAt(before.length ~/ 2);
      expect(after[row]! - before[row]!, closeTo(40, 1));
      await g.up();
      await _expectAlive(tester, 'after');
    });

    testWidgets('${s.name}: any order of cards, late photos and deletions',
        (tester) async {
      for (var seed = 0; seed < 6; seed++) {
        final r = Random(seed);
        _db.posts.clear();
        _db.cards.clear();
        for (var i = 0; i < 30; i++) {
          _db.text(i * 2);
        }
        for (var a = 0; a < 3; a++) {
          _db.photos([for (var k = 0; k < 6; k++) 60 + a * 14 + k * 2],
              album: 'al$a');
          _db.text(72 + a * 14);
        }
        var next = 110;
        final c = await s.pump(tester);
        for (var step = 0; step < 14; step++) {
          for (var k = r.nextInt(5); k >= 0; k--) {
            final photos = [
              for (final p in _db.posts)
                if (p.album != null) p
            ];
            final p = photos[r.nextInt(photos.length)];
            switch (r.nextInt(8)) {
              case 0:
                _db.cards.remove(p.n);
              case 1 when photos.length > 6:
                s.delete(c, p.n);
              case 2 when !_db.posts.any((q) => q.n == p.n - 1):
                _db.late(p.n - 1, album: p.album);
              case 3:
                _db.text(next += 2);
              default:
                _db.cards.add(p.n);
            }
          }
          await s.read(tester, c);
          await _expectAlive(tester, 'seed $seed step $step',
              drag: step % 5 == 4);
        }
        await tester.pump(const Duration(seconds: 1));
      }
    });
  }

  testWidgets('a reply to a folded photo still quotes it and leads to its album',
      (tester) async {
    _db.photos([40, 41, 42]);
    _db.cards.addAll([40, 41, 42]);
    for (var n = 43; n < 90; n++) {
      _db.text(n);
    }
    _db.text(90, replyTo: 'mid42');
    await _surfaces.first.pump(tester);
    expect(_laidOut(tester), isNot(contains('mid42')));
    final quote = find.textContaining('p0042');
    expect(quote, findsWidgets);
    await tester.tap(quote.first);
    await _settle(tester);
    expect(tester.takeException(), isNull);
    final list = tester.getRect(_list);
    final album = tester.getRect(find.byType(AlbumBubble));
    expect(album.overlaps(list), isTrue);
    await tester.pump(const Duration(seconds: 3));
  });
}
