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
import 'package:hollow/src/core/services/deep_link_service.dart';
import 'package:hollow/src/rust/api/conference.dart' as conference_api;
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/theme/hollow_theme_data.dart';
import 'package:hollow/src/ui/app.dart' show hollowNavigatorKey;
import 'package:hollow/src/ui/shell/voice_room_switch.dart';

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
      {bool alone = false, bool nowhere = false, bool ask = true}) async {
    api.starts = api.knocks = 0;
    final c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(() => _Voice(
          nowhere ? const VoiceChannelState() : _inRoom(alone: alone))),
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
    expect(find.text('Leave the voice room?'), findsOneWidget);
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
    expect(find.text('Leave the voice room?'), findsOneWidget);
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await join;
    expect(api.knocks, 0);
    expect(inLobby(c), isTrue);
  });

  // #192: an empty voice room is still somewhere we chose to wait.
  testWidgets('starting a meeting from a voice room we are alone in asks too, '
      'and Cancel keeps the room', (tester) async {
    final c = await pump(tester, alone: true);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    expect(find.text('Leave the voice room?'), findsOneWidget);
    expect(find.text("You'll leave #lobby and start this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await start;
    expect(api.starts, 0, reason: 'no meeting starts');
    expect(inLobby(c), isTrue, reason: 'the voice room is kept');
    expect(c.read(conferenceProvider).activeConfId, isNull);
  });

  testWidgets('joining a meeting by its link from a voice room we are alone '
      'in asks too', (tester) async {
    final c = await pump(tester, alone: true);
    final join = c
        .read(conferenceProvider.notifier)
        .requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await join;
    expect(api.knocks, 0);
    expect(inLobby(c), isTrue);
  });

  testWidgets('taking our seat again from a voice room we are alone in asks',
      (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.startMeeting(_room);
    await conf.stepOut();
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: true));
    final rejoin = conf.rejoin();
    await tester.pumpAndSettle();
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await rejoin;
    expect(inLobby(c), isTrue);
    expect(c.read(conferenceProvider).lobbyStatus,
        ConferenceLobbyStatus.steppedOut);
  });

  testWidgets('in no call and no meeting, starting asks nothing',
      (tester) async {
    final c = await pump(tester, nowhere: true);
    final start = c.read(conferenceProvider.notifier).startMeeting(_room);
    await tester.pumpAndSettle();
    expect(find.text('Leave the voice room?'), findsNothing);
    await start;
    expect(api.starts, 1);
    expect(c.read(voiceChannelProvider).currentServerId,
        conferenceServerId(_confId));
  });

  testWidgets('a guest waiting in one meeting\'s lobby is asked before '
      'joining another', (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    expect(c.read(conferenceProvider).lobbyStatus,
        ConferenceLobbyStatus.waiting);
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch meetings?'), findsOneWidget);
    expect(find.text("You'll stop waiting for the other meeting and join this "
        'one.'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await go;
    expect(c.read(conferenceProvider).activeConfId, _confId,
        reason: 'the first knock stands');
    expect(api.knocks, 1);
  });

  testWidgets('a refused knock is not a meeting to ask about', (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    conf.onDenied(_confId, 'declined');
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch meetings?'), findsNothing);
    await go;
    expect(c.read(conferenceProvider).activeConfId, _otherConf);
    expect(api.knocks, 2);
  });

  testWidgets('a guest knocking on one meeting from a voice room is told both '
      'are given up before joining another', (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: true));
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text("You'll leave #lobby, stop waiting for the other meeting "
        'and join this one.'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await go;
    expect(c.read(conferenceProvider).activeConfId, _confId);
    expect(inLobby(c), isTrue);
  });

  testWidgets('a guest who stepped out into a voice room is told both are left',
      (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    await conf.onAdmitted(_confId);
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: true));
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Switch meetings?'), findsOneWidget);
    expect(find.text("You'll leave #lobby and the meeting you're in, then join "
        'this one.'), findsOneWidget);
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await go;
    expect(c.read(conferenceProvider).activeConfId, _confId);
  });

  testWidgets('a host stepped out of its running meeting is told a new one '
      'ends it, even with "Don\'t ask again" on', (tester) async {
    final c = await pump(tester, nowhere: true, ask: false);
    final conf = c.read(conferenceProvider.notifier);
    await conf.startMeeting(_room);
    await conf.stepOut();
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: true));
    final go = conf.requestJoin(_otherConf, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('End your meeting?'), findsOneWidget);
    expect(
        find.text("You'll leave #lobby, end your meeting for everyone in it "
            'and join this one.'),
        findsOneWidget);
    expect(find.text("Don't ask again"), findsNothing,
        reason: 'ending a meeting for everyone is never silenced');
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await go;
    expect(c.read(conferenceProvider).activeConfId, _confId,
        reason: 'Cancel keeps the meeting running');
    expect(inLobby(c), isTrue);
    expect(api.knocks, 0);
  });

  testWidgets('"Don\'t ask again" covers meetings too', (tester) async {
    final c = await pump(tester, ask: false);
    final join = c
        .read(conferenceProvider.notifier)
        .requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    expect(find.text('Leave the voice room?'), findsNothing);
    await join;
    expect(api.knocks, 1);
  });

  testWidgets('taking your seat again from a busy voice room asks too',
      (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    final start = conf.startMeeting(_room);
    await tester.pumpAndSettle();
    await start;
    await conf.stepOut();
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: false));
    final rejoin = conf.rejoin();
    await tester.pumpAndSettle();
    expect(find.text('Leave the voice room?'), findsOneWidget);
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
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.requestJoin(_confId, linkKey: _linkKey);
    expect(api.knocks, 1, reason: 'in no call: nothing to ask');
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
    expect(find.text('Leave the voice room?'), findsNothing);
    await admitted;
    expect(c.read(voiceChannelProvider).currentServerId,
        conferenceServerId(_confId));
  });

  testWidgets('an agreed knock is forgotten once that knock ends',
      (tester) async {
    final c = await pump(tester, alone: true);
    final conf = c.read(conferenceProvider.notifier);
    final voice = c.read(voiceChannelProvider.notifier) as _Voice;
    final join = conf.requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await join;
    await conf.leaveMeeting();
    voice.sitIn(const VoiceChannelState());
    await conf.requestJoin(_confId, linkKey: _linkKey);
    voice.sitIn(_inRoom(alone: true));
    final admitted = conf.onAdmitted(_confId);
    await tester.pumpAndSettle();
    expect(find.text("You'll leave #lobby and join this meeting."), findsOneWidget,
        reason: 'the first knock\'s answer died with that knock');
    await tester.tap(find.text('Cancel'));
    await tester.pumpAndSettle();
    await admitted;
    expect(inLobby(c), isTrue);
  });

  testWidgets('a call answered while the knock question is open knocks on '
      'nothing', (tester) async {
    final c = await pump(tester);
    final join = c
        .read(conferenceProvider.notifier)
        .requestJoin(_confId, linkKey: _linkKey);
    await tester.pumpAndSettle();
    (c.read(callProvider.notifier) as _Idle).ring();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await join;
    expect(api.knocks, 0, reason: 'what changed during the question wins');
    expect(c.read(conferenceProvider).activeConfId, isNull);
    expect(inLobby(c), isTrue);
    expect(find.text('Leave your call first'), findsOneWidget);
    await tester.pumpAndSettle(const Duration(seconds: 4));
  });

  testWidgets('a call answered while the rejoin question is open takes no '
      'seat', (tester) async {
    final c = await pump(tester, nowhere: true);
    final conf = c.read(conferenceProvider.notifier);
    await conf.startMeeting(_room);
    await conf.stepOut();
    (c.read(voiceChannelProvider.notifier) as _Voice)
        .sitIn(_inRoom(alone: true));
    final rejoin = conf.rejoin();
    await tester.pumpAndSettle();
    (c.read(callProvider.notifier) as _Idle).ring();
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await rejoin;
    expect(inLobby(c), isTrue);
    expect(c.read(conferenceProvider).lobbyStatus,
        ConferenceLobbyStatus.steppedOut);
    expect(find.text('Leave your call first'), findsOneWidget);
    await tester.pumpAndSettle(const Duration(seconds: 4));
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
    expect(find.text('Leave the voice room?'), findsNothing);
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
    expect(find.text('Leave the voice room?'), findsOneWidget);
    await tester.tap(find.text('Switch'));
    await tester.pumpAndSettle();
    await Future.wait([first, second]);
    expect(api.starts, 1);
    expect(find.text('Leave the voice room?'), findsNothing);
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
      final c = await pump(tester, nowhere: true);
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
    final c = await pump(tester, nowhere: true);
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

  // Vitalik Dec 12: a meeting link asks ONE question.
  group('a meeting link', () {
    var plainAsked = 0;
    Future<({bool go, MeetingLeaveSnapshot? answered})> openLink(
        WidgetTester tester, ProviderContainer c) {
      plainAsked = 0;
      return confirmMeetingLinkJoin(hollowNavigatorKey.currentContext!, c.read,
          confId: _confId, plainQuestion: () async {
        plainAsked++;
        return true;
      });
    }

    testWidgets('from a voice room asks one question that also joins, and the '
        'knock asks nothing more', (tester) async {
      final c = await pump(tester, alone: true);
      final asked = openLink(tester, c);
      await tester.pumpAndSettle();
      expect(find.text('Join this meeting?'), findsOneWidget);
      expect(
          find.text('You opened a meeting invite link. '
              "You'll leave #lobby and join this meeting."),
          findsOneWidget);
      await tester.tap(find.text('Join'));
      await tester.pumpAndSettle();
      final answer = await asked;
      expect(answer.go, isTrue);
      expect(plainAsked, 0);
      final join = c.read(conferenceProvider.notifier).requestJoin(_confId,
          linkKey: _linkKey, answered: answer.answered);
      await tester.pumpAndSettle();
      expect(find.text('Leave the voice room?'), findsNothing,
          reason: 'the link already asked');
      await join;
      expect(api.knocks, 1);
      final admitted = c.read(conferenceProvider.notifier).onAdmitted(_confId);
      await tester.pumpAndSettle();
      expect(find.text('Leave the voice room?'), findsNothing);
      await admitted;
      expect(c.read(voiceChannelProvider).currentServerId,
          conferenceServerId(_confId));
    });

    testWidgets('Cancel knocks on nothing and keeps the room', (tester) async {
      final c = await pump(tester, alone: true);
      final asked = openLink(tester, c);
      await tester.pumpAndSettle();
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      final answer = await asked;
      expect(answer.go, isFalse);
      expect(plainAsked, 0);
      expect(api.knocks, 0);
      expect(inLobby(c), isTrue);
    });

    testWidgets('in no call, only the link\'s own question', (tester) async {
      final c = await pump(tester, nowhere: true);
      final answer = await openLink(tester, c);
      expect(plainAsked, 1);
      expect(answer.answered, isNull);
      expect(find.text('Join this meeting?'), findsNothing);
    });

    testWidgets('hosting our own meeting, it is the end-your-meeting question '
        'with no "Don\'t ask again"', (tester) async {
      final c = await pump(tester, nowhere: true);
      await c.read(conferenceProvider.notifier).startMeeting(const ConferenceRoom(
          confId: _otherConf,
          linkKey: '',
          name: 'n',
          waitingRoom: false,
          hasAccessCode: false,
          broadcastMode: false,
          createdAt: 0));
      final asked = openLink(tester, c);
      await tester.pumpAndSettle();
      expect(find.text('End your meeting?'), findsOneWidget);
      expect(
          find.text('You opened a meeting invite link. '
              "You'll end your meeting for everyone in it and join this one."),
          findsOneWidget);
      expect(find.text('End and join'), findsOneWidget);
      expect(find.text("Don't ask again"), findsNothing);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      expect((await asked).go, isFalse);
      expect(c.read(conferenceProvider).activeConfId, _otherConf);
      expect(api.knocks, 0);
    });

    testWidgets('a room changed since the answer is asked about again',
        (tester) async {
      final c = await pump(tester, nowhere: true);
      final answer = await openLink(tester, c);
      (c.read(voiceChannelProvider.notifier) as _Voice)
          .sitIn(_inRoom(alone: true));
      final join = c.read(conferenceProvider.notifier).requestJoin(_confId,
          linkKey: _linkKey, answered: answer.answered);
      await tester.pumpAndSettle();
      expect(find.text('Leave the voice room?'), findsOneWidget);
      await tester.tap(find.text('Cancel'));
      await tester.pumpAndSettle();
      await join;
      expect(api.knocks, 0);
    });
  });

  testWidgets('the OS link path shows that one question, then knocks',
      (tester) async {
    final c = await pump(tester, alone: true);
    DeepLinkService.instance
      ..attachContainer(c)
      ..notifyShellReady();
    addTearDown(DeepLinkService.instance.dispose);
    DeepLinkService.instance.handleUrl('hollow://conference/$_confId?key=$_linkKey');
    await tester.pumpAndSettle();
    expect(find.text('Join this meeting?'), findsOneWidget);
    expect(find.text('Join conference?'), findsNothing);
    await tester.tap(find.text('Join'));
    await tester.pumpAndSettle();
    expect(find.text('Leave the voice room?'), findsNothing);
    expect(api.knocks, 1);
  });
}
