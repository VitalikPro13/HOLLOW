/// The phone call surfaces (design language session 23, `tmp3.txt` section 8)
/// and the DM call record line (5.7). The call bar's body OPENS the call (B3),
/// Accept on the incoming screen opens it too, Leave goes through the
/// conference-aware path (B6), and a call record is a quiet line that is never
/// a message.
library;

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/models/call_record.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/call_records_provider.dart';
import 'package:hollow/src/core/models/chat_message.dart';
import 'package:hollow/src/core/providers/chat_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/link_health_provider.dart';
import 'package:hollow/src/core/providers/lost_call_provider.dart';
import 'package:hollow/src/core/providers/media_route_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/status_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/link_resilience.dart';
import 'package:hollow/src/core/services/os_call_service.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/chat/chat_pane_shared.dart';
import 'package:hollow/src/ui/components/call_duration_text.dart';
import 'package:hollow/src/ui/components/drop_when_tight.dart';
import 'package:hollow/src/ui/components/hollow_badge.dart';
import 'package:hollow/src/ui/components/hollow_toast.dart';
import 'package:hollow/src/ui/chat/message_row.dart';
import 'package:hollow/src/ui/dialogs/incoming_call_dialog.dart';
import 'package:hollow/src/ui/mobile/mobile_call_chrome.dart';
import 'package:hollow/src/ui/mobile/mobile_call_video_view.dart';
import 'package:hollow/src/ui/mobile/mobile_incoming_call.dart';
import 'package:hollow/src/ui/mobile/mobile_minimised_call.dart';
import 'package:hollow/src/ui/mobile/mobile_voice_channel_route.dart';

import '../helpers/test_app.dart';
import '../helpers/test_data.dart';

final _nav = GlobalKey<NavigatorState>();

Future<ProviderContainer> _pump(
  WidgetTester tester,
  Widget child, {
  List<Override> extra = const [],
  Widget Function(BuildContext, Widget?)? builder,
  Size size = const Size(390, 844),
}) async {
  tester.view.physicalSize = size;
  tester.view.devicePixelRatio = 1.0;
  addTearDown(() {
    tester.view.resetPhysicalSize();
    tester.view.resetDevicePixelRatio();
  });
  final container = ProviderContainer(overrides: [
    ...hollowTestOverrides(extra: extra),
    ringtonePathProvider.overrideWith(_NoRingtone.new),
    statusProvider.overrideWith(_QuietStatus.new),
  ]);
  addTearDown(container.dispose);
  await tester.pumpWidget(UncontrolledProviderScope(
    container: container,
    child: MaterialApp(
      navigatorKey: _nav,
      theme: HollowThemeData.dark(),
      builder: builder,
      home: Scaffold(body: child),
    ),
  ));
  await tester.pump(const Duration(milliseconds: 300));
  return container;
}

Finder _semantic(String label) => find.bySemanticsLabel(label);

DmCallRecord _record(CallOutcome outcome,
        {bool video = false,
        bool outgoing = true,
        Duration talked = const Duration(minutes: 4, seconds: 12),
        DateTime? at}) {
  final start = at ?? DateTime(2026, 9, 25, 14, 30);
  return DmCallRecord(
    callId: 'c-${outcome.name}-${start.millisecondsSinceEpoch}',
    peer: kFriendPeerId1,
    outgoing: outgoing,
    video: video,
    outcome: outcome,
    startedAt: start,
    connectedAt: outcome == CallOutcome.answered
        ? start.add(const Duration(seconds: 3))
        : null,
    endedAt: start.add(const Duration(seconds: 3)).add(talked),
  );
}

