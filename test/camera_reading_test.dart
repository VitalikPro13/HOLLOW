import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/link_watchdog.dart';
import 'package:hollow/src/core/services/media_quality_probe.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';

/// What the link watch reads about our own camera, and how it moves the
/// sender's rung when the camera or its ladder changes.
void main() {
  final pc = _StatsPc();
  setUp(() => pc.stats = const []);

  group('a reading', () {
    test('takes the source the sender rides, and what of it got encoded',
        () async {
      final probe = MediaQualityProbe();
      pc.stats = _camera(frames: 100, encoded: 90);
      var r = (await probe.sample(pc))!.camera!;
      expect((r.width, r.height, r.capturedFps), (1920, 1080, 60));
      expect((r.sentWidth, r.sentHeight, r.limitedBy), (854, 480, 'none'));
      expect(r.encodedShare, isNull, reason: 'one reading has no rate');
      pc.stats = _camera(frames: 200, encoded: 140);
      r = (await probe.sample(pc))!.camera!;
      expect(r.encodedShare, 0.5);
    });

    test('a sender made anew starts its count over', () async {
      final probe = MediaQualityProbe();
      pc.stats = _camera(frames: 100, encoded: 90);
      await probe.sample(pc);
      pc.stats = _camera(frames: 200, encoded: 95, id: 'out2');
      expect((await probe.sample(pc))!.camera!.encodedShare, isNull);
      pc.stats = _camera(frames: 50, encoded: 45, id: 'out2');
      expect((await probe.sample(pc))!.camera!.encodedShare, isNull);
    });

    test('a retired section beside the live one is not the camera', () async {
      final probe = MediaQualityProbe();
      pc.stats = [
        ..._camera(frames: 100, encoded: 90),
        _r('gone', 'outbound-rtp', {'kind': 'video', 'frameWidth': 64}),
      ];
      expect((await probe.sample(pc))!.camera!.sentWidth, 854);
    });

    test('no camera sent, no reading', () async {
      pc.stats = [
        _r('a', 'outbound-rtp', {'kind': 'audio'})
      ];
      expect((await MediaQualityProbe().sample(pc))!.camera, isNull);
    });
  });

  group('the watch', () {
    late List<VideoRung> applied;
    late List<CameraReading> read;
    var takes = true;
    late LinkWatchdog dog;
    const hd = CameraMode(CameraResolution.p1080);

    setUp(() {
      applied = [];
      read = [];
      takes = true;
      dog = LinkWatchdog(
        peerConnection: () => pc,
        isPolite: true,
        ladder: cameraLadder(hd),
        onHealth: (_) {},
        onRecoverLink: () async {},
        onGiveUp: () {},
        onApplyRung: (rung) async {
          applied.add(rung);
          return takes;
        },
        onCameraReading: read.add,
      );
    });

    testWidgets('holds a sender it never moved to the start rung',
        (tester) async {
      dog.start();
      pc.stats = _camera(frames: 100, encoded: 90);
      await tester.pump(const Duration(seconds: 1));
      expect(applied.single.maxBitrateBps, kCameraStartBps);
      expect(read, isEmpty, reason: 'no rung held yet, so nothing to judge by');
      await tester.pump(const Duration(seconds: 2));
      expect(applied, hasLength(1));
      expect(read, hasLength(1));
      dog.stop();
    });

    testWidgets('climbs from there on a clean link, on trial', (tester) async {
      dog.start();
      pc.stats = _camera(frames: 100, encoded: 90);
      await tester.pump(const Duration(seconds: 1));
      for (var i = 0; i < 8; i++) {
        await tester.pump(const Duration(seconds: 2));
      }
      expect(applied.last.maxBitrateBps, 1500000);
      dog.stop();
    });

    testWidgets('a camera that starts takes the start rung, wherever the last '
        'one stood', (tester) async {
      dog
        ..start()
        ..cameraStarted(cameraLadder(hd));
      pc.stats = _camera(frames: 100, encoded: 90);
      for (var i = 0; i < 9; i++) {
        await tester.pump(const Duration(seconds: 2));
      }
      expect(applied.last.maxBitrateBps, 1500000);
      dog.cameraStarted(cameraLadder(hd, viewers: 3));
      await tester.pump();
      expect(applied.last.maxBitrateBps, kCameraStartBps);
      pc.stats = _camera(frames: 100, encoded: 90, lost: 0.5);
      await tester.pump(const Duration(seconds: 2));
      expect(applied.last.maxBitrateBps, lessThan(380000));
      dog.cameraStarted(cameraLadder(hd));
      await tester.pump();
      expect(applied.last.maxBitrateBps, kCameraStartBps);
      dog.stop();
    });

    testWidgets('another ladder is applied at once, the same one never',
        (tester) async {
      dog
        ..start()
        ..cameraStarted(cameraLadder(hd));
      await tester.pump();
      applied.clear();
      dog.setLadder(cameraLadder(hd, capturedLines: 480));
      expect(applied, [kCameraLadder.first]);
      dog.setLadder(cameraLadder(hd, capturedLines: 480));
      expect(applied, hasLength(1));
      dog.stop();
    });

    testWidgets('a leg through the relay stops at 720p, and may climb again '
        'once it goes direct', (tester) async {
      Future<void> run(int samples) async {
        for (var i = 0; i < samples; i++) {
          await tester.pump(const Duration(seconds: 2));
        }
      }

      const hd60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);
      dog
        ..start()
        ..cameraStarted(cameraLadder(hd60));
      pc.stats = [
        ..._camera(frames: 100, encoded: 90),
        ..._route('relay', 'host'),
      ];
      await run(40);
      expect(applied.last.maxBitrateBps, 1500000);
      expect(applied.map((r) => r.maxBitrateBps), everyElement(
          lessThanOrEqualTo(1500000)));
      pc.stats = [..._camera(frames: 100, encoded: 90), ..._route('host', 'host')];
      await run(40);
      expect(applied.last.maxBitrateBps, 3750000);
      // It falls back to the relay under the running camera.
      pc.stats = [
        ..._camera(frames: 100, encoded: 90),
        ..._route('srflx', 'relay'),
      ];
      await run(1);
      expect(applied.last.maxBitrateBps, 1500000);
      dog.setLadder(cameraLadder(hd, viewers: 1));
      expect(applied.last.maxBitrateBps, 1500000);
      dog
        ..cameraStarted(cameraLadder(hd60))
        ..stop();
    });

    testWidgets('a camera started while the link lapses waits paused',
        (tester) async {
      dog
        ..start()
        ..noteTransportState(
            RTCPeerConnectionState.RTCPeerConnectionStateDisconnected)
        ..cameraStarted(cameraLadder(hd));
      expect(applied.last.isPaused, isTrue);
      dog.noteTransportState(
          RTCPeerConnectionState.RTCPeerConnectionStateConnected);
      expect(applied.last.maxBitrateBps, kCameraStartBps);
      dog.stop();
    });

    testWidgets('a sender that did not take its rung is told again',
        (tester) async {
      takes = false;
      dog
        ..start()
        ..cameraStarted(cameraLadder(hd));
      pc.stats = _camera(frames: 100, encoded: 90);
      await tester.pump(const Duration(seconds: 1));
      await tester.pump(const Duration(seconds: 2));
      expect(applied, hasLength(3));
      expect(read, isEmpty);
      dog.stop();
    });

    testWidgets('a stopped watch moves nothing', (tester) async {
      dog
        ..start()
        ..stop()
        ..cameraStarted(cameraLadder(hd))
        ..setLadder(kCameraLadder);
      expect(applied, isEmpty);
    });
  });
}

