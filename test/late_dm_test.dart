// A post that arrives long after it was written (a large file our node took hours
// for, a text or a photo queued on a device that was offline) into a conversation
// held open:
// it stands where scrolling up finds it, with its card, and is still news.
import 'dart:async';
import 'dart:math';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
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
import 'package:hollow/src/rust/api/storage_node.dart' as node_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/large_send_rows.dart';
import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _peer = kFriendPeerId1;
const _t0 = 1700000000000;
const _channelKey = '$kServerId1:$kChannelId1';

/// One conversation as this device stores it, oldest first, in the DM and in the
/// channel alike.
class _Db with LargeSendRows implements RustLibApi {
  final rows = <storage_api.StoredMessage>[];

  /// Files whose card is stored.
  final cards = <String>{};
  int? expiredAt;
  int? evictedAt;
  String? seen;

  /// While set, a page read answers only after it, with the rows as they were.
  Completer<void>? gate;

  /// The same for the newest page.
  Completer<void>? newestGate;

  /// The same for a count of unread rows.
  Completer<void>? countGate;

  /// Reads of the newest page that fail before one answers.
  int failures = 0;

  /// Told of every read of a channel page.
  void Function()? onChannelPage;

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
    if (failures > 0 && failures-- > 0) throw StateError('closed');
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
              required int limit}) async {
    final page = rows.sublist(max(0, rows.length - limit));
    if (newestGate != null) await newestGate!.future;
    return [for (final r in page) _inChannel(r)];
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesByIds(
              {required String serverId,
              required String channelId,
              required List<String> messageIds}) async =>
          [
            for (final r in rows)
              if (messageIds.contains(r.messageId)) _inChannel(r)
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
    onChannelPage?.call();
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
    final page = from < 0
        ? const <storage_api.StoredMessage>[]
        : rows.skip(from).take(limit).toList();
    if (gate != null) await gate!.future;
    return [for (final r in page) _inChannel(r)];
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
      expiredAt: expiredAt,
      evictedAt: evictedAt,
    );
  }

  bool channel = false;

  /// As Rust counts them: newer than the row the marker names and than our own last.
  @override
  Future<int> crateApiStorageCountUnreadDm(
      {required String peerId, required String lastSeenMessageId}) async {
    final at = rows
        .where((r) => r.isMine || r.messageId == lastSeenMessageId)
        .map((r) => r.timestamp)
        .lastOrNull;
    final count = at == null
        ? 0
        : rows.where((r) => !r.isMine && r.timestamp > at).length;
    if (countGate != null) await countGate!.future;
    return count;
  }

  @override
  Future<int> crateApiStorageCountAllUnreadDm({required String peerId}) async =>
      rows.where((r) => !r.isMine).length;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (key != 'seen:dm:$_peer') return;
    final held = _at(seen), at = _at(value);
    if (held == null || at == null || at >= held) seen = value;
  }

  int? _at(String? mid) =>
      rows.where((r) => r.messageId == mid).firstOrNull?.timestamp;

  /// Holds back the reads of a setting while set.
  Completer<void>? settingGate;

  /// `seen_ts:` answers how far this conversation is read, as Rust does.
  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (settingGate != null) await settingGate!.future;
    return switch (key) {
      'seen:dm:$_peer' => seen,
      'seen_ts:dm:$_peer' => _at(seen)?.toString(),
      _ => null,
    };
  }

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
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<PushProfile?> crateApiNetworkGetPushProfile(
          {required String peerId, required bool withAvatar}) async =>
      null;

  @override
  bool postStored(String messageId) => rows.any((r) => r.messageId == messageId);

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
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

/// The card of a file of ours still on its way, as `addFileMessage` makes it.
const _onItsWay = FileAttachment(
    fileId: 'card',
    fileName: 'a.txt',
    fileExt: 'txt',
    mimeType: 'application/octet-stream',
    sizeBytes: 1,
    isImage: false,
    totalChunks: 0,
    isComplete: true,
    diskPath: '/tmp/a.txt');

/// The files of ours without a post. The last four are a DM's alone: one waiting for
/// its turn, and the large sends through our storage node that Rust holds.
enum _Card {
  notSent('not sent'),
  onItsWay('on its way'),
  queued('waiting for its turn'),
  preparing('being prepared for our node'),
  waiting('waiting for the connection'),
  failed('our node never got');

  final String label;
  const _Card(this.label);

  static const inChannels = [notSent, onItsWay];

  /// Those with a row in Rust.
  bool get large => index >= preparing.index;
}

