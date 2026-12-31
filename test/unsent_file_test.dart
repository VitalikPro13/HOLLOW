/// A file the node refuses to send leaves a card that says so, in a DM and in a
/// channel, now and after a restart, until it is sent again or deleted. Nobody
/// else ever heard of it, so nothing may treat it as a post.
library;

import 'dart:async';
import 'dart:convert';
import 'dart:io';
import 'dart:math';

import 'package:flutter/foundation.dart';
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_rust_bridge/flutter_rust_bridge.dart'
    show AnyhowException;
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/file_send_limit.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/hollow_data_dir.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/models/file_attachment.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/core/providers/unsent_files_provider.dart';
import 'package:hollow/src/core/services/picked_copies.dart';
import 'package:hollow/src/core/services/stored_picks.dart';
import 'package:hollow/src/core/services/video_thumbnail_service.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/chat/file_card_status.dart';
import 'package:path/path.dart' as p;

import 'helpers/large_send_rows.dart';
import 'helpers/test_app.dart';

const _friend = 'friend';
const _sid = 'server';
const _cid = 'channel';
const _t0 = 1700000000000;

/// This device's store and node, as far as a send touches them. Everything else
/// stays pending.
class _Api with LargeSendRows implements RustLibApi {
  final settings = <String, String>{};
  final sent = <Map<String, Object?>>[];
  final vaulted = <String>[];
  final deletes = <String>[];
  final markers = <String, String>{};
  var dm = <storage_api.StoredMessage>[];
  var channel = <storage_api.StoredChannelMessage>[];

  /// Thrown by the next sends; null = the node reads and sends the file.
  Object? refusal;

  /// Holds every send open until completed.
  Completer<bool>? hold;

  Object? vaultRefusal;

  /// While set, every setting read waits for it.
  Completer<void>? gate;
  var _minted = 0;

  @override
  Future<bool> crateApiNetworkSendFile({
    String? peerId,
    String? serverId,
    String? channelId,
    required String filePath,
    required String messageId,
    required String messageText,
    dynamic vthumb,
    int? overrideWidth,
    int? overrideHeight,
    bool? isVoice,
    dynamic posterBytes,
    String? album,
  }) async {
    sent.add({
      'peer': peerId,
      'sid': serverId,
      'cid': channelId,
      'path': filePath,
      'mid': messageId,
      'text': messageText,
      'voice': isVoice,
      'album': album,
    });
    if (hold case final h?) return h.future;
    if (refusal case final why?) throw why;
    return !takeLarge(
        peer: peerId, mid: messageId, path: filePath, text: messageText, album: album);
  }

  @override
  bool postStored(String messageId) => dm.any((m) => m.messageId == messageId);

  @override
  Future<String> crateApiCrdtVaultUploadFile({
    required String serverId,
    required String channelId,
    required String filePath,
    required String messageId,
  }) async {
    vaulted.add(filePath);
    if (vaultRefusal case final why?) throw why;
    return 'cid';
  }

  @override
  Future<Uint8List> crateApiAtRestReadAtRest({required String path}) async =>
      File(path).readAsBytesSync();

  @override
  Future<void> crateApiAtRestWriteAtRest(
          {required String path, required List<int> bytes}) async =>
      File(path)
        ..createSync(recursive: true)
        ..writeAsBytesSync([...utf8.encode('SEALED:'), ...bytes]);

  @override
  Future<BigInt> crateApiAtRestAtRestPlaintextLen(
          {required String path}) async =>
      BigInt.from(File(path).lengthSync() - 'SEALED:'.length);

  @override
  Future<void> crateApiAtRestRemoveAtRest({required String path}) async {
    if (File(path).existsSync()) File(path).deleteSync();
  }

  @override
  Future<storage_api.ClearedMessages> crateApiStorageClearServerMessages(
          {String? serverId}) async =>
      throw 'database is locked';

  @override
  String crateApiNetworkMintDmMessageId({required String peerId}) =>
      'again${++_minted}';

  @override
  String crateApiNetworkMintChannelMessageId(
          {required String serverId, required String channelId}) =>
      'again${++_minted}';

  @override
  Future<void> crateApiNetworkDeleteDmMessage(
      {required String peerId, required String messageId}) async {
    deletes.add(messageId);
  }

  @override
  Future<void> crateApiNetworkDeleteChannelMessage(
      {required String serverId,
      required String channelId,
      required String messageId}) async {
    deletes.add(messageId);
  }

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    await gate?.future;
    return settings[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    settings[key] = value;
    if (key.startsWith('seen:')) markers[key] = value;
  }

  @override
  Future<void> crateApiNetworkRequestChannelSync(
      {required String serverId, required String channelId}) async {}

