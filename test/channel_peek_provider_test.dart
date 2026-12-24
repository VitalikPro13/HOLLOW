// e15-t5: the peek cache (channelPeekProvider): one ask open per channel, pages only
// for the ask that is open and inside the stretch it asked, dropped with the pane, a
// clear or a window change, and bounded per channel and in all.
import 'dart:async';

// fake_async ships with flutter_test (a transitive dependency).
// ignore: depend_on_referenced_packages
import 'package:fake_async/fake_async.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_peek_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/chat/channel_peek_section.dart';

class _Quiet implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _s = 'srv';
const _c = 'chan';
const _key = '$_s:$_c';
const _t0 = 1700000000000;

class _Sent {
  final int request;
  final bool newer;
  final (int, String)? from;
  _Sent(this.request, this.newer, this.from);
}

class _Node {
  final sent = <_Sent>[];
  final closed = <String>[];
  bool windowed = true;
}

ProviderContainer _container(_Node node) {
  final c = ProviderContainer(overrides: [
    peekSendProvider.overrideWithValue((sid, cid, request, newer, from) async {
      node.sent.add(_Sent(request, newer, from));
    }),
    peekCloseProvider.overrideWithValue((sid, cid) async => node.closed.add('$sid:$cid')),
    peekWindowedProvider.overrideWithValue(() => node.windowed),
  ]);
  addTearDown(c.dispose);
  return c;
}

network_api.PeekRowFfi _row(int i, {String sender = 'peer'}) => network_api.PeekRowFfi(
      senderId: sender,
      text: 'old $i',
      timestamp: _t0 + i * 1000,
      messageId: 'p$i',
      reactions: const [],
    );

network_api.NetworkEvent_ChannelOlderPage _page(int request, List<network_api.PeekRowFfi> rows,
        {bool newer = false, network_api.PeekEndFfi end = network_api.PeekEndFfi.more, int retryMs = 0, String sid = _s, String cid = _c}) =>
    network_api.NetworkEvent.channelOlderPage(
      serverId: sid,
      channelId: cid,
      request: request,
      newer: newer,
      rows: rows,
      nextTs: rows.isEmpty ? null : (newer ? rows.last.timestamp : rows.first.timestamp),
      nextMid: rows.isEmpty ? null : (newer ? rows.last.messageId : rows.first.messageId),
      end: end,
      retryMs: retryMs,
    ) as network_api.NetworkEvent_ChannelOlderPage;

List<network_api.PeekRowFfi> _rows(int from, int to) => [for (var i = from; i < to; i++) _row(i)];

ChannelPeekNotifier _peek(ProviderContainer c) => c.read(channelPeekProvider.notifier);
ChannelPeek? _state(ProviderContainer c) => c.read(channelPeekProvider)[_key];

void _saved(ProviderContainer c, List<int> at) {
  c.read(channelChatProvider.notifier).state = {
    _key: [
      for (final i in at)
        ChannelChatMessage(senderId: 'peer', text: 'kept $i', isMe: false, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + i * 1000), messageId: 'k$i'),
    ],
  };
}

