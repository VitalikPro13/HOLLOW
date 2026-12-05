// e15-t8b: rows a history prune deleted (this device's window or a server's
// retention) leave an open channel at once, on desktop and phone, without a restart;
// a channel no pane shows reads the database again; a span the prune left rows in is
// re-read.
import 'dart:async';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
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
          {required String serverId, required String channelId, required int limit}) async =>
      rows.sublist(max(0, rows.length - limit));

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesBefore(
      {required String serverId,
      required String channelId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    final end = _at(beforeMid);
    return end < 0 ? const [] : rows.sublist(max(0, end - limit), end);
  }

  @override
  Future<List<storage_api.StoredChannelMessage>> crateApiStorageLoadChannelMessagesAfter(
      {required String serverId,
      required String channelId,
      required int afterTs,
      String? afterMid,
      required int limit}) async {
    final start = _at(afterMid) + 1;
    return rows.sublist(start, min(rows.length, start + limit));
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata({required String fileId}) async => null;

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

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
