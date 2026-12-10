/// A server a restore keeps our seat in while our own app does not count us
/// (HOL-SEC-286): it keeps its name, opens to "Waiting to learn whether you are
/// still a member" with a Leave that waits for the answer, shows no channels,
/// members or invites, and its chat says so in a strip and in place of the
/// composer. Every case starts from Rust's `restoring` flag; a ServerUpdated
/// read moves it to held out or back to a member.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/age_gate.dart';
import 'package:hollow/src/core/device_proof_copy.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/models/server_info.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/held_out_server.dart';
import 'package:hollow/src/ui/chat/server_recovery_notices.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/device_proof_fixtures.dart';
import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Records leaves and serves the list; every other FFI call stays pending.
class _Api implements RustLibApi {
  final left = <String>[];
  List<ServerFfi> servers = const [];

  @override
  Future<List<ServerFfi>> crateApiCrdtGetJoinedServers() async => servers;

  @override
  Future<void> crateApiCrdtLeaveServer({required String serverId}) async =>
      left.add(serverId);

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _name = 'Ghost town';

Map<String, ServerInfo> _servers({bool restoring = true}) => {
      kServerId1:
          ServerInfo(serverId: kServerId1, name: _name, restoring: restoring),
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

ServerFfi _ffi({bool heldOut = false, bool restoring = false}) => ServerFfi(
    serverId: kServerId1,
    name: _name,
    memberCount: 2,
    channelCount: 1,
    isNsfw: false,
    heldOut: heldOut,
    restoring: restoring);

void main() {
  setUpAll(() => RustLib.initMock(api: _api));
  setUp(_api.left.clear);

  group('the flag is Rust\'s', () {
    test('a ServerUpdated read moves restoring to held out or to a member',
        () async {
      final c = ProviderContainer(overrides: [
        ageGateModeProvider.overrideWithValue(AgeGateMode.desktop),
        ageGateProvider.overrideWith(_OpenGate.new),
      ]);
      addTearDown(c.dispose);
      final n = c.read(serverListProvider.notifier);
      _api.servers = [_ffi(restoring: true)];
      await n.loadFromDb();
      expect(c.read(serverRestoringProvider(kServerId1)), isTrue);
      expect(c.read(serverHeldOutProvider(kServerId1)), isFalse);
      expect(c.read(serverChannelsWithheldProvider(kServerId1)), isTrue);
      c.read(serverListProvider.notifier).onServerCreated(kServerId1, _name);
      expect(c.read(serverRestoringProvider(kServerId1)), isTrue,
          reason: 'a join event keeps what the list said');
      _api.servers = [_ffi(heldOut: true)];
      await n.onServerUpdated(kServerId1);
      expect(c.read(serverRestoringProvider(kServerId1)), isFalse,
          reason: 'the owner said the restore dropped us');
      expect(c.read(serverHeldOutProvider(kServerId1)), isTrue);
      _api.servers = [_ffi()];
      await n.onServerUpdated(kServerId1);
      expect(c.read(serverChannelsWithheldProvider(kServerId1)), isFalse,
          reason: 'a restore that kept us gives the server back');
      _api.servers = const [];
      await n.onServerUpdated(kServerId1);
      expect(c.read(serverListProvider).containsKey(kServerId1), isFalse,
          reason: 'a kept leave hides the server at once');
    });
  });

  group('the pane', () {
    for (final width in [320.0, 375.0, 1280.0]) {
      for (final scale in [1.0, 1.3]) {
        for (final touch in [false, true]) {
          testWidgets('$width px, text scale $scale, touch $touch',
              (tester) async {
            await _pump(
                tester, HeldOutServerPane(serverId: kServerId1, touch: touch),
                size: Size(width, 640), scale: scale);
            expect(find.text(restoringTitle(_name)), findsOneWidget);
            expect(find.text(kRestoringDescription), findsOneWidget);
            expect(find.text(heldOutTitle(_name)), findsNothing);
            final leave = _leaveIn(find.byType(HeldOutServerPane));
            expect(leave, findsOneWidget);
            expect(tester.widget<HollowButton>(leave).danger, isTrue);
            if (touch) {
              expect(tester.getSize(leave).height, greaterThanOrEqualTo(44));
            }
            expect(tester.takeException(), isNull);
          });
        }
      }
    }

    testWidgets('the copy claims nothing the owner may never do',
        (tester) async {
      for (final line in [
        restoringTitle(_name),
        kRestoringDescription,
        restoringBanner(_name),
        kRestoringComposer,
        kRestoringLeaveMessage,
      ]) {
        expect(line.contains('—'), isFalse, reason: 'no em dash: $line');
        expect(line.toLowerCase().contains('is restoring'), isFalse,
            reason: 'an older owner never answers: $line');
      }
    });

    testWidgets('Leave says it waits for the answer, then leaves',
        (tester) async {
      await _pump(tester, const HeldOutServerPane(serverId: kServerId1));
      await tester.tap(_leaveIn(find.byType(HeldOutServerPane)));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(find.text('Leave $_name?'), findsOneWidget);
      expect(find.text(kRestoringLeaveMessage), findsOneWidget);
      expect(find.text(kHeldOutLeaveMessage), findsNothing);
      expect(_api.left, isEmpty, reason: 'nothing happens before the confirm');
      await tester.tap(find.text('Leave server').last);
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 400));
      expect(_api.left, [kServerId1], reason: 'Rust keeps the leave');
      expect(find.text(heldOutLeftToast(_name)), findsOneWidget);
      await tester.pump(const Duration(seconds: 4));
    });
  });

