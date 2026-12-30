import 'dart:async';
import 'dart:io';
import 'dart:ui' as ui;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_preview_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/rust/frb_generated.dart';
import 'package:hollow/src/ui/call/call_actions.dart';
import 'package:hollow/src/ui/call/call_stage_bar.dart';
import 'package:hollow/src/ui/call/camera_blur_control.dart';
import 'package:hollow/src/ui/components/hollow_button.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/camera_blur_rows.dart';

import '../helpers/app_fonts.dart';
import '../helpers/blur_screens.dart';
import '../helpers/fake_blur.dart';
import '../helpers/vc_pair.dart';

/// Every surface of the background blur (#31), a drawn figure standing in for
/// the camera's picture.
///
/// Output: $HOLLOW_SHOT_DIR/camera_blur, else
/// build/ui_screenshots/camera_blur.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final outDir =
      '${Platform.environment['HOLLOW_SHOT_DIR'] ?? '${Directory.current.path}/build/ui_screenshots'}/camera_blur';
  final api = BlurApi();

  setUpAll(() async {
    RustLib.initMock(api: api);
    await loadAppFonts();
  });
  setUp(() {
    api.rows.clear();
    CameraLane.debugStaysOpen = false;
    mockCameraWithBlur();
  });
  tearDown(() {
    debugAudioVideoOnPhone = null;
    CameraLane.debugStaysOpen = null;
  });

  void figure(Canvas canvas, Rect r) => canvas
    ..save()
    ..clipRect(r)
    ..drawRect(
      r,
      Paint()
        ..shader = ui.Gradient.linear(r.topLeft, r.bottomRight, const [
          Color(0xFF5B6E8C),
          Color(0xFFB08D6E),
        ]),
    )
    ..drawOval(
      Rect.fromCenter(
        center: r.center + Offset(0, r.height * 0.55),
        width: r.shortestSide * 1.0,
        height: r.height * 0.8,
      ),
      Paint()..color = const Color(0xFF39424F),
    )
    ..drawCircle(
      r.center - Offset(0, r.height * 0.05),
      r.shortestSide * 0.2,
      Paint()..color = const Color(0xFFD9A98B),
    )
    ..restore();

  /// Puts the figure into every video's own place among the layers, so what the
  /// app draws over a picture is over it here too, and its corners are cut.
  void fillVideos(Layer? layer) {
    if (layer is! ContainerLayer) return;
    for (var child = layer.firstChild; child != null;) {
      final next = child.nextSibling;
      if (child is TextureLayer) {
        final rest = <Layer>[];
        for (var l = next; l != null; l = l.nextSibling) {
          rest.add(l);
        }
        for (final l in rest) {
          l.remove();
        }
        final recorder = ui.PictureRecorder();
        figure(Canvas(recorder), child.rect);
        layer.append(
          PictureLayer(child.rect)..picture = recorder.endRecording(),
        );
        rest.forEach(layer.append);
      } else {
        fillVideos(child);
      }
      child = next;
    }
  }

  Future<void> shoot(
    WidgetTester tester,
    String name, {
    double ratio = 1,
  }) async {
    final boundary = tester.renderObject<RenderRepaintBoundary>(
      find.byKey(blurShotKey),
    );
    // ignore: invalid_use_of_protected_member
    fillVideos(boundary.debugLayer);
    await tester.runAsync(() async {
      final image = await boundary.toImage(pixelRatio: ratio);
      final data = await image.toByteData(format: ui.ImageByteFormat.png);
      File('$outDir/$name.png')
        ..parent.createSync(recursive: true)
        ..writeAsBytesSync(data!.buffer.asUint8List());
    });
  }

  Future<void> leave(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 6));
    debugDefaultTargetPlatformOverride = null;
  }

  Future<void> settings(
    WidgetTester tester,
    String name, {
    required bool phone,
    required Size size,
    bool light = false,
    double textScale = 1,
    bool camera = true,
    bool opening = false,
    CallState? call,
    int trouble = 0,
    String? info,
  }) async {
    api.rows['camera_blur'] = 'true';
    final c = await pumpBlurScreen(
      tester,
      audioSettings(phone: phone),
      on: phone ? TargetPlatform.iOS : TargetPlatform.windows,
      size: size,
      light: light,
      textScale: textScale,
    );
    if (call != null) {
      (c.read(callProvider.notifier) as IdleCall).state = call;
      await settleBlur(tester);
    }
    if (opening) beforeCamera = (_) => Completer<void>().future;
    if (camera) {
      await Scrollable.ensureVisible(
        tester.element(find.byType(CameraCheckRow)),
      );
      await settleBlur(tester);
      await tester.tap(find.widgetWithText(HollowButton, 'Turn on'));
      await settleBlur(tester);
    }
    if (camera && !opening) {
      final wide = phone ? const (720.0, 1280.0) : const (1280.0, 720.0);
      c.read(cameraPreviewProvider).renderer!.value = RTCVideoValue(
        width: wide.$1,
        height: wide.$2,
        renderVideo: true,
      );
      fakeBlur.only
        ..sent = 30
        ..trouble = trouble;
      await tester.pump(const Duration(seconds: 1));
      await settleBlur(tester);
    }
    await Scrollable.ensureVisible(
      tester.element(find.byType(CameraBlurRow)),
      alignment: 0.3,
    );
    await settleBlur(tester);
    if (info != null) {
      await tester.tap(find.bySemanticsLabel('About $info'));
      await settleBlur(tester);
    }
    expect(tester.takeException(), isNull);
    await shoot(tester, name, ratio: phone ? 2 : 1);
    await leave(tester);
  }

  const computer = Size(1200, 800);
  const phone = Size(390, 844);

  for (final light in [false, true]) {
    final theme = light ? 'light' : 'dark';
    testWidgets('settings on a computer, $theme', (tester) async {
      await settings(
        tester,
        'settings_computer_$theme',
        phone: false,
        size: computer,
        light: light,
      );
    });
    testWidgets('settings on a phone, $theme', (tester) async {
      await settings(
        tester,
        'settings_phone_$theme',
        phone: true,
        size: phone,
        light: light,
      );
    });
    testWidgets('the i on a computer, $theme', (tester) async {
      await settings(
        tester,
        'info_computer_$theme',
        phone: false,
        size: computer,
        light: light,
        camera: false,
        info: 'Blur background',
      );
    });
    testWidgets('the i on a phone, $theme', (tester) async {
      await settings(
        tester,
        'info_phone_$theme',
        phone: true,
        size: phone,
        light: light,
        camera: false,
        info: 'Blur background',
      );
    });

    testWidgets('the More menu, $theme', (tester) async {
      final c = await pumpBlurScreen(
        tester,
        callBar(),
        on: TargetPlatform.windows,
        size: const Size(800, 500),
        light: light,
      );
      await c.read(cameraBlurSupportedProvider.future);
      Future<void> menu(String name) async {
        await tester.tap(
          find.byWidgetPredicate(
            (w) => w is CallToggleButton && w.label == 'More',
          ),
        );
        await settleBlur(tester);
        await shoot(tester, 'menu_${name}_$theme');
      }

      showLive(c, const CameraBlurLive(on: false));
      await menu('off');
      await tester.tap(find.text('Blur background'));
      await settleBlur(tester);
      await menu('working');
      showLive(c, const CameraBlurLive(on: true));
      await settleBlur(tester);
      await shoot(tester, 'menu_on_$theme');
      await leave(tester);
    });

    for (final (name, now, chosen, peerCamera, scale) in [
      // No blur on the native side: the screen as it was.
      ('before', null, false, true, 1.0),
      ('off', const CameraBlurLive(on: false), false, true, 1.0),
      (
        'working',
        const CameraBlurLive(on: false, working: true),
        true,
        true,
        1.0,
      ),
      ('on', const CameraBlurLive(on: true), true, true, 1.0),
      (
        'all_blurred',
        const CameraBlurLive(on: true, trouble: CameraBlurTrouble.tooSlow),
        true,
        true,
        1.0,
      ),
      (
        'all_blurred_text2',
        const CameraBlurLive(on: true, trouble: CameraBlurTrouble.tooSlow),
        true,
        true,
        2.0,
      ),
      ('alone', const CameraBlurLive(on: true), true, false, 1.0),
    ]) {
      testWidgets('a phone call, blur $name, $theme', (tester) async {
        api.rows['camera_blur'] = '$chosen';
        if (now == null) fakeBlur.unknown = true;
        final mine = await pictureOf(tester, 720, 1280);
        final theirs = await pictureOf(tester, 1280, 720);
        final c = await pumpBlurScreen(
          tester,
          phoneCall(),
          on: TargetPlatform.android,
          size: phone,
          light: light,
          textScale: scale,
          call: () =>
              VideoCall(FakeVoice(mine, theirs), peerCamera: peerCamera),
        );
        c.read(cameraBlurLiveProvider.notifier).show('call', now);
        await settleBlur(tester);
        await shoot(tester, 'call_${name}_$theme', ratio: 2);
        await leave(tester);
      });
    }

    for (final (name, now) in [
      ('off', const CameraBlurLive(on: false)),
      ('working', const CameraBlurLive(on: false, working: true)),
      (
        'all_blurred',
        const CameraBlurLive(on: true, trouble: CameraBlurTrouble.noPerson),
      ),
    ]) {
      testWidgets('a phone room, blur $name, $theme', (tester) async {
        api.rows['camera_blur'] = 'true';
        final mine = await pictureOf(tester, 720, 1280);
        final theirs = await pictureOf(tester, 1280, 720);
        final c = await pumpBlurScreen(
          tester,
          phoneRoom(mine, theirs),
          on: TargetPlatform.android,
          size: const Size(390, 420),
          light: light,
        );
        c.read(cameraBlurLiveProvider.notifier).show('call', now);
        await settleBlur(tester);
        await shoot(tester, 'room_${name}_$theme', ratio: 2);
        await leave(tester);
      });
    }

    testWidgets('the word after a press, $theme', (tester) async {
      final mine = await pictureOf(tester, 720, 1280);
      final theirs = await pictureOf(tester, 1280, 720);
      final c = await pumpBlurScreen(
        tester,
        phoneCall(),
        on: TargetPlatform.android,
        size: phone,
        light: light,
        call: () => VideoCall(FakeVoice(mine, theirs)),
      );
      showLive(c, const CameraBlurLive(on: false));
      await settleBlur(tester);
      await tester.tap(find.bySemanticsLabel('Turn on background blur'));
      showLive(c, const CameraBlurLive(on: true));
      await settleBlur(tester);
      await shoot(tester, 'call_word_$theme', ratio: 2);
      await leave(tester);
    });

    for (final problem in CameraBlurProblem.values) {
      testWidgets('the toast ${problem.name}, $theme', (tester) async {
        final mine = await pictureOf(tester, 720, 1280);
        final theirs = await pictureOf(tester, 1280, 720);
        final c = await pumpBlurScreen(
          tester,
          phoneCall(),
          on: TargetPlatform.android,
          size: phone,
          light: light,
          call: () => VideoCall(FakeVoice(mine, theirs)),
        );
        showLive(c, const CameraBlurLive(on: true));
        showCameraBlurNews(
          tester.element(find.byType(MobileOwnPicture).first),
          CameraBlurNews(problem),
        );
        await settleBlur(tester);
        await shoot(tester, 'toast_${problem.name}_$theme', ratio: 2);
        await leave(tester);
      });
    }

    testWidgets('the check while it opens, $theme', (tester) async {
      await settings(
        tester,
        'check_opening_computer_$theme',
        phone: false,
        size: computer,
        light: light,
        opening: true,
      );
      await settings(
        tester,
        'check_opening_phone_$theme',
        phone: true,
        size: phone,
        light: light,
        opening: true,
      );
    });
    testWidgets('the check during a call, $theme', (tester) async {
      for (final on in [false, true]) {
        await settings(
          tester,
          'check_in_call_${on ? 'on' : 'off'}_$theme',
          phone: true,
          size: phone,
          light: light,
          camera: false,
          call: CallState(status: CallStatus.active, isVideoEnabled: on),
        );
      }
    });

    for (final (name, size, scale) in [
      ('', const Size(800, 500), 1.0),
      ('phone_', phone, 1.0),
      ('phone_320_text2_', const Size(320, 700), 2.0),
    ]) {
      testWidgets('the question, $name$theme', (tester) async {
        api.rows['camera_blur'] = 'true';
        await pumpBlurScreen(
          tester,
          Scaffold(
            body: Builder(
              builder: (context) => HollowButton.ghost(
                onPressed: () => toggleCallCamera(context, dm: true),
                child: const Text('Camera'),
              ),
            ),
          ),
          on: name.isEmpty ? TargetPlatform.windows : TargetPlatform.iOS,
          size: size,
          textScale: scale,
          light: light,
          call: RefusedCall.new,
        );
        await tester.tap(find.text('Camera'));
        await settleBlur(tester);
        await shoot(
          tester,
          'question_$name$theme',
          ratio: name.isEmpty ? 1 : 2,
        );
        await leave(tester);
      });
    }
  }

  testWidgets('a narrow phone with text at 2', (tester) async {
    await settings(
      tester,
      'settings_phone_320_text2',
      phone: true,
      size: const Size(320, 844),
      textScale: 2,
      trouble: 1,
    );
  });
  testWidgets('a small window', (tester) async {
    await settings(
      tester,
      'settings_computer_480',
      phone: false,
      size: const Size(480, 700),
      trouble: 2,
    );
  });
}
