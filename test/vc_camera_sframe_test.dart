import 'dart:convert';
import 'dart:io' show File, Platform;

import 'package:flutter/services.dart';
import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/camera_sframe.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// The node as a 0.14.x member's descriptions reach us: no camera mark.
class MarkStrippingWire extends WireApi {
  final legacy = <String>{};

  @override
  Future<void> crateApiNetworkVoiceChannelSendSignal({
    required String serverId,
    required String channelId,
    required String peerId,
    required String signalType,
    required String payload,
  }) {
    var out = payload;
    if (legacy.contains(fromOf(peerId))) {
      final v = jsonDecode(payload);
      if (v is Map && v['sdp'] is String) {
        v['sdp'] = (v['sdp'] as String)
            .replaceAll('s=$kCameraSframeMark', 's=-');
        out = jsonEncode(v);
      }
    }
    return super.crateApiNetworkVoiceChannelSendSignal(
        serverId: serverId,
        channelId: channelId,
        peerId: peerId,
        signalType: signalType,
        payload: out);
  }
}

late MarkStrippingWire wire;

/// HOL-SEC-276: a camera turned off and on again, or switched to another
/// device, is a NEW sender on the sending end and a NEW receiver on the far
/// end; the SFrame cryptor of each end must move onto it, or the camera goes
/// out without SFrame (and the far end, its decryptor left behind, shows it).
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = MarkStrippingWire();
  setUpAll(() => RustLib.initMock(api: wire));

  group('a voice channel camera', () {
    late VoiceChannelService a, b;
    late Map<String, VoiceChannelService> members;
    late FakeFrameCryptorFactory nativeA, nativeB;
    final built = <FakeJsepPc>[];

    FakeJsepPc legOf(String n) =>
        built.lastWhere((p) => p.name.startsWith('$n#'));
    FakeJsepTransceiver camOf(FakeJsepPc leg) => leg.live
        .where((t) => t.kind == 'video' && t.sender.track != null)
        .single;
    // The far end's transceiver for the section [from]'s camera rides.
    FakeJsepTransceiver seenAt(FakeJsepPc to, FakeJsepPc from) =>
        to.live.where((t) => t.mid == camOf(from).mid).single;

    FakeFrameCryptorFactory native(String n) => n == 'a' ? nativeA : nativeB;
    Iterable<FakeJsepTransceiver> camsOn(FakeJsepPc leg) =>
        leg.live.where((t) => t.kind == 'video' && t.sender.track != null);
    // Whether any re-offer [n] sent after the first [since] sends a camera.
    bool offeredCamera(String n, int since) => wire.sent
        .where((m) => m.from == n && m.type == 'reneg_offer')
        .skip(since)
        .any((m) => RegExp(r'm=video [1-9][^\r]*\r\na=mid:[^\r]*\r\na=send')
            .hasMatch(jsonDecode(m.payload)['sdp'] as String));
    int offersBy(String n) =>
        wire.sent.where((m) => m.from == n && m.type == 'reneg_offer').length;

    void expectSealed(VoiceChannelService who, String n, VoiceChannelService peer,
        String p, String when) {
      final mine = legOf(n), theirs = legOf(p);
      expect(native(n).seals(camOf(mine).sender), isTrue,
          reason: 'no cryptor sits on the camera sender object, $when');
      expect(native(p).opens(seenAt(theirs, mine).receiver), isTrue,
          reason: 'no decryptor sits on the receiver carrying the camera, $when');
      expect(mine.deliversTo(theirs, camOf(mine).sender.track!.id!), isTrue,
          reason: 'the camera is seen, $when');
      expect(who.frameCryptor!.encrypts(p, camOf(mine).sender, kind: 'video'),
          isTrue,
          reason: 'the camera sender carries frames without SFrame, $when');
      expect(
          peer.frameCryptor!
              .decrypts(n, seenAt(theirs, mine).receiver, kind: 'video'),
          isTrue,
          reason: 'the far end opens the camera on a receiver it does not '
              'carry, $when');
    }

    setUp(() async {
      FakeJsepPc.modelReceivers = true;
      mockNativeMic();
      wire.queue.clear();
      wire.sent.clear();
      wire.legacy.clear();
      built.clear();
      wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
      nativeA = FakeFrameCryptorFactory();
      a = newMember('a', built)..debugCryptorFactory = nativeA;
      nativeB = FakeFrameCryptorFactory();
      b = newMember('b', built)..debugCryptorFactory = nativeB;
      a.cameraRebuildBeat = const Duration(milliseconds: 30);
      b.cameraRebuildBeat = const Duration(milliseconds: 30);
      members = {'a': a, 'b': b};
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
      await a.setSframeKey(1, Uint8List(32));
      await b.setSframeKey(1, Uint8List(32));
    });

    tearDown(() async {
      await a.closeAll();
      await b.closeAll();
      FakeJsepPc.modelReceivers = false;
    });

    Future<void> connect() async {
      await a.connectToPeer('b');
      await pump(wire, members);
    }

    test('a re-enabled voice channel camera is encrypted', () async {
      await connect();
      final leg = legOf('a');
      for (var i = 0; i < 4; i++) {
        await a.startCamera();
        await pump(wire, members);
        expectSealed(a, 'a', b, 'b', 'enable ${i + 1}');
        await a.stopCamera();
        await pump(wire, members);
      }
      expect(identical(legOf('a'), leg), isTrue,
          reason: 'two current ends rebuilt the leg for a camera toggle');
    });

    test('both ends toggling keep both cameras sealed', () async {
      await connect();
      for (var i = 0; i < 3; i++) {
        await a.startCamera();
        await b.startCamera();
        await pump(wire, members);
        expectSealed(a, 'a', b, 'b', 'a, cycle $i');
        expectSealed(b, 'b', a, 'a', 'b, cycle $i');
        await a.stopCamera();
        await b.stopCamera();
        await pump(wire, members);
      }
    });

    test('a camera device switch keeps SFrame on the new sender', () async {
      await connect();
      await a.startCamera();
      await pump(wire, members);
      for (var i = 0; i < 3; i++) {
        await a.setCameraDevice('dev-$i');
        await pump(wire, members);
        expectSealed(a, 'a', b, 'b', 'switch $i');
      }
    }, skip: Platform.isLinux ? 'no live camera switch on Linux' : false);

    test('a camera the peer\'s stop left goes back on under SFrame', () async {
      await connect();
      await a.startCamera();
      await pump(wire, members);
      // b's addTrack rides its never-sent mirror of the section a stops, and
      // b heals by sending its camera again on a fresh sender.
      await a.stopCamera();
      await b.startCamera();
      await pump(wire, members);
      expectSealed(b, 'b', a, 'a', 'after the heal');
    });

    test('every description we send names the camera mark', () async {
      await connect();
      await a.startCamera();
      await pump(wire, members);
      final sdps = wire.sent
          .where((m) => m.type.startsWith('sdp_') || m.type.startsWith('reneg_'))
          .toList();
      expect({for (final m in sdps) m.type},
          containsAll(['sdp_offer', 'sdp_answer', 'reneg_offer', 'reneg_answer']));
      for (final m in sdps) {
        expect(sdpMarksCameraSframe(jsonDecode(m.payload)['sdp'] as String),
            isTrue,
            reason: '${m.from} sent a ${m.type} without the mark');
      }
    });

    test(
        'toward a peer that keeps its decryptor (0.14.x) the camera stays '
        'sealed and the leg is rebuilt', () async {
      wire.legacy.add('b');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      expectSealed(a, 'a', b, 'b', 'first enable');
      final first = legOf('a');
      await a.stopCamera();
      await pump(wire, members);
      // A loaded machine can end the pump before the stop's renegotiation
      // settles, and a camera started then waits for a stable leg.
      for (var i = 0;
          i < 20 &&
              legOf('a').signalingState !=
                  RTCSignalingState.RTCSignalingStateStable;
          i++) {
        await pump(wire, members);
      }
      expect(legOf('a').signalingState, RTCSignalingState.RTCSignalingStateStable,
          reason: 'the camera stop never settled');
      await a.startCamera();
      expect(a.frameCryptor!.encrypts('b', camOf(legOf('a')).sender, kind: 'video'),
          isTrue,
          reason: 'the camera went out in clear before the rebuild');
      await pump(wire, members);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await pump(wire, members);
      expect(identical(legOf('a'), first), isFalse,
          reason: 'a 0.14.x peer never moves its decryptor: only a fresh leg '
              'shows it the camera');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
      // What a 0.14.x end binds: its FIRST video receiver, once per leg.
      final video = legOf('b').live.where((t) => t.kind == 'video').toList();
      expect(video.length, 1,
          reason: 'the fresh leg must carry the camera on its only video '
              'section, the one a 0.14.x member binds');
    });

    test(
        'from a peer that keeps its encryptor (0.14.x) a camera on a new '
        'receiver is opened there and the leg is rebuilt', () async {
      wire.legacy.add('a');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      final first = legOf('b');
      await a.stopCamera();
      await pump(wire, members);
      await a.startCamera();
      await pump(wire, members);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await pump(wire, members);
      expect(identical(legOf('b'), first), isFalse,
          reason: 'a 0.14.x sender left its cryptor behind: only a fresh leg '
              'seals its camera again');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
      final reported = <String>[];
      b.onSframeCryptorState = (peer, kind, rx, st) =>
          reported.add('$peer|$kind|${rx ? 'rx' : 'tx'}');
      nativeB.made.lastWhere((c) => c.name.startsWith('rx')).onFrameCryptorStateChanged!(
          'a', FrameCryptorState.FrameCryptorStateDecryptionFailed);
      expect(reported, ['a|video|rx'],
          reason: 'the fresh leg\'s camera failures go unheard by the heal');
    });

    test(
        'a dark camera waiting for its rebuild does not run the group key '
        'heal', () async {
      wire.legacy.add('a');
      b.cameraRebuildBeat = const Duration(minutes: 5);
      final reported = <String>[];
      b.onSframeCryptorState = (peer, kind, rx, st) =>
          reported.add('$peer|$kind|${rx ? 'rx' : 'tx'}');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      await a.stopCamera();
      await pump(wire, members);
      await a.startCamera();
      await pump(wire, members);
      final video = nativeB.made.lastWhere((c) => c.name.startsWith('rx'));
      final audio = nativeB.made.firstWhere((c) => c.name.startsWith('rx'));
      const failed = FrameCryptorState.FrameCryptorStateDecryptionFailed;
      video.onFrameCryptorStateChanged!('a', failed);
      audio.onFrameCryptorStateChanged!('a', failed);
      expect(reported, ['a|audio|rx'],
          reason: 'only the voice may call for the MLS heal ladder');
    });

    test('a device switch toward a 0.14.x peer rebuilds the leg', () async {
      wire.legacy.add('b');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      final first = legOf('a');
      await a.setCameraDevice('dev-1');
      await pump(wire, members);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await pump(wire, members);
      expect(identical(legOf('a'), first), isFalse,
          reason: 'the switched camera reaches a decryptor left behind');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
    }, skip: Platform.isLinux ? 'no live camera switch on Linux' : false);

    test('heal and key change keep the decryptor on the receiving section',
        () async {
      await connect();
      // b's camera rides its mirror of a's section; a's comes back on a new one.
      await a.startCamera();
      await pump(wire, members);
      await b.startCamera();
      await pump(wire, members);
      await a.stopCamera();
      await pump(wire, members);
      await a.startCamera();
      await pump(wire, members);
      expectSealed(a, 'a', b, 'b', 'after the toggle');
      await b.rebindReceiversFor('a');
      expectSealed(a, 'a', b, 'b', 'after heal step 1');
      await b.setSframeKey(2, Uint8List(32));
      expectSealed(a, 'a', b, 'b', 'after a key change');
    });

    test(
        'a camera added again on the same track (Linux keeps it open) is '
        'sealed on its new sender', () async {
      mockNativeMic(cameraTrackId: 'cam-T');
      await connect();
      final leg = legOf('a');
      RTCRtpSender? before;
      for (var i = 0; i < 3; i++) {
        await a.startCamera();
        await pump(wire, members);
        final sender = camOf(legOf('a')).sender;
        expect(sender.senderId, 'cam-T',
            reason: 'libwebrtc names a new sender after its track');
        expect(identical(sender, before), isFalse);
        before = sender;
        expectSealed(a, 'a', b, 'b', 'enable ${i + 1}');
        await a.stopCamera();
        await pump(wire, members);
        expect(legOf('a').live.where((t) => t.sender.senderId == 'cam-T'),
            isEmpty,
            reason: 'the stopped section left the list, freeing the id');
      }
      expect(identical(legOf('a'), leg), isTrue);
    });

    test('a camera added while the leg negotiates is sealed once it settles',
        () async {
      mockNativeMic(cameraTrackId: 'cam-T');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      await a.stopCamera();
      await pump(wire, members);
      // A mic re-capture's offer is out; the camera comes on before its answer.
      await a.setAudioInputDevice('mic-other');
      expect(legOf('a').signalingState,
          RTCSignalingState.RTCSignalingStateHaveLocalOffer);
      await a.startCamera();
      expect(camsOn(legOf('a')), isEmpty,
          reason: 'a camera joined a negotiation under way');
      await pump(wire, members);
      expectSealed(a, 'a', b, 'b', 'added once the leg settled');
    });

    test('a key that lands after the camera seals both halves', () async {
      await a.closeAll();
      await b.closeAll();
      await a.startAudio('srv', 'vc');
      await b.startAudio('srv', 'vc');
      await connect();
      await a.startCamera();
      await pump(wire, members);
      expect(nativeA.seals(camOf(legOf('a')).sender), isFalse,
          reason: 'a cryptor made before any key');
      await a.setSframeKey(1, Uint8List(32));
      await b.setSframeKey(1, Uint8List(32));
      expectSealed(a, 'a', b, 'b', 'once the key landed');
    });

    test('a camera whose cryptor cannot be made stays off', () async {
      await connect();
      nativeA.failSender = (s) => s.track?.kind == 'video';
      final offers = offersBy('a');
      expect(await a.startCamera(), isNull,
          reason: 'the toggle shows a camera that cannot be sealed as on');
      await pump(wire, members);
      expect(a.isCameraOn, isFalse);
      expect(camsOn(legOf('a')), isEmpty,
          reason: 'an unsealed camera sender is left on the leg');
      expect(offeredCamera('a', offers), isFalse,
          reason: 'a camera without SFrame was offered');
      nativeA.failSender = null;
      expect(await a.startCamera(), isNotNull);
      await pump(wire, members);
      expect(offeredCamera('a', offers), isTrue, reason: 'the check is blind');
      expectSealed(a, 'a', b, 'b', 'turned on again');
    });

    test('a switched camera whose cryptor cannot be made goes off', () async {
      await connect();
      await a.startCamera();
      await pump(wire, members);
      var unsealed = 0;
      a.onCameraUnsealed = () => unsealed++;
      nativeA.failSender = (s) => s.track?.kind == 'video';
      final offers = offersBy('a');
      await a.setCameraDevice('dev-1');
      await pump(wire, members);
      expect(unsealed, 1, reason: 'the camera toggle was not told to go off');
      expect(camsOn(legOf('a')), isEmpty,
          reason: 'the switched camera rides the leg without SFrame');
      expect(offeredCamera('a', offers), isFalse,
          reason: 'the unsealed camera was offered');
    }, skip: Platform.isLinux ? 'no live camera switch on Linux' : false);

    test('a renegotiation answer for a rebuilt leg never reaches the fresh one',
        () async {
      await connect();
      await a.startCamera();
      await pump(wire, members, hold: (m) => m.type == 'reneg_answer');
      final stale = wire.queue.singleWhere((m) => m.type == 'reneg_answer');
      wire.queue.remove(stale);
      await a.closePeer('b');
      await a.connectToPeer('b');
      final fresh = legOf('a');
      expect(fresh.signalingState,
          RTCSignalingState.RTCSignalingStateHaveLocalOffer);
      await a.handleSignal('b', 'reneg_answer', stale.payload, 'srv', 'vc');
      expect(fresh.remoteApplied, 0,
          reason: 'the old leg\'s answer landed on the fresh leg');
      await pump(wire, members);
      final mic = fresh.live
          .where((t) => t.kind == 'audio' && t.sender.track != null)
          .first
          .sender
          .track!
          .id!;
      expect(fresh.deliversTo(legOf('b'), mic), isTrue,
          reason: 'the fresh leg never took its own answer');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
    });

    test('a held camera rebuild survives the peer offering meanwhile',
        () async {
      wire.legacy.add('b');
      final window = VoiceChannelService.legRebuildWindow;
      VoiceChannelService.legRebuildWindow = const Duration(milliseconds: 50);
      addTearDown(() => VoiceChannelService.legRebuildWindow = window);
      a.cameraRebuildSpacing = const Duration(seconds: 3);
      await connect();
      await a.startCamera();
      await pump(wire, members);
      await a.stopCamera();
      await pump(wire, members);
      await a.startCamera(); // the first move rebuilds at once
      await pump(wire, members);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      await pump(wire, members);
      final rebuilt = legOf('a');
      await a.stopCamera();
      await pump(wire, members);
      await a.startCamera(); // the second waits its spacing
      await pump(wire, members);
      await Future<void>.delayed(const Duration(milliseconds: 100));
      final held = legOf('a');
      expect(identical(held, rebuilt), isTrue);
      expect(a.debugRebuildHeldBack('b'), isTrue);
      // b re-captures its mic: an offer with no camera change.
      await b.setAudioInputDevice('mic-other');
      await pump(wire, members);
      expect(identical(legOf('a'), held), isTrue);
      expect(a.debugRebuildHeldBack('b'), isTrue,
          reason: 'the peer\'s offer cancelled the camera rebuild: the 0.14.x '
              'end keeps its decryptor on the old section');
      await Future<void>.delayed(const Duration(seconds: 3));
      await pump(wire, members);
      expect(identical(legOf('a'), held), isFalse,
          reason: 'the held camera rebuild never ran');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
    });

    test('a camera rebuild the peer never took is asked for again', () async {
      wire.legacy.add('a');
      final window = VoiceChannelService.legRebuildWindow;
      VoiceChannelService.legRebuildWindow = const Duration(milliseconds: 200);
      addTearDown(() => VoiceChannelService.legRebuildWindow = window);
      b.cameraRebuildSpacing = const Duration(milliseconds: 300);
      await connect();
      await a.startCamera();
      await pump(wire, members);
      final first = legOf('b');
      await a.stopCamera();
      await pump(wire, members);
      var lost = false;
      await a.startCamera();
      await pump(wire, members, drop: (m) {
        if (m.type != 'leg_restart' || lost) return false;
        return lost = true;
      });
      expect(lost, isTrue, reason: 'b (it does not dial) never asked a to');
      for (var i = 0; i < 6; i++) {
        await Future<void>.delayed(const Duration(milliseconds: 200));
        await pump(wire, members);
      }
      expect(identical(legOf('b'), first), isFalse,
          reason: 'a lost leg restart left the camera dark for good');
      expectSealed(a, 'a', b, 'b', 'on the fresh leg');
    });

    for (final legacyId in ['a', 'b']) {
      test(
          'both cameras on, $legacyId without the mark: one toggle, one '
          'rebuild', () async {
        wire.legacy.add(legacyId);
        await connect();
        await a.startCamera();
        await pump(wire, members);
        await b.startCamera();
        await pump(wire, members);
        await a.stopCamera();
        await pump(wire, members);
        await a.startCamera();
        await pump(wire, members);
        for (var i = 0; i < 4; i++) {
          await Future<void>.delayed(const Duration(milliseconds: 200));
          await pump(wire, members);
        }
        expect(a.debugRebuildHeldBack('b') || b.debugRebuildHeldBack('a'),
            isFalse,
            reason: 'the fresh leg moved a cryptor again: a rebuild chain');
        expectSealed(a, 'a', b, 'b', 'a, on the fresh leg');
        expectSealed(b, 'b', a, 'a', 'b, on the fresh leg');
      });
    }
  });

  group('a 1:1 call camera', () {
    late FakeJsepPc pa, pb;
    late VoiceService sa, sb;
    final natives = <String, FakeFrameCryptorFactory>{};

    void mockCaptures() {
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(webrtcChannel, (call) async {
        if (call.method == 'createVideoRenderer') return {'textureId': 1};
        if (call.method == 'frameCryptorFactoryCreateKeyProvider') {
          return {'keyProviderId': 'kp'};
        }
        if (call.method == 'getUserMedia') {
          final video = (call.arguments as Map)['constraints']['video'];
          final n = DateTime.now().microsecondsSinceEpoch;
          final kind = video == false ? 'audio' : 'video';
          final track = {
            'id': '$kind-$n',
            'label': '',
            'kind': kind,
            'enabled': true,
          };
          return {
            'streamId': 's-$n',
            'audioTracks': [if (kind == 'audio') track],
            'videoTracks': [if (kind == 'video') track],
          };
        }
        return null;
      });
      TestDefaultBinaryMessengerBinding.instance.defaultBinaryMessenger
          .setMockMethodCallHandler(
              const MethodChannel('FlutterWebRTC/Texture1'), (_) async => null);
    }

    Future<(VoiceService, FakeJsepPc)> end(String id, String peer) async {
      final svc = VoiceService(localPeerId: id, iceServers: const {})
        ..debugCryptorFactory = (natives[id] = FakeFrameCryptorFactory());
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
      await Future<void>.delayed(const Duration(milliseconds: 80));
    }

    setUp(() async {
      FakeJsepPc.modelReceivers = true;
      mockCaptures();
      (sa, pa) = await end('a', 'b');
      (sb, pb) = await end('b', 'a');
      final offer = await pa.createOffer();
      await pa.setLocalDescription(offer);
      await pb.setRemoteDescription(offer);
      final answer = await pb.createAnswer();
      await pb.setLocalDescription(answer);
      await pa.setRemoteDescription(answer);
      await sa.setSframeKey('b', Uint8List(32));
      await sb.setSframeKey('a', Uint8List(32));
    });

    tearDown(() => FakeJsepPc.modelReceivers = false);

    FakeJsepTransceiver camOf(FakeJsepPc pc) => pc.live
        .where((t) => t.kind == 'video' && t.sender.track != null)
        .single;

    void expectSealed(String when) {
      final cam = camOf(pa);
      final seen = pb.live.where((t) => t.mid == cam.mid).single;
      expect(pa.deliversTo(pb, cam.sender.track!.id!), isTrue, reason: when);
      expect(sa.frameCryptor!.encrypts('b', cam.sender, kind: 'video'), isTrue,
          reason: 'the call camera goes out without SFrame, $when');
      expect(natives['a']!.seals(cam.sender), isTrue,
          reason: 'no cryptor sits on the call camera sender object, $when');
      expect(natives['b']!.opens(seen.receiver), isTrue,
          reason: 'no decryptor sits on the call camera receiver, $when');
      expect(sb.frameCryptor!.decrypts('a', seen.receiver, kind: 'video'),
          isTrue,
          reason: 'the far end opens the call camera elsewhere, $when');
    }

    test('a camera turned off and on again stays sealed', () async {
      for (var i = 0; i < 3; i++) {
        expect(await sa.toggleVideo(), isTrue);
        await renegotiate(sa, sb);
        expectSealed('enable ${i + 1}');
        expect(await sa.toggleVideo(), isFalse);
        await renegotiate(sa, sb);
      }
    });

    test('a camera device switch stays sealed', () async {
      expect(await sa.toggleVideo(), isTrue);
      await renegotiate(sa, sb);
      for (var i = 0; i < 3; i++) {
        expect(await sa.setCameraDevice('dev-$i'), isTrue);
        await renegotiate(sa, sb);
        expectSealed('switch $i');
      }
    }, skip: Platform.isLinux ? 'no live camera switch on Linux' : false);
  });

  test('no voice channel camera path binds a cryptor that cannot move', () {
    final src = File('lib/src/core/services/voice_channel_service.dart')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    expect(RegExp(r"enableFor(Sender|Receiver)\([^;]*kind: 'video'").hasMatch(src),
        isFalse,
        reason: 'an idempotent enable keeps the cryptor on the old section');
    expect(RegExp(r"disableSender\(peerId, kind: 'video'\)").hasMatch(src),
        isFalse,
        reason: 'a drop before the rebind hides the move a 0.14.x peer needs');
  });

  test('a camera the service cannot seal turns the toggle off', () {
    final src = File('lib/src/core/providers/voice_channel_provider.dart')
        .readAsStringSync()
        .replaceAll('\r\n', '\n');
    expect(
        RegExp(r'svc\.onCameraUnsealed = \(\) \{\s*if \(state\.isCameraOn && !_leaving\) \{\s*unawaited\(toggleCamera\(\)')
            .hasMatch(src),
        isTrue,
        reason: 'the camera reads on while no leg may carry it');
  });

  group('the camera mark', () {
    const sdp = 'v=0\r\no=- 1 1 IN IP4 127.0.0.1\r\ns=-\r\nt=0 0\r\n'
        'm=video 9 UDP/TLS/RTP/SAVPF 96\r\na=mid:0\r\n';

    test('names the session, reads back, and only there', () {
      final marked = markCameraSframe(sdp);
      expect(marked, contains('\r\ns=$kCameraSframeMark\r\n'));
      expect(marked.replaceFirst('s=$kCameraSframeMark', 's=-'), sdp);
      expect(sdpMarksCameraSframe(marked), isTrue);
      expect(sdpMarksCameraSframe(sdp), isFalse);
      expect(
          sdpMarksCameraSframe(
              '${sdp}s=$kCameraSframeMark\r\n'.replaceFirst('s=-\r\n', '')),
          isFalse,
          reason: 'a line inside a media section is no session name');
      expect(sdpMarksCameraSframe(sdp.replaceFirst('s=-', 's=${kCameraSframeMark}x')),
          isFalse);
    });
  });
}
