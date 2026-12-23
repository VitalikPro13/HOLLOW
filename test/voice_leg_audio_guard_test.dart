import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/frame_cryptor_service.dart';
import 'package:hollow/src/core/services/remote_audio_guard.dart';
import 'package:hollow/src/core/services/remote_track_volume.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// HOL-SEC-313 on the two services' real paths: whoever offers, whatever is
/// renegotiated, a received voice is raised only on a section silenced before,
/// and a section that cannot be silenced never goes live.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  final built = <FakeJsepPc>[];
  final silenced = <RTCPeerConnection, Set<String>>{};
  final volumes = <String, double>{};
  final early = <String>[];
  bool Function(FakeJsepPc pc)? refuse;

  setUp(() {
    RemoteAudioGuard.settle = Duration.zero;
    mockNativeMic();
    FakeJsepPc.modelReceivers = true;
    wire.queue.clear();
    wire.sent.clear();
    built.clear();
    silenced.clear();
    volumes.clear();
    early.clear();
    refuse = null;
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    RemoteAudioGuard.debugSilence = (pc, mids) async {
      await Future<void>.delayed(const Duration(milliseconds: 2));
      if (refuse?.call(pc as FakeJsepPc) ?? false) {
        throw PlatformException(code: 'silenceReceivers');
      }
      for (final mid in mids) {
        final t = (pc as FakeJsepPc).live.firstWhere((t) => t.mid == mid);
        volumes[t.receiver.receiverId] = 0;
      }
      (silenced[pc] ??= {}).addAll(mids);
    };
    debugSetReceiverVolume = (volume, receiver) async {
      final (pc, t) = [
        for (final pc in built)
          for (final t in pc.live)
            if (identical(t.receiver, receiver)) (pc, t),
      ].single;
      if (volume > 0 && !(silenced[pc]?.contains(t.mid) ?? false)) {
        early.add('${pc.name} ${t.mid}');
      }
      volumes[receiver.receiverId] = volume;
    };
  });
  tearDown(() {
    FakeJsepPc.modelReceivers = false;
    RemoteAudioGuard.debugSilence = null;
    RemoteAudioGuard.settle = const Duration(milliseconds: 200);
    debugSetReceiverVolume = null;
  });

  /// The volume of each voice [pc] receives now.
  List<double?> heard(FakeJsepPc pc) => [
        for (final t in pc.live)
          if (t.kind == 'audio' &&
              (t.current == TransceiverDirection.SendRecv ||
                  t.current == TransceiverDirection.RecvOnly))
            volumes[t.receiver.receiverId],
      ];

  group('room', () {
    late VoiceChannelService a, b;
    late Map<String, VoiceChannelService> members;
    FakeJsepPc legOf(String n) =>
        built.lastWhere((p) => p.name.startsWith('$n#'));

    setUp(() async {
      a = newMember('a', built);
      b = newMember('b', built);
      members = {'a': a, 'b': b};
      for (final m in members.values) {
        await m.startAudio('srv', 'vc');
        m.frameCryptor =
            FrameCryptorService(factory: FakeFrameCryptorFactory());
        await m.frameCryptor!.init(sharedKey: true);
        await m.setSframeKey(1, Uint8List(32));
      }
    });
    tearDown(() async {
      await a.closeAll();
      await b.closeAll();
    });

    test('both ends hear each other, on sections silenced first', () async {
      await a.connectToPeer('b');
      await pump(wire, members);
      expect(heard(legOf('a')), [1.0]);
      expect(heard(legOf('b')), [1.0]);
      for (final (who, on) in [(a, false), (b, false), (a, true)]) {
        await who.updateNoiseSuppression(on);
        await pump(wire, members);
      }
      expect(heard(legOf('a')), [1.0]);
      expect(heard(legOf('b')), [1.0]);
      expect(early, isEmpty);
    });

    test('deafen holds through a new mic section and a rebuilt leg', () async {
      await a.connectToPeer('b');
      await pump(wire, members);
      await b.setDeafened(true);
      expect(heard(legOf('b')), [0.0]);
      await a.updateNoiseSuppression(false);
      await pump(wire, members);
      expect(heard(legOf('b')), [0.0]);
      await a.connectToPeer('b');
      await pump(wire, members);
      expect(heard(legOf('b')), [0.0]);
      await b.setRemoteVolume('a', 0.5);
      expect(heard(legOf('b')), [0.0]);
      await b.setDeafened(false);
      expect(heard(legOf('b')), [0.5]);
      expect(early, isEmpty);
    });

    test('an offer that cannot be silenced gets no answer and no leg', () async {
      refuse = (pc) => pc.name.startsWith('b#');
      await a.connectToPeer('b');
      final offer = wire.queue.removeAt(0);
      await expectLater(
          b.handleSignal('a', offer.type, offer.payload, 'srv', 'vc'),
          throwsA(isA<PlatformException>()));
      expect(wire.sent.where((m) => m.type == 'sdp_answer'), isEmpty);
      expect(b.debugAudioGuard('a'), isNull);
    });

    test('a re-offer that cannot be silenced leaves the leg as it was',
        () async {
      await a.connectToPeer('b');
      await pump(wire, members);
      final leg = legOf('b');
      refuse = (pc) => identical(pc, leg);
      await a.updateNoiseSuppression(false);
      final offer = wire.queue.removeAt(0);
      expect(offer.type, 'reneg_offer');
      await expectLater(
          b.handleSignal('a', offer.type, offer.payload, 'srv', 'vc'),
          throwsA(isA<PlatformException>()));
      expect(wire.sent.where((m) => m.type == 'reneg_answer'), isEmpty);
      expect(leg.signalingState, RTCSignalingState.RTCSignalingStateStable);
    });

    test('our own offer that cannot be silenced is taken back unsent',
        () async {
      await a.connectToPeer('b');
      await pump(wire, members);
      final leg = legOf('a');
      refuse = (pc) => identical(pc, leg);
      wire.sent.clear();
      await a.updateNoiseSuppression(false);
      await pumpEventQueue();
      expect(wire.sent.where((m) => m.type == 'reneg_offer'), isEmpty);
      expect(leg.signalingState, RTCSignalingState.RTCSignalingStateStable,
          reason: 'as the lower id this end would refuse every offer of b');
    });

    test('our candidates leave after the offer they belong to', () async {
      final dial = a.connectToPeer('b');
      final silence = RemoteAudioGuard.debugSilence!;
      RemoteAudioGuard.debugSilence = (pc, mids) async {
        pc.onIceCandidate!(RTCIceCandidate('candidate:1 typ host', '0', 0));
        await silence(pc, mids);
      };
      await dial;
      await pumpEventQueue();
      expect([for (final m in wire.sent) m.type], ['sdp_offer', 'ice']);
    });
  });

  group('DM call', () {
    Future<(VoiceService, FakeJsepPc)> end(String id) async {
      final svc = VoiceService(localPeerId: id, iceServers: const {});
      final pc = FakeJsepPc(id);
      built.add(pc);
      final stream = await navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      await pc.addTrack(stream.getAudioTracks().first, stream);
      svc.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: stream, peerId: 'peer');
      svc.debugCryptorFactory = FakeFrameCryptorFactory();
      await svc.setSframeKey('peer', Uint8List(32));
      return (svc, pc);
    }

    test('both ends hear each other and deafen holds, on sections silenced '
        'first', () async {
      final (a, pa) = await end('a');
      final (b, pb) = await end('b');
      Future<void> renegotiate(VoiceService from, VoiceService to) async {
        final offer = await from.createRenegotiationOffer();
        final answer = await to.handleRenegotiationOffer(offer!);
        await from.handleAnswer(answer!);
        await Future<void>.delayed(const Duration(milliseconds: 40));
      }

      await b.setRemoteAudioVolume(0.0);
      await renegotiate(a, b);
      expect([heard(pa), heard(pb)], [
        [1.0],
        [0.0],
      ]);
      await b.setRemoteAudioVolume(1.0);
      expect(heard(pb), [1.0]);
      await a.updateNoiseSuppression(false);
      await b.setRemoteAudioVolume(0.0);
      await renegotiate(a, b);
      expect(heard(pb), [0.0]);
      await renegotiate(b, a);
      expect([heard(pa), heard(pb)], [
        [1.0],
        [0.0],
      ]);
      expect(early, isEmpty);
    });

    test('a re-offer that cannot be silenced fails and the call goes on',
        () async {
      final (a, _) = await end('a');
      final (b, pb) = await end('b');
      refuse = (pc) => identical(pc, pb);
      final offer = await a.createRenegotiationOffer();
      await expectLater(b.handleRenegotiationOffer(offer!),
          throwsA(isA<PlatformException>()));
      expect(pb.signalingState, RTCSignalingState.RTCSignalingStateStable);
      refuse = null;
      expect(await b.handleRenegotiationOffer(offer), isNotNull);
      await Future<void>.delayed(const Duration(milliseconds: 250));
      expect(heard(pb), [1.0]);
    });
  });
}
