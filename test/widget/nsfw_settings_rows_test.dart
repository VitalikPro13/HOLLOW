// Settings that list channels, on a computer, an open phone, one still waiting for the
// relay and a closed one (#137, paths 68, 71, 79, 80, 81, 83, 84 and the label question).
import 'dart:async';
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/models/channel_info.dart';
import 'package:hollow/src/core/providers/archive_provider.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/core/providers/storage_provider.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hollow_dialog.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/category_bulk_access_dialog.dart';
import 'package:hollow/src/ui/settings/manage_member_dialog.dart';
import 'package:hollow/src/ui/settings/notification_settings_section.dart';
import 'package:hollow/src/ui/settings/server_template.dart';
import 'package:hollow/src/ui/settings/storage_section.dart';

import '../helpers/nsfw_world.dart';
import '../helpers/optin_server.dart';
import '../helpers/test_data.dart';

/// What a gate lets this device do with a marked channel: list it, name it to staff.
const _gates = [
  ('hidden', AgeGateState(allowedHere: true, hiddenChannels: {kDark}), false, true),
  ('waiting for the relay', gHeld, false, false),
  ('closed', AgeGateState(allowedHere: false, hiddenChannels: {kDark}), false, false),
  ('shown', gShowing, true, true),
];

final _dark = find.textContaining('after-dark', findRichText: true);
final _nsfw = find.textContaining('NSFW', findRichText: true);

OptinServer _server(AgeGateState gate) => OptinServer(role: 'owner')
  ..allowsNsfw = gate.allowedHere
  ..showsNsfw = gate.showNsfwChannels
  ..labels['vip'] = optinLabel('vip', 'VIP', '#22C55E', access: true)
  ..labels['late'] = optinLabel('late', 'Late crowd', '#22C55E', access: true)
  ..labels['bare'] = optinLabel('bare', 'Bare', '#22C55E', access: true)
  ..channel('general', 'general')
  ..channel('mods', 'mod-room', see: ['vip'])
  ..channel('dark', 'after-dark', see: ['vip', 'late'])
  ..marked.add('dark')
  ..layout = '[{"type":"channel","channel_id":"general"},'
      '{"type":"category","name":"Late"},'
      '{"type":"channel","channel_id":"mods"},'
      '{"type":"channel","channel_id":"dark"}]';

List<Override> _gate(AgeGateState gate) => [
      ageGateModeProvider.overrideWithValue(AgeGateMode.phoneRemote),
      ageGateProvider.overrideWith(() => FixedGate(gate)),
    ];

late BuildContext _host;
late WidgetRef _ref;
ProviderContainer? _container;

Future<ProviderContainer> _pump(
    WidgetTester tester, OptinServer server, AgeGateState gate,
    {Widget? child, List<Override> extra = const []}) async {
  await _clear(tester);
  OptinApi.use(server);
  tester.view.physicalSize = const Size(900, 1600);
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final c = ProviderContainer(
      overrides: [...optinOverrides(server), ..._gate(gate), ...extra]);
  _container = c;
  c.read(selectedServerProvider.notifier).state = kServerId1;
  await c.read(channelListProvider.notifier).loadForServer(kServerId1);
  await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
          theme: HollowThemeData.dark(),
          home: Scaffold(body: SingleChildScrollView(
              child: Consumer(builder: (context, ref, _) {
            _host = context;
            _ref = ref;
            return child ?? const SizedBox();
          }))))));
  await settle(tester);
  return c;
}

Future<void> _clear(WidgetTester tester) async {
  await tester.pumpWidget(const SizedBox());
  // Its timers count against the test, which looks before the teardowns run.
  _container?.dispose();
  _container = null;
  await tester.pump(const Duration(minutes: 1));
}

