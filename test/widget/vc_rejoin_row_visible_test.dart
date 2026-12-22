// #211: a person who leaves a voice room and comes back before their row's
// fade-out finished must show again, once and fully opaque, never as a blank
// gap that holds their place.
import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/node_status.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/animations/hollow_curves.dart';
import 'package:hollow/src/ui/shell/channel_sidebar.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

/// Every FFI call stays pending, so nothing reaches a node.
class _PendingApi implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

const _everyone = {kLocalPeerId, kFriendPeerId1, kFriendPeerId2};

/// We sit in the voice room; tests move the others in and out.
class _Room extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
        currentServerId: kServerId1,
        currentChannelId: kVoiceChannelId,
        participants: {
          kServerId1: {kVoiceChannelId: _everyone},
        },
      );

  void seat(Set<String> peers) => state = state.copyWith(participants: {
        kServerId1: {kVoiceChannelId: peers},
      });
}

/// [ticking] false = the sidebar sits under an opaque route (the fullscreen
/// call stage): it still rebuilds, but its animations stop until it shows
/// again.
Future<({_Room room, ValueNotifier<bool> ticking})> _pump(
    WidgetTester tester) async {
  tester.view.physicalSize = const Size(1280, 800);
  tester.view.devicePixelRatio = 1.0;
  addTearDown(tester.view.reset);
  final ticking = ValueNotifier<bool>(true);
  addTearDown(ticking.dispose);
  await tester.pumpWidget(ProviderScope(
    overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(_Room.new),
    ]),
    child: MaterialApp(
      theme: HollowThemeData.dark(),
      home: Scaffold(
        body: ValueListenableBuilder<bool>(
          valueListenable: ticking,
          builder: (context, ticking, child) =>
              TickerMode(enabled: ticking, child: child!),
          child: SizedBox(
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
        ),
      ),
    ),
  ));
  await tester.pump();
  await tester.pump(const Duration(milliseconds: 400));
  final container =
      ProviderScope.containerOf(tester.element(find.byType(Scaffold)));
  return (
    room: container.read(voiceChannelProvider.notifier) as _Room,
    ticking: ticking,
  );
}

Future<void> _settle(WidgetTester tester) async {
  for (var i = 0; i < 10; i++) {
    await tester.pump(const Duration(milliseconds: 100));
  }
}

/// The row for [peer], which must be there exactly once and fully drawn.
void _expectShown(WidgetTester tester, String peer) {
  final row = find.byKey(ValueKey('vp-$peer'));
  expect(row, findsOneWidget, reason: '$peer is listed once');
  final fade = tester.widget<FadeTransition>(
      find.descendant(of: row, matching: find.byType(FadeTransition)).first);
  expect(fade.opacity.value, 1.0, reason: '$peer is fully visible');
}

void main() {
  setUpAll(() => RustLib.initMock(api: _PendingApi()));

  testWidgets('a person back before the fade-out ends shows again',
      (tester) async {
    final room = (await _pump(tester)).room;
    for (final p in _everyone) {
      _expectShown(tester, p);
    }

    room.seat({kLocalPeerId, kFriendPeerId2});
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    room.seat(_everyone);
    await _settle(tester);

    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });

  testWidgets('a leave and return while the sidebar cannot animate',
      (tester) async {
    final (:room, :ticking) = await _pump(tester);

    ticking.value = false;
    await tester.pump();
    room.seat({kLocalPeerId, kFriendPeerId2});
    await _settle(tester);
    room.seat(_everyone);
    await _settle(tester);
    ticking.value = true;
    await _settle(tester);

    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });

  testWidgets('a leave and return under the fullscreen stage', (tester) async {
    final room = (await _pump(tester)).room;

    final navigator = tester.state<NavigatorState>(find.byType(Navigator));
    unawaited(navigator.push(PageRouteBuilder<void>(
      opaque: true,
      transitionDuration: Duration.zero,
      pageBuilder: (_, _, _) => const SizedBox.expand(),
    )));
    await _settle(tester);
    room.seat({kLocalPeerId, kFriendPeerId2});
    await _settle(tester);
    room.seat(_everyone);
    await _settle(tester);
    navigator.pop();
    await _settle(tester);

    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });

  testWidgets('a leave and return in one frame changes nothing',
      (tester) async {
    final room = (await _pump(tester)).room;

    room.seat({kLocalPeerId, kFriendPeerId2});
    room.seat(_everyone);
    await _settle(tester);

    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });

  testWidgets('a person who stays gone leaves the list', (tester) async {
    final room = (await _pump(tester)).room;

    room.seat({kLocalPeerId, kFriendPeerId2});
    await _settle(tester);

    expect(find.byKey(const ValueKey('vp-$kFriendPeerId1')), findsNothing);
    _expectShown(tester, kLocalPeerId);
    _expectShown(tester, kFriendPeerId2);
  });

  testWidgets('a person who leaves twice in a row still goes',
      (tester) async {
    final room = (await _pump(tester)).room;

    room.seat({kLocalPeerId, kFriendPeerId2});
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    room.seat(_everyone);
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    room.seat({kLocalPeerId, kFriendPeerId2});
    await _settle(tester);

    expect(find.byKey(const ValueKey('vp-$kFriendPeerId1')), findsNothing);
  });
  testWidgets('a person back just as the fade-out ends shows again',
      (tester) async {
    final room = (await _pump(tester)).room;

    room.seat({kLocalPeerId, kFriendPeerId2});
    await tester.pump();
    // The fade has finished; the removal it asked for is not built yet.
    await tester.pump(const Duration(milliseconds: 150));
    room.seat({kLocalPeerId, kFriendPeerId2, kFriendPeerId1});
    await _settle(tester);

    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });

  testWidgets('a departing row fades where it stood and keeps its place back',
      (tester) async {
    final room = (await _pump(tester)).room;
    double top(String peer) =>
        tester.getTopLeft(find.byKey(ValueKey('vp-$peer'))).dy;
    final before = {for (final p in _everyone) p: top(p)};
    expect(before[kFriendPeerId1]!, lessThan(before[kFriendPeerId2]!));

    room.seat({kLocalPeerId, kFriendPeerId2});
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 50));
    for (final p in _everyone) {
      expect(top(p), before[p], reason: '$p stays put while one fades');
    }

    // The room lists a returning person last; the sidebar keeps their place.
    room.seat({kLocalPeerId, kFriendPeerId2, kFriendPeerId1});
    await _settle(tester);
    for (final p in _everyone) {
      expect(top(p), before[p], reason: '$p is where it was');
      _expectShown(tester, p);
    }
  });

  testWidgets('under Reduce motion rows come and go at once', (tester) async {
    HollowDurations.animationsDisabled = true;
    addTearDown(() => HollowDurations.animationsDisabled = false);
    final room = (await _pump(tester)).room;

    room.seat({kLocalPeerId, kFriendPeerId2});
    await tester.pump();
    await tester.pump();
    expect(find.byKey(const ValueKey('vp-$kFriendPeerId1')), findsNothing);

    room.seat(_everyone);
    await tester.pump();
    await tester.pump();
    for (final p in _everyone) {
      _expectShown(tester, p);
    }
  });
}
