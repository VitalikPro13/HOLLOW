// a-dmhist (0.15.1): scrolling up a DM reads older rows from this device past the
// newest 200, never doubles a row, never moves what is on screen, lets the far
// older rows go once the reader is back down, reads again when rows land below
// the oldest one read, and shows "Loading older messages" while the node fills
// the conversation's history, on the desktop pane and the phone route alike. What
// lands at the bottom in front of the reader is read, and nothing else is. A late
// post is news when it lands off the screen, also between rows held in memory.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/dm_older_progress_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/dm_paging.dart';
import 'package:hollow/src/ui/chat/older_history_line.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:hollow/src/ui/mobile/mobile_notification_banner.dart';
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
import 'package:lucide_icons_flutter/lucide_icons.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _peer = kFriendPeerId1;

/// One conversation's rows on "this device", oldest first; every other FFI call
/// stays pending so the panes sit still around it.
class _Db implements RustLibApi {
  final rows = <storage_api.StoredMessage>[];
  int pages = 0;

  /// While set, every older page read waits for it (a read in flight).
  Completer<void>? gate;

  /// Pages also carry the cursor row and the row above it, as a page started AT
  /// the cursor's millisecond does once the cursor row is gone.
  bool overlap = false;

  /// How long a read of the newest page takes.
  Duration readTime = Duration.zero;

  void fill(int n) {
    final start = rows.length;
    for (var i = start; i < start + n; i++) {
      rows.add(row(i));
    }
  }

  /// Rows the history fill landed below the oldest one held, oldest first.
  void landBelow(int n) {
    final low = rows.isEmpty ? 0 : int.parse(rows.first.messageId!.substring(3));
    rows.insertAll(0, [for (var i = low - n; i < low; i++) row(i)]);
  }

  /// A post of theirs written right after row [i], stored where its time puts it.
  storage_api.StoredMessage landLate(int i, String mid) {
    final late = storage_api.StoredMessage(
        id: 1,
        peerId: _peer,
        text: 'words of $mid',
        isMine: false,
        timestamp: _t0 + i * 1000 + 500,
        messageId: mid);
    rows.insert(rows.indexWhere((r) => r.timestamp > late.timestamp), late);
    return late;
  }

  storage_api.StoredMessage row(int i) => storage_api.StoredMessage(
        id: i + 100000,
        peerId: _peer,
        text: 'm${i.toString().padLeft(5, '0')}',
        isMine: i % 4 == 0,
        timestamp: _t0 + i * 1000,
        messageId: 'mid$i',
      );

  int _at(String? mid) => rows.indexWhere((r) => r.messageId == mid);

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async {
    final page = rows.sublist(max(0, rows.length - limit));
    if (readTime > Duration.zero) await Future<void>.delayed(readTime);
    return page;
  }

  /// As Rust counts them: theirs, newer than the row the marker names.
  @override
  Future<int> crateApiStorageCountUnreadDm(
          {required String peerId, required String lastSeenMessageId}) async =>
      rows.skip(_at(lastSeenMessageId) + 1).where((r) => !r.isMine).length;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (key == 'seen:dm:$_peer') seen = value;
  }

  String? seen;

  /// `seen_ts:` answers how far this conversation is read, as Rust does.
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      switch (key) {
        'seen:dm:$_peer' => seen,
        'seen_ts:dm:$_peer' => rows
            .where((r) => r.messageId == seen)
            .firstOrNull
            ?.timestamp
            .toString(),
        _ => null,
      };

  @override
  String crateApiNetworkMintDmMessageId({required String peerId}) => 'reply';

  @override
  Future<void> crateApiNetworkSendMessage(
      {required String peerId,
      required String text,
      required String messageId,
      String? replyToMid,
      LinkPreviewRef? linkPreview}) async {}

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
      {required String peerId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    pages++;
    if (gate != null) await gate!.future;
    final end = _at(beforeMid);
    if (overlap) {
      return rows.sublist(max(0, end - limit + 2), min(rows.length, end + 2));
    }
    return rows.sublist(max(0, end - limit), max(0, end));
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
          {required String fileId}) async =>
      storage_api.StoredFileInfo(
        fileId: fileId,
        fileName: 'a.png',
        fileExt: 'png',
        mimeType: 'image/png',
        sizeBytes: BigInt.from(10),
        chunkCount: 0,
        chunksReceived: 0,
        isImage: true,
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
  Future<List<node_api.LargeSendFfi>>
      crateApiStorageNodeStorageNodeLargeSends() async => const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

/// A phone in the foreground shows its alerts itself.
class _InApp extends OsNotificationSink {
  @override
  bool get isMobile => true;
}

final _db = _Db();

Future<ProviderContainer> _pump(WidgetTester tester,
    {required bool phone, bool settle = true}) async {
  tester.view.physicalSize =
      phone ? const Size(400, 800) : const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final nav = GlobalKey<NavigatorState>();
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      chatProvider.overrideWith(ChatNotifier.new),
      unreadProvider.overrideWith(UnreadNotifier.new),
      connectionStatusProvider.overrideWith(TestRelayStatus.new),
      osNotificationSinkProvider.overrideWithValue(_InApp()),
    ]),
    child: MaterialApp(
      navigatorKey: nav,
      theme: HollowThemeData.dark(),
      home: phone
          ? const Scaffold(body: Text('home'))
          : const Scaffold(body: ChatPane(peerId: _peer)),
    ),
  ));
  if (phone) {
    unawaited(nav.currentState!.push(hollowMobileRoute<void>(
      settings: const RouteSettings(name: MobileChatRoute.routeName),
      builder: (_) => const MobileChatRoute(peerId: _peer),
    )));
  }
  final c = ProviderScope.containerOf(
      tester.element(find.byType(Scaffold).first));
  c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
  if (settle) await _settle(tester);
  return c;
}