StatsReport _r(String id, String type, Map<String, Object?> v) =>
    StatsReport(id, type, 0, v);

List<StatsReport> _camera(
        {required int frames,
        required int encoded,
        String id = 'out',
        double lost = 0}) =>
    [
      _r('src', 'media-source', {
        'kind': 'video',
        'width': 1920,
        'height': 1080,
        'framesPerSecond': 60,
        'frames': frames,
      }),
      _r('mic', 'media-source', {'kind': 'audio'}),
      _r(id, 'outbound-rtp', {
        'kind': 'video',
        'mediaSourceId': 'src',
        'frameWidth': 854,
        'frameHeight': 480,
        'framesEncoded': encoded,
        'qualityLimitationReason': 'none',
      }),
      _r('far', 'remote-inbound-rtp', {'kind': 'video', 'fractionLost': lost}),
    ];

List<StatsReport> _route(String local, String remote) => [
      _r('t', 'transport', {'selectedCandidatePairId': 'p'}),
      _r('p', 'candidate-pair', {
        'state': 'succeeded',
        'localCandidateId': 'l',
        'remoteCandidateId': 'r',
      }),
      _r('l', 'local-candidate', {'candidateType': local}),
      _r('r', 'remote-candidate', {'candidateType': remote}),
    ];

class _StatsPc implements RTCPeerConnection {
  List<StatsReport> stats = const [];

  @override
  Future<List<StatsReport>> getStats([MediaStreamTrack? track]) async => stats;

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}
