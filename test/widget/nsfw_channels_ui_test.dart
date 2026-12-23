// NSFW channels on screen (#137, part 2): the mark, the quiet line, the setting and
// its questions, and a phone with 18+ closed, which says nothing.
import 'dart:convert';

import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart' show RenderParagraph;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/providers/channel_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_settings_provider.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/components/hidden_channels_line.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/components/server_name_text.dart';
import 'package:hollow/src/ui/dialogs/export_archive_dialog.dart';
import 'package:hollow/src/ui/mobile/server/mobile_server_channels.dart';
import 'package:hollow/src/ui/server_settings/nsfw_channel.dart';
import 'package:hollow/src/ui/settings/network_section.dart';
import 'package:hollow/src/ui/settings/settings_place.dart'
    show settingsSearchHits;

import '../helpers/app_fonts.dart';
import '../helpers/optin_server.dart';
import '../helpers/test_data.dart';

class _Gate extends AgeGateNotifier {
  _Gate(this.initial);
  final AgeGateState initial;

  @override
  AgeGateState build() => initial;
}

const _off =
    AgeGateState(allowedHere: true, hiddenChannels: {'$kServerId1:dark'});
const _on = AgeGateState(allowedHere: true, showNsfwChannels: true);
const _locked =
    AgeGateState(allowedHere: false, hiddenChannels: {'$kServerId1:dark'});

List<Override> _gate(AgeGateState gate, AgeGateMode mode) => [
      ageGateModeProvider.overrideWithValue(mode),
      ageGateProvider.overrideWith(() => _Gate(gate)),
    ];

OptinServer _server({String role = 'owner', AgeGateState gate = _off}) =>
    OptinServer(role: role)
      ..allowsNsfw = gate.allowedHere
      ..showsNsfw = gate.showNsfwChannels
      ..labels['late'] = optinLabel('late', 'Late crowd', '#22C55E')
      ..labels['mix'] = optinLabel('mix', 'Everything', '#22C55E')
      ..channel('general', 'general')
      ..channel('photos', 'photos', see: ['mix'])
      ..channel('dark', 'after-dark', see: ['late', 'mix'])
      ..marked.add('dark')
      ..layout = '[{"type":"channel","channel_id":"general"},'
          '{"type":"category","name":"Late"},'
          '{"type":"channel","channel_id":"dark"},'
          '{"type":"category","name":"Day"},'
          '{"type":"channel","channel_id":"photos"}]';

/// Pumps [child] in a phone or a computer window over [server].
Future<ProviderContainer> _pump(
    WidgetTester tester, OptinServer server, Widget child,
    {AgeGateState gate = _off,
    AgeGateMode mode = AgeGateMode.desktop,
    Size size = const Size(1000, 800),
    double textScale = 1}) async {
  await _clear(tester);
  OptinApi.use(server);
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1;
  addTearDown(tester.view.reset);
  final c = ProviderContainer(
      overrides: [...optinOverrides(server), ..._gate(gate, mode)]);
  addTearDown(c.dispose);
  c.read(selectedServerProvider.notifier).state = kServerId1;
  await c.read(channelListProvider.notifier).loadForServer(kServerId1);
  await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
          theme: HollowThemeData.dark(),
          builder: (context, child) => MediaQuery(
              data: MediaQuery.of(context)
                  .copyWith(textScaler: TextScaler.linear(textScale)),
              child: child!),
          home: Scaffold(body: child))));
  await settle(tester);
  return c;
}

/// The old page goes before the next: its scopes cannot change container.
Future<void> _clear(WidgetTester tester) async {
  await tester.pumpWidget(const SizedBox());
  await tester.pump(const Duration(seconds: 1));
}

Future<ProviderContainer> _page(
    WidgetTester tester, OptinServer server, ServerSettingsPage page,
    {required AgeGateState gate,
    required AgeGateMode mode,
    bool phone = false,
    Size? size,
    double textScale = 1}) async {
  await _clear(tester);
  return pumpOptinPage(tester, server, page,
      phone: phone, size: size, textScale: textScale, extra: _gate(gate, mode));
}

Widget get _phoneList => const CustomScrollView(
    slivers: [MobileServerChannelList(serverId: kServerId1)]);

final _nsfw = find.textContaining('NSFW', findRichText: true);

void _testWidgets(String what, Future<void> Function(WidgetTester) body) =>
    testWidgets(what, (tester) async {
      await body(tester);
      await _clear(tester);
    });

