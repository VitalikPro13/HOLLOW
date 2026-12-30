import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';

/// What a call makes of its own camera: the mode to open it in, the ladder it
/// is sent on, and what the readings of the running capture change.
void main() {
  const p480 = CameraResolution.p480;
  const p720 = CameraResolution.p720;
  const p1080 = CameraResolution.p1080;
  const fps60 = CameraFrameRate.fps60;
  const hd = CameraMode(p1080);
  const hd60 = CameraMode(p1080, fps60);
  const cam = 'cam';

  late CameraLane lane;
  late List<String> logged;

  setUp(() {
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    logged = [];
    lane = CameraLane(log: logged.add);
  });
  tearDown(() => CameraLane.debugStaysOpen = null);

  int top(CameraLane l, {int viewers = 1}) =>
      l.ladder(viewers: viewers).first.maxBitrateBps;
  int topFps(CameraLane l) => l.ladder().first.maxFramerate;

  /// Feeds [n] readings on one leg held to the ladder's top; the advice of
  /// the last one.
  CameraAdvice feed(CameraReading r, int n, {String leg = 'a', VideoRung? on}) {
    var last = CameraAdvice.none;
    for (var i = 0; i < n; i++) {
      last = lane.note(leg, r, {leg: on ?? lane.ladder().first});
    }
    return last;
  }

  group('the mode', () {
    test('is the choice, and the ladder starts from it', () {
      lane.choose(hd);
      expect(lane.modeToOpen(cam), hd);
      lane.opened(hd, cam);
      expect(lane.ladder(), cameraLadder(hd));
      expect(lane.ladder(viewers: 3),
          cameraLadder(hd, viewers: 3, capturedLines: 1080));
    });

    test('a choice made while the saved one loads wins', () async {
      await lane.refresh(() async => hd);
      expect(lane.wanted, hd);
      await lane.refresh(() async {
        lane.choose(const CameraMode(p480));
        return hd60;
      });
      expect(lane.wanted, const CameraMode(p480));
    });

    test('a smaller choice is a smaller ladder on the running capture', () {
      lane
        ..choose(hd60)
        ..opened(hd60, cam)
        ..choose(const CameraMode(p480));
      expect(lane.needsReopen, isFalse);
      expect(top(lane), 700000);
      expect(lane.ladder().first.scaleDownBy, 1080 / 480,
          reason: 'the camera still gives 1080 lines');
      lane.choose(hd);
      expect(lane.needsReopen, isFalse);
      expect(topFps(lane), 30);
    });

    test('a bigger size or a faster rate opens the camera again', () {
      lane
        ..choose(const CameraMode(p720))
        ..opened(const CameraMode(p720), cam)
        ..choose(hd);
      expect(lane.needsReopen, isTrue);
      expect(top(lane), 1500000,
          reason: 'until then there are 720 lines to send');
      lane.choose(const CameraMode(p480, fps60));
      expect(lane.needsReopen, isTrue);
      expect(topFps(lane), 30, reason: 'the running capture was asked for 30');
    });

    test('a mode the camera refused is not asked for again until it restarts',
        () {
      lane
        ..choose(hd)
        ..opened(const CameraMode(p720), cam, refused: hd);
      expect(lane.needsReopen, isFalse);
      lane.choose(hd60);
      expect(lane.needsReopen, isTrue);
      lane
        ..choose(hd)
        ..closed();
      expect(lane.modeToOpen(cam), hd);
    });

    test('nothing runs, nothing reopens', () {
      lane.choose(hd);
      expect(lane.needsReopen, isFalse);
      expect(feed(const CameraReading(width: 640, height: 480), 3),
          CameraAdvice.none);
    });
  });

  group('the size the camera gives', () {
    setUp(() => lane
      ..choose(hd)
      ..opened(hd, cam));

    test('is read from its source', () {
      expect(feed(const CameraReading(width: 640, height: 480), 1),
          CameraAdvice.ladder);
      expect(lane.ladder(), kCameraLadder,
          reason: 'a 480 line camera runs the ladder calls always had');
      expect(feed(const CameraReading(width: 640, height: 480), 1),
          CameraAdvice.none);
    });

    test('a phone held upright gives its short side', () {
      feed(const CameraReading(width: 720, height: 1280), 1);
      expect(top(lane), 1500000);
    });

    test('is worked out from the sent size where the source is silent', () {
      final start = cameraStartRung(lane.ladder());
      // 480 lines sent at 1080/480 come out as 213.
      const sent = CameraReading(sentWidth: 284, sentHeight: 213);
      expect(feed(sent, 1, on: start), CameraAdvice.none,
          reason: 'the first one may still be the rung before');
      expect(feed(sent, 1, on: start), CameraAdvice.ladder);
      expect(lane.ladder(), kCameraLadder);
    });

    test('a sent size read across a move of the rung counts for nothing', () {
      const sent = CameraReading(sentWidth: 853, sentHeight: 480);
      final rungs = lane.ladder();
      feed(sent, 1, on: rungs[0]);
      expect(feed(sent, 1, on: rungs[1]), CameraAdvice.none);
      expect(top(lane), 2500000);
    });

    test('a paused leg says nothing', () {
      expect(
          feed(const CameraReading(sentWidth: 160, sentHeight: 120), 3,
              on: VideoRung.paused),
          CameraAdvice.none);
    });

    test('a wide camera is sent to four people in no more pixels than before',
        () {
      double pixels(CameraLane l, double w, double h) {
        final by = l.ladder(viewers: 4).first.scaleDownBy;
        return (w / by) * (h / by);
      }

      expect(pixels(lane, 1920, 1080), closeTo(640 * 480, 400));
      expect(feed(const CameraReading(width: 1440, height: 1080), 1),
          CameraAdvice.ladder, reason: 'a 4:3 camera');
      expect(pixels(lane, 1440, 1080), closeTo(640 * 480, 400));
      expect(feed(const CameraReading(width: 1440, height: 1080), 1),
          CameraAdvice.none);
      final next = CameraLane()
        ..choose(hd)
        ..opened(hd, cam);
      expect(pixels(next, 1440, 1080), closeTo(640 * 480, 400),
          reason: 'remembered with its size');
    });

    test('a line or two off is the same size', () {
      final rungs = lane.ladder();
      expect(feed(const CameraReading(width: 1920, height: 1088), 1),
          CameraAdvice.none);
      expect(
          feed(const CameraReading(sentWidth: 850, sentHeight: 478), 2,
              on: cameraStartRung(rungs)),
          CameraAdvice.none);
      expect(lane.ladder(), rungs);
    });

    test('is remembered for the next start of the same camera', () {
      feed(const CameraReading(width: 640, height: 480), 1);
      final next = CameraLane()
        ..choose(hd)
        ..opened(hd, cam);
      expect(next.ladder(), kCameraLadder);
      next.opened(hd, 'other');
      expect(top(next), 2500000);
    });

    test('the platform may say it at once', () {
      lane.opened(hd, cam, lines: 480);
      expect(lane.ladder(), kCameraLadder);
    });

    test('is read again after a flip', () {
      feed(const CameraReading(width: 1280, height: 720), 1);
      lane.flipped('back');
      expect(top(lane), 2500000);
      feed(const CameraReading(width: 1280, height: 720), 1);
      expect(top(lane), 1500000);
    });
  });

  group('60 fps', () {
    setUp(() => lane
      ..choose(hd60)
      ..opened(hd60, cam));

    const gives30 = CameraReading(capturedFps: 30, encodedShare: 1);

    test('a camera that gives 30 gets the 30 fps ladder', () {
      expect(topFps(lane), 60);
      expect(feed(gives30, 2), CameraAdvice.none);
      expect(feed(gives30, 1), CameraAdvice.ladder);
      expect(lane.ladder(), cameraLadder(hd));
    });

    test('three in a row, not three in all', () {
      feed(gives30, 2);
      feed(const CameraReading(capturedFps: 60, encodedShare: 1), 1);
      expect(feed(gives30, 2), CameraAdvice.none);
      expect(topFps(lane), 60);
    });

    test('a 30 fps rung on any leg proves nothing: it paces the source', () {
      final rungs = lane.ladder();
      for (var i = 0; i < 6; i++) {
        lane.note('a', gives30, {'a': rungs[0], 'b': rungs[1]});
      }
      expect(topFps(lane), 60);
    });

    test('another lens is judged afresh', () {
      feed(gives30, 3);
      lane.flipped('back');
      expect(topFps(lane), 60);
    });

    for (final (what, r) in [
      ('encoded well under what is captured',
          const CameraReading(capturedFps: 58, encodedShare: 0.5)),
      ('slowed by the processor',
          const CameraReading(
              capturedFps: 28, encodedShare: 1, limitedBy: 'cpu')),
    ]) {
      test('$what: 30 for the rest of the call', () {
        expect(feed(r, 2), CameraAdvice.none);
        expect(feed(r, 1), CameraAdvice.ladder);
        expect(lane.ladder(), cameraLadder(hd));
        lane
          ..flipped('back')
          ..closed()
          ..opened(hd60, cam);
        expect(topFps(lane), 30, reason: 'the same call');
        lane
          ..callEnded()
          ..opened(hd60, cam);
        expect(topFps(lane), 60, reason: 'the next one tries again');
      });
    }

    test('a slow uplink drops frames too, and is the governor\'s business', () {
      expect(
          feed(
              const CameraReading(
                  capturedFps: 58, encodedShare: 0.4, limitedBy: 'bandwidth'),
              6),
          CameraAdvice.none);
      expect(topFps(lane), 60);
    });

    test('an encoder that keeps up is left alone', () {
      feed(const CameraReading(capturedFps: 60, encodedShare: 0.9), 10);
      expect(topFps(lane), 60);
    });
  });

  test('60 the processor cannot follow goes to 30 at any rate under it', () {
    lane
      ..choose(hd60)
      ..opened(hd60, cam);
    expect(
        feed(
            const CameraReading(
                capturedFps: 45, encodedShare: 1, limitedBy: 'cpu'),
            3),
        CameraAdvice.ladder);
    expect(topFps(lane), 30);
  });

  test('a slow uplink is no camera that gives 30', () {
    lane
      ..choose(hd60)
      ..opened(hd60, cam);
    feed(const CameraReading(capturedFps: 20, limitedBy: 'bandwidth'), 9);
    expect(topFps(lane), 60);
  });

  group('a processor that cannot keep up', () {
    setUp(() => lane
      ..choose(hd)
      ..opened(hd, cam));

    CameraReading cpu(double fps) =>
        CameraReading(capturedFps: fps, encodedShare: 1, limitedBy: 'cpu');
    const fine = CameraReading(capturedFps: 30, encodedShare: 1);
    CameraReading slowBy(String? why) =>
        CameraReading(capturedFps: 18, limitedBy: why);
    VideoRung start(CameraLane l) => cameraStartRung(l.ladder());

    test('gets the picture one size smaller, for the rest of the call', () {
      expect(feed(cpu(20), 2), CameraAdvice.none);
      expect(feed(cpu(20), 1), CameraAdvice.ladder);
      expect(top(lane), 1500000);
      expect(lane.needsReopen, isFalse, reason: 'a smaller picture is enough');
      expect(logged, hasLength(1));
      lane
        ..flipped('back')
        ..closed()
        ..opened(hd, cam)
        ..choose(hd);
      expect(top(lane), 1500000, reason: 'the same call');
      lane
        ..callEnded()
        ..opened(hd, cam);
      expect(top(lane), 2500000, reason: 'the next one tries again');
    });

    test('is judged late in the call too, as a phone that got hot', () {
      feed(fine, 200);
      expect(feed(cpu(15), 3), CameraAdvice.ladder);
      expect(top(lane), 1500000);
    });

    test('three rounds in a row, not three in all', () {
      feed(cpu(20), 2);
      feed(fine, 1);
      expect(feed(cpu(20), 2), CameraAdvice.none);
      expect(top(lane), 2500000);
    });

    test('is one judgement for all legs, not one each', () {
      final rungs = {for (final leg in 'abc'.split('')) leg: lane.ladder()[1]};
      CameraAdvice round(String slow) {
        var got = CameraAdvice.none;
        for (final leg in rungs.keys) {
          final now = lane.note(leg, slow.contains(leg) ? cpu(18) : fine, rungs);
          if (now != CameraAdvice.none) got = now;
        }
        return got;
      }

      expect(round('abc'), CameraAdvice.none);
      expect(round('abc'), CameraAdvice.none,
          reason: 'six readings, but two rounds');
      expect(round('b'), CameraAdvice.ladder,
          reason: 'they share the processor: one slow leg is a slow round');
      expect(top(lane), 700000);
      expect(logged, hasLength(1));
    });

    test('waits for the encoder to come back before it goes on', () {
      feed(cpu(20), 3);
      expect(feed(cpu(20), 8), CameraAdvice.none,
          reason: 'libwebrtc gives frames back over many seconds');
      expect(feed(fine, 4), CameraAdvice.none);
      expect(top(lane), 1500000);
    });

    test('goes on at once when it gets worse, and after the wait when not',
        () {
      feed(cpu(20), 3);
      expect(feed(cpu(9), 3), CameraAdvice.ladder);
      expect(top(lane), 700000);
      final other = CameraLane()
        ..choose(hd)
        ..opened(hd, cam);
      var moves = 0;
      for (var i = 0; i < 14; i++) {
        final got = other.note('a', cpu(20), {'a': other.ladder().first});
        if (got != CameraAdvice.none) moves++;
      }
      expect(moves, 2);
    });

    test('goes on from the size that was sent, not from the choice', () {
      // Still on the start rung: 480 lines of a 1080 line camera.
      expect(feed(cpu(18), 3, on: start(lane)), CameraAdvice.reopen);
      expect(top(lane), 700000);
      expect(lane.modeToOpen(cam), const CameraMode(p720));
    });

    test('too slow for the smallest picture, it captures smaller, a size at a '
        'time', () {
      feed(cpu(18), 3, on: start(lane));
      expect(lane.needsReopen, isTrue);
      lane.opened(lane.modeToOpen(cam), cam);
      expect(lane.needsReopen, isFalse);
      expect(feed(cpu(18), 3), CameraAdvice.reopen);
      expect(lane.modeToOpen(cam), const CameraMode(p480));
      lane.opened(lane.modeToOpen(cam), cam);
      expect(feed(cpu(18), 30), CameraAdvice.none,
          reason: 'what calls always sent, there is nothing smaller');
      expect(lane.ladder(), kCameraLadder);
      expect(logged, hasLength(2));
      lane.callEnded();
      expect(lane.modeToOpen(cam), hd);
    });

    test('sends no more pixels than calls always did once it is that slow', () {
      feed(cpu(18), 3, on: start(lane));
      final by = lane.ladder().first.scaleDownBy;
      expect((1920 / by) * (1080 / by), closeTo(640 * 480, 400));
    });

    test('on Linux it stays open, and the next call opens it smaller', () {
      CameraLane.debugStaysOpen = true;
      feed(cpu(18), 30, on: start(lane));
      expect(logged, hasLength(1));
      expect(top(lane), 700000);
      lane.callEnded();
      expect(lane.modeToOpen(cam), const CameraMode(p720));
    });

    test('a capture at 60 is opened at 30 as well', () {
      lane
        ..choose(const CameraMode(p480, fps60))
        ..opened(const CameraMode(p480, fps60), cam);
      expect(feed(cpu(18), 3, on: kCameraLadder.first), CameraAdvice.reopen);
      expect(lane.needsReopen, isTrue);
      expect(lane.modeToOpen(cam), const CameraMode(p480));
      lane.opened(lane.modeToOpen(cam), cam);
      expect(lane.needsReopen, isFalse);
      expect(lane.ladder(), kCameraLadder);
    });

    test('60 goes before the size does', () {
      lane
        ..choose(hd60)
        ..opened(hd60, cam);
      expect(feed(cpu(30), 3), CameraAdvice.ladder);
      expect(lane.ladder(), cameraLadder(hd));
      expect(feed(cpu(23), 4), CameraAdvice.none, reason: 'fast enough for 30');
      expect(feed(cpu(12), 3), CameraAdvice.ladder);
      expect(top(lane), 1500000);
    });

    test('the step from 60 gets its rest too', () {
      lane
        ..choose(hd60)
        ..opened(hd60, cam);
      feed(cpu(18), 3);
      expect(lane.ladder(), cameraLadder(hd));
      expect(feed(cpu(18), 7), CameraAdvice.none);
    });

    test('other reasons, or frames as asked, are not the processor', () {
      for (final why in ['bandwidth', 'none', 'other', null]) {
        feed(fine, 1);
        expect(feed(slowBy(why), 9), CameraAdvice.none, reason: '$why');
      }
      expect(feed(cpu(28), 9), CameraAdvice.none);
      expect(feed(cpu(12), 9, on: kCameraLadder[3]), CameraAdvice.none,
          reason: 'that rung asks for 12');
      expect(feed(cpu(1), 9, on: VideoRung.paused), CameraAdvice.none);
      expect(feed(const CameraReading(limitedBy: 'cpu'), 9), CameraAdvice.none);
      expect(top(lane), 2500000);
    });
  });

  group('a camera too slow for its size', () {
    setUp(() => lane
      ..choose(hd)
      ..opened(hd, cam));

    CameraReading at(double fps) => CameraReading(capturedFps: fps);

    test('is opened one size lower, said once', () {
      expect(feed(at(5), 5), CameraAdvice.none);
      expect(feed(at(5), 1), CameraAdvice.reopen);
      expect(lane.needsReopen, isTrue);
      expect(lane.modeToOpen(cam), const CameraMode(p720));
      expect(lane.modeToOpen('other'), hd);
      expect(feed(at(5), 9), CameraAdvice.none);
      expect(logged, hasLength(1));
    });

    test('goes down again while that helps, and stays there', () {
      feed(at(5), 6);
      lane.opened(lane.modeToOpen(cam), cam);
      expect(lane.needsReopen, isFalse);
      expect(feed(at(10), 6), CameraAdvice.reopen);
      expect(lane.modeToOpen(cam), const CameraMode(p480));
      lane.opened(lane.modeToOpen(cam), cam);
      expect(feed(at(30), 6), CameraAdvice.none);
      expect(lane.modeToOpen(cam), const CameraMode(p480));
    });

    test('a smaller size that brings nothing was the light: never again', () {
      feed(at(7.5), 6);
      lane.opened(lane.modeToOpen(cam), cam);
      expect(feed(at(7.5), 6), CameraAdvice.none);
      expect(lane.modeToOpen(cam), hd, reason: 'the next start is full size');
      lane.opened(hd, cam);
      expect(feed(at(7.5), 20), CameraAdvice.none);
      expect(lane.modeToOpen(cam), hd);
    });

    test('a light switched off later is not the size', () {
      feed(at(30), 1);
      expect(feed(at(7), 20), CameraAdvice.none);
      expect(lane.modeToOpen(cam), hd);
    });

    test('15 fps in a dim room is no fault of the size', () {
      expect(feed(at(14.8), 20), CameraAdvice.none);
    });

    test('what our own ladder or processor slows is not the camera', () {
      expect(feed(at(5), 9, on: kCameraLadder[3]), CameraAdvice.none);
      expect(feed(at(5), 9, on: VideoRung.paused), CameraAdvice.none);
      expect(
          feed(const CameraReading(capturedFps: 5, limitedBy: 'cpu'), 2),
          CameraAdvice.none);
      expect(
          feed(const CameraReading(capturedFps: 9, limitedBy: 'bandwidth'), 9),
          CameraAdvice.none, reason: 'a slow uplink');
      expect(feed(at(0), 9), CameraAdvice.none, reason: 'no frames yet');
      expect(feed(const CameraReading(), 9), CameraAdvice.none);
      expect(lane.modeToOpen(cam), hd);
    });

    test('the smallest size has nowhere to go', () {
      lane
        ..choose(const CameraMode(p480))
        ..opened(const CameraMode(p480), cam);
      expect(feed(at(5), 9), CameraAdvice.none);
    });

    test('a smaller choice below the limit is still the choice', () {
      feed(at(5), 6);
      lane.choose(const CameraMode(p480));
      expect(lane.modeToOpen(cam), const CameraMode(p480));
    });
  });

  test('the start rung is never above the start rate', () {
    for (final r in CameraResolution.values) {
      for (final f in CameraFrameRate.values) {
        for (final viewers in [1, 2, 3, 4, 9]) {
          final rung =
              cameraStartRung(cameraLadder(CameraMode(r, f), viewers: viewers));
          expect(rung.maxBitrateBps, kCameraStartBps);
        }
      }
    }
  });
}
