/// What a person asked their camera for, and what that means on the wire: the
/// capture constraints and the ladder of pictures to send.
///
/// Pure: no camera and no settings store. The call services own the capture,
/// `camera_quality_provider.dart` the saved choice.
library;

import 'dart:math' as math;

import 'package:flutter/foundation.dart';

import 'video_quality_ladder.dart';

/// Fixed choices, never the camera's own list: libwebrtc's wrapper cannot list
/// a camera's modes on Windows and Linux. Every platform opens the camera's
/// nearest mode, so asking for more than it has is harmless.
enum CameraResolution {
  p480('480', '480p', 640, 480),
  p720('720', '720p', 1280, 720),
  p1080('1080', '1080p', 1920, 1080);

  const CameraResolution(this.key, this.label, this.width, this.height);

  /// The stored value.
  final String key;
  final String label;
  final int width;
  final int height;

  /// Null for a value this build does not know.
  static CameraResolution? fromKey(String? key) =>
      values.where((r) => r.key == key).firstOrNull;
}

enum CameraFrameRate {
  fps30('30', '30 fps', 30),
  fps60('60', '60 fps', 60);

  const CameraFrameRate(this.key, this.label, this.fps);

  /// The stored value.
  final String key;
  final String label;
  final int fps;

  /// Null for a value this build does not know.
  static CameraFrameRate? fromKey(String? key) =>
      values.where((r) => r.key == key).firstOrNull;
}

/// A camera choice: size and frame rate.
@immutable
class CameraMode {
  const CameraMode(this.resolution,
      [this.frameRate = CameraFrameRate.fps30]);

  final CameraResolution resolution;
  final CameraFrameRate frameRate;

  @override
  bool operator ==(Object other) =>
      other is CameraMode &&
      other.resolution == resolution &&
      other.frameRate == frameRate;

  @override
  int get hashCode => Object.hash(resolution, frameRate);

  @override
  String toString() => '${resolution.label}${frameRate.fps}';
}

/// Where every camera sender starts, the top rate calls had before the choice
/// existed: a weak uplink is never hit with a 1080p picture first.
const int kCameraStartBps = 700000;

/// The most our camera may cost at the top of its ladder, all viewers
/// together. 60 fps goes first when a room would pass it.
const int kCameraRoomUploadBps = 4500000;

/// The `video` part of a getUserMedia call for [mode]. A new map each time:
/// the caller adds the device or the facing. [maxFps] holds the rate lower than
/// the mode's.
Map<String, dynamic> cameraCaptureConstraints(CameraMode mode, {int? maxFps}) =>
    {
      'width': {'ideal': mode.resolution.width},
      'height': {'ideal': mode.resolution.height},
      'frameRate': {
        'ideal': math.min(mode.frameRate.fps, maxFps ?? mode.frameRate.fps)
      },
    };

/// The lines of a captured frame: its short side, so a phone held upright
/// (720x1280) counts as 720.
int cameraLines(int width, int height) => math.min(width, height);

/// The rungs above [kCameraLadder], which stays the lower part of every ladder.
const _largeTiers = [
  (lines: 1080, bps: 2500000, label: 'Large'),
  (lines: 720, bps: 1500000, label: 'Medium'),
];

/// The picture heights of [kCameraLadder]'s rungs, from its 480 lines.
const _smallHeights = [480, 320, 240, 120];

/// Heights within a twentieth count as the same: a 1072 or 1088 line mode is
/// 1080p, and rescaling it would cost sharpness for nothing.
const _sameSize = 1.05;

/// The long side over the short one of the 640x480 picture calls always sent.
const _oldAspect = 4 / 3;

/// The rungs our camera is sent on to each of [viewers] people, for a camera
/// that gave [capturedLines] (see [cameraLines]; null until the first frame,
/// then the chosen size stands in) in the shape [capturedAspect] (long side
/// over short; null = 16:9, as both bigger sizes are asked for).
///
/// Every viewer is an encode and an upload of its own, so more of them cap the
/// top: 720p for two or three, and from four on the picture calls always had.
/// [light] caps it so for fewer, on a computer that cannot keep up.
List<VideoRung> cameraLadder(CameraMode mode,
    {int viewers = 1,
    int? capturedLines,
    double? capturedAspect,
    bool light = false}) {
  final lines = capturedLines == null || capturedLines <= 0
      ? mode.resolution.height
      : capturedLines;
  final asBefore = light || viewers >= 4;
  final roomCap = asBefore
      ? 480
      : viewers >= 2
          ? 720
          : 1080;
  final cap = math.min(mode.resolution.height, roomCap);

  // A 16:9 picture of 480 lines has a third more pixels than 640x480: no more
  // to encode than before means fewer lines.
  final narrower = asBefore
      ? math.sqrt(math.max(1.0, (capturedAspect ?? 16 / 9) / _oldAspect))
      : 1.0;

  double scaleTo(int height) {
    final by = lines / height * narrower;
    return by < _sameSize ? 1.0 : by;
  }

  VideoRung rung(String label, int height, int bps, int fps) => VideoRung(
      label: label,
      scaleDownBy: scaleTo(height),
      maxBitrateBps: bps,
      maxFramerate: fps);

  final rungs = [
    for (final t in _largeTiers)
      if (t.lines <= cap && lines * _sameSize >= t.lines)
        rung(t.label, t.lines, t.bps, 30),
    // A camera with 480 lines or fewer keeps the old scales as they are.
    if (lines <= 480)
      ...kCameraLadder.where((r) => !r.isPaused)
    else
      for (final (i, height) in _smallHeights.indexed)
        rung(i == 0 && cap > 480 && lines * _sameSize >= 720
                ? 'Standard'
                : kCameraLadder[i].label,
            height, kCameraLadder[i].maxBitrateBps,
            kCameraLadder[i].maxFramerate),
    VideoRung.paused,
  ];

  // 60 fps is one rung on top, so the first step down gives up frames and
  // keeps the size.
  final top = rungs.first;
  final fastBps = top.maxBitrateBps * 3 ~/ 2;
  if (mode.frameRate == CameraFrameRate.fps60 &&
      !asBefore &&
      fastBps * viewers <= kCameraRoomUploadBps) {
    rungs.insert(
        0,
        VideoRung(
            label: '60 fps',
            scaleDownBy: top.scaleDownBy,
            maxBitrateBps: fastBps,
            maxFramerate: 60));
  }
  return rungs;
}

/// The most a camera leg through TURN is sent, 720p at 30: the relay carries
/// each of its bytes twice.
const kRelayedCameraTop = (bps: 1500000, fps: 30);

/// The part of [ladder] a leg through TURN may use.
List<VideoRung> relayedCameraLadder(List<VideoRung> ladder) => [
      for (final r in ladder)
        if (r.maxBitrateBps <= kRelayedCameraTop.bps &&
            r.maxFramerate <= kRelayedCameraTop.fps)
          r,
    ];

/// The rung every camera sender starts on (see [kCameraStartBps]).
VideoRung cameraStartRung(List<VideoRung> ladder) => ladder.firstWhere(
    (r) => r.maxBitrateBps <= kCameraStartBps,
    orElse: () => ladder.last);
