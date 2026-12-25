import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/test_app.dart';
import 'helpers/vc_pair.dart';

/// The saved camera choice reaching a live call and a live room, and what the
/// screens and the far side hear when the camera is opened again.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() {
    api
      ..rows.clear()
      ..signals.clear()
      ..failures = 0;
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    mockNativeMic();
  });
  tearDown(() => CameraLane.debugStaysOpen = null);

  Future<void> settle([int ms = 80]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  /// Until [done], then a beat for what follows it: a loaded machine takes
  /// far longer than any fixed wait.
  Future<void> until(bool Function() done) async {
    for (var i = 0; i < 250 && !done(); i++) {
      await settle(20);
    }
    await settle();
  }

  bool reopened() =>
      cameraLog.length > 1 && cameraLog.last.startsWith('got ') &&
      cameraSteps().last.contains('1920');

  group('the choice a capture gets', () {
    final ask = Provider((ref) => () => loadCameraMode(ref));

    ProviderContainer open() {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      return c;
    }

    test('is the saved one, both halves waited for', () async {
      api.rows
        ..['camera_resolution'] = '480'
        ..['camera_frame_rate'] = '60';
      expect(await open().read(ask)(),
          const CameraMode(CameraResolution.p480, CameraFrameRate.fps60));
    });

    test('a read that failed before the store opened does not stick', () async {
      api.rows['camera_resolution'] = '480';
      final c = open();
      api.failures = 99;
      expect(c.read(cameraModeProvider).resolution, cameraResolutionDefault);
      await settle();
      expect(c.read(cameraResolutionProvider).hasError, isTrue);
      expect((await c.read(ask)()).resolution, cameraResolutionDefault,
          reason: 'still closed: the default, never a throw');
      api.failures = 0;
      expect((await c.read(ask)()).resolution, CameraResolution.p480);
      expect(c.read(cameraModeProvider).resolution, CameraResolution.p480,
          reason: 'the settings page follows');
    });

    test('a read that fails under the capture is tried again', () async {
      api
        ..rows['camera_resolution'] = '480'
        ..failures = 1;
      expect((await open().read(ask)()).resolution, CameraResolution.p480);
    });
  });

  group('a voice room', () {
    late ProviderContainer c;
    late VoiceChannelNotifier vc;

    setUp(() async {
      api.rows['camera_resolution'] = '720';
      c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
      ]));
      vc = c.read(voiceChannelProvider.notifier);
      await vc.onLocalJoined('srv', 'vc');
    });
    tearDown(() async {
      await vc.leaveChannel();
      vc.onLocalLeft();
      await until(() => openCameras().isEmpty);
      c.dispose();
      expect(openCameras(), isEmpty);
    });

    RTCVideoRenderer? preview() =>
        vc.getCameraRenderer(c.read(identityProvider).peerId ?? '');

    test('opens the camera in the saved mode', () async {
      await vc.toggleCamera();
      expect(cameraSteps(), ['open 1280x720@30 user']);
    });

    test('a new choice opens it again, and the self-view follows', () async {
      await vc.toggleCamera();
      final screen = preview();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(c.read(voiceChannelProvider).isCameraOn, isTrue);
      expect(identical(preview(), screen), isTrue);
      expect(screen!.srcObject?.id, vc.service!.localVideoStream!.id);
    });

    test('a choice made while the self-view opens shows the camera opened last',
        () async {
      final gate = Completer<void>();
      beforeCamera = (asked) async {
        if (asked.contains('720')) await gate.future;
      };
      final toggling = vc.toggleCamera();
      await settle();
      final choosing = c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      gate.complete();
      await choosing;
      await toggling;
      await until(reopened);
      expect(preview()!.srcObject?.id, vc.service!.localVideoStream!.id);
      expect(openCameras(), hasLength(1));
    });

    test('a self-view slower than the change shows the camera opened last',
        () async {
      final gate = Completer<void>();
      beforeRenderer = () => gate.future;
      final toggling = vc.toggleCamera();
      await until(() => openCameras().isNotEmpty);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      gate.complete();
      await toggling;
      expect(preview()!.srcObject?.id, vc.service!.localVideoStream!.id);
    });

    test('a camera that never opens again turns the toggle off', () async {
      await vc.toggleCamera();
      beforeCamera = (_) async => throw StateError('gone');
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(() => !c.read(voiceChannelProvider).isCameraOn);
      expect(c.read(voiceChannelProvider).isCameraOn, isFalse);
      expect(preview(), isNull);
    });
  });

  group('a call', () {
    late ProviderContainer c;
    late CallNotifier call;
    late FakeJsepPc pc, far;
    late VoiceService farEnd;
    late FakeFrameCryptorFactory native;

    List<(String, Map<String, dynamic>)> heard(String type) =>
        [for (final s in api.signals) if (s.$1 == type) s];

    /// Delivers every offer the call sent since the last time, with the far
    /// end's answers.
    Future<void> answerAll() async {
      for (var i = 0; i < 40; i++) {
        final at = api.signals.indexWhere((s) => s.$1 == 'sdp_offer');
        if (at < 0) {
          await settle(20);
          if (!api.signals.any((s) => s.$1 == 'sdp_offer')) return;
          continue;
        }
        final offer = api.signals.removeAt(at).$2;
        final answer =
            await farEnd.handleRenegotiationOffer(offer['sdp'] as String);
        await call.handleCallSignal('peer', 'sdp_answer',
            jsonEncode({'call_id': 'c1', 'sdp': answer}));
      }
    }

    setUp(() async {
      api.rows['camera_resolution'] = '720';
      FakeJsepPc.modelReceivers = true;
      c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        callProvider.overrideWith(_Call.new),
      ]));
      call = c.read(callProvider.notifier);
      native = FakeFrameCryptorFactory();
      final s = call.debugVoiceService..debugCryptorFactory = native;
      pc = FakeJsepPc('me');
      far = FakeJsepPc('peer');
      final mic = await navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      await pc.addTrack(mic.getAudioTracks().first, mic);
      s.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: mic, peerId: 'peer');
      farEnd = VoiceService(localPeerId: 'peer', iceServers: const {})
        ..debugAdoptPeerConnection(far, callId: 'c1', peerId: 'me');
      final offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await far.setRemoteDescription(offer);
      final answer = await far.createAnswer();
      await far.setLocalDescription(answer);
      await pc.setRemoteDescription(answer);
      await s.setSframeKey('peer', Uint8List(32));
      call.debugStartLinkWatch();
    });
    tearDown(() async {
      await call.endCall();
      c.dispose();
      FakeJsepPc.modelReceivers = false;
      expect(openCameras(), isEmpty);
    });

    String? camera() => pc.live
        .where((t) => t.kind == 'video')
        .map((t) => t.sender.track?.id)
        .whereType<String>()
        .firstOrNull;

    test('opens the camera in the saved mode, on the start rung', () async {
      await call.toggleVideo();
      await answerAll();
      expect(cameraSteps(), ['open 1280x720@30 user']);
      expect(call.debugVoiceService.videoRung.maxBitrateBps, kCameraStartBps);
    });

    test('a new choice is offered to the far side', () async {
      await call.toggleVideo();
      await answerAll();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(heard('sdp_offer'), hasLength(1));
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue);
      expect(heard('video_state'), hasLength(1),
          reason: 'the camera never went off');
    });

    test('a smaller choice reaches the sender without an offer', () async {
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await call.toggleVideo();
      await answerAll();
      final scale = call.debugVoiceService.videoRung.scaleDownBy;
      expect(scale, 1080 / 480);
      call.debugVoiceService.applyVideoRung(
          call.debugVoiceService.cameraLadderNow.first);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p480);
      await settle();
      expect(heard('sdp_offer'), isEmpty);
      expect(cameraSteps(), hasLength(1));
      expect(call.debugVoiceService.videoRung.maxBitrateBps, 700000);
    });

    test('a camera opened again while an offer is out is offered after it',
        () async {
      // Only the answer may let it go here.
      final wait = CallNotifier.renegDueWait;
      addTearDown(() => CallNotifier.renegDueWait = wait);
      CallNotifier.renegDueWait = const Duration(minutes: 5);
      await call.toggleVideo();
      await answerAll();
      // A new microphone's offer waits for its answer. (While the camera's
      // own first offer does, the new sender takes the section it names.)
      await c.read(audioInputDeviceProvider.notifier).setDevice('mic-2');
      await until(() => heard('sdp_offer').isNotEmpty);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'a second one would cross the first one\'s answer');
      RTCRtpSender sender() => pc.live
          .firstWhere((t) => t.kind == 'video' && t.sender.track != null)
          .sender;
      final added = sender();
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue,
          reason: 'the new camera was never announced');
      expect(identical(sender(), added), isTrue,
          reason: 'only the heal for a lost section brought it over');
    });

    test('a camera turned on while an offer is out is offered after it',
        () async {
      final wait = CallNotifier.renegDueWait;
      addTearDown(() => CallNotifier.renegDueWait = wait);
      CallNotifier.renegDueWait = const Duration(minutes: 5);
      await c.read(audioInputDeviceProvider.notifier).setDevice('mic-2');
      await until(() => heard('sdp_offer').isNotEmpty);
      await call.toggleVideo();
      await settle();
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'the camera\'s offer crossed the microphone\'s');
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue);
    });

    test('a camera that loses its seal is off on both ends',
        () async {
      await call.toggleVideo();
      await answerAll();
      native.failSender = (s) => s.track?.kind == 'video';
      final s = call.debugVoiceService;
      await s.frameCryptor!.disableSender('peer', kind: 'video');
      await s.setSframeKey('peer', Uint8List(32));
      await until(() => !c.read(callProvider).isVideoEnabled);
      expect(c.read(callProvider).isVideoEnabled, isFalse);
      expect(heard('video_state').last.$2['enabled'], isFalse);
      expect(camera(), isNull);
    });

    test('an answer that never comes holds the offer back only so long',
        () async {
      await call.toggleVideo();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      await pc.setLocalDescription(RTCSessionDescription(null, 'rollback'));
      await settle(2200);
      expect(heard('sdp_offer'), hasLength(2));
    });

    test('a camera that never opens again is off on both ends', () async {
      await call.toggleVideo();
      await answerAll();
      beforeCamera = (_) async => throw StateError('gone');
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(() => !c.read(callProvider).isVideoEnabled);
      expect(c.read(callProvider).isVideoEnabled, isFalse);
      expect(heard('video_state').last.$2['enabled'], isFalse);
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'the far side still waits for a picture');
    });
  });
}

class _Call extends CallNotifier {
  @override
  CallState build() => const CallState(
      status: CallStatus.active,
      peerId: 'peer',
      callId: 'c1',
      direction: CallDirection.outgoing);

  @override
  VoiceService createVoiceService() =>
      VoiceService(localPeerId: 'me', iceServers: const {});
}

class _Api implements RustLibApi {
  final rows = <String, String>{};
  final signals = <(String, Map<String, dynamic>)>[];

  /// How many reads of the camera settings still fail.
  int failures = 0;

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me';

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (key.startsWith('camera_') && failures > 0) {
      failures--;
      throw 'Message store is not open';
    }
    return rows[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      rows[key] = value;

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkCallSendSignal')) {
      final payload = '${invocation.namedArguments[#payload]}';
      signals.add((
        '${invocation.namedArguments[#signalType]}',
        payload.startsWith('{')
            ? jsonDecode(payload) as Map<String, dynamic>
            : {'raw': payload}
      ));
    }
    return name.contains('crateApi')
        ? Future<Null>.value()
        : super.noSuchMethod(invocation);
  }
}
