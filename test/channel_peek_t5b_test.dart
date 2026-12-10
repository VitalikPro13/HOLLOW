// e15-t5b: live deletions and edits of peeked rows, pinned posts past the window asked
// by id, and jumps to rows not in memory.
import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';

class _Quiet implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _s = 'srv';
const _c = 'chan';
const _key = '$_s:$_c';
const _t0 = 1700000000000;

class _Node {
  final sent = <(int, bool, (int, String)?)>[];
  final pins = <(int, int)>[];
  bool windowed = true;
}

ProviderContainer _container(_Node node) {
  final c = ProviderContainer(overrides: [
    peekSendProvider.overrideWithValue((sid, cid, request, newer, from) async => node.sent.add((request, newer, from))),
    pinsSendProvider.overrideWithValue((sid, cid, request, page) async => node.pins.add((request, page))),
    peekCloseProvider.overrideWithValue((sid, cid) async {}),
    peekWindowedProvider.overrideWithValue(() => node.windowed),
  ]);
  addTearDown(c.dispose);
  return c;
}

network_api.PeekRowFfi _row(int i, {String text = 'old', int? editedAt}) => network_api.PeekRowFfi(
      senderId: 'peer',
      text: '$text $i',
      timestamp: _t0 + i * 1000,
      messageId: 'p$i',
      editedAt: editedAt,
      reactions: const [],
    );

network_api.NetworkEvent_ChannelOlderPage _page(int request, List<network_api.PeekRowFfi> rows) =>
    network_api.NetworkEvent.channelOlderPage(
      serverId: _s,
      channelId: _c,
      request: request,
      newer: false,
      rows: rows,
      nextTs: rows.isEmpty ? null : rows.first.timestamp,
      nextMid: rows.isEmpty ? null : rows.first.messageId,
      end: network_api.PeekEndFfi.more,
      retryMs: 0,
    ) as network_api.NetworkEvent_ChannelOlderPage;

network_api.NetworkEvent_ChannelPinnedPage _pins(int request, List<network_api.PeekRowFfi> rows,
        {List<String> missing = const [], network_api.PeekEndFfi end = network_api.PeekEndFfi.done}) =>
    network_api.NetworkEvent.channelPinnedPage(
      serverId: _s,
      channelId: _c,
      request: request,
      rows: rows,
      missing: missing,
      end: end,
      retryMs: 0,
    ) as network_api.NetworkEvent_ChannelPinnedPage;

ChannelPeekNotifier _peek(ProviderContainer c) => c.read(channelPeekProvider.notifier);
ChannelPeek? _state(ProviderContainer c) => c.read(channelPeekProvider)[_key];