/// Puts the card of such a file, picked at [at], above the rows in memory. One that
/// was not sent is drawn without its file, so that only the list of unsent files
/// names it.
void _putCard(ProviderContainer c, num at, _Card kind,
    {bool dm = true, bool alone = false}) {
  final sent = kind != _Card.notSent;
  if (!sent) {
    c.read(unsentFilesProvider.notifier).state = {'card': _unsentAt(at, dm: dm)};
  }
  if (kind == _Card.queued) {
    c.read(fileTransferProvider.notifier).queueSend('card', 'a.txt');
  }
  if (kind.large) {
    final row = _db.large['card'] = node_api.LargeSendFfi(
        messageId: 'card',
        peerId: _peer,
        text: '',
        fileName: 'a.txt',
        fileExt: 'txt',
        isImage: false,
        sizeBytes: BigInt.one,
        timestamp: _at(at).millisecondsSinceEpoch,
        path: '/tmp/a.txt',
        failed: kind == _Card.failed ? 'storage_node:too_old' : null,
        running: kind == _Card.preparing,
        previewDue: false);
    c.read(fileTransferProvider.notifier).restoreSend(row);
  }
  if (dm) {
    c.read(chatProvider.notifier).state = {
      _peer: [
        ChatMessage(
            text: '',
            isMe: true,
            messageId: 'card',
            timestamp: _at(at),
            fileAttachment: sent ? _onItsWay : null),
        if (!alone) ..._rows(c),
      ]
    };
    return;
  }
  const key = _channelKey;
  c.read(channelChatProvider.notifier).state = {
    key: [
      ChannelChatMessage(
          senderId: 'me',
          text: '',
          isMe: true,
          messageId: 'card',
          timestamp: _at(at),
          fileAttachment: sent ? _onItsWay : null),
      if (!alone) ...?c.read(channelChatProvider)[key],
    ]
  };
}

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
      ..expiredAt = null
      ..evictedAt = null
      ..forgetLarge()
      ..seen = null
      ..gate = null
      ..newestGate = null
      ..countGate = null
      ..settingGate = null
      ..failures = 0
      ..onChannelPage = null
      ..channel = false;
  });

  test('letting the oldest row go looks at each row once', () {
    var looks = 0;
    List<(int, String)> without(List<(int, String)> rows, int n) {
      looks = 0;
      return withoutOldest(rows, n,
          atOf: (r) {
            looks++;
            return DateTime.fromMillisecondsSinceEpoch(r.$1);
          },
          keeps: (r) => r.$2 == 'kept');
    }

    final rows = [
      for (var i = 0; i < 2000; i++) (i % 7 == 0 ? 2000 - i : 5000 + i, '$i')
    ];
    expect(without(rows, 1), hasLength(1999));
    expect(looks, lessThanOrEqualTo(2000));
    // The oldest by time, the first of two alike, and never a kept one.
    const few = [(3, 'a'), (1, 'kept'), (2, 'b'), (2, 'c')];
    expect(without(few, 1), const [(3, 'a'), (1, 'kept'), (2, 'c')]);
    expect(without(few, 2), const [(3, 'a'), (1, 'kept')]);
    expect(without(const [(1, 'kept')], 1), const [(1, 'kept')]);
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

    _test('it stays news when we answer here, or a file of ours fails',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(40.5, 'late'));
      await c.read(chatProvider.notifier).sendMessage(_peer, 'hi');
      expect(_unread(c), 1);
      expect(_db.seen, 'reply');
      // Read up to its card before it failed: the marker goes back to a post.
      final unread = c.read(unreadProvider.notifier);
      await unread.markDmSeen(_peer, 'card', late: false);
      c
          .read(unsentFilesProvider.notifier)
          .add(_unsentAt(460, dm: true))
          .ignore();
      await _settle(tester);
      expect(_db.seen, 'reply');
      expect(_unread(c), 1);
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
      FileAttachment gone() =>
          _rows(c).singleWhere((m) => m.messageId == 'late').fileAttachment!;
      final events = c.read(eventStreamProvider.notifier);
      _db.evictedAt = 1764000000000;
      events.debugDispatch(const NetworkEvent.mediaEvicted(fileIds: ['f1']));
      await _settle(tester);
      expect(gone().isEvicted, isTrue);
      _db.expiredAt = 1764000000000;
      events.debugDispatch(const NetworkEvent.fileAvailability(
          fileId: 'f1', state: FileAvailabilityState.expired, peerId: _peer));
      await _settle(tester);
      expect(gone().isExpired, isTrue);
    });

    _test('one among the rows on screen takes no word back', (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      await _arrives(tester, c, _db.row(96.5, 'late', file: 'f1'));
      expect(_news(c), '0 []', reason: 'it landed in front of them');
      expect(c.read(unreadProvider).dmLastSeen[_peer], 'm99');
      // A sync's recount goes by the marker's time.
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
      await _arrives(tester, c, _db.row(100, 'next'));
      expect(_db.seen, 'next');
    });

    _test('one that crossed ours is live, whatever fills the screen',
        (tester) async {
      _db.fill(0, 100);
      final now = (DateTime.now().millisecondsSinceEpoch - _t0) / 1000;
      _db.put(_db.row(now, 'ours', mine: true));
      final c = await _open(tester);
      c
          .read(chatProvider.notifier)
          .paneOpened(_peer, () => false, shows: (_) => false);
      await _arrives(tester, c, _db.row(now - 2, 'theirs'));
      expect(_news(c), '0 []');
      expect(_ids(c).last, 'theirs', reason: 'at the bottom, as it came');
    });

    _test('one of ours out of sight reads nothing of theirs', (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c
          .read(chatProvider.notifier)
          .paneOpened(_peer, () => false, shows: (_) => false);
      c.read(windowFocusedProvider.notifier).state = false;
      await _arrives(tester, c, _db.row(100, 'theirs'));
      expect(_unread(c), 1, reason: 'premise');
      await _arrives(tester, c, _db.row(20.5, 'ours', mine: true), own: true);
      expect(_unread(c), 1);
      expect(c.read(unreadProvider).dmLastSeen[_peer], 'm99');
    });

    _test('a recount counts one out of sight once', (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      final unread = c.read(unreadProvider.notifier);
      c
          .read(chatProvider.notifier)
          .paneOpened(_peer, () => false, shows: (_) => false);
      // Written before what was read last: only we know of it.
      await _arrives(tester, c, _db.row(20.5, 'late'));
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 1);
      // Among those that came while they were away, the count knows it too.
      c.read(windowFocusedProvider.notifier).state = false;
      _db.fill(100, 360);
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.dmSyncCompleted(
              peerId: _peer, newMessageCount: 260));
      await _settle(tester);
      expect(_unread(c), 1 + 260);
      expect(_ids(c), isNot(contains('m99')), reason: 'premise');
      await _arrives(tester, c, _db.row(340.5, 'later'));
      expect(_ids(c), contains('later'), reason: 'premise');
      expect(_unread(c), 1 + 261);
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 1 + 261);
    });

    _test('a recount knows of one above our own last word', (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c
          .read(chatProvider.notifier)
          .paneOpened(_peer, () => false, shows: (_) => false);
      c.read(windowFocusedProvider.notifier).state = false;
      _db
        ..fill(100, 105)
        ..put(_db.row(105, 'ours', mine: true))
        ..fill(106, 110);
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.dmSyncCompleted(
              peerId: _peer, newMessageCount: 10));
      await _settle(tester);
      expect(_unread(c), 4, reason: 'premise');
      await _arrives(tester, c, _db.row(102.5, 'late'));
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 5);
    });

    _test('nor twice in a chat never read', (tester) async {
      _db.fill(0, 50);
      final c = await _open(tester, load: false);
      final chats = c.read(chatProvider.notifier);
      await chats.loadHistory(_peer);
      chats.paneOpened(_peer, () => false, shows: (_) => false);
      await _arrives(tester, c, _db.row(20.5, 'late'));
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 51);
    });

    _test('our own late post moves no marker back in a chat not opened yet',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      await c.read(unreadProvider.notifier).markDmSeen(_peer, 'm99');
      expect(_db.seen, 'm99', reason: 'premise');
      await _arrives(tester, c, _db.row(20.5, 'ours', mine: true), own: true);
      expect(_db.seen, 'm99', reason: 'the read marker never moves back');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('one that comes while the chat is closed outlives a recount',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      // Read, then the person goes elsewhere.
      c.read(selectedPeerProvider.notifier).state = null;
      await _arrives(tester, c, _db.row(20.5, 'late'));
      expect(_unread(c), 1, reason: 'premise');
      expect(_alerts(c), hasLength(1), reason: 'premise');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 1, reason: 'nobody saw it');
    });

    _test('so does one that comes behind another window', (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c
          .read(chatProvider.notifier)
          .paneOpened(_peer, () => false, shows: (_) => true);
      c.read(windowFocusedProvider.notifier).state = false;
      await _arrives(tester, c, _db.row(96.5, 'late'));
      expect(_unread(c), 1, reason: 'premise');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 1, reason: 'nobody saw it');
    });

    for (final (at, mine) in [(20.5, false), (20.5, true), (99.5, false), (99.5, true)]) {
      _test('one in sight further up reads nothing below it, at $at, ours: $mine',
          (tester) async {
        _db.fill(0, 100);
        final c = await _open(tester);
        c.read(chatProvider.notifier).paneOpened(_peer, () => true,
            shows: (at) => at.isBefore(_at(99.9)) ? true : null);
        c.read(chatAtBottomProvider.notifier).state = false;
        await _arrives(tester, c, _db.row(100, 'n1'));
        await _arrives(tester, c, _db.row(101, 'n2'));
        expect(_unread(c), 2, reason: 'premise');
        final alerts = _alerts(c);
        await _arrives(tester, c, _db.row(at, 'here', mine: mine), own: mine);
        expect(_unread(c), 2);
        expect(_alerts(c), alerts, reason: 'they saw it come');
        expect(_db.seen, 'm99');
      });
    }

    _test('Mark as read goes by time among texts written just now',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c.read(selectedPeerProvider.notifier).state = null;
      final now = (DateTime.now().millisecondsSinceEpoch - _t0) / 1000;
      await _arrives(tester, c, _db.row(now, 'n1'));
      await _arrives(tester, c, _db.row(99.5, 'late'));
      expect(c.read(unreadProvider).dmLatestId[_peer], 'n1');
      await c.read(unreadProvider.notifier).markDmSeenLatest(_peer);
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('Mark as read reads the texts below one that came last',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c.read(selectedPeerProvider.notifier).state = null;
      await _arrives(tester, c, _db.row(100, 'n1'));
      await _arrives(tester, c, _db.row(101, 'n2'));
      await _arrives(tester, c, _db.row(99.5, 'late'));
      expect(_unread(c), 3, reason: 'premise');
      await c.read(unreadProvider.notifier).markDmSeenLatest(_peer);
      expect(_unread(c), 0, reason: 'premise');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('Mark as read moves no marker back in a chat not opened yet',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      await c.read(unreadProvider.notifier).markDmSeen(_peer, 'm99');
      await _arrives(tester, c, _db.row(20.5, 'late'));
      expect(_unread(c), 1, reason: 'premise');
      await c.read(unreadProvider.notifier).markDmSeenLatest(_peer);
      expect(_db.seen, 'm99', reason: 'the read marker never moves back');
      await c.read(unreadProvider.notifier).recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('Mark as read reads what the app had not loaded either',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      final unread = c.read(unreadProvider.notifier);
      await unread.markDmSeen(_peer, 'm94');
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 5, reason: 'premise');
      await _arrives(tester, c, _db.row(20.5, 'late'));
      expect(_unread(c), 6, reason: 'premise');
      await unread.markDmSeenLatest(_peer);
      expect(_db.seen, 'm99');
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('our own late post reads nothing below it in a chat not opened yet',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      final unread = c.read(unreadProvider.notifier);
      await unread.markDmSeen(_peer, 'm94');
      await unread.recomputeDmUnread(_peer);
      await _arrives(tester, c, _db.row(20.5, 'ours', mine: true), own: true);
      expect(_db.seen, 'm94');
      expect(_unread(c), 5);
    });

    _test('one that came to a chat not opened yet is counted once',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      final unread = c.read(unreadProvider.notifier);
      await unread.markDmSeen(_peer, 'm94');
      await unread.recomputeDmUnread(_peer);
      // Above the marker, where the database counts nothing, and below it.
      await _arrives(tester, c, _db.row(20.5, 'late'));
      await _arrives(tester, c, _db.row(97.5, 'later'));
      expect(_unread(c), 7);
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 7);
      // Our answer from another device reads all but the one far above it.
      await _arrives(tester, c, _db.row(100, 'ours', mine: true), own: true);
      expect(_unread(c), 1);
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 1);
      await unread.markDmSeen(_peer, 'ours');
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 0);
    });

    _test('our own late post reads nothing below it with the chat closed',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c.read(selectedPeerProvider.notifier).state = null;
      await _arrives(tester, c, _db.row(100, 'theirs'));
      expect(_unread(c), 1, reason: 'premise');
      await _arrives(tester, c, _db.row(20.5, 'ours', mine: true), own: true);
      expect(_unread(c), 1);
      expect(_db.seen, 'm99');
    });

    _test('one is still counted once what was read last is gone',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester, viewed: false, load: false);
      final unread = c.read(unreadProvider.notifier);
      await unread.markDmSeen(_peer, 'm99');
      _db.rows.removeWhere((r) => r.messageId == 'm99');
      await _arrives(tester, c, _db.row(20.5, 'late'));
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 1, reason: 'the database counts nothing then');
    });

    _test('one read before the app knew it was late stays read',
        (tester) async {
      _db.fill(0, 100);
      final c = await _open(tester);
      c.read(selectedPeerProvider.notifier).state = null;
      _db.settingGate = Completer();
      await _arrives(tester, c, _db.row(20.5, 'late'));
      expect(_unread(c), 1, reason: 'premise');
      final unread = c.read(unreadProvider.notifier);
      unread.markDmSeen(_peer, 'm99').ignore();
      _db.settingGate!.complete();
      _db.settingGate = null;
      await _settle(tester);
      await unread.recomputeDmUnread(_peer);
      expect(_unread(c), 0);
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

    _test('a call is answered by the first read begun after it', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      final answered = <int>[];
      final reads = <Completer<void>>[];
      void call(int i) {
        reads.add(_db.newestGate = Completer());
        chats.loadHistory(_peer).then((ok) {
          if (ok) answered.add(i);
        });
      }

      // Each call but the first comes while a read is under way.
      call(1);
      await tester.pump();
      _db.fill(450, 460);
      call(2);
      call(3);
      reads[0].complete();
      await _settle(tester);
      expect(answered, [1]);
      _db.newestGate = null;
      reads[2].complete();
      await _settle(tester);
      expect(answered, [1, 2, 3]);
      expect(_ids(c).last, 'm459');
    });

    _test('every call is answered when a read fails, or the list starts over',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      for (final startsOver in [false, true]) {
        _db.failures = startsOver ? 0 : 1;
        final gate = _db.newestGate = Completer();
        final first = chats.loadHistory(_peer);
        await tester.pump();
        final second = chats.loadHistory(_peer);
        if (startsOver) c.invalidate(chatProvider);
        c.read(chatProvider);
        _db.newestGate = null;
        gate.complete();
        expect(await first, startsOver);
        expect(await second, isTrue);
        expect(_rows(c), hasLength(200));
        _expectNothingSkipped(c);
        expect(await chats.loadHistory(_peer), isTrue);
      }
    });

    _test('a chat read during a count stays read', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final unread = c.read(unreadProvider.notifier);
      _db.fill(450, 455);
      _db.countGate = Completer();
      final count = unread.recomputeDmUnread(_peer);
      await tester.pump();
      await unread.markDmSeen(_peer, 'm454');
      _db.countGate!.complete();
      await count;
      expect(_unread(c), 0);
    });

    _test('a chat opened while the previews are read keeps its rows',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester, viewed: false, load: false);
      final chats = c.read(chatProvider.notifier);
      final gate = _db.newestGate = Completer();
      final previews = chats.loadLastMessagePreviews([_peer, 'another']);
      await tester.pump();
      _db.newestGate = null;
      await chats.loadHistory(_peer);
      await _arrives(tester, c, _db.row(450, 'm450'));
      gate.complete();
      await previews;
      expect(_rows(c), hasLength(200));
      _expectNothingSkipped(c);
      expect(c.read(chatProvider)['another'], hasLength(1));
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
      // The read that finds it runs on after the answer, asking Rust for our large
      // sends first.
      await _settle(tester);
      final stored = [for (final r in _db.rows) r.messageId];
      expect(_ids(c).where(stored.contains), stored);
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

    for (final kind in _Card.values) {
      final card = 'a card of a file ${kind.label}';
      Matcher everyRowAnd(String card) =>
          equals({card, for (final r in _db.rows) r.messageId});

      _test('$card is never read on from', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        // Picked long ago, on a clock behind: it stands above every row held.
        _putCard(c, 40.5, kind);
        await _toTop(c);
        expect(_ids(c).toSet(), everyRowAnd('card'));
        expect(_ids(c), hasLength(451));
        expect(_ids(c).sublist(40, 43), ['m40', 'card', 'm41']);
      });

      _test('$card alone in memory hides nothing', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        _putCard(c, 40.5, kind, alone: true);
        await _toTop(c);
        expect(_ids(c).toSet(), everyRowAnd('card'));
      });

      _test('$card is not how far up a reload reads', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        final chats = c.read(chatProvider.notifier);
        await chats.loadOlder(_peer);
        _putCard(c, 40.5, kind);
        await chats.loadHistory(_peer);
        expect(_ids(c).where((id) => id != 'card').first, 'm150');
        await _toTop(c);
        expect(_ids(c).toSet(), everyRowAnd('card'));
      });
    }

    for (final kind in _Card.values.skip(1)) {
      _test('a card of a file ${kind.label} stays', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        final chats = c.read(chatProvider.notifier);
        _putCard(c, 240.5, kind);
        _db.fill(450, 750);
        await chats.loadHistory(_peer);
        expect(_ids(c), ['card', for (var i = 550; i < 750; i++) 'm$i']);
        await _arrives(tester, c, _db.row(750, 'm750'));
        expect(_ids(c), contains('card'));
        await chats.loadOlder(_peer);
        chats.trimOlder(_peer, 20);
        expect(_ids(c), contains('card'));
        await _toTop(c);
        expect(_ids(c).sublist(239, 243), ['m239', 'm240', 'card', 'm241']);
        expect(_ids(c), hasLength(752));
      });
    }

    _test('one not sent waits for its page', (tester) async {
      _db.fill(0, 1450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      await _toTop(c);
      final card = _unsentAt(40.5, dm: true);
      c.read(unsentFilesProvider.notifier).state = {'card': card};
      chats.showUnsent({_peer});
      expect(_ids(c).sublist(40, 43), ['m40', 'card', 'm41'],
          reason: 'premise');
      chats.trimOlder(_peer, 450);
      expect(_ids(c), isNot(contains('card')));
      await _toTop(c);
      expect(_ids(c).sublist(40, 43), ['m40', 'card', 'm41']);
    });

    for (final kind in _Card.values.where(
        (k) => k != _Card.notSent && k != _Card.failed)) {
      void posted() {
        _db
          ..large.clear()
          ..put(_db.row(40.5, 'card', file: 'f1', mine: true))
          ..cards.add('f1');
      }

      void onlyItsPost(ProviderContainer c) {
        expect(_ids(c), [for (final r in _db.rows) r.messageId]);
        expect(
            _rows(c)
                .singleWhere((m) => m.messageId == 'card')
                .fileAttachment
                ?.fileId,
            'f1');
      }

      _test('the post of one ${kind.label} takes its place', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        _putCard(c, 40.5, kind);
        posted();
        c.read(eventStreamProvider.notifier).debugDispatch(
            const NetworkEvent.fileCompleted(fileId: 'f1', diskPath: '/f1'));
        await _settle(tester);
        await _toTop(c);
        onlyItsPost(c);
        await c.read(chatProvider.notifier).loadHistory(_peer);
        onlyItsPost(c);
      });

      _test('and so it does when a scroll-up reads it first: ${kind.label}',
          (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        _putCard(c, 40.5, kind);
        posted();
        await _toTop(c);
        onlyItsPost(c);
        await c.read(chatProvider.notifier).loadHistory(_peer);
        onlyItsPost(c);
        if (kind.large) {
          expect(c.read(fileTransferProvider)['card'], isNull,
              reason: 'the send is over');
        }
      });
    }

    for (final kind in _Card.values.where((k) => k.large)) {
      _test('one ${kind.label} comes back from Rust, once', (tester) async {
        _db.fill(0, 450);
        final c = await _open(tester);
        _putCard(c, 40.5, kind);
        // As after a restart: memory knows nothing of it.
        c.read(chatProvider.notifier).clearPeerCache(_peer);
        c.invalidate(fileTransferProvider);
        await c.read(chatProvider.notifier).loadHistory(_peer);
        expect(_ids(c), ['card', for (var i = 250; i < 450; i++) 'm$i']);
        await c.read(chatProvider.notifier).loadHistory(_peer);
        await _toTop(c);
        expect(_ids(c), hasLength(451));
        expect(_ids(c).sublist(40, 43), ['m40', 'card', 'm41']);
      });
    }

    _test('an album keeps its order while its files become posts',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final chats = c.read(chatProvider.notifier);
      const album = ['a', 'b', 'c'];
      for (final id in album) {
        chats.addFileMessage(_peer, id, '$id.png', 1, 'png', true, '/$id.png',
            albumId: 'al');
      }
      List<String?> last(int n) => _ids(c).sublist(_ids(c).length - n);
      expect(last(3), album, reason: 'premise');
      // The node has the first two and dates the first as it takes it; the third
      // waits for its turn.
      c.invalidate(fileTransferProvider);
      c.read(fileTransferProvider.notifier).queueSend('c', 'c.png');
      final at = DateTime.now().millisecondsSinceEpoch + 5000;
      final seconds = (at - _t0) / 1000;
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.messageSent(
              toPeer: _peer, messageId: 'a', timestamp: at));
      await _settle(tester);
      await chats.loadHistory(_peer);
      expect(last(3), album, reason: 'dated by its event');
      _db.put(_db.row(seconds + 1, 'a', file: 'fa', mine: true));
      await chats.loadHistory(_peer);
      expect(last(3), album, reason: 'dated by its row');
      _db.put(_db.row(seconds + 2, 'b', file: 'fb', mine: true));
      await chats.loadHistory(_peer);
      expect(last(3), album);
    });

    _test('no read marker names a card nobody else knows', (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      final unread = c.read(unreadProvider.notifier);
      for (final kind in _Card.values) {
        _putCard(c, 460, kind);
        final chats = c.read(chatProvider.notifier);
        chats.state = {
          _peer: [..._rows(c).skip(1), _rows(c).first]
        };
        await unread.markDmSeen(_peer, 'card');
        // The node has an ordinary file: it counts as sent until it is refused.
        expect(_db.seen, kind == _Card.onItsWay ? 'card' : 'm449',
            reason: kind.label);
        await unread.markDmSeen(_peer, 'm449');
        chats.state = {
          _peer: [
            for (final m in _rows(c))
              if (m.messageId != 'card') m
          ]
        };
        _db.forgetLarge();
        c.invalidate(unsentFilesProvider);
        c.invalidate(fileTransferProvider);
      }
    });

    _test('nor beside its card when the node dates the post before it',
        (tester) async {
      _db.fill(0, 450);
      final c = await _open(tester);
      // Our clock was set back between the pick and the send.
      _putCard(c, 460, _Card.onItsWay);
      _db.put(_db.row(40.5, 'card', file: 'f1', mine: true));
      await _toTop(c);
      expect(_ids(c), [for (final r in _db.rows) r.messageId]);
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

    /// The same for a window that ends before the newest post.
    void nothingInside(ProviderContainer c) {
      final have = ids(c);
      final from = _db.rows.indexWhere((r) => r.messageId == have.first);
      expect(have, [
        for (final r in _db.rows.skip(from).take(have.length)) r.messageId
      ]);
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

    // Reads that may reach above the rows in memory: one made before the late post
    // was stored lacks it.
    for (final (what, read) in <(String, Future<Object> Function(ChannelChatNotifier))>[
      ('the newest rows', (n) => n.loadHistory(kServerId1, kChannelId1, sync: false)),
      ('a jump', (n) => n.jumpTo(kServerId1, kChannelId1, 'm50')),
      ('the oldest rows', (n) => n.jumpToOldest(kServerId1, kChannelId1)),
    ]) {
      _test('one that lands during a read of $what is in it', (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        // Most of the newest page was deleted: a read of it reaches further up.
        if (what == 'the newest rows') _db.rows.removeRange(300, 440);
        final gate = _db.gate = _db.newestGate = Completer();
        final reading = read(c.read(channelChatProvider.notifier));
        await _settle(tester);
        final at = what == 'the newest rows' ? 200.5 : 40.5;
        await arrives(tester, c, _db.row(at, 'late'));
        expect(unread(c), 1, reason: 'premise: it was refused');
        _db.gate = _db.newestGate = null;
        gate.complete();
        await reading;
        await _settle(tester);
        expect(ids(c), contains('late'));
        if (what != 'the newest rows') nothingInside(c);
      });
    }

    _test('late ones landing during a sync keep nothing of it back',
        (tester) async {
      _db.fill(0, 600);
      final c = await open(tester);
      _db.fill(600, 610);
      var late = 0;
      _db.onChannelPage = () {
        if (late == 5) return;
        final r = _db.row(late + 0.5, 'late${late++}');
        _db.put(r);
        c.read(channelChatProvider.notifier).receiveMessage(kServerId1,
            kChannelId1, _peer, r.text, r.timestamp, r.messageId!, '');
      };
      await synced(c);
      expect(late, greaterThan(0), reason: 'premise');
      expect(ids(c).last, 'm609');
      nothingSkipped(c);
    });

    _test('a sync knows of the late one that landed as it ended', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      // Nothing is stored above the rows held any more, until the late one is.
      _db.rows.removeRange(0, 250);
      var gate = _db.gate = Completer<void>();
      final merge = synced(c);
      // Its reads up and down the range, then the one above it.
      for (var i = 0; i < 2; i++) {
        await _settle(tester);
        final done = gate;
        gate = _db.gate = Completer<void>();
        done.complete();
      }
      await _settle(tester);
      await arrives(tester, c, _db.row(40.5, 'late'));
      _db.gate = null;
      gate.complete();
      await merge;
      await arrives(tester, c, _db.row(30.5, 'later'));
      nothingSkipped(c);
      await toTop(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId]);
    });

    _test('one that lands during a sync of a channel that held only a card',
        (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      _putCard(c, 40.5, _Card.notSent, dm: false, alone: true);
      final gate = _db.newestGate = Completer();
      final merge = synced(c);
      await _settle(tester);
      await arrives(tester, c, _db.row(450, 'm450'));
      await arrives(tester, c, _db.row(300.5, 'late'));
      expect(ids(c), isNot(contains('late')), reason: 'premise');
      _db.newestGate = null;
      gate.complete();
      await merge;
      await toTop(c);
      expect(ids(c).toSet(), {'card', for (final r in _db.rows) r.messageId});
    });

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

    /// What the node says when posts of a sync landed.
    Future<void> landed(WidgetTester tester, ProviderContainer c, int n) async {
      c.read(eventStreamProvider.notifier).debugDispatch(
          NetworkEvent.messageSyncCompleted(
              serverId: kServerId1, newMessageCount: n));
      await _settle(tester);
    }

    _test('a catch-up that lands newest first leaves no hole', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      _db.fill(2550, 2650);
      await landed(tester, c, 100);
      nothingSkipped(c);
      for (var top = 2550; top > 450; top -= 300) {
        _db.fill(top - 300, top);
        await landed(tester, c, 300);
        nothingSkipped(c);
      }
      await toTop(c);
      nothingSkipped(c);
    });

    for (final (last, at) in [
      ('m449', null),
      ('a card not sent', 900),
      ('a post from a clock behind', 300.5)
    ]) {
      _test('nor one of more posts than are held, landing at once under $last',
          (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        if (last.startsWith('a post')) {
          await arrives(tester, c, _db.row(at!, 'behind'));
        } else if (at != null) {
          _putCard(c, at, _Card.notSent, dm: false);
          final rows = c.read(channelChatProvider)[_channelKey]!;
          c.read(channelChatProvider.notifier).state = {
            _channelKey: [...rows.skip(1), rows.first]
          };
        }
        c.read(channelChatProvider.notifier).paneOpened(
            kServerId1, kChannelId1,
            reader: () => c.read(channelChatProvider)[_channelKey]!.last.messageId);
        _db.fill(450, 3000);
        await landed(tester, c, 2550);
        expect(ids(c), [for (var i = 2800; i < 3000; i++) 'm$i'],
            reason: 'someone at the newest post stays there');
        await arrives(tester, c, _db.row(3000, 'm3000'));
        nothingSkipped(c);
        await toTop(c);
        ids(c).contains('card')
            ? expect(ids(c), hasLength(2002))
            : nothingSkipped(c);
      });
    }

    // Rows a peek shows are older than every one held, and no row of ours.
    for (final (held, landing) in [(450, 2550), (1450, 300)]) {
      _test('someone reading peeked rows keeps them when $landing posts land',
          (tester) async {
        _db.fill(0, held);
        final c = await open(tester);
        await toTop(c);
        final chats = c.read(channelChatProvider.notifier)
          ..paneOpened(kServerId1, kChannelId1, reader: () => 'peeked');
        final reset = c.read(channelWindowProvider)[_channelKey]!.resetSeq;
        _db.fill(held, held + landing);
        await landed(tester, c, landing);
        expect(ids(c).first, 'm0', reason: 'the peeked rows stand above it');
        nothingInside(c);
        expect(c.read(channelWindowProvider)[_channelKey]!.resetSeq, reset);
        expect(chats.latestIdOf(kServerId1, kChannelId1),
            'm${held + landing - 1}');
      });
    }

    for (final peeking in [false, true]) {
      _test(
          'a sync lets ${peeking ? 'a reader of peeked rows' : 'a reader'} read '
          'on above the top', (tester) async {
        _db.fill(100, 450);
        final c = await open(tester);
        await toTop(c);
        ChannelWindow window() =>
            c.read(channelWindowProvider)[_channelKey]!;
        expect(window().olderDone, isTrue, reason: 'premise');
        if (peeking) {
          c.read(channelChatProvider.notifier).paneOpened(
              kServerId1, kChannelId1,
              reader: () => 'peeked');
        }
        await synced(c);
        // Past the top already, or the top is to be reached again.
        expect(window().olderDone, peeking);
        _db.rows.insertAll(
            0, [for (var i = 0; i < 100; i++) _db.row(i, 'm$i')]);
        await synced(c);
        expect(window().olderDone, isFalse);
        await toTop(c);
        expect(ids(c), [for (final r in _db.rows) r.messageId]);
      });
    }

    _test('nor for someone reading further up', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      final chats = c.read(channelChatProvider.notifier)
        ..paneOpened(kServerId1, kChannelId1, reader: () => 'm300');
      _db.fill(450, 3000);
      await landed(tester, c, 2550);
      expect(ids(c).first, 'm250');
      expect(chats.latestIdOf(kServerId1, kChannelId1), 'm2999');
      await arrives(tester, c, _db.row(3000, 'm3000'));
      nothingInside(c);
      for (var i = 0; i < 40; i++) {
        final n = ids(c).length;
        if (n > 1000) chats.trim(kServerId1, kChannelId1, n - 1000, n);
        if (await chats.loadNewer(kServerId1, kChannelId1) == 0) break;
      }
      await _settle(tester);
      nothingSkipped(c);
    });

    _test('a late one among the rows read leaves with its neighbours',
        (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      final chats = c.read(channelChatProvider.notifier);
      await toTop(c);
      await arrives(tester, c, _db.row(40.5, 'late'));
      chats.trim(kServerId1, kChannelId1, 300, ids(c).length);
      expect(ids(c), isNot(contains('late')));
      await toTop(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId]);
    });

    _test('a trim and a closing pane leave a card on its way', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      final chats = c.read(channelChatProvider.notifier);
      await toTop(c);
      _putCard(c, 40.5, _Card.onItsWay, dm: false);
      chats.trim(kServerId1, kChannelId1, 100, ids(c).length);
      expect(ids(c), ['card', for (var i = 100; i < 450; i++) 'm$i']);
      chats.paneClosed(kServerId1, kChannelId1);
      await _settle(tester);
      expect(ids(c), contains('card'));
      expect(ids(c), hasLength(lessThan(300)));
    });

    _test('its card follows the media budget too', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      await toTop(c);
      await arrives(tester, c, _db.row(40.5, 'late', file: 'f1'));
      _db.evictedAt = 1764000000000;
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.mediaEvicted(fileIds: ['f1']));
      await _settle(tester);
      expect(
          c
              .read(channelChatProvider)[_channelKey]!
              .singleWhere((m) => m.messageId == 'late')
              .fileAttachment!
              .isEvicted,
          isTrue);
    });

    for (final kind in _Card.inChannels) {
      final card = 'a card of a file ${kind.label}';
      Matcher everyRowAnd(String card) =>
          equals({card, for (final r in _db.rows) r.messageId});

      _test('$card is never read on from', (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        _putCard(c, 40.5, kind, dm: false);
        await toTop(c);
        expect(ids(c).toSet(), everyRowAnd('card'));
        expect(ids(c), hasLength(451));
        expect(ids(c).sublist(40, 43), ['m40', 'card', 'm41']);
      });

      _test('$card alone in memory hides nothing', (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        _putCard(c, 40.5, kind, dm: false, alone: true);
        await toTop(c);
        expect(ids(c).toSet(), everyRowAnd('card'));
      });

      _test('$card is not how far up a merge reads', (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        _putCard(c, 40.5, kind, dm: false);
        await synced(c);
        expect(ids(c).where((id) => id != 'card').first, 'm250');
        await toTop(c);
        expect(ids(c).toSet(), everyRowAnd('card'));
      });

      _test('$card is no end to read down from', (tester) async {
        _db.fill(0, 450);
        final c = await open(tester);
        final chats = c.read(channelChatProvider.notifier);
        // The newest rows let go, and a card dated after every post.
        chats.trim(kServerId1, kChannelId1, 0, 100);
        _putCard(c, 900, kind, dm: false);
        while (await chats.loadNewer(kServerId1, kChannelId1) > 0) {}
        await _settle(tester);
        expect(ids(c).toSet(),
            {'card', for (final r in _db.rows.skip(250)) r.messageId});
      });
    }

    _test('a card of a file on its way stays', (tester) async {
      _db.fill(0, 1450);
      final c = await open(tester);
      final chats = c.read(channelChatProvider.notifier);
      _putCard(c, 40.5, _Card.onItsWay, dm: false);
      _db.fill(1450, 1750);
      // A file landing, the end of a sync and a pane opening each read again.
      await chats.loadHistory(kServerId1, kChannelId1, sync: false);
      expect(ids(c), contains('card'));
      await synced(c);
      expect(ids(c), contains('card'));
      while (ids(c).length < 1400) {
        await chats.loadOlder(kServerId1, kChannelId1);
      }
      await synced(c);
      expect(ids(c), contains('card'), reason: 'the merge let the top rows go');
      await chats.loadHistory(kServerId1, kChannelId1,
          reopen: true, sync: false);
      expect(ids(c), ['card', for (var i = 1550; i < 1750; i++) 'm$i']);
      await toTop(c);
      expect(ids(c).sublist(39, 43), ['m39', 'm40', 'card', 'm41']);
    });

    for (final how in ['a trim', 'a merge']) {
      _test('one not sent waits for its page after $how', (tester) async {
        _db.fill(0, 1450);
        final c = await open(tester);
        final chats = c.read(channelChatProvider.notifier);
        await toTop(c);
        c.read(unsentFilesProvider.notifier).state = {
          'card': _unsentAt(40.5, dm: false)
        };
        chats.showUnsent({(kServerId1, kChannelId1)});
        expect(ids(c).sublist(40, 43), ['m40', 'card', 'm41'],
            reason: 'premise');
        // The merge reads a thousand rows above the bottom and lets go the rest.
        how == 'a trim'
            ? chats.trim(kServerId1, kChannelId1, 450, ids(c).length)
            : await synced(c);
        expect(ids(c), isNot(contains('card')));
        await toTop(c);
        expect(ids(c).sublist(40, 43), ['m40', 'card', 'm41']);
      });
    }

    _test('its post takes its place', (tester) async {
      _db.fill(0, 450);
      final c = await open(tester);
      _putCard(c, 40.5, _Card.onItsWay, dm: false);
      _db
        ..put(_db.row(40.5, 'card', file: 'f1', mine: true))
        ..cards.add('f1');
      c.read(eventStreamProvider.notifier).debugDispatch(
          const NetworkEvent.fileCompleted(fileId: 'f1', diskPath: '/f1'));
      await _settle(tester);
      await toTop(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId]);
      expect(
          c
              .read(channelChatProvider)['$kServerId1:$kChannelId1']!
              .singleWhere((m) => m.messageId == 'card')
              .fileAttachment
              ?.fileId,
          'f1');
    });

    _test('posts landing in a channel that held only such a card show',
        (tester) async {
      final c = await open(tester);
      _putCard(c, 100, _Card.notSent, dm: false);
      _db.fill(0, 30);
      await synced(c);
      expect(ids(c), [for (final r in _db.rows) r.messageId, 'card']);
    });
  });
}
