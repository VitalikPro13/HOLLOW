import 'dart:async';

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_blur.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_blur.dart';
import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// Background blur (#31) in a real call and a real room over a fake native
/// side: with blur on no clear camera is ever on a sender, a filter that fails
/// ends the camera on both ends, and the person can switch it at any time.
late WireApi wire;

/// The same questions for a call and for a room.
abstract class _End {
  FakeJsepPc get leg;
  final lives = <CameraBlurLive?>[];
  final problems = <CameraBlurProblem>[];
  var saved = false;
  var mode = const CameraMode(CameraResolution.p720);
  int lost = 0;
  final waived = <bool>[];

  /// Again on the same service, as the next call or room is.
  Future<void> open();
  Future<bool> on({bool withoutBlur = false});
  Future<void> off();
  bool get isOn;
  Future<void> blur(bool on);
  Future<void> device(String id);
  Future<void> choose(CameraMode mode);
  Future<void> flip();
  Future<void> away(bool on);
  Future<void> close();

  Iterable<FakeJsepSender> get senders => leg.live
      .where((t) => t.kind == 'video' && t.sender.track != null)
      .map((t) => t.sender);

  /// Cameras on a sender that send the room as it is.
  List<String> get clearOnWire => [
        for (final s in senders)
          if (s.track!.enabled && fakeBlur.clear.contains(s.track!.id))
            s.track!.id!,
      ];
}

class _CallEnd extends _End {
  late final VoiceService s = VoiceService(localPeerId: 'a', iceServers: const {})
    ..debugCryptorFactory = FakeFrameCryptorFactory()
    ..cameraModeFor = (() async => mode)
    ..cameraBlurFor = (() async => saved)
    ..onCameraBlur = lives.add
    ..onCameraBlurProblem = problems.add
    ..onCameraBlurWaived = waived.add
    ..onCameraChange = (c) {
      if (c == CameraChange.lost) lost++;
    };
  @override
  late FakeJsepPc leg;

  @override
  Future<void> open() async {
    leg = FakeJsepPc('a');
    final mic = await navigator.mediaDevices
        .getUserMedia({'audio': true, 'video': false});
    await leg.addTrack(mic.getAudioTracks().first, mic);
    s.debugAdoptPeerConnection(leg,
        callId: 'c1', localStream: mic, peerId: 'b');
    final far = FakeJsepPc('b');
    final offer = await leg.createOffer();
    await leg.setLocalDescription(offer);
    await far.setRemoteDescription(offer);
    final answer = await far.createAnswer();
    await far.setLocalDescription(answer);
    await leg.setRemoteDescription(answer);
    await s.setSframeKey('b', Uint8List(32));
  }

  @override
  Future<bool> on({bool withoutBlur = false}) =>
      s.setVideo(true, withoutBlur: withoutBlur);
  @override
  Future<void> off() async => expect(await s.setVideo(false), isFalse);
  @override
  bool get isOn => s.isVideoEnabled;
  @override
  Future<void> blur(bool on) => s.setCameraBlur(saved = on);
  @override
  Future<void> device(String id) => s.setCameraDevice(id);
  @override
  Future<void> choose(CameraMode m) => s.setCameraMode(mode = m);
  @override
  Future<void> flip() => s.switchCamera();
  @override
  Future<void> away(bool on) => s.setAway(on);
  @override
  Future<void> close() => s.endCall();
}

class _RoomEnd extends _End {
  late VoiceChannelService a, b;
  final built = <FakeJsepPc>[];
  late Map<String, VoiceChannelService> members;

  @override
  FakeJsepPc get leg => built.lastWhere((p) => p.name.startsWith('a#'));

  @override
  Future<void> open() async {
    wire.queue.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    a = newMember('a', built)
      ..cameraModeFor = (() async => mode)
      ..cameraBlurFor = (() async => saved)
      ..onCameraBlur = lives.add
      ..onCameraBlurProblem = problems.add
      ..onCameraBlurWaived = waived.add
      ..onCameraLost = () => lost++;
    b = newMember('b', built);
    members = {'a': a, 'b': b};
    await a.startAudio('srv', 'vc');
    await b.startAudio('srv', 'vc');
    await a.setSframeKey(1, Uint8List(32));
    await b.setSframeKey(1, Uint8List(32));
    await a.connectToPeer('b');
    await pump(wire, members);
  }

