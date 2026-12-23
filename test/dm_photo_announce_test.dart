// A photo sent without a caption while this device slept: the message event names only
// the file. One alert that reads like any photo's, one unread message, one bubble; a
// muted conversation and a locked phone keep their rules.
import 'dart:async';
import 'dart:typed_data';

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/duress_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/notification_provider.dart';
import 'package:hollow/src/core/providers/selected_peer_provider.dart';
import 'package:hollow/src/core/providers/system_notification_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/identity.dart' as identity_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/large_send_rows.dart';
import 'helpers/test_app.dart';

const _peer = 'aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa';
String _file(String id) => '[file:$id]';

class _Api with LargeSendRows implements RustLibApi {
  /// Files whose card is on disk; false = not an image.
  static final cards = <String, bool>{};
  static final rows = <storage_api.StoredMessage>[];

  /// A store that never answers.
  static bool stuck = false;

  /// How long the store takes to answer.
  static Duration slow = Duration.zero;

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
      {required String fileId}) async {
    if (slow > Duration.zero) await Future<void>.delayed(slow);
    if (stuck) return Completer<storage_api.StoredFileInfo?>().future;
    final image = cards[fileId];
    return image == null
        ? null
        : storage_api.StoredFileInfo(
            fileId: fileId,
            fileName: image ? 'IMG_2041.webp' : 'secret plans.pdf',
            fileExt: image ? 'webp' : 'pdf',
            mimeType: image ? 'image/webp' : 'application/pdf',
            sizeBytes: BigInt.from(1000),
            chunkCount: 0,
            chunksReceived: 0,
            isImage: image,
            contextType: 'dm',
            contextId: _peer,
            senderId: _peer,
            isMine: false,
            createdAt: 1,
          );
  }

  @override
  Future<List<storage_api.StoredMessage>> crateApiStorageLoadMessages(
          {required String peerId, required int limit}) async =>
      List.of(rows);

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  @override
  Future<PushProfile?> crateApiNetworkGetPushProfile(
          {required String peerId, required bool withAvatar}) async =>
      null;

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Sink extends OsNotificationSink {
  final shown = <String>[];

  @override
  bool get isMobile => true;

  @override
  Future<void> hidden() async => shown.add('(hidden)');

  @override
  Future<void> mobileDm({
    required String personKey,
    required String displayName,
    required String messageId,
    required String text,
    Uint8List? avatarBytes,
  }) async =>
      shown.add(text);
}

class _Settings extends NotificationSettingsNotifier {
  _Settings(this.initial);
  final NotificationSettingsState initial;

  @override
  NotificationSettingsState build() => initial;
}

/// The real notifier: what the open chat would show.
class _Chat extends ChatNotifier {
  @override
  Map<String, List<ChatMessage>> build() => {};
}

NetworkEvent _photo(String mid, String fid,
        {bool duplicate = false, String? album}) =>
    NetworkEvent.messageReceived(
        fromPeer: _peer,
        text: _file(fid),
        timestamp: 1000,
        messageId: mid,
        replyToMid: '',
        albumId: album,
        isOwn: false,
        duplicate: duplicate);

NetworkEvent _words(String mid, String text) => NetworkEvent.messageReceived(
    fromPeer: _peer,
    text: text,
    timestamp: 1001,
    messageId: mid,
    replyToMid: '',
    isOwn: false,
    duplicate: false);