  @override
  Future<void> crateApiNetworkRequestOlderChannelHistory(
      {required String serverId, required String channelId}) async {}

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      dm.sublist(max(0, dm.length - limit));

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessagesBefore(
      {required String peerId,
      required int beforeTs,
      String? beforeMid,
      required int limit}) async {
    final older = [for (final m in dm) if (m.timestamp < beforeTs) m];
    return older.sublist(max(0, older.length - limit));
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          channel.sublist(max(0, channel.length - limit));

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
          {required String serverId,
          required String channelId,
          required int beforeTs,
          String? beforeMid,
          required int limit}) async {
    final older = [for (final m in channel) if (m.timestamp < beforeTs) m];
    return older.sublist(max(0, older.length - limit));
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

storage_api.StoredMessage _dmRow(int i, {bool mine = false, int after = 0}) =>
    storage_api.StoredMessage(
      id: i,
      peerId: _friend,
      text: 'm$i',
      isMine: mine,
      timestamp: _t0 + after + i * 1000,
      messageId: 'mid$i',
    );

storage_api.StoredChannelMessage _chRow(int i,
        {bool mine = false, int after = 0}) =>
    storage_api.StoredChannelMessage(
      id: i,
      serverId: _sid,
      channelId: _cid,
      senderId: mine ? 'me' : 'someone',
      text: 'm$i',
      isMine: mine,
      timestamp: _t0 + after + i * 1000,
      messageId: 'mid$i',
    );

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  late Directory dir;
  late ProviderContainer c;
  final kept = p.join(hollowDataDir, 'files', 'unsent');

  var members = const <crdt_api.MemberFfi>[];

  /// The app as a launch finds it: the store is what the last run left.
  ProviderContainer launch() => ProviderContainer(overrides: [
        ...hollowTestOverrides(extra: [
          chatProvider.overrideWith(ChatNotifier.new),
          channelChatProvider.overrideWith(ChannelChatNotifier.new),
          unreadProvider.overrideWith(UnreadNotifier.new),
          serverMembersProvider(_sid).overrideWith((_) async => members),
        ]),
      ]);

  setUpAll(() => RustLib.initMock(api: api));
  setUp(() {
    dir = Directory.systemTemp.createTempSync('hollow_unsent');
    api
      ..settings.clear()
      ..sent.clear()
      ..vaulted.clear()
      ..deletes.clear()
      ..markers.clear()
      ..dm = []
      ..channel = []
      ..refusal = null
      ..hold = null
      ..vaultRefusal = null
      ..gate = null
      ..forgetLarge();
    c = launch();
  });
  tearDown(() {
    c.dispose();
    try {
      dir.deleteSync(recursive: true);
    } catch (_) {}
  });

  Future<void> settle() async {
    for (var i = 0; i < 20; i++) {
      await Future<void>.delayed(Duration.zero);
    }
  }

  /// [settle] counts turns of the event loop; real file work may take more of them.
  Future<void> gone(String path) async {
    for (var i = 0; i < 500 && File(path).existsSync(); i++) {
      await Future<void>.delayed(const Duration(milliseconds: 10));
    }
  }

  String file(String name, [String text = 'x']) =>
      (File(p.join(dir.path, name))..writeAsStringSync(text)).path;

  /// What a composer does: the card first, then the send.
  Future<bool> send(String path,
      {bool channel = false,
      String mid = 'm1',
      String text = 'look',
      String? album,
      bool voice = false,
      bool viaNode = false,
      int members = 0}) {
    final name = voice ? 'Voice message.ogg' : p.basename(path);
    final ext = name.split('.').last;
    if (channel) {
      c.read(channelChatProvider.notifier).addFileMessage(
          _sid, _cid, mid, name, 1, ext, false, path,
          text: text, albumId: album);
    } else {
      c.read(chatProvider.notifier).addFileMessage(
          _friend, mid, name, 1, ext, false, path,
          text: text, albumId: album);
    }
    return c.read(fileTransferProvider.notifier).sendFile(
          peerId: channel ? null : _friend,
          serverId: channel ? _sid : null,
          channelId: channel ? _cid : null,
          filePath: path,
          messageId: mid,
          messageText: text,
          memberCount: members,
          isVoice: voice,
          album: album,
          viaNode: viaNode,
          name: name,
        );
  }

  /// A file over the send limit, which costs no space.
  String bigFile(String name, {String? at}) {
    final path = p.join(at ?? dir.path, name);
    File(path).openSync(mode: FileMode.write)
      ..truncateSync(kMaxFileSendBytes + 1)
      ..closeSync();
    return path;
  }

  List<String?> ids({bool channel = false}) => channel
      ? [
          for (final m in c.read(channelChatProvider)['$_sid:$_cid'] ?? const [])
            m.messageId as String?
        ]
      : [
          for (final m in c.read(chatProvider)[_friend] ?? const [])
            m.messageId as String?
        ];

  Future<bool> open({bool channel = false}) => channel
      ? c.read(channelChatProvider.notifier).loadHistory(_sid, _cid, reopen: true)
      : c.read(chatProvider.notifier).loadHistory(_friend);

  for (final channel in [false, true]) {
    group(channel ? 'in a channel' : 'in a DM', () {
      test('a refused file is kept as not sent, through a restart', () async {
        api
          ..dm = [_dmRow(1)]
          ..channel = [_chRow(1)]
          ..refusal = AnyhowException(kRefusedDetails);
        final path = file('scan.pdf');
        expect(await send(path, channel: channel), isFalse,
            reason: 'the caller keeps the file');
        expect(c.read(unsentFilesProvider)['m1']?.error, kRefusedDetails);
        await settle();

        c.dispose();
        c = launch();
        expect(await open(channel: channel), isTrue);
        await settle();
        expect(ids(channel: channel), ['mid1', 'm1']);
        final FileAttachment? card = channel
            ? c.read(channelChatProvider)['$_sid:$_cid']!.last.fileAttachment
            : c.read(chatProvider)[_friend]!.last.fileAttachment;
        expect(card?.diskPath, path);
        expect(card?.fileName, 'scan.pdf');
        expect(c.read(unsentFilesProvider).keys, ['m1']);
      });

      test('it shows in a conversation with nothing stored', () async {
        api.refusal = AnyhowException(kRefusedRead);
        await send(file('a.txt'), channel: channel);
        await settle();
        c.dispose();
        c = launch();
        if (channel) {
          c.read(channelChatProvider.notifier).paneOpened(_sid, _cid);
        }
        await open(channel: channel);
        await settle();
        expect(ids(channel: channel), ['m1']);
      });

      for (final empty in [false, true]) {
        test('it joins ${empty ? 'an empty' : 'the'} conversation when its list '
            'is read last', () async {
          if (!empty) {
            api
              ..dm = [_dmRow(1)]
              ..channel = [_chRow(1)];
          }
          api.refusal = AnyhowException(kRefusedRead);
          await send(file('a.txt'), channel: channel);
          await settle();
          c.dispose();
          c = launch();
          api.gate = Completer<void>();
          if (channel) {
            c.read(channelChatProvider.notifier).paneOpened(_sid, _cid);
          }
          expect(await open(channel: channel), isTrue,
              reason: 'the history never waits for it');
          await settle();
          expect(ids(channel: channel), [if (!empty) 'mid1']);
          api.gate!.complete();
          await settle();
          expect(ids(channel: channel), [if (!empty) 'mid1', 'm1']);
        });
      }

      test('a refusal told only by the event counts the same', () async {
        await send(file('photo.png'), channel: channel);
        expect(c.read(unsentFilesProvider), isEmpty);
        c.read(fileTransferProvider.notifier).onFileFailed('m1', kRefusedImage);
        expect(c.read(unsentFilesProvider)['m1']?.error, kRefusedImage);
      });

      test('deleting the card tells nobody and lasts', () async {
        api.refusal = AnyhowException(kRefusedRead);
        final path = file('a.txt');
        await send(path, channel: channel);
        await (channel
            ? c.read(channelChatProvider.notifier).deleteMessage(_sid, _cid, 'm1')
            : c.read(chatProvider.notifier).deleteMessage(_friend, 'm1'));
        await settle();
        expect(api.deletes, isEmpty, reason: 'there is no post to delete');
        expect(ids(channel: channel), isEmpty);
        expect(File(path).existsSync(), isTrue, reason: "the person's own file");
        c.dispose();
        c = launch();
        await open(channel: channel);
        await settle();
        expect(ids(channel: channel), isEmpty);
      });

      test('Try again sends the same file, caption and album under a new id',
          () async {
        api.refusal = AnyhowException('Slow mode is on. Wait 9s before sending again');
        final path = file('a.txt');
        await send(path, channel: channel, album: 'album-1');
        api.refusal = null;
        await c.read(unsentFilesProvider.notifier).sendAgain('m1');
        final first = api.sent.first, again = api.sent.last;
        expect(api.sent, hasLength(2));
        expect(again['mid'], isNot('m1'));
        for (final key in ['peer', 'sid', 'cid', 'path', 'text', 'album']) {
          expect(again[key], first[key], reason: key);
        }
        expect(ids(channel: channel), [again['mid']],
            reason: 'one card, the new one');
        expect(c.read(unsentFilesProvider), isEmpty);
        await settle();
        expect(jsonDecode(api.settings[kUnsentFilesKey]!), isEmpty);
        expect(File(path).existsSync(), isTrue);
      });

      test('a second press while it goes out sends it once', () async {
        api.refusal = AnyhowException(kRefusedRead);
        await send(file('a.txt'), channel: channel);
        api.refusal = null;
        final unsent = c.read(unsentFilesProvider.notifier);
        await Future.wait([unsent.sendAgain('m1'), unsent.sendAgain('m1')]);
        expect(api.sent, hasLength(2));
      });

      test('an old one waits for the page it belongs to', () async {
        // Sent between rows 10 and 11; the first page holds the newest 200.
        api
          ..dm = [for (var i = 0; i < 250; i++) _dmRow(i)]
          ..channel = [for (var i = 0; i < 250; i++) _chRow(i)]
          ..settings[kUnsentFilesKey] = jsonEncode([
            UnsentFile(
              messageId: 'old',
              peerId: channel ? null : _friend,
              serverId: channel ? _sid : null,
              channelId: channel ? _cid : null,
              path: '/gone.txt',
              name: 'gone.txt',
              sizeBytes: 1,
              atMs: _t0 + 10500,
              error: kRefusedRead,
            ).toJson()
          ]);
        await open(channel: channel);
        await settle();
        final before = ids(channel: channel);
        expect(before, isNot(contains('old')),
            reason: 'a scroll-up would page from it past the rows between');
        if (channel) {
          while (await c.read(channelChatProvider.notifier).loadOlder(_sid, _cid) > 0) {}
        } else {
          while (await c.read(chatProvider.notifier).loadOlder(_friend) > 0) {}
        }
        final all = ids(channel: channel);
        expect(all, hasLength(251));
        expect(all.sublist(10, 13), ['mid10', 'old', 'mid11']);
        // A reload keeps it out again instead of leaving it on top.
        await open(channel: channel);
        await settle();
        expect(ids(channel: channel).first, isNot('old'));
      });

      test('one scrolled up to stays through a reload', () async {
        api
          ..dm = [for (var i = 0; i < 250; i++) _dmRow(i)]
          ..channel = [for (var i = 0; i < 250; i++) _chRow(i)]
          ..settings[kUnsentFilesKey] = jsonEncode([
            UnsentFile(
              messageId: 'old',
              peerId: channel ? null : _friend,
              serverId: channel ? _sid : null,
              channelId: channel ? _cid : null,
              path: '/gone.txt',
              name: 'gone.txt',
              sizeBytes: 1,
              atMs: _t0 + 10500,
              error: kRefusedRead,
            ).toJson()
          ]);
        await open(channel: channel);
        await settle();
        if (channel) {
          while (await c.read(channelChatProvider.notifier).loadOlder(_sid, _cid) > 0) {}
        } else {
          while (await c.read(chatProvider.notifier).loadOlder(_friend) > 0) {}
        }
        // What a file landing does.
        channel
            ? await c.read(channelChatProvider.notifier).loadHistory(_sid, _cid)
            : await open();
        await settle();
        expect(ids(channel: channel).sublist(10, 13), ['mid10', 'old', 'mid11']);
      });

      test('one alone in memory never hides what arrived since', () async {
        api.refusal = AnyhowException(kRefusedRead);
        if (channel) c.read(channelChatProvider.notifier).paneOpened(_sid, _cid);
        await open(channel: channel);
        await send(file('a.txt'), channel: channel);
        expect(ids(channel: channel), ['m1']);
        final later = DateTime.now().millisecondsSinceEpoch + 1000 - _t0;
        api
          ..dm = [for (var i = 0; i < 250; i++) _dmRow(i, after: later)]
          ..channel = [for (var i = 0; i < 250; i++) _chRow(i, after: later)];
        final chats = c.read(channelChatProvider.notifier);
        channel ? await chats.loadHistory(_sid, _cid) : await open();
        await settle();
        if (channel) {
          while (await chats.loadOlder(_sid, _cid) > 0) {}
        } else {
          while (await c.read(chatProvider.notifier).loadOlder(_friend) > 0) {}
        }
        expect(ids(channel: channel), ['m1', for (var i = 0; i < 250; i++) 'mid$i']);
      });

      test('one deleted while its photo converts stays deleted', () async {
        await send(file('photo.png'), channel: channel);
        channel
            ? c.read(channelChatProvider.notifier).applyDelete(_sid, _cid, 'm1', 1)
            : c.read(chatProvider.notifier).applyDelete(_friend, 'm1', 1);
        c.read(fileTransferProvider.notifier).onFileFailed('m1', kRefusedImage);
        await settle();
        await open(channel: channel);
        await settle();
        expect(ids(channel: channel), isEmpty);
        expect(c.read(unsentFilesProvider), isEmpty);
      });

      test('an album keeps its order when a later part is refused', () async {
        await send(file('a.png'), channel: channel, album: 'al');
        channel
            ? c.read(channelChatProvider.notifier).addFileMessage(
                _sid, _cid, 'm2', 'b.png', 1, 'png', true, '/b.png',
                albumId: 'al')
            : c.read(chatProvider.notifier).addFileMessage(
                _friend, 'm2', 'b.png', 1, 'png', true, '/b.png',
                albumId: 'al');
        // The node stamps the first one after both cards were drawn.
        await Future<void>.delayed(const Duration(milliseconds: 20));
        final stamp = DateTime.now().millisecondsSinceEpoch;
        api
          ..dm = [
            storage_api.StoredMessage(
                id: 1, peerId: _friend, text: 'look', isMine: true,
                timestamp: stamp, messageId: 'm1', albumId: 'al'),
          ]
          ..channel = [
            storage_api.StoredChannelMessage(
                id: 1, serverId: _sid, channelId: _cid, senderId: 'me',
                text: 'look', isMine: true, timestamp: stamp,
                messageId: 'm1', albumId: 'al'),
          ];
        await Future<void>.delayed(const Duration(milliseconds: 5));
        api.refusal = AnyhowException(kRefusedDetails);
        await c.read(fileTransferProvider.notifier).sendFile(
            peerId: channel ? null : _friend,
            serverId: channel ? _sid : null,
            channelId: channel ? _cid : null,
            filePath: file('b.png'),
            messageId: 'm2',
            album: 'al',
            name: 'b.png');
        await (channel
            ? c.read(channelChatProvider.notifier).loadHistory(_sid, _cid)
            : open());
        await settle();
        expect(ids(channel: channel), ['m1', 'm2']);
      });

      test('an app killed during a second try still knows the file', () async {
        api.refusal = AnyhowException(kRefusedMuted);
        await send(file('a.txt'), channel: channel);
        await settle();
        api.hold = Completer<bool>();
        final again = c.read(unsentFilesProvider.notifier).sendAgain('m1');
        await settle();
        expect(ids(channel: channel), hasLength(1), reason: 'the new card alone');
        c.dispose();
        c = launch();
        if (channel) c.read(channelChatProvider.notifier).paneOpened(_sid, _cid);
        await open(channel: channel);
        await settle();
        expect(ids(channel: channel), ['m1']);
        unawaited(again.catchError((_) {}));
      });

      test('it never becomes the read marker', () async {
        api
          ..dm = [_dmRow(1), _dmRow(2)]
          ..channel = [_chRow(1), _chRow(2)]
          ..refusal = AnyhowException(kRefusedRead);
        await open(channel: channel);
        final unread = c.read(unreadProvider.notifier);
        Future<void> read(String id) => channel
            ? unread.markChannelSeen(_sid, _cid, id)
            : unread.markDmSeen(_friend, id);
        String? marker() => channel
            ? c.read(unreadProvider).channelLastSeen['$_sid:$_cid']
            : c.read(unreadProvider).dmLastSeen[_friend];

        // Marked read up to the card while the send was still under way.
        final sending = send(file('a.txt'), channel: channel);
        await read('m1');
        await sending;
        await settle();
        expect(marker(), 'mid2');
        await read('m1');
        expect(marker(), 'mid2');
      });
    });
  }

  test('a received file that fails is not one of ours', () {
    c.read(fileTransferProvider.notifier).onFileFailed('f' * 64, 'bad bytes');
    expect(c.read(unsentFilesProvider), isEmpty);
  });

  test('a file over the limit found only at the send says so on its card',
      () async {
    await expectLater(
        send(bigFile('big.bin')), throwsA(isA<FriendlyException>()));
    expect(notSentReason(c.read(unsentFilesProvider)['m1']!.error),
        'Files here can be up to 34 MB.');
  });

  test("a meeting's chat is never stored, so neither is its unsent file", () async {
    await c.read(unsentFilesProvider.notifier).add(const UnsentFile(
        messageId: 'm1', serverId: 'conf:1', channelId: 'c', path: '/a',
        name: 'a', sizeBytes: 1, atMs: 1));
    expect(c.read(unsentFilesProvider), hasLength(1));
    expect(api.settings, isNot(contains(kUnsentFilesKey)));
  });

  test('a refused file is not put in the vault', () async {
    api.refusal = AnyhowException(kRefusedMuted);
    await send(file('a.txt'), channel: true, members: 6);
    expect(api.vaulted, isEmpty);
  });

  test('a second try on a server of six goes in the vault, whose list is read '
      'only now', () async {
    members = [
      for (var i = 0; i < 6; i++)
        crdt_api.MemberFfi(
            peerId: 'p$i',
            displayName: '',
            role: 'member',
            nickname: '',
            twitchUsername: '',
            labels: const []),
    ];
    addTearDown(() => members = const []);
    api.refusal = AnyhowException(kRefusedMuted);
    final path = file('a.txt');
    await send(path, channel: true, members: 6);
    api.refusal = null;
    await c.read(unsentFilesProvider.notifier).sendAgain('m1');
    expect(api.vaulted, [path]);
  });

  test('a clear that failed forgets nothing', () async {
    api.refusal = AnyhowException(kRefusedMuted);
    await send(file('a.txt'), channel: true);
    await expectLater(
        c.read(storageActionsProvider).clearServerMessages(serverId: _sid),
        throwsA(anything));
    await settle();
    expect(c.read(unsentFilesProvider).keys, ['m1']);
    expect(jsonDecode(api.settings[kUnsentFilesKey]!), hasLength(1));
  });

  test('a file that was sent stays sent when another one fails', () async {
    await send(file('a.txt'));
    c.read(fileTransferProvider.notifier).onFileFailed('hf1:abc', 'x');
    expect(c.read(unsentFilesProvider), isEmpty);
  });

  test('a video the vault did not take is posted to nobody', () async {
    final frame = Uint8List.fromList([1, 2, 3]);
    VideoThumbnailService.debugNativeFrames = true;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel(VideoThumbnailService.nativeChannelName),
            (_) async => {'image': frame, 'width': 16, 'height': 9, 'durationMs': 5});
    addTearDown(() => VideoThumbnailService.debugNativeFrames = null);
    api.vaultRefusal = AnyhowException('$kRefusedSave: no space left');
    await send(file('clip.mp4'), channel: true, members: 6);
    expect(api.vaulted, hasLength(1));
    expect(api.sent, isEmpty);
    expect(c.read(unsentFilesProvider)['m1']?.error, startsWith(kRefusedSave));
    // A plain file is already out by then; the node keeps it for the members.
    await send(file('a.txt'), channel: true, members: 6, mid: 'm2');
    expect(api.sent, hasLength(1));
    expect(c.read(unsentFilesProvider).keys, ['m1']);
  });

