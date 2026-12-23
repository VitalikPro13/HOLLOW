import 'dart:io';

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

/// After a microphone change a leg holds two audio sections, and the newest
/// one is idle at the end that changed it. A heal that moved the decryptor
/// there left the live voice without one: its frames reach the speakers as
/// noise. The heal follows the section the peer sends on.
void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  setUp(() {
    mockNativeMic();
    FakeJsepPc.modelReceivers = true;
    wire.queue.clear();
    wire.sent.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    debugSetReceiverVolume = (_, _) async {};
  });
  tearDown(() {
    FakeJsepPc.modelReceivers = false;
    debugSetReceiverVolume = null;
  });

  bool receives(FakeJsepTransceiver t) =>
      t.kind == 'audio' &&
      (t.current == TransceiverDirection.SendRecv ||
          t.current == TransceiverDirection.RecvOnly);

  /// The decryptor sits on the one section that receives, and nowhere else.
  void expectOpen(FakeJsepPc pc, FakeFrameCryptorFactory f, String when) {
    final live = pc.live.where(receives).toList();
    expect(live, hasLength(1), reason: '$when: the setup is not the one meant');
    expect([
      for (final t in pc.live)
        if (t.kind == 'audio' && f.opens(t.receiver)) t.mid,
    ], [
      live.single.mid
    ], reason: '$when: the live voice plays undecrypted');
  }

  /// Native reports one frame it could not open; the heal makes a NEW
  /// decryptor, since the old one may be the wedged one.
  Future<void> badFrame(FakeFrameCryptorFactory f) async {
    final c = f.made.lastWhere((c) => c.receiver != null && !c.disposed);
    c.onFrameCryptorStateChanged!(
        c.participantId, FrameCryptorState.FrameCryptorStateDecryptionFailed);
    await pumpEventQueue();
    await Future<void>.delayed(const Duration(milliseconds: 40));
    expect(c.disposed, isTrue, reason: 'the wedged decryptor was kept');
  }

  group('DM call', () {
    late _End a, b;

    Future<_End> end(String id) async {
      final f = FakeFrameCryptorFactory();
      final svc = VoiceService(localPeerId: id, iceServers: const {})
        ..debugCryptorFactory = f;
      final pc = FakeJsepPc(id);
      final stream = await navigator.mediaDevices
          .getUserMedia({'audio': true, 'video': false});
      await pc.addTrack(stream.getAudioTracks().first, stream);
      svc.debugAdoptPeerConnection(pc,
          callId: 'c1', localStream: stream, peerId: 'peer');
      return _End(svc, pc, f);
    }

    Future<void> renegotiate(_End from, _End to) async {
      final offer = await from.svc.createRenegotiationOffer();
      final answer = await to.svc.handleRenegotiationOffer(offer!);
      await from.svc.handleAnswer(answer!);
      await pumpEventQueue();
      await Future<void>.delayed(const Duration(milliseconds: 40));
    }

    /// [who] opens its microphone again; `false` first, noise suppression
    /// being on by default.
    Future<void> newMic(_End who, _End peer) async {
      who.ns = !who.ns;
      expect(await who.svc.updateNoiseSuppression(who.ns), isTrue);
      await renegotiate(who, peer);
    }

    void both(String when) {
      expectOpen(a.pc, a.f, '$when, a');
      expectOpen(b.pc, b.f, '$when, b');
    }

    setUp(() async {
      a = await end('a');
      b = await end('b');
      await renegotiate(a, b);
      for (final e in [a, b]) {
        await e.svc.setSframeKey('peer', Uint8List(32));
      }
      both('at the start');
    });

    for (final (name, changes) in <(String, List<bool>)>[
      ('no mic change', []),
      ('our mic change', [true]),
      ('their mic change', [false]),
      ('two mic changes of ours', [true, true]),
      ('both sides changed', [true, false]),
      ('both sides changed, they first', [false, true]),
    ]) {
      Future<void> change() async {
        for (final ours in changes) {
          await newMic(ours ? a : b, ours ? b : a);
        }
        both('after $name');
      }

      test('$name, then an ICE restart', () async {
        await change();
        await a.svc.healSframeAfterTransportRebuild();
        await b.svc.healSframeAfterTransportRebuild();
        both('after the restart');
      });

      test('$name, then a frame that does not open', () async {
        await change();
        await badFrame(a.f);
        await badFrame(b.f);
        both('after the heal');
      });
    }

    test('a key put on after a mic change opens the live section', () async {
      for (final ours in [true, false]) {
        await newMic(ours ? a : b, ours ? b : a);
        for (final e in [a, b]) {
          await e.svc.frameCryptor!.disableForPeer('peer');
          await e.svc.setSframeKey('peer', Uint8List(32));
        }
        both('keyed again');
      }
    });

    test('a camera heal follows the section the peer sends on', () async {
      final cam = await navigator.mediaDevices
          .getUserMedia({'audio': false, 'video': true});
      await b.pc.addTrack(cam.getVideoTracks().first, cam);
      await renegotiate(b, a);
      final live = a.pc.live.singleWhere((t) => t.kind == 'video');
      expect(a.f.opens(live.receiver), isTrue);
      // A newer section only we would send on.
      a.pc.all.add(FakeJsepTransceiver(
          FakeJsepSender('own-cam'), TransceiverDirection.SendOnly,
          kind: 'video')
        ..mid = 'own'
        ..current = TransceiverDirection.SendOnly);
      await badFrame(a.f);
      expect(a.f.opens(live.receiver), isTrue, reason: 'moved by a bad frame');
      await a.svc.healSframeAfterTransportRebuild();
      expect(a.f.opens(live.receiver), isTrue, reason: 'moved by the restart');
      // Nothing settled as sending yet: the newest, as before.
      live.current = null;
      await a.svc.frameCryptor!.disableReceiver('peer', kind: 'video');
      await a.svc.setSframeKey('peer', Uint8List(32));
      expect([for (final t in a.pc.live) if (t.kind == 'video' && a.f.opens(t.receiver)) t.mid],
          ['own']);
    });

    test('a heal while the peer is muted', () async {
      await newMic(a, b);
      b.svc.setMuted(true);
      await badFrame(a.f);
      expectOpen(a.pc, a.f, 'while muted');
      b.svc.setMuted(false);
      expectOpen(a.pc, a.f, 'after the unmute');
    });

    test('a heal while no section says it sends keeps the binding', () async {
      await newMic(a, b);
      final live = a.pc.live.firstWhere(receives);
      // The peer pauses its section without stopping it.
      final sent = b.pc.live.firstWhere((t) => t.sender.track != null);
      await b.pc.removeTrack(sent.sender);
      await renegotiate(b, a);
      expect(a.pc.live.where(receives), isEmpty);
      await badFrame(a.f);
      await a.svc.healSframeAfterTransportRebuild();
      expect(a.f.opens(live.receiver), isTrue,
          reason: 'the decryptor moved to a guess');
      expect([for (final t in a.pc.live) if (a.f.opens(t.receiver)) t.mid],
          hasLength(1));
    });

    test('several sections say they send: the one that opens now stays',
        () async {
      await newMic(b, a);
      final open = a.pc.live.firstWhere((t) => a.f.opens(t.receiver));
      final sdp = [
        'v=0',
        for (final t in a.pc.live) ...['m=audio 9 X 1', 'a=mid:${t.mid}', 'a=sendrecv'],
      ].map((l) => '$l\r\n').join();
      expect(a.pc.live, hasLength(2));
      await a.svc.debugAudioGuard!.setRemote(RTCSessionDescription(sdp, 'offer'));
      await pumpEventQueue();
      // Put it on the older one, then let a frame fail.
      final older = a.pc.live.firstWhere((t) => !identical(t, open));
      await a.svc.frameCryptor!.rebindReceiver('peer', older.receiver, kind: 'audio');
      await badFrame(a.f);
      expect(a.f.opens(older.receiver), isTrue, reason: 'moved to a guess');
    });

    test('a heal is one step: the key put on again cannot slip in between',
        () async {
      await newMic(a, b);
      a.svc.onSframeHealNeeded =
          () => a.svc.setSframeKey('peer', Uint8List(32));
      await badFrame(a.f);
      expectOpen(a.pc, a.f, 'after a heal that also puts the key on');
    });
  });

  group('room', () {
    late VoiceChannelService a, b;
    late Map<String, VoiceChannelService> members;
    late Map<String, FakeFrameCryptorFactory> cryptors;
    final built = <FakeJsepPc>[];
    FakeJsepPc legOf(String n) =>
        built.lastWhere((p) => p.name.startsWith('$n#'));

    setUp(() async {
      built.clear();
      cryptors = {};
      members = {};
      for (final id in ['a', 'b']) {
        final svc = members[id] = newMember(id, built);
        await svc.startAudio('srv', 'vc');
        svc.frameCryptor = FrameCryptorService(
            factory: cryptors[id] = FakeFrameCryptorFactory());
        await svc.frameCryptor!.init(sharedKey: true);
        await svc.setSframeKey(1, Uint8List(32));
      }
      a = members['a']!;
      b = members['b']!;
      await a.connectToPeer('b');
      await pump(wire, members);
    });
    tearDown(() async {
      await a.closeAll();
      await b.closeAll();
    });

    test('a heal after either side changed its microphone', () async {
      for (final (who, on) in [('a', false), ('b', false), ('a', true)]) {
        await members[who]!.updateNoiseSuppression(on);
        await pump(wire, members);
        for (final (id, peer) in [('a', 'b'), ('b', 'a')]) {
          expectOpen(legOf(id), cryptors[id]!, '$who changed, $id');
          final before = cryptors[id]!.made.lastWhere(
              (c) => c.receiver != null && !c.disposed);
          await members[id]!.rebindReceiversFor(peer);
          expect(before.disposed, isTrue, reason: 'the wedged one was kept');
          expectOpen(legOf(id), cryptors[id]!, '$who changed, $id healed');
        }
      }
    });

    test('a key that arrives after a microphone change', () async {
      await a.updateNoiseSuppression(false);
      await pump(wire, members);
      await a.frameCryptor!.disableForPeer('b');
      await a.setSframeKey(2, Uint8List(32));
      expectOpen(legOf('a'), cryptors['a']!, 'keyed late');
    });
  });

  test('a room never takes a voice the leg forwards for its own', () {
    final src = File('lib/src/core/services/voice_channel_service.dart')
        .readAsStringSync();
    final at = src.indexOf('Future<RTCRtpReceiver?> _voiceToOpen(');
    expect(src.substring(at, at + 330),
        contains('skip: (r) => _isFwdReceiver(peerId, r)'));
  });

  group('which voice', () {
    final receivers = [for (var i = 0; i < 3; i++) FakeJsepReceiver('r$i', 'audio')];

    Future<String?> pick(Set<int> sending, String? bound,
        {bool Function(RTCRtpReceiver r)? skip}) async {
      final guard = RemoteAudioGuard(_Sections(receivers),
          volumeOf: (_) => 1,
          name: 'p',
          cryptors: () => null,
          log: (_) {});
      RemoteAudioGuard.debugSilence = (_, _) async {};
      await guard.setRemote(RTCSessionDescription(
          'v=0\r\n${[
            for (var i = 0; i < 3; i++)
              'm=audio 9 X 1\r\na=mid:$i\r\n'
                  'a=${sending.contains(i) ? 'sendonly' : 'inactive'}\r\n',
          ].join()}',
          'offer'));
      return (await guard.voiceToOpen(bound, skip: skip))?.receiverId;
    }

    test('the only one the peer sends', () async {
      expect(await pick({0}, 'r2'), 'r0');
      expect(await pick({1}, null), 'r1');
    });
    test('with several, the one that opens now', () async {
      expect(await pick({0, 1, 2}, 'r1'), 'r1');
    });
    test('with several and none of them open, the newest of them', () async {
      expect(await pick({0, 1}, 'r2'), 'r1');
      expect(await pick({0, 1}, null), 'r1');
    });
    test('with none, the one bound now, else nothing', () async {
      expect(await pick({}, 'r1'), 'r1');
      expect(await pick({}, null), isNull);
      expect(await pick({}, 'gone'), isNull);
    });
    test('never one the caller sets aside', () async {
      expect(await pick({0, 2}, 'r2', skip: (r) => r.receiverId == 'r2'), 'r0');
    });
  });
}

class _End {
  _End(this.svc, this.pc, this.f);
  final VoiceService svc;
  final FakeJsepPc pc;
  final FakeFrameCryptorFactory f;
  bool ns = true;
}

/// Three audio sections, whatever is described.
class _Sections implements RTCPeerConnection {
  _Sections(this.heard);
  final List<FakeJsepReceiver> heard;

  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {}

  @override
  Future<List<RTCRtpTransceiver>> getTransceivers() async => [
        for (var i = 0; i < heard.length; i++)
          FakeJsepTransceiver(FakeJsepSender('s$i'), TransceiverDirection.RecvOnly,
              receiver: heard[i])
            ..mid = '$i',
      ];

  @override
  dynamic noSuchMethod(Invocation invocation) => null;
}
