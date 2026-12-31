// e15-t3: scrolling up a channel reads older rows from this device, keeps about
// 1,000 in memory, loads forward again on the way back down, never doubles a row
// and never moves what is on screen. The fix-round cases (after the hostile review)
// pin the blocked-run spin, deletes and late arrivals while far back, range merges,
// mark-as-read, edit and slow mode while far back, and the window generations.
import 'dart:async';
import 'dart:math';

import 'dart:io';

import 'package:flutter/material.dart';
import 'package:flutter/services.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/blocked_users_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/sync_progress_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_spacing.dart';
import 'package:hollow/src/theme/hollow_theme.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/chat/channel_paging.dart';
import 'package:hollow/src/ui/chat/older_history_line.dart';
import 'package:hollow/src/ui/components/hollow_progress_bar.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _blocked = 'blocked-person';
const _key = '$kServerId1:$kChannelId1';

/// One channel's rows on "this device", oldest first; every other FFI call stays
/// pending so the panes sit still around it.
class _Db implements RustLibApi {
  final rows = <storage_api.StoredChannelMessage>[];
  int pages = 0;

  /// Rows written by this user.
  final mine = <int>{};

  /// Rows carrying a file, and how many file lookups the app made.
  final files = <int>{};
  int fileReads = 0;

  /// The album a row is a file of.
  final albums = <int, String>{};

  /// While set, every page read waits for it (a read in flight).
  Completer<void>? gate;

  /// Asks for history beyond this device (the scroll-up hook).
  int olderAsks = 0;

  @override
  Future<void> crateApiNetworkRequestOlderChannelHistory(
      {required String serverId, required String channelId}) async {
    olderAsks++;
  }

  void fill(int n, {String Function(int i)? sender}) {
    final start = rows.length;
    for (var i = start; i < start + n; i++) {
      rows.add(row(i, sender: sender?.call(i)));
    }
  }

  storage_api.StoredChannelMessage row(int i, {String? sender}) =>
      storage_api.StoredChannelMessage(
        id: i,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: sender ?? 'peer${i % 3}',
        text: 'm${i.toString().padLeft(4, '0')}',
        isMine: mine.contains(i),
        timestamp: _t0 + i * 1000,
        messageId: 'mid$i',
        fileId: files.contains(i) ? 'file$i' : null,
        albumId: albums[i],
      );

  int _at(String? mid) => rows.indexWhere((r) => r.messageId == mid);

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          rows.sublist(max(0, rows.length - limit));

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
          {required String serverId,
          required String channelId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async {
    pages++;
    if (gate != null) await gate!.future;
    final end = _at(beforeMid);
    return rows.sublist(max(0, end - limit), max(0, end));
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesAfter(
          {required String serverId,
          required String channelId,
          required int afterTs,
          String? afterMid,
          required int limit}) async {
    pages++;
    if (gate != null) await gate!.future;
    final start = _at(afterMid) + 1;
    return rows.sublist(start, min(rows.length, start + limit));
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
      {required String fileId}) async {
    fileReads++;
    return null;
  }

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

class _Online extends OnlineIdentitiesNotifier {
  @override
  Set<String> build() => {kFriendPeerId1};
}

class _Blocked extends BlockedUsersNotifier {
  @override
  Set<String> build() => {_blocked};
}

final _db = _Db();

Future<ProviderContainer> _pump(WidgetTester tester,
    {required bool phone, bool blocked = false, bool roomOnline = false}) async {
  tester.view.physicalSize =
      phone ? const Size(400, 800) : const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final channel = testChannels[kChannelId1]!;
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      selectedServerProvider.overrideWith((_) => kServerId1),
      selectedChannelProvider.overrideWith((_) => kChannelId1),
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
      if (blocked) blockedUsersProvider.overrideWith(_Blocked.new),
      // A member online in the server's room: the desktop header shows sync
      // work only then (older pages come only from someone online).
      if (roomOnline) ...[
        overallConnectionProvider.overrideWithValue(OverallConnection.connected),
        onlineIdentitiesProvider.overrideWith(_Online.new),
        serverMembersProvider(kServerId1).overrideWith((_) async => [
              const crdt_api.MemberFfi(
                  peerId: kFriendPeerId1,
                  displayName: 'friend',
                  role: 'member',
                  nickname: '',
                  twitchUsername: '',
                  labels: []),
            ]),
      ],
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: phone
          ? MobileChatRoute(
              serverId: kServerId1,
              channelId: channel.channelId,
              channelName: channel.name,
            )
          : Scaffold(
              body: ChannelChatPane(
                serverId: kServerId1,
                channelId: channel.channelId,
                channelName: channel.name,
              ),
            ),
    ),
  ));
  await _settle(tester);
  return ProviderScope.containerOf(
      tester.element(find.byType(ScrollablePositionedList)));
}

/// The pane under a switch that can close it while the container lives on.
Future<ProviderContainer> _pumpToggle(WidgetTester tester,
    {required bool phone, required ValueNotifier<bool> show}) async {
  tester.view.physicalSize =
      phone ? const Size(400, 800) : const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final channel = testChannels[kChannelId1]!;
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      selectedServerProvider.overrideWith((_) => kServerId1),
      selectedChannelProvider.overrideWith((_) => kChannelId1),
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: ValueListenableBuilder<bool>(
        valueListenable: show,
        builder: (context, on, _) => !on
            ? const SizedBox()
            : phone
                ? MobileChatRoute(
                    serverId: kServerId1,
                    channelId: channel.channelId,
                    channelName: channel.name,
                  )
                : Scaffold(
                    body: ChannelChatPane(
                      serverId: kServerId1,
                      channelId: channel.channelId,
                      channelName: channel.name,
                    ),
                  ),
      ),
    ),
  ));
  await _settle(tester);
  return ProviderScope.containerOf(
      tester.element(find.byType(ScrollablePositionedList)));
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 4; i++) {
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

List<ChannelChatMessage> _rows(ProviderContainer c) =>
    c.read(channelChatProvider)[_key] ?? const [];

ChannelWindow _window(ProviderContainer c) =>
    c.read(channelWindowProvider)[_key] ?? const ChannelWindow();

/// Drags toward older rows (a reversed list: the finger moves down) until [done].
Future<void> _up(WidgetTester tester, bool Function() done,
    {int max = 400, bool rest = false}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, 2500));
    rest ? await _rest(tester) : await _settle(tester);
  }
  expect(done(), isTrue, reason: 'scrolling up never got there');
}

