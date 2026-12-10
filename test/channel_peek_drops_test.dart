// e15-t5: every path that must forget peeked rows does: a clear of the server's
// messages (one server and all), a history window change, lost access to the
// channel, a removed channel or a deleted server; and a peek page routes only to
// the peek cache. The jump to the newest rows and the last pane closing drop too.
import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

class _Api implements RustLibApi {
  @override
  Future<storage_api.ClearedMessages> crateApiStorageClearServerMessages({String? serverId}) async =>
      storage_api.ClearedMessages(messages: BigInt.zero, bytesFreed: BigInt.zero);

  @override
  Future<storage_api.HistoryWindowChange> crateApiStorageSetHistoryWindow({int? days}) async =>
      const storage_api.HistoryWindowChange(narrowed: true, widened: false);

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _t0 = 1700000000000;
const _a = kServerId1;
const _b = kServerId2;

final _sent = <int>[];

/// What Rust says each server's channels are (`me_can_see`), per test.
final _channels = <String, Map<String, ChannelInfo>>{};

ProviderContainer _container(List<String> closed) {
  _sent.clear();
  final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
    peekSendProvider.overrideWithValue((sid, cid, request, newer, from) async => _sent.add(request)),
    peekCloseProvider.overrideWithValue((sid, cid) async => closed.add('$sid:$cid')),
    peekWindowedProvider.overrideWithValue(() => true),
    peekChannelsProvider.overrideWithValue((sid) async => _channels[sid] ?? const {}),
  ]));
  addTearDown(c.dispose);
  return c;
}

network_api.NetworkEvent_ChannelOlderPage _page(String sid, String cid, int request) =>
    network_api.NetworkEvent.channelOlderPage(
      serverId: sid,
      channelId: cid,
      request: request,
      newer: false,
      rows: [
        network_api.PeekRowFfi(senderId: 'peer', text: 'old', timestamp: _t0, messageId: 'p-$sid-$cid', reactions: const []),
      ],
      nextTs: null,
      nextMid: null,
      end: network_api.PeekEndFfi.more,
      retryMs: 0,
    ) as network_api.NetworkEvent_ChannelOlderPage;

