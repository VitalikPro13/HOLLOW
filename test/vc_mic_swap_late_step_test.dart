import 'dart:async';

import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// #176 fix round 3 (reviewer round 2, findings 1 and 2): the bounds the soak
/// fix put on a re-offer's native steps and on the swap lock must not leave a
/// leg silent once they fire. A step that answers late leaves no unsent local
/// offer (which, as the lower id, would win every glare) and the new mic is
/// offered again; a step that never answers rebuilds the leg; a re-capture
/// that answers after the lock was freed never undoes a newer one.

/// A connection whose next createOffer or setLocalDescription(offer) answers
/// late, once.
class SlowStepPc extends FakeJsepPc {
  SlowStepPc(super.name);
  Duration? slowOffer;
  Duration? slowCreate;

  /// The next sender list, or the next addTrack, waits for this (a native
  /// step stuck past the swap lock bound), once.
  Completer<void>? sendersGate;
  Completer<void>? addTrackGate;

  @override
  Future<RTCRtpSender> addTrack(
    MediaStreamTrack track, [
    MediaStream? stream,
  ]) async {
    final gate = addTrackGate;
    if (gate != null) {
      addTrackGate = null;
      await gate.future;
    }
    return super.addTrack(track, stream);
  }

  @override
  Future<List<RTCRtpSender>> getSenders() async {
    final gate = sendersGate;
    if (gate != null) {
      sendersGate = null;
      await gate.future;
    }
    return super.getSenders();
  }

  @override
  Future<RTCSessionDescription> createOffer([
    Map<String, dynamic>? constraints,
  ]) async {
    final slow = slowCreate;
    if (slow != null) {
      slowCreate = null;
      await Future<void>.delayed(slow);
    }
    return super.createOffer(constraints);
  }

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async {
    final slow = slowOffer;
    if (slow != null && d.type == 'offer') {
      slowOffer = null;
      await Future<void>.delayed(slow);
    }
    return super.setLocalDescription(d);
  }
}

VoiceChannelService slowMember(String id, List<FakeJsepPc> built) {
  final svc = VoiceChannelService(
    localPeerId: id,
    iceServers: const {},
    aloneMeter: AloneMeterKeeper<MediaStream, Object>(
      start: (_) async => Object(),
      stop: (_) async {},
    ),
  )..debugCryptorFactory = FakeFrameCryptorFactory();
  svc.pcFactory = (_) async {
    final pc = SlowStepPc('$id#${built.length}');
    built.add(pc);
    return pc;
  };
  return svc;
}

