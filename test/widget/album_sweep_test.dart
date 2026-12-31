// The viewport sweep and albums: every photo of an album on screen is asked for, each
// one through the gates a single photo passes, in passes of a bounded size.
import 'dart:async';
import 'dart:convert';
import 'dart:math';

import 'package:flutter/material.dart';
import 'package:flutter_local_notifications_platform_interface/flutter_local_notifications_platform_interface.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_on_screen_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/file_transfer_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/album_bubble.dart';
import 'package:hollow/src/ui/chat/channel_chat_pane.dart';
import 'package:hollow/src/ui/mobile/mobile_chat_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _t0 = 1700000000000;
const _peer = kFriendPeerId1;

/// One stored post: a text, or a photo of [album].
typedef _Post = ({int n, String? album});

/// One channel on "this device"; every other FFI call stays pending so the panes sit
/// still around it.
class _Db implements RustLibApi {
  final posts = <_Post>[];

  /// Photos whose file card is stored.
  final cards = <int>{};

  /// Cards that are not a 10 byte photo.
  final sizes = <int, int>{};
  final names = <int, String>{};
  final expired = <int>{};

  /// Photos whose bytes the storage limit removed.
  final evicted = <int>{};

  /// The auto-download switch of the server; null = the app's own (on).
  bool? autoDownload;

  void text(int n) => posts.add((n: n, album: null));

  /// Photos with their cards: each a post of its own, or items of [album].
  void photos(Iterable<int> ns, {String? album = 'a', bool carded = true}) {
    for (final n in ns) {
      posts.add((n: n, album: album));
      if (carded) cards.add(n);
    }
  }

  void clear() {
    posts.clear();
    cards.clear();
    sizes.clear();
    names.clear();
    expired.clear();
    asked.clear();
    taps.clear();
    evicted.clear();
    cancelled.clear();
    onAsk = null;
    autoDownload = null;
  }

  bool _isPhoto(_Post p) => p.album != null || p.n >= 100;

  String _text(_Post p) {
    final n = p.n.toString().padLeft(4, '0');
    return !_isPhoto(p) ? 'm$n' : 'p$n [file:f${p.n}]';
  }

