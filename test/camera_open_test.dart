import 'dart:async';
import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_open.dart';
import 'package:hollow/src/core/services/camera_quality.dart';

import 'helpers/fake_blur.dart';
import 'helpers/vc_pair.dart';

/// The one door every camera is opened through (#31): with blur wanted, only a
/// camera that says it blurs gets past it, whatever native answers.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();

  const big = CameraMode(CameraResolution.p1080);
  const small = CameraMode(CameraResolution.p480);
  late CameraBlur blur;
  late List<CameraBlurProblem> problems;
  var current = true;

  setUp(() {
    mockNativeMic();
    problems = [];
    current = true;
    blur = CameraBlur(
      onLive: (_) {},
      onProblem: problems.add,
      onDead: (_) => fail('an unopened camera is nobody\'s to turn off'),
      onReading: (_) => false,
    );
  });

  Future<OpenedCamera?> open() async {
    final (:camera, :noBlur) = await openCameraCapture(
        blur: blur, modes: const [big, small], current: () => current);
    if (noBlur) blur.refused(CameraBlurProblem.notStarted);
    return camera;
  }

  void expectRefused(String when) {
    expect(openCameras(), isEmpty, reason: 'the camera light stayed on, $when');
    expect(problems, [CameraBlurProblem.notStarted], reason: when);
    expect(cameraSteps().where((s) => s.startsWith('open')), hasLength(1),
        reason: 'no second mode, $when');
    expect(fakeBlur.asked, [true], reason: 'never a clear capture, $when');
  }

  test('blur is always named, off too', () async {
    expect((await open())!.mode, big);
    await blur.choose(true);
    expect((await open())!.mode, big);
    expect(fakeBlur.asked, [false, true]);
  });

  test('a camera without blur is let through when blur is off', () async {
    fakeBlur.opensAs = (_) => null;
    expect(await open(), isNotNull);
    expect(problems, isEmpty);
  });

  test('Linux leaves a closed camera alone before it opens one again', () async {
    cameraReopenGap = const Duration(milliseconds: 300);
    addTearDown(() => cameraReopenGap = Duration.zero);
    final first = (await open())!;
    await closeCameraCapture(blur, first.stream);
    final second = open();
    await Future<void>.delayed(const Duration(milliseconds: 50));
    expect(openCameras(), isEmpty, reason: 'opened under its capture thread');
    expect(await second, isNotNull);
  }, skip: Platform.isLinux ? false : 'only V4L2 needs the gap');

  test('a refusal for want of blur is final', () async {
    await blur.choose(true);
    fakeBlur.refusesOpen = true;
    expect(await open(), isNull);
    expect(openCameras(), isEmpty);
    expect(problems, [CameraBlurProblem.notStarted]);
    expect(fakeBlur.asked, [true]);
  });

  for (final (name, answer) in <(String, Object?)>[
    ('nothing', null),
    ('no', false),
    ('text', 'true'),
    ('a number', 1),
  ]) {
    test('a camera that answers $name is closed', () async {
      await blur.choose(true);
      fakeBlur.opensAs = (_) => answer;
      expect(await open(), isNull);
      expectRefused('answered $name');
    });
  }

  test('any other refusal tries the next mode, blurred as well', () async {
    await blur.choose(true);
    beforeCamera = (asked) async {
      if (asked.contains('1920')) throw PlatformException(code: 'busy');
    };
    expect((await open())!.mode, small);
    expect(fakeBlur.asked, [true]);
    expect(fakeBlur.clear, isEmpty);
    expect(problems, isEmpty);
  });

  test('turned on while the camera opens: blurred before anybody has it',
      () async {
    final gate = Completer<void>();
    beforeCamera = (_) => gate.future;
    final opening = open();
    await pumpEventQueue();
    await blur.choose(true);
    gate.complete();
    expect(await opening, isNotNull);
    expect(fakeBlur.switches, ['on cam-0']);
    expect(fakeBlur.clear, isEmpty);
  });

  test('turned on while it opens, and the filter will not', () async {
    final gate = Completer<void>();
    beforeCamera = (_) => gate.future;
    fakeBlur.dead = true;
    final opening = open();
    await pumpEventQueue();
    await blur.choose(true);
    gate.complete();
    expect(await opening, isNull);
    expect(openCameras(), isEmpty);
    expect(problems, [CameraBlurProblem.notStarted]);
  });

  test('turned on and off again while it opens: as last pressed', () async {
    final gate = Completer<void>();
    beforeCamera = (_) => gate.future;
    final opening = open();
    await pumpEventQueue();
    await blur.choose(true);
    await blur.choose(false);
    gate.complete();
    expect(await opening, isNotNull);
    expect(fakeBlur.clear, ['cam-0']);
  });

  test('turned on while a switch is still being answered', () async {
    // Opened blurred although nobody asked: another track holds the filter on.
    fakeBlur.opensAs = (_) => true;
    final gate = Completer<void>();
    fakeBlur.beforeSwitch = (on) => on ? Future.value() : gate.future;
    final opening = open();
    await pumpEventQueue();
    expect(fakeBlur.switches, ['off cam-0']);
    final pressed = blur.choose(true);
    gate.complete();
    await pressed;
    expect(await opening, isNotNull);
    expect(fakeBlur.clear, isEmpty, reason: 'the last press decides');
  });

  test('a capture nobody waits for any more is freed, without a word',
      () async {
    await blur.choose(true);
    beforeCamera = (_) async => current = false;
    expect(await open(), isNull);
    expect(openCameras(), isEmpty);
    expect(problems, isEmpty);
  });

  test('a capture nobody waits for is freed before its filter is asked',
      () async {
    final gate = Completer<void>();
    beforeCamera = (_) => gate.future;
    // The light would stay on until native gave this up.
    fakeBlur.mute = true;
    final opening = open();
    await pumpEventQueue();
    await blur.choose(true);
    current = false;
    gate.complete();
    expect(await opening, isNull);
    expect(openCameras(), isEmpty);
    expect(fakeBlur.switches, isEmpty);
  });

  test('a saved choice that throws counts as on; none asked stays off',
      () async {
    await blur.refresh(null, starting: true);
    expect(blur.wanted, isFalse);
    await blur.refresh(() async => throw 'Message store is not open', starting: true);
    expect(blur.wanted, isTrue);
  });

  test('a press while the saved choice loads is the newer word', () async {
    final saved = Completer<bool>();
    final loading = blur.refresh(() => saved.future, starting: true);
    await blur.choose(true);
    saved.complete(false);
    await loading;
    expect(blur.wanted, isTrue);
  });
}
