import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/local_meter_loopback.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// A Music or Hi-Fi call (stereo Opus) stays stereo through every 1:1
/// renegotiation. The sender's encoder follows the RECEIVER's description
/// (`stereo=1`), and libwebrtc writes plain `minptime=10;useinbandfec=1` in
/// every offer and answer it makes: a re-offer or its answer that skipped the
/// munge (a noise suppression switch, a device switch, the camera) turned the
/// far end mono for the rest of the call. Voice rooms and meetings (one
/// service) munge every description already; the last test keeps it so.

/// Writes an Opus rtpmap and libwebrtc's default fmtp into every audio
/// section, as the native side does, and remembers what was applied.
class _OpusPc extends FakeJsepPc {
  _OpusPc(super.name);

  final List<String> localSdps = [];
  final List<String> remoteSdps = [];

  static String _withOpus(String sdp) => sdp
      .split('\r\n')
      .expand((l) => l.startsWith('m=audio')
          ? [
              l.replaceFirst(RegExp(r' 0$'), ' 111'),
              'a=rtpmap:111 opus/48000/2',
              'a=fmtp:111 minptime=10;useinbandfec=1',
            ]
          : [l])
      .join('\r\n');

  @override
  Future<RTCSessionDescription> createOffer(
      [Map<String, dynamic>? constraints]) async {
    final d = await super.createOffer(constraints);
    return RTCSessionDescription(_withOpus(d.sdp!), d.type);
  }

  @override
  Future<RTCSessionDescription> createAnswer(
      [Map<String, dynamic>? constraints]) async {
    final d = await super.createAnswer(constraints);
    return RTCSessionDescription(_withOpus(d.sdp!), d.type);
  }

  @override
  Future<void> setLocalDescription(RTCSessionDescription d) async {
    await super.setLocalDescription(d);
    if (d.type != 'rollback') localSdps.add(d.sdp!);
  }

  @override
  Future<void> setRemoteDescription(RTCSessionDescription d) async {
    await super.setRemoteDescription(d);
    if (d.type != 'rollback') remoteSdps.add(d.sdp!);
  }
}

/// The fmtp of every live audio section of [sdp].
List<String> _audioFmtps(String sdp) {
  final out = <String>[];
  var audio = false, live = false;
  for (final l in sdp.split('\r\n')) {
    if (l.startsWith('m=')) {
      audio = l.startsWith('m=audio');
      live = l.split(' ')[1] != '0';
    } else if (audio && live && l.startsWith('a=fmtp:111 ')) {
      out.add(l);
    }
  }
  return out;
}

class _End {
  _End(this.svc, this.pc);
  final VoiceService svc;
  final _OpusPc pc;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  final wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));
  setUp(mockNativeMic);

  Future<_End> end(String id, {required bool stereo}) async {
    final svc = VoiceService(localPeerId: id, iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory()
      ..opusStereo = stereo
      ..opusBitrate = stereo ? 128000 : 64000;
    final pc = _OpusPc(id);
    final stream = await navigator.mediaDevices
        .getUserMedia({'audio': true, 'video': false});
    await pc.addTrack(stream.getAudioTracks().first, stream);
    svc.debugAdoptPeerConnection(pc, callId: 'c1', localStream: stream);
    return _End(svc, pc);
  }

  Future<void> renegotiate(_End from, _End to) async {
    final offer = await from.svc.createRenegotiationOffer();
    final answer = await to.svc.handleRenegotiationOffer(offer!);
    await from.svc.handleAnswer(answer!);
    await Future<void>.delayed(const Duration(milliseconds: 60));
  }

  /// What [e]'s side asks of the far encoder, as both ends hold it now.
  void expectAsks(_End e, _End far, {required bool stereo, required String why}) {
    final mine = _audioFmtps(e.pc.localSdps.last);
    final held = _audioFmtps(far.pc.remoteSdps.last);
    expect(mine, isNotEmpty, reason: why);
    for (final fmtps in [mine, held]) {
      for (final f in fmtps) {
        expect(f.contains('stereo=1'), stereo, reason: '$why: $f');
        expect(f.contains('sprop-stereo=1'), stereo, reason: '$why: $f');
        expect(f, contains('maxaveragebitrate=${e.svc.opusBitrate}'),
            reason: why);
      }
    }
  }

  test('a Music call stays stereo through re-captures and their renegs',
      () async {
    final a = await end('a', stereo: true), b = await end('b', stereo: true);
    for (var i = 0; i < 4; i++) {
      final (who, peer) = i.isEven ? (a, b) : (b, a);
      expect(await who.svc.updateNoiseSuppression(i % 4 >= 2), isTrue);
      await renegotiate(who, peer);
      expectAsks(who, peer, stereo: true, why: 'offerer, step $i');
      expectAsks(peer, who, stereo: true, why: 'answerer, step $i');
    }
  });

  test('each end asks for its own quality on a renegotiation', () async {
    final a = await end('a', stereo: true), b = await end('b', stereo: false);
    expect(await a.svc.updateNoiseSuppression(false), isTrue);
    await renegotiate(a, b);
    expectAsks(a, b, stereo: true, why: 'a re-offered in Music');
    expectAsks(b, a, stereo: false, why: 'b answered in Voice');
    await renegotiate(b, a);
    expectAsks(b, a, stereo: false, why: 'b re-offered in Voice');
    expectAsks(a, b, stereo: true, why: 'a answered in Music');
  });

  test('a voice room leg stays stereo through re-captures', () async {
    wire.queue.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    final legs = <String, _OpusPc>{};
    VoiceChannelService member(String id) {
      final svc = VoiceChannelService(
        localPeerId: id,
        iceServers: const {},
        aloneMeter: AloneMeterKeeper<MediaStream, Object>(
          start: (_) async => Object(),
          stop: (_) async {},
        ),
      )
        ..debugCryptorFactory = FakeFrameCryptorFactory()
        ..opusStereo = true
        ..opusBitrate = 128000;
      svc.pcFactory = (_) async => legs[id] = _OpusPc(id);
      return svc;
    }

    final a = member('a'), b = member('b');
    final members = {'a': a, 'b': b};
    await a.startAudio('srv', 'vc');
    await b.startAudio('srv', 'vc');
    await a.connectToPeer('b');
    await pump(wire, members);
    for (var i = 0; i < 4; i++) {
      final who = i.isEven ? a : b;
      final before = legs['a']!.localSdps.length + legs['b']!.localSdps.length;
      await who.updateNoiseSuppression(i % 4 >= 2);
      await pump(wire, members);
      expect(legs['a']!.localSdps.length + legs['b']!.localSdps.length,
          greaterThan(before), reason: 'step $i renegotiated');
      for (final (me, far) in [('a', 'b'), ('b', 'a')]) {
        final mine = _audioFmtps(legs[me]!.localSdps.last);
        final held = _audioFmtps(legs[far]!.remoteSdps.last);
        expect(mine, isNotEmpty);
        for (final f in [...mine, ...held]) {
          expect(f, contains('stereo=1'), reason: '$me, step $i: $f');
          expect(f, contains('sprop-stereo=1'), reason: '$me, step $i: $f');
        }
      }
    }
    await a.closeAll();
    await b.closeAll();
  });
}
