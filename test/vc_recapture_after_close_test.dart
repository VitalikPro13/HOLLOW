
import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';
import 'helpers/vc_pair.dart' show kRunningVoiceChain;

/// A mic re-capture (a noise suppression flip, a device switch) whose room is
/// left while the new mic opens must let that mic go: nothing else would ever
/// stop it, and on Android a live mic track keeps call mode and the call
/// service up after the leave.

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _FakeSender implements RTCRtpSender {
  _FakeSender(this.track);

  @override
  final MediaStreamTrack? track;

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

  test('a re-capture whose session closes during getUserMedia releases the new mic',
      () async {
    var captures = 0;
    final hold = Completer<void>();
    final calls = <String>[];
    debugOverlayMic = overlayMicOn(FakeMic([]));
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(webrtc, (call) async {
      calls.add('${call.method} ${call.arguments}');
      switch (call.method) {
        case 'getUserMedia':
          final n = captures++;
          if (n == 1) await hold.future; // the swap's capture is slow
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
          // The plugin always reports its chain; this one runs.
          return {'levelDb': -100.0, 'voice': kRunningVoiceChain};
        case 'setVoiceChain':
          return true;
      }
      return null;
    });
    final svc = VoiceChannelService(
      localPeerId: 'me',
      iceServers: const {},
      aloneMeter: AloneMeterKeeper<MediaStream, Object>(
        start: (_) async => Object(),
        stop: (_) async {},
      ),
    );
    await svc.startAudio('srv', 'vc');
    svc.debugAdoptPeer('peer', _FakePc());

    final swap = svc.updateNoiseSuppression(false);
    while (captures < 2) {
      await Future<void>.delayed(const Duration(milliseconds: 1));
    }
    await svc.closeAll(); // the user leaves while the new mic opens
    hold.complete();
    await swap;

    final mic1Disposed = calls.any((c) =>
        (c.startsWith('trackDispose') || c.startsWith('streamDispose') ||
            c.startsWith('mediaStreamTrackStop')) &&
        c.contains('mic-1'));
    expect(mic1Disposed, isTrue,
        reason: 'the mic opened for a swap after the session closed must be released');
  });
}
