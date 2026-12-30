import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';

/// What a slow blur filter costs our camera: pictures a second first, one step
/// at a time, and nothing it shrinks is remembered as the camera's own size.
void main() {
  const p720 = CameraMode(CameraResolution.p720);
  const p1080 = CameraMode(CameraResolution.p1080);
  const p1080f60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);

  late CameraLane lane;
  setUp(() {
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    CameraLane.debugFiltersBeforeCap = false;
  });
  tearDown(() {
    CameraLane.debugStaysOpen = null;
    CameraLane.debugFiltersBeforeCap = null;
  });

  void open(CameraMode mode) {
    lane = CameraLane()
      ..choose(mode)
      ..blurStarts()
      ..opened(mode, 'cam');
  }

  CameraAdvice blur(int level, double ms, {bool wants30 = false, int legs = 1}) =>
      lane.noteBlur(
          CameraBlurReading(
              on: true, level: level, msAverage: ms, wants30: wants30),
          viewers: legs);

  int fps() => lane.ladder().map((r) => r.maxFramerate).reduce(
      (a, b) => a > b ? a : b);

  test('a filter with time to spare changes nothing', () {
    open(p1080);
    final before = lane.ladder();
    for (var i = 0; i < 10; i++) {
      expect(blur(1, 12), CameraAdvice.none);
      expect(blur(2, 9), CameraAdvice.none);
    }
    expect(lane.ladder(), before);
  });

  test('a slow one is asked for 20, then 15, and no lower', () {
    open(p720);
    expect(blur(2, 14), CameraAdvice.ladder);
    expect(fps(), 20);
    for (var i = 1; i < CameraBlurPace.rateReadings; i++) {
      expect(blur(2, 20), CameraAdvice.none, reason: 'the new rate has to show');
    }
    expect(blur(2, 20), CameraAdvice.ladder);
    expect(fps(), 15);
    for (var i = 0; i < 10; i++) {
      expect(blur(2, 40), CameraAdvice.none);
    }
    expect(fps(), 15);
    // Sizes and bit rates stay; a rung that was slower already stays too.
    expect(lane.ladder().map((r) => (r.scaleDownBy, r.maxBitrateBps)),
        cameraLadder(p720).map((r) => (r.scaleDownBy, r.maxBitrateBps)));
    expect(lane.ladder().last, VideoRung.paused);
  });

  test('a rate that is enough is kept', () {
    open(p720);
    blur(2, 14);
    for (var i = 0; i < 10; i++) {
      expect(blur(2, 14), CameraAdvice.none);
    }
    expect(fps(), 20);
  });

  test('everything blurred asks at once, and once each time', () {
    open(p720);
    expect(blur(3, 2), CameraAdvice.ladder);
    expect(fps(), 20);
    expect(blur(3, 2), CameraAdvice.none);
    expect(blur(2, 5), CameraAdvice.none);
    expect(blur(3, 2), CameraAdvice.ladder);
    expect(fps(), 15);
    blur(2, 5);
    expect(blur(3, 2), CameraAdvice.none, reason: 'nothing left to give up');
  });

  test('at 60 it is 30 first, when the filter asks or shows it', () {
    open(p1080f60);
    expect(fps(), 60);
    expect(blur(1, 7), CameraAdvice.none);
    expect(blur(1, 7, wants30: true), CameraAdvice.ladder);
    expect(fps(), 30);
    expect(blur(1, 7, wants30: true), CameraAdvice.none);
    open(p1080f60);
    expect(blur(2, 7), CameraAdvice.ladder);
    expect(fps(), 30);
  });

  test('Apple slows the camera itself, as a camera nobody watches', () {
    for (final (apple, legs) in [(true, 1), (false, 0)]) {
      CameraLane.debugFiltersBeforeCap = apple;
      open(p720);
      expect(lane.captureFps, isNull);
      expect(blur(2, 14, legs: legs), CameraAdvice.reopen);
      expect(lane.captureFps, 20);
      expect(lane.needsReopen, isTrue);
      lane.opened(p720, 'cam', fps: 20);
      expect(lane.needsReopen, isFalse);
      expect(cameraCaptureConstraints(p720, maxFps: lane.captureFps)[
          'frameRate'], {'ideal': 20});
      expect(lane.blurOff(), CameraAdvice.reopen);
      expect(lane.captureFps, isNull);
      expect(lane.needsReopen, isTrue);
    }
  });

  test('blur off while the slower camera opens: it is opened again', () {
    CameraLane.debugFiltersBeforeCap = true;
    open(p720);
    expect(blur(2, 14), CameraAdvice.reopen);
    final asked = lane.captureFps;
    lane.closed();
    expect(lane.blurOff(), isNot(CameraAdvice.none));
    lane.opened(p720, 'cam', fps: asked);
    expect(lane.needsReopen, isTrue, reason: 'it stays at 20 without a reason');
  });

  test('a Linux camera is never opened again for it', () {
    CameraLane.debugStaysOpen = true;
    open(p720);
    expect(blur(2, 14, legs: 0), CameraAdvice.ladder);
    expect(lane.captureFps, isNull);
  });

  test('blur off gives the rate back, on again takes it at once', () {
    open(p720);
    expect(lane.blurOff(), CameraAdvice.none);
    blur(2, 14);
    expect(fps(), 20);
    expect(lane.blurOff(), CameraAdvice.ladder);
    expect(fps(), 30);
    expect(blur(1, 5), CameraAdvice.ladder);
    expect(fps(), 20);
    lane.callEnded();
    open(p720);
    expect(fps(), 30);
  });

  test('a picture the filter made smaller is not the camera\'s size', () {
    CameraReading size(int h) =>
        CameraReading(width: h * 16 ~/ 9, height: h, capturedFps: 30);
    open(p1080);
    final rungs = {'a': lane.ladder().first};
    blur(2, 9);
    lane.note('a', size(720), rungs);
    expect(lane.ladder(), cameraLadder(p1080, capturedLines: 720),
        reason: 'what is sent follows what is there');
    lane.closed();
    lane.opened(p1080, 'cam');
    expect(lane.ladder(), cameraLadder(p1080));
    // Without blur the camera's word counts.
    lane.blurOff();
    lane.note('a', size(720), rungs);
    lane.closed();
    lane.opened(p1080, 'cam');
    expect(lane.ladder(), cameraLadder(p1080, capturedLines: 720));
  });

  test('a slow filter is no slow camera', () {
    const slow = CameraReading(width: 1920, height: 1080, capturedFps: 8);
    CameraAdvice watch(int level) {
      CameraLane.debugForgetCameras();
      open(p1080);
      final rungs = {'a': cameraLadder(p1080).first};
      var worst = CameraAdvice.none;
      for (var i = 0; i < 12; i++) {
        blur(level, 1);
        final a = lane.note('a', slow, rungs);
        if (a.index > worst.index) worst = a;
      }
      return worst;
    }

    expect(watch(1), CameraAdvice.reopen);
    expect(watch(2), CameraAdvice.none);
  });
}
