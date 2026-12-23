/// Server settings > Channels on a phone, for a server that is not the selected
/// one: the page keeps its own channel list, and what changes in the server while
/// it is open shows there without reopening it.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/event_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/api/network.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// The store behind the FFI. Any other call never answers, so nothing fails or
/// retries on a timer.
class _Store implements RustLibApi {
  final names = <String, String>{};

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async =>
      [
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
    names['new'] = name;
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
  setUp(() => store.names
    ..clear()
    ..['general'] = 'general');

  Future<void> settle(WidgetTester tester) async {
    for (var i = 0; i < 6; i++) {
      await tester.pump(const Duration(milliseconds: 120));
    }
  }

  Finder row(String name) => find.textContaining(name, findRichText: true);

  /// The page as the chat list opens it, with another server selected.
  Future<ProviderContainer> open(WidgetTester tester) async {
    tester.view.physicalSize = const Size(375, 812);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      eventStreamProvider.overrideWith(EventStreamNotifier.new),
      myPermissionsProvider(kServerId1)
          .overrideWith((_) async => Permission.all),
      myRoleProvider(kServerId1).overrideWith((_) async => 'owner'),
      serverSettingProvider.overrideWith((ref, a) async => ''),
      serverLabelsProvider(kServerId1).overrideWith((_) async => const []),
      channelGrantsProvider.overrideWith((ref, a) async => const []),
    ]));
    addTearDown(c.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Consumer(
          builder: (context, ref, _) => Scaffold(
            body: TextButton(
              onPressed: () =>
                  const MobileServerSettingsRoute(serverId: kServerId1)
                      .openPage(context, ref, ServerSettingsPage.channels),
              child: const Text('open'),
            ),
          ),
        ),
      ),
    ));
    await tester.tap(find.text('open'));
    await settle(tester);
    expect(row('general'), findsWidgets);
    return c;
  }

  Future<void> hear(
      WidgetTester tester, ProviderContainer c, NetworkEvent event) async {
    c.read(eventStreamProvider.notifier).debugDispatch(event);
    await settle(tester);
  }

  testWidgets('a channel made on the page is listed at once', (tester) async {
    final c = await open(tester);
    await tester.tap(find.text('New channel'));
    await settle(tester);
    await tester.enterText(find.byType(TextField).last, 'raids');
    await tester.pump();
    await tester.tap(find.text('Create'));
    await settle(tester);
    expect(store.names['new'], 'raids');
    await hear(
        tester,
        c,
        const NetworkEvent.channelAdded(
            serverId: kServerId1,
            channelId: 'new',
            name: 'raids',
            channelType: 'text'));
    expect(row('raids'), findsWidgets);
  });

  testWidgets('a rename and a delete from elsewhere show too', (tester) async {
    final c = await open(tester);
    store.names['general'] = 'lobby';
    await hear(
        tester,
        c,
        const NetworkEvent.channelRenamed(
            serverId: kServerId1, channelId: 'general', newName: 'lobby'));
    expect(row('lobby'), findsWidgets);
    store.names
      ..clear()
      ..['b'] = 'news';
    await hear(
        tester,
        c,
        const NetworkEvent.channelRemoved(
            serverId: kServerId1, channelId: 'general'));
    expect(row('lobby'), findsNothing);
    expect(row('news'), findsWidgets);
  });
}
