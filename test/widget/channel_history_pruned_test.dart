// e15-t8b: rows a history prune deleted (this device's window or a server's
// retention) leave an open channel at once, on desktop and phone, without a restart;
// a channel no pane shows reads the database again; a span the prune left rows in is
// re-read.
// e15-t8b-fix: a peek joined onto pruned rows is let go or detached, a read begun
// before the prune lands without its rows, and a reader far back keeps their place.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';
import 'package:scrollable_positioned_list/scrollable_positioned_list.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _key = '$kServerId1:$kChannelId1';

/// One channel's rows on "this device", oldest first; every other FFI call stays
/// pending so the panes sit still around it.
class _Db implements RustLibApi {
  final rows = <storage_api.StoredChannelMessage>[];

  /// While set, a read answers with the rows as they were when it began, once completed.
  Completer<void>? hold;

  Future<List<storage_api.StoredChannelMessage>> _answer(List<storage_api.StoredChannelMessage> out) async {
    final wait = hold;
    if (wait != null) await wait.future;
    return out;
  }

  void fill(int n) {
    rows.clear();
    for (var i = 0; i < n; i++) {
      rows.add(storage_api.StoredChannelMessage(
        id: i,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: 'peer${i % 3}',
        text: 'm${i.toString().padLeft(4, '0')}',
        isMine: false,
        timestamp: _t0 + i * 1000,
        messageId: 'mid$i',
      ));
    }
  }

  int _at(String? mid) => rows.indexWhere((r) => r.messageId == mid);

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessages(
          {required String serverId, required String channelId, required int limit}) =>
      _answer(rows.sublist(max(0, rows.length - limit)));

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesBefore(
      {required String serverId,
      required String channelId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) {
    final end = _at(beforeMid);
    return _answer(end < 0 ? const [] : rows.sublist(max(0, end - limit), end));
  }

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesAfter(
      {required String serverId,
      required String channelId,
      required int afterTs,
      String? afterMid,
      required int limit}) {
    final start = _at(afterMid) + 1;
    return _answer(rows.sublist(start, min(rows.length, start + limit)));
  }

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesByIds(
      {required String serverId, required String channelId, required List<String> messageIds}) {
    expect(messageIds.length, lessThanOrEqualTo(64), reason: 'a by-id read past the store\'s cap');
    return _answer([for (final r in rows) if (messageIds.contains(r.messageId)) r]);
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata({required String fileId}) async => null;

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
      {required List<String> messageIds}) async {
    final wait = hold;
    if (wait != null) await wait.future;
    return const [];
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

final _db = _Db();

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 4; i++) {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
  }
}

Future<ProviderContainer> _pump(WidgetTester tester, {required bool phone}) async {
  tester.view.physicalSize = phone ? const Size(400, 800) : const Size(1280, 800);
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
      home: phone
          ? MobileChatRoute(serverId: kServerId1, channelId: channel.channelId, channelName: channel.name)
          : Scaffold(
              body: ChannelChatPane(serverId: kServerId1, channelId: channel.channelId, channelName: channel.name),
            ),
    ),
  ));
  await _settle(tester);
  return ProviderScope.containerOf(tester.element(find.byType(ScrollablePositionedList)));
}

List<String> _texts(ProviderContainer c) => [for (final m in c.read(channelChatProvider)[_key] ?? const <ChannelChatMessage>[]) m.text];

/// The node's word that rows `first..last` (by index) of the channel were pruned.
network_api.NetworkEvent _pruned(int first, int last, {bool whole = true}) =>
    network_api.NetworkEvent.channelHistoryPruned(channels: [
      network_api.PrunedChannelFfi(
        serverId: kServerId1,
        channelId: kChannelId1,
        fromMs: _t0 + first * 1000,
        toMs: _t0 + last * 1000,
        whole: whole,
      ),
    ]);

