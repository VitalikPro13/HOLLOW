import 'dart:async';
import 'dart:convert';

import 'package:flutter/services.dart';
import 'package:flutter/widgets.dart' show AppLifecycleState;
import 'package:flutter_riverpod/flutter_riverpod.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/providers/app_lifecycle_provider.dart';
import 'package:hollow/src/core/providers/call_provider.dart';
import 'package:hollow/src/core/providers/camera_blur_provider.dart';
import 'package:hollow/src/core/providers/camera_preview_provider.dart';
import 'package:hollow/src/core/providers/camera_quality_provider.dart';
import 'package:hollow/src/core/providers/identity_provider.dart';
import 'package:hollow/src/core/providers/phone_away_provider.dart';
import 'package:hollow/src/core/providers/settings_provider.dart';
import 'package:hollow/src/core/providers/voice_channel_provider.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/sound_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_blur.dart';
import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/test_app.dart';
import 'helpers/vc_pair.dart';

/// The saved camera choice reaching a live call and a live room, and what the
/// screens and the far side hear when the camera is opened again.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final api = _Api();
  setUpAll(() {
    RustLib.initMock(api: api);
    SoundService.enabled = false;
  });
  setUp(() {
    api
      ..rows.clear()
      ..signals.clear()
      ..roomSignals.clear()
      ..failures = 0;
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    PhoneAway.debugPhone = true;
    mockNativeMic();
  });
  tearDown(() {
    CameraLane.debugStaysOpen = null;
    PhoneAway.debugPhone = null;
  });

  Future<void> settle([int ms = 80]) =>
      Future<void>.delayed(Duration(milliseconds: ms));

  /// Until [done], then a beat for what follows it: a loaded machine takes
  /// far longer than any fixed wait.
  Future<void> until(bool Function() done) async {
    for (var i = 0; i < 250 && !done(); i++) {
      await settle(20);
    }
    await settle();
  }

  const away = [
    AppLifecycleState.inactive,
    AppLifecycleState.hidden,
    AppLifecycleState.paused,
  ];
  const back = [
    AppLifecycleState.hidden,
    AppLifecycleState.inactive,
    AppLifecycleState.resumed,
  ];

  /// What the shell hears of the phone, in order.
  void phone(ProviderContainer c, List<AppLifecycleState> states) {
    for (final s in states) {
      c.read(appLifecycleProvider.notifier).state = s;
    }
  }

  /// Every sound the app plays from here on.
  List<String> sounds() {
    final played = <String>[];
    SoundService.enabled = true;
    SoundService.platform = 'android';
    const channel = MethodChannel('hollow/sfx');
    final messenger =
        TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
    messenger.setMockMethodCallHandler(channel, (m) async {
      if (m.method == 'play') played.add('${(m.arguments as Map)['asset']}');
      return null;
    });
    addTearDown(() {
      SoundService.enabled = false;
      SoundService.platform = 'macos';
      messenger.setMockMethodCallHandler(channel, null);
    });
    return played;
  }

  /// What a camera may be doing as the person leaves or comes back; the change
  /// is under way once this answers, and [release] ends it.
  final busy = <(String, Future<void> Function() Function(
      ProviderContainer c, Completer<void> gate, Future<void> Function() flip))>[
    ('opened again', (c, gate, _) => () async {
          beforeCamera = (_) => gate.future;
          await c
              .read(cameraResolutionProvider.notifier)
              .choose(CameraResolution.p1080);
          await until(() => cameraSteps().last.contains('1920'));
        }),
    ('flipped', (c, gate, flip) => () async {
          fakeBlur.duringFlip = () => gate.future;
          unawaited(flip());
          await until(() => cameraSteps().last == 'flip');
        }),
    ('told to blur', (c, gate, _) => () async {
          fakeBlur.beforeSwitch = (_) => gate.future;
          unawaited(c.read(cameraBlurProvider.notifier).choose(true));
          await settle();
        }),
  ];

  group('a phone is away', () {
    ProviderContainer open() {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      c.listen(phoneAwayProvider, (_, _) {});
      return c;
    }

    test('from hidden until the person sees Hollow again', () {
      final c = open();
      for (final (state, expected) in [
        (AppLifecycleState.inactive, false),
        (AppLifecycleState.resumed, false),
        (AppLifecycleState.inactive, false),
        (AppLifecycleState.hidden, true),
        (AppLifecycleState.paused, true),
        (AppLifecycleState.hidden, true),
        (AppLifecycleState.inactive, true),
        (AppLifecycleState.resumed, false),
        (AppLifecycleState.paused, true),
        (AppLifecycleState.resumed, false),
        (AppLifecycleState.detached, true),
      ]) {
        phone(c, [state]);
        expect(c.read(phoneAwayProvider), expected, reason: '$state');
      }
    });

    test('also when it starts behind the screen', () {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      phone(c, [AppLifecycleState.paused]);
      expect(c.read(phoneAwayProvider), isTrue);
    });

    test('and the check in Settings closes with it', () async {
      final c = ProviderContainer(overrides: hollowTestOverrides());
      addTearDown(c.dispose);
      c.listen(cameraPreviewProvider, (_, _) {});
      expect(await c.read(cameraPreviewProvider).open(), isTrue);
      phone(c, [AppLifecycleState.inactive]);
      await settle();
      expect(openCameras(), hasLength(1));
      phone(c, away);
      await until(() => openCameras().isEmpty);
      expect(openCameras(), isEmpty);
    });

    test('and a computer never is', () {
      PhoneAway.debugPhone = false;
      final c = open();
      phone(c, away);
      expect(c.read(phoneAwayProvider), isFalse);
    });
  });

  bool reopened() =>
      cameraLog.length > 1 && cameraLog.last.startsWith('got ') &&
      cameraSteps().last.contains('1920');

  group('the choice a capture gets', () {
    final ask = Provider((ref) => () => loadCameraMode(ref));

    ProviderContainer open() {
      final c = ProviderContainer();
      addTearDown(c.dispose);
      return c;
    }

    test('is the saved one, both halves waited for', () async {
      api.rows
        ..['camera_resolution'] = '480'
        ..['camera_frame_rate'] = '60';
      expect(await open().read(ask)(),
          const CameraMode(CameraResolution.p480, CameraFrameRate.fps60));
    });

    test('a read that failed before the store opened does not stick', () async {
      api.rows['camera_resolution'] = '480';
      final c = open();
      api.failures = 99;
      expect(c.read(cameraModeProvider).resolution, cameraResolutionDefault);
      await settle();
      expect(c.read(cameraResolutionProvider).hasError, isTrue);
      expect((await c.read(ask)()).resolution, cameraResolutionDefault,
          reason: 'still closed: the default, never a throw');
      api.failures = 0;
      expect((await c.read(ask)()).resolution, CameraResolution.p480);
      expect(c.read(cameraModeProvider).resolution, CameraResolution.p480,
          reason: 'the settings page follows');
    });

    test('a read that fails under the capture is tried again', () async {
      api
        ..rows['camera_resolution'] = '480'
        ..failures = 1;
      expect((await open().read(ask)()).resolution, CameraResolution.p480);
    });
  });

  group('a voice room', () {
    late ProviderContainer c;
    late VoiceChannelNotifier vc;

    setUp(() async {
      api.rows['camera_resolution'] = '720';
      c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
      ]));
      vc = c.read(voiceChannelProvider.notifier);
      await vc.onLocalJoined('srv', 'vc');
    });
    tearDown(() async {
      await vc.leaveChannel();
      vc.onLocalLeft();
      await until(() => openCameras().isEmpty);
      c.dispose();
      expect(openCameras(), isEmpty);
    });

    RTCVideoRenderer? preview() =>
        vc.getCameraRenderer(c.read(identityProvider).peerId ?? '');

    test('opens the camera in the saved mode', () async {
      await vc.toggleCamera();
      expect(cameraSteps(), ['open 1280x720@30 user']);
    });

    test('a new choice opens it again, and the self-view follows', () async {
      await vc.toggleCamera();
      final screen = preview();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(c.read(voiceChannelProvider).isCameraOn, isTrue);
      expect(identical(preview(), screen), isTrue);
      expect(screen!.srcObject?.id, vc.service!.localVideoStream!.id);
    });

    test('a choice made while the self-view opens shows the camera opened last',
        () async {
      final gate = Completer<void>();
      beforeCamera = (asked) async {
        if (asked.contains('720')) await gate.future;
      };
      final toggling = vc.toggleCamera();
      await settle();
      final choosing = c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      gate.complete();
      await choosing;
      await toggling;
      await until(reopened);
      expect(preview()!.srcObject?.id, vc.service!.localVideoStream!.id);
      expect(openCameras(), hasLength(1));
    });

    test('a self-view slower than the change shows the camera opened last',
        () async {
      final gate = Completer<void>();
      beforeRenderer = () => gate.future;
      final toggling = vc.toggleCamera();
      await until(() => openCameras().isNotEmpty);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      gate.complete();
      await toggling;
      expect(preview()!.srcObject?.id, vc.service!.localVideoStream!.id);
    });

    test('the saved blur is asked for, and a press is in force at once',
        () async {
      await c.read(cameraBlurProvider.notifier).choose(true);
      await vc.toggleCamera();
      expect(fakeBlur.asked, [true]);
      expect(c.read(cameraBlurLiveProvider), const CameraBlurLive(on: true));
      await c.read(cameraBlurProvider.notifier).choose(false);
      await settle();
      expect(fakeBlur.clear, hasLength(1));
      await c.read(cameraBlurProvider.notifier).choose(true);
      await settle();
      expect(fakeBlur.clear, isEmpty);
    });

    test('a blur that fails turns the toggle off, and says so', () async {
      await vc.toggleCamera();
      fakeBlur.dead = true;
      await c.read(cameraBlurProvider.notifier).choose(true);
      await until(() => !c.read(voiceChannelProvider).isCameraOn);
      expect(c.read(voiceChannelProvider).isCameraOn, isFalse);
      expect(openCameras(), isEmpty);
      expect(preview(), isNull);
      expect(c.read(cameraBlurNewsProvider)!.problem,
          CameraBlurProblem.stopped);
      expect(c.read(cameraBlurLiveProvider), isNull);
    });

    test('off pressed twice is off, told once', () async {
      await vc.toggleCamera();
      await Future.wait([vc.toggleCamera(), vc.toggleCamera()]);
      expect(openCameras(), isEmpty);
      expect(c.read(voiceChannelProvider).isCameraOn, isFalse);
      expect(preview(), isNull);
    });

    group('the phone is locked or shows something else:', () {
      List<bool> told() => [
            for (final (to, type, payload) in api.roomSignals)
              if (type == 'camera_state' && to == 'far')
                payload['enabled'] as bool,
          ];
      bool shown() => c.read(voiceChannelProvider).isCameraOn;
      CameraBlurProblem? news() => c.read(cameraBlurNewsProvider)?.problem;

      setUp(() {
        api.roomSignals.clear();
        vc.onPeerJoined('srv', 'vc', 'far');
      });

      Future<void> isOn() async {
        await until(shown);
        await settle(200);
        expect(shown(), isTrue);
        expect(openCameras(), hasLength(1));
        expect(told().last, isTrue);
        expect(preview()!.srcObject?.id, vc.service!.localVideoStream!.id);
      }

      Future<void> isOff() async {
        await until(() => openCameras().isEmpty);
        await settle(200);
        expect(shown(), isFalse);
        expect(openCameras(), isEmpty);
        expect(preview(), isNull);
        expect(told().lastOrNull, isNot(true));
      }

      test('the camera closes and comes back, without a sound', () async {
        await vc.setCamera(true);
        final played = sounds();
        phone(c, away);
        await isOff();
        expect(stoppedTracks.where((t) => t.startsWith('mic')), isEmpty);
        phone(c, back);
        await isOn();
        expect(told(), [true, false, true]);
        expect(cameraSteps(), [
          'open 1280x720@30 user',
          'stop cam-0',
          'open 1280x720@30 user',
        ]);
        expect(played, isEmpty);
        expect(c.read(cameraStayedOffProvider), 0);
      });

      test('a phone at the ear stays there', () async {
        VoiceChannelNotifier.debugMobileOverride = true;
        addTearDown(() => VoiceChannelNotifier.debugMobileOverride = null);
        await vc.setCamera(true);
        expect(c.read(voiceChannelProvider).isSpeakerOn, isTrue);
        vc.setSpeaker(false);
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(c.read(voiceChannelProvider).isSpeakerOn, isFalse);
      });

      test('a prompt, the shade or a peek at the app switcher changes nothing',
          () async {
        await vc.setCamera(true);
        phone(c, [AppLifecycleState.inactive]);
        await settle(200);
        phone(c, [AppLifecycleState.resumed]);
        await isOn();
        expect(told(), [true]);
        expect(cameraSteps(), hasLength(1));
      });

      test('a camera that was off stays off', () async {
        phone(c, away);
        await settle();
        phone(c, back);
        await settle(300);
        expect(cameraSteps(), isEmpty);
        await vc.setCamera(true);
        await vc.setCamera(false);
        phone(c, away);
        await settle();
        phone(c, back);
        await isOff();
        expect(cameraSteps(), hasLength(2));
      });

      test('turned off meanwhile, it stays off', () async {
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        await vc.setCamera(false);
        phone(c, back);
        await isOff();
        expect(cameraSteps(), hasLength(2));
      });

      test('turned off just before, it stays off', () async {
        await vc.setCamera(true);
        final gate = Completer<void>();
        await busy.first.$2(c, gate, vc.switchCamera)();
        final off = vc.setCamera(false);
        phone(c, away);
        gate.complete();
        await off;
        phone(c, back);
        await isOff();
        expect(cameraSteps().where((s) => s.startsWith('open')), hasLength(2));
      });

      test('one still opening is never shown, and comes on later', () async {
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final pressed = vc.setCamera(true);
        await until(() => cameraSteps().isNotEmpty);
        phone(c, away);
        expect(vc.cameraComing, isTrue);
        gate.complete();
        await pressed;
        expect(vc.cameraComing, isTrue, reason: 'nothing to tell the person');
        await isOff();
        expect(told(), isEmpty);
        phone(c, back);
        await isOn();
        expect(told(), [true]);
        expect(vc.cameraComing, isFalse);
      });

      test('one whose self-view still opens is never shown either', () async {
        final gate = Completer<void>();
        beforeRenderer = () => gate.future;
        final pressed = vc.setCamera(true);
        await until(() => openCameras().isNotEmpty);
        phone(c, away);
        beforeRenderer = null;
        gate.complete();
        await pressed;
        await isOff();
        expect(told(), isEmpty);
        phone(c, back);
        await isOn();
      });

      test('nor one opened again while its self-view still opens', () async {
        final view = Completer<void>(), gate = Completer<void>();
        beforeRenderer = () => view.future;
        final pressed = vc.setCamera(true);
        await until(() => openCameras().isNotEmpty);
        await busy.first.$2(c, gate, vc.switchCamera)();
        phone(c, away);
        beforeRenderer = null;
        view.complete();
        await pressed;
        expect(shown(), isFalse);
        gate.complete();
        await isOff();
        expect(told(), isEmpty);
        phone(c, back);
        await isOn();
      });

      for (final (name, start) in busy) {
        test('the camera is $name: the others hear at once, and it comes back',
            () async {
          await vc.setCamera(true);
          final gate = Completer<void>();
          await start(c, gate, vc.switchCamera)();
          phone(c, away);
          expect(told().last, isFalse, reason: 'their picture of us stands');
          expect(shown(), isFalse);
          gate.complete();
          await isOff();
          phone(c, back);
          await isOn();
        });

        test('the camera is $name: away and back at once ends on', () async {
          await vc.setCamera(true);
          final gate = Completer<void>();
          await start(c, gate, vc.switchCamera)();
          for (var i = 0; i < 3; i++) {
            phone(c, away);
            await settle(5);
            phone(c, back);
            await settle(5);
          }
          gate.complete();
          await isOn();
          phone(c, away);
          await isOff();
        });
      }

      test('away and back at once with a running camera ends on', () async {
        await vc.setCamera(true);
        for (var i = 0; i < 4; i++) {
          phone(c, away);
          if (i.isOdd) await settle(i * 3);
          phone(c, back);
          if (i > 1) await settle(i * 3);
        }
        await isOn();
      });

      test('it never comes on in another room', () async {
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        await vc.leaveChannel();
        vc.onLocalLeft();
        await vc.onLocalJoined('srv', 'other');
        phone(c, back);
        await settle(300);
        expect(cameraSteps(), hasLength(2));
        expect(vc.cameraComing, isFalse);
      });

      test('nor one still opening when they were moved', () async {
        final gate = Completer<void>();
        beforeRenderer = () => gate.future;
        final pressed = vc.setCamera(true);
        await until(() => openCameras().isNotEmpty);
        await vc.leaveChannel();
        vc.onLocalLeft();
        beforeRenderer = null;
        await vc.onLocalJoined('srv', 'other');
        phone(c, away);
        phone(c, back);
        await settle(300);
        gate.complete();
        await pressed;
        expect(openCameras(), isEmpty);
        expect(shown(), isFalse);
      });

      test('a room entered meanwhile opens no camera before they look',
          () async {
        await vc.leaveChannel();
        vc.onLocalLeft();
        phone(c, away);
        await vc.onLocalJoined('srv', 'other');
        await vc.setCamera(true);
        await vc.service!.startCamera();
        await settle();
        expect(cameraSteps(), isEmpty);
        phone(c, back);
        await until(shown);
        expect(openCameras(), hasLength(1));
      });

      test('nor one entered by an app that started behind the screen',
          () async {
        final c = ProviderContainer(
            overrides: hollowTestOverrides(extra: [
          voiceChannelProvider.overrideWith(VoiceChannelNotifier.new),
        ]));
        phone(c, away);
        final vc = c.read(voiceChannelProvider.notifier);
        await vc.onLocalJoined('srv', 'vc');
        await vc.setCamera(true);
        await vc.service!.startCamera();
        expect(cameraSteps(), isEmpty);
        phone(c, back);
        await until(() => c.read(voiceChannelProvider).isCameraOn);
        expect(openCameras(), hasLength(1));
        await vc.leaveChannel();
        vc.onLocalLeft();
        await until(() => openCameras().isEmpty);
        c.dispose();
      });

      test('blur is asked for again, and "without blur" still counts',
          () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked, [true, true]);
        await vc.setCamera(true, withoutBlur: true);
        await settle();
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked, [true, true, false]);
        expect(c.read(cameraBlurWaivedProvider), isTrue);
      });

      test('no blur on return: off, and said once', () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        fakeBlur.refusesOpen = true;
        var said = 0;
        c.listen(cameraBlurNewsProvider, (_, _) => said++);
        phone(c, back);
        await until(() => said > 0);
        await isOff();
        expect((said, news()), (1, CameraBlurProblem.notStarted));
        expect(c.read(cameraStayedOffProvider), 0);
      });

      test('left again before it is back: nothing is told, it comes later',
          () async {
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        phone(c, back);
        await until(() => cameraSteps().length == 3);
        phone(c, away);
        gate.complete();
        await isOff();
        expect(c.read(cameraStayedOffProvider), 0);
        expect(vc.cameraComing, isTrue);
        phone(c, back);
        await isOn();
      });

      test('no camera on return: off, and said once', () async {
        await vc.setCamera(true);
        phone(c, away);
        await isOff();
        beforeCamera = (_) async => throw StateError('gone');
        phone(c, back);
        await until(() => c.read(cameraStayedOffProvider) > 0);
        await isOff();
        expect(c.read(cameraStayedOffProvider), 1);
        expect(news(), isNull);
        phone(c, away);
        phone(c, back);
        await settle(200);
        expect(c.read(cameraStayedOffProvider), 1);
      });

      test('a blur that fails as they leave is not told: it is tried again',
          () async {
        await vc.setCamera(true);
        final gate = Completer<void>();
        fakeBlur.dead = true;
        // The flip holds the camera, so its end waits, and the pause behind it.
        await busy[1].$2(c, gate, vc.switchCamera)();
        await c.read(cameraBlurProvider.notifier).choose(true);
        await settle();
        phone(c, away);
        gate.complete();
        await isOff();
        await settle(1500);
        expect(news(), isNull);
        fakeBlur.dead = false;
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked.last, isTrue);
        expect(news(), isNull);
      });
    });

    test('a camera that never opens again turns the toggle off', () async {
      await vc.toggleCamera();
      beforeCamera = (_) async => throw StateError('gone');
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(() => !c.read(voiceChannelProvider).isCameraOn);
      expect(c.read(voiceChannelProvider).isCameraOn, isFalse);
      expect(preview(), isNull);
    });
  });

  group('a call', () {
    late ProviderContainer c;
    late CallNotifier call;
    late FakeJsepPc pc, far;
    late VoiceService farEnd;
    late FakeFrameCryptorFactory native;

    List<(String, Map<String, dynamic>)> heard(String type) =>
        [for (final s in api.signals) if (s.$1 == type) s];

    /// Delivers every offer the call sent since the last time, with the far
    /// end's answers.
    // The first may take CI's machine far longer than a beat, the rest follow it.
    Future<void> answerAll() async {
      var last = 15;
      for (var quiet = 0; quiet < last;) {
        final at = api.signals.indexWhere((s) => s.$1 == 'sdp_offer');
        if (at < 0) {
          quiet++;
          await settle(20);
          continue;
        }
        quiet = 0;
        last = 5;
        final offer = api.signals.removeAt(at).$2;
        final answer =
            await farEnd.handleRenegotiationOffer(offer['sdp'] as String);
        await call.handleCallSignal('peer', 'sdp_answer',
            jsonEncode({'call_id': 'c1', 'sdp': answer}));
      }
    }

    setUp(() async {
      api.rows['camera_resolution'] = '720';
      FakeJsepPc.modelReceivers = true;
      c = ProviderContainer(
          overrides: hollowTestOverrides(extra: [
        callProvider.overrideWith(_Call.new),
      ]));
      call = c.read(callProvider.notifier);
      native = FakeFrameCryptorFactory();
      final s = call.debugVoiceService..debugCryptorFactory = native;
      pc = FakeJsepPc('me');
      far = FakeJsepPc('peer');
      final mic = await navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      await pc.addTrack(mic.getAudioTracks().first, mic);
      s.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: mic, peerId: 'peer');
      farEnd = VoiceService(localPeerId: 'peer', iceServers: const {})
        ..debugAdoptPeerConnection(far, callId: 'c1', peerId: 'me');
      final offer = await pc.createOffer();
      await pc.setLocalDescription(offer);
      await far.setRemoteDescription(offer);
      final answer = await far.createAnswer();
      await far.setLocalDescription(answer);
      await pc.setRemoteDescription(answer);
      await s.setSframeKey('peer', Uint8List(32));
      call.debugStartLinkWatch();
    });
    tearDown(() async {
      await call.endCall();
      c.dispose();
      FakeJsepPc.modelReceivers = false;
      expect(openCameras(), isEmpty);
    });

    String? camera() => pc.live
        .where((t) => t.kind == 'video')
        .map((t) => t.sender.track?.id)
        .whereType<String>()
        .firstOrNull;

    test('opens the camera in the saved mode, on the start rung', () async {
      await call.toggleVideo();
      await answerAll();
      expect(cameraSteps(), ['open 1280x720@30 user']);
      expect(call.debugVoiceService.videoRung.maxBitrateBps, kCameraStartBps);
    });

    test('a new choice is offered to the far side', () async {
      await call.toggleVideo();
      await answerAll();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(() => reopened() && heard('sdp_offer').isNotEmpty);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(heard('sdp_offer'), hasLength(1));
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue);
      expect(heard('video_state'), hasLength(1),
          reason: 'the camera never went off');
    });

    test('a smaller choice reaches the sender without an offer', () async {
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await call.toggleVideo();
      await answerAll();
      final scale = call.debugVoiceService.videoRung.scaleDownBy;
      expect(scale, 1080 / 480);
      call.debugVoiceService.applyVideoRung(
          call.debugVoiceService.cameraLadderNow.first);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p480);
      await settle();
      expect(heard('sdp_offer'), isEmpty);
      expect(cameraSteps(), hasLength(1));
      expect(call.debugVoiceService.videoRung.maxBitrateBps, 700000);
    });

    test('a camera opened again while an offer is out is offered after it',
        () async {
      // Only the answer may let it go here.
      final wait = CallNotifier.renegDueWait;
      addTearDown(() => CallNotifier.renegDueWait = wait);
      CallNotifier.renegDueWait = const Duration(minutes: 5);
      await call.toggleVideo();
      await answerAll();
      // A new microphone's offer waits for its answer. (While the camera's
      // own first offer does, the new sender takes the section it names.)
      await c.read(audioInputDeviceProvider.notifier).setDevice('mic-2');
      await until(() => heard('sdp_offer').isNotEmpty);
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'a second one would cross the first one\'s answer');
      RTCRtpSender sender() => pc.live
          .firstWhere((t) => t.kind == 'video' && t.sender.track != null)
          .sender;
      final added = sender();
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue,
          reason: 'the new camera was never announced');
      expect(identical(sender(), added), isTrue,
          reason: 'only the heal for a lost section brought it over');
    });

    test('a camera turned on while an offer is out is offered after it',
        () async {
      final wait = CallNotifier.renegDueWait;
      addTearDown(() => CallNotifier.renegDueWait = wait);
      CallNotifier.renegDueWait = const Duration(minutes: 5);
      await c.read(audioInputDeviceProvider.notifier).setDevice('mic-2');
      await until(() => heard('sdp_offer').isNotEmpty);
      await call.toggleVideo();
      await settle();
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'the camera\'s offer crossed the microphone\'s');
      await answerAll();
      expect(pc.deliversTo(far, camera()!), isTrue);
    });

    test('a camera that loses its seal is off on both ends',
        () async {
      await call.toggleVideo();
      await answerAll();
      native.failSender = (s) => s.track?.kind == 'video';
      final s = call.debugVoiceService;
      await s.frameCryptor!.disableSender('peer', kind: 'video');
      await s.setSframeKey('peer', Uint8List(32));
      await until(() => !c.read(callProvider).isVideoEnabled);
      expect(c.read(callProvider).isVideoEnabled, isFalse);
      expect(heard('video_state').last.$2['enabled'], isFalse);
      expect(camera(), isNull);
    });

    test('the saved blur is asked for, and one that fails ends the camera on '
        'both ends', () async {
      await c.read(cameraBlurProvider.notifier).choose(true);
      await call.toggleVideo();
      await answerAll();
      expect(fakeBlur.asked, [true]);
      await c.read(cameraBlurProvider.notifier).choose(false);
      await settle();
      expect(fakeBlur.clear, hasLength(1));
      fakeBlur.dead = true;
      await c.read(cameraBlurProvider.notifier).choose(true);
      await until(() => !c.read(callProvider).isVideoEnabled);
      expect(c.read(callProvider).isVideoEnabled, isFalse);
      expect(heard('video_state').last.$2['enabled'], isFalse);
      expect(camera(), isNull);
      expect(c.read(cameraBlurNewsProvider)!.problem,
          CameraBlurProblem.stopped);
    });

    group('their last press counts, whatever holds the camera meanwhile:', () {
      Future<void> isOff() async {
        await answerAll();
        await settle(300);
        await answerAll();
        expect(openCameras(), isEmpty, reason: 'their press was "off"');
        expect(c.read(callProvider).isVideoEnabled, isFalse);
        expect(heard('video_state').map((s) => s.$2['enabled']), [true, false],
            reason: 'the far side hears what is true, once');
        expect(camera(), isNull);
      }

      Future<void> turnOn() async {
        await call.toggleVideo();
        await answerAll();
        expect(heard('video_state').last.$2['enabled'], isTrue);
      }

      test('off pressed twice is off', () async {
        await turnOn();
        await Future.wait([call.toggleVideo(), call.toggleVideo()]);
        await isOff();
      });

      test('off pressed while the camera is opened again', () async {
        await turnOn();
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        await c
            .read(cameraResolutionProvider.notifier)
            .choose(CameraResolution.p1080);
        await until(() => cameraSteps().last.contains('1920'));
        final off = call.toggleVideo();
        gate.complete();
        await off;
        await isOff();
      });

      test('off pressed while the camera fails to open again', () async {
        await turnOn();
        final gate = Completer<void>();
        beforeCamera = (_) async {
          await gate.future;
          throw StateError('gone');
        };
        await c
            .read(cameraResolutionProvider.notifier)
            .choose(CameraResolution.p1080);
        await until(() => cameraSteps().last.contains('1920'));
        final off = call.toggleVideo();
        gate.complete();
        beforeCamera = null;
        await off;
        await isOff();
      });

      test('off pressed as a dead filter ends the camera', () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await turnOn();
        Future<void>? pressed;
        c.listen(cameraBlurNewsProvider, (_, news) {
          // The very next event: the button still shows the camera as on.
          pressed ??= Future<void>.delayed(Duration.zero, call.toggleVideo);
        });
        fakeBlur.only.sent = 30;
        final frames =
            Timer.periodic(const Duration(milliseconds: 100), (_) {
          for (final id in openCameras().where((i) => i == 'cam-0')) {
            fakeBlur.camera(id)
              ..held += 3
              ..msSinceSent += 100;
          }
        });
        await until(() => pressed != null);
        frames.cancel();
        await pressed;
        await isOff();
      });

      for (final off in [true, false]) {
        test('a rebuilt connection ${off ? 'never brings back a camera they '
            'turned off' : 'brings the camera back'}', () async {
          await turnOn();
          final gate = Completer<void>();
          beforeCamera = (_) => gate.future;
          await c
              .read(cameraResolutionProvider.notifier)
              .choose(CameraResolution.p1080);
          await until(() => cameraSteps().last.contains('1920'));
          final pressed = off ? call.toggleVideo() : Future<void>.value();
          final restarted = call.handleCallSignal('peer', 'media_restart', 'c1');
          beforeCamera = null;
          gate.complete();
          await Future.wait([pressed, restarted]);
          expect(openCameras(), isEmpty);
          final opened = cameraSteps().length;

          final s = call.debugVoiceService;
          final mic = await navigator.mediaDevices
              .getUserMedia({'audio': true, 'video': false});
          s.debugAdoptPeerConnection(FakeJsepPc('me again'),
              callId: 'c1', localStream: mic, peerId: 'peer');
          await s.setSframeKey('peer', Uint8List(32));
          s.onConnected!('peer');
          await settle(1800);
          expect(cameraSteps(), off ? hasLength(opened) : hasLength(opened + 1));
          expect(c.read(callProvider).isVideoEnabled, !off);
        });
      }

      test('a press that waits never reaches the next call', () async {
        await turnOn();
        await call.toggleVideo();
        final s = call.debugVoiceService;
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final first = s.setVideo(true);
        await until(() => cameraSteps().length > 2);
        final waiting = s.setVideo(true);
        await s.endCall();
        final mic = await navigator.mediaDevices
            .getUserMedia({'audio': true, 'video': false});
        s.debugAdoptPeerConnection(FakeJsepPc('me again'),
            callId: 'c2', localStream: mic, peerId: 'peer');
        // Without its key the next call would refuse any camera.
        await s.setSframeKey('peer', Uint8List(32));
        beforeCamera = null;
        gate.complete();
        expect(await first, isFalse);
        expect(await waiting, isFalse);
        expect(openCameras(), isEmpty);
      });

      group('pressed while the call is ending:', () {
        /// Ends the call from the far side and presses [press] while the
        /// microphone is still being closed; what the service said to it.
        Future<Object?> asItEnds(Future<Object?> Function() press) async {
          final gate = Completer<void>();
          call.debugVoiceService.debugAdoptPeerConnection(pc,
              callId: 'c1', peerId: 'peer', localStream: _SlowMic(gate.future));
          final ending = call.handleCallSignal('peer', 'end', 'c1');
          await settle();
          expect(c.read(callProvider).status, CallStatus.active,
              reason: 'precondition: the button is still there');
          final pressed = press();
          await settle();
          gate.complete();
          await ending;
          return pressed;
        }

        for (final (name, press) in <(String, Future<Object?> Function(bool))>[
          ('the button', (without) => call.setVideo(true, withoutBlur: without)),
          ('the service', (without) => call.debugVoiceService
              .setVideo(true, withoutBlur: without)),
        ]) {
          test('$name leaves no camera on', () async {
            await asItEnds(() => press(false));
            await settle(300);
            expect(openCameras(), isEmpty, reason: 'the call is over');
          });

          test('$name, "without blur" never counts for the next call',
              () async {
            await c.read(cameraBlurProvider.notifier).choose(true);
            await asItEnds(() => press(true));
            await settle();
            expect(c.read(cameraBlurWaivedProvider), isFalse);

            (call as _Call).next();
            final s = call.debugVoiceService
              ..debugAdoptPeerConnection(FakeJsepPc('me again'),
                  callId: 'c2', peerId: 'peer');
            await s.setSframeKey('peer', Uint8List(32));
            expect(await s.setVideo(true), isTrue);
            expect(fakeBlur.asked, [true]);
            expect(fakeBlur.clear, isEmpty);
          });
        }

        test('a press that already waited opens nothing', () async {
          await turnOn();
          final gate = Completer<void>();
          beforeCamera = (_) => gate.future;
          final s = call.debugVoiceService;
          final switching = s.setCameraDevice('dev');
          await until(() => cameraSteps().length == 2);
          final off = s.setVideo(false), on = s.setVideo(true);
          final answer = await asItEnds(() async {
            beforeCamera = null;
            gate.complete();
            return on;
          });
          await Future.wait([switching, off]);
          expect(answer, isFalse);
          expect(openCameras(), isEmpty);
        });
      });

      test('a camera that ends under a press for "on" is told as it is',
          () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await turnOn();
        fakeBlur.only.on = false;
        await until(() => !c.read(callProvider).isVideoEnabled);
        await call.toggleVideo();
        await answerAll();
        expect(openCameras(), hasLength(1));
        expect(heard('video_state').map((s) => s.$2['enabled']),
            [true, false, true]);
        expect(pc.deliversTo(far, camera()!), isTrue);
      });
    });

    group('the phone is locked or shows something else:', () {
      bool shown() => c.read(callProvider).isVideoEnabled;
      List<Object?> told() =>
          heard('video_state').map((s) => s.$2['enabled']).toList();
      CameraBlurProblem? news() => c.read(cameraBlurNewsProvider)?.problem;

      Future<void> isOn() async {
        await until(shown);
        await answerAll();
        await settle(200);
        await answerAll();
        expect(shown(), isTrue);
        expect(openCameras(), hasLength(1));
        expect(told().last, isTrue);
        expect(pc.deliversTo(far, camera()!), isTrue);
      }

      Future<void> isOff() async {
        await until(() => openCameras().isEmpty);
        await answerAll();
        await settle(200);
        await answerAll();
        expect(shown(), isFalse);
        expect(openCameras(), isEmpty);
        expect(camera(), isNull);
        expect(told().lastOrNull, isNot(true));
      }

      Future<void> turnOn() async {
        await call.setVideo(true);
        await answerAll();
      }

      /// The connection a rebuild makes, its answer still on its way.
      Future<void> rebuilt() async {
        final s = call.debugVoiceService;
        final mic = await navigator.mediaDevices
            .getUserMedia({'audio': true, 'video': false});
        s.debugAdoptPeerConnection(FakeJsepPc('me again'),
            callId: 'c1', localStream: mic, peerId: 'peer');
        await s.setSframeKey('peer', Uint8List(32));
      }

      /// It is up.
      Future<void> connected() async {
        await rebuilt();
        call.debugVoiceService.onConnected!('peer');
      }

      test('the camera closes and comes back, without a sound', () async {
        await turnOn();
        final played = sounds();
        phone(c, away);
        await until(() => openCameras().isEmpty);
        expect(heard('sdp_offer'), isNotEmpty,
            reason: 'the far side still waits for a picture');
        await isOff();
        expect(stoppedTracks.where((t) => t.startsWith('mic')), isEmpty);
        phone(c, back);
        await isOn();
        expect(told(), [true, false, true]);
        expect(cameraSteps(), [
          'open 1280x720@30 user',
          'stop cam-0',
          'open 1280x720@30 user',
        ]);
        expect(played, isEmpty);
        expect(c.read(cameraStayedOffProvider), 0);
      });

      test('a phone at the ear stays there', () async {
        CallNotifier.debugMobileOverride = true;
        addTearDown(() => CallNotifier.debugMobileOverride = null);
        await turnOn();
        expect(c.read(callProvider).isSpeakerOn, isTrue);
        call.setSpeaker(false);
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(c.read(callProvider).isSpeakerOn, isFalse);
      });

      test('a prompt, the shade or a peek at the app switcher changes nothing',
          () async {
        await turnOn();
        phone(c, [AppLifecycleState.inactive]);
        await settle(200);
        phone(c, [AppLifecycleState.resumed]);
        await isOn();
        expect(told(), [true]);
        expect(cameraSteps(), hasLength(1));
      });

      test('a camera that was off stays off', () async {
        phone(c, away);
        await settle();
        phone(c, back);
        await settle(300);
        expect(cameraSteps(), isEmpty);
        await turnOn();
        await call.setVideo(false);
        await answerAll();
        phone(c, away);
        await settle();
        phone(c, back);
        await isOff();
        expect(cameraSteps(), hasLength(2));
      });

      test('turned off meanwhile, it stays off', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        await call.setVideo(false);
        phone(c, back);
        await isOff();
        expect(cameraSteps(), hasLength(2));
      });

      test('turned off just before, it stays off', () async {
        await turnOn();
        final gate = Completer<void>();
        await busy[1].$2(c, gate, call.switchCamera)();
        final off = call.setVideo(false);
        phone(c, away);
        gate.complete();
        await off;
        phone(c, back);
        await until(() => heard('sdp_offer').isNotEmpty);
        expect(heard('sdp_offer'), hasLength(1),
            reason: 'the far side still waits for a picture');
        await isOff();
        expect(cameraSteps().where((s) => s.startsWith('open')), hasLength(1));
        expect(told(), [true, false]);
      });

      test('one still opening is never sent, and comes on later', () async {
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final pressed = call.setVideo(true);
        await until(() => cameraSteps().isNotEmpty);
        phone(c, away);
        expect(call.cameraComing, isTrue);
        gate.complete();
        await pressed;
        expect(call.cameraComing, isTrue, reason: 'nothing to tell the person');
        await isOff();
        expect(told(), isEmpty);
        phone(c, back);
        await isOn();
        expect(told(), [true]);
        expect(call.cameraComing, isFalse);
      });

      test('one whose self-view still opens is never sent either', () async {
        final gate = Completer<void>();
        beforeRenderer = () => gate.future;
        final pressed = call.setVideo(true);
        await until(() => openCameras().isNotEmpty);
        phone(c, away);
        beforeRenderer = null;
        gate.complete();
        await pressed;
        await isOff();
        expect(told(), isEmpty);
        phone(c, back);
        await isOn();
      });

      for (final (name, start) in busy) {
        test('the camera is $name: they hear at once, and it comes back',
            () async {
          await turnOn();
          final gate = Completer<void>();
          await start(c, gate, call.switchCamera)();
          phone(c, away);
          expect(told().last, isFalse, reason: 'their picture of us stands');
          expect(shown(), isFalse);
          gate.complete();
          await isOff();
          phone(c, back);
          await isOn();
          expect(told(), [true, false, true]);
        });

        test('the camera is $name: away and back at once ends on', () async {
          await turnOn();
          final gate = Completer<void>();
          await start(c, gate, call.switchCamera)();
          for (var i = 0; i < 3; i++) {
            phone(c, away);
            await settle(5);
            phone(c, back);
            await settle(5);
          }
          gate.complete();
          await isOn();
          phone(c, away);
          await isOff();
        });
      }

      test('away and back at once with a running camera ends on', () async {
        await turnOn();
        for (var i = 0; i < 4; i++) {
          phone(c, away);
          if (i.isOdd) await settle(i * 3);
          phone(c, back);
          if (i > 1) await settle(i * 3);
        }
        await isOn();
      });

      test('a connection rebuilt meanwhile never opens it', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        await call.handleCallSignal('peer', 'media_restart', 'c1');
        await connected();
        await settle(1800);
        expect(cameraSteps(), hasLength(2));
        phone(c, back);
        await until(shown);
        expect(openCameras(), hasLength(1));
      });

      test('left while the connection is rebuilt: on once they are back',
          () async {
        await turnOn();
        await call.handleCallSignal('peer', 'media_restart', 'c1');
        phone(c, away);
        await connected();
        await settle(1800);
        expect(openCameras(), isEmpty);
        expect(call.cameraComing, isTrue);
        phone(c, back);
        await until(shown);
        expect(openCameras(), hasLength(1));
      });

      for (final (whose, rebuild) in [
        ('they', () => call.handleCallSignal('peer', 'media_restart', 'c1')),
        // Its new connection fails here; [connected] stands in for it.
        ('we', () => call.debugRebuildMediaSession()),
      ]) {
        test('back before the connection $whose rebuild is up: on once it is',
            () async {
          await turnOn();
          final played = sounds();
          phone(c, away);
          await isOff();
          await rebuild();
          phone(c, back);
          await settle(200);
          expect(c.read(cameraStayedOffProvider), 0);
          phone(c, away);
          await rebuilt();
          phone(c, back);
          await settle(200);
          expect(cameraSteps(), hasLength(2));
          expect(c.read(cameraStayedOffProvider), 0);
          expect(call.cameraComing, isTrue);
          await connected();
          await until(shown);
          expect(openCameras(), hasLength(1));
          expect(played, isEmpty);
          expect(call.cameraComing, isFalse);
        });
      }

      test('rebuilt as it comes back: on once the connection is up', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        phone(c, back);
        await until(() => cameraSteps().length == 3);
        final restarted = call.handleCallSignal('peer', 'media_restart', 'c1');
        beforeCamera = null;
        gate.complete();
        await restarted;
        await settle();
        expect(openCameras(), isEmpty);
        expect(c.read(cameraStayedOffProvider), 0);
        await connected();
        await until(shown);
        expect(openCameras(), hasLength(1));
      });

      test('left as the call ends: the next one opens no camera', () async {
        await turnOn();
        final gate = Completer<void>();
        call.debugVoiceService.debugAdoptPeerConnection(pc,
            callId: 'c1', peerId: 'peer', localStream: _SlowMic(gate.future));
        final ending = call.handleCallSignal('peer', 'end', 'c1');
        await settle();
        phone(c, away);
        gate.complete();
        await ending;
        (call as _Call).next();
        final s = call.debugVoiceService
          ..debugAdoptPeerConnection(FakeJsepPc('me again'),
              callId: 'c2', peerId: 'peer');
        await s.setSframeKey('peer', Uint8List(32));
        expect(call.cameraComing, isFalse);
        phone(c, back);
        await settle(300);
        expect(openCameras(), isEmpty);
        expect(shown(), isFalse);
      });

      test('a call taken behind the lock opens no camera before they look',
          () async {
        final c = ProviderContainer(
            overrides: hollowTestOverrides(extra: [
          callProvider.overrideWith(_Call.new),
        ]));
        phone(c, away);
        final call = c.read(callProvider.notifier);
        final s = call.debugVoiceService
          ..debugCryptorFactory = FakeFrameCryptorFactory()
          ..debugAdoptPeerConnection(FakeJsepPc('me too'),
              callId: 'c1', peerId: 'peer');
        await s.setSframeKey('peer', Uint8List(32));
        expect(await s.setVideo(true), isFalse);
        await call.setVideo(true);
        expect(cameraSteps(), isEmpty);
        expect(call.cameraComing, isTrue);
        phone(c, back);
        await until(() => c.read(callProvider).isVideoEnabled);
        expect(openCameras(), hasLength(1));
        await call.endCall();
        c.dispose();
      });

      test('it never comes on in the next call', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        await call.endCall();
        (call as _Call).next();
        final s = call.debugVoiceService
          ..debugAdoptPeerConnection(FakeJsepPc('me again'),
              callId: 'c2', peerId: 'peer');
        await s.setSframeKey('peer', Uint8List(32));
        phone(c, back);
        await settle(300);
        expect(cameraSteps(), hasLength(2));
        expect(shown(), isFalse);
      });

      test('nothing opens or is told once the call is being ended', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        final gate = Completer<void>();
        call.debugVoiceService.debugAdoptPeerConnection(pc,
            callId: 'c1', peerId: 'peer', localStream: _SlowMic(gate.future));
        final ending = call.handleCallSignal('peer', 'end', 'c1');
        await settle();
        phone(c, back);
        await settle();
        gate.complete();
        await ending;
        await settle();
        expect(cameraSteps(), hasLength(2));
        expect(c.read(cameraStayedOffProvider), 0);
      });

      test('blur is asked for again, and "without blur" still counts',
          () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await turnOn();
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked, [true, true]);
        await call.setVideo(true, withoutBlur: true);
        await settle();
        phone(c, away);
        await isOff();
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked, [true, true, false]);
        expect(c.read(cameraBlurWaivedProvider), isTrue);
      });

      test('no blur on return: off, and said once', () async {
        await c.read(cameraBlurProvider.notifier).choose(true);
        await turnOn();
        phone(c, away);
        await isOff();
        fakeBlur.refusesOpen = true;
        var said = 0;
        c.listen(cameraBlurNewsProvider, (_, _) => said++);
        phone(c, back);
        await until(() => said > 0);
        await isOff();
        expect((said, news()), (1, CameraBlurProblem.notStarted));
        expect(c.read(cameraStayedOffProvider), 0);
      });

      test('left again before it is back: nothing is told, it comes later',
          () async {
        await turnOn();
        phone(c, away);
        await isOff();
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        phone(c, back);
        await until(() => cameraSteps().length == 3);
        phone(c, away);
        gate.complete();
        await isOff();
        expect(c.read(cameraStayedOffProvider), 0);
        expect(call.cameraComing, isTrue);
        phone(c, back);
        await isOn();
      });

      test('no camera on return: off, and said once', () async {
        await turnOn();
        phone(c, away);
        await isOff();
        beforeCamera = (_) async => throw StateError('gone');
        phone(c, back);
        await until(() => c.read(cameraStayedOffProvider) > 0);
        await isOff();
        expect(c.read(cameraStayedOffProvider), 1);
        expect(news(), isNull);
        phone(c, away);
        phone(c, back);
        await settle(200);
        expect(c.read(cameraStayedOffProvider), 1);
      });

      test('a blur that fails as they leave is not told: it is tried again',
          () async {
        await turnOn();
        final gate = Completer<void>();
        fakeBlur.dead = true;
        // The flip holds the camera, so its end waits, and the pause behind it.
        await busy[1].$2(c, gate, call.switchCamera)();
        await c.read(cameraBlurProvider.notifier).choose(true);
        await settle();
        phone(c, away);
        gate.complete();
        await isOff();
        await settle(1500);
        expect(news(), isNull);
        fakeBlur.dead = false;
        phone(c, back);
        await isOn();
        expect(fakeBlur.asked.last, isTrue);
        expect(news(), isNull);
      });
    });

    test('a saved choice that can be read again never turns blur off',
        () async {
      // As if the store had not been open when this app started.
      api.failures = 99;
      c.invalidate(cameraBlurProvider);
      await call.toggleVideo();
      await answerAll();
      expect(c.read(cameraBlurViewProvider).on, isTrue);
      expect(fakeBlur.clear, isEmpty);
      api.failures = 0;
      // What the settings row does as it opens.
      expect(c.read(cameraBlurProvider).hasError, isTrue);
      c
        ..invalidate(cameraBlurProvider)
        ..listen(cameraBlurProvider, (_, _) {});
      await settle(300);
      expect(await c.read(cameraBlurProvider.future), isFalse);
      expect(fakeBlur.clear, isEmpty, reason: 'nobody pressed anything');
      final shown = c.read(cameraBlurViewProvider);
      expect((shown.on, shown.working, shown.chosen), (true, false, true),
          reason: 'the switch says what the camera does');
      // A camera opened for another reason than their press keeps it too.
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      expect(fakeBlur.clear, isEmpty);
      await c.read(cameraDeviceProvider.notifier).setDevice('dev');
      await until(() => cameraSteps().length > 4);
      expect(fakeBlur.clear, isEmpty);
      expect(fakeBlur.asked, everyElement(true));
      await c.read(cameraBlurProvider.notifier).choose(false);
      await settle();
      expect(fakeBlur.clear, hasLength(1), reason: 'their own press does');
    });

    test('an answer that never comes holds the offer back only so long',
        () async {
      await call.toggleVideo();
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(reopened);
      await pc.setLocalDescription(RTCSessionDescription(null, 'rollback'));
      await settle(2200);
      expect(heard('sdp_offer'), hasLength(2));
    });

    test('a camera that never opens again is off on both ends', () async {
      await call.toggleVideo();
      await answerAll();
      beforeCamera = (_) async => throw StateError('gone');
      await c
          .read(cameraResolutionProvider.notifier)
          .choose(CameraResolution.p1080);
      await until(() => !c.read(callProvider).isVideoEnabled);
      expect(c.read(callProvider).isVideoEnabled, isFalse);
      expect(heard('video_state').last.$2['enabled'], isFalse);
      expect(heard('sdp_offer'), hasLength(1),
          reason: 'the far side still waits for a picture');
    });
  });
}

