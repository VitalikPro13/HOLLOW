import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart' show MediaStream, RTCVideoRenderer;
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_jsep.dart';
import 'helpers/fake_mic.dart';
import 'helpers/room_plugin.dart';
import 'helpers/test_app.dart';

/// A microphone, camera, connection or renderer that lands after its voice
/// room or meeting was left is freed: nothing else knows of it, so it would
/// stay open until the app quits.
///
/// The real service over a fake plugin that counts what stays open.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final plugin = RoomPlugin();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
    plugin.install();
  });
  setUp(() {
    plugin.reset();
    api.signals.clear();
    debugOverlayMic = overlayMicOn(FakeMic([]));
  });

  Future<void> settle([int ms = 60]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  VoiceChannelService service([String me = 'a']) => VoiceChannelService(
        localPeerId: me,
        iceServers: const {},
        aloneMeter: AloneMeterKeeper<MediaStream, Object>(
          start: (_) async => Object(),
          stop: (_) async {},
        ),
      );

  group('a room left while its microphone opens', () {
    late VoiceChannelNotifier vc;
    setUp(() {
      final c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
      ]));
      addTearDown(c.dispose);
      vc = c.read(voiceChannelProvider.notifier);
    });

    Future<void> leave() async {
      await vc.leaveChannel();
      vc.onLocalLeft();
      await settle();
    }

    for (final (what, sid, room) in [
      ('room', 'srv', 'vc'),
      ('meeting', 'conf:x', 'main'),
    ]) {
      test('one $what opens and frees its microphone', () async {
        await vc.onLocalJoined(sid, room);
        expect(plugin.open, contains('mic'), reason: 'control');
        await leave();
        expect(plugin.open, isEmpty);
      });

      test('a $what left at the prompt leaves no microphone open', () async {
        final prompt = plugin.hold('getUserMedia');
        final joining = vc.onLocalJoined(sid, room);
        await settle();
        expect(plugin.held, ['getUserMedia']);
        await leave();
        prompt.complete();
        await joining;
        await settle();
        expect(plugin.open, isEmpty);
      });

      test('a $what left at the prompt for another keeps only the new one',
          () async {
        final prompt = plugin.hold('getUserMedia');
        final joining = vc.onLocalJoined(sid, room);
        await settle();
        await leave();
        await vc.onLocalJoined('srv', 'next');
        prompt.complete();
        await joining;
        await settle();
        expect(plugin.open.where((o) => o == 'mic'), hasLength(1));
        await leave();
        expect(plugin.open, isEmpty);
      });
    }
  });

  test('a self-view still opening as the room is left is freed', () async {
    final c = ProviderContainer(
        overrides: hollowTestOverrides(extra: [
      voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
    ]));
    addTearDown(c.dispose);
    final vc = c.read(voiceChannelProvider.notifier);
    await vc.onLocalJoined('srv', 'vc');
    final gate = plugin.hold('createVideoRenderer');
    final toggling = vc.toggleCamera();
    await settle();
    expect(plugin.held, ['createVideoRenderer']);
    await vc.leaveChannel();
    vc.onLocalLeft();
    await settle();
    gate.complete();
    await toggling;
    await settle();
    expect(plugin.open, isEmpty);
    expect(c.read(voiceChannelProvider).isCameraOn, isFalse);
  });

  group('the service', () {
    for (final step in [
      'frameCryptorFactoryCreateKeyProvider',
      'setVoiceChain',
      'getUserMedia',
      'setInputGate',
      'selectAudioOutput',
    ]) {
      test('closed during $step keeps nothing and polls nothing', () async {
        final overlay = overlayMicOn(FakeMic([]));
        debugOverlayMic = overlay;
        final s = service()..preferredAudioOutputDeviceId = 'out';
        final gate = plugin.hold(step);
        final starting = s.startAudio('srv', 'vc');
        await settle();
        expect(plugin.held, [step], reason: 'the step was reached');
        await s.closeAll();
        overlay.release(OverlayMicHold.voiceChannel); // as the teardown does
        plugin.seen.clear();
        gate.complete();
        await starting;
        expect(overlay.holds, isEmpty,
            reason: 'nothing would give the overlay its mic back');
        expect(plugin.open, isEmpty);
        expect(plugin.seen, isNot(contains('getUserMedia')),
            reason: 'no microphone opens for a room that is gone');
        plugin.seen.clear();
        await settle(400);
        expect(plugin.seen, isNot(contains('getCaptureLevel')),
            reason: 'the level poll never starts');
      });
    }

    test('closed while the overlay lets go of the mic opens none', () async {
      final overlay =
          overlayMicOn(FakeMic([], closeDelay: const Duration(milliseconds: 150)));
      debugOverlayMic = overlay;
      await overlay.turnOn();
      final s = service();
      final starting = s.startAudio('srv', 'vc');
      await settle();
      expect(overlay.holds, {OverlayMicHold.voiceChannel}, reason: 'control');
      await s.closeAll();
      await starting;
      expect(plugin.seen, isNot(contains('getUserMedia')));
      await overlay.turnOff();
    });

    test('a mic refused after the close touches nothing', () async {
      final s = service();
      final gate = plugin.hold('getUserMedia');
      final starting = s.startAudio('srv', 'vc');
      await settle();
      await s.closeAll();
      plugin.seen.clear();
      gate.completeError(PlatformException(code: 'denied'));
      await starting;
      await settle(400);
      expect(plugin.open, isEmpty);
      expect(plugin.seen, isNot(contains('getCaptureLevel')));
    });

    test('a device switch left halfway frees both microphones', () async {
      final s = service();
      await s.startAudio('srv', 'vc');
      final gate = plugin.hold('getUserMedia');
      final switching = s.setAudioInputDevice('other');
      await settle();
      expect(plugin.held, ['getUserMedia']);
      await s.closeAll();
      gate.complete();
      await switching;
      expect(plugin.open, isEmpty);
    });

    test('a camera still opening as the room is left is closed', () async {
      final s = service();
      await s.startAudio('srv', 'vc');
      final gate = plugin.hold('getUserMedia video');
      final starting = s.startCamera();
      await settle();
      expect(plugin.held, ['getUserMedia video']);
      await s.closeAll();
      gate.complete();
      expect(await starting, isNull);
      expect(plugin.open, isEmpty);
      expect(s.isCameraOn, isFalse);
    });

    test('a camera asked for behind another never opens after the close',
        () async {
      final s = service();
      await s.startAudio('srv', 'vc');
      final gate = plugin.hold('getUserMedia video');
      final one = s.startCamera(), two = s.startCamera();
      await settle();
      await s.closeAll();
      plugin.seen.clear();
      gate.complete();
      expect(await one, isNull);
      expect(await two, isNull);
      expect(plugin.seen, isNot(contains('getUserMedia video')));
      expect(plugin.open, isEmpty);
    });

    test('a camera still being switched as the room is left is closed',
        () async {
      final s = service();
      await s.startAudio('srv', 'vc');
      expect(await s.startCamera(), isNotNull);
      final gate = plugin.hold('getUserMedia video');
      final switching = s.setCameraDevice('other');
      await settle();
      expect(plugin.held, ['getUserMedia video']);
      await s.closeAll();
      gate.complete();
      expect(await switching, isNull);
      expect(plugin.open, isEmpty);
    }, skip: Platform.isLinux ? 'Linux never switches a live camera' : null);

    test('a connection still being made as the room is left is closed',
        () async {
      final s = service();
      await s.startAudio('srv', 'vc');
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      expect(plugin.held, ['createPeerConnection']);
      await s.closeAll();
      gate.complete();
      await dialing;
      expect(plugin.open, isEmpty);
      expect(api.signals, isEmpty);
    });

    test('an offer answered after the room was left sends nothing', () async {
      final s = service('z');
      await s.startAudio('srv', 'vc');
      final gate = plugin.hold('createPeerConnection');
      final answering =
          s.handleSignal('b', 'sdp_offer', '{"sdp":"v=0\\r\\n"}', 'srv', 'vc');
      await settle();
      expect(plugin.held, ['createPeerConnection']);
      await s.closeAll();
      gate.complete();
      await answering;
      expect(plugin.open, isEmpty);
      expect(api.signals, isEmpty);
    });

    for (final (what, viaTrack) in [
      ('announced', true),
      ('found by the safety net', false),
    ]) {
      test('a picture ($what) still opening as the room is left is freed',
          () async {
        FakeJsepPc.modelReceivers = true;
        addTearDown(() => FakeJsepPc.modelReceivers = false);
        final s = service('z');
        await s.startAudio('srv', 'vc');
        final shown = <RTCVideoRenderer?>[];
        s.onRemoteVideoChanged = (_, r) => shown.add(r);
        final me = FakeJsepPc('me'), far = FakeJsepPc('far');
        s.pcFactory = (_) async => me;
        await s.handleSignal('b', 'sdp_offer',
            '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
        if (!viaTrack) me.onTrack = null;
        final gate = plugin.hold('createVideoRenderer');
        await far.addTrack(FakeJsepTrack('cam', kind: 'video'));
        final offered = s.handleSignal('b', 'reneg_offer',
            '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
        await settle(200);
        expect(plugin.held, ['createVideoRenderer']);
        await s.closeAll();
        shown.clear();
        gate.complete();
        await offered;
        await settle(200);
        expect(plugin.open, isEmpty);
        expect(shown, isEmpty);
      });

      test('a picture ($what) whose room is left at once is never shown',
          () async {
        FakeJsepPc.modelReceivers = true;
        addTearDown(() => FakeJsepPc.modelReceivers = false);
        final s = service('z');
        await s.startAudio('srv', 'vc');
        final shown = <RTCVideoRenderer?>[];
        s.onRemoteVideoChanged = (_, r) => shown.add(r);
        final me = FakeJsepPc('me'), far = FakeJsepPc('far');
        s.pcFactory = (_) async => me;
        await s.handleSignal('b', 'sdp_offer',
            '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
        if (!viaTrack) me.onTrack = null;
        final gate = plugin.hold('createVideoRenderer');
        await far.addTrack(FakeJsepTrack('cam', kind: 'video'));
        final offered = s.handleSignal('b', 'reneg_offer',
            '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
        await settle(200);
        gate.complete();
        await settle(20); // the renderer waits a beat for its first frame
        await s.closeAll();
        await offered;
        await settle(200);
        expect(plugin.open, isEmpty);
        expect(shown.lastOrNull, isNull,
            reason: 'a disposed renderer reached the screen');
      });
    }
  });

  test('a picture the track event brought first keeps its place', () async {
    FakeJsepPc.modelReceivers = true;
    addTearDown(() => FakeJsepPc.modelReceivers = false);
    final s = service('z');
    await s.startAudio('srv', 'vc');
    final me = FakeJsepPc('me'), far = FakeJsepPc('far');
    s.pcFactory = (_) async => me;
    await s.handleSignal('b', 'sdp_offer',
        '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
    final track = plugin.hold('createVideoRenderer');
    final net = plugin.hold('createVideoRenderer 2');
    await far.addTrack(FakeJsepTrack('cam', kind: 'video'));
    final offered = s.handleSignal('b', 'reneg_offer',
        '{"sdp":${_quoted((await far.createOffer()).sdp!)}}', 'srv', 'vc');
    await settle(200);
    expect(plugin.held, hasLength(2),
        reason: 'the safety net saw no picture yet');
    track.complete();
    await settle();
    net.complete();
    await offered;
    await settle(200);
    expect(plugin.open.where((o) => o == 'renderer'), hasLength(1));
    await s.closeAll();
    expect(plugin.open, isEmpty);
  });

  test('a late picture of a replaced leg leaves the new one shown', () async {
    FakeJsepPc.modelReceivers = true;
    addTearDown(() => FakeJsepPc.modelReceivers = false);
    final s = service('z');
    await s.startAudio('srv', 'vc');
    final shown = <RTCVideoRenderer?>[];
    s.onRemoteVideoChanged = (_, r) => shown.add(r);
    final legs = [FakeJsepPc('me'), FakeJsepPc('me2')];
    s.pcFactory = (_) async => legs.removeAt(0);
    Future<void> say(FakeJsepPc from, String type) async => s.handleSignal('b',
        type, '{"sdp":${_quoted((await from.createOffer()).sdp!)}}', 'srv', 'vc');
    final far = FakeJsepPc('far'), far2 = FakeJsepPc('far2');
    await say(far, 'sdp_offer');
    final gate = plugin.hold('createVideoRenderer');
    await far.addTrack(FakeJsepTrack('cam', kind: 'video'));
    final old = say(far, 'reneg_offer');
    await settle(200);
    expect(plugin.held, ['createVideoRenderer'], reason: 'control');
    await far2.addTrack(FakeJsepTrack('cam2', kind: 'video'));
    await say(far2, 'sdp_offer');
    await settle(300);
    final live = shown.lastOrNull;
    expect(live, isNotNull, reason: 'control');
    gate.complete();
    await old;
    await settle(300);
    expect(shown.last, same(live));
    expect(live!.srcObject, isNotNull, reason: 'it was taken down');
    expect(plugin.open.where((o) => o == 'renderer'), hasLength(1));
    await s.closeAll();
    expect(plugin.open, isEmpty);
  });

  test('a leg that closed while a key is set is not sealed', () async {
    final s = service('z');
    await s.startAudio('srv', 'vc');
    addTearDown(s.closeAll);
    for (final p in ['b', 'c']) {
      await s.handleSignal(p, 'sdp_offer', '{"sdp":"v=0\\r\\n"}', 'srv', 'vc');
    }
    final gate = plugin.hold('getTransceivers');
    final keying = s.setSframeKey(1, Uint8List(32));
    await settle();
    expect(plugin.held, ['getTransceivers'], reason: 'control');
    await s.closePeer('c');
    plugin.seen.clear();
    gate.complete();
    await keying;
    expect(plugin.seen, isNot(contains('getTransceivers')));
  });

  group('someone who leaves while we dial them', () {
    late VoiceChannelService s;
    late Set<String> inRoom;
    setUp(() async {
      s = service();
      inRoom = {'b'};
      s.isChannelParticipant = inRoom.contains;
      await s.startAudio('srv', 'vc');
      addTearDown(s.closeAll);
    });

    test('is dialled again when they come back', () async {
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      inRoom.clear();
      await s.onPeerLeftMyChannel('b');
      gate.complete();
      await dialing;
      expect(plugin.open, isNot(contains('pc')),
          reason: 'a connection to someone who left');
      expect(api.signals, isEmpty);

      inRoom.add('b');
      await s.onPeerJoinedMyChannel('b');
      expect(api.signals, ['sdp_offer']);
      expect(plugin.open.where((o) => o == 'pc'), hasLength(1));
    });

    test('and is back before that dial ends is dialled once more', () async {
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      await s.onPeerLeftMyChannel('b');
      await s.onPeerJoinedMyChannel('b');
      gate.complete();
      await dialing;
      expect(api.signals, ['sdp_offer']);
      expect(plugin.open.where((o) => o == 'pc'), hasLength(1));
    });

    test('and is back as their closed leg fails its offer is dialled too',
        () async {
      final gate = plugin.hold('createOffer');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      expect(plugin.held, ['createOffer']);
      await s.onPeerLeftMyChannel('b');
      await s.onPeerJoinedMyChannel('b');
      gate.completeError(PlatformException(code: 'closed'));
      await dialing;
      expect(api.signals, ['sdp_offer']);
      expect(plugin.open.where((o) => o == 'pc'), hasLength(1));
    });

    test('a dial that fails on its own still says so', () async {
      final gate = plugin.hold('createOffer');
      final dialing = s.onPeerJoinedMyChannel('b');
      final failed = expectLater(dialing, throwsA(anything));
      await settle();
      gate.completeError(PlatformException(code: 'broken'));
      await failed;
      expect(plugin.open, isNot(contains('pc')));
    });

    test('and is back while we rebuild their leg is dialled too', () async {
      await s.onPeerJoinedMyChannel('b');
      expect(api.signals, ['sdp_offer'], reason: 'control');
      final gate = plugin.hold('createPeerConnection');
      final redial = s.handleSignal('b', 'leg_restart', '{}', 'srv', 'vc');
      await settle();
      expect(plugin.held, ['createPeerConnection'], reason: 'control');
      await s.onPeerLeftMyChannel('b');
      await s.onPeerJoinedMyChannel('b');
      gate.complete();
      await redial;
      expect(api.signals, ['sdp_offer', 'sdp_offer']);
      expect(plugin.open.where((o) => o == 'pc'), hasLength(1));
    });

    test('is not dialled again as the room closes', () async {
      await s.onPeerJoinedMyChannel('c');
      await s.onPeerLeftMyChannel('b');
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      final slow = plugin.hold('peerConnectionDispose');
      final closing = s.closeAll();
      await settle();
      expect(plugin.held, ['createPeerConnection', 'peerConnectionDispose'],
          reason: 'control');
      plugin.seen.clear();
      gate.complete();
      await settle();
      slow.complete();
      await closing;
      await dialing;
      expect(plugin.seen, isNot(contains('createPeerConnection')));
      expect(plugin.open, isEmpty);
    });

    test('a dial that fails with its room tells nobody', () async {
      final gate = plugin.hold('createOffer');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      await s.closeAll();
      gate.completeError(PlatformException(code: 'closed'));
      await dialing;
      expect(plugin.open, isEmpty);
    });

    test('a dial of the last room ends none of the next', () async {
      final old = plugin.hold('createPeerConnection');
      final before = s.onPeerJoinedMyChannel('b');
      await settle();
      await s.closeAll();
      await s.startAudio('srv', 'next');
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      old.complete();
      await before;
      await s.onPeerJoinedMyChannel('b'); // the announcement comes twice
      gate.complete();
      await dialing;
      expect(api.signals, ['sdp_offer']);
      expect(plugin.open.where((o) => o == 'pc'), hasLength(1));
    });

    test('someone who left for good is not dialled again', () async {
      final gate = plugin.hold('createPeerConnection');
      final dialing = s.onPeerJoinedMyChannel('b');
      await settle();
      inRoom.clear();
      await s.onPeerLeftMyChannel('b');
      plugin.seen.clear();
      gate.complete();
      await dialing;
      expect(plugin.seen, isNot(contains('createPeerConnection')));
    });
  });
}

String _quoted(String sdp) =>
    '"${sdp.replaceAll('\\', r'\\').replaceAll('"', r'\"').replaceAll('\r', r'\r').replaceAll('\n', r'\n')}"';

class _Api implements RustLibApi {
  final signals = <String>[];

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'a';

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) async =>
      signals.add(signalType);

  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<Null>.value()
          : super.noSuchMethod(invocation);
}