late WireApi wire;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  group('a voice channel leg', () {
    late VoiceChannelService a, b;
    late Map<String, VoiceChannelService> members;
    final built = <FakeJsepPc>[];

    FakeJsepPc legOf(String n) =>
        built.lastWhere((p) => p.name.startsWith('$n#'));
    String micOn(FakeJsepPc leg) =>
        leg.live.map((t) => t.sender.track?.id).whereType<String>().single;

    Future<void> up(
      VoiceChannelService Function(String, List<FakeJsepPc>) mk,
    ) async {
      VoiceChannelService.nativeStepBound = const Duration(milliseconds: 150);
      VoiceChannelService.micSwapBound = const Duration(milliseconds: 600);
      mockNativeMic();
      wire.queue.clear();
      wire.sent.clear();
      built.clear();
      wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
      a = mk('a', built);
      b = mk('b', built);
      members = {'a': a, 'b': b};
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
      await a.connectToPeer('b');
      await pump(wire, members);
    }

    tearDown(() async {
      VoiceChannelService.nativeStepBound = const Duration(seconds: 10);
      VoiceChannelService.micSwapBound = const Duration(seconds: 20);
      beforeCapture = null;
      await a.closeAll();
      await b.closeAll();
    });

    test(
      'a capture that answers after the lock freed never overrides the newer re-capture',
      () async {
        await up(newMember);
        final leg = legOf('a');
        final gate = Completer<void>();
        beforeCapture = () => gate.future; // NS off: the OS answers late
        unawaited(a.updateNoiseSuppression(false));
        await Future<void>.delayed(const Duration(milliseconds: 50));
        beforeCapture = null;
        await a.updateNoiseSuppression(true).timeout(const Duration(seconds: 3));
        await pump(wire, members);
        final newer = micOn(leg);
        gate.complete(); // the NS-off capture lands after the lock bound
        await Future<void>.delayed(const Duration(milliseconds: 400));
        await pump(wire, members);
        expect(
          micOn(leg),
          newer,
          reason:
              'the stale NS-off capture replaced the NS-on mic the user '
              'asked for last',
        );
        expect(leg.deliversTo(legOf('b'), newer), isTrue);
        expect(
          stoppedTracks,
          isNot(contains(newer)),
          reason: 'the stale capture released the newer mic as "the old one"',
        );
      },
    );

    test(
      'a swap stuck in a native step past the lock bound gives way to the newer one',
      () async {
        await up(slowMember);
        final leg = legOf('a') as SlowStepPc;
        final gate = Completer<void>();
        leg.sendersGate = gate;
        unawaited(a.updateNoiseSuppression(false));
        await Future<void>.delayed(const Duration(milliseconds: 50));
        await a.updateNoiseSuppression(true).timeout(const Duration(seconds: 3));
        await pump(wire, members);
        final newer = micOn(leg);
        gate.complete();
        await Future<void>.delayed(const Duration(milliseconds: 300));
        await pump(wire, members);
        expect(
          micOn(leg),
          newer,
          reason: 'the stale swap took the newer mic off the leg',
        );
        expect(leg.deliversTo(legOf('b'), newer), isTrue);
      },
    );

    test(
      'a re-offer whose setLocalDescription answers late leaves the leg negotiable',
      () async {
        await up(slowMember);
        final leg = legOf('a') as SlowStepPc;
        leg.slowOffer = const Duration(milliseconds: 400); // > nativeStepBound
        await a
            .updateNoiseSuppression(false)
            .timeout(const Duration(seconds: 3));
        await Future<void>.delayed(const Duration(milliseconds: 500));
        await pump(wire, members);
        // Both re-capture again later; an honest leg settles.
        await b.updateNoiseSuppression(false);
        await pump(wire, members);
        await a.updateNoiseSuppression(true);
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(
          pa.signalingState,
          RTCSignalingState.RTCSignalingStateStable,
          reason:
              'a holds an offer it never sent (have-local-offer); as the '
              'lower id it ignores every reneg offer of b and never offers again',
        );
        expect(
          pa.deliversTo(pb, micOn(pa)),
          isTrue,
          reason: 'b never hears a again',
        );
        expect(
          pb.deliversTo(pa, micOn(pb)),
          isTrue,
          reason: 'a never hears b again',
        );
      },
    );

    test(
      'a re-offer whose createOffer answers late still gets our new mic negotiated',
      () async {
        await up(slowMember);
        final leg = legOf('a') as SlowStepPc;
        leg.slowCreate = const Duration(milliseconds: 400); // > nativeStepBound
        await a
            .updateNoiseSuppression(false)
            .timeout(const Duration(seconds: 3));
        await Future<void>.delayed(const Duration(milliseconds: 1500));
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(
          pa.deliversTo(pb, micOn(pa)),
          isTrue,
          reason:
              'the swap removed the old mic and nothing ever re-offers the new one',
        );
      },
    );

    for (final step in ['setLocalDescription', 'createOffer']) {
      test(
        'a late $step that lands within the second bound heals without a rebuild',
        () async {
          await up(slowMember);
          final legs = built.length;
          final leg = legOf('a') as SlowStepPc;
          const late = Duration(milliseconds: 220); // past one bound, not two
          if (step == 'createOffer') {
            leg.slowCreate = late;
          } else {
            leg.slowOffer = late;
          }
          await a
              .updateNoiseSuppression(false)
              .timeout(const Duration(seconds: 3));
          await Future<void>.delayed(const Duration(milliseconds: 400));
          await pump(wire, members);
          expect(built.length, legs, reason: 'the leg was rebuilt instead');
          expect(leg.signalingState, RTCSignalingState.RTCSignalingStateStable);
          expect(
            leg.deliversTo(legOf('b'), micOn(leg)),
            isTrue,
            reason: 'b never hears our new mic',
          );
        },
      );
    }

    test(
      'a swap whose addTrack lands after the newer swap read the leg takes it back',
      () async {
        await up(slowMember);
        final leg = legOf('a') as SlowStepPc;
        final gate = Completer<void>();
        leg.addTrackGate = gate;
        unawaited(a.updateNoiseSuppression(false));
        await Future<void>.delayed(const Duration(milliseconds: 50));
        await a.updateNoiseSuppression(true).timeout(const Duration(seconds: 3));
        final newer = micOn(leg);
        gate.complete();
        await Future<void>.delayed(const Duration(milliseconds: 300));
        await pump(wire, members);
        expect(micOn(leg), newer, reason: 'two live mic senders on the leg');
      },
    );

    test('a re-offer that never answers gets the leg rebuilt', () async {
      await up(newMember);
      final legs = built.length;
      legOf('a').createOfferHangs = true;
      await a.updateNoiseSuppression(false).timeout(const Duration(seconds: 3));
      await Future<void>.delayed(const Duration(milliseconds: 400));
      await pump(wire, members);
      expect(built.length, legs + 2, reason: 'both ends hold a fresh leg');
      final pa = legOf('a'), pb = legOf('b');
      expect(pa.deliversTo(pb, micOn(pa)), isTrue);
      expect(pb.deliversTo(pa, micOn(pb)), isTrue);
    });

    test(
      'control: with no slow native step the same flow keeps both voices',
      () async {
        await up(slowMember);
        await a
            .updateNoiseSuppression(false)
            .timeout(const Duration(seconds: 3));
        await Future<void>.delayed(const Duration(milliseconds: 500));
        await pump(wire, members);
        await b.updateNoiseSuppression(false);
        await pump(wire, members);
        await a.updateNoiseSuppression(true);
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(pa.signalingState, RTCSignalingState.RTCSignalingStateStable);
        expect(pa.deliversTo(pb, micOn(pa)), isTrue);
        expect(pb.deliversTo(pa, micOn(pb)), isTrue);
      },
    );
  });

  group('a 1:1 call', () {
    late VoiceService svc;
    late SlowStepPc pc;
    var resent = 0, rebuilds = 0;

    setUp(() async {
      VoiceService.nativeStepBound = const Duration(milliseconds: 150);
      VoiceService.micSwapBound = const Duration(milliseconds: 600);
      mockNativeMic();
      resent = 0;
      rebuilds = 0;
      svc = VoiceService(localPeerId: 'a', iceServers: const {})
        ..debugCryptorFactory = FakeFrameCryptorFactory();
      pc = SlowStepPc('a');
      final stream = await navigator.mediaDevices.getUserMedia({
        'audio': true,
        'video': false,
      });
      await pc.addTrack(stream.getAudioTracks().first, stream);
      svc.debugAdoptPeerConnection(pc, callId: 'c', localStream: stream);
      svc.onMicResent = () => resent++;
      svc.onMediaRebuildWanted = () => rebuilds++;
    });

    tearDown(() {
      VoiceService.nativeStepBound = const Duration(seconds: 10);
      VoiceService.micSwapBound = const Duration(seconds: 20);
      beforeCapture = null;
    });

    String micOf() =>
        pc.live.map((t) => t.sender.track?.id).whereType<String>().single;

    test(
      'a swap stuck in a native step past the lock bound gives way to the newer one',
      () async {
        final gate = Completer<void>();
        pc.sendersGate = gate;
        final stale = svc.updateNoiseSuppression(false);
        await Future<void>.delayed(const Duration(milliseconds: 50));
        expect(
          await svc
              .updateNoiseSuppression(true)
              .timeout(const Duration(seconds: 3)),
          isTrue,
        );
        final newer = micOf();
        gate.complete();
        expect(await stale, isFalse);
        expect(
          micOf(),
          newer,
          reason: 'the stale swap took the newer mic off the call',
        );
      },
    );

    test(
      'a swap whose addTrack lands after the newer swap read the call takes it back',
      () async {
        final gate = Completer<void>();
        pc.addTrackGate = gate;
        final stale = svc.updateNoiseSuppression(false);
        await Future<void>.delayed(const Duration(milliseconds: 50));
        expect(
          await svc
              .updateNoiseSuppression(true)
              .timeout(const Duration(seconds: 3)),
          isTrue,
        );
        final newer = micOf();
        gate.complete();
        expect(await stale, isFalse);
        expect(micOf(), newer, reason: 'two live mic senders on the call');
      },
    );

    test(
      'a late setLocalDescription is rolled back and the call offers again',
      () async {
        pc.slowOffer = const Duration(milliseconds: 220);
        await expectLater(
          svc.createRenegotiationOffer(),
          throwsA(isA<TimeoutException>()),
        );
        await Future<void>.delayed(const Duration(milliseconds: 300));
        expect(
          pc.signalingState,
          RTCSignalingState.RTCSignalingStateStable,
          reason: 'an offer nobody sent sits as the local description',
        );
        expect(resent, 1, reason: 'nothing ever offers the swap again');
        expect(rebuilds, 0);
      },
    );

    test('a late createOffer gets the call to offer again', () async {
      pc.slowCreate = const Duration(milliseconds: 220);
      await expectLater(
        svc.createRenegotiationOffer(),
        throwsA(isA<TimeoutException>()),
      );
      await Future<void>.delayed(const Duration(milliseconds: 300));
      expect(resent, 1);
      expect(rebuilds, 0);
    });

    test(
      'a re-offer step that never answers asks for a media rebuild',
      () async {
        pc.createOfferHangs = true;
        await expectLater(
          svc.createRenegotiationOffer(),
          throwsA(isA<TimeoutException>()),
        );
        await Future<void>.delayed(const Duration(milliseconds: 300));
        expect(rebuilds, 1);
        expect(resent, 0);
      },
    );

    test(
      'a capture that answers after the lock freed never overrides the newer one',
      () async {
        final gate = Completer<void>();
        beforeCapture = () => gate.future;
        final stale = svc.updateNoiseSuppression(false);
        await Future<void>.delayed(const Duration(milliseconds: 50));
        beforeCapture = null;
        expect(
          await svc
              .updateNoiseSuppression(true)
              .timeout(const Duration(seconds: 3)),
          isTrue,
        );
        final newer = micOf();
        gate.complete();
        expect(await stale, isFalse);
        expect(
          micOf(),
          newer,
          reason: 'the stale capture took the call over from the newer one',
        );
        expect(stoppedTracks, isNot(contains(newer)));
      },
    );
  });
}
