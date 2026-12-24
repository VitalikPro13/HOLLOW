/// The Channels settings page before a server's channels are read: "Divider",
/// "New category" and a drag stage nothing and say why. A list staged without its
/// channels put them all under the last category, and Save wrote that for everyone.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/friendly_error.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/pages/channels_page.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _s = kServerId1;
const _didNotLoad = "The channel list didn't load";

/// One server: Reading (b1, b2), Cellar (b3). Either read can fail.
class _Store implements RustLibApi {
  bool noChannels = false;
  bool noLayout = false;

  /// Reads in flight, answered when the test says so.
  Completer<void>? hold;
  var layout = '';
  final writes = <String>[];

  void reset() {
    noChannels = noLayout = false;
    hold = null;
    layout = layoutToJson(const [
      CategoryItem('Reading'),
      ChannelItem('b1'),
      ChannelItem('b2'),
      CategoryItem('Cellar'),
      ChannelItem('b3'),
    ]);
    writes.clear();
  }

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
      {required String serverId}) async {
    await hold?.future;
    if (noChannels) throw 'Message store is not open';
    return [
      for (final id in ['b1', 'b2', 'b3'])
        crdt_api.ChannelFfi(
          nsfw: false,
          nsfwHidden: false,
          channelId: id,
          name: 'name-$id',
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
        ),
    ];
  }

  @override
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async {
    if (noLayout) throw 'Message store is not open';
    return layout;
  }

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
      {required String serverId, required String layoutJson}) async {
    layout = layoutJson;
    writes.add([
      for (final i in parseLayoutJson(layoutJson))
        switch (i) {
          CategoryItem(:final name) => name,
          ChannelItem(:final channelId) => channelId,
          SeparatorItem() => '-',
        }
    ].join(' '));
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;
  void touch() => state = {...state, _s: state[_s]!.copyWith()};
}

