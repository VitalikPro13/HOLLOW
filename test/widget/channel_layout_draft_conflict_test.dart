/// A channel list staged on the Channels page and saved after the saved one
/// changed: a layout write replaces the whole list for every member, so Save asks
/// whose list stays instead of writing over someone else's.
library;

import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/channel_layout.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/mobile/mobile_server_settings_route.dart';
import 'package:hollow/src/ui/server_settings/pages/channels_page.dart';
import 'package:hollow/src/ui/server_settings/server_settings_place.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

const _s = kServerId1;
const _title = 'The channel list changed';

String _words(String json) => [
      for (final i in parseLayoutJson(json))
        switch (i) {
          CategoryItem(:final name) => name,
          ChannelItem(:final channelId) => channelId,
          SeparatorItem() => '-',
        }
    ].join(' ');

/// Lowercase words are channels, `-` a divider, the rest categories.
String _json(String words) => jsonEncode([
      for (final w in words.split(' '))
        if (w == '-')
          {'type': 'separator'}
        else if (w == w.toLowerCase())
          // Key order and spare fields are the store's own business.
          {'channel_id': w, 'type': 'channel'}
        else
          {'name': w, 'type': 'category'},
    ]);

class _Store implements RustLibApi {
  var channels = <String>[];
  var layout = '';

  /// Our writes stay queued in the node while this is set.
  bool slow = false;

  /// The channel list cannot be read while this is set.
  bool noChannels = false;
  final writes = <String>[];

  void reset() {
    channels = ['b1', 'b2', 'b3'];
    layout = _json('Reading b1 b2 Cellar b3');
    slow = false;
    noChannels = false;
    writes.clear();
  }

  @override
  Future<List<crdt_api.ChannelFfi>> crateApiCrdtGetServerChannels(
          {required String serverId}) async {
    if (noChannels) throw 'Message store is not open';
    return [
        for (final id in channels)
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
  Future<String> crateApiCrdtGetChannelLayout({required String serverId}) async =>
      layout;

  @override
  Future<void> crateApiCrdtUpdateChannelLayout(
      {required String serverId, required String layoutJson}) async {
    writes.add(_words(layoutJson));
    if (!slow) layout = _json(_words(layoutJson));
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Servers extends ServerListNotifier {
  @override
  Map<String, ServerInfo> build() => testServers;

  /// What any change to a server does here: a new entry, equal or not.
  void touch() => state = {...state, _s: state[_s]!.copyWith()};
}

void main() {
  final store = _Store();

  /// Whether the settings place is open.
  final shown = ValueNotifier(true);
  setUpAll(() => RustLib.initMock(api: store));
  setUp(() {
    store.reset();
    shown.value = true;
  });

  Future<void> beat(WidgetTester t) async {
    for (var i = 0; i < 6; i++) {
      await t.pump(const Duration(milliseconds: 100));
    }
  }

  Future<ProviderContainer> open(WidgetTester tester,
      {bool phone = false}) async {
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
              : ValueListenableBuilder(
                  valueListenable: shown,
                  child: const ForeignServerSettingsScope(
                    serverId: _s,
                    child: Column(children: [
                      Expanded(
                          child: SettingsScrollView(
                              padding: EdgeInsets.zero,
                              page: ChannelsPage(serverId: _s))),
                      ServerSettingsUnsavedBar(serverId: _s, onChannels: true),
                    ]),
                  ),
                  builder: (_, on, place) => on ? place! : const SizedBox(),
                ),
        ),
      ),
    ));
    if (phone) await tester.tap(find.text('open'));
    await beat(tester);
    return c;
  }

  Object? staged(ProviderContainer c) => c.read(channelLayoutDraftProvider(_s));

  Future<void> press(WidgetTester t, String button) async {
    await t.pump(const Duration(seconds: 5));
    await t.tap(find.text(button).last);
    await beat(t);
  }

  /// Someone else's change lands in the store and the node says so.
  Future<void> theirs(WidgetTester t, ProviderContainer c, String words) async {
    store.layout = _json(words);
    (c.read(serverListProvider.notifier) as _Servers).touch();
    await beat(t);
  }

  Future<void> done(WidgetTester t) => t.pump(const Duration(seconds: 12));

  for (final phone in [false, true]) {
    final where = phone ? 'phone' : 'computer';
    testWidgets("$where: a list saved over someone's change asks, and writes only "
        'what is kept', (tester) async {
      final c = await open(tester, phone: phone);
      await press(tester, 'Divider');
      await theirs(tester, c, 'Library b1 b2 Cellar b3');
      await press(tester, 'Save layout');
      expect(find.text(_title), findsOneWidget);
      expect(store.writes, isEmpty);

      // Leaving the question decides nothing.
      await tester.tapAt(const Offset(4, 4));
      await beat(tester);
      expect(find.text(_title), findsNothing);
      expect(store.writes, isEmpty);
      expect(staged(c), isNotNull);

      await press(tester, 'Save layout');
      await press(tester, 'Keep my version');
      expect(store.writes, ['Reading b1 b2 Cellar b3 -']);
      expect(staged(c), isNull);
      expect(find.text('Channel list saved'), findsOneWidget);
      await done(tester);
    });

    testWidgets('$where: taking the saved list drops the draft and writes nothing',
        (tester) async {
      final c = await open(tester, phone: phone);
      await press(tester, 'Divider');
      await theirs(tester, c, 'Library b1 b2 Cellar b3');
      await press(tester, 'Save layout');
      await press(tester, 'Use the saved list');
      expect(store.writes, isEmpty);
      expect(staged(c), isNull);
      expect(find.text('Library'), findsOneWidget);
      expect(find.text('Reading'), findsNothing);
      expect(find.text('Save layout'), findsNothing);
      expect(find.text('Channel list saved'), findsNothing);
      // The next draft starts from what was taken.
      await press(tester, 'Divider');
      await press(tester, 'Save layout');
      expect(store.writes, ['Library b1 b2 Cellar b3 -']);
      await done(tester);
    });
  }

