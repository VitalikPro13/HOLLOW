/// The remote-camera safety nets (1:1 call and voice room) adopt only a
/// video section the peer sends on: an idle section's receive track is
/// unknown to desktop native ("MediaStreamAddTrack() track is null") and is
/// no camera.
library;

import 'dart:io';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/video_receiver_in_use.dart';

void main() {
  test('a section only we send on, or one the peer stopped, is no remote '
      'camera', () async {
    final pc = _Pc([
      _T('video', TransceiverDirection.SendOnly),
      _T('video', TransceiverDirection.Inactive),
      _T('video', null),
      _T('audio', TransceiverDirection.SendRecv),
    ]);
    expect(await videoReceiverInUse(pc), isNull);
  });

  test('the newest video section the peer sends on is the camera', () async {
    final first = _T('video', TransceiverDirection.RecvOnly);
    final idle = _T('video', TransceiverDirection.SendOnly);
    final newest = _T('video', TransceiverDirection.SendRecv);
    final pc = _Pc([first, idle, newest, _T('audio', TransceiverDirection.SendRecv)]);
    expect(await videoReceiverInUse(pc), same(newest.receiver));
    expect(await videoReceiverInUse(_Pc([first, idle])), same(first.receiver));
  });

  test('both safety nets pick through it, never every listed receiver', () {
    String body(String path, String signature) {
      final src = File(path).readAsStringSync().replaceAll('\r\n', '\n');
      final start = src.indexOf(signature);
      expect(start, greaterThanOrEqualTo(0), reason: '$signature in $path');
      final end = src.indexOf('\n  }\n', start);
      return src.substring(start, end);
    }

    for (final (path, signature) in [
      (
        'lib/src/core/services/voice_service.dart',
        'Future<void> _checkRemoteVideoTrack() async',
      ),
      (
        'lib/src/core/services/voice_channel_service.dart',
        'Future<void> _checkRemoteVideoTrack(String peerId',
      ),
    ]) {
      final net = body(path, signature);
      expect(net, contains('videoReceiverInUse(pc)'), reason: path);
      expect(net, isNot(contains('await pc.getReceivers()')), reason: path);
    }
  });
}

class _Pc extends Fake implements RTCPeerConnection {
  _Pc(this.list);
  final List<RTCRtpTransceiver> list;
  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async => list;
}

class _T extends Fake implements RTCRtpTransceiver {
  _T(String kind, this.dir) : receiver = _R(_Track(kind));
  final TransceiverDirection? dir;
  @override
  final RTCRtpReceiver receiver;
  @override
  Future<TransceiverDirection?> getCurrentDirection() async => dir;
}

class _R extends Fake implements RTCRtpReceiver {
  _R(this.track);
  @override
  final MediaStreamTrack? track;
}

class _Track extends Fake implements MediaStreamTrack {
  _Track(this.kind);
  @override
  final String kind;
}
