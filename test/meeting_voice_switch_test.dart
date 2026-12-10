/// #175: starting a meeting, joining one by its link or taking our seat again
/// while in a voice room with other people asks first, the same question and
/// the same "Don't ask again" as moving between voice rooms.
library;

import 'dart:async';

import 'package:flutter/material.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/conference_provider.dart';
import 'package:hollow/src/core/providers/device_link_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/rust/api/conference.dart' as conference_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;

const _confId = '5e78ccb07e4a5a19c856a513fd358674615650e8';
const _otherConf = '0c1d2e3f405162738495a6b7c8d9eafb0c1d2e3f';
const _self = 'dev-self';
final _linkKey = 'k' * 43;

class _Api implements RustLibApi {
  int starts = 0;
  int knocks = 0;

  @override
  Future<List<conference_api.ConferenceInfo>> crateApiConferenceConferenceList() async =>
      const [];

  @override
  Future<void> crateApiConferenceConferenceRequestJoin({
    required String confId,
    required String linkKey,
    required String displayName,
    required String avatarHash,
    String? accessCode,
  }) async =>
      knocks++;

  @override
  Future<void> crateApiConferenceConferenceStart({
    required String confId,
    required String hostDisplayName,
    required String hostAvatarHash,
  }) async =>
      starts++;

  @override
  Future<void> crateApiConferenceConferenceEnd({required String confId}) async {}

  @override
  Future<void> crateApiConferenceConferenceLeave({required String confId}) async {}

  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => Completer<Never>().future;
}

class _Voice extends VoiceChannelNotifier {
  _Voice(this.initial);
  final VoiceChannelState initial;

  @override
  VoiceChannelState build() => initial;

  @override
  Future<void> joinChannel(String serverId, String channelId) async =>
      state = VoiceChannelState(
          currentServerId: serverId, currentChannelId: channelId);

  @override
  Future<void> leaveChannel() async => state = const VoiceChannelState();

  void sitIn(VoiceChannelState room) => state = room;
}

class _Idle extends CallNotifier {
  @override
  CallState build() => const CallState();

  void ring() => state = const CallState(status: CallStatus.ringing);
}

class _NoRelayOnly extends AlwaysRelayCallsNotifier {
  @override
  bool build() => false;
}

class _Ask extends AskBeforeVoiceSwitchNotifier {
  _Ask(this.initial);
  final bool initial;
  @override
  Future<bool> build() async => initial;
  @override
  Future<void> setEnabled(bool enabled) async => state = AsyncData(enabled);
}

const _room = ConferenceRoom(
    confId: _confId,
    linkKey: '',
    name: 'm',
    waitingRoom: false,
    hasAccessCode: false,
    broadcastMode: false,
    createdAt: 0);

VoiceChannelState _inRoom({required bool alone}) => VoiceChannelState(
      participants: {
        's1': {
          'lobby': {_self, if (!alone) 'someone'},
        },
      },
      currentServerId: 's1',
      currentChannelId: 'lobby',
      currentChannelName: 'lobby',
    );