  test('it starts no slow mode once its row leaves the window', () async {
    api.channel = [for (var i = 0; i < 5; i++) _chRow(i)];
    c.read(channelChatProvider.notifier).paneOpened(_sid, _cid);
    await open(channel: true);
    api.refusal = AnyhowException(kRefusedRead);
    await send(file('a.txt'), channel: true);
    c.read(channelChatProvider.notifier).trim(_sid, _cid, 0, 3);
    expect(c.read(channelChatProvider.notifier).newestOwnAt(_sid, _cid), isNull);
  });

  test('it starts no slow mode and is not the last word of a DM', () async {
    api
      ..dm = [_dmRow(1)]
      ..refusal = AnyhowException(kRefusedRead);
    await open();
    await send(file('a.txt'));
    await send(file('b.txt'), channel: true, mid: 'm2');
    expect(c.read(channelChatProvider.notifier).newestOwnAt(_sid, _cid), isNull);
    expect(c.read(lastDmMessageProvider)[_friend]?.messageId, 'mid1');
  });

  // A large send goes through our storage node, and the transfers follow it, not
  // the stored list; the person sees one kind of card.
  group('beside a large send', () {
    /// Large sends answer at once and fail by an event, minutes later.
    Future<void> sendLarge(String path,
        {String mid = 'big', String text = 'the film', String? album}) async {
      final why = api.refusal;
      api.refusal = null;
      await send(path, mid: mid, text: text, album: album, viaNode: true);
      api.refusal = why;
    }

    void fail(String mid, [String error = kRefusedNoSpace]) {
      api.settleLarge(mid, failed: error);
      c.read(fileTransferProvider.notifier).onFileFailed(mid, error);
    }

    test('a large file that was not sent is kept nowhere', () async {
      final temp = p.join(hollowDataDir, 'temp');
      Directory(temp).createSync(recursive: true);
      addTearDown(() {
        for (final d in [temp, kept]) {
          if (Directory(d).existsSync()) Directory(d).deleteSync(recursive: true);
        }
      });
      // Through the node, refused by the event and by the call; and one that no
      // node took, which is the list's.
      final film = bigFile('film.mkv', at: temp);
      await sendLarge(film);
      fail('big');
      api.refusal = AnyhowException('Node is not running');
      await send(film, mid: 'big2', viaNode: true);
      await settle();
      expect(c.read(unsentFilesProvider), isEmpty);
      expect(api.settings, isNot(contains(kUnsentFilesKey)));
      expect(c.read(notSentIdsProvider), {'big', 'big2'});
      await expectLater(send(bigFile('other.mkv', at: temp), mid: 'm1'),
          throwsA(isA<FriendlyException>()));
      await settle();
      expect(c.read(notSentIdsProvider), {'big', 'big2', 'm1'});
      await c.read(unsentFilesProvider.notifier).discard('m1');
      expect(c.read(notSentIdsProvider), {'big', 'big2'},
          reason: 'it no longer waits for its turn either');
      expect(Directory(kept).existsSync(), isFalse,
          reason: 'a second copy of a file this size');
      expect(File(film).existsSync(), isTrue);
    });

    test('one the node refuses at the call has its reason too', () async {
      api.refusal = AnyhowException(kRefusedCaption);
      await send(bigFile('film.mkv'), mid: 'big', viaNode: true);
      final error = c.read(fileTransferProvider)['big']!.error!;
      expect(notSentLine(error), "$kFileNotSent The message text is too long.");
      expect(canSendAgain(error), isFalse);
    });

    test('one Try again sends each its own way, once', () async {
      api.refusal = AnyhowException(kRefusedRead);
      final small = file('a.txt'), big = bigFile('film.mkv');
      await send(small, album: 'al');
      await sendLarge(big, album: 'al');
      fail('big');
      api
        ..refusal = null
        ..sent.clear();
      final unsent = c.read(unsentFilesProvider.notifier);
      await Future.wait([
        for (final id in ['m1', 'big', 'm1', 'big']) unsent.sendAgain(id),
      ]);
      expect([for (final s in api.sent) (s['path'], s['text'], s['album'])],
          unorderedEquals([(small, 'look', 'al'), (big, 'the film', 'al')]));
      expect(ids(), hasLength(2));
      expect(ids(), isNot(anyOf(contains('m1'), contains('big'))));
      final again = api.sent.firstWhere((s) => s['path'] == big)['mid'] as String;
      expect(c.read(notSentIdsProvider), {again});
      expect(c.read(fileTransferProvider.notifier).isPreparing(again), isTrue);
      await unsent.sendAgain('never');
      await unsent.sendAgain(again);
      expect(api.sent, hasLength(2), reason: 'this one is on its way');
    });

    test('one delete takes either, and tells nobody', () async {
      api.refusal = AnyhowException(kRefusedRead);
      await send(file('a.txt'));
      await sendLarge(bigFile('film.mkv'));
      fail('big');
      for (final id in ['m1', 'big']) {
        await c.read(chatProvider.notifier).deleteMessage(_friend, id);
      }
      expect(ids(), isEmpty);
      expect(api.deletes, isEmpty);
      expect(c.read(notSentIdsProvider), isEmpty);
    });

    test('neither is a read marker or the last word, from the press on',
        () async {
      api.dm = [_dmRow(1), _dmRow(2)];
      await open();
      final unread = c.read(unreadProvider.notifier);
      String? marker() => c.read(unreadProvider).dmLastSeen[_friend];
      String? last() => c.read(lastDmMessageProvider)[_friend]?.messageId;
      // What a composer does: the card, which the open chat marks read, first.
      final path = bigFile('film.mkv');
      c.read(chatProvider.notifier).addFileMessage(
          _friend, 'big', 'film.mkv', 1, 'mkv', false, path);
      await unread.markDmSeen(_friend, 'big');
      await sendLarge(path);
      await settle();
      expect(marker(), 'mid2', reason: 'its post does not exist for minutes');
      expect(last(), 'mid2', reason: 'and it says so nowhere else either');
      await unread.markDmSeen(_friend, 'big');
      expect(marker(), 'mid2');
      fail('big');
      await unread.markDmSeen(_friend, 'big');
      expect(marker(), 'mid2');
      expect(last(), 'mid2');
    });

    test('a scroll-up reads past it, and it keeps its place', () async {
      api.dm = [for (var i = 0; i < 10; i++) _dmRow(i)];
      await sendLarge(bigFile('film.mkv'));
      fail('big');
      final later = DateTime.now().millisecondsSinceEpoch + 1000 - _t0;
      api.dm = [
        ...api.dm,
        for (var i = 10; i < 260; i++) _dmRow(i, after: later),
      ];
      await open();
      final chats = c.read(chatProvider.notifier);
      while (await chats.loadOlder(_friend) > 0) {}
      final all = [
        for (var i = 0; i < 10; i++) 'mid$i',
        'big',
        for (var i = 10; i < 260; i++) 'mid$i',
      ];
      expect(ids(), all);
      await open();
      expect(ids(), all, reason: 'a reload shows it once, where it was');
    });

    test('both say it in the same words', () {
      for (final MapEntry(key: error, value: why) in {
        kRefusedNode: "Your storage box couldn't take this.",
        kRefusedNodeFriend: "Ada couldn't get this from your storage box.",
        kRefusedNoSpace: "This device didn't have enough free space.",
        kRefusedSourceChanged: 'The file changed before Hollow could send it.',
        kRefusedSourceGone: "Hollow can't find the file any more.",
        kRefusedTooOld: 'It waited for more than a day.',
        kRefusedInterrupted: 'Hollow kept closing before it was ready.',
        kRefusedTooBigToClean: tooBigToCleanReason(),
        kRefusedStore: notSentReason('$kRefusedSave: full'),
        '$kRefusedRead: gone': "Hollow couldn't open the file.",
        kRefusedDetails:
            "Hollow couldn't remove the location and camera details from it.",
      }.entries) {
        expect(notSentLine(error, friendName: () => 'Ada'), '$kFileNotSent $why');
        final film = UnsentFile(
            messageId: 'big', path: '/film.mkv', name: 'film.mkv',
            sizeBytes: 1, atMs: 0, error: error);
        expect(notSentCaption([film], friendName: () => 'Ada'),
            notSentLine(error, friendName: () => 'Ada'));
        expect(notSentCaption([film], named: true, friendName: () => 'Ada'),
            '"film.mkv" wasn\'t sent. $why');
        expect(notSentLine(error, name: 'film.mkv', friendName: () => 'Ada'),
            '"film.mkv" wasn\'t sent. $why',
            reason: 'the toast for one an earlier run left');
      }
    });
  });

