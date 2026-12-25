import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/rust/api/storage.dart' as storage_api;

const String kCameraResolutionKey = 'camera_resolution';
const String kCameraFrameRateKey = 'camera_frame_rate';

const CameraResolution kCameraResolutionComputerDefault =
    CameraResolution.p1080;

/// A phone encodes on its battery and sends over mobile data.
const CameraResolution kCameraResolutionPhoneDefault = CameraResolution.p720;

const CameraFrameRate kCameraFrameRateDefault = CameraFrameRate.fps30;

/// This device's resolution until the person picks one.
CameraResolution get cameraResolutionDefault =>
    defaultTargetPlatform == TargetPlatform.android ||
            defaultTargetPlatform == TargetPlatform.iOS
        ? kCameraResolutionPhoneDefault
        : kCameraResolutionComputerDefault;

/// The size our camera is asked for. Local to this device.
final cameraResolutionProvider =
    AsyncNotifierProvider<CameraResolutionNotifier, CameraResolution>(
        CameraResolutionNotifier.new);

class CameraResolutionNotifier extends AsyncNotifier<CameraResolution> {
  @override
  Future<CameraResolution> build() async =>
      CameraResolution.fromKey(
          await storage_api.loadSetting(key: kCameraResolutionKey)) ??
      cameraResolutionDefault;

  /// Rethrows on a persistence failure; call sites show it.
  Future<void> choose(CameraResolution value) async {
    await storage_api.saveSetting(key: kCameraResolutionKey, value: value.key);
    state = AsyncData(value);
  }
}

/// The frame rate our camera is asked for. Local to this device.
final cameraFrameRateProvider =
    AsyncNotifierProvider<CameraFrameRateNotifier, CameraFrameRate>(
        CameraFrameRateNotifier.new);

class CameraFrameRateNotifier extends AsyncNotifier<CameraFrameRate> {
  @override
  Future<CameraFrameRate> build() async =>
      CameraFrameRate.fromKey(
          await storage_api.loadSetting(key: kCameraFrameRateKey)) ??
      kCameraFrameRateDefault;

  /// Rethrows on a persistence failure; call sites show it.
  Future<void> choose(CameraFrameRate value) async {
    await storage_api.saveSetting(key: kCameraFrameRateKey, value: value.key);
    state = AsyncData(value);
  }
}

/// Both choices as one mode. While a stored value is still loading this holds
/// the default, so a capture awaits the two futures first.
final cameraModeProvider = Provider<CameraMode>((ref) => CameraMode(
      ref.watch(cameraResolutionProvider).valueOrNull ??
          cameraResolutionDefault,
      ref.watch(cameraFrameRateProvider).valueOrNull ??
          kCameraFrameRateDefault,
    ));

/// The saved choice, for a capture about to start.
///
/// Reads again after a failure: a read made before the message store opened
/// would otherwise leave this device on the defaults for good.
Future<CameraMode> loadCameraMode(Ref ref) async {
  Future<T> saved<T>(
      ProviderBase<AsyncValue<T>> value, Refreshable<Future<T>> next, T other) async {
    for (var tries = 0; tries < 2; tries++) {
      if (ref.read(value).hasError) ref.invalidate(value);
      try {
        return await ref.read(next);
      } catch (_) {}
    }
    return other;
  }

  return CameraMode(
    await saved(cameraResolutionProvider, cameraResolutionProvider.future,
        cameraResolutionDefault),
    await saved(cameraFrameRateProvider, cameraFrameRateProvider.future,
        kCameraFrameRateDefault),
  );
}
