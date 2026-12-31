import 'dart:async';
import 'dart:convert';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/recording_provider.dart';
import 'package:hollow/src/core/providers/seat_notice_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/voice_seat.dart';
import 'package:hollow/src/rust/api/crdt.dart' show AfkVoiceFfi;
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';
import 'helpers/room_plugin.dart';
import 'helpers/test_app.dart';

/// The server's AFK room (#109): no microphone is open there and nothing is played, and
/// nobody comes out of it with an open microphone by someone else's hand.
///
/// The real room and its real service, over a plugin that counts what stays open.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = RoomPlugin();
  final node = _Node();
  late ProviderContainer c;
  late VoiceChannelNotifier vc;
  VoiceChannelState state() => c.read(voiceChannelProvider);

  setUpAll(() {
    RustLib.initMock(api: node);
    SoundService.enabled = false;
    plugin.install();
    VoiceChannelNotifier.silenceNotice = const Duration(milliseconds: 80);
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
    c.listen(seatNoticeProvider, (_, _) {});
    // Ends the level poll of a room still open.
    addTearDown(() async {
      await vc.leaveChannel();
      await Future<void>.delayed(const Duration(milliseconds: 20));
    });
  });

  Future<void> settle([int ms = 60]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  Future<void> sit(String room) async {
    await vc.joinChannel('srv', room);
    await settle();
    expect(state().currentChannelId, room, reason: 'precondition');
  }

  Future<void> moved(String from, String to,
      {SeatHand hand = SeatHand.other, bool away = false}) async {
    expect(
        await vc.moveSeat(
            serverId: 'srv',
            fromChannel: from,
            toChannel: to,
            hand: hand,
            away: away),
        isTrue);
    await settle();
  }

  Future<void> afkIs(String? room) async {
    node.afk = room;
    await vc.onServerAccessChanged('srv');
    await settle(20);
  }

  test('no microphone, camera or connection is open in it', () async {
    node.afk = 'afk';
    vc.onPeerJoined('srv', 'afk', 'old-app');
    await sit('afk');
    expect(state().isSilent, isTrue);
    await vc.onRemotePeerJoined('old-app');
    for (final signal in [
      'sdp_offer', 'camera_state', 'screen_state', 'screen_offer', //
      'screen_watch', 'screen_assign',
    ]) {
      await vc.handleSignal(
          'old-app',
          signal,
          jsonEncode({'sdp': 'v=0', 'enabled': true, 'want': true}),
          'srv',
          'afk');
    }
    await vc.toggleCamera();
    await vc.startScreenShare('x', 1280, 720, 30);
    await settle();
    expect(plugin.open, isEmpty);
    expect(plugin.seen, isNot(contains('getUserMedia')));
    expect(state().peerScreenSharing, isEmpty);
    expect(state().peerCameraOn, isEmpty);
    await c.read(recordingProvider.notifier).startRecording();
    expect(c.read(recordingProvider).isMyRecording, isFalse,
        reason: 'the recorder would open the microphone');
  });

  test('the others are told we neither speak nor hear there', () async {
    node.afk = 'afk';
    vc.onPeerJoined('srv', 'afk', 'mira');
    await sit('afk');
    expect(node.audioTo('mira').last, {'muted': true, 'deafened': true});
    node.signals.clear();
    await vc.onRemotePeerJoined('late');
    expect(node.audioTo('late').last, {'muted': true, 'deafened': true});
  });

  test('an open microphone goes in, and only their own click takes it out open',
      () async {
    node.afk = 'afk';
    await sit('a');
    expect(plugin.micLive, isTrue, reason: 'control');
    await moved('a', 'afk');
    expect(plugin.open, isEmpty);
    vc.toggleMute();
    vc.toggleDeafen();
    expect((state().isMuted, state().isDeafened), (false, false),
        reason: 'the buttons do nothing where no microphone is');
    await sit('b');
    expect(state().isMuted, isFalse);
    expect(plugin.micLive, isTrue);
  });

  test('someone else takes them out muted, and nothing is ever sent', () async {
    node.afk = 'afk';
    await sit('a');
    await moved('a', 'afk');
    plugin.enabled.clear();
    final gate = plugin.hold('getUserMedia');
    expect(
        await vc.moveSeat(
            serverId: 'srv',
            fromChannel: 'afk',
            toChannel: 'b',
            hand: SeatHand.other),
        isTrue);
    await settle();
    expect(plugin.held, ['getUserMedia'], reason: 'precondition');
    expect(plugin.captureMuted, isTrue,
        reason: 'the microphone opens before the mute is known');
    gate.complete();
    await settle();
    expect(state().isMuted, isTrue);
    expect(plugin.micLive, isFalse);
  });

  test('a deafen and a mute are in place before audio starts, and are said',
      () async {
    await sit('a');
    vc.toggleDeafen();
    vc.onPeerJoined('srv', 'b', 'mira');
    node.signals.clear();
    final gate = plugin.hold('frameCryptorFactoryCreateKeyProvider');
    await vc.joinChannel('srv', 'b');
    await settle();
    expect(plugin.held, ['frameCryptorFactoryCreateKeyProvider'],
        reason: 'precondition: the first step of the audio');
    expect(vc.service!.isDeafened, isTrue, reason: 'voices play meanwhile');
    expect(plugin.captureMuted, isTrue);
    gate.complete();
    await settle();
    expect(plugin.micLive, isFalse);
    expect(node.audioTo('mira').last, {'muted': true, 'deafened': true});
  });

  test('a setting that cannot be read is no AFK room, but opens no mic for '
      'someone out of one', () async {
    node.afk = 'afk';
    await sit('a');
    await sit('afk');
    node.afkError = StateError('locked');
    await sit('b');
    expect((state().isSilent, state().isMuted), (false, true));
    expect(plugin.micLive, isFalse);
    // An ordinary change of room is untouched by it.
    vc.toggleMute();
    await sit('a');
    expect(state().isMuted, isFalse);
  });

  test('the app itself brings them in; a room that is AFK no more finds them '
      'muted', () async {
    await sit('a');
    await moved('a', 'afk', hand: SeatHand.afk, away: true);
    expect((state().isSilent, state().isMuted), (false, true),
        reason: 'the setting changed on the way');
    expect(plugin.micLive, isFalse);
  });

  test('a mute stays shut in an unmute that the AFK room never saw', () async {
    node.afk = 'afk';
    await sit('a');
    vc.toggleMute();
    await sit('afk');
    await sit('b');
    expect(state().isMuted, isTrue);
  });

  group('the setting changes under us', () {
    test('a room named AFK warns first, then goes silent', () async {
      vc.onPeerJoined('srv', 'a', 'mira');
      await sit('a');
      await vc.toggleCamera();
      await settle();
      expect(plugin.open, contains('camera'), reason: 'precondition');
      await afkIs('a');
      expect((state().fallsSilent, state().isSilent), (true, false));
      expect(plugin.micLive, isTrue, reason: 'cut off without a warning');
      await settle(200);
      expect((state().fallsSilent, state().isSilent), (false, true));
      expect(plugin.open, isEmpty);
      expect(state().isCameraOn, isFalse);
      expect(state().currentChannelId, 'a', reason: 'the seat stays');
      expect(node.log, ['join a']);
      expect(node.audioTo('mira').last, {'muted': true, 'deafened': true});
    });

    test('taken back within the warning, nothing happens', () async {
      await sit('a');
      await afkIs('a');
      await afkIs(null);
      expect(state().fallsSilent, isFalse);
      await settle(200);
      expect(state().isSilent, isFalse);
      expect(plugin.micLive, isTrue);
    });

    test('left within the warning, the next room is not silenced', () async {
      await sit('a');
      await afkIs('a');
      await sit('b');
      await settle(200);
      expect((state().isSilent, state().fallsSilent), (false, false));
      expect(plugin.micLive, isTrue);
    });

    test('a room that is AFK no more is heard again, with our mic shut',
        () async {
      node.afk = 'a';
      await sit('a');
      await afkIs('b');
      await settle();
      expect((state().isSilent, state().isMuted), (false, true));
      expect(plugin.open, contains('mic'));
      expect(plugin.micLive, isFalse);
      expect(c.read(seatNoticeProvider)?.kind, SeatNoticeKind.opened);
      vc.toggleMute();
      await settle();
      expect(plugin.micLive, isTrue, reason: 'the person opens it');
      expect(c.read(seatNoticeProvider), isNull);
    });

    test('a setting that cannot be read changes nothing', () async {
      node.afk = 'a';
      await sit('a');
      node.afkError = StateError('locked');
      await vc.onServerAccessChanged('srv');
      await settle(200);
      expect(state().isSilent, isTrue);
      expect(plugin.open, isEmpty);
    });

    test('left while the microphone reopens, none stays open', () async {
      node.afk = 'a';
      await sit('a');
      final gate = plugin.hold('getUserMedia');
      await afkIs(null);
      await settle();
      expect(plugin.held, ['getUserMedia'], reason: 'precondition');
      await vc.leaveChannel();
      gate.complete();
      await settle();
      expect(plugin.open, isEmpty);
    });
  });
}