  // The two stores after a restart, side by side in one chat.
  group('both kinds over a restart', () {
    late String temp;
    setUp(() {
      temp = p.join(hollowDataDir, 'temp');
      Directory(temp).createSync(recursive: true);
    });
    tearDown(() {
      for (final d in [temp, kept]) {
        if (Directory(d).existsSync()) Directory(d).deleteSync(recursive: true);
      }
    });

    Future<void> restart() async {
      await settle();
      c.dispose();
      api.large.keys.toList().forEach(api.settleLarge);
      c = launch();
      await open();
      await settle();
    }

    /// The node refuses [mid], a file only Hollow has a copy of.
    Future<void> refuse(String mid, {String? album, String text = 'look'}) async {
      api.refusal = AnyhowException(kRefusedRead);
      await send(file(p.join(temp, '$mid.ogg')), mid: mid, album: album, text: text);
      api.refusal = null;
      await settle();
    }

    Future<void> sendLarge(String mid, {String? album, String? failed}) async {
      await send(bigFile('$mid.mkv'), mid: mid, text: 'film $mid', album: album, viaNode: true);
      if (failed == null) return;
      api.settleLarge(mid, failed: failed);
      c.read(fileTransferProvider.notifier).onFileFailed(mid, failed);
    }

    List<ChatMessage> rows() => c.read(chatProvider)[_friend]!;

    test('an album of each kind reads right, and each is sent again once',
        () async {
      api.dm = [_dmRow(1)];
      await open();
      await send(file('sent.txt'), mid: 'sent', album: 'al', text: 'the trip');
      api.dm = [
        ...api.dm,
        storage_api.StoredMessage(
          id: 2,
          peerId: _friend,
          text: 'the trip',
          isMine: true,
          timestamp: DateTime.now().millisecondsSinceEpoch,
          messageId: 'sent',
          albumId: 'al',
        ),
      ];
      await refuse('small', album: 'al', text: '');
      await sendLarge('waits', album: 'al');
      await sendLarge('failed', album: 'al', failed: kRefusedTooOld);
      for (var launches = 0; launches < 2; launches++) {
        await restart();
        await open();
        await settle();
        expect(ids(), ['mid1', 'sent', 'small', 'waits', 'failed'],
            reason: 'each once, in the album as it was sent');
        expect([for (final m in rows().skip(1)) m.albumId], everyElement('al'));
        expect([for (final m in rows().skip(1)) m.text],
            ['the trip', '', 'film waits', 'film failed']);
        expect(c.read(notSentIdsProvider), {'small', 'waits', 'failed'});
        expect(c.read(unsentFilesProvider).keys, ['small'],
            reason: 'never one in both');
        expect(c.read(unsentFilesProvider)['small']!.error, kRefusedRead);
        final transfers = c.read(fileTransferProvider);
        expect(transfers.keys, unorderedEquals(['waits', 'failed']));
        expect(transfers['waits']!.waiting, isTrue);
        expect(transfers['failed']!.error, kRefusedTooOld);
      }

      final own = rows()[2].fileAttachment!.diskPath!;
      expect(File(own).existsSync(), isTrue);
      final big = rows()[4].fileAttachment!.diskPath!;
      api.sent.clear();
      final unsent = c.read(unsentFilesProvider.notifier);
      for (final id in ['small', 'failed']) {
        await unsent.sendAgain(id);
      }
      await settle();
      expect([for (final s in api.sent) (s['path'], s['text'], s['album'])],
          [(own, '', 'al'), (big, 'film failed', 'al')]);
      final again = api.sent.last['mid'] as String;
      expect(api.largeEnded, ['failed'], reason: 'only the large one had a row');
      expect(api.large.keys, ['waits', again]);
      expect(jsonDecode(api.settings[kUnsentFilesKey]!), isEmpty);
      expect(File(own).existsSync(), isFalse, reason: 'read, so its copy goes');
      await restart();
      expect(ids(), ['mid1', 'sent', 'waits', again]);
    });

    test('neither is a read marker, a page to read above, or the last word',
        () async {
      api.dm = [for (var i = 0; i < 10; i++) _dmRow(i)];
      await refuse('small');
      await sendLarge('waits');
      await sendLarge('failed', failed: kRefusedInterrupted);
      final later = DateTime.now().millisecondsSinceEpoch + 1000 - _t0;
      api.dm = [
        ...api.dm,
        for (var i = 10; i < 260; i++) _dmRow(i, after: later),
      ];
      await restart();
      expect(ids(), hasLength(202),
          reason: 'the newest page, and the two only Rust knows');
      final chats = c.read(chatProvider.notifier);
      while (await chats.loadOlder(_friend) > 0) {}
      final all = [
        for (var i = 0; i < 10; i++) 'mid$i',
        'small',
        'waits',
        'failed',
        for (var i = 10; i < 260; i++) 'mid$i',
      ];
      expect(ids(), all, reason: 'no stretch between them was skipped');
      await open();
      expect(ids(), all);

      // What the pane marks is the newest row it shows.
      api.dm = [for (var i = 0; i < 3; i++) _dmRow(i)];
      await restart();
      final unread = c.read(unreadProvider.notifier);
      for (final id in ['small', 'waits', 'failed']) {
        await unread.markDmSeen(_friend, id);
        expect(c.read(unreadProvider).dmLastSeen[_friend], 'mid2', reason: id);
      }
      expect(c.read(lastDmMessageProvider)[_friend]?.messageId, 'mid2');
    });

    test('each is deleted where it lives, and a stored one for the friend too',
        () async {
      api.dm = [_dmRow(1)];
      await refuse('small');
      for (final id in ['waits', 'posted']) {
        await sendLarge(id);
      }
      await sendLarge('failed', failed: kRefusedNoSpace);
      await restart();
      expect(ids(), ['mid1', 'small', 'waits', 'posted', 'failed']);
      final own = c.read(unsentFilesProvider)['small']!.path;
      // Stored a moment ago, and the chat has not heard of it.
      api.large.remove('posted');
      api.dm = [_dmRow(0), _dmRow(1), const storage_api.StoredMessage(
          id: 9, peerId: _friend, text: '', isMine: true, timestamp: _t0 + 5000,
          messageId: 'posted')];
      final chats = c.read(chatProvider.notifier);
      await chats.deleteMessage(_friend, 'small');
      expect(api.largeEnded, isEmpty, reason: 'Rust never had this one');
      expect(File(own).existsSync(), isFalse);
      for (final id in ['waits', 'failed']) {
        await chats.deleteMessage(_friend, id);
      }
      expect(api.largeEnded, ['waits', 'failed']);
      expect(api.deletes, isEmpty, reason: 'nobody ever had these');
      expect(ids(), ['mid1', 'posted']);
      await chats.deleteMessage(_friend, 'posted');
      expect(api.deletes, ['posted']);
      api.dm = [_dmRow(1)];
      await restart();
      expect(ids(), ['mid1']);
      expect(c.read(notSentIdsProvider), isEmpty);
    });

    test('one deleted while it waits for its turn leaves nothing in either',
        () async {
      final small = file('a.txt'), big = bigFile('film.mkv');
      final chats = c.read(chatProvider.notifier);
      final transfers = c.read(fileTransferProvider.notifier);
      for (final (id, path) in [('m1', small), ('big', big)]) {
        chats.addFileMessage(_friend, id, p.basename(path), 1, 'x', false, path);
        expect(c.read(notSentIdsProvider), {id});
        await chats.deleteMessage(_friend, id);
        api.refusal = AnyhowException(kRefusedRead);
        expect(
            await transfers.sendFile(
                peerId: _friend, filePath: path, messageId: id, viaNode: id == 'big'),
            isTrue,
            reason: 'nothing reads it, so a pick behind it may go');
      }
      await settle();
      expect(api.sent, isEmpty);
      expect(api.deletes, isEmpty);
      expect(c.read(notSentIdsProvider), isEmpty);
      expect(c.read(fileTransferProvider), isEmpty);
      expect(ids(), isEmpty);

      // Once the node was asked, only the node can say what became of it.
      api
        ..refusal = null
        ..hold = Completer<bool>();
      final sending = send(small, mid: 'm2');
      await settle();
      await chats.deleteMessage(_friend, 'm2');
      expect(api.deletes, ['m2']);
      api.hold!.complete(true);
      expect(await sending, isTrue);
    });
  });

