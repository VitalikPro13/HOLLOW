import 'package:flutter_test/flutter_test.dart';
import 'package:flutter_webrtc/flutter_webrtc.dart';
import 'package:hollow/src/core/services/sdp_sections.dart';
import 'package:hollow/src/core/services/voice_service.dart';
import 'package:hollow/src/core/voice/voice_chain_settings.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_frame_cryptor.dart';
import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// The 1:1 call twin of vc_mic_section_reuse_test and sdp_section_cap_test,
/// over a fake that negotiates like libwebrtc: a retired mic section is
/// stopped only at our next offer and only while only we ever sent on it; a
/// mic the peer's stop left on a dead section goes back on a fresh one; a
/// voice the peer lost to our stop asks for a media rebuild; an over-cap
/// description (HOL-SEC-274) never reaches the connection.

class _Call {
  _Call(this.svc, this.pc);
  final VoiceService svc;
  final FakeJsepPc pc;
  int resent = 0;
  int rebuilds = 0;
}

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  setUpAll(() => RustLib.initMock(api: WireApi()));
  setUp(mockNativeMic);
  tearDown(() => VoiceService.peerVoiceHealWait = const Duration(seconds: 4));

  Future<MediaStream> mic() =>
      navigator.mediaDevices.getUserMedia({'audio': true, 'video': false});

  Future<_Call> end(String id) async {
    final svc = VoiceService(localPeerId: id, iceServers: const {})
      ..debugCryptorFactory = FakeFrameCryptorFactory();
    final pc = FakeJsepPc(id);
    final stream = await mic();
    await pc.addTrack(stream.getAudioTracks().first, stream);
    svc.debugAdoptPeerConnection(pc, callId: 'c1', localStream: stream);
    final call = _Call(svc, pc);
    svc.onMicResent = () => call.resent++;
    svc.onMediaRebuildWanted = () => call.rebuilds++;
    return call;
  }

  String micOf(FakeJsepPc pc) =>
      pc.live.map((t) => t.sender.track?.id).whereType<String>().single;

  /// [from] offers through the service, [to] answers through its service.
  Future<void> renegotiate(_Call from, _Call to) async {
    final offer = await from.svc.createRenegotiationOffer();
    final answer = await to.svc.handleRenegotiationOffer(offer!);
    await from.svc.handleAnswer(answer!);
    await Future<void>.delayed(const Duration(milliseconds: 60));
  }

  Future<(_Call, _Call)> call() async {
    final a = await end('a'), b = await end('b');
    final offer = await a.pc.createOffer();
    await a.pc.setLocalDescription(offer);
    await b.pc.setRemoteDescription(offer);
    final answer = await b.pc.createAnswer();
    await b.pc.setLocalDescription(answer);
    await a.pc.setRemoteDescription(answer);
    return (a, b);
  }

  test('re-captures keep both voices and stop only sections we alone sent on',
      () async {
    final (a, b) = await call();
    for (var i = 0; i < 10; i++) {
      final (who, peer) = i.isEven ? (a, b) : (b, a);
      expect(await who.svc.updateNoiseSuppression(i % 4 >= 2), isTrue);
      await renegotiate(who, peer);
      expect(a.pc.deliversTo(b.pc, micOf(a.pc)), isTrue, reason: 'a, step $i');
      expect(b.pc.deliversTo(a.pc, micOf(b.pc)), isTrue, reason: 'b, step $i');
    }
    expect(a.pc.live.length, lessThanOrEqualTo(3));
    expect(b.pc.live.length, lessThanOrEqualTo(3));
    expect(a.resent + b.resent + a.rebuilds + b.rebuilds, 0,
        reason: 'nothing to heal when re-captures take turns');
  });

  test('only a noise suppression flip asks for a re-capture and a reneg',
      () async {
    final (a, _) = await call();
    final limiter = a.svc.voiceChain.edit(
        (s) => s.copyWith(limiter: s.limiter.copyWith(ceilingDb: -2.0)));
    expect(await a.svc.updateVoiceChain(limiter), isFalse,
        reason: 'a limiter edit is live: no re-capture, no reneg');
    expect(await a.svc.updateNoiseSuppression(false), isTrue,
        reason: 'WebRTC NS flips with it: re-capture + reneg');
    expect(await a.svc.updateNoiseSuppression(false), isFalse);
    expect(a.svc.voiceChain.limiter.ceilingDb, -2.0,
        reason: 'the shorthand keeps the rest of the chain');
    expect(a.svc.voiceChain.preset, isNot(VoicePreset.defaults));
  });

  test('a mic the peer stopped goes back on a fresh section', () async {
    final (a, b) = await call();
    await a.svc.updateNoiseSuppression(false);
    await renegotiate(a, b);
    // b's re-capture rides a's retired section's mirror; a stops that section
    // before b's offer lands, and b (losing the crossing) applies a's offer.
    await b.svc.updateNoiseSuppression(false);
    await b.svc.createRenegotiationOffer();
    await a.svc.updateNoiseSuppression(true);
    final offer = await a.svc.createRenegotiationOffer();
    await b.pc.setLocalDescription(RTCSessionDescription(null, 'rollback'));
    final answer = await b.svc.handleRenegotiationOffer(offer!);
    await a.svc.handleAnswer(answer!);
    await Future<void>.delayed(const Duration(milliseconds: 80));
    expect(b.resent, 1, reason: 'b noticed its mic rode a stopped section');
    await renegotiate(b, a);
    expect(b.pc.deliversTo(a.pc, micOf(b.pc)), isTrue);
    expect(a.pc.deliversTo(b.pc, micOf(a.pc)), isTrue);
  });

  test('a voice the peer lost to our stop asks for a rebuild, unless it offers again',
      () async {
    VoiceService.peerVoiceHealWait = const Duration(milliseconds: 60);
    for (final healsItself in [false, true]) {
      final (a, b) = await call();
      await a.svc.updateNoiseSuppression(false);
      await renegotiate(a, b);
      await b.svc.updateNoiseSuppression(false);
      final bOffer = await b.svc.createRenegotiationOffer();
      await a.svc.updateNoiseSuppression(true);
      await a.svc.createRenegotiationOffer();
      // a loses the crossing: it applies b's offer, which still sends on the
      // section a has stopped.
      await a.pc.setLocalDescription(RTCSessionDescription(null, 'rollback'));
      final answer = await a.svc.handleRenegotiationOffer(bOffer!);
      await b.svc.handleAnswer(answer!);
      if (healsItself) {
        await Future<void>.delayed(const Duration(milliseconds: 20));
        await renegotiate(b, a);
      }
      await Future<void>.delayed(const Duration(milliseconds: 150));
      expect(a.rebuilds, healsItself ? 0 : 1, reason: 'healsItself=$healsItself');
    }
  });

  test('an over-cap description never reaches the connection (HOL-SEC-274)',
      () async {
    final (a, _) = await call();
    final over = StringBuffer('v=0\r\n');
    for (var i = 0; i <= maxSdpLiveSections; i++) {
      over.write('m=audio 9 X 0\r\na=mid:$i\r\na=sendrecv\r\n');
    }
    final applied = a.pc.remoteApplied;
    await expectLater(a.svc.handleRenegotiationOffer(over.toString()),
        throwsA(isA<SdpSectionCapExceeded>()));
    await a.svc.createRenegotiationOffer();
    await expectLater(a.svc.handleAnswer(over.toString()),
        throwsA(isA<SdpSectionCapExceeded>()));
    await expectLater(a.svc.handleOffer('b', 'c2', over.toString()),
        throwsA(isA<SdpSectionCapExceeded>()));
    expect(a.pc.remoteApplied, applied);
    expect(a.svc.hasActiveCall, isTrue, reason: 'a refused offer tears nothing down');
  });
}
