import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';

/// The ladder a camera is sent on, by the mode the person chose, what the
/// camera really gave, and how many people it goes to.

const _p480 = CameraMode(CameraResolution.p480);
const _p720 = CameraMode(CameraResolution.p720);
const _p1080 = CameraMode(CameraResolution.p1080);
const _p480at60 = CameraMode(CameraResolution.p480, CameraFrameRate.fps60);
const _p720at60 = CameraMode(CameraResolution.p720, CameraFrameRate.fps60);
const _p1080at60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);
const _every = [_p480, _p720, _p1080, _p480at60, _p720at60, _p1080at60];

List<int> _kbps(List<VideoRung> l) =>
    [for (final r in l) r.maxBitrateBps ~/ 1000];

/// The height each rung sends, from [lines] captured.
List<int> _heights(List<VideoRung> l, int lines) => [
      for (final r in l)
        if (!r.isPaused) (lines / r.scaleDownBy).round()
    ];

void main() {
  group('the choice', () {
    test('asks the camera for the chosen size and rate, never as a must', () {
      expect(cameraCaptureConstraints(_p1080at60), {
        'width': {'ideal': 1920},
        'height': {'ideal': 1080},
        'frameRate': {'ideal': 60},
      });
      expect(cameraCaptureConstraints(_p720), {
        'width': {'ideal': 1280},
        'height': {'ideal': 720},
        'frameRate': {'ideal': 30},
      });
      expect(cameraCaptureConstraints(_p480), {
        'width': {'ideal': 640},
        'height': {'ideal': 480},
        'frameRate': {'ideal': 30},
      });
    });

    test('hands out a map of its own, since the caller adds the device', () {
      cameraCaptureConstraints(_p720)['facingMode'] = 'user';
      expect(cameraCaptureConstraints(_p720).containsKey('facingMode'), isFalse);
    });

    test('reads a saved value back, and nothing it does not know', () {
      for (final r in CameraResolution.values) {
        expect(CameraResolution.fromKey(r.key), r);
      }
      for (final f in CameraFrameRate.values) {
        expect(CameraFrameRate.fromKey(f.key), f);
      }
      for (final odd in [null, '', '2160', 'p1080', '1080p']) {
        expect(CameraResolution.fromKey(odd), isNull);
        expect(CameraFrameRate.fromKey(odd), isNull);
      }
    });

    test('two equal modes are the same mode', () {
      expect(CameraMode(CameraResolution.values[1]), _p720);
      expect(CameraMode(CameraResolution.values[1]).hashCode, _p720.hashCode);
      expect(_p720 == _p720at60, isFalse);
      expect(_p720 == _p1080, isFalse);
    });
  });

  group('one viewer gets the chosen mode', () {
    test('480p at 30 is the ladder calls always had', () {
      expect(cameraLadder(_p480), kCameraLadder);
    });

    test('720p at 30', () {
      final l = cameraLadder(_p720);
      expect(_kbps(l), [1500, 700, 380, 180, 80, 0]);
      expect(_heights(l, 720), [720, 480, 320, 240, 120]);
      expect(l.first.maxFramerate, 30);
    });

    test('1080p at 30', () {
      final l = cameraLadder(_p1080);
      expect(_kbps(l), [2500, 1500, 700, 380, 180, 80, 0]);
      expect(_heights(l, 1080), [1080, 720, 480, 320, 240, 120]);
    });

    test('only the top of a ladder is called full quality', () {
      // The rung is named in the log, where 480p under 1080p is not "full".
      expect(cameraLadder(_p480).first.label, 'Full quality');
      expect(cameraLadder(_p480, capturedLines: 720).first.label,
          'Full quality');
      for (final m in [_p720, _p1080, _p1080at60]) {
        expect(cameraLadder(m).map((r) => r.label),
            isNot(contains('Full quality')));
      }
    });

    test('60 frames cost half as much again and go first', () {
      expect(_kbps(cameraLadder(_p480at60)), [1050, 700, 380, 180, 80, 0]);
      expect(_kbps(cameraLadder(_p720at60)),
          [2250, 1500, 700, 380, 180, 80, 0]);
      expect(_kbps(cameraLadder(_p1080at60)),
          [3750, 2500, 1500, 700, 380, 180, 80, 0]);
      for (final m in [_p480at60, _p720at60, _p1080at60]) {
        final l = cameraLadder(m);
        expect(l.first.maxFramerate, 60);
        expect(l[1].maxFramerate, 30, reason: '30 at the first step down');
        expect(l[1].scaleDownBy, l.first.scaleDownBy,
            reason: 'frames go before the size: faces stay legible');
        expect(_kbps(l).skip(1), _kbps(cameraLadder(CameraMode(m.resolution))));
      }
    });

    test('nobody watching yet reads as one viewer', () {
      expect(cameraLadder(_p1080, viewers: 0), cameraLadder(_p1080));
    });
  });

  group('what the camera really gave', () {
    test('480 lines when asked for more gets the ladder of today', () {
      expect(cameraLadder(_p1080, capturedLines: 480), kCameraLadder);
      expect(cameraLadder(_p720, capturedLines: 480), kCameraLadder);
    });

    test('fewer lines than that too, never scaled up', () {
      expect(cameraLadder(_p1080, capturedLines: 360), kCameraLadder);
      expect(cameraLadder(_p1080, capturedLines: 448), kCameraLadder);
      expect(cameraLadder(_p480, capturedLines: 240), kCameraLadder);
    });

    test('720 lines when asked for 1080 is the 720p ladder', () {
      expect(_kbps(cameraLadder(_p1080, capturedLines: 720)),
          _kbps(cameraLadder(_p720)));
      expect(cameraLadder(_p1080, capturedLines: 720).first.scaleDownBy, 1.0);
    });

    test('more lines than asked for are scaled to the choice', () {
      final l = cameraLadder(_p480, capturedLines: 720);
      expect(_kbps(l), _kbps(kCameraLadder));
      expect(_heights(l, 720), [480, 320, 240, 120]);
      expect(_heights(cameraLadder(_p720, capturedLines: 1080), 1080).first,
          720);
    });

    test('a size between two choices is sent as the smaller one', () {
      final l = cameraLadder(_p1080, capturedLines: 900);
      expect(_kbps(l).first, 1500);
      expect(_heights(l, 900).first, 720);
      expect(_kbps(cameraLadder(_p720, capturedLines: 600)).first, 700);
    });

    test('a few lines off a standard size is that size, not rescaled', () {
      for (final lines in [1072, 1088]) {
        final l = cameraLadder(_p1080, capturedLines: lines);
        expect(_kbps(l).first, 2500);
        expect(l.first.scaleDownBy, 1.0);
      }
      expect(cameraLadder(_p720, capturedLines: 736).first.scaleDownBy, 1.0);
    });

    test('a reading of nothing reads as the size asked for', () {
      expect(cameraLadder(_p1080, capturedLines: 0), cameraLadder(_p1080));
    });

    test('a phone held upright counts its short side', () {
      expect(cameraLines(1280, 720), 720);
      expect(cameraLines(720, 1280), 720);
    });
  });

  group('viewers cap the picture, since each one is an upload of its own', () {
    test('two and three get at most 720p', () {
      for (final n in [2, 3]) {
        final l = cameraLadder(_p1080, viewers: n);
        expect(_kbps(l), [1500, 700, 380, 180, 80, 0]);
        expect(_heights(l, 1080), [720, 480, 320, 240, 120]);
        expect(cameraLadder(_p720, viewers: n), cameraLadder(_p720));
        expect(cameraLadder(_p480, viewers: n), kCameraLadder);
      }
    });

    test('four and more cost no more pixels than before', () {
      for (final n in [4, 9]) {
        for (final (w, h) in [(1920, 1080), (1280, 720), (1440, 1080)]) {
          final l = cameraLadder(_p1080,
              viewers: n, capturedLines: h, capturedAspect: w / h);
          for (final (i, rung) in l.where((r) => !r.isPaused).indexed) {
            final old = kCameraLadder[i].scaleDownBy;
            final px = (w / rung.scaleDownBy) * (h / rung.scaleDownBy);
            expect(px, lessThan(640 * 480 / (old * old) * 1.13),
                reason: '${w}x$h, $n viewers, ${rung.label}');
            expect(rung.maxBitrateBps, kCameraLadder[i].maxBitrateBps);
          }
          final top = l.first.scaleDownBy;
          expect((w / top) * (h / top), closeTo(640 * 480, 400));
        }
      }
      expect(cameraLadder(_p1080, viewers: 4),
          cameraLadder(_p1080, viewers: 4, capturedAspect: 16 / 9),
          reason: 'wide until the camera says otherwise');
      expect(cameraLadder(_p1080, viewers: 3, capturedAspect: 4 / 3),
          cameraLadder(_p1080, viewers: 3));
    });

    test('a leg through the relay gets at most 720p at 30', () {
      for (final m in _every) {
        for (final n in [1, 2, 4]) {
          final whole = cameraLadder(m, viewers: n);
          final l = relayedCameraLadder(whole);
          expect(l.first.maxBitrateBps,
              lessThanOrEqualTo(kRelayedCameraTop.bps));
          expect(l.first.maxFramerate, 30);
          expect(l, whole.sublist(whole.length - l.length));
          expect(cameraStartRung(l), cameraStartRung(whole));
        }
      }
      expect(_kbps(relayedCameraLadder(cameraLadder(_p1080at60))).first, 1500);
      expect(relayedCameraLadder(cameraLadder(_p480)), kCameraLadder);
    });

    test('four and more get the rates they got before', () {
      for (final n in [4, 5, 15]) {
        for (final m in _every) {
          expect(_kbps(cameraLadder(m, viewers: n)), _kbps(kCameraLadder));
          expect(cameraLadder(m, viewers: n).first.maxFramerate, 30);
          expect(
              _heights(cameraLadder(m, viewers: n), m.resolution.height).first,
              m.resolution == CameraResolution.p480 ? 480 : 416);
        }
        expect(cameraLadder(_p480, viewers: n), kCameraLadder);
      }
    });

    test('60 frames stay only while the whole upload keeps its bound', () {
      expect(cameraLadder(_p1080at60, viewers: 2).first.maxFramerate, 60);
      expect(_kbps(cameraLadder(_p1080at60, viewers: 2)).first, 2250);
      expect(_heights(cameraLadder(_p1080at60, viewers: 2), 1080).first, 720);
      expect(cameraLadder(_p1080at60, viewers: 3).first.maxFramerate, 30);
      expect(_kbps(cameraLadder(_p1080at60, viewers: 3)).first, 1500);
      expect(cameraLadder(_p480at60, viewers: 3).first.maxFramerate, 60);
      for (final m in _every) {
        for (var n = 1; n <= 6; n++) {
          expect(cameraLadder(m, viewers: n).first.maxBitrateBps * n,
              lessThanOrEqualTo(kCameraRoomUploadBps));
        }
      }
    });

    test('nobody gets less than before, whatever the room', () {
      for (final m in _every) {
        for (var n = 0; n <= 15; n++) {
          expect(cameraLadder(m, viewers: n).first.maxBitrateBps,
              greaterThanOrEqualTo(kCameraLadder.first.maxBitrateBps));
        }
      }
    });
  });

  test('every ladder falls strictly, never scales up, and ends paused', () {
    for (final m in _every) {
      for (var n = 1; n <= 5; n++) {
        for (final lines in [null, 240, 360, 480, 540, 600, 720, 1080, 1440]) {
          final l = cameraLadder(m, viewers: n, capturedLines: lines);
          final why = '${m.resolution.label} ${m.frameRate.label}, '
              '$n viewers, $lines lines';
          expect(l.last, VideoRung.paused, reason: why);
          expect(l.where((r) => r.isPaused).length, 1, reason: why);
          for (var i = 0; i < l.length; i++) {
            if (l[i].isPaused) continue;
            expect(l[i].scaleDownBy, greaterThanOrEqualTo(1.0), reason: why);
            expect(l[i].label.contains('—'), isFalse);
            if (i == 0) continue;
            expect(l[i].maxBitrateBps, lessThan(l[i - 1].maxBitrateBps),
                reason: why);
            expect(l[i].scaleDownBy, greaterThanOrEqualTo(l[i - 1].scaleDownBy),
                reason: why);
            expect(l[i].maxFramerate,
                lessThanOrEqualTo(l[i - 1].maxFramerate), reason: why);
          }
          expect({for (final r in l) r.label}.length, l.length,
              reason: 'the log names a rung by its label ($why)');
        }
      }
    }
  });
}
