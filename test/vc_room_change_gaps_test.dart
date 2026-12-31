import 'dart:async';
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/audio_route.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';
import 'helpers/room_plugin.dart';
import 'helpers/slow_seat_node.dart';
import 'helpers/test_app.dart';

/// What a change of voice room does when the node or the person acts in its gaps (#109):
/// nobody lands with a microphone more open than before, or keeps one in no room.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = RoomPlugin();
  final node = SlowSeatNode();
  late ProviderContainer c;
  late VoiceChannelNotifier vc;
  VoiceChannelState state() => c.read(voiceChannelProvider);

  setUpAll(() {
    RustLib.initMock(api: node);
    SoundService.enabled = false;
    plugin.install();
  });
  setUp(() {
    plugin.reset();
    node.reset();
    debugOverlayMic = overlayMicOn(FakeMic([]));
    c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
    ]));
    addTearDown(c.dispose);
    vc = c.read(voiceChannelProvider.notifier);
    node.vc = vc;
    addTearDown(() async {
      await vc.leaveChannel();
      await Future<void>.delayed(const Duration(milliseconds: 20));
    });
  });

  Future<void> settle([int ms = 80]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  Future<bool> move(String from, String to) => vc.moveSeat(
      serverId: 'srv', fromChannel: from, toChannel: to, hand: SeatHand.other);

  group('put out of the room', () {
    test('while its AFK setting is read, nothing brings it back', () async {
      final gate = node.afkGate = Completer<void>();
      await vc.joinChannel('srv', 'a');
      await settle(20);
      vc.onLocalLeft();
      gate.complete();
      await settle();
      expect(state().isInVoiceChannel, isFalse);
      expect(plugin.open, isEmpty);
    });

    test('while it wakes from being the AFK room, no microphone stays open',
        () async {
      node.afk = 'a';
      await vc.joinChannel('srv', 'a');
      await settle();
      final gate = node.deviceGate = Completer<void>();
      node.afk = null;
      await vc.onServerAccessChanged('srv');
      await settle(20);
      vc.onLocalLeft();
      gate.complete();
      await settle();
      expect(state().isInVoiceChannel, isFalse);
      expect(plugin.open, isEmpty);
    });
  });

  group('a press between two rooms', () {
    /// Moved from "a", between the rooms until the gate opens.
    Future<(Completer<void>, Future<bool>)> between() async {
      await vc.joinChannel('srv', 'a');
      await settle();
      expect(plugin.micLive, isTrue, reason: 'control');
      final gate = node.afkGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      expect(state().isInVoiceChannel, isFalse, reason: 'precondition');
      return (gate, moving);
    }

    test('of Mute lands muted, and is shown at once', () async {
      final (gate, moving) = await between();
      vc.toggleMute();
      expect(state().isMuted, isTrue);
      gate.complete();
      expect(await moving, isTrue);
      await settle();
      expect(state().currentChannelId, 'b');
      expect(state().isMuted, isTrue);
      expect(plugin.micLive, isFalse);
    });

    test('of Deafen lands deafened, and its end gives back the open mic',
        () async {
      final (gate, moving) = await between();
      vc.toggleDeafen();
      gate.complete();
      await moving;
      await settle();
      expect((state().isMuted, state().isDeafened), (true, true));
      expect(plugin.micLive, isFalse);
      vc.toggleDeafen();
      await settle();
      expect((state().isMuted, state().isDeafened), (false, false));
    });

    test('while the old room still closes shuts the old microphone at once',
        () async {
      await vc.joinChannel('srv', 'a');
      await settle();
      final gate = node.leaveGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      expect(state().currentChannelId, 'a', reason: 'precondition');
      vc.toggleMute();
      await settle(20);
      expect(plugin.micLive, isFalse);
      gate.complete();
      await moving;
      await settle();
      expect((state().currentChannelId, state().isMuted), ('b', true));
      expect(plugin.micLive, isFalse);
    });

    test('while leaving for good does nothing', () async {
      await vc.joinChannel('srv', 'a');
      await settle();
      final gate = node.leaveGate = Completer<void>();
      final leaving = vc.leaveChannel();
      await settle(20);
      vc.toggleMute();
      expect(state().isMuted, isFalse);
      gate.complete();
      await leaving;
    });
  });

  test('someone moved while away is shown muted from the start, so a press on '
      'the way does what it says', () async {
    await vc.joinChannel('srv', 'a');
    await settle();
    final gate = node.leaveGate = Completer<void>();
    final moving = vc.moveSeat(
        serverId: 'srv',
        fromChannel: 'a',
        toChannel: 'b',
        hand: SeatHand.other,
        away: true);
    await settle(20);
    expect((state().currentChannelId, state().isMuted), ('a', true));
    gate.complete();
    await moving;
    await settle();
    expect(state().isMuted, isTrue);
  });

  group('a phone at the ear', () {
    setUp(() {
      VoiceChannelNotifier.debugMobileOverride = true;
      AudioRoutes.debugSupportedOverride = true;
    });
    tearDown(() {
      VoiceChannelNotifier.debugMobileOverride = null;
      AudioRoutes.debugSupportedOverride = null;
    });

    /// In "a" on the earpiece; every route from here on is the change's own.
    Future<void> atTheEar() async {
      await vc.joinChannel('srv', 'a');
      await settle();
      expect(plugin.routes, contains(true), reason: 'a room starts loud');
      vc.setSpeaker(false);
      await settle();
      plugin.routes.clear();
    }

    test('is never loud on the way to another room, nor in it', () async {
      await atTheEar();
      final gate = node.afkGate = Completer<void>();
      final moving = move('a', 'b');
      await settle(20);
      expect(state().isInVoiceChannel, isFalse, reason: 'precondition');
      expect(state().isSpeakerOn, isFalse);
      gate.complete();
      await moving;
      // Past the late second try at the route.
      await settle(1400);
      expect(state().currentChannelId, 'b');
      expect(state().isSpeakerOn, isFalse);
      expect(plugin.routes, isNotEmpty);
      expect(plugin.routes, everyElement(isFalse));
    });

    test('stays there through the AFK room', () async {
      await atTheEar();
      node.afk = 'b';
      await move('a', 'b');
      await settle();
      expect(state().isSilent, isTrue, reason: 'precondition');
      await move('b', 'c');
      await settle();
      expect((state().currentChannelId, state().isSpeakerOn), ('c', false));
      expect(plugin.routes, everyElement(isFalse));
    });

    test('stays there when the AFK room opens again', () async {
      await atTheEar();
      node.afk = 'b';
      await move('a', 'b');
      await settle();
      node.afk = null;
      await vc.onServerAccessChanged('srv');
      await settle();
      expect((state().isSilent, state().isSpeakerOn), (false, false));
      expect(plugin.routes, everyElement(isFalse));
    });

    test('starts the next voice session loud', () async {
      await atTheEar();
      await vc.leaveChannel();
      await settle();
      await vc.joinChannel('srv', 'b');
      await settle();
      expect(state().isSpeakerOn, isTrue);
      expect(plugin.routes.last, isTrue);
    });
  });

  test('a loud phone stays loud in the next room', () async {
    VoiceChannelNotifier.debugMobileOverride = true;
    AudioRoutes.debugSupportedOverride = true;
    addTearDown(() {
      VoiceChannelNotifier.debugMobileOverride = null;
      AudioRoutes.debugSupportedOverride = null;
    });
    node.afk = 'a';
    // The AFK room opens no media, so nothing set a route there.
    await vc.joinChannel('srv', 'a');
    await settle();
    await move('a', 'b');
    await settle();
    expect(state().isSpeakerOn, isTrue);
    await move('b', 'c');
    await settle();
    expect((state().currentChannelId, state().isSpeakerOn), ('c', true));
    expect(plugin.routes, isNotEmpty);
    expect(plugin.routes, everyElement(isTrue));
  });

  group('a node slower than the wait for a seat', () {
    setUp(() => VoiceChannelNotifier.seatWait = const Duration(milliseconds: 60));
    tearDown(() => VoiceChannelNotifier.seatWait = const Duration(seconds: 5));

    /// Moved from "a" to "b", and the node has only said that we left "a".
    Future<void> asked() async {
      node.quiet = true;
      final moving = move('a', 'b');
      await settle(20);
      vc.onLocalLeft();
      expect(await moving, isTrue);
      expect(node.log.last, 'join b', reason: 'precondition');
    }

    test('a click over the late seat keeps the mute and ends in its room',
        () async {
      await vc.joinChannel('srv', 'a');
      await settle();
      vc.toggleMute();
      await asked();
      await vc.joinChannel('srv', 'c');
      expect(node.log.last, 'join c');
      unawaited(vc.onLocalJoined('srv', 'b'));
      vc.onLocalLeft();
      unawaited(vc.onLocalJoined('srv', 'c'));
      await settle();
      expect((state().currentChannelId, state().isMuted), ('c', true));
      expect(plugin.micLive, isFalse);
      node.quiet = false;
    });

    test('a leave ends the seat that lands after it', () async {
      await vc.joinChannel('srv', 'a');
      await settle();
      await asked();
      await vc.leaveChannel();
      expect(node.log.last, 'leave b');
      unawaited(vc.onLocalJoined('srv', 'b'));
      vc.onLocalLeft();
      await settle();
      expect(state().isInVoiceChannel, isFalse);
      expect(plugin.open, isEmpty);
      node.quiet = false;
    });

    test('nor does one whose setting is still read then', () async {
      await vc.joinChannel('srv', 'a');
      await settle();
      await asked();
      final gate = node.afkGate = Completer<void>();
      unawaited(vc.onLocalJoined('srv', 'b'));
      await vc.leaveChannel();
      expect(node.log.last, 'leave b');
      gate.complete();
      await settle();
      expect(state().isInVoiceChannel, isFalse);
      expect(plugin.open, isEmpty);
      node.quiet = false;
    });
  });

  test('a mute said while the AFK setting is read is still shown', () async {
    await vc.joinChannel('srv', 'a');
    await settle();
    final seat = node.seatGate = Completer<void>();
    final joining = vc.joinChannel('srv', 'b');
    await settle(20);
    await vc.handleSignal('old', 'audio_state',
        jsonEncode({'muted': true, 'deafened': false}), 'srv', 'a');
    final gate = node.afkGate = Completer<void>();
    seat.complete();
    await settle(20);
    vc.onPeerJoined('srv', 'b', 'mira');
    await vc.handleSignal('mira', 'audio_state',
        jsonEncode({'muted': true, 'deafened': false}), 'srv', 'b');
    gate.complete();
    await joining;
    await settle();
    expect(state().currentChannelId, 'b');
    expect(state().getPeerAudioState('mira').isMuted, isTrue);
    expect(state().getPeerAudioState('old').isMuted, isFalse,
        reason: 'what was said in the old room stays there');
  });
}