void main() {
  for (final (what, gate, listed, named) in _gates) {
    testWidgets('path 71: storage has a row for a channel $what: $listed',
        (tester) async {
      await _pump(tester, _server(gate), gate,
          child: const StorageBreakdownView(),
          extra: [
            storageBreakdownProvider.overrideWith((ref) async =>
                storage_api.StorageBreakdown(
                    totalDbBytes: BigInt.from(9),
                    totalDiskBytes: BigInt.from(9),
                    vaultCacheBytes: BigInt.zero,
                    vaultShardBytes: BigInt.zero,
                    assetBlobBytes: BigInt.zero,
                    assetBlobCount: 0,
                    partialBytes: BigInt.zero,
                    partialCount: 0,
                    serverMediaBytes: BigInt.zero,
                    keptMediaBytes: BigInt.zero,
                    serverMessageCount: 0,
                    contexts: [
                      for (final id in ['dark', 'general', 'gone'])
                        storage_api.StorageContextUsage(
                            contextType: 'channel',
                            contextId: '$kServerId1:$id',
                            bytesDb: BigInt.from(9),
                            fileCount: 1),
                    ])),
          ]);
      await tester.tap(find.text('Show'));
      await settle(tester);
      expect(find.textContaining('general', findRichText: true), findsWidgets,
          reason: 'control');
      expect(find.textContaining('• #gone', findRichText: true), findsWidgets,
          reason: 'a deleted channel keeps the row that clears it');
      expect(_dark, listed ? findsWidgets : findsNothing);
      await _clear(tester);
    });

    testWidgets('path 79 and 80: notifications name a channel $what: $listed',
        (tester) async {
      await pumpOptinPage(tester, _server(gate), ServerSettingsPage.notifications,
          phone: true, extra: _gate(gate));
      expect(find.textContaining('general'), findsWidgets, reason: 'control');
      expect(_dark, listed ? findsWidgets : findsNothing);
      await _clear(tester);

      await _pump(tester, _server(gate), gate,
          child: ChannelOverrideList(serverId: kServerId1, onChanged: (_, _) {}));
      expect(find.text('general'), findsOneWidget, reason: 'control');
      expect(_dark, listed ? findsWidgets : findsNothing);
      await _clear(tester);
    });

    testWidgets('path 68: the Archive lists a channel $what: $listed',
        (tester) async {
      final c = await _pump(tester, _server(gate), gate);
      final groups = await c.read(archiveChannelListProvider.future);
      expect([for (final e in groups.expand((g) => g.channels)) e.channelId],
          ['general', 'mods', if (listed) 'dark']);
      await _clear(tester);
    });

    testWidgets('path 81: the member card names a marked channel $what: $named',
        (tester) async {
      await _pump(tester, _server(gate), gate);
      showManageMemberDialog(_host, serverId: kServerId1, peerId: 'p_nova');
      await settle(tester);
      expect(find.textContaining('mod-room'), findsWidgets, reason: 'control');
      expect(_dark, named ? findsWidgets : findsNothing);
      await _clear(tester);
    });

    testWidgets('path 83: "Set access for all" touches a channel $what: $named',
        (tester) async {
      final server = _server(gate);
      await _pump(tester, server, gate);
      Future<void> run() => runCategoryBulkAccess(
          context: _host,
          ref: _ref,
          serverId: kServerId1,
          categoryName: 'Late',
          channelIds: ['mods', 'dark']);
      Future<void> apply(int n) async {
        await tester.tap(find.byType(HollowToggle).first);
        await settle(tester);
        await tester.tap(find.text('Admin+'));
        await tester.pump();
        await tester.tap(find.text('Apply to $n'));
        await settle(tester);
      }

      unawaited(run());
      await settle(tester);
      final n = named ? 2 : 1;
      expect(
          find.textContaining(named
              ? 'Changes the 2 channels in this category now.'
              : 'Changes the 1 channel listed under Late. '),
          findsOneWidget);
      await apply(n);
      expect(server.calls, ['see mods admin', if (named) 'see dark admin']);
      expect(
          find.text(
              named ? 'Access changed on 2 channels' : 'Access changed on 1 channel'),
          findsOneWidget);
      await tester.pump(const Duration(seconds: 10));

      server.failWrites = true;
      unawaited(run());
      await settle(tester);
      await apply(n);
      expect(find.textContaining("#mod-room"), findsWidgets, reason: 'control');
      expect(_dark, named ? findsWidgets : findsNothing);
      expect(_nsfw, findsNothing);
      await _clear(tester);
    });
  }

  testWidgets('a channel marked while the access dialog is open is not named by '
      'its error on a closed phone', (tester) async {
    final server = _server(gLocked)..failWrites = true;
    final c = await _pump(tester, server, gLocked);
    Object? error;
    await applyCategoryBulkAccess(
        read: c.read,
        serverId: kServerId1,
        channelIds: ['dark'],
        access: const CategoryBulkAccess(
            changeVisibility: true,
            visMode: 'admin',
            visLabels: [],
            changePosting: false,
            postMode: 'everyone',
            postLabels: [])).catchError((Object e) => error = e);
    expect('$error', isNot(contains('after-dark')));
    expect('$error', contains('Try again'));
    await _clear(tester);
  });

  testWidgets('path 77: a closed phone hears the same about every label, whether it opens '
      'a hidden channel or none', (tester) async {
    Future<String> texts(String label, String action) async {
      final server = _server(gLocked);
      await pumpOptinPage(tester, server, ServerSettingsPage.labels,
          phone: true, extra: _gate(gLocked));
      final page = [
        for (final t in tester.widgetList<Text>(find.byType(Text)))
          t.data ?? t.textSpan?.toPlainText() ?? '',
      ];
      expect(page.join('\n'), isNot(contains('no channels yet')));
      await tester.tap(find.bySemanticsLabel('More for $label'));
      await settle(tester);
      await tester.tap(find.text(action));
      await settle(tester);
      if (action == 'Edit') {
        await tester.tap(find.text('Cosmetic').last);
        await tester.pump();
        await tester.tap(find.text('Save'));
        await settle(tester);
      }
      final question = find.descendant(
          of: find.byType(HollowDialog).last, matching: find.byType(Text));
      final said = [
        for (final t in tester.widgetList<Text>(question))
          t.data ?? t.textSpan?.toPlainText() ?? '',
      ].join('\n');
      expect(server.calls, isEmpty, reason: 'nothing is done before a yes');
      await _clear(tester);
      return said.replaceAll(label, 'X');
    }

    for (final (action, always) in [
      ('Edit', 'use any channel it opens, older messages too.'),
      ('Delete', 'any channel it opens for them.'),
    ]) {
      final hidden = await texts('Late crowd', action);
      expect(hidden, contains(always));
      expect(hidden, await texts('Bare', action));
      expect(hidden, isNot(contains('hidden')));
      final mixed = await texts('VIP', action);
      expect(mixed, contains('That includes #mod-room.'));
      expect(mixed, isNot(contains('after-dark')));
    }
  });

  group('path 84: a template', () {
    TemplateChannel ch(String id, String name,
            {bool nsfw = false, String type = 'text'}) =>
        TemplateChannel(templateId: id, name: name, channelType: type, nsfw: nsfw);
    ServerTemplate template(List<TemplateChannel> channels) => ServerTemplate(
        version: 1,
        name: 'Club',
        description: '',
        channels: channels,
        channelLayout: [
          for (final c in channels) {'type': 'channel', 'template_id': c.templateId},
        ]);
    TemplateDiff diff(ServerTemplate t, List<ChannelInfo> now,
            {bool namesMarked = true}) =>
        computeTemplateDiff(
            template: t,
            currentName: 'Club',
            currentDescription: '',
            currentIcon: null,
            currentChannels: now,
            namesMarked: namesMarked);

    Future<OptinServer> apply(WidgetTester tester, List<TemplateChannel> channels,
        {AgeGateState gate = gOpen,
        void Function(OptinServer s)? prepare,
        List<ChannelInfo> now = const []}) async {
      final server = OptinServer(role: 'owner');
      prepare?.call(server);
      await _pump(tester, server, gate);
      final t = template(channels);
      unawaited(applyServerTemplate(_host, _ref, kServerId1, t,
          diff(t, now, namesMarked: gate.namesMarked)));
      for (var i = 0; i < 130; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
      return server;
    }

    testWidgets('marks the very channel it made, of two with one name',
        (tester) async {
      final server = await apply(tester, [
        ch('t0', 'lounge'),
        ch('t1', 'lounge', type: 'voice', nsfw: true),
      ]);
      final made = server.channels.values.toList();
      expect(made.map((c) => c.channelType), ['text', 'voice']);
      expect(server.marked, {made[1].channelId});
      expect([for (final i in jsonDecode(server.layout) as List) i['channel_id']],
          [made[0].channelId, made[1].channelId]);
      await _clear(tester);
    });

    testWidgets('says it is applied when every mark is there, however late',
        (tester) async {
      final server = OptinServer(role: 'owner')..slowWrites = true;
      await _pump(tester, server, gOpen);
      final t = template([ch('t0', 'after-dark', nsfw: true)]);
      unawaited(applyServerTemplate(_host, _ref, kServerId1, t, diff(t, const [])));
      for (var i = 0; i < 70; i++) {
        await tester.pump(const Duration(milliseconds: 100));
      }
      expect(find.text('Template applied'), findsNothing);
      server.landSlow();
      await tester.pump(const Duration(milliseconds: 100));
      await settle(tester);
      expect(server.marked, hasLength(1));
      expect(find.text('Template applied'), findsOneWidget);
      await _clear(tester);
    });

    for (final (why, broken) in [
      ('is refused', (OptinServer s) => s.refuseNsfw = true),
      ('fails', (OptinServer s) => s.failNsfw = true),
      ('never lands', (OptinServer s) => s.slowNsfw = true),
    ]) {
      testWidgets('never says it is applied when a mark $why', (tester) async {
        final server = await apply(tester, [ch('t0', 'after-dark', nsfw: true)],
            prepare: broken);
        expect(server.channels, hasLength(1));
        expect(server.marked, isEmpty);
        expect(find.text('Template applied'), findsNothing);
        expect(find.textContaining('#after-dark'), findsWidgets);
        expect(_nsfw, findsWidgets);
        await _clear(tester);
      });
    }

    testWidgets('a closed phone removes no hidden channel, names none and says '
        'what marking does there', (tester) async {
      const now = [
        ChannelInfo(channelId: 'general', name: 'general'),
        ChannelInfo(channelId: 'photos', name: 'photos'),
        ChannelInfo(channelId: 'old', name: 'old'),
        ChannelInfo(channelId: 'dark', name: 'after-dark', nsfw: true),
      ];
      final t = template([
        ch('t0', 'general'),
        ch('t1', 'photos', nsfw: true),
        ch('t2', 'red-room', nsfw: true),
        ch('t3', 'books'),
      ]);
      await _pump(tester, OptinServer(role: 'owner'), gLocked);
      unawaited(showTemplateConfirmDialog(
          _host, t, diff(t, now, namesMarked: false)));
      await settle(tester);
      for (final name in ['photos', 'old', 'books']) {
        expect(find.text(name), findsOneWidget, reason: name);
      }
      expect(find.text('Apply and remove 1 channel'), findsOneWidget);
      expect(_dark, findsNothing);
      expect(find.textContaining('red-room'), findsNothing);
      expect(find.textContaining('1 new channel is marked NSFW'), findsOneWidget);
      expect(find.textContaining('will leave your list here'), findsOneWidget);
      await _clear(tester);

      final server = await apply(tester, t.channels,
          gate: gLocked,
          now: now,
          prepare: (s) => s
            ..channel('general', 'general')
            ..channel('photos', 'photos')
            ..channel('old', 'old')
            ..channel('dark', 'after-dark')
            ..marked.add('dark'));
      expect(server.channels.keys, contains('dark'));
      expect(server.channels.keys, isNot(contains('old')));
      expect(server.marked, hasLength(3));
      expect(server.layout, contains('"dark"'),
          reason: 'one missing from the layout is dropped for everyone');
      await _clear(tester);
    });

    test('with only a hidden channel too many, a closed phone has nothing to do',
        () {
      const now = [
        ChannelInfo(channelId: 'general', name: 'general'),
        ChannelInfo(channelId: 'dark', name: 'after-dark', nsfw: true),
      ];
      final t = template([ch('t0', 'general')]);
      expect(diff(t, now, namesMarked: false).isEmpty, isTrue);
      expect(diff(t, now).channelsToRemove.single.channelId, 'dark');
    });

    test('pairs channels of one name by their mark first', () {
      const now = [
        ChannelInfo(channelId: 'a', name: 'lounge', nsfw: true),
        ChannelInfo(channelId: 'b', name: 'lounge'),
      ];
      final d = diff(
          template([ch('t0', 'lounge'), ch('t1', 'lounge', nsfw: true)]), now);
      expect(d.channelsToMark, isEmpty);
      expect(d.matchedChannels, {'t0': 'b', 't1': 'a'});
    });
  });
}
