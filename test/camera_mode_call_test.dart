import 'dart:async';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// The chosen camera size and rate in a 1:1 call: what the camera is opened
/// as, the rung it starts on, and a change while it is on. A bigger mode opens
/// the camera again, sealed before the call owner may offer it.
const _p480 = CameraMode(CameraResolution.p480);
const _p720 = CameraMode(CameraResolution.p720);
const _p1080 = CameraMode(CameraResolution.p1080);
const _p1080f60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);

bool sends(FakeJsepTransceiver t) =>
    t.current == TransceiverDirection.SendRecv ||
    t.current == TransceiverDirection.SendOnly;

Future<void> until(bool Function() ok) async {
  for (var i = 0; i < 200 && !ok(); i++) {
    await Future<void>.delayed(const Duration(milliseconds: 2));
  }
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: WireApi()));

  late FakeJsepPc pa, pb;
  late VoiceService sa, sb;
  late FakeFrameCryptorFactory nativeA, nativeB;
  late CameraMode saved;
  late List<CameraChange> changes;
  late List<({List<VideoRung> ladder, bool started})> ladders;
  late List<bool> sealedAtChange;

  Iterable<FakeJsepTransceiver> cams(FakeJsepPc pc) =>
      pc.live.where((t) => t.kind == 'video' && t.sender.track != null);

  Future<(VoiceService, FakeJsepPc)> end(
      String id, String peer, FakeFrameCryptorFactory native) async {
    final svc = VoiceService(localPeerId: id, iceServers: const {})
      ..debugCryptorFactory = native;
    final pc = FakeJsepPc(id);
    final stream = await navigator.mediaDevices
        .getUserMedia({'audio': true, 'video': false});
    await pc.addTrack(stream.getAudioTracks().first, stream);
    svc.debugAdoptPeerConnection(pc,
        callId: 'c1', localStream: stream, peerId: peer);
    return (svc, pc);
  }

  Future<void> renegotiate(VoiceService from, VoiceService to) async {
    final offer = await from.createRenegotiationOffer();
    final answer = await to.handleRenegotiationOffer(offer!);
    await from.handleAnswer(answer!);
    await Future<void>.delayed(const Duration(milliseconds: 60));
  }

  setUp(() async {
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    FakeJsepPc.modelReceivers = true;
    mockNativeMic();
    nativeA = FakeFrameCryptorFactory();
    nativeB = FakeFrameCryptorFactory();
    (sa, pa) = await end('a', 'b', nativeA);
    (sb, pb) = await end('b', 'a', nativeB);
    final offer = await pa.createOffer();
    await pa.setLocalDescription(offer);
    await pb.setRemoteDescription(offer);
    final answer = await pb.createAnswer();
    await pb.setLocalDescription(answer);
    await pa.setRemoteDescription(answer);
    await sa.setSframeKey('b', Uint8List(32));
    await sb.setSframeKey('a', Uint8List(32));
    saved = _p720;
    changes = [];
    ladders = [];
    sealedAtChange = [];
    sa
      ..cameraModeFor = (() async => saved)
      ..onCameraLadder = ((ladder, {required started}) =>
          ladders.add((ladder: ladder, started: started)))
      ..onCameraChange = (change) {
        changes.add(change);
        sealedAtChange.add(cams(pa).every((t) => nativeA.seals(t.sender)));
      };
  });

  tearDown(() async {
    await sa.endCall();
    await sb.endCall();
    expect(openCameras(), isEmpty, reason: 'a camera outlived its call');
    FakeJsepPc.modelReceivers = false;
    CameraLane.debugStaysOpen = null;
  });

  Future<void> cameraOn() async {
    expect(await sa.toggleVideo(), isTrue);
    await renegotiate(sa, sb);
  }

  Future<void> choose(CameraMode mode) {
    saved = mode;
    return sa.setCameraMode(mode);
  }

  void expectSeen(String when) {
    final cam = cams(pa).single;
    final far = pb.live.where((t) => t.mid == cam.mid).single;
    expect(pa.deliversTo(pb, cam.sender.track!.id!), isTrue, reason: when);
    expect(nativeA.seals(cam.sender), isTrue, reason: 'sealed, $when');
    expect(nativeB.opens(far.receiver), isTrue, reason: 'opened, $when');
    expect(openCameras(), {cam.sender.track!.id}, reason: when);
  }

  /// Whether the held camera was asked for; null while none is held.
  bool? waiting;
  setUp(() => waiting = null);

  Completer<void> holdOpen(String size) {
    final gate = Completer<void>();
    waiting = false;
    beforeCamera = (asked) async {
      if (!asked.contains(size) || gate.isCompleted) return;
      waiting = true;
      await gate.future;
    };
    return gate;
  }

  /// Long enough for a held camera to be asked for, however slow the machine.
  Future<void> beat() async {
    await Future<void>.delayed(const Duration(milliseconds: 60));
    for (var i = 0; i < 250 && waiting == false; i++) {
      await Future<void>.delayed(const Duration(milliseconds: 20));
    }
  }

  test('the capture asks for the saved mode, on a device switch too', () async {
    saved = _p1080f60;
    await cameraOn();
    expect(await sa.setCameraDevice('dev'), isTrue);
    await renegotiate(sa, sb);
    expect(cameraSteps().where((s) => s.startsWith('open')),
        ['open 1920x1080@60 user', 'open 1920x1080@60 dev']);
    expectSeen('after the switch');
  });

  test('a camera that will not open so opens the way it always did', () async {
    saved = _p1080f60;
    beforeCamera = (asked) async {
      if (!asked.contains('640x480')) throw StateError('no');
    };
    await cameraOn();
    expect(cameraSteps(), ['open 1920x1080@60 user', 'open 640x480@30 user']);
    expect(sa.cameraLadderNow, kCameraLadder);
  });

  test('a camera that starts takes the start rung, held once it can be',
      () async {
    saved = _p1080;
    await cameraOn();
    expect(ladders.single.started, isTrue);
    expect(ladders.single.ladder, cameraLadder(_p1080));
    expect(cams(pa).single.sender.heldBps, kCameraStartBps);
    // The link then falls, and the camera goes off and on.
    await sa.applyVideoRung(kCameraLadder[2]);
    expect(await sa.toggleVideo(), isFalse);
    await renegotiate(sa, sb);
    await cameraOn();
    expect(cams(pa).single.sender.heldBps, kCameraStartBps);
  });

  test('the rung is held after the peer\'s own offer as well', () async {
    await cameraOn();
    await sa.applyVideoRung(kCameraLadder[1]);
    cams(pa).single.sender.heldBps = null;
    await renegotiate(sb, sa);
    expect(cams(pa).single.sender.heldBps, 380000);
  });

  for (final linux in [false, true]) {
    test('a smaller choice is a smaller ladder at once'
        '${linux ? ', on Linux too' : ''}', () async {
      CameraLane.debugStaysOpen = linux;
      saved = _p1080;
      await cameraOn();
      ladders.clear();
      await choose(_p480);
      expect(ladders.single,
          (ladder: ladders.single.ladder, started: false));
      expect(ladders.single.ladder, cameraLadder(_p480, capturedLines: 1080));
      expect(cameraSteps(), hasLength(1));
      expect(changes, isEmpty);
    });
  }

  test('a bigger choice opens the camera again, sealed before it is offered',
      () async {
    await cameraOn();
    final preview = sa.localRenderer;
    ladders.clear();
    final held = <int>[];
    beforeCamera = (_) async => held.add(cams(pa).length);
    await choose(_p1080);
    expect(held, [0],
        reason: 'native runs a capture on while a sender holds its track');
    expect(changes, [CameraChange.reopened]);
    expect(sealedAtChange, [true]);
    expect(cams(pa), hasLength(1));
    await renegotiate(sa, sb);
    expect(cameraSteps(), [
      'open 1280x720@30 user',
      'stop cam-0',
      'open 1920x1080@30 user',
    ]);
    expectSeen('in the new size');
    expect(ladders.last.started, isTrue);
    expect(ladders.last.ladder, cameraLadder(_p1080));
    expect(cams(pa).single.sender.heldBps, kCameraStartBps);
    expect(identical(sa.localRenderer, preview), isTrue,
        reason: 'the screens hold this one');
  });

  test('a bigger choice waits for the next call on Linux', () async {
    CameraLane.debugStaysOpen = true;
    await cameraOn();
    await choose(_p1080);
    expect(await sa.toggleVideo(), isFalse);
    expect(await sa.toggleVideo(), isTrue);
    expect(cameraSteps(), ['open 1280x720@30 user']);
    expect(changes, isEmpty);
  });

  test('a choice made while the camera is off waits for its next start',
      () async {
    await choose(_p1080);
    expect(cameraSteps(), isEmpty);
    await cameraOn();
    expect(cameraSteps(), ['open 1920x1080@30 user']);
  });

  test('a mode the camera refuses goes back to the one before', () async {
    await cameraOn();
    beforeCamera = (asked) async {
      if (asked.contains('1920')) throw StateError('no such mode');
    };
    await choose(_p1080);
    await renegotiate(sa, sb);
    expect(changes, [CameraChange.reopened]);
    expect(cameraSteps().last, 'open 1280x720@30 user');
    expectSeen('back in the old size');
    expect(sa.cameraLadderNow, cameraLadder(_p720));
    await sa.setCameraMode(_p1080);
    expect(cameraSteps(), hasLength(4), reason: 'it said no already');
  });

  test('with no way back the camera is off', () async {
    await cameraOn();
    beforeCamera = (_) async => throw StateError('gone');
    await choose(_p1080);
    expect(changes, [CameraChange.lost]);
    expect(sa.isVideoEnabled, isFalse);
    expect(sa.localRenderer, isNull);
    expect(cams(pa), isEmpty);
    beforeCamera = null;
    await renegotiate(sa, sb);
    await cameraOn();
    expectSeen('turned on again');
  });

  group('a camera that cannot be sealed is off, never out in clear:', () {
    setUp(() async {
      beforeCamera = null;
    });
    void unsealable() =>
        nativeA.failSender = (s) => s.track?.kind == 'video';

    test('turned on', () async {
      unsealable();
      expect(await sa.toggleVideo(), isFalse);
      expect(cams(pa), isEmpty);
      expect(openCameras(), isEmpty);
    });

    test('switched to another device', () async {
      await cameraOn();
      unsealable();
      expect(await sa.setCameraDevice('dev'), isFalse);
      expect(changes, [CameraChange.lost]);
      expect(cams(pa), isEmpty);
      expect(openCameras(), isEmpty);
    });

    test('opened in a bigger mode', () async {
      await cameraOn();
      unsealable();
      await choose(_p1080);
      expect(changes, [CameraChange.lost]);
      expect(cams(pa), isEmpty);
      expect(openCameras(), isEmpty);
    });
  });

  /// Cameras native may send now without a cryptor of ours.
  List<String> inClear() => [
        for (final t in cams(pa))
          if (sends(t) && t.sender.track!.enabled && !nativeA.seals(t.sender))
            t.sender.track!.id!,
      ];

  /// Looks at [inClear] every millisecond while [body] runs.
  Future<Set<String>> clearDuring(Future<void> Function() body) async {
    final seen = <String>{};
    final watch = Timer.periodic(
        const Duration(milliseconds: 1), (_) => seen.addAll(inClear()));
    await body();
    await Future<void>.delayed(const Duration(milliseconds: 30));
    watch.cancel();
    return seen..addAll(inClear());
  }

  group('after an ICE restart', () {
    test('the camera goes on as it was, sealed all along', () async {
      await cameraOn();
      final before = nativeA.made.length;
      final track = cams(pa).single.sender.track!;
      var dark = false;
      final watch = Timer.periodic(
          const Duration(milliseconds: 1), (_) => dark |= !track.enabled);
      expect(await clearDuring(sa.healSframeAfterTransportRebuild), isEmpty);
      watch.cancel();
      expect(dark, isFalse, reason: 'the picture went black');
      expect(nativeA.made.skip(before).where((c) => c.sender != null), isEmpty,
          reason: 'a restart keeps the senders and their cryptors');
      expect(changes, isEmpty);
      expectSeen('after the restart');
    });

    test('native that makes no cryptor any more takes no camera away',
        () async {
      await cameraOn();
      nativeA.failSender = (s) => true;
      await sa.healSframeAfterTransportRebuild();
      expect(sa.isVideoEnabled, isTrue);
      expect(changes, isEmpty);
      expectSeen('after the restart');
    });

    // The new camera answers this many ms into the restart.
    for (final at in [0, 2, 4, 6, 8, 12, 20, 40]) {
      test('a change of the camera meanwhile stays sealed ($at ms)', () async {
        await cameraOn();
        expect(await sb.toggleVideo(), isTrue);
        await renegotiate(sb, sa);
        final gate = holdOpen('1920');
        final change = choose(_p1080);
        await beat();
        final heal = sa.healSframeAfterTransportRebuild();
        await Future<void>.delayed(Duration(milliseconds: at));
        gate.complete();
        await change;
        await heal;
        await beat();
        await renegotiate(sa, sb);
        expect(inClear(), isEmpty);
        expect(cams(pa), hasLength(1));
        expect(sa.isVideoEnabled, isTrue);
      });
    }

    test('a Linux camera that is off stays dark', () async {
      CameraLane.debugStaysOpen = true;
      await cameraOn();
      expect(await sa.toggleVideo(), isFalse);
      await sa.healSframeAfterTransportRebuild();
      expect(cams(pa).single.sender.track!.enabled, isFalse);
      expect(nativeA.seals(cams(pa).single.sender), isTrue);
    });

    test('a device switch under way finishes first', () async {
      await cameraOn();
      final gate = holdOpen('1280x720@30 dev');
      final switching = sa.setCameraDevice('dev');
      await beat();
      nativeA.failSender = (s) => s.track?.kind == 'video';
      await sa.healSframeAfterTransportRebuild();
      nativeA.failSender = null;
      gate.complete();
      expect(await switching, isTrue);
      await beat();
      expect(sa.isVideoEnabled, isTrue,
          reason: 'the new camera is live while the toggle reads off');
      expect(cams(pa), hasLength(1));
      expect(nativeA.seals(cams(pa).single.sender), isTrue);
    });

    test('a camera prompt nobody answers holds neither the answer nor the '
        'peer\'s picture back', () async {
      expect(await sb.toggleVideo(), isTrue);
      await renegotiate(sb, sa);
      final gate = holdOpen('1280');
      final starting = sa.toggleVideo();
      await beat();
      final made = nativeA.made.length;
      await sa
          .healSframeAfterTransportRebuild()
          .timeout(const Duration(seconds: 3));
      expect(nativeA.made.skip(made).where((c) => c.receiver != null),
          hasLength(2), reason: 'the peer\'s voice and camera');
      gate.complete();
      expect(await starting, isTrue);
    });
  });

  group('a camera that is on its way to its cryptor', () {
    test('is sealed before its codecs are asked for', () async {
      final bare = <bool>[];
      beforeCodecs = () async => bare.add(
          cams(pa).any((t) => !nativeA.seals(t.sender)));
      expect(await sa.toggleVideo(), isTrue);
      expect(bare, isNotEmpty);
      expect(bare, everyElement(isFalse));
    });

    Completer<void> holdSeal() {
      final gate = Completer<void>();
      nativeA.beforeSender =
          (s) async => s.track?.kind == 'video' ? await gate.future : null;
      return gate;
    }

    test('is let out by no answer of ours', () async {
      expect(await sb.toggleVideo(), isTrue);
      final offer = await sb.createRenegotiationOffer();
      final gate = holdSeal();
      final starting = sa.toggleVideo();
      await until(() => cams(pa).isNotEmpty);
      final answering = sa.handleRenegotiationOffer(offer!);
      await beat();
      expect(inClear(), isEmpty, reason: 'the peer\'s offer let it out');
      gate.complete();
      expect(await starting, isTrue);
      await sb.handleAnswer((await answering)!);
      await renegotiate(sa, sb);
      expect(inClear(), isEmpty);
      expect(cams(pa), hasLength(1));
    });

    test('is in no offer of ours', () async {
      final gate = holdSeal();
      final starting = sa.toggleVideo();
      await until(() => cams(pa).isNotEmpty);
      var offered = false;
      final offering = sa.createRenegotiationOffer().then((_) => offered = true);
      await beat();
      expect(offered, isFalse);
      gate.complete();
      await starting;
      await offering;
      expect(cams(pa).every((t) => nativeA.seals(t.sender)), isTrue);
    });
  });

  group('a camera sent again after its section was lost', () {
    Future<void> loseSection() async {
      for (final t in pa.live.where((t) => t.kind == 'video')) {
        t.stopping = true;
      }
      await renegotiate(sb, sa);
    }

    test('goes on a sealed sender', () async {
      await cameraOn();
      expect(await clearDuring(loseSection), isEmpty);
      expect(cams(pa).where((t) => !t.stopping), hasLength(1));
      expect(cams(pa).every((t) => nativeA.seals(t.sender)), isTrue);
    });

    test('goes off when it cannot be sealed', () async {
      await cameraOn();
      nativeA.failSender = (s) => s.track?.kind == 'video';
      expect(await clearDuring(loseSection), isEmpty);
      await beat();
      expect(cams(pa), isEmpty);
      expect(changes, [CameraChange.lost]);
    });

    test('waits for a change under way instead of crossing it', () async {
      await cameraOn();
      final gate = holdOpen('1280x720@30 dev');
      final switching = sa.setCameraDevice('dev');
      await beat();
      final sender = cams(pa).single.sender;
      await loseSection();
      expect(cams(pa).map((t) => t.sender), everyElement(same(sender)),
          reason: 'the old camera was added again under the switch');
      gate.complete();
      expect(await switching, isTrue);
      await beat();
      await renegotiate(sa, sb);
      expect(cams(pa).where((t) => !t.stopping), hasLength(1));
      expect(inClear(), isEmpty);
    });
  });

  /// The camera's cryptor is gone and native makes no other: the next key
  /// finds a camera it cannot seal.
  Future<void> loseSeal() async {
    await sa.frameCryptor!.disableSender('b', kind: 'video');
    nativeA.failSender = (s) => s.track?.kind == 'video';
    await sa.setSframeKey('b', Uint8List(32));
  }

  test('a running camera that lost its seal goes off', () async {
    await cameraOn();
    await loseSeal();
    await beat();
    expect(cams(pa), isEmpty);
    expect(sa.isVideoEnabled, isFalse);
    expect(changes, [CameraChange.lost]);
    expect(openCameras(), isEmpty);
  });

  test('a Linux camera that is off loses a sender that cannot be sealed',
      () async {
    CameraLane.debugStaysOpen = true;
    await cameraOn();
    expect(await sa.toggleVideo(), isFalse);
    await loseSeal();
    await beat();
    expect(cams(pa), isEmpty);
    expect(await sa.toggleVideo(), isFalse, reason: 'still no cryptor');
    expect(cams(pa), isEmpty);
    nativeA.failSender = null;
    expect(await sa.toggleVideo(), isTrue);
    await renegotiate(sa, sb);
    expectSeen('on again');
  });

  test('a camera that will not come off its sender goes dark', () async {
    await cameraOn();
    final track = cams(pa).single.sender.track!;
    pa.removeTrackFails = true;
    await loseSeal();
    await beat();
    expect(inClear(), isEmpty);
    expect(track.enabled, isFalse);
    expect(openCameras(), isEmpty);
    pa.removeTrackFails = false;
  });

  test('nor does one that never got a cryptor send anything but black',
      () async {
    nativeA.failSender = (s) => s.track?.kind == 'video';
    pa.removeTrackFails = true;
    expect(await sa.toggleVideo(), isFalse);
    expect(cams(pa).single.sender.track!.enabled, isFalse);
    pa.removeTrackFails = false;
  });

  test('a Linux camera is sealed again before it is shown again', () async {
    CameraLane.debugStaysOpen = true;
    await cameraOn();
    expect(await sa.toggleVideo(), isFalse);
    pa.removeTrackFails = true;
    await loseSeal();
    expect(nativeA.seals(cams(pa).single.sender), isFalse);
    nativeA.failSender = null;
    pa.removeTrackFails = false;
    expect(await clearDuring(() => sa.toggleVideo()), isEmpty);
    expect(sa.isVideoEnabled, isTrue);
  });

  test('a key native refused is no key', () async {
    final native = FakeFrameCryptorFactory()..keys.fail = true;
    final (alone, pc) = await end('c', 'd', native);
    await expectLater(alone.setSframeKey('d', Uint8List(32)), throwsStateError);
    expect(await alone.toggleVideo(), isFalse);
    expect(cams(pc), isEmpty);
    await alone.endCall();
  });

  test('without a key there is no camera', () async {
    final (alone, pc) = await end('c', 'd', FakeFrameCryptorFactory());
    expect(await alone.toggleVideo(), isFalse);
    expect(cams(pc), isEmpty);
    expect(openCameras(), isEmpty);
    await alone.setSframeKey('d', Uint8List(32));
    expect(await alone.toggleVideo(), isTrue);
    expect(cams(pc), hasLength(1));
    await alone.endCall();
  });

  group('a change that crosses', () {
    test('the camera turning on lands on the last choice', () async {
      final gate = holdOpen('1280');
      final starting = sa.toggleVideo();
      await beat();
      final change = choose(_p1080);
      gate.complete();
      expect(await starting, isTrue);
      await change;
      await renegotiate(sa, sb);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expectSeen('after the toggle');
    });

    test('the camera turning off stays off', () async {
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final stopping = sa.toggleVideo();
      gate.complete();
      await change;
      expect(await stopping, isFalse);
      expect(cams(pa), isEmpty);
      expect(openCameras(), isEmpty);
    });

    test('a device switch ends on the new device in the new mode', () async {
      await cameraOn();
      final gate = holdOpen('1280x720@30 dev');
      final switching = sa.setCameraDevice('dev');
      await beat();
      final change = choose(_p1080);
      gate.complete();
      expect(await switching, isTrue);
      await change;
      await renegotiate(sa, sb);
      expect(cameraSteps().last, 'open 1920x1080@30 dev');
      expectSeen('on the new device');
    });

    test('the call ending frees the camera', () async {
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      await sa.endCall();
      gate.complete();
      await change;
      expect(openCameras(), isEmpty);
      expect(changes, isEmpty, reason: 'nobody is left to renegotiate');
    });

    test('two quick changes open one camera at a time and end on the last',
        () async {
      await cameraOn();
      var most = 0;
      beforeCamera = (_) async {
        if (openCameras().length > most) most = openCameras().length;
        await beat();
      };
      final one = choose(_p1080);
      await beat();
      final two = choose(_p1080f60);
      await one;
      await two;
      await renegotiate(sa, sb);
      expect(most, 0);
      expect(cameraSteps().last, 'open 1920x1080@60 user');
      expect(sa.cameraLadderNow, cameraLadder(_p1080f60));
      expectSeen('after both');
    });

    test('a flip waits, and the next change keeps the lens', () async {
      sa.preferredCameraDeviceId = 'front-id';
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final flip = sa.switchCamera();
      gate.complete();
      await change;
      expect(await flip, isFalse);
      expect(cameraSteps().last, 'flip');
      await choose(_p1080f60);
      expect(cameraSteps().last, 'open 1920x1080@60 environment');
    });
  });

  test('a camera too slow for its size is opened one size lower', () async {
    saved = _p1080;
    await cameraOn();
    for (var i = 0; i < 6; i++) {
      await sa.noteCameraReading(const CameraReading(capturedFps: 5));
    }
    expect(cameraSteps().last, 'open 1280x720@30 user');
    expect(changes, [CameraChange.reopened]);
  });

  test('a computer that cannot keep up captures smaller, down to what calls '
      'always were', () async {
    Future<void> slow(int n) async {
      for (var i = 0; i < n; i++) {
        await sa.noteCameraReading(
            const CameraReading(capturedFps: 15, limitedBy: 'cpu'));
      }
      await renegotiate(sa, sb);
    }

    saved = _p1080;
    await cameraOn();
    await slow(3);
    expect(cameraSteps().last, 'open 1280x720@30 user');
    expectSeen('one size lower');
    await slow(3);
    expect(cameraSteps().last, 'open 640x480@30 user');
    expect(sa.cameraLadderNow, kCameraLadder);
    expect(await sa.toggleVideo(), isFalse);
    await renegotiate(sa, sb);
    await cameraOn();
    expect(cameraSteps().last, 'open 640x480@30 user');
    await sa.endForRebuild('c1');
    expect(sa.cameraLadderNow.first.maxBitrateBps, 700000,
        reason: 'a media rebuild is the same call');
    await sa.endCall();
    expect(sa.cameraLadderNow, cameraLadder(_p1080));
  });

  test('a camera at 60 the encoder cannot follow stays at 30 for the call',
      () async {
    saved = _p1080f60;
    await cameraOn();
    await sa.applyVideoRung(sa.cameraLadderNow.first);
    ladders.clear();
    for (var i = 0; i < 3; i++) {
      await sa.noteCameraReading(
          const CameraReading(capturedFps: 60, encodedShare: 0.4));
    }
    expect(ladders.single.ladder, cameraLadder(_p1080));
    // The media session is rebuilt under the same call.
    await sa.endForRebuild('c1');
    expect(sa.cameraLadderNow.first.maxFramerate, 30);
    await sa.endCall();
    expect(sa.cameraLadderNow.first.maxFramerate, 60);
  });

  for (final linux in [false, true]) {
    test('a reading of a camera that is off changes nothing'
        '${linux ? ', though Linux keeps it open' : ''}', () async {
      CameraLane.debugStaysOpen = linux;
      saved = _p1080;
      await sa.noteCameraReading(const CameraReading(width: 640, height: 480));
      await cameraOn();
      expect(sa.cameraLadderNow, cameraLadder(_p1080));
      expect(await sa.toggleVideo(), isFalse);
      ladders.clear();
      await sa.noteCameraReading(const CameraReading(width: 640, height: 480));
      expect(ladders, isEmpty);
    });
  }
}
