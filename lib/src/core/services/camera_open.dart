/// THE way a camera is opened, for a call, a room and the preview alike.
/// `test/camera_open_guard_test.dart` keeps every other way out of lib/.
library;

import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/foundation.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';

import 'camera_blur.dart';
import 'camera_quality.dart';

/// [fps] = the frame rate it was held to, null for its mode's own.
typedef OpenedCamera = ({MediaStream stream, CameraMode mode, int? fps});

/// [noBlur] = there is no camera because it would not blur; who asked for it
/// knows what that means for the person ([CameraBlur.refused]).
typedef CameraOpening = ({OpenedCamera? camera, bool noBlur});

/// How long Linux leaves a closed camera alone. V4L2's capture thread is not
/// joined when it stops, and a camera opened under it aborts the process.
@visibleForTesting
Duration cameraReopenGap = const Duration(seconds: 2);

final _sinceClosed = Stopwatch();

/// Stops a capture nothing uses any more, whatever each step does.
Future<void> closeCameraCapture(CameraBlur blur, MediaStream stream) async {
  blur.released(stream);
  try {
    for (final track in stream.getTracks()) {
      await track.stop();
    }
  } catch (_) {}
  try {
    await stream.dispose();
  } catch (_) {}
  noteCameraClosed();
}

/// A camera was just closed some other way than [closeCameraCapture].
void noteCameraClosed() => _sinceClosed
  ..reset()
  ..start();

/// Opens the camera in the first of [modes] it takes, blurred when the person
/// wants that; none when it takes none, or [current] says nobody waits for it.
///
/// The answer is checked here, before anybody can put the track on a sender or
/// a screen. A camera that cannot blur is not tried again in another mode, and
/// never without blur: only the person's own press turns that off.
Future<CameraOpening> openCameraCapture({
  required CameraBlur blur,
  required List<CameraMode> modes,
  required bool Function() current,
  String? deviceId,
  bool front = true,
  int? maxFps,
  void Function(String line)? log,
}) async {
  const nothing = (camera: null, noBlur: false);
  if (Platform.isLinux && _sinceClosed.isRunning) {
    final left = cameraReopenGap - _sinceClosed.elapsed;
    if (left > Duration.zero) await Future<void>.delayed(left);
  }
  for (final mode in {...modes}) {
    if (!current()) return nothing;
    final asked = blur.wanted;
    final video = cameraCaptureConstraints(mode, maxFps: maxFps);
    // Always named: a camera opened without the key could never blur later.
    video['backgroundBlur'] = asked;
    // Native reads 'sourceId' in the optional array and ignores 'deviceId'.
    if (deviceId != null) {
      video['optional'] = [
        {'sourceId': deviceId}
      ];
    } else {
      video['facingMode'] = front ? 'user' : 'environment';
    }

    final MediaStream stream;
    try {
      stream = await navigator.mediaDevices
          .getUserMedia({'audio': false, 'video': video});
    } catch (e) {
      log?.call('Failed to capture camera at $mode: $e');
      if ('$e'.contains(kBlurUnavailable)) {
        return (camera: null, noBlur: current());
      }
      continue;
    }
    if (!current()) {
      log?.call('Freeing a camera nobody waited for');
      await closeCameraCapture(blur, stream);
      return nothing;
    }
    final track = stream.getVideoTracks().firstOrNull;
    if (track == null) {
      log?.call('Camera capture at $mode returned no video track');
      await closeCameraCapture(blur, stream);
      continue;
    }

    final blurred = _blurredBy(track);
    final works =
        (blurred || !asked) && await blur.take(track, inForce: blurred);
    if (works && current()) {
      log?.call('Camera open at ${_sizeOf(track)}, asked for $mode');
      return (
        camera: (stream: stream, mode: mode, fps: maxFps),
        noBlur: false
      );
    }
    await closeCameraCapture(blur, stream);
    if (works || !current()) return nothing;
    log?.call('The camera opened without its blur and was closed again');
    return (camera: null, noBlur: true);
  }
  return nothing;
}

/// What the platform says it gives; Apple and Android do.
String _sizeOf(MediaStreamTrack track) {
  try {
    final s = track.getSettings();
    return '${s['width']}x${s['height']}@${s['frameRate']}';
  } catch (_) {
    return 'an unknown size';
  }
}

/// Only a clear yes is one.
bool _blurredBy(MediaStreamTrack track) {
  try {
    return track.getSettings()['backgroundBlur'] == true;
  } catch (_) {
    return false;
  }
}
