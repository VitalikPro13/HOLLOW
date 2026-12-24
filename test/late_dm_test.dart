// A post that arrives long after it was written (a large file our node took hours
// for, a text queued on a device that was offline) into a conversation held open:
// it stands where scrolling up finds it, with its card, and is still news.
import 'dart:async';
import 'dart:math';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/member_panel_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_marker_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _peer = kFriendPeerId1;
const _t0 = 1700000000000;

/// One conversation as this device stores it, oldest first, in the DM and in the
/// channel alike.
class _Db implements RustLibApi {
  final rows = <storage_api.StoredMessage>[];

  /// Files whose card is stored.
  final cards = <String>{};
  int? evictedAt;
  String? seen;

  /// While set, a page read answers only after it, with the rows as they were.
  Completer<void>? gate;

  /// The same for the newest page.
  Completer<void>? newestGate;

  storage_api.StoredMessage row(num at, String mid,
          {String? file, bool mine = false, String? text}) =>
      storage_api.StoredMessage(
        id: 1,
        peerId: _peer,
        text: text ?? 'words of $mid',
        isMine: mine,
        timestamp: _t0 + (at * 1000).round(),
        messageId: mid,
        fileId: file,
      );

  void fill(int from, int to) {
    for (var i = from; i < to; i++) {
      put(row(i, 'm$i'));
    }
  }

  void put(storage_api.StoredMessage r) {
    final at = rows.indexWhere((o) => o.timestamp > r.timestamp);
    rows.insert(at < 0 ? rows.length : at, r);
  }

  List<storage_api.StoredMessage> _before(int beforeTs, String? mid, int limit) {
    final at = rows.indexWhere((r) => r.messageId == mid);
    final end =
        at >= 0 ? at : rows.where((r) => r.timestamp <= beforeTs).length;
    return rows.sublist(max(0, end - limit), end);
  }

  static storage_api.StoredChannelMessage _inChannel(
          storage_api.StoredMessage r) =>
      storage_api.StoredChannelMessage(
        id: r.id,
        serverId: kServerId1,
        channelId: kChannelId1,
        senderId: _peer,
        text: r.text,
        isMine: r.isMine,
        timestamp: r.timestamp,
        messageId: r.messageId,
        fileId: r.fileId,
      );

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
      {required String peerId, required int limit}) async {
    final page = rows.sublist(max(0, rows.length - limit));
    if (newestGate != null) await newestGate!.future;
    return page;
  }

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
      {required String peerId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    final page = _before(beforeTs, beforeMid, limit);
    if (gate != null) await gate!.future;
    return page;
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          [
            for (final r in rows.sublist(max(0, rows.length - limit)))
              _inChannel(r)
          ];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
          {required String serverId,
          required String channelId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async {
    final page = _before(beforeTs, beforeMid, limit);
    if (gate != null) await gate!.future;
    return [for (final r in page) _inChannel(r)];
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesAfter(
          {required String serverId,
          required String channelId,
          required int afterTs,
          String? afterMid,
          required int limit}) async {
    final at = rows.indexWhere((r) => r.messageId == afterMid);
    final from = at >= 0 ? at + 1 : rows.indexWhere((r) => r.timestamp > afterTs);
    return from < 0
        ? const []
        : [for (final r in rows.skip(from).take(limit)) _inChannel(r)];
  }

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
      {required String fileId}) async {
    if (!cards.contains(fileId)) return null;
    final row = rows.where((r) => r.fileId == fileId).firstOrNull;
    return storage_api.StoredFileInfo(
      fileId: fileId,
      messageId: row?.messageId,
      fileName: 'takes.zip',
      fileExt: 'zip',
      mimeType: 'application/zip',
      sizeBytes: BigInt.from(210 << 20),
      chunkCount: 0,
      chunksReceived: 0,
      isImage: false,
      contextType: channel ? 'channel' : 'dm',
      contextId: channel ? '$kServerId1:$kChannelId1' : _peer,
      senderId: _peer,
      isMine: false,
      createdAt: 1,
      evictedAt: evictedAt,
    );
  }

  bool channel = false;

  /// As Rust counts them: newer than the row the marker names.
  @override
  Future<int> crateApiStorageCountUnreadDm(
      {required String peerId, required String lastSeenMessageId}) async {
    final at = rows
        .where((r) => r.messageId == lastSeenMessageId)
        .map((r) => r.timestamp)
        .firstOrNull;
    return at == null
        ? 0
        : rows.where((r) => !r.isMine && r.timestamp > at).length;
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (key == 'seen:dm:$_peer') seen = value;
  }

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<PushProfile?> crateApiNetworkGetPushProfile(
          {required String peerId, required bool withAvatar}) async =>
      null;

  /// Large sends exist only where storage nodes do, and a chat waits for them.
  @override
  dynamic noSuchMethod(Invocation invocation) => '${invocation.memberName}'
          .contains('StorageNodeLargeSends')
      ? Future.value(const <Never>[])
      : Completer<Never>().future;
}

/// A phone in the foreground shows its alerts itself.
class _Phone extends OsNotificationSink {
  @override
  bool get isMobile => true;
}

/// The alerts the app shows itself while it is in use.
List<String> _alerts(ProviderContainer c) => [
      for (final card in c.read(systemNotificationProvider))
        for (final m in card.messages) m.text,
    ];

final _db = _Db();

/// The app with [_peer]'s conversation read and, when [viewed], on screen at its
/// newest message.
Future<ProviderContainer> _open(WidgetTester tester,
    {bool viewed = true, bool load = true}) async {
  await tester.pumpWidget(ProviderScope(
    key: UniqueKey(),
    overrides: hollowTestOverrides(extra: [
      osNotificationSinkProvider.overrideWithValue(_Phone()),
      chatProvider.overrideWith(ChatNotifier.new),
      channelChatProvider.overrideWith(ChannelChatNotifier.new),
      notificationSettingsProvider.overrideWith(_AllOn.new),
      unreadProvider.overrideWith(UnreadNotifier.new),
    ]),
    child: const SizedBox(),
  ));
  final c = ProviderScope.containerOf(tester.element(find.byType(SizedBox)));
  c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
  c.read(chatAtBottomProvider.notifier).state = true;
  if (viewed) {
    c.read(selectedPeerProvider.notifier).state = _peer;
    c.read(selectedServerProvider.notifier).state = null;
  }
  if (load) {
    await c.read(chatProvider.notifier).loadHistory(_peer);
    await c
        .read(unreadProvider.notifier)
        .markDmSeen(_peer, _db.rows.last.messageId);
  }
  return c;
}

class _AllOn extends NotificationSettingsNotifier {
  @override
  NotificationSettingsState build() => const NotificationSettingsState();
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 12; i++) {
    await tester.pump(const Duration(milliseconds: 20));
  }
}