void main() {
  setUpAll(loadAppFonts);

  _testWidgets('the phone list: badge when shown, a line when hidden, and '
      'nothing at all while 18+ is closed', (tester) async {
    await _pump(tester, _server(gate: _on), _phoneList,
        gate: _on, mode: AgeGateMode.phoneRemote);
    expect(find.text('after-dark'), findsOneWidget);
    expect(find.byType(NsfwBadge), findsOneWidget);
    expect(find.byType(HiddenChannelsLine), findsNothing);

    await _pump(tester, _server(), _phoneList, mode: AgeGateMode.phoneRemote);
    expect(find.text('after-dark'), findsNothing);
    expect(find.text('Late'), findsNothing, reason: 'its category would tell');
    expect(find.text('Day'), findsOneWidget);
    expect(find.text('1 NSFW channel hidden'), findsOneWidget);

    await _pump(tester, _server(gate: _locked), _phoneList,
        gate: _locked, mode: AgeGateMode.phoneRemote);
    expect(find.text('general'), findsOneWidget, reason: 'control');
    expect(_nsfw, findsNothing);
    expect(find.text('Late'), findsNothing);
  });

  for (final scale in [1.0, 2.0]) {
    _testWidgets('the phone list and the setting hold at 320 px, text x$scale',
        (tester) async {
      for (final gate in [_off, _on]) {
        await _pump(tester, _server(gate: gate), _phoneList,
            gate: gate,
            mode: AgeGateMode.phoneRemote,
            size: const Size(320, 640),
            textScale: scale);
        expect(tester.takeException(), isNull);
        await _pump(tester, _server(gate: gate),
            const SingleChildScrollView(child: NsfwSection()),
            gate: gate,
            mode: AgeGateMode.phoneLocal,
            size: const Size(320, 640),
            textScale: scale);
        expect(tester.takeException(), isNull);
      }
      await _page(tester, _server(), ServerSettingsPage.channels,
          phone: true,
          size: const Size(320, 640),
          textScale: scale,
          gate: _off, mode: AgeGateMode.phoneRemote);
      await tester.tap(find.text('after-dark'));
      await settle(tester);
      expect(tester.takeException(), isNull);
    });
  }

  _testWidgets('no word breaks on the Channels and Labels pages at 320 px, text x2',
      (tester) async {
    void whole(String text) {
      final p = tester.renderObject<RenderParagraph>(find
          .descendant(of: find.text(text).first, matching: find.byType(RichText))
          .first);
      expect(p.size.width, greaterThanOrEqualTo(p.getMinIntrinsicWidth(double.infinity)),
          reason: '"$text" breaks inside a word');
    }

    await _page(tester, _server(), ServerSettingsPage.channels,
        phone: true,
        size: const Size(320, 2400),
        textScale: 2,
        gate: _off,
        mode: AgeGateMode.phoneRemote);
    await tester.tap(find.text('general'));
    await settle(tester);
    for (final row in ['Slow mode', 'Media only', 'Temporary access']) {
      whole(row);
    }
    expect(tester.takeException(), isNull);
    await _page(tester, _server(), ServerSettingsPage.labels,
        phone: true,
        size: const Size(320, 1200),
        textScale: 2,
        gate: _off,
        mode: AgeGateMode.phoneRemote);
    expect(tester.takeException(), isNull, reason: 'nothing overflows');
    whole('Late crowd');
    whole('Give to members');
  });

  _testWidgets('the setting: who has it, and its question', (tester) async {
    const section = SingleChildScrollView(child: NsfwSection());
    await _pump(tester, _server(gate: _locked), section,
        gate: _locked, mode: AgeGateMode.phoneRemote);
    expect(find.byType(HollowToggle), findsNothing);
    expect(_nsfw, findsNothing);

    await _pump(tester, _server(gate: _locked), section,
        gate: _locked, mode: AgeGateMode.phoneLocal);
    expect(find.text('Allow NSFW on this phone'), findsOneWidget);
    expect(find.text('Show NSFW channels'), findsNothing);

    await _pump(tester, _server(), section, mode: AgeGateMode.phoneRemote);
    expect(find.text('Show NSFW channels'), findsOneWidget);
    expect(find.byType(HollowToggle), findsOneWidget);

    final server = _server();
    await _pump(tester, server, section);
    expect(find.text('Allow NSFW on my phones'), findsOneWidget);
    await tester.tap(find.byType(HollowToggle).first);
    await settle(tester);
    expect(find.text('Show NSFW channels?'), findsOneWidget);
    expect(server.calls, isEmpty, reason: 'it asks first');
    await tester.tap(find.text('Show them'));
    await settle(tester);
    expect(server.calls, ['show nsfw true']);
  });

  test('the settings search follows the rows', () {
    List<String> found(AgeGateMode mode, {bool named = true}) => [
          for (final e in settingsSearchHits('nsfw', mode, nsfwNamed: named))
            if (e.label.contains('NSFW')) e.label,
        ];
    expect(found(AgeGateMode.desktop),
        ['Show NSFW channels', 'Allow NSFW on my phones']);
    expect(found(AgeGateMode.phoneRemote), ['Show NSFW channels']);
    expect(found(AgeGateMode.phoneRemote, named: false), isEmpty);
    expect(found(AgeGateMode.phoneLocal, named: false),
        ['Allow NSFW on this phone']);
  });

  _testWidgets('Channels lists a hidden channel to a manager and takes the mark '
      'back', (tester) async {
    final server = _server();
    await _page(tester, server, ServerSettingsPage.channels,
        gate: _off, mode: AgeGateMode.desktop);
    expect(find.byType(NsfwBadge), findsOneWidget);
    await tester.tap(find.textContaining('after-dark', findRichText: true));
    await settle(tester);
    expect(find.text(kNsfwChannelSubtitle), findsOneWidget);
    // Media only, then the mark.
    await tester.tap(find.byType(HollowToggle).at(1));
    await settle(tester);
    expect(server.calls, ['nsfw dark false']);
    expect(find.byType(NsfwBadge), findsNothing);
  });

  _testWidgets('a closed phone asks before a mark, and its Channels page leaves '
      'marked ones out but keeps them in the order it saves', (tester) async {
    final server = _server(gate: _locked);
    final c = await _page(tester, server, ServerSettingsPage.channels,
        phone: true, gate: _locked, mode: AgeGateMode.phoneRemote);
    expect(find.text('after-dark'), findsNothing);
    expect(find.text('Late'), findsNothing);
    expect(find.text('Day'), findsOneWidget);
    // photos goes to the top, over channels the page does not list.
    final list =
        tester.widget<ReorderableListView>(find.byType(ReorderableListView));
    expect(list.itemCount, 3);
    list.onReorderItem!(2, 1);
    await settle(tester);
    await tester.tap(find.text('Save layout'));
    await settle(tester);
    await tester.pump(const Duration(seconds: 2));
    expect([
      for (final i in jsonDecode(server.layout) as List)
        (i as Map)['channel_id'] ?? i['name'],
    ], [
      'general',
      'photos',
      'Late',
      'dark',
      'Day',
    ], reason: 'under the row above it, and every channel is still there');
    server.calls.clear();
    await tester.tap(find.text('general'));
    await settle(tester);
    await tester.ensureVisible(find.text(kNsfwChannelTitle));
    // Media only, then the mark.
    await tester.tap(find.byType(HollowToggle).at(1));
    await settle(tester);
    expect(find.text('Mark #general as NSFW?'), findsOneWidget);
    expect(server.calls, isEmpty);
    await tester.tap(find.text('Cancel'));
    await settle(tester);
    expect(server.calls, isEmpty);
    expect(c.read(channelListProvider), isNotNull);
  });

  _testWidgets('path 76: the menu marks and unmarks, and a failed write takes it back',
      (tester) async {
    final server = _server(gate: _on);
    late BuildContext screen;
    final c = await _pump(tester, server, Builder(builder: (context) {
      screen = context;
      return const SizedBox();
    }), gate: _on);
    bool marked() => c.read(channelListProvider)['general']!.nsfw;
    Future<void> toggle() async {
      await toggleChannelNsfw(screen, c.read, kServerId1,
          c.read(channelListProvider)['general']!);
      await settle(tester);
    }

    await toggle();
    expect((server.calls.last, marked()), ('nsfw general true', true));
    await toggle();
    expect((server.calls.last, marked()), ('nsfw general false', false));
    server.failWrites = true;
    await toggle();
    expect(marked(), isFalse);
    expect(find.text('Could not update channel'), findsOneWidget);
    await tester.pump(const Duration(seconds: 10));
  });

  for (final phone in [false, true]) {
    _testWidgets('Profile names no hidden channel${phone ? ' on a phone' : ''}',
        (tester) async {
      final mode = phone ? AgeGateMode.phoneRemote : AgeGateMode.desktop;
      await _page(
          tester, _server(role: 'member'), ServerSettingsPage.profile,
          phone: phone, gate: _off, mode: mode);
      expect(find.textContaining('after-dark'), findsNothing);
      expect(find.text('Opens 1 NSFW channel, hidden on this device'),
          findsOneWidget);
      expect(
          find.text('Opens #photos. Opens 1 NSFW channel, hidden on this device'),
          findsOneWidget);

      await _page(tester, _server(role: 'member', gate: _on),
          ServerSettingsPage.profile,
          phone: phone, gate: _on, mode: mode);
      expect(find.text('Opens #after-dark'), findsOneWidget);
    });
  }

  _testWidgets('a closed iPhone says the word nowhere in Profile and Labels',
      (tester) async {
    for (final page in [ServerSettingsPage.profile, ServerSettingsPage.labels]) {
      await _page(tester, _server(gate: _locked), page,
          phone: true, gate: _locked, mode: AgeGateMode.phoneRemote);
      expect(find.textContaining('photos'), findsWidgets, reason: 'control');
      expect(_nsfw, findsNothing, reason: '$page');
      expect(find.textContaining('after-dark'), findsNothing, reason: '$page');
    }
  });

  _testWidgets('a server export says what this device left out', (tester) async {
    for (final (gate, says) in [(_off, true), (_locked, false), (_on, false)]) {
      await _pump(tester, _server(gate: gate), Builder(builder: (context) {
        return TextButton(
            onPressed: () => showExportArchiveDialog(context,
                isDm: false,
                isServer: true,
                serverId: kServerId1,
                channels: const [],
                name: 'Night Market',
                messageCount: 3),
            child: const Text('go'));
      }), gate: gate, mode: AgeGateMode.phoneRemote);
      await tester.tap(find.text('go'));
      await settle(tester);
      expect(find.textContaining("so it isn't in the archive"),
          says ? findsOneWidget : findsNothing);
      if (!says) expect(_nsfw, findsNothing);
    }
  });
}