void main() {
  final store = _Store();
  setUpAll(() => RustLib.initMock(api: store));
  setUp(store.reset);

  Future<void> beat(WidgetTester t) async {
    for (var i = 0; i < 6; i++) {
      await t.pump(const Duration(milliseconds: 100));
    }
  }

  /// The page as a phone or a computer shows it, for a server not selected.
  Future<ProviderContainer> open(WidgetTester tester,
      {required bool phone}) async {
    tester.view.physicalSize =
        phone ? const Size(375, 812) : const Size(1000, 900);
    tester.view.devicePixelRatio = 1;
    addTearDown(tester.view.reset);
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      serverListProvider.overrideWith(_Servers.new),
      myPermissionsProvider(_s).overrideWith((_) async => Permission.all),
      myRoleProvider(_s).overrideWith((_) async => 'owner'),
      serverSettingProvider.overrideWith((ref, a) async => ''),
      serverLabelsProvider(_s).overrideWith((_) async => const []),
      channelGrantsProvider.overrideWith((ref, a) async => const []),
    ]));
    addTearDown(c.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        theme: HollowThemeData.dark(),
        home: Scaffold(
          body: phone
              ? Consumer(
                  builder: (context, ref, _) => TextButton(
                        onPressed: () =>
                            const MobileServerSettingsRoute(serverId: _s)
                                .openPage(
                                    context, ref, ServerSettingsPage.channels),
                        child: const Text('open'),
                      ))
              : const ForeignServerSettingsScope(
                  serverId: _s,
                  child: Column(children: [
                    Expanded(
                        child: SettingsScrollView(
                            padding: EdgeInsets.zero,
                            page: ChannelsPage(serverId: _s))),
                    ServerSettingsUnsavedBar(serverId: _s, onChannels: true),
                  ]),
                ),
        ),
      ),
    ));
    if (phone) await tester.tap(find.text('open'));
    await beat(tester);
    return c;
  }

  Object? staged(ProviderContainer c) => c.read(channelLayoutDraftProvider(_s));

  /// Past the toast of the last press.
  Future<void> press(WidgetTester t, String button) async {
    await t.pump(const Duration(seconds: 5));
    await t.tap(find.text(button).last);
    await beat(t);
  }

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'computer';
    for (final (what, fail) in <(String, void Function(bool))>[
      ('channel list', (no) => store.noChannels = no),
      ('layout', (no) => store.noLayout = no),
      ('list and layout', (no) => store.noChannels = store.noLayout = no),
    ]) {
      testWidgets('$where, $what not read: "Divider" stages nothing and says so, '
          'then works', (tester) async {
        fail(true);
        final c = await open(tester, phone: phone);
        expect(find.text('No channels yet'), findsNothing,
            reason: 'not read is not empty');
        expect(find.text('Reading'), findsNothing,
            reason: 'nor is it a list of empty categories');
        await press(tester, 'Divider');
        expect(find.text(kChannelsNotLoaded), findsOneWidget);
        expect(staged(c), isNull);
        expect(find.text('Save layout'), findsNothing);
        // That press read it again, so the next one has something to edit.
        fail(false);
        await press(tester, 'Divider');
        await press(tester, 'Divider');
        expect(find.textContaining('name-b1', findRichText: true), findsWidgets);
        await press(tester, 'Save layout');
        expect(store.writes.single, 'Reading b1 b2 Cellar b3 -');
        await tester.pump(const Duration(seconds: 5));
      });
    }

    testWidgets('$where: a channel list that cannot be read says so and can be '
        'tried again', (tester) async {
      store.hold = Completer();
      store.noChannels = true;
      final c = await open(tester, phone: phone);
      await tester.pump(const Duration(seconds: 2));
      expect(find.text(_didNotLoad), findsNothing, reason: 'still loading');
      expect(find.byType(HollowSpinner), findsOneWidget);
      store.hold!.complete();
      store.hold = null;
      await beat(tester);
      expect(find.text(_didNotLoad), findsOneWidget);
      expect(find.byType(HollowSpinner), findsNothing);

      // A second failure says it again, after the wait has shown.
      store.hold = Completer();
      await tester.tap(find.text('Try again'));
      await tester.pump(const Duration(seconds: 2));
      expect(find.text(_didNotLoad), findsNothing);
      expect(find.byType(HollowSpinner), findsOneWidget);
      store.hold!.complete();
      store.hold = null;
      await beat(tester);
      expect(find.text(_didNotLoad), findsOneWidget);

      store.noChannels = false;
      await tester.tap(find.text('Try again'));
      await beat(tester);
      expect(find.text(_didNotLoad), findsNothing);
      expect(find.text('Cellar'), findsOneWidget);
      // A later read that fails keeps the list there is.
      store.noChannels = true;
      (c.read(serverListProvider.notifier) as _Servers).touch();
      await beat(tester);
      expect(find.text(_didNotLoad), findsNothing);
      expect(find.text('Cellar'), findsOneWidget);
    });

    testWidgets('$where: Try again reads the layout too', (tester) async {
      store.noChannels = store.noLayout = true;
      await open(tester, phone: phone);
      store.noChannels = store.noLayout = false;
      await tester.tap(find.text('Try again'));
      await beat(tester);
      expect(find.text('Cellar'), findsOneWidget);
    });

    testWidgets('$where: "New category" says it in its dialog and keeps the name',
        (tester) async {
      store.noChannels = true;
      final c = await open(tester, phone: phone);
      await press(tester, 'New category');
      await tester.enterText(find.byType(EditableText).last, 'Attic');
      await tester.pump();
      await tester.tap(find.text('Add'));
      await beat(tester);
      expect(find.text(kChannelsNotLoaded), findsOneWidget);
      expect(find.text('Attic'), findsOneWidget);
      expect(staged(c), isNull);
      store.noChannels = false;
      await press(tester, 'Add');
      await press(tester, 'Add');
      await press(tester, 'Save layout');
      expect(store.writes.single, 'Reading b1 b2 Cellar b3 Attic');
      await tester.pump(const Duration(seconds: 5));
    });

    testWidgets('$where: a drag with no layout read stages nothing and says so',
        (tester) async {
      store.noLayout = true;
      final c = await open(tester, phone: phone);
      tester
          .widget<ReorderableListView>(find.byType(ReorderableListView))
          .onReorderItem!(0, 2);
      await beat(tester);
      expect(find.text(kChannelsNotLoaded), findsOneWidget);
      expect(staged(c), isNull);
      await tester.pump(const Duration(seconds: 5));
    });
  }

  test('a failed read is told for the server asked for, until something else opens',
      () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final list = c.read(channelListProvider.notifier);
    var told = 0;
    c.listen(channelListProvider, (_, _) => told++);
    Future<void> fails() async {
      store.noChannels = true;
      await list.loadForServer(_s);
      expect(list.failed(_s), isTrue);
      expect(list.failed(kServerId2), isFalse);
      store.noChannels = false;
    }

    await fails();
    expect(told, 1);
    list.clear();
    expect(list.failed(_s), isFalse);
    await fails();
    list.setChannels(const {}, serverId: kServerId2);
    expect(list.failed(_s), isFalse);
    await fails();
    await list.loadForServer(kServerId2);
    expect(list.failed(_s), isFalse);

    // Its answer comes after another server was opened.
    store.noChannels = true;
    store.hold = Completer();
    final late = list.loadForServer(_s);
    list.setChannels(const {}, serverId: kServerId2);
    store.hold!.complete();
    await late;
    expect(list.failed(_s), isFalse);
  });

  test('a read that fails after its list is gone is not an error', () async {
    store.noChannels = true;
    store.hold = Completer();
    final c = ProviderContainer();
    final list = c.read(channelListProvider.notifier);
    final read = list.loadForServer(_s);
    c.dispose();
    store.hold!.complete();
    await read;
  });

  test('a staged list is not saved, nor asked about, where the saved one is not read',
      () async {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    final list = c.read(channelListProvider.notifier);
    final layout = c.read(channelLayoutProvider.notifier);
    final draft = c.read(channelLayoutDraftProvider(_s).notifier);
    await list.loadForServer(_s);
    await layout.loadForServer(_s);
    draft.stage(const [ChannelItem('b1')], layout);
    layout.clear();
    expect(() => draft.save(c.read(channelListProvider), layout),
        throwsA(isA<FriendlyException>()));
    expect(staged(c), isNotNull);
    expect(store.writes, isEmpty);
  });

  test('nothing is staged before both are read, whoever asks', () async {
    for (final listFirst in [true, false]) {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      final list = c.read(channelListProvider.notifier);
      final layout = c.read(channelLayoutProvider.notifier);
      final draft = c.read(channelLayoutDraftProvider(_s).notifier);
      void stage() => draft.stage([
            ...draft.shown(
                c.read(channelListProvider), c.read(channelLayoutProvider)),
            const CategoryItem('New'),
          ], layout);
      listFirst ? await list.loadForServer(_s) : await layout.loadForServer(_s);
      expect(stage, throwsA(isA<FriendlyException>()), reason: '$listFirst');
      expect(staged(c), isNull, reason: '$listFirst');
      await list.loadForServer(_s);
      await layout.loadForServer(_s);
      stage();
      draft.save(c.read(channelListProvider), layout);
      expect(store.writes.last, 'Reading b1 b2 Cellar b3 New');
      store.reset();
    }
  });
}