  @override
  Future<bool> on({bool withoutBlur = false}) async {
    final stream = await a.startCamera(withoutBlur: withoutBlur);
    await pump(wire, members);
    return stream != null;
  }

  @override
  Future<void> off() async {
    await a.stopCamera();
    await pump(wire, members);
  }

  @override
  bool get isOn => a.isCameraOn;
  @override
  Future<void> blur(bool on) => a.setCameraBlur(saved = on);
  @override
  Future<void> device(String id) async {
    await a.setCameraDevice(id);
    await pump(wire, members);
  }

  @override
  Future<void> choose(CameraMode m) async {
    await a.setCameraMode(mode = m);
    await pump(wire, members);
  }

  @override
  Future<void> flip() => a.switchCamera();
  @override
  Future<void> away(bool on) async {
    await a.setAway(on);
    await pump(wire, members);
  }

  @override
  Future<void> close() async {
    await a.closeAll();
    await b.closeAll();
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  Future<void> until(bool Function() ok) async {
    for (var i = 0; i < 300 && !ok(); i++) {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
  }

  const p1080 = CameraMode(CameraResolution.p1080);

  for (final (name, make) in <(String, _End Function())>[
    ('a call', _CallEnd.new),
    ('a room', _RoomEnd.new),
  ]) {
    group('$name:', () {
      late _End end;

      setUp(() async {
        CameraLane.debugForgetCameras();
        CameraLane.debugStaysOpen = false;
        CameraLane.debugFiltersBeforeCap = false;
        FakeJsepPc.modelReceivers = true;
        mockNativeMic();
        end = make();
        await end.open();
      });
      tearDown(() async {
        await end.close();
        expect(openCameras(), isEmpty, reason: 'a camera outlived its owner');
        expect(end.lives.lastOrNull, isNull);
        FakeJsepPc.modelReceivers = false;
        CameraLane.debugStaysOpen = null;
        CameraLane.debugFiltersBeforeCap = null;
      });

      /// Looks for a clear camera on a sender every millisecond of [body].
      Future<void> neverClear(Future<void> Function() body) async {
        final seen = <String>{};
        final watch = Timer.periodic(const Duration(milliseconds: 1),
            (_) => seen.addAll(end.clearOnWire));
        await body();
        await Future<void>.delayed(const Duration(milliseconds: 30));
        watch.cancel();
        expect(seen, isEmpty, reason: 'the room was sent as it is');
      }

      test('the saved choice opens it blurred, whatever opens it', () async {
        end.saved = true;
        await neverClear(() async {
          expect(await end.on(), isTrue);
          expect(end.lives.last, const CameraBlurLive(on: true));
          await end.device('dev');
          await end.choose(p1080);
          await end.off();
          expect(end.lives.last, isNull);
          expect(await end.on(), isTrue);
        });
        expect(cameraSteps().where((s) => s.startsWith('open')), hasLength(4));
        expect(fakeBlur.asked, everyElement(true));
        expect(fakeBlur.clear, isEmpty);
      });

      test('with the phone away it is closed, and none opens', () async {
        expect(await end.on(), isTrue);
        await end.away(true);
        expect(end.isOn, isFalse);
        expect(openCameras(), isEmpty);
        expect(end.senders, isEmpty);
        final steps = cameraSteps().length;
        expect(await end.on(), isFalse);
        await end.device('dev');
        await end.choose(p1080);
        expect(cameraSteps(), hasLength(steps));
        await end.away(false);
        expect(cameraSteps(), hasLength(steps),
            reason: 'whoever knows what the person wants turns it on');
        expect(await end.on(), isTrue);
        expect(end.lost, 0);
        expect(end.problems, isEmpty);
      });

      test('one that lands after the person left never gets a sender',
          () async {
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final sent = <String>{};
        final watch = Timer.periodic(const Duration(milliseconds: 1),
            (_) => sent.addAll(end.senders.map((s) => s.track!.id!)));
        final opening = end.on();
        await until(() => cameraSteps().isNotEmpty);
        final leaving = end.away(true);
        gate.complete();
        expect(await opening, isFalse);
        await leaving;
        watch.cancel();
        expect(sent, isEmpty);
        expect(openCameras(), isEmpty);
      });

      test('back before it was closed, it runs on', () async {
        expect(await end.on(), isTrue);
        await Future.wait([end.away(true), end.away(false)]);
        expect(end.isOn, isTrue);
        expect(cameraSteps(), hasLength(1));
        expect(end.senders, hasLength(1));
      });

      test('no blur, no camera, and no second try', () async {
        end.saved = true;
        fakeBlur.refusesOpen = true;
        expect(await end.on(), isFalse);
        expect(end.isOn, isFalse);
        expect(end.senders, isEmpty);
        expect(fakeBlur.asked, [true]);
        expect(end.problems, [CameraBlurProblem.notStarted]);
        // Their own press, and the camera opens as it is.
        await end.blur(false);
        expect(await end.on(), isTrue);
        expect(fakeBlur.asked, [true, false]);
      });

      test('a camera that does not say it blurs never gets a sender', () async {
        end.saved = true;
        fakeBlur.opensAs = (_) => null;
        await neverClear(() async => expect(await end.on(), isFalse));
        expect(openCameras(), isEmpty);
        expect(end.problems, [CameraBlurProblem.notStarted]);
      });

      test('switched on and off while it runs, the camera stays', () async {
        expect(await end.on(), isTrue);
        expect(end.lives.last, const CameraBlurLive(on: false));
        final steps = cameraSteps().length;
        await end.blur(true);
        expect(end.lives.last, const CameraBlurLive(on: true));
        expect(end.clearOnWire, isEmpty);
        await end.blur(false);
        expect(end.lives.last, const CameraBlurLive(on: false));
        expect(cameraSteps(), hasLength(steps));
        expect(end.isOn, isTrue);
        expect(end.clearOnWire, ['cam-0'], reason: 'this test can see one');
      });

      test('a filter that will not switch on ends the camera', () async {
        expect(await end.on(), isTrue);
        fakeBlur.dead = true;
        await end.blur(true);
        await until(() => end.lost > 0);
        expect(end.isOn, isFalse);
        expect(end.lost, 1);
        expect(end.senders, isEmpty);
        expect(openCameras(), isEmpty);
        expect(end.problems, [CameraBlurProblem.stopped]);
      });

      test('a filter that dies under a running camera ends it', () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only.sent = 30;
        final frames =
            Timer.periodic(const Duration(milliseconds: 100), (_) {
          for (final id in openCameras()) {
            fakeBlur.camera(id)
              ..held += 3
              ..msSinceSent += 100;
          }
        });
        await until(() => end.lost > 0);
        frames.cancel();
        expect(end.isOn, isFalse);
        expect(end.lost, 1);
        expect(openCameras(), isEmpty);
        expect(end.problems, [CameraBlurProblem.stopped]);
      });

      for (final (name, set) in <(String, void Function())>[
        ('a picture that hangs', () => fakeBlur.hung = true),
        ('no answer at all', () => fakeBlur.mute = true),
      ]) {
        test('off, with $name: the camera ends instead of standing still',
            () async {
          end.saved = true;
          expect(await end.on(), isTrue);
          fakeBlur.only
            ..sent = 30
            ..msSinceSent = 1500;
          set();
          await neverClear(() async {
            await end.blur(false);
            await until(() => end.lost > 0);
          });
          expect(end.isOn, isFalse);
          expect(end.problems, [CameraBlurProblem.stopped]);
          expect(openCameras(), isEmpty);
        });
      }

      test('on, pressed while another camera opens: on both', () async {
        expect(await end.on(), isTrue);
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final switching = end.device('dev');
        await until(() => cameraSteps().length == 2);
        await end.blur(true);
        expect(fakeBlur.clear, isEmpty,
            reason: 'the old camera still runs meanwhile');
        await neverClear(() async {
          gate.complete();
          await switching;
        });
        expect(end.isOn, isTrue);
        expect(fakeBlur.clear, isEmpty);
      });

      test('a new camera without blur leaves the old one running', () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.refusesOpen = true;
        await neverClear(() => end.device('dev'));
        expect(end.isOn, isTrue);
        expect(openCameras(), {'cam-0'});
        expect(end.problems, [CameraBlurProblem.kept],
            reason: 'never that the camera stayed off');
      });

      test('no new camera either, and the old one dying: one word, "off"',
          () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final switching = end.device('dev');
        await until(() => cameraSteps().length == 2);
        fakeBlur.camera('cam-0').on = false;
        await Future<void>.delayed(const Duration(milliseconds: 1500));
        fakeBlur.refusesOpen = true;
        gate.complete();
        await switching;
        await until(() => end.lost > 0);
        expect(end.isOn, isFalse);
        expect(openCameras(), isEmpty);
        expect(end.problems, [CameraBlurProblem.stopped]);
      });

      test('"without blur" counts for this one only, whatever is saved',
          () async {
        end.saved = true;
        fakeBlur.refusesOpen = true;
        expect(await end.on(), isFalse);
        expect(end.waived, isEmpty);
        expect(await end.on(withoutBlur: true), isTrue);
        expect(end.waived, [true]);
        expect(end.lives.last, const CameraBlurLive(on: false));
        await end.device('dev');
        await end.choose(p1080);
        await end.off();
        expect(await end.on(), isTrue);
        expect(fakeBlur.asked, [true, false, false, false, false]);
        expect(end.problems, [CameraBlurProblem.notStarted]);

        await end.close();
        expect(end.waived, [true, false]);
        await end.open();
        await neverClear(() async => expect(await end.on(), isFalse));
        expect(fakeBlur.asked.last, isTrue, reason: 'the next one asks again');
        expect(end.problems.last, CameraBlurProblem.notStarted);
      });

      test('a saved "off" read under a running camera never turns blur off',
          () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        // Read as "on" before the store opened, say; nobody pressed anything.
        end.saved = false;
        await neverClear(() => end.device('dev'));
        await neverClear(() => end.choose(p1080));
        expect(fakeBlur.asked, [true, true, true]);
      });

      test('blur pressed on after all ends "without blur"', () async {
        end.saved = true;
        fakeBlur.refusesOpen = true;
        expect(await end.on(withoutBlur: true), isTrue);
        fakeBlur.refusesOpen = false;
        await end.blur(true);
        expect(end.waived, [true, false]);
        expect(fakeBlur.clear, isEmpty);
        await neverClear(() => end.choose(p1080));
        expect(fakeBlur.asked.last, isTrue);
      });

      test('blur turned off while a slower camera opens for it: full rate',
          () async {
        CameraLane.debugFiltersBeforeCap = true;
        end.saved = true;
        expect(await end.on(), isTrue);
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        fakeBlur.only
          ..level = 2
          ..msAverage = 16
          ..sent = 30;
        await until(() => cameraSteps().last.contains('@20'));
        beforeCamera = null;
        await end.blur(false);
        gate.complete();
        await until(() =>
            cameraSteps().last.contains('@30') && openCameras().isNotEmpty);
        expect(cameraSteps().last, contains('@30'));
        await until(() => end.senders.isNotEmpty);
        expect(end.isOn, isTrue);
      });

      test('"without blur" after a slower camera: full rate', () async {
        CameraLane.debugFiltersBeforeCap = true;
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only
          ..level = 2
          ..msAverage = 16
          ..sent = 30;
        await until(() =>
            cameraSteps().last.contains('@20') && openCameras().isNotEmpty);
        await end.off();
        expect(await end.on(withoutBlur: true), isTrue);
        expect(cameraSteps().last, contains('@30'));
      });

      test('an old camera that dies never ends the one that replaced it',
          () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only
          ..sent = 30
          ..held = 5;
        final gate = Completer<void>();
        beforeCamera = (_) => gate.future;
        final switching = end.device('dev');
        await until(() => cameraSteps().length == 2);
        final frames = Timer.periodic(const Duration(milliseconds: 100), (_) {
          if (!openCameras().contains('cam-0')) return;
          fakeBlur.camera('cam-0')
            ..held += 3
            ..msSinceSent += 100;
        });
        // Long enough to be found dead, and said again.
        await Future<void>.delayed(const Duration(seconds: 4));
        gate.complete();
        await switching;
        await Future<void>.delayed(const Duration(milliseconds: 300));
        frames.cancel();
        expect(openCameras(), {'cam-1'}, reason: 'the new camera works');
        expect(end.isOn, isTrue);
        expect(end.lost, 0);
        expect(end.problems, isEmpty, reason: 'no camera went off');
      });