  group("a file only Hollow has", () {
    late String temp;
    setUp(() {
      temp = p.join(hollowDataDir, 'temp');
      Directory(temp).createSync(recursive: true);
      api.refusal = AnyhowException('Slow mode is on. Wait 9s before sending again');
    });
    tearDown(() {
      for (final d in [temp, kept]) {
        if (Directory(d).existsSync()) Directory(d).deleteSync(recursive: true);
      }
    });

    String recording([String name = 'voice_1_2.ogg']) =>
        (File(p.join(temp, name))..writeAsStringSync('ogg')).path;
    String card({bool channel = false}) => (channel
            ? c.read(channelChatProvider)['$_sid:$_cid']!.last.fileAttachment
            : c.read(chatProvider)[_friend]!.last.fileAttachment)!
        .diskPath!;
    Future<void> relaunch() async {
      c.dispose();
      // What a node start does (Rust `wipe_temp_dir`).
      Directory(temp).deleteSync(recursive: true);
      c = launch();
      await open();
      await settle();
    }

    for (final channel in [false, true]) {
    test('is kept sealed, out of the folder a launch empties '
        '(${channel ? 'channel' : 'DM'})', () async {
      final from = recording();
      await send(from, voice: true, channel: channel);
      await settle();
      final at = c.read(unsentFilesProvider)['m1']!.path;
      expect(p.isWithin(kept, at), isTrue);
      expect(p.basename(at), 'voice_1_2.ogg',
          reason: 'Rust tells a voice note by its name');
      expect(File(at).readAsStringSync(), 'SEALED:ogg');
      expect(File(from).existsSync(), isFalse, reason: 'the recording in the clear');
      expect(card(channel: channel), at, reason: 'the card plays the kept copy');
    });
    }

    test('can be sent again after a restart, and then goes', () async {
      await send(recording(), voice: true);
      await settle();
      await relaunch();
      final at = c.read(unsentFilesProvider)['m1']!.path;
      expect(File(at).existsSync(), isTrue);
      expect(card(), at);
      api.refusal = null;
      await c.read(unsentFilesProvider.notifier).sendAgain('m1');
      expect(api.sent.last['path'], at);
      expect(api.sent.last['voice'], isTrue);
      expect(Directory(p.dirname(at)).existsSync(), isFalse);
      await settle();
      expect(jsonDecode(api.settings[kUnsentFilesKey]!), isEmpty);
    });

    test('is found when the data root moved', () async {
      await send(recording(), voice: true);
      await settle();
      final stored = (jsonDecode(api.settings[kUnsentFilesKey]!) as List).single;
      expect(p.isAbsolute((stored as Map)['path'] as String), isFalse);
    });

    test('stays through a second refusal', () async {
      await send(recording(), voice: true);
      await settle();
      final at = c.read(unsentFilesProvider)['m1']!.path;
      await c.read(unsentFilesProvider.notifier).sendAgain('m1');
      await settle();
      expect(c.read(unsentFilesProvider).values.single.path, at);
      expect(c.read(unsentFilesProvider).values.single.sizeBytes, 3,
          reason: "the recording's length, not the sealed file's");
      expect(File(at).existsSync(), isTrue);
    });

    test('goes with its card', () async {
      await send(recording(), voice: true);
      // Pressed while the copy is still being made.
      await c.read(unsentFilesProvider.notifier).discard('m1');
      await settle();
      expect(c.read(unsentFilesProvider), isEmpty);
      expect(Directory(temp).listSync(), isEmpty);
      expect(Directory(kept).listSync(), isEmpty);
    });

    test('goes with its server, also while it is being kept', () async {
      await send(recording(), voice: true, channel: true);
      c.read(serverListProvider.notifier).onServerDeleted(_sid);
      await settle();
      expect(Directory(temp).listSync(), isEmpty);
      expect(Directory(kept).listSync(), isEmpty);
    });

    test('goes at a later launch when no entry names it', () async {
      final orphan = File(p.join(kept, '1_0', 'voice_9_9.ogg'))
        ..createSync(recursive: true);
      await send(recording(), voice: true);
      await settle();
      await relaunch();
      await gone(orphan.path);
      expect(orphan.existsSync(), isFalse);
      expect(File(c.read(unsentFilesProvider)['m1']!.path).existsSync(), isTrue);
    });

    test("the person's own file is neither moved nor deleted", () async {
      final own = file('Voice message.ogg');
      await send(own, voice: true);
      await settle();
      expect(c.read(unsentFilesProvider)['m1']!.path, own);
      await c.read(unsentFilesProvider.notifier).discard('m1');
      expect(File(own).existsSync(), isTrue);
    });
  });