  List<_Post> _newest(int limit) =>
      posts.sublist(max(0, posts.length - limit));

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
              {required String serverId,
              required String channelId,
              required int limit}) async =>
          [
            for (final p in _newest(limit))
              storage_api.StoredChannelMessage(
                id: p.n + 1,
                serverId: kServerId1,
                channelId: kChannelId1,
                senderId: _peer,
                text: _text(p),
                isMine: false,
                timestamp: _t0 + p.n * 1000,
                messageId: 'mid${p.n}',
                fileId: _isPhoto(p) ? 'f${p.n}' : null,
                albumId: p.album,
              ),
          ];

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessagesBefore(
              {required String serverId,
              required String channelId,
              required int beforeTs,
              String? beforeMid,
              required int limit}) async =>
          const [];

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      key == 'auto_download_overrides' && autoDownload != null
          ? jsonEncode({'server:$kServerId1': autoDownload})
          : null;

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {}

  @override
  Future<storage_api.StoredFileInfo?> crateApiStorageGetFileMetadata(
      {required String fileId}) async {
    final n = int.parse(fileId.substring(1));
    if (!cards.contains(n)) return null;
    final name = names[n] ?? '$fileId.png';
    return storage_api.StoredFileInfo(
      fileId: fileId,
      fileName: name,
      fileExt: name.split('.').last,
      mimeType: '',
      sizeBytes: BigInt.from(sizes[n] ?? 10),
      chunkCount: 0,
      chunksReceived: 0,
      isImage: name.endsWith('.png'),
      width: 400,
      height: 300,
      contextType: 'channel',
      contextId: '$kServerId1:$kChannelId1',
      senderId: _peer,
      isMine: false,
      createdAt: 1,
      expiredAt: expired.contains(n) ? 1 : null,
      evictedAt: evicted.contains(n) ? 1 : null,
    );
  }

  @override
  Future<List<storage_api.StoredReaction>> crateApiStorageLoadReactions(
          {required List<String> messageIds}) async =>
      const [];

  /// The files the sweep asked for, in order.
  final asked = <String>[];
  final taps = <String>[];
  final cancelled = <String>[];
  void Function(String fileId)? onAsk;

  @override
  Future<void> crateApiNetworkRequestFileFromPeer(
      {required String fileId,
      required String peerId,
      required List<int> chunks,
      required bool explicit}) async {
    if (explicit) taps.add(fileId);
    asked.add(fileId);
    onAsk?.call(fileId);
  }

  @override
  Future<void> crateApiNetworkCancelFileRequest(
      {required String fileId}) async {
    cancelled.add(fileId);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _QuietTray extends FlutterLocalNotificationsPlatform {}

final _db = _Db();

final _shown = StateProvider<bool>((_) => true);
final _online = StateProvider<bool>((_) => true);

/// Members online beside the photos' sender.
final _others = StateProvider<Set<String>>((_) => const {});

/// The channel's list on one of the two shells, inside an app that can close it.
class _Surface {
  _Surface(this.name, {required this.phone});
  final String name;
  final bool phone;
  final _open = ValueNotifier(false);

  Widget get _pane => phone
      ? const MobileChatRoute(
          serverId: kServerId1,
          channelId: kChannelId1,
          channelName: 'general')
      : const Scaffold(
          body: ChannelChatPane(
              serverId: kServerId1,
              channelId: kChannelId1,
              channelName: 'general'));

  /// The app with the channel open, unless [open] is false; [shown] = on screen.
  Future<ProviderContainer> pump(WidgetTester tester,
      {bool open = true, bool shown = true, double height = 800}) async {
    tester.view.physicalSize = Size(phone ? 400 : 1280, height);
    tester.view.devicePixelRatio = 1.0;
    addTearDown(tester.view.reset);
    _open.value = open;
    await tester.pumpWidget(ProviderScope(
      key: UniqueKey(),
      overrides: hollowTestOverrides(extra: [
        chatProvider.overrideWith(ChatNotifier.new),
        channelChatProvider.overrideWith(ChannelChatNotifier.new),
        unreadProvider.overrideWith(UnreadNotifier.new),
        connectionStatusProvider.overrideWith(TestRelayStatus.new),
        selectedServerProvider.overrideWith((_) => kServerId1),
        selectedChannelProvider.overrideWith((_) => kChannelId1),
        _shown.overrideWith((_) => shown),
        channelsOnScreenProvider.overrideWith((ref) => {
              if (ref.watch(_shown))
                (serverId: kServerId1, channelId: kChannelId1),
            }),
        onlineMembersProvider(kServerId1).overrideWith(
            (ref) =>
                {if (ref.watch(_online)) _peer, ...ref.watch(_others)}),
      ]),
      child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: ValueListenableBuilder(
              valueListenable: _open,
              builder: (_, open, _) => open ? _pane : const SizedBox())),
    ));
    final c =
        ProviderScope.containerOf(tester.element(find.byType(MaterialApp)));
    c.read(appLifecycleProvider.notifier).state = AppLifecycleState.resumed;
    // The settings are read at launch, before any channel opens.
    unawaited(c.read(autoDownloadOverridesProvider.future));
    await _settle(tester);
    return c;
  }

  Future<void> close(WidgetTester tester) async {
    _open.value = false;
    await _settle(tester);
  }

  Future<void> open(WidgetTester tester) async {
    _open.value = true;
    await _settle(tester);
  }

  /// Every timer a pane left behind runs out, so nothing is asked for later either.
  Future<void> idle(WidgetTester tester) async {
    for (var i = 0; i < 30; i++) {
      await tester.pump(const Duration(seconds: 1));
    }
  }

  /// What a file event does: the channel is read again from this device.
  Future<void> read(WidgetTester tester, ProviderContainer c) async {
    unawaited(c
        .read(channelChatProvider.notifier)
        .loadHistory(kServerId1, kChannelId1, sync: false));
    await _settle(tester);
  }

  void delete(ProviderContainer c, int n) {
    _db.posts.removeWhere((p) => p.n == n);
    c
        .read(channelChatProvider.notifier)
        .applyDelete(kServerId1, kChannelId1, 'mid$n', _t0);
  }
}