/// What the node does with a post it just took: stores it, then says so.
Future<void> _arrives(WidgetTester tester, ProviderContainer c,
    storage_api.StoredMessage r,
    {bool own = false, bool duplicate = false, bool headerFirst = false}) async {
  if (!duplicate) _db.put(r);
  final said = NetworkEvent.messageReceived(
      fromPeer: _peer,
      text: r.text,
      timestamp: r.timestamp,
      messageId: r.messageId!,
      replyToMid: '',
      isOwn: own,
      duplicate: duplicate);
  final events = c.read(eventStreamProvider.notifier);
  final file = r.fileId;
  if (file != null) _db.cards.add(file);
  if (!headerFirst) events.debugDispatch(said);
  if (file != null) events.debugDispatch(_header(r));
  if (headerFirst) events.debugDispatch(said);
  await _settle(tester);
}

NetworkEvent _header(storage_api.StoredMessage r) =>
    NetworkEvent.fileHeaderReceived(
        fileId: r.fileId!,
        fileName: 'takes.zip',
        sizeBytes: BigInt.from(210 << 20),
        isImage: false,
        messageId: r.messageId!,
        senderId: _peer,
        serverId: _db.channel ? kServerId1 : '',
        channelId: _db.channel ? kChannelId1 : '');

List<ChatMessage> _rows(ProviderContainer c) =>
    c.read(chatProvider)[_peer] ?? const [];

List<String?> _ids(ProviderContainer c) =>
    [for (final m in _rows(c)) m.messageId];

/// Every stored row from the oldest in memory on, in order, each once.
void _expectNothingSkipped(ProviderContainer c) {
  final ids = _ids(c);
  final from = _db.rows.indexWhere((r) => r.messageId == ids.first);
  expect(ids, [for (final r in _db.rows.skip(from)) r.messageId]);
}

Future<void> _toTop(ProviderContainer c) async {
  while (await c.read(chatProvider.notifier).loadOlder(_peer) > 0) {}
}