void main() {
  setUpAll(() => RustLib.initMock(api: _Api()));
  setUp(() {
    _Api.cards.clear();
    _Api.rows.clear();
    _Api.stuck = false;
    _Api.slow = Duration.zero;
  });

  late _Sink sink;

  /// A phone in the background with its node alive.
  Future<ProviderContainer> phone(WidgetTester tester,
      {bool muted = false, bool appLock = false}) async {
    sink = _Sink();
    await tester.pumpWidget(ProviderScope(
      overrides: hollowTestOverrides(extra: [
        osNotificationSinkProvider.overrideWithValue(sink),
        chatProvider.overrideWith(_Chat.new),
        notificationSettingsProvider.overrideWith(() => _Settings(
            NotificationSettingsState(
                dmEnabled: muted ? const {_peer: false} : const {}))),
        identityProtectionProvider
            .overrideWith((ref) async => identity_api.ProtectionStatus(
                  isEncrypted: appLock,
                  hasPassword: appLock,
                  hasOsKeychain: false,
                  osKeychainAvailable: false,
                )),
      ]),
      child: const SizedBox(),
    ));
    final c = ProviderScope.containerOf(tester.element(find.byType(SizedBox)));
    await c.read(identityProtectionProvider.future);
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.paused;
    return c;
  }

  Future<void> hear(WidgetTester tester, ProviderContainer c,
      List<NetworkEvent> events) async {
    for (final e in events) {
      c.read(eventStreamProvider.notifier).debugDispatch(e);
      await tester.pump();
    }
    await tester.pump(const Duration(milliseconds: 10));
  }

  int unread(ProviderContainer c) =>
      c.read(unreadProvider).dmUnreadCounts[_peer] ?? 0;

  testWidgets('a photo alone raises one banner that says Photo, one unread',
      (tester) async {
    final c = await phone(tester);
    _Api.cards['f1'] = true;
    await hear(tester, c, [
      _photo('m1', 'f1'),
      _photo('m1', 'f1', duplicate: true),
    ]);
    expect(sink.shown, ['Photo'], reason: 'a second copy never alerts');
    expect(unread(c), 1);
  });

  testWidgets('a muted conversation stays silent and uncounted',
      (tester) async {
    final c = await phone(tester, muted: true);
    _Api.cards['f1'] = true;
    await hear(tester, c, [_photo('m1', 'f1')]);
    expect(sink.shown, isEmpty);
    expect(unread(c), 0);
    expect(c.read(chatProvider)[_peer], hasLength(1),
        reason: 'the message itself is there');
  });

  testWidgets('App Lock on, the banner says nothing of a photo',
      (tester) async {
    final c = await phone(tester, appLock: true);
    _Api.cards['f1'] = true;
    await hear(tester, c, [_photo('m1', 'f1')]);
    expect(sink.shown, ['(hidden)']);
  });

  testWidgets('no card yet, or a file that is no photo, still reads File',
      (tester) async {
    final c = await phone(tester);
    _Api.cards['pdf'] = false;
    await hear(tester, c, [_photo('m1', 'unknown'), _photo('m2', 'pdf')]);
    expect(sink.shown, ['File', 'File'],
        reason: 'never the raw marker, never a file name');
  });

  testWidgets('a store that does not answer costs no banner', (tester) async {
    final c = await phone(tester);
    _Api.stuck = true;
    await hear(tester, c, [_photo('m1', 'f1')]);
    expect(sink.shown, isEmpty, reason: 'setup: it is asked');
    await tester.pump(const Duration(seconds: 3));
    expect(sink.shown, ['File']);
  });

  testWidgets('words sent after a photo never overtake its banner',
      (tester) async {
    final c = await phone(tester);
    _Api.cards['f1'] = true;
    _Api.slow = const Duration(milliseconds: 100);
    await hear(tester, c, [_photo('m1', 'f1'), _words('m2', 'call me now')]);
    expect(sink.shown, isEmpty, reason: 'setup: the card is still being read');
    await tester.pump(const Duration(milliseconds: 200));
    expect(sink.shown, ['Photo', 'call me now']);
    await hear(tester, c, [_words('m3', 'hello?')]);
    expect(sink.shown.last, 'hello?', reason: 'nothing left to wait for');
  });

  testWidgets('a store that never answers holds the next words back 2 s only',
      (tester) async {
    final c = await phone(tester);
    _Api.stuck = true;
    await hear(tester, c, [_photo('m1', 'f1'), _photo('m2', 'f2'), _words('m3', 'hi')]);
    await tester.pump(const Duration(milliseconds: 2100));
    expect(sink.shown, ['File', 'File', 'hi']);
  });

  testWidgets('a chat opened while the card is read gets no banner',
      (tester) async {
    final c = await phone(tester);
    _Api.cards['f1'] = true;
    _Api.slow = const Duration(milliseconds: 300);
    await hear(tester, c, [_photo('m1', 'f1')]);
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
    c.read(selectedPeerProvider.notifier).state = _peer;
    await tester.pump(const Duration(milliseconds: 400));
    expect(c.read(systemNotificationProvider), isEmpty);
    expect(sink.shown, isEmpty);
  });

  testWidgets('an album of photos raises one banner', (tester) async {
    final c = await phone(tester);
    _Api.cards.addAll({'f1': true, 'f2': true});
    _Api.rows.addAll([
      for (final n in [1, 2])
        storage_api.StoredMessage(
            id: n,
            peerId: _peer,
            text: _file('f$n'),
            isMine: false,
            timestamp: 1000,
            messageId: 'm$n',
            fileId: 'f$n',
            albumId: 'al'),
    ]);
    await hear(tester, c, [
      _photo('m1', 'f1', album: 'al'),
      _photo('m2', 'f2', album: 'al'),
    ]);
    // What each photo's header does as it lands.
    await c.read(chatProvider.notifier).loadHistory(_peer);
    await tester.pump(const Duration(seconds: 2));
    expect(sink.shown, ['2 photos']);
    expect(unread(c), 2);
  });

  testWidgets('an open chat keeps one bubble, with its card, in either order',
      (tester) async {
    final c = await phone(tester);
    _Api.cards['f1'] = true;
    _Api.rows.add(storage_api.StoredMessage(
        id: 1,
        peerId: _peer,
        text: _file('f1'),
        isMine: false,
        timestamp: 1000,
        messageId: 'm1',
        fileId: 'f1'));
    final chat = c.read(chatProvider.notifier);
    // The header's reload is under way when the message is told, and one follows it.
    final reload = chat.loadHistory(_peer);
    await hear(tester, c, [_photo('m1', 'f1')]);
    await reload;
    await chat.loadHistory(_peer);
    await hear(tester, c, [_photo('m1', 'f1', duplicate: true)]);
    final bubbles = c.read(chatProvider)[_peer]!;
    expect(bubbles, hasLength(1));
    expect(bubbles.single.fileAttachment?.isImage, isTrue);
  });
}