  group('the chat', () {
    for (final touch in [false, true]) {
      for (final width in [320.0, 375.0]) {
        testWidgets('strip at $width px, touch $touch', (tester) async {
          await _pump(
              tester,
              SingleChildScrollView(
                  child:
                      ServerRecoveryNotices(serverId: kServerId1, touch: touch)),
              size: Size(width, 640),
              scale: 1.3);
          expect(find.byKey(const ValueKey('restoring-banner')), findsOneWidget);
          expect(find.byKey(const ValueKey('held-out-banner')), findsNothing);
          expect(find.text(restoringBanner(_name)), findsOneWidget);
          expect(_leaveIn(find.byKey(const ValueKey('restoring-banner'))),
              findsOneWidget);
          expect(tester.takeException(), isNull);
        });
      }
    }

    testWidgets('no composer while restoring, and it says why',
        (tester) async {
      String? block;
      await _pump(tester, Consumer(builder: (context, ref, child) {
        block = recoveryComposerBlock(ref, kServerId1);
        return const SizedBox.shrink();
      }));
      expect(block, kRestoringComposer);
    });
  });

  group('the desktop', () {
    testWidgets('the centre shows the pane whatever channel was open',
        (tester) async {
      await _pump(
          tester,
          Consumer(
              builder: (context, ref, child) =>
                  heldOutPaneForOpenServer(ref) ?? const Text('channels')),
          extra: [selectedServerProvider.overrideWith((_) => kServerId1)]);
      expect(find.byType(HeldOutServerPane), findsOneWidget);
      expect(find.text('channels'), findsNothing);
    });

    testWidgets('the sidebar lists no channel, voice room or invite',
        (tester) async {
      await _pump(
        tester,
        ChannelSidebar(
          peers: const {},
          lastMessages: const {},
          selectedPeerId: null,
          nodeStatus: NodeStatus.connected,
          onPeerSelected: (_) {},
          lastMessage: (_) => null,
          formatTime: (_) => '',
          selectedServer: const ServerInfo(
              serverId: kServerId1, name: _name, restoring: true),
          channels: testChannels,
          selectedChannelId: kChannelId1,
          showUserBar: false,
        ),
        size: const Size(400, 700),
      );
      expect(find.text(_name), findsOneWidget, reason: 'its name stays');
      expect(find.text('general'), findsNothing);
      expect(find.text('Voice'), findsNothing);
      expect(find.bySemanticsLabel('Invite people'), findsNothing);
      expect(find.bySemanticsLabel('Server settings'), findsOneWidget,
          reason: 'settings keep their Leave');
    });
  });
}

/// An open gate that never asks Rust.
class _OpenGate extends AgeGateNotifier {
  @override
  AgeGateState build() => const AgeGateState(allowedHere: true);

  @override
  Future<void> load() async {}
}
