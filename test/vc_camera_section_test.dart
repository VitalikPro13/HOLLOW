import 'dart:io' show Platform;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// #176 fix round 3 (reviewer round 2, finding 4): a camera toggle is
/// removeTrack + addTrack, and a sender that once sent is never reused by its
/// own side, so every camera on/off (and camera device switch) added a video
/// transceiver to both ends of every leg and none was ever stopped: the same
/// leak as the mic's, and after about 29 cycles the peer's section cap
/// (HOL-SEC-274) rebuilds the leg. The camera's retired section is stopped
/// like the mic's, at the next offer on a settled leg, judged then.

late WireApi wire;

String? trackOf(FakeJsepPc leg, String kind) => leg.live
    .where((t) => t.kind == kind)
    .map((t) => t.sender.track?.id)
    .whereType<String>()
    .firstOrNull;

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

    setUp(() async {
      mockNativeMic();
      wire.queue.clear();
      wire.sent.clear();
      built.clear();
      wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
      a = newMember('a', built)..debugCryptorFactory = FakeFrameCryptorFactory();
      b = newMember('b', built)..debugCryptorFactory = FakeFrameCryptorFactory();
      members = {'a': a, 'b': b};
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
      await a.setSframeKey(1, Uint8List(32));
      await b.setSframeKey(1, Uint8List(32));
      await a.connectToPeer('b');
      await pump(wire, members);
    });

    tearDown(() async {
      await a.closeAll();
      await b.closeAll();
    });

    void expectBounded(String when) {
      final pa = legOf('a'), pb = legOf('b');
      expect(pa.live.length, lessThanOrEqualTo(3), reason: 'a, $when');
      expect(pb.live.length, lessThanOrEqualTo(3), reason: 'b, $when');
      expect(pa.deliversTo(pb, trackOf(pa, 'audio')!), isTrue, reason: when);
      expect(pb.deliversTo(pa, trackOf(pb, 'audio')!), isTrue, reason: when);
    }

    test('camera toggles keep each leg a bounded number of sections', () async {
      for (var i = 0; i < 12; i++) {
        final who = i % 4 < 2 ? a : b;
        final name = who == a ? 'a' : 'b';
        final other = who == a ? 'b' : 'a';
        expect(await who.startCamera(), isNotNull);
        await pump(wire, members);
        final cam = trackOf(legOf(name), 'video');
        expect(cam, isNotNull, reason: 'cycle $i');
        expect(
          legOf(name).deliversTo(legOf(other), cam!),
          isTrue,
          reason: 'the camera is seen, cycle $i',
        );
        await who.stopCamera();
        await pump(wire, members);
        expectBounded('after cycle $i');
      }
    });

    test('both ends toggling the camera at once keep both cameras', () async {
      for (var i = 0; i < 6; i++) {
        await a.startCamera();
        await b.startCamera();
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(
          pa.deliversTo(pb, trackOf(pa, 'video')!),
          isTrue,
          reason: 'a seen, cycle $i',
        );
        expect(
          pb.deliversTo(pa, trackOf(pb, 'video')!),
          isTrue,
          reason: 'b seen, cycle $i',
        );
        await a.stopCamera();
        await b.stopCamera();
        await pump(wire, members);
        expectBounded('after cycle $i');
      }
    });

    test(
      'a camera the peer\'s stop left goes back on a fresh section',
      () async {
        await a.startCamera();
        await pump(wire, members);
        // a turns its camera off while b turns its on before a's offer lands:
        // b's addTrack rides its never-sent mirror of the section a stops.
        await a.stopCamera();
        await b.startCamera();
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(
          pb.deliversTo(pa, trackOf(pb, 'video')!),
          isTrue,
          reason: 'b\'s camera is never seen again',
        );
        expectBounded('after the crossing');
      },
    );

    test('a camera device switch stops the section it left', () async {
      await a.startCamera();
      await pump(wire, members);
      for (var i = 0; i < 8; i++) {
        await a.setCameraDevice('dev-$i');
        await pump(wire, members);
        final pa = legOf('a'), pb = legOf('b');
        expect(
          pa.deliversTo(pb, trackOf(pa, 'video')!),
          isTrue,
          reason: 'switch $i',
        );
        expect(pa.live.length, lessThanOrEqualTo(3), reason: 'a, switch $i');
        expect(pb.live.length, lessThanOrEqualTo(3), reason: 'b, switch $i');
      }
    });
  });

  group('a 1:1 call', () {
    const texture = MethodChannel('FlutterWebRTC/Texture1');

    setUp(() {
      mockNativeMic();
      final mic =
          TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger;
      // The local preview: one renderer texture, its event channel silent.
      mic.setMockMethodCallHandler(texture, (_) async => null);
    });

    Future<(VoiceService, FakeJsepPc)> end(String id) async {
      final svc = VoiceService(localPeerId: id, iceServers: const {})
        ..debugCryptorFactory = FakeFrameCryptorFactory();
      final pc = FakeJsepPc(id);
      final stream = await navigator.mediaDevices.getUserMedia({
        'audio': true,
        'video': false,
      });
      await pc.addTrack(stream.getAudioTracks().first, stream);
      svc.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: stream, peerId: id == 'a' ? 'b' : 'a');
      return (svc, pc);
    }

    Future<void> renegotiate(VoiceService from, VoiceService to) async {
      final offer = await from.createRenegotiationOffer();
      final answer = await to.handleRenegotiationOffer(offer!);
      await from.handleAnswer(answer!);
      await Future<void>.delayed(const Duration(milliseconds: 60));
    }

    void mockCaptures() {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(webrtcChannel, (call) async {
            if (call.method == 'createVideoRenderer') return {'textureId': 1};
            if (call.method == 'getUserMedia') {
              final video = (call.arguments as Map)['constraints']['video'];
              final n = DateTime.now().microsecondsSinceEpoch;
              return video == false
                  ? {
                      'streamId': 'mic-$n',
                      'audioTracks': [
                        {
                          'id': 'mic-$n',
                          'label': '',
                          'kind': 'audio',
                          'enabled': true,
                        },
                      ],
                      'videoTracks': [],
                    }
                  : {
                      'streamId': 'cam-$n',
                      'audioTracks': [],
                      'videoTracks': [
                        {
                          'id': 'cam-$n',
                          'label': '',
                          'kind': 'video',
                          'enabled': true,
                        },
                      ],
                    };
            }
            return null;
          });
    }

    Future<(VoiceService, FakeJsepPc, VoiceService, FakeJsepPc)> call() async {
      mockCaptures();
      final (sa, pa) = await end('a');
      final (sb, pb) = await end('b');
      final offer = await pa.createOffer();
      await pa.setLocalDescription(offer);
      await pb.setRemoteDescription(offer);
      final answer = await pb.createAnswer();
      await pb.setLocalDescription(answer);
      await pa.setRemoteDescription(answer);
      await sa.setSframeKey('b', Uint8List(32));
      await sb.setSframeKey('a', Uint8List(32));
      return (sa, pa, sb, pb);
    }

    test('camera toggles keep the call a bounded number of sections', () async {
      final (sa, pa, sb, pb) = await call();
      for (var i = 0; i < 10; i++) {
        final (who, peer, mine, theirs) = i.isEven
            ? (sa, sb, pa, pb)
            : (sb, sa, pb, pa);
        expect(await who.toggleVideo(), isTrue, reason: 'on, cycle $i');
        await renegotiate(who, peer);
        expect(
          mine.deliversTo(theirs, trackOf(mine, 'video')!),
          isTrue,
          reason: 'the camera is seen, cycle $i',
        );
        expect(await who.toggleVideo(), isFalse, reason: 'off, cycle $i');
        await renegotiate(who, peer);
        expect(pa.live.length, lessThanOrEqualTo(3), reason: 'a, cycle $i');
        expect(pb.live.length, lessThanOrEqualTo(3), reason: 'b, cycle $i');
        expect(pa.deliversTo(pb, trackOf(pa, 'audio')!), isTrue);
        expect(pb.deliversTo(pa, trackOf(pb, 'audio')!), isTrue);
      }
    });

    test(
      'a camera the peer\'s stop left goes back on a fresh section',
      () async {
        final (sa, pa, sb, pb) = await call();
        var resent = 0;
        sb.onMicResent = () => resent++;
        expect(await sa.toggleVideo(), isTrue);
        await renegotiate(sa, sb);
        // a turns its camera off while b turns its on: b's addTrack rides its
        // never-sent mirror of a's camera section, and a stops that section
        // before b's offer lands (b loses the crossing and applies a's offer).
        expect(await sa.toggleVideo(), isFalse);
        expect(await sb.toggleVideo(), isTrue);
        await sb.createRenegotiationOffer();
        final offer = await sa.createRenegotiationOffer();
        await pb.setLocalDescription(RTCSessionDescription(null, 'rollback'));
        final answer = await sb.handleRenegotiationOffer(offer!);
        await sa.handleAnswer(answer!);
        await Future<void>.delayed(const Duration(milliseconds: 80));
        expect(
          resent,
          1,
          reason: 'b noticed its camera rode a stopped section',
        );
        await renegotiate(sb, sa);
        expect(
          pb.deliversTo(pa, trackOf(pb, 'video')!),
          isTrue,
          reason: 'b\'s camera is seen again',
        );
        expect(pb.deliversTo(pa, trackOf(pb, 'audio')!), isTrue);
      },
      // Linux pauses the camera's track and never removes it, so a here never
      // stops a section b's camera could ride.
      skip: Platform.isLinux ? 'the camera keeps its section on Linux' : false,
    );
  });
}