void main() {
  setUpAll(() => RustLib.initMock(api: _Quiet()));

  test('peek rows dedup by message id and a saved row wins', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _saved(c, [1000, 1001]);
    expect(_peek(c).loadOlder(_s, _c), isTrue);
    const dup = network_api.PeekRowFfi(senderId: 'peer', text: 'x', timestamp: _t0 + 10, messageId: 'k1000', reactions: []);
    _peek(c).onPage(_page(node.sent.last.request, [..._rows(0, 5), dup, _row(3)]));
    final ids = _state(c)!.rows.map((m) => m.messageId).toList();
    expect(ids, ['p0', 'p1', 'p2', 'p3', 'p4'], reason: 'a saved row or a twin came twice');
    // Render: a row saved later is shown once, the saved one.
    final shown = peekDisplayRows(_state(c)!.rows, blocked: const {}, identityOf: (s) => s, savedIds: {'p2'});
    expect(shown.map((m) => m.messageId), ['p0', 'p1', 'p3', 'p4']);
  });

  test('a page for an old request or a closed pane is ignored', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    final request = node.sent.last.request;
    _peek(c).onPage(_page(request + 1, _rows(0, 3)));
    expect(_state(c)!.rows, isEmpty, reason: 'a page for another request landed');
    _peek(c).onPage(_page(request, _rows(0, 3), newer: true));
    expect(_state(c)!.rows, isEmpty, reason: 'a page of the other direction landed');
    _peek(c).paneClosed(_s, _c);
    _peek(c).onPage(_page(request, _rows(0, 3)));
    expect(_state(c), isNull, reason: 'a page landed after the pane closed');
    expect(node.closed, [_key], reason: 'the node was not told the pane closed');
  });

  for (final sent in [false, true]) {
    test('a card of a file ${sent ? 'on its way' : 'not sent'} is not where the saved rows begin', () {
      final node = _Node();
      final c = _container(node);
      _peek(c).paneOpened(_s, _c);
      _saved(c, [500]);
      _peek(c).loadOlder(_s, _c);
      _peek(c).onPage(_page(node.sent.last.request, _rows(100, 200)));
      _peek(c).trim(_s, _c, 0, 50);
      // Its time lies inside the stretch asked next.
      final at = DateTime.fromMillisecondsSinceEpoch(_t0 + 160 * 1000);
      if (!sent) {
        c.read(unsentFilesProvider.notifier).state = {
          'card': UnsentFile(messageId: 'card', serverId: _s, channelId: _c, path: '/a', name: 'a', sizeBytes: 1, atMs: at.millisecondsSinceEpoch),
        };
      }
      final chats = c.read(channelChatProvider.notifier);
      chats.state = {
        _key: [
          ChannelChatMessage(
              senderId: 'me',
              text: '',
              isMe: true,
              messageId: 'card',
              timestamp: at,
              fileAttachment: const FileAttachment(
                  fileId: 'card', fileName: 'a', fileExt: '', mimeType: '', sizeBytes: 1, isImage: false, totalChunks: 0)),
          ...c.read(channelChatProvider)[_key]!,
        ],
      };
      _peek(c).loadNewer(_s, _c);
      _peek(c).onPage(_page(node.sent.last.request, _rows(150, 200), newer: true));
      expect(_state(c)!.rows, hasLength(100));
    });
  }

  test('a page outside the asked gap is ignored', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _saved(c, [500]);
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, _rows(100, 200)));
    expect(_state(c)!.rows.length, 100);
    // Older: a row at or above the cursor sent.
    _peek(c).loadOlder(_s, _c);
    expect(node.sent.last.from, (_t0 + 100 * 1000, 'p100'));
    _peek(c).onPage(_page(node.sent.last.request, [..._rows(90, 100), _row(150)]));
    expect(_state(c)!.rows.length, 100, reason: 'an Older page reaching above its cursor landed');
    // Newer: rows at or below N, or at or above what is saved.
    _peek(c).trim(_s, _c, 0, 50);
    expect(_state(c)!.detached, isTrue);
    _peek(c).loadNewer(_s, _c);
    expect(node.sent.last.newer, isTrue);
    _peek(c).onPage(_page(node.sent.last.request, _rows(149, 160), newer: true));
    expect(_state(c)!.rows.length, 50, reason: 'a Newer page reaching N landed');
    _peek(c).loadNewer(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, [..._rows(150, 160), _row(500)], newer: true));
    expect(_state(c)!.rows.length, 50, reason: 'a Newer page reaching the saved rows landed');
    _peek(c).loadNewer(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, _rows(150, 160), newer: true));
    expect(_state(c)!.rows.length, 60);
  });

  test('a page judged before a clear and delivered after is ignored', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    final request = node.sent.last.request;
    _peek(c).dropServer(_s);
    _peek(c).onPage(_page(request, _rows(0, 3)));
    expect(_state(c), isNull);
  });

  test('the pager sends no second peek while one is open', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    expect(_peek(c).loadOlder(_s, _c), isTrue);
    expect(_peek(c).loadOlder(_s, _c), isFalse);
    expect(node.sent.length, 1);
    _peek(c).onPage(_page(node.sent.last.request, const [], end: network_api.PeekEndFfi.unavailable));
    expect(_state(c)!.older, PeekStatus.unavailable);
    expect(_peek(c).loadOlder(_s, _c), isFalse, reason: 'a peek went out while unavailable');
    expect(_peek(c).loadOlder(_s, _c, again: true), isFalse, reason: 'try again reached past unavailable');
  });

  test('no ask goes out while the other direction has one open', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, _rows(100, 200)));
    _peek(c).trim(_s, _c, 0, 50);
    expect(_peek(c).loadOlder(_s, _c), isTrue);
    expect(_peek(c).loadNewer(_s, _c), isFalse, reason: 'two asks of one channel were open at once');
    expect(node.sent.length, 2);
  });

  test('a trim of the oldest saved rows hides the peeked rows', () {
    ChannelChatMessage m(String id, int at) =>
        ChannelChatMessage(senderId: 'p', text: id, isMe: false, messageId: id, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + at));
    final peek = ChannelPeek(rows: [m('p1', 1), m('p2', 2)]);
    final saved = [m('k1', 3)];
    List<String?> ids(bool top) => composePeek(peek, savedDisplay: saved, savedRaw: saved, savedAtTop: top, blocked: const {}, identityOf: (s) => s)
        .map((x) => x.messageId)
        .toList();
    expect(ids(true), ['p1', 'p2', 'k1']);
    expect(ids(false), ['k1'], reason: 'peeked rows showed above saved rows that do not reach the oldest one kept');
  });

  test('a late copy saved below the window mark sits among the peeked rows in order', () {
    ChannelChatMessage m(String id, int at) =>
        ChannelChatMessage(senderId: 'p', text: id, isMe: false, messageId: id, timestamp: DateTime.fromMillisecondsSinceEpoch(_t0 + at));
    final peek = ChannelPeek(rows: [m('p1', 10), m('p3', 30), m('p4', 40)]);
    final saved = [m('late2', 20), m('k9', 90)];
    final ids = composePeek(peek, savedDisplay: saved, savedRaw: saved, savedAtTop: true, blocked: const {}, identityOf: (s) => s)
        .map((x) => x.messageId)
        .toList();
    expect(ids, ['p1', 'late2', 'p3', 'p4', 'k9'], reason: 'peeked rows newer than a late copy were shown above it');
  });

  test('the safety timer outlasts the nodes hand-on chain', () {
    fakeAsync((async) {
      final node = _Node();
      final c = _container(node);
      _peek(c).paneOpened(_s, _c);
      _peek(c).loadOlder(_s, _c);
      final request = node.sent.last.request;
      async.elapse(const Duration(seconds: 85));
      expect(_peek(c).hasOpen(_s, _c), isTrue, reason: 'the belt gave up before the node could');
      _peek(c).onPage(_page(request, _rows(0, 3), end: network_api.PeekEndFfi.nobody));
      expect(_state(c)!.older, PeekStatus.nobody, reason: 'a late verdict was lost');
      expect(_peek(c).loadOlder(_s, _c), isFalse);
      expect(_peek(c).loadOlder(_s, _c, again: true), isTrue);
      async.elapse(const Duration(seconds: 91));
      expect(_peek(c).hasOpen(_s, _c), isFalse);
      expect(_state(c)!.older, PeekStatus.idle);
    });
  });

  test('a busy answer retries once after its delay', () {
    fakeAsync((async) {
      final node = _Node();
      final c = _container(node);
      _peek(c).paneOpened(_s, _c);
      _peek(c).loadOlder(_s, _c);
      _peek(c).onPage(_page(node.sent.last.request, const [], end: network_api.PeekEndFfi.busy, retryMs: 1500));
      expect(_state(c)!.older, PeekStatus.idle);
      final nudge = _state(c)!.nudge;
      async.elapse(const Duration(milliseconds: 1400));
      expect(_state(c)!.nudge, nudge, reason: 'the retry came before its delay');
      async.elapse(const Duration(milliseconds: 200));
      expect(_state(c)!.nudge, nudge + 1);
      async.elapse(const Duration(seconds: 10));
      expect(_state(c)!.nudge, nudge + 1, reason: 'one Busy retried twice');
    });
  });

  test('unavailable waits for a window change, a closed hole or a reopen', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, const [], end: network_api.PeekEndFfi.unavailable));
    expect(_peek(c).loadOlder(_s, _c), isFalse);
    _peek(c).rearm(_s, _c);
    expect(_peek(c).loadOlder(_s, _c), isTrue);
  });

  test('a fling never grows the cache past its hard cap', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    var top = 100000;
    while (_peek(c).loadOlder(_s, _c)) {
      _peek(c).onPage(_page(node.sent.last.request, _rows(top - 200, top)));
      top -= 200;
    }
    expect(_state(c)!.rows.length, lessThanOrEqualTo(ChannelPeekNotifier.hardRows));
    expect(_state(c)!.rows.length + ChannelPeekNotifier.pageRows, greaterThan(ChannelPeekNotifier.hardRows));
  });

  test('a full total drops the least recently used other cache', () {
    final node = _Node();
    final c = _container(node);
    final keys = ['a', 'b', 'c'];
    for (final k in keys) {
      _peek(c).paneOpened(_s, k);
      for (var p = 0; p < 9; p++) {
        if (!_peek(c).loadOlder(_s, k)) break;
        final base = 100000 - p * 200;
        _peek(c).onPage(_page(node.sent.last.request, _rows(base - 200, base), cid: k));
      }
    }
    final total = c.read(channelPeekProvider).values.fold<int>(0, (s, p) => s + p.rows.length);
    expect(total, lessThanOrEqualTo(ChannelPeekNotifier.allRows));
    expect(c.read(channelPeekProvider).containsKey('$_s:a'), isFalse, reason: 'the least recently used cache stayed');
    expect(c.read(channelPeekProvider).containsKey('$_s:c'), isTrue, reason: 'the open channel lost its cache');
  });

  test('trimming the newest peeked rows opens the gap, the oldest re-arms scrolling up', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, _rows(0, 100), end: network_api.PeekEndFfi.start));
    expect(_state(c)!.older, PeekStatus.start);
    _peek(c).trim(_s, _c, 10, 100);
    expect(_state(c)!.older, PeekStatus.idle, reason: 'letting the oldest go did not re-arm scrolling up');
    expect(_state(c)!.detached, isFalse);
    _peek(c).loadOlder(_s, _c);
    expect(node.sent.last.from, (_t0 + 10 * 1000, 'p10'));
    _peek(c).onPage(_page(node.sent.last.request, _rows(0, 10), end: network_api.PeekEndFfi.start));
    _peek(c).trim(_s, _c, 0, 60);
    expect(_state(c)!.detached, isTrue, reason: 'letting the newest go did not open the gap');
    _peek(c).loadNewer(_s, _c);
    expect(node.sent.last.from, (_t0 + 59 * 1000, 'p59'));
    _peek(c).onPage(_page(node.sent.last.request, _rows(60, 100), newer: true, end: network_api.PeekEndFfi.joined));
    expect(_state(c)!.detached, isFalse, reason: 'the gap did not join');
    expect(_state(c)!.rows.map((m) => m.messageId).toSet().length, 100);
  });

  test('a re-fetched row never replaces a row in the cache', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    _peek(c).onPage(_page(node.sent.last.request, _rows(50, 100)));
    _peek(c).trim(_s, _c, 0, 30);
    _peek(c).loadNewer(_s, _c);
    const changed = network_api.PeekRowFfi(senderId: 'peer', text: 'edited later', timestamp: _t0 + 75 * 1000, messageId: 'p75', reactions: []);
    _peek(c).onPage(_page(node.sent.last.request, [changed, ..._rows(80, 90)], newer: true));
    expect(_state(c)!.rows.firstWhere((m) => m.messageId == 'p75').text, 'old 75', reason: 'a later copy replaced a cached row');
    expect(_state(c)!.rows.length, 30, reason: 'an overlapping page landed');
  });

  test('an all device never sends a peek', () {
    final node = _Node()..windowed = false;
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    expect(_peek(c).loadOlder(_s, _c), isFalse);
    expect(node.sent, isEmpty);
  });

  test('blocked senders peeked rows are hidden', () {
    final rows = [
      ChannelChatMessage(senderId: 'dev-of-blocked', text: 'x', isMe: false, messageId: 'a'),
      ChannelChatMessage(senderId: 'friend', text: 'y', isMe: false, messageId: 'b'),
    ];
    final shown = peekDisplayRows(rows, blocked: {'blocked'}, identityOf: (s) => s == 'dev-of-blocked' ? 'blocked' : s, savedIds: const {});
    expect(shown.map((m) => m.messageId), ['b']);
  });

  test('peeked rows carry no file the app could fetch', () {
    final node = _Node();
    final c = _container(node);
    _peek(c).paneOpened(_s, _c);
    _peek(c).loadOlder(_s, _c);
    final withFile = network_api.PeekRowFfi(
      senderId: 'peer', text: 'a file', timestamp: _t0, messageId: 'f1', reactions: const [],
      file: network_api.PeekFileFfi(named: true, name: 'notes.txt', ext: 'txt', mime: 'text/plain', size: BigInt.from(17), isImage: false),
    );
    _peek(c).onPage(_page(node.sent.last.request, [withFile]));
    expect(_state(c)!.rows.single.fileAttachment, isNull, reason: 'a peeked row names a file the app could pull');
    expect(_state(c)!.files['f1']?.name, 'notes.txt');
  });
}