      for (final (name, act) in <(String, Future<void> Function(_End))>[
        ('refused', (e) {
          fakeBlur.dead = true;
          return e.blur(true);
        }),
        ('never answered', (e) {
          fakeBlur.mute = true;
          return e.blur(true);
        }),
        ('taken back by native', (e) async {
          await e.blur(true);
          fakeBlur.camera('cam-0').on = false;
        }),
      ]) {
        test('"on", $name: nothing of the room from then on, long before the '
            'camera is closed', () async {
          expect(await end.on(), isTrue);
          final gate = Completer<void>();
          beforeCamera = (_) => gate.future;
          final switching = end.device('dev');
          await until(() => cameraSteps().length == 2);
          await act(end);
          await until(() => end.clearOnWire.isEmpty);
          expect(end.clearOnWire, isEmpty);
          expect(openCameras(), contains('cam-0'),
              reason: 'the rest still waits for its turn');
          fakeBlur
            ..dead = false
            ..mute = false;
          gate.complete();
          await switching;
        });
      }

      test('a bigger size that gives no blur ends the camera', () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.opensAs = (_) => false;
        await neverClear(() => end.choose(p1080));
        await until(() => end.lost > 0);
        expect(end.isOn, isFalse);
        expect(openCameras(), isEmpty);
        expect(end.problems, [CameraBlurProblem.stopped]);
      });

      test('a flip is waited for', () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only.sent = 30;
        fakeBlur.duringFlip = () async {
          // Held back all the time, so every reading would find more.
          for (var i = 0; i < 34; i++) {
            fakeBlur.only
              ..held += 3
              ..msSinceSent += 100;
            await Future<void>.delayed(const Duration(milliseconds: 100));
          }
        };
        await end.flip();
        fakeBlur.only
          ..sent += 30
          ..msSinceSent = 20;
        await Future<void>.delayed(const Duration(milliseconds: 1200));
        expect(end.isOn, isTrue);
        expect(end.problems, isEmpty);
      });

      test('a slow filter gets fewer pictures a second', () async {
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only
          ..level = 2
          ..msAverage = 16
          ..sent = 30;
        int fps() => switch (end) {
              _CallEnd(:final s) => s.cameraLadderNow,
              _RoomEnd(:final a) => a.cameraLadderNow,
              _ => throw StateError('no such end'),
            }
                .first
                .maxFramerate;
        await until(() => fps() == 20);
        expect(fps(), 20);
        expect(cameraSteps(), hasLength(1), reason: 'not opened again for it');
        await end.blur(false);
        expect(fps(), 30);
      });

      test('Apple opens a slower camera for it, blurred', () async {
        CameraLane.debugFiltersBeforeCap = true;
        end.saved = true;
        expect(await end.on(), isTrue);
        fakeBlur.only
          ..level = 2
          ..msAverage = 16
          ..sent = 30;
        await neverClear(() => until(() =>
            cameraSteps().last.contains('@20') && openCameras().isNotEmpty));
        expect(cameraSteps().last, startsWith('open 1280x720@20'));
        expect(end.isOn, isTrue);
        expect(end.problems, isEmpty);
      });

      group('Linux, one camera for the whole time:', () {
        setUp(() => CameraLane.debugStaysOpen = true);

        test('off, blur on, on again: blurred before anybody sees it',
            () async {
          expect(await end.on(), isTrue);
          await end.off();
          expect(end.lives.last, isNull);
          await neverClear(() async {
            await end.blur(true);
            expect(await end.on(), isTrue);
          });
          expect(cameraSteps(), hasLength(1));
          expect(end.lives.last, const CameraBlurLive(on: true));
        });

        test('a dead filter keeps it off until the person says so', () async {
          expect(await end.on(), isTrue);
          fakeBlur.dead = true;
          await end.blur(true);
          await until(() => end.lost > 0);
          expect(end.isOn, isFalse);
          await neverClear(() async {
            expect(await end.on(), isFalse);
            expect(await end.on(), isFalse);
          });
          expect(end.problems.last, CameraBlurProblem.notStarted);
          await end.blur(false);
          expect(await end.on(), isTrue);
          expect(end.clearOnWire, hasLength(1));
        });
      });
    });
  }

  test('an error that names no blur is not one', () {
    expect('${PlatformException(code: 'x', message: 'busy')}',
        isNot(contains(kBlurUnavailable)));
  });
}