void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));

  Future<ProviderContainer> pump(WidgetTester tester,
      {bool alone = false, bool ask = true}) async {
    api.starts = api.knocks = 0;
    final c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(() => _Voice(_inRoom(alone: alone))),
      localDevicePeerIdProvider.overrideWith((ref) async => _self),
      askBeforeVoiceSwitchProvider.overrideWith(() => _Ask(ask)),
      callProvider.overrideWith(_Idle.new),
      callElsewhereProvider.overrideWithValue(null),
      alwaysRelayCallsProvider.overrideWith(_NoRelayOnly.new),
      relayDeniedServersProvider.overrideWith((_) => <String>{}),
    ]);
    addTearDown(c.dispose);
    await tester.pumpWidget(UncontrolledProviderScope(
      container: c,
      child: MaterialApp(
        navigatorKey: hollowNavigatorKey,
        theme: HollowThemeData.dark(),
        home: const Scaffold(body: SizedBox.expand()),
      ),
    ));
    await c.read(localDevicePeerIdProvider.future);
    return c;
  }

  bool inLobby(ProviderContainer c) =>
      c.read(voiceChannelProvider).currentChannelId == 'lobby';

  testWidgets('starting your meeting from a busy voice room asks, and Cancel '
      'keeps the room', (tester) async {
    final c = await pump(tester);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsOneWidget);
    expect(find.text("You'll leave #lobby and start this meeting."), findsOneWidget);
    expect(find.text("Don't ask again"), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await start;
    expect(api.starts, 0, reason: 'no meeting starts');
    expect(inLobby(c), isTrue, reason: 'the voice room is kept');
    expect(c.read(conferenceProvider).activeConfId, isNull);
  });

  testWidgets('Switch starts the meeting and takes its seat', (tester) async {
    final c = await pump(tester);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await start;
    expect(api.starts, 1);
    expect(c.read(voiceChannelProvider).currentServerId,
        conferenceServerId(_confId));
  });

  testWidgets('joining a meeting by its link asks before knocking',
      (tester) async {
    final c = await pump(tester);
    final join = c
        .read(conferenceProvider.notifier)
        .requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsOneWidget);
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await join;
    expect(api.knocks, 0);
    expect(inLobby(c), isTrue);
  });

  testWidgets('a voice room with nobody else in it switches without asking',
      (tester) async {
    final c = await pump(tester, alone: true);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsNothing);
    await start;
    expect(api.starts, 1);
  });

  testWidgets('"Don\'t ask again" covers meetings too', (tester) async {
    final c = await pump(tester, ask: false);
    final join = c
        .read(conferenceProvider.notifier)
        .requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsNothing);
    await join;
    expect(api.knocks, 1);
  });

  testWidgets('taking your seat again from a busy voice room asks too',
      (tester) async {
    final c = await pump(tester, alone: true);
    final conf = c.read(conferenceProvider.notifier);
    final start = conf.startMeeting(_room);
    await tester.pumpAndSettle();
    await start;
    await conf.stepOut();
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: false));
    final rejoin = conf.rejoin();
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await rejoin;
    expect(inLobby(c), isTrue);
    expect(c.read(conferenceProvider).lobbyStatus,
        ConferenceLobbyStatus.steppedOut);
  });

  // Review F3: being let in after waiting.
  testWidgets('being let in while in a busy voice room asks, and Cancel keeps '
      'the meeting one Rejoin away', (tester) async {
    final c = await pump(tester, alone: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    expect(api.knocks, 1, reason: 'alone in the room: nothing to ask');
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: false));
    final admitted = conf.onAdmitted(_confId);
    await tester.pumpAndSettle();
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await admitted;
    expect(inLobby(c), isTrue, reason: 'the voice room is kept');
    final s = c.read(conferenceProvider);
    expect(s.activeConfId, _confId, reason: 'the meeting is kept');
    expect(s.lobbyStatus, ConferenceLobbyStatus.steppedOut);
    expect(meetingOutOfSeat(s, c.read(voiceChannelProvider)), isTrue,
        reason: 'Rejoin is offered');
  });

  testWidgets('a room already agreed to at the knock is left at admission '
      'without asking twice', (tester) async {
    final c = await pump(tester);
    final conf = c.read(conferenceProvider.notifier);
    final join = conf.requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await join;
    final admitted = conf.onAdmitted(_confId);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsNothing);
    await admitted;
    expect(c.read(voiceChannelProvider).currentServerId,
        conferenceServerId(_confId));
  });

  // Review F7: a wrong-code retry of the same meeting.
  testWidgets('a wrong-code retry knocks again without asking again',
      (tester) async {
    final c = await pump(tester);
    final conf = c.read(conferenceProvider.notifier);
    final join = conf.requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await join;
    final retry = conf.requestJoin(_confId, linkKey: _linkKey, accessCode: '1234');
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsNothing);
    await retry;
    expect(api.knocks, 2);
  });

  // Review F4: a second Start while the first one asks.
  testWidgets('two Start taps ask once and start once', (tester) async {
    final c = await pump(tester);
    final conf = c.read(conferenceProvider.notifier);
    final first = conf.startMeeting(_room);
    await tester.pumpAndSettle();
    final second = conf.startMeeting(_room);
    await tester.pumpAndSettle();
    expect(find.text('Switch voice room?'), findsOneWidget);
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await Future.wait([first, second]);
    expect(api.starts, 1);
    expect(find.text('Switch voice room?'), findsNothing);
  });

  testWidgets('a call answered while the question is open starts no meeting',
      (tester) async {
    final c = await pump(tester);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    (c.read(callProvider.notifier) as _Idle).ring();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await start;
    expect(api.starts, 0, reason: 'what changed during the question wins');
    expect(inLobby(c), isTrue);
    expect(find.text('Leave your call first'), findsOneWidget);
    await tester.pumpAndSettle(const Duration(seconds: 4));
  });

  // Review F5: a host leaving its own meeting ends it for everyone in it.
  for (final starting in [true, false]) {
    testWidgets('a host switching away from its meeting is told it ends it '
        '(starting: $starting)', (tester) async {
      final c = await pump(tester, alone: true);
      final conf = c.read(conferenceProvider.notifier);
      await conf.startMeeting(_room);
      (c.read(voiceChannelProvider.notifier) as _Voice).sitIn(VoiceChannelState(
        participants: {
          conferenceServerId(_confId): {
            kConferenceChannelId: {_self, 'guest'},
          },
        },
        currentServerId: conferenceServerId(_confId),
        currentChannelId: kConferenceChannelId,
      ));
      final go = starting
          ? conf.startMeeting(const ConferenceRoom(
              confId: _otherConf,
              linkKey: '',
              name: 'n',
              waitingRoom: false,
              hasAccessCode: false,
              broadcastMode: false,
              createdAt: 0))
          : conf.requestJoin(_otherConf, linkKey: _linkKey);
      await tester.pumpAndSettle();
      expect(find.text('End your meeting?'), findsOneWidget);
      expect(
          find.text("You'll end your meeting for everyone in it and "
              "${starting ? 'start' : 'join'} this one."),
          findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      await go;
      expect(c.read(conferenceProvider).activeConfId, _confId,
          reason: 'Cancel keeps the meeting running');
    });
  }

  testWidgets('a guest switching meetings is not told it ends anything',
      (tester) async {
    final c = await pump(tester, alone: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    await conf.onAdmitted(_confId);
    (c.read(voiceChannelProvider.notifier) as _Voice).sitIn(VoiceChannelState(
      participants: {
        conferenceServerId(_confId): {
          kConferenceChannelId: {_self, 'host'},
        },
      },
      currentServerId: conferenceServerId(_confId),
      currentChannelId: kConferenceChannelId,
    ));
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch meetings?'), findsOneWidget);
    expect(find.text("You'll leave the meeting you're in and join this one."),
        findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await go;
  });
}
