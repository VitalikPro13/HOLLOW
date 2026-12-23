/// What reads or marks the channels of a server that is NOT the open one: the
/// menus' "Mark as read", a lapsed grant, a late read, the composer of a split's
/// right pane.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_chat_message.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/channel_chat_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/providers/unread_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_sheet.dart';
import 'package:hollow/src/ui/shell/channel_context_menus.dart';
import 'package:hollow/src/ui/shell/server_context_menus.dart';
import 'package:hollow/src/core/models/channel_info.dart';

import 'helpers/test_app.dart';
import 'helpers/test_data.dart';

const _open = kServerId1;
const _other = kServerId2;

/// Counts with no post in memory, in the store or named as the latest.
class _Outlived extends UnreadNotifier {
  @override
  UnreadState build() => const UnreadState(
        channelUnreadCounts: {'$_other:club': 2, '$_other:quiet': 3},
        channelMentionCounts: {'$_other:club': 1},
      );
}

class _Store implements RustLibApi {
  final channels = <String, List<String>>{};
  final newest = <String, String>{};
  final seen = <String, String>{};
  final synced = <String>[];
  final slow = <String, Completer<void>>{};
  Completer<void>? slowPosts;

  /// Channels marked NSFW, and whether this device shows them.
  final marked = <String>{};
  bool showsMarked = false;
  bool unreadable = false;
  bool canPost = true;
  int grantMs = 0;

