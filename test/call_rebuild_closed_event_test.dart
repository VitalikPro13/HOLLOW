import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/overlay_mic.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_mic.dart';

class _Api implements RustLibApi {
  @override
  Future<void> crateApiNetworkLogFromDart({required String message}) async {}

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

/// A rebuild closes the connection it replaces, and the engine reports that
/// one `closed`: the call's owner reads `closed` as the far side being gone,
/// so passing it on ended every rebuilt call (seen on the m150 desktop build).
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: _Api()));

  test('only the live connection speaks for the call', () async {
    const webrtc = MethodChannel('FlutterWebRTC.Method');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    final sinks = <String, MockStreamHandlerEventSink>{};
    var made = 0;
    debugOverlayMic = overlayMicOn(FakeMic([]));
    for (final id in ['pc0', 'pc1']) {
      messenger.setMockStreamHandler(
          EventChannel('FlutterWebRTC/peerConnectionEvent$id'),
          MockStreamHandler.inline(onListen: (_, s) => sinks[id] = s));
    }
    void state(String pc, String to) => sinks[pc]!
        .success({'event': 'peerConnectionState', 'state': to});
    messenger.setMockMethodCallHandler(webrtc, (call) async {
      switch (call.method) {
        case 'getUserMedia':
          return {
            'streamId': 'mic',
            'audioTracks': [
              {'id': 'mic', 'label': 'mic', 'kind': 'audio', 'enabled': true},
            ],
            'videoTracks': [],
          };
        case 'createPeerConnection':
          return {'peerConnectionId': 'pc${made++}'};
        case 'addTrack':
          return {
            'senderId': 's',
            'track': {'id': 'mic', 'label': 'mic', 'kind': 'audio', 'enabled': true},
            'rtpParameters': {
              'transactionId': '',
              'rtcp': {'cname': '', 'reducedSize': false},
              'headerExtensions': [],
              'encodings': [],
              'codecs': [],
            },
            'ownsTrack': false,
          };
        case 'createOffer':
          return {
            'sdp': 'v=0\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=mid:0\r\n',
            'type': 'offer',
          };
        case 'peerConnectionClose':
          state('${(call.arguments as Map)['peerConnectionId']}', 'closed');
          await pumpEventQueue();
      }
      return null;
    });
    addTearDown(() => messenger.setMockMethodCallHandler(webrtc, null));

    final seen = <RTCPeerConnectionState>[];
    final svc = VoiceService(localPeerId: 'me', iceServers: const {})
      ..onTransportState = seen.add;
    await svc.createOffer('peer', 'call');
    state('pc0', 'connected');
    await pumpEventQueue();
    await svc.createOffer('peer', 'call');
    await pumpEventQueue();
    expect(seen, [RTCPeerConnectionState.RTCPeerConnectionStateConnected],
        reason: 'the rebuild\'s own close was reported as the call\'s');
    state('pc1', 'connected');
    state('pc1', 'closed');
    await pumpEventQueue();
    expect(seen.last, RTCPeerConnectionState.RTCPeerConnectionStateClosed);
    await svc.endCall();
  });
}
