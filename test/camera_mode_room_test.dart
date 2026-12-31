import 'dart:async';
import 'dart:convert';
import 'dart:typed_data';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_lane.dart';
import 'package:hollow/src/core/services/camera_quality.dart';
import 'package:hollow/src/core/services/video_quality_ladder.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// The chosen camera size and rate in a voice room or meeting: what the camera
/// is opened as, what each viewer is sent, and a change while it is on. A
/// bigger mode opens the camera again, and the new sender is sealed before the
/// offer that lets its first frame out (HOL-SEC-276).
late SealWatch wire;

const _p480 = CameraMode(CameraResolution.p480);
const _p720 = CameraMode(CameraResolution.p720);
const _p1080 = CameraMode(CameraResolution.p1080);
const _p1080f60 = CameraMode(CameraResolution.p1080, CameraFrameRate.fps60);

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = SealWatch();
  setUpAll(() => RustLib.initMock(api: wire));

  late VoiceChannelService a, b;
  late Map<String, VoiceChannelService> members;
  late FakeFrameCryptorFactory nativeA, nativeB;
  late CameraMode saved;
  final built = <FakeJsepPc>[];

  FakeJsepPc legOf(String n) =>
      built.lastWhere((p) => p.name.startsWith('$n#'));
  Iterable<FakeJsepTransceiver> camsOn(FakeJsepPc leg) =>
      leg.live.where((t) => t.kind == 'video' && t.sender.track != null);
  FakeJsepSender camOf(FakeJsepPc leg) => camsOn(leg).single.sender;
  int offers() => wire.sent
      .where((m) => m.from == 'a' && m.type == 'reneg_offer')
      .length;

  setUp(() async {
    CameraLane.debugForgetCameras();
    CameraLane.debugStaysOpen = false;
    FakeJsepPc.modelReceivers = true;
    mockNativeMic();
    wire.queue.clear();
    wire.sent.clear();
    wire.unsealed.clear();
    built.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    nativeA = FakeFrameCryptorFactory();
    nativeB = FakeFrameCryptorFactory();
    saved = _p720;
    a = newMember('a', built)
      ..debugCryptorFactory = nativeA
      ..cameraModeFor = () async => saved;
    b = newMember('b', built)..debugCryptorFactory = nativeB;
    members = {'a': a, 'b': b};
    wire.check = () => [
          for (final leg
              in built.where((p) => p.name.startsWith('a#') && !p.closed))
            for (final t in camsOn(leg))
              if (!nativeA.seals(t.sender)) '${leg.name} ${t.sender.track!.id}',
        ];
    await a.startAudio('srv', 'vc');
    await b.startAudio('srv', 'vc');
    await a.setSframeKey(1, Uint8List(32));
    await b.setSframeKey(1, Uint8List(32));
  });

  tearDown(() async {
    expect(wire.unsealed, isEmpty,
        reason: 'a camera without SFrame was offered');
    await a.closeAll();
    await b.closeAll();
    expect(openCameras(), isEmpty, reason: 'a camera outlived its room');
    FakeJsepPc.modelReceivers = false;
    CameraLane.debugStaysOpen = null;
  });

  Future<void> connect() async {
    await a.connectToPeer('b');
    await pump(wire, members);
  }

  Future<void> cameraOn() async {
    await a.startCamera();
    await pump(wire, members);
  }

  /// What the person does: the choice is saved, then the room hears of it.
  Future<void> choose(CameraMode mode) {
    saved = mode;
    return a.setCameraMode(mode);
  }

  void expectSeen(String when) {
    final mine = legOf('a'), theirs = legOf('b');
    final cam = camsOn(mine).single;
    final far = theirs.live.where((t) => t.mid == cam.mid).single;
    expect(mine.deliversTo(theirs, cam.sender.track!.id!), isTrue,
        reason: 'the camera is seen, $when');
    expect(nativeA.seals(cam.sender), isTrue, reason: 'sealed, $when');
    expect(nativeB.opens(far.receiver), isTrue, reason: 'opened, $when');
    expect(openCameras(), {cam.sender.track!.id}, reason: when);
  }

  group('the capture', () {
    test('asks for the saved mode, at the start and on a device switch',
        () async {
      saved = _p1080f60;
      await connect();
      await cameraOn();
      expect(cameraSteps(), ['open 1920x1080@60 user']);
      await a.setCameraDevice('dev');
      await pump(wire, members);
      expect(cameraSteps()[1], 'open 1920x1080@60 dev');
      expectSeen('after the switch');
    });

    test('a camera that will not open so opens the way it always did',
        () async {
      saved = _p1080f60;
      beforeCamera = (asked) async {
        if (!asked.contains('640x480')) throw StateError('no');
      };
      await connect();
      await cameraOn();
      expect(cameraSteps(), ['open 1920x1080@60 user', 'open 640x480@30 user']);
      expectSeen('in the old mode');
    });
  });

  group('what a viewer is sent', () {
    test('starts at the start rung, held once the leg can be', () async {
      saved = _p1080;
      await connect();
      await cameraOn();
      expect(camOf(legOf('a')).heldBps, kCameraStartBps);
      expect(camOf(legOf('a')).heldScale, 1080 / 480);
    });

    test('is capped by how many legs really carry the camera', () async {
      saved = _p1080;
      for (final p in ['p1', 'p2', 'p3', 'p4']) {
        a.debugAdoptPeer(p, FakeJsepPc(p));
      }
      await a.startCamera();
      expect(a.cameraLadderNow, cameraLadder(_p1080, viewers: 4));
      await a.closePeer('p4');
      expect(a.cameraLadderNow, cameraLadder(_p1080, viewers: 3));
      expect(a.debugCameraRung('p1'),
          cameraStartRung(cameraLadder(_p1080, viewers: 3)),
          reason: 'the ones who stay are held to the new ladder');
      await a.closePeer('p3');
      await a.closePeer('p2');
      expect(a.cameraLadderNow, cameraLadder(_p1080));
      await a.stopCamera();
      expect(a.debugCameraRung('p1'), isNull);
    });

    test('a leg still negotiating is no viewer yet', () async {
      saved = _p1080;
      await connect();
      a.debugAdoptPeer('p1', FakeJsepPc('p1'));
      await a.setAudioInputDevice('mic-other');
      expect(legOf('a').signalingState,
          RTCSignalingState.RTCSignalingStateHaveLocalOffer);
      await a.startCamera();
      expect(a.debugCameraRung('b'), isNull);
      await pump(wire, members, drop: (m) => m.to == 'p1');
      expect(a.debugCameraRung('b'), isNotNull);
      expect(a.debugCameraRung('p1'), isNull,
          reason: 'p1 never answered its mic offer');
      expect(a.cameraLadderNow, cameraLadder(_p1080));
      expectSeen('once the leg settled');
    });

    test('follows the size the camera gives', () async {
      saved = _p1080;
      await connect();
      await cameraOn();
      await a.debugCameraReading(
          'b', const CameraReading(width: 640, height: 480));
      expect(a.cameraLadderNow, kCameraLadder);
      await pump(wire, members);
      expect(camOf(legOf('a')).heldScale, 1.0);
    });

    for (final linux in [false, true]) {
      test('a reading of a camera that is off changes nothing'
          '${linux ? ', though Linux keeps it open' : ''}', () async {
        CameraLane.debugStaysOpen = linux;
        saved = _p1080;
        await connect();
        await cameraOn();
        await a.stopCamera();
        await pump(wire, members);
        await a.debugCameraReading(
            'b', const CameraReading(width: 640, height: 480));
        expect(a.cameraLadderNow, cameraLadder(_p1080));
      });
    }
  });

  group('a smaller choice', () {
    for (final linux in [false, true]) {
      test('is a smaller ladder at once${linux ? ', on Linux too' : ''}',
          () async {
        CameraLane.debugStaysOpen = linux;
        saved = _p1080;
        await connect();
        await cameraOn();
        final before = offers();
        // The leg climbed to the top meanwhile.
        a.debugHoldCamera('b', a.cameraLadderNow.first);
        await choose(_p480);
        expect(a.debugCameraRung('b')!.maxBitrateBps, 700000,
            reason: 'the leg never heard of it');
        await pump(wire, members);
        expect(cameraSteps(), hasLength(1), reason: 'opened once');
        expect(offers(), before);
        expect(a.cameraLadderNow, cameraLadder(_p480, capturedLines: 1080));
      });
    }
  });

  group('a bigger choice', () {
    test('opens the camera again, sealed on its new sender', () async {
      await connect();
      await cameraOn();
      final preview = <MediaStream?>[];
      a.onLocalCamera = preview.add;
      final before = offers();
      final held = <int>[];
      beforeCamera = (_) async => held.add(camsOn(legOf('a')).length);
      await choose(_p1080);
      await pump(wire, members);
      expect(cameraSteps(), [
        'open 1280x720@30 user',
        'stop cam-0',
        'open 1920x1080@30 user',
      ], reason: 'one camera cannot run in two sizes: stop, then open');
      expect(held, [0],
          reason: 'native runs a capture on while a sender holds its track');
      expect(offers(), before + 1);
      expectSeen('in the new size');
      expect(preview.map((s) => s?.id), [null, a.localVideoStream!.id]);
      expect(camOf(legOf('a')).heldBps, kCameraStartBps);
      expect(a.cameraLadderNow, cameraLadder(_p1080));
    });

    test('keeps the leg at a bounded number of sections', () async {
      await connect();
      await cameraOn();
      for (var i = 0; i < 6; i++) {
        // Down is free, so each step up starts from a camera turned on small.
        await a.stopCamera();
        saved = _p480;
        await cameraOn();
        await choose(_p1080);
        await pump(wire, members);
        expectSeen('round $i');
        expect(legOf('a').live.length, lessThanOrEqualTo(3));
        expect(legOf('b').live.length, lessThanOrEqualTo(3));
      }
    });

    test('waits for the next room on Linux, where a camera opens once',
        () async {
      CameraLane.debugStaysOpen = true;
      await connect();
      await cameraOn();
      await choose(_p1080);
      await pump(wire, members);
      await a.stopCamera();
      await cameraOn();
      expect(cameraSteps(), ['open 1280x720@30 user']);
      expect(a.cameraLadderNow, cameraLadder(_p720));
    });

    test('while the camera is off waits for its next start', () async {
      await connect();
      await cameraOn();
      await a.stopCamera();
      await choose(_p1080);
      expect(cameraSteps(), hasLength(2));
      await cameraOn();
      expect(cameraSteps().last, 'open 1920x1080@30 user');
    });

    test('the camera refuses goes back to the size before, asked once',
        () async {
      await connect();
      await cameraOn();
      beforeCamera = (asked) async {
        if (asked.contains('1920')) throw StateError('no such mode');
      };
      await choose(_p1080);
      await pump(wire, members);
      expect(cameraSteps().sublist(2),
          ['open 1920x1080@30 user', 'open 1280x720@30 user']);
      expectSeen('back in the old size');
      expect(a.cameraLadderNow, cameraLadder(_p720));
      await a.setCameraMode(_p1080);
      expect(cameraSteps(), hasLength(4), reason: 'it said no already');
    });

    test('with no way back either is a camera that is off', () async {
      await connect();
      await cameraOn();
      var lost = 0;
      a.onCameraLost = () => lost++;
      beforeCamera = (_) async => throw StateError('gone');
      await choose(_p1080);
      await pump(wire, members);
      expect((lost, a.isCameraOn), (1, false));
      expect(camsOn(legOf('a')), isEmpty);
      expect(a.localVideoStream, isNull);
      final cam = legOf('b')
          .live
          .where((t) => t.kind == 'video')
          .map((t) => t.current);
      expect(cam, isNot(contains(TransceiverDirection.RecvOnly)),
          reason: 'the far side still waits for a picture');
      beforeCamera = null;
      await cameraOn();
      expectSeen('turned on again');
    });

    test('that cannot be sealed goes off, never out in clear', () async {
      await connect();
      await cameraOn();
      var unsealed = 0;
      a.onCameraUnsealed = () => unsealed++;
      nativeA.failSender = (s) => s.track?.kind == 'video';
      await choose(_p1080);
      await pump(wire, members);
      expect(unsealed, 1);
      expect(camsOn(legOf('a')), isEmpty);
    });
  });

  group('a change that crosses', () {
    /// Whether the held camera was asked for; null while none is held.
    bool? waiting;
    setUp(() => waiting = null);

    /// Holds the first camera asked for in [size] until the gate opens.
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

    test('the camera turning on lands on the last choice', () async {
      await connect();
      final gate = holdOpen('1280');
      final starting = a.startCamera();
      await beat();
      final change = choose(_p1080);
      gate.complete();
      await starting;
      await change;
      await pump(wire, members);
      expect(cameraSteps().last, 'open 1920x1080@30 user');
      expectSeen('after the toggle');
    });

    test('the camera turning off stays off', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final stopping = a.stopCamera();
      gate.complete();
      await change;
      await stopping;
      await pump(wire, members);
      expect(a.isCameraOn, isFalse);
      expect(openCameras(), isEmpty);
      expect(camsOn(legOf('a')), isEmpty);
    });

    test('a device switch ends on the new device in the new mode', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1280x720@30 dev');
      final switching = a.setCameraDevice('dev');
      await beat();
      final change = choose(_p1080);
      gate.complete();
      await switching;
      await change;
      await pump(wire, members);
      expect(cameraSteps().last, 'open 1920x1080@30 dev');
      expectSeen('on the new device');
    });

    test('a device switched during the change ends on the new device',
        () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final switching = a.setCameraDevice('dev');
      gate.complete();
      await change;
      await switching;
      await pump(wire, members);
      expect(cameraSteps(), contains('open 1920x1080@30 dev'));
      expectSeen('on the new device');
    });

    test('the room left meanwhile frees the camera', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      var lost = 0;
      a.onCameraLost = () => lost++;
      final change = choose(_p1080);
      await beat();
      await a.closeAll();
      gate.complete();
      await change;
      expect(lost, 0, reason: 'nobody is left to tell');
      expect(openCameras(), isEmpty);
      expect(a.localVideoStream, isNull);
      expect(a.isCameraOn, isFalse);
    });

    test('two quick changes open one camera at a time and end on the last',
        () async {
      await connect();
      await cameraOn();
      var open = 1, most = 1;
      beforeCamera = (_) async {
        open = openCameras().length + 1;
        if (open > most) most = open;
        await beat();
      };
      final one = choose(_p1080);
      await beat();
      final two = choose(_p1080f60);
      await one;
      await two;
      await pump(wire, members);
      expect(most, 1);
      expect(cameraSteps().last, 'open 1920x1080@60 user');
      expect(a.cameraLadderNow, cameraLadder(_p1080f60));
      expectSeen('after both');
    });

    test('up and straight back down keeps the ladder small', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      final up = choose(_p1080);
      await beat();
      final down = choose(_p480);
      gate.complete();
      await up;
      await down;
      await pump(wire, members);
      expect(a.cameraLadderNow, cameraLadder(_p480, capturedLines: 1080));
      expectSeen('after both');
    });

    test('a member who joins meanwhile gets the camera, once', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final late = FakeJsepPc('late');
      a.debugAdoptPeer('late', late);
      gate.complete();
      await change;
      expect(camsOn(late), hasLength(1));
      expect(a.cameraLadderNow, cameraLadder(_p1080, viewers: 2));
    });

    test('a leg whose first offer is still out gets the camera once',
        () async {
      await a.connectToPeer('b');
      await a.startCamera();
      await a.setCameraDevice('dev');
      await pump(wire, members);
      expectSeen('after the leg came up');
    });

    test('a flip waits, and turns the camera that was opened last', () async {
      await connect();
      await cameraOn();
      final gate = holdOpen('1920');
      final change = choose(_p1080);
      await beat();
      final flip = a.switchCamera();
      gate.complete();
      await change;
      expect(await flip, isFalse);
      expect(cameraSteps().last, 'flip');
    });
  });

  /// Cameras of a's native may send now without a cryptor of ours.
  List<String> inClear() => [
        for (final leg in built.where((p) => p.name.startsWith('a#')))
          for (final t in camsOn(leg))
            if ((t.current == TransceiverDirection.SendRecv ||
                    t.current == TransceiverDirection.SendOnly) &&
                !leg.closed &&
                !nativeA.seals(t.sender))
              '${leg.name} ${t.sender.track!.id}',
      ];

  group('a camera on its way to its cryptor', () {
    test('is sealed before its codecs are asked for', () async {
      await connect();
      final bare = <bool>[];
      beforeCodecs = () async => bare
          .add(camsOn(legOf('a')).any((t) => !nativeA.seals(t.sender)));
      await cameraOn();
      expect(bare, isNotEmpty);
      expect(bare, everyElement(isFalse));
      bare.clear();
      await a.setCameraDevice('dev');
      await pump(wire, members);
      expect(bare, everyElement(isFalse));
      expectSeen('after the switch');
    });

    test('is let out by no answer of ours', () async {
      await connect();
      await b.startCamera();
      final offer = wire.queue.removeAt(
          wire.queue.indexWhere((m) => m.type == 'reneg_offer' && m.to == 'a'));
      final gate = Completer<void>();
      nativeA.beforeSender =
          (s) async => s.track?.kind == 'video' ? await gate.future : null;
      final starting = a.startCamera();
      for (var i = 0; i < 100 && camsOn(legOf('a')).isEmpty; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 2));
      }
      final answering =
          a.handleSignal('b', offer.type, offer.payload, 'srv', 'vc');
      await Future<void>.delayed(const Duration(milliseconds: 60));
      expect(inClear(), isEmpty, reason: 'the peer\'s offer let it out');
      gate.complete();
      expect(await starting, isNotNull);
      await answering;
      await pump(wire, members);
      expect(inClear(), isEmpty);
      final cam = camsOn(legOf('a')).single;
      expect(legOf('a').deliversTo(legOf('b'), cam.sender.track!.id!), isTrue);
    });

    test('is in no offer of ours', () async {
      await connect();
      final gate = Completer<void>();
      nativeA.beforeSender =
          (s) async => s.track?.kind == 'video' ? await gate.future : null;
      final starting = a.startCamera();
      for (var i = 0; i < 100 && camsOn(legOf('a')).isEmpty; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 2));
      }
      final mic = a.setAudioInputDevice('mic-2');
      await Future<void>.delayed(const Duration(milliseconds: 80));
      expect(offers(), 0, reason: 'the new mic\'s offer names the camera too');
      gate.complete();
      await starting;
      await mic;
      await pump(wire, members);
      expectSeen('once sealed');
    });
  });

  group('before the room has a key', () {
    setUp(() async {
      await a.closeAll();
      await b.closeAll();
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
    });
    Future<void> keyed() async {
      await a.setSframeKey(1, Uint8List(32));
      await b.setSframeKey(1, Uint8List(32));
      await pump(wire, members);
    }

    test('a camera is on for us alone, and goes out sealed with the key',
        () async {
      await connect();
      expect(await a.startCamera(), isNotNull);
      await pump(wire, members);
      expect(a.isCameraOn, isTrue);
      expect(camsOn(legOf('a')), isEmpty);
      expect(offers(), 0);
      await keyed();
      expectSeen('with the key');
      expect(offers(), 1);
      await keyed();
      expect(offers(), 1, reason: 'a later key offers nothing');
    });

    test('so for a leg that comes up after the camera', () async {
      expect(await a.startCamera(), isNotNull);
      await connect();
      expect(camsOn(legOf('a')), isEmpty);
      await keyed();
      expectSeen('with the key');
    });

    test('a leg that is negotiating as the key lands gets it afterwards',
        () async {
      await connect();
      await a.startCamera();
      await a.setAudioInputDevice('mic-2');
      expect(legOf('a').signalingState,
          RTCSignalingState.RTCSignalingStateHaveLocalOffer);
      await a.setSframeKey(1, Uint8List(32));
      await b.setSframeKey(1, Uint8List(32));
      await Future<void>.delayed(const Duration(milliseconds: 60));
      expect(camsOn(legOf('a')), isEmpty,
          reason: 'a camera joined a negotiation under way');
      await pump(wire, members);
      expectSeen('once the leg settled');
    });

    test('and one turned off meanwhile stays off', () async {
      await connect();
      await a.startCamera();
      await a.stopCamera();
      await keyed();
      expect(camsOn(legOf('a')), isEmpty);
      expect(openCameras(), isEmpty);
    });
  });

  test('a leg that closes slowly takes no seal off the next one', () async {
    await connect();
    await cameraOn();
    final old = legOf('a');
    final gate = Completer<void>();
    old.beforeClosed = () => gate.future;
    final leaving = a.onPeerLeftMyChannel('b');
    await b.onPeerLeftMyChannel('a');
    await connect();
    expect(identical(legOf('a'), old), isFalse);
    expectSeen('on the new leg');
    gate.complete();
    await leaving;
    await pump(wire, members);
    expect(inClear(), isEmpty, reason: 'the camera runs on without its seal');
    final mic = legOf('a')
        .live
        .firstWhere((t) => t.kind == 'audio' && t.sender.track != null);
    expect(nativeA.seals(mic.sender), isTrue, reason: 'and so does the voice');
  });

  test('a camera that will not come off a leg goes dark', () async {
    await connect();
    nativeA.failSender = (s) => s.track?.kind == 'video';
    legOf('a').removeTrackFails = true;
    expect(await a.startCamera(), isNull);
    expect(camOf(legOf('a')).track!.enabled, isFalse);
    legOf('a').removeTrackFails = false;
    await a.closePeer('b');
  });

  test('a camera turned off as a leg comes up is on no leg', () async {
    for (var at = 0; at <= 12; at += 2) {
      await a.startCamera();
      final joining = a.connectToPeer('b');
      await pump(wire, members, hold: (m) => m.type == 'sdp_answer');
      await joining;
      final answer = wire.queue.removeAt(0);
      final answered =
          a.handleSignal('b', answer.type, answer.payload, 'srv', 'vc');
      await Future<void>.delayed(Duration(milliseconds: at));
      await a.stopCamera();
      await answered;
      await pump(wire, members);
      expect(camsOn(legOf('a')), isEmpty, reason: 'off $at ms into the join');
      expect(openCameras(), isEmpty);
      await a.closePeer('b');
      await b.closePeer('a');
    }
  });

  test('a camera whose section was lost while it is switched is added once',
      () async {
    await connect();
    await cameraOn();
    final gate = Completer<void>();
    beforeCamera = (_) => gate.future;
    final switching = a.setCameraDevice('dev');
    await Future<void>.delayed(const Duration(milliseconds: 20));
    final sender = camOf(legOf('a'));
    for (final t in legOf('a').live.where((t) => t.kind == 'video')) {
      t.stopping = true;
    }
    await b.setAudioInputDevice('mic-2');
    await pump(wire, members);
    expect(camsOn(legOf('a')).map((t) => t.sender), everyElement(same(sender)));
    gate.complete();
    await switching;
    await pump(wire, members);
    expect(inClear(), isEmpty);
    expect(camsOn(legOf('a')).where((t) => !t.stopping), hasLength(1));
  });

  group('a computer that cannot keep up', () {
    Future<void> slow(int n) async {
      for (var i = 0; i < n; i++) {
        await a.debugCameraReading(
            'b', const CameraReading(capturedFps: 15, limitedBy: 'cpu'));
      }
      await pump(wire, members);
    }

    test('captures smaller until calls are as light as they were', () async {
      saved = _p1080;
      await connect();
      await cameraOn();
      await slow(3);
      expect(cameraSteps().last, 'open 1280x720@30 user');
      expectSeen('one size lower');
      await slow(3);
      expect(cameraSteps().last, 'open 640x480@30 user');
      expect(a.cameraLadderNow, kCameraLadder);
      expectSeen('as it always was');
      await slow(20);
      expect(cameraSteps().where((s) => s.startsWith('open')), hasLength(3));
    });

    test('only sends smaller on Linux', () async {
      CameraLane.debugStaysOpen = true;
      saved = _p1080;
      await connect();
      await cameraOn();
      await slow(9);
      expect(cameraSteps(), hasLength(1));
      expect(a.cameraLadderNow.first.maxBitrateBps, 700000);
    });
  });

  test('a flipped camera opens again on the lens it was flipped to', () async {
    a.preferredCameraDeviceId = 'front-id';
    await connect();
    await cameraOn();
    expect(cameraSteps(), ['open 1280x720@30 front-id']);
    await a.switchCamera();
    await choose(_p1080);
    expect(cameraSteps().last, 'open 1920x1080@30 environment');
    await pump(wire, members);
    expectSeen('on the back lens');
  });

  group('a camera too slow for its size', () {
    Future<void> slow() async {
      for (var i = 0; i < 6; i++) {
        await a.debugCameraReading('b', const CameraReading(capturedFps: 5));
      }
      await pump(wire, members);
    }

    test('is opened one size lower', () async {
      saved = _p1080;
      await connect();
      await cameraOn();
      await slow();
      expect(cameraSteps().last, 'open 1280x720@30 user');
      expectSeen('one size lower');
    });

    test('on Linux starts lower in the next room', () async {
      CameraLane.debugStaysOpen = true;
      saved = _p1080;
      await connect();
      await cameraOn();
      await slow();
      expect(cameraSteps(), hasLength(1));
      await a.closeAll();
      await a.startAudio('srv', 'vc');
      await a.startCamera();
      expect(cameraSteps().last, 'open 1280x720@30 user');
    });
  });

  test('an encoder that fell behind at 60 stays at 30 until the room is left',
      () async {
    saved = _p1080f60;
    await connect();
    await cameraOn();
    expect(a.cameraLadderNow.first.maxFramerate, 60);
    a.debugHoldCamera('b', a.cameraLadderNow.first);
    for (var i = 0; i < 3; i++) {
      await a.debugCameraReading(
          'b', const CameraReading(capturedFps: 60, encodedShare: 0.4));
    }
    expect(a.cameraLadderNow.first.maxFramerate, 30);
    await a.stopCamera();
    await cameraOn();
    expect(a.cameraLadderNow.first.maxFramerate, 30);
    await a.closeAll();
    await a.startAudio('srv', 'vc');
    await a.startCamera();
    expect(a.cameraLadderNow.first.maxFramerate, 60);
  });
}

/// A wire that asks, as each of a's offers leaves, which of its cameras no
/// cryptor sits on.
class SealWatch extends WireApi {
  List<String> Function() check = () => const [];
  final unsealed = <String>[];

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) {
    if (peerId != 'a' &&
        signalType.contains('offer') &&
        (jsonDecode(payload)['sdp'] as String).contains('m=video')) {
      unsealed.addAll(check());
    }
    return super.crateApiNetworkVoiceChannelSendSignal(
        serverId: serverId,
        channelId: channelId,
        peerId: peerId,
        signalType: signalType,
        payload: payload);
  }
}