/// What a sync does once it stored [n] more messages.
Future<void> _synced(WidgetTester tester, ProviderContainer c, int n) async {
  _db.fill(n);
  c.read(eventStreamProvider.notifier).debugDispatch(
      NetworkEvent.dmSyncCompleted(peerId: _peer, newMessageCount: n));
  await _settle(tester);
}

/// A large file's post, written right after row [i] and sent once it was ready.
Future<void> _comesLate(WidgetTester tester, ProviderContainer c, int i,
    String mid,
    {bool headerFirst = false, bool file = true}) async {
  final r = _db.landLate(i, mid);
  final events = c.read(eventStreamProvider.notifier);
  final header = NetworkEvent.fileHeaderReceived(
      fileId: 'f-$mid',
      fileName: 'a.png',
      sizeBytes: BigInt.from(10),
      isImage: true,
      messageId: mid,
      senderId: _peer,
      serverId: '',
      channelId: '');
  if (file && headerFirst) {
    events.debugDispatch(header);
    await _settle(tester);
  }
  events.debugDispatch(NetworkEvent.messageReceived(
      fromPeer: _peer,
      text: r.text,
      timestamp: r.timestamp,
      messageId: mid,
      replyToMid: '',
      isOwn: false,
      duplicate: false));
  if (file && !headerFirst) events.debugDispatch(header);
  await _settle(tester);
}

/// The alerts the app shows itself while it is in use.
List<String> _alerts(ProviderContainer c) => [
      for (final card in c.read(systemNotificationProvider))
        for (final m in card.messages) m.text,
    ];

/// A row of the conversation on screen, not an alert that quotes it.
Finder _inChat(String text) =>
    find.descendant(of: _list, matching: find.textContaining(text));

/// The number of the uppermost row whose text is on screen, not just built.
int _topRow(WidgetTester tester) {
  final top = tester.getRect(_list).top;
  return _numbers(tester).firstWhere((n) =>
      tester.getRect(_inChat('m${n.toString().padLeft(5, '0')}').first).top >=
      top);
}

/// The rows on screen, by number, oldest first.
List<int> _numbers(WidgetTester tester) => [
      for (final t in _onScreen(tester)) int.parse(t.substring(1)),
    ]..sort();

/// A late post above everything the chat holds: counted, not on screen.
void _late(ProviderContainer c) => c
    .read(unreadProvider.notifier)
    .onDmMessage(_peer, 'late', false, above: true);

int _unread(ProviderContainer c) =>
    c.read(unreadProvider).dmUnreadCount(_peer);

/// The read marker's timer runs out before a test ends.
Future<void> _markerSent(WidgetTester tester) =>
    tester.pump(const Duration(seconds: 1));

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
  }
}

