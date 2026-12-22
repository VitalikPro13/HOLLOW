/// The real `ScreenShareService` leg moves (#172) and its share audio
/// (R-ME-02): a source change swaps the live track on the SAME sender and
/// re-applies the viewer's cap for the new capture size; a connected sender
/// that refuses that cap asks the caller to offer the leg again. A stop or
/// close while the leg's share audio is starting leaves nothing running.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/screen_audio_capturer.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

void main() {
  // Windows and Linux push the content hint through the plugin's channel.
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC.Method'), (_) async => null);
  });

  group('replaceCaptureStream', () {
    ({ScreenShareService leg, _Sender video, _Sender audio}) built(
        {bool accepts = true, bool connected = false}) {
      final video = _Sender(_Track('screen-1', 'video', 1280, 720), accepts);
      final audio = _Sender(_Track('mic', 'audio', 0, 0), accepts);
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptOutgoingPc(_Pc([video, audio]),
            maxWidth: 1920, maxHeight: 1080, fps: 30, connected: connected);
      return (leg: leg, video: video, audio: audio);
    }

    test('the same sender carries the new track, scaled to the cap',
        () async {
      final r = built();
      final next = _Capture([_Track('window-7', 'video', 3840, 2160)]);

      expect(await r.leg.replaceCaptureStream(next), isTrue);
      expect(r.video.replaced, ['window-7'],
          reason: 'the viewer would keep the old, stopped track');
      expect(r.audio.replaced, isEmpty,
          reason: 'a capture with no audio leaves the audio sender alone');
      expect(r.video.setParams, 1, reason: 'the cap is applied again');
      expect(r.video.parameters.encodings!.single.scaleResolutionDownBy, 2.0,
          reason: '3840x2160 under a 1920x1080 cap');
    });

    test('a phone held sideways sends its long side at the cap', () async {
      ScreenShareService.debugCaptureRotates = true;
      addTearDown(() => ScreenShareService.debugCaptureRotates = null);
      final video = _Sender(_Track('screen-1', 'video', 1080, 2400), true);
      final leg = ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAdoptOutgoingPc(_Pc([video]),
            maxWidth: 1080, maxHeight: 1920, fps: 30);
      final turned = _Capture([_Track('screen-2', 'video', 2400, 1080)]);
      expect(await leg.replaceCaptureStream(turned), isTrue);
      expect(video.parameters.encodings!.single.scaleResolutionDownBy, 1.25,
          reason: '2400x1080 leaves at 1920x864, not squeezed to 1080x486');
    });

    test('a connected sender refusing the cap asks for a new offer',
        () async {
      final r = built(accepts: false, connected: true);
      final next = _Capture([_Track('window-7', 'video', 3840, 2160)]);
      expect(await r.leg.replaceCaptureStream(next), isFalse);
      expect(r.video.replaced, ['window-7']);
    });

    test('a leg not connected yet takes the cap once it connects', () async {
      final r = built(accepts: false);
      final next = _Capture([_Track('window-7', 'video', 3840, 2160)]);
      expect(await r.leg.replaceCaptureStream(next), isTrue);
    });
  });

  group('share audio', () {
    late List<_Capt> opened;
    late Completer<void> gate;
    ScreenShareService leg() {
      opened = [];
      gate = Completer<void>();
      return ScreenShareService(localPeerId: 'me', iceServers: const {})
        ..debugAudioStarter = (onPacket) async {
          final capture = _Capt();
          opened.add(capture);
          await gate.future;
          return capture;
        };
    }

    Future<void> starting(ScreenShareService s) =>
        s.startScreenAudioCapture('s', onPacket: (_) {});

    test('a stop while it starts leaves nothing running', () async {
      final s = leg();
      final start = starting(s);
      await pumpEventQueue();
      await s.stopScreenAudioCapture();
      gate.complete();
      await start;
      expect(opened.single.stopped, isTrue);
    });

    test('a close while it starts leaves nothing running', () async {
      final s = leg();
      final start = starting(s);
      await pumpEventQueue();
      await s.close();
      gate.complete();
      await start;
      expect(opened.single.stopped, isTrue);
    });

    test('a running capture stops with the leg', () async {
      final s = leg();
      gate.complete();
      await starting(s);
      expect(opened.single.stopped, isFalse);
      await s.close();
      expect(opened.single.stopped, isTrue);
    });
  });
}

class _Capt implements ShareAudioCapture {
  bool stopped = false;
  @override
  bool get isActive => !stopped;
  @override
  Future<void> stop() async => stopped = true;
}

class _Sender implements RTCRtpSender {
  _Sender(this._track, this.accepts);
  MediaStreamTrack? _track;
  final bool accepts;
  final replaced = <String>[];
  int setParams = 0;
  RTCRtpParameters _params =
      RTCRtpParameters(encodings: [RTCRtpEncoding(scaleResolutionDownBy: 1.0)]);

  @override
  MediaStreamTrack? get track => _track;
  @override
  RTCRtpParameters get parameters => _params;
  @override
  Future<void> replaceTrack(MediaStreamTrack? track) async {
    replaced.add(track?.id ?? '');
    _track = track;
  }

  @override
  Future<bool> setParameters(RTCRtpParameters parameters) async {
    setParams++;
    _params = parameters;
    return accepts;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Pc implements RTCPeerConnection {
  _Pc(this._senders);
  final List<RTCRtpSender> _senders;
  @override
  Future<List<RTCRtpSender>> getSenders() async => _senders;
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Track implements MediaStreamTrack {
  _Track(this.id, this.kind, this.width, this.height);
  @override
  final String id;
  @override
  final String kind;
  final int width;
  final int height;
  @override
  Map<String, dynamic> getSettings() => {'width': width, 'height': height};
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Capture extends MediaStream {
  _Capture(this.tracks) : super('capture', 'local');
  final List<MediaStreamTrack> tracks;
  @override
  bool? get active => true;
  @override
  List<MediaStreamTrack> getTracks() => tracks;
  @override
  List<MediaStreamTrack> getAudioTracks() =>
      tracks.where((t) => t.kind == 'audio').toList();
  @override
  List<MediaStreamTrack> getVideoTracks() =>
      tracks.where((t) => t.kind == 'video').toList();
  @override
  Future<void> dispose() async {}
  @override
  Future<void> addTrack(MediaStreamTrack track, {bool addToNative = true}) =>
      throw UnimplementedError();
  @override
  Future<void> removeTrack(MediaStreamTrack track,
          {bool removeFromNative = true}) =>
      throw UnimplementedError();
  @override
  // ignore: deprecated_member_use
  Future<void> getMediaTracks() => throw UnimplementedError();
}

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
