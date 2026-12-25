import 'package:flutter/foundation.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/rust/frb_generated.dart';

/// The saved camera choice: this device's own, 1080p on a computer and 720p on
/// a phone until the person picks, at 30 frames everywhere.
void main() {
  final api = _Api();
  setUpAll(() => RustLib.initMock(api: api));
  setUp(() => api
    ..rows.clear()
    ..failing = false);
  tearDown(() => debugDefaultTargetPlatformOverride = null);

  ProviderContainer open() {
    final c = ProviderContainer();
    addTearDown(c.dispose);
    return c;
  }

  for (final (platform, expected) in [
    (TargetPlatform.windows, CameraResolution.p1080),
    (TargetPlatform.macOS, CameraResolution.p1080),
    (TargetPlatform.linux, CameraResolution.p1080),
    (TargetPlatform.iOS, CameraResolution.p720),
    (TargetPlatform.android, CameraResolution.p720),
  ]) {
    test('${platform.name} starts at ${expected.label}, 30 fps', () async {
      debugDefaultTargetPlatformOverride = platform;
      final c = open();
      expect(await c.read(cameraResolutionProvider.future), expected);
      expect(await c.read(cameraFrameRateProvider.future),
          CameraFrameRate.fps30);
      expect(c.read(cameraModeProvider), CameraMode(expected));
    });

    test('${platform.name} keeps whatever was chosen, 1080p at 60 included',
        () async {
      debugDefaultTargetPlatformOverride = platform;
      api.rows
        ..['camera_resolution'] = '1080'
        ..['camera_frame_rate'] = '60';
      final c = open();
      await c.read(cameraResolutionProvider.future);
      await c.read(cameraFrameRateProvider.future);
      expect(
          c.read(cameraModeProvider),
          const CameraMode(
              CameraResolution.p1080, CameraFrameRate.fps60));
    });
  }

  test('a value this build does not know reads as the default', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    for (final odd in ['2160', '', 'p480']) {
      api.rows
        ..['camera_resolution'] = odd
        ..['camera_frame_rate'] = odd;
      final c = open();
      expect(await c.read(cameraResolutionProvider.future),
          CameraResolution.p1080);
      expect(await c.read(cameraFrameRateProvider.future),
          CameraFrameRate.fps30);
    }
  });

  test('a choice is saved, shown, and read back by the next start', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.iOS;
    final c = open();
    await c.read(cameraResolutionProvider.future);
    await c.read(cameraFrameRateProvider.future);
    await c
        .read(cameraResolutionProvider.notifier)
        .choose(CameraResolution.p1080);
    await c
        .read(cameraFrameRateProvider.notifier)
        .choose(CameraFrameRate.fps60);
    const picked = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);
    expect(api.rows, {'camera_resolution': '1080', 'camera_frame_rate': '60'});
    expect(c.read(cameraModeProvider), picked);

    final next = open();
    await next.read(cameraResolutionProvider.future);
    await next.read(cameraFrameRateProvider.future);
    expect(next.read(cameraModeProvider), picked);
  });

  test('a save that fails says so and keeps the old choice', () async {
    debugDefaultTargetPlatformOverride = TargetPlatform.windows;
    final c = open();
    await c.read(cameraResolutionProvider.future);
    await c.read(cameraFrameRateProvider.future);
    api.failing = true;
    await expectLater(
        c.read(cameraResolutionProvider.notifier).choose(CameraResolution.p480),
        throwsA(anything));
    await expectLater(
        c.read(cameraFrameRateProvider.notifier).choose(CameraFrameRate.fps60),
        throwsA(anything));
    expect(c.read(cameraModeProvider),
        const CameraMode(CameraResolution.p1080));
  });
}

class _Api implements RustLibApi {
  final rows = <String, String>{};
  bool failing = false;

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async =>
      rows[key];

  @override
  Future<void> crateApiStorageSaveSetting(
      {required String key, required String value}) async {
    if (failing) throw 'Message store is not open';
    rows[key] = value;
  }

  @override
  dynamic noSuchMethod(Invocation invocation) => super.noSuchMethod(invocation);
}