/// Lets a scroll come to rest long enough for the idle trim.
Future<void> _rest(WidgetTester tester) async {
  await _settle(tester);
  await tester.pump(const Duration(milliseconds: 400));
  await _settle(tester);
}

Finder get _list => find.byType(ScrollablePositionedList);

List<ChatMessage> _rows(ProviderContainer c) =>
    c.read(chatProvider)[_peer] ?? const [];

/// Drags toward older rows (a reversed list: the finger moves down) until [done].
Future<void> _up(WidgetTester tester, bool Function() done,
    {int max = 400, double by = 2500}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, Offset(0, by));
    await _settle(tester);
  }
  expect(done(), isTrue, reason: 'scrolling up never got there');
}

Future<void> _down(WidgetTester tester, bool Function() done,
    {int max = 400}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, -2500));
    await _rest(tester);
  }
  expect(done(), isTrue, reason: 'scrolling down never got there');
}

int _n(ChatMessage m) => int.parse(m.messageId!.substring(3));

void _expectContiguous(List<ChatMessage> rows) {
  for (var i = 1; i < rows.length; i++) {
    expect(_n(rows[i]), _n(rows[i - 1]) + 1,
        reason: 'a gap between ${rows[i - 1].messageId} and ${rows[i].messageId}');
  }
}

