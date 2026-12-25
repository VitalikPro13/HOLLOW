import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/os_call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/call_audio_hold.dart';
import 'package:hollow/src/core/services/os_call_service.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/realtime_session_flag.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';
import 'helpers/room_plugin.dart';
import 'helpers/slow_seat_node.dart';
import 'helpers/test_app.dart';

/// A change of voice room is ONE call to the phone (#109): Android refuses a microphone
/// service started from the background, so an `end` in the middle of a move silences a
/// phone in a pocket for good.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = RoomPlugin();
  final node = SlowSeatNode();
  final os = _Os();
  late ProviderContainer c;
  late VoiceChannelNotifier vc;
  late List<bool> relayTold;
  VoiceChannelState state() => c.read(voiceChannelProvider);

  setUpAll(() {
    RustLib.initMock(api: node);
    SoundService.enabled = false;
    plugin.install();
    debugOsCallPlatform = true;
    CallAudioHold.debugAndroidOverride = true;
    VoiceChannelNotifier.landingWait = const Duration(milliseconds: 150);
  });
  tearDownAll(() {
    debugOsCallPlatform = null;
    CallAudioHold.debugAndroidOverride = null;
    RealtimeSessionFlag.sink = null;
  });
  setUp(() {
    plugin.reset();
    node.reset();
    os.calls.clear();
    CallAudioHold.debugReset();
    RealtimeSessionFlag.reset();
    relayTold = [];
    RealtimeSessionFlag.sink = relayTold.add;
    debugOverlayMic = overlayMicOn(FakeMic([]));
    c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
      osCallChannelProvider.overrideWithValue(os),
    ]));
    addTearDown(c.dispose);
    vc = c.read(voiceChannelProvider.notifier);
    node.vc = vc;
    c.listen(osCallServiceProvider, (_, _) {}, fireImmediately: true);
    addTearDown(() async {
      await vc.leaveChannel();
      await Future<void>.delayed(const Duration(milliseconds: 20));
    });
  });

  Future<void> settle([int ms = 100]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  /// Sits in [room] with the phone's call up, and forgets how it got there.
  Future<void> sit(String room) async {
    await vc.joinChannel('srv', room);
    await settle();
    expect(os.methods, contains('begin'), reason: 'control');
    expect(CallAudioHold.held, {'voice-channel'}, reason: 'control');
    os.calls.clear();
    plugin.seen.clear();
    relayTold.clear();
  }

  Future<bool> move(String from, String to,
          {SeatHand hand = SeatHand.other}) =>
      vc.moveSeat(
          serverId: 'srv',
          fromChannel: from,
          toChannel: to,
          hand: hand,
          away: hand == SeatHand.afk);

  void expectOneSession() {
    expect(os.methods, isNot(contains('end')));
    expect(os.methods, isNot(contains('begin')));
    expect(relayTold, isEmpty, reason: 'the relay would take us for away');
  }

  void expectSessionOver() {
    expect(state().isInVoiceChannel, isFalse);
    expect(state().changingRoom, isFalse);
    expect([for (final m in os.methods) if (m == 'end') m], hasLength(1));
    expect(CallAudioHold.held, isEmpty);
    expect(RealtimeSessionFlag.isActive, isFalse);
  }

  group('the phone keeps its one call', () {
    for (final (name, go) in <(String, Future<void> Function())>[
      ('a move', () => move('a', 'b')),
      ('our own click', () => vc.joinChannel('srv', 'b')),
      ('the way to the AFK room', () {
        node.afk = 'b';
        return move('a', 'b', hand: SeatHand.afk);
      }),
    ]) {
      test('through $name', () async {
        await sit('a');
        await go();
        await settle();
        expect(state().currentChannelId, 'b');
        expect(state().changingRoom, isFalse);
        expectOneSession();
        final silent = state().isSilent;
        expect(CallAudioHold.held, silent ? isEmpty : {'voice-channel'});
      });
    }

    test('and its audio is never let go of on the way', () async {
      await sit('a');
      final gate = node.seatGate = Completer<void>();
      await move('a', 'b');
      await settle();
      expect(state().isInVoiceChannel, isFalse, reason: 'precondition');
      expect(CallAudioHold.held, {'voice-channel'});
      expect(RealtimeSessionFlag.isActive, isTrue);
      expect(c.read(appLockBusyProvider), isNotNull,
          reason: 'the lock would rise over a live call');
      gate.complete();
      await settle();
      expect(plugin.seen, isNot(contains('releaseCallAudioKey')));
      expectOneSession();
    });

    test('through two moves in a row, and out of the AFK room again', () async {
      node.afk = 'b';
      await sit('a');
      await move('a', 'b');
      await settle();
      await move('b', 'c');
      await settle();
      expect(state().currentChannelId, 'c');
      expect(CallAudioHold.held, {'voice-channel'});
      expectOneSession();
    });

    test('through a click that overtakes a move', () async {
      await sit('a');
      final gate = node.leaveGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      final clicked = vc.joinChannel('srv', 'c');
      await settle(20);
      gate.complete();
      await Future.wait([moving, clicked]);
      await settle();
      expect(state().currentChannelId, 'c');
      expect(CallAudioHold.held, {'voice-channel'});
      expectOneSession();
    });

    test('through a click made while the old room, already left, still closes',
        () async {
      await sit('a');
      final gate = plugin.hold('streamDispose');
      final moving = move('a', 'b');
      await settle();
      expect(plugin.held, ['streamDispose'], reason: 'precondition');
      expect(state().isInVoiceChannel, isFalse, reason: 'precondition');
      final clicked = vc.joinChannel('srv', 'c');
      await settle(20);
      gate.complete();
      expect(await moving, isFalse);
      await clicked;
      await settle();
      expect(state().currentChannelId, 'c');
      expect(plugin.seen, isNot(contains('releaseCallAudioKey')));
      expectOneSession();
    });

    test('while a slow setting is read on arrival', () async {
      await sit('a');
      final gate = node.afkGate = Completer<void>();
      await move('a', 'b');
      await settle(400);
      expect(CallAudioHold.held, {'voice-channel'});
      gate.complete();
      await settle();
      expect(state().currentChannelId, 'b');
      expectOneSession();
    });
  });

  group('a change that ends in no room ends the call', () {
    test('when the node throws at the join', () async {
      await sit('a');
      node.joinError = StateError('no');
      await expectLater(move('a', 'b'), throwsStateError);
      await settle();
      expectSessionOver();
      expect(vc.movingTo, isNull);
    });

    test('when the node never answers the join', () async {
      await sit('a');
      node.refuses = true;
      await move('a', 'b');
      await settle(50);
      expect(CallAudioHold.held, {'voice-channel'}, reason: 'control');
      await settle(250);
      expectSessionOver();
    });

    test('when the person leaves between the rooms', () async {
      await sit('a');
      final gate = node.leaveGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      final leaving = vc.leaveChannel();
      gate.complete();
      await Future.wait([moving, leaving]);
      await settle();
      expectSessionOver();
    });

    test('when they are put out of the new room before it opened', () async {
      await sit('a');
      final gate = node.afkGate = Completer<void>();
      await move('a', 'b');
      await settle(20);
      vc.onLocalLeft();
      gate.complete();
      await settle();
      expectSessionOver();
      expect(plugin.open, isEmpty);
    });

    test('when a call was picked up between the rooms', () async {
      await sit('a');
      final gate = node.leaveGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      final clicked = vc.joinChannel('srv', 'c');
      c.read(callProvider.notifier).state = const CallState(
          status: CallStatus.ringing,
          direction: CallDirection.incoming,
          peerId: 'ada',
          callId: 'x');
      gate.complete();
      await Future.wait([moving, clicked]);
      await settle();
      expectSessionOver();
      c.read(callProvider.notifier).state = const CallState();
    });

    test('a seat that lands after the wait is a room as any other', () async {
      await sit('a');
      final gate = node.seatGate = Completer<void>();
      await move('a', 'b');
      await settle(300);
      expectSessionOver();
      gate.complete();
      await settle();
      expect(state().currentChannelId, 'b');
      expect(CallAudioHold.held, {'voice-channel'});
      expect(os.methods.last, isNot('end'));
    });

    test('and a first join the node never answers lets go too', () async {
      node.refuses = true;
      await vc.joinChannel('srv', 'a');
      expect(RealtimeSessionFlag.isActive, isTrue, reason: 'control');
      await settle(300);
      expect(CallAudioHold.held, isEmpty);
      expect(RealtimeSessionFlag.isActive, isFalse);
    });
  });

  group('the notification between two rooms', () {
    test('Hang up leaves for good', () async {
      await sit('a');
      final gate = node.seatGate = Completer<void>();
      await move('a', 'b');
      await settle();
      await os.press('osEnd');
      gate.complete();
      await settle();
      expect(node.log.last, 'leave b');
      expectSessionOver();
      expect(plugin.open, isEmpty);
    });

    test('Mute lands muted, and the phone never shows an open mic', () async {
      await sit('a');
      final gate = node.seatGate = Completer<void>();
      await move('a', 'b');
      await settle();
      await os.press('osMute', {'muted': true});
      await settle(20);
      gate.complete();
      await settle();
      expect((state().currentChannelId, state().isMuted), ('b', true));
      expect(plugin.micLive, isFalse);
      expect([for (final a in os.all('setMuted')) a['muted']],
          isNot(contains(false)));
    });

    test('a mute carried along is not taken off on the way', () async {
      await sit('a');
      vc.toggleMute();
      await settle();
      os.calls.clear();
      await move('a', 'b');
      await settle();
      expect(state().isMuted, isTrue);
      expect(os.all('setMuted'), isEmpty);
    });
  });

  test('a call picked up between the rooms leaves voice first', () async {
    await sit('a');
    final gate = node.seatGate = Completer<void>();
    await move('a', 'b');
    await settle(20);
    final call = c.read(callProvider.notifier);
    await call.handleCallSignal('peer', 'invite', '{"call_id":"c2"}');
    final accepted = call.acceptCall();
    gate.complete();
    await accepted;
    await settle();
    expect(state().isInVoiceChannel, isFalse,
        reason: 'the room and the call would share the microphone');
    await call.endCall();
  });

  test('the call notification says muted in the AFK room, and Unmute there '
      'opens nothing', () async {
    node.afk = 'a';
    await vc.joinChannel('srv', 'a');
    await settle();
    expect(state().isSilent, isTrue, reason: 'control');
    expect([for (final a in os.all('setMuted')) a['muted']], [true]);
    await os.press('osMute', {'muted': false});
    await settle();
    expect(os.last('setMuted')?['muted'], isTrue);
    expect(plugin.open, isEmpty);
  });
}

class _Os implements OsCallChannel {
  final calls = <(String, Map<String, Object?>)>[];
  Future<Object?> Function(String, Map<Object?, Object?>)? _handler;
  String? _uuid;

  List<String> get methods => [for (final c in calls) c.$1];
  List<Map<String, Object?>> all(String method) =>
      [for (final c in calls) if (c.$1 == method) c.$2];
  Map<String, Object?>? last(String method) => all(method).lastOrNull;

  Future<void> press(String method, [Map<String, Object?> args = const {}]) =>
      _handler!(method, {'uuid': _uuid, ...args});

  @override
  Future<Object?> invoke(String method, [Map<String, Object?>? args]) async {
    calls.add((method, args ?? const {}));
    if (method != 'begin') return method == 'available' ? true : null;
    _uuid = args!['uuid'] as String;
    return {'ok': false};
  }

  @override
  void setHandler(
          Future<Object?> Function(String, Map<Object?, Object?>)? handler) =>
      _handler = handler;
}
