/// A forwarder ingest's low simulcast layer (rid q) encodes only while a
/// branch viewer rides it (m1-fps). With q on, libwebrtc fills q to its target
/// first and pauses the full layer on a small estimate dip, and the forwarder
/// then froze every full-layer viewer for ~2.8 s. Off, the full layer is the
/// first active layer and is never paused. The offer stays as it was: q is
/// turned off only once the answer is in, and again after anything libwebrtc
/// or a cap change could turn it back on.
library;

import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/screen_share_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

const _answer = 'v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\ns=-\r\nt=0 0\r\n'
    'm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\n';

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() {
    RustLib.initMock(api: _Api());
    TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
        .setMockMethodCallHandler(
            const MethodChannel('FlutterWebRTC.Method'), (_) async => null);
  });

  ({ScreenShareService leg, _Sender video, _Pc pc}) ingest(
      {bool simulcast = true, bool answered = false}) {
    final video = _Sender(_Track('screen', 1920, 1080), simulcast: simulcast);
    final pc = _Pc([video]);
    final leg = ScreenShareService(
        localPeerId: 'me', iceServers: const {}, forwarderLeg: true)
      ..debugAdoptOutgoingPc(pc,
          maxWidth: 1920,
          maxHeight: 1080,
          fps: 60,
          simulcast: simulcast,
          answered: answered);
    return (leg: leg, video: video, pc: pc);
  }

  bool? active(_Sender s, String rid) => s.parameters.encodings!
      .firstWhere((e) => e.rid == rid)
      .active;

  test('before the answer q stays on, so the offer is unchanged', () async {
    final r = ingest();
    await r.leg.setLowLayerWanted(false);
    expect(r.video.setParams, 0,
        reason: 'libwebrtc writes ~q into an offer made with q off');
    expect(active(r.video, 'q'), isTrue);
  });

  test('a cap applied before the answer keeps q on', () async {
    final r = ingest();
    await r.leg.setLowLayerWanted(false);
    r.video.parameters.encodings!.firstWhere((e) => e.rid == 'q').active =
        true;
    await r.leg.updateResolutionCap(1280, 720);
    expect(active(r.video, 'q'), isTrue,
        reason: 'the offer must name both layers unpaused');
  });

  test('once answered, no low viewer turns q off and keeps f on', () async {
    final r = ingest();
    await r.leg.setLowLayerWanted(false);
    await r.leg.handleAnswer(_answer);
    expect(r.pc.answers, 1);
    expect(active(r.video, 'q'), isFalse,
        reason: 'the answer turned q back on and nothing turned it off');
    expect(active(r.video, 'f'), isTrue);
  });

  test('a low viewer arriving turns q back on', () async {
    final r = ingest(answered: true);
    await r.leg.setLowLayerWanted(false);
    expect(active(r.video, 'q'), isFalse);
    await r.leg.setLowLayerWanted(true);
    expect(active(r.video, 'q'), isTrue);
  });

  test('a second ask for the change in flight joins it', () async {
    final r = ingest(answered: true);
    final first = r.leg.setLowLayerWanted(false);
    expect(r.leg.lowLayerSettled(false), isFalse,
        reason: 'a caller must wait for the platform, not skip it');
    r.video.gate = Completer<void>();
    var joined = false;
    final second = r.leg.setLowLayerWanted(false).then((_) => joined = true);
    await pumpEventQueue();
    expect(joined, isFalse,
        reason: 'the platform has not taken the change yet: a register sent '
            'now would name a viewer for a layer that is still off');
    r.video.gate!.complete();
    await Future.wait([first, second]);
    expect(r.video.setParams, 1);
    expect(r.leg.lowLayerSettled(false), isTrue);
    expect(r.leg.lowLayerSettled(true), isFalse);
  });

  test('a cap change keeps q off', () async {
    final r = ingest(answered: true);
    await r.leg.setLowLayerWanted(false);
    // What the sender reads back after libwebrtc re-enabled the layer.
    r.video.parameters.encodings!.firstWhere((e) => e.rid == 'q').active =
        true;
    expect(await r.leg.updateResolutionCap(1280, 720), isTrue);
    expect(active(r.video, 'q'), isFalse);
    expect(active(r.video, 'f'), isTrue);
  });

  test('60 fps raises the full layer\'s bitrate and leaves q alone', () async {
    final r = ingest(answered: true);
    await r.leg.updateResolutionCap(1280, 720);
    int? max(String rid) => r.video.parameters.encodings!
        .firstWhere((e) => e.rid == rid)
        .maxBitrate;
    expect(max('f'), 4500 * 1000);
    expect(max('q'), 800 * 1000,
        reason: 'libwebrtc fills q first, so a dearer q pauses f sooner');
  });

  test('a single-layer leg is never touched', () async {
    final r = ingest(simulcast: false, answered: true);
    await r.leg.setLowLayerWanted(false);
    await r.leg.handleAnswer(_answer);
    expect(r.video.setParams, 0);
    expect(r.video.parameters.encodings!.single.active, isTrue);
  });

  test('the send stats line names the estimate and a layer that is off', () {
    final line = ScreenShareService.shareSendStatsLine([
      StatsReport('pair', 'candidate-pair', 0, {
        'nominated': true,
        'state': 'succeeded',
        'availableOutgoingBitrate': 4321000,
      }),
      StatsReport('q', 'outbound-rtp', 0,
          {'kind': 'video', 'rid': 'q', 'active': false}),
      StatsReport('f', 'outbound-rtp', 0,
          {'kind': 'video', 'rid': 'f', 'active': true}),
    ]);
    expect(line, contains('bwe=4321kbps'));
    expect(line, contains('q:off'));
    expect(line, isNot(contains('f:off')));
  });
}

class _Sender implements RTCRtpSender {
  _Sender(this._track, {required bool simulcast})
      : _params = RTCRtpParameters(
          encodings: simulcast
              ? [
                  RTCRtpEncoding(rid: 'q', active: true),
                  RTCRtpEncoding(rid: 'f', active: true),
                ]
              : [RTCRtpEncoding(active: true)],
        );
  final MediaStreamTrack _track;
  int setParams = 0;

  /// Holds the platform's answer to [setParameters] while set.
  Completer<void>? gate;
  RTCRtpParameters _params;

  /// libwebrtc sets every layer the answer names unpaused (str0m pauses none).
  void answerApplied() {
    for (final e in _params.encodings!) {
      e.active = true;
    }
  }

  @override
  MediaStreamTrack? get track => _track;
  @override
  RTCRtpParameters get parameters => _params;
  @override
  Future<bool> setParameters(RTCRtpParameters parameters) async {
    setParams++;
    await gate?.future;
    _params = parameters;
    return true;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Pc implements RTCPeerConnection {
  _Pc(this._senders);
  final List<_Sender> _senders;
  int answers = 0;
  @override
  Future<List<RTCRtpSender>> getSenders() async => _senders;
  @override
  Future<void> setRemoteDescription(RTCSessionDescription description) async {
    answers++;
    for (final s in _senders) {
      s.answerApplied();
    }
  }

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async =>
      const [];
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Track implements MediaStreamTrack {
  _Track(this.id, this.width, this.height);
  @override
  final String id;
  @override
  String get kind => 'video';
  final int width;
  final int height;
  @override
  Map<String, dynamic> getSettings() => {'width': width, 'height': height};
  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}

class _Api implements RustLibApi {
  @override
  dynamic noSuchMethod(Invocation invocation) =>
      invocation.memberName.toString().contains('crateApi')
          ? Future<void>.value()
          : super.noSuchMethod(invocation);
}
