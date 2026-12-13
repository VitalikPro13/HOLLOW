import 'package:flutter_test/flutter_test.dart';
import 'package:hollow/src/core/services/voice_channel_service.dart';
import 'package:hollow/src/rust/frb_generated.dart';

import 'helpers/fake_jsep.dart';
import 'helpers/vc_pair.dart';

/// A live mic swap retires a section, and stopping it keeps both ends from
/// growing one transceiver per re-capture (#176). But libwebrtc's addTrack
/// REUSES the first sender that never sent, which on the peer is its mirror of
/// exactly the section we retired: the peer's own re-capture can ride it. These
/// run two members over a fake that negotiates like libwebrtc, so a stop that
/// kills the peer's new voice shows up as one direction gone silent.

late WireApi wire;

void main() {
  TestWidgetsFlutterBinding.ensureInitialized();
  wire = WireApi();
  setUpAll(() => RustLib.initMock(api: wire));

  late VoiceChannelService a, b;
  late Map<String, VoiceChannelService> members;
  final built = <FakeJsepPc>[];

  FakeJsepPc legOf(String name) => built.lastWhere((p) => p.name.startsWith('$name#'));
  String micOf(FakeJsepPc pc) {
    final ids = pc.live.map((t) => t.sender.track?.id).whereType<String>().toList();
    expect(ids.length, 1, reason: '${pc.name} must hold exactly one live mic sender');
    return ids.single;
  }

  void expectBothHear(String why) {
    final pa = legOf('a'), pb = legOf('b');
    expect(pa.deliversTo(pb, micOf(pa)), isTrue, reason: 'b stopped hearing a: $why');
    expect(pb.deliversTo(pa, micOf(pb)), isTrue, reason: 'a stopped hearing b: $why');
  }

  setUp(() async {
    mockNativeMic();
    wire.queue.clear();
    wire.sent.clear();
    built.clear();
    wire.fromOf = (to) => to == 'a' ? 'b' : 'a';
    a = newMember('a', built);
    b = newMember('b', built);
    members = {'a': a, 'b': b};
    await a.startAudio('srv', 'vc');
    await b.startAudio('srv', 'vc');
    await a.connectToPeer('b'); // the lower id dials
    await pump(wire, members);
    expectBothHear('after the leg came up');
  });

  tearDown(() async {
    VoiceChannelService.peerVoiceHealWait = const Duration(seconds: 4);
    await a.closeAll();
    await b.closeAll();
  });

  test('re-captures one after the other keep both voices and a bounded leg',
      () async {
    for (var i = 0; i < 12; i++) {
      final who = i.isEven ? a : b;
      await who.updateNoiseSuppression(i % 4 >= 2);
      await pump(wire, members);
      expectBothHear('after re-capture $i');
    }
    expect(legOf('a').live.length, lessThanOrEqualTo(3),
        reason: 'a re-capture must not leave a section behind on our end');
    expect(legOf('b').live.length, lessThanOrEqualTo(3),
        reason: 'nor on the peer');
  });

  test('both ends re-capturing within one round trip keep both voices',
      () async {
    // a moves to a section b answered recvonly: on b, its mirror never sent.
    await a.updateNoiseSuppression(false);
    await pump(wire, members);
    // b re-captures (its addTrack reuses that mirror) and a re-captures before
    // b's offer lands, so a judges its retired section still send-only.
    await b.updateNoiseSuppression(false);
    await a.updateNoiseSuppression(true);
    await pump(wire, members);
    expectBothHear('after crossing re-captures');
    expect(legOf('a').live.length, lessThanOrEqualTo(4));
    expect(legOf('b').live.length, lessThanOrEqualTo(4));
  });

  test('a peer that never heals itself (0.14.x) gets a rebuilt leg', () async {
    VoiceChannelService.peerVoiceHealWait = const Duration(milliseconds: 80);
    await a.updateNoiseSuppression(false);
    await pump(wire, members);
    // b's offer reusing the mirror crosses a's stop; b's own heal is held
    // back to play a client without one.
    await b.updateNoiseSuppression(false);
    await a.updateNoiseSuppression(true);
    var bOffers = 0;
    await pump(wire, members,
        drop: (m) => m.from == 'b' && m.type == 'reneg_offer' && ++bOffers > 1);
    await pump(wire, members);
    expect(wire.sent.where((m) => m.from == 'a' && m.type == 'sdp_offer').length,
        greaterThanOrEqualTo(2),
        reason: 'a rebuilds the leg (it dials) once b never offered again');
    expectBothHear('after the rebuild');
  });
}
