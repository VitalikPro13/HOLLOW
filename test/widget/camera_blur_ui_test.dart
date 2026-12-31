import 'dart:async';
import 'dart:ui' as ui show CheckedState;

import 'package:flutter/foundation.dart';
import 'package:flutter/material.dart';
import 'package:flutter/rendering.dart' show RenderParagraph;
import 'package:flutter/services.dart';
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/age_gate.dart';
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
import 'package:hollow/src/ui/components/hollow_menu.dart';
import 'package:hollow/src/ui/components/hollow_spinner.dart';
import 'package:hollow/src/ui/components/hollow_toggle.dart';
import 'package:hollow/src/ui/settings/audio_section.dart';
import 'package:hollow/src/ui/settings/camera_blur_rows.dart';
import 'package:hollow/src/ui/settings/settings_kit.dart';
import 'package:hollow/src/ui/settings/settings_place.dart'
    show settingsSearchHits;

import '../helpers/app_fonts.dart';
import '../helpers/blur_screens.dart';
import '../helpers/fake_blur.dart';
import '../helpers/vc_pair.dart';

/// Background blur (#31) on the screen: the setting, the More menu, the button
/// on a phone's own picture and the camera check. "On" is shown only once
/// native said so, and off is always one press away.
void main() {
  final api = BlurApi();
  setUpAll(() async {
    RustLib.initMock(api: api);
    await loadAppFonts();
  });
  setUp(() {
    api
      ..rows.clear()
      ..failing = false;
    CameraLane.debugStaysOpen = false;
    mockCameraWithBlur();
  });
  tearDown(() {
    debugAudioVideoOnPhone = null;
    CameraLane.debugStaysOpen = null;
  });

  const computer = Size(1000, 2400);
  const phone = Size(390, 844);

  /// Ends a test with everything it opened closed again.
  Future<void> leave(WidgetTester tester) async {
    await tester.pumpWidget(const SizedBox());
    await tester.pump(const Duration(seconds: 6));
    debugDefaultTargetPlatformOverride = null;
    expect(tester.takeException(), isNull);
  }

  HollowToggle toggle(WidgetTester tester) => tester.widget(find.descendant(
      of: find.byType(CameraBlurRow), matching: find.byType(HollowToggle)));

  void live(ProviderContainer c, CameraBlurLive? now) => showLive(c, now);

  group('Settings', () {
    for (final (name, on, size) in [
      ('a computer', TargetPlatform.windows, computer),
      ('a phone', TargetPlatform.android, const Size(390, 2400)),
    ]) {
      testWidgets('$name has the switch, off until pressed, and keeps it',
          (tester) async {
        final c = await pumpBlurScreen(
            tester, audioSettings(phone: size.width < 600),
            on: on, size: size);
        expect(toggle(tester).value, isFalse);
        await tester.tap(find.descendant(
            of: find.byType(CameraBlurRow),
            matching: find.byType(HollowToggle)));
        await settleBlur(tester);
        expect(toggle(tester).value, isTrue);
        expect(blurChoice(c), isTrue);
        expect(api.rows['camera_blur'], 'true');
        await leave(tester);
      });
    }

    testWidgets('no switch where native does not know blur', (tester) async {
      fakeBlur.unknown = true;
      await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      expect(find.text('Blur background'), findsNothing);
      expect(find.text('Check your camera'), findsOneWidget);
      await leave(tester);
    });

    testWidgets('a computer without a camera has neither row', (tester) async {
      cameraSources = [];
      await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      expect(find.byType(CameraBlurRow), findsNothing);
      expect(find.byType(CameraCheckRow), findsNothing);
      await leave(tester);
    });

    testWidgets('a choice that will not save is in force, and says so',
        (tester) async {
      await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      api.failing = true;
      toggle(tester).onChanged!(true);
      await settleBlur(tester);
      expect(toggle(tester).value, isTrue);
      expect(find.textContaining('Message store'), findsNothing);
      expect(find.textContaining('save that setting'), findsOneWidget);
      await leave(tester);
    });

    testWidgets('while native answers it is working, never on', (tester) async {
      final c = await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      live(c, const CameraBlurLive(on: false));
      toggle(tester).onChanged!(true);
      await settleBlur(tester);
      expect(toggle(tester).value, isFalse);
      expect(
          find.descendant(
              of: find.byType(CameraBlurRow),
              matching: find.byType(HollowSpinner)),
          findsOneWidget);
      live(c, const CameraBlurLive(on: true));
      await settleBlur(tester);
      expect(toggle(tester).value, isTrue);
      expect(
          find.descendant(
              of: find.byType(CameraBlurRow),
              matching: find.byType(HollowSpinner)),
          findsNothing);
      await leave(tester);
    });

    testWidgets('a press while it is still turning on turns it off',
        (tester) async {
      final c = await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      live(c, const CameraBlurLive(on: false));
      final row = find.descendant(
          of: find.byType(CameraBlurRow), matching: find.byType(HollowToggle));
      await tester.tap(row);
      await settleBlur(tester);
      expect(blurChoice(c), isTrue);
      await tester.tap(row);
      await settleBlur(tester);
      expect(blurChoice(c), isFalse);
      await leave(tester);
    });

    testWidgets('it says what the blur can miss', (tester) async {
      await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      final row = tester.widget<SettingsRow>(find.ancestor(
          of: find.text('Blur background'), matching: find.byType(SettingsRow)));
      // What it lets through is a privacy matter, so never only behind the "i".
      for (final word in ['bits can show', 'when you move', 'stay sharp']) {
        expect(row.subtitle, contains(word));
        expect(row.info, isNot(contains(word)), reason: 'said twice');
      }
      for (final word in ['this device', 'smaller picture', 'everything']) {
        expect(row.info, contains(word));
      }
      expect(settingsSearchHits('blur', AgeGateMode.desktop).map((e) => e.label),
          contains('Blur background'));
      expect(settingsSearchHits('preview', AgeGateMode.desktop).map((e) => e.label),
          contains('Check your camera'));
      await leave(tester);
    });

    testWidgets('no word breaks on a narrow phone with large text',
        (tester) async {
      await pumpBlurScreen(tester, audioSettings(phone: true),
          on: TargetPlatform.android,
          size: const Size(320, 6000),
          textScale: 2);
      for (final (title, word) in [
        ('Blur background', 'background'),
        ('Check your camera', 'camera'),
      ]) {
        final text = tester.renderObject<RenderParagraph>(find.descendant(
            of: find.text(title), matching: find.byType(RichText)));
        final at = title.indexOf(word);
        expect(
            text.getBoxesForSelection(TextSelection(
                baseOffset: at, extentOffset: at + word.length)),
            hasLength(1),
            reason: '"$word" is on two lines');
      }
      expect(tester.getTopLeft(find.text('Turn on')).dx, lessThan(160),
          reason: 'the button has a line of its own');
      await leave(tester);
    });

    testWidgets('why everything is blurred is never said twice at once',
        (tester) async {
      const news = CameraBlurNews(CameraBlurProblem.tooSlow);
      final words = cameraBlurProblemText(CameraBlurProblem.tooSlow);
      final c = await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      live(c, const CameraBlurLive(
          on: true, trouble: CameraBlurTrouble.tooSlow));
      showCameraBlurNews(tester.element(find.byType(CameraCheckRow)), news);
      await settleBlur(tester);
      expect(find.text(words), findsOneWidget);
      // A camera that goes off is told here too.
      showCameraBlurNews(tester.element(find.byType(CameraCheckRow)),
          const CameraBlurNews(CameraBlurProblem.stopped));
      await settleBlur(tester);
      expect(find.text(cameraBlurProblemText(CameraBlurProblem.stopped)),
          findsOneWidget);
      await tester.pump(const Duration(seconds: 6));
      // Away from the setting the toast is the only one to say it.
      unawaited(blurNavKey.currentState!.pushReplacement(PageRouteBuilder<void>(
          pageBuilder: (_, _, _) => const SizedBox(key: Key('away')))));
      await settleBlur(tester);
      showCameraBlurNews(tester.element(find.byKey(const Key('away'))), news);
      await settleBlur(tester);
      expect(find.text(words), findsOneWidget);
      await leave(tester);
    });
  });

  group('the camera check', () {
    Finder button(String word) => find.widgetWithText(HollowButton, word);

    Future<ProviderContainer> open(WidgetTester tester,
        {bool blurred = false}) async {
      if (blurred) api.rows['camera_blur'] = 'true';
      CameraBlur.debugNow = () => Duration(
          microseconds: tester.binding.clock.now().microsecondsSinceEpoch);
      addTearDown(() => CameraBlur.debugNow = null);
      final c = await pumpBlurScreen(tester, audioSettings(phone: false),
          on: TargetPlatform.windows, size: computer);
      await tester.tap(button('Turn on'));
      await settleBlur(tester);
      return c;
    }

    testWidgets('opens as a call would, and closes', (tester) async {
      api.rows['camera_resolution'] = '720';
      await open(tester, blurred: true);
      expect(cameraSteps(), ['open 1280x720@30 cam-1']);
      expect(fakeBlur.asked, [true]);
      expect(openCameras(), hasLength(1));
      await tester.tap(button('Turn off'));
      await settleBlur(tester);
      expect(openCameras(), isEmpty);
      expect(button('Turn on'), findsOneWidget);
      await leave(tester);
    });

    testWidgets('takes the switch at once', (tester) async {
      await open(tester);
      expect(fakeBlur.clear, hasLength(1));
      toggle(tester).onChanged!(true);
      await settleBlur(tester);
      expect(fakeBlur.clear, isEmpty);
      expect(cameraSteps(), hasLength(1), reason: 'the camera ran on');
      expect(toggle(tester).value, isTrue);
      toggle(tester).onChanged!(false);
      await settleBlur(tester);
      expect(fakeBlur.clear, hasLength(1));
      await leave(tester);
    });

    testWidgets('leaving the page closes it', (tester) async {
      final c = await open(tester, blurred: true);
      expect(openCameras(), hasLength(1));
      await tester.pumpWidget(UncontrolledProviderScope(
          container: c, child: const SizedBox()));
      await settleBlur(tester);
      expect(openCameras(), isEmpty);
      expect(c.read(cameraBlurLiveProvider), isNull);
      await leave(tester);
    });

    testWidgets('a call closes it, and it stays closed', (tester) async {
      final c = await open(tester);
      (c.read(callProvider.notifier) as IdleCall).state =
          const CallState(status: CallStatus.ringing);
      await settleBlur(tester);
      expect(openCameras(), isEmpty);
      expect(tester.widget<HollowButton>(button('Turn on')).onPressed, isNull);
      expect(find.textContaining('Not during a call'), findsOneWidget,
          reason: 'the camera is off, there is no picture in the call');
      (c.read(callProvider.notifier) as IdleCall).state =
          const CallState(status: CallStatus.active, isVideoEnabled: true);
      await settleBlur(tester);
      expect(find.textContaining('already shows this'), findsOneWidget);
      await leave(tester);
    });

    for (final (name, phoneSize, picture) in [
      ('a computer', false, const Size(1280, 720)),
      ('a computer with a square camera', false, const Size(640, 480)),
      ('a phone', true, const Size(720, 1280)),
    ]) {
      testWidgets('on $name nothing moves when the picture comes',
          (tester) async {
        final c = await pumpBlurScreen(tester, audioSettings(phone: phoneSize),
            on: phoneSize ? TargetPlatform.android : TargetPlatform.windows,
            size: phoneSize ? const Size(390, 2400) : computer);
        await tester.tap(button('Turn on'));
        await settleBlur(tester);
        Rect picBox() => tester.getRect(find.descendant(
            of: find.byType(CameraCheckRow),
            matching: find.byType(AspectRatio)));
        double bottom() =>
            tester.getRect(find.byType(CameraCheckRow)).bottom;
        final before = bottom();
        c.read(cameraPreviewProvider).renderer!.value = RTCVideoValue(
            width: picture.width, height: picture.height, renderVideo: true);
        await settleBlur(tester);
        expect(bottom(), before);
        final row = tester.getRect(find.byType(CameraCheckRow));
        expect(picBox().left, row.left);
        expect(picBox().height, lessThanOrEqualTo(405));
        expect(picBox().size.aspectRatio,
            closeTo(picture.width / picture.height, 0.01));
        if (name == 'a computer') {
          expect(picBox().right, closeTo(row.right, 1),
              reason: 'a wide picture fills the column');
        }
        await leave(tester);
      });
    }

    testWidgets('a camera that will not blur stays off and says why',
        (tester) async {
      fakeBlur.refusesOpen = true;
      await open(tester, blurred: true);
      expect(openCameras(), isEmpty);
      expect(find.text(cameraBlurProblemText(CameraBlurProblem.notStarted)),
          findsOneWidget);
      expect(button('Turn on'), findsOneWidget);
      await leave(tester);
    });

    testWidgets('no camera says so', (tester) async {
      beforeCamera = (_) async => throw PlatformException(code: 'none');
      await open(tester);
      expect(find.text('No camera found, or another app is using it'),
          findsOneWidget);
      await leave(tester);
    });

    testWidgets('closed while it opens leaves no camera behind',
        (tester) async {
      final gate = Completer<void>();
      beforeCamera = (_) => gate.future;
      await open(tester);
      await tester.tap(button('Turn off'));
      await tester.pump();
      gate.complete();
      await settleBlur(tester);
      expect(openCameras(), isEmpty);
      expect(button('Turn on'), findsOneWidget);
      await leave(tester);
    });

    testWidgets('a filter that dies closes it', (tester) async {
      final c = await open(tester, blurred: true);
      final dying = fakeBlur.only..msSinceSent = 3000;
      for (var i = 0; i < 4; i++) {
        dying.held += 30;
        await tester.pump(const Duration(seconds: 1));
      }
      await settleBlur(tester);
      expect(openCameras(), isEmpty);
      expect(c.read(cameraBlurNewsProvider)!.problem,
          CameraBlurProblem.stopped);
      await leave(tester);
    });

    testWidgets('a slow filter gets a slower camera before all is blurred',
        (tester) async {
      await open(tester, blurred: true);
      fakeBlur.only
        ..level = 2
        ..msAverage = 16
        ..sent = 30;
      await tester.pump(const Duration(seconds: 1));
      await settleBlur(tester);
      expect(cameraSteps().last, contains('@20'));
      expect(openCameras(), hasLength(1));
      await leave(tester);
    });
  });

  group('the More menu', () {
    Future<ProviderContainer> open(WidgetTester tester) async {
      final c = await pumpBlurScreen(tester, callBar(),
          on: TargetPlatform.windows, size: const Size(1200, 800));
      await c.read(cameraBlurSupportedProvider.future);
      await tester.tap(find.byWidgetPredicate(
          (w) => w is CallToggleButton && w.label == 'More'));
      await settleBlur(tester);
      return c;
    }

    testWidgets('switches the blur, camera on or off', (tester) async {
      final c = await open(tester);
      final item = tester.getRect(find.text('Blur background'));
      expect(item.bottom,
          lessThanOrEqualTo(
              tester.getRect(find.text('Audio and video settings')).top));
      await tester.tap(find.text('Blur background'));
      await settleBlur(tester);
      expect(blurChoice(c), isTrue);
      expect(api.rows['camera_blur'], 'true');
      await leave(tester);
    });

    testWidgets('has the check only once native said on', (tester) async {
      final c = await open(tester);
      HollowMenuItem item() => cameraBlurMenuItem(
          blurNavKey.currentContext!, c.read(cameraBlurViewProvider))!;
      live(c, const CameraBlurLive(on: false));
      await tester.tap(find.text('Blur background'));
      await settleBlur(tester);
      expect((item().isChecked, item().trailing), (false, 'Turning on'));
      live(c, const CameraBlurLive(on: true));
      expect((item().isChecked, item().trailing), (true, null));
      await leave(tester);
    });

    testWidgets('a row with the check says so to a screen reader',
        (tester) async {
      final semantics = tester.ensureSemantics();
      final c = await pumpBlurScreen(tester, callBar(),
          on: TargetPlatform.windows, size: const Size(1200, 800));
      await c.read(cameraBlurSupportedProvider.future);
      live(c, const CameraBlurLive(on: true));
      await tester.tap(find.byWidgetPredicate(
          (w) => w is CallToggleButton && w.label == 'More'));
      await settleBlur(tester);
      expect(
          tester.getSemantics(find.text('Blur background')),
          matchesSemantics(
              label: 'Blur background',
              hasCheckedState: true,
              isChecked: true,
              isButton: true,
              isFocusable: true,
              hasEnabledState: true,
              isEnabled: true,
              hasTapAction: true,
              hasFocusAction: true));
      expect(
          tester
              .getSemantics(find.text('Audio and video settings'))
              .flagsCollection
              .isChecked,
          ui.CheckedState.none,
          reason: 'no switch, no state');
      semantics.dispose();
      await leave(tester);
    });
  });

  group('a phone\'s own picture', () {
    Future<ProviderContainer> show(WidgetTester tester,
        {bool peerCamera = true}) async {
      final mine = await pictureOf(tester, 720, 1280);
      final theirs = await pictureOf(tester, 1280, 720);
      return pumpBlurScreen(tester, phoneCall(),
          on: TargetPlatform.android,
          size: phone,
          call: () =>
              VideoCall(FakeVoice(mine, theirs), peerCamera: peerCamera));
    }

    Finder labelled(String label) => find.bySemanticsLabel(label);

    for (final peerCamera in [true, false]) {
      testWidgets(
          'carries the switch, ${peerCamera ? 'small' : 'large'} as it is',
          (tester) async {
        final c = await show(tester, peerCamera: peerCamera);
        live(c, const CameraBlurLive(on: false));
        await settleBlur(tester);
        final button = labelled('Turn on background blur');
        expect(button, findsOneWidget);
        expect(tester.getSize(button).shortestSide, greaterThanOrEqualTo(44));
        await tester.tap(button);
        await settleBlur(tester);
        expect(blurChoice(c), isTrue);
        expect(labelled('Turning on background blur'), findsOneWidget);
        expect(labelled('Turn off background blur'), findsNothing);
        live(c, const CameraBlurLive(on: true));
        await settleBlur(tester);
        await tester.tap(labelled('Turn off background blur'));
        await settleBlur(tester);
        expect(blurChoice(c), isFalse);
        await leave(tester);
      });
    }

    testWidgets('says "Blur on" and "Blur off" once native answered',
        (tester) async {
      final c = await show(tester);
      live(c, const CameraBlurLive(on: false));
      await settleBlur(tester);
      expect(find.textContaining('Blur o'), findsNothing);
      await tester.tap(labelled('Turn on background blur'));
      await settleBlur(tester);
      expect(find.text('Blur on'), findsNothing, reason: 'not yet');
      live(c, const CameraBlurLive(on: true));
      await tester.pump();
      await tester.pump(const Duration(milliseconds: 1900));
      expect(find.text('Blur on'), findsOneWidget);
      await tester.pump(const Duration(milliseconds: 200));
      await tester.pump();
      expect(find.text('Blur on'), findsNothing, reason: 'two seconds');
      await tester.tap(labelled('Turn off background blur'));
      live(c, const CameraBlurLive(on: false));
      await tester.pump();
      await tester.pump();
      expect(find.text('Blur off'), findsOneWidget);
      // The next press takes the word back until it is answered in turn.
      await tester.pump(const Duration(seconds: 3));
      live(c, const CameraBlurLive(on: true));
      await tester.pump();
      expect(find.text('Blur on'), findsNothing, reason: 'nobody pressed here');
      await leave(tester);
    });

    testWidgets('in a room only yours carries it', (tester) async {
      final mine = await pictureOf(tester, 720, 1280);
      final theirs = await pictureOf(tester, 1280, 720);
      await pumpBlurScreen(tester, phoneRoom(mine, theirs),
          on: TargetPlatform.android, size: phone);
      expect(find.byIcon(kCameraBlurIcon), findsOneWidget);
      expect(find.byType(RTCVideoView), findsNWidgets(2));
      await leave(tester);
    });

    testWidgets('says when all of it is blurred', (tester) async {
      final c = await show(tester);
      live(c, const CameraBlurLive(on: true));
      await settleBlur(tester);
      expect(find.text('All blurred'), findsNothing);
      live(
          c,
          const CameraBlurLive(
              on: true, trouble: CameraBlurTrouble.tooSlow));
      await settleBlur(tester);
      expect(find.text('All blurred'), findsOneWidget);
      expect(tester.takeException(), isNull);
      await leave(tester);
    });
  });

  group('Camera pressed, and no blur to be had:', () {
    Widget cameraButton({required bool dm}) => Scaffold(
          body: Align(
            alignment: Alignment.topLeft,
            child: Builder(
              builder: (context) => HollowButton.ghost(
                onPressed: () => toggleCallCamera(context, dm: dm),
                child: const Text('Camera'),
              ),
            ),
          ),
        );

    Future<RefusedCall> press(WidgetTester tester,
        {TargetPlatform on = TargetPlatform.windows}) async {
      final call = RefusedCall();
      api.rows['camera_blur'] = 'true';
      await pumpBlurScreen(tester, cameraButton(dm: true),
          on: on, size: const Size(1200, 800), call: () => call);
      await tester.tap(find.text('Camera'));
      await settleBlur(tester);
      expect(find.text("Blur isn't working"), findsOneWidget);
      return call;
    }

    for (final (name, leaveIt) in <(String, Future<void> Function(WidgetTester))>[
      ('"Keep camera off"', (t) => t.tap(find.text('Keep camera off'))),
      ('Escape', (t) => t.sendKeyEvent(LogicalKeyboardKey.escape)),
      ('a click outside', (t) => t.tapAt(const Offset(600, 780))),
      ('Android\'s back', (t) => t.binding.handlePopRoute()),
      ('the close button', (t) => t.tap(find.bySemanticsLabel('Close'))),
    ]) {
      testWidgets('$name leaves the camera off and blur on', (tester) async {
        final call = await press(tester,
            on: name.contains('Android')
                ? TargetPlatform.android
                : TargetPlatform.windows);
        await leaveIt(tester);
        await settleBlur(tester);
        expect(find.text("Blur isn't working"), findsNothing);
        expect(call.asked, [true], reason: 'no camera without blur');
        expect(call.state.isVideoEnabled, isFalse);
        expect(blurChoice(call.container), isTrue);
        expect(api.rows['camera_blur'], 'true');
        expect(find.textContaining('another app'), findsNothing);
        await leave(tester);
      });
    }

    testWidgets('only "Use without blur" does, and the saved choice stays on',
        (tester) async {
      final call = await press(tester);
      expect(find.textContaining('for this call only'), findsOneWidget);
      expect(tester.widget(find.widgetWithText(HollowButton, 'Keep camera off')),
          isA<HollowButton>().having(
              (b) => b.variant, 'variant', HollowButtonVariant.filled),
          reason: 'the safe one is the highlighted one');
      await tester.tap(find.text('Use without blur'));
      await settleBlur(tester);
      expect(call.asked, [true, false]);
      expect(call.state.isVideoEnabled, isTrue);
      expect(blurChoice(call.container), isTrue);
      expect(api.rows['camera_blur'], 'true');
      await leave(tester);
    });

    testWidgets('an answer given after the call ended turns nothing on',
        (tester) async {
      final call = await press(tester);
      call.hangUp();
      await tester.tap(find.text('Use without blur'));
      await settleBlur(tester);
      expect(call.asked, [true]);
      await leave(tester);
    });

    testWidgets('a question torn down unanswered never blocks the next one',
        (tester) async {
      await press(tester);
      await leave(tester);
      await press(tester);
      await leave(tester);
    });

    testWidgets('two quick presses ask one question', (tester) async {
      final call = RefusedCall()..gate = Completer<void>();
      api.rows['camera_blur'] = 'true';
      await pumpBlurScreen(tester, cameraButton(dm: true),
          on: TargetPlatform.windows,
          size: const Size(1200, 800),
          call: () => call);
      await tester.tap(find.text('Camera'));
      await tester.tap(find.text('Camera'));
      call.gate!.complete();
      await settleBlur(tester);
      expect(find.text("Blur isn't working"), findsOneWidget);
      expect(find.textContaining('another app'), findsNothing);
      await tester.tap(find.text('Keep camera off'));
      await settleBlur(tester);
      expect(find.text("Blur isn't working"), findsNothing);
      await leave(tester);
    });
  });
}
