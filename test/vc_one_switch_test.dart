import 'dart:async';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/relay_denial_provider.dart';
import 'package:hollow/src/core/providers/sibling_call_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/providers/webrtc_provider.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/webrtc_service.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// One device, one room (#109): a click, a move by someone else and AFK all change rooms
/// through one queue, and the mic never arrives more open than it left.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final node = _Node();
  setUpAll(() {
    RustLib.initMock(api: node);
    SoundService.enabled = false;
  });

  late ProviderContainer c;
  late VoiceChannelNotifier vc;
  VoiceChannelState state() => c.read(voiceChannelProvider);

  setUp(() {
    node.reset();
    c = ProviderContainer(overrides: [
      voiceChannelProvider.overrideWith(_Room.new),
      webRtcProvider.overrideWith(_NoDataChannels.new),
      callProvider.overrideWith(_NoCall.new),
      callElsewhereProvider.overrideWithValue(null),
      serverRelayDeniedProvider.overrideWith((ref, _) => false),
      serverElsewhereProvider.overrideWith((ref, _) => null),
    ]);
    addTearDown(c.dispose);
    vc = c.read(voiceChannelProvider.notifier);
    node.vc = vc;
  });

  Future<bool> move(String from, String to,
          {SeatHand hand = SeatHand.other, bool away = false}) =>
      vc.moveSeat(
          serverId: 'srv',
          fromChannel: from,
          toChannel: to,
          hand: hand,
          away: away);

  Future<void> settle() => pumpEventQueue(times: 200);

  test('a move leaves the old room before it takes the new one', () async {
    expect(await move('a', 'b'), isTrue);
    await settle();
    expect(node.log, ['leave a', 'join b']);
    expect(node.seats, {'b'});
    expect(state().currentChannelId, 'b');
  });

  test('two movers at once end in one room', () async {
    await Future.wait([move('a', 'b'), move('a', 'c')]);
    await settle();
    expect(node.mostSeats, 1);
    expect(node.seats, {'b'}, reason: 'the second names a room already left');
  });

  test('a click while a move runs wins, and one seat is left', () async {
    final moving = move('a', 'b');
    await vc.joinChannel('srv', 'c');
    await moving;
    await settle();
    expect(node.mostSeats, 1);
    expect(node.seats, {'c'});
  });

  test('a move behind a click is dropped: the person chose', () async {
    final clicked = vc.joinChannel('srv', 'c');
    expect(await move('a', 'b'), isFalse);
    await clicked;
    await settle();
    expect(node.seats, {'c'});
  });

  test('the newest of three clicks is where they end', () async {
    await Future.wait([
      vc.joinChannel('srv', 'b'),
      vc.joinChannel('srv', 'c'),
      vc.joinChannel('srv', 'd'),
    ]);
    await settle();
    expect(node.mostSeats, 1);
    expect(node.seats, {'d'});
  });

  test('a leave while a move runs leaves them nowhere', () async {
    final gate = node.leaveGate = Completer<void>();
    final moving = move('a', 'b');
    await pumpEventQueue();
    final leaving = vc.leaveChannel();
    gate.complete();
    await Future.wait([moving, leaving]);
    await settle();
    expect(node.seats, isEmpty);
    expect(state().isInVoiceChannel, isFalse);
  });

  test('a leave clicked before the new seat landed ends that seat too',
      () async {
    final gate = node.seatGate = Completer<void>();
    await move('a', 'b');
    final leaving = vc.leaveChannel();
    gate.complete();
    await leaving;
    await settle();
    expect(node.seats, isEmpty);
  });

  test('a room left and joined again is not the one the move meant', () async {
    expect(await move('b', 'c'), isFalse);
    expect(node.log, isEmpty);
  });

  test('a join the node throws at frees the next one', () async {
    node.joinError = StateError('no');
    await expectLater(vc.joinChannel('srv', 'b'), throwsStateError);
    node.joinError = null;
    await vc.joinChannel('srv', 'c');
    await settle();
    expect(node.seats, {'c'});
  });

  group('the mic', () {
    test('stays muted and deafened across a move and a click', () async {
      vc.toggleMute();
      await move('a', 'b');
      await settle();
      expect(state().isMuted, isTrue, reason: 'a move opened a muted mic');
      vc.toggleDeafen();
      await vc.joinChannel('srv', 'c');
      await settle();
      expect((state().isMuted, state().isDeafened), (true, true));
      vc.toggleDeafen();
      expect(state().isMuted, isTrue,
          reason: 'the mute from before the deafen was lost on the way');
    });

    test('stays open for someone present, and shuts for someone away',
        () async {
      await move('a', 'b');
      await settle();
      expect(state().isMuted, isFalse);
      await move('b', 'c', away: true);
      await settle();
      expect(state().isMuted, isTrue);
    });

    test('is kept when a newer click overtakes a click mid-leave', () async {
      vc.toggleMute();
      final gate = node.leaveGate = Completer<void>();
      final first = vc.joinChannel('srv', 'b');
      await pumpEventQueue();
      final second = vc.joinChannel('srv', 'c');
      gate.complete();
      await Future.wait([first, second]);
      await settle();
      expect(node.seats, {'c'});
      expect(state().isMuted, isTrue);
    });

    test('starts open again after a real leave', () async {
      vc.toggleMute();
      await vc.leaveChannel();
      await settle();
      await vc.joinChannel('srv', 'b');
      await settle();
      expect(state().isMuted, isFalse);
    });
  });
}

/// Rust as Dart sees it: seats change in the order the calls are made, and the events that
/// say so arrive later.
class _Node implements RustLibApi {
  late VoiceChannelNotifier vc;
  final log = <String>[];
  final seats = <String>{};
  int mostSeats = 0;
  Completer<void>? leaveGate;
  Completer<void>? seatGate;
  Object? joinError;
  Future<void> _events = Future.value();

  void reset() {
    log.clear();
    seats
      ..clear()
      ..add('a');
    mostSeats = 1;
    leaveGate = seatGate = null;
    joinError = null;
    _events = Future.value();
  }

  void _event(void Function() tell, {Completer<void>? after}) =>
      _events = _events
          .then((_) => after?.future)
          .then((_) => Future<void>.delayed(Duration.zero))
          .then((_) => tell());

  @override
  Future<void> crateApiNetworkVoiceChannelLeave(
      {required String serverId, required String channelId}) async {
    await leaveGate?.future;
    log.add('leave $channelId');
    if (seats.remove(channelId)) _event(vc.onLocalLeft);
  }

  @override
  Future<void> crateApiNetworkVoiceChannelJoin(
      {required String serverId, required String channelId}) async {
    final error = joinError;
    if (error != null) throw error;
    log.add('join $channelId');
    seats.add(channelId);
    if (seats.length > mostSeats) mostSeats = seats.length;
    _event(
        // The media bring-up behind the seat has no devices here and fails.
        () => unawaited(
            vc.onLocalJoined(serverId, channelId).catchError((_) {})),
        after: seatGate);
  }

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}

class _Room extends VoiceChannelNotifier {
  @override
  VoiceChannelState build() => const VoiceChannelState(
      currentServerId: 'srv', currentChannelId: 'a', currentChannelName: 'A');
}

class _NoCall extends CallNotifier {
  @override
  CallState build() => const CallState();
}

class _NoDataChannels extends WebRtcNotifier {
  @override
  WebRtcService get service => throw StateError('no data channels here');
}