void main() {
  group('the minimised call', () {
    testWidgets('tapping its body opens the call (B3)', (tester) async {
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [
          callProvider.overrideWith(() => _InCall(CallState(
                status: CallStatus.active,
                peerId: kFriendPeerId1,
                callId: 'c1',
                direction: CallDirection.outgoing,
                startedAt: DateTime.now(),
              ))),
        ],
      );
      final open = find.bySemanticsLabel(RegExp(r'^Open the call with'));
      expect(open, findsOneWidget);
      await tester.tap(open);
      await tester.pumpAndSettle();
      expect(find.byType(MobileCallScreen), findsOneWidget);
      expect(_semantic('Minimise the call'), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('a voice room opens the room, and Leave leaves it (B6)',
        (tester) async {
      final room = _Room(const VoiceChannelState(
        currentServerId: 's1',
        currentChannelId: 'v1',
        currentChannelName: 'Jam room',
      ));
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [voiceChannelProvider.overrideWith(() => room)],
      );
      expect(find.text('Jam room'), findsOneWidget);
      await tester.tap(_semantic('Leave the room'));
      await tester.pump();
      expect(room.leaves, 1, reason: 'through leaveVoiceRoom');

      await tester.tap(_semantic('Open the room Jam room'));
      await tester.pumpAndSettle();
      expect(find.byType(MobileVoiceChannelRoute), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('ringing out offers Cancel, not Leave', (tester) async {
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [
          callProvider.overrideWith(() => _InCall(const CallState(
                status: CallStatus.ringing,
                peerId: kFriendPeerId1,
                callId: 'c1',
                direction: CallDirection.outgoing,
              ))),
        ],
      );
      expect(find.text('Calling'), findsOneWidget);
      expect(_semantic('Cancel'), findsOneWidget);
      expect(_semantic('Leave the call'), findsNothing);
    });

    testWidgets('outside any Scaffold, its text carries no fallback '
        'underline', (tester) async {
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [
          callProvider.overrideWith(() => _InCall(CallState(
                status: CallStatus.active,
                peerId: kFriendPeerId1,
                callId: 'c1',
                direction: CallDirection.outgoing,
                startedAt: DateTime.now(),
              ))),
        ],
        // Outside any Scaffold the app's fallback text style (a yellow
        // double underline) is what reaches the bar.
        builder: (context, child) => Stack(children: [
          child!,
          const MobileMinimisedCall(),
        ]),
      );
      final texts = tester.widgetList<RichText>(find.descendant(
          of: find.byType(MobileMinimisedCall).last,
          matching: find.byType(RichText)));
      expect(texts, isNotEmpty);
      for (final t in texts) {
        expect(t.text.style?.decoration, isNot(TextDecoration.underline),
            reason: '"${t.text.toPlainText()}" is underlined');
      }
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('nothing at all without a call', (tester) async {
      await _pump(tester, const Stack(children: [MobileMinimisedCall()]));
      expect(find.byType(DecoratedBox), findsNothing);
    });
  });

  group('the minimised call says what the link is doing', () {
    Finder inBar(Finder f) =>
        find.descendant(of: find.byType(MobileMinimisedCall), matching: f);
    // What the bar says aloud: only the words it shows (a shed or dropped
    // form stays in the tree, unpainted and unread).
    Finder said(String words) =>
        find.bySemanticsLabel(RegExp(RegExp.escape(words)));
    // A dropped word stays in the tree, laid out but never painted.
    bool wordShows(WidgetTester tester) => tester
        .renderObject<RenderDropWhenTight>(inBar(find.byType(DropWhenTight)))
        .showsExtra;

    testWidgets('a live DM call names its route beside the timer',
        (tester) async {
      final c = await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [callProvider.overrideWith(() => _InCall(_live()))],
      );
      expect(inBar(find.byType(HollowBadge)), findsNothing,
          reason: 'no route reported yet');
      c.read(callMediaRouteProvider.notifier).set(MediaRoute.relayed);
      await tester.pump();
      expect(said('Relayed'), findsOneWidget);
      expect(wordShows(tester), isTrue);
      expect(inBar(find.byType(CallDurationText)), findsOneWidget);
      expect(find.bySemanticsLabel(RegExp('through the relay server')),
          findsOneWidget);
    });

    testWidgets('a link in trouble shows its state, and the route goes',
        (tester) async {
      final c = await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [callProvider.overrideWith(() => _InCall(_live()))],
      );
      c.read(callMediaRouteProvider.notifier).set(MediaRoute.direct);
      c.read(callLinkHealthProvider.notifier)
          .set(const LinkHealthSnapshot(health: LinkHealth.reconnecting));
      await tester.pump();
      expect(said('Reconnecting'), findsOneWidget);
      expect(wordShows(tester), isTrue, reason: 'trouble is never dropped');
      expect(said('Direct'), findsNothing);

      c.read(callLinkHealthProvider.notifier).clear();
      await tester.pump();
      expect(said('Reconnecting'), findsNothing);
      expect(said('Direct'), findsOneWidget);
    });

    for (final (status, word) in [
      (CallStatus.ringing, 'Calling'),
      (CallStatus.connecting, 'Connecting'),
    ]) {
      testWidgets('$word says nothing more', (tester) async {
        final c = await _pump(
          tester,
          const Stack(children: [MobileMinimisedCall()]),
          extra: [
            callProvider.overrideWith(() => _InCall(CallState(
                  status: status,
                  peerId: kFriendPeerId1,
                  callId: 'c1',
                  direction: CallDirection.outgoing,
                ))),
          ],
        );
        c.read(callMediaRouteProvider.notifier).set(MediaRoute.relayed);
        c.read(callLinkHealthProvider.notifier)
            .set(const LinkHealthSnapshot(health: LinkHealth.reconnecting));
        await tester.pump();
        expect(inBar(find.text(word)), findsOneWidget);
        expect(inBar(find.byType(HollowBadge)), findsNothing);
      });
    }

    testWidgets('a room says its route words', (tester) async {
      final c = await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [voiceChannelProvider.overrideWith(() => _Room(_inRoom()))],
      );
      expect(inBar(find.byType(HollowBadge)), findsNothing,
          reason: 'no leg reported yet');
      c.read(vcMediaRouteProvider.notifier).setFor('dev-a', MediaRoute.direct);
      await tester.pump();
      expect(said('Direct'), findsOneWidget);
      expect(wordShows(tester), isTrue);
      c.read(vcMediaRouteProvider.notifier)
          .setFor('dev-b', MediaRoute.relayed);
      await tester.pump();
      expect(said('Partly relayed'), findsOneWidget);
    });

    testWidgets('a room shows trouble only when every leg is in it',
        (tester) async {
      final c = await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [voiceChannelProvider.overrideWith(() => _Room(_inRoom()))],
      );
      final health = c.read(vcLinkHealthProvider.notifier);
      c.read(vcMediaRouteProvider.notifier).setFor('dev-a', MediaRoute.direct);
      health.setFor('dev-a',
          const LinkHealthSnapshot(health: LinkHealth.reconnecting));
      await tester.pump();
      expect(said('Reconnecting'), findsNothing,
          reason: "one member's bad leg is that member's, not the room's");
      expect(said('Direct'), findsOneWidget);

      health.setFor(
          'dev-b', const LinkHealthSnapshot(health: LinkHealth.unstable));
      await tester.pump();
      expect(said('Unstable connection'), findsOneWidget,
          reason: 'the mildest state every leg shares');
      expect(said('Direct'), findsNothing);

      health.setFor(
          'dev-b', const LinkHealthSnapshot(health: LinkHealth.reconnecting));
      await tester.pump();
      expect(said('Reconnecting'), findsOneWidget);
    });

  });

  testWidgets('a toast keeps clear of the bar and its Connection lost countdown',
      (tester) async {
    const message = 'The connection was lost and the call ended.';
    final c = await _pump(
      tester,
      // The shell: the bar docks right above the 56 px nav bar, where a
      // phone toast rests.
      const Column(children: [
        Expanded(child: SizedBox.expand()),
        MobileMinimisedCall(),
        SizedBox(height: 56),
      ]),
    );
    c.read(lostCallProvider.notifier)
        .show(callId: 'c1', peerMaster: kFriendPeerId1);
    await tester.pump();
    expect(find.text('Connection lost'), findsOneWidget);
    HollowToast.show(
      _nav.currentContext!,
      message,
      type: HollowToastType.error,
      duration: const Duration(seconds: 15),
      overlayState: _nav.currentState!.overlay,
    );
    await tester.pump();
    await tester.pump(const Duration(milliseconds: 300));
    final toast = tester.getRect(find
        .ancestor(of: find.text(message), matching: find.byType(Container))
        .first);
    final bar = tester.getRect(find.byType(MobileMinimisedCall));
    expect(toast.overlaps(bar), isFalse, reason: 'toast $toast, bar $bar');
    await tester.pump(const Duration(seconds: 16));
    await tester.pump(const Duration(milliseconds: 300));
  });

  group('incoming', () {
    testWidgets('Accept answers and opens the call screen (B3)',
        (tester) async {
      final calls = _InCall(const CallState(
        status: CallStatus.ringing,
        peerId: kFriendPeerId1,
        callId: 'c1',
        direction: CallDirection.incoming,
      ));
      await _pump(
        tester,
        const SizedBox.shrink(),
        extra: [callProvider.overrideWith(() => calls)],
        builder: (context, child) => Stack(children: [
          child!,
          MobileIncomingCallOverlay(navigatorKey: _nav),
        ]),
      );
      expect(find.text('Voice call'), findsOneWidget);
      expect(_semantic('Decline'), findsOneWidget);
      await tester.tap(_semantic('Accept'));
      await tester.pumpAndSettle();
      expect(calls.accepted, isTrue);
      expect(find.byType(MobileCallScreen), findsOneWidget);
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets(
        'a meeting host is asked with the ring stepped aside; Cancel brings '
        'it back still ringing', (tester) async {
      final calls = _InCall(const CallState(
        status: CallStatus.ringing,
        peerId: kFriendPeerId1,
        callId: 'c1',
        direction: CallDirection.incoming,
      ));
      await _pump(
        tester,
        const SizedBox.shrink(),
        extra: [
          callProvider.overrideWith(() => calls),
          conferenceProvider.overrideWith(_Hosting.new),
          voiceChannelProvider.overrideWith(() => _Room(VoiceChannelState(
              currentServerId: conferenceServerId('c0ffee'),
              currentChannelId: 'main'))),
        ],
        builder: (context, child) => Stack(children: [
          child!,
          MobileIncomingCallOverlay(navigatorKey: _nav),
        ]),
      );
      await tester.tap(_semantic('Accept'));
      await tester.pumpAndSettle();
      expect(find.text('End the meeting too?'), findsOneWidget);
      expect(_semantic('Decline'), findsNothing,
          reason: 'the ring sits above the navigator and would hide the question');
      expect(calls.accepted, isFalse);

      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect(find.text('End the meeting too?'), findsNothing);
      expect(_semantic('Decline'), findsOneWidget);
      expect(calls.accepted, isFalse);

      await tester.tap(_semantic('Accept'));
      await tester.pumpAndSettle();
      await tester.tap(find.text('End for everyone'));
      await tester.pumpAndSettle();
      expect(calls.accepted, isTrue);
      expect(calls.hostChoice, HostMeetingChoice.endForEveryone);
      await tester.pumpWidget(const SizedBox());
    });

    // A meeting's voice room is called "main"; the card names the meeting.
    for (final desktop in [false, true]) {
      for (final meeting in [true, false]) {
        testWidgets(
            '${desktop ? 'desktop' : 'phone'}: the ring says answering leaves '
            '${meeting ? 'the meeting' : 'the voice channel'}', (tester) async {
          final calls = _InCall(const CallState(
            status: CallStatus.ringing,
            peerId: kFriendPeerId1,
            callId: 'c1',
            direction: CallDirection.incoming,
          ));
          await _pump(
            tester,
            const SizedBox(),
            extra: [
              callProvider.overrideWith(() => calls),
              conferenceProvider.overrideWith(_Guest.new),
              voiceChannelProvider.overrideWith(() => _Room(VoiceChannelState(
                  currentServerId:
                      meeting ? conferenceServerId('c0ffee') : 'server-1',
                  currentChannelId: meeting ? 'main' : 'general',
                  currentChannelName: meeting ? 'main' : 'general'))),
            ],
            builder: (context, child) => Stack(children: [
              child!,
              if (desktop)
                const IncomingCallOverlay()
              else
                MobileIncomingCallOverlay(navigatorKey: _nav),
            ]),
          );
          expect(
              find.text(meeting
                  ? 'Answering takes you out of the meeting'
                  : 'Answering will leave #general'),
              findsOneWidget);
          expect(find.textContaining('#main'), findsNothing);
          await tester.pumpWidget(const SizedBox());
        });
      }
    }

    // A faded card still answered taps and read "Voice call from ..." to a
    // screen reader long after the call ended, a blocked caller's too.
    for (final desktop in [false, true]) {
      testWidgets(
          '${desktop ? 'desktop' : 'phone'}: the card leaves once the call '
          'stops ringing', (tester) async {
        final calls = _InCall(const CallState(
          status: CallStatus.ringing,
          peerId: kFriendPeerId1,
          callId: 'c1',
          direction: CallDirection.incoming,
        ));
        await _pump(
          tester,
          const SizedBox(),
          extra: [callProvider.overrideWith(() => calls)],
          builder: (context, child) => Stack(children: [
            child!,
            if (desktop)
              const IncomingCallOverlay()
            else
              MobileIncomingCallOverlay(navigatorKey: _nav),
          ]),
        );
        expect(_semantic('Decline'), findsOneWidget);
        calls.state = const CallState();
        await tester.pump();
        await tester.pump(const Duration(seconds: 1));
        expect(_semantic('Decline'), findsNothing);
        expect(find.textContaining('call'), findsNothing);
        await tester.pumpWidget(const SizedBox());
      });
    }
  });

  group('control row', () {
    Widget row(List<MobileCallControl> controls) =>
        Align(
          alignment: Alignment.bottomCenter,
          child: MobileCallControlRow(controls: controls),
        );

    testWidgets('every control says its purpose; a word sits under each',
        (tester) async {
      await _pump(
        tester,
        row([
          muteControl(muted: true, onTap: () {}),
          deafenControl(deafened: false, onTap: () {}),
          cameraControl(on: false, onTap: () {}),
          shareControl(sharing: false, onTap: () {}),
          leaveControl(word: 'End', purpose: 'Leave the call', onTap: () {}),
        ]),
      );
      for (final label in [
        'Unmute',
        'Deafen',
        'Turn on camera',
        'Share your screen',
        'Leave the call',
      ]) {
        expect(_semantic(label), findsOneWidget, reason: label);
      }
      for (final word in ['Unmute', 'Deafen', 'Camera', 'Share', 'End']) {
        expect(find.text(word), findsOneWidget, reason: word);
      }
    });

    testWidgets('a seventh control shrinks the row to fit', (tester) async {
      await _pump(
        tester,
        row([
          for (var i = 0; i < 7; i++)
            muteControl(muted: false, onTap: () {}),
        ]),
      );
      final sizes = tester
          .widgetList<SizedBox>(find.byWidgetPredicate((w) =>
              w is SizedBox &&
              w.width != null &&
              w.width == w.height &&
              w.width! >= 40))
          .map((b) => b.width)
          .toSet();
      expect(sizes, {MobileCallMetrics.controlTight});
      expect(tester.takeException(), isNull);
    });
  });

  group('call records', () {
    test('say what happened, in words', () {
      expect(_record(CallOutcome.answered).label, 'Voice call, 4 minutes');
      expect(
          _record(CallOutcome.answered,
                  video: true, talked: const Duration(seconds: 45))
              .label,
          'Video call, 45 seconds');
      expect(
          _record(CallOutcome.answered,
                  talked: const Duration(hours: 1, minutes: 5))
              .label,
          'Voice call, 1 hour 5 minutes');
      expect(_record(CallOutcome.missed).label, 'Missed call');
      expect(_record(CallOutcome.cancelled).label, 'Cancelled call');
      expect(_record(CallOutcome.unanswered).label, 'Voice call, no answer');
      expect(CallOutcome.parse('from-the-future'), CallOutcome.unknown);
    });

    test('the ending is classified from what tore the call down', () {
      CallOutcome c(bool outgoing, bool pickedUp, bool connected,
              CallEndCause cause) =>
          classifyCallEnd(
              outgoing: outgoing,
              pickedUp: pickedUp,
              connected: connected,
              cause: cause);
      expect(c(true, true, true, CallEndCause.remoteEnd), CallOutcome.answered);
      expect(c(true, false, false, CallEndCause.localHangup),
          CallOutcome.cancelled);
      expect(c(true, false, false, CallEndCause.remoteReject),
          CallOutcome.unanswered);
      expect(c(true, false, false, CallEndCause.ringTimeout),
          CallOutcome.unanswered);
      expect(c(false, false, false, CallEndCause.localDecline),
          CallOutcome.declined);
      expect(c(false, false, false, CallEndCause.ringTimeout),
          CallOutcome.missed);
      expect(c(false, false, false, CallEndCause.remoteEnd),
          CallOutcome.missed);
      expect(c(false, true, false, CallEndCause.linkLost), CallOutcome.failed);
    });

    test('sit between the messages around them, by time', () {
      final t = DateTime(2026, 9, 25, 14);
      final early = _record(CallOutcome.missed,
          at: t.subtract(const Duration(hours: 1)));
      final mid = _record(CallOutcome.answered,
          at: t.add(const Duration(minutes: 5)));
      final late = _record(CallOutcome.cancelled,
          at: t.add(const Duration(hours: 1)));
      final records = [early, mid, late];

      final first = callRecordsAround(
          records: records,
          previous: null,
          current: t,
          isNewest: false,
          historyComplete: false);
      expect(first.before, isEmpty,
          reason: 'older than a partial window: left out');
      final firstWhole = callRecordsAround(
          records: records,
          previous: null,
          current: t,
          isNewest: false,
          historyComplete: true);
      expect(firstWhole.before, [early]);

      final second = callRecordsAround(
          records: records,
          previous: t,
          current: t.add(const Duration(minutes: 30)),
          isNewest: true,
          historyComplete: true);
      expect(second.before, [mid]);
      expect(second.after, [late]);
    });

    testWidgets('render as a quiet line above the next message',
        (tester) async {
      final t = DateTime(2026, 9, 25, 14);
      await _pump(
        tester,
        dateSeparatedChatRow(
          rowKey: 'm2',
          timestamp: t.add(const Duration(minutes: 30)),
          prevTimestamp: t,
          showHeader: true,
          callsBefore: [
            _record(CallOutcome.answered, at: t.add(const Duration(minutes: 5)))
          ],
          child: const Text('the next message'),
        ),
      );
      final line = find.text('Voice call, 4 minutes');
      expect(line, findsOneWidget);
      expect(find.byType(CallRecordRow), findsOneWidget);
      expect(tester.getTopLeft(line).dy,
          lessThan(tester.getTopLeft(find.text('the next message')).dy));
      expect(_semantic('Voice call, 4 minutes, 14:05'), findsOneWidget);
    });

    testWidgets('a call record is never a message and never unread',
        (tester) async {
      final container = await _pump(tester, const SizedBox.shrink());
      container
          .read(dmCallRecordsProvider(kFriendPeerId1).notifier)
          .add(_record(CallOutcome.missed, outgoing: false));
      await tester.pump();
      expect(container.read(dmCallRecordsProvider(kFriendPeerId1)).length, 1);
      expect(container.read(chatProvider)[kFriendPeerId1] ?? const [],
          isEmpty,
          reason: 'records live beside the messages, never among them');
      final chat = [
        ChatMessage(
            text: 'hi',
            isMe: false,
            timestamp: DateTime(2026, 9, 25, 14),
            messageId: 'm1'),
      ];
      expect(
        unreadDividerIndex(
          count: chat.length,
          entrySeenId: 'm1',
          messageIdAt: (i) => chat[i].messageId,
          isMineAt: (i) => chat[i].isMe,
        ),
        isNull,
        reason: 'read up to m1; the missed call after it opens no new run',
      );
    });
  });

  // #154, Vitalik Nov 21: while the OS holds the call (a carrier call took
  // it), opening the call screen only shows it; only the person's explicit
  // Unmute or Undeafen asks the OS to resume.
  group('a call the OS holds', () {
    testWidgets('opening it only shows it; Unmute asks the OS to resume',
        (tester) async {
      final held = _HeldOsCall();
      final call = _InCall(CallState(
        status: CallStatus.active,
        peerId: kFriendPeerId1,
        callId: 'c1',
        direction: CallDirection.outgoing,
        startedAt: DateTime.now(),
        isMuted: true,
        isDeafened: true,
      ));
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [
          callProvider.overrideWith(() => call),
          osCallServiceProvider.overrideWithValue(held),
        ],
      );
      await tester.tap(find.bySemanticsLabel(RegExp(r'^Open the call with')));
      await tester.pumpAndSettle();
      expect(find.byType(MobileCallScreen), findsOneWidget);
      expect(held.unholdAsks, 0, reason: 'opening the screen resumes nothing');

      await tester.tap(_semantic('Unmute'));
      await tester.pump();
      expect(held.unholdAsks, 1);
      await tester.tap(_semantic('Undeafen'));
      await tester.pump();
      expect(held.unholdAsks, 2);
      expect(call.state.isMuted && call.state.isDeafened, isTrue,
          reason: 'the OS decides; nothing changes here');
      await tester.pumpWidget(const SizedBox());
    });

    testWidgets('opening a held room only shows it', (tester) async {
      final held = _HeldOsCall();
      final room = _Room(const VoiceChannelState(
        currentServerId: 's1',
        currentChannelId: 'v1',
        currentChannelName: 'Jam room',
        isMuted: true,
        isDeafened: true,
      ));
      await _pump(
        tester,
        const Stack(children: [MobileMinimisedCall()]),
        extra: [
          voiceChannelProvider.overrideWith(() => room),
          osCallServiceProvider.overrideWithValue(held),
        ],
      );
      await tester.tap(_semantic('Open the room Jam room'));
      await tester.pumpAndSettle();
      expect(find.byType(MobileVoiceChannelRoute), findsOneWidget);
      expect(held.unholdAsks, 0, reason: 'opening the room resumes nothing');
      await tester.tap(_semantic('Undeafen'));
      await tester.pump();
      expect(held.unholdAsks, 1);
      await tester.pumpWidget(const SizedBox());
    });
  });
}

/// An OS call service whose call the OS holds; counts the resume asks.
class _HeldOsCall extends OsCallService {
  int unholdAsks = 0;
  _HeldOsCall() : super(_noRead, _NoNative());

  @override
  bool get held => true;

  @override
  void requestUnhold() => unholdAsks++;
}

T _noRead<T>(ProviderListenable<T> provider) =>
    throw UnimplementedError('not read in this test');

class _NoNative implements OsCallChannel {
  @override
  Future<Object?> invoke(String method, [Map<String, Object?>? args]) async =>
      null;

  @override
  void setHandler(
      Future<Object?> Function(String method, Map<Object?, Object?> args)?
          handler) {}
}

class _InCall extends CallNotifier {
  final CallState initial;
  bool accepted = false;
  HostMeetingChoice? hostChoice;
  _InCall(this.initial);

  @override
  CallState build() => initial;

  @override
  Future<void> acceptCall(
      {HostMeetingChoice hostMeeting = HostMeetingChoice.stepOut}) async {
    accepted = true;
    hostChoice = hostMeeting;
    state = state.copyWith(status: CallStatus.connecting);
  }
}

class _Guest extends ConferenceNotifier {
  @override
  ConferenceState build() => const ConferenceState(
      activeConfId: 'c0ffee', lobbyStatus: ConferenceLobbyStatus.inCall);
}

class _Hosting extends ConferenceNotifier {
  @override
  ConferenceState build() =>
      const ConferenceState(activeConfId: 'c0ffee', isHost: true);
}

class _Room extends VoiceChannelNotifier {
  final VoiceChannelState initial;
  int leaves = 0;
  _Room(this.initial);

  @override
  VoiceChannelState build() => initial;

  @override
  Future<void> leaveChannel() async {
    leaves++;
  }
}

CallState _live() => CallState(
      status: CallStatus.active,
      peerId: kFriendPeerId1,
      callId: 'c1',
      direction: CallDirection.outgoing,
      startedAt: DateTime.now().subtract(const Duration(minutes: 12)),
    );

/// A room with us and two other members' devices.
VoiceChannelState _inRoom({String name = 'Jam room'}) => VoiceChannelState(
      currentServerId: 's1',
      currentChannelId: 'v1',
      currentChannelName: name,
      joinedAt: DateTime.now().subtract(const Duration(minutes: 3)),
      participants: const {
        's1': {
          'v1': {kLocalPeerId, 'dev-a', 'dev-b'},
        },
      },
    );

/// The relay status feed polls on a timer; nothing here needs it.
class _QuietStatus extends StatusNotifier {
  @override
  StatusState build() => const StatusState();
}

class _NoRingtone extends RingtonePathNotifier {
  @override
  Future<String?> build() async => null;
}
