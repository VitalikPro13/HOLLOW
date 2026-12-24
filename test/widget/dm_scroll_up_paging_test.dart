// a-dmhist (0.15.1): scrolling up a DM reads older rows from this device past the
// newest 200, never doubles a row, never moves what is on screen, lets the far
// older rows go once the reader is back down, reads again when rows land below
// the oldest one read, and shows "Loading older messages" while the node fills
// the conversation's history, on the desktop pane and the phone route alike.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/dm_older_progress_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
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
import 'package:hollow/src/ui/mobile/mobile_page_route.dart';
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
          {required String peerId, required int limit}) async =>
      rows.sublist(max(0, rows.length - limit));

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
      null;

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

final _db = _Db();

Future<ProviderContainer> _pump(WidgetTester tester,
    {required bool phone}) async {
  tester.view.physicalSize =
      phone ? const Size(400, 800) : const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final nav = GlobalKey<NavigatorState>();
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      chatProvider.overrideWith(ChatNotifier.new),
      connectionStatusProvider.overrideWith(TestRelayStatus.new),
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
  await _settle(tester);
  return ProviderScope.containerOf(
      tester.element(find.byType(ScrollablePositionedList)));
}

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
    {int max = 400}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, 2500));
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
