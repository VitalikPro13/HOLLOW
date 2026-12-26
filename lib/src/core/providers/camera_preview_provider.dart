import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/widgets.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/providers/app_lock_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/camera_preview.dart';
import 'package:hollow/src/rust/api/network.dart' as network_api;

/// The camera check in Settings. It ends with its page, with a call or a room
/// (one camera cannot serve two), behind the app lock, and when a phone puts
/// the app away.
final cameraPreviewProvider =
    ChangeNotifierProvider.autoDispose<CameraPreview>((ref) {
  final blur = cameraBlurLines(ref);
  final preview = CameraPreview(
    deviceFor: () => ref.read(cameraDeviceProvider.future),
    modeFor: () => loadCameraMode(ref),
    blurFor: blur.saved,
    onBlur: blur.live,
    onProblem: blur.problem,
    log: (line) => network_api
        .logFromDart(message: '[HOLLOW-CAMERA] $line')
        .catchError((_) {}),
  );
  void closeWhen(bool closes) {
    if (closes) unawaited(preview.close().catchError((_) {}));
  }

  void reopen() {
    if (preview.state != CameraPreviewState.closed) {
      unawaited(preview.open().catchError((_) => false));
    }
  }

  listenToCameraBlur(ref, preview.setBlur);
  ref.listen(callProvider.select((c) => c.status != CallStatus.idle),
      (_, inCall) => closeWhen(inCall));
  ref.listen(voiceChannelProvider.select((v) => v.isInVoiceChannel),
      (_, inRoom) => closeWhen(inRoom));
  ref.listen(appLockedProvider, (_, locked) => closeWhen(locked));
  ref.listen(cameraModeProvider, (prev, next) {
    if (prev != next) reopen();
  });
  ref.listen(cameraDeviceProvider, (prev, next) {
    if (prev?.valueOrNull != next.valueOrNull) reopen();
  });
  if (Platform.isAndroid || Platform.isIOS) {
    final life = AppLifecycleListener(onHide: () => closeWhen(true));
    ref.onDispose(life.dispose);
  }
  return preview;
});