void main() {
  setUpAll(() => RustLib.initMock(api: _Quiet()));

  test('a peeked change removes or patches the row in the peek caches and never the saved list', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    final saved = ChannelChatMessage(senderId: 'peer', text: 'kept', isMe: false, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + 99000), messageId: 'p1');
    c.read(channelChatProvider.notifier).state = {_key: [saved]};
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.$1, [_row(2), _row(3)]));
    _peek(c).applyChange(_s, _c, 'p2', deletedAt: _t0 + 50000);
    _peek(c).applyChange(_s, _c, 'p3', newText: 'fixed', editedAt: _t0 + 60000);
    _peek(c).applyChange(_s, _c, 'p1', deletedAt: _t0 + 50000);
    expect(_state(c)!.rows.map((m) => (m.messageId, m.text)), [('p3', 'fixed')]);
    expect(_state(c)!.rows.single.editedAt, DateTime.fromMillisecondsSinceEpoch(_t0 + 60000));
    expect(c.read(channelChatProvider)[_key]!.single.text, 'kept', reason: 'a peeked change touched a saved row sharing its id');
  });

  test('a peeked change that overtakes its page still applies to it', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    // The node judged the page, then the delete; Dart hears the delete first.
    _peek(c).applyChange(_s, _c, 'p2', deletedAt: _t0 + 50000);
    _peek(c).onPage(_page(node.sent.last.$1, [_row(2), _row(3)]));
    expect(_state(c)!.rows.map((m) => m.messageId), ['p3'], reason: 'a deleted row came back with a page judged before the delete');
  });

  test('a re-landed pin shows the newer verified edit', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadPinned(_s, _c);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(2)]));
    expect(_peek(c).loadPinned(_s, _c), isTrue, reason: 'opening the pins again did not ask again');
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(2, text: 'edited', editedAt: _t0 + 70000)]));
    expect(_state(c)!.pinned['p2']!.text, 'edited 2', reason: 'a held pin kept an older version than the page');
    _peek(c).loadPinned(_s, _c);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(2)]));
    expect(_state(c)!.pinned['p2']!.text, 'edited 2', reason: 'a stale copy rolled back a verified edit');
  });

  test('pins are asked only on a windowed device, one ask at a time, and the next 32 follow a full first page', () {
    final node = _Node()..windowed = false;
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    expect(_peek(c).loadPinned(_s, _c), isFalse, reason: 'a device keeping everything asked for pins');
    node.windowed = true;
    expect(_peek(c).loadPinned(_s, _c), isTrue);
    expect(_peek(c).loadPinned(_s, _c), isFalse, reason: 'a second pins ask went out while one was open');
    final first = node.pins.single;
    expect(first.$2, 0);
    _peek(c).onPinnedPage(_pins(first.$1, [for (var i = 0; i < 30; i++) _row(i)], missing: ['m1', 'm2']));
    expect(node.pins.length, 2, reason: 'a full first page did not ask the next 32');
    expect(node.pins.last.$2, 1);
    expect(_state(c)!.pinned.length, 30);
    expect(_state(c)!.pinsMissing, {'m1', 'm2'});
  });

  test('the pins cache is bounded and goes with every drop', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadPinned(_s, _c);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [for (var i = 0; i < 80; i++) _row(i)], end: network_api.PeekEndFfi.more));
    expect(_state(c)!.pinned.length, ChannelPeekNotifier.pinsRows, reason: 'the pins cache grew past its cap');
    _peek(c).drop(_s, _c);
    expect(_state(c), isNull);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(1)]));
    expect(_state(c), isNull, reason: 'a pins page landed after its channel was dropped');
  });

  test('jumping to a peeked pin opens the island at it and forgets the scroll ask in flight', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    final inFlight = node.sent.last.$1;
    _peek(c).loadPinned(_s, _c);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(7)]));
    expect(_peek(c).jumpToPeeked(_s, _c, 'p7'), isTrue);
    expect(_state(c)!.rows.map((m) => m.messageId), ['p7']);
    expect(_state(c)!.detached, isTrue, reason: 'the island would sit against the saved rows');
    _peek(c).onPage(_page(inFlight, [_row(1)]));
    expect(_state(c)!.rows.map((m) => m.messageId), ['p7'], reason: 'a scroll page in flight landed in the island');
    expect(_peek(c).loadOlder(_s, _c), isTrue);
    expect(node.sent.last.$3, (_t0 + 7000, 'p7'), reason: 'the island does not peek below the pin');
    expect(_peek(c).jumpToPeeked(_s, _c, 'unknown'), isFalse);
  });

  test('a peeked change reaches the pins cache too', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadPinned(_s, _c);
    _peek(c).onPinnedPage(_pins(node.pins.last.$1, [_row(4), _row(5)]));
    _peek(c).applyChange(_s, _c, 'p4', deletedAt: _t0);
    _peek(c).applyChange(_s, _c, 'p5', newText: 'new', editedAt: _t0 + 1);
    expect(_state(c)!.pinned.keys, ['p5']);
    expect(_state(c)!.pinned['p5']!.text, 'new');
  });
}
