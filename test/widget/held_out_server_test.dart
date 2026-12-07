/// A server our own app no longer counts us in (R-CR-19): it keeps its name on
/// the rail, opens to "You may no longer be a member" with Leave, and its chat
/// says so in a strip and in place of the composer. Nothing in Dart judges
/// membership: every case starts from Rust's `heldOut` flag.
library;

import 'dart:async';

import 'package:flutter/gestures.dart';
import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/device_proof_copy.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/models/strip_item.dart';
import 'package:hollow/src/core/providers/connection_status_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/server_strip_layout_provider.dart';
import 'package:hollow/src/core/shop_availability.dart';
import 'package:hollow/src/rust/api/crdt.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/held_out_server.dart';
import 'package:hollow/src/ui/chat/server_recovery_notices.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/components/hollow_tooltip.dart';
import 'package:hollow/src/ui/components/server_avatar.dart';
import 'package:hollow/src/ui/components/server_icon_image.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/ui/server_settings/server_settings_catalog.dart';
import 'package:hollow/src/ui/shell/bottom_bar.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';
import 'package:hollow/src/ui/shell/server_strip.dart';

import '../helpers/device_proof_fixtures.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Records leaves; every other FFI call stays pending.
class _Api implements RustLibApi {
  final left = <String>[];
  List<ServerFfi> servers = const [];
  int reads = 0;

  /// Set to hold the next list read until the test completes it.
  Completer<void>? gate;

  @override
  Future<List<ServerFfi>> crateApiCrdtGetJoinedServers() async {
    reads++;
    final g = gate;
    final read = servers;
    if (g != null) {
      gate = null;
      await g.future;
    }
    return read;
  }

  @override
  Future<void> crateApiCrdtLeaveServer({required String serverId}) async =>
      left.add(serverId);

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _name = 'Ghost town';

Map<String, ServerInfo> _servers({bool heldOut = true, String name = _name}) =>
    {
      kServerId1:
          ServerInfo(serverId: kServerId1, name: name, heldOut: heldOut),
    };

final _api = _Api();

Future<void> _pump(
  WidgetTester tester,
  Widget body, {
  Map<String, ServerInfo>? servers,
  Size size = const Size(1280, 800),
  double scale = 1.0,
  List<Override> extra = const [],
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.resetPhysicalSize);
  addTearDown(tester.view.resetDevicePixelRatio);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      ...deviceProofOverrides(servers: servers ?? _servers()),
      ...extra,
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      builder: (c, w) => MediaQuery(
          data: MediaQuery.of(c).copyWith(textScaler: TextScaler.linear(scale)),
          child: w!),
      home: Scaffold(body: body),
    ),
  ));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 50));
}

Finder _leaveIn(Finder of) => find.descendant(
    of: of,
    matching: find.ancestor(
        of: find.text('Leave server'), matching: find.byType(HollowButton)));

class _SeededLayout extends ServerStripLayoutNotifier {
  final List<StripItem> items;
  _SeededLayout(this.items);