/// The texts of the message rows laid out on screen now.
Set<String> _onScreen(WidgetTester tester) {
  final out = <String>{};
  for (final e in find.textContaining(RegExp(r'm-?\d{5}')).evaluate()) {
    final w = e.widget;
    final text = w is Text
        ? (w.data ?? w.textSpan?.toPlainText() ?? '')
        : w is RichText
            ? w.text.toPlainText()
            : '';
    out.addAll(RegExp(r'm-?\d{5}').allMatches(text).map((m) => m[0]!));
  }
  return out;
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _db);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    _db.rows.clear();
    _db.pages = 0;
    _db.gate = null;
    _db.overlap = false;
    _db.readTime = Duration.zero;
  });

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'desktop';

    testWidgets('$where: scrolling up reads every older row once, in order',
        (tester) async {
      _db.fill(650);
      final c = await _pump(tester, phone: phone);
      expect(_rows(c).length, 200, reason: 'the pane opens on the newest 200');
      await _up(tester, () => _rows(c).isNotEmpty && _n(_rows(c).first) == 0);
      final rows = _rows(c);
      expect(rows.length, 650);
      _expectContiguous(rows);
      expect(c.read(chatProvider.notifier).olderDone(_peer), isTrue);
      final pagesAtTop = _db.pages;
      await tester.drag(_list, const Offset(0, 2500));
      await _settle(tester);
      expect(_db.pages, pagesAtTop, reason: 'the top read nothing again');
    });

    testWidgets('$where: a page repeating rows held puts each on top once',
        (tester) async {
      _db.fill(450);
      _db.overlap = true;
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _rows(c).isNotEmpty && _n(_rows(c).first) == 0);
      final ids = _rows(c).map((m) => m.messageId).toList();
      expect(ids.toSet().length, ids.length, reason: 'a row is in memory twice');
      _expectContiguous(_rows(c));
    });

    testWidgets('$where: a page put on top never moves the rows on screen',
        (tester) async {
      _db.fill(400);
      final c = await _pump(tester, phone: phone);
      _db.gate = Completer<void>();
      await _up(tester, () => _db.pages > 0);
      // Let the drag come to rest while the read is in flight.
      await _settle(tester);
      final before = _onScreen(tester);
      expect(before, isNotEmpty);
      _db.gate!.complete();
      _db.gate = null;
      await tester.pump();
      await tester.pump();
      expect(_rows(c).length, greaterThan(200));
      expect(_onScreen(tester), containsAll(before),
          reason: 'older rows put on top shifted what the reader sees');
    });

    testWidgets('$where: an arrival while reading far back keeps the older rows',
        (tester) async {
      _db.fill(500);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _rows(c).length >= 400);
      final had = _rows(c).length;
      final shown = _onScreen(tester);
      c.read(chatProvider.notifier).receiveMessage(
          _peer, 'live', _t0 + 10000 * 1000, 'mid-live', '');
      await _settle(tester);
      expect(_rows(c).length, had + 1,
          reason: 'an arrival cut the rows read by scrolling up');
      expect(_onScreen(tester), containsAll(shown));
      expect(find.text('live'), findsNothing,
          reason: 'the arrival is held back while reading');
    });

    testWidgets('$where: back at the bottom the far older rows go',
        (tester) async {
      _db.fill(2600);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _rows(c).length >= 1400);
      await _down(tester, () => _rows(c).length <= ChatNotifier.softCap);
      final rows = _rows(c);
      expect(rows.last.messageId, 'mid2599', reason: 'the newest row stays');
      _expectContiguous(rows);
      expect(c.read(chatProvider.notifier).olderDone(_peer), isFalse);
    });

    testWidgets('$where: rows the fill lands below the oldest one are read too',
        (tester) async {
      _db.fill(250);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _rows(c).length == 250);
      expect(c.read(chatProvider.notifier).olderDone(_peer), isTrue);
      _db.landBelow(150);
      // What `DmSyncCompleted` does once a fill page lands.
      await c.read(chatProvider.notifier).loadHistory(_peer);
      await _settle(tester);
      await _up(tester, () => _rows(c).length == 400);
      final rows = _rows(c);
      expect(_n(rows.first), -150);
      _expectContiguous(rows);
    });

    testWidgets('$where: many rows landing below keep the place of a reader',
        (tester) async {
      _db.fill(500);
      final c = await _pump(tester, phone: phone);
      final chats = c.read(chatProvider.notifier);
      await tester.drag(_list, const Offset(0, 1500));
      await _settle(tester);
      expect(_rows(c).length, 200, reason: 'premise: no page was read');
      final shown = _onScreen(tester);
      _db.fill(600);
      await chats.loadHistory(_peer);
      await _settle(tester);
      expect(_n(_rows(c).first), 300);
      expect(_n(_rows(c).last), 1099);
      _expectContiguous(_rows(c));
      expect(_onScreen(tester), shown);
      c.read(chatProvider.notifier).receiveMessage(
          _peer, 'm01100', _t0 + 1100 * 1000, 'mid1100', '');
      _db.fill(1);
      await _settle(tester);
      expect(_n(_rows(c).first), 300, reason: 'an arrival took their place');
      // Back down, a reload keeps the newest page again.
      await _down(tester, () => _onScreen(tester).contains('m01100'));
      await chats.loadHistory(_peer);
      await _settle(tester);
      expect(_rows(c).length, 200);
      _expectContiguous(_rows(c));
      expect(_onScreen(tester), contains('m01100'));
    });

    testWidgets('$where: the pill counts only what lies below', (tester) async {
      _db.fill(500);
      final c = await _pump(tester, phone: phone);
      final unread = c.read(unreadProvider.notifier);
      await tester.drag(_list, const Offset(0, 1500));
      await _settle(tester);
      unread.onDmMessage(_peer, 'late', false, above: true);
      await _settle(tester);
      expect(c.read(unreadProvider).dmUnreadCount(_peer), 1);
      expect(find.byType(UnreadJumpPill), findsNothing,
          reason: 'it leads down, away from the late one');
      c.read(chatProvider.notifier).receiveMessage(
          _peer, 'live', _t0 + 10000 * 1000, 'mid-live', '');
      unread.onDmMessage(_peer, 'mid-live', false);
      await _settle(tester);
      expect(find.text('1 new message'), findsOneWidget);
    });

    // A chat of 200 rows or more is as long after the reload as before it.
    for (final n in [50, 300]) {
      testWidgets('$where, $n rows: what a sync lands in front of the reader is read',
          (tester) async {
        _db.fill(n);
        final c = await _pump(tester, phone: phone);
        expect(_unread(c), 0, reason: 'premise');
        await _synced(tester, c, 7);
        expect(_onScreen(tester),
            contains('m${(n + 6).toString().padLeft(5, '0')}'));
        expect(_unread(c), 0);
        _late(c);
        await _synced(tester, c, 7);
        expect(_unread(c), 1, reason: 'the late one is not on screen');
        await _markerSent(tester);
      });
    }

    testWidgets('$where: what lands while the person is elsewhere stays unread',
        (tester) async {
      _db.fill(300);
      final c = await _pump(tester, phone: phone);
      _late(c);
      final away = [
        if (phone)
          (bool on) => c.read(appLifecycleProvider.notifier).state =
              on ? AppLifecycleState.paused : AppLifecycleState.resumed
        else ...[
          (bool on) => c.read(windowFocusedProvider.notifier).state = !on,
          // Not focused with it, or coming back into view reads nothing.
          (bool on) {
            c.read(windowVisibleProvider.notifier).state = !on;
            if (!on) {
              c.read(windowFocusedProvider.notifier)
                ..state = false
                ..state = true;
            }
          },
        ]
      ];
      for (final go in away) {
        go(true);
        await _synced(tester, c, 8);
        expect(_unread(c), 1 + 6);
        go(false);
        await _settle(tester);
        expect(_unread(c), 1,
            reason: 'back at the bottom: read there, the late one still not');
      }
      // Reading further up.
      await tester.drag(_list, const Offset(0, 1500));
      await _settle(tester);
      await _synced(tester, c, 8);
      expect(_unread(c), 1 + 6);
      // Back at the bottom after scrolling counts as having read the chat.
      await _down(tester, () => _onScreen(tester).contains(_rows(c).last.text));
      expect(_unread(c), 0);
      await _markerSent(tester);
    });

    for (final headerFirst in [false, true]) {
      testWidgets(
          '$where: a late file is news only when it lands off the screen '
          '(${headerFirst ? 'header' : 'words'} first)', (tester) async {
        _db.fill(120);
        final c = await _pump(tester, phone: phone);
        c.read(selectedPeerProvider.notifier).state = _peer;
        await _settle(tester);
        final top = _numbers(tester).first;
        expect(top, greaterThan(60), reason: 'premise: it fills the screen');
        // A few texts were written while it was prepared: it lands among them.
        await _comesLate(tester, c, 116, 'near', headerFirst: headerFirst);
        expect(_inChat('words of near'), findsOneWidget);
        expect(_unread(c), 0);
        expect(_alerts(c), isEmpty);
        expect(c.read(unreadProvider).dmLastSeen[_peer], 'mid119',
            reason: 'the rows below it stay read');
        // More of them than the screen holds.
        await _comesLate(tester, c, top - 10, 'far', headerFirst: headerFirst);
        expect(_inChat('words of far'), findsNothing,
            reason: 'premise');
        expect(_unread(c), 1);
        expect(_alerts(c), ['words of far']);
        if (phone) {
          expect(
              find.descendant(
                  of: find.byType(MobileInChatBanner),
                  matching: find.textContaining('words of far')),
              findsOneWidget);
        }
        final ids = [for (final m in _rows(c)) m.messageId];
        expect(ids, [for (final r in _db.rows) r.messageId]);
        await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
        expect(_unread(c), 1, reason: 'a recount goes by time');
        // Scrolling to it and back reads it.
        await _up(tester,
            () => _inChat('words of far').evaluate().isNotEmpty,
            by: 200);
        await _down(
            tester, () => _onScreen(tester).contains(_rows(c).last.text));
        expect(_unread(c), 0);
        await _markerSent(tester);
      });
    }

    testWidgets('$where: a late text off the screen stands in its place at once',
        (tester) async {
      _db.fill(120);
      final c = await _pump(tester, phone: phone);
      c.read(selectedPeerProvider.notifier).state = _peer;
      await _settle(tester);
      await _comesLate(tester, c, 20, 'far', file: false);
      expect(_unread(c), 1);
      expect([for (final m in _rows(c)) m.messageId],
          [for (final r in _db.rows) r.messageId]);
      await _markerSent(tester);
    });

    testWidgets('$where: a late post right above the uppermost row is told',
        (tester) async {
      _db.fill(120);
      final c = await _pump(tester, phone: phone);
      c.read(selectedPeerProvider.notifier).state = _peer;
      await _settle(tester);
      await _comesLate(tester, c, _topRow(tester) - 1, 'edge');
      expect(_unread(c), 1);
      await _markerSent(tester);
    });

    testWidgets('$where: scrolled up, a late post is news unless it lands there',
        (tester) async {
      _db.fill(190);
      final c = await _pump(tester, phone: phone);
      c.read(selectedPeerProvider.notifier).state = _peer;
      await _up(tester, () => _numbers(tester).last < 170, by: 300);
      final seen = _numbers(tester);
      expect(seen.first, greaterThan(20), reason: 'premise');
      await _comesLate(tester, c, seen[seen.length ~/ 2], 'here');
      expect(_inChat('words of here'), findsOneWidget);
      expect(_unread(c), 0);
      expect(_alerts(c), isEmpty);
      expect(_numbers(tester).last, seen.last,
          reason: 'the rows on screen stay where they are');
      await _comesLate(tester, c, 5, 'far');
      expect(_unread(c), 1);
      expect(_alerts(c), ['words of far']);
      expect(find.byType(UnreadJumpPill), findsNothing,
          reason: 'it leads down, away from the late one');
      // An ordinary one, at the bottom, takes no late one along; on the computer
      // the pill leads to it, as ever.
      c.read(systemNotificationProvider.notifier).dismissDm(_peer);
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.messageReceived(
              fromPeer: _peer,
              text: 'm00190',
              timestamp: _t0 + 190 * 1000,
              messageId: 'mid190',
              replyToMid: '',
              isOwn: false,
              duplicate: false));
      await _settle(tester);
      expect(_unread(c), phone ? 1 : 2);
      if (!phone) expect(find.byType(UnreadJumpPill), findsOneWidget);
      await _markerSent(tester);
    });

    for (final file in [true, false]) {
      testWidgets(
          '$where: back in front, only the late post on screen is read, file: $file',
          (tester) async {
        _db.fill(120);
        final c = await _pump(tester, phone: phone);
        c.read(selectedPeerProvider.notifier).state = _peer;
        await _settle(tester);
        // The event arm judges by the host's rule, the pane by its own.
        void away(bool on) {
          c.read(windowFocusedProvider.notifier).state = !on;
          if (!phone) return;
          c.read(appLifecycleProvider.notifier).state =
              on ? AppLifecycleState.paused : AppLifecycleState.resumed;
        }
        away(true);
        await _comesLate(tester, c, 117, 'near', file: file);
        expect(_unread(c), 1);
        away(false);
        await _settle(tester);
        expect(_unread(c), 0);
        away(true);
        await _comesLate(tester, c, 20, 'far', file: file);
        expect(_unread(c), 1);
        away(false);
        await _settle(tester);
        expect(_unread(c), 1);
        await _markerSent(tester);
      });
    }

    if (!phone) {
      testWidgets('$where: a late post in sight keeps the unread below',
          (tester) async {
        _db.fill(190);
        final c = await _pump(tester, phone: phone);
        c.read(selectedPeerProvider.notifier).state = _peer;
        await _up(tester, () => _numbers(tester).last < 170, by: 300);
        final seen = _numbers(tester);
        for (final i in [190, 191]) {
          c.read(eventStreamProvider.notifier).debugDispatch(
              NetworkEvent.messageReceived(
                  fromPeer: _peer,
                  text: 'm00$i',
                  timestamp: _t0 + i * 1000,
                  messageId: 'mid$i',
                  replyToMid: '',
                  isOwn: false,
                  duplicate: false));
        }
        await _settle(tester);
        expect(_unread(c), 2, reason: 'premise');
        expect(find.byType(UnreadJumpPill), findsOneWidget);
        await _comesLate(tester, c, seen[seen.length ~/ 2], 'here', file: false);
        expect(_unread(c), 2, reason: 'two texts below were never on screen');
        expect(find.byType(UnreadJumpPill), findsOneWidget);
        await _markerSent(tester);
      });
    }

    if (phone) {
      testWidgets('phone: opening the chat reads a late post', (tester) async {
        _db.fill(300);
        final c = await _pump(tester, phone: true);
        final nav = tester.state<NavigatorState>(find.byType(Navigator).first);
        nav.pop();
        await _settle(tester);
        _late(c);
        expect(_unread(c), 1);
        unawaited(nav.push(hollowMobileRoute<void>(
          settings: const RouteSettings(name: MobileChatRoute.routeName),
          builder: (_) => const MobileChatRoute(peerId: _peer),
        )));
        await _settle(tester);
        expect(_unread(c), 0);
        await _markerSent(tester);
      });
    }

    testWidgets('$where: our answer and older rows on top read no late post',
        (tester) async {
      _db.fill(500);
      final c = await _pump(tester, phone: phone);
      _late(c);
      await tester.enterText(find.byType(EditableText).last, 'answer');
      await tester.pump();
      await tester.tap(find.byIcon(LucideIcons.send));
      await _settle(tester);
      expect(_rows(c).last.text, 'answer', reason: 'premise');
      expect(_unread(c), 1);
      expect(await c.read(chatProvider.notifier).loadOlder(_peer), 100);
      await _settle(tester);
      expect(_unread(c), 1);
      await _markerSent(tester);
    });

    testWidgets('$where: files landing while a chat opens never move its reader',
        (tester) async {
      _db.fill(300);
      _db.readTime = const Duration(milliseconds: 80);
      final c = await _pump(tester, phone: phone, settle: false);
      final events = c.read(eventStreamProvider.notifier);
      // Faster than one read, each reloading the chat.
      Future<void> burst() async {
        for (var i = 0; i < 20; i++) {
          events.debugDispatch(
              const NetworkEvent.fileCompleted(fileId: 'f', diskPath: ''));
          await tester.pump(const Duration(milliseconds: 60));
        }
      }

      await burst();
      expect(_rows(c), isNotEmpty, reason: 'premise');
      await tester.drag(_list, const Offset(0, 1500));
      await burst();
      final shown = _onScreen(tester);
      expect(shown, isNot(contains('m00299')), reason: 'premise');
      await _settle(tester);
      expect(_onScreen(tester), shown);
      await _markerSent(tester);
    });

    testWidgets('$where: the header says older messages are loading, then not',
        (tester) async {
      _db.fill(20);
      final c = await _pump(tester, phone: phone);
      expect(find.byType(OlderHistoryLine), findsNothing);
      final lines = c.read(dmOlderProgressProvider.notifier);
      lines.update(_peer, 0, null);
      await _settle(tester);
      expect(find.text('Loading older messages'), findsOneWidget);
      expect(
          find.descendant(
              of: find.byType(OlderHistoryLine),
              matching: find.byType(HollowSpinner)),
          findsOneWidget);
      lines.update(_peer, 240, 0.4);
      await _settle(tester);
      expect(find.text('Loading older messages, 240 so far'), findsOneWidget);
      // Another conversation's fill shows nothing here.
      lines.update('someone-else', 9, null);
      lines.update(_peer, 240, null, done: true);
      await _settle(tester);
      expect(find.byType(OlderHistoryLine), findsNothing);
    });
  }

  test('a stalled fill line ages out', () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    var now = DateTime(2026, 12, 11, 12);
    DmOlderProgressNotifier.now = () => now;
    addTearDown(() => DmOlderProgressNotifier.now = DateTime.now);
    c.read(dmOlderProgressProvider.notifier).update(_peer, 5, null);
    now = now.add(DmOlderProgressNotifier.stale + const Duration(seconds: 1));
    c.read(dmOlderProgressProvider.notifier).update('other', 1, null);
    expect(c.read(dmOlderProgressProvider).keys, ['other']);
  });

  test('a trim keeps more than nearRows shown rows above the screen', () {
    ChatMessage m(int i, {String? album}) => ChatMessage(
        text: 't$i',
        isMe: false,
        timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + i),
        messageId: 'mid$i',
        albumId: album);
    // Rows 0..1499, where 1000..1199 are one album shown as its first row.
    final rows = [
      for (var i = 0; i < 1500; i++)
        m(i, album: i >= 1000 && i < 1200 ? 'album' : null)
    ];
    final shown = [
      for (final r in rows)
        if (r.albumId == null || r.messageId == 'mid1000') r
    ];
    // Reader at raw row 1210: only one shown row (the album) between 1000 and it.
    final start = DmPager.trimStart(rows, shown, 1210);
    final above = shown.where((r) => _n(r) >= start && _n(r) < 1210).length;
    expect(above, greaterThan(DmPager.nearRows));
    expect(start, lessThan(1000));
    // The reader just below the soft cap's cut: the cut moves up past 30 shown rows.
    final plain = [for (var i = 0; i < 1500; i++) m(i)];
    expect(DmPager.trimStart(plain, plain, 520), 520 - DmPager.nearRows - 1);
    final folded = [
      for (var i = 0; i < 1500; i++) m(i, album: i >= 450 && i < 520 ? 'a' : null)
    ];
    final foldedShown = [
      for (final r in folded)
        if (r.albumId == null || r.messageId == 'mid450') r
    ];
    expect(DmPager.trimStart(folded, foldedShown, 520), 420);
    // Plenty of shown rows above: the trim cuts down to the soft cap.
    expect(DmPager.trimStart(rows, rows, 1400), 1500 - ChatNotifier.softCap);
  });
}