void main() {
  setUpAll(() => RustLib.initMock(api: _db));

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'desktop';

    testWidgets('$where: pruned rows leave the open channel at once', (tester) async {
      _db.fill(12);
      final c = await _pump(tester, phone: phone);
      expect(_texts(c), contains('m0000'), reason: 'precondition: the old rows are shown');
      expect(find.text('m0011'), findsOneWidget);
      _db.rows.removeRange(0, 8);
      c.read(eventStreamProvider.notifier).debugDispatch(_pruned(0, 7));
      await _settle(tester);
      expect(_texts(c), ['m0008', 'm0009', 'm0010', 'm0011'], reason: 'a pruned row stayed in memory');
      expect(find.text('m0000'), findsNothing, reason: 'a pruned row is still on screen');
      expect(find.text('m0011'), findsOneWidget, reason: 'a kept row left the screen');
    });

    testWidgets('$where: a span the prune left rows in is read again', (tester) async {
      _db.fill(12);
      final c = await _pump(tester, phone: phone);
      // Retention kept m0003 (held at first sight) inside the pruned span.
      _db.rows.removeWhere((r) => r.messageId != 'mid3' && r.id < 8);
      c.read(eventStreamProvider.notifier).debugDispatch(_pruned(0, 7, whole: false));
      await _settle(tester);
      expect(_texts(c), ['m0003', 'm0008', 'm0009', 'm0010', 'm0011']);
    });
  }

  group('a pane open across a prune', () {
    late List<int> asked;

    ProviderContainer box({String? Function()? reader}) {
      asked = [];
      final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
        channelChatProvider.overrideWith(ChannelChatNotifier.new),
        peekSendProvider.overrideWithValue((sid, cid, request, newer, from) async => asked.add(request)),
        peekCloseProvider.overrideWithValue((sid, cid) async {}),
        peekWindowedProvider.overrideWithValue(() => true),
      ]));
      addTearDown(c.dispose);
      c.read(channelChatProvider.notifier).paneOpened(kServerId1, kChannelId1, reader: reader);
      return c;
    }

    ChannelChatNotifier chats(ProviderContainer c) => c.read(channelChatProvider.notifier);
    ChannelPeekNotifier peeks(ProviderContainer c) => c.read(channelPeekProvider.notifier);
    ChannelWindow window(ProviderContainer c) => c.read(channelWindowProvider)[_key] ?? const ChannelWindow();
    void prune(ProviderContainer c, int first, int last, {bool whole = true}) =>
        c.read(eventStreamProvider.notifier).debugDispatch(_pruned(first, last, whole: whole));

    /// Rows 1..n before the oldest saved row, as another member's copy answers a peek.
    network_api.NetworkEvent_ChannelOlderPage peekPage(int request, int n) => network_api.NetworkEvent.channelOlderPage(
          serverId: kServerId1,
          channelId: kChannelId1,
          request: request,
          newer: false,
          rows: [
            for (var i = n; i >= 1; i--)
              network_api.PeekRowFfi(senderId: 'peer0', text: 'p$i', timestamp: _t0 - i * 1000, messageId: 'p$i', reactions: const []),
          ],
          end: network_api.PeekEndFfi.more,
          retryMs: 0,
        ) as network_api.NetworkEvent_ChannelOlderPage;

    /// Every saved row in memory and the oldest reached, with a peek joined above them.
    Future<void> peekJoined(ProviderContainer c) async {
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await chats(c).loadOlder(kServerId1, kChannelId1);
      expect(window(c).olderDone, isTrue, reason: 'precondition: the saved rows reach the oldest kept');
      expect(peeks(c).loadOlder(kServerId1, kChannelId1), isTrue);
      peeks(c).onPage(peekPage(asked.last, 3));
      expect(c.read(channelPeekProvider)[_key]?.rows.length, 3, reason: 'precondition: the peek joined');
    }

    test('a prune of the oldest saved rows lets the peek joined onto them go', () async {
      _db.fill(12);
      final c = box(reader: () => 'mid11');
      await peekJoined(c);
      _db.rows.removeRange(0, 4);
      prune(c, 0, 3);
      expect(_texts(c).first, 'm0004');
      expect(c.read(channelPeekProvider)[_key], isNull, reason: 'the peek stayed joined across the pruned rows');
    });

    test('a reader among the peeked rows keeps them, detached, and scrolling down fills the stretch', () async {
      _db.fill(12);
      final c = box(reader: () => 'p2');
      await peekJoined(c);
      _db.rows.removeRange(0, 4);
      prune(c, 0, 3);
      final peek = c.read(channelPeekProvider)[_key];
      expect(peek?.rows.map((m) => m.messageId), ['p3', 'p2', 'p1'], reason: 'the rows on screen went');
      expect(peek?.detached, isTrue, reason: 'the peek stayed joined across the pruned rows');
      expect(peeks(c).loadNewer(kServerId1, kChannelId1), isTrue, reason: 'the stretch is not asked');
    });

    test('a prune of rows the peek does not meet leaves it be', () async {
      _db.fill(12);
      final c = box(reader: () => 'mid11');
      await peekJoined(c);
      _db.rows.removeRange(5, 7);
      prune(c, 5, 6);
      expect(c.read(channelPeekProvider)[_key]?.rows.length, 3);
      expect(c.read(channelPeekProvider)[_key]?.detached, isFalse);
    });

    test('a peek asked while the prune ran lands nowhere', () async {
      _db.fill(12);
      final c = box(reader: () => 'mid11');
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await chats(c).loadOlder(kServerId1, kChannelId1);
      expect(peeks(c).loadOlder(kServerId1, kChannelId1), isTrue);
      final request = asked.last;
      _db.rows.removeRange(0, 4);
      prune(c, 0, 3);
      expect(peeks(c).hasOpen(kServerId1, kChannelId1), isFalse, reason: 'the ask judged before the prune stayed open');
      peeks(c).onPage(peekPage(request, 3));
      expect(c.read(channelPeekProvider)[_key]?.rows ?? const [], isEmpty, reason: 'a page met the pruned rows');
    });

    test('a page read before the prune lands without the pruned rows', () async {
      _db.fill(300);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      _db.hold = Completer();
      final older = chats(c).loadOlder(kServerId1, kChannelId1);
      _db.rows.removeRange(0, 50);
      prune(c, 0, 49);
      _db.hold!.complete();
      _db.hold = null;
      await older;
      expect(_texts(c).first, 'm0050', reason: 'a page read before the prune put its rows back');
      expect(_texts(c).length, 250);
    });

    test('a history read begun before the prune lands without the pruned rows', () async {
      _db.fill(12);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      _db.hold = Completer();
      final read = chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      _db.rows.removeRange(0, 8);
      prune(c, 0, 7);
      _db.hold!.complete();
      _db.hold = null;
      await read;
      expect(_texts(c), ['m0008', 'm0009', 'm0010', 'm0011'], reason: 'a read begun before the prune put its rows back');
    });

    test('a read landing after a partial prune drops what the prune took', () async {
      _db.fill(12);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      _db.hold = Completer();
      final read = chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      _db.rows.removeWhere((r) => r.messageId != 'mid3' && r.id < 8);
      prune(c, 0, 7, whole: false);
      _db.hold!.complete();
      _db.hold = null;
      await read;
      await pumpEventQueue();
      expect(_texts(c), ['m0003', 'm0008', 'm0009', 'm0010', 'm0011']);
    });

    /// Runs [read] across a prune of rows [first]..[last] that lands while it reads.
    Future<void> across(ProviderContainer c, Future<Object?> Function() read, int first, int last) async {
      _db.hold = Completer();
      final reading = read();
      _db.rows.removeWhere((r) => r.id >= first && r.id <= last);
      prune(c, first, last);
      _db.hold!.complete();
      _db.hold = null;
      await reading;
      await pumpEventQueue();
    }

    test('a page down read before the prune lands without the pruned rows', () async {
      _db.fill(300);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await chats(c).loadOlder(kServerId1, kChannelId1);
      chats(c).trim(kServerId1, kChannelId1, 0, 100);
      expect(window(c).detached, isTrue, reason: 'precondition: the newest rows were let go');
      await across(c, () => chats(c).loadNewer(kServerId1, kChannelId1), 100, 119);
      expect(_texts(c), isNot(contains('m0100')), reason: 'a page read before the prune put its rows back');
      expect(_texts(c).sublist(99, 101), ['m0099', 'm0120']);
    });

    test('a jump read before the prune never shows a row it took', () async {
      _db.fill(600);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await across(c, () => chats(c).jumpTo(kServerId1, kChannelId1, 'mid150'), 100, 160);
      expect(_texts(c), isNot(contains('m0150')), reason: 'the jump showed a pruned row');
    });

    test('a merge read before the prune lands without the pruned rows', () async {
      _db.fill(300);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await across(c, () => chats(c).mergeFromDb(kServerId1, kChannelId1), 150, 160);
      expect(_texts(c), isNot(contains('m0155')), reason: 'a merge read before the prune put its rows back');
      expect(_texts(c).length, 189);
    });

    test('reactions read before the prune never put its rows back', () async {
      _db.fill(12);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await across(c, () => chats(c).reloadReactions(kServerId1, kChannelId1), 0, 7);
      expect(_texts(c), ['m0008', 'm0009', 'm0010', 'm0011']);
    });

    test('a jump to the oldest rows read before the prune lands without the pruned rows', () async {
      _db.fill(300);
      final c = box();
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await across(c, () => chats(c).jumpToOldest(kServerId1, kChannelId1), 0, 49);
      expect(_texts(c).first, 'm0050', reason: 'the jump put pruned rows back');
    });

    test('a merge into an empty channel read before the prune lands without the pruned rows', () async {
      _db.fill(12);
      final c = box();
      await across(c, () => chats(c).mergeFromDb(kServerId1, kChannelId1), 0, 7);
      expect(_texts(c), ['m0008', 'm0009', 'm0010', 'm0011']);
    });

    test('a reader in a detached peek keeps it and its scroll down asks again', () async {
      _db.fill(12);
      final c = box(reader: () => 'p2');
      await peekJoined(c);
      peeks(c).trim(kServerId1, kChannelId1, 0, 2);
      expect(peeks(c).loadNewer(kServerId1, kChannelId1), isTrue, reason: 'precondition: the stretch is asked');
      _db.rows.removeRange(0, 4);
      prune(c, 0, 3);
      expect(peeks(c).hasOpen(kServerId1, kChannelId1), isFalse, reason: 'an ask judged joined before the prune stayed open');
      expect(c.read(channelPeekProvider)[_key]?.detached, isTrue);
      expect(peeks(c).loadNewer(kServerId1, kChannelId1), isTrue);
    });

    test('a partial prune keeps a reader far back where they are', () async {
      _db.fill(300);
      final c = box(reader: () => 'mid150');
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await chats(c).loadOlder(kServerId1, kChannelId1);
      expect(_texts(c).length, 300, reason: 'precondition: the reader paged back past the newest page');
      final seq = window(c).resetSeq;
      _db.rows.removeWhere((r) => r.messageId != 'mid3' && r.id < 8);
      prune(c, 0, 7, whole: false);
      await pumpEventQueue();
      expect(_texts(c).length, 293, reason: 'the reader was thrown to the newest rows');
      expect(_texts(c).take(2), ['m0003', 'm0008']);
      expect(window(c).resetSeq, seq, reason: 'the pane jumped to the bottom');
    });

    test('a prune under a window let go of its newest rows keeps the reader where they are', () async {
      _db.fill(300);
      final c = box(reader: () => 'mid150');
      await chats(c).loadHistory(kServerId1, kChannelId1, sync: false);
      await chats(c).loadOlder(kServerId1, kChannelId1);
      chats(c).trim(kServerId1, kChannelId1, 0, 250);
      expect(window(c).detached, isTrue, reason: 'precondition: the newest rows were let go');
      final seq = window(c).resetSeq;
      _db.rows.removeRange(0, 10);
      prune(c, 0, 9);
      await pumpEventQueue();
      expect(_texts(c).first, 'm0010');
      expect(_texts(c).last, 'm0249', reason: 'the reader was thrown to the newest rows');
      expect(window(c).resetSeq, seq, reason: 'the pane jumped to the bottom');
      expect(window(c).detached, isTrue);
    });
  });

  test('a channel no pane shows drops its rows and reads the database when next shown', () {
    final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
    ]));
    addTearDown(c.dispose);
    final chats = c.read(channelChatProvider.notifier);
    chats.receiveMessage(kServerId1, kChannelId1, 'peer0', 'old', _t0, 'mid0', '');
    chats.receiveMessage(kServerId1, kChannelId2, 'peer0', 'other', _t0, 'midx', '');
    c.read(eventStreamProvider.notifier).debugDispatch(_pruned(0, 0));
    expect(c.read(channelChatProvider)[_key], isNull, reason: 'a closed channel kept a pruned row');
    expect(c.read(channelChatProvider)['$kServerId1:$kChannelId2'], isNotNull, reason: 'another channel lost its rows');
  });
}