  @override
  List<StripItem> build() => items;
}

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(_api.left.clear);

  group('the flag is Rust\'s', () {
    test('only a listed server Rust marks held out reads as held out', () {
      final c = ProviderContainer(overrides: [
        serverListProvider.overrideWith(() => _Seeded({
              ..._servers(),
              kServerId2: const ServerInfo(serverId: kServerId2, name: 'Kept'),
            })),
      ]);
      addTearDown(c.dispose);
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue);
      expect(c.read(serverHeldOutProvider(kServerId2)), isFalse);
      expect(c.read(serverHeldOutProvider('unknown')), isFalse);
    });
  });

  group('the list carries it', () {
    ServerFfi ffi({required bool heldOut}) => ServerFfi(
        serverId: kServerId1,
        name: _name,
        memberCount: 2,
        channelCount: 1,
        isNsfw: false,
        heldOut: heldOut,
        restoring: false);

    ProviderContainer container() {
      final c = ProviderContainer(overrides: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.desktop),
        ageGateProvider.overrideWith(_OpenGate.new),
      ]);
      addTearDown(c.dispose);
      return c;
    }

    test('from the first load, a refresh and a join', () async {
      final c = container();
      _api.servers = [ffi(heldOut: true)];
      await c.read(serverListProvider.notifier).loadFromDb();
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue, reason: 'load');
      _api.servers = [ffi(heldOut: false)];
      await c.read(serverListProvider.notifier).onServerUpdated(kServerId1);
      expect(c.read(serverHeldOutProvider(kServerId1)), isFalse,
          reason: 'refresh');
      _api.servers = [ffi(heldOut: true)];
      await c.read(serverListProvider.notifier).onServerUpdated(kServerId1);
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue,
          reason: 'refresh');
      c.read(serverListProvider.notifier).onServerCreated(kServerId1, _name);
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue,
          reason: 'a join event keeps what the list said');
      _api.servers = [ffi(heldOut: false)];
      await c.read(serverListProvider.notifier).onServerUpdated(kServerId1);
      _api.servers = [ffi(heldOut: true)];
      c.read(serverListProvider.notifier).onServerCreated(kServerId1, _name);
      expect(c.read(serverHeldOutProvider(kServerId1)), isFalse,
          reason: 'setup: optimistic until the read');
      await Future<void>.delayed(Duration.zero);
      await Future<void>.delayed(Duration.zero);
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue,
          reason: 'the join event\'s own read');
    });
  });

  group('refreshes', () {
    ServerFfi ffi({required bool heldOut}) => ServerFfi(
        serverId: kServerId1,
        name: _name,
        memberCount: 2,
        channelCount: 1,
        isNsfw: false,
        heldOut: heldOut,
        restoring: false);

    test('a burst shares one read; one during a read gets the next', () async {
      final c = ProviderContainer(overrides: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.desktop),
        ageGateProvider.overrideWith(_OpenGate.new),
      ]);
      addTearDown(c.dispose);
      final n = c.read(serverListProvider.notifier);
      _api.servers = [ffi(heldOut: true)];
      _api.reads = 0;
      await Future.wait([
        n.onServerUpdated(kServerId1),
        n.onServerUpdated(kServerId1),
        n.onServerUpdated('gone'),
      ]);
      expect(_api.reads, 1, reason: 'one read for the burst');
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue);

      final gate = Completer<void>();
      _api.gate = gate;
      _api.reads = 0;
      final first = n.onServerUpdated(kServerId1);
      await Future<void>.delayed(Duration.zero);
      expect(_api.reads, 1, reason: 'setup: the read is out');
      _api.servers = [ffi(heldOut: false)];
      final second = n.onServerUpdated(kServerId1);
      gate.complete();
      await second;
      await first;
      expect(_api.reads, 2, reason: 'an update the running read missed reads again');
      expect(c.read(serverHeldOutProvider(kServerId1)), isFalse);
    });
  });

  group('the channel sidebar', () {
    Future<void> pumpSidebar(WidgetTester tester, {required bool heldOut}) =>
        _pump(
          tester,
          ChannelSidebar(
            peers: const {},
            lastMessages: const {},
            selectedPeerId: null,
            nodeStatus: NodeStatus.connected,
            onPeerSelected: (_) {},
            lastMessage: (_) => null,
            formatTime: (_) => '',
            selectedServer: ServerInfo(
                serverId: kServerId1, name: _name, heldOut: heldOut),
            channels: testChannels,
            selectedChannelId: kChannelId1,
            showUserBar: false,
          ),
          servers: _servers(heldOut: heldOut),
          size: const Size(400, 700),
        );

    testWidgets('a held-out server lists no channel, voice room or invite',
        (tester) async {
      await pumpSidebar(tester, heldOut: true);
      expect(find.text(_name), findsOneWidget, reason: 'its name stays');
      expect(find.text('general'), findsNothing);
      expect(find.text('Voice'), findsNothing,
          reason: 'no voice room to join');
      expect(find.bySemanticsLabel('Invite people'), findsNothing);
      expect(find.bySemanticsLabel('Server settings'), findsOneWidget,
          reason: 'settings keep their Leave');
    });

    testWidgets('a member server keeps them', (tester) async {
      await pumpSidebar(tester, heldOut: false);
      expect(find.text('general'), findsOneWidget);
      expect(find.text('Voice'), findsOneWidget);
      expect(find.bySemanticsLabel('Invite people'), findsOneWidget);
    });
  });

  group('the pane', () {
    for (final width in [320.0, 375.0]) {
      for (final scale in [1.0, 1.3]) {
        for (final touch in [false, true]) {
          testWidgets('$width px, text scale $scale, touch $touch',
              (tester) async {
            await _pump(
                tester, HeldOutServerPane(serverId: kServerId1, touch: touch),
                size: Size(width, 640), scale: scale);
            expect(find.text(heldOutTitle(_name)), findsOneWidget);
            expect(find.text(kHeldOutDescription), findsOneWidget);
            final leave = _leaveIn(find.byType(HeldOutServerPane));
            expect(leave, findsOneWidget);
            expect(tester.widget<HollowButton>(leave).danger, isTrue);
            // Touch targets stay at least 44 px on the phone.
            if (touch) {
              expect(tester.getSize(leave).height, greaterThanOrEqualTo(44));
            }
            expect(tester.takeException(), isNull);
          });
        }
      }
    }

    testWidgets('a server with no name we hold reads as this server',
        (tester) async {
      await _pump(tester, const HeldOutServerPane(serverId: kServerId1),
          servers: _servers(name: ' '));
      expect(find.text(heldOutTitle('this server')), findsOneWidget);
      expect(find.textContaining('owner'), findsNothing,
          reason: 'the app cannot know why, so the copy names no cause');
    });

    testWidgets('Leave says it acts on this device only, then leaves',
        (tester) async {
      await _pump(tester, const HeldOutServerPane(serverId: kServerId1));
      await tester.tap(_leaveIn(find.byType(HeldOutServerPane)));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(find.text('Leave $_name?'), findsOneWidget);
      expect(find.text(kHeldOutLeaveMessage), findsOneWidget);
      expect(find.textContaining('new invite'), findsNothing);
      expect(_api.left, isEmpty, reason: 'nothing happens before the confirm');
      await tester.tap(find.text('Leave server').last);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(_api.left, [kServerId1]);
      expect(find.text(heldOutLeftToast(_name)), findsOneWidget);
      expect(find.text('You left $_name'), findsNothing);
      await tester.pump(const Duration(seconds: 4));
    });

    for (final heldOut in [false, true]) {
      testWidgets(
          'the leave confirm of an unnamed ${heldOut ? 'held-out' : 'member'} '
          'server names it', (tester) async {
        await _pump(
            tester,
            Consumer(
                builder: (context, ref, _) => HollowButton.ghost(
                    onPressed: () =>
                        confirmLeaveServer(context, ref, kServerId1),
                    child: const Text('open'))),
            servers: _servers(name: '', heldOut: heldOut));
        await tester.tap(find.text('open'));
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
        expect(find.text('Leave this server?'), findsOneWidget);
        expect(
            find.text(heldOut
                ? kHeldOutLeaveMessage
                : "You'll need a new invite to come back."),
            findsOneWidget);
        await tester.tap(find.text('Leave server').last);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 400));
        expect(
            find.text(heldOut
                ? heldOutLeftToast('Unnamed server')
                : 'You left this server'),
            findsOneWidget);
        await tester.pump(const Duration(seconds: 4));
      });
    }
  });

  group('the chat', () {
    for (final touch in [false, true]) {
      for (final width in [320.0, 375.0]) {
        for (final scale in [1.0, 1.3]) {
          testWidgets(
              'strip at $width px, text scale $scale, touch $touch',
              (tester) async {
            await _pump(
                tester,
                SingleChildScrollView(
                    child: ServerRecoveryNotices(
                        serverId: kServerId1, touch: touch)),
                size: Size(width, 640),
                scale: scale);
            expect(find.byKey(const ValueKey('held-out-banner')),
                findsOneWidget);
            expect(find.text(heldOutBanner(_name)), findsOneWidget);
            expect(find.textContaining('owner'), findsNothing,
                reason: 'the app cannot know why, so the strip names no cause');
            expect(_leaveIn(find.byKey(const ValueKey('held-out-banner'))),
                findsOneWidget);
            expect(tester.takeException(), isNull);
          });
        }
      }
    }

    testWidgets('a member sees no strip and a free composer', (tester) async {
      String? block;
      await _pump(
          tester,
          Column(children: [
            const ServerRecoveryNotices(serverId: kServerId1),
            Consumer(builder: (context, ref, child) {
              block = recoveryComposerBlock(ref, kServerId1);
              return const SizedBox.shrink();
            }),
          ]),
          servers: _servers(heldOut: false));
      expect(find.byKey(const ValueKey('held-out-banner')), findsNothing);
      expect(block, isNull);
    });

    testWidgets('the composer says why it is closed', (tester) async {
      String? block;
      await _pump(tester, Consumer(builder: (context, ref, child) {
        block = recoveryComposerBlock(ref, kServerId1);
        return const SizedBox.shrink();
      }));
      expect(block, kHeldOutComposer);
    });
  });

  group('the desktop centre', () {
    for (final heldOut in [true, false]) {
      testWidgets('an open server ${heldOut ? 'held out' : 'we are in'}',
          (tester) async {
        await _pump(
            tester,
            Consumer(
                builder: (context, ref, child) =>
                    heldOutPaneForOpenServer(ref) ?? const Text('channels')),
            servers: _servers(heldOut: heldOut),
            extra: [selectedServerProvider.overrideWith((_) => kServerId1)]);
        expect(find.byType(HeldOutServerPane),
            heldOut ? findsOneWidget : findsNothing);
        expect(find.text('channels'), heldOut ? findsNothing : findsOneWidget);
      });
    }

    testWidgets('no open server, no pane', (tester) async {
      await _pump(
          tester,
          Consumer(
              builder: (context, ref, child) =>
                  heldOutPaneForOpenServer(ref) ?? const Text('home')));
      expect(find.text('home'), findsOneWidget);
    });
  });

  group('the rail', () {
    Future<void> pumpStrip(WidgetTester tester) => _pump(
          tester,
          const Row(children: [ServerStrip()]),
          extra: [
            serverStripLayoutProvider.overrideWith(() => _SeededLayout(const [
                  ServerStripItem(serverId: kServerId1),
                  ServerStripItem(serverId: 'no-longer-listed'),
                ])),
          ],
        );

    testWidgets('a held-out server keeps its name', (tester) async {
      await pumpStrip(tester);
      expect(
          find.byWidgetPredicate(
              (w) => w is HollowTooltip && w.message == _name),
          findsOneWidget);
    });

    testWidgets('the dock does the same', (tester) async {
      await _pump(
        tester,
        const Align(alignment: Alignment.bottomCenter, child: BottomBar()),
        size: const Size(1400, 300),
        extra: [
          shopAvailableProvider.overrideWithValue(true),
          overallConnectionProvider
              .overrideWithValue(OverallConnection.connected),
          serverStripLayoutProvider.overrideWith(() => _SeededLayout(const [
                ServerStripItem(serverId: kServerId1),
                ServerStripItem(serverId: 'no-longer-listed'),
              ])),
        ],
      );
      expect(
          find.byWidgetPredicate(
              (w) => w is HollowTooltip && w.message == _name),
          findsOneWidget);
      final tiles = tester
          .widgetList<ServerAvatar>(find.byType(ServerAvatar))
          .map((w) => w.serverId)
          .toSet();
      expect(tiles, {kServerId1});
    });

    testWidgets('a listed server with no name reads as Unnamed server',
        (tester) async {
      for (final dock in [false, true]) {
        await _pump(
          tester,
          dock
              ? const Align(
                  alignment: Alignment.bottomCenter, child: BottomBar())
              : const Row(children: [ServerStrip()]),
          size: const Size(1400, 600),
          servers: _servers(name: ''),
          extra: [
            shopAvailableProvider.overrideWithValue(true),
            overallConnectionProvider
                .overrideWithValue(OverallConnection.connected),
            serverStripLayoutProvider.overrideWith(() => _SeededLayout(const [
                  ServerStripItem(serverId: kServerId1),
                ])),
          ],
        );
        expect(
            find.byWidgetPredicate(
                (w) => w is HollowTooltip && w.message == 'Unnamed server'),
            findsOneWidget,
            reason: dock ? 'dock' : 'strip');
      }
    });

    for (final heldOut in [true, false]) {
      testWidgets(
          'the tile menu ${heldOut ? 'offers no invite' : 'keeps its invite'}',
          (tester) async {
        await _pump(
          tester,
          const Row(children: [ServerStrip()]),
          servers: _servers(heldOut: heldOut),
          extra: [
            serverStripLayoutProvider.overrideWith(() => _SeededLayout(const [
                  ServerStripItem(serverId: kServerId1),
                ])),
          ],
        );
        final tile = find.byWidgetPredicate(
            (w) => w is ServerIconImage && w.serverId == kServerId1);
        await tester.tap(tile, buttons: kSecondaryButton);
        await tester.pump();
        await tester.pump(const Duration(milliseconds: 300));
        expect(find.text('Server settings'), findsOneWidget,
            reason: 'setup: the menu is open');
        expect(find.text('Invite people'), heldOut ? findsNothing : findsOneWidget);
      });
    }

    testWidgets('a layout entry no list holds draws no tile', (tester) async {
      await pumpStrip(tester);
      final icons = tester
          .widgetList<ServerIconImage>(find.byType(ServerIconImage))
          .map((w) => w.serverId)
          .toSet();
      expect(icons, {kServerId1});
    });
  });
}

class _Seeded extends ServerListNotifier {
  final Map<String, ServerInfo> seed;
  _Seeded(this.seed);

  @override
  Map<String, ServerInfo> build() => seed;
}

/// An open gate that never asks Rust.
class _OpenGate extends AgeGateNotifier {
  @override
  AgeGateState build() => const AgeGateState(allowedHere: true);

  @override
  Future<void> load() async {}
}
