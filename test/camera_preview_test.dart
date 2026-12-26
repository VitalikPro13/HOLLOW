import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_preview.dart';
import 'package:hollow/src/core/services/camera_quality.dart';

import 'helpers/fake_blur.dart';
import 'helpers/vc_pair.dart';

/// The camera check in Settings, without a screen: it is never left waiting.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUp(mockNativeMic);

  CameraPreview preview({
    Future<String?> Function()? device,
    Future<CameraMode> Function()? mode,
  }) {
    final p = CameraPreview(
      deviceFor: device ?? () async => null,
      modeFor: mode ?? () async => const CameraMode(CameraResolution.p720),
      blurFor: () async => false,
      onBlur: (_) {},
      onProblem: (_) {},
    );
    addTearDown(p.dispose);
    return p;
  }

  test('a chosen device that cannot be read is the default one', () async {
    final p = preview(device: () async => throw 'Message store is not open');
    expect(await p.open().catchError((_) => false), isTrue);
    expect(p.state, CameraPreviewState.open);
    expect(cameraSteps(), ['open 1280x720@30 user']);
  });

  test('anything that goes wrong leaves it closed, without a camera', () async {
    final p = preview(mode: () async => throw 'no answer');
    expect(await p.open().catchError((_) => false), isFalse);
    expect(p.state, CameraPreviewState.closed);
    expect(openCameras(), isEmpty);
    expect(fakeBlur.asked, isEmpty);
  });
}
