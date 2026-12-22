/// The call delay meter's wiring into both voice lanes: the chain figure rides
/// the speaking poll's own `getCaptureLevel` read (no second poll), and a
/// voice-room leg that closes retracts its delay.
library;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/call_delay.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakePc implements RTCPeerConnection {
  @override
  RTCPeerConnectionState? get connectionState =>
      RTCPeerConnectionState.RTCPeerConnectionStateConnected;

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async =>
      const [];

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
  var captureReads = 0;

  setUp(() {
    captureReads = 0;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      if (call.method == 'getCaptureLevel') {
        captureReads++;
        return {
          'levelDb': -30.0 - captureReads,
          'voice': {'engine': 'dpdfnet', 'delayMs': 40.0},
        };
      }
      return null;
    });
  });

  tearDown(() {
    CaptureChainDelay.ms.value = null;
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, null);
  });

  test("a DM call's speaking poll carries the chain delay, one read a beat",
      () async {
    final svc = VoiceService(localPeerId: 'me', iceServers: const {});
    svc.debugAdoptPeerConnection(_FakePc());
    await svc.debugPollVad();
    expect(CaptureChainDelay.ms.value, 40);
    expect(captureReads, 1, reason: 'the meter rides the existing read');
  });

  group('a voice room', () {
    late VoiceChannelService svc;

    setUp(() {
      svc = VoiceChannelService(
        localPeerId: 'me',
        iceServers: const {},
        aloneMeter: AloneMeterKeeper<MediaStream, Object>(
          start: (_) async => Object(),
          stop: (_) async {},
        ),
      );
    });

    test("the speaking poll carries the chain delay, one read a beat",
        () async {
      svc.debugAdoptPeer('b', _FakePc());
      await svc.debugPollAudioLevels();
      expect(CaptureChainDelay.ms.value, 40);
      expect(captureReads, 1);
    });

    test('a leg that closes retracts its delay', () async {
      final seen = <(String, NetworkDelay?)>[];
      svc.onLinkDelay = (peer, delay) => seen.add((peer, delay));
      svc.debugAdoptPeer('b', _FakePc());
      await svc.closePeer('b');
      expect(seen, contains(('b', null)));
    });
  });
}