/// A drag that holds still before lifting: no fling, and scrolling has not ended yet
/// (the finger is down) until [up] runs.
Future<void> _holdDrag(WidgetTester tester, double dy) async {
  final g = await tester.startGesture(tester.getCenter(_list));
  for (var i = 0; i < 10; i++) {
    await g.moveBy(Offset(0, dy / 10));
    await tester.pump(const Duration(milliseconds: 16));
  }
  await tester.pump(const Duration(milliseconds: 200));
  await g.up();
  await tester.pump();
}

Future<void> _down(WidgetTester tester, bool Function() done,
    {int max = 400}) async {
  for (var i = 0; i < max && !done(); i++) {
    await tester.drag(_list, const Offset(0, -2500));
    await _rest(tester);
  }
  expect(done(), isTrue, reason: 'scrolling down never got there');
}

/// The rows are one unbroken run of the fake DB's `midN` rows.
void _expectContiguous(List<ChannelChatMessage> rows) {
  for (var i = 1; i < rows.length; i++) {
    final a = int.parse(rows[i - 1].messageId!.substring(3));
    final b = int.parse(rows[i].messageId!.substring(3));
    expect(b, a + 1, reason: 'a gap between mid$a and mid$b');
  }
}

void _expectEachOnce(List<ChannelChatMessage> rows) {
  final ids = rows.map((m) => m.messageId).toList();
  expect(ids.toSet().length, ids.length, reason: 'a row is in memory twice');
}