/// A microphone that takes its time to close.
class _SlowMic extends FakeJsepStream {
  _SlowMic(this.gate) : super('mic');
  final Future<void> gate;
  @override
  List<MediaStreamTrack> getTracks() => [];
  @override
  List<MediaStreamTrack> getAudioTracks() => [];
  @override
  List<MediaStreamTrack> getVideoTracks() => [];
  @override
  Future<void> dispose() => gate;
}

class _Call extends CallNotifier {
  @override
  CallState build() => const CallState(
      status: CallStatus.active,
      peerId: 'peer',
      callId: 'c1',
      direction: CallDirection.outgoing);

  void next() => state = const CallState(
      status: CallStatus.active,
      peerId: 'peer',
      callId: 'c2',
      direction: CallDirection.outgoing);

  @override
  VoiceService createVoiceService() =>
      VoiceService(localPeerId: 'me', iceServers: const {});
}

class _Api implements RustLibApi {
  final rows = <String, String>{};
  final signals = <(String, Map<String, dynamic>)>[];

  /// To whom, which, what.
  final roomSignals = <(String, String, Map<String, dynamic>)>[];

  /// How many reads of the camera settings still fail.
  int failures = 0;

  @override
  Future<String?> crateApiNetworkGetLocalDevicePeerId() async => 'me';

  @override
  Future<String?> crateApiStorageLoadSetting({required String key}) async {
    if (key.startsWith('camera_') && failures > 0) {
      failures--;
      throw 'Message store is not open';
    }
    return rows[key];
  }

  @override
  Future<void> crateApiStorageSaveSetting(
          {required String key, required String value}) async =>
      rows[key] = value;

  @override
  dynamic noSuchMethod(Invocation invocation) {
    final name = invocation.memberName.toString();
    if (name.contains('crateApiNetworkVoiceChannelSendSignal')) {
      final args = invocation.namedArguments;
      final payload = jsonDecode('${args[#payload]}');
      roomSignals.add((
        '${args[#peerId]}',
        '${args[#signalType]}',
        payload is Map<String, dynamic> ? payload : {'raw': payload}
      ));
    }
    if (name.contains('crateApiNetworkCallSendSignal')) {
      final payload = '${invocation.namedArguments[#payload]}';
      signals.add((
        '${invocation.namedArguments[#signalType]}',
        payload.startsWith('{')
            ? jsonDecode(payload) as Map<String, dynamic>
            : {'raw': payload}
      ));
    }
    return name.contains('crateApi')
        ? Future<Null>.value()
        : super.noSuchMethod(invocation);
  }
}
