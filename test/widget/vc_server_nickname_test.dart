// #184: a server nickname shows on a voice room's rows the moment the member
// list has it, the way the member list itself shows it: no speech, no post.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/server_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/crdt.dart' as crdt_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/call/call_stage_sources.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending, so nothing reaches a node.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

/// A linked device of kFriendPeerId1: rooms list devices, members masters.
const _friendDevice = '12D3KooWFriendOneLaptopDeviceId0000000000000000';

/// Who sits in the room beside us: the friend's master id, or a device.
var _seat = kFriendPeerId1;

/// We sit in the voice room with one other person.
class _InRoom extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => VoiceChannelState(
        currentServerId: kServerId1,
        currentChannelId: kVoiceChannelId,
        participants: {
          kServerId1: {
            kVoiceChannelId: {_seat},
          },
        },
      );
}

class _Links extends DeviceLinkNotifier {
  @override
  DeviceLinkState build() =>
      const DeviceLinkState(links: {_friendDevice: kFriendPeerId1});
}

var _nickname = '';

crdt_api.MemberFfi _member() => crdt_api.MemberFfi(
      peerId: kFriendPeerId1,
      displayName: '',
      role: 'member',
      nickname: _nickname,
      twitchUsername: '',
      labels: const [],
    );

/// The stage's names for the room, as the call stage reads them.
class _StageNames extends ConsumerWidget {
  const _StageNames();

  @override
  Widget build(BuildContext context, WidgetRef ref) {
    final data = const VcCallStageSource(
            serverId: kServerId1, channelId: kVoiceChannelId)
        .watchData(context, ref);
    return Column(children: [
      for (final p in data?.people ?? const []) Text('stage:${p.name}'),
    ]);
  }
}

Future<ProviderContainer> _pump(WidgetTester tester) async {
  tester.view.physicalSize = const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(_InRoom.new),
      deviceLinkProvider.overrideWith(_Links.new),
      serverMembersProvider.overrideWith((ref, id) async => [_member()]),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: Row(children: [
          SizedBox(
            width: 240,
            child: ChannelSidebar(
              peers: const {},
              lastMessages: const {},
              selectedPeerId: null,
              nodeStatus: NodeStatus.connected,
              onPeerSelected: (_) {},
              lastMessage: (_) => null,
              formatTime: (_) => '',
              selectedServer: testServers[kServerId1]!,
              channels: testChannels,
              showUserBar: false,
            ),
          ),
          const Expanded(child: _StageNames()),
        ]),
      ),
    ),
  ));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 400));
  return ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 4; i++) {
    await tester.pump(const Duration(milliseconds: 50));
  }
}

void main() {
  setUpAll(() => RustLib.initMock(api: _PendingApi()));
  setUp(() {
    _nickname = '';
    _seat = kFriendPeerId1;
  });

  testWidgets('a rename reaches the sidebar row and the stage at once',
      (tester) async {
    final container = await _pump(tester);
    expect(find.text('Captain'), findsNothing);
    expect(find.text('stage:Captain'), findsNothing);

    // What a NicknameChanged op does in Dart: the node reports the member
    // changed and the member list is read again. Nothing else moves.
    _nickname = 'Captain';
    container.invalidate(serverMembersProvider(kServerId1));
    await _settle(tester);

    expect(find.text('Captain'), findsOneWidget);
    expect(find.text('stage:Captain'), findsOneWidget);
  });

  testWidgets('a cleared nickname falls back at once', (tester) async {
    _nickname = 'Captain';
    final container = await _pump(tester);
    expect(find.text('Captain'), findsOneWidget);

    _nickname = '';
    container.invalidate(serverMembersProvider(kServerId1));
    await _settle(tester);

    expect(find.text('Captain'), findsNothing);
    expect(find.text('stage:Captain'), findsNothing);
  });

  testWidgets('a linked device in the room shows its identity\'s nickname',
      (tester) async {
    _seat = _friendDevice;
    final container = await _pump(tester);
    expect(find.text('Captain'), findsNothing);

    _nickname = 'Captain';
    container.invalidate(serverMembersProvider(kServerId1));
    await _settle(tester);

    expect(find.text('Captain'), findsOneWidget);
    expect(find.text('stage:Captain'), findsOneWidget);
  });
}