  test("a phone's picked copy is kept sealed until its card goes", () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    PickedCopies.debugIosTemp = dir;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (_) async => p.join(dir.path, 'docs'));
    try {
      api.refusal = AnyhowException(kRefusedRead);
      final pick = file('pick.pdf');
      await send(pick);
      await settle();
      await gone(pick);
      final at = c.read(unsentFilesProvider)['m1']!.path;
      expect(p.isWithin(kept, at), isTrue);
      expect(File(at).existsSync(), isTrue);
      expect(File(pick).existsSync(), isFalse, reason: 'the copy in the clear');
      await c.read(unsentFilesProvider.notifier).discard('m1');
      expect(File(at).existsSync(), isFalse);
    } finally {
      debugDefaultTargetPlatformOverride = null;
      PickedCopies.debugIosTemp = null;
    }
  }, skip: Platform.isWindows);

  test("a launch sweeps a phone's folders around what either kind needs",
      () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final tmp = Directory(p.join(dir.path, 'tmp'))..createSync();
    PickedCopies.debugIosTemp = tmp;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('plugins.flutter.io/path_provider'),
            (call) async => p.join(dir.path,
                call.method == 'getApplicationSupportDirectory' ? 'support' : 'docs'));
    try {
      await PickedCopies.markStoredPicksKept();
      String pick(String name) {
        Directory(p.join(tmp.path, name)).createSync();
        return p.join(tmp.path, name, '$name.mkv');
      }

      final small = pick('small'), film = pick('film'), stray = pick('stray');
      File(small).writeAsStringSync('x');
      api.refusal = AnyhowException(kRefusedRead);
      await send(small);
      await settle();
      api.refusal = null;
      bigFile('film.mkv', at: p.dirname(film));
      await PickedCopies.noteLargeSend('big', film);
      await send(film, mid: 'big', viaNode: true);
      final sealed = c.read(unsentFilesProvider)['m1']!.path;
      final orphan = File(p.join(kept, '1_0', 'old.pdf'))
        ..createSync(recursive: true);

      c.dispose();
      api.settleLarge('big');
      PickedCopies.debugForgetPicked();
      File(stray).writeAsStringSync('x');
      await sweepAtLaunch();
      await settleStoredPicks();
      c = launch();
      await open();
      await settle();
      expect(ids(), ['m1', 'big']);
      expect([small, stray, orphan.path].where((f) => File(f).existsSync()),
          isEmpty, reason: 'nothing names these');
      expect(File(film).existsSync(), isTrue, reason: 'its row reads it again');
      expect(File(sealed).existsSync(), isTrue);

      await c.read(chatProvider.notifier).deleteMessage(_friend, 'big');
      expect(File(film).existsSync(), isFalse);
      expect(File(sealed).existsSync(), isTrue, reason: "the other card's");
    } finally {
      debugDefaultTargetPlatformOverride = null;
      PickedCopies.debugIosTemp = null;
      if (Directory(kept).existsSync()) Directory(kept).deleteSync(recursive: true);
    }
  }, skip: Platform.isWindows);

  group('forgotten with', () {
    setUp(() async {
      api.refusal = AnyhowException(kRefusedRead);
      await send(file('a.txt'), channel: true);
      await send(file('b.txt'), mid: 'm2');
      await settle();
    });

    Future<void> gone() async {
      expect(c.read(unsentFilesProvider).keys, ['m2']);
      await settle();
      final left = jsonDecode(api.settings[kUnsentFilesKey]!) as List;
      expect([for (final e in left) (e as Map)['mid']], ['m2']);
    }

    test('its server', () async {
      c.read(serverListProvider.notifier).onServerDeleted(_sid);
      await gone();
    });

    test('its channel', () async {
      c.read(channelListProvider.notifier).onChannelRemoved(_sid, 'other');
      await settle();
      expect(c.read(unsentFilesProvider), hasLength(2));
      c.read(channelListProvider.notifier).onChannelRemoved(_sid, _cid);
      await gone();
    });

    test('its server, also when the refusal comes after it', () async {
      api.hold = Completer<bool>();
      final sending = send(file('c.txt'), channel: true, mid: 'm3');
      await settle();
      c.read(serverListProvider.notifier).onServerDeleted(_sid);
      api.hold!.completeError(AnyhowException(kRefusedPosting));
      await sending;
      await gone();
    });

    test('a prune of its days', () async {
      final now = DateTime.now().millisecondsSinceEpoch;
      final chats = c.read(channelChatProvider.notifier);
      chats.dropPruned(_sid, _cid, 0, now - 86400000, whole: true);
      expect(c.read(unsentFilesProvider), hasLength(2));
      chats.dropPruned(_sid, _cid, 0, now + 1000, whole: true);
      await gone();
    });

    test('its server while the stored list is still unread', () async {
      c.dispose();
      c = launch();
      final unsent = c.read(unsentFilesProvider.notifier);
      final loading = unsent.ensureLoaded();
      final dropping = unsent.dropServer(_sid);
      await loading;
      await dropping;
      await gone();
    });
  });

  test('the list is bounded and survives a broken entry', () async {
    api.settings[kUnsentFilesKey] = jsonEncode([
      {'mid': 'x'},
      'junk',
      {'mid': 'both', 'path': '/a', 'peer': 'p', 'sid': 's', 'cid': 'c'},
      for (var i = 0; i < UnsentFilesNotifier.maxKept; i++)
        {'mid': 'k$i', 'path': '/a', 'peer': _friend, 'at': i},
    ]);
    await c.read(unsentFilesProvider.notifier).ensureLoaded();
    expect(c.read(unsentFilesProvider), hasLength(UnsentFilesNotifier.maxKept));
    api.refusal = AnyhowException(kRefusedRead);
    await send(file('a.txt'));
    await settle();
    final stored = jsonDecode(api.settings[kUnsentFilesKey]!) as List;
    expect(stored, hasLength(UnsentFilesNotifier.maxKept));
    expect((stored.first as Map)['mid'], 'k1');
    expect((stored.last as Map)['mid'], 'm1');
  });

  group('the words', () {
    test('a second try is offered only where it can end otherwise', () {
      for (final never in [
        kRefusedDetails,
        kRefusedImage,
        kRefusedMediaOnly,
        kRefusedCaption,
        kFileTooLargeError,
        kRefusedTooBigToClean,
        kRefusedSourceGone,
      ]) {
        expect(canSendAgain(never), isFalse, reason: never);
      }
      for (final maybe in [
        'Slow mode is on. Wait 9s before sending again',
        kRefusedPosting,
        kRefusedMuted,
        kRefusedChatOff,
        '$kRefusedRead: gone',
        '$kRefusedSave: full',
        kRefusedStore,
        kRefusedNode,
        kRefusedNodeFriend,
        kRefusedNoSpace,
        kRefusedSourceChanged,
        kRefusedTooOld,
        kRefusedInterrupted,
        'Image conversion failed',
        'Node is not running',
      ]) {
        expect(canSendAgain(maybe), isTrue, reason: maybe);
      }
    });

    test('the line names the file in an album and counts several', () {
      UnsentFile f(String name, String error) => UnsentFile(
          messageId: name, peerId: _friend, path: '/$name', name: name,
          sizeBytes: 1, atMs: 0, error: error);
      expect(notSentCaption([f('a.mp4', 'whatever')]), "This file wasn't sent.");
      expect(notSentCaption([f('a.mp4', kRefusedImage)], named: true),
          '"a.mp4" wasn\'t sent. The image is too large or damaged.');
      expect(notSentCaption([f('a', kRefusedMuted), f('b', kRefusedMuted)]),
          "2 files weren't sent. You were muted on this server.");
      expect(notSentCaption([f('a', kRefusedMuted), f('b', kRefusedImage)]),
          "2 files weren't sent.");
      expect(
          notSentCaption(
              [f('${'holiday at the lake ' * 8}for grandma.mp4', 'whatever')],
              named: true),
          '"holiday at the lake ho\u2026 grandma.mp4" wasn\'t sent.');
      expect(notSentCaption([f('a', kRefusedCaption)]),
          "This file wasn't sent. The message text is too long.");
    });

    test('the reasons are the ones Rust gives', () {
      String rust(String f) =>
          File('rust/hollow_core/src/node/$f').readAsStringSync();
      expect(rust('media_strip.rs'), contains('"$kRefusedDetails"'));
      final files = rust('file_handler.rs');
      for (final words in [
        '"$kRefusedImage"',
        '"$kRefusedMediaOnly"',
        '"$kRefusedPosting"',
        '"$kRefusedRead: ',
        '"$kRefusedSave: ',
        '"$kRefusedTooLarge{}MB limit)"',
        '"$kRefusedStore"',
      ]) {
        expect(files, contains(words));
      }
      final large = rust('large_send.rs');
      expect(large, contains('"$kRefusedRead: '));
      expect(
          {
            for (final m in RegExp('ERR_[A-Z_]+: &str = "([^"]+)"')
                .allMatches(large + rust('large_resume.rs')))
              m[1],
          },
          {
            kRefusedNode,
            kRefusedNodeFriend,
            kRefusedNoSpace,
            kRefusedSourceChanged,
            kRefusedTooBigToClean,
            kRefusedSourceGone,
            kRefusedTooOld,
            kRefusedInterrupted,
          },
          reason: 'a new one needs its words');
      expect(rust('../api/network.rs'), contains('"$kRefusedCaption"'));
      expect(rust('vault_ops.rs'), contains('"$kRefusedSave: '));
      expect(rust('slow_mode.rs'), contains('"$kRefusedSlowMode '));
      final sends = rust('message_ops.rs');
      expect(sends, contains('"$kRefusedMuted"'));
      expect(sends, contains('"$kRefusedChatOff"'));
      expect(kFileTooLargeError, startsWith(kRefusedTooLarge));
      expect(rust('../storage/messages.rs'),
          contains("DELETE FROM app_settings WHERE key = '$kUnsentFilesKey'"));
    });
  });
}