/// The node: seats follow the calls, the events that say so arrive later.
class _Node implements RustLibApi {
  late VoiceChannelNotifier vc;
  final log = <String>[];
  final signals = <({String to, String type, String payload})>[];
  String? afk;
  Object? afkError;

  void reset() {
    log.clear();
    signals.clear();
    afk = null;
    afkError = null;
  }

  List<Map<String, dynamic>> audioTo(String peer) => [
        for (final s in signals)
          if (s.to == peer && s.type == 'audio_state')
            jsonDecode(s.payload) as Map<String, dynamic>,
      ];

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me';

  @override
  Future<AfkVoiceFfi?> crateApiCrdtServerAfkVoice(
      {required String serverId}) async {
    final error = afkError, room = afk;
    if (error != null) throw error;
    return room == null ? null : AfkVoiceFfi(channelId: room, minutes: 5);
  }

  @override
  Future<void> crateApiNetworkVoiceChannelJoin(
      {required String serverId, required String channelId}) async {
    log.add('join $channelId');
    Timer.run(() => vc.onLocalJoined(serverId, channelId));
  }

  @override
  Future<void> crateApiNetworkVoiceChannelLeave(
      {required String serverId, required String channelId}) async {
    log.add('leave $channelId');
    Timer.run(vc.onLocalLeft);
  }

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      signals.add((to: peerId, type: signalType, payload: payload));

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}