  void reset() {
    channels
      ..clear()
      ..[_open] = ['general']
      ..[_other] = ['club', 'quiet'];
    newest.clear();
    seen.clear();
    marked.clear();
    showsMarked = false;
    synced.clear();
    slow.clear();
    unreadable = false;
    canPost = true;
    grantMs = 0;
  }

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
      {required String serverId}) async {
    await slow[serverId]?.future;
    return [
      for (final id in channels[serverId]!)
        crdt_api.ChannelFfi(
          nsfw: marked.contains(id),
          nsfwHidden: marked.contains(id) && !showsMarked,
          channelId: id,
          name: id,
          channelType: 'text',
          visibility: 'everyone',
          posting: canPost ? 'everyone' : 'admin',
          slowMode: 30,
          mediaOnly: true,
          visibilityLabels: const [],
          postingLabels: const [],
          meCanSee: true,
          meCanPost: canPost,
          chatOpen: true,
          voiceChat: 'server',
        ),
    ];
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async {
    await slow[serverId]?.future;
    return '[{"type":"category","name":"$serverId"}]';
  }

  @override
  Future<List<storage_api.StoredChannelMessage>>
      crateApiStorageLoadChannelMessages(
          {required String serverId,
          required String channelId,
          required int limit}) async {
    if (unreadable) throw 'Message store is not open';
    expect(limit, 1);
    await slowPosts?.future;
    final id = newest['$serverId:$channelId'];
    return [
      if (id != null)
        storage_api.StoredChannelMessage(
          id: 1,
          serverId: serverId,
          channelId: channelId,
          senderId: 'p_nova',
          text: 'hi',
          isMine: false,
          timestamp: 1,
          messageId: id,
        ),
    ];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      seen[key] = value;

  @override
  Future<void> crateApiNetworkSyncReadMarker(
          {required String key, required String messageId}) async =>
      synced.add('$key=$messageId');

  @override
  Future<List<crdt_api.ChannelGrantFfi>> crateApiCrdtGetChannelGrants(
          {required String serverId, required String channelId}) async =>
      [
        crdt_api.ChannelGrantFfi(
          peerId: kLocalPeerId,
          expiresAtMs: grantMs,
          permanent: false,
        ),
      ];

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Gate extends AgeGateNotifier {
  _Gate(this.initial);
  final AgeGateState initial;
  @override
  AgeGateState build() => initial;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
}

class _Chats extends ChannelChatNotifier {
  _Chats(this.shown);
  final Map<String, String> shown;
  @override
  Map<String, List<ChannelChatMessage>> build() => const {};
  @override
  String? latestIdOf(String serverId, String channelId) =>
      shown['$serverId:$channelId'];
}

class _Strip extends ServerStripLayoutNotifier {
  @override
  List<StripItem> build() => const [_folder];
}

const _folder =
    FolderStripItem(id: 'f', name: 'Clubs', serverIds: [_open, _other]);

void main() {
  final store = _Store();
  setUpAll(() => RustLib.initMock(api: store));
  setUp(store.reset);

  /// A button per menu, over [_open] as the selected server.
  Future<ProviderContainer> pump(WidgetTester tester,
      {Map<String, String> shown = const {}, AgeGateState? gate}) async {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      channelListProvider.overrideWith(ChannelListNotifier.new),
      channelChatProvider.overrideWith(() => _Chats(shown)),
      unreadProvider.overrideWith(UnreadNotifier.new),
      serverStripLayoutProvider.overrideWith(_Strip.new),
      myRoleProvider.overrideWith((ref, id) async => 'member'),
      serverLabelsProvider.overrideWith((ref, id) async => const []),
      if (gate != null) ageGateProvider.overrideWith(() => _Gate(gate)),
    ]));
    addTearDown(c.dispose);
    c.read(selectedServerProvider.notifier).state = _open;
    await c.read(channelListProvider.notifier).loadForServer(_open);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: Consumer(
            builder: (context, ref, _) => Column(children: [
              TextButton(
                  onPressed: () => showServerIconMenu(
                      context: context,
                      ref: ref,
                      serverId: _other,
                      anchor: const Offset(300, 100),
                      onOpenSettings: () {}),
                  child: const Text('server')),
              TextButton(
                  onPressed: () => showFolderIconMenu(
                      context: context,
                      ref: ref,
                      folder: _folder,
                      anchor: const Offset(300, 100)),
                  child: const Text('folder')),
              TextButton(
                  onPressed: () => showChannelTileMenu(
                      context: context,
                      ref: ref,
                      serverId: _other,
                      channel:
                          const ChannelInfo(channelId: 'club', name: 'club'),
                      canManage: false,
                      anchor: const Offset(300, 100)),
                  child: const Text('channel')),
              for (final (name, id) in [('list', _open), ('other list', _other)])
                TextButton(
                    onPressed: () => showChannelSidebarMenu(
                        context: context,
                        ref: ref,
                        serverId: id,
                        canManage: false,
                        onOpenSettings: () {},
                        onInvite: () {},
                        anchor: const Offset(300, 100)),
                    child: Text(name)),
              TextButton(
                  onPressed: () => showMobileServerActions(context, ref, _other),
                  child: const Text('phone')),
            ]),
          ),
        ),
      ),
    ));
    return c;
  }

  Future<void> press(WidgetTester tester, String menu, String row) async {
    await tester.tap(find.text(menu));
    await tester.pumpAndSettle();
    await tester.tap(find.text(row));
    await tester.pumpAndSettle();
    await tester.pump(const Duration(seconds: 1));
  }

  void arrive(ProviderContainer c, String server, String channel, String id,
          {bool mention = false}) =>
      c
          .read(unreadProvider.notifier)
          .onChannelMessage(server, channel, id, false, isMention: mention);

  for (final (menu, row) in [
    ('server', 'Mark as read'),
    ('folder', 'Mark all as read'),
    ('channel', 'Mark as read'),
  ]) {
    testWidgets('"$row" on a $menu that is not open clears its badge, up to the '
        'newest stored post', (tester) async {
      final c = await pump(tester);
      arrive(c, _other, 'club', 'live', mention: true);
      store.newest['$_other:club'] = 'stored';
      store.newest['$_other:quiet'] = 'old';
      await press(tester, menu, row);
      final unread = c.read(unreadProvider);
      expect(unread.serverUnreadCount(_other), 0);
      expect(unread.serverMentionCount(_other), 0);
      expect(store.seen['seen:ch:$_other:club'], 'stored');
      // The channel with nothing new sends the other devices nothing.
      expect(store.synced, ['ch:$_other:club=stored']);
    });
  }

  // Nobody read it, so on the day it shows it counts from where they left off.
  for (final (what, menu, row) in [
    ('the open server', 'list', 'Mark server as read'),
    ('another server', 'server', 'Mark as read'),
    ("another server's list, in a split", 'other list', 'Mark server as read'),
    ('a folder', 'folder', 'Mark all as read'),
    ('a phone', 'phone', 'Mark as read'),
  ]) {
    for (final (state, gate, showsMarked) in [
      (
        'hidden as NSFW',
        const AgeGateState(allowedHere: true, hiddenChannels: {
          '$_open:general',
          '$_other:club'
        }),
        false
      ),
      ('marked a moment ago', const AgeGateState(allowedHere: true), false),
      if (menu == 'phone')
        (
          'marked, on a phone that waits for the relay',
          const AgeGateState(
              allowedHere: true, showNsfwChannels: true, held: true),
          true
        ),
    ]) {
      testWidgets('path 38: "$row" on $what keeps the place of a channel $state',
          (tester) async {
        if (menu == 'phone') {
          tester.view.physicalSize = const Size(400, 850);
          tester.view.devicePixelRatio = 1;
          addTearDown(tester.view.reset);
        }
        store.channels[_open] = ['general', 'news'];
        store.marked.addAll(['general', 'club']);
        store.showsMarked = showsMarked;
        final c = await pump(tester, gate: gate, shown: {
          for (final id in ['general', 'news']) '$_open:$id': 'new-$id',
          for (final id in ['club', 'quiet']) '$_other:$id': 'new-$id',
        });
        await press(tester, menu, row);
        final marked = {
          if (menu == 'list' || menu == 'folder') '$_open:news': 'new-news',
          if (menu != 'list') '$_other:quiet': 'new-quiet',
        };
        expect(c.read(unreadProvider).channelLastSeen, marked);
        expect(store.seen,
            {for (final e in marked.entries) 'seen:ch:${e.key}': e.value});
      });
    }
  }

  testWidgets('a folder clears the open server too', (tester) async {
    final c = await pump(tester, shown: {'$_open:general': 'shown'});
    arrive(c, _open, 'general', 'live');
    arrive(c, _other, 'club', 'live');
    store.newest['$_other:club'] = 'stored';
    await press(tester, 'folder', 'Mark all as read');
    expect(c.read(unreadProvider).channelUnreadCounts, isEmpty);
    expect(store.seen, {
      'seen:ch:$_open:general': 'shown',
      'seen:ch:$_other:club': 'stored',
    });
  });

  testWidgets('a muted channel, which carries no badge, is marked too once it was '
      'opened', (tester) async {
    await pump(tester, shown: {'$_other:quiet': 'shown'});
    await press(tester, 'server', 'Mark as read');
    expect(store.seen, {'seen:ch:$_other:quiet': 'shown'});
  });

  testWidgets('a badge with no post behind it goes, one that cannot be read stays',
      (tester) async {
    final c = await pump(tester);
    arrive(c, _other, 'club', 'live');
    store.unreadable = true;
    await press(tester, 'server', 'Mark as read');
    expect(c.read(unreadProvider).serverUnreadCount(_other), 1);
    expect(tester.takeException(), isNull);
    store.unreadable = false;
    // Its channel is gone from the server as well: the count alone names it.
    store.channels[_other] = [];
    await press(tester, 'server', 'Mark as read');
    expect(c.read(unreadProvider).serverUnreadCount(_other), 0);
  });

  test('a count that outlived its posts goes, with no mark to move', () async {
    final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
      unreadProvider.overrideWith(_Outlived.new),
    ]));
    addTearDown(c.dispose);
    final u = c.read(unreadProvider.notifier);
    expect(c.read(unreadProvider).serverUnreadCount(_other), 5, reason: 'control');
    await u.markChannelSeenLatest(_other, 'club', null);
    expect(c.read(unreadProvider).channelUnreadCounts, {'$_other:quiet': 3});
    expect(c.read(unreadProvider).channelMentionCounts, isEmpty);
    expect(store.seen, isEmpty, reason: 'there is no post to mark');
    // The server's own row clears the rest the same way.
    expect(u.countedChannels(_other), {'quiet'});
  });

  ProviderContainer container() {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      channelListProvider.overrideWith(ChannelListNotifier.new),
      localDevicePeerIdProvider.overrideWith((_) async => kLocalPeerId),
    ]));
    addTearDown(c.dispose);
    return c;
  }

  test('a read that ends after another server opened does not replace its list',
      () async {
    final c = container();
    final list = c.read(channelListProvider.notifier);
    final layout = c.read(channelLayoutProvider.notifier);
    final gate = store.slow[_other] = Completer<void>();
    final late = [list.loadForServer(_other), layout.loadForServer(_other)];
    await list.loadForServer(_open);
    await layout.loadForServer(_open);
    gate.complete();
    await Future.wait(late);
    expect(c.read(channelListProvider).keys, ['general']);
    expect(list.serverId, _open);
    expect(c.read(channelLayoutProvider), contains(_open));
  });

  test("a grant that lapses on another server leaves the open server's list",
      () async {
    final c = container();
    c.read(selectedServerProvider.notifier).state = _open;
    final list = c.read(channelListProvider.notifier);
    await list.loadForServer(_open);
    store.grantMs = DateTime.now().millisecondsSinceEpoch + 100;
    final args = (serverId: _other, channelId: 'club');
    c.listen(myChannelGrantProvider(args), (_, _) {});
    expect(await c.read(myChannelGrantProvider(args).future), isNotNull,
        reason: 'control: the grant holds');
    await Future<void>.delayed(const Duration(milliseconds: 1200));
    expect(await c.read(myChannelGrantProvider(args).future), isNull,
        reason: 'control: it lapsed');
    expect(c.read(channelListProvider).keys, ['general']);
    expect(list.serverId, _open);
  });

  test("the composer goes by the pane's own server, in its split scope", () async {
    store.canPost = false;
    final c = container();
    await c.read(channelListProvider.notifier).loadForServer(_open);
    final pane = ProviderContainer(
      parent: c,
      overrides: [selectedServerProvider.overrideWith((ref) => _other)],
    );
    addTearDown(pane.dispose);
    final args = (serverId: _other, channelId: 'club');
    pane.listen(canPostInChannelProvider(args), (_, _) {});
    await c.read(serverChannelsProvider(_other).future);
    expect(pane.read(canPostInChannelProvider(args)), isFalse);
    expect(pane.read(channelInfoProvider(args))!.slowModeSecs, 30);
    expect(pane.read(channelInfoProvider(args))!.mediaOnly, isTrue);
  });

  test('a post that lands while the newest one is read keeps its badge',
      () async {
    final c = ProviderContainer(overrides: hollowTestOverrides(extra: [
      unreadProvider.overrideWith(UnreadNotifier.new),
    ]));
    addTearDown(c.dispose);
    final u = c.read(unreadProvider.notifier);
    u.onChannelMessage(_other, 'club', 'one', false);
    store.slowPosts = Completer<void>();
    final mark = u.markChannelSeenLatest(_other, 'club', null);
    // The read answers 'one'; 'two' lands before Dart hears it.
    store.newest['$_other:club'] = 'one';
    u.onChannelMessage(_other, 'club', 'two', false);
    store.slowPosts!.complete();
    await mark;
    store.slowPosts = null;
    expect(store.seen['seen:ch:$_other:club'], 'one');
    expect(c.read(unreadProvider).serverUnreadCount(_other), greaterThan(0));
  });
}