int _unread(ProviderContainer c) =>
    c.read(unreadProvider).dmUnreadCounts[_peer] ?? 0;

DateTime _at(num at) =>
    DateTime.fromMillisecondsSinceEpoch(_t0 + (at * 1000).round());

UnsentFile _unsentAt(num at, {required bool dm}) => UnsentFile(
    messageId: 'card',
    peerId: dm ? _peer : null,
    serverId: dm ? null : kServerId1,
    channelId: dm ? null : kChannelId1,
    path: '/tmp/a.txt',
    name: 'a.txt',
    sizeBytes: 1,
    atMs: _at(at).millisecondsSinceEpoch);

/// The unread count and the alerts so far.
String _news(ProviderContainer c) => '${_unread(c)} ${_alerts(c)}';

/// A test whose read marker's timer has run out by its end.
void _test(String name, Future<void> Function(WidgetTester) body) =>
    testWidgets(name, (tester) async {
      await body(tester);
      await tester.pump(const Duration(seconds: 1));
    });

void main() {
  setUpAll(() => RustLib.initMock(api: _db));
  setUp(() {
    _db
      ..rows.clear()
      ..cards.clear()
      ..evictedAt = null
      ..seen = null
      ..gate = null
      ..newestGate = null
      ..channel = false;
  });

  group('a direct message', () {
    for (final headerFirst in [false, true]) {
      _test(
          'a late file above the rows read is found by scrolling up, with its '
          'card (${headerFirst ? 'header' : 'words'} first)', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        expect(_ids(c).first, 'm250', reason: 'premise');
        await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'),
            headerFirst: headerFirst);
        _expectNothingSkipped(c);
        await _toTop(c);
        expect(_rows(c), hasLength(451));
        _expectNothingSkipped(c);
        final late = _rows(c).singleWhere((m) => m.messageId == 'late');
        expect(late.fileAttachment?.fileName, 'takes.zip');
      });
    }

    _test('a late text too', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      await c.read(chatProvider.notifier).loadHistory(_peer);
      _expectNothingSkipped(c);
      await _toTop(c);
      expect(_rows(c), hasLength(451));
      _expectNothingSkipped(c);
    });

    _test('it is news, though the conversation is on screen',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(449.5, 'seen'));
      expect(_unread(c), 0, reason: 'premise: it landed in front of them');
      expect(_alerts(c), isEmpty, reason: 'premise');
      final read = c.read(unreadProvider).dmLastSeen[_peer];
      await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      expect(_unread(c), 1);
      expect(_alerts(c), ['words of late']);
      expect(c.read(unreadMarkerProvider)[dmMarkerKey(_peer)]?.live, {'seen'},
          reason: 'nobody saw the late one come');
      expect(c.read(unreadProvider).dmLastSeen[_peer], read,
          reason: 'the marker never moves back');
      // A sync's recount, which goes by time, keeps it.
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 1);
      // Read from a list or a notification: up to the newest, not to this one.
      await c.read(unreadProvider.notifier).markDmSeenLatest(_peer);
      expect(_unread(c), 0);
      expect(_db.seen, 'seen', reason: 'the newest message, not the last heard');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('it stays news when the last word was ours', (tester) async {
      _db.fill(0, 450);
      _db.put(_db.row(450, 'mine', mine: true));
      final c = await _open(tester);
      // Its own header reloads the chat; any other file or sync does it too.
      await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      expect(_news(c), '1 [words of late]');
      expect(_ids(c), isNot(contains('late')), reason: 'premise: not on screen');
      await _arrives(tester, c, _db.row(41.5, 'later'));
      await c.read(chatProvider.notifier).loadHistory(_peer);
      expect(_unread(c), 2);
      expect(_db.seen, 'mine');
    });

    _test('a reload with one waiting moves no marker again', (tester) async {
      _db.fill(0, 450);
      _db.put(_db.row(450, 'ours', mine: true));
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      expect(_unread(c), 1);
      final before = c.read(unreadProvider);
      _db.seen = null;
      await c.read(chatProvider.notifier).loadHistory(_peer);
      expect(c.read(unreadProvider), same(before));
      expect(_db.seen, isNull);
    });

    _test('it stays news when either side writes on', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      await _arrives(tester, c, _db.row(450, 'theirs'));
      expect(_unread(c), 1);
      expect(_db.seen, 'theirs', reason: 'read as it came');
      await _arrives(tester, c, _db.row(451, 'ours', mine: true), own: true);
      expect(_unread(c), 1);
      expect(_db.seen, 'ours');
      await c.read(unreadProvider.notifier).markDmSeen(_peer, 'ours');
      expect(_unread(c), 0, reason: 'the person marked the chat read');
    });

    _test('one deleted before it is read takes its count along',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      await _arrives(tester, c, _db.row(41.5, 'later'));
      expect(_unread(c), 2, reason: 'premise');
      for (final (mid, left) in [('late', 1), ('later', 0)]) {
        _db.rows.removeWhere((r) => r.messageId == mid);
        c.read(eventStreamProvider.notifier).debugDispatch(
            NetworkEvent.dmMessageDeleted(
                peerId: _peer, messageId: mid, deletedAt: _t0));
        await _settle(tester);
        expect(_unread(c), left);
        await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
        expect(_unread(c), left);
      }
    });

    _test('one without words alerts too', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(
          tester, c, _db.row(40.5, 'late', file: 'f1', text: '[file:f1]'));
      expect(_news(c), '1 [File]');
    });

    _test('a conversation that just outgrew what is held loses nothing',
        (tester) async {
      _db.fill(0, 199);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(199, 'm199'));
      expect(_rows(c), hasLength(200), reason: 'premise');
      await _arrives(tester, c, _db.row(-5, 'late'));
      expect(_unread(c), 1);
      _expectNothingSkipped(c);
      await _toTop(c);
      expect(_rows(c), hasLength(201));
      _expectNothingSkipped(c);
    });

    _test('the same half way up, after a reload, or with a row deleted',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      _db.rows.removeWhere((r) => r.messageId == 'm300');
      chats.applyDelete(_peer, 'm300', _t0);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      _expectNothingSkipped(c);
      await chats.loadOlder(_peer);
      await chats.loadHistory(_peer);
      await _arrives(tester, c, _db.row(41.5, 'later', file: 'f1'));
      expect(_unread(c), 2);
      _expectNothingSkipped(c);
      await _toTop(c);
      expect(_ids(c), [for (final r in _db.rows) r.messageId]);
    });

    _test('one of our own from another device moves no marker back',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late', mine: true), own: true);
      expect(_db.seen, 'm449');
      expect(_news(c), '0 []');
      await _toTop(c);
      _expectNothingSkipped(c);
    });

    _test('one of our own reads nothing of theirs', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      c.read(selectedPeerProvider.notifier).state = 'someone else';
      await _arrives(tester, c, _db.row(451, 'n1'));
      await _arrives(tester, c, _db.row(452, 'n2'));
      await _arrives(tester, c, _db.row(40.5, 'late', mine: true), own: true);
      expect(_db.seen, 'm449');
      expect(_unread(c), 2);
    });

    _test('a short conversation shows it at once', (tester) async {
      _db.fill(0, 30);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(-5, 'late'));
      expect(_ids(c), contains('late'));
      await _arrives(tester, c, _db.row(-6, 'later', file: 'f1'));
      _expectNothingSkipped(c);
      expect(_rows(c).first.fileAttachment?.fileName, 'takes.zip');
      expect(_news(c), '0 []');
    });

    _test('also once it was read to its first message', (tester) async {
      _db.fill(0, 250);
      final c = await _open(tester);
      await _toTop(c);
      expect(_rows(c), hasLength(250), reason: 'premise');
      await _arrives(tester, c, _db.row(-5, 'late', file: 'f1'));
      _expectNothingSkipped(c);
      expect(_rows(c).first.fileAttachment?.fileName, 'takes.zip');
    });

    _test('one among the rows scrolled up to takes its place, with its card',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _toTop(c);
      await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      _expectNothingSkipped(c);
      final late = _rows(c).singleWhere((m) => m.messageId == 'late');
      expect(late.fileAttachment?.fileName, 'takes.zip');
      // Its card moves with the file from then on.
      _db.evictedAt = 1764000000000;
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.mediaEvicted(fileIds: ['f1']));
      await _settle(tester);
      final gone = _rows(c).singleWhere((m) => m.messageId == 'late');
      expect(gone.fileAttachment!.isEvicted, isTrue);
    });

    _test('edits, reactions and deletes reach it', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      // A second copy of it is neither news nor a second bubble.
      await _arrives(tester, c, _db.row(40.5, 'late'), duplicate: true);
      expect(_news(c), '1 [words of late]');
      await _toTop(c);
      final chats = c.read(chatProvider.notifier)
        ..applyEdit(_peer, 'late', 'edited', _t0)
        ..applyAddReaction(_peer, 'late', '+', _peer);
      final late = _rows(c).singleWhere((m) => m.messageId == 'late');
      expect(late.text, 'edited');
      expect(late.reactions['+'], [_peer]);
      await _arrives(tester, c, _db.row(40.5, 'late'), duplicate: true);
      expect(_ids(c).where((id) => id == 'late'), hasLength(1));
      _db.rows.removeWhere((r) => r.messageId == 'late');
      chats.applyDelete(_peer, 'late', _t0);
      await chats.loadHistory(_peer);
      expect(_ids(c), isNot(contains('late')));
      _expectNothingSkipped(c);
    });

    _test('two hundred arrivals after it change nothing', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      // Late, yet among the rows read: it stands where it arrived for now.
      await _arrives(tester, c, _db.row(260.5, 'late'));
      expect(_ids(c), contains('late'));
      for (var i = 450; i < 680; i++) {
        final r = _db.row(i, 'm$i');
        _db.put(r);
        c.read(chatProvider.notifier).receiveMessage(
            _peer, r.text, r.timestamp, r.messageId!, '');
      }
      expect(_rows(c), hasLength(200));
      await _toTop(c);
      expect(_ids(c).toSet(), {for (final r in _db.rows) r.messageId});
      expect(_rows(c), hasLength(_db.rows.length));
    });

    _test('a trim lets a late one go with its neighbours', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _toTop(c);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      c.read(chatProvider.notifier).trimOlder(_peer, 300);
      expect(_ids(c), isNot(contains('late')));
      await _toTop(c);
      expect(_ids(c), [for (final r in _db.rows) r.messageId]);
    });

    for (final readUp in [false, true]) {
      _test(
          'three hundred rows landing at once leave no hole'
          '${readUp ? ', and keep the place of someone reading up' : ''}',
          (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        final chats = c.read(chatProvider.notifier);
        if (readUp) await chats.loadOlder(_peer);
        _db.fill(450, 750);
        await chats.loadHistory(_peer);
        _expectNothingSkipped(c);
        expect(_ids(c).first, readUp ? 'm150' : 'm550');
        await _toTop(c);
        expect(_rows(c), hasLength(750));
        _expectNothingSkipped(c);
      });

      _test(
          'a catch-up that lands newest first leaves no hole'
          '${readUp ? ' for someone reading up' : ''}', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        final chats = c.read(chatProvider.notifier);
        if (readUp) await chats.loadOlder(_peer);
        // As `dm_history.rs` lands it: the newest hundred, then what is missing
        // from there down, a reload every few pages.
        _db.fill(1950, 2050);
        await chats.loadHistory(_peer);
        for (var top = 1950; top > 450; top -= 300) {
          _db.fill(top - 300, top);
          await chats.loadHistory(_peer);
          _expectNothingSkipped(c);
          expect(_rows(c).length, lessThanOrEqualTo(ChatNotifier.hardCap));
        }
        expect(_db.rows, hasLength(2050), reason: 'premise');
        expect(_ids(c).first, readUp ? 'm150' : 'm1850');
        await _toTop(c);
        _expectNothingSkipped(c);
        expect(_rows(c).length, greaterThanOrEqualTo(ChatNotifier.hardCap));
      });

      _test(
          'a catch-up of twenty thousand rows stays bounded'
          '${readUp ? ' for someone reading up' : ''}', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        final chats = c.read(chatProvider.notifier);
        if (readUp) await chats.loadOlder(_peer);
        final watch = Stopwatch()..start();
        for (var at = 450; at < 20450; at += 200) {
          _db.rows.addAll([for (var i = at; i < at + 200; i++) _db.row(i, 'm$i')]);
          await chats.loadHistory(_peer);
        }
        debugPrint('100 reloads: ${watch.elapsedMilliseconds} ms, '
            '${_rows(c).length} rows held');
        expect(_rows(c).length, lessThanOrEqualTo(ChatNotifier.hardCap));
        _expectNothingSkipped(c);
      });
    }

    _test('rows landing while the chat is read are read too', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      await chats.loadOlder(_peer);
      _db.fill(1000, 1300);
      _db.gate = Completer();
      final first = chats.loadHistory(_peer);
      await tester.pump();
      _db.fill(450, 1000);
      final second = chats.loadHistory(_peer);
      _db.gate!.complete();
      _db.gate = null;
      expect(await first && await second, isTrue);
      _expectNothingSkipped(c);
      expect(_ids(c).first, 'm150');
    });

    _test('rows landing while a page is read are read with it', (tester) async {
      _db.fill(0, 450);
      _db.rows.removeWhere((r) => r.messageId == 'm200');
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      _db.gate = Completer();
      final page = chats.loadOlder(_peer);
      await tester.pump();
      _db.put(_db.row(200, 'm200'));
      await chats.loadHistory(_peer);
      _db.gate!.complete();
      _db.gate = null;
      await page;
      expect(_ids(c), contains('m200'));
      _expectNothingSkipped(c);
    });

    _test('scrolling up while the chat is read keeps what it adds',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      _db.fill(450, 750);
      _db.newestGate = Completer();
      final load = chats.loadHistory(_peer);
      await tester.pump();
      expect(await chats.loadOlder(_peer), 100);
      _db.newestGate!.complete();
      _db.newestGate = null;
      await load;
      expect(_ids(c).first, 'm150');
      _expectNothingSkipped(c);
    });

    _test('late ones that land while the chat is read are not lost',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      // Most of the newest page was deleted: the read reaches further up.
      _db.rows.removeRange(300, 440);
      _db.newestGate = Completer();
      final load = chats.loadHistory(_peer);
      await tester.pump();
      await _arrives(tester, c, _db.row(200.5, 'late'));
      _db.newestGate!.complete();
      _db.newestGate = null;
      await load;
      await _toTop(c);
      expect(_ids(c), contains('late'));
    });

    _test('a closed pane keeps no rows from a scroll-up', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      bool isAway() => true;
      chats.paneOpened(_peer, isAway);
      await chats.loadOlder(_peer);
      await chats.loadHistory(_peer);
      expect(_rows(c), hasLength(300));
      chats.paneClosed(_peer, isAway);
      await chats.loadHistory(_peer);
      expect(_rows(c), hasLength(200));
      _expectNothingSkipped(c);
    });

    _test('nor does one closed while the chat is read', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      bool isAway() => true;
      chats.paneOpened(_peer, isAway);
      await chats.loadOlder(_peer);
      _db.gate = Completer();
      final load = chats.loadHistory(_peer);
      await tester.pump();
      chats.paneClosed(_peer, isAway);
      _db.gate!.complete();
      _db.gate = null;
      await load;
      expect(_rows(c), hasLength(200));
      _expectNothingSkipped(c);
    });

    _test('an edit made while the chat is read stays', (tester) async {
      _db.fill(0, 1000);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      await _toTop(c);
      // Two pages above the newest one: m500 is in the first, and the edit comes
      // during the second.
      final first = _db.gate = Completer();
      final load = chats.loadHistory(_peer);
      await _settle(tester);
      final second = _db.gate = Completer();
      first.complete();
      await _settle(tester);
      chats.applyEdit(_peer, 'm500', 'edited', _t0);
      _db.gate = null;
      second.complete();
      await load;
      expect(_rows(c).firstWhere((m) => m.messageId == 'm500').text, 'edited');
      expect(_rows(c), hasLength(1000));
      _expectNothingSkipped(c);
    });

    _test('one deleted while the chat is read stays gone', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      await chats.loadOlder(_peer);
      _db.fill(450, 750);
      _db.gate = Completer();
      final load = chats.loadHistory(_peer);
      await tester.pump();
      _db.rows.removeWhere((r) => r.messageId == 'm300');
      chats.applyDelete(_peer, 'm300', _t0);
      _db.gate!.complete();
      _db.gate = null;
      await load;
      expect(_ids(c), isNot(contains('m300')));
      _expectNothingSkipped(c);
    });

    _test('a row landing among the rows scrolled up to shows', (tester) async {
      _db.fill(0, 450);
      _db.rows.removeWhere((r) => r.messageId == 'm100');
      final c = await _open(tester);
      await _toTop(c);
      _db.put(_db.row(100, 'm100'));
      await c.read(chatProvider.notifier).loadHistory(_peer);
      expect(_ids(c), [for (final r in _db.rows) r.messageId]);
    });

    _test('a card of a file not sent is never read on from', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final unsent = c.read(unsentFilesProvider.notifier);
      // Picked long ago, on a clock behind: it stands above every row held.
      unsent.state = {'card': _unsentAt(40.5, dm: true)};
      c.read(chatProvider.notifier).state = {
        _peer: [
          ChatMessage(
              text: '', isMe: true, messageId: 'card', timestamp: _at(40.5)),
          ..._rows(c),
        ]
      };
      await _toTop(c);
      expect(_ids(c).toSet(), {'card', for (final r in _db.rows) r.messageId});
    });

    _test('one heard before the conversation was opened', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester, viewed: false, load: false);
      final chats = c.read(chatProvider.notifier);
      await chats.loadLastMessagePreviews([_peer]);
      expect(await chats.loadOlder(_peer), 0,
          reason: 'nothing to read on from yet');
      await _arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      expect(_news(c), '1 [words of late]');
      await chats.loadHistory(_peer);
      _expectNothingSkipped(c);
      await _toTop(c);
      expect(_rows(c), hasLength(451));
      _expectNothingSkipped(c);
    });

    _test('one that lands while its page is read', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      _db.gate = Completer();
      final page = c.read(chatProvider.notifier).loadOlder(_peer);
      await tester.pump();
      await _arrives(tester, c, _db.row(200.5, 'late'));
      _db.gate!.complete();
      _db.gate = null;
      await page;
      expect(_ids(c), contains('late'));
      _expectNothingSkipped(c);
    });

    _test('an arrival during a page read leaves no hole at its edge',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      _db.gate = Completer();
      final page = c.read(chatProvider.notifier).loadOlder(_peer);
      await tester.pump();
      await _arrives(tester, c, _db.row(450, 'new'));
      _db.gate!.complete();
      _db.gate = null;
      await page;
      _expectNothingSkipped(c);
    });
  });

  group('a channel post', () {
    List<String?> ids(ProviderContainer c) => [
          for (final m in c.read(channelChatProvider)['$kServerId1:$kChannelId1'] ??
              const [])
            m.messageId
        ];

    void nothingSkipped(ProviderContainer c) {
      final have = ids(c);
      final from = _db.rows.indexWhere((r) => r.messageId == have.first);
      expect(have, [for (final r in _db.rows.skip(from)) r.messageId]);
    }

    Future<ProviderContainer> open(WidgetTester tester) async {
      _db.channel = true;
      final c = await _open(tester, viewed: false, load: false);
      c.read(selectedServerProvider.notifier).state = kServerId1;
      c.read(selectedChannelProvider.notifier).state = kChannelId1;
      final chats = c.read(channelChatProvider.notifier)
        ..paneOpened(kServerId1, kChannelId1);
      await chats.loadHistory(kServerId1, kChannelId1,
          reopen: true, sync: false);
      return c;
    }

    Future<void> toTop(ProviderContainer c) async {
      while (await c
              .read(channelChatProvider.notifier)
              .loadOlder(kServerId1, kChannelId1) >
          0) {}
    }

    Future<void> arrives(WidgetTester tester, ProviderContainer c,
        storage_api.StoredMessage r) async {
      _db.put(r);
      final events = c.read(eventStreamProvider.notifier)
        ..debugDispatch(NetworkEvent.channelMessageReceived(
            serverId: kServerId1,
            channelId: kChannelId1,
            fromPeer: _peer,
            text: r.text,
            timestamp: r.timestamp,
            messageId: r.messageId!,
            replyToMid: '',
            mentionsMe: true,
            duplicate: false,
            isOwn: false));
      if (r.fileId case final file?) {
        _db.cards.add(file);
        events.debugDispatch(_header(r));
      }
      await _settle(tester);
    }

    int unread(ProviderContainer c) =>
        c.read(unreadProvider).channelUnreadCount(kServerId1, kChannelId1);

    /// What the end of a sync does for a channel on screen.
    Future<void> synced(ProviderContainer c) => c
        .read(channelChatProvider.notifier)
        .mergeFromDb(kServerId1, kChannelId1);

    _test('a late one is found by scrolling up, with its card, and is news',
        (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      await arrives(tester, c, _db.row(449.5, 'seen'));
      expect(unread(c), 0, reason: 'premise');
      await arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      expect(unread(c), 1);
      expect(_alerts(c), ['words of late']);
      expect(c.read(unreadProvider).channelLatestId, isEmpty);
      nothingSkipped(c);
      await toTop(c);
      expect(ids(c), hasLength(452));
      nothingSkipped(c);
    });

    _test('one among the rows scrolled up to gets its card', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      await toTop(c);
      await arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      nothingSkipped(c);
      final late = c
          .read(channelChatProvider)['$kServerId1:$kChannelId1']!
          .singleWhere((m) => m.messageId == 'late');
      expect(late.fileAttachment?.fileName, 'takes.zip');
    });

    _test('a short channel shows it at once', (tester) async {
      _db.fill(0, 30);
      final c = await open(tester);
      await arrives(tester, c, _db.row(-5, 'late'));
      expect(ids(c), contains('late'));
      expect(unread(c), 0);
    });

    _test('one that lands while a page is read leaves no hole',
        (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      final chats = c.read(channelChatProvider.notifier);
      _db.gate = Completer();
      final page = chats.loadOlder(kServerId1, kChannelId1);
      await tester.pump();
      await arrives(tester, c, _db.row(40.5, 'late'));
      await arrives(tester, c, _db.row(200.5, 'later'));
      _db.gate!.complete();
      _db.gate = null;
      await page;
      // Any file event of the channel puts the rows in order.
      await chats.loadHistory(kServerId1, kChannelId1, sync: false);
      expect(unread(c), 2);
      nothingSkipped(c);
      await toTop(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId]);
    });

    for (final syncedFirst in [true, false]) {
      _test(
          'one that lands ${syncedFirst ? 'after' : 'during'} a sync that put '
          'history above a short channel leaves no hole', (tester) async {
        _db.fill(300, 450);
        final c = await open(tester);
        final chats = c.read(channelChatProvider.notifier);
        _db.rows.insertAll(
            0, [for (var i = 0; i < 300; i++) _db.row(i, 'm$i')]);
        if (syncedFirst) await synced(c);
        await arrives(tester, c, _db.row(40.5, 'late'));
        if (!syncedFirst) await synced(c);
        await chats.loadHistory(kServerId1, kChannelId1, sync: false);
        nothingSkipped(c);
        await toTop(c);
        expect(ids(c), [for (final r in _db.rows) r.messageId]);
      });
    }

    _test('a short channel shows it at once after a sync too', (tester) async {
      _db.fill(0, 30);
      final c = await open(tester);
      await synced(c);
      await arrives(tester, c, _db.row(-5, 'late'));
      expect(ids(c), contains('late'));
    });

    _test('one of our own reads nothing of theirs', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      c.read(selectedChannelProvider.notifier).state = 'another';
      await arrives(tester, c, _db.row(451, 'n1'));
      final r = _db.row(40.5, 'late', mine: true);
      _db.put(r);
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.channelMessageReceived(
              serverId: kServerId1,
              channelId: kChannelId1,
              fromPeer: _peer,
              text: r.text,
              timestamp: r.timestamp,
              messageId: 'late',
              replyToMid: '',
              mentionsMe: false,
              duplicate: false,
              isOwn: true));
      await _settle(tester);
      expect(unread(c), 1);
      expect(c.read(unreadProvider).channelLastSeen, isEmpty);
    });

    _test('a card of a file not sent is never read on from', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      c.read(unsentFilesProvider.notifier).state = {
        'card': _unsentAt(40.5, dm: false)
      };
      final chats = c.read(channelChatProvider.notifier);
      const key = '$kServerId1:$kChannelId1';
      chats.state = {
        key: [
          ChannelChatMessage(
              senderId: 'me',
              text: '',
              isMe: true,
              messageId: 'card',
              timestamp: _at(40.5)),
          ...c.read(channelChatProvider)[key]!,
        ]
      };
      await toTop(c);
      expect(ids(c).toSet(), {'card', for (final r in _db.rows) r.messageId});
    });

    _test('posts landing in a channel that held only such a card show',
        (tester) async {
      final c = await open(tester);
      c.read(unsentFilesProvider.notifier).state = {
        'card': _unsentAt(100, dm: false)
      };
      c.read(channelChatProvider.notifier).state = {
        '$kServerId1:$kChannelId1': [
          ChannelChatMessage(
              senderId: 'me',
              text: '',
              isMe: true,
              messageId: 'card',
              timestamp: _at(100)),
        ]
      };
      _db.fill(0, 30);
      await synced(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId, 'card']);
    });
  });
}