void main() {
  setUpAll(() {
    RustLib.initMock(api: _db);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    _db.rows.clear();
    _db.pages = 0;
    _db.mine.clear();
    _db.files.clear();
    _db.albums.clear();
    _db.fileReads = 0;
    _db.gate = null;
    _db.olderAsks = 0;
  });

  group('frozenLenAfter', () {
    ChannelChatMessage m(int i) => ChannelChatMessage(
        senderId: 'p', text: '$i', isMe: false, messageId: 'id$i');
    final base = [for (var i = 10; i < 20; i++) m(i)];

    test('rows put on top keep the same newest shown row', () {
      final next = [for (var i = 0; i < 10; i++) m(i), ...base];
      expect(frozenLenAfter(base, next, 6), 16);
    });
    test('a trim of the oldest rows keeps it too', () {
      expect(frozenLenAfter(base, base.sublist(4), 6), 2);
    });
    test('a deleted newest shown row falls back to the one before it', () {
      final next = [...base]..removeAt(5);
      expect(frozenLenAfter(base, next, 6), 5);
    });
    test('an arrival stays held back', () {
      expect(frozenLenAfter(base, [...base, m(99)], 10), 10);
    });
    test('no freeze stays none', () {
      expect(frozenLenAfter(base, base, null), isNull);
    });
    test('only a new last row came in at the bottom', () {
      bool cameIn(List<ChannelChatMessage> next) =>
          endsInNewRow(base, next, (r) => r.messageId);
      // As many rows as before, the oldest let go for the one that landed.
      expect(cameIn([...base.skip(1), m(99)]), isTrue);
      expect(cameIn([m(1), ...base]), isFalse);
      expect(cameIn(base.sublist(0, 9)), isFalse, reason: 'the newest deleted');
      expect(cameIn(const []), isFalse);
      final notice = ChannelChatMessage(senderId: 'p', text: '!', isMe: true);
      expect(cameIn([...base, notice]), isTrue);
      expect(endsInNewRow([...base, notice], [m(1), ...base, notice],
          (r) => r.messageId), isFalse);
      final another = ChannelChatMessage(senderId: 'p', text: '!', isMe: true);
      expect(endsInNewRow([...base, notice], [...base, notice, another],
          (r) => r.messageId), isTrue);
    });
  });

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'desktop';

    testWidgets('$where: scrolling to the top loads older rows from this device',
        (tester) async {
      _db.fill(700);
      final c = await _pump(tester, phone: phone);
      expect(_rows(c).length, ChannelChatNotifier.firstLoad);
      expect(_row('mid0'), findsNothing);
      await _up(tester, () => _row('mid0').evaluate().isNotEmpty);
      expect(_rows(c).length, 700);
      _expectEachOnce(_rows(c));
      expect(_rows(c).first.messageId, 'mid0');
      expect(_window(c).olderDone, isTrue);
      // The top of the local rows fires the hook once, however long one pulls.
      final pages = _db.pages;
      for (var i = 0; i < 3; i++) {
        await tester.drag(_list, const Offset(0, 2500));
        await _settle(tester);
      }
      expect(_window(c).topReached, 1);
      expect(_db.pages, pages, reason: 'kept reading past the oldest row');
      expect(_db.olderAsks, 1,
          reason: 'the top asks the node for older history once per fire');
      // A sync completing (cache clear, then a merge) keeps the rows read back.
      final chats = c.read(channelChatProvider.notifier);
      chats.clearServerCache(kServerId1, keepOpen: true);
      await chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      expect(_rows(c).length, 700, reason: 'a sync threw the scroll-up away');
      expect(_rows(c).first.messageId, 'mid0');
      _expectEachOnce(_rows(c));
    });

    testWidgets(
        '$where: older history arriving shows its count and how far back it reached',
        (tester) async {
      _db.fill(10);
      final c = await _pump(tester, phone: phone, roomOnline: true);
      final progress = c.read(syncProgressProvider.notifier);
      Finder mark(Type t) => find.descendant(
          of: find.byType(OlderHistoryMark), matching: find.byType(t));
      expect(find.textContaining('Loading older messages'), findsNothing);

      progress.updateProgress(kServerId1, 0, 0, olderChannel: kChannelId1);
      await tester.pump();
      expect(find.text('Loading older messages'), findsOneWidget,
          reason: 'a line with nothing new yet shows a count of 0');

      // No lowest point known: the count with the spinner, no bar.
      progress.updateProgress(kServerId1, 240, 0, olderChannel: kChannelId1);
      await tester.pump();
      expect(find.text('Loading older messages, 240 so far'), findsOneWidget);
      expect(mark(HollowSpinner), findsOneWidget);
      expect(mark(HollowProgressBar), findsNothing);

      progress.updateProgress(kServerId1, 1240, 0,
          olderChannel: kChannelId1, reached: 0.4);
      await tester.pump();
      expect(find.text('Loading older messages, 1240 so far'), findsOneWidget);
      expect(mark(HollowSpinner), findsNothing);
      final bar = tester.widget<HollowProgressBar>(mark(HollowProgressBar));
      expect(bar.value, 0.4);
      final hollow = HollowTheme.of(tester.element(mark(HollowProgressBar)));
      expect(bar.color, hollow.textSecondary,
          reason: 'the bar is louder than the spinner it stands in for');
      expect(bar.semanticLabel, 'How far back older messages have loaded');
      expect(
          tester.getTopLeft(find.text('Loading older messages, 1240 so far')).dx -
              tester.getTopRight(mark(HollowProgressBar)).dx,
          HollowSpacing.sm,
          reason: 'the bar and its words sit one gap apart on both forms');
      expect(c.read(syncProgressProvider)[kServerId1]!.totalCount, 0,
          reason: 'older pages counted toward the catch-up');

      // Background pages complete in batches while the fill goes on.
      progress.completed(kServerId1);
      await tester.pump();
      expect(find.text('Loading older messages, 1240 so far'), findsOneWidget,
          reason: 'a batch completing mid-fill hid the line');

      progress.updateProgress(kServerId1, 1300, 0,
          olderChannel: kChannelId1, reached: 1, done: true);
      await tester.pump();
      expect(find.textContaining('Loading older messages'), findsNothing,
          reason: 'the line outlived its fill');
    });

    testWidgets('$where: about 1,000 rows stay in memory, and scrolling back loads forward',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      var most = 0;
      await _up(tester, () {
        most = max(most, _rows(c).length);
        return _window(c).olderDone;
      }, rest: true);
      expect(most, lessThanOrEqualTo(ChannelChatNotifier.hardCap));
      await _rest(tester);
      expect(_rows(c).length, ChannelChatNotifier.softCap);
      expect(_window(c).detached, isTrue);
      expect(_rows(c).first.messageId, 'mid0');
      _expectEachOnce(_rows(c));
      // Back down: forward pages to the live end, the window joins it again.
      await _down(tester, () {
        most = max(most, _rows(c).length);
        return !_window(c).detached &&
            _row('mid2999').evaluate().isNotEmpty;
      });
      expect(most, lessThanOrEqualTo(ChannelChatNotifier.hardCap));
      expect(_rows(c).last.messageId, 'mid2999');
      _expectEachOnce(_rows(c));
      final rows = _rows(c);
      for (var i = 1; i < rows.length; i++) {
        expect(rows[i].timestamp.isAfter(rows[i - 1].timestamp), isTrue,
            reason: 'rows out of order at $i');
      }
    });

    testWidgets('$where: the pill counts only what lies below', (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      final chats = c.read(channelChatProvider.notifier);
      final unread = c.read(unreadProvider.notifier);
      await tester.drag(_list, const Offset(0, 1500));
      await _settle(tester);
      unread.onChannelMessage(kServerId1, kChannelId1, 'late', false,
          above: true);
      await _settle(tester);
      expect(find.byType(UnreadJumpPill), findsNothing,
          reason: 'it leads down, away from the late one');
      chats.receiveMessage(kServerId1, kChannelId1, 'peer1', 'live',
          _t0 + 9000 * 1000, 'live', '');
      unread.onChannelMessage(kServerId1, kChannelId1, 'live', false);
      await _settle(tester);
      expect(find.text('1 new message'), findsOneWidget);
      // Far back the newest rows are let go: all that came lies below.
      final rows = _rows(c).length;
      chats.trim(kServerId1, kChannelId1, 0, rows - 1);
      await _settle(tester);
      expect(find.text('2 new messages'), findsOneWidget);
    });

    testWidgets('$where: 250 arrivals while reading far back each show once',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).detached, rest: true);
      final notifier = c.read(channelChatProvider.notifier);
      // Stored by the node, then announced; one comes twice.
      for (var i = 3000; i < 3250; i++) {
        final r = _db.row(i);
        _db.rows.add(r);
        notifier.receiveMessage(kServerId1, kChannelId1, r.senderId, r.text,
            r.timestamp, r.messageId!, '');
      }
      final again = _db.row(3100);
      notifier.receiveMessage(kServerId1, kChannelId1, again.senderId,
          again.text, again.timestamp, again.messageId!, '');
      expect(_rows(c).where((m) => m.messageId == 'mid3249'), isEmpty,
          reason: 'an arrival landed after a gap');
      await _down(tester, () => !_window(c).detached);
      await _rest(tester);
      final ids = _rows(c).map((m) => m.messageId).toList();
      for (var i = 3000; i < 3250; i++) {
        expect(ids.where((id) => id == 'mid$i').length, 1, reason: 'mid$i');
      }
      _expectEachOnce(_rows(c));
    });

    testWidgets('$where: rows put on top and a trim never move the row on screen',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      // Up to the edge of the first load without crossing it.
      await _up(tester, () => _db.pages > 0);
      await _settle(tester);
      // Now one more page lands while a row sits still on screen.
      final target = _visibleRow(tester);
      final before = tester.getTopLeft(_row(target).first);
      final len = _rows(c).length;
      await c.read(channelChatProvider.notifier).loadOlder(kServerId1, kChannelId1);
      await tester.pump();
      expect(_rows(c).length, greaterThan(len));
      expect(tester.getTopLeft(_row(target).first), before,
          reason: 'older rows put on top moved $target');
      // Grow past the cap with the finger held still at the end (no fling), so the
      // trim runs only once scrolling ended, then check the row it must keep put.
      for (var i = 0; i < 200; i++) {
        await _holdDrag(tester, 2500);
        await tester.pump(const Duration(milliseconds: 50));
        if (_rows(c).length > ChannelChatNotifier.softCap) break;
        await tester.pump(const Duration(milliseconds: 400));
      }
      expect(_rows(c).length, greaterThan(ChannelChatNotifier.softCap));
      final kept = _visibleRow(tester);
      final at = tester.getTopLeft(_row(kept).first);
      await tester.pump(const Duration(milliseconds: 400));
      await tester.pump();
      expect(_rows(c).length, ChannelChatNotifier.softCap);
      expect(tester.getTopLeft(_row(kept).first), at,
          reason: 'the trim moved $kept');
    });

    testWidgets('$where: 300 rows in a row from a blocked sender never stall paging',
        (tester) async {
      _db.fill(100);
      _db.fill(300, sender: (_) => _blocked);
      _db.fill(200);
      final c = await _pump(tester, phone: phone, blocked: true);
      expect(_row('mid399'), findsNothing);
      // Up to the first page, then hands off: the pages the display hides are
      // followed without another scroll, until a page shows something.
      await _up(tester, () => _db.pages > 0);
      for (var i = 0; i < 10; i++) {
        await tester.pump();
      }
      expect(_rows(c).length, 600, reason: 'paging stalled on a hidden page');
      // The posts above the run reach the screen: paging went through it.
      await _up(tester, () => _row('mid0').evaluate().isNotEmpty);
      expect(_rows(c).length, 600);
      expect(_window(c).olderDone, isTrue);
      final pages = _db.pages;
      await _settle(tester);
      await tester.pump(const Duration(seconds: 1));
      expect(_db.pages, pages, reason: 'paging spun at the top');
    });
  }

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'desktop';

    for (final run in [1500, 3000]) {
      testWidgets(
          '$where: a blocked run of $run rows past the soft cap reads no more '
          'pages once passed or capped', (tester) async {
        _db.fill(100);
        _db.fill(run, sender: (_) => _blocked);
        _db.fill(200);
        final c = await _pump(tester, phone: phone, blocked: true);
        await _up(tester, () => _db.pages > 0);
        // Hands off: let paging, the idle trim and anything they start settle.
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        final settled = _db.pages;
        for (var i = 0; i < 60; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        expect(_db.pages, settled,
            reason: 'still reading pages hands-off: ${_db.pages - settled} '
                'more in 6 s, ${_rows(c).length} rows in memory');
        expect(_rows(c).length, lessThanOrEqualTo(ChannelChatNotifier.hardCap));
        final ids = _rows(c).map((m) => m.messageId).toSet();
        if (run + 300 <= ChannelChatNotifier.hardCap) {
          // Passed: the posts above the run are in memory, the run itself too.
          expect(ids.contains('mid99'), isTrue, reason: 'the run was never passed');
        } else {
          // Capped: the read stopped at the hard cap, inside the run.
          expect(_rows(c).length, ChannelChatNotifier.hardCap);
          expect(ids.contains('mid99'), isFalse);
        }
        _expectEachOnce(_rows(c));
      });
    }

    testWidgets('$where: a held arrival deleted before the live end stays gone',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).detached, rest: true);
      final chats = c.read(channelChatProvider.notifier);
      final r = _db.row(3000);
      _db.rows.add(r);
      chats.receiveMessage(kServerId1, kChannelId1, r.senderId, r.text,
          r.timestamp, r.messageId!, '');
      // Its author deletes it: the node hides the row and says so.
      _db.rows.removeLast();
      chats.applyDelete(kServerId1, kChannelId1, r.messageId!, r.timestamp + 1);
      await _down(tester, () => !_window(c).detached);
      await _rest(tester);
      expect(_rows(c).where((m) => m.messageId == r.messageId), isEmpty,
          reason: 'the deleted post is back in the chat');
      expect(_rows(c).last.messageId, 'mid2999');
    });

    testWidgets('$where: a sync fill inside the rows read back shows',
        (tester) async {
      _db.fill(700);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _row('mid0').evaluate().isNotEmpty);
      expect(_rows(c).length, 700);
      // 50 rows land between mid10 and mid11, older than the newest 700.
      final fill = [
        for (var j = 1; j <= 50; j++)
          storage_api.StoredChannelMessage(
            id: 10000 + j,
            serverId: kServerId1,
            channelId: kChannelId1,
            senderId: 'peer1',
            text: 'fill$j',
            isMine: false,
            timestamp: _t0 + 10 * 1000 + j,
            messageId: 'fill$j',
          ),
      ];
      _db.rows.insertAll(11, fill);
      final chats = c.read(channelChatProvider.notifier);
      chats.clearServerCache(kServerId1, keepOpen: true);
      await chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      final ids = _rows(c).map((m) => m.messageId).toList();
      final missing = [
        for (final f in fill)
          if (!ids.contains(f.messageId)) f.messageId
      ];
      expect(missing, isEmpty,
          reason: '${missing.length} filled rows never reach memory');
      expect(ids.indexOf('fill1'), ids.indexOf('mid10') + 1,
          reason: 'the fill is not where it belongs');
      expect(_rows(c).length, 750);
      expect(_rows(c).first.messageId, 'mid0',
          reason: 'the rows under the reader went');
      _expectEachOnce(_rows(c));
    });

    testWidgets('$where: a sync fill below the row on screen does not move it',
        (tester) async {
      _db.fill(700);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _db.pages > 0);
      await _rest(tester);
      final target = _visibleRow(tester);
      final before = tester.getTopLeft(_row(target).first);
      final at = _db.rows.indexWhere((r) => r.messageId == target);
      final fill = [
        for (var j = 1; j <= 20; j++)
          storage_api.StoredChannelMessage(
            id: 20000 + j,
            serverId: kServerId1,
            channelId: kChannelId1,
            senderId: 'peer1',
            text: 'below$j',
            isMine: false,
            timestamp: _db.rows[at + 5].timestamp + j,
            messageId: 'below$j',
          ),
      ];
      _db.rows.insertAll(at + 6, fill);
      final chats = c.read(channelChatProvider.notifier);
      chats.clearServerCache(kServerId1, keepOpen: true);
      await chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      expect(_rows(c).any((m) => m.messageId == 'below1'), isTrue);
      expect(tester.getTopLeft(_row(target).first), before,
          reason: 'rows filled in below moved $target');
    });

    for (final run in [250, 1500]) {
      testWidgets(
          '$where: a channel whose newest $run rows are from a blocked sender '
          'pages to its posts and then sits still', (tester) async {
        _db.fill(300);
        _db.fill(run, sender: (_) => _blocked);
        final c = await _pump(tester, phone: phone, blocked: true);
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        expect(_row('mid299').evaluate().isNotEmpty, isTrue,
            reason: '${_rows(c).length} rows in memory, ${_db.pages} pages read');
        // A little scroll and a rest run the idle trim. The newest rows the display
        // hides stay, or the trim would cut them and the bottom would page them back
        // in, forever.
        await tester.drag(_list, const Offset(0, 200));
        await _rest(tester);
        for (var i = 0; i < 30; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        final settled = _db.pages;
        for (var i = 0; i < 60; i++) {
          await tester.pump(const Duration(milliseconds: 100));
        }
        expect(_db.pages, settled, reason: 'still reading pages hands-off');
        expect(_window(c).detached, isFalse);
      });
    }

    testWidgets(
        '$where: a held arrival the DB no longer serves is not carried to the '
        'live end', (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).detached, rest: true);
      final r = _db.row(3000);
      _db.rows.add(r);
      c.read(channelChatProvider.notifier).receiveMessage(kServerId1, kChannelId1,
          r.senderId, r.text, r.timestamp, r.messageId!, '');
      // A deletion that came inside a sync batch: the row is hidden, no event.
      _db.rows.removeLast();
      await _down(tester, () => !_window(c).detached);
      await _rest(tester);
      expect(_rows(c).where((m) => m.messageId == r.messageId), isEmpty);
    });

    testWidgets('$where: a page in flight when the top moves lands nowhere',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _db.pages > 0);
      await _rest(tester);
      final chats = c.read(channelChatProvider.notifier);
      _db.gate = Completer<void>();
      final page = chats.loadOlder(kServerId1, kChannelId1);
      await tester.pump();
      expect(_window(c).loadingOlder, isTrue, reason: 'precondition: in flight');
      final top = _rows(c).length;
      chats.trim(kServerId1, kChannelId1, 50, top);
      _db.gate!.complete();
      _db.gate = null;
      await page;
      await _settle(tester);
      _expectContiguous(_rows(c));
      _expectEachOnce(_rows(c));
    });

    testWidgets('$where: a merge past the hard cap keeps the rows under a reader',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).detached, rest: true);
      final target = _visibleRow(tester);
      final before = tester.getTopLeft(_row(target).first);
      final top = _rows(c).first.messageId;
      final at = _db.rows.indexWhere((r) => r.messageId == target);
      final fill = [
        for (var j = 1; j <= 1500; j++)
          storage_api.StoredChannelMessage(
            id: 40000 + j,
            serverId: kServerId1,
            channelId: kChannelId1,
            senderId: 'peer1',
            text: 'over$j',
            isMine: false,
            timestamp: _db.rows[at + 40].timestamp + 1,
            messageId: 'over$j',
          ),
      ];
      _db.rows.insertAll(at + 41, fill);
      final chats = c.read(channelChatProvider.notifier);
      chats.clearServerCache(kServerId1, keepOpen: true);
      await chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      await tester.pump();
      expect(_rows(c).length, lessThanOrEqualTo(ChannelChatNotifier.hardCap));
      expect(_rows(c).first.messageId, top, reason: 'the rows above went');
      expect(_rows(c).any((m) => m.messageId == 'over1'), isTrue);
      expect(_window(c).detached, isTrue);
      expect(tester.getTopLeft(_row(target).first), before);
      _expectEachOnce(_rows(c));
    });

    testWidgets('$where: mark as read while far back names the newest message',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).detached, rest: true);
      final chats = c.read(channelChatProvider.notifier);
      expect(_rows(c).last.messageId, isNot('mid2999'));
      expect(chats.latestIdOf(kServerId1, kChannelId1), 'mid2999');
      final r = _db.row(3000);
      _db.rows.add(r);
      chats.receiveMessage(kServerId1, kChannelId1, r.senderId, r.text,
          r.timestamp, r.messageId!, '');
      expect(chats.latestIdOf(kServerId1, kChannelId1), 'mid3000');
      _db.rows.removeLast();
      chats.applyDelete(kServerId1, kChannelId1, 'mid3000', r.timestamp + 1);
      expect(chats.latestIdOf(kServerId1, kChannelId1), 'mid2999');
    });

    testWidgets('$where: slow mode counts an own post let go while far back',
        (tester) async {
      _db.mine.add(2990);
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      final chats = c.read(channelChatProvider.notifier);
      final own = DateTime.fromMillisecondsSinceEpoch(_t0 + 2990 * 1000);
      expect(chats.newestOwnAt(kServerId1, kChannelId1), own);
      await _up(tester, () => _window(c).detached, rest: true);
      expect(_rows(c).any((m) => m.isMe), isFalse);
      expect(chats.newestOwnAt(kServerId1, kChannelId1), own,
          reason: 'the own post let go no longer counts');
    });

    testWidgets('$where: slow mode counts an own album from its first file',
        (tester) async {
      for (var i = 2990; i < 2994; i++) {
        _db.mine.add(i);
        _db.albums[i] = 'album';
      }
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      final chats = c.read(channelChatProvider.notifier);
      final began = DateTime.fromMillisecondsSinceEpoch(_t0 + 2990 * 1000);
      expect(chats.newestOwnAt(kServerId1, kChannelId1), began);
      // The window's bottom ends up between the album's files.
      final rows = _rows(c);
      chats.trim(kServerId1, kChannelId1, 0,
          rows.indexWhere((m) => m.messageId == 'mid2992'));
      expect(_window(c).detached, isTrue);
      expect(chats.newestOwnAt(kServerId1, kChannelId1), began,
          reason: 'an album split by the bottom of the window');
      chats.trim(kServerId1, kChannelId1, 0, 10);
      expect(_rows(c).any((m) => m.isMe), isFalse);
      expect(chats.newestOwnAt(kServerId1, kChannelId1), began,
          reason: 'an album let go');
    });

    testWidgets('$where: a merge mid-read never undoes a trim or a reset',
        (tester) async {
      _db.fill(700);
      final c = await _pump(tester, phone: phone);
      await _up(tester, () => _window(c).olderDone);
      final chats = c.read(channelChatProvider.notifier);
      // A trim lands while the merge reads: it reads again from the new top.
      _db.gate = Completer<void>();
      final merge = chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      chats.trim(kServerId1, kChannelId1, 100, 700);
      _db.gate!.complete();
      _db.gate = null;
      await merge;
      expect(_rows(c).first.messageId, 'mid100', reason: 'the trim was undone');
      expect(_rows(c).length, 600);
      // A reset lands while it reads: the merge writes nothing.
      _db.gate = Completer<void>();
      final again = chats.mergeFromDb(kServerId1, kChannelId1);
      await tester.pump();
      await chats.resetToNewest(kServerId1, kChannelId1);
      final seq = _window(c).resetSeq;
      _db.gate!.complete();
      _db.gate = null;
      await again;
      await tester.pump();
      expect(_window(c).resetSeq, seq, reason: 'the reset went backwards');
      expect(_rows(c).length, ChannelChatNotifier.firstLoad);
      expect(_rows(c).last.messageId, 'mid699');
    });

    testWidgets('$where: a late arrival from a clock behind comes back at the live end',
        (tester) async {
      _db.fill(3000);
      final c = await _pump(tester, phone: phone);
      // Arrives at the live end, but its time puts it among the first rows loaded,
      // which the window still holds once the trim lets the newest go.
      const late = storage_api.StoredChannelMessage(
        id: 30000,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: 'behind',
        text: 'late',
        isMine: false,
        timestamp: _t0 + 2805 * 1000 + 500,
        messageId: 'late',
      );
      _db.rows.insert(2806, late);
      c.read(channelChatProvider.notifier).receiveMessage(kServerId1, kChannelId1,
          late.senderId, late.text, late.timestamp, 'late', '');
      await _settle(tester);
      await _up(tester, () => _window(c).detached, rest: true);
      expect(_rows(c).any((m) => m.messageId == 'late'), isFalse,
          reason: 'precondition: the trim let it go');
      await _down(tester, () => !_window(c).detached);
      await _rest(tester);
      expect(_rows(c).where((m) => m.messageId == 'late').length, 1,
          reason: 'the late arrival never came back');
      _expectEachOnce(_rows(c));
    });

    testWidgets('$where: a late post among later ones moves nothing on screen',
        (tester) async {
      _db.fill(700, sender: (_) => 'peer1');
      final c = await _pump(tester, phone: phone);
      final chats = c.read(channelChatProvider.notifier);
      // [n] rows above the newest, stored and then announced.
      void lands(int n, int j) {
        final at = _db.rows.length - n;
        final r = storage_api.StoredChannelMessage(
          id: 40000 + j,
          serverId: kServerId1,
          channelId: kChannelId1,
          senderId: 'peer1',
          text: 'late$j',
          isMine: false,
          timestamp: _db.rows[at - 1].timestamp + 1,
          messageId: 'late$j',
        );
        _db.rows.insert(at, r);
        chats.receiveMessage(kServerId1, kChannelId1, r.senderId, r.text,
            r.timestamp, r.messageId!, '');
      }

      // At the bottom, above the screen.
      final newest = tester.getTopLeft(_row('mid699').first);
      for (var j = 0; j < 5; j++) {
        lands(60, j);
        await tester.pump();
        expect(tester.getTopLeft(_row('mid699').first), newest);
      }
      await _settle(tester);
      expect(tester.getTopLeft(_row('mid699').first), newest);
      expect(find.textContaining('new message'), findsNothing);

      // Scrolled up: above the screen, then between it and the newest.
      await _holdDrag(tester, 1500);
      await _settle(tester);
      final target = _visibleRow(tester);
      final before = tester.getTopLeft(_row(target).first);
      final below = _db.rows.length -
          1 -
          _db.rows.indexWhere((r) => r.messageId == target);
      expect(below, greaterThan(5), reason: 'precondition: scrolled up');
      for (final n in [below + 40, 3]) {
        lands(n, 10 + n);
        await tester.pump();
        expect(tester.getTopLeft(_row(target).first), before,
            reason: 'a post $n above the newest moved $target');
      }
      expect([for (final m in _rows(c)) m.messageId],
          [for (final r in _db.rows.skip(_db.rows.length - _rows(c).length)) r.messageId]);
    });

    testWidgets('$where: a page in flight when the pane closes lands nowhere',
        (tester) async {
      _db.fill(3000);
      final show = ValueNotifier(true);
      final c = await _pumpToggle(tester, phone: phone, show: show);
      await _up(tester, () => _rows(c).length > ChannelChatNotifier.firstLoad);
      await _settle(tester);
      final chats = c.read(channelChatProvider.notifier);
      final seq = _window(c).resetSeq;
      _db.gate = Completer<void>();
      final page = chats.loadOlder(kServerId1, kChannelId1);
      await tester.pump();
      show.value = false;
      await _settle(tester);
      _db.gate!.complete();
      _db.gate = null;
      await page;
      await tester.pump();
      expect(_rows(c).length, ChannelChatNotifier.firstLoad,
          reason: 'a page landed on the rows kept after the close');
      expect(_rows(c).first.messageId, 'mid2800');
      expect(_window(c).resetSeq, greaterThan(seq));
      // A cleared cache starts again, still above every earlier generation.
      final closed = _window(c).resetSeq;
      chats.clearServerCache(kServerId1);
      await chats.loadHistory(kServerId1, kChannelId1, reopen: true, sync: false);
      expect(_window(c).resetSeq, greaterThan(closed));
    });
  }

  testWidgets('a merge hydrates only the rows it does not hold', (tester) async {
    for (var i = 0; i < 700; i += 10) {
      _db.files.add(i);
    }
    _db.fill(700);
    final c = await _pump(tester, phone: false);
    await _up(tester, () => _window(c).olderDone);
    final reads = _db.fileReads;
    final chats = c.read(channelChatProvider.notifier);
    await chats.mergeFromDb(kServerId1, kChannelId1);
    expect(_db.fileReads, reads, reason: 'rows already in memory read again');
    _db.files.add(10001);
    _db.rows.insert(301, _db.row(10001));
    await chats.mergeFromDb(kServerId1, kChannelId1);
    expect(_db.fileReads, reads + 1);
    expect(_rows(c).any((m) => m.messageId == 'mid10001'), isTrue);
  });

  for (final phone in [false, true]) {
    testWidgets(
        '${phone ? 'phone' : 'desktop'}: scrolling back down through a blocked '
        'run reaches the live end', (tester) async {
      _db.fill(300);
      _db.fill(1500, sender: (_) => _blocked);
      _db.fill(300);
      final c = await _pump(tester, phone: phone, blocked: true);
      await _up(tester, () => _window(c).olderDone && _row('mid0').evaluate().isNotEmpty,
          rest: true);
      expect(_window(c).detached, isTrue);
      await _down(tester, () => _row('mid2099').evaluate().isNotEmpty, max: 60);
      expect(_window(c).detached, isFalse);
      // Hands-off at the live end: nothing more to read.
      await _rest(tester);
      final settled = _db.pages;
      for (var i = 0; i < 30; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
      expect(_db.pages, settled, reason: 'still reading pages hands-off');
    });
  }

  testWidgets('a forward walk stops at the hard cap', (tester) async {
    _db.fill(3000);
    final c = await _pump(tester, phone: false);
    await _up(tester, () => _window(c).olderDone, rest: true);
    expect(_window(c).detached, isTrue);
    final chats = c.read(channelChatProvider.notifier);
    // Pages down with no idle trim between them (a fling that never stops).
    for (var i = 0; i < 15; i++) {
      await chats.loadNewer(kServerId1, kChannelId1);
    }
    expect(_rows(c).length, lessThanOrEqualTo(ChannelChatNotifier.hardCap));
    expect(_window(c).detached, isTrue);
    _expectContiguous(_rows(c));
  });

  testWidgets('a background channel keeps the old 200-row bound',
      (tester) async {
    _db.fill(10);
    final c = await _pump(tester, phone: false);
    final chats = c.read(channelChatProvider.notifier);
    for (var i = 0; i < 600; i++) {
      chats.receiveMessage(kServerId1, kChannelId2, 'peer1', 'bg$i',
          _t0 + i * 1000, 'bg$i', '');
    }
    final n = c.read(channelChatProvider)['$kServerId1:$kChannelId2']!.length;
    expect(n, ChannelChatNotifier.firstLoad,
        reason: '$n rows held for a channel no pane shows');
    // The open channel may hold what paging reads.
    for (var i = 0; i < 300; i++) {
      chats.receiveMessage(kServerId1, kChannelId1, 'peer1', 'fg$i',
          _t0 + 100000 + i * 1000, 'fg$i', '');
    }
    expect(_rows(c).length, 310);
  });

  testWidgets('desktop: Up while far back edits the newest own post',
      (tester) async {
    _db.mine.addAll([2500, 2990]);
    _db.fill(3000);
    final c = await _pump(tester, phone: false);
    await _up(tester, () => _window(c).detached, rest: true);
    expect(_rows(c).any((m) => m.messageId == 'mid2500'), isTrue,
        reason: 'precondition: an older own post is in the window');
    await tester.showKeyboard(find.byType(EditableText).first);
    await tester.sendKeyEvent(LogicalKeyboardKey.arrowUp);
    await _settle(tester);
    expect(_window(c).detached, isFalse);
    final editing = [
      for (final e in tester.widgetList<EditableText>(find.byType(EditableText)))
        e.controller.text,
    ];
    expect(editing, contains('m2990'), reason: 'editing: $editing');
    expect(editing, isNot(contains('m2500')));
  });

  test('every mark as read in the UI names latestIdOf', () {
    final misses = <String>[];
    for (final f in Directory('lib/src/ui').listSync(recursive: true)) {
      if (f is! File || !f.path.endsWith('.dart')) continue;
      final lines = f.readAsStringSync().replaceAll('\r\n', '\n').split('\n');
      for (var i = 0; i < lines.length; i++) {
        if (!lines[i].contains(RegExp(r'markChannelSeen(Latest)?\('))) continue;
        final near = lines
            .sublist(max(0, i - 4), min(lines.length, i + 7))
            .join('\n');
        if (!near.contains('latestIdOf(')) misses.add('${f.path}:${i + 1}');
      }
    }
    expect(misses, isEmpty,
        reason: 'the bottom of a window far back is not the newest message');
  });

  testWidgets('a live arrival already in memory is not added twice',
      (tester) async {
    _db.fill(250);
    final c = await _pump(tester, phone: false);
    final chats = c.read(channelChatProvider.notifier);
    final r = _db.rows[249];
    chats.receiveMessage(kServerId1, kChannelId1, r.senderId,
        '${r.text} again', r.timestamp + 5, r.messageId!, '');
    await tester.pump();
    expect(_rows(c).length, 200);
    // A late copy of a post older than every row loaded: only its page adds it.
    final old = _db.rows[10];
    chats.receiveMessage(kServerId1, kChannelId1, old.senderId, old.text,
        old.timestamp, old.messageId!, '');
    await tester.pump();
    expect(_rows(c).length, 200);
    await chats.loadOlder(kServerId1, kChannelId1);
    await tester.pump();
    expect(_rows(c).length, 250);
    _expectEachOnce(_rows(c));
  });

  // e15-fillbar fix round: the desktop header gives the line what the title
  // leaves, and the label ellipsizes; it never overflows.
  for (final w in [480.0, 520.0, 560.0, 600.0, 640.0, 700.0, 800.0]) {
    for (final (n, r) in [(0, null), (1240, 0.4), (123456, 0.4)]) {
      testWidgets(
          'desktop header at pane width $w with $n older rows and bar $r fits',
          (tester) async {
        _db.fill(10);
        final c = await _pump(tester, phone: false, roomOnline: true);
        tester.view.physicalSize = Size(w, 800);
        await tester.pump();
        c.read(syncProgressProvider.notifier).updateProgress(kServerId1, n, 0,
            olderChannel: kChannelId1, reached: r);
        await tester.pump();
        expect(tester.takeException(), isNull, reason: 'the header overflowed');
        final line = find.byType(OlderHistoryLine);
        if (w >= 560) {
          expect(line, findsOneWidget, reason: 'the line went at $w');
        }
        if (line.evaluate().isNotEmpty) {
          final header = tester.getRect(find.byType(ChatHeaderBar));
          final shown = tester.getRect(line);
          expect(shown.left >= header.left && shown.right <= header.right,
              isTrue,
              reason: 'the line $shown ran outside the header $header');
          final title = tester.getRect(find.text(testChannels[kChannelId1]!.name));
          expect(title.right <= shown.left, isTrue,
              reason: 'the line covered the title');
        }
        c.read(syncProgressProvider.notifier).clearServer(kServerId1);
        await tester.pump();
      });
    }
  }

  for (final w in [320.0, 375.0]) {
    testWidgets('phone line at width $w with 123456 older rows fits',
        (tester) async {
      _db.fill(10);
      final c = await _pump(tester, phone: true);
      tester.view.physicalSize = Size(w, 800);
      await tester.pump();
      // The route's own header runs 3 px over at 320 before any line shows
      // (not this line's doing); an overflow is reported once per box, so
      // what follows catches only the line's.
      tester.takeException();
      c.read(syncProgressProvider.notifier).updateProgress(kServerId1, 123456, 0,
          olderChannel: kChannelId1, reached: 0.4);
      await tester.pump();
      expect(tester.takeException(), isNull, reason: 'the line overflowed');
      final shown = tester.getRect(find.byType(OlderHistoryLine));
      expect(shown.right <= w, isTrue, reason: 'the line ran off the screen');
      c.read(syncProgressProvider.notifier).clearServer(kServerId1);
      await tester.pump();
    });
  }
}

/// A message row (`chatRow` keys each row by its message id).
Finder _row(String id) => find.byKey(ValueKey<Object>(id));

/// The id of a message row fully on screen, away from both ends of the viewport.
String _visibleRow(WidgetTester tester) {
  final view = tester.getRect(_list);
  final rows = find.byWidgetPredicate((w) {
    final k = w.key;
    return k is ValueKey<Object> && k.value is String &&
        (k.value as String).startsWith('mid');
  });
  for (final e in rows.evaluate()) {
    final id = (e.widget.key! as ValueKey<Object>).value as String;
    final r = tester.getRect(_row(id).first);
    if (r.top > view.top + 100 && r.bottom < view.bottom - 100) return id;
  }
  fail('no message on screen');
}