final _surfaces = [
  _Surface('desktop', phone: false),
  _Surface('phone', phone: true),
];

List<String> _f(Iterable<int> ns) => [for (final n in ns) 'f$n'];
Iterable<int> _range(int from, int to) => [for (var n = from; n < to; n++) n];

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 6; i++) {
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 100));
  }
}


void main() {
  setUpAll(() {
    RustLib.initMock(api: _db);
    FlutterLocalNotificationsPlatform.instance = _QuietTray();
  });
  setUp(() {
    _db.clear();
    _range(0, 40).forEach(_db.text);
  });

  for (final s in _surfaces) {
    group('${s.name}:', () {
      testWidgets('the photo of a single post on screen is asked for',
          (tester) async {
        _db.photos([100], album: null);
        await s.pump(tester);
        expect(_db.asked, ['f100']);
        await s.idle(tester);
        expect(_db.asked, ['f100'], reason: 'asked twice in one visit');
      });

      testWidgets(
          'every photo of an album on screen is asked for, the ones behind +4 too',
          (tester) async {
        _db.photos(_range(40, 50));
        await s.pump(tester);
        expect(find.byType(AlbumBubble), findsOneWidget);
        expect(find.text('+4'), findsOneWidget);
        expect(_db.asked, _f(_range(40, 50)));
        await s.idle(tester);
        expect(_db.asked, hasLength(10), reason: 'asked twice in one visit');
      });

      testWidgets('an album above the screen waits until it is scrolled to',
          (tester) async {
        _db.posts.clear();
        _db.photos(_range(0, 10), album: 'far');
        _range(10, 30).forEach(_db.text);
        _db.photos(_range(30, 40), album: 'near');
        _range(40, 54).forEach(_db.text);
        await s.pump(tester, height: 400);
        expect(find.byType(AlbumBubble), findsNothing);
        // A row near the screen brings its own photo, as it always has.
        expect(_db.asked, ['f30']);

        for (var i = 0; i < 40 && !_db.asked.contains('f39'); i++) {
          await tester.drag(find.byType(Scrollable).first, const Offset(0, 60),
              warnIfMissed: false);
          await tester.pump(const Duration(milliseconds: 400));
          if (find.byType(AlbumBubble).evaluate().isEmpty) {
            expect(_db.asked, everyElement(isIn(['f30', 'f0'])));
          }
        }
        expect(_db.asked.toSet().intersection(_f(_range(30, 40)).toSet()),
            hasLength(10));
        expect(_db.asked.where(_f(_range(1, 10)).contains), isEmpty,
            reason: 'the album still above the screen');
        await s.idle(tester);
        expect(_db.asked.toSet(), hasLength(_db.asked.length));
      });

      testWidgets('a pass asks for 64 files, and the next one finishes the album',
          (tester) async {
        _db.posts.clear();
        for (var a = 0; a < 8; a++) {
          _db.photos(_range(a * 10, a * 10 + 10), album: 'a$a');
        }
        await s.pump(tester, height: 4000);
        expect(find.byType(AlbumBubble), findsNWidgets(8));
        expect(_db.asked, _f(_range(0, 64)));
        await s.idle(tester);
        expect(_db.asked, _f(_range(0, 80)));
      });

      testWidgets('a photo that joins an album without moving a row is asked for',
          (tester) async {
        _db.photos(_range(40, 48));
        await s.pump(tester);
        expect(_db.asked, _f(_range(40, 48)));
        _db.photos([48, 49]);
        final c = ProviderScope.containerOf(
            tester.element(find.byType(AlbumBubble)));
        await s.read(tester, c);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50)));
      });

      testWidgets('an album the push was declined for is asked for once shown',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester, shown: false);
        final transfers = c.read(fileTransferProvider.notifier);
        _f(_range(40, 50)).forEach(transfers.markDeclined);
        await s.idle(tester);
        expect(_db.asked, isEmpty, reason: 'asked while off screen');
        c.read(_shown.notifier).state = true;
        await _settle(tester);
        expect(_db.asked, _f(_range(40, 50)));
        expect(c.read(fileTransferProvider).values.where((t) => t.declined),
            isEmpty,
            reason: 'the pull would show no progress');
      });

      testWidgets('leaving the screen in the middle of a pass ends it',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester, open: false);
        _db.onAsk = (id) {
          if (id == 'f43') c.read(_shown.notifier).state = false;
        };
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 44)));
        _db.onAsk = null;
        c.read(_shown.notifier).state = true;
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50)));
      });

      testWidgets('a photo somebody stopped waiting for is left alone',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester, shown: false);
        final transfers = c.read(fileTransferProvider.notifier);
        await transfers.stopWaitingForFile('f43');
        expect(_db.cancelled, ['f43']);
        c.read(_shown.notifier).state = true;
        await s.idle(tester);
        final others = _f(_range(40, 50).where((n) => n != 43));
        expect(_db.asked, others);

        await s.close(tester);
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, isNot(contains('f43')), reason: 'after reopening');

        // Asked for by hand again, it is a file like any other.
        transfers.clearDeclined('f43');
        await s.close(tester);
        await s.open(tester);
        expect(_db.asked, contains('f43'));
        await s.idle(tester);
      });

      testWidgets('auto-download off leaves an album, but not its voice note',
          (tester) async {
        _db.photos(_range(40, 45));
        _db.names[42] = 'voice_1.ogg';
        _db.autoDownload = false;
        final c = await s.pump(tester, open: false);
        c.read(fileTransferProvider.notifier).markDeclined('f41');
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, ['f42']);
        expect(c.read(fileTransferProvider)['f41']!.declined, isTrue);
        // The voice note's bubble waits for its file on a timer.
        await s.close(tester);
      });

      testWidgets('each photo of an album meets the size cap on its own',
          (tester) async {
        _db.photos(_range(40, 45));
        _db.sizes[40] = 34 * 1024 * 1024 + 1;
        _db.sizes[43] = 34 * 1024 * 1024 + 1;
        await s.pump(tester);
        await s.idle(tester);
        expect(_db.asked, ['f41', 'f42', 'f44']);
      });

      testWidgets('deleted, expired, arriving and landed photos are not asked for',
          (tester) async {
        _db.photos(_range(40, 50));
        // Behind the last tile: an expired card does not fit a phone's tile.
        _db.expired.add(49);
        final c = await s.pump(tester, shown: false);
        s.delete(c, 40);
        s.delete(c, 45);
        c.read(fileTransferProvider.notifier)
          ..onFileProgress('f42', 1, 9)
          ..onFileCompleted('f44', '/hollow/files/f44.png');
        c.read(_shown.notifier).state = true;
        await s.idle(tester);
        expect(_db.asked, _f([41, 43, 46, 47, 48]));
      });

      testWidgets('a photo the storage limit removed waits for a tap',
          (tester) async {
        _db.photos(_range(40, 50));
        _db.evicted.addAll([43, 48]);
        await s.pump(tester);
        await s.idle(tester);
        expect(_db.asked, _f([40, 41, 42, 44, 45, 46, 47, 49]));
        expect(_db.taps, isEmpty, reason: 'a sweep passed for a tap');
      });

      testWidgets('a photo nobody answered for is asked for again on reopening',
          (tester) async {
        _db.photos(_range(40, 50));
        await s.pump(tester);
        await s.idle(tester);
        expect(_db.asked, hasLength(10));
        await s.close(tester);
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, _f([..._range(40, 50), ..._range(40, 50)]));
      });

      testWidgets('a photo cut half way is asked for on reopening',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester);
        await s.idle(tester);
        c.read(fileTransferProvider.notifier)
          ..onFileProgress('f42', 1, 9)
          ..onFileAvailability('f42', 'cut', '');
        await s.close(tester);
        _db.asked.clear();
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50)));
      });

      // #223: every visit asked everybody again for a file nobody has.
      testWidgets('a photo nobody has is asked for again only of somebody new',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester, open: false);
        // Its sender is away, and the member who is there has no copy.
        c.read(_online.notifier).state = false;
        c.read(_others.notifier).state = {kFriendPeerId2};
        Future<List<String>> visit() async {
          _db.asked.clear();
          await s.open(tester);
          await s.idle(tester);
          await s.close(tester);
          return [..._db.asked];
        }

        void gone() => c
            .read(fileTransferProvider.notifier)
            .onFileAvailability('f42', 'gone', kFriendPeerId2);
        final others = _f([40, 41, ..._range(43, 50)]);

        expect(await visit(), contains('f42'));
        gone();
        expect(await visit(), others);
        expect(await visit(), others);

        c.read(_online.notifier).state = true;
        expect(await visit(), contains('f42'), reason: 'the sender came back');
        gone();
        expect(await visit(), others);
        c.read(_others.notifier).state = const {};
        expect(await visit(), others, reason: 'fewer people know no more');

        // A new post of it by its sender ends "gone", as a header does.
        c.read(fileTransferProvider.notifier).onFileHeaderReceived(
            fileId: 'f42', fileName: 'f42.png', sizeBytes: 10, isImage: true);
        expect(await visit(), contains('f42'));
      });

      testWidgets('a tap on a photo that was cut half way asks for it',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester);
        await s.idle(tester);
        final transfers = c.read(fileTransferProvider.notifier)
          ..onFileProgress('f42', 1, 9);
        await _settle(tester);
        final tile = find.bySemanticsLabel('Download f42.png');
        expect(tile, findsNothing);
        transfers.onFileAvailability('f42', 'cut', '');
        await _settle(tester);
        _db.asked.clear();
        await tester.tap(tile);
        await _settle(tester);
        expect(_db.asked, ['f42']);
        await s.idle(tester);
      });

      testWidgets('a photo stopped half way stays stopped until a tap',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester);
        await s.idle(tester);
        final transfers = c.read(fileTransferProvider.notifier);
        FileTransferState row() => c.read(fileTransferProvider)['f42']!;
        transfers
          ..onFileProgress('f42', 1, 9)
          ..onFileAvailability('f42', 'requesting', _peer);
        await transfers.stopWaitingForFile('f42');
        expect(row().isDownloading, isFalse);
        expect(row().totalChunks, 0);
        expect(row().availability, isNull);

        // What was under way is reported once more, then the node drops it.
        transfers.onFileProgress('f42', 2, 9);
        expect(row().isDownloading, isFalse, reason: 'the spinner is back');
        transfers.onFileAvailability('f42', 'cut', '');
        await s.close(tester);
        _db.asked.clear();
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50).where((n) => n != 42)));

        _db.asked.clear();
        await tester.tap(find.bySemanticsLabel('Download f42.png'));
        await _settle(tester);
        expect(_db.asked, ['f42']);
        transfers.onFileProgress('f42', 1, 9);
        expect(row().isDownloading, isTrue);

        // It lands while "Stop waiting" is on its way to the node.
        final stopping = transfers.stopWaitingForFile('f42');
        transfers.onFileCompleted('f42', '/hollow/files/f42.png');
        await stopping;
        expect(row().progress, 1);
        expect(row().isComplete, isTrue);
        await s.idle(tester);
      });

      // The limit takes a landed file and leaves no mark on its card.
      testWidgets('what the storage limit takes is not fetched again and again',
          (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester);
        for (final id in _f(_range(40, 50))) {
          c
              .read(fileTransferProvider.notifier)
              .onFileCompleted(id, '/hollow/files/$id.png');
          await s.read(tester, c);
        }
        await s.idle(tester);
        await s.close(tester);
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50)));
      });

      testWidgets('with nobody online an album keeps its turn', (tester) async {
        _db.photos(_range(40, 50));
        final c = await s.pump(tester, open: false);
        c.read(_online.notifier).state = false;
        await s.open(tester);
        await s.idle(tester);
        expect(_db.asked, isEmpty);
        c.read(_online.notifier).state = true;
        await s.read(tester, c);
        await s.idle(tester);
        expect(_db.asked, _f(_range(40, 50)));
      });
    });
  }
}
