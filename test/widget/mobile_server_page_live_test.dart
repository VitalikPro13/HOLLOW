/// The phone's server page while it is open: what changes in the server's
/// channels shows there without leaving the page.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The store behind the FFI. Any other call never answers, so nothing fails or
/// retries on a timer.
class _Store implements RustLibApi {
  final names = <String, String>{};

  /// The channel list cannot be read while this is set.
  bool broken = false;

  /// What the create button asked for; the node saves it after the call returns.
  String? asked;

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
      {required String serverId}) async {
    if (broken) throw 'Message store is not open';
    return [
      for (final e in names.entries)
        crdt_api.ChannelFfi(
          channelId: e.key,
          name: e.value,
          channelType: 'text',
          visibility: 'everyone',
          posting: 'everyone',
          slowMode: 0,
          mediaOnly: false,
          visibilityLabels: const [],
          postingLabels: const [],
          meCanSee: true,
          meCanPost: true,
          chatOpen: true,
          voiceChat: 'server',
          nsfw: false,
          nsfwHidden: false,
        ),
    ];
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async =>
      '[]';

  @override
  Future<List<crdt_api.ServerFfi>> crateApiCrdtGetJoinedServers() async => [
        crdt_api.ServerFfi(
          serverId: kServerId1,
          name: 'Test Server',
          memberCount: 1,
          channelCount: names.length,
          isNsfw: false,
          heldOut: false,
          restoring: false,
        ),
      ];

  @override
  Future<String> crateApiCrdtCreateChannel(
      {required String serverId,
      required String name,
      String? category,
      required String channelType}) async {
    asked = name;
    return 'new';
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
}

void main() {
  final store = _Store();
  setUpAll(() => RustLib.initMock(api: store));
  setUp(() {
    store
      ..broken = false
      ..asked = null;
    store.names
      ..clear()
      ..addAll({'a': 'general', 'b': 'news'});
  });

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.pump(const Duration(milliseconds: 120));
    }
  }

  Future<ProviderContainer> open(WidgetTester tester,
      {List<Override> extra = const []}) async {
    tester.view.physicalSize = const Size(375, 812);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      eventStreamProvider.overrideWith(EventStreamNotifier.new),
      serverMembersProvider.overrideWith((ref, _) async => const []),
      myPermissionsProvider(kServerId1)
          .overrideWith((_) async => Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => 'owner'),
      ...extra,
    ]));
    addTearDown(c.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: const MobileServerRoute(serverId: kServerId1),
      ),
    ));
    await settle(tester);
    return c;
  }

  Future<void> hear(
      WidgetTester tester, ProviderContainer c, NetworkEvent event) async {
    c.read(eventStreamProvider.notifier).debugDispatch(event);
    await settle(tester);
  }

  const added = NetworkEvent.channelAdded(
      serverId: kServerId1, channelId: 'new', name: 'raids', channelType: 'text');

  testWidgets('a channel someone adds is listed at once', (tester) async {
    final c = await open(tester);
    expect(find.text('general'), findsOneWidget);
    store.names['new'] = 'raids';
    await hear(tester, c, added);
    expect(find.text('raids'), findsOneWidget);
    expect(find.text('general'), findsOneWidget);
  });

  testWidgets('a channel someone renames shows its new name', (tester) async {
    final c = await open(tester);
    store.names['b'] = 'lobby';
    await hear(
        tester,
        c,
        const NetworkEvent.channelRenamed(
            serverId: kServerId1, channelId: 'b', newName: 'lobby'));
    expect(find.text('lobby'), findsOneWidget);
    expect(find.text('news'), findsNothing);
  });

  const synced =
      NetworkEvent.syncCompleted(serverId: kServerId1, opsApplied: 1);

  testWidgets('a rename that arrives only as a finished sync shows too',
      (tester) async {
    final c = await open(tester);
    store.names['b'] = 'lobby';
    await hear(tester, c, synced);
    expect(find.text('lobby'), findsOneWidget);
    expect(find.text('news'), findsNothing);
  });

  testWidgets('a burst of syncs waits for the read that runs, then reads once more',
      (tester) async {
    var reads = 0;
    Completer<void>? hold;
    final c = await open(tester, extra: [
      serverChannelsProvider.overrideWith((ref, id) async {
        reads++;
        final channels = await ChannelListNotifier.fetchChannels(id);
        await hold?.future;
        return channels;
      }),
    ]);
    reads = 0;
    hold = Completer();
    for (var i = 0; i < 20; i++) {
      if (i == 19) store.names['b'] = 'lobby';
      await hear(tester, c, synced);
    }
    expect(reads, 1);
    hold.complete();
    await settle(tester);
    expect(reads, 2);
    // The last change came after the held read had its answer.
    expect(find.text('lobby'), findsOneWidget);

    // Nothing stays held back once the burst is over.
    store.names['b'] = 'hall';
    await hear(tester, c, synced);
    expect(reads, 3);
    expect(find.text('hall'), findsOneWidget);
  });

  testWidgets('a channel someone deletes leaves the list', (tester) async {
    final c = await open(tester);
    expect(find.text('news'), findsOneWidget);
    store.names.remove('b');
    await hear(
        tester,
        c,
        const NetworkEvent.channelRemoved(
            serverId: kServerId1, channelId: 'b'));
    expect(find.text('news'), findsNothing);
    expect(find.text('general'), findsOneWidget);
  });

  testWidgets("a channel made with the page's own button is listed",
      (tester) async {
    final c = await open(tester);
    await tester.tap(find.text('Create channel'));
    await settle(tester);
    await tester.enterText(find.byType(TextField).last, 'raids');
    await tester.pump();
    await tester.tap(find.text('Create'));
    await settle(tester);
    expect(store.asked, 'raids');
    store.names['new'] = 'raids';
    await hear(tester, c, added);
    expect(find.text('raids'), findsOneWidget);
  });

  testWidgets('Try again reads a list that failed to load again',
      (tester) async {
    store.broken = true;
    await open(tester);
    expect(find.text("Channels didn't load"), findsOneWidget);
    store.broken = false;
    await tester.tap(find.text('Try again'));
    await settle(tester);
    expect(find.text('general'), findsOneWidget);
  });
}
