
import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';

import 'helpers/fake_mic.dart';

/// Turning noise suppression off and on quickly re-captures the mic twice.
/// Each re-capture swaps every leg's audio sender; run interleaved, both swaps
/// found the old sender, so the leg kept TWO live mic senders and the peer
/// heard us twice (#176, "two audio streams overlap").

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

var _senderIds = 0;

class _FakeSender implements RTCRtpSender {
  _FakeSender(this.track) : senderId = 'sender-${_senderIds++}';

  @override
  final MediaStreamTrack? track;

  @override
  final String senderId;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

class _FakeTrack implements MediaStreamTrack {
  _FakeTrack(this.id);

  @override
  final String id;

  @override
  String? get kind => 'audio';

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

/// A leg whose sender list answers a beat late, as the native hop does.
class _FakePc implements RTCPeerConnection {
  _FakePc() {
    live.add(_FakeSender(_FakeTrack('mic-0')));
  }

  final live = <_FakeSender>[];

  Future<void> _hop() => Future<void>.delayed(const Duration(milliseconds: 5));

  @override
  RTCSignalingState? get signalingState =>
      RTCSignalingState.RTCSignalingStateHaveLocalOffer;

  @override
  RTCPeerConnectionState? get connectionState =>
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    await _hop();
    return List.of(live);
  }

  @override
  Future<bool> removeTrack(RTCRtpSender sender) async {
    await _hop();
    return live.remove(sender);
  }

  @override
  Future<RTCRtpSender> addTrack(MediaStreamTrack track,
      [MediaStream? stream]) async {
    await _hop();
    final s = _FakeSender(track);
    live.add(s);
    return s;
  }

  @override
  Future<void> close() async {}

  @override
  Future<void> dispose() async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));

  const webrtc = MethodChannel('FlutterWebRTC.Method');
  late VoiceChannelService svc;
  var captures = 0;

  setUp(() {
    captures = 0;
    debugOverlayMic = overlayMicOn(FakeMic([]));
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      switch (call.method) {
        case 'getUserMedia':
          final n = captures++;
          return {
            'streamId': 'mic-$n',
            'audioTracks': [
              {'id': 'mic-$n', 'label': 'mic', 'kind': 'audio', 'enabled': true},
            ],
            'videoTracks': [],
          };
        case 'frameCryptorFactoryCreateKeyProvider':
          return {'keyProviderId': 'kp'};
        case 'getCaptureLevel':
          return {'levelDb': -100.0};
        case 'setVoiceChain':
          return true;
      }
      return null;
    });
    svc = VoiceChannelService(
      localPeerId: 'me',
      iceServers: const {},
      aloneMeter: AloneMeterKeeper<MediaStream, Object>(
        start: (_) async => Object(),
        stop: (_) async {},
      ),
    )..debugCryptorFactory = FakeFrameCryptorFactory();
  });

  tearDown(() {
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, null);
  });

  test('a quick off then on leaves each leg exactly one mic sender', () async {
    await svc.startAudio('srv', 'vc');
    final pc = _FakePc();
    svc.debugAdoptPeer('peer', pc);

    await Future.wait([
      svc.updateNoiseSuppression(false),
      svc.updateNoiseSuppression(true),
    ]);

    expect(pc.live.length, 1,
        reason: 'two live mic senders = the peer hears us twice');
    expect(pc.live.single.track!.id, 'mic-${captures - 1}',
        reason: 'the sender left carries the newest capture');
  });
}