  testWidgets('a change that lands while the question is open is asked about too',
      (tester) async {
    final c = await open(tester);
    await press(tester, 'Divider');
    await theirs(tester, c, 'Library b1 b2 Cellar b3');
    await press(tester, 'Save layout');
    await theirs(tester, c, 'Library b1 b2 Vault b3');
    await press(tester, 'Keep my version');
    expect(find.text(_title), findsOneWidget);
    expect(store.writes, isEmpty);
    await press(tester, 'Keep my version');
    expect(store.writes, ['Reading b1 b2 Cellar b3 -']);
    await done(tester);
  });

  testWidgets('the start of a draft is its first edit, not its last',
      (tester) async {
    final c = await open(tester);
    await press(tester, 'Divider');
    await theirs(tester, c, 'Library b1 b2 Cellar b3');
    await press(tester, 'Divider');
    await press(tester, 'Save layout');
    expect(find.text(_title), findsOneWidget);
    expect(store.writes, isEmpty);
    await press(tester, 'Use the saved list');
    await done(tester);
  });

  for (final (what, channels, words, wrote) in [
    ('a new channel', ['b1', 'b2', 'b3', 'b4'], 'Reading b1 b2 Cellar b3',
      'Reading b1 b2 Cellar b3 - b4'),
    ('a new channel placed last', ['b1', 'b2', 'b3', 'b4'],
      'Reading b1 b2 Cellar b3 b4', 'Reading b1 b2 Cellar b3 - b4'),
    ('a deleted channel', ['b1', 'b3'], 'Reading b1 Cellar b3',
      'Reading b1 Cellar b3 -'),
    ('a change taken back', ['b1', 'b2', 'b3'], 'Reading b1 b2 Cellar b3',
      'Reading b1 b2 Cellar b3 -'),
  ]) {
    testWidgets('$what is no conflict', (tester) async {
      final c = await open(tester);
      await press(tester, 'Divider');
      if (what.contains('taken back')) await theirs(tester, c, 'Library b1 b2 b3');
      store.channels = channels;
      await theirs(tester, c, words);
      await press(tester, 'Save layout');
      expect(find.text(_title), findsNothing);
      expect(store.writes, [wrote]);
      await done(tester);
    });
  }

  for (final slow in [false, true]) {
    testWidgets("our own save settling${slow ? ' in a slow node' : ''} is nobody "
        "else's edit", (tester) async {
      final c = await open(tester);
      store.slow = slow;
      await press(tester, 'Divider');
      await tester.tap(find.text('Save layout'));
      await tester.pump(const Duration(milliseconds: 100));
      expect(store.writes, hasLength(1));
      // The node speaks before it has our write.
      (c.read(serverListProvider.notifier) as _Servers).touch();
      await tester.pump(const Duration(milliseconds: 100));
      await tester.tap(find.text('Divider'));
      await tester.pump(const Duration(milliseconds: 100));
      expect(staged(c), isNotNull);
      await tester.pump(const Duration(seconds: 2));
      if (slow) {
        store.layout = _json(store.writes.single);
        store.slow = false;
      }
      (c.read(serverListProvider.notifier) as _Servers).touch();
      await tester.pump(const Duration(seconds: 2));
      await tester.pump(const Duration(seconds: 2));
      await tester.tap(find.text('Save layout'));
      await beat(tester);
      expect(find.text(_title), findsNothing);
      expect(store.writes.last, 'Reading b1 b2 Cellar b3 - -');
      await done(tester);
    });
  }

  testWidgets('a place that closes under the question writes nothing',
      (tester) async {
    final c = await open(tester);
    await press(tester, 'Divider');
    await theirs(tester, c, 'Library b1 b2 Cellar b3');
    await press(tester, 'Save layout');
    shown.value = false;
    await beat(tester);
    await tester.tap(find.text('Keep my version'));
    await beat(tester);
    expect(tester.takeException(), isNull);
    expect(store.writes, isEmpty);
    expect(staged(c), isNotNull);
    await done(tester);
  });

  testWidgets('a channel placed since that our list does not hold yet asks',
      (tester) async {
    final c = await open(tester);
    await press(tester, 'Divider');
    store.channels.add('b4');
    store.noChannels = true;
    await theirs(tester, c, 'Reading b1 b4 b2 Cellar b3');
    await press(tester, 'Save layout');
    expect(find.text(_title), findsOneWidget);
    expect(store.writes, isEmpty);
    await done(tester);
  });

  testWidgets('a draft put back to where it began is none, so what others save '
      'shows', (tester) async {
    final c = await open(tester);
    await press(tester, 'Divider');
    expect(staged(c), isNotNull);
    c.read(channelLayoutDraftProvider(_s).notifier).stage(
        parseLayoutJson(store.layout),
        ProviderScope.containerOf(tester.element(find.byType(ChannelsPage)))
            .read(channelLayoutProvider.notifier));
    await beat(tester);
    expect(staged(c), isNull);
    await theirs(tester, c, 'Library b1 b2 Cellar b3');
    expect(find.text('Library'), findsOneWidget);
    expect(find.text('Save layout'), findsNothing);
    await done(tester);
  });
}