/// Opens a pane on [sid]/[cid] and lands one peeked row there, through [land]
/// (the notifier itself, or the event stream).
void _peeked(ProviderContainer c, String sid, String cid, {void Function(network_api.NetworkEvent)? land}) {
  final peek = c.read(channelPeekProvider.notifier);
  peek.paneOpened(sid, cid);
  expect(peek.loadOlder(sid, cid), isTrue);
  final page = _page(sid, cid, _sent.last);
  (land ?? (e) => peek.onPage(e as network_api.NetworkEvent_ChannelOlderPage))(page);
  expect(c.read(channelPeekProvider)['$sid:$cid']?.rows.length, 1, reason: 'the peek did not land');
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(_channels.clear);

  test("clearing one server's messages drops its peeks and keeps the others", () async {
    final closed = <String>[];
    final c = _container(closed);
    _peeked(c, _a, 'c1');
    _peeked(c, _b, 'c2');
    await c.read(storageActionsProvider).clearServerMessages(serverId: _a);
    expect(c.read(channelPeekProvider)['$_a:c1'], isNull, reason: 'a cleared server kept peeked rows');
    expect(c.read(channelPeekProvider)['$_b:c2'], isNotNull, reason: 'another server lost its peek');
    expect(closed, ['$_a:c1'], reason: 'the node was not told');
  });

  test('clearing every server drops every peek', () async {
    final closed = <String>[];
    final c = _container(closed);
    _peeked(c, _a, 'c1');
    _peeked(c, _b, 'c2');
    c.read(serverListProvider.notifier).state = testServers;
    await c.read(storageActionsProvider).clearServerMessages();
    expect(c.read(channelPeekProvider), isEmpty, reason: 'a clear of all kept peeked rows');
    expect(closed.toSet(), {'$_a:c1', '$_b:c2'});
  });

  test('a history window change drops every peek', () async {
    final closed = <String>[];
    final c = _container(closed);
    _peeked(c, _a, 'c1');
    _peeked(c, _b, 'c2');
    await c.read(historyWindowProvider.notifier).set(30);
    expect(c.read(channelPeekProvider), isEmpty, reason: 'a window change kept peeked rows');
    expect(closed.toSet(), {'$_a:c1', '$_b:c2'});
  });

  test('losing sight of a channel drops its peek, and only its', () {
    final closed = <String>[];
    final c = _container(closed);
    c.read(selectedServerProvider.notifier).state = _a;
    _peeked(c, _a, 'c1');
    _peeked(c, _a, 'c2');
    _peeked(c, _b, 'c1');
    c.read(channelListProvider.notifier).state = {
      'c1': const ChannelInfo(channelId: 'c1', name: 'one', meCanSee: false),
      'c2': const ChannelInfo(channelId: 'c2', name: 'two'),
    };
    expect(c.read(channelPeekProvider)['$_a:c1'], isNull, reason: 'a channel we may no longer see kept peeked rows');
    expect(c.read(channelPeekProvider)['$_a:c2'], isNotNull, reason: 'a visible channel lost its peek');
    expect(c.read(channelPeekProvider)['$_b:c1'], isNotNull, reason: 'the same channel id on another server lost its peek');
    expect(closed, ['$_a:c1']);
  });

  test('a peek page routes to the peek cache, and removals drop it', () {
    final closed = <String>[];
    final c = _container(closed);
    final events = c.read(eventStreamProvider.notifier);
    _peeked(c, _a, 'c1', land: events.debugDispatch);
    _peeked(c, _a, 'c2', land: events.debugDispatch);
    _peeked(c, _b, 'c1', land: events.debugDispatch);
    expect(c.read(channelChatProvider)['$_a:c1'] ?? const [], isEmpty, reason: 'a peeked row reached the saved rows');

    events.debugDispatch(const network_api.NetworkEvent.channelRemoved(serverId: _a, channelId: 'c1'));
    expect(c.read(channelPeekProvider)['$_a:c1'], isNull, reason: 'a removed channel kept peeked rows');
    expect(c.read(channelPeekProvider)['$_a:c2'], isNotNull);

    events.debugDispatch(const network_api.NetworkEvent.serverDeleted(serverId: _b));
    expect(c.read(channelPeekProvider)['$_b:c1'], isNull, reason: 'a deleted server kept peeked rows');
    expect(c.read(channelPeekProvider)['$_a:c2'], isNotNull);
    expect(closed, ['$_a:c1', '$_b:c1']);
  });
  test('jumping to the newest rows drops the peek, and the last pane closing too', () async {
    final closed = <String>[];
    final c = _container(closed);
    final chats = c.read(channelChatProvider.notifier);
    chats.paneOpened(_a, 'c1');
    expect(c.read(channelPeekProvider.notifier).loadOlder(_a, 'c1'), isTrue, reason: 'opening the pane did not open the peek');
    c.read(channelPeekProvider.notifier).onPage(_page(_a, 'c1', _sent.last));
    expect(c.read(channelPeekProvider)['$_a:c1']?.rows.length, 1);
    unawaited(chats.resetToNewest(_a, 'c1').catchError((_) {}));
    expect(c.read(channelPeekProvider)['$_a:c1'], isNull, reason: 'the jump to the newest kept peeked rows');
    expect(closed, ['$_a:c1']);

    chats.paneOpened(_a, 'c2');
    expect(c.read(channelPeekProvider.notifier).loadOlder(_a, 'c2'), isTrue);
    c.read(channelPeekProvider.notifier).onPage(_page(_a, 'c2', _sent.last));
    expect(c.read(channelPeekProvider)['$_a:c2']?.rows.length, 1);
    chats.paneClosed(_a, 'c2');
    await Future<void>.delayed(Duration.zero);
    expect(c.read(channelPeekProvider)['$_a:c2'], isNull, reason: 'the last pane closed and the peek stayed');
    expect(c.read(channelPeekProvider.notifier).loadOlder(_a, 'c2'), isFalse, reason: 'a closed pane may still peek');
  });

  test('a server update drops the peek of a channel lost on any server, not only the selected one', () async {
    final closed = <String>[];
    final c = _container(closed);
    c.read(selectedServerProvider.notifier).state = _a;
    final events = c.read(eventStreamProvider.notifier);
    _peeked(c, _b, 'c1');
    _peeked(c, _b, 'c2');
    _peeked(c, _a, 'c1');
    _channels[_b] = {
      'c1': const ChannelInfo(channelId: 'c1', name: 'one', meCanSee: false),
      'c2': const ChannelInfo(channelId: 'c2', name: 'two'),
    };
    _channels[_a] = {'c1': const ChannelInfo(channelId: 'c1', name: 'one', meCanSee: false)};
    events.debugDispatch(const network_api.NetworkEvent.serverUpdated(serverId: _b));
    await Future<void>.delayed(Duration.zero);
    expect(c.read(channelPeekProvider)['$_b:c1'], isNull, reason: 'a channel lost on an unselected server kept peeked rows');
    expect(c.read(channelPeekProvider)['$_b:c2'], isNotNull, reason: 'a visible channel lost its peek');
    expect(c.read(channelPeekProvider)['$_a:c1'], isNotNull, reason: 'another server was judged by this update');
    expect(closed, ['$_b:c1']);
  });

  test('a peeked change routes to the peek cache only, never the saved rows (T5b)', () {
    final c = _container(<String>[]);
    final events = c.read(eventStreamProvider.notifier);
    _peeked(c, _a, 'c1', land: events.debugDispatch);
    final id = c.read(channelPeekProvider)['$_a:c1']!.rows.single.messageId!;
    final saved = ChannelChatMessage(senderId: 'peer', text: 'kept', isMe: false, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0), messageId: id);
    c.read(channelChatProvider.notifier).state = {'$_a:c1': [saved]};
    events.debugDispatch(network_api.NetworkEvent.channelPeekedChanged(serverId: _a, channelId: 'c1', messageId: id, deletedAt: _t0 + 1));
    expect(c.read(channelPeekProvider)['$_a:c1']!.rows, isEmpty, reason: 'the peeked change never reached the peek cache');
    expect(c.read(channelChatProvider)['$_a:c1']!.single.hiddenAt, isNull, reason: 'a peeked change reached a saved row sharing its id');
  });
}
